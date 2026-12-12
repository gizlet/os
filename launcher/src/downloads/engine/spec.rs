//! Parse both at admission and on recovery. No URL or path from a queue record
//! reaches the worker until the entire plan (including repairs) is valid.

use std::collections::HashSet;
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;

pub(super) const MAX_FILE: u64 = 4 << 30;
pub(super) const MAX_UNPACKED: u64 = 8 << 30;
const MAX_ITEMS: usize = 4096;
const MAX_FILES: usize = 16384;

#[derive(Deserialize)]
pub(super) struct Source<'a> {
    pub url: &'a str,
    pub size: u64,
    pub sha256: &'a str,
}

impl<'a> Source<'a> {
    fn parse(value: &'a Value) -> Result<Self, String> {
        let source = Self::deserialize(value).map_err(|_| "expected url, size and sha256")?;
        if source.size > MAX_FILE || source.sha256.len() != 64 || !source.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("invalid download size or sha256".into());
        }
        if source.url.len() > 8192 || source.url.contains(['\\', '\r', '\n', '\0']) {
            return Err("invalid download URL".into());
        }
        let url = reqwest::Url::parse(source.url).map_err(|_| "invalid download URL")?;
        #[cfg(test)]
        if url.scheme() == "file" && url.to_file_path().is_ok() {
            return Ok(source);
        }
        if !source.url.starts_with("https://") || !url.has_host() || !url.username().is_empty() || url.password().is_some() {
            return Err("expected an HTTPS URL without credentials".into());
        }
        Ok(source)
    }
}

pub(super) struct Item<'a> {
    pub dir: &'a str,
    pub files: Vec<(&'a str, Source<'a>)>,
    pub stamp: Option<(&'a str, &'a str)>,
}

pub(super) struct Plan<'a> {
    pub dest: &'a Path,
    pub single: bool,
    pub items: Vec<Item<'a>>,
    pub pack: Option<Source<'a>>,
    pub bytes: u64,
}

pub(super) fn relative(name: &str) -> bool {
    super::super::storage::relative(name) && !name.chars().any(char::is_control) && name.as_bytes().get(1) != Some(&b':')
}

fn path<'a>(value: &'a Value, key: &str) -> Result<&'a str, String> {
    // Leave room to join dest + item.dir or item.dir + file.name.
    value[key]
        .as_str()
        .filter(|s| relative(s) && s.len() <= 1024 && s.split('/').count() <= 32)
        .ok_or_else(|| format!("invalid relative path in {key}"))
}

// Two files (or two replacements) cannot target the same path or be one
// another's parent, regardless of the order in which they were submitted.
fn distinct<'a>(names: impl Iterator<Item = &'a str>) -> Result<(), String> {
    let mut seen = HashSet::new();
    for name in names {
        if !seen.insert(Path::new(name)) {
            return Err("duplicate download path".into());
        }
    }
    if seen.iter().any(|p| p.ancestors().skip(1).any(|a| seen.contains(a))) {
        return Err("overlapping download paths".into());
    }
    Ok(())
}

impl<'a> Plan<'a> {
    pub fn parse(spec: &'a Value) -> Result<Self, String> {
        let dest = Path::new(path(spec, "dest")?);
        let (pack, list) = match spec["kind"].as_str() {
            Some("file") => {
                let file = Source::parse(spec)?;
                let bytes = file.size;
                let item = Item { dir: "", files: vec![("", file)], stamp: None };
                return Ok(Self { dest, single: true, items: vec![item], pack: None, bytes });
            }
            Some("bundle") => {
                if spec.get("replace_dir").is_some_and(|replace| replace != true) {
                    return Err("bundles require directory replacement".into());
                }
                (None, std::slice::from_ref(spec))
            }
            Some("archive") if spec["format"] == "tar.gz" => {
                let items = spec["items"].as_array().ok_or("missing archive items")?;
                if items.is_empty() || items.len() > MAX_ITEMS {
                    return Err("invalid archive item count".into());
                }
                let pack = spec.get("pack").filter(|v| !v.is_null()).map(Source::parse).transpose()?;
                (pack, items.as_slice())
            }
            _ => return Err("unsupported download kind or archive format".into()),
        };
        let mut items = Vec::new();
        let mut count = 0;
        let mut bytes = 0;
        for value in list {
            let dir = if spec["kind"] == "archive" { path(value, "dir")? } else { "" };
            let stamp = match value.get("stamp") {
                Some(stamp) if !stamp.is_null() => {
                    let content = stamp["content"].as_str().filter(|s| s.len() <= 1 << 20).ok_or("invalid stamp content")?;
                    Some((path(stamp, "name")?, content))
                }
                _ => None,
            };
            let entries = value["files"].as_array().ok_or("missing download files")?;
            count += entries.len();
            if entries.is_empty() || count > MAX_FILES {
                return Err("invalid download file count".into());
            }
            let mut files = Vec::new();
            for entry in entries {
                let source = Source::parse(entry)?;
                bytes += source.size;
                if bytes > MAX_UNPACKED {
                    return Err("download exceeds the unpacked size limit".into());
                }
                files.push((path(entry, "name")?, source));
            }
            distinct(files.iter().map(|f| f.0).chain(stamp.map(|s| s.0)))?;
            items.push(Item { dir, files, stamp });
        }
        distinct(items.iter().map(|item| item.dir))?;
        Ok(Self { dest, single: false, items, pack, bytes })
    }
}
