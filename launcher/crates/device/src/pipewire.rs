//! System-wide PipeWire integration for Gizlet OS.
//!
//! Provides:
//! - Pure-Rust SPA POD binary encoding (`pod`) verified byte-for-byte against
//!   PipeWire 1.4 / 1.6 headers (zero bindgen, zero extra Cargo crates).
//! - Pure-Rust `pw-dump` JSON graph inspection (`GraphSnapshot`) for active
//!   output device, Bluetooth codec, sample rate, USB `vid:pid`, boost control,
//!   and ALSA device profile discovery.
//! - Direct in-process Linux `libpipewire-0.3.so.0` client (`dlopen`) for:
//!   - sub-millisecond volume / mute / `gizlet_boost:gain_db` / device-profile
//!     control over `/run/pipewire/pipewire-0-manager` (`PwManager`),
//!   - dynamic `gizlet_cast_sink` null-sink creation and monitor capture for
//!     screen casting (`PwNullSink`, `PwCaptureStream`),
//!   - virtual `Audio/Source` (`gizlet_atvv_mic`) for Bluetooth remote voice
//!     capture (`PwVirtualSource`).

use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;
#[cfg(target_os = "linux")]
use std::sync::{Arc, Condvar, Mutex};

pub const PIPEWIRE_BIN: &str = "/usr/bin/pipewire";
pub const PIPEWIRE_RUNTIME_DIR: &str = "/run/pipewire";
pub const PIPEWIRE_SOCKET: &str = "/run/pipewire/pipewire-0";
pub const PIPEWIRE_MANAGER_SOCKET: &str = "/run/pipewire/pipewire-0-manager";
pub const PIPEWIRE_ALSA_PLUGIN_REL: &str = "lib/alsa-lib/libasound_module_pcm_pipewire.so";

pub const ONBOARD_SINK_NAME: &str = "gizlet_onboard_sink";
pub const ONBOARD_HW_SINK_NAME: &str = "gizlet_hw_onboard";
pub const CAST_NULL_SINK_NAME: &str = "gizlet_cast_sink";
pub const ATVV_MIC_SOURCE_NAME: &str = "gizlet_atvv_mic";
pub const BOOST_PARAM_NAME: &str = "gizlet_boost:gain_db";
pub const BOOST_HPF_PARAM_NAME: &str = "gizlet_boost:hpf_hz";
pub const SPEAKER_HPF_HZ: f32 = 200.0;
pub const HPF_BYPASS_HZ: f32 = 0.0;
pub const BOOST_HPF_MAX_HZ: f32 = 400.0;
pub const BOOST_LADSPA_PLUGIN: &str = "/usr/lib/ladspa/libgizlet_boost_ladspa.so";
pub const BOOST_MIN_DB: f32 = -12.0;
/// Maximum boost supported by the current LADSPA plugin (`GIZLET_BOOST_MAX_DB`).
pub const BOOST_MAX_DB: f32 = 12.0;
/// Upper bound of the initial v0.24.0–v0.24.2 rootfs LADSPA plugin; used as the
/// safe fallback whenever the installed rootfs plugin cannot be probed.
pub const BOOST_LEGACY_MAX_DB: f32 = 8.0;

/// Returns the maximum positive `gain_db` accepted by the installed rootfs
/// `libgizlet_boost_ladspa.so` plugin (cached once per process on Linux).
///
/// Older v0.24.0–v0.24.2 rootfs images report `8.0 dB` while images built with
/// the widened lookup table report `12.0 dB`, allowing online OTA updates
/// without bumping `ota.protocol`.
pub fn probe_boost_max_db() -> f32 {
    #[cfg(target_os = "linux")]
    {
        use std::sync::OnceLock;
        static CACHED: OnceLock<f32> = OnceLock::new();
        *CACHED.get_or_init(|| {
            probe_ladspa_upper_bound(Path::new(BOOST_LADSPA_PLUGIN)).unwrap_or(BOOST_LEGACY_MAX_DB)
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        BOOST_LEGACY_MAX_DB
    }
}

/// Inspects `ladspa_descriptor(0)->PortRangeHints[0].UpperBound` on a LADSPA
/// v1.1 `gizlet_boost` shared library without instantiating it.
#[cfg(unix)]
pub fn probe_ladspa_upper_bound(path: &Path) -> Option<f32> {
    use std::ffi::{CStr, CString};
    use std::os::unix::ffi::OsStrExt;

    const LADSPA_HINT_BOUNDED_ABOVE: libc::c_int = 0x2;

    #[repr(C)]
    struct LadspaPortRangeHint {
        hint_descriptor: libc::c_int,
        lower_bound: f32,
        upper_bound: f32,
    }

    #[repr(C)]
    struct LadspaDescriptorPrefix {
        unique_id: libc::c_ulong,
        label: *const libc::c_char,
        properties: libc::c_int,
        name: *const libc::c_char,
        maker: *const libc::c_char,
        copyright: *const libc::c_char,
        port_count: libc::c_ulong,
        port_descriptors: *const libc::c_int,
        port_names: *const *const libc::c_char,
        port_range_hints: *const LadspaPortRangeHint,
    }

    if !path.is_file() {
        return None;
    }
    let cpath = CString::new(path.as_os_str().as_bytes()).ok()?;
    let sym_name = CString::new("ladspa_descriptor").ok()?;
    unsafe {
        let lib = libc::dlopen(cpath.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
        if lib.is_null() {
            return None;
        }
        let result = (|| -> Option<f32> {
            let ptr = libc::dlsym(lib, sym_name.as_ptr());
            if ptr.is_null() {
                return None;
            }
            let desc_fn: unsafe extern "C" fn(libc::c_ulong) -> *const LadspaDescriptorPrefix =
                std::mem::transmute(ptr);
            let desc = desc_fn(0);
            if desc.is_null() {
                return None;
            }
            let d = &*desc;
            if d.port_count < 1 || d.label.is_null() || d.port_range_hints.is_null() {
                return None;
            }
            let label = CStr::from_ptr(d.label).to_str().ok()?;
            if label != "gizlet_boost" {
                return None;
            }
            let hint = &*d.port_range_hints;
            if (hint.hint_descriptor & LADSPA_HINT_BOUNDED_ABOVE) == 0 || !hint.upper_bound.is_finite() {
                return None;
            }
            Some(hint.upper_bound.clamp(0.0, BOOST_MAX_DB))
        })();
        libc::dlclose(lib);
        result
    }
}

/// Both halves must exist before PipeWire audio works across rootfs and Runtime 1:
/// `/usr/bin/pipewire` in the base system and `libasound_module_pcm_pipewire.so`
/// inside the active Runtime 1.
pub fn audio_supported(pipewire_bin: &Path, runtime_root: Option<&Path>) -> bool {
    pipewire_bin.is_file()
        && runtime_root.is_some_and(|root| root.join(PIPEWIRE_ALSA_PLUGIN_REL).is_file())
}

/// Checks whether the active card + Runtime 1 carry the PipeWire audio stack.
pub fn current_audio_ready(device_dir: &Path) -> bool {
    let runtime = crate::bluetooth::active_runtime_root(device_dir);
    audio_supported(Path::new(PIPEWIRE_BIN), runtime.as_deref())
}

/// Returns whether the system-wide PipeWire client socket is listening.
pub fn socket_ready() -> bool {
    Path::new(PIPEWIRE_SOCKET).exists()
}

/// Returns whether the privileged PipeWire manager socket is listening.
pub fn manager_socket_ready() -> bool {
    Path::new(PIPEWIRE_MANAGER_SOCKET).exists()
}

/// Maps a perceptual 0.0–1.0 UI volume level to PipeWire's cubic linear gain
/// (`level^3`), matching WirePlumber and `wpctl` (e.g. `0.6 -> 0.216`).
pub fn slider_to_pw_linear(level: f32) -> f32 {
    if !level.is_finite() {
        return 0.0;
    }
    let v = level.clamp(0.0, 1.0);
    v * v * v
}

/// Maps a PipeWire cubic linear gain (`0.0..=1.0`) back to a perceptual
/// 0.0–1.0 UI volume level (`linear.cbrt()`).
pub fn pw_linear_to_slider(linear: f32) -> f32 {
    if !linear.is_finite() || linear <= 0.0 {
        return 0.0;
    }
    linear.clamp(0.0, 1.0).cbrt().clamp(0.0, 1.0)
}

/// Formats a PipeWire `api.bluez5.codec` identifier for user-facing display.
pub fn format_bluetooth_codec(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "faststream" | "faststream_duplex" => "FastStream".into(),
        "aptx_ll" | "aptx_ll_duplex" => "aptX LL".into(),
        "aptx" => "aptX".into(),
        "aptx_hd" => "aptX HD".into(),
        "sbc_xq" => "SBC-XQ".into(),
        "sbc" => "SBC".into(),
        "lc3" | "lc3plus_hr" => "LC3".into(),
        "aac" => "AAC".into(),
        "ldac" => "LDAC".into(),
        "opus_05" | "opus_05_51" | "opus_05_71" | "opus_05_duplex" | "opus_05_pro" | "opus_g" => {
            "Opus".into()
        }
        other => other.to_ascii_uppercase(),
    }
}

/// Formats a sample rate in Hz as a compact badge (e.g. `48000 -> "48 kHz"`, `44100 -> "44.1 kHz"`).
pub fn format_sample_rate(hz: u32) -> String {
    if hz % 1000 == 0 {
        format!("{} kHz", hz / 1000)
    } else if hz % 100 == 0 {
        format!("{}.{} kHz", hz / 1000, (hz % 1000) / 100)
    } else {
        format!("{hz} Hz")
    }
}

/// Pure-Rust SPA POD binary encoder (8-byte aligned little-endian wire format).
pub mod pod {
    pub const SPA_TYPE_BOOL: u32 = 2;
    pub const SPA_TYPE_ID: u32 = 3;
    pub const SPA_TYPE_INT: u32 = 4;
    pub const SPA_TYPE_FLOAT: u32 = 6;
    pub const SPA_TYPE_STRING: u32 = 8;
    pub const SPA_TYPE_ARRAY: u32 = 13;
    pub const SPA_TYPE_STRUCT: u32 = 14;
    pub const SPA_TYPE_OBJECT: u32 = 15;

    pub const SPA_TYPE_OBJECT_PROPS: u32 = 0x40002;
    pub const SPA_TYPE_OBJECT_FORMAT: u32 = 0x40003;
    pub const SPA_TYPE_OBJECT_PARAM_PROFILE: u32 = 0x40007;
    pub const SPA_TYPE_OBJECT_PARAM_ROUTE: u32 = 0x40009;

    pub const SPA_PARAM_PROPS: u32 = 2;
    pub const SPA_PARAM_ENUM_FORMAT: u32 = 3;
    pub const SPA_PARAM_PROFILE: u32 = 9;
    pub const SPA_PARAM_ROUTE: u32 = 13;

    pub const SPA_PROP_MUTE: u32 = 0x10004;
    pub const SPA_PROP_CHANNEL_VOLUMES: u32 = 0x10008;
    pub const SPA_PROP_PARAMS: u32 = 0x80001;

    pub const SPA_PARAM_PROFILE_INDEX: u32 = 1;

    pub const SPA_PARAM_ROUTE_INDEX: u32 = 1;
    pub const SPA_PARAM_ROUTE_DEVICE: u32 = 3;
    pub const SPA_PARAM_ROUTE_PROPS: u32 = 10;
    pub const SPA_PARAM_ROUTE_SAVE: u32 = 13;

    pub const SPA_MEDIA_TYPE_AUDIO: u32 = 1;
    pub const SPA_MEDIA_SUBTYPE_RAW: u32 = 1;
    pub const SPA_FORMAT_MEDIA_TYPE: u32 = 1;
    pub const SPA_FORMAT_MEDIA_SUBTYPE: u32 = 2;
    pub const SPA_FORMAT_AUDIO_FORMAT: u32 = 0x10001;
    pub const SPA_FORMAT_AUDIO_RATE: u32 = 0x10003;
    pub const SPA_FORMAT_AUDIO_CHANNELS: u32 = 0x10004;
    pub const SPA_FORMAT_AUDIO_POSITION: u32 = 0x10005;

    pub const SPA_AUDIO_FORMAT_S16_LE: u32 = 0x103;
    pub const SPA_AUDIO_FORMAT_F32_LE: u32 = 0x11b;
    pub const SPA_AUDIO_CHANNEL_MONO: u32 = 2;
    pub const SPA_AUDIO_CHANNEL_FL: u32 = 3;
    pub const SPA_AUDIO_CHANNEL_FR: u32 = 4;

    #[derive(Default)]
    struct Writer {
        buf: Vec<u8>,
    }

    impl Writer {
        fn u32(&mut self, v: u32) {
            self.buf.extend_from_slice(&v.to_le_bytes());
        }

        fn i32(&mut self, v: i32) {
            self.buf.extend_from_slice(&v.to_le_bytes());
        }

        fn f32(&mut self, v: f32) {
            self.buf.extend_from_slice(&v.to_le_bytes());
        }

        fn pad8(&mut self) {
            let rem = self.buf.len() & 7;
            if rem != 0 {
                self.buf.resize(self.buf.len() + (8 - rem), 0);
            }
        }

        fn pod_bool(&mut self, v: bool) {
            self.u32(4);
            self.u32(SPA_TYPE_BOOL);
            self.u32(u32::from(v));
            self.pad8();
        }

        fn pod_id(&mut self, v: u32) {
            self.u32(4);
            self.u32(SPA_TYPE_ID);
            self.u32(v);
            self.pad8();
        }

        fn pod_int(&mut self, v: i32) {
            self.u32(4);
            self.u32(SPA_TYPE_INT);
            self.i32(v);
            self.pad8();
        }

        fn pod_float(&mut self, v: f32) {
            self.u32(4);
            self.u32(SPA_TYPE_FLOAT);
            self.f32(v);
            self.pad8();
        }

        fn pod_string(&mut self, s: &str) {
            let bytes = s.as_bytes();
            self.u32((bytes.len() + 1) as u32);
            self.u32(SPA_TYPE_STRING);
            self.buf.extend_from_slice(bytes);
            self.buf.push(0);
            self.pad8();
        }

        fn pod_array_f32(&mut self, values: &[f32]) {
            let body_size = 8 + values.len() * 4;
            self.u32(body_size as u32);
            self.u32(SPA_TYPE_ARRAY);
            self.u32(4);
            self.u32(SPA_TYPE_FLOAT);
            for &v in values {
                self.f32(v);
            }
            self.pad8();
        }

        fn pod_array_id(&mut self, values: &[u32]) {
            let body_size = 8 + values.len() * 4;
            self.u32(body_size as u32);
            self.u32(SPA_TYPE_ARRAY);
            self.u32(4);
            self.u32(SPA_TYPE_ID);
            for &v in values {
                self.u32(v);
            }
            self.pad8();
        }

        fn pod_struct(&mut self, build: impl FnOnce(&mut Self)) {
            let header_pos = self.buf.len();
            self.u32(0);
            self.u32(SPA_TYPE_STRUCT);
            let body_start = self.buf.len();
            build(self);
            let body_size = (self.buf.len() - body_start) as u32;
            self.buf[header_pos..header_pos + 4].copy_from_slice(&body_size.to_le_bytes());
            self.pad8();
        }

        fn pod_object(&mut self, obj_type: u32, obj_id: u32, build: impl FnOnce(&mut Self)) {
            let header_pos = self.buf.len();
            self.u32(0);
            self.u32(SPA_TYPE_OBJECT);
            let body_start = self.buf.len();
            self.u32(obj_type);
            self.u32(obj_id);
            build(self);
            let body_size = (self.buf.len() - body_start) as u32;
            self.buf[header_pos..header_pos + 4].copy_from_slice(&body_size.to_le_bytes());
            self.pad8();
        }

        fn prop(&mut self, key: u32, build_val: impl FnOnce(&mut Self)) {
            self.u32(key);
            self.u32(0); // flags
            build_val(self);
        }

        fn finish_object(obj_type: u32, obj_id: u32, build: impl FnOnce(&mut Self)) -> Vec<u8> {
            let mut w = Self::default();
            w.pod_object(obj_type, obj_id, build);
            w.buf
        }
    }

    /// Encodes `SPA_PARAM_Props` setting `channelVolumes` and optional `mute`.
    pub fn build_props_volume_mute(channel_volumes: &[f32], mute: Option<bool>) -> Vec<u8> {
        Writer::finish_object(SPA_TYPE_OBJECT_PROPS, SPA_PARAM_PROPS, |w| {
            w.prop(SPA_PROP_CHANNEL_VOLUMES, |w| w.pod_array_f32(channel_volumes));
            if let Some(m) = mute {
                w.prop(SPA_PROP_MUTE, |w| w.pod_bool(m));
            }
        })
    }

    /// Encodes `SPA_PARAM_Props` updating one float control parameter on the
    /// filter-chain node (`SPA_PROP_params = Struct(String, Float)`).
    fn build_props_filter_param_f32(param_name: &str, value: f32) -> Vec<u8> {
        Writer::finish_object(SPA_TYPE_OBJECT_PROPS, SPA_PARAM_PROPS, |w| {
            w.prop(SPA_PROP_PARAMS, |w| {
                w.pod_struct(|w| {
                    w.pod_string(param_name);
                    w.pod_float(value);
                });
            });
        })
    }

    /// Encodes `SPA_PARAM_Props` updating `gizlet_boost:gain_db` on the
    /// filter-chain node (`SPA_PROP_params = Struct(String, Float)`).
    pub fn build_props_boost_gain_db(gain_db: f32) -> Vec<u8> {
        build_props_filter_param_f32(super::BOOST_PARAM_NAME, gain_db)
    }

    /// Encodes `SPA_PARAM_Props` updating `gizlet_boost:hpf_hz` on the
    /// filter-chain node (`SPA_PROP_params = Struct(String, Float)`).
    pub fn build_props_boost_hpf_hz(hz: f32) -> Vec<u8> {
        build_props_filter_param_f32(super::BOOST_HPF_PARAM_NAME, hz)
    }

    /// Encodes `SPA_PARAM_Route` setting `channelVolumes` / `mute` and `save`
    /// on a PipeWire Device route, matching WirePlumber's mixer API so BlueZ
    /// AVRCP `SetAbsoluteVolume` and `state-routes.lua` persistence stay in sync.
    pub fn build_route_volume_mute(
        index: i32,
        device: i32,
        channel_volumes: &[f32],
        mute: Option<bool>,
        save: bool,
    ) -> Vec<u8> {
        Writer::finish_object(SPA_TYPE_OBJECT_PARAM_ROUTE, SPA_PARAM_ROUTE, |w| {
            w.prop(SPA_PARAM_ROUTE_INDEX, |w| w.pod_int(index));
            w.prop(SPA_PARAM_ROUTE_DEVICE, |w| w.pod_int(device));
            w.prop(SPA_PARAM_ROUTE_PROPS, |w| {
                w.pod_object(SPA_TYPE_OBJECT_PROPS, SPA_PARAM_PROPS, |w| {
                    w.prop(SPA_PROP_CHANNEL_VOLUMES, |w| w.pod_array_f32(channel_volumes));
                    if let Some(m) = mute {
                        w.prop(SPA_PROP_MUTE, |w| w.pod_bool(m));
                    }
                });
            });
            w.prop(SPA_PARAM_ROUTE_SAVE, |w| w.pod_bool(save));
        })
    }

    /// Encodes `SPA_PARAM_Profile` selecting profile `index` on a PipeWire Device.
    pub fn build_profile_index(index: i32) -> Vec<u8> {
        Writer::finish_object(SPA_TYPE_OBJECT_PARAM_PROFILE, SPA_PARAM_PROFILE, |w| {
            w.prop(SPA_PARAM_PROFILE_INDEX, |w| w.pod_int(index));
        })
    }

    /// Encodes `SPA_PARAM_EnumFormat` for raw interleaved PCM (`S16_LE` or `F32_LE`).
    pub fn build_audio_raw_format(rate: u32, channels: u32, s16le: bool) -> Vec<u8> {
        let fmt = if s16le {
            SPA_AUDIO_FORMAT_S16_LE
        } else {
            SPA_AUDIO_FORMAT_F32_LE
        };
        let positions: &[u32] = match channels {
            1 => &[SPA_AUDIO_CHANNEL_MONO],
            _ => &[SPA_AUDIO_CHANNEL_FL, SPA_AUDIO_CHANNEL_FR],
        };
        Writer::finish_object(SPA_TYPE_OBJECT_FORMAT, SPA_PARAM_ENUM_FORMAT, |w| {
            w.prop(SPA_FORMAT_MEDIA_TYPE, |w| w.pod_id(SPA_MEDIA_TYPE_AUDIO));
            w.prop(SPA_FORMAT_MEDIA_SUBTYPE, |w| w.pod_id(SPA_MEDIA_SUBTYPE_RAW));
            w.prop(SPA_FORMAT_AUDIO_FORMAT, |w| w.pod_id(fmt));
            w.prop(SPA_FORMAT_AUDIO_RATE, |w| w.pod_int(rate as i32));
            w.prop(SPA_FORMAT_AUDIO_CHANNELS, |w| w.pod_int(channels as i32));
            w.prop(SPA_FORMAT_AUDIO_POSITION, |w| w.pod_array_id(positions));
        })
    }
}

/// Classification of an audio sink node in the PipeWire graph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SinkKind {
    Onboard,
    Usb {
        vid_pid: Option<String>,
        card: Option<u32>,
    },
    Bluetooth {
        mac: String,
        codec: Option<String>,
    },
    CastNull,
    Other,
}

/// Addressing tuple for updating a PipeWire Device's `SPA_PARAM_Route`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RouteTarget {
    pub device_id: u32,
    pub route_index: i32,
    pub route_device: i32,
}

