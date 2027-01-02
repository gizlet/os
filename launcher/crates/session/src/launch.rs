//! Runs an app, or a service's settings program, on the screen: `gizlet run`; `gizlet start` and
//! Wi-Fi Access, which ask the launcher on the screen to; and `--drop-privileges`, through which
//! root starts an app as its own user.

use gizlet_base::settings;
use gizlet_packages::apps::{self, Kind, Library};
use gizlet_packages::services;
use gizlet_packages::store::Store;
use std::path::Path;

/// `--drop-privileges UID GID GROUPS UMASK -- PROGRAM [ARGS]`: becomes an app's user, then runs
/// PROGRAM in its place. Only root starts it; anything else is refused.
pub fn drop_privileges(args: &[String]) -> i32 {
    let Some((user, program)) = gizlet_base::users::Credentials::parse_drop(args) else {
        eprintln!("gizlet: usage: gizlet --drop-privileges UID GID GROUPS UMASK -- PROGRAM [ARGS]");
        return 2;
    };
    if !gizlet_base::users::is_root() {
        eprintln!("gizlet: --drop-privileges is for root");
        return crate::broker::REFUSED;
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        let mut entered_ns = false;

        // Read the mount plan before the desktop hides raw /media. The child
        // alone consumes it and never passes privileged source paths to an app.
        let mut mount_plan = if let Some(raw_spec) = std::env::var_os(gizlet_packages::local_assets::ENV_INTERNAL_MOUNT_SPEC) {
            // SAFETY: single-threaded right before drop_now() + exec().
            unsafe { std::env::remove_var(gizlet_packages::local_assets::ENV_INTERNAL_MOUNT_SPEC) };
            let spec_str = raw_spec.to_string_lossy();
            let plan: gizlet_packages::local_assets::MountPlan = match serde_json::from_str(&spec_str) {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("gizlet: invalid local asset mount spec: {e}");
                    return 126;
                }
            };
            Some(plan)
        } else {
            None
        };

        // Per-app TF1 sandbox: `/media/tf1` is globally RO, while `/run/gizlet/tf1-rw/mnt`
        // is root-only RW. Before dropping privileges, give this app a private mount
        // namespace and bind-mount ONLY its own `shared/<id>` directory writable.
        // A desktop session's filtered tree is already isolated. Preserve incoming
        // events when the ordinary TF1 shared directory is bound on top.
        let mut user = user;
        match crate::host_broker::removable::enter(&mut user, &mut mount_plan) {
            Ok(true) => entered_ns = true,
            Ok(false) => {}
            Err(e) => {
                eprintln!("gizlet: cannot isolate desktop storage: {e}");
                return 126;
            }
        }
        // The desktop already cloned the worker namespace, with both public
        // home aliases read-only and noexec (or completely hidden for kids).
        // Do not replace it and lose incoming removable volume notifications.
        if !entered_ns && gizlet_base::users::on_device() {
            let setup = gizlet_base::users::enter_private_mount_ns().and_then(|()| gizlet_base::users::remount_home_ro_noexec());
            if let Err(e) = setup {
                eprintln!("gizlet: cannot mount the profile home read-only: {e}");
                return 126;
            }
            entered_ns = true;
        }
        if let (Some(app_id), Some(shared_dir)) = (
            std::env::var_os("GIZLET_APP_ID").and_then(|v| v.into_string().ok()),
            std::env::var_os("GIZLET_SHARED_DIR"),
        ) {
            let shared_path = std::path::PathBuf::from(&shared_dir);
            if let Some((shared_pub, shared_rw)) = gizlet_base::users::resolve_tf1_shared_bind(
                &app_id,
                &shared_path,
                Path::new(gizlet_packages::storage_v2::TF1_PUBLIC_ROOT),
                Path::new(gizlet_packages::storage_v2::TF1_RW_ROOT),
            ) {
                if shared_rw.is_dir() && shared_pub.is_dir() {
                    if !entered_ns {
                        if let Err(e) = gizlet_base::users::enter_private_mount_ns() {
                            eprintln!("gizlet: cannot isolate mount namespace for {app_id}: {e}");
                            return 126;
                        }
                        entered_ns = true;
                    }
                    if let Err(e) = gizlet_base::users::bind_app_tf1_shared(&shared_pub, &shared_rw) {
                        eprintln!("gizlet: cannot bind TF1 shared dir for {app_id}: {e}");
                        return 126;
                    }
                }
            }
        }

        // A desktop consumes its plan while the pinned sources are live.
        if let Some(plan) = mount_plan {
            if let Err(e) = gizlet_packages::local_assets::apply_mount_plan_in_ns(&plan, entered_ns) {
                eprintln!("gizlet: cannot mount app view / assets for {}: {e}", plan.app_id);
                return 126;
            }
            if let Some(view_dir) = &plan.overlay_view_dir {
                if let Err(e) = std::env::set_current_dir(view_dir) {
                    eprintln!("gizlet: cannot chdir to {}: {e}", view_dir.display());
                    return 126;
                }
            }
        }

        // The host allocates a fixed, unprivileged set of IDs only for
        // `desktop_session = "container"` apps. A freshly mapped namespace is
        // never made available to a service or ordinary app.
        let wants_desktop_userns =
            std::env::var(gizlet_base::names::INTERNAL_DESKTOP_USERNS_ENV).as_deref() == Ok("1");
        // SAFETY: single-threaded right before drop_now() + exec().
        unsafe { std::env::remove_var(gizlet_base::names::INTERNAL_DESKTOP_USERNS_ENV) };
        let desktop_namespace = if wants_desktop_userns {
            match gizlet_base::desktop_userns::prepare(&user) {
                Ok(ns) => Some(ns),
                Err(error) => {
                    eprintln!("gizlet: cannot provision the desktop user namespace: {error}");
                    return 126;
                }
            }
        } else {
            None
        };
        if let Err(error) = user.drop_now() {
            eprintln!("gizlet: cannot become user {}: {error}", user.uid);
            return 126;
        }
        // Preserve any non-CLOEXEC lock FD intentionally inherited from [`run`].
        let mut entry = std::process::Command::new(&program[0]);
        entry
            .args(&program[1..])
            .env_remove(gizlet_base::names::DESKTOP_USERNS_FD_ENV);
        if let Some(ns) = desktop_namespace.as_ref() {
            use std::os::fd::AsRawFd;
            let fd = ns.as_raw_fd();
            // SAFETY: ns owns fd through exec. Pass just this user namespace.
            if unsafe { libc::fcntl(fd, libc::F_SETFD, 0) } == -1 {
                eprintln!("gizlet: cannot pass desktop namespace: {}", std::io::Error::last_os_error());
                return 126;
            }
            entry.env(gizlet_base::names::DESKTOP_USERNS_FD_ENV, fd.to_string());
        }
        let error = entry.exec();
        eprintln!("gizlet: cannot run {}: {error}", program[0]);
        127
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (user, program);
        eprintln!("gizlet: --drop-privileges runs only on Gizlet OS");
        2
    }
}

