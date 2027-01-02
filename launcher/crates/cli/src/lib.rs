//! `gizlet`: installs, lists, runs and removes apps, and installs and
//! controls services, from the shell. On Gizlet OS `/usr/bin/gizlet` points
//! to the CLI installed alongside the launcher.

gizlet_base::same_target!();

use gizlet_account::Device;
use gizlet_base::profiles::{self, Profiles};
use gizlet_base::settings;
use gizlet_packages::apps::{self, Kind, Library};
use gizlet_packages::services::{self, Service};
use gizlet_packages::store::{self, Store};
use gizlet_session::launch;
use std::path::Path;

const USAGE: &str = "\
usage: gizlet <command>

  install FILE.gzl [ASSET.gzla ...]
                         install or update an app or a service for every
                         profile (sibling .gzla packs are also auto-discovered)
  uninstall ID           remove an app, or stop and remove a service; every
                         profile keeps its data of it
  list                   list installed apps
  run ID [ARGS]          run an app, or a service's settings, here and wait
                         for it; pressing Home (FN) ends it
  start ID               hand the screen from the launcher to an app, or to
                         a service's settings
  host COMMAND [--json]  from an app: ask for what its profile granted it
                         (its apps, status, system pages, files, saves,
                         packages); gizlet host alone lists the commands
  session --launcher PATH
                         run the screen's programs in turn from boot
                         (start.sh does)
  download submit -|list|status ID|cancel ID|watch|capabilities [--json]
  shared usage [APP] [--json] | clear APP --yes | migrate PATH --json
  target                 print this device's target triple and tier
  network site           print this device's official Gizlet HTTPS origin
  network endpoint [--json]
                         print this device's cached STUN public endpoint
  input resolve [--json | --sh]
                         print the resolved Gizlet input mapping from
                         GIZLET_INPUT_CONFIG and GIZLET_SWAP_AB as JSON
                         (default) or POSIX shell KEY=VALUE assignments

  store search [WORDS]   search the Gizlet Store for compatible apps and services
  store info LINK        show an app's page: a short link such as
                         gizlet.io/rocket, or a GitHub repository
  store install LINK [--dev]
                         install an app or a service from its short link
                         or GitHub repository: its stable releases, or with
                         --dev its development ones too (a gizlet with only
                         development releases follows dev anyway)
  store channel ID [stable|dev]
                         show or set the update channel the Store follows
                         for an installed gizlet, for every profile
  store updates          list updates for what the Store installed, each
                         from its own channel
  store upgrade [ID...]  install those updates, all of them without IDs; back
                         on stable, an older stable release replaces a
                         development one
  store login            sign this device in to gizlet.io: its downloads,
                         earlier ones too, count toward the account's Fame,
                         and apps' AI uses its account
  store logout           sign this device out
  store like LINK        like a gizlet as the signed-in account
  store unlike LINK      remove that like
  store likes            list the gizlets the signed-in account likes
  store rate LINK STARS  rate a gizlet 1 to 5 stars as the signed-in account
  store unrate LINK      clear the signed-in account's rating of a gizlet
  store comments LINK [--cursor ID] [--json]
                         list public comments on a gizlet
  store comment LINK [--reply ID] TEXT...
                         post a comment or reply as the signed-in account
  store delete-comment ID
                         delete one of the signed-in account's comments

  ai status              show whether apps may use AI and the account
  ai enable|disable      let apps use AI through http://127.0.0.1:8766/v1,
                         for every profile, or not
  ai serve               run the AI gateway here (gizlet-ai.service does)

  service list           list installed services: ID, version, state,
                         whether it starts at boot, and name
  service status ID      show a service's state, unit, folders and settings
  service settings ID    open a service's settings here (as run ID)
  service start|stop|restart ID
                         start or stop a service now
  service enable|disable ID
                         start a service at boot, or not
  service logs ID [-f]   show a service's log

  profile list           list the profiles: ID, name, and whether it is the
                         current one or the next boot's
  profile current        show the current profile's ID and name
  profile create NAME    create an empty profile
  profile rename PROFILE NAME
                         rename a profile
  profile switch PROFILE [--pin-stdin]
                         switch profiles. Leaving a controlled profile
                         requires the parent PIN from standard input
  profile delete PROFILE --yes
                         delete a profile other than the current one, with
                         all its data
PROFILE is a profile's ID or name.

  inbox apply            make the changes a computer left on the card in
                         <prefix>/device/inbox (gizlet-inbox.service does at
                         every boot) and write <prefix>/device/info.json
  inbox status           show the changes waiting there and how the latest
                         ones went

  assets scan [--root PATH]... [--deep | --rematch] [--background | --status | --cancel] [--json]
                         manually scan TF2/storage and rebuild asset-index.json
  assets list [APP_ID] [--json]
                         list Schema 4/5 asset slots and their status
  assets remove-volume VOLUME
                         remove one cached volume from asset-index.json (keeps files)
  assets bind APP_ID SLOT PATH
                         manually bind a local directory, ROM file, or single-ROM .zip
  screenshot take [--app ID] | list [--json] | export [--to tf1|tf2] [--all | PATH] | delete PATH
                         capture, list, export to TF1/TF2, or delete screenshots
  assets import APP_ID SLOT ARCHIVE
                         import a local .zip or .gzla into device/user-assets/
  assets unbind APP_ID SLOT
                         unbind a local asset slot (never deletes external files)
  assets dlc-install APP_ID SLOT
                         download and install one hosted DLC pack from the Store
  assets dlc-remove APP_ID SLOT
                         remove one optional hosted DLC pack, keeping saves

  remote                 show Remote Connection's Wi-Fi Access: the switch,
                         the account, the service, its addresses and the
                         computers and browsers connected
  remote on|off          turn Wi-Fi Access on or off: the web page and API
                         for computers and browsers signed in to this
                         device's Gizlet account (sign in first)
  remote browsers on|off let browsers sign in too, over plain HTTP, or not
                         (off until turned on)
  remote disconnect ID   end a connected computer's or browser's session
  remote serve           run the service here (gizlet-remote.service does)
  usb-relay serve        run the USB reverse network relay (gizlet-usb-relay.service does)
  bt-remote serve        run Bluetooth remote UHID + ATVV voice daemon
  inputd serve|ensure|status|reload
                         run or inspect the unified virtual gamepad daemon (gizlet-inputd.service)
  diag [--json]          print full redacted hardware, boot, and sleep diagnostics
  diag video [--json]    check video backends and decode a 1080p H.264 frame offscreen
  diag save              save the diagnostics report to /var/lib/gizlet/device/diagnostics/
                         and GIZLETBOOT/diagnostics/ (on Gizlet OS)
  test [auto|manual]     start the on-device Launcher compatibility test (default: auto)
  test --status [--json] show the current test and last completed steps
  test --cancel          stop a running test (or hold Start+Select on the handheld)
  test --verdict normal|abnormal|skip
                         record a human verdict for the current manual item

  system storage status [--json]
                         show TF1 partition layout (3-part vs 4-part), sizes, and migration eligibility
  system storage migrate-v2 [--yes] [--no-reboot]
                         clean rebuildable caches, verify gates, write gizlet-migrate-v2.req to p1, and reboot
  system storage finish-migrate-v2 [--json]
                         run Stage 5 & 6 idempotent migration from ext4 p3 to exFAT TF1 p4

Apps install in /media/tf1/apps/<ID> (4-partition TF1) or <prefix>/device/packages/apps/<ID>
and services in <prefix>/device/packages/services/<ID>, for every profile. Each profile keeps
an app's files in <profile>/apps/<ID> and a service's state in <profile>/services/<ID>.
The prefix is /var/lib/gizlet on Gizlet OS (with /data symlink), or GIZLET_PREFIX;
the current profile is mounted at /run/gizlet/profile.";

