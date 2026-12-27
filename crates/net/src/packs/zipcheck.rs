//! Checks a pack archive without extracting it: names, types and real inflated sizes.
use crate::codec::{Malformed, Result};
use flate2::{Decompress, FlushDecompress, Status};
use std::collections::HashSet;

fn le16(b: &[u8], at: usize) -> Result<usize> { b.get(at..at + 2).map(|s| u16::from_le_bytes([s[0], s[1]]) as usize).ok_or(Malformed("zip truncated")) }
fn le32(b: &[u8], at: usize) -> Result<usize> { b.get(at..at + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap()) as usize).ok_or(Malformed("zip truncated")) }

fn safe_name(n: &[u8]) -> bool {
    !n.is_empty() && !n.starts_with(b"/") && !n.contains(&b'\\') && !n.contains(&b':') && !n.iter().any(|&c| c < 0x20)
        && !n.split(|&c| c == b'/').any(|part| part == b".." || part == b".")
}

/// Ok only if every entry has a relative name inside the pack, is a plain file or directory, and inflates
/// to exactly its declared size within the totals. Zip64 is not accepted.
pub fn check_zip(zip: &[u8], max_entries: usize, max_unpacked: u64) -> Result<()> {
    let low = zip.len().saturating_sub(22 + 65535);
    let end = (low..=zip.len().saturating_sub(22)).rev().find(|&i| zip[i..].starts_with(b"PK\x05\x06")).ok_or(Malformed("not a zip"))?;
    let count = le16(zip, end + 10)?;
    let size = le32(zip, end + 12)?;
    let start = le32(zip, end + 16)?;
    if count == 0xffff || start == 0xffff_ffff || count > max_entries { return Err(Malformed("too many zip entries")); }
    if start.checked_add(size).is_none_or(|e| e > end) { return Err(Malformed("zip directory")); }
    let mut at = start;
    let mut total = 0u64;
    let mut names = HashSet::new();
    let mut inflate = Decompress::new(false);
    let mut scratch = vec![0u8; 1 << 16];
    for _ in 0..count {
        if zip.get(at..at + 4) != Some(b"PK\x01\x02") { return Err(Malformed("zip entry")); }
        let made_by = le16(zip, at + 4)? >> 8;
        let flags = le16(zip, at + 8)?;
        let method = le16(zip, at + 10)?;
        let packed = le32(zip, at + 20)?;
        let unpacked = le32(zip, at + 24)?;
        let (n, extra, comment) = (le16(zip, at + 28)?, le16(zip, at + 30)?, le16(zip, at + 32)?);
        let mode = le32(zip, at + 38)? >> 16;
        let local = le32(zip, at + 42)?;
        let name = zip.get(at + 46..at + 46 + n).ok_or(Malformed("zip name"))?;
        if !safe_name(name) { return Err(Malformed("unsafe path in zip")); }
        if !names.insert(name) { return Err(Malformed("duplicate zip entry")); }
        // Unix file type: only regular files and directories (no links or devices).
        if made_by == 3 && !matches!(mode & 0xf000, 0 | 0x8000 | 0x4000) { return Err(Malformed("link in zip")); }
        if flags & 1 != 0 || !matches!(method, 0 | 8) { return Err(Malformed("unsupported zip entry")); }
        total += unpacked as u64;
        if total > max_unpacked { return Err(Malformed("zip too large when unpacked")); }
        if zip.get(local..local + 4) != Some(b"PK\x03\x04") { return Err(Malformed("zip local header")); }
        let (ln, le) = (le16(zip, local + 26)?, le16(zip, local + 28)?);
        if zip.get(local + 30..local + 30 + ln) != Some(name) { return Err(Malformed("zip names disagree")); }
        let data = local + 30 + ln + le;
        let data = zip.get(data..data + packed).ok_or(Malformed("zip data"))?;
        if method == 0 {
            if packed != unpacked { return Err(Malformed("zip size")); }
        } else {
            inflate.reset(false);
            loop {
                let (used, made) = (inflate.total_in() as usize, inflate.total_out());
                let status = inflate.decompress(&data[used..], &mut scratch, FlushDecompress::None).map_err(|_| Malformed("bad deflate data"))?;
                if inflate.total_out() > unpacked as u64 { return Err(Malformed("zip entry larger than declared")); }
                if status == Status::StreamEnd { break; }
                if inflate.total_in() as usize == used && inflate.total_out() == made { return Err(Malformed("truncated deflate data")); }
            }
            if inflate.total_out() != unpacked as u64 { return Err(Malformed("zip size")); }
        }
        at += 46 + n + extra + comment;
    }
    Ok(())
}
