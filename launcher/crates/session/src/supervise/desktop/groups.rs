//! Workload placement only narrows limits. The unconditional security
//! boundary is the verified parent scope, even if an app changes its name,
//! re-parents itself, or is completely unknown to this classifier.

use super::super::desktop_policy::{image, role, target, Role, Task, MIB};
use super::{check, field, number, populated, set, writable, Budget, RESERVE, TASKS};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub(super) struct Work {
    path: PathBuf,
}

impl Work {
    fn create(scope: &Path, pid: u32, budget: Budget) -> io::Result<Self> {
        let path = scope.join(format!("work-{pid}"));
        fs::create_dir(&path)?;
        // A browser OOM takes its content processes with it. The parent
        // itself is never marked as a single OOM victim.
        for (key, limit) in [
            ("memory.high", budget.high.min(budget.max - RESERVE - 32 * MIB)),
            ("memory.max", budget.max - RESERVE),
            ("memory.oom.group", 1),
            ("pids.max", TASKS - 96),
        ] {
            set(&path, key, limit)?;
            check(&path, key, limit)?;
        }
        writable(path.join("cgroup.kill"))?;
        Ok(Self { path })
    }

    pub(super) fn kill(&self) -> io::Result<()> {
        eprintln!("gizlet: desktop reclaiming {}", self.path.display());
        set(&self.path, "cgroup.kill", 1)
    }
}

pub(super) fn check_support(scope: &Path, budget: Budget) -> io::Result<()> {
    let probe = Work::create(scope, 0, budget)?;
    fs::remove_dir(probe.path)?;
    let desktop = scope.join("desktop");
    writable(desktop.join("cgroup.freeze"))?;
    check(&desktop, "cgroup.freeze", 0)
}

impl Task {
    fn read(pid: u32) -> Option<Self> {
        // /proc/PID/stat field 2 may itself contain spaces and parentheses.
        let stat = fs::read(format!("/proc/{pid}/stat")).ok()?;
        let text = String::from_utf8_lossy(&stat);
        let (name, data) = text.rsplit_once(") ")?;
        let comm = name.split_once('(')?.1;
        let mut fields = data.split_ascii_whitespace();
        let parent = fields.nth(1)?.parse().ok()?; // field 4
        let started = fields.nth(17)?.parse().ok()?; // field 22
        let rss_pages = fields.nth(1)?.parse().ok()?; // field 24
        let mut args = [0; 4096];
        let n = if comm.starts_with("ld-") || comm == "gizlet-run" {
            File::open(format!("/proc/{pid}/cmdline"))
                .and_then(|mut f| f.read(&mut args))
                .unwrap_or(0)
        } else {
            0
        };
        Some(Self {
            parent,
            started,
            rss_pages,
            role: role(image(comm, &args[..n])),
        })
    }
}

fn pids(dir: &Path) -> io::Result<Vec<u32>> {
    fs::read_to_string(dir.join("cgroup.procs"))?
        .lines()
        .map(|s| s.parse().map_err(|_| io::Error::other("invalid cgroup PID")))
        .collect()
}

pub(super) struct Session {
    entry: u32,
    budget: Budget,
    desktop_cgroup: String,
    page_size: u64,
    groups: BTreeMap<u32, Work>,
    candidates: BTreeMap<u32, u64>,
    essential: BTreeMap<u32, u64>,
    display_lost: bool,
}

impl Session {
    pub(super) fn new(entry: u32, budget: Budget, desktop_cgroup: String) -> Self {
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        Self {
            entry,
            budget,
            desktop_cgroup,
            page_size: u64::try_from(page_size).unwrap_or(4096),
            groups: BTreeMap::new(),
            candidates: BTreeMap::new(),
            essential: BTreeMap::new(),
            display_lost: false,
        }
    }

