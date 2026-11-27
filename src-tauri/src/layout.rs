//! Decides which byte ranges of a card must go into the backup.
//! Rule: copying extra is always safe, missing a used block corrupts. When in doubt, copy.

use std::io::{self, Read, Seek, SeekFrom};

/// Sorted, merged, 512-aligned `(offset, len)` byte ranges.
pub type Ranges = Vec<(u64, u64)>;

const SECTOR: u64 = 512;

fn read_at<R: Read + Seek>(r: &mut R, off: u64, len: usize) -> io::Result<Vec<u8>> {
    let mut buf = vec![0u8; len];
    r.seek(SeekFrom::Start(off))?;
    r.read_exact(&mut buf)?;
    Ok(buf)
}

fn le16(b: &[u8], o: usize) -> u64 {
    u16::from_le_bytes([b[o], b[o + 1]]) as u64
}

fn le32(b: &[u8], o: usize) -> u64 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]) as u64
}

/// Returns `(image_size, used ranges)`. `image_size` ends at the last MBR partition.
pub fn used_ranges<R: Read + Seek>(r: &mut R, dev_size: u64) -> io::Result<(u64, Ranges)> {
    let whole = (dev_size, normalize(vec![(0, dev_size)], dev_size));
    if dev_size < SECTOR {
        return Ok(whole);
    }
    let mbr = read_at(r, 0, SECTOR as usize)?;
    if mbr[510] != 0x55 || mbr[511] != 0xAA {
        return Ok(whole);
    }
    let mut parts = vec![];
    for i in 0..4 {
        let e = &mbr[446 + i * 16..446 + (i + 1) * 16];
        let (ty, start, len) = (e[4], le32(e, 8) * SECTOR, le32(e, 12) * SECTOR);
        if ty == 0 || len == 0 {
            continue;
        }
        // GPT protective / extended partitions / partition past the end: not parsed, copy everything.
        if matches!(ty, 0xEE | 0x05 | 0x0F | 0x85) || start == 0 || start + len > dev_size {
            return Ok(whole);
        }
        parts.push((ty, start, len));
    }
    if parts.is_empty() {
        return Ok(whole);
    }
    let image_size = parts.iter().map(|p| p.1 + p.2).max().unwrap();
    let first = parts.iter().map(|p| p.1).min().unwrap();
    let mut used = vec![(0, first)];
    for &(ty, start, len) in &parts {
        let inner = if ty == 0x83 { ext4_used(r, start, len)? } else { None };
        match inner {
            Some(v) => used.extend(v.into_iter().map(|(o, l)| (start + o, l))),
            None => used.push((start, len)),
        }
    }
    Ok((image_size, normalize(used, image_size)))
}

