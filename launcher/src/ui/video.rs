//! MP4 preview video player for the Gizlet Store detail page.
//!
//! Uses Runtime 1's shipped GStreamer 1.x libraries (`libgstreamer-1.0.so.0` +
//! `libgstapp-1.0.so.0` with `qtdemux`, `h264parse`, `avdec_h264`/`openh264dec`,
//! `videoconvert`, and `appsink`) loaded dynamically at runtime via `dlopen` so
//! desktop builds without GStreamer compile cleanly and fall back to static
//! posters while Gizlet OS devices decode curated MP4 previews natively with
//! zero new runtime dependencies.

use gizlet_packages::rom_media::LocalVideoContainer;
use rayui::ffi;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Maximum decoded video dimensions accepted into a GPU texture.
const MAX_VIDEO_WIDTH: i32 = 1920;
const MAX_VIDEO_HEIGHT: i32 = 1080;

struct DecodedFrame {
    width: i32,
    height: i32,
    pixels: Vec<u8>,
}

struct SharedState {
    latest: Mutex<Option<DecodedFrame>>,
    failed: AtomicBool,
    stop: AtomicBool,
}

impl SharedState {
    fn new() -> Self {
        Self {
            latest: Mutex::new(None),
            failed: AtomicBool::new(false),
            stop: AtomicBool::new(false),
        }
    }

    fn push_frame(&self, frame: DecodedFrame) {
        if let Ok(mut guard) = self.latest.lock() {
            *guard = Some(frame);
        }
    }

    fn take_frame(&self) -> Option<DecodedFrame> {
        self.latest.lock().ok().and_then(|mut guard| guard.take())
    }
}