/// Runs a subcommand and returns its exit status.
pub fn main(args: &[String]) -> i32 {
    let (command, rest) = args.split_first().map_or(("help", &[][..]), |(command, rest)| (command.as_str(), rest));
    // Root's `gizlet run` starting an app as its own user (see `Credentials::wrap`): the app's
    // environment, including its private HOME, is as the run gave it.
    if command == gizlet_base::users::DROP_PRIVILEGES {
        return launch::drop_privileges(rest);
    }
    // Root never reads configuration from the apps' home.
    gizlet_base::users::secure_root_env();
    // Root's `gizlet run` keeping a background app's root filesystem (see `Rootfs::keep_for`).
    if command == gizlet_packages::layout::KEEP_ROOTFS {
        if !gizlet_base::users::is_root() {
            eprintln!("gizlet: {command} is for root");
            return gizlet_session::broker::REFUSED;
        }
        let [id, pid] = rest else { return 2 };
        let Ok(pid) = pid.parse() else { return 2 };
        return match gizlet_packages::layout::keep_rootfs(id, pid) {
            Ok(()) => 0,
            Err(error) => {
                eprintln!("gizlet: cannot keep the root filesystem of {id}: {error}");
                1
            }
        };
    }
    if command == gizlet_packages::layout::KEEP_MOUNTS {
        if !gizlet_base::users::is_root() {
            eprintln!("gizlet: {command} is for root");
            return gizlet_session::broker::REFUSED;
        }
        return match gizlet_packages::layout::keep_mounts(rest) {
            Ok(()) => 0,
            Err(error) => {
                eprintln!("gizlet: cannot keep runner mounts: {error}");
                1
            }
        };
    }
    // The boot session's loop (`start.sh`): root's alone.
    if command == "session" {
        return gizlet_session::handoff::command(rest);
    }
    // The host proxy's protocol on a computer, with made-up apps: needs nothing of root's.
    #[cfg(unix)]
    if command == "host" && rest.first().map(String::as_str) == Some("mock") {
        return gizlet_session::host_broker::mock::command(&rest[1..]);
    }
    if command == "--castd" && rest.is_empty() {
        return match gizlet_cast::daemon::run(gizlet_base::paths::prefix()) {
            Ok(()) => 0,
            Err(error) => {
                eprintln!("gizlet-castd: {error}");
                1
            }
        };
    }
    #[cfg(target_os = "linux")]
    if command == "--pw-selftest" && rest.is_empty() {
        if !gizlet_base::users::is_root() {
            eprintln!("gizlet: --pw-selftest requires root");
            return gizlet_session::broker::REFUSED;
        }
        return match gizlet_device::pipewire::linux::run_native_selftest() {
            Ok(()) => {
                println!("pw-selftest-ok");
                0
            }
            Err(error) => {
                eprintln!("gizlet: pipewire selftest failed: {error}");
                1
            }
        };
    }
    #[cfg(all(target_os = "linux", feature = "gizlet-os"))]
    if command == "--volume-keys" && rest.len() == 1 {
        return match gizlet_device::volume_keys::listen(&rest[0]) {
            Ok(()) => 0,
            Err(error) => {
                eprintln!("volume keys: {error}");
                1
            }
        };
    }
    // Without root on Gizlet OS, as every app and service runs: the root
    // `gizlet run` that started the program runs what it may.
    if !gizlet_base::users::is_root() && !needs_no_root(command) {
        #[cfg(unix)]
        if command == "host" {
            if let Some(status) = gizlet_session::host_broker::desktop_storage(rest) {
                return status;
            }
        }
        if let Some(socket) = std::env::var_os(gizlet_base::names::BROKER_ENV) {
            return gizlet_session::broker::forward(Path::new(&socket), args);
        }
        if gizlet_base::users::on_device() {
            // A service, which has no broker, reads the site or public endpoint root published.
            if command == "network" && rest == ["site"] {
                if let Some(origin) = gizlet_base::sites::published() {
                    println!("{origin}");
                    return 0;
                }
                eprintln!("gizlet: the device's site is not known yet; try again once the Launcher has started");
                return gizlet_session::broker::DEFERRED;
            }
            if command == "network" && (rest == ["endpoint"] || rest == ["endpoint", "--json"]) {
                if let Some(ep) = gizlet_base::sites::published_endpoint() {
                    if rest.len() == 2 {
                        if let Ok(json) = serde_json::to_string(&ep) {
                            println!("{json}");
                            return 0;
                        }
                    } else {
                        println!("{}", ep.endpoint);
                        return 0;
                    }
                }
                eprintln!("gizlet: the device's public endpoint is not known yet; try again once the Launcher has started");
                return gizlet_session::broker::DEFERRED;
            }
            eprintln!("gizlet: `gizlet {command}` needs the Launcher: this program runs without root, so start it from the Launcher");
            return gizlet_session::broker::REFUSED;
        }
    }
    if command == "network" {
        if rest == ["site"] {
            println!("{}", gizlet_base::sites::current(&gizlet_base::paths::prefix()).origin());
            return 0;
        }
        if rest == ["endpoint"] || rest == ["endpoint", "--json"] {
            let prefix = gizlet_base::paths::prefix();
            let ep = gizlet_base::sites::cached_endpoint(&prefix).or_else(|| {
                let _ = gizlet_base::sites::current(&prefix);
                gizlet_base::sites::cached_endpoint(&prefix)
            });
            if let Some(ep) = ep {
                if rest.len() == 2 {
                    if let Ok(json) = serde_json::to_string(&ep) {
                        println!("{json}");
                        return 0;
                    }
                } else {
                    println!("{}", ep.endpoint);
                    return 0;
                }
            }
            eprintln!("gizlet: no public endpoint is cached yet");
            return 1;
        }
        eprintln!("usage: gizlet network <site|endpoint [--json]>");
        return 2;
    }
    if command == "input" {
        return gizlet_device::input_resolve::run(rest);
    }
    // An app's `gizlet host ...`, which its broker runs here as root.
    #[cfg(unix)]
    if command == "host" {
        return gizlet_session::host_broker::command(rest);
    }
    if cfg!(feature = "gizlet-os") && command == "ota" {
        return match gizlet_packages::ota::command(rest) {
            Ok(()) => 0,
            Err(message) => {
                eprintln!("gizlet: {message}");
                1
            }
        };
    }
    #[cfg(all(feature = "gizlet-os", target_os = "linux"))]
    if command == "ota-worker" && rest.is_empty() {
        return match gizlet_packages::ota::jobs::serve() {
            Ok(()) => 0,
            Err(message) => {
                eprintln!("Gizlet OTA: {message}");
                1
            }
        };
    }
    #[cfg(all(feature = "gizlet-os", target_os = "linux"))]
    if command == "store" && rest == ["worker"] {
        return match gizlet_packages::store_jobs::serve() {
            Ok(()) => 0,
            Err(message) => {
                eprintln!("gizlet store worker: {message}");
                1
            }
        };
    }
    #[cfg(all(feature = "gizlet-os", target_os = "linux"))]
    if command == "assets-worker" && rest.is_empty() {
        return match gizlet_packages::local_assets::jobs::serve() {
            Ok(()) => 0,
            Err(message) => {
                eprintln!("gizlet assets-worker: {message}");
                1
            }
        };
    }
    let library = Library::open();
    let status = match (command, rest) {
        ("help" | "--help" | "-h", _) => {
            println!("{USAGE}\n\nPrinting:\n{}", gizlet_print::cli::USAGE);
            if cfg!(feature = "gizlet-os") {
                println!("\nOn Gizlet OS:\n  update FILE|HTTPS_URL  install a signed Launcher and CLI update\n  system reload-runtime FILE.sqfs\n                         activate a local runtime image for new launches\n  system ota status|check|install TAG\n                         check or stage an official device update\n  system ota channel [stable|dev]\n                         show or set the system update channel (cards\n                         with /usr/lib/gizlet/features/system-channel)");
            }
            Ok(())
        }
        ("install", rest) if !rest.is_empty() => install_args(&library, rest),
        ("uninstall" | "remove", [id]) => uninstall(&library, id),
        ("list", []) => {
            list(&library);
            Ok(())
        }
        // The session starts the profile's launcher, or one being tried out, this way.
        ("run", [flag, id]) if matches!(flag.as_str(), "--launcher-mode" | "--preview") => {
            if !gizlet_base::users::is_root() {
                eprintln!("gizlet: {flag} is for the boot session");
                return gizlet_session::broker::REFUSED;
            }
            let mode = if flag == "--preview" { gizlet_packages::permissions::Mode::Preview } else { gizlet_packages::permissions::Mode::Launcher };
            // SELECT held as it is about to start: the system home instead, as after quitting it
            // from the FN menu (see `gizlet_session::hold_select`).
            if mode == gizlet_packages::permissions::Mode::Launcher && gizlet_session::hold_select::held() {
                println!("gizlet: SELECT is held, so the system home stays instead of {id}");
                gizlet_session::handoff::Paths::system().stay_home(true);
                return 0;
            }
            launch::run_with_recovery(&library, id, &[], true, mode)
        }
        ("run", [id, args @ ..]) => launch::run(&library, id, args),
        ("start", [id]) => launch::start(&library, id),
        ("target", []) => {
            println!("{} {}", apps::device_target(), apps::device_tier());
            Ok(())
        }
        ("service" | "services", rest) => service(&library, rest),
        ("ai", rest) => ai(&library, rest),
        ("remote", rest) => remote(&library, rest),
        ("bt-remote", rest) => bt_remote(library.device_dir(), rest),
        ("inputd", rest) => inputd_command(library.prefix(), library.device_dir(), rest),
        ("usb-relay", rest) => usb_relay(library.prefix(), rest),
        ("diag" | "diagnostics", rest) => diag_command(&library, rest),
        ("test" | "compat", rest) => compatibility_test_command(&library, rest),
        ("store", rest) => store_command(&library, rest),
        ("profile" | "profiles", rest) => profile(&library, rest),
        ("inbox", rest) => inbox(&library, rest),
        ("assets" | "asset", rest) => assets_command(&library, rest),
        ("system", [sub, rest @ ..]) if sub == "storage" => storage_command(&library, rest),
        ("system", [sub]) if sub == "ssh-inhibit" => ssh_inhibit_command(),
        ("storage", rest) => storage_command(&library, rest),
        ("print", rest) => gizlet_print::cli::main(rest),
        ("screenshot" | "screenshots", rest) => screenshot_command(&library, rest),
        #[cfg(unix)]
        ("download" | "shared", rest) => gizlet_packages::downloads::command(&library, command, rest),
        ("install" | "uninstall" | "remove" | "list" | "run" | "start" | "target", _) => {
            Err(format!("wrong arguments for {command}\n{USAGE}"))
        }
        _ => {
            eprintln!("gizlet: unknown command {command}\n{USAGE}");
            return 2;
        }
    };
    match status {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("gizlet: {e}");
            1
        }
    }
}

/// What a program without root runs itself, needing nothing of root's:
/// `input resolve` reads the caller's own `GIZLET_INPUT_CONFIG` and
/// `GIZLET_SWAP_AB`, as an app's launch script runs it before it enters a
/// user namespace of its own.
fn needs_no_root(command: &str) -> bool {
    matches!(command, "help" | "--help" | "-h" | "input" | "target")
}

/// `gizlet ai ...`: the AI gateway apps reach at http://127.0.0.1:8766/v1.
fn bt_remote(device_dir: std::path::PathBuf, args: &[String]) -> Result<(), String> {
    #[cfg(unix)]
    {
        match args {
            [sub] if sub == "serve" => gizlet_controllers::bt_remote::daemon::run_serve(device_dir)
                .map_err(|e| format!("bt-remote serve: {e}")),
            _ => Err("usage: gizlet bt-remote serve".into()),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (device_dir, args);
        Err("gizlet bt-remote is only supported on Linux".into())
    }
}

fn inputd_command(prefix: &Path, device_dir: std::path::PathBuf, args: &[String]) -> Result<(), String> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["serve"] => {
            #[cfg(target_os = "linux")]
            {
                gizlet_controllers::inputd::daemon::run(prefix.to_path_buf(), device_dir)
                    .map_err(|e| format!("inputd serve: {e}"))
            }
            #[cfg(not(target_os = "linux"))]
            {
                let _ = (prefix, device_dir);
                Err("gizlet inputd serve is only supported on Linux".into())
            }
        }
        ["ensure"] => gizlet_controllers::inputd::ensure_running(prefix),
        ["reload"] => {
            if gizlet_controllers::inputd::send_command_oneshot(&gizlet_controllers::inputd::InputdCommand::Reload) {
                Ok(())
            } else {
                Err("gizlet-inputd is not running".into())
            }
        }
        ["status"] | ["status", "--json"] => {
            let Some(snap) = gizlet_controllers::inputd::query_snapshot() else {
                return Err("gizlet-inputd is not running".into());
            };
            if words.len() == 2 {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&snap).map_err(|e| format!("serialize status: {e}"))?
                );
            } else {
                println!(
                    "gizlet-inputd: {} physical device(s), active slots {:?}, profile_default(ab={}, xy={}, custom={}, dpad_stick={}), fg={:?}, suspend={:?}, app_overrides={}, rumble={}",
                    snap.devices.len(),
                    snap.active_slots,
                    snap.app_input.default.is_ab_swapped(),
                    snap.app_input.default.is_xy_swapped(),
                    snap.app_input.default.custom_button_count(),
                    snap.app_input.default.effective_dpad_stick(),
                    snap.foreground_app,
                    snap.suspend_mode,
                    snap.app_input.apps.len(),
                    snap.config.rumble_enabled
                );
                for dev in &snap.devices {
                    let prof = snap.config.effective_profile(&dev.id, &dev.name);
                    println!("  {} ({:?}) [{}] -> {:?}", dev.name, dev.transport, dev.id, prof.slot_mode);
                }
            }
            Ok(())
        }
        _ => Err("usage: gizlet inputd <serve|ensure|status [--json]|reload>".into()),
    }
}

