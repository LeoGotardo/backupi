import "@fontsource/inter/latin-400.css";
import "@fontsource/inter/latin-500.css";
import "@fontsource/inter/latin-600.css";
import "@fontsource/inter/latin-700.css";
import "@fontsource/jetbrains-mono/latin-400.css";
import "@fontsource/jetbrains-mono/latin-500.css";
import "@fontsource/space-grotesk/latin-700.css";
import "./styles.css";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { open, save } from "@tauri-apps/plugin-dialog";
import { LANG, LOCALE, setLang, t, translateStatic, type Key } from "./i18n";

type Mode = "backup" | "write";
type Op = "backup" | "write" | "verify";
type Phase = "idle" | "confirm" | "auth" | "running" | "cancelling" | "done";
type Kind = "ok" | "warn" | "cancel" | "error";
type Drive = { path: string; name: string; size: number; letters: string };
type Progress = { phase: Op; done: number; total: number };
type Finished = { ok?: boolean; error?: string };
type Result = { kind: Kind; pre: string; file?: string; fileTitle?: string; post?: string };

// Windows asks for UAC once at launch, so there is no per-operation password wait.
const IS_WINDOWS = navigator.userAgent.includes("Windows");

type Settings = { lang: "auto" | "pt" | "en"; theme: "light" | "dark"; saveDir: string | null; openDir: string | null };
const SETTINGS_KEY = "backupi.settings";
const settings: Settings = (() => {
  const base: Settings = { lang: "auto", theme: "light", saveDir: null, openDir: null };
  try {
    return { ...base, ...JSON.parse(localStorage.getItem(SETTINGS_KEY) ?? "{}") };
  } catch {
    return base; // unreadable settings: start from defaults
  }
})();
const saveSettings = () => localStorage.setItem(SETTINGS_KEY, JSON.stringify(settings));
// Applied before the first paint, so a dark theme does not flash white.
const applyTheme = () => (document.documentElement.dataset.theme = settings.theme);
applyTheme();

const s = {
  view: "main" as "main" | "settings",
  mode: "backup" as Mode,
  drives: [] as Drive[],
  listError: "",
  refreshing: false,
  selected: null as string | null,
  format: "img.zst" as "img.zst" | "zip",
  files: { backup: null, write: null } as Record<Mode, string | null>,
  phase: "idle" as Phase,
  op: "backup" as Op,
  progress: 0,
  phaseStart: 0,
  jobStart: 0,
  speed: "",
  remaining: "",
  result: null as Result | null,
  notice: "",
  confirmPath: null as string | null,
  closeDialog: false,
  closeAfter: false,
  ignoreFinish: false, // cancelled while the password prompt was open
};

const $ = <T extends HTMLElement = HTMLElement>(id: string) => document.getElementById(id) as T;
const gb = (n: number) => `${(n / 1e9).toLocaleString(LOCALE, { maximumFractionDigits: 1 })} GB`;
const basename = (p: string) => p.split(/[\\/]/).pop() ?? p;
const letters = (l: string) => [...l].map((c) => `${c}:`).join(", ");
const joinPath = (dir: string, name: string) => dir.replace(/[\\/]+$/, "") + (dir.includes("\\") ? "\\" : "/") + name;
const locked = () => s.phase === "auth" || s.phase === "running" || s.phase === "cancelling";
const frozen = () => locked() || s.phase === "confirm";
const canStart = () => !!s.selected && !!s.files[s.mode];

function duration(sec: number) {
  sec = Math.max(0, Math.round(sec));
  if (sec < 60) return `${sec} s`;
  const m = Math.floor(sec / 60);
  return m < 60 ? `${m} min ${sec % 60} s` : `${Math.floor(m / 60)} h ${m % 60} min`;
}

function startHint() {
  const card = !!s.selected;
  if (s.mode === "backup") {
    const file = !!s.files.backup;
    if (!card && !file) return t("hintBackupNone");
    if (!card) return t("hintBackupCard");
    if (!file) return t("hintBackupFile");
    return t("hintBackupReady");
  }
  const file = !!s.files.write;
  if (!card && !file) return t("hintWriteNone");
  if (!card) return t("hintWriteCard");
  if (!file) return t("hintWriteFile");
  return t("hintWriteReady");
}

const NOTES: Record<Op, Key> = { backup: "noteBackup", write: "noteWrite", verify: "noteVerify" };
const PHASES: Record<Op, Key> = { backup: "phaseBackup", write: "phaseWrite", verify: "phaseVerify" };
const CLOSE_TEXT: Record<Op | "auth", [Key, Key]> = {
  auth: ["closeAuthTitle", "closeAuthBody"],
  backup: ["closeBackupTitle", "closeBackupBody"],
  write: ["closeWriteTitle", "closeWriteBody"],
  verify: ["closeVerifyTitle", "closeVerifyBody"],
};

