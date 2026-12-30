//! Only exact manifest matches can produce files. Never give a tar extractor
//! a filesystem path or apply archive-provided types, owners or modes.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};

use flate2::bufread::GzDecoder;
use sha2::{Digest, Sha256};

use super::spec::{MAX_FILE, MAX_UNPACKED};
use super::transfer::matches_digest;
use super::{invalid, open_part, Job};

const MAX_ENTRIES: usize = 65536;
const MAX_METADATA: u64 = 64 << 10;

impl Job<'_> {
    pub(super) fn unpack(&mut self, stream: &mut dyn Read) -> io::Result<()> {
        let plan = self.plan;
        let mut wanted = HashMap::new();
        let mut left = Vec::new();
        for (i, item) in plan.items.iter().enumerate() {
            left.push(item.files.len());
            if !self.settled[i] {
                for (j, (name, _)) in item.files.iter().enumerate() {
                    wanted.entry(item.dir).or_insert_with(HashMap::new).insert(*name, (i, j));
                }
            }
        }

        let gzip = GzDecoder::new(BufReader::with_capacity(64 << 10, stream));
        // Bound *all* decoded bytes, including headers, padding and unwanted
        // members. A pack can contain many items the app already has.
        let mut tar = tar::Archive::new(gzip.take(MAX_UNPACKED + 1));
        let mut buf = vec![0; 64 << 10];
        let mut extended = None;
        // Raw mode keeps tar from allocating arbitrary long names, PAX
        // records or GNU sparse maps before we can check their lengths.
        for (index, entry) in tar.entries().map_err(invalid)?.raw(true).enumerate() {
            let mut entry = entry.map_err(invalid)?;
            let kind = entry.header().entry_type();
            if index >= MAX_ENTRIES || entry.size() > MAX_FILE {
                return Err(invalid("archive exceeds entry limits"));
            }
            if kind.is_pax_local_extensions() || kind.is_gnu_longname() {
                if extended.is_some() || entry.size() > MAX_METADATA {
                    return Err(invalid("invalid extended tar header"));
                }
                extended = Some(extended_path(&mut entry)?);
                continue;
            }
            if !kind.is_file() && !(kind.is_dir() && entry.size() == 0) {
                return Err(invalid("unsupported archive member type"));
            }
            let raw = entry.path_bytes();
            let path = extended.take().flatten();
            let name = match path.as_deref() {
                Some(path) => path,
                None => std::str::from_utf8(&raw).map_err(invalid)?,
            };
            let name = if kind.is_dir() { name.strip_suffix('/').unwrap_or(name) } else { name };
            if !super::spec::relative(name) {
                return Err(invalid("unsafe archive member path"));
            }
            if kind.is_dir() {
                continue;
            }
            // Item directories and file names can themselves have parents.
            let Some((i, j)) =
                name.match_indices('/').find_map(|(slash, _)| wanted.get_mut(&name[..slash])?.remove(&name[slash + 1..]))
            else {
                continue;
            };
            let file = &plan.items[i].files[j].1;
            if entry.size() != file.size {
                continue;
            }
            let mut part = open_part(&self.part(i, j))?;
            part.set_len(0)?;
            let mut digest = Sha256::new();
            let mut size = 0;
            loop {
                let n = entry.read(&mut buf).map_err(invalid)?;
                if n == 0 {
                    break;
                }
                size += n as u64;
                part.write_all(&buf[..n])?;
                digest.update(&buf[..n]);
            }
            if size != file.size || !matches_digest(digest, file) {
                // A bad member is missing for settlement purposes. Repair it
                // using the individual URL after checking the entire pack.
                part.set_len(0)?;
                continue;
            }
            part.sync_all()?;
            left[i] -= 1;
            if left[i] == 0 {
                self.settle(i)?;
            }
        }
        if extended.is_some() {
            return Err(invalid("unfinished extended tar header"));
        }
        // Tar stops at a zero block. Drain the gzip trailer for its CRC and
        // require EOF so a valid prefix cannot mask a truncated/bad suffix.
        let mut decoded = tar.into_inner();
        while let n @ 1.. = decoded.read(&mut buf).map_err(invalid)? {
            if decoded.limit() == 0 || buf[..n].iter().any(|&b| b != 0) {
                return Err(invalid("invalid or oversized archive trailer"));
            }
        }
        if decoded.limit() == 0 || !decoded.into_inner().into_inner().fill_buf()?.is_empty() {
            return Err(invalid("archive exceeds limits or has trailing data"));
        }
        Ok(())
    }
}

// Pocket's publisher uses POSIX PAX for non-ASCII names. Only path metadata
// is needed; sparse, size and link overrides are deliberately unsupported.
fn extended_path<R: Read>(entry: &mut tar::Entry<'_, R>) -> io::Result<Option<String>> {
    if entry.header().entry_type().is_gnu_longname() {
        let mut name = String::new();
        entry.read_to_string(&mut name).map_err(invalid)?;
        if name.ends_with('\0') {
            name.pop();
        }
        return Ok(Some(name));
    }
    let mut path = None;
    for field in entry.pax_extensions().map_err(invalid)?.into_iter().flatten() {
        let field = field.map_err(invalid)?;
        let key = field.key().map_err(invalid)?;
        if key == "path" && path.is_none() {
            path = Some(field.value().map_err(invalid)?.to_owned());
        } else if matches!(key, "path" | "linkpath" | "size") || key.starts_with("GNU.sparse.") {
            return Err(invalid("unsupported PAX override"));
        }
    }
    Ok(path)
}