fn usb_relay(prefix: &Path, args: &[String]) -> Result<(), String> {
    #[cfg(unix)]
    {
        match args {
            [sub] if sub == "serve" => gizlet_usb_link::usb_relay::run_serve(prefix),
            _ => Err("usage: gizlet usb-relay serve".into()),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (prefix, args);
        Err("gizlet usb-relay is only supported on Unix".into())
    }
}

fn ai(library: &Library, args: &[String]) -> Result<(), String> {
    use gizlet_ai::{gateway, AiSettings};
    use gizlet_base::names::BASE_URL;
    let prefix = library.prefix();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["status"] => {
            let on = if AiSettings::load(prefix).enabled { "on" } else { "off" };
            let account = Device::new(prefix).account().map_or_else(|| "not signed in".to_string(), |a| format!("signed in as {}", a.label()));
            println!("apps may use AI: {on}\ngizlet.io: {account}\ngateway: {BASE_URL}");
            Ok(())
        }
        ["enable" | "disable"] => {
            let enabled = args[0] == "enable";
            AiSettings { enabled }.save(prefix).map_err(|e| format!("{}: {e}", AiSettings::path(prefix).display()))?;
            println!("apps may use AI: {}", if enabled { "on" } else { "off" });
            Ok(())
        }
        // The ExecStart of gizlet-ai.service.
        ["serve"] => gateway::serve(gateway::Config::new(prefix.to_path_buf())),
        _ => Err(format!("usage: gizlet ai status|enable|disable|serve\n{USAGE}")),
    }
}

/// `gizlet remote ...`: Remote Connection's Wi-Fi Access, the web page and
/// API for computers and browsers of the account this device is signed in to.
fn remote(library: &Library, args: &[String]) -> Result<(), String> {
    use gizlet_account::wifi_access::{Identity, RemoteSettings};
    use gizlet_remote::{lan, Status};
    let prefix = library.prefix();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        [] | ["status"] => {
            let settings = RemoteSettings::load(prefix);
            println!("wi-fi access: {}", if settings.enabled { "on" } else { "off" });
            println!("browser access: {}", if settings.browsers { "on" } else { "off" });
            match Device::new(prefix).account() {
                Some(account) => println!("account: {}", account.label()),
                None => println!("account: signed out; `gizlet store login` to use Wi-Fi Access"),
            }
            if let Some(identity) = Identity::load(prefix) {
                println!("key: {}", identity.key());
            }
            match Status::read(prefix) {
                Some(status) => {
                    match status.tls_port {
                        Some(tls) => println!("service: running, port {} and https {tls} (pid {})", status.port, status.pid),
                        None => println!("service: running, port {} (pid {})", status.port, status.pid),
                    }
                    let (urls, local) = gizlet_remote::urls(&status, &gizlet_base::machine::hostname());
                    for url in urls.iter().chain(local.iter()) {
                        println!("address: {url}");
                    }
                    if urls.is_empty() {
                        println!("address: none until a network connects");
                    }
                    for client in gizlet_remote::clients(prefix) {
                        let kind = match client.kind {
                            lan::ClientKind::Desktop => "computer",
                            lan::ClientKind::Browser => "browser",
                        };
                        println!("client: {} {kind} {}", client.id, client.label());
                    }
                }
                None => println!("service: not running"),
            }
            Ok(())
        }
        ["on" | "off"] => {
            let enabled = args[0] == "on";
            if enabled && !gizlet_account::signed_in(prefix) {
                return Err("sign in first: `gizlet store login`; Wi-Fi Access is only for this device's own Gizlet account".into());
            }
            if cfg!(feature = "gizlet-os") {
                gizlet_remote::set_enabled(prefix, enabled)?;
            } else {
                // A computer's Launcher starts the page while the switch is on; off stops it at once.
                RemoteSettings { enabled, ..RemoteSettings::load(prefix) }.save(prefix).map_err(|e| format!("{}: {e}", RemoteSettings::path(prefix).display()))?;
                if !enabled {
                    gizlet_remote::stop_local(prefix);
                }
            }
            println!("wi-fi access: {}", if enabled { "on: for computers and browsers signed in to this device's Gizlet account" } else { "off" });
            Ok(())
        }
        ["browsers", on @ ("on" | "off")] => {
            gizlet_remote::set_browsers(prefix, *on == "on")?;
            println!("browser access: {}", if *on == "on" { "on: browsers signed in to this device's account may use it, over plain HTTP" } else { "off" });
            Ok(())
        }
        ["disconnect", id] => {
            if !gizlet_remote::clients(prefix).iter().any(|c| c.id == *id) {
                return Err(format!("no client {id} is connected; `gizlet remote` lists them"));
            }
            gizlet_remote::disconnect(prefix, id)?;
            println!("disconnected {id}");
            Ok(())
        }
        // The ExecStart of gizlet-remote.service.
        ["serve"] => gizlet_remote::serve(prefix.to_path_buf()),
        _ => Err(format!("usage: gizlet remote [status|on|off|browsers on|off|disconnect ID|serve]\n{USAGE}")),
    }
}

fn install_args(library: &Library, args: &[String]) -> Result<(), String> {
    let mut gzl: Option<&Path> = None;
    let mut assets: Vec<std::path::PathBuf> = Vec::new();
    let mut channel: Option<store::Channel> = None;
    for arg in args {
        if arg == "--dev" {
            channel = Some(store::Channel::Dev);
            continue;
        }
        if arg.starts_with('-') {
            return Err(format!("wrong arguments for install\n{USAGE}"));
        }
        let path = Path::new(arg);
        if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("gzla")) {
            assets.push(path.to_path_buf());
        } else if gzl.is_none() {
            gzl = Some(path);
        } else {
            return Err(format!("wrong arguments for install\n{USAGE}"));
        }
    }
    let Some(file) = gzl else {
        return Err(format!("wrong arguments for install\n{USAGE}"));
    };
    install(library, file, &assets, channel)
}

fn install(library: &Library, file: &Path, assets: &[std::path::PathBuf], channel: Option<store::Channel>) -> Result<(), String> {
    if file.extension().is_none_or(|e| e != "gzl") {
        return Err(format!("{} is not a .gzl package", file.display()));
    }
    // A file replaces what the Store installed; the Store no longer updates it.
    let app = Store::new(library)
        .install_file_with_assets(library, file, assets, channel)
        .map_err(|e| e.to_string())?;
    let m = &app.manifest;
    if m.kind() == Kind::Service {
        let service = library.service(&m.id)?;
        let boot = if service.boot { "starts at boot" } else { "does not start at boot" };
        println!("installed the service {} {} ({}) in {}: {}, {boot}", m.id, m.version, m.name, app.dir.display(), service.state.word());
        return Ok(());
    }
    println!("installed {} {} ({}) in {}", m.id, m.version, m.name, app.dir.display());
    Ok(())
}

fn uninstall(library: &Library, id: &str) -> Result<(), String> {
    let kind = Store::new(library).uninstall(library, id).map_err(|e| e.to_string())?;
    if kind == Kind::Service {
        println!("removed the service {id}: stopped, unregistered and deleted; each profile keeps its state");
    } else {
        println!("removed {id}; each profile keeps its files");
    }
    Ok(())
}

/// `gizlet profile ...`: the local profiles.
fn profile(library: &Library, args: &[String]) -> Result<(), String> {
    let profiles = Profiles::open();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        [] | ["list"] => {
            let current = profiles.current_id()?;
            let next = profiles.next_id();
            for p in profiles.list() {
                let mut marks = Vec::new();
                if p.id == current {
                    marks.push("current");
                }
                if next.as_deref() == Some(p.id.as_str()) && p.id != current {
                    marks.push("next boot");
                }
                println!("{}\t{}\t{}", p.id, p.label(), marks.join(", "));
            }
            Ok(())
        }
        ["current"] => {
            let p = profiles.current()?;
            println!("{}\t{}", p.id, p.label());
            Ok(())
        }
        ["create", name] => {
            let p = profiles.create(name)?;
            println!("created the profile {} ({})", p.label(), p.id);
            Ok(())
        }
        ["rename", key, name] => {
            let p = profiles.rename(key, name)?;
            println!("renamed {} to {}", p.id, p.label());
            Ok(())
        }
        ["switch", key] | ["switch", key, "--pin-stdin"] => {
            let mut pin = String::new();
            let supplied = if args.len() == 3 {
                use std::io::{self, BufRead, IsTerminal, Read};
                if io::stdin().is_terminal() {
                    return Err("use the Launcher's PIN keyboard or pipe the parent PIN to --pin-stdin".into());
                }
                io::stdin().lock().take(11).read_line(&mut pin).map_err(|error| error.to_string())?;
                Some(pin.trim_end_matches(['\r', '\n']))
            } else { None };
            let p = services::prepare_switch(library, &profiles, key, supplied)?;
            if !profiles::switch_restarts() {
                println!("switched to {} ({})", p.label(), p.id);
                return Ok(());
            }
            println!("stopped the services; restarting into {} ({})", p.label(), p.id);
            profiles::restart()
        }
        ["delete", key, "--yes"] | ["delete", "--yes", key] => {
            let p = profiles.delete(key)?;
            println!("deleted the profile {} ({}) with all its data", p.label(), p.id);
            Ok(())
        }
        ["delete", key] => {
            let p = profiles.find(key)?;
            Err(format!("this deletes {} ({}) with its settings, saves, service state and home folder; run `gizlet profile delete {} --yes`", p.label(), p.id, p.id))
        }
        _ => Err(format!("wrong arguments for profile\n{USAGE}")),
    }
}

