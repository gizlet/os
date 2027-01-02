//! The Launcher's crates use only the layers below their own. Cargo refuses circles between crates;
//! this refuses the rest: a crate that reaches up, and a feature that uses another feature.

use std::fs;
use std::path::Path;

/// The crates in `crates/`, from the bottom up. Those of one layer do not use each other.
/// The table in README.md, "Where new code goes", says the same.
const LAYERS: [&[&str]; 8] = [
    &["base"],
    &["device"],
    &["account"],
    &["packages"],
    &["ai", "cast", "controllers", "diagnostics", "print", "screenshots", "usb-link"],
    &["session"],
    &["remote"],
    &["cli", "system-ui"],
];

fn layer_of(name: &str) -> Option<usize> {
    LAYERS.iter().position(|layer| layer.contains(&name))
}

/// The crates of `crates/` that a manifest names as dependencies, those of its tests too.
fn uses(manifest: &str) -> Vec<&str> {
    let mut section = "";
    let mut found = Vec::new();
    for line in manifest.lines() {
        if line.starts_with('[') {
            section = line;
        } else if section.ends_with("dependencies]") {
            let name = line.split(['.', '=', ' ']).next().unwrap_or("");
            found.extend(name.strip_prefix("gizlet-").filter(|name| layer_of(name).is_some()));
        }
    }
    found
}

#[test]
fn every_crate_uses_only_the_layers_below_its_own() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let readme = fs::read_to_string(root.join("README.md")).unwrap();
    let mut names: Vec<String> = fs::read_dir(root.join("crates")).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| !n.starts_with('.')).collect();
    names.sort();
    let mut wrong = Vec::new();
    for name in &names {
        let manifest = fs::read_to_string(root.join("crates").join(name).join("Cargo.toml")).unwrap();
        let Some(layer) = layer_of(name) else {
            wrong.push(format!("crates/{name} has no layer: give it one in LAYERS here and in README.md, \"Where new code goes\""));
            continue;
        };
        for used in uses(&manifest) {
            if layer_of(used) >= Some(layer) {
                wrong.push(format!(
                    "crates/{name} uses crates/{used}, which is not below it. Move what both need down (to crates/device if it touches hardware, to crates/base otherwise), or let the caller pass it in"
                ));
            }
        }
        if !readme.contains(&format!("(crates/{name}/src/lib.rs)")) {
            wrong.push(format!("README.md, \"Where new code goes\", does not list crates/{name}"));
        }
    }
    for name in LAYERS.concat() {
        if !names.iter().any(|n| n == name) {
            wrong.push(format!("crates/{name} is gone: take it out of LAYERS"));
        }
    }
    assert!(wrong.is_empty(), "\n{}\n", wrong.join("\n"));
}

#[test]
fn dependencies_are_read_from_a_manifest() {
    let manifest = "[package]\nname = \"gizlet-cast\"\n[features]\ngizlet-os = [\"gizlet-base/gizlet-os\"]\n[dependencies]\ngizlet-base.workspace = true\ngizlet-device-input.workspace = true\n\
                    [dev-dependencies]\ngizlet-packages = { workspace = true, features = [\"testing\"] }\n";
    assert_eq!(uses(manifest), ["base", "packages"]);
}