struct VideoWorker {
    shared: Arc<SharedState>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl VideoWorker {
    fn stop_and_join(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for VideoWorker {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}

/// Main-thread owner of the active Store preview video decoder and its reusable GPU texture.
pub struct VideoPlayer {
    active_path: Option<PathBuf>,
    failed_path: Option<PathBuf>,
    missing_path: Option<PathBuf>,
    worker: Option<VideoWorker>,
    texture: ffi::Texture2D,
    tex_size: (i32, i32),
}

impl Default for VideoPlayer {
    fn default() -> Self {
        Self {
            active_path: None,
            failed_path: None,
            missing_path: None,
            worker: None,
            texture: super::art::empty_texture(),
            tex_size: (0, 0),
        }
    }
}

impl VideoPlayer {
    /// Returns true when the Runtime 1 GStreamer MP4 decoder is available in this process.
    pub fn available() -> bool {
        backend::available()
    }

    /// Starts or switches background decoding to `path` (Store MP4 preview) if not already
    /// playing (or failed) for it.
    pub fn ensure(&mut self, path: &Path) {
        if self.active_path.as_deref() == Some(path) || self.failed_path.as_deref() == Some(path) {
            return;
        }
        self.stop();
        if !path.is_file() {
            self.missing_path = Some(path.to_path_buf());
            return;
        }
        self.spawn_worker(path, LocalVideoContainer::Mp4);
    }

    /// Starts or switches background decoding to a local TF-card ROM preview video strictly
    /// contained beneath `vol_root` (`O_NOFOLLOW`, ≤ 64 MiB, `ftyp`/EBML container magic verified).
    pub fn ensure_local(&mut self, vol_root: &Path, path: &Path) {
        if self.active_path.as_deref() == Some(path) || self.failed_path.as_deref() == Some(path) {
            return;
        }
        self.stop();
        let Ok(container) = gizlet_packages::rom_media::validate_local_video(vol_root, path) else {
            self.failed_path = Some(path.to_path_buf());
            return;
        };
        self.spawn_worker(path, container);
    }

    fn spawn_worker(&mut self, path: &Path, container: LocalVideoContainer) {
        if !backend::available() {
            self.failed_path = Some(path.to_path_buf());
            return;
        }
        let shared = Arc::new(SharedState::new());
        let worker_shared = Arc::clone(&shared);
        let file_path = path.to_path_buf();
        let spawned = std::thread::Builder::new()
            .name("preview-video-dec".into())
            .spawn(move || backend::decode_loop(&file_path, container, &worker_shared));
        match spawned {
            Ok(thread) => {
                self.active_path = Some(path.to_path_buf());
                self.failed_path = None;
                self.worker = Some(VideoWorker { shared, thread: Some(thread) });
            }
            Err(_) => {
                self.failed_path = Some(path.to_path_buf());
            }
        }
    }

    /// Stops any active decode worker and frees its GPU texture immediately.
    pub fn stop(&mut self) {
        self.worker = None;
        self.active_path = None;
        self.unload_texture();
    }

    /// Uploads the latest decoded RGBA frame (if any) into the reusable GPU texture.
    /// Must be called on the render thread before `BeginDrawing()`.
    pub fn prepare_frame(&mut self) {
        let Some(worker) = &self.worker else { return };
        if worker.shared.failed.load(Ordering::Acquire) {
            let failed = self.active_path.clone();
            self.stop();
            self.failed_path = failed;
            return;
        }
        let Some(frame) = worker.shared.take_frame() else { return };
        self.upload_frame(frame);
    }

    /// Returns the currently uploaded video frame texture if `path` is active and has decoded a frame.
    pub fn texture_for(&self, path: &Path) -> Option<ffi::Texture2D> {
        if self.active_path.as_deref() == Some(path) && self.texture.id != 0 {
            Some(self.texture)
        } else {
            None
        }
    }

    /// True if decoding `path` failed (missing GStreamer backend or unreadable stream).
    pub fn failed_for(&self, path: &Path) -> bool {
        self.failed_path.as_deref() == Some(path)
    }

    /// True while a background decode worker is running so the UI keeps pumping frames.
    pub fn is_active(&self) -> bool {
        self.worker.is_some()
    }

    /// Returns a video path that was missing on disk so Storefront can evict and re-queue it.
    pub fn take_missing_path(&mut self) -> Option<PathBuf> {
        self.missing_path.take()
    }

    fn upload_frame(&mut self, frame: DecodedFrame) {
        let expected = (frame.width as usize)
            .checked_mul(frame.height as usize)
            .and_then(|px| px.checked_mul(4));
        if frame.width <= 0
            || frame.height <= 0
            || frame.width > MAX_VIDEO_WIDTH
            || frame.height > MAX_VIDEO_HEIGHT
            || expected != Some(frame.pixels.len())
        {
            return;
        }
        unsafe {
            if self.texture.id == 0 || self.tex_size != (frame.width, frame.height) {
                self.unload_texture();
                let img = ffi::Image {
                    data: frame.pixels.as_ptr() as *mut std::ffi::c_void,
                    width: frame.width,
                    height: frame.height,
                    mipmaps: 1,
                    format: ffi::PixelFormat::PIXELFORMAT_UNCOMPRESSED_R8G8B8A8 as i32,
                };
                let tex = ffi::LoadTextureFromImage(img);
                if tex.id != 0 {
                    ffi::SetTextureFilter(tex, ffi::TextureFilter::TEXTURE_FILTER_BILINEAR as i32);
                    ffi::SetTextureWrap(tex, ffi::TextureWrap::TEXTURE_WRAP_CLAMP as i32);
                    self.texture = tex;
                    self.tex_size = (frame.width, frame.height);
                }
            } else {
                ffi::UpdateTexture(self.texture, frame.pixels.as_ptr().cast());
            }
        }
    }

    fn unload_texture(&mut self) {
        if self.texture.id != 0 {
            unsafe { ffi::UnloadTexture(self.texture) };
            self.texture = super::art::empty_texture();
            self.tex_size = (0, 0);
        }
    }
}

impl Drop for VideoPlayer {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(unix)]
mod backend {
    use super::{DecodedFrame, LocalVideoContainer, SharedState, MAX_VIDEO_HEIGHT, MAX_VIDEO_WIDTH};
    use std::ffi::{c_char, c_int, c_uint, c_void, CString};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::Ordering;
    use std::sync::OnceLock;

    const GST_STATE_NULL: c_int = 1;
    const GST_STATE_PLAYING: c_int = 4;
    const GST_FORMAT_TIME: c_int = 3;
    const GST_SEEK_FLAG_FLUSH: c_int = 1;
    const GST_SEEK_FLAG_KEY_UNIT: c_int = 4;
    const GST_BUFFER_FLAG_CORRUPTED: c_uint = 1 << 8;
    const GST_BUFFER_FLAG_GAP: c_uint = 1 << 11;
    const GST_MESSAGE_ERROR: c_int = 1 << 1;
    const PULL_TIMEOUT_NS: u64 = 50_000_000; // 50 ms so stop and fallback respond immediately
    const FIRST_FRAME_TIMEOUTS: u32 = 30; // 1.5 s max per codec candidate before trying next
    const MAX_IDLE_TIMEOUTS: u32 = 160; // 8 s without frames after playback started

    struct GstApi {
        _hgst: *mut c_void,
        _happ: *mut c_void,
        gst_init: unsafe extern "C" fn(*mut c_int, *mut *mut *mut c_char),
        gst_parse_launch: unsafe extern "C" fn(*const c_char, *mut *mut c_void) -> *mut c_void,
        gst_bin_get_by_name: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
        gst_util_set_object_arg: unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char),
        gst_element_set_state: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
        gst_element_seek_simple: unsafe extern "C" fn(*mut c_void, c_int, c_int, i64) -> c_int,
        gst_element_get_bus: Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>,
        gst_bus_pop_filtered: Option<unsafe extern "C" fn(*mut c_void, c_int) -> *mut c_void>,
        gst_sample_get_buffer: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
        gst_sample_get_caps: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
        gst_caps_get_structure: unsafe extern "C" fn(*const c_void, c_uint) -> *const c_void,
        gst_structure_get_int: unsafe extern "C" fn(*const c_void, *const c_char, *mut c_int) -> c_int,
        gst_buffer_get_size: unsafe extern "C" fn(*mut c_void) -> usize,
        gst_buffer_extract: unsafe extern "C" fn(*mut c_void, usize, *mut c_void, usize) -> usize,
        gst_buffer_get_flags: unsafe extern "C" fn(*mut c_void) -> c_uint,
        gst_mini_object_unref: unsafe extern "C" fn(*mut c_void),
        gst_object_unref: unsafe extern "C" fn(*mut c_void),
        g_error_free: Option<unsafe extern "C" fn(*mut c_void)>,
        gst_app_sink_try_pull_sample: unsafe extern "C" fn(*mut c_void, u64) -> *mut c_void,
        gst_app_sink_is_eos: unsafe extern "C" fn(*mut c_void) -> c_int,
    }

    unsafe impl Send for GstApi {}
    unsafe impl Sync for GstApi {}

    fn runtime_lib_dirs() -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        for root in [
            PathBuf::from("/run/gizlet-ota-runtime"),
            gizlet_base::paths::system_device_path("runtime/1-current"),
            gizlet_base::paths::system_device_path("runtime/1"),
        ] {
            let lib = root.join("lib");
            if lib.is_dir() {
                dirs.push(lib);
            }
        }
        dirs
    }

    unsafe fn dlopen_lib(soname: &str) -> *mut c_void {
        if let Ok(c) = CString::new(soname) {
            let h = libc::dlopen(c.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL);
            if !h.is_null() {
                return h;
            }
        }
        for dir in runtime_lib_dirs() {
            let candidate = dir.join(soname);
            if candidate.is_file() {
                if let Ok(c) = CString::new(candidate.to_string_lossy().as_bytes()) {
                    let h = libc::dlopen(c.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL);
                    if !h.is_null() {
                        return h;
                    }
                }
            }
        }
        std::ptr::null_mut()
    }

    fn load() -> Result<GstApi, String> {
        unsafe {
            let hgst = dlopen_lib("libgstreamer-1.0.so.0");
            let happ = dlopen_lib("libgstapp-1.0.so.0");
            if hgst.is_null() || happ.is_null() {
                return Err("Runtime 1 GStreamer libraries unavailable".into());
            }
            unsafe fn sym<T>(h: *mut c_void, name: &str) -> Result<T, String> {
                let c = CString::new(name).unwrap();
                let p = libc::dlsym(h, c.as_ptr());
                if p.is_null() {
                    return Err(format!("missing GStreamer symbol {name}"));
                }
                Ok(std::mem::transmute_copy(&p))
            }
            let opt_sym = |h: *mut c_void, name: &str| {
                let c = CString::new(name).unwrap();
                let p = libc::dlsym(h, c.as_ptr());
                (!p.is_null()).then_some(p)
            };
            let g_error_free = opt_sym(hgst, "g_error_free").map(|p| std::mem::transmute_copy(&p));
            let gst_element_get_bus =
                opt_sym(hgst, "gst_element_get_bus").map(|p| std::mem::transmute_copy(&p));
            let gst_bus_pop_filtered =
                opt_sym(hgst, "gst_bus_pop_filtered").map(|p| std::mem::transmute_copy(&p));
            let api = GstApi {
                _hgst: hgst,
                _happ: happ,
                gst_init: sym(hgst, "gst_init")?,
                gst_parse_launch: sym(hgst, "gst_parse_launch")?,
                gst_bin_get_by_name: sym(hgst, "gst_bin_get_by_name")?,
                gst_util_set_object_arg: sym(hgst, "gst_util_set_object_arg")?,
                gst_element_set_state: sym(hgst, "gst_element_set_state")?,
                gst_element_seek_simple: sym(hgst, "gst_element_seek_simple")?,
                gst_element_get_bus,
                gst_bus_pop_filtered,
                gst_sample_get_buffer: sym(hgst, "gst_sample_get_buffer")?,
                gst_sample_get_caps: sym(hgst, "gst_sample_get_caps")?,
                gst_caps_get_structure: sym(hgst, "gst_caps_get_structure")?,
                gst_structure_get_int: sym(hgst, "gst_structure_get_int")?,
                gst_buffer_get_size: sym(hgst, "gst_buffer_get_size")?,
                gst_buffer_extract: sym(hgst, "gst_buffer_extract")?,
                gst_buffer_get_flags: sym(hgst, "gst_buffer_get_flags")?,
                gst_mini_object_unref: sym(hgst, "gst_mini_object_unref")?,
                gst_object_unref: sym(hgst, "gst_object_unref")?,
                g_error_free,
                gst_app_sink_try_pull_sample: sym(happ, "gst_app_sink_try_pull_sample")?,
                gst_app_sink_is_eos: sym(happ, "gst_app_sink_is_eos")?,
            };
            let mut argc = 0;
            let mut argv: *mut *mut c_char = std::ptr::null_mut();
            (api.gst_init)(&mut argc, &mut argv);
            Ok(api)
        }
    }

    fn api() -> Option<&'static GstApi> {
        static API: OnceLock<Result<GstApi, String>> = OnceLock::new();
        API.get_or_init(load).as_ref().ok()
    }