/// `gizlet inbox ...`: the changes a desktop Launcher left on the card.
fn inbox(library: &Library, args: &[String]) -> Result<(), String> {
    use gizlet_packages::inbox::{self, Pending, Status};
    let prefix = library.prefix();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        // Run by gizlet-inbox.service at every boot, beside the Launcher.
        ["apply"] => {
            let applied = inbox::apply(library, &inbox::OtaUpdates, &mut |outcome| println!("{}", outcome.line()));
            // What the handheld is, after the changes, whether they could be made or not.
            let described = inbox::write_info(prefix).map_err(|e| format!("cannot write {}: {e}", inbox::info_path(prefix).display()));
            let applied = applied?;
            match (&applied.plan, applied.newer) {
                (_, Some(schema)) => println!("the changes waiting need a newer Gizlet OS (plan schema {schema})"),
                (None, None) => println!("no changes waiting"),
                (Some(plan), None) => {
                    let earlier = if applied.earlier > 0 { format!(", {} at an earlier boot", applied.earlier) } else { String::new() };
                    let left = if applied.finished { String::new() } else { format!("; {} wait for the next boot", applied.deferred) };
                    println!("plan {plan}: {} done, {} rejected{earlier}{left}", applied.done, applied.rejected);
                }
            }
            described
        }
        ["status"] => {
            let state = inbox::state(prefix);
            match &state.pending {
                Pending::Nothing => println!("no changes waiting"),
                Pending::Plan(plan) => {
                    let from = if plan.from.is_empty() { String::new() } else { format!(" from {}", plan.from) };
                    let created = plan.created.as_deref().map(|at| format!(", written {at}")).unwrap_or_default();
                    println!("plan {}{from}{created}: {} changes", plan.id, plan.changes.len());
                }
                Pending::Newer { id, schema } => println!("plan {id} needs a newer Gizlet OS (schema {schema})"),
                Pending::Unreadable(problem) => println!("unreadable plan: {problem}"),
            }
            if state.applying {
                match state.progress() {
                    Some((done, total)) => println!("applying now: {done} of {total} finished"),
                    None => println!("applying now"),
                }
            }
            if let Some(results) = &state.results {
                let finished = results.finished.as_deref().map_or_else(|| "not finished".to_string(), |at| format!("finished {at}"));
                let from = if results.from.is_empty() { String::new() } else { format!(" from {}", results.from) };
                println!("latest results: plan {}{from}, started {}, {finished}: {} done, {} rejected, {} deferred",
                         results.plan, results.started, results.count(Status::Done), results.count(Status::Rejected), results.count(Status::Deferred));
                for outcome in &results.results {
                    println!("  {}", outcome.line());
                }
            }
            Ok(())
        }
        _ => Err(format!("wrong arguments for inbox\n{USAGE}")),
    }
}

fn list(library: &Library) {
    for app in library.scan() {
        let m = &app.manifest;
        println!("{}\t{}\t{}", m.id, m.version, m.name);
    }
}

/// `gizlet store ...`: the Gizlet Store, which needs no account; signing in
/// lets downloads count toward one.
fn store_command(library: &Library, args: &[String]) -> Result<(), String> {
    let store = Store::new(library);
    let lang = settings::current().language.app_code();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let fail = |e: store::Error| e.to_string();
    match args.as_slice() {
        ["search", words @ ..] => {
            let found = store.search(&words.join(" ")).map_err(fail)?;
            if found.is_empty() {
                println!("no apps or services found");
            }
            for g in found {
                let dev = if g.dev_only() { "\tdev only" } else { "" };
                println!("{}\t{}\t{}{dev}", g.repo, g.version.as_deref().unwrap_or("-"), g.name_for(lang));
            }
            Ok(())
        }
        ["info", link] => {
            let detail = store.detail(&store.resolve(link).map_err(fail)?).map_err(fail)?;
            let g = &detail.summary;
            println!("{} {} ({})", g.name_for(lang), g.version.as_deref().unwrap_or("-"), g.id);
            println!("repository: {}", g.repo);
            if g.is_unlisted() {
                println!("unlisted: not reviewed for the Store's lists");
            }
            if let Some(d) = g.description_for(lang) {
                println!("{d}");
            }
            if g.is_service() {
                println!("a background service: it starts now and at boot, as its own user");
                match g.capabilities.as_deref() {
                    Some([]) => println!("capabilities: none"),
                    Some(capabilities) => println!("capabilities: {}", capabilities.join(" ")),
                    None => {}
                }
            }
            if let Some(p) = detail.package_here() {
                println!("package: {} ({} bytes)", p.file, p.total_size().unwrap_or(0));
            } else {
                println!("no package for {} ({})", apps::device_target(), apps::device_tier());
            }
            if let Some(channels) = &g.channels {
                let stable = channels.stable.as_ref().map_or("none yet", |r| r.version.as_str());
                println!("stable: {stable}");
                if let Some(dev) = &channels.dev {
                    println!("dev: {}", dev.version);
                }
            }
            if let Some(origin) = store.origin(&g.id) {
                println!("installed: {} from {}, on the {} channel", origin.version, origin.repo, origin.channel);
            }
            Ok(())
        }
        ["install", link] | ["install", link, "--dev"] | ["install", "--dev", link] => {
            let channel = args.contains(&"--dev").then_some(store::Channel::Dev);
            if let Some(requester) = brokered_for() {
                return install_for(library, &store, &requester, link, channel, lang);
            }
            let local_path = Path::new(link);
            if local_path.extension().is_some_and(|e| e.eq_ignore_ascii_case("gzl")) && local_path.exists() {
                return install(library, local_path, &[], channel);
            }
            let repo = store.resolve(link).map_err(fail)?;
            let app = store.install(library, &repo, channel, &mut progress()).map_err(fail)?;
            eprintln!();
            let m = &app.manifest;
            if m.kind() == Kind::Service {
                let state = library.service(&m.id).map(|s| s.state.word().to_string()).unwrap_or_else(|_| "installed".into());
                println!("installed the service {} {} ({}) from {repo}: {state}", m.id, m.version, m.name_for(lang));
            } else {
                println!("installed {} {} ({}) from {repo}", m.id, m.version, m.name_for(lang));
            }
            Ok(())
        }
        ["updates"] => {
            let all = store.updates(library).map_err(fail)?;
            for u in &all {
                match u.status.as_str() {
                    "unverified" => eprintln!("{}: installed without GitHub's id for {}; install it again to update it", u.id, u.repo),
                    "repository_changed" => eprintln!("{}: {} is now another repository; it is not updated from there", u.id, u.repo),
                    _ => {}
                }
                if u.needs_update() {
                    let min = u.min_unprivileged.as_deref().unwrap_or_default();
                    eprintln!("{}: needs an update: {} needed root; {min} and later run without it", u.id, u.installed);
                }
            }
            let updates: Vec<_> = all.into_iter().filter(|u| u.has_update()).collect();
            if updates.is_empty() {
                println!("everything from the Store is up to date");
            }
            for u in updates {
                let back = if u.is_downgrade() { "\tback to stable" } else { "" };
                println!("{}\t{} -> {}\t{}{back}", u.id, u.installed, u.version.as_deref().unwrap_or("-"), u.name_for(lang));
            }
            Ok(())
        }
        ["channel", id] => {
            let origin = store.origin(id).ok_or_else(|| format!("{id} is not installed from the Store"))?;
            println!("{}", origin.channel);
            Ok(())
        }
        ["channel", id, channel] => {
            let channel = store::Channel::parse(channel).ok_or_else(|| format!("{channel} is not a channel: stable or dev"))?;
            store.set_channel(library, id, channel).map_err(fail)?;
            println!("{id} follows the {channel} channel");
            // Checked at once: what the channel offers now.
            match store.updates(library).map_err(fail)?.into_iter().find(|u| u.id == *id) {
                Some(u) if u.has_update() => {
                    let version = u.version.as_deref().unwrap_or("-");
                    let what = if u.is_downgrade() { "back to stable" } else { "an update" };
                    println!("{what}: {} -> {version}; run `gizlet store upgrade {id}`", u.installed);
                }
                Some(u) if u.status == "current" => {
                    let channels = (channel == store::Channel::Stable)
                        .then(|| store.detail(&u.repo).ok().and_then(|d| d.summary.channels))
                        .flatten();
                    if store::keeps_dev_notice(channel, channels.as_ref()) {
                        println!("it has no stable release yet: {} stays until one is published", u.installed);
                    } else {
                        println!("{} is the newest on this channel", u.installed);
                    }
                }
                _ => {}
            }
            Ok(())
        }
        ["upgrade", ids @ ..] => {
            if let Some(requester) = brokered_for() {
                let [id] = ids else { return Err("an app may update one Store app at a time: gizlet store upgrade ID".into()) };
                return upgrade_for(library, &store, &requester, id, lang);
            }
            let updates = store.updates(library).map_err(fail)?;
            for id in ids {
                if !updates.iter().any(|u| u.id == *id && u.has_update()) {
                    return Err(format!("{id} has no update from the Store"));
                }
            }
            let chosen: Vec<_> = updates.iter().filter(|u| u.has_update() && (ids.is_empty() || ids.contains(&u.id.as_str()))).collect();
            if chosen.is_empty() {
                println!("everything from the Store is up to date");
            }
            for u in chosen {
                let app = store.upgrade(library, u, &mut progress()).map_err(fail)?;
                eprintln!();
                println!("updated {} {} -> {}", app.manifest.id, u.installed, app.manifest.version);
            }
            Ok(())
        }
        ["login"] => {
            let device = Device::new(library.prefix());
            if let Some(account) = device.check_account().then(|| device.account()).flatten() {
                println!("signed in to {} as {}; `gizlet store logout` first to change", account.origin, account.label());
                return Ok(());
            }
            let code = device.sign_in_code().map_err(fail)?;
            println!("open {} and enter the code {}", code.verification_uri, code.user_code);
            let account = device.sign_in(&code, &|| false).map_err(fail)?;
            println!("signed in as {} <{}>", account.label(), account.email);
            // Wi-Fi Access is on once signed in, until switched off.
            if cfg!(feature = "gizlet-os") {
                match gizlet_remote::set_enabled(library.prefix(), true) {
                    Ok(()) => println!("wi-fi access: on"),
                    Err(error) => eprintln!("gizlet: cannot start Wi-Fi Access: {error}"),
                }
            }
            Ok(())
        }
        ["logout"] => {
            Device::new(library.prefix()).sign_out();
            if cfg!(feature = "gizlet-os") {
                let _ = gizlet_remote::stop();
            }
            println!("signed out");
            Ok(())
        }
        ["like", link] | ["unlike", link] => {
            let want = args[0] == "like";
            let repo = store.resolve(link).map_err(fail)?;
            let state = store.set_liked(&repo, want).map_err(fail)?;
            let name = if state.repo.is_empty() { repo } else { state.repo };
            if state.liked {
                println!("liked {name} ({} likes)", state.likes);
            } else {
                println!("no longer liking {name} ({} likes)", state.likes);
            }
            Ok(())
        }
        ["likes"] => {
            let repos = store.liked_repos().map_err(fail)?;
            if repos.is_empty() {
                println!("no liked gizlets");
            }
            for repo in repos {
                println!("{repo}");
            }
            Ok(())
        }
        ["rate", link, stars] => {
            let stars: u8 = stars.parse().map_err(|_| format!("{stars} is not a star count (1-5)"))?;
            let repo = store.resolve(link).map_err(fail)?;
            let state = store.set_rating(&repo, stars).map_err(fail)?;
            let name = if state.repo.is_empty() { repo } else { state.repo };
            if let Some(r) = state.rating.filter(|r| r.count > 0) {
                println!("rated {name} {stars} stars (avg {:.1}, {} ratings)", r.average.unwrap_or(stars as f32), r.count);
            } else {
                println!("rated {name} {stars} stars");
            }
            Ok(())
        }
        ["unrate", link] => {
            let repo = store.resolve(link).map_err(fail)?;
            let state = store.clear_rating(&repo).map_err(fail)?;
            let name = if state.repo.is_empty() { repo } else { state.repo };
            println!("cleared rating for {name}");
            Ok(())
        }
        ["comments", link, rest @ ..] => {
            let mut cursor: Option<&str> = None;
            let mut as_json = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i] {
                    "--cursor" if i + 1 < rest.len() && cursor.is_none() => {
                        cursor = Some(rest[i + 1]);
                        i += 2;
                    }
                    "--json" if !as_json => {
                        as_json = true;
                        i += 1;
                    }
                    _ => return Err("usage: gizlet store comments LINK [--cursor ID] [--json]".into()),
                }
            }
            let repo = store.resolve(link).map_err(fail)?;
            let page = store.comments(&repo, cursor).map_err(fail)?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&page).map_err(|e| e.to_string())?);
                return Ok(());
            }
            if page.comments.is_empty() {
                println!("no comments");
            }
            for c in &page.comments {
                if c.deleted {
                    println!("#{}\t[deleted]", c.id);
                } else {
                    let dev = if c.author.developer { " [developer]" } else { "" };
                    println!("#{}\t{}{dev}\t{}", c.id, c.author.display_name(), c.body.as_deref().unwrap_or(""));
                }
                for r in &c.replies {
                    let dev = if r.author.developer { " [developer]" } else { "" };
                    println!("  #{}\t{}{dev}\t{}", r.id, r.author.display_name(), r.body.as_deref().unwrap_or(""));
                }
            }
            if let Some(next) = page.next_cursor {
                println!("next_cursor: {next}");
            }
            Ok(())
        }
        ["comment", link, rest @ ..] if !rest.is_empty() => {
            let (parent_id, text_parts) = match rest {
                ["--reply", id, words @ ..] if !words.is_empty() => {
                    let pid: u64 = id.parse().map_err(|_| format!("{id} is not a comment ID"))?;
                    (Some(pid), words)
                }
                ["--reply", ..] => return Err("usage: gizlet store comment LINK [--reply ID] TEXT...".into()),
                words => (None, words),
            };
            let repo = store.resolve(link).map_err(fail)?;
            let created = store.post_comment(&repo, &text_parts.join(" "), parent_id).map_err(fail)?;
            println!("posted comment #{}", created.id);
            Ok(())
        }
        ["delete-comment", id] => {
            let id: u64 = id.parse().map_err(|_| format!("{id} is not a comment ID"))?;
            store.delete_comment(id).map_err(fail)?;
            println!("deleted comment #{id}");
            Ok(())
        }
        _ => Err(format!("wrong arguments for store\n{USAGE}")),
    }
}

