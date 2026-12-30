//! Uploads in 8 MiB chunks that go on after a dropped connection.
//!
//! Until its last chunk is written and synced, a file is
//! `.NAME.ID.gizlet-part` beside where it goes, which listings never show;
//! then it is renamed to its name. Each upload has its own part file, and
//! cancelling one and naming it exclude each other, so an upload cancelled
//! while its last chunk is written never names its file. Everything that
//! would make an upload fail is checked before it starts: the name, FAT32's
//! 4 GiB limit, and the room left.
//!
//! Uploads are told apart by the folder they go in, as its filesystem knows
//! it (device and inode), and their name, so two paths to one folder, such
//! as `/home` and the profile's `home`, are one destination. A page names
//! each upload with a token of its own: asking again with it, as when an
//! answer was lost, finds the upload it started. An upload no request
//! touched for [`ABANDONED`] is cancelled, and after [`TAKEOVER`] another
//! page may replace it.

use gizlet_base::network::BootInstant;
use gizlet_packages::files::{self, FsError, Result, Root};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The largest chunk a request carries.
pub const CHUNK: u64 = 8 << 20;
/// How long a finished upload still answers, for a page whose reply to the last chunk was lost.
const KEEP_DONE: Duration = Duration::from_secs(60);
/// An upload no request touched for this long is cancelled: its page went away.
pub const ABANDONED: Duration = Duration::from_secs(15 * 60);
/// An upload no request touched for this long may be replaced by another page.
pub const TAKEOVER: Duration = Duration::from_secs(30);

pub struct Upload {
    pub id: String,
    pub client: u64,
    /// What the page calls this upload; empty when it gave none.
    token: String,
    /// Absolute.
    pub path: String,
    key: Key,
    /// The device ID of its filesystem.
    dev: u64,
    /// What its filesystem keeps free for the system, which no chunk may take.
    reserve: u64,
    pub size: u64,
    replace: bool,
    name: String,
    part: String,
    dir: OwnedFd,
    /// What has been written and kept: chunks advance it once written whole.
    offset: AtomicU64,
    /// The part file, held while a chunk is written.
    file: tokio::sync::Mutex<Option<File>>,
    /// Set once cancelled, under the lock that naming the file takes too.
    cancelled: Mutex<bool>,
    /// When a request last touched it.
    last: Mutex<BootInstant>,
}

impl Upload {
    pub fn offset(&self) -> u64 {
        self.offset.load(Ordering::SeqCst)
    }

    pub fn remaining(&self) -> u64 {
        self.size - self.offset()
    }

    /// A request asked about it, or bytes of it arrived.
    pub fn touch(&self) {
        *self.last.lock().unwrap() = BootInstant::now();
    }

    fn idle(&self) -> Duration {
        self.last.lock().unwrap().elapsed()
    }

    /// Whether a chunk is being written now.
    fn writing(&self) -> bool {
        self.file.try_lock().is_err()
    }

    /// Writes `data` at `start`, which must be the offset reached so far.
    /// Returns the new offset and whether the file is complete and named.
    /// The write runs on a task of its own, so a request that goes away
    /// meanwhile loses neither the part file nor the offset.
    pub async fn write(self: &Arc<Upload>, start: u64, data: bytes::Bytes) -> std::result::Result<(u64, bool), WriteError> {
        let upload = self.clone();
        tokio::spawn(async move { upload.write_now(start, data).await })
            .await
            .unwrap_or_else(|e| Err(WriteError::Fs(FsError::Io(e.to_string()))))
    }

    async fn write_now(self: Arc<Upload>, start: u64, data: bytes::Bytes) -> std::result::Result<(u64, bool), WriteError> {
        self.touch();
        let mut slot = self.file.lock().await;
        let offset = self.offset();
        if start != offset {
            return Err(WriteError::Offset(offset));
        }
        if start + data.len() as u64 > self.size {
            return Err(WriteError::Fs(FsError::Invalid("the chunk goes past the file's size".into())));
        }
        let Some(file) = slot.take() else { return Err(WriteError::Fs(FsError::NotFound("the upload is finished".into()))) };
        let upload = self.clone();
        let (file, result) = tokio::task::spawn_blocking(move || {
            // Other writers share the partition: the reserve is checked again
            // before every chunk.
            let room = if upload.reserve == 0 {
                Ok(())
            } else {
                files::space_of(upload.dir.as_raw_fd()).map_err(|e| FsError::from_io(e, &upload.path)).and_then(|space| {
                    if space.free < data.len() as u64 + upload.reserve {
                        Err(FsError::Space(format!("no room left for {} on the handheld", upload.path)))
                    } else {
                        Ok(())
                    }
                })
            };
            if let Err(error) = room {
                return (file, Err(error));
            }
            let result = file.write_all_at(&data, start).map(|()| start + data.len() as u64).map_err(|e| FsError::from_io(e, &upload.path));
            let result = result.and_then(|end| if end == upload.size { upload.finish(&file).map(|()| end) } else { Ok(end) });
            (file, result)
        })
        .await
        .map_err(|e| WriteError::Fs(FsError::Io(e.to_string())))?;
        self.touch();
        let end = match result {
            Ok(end) => end,
            Err(error) => {
                // A failed write keeps the file for the chunk to be sent again.
                *slot = Some(file);
                return Err(WriteError::Fs(error));
            }
        };
        self.offset.store(end, Ordering::SeqCst);
        let done = end == self.size;
        if !done {
            *slot = Some(file);
        }
        Ok((end, done))
    }

