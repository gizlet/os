//! Store art is prepared by a worker. The drawing thread uploads at most one image per frame.

use super::{prepare_frame, prepare_icon};
use raylib_sys as ffi;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};

const ART_FADE: f64 = 0.3;
const ART_KEEP: f64 = 20.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Shape {
    Icon,
    Frame { aspect_milli: u32, radius_milli: u32, scrim: bool },
}

impl Shape {
    pub fn frame(aspect: f32, radius: f32, scrim: bool) -> Self {
        Shape::Frame { aspect_milli: (aspect * 1000.0) as u32, radius_milli: (radius * 1000.0) as u32, scrim }
    }
}

type ArtKey = (PathBuf, Shape);

pub(super) fn empty_texture() -> ffi::Texture2D {
    ffi::Texture2D { id: 0, width: 0, height: 0, mipmaps: 0, format: 0 }
}

struct Prepared {
    pixels: Vec<u8>,
    width: i32,
    height: i32,
    mipmaps: i32,
    format: i32,
}

impl Prepared {
    fn read((path, shape): &ArtKey) -> Option<Self> {
        let mut owned = match *shape {
            Shape::Icon => prepare_icon(path)?,
            Shape::Frame { aspect_milli, radius_milli, scrim } => {
                prepare_frame(path, aspect_milli as f32 / 1000.0, radius_milli as f32 / 1000.0, scrim)?
            }
        };
        unsafe {
            let image = &mut owned.0;
            ffi::ImageMipmaps(image);
            let (mut width, mut height) = (image.width, image.height);
            let mut bytes = 0;
            for _ in 0..image.mipmaps {
                bytes += (width * height * 4) as usize;
                width = (width / 2).max(1);
                height = (height / 2).max(1);
            }
            let pixels = std::slice::from_raw_parts(image.data.cast::<u8>(), bytes).to_vec();
            Some(Self { pixels, width: image.width, height: image.height, mipmaps: image.mipmaps, format: image.format })
        }
    }

    fn upload(mut self) -> ffi::Texture2D {
        let image = ffi::Image {
            data: self.pixels.as_mut_ptr().cast(), width: self.width, height: self.height, mipmaps: self.mipmaps, format: self.format,
        };
        unsafe {
            let texture = ffi::LoadTextureFromImage(image);
            if texture.id != 0 {
                ffi::SetTextureFilter(texture, ffi::TextureFilter::TEXTURE_FILTER_TRILINEAR as i32);
            }
            texture
        }
    }
}

struct Worker {
    send: Sender<ArtKey>,
    results: Receiver<Option<Prepared>>,
}

impl Worker {
    fn start() -> Option<Self> {
        let (send, requests) = mpsc::channel();
        let (ready, results) = mpsc::channel();
        std::thread::Builder::new().name("store-art".into()).spawn(move || {
            while let Ok(key) = requests.recv() {
                if ready.send(Prepared::read(&key)).is_err() {
                    break;
                }
            }
        }).ok()?;
        Some(Self { send, results })
    }
}

struct Entry {
    texture: ffi::Texture2D,
    fade_since: Option<f64>,
    used: f64,
}

struct Request {
    key: ArtKey,
    visible: bool,
}

#[derive(Default)]
pub(super) struct ArtCache {
    loaded: HashMap<ArtKey, Entry>,
    wanted: Vec<Request>,
    worker: Option<Worker>,
    working: Option<Request>,
}

impl ArtCache {
    pub fn begin_frame(&mut self, now: f64) {
        if let Some(worker) = &self.worker {
            match worker.results.try_recv() {
                Ok(prepared) => {
                    if let Some(request) = self.working.take() {
                        let texture = prepared.map_or_else(empty_texture, Prepared::upload);
                        let fade_since = (request.visible && texture.id != 0).then_some(now);
                        self.loaded.insert(request.key, Entry { texture, fade_since, used: now });
                    }
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.working = None;
                    self.worker = None;
                }
            }
        }
        self.wanted.clear();
    }

    pub fn get(&mut self, path: &Path, shape: Shape, now: f64) -> Option<(ffi::Texture2D, f32)> {
        let key = (path.to_path_buf(), shape);
        if let Some(entry) = self.loaded.get_mut(&key) {
            entry.used = now;
            let fade = entry.fade_since.map_or(1.0, |since| ((now - since) / ART_FADE).min(1.0) as f32);
            return (entry.texture.id != 0).then_some((entry.texture, fade));
        }
        self.request(key, true);
        None
    }

    pub fn prefetch(&mut self, path: &Path, shape: Shape, now: f64) {
        let key = (path.to_path_buf(), shape);
        if let Some(entry) = self.loaded.get_mut(&key) {
            entry.used = now;
        } else {
            self.request(key, false);
        }
    }

    fn request(&mut self, key: ArtKey, visible: bool) {
        let pending = self.working.iter_mut().chain(self.wanted.iter_mut()).find(|request| request.key == key);
        if let Some(pending) = pending {
            pending.visible |= visible;
        } else {
            self.wanted.push(Request { key, visible });
        }
    }

    pub fn end_frame(&mut self, now: f64) {
        if self.working.is_none() && !self.wanted.is_empty() {
            if self.worker.is_none() {
                self.worker = Worker::start();
            }
            if let Some(worker) = &self.worker {
                let request = self.wanted.swap_remove(0);
                if worker.send.send(request.key.clone()).is_ok() {
                    self.working = Some(request);
                } else {
                    self.worker = None;
                }
            }
        }
        self.loaded.retain(|_, entry| {
            let keep = now - entry.used < ART_KEEP;
            if !keep && entry.texture.id != 0 {
                unsafe { ffi::UnloadTexture(entry.texture) };
            }
            keep
        });
    }

    pub fn animating(&self, now: f64) -> bool {
        self.working.is_some() || self.loaded.values().any(|entry| entry.fade_since.is_some_and(|since| now - since < ART_FADE))
    }
}

impl Drop for ArtCache {
    fn drop(&mut self) {
        for entry in self.loaded.values().filter(|entry| entry.texture.id != 0) {
            unsafe { ffi::UnloadTexture(entry.texture) };
        }
    }
}