// Rebuilt only when what it shows changes, so keyboard focus in the list survives progress ticks.
let cardsKey = "";
function renderCards() {
  // `selected` is not in the key: arrow keys change it, and a rebuild would drop focus.
  const key = JSON.stringify([s.drives, locked(), LANG]);
  if (key === cardsKey) return;
  cardsKey = key;
  const list = $("cards");
  list.replaceChildren(
    ...s.drives.map((d) => {
      const label = document.createElement("label");
      label.className = "card";
      const input = document.createElement("input");
      input.type = "radio";
      input.name = "card";
      input.value = d.path;
      input.disabled = locked();
      input.addEventListener("change", () => pickCard(d.path));
      const text = document.createElement("span");
      text.className = "card-text";
      const name = document.createElement("span");
      name.className = "card-name";
      name.textContent = d.name;
      const sub = document.createElement("span");
      sub.className = "card-sub";
      const path = document.createElement("span");
      path.className = "mono";
      path.textContent = d.path;
      sub.append(`${gb(d.size)} · `, path);
      text.append(name, sub);
      label.append(input, text);
      if (d.letters) {
        const badge = document.createElement("span");
        badge.className = "card-letters";
        badge.textContent = t("driveLetters", { letters: letters(d.letters) });
        label.append(badge);
      }
      return label;
    }),
  );
}

