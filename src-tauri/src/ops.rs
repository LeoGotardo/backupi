//! Backup (card → .img.zst / .zip) and write (.img / .zst / .xz / .zip → card, with verify).

use crate::device::Device;
use crate::layout;
use std::cell::Cell;
use std::fs::{File, OpenOptions};
use std::hash::{DefaultHasher, Hasher};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

/// `(phase, done, total)`
pub type Progress<'a> = &'a mut dyn FnMut(&str, u64, u64);

const CHUNK: usize = 4 << 20;

fn err(ctx: String) -> impl Fn(io::Error) -> String {
    move |e| format!("{ctx}: {e}")
}

fn check(cancel: &AtomicBool) -> Result<(), String> {
    // "cancelado" is a code the frontend matches, not text shown to the user: never translate it.
    if cancel.load(Ordering::Relaxed) { Err("cancelado".into()) } else { Ok(()) }
}

fn gb(n: u64) -> String {
    format!("{:.1} GB", n as f64 / 1e9)
}

pub fn backup(dev: &mut Device, out: &Path, cancel: &AtomicBool, progress: Progress) -> Result<(), String> {
    let (size, ranges) = layout::used_ranges(&mut dev.file, dev.size).map_err(err(tr!("lendo partições", "reading partitions")))?;
    let file = OpenOptions::new().write(true).create(true).truncate(true).open(out).map_err(err(tr!("criando o backup", "creating the backup")))?;
    let name = out.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    if name.ends_with(".zip") {
        let entry = format!("{}.img", name.trim_end_matches(".zip").trim_end_matches(".img"));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .large_file(true); // zip64: card images pass 4 GB
        let mut z = zip::ZipWriter::new(file);
        z.start_file(entry, opts).map_err(|e| e.to_string())?;
        copy_used(&mut dev.file, &mut z, size, &ranges, cancel, progress)?;
        z.finish().map_err(|e| e.to_string())?.sync_all().map_err(err(tr!("gravando o backup", "writing the backup")))
    } else {
        let mut z = zstd::Encoder::new(file, 3).map_err(err("zstd".into()))?;
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get()) as u32;
        z.multithread(threads).map_err(err("zstd".into()))?;
        z.set_pledged_src_size(Some(size)).map_err(err("zstd".into()))?;
        z.include_contentsize(true).map_err(err("zstd".into()))?;
        copy_used(&mut dev.file, &mut z, size, &ranges, cancel, progress)?;
        z.finish().map_err(err("zstd".into()))?.sync_all().map_err(err(tr!("gravando o backup", "writing the backup")))
    }
}

/// Streams `size` bytes of the card into `dst`, with zeros everywhere outside `ranges`.
fn copy_used(src: &mut File, dst: &mut dyn Write, size: u64, ranges: &[(u64, u64)], cancel: &AtomicBool, progress: Progress) -> Result<(), String> {
    let mut buf = vec![0u8; CHUNK];
    let (mut off, mut ri) = (0u64, 0usize);
    while off < size {
        check(cancel)?;
        let end = (off + CHUNK as u64).min(size);
        let chunk = &mut buf[..(end - off) as usize];
        while ri < ranges.len() && ranges[ri].0 + ranges[ri].1 <= off {
            ri += 1;
        }
        if ri < ranges.len() && ranges[ri].0 < end {
            // Read the whole chunk (sequential is fast on SD), then zero what is free space.
            src.seek(SeekFrom::Start(off)).and_then(|_| src.read_exact(chunk)).map_err(err(tr!("lendo o cartão", "reading the card")))?;
            let mut pos = off;
            for &(s, l) in ranges[ri..].iter().take_while(|r| r.0 < end) {
                let (s, e) = (s.max(off), (s + l).min(end));
                chunk[(pos - off) as usize..(s.max(pos) - off) as usize].fill(0);
                pos = pos.max(e);
            }
            chunk[(pos - off) as usize..].fill(0);
        } else {
            chunk.fill(0);
        }
        dst.write_all(chunk).map_err(err(tr!("gravando o backup", "writing the backup")))?;
        off = end;
        progress("backup", off, size);
    }
    Ok(())
}

/// Read + Seek over the image file that publishes its position for progress.
struct PosReader {
    f: File,
    pos: Rc<Cell<u64>>,
}

impl Read for PosReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.f.read(buf)?;
        self.pos.set(self.pos.get() + n as u64);
        Ok(n)
    }
}

impl Seek for PosReader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let p = self.f.seek(to)?;
        self.pos.set(p);
        Ok(p)
    }
}