/// The app this command runs for, when the broker runs it for one.
fn brokered_for() -> Option<String> {
    std::env::var(gizlet_base::names::FOR_ENV).ok().filter(|id| gizlet_base::names::is_valid_id(id))
}

/// Installs are a parent's choice in kids mode.
fn refuse_in_kids_mode(library: &Library) -> Result<(), String> {
    use gizlet_base::parental::Parental;
    let prefix = library.prefix();
    let parental = Parental::read(&Parental::path_in(prefix)).map_err(|e| format!("cannot read parental controls: {e}"))?;
    if parental.has_pin() && parental.kids(&Profiles::new(prefix.to_path_buf()).current_id()?) {
        return Err("apps cannot install anything in kids mode".into());
    }
    Ok(())
}

/// What became of an install an app asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Requested {
    /// Accepted on the overlay and handed to the Store's queue, once.
    Queued,
    /// Left in [`gizlet_session::confirm::queue_dir`] for the Launcher's dialog, which queues it if accepted there.
    Waiting,
}

/// Asks the player whether to let `request.requester_id` install `request`'s gizlet, then does
/// what they answered: `install` (the Store's queue) once accepted on the overlay, nothing when
/// declined, and nothing yet when the request waits for the Launcher in `library`'s
/// [`gizlet_session::confirm::queue_dir`]. Kids mode and what apps may not ask for are refused before this.
pub fn request_install(
    library: &Library,
    request: &gizlet_session::confirm::InstallRequest,
    channel: Option<store::Channel>,
    install: impl FnOnce() -> Result<(), String>,
) -> Result<Requested, String> {
    use gizlet_session::confirm::{ask_install_in, locked_out, lockout_message, queue_dir, ConfirmResult};
    let queue = queue_dir(library.prefix());
    // An app that answered a confirmation with the wrong sequence earlier this boot is not asked for.
    if locked_out(&queue, &request.requester_id) {
        return Err(lockout_message(&request.requester_id));
    }
    match ask_install_in(&queue, request, channel) {
        ConfirmResult::Accepted => install().map(|()| Requested::Queued),
        ConfirmResult::Declined if locked_out(&queue, &request.requester_id) => Err(lockout_message(&request.requester_id)),
        ConfirmResult::Declined => Err(format!("installing {} was declined", request.target_name)),
        ConfirmResult::Deferred => Ok(Requested::Waiting),
    }
}

/// [`request_install`] from the broker: a request waiting for the Launcher exits with status 75.
fn confirmed(library: &Library, request: gizlet_session::confirm::InstallRequest, channel: Option<store::Channel>, install: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    if request_install(library, &request, channel, install)? == Requested::Waiting {
        eprintln!("gizlet: installing {} {} waits for confirmation in the Launcher", request.target_name, request.version);
        std::process::exit(gizlet_session::broker::DEFERRED);
    }
    Ok(())
}

fn requester_name(library: &Library, id: &str, lang: &str) -> String {
    library.get(id).map(|app| app.manifest.name_for(lang).to_string()).unwrap_or_else(|_| id.to_string())
}

/// `gizlet store install LINK` from the app `requester`: a Store app, never
/// a service or a file, once the player says so.
fn install_for(library: &Library, store: &Store, requester: &str, link: &str, channel: Option<store::Channel>, lang: &str) -> Result<(), String> {
    refuse_in_kids_mode(library)?;
    let fail = |e: store::Error| e.to_string();
    let repo = store.resolve(link).map_err(fail)?;
    let detail = store.detail(&repo).map_err(fail)?;
    let g = &detail.summary;
    let name = g.name_for(lang).to_string();
    if g.is_service() {
        return Err(format!("{name} is a service: apps may only ask to install apps; install services from the Store in the Launcher"));
    }
    // Exactly what the Store's queue installs: the offer of the channel asked for, or of the one
    // the Store follows for it, with its version and package size.
    let (offer, effective) = store.offer_on(&repo, channel).map_err(fail)?;
    if offer.kind != "app" {
        return Err(format!("{name} is a service: apps may only ask to install apps; install services from the Store in the Launcher"));
    }
    let request = gizlet_session::confirm::InstallRequest {
        action: gizlet_session::confirm::Action::Install,
        requester_id: requester.into(),
        requester_name: requester_name(library, requester, lang),
        target_key: repo.clone(),
        target_name: name.clone(),
        version: offer.version.clone(),
        size_bytes: offer.package.size.unwrap_or(0),
        detail: None,
    };
    let job = gizlet_packages::store_jobs::Request {
        repo: repo.clone(),
        id: offer.id.clone(),
        name: name.clone(),
        operation: gizlet_packages::store_jobs::Operation::Install(Kind::App),
        channel: Some(effective),
    };
    confirmed(library, request, Some(effective), || queue_for(library, store, job, lang))
}

/// `gizlet store upgrade ID` from the app `requester`: an update of a Store app, once the player says so.
fn upgrade_for(library: &Library, store: &Store, requester: &str, id: &str, lang: &str) -> Result<(), String> {
    refuse_in_kids_mode(library)?;
    if library.get(id)?.manifest.kind() != Kind::App {
        return Err(format!("{id} is a service: apps may only ask to update apps"));
    }
    let updates = store.updates(library).map_err(|e| e.to_string())?;
    let update = updates.iter().find(|u| u.id == id && u.has_update()).ok_or_else(|| format!("{id} has no update from the Store"))?;
    let request = gizlet_session::confirm::InstallRequest {
        action: gizlet_session::confirm::Action::Install,
        requester_id: requester.into(),
        requester_name: requester_name(library, requester, lang),
        target_key: update.repo.clone(),
        target_name: update.name_for(lang).to_string(),
        version: update.version.clone().unwrap_or_default(),
        size_bytes: update.package.as_ref().and_then(|p| p.size).unwrap_or(0),
        detail: None,
    };
    let job = gizlet_packages::store_jobs::Request {
        repo: update.repo.clone(),
        id: update.id.clone(),
        name: update.name_for(lang).to_string(),
        operation: gizlet_packages::store_jobs::Operation::Upgrade(Box::new(update.clone())),
        channel: None,
    };
    confirmed(library, request, None, || queue_for(library, store, job, lang))
}

