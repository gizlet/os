//! The Programs tab: what is installed, and installing, removing, opening and
//! controlling it, as `gizlet install`, `uninstall`, `start` and `service` do.

use gizlet_packages::apps::{Kind, Library};
use gizlet_packages::store::{FileOrigin, Store};
use serde_json::{json, Value};
use std::path::Path;

/// Every installed game, app and service.
pub fn list(library: &Library) -> Value {
    let origins = Store::new(library).origins();
    let source = |id: &str| origins.get(id).map(|o| o.repo.clone());
    let mut items: Vec<Value> = library.scan().iter().map(|app| {
        let m = &app.manifest;
        json!({
            "id": m.id,
            "name": m.name,
            "version": m.version,
            "kind": if m.category.as_deref() == Some("game") { "game" } else { "app" },
            "color": m.color,
            "size": dir_size(&app.dir),
            "source": source(&m.id),
        })
    }).collect();
    items.sort_by(|a, b| a["name"].as_str().unwrap_or("").to_lowercase().cmp(&b["name"].as_str().unwrap_or("").to_lowercase()));
    let (services, problem) = match library.services() {
        Ok(services) => (services, None),
        Err(problem) => (Vec::new(), Some(problem)),
    };
    let mut services: Vec<Value> = services.iter().map(|service| {
        let m = &service.package.manifest;
        json!({
            "id": m.id,
            "name": m.name,
            "version": m.version,
            "kind": "service",
            "color": m.color,
            "size": dir_size(&service.package.dir),
            "source": source(&m.id),
            "state": service.state.word(),
            "running": matches!(service.state, gizlet_packages::services::State::Running | gizlet_packages::services::State::Starting),
            "boot": service.boot,
            "unit": gizlet_packages::services::unit_name(&m.id),
        })
    }).collect();
    services.sort_by(|a, b| a["name"].as_str().unwrap_or("").to_lowercase().cmp(&b["name"].as_str().unwrap_or("").to_lowercase()));
    items.extend(services);
    let mut out = json!({ "programs": items });
    if let Some(problem) = problem {
        out["services_problem"] = json!(problem);
    }
    out
}

/// What installing did, for the page and the Launcher's toast.
pub struct Installed {
    pub id: String,
    pub name: String,
    pub version: String,
    pub kind: Kind,
    /// It replaced an installed version.
    pub updated: bool,
}

/// `gizlet install FILE.gzl`: an app or a service, for every profile. It replaces what has its ID,
/// wherever that came from, and every profile keeps its saves. With `origin`, the Store release a
/// desktop Launcher downloaded it as, the Store records that, so it updates it later; without, the
/// Store no longer updates what it replaces.
pub fn install(library: &Library, file: &Path, origin: Option<&FileOrigin>) -> Result<Installed, String> {
    if file.extension().is_none_or(|e| !e.eq_ignore_ascii_case("gzl")) {
        return Err(format!("{} is not a .gzl package", file.display()));
    }
    let mut before = library.installed_ids_unlocked();
    if let Ok(entries) = std::fs::read_dir(library.runtimes_dir()) {
        for entry in entries.flatten() {
            if let Some(name) = entry.file_name().to_str() {
                before.insert(name.to_string());
            }
        }
    }
    let store = Store::new(library);
    let app = match origin {
        Some(origin) => store.install_file_from(library, file, origin),
        None => store.install_file(library, file),
    }
    .map_err(|e| e.to_string())?;
    let m = app.manifest;
    let updated = before.contains(&m.id) && library.lookup(&m.id).is_ok();
    Ok(Installed { updated, kind: m.kind(), id: m.id, name: m.name, version: m.version })
}

/// `gizlet uninstall ID`; every profile keeps its data. Returns the name it had.
pub fn uninstall(library: &Library, id: &str) -> Result<String, String> {
    let name = library.scan().into_iter().find(|a| a.manifest.id == id).map(|a| a.manifest.name)
        .or_else(|| library.services().ok()?.into_iter().find(|s| s.package.manifest.id == id).map(|s| s.package.manifest.name))
        .unwrap_or_else(|| id.to_string());
    Store::new(library).uninstall(library, id).map_err(|e| e.to_string())?;
    Ok(name)
}

/// `gizlet start ID`: the Launcher hands the screen to it.
pub fn start(library: &Library, id: &str) -> Result<(), String> {
    if !cfg!(feature = "gizlet-os") {
        return Err("opening a program on the screen needs Gizlet OS".into());
    }
    gizlet_session::launch::start(library, id)
}

/// `gizlet service start|stop|enable|disable ID`; returns its state after.
pub fn service(library: &Library, id: &str, op: &str) -> Result<Value, String> {
    let service = match op {
        "start" => library.start_service(id)?,
        "stop" => library.stop_service(id)?,
        "restart" => library.restart_service(id)?,
        "enable" => library.set_service_boot(id, true)?,
        "disable" => library.set_service_boot(id, false)?,
        _ => return Err(format!("services take start, stop, restart, enable and disable, not {op}")),
    };
    Ok(json!({
        "id": id,
        "state": service.state.word(),
        "running": matches!(service.state, gizlet_packages::services::State::Running | gizlet_packages::services::State::Starting),
        "boot": service.boot,
    }))
}

/// Bytes in the files under `dir`, links not followed.
fn dir_size(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    entries.flatten().map(|entry| match entry.file_type() {
        Ok(kind) if kind.is_dir() => dir_size(&entry.path()),
        Ok(kind) if kind.is_file() => entry.metadata().map(|m| m.len()).unwrap_or(0),
        _ => 0,
    }).sum()
}