/// The app, or the service whose settings program runs, for `gizlet run` and
/// `start`, with its lock held shared until dropped.
fn open_program(library: &Library, id: &str, recover: bool) -> Result<(apps::App, std::fs::File), String> {
    // An update cut short may have moved a service aside: put it back once before telling the two apart.
    if recover {
        library.recover_if_free();
    }
    if library.is_service(id) {
        library.open_settings_recovered(id)
    } else {
        if library.get(id).is_ok_and(|app| app.is_pending_gzl()) {
            Store::new(library)
                .unpack_dropped_gzl(library, id)
                .map_err(|e| e.to_string())?;
        }
        library.open_for_run_recovered(id)
    }
}

/// Runs the app, or a service's settings program, in the foreground with
/// the launcher's language and A/B choice.
pub fn run(library: &Library, id: &str, args: &[String]) -> Result<(), String> {
    run_with_recovery(library, id, args, true, gizlet_packages::permissions::Mode::App)
}

pub fn run_with_recovery(library: &Library, id: &str, args: &[String], recover: bool, mode: gizlet_packages::permissions::Mode) -> Result<(), String> {
    // When booting directly into the profile's default launcher, keep the boot
    // splash animating through squashfs/runtime/broker setup and finish it right
    // before spawning the launcher so the screen hands over directly.
    #[cfg(all(target_os = "linux", feature = "gizlet-os"))]
    let mut boot_splash = (mode == gizlet_packages::permissions::Mode::Launcher)
        .then(|| crate::splash::Splash::connect(Path::new(crate::splash::SOCKET)))
        .flatten();
    // Every launch, from the launcher's start script too, asks the parental controls.
    gizlet_base::parental::check_launch(library.prefix(), id)?;
    let settings = settings::current();
    // When `gizlet-inputd` is managing canonical virtual gamepads on Gizlet OS,
    // Layer 2 (`app-input.json`) already performs Profile-default and per-app
    // button remapping in the virtual pad. Keep `GIZLET_SWAP_AB=0` so apps
    // reading `GIZLET_SWAP_AB` (first-party & RetroArch/PPSSPP) never double-swap.
    #[cfg(target_os = "linux")]
    let inputd_active = gizlet_controllers::inputd::is_active();
    #[cfg(not(target_os = "linux"))]
    let inputd_active = false;
    let (lang, swap_ab) = (
        settings.language.app_code(),
        if inputd_active { false } else { settings.swap_ab },
    );
    // On Gizlet OS every app, and every service's settings program, runs as its own user.
    let enforced = gizlet_base::users::enforced();
    if enforced {
        gizlet_packages::layout::ensure_prepared(library);
    }
    // Held until the program exits, so `gizlet install` and `uninstall` refuse meanwhile.
    let (package, running) = open_program(library, id, recover)?;
    let service = package.manifest.kind() == Kind::Service;
    if service && mode.is_launcher() {
        return Err(format!("{id} is a service, which cannot be a launcher"));
    }
    check_desktop_launch_contract(library.prefix(), id, &package.manifest, mode)?;
    if package.manifest.desktop_session == Some(apps::DesktopSession::Container) && enforced {
        if let Err(e) = gizlet_packages::layout::record_container_desktop(library.prefix(), id) {
            eprintln!("gizlet: cannot record container desktop {id}: {e}");
        }
    }
    if service && std::env::var_os(gizlet_base::names::FOR_ENV).is_some() {
        return Err(format!("{id} is a service; apps may not open a service's settings program"));
    }
    if let Some(problem) = package.manifest.rootfs_problem(Some(&package.dir)) {
        return Err(format!("cannot start {id}: {problem}"));
    }
    // Start (or adopt) the hardware launch loading overlay before heavy mount/broker work
    // so custom launchers and `gizlet start` get the same smooth loading screen; disarm once
    // the app registers with system-ui, or auto-dismiss on any early setup error.
    #[cfg(all(target_os = "linux", feature = "gizlet-os"))]
    struct LaunchSplashGuard(bool);
    #[cfg(all(target_os = "linux", feature = "gizlet-os"))]
    impl LaunchSplashGuard {
        fn disarm(&mut self) {
            self.0 = false;
        }
    }
    #[cfg(all(target_os = "linux", feature = "gizlet-os"))]
    impl Drop for LaunchSplashGuard {
        fn drop(&mut self) {
            if self.0 {
                let _ = crate::system_ui::client::request(
                    &crate::system_ui::proto::ControlLine::LaunchStop,
                    std::time::Duration::from_millis(120),
                );
            }
        }
    }
    #[cfg(all(target_os = "linux", feature = "gizlet-os"))]
    let mut launch_splash = {
        // The profile's own home launcher (`Mode::Launcher`) is Home itself, not a
        // game/app being launched, so it never raises the app-launch loading screen.
        let eligible = mode != gizlet_packages::permissions::Mode::Launcher
            && std::env::var_os("GIZLET_SUPERVISOR_LOCK").is_none()
            && std::env::var_os("GIZLET_NO_LAUNCH_SPLASH").as_deref() != Some(std::ffi::OsStr::new("1"))
            && gizlet_diagnostics::compatibility::auto_launch_window(library.prefix(), id).is_none();
        let active = eligible
            && crate::system_ui::client::request(
                &crate::system_ui::proto::ControlLine::LaunchStart { id: id.to_owned(), origin: None },
                std::time::Duration::from_millis(250),
            )
            .as_deref()
                == Some("ok");
        LaunchSplashGuard(active)
    };
    let run_as = if enforced { Some(gizlet_base::users::Credentials::app(library.package_uid(id)?)) } else { None };
    let mut runner_mounts: Option<gizlet_packages::layout::RunnerMounts> = None;
    let mut native_mount: Option<gizlet_packages::layout::NativePayloadMount> = None;
    // Resolve the same profile once for the asset plan and the media worker.
    let host_ctx = if run_as.is_some() && !service {
        let mut ctx = crate::host_broker::Ctx::resolve(library.prefix(), &package.manifest, mode, lang)
            .map_err(|e| format!("cannot start {id}: {e}"))?;
        ctx.args = args.to_vec();
        Some(ctx)
    } else {
        None
    };
    let prepare_assets = |runtime_pm| {
        use crate::host_broker::removable::{access, Access};
        let external = host_ctx.as_ref().and_then(access) != Some(Access::SharedOnly);
        let mounted = if external && !package.manifest.assets.is_empty() {
            gizlet_packages::local_assets::MountedVolumes::detect()
        } else {
            gizlet_packages::local_assets::MountedVolumes::default()
        };
        gizlet_packages::local_assets::prepare_with_media(library, &package, &mounted, runtime_pm, external)
            .map_err(|e| format!("cannot start {id}: {e}"))
    };
    let (program, mut cmd, prepared_assets, record_played) = if service {
        let prepared = prepare_assets(false)?;
        let mut cmd = library.settings_command(&package, lang, swap_ab, args, run_as.as_ref())?;
        services::apply_service_overlay_dir(&mut cmd, &package.dir, &prepared.effective_app_dir, false);
        (package.settings().unwrap_or_default(), cmd, prepared, false)
    } else if package.manifest.runner.is_some() {
        let payload_image = package.manifest.payload.as_deref().map(|p| package.dir.join(p));
        let (runner, deps, mounts) = gizlet_packages::layout::RunnerMounts::mount_app(library, &package, payload_image.as_deref(), std::process::id())
            .map_err(|e| format!("cannot start {id}: {e}"))?;
        let prepared = prepare_assets(gizlet_packages::local_assets::is_runtime_pm(&package, Some(runner.id())))?;
        let runner_mount = mounts.path_for(runner.id());
        let rt_entries = mounts.runtime_entries(&deps);
        let dir_override = (prepared.effective_app_dir != package.dir).then_some(prepared.effective_app_dir.as_path());
        let entry_override = prepared.effective_entry.as_deref();
        let cmd = apps::runner_command_in(
            library,
            &package,
            dir_override,
            entry_override,
            &runner,
            runner_mount,
            &rt_entries,
            mounts.payload_path(),
            lang,
            swap_ab,
            args,
            run_as.as_ref(),
        )
        .map_err(|e| format!("cannot prepare {id}: {e}"))?;
        let program = if runner.dir.join(&runner.manifest.entry).is_file() {
            runner.dir.join(&runner.manifest.entry)
        } else {
            runner_mount.join(&runner.manifest.entry)
        };
        runner_mounts = Some(mounts);
        (program, cmd, prepared, true)
    } else {
        let (deps, mounts) = if package.manifest.runtimes.is_empty() {
            (Vec::new(), None)
        } else {
            let (deps, mounts) = gizlet_packages::layout::RunnerMounts::mount_native_runtimes(library, &package)
                .map_err(|e| format!("cannot start {id}: {e}"))?;
            (deps, Some(mounts))
        };
        let mut prepared = prepare_assets(false)?;
        let rt_entries = mounts.as_ref().map(|m| m.runtime_entries(&deps)).unwrap_or_default();
        let payload_sqfs = package.dir.join(gizlet_packages::storage_v2::NATIVE_PAYLOAD_SQFS);
        let (program, cmd) = if payload_sqfs.is_file() {
            let mounted = gizlet_packages::layout::NativePayloadMount::mount(
                library,
                id,
                &payload_sqfs,
                std::process::id(),
            )
            .map_err(|e| format!("cannot start {id}: {e}"))?;
            let inspect_entry = mounted.path().join(&package.manifest.entry);
            let needs_view = gizlet_packages::storage_v2::native_app_needs_overlay(&package.dir)
                || prepared.mount_plan.is_some();
            if needs_view && cfg!(target_os = "linux") {
                gizlet_packages::local_assets::merge_native_payload_into_plan(
                    id,
                    &package.dir,
                    mounted.path(),
                    &mut prepared,
                );
            } else if cfg!(target_os = "linux") {
                prepared.effective_app_dir = mounted.path().to_path_buf();
            }
            let effective = if cfg!(target_os = "linux") {
                prepared.effective_app_dir.as_path()
            } else {
                package.dir.as_path()
            };
            let cmd = apps::command_in(
                library,
                &package,
                &rt_entries,
                Some(effective),
                Some(&inspect_entry),
                lang,
                swap_ab,
                args,
                run_as.as_ref(),
            )
            .map_err(|e| format!("cannot prepare {id}: {e}"))?;
            let program = effective.join(&package.manifest.entry);
            native_mount = Some(mounted);
            (program, cmd)
        } else {
            let effective = (prepared.effective_app_dir != package.dir)
                .then_some(prepared.effective_app_dir.as_path());
            let cmd = apps::command_in(
                library,
                &package,
                &rt_entries,
                effective,
                Some(&package.entry()),
                lang,
                swap_ab,
                args,
                run_as.as_ref(),
            )
            .map_err(|e| format!("cannot prepare {id}: {e}"))?;
            let program = effective.unwrap_or(&package.dir).join(&package.manifest.entry);
            (program, cmd)
        };
        runner_mounts = mounts;
        (program, cmd, prepared, true)
    };
    for (k, v) in &prepared_assets.envs {
        cmd.env(k, v);
    }
    if let Some(plan) = prepared_assets.mount_plan {
        match resolve_mount_plan_strategy(
            id,
            &plan,
            run_as.is_some(),
            gizlet_base::users::is_root(),
            cfg!(target_os = "linux"),
        )? {
            MountPlanStrategy::None => {}
            MountPlanStrategy::ViaDropPrivileges => {
                let encoded = serde_json::to_string(&plan).map_err(|e| format!("cannot encode mount plan: {e}"))?;
                cmd.env(gizlet_packages::local_assets::ENV_INTERNAL_MOUNT_SPEC, encoded);
            }
            MountPlanStrategy::PreExecRoot => {
                #[cfg(target_os = "linux")]
                {
                    use std::os::unix::process::CommandExt;
                    // SAFETY: runs in child process right before exec while root.
                    unsafe {
                        cmd.pre_exec(move || {
                            gizlet_packages::local_assets::apply_mount_plan(&plan).map_err(std::io::Error::other)?;
                            if let Some(view_dir) = &plan.overlay_view_dir {
                                std::env::set_current_dir(view_dir)?;
                            }
                            Ok(())
                        });
                    }
                }
            }
        }
    }
    if record_played {
        library.record_played(id);
    }
    // Its own root filesystem, which it builds its tree on without root.
    let rootfs = match (&run_as, package.manifest.rootfs.as_deref()) {
        (Some(_), Some(image)) => Some(gizlet_packages::layout::Rootfs::mount(id, &package.dir.join(image)).map_err(|e| format!("cannot start {id}: {e}"))?),
        _ => None,
    };
    if let Some(rootfs) = &rootfs {
        cmd.env("GIZLET_ROOTFS", rootfs.path());
    }
    // Before every app: only root reaches uinput and the overlay, whatever udev did since boot.
    if run_as.is_some() {
        if let Err(error) = gizlet_packages::layout::private_devices(&gizlet_packages::layout::PRIVATE_DEVICES.map(Path::new)) {
            return Err(format!("cannot start {id}: {error}"));
        }
    }
    cmd.env_remove(gizlet_base::names::INTERNAL_DESKTOP_USERNS_ENV)
        .env_remove(gizlet_base::names::DESKTOP_GUARD_ENV)
        .env_remove(gizlet_base::names::DESKTOP_CGROUP_ENV)
        .env_remove(gizlet_base::names::DESKTOP_PRESSURE_ENV)
        .env_remove(gizlet_base::names::DESKTOP_MEDIA_ENV)
        .env_remove(gizlet_base::names::DESKTOP_USERNS_FD_ENV)
        .env_remove(crate::host_broker::ARGS_FILE_ENV);
    if run_as.is_some() && package.manifest.desktop_session == Some(apps::DesktopSession::Container) {
        cmd.env(gizlet_base::names::INTERNAL_DESKTOP_USERNS_ENV, "1");
    }
    // What it may ask of root through `gizlet`, plus its filtered virtual input broker.
    let broker = match &run_as {
        Some(user) => {
            let caller = crate::broker::Caller {
                id: id.into(),
                service,
                uid: user.uid,
                lang: lang.into(),
                swap_ab,
                mode,
                args: args.to_vec(),
                desktop_session: package.manifest.desktop_session,
            };
            let broker = crate::broker::Broker::start(caller, library.prefix()).map_err(|e| format!("cannot start {id}: {e}"))?;
            cmd.env(gizlet_base::names::BROKER_ENV, broker.path());
            Some(broker)
        }
        None => None,
    };
    // What the profile granted it beyond `gizlet`'s commands, for its launcher the requests for
    // apps meant for the screen's owner, and for every app the end of its run once a program asks
    // for the screen, one it runs itself too (see `crate::host_broker`).
    let host_broker = match (&run_as, host_ctx) {
        (Some(user), Some(ctx)) => {
            let paths = crate::handoff::Paths::system();
            let backend = crate::host_broker::device::Device::new(library.prefix().to_path_buf(), paths.clone());
            #[cfg(target_os = "linux")]
            let backend = {
                let mut backend = backend;
                backend.prepare_media(&ctx, &mut cmd)?;
                backend
            };
            let backend = std::sync::Arc::new(backend);
            let host = crate::host_broker::HostBroker::start(ctx, backend, user.uid, paths).map_err(|e| format!("cannot start {id}: {e}"))?;
            if let Some(path) = host.path() {
                cmd.env(crate::host_broker::HOST_SOCK_ENV, path);
            }
            Some(host)
        }
        _ => None,
    };
    let uinput_broker = match &run_as {
        Some(user) => {
            let uinput = crate::uinput_broker::UinputBroker::start(user.uid, id)
                .map_err(|e| format!("cannot start {id}: {e}"))?;
            cmd.env(gizlet_base::names::UINPUT_SOCK_ENV, uinput.path());
            Some(uinput)
        }
        None => None,
    };
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        // The app inherits the lock too, so anything it leaves running keeps it.
        unsafe { libc::fcntl(running.as_raw_fd(), libc::F_SETFD, 0) };
    }
    // A heavy app needs the memory an app playing in the background holds,
    // unless that app is this one, which comes forward instead. The answer
    // comes once that app has ended, within four seconds.
    #[cfg(all(unix, feature = "gizlet-os"))]
    if package.manifest.kind() == Kind::App && package.manifest.heavy() {
        let make_room = crate::system_ui::proto::ControlLine::MakeRoom(id.to_owned());
        if let Some(answer) = crate::system_ui::client::request(&make_room, std::time::Duration::from_secs(6)) {
            if let Some(stopped) = answer.strip_prefix("stopped ") {
                println!("background audio stopped: {stopped}");
            }
        }
    }
    // While the profile's launcher has the screen, `gizlet start` and the system menu may ask it for an app.
    let active = mode.is_launcher().then(|| ActiveLauncher::mark(id));
    // When the hardware launch overlay is covering the display, let raylib apps defer
    // `drmModeSetCrtc` until their first `SwapScreenBuffer()` so the overlay stays up
    // through texture/font/asset init instead of revealing a blank initial buffer.
    #[cfg(all(target_os = "linux", feature = "gizlet-os"))]
    if launch_splash.0
        && std::env::var_os("GIZLET_DEFER_CRTC").is_none()
        && !cmd.get_envs().any(|(k, _)| k == std::ffi::OsStr::new("GIZLET_DEFER_CRTC"))
    {
        cmd.env("GIZLET_DEFER_CRTC", "1");
    }
    // Finish the boot splash right before spawning the profile's default launcher
    // so DRM master is released cleanly with no intermediate app-launch screen.
    #[cfg(all(target_os = "linux", feature = "gizlet-os"))]
    if let Some(splash) = boot_splash.take() {
        if !splash.finish(crate::splash::FINISH_WAIT) {
            eprintln!("gizlet: the boot splash did not finish in time");
        }
    }
    // Pressing Home ends the app, or opens the system menu, which can end it
    // or send it to the background; either way the launcher comes back.
    // Only `Mode::Launcher` stands in for Home (stack bottom); `Mode::Preview`
    // sits on top of the built-in Launcher so FN Quit returns to its detail page.
    let mut app_pid = None;
    let outcome = crate::supervise::run_app_with(
        id,
        &mut cmd,
        package.manifest.desktop_session,
        mode == gizlet_packages::permissions::Mode::Launcher,
        |pid, foreground| {
            #[cfg(all(target_os = "linux", feature = "gizlet-os"))]
            launch_splash.disarm();
            app_pid = Some(pid);
            if let Some(broker) = &broker {
                broker.started(pid, foreground);
            }
        },
    )
    .map_err(|e| format!("cannot start {}: {e}", program.display()))?;
    drop(running);
    drop(active);
    #[cfg(all(target_os = "linux", feature = "gizlet-os"))]
    gizlet_device::drm_reset::clear_non_primary_planes();
    let mut clear_next = false;
    let mut return_home = false;
    let status = match outcome {
        crate::supervise::Outcome::Ended(status) => status,
        // Quitting from the FN menu pops one layer (and clears any racing next handoff);
        // quitting the profile's launcher leaves the person on the built-in home.
        crate::supervise::Outcome::Quit(status) => {
            clear_next = true;
            status
        }
        // Returning home unwinds every Target::App layer straight to home.
        crate::supervise::Outcome::ReturnHome(status) => {
            return_home = true;
            status
        }
        // It ended after coming back from the background: its status went to the run that started it.
        crate::supervise::Outcome::EndedAway => {
            drop(uinput_broker);
            drop(host_broker);
            drop(broker);
            drop(native_mount);
            drop(runner_mounts);
            drop(rootfs);
            std::process::exit(0);
        }
        // In the background it goes on with its root filesystem, which a process of its own keeps
        // until it ends, and its broker and host proxy listen again, at the same paths, once it
        // comes forward.
        crate::supervise::Outcome::Background => {
            drop(uinput_broker);
            drop(host_broker);
            drop(broker);
            if let Err(error) = crate::handoff::Paths::system().request_return_home() {
                eprintln!("gizlet: cannot record background return home: {error}");
            }
            if let (Some(rootfs), Some(pid)) = (rootfs, app_pid) {
                if let Err(error) = rootfs.keep_for(id, pid) {
                    eprintln!("gizlet: {error}; {id}'s root filesystem stays mounted until it runs again");
                }
            }
            if let (Some(mounts), Some(pid)) = (runner_mounts, app_pid) {
                if let Err(error) = mounts.keep_for(pid) {
                    eprintln!("gizlet: {error}; {id}'s runtime mounts stay active until it exits");
                }
            }
            if let (Some(native), Some(pid)) = (native_mount, app_pid) {
                if let Err(error) = native.keep_for(pid) {
                    eprintln!("gizlet: {error}; {id}'s native payload mount stays active until it exits");
                }
            }
            std::process::exit(0);
        }
    };
    // Drop brokers before updating handoff state so a dying app cannot race another apps.launch.
    drop(uinput_broker);
    drop(host_broker);
    drop(broker);
    if return_home {
        if mode == gizlet_packages::permissions::Mode::Launcher {
            crate::handoff::Paths::system().stay_home(true);
        }
        if let Err(error) = crate::handoff::Paths::system().request_return_home() {
            eprintln!("gizlet: cannot record return home: {error}");
        }
    } else if clear_next {
        if mode == gizlet_packages::permissions::Mode::Launcher {
            crate::handoff::Paths::system().stay_home(true);
        }
        if let Err(error) = crate::handoff::Paths::system().clear_next() {
            eprintln!("gizlet: cannot clear pending handoff: {error}");
        }
    }
    drop(native_mount);
    drop(runner_mounts);
    drop(rootfs);
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            std::process::exit(128 + signal);
        }
    }
    std::process::exit(status.code().unwrap_or(1));
}

