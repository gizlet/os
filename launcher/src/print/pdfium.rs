//! Renders PDF pages with PDFium, loaded at run time from Gizlet runtime 1's
//! `lib/libpdfium.so`, or from `GIZLET_PDFIUM`.

use std::ffi::{c_char, c_int, c_ulong, c_void, CString};
use std::path::PathBuf;
use std::sync::OnceLock;

/// The runtimes to look in, as for the runtime the launcher runs against.
const RUNTIMES: [&str; 3] = [
    "/run/gizlet-ota-runtime",
    "/var/lib/gizlet/device/runtime/1-current",
    "/var/lib/gizlet/device/runtime/1",
];

/// Where PDFium is loaded from.
pub fn path() -> PathBuf {
    if let Some(path) = std::env::var_os("GIZLET_PDFIUM") {
        return PathBuf::from(path);
    }
    RUNTIMES
        .iter()
        .map(|root| PathBuf::from(root).join("lib/libpdfium.so"))
        .find(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from(RUNTIMES[2]).join("lib/libpdfium.so"))
}

const BITMAP_BGRX: c_int = 3;
const RENDER_ANNOTATIONS: c_int = 0x01;
const RENDER_PRINTING: c_int = 0x800;

#[allow(non_snake_case)]
struct Api {
    FPDF_LoadMemDocument64: unsafe extern "C" fn(*const c_void, usize, *const c_char) -> *mut c_void,
    FPDF_GetLastError: unsafe extern "C" fn() -> c_ulong,
    FPDF_CloseDocument: unsafe extern "C" fn(*mut c_void),
    FPDF_GetPageCount: unsafe extern "C" fn(*mut c_void) -> c_int,
    FPDF_LoadPage: unsafe extern "C" fn(*mut c_void, c_int) -> *mut c_void,
    FPDF_ClosePage: unsafe extern "C" fn(*mut c_void),
    FPDF_GetPageWidthF: unsafe extern "C" fn(*mut c_void) -> f32,
    FPDF_GetPageHeightF: unsafe extern "C" fn(*mut c_void) -> f32,
    FPDFBitmap_CreateEx: unsafe extern "C" fn(c_int, c_int, c_int, *mut c_void, c_int) -> *mut c_void,
    FPDFBitmap_FillRect: unsafe extern "C" fn(*mut c_void, c_int, c_int, c_int, c_int, c_ulong) -> c_int,
    FPDFBitmap_GetBuffer: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    FPDFBitmap_GetStride: unsafe extern "C" fn(*mut c_void) -> c_int,
    FPDFBitmap_Destroy: unsafe extern "C" fn(*mut c_void),
    FPDF_RenderPageBitmap: unsafe extern "C" fn(*mut c_void, *mut c_void, c_int, c_int, c_int, c_int, c_int, c_int),
}

// PDFium is not thread-safe: the filter renders from one thread.
unsafe impl Send for Api {}
unsafe impl Sync for Api {}

fn api() -> Result<&'static Api, String> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(load).as_ref().map_err(Clone::clone)
}

#[cfg(unix)]
fn load() -> Result<Api, String> {
    let path = path().display().to_string();
    let c_path = CString::new(path.clone()).map_err(|_| "invalid PDFium path")?;
    // SAFETY: dlopen and dlsym with valid C strings; each symbol is cast to
    // the signature fpdfview.h declares for it.
    unsafe {
        let handle = libc::dlopen(c_path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
        if handle.is_null() {
            return Err(format!("cannot load PDFium from {path}"));
        }
        macro_rules! symbol {
            ($name:ident) => {{
                let name = CString::new(stringify!($name)).unwrap();
                let pointer = libc::dlsym(handle, name.as_ptr());
                if pointer.is_null() {
                    return Err(format!("PDFium lacks {}", stringify!($name)));
                }
                std::mem::transmute::<*mut c_void, _>(pointer)
            }};
        }
        let init: unsafe extern "C" fn() = symbol!(FPDF_InitLibrary);
        init();
        Ok(Api {
            FPDF_LoadMemDocument64: symbol!(FPDF_LoadMemDocument64),
            FPDF_GetLastError: symbol!(FPDF_GetLastError),
            FPDF_CloseDocument: symbol!(FPDF_CloseDocument),
            FPDF_GetPageCount: symbol!(FPDF_GetPageCount),
            FPDF_LoadPage: symbol!(FPDF_LoadPage),
            FPDF_ClosePage: symbol!(FPDF_ClosePage),
            FPDF_GetPageWidthF: symbol!(FPDF_GetPageWidthF),
            FPDF_GetPageHeightF: symbol!(FPDF_GetPageHeightF),
            FPDFBitmap_CreateEx: symbol!(FPDFBitmap_CreateEx),
            FPDFBitmap_FillRect: symbol!(FPDFBitmap_FillRect),
            FPDFBitmap_GetBuffer: symbol!(FPDFBitmap_GetBuffer),
            FPDFBitmap_GetStride: symbol!(FPDFBitmap_GetStride),
            FPDFBitmap_Destroy: symbol!(FPDFBitmap_Destroy),
            FPDF_RenderPageBitmap: symbol!(FPDF_RenderPageBitmap),
        })
    }
}

#[cfg(not(unix))]
fn load() -> Result<Api, String> {
    Err("PDFium needs a Unix system".into())
}

/// An open document. It borrows the bytes it was read from.
pub struct Document<'a> {
    api: &'static Api,
    handle: *mut c_void,
    _data: &'a [u8],
}

