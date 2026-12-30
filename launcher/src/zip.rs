//! An uncompressed zip written as it goes, for downloading folders and
//! selections: each file's CRC-32 and size follow its data in a data
//! descriptor, so nothing is read twice and nothing waits for the whole
//! archive. ZIP64 records are added where a size, an offset or the number of
//! entries outgrows the classic format.

use std::io::{self, Read, Write};
use std::time::{SystemTime, UNIX_EPOCH};

const LOCAL: u32 = 0x0403_4b50;
const DESCRIPTOR: u32 = 0x0807_4b50;
const CENTRAL: u32 = 0x0201_4b50;
const END: u32 = 0x0605_4b50;
const END64: u32 = 0x0606_4b50;
const LOCATOR64: u32 = 0x0706_4b50;
/// Bit 3: sizes and CRC follow the data. Bit 11: names are UTF-8.
const FLAGS: u16 = 0x0008 | 0x0800;
const MAX32: u64 = 0xFFFF_FFFF;

struct Entry {
    name: Vec<u8>,
    dir: bool,
    /// Its type and permission bits, as Unix tools read them from the archive.
    mode: u32,
    crc: u32,
    size: u64,
    offset: u64,
    mtime: i64,
    zip64: bool,
}

/// Writes entries to `out`, counting what it wrote for the offsets.
pub struct ZipWriter<W: Write> {
    out: W,
    written: u64,
    entries: Vec<Entry>,
}

impl<W: Write> ZipWriter<W> {
    pub fn new(out: W) -> ZipWriter<W> {
        ZipWriter { out, written: 0, entries: Vec::new() }
    }

    fn put(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.out.write_all(bytes)?;
        self.written += bytes.len() as u64;
        Ok(())
    }

    /// A folder: `name` ends with `/`.
    pub fn add_dir(&mut self, name: &str, modified: SystemTime) -> io::Result<()> {
        let name = format!("{}/", name.trim_end_matches('/'));
        self.add(&name, 0o040755, modified, 0, &mut io::empty(), &mut |_| {})
    }

    /// A file of about `expected` bytes (from its `stat`), read from `data`
    /// to its end but never past `expected` bytes for a classic entry.
    /// `progress` hears each block written.
    pub fn add_file(&mut self, name: &str, modified: SystemTime, expected: u64, data: &mut impl Read, progress: &mut dyn FnMut(u64)) -> io::Result<()> {
        self.add(name, 0o100644, modified, expected, data, progress)
    }

    /// [`Self::add_file`] with its permission bits `mode`, as 0o755 for one that runs.
    pub fn add_file_mode(&mut self, name: &str, modified: SystemTime, mode: u32, expected: u64, data: &mut impl Read, progress: &mut dyn FnMut(u64)) -> io::Result<()> {
        self.add(name, 0o100000 | (mode & 0o777), modified, expected, data, progress)
    }

