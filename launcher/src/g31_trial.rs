//! Correlate the private DRM backend's submit and completion observations.
//! The initial modeset and boot fade have no observable application ticket.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Flip {
    trial: u64,
    display: u64,
    frame: u64,
    cookie: u64,
    crtc: u32,
    framebuffer: u32,
    sequence: u32,
    sec: u32,
    usec: u32,
}

#[derive(Default)]
struct Observer {
    pending: Option<Flip>,
    confirmed: bool,
}

impl Observer {
    fn observe(
        &mut self,
        trial: u64,
        frame: u64,
        event: i32,
        mut flip: Flip,
    ) -> Result<bool, &'static str> {
        if self.confirmed {
            return Err("trial already consumed");
        }
        if event == 0 {
            self.pending = None;
            return Ok(false);
        }
        if !matches!(event, 1 | 2)
            || trial == 0
            || flip.trial != trial
            || flip.display == 0
            || flip.frame == 0
            || flip.cookie == 0
            || flip.crtc == 0
            || flip.framebuffer == 0
        {
            return Err("invalid renderer or page flip");
        }
        if event == 1 {
            match self.pending {
                Some(pending) if pending != flip => return Err("in-flight flip changed"),
                None if flip.frame != frame => return Err("wrong submitted frame"),
                _ => self.pending = Some(flip),
            }
            return Ok(false);
        }
        // The KMS sequence is not a unique ID. Match all immutable request
        // fields even when the display counter wrapped to zero.
        if flip.usec >= 1_000_000 {
            return Err("invalid KMS timestamp");
        }
        flip.sequence = 0;
        flip.sec = 0;
        flip.usec = 0;
        if self.pending.take() != Some(flip) {
            return Err("completion does not match the submitted flip");
        }
        self.confirmed = true;
        Ok(true)
    }
}

#[cfg(g31_launcher)]
pub(crate) use launcher::*;

#[cfg(g31_launcher)]
mod launcher {
    use super::{Flip, Observer};
    use sha2::{Digest, Sha256};
    use std::{
        env, fs,
        path::{Path, PathBuf},
    };

    pub(crate) const PIN: &str = env!("GIZLET_G31_MANIFEST_SHA256");
    pub(crate) const ID: &str = concat!("GIZLET-G31-LAUNCHER=", env!("GIZLET_G31_MANIFEST_SHA256"));
    const TRIAL: &str = "/run/gizlet-ota-trial";

    unsafe extern "C" {
        fn GizletLauncherArm(trial: u64, frame: u64);
        fn GizletLauncherRead(observation: *mut Flip) -> i32;
    }

    fn check(condition: bool, reason: &str) -> Result<(), String> {
        if condition {
            Ok(())
        } else {
            Err(reason.to_owned())
        }
    }

