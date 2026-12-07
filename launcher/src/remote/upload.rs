//! Uploads in 8 MiB chunks that go on after a dropped connection.
//!
//! Until its last chunk is written and synced, a file is
//! `.NAME.ID.gizlet-part` beside where it goes, which listings never show;
//! then it is renamed to its name. Each upload has its own part file, and
//! cancelling one and naming it exclude each other, so an upload cancelled
//! while its last chunk is written never names its file. Everything that would make an upload fail is checked before it
//! starts: the name, FAT32's 4 GiB limit, and the room left.

use super::fs::{self, FsError, Result, Root};
use std::collections::HashMap;
use std::fs::File;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// The largest chunk a request carries.
pub const CHUNK: u64 = 8 << 20;
/// How long a finished upload still answers, for a page whose reply to the last chunk was lost.
const KEEP_DONE: std::time::Duration = std::time::Duration::from_secs(60);

pub struct Upload {
    pub id: String,
    pub client: u64,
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
    /// The part file, held by the request writing a chunk.
    file: tokio::sync::Mutex<Option<File>>,
    /// Set once cancelled, under the lock that naming the file takes too.
    cancelled: Mutex<bool>,
}

impl Upload {
    pub fn offset(&self) -> u64 {
        self.offset.load(Ordering::SeqCst)
    }

    pub fn remaining(&self) -> u64 {
        self.size - self.offset()
    }

