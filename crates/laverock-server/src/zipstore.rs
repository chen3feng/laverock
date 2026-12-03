//! Minimal store-only ZIP writer for chapter-split audiobook exports.
//!
//! MP3 is already compressed, so deflating again buys nothing. Writing the
//! archive ourselves avoids pulling in a compression crate for one export
//! format. File names are UTF-8 (general-purpose flag bit 11), which keeps
//! Chinese chapter titles intact.

use std::io;

const LOCAL_HEADER: u32 = 0x0403_4b50;
const CENTRAL_HEADER: u32 = 0x0201_4b50;
const EOCD: u32 = 0x0605_4b50;
/// Bit 11: file names are UTF-8.
const UTF8_FLAG: u16 = 0x0800;
const STORE: u16 = 0;
/// 1980-01-01 00:00:00 in DOS format.
const DOS_DATE: u16 = 0x0021;
const DOS_TIME: u16 = 0;
const MAX_ENTRIES: usize = u16::MAX as usize;

struct Entry {
    name: String,
    crc: u32,
    size: u32,
    offset: u32,
}

/// Build a ZIP archive containing `files` uncompressed, in order.
pub fn zip_store(files: &[(String, Vec<u8>)]) -> io::Result<Vec<u8>> {
    if files.len() > MAX_ENTRIES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "too many files for a ZIP archive",
        ));
    }
    let mut out = Vec::new();
    let mut entries = Vec::with_capacity(files.len());
    for (name, data) in files {
        let name_len = u16::try_from(name.len()).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "ZIP entry name is too long")
        })?;
        let size = u32::try_from(data.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "ZIP entry is too large"))?;
        let offset = u32::try_from(out.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "ZIP archive is too large"))?;
        let crc = crc32(data);
        write_local(&mut out, name, name_len, crc, size, data);
        entries.push(Entry {
            name: name.clone(),
            crc,
            size,
            offset,
        });
    }

    let cd_offset = u32::try_from(out.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "ZIP archive is too large"))?;
    for entry in &entries {
        write_central(&mut out, entry);
    }
    let cd_size = u32::try_from(out.len() - cd_offset as usize)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "ZIP archive is too large"))?;
    write_eocd(&mut out, entries.len() as u16, cd_size, cd_offset);
    Ok(out)
}

fn write_local(out: &mut Vec<u8>, name: &str, name_len: u16, crc: u32, size: u32, data: &[u8]) {
    u32le(out, LOCAL_HEADER);
    u16le(out, 20); // version needed to extract
    u16le(out, UTF8_FLAG);
    u16le(out, STORE);
    u16le(out, DOS_TIME);
    u16le(out, DOS_DATE);
    u32le(out, crc);
    u32le(out, size);
    u32le(out, size);
    u16le(out, name_len);
    u16le(out, 0); // extra field length
    out.extend_from_slice(name.as_bytes());
    out.extend_from_slice(data);
}

fn write_central(out: &mut Vec<u8>, entry: &Entry) {
    let name_len = entry.name.len() as u16;
    u32le(out, CENTRAL_HEADER);
    u16le(out, 20); // version made by
    u16le(out, 20); // version needed to extract
    u16le(out, UTF8_FLAG);
    u16le(out, STORE);
    u16le(out, DOS_TIME);
    u16le(out, DOS_DATE);
    u32le(out, entry.crc);
    u32le(out, entry.size);
    u32le(out, entry.size);
    u16le(out, name_len);
    u16le(out, 0); // extra field length
    u16le(out, 0); // comment length
    u16le(out, 0); // disk number
    u16le(out, 0); // internal attributes
    u32le(out, 0); // external attributes
    u32le(out, entry.offset);
    out.extend_from_slice(entry.name.as_bytes());
}

fn write_eocd(out: &mut Vec<u8>, count: u16, cd_size: u32, cd_offset: u32) {
    u32le(out, EOCD);
    u16le(out, 0); // this disk
    u16le(out, 0); // disk with the central directory
    u16le(out, count);
    u16le(out, count);
    u32le(out, cd_size);
    u32le(out, cd_offset);
    u16le(out, 0); // comment length
}

fn u16le(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn u32le(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_matches_the_standard_check_value() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }

    #[test]
    fn writes_local_central_and_eocd_records() {
        let files = vec![
            ("01 - 第一章.mp3".to_string(), vec![1u8, 2, 3]),
            ("02 - Chapter 2.mp3".to_string(), vec![4u8, 5, 6, 7]),
        ];
        let zip = zip_store(&files).unwrap();
        assert_eq!(&zip[0..4], &LOCAL_HEADER.to_le_bytes());
        assert!(zip
            .windows(4)
            .any(|window| window == CENTRAL_HEADER.to_le_bytes()));
        assert_eq!(&zip[zip.len() - 22..zip.len() - 18], &EOCD.to_le_bytes());
        // Two entries, stored uncompressed.
        assert_eq!(
            u16::from_le_bytes([zip[zip.len() - 12], zip[zip.len() - 11]]),
            2
        );
        let name = "01 - 第一章.mp3";
        assert!(zip
            .windows(name.len())
            .any(|window| window == name.as_bytes()));
    }

    #[test]
    fn empty_archive_is_valid() {
        let zip = zip_store(&[]).unwrap();
        assert_eq!(zip.len(), 22);
        assert_eq!(&zip[0..4], &EOCD.to_le_bytes());
    }
}