function render() {
  const isBackup = s.mode === "backup";
  const lock = locked();

  // Settings view
  const inSettings = s.view === "settings";
  $("settings-view").hidden = !inSettings;
  $("main-view").hidden = inSettings;
  $("modes").hidden = inSettings;
  $("open-settings").hidden = inSettings;
  $<HTMLButtonElement>("open-settings").disabled = lock;
  $("close-settings").hidden = !inSettings;
  for (const b of document.querySelectorAll<HTMLElement>("[data-lang]")) b.setAttribute("aria-pressed", String(b.dataset.lang === settings.lang));
  for (const b of document.querySelectorAll<HTMLElement>("[data-theme-choice]")) {
    b.setAttribute("aria-pressed", String(b.dataset.themeChoice === settings.theme));
  }
  for (const [id, dir] of [["save-dir", settings.saveDir], ["open-dir", settings.openDir]] as const) {
    $(id).classList.toggle("chosen", !!dir);
    $(id).title = dir ?? "";
    $(`${id}-label`).textContent = dir ?? t("dirDefault");
    $(`reset-${id}`).hidden = !dir;
  }

  $("mode-backup").setAttribute("aria-pressed", String(isBackup));
  $("mode-write").setAttribute("aria-pressed", String(!isBackup));
  for (const id of ["mode-backup", "mode-write", "pick-save", "pick-image"]) $<HTMLButtonElement>(id).disabled = lock;
  for (const r of document.querySelectorAll<HTMLInputElement>('input[name="format"]')) {
    r.disabled = lock;
    r.checked = r.value === s.format;
  }

  // Card list
  $("card-heading").textContent = t(isBackup ? "card" : "targetCard");
  const note = lock ? t("listLocked") : s.phase === "confirm" ? t("listPaused") : s.refreshing ? t("listRefreshing") : "";
  $("list-note").hidden = !note;
  $("lock-icon").style.display = lock ? "" : "none";
  $("list-note-text").textContent = note;
  const refresh = $<HTMLButtonElement>("refresh");
  refresh.disabled = frozen();
  refresh.title = t(frozen() ? "refreshPaused" : "refreshList");
  const listOk = !s.listError && s.drives.length > 0;
  $("cards").hidden = !listOk;
  $("cards-none").hidden = listOk;
  const none = $("cards-none-text");
  none.textContent = s.listError || t("noneText");
  none.classList.toggle("error", !!s.listError);
  renderCards();
  for (const i of document.querySelectorAll<HTMLInputElement>("#cards input")) i.checked = i.value === s.selected;

  // Mode fields
  $("backup-fields").hidden = !isBackup;
  $("write-fields").hidden = isBackup;
  const fileBox = (id: string, path: string | null, empty: string) => {
    $(`${id}-file`).classList.toggle("chosen", !!path);
    $(`${id}-file`).title = path ?? "";
    $(`${id}-label`).textContent = path ? basename(path) : empty;
  };
  fileBox("save", s.files.backup, t("noFile"));
  fileBox("image", s.files.write, t("chooseImage"));

  // Notice and result
  $("notice").hidden = !(s.notice && s.phase === "idle");
  $("notice-text").textContent = s.notice;
  const r = s.result;
  $("result").hidden = !(r && s.phase === "done");
  if (r) {
    $("result").className = `box result ${r.kind}`;
    $("result-title").hidden = r.kind !== "error";
    const text = $("result-text");
    text.replaceChildren(r.pre);
    if (r.file) {
      const f = document.createElement("span");
      f.className = "result-file";
      f.textContent = r.file;
      f.title = r.fileTitle ?? "";
      text.append(f, r.post ?? "");
    }
  }

  // Primary action
  $("idle").hidden = !(s.phase === "idle" || s.phase === "done");
  const start = $<HTMLButtonElement>("start");
  start.textContent = t(isBackup ? "startBackup" : "startWrite");
  start.classList.toggle("write", !isBackup);
  start.disabled = !canStart();
  $("start-hint").textContent = startHint();

  // Confirmation
  $("confirm").hidden = s.phase !== "confirm";
  const cf = s.drives.find((d) => d.path === s.confirmPath);
  if (cf) {
    $("cf-card").textContent = `${cf.name} (${gb(cf.size)}, ${cf.path})`;
    $("cf-letters").hidden = !cf.letters;
    $("cf-letters").textContent = t("cfLetters", { letters: letters(cf.letters) });
  }

  // Progress
  $("progress").hidden = !lock;
  const op = s.op;
  $("steps").hidden = op === "backup";
  $("step1").className = `step ${op === "verify" ? "done" : "active"}`;
  $("step1").querySelector(".dot")!.textContent = op === "verify" ? "✓" : "1";
  $("step2").className = `step ${op === "verify" ? "active" : ""}`;
  $("step2").querySelector(".dot")!.textContent = "2";
  $("step-n").textContent = t("stepN", { n: op === "verify" ? 2 : 1 });
  $("auth").hidden = s.phase !== "auth";
  $("auth-text").textContent = t(op === "backup" ? "authBackup" : "authWrite");
  $("running").hidden = !(s.phase === "running" || s.phase === "cancelling");
  const cancelling = s.phase === "cancelling";
  const pct = Math.min(99, Math.floor(s.progress * 100));
  $("phase").textContent = t(cancelling ? "cancelling" : PHASES[op]);
  $("pct").textContent = `${pct}%`;
  $("bar").className = `bar ${cancelling ? "cancelling" : op === "verify" ? "verify" : ""}`;
  $("bar").setAttribute("aria-valuenow", String(pct));
  $("bar-fill").style.transform = `scaleX(${s.progress})`;
  $("remaining").textContent = cancelling ? t("stopping") : s.remaining;
  $("speed").textContent = cancelling ? "" : s.speed;
  $("progress-note").textContent = t(s.phase === "auth" ? "noteAuth" : NOTES[op]);
  const cancel = $<HTMLButtonElement>("cancel");
  cancel.disabled = cancelling;
  cancel.textContent = t(cancelling ? "cancelling" : "cancel");

  // Close dialog
  $("close-dialog").hidden = !s.closeDialog;
  const [title, body] = CLOSE_TEXT[s.phase === "auth" ? "auth" : op];
  $("fj-title").textContent = t(title);
  $("fj-text").textContent = t(body);
}

function set(patch: Partial<typeof s>) {
  Object.assign(s, patch);
  render();
}

async function refresh() {
  if (frozen()) return;
  set({ refreshing: true });
  let drives: Drive[] = [];
  let listError = "";
  try {
    drives = await invoke<Drive[]>("list_drives");
  } catch (e) {
    listError = t("listError", { error: String(e) });
  }
  if (frozen()) return set({ refreshing: false }); // an operation started meanwhile: keep the frozen list
  const selected = drives.some((d) => d.path === s.selected) ? s.selected : null;
  set({ refreshing: false, drives, listError, selected });
}

function pickCard(path: string) {
  if (locked()) return;
  // Choosing another card while confirming cancels the confirmation: it named the old one.
  set({ selected: path, notice: "", ...(s.phase === "confirm" ? { phase: "idle" as Phase, confirmPath: null } : {}) });
}

function setMode(mode: Mode) {
  if (locked() || s.mode === mode) return;
  set({ mode, result: null, notice: "", phase: "idle", confirmPath: null });
}

