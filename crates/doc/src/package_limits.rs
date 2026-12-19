//! ZIP size preflight shared by native documents and IDML packages.

pub const MAX_FILE_BYTES: u64 = 512 << 20;
pub const MAX_UNCOMPRESSED_BYTES: u64 = 768 << 20;
const MAX_ENTRIES: u64 = 100_000;
const MAX_RATIO: u64 = 512;
// Allow small, highly compressible entries at a fixed cost.
const RATIO_FLOOR: u64 = 1 << 20;
const INVALID_DIRECTORY: &str = "invalid ZIP central directory";

/// Check the whole directory before the format reader inflates any entries. The readers retain
/// their own per-entry read limits, since the ZIP sizes are claims made by the input file.
/// A native document may also be plain legacy JSON.
pub fn check_package(bytes: &[u8]) -> Result<(), &'static str> {
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err("document is larger than the 512 MiB file limit");
    }
    if !bytes.starts_with(b"PK\x03\x04") && !bytes.starts_with(b"PK\x05\x06") {
        return Ok(());
    }
    let (mut directory, count) = directory(bytes).ok_or(INVALID_DIRECTORY)?;
    if count > MAX_ENTRIES {
        return Err("ZIP package has too many entries");
    }
    let mut total = 0u64;
    for _ in 0..count {
        let (compressed, uncompressed, tail) = entry(directory).ok_or(INVALID_DIRECTORY)?;
        if compressed > bytes.len() as u64 {
            return Err(INVALID_DIRECTORY);
        }
        total = checked_total(total, compressed, uncompressed)?;
        directory = tail;
    }
    if !directory.is_empty() {
        return Err(INVALID_DIRECTORY);
    }
    Ok(())
}

fn checked_total(total: u64, compressed: u64, uncompressed: u64) -> Result<u64, &'static str> {
    let total = total.saturating_add(uncompressed);
    if total > MAX_UNCOMPRESSED_BYTES {
        return Err("ZIP package is larger than the 768 MiB total uncompressed size limit");
    }
    if uncompressed > RATIO_FLOOR.max(compressed.saturating_mul(MAX_RATIO)) {
        return Err("ZIP entry is larger than the permitted compression ratio of 512:1");
    }
    Ok(total)
}

fn little<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    bytes.get(at..)?.first_chunk::<N>().copied()
}

fn directory(bytes: &[u8]) -> Option<(&[u8], u64)> {
    const END_LEN: usize = 22;
    let last = bytes.len().checked_sub(END_LEN)?;
    let first = last.saturating_sub(usize::from(u16::MAX));
    let end = (first..=last).rev().find(|&at| {
        bytes[at..].starts_with(b"PK\x05\x06")
            && little(bytes, at + 20).map(u16::from_le_bytes).map(usize::from) == Some(last - at)
    })?;
    if u32::from_le_bytes(little(bytes, end + 4)?) != 0 {
        return None; // Spanned archives are unsupported.
    }
    let count = u16::from_le_bytes(little(bytes, end + 10)?);
    let size = u32::from_le_bytes(little(bytes, end + 12)?);
    let offset = u32::from_le_bytes(little(bytes, end + 16)?);
    let zip64 = end.checked_sub(20).and_then(|at| bytes.get(at..end)).filter(|record| record.starts_with(b"PK\x06\x07"));
    let (count, size, offset, footer) = if let Some(locator) = zip64 {
        let at = usize::try_from(u64::from_le_bytes(little(locator, 8)?)).ok()?;
        let record = bytes.get(at..end - 20)?;
        if !record.starts_with(b"PK\x06\x06") || u64::from_le_bytes(little(record, 16)?) != 0 {
            return None;
        }
        (u64::from_le_bytes(little(record, 32)?), u64::from_le_bytes(little(record, 40)?), u64::from_le_bytes(little(record, 48)?), at)
    } else {
        (u64::from(count), u64::from(size), u64::from(offset), end)
    };
    let start = usize::try_from(offset).ok()?;
    let stop = start.checked_add(usize::try_from(size).ok()?)?;
    if stop != footer {
        return None;
    }
    Some((bytes.get(start..stop)?, count))
}

fn entry(bytes: &[u8]) -> Option<(u64, u64, &[u8])> {
    if !bytes.starts_with(b"PK\x01\x02") {
        return None;
    }
    let compressed = u32::from_le_bytes(little(bytes, 20)?);
    let uncompressed = u32::from_le_bytes(little(bytes, 24)?);
    let extra_start = 46 + usize::from(u16::from_le_bytes(little(bytes, 28)?));
    let extra_end = extra_start + usize::from(u16::from_le_bytes(little(bytes, 30)?));
    let tail = bytes.get(extra_end + usize::from(u16::from_le_bytes(little(bytes, 32)?))..)?;
    if compressed != u32::MAX && uncompressed != u32::MAX {
        return Some((compressed.into(), uncompressed.into(), tail));
    }
    let mut extra = bytes.get(extra_start..extra_end)?;
    while !extra.is_empty() {
        let kind = u16::from_le_bytes(little(extra, 0)?);
        let end = 4 + usize::from(u16::from_le_bytes(little(extra, 2)?));
        if kind == 1 {
            let data = extra.get(4..end)?;
            // ZIP64 lists only the sentinel fields, uncompressed size first.
            let (uncompressed, at) = if uncompressed == u32::MAX {
                (u64::from_le_bytes(little(data, 0)?), 8)
            } else {
                (u64::from(uncompressed), 0)
            };
            let compressed = if compressed == u32::MAX { u64::from_le_bytes(little(data, at)?) } else { u64::from(compressed) };
            return Some((compressed, uncompressed, tail));
        }
        extra = extra.get(end..)?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{MAX_UNCOMPRESSED_BYTES, checked_total};

    #[test]
    fn individually_permitted_entries_are_refused_over_the_total_limit() {
        let half = MAX_UNCOMPRESSED_BYTES / 2;
        assert_eq!(checked_total(0, half, half), Ok(half));
        assert_eq!(checked_total(half, half, half), Ok(MAX_UNCOMPRESSED_BYTES));
        assert!(matches!(checked_total(half, half + 1, half + 1), Err(msg) if msg.contains("total uncompressed size")));
    }
}
