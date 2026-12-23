use super::*;
use crate::store::sha256_hex;
use flate2::{write::GzEncoder, Compression};
use serde_json::json;
use std::sync::atomic::{AtomicU64, Ordering};

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!("download-test-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir(&path).unwrap();
        fs::create_dir(path.join("stage")).unwrap();
        Self(path)
    }

    fn stage(&self) -> PathBuf {
        self.0.join("stage")
    }

    fn source(&self, file: &str, data: &[u8]) -> Value {
        let path = self.0.join(file);
        fs::write(&path, data).unwrap();
        json!({"name": file, "url": reqwest::Url::from_file_path(path).unwrap().as_str(), "size": data.len(), "sha256": sha256_hex(data)})
    }

    fn commit(&self, src: &Path, dest: &Path) -> Result<(), String> {
        assert!(src.starts_with(self.stage()));
        assert!(spec::relative(dest.to_str().unwrap()));
        let to = self.0.join(dest);
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        fs::rename(src, to).map_err(|e| e.to_string())
    }

    fn execute(&self, spec: &Value) -> Result<(), String> {
        run(spec, &self.stage(), &|_, _, _, _| true, &|src, dest| self.commit(src, dest))
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn pack(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut tar = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    for (name, data) in entries {
        tar.append_pax_extensions([("path", name.as_bytes())]).unwrap();
        let mut header = tar::Header::new_ustar();
        header.set_size(data.len() as u64);
        header.set_cksum();
        tar.append_data(&mut header, "plain", *data).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

#[test]
fn validates_all_paths_sources_sizes_and_conflicts_before_fetching() {
    let file = json!({"name":"book.pdf", "url":"https://example.org/book", "size":1, "sha256":"A".repeat(64)});
    let spec = json!({"kind":"archive", "dest":"books", "format":"tar.gz", "items":[{"dir":"aa", "files":[file]}]});
    validate(&spec).unwrap();
    for path in ["", "..", ".", "a/../b", "/outside", "a//b", "a/./b", "a\\b", "c:\\x", "x/", "a\0x"] {
        for pointer in ["/dest", "/items/0/dir", "/items/0/files/0/name"] {
            let mut bad = spec.clone();
            *bad.pointer_mut(pointer).unwrap() = path.into();
            assert!(validate(&bad).is_err(), "{bad}");
        }
    }
    for url in ["http://example.org", "https://", "ftp://example.org", "https://a:b@example.org", "https://example.org\r\n"] {
        let mut bad = spec.clone();
        bad["items"][0]["files"][0]["url"] = url.into();
        assert!(validate(&bad).is_err());
    }
    for name in ["../stamp", "book.pdf", "book.pdf/child"] {
        let mut bad = spec.clone();
        bad["items"][0]["stamp"] = json!({"name":name, "content":"installed"});
        assert!(validate(&bad).is_err());
    }
    let mut large = file.clone();
    large["size"] = (spec::MAX_FILE + 1).into();
    assert!(validate(&json!({"kind":"bundle", "dest":"d", "files":[large]})).is_err());
    let files: Vec<_> = (0..3)
        .map(|i| {
            let mut f = file.clone();
            f["name"] = i.to_string().into();
            f["size"] = spec::MAX_FILE.into();
            f
        })
        .collect();
    assert!(validate(&json!({"kind":"bundle", "dest":"d", "files":files})).is_err());
}

#[test]
fn interrupted_http_download_resumes_and_never_appends_an_ignored_or_invalid_range() {
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    let tmp = Temp::new();
    let path = tmp.stage().join("data.part");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/data", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        for (range, response) in [
            (false, "200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nabc"),
            (true, "206 Partial Content\r\nContent-Length: 3\r\nContent-Range: bytes 3-5/6\r\nConnection: close\r\n\r\ndef"),
            (true, "200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nabcdef"),
            (true, "206 Partial Content\r\nContent-Length: 3\r\nContent-Range: bytes 0-2/6\r\nConnection: close\r\n\r\nabc"),
            (false, "200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nabcdef"),
        ] {
            let (mut stream, _) = listener.accept().unwrap();
            let headers: Vec<_> = BufReader::new(&stream).lines().map(Result::unwrap).take_while(|line| !line.is_empty()).collect();
            assert_eq!(headers.iter().any(|h| h.eq_ignore_ascii_case("range: bytes=3-")), range);
            write!(stream, "HTTP/1.1 {response}").unwrap();
            stream.flush().unwrap();
        }
    });
    let source = spec::Source { url: &url, size: 6, sha256: &sha256_hex(b"abcdef") };
    let network = Network::loopback();
    let fetch = || {
        let progress =
            Progress { done: Cell::new(0), total: Cell::new(6), settled: Cell::new(0), items: 1, report: &|_, _, _, _| true };
        network.fetch(&source, &path, &progress, |_| Ok(()))
    };
    assert!(fetch().unwrap_err().to_string().starts_with("network:"));
    assert_eq!(fs::read(&path).unwrap(), b"abc");
    for _ in 0..3 {
        fetch().unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"abcdef");
        fs::write(&path, b"abc").unwrap();
    }
    server.join().unwrap();
}