pub fn write(img: &Path, dev: &mut Device, cancel: &AtomicBool, progress: Progress) -> Result<(), String> {
    let mut f = File::open(img).map_err(err(tr!("abrindo a imagem", "opening the image")))?;
    let flen = f.metadata().map_err(err(tr!("abrindo a imagem", "opening the image")))?.len();
    if flen == 0 {
        return Err(tr!("a imagem está vazia", "the image is empty"));
    }
    let mut head = [0u8; 18]; // enough for a zstd frame header
    let n = f.read(&mut head).map_err(err(tr!("lendo a imagem", "reading the image")))?;
    f.rewind().map_err(err(tr!("lendo a imagem", "reading the image")))?;
    let head = &head[..n];
    let pos = Rc::new(Cell::new(0));
    let r = PosReader { f, pos: pos.clone() };
    let mut sink = Sink { dev, cancel, progress, pos: pos.clone(), flen };

    if head.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) {
        let known = zstd::zstd_safe::get_frame_content_size(head).ok().flatten();
        sink.run(&mut zstd::Decoder::new(r).map_err(err("zstd".into()))?, known)
    } else if head.starts_with(&[0xFD, b'7', b'z', b'X', b'Z', 0]) {
        // shortcut: no size pre-check for xz, fails at the card's end; read the xz index if it bothers.
        sink.run(&mut liblzma::read::XzDecoder::new_multi_decoder(r), None)
    } else if head.starts_with(b"PK\x03\x04") {
        let mut z = zip::ZipArchive::new(r).map_err(|e| format!("zip: {e}"))?;
        let i = (0..z.len())
            .max_by_key(|&i| z.by_index_raw(i).map(|e| e.size()).unwrap_or(0))
            .ok_or_else(|| tr!("o zip está vazio", "the zip is empty"))?;
        let mut e = z.by_index(i).map_err(|e| format!("zip: {e}"))?;
        let size = e.size();
        sink.run(&mut e, Some(size))
    } else {
        let mut r = r;
        sink.run(&mut r, Some(flen))
    }
}

struct Sink<'a, 'p> {
    dev: &'a mut Device,
    cancel: &'a AtomicBool,
    progress: Progress<'p>,
    pos: Rc<Cell<u64>>,
    flen: u64,
}

impl Sink<'_, '_> {
    fn run(&mut self, src: &mut dyn Read, known: Option<u64>) -> Result<(), String> {
        let dev = &mut *self.dev;
        if let Some(k) = known.filter(|&k| k > dev.size) {
            return Err(tr!("a imagem ({}) é maior que o cartão ({})", "the image ({}) is larger than the card ({})", gb(k), gb(dev.size)));
        }
        check(self.cancel)?; // last chance before the card is touched
        let too_big = || tr!("a imagem é maior que o cartão ({})", "the image is larger than the card ({})", gb(dev.size));
        let io = err(tr!("gravando no cartão", "writing to the card"));
        let mut buf = vec![0u8; CHUNK];
        // Kill the old partition table first: an aborted write leaves a blank card, not stale partitions.
        let zlen = (CHUNK as u64).min(dev.size) as usize;
        dev.file.rewind().and_then(|_| dev.file.write_all(&buf[..zlen])).map_err(&io)?;

        let mut hash = DefaultHasher::new();
        let mut first: Vec<u8> = vec![];
        let mut off = 0u64;
        loop {
            check(self.cancel)?;
            let n = read_full(src, &mut buf).map_err(err(tr!("lendo a imagem", "reading the image")))?;
            if n == 0 {
                break;
            }
            let len = n.div_ceil(512) * 512; // raw disks need whole sectors
            buf[n..len].fill(0);
            if off + len as u64 > dev.size {
                return Err(too_big());
            }
            hash.write(&buf[..len]);
            if off == 0 {
                first = buf[..len].to_vec(); // written last
            } else {
                dev.file.seek(SeekFrom::Start(off)).and_then(|_| dev.file.write_all(&buf[..len])).map_err(&io)?;
            }
            off += len as u64;
            (self.progress)("write", self.pos.get(), self.flen.max(1));
            if n < CHUNK {
                break;
            }
        }
        if off == 0 {
            return Err(tr!("a imagem está vazia", "the image is empty"));
        }
        dev.file.rewind().and_then(|_| dev.file.write_all(&first)).map_err(&io)?;
        dev.file.sync_all().map_err(&io)?;
        dev.flush_cache();

        // Verify through the same exclusive handle, before rescan lets automount touch the card.
        dev.file.rewind().map_err(err(tr!("verificando", "verifying")))?;
        let mut check_hash = DefaultHasher::new();
        let mut done = 0u64;
        while done < off {
            check(self.cancel)?;
            let len = (CHUNK as u64).min(off - done) as usize;
            dev.file.read_exact(&mut buf[..len]).map_err(err(tr!("verificando", "verifying")))?;
            check_hash.write(&buf[..len]);
            done += len as u64;
            (self.progress)("verify", done, off);
        }
        dev.rescan();
        if check_hash.finish() != hash.finish() {
            return Err(tr!(
                "verificação falhou: o cartão não devolveu o que foi gravado (cartão com defeito ou falsificado?)",
                "verification failed: the card did not return what was written (faulty or counterfeit card?)"
            ));
        }
        Ok(())
    }
}

/// Fills `buf` unless EOF comes first; returns bytes read.
fn read_full(r: &mut dyn Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}