    /// An entry of `mode`, a folder's or a file's type and permission bits.
    fn add(&mut self, name: &str, mode: u32, modified: SystemTime, expected: u64, data: &mut dyn Read, progress: &mut dyn FnMut(u64)) -> io::Result<()> {
        let dir = mode & 0o170000 == 0o040000;
        let offset = self.written;
        let zip64 = expected >= MAX32 || offset >= MAX32;
        let mtime = modified.duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
        let (time, date) = dos_time(mtime);
        let name_bytes = name.as_bytes().to_vec();
        let mut extra = Vec::new();
        if zip64 {
            // Sizes follow in the descriptor; the local ZIP64 field holds zeros.
            extra.extend_from_slice(&0x0001u16.to_le_bytes());
            extra.extend_from_slice(&16u16.to_le_bytes());
            extra.extend_from_slice(&[0; 16]);
        }
        extra.extend_from_slice(&timestamp_extra(mtime));
        let mut header = Vec::with_capacity(30 + name_bytes.len() + extra.len());
        header.extend_from_slice(&LOCAL.to_le_bytes());
        header.extend_from_slice(&(if zip64 { 45u16 } else { 20u16 }).to_le_bytes());
        header.extend_from_slice(&FLAGS.to_le_bytes());
        header.extend_from_slice(&0u16.to_le_bytes()); // stored
        header.extend_from_slice(&time.to_le_bytes());
        header.extend_from_slice(&date.to_le_bytes());
        header.extend_from_slice(&[0; 12]); // CRC and sizes: in the descriptor
        header.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        header.extend_from_slice(&(extra.len() as u16).to_le_bytes());
        header.extend_from_slice(&name_bytes);
        header.extend_from_slice(&extra);
        self.put(&header)?;

        let mut crc = flate2::Crc::new();
        let mut size = 0u64;
        if !dir {
            let limit = if zip64 { u64::MAX } else { expected.min(MAX32 - 1) };
            let mut buf = vec![0u8; 256 * 1024];
            while size < limit {
                let want = buf.len().min((limit - size) as usize);
                let n = match data.read(&mut buf[..want]) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                };
                crc.update(&buf[..n]);
                self.put(&buf[..n])?;
                size += n as u64;
                progress(n as u64);
            }
        }
        let crc = crc.sum();
        let mut descriptor = Vec::with_capacity(24);
        descriptor.extend_from_slice(&DESCRIPTOR.to_le_bytes());
        descriptor.extend_from_slice(&crc.to_le_bytes());
        if zip64 {
            descriptor.extend_from_slice(&size.to_le_bytes());
            descriptor.extend_from_slice(&size.to_le_bytes());
        } else {
            descriptor.extend_from_slice(&(size as u32).to_le_bytes());
            descriptor.extend_from_slice(&(size as u32).to_le_bytes());
        }
        self.put(&descriptor)?;
        self.entries.push(Entry { name: name_bytes, dir, mode, crc, size, offset, mtime, zip64 });
        Ok(())
    }

    /// Writes the central directory and the end records, and returns the output.
    pub fn finish(mut self) -> io::Result<W> {
        let start = self.written;
        let entries = std::mem::take(&mut self.entries);
        for entry in &entries {
            let (time, date) = dos_time(entry.mtime);
            let big_size = entry.size >= MAX32;
            let big_offset = entry.offset >= MAX32;
            let mut extra = Vec::new();
            if big_size || big_offset {
                let mut field = Vec::new();
                if big_size {
                    field.extend_from_slice(&entry.size.to_le_bytes());
                    field.extend_from_slice(&entry.size.to_le_bytes());
                }
                if big_offset {
                    field.extend_from_slice(&entry.offset.to_le_bytes());
                }
                extra.extend_from_slice(&0x0001u16.to_le_bytes());
                extra.extend_from_slice(&(field.len() as u16).to_le_bytes());
                extra.extend_from_slice(&field);
            }
            extra.extend_from_slice(&timestamp_extra(entry.mtime));
            let version = if entry.zip64 || big_size || big_offset { 45u16 } else { 20u16 };
            let mut record = Vec::with_capacity(46 + entry.name.len() + extra.len());
            record.extend_from_slice(&CENTRAL.to_le_bytes());
            record.extend_from_slice(&(0x0300 | version).to_le_bytes()); // made by Unix
            record.extend_from_slice(&version.to_le_bytes());
            record.extend_from_slice(&FLAGS.to_le_bytes());
            record.extend_from_slice(&0u16.to_le_bytes());
            record.extend_from_slice(&time.to_le_bytes());
            record.extend_from_slice(&date.to_le_bytes());
            record.extend_from_slice(&entry.crc.to_le_bytes());
            let size32 = if big_size { MAX32 as u32 } else { entry.size as u32 };
            record.extend_from_slice(&size32.to_le_bytes());
            record.extend_from_slice(&size32.to_le_bytes());
            record.extend_from_slice(&(entry.name.len() as u16).to_le_bytes());
            record.extend_from_slice(&(extra.len() as u16).to_le_bytes());
            record.extend_from_slice(&0u16.to_le_bytes()); // comment
            record.extend_from_slice(&0u16.to_le_bytes()); // disk
            record.extend_from_slice(&0u16.to_le_bytes()); // internal attributes
            let mode: u32 = entry.mode;
            let dos_dir: u32 = if entry.dir { 0x10 } else { 0 };
            record.extend_from_slice(&((mode << 16) | dos_dir).to_le_bytes());
            let offset32 = if big_offset { MAX32 as u32 } else { entry.offset as u32 };
            record.extend_from_slice(&offset32.to_le_bytes());
            record.extend_from_slice(&entry.name);
            record.extend_from_slice(&extra);
            self.put(&record)?;
        }
        let size = self.written - start;
        let count = entries.len() as u64;
        if count >= 0xFFFF || size >= MAX32 || start >= MAX32 {
            let end64 = self.written;
            let mut record = Vec::with_capacity(56 + 20);
            record.extend_from_slice(&END64.to_le_bytes());
            record.extend_from_slice(&44u64.to_le_bytes());
            record.extend_from_slice(&0x032Du16.to_le_bytes());
            record.extend_from_slice(&45u16.to_le_bytes());
            record.extend_from_slice(&0u32.to_le_bytes());
            record.extend_from_slice(&0u32.to_le_bytes());
            record.extend_from_slice(&count.to_le_bytes());
            record.extend_from_slice(&count.to_le_bytes());
            record.extend_from_slice(&size.to_le_bytes());
            record.extend_from_slice(&start.to_le_bytes());
            record.extend_from_slice(&LOCATOR64.to_le_bytes());
            record.extend_from_slice(&0u32.to_le_bytes());
            record.extend_from_slice(&end64.to_le_bytes());
            record.extend_from_slice(&1u32.to_le_bytes());
            self.put(&record)?;
        }
        let mut end = Vec::with_capacity(22);
        end.extend_from_slice(&END.to_le_bytes());
        end.extend_from_slice(&[0; 4]);
        let count16 = count.min(0xFFFF) as u16;
        end.extend_from_slice(&count16.to_le_bytes());
        end.extend_from_slice(&count16.to_le_bytes());
        end.extend_from_slice(&(size.min(MAX32) as u32).to_le_bytes());
        end.extend_from_slice(&(start.min(MAX32) as u32).to_le_bytes());
        end.extend_from_slice(&0u16.to_le_bytes());
        self.put(&end)?;
        self.out.flush()?;
        Ok(self.out)
    }
}

