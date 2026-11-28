//! Writing ZIP archives.
//!
//! Entries are stored without compression, which every unzip tool reads and
//! which keeps this to the container format and a checksum. Archives are
//! limited to 4 GiB and 65,535 entries (no ZIP64).

use crate::time::Timestamp;

/// CRC-32 (IEEE 802.3), as ZIP and PNG use it.
pub fn crc32(data: &[u8]) -> u32 {
    const fn table() -> [u32; 256] {
        let mut table = [0u32; 256];
        let mut n = 0;
        while n < 256 {
            let mut c = n as u32;
            let mut k = 0;
            while k < 8 {
                c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
                k += 1;
            }
            table[n] = c;
            n += 1;
        }
        table
    }
    static TABLE: [u32; 256] = table();
    let mut crc = 0xFFFF_FFFFu32;
    for byte in data {
        crc = TABLE[((crc ^ *byte as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

struct Entry {
    name: String,
    crc: u32,
    size: u32,
    offset: u32,
}

pub struct ZipWriter {
    out: Vec<u8>,
    entries: Vec<Entry>,
    time: u16,
    date: u16,
}

impl ZipWriter {
    /// A new archive whose entries are dated `now`.
    pub fn new(now: Timestamp) -> ZipWriter {
        // "2026-11-28T07:24:05.123456+00:00"
        let text = now.to_rfc3339();
        let part = |from: usize, to: usize| text.get(from..to).and_then(|p| p.parse::<u16>().ok()).unwrap_or(0);
        let (year, month, day) = (part(0, 4), part(5, 7), part(8, 10));
        let (hour, minute, second) = (part(11, 13), part(14, 16), part(17, 19));
        ZipWriter {
            out: Vec::new(),
            entries: Vec::new(),
            time: (hour << 11) | (minute << 5) | (second / 2),
            date: (year.saturating_sub(1980) << 9) | (month.max(1) << 5) | day.max(1),
        }
    }

    /// Adds a file. Names use forward slashes; a later entry with the same
    /// name is refused, as unzip tools disagree on which one wins.
    pub fn add(&mut self, name: &str, data: &[u8]) -> Result<(), String> {
        let name = name.trim_start_matches('/');
        if name.is_empty() || name.split('/').any(|part| part.is_empty() || part == "..") {
            return Err(format!("\"{name}\" is not a usable file name inside an archive"));
        }
        if self.entries.iter().any(|e| e.name == name) {
            return Err(format!("the archive already contains {name}"));
        }
        let too_large = || "the archive would exceed the 4 GiB limit of the ZIP format".to_string();
        let size = u32::try_from(data.len()).map_err(|_| too_large())?;
        let offset = u32::try_from(self.out.len()).map_err(|_| too_large())?;
        if self.entries.len() >= u16::MAX as usize || name.len() > u16::MAX as usize {
            return Err("the archive has too many entries for the ZIP format".into());
        }
        let crc = crc32(data);
        self.out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        self.header_fields(crc, size, name.len());
        self.out.extend_from_slice(name.as_bytes());
        self.out.extend_from_slice(data);
        if u32::try_from(self.out.len()).is_err() {
            return Err(too_large());
        }
        self.entries.push(Entry { name: name.to_string(), crc, size, offset });
        Ok(())
    }

    /// The fields shared by the local and the central header.
    fn header_fields(&mut self, crc: u32, size: u32, name_length: usize) {
        self.out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        self.out.extend_from_slice(&0x0800u16.to_le_bytes()); // names are UTF-8
        self.out.extend_from_slice(&0u16.to_le_bytes()); // stored
        self.out.extend_from_slice(&self.time.to_le_bytes());
        self.out.extend_from_slice(&self.date.to_le_bytes());
        self.out.extend_from_slice(&crc.to_le_bytes());
        self.out.extend_from_slice(&size.to_le_bytes());
        self.out.extend_from_slice(&size.to_le_bytes());
        self.out.extend_from_slice(&(name_length as u16).to_le_bytes());
        self.out.extend_from_slice(&0u16.to_le_bytes()); // no extra field
    }

    pub fn finish(mut self) -> Vec<u8> {
        let directory_offset = self.out.len() as u32;
        let entries = std::mem::take(&mut self.entries);
        for entry in &entries {
            self.out.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            self.out.extend_from_slice(&0x0314u16.to_le_bytes()); // made by: Unix, 2.0
            self.header_fields(entry.crc, entry.size, entry.name.len());
            self.out.extend_from_slice(&0u16.to_le_bytes()); // no comment
            self.out.extend_from_slice(&0u16.to_le_bytes()); // disk
            self.out.extend_from_slice(&0u16.to_le_bytes()); // internal attributes
            self.out.extend_from_slice(&(0o100644u32 << 16).to_le_bytes()); // a regular file, rw-r--r--
            self.out.extend_from_slice(&entry.offset.to_le_bytes());
            self.out.extend_from_slice(entry.name.as_bytes());
        }
        let directory_size = self.out.len() as u32 - directory_offset;
        self.out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        self.out.extend_from_slice(&[0, 0, 0, 0]); // disk numbers
        self.out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        self.out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        self.out.extend_from_slice(&directory_size.to_le_bytes());
        self.out.extend_from_slice(&directory_offset.to_le_bytes());
        self.out.extend_from_slice(&0u16.to_le_bytes()); // no comment
        self.out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksum_matches_the_standard_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn archive_layout() {
        let mut zip = ZipWriter::new(Timestamp::parse("2026-11-28T07:24:06+00:00").unwrap());
        zip.add("a.txt", b"hello").unwrap();
        zip.add("dir/b.json", b"{}").unwrap();
        assert!(zip.add("a.txt", b"again").is_err());
        assert!(zip.add("../escape", b"").is_err());
        let bytes = zip.finish();
        assert_eq!(&bytes[..4], b"PK\x03\x04");
        // End of central directory: two entries, and it points at a
        // central directory header.
        let end = bytes.len() - 22;
        assert_eq!(&bytes[end..end + 4], b"PK\x05\x06");
        assert_eq!(u16::from_le_bytes([bytes[end + 10], bytes[end + 11]]), 2);
        let directory = u32::from_le_bytes(bytes[end + 16..end + 20].try_into().unwrap()) as usize;
        assert_eq!(&bytes[directory..directory + 4], b"PK\x01\x02");
        // 07:24:06 on 2026-11-28 in DOS form.
        assert_eq!(u16::from_le_bytes([bytes[10], bytes[11]]), (7 << 11) | (24 << 5) | 3);
        assert_eq!(u16::from_le_bytes([bytes[12], bytes[13]]), (46 << 9) | (11 << 5) | 28);
    }
}