/// Active route exposed in `PipeWire:Interface:Device` `info.params.Route`.
#[derive(Clone, Debug, PartialEq)]
pub struct RouteInfo {
    pub index: i32,
    pub device: i32,
    pub direction: String,
    pub channels: Option<usize>,
    pub volume: Option<f32>,
    pub mute: Option<bool>,
}

/// Snapshot of one PipeWire `Audio/Sink` node.
#[derive(Clone, Debug, PartialEq)]
pub struct SinkInfo {
    pub id: u32,
    pub device_id: Option<u32>,
    pub card_profile_device: Option<i32>,
    pub route_index: Option<i32>,
    pub name: String,
    pub description: String,
    pub kind: SinkKind,
    pub channels: usize,
    pub sample_rate: Option<u32>,
    /// Linear channel volume (`0.0..=1.0`, average of `channelVolumes`).
    pub volume: Option<f32>,
    pub mute: bool,
    /// `gizlet_boost:gain_db` if exposed on this filter-chain node.
    pub boost_gain_db: Option<f32>,
    /// `gizlet_boost:hpf_hz` if exposed on this filter-chain node.
    pub boost_hpf_hz: Option<f32>,
    pub priority_session: i32,
}

impl SinkInfo {
    /// Returns the Device `SPA_PARAM_Route` target backing this sink, when known.
    pub fn route_target(&self) -> Option<RouteTarget> {
        Some(RouteTarget {
            device_id: self.device_id?,
            route_index: self.route_index?,
            route_device: self.card_profile_device?,
        })
    }

    /// Returns the UI perceptual volume (`0.0..=1.0`), or `0.0` when muted.
    pub fn slider_level(&self) -> Option<f32> {
        if self.mute {
            return Some(0.0);
        }
        self.volume.map(pw_linear_to_slider)
    }

    /// Formats a human-readable badge for Settings → Sound (e.g. `"AirPods · aptX · 48 kHz"`).
    pub fn display_label(&self) -> String {
        let mut parts = vec![self.description.clone()];
        match &self.kind {
            SinkKind::Bluetooth { codec: Some(c), .. } => {
                parts.push(format_bluetooth_codec(c));
            }
            SinkKind::Usb { .. } => {
                if !self.description.to_ascii_lowercase().starts_with("usb") {
                    parts.insert(0, "USB".into());
                }
            }
            _ => {}
        }
        if let Some(rate) = self.sample_rate {
            parts.push(format_sample_rate(rate));
        }
        parts.join(" · ")
    }
}

/// Snapshot of one PipeWire `Audio/Source` node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceInfo {
    pub id: u32,
    pub name: String,
    pub description: String,
    pub sample_rate: Option<u32>,
}

/// Snapshot of one PipeWire `Device` object (ALSA or BlueZ card).
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceInfo {
    pub id: u32,
    pub name: String,
    pub alsa_card: Option<u32>,
    pub usb_vid_pid: Option<String>,
    pub active_profile_index: Option<i32>,
    pub off_profile_index: Option<i32>,
    pub routes: Vec<RouteInfo>,
}

/// Parsed snapshot of the live PipeWire graph (`pw-dump`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GraphSnapshot {
    pub default_sink_name: Option<String>,
    pub default_source_name: Option<String>,
    pub sinks: Vec<SinkInfo>,
    pub sources: Vec<SourceInfo>,
    pub devices: Vec<DeviceInfo>,
}

impl GraphSnapshot {
    pub fn parse_pw_dump(json: &str) -> Result<Self, String> {
        let arr: Vec<Value> =
            serde_json::from_str(json).map_err(|e| format!("invalid pw-dump json: {e}"))?;
        let mut snap = GraphSnapshot::default();
        let mut device_usb_map: HashMap<u32, (Option<String>, Option<u32>)> = HashMap::new();
        let mut device_routes_map: HashMap<u32, Vec<RouteInfo>> = HashMap::new();

        // First pass: Metadata & Devices (so Nodes can inherit USB vid:pid / alsa.card).
        for obj in &arr {
            let Some(ty) = obj.get("type").and_then(Value::as_str) else {
                continue;
            };
            let id = obj.get("id").and_then(Value::as_u64).unwrap_or(0) as u32;
            match ty {
                "PipeWire:Interface:Metadata" => {
                    let meta_name = obj
                        .get("props")
                        .and_then(|p| p.get("metadata.name"))
                        .and_then(Value::as_str);
                    if meta_name != Some("default") {
                        continue;
                    }
                    if let Some(entries) = obj.get("metadata").and_then(Value::as_array) {
                        let mut configured_sink = None;
                        let mut configured_source = None;
                        for entry in entries {
                            let key = entry.get("key").and_then(Value::as_str).unwrap_or("");
                            let target = entry
                                .get("value")
                                .and_then(|v| v.get("name"))
                                .and_then(Value::as_str)
                                .map(str::to_string);
                            match key {
                                "default.audio.sink" => snap.default_sink_name = target,
                                "default.configured.audio.sink" => configured_sink = target,
                                "default.audio.source" => snap.default_source_name = target,
                                "default.configured.audio.source" => configured_source = target,
                                _ => {}
                            }
                        }
                        if snap.default_sink_name.is_none() {
                            snap.default_sink_name = configured_sink;
                        }
                        if snap.default_source_name.is_none() {
                            snap.default_source_name = configured_source;
                        }
                    }
                }
                "PipeWire:Interface:Device" => {
                    let props = obj.get("info").and_then(|i| i.get("props"));
                    let name = prop_str(props, "device.name").unwrap_or_default();
                    let alsa_card = prop_u32(props, "api.alsa.card")
                        .or_else(|| prop_u32(props, "alsa.card"));
                    let usb_vid_pid = extract_vid_pid(props, alsa_card);
                    device_usb_map.insert(id, (usb_vid_pid.clone(), alsa_card));

                    let params = obj.get("info").and_then(|i| i.get("params"));
                    let active_profile_index = params
                        .and_then(|p| p.get("Profile"))
                        .and_then(Value::as_array)
                        .and_then(|arr| arr.first())
                        .and_then(|p| p.get("index"))
                        .and_then(Value::as_i64)
                        .map(|i| i as i32);
                    let off_profile_index = params
                        .and_then(|p| p.get("EnumProfile"))
                        .and_then(Value::as_array)
                        .and_then(|arr| {
                            arr.iter().find(|p| {
                                p.get("name")
                                    .and_then(Value::as_str)
                                    .is_some_and(|n| n.eq_ignore_ascii_case("off"))
                            })
                        })
                        .and_then(|p| p.get("index"))
                        .and_then(Value::as_i64)
                        .map(|i| i as i32);

                    let routes = parse_device_routes(params);
                    device_routes_map.insert(id, routes.clone());

                    snap.devices.push(DeviceInfo {
                        id,
                        name,
                        alsa_card,
                        usb_vid_pid,
                        active_profile_index,
                        off_profile_index,
                        routes,
                    });
                }
                _ => {}
            }
        }

        // Second pass: Audio/Sink and Audio/Source Nodes.
        for obj in &arr {
            if obj.get("type").and_then(Value::as_str) != Some("PipeWire:Interface:Node") {
                continue;
            }
            let id = obj.get("id").and_then(Value::as_u64).unwrap_or(0) as u32;
            let info = obj.get("info");
            let props = info.and_then(|i| i.get("props"));
            let media_class = prop_str(props, "media.class").unwrap_or_default();
            let name = prop_str(props, "node.name").unwrap_or_default();
            let description = prop_str(props, "node.description")
                .or_else(|| prop_str(props, "node.nick"))
                .unwrap_or_else(|| name.clone());
            let sample_rate = parse_node_sample_rate(props, info);

            if media_class == "Audio/Source" {
                snap.sources.push(SourceInfo {
                    id,
                    name,
                    description,
                    sample_rate,
                });
                continue;
            }
            if media_class != "Audio/Sink" {
                continue;
            }

            let device_id = prop_u32(props, "device.id");
            let mut card_profile_device = prop_i32(props, "card.profile.device");
            let matched_route = device_id
                .and_then(|did| device_routes_map.get(&did))
                .and_then(|routes| {
                    if let Some(cpd) = card_profile_device {
                        routes
                            .iter()
                            .find(|r| r.device == cpd && !r.direction.eq_ignore_ascii_case("Input"))
                            .or_else(|| routes.iter().find(|r| r.device == cpd))
                    } else {
                        routes
                            .iter()
                            .find(|r| r.direction.eq_ignore_ascii_case("Output"))
                    }
                });
            let route_index = matched_route.map(|r| r.index);
            if card_profile_device.is_none() {
                card_profile_device = matched_route.map(|r| r.device);
            }
            let (dev_vid_pid, dev_card) = device_id
                .and_then(|did| device_usb_map.get(&did).cloned())
                .unwrap_or((None, None));
            let alsa_card = prop_u32(props, "api.alsa.card")
                .or_else(|| prop_u32(props, "alsa.card"))
                .or(dev_card);
            let kind = classify_sink(&name, props, dev_vid_pid, alsa_card);
            let priority_session = prop_i32(props, "priority.session").unwrap_or(0);
            let (mut channels, mut volume, mut mute, has_node_mute, boost_gain_db, boost_hpf_hz) =
                parse_node_props_params(info);
            if let Some(route) = matched_route {
                if volume.is_none() {
                    volume = route.volume;
                }
                if channels.is_none() {
                    channels = route.channels;
                }
                if !has_node_mute {
                    if let Some(rm) = route.mute {
                        mute = rm;
                    }
                }
            }

            snap.sinks.push(SinkInfo {
                id,
                device_id,
                card_profile_device,
                route_index,
                name,
                description,
                kind,
                channels: channels.unwrap_or(2).max(1),
                sample_rate,
                volume,
                mute,
                boost_gain_db,
                boost_hpf_hz,
                priority_session,
            });
        }

        Ok(snap)
    }

    pub fn sink_by_name(&self, name: &str) -> Option<&SinkInfo> {
        self.sinks.iter().find(|s| s.name == name)
    }

    pub fn onboard_boost_sink(&self) -> Option<&SinkInfo> {
        self.sink_by_name(ONBOARD_SINK_NAME)
    }

    pub fn onboard_hw_sink(&self) -> Option<&SinkInfo> {
        self.sink_by_name(ONBOARD_HW_SINK_NAME)
    }

    /// Returns the active default sink (from `default.audio.sink` metadata,
    /// falling back to the highest `priority.session` sink).
    pub fn default_sink(&self) -> Option<&SinkInfo> {
        if let Some(ref name) = self.default_sink_name {
            if let Some(sink) = self.sink_by_name(name) {
                return Some(sink);
            }
        }
        self.sinks.iter().max_by_key(|s| s.priority_session)
    }

    /// Returns the active Bluetooth sink when Bluetooth is currently the default output.
    pub fn active_bluetooth_sink(&self) -> Option<&SinkInfo> {
        let def = self.default_sink()?;
        matches!(def.kind, SinkKind::Bluetooth { .. }).then_some(def)
    }

