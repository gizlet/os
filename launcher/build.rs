//! The release tag is compiled in (see `ota::launcher_release_tag`). With
//! `gizlet-os`, rayui's build script finds Gizlet runtime 1's libraylib.so in
//! the directory GIZLET_RAYLIB_LIB names.

fn main() {
    println!("cargo:rerun-if-env-changed=GIZLET_RELEASE_VERSION");
    println!("cargo:rerun-if-env-changed=GIZLET_G31_MANIFEST_SHA256");
    println!("cargo:rustc-check-cfg=cfg(g31_launcher)");
    if let Ok(pin) = std::env::var("GIZLET_G31_MANIFEST_SHA256") {
        assert!(std::env::var_os("CARGO_FEATURE_GIZLET_OS").is_some());
        assert!(
            pin.len() == 64
                && pin
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        );
        println!("cargo:rustc-cfg=g31_launcher");
        println!("cargo:rustc-env=GIZLET_G31_MANIFEST_SHA256={pin}");
        // raylib-sys nobuild emits -lraylib. In this action only libraylib.a
        // exists in rayui's search path. Its backend still uses Runtime 1.
        for arg in [
            "-Wl,--exclude-libs,libraylib.a",
            "-lEGL",
            "-lGLESv2",
            "-lgbm",
            "-ldrm",
            "-latomic",
            "-lpthread",
            "-ldl",
            "-lm",
        ] {
            println!("cargo:rustc-link-arg-bin=gizlet-launcher={arg}");
        }
    }
}