/// Asks the launcher on the screen to quit and start the app; it comes back
/// when the app exits.
pub fn start(library: &Library, id: &str) -> Result<(), String> {
    if !cfg!(feature = "gizlet-os") {
        return run(library, id, &[]);
    }
    gizlet_base::parental::check_launch(library.prefix(), id)?;
    let (pkg, _) = open_program(library, id, true)?;
    if !pkg.manifest.assets.is_empty() {
        let mounted_volumes = gizlet_packages::local_assets::MountedVolumes::detect();
        gizlet_packages::local_assets::check_launch_readiness(library, &pkg, &mounted_volumes)
            .map_err(|e| format!("cannot start {id}: {e}"))?;
    }
    if !launcher_running() {
        return Err(format!("no launcher is on the screen; use gizlet run {id}"));
    }
    request_launch(id).map_err(|e| format!("{}: {e}", apps::LAUNCH_REQUEST))?;
    println!("the launcher hands the screen to {id}");
    Ok(())
}

/// Writes the request the launcher's start script reads.
/// Each request is written to its own file, then renamed over the request,
/// so two at once never publish a partial or each other's ID.
pub fn request_launch(id: &str) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU32, Ordering};
    static SEQ: AtomicU32 = AtomicU32::new(0);
    let tmp = format!("{}.{}-{}.new", apps::LAUNCH_REQUEST, std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
    let result = std::fs::write(&tmp, format!("{id}\n")).and_then(|()| std::fs::rename(&tmp, apps::LAUNCH_REQUEST));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn launcher_running() -> bool {
    ActiveLauncher::running().is_some() || builtin_launcher_running()
}

fn builtin_launcher_running() -> bool {
    let Some(pid) = std::fs::read_to_string(apps::LAUNCHER_PID).ok().and_then(|p| p.trim().parse::<u32>().ok()) else {
        return false;
    };
    std::fs::read(format!("/proc/{pid}/cmdline"))
        .is_ok_and(|c| String::from_utf8_lossy(&c).contains("gizlet-launcher"))
}

/// [`crate::handoff::ACTIVE`] while this run supervises the profile's launcher: `ID PID`.
struct ActiveLauncher;

impl ActiveLauncher {
    fn mark(id: &str) -> ActiveLauncher {
        let line = format!("{id} {}\n", std::process::id());
        if let Err(error) = gizlet_packages::permissions::write_private(std::path::Path::new(crate::handoff::ACTIVE), line.as_bytes()) {
            eprintln!("gizlet: {}: {error}", crate::handoff::ACTIVE);
        }
        ActiveLauncher
    }

    /// The profile's launcher on the screen, if its run is still there.
    fn running() -> Option<String> {
        let text = std::fs::read_to_string(crate::handoff::ACTIVE).ok()?;
        let (id, pid) = text.trim().split_once(' ')?;
        let pid: u32 = pid.parse().ok()?;
        let alive = std::fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|c| String::from_utf8_lossy(&c).contains("run"));
        alive.then(|| id.to_string())
    }
}