    /// Syncs the complete part file and gives it its name.
    fn finish(&self, file: &File) -> Result<()> {
        file.sync_all().map_err(|e| FsError::from_io(e, &self.path))?;
        self.name_it(file)
    }

    /// Gives the part file, `file`, its name, once the part's name still names `file`: in a
    /// folder apps can write, one could have swapped it for a link meanwhile.
    fn name_it(&self, file: &File) -> Result<()> {
        let cancelled = self.cancelled.lock().unwrap();
        if *cancelled {
            return Err(FsError::NotFound(format!("the upload of {} was cancelled", self.path)));
        }
        let _names = files::NAMES.lock().unwrap();
        let dir = self.dir.as_raw_fd();
        let ours = files::fstat(file.as_raw_fd()).map_err(|e| FsError::from_io(e, &self.path))?;
        match files::stat_at(dir, &self.part) {
            Ok(part) if part.file && !part.link && (part.dev, part.ino) == (ours.dev, ours.ino) => {}
            _ => return Err(FsError::Invalid(format!("the upload of {} was changed on the handheld while it was sent", self.path))),
        }
        // Inspect destination without following symlinks so a symlink planted by an app cannot
        // donate another file's owner/mode or trick replacement into checking the link target.
        let existing_regular = match files::stat_at(dir, &self.name) {
            Ok(existing) if existing.dir => return Err(FsError::Exists(format!("{} is a folder", self.path))),
            Ok(_) if !self.replace => return Err(FsError::Exists(format!("{} already exists", self.path))),
            Ok(existing) if existing.file && !existing.link => Some(existing),
            _ => None,
        };
        files::apply_upload_perms(dir, file.as_raw_fd(), existing_regular.as_ref())
            .map_err(|e| FsError::from_io(e, &self.path))?;
        let named = if self.replace { files::rename_at(dir, &self.part, &self.name) } else { files::rename_noreplace_at(dir, &self.part, &self.name) };
        named.map_err(|e| FsError::from_io(e, &self.path))?;
        unsafe { libc::fsync(dir) };
        Ok(())
    }

    fn discard(&self) {
        let mut cancelled = self.cancelled.lock().unwrap();
        *cancelled = true;
        let _ = files::unlink_at(self.dir.as_raw_fd(), &self.part, false);
    }
}

#[derive(Debug)]
pub enum WriteError {
    /// The chunk did not start where the upload is: it is at this offset.
    Offset(u64),
    Fs(FsError),
}

/// Where an upload goes: its folder's device and inode, and its name as the
/// filesystem tells names apart (FAT32, exFAT and NTFS take `A.gba` and
/// `a.gba` for the same file).
pub type Key = (u64, u64, String);

pub fn key(kind: files::FsKind, dir: &files::Stat, name: &str) -> Key {
    (dir.dev, dir.ino, if kind.windows_names() { name.to_lowercase() } else { name.to_string() })
}

#[derive(Default)]
struct Table {
    uploads: HashMap<String, Arc<Upload>>,
    /// Destinations an upload is being set up for, their filesystem and
    /// size: taken before the part file is made, so two requests never share one.
    reserved: HashMap<Key, (u64, u64)>,
    /// Counts [`Uploads::cancel_all`], so an upload set up meanwhile is thrown away.
    epoch: u64,
}

/// `.NAME.ID.gizlet-part`, or `.ID.gizlet-part` for a name too long for that.
fn part_name(name: &str, id: &str) -> String {
    let part = format!(".{name}.{id}{}", files::PART_SUFFIX);
    if part.len() <= 255 { part } else { format!(".{id}{}", files::PART_SUFFIX) }
}

