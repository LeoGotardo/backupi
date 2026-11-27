//! Synthetic card (MBR + fake FAT + real ext4 over garbage) → backup → write → checks with e2fsprogs.
#![cfg(target_os = "linux")]

use backupi_lib::{device, layout, ops};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;

const SECTOR: u64 = 512;
const P2_START: u64 = 18432 * SECTOR; // p1 = 8 MiB at 1 MiB, p2 at 9 MiB

fn have_tools() -> bool {
    let ok = ["mkfs.ext4", "debugfs", "e2fsck", "dumpe2fs", "sfdisk", "xz", "python3"]
        .iter()
        .all(|t| Command::new("sh").args(["-c", &format!("command -v {t}")]).output().is_ok_and(|o| o.status.success()));
    if !ok {
        eprintln!("pulando: faltam ferramentas do e2fsprogs/util-linux/xz/python3");
    }
    ok
}

fn sh(cmd: &str) -> Vec<u8> {
    let o = Command::new("sh").args(["-c", cmd]).env("LC_ALL", "C").output().unwrap(); // dumpe2fs output is translated
    assert!(o.status.success(), "{cmd}\n{}", String::from_utf8_lossy(&o.stderr));
    o.stdout
}

fn noise(len: u64, seed: u64) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut v = Vec::with_capacity(len as usize + 8);
    while (v.len() as u64) < len {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        v.extend_from_slice(&x.to_le_bytes());
    }
    v.truncate(len as usize);
    v
}

struct Card {
    dir: PathBuf,
    card: PathBuf,
    fs: PathBuf,
    keep: Vec<u8>,
    bs: u64,
    image_size: u64,
    size: u64,
}