impl Drop for ActiveLauncher {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(crate::handoff::ACTIVE);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MountPlanStrategy {
    None,
    ViaDropPrivileges,
    PreExecRoot,
}

/// Enforces desktop session launch invariants before any mount or process setup:
/// - `desktop_session = "container"` cannot run as a profile launcher.
/// - A `rootfs` app with retained container overlay state but no `desktop_session`
///   declaration (e.g. a pre-`desktop_session` package after an OS upgrade) is
///   refused fail-closed rather than running outside the desktop guard.
fn check_desktop_launch_contract(
    prefix: &Path,
    id: &str,
    manifest: &apps::Manifest,
    mode: gizlet_packages::permissions::Mode,
) -> Result<(), String> {
    if manifest.desktop_session == Some(apps::DesktopSession::Container) && mode.is_launcher() {
        return Err(format!("{id} is a container desktop session, which cannot be a launcher"));
    }
    if manifest.kind() != Kind::Service
        && manifest.desktop_session.is_none()
        && manifest.rootfs.is_some()
        && gizlet_packages::layout::has_container_overlay_state(prefix, id)
    {
        return Err(format!(
            "cannot start {id}: this container desktop package predates desktop_session; update it from the Store"
        ));
    }
    Ok(())
}

/// Decides how a non-empty [`local_assets::MountPlan`] is applied at launch time.
///
/// On Linux, kernel read-only bind/overlay mounts require either the privileged
/// `--drop-privileges` handoff (`via_drop_privs == true`) or root privileges (`is_root == true`).
/// Non-root Linux launches with local assets are rejected explicitly before spawning the app,
/// rather than silently skipping mounts and exposing nonexistent `/run/gizlet-app-view/<id>`
/// or unmounted `<pkg_dir>/<mount>` paths.
pub(crate) fn resolve_mount_plan_strategy(
    app_id: &str,
    plan: &gizlet_packages::local_assets::MountPlan,
    via_drop_privs: bool,
    is_root: bool,
    is_linux: bool,
) -> Result<MountPlanStrategy, String> {
    if plan.is_empty() {
        return Ok(MountPlanStrategy::None);
    }
    if via_drop_privs {
        return Ok(MountPlanStrategy::ViaDropPrivileges);
    }
    if !is_linux {
        return Ok(MountPlanStrategy::None);
    }
    if is_root {
        Ok(MountPlanStrategy::PreExecRoot)
    } else {
        Err(format!(
            "cannot start {app_id}: mounting local assets read-only on Linux requires root privileges"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn non_root_linux_launch_with_local_assets_is_explicitly_rejected() {
        let empty = gizlet_packages::local_assets::MountPlan {
            app_id: "io.gizlet.demo".into(),
            pkg_dir: PathBuf::from("/data/device/packages/apps/io.gizlet.demo"),
            payload_lower: None,
            root_overlay_lower: None,
            overlay_view_dir: None,
            binds: Vec::new(),
        };
        let with_overlay = gizlet_packages::local_assets::MountPlan {
            root_overlay_lower: Some(PathBuf::from("/media/tf2/demo")),
            overlay_view_dir: Some(PathBuf::from("/run/gizlet-app-view/io.gizlet.demo")),
            ..empty.clone()
        };
        let with_bind = gizlet_packages::local_assets::MountPlan {
            binds: vec![gizlet_packages::local_assets::BindMountSpec {
                source: PathBuf::from("/media/tf2/game.gba"),
                target: PathBuf::from("/data/device/packages/apps/io.gizlet.demo/rom.gba"),
                kind: apps::AssetKind::File,
            }],
            ..empty.clone()
        };

        // Empty plan needs no mounts on any platform or privilege level.
        assert_eq!(resolve_mount_plan_strategy("io.gizlet.demo", &empty, false, false, true).unwrap(), MountPlanStrategy::None);

        // Non-root Linux without `--drop-privileges` must fail cleanly rather than silently passing broken paths.
        let err_ov = resolve_mount_plan_strategy("io.gizlet.demo", &with_overlay, false, false, true)
            .expect_err("non-root Linux launch with root overlay must fail explicitly");
        assert!(err_ov.contains("requires root privileges"), "{err_ov}");
        let err_bind = resolve_mount_plan_strategy("io.gizlet.demo", &with_bind, false, false, true)
            .expect_err("non-root Linux launch with bind mounts must fail explicitly");
        assert!(err_bind.contains("requires root privileges"), "{err_bind}");

        // Privileged Gizlet OS (`--drop-privileges`) and root Linux select their respective mount paths.
        assert_eq!(
            resolve_mount_plan_strategy("io.gizlet.demo", &with_overlay, true, false, true).unwrap(),
            MountPlanStrategy::ViaDropPrivileges
        );
        assert_eq!(
            resolve_mount_plan_strategy("io.gizlet.demo", &with_bind, false, true, true).unwrap(),
            MountPlanStrategy::PreExecRoot
        );

        // Non-Linux host launches pass direct local paths without kernel mounts.
        assert_eq!(
            resolve_mount_plan_strategy("io.gizlet.demo", &with_bind, false, false, false).unwrap(),
            MountPlanStrategy::None
        );
    }

    #[test]
    fn pre_desktop_session_container_package_is_refused_fail_closed() {
        use gizlet_packages::permissions::Mode;
        let root = std::env::temp_dir().join(format!("gizlet-desktop-contract-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let id = "dev.example.container";
        let container = apps::Manifest::parse(&format!(
            r#"{{"schema":3,"kind":"app","id":"{id}","name":"Desktop","version":"0.2.0","tier":"lite","target":"aarch64-unknown-linux-gnu","entry":"bin/launch","rootfs":"desktop.sqfs","desktop_session":"container"}}"#
        ))
        .unwrap();
        let guarded = apps::Manifest::parse(
            r#"{"schema":3,"kind":"app","id":"dev.example.guarded","name":"Shell","version":"0.1.0","tier":"lite","target":"aarch64-unknown-linux-gnu","entry":"bin/shell","desktop_session":"guarded"}"#,
        )
        .unwrap();
        let legacy_rootfs = apps::Manifest::parse(&format!(
            r#"{{"schema":3,"kind":"app","id":"{id}","name":"Desktop","version":"0.1.1","tier":"lite","target":"aarch64-unknown-linux-gnu","entry":"bin/launch","rootfs":"desktop.sqfs"}}"#
        ))
        .unwrap();

        assert!(check_desktop_launch_contract(&root, id, &container, Mode::App).is_ok());
        assert!(check_desktop_launch_contract(&root, id, &container, Mode::Launcher).is_err());
        assert!(check_desktop_launch_contract(&root, "dev.example.guarded", &guarded, Mode::Launcher).is_ok());
        // Before container state is recorded, an ordinary rootfs app is allowed.
        assert!(check_desktop_launch_contract(&root, id, &legacy_rootfs, Mode::App).is_ok());
        // Once container state is recorded, a manifest lacking desktop_session is refused fail-closed.
        gizlet_packages::layout::record_container_desktop(&root, id).unwrap();
        let err = check_desktop_launch_contract(&root, id, &legacy_rootfs, Mode::App).unwrap_err();
        assert!(err.contains("predates desktop_session"), "{err}");
        // Once updated to declare desktop_session = "container", launch succeeds again.
        assert!(check_desktop_launch_contract(&root, id, &container, Mode::App).is_ok());

        let _ = std::fs::remove_dir_all(&root);
    }
}