/// Whether `id` is an upload ID: `u` and twelve hexadecimal digits.
fn is_id(id: &str) -> bool {
    id.len() == 13 && id.starts_with('u') && id[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

/// The upload ID in `file` if it is a part file of an upload to `name`:
/// `.NAME.ID.gizlet-part`, or `.ID.gizlet-part` where `name` is too long for
/// that, which any upload with a name that long in the folder may have made.
fn part_id<'a>(file: &'a str, name: &str) -> Option<&'a str> {
    let inner = file.strip_prefix('.')?.strip_suffix(files::PART_SUFFIX)?;
    let id = if part_name(name, "u000000000000").starts_with(&format!(".{name}.")) {
        inner.strip_prefix(name)?.strip_prefix('.')?
    } else {
        inner
    };
    is_id(id).then_some(id)
}

/// A part file only that old is left by a service that stopped: one of a
/// short name may be another long-named upload's being set up just now.
const STALE_SHORT: Duration = Duration::from_secs(120);

/// The uploads in progress, and those finished in the last minute.
#[derive(Default)]
pub struct Uploads {
    table: Mutex<Table>,
    /// Finished uploads: their client and size, and when they finished.
    done: Mutex<HashMap<String, (u64, u64, BootInstant)>>,
}

pub struct Created {
    pub upload: Arc<Upload>,
    /// An empty file is complete as soon as it is created.
    pub done: bool,
}

impl Uploads {
    /// Checks and starts an upload of `size` bytes to the absolute `path`,
    /// for `client`, which calls it `token`.
    #[allow(clippy::too_many_arguments)]
    pub fn create(&self, root: &Root, path: &str, size: u64, replace: bool, client: u64, token: &str) -> Result<Created> {
        let parts = files::split(path)?;
        let Some((name, folder)) = parts.split_last() else { return Err(FsError::Invalid("no file named".into())) };
        let path = files::shown(&parts);
        // What needs nothing made: the name, and the size the filesystem takes.
        {
            let near = root.nearest_dir(folder)?;
            let kind = files::space_of(near.as_raw_fd()).map_err(|e| FsError::from_io(e, &path))?.kind;
            files::check_name(kind, name)?;
            if let Some(max) = kind.max_file().filter(|max| size > *max) {
                return Err(FsError::TooLarge(format!("{path} is on {}: files can be at most {max} bytes", kind.label())));
            }
        }
        let dir = root.make_dirs(folder)?;
        let space = files::space_of(dir.as_raw_fd()).map_err(|e| FsError::from_io(e, &path))?;
        let here = files::fstat(dir.as_raw_fd()).map_err(|e| FsError::from_io(e, &path))?;
        let key = key(space.kind, &here, name);
        let reserve = root.reserve_for(space.dev);
        let (epoch, active) = {
            let mut table = self.table.lock().unwrap();
            if table.reserved.contains_key(&key) {
                return Err(FsError::Exists(format!("{path} is being uploaded already")));
            }
            let holder = table.uploads.values().find(|u| u.key == key).cloned();
            if let Some(holder) = holder {
                let again = holder.client == client && !token.is_empty() && holder.token == token;
                if again && holder.size == size {
                    // Asked again, as when the answer to the first request was lost.
                    holder.touch();
                    return Ok(Created { upload: holder, done: false });
                }
                // The same upload with a file of another size starts over; another
                // one replaces it only once nothing has come for it for a while.
                if !again && !(replace && holder.idle() >= TAKEOVER && !holder.writing()) {
                    return Err(FsError::Exists(format!("{path} is being uploaded already")));
                }
                table.uploads.remove(&holder.id);
                holder.discard();
            }
            // The destination is this request's from here on, with no room counted yet.
            table.reserved.insert(key.clone(), (space.dev, 0));
            (table.epoch, table.uploads.keys().cloned().collect::<HashSet<String>>())
        };
        // Part files a service that lost power left for this name go first, so
        // their bytes count as free; those of uploads in progress stay.
        if let Ok(names) = files::names(dir.as_raw_fd()) {
            let long = !part_name(name, "u000000000000").starts_with(&format!(".{name}."));
            let old = |file: &str| files::stat_at(dir.as_raw_fd(), file).ok()
                .and_then(|st| st.modified.elapsed().ok()).is_some_and(|age| age >= STALE_SHORT);
            for stale in names.iter().filter(|n| part_id(n, name).is_some_and(|id| !active.contains(id)) && (!long || old(n))) {
                let _ = files::unlink_at(dir.as_raw_fd(), stale, false);
            }
        }
        let free = files::space_of(dir.as_raw_fd()).map(|s| s.free).unwrap_or(space.free);
        {
            let mut table = self.table.lock().unwrap();
            let uploading: u64 = table.uploads.values().filter(|u| u.dev == space.dev).map(|u| u.remaining()).sum();
            let reserved: u64 = table.reserved.iter().filter(|(k, (dev, _))| **k != key && *dev == space.dev).map(|(_, (_, size))| *size).sum();
            let pending = uploading.saturating_add(reserved);
            if size.saturating_add(pending).saturating_add(reserve) > free {
                table.reserved.remove(&key);
                let free = free.saturating_sub(reserve).saturating_sub(pending);
                return Err(FsError::Space(format!("{path} needs {size} bytes and {free} are free")));
            }
            table.reserved.insert(key.clone(), (space.dev, size));
        }
        let created = Self::start(dir, &path, name, size, replace, (client, token), key.clone(), (space.dev, reserve));
        let mut table = self.table.lock().unwrap();
        table.reserved.remove(&key);
        let created = created?;
        if table.epoch != epoch && !created.done {
            // The service is stopping.
            created.upload.discard();
            return Err(FsError::NotFound(format!("the upload of {path} was cancelled")));
        }
        if !created.done {
            table.uploads.insert(created.upload.id.clone(), created.upload.clone());
        }
        Ok(created)
    }