    fn sha(path: &Path) -> Result<String, String> {
        check(
            path.is_file() && !path.is_symlink(),
            "missing or linked G31 file",
        )?;
        let data = fs::read(path).map_err(|err| format!("{}: {err}", path.display()))?;
        Ok(Sha256::digest(data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect())
    }

    pub(crate) fn verify(root: &Path) -> Result<(), String> {
        let path = root.join("share/doc/g31/graphics.json");
        check(
            sha(&path)? == PIN,
            "Launcher and Runtime 1 generations differ",
        )?;
        let data = fs::read(&path).map_err(|err| err.to_string())?;
        let doc: serde_json::Value =
            serde_json::from_slice(&data).map_err(|err| err.to_string())?;
        check(
            doc["target"] == "aarch64-unknown-linux-gnu"
                && doc["schema"] == 1
                && doc["qualification"] == "development",
            "unexpected G31 payload",
        )?;
        for file in [
            "lib/libgbm.so.1",
            "lib/libg31_core.so.1",
            "lib/libEGL_g31.so.0",
            "lib/libvulkan_g31.so",
            "share/glvnd/egl_vendor.d/50_g31.json",
            "share/vulkan/icd.d/g31_icd.json",
            "share/doc/g31/NOTICE",
        ] {
            check(
                doc["files"][format!("runtime/{file}")] == sha(&root.join(file))?,
                &format!("G31 digest mismatch for {file}"),
            )?;
        }
        Ok(())
    }

    fn running_root() -> Result<PathBuf, String> {
        let path = env::var_os("GIZLET_RUNNING_RUNTIME").ok_or("missing active Runtime 1 path")?;
        fs::canonicalize(path).map_err(|e| e.to_string())
    }

    pub(crate) fn require<T>(result: Result<T, String>) -> T {
        result.unwrap_or_else(|error| {
            eprintln!("Gizlet Launcher refused G31 trial: {error}");
            std::process::exit(1)
        })
    }

    fn check_mappings(root: &Path) -> Result<(), String> {
        let maps = fs::read_to_string("/proc/self/maps").map_err(|e| e.to_string())?;
        let mut required = Vec::new();
        for name in [
            "libg31_core.so.1",
            "libEGL_g31.so.0",
            "libgbm.so.1",
            "libEGL.so.1",
            "libGLESv2.so.2",
            "libGLdispatch.so.0",
            "libdrm.so.2",
        ] {
            let path = root
                .join("lib")
                .join(name)
                .canonicalize()
                .map_err(|e| e.to_string())?;
            check(
                path.starts_with(root.join("lib")),
                "runtime library escaped mount",
            )?;
            required.push(path);
        }
        let mut mapped = std::collections::BTreeSet::new();
        for line in maps.lines() {
            let Some(path) = line.split_ascii_whitespace().nth(5).map(Path::new) else {
                continue;
            };
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if [
                "libg31_core.",
                "libgbm.",
                "libEGL",
                "libGLES",
                "libGLdispatch.",
                "libdrm.",
                "libraylib.",
                "libgallium",
                "libGLX_mesa",
                "libgl4es",
            ]
            .iter()
            .any(|prefix| name.starts_with(prefix))
                || name.ends_with("_dri.so")
            {
                check(
                    required.iter().any(|p| p == path) && !line.ends_with(" (deleted)"),
                    "unexpected graphics mapping",
                )?;
                mapped.insert(path);
            }
        }
        check(
            required.iter().all(|p| mapped.contains(p.as_path())),
            "missing live graphics mappings",
        )
    }

    pub(crate) struct Trial {
        generation: String,
        runtime: PathBuf,
        tag: u64,
        observer: Observer,
    }

    impl Trial {
        pub(crate) fn begin() -> Result<Option<Self>, String> {
            let runtime = running_root()?;
            verify(&runtime)?;
            let target = match fs::read_link(TRIAL) {
                Ok(v) => v,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(err) => return Err(err.to_string()),
            };
            let generation = target.to_str().ok_or("non-UTF8 trial")?.to_string();
            check(
                generation.starts_with('v')
                    && generation
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b".-".contains(&c)),
                "invalid trial generation",
            )?;
            let digest = Sha256::digest(format!("{generation}\0{PIN}").as_bytes());
            let tag = u64::from_le_bytes(digest[..8].try_into().unwrap()).max(1);
            let trial = Self {
                generation,
                runtime,
                tag,
                observer: Observer::default(),
            };
            trial.selected()?;
            Ok(Some(trial))
        }

        fn selected(&self) -> Result<(), String> {
            let prefix = Path::new("/data/device/ota").join(&self.generation);
            for (link, expected) in [
                (TRIAL, PathBuf::from(&self.generation)),
                ("/run/gizlet-ota-runtime", prefix.join("root")),
                ("/run/gizlet-ota-launcher", prefix.join("launcher")),
            ] {
                check(
                    fs::read_link(link).is_ok_and(|actual| actual == expected),
                    "trial generation changed",
                )?;
            }
            let exe = env::args_os().next().ok_or("missing invocation path")?;
            check(
                fs::canonicalize(exe)
                    .is_ok_and(|v| v == prefix.join("launcher/bin/gizlet-launcher"))
                    && self.runtime == prefix.join("root")
                    && running_root()? == self.runtime,
                "Launcher or runtime is from a different trial",
            )
        }

        pub(crate) fn arm(&self, frame: u64) {
            // SAFETY: called on raylib's only render thread, before EndDrawing.
            unsafe { GizletLauncherArm(self.tag, frame) }
        }

        pub(crate) fn read(&mut self, frame: u64) -> Result<Option<[String; 3]>, String> {
            let mut flip = Flip::default();
            // SAFETY: matching private C layout, same thread, after EndDrawing.
            let event = unsafe { GizletLauncherRead(&mut flip) };
            if !self.observer.observe(self.tag, frame, event, flip)? {
                return Ok(None);
            }
            self.selected()?;
            verify(&self.runtime)?;
            check_mappings(&self.runtime)?;
            println!("Gizlet Launcher flip trial={} display={} frame={} cookie={} CRTC={} FB={} sequence={} time={}.{:06}",
                self.generation,flip.display,flip.frame,flip.cookie,flip.crtc,flip.framebuffer,flip.sequence,flip.sec,flip.usec);
            Ok(Some([
                self.generation.clone(),
                PIN.to_owned(),
                flip.cookie.to_string(),
            ]))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> Flip {
        Flip {
            trial: 4,
            display: 2,
            frame: 8,
            cookie: 6,
            crtc: 22,
            framebuffer: 51,
            ..Flip::default()
        }
    }

    #[test]
    fn modeset_hidden_and_delayed_completion() {
        let mut guard = Observer::default();
        assert_eq!(guard.observe(4, 1, 0, Flip::default()), Ok(false));
        assert!(guard.observe(4, 8, 2, request()).is_err());
        assert_eq!(guard.observe(4, 8, 1, request()), Ok(false));
        assert_eq!(guard.observe(4, 9, 1, request()), Ok(false));
        assert_eq!(guard.observe(4, 10, 0, Flip::default()), Ok(false));
        assert!(guard.observe(4, 11, 2, request()).is_err());
    }

    #[test]
    fn delayed_matching_event_and_sequence_wrap_are_consumed_once() {
        let mut guard = Observer::default();
        assert_eq!(guard.observe(4, 8, 1, request()), Ok(false));
        let event = Flip {
            sequence: 0,
            sec: 4,
            usec: 987654,
            ..request()
        };
        assert_eq!(guard.observe(4, 12, 2, event), Ok(true));
        assert!(guard.observe(4, 13, 2, event).is_err());
    }

    #[test]
    fn wrong_ownership_renderer_or_generation_never_confirms() {
        for bad in [
            Flip {
                trial: 5,
                ..request()
            },
            Flip {
                display: 3,
                ..request()
            },
            Flip {
                frame: 9,
                ..request()
            },
            Flip {
                cookie: 7,
                ..request()
            },
            Flip {
                crtc: 23,
                ..request()
            },
            Flip {
                framebuffer: 52,
                ..request()
            },
            Flip {
                usec: 1_000_000,
                ..request()
            },
        ] {
            let mut guard = Observer::default();
            guard.observe(4, 8, 1, request()).unwrap();
            assert!(guard.observe(4, 9, 2, bad).is_err());
            assert!(!guard.confirmed);
        }
        assert!(Observer::default().observe(4, 8, -1, request()).is_err());
    }
}