    pub fn available() -> bool {
        api().is_some()
    }

    fn pipeline_candidates(container: LocalVideoContainer) -> &'static [&'static str] {
        // Strictly video-only pipelines (ZERO audio sink -> never contends with launcher BGM).
        match container {
            LocalVideoContainer::Mp4 => &[
                "filesrc name=src ! qtdemux ! video/x-h264 ! queue max-size-buffers=8 max-size-bytes=0 max-size-time=0 ! h264parse ! avdec_h264 ! videoconvert ! video/x-raw,format=RGBA ! appsink name=sink sync=true max-buffers=2 drop=true",
                "filesrc name=src ! qtdemux ! video/x-h264 ! queue max-size-buffers=8 max-size-bytes=0 max-size-time=0 ! h264parse ! openh264dec ! videoconvert ! video/x-raw,format=RGBA ! appsink name=sink sync=true max-buffers=2 drop=true",
                "filesrc name=src ! qtdemux ! video/mpeg,mpegversion=4 ! queue max-size-buffers=8 max-size-bytes=0 max-size-time=0 ! mpeg4videoparse ! avdec_mpeg4 ! videoconvert ! video/x-raw,format=RGBA ! appsink name=sink sync=true max-buffers=2 drop=true",
                "filesrc name=src ! qtdemux ! video/x-h265 ! queue max-size-buffers=8 max-size-bytes=0 max-size-time=0 ! h265parse ! avdec_h265 ! videoconvert ! video/x-raw,format=RGBA ! appsink name=sink sync=true max-buffers=2 drop=true",
            ],
            LocalVideoContainer::Matroska => &[
                "filesrc name=src ! matroskademux ! video/x-vp9 ! queue max-size-buffers=8 max-size-bytes=0 max-size-time=0 ! avdec_vp9 ! videoconvert ! video/x-raw,format=RGBA ! appsink name=sink sync=true max-buffers=2 drop=true",
                "filesrc name=src ! matroskademux ! video/x-vp8 ! queue max-size-buffers=8 max-size-bytes=0 max-size-time=0 ! avdec_vp8 ! videoconvert ! video/x-raw,format=RGBA ! appsink name=sink sync=true max-buffers=2 drop=true",
                "filesrc name=src ! matroskademux ! video/x-h264 ! queue max-size-buffers=8 max-size-bytes=0 max-size-time=0 ! h264parse ! avdec_h264 ! videoconvert ! video/x-raw,format=RGBA ! appsink name=sink sync=true max-buffers=2 drop=true",
                "filesrc name=src ! matroskademux ! video/x-h264 ! queue max-size-buffers=8 max-size-bytes=0 max-size-time=0 ! h264parse ! openh264dec ! videoconvert ! video/x-raw,format=RGBA ! appsink name=sink sync=true max-buffers=2 drop=true",
                "filesrc name=src ! matroskademux ! video/x-h265 ! queue max-size-buffers=8 max-size-bytes=0 max-size-time=0 ! h265parse ! avdec_h265 ! videoconvert ! video/x-raw,format=RGBA ! appsink name=sink sync=true max-buffers=2 drop=true",
            ],
        }
    }

    fn parse_pipeline(api: &GstApi, desc: &str) -> Option<*mut c_void> {
        let c_desc = CString::new(desc).ok()?;
        let mut err: *mut c_void = std::ptr::null_mut();
        let pipeline = unsafe { (api.gst_parse_launch)(c_desc.as_ptr(), &mut err) };
        if !err.is_null() {
            if let Some(free) = api.g_error_free {
                unsafe { free(err) };
            }
            if !pipeline.is_null() {
                unsafe { (api.gst_object_unref)(pipeline) };
            }
            return None;
        }
        (!pipeline.is_null()).then_some(pipeline)
    }

    /// Runs one candidate pipeline; returns `true` if playback ran (or was cleanly stopped),
    /// or `false` if this codec candidate failed before decoding any frame (caller tries next).
    unsafe fn run_pipeline_candidate(
        api: &GstApi,
        pipeline: *mut c_void,
        c_path: &CString,
        shared: &SharedState,
    ) -> bool {
        let c_src = CString::new("src").unwrap();
        let c_sink = CString::new("sink").unwrap();
        let c_loc = CString::new("location").unwrap();
        let c_width = CString::new("width").unwrap();
        let c_height = CString::new("height").unwrap();

        let src = (api.gst_bin_get_by_name)(pipeline, c_src.as_ptr());
        let sink = (api.gst_bin_get_by_name)(pipeline, c_sink.as_ptr());
        let bus = api
            .gst_element_get_bus
            .map(|f| f(pipeline))
            .unwrap_or(std::ptr::null_mut());
        let cleanup = || {
            (api.gst_element_set_state)(pipeline, GST_STATE_NULL);
            if !bus.is_null() {
                (api.gst_object_unref)(bus);
            }
            if !src.is_null() {
                (api.gst_object_unref)(src);
            }
            if !sink.is_null() {
                (api.gst_object_unref)(sink);
            }
            (api.gst_object_unref)(pipeline);
        };
        if src.is_null() || sink.is_null() {
            cleanup();
            return false;
        }

        (api.gst_util_set_object_arg)(src, c_loc.as_ptr(), c_path.as_ptr());
        if (api.gst_element_set_state)(pipeline, GST_STATE_PLAYING) == 0 {
            cleanup();
            return false;
        }

        let mut decoded_any = false;
        let mut idle_timeouts = 0u32;
        let mut failed_runtime = false;
        while !shared.stop.load(Ordering::Acquire) {
            // Fast `<50 ms` bus error detection so codec mismatches fall through immediately.
            if !bus.is_null() {
                if let Some(pop_fn) = api.gst_bus_pop_filtered {
                    let msg = pop_fn(bus, GST_MESSAGE_ERROR);
                    if !msg.is_null() {
                        (api.gst_mini_object_unref)(msg);
                        failed_runtime = true;
                        break;
                    }
                }
            }
            let sample = (api.gst_app_sink_try_pull_sample)(sink, PULL_TIMEOUT_NS);
            if sample.is_null() {
                if shared.stop.load(Ordering::Acquire) {
                    break;
                }
                if (api.gst_app_sink_is_eos)(sink) != 0 {
                    if !decoded_any {
                        failed_runtime = true;
                        break;
                    }
                    let sought = (api.gst_element_seek_simple)(
                        pipeline,
                        GST_FORMAT_TIME,
                        GST_SEEK_FLAG_FLUSH | GST_SEEK_FLAG_KEY_UNIT,
                        0,
                    );
                    if sought == 0 {
                        failed_runtime = true;
                        break;
                    }
                    idle_timeouts = 0;
                    continue;
                }
                idle_timeouts += 1;
                let limit = if decoded_any { MAX_IDLE_TIMEOUTS } else { FIRST_FRAME_TIMEOUTS };
                if idle_timeouts >= limit {
                    failed_runtime = true;
                    break;
                }
                continue;
            }

            idle_timeouts = 0;
            let buffer = (api.gst_sample_get_buffer)(sample);
            let caps = (api.gst_sample_get_caps)(sample);
            let structure = if caps.is_null() {
                std::ptr::null()
            } else {
                (api.gst_caps_get_structure)(caps, 0)
            };
            let mut width: c_int = 0;
            let mut height: c_int = 0;
            let dims_ok = !structure.is_null()
                && (api.gst_structure_get_int)(structure, c_width.as_ptr(), &mut width) != 0
                && (api.gst_structure_get_int)(structure, c_height.as_ptr(), &mut height) != 0
                && width > 0
                && height > 0
                && width <= MAX_VIDEO_WIDTH
                && height <= MAX_VIDEO_HEIGHT;

            if dims_ok && !buffer.is_null() {
                let flags = (api.gst_buffer_get_flags)(buffer);
                let corrupt = (flags & (GST_BUFFER_FLAG_CORRUPTED | GST_BUFFER_FLAG_GAP)) != 0;
                let expected = (width as usize) * (height as usize) * 4;
                let buf_size = (api.gst_buffer_get_size)(buffer);
                if !corrupt && buf_size >= expected {
                    let mut pixels = vec![0u8; expected];
                    let copied = (api.gst_buffer_extract)(
                        buffer,
                        0,
                        pixels.as_mut_ptr().cast(),
                        expected,
                    );
                    if copied == expected {
                        decoded_any = true;
                        shared.push_frame(DecodedFrame { width, height, pixels });
                    }
                }
            }
            (api.gst_mini_object_unref)(sample);
        }

        cleanup();
        if shared.stop.load(Ordering::Acquire) {
            return true;
        }
        if decoded_any && failed_runtime {
            shared.failed.store(true, Ordering::Release);
            return true;
        }
        decoded_any
    }

    pub fn decode_loop(path: &Path, container: LocalVideoContainer, shared: &SharedState) {
        let Some(api) = api() else {
            shared.failed.store(true, Ordering::Release);
            return;
        };
        use std::os::unix::ffi::OsStrExt;
        let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
            shared.failed.store(true, Ordering::Release);
            return;
        };
        for &desc in pipeline_candidates(container) {
            if shared.stop.load(Ordering::Acquire) {
                return;
            }
            let Some(pipeline) = parse_pipeline(api, desc) else {
                continue;
            };
            if unsafe { run_pipeline_candidate(api, pipeline, &c_path, shared) } {
                return;
            }
        }
        if !shared.stop.load(Ordering::Acquire) {
            shared.failed.store(true, Ordering::Release);
        }
    }
}

#[cfg(not(unix))]
mod backend {
    use super::{LocalVideoContainer, SharedState};
    use std::path::Path;
    use std::sync::atomic::Ordering;

    pub fn available() -> bool {
        false
    }

    pub fn decode_loop(_path: &Path, _container: LocalVideoContainer, shared: &SharedState) {
        shared.failed.store(true, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_state_replaces_pending_frame_with_latest() {
        let state = SharedState::new();
        assert!(state.take_frame().is_none());
        state.push_frame(DecodedFrame { width: 2, height: 2, pixels: vec![1; 16] });
        state.push_frame(DecodedFrame { width: 4, height: 2, pixels: vec![2; 32] });
        let frame = state.take_frame().expect("latest frame present");
        assert_eq!((frame.width, frame.height, frame.pixels[0]), (4, 2, 2));
        assert!(state.take_frame().is_none());
    }

    #[test]
    fn video_player_default_and_stop_are_safe_without_gl() {
        let mut player = VideoPlayer::default();
        assert!(!player.is_active());
        assert!(player.texture_for(Path::new("/tmp/none.mp4")).is_none());
        player.stop();
        assert!(!player.is_active());
    }
}
