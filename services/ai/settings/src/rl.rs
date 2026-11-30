//! raylib 6.0, loaded when the program starts rather than linked: on Gizlet
//! OS it is runtime 1's `libraylib.so.600` (DRM, OpenGL ES 3), which
//! `gizlet-run` puts on the loader's library path; elsewhere the library
//! `GIZLET_RAYLIB` names. The build then needs no copy of raylib. The types
//! and functions follow raylib 6.0's `raylib.h`.

use std::ffi::{c_char, c_int, c_void, CStr, CString};

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Vector2 {
    pub x: f32,
    pub y: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Rectangle {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Texture {
    pub id: u32,
    pub width: c_int,
    pub height: c_int,
    pub mipmaps: c_int,
    pub format: c_int,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Font {
    pub base_size: c_int,
    pub glyph_count: c_int,
    pub glyph_padding: c_int,
    pub texture: Texture,
    pub recs: *mut Rectangle,
    pub glyphs: *mut c_void,
}

pub const FLAG_MSAA_4X_HINT: u32 = 0x20;
pub const FLAG_VSYNC_HINT: u32 = 0x40;
pub const FLAG_WINDOW_HIDDEN: u32 = 0x80;
pub const LOG_WARNING: c_int = 4;
pub const TEXTURE_FILTER_BILINEAR: c_int = 1;

pub const KEY_SPACE: c_int = 32;
pub const KEY_ESCAPE: c_int = 256;
pub const KEY_ENTER: c_int = 257;
pub const KEY_TAB: c_int = 258;
pub const KEY_BACKSPACE: c_int = 259;
pub const KEY_RIGHT: c_int = 262;
pub const KEY_LEFT: c_int = 263;
pub const KEY_DOWN: c_int = 264;
pub const KEY_UP: c_int = 265;

pub const GAMEPAD_UP: c_int = 1;
pub const GAMEPAD_RIGHT: c_int = 2;
pub const GAMEPAD_DOWN: c_int = 3;
pub const GAMEPAD_LEFT: c_int = 4;
/// The face buttons by position: top, right, bottom, left.
pub const GAMEPAD_FACE_UP: c_int = 5;
pub const GAMEPAD_FACE_RIGHT: c_int = 6;
pub const GAMEPAD_FACE_DOWN: c_int = 7;
pub const GAMEPAD_FACE_LEFT: c_int = 8;
pub const GAMEPAD_SELECT: c_int = 13;
pub const GAMEPAD_START: c_int = 15;

macro_rules! api {
    ($($name:ident: fn($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        /// raylib's functions this program uses.
        #[allow(non_snake_case)]
        pub struct Raylib {
            $(pub $name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)*
        }

        impl Raylib {
            /// Loads the library and every function, or says what is missing.
            pub fn load(path: &str) -> Result<Raylib, String> {
                let name = CString::new(path).map_err(|_| format!("{path:?} is not a library path"))?;
                let lib = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
                if lib.is_null() {
                    return Err(format!("cannot load {path}: {}", dlerror()));
                }
                Ok(Raylib {
                    $($name: unsafe {
                        std::mem::transmute::<*mut c_void, unsafe extern "C" fn($($arg),*) $(-> $ret)?>(sym(lib, concat!(stringify!($name), "\0"))?)
                    },)*
                })
            }
        }
    };
}

api! {
    InitWindow: fn(c_int, c_int, *const c_char);
    CloseWindow: fn();
    IsWindowReady: fn() -> bool;
    WindowShouldClose: fn() -> bool;
    SetConfigFlags: fn(u32);
    SetTraceLogLevel: fn(c_int);
    SetTargetFPS: fn(c_int);
    SetExitKey: fn(c_int);
    GetScreenWidth: fn() -> c_int;
    GetScreenHeight: fn() -> c_int;
    GetFrameTime: fn() -> f32;
    GetTime: fn() -> f64;
    BeginDrawing: fn();
    EndDrawing: fn();
    ClearBackground: fn(Color);
    BeginScissorMode: fn(c_int, c_int, c_int, c_int);
    EndScissorMode: fn();
    DrawRectangleRec: fn(Rectangle, Color);
    DrawRectangleRounded: fn(Rectangle, f32, c_int, Color);
    DrawRectangleGradientV: fn(c_int, c_int, c_int, c_int, Color, Color);
    DrawCircleV: fn(Vector2, f32, Color);
    DrawLineEx: fn(Vector2, Vector2, f32, Color);
    DrawRing: fn(Vector2, f32, f32, f32, f32, c_int, Color);
    LoadFontFromMemory: fn(*const c_char, *const u8, c_int, c_int, *const c_int, c_int) -> Font;
    UnloadFont: fn(Font);
    SetTextureFilter: fn(Texture, c_int);
    DrawTextEx: fn(Font, *const c_char, Vector2, f32, f32, Color);
    MeasureTextEx: fn(Font, *const c_char, f32, f32) -> Vector2;
    IsKeyPressed: fn(c_int) -> bool;
    IsKeyDown: fn(c_int) -> bool;
    GetCharPressed: fn() -> c_int;
    IsGamepadAvailable: fn(c_int) -> bool;
    IsGamepadButtonDown: fn(c_int, c_int) -> bool;
    TakeScreenshot: fn(*const c_char);
}

fn dlerror() -> String {
    let e = unsafe { libc::dlerror() };
    if e.is_null() {
        "unknown error".into()
    } else {
        unsafe { CStr::from_ptr(e) }.to_string_lossy().into_owned()
    }
}

fn sym(lib: *mut c_void, name: &str) -> Result<*mut c_void, String> {
    let f = unsafe { libc::dlsym(lib, name.as_ptr().cast()) };
    if f.is_null() {
        Err(format!("raylib has no {}", name.trim_end_matches('\0')))
    } else {
        Ok(f)
    }
}

/// The library to load: `GIZLET_RAYLIB`, or runtime 1's.
pub fn library_path() -> String {
    std::env::var("GIZLET_RAYLIB").ok().filter(|p| !p.is_empty()).unwrap_or_else(|| "libraylib.so.600".into())
}
