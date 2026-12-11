//! An image's width and height from its header, for the formats raylib reads
//! (PNG, JPEG, BMP, QOI, GIF), so a picture too big to decode is turned down
//! before raylib allocates its pixels. Covers come from any app: a small JPEG
//! can say it is 16000×16000, a gigabyte once decoded.

use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

/// How far into a JPEG its frame header is looked for: past its EXIF, ICC and
/// thumbnail segments, which stay far below this. A file padded beyond it with
/// fill bytes is not read to its end.
const JPEG_SCAN_MAX: u64 = 4 << 20;

/// The width and height the image at PATH says it has; none for a file that
/// is not one of the formats, whose header is cut short, or that is not a
/// regular file. It is opened without blocking, so a FIFO an app names as
/// its cover cannot hang the caller, and checked once open.
pub fn file_dimensions(path: &Path) -> Option<(u32, u32)> {
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(path).ok()?
    };
    #[cfg(not(unix))]
    let file = std::fs::File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    // Buffered: a JPEG is walked a byte at a time between its segments.
    dimensions(BufReader::new(file))
}

/// The width and height the image READER holds says it has.
pub fn dimensions(mut reader: impl Read + Seek) -> Option<(u32, u32)> {
    let mut head = [0u8; 26];
    let n = read_up_to(&mut reader, &mut head).ok()?;
    let head = &head[..n];
    let be32 = |at: usize| head.get(at..at + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
    let le16 = |at: usize| head.get(at..at + 2).map(|b| u32::from(u16::from_le_bytes([b[0], b[1]])));
    let le32 = |at: usize| head.get(at..at + 4).map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]).unsigned_abs());
    match head {
        [0x89, b'P', b'N', b'G', ..] => Some((be32(16)?, be32(20)?)),
        [b'q', b'o', b'i', b'f', ..] => Some((be32(4)?, be32(8)?)),
        [b'G', b'I', b'F', b'8', ..] => Some((le16(6)?, le16(8)?)),
        // The DIB header's size says which: OS/2's 12 bytes keep 16-bit sizes.
        [b'B', b'M', ..] => match le32(14)? {
            12 => Some((le16(18)?, le16(20)?)),
            _ => Some((le32(18)?, le32(22)?)),
        },
        [0xff, 0xd8, ..] => {
            reader.seek(SeekFrom::Start(2)).ok()?;
            jpeg_dimensions(&mut Read::take(&mut reader, JPEG_SCAN_MAX))
        }
        _ => None,
    }
}

/// Walks a JPEG's segments, after its start marker, to the frame header.
fn jpeg_dimensions(reader: &mut impl Read) -> Option<(u32, u32)> {
    let mut byte = [0u8; 1];
    loop {
        // A marker is 0xFF, any fill bytes of 0xFF, then its code.
        reader.read_exact(&mut byte).ok()?;
        if byte[0] != 0xff {
            return None;
        }
        let mut code = 0xff;
        while code == 0xff {
            reader.read_exact(&mut byte).ok()?;
            code = byte[0];
        }
        match code {
            // Markers without a length.
            0x01 | 0xd0..=0xd7 => continue,
            // The image ended, or its data began, without a frame header.
            0xd9 | 0xda => return None,
            _ => {}
        }
        let mut length = [0u8; 2];
        reader.read_exact(&mut length).ok()?;
        let length = u16::from_be_bytes(length);
        if length < 2 {
            return None;
        }
        // Start of frame: every SOFn but DHT (C4), JPG (C8) and DAC (CC).
        if matches!(code, 0xc0..=0xcf) && !matches!(code, 0xc4 | 0xc8 | 0xcc) {
            let mut frame = [0u8; 5];
            reader.read_exact(&mut frame).ok()?;
            let height = u32::from(u16::from_be_bytes([frame[1], frame[2]]));
            let width = u32::from(u16::from_be_bytes([frame[3], frame[4]]));
            return Some((width, height));
        }
        io::copy(&mut Read::take(&mut *reader, u64::from(length) - 2), &mut io::sink()).ok()?;
    }
}