async function pickFile() {
  if (locked()) return;
  if (s.mode === "backup") {
    const fmt = s.format;
    const name = `pi-backup-${new Date().toISOString().slice(0, 10)}.${fmt}`;
    let p = await save({
      defaultPath: settings.saveDir ? joinPath(settings.saveDir, name) : name,
      filters: [{ name: fmt === "zip" ? "ZIP" : t("filterZst"), extensions: [fmt === "zip" ? "zip" : "zst"] }],
    });
    if (!p) return;
    // The worker picks the format by extension, so make it match the choice.
    if (fmt === "zip" && !/\.zip$/i.test(p)) p += ".zip";
    if (fmt === "img.zst" && !/\.zst$/i.test(p)) p += ".img.zst";
    set({ files: { ...s.files, backup: p } });
  } else {
    const p = await open({
      multiple: false,
      defaultPath: settings.openDir ?? undefined,
      filters: [{ name: t("filterImages"), extensions: ["img", "zst", "xz", "zip"] }],
    });
    if (p) set({ files: { ...s.files, write: p } });
  }
}

async function start(dev: string) {
  const file = s.files[s.mode]!;
  const op: Op = s.mode === "backup" ? "backup" : "write";
  const now = performance.now();
  set({
    phase: IS_WINDOWS ? "running" : "auth",
    op,
    progress: 0,
    speed: "",
    remaining: "",
    phaseStart: now,
    jobStart: now,
    result: null,
    notice: "",
    confirmPath: null,
    // ignoreFinish is not reset here: a job cancelled during auth may still report back.
  });
  try {
    if (op === "backup") await invoke("start_backup", { dev, out: file });
    else await invoke("start_write", { img: file, dev });
  } catch (e) {
    set({ phase: "done", result: { kind: "error", pre: String(e) } });
  }
}

let confirmBusy = false;
async function confirmWrite() {
  const path = s.confirmPath;
  // Listing takes 1-2 s on Windows: a second click meanwhile must not start a second job.
  if (!path || confirmBusy) return;
  confirmBusy = true;
  for (const id of ["cf-yes", "cf-no"]) $<HTMLButtonElement>(id).disabled = true;
  // The list is paused while confirming, so ask the system again whether the card is still there.
  let drives: Drive[] = [];
  try {
    drives = await invoke<Drive[]>("list_drives");
  } catch {
    // treated as "not found" below
  } finally {
    confirmBusy = false;
    for (const id of ["cf-yes", "cf-no"]) $<HTMLButtonElement>(id).disabled = false;
  }
  if (!drives.some((d) => d.path === path)) {
    return set({
      phase: "idle",
      confirmPath: null,
      selected: null,
      drives,
      notice: t("cardGone"),
    });
  }
  s.selected = path;
  start(path);
}

function openSettings() {
  if (locked()) return;
  set({ view: "settings", phase: s.phase === "confirm" ? "idle" : s.phase, confirmPath: null });
  document.querySelector<HTMLElement>('[data-lang][aria-pressed="true"]')?.focus();
}

function closeSettings() {
  set({ view: "main" });
  $("open-settings").focus();
}

function applyLanguage() {
  setLang(settings.lang === "auto" ? navigator.language : settings.lang);
  translateStatic();
  // Messages already on screen were built in the old language.
  set({ result: null, notice: "" });
  // The backend translates its own messages and drive names, so it must know before listing.
  invoke("set_lang", { lang: LANG }).finally(refresh);
}

async function pickDir(key: "saveDir" | "openDir") {
  const p = await open({ directory: true, multiple: false, defaultPath: settings[key] ?? undefined });
  if (typeof p !== "string") return;
  settings[key] = p;
  saveSettings();
  render();
}

function cancelOp() {
  if (s.phase === "auth") {
    // The password prompt is the system's; the worker sees the cancel as soon as it starts.
    set({ phase: "idle", ignoreFinish: true });
  } else if (s.phase === "running") {
    set({ phase: "cancelling" });
  }
  invoke("cancel");
}

function onProgress(p: Progress) {
  if (s.ignoreFinish) return;
  const now = performance.now();
  // Time spent typing the password counts neither for the estimate nor for the total.
  if (s.phase === "auth") s.jobStart = s.phaseStart = now;
  if (p.phase !== s.op) s.phaseStart = now;
  const frac = p.total > 0 ? Math.min(1, p.done / p.total) : 0;
  const elapsed = (now - s.phaseStart) / 1000;
  let remaining = t("estimating");
  if (frac > 0.01 && elapsed > 2) {
    const left = (elapsed / frac) * (1 - frac);
    remaining = left < 60 ? t("lessThanMin") : t("aboutMin", { n: Math.ceil(left / 60) });
    if (p.phase === "write") remaining += t("inThisStep");
  }
  // Only verify counts real card reads: backup skips free space, write counts compressed bytes.
  const speed = p.phase === "verify" && elapsed > 1 ? `${Math.round(p.done / 1e6 / elapsed)} MB/s` : "";
  set({
    phase: s.phase === "auth" ? "running" : s.phase,
    op: p.phase,
    progress: frac,
    remaining,
    speed,
  });
}