/// The modification time in UTC, as the extended timestamp field (0x5455).
fn timestamp_extra(mtime: i64) -> [u8; 9] {
    let mut field = [0u8; 9];
    field[..2].copy_from_slice(&0x5455u16.to_le_bytes());
    field[2..4].copy_from_slice(&5u16.to_le_bytes());
    field[4] = 1;
    field[5..].copy_from_slice(&(mtime.clamp(0, u32::MAX as i64) as u32).to_le_bytes());
    field
}

/// MS-DOS time and date fields, in UTC, clamped to what they can hold.
fn dos_time(mtime: i64) -> (u16, u16) {
    let (y, m, d) = crate::files::civil(mtime.div_euclid(86_400));
    if y < 1980 {
        return (0, (1 << 5) | 1);
    }
    let rest = mtime.rem_euclid(86_400);
    let time = ((rest / 3600) << 11 | (rest % 3600 / 60) << 5 | ((rest % 60) / 2)) as u16;
    let date = (((y - 1980).min(127) as u32) << 9 | m << 5 | d) as u16;
    (time, date)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn writes_an_archive_that_unzip_accepts() {
        let dir = std::env::temp_dir().join(format!("gizlet-files-zip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.zip");
        let file = std::fs::File::create(&path).unwrap();
        let when = UNIX_EPOCH + Duration::from_secs(1_796_636_460);
        let mut zip = ZipWriter::new(std::io::BufWriter::new(file));
        zip.add_dir("Music", when).unwrap();
        let mut seen = 0;
        zip.add_file("Music/小王子.txt", when, 11, &mut &b"hello world"[..], &mut |n| seen += n).unwrap();
        // A file that grew after its stat: only what the stat said is written.
        zip.add_file("grown.bin", when, 3, &mut &b"abcdef"[..], &mut |_| {}).unwrap();
        zip.add_file("empty", when, 0, &mut io::empty(), &mut |_| {}).unwrap();
        zip.finish().unwrap();
        assert_eq!(seen, 11);
        if std::process::Command::new("unzip").arg("-v").output().is_err() {
            return;
        }
        let test = std::process::Command::new("unzip").arg("-t").arg(&path).output().unwrap();
        assert!(test.status.success(), "{}", String::from_utf8_lossy(&test.stdout));
        let out = std::process::Command::new("unzip").arg("-p").arg(&path).arg("grown.bin").output().unwrap();
        assert_eq!(out.stdout, b"abc");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn many_entries_get_zip64_end_records() {
        let mut zip = ZipWriter::new(Vec::new());
        for i in 0..70_000 {
            zip.add_file(&format!("f{i}"), UNIX_EPOCH, 0, &mut io::empty(), &mut |_| {}).unwrap();
        }
        let bytes = zip.finish().unwrap();
        let end = bytes.len() - 22;
        assert_eq!(&bytes[end..end + 4], &END.to_le_bytes());
        assert_eq!(&bytes[end + 8..end + 10], &0xFFFFu16.to_le_bytes());
        let locator = end - 20;
        assert_eq!(&bytes[locator..locator + 4], &LOCATOR64.to_le_bytes());
        let end64 = u64::from_le_bytes(bytes[locator + 8..locator + 16].try_into().unwrap()) as usize;
        assert_eq!(&bytes[end64..end64 + 4], &END64.to_le_bytes());
        assert_eq!(u64::from_le_bytes(bytes[end64 + 32..end64 + 40].try_into().unwrap()), 70_000);
    }

    #[test]
    fn dos_times_hold_utc_fields() {
        let (time, date) = dos_time(1_796_636_460);
        assert_eq!((time >> 11, (time >> 5) & 63, (time & 31) * 2), (9, 41, 0));
        assert_eq!(((date >> 9) + 1980, (date >> 5) & 15, date & 31), (2026, 12, 7));
        assert_eq!(dos_time(0), (0, 33));
    }
}
