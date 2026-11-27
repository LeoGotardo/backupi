#[macro_use]
pub mod i18n;
pub mod device;
pub mod drives;
pub mod layout;
pub mod ops;

use serde_json::{json, Value};
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, State};

/// Stdin of the running worker (dropping it = EOF = cancel) and whether a worker still exists.
/// `busy` outlives `stdin`: after a cancel the old pkexec may still be waiting for a password.
#[derive(Default)]
struct Job {
    stdin: Mutex<Option<ChildStdin>>,
    busy: AtomicBool,
}

// async: off the main thread, PowerShell takes 1-2 s on Windows.
#[tauri::command(async)]
fn list_drives() -> Result<Vec<drives::Drive>, String> {
    drives::list()
}

/// The frontend reports the system language once at startup (`navigator.language`).
#[tauri::command]
fn set_lang(lang: String) {
    #[cfg(debug_assertions)]
    eprintln!("backupi: idioma {lang}");
    i18n::set(&lang);
}

#[tauri::command]
fn start_backup(app: AppHandle, job: State<Job>, dev: String, out: String) -> Result<(), String> {
    // Created here, as the user, so the root worker only truncates it and it is not left owned by root.
    std::fs::File::create(&out).map_err(|e| tr!("não consegui criar {out}: {e}", "could not create {out}: {e}"))?;
    spawn(app, &job, &["backup", &dev, &out], Some(out.clone()))
}

#[tauri::command]
fn start_write(app: AppHandle, job: State<Job>, img: String, dev: String) -> Result<(), String> {
    spawn(app, &job, &["write", &img, &dev], None)
}

#[tauri::command]
fn cancel(job: State<Job>) {
    job.stdin.lock().unwrap().take();
}

/// `partial`: output file to delete unless the job succeeds. A truncated .zst still carries the
/// full content size in its header, so writing it later would wipe a card and then fail.
fn spawn(app: AppHandle, job: &Job, args: &[&str], partial: Option<String>) -> Result<(), String> {
    let mut slot = job.stdin.lock().unwrap();
    if job.busy.load(Ordering::SeqCst) {
        if let Some(p) = &partial {
            let _ = std::fs::remove_file(p);
        }
        return Err(tr!(
            "Ainda há uma operação terminando. Se a janela de senha anterior estiver aberta, feche-a e tente de novo.",
            "An operation is still finishing. If the previous password window is open, close it and try again."
        ));
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    // Linux: GUI stays unprivileged, the worker is elevated by polkit. Windows: the app already runs as admin.
    let mut cmd = if cfg!(target_os = "linux") {
        let mut c = Command::new("pkexec");
        c.arg(exe);
        c
    } else {
        Command::new(exe)
    };
    let mut child = cmd
        .args(["--worker", i18n::code()])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| {
            if let Some(p) = &partial {
                let _ = std::fs::remove_file(p);
            }
            tr!("não consegui iniciar o processo de disco: {e}", "could not start the disk process: {e}")
        })?;
    *slot = child.stdin.take();
    job.busy.store(true, Ordering::SeqCst);
    let stdout = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        let mut last = None;
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
            if v.get("phase").is_some() {
                let _ = app.emit("progress", &v);
            } else {
                last = Some(v);
            }
        }
        let status = child.wait();
        let job = app.state::<Job>();
        job.stdin.lock().unwrap().take();
        let result = match (last, status) {
            (Some(v), _) => v,
            (None, Ok(s)) if s.code() == Some(126) => json!({"error": tr!(
                "Autorização negada. A senha não foi confirmada na janela do sistema, então nada foi feito no cartão.",
                "Authorization denied. The password was not confirmed in the system window, so nothing was done to the card."
            )}),
            (None, Ok(s)) if s.code() == Some(127) => {
                json!({"error": tr!(
                    "autorização negada, ou o processo elevado não conseguiu iniciar",
                    "authorization denied, or the elevated process could not start"
                )})
            }
            (None, s) => json!({"error": tr!("o processo de disco terminou sem responder ({s:?})", "the disk process ended without answering ({s:?})")}),
        };
        if let Some(p) = partial.as_ref().filter(|_| result["ok"] != true) {
            let _ = std::fs::remove_file(p);
        }
        let _ = app.emit("finished", result);
        // Only now: a job started before this event went out would receive it as its own.
        job.busy.store(false, Ordering::SeqCst);
    });
    Ok(())
}

/// Privileged entry point: `--worker <pt|en> backup <dev> <out>` | `--worker <pt|en> write <img> <dev>`.
/// Prints JSON lines on stdout; stdin EOF means cancel.
pub fn worker(args: &[String]) -> i32 {
    let cancel = Arc::new(AtomicBool::new(false));
    let c = cancel.clone();
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
        c.store(true, Ordering::Relaxed);
    });
    let res = run_worker(args, &cancel);
    let ok = res.is_ok();
    println!("{}", match res {
        Ok(()) => json!({"ok": true}),
        Err(e) => json!({"error": e}),
    });
    if ok { 0 } else { 1 }
}

fn run_worker(args: &[String], cancel: &AtomicBool) -> Result<(), String> {
    let [lang, op, a, b] = args else {
        return Err("usage: --worker <pt|en> backup <dev> <file> | write <file> <dev>".into());
    };
    i18n::set(lang);
    let (dev_path, file) = match op.as_str() {
        "backup" => (a, b),
        "write" => (b, a),
        _ => return Err(tr!("operação desconhecida: {op}", "unknown operation: {op}")),
    };
    // Cancelled while polkit was still asking for the password: touch nothing.
    if cancel.load(Ordering::Relaxed) {
        return Err("cancelado".into());
    }
    // Trust boundary: this runs as root, only touch a drive that is listed as removable.
    let drive = drives::list()?
        .into_iter()
        .find(|d| d.path == *dev_path)
        .ok_or_else(|| tr!("{dev_path} não é um cartão removível", "{dev_path} is not a removable card"))?;
    let mut dev = device::open(&drive.path, &drive.mounts, &drive.letters, op == "write")?;
    let mut last = Instant::now() - Duration::from_secs(1);
    let mut progress = |phase: &str, done: u64, total: u64| {
        if done >= total || last.elapsed() >= Duration::from_millis(100) {
            last = Instant::now();
            println!("{}", json!({"phase": phase, "done": done, "total": total}));
        }
    };
    if op == "backup" {
        ops::backup(&mut dev, Path::new(file), cancel, &mut progress)
    } else {
        ops::write(Path::new(file), &mut dev, cancel, &mut progress)
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(Job::default())
        .invoke_handler(tauri::generate_handler![set_lang, list_drives, start_backup, start_write, cancel])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