/// Hands an install the player accepted to the Store's queue, which goes on
/// installing it after the app that asked has ended. Without the queue's
/// service, as off Gizlet OS, it installs here and now.
fn queue_for(library: &Library, store: &Store, job: gizlet_packages::store_jobs::Request, lang: &str) -> Result<(), String> {
    let name = job.name.clone();
    #[cfg(all(feature = "gizlet-os", target_os = "linux"))]
    {
        let _ = (store, lang);
        let queued = gizlet_packages::store_jobs::Remote::new(library).submit(vec![job]).map_err(|e| e.to_string())?;
        println!("{}", if queued.is_empty() { format!("{name} is already in the Store's queue") } else { format!("{name} is in the Store's queue") });
        Ok(())
    }
    #[cfg(not(all(feature = "gizlet-os", target_os = "linux")))]
    {
        let app = match &job.operation {
            gizlet_packages::store_jobs::Operation::Upgrade(update) => store.upgrade(library, update, &mut progress()),
            _ => store.install_expecting(library, &job.repo, &job.id, Kind::App, job.channel, &mut progress()),
        }
        .map_err(|e| e.to_string())?;
        eprintln!();
        println!("installed {name}: {} {} ({})", app.manifest.id, app.manifest.version, app.manifest.name_for(lang));
        Ok(())
    }
}

/// Prints download progress on one line of standard error.
fn progress() -> impl FnMut(store::Progress) {
    let mut last = None;
    move |p| {
        let line = match p {
            store::Progress::Downloading(done, total) => format!("downloading {}%", done * 100 / total.max(1)),
            store::Progress::Unpacking(done, total) if total > 0 => format!("unpacking {}%", done * 100 / total),
            store::Progress::Unpacking(_, _) => "unpacking".into(),
            store::Progress::Installing => "installing".into(),
        };
        if last.as_ref() != Some(&line) {
            eprint!("\r{line:<20}");
            last = Some(line);
        }
    }
}

/// `gizlet service ...`: shows and controls services.
fn service(library: &Library, args: &[String]) -> Result<(), String> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        [] | ["list"] => {
            for s in library.services()? {
                let m = &s.package.manifest;
                let boot = if s.boot { "enabled" } else { "disabled" };
                println!("{}\t{}\t{}\t{boot}\t{}", m.id, m.version, s.state.word(), m.name);
            }
            Ok(())
        }
        ["status", id] => {
            print_status(library, &library.service(id)?);
            Ok(())
        }
        ["start", id] => report(library.start_service(id)?),
        ["stop", id] => report(library.stop_service(id)?),
        ["restart", id] => report(library.restart_service(id)?),
        ["enable", id] => report(library.set_service_boot(id, true)?),
        ["disable", id] => report(library.set_service_boot(id, false)?),
        ["settings", id, args @ ..] => {
            library.recover_if_free();
            library.find_service(id)?;
            launch::run_with_recovery(library, id, &args.iter().map(|a| a.to_string()).collect::<Vec<_>>(), false, gizlet_packages::permissions::Mode::App)
        }
        ["logs", id, follow @ ..] if follow.is_empty() || follow == ["-f"] => {
            library.service(id)?;
            let mut journal = std::process::Command::new("journalctl");
            journal.args(["--no-pager", "-u", &services::unit_name(id)]).args(if follow.is_empty() { &["-n", "200"][..] } else { &["-f"][..] });
            gizlet_base::process::isolate_fds(&mut journal);
            let status = journal.status().map_err(|e| format!("cannot run journalctl: {e}"))?;
            if status.success() { Ok(()) } else { Err(format!("journalctl failed ({status})")) }
        }
        // Run by gizlet-services.service at boot.
        ["boot"] => {
            // Before any service or app starts: owners, modes and users as
            // apps and services without root need them, whatever left them otherwise.
            if gizlet_base::users::enforced() {
                gizlet_packages::layout::prepare_now(library);
                // Services without root read the site from /run/gizlet/site.
                gizlet_base::sites::publish_cached(library.prefix());
            }
            // What an app's package install, cut short, left staged.
            #[cfg(unix)]
            gizlet_session::host_broker::files::reclaim_staging(&gizlet_session::host_broker::device::staging_dir(library.prefix()));
            // Print jobs left from before the restart go on.
            if let Err(error) = gizlet_print::spool::Spool::new(library.prefix()).resume() {
                eprintln!("gizlet: cannot resume printing: {error}");
            }
            #[cfg(all(target_os = "linux", feature = "gizlet-os"))]
            if let Err(error) = gizlet_packages::downloads::resume(library) {
                eprintln!("gizlet: cannot resume downloads: {error}");
            }
            #[cfg(all(target_os = "linux", feature = "gizlet-os"))]
            gizlet_base::manual_time::restore_once(library.prefix());
            // The AI gateway runs whatever services are installed, and Remote
            // Connection whenever the device is signed in and its switch is on.
            if cfg!(feature = "gizlet-os") {
                if let Err(error) = gizlet_controllers::inputd::ensure_running(library.prefix()) {
                    eprintln!("gizlet: cannot start gizlet-inputd: {error}");
                }
                if let Err(error) = gizlet_ai::ensure_running(library.prefix()) {
                    eprintln!("gizlet: cannot start the AI gateway: {error}");
                }
                if let Err(error) = gizlet_remote::ensure_running(library.prefix()) {
                    eprintln!("gizlet: cannot start Remote Connection: {error}");
                }
            }
            let started = library.boot_services()?;
            if !started.is_empty() {
                println!("started {}", started.join(" "));
            }
            Ok(())
        }
        // Privileged helpers invoked by a service's unit (ExecStartPre=+ / ExecStopPost=+).
        ["save-clock"] => {
            gizlet_base::manual_time::save_current_if_manual(library.prefix());
            Ok(())
        }
        ["prepare-assets", id] => library.prepare_service_assets(id),
        ["cleanup-assets", id] => library.cleanup_service_assets(id),
        // The ExecStart of each service's unit; returns only on failure.
        ["exec", id] => Err(library.exec_service(id)),
        _ => Err(format!("wrong arguments for service\n{USAGE}")),
    }
}

fn report(service: Service) -> Result<(), String> {
    let boot = if service.boot { "starts at boot" } else { "does not start at boot" };
    println!("{}: {}, {boot}", service.id(), service.state.word());
    Ok(())
}

fn print_status(library: &Library, service: &Service) {
    let m = &service.package.manifest;
    let id = m.id.as_str();
    println!("{id} {} ({})", m.version, m.name);
    match service.pid {
        Some(pid) => println!("state: {} (pid {pid})", service.state.word()),
        None => println!("state: {}", service.state.word()),
    }
    println!("starts at boot: {}", if service.boot { "yes" } else { "no" });
    println!("unit: {}", services::unit_name(id));
    println!("package: {}", service.package.dir.display());
    println!("state folder: {} (this profile's)", library.service_data(id).display());
    if let Some(uid) = gizlet_base::users::uid_of(library.prefix(), id) {
        let capabilities = if m.capabilities.is_empty() { "none".to_string() } else { m.capabilities.join(" ") };
        println!("user: {uid}, capabilities: {capabilities}");
    }
    println!("runtime folder: {}", library.service_runtime(id).display());
    println!("log: gizlet service logs {id}");
    match services::settings_program(m, &service.package.dir) {
        Ok(_) => println!("settings: {} (gizlet start {id})", m.settings.as_deref().unwrap_or_default()),
        Err(problem) => println!("settings: none: {problem}"),
    }
}

fn compatibility_test_command(library: &Library, args: &[String]) -> Result<(), String> {
    if !gizlet_base::users::is_root() { return Err("gizlet test requires root on Gizlet OS".into()); }
    let mut mode = gizlet_diagnostics::compatibility::Mode::Auto;
    let mut status = false;
    let mut json = false;
    let mut cancel = false;
    let mut verdict: Option<String> = None;
    let mut verdict_next = false;
    for arg in args {
        if verdict_next { verdict = Some(arg.clone()); verdict_next = false; continue; }
        match arg.as_str() {
            "auto" | "manual" => mode = gizlet_diagnostics::compatibility::Mode::parse(arg).unwrap(),
            "--status" => status = true,
            "--json" => json = true,
            "--cancel" => cancel = true,
            "--verdict" => verdict_next = true,
            _ => return Err("usage: gizlet test [auto|manual] [--status|--cancel|--verdict normal|abnormal|skip] [--json]".into()),
        }
    }
    if verdict_next { return Err("--verdict needs normal, abnormal, or skip".into()); }
    if let Some(verdict) = verdict {
        gizlet_diagnostics::compatibility::verdict(&verdict).map_err(|error| format!("cannot record compatibility verdict: {error}"))?;
        println!("compatibility test verdict recorded ({verdict})");
        return Ok(());
    }
    if cancel {
        gizlet_diagnostics::compatibility::cancel().map_err(|error| format!("cannot cancel compatibility test: {error}"))?;
        println!("compatibility test cancellation requested");
        return Ok(());
    }
    if status {
        let state = gizlet_diagnostics::compatibility::load(library.prefix()).map_err(|error| format!("cannot read compatibility test state: {error}"))?.unwrap_or_default();
        if json { println!("{}", serde_json::to_string_pretty(&state).map_err(|error| error.to_string())?); }
        else { println!("status: {:?}\nmode: {}\nstep: {}/{}\ncurrent: {}", state.status, state.mode.as_str(), state.step_index, state.step_count, state.current_step.as_deref().unwrap_or("-")); }
        return Ok(());
    }
    gizlet_diagnostics::compatibility::request(mode).map_err(|error| format!("cannot start compatibility test: {error}"))?;
    println!("compatibility test requested ({})", mode.as_str());
    Ok(())
}

fn diag_command(library: &Library, args: &[String]) -> Result<(), String> {
    if let [sub, rest @ ..] = args {
        if sub == "video" {
            return gizlet_diagnostics::video::command(library, rest);
        }
    }
    let report = gizlet_diagnostics::report::collect_live(library.prefix());
    match args {
        [] => {
            print!("{}", report.render_text());
            Ok(())
        }
        [flag] if flag == "--json" => {
            let json = serde_json::to_string_pretty(&report)
                .map_err(|e| format!("failed to serialize diagnostics: {e}"))?;
            println!("{json}");
            Ok(())
        }
        [sub] if sub == "save" => {
            let saved = gizlet_diagnostics::report::save_snapshot(&report, library.prefix(), None)
                .map_err(|e| format!("failed to save diagnostics snapshot: {e}"))?;
            println!("saved: {} ({} bytes)", saved.data_path.display(), saved.bytes);
            if let Some(boot) = saved.boot_path {
                println!("boot:  {}", boot.display());
            } else if let Some(warn) = saved.boot_warning {
                eprintln!("warning: boot partition copy skipped ({warn})");
            }
            Ok(())
        }
        _ => Err("usage: gizlet diag [--json | save | video [--json]]".into()),
    }
}