fn p(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// `grown_from`: mkfs at that size, then resize2fs to `fs_blocks`, like a Pi does on first boot.
fn make_card(name: &str, bs: u64, fs_blocks: u64, mkfs_opts: &str, grown_from: Option<u64>) -> Card {
    let dir = std::env::temp_dir().join(format!("backupi-test-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let root = dir.join("root");
    fs::create_dir_all(&root).unwrap();
    let keep = noise(3 << 20, 1);
    fs::write(root.join("keep.bin"), &keep).unwrap();
    fs::write(root.join("small.txt"), b"ola pi\n").unwrap();
    fs::write(root.join("deleted.bin"), b"DELETED!".repeat(256 << 10)).unwrap();

    // ext4 over garbage (nodiscard keeps it), so free blocks are not zero to begin with.
    let fs_len = fs_blocks * bs;
    let fsimg = dir.join("fs.img");
    fs::write(&fsimg, noise(fs_len, 2)).unwrap();
    let mkfs_blocks = grown_from.unwrap_or(fs_blocks);
    sh(&format!("mkfs.ext4 -q -F -b {bs} {mkfs_opts} -E nodiscard -d {} {} {mkfs_blocks}", p(&root), p(&fsimg)));
    sh(&format!("debugfs -w -R 'rm /deleted.bin' {}", p(&fsimg)));
    if grown_from.is_some() {
        sh(&format!("e2fsck -fp {0}; [ $? -le 1 ] && resize2fs {0} {fs_blocks}", p(&fsimg)));
    }

    // Card: p2 = fs + 1 MiB tail, then 3 MiB unpartitioned.
    let p2_len = fs_len + (1 << 20);
    let image_size = P2_START + p2_len;
    let size = image_size + (3 << 20);
    let mut data = noise(size, 3);
    data[P2_START as usize..][..fs_len as usize].copy_from_slice(&fs::read(&fsimg).unwrap());
    let card = dir.join("card.img");
    fs::write(&card, &data).unwrap();
    sh(&format!(
        "printf 'label: dos\\nstart=2048, size=16384, type=c\\nstart={}, size={}, type=83\\n' | sfdisk -q --wipe never --wipe-partitions never {}",
        P2_START / SECTOR,
        p2_len / SECTOR,
        p(&card)
    ));
    Card { dir, card, fs: fsimg, keep, bs, image_size, size }
}

fn write_to_fresh_target(c: &Card, img: &Path, target_size: u64) -> (Result<(), String>, Vec<u8>) {
    let target = c.dir.join("target.img");
    fs::write(&target, vec![0xCC; target_size as usize]).unwrap();
    let mut t = device::open(p(&target), &[], "", true).unwrap();
    let r = ops::write(img, &mut t, &AtomicBool::new(false), &mut |_, _, _| {});
    drop(t);
    (r, fs::read(&target).unwrap())
}

fn roundtrip(c: &Card, ext: &str) {
    let out = c.dir.join(format!("backup.{ext}"));
    let mut dev = device::open(p(&c.card), &[], "", false).unwrap();
    ops::backup(&mut dev, &out, &AtomicBool::new(false), &mut |_, _, _| {}).unwrap();
    let backup_len = fs::metadata(&out).unwrap().len();
    assert!(backup_len < c.size / 4, "{ext}: backup de {backup_len} bytes para cartão de {}", c.size);
    if ext == "zip" {
        // Independent reader; zip64 extra field (id 0x0001) on the entry.
        sh(&format!(
            "python3 -c \"import zipfile,sys; z=zipfile.ZipFile(sys.argv[1]); assert z.testzip() is None; e=z.infolist()[0]; assert e.filename=='backup.img', e.filename; assert e.extra[:2]==b'\\x01\\x00', e.extra\" {}",
            p(&out)
        ));
    }

    let (r, restored) = write_to_fresh_target(c, &out, c.size);
    r.unwrap();
    let orig = fs::read(&c.card).unwrap();
    let (p2s, end) = (P2_START as usize, c.image_size as usize);
    assert!(orig[..p2s] == restored[..p2s], "{ext}: MBR/p1 diferentes");
    assert!(restored[end..].iter().all(|&b| b == 0xCC), "{ext}: gravou além do fim da imagem");

    let p2 = &restored[p2s..end];
    let p2img = c.dir.join("p2.img");
    fs::write(&p2img, p2).unwrap();
    sh(&format!("e2fsck -fn {}", p(&p2img)));
    assert!(sh(&format!("debugfs -R 'cat /keep.bin' {}", p(&p2img))) == c.keep, "{ext}: keep.bin diferente");
    assert_eq!(sh(&format!("debugfs -R 'cat /small.txt' {}", p(&p2img))), b"ola pi\n");

    // Deleted data is on the original card. (It may survive in blocks resize2fs reused for
    // never-written bitmaps of new groups: those are metadata and are copied on purpose.)
    let deleted_at = |d: &[u8], s: usize| d[s..].starts_with(b"DELETED!DELETED!");
    let orig_p2 = &orig[p2s..end];
    assert!((0..orig_p2.len()).step_by(c.bs as usize).any(|s| deleted_at(orig_p2, s)), "sanidade: o lixo apagado devia estar no cartão original");

    // Free blocks per dumpe2fs (independent of our parser) must come back zeroed,
    // except the generous BLOCK_UNINIT head copy.
    let dump = String::from_utf8(sh(&format!("dumpe2fs {} 2>/dev/null", p(&c.fs)))).unwrap();
    assert!(dump.contains("BLOCK_UNINIT"), "sanidade: o teste devia ter grupos BLOCK_UNINIT");
    let groups = dump.lines().filter(|l| l.starts_with("Group ")).count() as u64;
    let field = |k: &str| dump.lines().find_map(|l| l.strip_prefix(k)).map_or(0, |v| v.trim().parse::<u64>().unwrap());
    let tolerance = groups * (1 + (groups * 64).div_ceil(c.bs) + field("Reserved GDT blocks:"));
    let (mut free, mut dirty, mut deleted) = (0u64, 0u64, 0u64);
    for list in dump.lines().filter_map(|l| l.strip_prefix("  Free blocks: ")) {
        for r in list.split(", ").filter(|s| !s.is_empty()) {
            let (a, b) = r.split_once('-').unwrap_or((r, r));
            for blk in a.parse::<u64>().unwrap()..=b.parse::<u64>().unwrap() {
                free += 1;
                let s = (blk * c.bs) as usize;
                dirty += p2[s..s + c.bs as usize].iter().any(|&x| x != 0) as u64;
                deleted += deleted_at(p2, s) as u64;
            }
        }
    }
    assert!(free > 1000, "sanidade: poucos blocos livres ({free})");
    assert!(dirty <= tolerance, "{ext}: {dirty} blocos livres copiados (tolerância {tolerance})");
    assert_eq!(deleted, 0, "{ext}: dados do arquivo apagado foram para o backup");
}

#[test]
fn roundtrip_1k_blocks() {
    if !have_tools() {
        return;
    }
    // 1K blocks: first_data_block = 1, 8 groups, last one partial.
    let c = make_card("1k", 1024, 62_500, "", None);
    roundtrip(&c, "img.zst");
    roundtrip(&c, "zip");
    let _ = fs::remove_dir_all(&c.dir);
}

#[test]
fn roundtrip_4k_blocks() {
    if !have_tools() {
        return;
    }
    // 4K blocks, small groups: bitmap padding bits past the last group must be ignored.
    let c = make_card("4k", 4096, 20_000, "-g 4096", None);
    roundtrip(&c, "img.zst");
    roundtrip(&c, "zip");
    let _ = fs::remove_dir_all(&c.dir);
}

#[test]
fn roundtrip_resized_fs() {
    if !have_tools() {
        return;
    }
    // Groups added by resize2fs, not by mkfs: the layout every expanded Pi card has.
    let c = make_card("grown", 4096, 30_000, "-g 4096", Some(5_000));
    roundtrip(&c, "img.zst");
    let _ = fs::remove_dir_all(&c.dir);
}

#[test]
fn recover_flag_copies_whole_partition() {
    if !have_tools() {
        return;
    }
    let c = make_card("recover", 1024, 20_000, "", None);
    let mut data = fs::read(&c.card).unwrap();
    let covers_p2 = |d: &[u8]| {
        let (size, r) = layout::used_ranges(&mut Cursor::new(d), d.len() as u64).unwrap();
        r.iter().any(|&(s, l)| s <= P2_START && s + l >= size)
    };
    assert!(!covers_p2(&data), "ext4 limpo não deve ser copiado inteiro");
    data[(P2_START + 1024 + 0x60) as usize] |= 0x4; // INCOMPAT_RECOVER
    assert!(covers_p2(&data), "journal pendente: tem que copiar a partição inteira");
    let _ = fs::remove_dir_all(&c.dir);
}

#[test]
fn writes_raw_and_xz_and_refuses_small_card() {
    if !have_tools() {
        return;
    }
    let c = make_card("formats", 4096, 4_000, "", None);
    let raw = c.dir.join("raw.img");
    let orig = fs::read(&c.card).unwrap();
    fs::write(&raw, &orig[..c.image_size as usize]).unwrap();
    sh(&format!("xz -0 -T0 -k -c {} > {}.xz", p(&raw), p(&raw)));
    for img in [raw.clone(), c.dir.join("raw.img.xz")] {
        let (r, restored) = write_to_fresh_target(&c, &img, c.size);
        r.unwrap();
        assert!(restored[..c.image_size as usize] == orig[..c.image_size as usize], "{img:?}");
    }
    // Too small: refused before touching the card.
    let (r, untouched) = write_to_fresh_target(&c, &raw, c.image_size / 2);
    assert!(r.unwrap_err().contains("maior que o cartão"));
    assert!(untouched.iter().all(|&b| b == 0xCC), "não podia ter mexido no cartão pequeno");
    let _ = fs::remove_dir_all(&c.dir);
}