    /// Writes `data` at `start`, which must be the offset reached so far.
    /// Returns the new offset and whether the file is complete and named.
    pub async fn write(self: &Arc<Upload>, start: u64, data: bytes::Bytes) -> std::result::Result<(u64, bool), WriteError> {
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
                fs::space_of(upload.dir.as_raw_fd()).map_err(|e| FsError::from_io(e, &upload.path)).and_then(|space| {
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
        let end = result.map_err(WriteError::Fs)?;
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
        self.name_it()
    }

    fn name_it(&self) -> Result<()> {
        let cancelled = self.cancelled.lock().unwrap();
        if *cancelled {
            return Err(FsError::NotFound(format!("the upload of {} was cancelled", self.path)));
        }
        let _names = fs::NAMES.lock().unwrap();
        let dir = self.dir.as_raw_fd();
        match fs::stat_follow(dir, &self.name) {
            Ok(existing) if existing.dir => return Err(FsError::Exists(format!("{} is a folder", self.path))),
            Ok(_) if !self.replace => return Err(FsError::Exists(format!("{} already exists", self.path))),
            _ => {}
        }
        let named = if self.replace { fs::rename_at(dir, &self.part, &self.name) } else { fs::rename_noreplace_at(dir, &self.part, &self.name) };
        named.map_err(|e| FsError::from_io(e, &self.path))?;
        unsafe { libc::fsync(dir) };
        Ok(())
    }

    fn discard(&self) {
        let mut cancelled = self.cancelled.lock().unwrap();
        *cancelled = true;
        let _ = fs::unlink_at(self.dir.as_raw_fd(), &self.part, false);
    }
}

#[derive(Debug)]
pub enum WriteError {
    /// The chunk did not start where the upload is: it is at this offset.
    Offset(u64),
    Fs(FsError),
}

/// Where an upload goes, as the filesystem tells names apart: FAT32, exFAT
/// and NTFS take `A.gba` and `a.gba` for the same file.
pub type Key = String;

pub fn key(kind: fs::FsKind, path: &str) -> Key {
    if kind.windows_names() { path.to_lowercase() } else { path.to_string() }
}

#[derive(Default)]
struct Table {
    uploads: HashMap<String, Arc<Upload>>,
    /// Destinations an upload is being set up for, their filesystem and
    /// size: taken before any file is touched, so two requests never share one.
    reserved: HashMap<Key, (u64, u64)>,
    /// Counts [`Uploads::cancel_all`], so an upload set up meanwhile is thrown away.
    epoch: u64,
}

/// `.NAME.ID.gizlet-part`, or `.ID.gizlet-part` for a name too long for that.
fn part_name(name: &str, id: &str) -> String {
    let part = format!(".{name}.{id}{}", fs::PART_SUFFIX);
    if part.len() <= 255 { part } else { format!(".{id}{}", fs::PART_SUFFIX) }
}

/// Whether `file` is a part file of an upload to `name`.
fn is_part_of(file: &str, name: &str) -> bool {
    let Some(id) = file.strip_prefix('.').and_then(|f| f.strip_prefix(name)).and_then(|f| f.strip_prefix(".u")).and_then(|f| f.strip_suffix(fs::PART_SUFFIX)) else {
        return false;
    };
    id.len() == 12 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The uploads in progress, and those finished in the last minute.
#[derive(Default)]
pub struct Uploads {
    table: Mutex<Table>,
    /// Finished uploads: their client and size, and when they finished.
    done: Mutex<HashMap<String, (u64, u64, std::time::Instant)>>,
}

pub struct Created {
    pub upload: Arc<Upload>,
    /// An empty file is complete as soon as it is created.
    pub done: bool,
}

impl Uploads {
    /// Checks and starts an upload of `size` bytes to the absolute `path`, for `client`.
    pub fn create(&self, root: &Root, path: &str, size: u64, replace: bool, client: u64) -> Result<Created> {
        let parts = fs::split(path)?;
        let Some((name, folder)) = parts.split_last() else { return Err(FsError::Invalid("no file named".into())) };
        let path = fs::shown(&parts);
        // The folders still to be made are on the filesystem of the last one there.
        let near = root.nearest_dir(folder)?;
        let space = fs::space_of(near.as_raw_fd()).map_err(|e| FsError::from_io(e, &path))?;
        drop(near);
        fs::check_name(space.kind, name)?;
        if let Some(max) = space.kind.max_file().filter(|max| size > *max) {
            return Err(FsError::TooLarge(format!("{path} is on {}: files can be at most {max} bytes", space.kind.label())));
        }
        let reserve = root.reserve_for(space.dev);
        let key = key(space.kind, &path);
        let epoch = {
            let mut table = self.table.lock().unwrap();
            // The same browser asking again, as when the answer to its first request was
            // lost, gets the upload it started; a file of another size replaces it.
            let mine = table.uploads.values().find(|u| u.key == key && u.client == client).cloned();
            if let Some(mine) = mine {
                if mine.size == size {
                    return Ok(Created { upload: mine, done: false });
                }
                table.uploads.remove(&mine.id);
                mine.discard();
            }
            if table.reserved.contains_key(&key) || table.uploads.values().any(|u| u.key == key) {
                return Err(FsError::Exists(format!("{path} is being uploaded already")));
            }
            let uploading: u64 = table.uploads.values().filter(|u| u.dev == space.dev).map(|u| u.remaining()).sum();
            let reserved: u64 = table.reserved.values().filter(|(dev, _)| *dev == space.dev).map(|(_, size)| *size).sum();
            let pending = uploading.saturating_add(reserved);
            if size.saturating_add(pending).saturating_add(reserve) > space.free {
                let free = space.free.saturating_sub(reserve).saturating_sub(pending);
                return Err(FsError::Space(format!("{path} needs {size} bytes and {free} are free")));
            }
            table.reserved.insert(key.clone(), (space.dev, size));
            table.epoch
        };
        let created = Self::start(root, &path, name, folder, size, replace, client, key.clone(), space.dev, reserve);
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

    /// Makes the part file for an upload whose destination is reserved.
    #[allow(clippy::too_many_arguments)]
    fn start(root: &Root, path: &str, name: &str, folder: &[String], size: u64, replace: bool, client: u64, key: Key, dev: u64, reserve: u64) -> Result<Created> {
        let dir = root.make_dirs(folder)?;
        match fs::stat_follow(dir.as_raw_fd(), name) {
            Ok(existing) if existing.dir => return Err(FsError::Exists(format!("{path} is a folder"))),
            Ok(_) if !replace => return Err(FsError::Exists(format!("{path} already exists"))),
            _ => {}
        }
        let id = format!("u{}", super::hex(&super::random(6)));
        let part = part_name(name, &id);
        // Part files a service that lost power left for this name go; no running
        // upload names them (the destination is reserved, a cancelled one never names its file).
        if let Ok(names) = fs::names(dir.as_raw_fd()) {
            for stale in names.iter().filter(|n| is_part_of(n, name)) {
                let _ = fs::unlink_at(dir.as_raw_fd(), stale, false);
            }
        }
        let file = fs::create_new_at(dir.as_raw_fd(), &part).map_err(|e| FsError::from_io(e, path))?;
        let upload = Arc::new(Upload {
            id,
            client,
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
        });
        if size == 0 {
            if let Err(error) = upload.name_it() {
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
        done.insert(id.to_string(), (upload.client, upload.size, std::time::Instant::now()));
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

    #[test]
    fn chunks_resume_from_the_offset_kept_and_the_file_appears_when_complete() {
        let root = temp("resume");
        let place = Root::new(root.clone());
        let uploads = Uploads::default();
        let created = uploads.create(&place, "/roms/gba/a.gba", 6, false, 1).unwrap();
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

    #[test]
    fn checks_names_existing_files_and_room_before_starting() {
        let root = temp("checks");
        std::fs::write(root.join("song.mp3"), "old").unwrap();
        let mut place = Root::new(root.clone());
        let uploads = Uploads::default();
        assert_eq!(uploads.create(&place, "/song.mp3", 3, false, 1).err().unwrap().code(), "exists");
        assert_eq!(uploads.create(&place, "/../x", 3, false, 1).err().unwrap().code(), "invalid");
        assert_eq!(uploads.create(&place, "/huge.iso", u64::MAX / 2, false, 1).err().unwrap().code(), "space");
        // A reserve that takes the whole disk leaves no room for one byte.
        place.reserve = u64::MAX / 4;
        place.reserve_dev = Some(std::fs::metadata(&root).map(|m| std::os::unix::fs::MetadataExt::dev(&m)).unwrap());
        assert_eq!(uploads.create(&place, "/one.bin", 1, false, 1).err().unwrap().code(), "space");
        place.reserve = 0;
        let replacing = uploads.create(&place, "/song.mp3", 3, true, 1).unwrap().upload;
        assert_eq!(uploads.create(&place, "/song.mp3", 3, true, 2).err().unwrap().code(), "exists", "already being uploaded");
        runtime().block_on(async { replacing.write(0, Bytes::from_static(b"new")).await.unwrap() });
        assert_eq!(std::fs::read(root.join("song.mp3")).unwrap(), b"new");
        let empty = uploads.create(&place, "/empty.txt", 0, false, 1).unwrap();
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
                    uploads.create(&place, &path, 4, true, client).is_ok()
                })
            }).collect::<Vec<_>>().into_iter().map(|t| t.join().unwrap()).collect();
            assert_eq!(made.iter().filter(|ok| **ok).count(), 1, "round {round}: {made:?}");
        }
        // A part file a service that lost power left is replaced, not shared.
        std::fs::create_dir_all(root.join("stale")).unwrap();
        std::fs::write(root.join("stale/.b.bin.u0123456789ab.gizlet-part"), "old bytes").unwrap();
        std::fs::write(root.join("stale/.b.bin.notes.gizlet-part"), "kept").unwrap();
        let fresh = uploads.create(&place, "/stale/b.bin", 3, false, 1).unwrap().upload;
        runtime().block_on(async { fresh.write(0, Bytes::from_static(b"new")).await.unwrap() });
        assert_eq!(std::fs::read(root.join("stale/b.bin")).unwrap(), b"new");
        assert!(!root.join("stale/.b.bin.u0123456789ab.gizlet-part").exists(), "a stale part file goes");
        assert!(root.join("stale/.b.bin.notes.gizlet-part").exists(), "only part files of uploads");
        // FAT32, exFAT and NTFS take names whatever their case.
        assert_eq!(key(fs::FsKind::Fat32, "/media/tf2/Roms/A.gba"), key(fs::FsKind::Fat32, "/media/tf2/roms/a.GBA"));
        assert_ne!(key(fs::FsKind::Ext4, "/home/A.gba"), key(fs::FsKind::Ext4, "/home/a.gba"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn an_upload_cancelled_while_its_last_chunk_is_written_never_names_its_file() {
        let root = temp("cancel-race");
        let place = Root::new(root.clone());
        let uploads = Uploads::default();
        let old = uploads.create(&place, "/a.bin", 3, true, 1).unwrap().upload;
        // Cancelled: its destination is free, and another upload takes it at once.
        uploads.cancel(&old.id);
        let new = uploads.create(&place, "/a.bin", 3, true, 1).unwrap().upload;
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
        let first = uploads.create(&place, "/a.bin", 6, false, 1).unwrap().upload;
        runtime().block_on(async { first.write(0, Bytes::from_static(b"abc")).await.unwrap() });
        // The answer was lost: the browser asks again and goes on from where it was.
        let again = uploads.create(&place, "/a.bin", 6, false, 1).unwrap().upload;
        assert_eq!((again.id.as_str(), again.offset()), (first.id.as_str(), 3));
        assert_eq!(uploads.create(&place, "/a.bin", 6, true, 2).err().unwrap().code(), "exists", "another browser");
        // A file of another size from the same browser starts over.
        let other = uploads.create(&place, "/a.bin", 9, false, 1).unwrap().upload;
        assert_ne!(other.id, first.id);
        assert!(uploads.get(&first.id).is_none());
        // An upload being set up while every upload is cancelled is not kept.
        let epoch = uploads.table.lock().unwrap().epoch;
        uploads.cancel_all();
        assert_eq!(uploads.table.lock().unwrap().epoch, epoch + 1);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_chunk_that_would_take_the_system_reserve_is_refused() {
        let root = temp("reserve");
        let place = Root::new(root.clone());
        let uploads = Uploads::default();
        let upload = uploads.create(&place, "/a.bin", 3, false, 1).unwrap().upload;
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
        }
    }

    #[test]
    fn cancelling_deletes_the_part_file() {
        let root = temp("cancel");
        let place = Root::new(root.clone());
        let uploads = Uploads::default();
        let a = uploads.create(&place, "/a.bin", 10, false, 1).unwrap().upload;
        let c = uploads.create(&place, "/b/c.bin", 10, false, 1).unwrap().upload;
        assert!(uploads.cancel(&a.id).is_some());
        assert!(!root.join(format!(".a.bin.{}.gizlet-part", a.id)).exists());
        assert_eq!(uploads.cancel_all().len(), 1);
        assert!(!root.join(format!("b/.c.bin.{}.gizlet-part", c.id)).exists());
        let _ = std::fs::remove_dir_all(root);
    }
}