/// `gizlet assets ...`: manual TF2/storage indexing, local slot bindings, archive import, and single-DLC management.
fn assets_command(library: &Library, args: &[String]) -> Result<(), String> {
    use gizlet_packages::local_assets::{self, MountedVolumes, SlotStatus};
    let args_ref: Vec<&str> = args.iter().map(String::as_str).collect();
    let mounted = MountedVolumes::detect();
    match args_ref.as_slice() {
        ["scan", rest @ ..] => {
            let mut roots: Vec<std::path::PathBuf> = Vec::new();
            let mut json = false;
            let mut background = false;
            let mut status_only = false;
            let mut cancel_only = false;
            let mut deep = false;
            let mut rematch = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i] {
                    // Accepted as a harmless no-op; asset scanning is strictly offline.
                    "--offline" => {}
                    "--json" => json = true,
                    "--background" => background = true,
                    "--status" => status_only = true,
                    "--cancel" => cancel_only = true,
                    "--deep" => deep = true,
                    "--rematch" => rematch = true,
                    "--root" => {
                        let Some(path) = rest.get(i + 1) else {
                            return Err("usage: gizlet assets scan [--root PATH]... [--deep | --rematch] [--background | --status | --cancel] [--json]".into());
                        };
                        roots.push(std::path::PathBuf::from(path));
                        i += 1;
                    }
                    other => return Err(format!("unknown argument {other:?} for assets scan")),
                }
                i += 1;
            }
            if deep && rematch {
                return Err("pass at most one of --deep or --rematch".into());
            }
            let mode = if deep {
                local_assets::ScanMode::Deep
            } else if rematch {
                local_assets::ScanMode::Rematch
            } else {
                local_assets::ScanMode::Fast
            };
            if (background as u8) + (status_only as u8) + (cancel_only as u8) > 1 {
                return Err("pass at most one of --background, --status, or --cancel".into());
            }
            #[cfg(not(all(feature = "gizlet-os", target_os = "linux")))]
            if background || status_only || cancel_only {
                return Err(
                    "background scan service flags (--background/--status/--cancel) require Gizlet OS"
                        .into(),
                );
            }
            if cancel_only {
                let cancelled = local_assets::jobs::cancel(library.prefix())?;
                if json {
                    println!("{{\"cancelled\":{cancelled}}}");
                } else if cancelled {
                    println!("cancelling background asset scan");
                } else {
                    println!("no background asset scan is running");
                }
                return Ok(());
            }
            if status_only {
                let snap = local_assets::jobs::snapshot(library.prefix())?;
                if json {
                    println!("{}", serde_json::to_string_pretty(&snap).map_err(|e| e.to_string())?);
                } else {
                    match snap {
                        None => println!("idle"),
                        Some(job) => match job.state {
                            local_assets::jobs::ScanJobState::Running {
                                phase,
                                current_dir,
                                files_visited,
                                files_checked,
                                files_total,
                                zips_inspected,
                                matches_found,
                                cancelling,
                                ..
                            } => {
                                let state = if cancelling {
                                    "cancelling"
                                } else {
                                    match phase {
                                        local_assets::ScanPhase::IndexingFiles => "indexing_files",
                                        local_assets::ScanPhase::Matching => "matching",
                                    }
                                };
                                if phase == local_assets::ScanPhase::Matching && files_total > 0 {
                                    println!(
                                        "job #{} {state}: dir={current_dir:?} progress={files_checked}/{files_total} zips={zips_inspected} matches={matches_found}",
                                        job.id
                                    );
                                } else {
                                    println!(
                                        "job #{} {state}: dir={current_dir:?} files={files_visited} zips={zips_inspected} matches={matches_found}",
                                        job.id
                                    );
                                }
                            }
                            local_assets::jobs::ScanJobState::Completed(summary) => {
                                let games = if summary.matched_installable_games > 0 {
                                    format!(
                                        "{} game(s) ({} installed, {} installable)",
                                        summary.matched_games,
                                        summary.matched_installed_games,
                                        summary.matched_installable_games
                                    )
                                } else {
                                    format!("{} game(s)", summary.matched_games)
                                };
                                println!(
                                    "job #{} completed ({:?}): {} volume(s), {} files, {} zips checked, {games} / {} match(es) in {}ms (index={}ms match={}ms)",
                                    job.id,
                                    summary.scan_mode,
                                    summary.volumes_updated,
                                    summary.files_visited,
                                    summary.zips_inspected,
                                    summary.matches_found,
                                    summary.scan_ms,
                                    summary.index_ms,
                                    summary.match_ms
                                );
                            }
                            local_assets::jobs::ScanJobState::Cancelled => {
                                println!("job #{} cancelled", job.id);
                            }
                            local_assets::jobs::ScanJobState::Failed { message } => {
                                println!("job #{} failed: {message}", job.id);
                            }
                        },
                    }
                }
                return Ok(());
            }
            if roots.is_empty() {
                roots = if mode == local_assets::ScanMode::Rematch {
                    mounted.rematchable_roots_for_prefix(library.prefix())
                } else {
                    mounted.default_scan_roots_for_prefix(library.prefix())
                };
            }
            if roots.is_empty() {
                return Err(if mode == local_assets::ScanMode::Rematch {
                    "no cached file index found for mounted storage; run `gizlet assets scan` first".into()
                } else {
                    "no mounted storage found; pass --root <PATH>".into()
                });
            }
            if background {
                let usb = mounted.usb_for_roots(&roots);
                let job = local_assets::jobs::start_for_mounts(library.prefix(), roots, mode, usb)?;
                if json {
                    println!("{}", serde_json::to_string_pretty(&job).map_err(|e| e.to_string())?);
                } else {
                    println!("started background asset scan job #{} ({:?}) for {}", job.id, job.mode, job.roots.join(", "));
                }
                return Ok(());
            }
            let rules = local_assets::sync_local_rules(library)
                .unwrap_or_else(|_| local_assets::load_rules(library.prefix()));
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let summary = local_assets::scan_roots_with_synced_rules(
                library,
                &rules,
                &roots,
                &mounted,
                mode,
                &cancel,
                &mut |_| {},
            )
            .map_err(|e| e.to_string())?;
            if json {
                let text = serde_json::to_string_pretty(&summary).map_err(|e| e.to_string())?;
                println!("{text}");
            } else {
                let games = if summary.matched_installable_games > 0 {
                    format!(
                        "{} game(s) ({} installed, {} installable)",
                        summary.matched_games,
                        summary.matched_installed_games,
                        summary.matched_installable_games
                    )
                } else {
                    format!("{} game(s)", summary.matched_games)
                };
                println!(
                    "scanned {} volume(s) ({:?}: {} files, {} dirs, {} zips checked) in {}ms (index={}ms match={}ms): {games} / {} match(es), {} auto binding(s) updated, {} manual/unpacked preserved",
                    summary.volumes_updated,
                    summary.scan_mode,
                    summary.files_visited,
                    summary.dirs_visited,
                    summary.zips_inspected,
                    summary.scan_ms,
                    summary.index_ms,
                    summary.match_ms,
                    summary.matches_found,
                    summary.auto_bindings_updated,
                    summary.protected_bindings_preserved
                );
            }
            Ok(())
        }
        ["remove-volume", volume_key] => {
            let pruned = local_assets::remove_volume_index(library, volume_key, &mounted)?;
            println!("removed volume index {volume_key} ({pruned} auto binding(s) pruned; external files untouched)");
            Ok(())
        }
        ["ignore-volume", volume_key] => {
            let added = local_assets::ignore_volume(library.prefix(), volume_key)?;
            if added {
                println!("ignored volume {volume_key} for first-insert prompts");
            } else {
                println!("volume {volume_key} was already ignored");
            }
            Ok(())
        }
        ["unignore-volume", volume_key] => {
            let removed = local_assets::unignore_volume(library.prefix(), volume_key)?;
            if removed {
                println!("restored first-insert prompts for volume {volume_key}");
            } else {
                println!("volume {volume_key} was not ignored");
            }
            Ok(())
        }
        ["list", rest @ ..] => {
            let mut app_id: Option<&str> = None;
            let mut json = false;
            for &arg in rest {
                if arg == "--json" {
                    json = true;
                } else if app_id.is_none() {
                    app_id = Some(arg);
                } else {
                    return Err("usage: gizlet assets list [APP_ID] [--json]".into());
                }
            }
            let pkgs: Vec<apps::App> = if let Some(id) = app_id {
                vec![library.get(id)?]
            } else {
                let mut all = library.scan();
                if let Ok(svcs) = library.services() {
                    all.extend(svcs.into_iter().map(|s| s.package));
                }
                all.into_iter().filter(|p| !p.manifest.assets.is_empty()).collect()
            };
            if json {
                let mut out = std::collections::BTreeMap::new();
                for pkg in &pkgs {
                    out.insert(pkg.id().to_string(), local_assets::resolve_app_slots(library, pkg, &mounted));
                }
                println!("{}", serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?);
            } else {
                let lang = settings::current().language.app_code();
                for pkg in &pkgs {
                    for slot in local_assets::resolve_app_slots(library, pkg, &mounted) {
                        let status = match &slot.status {
                            SlotStatus::Hosted { path } => format!("hosted\t{path}"),
                            SlotStatus::Bound { mode, path, zip_entry, .. } => match zip_entry {
                                Some(entry) => format!("{}\t{path}#{entry}", mode.as_str()),
                                None => format!("{}\t{path}", mode.as_str()),
                            },
                            SlotStatus::Offline { volume_label, path, .. } => format!("offline({volume_label})\t{path}"),
                            SlotStatus::Missing => "missing\t-".into(),
                            SlotStatus::OptionalUninstalled => "optional\t-".into(),
                        };
                        println!("{}\t{}\t{}\t{status}", pkg.id(), slot.name, slot.title_for(lang));
                    }
                }
            }
            Ok(())
        }
        ["bind", app_id, slot, path] => {
            let binding = local_assets::manual_bind(library, app_id, slot, Path::new(path), &mounted)?;
            match binding.zip_entry {
                Some(entry) => println!("bound {app_id}/{slot} -> {}#{entry} (manual)", binding.path),
                None => println!("bound {app_id}/{slot} -> {} (manual)", binding.path),
            }
            Ok(())
        }
        ["import", app_id, slot, archive] => {
            let (binding, files, bytes) = local_assets::import_archive(library, app_id, slot, Path::new(archive))?;
            println!("imported {app_id}/{slot} -> {} ({files} files, {bytes} bytes, unpacked)", binding.path);
            Ok(())
        }
        ["unbind", app_id, slot] => {
            let removed = local_assets::unbind(library, app_id, slot)?;
            if removed {
                println!("unbound {app_id}/{slot} (external disk files were not modified)");
            } else {
                println!("{app_id}/{slot} has no local binding");
            }
            Ok(())
        }
        ["dlc-install", app_id, slot] => {
            let installed = Store::new(library)
                .install_asset(library, app_id, slot, &mut progress())
                .map_err(|e| e.to_string())?;
            eprintln!();
            println!("installed DLC {app_id}/{} ({} bytes)", installed.name, installed.size.unwrap_or(0));
            Ok(())
        }
        ["dlc-remove", app_id, slot] => {
            let removed = Store::new(library)
                .remove_asset(library, app_id, slot)
                .map_err(|e| e.to_string())?;
            println!("removed DLC {app_id}/{} (base app and saves preserved)", removed.name);
            Ok(())
        }
        _ => Err(format!("wrong arguments for assets\n{USAGE}")),
    }
}

