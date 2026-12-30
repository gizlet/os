//! The release tag is compiled in (see `version::launcher_release_tag`).

fn main() {
    println!("cargo:rerun-if-env-changed=GIZLET_RELEASE_VERSION");
}