    /// Makes the part file in `dir` for an upload whose destination is reserved.
    #[allow(clippy::too_many_arguments)]
    fn start(dir: OwnedFd, path: &str, name: &str, size: u64, replace: bool, (client, token): (u64, &str), key: Key, (dev, reserve): (u64, u64)) -> Result<Created> {
        match files::stat_at(dir.as_raw_fd(), name) {
            Ok(existing) if existing.dir => return Err(FsError::Exists(format!("{path} is a folder"))),
            Ok(_) if !replace => return Err(FsError::Exists(format!("{path} already exists"))),
            _ => {}
        }
        let id = format!("u{}", super::hex(&super::random(6)));
        let part = part_name(name, &id);
        let file = files::create_private_new_at(dir.as_raw_fd(), &part).map_err(|e| FsError::from_io(e, path))?;
        let upload = Arc::new(Upload {
            id,
            client,
            token: token.to_string(),
            path: path.to_string(),
            key,
            dev,
            reserve,
            size,
            replace,
            name: name.to_string(),
            part,
            dir,
            offset: AtomicU64::new(0),
            file: tokio::sync::Mutex::new(Some(file)),
            cancelled: Mutex::new(false),
            last: Mutex::new(BootInstant::now()),
        });
        if size == 0 {
            let named = match upload.file.try_lock() {
                Ok(slot) => match slot.as_ref() {
                    Some(file) => upload.name_it(file),
                    None => Err(FsError::NotFound("the upload is finished".into())),
                },
                Err(_) => Err(FsError::Io("the upload is busy".into())),
            };
            if let Err(error) = named {
                upload.discard();
                return Err(error);
            }
            return Ok(Created { upload, done: true });
        }
        Ok(Created { upload, done: false })
    }

    pub fn get(&self, id: &str) -> Option<Arc<Upload>> {
        self.table.lock().unwrap().uploads.get(id).cloned()
    }

    /// Moves a complete upload to those that answer for a minute more.
    pub fn finished(&self, id: &str) {
        let Some(upload) = self.table.lock().unwrap().uploads.remove(id) else { return };
        let mut done = self.done.lock().unwrap();
        done.retain(|_, (_, _, at)| at.elapsed() < KEEP_DONE);
        done.insert(id.to_string(), (upload.client, upload.size, BootInstant::now()));
    }

    /// The size of `client`'s upload `id` if it finished in the last minute.
    pub fn completed(&self, id: &str, client: u64) -> Option<u64> {
        self.done.lock().unwrap().get(id).filter(|(c, _, at)| *c == client && at.elapsed() < KEEP_DONE).map(|(_, size, _)| *size)
    }

    /// Stops an upload and deletes its part file.
    pub fn cancel(&self, id: &str) -> Option<Arc<Upload>> {
        let upload = self.table.lock().unwrap().uploads.remove(id)?;
        upload.discard();
        Some(upload)
    }

    /// Cancels the uploads no request touched for `after`, but any writing a
    /// chunk now, deleting their part files; returns their IDs.
    pub fn expire(&self, after: Duration) -> Vec<String> {
        let gone: Vec<Arc<Upload>> = {
            let mut table = self.table.lock().unwrap();
            let ids: Vec<String> = table.uploads.values().filter(|u| u.idle() >= after && !u.writing()).map(|u| u.id.clone()).collect();
            ids.iter().filter_map(|id| table.uploads.remove(id)).collect()
        };
        gone.iter().map(|upload| {
            upload.discard();
            upload.id.clone()
        }).collect()
    }

    /// Stops every upload, deleting their part files; returns their IDs.
    pub fn cancel_all(&self) -> Vec<String> {
        let uploads: Vec<Arc<Upload>> = {
            let mut table = self.table.lock().unwrap();
            table.epoch += 1;
            table.uploads.drain().map(|(_, u)| u).collect()
        };
        uploads.iter().map(|upload| {
            upload.discard();
            upload.id.clone()
        }).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;

    fn temp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("gizlet-remote-up-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
    }

    fn parts_in(dir: &std::path::Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.ends_with(files::PART_SUFFIX)).collect();
        names.sort();
        names
    }