    /// Returns false on loss of an observed critical display process. The
    /// native entry also watches startup failures before the first sample.
    pub(super) fn update(&mut self, scope: &Path) -> io::Result<bool> {
        let desktop = scope.join("desktop");
        let mut moved = BTreeMap::new();
        let mut empty = Vec::new();
        for (&root, group) in &self.groups {
            if !populated(&group.path)? {
                fs::remove_dir(&group.path)?;
                empty.push(root);
            } else {
                for pid in pids(&group.path)? {
                    moved.insert(pid, root);
                }
            }
        }
        for root in empty {
            self.groups.remove(&root);
        }
        let tree: BTreeMap<_, _> = pids(&desktop)?
            .into_iter()
            .filter_map(|pid| Task::read(pid).map(|task| (pid, task)))
            .collect();
        for (&pid, &started) in &self.essential {
            if !tree.get(&pid).is_some_and(|task| task.started == started) {
                if !self.display_lost {
                    eprintln!("gizlet: desktop display process {pid} ended");
                    self.display_lost = true;
                }
                return Ok(false);
            }
        }
        self.display_lost = false;
        // A fork temporarily has its parent's name until exec. Require a
        // second sighting before treating that PID as a display component.
        let previous = std::mem::take(&mut self.candidates);
        let mut moves = Vec::new();
        for (&pid, task) in &tree {
            if task.role == Role::Essential {
                self.candidates.insert(pid, task.started);
                if previous.get(&pid) == Some(&task.started) {
                    self.essential.insert(pid, task.started);
                }
            }
            if let Some(root) = target(pid, self.entry, &tree, &moved, self.page_size) {
                if let std::collections::btree_map::Entry::Vacant(entry) = self.groups.entry(root) {
                    entry.insert(Work::create(scope, root, self.budget)?);
                }
                moves.push((pid, root));
            }
        }
        if !moves.is_empty() {
            self.move_tasks(&desktop, &tree, moves)?;
        }
        Ok(true)
    }

    fn move_tasks(&self, desktop: &Path, tree: &BTreeMap<u32, Task>, moves: Vec<(u32, u32)>) -> io::Result<()> {
        // cgroup.procs accepts only numeric PIDs. Briefly freeze the source
        // leaf, recheck both membership and start time, then migrate. Never
        // freeze the host, input loop or the scope's other applications.
        set(desktop, "cgroup.freeze", 1)?;
        let result = (|| {
            let deadline = Instant::now() + Duration::from_millis(20);
            while field(&fs::read_to_string(desktop.join("cgroup.events"))?, "frozen") != Some(1) {
                if Instant::now() >= deadline {
                    return Ok(()); // retry next sample, e.g. while a task is in a driver
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            for (pid, root) in moves {
                let group = &self.groups[&root];
                let mut destination = writable(group.path.join("cgroup.procs"))?;
                if !fs::read_to_string(format!("/proc/{pid}/cgroup"))
                    .is_ok_and(|text| text == self.desktop_cgroup)
                    || !Task::read(pid).is_some_and(|t| t.started == tree[&pid].started)
                {
                    continue;
                }
                // Give the kernel the same preference as the watchdog on a
                // sudden scope OOM. Never lower the existing score. A procfs
                // descriptor still refers to the same process if its PID is reused.
                let score = format!("/proc/{pid}/oom_score_adj");
                let mut adjust = writable(&score).ok();
                if let Err(error) = destination.write_all(pid.to_string().as_bytes()) {
                    if error.raw_os_error() == Some(libc::ESRCH) {
                        continue;
                    }
                    return Err(error);
                }
                if let Some(file) = adjust.as_mut() {
                    if fs::read_to_string(&score)
                        .ok()
                        .and_then(|s| s.trim().parse::<i32>().ok())
                        .is_some_and(|n| n < 700)
                    {
                        let _ = file.write_all(b"700");
                    }
                }
            }
            Ok(())
        })();
        set(desktop, "cgroup.freeze", 0)?;
        result
    }

    pub(super) fn largest(&self) -> io::Result<Option<&Work>> {
        let mut best = None;
        let mut size = 0;
        for group in self.groups.values() {
            // Linux leaves pages allocated before migration charged to the
            // original leaf. Use RSS as a second estimate for victim ranking.
            let mut resident = 0u64;
            for pid in pids(&group.path)? {
                if let Some(task) = Task::read(pid) {
                    resident = resident.saturating_add(task.rss_pages.saturating_mul(self.page_size));
                }
            }
            let score = number(&group.path, "memory.current")?.max(resident);
            if score > size && score >= 16 * MIB && populated(&group.path)? {
                best = Some(group);
                size = score;
            }
        }
        Ok(best)
    }
}
