//! The release tag is compiled in (see `ota::launcher_release_tag`). With
//! `gizlet-os`, rayui's build script finds Gizlet runtime 1's libraylib.so in
//! the directory GIZLET_RAYLIB_LIB names.

fn main() {
    println!("cargo:rerun-if-env-changed=GIZLET_RELEASE_VERSION");
}