    #[test]
    fn chunks_resume_from_the_offset_kept_and_the_file_appears_when_complete() {
        let root = temp("resume");
        let place = Root::new(root.clone());
        let uploads = Uploads::default();
        let created = uploads.create(&place, "/roms/gba/a.gba", 6, false, 1, "t").unwrap();
        assert!(!created.done);
        let upload = created.upload;
        let part = root.join(format!("roms/gba/.a.gba.{}.gizlet-part", upload.id));
        assert!(part.is_file());
        runtime().block_on(async {
            assert_eq!(upload.write(0, Bytes::from_static(b"abc")).await.unwrap(), (3, false));
            // A chunk sent again after a dropped answer is refused with where to go on from.
            assert!(matches!(upload.write(0, Bytes::from_static(b"abc")).await, Err(WriteError::Offset(3))));
            assert!(!root.join("roms/gba/a.gba").exists());
            assert_eq!(upload.write(3, Bytes::from_static(b"def")).await.unwrap(), (6, true));
        });
        assert_eq!(std::fs::read(root.join("roms/gba/a.gba")).unwrap(), b"abcdef");
        assert!(!part.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn a_part_file_swapped_for_a_link_never_changes_what_the_link_names() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp("swap");
        std::fs::create_dir_all(root.join("home")).unwrap();
        // A file the upload replaces, executable, and a file elsewhere an app would like to make writable.
        std::fs::write(root.join("home/run.sh"), "old").unwrap();
        std::fs::set_permissions(root.join("home/run.sh"), std::fs::Permissions::from_mode(0o777)).unwrap();
        std::fs::write(root.join("launcher-start"), "root's").unwrap();
        std::fs::set_permissions(root.join("launcher-start"), std::fs::Permissions::from_mode(0o700)).unwrap();
        let uploads = Uploads::default();
        let upload = uploads.create(&Root::new(root.clone()), "/home/run.sh", 3, true, 1, "t").unwrap().upload;
        let part = root.join(format!("home/.run.sh.{}.gizlet-part", upload.id));
        // While it is sent, the app puts a link to the other file where the part was.
        std::fs::rename(&part, root.join("home/kept-part")).unwrap();
        std::os::unix::fs::symlink(root.join("launcher-start"), &part).unwrap();
        let written = runtime().block_on(upload.write(0, Bytes::from_static(b"new")));
        assert!(written.is_err(), "{written:?}");
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&root.join("launcher-start")), 0o700, "the link's target keeps its mode");
        assert_eq!(std::fs::read(root.join("home/run.sh")).unwrap(), b"old", "nothing was published");
        assert_eq!(mode(&root.join("home/kept-part")), 0o600, "the swapped-out staging file stayed private");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_chunk_is_kept_when_its_request_goes_away_while_it_is_written() {
        let root = temp("dropped");
        let uploads = Uploads::default();
        let upload = uploads.create(&Root::new(root.clone()), "/a.bin", 6, false, 1, "t").unwrap().upload;
        runtime().block_on(async {
            // The request is polled once, so the write starts, then dropped as a closed connection drops it.
            tokio::select! {
                biased;
                _ = upload.write(0, Bytes::from_static(b"abc")) => panic!("the write should still be running"),
                () = std::future::ready(()) => {}
            }
            for _ in 0..100 {
                if upload.offset() == 3 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(upload.offset(), 3, "the chunk was kept");
            assert_eq!(upload.write(3, Bytes::from_static(b"def")).await.unwrap(), (6, true), "and the file too");
        });
        assert_eq!(std::fs::read(root.join("a.bin")).unwrap(), b"abcdef");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn checks_names_existing_files_and_room_before_starting() {
        let root = temp("checks");
        std::fs::write(root.join("song.mp3"), "old").unwrap();
        let mut place = Root::new(root.clone());
        let uploads = Uploads::default();
        assert_eq!(uploads.create(&place, "/song.mp3", 3, false, 1, "").err().unwrap().code(), "exists");
        assert_eq!(uploads.create(&place, "/../x", 3, false, 1, "").err().unwrap().code(), "invalid");
        assert_eq!(uploads.create(&place, "/huge.iso", u64::MAX / 2, false, 1, "").err().unwrap().code(), "space");
        // A reserve that takes the whole disk leaves no room for one byte.
        place.reserve = u64::MAX / 4;
        place.reserve_dev = Some(std::fs::metadata(&root).map(|m| std::os::unix::fs::MetadataExt::dev(&m)).unwrap());
        assert_eq!(uploads.create(&place, "/one.bin", 1, false, 1, "").err().unwrap().code(), "space");
        place.reserve = 0;
        let replacing = uploads.create(&place, "/song.mp3", 3, true, 1, "").unwrap().upload;
        assert_eq!(uploads.create(&place, "/song.mp3", 3, true, 2, "").err().unwrap().code(), "exists", "already being uploaded");
        runtime().block_on(async { replacing.write(0, Bytes::from_static(b"new")).await.unwrap() });
        assert_eq!(std::fs::read(root.join("song.mp3")).unwrap(), b"new");
        let empty = uploads.create(&place, "/empty.txt", 0, false, 1, "").unwrap();
        assert!(empty.done && root.join("empty.txt").is_file());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn two_requests_for_one_destination_never_share_a_part_file() {
        let root = temp("race");
        let place = Root::new(root.clone());
        let uploads = Arc::new(Uploads::default());
        for round in 0..20 {
            let path = format!("/roms/r{round}/a.gba");
            let barrier = Arc::new(std::sync::Barrier::new(4));
            // Four browsers: one asking again would get its own upload back, by design.
            let made: Vec<bool> = (0..4).map(|client| {
                let (uploads, place, path, barrier) = (uploads.clone(), place.clone(), path.clone(), barrier.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    uploads.create(&place, &path, 4, true, client, "t").is_ok()
                })
            }).collect::<Vec<_>>().into_iter().map(|t| t.join().unwrap()).collect();
            assert_eq!(made.iter().filter(|ok| **ok).count(), 1, "round {round}: {made:?}");
        }
        // A part file a service that lost power left is replaced, not shared.
        std::fs::create_dir_all(root.join("stale")).unwrap();
        std::fs::write(root.join("stale/.b.bin.u0123456789ab.gizlet-part"), "old bytes").unwrap();
        std::fs::write(root.join("stale/.b.bin.notes.gizlet-part"), "kept").unwrap();
        let fresh = uploads.create(&place, "/stale/b.bin", 3, false, 1, "").unwrap().upload;
        runtime().block_on(async { fresh.write(0, Bytes::from_static(b"new")).await.unwrap() });
        assert_eq!(std::fs::read(root.join("stale/b.bin")).unwrap(), b"new");
        assert!(!root.join("stale/.b.bin.u0123456789ab.gizlet-part").exists(), "a stale part file goes");
        assert!(root.join("stale/.b.bin.notes.gizlet-part").exists(), "only part files of uploads");
        // FAT32, exFAT and NTFS take names whatever their case.
        let dir = files::fstat(place.open_root().unwrap().as_raw_fd()).unwrap();
        assert_eq!(key(files::FsKind::Fat32, &dir, "A.gba"), key(files::FsKind::Fat32, &dir, "a.GBA"));
        assert_ne!(key(files::FsKind::Ext4, &dir, "A.gba"), key(files::FsKind::Ext4, &dir, "a.gba"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_long_name_s_short_part_file_is_cleaned_once_old() {
        let root = temp("long");
        let place = Root::new(root.clone());
        let uploads = Uploads::default();
        let long = format!("{}.bin", "x".repeat(240));
        let stale = root.join(".u0123456789ab.gizlet-part");
        let fresh = root.join(".u0123456789cd.gizlet-part");
        std::fs::write(&stale, "old bytes").unwrap();
        std::fs::write(&fresh, "being set up").unwrap();
        let old = std::time::SystemTime::now() - STALE_SHORT - Duration::from_secs(1);
        std::fs::File::options().write(true).open(&stale).unwrap().set_modified(old).unwrap();
        let upload = uploads.create(&place, &format!("/{long}"), 3, false, 1, "").unwrap().upload;
        assert!(!stale.exists(), "left by a service that stopped");
        assert!(fresh.exists(), "maybe another upload's, just made");
        assert!(root.join(format!(".{}.gizlet-part", upload.id)).exists());
        assert_eq!(part_id(".u0123456789ab.gizlet-part", &long), Some("u0123456789ab"));
        assert_eq!(part_id(".u0123456789ab.gizlet-part", "a.bin"), None, "a short name's parts carry it");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn two_paths_to_one_folder_are_one_destination() {
        let root = temp("alias");
        std::fs::create_dir(root.join("music")).unwrap();
        std::os::unix::fs::symlink("music", root.join("tunes")).unwrap();
        let place = Root::new(root.clone());
        let uploads = Uploads::default();
        let first = uploads.create(&place, "/music/a.bin", 3, true, 1, "a").unwrap().upload;
        assert_eq!(uploads.create(&place, "/tunes/a.bin", 3, true, 2, "b").err().unwrap().code(), "exists");
        assert_eq!(parts_in(&root.join("music")), [format!(".a.bin.{}.gizlet-part", first.id)], "the first upload's part file stays");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn two_files_from_one_page_are_two_uploads() {
        let root = temp("tokens");
        let place = Root::new(root.clone());
        let uploads = Uploads::default();
        let first = uploads.create(&place, "/a.bin", 6, true, 1, "first").unwrap().upload;
        // Another file of the same size for the same place: not the first one's upload.
        assert_eq!(uploads.create(&place, "/a.bin", 6, true, 1, "second").err().unwrap().code(), "exists");
        assert_eq!(uploads.create(&place, "/a.bin", 6, true, 1, "first").unwrap().upload.id, first.id);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn an_upload_cancelled_while_its_last_chunk_is_written_never_names_its_file() {
        let root = temp("cancel-race");
        let place = Root::new(root.clone());
        let uploads = Uploads::default();
        let old = uploads.create(&place, "/a.bin", 3, true, 1, "old").unwrap().upload;
        // Cancelled: its destination is free, and another upload takes it at once.
        uploads.cancel(&old.id);
        let new = uploads.create(&place, "/a.bin", 3, true, 1, "new").unwrap().upload;
        assert_ne!(part_name("a.bin", &old.id), part_name("a.bin", &new.id), "never the same part file");
        runtime().block_on(async {
            new.write(0, Bytes::from_static(b"new")).await.unwrap();
            // The old request's last chunk lands after: it cannot name its file over the new one.
            assert!(old.write(0, Bytes::from_static(b"old")).await.is_err());
        });
        assert_eq!(std::fs::read(root.join("a.bin")).unwrap(), b"new");
        let names: Vec<String> = std::fs::read_dir(&root).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        assert_eq!(names, ["a.bin"], "no part file left");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn asking_again_gets_the_same_upload_and_cancelling_all_ends_those_being_made() {
        let root = temp("again");
        let place = Root::new(root.clone());
        let uploads = Uploads::default();
        let first = uploads.create(&place, "/a.bin", 6, false, 1, "t").unwrap().upload;
        runtime().block_on(async { first.write(0, Bytes::from_static(b"abc")).await.unwrap() });
        // The answer was lost: the browser asks again and goes on from where it was.
        let again = uploads.create(&place, "/a.bin", 6, false, 1, "t").unwrap().upload;
        assert_eq!((again.id.as_str(), again.offset()), (first.id.as_str(), 3));
        assert_eq!(uploads.create(&place, "/a.bin", 6, true, 2, "t").err().unwrap().code(), "exists", "another browser");
        // The same upload with a file of another size starts over.
        let other = uploads.create(&place, "/a.bin", 9, false, 1, "t").unwrap().upload;
        assert_ne!(other.id, first.id);
        assert!(uploads.get(&first.id).is_none());
        // An upload being set up while every upload is cancelled is not kept.
        let epoch = uploads.table.lock().unwrap().epoch;
        uploads.cancel_all();
        assert_eq!(uploads.table.lock().unwrap().epoch, epoch + 1);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn an_upload_its_page_left_is_replaced_then_expires() {
        let root = temp("abandoned");
        let place = Root::new(root.clone());
        let uploads = Uploads::default();
        let left = uploads.create(&place, "/a.bin", 6, true, 1, "a").unwrap().upload;
        // The page was reloaded: it has another client and asks to replace the file.
        assert_eq!(uploads.create(&place, "/a.bin", 6, true, 2, "b").err().unwrap().code(), "exists", "not while it may still go on");
        *left.last.lock().unwrap() -= TAKEOVER;
        assert_eq!(uploads.create(&place, "/a.bin", 6, false, 2, "b").err().unwrap().code(), "exists", "only to replace it");
        let taken = uploads.create(&place, "/a.bin", 6, true, 2, "b").unwrap().upload;
        assert!(uploads.get(&left.id).is_none());
        assert_eq!(parts_in(&root), [format!(".a.bin.{}.gizlet-part", taken.id)]);
        // Nothing comes for it either: it is cancelled after a while, and its part file goes.
        assert!(uploads.expire(ABANDONED).is_empty());
        *taken.last.lock().unwrap() -= ABANDONED;
        assert_eq!(uploads.expire(ABANDONED), [taken.id.clone()]);
        assert!(uploads.get(&taken.id).is_none() && parts_in(&root).is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_file_replaced_keeps_its_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp("mode");
        std::fs::write(root.join("run.sh"), "old").unwrap();
        std::fs::set_permissions(root.join("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let uploads = Uploads::default();
        let upload = uploads.create(&Root::new(root.clone()), "/run.sh", 3, true, 1, "").unwrap().upload;
        runtime().block_on(async { upload.write(0, Bytes::from_static(b"new")).await.unwrap() });
        assert_eq!(std::fs::read(root.join("run.sh")).unwrap(), b"new");
        assert_eq!(std::fs::metadata(root.join("run.sh")).unwrap().permissions().mode() & 0o777, 0o755);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn staging_is_private_setid_bits_are_stripped_and_target_symlinks_are_not_followed() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp("staging-hardening");
        let place = Root::new(root.clone());
        let uploads = Uploads::default();

        // Part file starts private (0600) while uploading, becomes 0644 on completion.
        let up = uploads.create(&place, "/fresh.bin", 3, false, 1, "").unwrap().upload;
        let part = root.join(format!(".fresh.bin.{}.gizlet-part", up.id));
        assert_eq!(std::fs::metadata(&part).unwrap().permissions().mode() & 0o7777, 0o600);
        runtime().block_on(async { up.write(0, Bytes::from_static(b"abc")).await.unwrap() });
        assert_eq!(std::fs::metadata(root.join("fresh.bin")).unwrap().permissions().mode() & 0o7777, 0o644);

        // Replacing a symlink replaces the link itself without copying its target's mode.
        let target = root.join("priv-target");
        std::fs::write(&target, "secret").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o700)).unwrap();
        let link = root.join("link.bin");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let up = uploads.create(&place, "/link.bin", 3, true, 1, "").unwrap().upload;
        runtime().block_on(async { up.write(0, Bytes::from_static(b"xyz")).await.unwrap() });
        let meta = std::fs::symlink_metadata(&link).unwrap();
        assert!(!meta.file_type().is_symlink(), "symlink must be replaced, not followed");
        assert_eq!(meta.permissions().mode() & 0o7777, 0o644, "must not copy symlink target's 0700 mode");
        assert_eq!(std::fs::read(&target).unwrap(), b"secret", "symlink target stays untouched");

        // Special mode bits (sticky/setgid/setuid) are stripped when replacing a regular file.
        let sticky = root.join("sticky.sh");
        std::fs::write(&sticky, "old").unwrap();
        std::fs::set_permissions(&sticky, std::fs::Permissions::from_mode(0o1755)).unwrap();
        let up = uploads.create(&place, "/sticky.sh", 3, true, 1, "").unwrap().upload;
        runtime().block_on(async { up.write(0, Bytes::from_static(b"new")).await.unwrap() });
        assert_eq!(std::fs::metadata(&sticky).unwrap().permissions().mode() & 0o7777, 0o755);

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_chunk_that_would_take_the_system_reserve_is_refused() {
        let root = temp("reserve");
        let place = Root::new(root.clone());
        let uploads = Uploads::default();
        let upload = uploads.create(&place, "/a.bin", 3, false, 1, "").unwrap().upload;
        // Someone else filled the disk since the upload started.
        let squeezed = Arc::new(Upload { reserve: u64::MAX / 4, ..clone_for_test(&upload) });
        let error = runtime().block_on(async { squeezed.write(0, Bytes::from_static(b"abc")).await }).unwrap_err();
        assert!(matches!(error, WriteError::Fs(FsError::Space(_))), "{error:?}");
        let _ = std::fs::remove_dir_all(root);
    }

    fn clone_for_test(upload: &Upload) -> Upload {
        let file = std::fs::File::open("/dev/null").unwrap();
        Upload {
            id: upload.id.clone(),
            client: upload.client,
            token: upload.token.clone(),
            path: upload.path.clone(),
            key: upload.key.clone(),
            dev: upload.dev,
            reserve: upload.reserve,
            size: upload.size,
            replace: upload.replace,
            name: upload.name.clone(),
            part: upload.part.clone(),
            dir: upload.dir.try_clone().unwrap(),
            offset: AtomicU64::new(0),
            file: tokio::sync::Mutex::new(Some(file)),
            cancelled: Mutex::new(false),
            last: Mutex::new(BootInstant::now()),
        }
    }

    #[test]
    fn cancelling_deletes_the_part_file() {
        let root = temp("cancel");
        let place = Root::new(root.clone());
        let uploads = Uploads::default();
        let a = uploads.create(&place, "/a.bin", 10, false, 1, "").unwrap().upload;
        let c = uploads.create(&place, "/b/c.bin", 10, false, 1, "").unwrap().upload;
        assert!(uploads.cancel(&a.id).is_some());
        assert!(!root.join(format!(".a.bin.{}.gizlet-part", a.id)).exists());
        assert_eq!(uploads.cancel_all().len(), 1);
        assert!(!root.join(format!("b/.c.bin.{}.gizlet-part", c.id)).exists());
        let _ = std::fs::remove_dir_all(root);
    }
}
