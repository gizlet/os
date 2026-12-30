//! The worker owns a private, per-job staging directory. Only the commit
//! callback may enter an application's tree. Parts and receipts in staging
//! have engine-assigned names so they can never alias a requested file.

mod archive;
mod spec;
#[cfg(test)]
mod tests;
mod transfer;

use std::cell::Cell;
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use serde_json::Value;

use spec::Plan;
use transfer::Network;

const RESERVE: u64 = 64 << 20;

type Commit<'a> = dyn Fn(&Path, &Path) -> Result<(), String> + 'a;

pub(super) fn validate(spec: &Value) -> Result<(), String> {
    Plan::parse(spec).map(|_| ())
}

pub(super) fn run(spec: &Value, stage: &Path, progress: &dyn Fn(u64, u64, u64, u64) -> bool, commit: &Commit) -> Result<(), String> {
    let plan = Plan::parse(spec)?;
    let meter = Progress {
        done: Cell::new(0),
        total: Cell::new(plan.pack.as_ref().map_or(plan.bytes, |p| p.size)),
        settled: Cell::new(0),
        items: plan.items.len() as u64,
        report: progress,
    };
    let mut job = Job { stage, plan: &plan, progress: &meter, commit, settled: vec![false; plan.items.len()] };
    job.execute().map_err(|e| if e.raw_os_error() == Some(libc::ENOSPC) { format!("no_space({RESERVE})") } else { e.to_string() })
}

fn invalid(error: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

struct Progress<'a> {
    done: Cell<u64>,
    total: Cell<u64>,
    settled: Cell<u64>,
    items: u64,
    report: &'a dyn Fn(u64, u64, u64, u64) -> bool,
}

impl Progress<'_> {
    fn poll(&self) -> io::Result<()> {
        if !(self.report)(self.done.get(), self.total.get(), self.settled.get(), self.items) {
            return Err(io::Error::other("cancelled"));
        }
        Ok(())
    }

    fn update(&self, done: u64) -> io::Result<()> {
        self.done.set(done);
        self.poll()
    }
}

fn open_part(path: &Path) -> io::Result<File> {
    let file = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(invalid("unsafe staged file"));
    }
    Ok(file)
}

fn staged_size(path: &Path) -> io::Result<u64> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && meta.nlink() == 1 => Ok(meta.len()),
        Ok(_) => Err(invalid("unsafe staged file")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(e),
    }
}

fn check_space(available: u64, required: u64) -> io::Result<()> {
    let need = required.saturating_add(RESERVE);
    if available < need {
        return Err(io::Error::other(format!("no_space({})", need - available)));
    }
    Ok(())
}

struct Job<'a> {
    stage: &'a Path,
    plan: &'a Plan<'a>,
    progress: &'a Progress<'a>,
    commit: &'a Commit<'a>,
    settled: Vec<bool>,
}

impl Job<'_> {
    fn part(&self, item: usize, file: usize) -> PathBuf {
        self.stage.join(format!("{item}-{file}.part"))
    }

    fn receipt(&self, item: usize) -> PathBuf {
        self.stage.join(format!("{item}.done"))
    }

    fn execute(&mut self) -> io::Result<()> {
        if !self.stage.is_absolute() || !fs::symlink_metadata(self.stage)?.is_dir() {
            return Err(invalid("invalid download staging directory"));
        }
        let ready = self.stage.join("ready");
        if ready.try_exists()? {
            // Interrupted during assembly or promotion. Rebuild from checked
            // inputs so no incomplete or unverified file can enter a commit.
            fs::remove_dir_all(ready)?;
        }
        let pack_path = self.stage.join("pack.part");
        let mut need = 0;
        if let Some(pack) = &self.plan.pack {
            need += pack.size.saturating_sub(staged_size(&pack_path)?);
        }
        for (i, item) in self.plan.items.iter().enumerate() {
            if staged_size(&self.receipt(i))? == 1 {
                self.settled[i] = true;
                self.progress.settled.set(self.progress.settled.get() + 1);
                if self.plan.pack.is_none() {
                    let bytes: u64 = item.files.iter().map(|(_, f)| f.size).sum();
                    self.progress.done.set(self.progress.done.get() + bytes);
                }
                continue;
            }
            // Budget for ext4 blocks as well as payloads. Tiny files and
            // nested directories can otherwise consume the entire reserve.
            let blocks = |size: u64| size.next_multiple_of(4096);
            let parents = |name: &str| name.matches('/').count() as u64 * 4096;
            need += 8192 + parents(item.dir); // receipt and item directory
            for (j, (name, file)) in item.files.iter().enumerate() {
                need += blocks(file.size.saturating_sub(staged_size(&self.part(i, j))?)) + parents(name);
            }
            if let Some((name, content)) = item.stamp {
                need += blocks(content.len() as u64) + parents(name);
            }
        }
        self.progress.poll()?;
        let dir = File::open(self.stage)?;
        check_space(crate::files::space_of(dir.as_raw_fd())?.free, need)?;
        let network = Network::new()?;
        let plan = self.plan;
        if let Some(pack) = &plan.pack {
            network.fetch(pack, &pack_path, self.progress, |reader| self.unpack(reader))?;
            // The pack may intentionally omit files. Include any repairs in
            // byte progress and recheck staged files from incomplete items.
            let remaining: u64 = plan
                .items
                .iter()
                .enumerate()
                .filter(|(i, _)| !self.settled[*i])
                .flat_map(|(_, item)| &item.files)
                .map(|(_, file)| file.size)
                .sum();
            self.progress.total.set(pack.size + remaining);
        }
        for (i, item) in plan.items.iter().enumerate() {
            if !self.settled[i] {
                for (j, (_, file)) in item.files.iter().enumerate() {
                    network.fetch(file, &self.part(i, j), self.progress, |_| Ok(()))?;
                }
                self.settle(i)?;
            }
        }
        Ok(())
    }

    fn settle(&mut self, index: usize) -> io::Result<()> {
        let item = &self.plan.items[index];
        self.progress.poll()?;
        if self.plan.single {
            (self.commit)(&self.part(index, 0), self.plan.dest).map_err(io::Error::other)?;
        } else {
            let ready = self.stage.join("ready");
            fs::create_dir(&ready)?;
            for (j, (name, _)) in item.files.iter().enumerate() {
                let path = ready.join(name);
                fs::create_dir_all(path.parent().unwrap())?;
                fs::rename(self.part(index, j), &path)?;
                gizlet_base::sync_parent_dir(&path)?;
            }
            if let Some((name, content)) = item.stamp {
                let path = ready.join(name);
                fs::create_dir_all(path.parent().unwrap())?;
                let mut stamp = File::create_new(&path)?;
                stamp.write_all(content.as_bytes())?;
                stamp.sync_all()?;
                gizlet_base::sync_parent_dir(&path)?;
            }
            gizlet_base::sync_dir(&ready)?;
            self.progress.poll()?;
            let mut dest = self.plan.dest.to_path_buf();
            if !item.dir.is_empty() {
                dest.push(item.dir);
            }
            (self.commit)(&ready, &dest).map_err(io::Error::other)?;
        }
        // This receipt is written only after a durable promotion. A crash
        // before it is safe: replay the item, never trust an app-owned file.
        gizlet_base::write_atomic(&self.receipt(index), b"1")?;
        self.settled[index] = true;
        self.progress.settled.set(self.progress.settled.get() + 1);
        self.progress.poll()
    }
}