function onFinished(r: Finished) {
  if (s.closeAfter) {
    getCurrentWindow().destroy();
    return;
  }
  if (s.ignoreFinish) {
    s.ignoreFinish = false;
    refresh();
    return;
  }
  const took = duration((performance.now() - s.jobStart) / 1000);
  let result: Result;
  if (r.ok && s.mode === "backup") {
    const f = s.files.backup!;
    result = { kind: "ok", pre: t("backupSaved"), file: basename(f), fileTitle: f, post: t("backupSavedAfter", { took }) };
  } else if (r.ok) {
    result = { kind: "ok", pre: t("writeOk", { took }) };
  } else if (r.error === "cancelado") {
    result = {
      backup: { kind: "cancel" as Kind, pre: t("cancelBackup") },
      write: { kind: "warn" as Kind, pre: t("cancelWrite") },
      verify: { kind: "warn" as Kind, pre: t("cancelVerify") },
    }[s.op];
  } else {
    const e = (r.error ?? t("unknownError")).trim();
    // Backend messages are lowercase fragments; show them as a sentence.
    result = { kind: "error", pre: e.charAt(0).toUpperCase() + e.slice(1) + (/[.!?]$/.test(e) ? "" : ".") };
  }
  set({ phase: "done", result, progress: 0, closeDialog: false });
  refresh();
}

window.addEventListener("DOMContentLoaded", () => {
  $("mode-backup").addEventListener("click", () => setMode("backup"));
  $("mode-write").addEventListener("click", () => setMode("write"));
  $("refresh").addEventListener("click", refresh);
  window.addEventListener("focus", refresh);
  for (const r of document.querySelectorAll<HTMLInputElement>('input[name="format"]')) {
    r.addEventListener("change", () => {
      // The extension decides the format, so a path chosen for the other one is stale.
      set({ format: r.value as typeof s.format, files: { ...s.files, backup: null } });
    });
  }
  $("pick-save").addEventListener("click", pickFile);
  $("pick-image").addEventListener("click", pickFile);
  $("start").addEventListener("click", () => {
    if (!canStart()) return;
    if (s.mode === "backup") return start(s.selected!);
    set({ phase: "confirm", confirmPath: s.selected, result: null, notice: "" });
    $("cf-no").focus();
  });
  $("cf-no").addEventListener("click", () => set({ phase: "idle", confirmPath: null }));
  $("cf-yes").addEventListener("click", confirmWrite);
  $("cancel").addEventListener("click", cancelOp);

  $("fj-keep").addEventListener("click", () => set({ closeDialog: false }));
  $("fj-abort").addEventListener("click", () => {
    if (s.phase === "auth") {
      // Nothing has touched the card yet; the worker cancels itself if the password is typed later.
      invoke("cancel").finally(() => getCurrentWindow().destroy());
      return;
    }
    // Wait for the worker to stop (it deletes a partial backup) before the window goes away.
    set({ closeDialog: false, closeAfter: true, phase: "cancelling" });
    invoke("cancel");
  });
  getCurrentWindow().onCloseRequested((e) => {
    if (!locked()) return;
    e.preventDefault();
    set({ closeDialog: true });
    $("fj-keep").focus();
  });

  listen<Progress>("progress", (e) => onProgress(e.payload));
  listen<Finished>("finished", (e) => onFinished(e.payload));

  $("open-settings").addEventListener("click", openSettings);
  $("close-settings").addEventListener("click", closeSettings);
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && s.view === "settings") closeSettings();
  });
  for (const b of document.querySelectorAll<HTMLElement>("[data-lang]")) {
    b.addEventListener("click", () => {
      settings.lang = b.dataset.lang as Settings["lang"];
      saveSettings();
      applyLanguage();
    });
  }
  for (const b of document.querySelectorAll<HTMLElement>("[data-theme-choice]")) {
    b.addEventListener("click", () => {
      settings.theme = b.dataset.themeChoice as Settings["theme"];
      saveSettings();
      applyTheme();
      render();
    });
  }
  $("pick-save-dir").addEventListener("click", () => pickDir("saveDir"));
  $("pick-open-dir").addEventListener("click", () => pickDir("openDir"));
  for (const [id, key] of [["reset-save-dir", "saveDir"], ["reset-open-dir", "openDir"]] as const) {
    $(id).addEventListener("click", () => {
      settings[key] = null;
      saveSettings();
      render();
    });
  }

  applyLanguage();
});