fn read_up_to(reader: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

/// Whether an image of WIDTH × HEIGHT fits in MAX pixels and is not empty.
pub fn fits(dimensions: Option<(u32, u32)>, max: u64) -> bool {
    dimensions.is_some_and(|(w, h)| w > 0 && h > 0 && u64::from(w) * u64::from(h) <= max)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn size(bytes: Vec<u8>) -> Option<(u32, u32)> {
        dimensions(Cursor::new(bytes))
    }

    #[test]
    fn reads_png_qoi_gif_and_bmp_headers() {
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, b'I', b'H', b'D', b'R'];
        png.extend_from_slice(&640u32.to_be_bytes());
        png.extend_from_slice(&480u32.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0]);
        assert_eq!(size(png), Some((640, 480)));

        let mut qoi = b"qoif".to_vec();
        qoi.extend_from_slice(&16000u32.to_be_bytes());
        qoi.extend_from_slice(&9000u32.to_be_bytes());
        qoi.extend_from_slice(&[4, 0]);
        assert_eq!(size(qoi), Some((16000, 9000)));

        let mut gif = b"GIF89a".to_vec();
        gif.extend_from_slice(&300u16.to_le_bytes());
        gif.extend_from_slice(&200u16.to_le_bytes());
        assert_eq!(size(gif), Some((300, 200)));

        let mut bmp = b"BM".to_vec();
        bmp.extend_from_slice(&[0; 12]);
        bmp.extend_from_slice(&40u32.to_le_bytes());
        bmp.extend_from_slice(&1024i32.to_le_bytes());
        bmp.extend_from_slice(&(-768i32).to_le_bytes());
        assert_eq!(size(bmp), Some((1024, 768)), "a top-down bitmap has a negative height");

        let mut os2 = b"BM".to_vec();
        os2.extend_from_slice(&[0; 12]);
        os2.extend_from_slice(&12u32.to_le_bytes());
        os2.extend_from_slice(&64u16.to_le_bytes());
        os2.extend_from_slice(&32u16.to_le_bytes());
        assert_eq!(size(os2), Some((64, 32)));
    }

    #[test]
    fn walks_jpeg_segments_to_the_frame_header() {
        let mut jpeg = vec![0xff, 0xd8];
        // JFIF, then a large EXIF segment, then fill bytes before the frame.
        jpeg.extend_from_slice(&[0xff, 0xe0, 0, 16, b'J', b'F', b'I', b'F', 0, 1, 1, 0, 0, 1, 0, 1, 0, 0]);
        let exif = vec![0u8; 30000];
        jpeg.extend_from_slice(&[0xff, 0xe1]);
        jpeg.extend_from_slice(&((exif.len() + 2) as u16).to_be_bytes());
        jpeg.extend_from_slice(&exif);
        jpeg.extend_from_slice(&[0xff, 0xff, 0xc2, 0, 11, 8]);
        jpeg.extend_from_slice(&16000u16.to_be_bytes());
        jpeg.extend_from_slice(&12000u16.to_be_bytes());
        jpeg.extend_from_slice(&[1, 1, 0x11, 0]);
        assert_eq!(size(jpeg.clone()), Some((12000, 16000)));
        assert!(!fits(size(jpeg), 4096 * 4096), "too big to decode on the handheld");

        // A Huffman table (C4) is not a frame header.
        let mut dht = vec![0xff, 0xd8, 0xff, 0xc4, 0, 4, 0, 0, 0xff, 0xc0, 0, 11, 8, 0, 100, 0, 200, 1, 1, 0x11, 0];
        assert_eq!(size(dht.clone()), Some((200, 100)));
        dht.truncate(12);
        assert_eq!(size(dht), None, "cut short");

        assert_eq!(size(vec![0xff, 0xd8, 0xff, 0xda, 0, 2]), None, "no frame before the data");
    }

    #[test]
    fn a_jpeg_is_read_only_so_far_for_its_frame_header() {
        let frame = [0xc0, 0, 11, 8, 0, 100, 0, 200, 1, 1, 0x11, 0];
        let mut padded = vec![0xff, 0xd8];
        padded.extend(std::iter::repeat_n(0xff, 100_000));
        padded.extend_from_slice(&frame);
        // From a file too, as the Now Playing page reads it.
        let dir = std::env::temp_dir().join(format!("gizlet-image-scan-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("padded.jpg");
        std::fs::write(&path, &padded).unwrap();
        assert_eq!(file_dimensions(&path), Some((200, 100)), "fill bytes before the frame are allowed");
        let _ = std::fs::remove_dir_all(&dir);

        let mut endless = vec![0xff, 0xd8];
        endless.extend(std::iter::repeat_n(0xff, JPEG_SCAN_MAX as usize + 16));
        endless.extend_from_slice(&frame);
        assert_eq!(size(endless), None, "a frame header past the limit is not looked for");
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_is_not_opened_for_its_size() {
        let dir = std::env::temp_dir().join(format!("gizlet-image-size-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fifo = dir.join("cover.jpg");
        let _ = std::fs::remove_file(&fifo);
        let name = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        // No writer: a blocking open would never return.
        assert_eq!(file_dimensions(&fifo), None);
        assert_eq!(file_dimensions(&dir), None, "nor a directory");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn other_files_have_no_size() {
        assert_eq!(size(b"<svg xmlns=".to_vec()), None);
        assert_eq!(size(Vec::new()), None);
        assert!(!fits(None, 4096 * 4096));
        assert!(!fits(Some((0, 10)), 4096 * 4096));
        assert!(fits(Some((4096, 4096)), 4096 * 4096));
    }
}