#[test]
fn no_space_reports_reserve_and_exact_shortfall() {
    check_space(RESERVE + 10, 10).unwrap();
    assert_eq!(check_space(RESERVE + 9, 10).unwrap_err().to_string(), "no_space(1)");
    assert_eq!(check_space(0, 10).unwrap_err().to_string(), format!("no_space({})", RESERVE + 10));
}

#[test]
fn staging_links_cannot_redirect_download_writes() {
    for soft in [true, false] {
        let tmp = Temp::new();
        let mut spec = tmp.source("source", b"ok");
        spec["kind"] = "file".into();
        spec["dest"] = "saved".into();
        let target = tmp.0.join("target");
        fs::write(&target, b"safe").unwrap();
        let part = tmp.stage().join("0-0.part");
        if soft {
            std::os::unix::fs::symlink(&target, &part).unwrap();
        } else {
            fs::hard_link(&target, &part).unwrap();
        }
        assert!(tmp.execute(&spec).is_err());
        assert_eq!(fs::read(target).unwrap(), b"safe");
    }
}

#[test]
fn mismatches_never_publish_and_corrupt_prefix_is_replaced() {
    let tmp = Temp::new();
    let mut spec = tmp.source("source", b"abcdef");
    spec["kind"] = "file".into();
    spec["dest"] = "saved".into();
    let mut bad = spec.clone();
    bad["sha256"] = "0".repeat(64).into();
    assert!(tmp.execute(&bad).unwrap_err().contains("sha256"));
    bad = spec.clone();
    bad["size"] = 3.into();
    assert!(tmp.execute(&bad).unwrap_err().contains("size"));
    assert!(!tmp.0.join("saved").exists());
    fs::write(tmp.stage().join("0-0.part"), b"bad").unwrap();
    tmp.execute(&spec).unwrap();
    assert_eq!(fs::read(tmp.0.join("saved")).unwrap(), b"abcdef");
}

#[test]
fn cancelled_bundle_resumes_completed_parts_and_adds_stamp_last() {
    let tmp = Temp::new();
    let mut nested = tmp.source("cover", b"cover");
    nested["name"] = "art/cover".into();
    let spec = json!({"kind":"bundle", "dest":"book", "replace_dir":true,
        "files":[nested, tmp.source("words", b"words")], "stamp":{"name":".ok", "content":"1"}});
    let result = run(&spec, &tmp.stage(), &|done, _, _, _| done < 5, &|_, _| panic!("published partial bundle"));
    assert_eq!(result.unwrap_err(), "cancelled");
    fs::remove_file(tmp.0.join("cover")).unwrap();
    tmp.execute(&spec).unwrap();
    assert_eq!(fs::read(tmp.0.join("book/art/cover")).unwrap(), b"cover");
    assert_eq!(fs::read(tmp.0.join("book/words")).unwrap(), b"words");
    assert_eq!(fs::read(tmp.0.join("book/.ok")).unwrap(), b"1");
}