/// `gizlet system ssh-inhibit`: holds a standard `systemd-logind` `sleep`
/// inhibitor lock while any remote `sshd` session is active
/// (`gizlet-ssh-inhibit.service`).
fn ssh_inhibit_command() -> Result<(), String> {
    #[cfg(unix)]
    {
        gizlet_base::logind::run_ssh_inhibit().map_err(|e| format!("ssh-inhibit: {e}"))
    }
    #[cfg(not(unix))]
    {
        Err("gizlet system ssh-inhibit is only supported on Linux".into())
    }
}

/// `gizlet system storage status|migrate-v2|finish-migrate-v2`.
fn storage_command(library: &Library, args: &[String]) -> Result<(), String> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        [] | ["status"] => {
            let status = gizlet_packages::storage_v2::probe_storage_status(library);
            print!("{}", status.render_text());
            Ok(())
        }
        ["status", "--json"] => {
            let status = gizlet_packages::storage_v2::probe_storage_status(library);
            let text = serde_json::to_string_pretty(&status).map_err(|e| e.to_string())?;
            println!("{text}");
            Ok(())
        }
        ["migrate-v2", rest @ ..] => {
            let mut yes = false;
            let mut no_reboot = false;
            let mut json = false;
            for &arg in rest {
                match arg {
                    "--yes" | "-y" => yes = true,
                    "--no-reboot" => no_reboot = true,
                    "--json" => json = true,
                    other => {
                        return Err(format!(
                            "unknown flag {other:?} for `gizlet system storage migrate-v2 [--yes] [--no-reboot] [--json]`"
                        ));
                    }
                }
            }
            let outcome = gizlet_packages::storage_v2::request_migrate_v2(
                library,
                gizlet_packages::storage_v2::MigrateRequestOpts { yes, no_reboot, ..Default::default() },
            )?;
            if json {
                let text = serde_json::to_string_pretty(&outcome).map_err(|e| e.to_string())?;
                println!("{text}");
            } else {
                println!(
                    "migration requested: p3={} MiB, p4≈{} MiB (freed {} MiB cache){}",
                    outcome.plan.final_p3_mib,
                    outcome.plan.p4_mib,
                    outcome.freed_cache_bytes / (1024 * 1024),
                    if outcome.reboot_triggered { "; rebooting now" } else { " (reboot skipped)" }
                );
            }
            Ok(())
        }
        ["finish-migrate-v2"] | ["finish-migrate-v2", "--json"] => {
            let json = args.len() == 2;
            let summary = gizlet_packages::storage_v2::finish_migrate_v2(
                library,
                gizlet_packages::storage_v2::FinishMigrateOpts::default(),
            )?;
            if json {
                let text = serde_json::to_string_pretty(&summary).map_err(|e| e.to_string())?;
                println!("{text}");
            } else {
                println!(
                    "storage-v2 Stage 5/6 complete: migrated {} apps ({} skipped), {} shared dirs, {} user-asset slots in {}ms",
                    summary.migrated_apps,
                    summary.skipped_already_migrated_apps,
                    summary.migrated_shared,
                    summary.migrated_user_assets,
                    summary.elapsed_ms,
                );
            }
            Ok(())
        }
        _ => Err(format!(
            "usage: gizlet system storage status [--json] | migrate-v2 [--yes] [--no-reboot] | finish-migrate-v2 [--json]\n{USAGE}"
        )),
    }
}

fn screenshot_command(library: &Library, args: &[String]) -> Result<(), String> {
    let profile_dir = Profiles::new(library.prefix().to_path_buf()).current_dir_or_mount();
    let lang = settings::Settings::load(&settings::settings_path(&profile_dir))
        .language
        .resolve_with_default(settings::load_default_language(library.prefix()))
        .app_code();
    let sub = args.first().map(String::as_str).unwrap_or("");
    let rest = if args.is_empty() { &[] as &[String] } else { &args[1..] };
    match sub {
        "take" => {
            let mut app_id: Option<&str> = None;
            let mut as_json = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--app" if i + 1 < rest.len() => {
                        app_id = Some(rest[i + 1].as_str());
                        i += 2;
                    }
                    "--json" => {
                        as_json = true;
                        i += 1;
                    }
                    other => return Err(format!("unknown option {other:?}\nusage: gizlet screenshot take [--app ID] [--json]")),
                }
            }
            let entry = gizlet_screenshots::capture_and_save(&profile_dir, app_id)?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&entry).map_err(|e| e.to_string())?);
            } else {
                println!("{} ({}x{}, {} bytes)", entry.path.display(), entry.width, entry.height, entry.size);
            }
            Ok(())
        }
        "list" => {
            let as_json = rest.iter().any(|a| a == "--json");
            let index = gizlet_screenshots::store::list_for_library(&profile_dir, library, lang);
            if as_json {
                println!("{}", serde_json::to_string_pretty(&index).map_err(|e| e.to_string())?);
            } else if index.items.is_empty() {
                println!("no screenshots");
            } else {
                for item in &index.items {
                    let src = match item.source {
                        gizlet_screenshots::ScreenshotSource::System => "system",
                        gizlet_screenshots::ScreenshotSource::App => "app",
                    };
                    println!(
                        "{src}\t{}\t{}x{}\t{}\t{}",
                        item.app_id,
                        item.width,
                        item.height,
                        item.size,
                        item.path.display()
                    );
                }
            }
            Ok(())
        }
        "export" => {
            let mut want_to: Option<&str> = None;
            let mut want_all = false;
            let mut single_path: Option<std::path::PathBuf> = None;
            let mut as_json = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--to" if i + 1 < rest.len() => {
                        want_to = Some(rest[i + 1].as_str());
                        i += 2;
                    }
                    "--all" => {
                        want_all = true;
                        i += 1;
                    }
                    "--json" => {
                        as_json = true;
                        i += 1;
                    }
                    arg if !arg.starts_with('-') && single_path.is_none() => {
                        single_path = Some(std::path::PathBuf::from(arg));
                        i += 1;
                    }
                    other => {
                        return Err(format!(
                            "unknown argument {other:?}\nusage: gizlet screenshot export [--to tf1|tf2] [--all | PATH] [--json]"
                        ));
                    }
                }
            }
            let targets = gizlet_screenshots::export::detect_export_targets(library.prefix());
            let target = match want_to {
                Some("tf1") => targets
                    .into_iter()
                    .find(|t| t.kind == gizlet_screenshots::ExportTargetKind::Tf1)
                    .ok_or_else(|| "TF1 user volume is not mounted or writable".to_string())?,
                Some("tf2") => targets
                    .into_iter()
                    .find(|t| t.kind == gizlet_screenshots::ExportTargetKind::Tf2)
                    .ok_or_else(|| "TF2 card is not mounted or writable".to_string())?,
                Some(other) => return Err(format!("unknown export target {other:?} (expected tf1 or tf2)")),
                None => targets
                    .into_iter()
                    .next()
                    .ok_or_else(|| "no writable TF2 or TF1 card available for export".to_string())?,
            };
            let index = gizlet_screenshots::store::list_for_library(&profile_dir, library, lang);
            let entries: Vec<_> = if let Some(path) = single_path {
                index
                    .items
                    .into_iter()
                    .filter(|e| e.path == path || e.id == path.to_string_lossy())
                    .collect()
            } else if want_all {
                index.items
            } else {
                return Err("specify --all or a screenshot PATH to export".into());
            };
            if entries.is_empty() {
                return Err("no matching screenshots to export".into());
            }
            let summary = gizlet_screenshots::export::export_entries(&profile_dir, &entries, &target)?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&summary).map_err(|e| e.to_string())?);
            } else {
                println!(
                    "exported to {} (copied={}, skipped={}, failed={})",
                    summary.dest_dir.display(),
                    summary.copied,
                    summary.skipped,
                    summary.failed
                );
            }
            Ok(())
        }
        "delete" => {
            let [path_str] = rest else {
                return Err("usage: gizlet screenshot delete PATH".into());
            };
            let raw = Path::new(path_str);
            let target = if raw.is_absolute() {
                raw.to_path_buf()
            } else {
                profile_dir.join(raw)
            };
            gizlet_screenshots::store::delete_screenshot(&profile_dir, &target)
        }
        _ => Err(
            "usage: gizlet screenshot take [--app ID] | list [--json] | export [--to tf1|tf2] [--all | PATH] | delete PATH"
                .into(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apps_cannot_install_anything_in_kids_mode() {
        let prefix = std::env::temp_dir().join(format!("gizlet-cli-kids-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&prefix);
        let kid = Profiles::new(prefix.clone()).create("Kid").unwrap();
        let library = Library::new(prefix.clone());
        assert!(refuse_in_kids_mode(&library).is_ok(), "without parental controls");
        let mut parental = gizlet_base::parental::Parental::default();
        parental.set_pin("1234").unwrap();
        parental.set_child(&kid.id, true);
        parental.save(&gizlet_base::parental::Parental::path_in(&prefix)).unwrap();
        let err = refuse_in_kids_mode(&library).unwrap_err();
        assert!(err.contains("kids mode"), "{err}");
        let _ = std::fs::remove_dir_all(&prefix);
    }
}