    /// Returns any connected Bluetooth sink (preferring the active default sink).
    pub fn bluetooth_sink(&self) -> Option<&SinkInfo> {
        self.active_bluetooth_sink().or_else(|| {
            self.sinks
                .iter()
                .filter(|s| matches!(s.kind, SinkKind::Bluetooth { .. }))
                .max_by_key(|s| s.priority_session)
        })
    }

    /// Returns the active USB Audio sink when USB Audio is currently the default output.
    pub fn active_usb_sink(&self) -> Option<&SinkInfo> {
        let def = self.default_sink()?;
        matches!(def.kind, SinkKind::Usb { .. }).then_some(def)
    }

    /// Returns whether the Cast null sink (`gizlet_cast_sink`) is currently present.
    pub fn has_cast_sink(&self) -> bool {
        self.sink_by_name(CAST_NULL_SINK_NAME).is_some()
    }

    /// Returns the ATVV virtual microphone source if currently active.
    pub fn active_atvv_mic(&self) -> Option<&SourceInfo> {
        self.sources.iter().find(|s| s.name == ATVV_MIC_SOURCE_NAME)
    }

    /// Locates the PipeWire `Device` backing an ALSA card index.
    pub fn device_for_alsa_card(&self, card: u32) -> Option<&DeviceInfo> {
        self.devices.iter().find(|d| d.alsa_card == Some(card))
    }

    /// Returns the current PipeWire node IDs of the onboard hardware sink and
    /// LADSPA boost sink.
    pub fn onboard_nodes(&self) -> OnboardNodes {
        OnboardNodes {
            hw_id: self.onboard_hw_sink().map(|s| s.id),
            boost_id: self.onboard_boost_sink().map(|s| s.id),
        }
    }
}

/// PipeWire node IDs for the onboard hardware sink (`gizlet_hw_onboard`) and
/// LADSPA boost filter-chain sink (`gizlet_onboard_sink`), used to enforce
/// digital unity (`1.0`) whenever either node first appears (e.g. WirePlumber
/// discovering ALSA after PipeWire creates the boost sink) or is recreated with
/// a new ID (e.g. resuming after hardware diagnostics).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OnboardNodes {
    pub hw_id: Option<u32>,
    pub boost_id: Option<u32>,
}

impl OnboardNodes {
    pub fn any(self) -> bool {
        self.hw_id.is_some() || self.boost_id.is_some()
    }

    /// Returns true when any currently present onboard node has not yet had
    /// digital unity enforced at its current PipeWire node ID.
    pub fn needs_unity(self, applied: OnboardNodes) -> bool {
        let hw_new = self.hw_id.is_some() && self.hw_id != applied.hw_id;
        let boost_new = self.boost_id.is_some() && self.boost_id != applied.boost_id;
        hw_new || boost_new
    }
}