#[test]
fn archive_settles_early_replays_after_restart_and_repairs_only_missing_files() {
    let tmp = Temp::new();
    let packed = pack(&[("其他/skip", b"ignored"), ("一/first", b"a"), ("two/second", b"b"), ("two/bad", b"x")]);
    let spec = json!({"kind":"archive", "dest":"library", "format":"tar.gz", "pack":tmp.source("pack", &packed),
        "items":[{"dir":"一", "files":[tmp.source("first", b"a")]},
                 {"dir":"two", "files":[tmp.source("second", b"b"), tmp.source("bad", b"c"), tmp.source("missing", b"d")]}]});
    fs::remove_file(tmp.0.join("first")).unwrap();
    fs::remove_file(tmp.0.join("second")).unwrap();
    fs::write(tmp.stage().join("pack.part"), b"torn prefix").unwrap();
    let result = run(&spec, &tmp.stage(), &|_, _, settled, _| settled == 0, &|src, dst| tmp.commit(src, dst));
    assert_eq!(result.unwrap_err(), "cancelled");
    assert_eq!(fs::read(tmp.0.join("library/一/first")).unwrap(), b"a");
    assert!(!tmp.0.join("library/two").exists());
    let latest = Cell::new((0, 0, 0, 0));
    run(
        &spec,
        &tmp.stage(),
        &|done, total, settled, count| {
            latest.set((done, total, settled, count));
            true
        },
        &|src, dest| {
            assert_eq!(dest, Path::new("library/two"));
            tmp.commit(src, dest)
        },
    )
    .unwrap();
    let (done, total, settled, count) = latest.get();
    assert_eq!((done, settled, count), (total, 2, 2));
    assert_eq!(fs::read(tmp.0.join("library/two/second")).unwrap(), b"b");
    assert_eq!(fs::read(tmp.0.join("library/two/bad")).unwrap(), b"c");
    assert_eq!(fs::read(tmp.0.join("library/two/missing")).unwrap(), b"d");
    assert!(!tmp.0.join("library/其他").exists());
}

#[test]
fn archive_without_pack_resumes_after_interrupted_promotion() {
    let tmp = Temp::new();
    let spec = json!({"kind":"archive", "dest":"library", "format":"tar.gz",
        "items":[{"dir":"a", "files":[tmp.source("item", b"data")]}]});
    let result = run(&spec, &tmp.stage(), &|_, _, _, _| true, &|src, _| {
        fs::remove_dir_all(src).unwrap();
        Err("power loss".into())
    });
    assert!(result.is_err());
    tmp.execute(&spec).unwrap();
    assert_eq!(fs::read(tmp.0.join("library/a/item")).unwrap(), b"data");
}

#[test]
fn bad_pack_digest_unsafe_names_and_links_fail_before_repair() {
    let tmp = Temp::new();
    let mut spec = json!({"kind":"archive", "format":"tar.gz", "dest":"book",
        "items":[{"dir":"wanted", "files":[tmp.source("data", b"ok")]}]});
    spec["pack"] = tmp.source("pack", &pack(&[("other/file", b"ok")]));
    spec["pack"]["sha256"] = "0".repeat(64).into();
    assert!(tmp.execute(&spec).unwrap_err().contains("sha256"));
    spec["pack"] = tmp.source("pack", &pack(&[("../danger", b"ok")]));
    assert!(tmp.execute(&spec).unwrap_err().contains("unsafe"));
    for kind in [tar::EntryType::Symlink, tar::EntryType::Link] {
        let mut tar = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(kind);
        header.set_size(0);
        tar.append_link(&mut header, "wanted/data", "../other").unwrap();
        spec["pack"] = tmp.source("pack", &tar.into_inner().unwrap().finish().unwrap());
        assert!(tmp.execute(&spec).unwrap_err().contains("member type"));
    }
    assert!(!tmp.0.join("book").exists());
}