/// Used ranges of an ext4 partition, relative to its start. `None` = copy the whole partition.
fn ext4_used<R: Read + Seek>(r: &mut R, start: u64, plen: u64) -> io::Result<Option<Ranges>> {
    if plen < 2048 {
        return Ok(None);
    }
    let sb = read_at(r, start + 1024, 1024)?;
    if le16(&sb, 0x38) != 0xEF53 {
        return Ok(None);
    }
    let (state, incompat, ro_compat) = (le16(&sb, 0x3A), le32(&sb, 0x60), le32(&sb, 0x64));
    // RECOVER: journal not replayed (card pulled from a running Pi), bitmaps are stale.
    // !VALID_FS / ERROR_FS: not trustworthy. META_BG: descriptors not contiguous. BIGALLOC: cluster bitmaps.
    if incompat & (0x4 | 0x10) != 0 || state & 1 == 0 || state & 2 != 0 || ro_compat & 0x200 != 0 {
        return Ok(None);
    }
    let log = le32(&sb, 0x18);
    if log > 6 {
        return Ok(None);
    }
    let bs = 1024u64 << log;
    let is64 = incompat & 0x80 != 0;
    let blocks = le32(&sb, 0x04) | if is64 { le32(&sb, 0x150) << 32 } else { 0 };
    let first_data = le32(&sb, 0x14);
    let bpg = le32(&sb, 0x20);
    let ipg = le32(&sb, 0x28);
    let inode_size = if le32(&sb, 0x4C) == 0 { 128 } else { le16(&sb, 0x58) };
    let desc_size = if is64 { le16(&sb, 0xFE) } else { 32 };
    let reserved_gdt = le16(&sb, 0xCE);
    // uninit_bg or metadata_csum: only then does the kernel honor BLOCK_UNINIT.
    let has_csum = ro_compat & (0x10 | 0x400) != 0;
    if bpg == 0 || bpg > bs * 8 || blocks <= first_data || blocks * bs > plen
        || !(32..=1024).contains(&desc_size) || inode_size == 0
    {
        return Ok(None);
    }
    let groups = (blocks - first_data).div_ceil(bpg);
    let gdt_blocks = (groups * desc_size).div_ceil(bs);
    let itable_blocks = (ipg * inode_size).div_ceil(bs);
    let gdt = read_at(r, start + (first_data + 1) * bs, (gdt_blocks * bs) as usize)?;

    let mut used: Ranges = vec![(0, first_data * bs)];
    let mut mark = |blk: u64, n: u64| used.push((blk * bs, n * bs));
    for g in 0..groups {
        let d = &gdt[(g * desc_size) as usize..((g + 1) * desc_size) as usize];
        let hi = |o: usize| if is64 && desc_size >= 64 { le32(d, o) << 32 } else { 0 };
        let (bbitmap, ibitmap, itable) =
            (le32(d, 0x0) | hi(0x20), le32(d, 0x4) | hi(0x24), le32(d, 0x8) | hi(0x28));
        if bbitmap >= blocks || ibitmap >= blocks || itable + itable_blocks > blocks {
            return Ok(None);
        }
        // Metadata of every group, wherever flex_bg put it.
        mark(bbitmap, 1);
        mark(ibitmap, 1);
        mark(itable, itable_blocks);

        let gstart = first_data + g * bpg;
        let gcount = bpg.min(blocks - gstart);
        if has_csum && le16(d, 0x12) & 0x2 != 0 {
            // BLOCK_UNINIT: only superblock backup + GDT + reserved GDT can live here (a bit generous).
            mark(gstart, (1 + gdt_blocks + reserved_gdt).min(gcount));
            continue;
        }
        let bitmap = read_at(r, start + bbitmap * bs, bs as usize)?;
        // Only the first `gcount` bits are real; the rest is padding set to 1.
        let mut i = 0;
        while i < gcount {
            if bitmap[(i / 8) as usize] >> (i % 8) & 1 == 0 {
                i += 1;
                continue;
            }
            let run = i;
            while i < gcount && bitmap[(i / 8) as usize] >> (i % 8) & 1 == 1 {
                i += 1;
            }
            mark(gstart + run, i - run);
        }
    }
    // Partition space after the filesystem end.
    used.push((blocks * bs, plen - blocks * bs));
    Ok(Some(normalize(used, plen)))
}

/// Aligns outward to 512, clamps to `limit`, sorts and merges.
fn normalize(mut v: Ranges, limit: u64) -> Ranges {
    v.retain(|r| r.1 > 0);
    for r in v.iter_mut() {
        let s = r.0 / SECTOR * SECTOR;
        let e = (r.0 + r.1).div_ceil(SECTOR) * SECTOR;
        *r = (s, e.min(limit).saturating_sub(s));
    }
    v.retain(|r| r.1 > 0);
    v.sort_unstable();
    let mut out: Ranges = Vec::with_capacity(v.len());
    for (s, l) in v {
        match out.last_mut() {
            Some(last) if s <= last.0 + last.1 => last.1 = last.1.max(s + l - last.0),
            _ => out.push((s, l)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_merges_and_aligns() {
        let v = normalize(vec![(1000, 10), (0, 600), (5000, 0), (2048, 100), (9000, 99999)], 10000);
        assert_eq!(v, vec![(0, 1024), (2048, 512), (8704, 1296)]);
    }

    #[test]
    fn no_mbr_copies_whole_device() {
        let mut c = io::Cursor::new(vec![7u8; 4096]);
        assert_eq!(used_ranges(&mut c, 4096).unwrap(), (4096, vec![(0, 4096)]));
    }
}