fn prop_str(props: Option<&Value>, key: &str) -> Option<String> {
    let val = props?.get(key)?;
    match val {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn prop_u32(props: Option<&Value>, key: &str) -> Option<u32> {
    let val = props?.get(key)?;
    match val {
        Value::Number(n) => n.as_u64().and_then(|v| u32::try_from(v).ok()),
        Value::String(s) => s.trim().parse::<u32>().ok(),
        _ => None,
    }
}

fn prop_i32(props: Option<&Value>, key: &str) -> Option<i32> {
    let val = props?.get(key)?;
    match val {
        Value::Number(n) => n.as_i64().and_then(|v| i32::try_from(v).ok()),
        Value::String(s) => s.trim().parse::<i32>().ok(),
        _ => None,
    }
}

fn parse_hex4(raw: &str) -> Option<String> {
    let s = raw
        .trim()
        .strip_prefix("0x")
        .or_else(|| raw.trim().strip_prefix("0X"))
        .unwrap_or(raw.trim());
    let val = u16::from_str_radix(s, 16).ok()?;
    Some(format!("{val:04x}"))
}

fn extract_vid_pid(props: Option<&Value>, alsa_card: Option<u32>) -> Option<String> {
    if let (Some(v), Some(p)) = (
        prop_str(props, "device.vendor.id").and_then(|s| parse_hex4(&s)),
        prop_str(props, "device.product.id").and_then(|s| parse_hex4(&s)),
    ) {
        return Some(format!("{v}:{p}"));
    }
    #[cfg(target_os = "linux")]
    if let Some(card) = alsa_card {
        if let Ok(raw) = std::fs::read_to_string(format!("/proc/asound/card{card}/usbid")) {
            let trimmed = raw.trim().to_ascii_lowercase();
            if crate::device_levels::normalize_usbid(&trimmed).is_some() {
                return Some(trimmed);
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = alsa_card;
    None
}

fn classify_sink(
    name: &str,
    props: Option<&Value>,
    dev_vid_pid: Option<String>,
    alsa_card: Option<u32>,
) -> SinkKind {
    if name == CAST_NULL_SINK_NAME {
        return SinkKind::CastNull;
    }
    if name == ONBOARD_SINK_NAME
        || name == ONBOARD_HW_SINK_NAME
        || name.starts_with("alsa_output.platform-")
    {
        return SinkKind::Onboard;
    }
    if name.starts_with("bluez_output.") || prop_str(props, "api.bluez5.address").is_some() {
        let mac = prop_str(props, "api.bluez5.address")
            .or_else(|| extract_mac_from_bluez_node_name(name))
            .unwrap_or_default()
            .to_ascii_uppercase();
        let codec = prop_str(props, "api.bluez5.codec");
        return SinkKind::Bluetooth { mac, codec };
    }
    if name.starts_with("alsa_output.usb-")
        || prop_str(props, "device.bus").as_deref() == Some("usb")
    {
        let vid_pid = extract_vid_pid(props, alsa_card).or(dev_vid_pid);
        return SinkKind::Usb {
            vid_pid,
            card: alsa_card,
        };
    }
    SinkKind::Other
}

fn extract_mac_from_bluez_node_name(name: &str) -> Option<String> {
    // Format: bluez_output.AA_BB_CC_DD_EE_FF.1
    let rest = name.strip_prefix("bluez_output.")?;
    let seg = rest.split('.').next()?;
    let mac = seg.replace('_', ":");
    (mac.len() == 17).then_some(mac)
}

fn parse_rate_fraction(s: &str) -> Option<u32> {
    if let Some((_, denom)) = s.split_once('/') {
        denom.trim().parse::<u32>().ok().filter(|&r| r > 0)
    } else {
        s.trim().parse::<u32>().ok().filter(|&r| r > 0)
    }
}

fn parse_node_sample_rate(props: Option<&Value>, info: Option<&Value>) -> Option<u32> {
    if let Some(r) = prop_u32(props, "audio.rate").filter(|&r| r > 0) {
        return Some(r);
    }
    if let Some(r) = prop_str(props, "node.rate").and_then(|s| parse_rate_fraction(&s)) {
        return Some(r);
    }
    if let Some(formats) = info
        .and_then(|i| i.get("params"))
        .and_then(|p| p.get("Format"))
        .and_then(Value::as_array)
    {
        for fmt in formats {
            if let Some(r) = fmt.get("rate").and_then(Value::as_u64) {
                if r > 0 {
                    return Some(r as u32);
                }
            }
        }
    }
    None
}

fn parse_device_routes(params: Option<&Value>) -> Vec<RouteInfo> {
    let Some(arr) = params.and_then(|p| p.get("Route")).and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in arr {
        let Some(index) = entry.get("index").and_then(Value::as_i64).and_then(|v| i32::try_from(v).ok()) else {
            continue;
        };
        let Some(device) = entry.get("device").and_then(Value::as_i64).and_then(|v| i32::try_from(v).ok()) else {
            continue;
        };
        let direction = entry
            .get("direction")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let props = entry.get("props");
        let mute = props.and_then(|p| p.get("mute")).and_then(Value::as_bool);
        let mut channels = None;
        let mut volume = None;
        if let Some(cvs) = props
            .and_then(|p| p.get("channelVolumes"))
            .and_then(Value::as_array)
        {
            let vals: Vec<f32> = cvs
                .iter()
                .filter_map(Value::as_f64)
                .map(|v| v as f32)
                .collect();
            if !vals.is_empty() {
                channels = Some(vals.len());
                let avg = vals.iter().sum::<f32>() / vals.len() as f32;
                volume = Some(avg.clamp(0.0, 1.5));
            }
        } else if let Some(v) = props.and_then(|p| p.get("volume")).and_then(Value::as_f64) {
            volume = Some((v as f32).clamp(0.0, 1.5));
        }
        out.push(RouteInfo {
            index,
            device,
            direction,
            channels,
            volume,
            mute,
        });
    }
    out
}

fn parse_node_props_params(
    info: Option<&Value>,
) -> (Option<usize>, Option<f32>, bool, bool, Option<f32>, Option<f32>) {
    let mut channels = None;
    let mut volume = None;
    let mut mute = false;
    let mut has_mute = false;
    let mut boost_gain_db = None;
    let mut boost_hpf_hz = None;

    let Some(props_arr) = info
        .and_then(|i| i.get("params"))
        .and_then(|p| p.get("Props"))
        .and_then(Value::as_array)
    else {
        return (channels, volume, mute, has_mute, boost_gain_db, boost_hpf_hz);
    };

    for entry in props_arr {
        if let Some(m) = entry.get("mute").and_then(Value::as_bool) {
            mute = m;
            has_mute = true;
        }
        if let Some(cvs) = entry.get("channelVolumes").and_then(Value::as_array) {
            let vals: Vec<f32> = cvs
                .iter()
                .filter_map(Value::as_f64)
                .map(|v| v as f32)
                .collect();
            if !vals.is_empty() {
                channels = Some(vals.len());
                let avg = vals.iter().sum::<f32>() / vals.len() as f32;
                volume = Some(avg.clamp(0.0, 1.5));
            }
        } else if volume.is_none() {
            if let Some(v) = entry.get("volume").and_then(Value::as_f64) {
                volume = Some((v as f32).clamp(0.0, 1.5));
            }
        }
        if let Some(params) = entry.get("params").and_then(Value::as_array) {
            for pair in params.chunks_exact(2) {
                match pair[0].as_str() {
                    Some(BOOST_PARAM_NAME) => {
                        if let Some(g) = pair[1].as_f64() {
                            boost_gain_db = Some(g as f32);
                        }
                    }
                    Some(BOOST_HPF_PARAM_NAME) => {
                        if let Some(h) = pair[1].as_f64() {
                            boost_hpf_hz = Some(h as f32);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    (channels, volume, mute, has_mute, boost_gain_db, boost_hpf_hz)
}

/// Queries the live PipeWire graph via `pw-dump` (preferring the manager socket
/// when readable, falling back to `pipewire-0`).
pub fn query_graph() -> Result<GraphSnapshot, String> {
    #[cfg(target_os = "linux")]
    {
        if !socket_ready() && !manager_socket_ready() {
            return Err("pipewire socket unavailable".into());
        }
        let remote = if manager_socket_ready() && gizlet_base::users::is_root() {
            PIPEWIRE_MANAGER_SOCKET
        } else {
            PIPEWIRE_SOCKET
        };
        let mut cmd = std::process::Command::new("pw-dump");
        cmd.env("PIPEWIRE_RUNTIME_DIR", PIPEWIRE_RUNTIME_DIR)
            .env("PIPEWIRE_REMOTE", remote)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        // The Launcher's device snapshot polls this every few seconds: spawn it
        // there without forking the whole process.
        if gizlet_base::process::spawns_without_fork() {
            gizlet_base::process::spawn_without_fork(&mut cmd, false);
        } else {
            gizlet_base::process::isolate_child(&mut cmd);
        }
        let out = cmd
            .output()
            .map_err(|e| format!("pw-dump failed: {e}"))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(format!("pw-dump exited {}: {}", out.status, err.trim()));
        }
        let json = String::from_utf8_lossy(&out.stdout);
        GraphSnapshot::parse_pw_dump(&json)
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err("PipeWire requires Linux".into())
    }
}

/// Linux native `libpipewire-0.3.so.0` FFI bindings, fast manager client,
/// virtual null-sink guard, capture stream, and virtual ATVV microphone source.
#[cfg(target_os = "linux")]
pub mod linux {
    use super::*;
    use std::collections::VecDeque;
    use std::ffi::{c_char, c_int, c_void, CStr, CString};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};

    const PW_ID_CORE: u32 = 0;
    const PW_ID_ANY: u32 = u32::MAX;
    const PW_VERSION_REGISTRY: u32 = 3;
    const PW_VERSION_NODE: u32 = 3;
    const PW_VERSION_DEVICE: u32 = 3;
    const PW_VERSION_CORE_EVENTS: u32 = 1;
    const PW_VERSION_REGISTRY_EVENTS: u32 = 0;
    const PW_VERSION_STREAM_EVENTS: u32 = 2;

    const SPA_DIRECTION_INPUT: c_int = 0;
    const SPA_DIRECTION_OUTPUT: c_int = 1;

    const PW_STREAM_FLAG_AUTOCONNECT: u32 = 1 << 0;
    const PW_STREAM_FLAG_MAP_BUFFERS: u32 = 1 << 2;

    const PW_TYPE_INTERFACE_NODE: &[u8] = b"PipeWire:Interface:Node\0";
    const PW_TYPE_INTERFACE_DEVICE: &[u8] = b"PipeWire:Interface:Device\0";

    #[repr(C)]
    struct SpaList {
        next: *mut SpaList,
        prev: *mut SpaList,
    }

    #[repr(C)]
    struct SpaCallbacks {
        funcs: *const c_void,
        data: *mut c_void,
    }

    #[repr(C)]
    struct SpaInterface {
        type_: *const c_char,
        version: u32,
        cb: SpaCallbacks,
    }

    #[repr(C)]
    struct SpaHook {
        link: SpaList,
        cb: SpaCallbacks,
        removed: Option<unsafe extern "C" fn(*mut SpaHook)>,
        priv_: *mut c_void,
    }

    impl Default for SpaHook {
        fn default() -> Self {
            unsafe { std::mem::zeroed() }
        }
    }

    #[repr(C)]
    struct SpaDictItem {
        key: *const c_char,
        value: *const c_char,
    }

    #[repr(C)]
    struct SpaDict {
        flags: u32,
        n_items: u32,
        items: *const SpaDictItem,
    }

    #[repr(C)]
    struct SpaChunk {
        offset: u32,
        size: u32,
        stride: i32,
        flags: i32,
    }

    #[repr(C)]
    struct SpaData {
        type_: u32,
        flags: u32,
        fd: i64,
        mapoffset: u32,
        maxsize: u32,
        data: *mut c_void,
        chunk: *mut SpaChunk,
    }

    #[repr(C)]
    struct SpaBuffer {
        n_metas: u32,
        n_datas: u32,
        metas: *mut c_void,
        datas: *mut SpaData,
    }

    #[repr(C)]
    struct PwBuffer {
        buffer: *mut SpaBuffer,
        user_data: *mut c_void,
        size: u64,
        requested: u64,
        time: u64,
    }

    #[repr(C)]
    struct PwCoreEvents {
        version: u32,
        info: Option<unsafe extern "C" fn(*mut c_void, *const c_void)>,
        done: Option<unsafe extern "C" fn(*mut c_void, u32, c_int)>,
        ping: Option<unsafe extern "C" fn(*mut c_void, u32, c_int)>,
        error: Option<unsafe extern "C" fn(*mut c_void, u32, c_int, c_int, *const c_char)>,
        remove_id: Option<unsafe extern "C" fn(*mut c_void, u32)>,
        bound_id: Option<unsafe extern "C" fn(*mut c_void, u32, u32)>,
        add_mem: Option<unsafe extern "C" fn(*mut c_void, u32, u32, c_int, u32)>,
        remove_mem: Option<unsafe extern "C" fn(*mut c_void, u32)>,
        bound_props: Option<unsafe extern "C" fn(*mut c_void, u32, u32, *const SpaDict)>,
    }

    #[repr(C)]
    struct PwRegistryEvents {
        version: u32,
        global: Option<
            unsafe extern "C" fn(*mut c_void, u32, u32, *const c_char, u32, *const SpaDict),
        >,
        global_remove: Option<unsafe extern "C" fn(*mut c_void, u32)>,
    }

    #[repr(C)]
    struct PwStreamEvents {
        version: u32,
        destroy: Option<unsafe extern "C" fn(*mut c_void)>,
        state_changed: Option<unsafe extern "C" fn(*mut c_void, c_int, c_int, *const c_char)>,
        control_info: Option<unsafe extern "C" fn(*mut c_void, u32, *const c_void)>,
        io_changed: Option<unsafe extern "C" fn(*mut c_void, u32, *mut c_void, u32)>,
        param_changed: Option<unsafe extern "C" fn(*mut c_void, u32, *const c_void)>,
        add_buffer: Option<unsafe extern "C" fn(*mut c_void, *mut PwBuffer)>,
        remove_buffer: Option<unsafe extern "C" fn(*mut c_void, *mut PwBuffer)>,
        process: Option<unsafe extern "C" fn(*mut c_void)>,
        drained: Option<unsafe extern "C" fn(*mut c_void)>,
        command: Option<unsafe extern "C" fn(*mut c_void, *const c_void)>,
        trigger_done: Option<unsafe extern "C" fn(*mut c_void)>,
    }

    #[repr(C)]
    struct PwCoreMethods {
        version: u32,
        add_listener: Option<
            unsafe extern "C" fn(
                *mut c_void,
                *mut SpaHook,
                *const PwCoreEvents,
                *mut c_void,
            ) -> c_int,
        >,
        hello: Option<unsafe extern "C" fn(*mut c_void, u32) -> c_int>,
        sync: Option<unsafe extern "C" fn(*mut c_void, u32, c_int) -> c_int>,
        pong: Option<unsafe extern "C" fn(*mut c_void, u32, c_int) -> c_int>,
        error: Option<
            unsafe extern "C" fn(*mut c_void, u32, c_int, c_int, *const c_char) -> c_int,
        >,
        get_registry: Option<unsafe extern "C" fn(*mut c_void, u32, usize) -> *mut c_void>,
        create_object: Option<
            unsafe extern "C" fn(
                *mut c_void,
                *const c_char,
                *const c_char,
                u32,
                *const SpaDict,
                usize,
            ) -> *mut c_void,
        >,
        destroy: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int>,
    }

    #[repr(C)]
    struct PwRegistryMethods {
        version: u32,
        add_listener: Option<
            unsafe extern "C" fn(
                *mut c_void,
                *mut SpaHook,
                *const PwRegistryEvents,
                *mut c_void,
            ) -> c_int,
        >,
        bind: Option<
            unsafe extern "C" fn(*mut c_void, u32, *const c_char, u32, usize) -> *mut c_void,
        >,
        destroy: Option<unsafe extern "C" fn(*mut c_void, u32) -> c_int>,
    }

    #[repr(C)]
    struct PwNodeMethods {
        version: u32,
        add_listener: Option<
            unsafe extern "C" fn(*mut c_void, *mut SpaHook, *const c_void, *mut c_void) -> c_int,
        >,
        subscribe_params: Option<unsafe extern "C" fn(*mut c_void, *mut u32, u32) -> c_int>,
        enum_params: Option<
            unsafe extern "C" fn(*mut c_void, c_int, u32, u32, u32, *const c_void) -> c_int,
        >,
        set_param: Option<unsafe extern "C" fn(*mut c_void, u32, u32, *const c_void) -> c_int>,
        send_command: Option<unsafe extern "C" fn(*mut c_void, *const c_void) -> c_int>,
    }

    #[repr(C)]
    struct PwDeviceMethods {
        version: u32,
        add_listener: Option<
            unsafe extern "C" fn(*mut c_void, *mut SpaHook, *const c_void, *mut c_void) -> c_int,
        >,
        subscribe_params: Option<unsafe extern "C" fn(*mut c_void, *mut u32, u32) -> c_int>,
        enum_params: Option<
            unsafe extern "C" fn(*mut c_void, c_int, u32, u32, u32, *const c_void) -> c_int,
        >,
        set_param: Option<unsafe extern "C" fn(*mut c_void, u32, u32, *const c_void) -> c_int>,
    }

    // Inline SPA interface vtable dispatch matching PipeWire's `spa_api_method_r`
    // macros in `<pipewire/core.h>`, `<pipewire/node.h>`, and `<pipewire/device.h>`.
    // These methods are static inline C wrappers and are not exported as symbols
    // by `libpipewire-0.3.so.0`.
    unsafe fn pw_core_add_listener(
        core: *mut c_void,
        listener: *mut SpaHook,
        events: *const PwCoreEvents,
        data: *mut c_void,
    ) -> c_int {
        if core.is_null() {
            return -libc::EINVAL;
        }
        let iface = &*(core as *const SpaInterface);
        let funcs = iface.cb.funcs as *const PwCoreMethods;
        if funcs.is_null() {
            return -libc::ENOTSUP;
        }
        match (*funcs).add_listener {
            Some(f) => f(iface.cb.data, listener, events, data),
            None => -libc::ENOTSUP,
        }
    }

    unsafe fn pw_core_sync(core: *mut c_void, id: u32, seq: c_int) -> c_int {
        if core.is_null() {
            return -libc::EINVAL;
        }
        let iface = &*(core as *const SpaInterface);
        let funcs = iface.cb.funcs as *const PwCoreMethods;
        if funcs.is_null() {
            return -libc::ENOTSUP;
        }
        match (*funcs).sync {
            Some(f) => f(iface.cb.data, id, seq),
            None => -libc::ENOTSUP,
        }
    }

    unsafe fn pw_core_get_registry(
        core: *mut c_void,
        version: u32,
        user_data_size: usize,
    ) -> *mut c_void {
        if core.is_null() {
            return std::ptr::null_mut();
        }
        let iface = &*(core as *const SpaInterface);
        let funcs = iface.cb.funcs as *const PwCoreMethods;
        if funcs.is_null() {
            return std::ptr::null_mut();
        }
        match (*funcs).get_registry {
            Some(f) => f(iface.cb.data, version, user_data_size),
            None => std::ptr::null_mut(),
        }
    }

    unsafe fn pw_core_create_object(
        core: *mut c_void,
        factory_name: *const c_char,
        type_: *const c_char,
        version: u32,
        props: *const SpaDict,
        user_data_size: usize,
    ) -> *mut c_void {
        if core.is_null() {
            return std::ptr::null_mut();
        }
        let iface = &*(core as *const SpaInterface);
        let funcs = iface.cb.funcs as *const PwCoreMethods;
        if funcs.is_null() {
            return std::ptr::null_mut();
        }
        match (*funcs).create_object {
            Some(f) => f(iface.cb.data, factory_name, type_, version, props, user_data_size),
            None => std::ptr::null_mut(),
        }
    }

    unsafe fn pw_registry_add_listener(
        registry: *mut c_void,
        listener: *mut SpaHook,
        events: *const PwRegistryEvents,
        data: *mut c_void,
    ) -> c_int {
        if registry.is_null() {
            return -libc::EINVAL;
        }
        let iface = &*(registry as *const SpaInterface);
        let funcs = iface.cb.funcs as *const PwRegistryMethods;
        if funcs.is_null() {
            return -libc::ENOTSUP;
        }
        match (*funcs).add_listener {
            Some(f) => f(iface.cb.data, listener, events, data),
            None => -libc::ENOTSUP,
        }
    }

    unsafe fn pw_registry_bind(
        registry: *mut c_void,
        id: u32,
        type_: *const c_char,
        version: u32,
        user_data_size: usize,
    ) -> *mut c_void {
        if registry.is_null() {
            return std::ptr::null_mut();
        }
        let iface = &*(registry as *const SpaInterface);
        let funcs = iface.cb.funcs as *const PwRegistryMethods;
        if funcs.is_null() {
            return std::ptr::null_mut();
        }
        match (*funcs).bind {
            Some(f) => f(iface.cb.data, id, type_, version, user_data_size),
            None => std::ptr::null_mut(),
        }
    }

    unsafe fn pw_node_set_param(
        node: *mut c_void,
        id: u32,
        flags: u32,
        param: *const c_void,
    ) -> c_int {
        if node.is_null() {
            return -libc::EINVAL;
        }
        let iface = &*(node as *const SpaInterface);
        let funcs = iface.cb.funcs as *const PwNodeMethods;
        if funcs.is_null() {
            return -libc::ENOTSUP;
        }
        match (*funcs).set_param {
            Some(f) => f(iface.cb.data, id, flags, param),
            None => -libc::ENOTSUP,
        }
    }

    unsafe fn pw_device_set_param(
        device: *mut c_void,
        id: u32,
        flags: u32,
        param: *const c_void,
    ) -> c_int {
        if device.is_null() {
            return -libc::EINVAL;
        }
        let iface = &*(device as *const SpaInterface);
        let funcs = iface.cb.funcs as *const PwDeviceMethods;
        if funcs.is_null() {
            return -libc::ENOTSUP;
        }
        match (*funcs).set_param {
            Some(f) => f(iface.cb.data, id, flags, param),
            None => -libc::ENOTSUP,
        }
    }

    // Compile-time ABI verification against PipeWire 1.4 / 1.6 64-bit headers.
    #[cfg(target_pointer_width = "64")]
    const _: () = {
        use std::mem::size_of;
        assert!(size_of::<SpaInterface>() == 32);
        assert!(size_of::<SpaHook>() == 48);
        assert!(size_of::<SpaDict>() == 16);
        assert!(size_of::<SpaDictItem>() == 16);
        assert!(size_of::<SpaChunk>() == 16);
        assert!(size_of::<SpaData>() == 40);
        assert!(size_of::<SpaBuffer>() == 24);
        assert!(size_of::<PwBuffer>() == 40);
        assert!(size_of::<PwCoreEvents>() == 80);
        assert!(size_of::<PwRegistryEvents>() == 24);
        assert!(size_of::<PwStreamEvents>() == 96);
        assert!(size_of::<PwCoreMethods>() == 72);
        assert!(size_of::<PwRegistryMethods>() == 32);
        assert!(size_of::<PwNodeMethods>() == 48);
        assert!(size_of::<PwDeviceMethods>() == 40);
    };

    struct PwLib {
        pw_thread_loop_new:
            unsafe extern "C" fn(*const c_char, *const SpaDict) -> *mut c_void,
        pw_thread_loop_start: unsafe extern "C" fn(*mut c_void) -> c_int,
        pw_thread_loop_stop: unsafe extern "C" fn(*mut c_void),
        pw_thread_loop_destroy: unsafe extern "C" fn(*mut c_void),
        pw_thread_loop_lock: unsafe extern "C" fn(*mut c_void),
        pw_thread_loop_unlock: unsafe extern "C" fn(*mut c_void),
        pw_thread_loop_timed_wait: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
        pw_thread_loop_signal: unsafe extern "C" fn(*mut c_void, bool),
        pw_thread_loop_get_loop: unsafe extern "C" fn(*mut c_void) -> *mut c_void,

        pw_context_new:
            unsafe extern "C" fn(*mut c_void, *mut c_void, usize) -> *mut c_void,
        pw_context_destroy: unsafe extern "C" fn(*mut c_void),
        pw_context_connect:
            unsafe extern "C" fn(*mut c_void, *mut c_void, usize) -> *mut c_void,

        pw_core_disconnect: unsafe extern "C" fn(*mut c_void) -> c_int,
        pw_proxy_destroy: unsafe extern "C" fn(*mut c_void),

        pw_properties_new_string: unsafe extern "C" fn(*const c_char) -> *mut c_void,
        pw_properties_set:
            unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> c_int,
        pw_properties_free: unsafe extern "C" fn(*mut c_void),

        pw_stream_new:
            unsafe extern "C" fn(*mut c_void, *const c_char, *mut c_void) -> *mut c_void,
        pw_stream_add_listener:
            unsafe extern "C" fn(*mut c_void, *mut SpaHook, *const PwStreamEvents, *mut c_void),
        pw_stream_connect: unsafe extern "C" fn(
            *mut c_void,
            c_int,
            u32,
            u32,
            *const *const c_void,
            u32,
        ) -> c_int,
        pw_stream_disconnect: unsafe extern "C" fn(*mut c_void) -> c_int,
        pw_stream_destroy: unsafe extern "C" fn(*mut c_void),
        pw_stream_dequeue_buffer: unsafe extern "C" fn(*mut c_void) -> *mut PwBuffer,
        pw_stream_queue_buffer: unsafe extern "C" fn(*mut c_void, *mut PwBuffer) -> c_int,
    }

    unsafe impl Send for PwLib {}
    unsafe impl Sync for PwLib {}

    unsafe fn sym<T>(lib: *mut c_void, name: &str) -> Result<T, String> {
        let c = CString::new(name).map_err(|_| format!("invalid symbol {name}"))?;
        let ptr = libc::dlsym(lib, c.as_ptr());
        if ptr.is_null() {
            return Err(format!("missing symbol {name} in libpipewire-0.3.so.0"));
        }
        Ok(std::mem::transmute_copy(&ptr))
    }

    fn load_lib() -> Result<&'static PwLib, String> {
        static LIB: OnceLock<Result<PwLib, String>> = OnceLock::new();
        LIB.get_or_init(|| unsafe {
            // Inside Runtime 1 (`PIPEWIRE_MODULE_DIR` set by gizlet-run), resolve
            // strictly through the runtime loader so trixie's libpipewire is never
            // mixed into a forky process.
            let in_runtime = std::env::var_os("PIPEWIRE_MODULE_DIR").is_some();
            let candidates: &[&str] = if in_runtime {
                &["libpipewire-0.3.so.0"]
            } else {
                &[
                    "libpipewire-0.3.so.0",
                    "/usr/lib/aarch64-linux-gnu/libpipewire-0.3.so.0",
                ]
            };
            let mut handle = std::ptr::null_mut();
            for candidate in candidates {
                let c = CString::new(*candidate).unwrap();
                handle = libc::dlopen(c.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
                if !handle.is_null() {
                    break;
                }
            }
            if handle.is_null() {
                return Err("cannot load libpipewire-0.3.so.0".into());
            }
            type InitFn = unsafe extern "C" fn(*mut c_int, *mut *mut *mut c_char);
            let pw_init: InitFn = sym(handle, "pw_init")?;
            pw_init(std::ptr::null_mut(), std::ptr::null_mut());

            Ok(PwLib {
                pw_thread_loop_new: sym(handle, "pw_thread_loop_new")?,
                pw_thread_loop_start: sym(handle, "pw_thread_loop_start")?,
                pw_thread_loop_stop: sym(handle, "pw_thread_loop_stop")?,
                pw_thread_loop_destroy: sym(handle, "pw_thread_loop_destroy")?,
                pw_thread_loop_lock: sym(handle, "pw_thread_loop_lock")?,
                pw_thread_loop_unlock: sym(handle, "pw_thread_loop_unlock")?,
                pw_thread_loop_timed_wait: sym(handle, "pw_thread_loop_timed_wait")?,
                pw_thread_loop_signal: sym(handle, "pw_thread_loop_signal")?,
                pw_thread_loop_get_loop: sym(handle, "pw_thread_loop_get_loop")?,
                pw_context_new: sym(handle, "pw_context_new")?,
                pw_context_destroy: sym(handle, "pw_context_destroy")?,
                pw_context_connect: sym(handle, "pw_context_connect")?,
                pw_core_disconnect: sym(handle, "pw_core_disconnect")?,
                pw_proxy_destroy: sym(handle, "pw_proxy_destroy")?,
                pw_properties_new_string: sym(handle, "pw_properties_new_string")?,
                pw_properties_set: sym(handle, "pw_properties_set")?,
                pw_properties_free: sym(handle, "pw_properties_free")?,
                pw_stream_new: sym(handle, "pw_stream_new")?,
                pw_stream_add_listener: sym(handle, "pw_stream_add_listener")?,
                pw_stream_connect: sym(handle, "pw_stream_connect")?,
                pw_stream_disconnect: sym(handle, "pw_stream_disconnect")?,
                pw_stream_destroy: sym(handle, "pw_stream_destroy")?,
                pw_stream_dequeue_buffer: sym(handle, "pw_stream_dequeue_buffer")?,
                pw_stream_queue_buffer: sym(handle, "pw_stream_queue_buffer")?,
            })
        })
        .as_ref()
        .map_err(Clone::clone)
    }

    unsafe fn dict_get<'a>(dict: *const SpaDict, key: &str) -> Option<&'a str> {
        if dict.is_null() {
            return None;
        }
        let d = &*dict;
        if d.items.is_null() || d.n_items == 0 {
            return None;
        }
        let items = std::slice::from_raw_parts(d.items, d.n_items as usize);
        for item in items {
            if item.key.is_null() || item.value.is_null() {
                continue;
            }
            if CStr::from_ptr(item.key).to_str().ok() == Some(key) {
                return CStr::from_ptr(item.value).to_str().ok();
            }
        }
        None
    }

    unsafe fn make_props(lib: &PwLib, pairs: &[(&str, &str)]) -> Result<*mut c_void, String> {
        let empty = CString::new("").unwrap();
        let props = (lib.pw_properties_new_string)(empty.as_ptr());
        if props.is_null() {
            return Err("pw_properties_new_string failed".into());
        }
        for (k, v) in pairs {
            let ck = CString::new(*k).map_err(|_| format!("invalid key {k}"))?;
            let cv = CString::new(*v).map_err(|_| format!("invalid value for {k}"))?;
            (lib.pw_properties_set)(props, ck.as_ptr(), cv.as_ptr());
        }
        Ok(props)
    }

    #[derive(Clone, Debug)]
    struct RegNode {
        name: String,
        media_class: String,
    }

    #[derive(Clone, Debug)]
    struct RegDevice {
        #[allow(dead_code)]
        name: String,
        alsa_card: Option<u32>,
    }

    struct ManagerCallbackState {
        lib: &'static PwLib,
        thread_loop: *mut c_void,
        pending_seq: c_int,
        sync_done: bool,
        disconnected: bool,
        nodes: HashMap<u32, RegNode>,
        devices: HashMap<u32, RegDevice>,
    }

    unsafe extern "C" fn on_manager_core_done(data: *mut c_void, id: u32, seq: c_int) {
        if data.is_null() {
            return;
        }
        let st = &mut *(data as *mut ManagerCallbackState);
        if id == PW_ID_CORE && seq == st.pending_seq {
            st.sync_done = true;
            (st.lib.pw_thread_loop_signal)(st.thread_loop, false);
        }
    }

    unsafe extern "C" fn on_manager_core_error(
        data: *mut c_void,
        id: u32,
        _seq: c_int,
        res: c_int,
        _msg: *const c_char,
    ) {
        if data.is_null() {
            return;
        }
        let st = &mut *(data as *mut ManagerCallbackState);
        if id == PW_ID_CORE && (res == -libc::EPIPE || res == -libc::ECONNRESET) {
            st.disconnected = true;
            (st.lib.pw_thread_loop_signal)(st.thread_loop, false);
        }
    }

    unsafe extern "C" fn on_manager_registry_global(
        data: *mut c_void,
        id: u32,
        _permissions: u32,
        type_: *const c_char,
        _version: u32,
        props: *const SpaDict,
    ) {
        if data.is_null() || type_.is_null() {
            return;
        }
        let st = &mut *(data as *mut ManagerCallbackState);
        let Ok(iface) = CStr::from_ptr(type_).to_str() else {
            return;
        };
        if iface == "PipeWire:Interface:Node" {
            let name = dict_get(props, "node.name").unwrap_or("").to_string();
            let media_class = dict_get(props, "media.class").unwrap_or("").to_string();
            st.nodes.insert(id, RegNode { name, media_class });
        } else if iface == "PipeWire:Interface:Device" {
            let name = dict_get(props, "device.name").unwrap_or("").to_string();
            let alsa_card = dict_get(props, "api.alsa.card")
                .or_else(|| dict_get(props, "alsa.card"))
                .and_then(|s| s.parse::<u32>().ok());
            st.devices.insert(id, RegDevice { name, alsa_card });
        }
    }

    unsafe extern "C" fn on_manager_registry_remove(data: *mut c_void, id: u32) {
        if data.is_null() {
            return;
        }
        let st = &mut *(data as *mut ManagerCallbackState);
        st.nodes.remove(&id);
        st.devices.remove(&id);
    }

    static MANAGER_CORE_EVENTS: PwCoreEvents = PwCoreEvents {
        version: PW_VERSION_CORE_EVENTS,
        info: None,
        done: Some(on_manager_core_done),
        ping: None,
        error: Some(on_manager_core_error),
        remove_id: None,
        bound_id: None,
        add_mem: None,
        remove_mem: None,
        bound_props: None,
    };

    static MANAGER_REGISTRY_EVENTS: PwRegistryEvents = PwRegistryEvents {
        version: PW_VERSION_REGISTRY_EVENTS,
        global: Some(on_manager_registry_global),
        global_remove: Some(on_manager_registry_remove),
    };

    /// Persistent privileged PipeWire manager connection (`/run/pipewire/pipewire-0-manager`)
    /// for sub-millisecond node parameter / device profile / null-sink operations.
    pub struct PwManager {
        lib: &'static PwLib,
        thread_loop: *mut c_void,
        context: *mut c_void,
        core: *mut c_void,
        registry: *mut c_void,
        _core_listener: Box<SpaHook>,
        _reg_listener: Box<SpaHook>,
        state: Box<ManagerCallbackState>,
    }

    unsafe impl Send for PwManager {}

    impl PwManager {
        pub fn connect(app_name: &str) -> Result<Self, String> {
            let lib = load_lib()?;
            let remote = if manager_socket_ready() && gizlet_base::users::is_root() {
                PIPEWIRE_MANAGER_SOCKET
            } else {
                PIPEWIRE_SOCKET
            };
            unsafe {
                let loop_name = CString::new(app_name).unwrap_or_else(|_| CString::new("gizlet-pw").unwrap());
                let thread_loop = (lib.pw_thread_loop_new)(loop_name.as_ptr(), std::ptr::null());
                if thread_loop.is_null() {
                    return Err("pw_thread_loop_new failed".into());
                }
                let pw_loop = (lib.pw_thread_loop_get_loop)(thread_loop);
                let context = (lib.pw_context_new)(pw_loop, std::ptr::null_mut(), 0);
                if context.is_null() {
                    (lib.pw_thread_loop_destroy)(thread_loop);
                    return Err("pw_context_new failed".into());
                }
                let props = match make_props(
                    lib,
                    &[
                        ("remote.name", remote),
                        ("application.name", app_name),
                    ],
                ) {
                    Ok(p) => p,
                    Err(e) => {
                        (lib.pw_context_destroy)(context);
                        (lib.pw_thread_loop_destroy)(thread_loop);
                        return Err(e);
                    }
                };
                // pw_context_connect takes ownership of props.
                let core = (lib.pw_context_connect)(context, props, 0);
                if core.is_null() {
                    (lib.pw_context_destroy)(context);
                    (lib.pw_thread_loop_destroy)(thread_loop);
                    return Err(format!("pw_context_connect({remote}) failed"));
                }

                let mut state = Box::new(ManagerCallbackState {
                    lib,
                    thread_loop,
                    pending_seq: 0,
                    sync_done: false,
                    disconnected: false,
                    nodes: HashMap::new(),
                    devices: HashMap::new(),
                });
                let mut core_listener = Box::new(SpaHook::default());
                let mut reg_listener = Box::new(SpaHook::default());
                let state_ptr = (&mut *state as *mut ManagerCallbackState).cast::<c_void>();

                let rc = pw_core_add_listener(
                    core,
                    &mut *core_listener,
                    &MANAGER_CORE_EVENTS,
                    state_ptr,
                );
                if rc < 0 {
                    (lib.pw_core_disconnect)(core);
                    (lib.pw_context_destroy)(context);
                    (lib.pw_thread_loop_destroy)(thread_loop);
                    return Err(format!("pw_core_add_listener failed ({rc})"));
                }
                let registry = pw_core_get_registry(core, PW_VERSION_REGISTRY, 0);
                if registry.is_null() {
                    (lib.pw_core_disconnect)(core);
                    (lib.pw_context_destroy)(context);
                    (lib.pw_thread_loop_destroy)(thread_loop);
                    return Err("pw_core_get_registry failed".into());
                }
                let rc = pw_registry_add_listener(
                    registry,
                    &mut *reg_listener,
                    &MANAGER_REGISTRY_EVENTS,
                    state_ptr,
                );
                if rc < 0 {
                    (lib.pw_proxy_destroy)(registry);
                    (lib.pw_core_disconnect)(core);
                    (lib.pw_context_destroy)(context);
                    (lib.pw_thread_loop_destroy)(thread_loop);
                    return Err(format!("pw_registry_add_listener failed ({rc})"));
                }

                if (lib.pw_thread_loop_start)(thread_loop) < 0 {
                    (lib.pw_proxy_destroy)(registry);
                    (lib.pw_core_disconnect)(core);
                    (lib.pw_context_destroy)(context);
                    (lib.pw_thread_loop_destroy)(thread_loop);
                    return Err("pw_thread_loop_start failed".into());
                }

                let mut mgr = Self {
                    lib,
                    thread_loop,
                    context,
                    core,
                    registry,
                    _core_listener: core_listener,
                    _reg_listener: reg_listener,
                    state,
                };
                mgr.sync()?;
                Ok(mgr)
            }
        }

        pub fn is_disconnected(&self) -> bool {
            unsafe {
                (self.lib.pw_thread_loop_lock)(self.thread_loop);
                let d = self.state.disconnected;
                (self.lib.pw_thread_loop_unlock)(self.thread_loop);
                d
            }
        }

        fn sync_locked(&mut self) -> Result<(), String> {
            if self.state.disconnected {
                return Err("pipewire disconnected".into());
            }
            unsafe {
                self.state.sync_done = false;
                let seq = pw_core_sync(self.core, PW_ID_CORE, self.state.pending_seq);
                if seq < 0 {
                    return Err(format!("pw_core_sync failed ({seq})"));
                }
                self.state.pending_seq = seq;
                let deadline = Instant::now() + Duration::from_secs(2);
                while !self.state.sync_done && !self.state.disconnected {
                    if Instant::now() >= deadline {
                        return Err("pipewire sync timed out".into());
                    }
                    let rc = (self.lib.pw_thread_loop_timed_wait)(self.thread_loop, 1);
                    if rc < 0 && rc != -libc::ETIMEDOUT {
                        return Err(format!("pw_thread_loop_timed_wait failed ({rc})"));
                    }
                }
                if self.state.disconnected {
                    return Err("pipewire disconnected during sync".into());
                }
            }
            Ok(())
        }

        pub fn sync(&mut self) -> Result<(), String> {
            unsafe {
                (self.lib.pw_thread_loop_lock)(self.thread_loop);
                let res = self.sync_locked();
                (self.lib.pw_thread_loop_unlock)(self.thread_loop);
                res
            }
        }

        pub fn find_node_id(&self, node_name: &str) -> Option<u32> {
            unsafe {
                (self.lib.pw_thread_loop_lock)(self.thread_loop);
                let id = self
                    .state
                    .nodes
                    .iter()
                    .find(|(_, n)| n.name == node_name)
                    .map(|(id, _)| *id);
                (self.lib.pw_thread_loop_unlock)(self.thread_loop);
                id
            }
        }

        pub fn has_onboard_boost(&self) -> bool {
            self.find_node_id(ONBOARD_SINK_NAME).is_some()
        }

        pub fn onboard_nodes(&self) -> OnboardNodes {
            OnboardNodes {
                hw_id: self.find_node_id(ONBOARD_HW_SINK_NAME),
                boost_id: self.find_node_id(ONBOARD_SINK_NAME),
            }
        }

        pub fn has_cast_sink(&self) -> bool {
            self.find_node_id(CAST_NULL_SINK_NAME).is_some()
        }

        /// Returns true when any Bluetooth or USB Audio sink is currently registered
        /// in PipeWire (checked in-memory with zero subprocess forks).
        pub fn has_external_sink(&self) -> bool {
            unsafe {
                (self.lib.pw_thread_loop_lock)(self.thread_loop);
                let found = self.state.nodes.values().any(|n| {
                    n.media_class == "Audio/Sink"
                        && (n.name.starts_with("bluez_output.")
                            || n.name.starts_with("alsa_output.usb-"))
                });
                (self.lib.pw_thread_loop_unlock)(self.thread_loop);
                found
            }
        }

        pub fn find_device_id_for_alsa_card(&self, card: u32) -> Option<u32> {
            unsafe {
                (self.lib.pw_thread_loop_lock)(self.thread_loop);
                let id = self
                    .state
                    .devices
                    .iter()
                    .find(|(_, d)| d.alsa_card == Some(card))
                    .map(|(id, _)| *id);
                (self.lib.pw_thread_loop_unlock)(self.thread_loop);
                id
            }
        }

        pub fn set_node_param(&mut self, node_id: u32, param_id: u32, pod_bytes: &[u8]) -> Result<(), String> {
            unsafe {
                (self.lib.pw_thread_loop_lock)(self.thread_loop);
                let res = (|| {
                    if self.state.disconnected {
                        return Err("pipewire disconnected".into());
                    }
                    let proxy = pw_registry_bind(
                        self.registry,
                        node_id,
                        PW_TYPE_INTERFACE_NODE.as_ptr().cast(),
                        PW_VERSION_NODE,
                        0,
                    );
                    if proxy.is_null() {
                        return Err(format!("cannot bind PipeWire node {node_id}"));
                    }
                    let rc = pw_node_set_param(
                        proxy,
                        param_id,
                        0,
                        pod_bytes.as_ptr().cast(),
                    );
                    let sync_res = self.sync_locked();
                    (self.lib.pw_proxy_destroy)(proxy);
                    if rc < 0 {
                        return Err(format!("pw_node_set_param({node_id}) failed ({rc})"));
                    }
                    sync_res
                })();
                (self.lib.pw_thread_loop_unlock)(self.thread_loop);
                res
            }
        }

        pub fn set_device_param(
            &mut self,
            device_id: u32,
            param_id: u32,
            pod_bytes: &[u8],
        ) -> Result<(), String> {
            unsafe {
                (self.lib.pw_thread_loop_lock)(self.thread_loop);
                let res = (|| {
                    if self.state.disconnected {
                        return Err("pipewire disconnected".into());
                    }
                    let proxy = pw_registry_bind(
                        self.registry,
                        device_id,
                        PW_TYPE_INTERFACE_DEVICE.as_ptr().cast(),
                        PW_VERSION_DEVICE,
                        0,
                    );
                    if proxy.is_null() {
                        return Err(format!("cannot bind PipeWire device {device_id}"));
                    }
                    let rc = pw_device_set_param(
                        proxy,
                        param_id,
                        0,
                        pod_bytes.as_ptr().cast(),
                    );
                    let sync_res = self.sync_locked();
                    (self.lib.pw_proxy_destroy)(proxy);
                    if rc < 0 {
                        return Err(format!(
                            "pw_device_set_param({device_id}, {param_id}) failed ({rc})"
                        ));
                    }
                    sync_res
                })();
                (self.lib.pw_thread_loop_unlock)(self.thread_loop);
                res
            }
        }

        pub fn set_device_profile(&mut self, device_id: u32, profile_index: i32) -> Result<(), String> {
            let pod_bytes = pod::build_profile_index(profile_index);
            self.set_device_param(device_id, pod::SPA_PARAM_PROFILE, &pod_bytes)
        }

        /// Sets linear `channelVolumes` (`0.0..=1.0`), `mute`, and `save` via
        /// `SPA_PARAM_Route` on a PipeWire Device, matching WirePlumber's mixer
        /// API so BlueZ AVRCP absolute volume and `state-routes.lua` persistence
        /// stay in sync across reconnects and suspends.
        pub fn set_device_route_volume_mute(
            &mut self,
            target: RouteTarget,
            channels: usize,
            linear_vol: f32,
            mute: bool,
            save: bool,
        ) -> Result<(), String> {
            let ch = channels.clamp(1, 8);
            let vols = vec![linear_vol.clamp(0.0, 1.5); ch];
            let pod_bytes = pod::build_route_volume_mute(
                target.route_index,
                target.route_device,
                &vols,
                Some(mute),
                save,
            );
            self.set_device_param(target.device_id, pod::SPA_PARAM_ROUTE, &pod_bytes)
        }

        /// Sets linear `channelVolumes` (`0.0..=1.0`) and `mute` on `node_id`.
        pub fn set_node_volume_mute(
            &mut self,
            node_id: u32,
            channels: usize,
            linear_vol: f32,
            mute: bool,
        ) -> Result<(), String> {
            let ch = channels.clamp(1, 8);
            let vols = vec![linear_vol.clamp(0.0, 1.5); ch];
            let pod_bytes = pod::build_props_volume_mute(&vols, Some(mute));
            self.set_node_param(node_id, pod::SPA_PARAM_PROPS, &pod_bytes)
        }

        /// Sets volume and mute for `sink`, preferring Device `SPA_PARAM_Route`
        /// (`save = true`) when the sink is backed by a PipeWire Device route
        /// (Bluetooth A2DP / USB Audio) and falling back to Node `SPA_PARAM_Props`.
        pub fn set_sink_volume_mute(
            &mut self,
            sink: &SinkInfo,
            linear_vol: f32,
            mute: bool,
        ) -> Result<(), String> {
            if let Some(route) = sink.route_target() {
                if self
                    .set_device_route_volume_mute(route, sink.channels, linear_vol, mute, true)
                    .is_ok()
                {
                    return Ok(());
                }
            }
            self.set_node_volume_mute(sink.id, sink.channels, linear_vol, mute)
        }

        /// Sets `gizlet_boost:gain_db` on `gizlet_onboard_sink` (no-op error if absent).
        pub fn set_onboard_boost_gain_db(&mut self, gain_db: f32) -> Result<(), String> {
            let Some(id) = self.find_node_id(ONBOARD_SINK_NAME) else {
                return Err(format!("{ONBOARD_SINK_NAME} node not found"));
            };
            let max_db = super::probe_boost_max_db();
            let clamped = if gain_db.is_finite() {
                gain_db.clamp(super::BOOST_MIN_DB, max_db)
            } else {
                0.0
            };
            let pod_bytes = pod::build_props_boost_gain_db(clamped);
            self.set_node_param(id, pod::SPA_PARAM_PROPS, &pod_bytes)
        }

        /// Sets `gizlet_boost:hpf_hz` on `gizlet_onboard_sink` (`200.0` for small
        /// onboard speakers, `0.0` bypass for headphones and Cast).
        pub fn set_onboard_boost_hpf_hz(&mut self, hz: f32) -> Result<(), String> {
            let Some(id) = self.find_node_id(ONBOARD_SINK_NAME) else {
                return Err(format!("{ONBOARD_SINK_NAME} node not found"));
            };
            let clamped = if hz.is_finite() {
                hz.clamp(0.0, super::BOOST_HPF_MAX_HZ)
            } else {
                0.0
            };
            let pod_bytes = pod::build_props_boost_hpf_hz(clamped);
            self.set_node_param(id, pod::SPA_PARAM_PROPS, &pod_bytes)
        }

        /// Pins the onboard hardware ALSA Device route (`alsa_card.platform-*`)
        /// to digital unity (`1.0`, `save = true`) so WirePlumber's default
        /// `0.216` route volume never re-attenuates `gizlet_hw_onboard` after
        /// suspend/resume or service restart.
        pub fn ensure_onboard_route_unity(&mut self) {
            if let Ok(snap) = query_graph() {
                if let Some(hw) = snap.onboard_hw_sink() {
                    if let Some(route) = hw.route_target() {
                        let _ = self.set_device_route_volume_mute(
                            route,
                            hw.channels,
                            1.0,
                            false,
                            true,
                        );
                    }
                }
            }
        }

        /// Keeps `gizlet_hw_onboard` and `gizlet_onboard_sink` at digital unity (`1.0`)
        /// so WirePlumber's default route volume never double-attenuates behind the
        /// calibrated ALSA hardware mixer. Returns the node IDs on which unity was
        /// successfully applied.
        pub fn ensure_onboard_unity(&mut self, mute_onboard_sink: bool) -> OnboardNodes {
            let mut applied = OnboardNodes::default();
            if let Some(hw_id) = self.find_node_id(ONBOARD_HW_SINK_NAME) {
                if self.set_node_volume_mute(hw_id, 2, 1.0, false).is_ok() {
                    applied.hw_id = Some(hw_id);
                }
            }
            if let Some(sink_id) = self.find_node_id(ONBOARD_SINK_NAME) {
                if self
                    .set_node_volume_mute(sink_id, 2, 1.0, mute_onboard_sink)
                    .is_ok()
                {
                    applied.boost_id = Some(sink_id);
                }
            }
            applied
        }
    }

    impl Drop for PwManager {
        fn drop(&mut self) {
            unsafe {
                (self.lib.pw_thread_loop_stop)(self.thread_loop);
                (self.lib.pw_proxy_destroy)(self.registry);
                (self.lib.pw_core_disconnect)(self.core);
                (self.lib.pw_context_destroy)(self.context);
                (self.lib.pw_thread_loop_destroy)(self.thread_loop);
            }
        }
    }

    /// RAII guard that suspends PipeWire's onboard ALSA card (profile `off`) so
    /// direct `hw:0,0` hardware diagnostics (`AudioDiagSession`) never hit `EBUSY`,
    /// restoring the original profile index on `Drop`.
    #[derive(Debug)]
    pub struct OnboardDeviceSuspendGuard {
        device_id: u32,
        restore_profile: i32,
    }

    impl OnboardDeviceSuspendGuard {
        pub fn suspend_card(card: u32) -> Option<Self> {
            let snap = query_graph().ok()?;
            let dev = snap.device_for_alsa_card(card)?;
            let off_idx = dev.off_profile_index.unwrap_or(0);
            let prev_idx = dev.active_profile_index?;
            if prev_idx == off_idx {
                return None;
            }
            let mut mgr = PwManager::connect("gizlet-diag-suspend").ok()?;
            mgr.set_device_profile(dev.id, off_idx).ok()?;
            Some(Self {
                device_id: dev.id,
                restore_profile: prev_idx,
            })
        }
    }

    impl Drop for OnboardDeviceSuspendGuard {
        fn drop(&mut self) {
            if let Ok(mut mgr) = PwManager::connect("gizlet-diag-restore") {
                let _ = mgr.set_device_profile(self.device_id, self.restore_profile);
            }
        }
    }

    /// Owns a dynamically created PipeWire `support.null-audio-sink` node (e.g.
    /// `gizlet_cast_sink` for `CastAudioMode::TvOnly`). Dropping this guard (or
    /// process exit/crash) destroys the node immediately so WirePlumber moves
    /// all running streams back to their previous output seamlessly.
    pub struct PwNullSink {
        mgr: PwManager,
        proxy: *mut c_void,
    }

    unsafe impl Send for PwNullSink {}

    impl PwNullSink {
        pub fn create(name: &str, description: &str, priority_session: i32) -> Result<Self, String> {
            let mut mgr = PwManager::connect("gizlet-cast-sink")?;
            let prio_s = priority_session.to_string();
            let proxy = unsafe {
                let props = make_props(
                    mgr.lib,
                    &[
                        ("factory.name", "support.null-audio-sink"),
                        ("node.name", name),
                        ("node.description", description),
                        ("media.class", "Audio/Sink"),
                        ("audio.channels", "2"),
                        ("audio.position", "[ FL FR ]"),
                        ("priority.session", &prio_s),
                        ("object.linger", "false"),
                    ],
                )?;
                let factory = CString::new("adapter").unwrap();
                (mgr.lib.pw_thread_loop_lock)(mgr.thread_loop);
                let proxy = pw_core_create_object(
                    mgr.core,
                    factory.as_ptr(),
                    PW_TYPE_INTERFACE_NODE.as_ptr().cast(),
                    PW_VERSION_NODE,
                    props.cast::<SpaDict>(),
                    0,
                );
                let sync_res = if !proxy.is_null() {
                    mgr.sync_locked()
                } else {
                    Err("pw_core_create_object(adapter) failed".into())
                };
                (mgr.lib.pw_thread_loop_unlock)(mgr.thread_loop);
                (mgr.lib.pw_properties_free)(props);
                if let Err(e) = sync_res {
                    if !proxy.is_null() {
                        (mgr.lib.pw_thread_loop_lock)(mgr.thread_loop);
                        (mgr.lib.pw_proxy_destroy)(proxy);
                        (mgr.lib.pw_thread_loop_unlock)(mgr.thread_loop);
                    }
                    return Err(e);
                }
                proxy
            };
            Ok(Self { mgr, proxy })
        }
    }

    impl Drop for PwNullSink {
        fn drop(&mut self) {
            unsafe {
                (self.mgr.lib.pw_thread_loop_lock)(self.mgr.thread_loop);
                if !self.proxy.is_null() {
                    (self.mgr.lib.pw_proxy_destroy)(self.proxy);
                    let _ = self.mgr.sync_locked();
                    self.proxy = std::ptr::null_mut();
                }
                (self.mgr.lib.pw_thread_loop_unlock)(self.mgr.thread_loop);
            }
        }
    }

    struct CaptureRing {
        bytes: VecDeque<u8>,
        max_bytes: usize,
        closed: bool,
    }

    struct CaptureCallbackState {
        lib: &'static PwLib,
        stream: *mut c_void,
        ring: Arc<(Mutex<CaptureRing>, Condvar)>,
    }

    unsafe extern "C" fn on_capture_process(data: *mut c_void) {
        if data.is_null() {
            return;
        }
        let st = &*(data as *const CaptureCallbackState);
        if st.stream.is_null() {
            return;
        }
        let pw_buf = (st.lib.pw_stream_dequeue_buffer)(st.stream);
        if pw_buf.is_null() {
            return;
        }
        let spa_buf = (*pw_buf).buffer;
        if !spa_buf.is_null() && (*spa_buf).n_datas > 0 && !(*spa_buf).datas.is_null() {
            let d = &*(*spa_buf).datas;
            if !d.data.is_null() && !d.chunk.is_null() {
                let chunk = &*d.chunk;
                let offset = chunk.offset as usize;
                let size = chunk.size as usize;
                let maxsize = d.maxsize as usize;
                if size > 0 && offset <= maxsize {
                    let avail = size.min(maxsize - offset);
                    let slice = std::slice::from_raw_parts(
                        (d.data as *const u8).add(offset),
                        avail,
                    );
                    let (lock, cv) = &*st.ring;
                    if let Ok(mut ring) = lock.lock() {
                        if ring.bytes.len() + slice.len() > ring.max_bytes {
                            let overflow = (ring.bytes.len() + slice.len()) - ring.max_bytes;
                            // Keep 4-byte stereo S16LE frame alignment when trimming excess lag.
                            let drop_n = ((overflow + 3) & !3).min(ring.bytes.len());
                            ring.bytes.drain(..drop_n);
                        }
                        ring.bytes.extend(slice);
                        cv.notify_one();
                    }
                }
            }
        }
        (st.lib.pw_stream_queue_buffer)(st.stream, pw_buf);
    }

    unsafe extern "C" fn on_capture_state_changed(
        data: *mut c_void,
        _old: c_int,
        state: c_int,
        _err: *const c_char,
    ) {
        if data.is_null() {
            return;
        }
        // PW_STREAM_STATE_ERROR = -1
        if state == -1 {
            let st = &*(data as *const CaptureCallbackState);
            let (lock, cv) = &*st.ring;
            if let Ok(mut ring) = lock.lock() {
                ring.closed = true;
                cv.notify_all();
            }
        }
    }

    static CAPTURE_STREAM_EVENTS: PwStreamEvents = PwStreamEvents {
        version: PW_VERSION_STREAM_EVENTS,
        destroy: None,
        state_changed: Some(on_capture_state_changed),
        control_info: None,
        io_changed: None,
        param_changed: None,
        add_buffer: None,
        remove_buffer: None,
        process: Some(on_capture_process),
        drained: None,
        command: None,
        trigger_done: None,
    };

    /// PipeWire sink-monitor capture stream (`44100 Hz`, stereo `S16_LE`) for
    /// AirPlay screen casting.
    pub struct PwCaptureStream {
        lib: &'static PwLib,
        thread_loop: *mut c_void,
        context: *mut c_void,
        core: *mut c_void,
        stream: *mut c_void,
        _listener: Box<SpaHook>,
        _cb_state: Box<CaptureCallbackState>,
        ring: Arc<(Mutex<CaptureRing>, Condvar)>,
    }

    unsafe impl Send for PwCaptureStream {}

    impl PwCaptureStream {
        pub fn open(target_sink: Option<&str>) -> Result<Self, String> {
            let lib = load_lib()?;
            let remote = if manager_socket_ready() && gizlet_base::users::is_root() {
                PIPEWIRE_MANAGER_SOCKET
            } else {
                PIPEWIRE_SOCKET
            };
            let ring = Arc::new((
                Mutex::new(CaptureRing {
                    bytes: VecDeque::with_capacity(44_100 * 4 / 4),
                    // Cap buffer at ~250 ms so cast audio stays lip-synced.
                    max_bytes: 44_100 * 4 / 4,
                    closed: false,
                }),
                Condvar::new(),
            ));

            unsafe {
                let loop_name = CString::new("gizlet-cast-cap").unwrap();
                let thread_loop = (lib.pw_thread_loop_new)(loop_name.as_ptr(), std::ptr::null());
                if thread_loop.is_null() {
                    return Err("pw_thread_loop_new failed".into());
                }
                let pw_loop = (lib.pw_thread_loop_get_loop)(thread_loop);
                let context = (lib.pw_context_new)(pw_loop, std::ptr::null_mut(), 0);
                if context.is_null() {
                    (lib.pw_thread_loop_destroy)(thread_loop);
                    return Err("pw_context_new failed".into());
                }
                let ctx_props = make_props(
                    lib,
                    &[
                        ("remote.name", remote),
                        ("application.name", "gizlet-castd"),
                    ],
                );
                let ctx_props = match ctx_props {
                    Ok(p) => p,
                    Err(e) => {
                        (lib.pw_context_destroy)(context);
                        (lib.pw_thread_loop_destroy)(thread_loop);
                        return Err(e);
                    }
                };
                let core = (lib.pw_context_connect)(context, ctx_props, 0);
                if core.is_null() {
                    (lib.pw_context_destroy)(context);
                    (lib.pw_thread_loop_destroy)(thread_loop);
                    return Err(format!("pw_context_connect({remote}) failed"));
                }

                let mut stream_pairs: Vec<(&str, &str)> = vec![
                    ("media.type", "Audio"),
                    ("media.category", "Capture"),
                    ("media.role", "Screen"),
                    ("stream.capture.sink", "true"),
                    ("node.name", "gizlet_cast_capture"),
                    ("node.latency", "352/44100"),
                ];
                if let Some(target) = target_sink {
                    stream_pairs.push(("target.object", target));
                }
                let stream_props = match make_props(lib, &stream_pairs) {
                    Ok(p) => p,
                    Err(e) => {
                        (lib.pw_core_disconnect)(core);
                        (lib.pw_context_destroy)(context);
                        (lib.pw_thread_loop_destroy)(thread_loop);
                        return Err(e);
                    }
                };
                let sname = CString::new("gizlet-cast-capture").unwrap();
                let stream = (lib.pw_stream_new)(core, sname.as_ptr(), stream_props);
                if stream.is_null() {
                    (lib.pw_core_disconnect)(core);
                    (lib.pw_context_destroy)(context);
                    (lib.pw_thread_loop_destroy)(thread_loop);
                    return Err("pw_stream_new(capture) failed".into());
                }

                let mut cb_state = Box::new(CaptureCallbackState {
                    lib,
                    stream,
                    ring: Arc::clone(&ring),
                });
                let mut listener = Box::new(SpaHook::default());
                let cb_ptr = (&mut *cb_state as *mut CaptureCallbackState).cast::<c_void>();
                (lib.pw_stream_add_listener)(
                    stream,
                    &mut *listener,
                    &CAPTURE_STREAM_EVENTS,
                    cb_ptr,
                );

                let fmt_pod = pod::build_audio_raw_format(44_100, 2, true);
                let fmt_ptr: *const c_void = fmt_pod.as_ptr().cast();
                let rc = (lib.pw_stream_connect)(
                    stream,
                    SPA_DIRECTION_INPUT,
                    PW_ID_ANY,
                    PW_STREAM_FLAG_AUTOCONNECT | PW_STREAM_FLAG_MAP_BUFFERS,
                    &fmt_ptr,
                    1,
                );
                if rc < 0 {
                    (lib.pw_stream_destroy)(stream);
                    (lib.pw_core_disconnect)(core);
                    (lib.pw_context_destroy)(context);
                    (lib.pw_thread_loop_destroy)(thread_loop);
                    return Err(format!("pw_stream_connect(capture) failed ({rc})"));
                }

                if (lib.pw_thread_loop_start)(thread_loop) < 0 {
                    (lib.pw_stream_disconnect)(stream);
                    (lib.pw_stream_destroy)(stream);
                    (lib.pw_core_disconnect)(core);
                    (lib.pw_context_destroy)(context);
                    (lib.pw_thread_loop_destroy)(thread_loop);
                    return Err("pw_thread_loop_start(capture) failed".into());
                }

                Ok(Self {
                    lib,
                    thread_loop,
                    context,
                    core,
                    stream,
                    _listener: listener,
                    _cb_state: cb_state,
                    ring,
                })
            }
        }

        /// Reads up to `frames` stereo S16LE frames into `buf` (`buf.len() >= frames * 4`),
        /// waking within ~40 ms whenever `stop` is raised or the monitor is idle.
        pub fn read_frames(
            &mut self,
            buf: &mut [u8],
            frames: usize,
            stop: &AtomicBool,
        ) -> Result<usize, i32> {
            let want_bytes = frames * 4;
            let (lock, cv) = &*self.ring;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            let deadline = Instant::now() + Duration::from_millis(40);
            while guard.bytes.len() < want_bytes && !guard.closed && !stop.load(Ordering::Relaxed) {
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    return Ok(0);
                }
                let (next_g, _) = cv
                    .wait_timeout(guard, rem)
                    .unwrap_or_else(|e| e.into_inner());
                guard = next_g;
            }
            if guard.closed {
                return Err(-libc::EPIPE);
            }
            if guard.bytes.len() < want_bytes {
                return Ok(0);
            }
            for slot in &mut buf[..want_bytes] {
                *slot = guard.bytes.pop_front().unwrap_or(0);
            }
            Ok(frames)
        }
    }

    impl Drop for PwCaptureStream {
        fn drop(&mut self) {
            unsafe {
                (self.lib.pw_thread_loop_stop)(self.thread_loop);
                (self.lib.pw_stream_disconnect)(self.stream);
                (self.lib.pw_stream_destroy)(self.stream);
                (self.lib.pw_core_disconnect)(self.core);
                (self.lib.pw_context_destroy)(self.context);
                (self.lib.pw_thread_loop_destroy)(self.thread_loop);
            }
        }
    }

    /// Callback contract for a PipeWire virtual audio source (`16000 Hz`, mono `S16_LE`).
    pub type SourcePullFn = Box<dyn FnMut(&mut [i16]) + Send>;

    struct SourceCallbackState {
        lib: &'static PwLib,
        stream: *mut c_void,
        pull: Mutex<SourcePullFn>,
    }

    unsafe extern "C" fn on_source_process(data: *mut c_void) {
        if data.is_null() {
            return;
        }
        let st = &*(data as *const SourceCallbackState);
        if st.stream.is_null() {
            return;
        }
        let pw_buf = (st.lib.pw_stream_dequeue_buffer)(st.stream);
        if pw_buf.is_null() {
            return;
        }
        let spa_buf = (*pw_buf).buffer;
        if !spa_buf.is_null() && (*spa_buf).n_datas > 0 && !(*spa_buf).datas.is_null() {
            let d = &mut *(*spa_buf).datas;
            if !d.data.is_null() && !d.chunk.is_null() {
                let stride = 2usize; // 1 ch * 2 bytes (S16_LE)
                let max_frames = (d.maxsize as usize) / stride;
                let requested = (*pw_buf).requested as usize;
                let frames = if requested > 0 {
                    requested.min(max_frames)
                } else {
                    256usize.min(max_frames)
                };
                if frames > 0 {
                    let out = std::slice::from_raw_parts_mut(d.data as *mut i16, frames);
                    if let Ok(mut pull) = st.pull.lock() {
                        pull(out);
                    } else {
                        out.fill(0);
                    }
                    let chunk = &mut *d.chunk;
                    chunk.offset = 0;
                    chunk.size = (frames * stride) as u32;
                    chunk.stride = stride as i32;
                }
            }
        }
        (st.lib.pw_stream_queue_buffer)(st.stream, pw_buf);
    }

    static SOURCE_STREAM_EVENTS: PwStreamEvents = PwStreamEvents {
        version: PW_VERSION_STREAM_EVENTS,
        destroy: None,
        state_changed: None,
        control_info: None,
        io_changed: None,
        param_changed: None,
        add_buffer: None,
        remove_buffer: None,
        process: Some(on_source_process),
        drained: None,
        command: None,
        trigger_done: None,
    };

    /// PipeWire virtual `Audio/Source` node (`gizlet_atvv_mic`, `16000 Hz` mono
    /// `S16_LE`, `priority.session = 3000`). Automatically disappears from the
    /// PipeWire graph on `Drop` or process termination.
    pub struct PwVirtualSource {
        lib: &'static PwLib,
        thread_loop: *mut c_void,
        context: *mut c_void,
        core: *mut c_void,
        stream: *mut c_void,
        _listener: Box<SpaHook>,
        _cb_state: Box<SourceCallbackState>,
    }

    unsafe impl Send for PwVirtualSource {}

    impl PwVirtualSource {
        pub fn open(
            node_name: &str,
            description: &str,
            sample_rate: u32,
            priority_session: i32,
            pull: SourcePullFn,
        ) -> Result<Self, String> {
            let lib = load_lib()?;
            let remote = if manager_socket_ready() && gizlet_base::users::is_root() {
                PIPEWIRE_MANAGER_SOCKET
            } else {
                PIPEWIRE_SOCKET
            };
            unsafe {
                let loop_name = CString::new("gizlet-bt-mic").unwrap();
                let thread_loop = (lib.pw_thread_loop_new)(loop_name.as_ptr(), std::ptr::null());
                if thread_loop.is_null() {
                    return Err("pw_thread_loop_new failed".into());
                }
                let pw_loop = (lib.pw_thread_loop_get_loop)(thread_loop);
                let context = (lib.pw_context_new)(pw_loop, std::ptr::null_mut(), 0);
                if context.is_null() {
                    (lib.pw_thread_loop_destroy)(thread_loop);
                    return Err("pw_context_new failed".into());
                }
                let ctx_props = match make_props(
                    lib,
                    &[
                        ("remote.name", remote),
                        ("application.name", "gizlet-bt-remote"),
                    ],
                ) {
                    Ok(p) => p,
                    Err(e) => {
                        (lib.pw_context_destroy)(context);
                        (lib.pw_thread_loop_destroy)(thread_loop);
                        return Err(e);
                    }
                };
                let core = (lib.pw_context_connect)(context, ctx_props, 0);
                if core.is_null() {
                    (lib.pw_context_destroy)(context);
                    (lib.pw_thread_loop_destroy)(thread_loop);
                    return Err(format!("pw_context_connect({remote}) failed"));
                }

                let prio_s = priority_session.to_string();
                let rate_s = format!("1/{sample_rate}");
                let latency_s = format!("256/{sample_rate}");
                let stream_props = match make_props(
                    lib,
                    &[
                        ("media.type", "Audio"),
                        ("media.category", "Source"),
                        ("media.class", "Audio/Source"),
                        ("media.role", "Communication"),
                        ("node.name", node_name),
                        ("node.description", description),
                        ("priority.session", &prio_s),
                        ("audio.channels", "1"),
                        ("audio.position", "[ MONO ]"),
                        ("node.rate", &rate_s),
                        ("node.latency", &latency_s),
                    ],
                ) {
                    Ok(p) => p,
                    Err(e) => {
                        (lib.pw_core_disconnect)(core);
                        (lib.pw_context_destroy)(context);
                        (lib.pw_thread_loop_destroy)(thread_loop);
                        return Err(e);
                    }
                };
                let sname = CString::new(description).unwrap_or_else(|_| CString::new(node_name).unwrap());
                let stream = (lib.pw_stream_new)(core, sname.as_ptr(), stream_props);
                if stream.is_null() {
                    (lib.pw_core_disconnect)(core);
                    (lib.pw_context_destroy)(context);
                    (lib.pw_thread_loop_destroy)(thread_loop);
                    return Err("pw_stream_new(source) failed".into());
                }

                let mut cb_state = Box::new(SourceCallbackState {
                    lib,
                    stream,
                    pull: Mutex::new(pull),
                });
                let mut listener = Box::new(SpaHook::default());
                let cb_ptr = (&mut *cb_state as *mut SourceCallbackState).cast::<c_void>();
                (lib.pw_stream_add_listener)(
                    stream,
                    &mut *listener,
                    &SOURCE_STREAM_EVENTS,
                    cb_ptr,
                );

                let fmt_pod = pod::build_audio_raw_format(sample_rate, 1, true);
                let fmt_ptr: *const c_void = fmt_pod.as_ptr().cast();
                let rc = (lib.pw_stream_connect)(
                    stream,
                    SPA_DIRECTION_OUTPUT,
                    PW_ID_ANY,
                    PW_STREAM_FLAG_MAP_BUFFERS,
                    &fmt_ptr,
                    1,
                );
                if rc < 0 {
                    (lib.pw_stream_destroy)(stream);
                    (lib.pw_core_disconnect)(core);
                    (lib.pw_context_destroy)(context);
                    (lib.pw_thread_loop_destroy)(thread_loop);
                    return Err(format!("pw_stream_connect(source) failed ({rc})"));
                }

                if (lib.pw_thread_loop_start)(thread_loop) < 0 {
                    (lib.pw_stream_disconnect)(stream);
                    (lib.pw_stream_destroy)(stream);
                    (lib.pw_core_disconnect)(core);
                    (lib.pw_context_destroy)(context);
                    (lib.pw_thread_loop_destroy)(thread_loop);
                    return Err("pw_thread_loop_start(source) failed".into());
                }

                Ok(Self {
                    lib,
                    thread_loop,
                    context,
                    core,
                    stream,
                    _listener: listener,
                    _cb_state: cb_state,
                })
            }
        }
    }

    impl Drop for PwVirtualSource {
        fn drop(&mut self) {
            unsafe {
                (self.lib.pw_thread_loop_stop)(self.thread_loop);
                (self.lib.pw_stream_disconnect)(self.stream);
                (self.lib.pw_stream_destroy)(self.stream);
                (self.lib.pw_core_disconnect)(self.core);
                (self.lib.pw_context_destroy)(self.context);
                (self.lib.pw_thread_loop_destroy)(self.thread_loop);
            }
        }
    }

    /// Exercises all native `libpipewire-0.3.so.0` SPA interface vtable calls,
    /// SPA POD serialization, filter-chain control updates, virtual null-sink
    /// creation/teardown, virtual source creation/teardown, and monitor capture
    /// stream setup against the live system PipeWire daemon.
    pub fn run_native_selftest() -> Result<(), String> {
        let mut mgr = PwManager::connect("gizlet-pw-selftest")?;
        if !mgr.has_onboard_boost() {
            return Err(format!("{ONBOARD_SINK_NAME} missing from PipeWire registry"));
        }

        // Verify SPA vtable `pw_node_set_param` + `gizlet_boost:gain_db` POD round-trip.
        let wait_boost_gain = |expected: f32| -> Result<(), String> {
            let mut last = None;
            for _ in 0..20 {
                if let Ok(snap) = query_graph() {
                    if let Some(g) = snap.onboard_boost_sink().and_then(|s| s.boost_gain_db) {
                        last = Some(g);
                        if (g - expected).abs() <= 0.05 {
                            return Ok(());
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(format!(
                "expected gizlet_boost:gain_db {expected} dB, got {last:?}"
            ))
        };
        mgr.set_onboard_boost_gain_db(4.0)?;
        wait_boost_gain(4.0)?;
        mgr.set_onboard_boost_gain_db(0.0)?;
        wait_boost_gain(0.0)?;

        // Verify `gizlet_boost:hpf_hz` POD round-trip when the updated LADSPA plugin is installed.
        if query_graph()
            .ok()
            .and_then(|g| g.onboard_boost_sink()?.boost_hpf_hz)
            .is_some()
        {
            let wait_hpf = |expected: f32| -> Result<(), String> {
                let mut last = None;
                for _ in 0..20 {
                    if let Ok(snap) = query_graph() {
                        if let Some(h) = snap.onboard_boost_sink().and_then(|s| s.boost_hpf_hz) {
                            last = Some(h);
                            if (h - expected).abs() <= 0.5 {
                                return Ok(());
                            }
                        }
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(format!(
                    "expected gizlet_boost:hpf_hz {expected} Hz, got {last:?}"
                ))
            };
            mgr.set_onboard_boost_hpf_hz(SPEAKER_HPF_HZ)?;
            wait_hpf(SPEAKER_HPF_HZ)?;
            mgr.set_onboard_boost_hpf_hz(HPF_BYPASS_HZ)?;
            wait_hpf(HPF_BYPASS_HZ)?;
        }

        // Verify SPA vtable `pw_core_create_object` + Drop cleanup for `PwNullSink`.
        {
            let _cast = PwNullSink::create(CAST_NULL_SINK_NAME, "Gizlet Cast Selftest", 2000)?;
            let mut seen = false;
            for _ in 0..20 {
                mgr.sync()?;
                if mgr.has_cast_sink() {
                    seen = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            if !seen {
                return Err("PwNullSink did not appear in PipeWire registry".into());
            }
        }
        let mut gone = false;
        for _ in 0..20 {
            mgr.sync()?;
            if !mgr.has_cast_sink() {
                gone = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if !gone {
            return Err("PwNullSink remained in PipeWire registry after Drop".into());
        }

        // Verify `PwVirtualSource` stream creation, registration, and Drop cleanup.
        {
            let _mic = PwVirtualSource::open(
                ATVV_MIC_SOURCE_NAME,
                "Gizlet Voice Selftest",
                16_000,
                3000,
                Box::new(|buf| buf.fill(0)),
            )?;
            let mut seen = false;
            for _ in 0..20 {
                if query_graph()
                    .ok()
                    .and_then(|g| g.active_atvv_mic().map(|_| ()))
                    .is_some()
                {
                    seen = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            if !seen {
                return Err("PwVirtualSource did not appear in PipeWire graph".into());
            }
        }
        let mut mic_gone = false;
        for _ in 0..20 {
            if query_graph()
                .ok()
                .map(|g| g.active_atvv_mic().is_none())
                .unwrap_or(false)
            {
                mic_gone = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if !mic_gone {
            return Err("PwVirtualSource remained in PipeWire graph after Drop".into());
        }

        // Verify `PwCaptureStream` connects and tears down cleanly.
        {
            let _cap = PwCaptureStream::open(Some(ONBOARD_SINK_NAME))?;
            mgr.sync()?;
        }

        Ok(())
    }

    #[cfg(test)]
    mod vtable_tests {
        use super::*;
        use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};

        struct FakeObj {
            magic: usize,
            sync_calls: AtomicI32,
            param_calls: AtomicUsize,
        }

        unsafe extern "C" fn fake_core_sync(obj: *mut c_void, id: u32, seq: c_int) -> c_int {
            let f = &*(obj as *const FakeObj);
            assert_eq!(f.magic, 0xCAFE_BABE);
            assert_eq!(id, PW_ID_CORE);
            f.sync_calls.fetch_add(1, Ordering::SeqCst);
            seq + 100
        }

        unsafe extern "C" fn fake_get_registry(
            obj: *mut c_void,
            version: u32,
            user_data_size: usize,
        ) -> *mut c_void {
            let f = &*(obj as *const FakeObj);
            assert_eq!(f.magic, 0xCAFE_BABE);
            assert_eq!(version, PW_VERSION_REGISTRY);
            assert_eq!(user_data_size, 0);
            obj
        }

        unsafe extern "C" fn fake_node_set_param(
            obj: *mut c_void,
            id: u32,
            flags: u32,
            param: *const c_void,
        ) -> c_int {
            let f = &*(obj as *const FakeObj);
            assert_eq!(f.magic, 0xCAFE_BABE);
            assert_eq!(id, pod::SPA_PARAM_PROPS);
            assert_eq!(flags, 0);
            assert!(!param.is_null());
            f.param_calls.fetch_add(1, Ordering::SeqCst);
            0
        }

        #[test]
        fn spa_vtable_dispatch_invokes_cb_data_and_guards_nulls() {
            let mut fake = FakeObj {
                magic: 0xCAFE_BABE,
                sync_calls: AtomicI32::new(0),
                param_calls: AtomicUsize::new(0),
            };
            let core_methods = PwCoreMethods {
                version: 0,
                add_listener: None,
                hello: None,
                sync: Some(fake_core_sync),
                pong: None,
                error: None,
                get_registry: Some(fake_get_registry),
                create_object: None,
                destroy: None,
            };
            let mut core_iface = SpaInterface {
                type_: std::ptr::null(),
                version: 4,
                cb: SpaCallbacks {
                    funcs: (&core_methods as *const PwCoreMethods).cast(),
                    data: (&mut fake as *mut FakeObj).cast(),
                },
            };
            let node_methods = PwNodeMethods {
                version: 0,
                add_listener: None,
                subscribe_params: None,
                enum_params: None,
                set_param: Some(fake_node_set_param),
                send_command: None,
            };
            let mut node_iface = SpaInterface {
                type_: std::ptr::null(),
                version: 3,
                cb: SpaCallbacks {
                    funcs: (&node_methods as *const PwNodeMethods).cast(),
                    data: (&mut fake as *mut FakeObj).cast(),
                },
            };
            unsafe {
                let core_ptr = (&mut core_iface as *mut SpaInterface).cast::<c_void>();
                assert_eq!(pw_core_sync(core_ptr, PW_ID_CORE, 7), 107);
                assert_eq!(fake.sync_calls.load(Ordering::SeqCst), 1);
                assert_eq!(
                    pw_core_get_registry(core_ptr, PW_VERSION_REGISTRY, 0),
                    (&mut fake as *mut FakeObj).cast()
                );
                assert_eq!(
                    pw_core_add_listener(
                        core_ptr,
                        std::ptr::null_mut(),
                        std::ptr::null(),
                        std::ptr::null_mut()
                    ),
                    -libc::ENOTSUP
                );
                assert_eq!(pw_core_sync(std::ptr::null_mut(), 0, 0), -libc::EINVAL);

                let node_ptr = (&mut node_iface as *mut SpaInterface).cast::<c_void>();
                let pod = pod::build_props_boost_gain_db(4.0);
                assert_eq!(
                    pw_node_set_param(node_ptr, pod::SPA_PARAM_PROPS, 0, pod.as_ptr().cast()),
                    0
                );
                assert_eq!(fake.param_calls.load(Ordering::SeqCst), 1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spa_pods_match_pipewire_1_4_reference_bytes() {
        // Exact byte vectors generated from Debian Trixie libspa-0.2-dev (PipeWire 1.4.2).
        let expected_vol_mute: [u8; 72] = [
            0x40, 0x00, 0x00, 0x00, 0x0f, 0x00, 0x00, 0x00, 0x02, 0x00, 0x04, 0x00, 0x02, 0x00,
            0x00, 0x00, 0x08, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00,
            0x0d, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x3f, 0x00, 0x00, 0x00, 0x3f, 0x04, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x04, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00,
        ];
        assert_eq!(
            pod::build_props_volume_mute(&[0.5, 0.5], Some(false)),
            expected_vol_mute
        );

        let expected_boost_4db: [u8; 80] = [
            0x48, 0x00, 0x00, 0x00, 0x0f, 0x00, 0x00, 0x00, 0x02, 0x00, 0x04, 0x00, 0x02, 0x00,
            0x00, 0x00, 0x01, 0x00, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x30, 0x00, 0x00, 0x00,
            0x0e, 0x00, 0x00, 0x00, 0x15, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0x67, 0x69,
            0x7a, 0x6c, 0x65, 0x74, 0x5f, 0x62, 0x6f, 0x6f, 0x73, 0x74, 0x3a, 0x67, 0x61, 0x69,
            0x6e, 0x5f, 0x64, 0x62, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x06, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x80, 0x40, 0x00, 0x00, 0x00, 0x00,
        ];
        assert_eq!(pod::build_props_boost_gain_db(4.0), expected_boost_4db);

        let expected_profile_0: [u8; 40] = [
            0x20, 0x00, 0x00, 0x00, 0x0f, 0x00, 0x00, 0x00, 0x07, 0x00, 0x04, 0x00, 0x09, 0x00,
            0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00,
            0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        assert_eq!(pod::build_profile_index(0), expected_profile_0);

        let expected_raw_44100_2ch: [u8; 168] = [
            0xa0, 0x00, 0x00, 0x00, 0x0f, 0x00, 0x00, 0x00, 0x03, 0x00, 0x04, 0x00, 0x03, 0x00,
            0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00,
            0x03, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00,
            0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x03, 0x01, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x03, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00,
            0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x44, 0xac, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x04, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x04, 0x00,
            0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x05, 0x00, 0x01, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0x0d, 0x00, 0x00, 0x00, 0x04, 0x00,
            0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00,
        ];
        assert_eq!(
            pod::build_audio_raw_format(44_100, 2, true),
            expected_raw_44100_2ch
        );

        let expected_raw_16000_1ch: [u8; 168] = [
            0xa0, 0x00, 0x00, 0x00, 0x0f, 0x00, 0x00, 0x00, 0x03, 0x00, 0x04, 0x00, 0x03, 0x00,
            0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00,
            0x03, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00,
            0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x03, 0x01, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x03, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00,
            0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x80, 0x3e, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x04, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x04, 0x00,
            0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x05, 0x00, 0x01, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x0c, 0x00, 0x00, 0x00, 0x0d, 0x00, 0x00, 0x00, 0x04, 0x00,
            0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        assert_eq!(
            pod::build_audio_raw_format(16_000, 1, true),
            expected_raw_16000_1ch
        );

        // Verify SPA_PARAM_Route (index=1, device=0, props=build_props_volume_mute([0.5, 0.5], false), save=true)
        // matches PipeWire 1.4.2 SPA_TYPE_OBJECT_ParamRoute (0x40009), SPA_PARAM_Route (13).
        let route_pod = pod::build_route_volume_mute(1, 0, &[0.5, 0.5], Some(false), true);
        assert_eq!(route_pod.len(), 168);
        assert_eq!(route_pod.len() % 8, 0);
        let u32_at = |buf: &[u8], off: usize| u32::from_le_bytes(buf[off..off + 4].try_into().unwrap());
        assert_eq!(u32_at(&route_pod, 0), 160); // body size
        assert_eq!(u32_at(&route_pod, 4), pod::SPA_TYPE_OBJECT);
        assert_eq!(u32_at(&route_pod, 8), pod::SPA_TYPE_OBJECT_PARAM_ROUTE);
        assert_eq!(u32_at(&route_pod, 12), pod::SPA_PARAM_ROUTE);
        // Prop 1: index = 1 (Int)
        assert_eq!(u32_at(&route_pod, 16), pod::SPA_PARAM_ROUTE_INDEX);
        assert_eq!(u32_at(&route_pod, 28), pod::SPA_TYPE_INT);
        assert_eq!(u32_at(&route_pod, 32), 1);
        // Prop 2: device = 0 (Int)
        assert_eq!(u32_at(&route_pod, 40), pod::SPA_PARAM_ROUTE_DEVICE);
        assert_eq!(u32_at(&route_pod, 52), pod::SPA_TYPE_INT);
        assert_eq!(u32_at(&route_pod, 56), 0);
        // Prop 3: props = exact nested SPA_TYPE_OBJECT_Props matching expected_vol_mute
        assert_eq!(u32_at(&route_pod, 64), pod::SPA_PARAM_ROUTE_PROPS);
        assert_eq!(&route_pod[72..144], &expected_vol_mute);
        // Prop 4: save = true (Bool)
        assert_eq!(u32_at(&route_pod, 144), pod::SPA_PARAM_ROUTE_SAVE);
        assert_eq!(u32_at(&route_pod, 156), pod::SPA_TYPE_BOOL);
        assert_eq!(u32_at(&route_pod, 160), 1);

        // Verify gizlet_boost:hpf_hz POD encodes cleanly as 8-byte aligned SPA_PROP_params.
        let hpf_pod = pod::build_props_boost_hpf_hz(SPEAKER_HPF_HZ);
        assert_eq!(hpf_pod.len() % 8, 0);
        assert_eq!(u32_at(&hpf_pod, 4), pod::SPA_TYPE_OBJECT);
        assert_eq!(u32_at(&hpf_pod, 8), pod::SPA_TYPE_OBJECT_PROPS);
        assert_eq!(u32_at(&hpf_pod, 16), pod::SPA_PROP_PARAMS);
        assert!(hpf_pod.windows(BOOST_HPF_PARAM_NAME.len()).any(|w| w == BOOST_HPF_PARAM_NAME.as_bytes()));
    }

    #[test]
    fn parses_pw_dump_graph_sinks_devices_codecs_boost_and_mic() {
        let sample = r#"[
            {
                "id": 31,
                "type": "PipeWire:Interface:Metadata",
                "props": { "metadata.name": "default" },
                "metadata": [
                    { "subject": 0, "key": "default.audio.sink", "value": { "name": "bluez_output.11_22_33_44_55_66.1" } },
                    { "subject": 0, "key": "default.audio.source", "value": { "name": "gizlet_atvv_mic" } }
                ]
            },
            {
                "id": 40,
                "type": "PipeWire:Interface:Device",
                "info": {
                    "props": {
                        "device.name": "alsa_card.platform-rk817-sound",
                        "api.alsa.card": 0
                    },
                    "params": {
                        "EnumProfile": [
                            { "index": 0, "name": "off" },
                            { "index": 1, "name": "output:analog-stereo" }
                        ],
                        "Profile": [
                            { "index": 1, "name": "output:analog-stereo" }
                        ]
                    }
                }
            },
            {
                "id": 41,
                "type": "PipeWire:Interface:Device",
                "info": {
                    "props": {
                        "device.name": "alsa_card.usb-Moondrop",
                        "api.alsa.card": 1,
                        "device.vendor.id": "0x3302",
                        "device.product.id": "0x29e3"
                    },
                    "params": {
                        "Route": [
                            {
                                "index": 1,
                                "device": 0,
                                "direction": "Output",
                                "props": { "mute": false, "channelVolumes": [0.216, 0.216] }
                            }
                        ]
                    }
                }
            },
            {
                "id": 42,
                "type": "PipeWire:Interface:Device",
                "info": {
                    "props": {
                        "device.name": "bluez_card.11_22_33_44_55_66"
                    },
                    "params": {
                        "Route": [
                            {
                                "index": 2,
                                "device": 0,
                                "direction": "Output",
                                "props": { "mute": false, "channelVolumes": [0.512, 0.512] }
                            }
                        ]
                    }
                }
            },
            {
                "id": 50,
                "type": "PipeWire:Interface:Node",
                "info": {
                    "props": {
                        "node.name": "gizlet_onboard_sink",
                        "node.description": "Gizlet Onboard Audio",
                        "media.class": "Audio/Sink",
                        "priority.session": 1000,
                        "node.rate": "1/48000"
                    },
                    "params": {
                        "Props": [
                            {
                                "mute": false,
                                "channelVolumes": [1.0, 1.0],
                                "params": ["gizlet_boost:gain_db", 4.5, "gizlet_boost:hpf_hz", 200.0]
                            }
                        ]
                    }
                }
            },
            {
                "id": 51,
                "type": "PipeWire:Interface:Node",
                "info": {
                    "props": {
                        "node.name": "alsa_output.usb-Moondrop-00.analog-stereo",
                        "node.description": "Moondrop Dawn Pro",
                        "media.class": "Audio/Sink",
                        "device.id": 41,
                        "card.profile.device": "0",
                        "priority.session": 2000,
                        "audio.rate": 48000
                    },
                    "params": {
                        "Props": [
                            { "mute": false, "channelVolumes": [0.216, 0.216] }
                        ]
                    }
                }
            },
            {
                "id": 52,
                "type": "PipeWire:Interface:Node",
                "info": {
                    "props": {
                        "node.name": "bluez_output.11_22_33_44_55_66.1",
                        "node.description": "AirPods Pro",
                        "media.class": "Audio/Sink",
                        "device.id": 42,
                        "card.profile.device": "0",
                        "api.bluez5.address": "11:22:33:44:55:66",
                        "api.bluez5.codec": "aptx_ll",
                        "priority.session": 3000,
                        "audio.rate": 48000
                    },
                    "params": {
                        "Props": [
                            { "mute": false, "channelVolumes": [0.512, 0.512] }
                        ]
                    }
                }
            },
            {
                "id": 60,
                "type": "PipeWire:Interface:Node",
                "info": {
                    "props": {
                        "node.name": "gizlet_atvv_mic",
                        "node.description": "Bluetooth Remote Mic",
                        "media.class": "Audio/Source",
                        "node.rate": "1/16000"
                    }
                }
            }
        ]"#;

        let snap = GraphSnapshot::parse_pw_dump(sample).unwrap();
        let def = snap.default_sink().unwrap();
        assert_eq!(def.id, 52);
        assert_eq!(
            def.kind,
            SinkKind::Bluetooth {
                mac: "11:22:33:44:55:66".into(),
                codec: Some("aptx_ll".into()),
            }
        );
        assert!((def.slider_level().unwrap() - 0.8).abs() < 1e-4);
        assert_eq!(
            def.route_target(),
            Some(RouteTarget {
                device_id: 42,
                route_index: 2,
                route_device: 0,
            })
        );
        assert_eq!(def.display_label(), "AirPods Pro · aptX LL · 48 kHz");

        let usb = snap
            .sink_by_name("alsa_output.usb-Moondrop-00.analog-stereo")
            .unwrap();
        assert_eq!(
            usb.route_target(),
            Some(RouteTarget {
                device_id: 41,
                route_index: 1,
                route_device: 0,
            })
        );
        assert_eq!(
            usb.kind,
            SinkKind::Usb {
                vid_pid: Some("3302:29e3".into()),
                card: Some(1),
            }
        );
        assert!((usb.slider_level().unwrap() - 0.6).abs() < 1e-4);
        assert_eq!(usb.display_label(), "USB · Moondrop Dawn Pro · 48 kHz");

        let onboard = snap.onboard_boost_sink().unwrap();
        assert_eq!(onboard.boost_gain_db, Some(4.5));
        assert_eq!(onboard.boost_hpf_hz, Some(200.0));

        let dev0 = snap.device_for_alsa_card(0).unwrap();
        assert_eq!(dev0.off_profile_index, Some(0));
        assert_eq!(dev0.active_profile_index, Some(1));

        let mic = snap.active_atvv_mic().unwrap();
        assert_eq!(mic.sample_rate, Some(16_000));
    }

    #[test]
    fn cubic_volume_and_audio_support_checks() {
        assert!((slider_to_pw_linear(0.6) - 0.216).abs() < 1e-6);
        assert!((pw_linear_to_slider(0.216) - 0.6).abs() < 1e-6);
        assert_eq!(slider_to_pw_linear(0.0), 0.0);
        assert_eq!(pw_linear_to_slider(0.0), 0.0);
        assert_eq!(format_bluetooth_codec("faststream"), "FastStream");
        assert_eq!(format_bluetooth_codec("sbc_xq"), "SBC-XQ");
        assert_eq!(format_bluetooth_codec("lc3"), "LC3");
        assert_eq!(format_sample_rate(44_100), "44.1 kHz");
        assert_eq!(format_sample_rate(48_000), "48 kHz");

        let dir = std::env::temp_dir().join(format!("gizlet-pw-sup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("pipewire");
        let rt = dir.join("rt");
        let plugin = rt.join(PIPEWIRE_ALSA_PLUGIN_REL);
        assert!(!audio_supported(&bin, Some(&rt)));
        std::fs::write(&bin, b"").unwrap();
        assert!(!audio_supported(&bin, Some(&rt)));
        std::fs::create_dir_all(plugin.parent().unwrap()).unwrap();
        std::fs::write(&plugin, b"").unwrap();
        assert!(audio_supported(&bin, Some(&rt)));
        assert!(!audio_supported(&bin, None));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn onboard_nodes_unity_tracking_handles_delayed_wireplumber_and_recreation() {
        let mut applied = OnboardNodes::default();
        // PipeWire starts first with only the filter-chain boost sink.
        let boost_only = OnboardNodes {
            hw_id: None,
            boost_id: Some(50),
        };
        assert!(boost_only.needs_unity(applied));
        applied = boost_only;
        assert!(!boost_only.needs_unity(applied));

        // WirePlumber finishes ALSA discovery later and adds gizlet_hw_onboard.
        let both = OnboardNodes {
            hw_id: Some(61),
            boost_id: Some(50),
        };
        assert!(both.needs_unity(applied));
        applied = both;
        assert!(!both.needs_unity(applied));

        // Hardware diagnostics temporarily suspends card 0 (hw node disappears)
        // and restores it under a new PipeWire node ID.
        assert!(!boost_only.needs_unity(applied));
        let recreated = OnboardNodes {
            hw_id: Some(74),
            boost_id: Some(50),
        };
        assert!(recreated.needs_unity(applied));
    }
}