impl<'a> Document<'a> {
    pub fn open(data: &'a [u8]) -> Result<Document<'a>, String> {
        let api = api()?;
        // SAFETY: the buffer outlives the document, which keeps a reference to it.
        let handle = unsafe { (api.FPDF_LoadMemDocument64)(data.as_ptr().cast(), data.len(), std::ptr::null()) };
        if handle.is_null() {
            let error = unsafe { (api.FPDF_GetLastError)() };
            return Err(match error {
                4 => "the PDF is protected by a password".into(),
                3 | 2 => "the document is not a valid PDF".into(),
                _ => format!("PDFium cannot read the document (error {error})"),
            });
        }
        Ok(Document { api, handle, _data: data })
    }

    pub fn pages(&self) -> usize {
        unsafe { (self.api.FPDF_GetPageCount)(self.handle) }.max(0) as usize
    }

    pub fn page(&self, index: usize) -> Result<PdfPage<'_>, String> {
        let handle = unsafe { (self.api.FPDF_LoadPage)(self.handle, index as c_int) };
        if handle.is_null() {
            return Err(format!("cannot read page {}", index + 1));
        }
        Ok(PdfPage { api: self.api, handle, _document: std::marker::PhantomData })
    }
}

impl Drop for Document<'_> {
    fn drop(&mut self) {
        unsafe { (self.api.FPDF_CloseDocument)(self.handle) }
    }
}

pub struct PdfPage<'d> {
    api: &'static Api,
    handle: *mut c_void,
    _document: std::marker::PhantomData<&'d ()>,
}

impl PdfPage<'_> {
    /// The page's size in points, as displayed: rotation applied.
    pub fn size(&self) -> (f32, f32) {
        unsafe { ((self.api.FPDF_GetPageWidthF)(self.handle), (self.api.FPDF_GetPageHeightF)(self.handle)) }
    }

    /// Renders a band `band.height()` rows tall of the page drawn at
    /// `(x, y)`, `width` by `height` pixels, rotated a quarter turn `rotate`
    /// times, into `band` over a white background. `y` is relative to the band's top.
    pub fn render(&self, band: &mut Bitmap, x: i32, y: i32, width: i32, height: i32, rotate: i32) {
        unsafe {
            (self.api.FPDFBitmap_FillRect)(band.handle, 0, 0, band.width, band.height, 0xFFFF_FFFF);
            (self.api.FPDF_RenderPageBitmap)(band.handle, self.handle, x, y, width, height, rotate, RENDER_ANNOTATIONS | RENDER_PRINTING);
        }
    }
}

impl Drop for PdfPage<'_> {
    fn drop(&mut self) {
        unsafe { (self.api.FPDF_ClosePage)(self.handle) }
    }
}

/// A 32-bit BGRx bitmap that PDFium renders into.
pub struct Bitmap {
    api: &'static Api,
    handle: *mut c_void,
    width: c_int,
    height: c_int,
}

impl Bitmap {
    pub fn new(width: u32, height: u32) -> Result<Bitmap, String> {
        let api = api()?;
        let handle = unsafe { (api.FPDFBitmap_CreateEx)(width as c_int, height as c_int, BITMAP_BGRX, std::ptr::null_mut(), 0) };
        if handle.is_null() {
            return Err(format!("not enough memory for a {width}×{height} bitmap"));
        }
        Ok(Bitmap { api, handle, width: width as c_int, height: height as c_int })
    }

    pub fn height(&self) -> u32 {
        self.height as u32
    }

    /// Row `y`: four bytes a pixel, blue, green, red and unused.
    pub fn row(&self, y: u32) -> &[u8] {
        assert!(y < self.height as u32);
        unsafe {
            let stride = (self.api.FPDFBitmap_GetStride)(self.handle) as usize;
            let buffer = (self.api.FPDFBitmap_GetBuffer)(self.handle) as *const u8;
            std::slice::from_raw_parts(buffer.add(stride * y as usize), self.width as usize * 4)
        }
    }
}

impl Drop for Bitmap {
    fn drop(&mut self) {
        unsafe { (self.api.FPDFBitmap_Destroy)(self.handle) }
    }
}

/// Whether PDFium can be loaded here.
pub fn available() -> bool {
    api().is_ok()
}
