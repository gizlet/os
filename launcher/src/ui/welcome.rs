//! First-boot 3D Cover Flow language picker and localized GPU welcome animation (`Page::Welcome`).
//!
//! Designed for locked 60 FPS on RK3326 / Mali-G31 (Panfrost) and A133 / PowerVR GE8300:
//! - Analytical midnight aurora + silk ribbons shader pre-rendered into a reusable
//!   `≤192 px` bilinear Color-only FBO before `BeginDrawing()`, blitted opaque full-screen.
//! - Exact SDF `g_` emblem shader matching `services/splash/render.h` (viewBox `19 9 28 26`),
//!   with CPU-computed pen-tip spark, trig-free quarter-arc hook, warm breathing cursor,
//!   and diagonal prism sheen (1 quad, zero `discard` punch-through).
//! - Pre-baked Color-only language card FBOs (`paint_target_cached`, `MAX_BAKES_PER_FRAME = 2`)
//!   rendered via `rayui`'s `turned_reflection` + `turned_quads_foil` and `Theme::motion` springs.
//! - Zero animated font sizes: every label uses a fixed pre-warmed bucket so mid-animation atlas
//!   rebuilds never occur.

use super::carousel::{card_distance, visible_cards, Spring};
use super::chrome;
use super::glyphs::{
    draw_scrollbar, draw_sd_card_icon, glyph as draw_glyph, ink_on, pop_at, rounded_gradient,
    Glyph, BLUE, CAPTION, GREEN, LABEL, ORANGE, RED, SMALL, TEAL,
};
use super::{approach, ease_out, fit_line};
use crate::app::{App, Page};
use crate::i18n::T;
use crate::welcome::{
    SetupNetworkMode, SetupNetworkRow, SetupStep, WelcomeMove, WelcomeStage, WelcomeState,
    WELCOME_ANIM_SECONDS, WELCOME_SKIP_AFTER,
};
use gizlet_launcher::settings::{Language, LanguageMeta};
use rayui::element::Id;
use rayui::ffi::{self, Color, Shader, ShaderUniformDataType};
use rayui::geom::Rect;
use rayui::icons;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::{alpha, mix, rgb};
use rayui::widgets::Places;
use std::collections::hash_map::DefaultHasher;
use std::f32::consts::TAU;
use std::hash::{Hash, Hasher};

const WHITE: Color = rgb(0xffffff);
const BLACK: Color = Color { r: 0, g: 0, b: 0, a: 255 };
const MIDNIGHT: Color = rgb(0x0b0d14);

const OWNER_ID: Id = 0x5745_4c43_4f4d_4501;
const AURORA_TARGET_ID: Id = 0x5745_4c43_4155_5201;
const AURORA_MAX_SIDE: f32 = 192.0;
const CARD_W: f32 = 216.0;
const CARD_H: f32 = 196.0;
const CARD_PAD: f32 = 12.0;
const CARD_RADIUS: f32 = 28.0;
const MAX_BAKES_PER_FRAME: u32 = 2;
const ENTRANCE_FADE: f32 = 0.28;

/// Cover Flow geometry derived from `Places::shelf()`, tuned so both 2-language
/// and 4+-language layouts sit comfortably inside 4:3 (`800×600 lu`) with strong
/// 3D turn and clear side-card legibility.
const LANG_PLACES: Places = Places([
    [0.0, 1.0, 0.0, 1.0],
    [1.02, 0.78, 26.0, 0.74],
    [1.66, 0.58, 35.0, 0.34],
    [2.15, 0.48, 42.0, 0.0],
]);

/// Analytical midnight aurora + silk ribbons + horizon sheen shader.
///
/// Rendered into a reusable `≤192 px` bilinear Color-only FBO in `prepare_frame()`
/// (matching `BackgroundCache`) so smooth full-screen aurora gradients run at locked
/// 60 FPS even on 1024×768 single-USC PowerVR GPUs.
struct AuroraShader {
    shader: Shader,
    loc_time: i32,
    loc_tint: i32,
    loc_aspect: i32,
    loc_orbs: i32,
}

impl AuroraShader {
    fn load() -> Self {
        let empty = Self {
            shader: Shader { id: 0, locs: std::ptr::null_mut() },
            loc_time: -1,
            loc_tint: -1,
            loc_aspect: -1,
            loc_orbs: -1,
        };
        if !unsafe { ffi::IsWindowReady() } {
            return empty;
        }
        let ver = unsafe { ffi::rlGetVersion() };
        let fs = if ver == ffi::rlGlVersion::RL_OPENGL_33 as i32 {
            c"#version 330
in vec2 fragTexCoord;
in vec4 fragColor;
out vec4 finalColor;
uniform vec4 uTime;
uniform vec4 uTint;
uniform vec4 uAspect;
uniform vec4 uOrbs;
void main() {
    vec2 uv = fragTexCoord;
    float t = uTime.x;
    float energy = uTime.y;
    float rAmp = uTime.z;
    float horizon = uTime.w;
    float asp = max(uAspect.x, 0.5);

    vec3 topC = vec3(0.028, 0.040, 0.078);
    vec3 midC = vec3(0.052, 0.076, 0.145);
    vec3 botC = vec3(0.032, 0.044, 0.075);
    vec3 col = uv.y < 0.55
        ? mix(topC, midC, uv.y * 1.8181818)
        : mix(midC, botC, (uv.y - 0.55) * 2.2222222);

    vec2 p1 = (uv - uOrbs.xy) * vec2(asp, 1.0);
    float l1 = exp(-dot(p1, p1) * 3.1) * (0.30 + 0.12 * energy);
    col += vec3(0.11, 0.30, 0.78) * l1;

    vec2 p2 = (uv - uOrbs.zw) * vec2(asp, 1.0);
    float l2 = exp(-dot(p2, p2) * 3.4) * (0.22 + 0.12 * energy);
    col += vec3(0.08, 0.56, 0.76) * l2;

    vec2 p3 = (uv - uAspect.yz) * vec2(asp, 1.0);
    float l3 = exp(-dot(p3, p3) * (3.6 - 0.9 * energy)) * (0.15 + 0.16 * energy);
    col += uTint.rgb * l3;

    float w1 = 0.24 + 0.055 * sin(uv.x * 4.4 + t * 0.78) + 0.022 * cos(uv.x * 8.1 - t * 0.52);
    float d1 = (uv.y - w1) * 10.526316;
    float b1 = exp(-(d1 * d1)) * (0.10 + 0.11 * energy) * rAmp;
    col += mix(vec3(0.16, 0.72, 0.90), uTint.rgb, 0.45) * b1;

    float w2 = 0.34 + 0.048 * cos(uv.x * 3.6 - t * 0.66 + 1.1) + 0.018 * sin(uv.x * 6.8 + t * 0.44);
    float d2 = (uv.y - w2) * 8.695652;
    float b2 = exp(-(d2 * d2)) * (0.07 + 0.10 * energy) * rAmp;
    col += mix(vec3(0.24, 0.44, 0.95), uTint.rgb, 0.65) * b2;

    float floorVis = clamp(1.0 - energy * 1.15, 0.0, 1.0);
    float hx = (uv.x - 0.5) * 2.0;
    if (uv.y > horizon) {
        float fy = (uv.y - horizon) * uAspect.w;
        float gx = hx * 1.05;
        float glowX = exp(-(gx * gx));
        float refl = exp(-fy * 4.2) * glowX * (0.12 * floorVis + 0.06 * energy);
        col = mix(col, vec3(0.024, 0.032, 0.058), smoothstep(0.0, 0.45, fy) * (0.55 * floorVis + 0.25 * (1.0 - floorVis)));
        col += mix(vec3(0.28, 0.52, 0.88), uTint.rgb, 0.55) * refl;
    }
    float hy = (uv.y - horizon) * 222.22222;
    float hLine = exp(-(hy * hy)) * exp(-(hx * hx));
    col += mix(vec3(0.55, 0.74, 0.98), uTint.rgb, 0.45) * hLine * (0.24 * floorVis);

    vec2 vc = uv - 0.5;
    float vig = clamp(1.0 - dot(vc, vc) * 0.72, 0.52, 1.0);
    col *= vig;

    float dither = fract(52.9829189 * fract(dot(gl_FragCoord.xy, vec2(0.06711056, 0.00583715)))) - 0.5;
    col = clamp(col * uTint.a + vec3(dither / 255.0), 0.0, 1.0);
    finalColor = vec4(col, fragColor.a);
}
"
        } else if ver == ffi::rlGlVersion::RL_OPENGL_ES_30 as i32 {
            c"#version 300 es
precision mediump float;
in vec2 fragTexCoord;
in vec4 fragColor;
out vec4 finalColor;
uniform vec4 uTime;
uniform vec4 uTint;
uniform vec4 uAspect;
uniform vec4 uOrbs;
void main() {
    vec2 uv = fragTexCoord;
    float t = uTime.x;
    float energy = uTime.y;
    float rAmp = uTime.z;
    float horizon = uTime.w;
    float asp = max(uAspect.x, 0.5);

    vec3 topC = vec3(0.028, 0.040, 0.078);
    vec3 midC = vec3(0.052, 0.076, 0.145);
    vec3 botC = vec3(0.032, 0.044, 0.075);
    vec3 col = uv.y < 0.55
        ? mix(topC, midC, uv.y * 1.8181818)
        : mix(midC, botC, (uv.y - 0.55) * 2.2222222);

    vec2 p1 = (uv - uOrbs.xy) * vec2(asp, 1.0);
    float l1 = exp(-dot(p1, p1) * 3.1) * (0.30 + 0.12 * energy);
    col += vec3(0.11, 0.30, 0.78) * l1;

    vec2 p2 = (uv - uOrbs.zw) * vec2(asp, 1.0);
    float l2 = exp(-dot(p2, p2) * 3.4) * (0.22 + 0.12 * energy);
    col += vec3(0.08, 0.56, 0.76) * l2;

    vec2 p3 = (uv - uAspect.yz) * vec2(asp, 1.0);
    float l3 = exp(-dot(p3, p3) * (3.6 - 0.9 * energy)) * (0.15 + 0.16 * energy);
    col += uTint.rgb * l3;

    float w1 = 0.24 + 0.055 * sin(uv.x * 4.4 + t * 0.78) + 0.022 * cos(uv.x * 8.1 - t * 0.52);
    float d1 = (uv.y - w1) * 10.526316;
    float b1 = exp(-(d1 * d1)) * (0.10 + 0.11 * energy) * rAmp;
    col += mix(vec3(0.16, 0.72, 0.90), uTint.rgb, 0.45) * b1;

    float w2 = 0.34 + 0.048 * cos(uv.x * 3.6 - t * 0.66 + 1.1) + 0.018 * sin(uv.x * 6.8 + t * 0.44);
    float d2 = (uv.y - w2) * 8.695652;
    float b2 = exp(-(d2 * d2)) * (0.07 + 0.10 * energy) * rAmp;
    col += mix(vec3(0.24, 0.44, 0.95), uTint.rgb, 0.65) * b2;

    float floorVis = clamp(1.0 - energy * 1.15, 0.0, 1.0);
    float hx = (uv.x - 0.5) * 2.0;
    if (uv.y > horizon) {
        float fy = (uv.y - horizon) * uAspect.w;
        float gx = hx * 1.05;
        float glowX = exp(-(gx * gx));
        float refl = exp(-fy * 4.2) * glowX * (0.12 * floorVis + 0.06 * energy);
        col = mix(col, vec3(0.024, 0.032, 0.058), smoothstep(0.0, 0.45, fy) * (0.55 * floorVis + 0.25 * (1.0 - floorVis)));
        col += mix(vec3(0.28, 0.52, 0.88), uTint.rgb, 0.55) * refl;
    }
    float hy = (uv.y - horizon) * 222.22222;
    float hLine = exp(-(hy * hy)) * exp(-(hx * hx));
    col += mix(vec3(0.55, 0.74, 0.98), uTint.rgb, 0.45) * hLine * (0.24 * floorVis);

    vec2 vc = uv - 0.5;
    float vig = clamp(1.0 - dot(vc, vc) * 0.72, 0.52, 1.0);
    col *= vig;

    float dither = fract(52.9829189 * fract(dot(gl_FragCoord.xy, vec2(0.06711056, 0.00583715)))) - 0.5;
    col = clamp(col * uTint.a + vec3(dither / 255.0), 0.0, 1.0);
    finalColor = vec4(col, fragColor.a);
}
"
        } else {
            c"#version 100
precision mediump float;
varying vec2 fragTexCoord;
varying vec4 fragColor;
uniform vec4 uTime;
uniform vec4 uTint;
uniform vec4 uAspect;
uniform vec4 uOrbs;
void main() {
    vec2 uv = fragTexCoord;
    float t = uTime.x;
    float energy = uTime.y;
    float rAmp = uTime.z;
    float horizon = uTime.w;
    float asp = max(uAspect.x, 0.5);

    vec3 topC = vec3(0.028, 0.040, 0.078);
    vec3 midC = vec3(0.052, 0.076, 0.145);
    vec3 botC = vec3(0.032, 0.044, 0.075);
    vec3 col = uv.y < 0.55
        ? mix(topC, midC, uv.y * 1.8181818)
        : mix(midC, botC, (uv.y - 0.55) * 2.2222222);

    vec2 p1 = (uv - uOrbs.xy) * vec2(asp, 1.0);
    col += vec3(0.11, 0.30, 0.78) * exp(-dot(p1, p1) * 3.1) * (0.34 + 0.14 * energy);
    vec2 p2 = (uv - uOrbs.zw) * vec2(asp, 1.0);
    col += vec3(0.08, 0.62, 0.80) * exp(-dot(p2, p2) * 3.4) * (0.24 + 0.16 * energy);
    vec2 p3 = (uv - uAspect.yz) * vec2(asp, 1.0);
    col += uTint.rgb * exp(-dot(p3, p3) * (3.6 - 1.1 * energy)) * (0.16 + 0.22 * energy);

    float w1 = 0.24 + 0.055 * sin(uv.x * 4.4 + t * 0.78);
    float d1 = (uv.y - w1) * 10.526316;
    col += mix(vec3(0.16, 0.74, 0.92), uTint.rgb, 0.45) * exp(-(d1 * d1)) * (0.11 + 0.15 * energy) * rAmp;
    float w2 = 0.34 + 0.048 * cos(uv.x * 3.6 - t * 0.66 + 1.1);
    float d2 = (uv.y - w2) * 8.695652;
    col += mix(vec3(0.24, 0.44, 0.95), uTint.rgb, 0.65) * exp(-(d2 * d2)) * (0.08 + 0.13 * energy) * rAmp;

    if (uv.y > horizon) {
        float fy = (uv.y - horizon) * uAspect.w;
        float gx = (uv.x - 0.5) * 2.1;
        float glowX = exp(-(gx * gx));
        col = mix(col, vec3(0.024, 0.032, 0.058), smoothstep(0.0, 0.45, fy) * 0.55);
        col += mix(vec3(0.28, 0.52, 0.88), uTint.rgb, 0.55) * exp(-fy * 4.2) * glowX * (0.12 + 0.10 * energy);
    }
    gl_FragColor = vec4(clamp(col * uTint.a, 0.0, 1.0), fragColor.a);
}
"
        };
        let shader = unsafe { ffi::LoadShaderFromMemory(std::ptr::null(), fs.as_ptr()) };
        if shader.id == 0 {
            return empty;
        }
        let loc_time = unsafe { ffi::GetShaderLocation(shader, c"uTime".as_ptr()) };
        let loc_tint = unsafe { ffi::GetShaderLocation(shader, c"uTint".as_ptr()) };
        let loc_aspect = unsafe { ffi::GetShaderLocation(shader, c"uAspect".as_ptr()) };
        let loc_orbs = unsafe { ffi::GetShaderLocation(shader, c"uOrbs".as_ptr()) };
        if loc_time < 0 || loc_tint < 0 || loc_aspect < 0 || loc_orbs < 0 {
            unsafe { ffi::UnloadShader(shader) };
            return empty;
        }
        Self { shader, loc_time, loc_tint, loc_aspect, loc_orbs }
    }

    fn ready(&self) -> bool {
        self.shader.id != 0
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_quad(
        &self,
        p: &Painter,
        w: f32,
        h: f32,
        time: f32,
        energy: f32,
        ribbon_amp: f32,
        horizon: f32,
        tint: [f32; 3],
        enter_fade: f32,
        aspect: f32,
    ) {
        let u_time = [time, energy, ribbon_amp, horizon];
        let u_tint = [tint[0], tint[1], tint[2], enter_fade];
        let u_aspect = [
            aspect,
            0.50 + 0.03 * (time * 0.45).sin(),
            0.43 + 0.03 * (time * 0.33).cos(),
            1.0 / (1.0 - horizon).max(0.01),
        ];
        let u_orbs = [
            0.24 + 0.05 * (time * 0.35).sin(),
            0.25 + 0.04 * (time * 0.29).cos(),
            0.76 + 0.05 * (time * 0.31).cos(),
            0.22 + 0.04 * (time * 0.37).sin(),
        ];
        p.without_pass(|| unsafe {
            ffi::BeginShaderMode(self.shader);
            ffi::SetShaderValue(
                self.shader,
                self.loc_time,
                u_time.as_ptr().cast(),
                ShaderUniformDataType::SHADER_UNIFORM_VEC4 as i32,
            );
            ffi::SetShaderValue(
                self.shader,
                self.loc_tint,
                u_tint.as_ptr().cast(),
                ShaderUniformDataType::SHADER_UNIFORM_VEC4 as i32,
            );
            ffi::SetShaderValue(
                self.shader,
                self.loc_aspect,
                u_aspect.as_ptr().cast(),
                ShaderUniformDataType::SHADER_UNIFORM_VEC4 as i32,
            );
            ffi::SetShaderValue(
                self.shader,
                self.loc_orbs,
                u_orbs.as_ptr().cast(),
                ShaderUniformDataType::SHADER_UNIFORM_VEC4 as i32,
            );
            draw_shader_quad(p, 0.0, 0.0, w, h, WHITE);
            ffi::EndShaderMode();
        });
    }
}

impl Drop for AuroraShader {
    fn drop(&mut self) {
        if self.shader.id != 0 && unsafe { ffi::IsWindowReady() } {
            unsafe { ffi::UnloadShader(self.shader) };
            self.shader.id = 0;
        }
    }
}

/// Analytical SDF shader for the Gizlet `g_` mark (viewBox `19 9 28 26`, padded to `15..51 × 5..39`
/// for outer golden halo and pen-tip spark bloom).
struct MarkShader {
    shader: Shader,
    loc_draw: i32,
    loc_fx: i32,
    loc_tint: i32,
    loc_tip: i32,
}

impl MarkShader {
    fn load() -> Self {
        let empty = Self {
            shader: Shader { id: 0, locs: std::ptr::null_mut() },
            loc_draw: -1,
            loc_fx: -1,
            loc_tint: -1,
            loc_tip: -1,
        };
        if !unsafe { ffi::IsWindowReady() } {
            return empty;
        }
        let ver = unsafe { ffi::rlGetVersion() };
        let body = "
const float PI = 3.14159265;
const float HALF_W = 1.925;
const float HOOK_STEM = 13.3;
const float HOOK_ARC = 9.8960168;
const float HOOK_TAIL = 4.2;
const float HOOK_JOIN = 0.5;

float sdArc(vec2 p, vec2 c, float r, float a0, float sweep) {
    vec2 d = p - c;
    float radial = abs(length(d) - r) - HALF_W;
    if (abs(sweep) >= 2.0 * PI - 0.01) return radial;
    float theta = atan(d.y, d.x);
    float delta = sweep >= 0.0 ? theta - a0 : a0 - theta;
    delta = mod(delta, 2.0 * PI);
    if (delta < 0.0) delta += 2.0 * PI;
    float span = abs(sweep);
    float along = delta <= span
        ? -min(delta, span - delta) * r
        : min(delta - span, 2.0 * PI - delta) * r;
    return max(radial, along);
}

// Trig-free exact SDF for the hook's first-quadrant arc from angle 0 to sweep ∈ (0, PI/2],
// with `(cs, ss) = (cos(sweep), sin(sweep))` precomputed on the CPU.
float sdQuarterArc(vec2 p, vec2 c, float r, float cs, float ss) {
    vec2 d = p - c;
    if (d.y >= 0.0 && d.y * cs <= d.x * ss) {
        return abs(length(d) - r) - HALF_W;
    }
    float d0 = length(d - vec2(r, 0.0));
    float d1 = length(d - vec2(r * cs, r * ss));
    return min(d0, d1) - HALF_W;
}

float sdSegV(vec2 p, float x0, float y0, float y1) {
    float lo = min(y0, y1), hi = max(y0, y1);
    return max(abs(p.x - x0) - HALF_W, max(lo - p.y, p.y - hi));
}

float sdSegH(vec2 p, float x0, float x1, float y0) {
    float lo = min(x0, x1), hi = max(x0, x1);
    return max(abs(p.y - y0) - HALF_W, max(lo - p.x, p.x - hi));
}

float sdCursor(vec2 p, float offset) {
    vec2 q = abs(p - vec2(41.5 + offset, 31.5)) - vec2(3.5, 1.0);
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - 1.0;
}

vec4 evalMark(vec2 uv, vec4 uDraw, vec4 uFx, vec4 uTint, vec4 uTip) {
    // Padded viewBox: u in [13.5, 52.5] (span 39), v in [3.5, 40.5] (span 37) -> centers (33, 22).
    vec2 p = vec2(13.5 + uv.x * 39.0, 3.5 + uv.y * 37.0);
    float edgeFade = smoothstep(0.0, 0.14, min(min(uv.x, 1.0 - uv.x), min(uv.y, 1.0 - uv.y)));
    float ringP = clamp(uDraw.x, 0.0, 1.0);
    float hookP = clamp(uDraw.y, 0.0, 1.0);
    float curOff = uDraw.z;
    float curAlpha = clamp(uDraw.w, 0.0, 1.0);
    float sheen = uFx.x;
    float glow = uFx.y;
    float invPx = uFx.z;
    float alphaMul = uFx.w;

    float dG = 1e6;
    if (ringP > 0.001) {
        dG = min(dG, sdArc(p, vec2(27.0, 18.0), 5.6, -PI * 0.25, -2.0 * PI * ringP));
    }
    float hLen = hookP * (HOOK_STEM + HOOK_ARC + HOOK_TAIL);
    if (hLen > 0.001) {
        float stem = hLen < HOOK_STEM ? hLen : HOOK_STEM + HOOK_JOIN;
        dG = min(dG, sdSegV(p, 32.6, 11.7, 11.7 + stem));
        if (hLen > HOOK_STEM) {
            dG = min(dG, sdQuarterArc(p, vec2(26.3, 25.0), 6.3, uTip.z, uTip.w));
        }
        if (hLen > HOOK_STEM + HOOK_ARC) {
            float tail = min(hLen - HOOK_STEM - HOOK_ARC, HOOK_TAIL);
            dG = min(dG, sdSegH(p, 26.3 + HOOK_JOIN, 26.3 - tail, 31.3));
        }
    }
    float dC = sdCursor(p, curOff);

    float covG = clamp(0.5 - dG * invPx, 0.0, 1.0);
    float covC = clamp(0.5 - dC * invPx, 0.0, 1.0) * curAlpha;

    // Straight-alpha halo accumulation so SRC_ALPHA blending never darkens bright aurora behind the quad.
    float gGlow = exp(-max(dG, 0.0) * 0.55) * 0.22 * glow * edgeFade;
    float cGlow = exp(-max(dC, 0.0) * 0.45) * 0.44 * curAlpha * (0.55 + 0.45 * glow) * edgeFade;

    float tipA = 0.0;
    vec3 tipCol = vec3(1.0, 0.96, 0.88);
    if (uTip.x > -900.0) {
        float td = length(p - uTip.xy);
        float core = exp(-td * td * 0.42);
        float halo = exp(-td * 0.45) * 0.55;
        tipA = clamp((core + halo) * edgeFade, 0.0, 1.0);
        tipCol = mix(mix(uTint.rgb, vec3(0.7, 0.92, 1.0), 0.4), vec3(1.0, 0.98, 0.92), core);
    }

    vec3 gGlowCol = mix(vec3(0.55, 0.82, 1.0), mix(uTint.rgb, vec3(1.0), 0.35), 0.45);
    vec3 cGlowCol = vec3(1.0, 0.80, 0.30);
    float glowSum = gGlow + cGlow + tipA;
    vec3 col = glowSum > 0.0001
        ? (gGlowCol * gGlow + cGlowCol * cGlow + tipCol * tipA) / glowSum
        : vec3(1.0);
    float outA = clamp(glowSum, 0.0, 0.92);

    // Diagonal prism metallic sheen across finished strokes.
    float diag = (p.x - 19.0) * 0.036 + (p.y - 9.0) * 0.022;
    float sd = (diag - sheen) * 7.1428571;
    float sheenBand = exp(-(sd * sd));

    if (covG > 0.001) {
        vec3 gCol = mix(vec3(0.96, 0.98, 1.0), vec3(1.0, 0.96, 0.86), sheenBand * 0.72);
        gCol = clamp(gCol + mix(vec3(0.35, 0.78, 1.0), uTint.rgb, 0.5) * sheenBand * 0.25, 0.0, 1.0);
        col = mix(col, gCol, covG);
        outA = max(outA, covG);
    }
    if (covC > 0.001) {
        vec3 cCol = mix(vec3(1.0, 0.79, 0.24), vec3(1.0, 0.97, 0.86), sheenBand * 0.52 + 0.14 * glow);
        col = mix(col, cCol, covC);
        outA = max(outA, covC);
    }

    return vec4(clamp(col, 0.0, 1.0), clamp(outA * alphaMul, 0.0, 1.0));
}
";
        let src = if ver == ffi::rlGlVersion::RL_OPENGL_33 as i32 {
            format!(
                "#version 330
in vec2 fragTexCoord;
in vec4 fragColor;
out vec4 finalColor;
uniform vec4 uDraw;
uniform vec4 uFx;
uniform vec4 uTint;
uniform vec4 uTip;
{body}
void main() {{
    vec4 res = evalMark(fragTexCoord, uDraw, uFx, uTint, uTip);
    finalColor = vec4(res.rgb, res.a * fragColor.a);
}}"
            )
        } else if ver == ffi::rlGlVersion::RL_OPENGL_ES_30 as i32 {
            format!(
                "#version 300 es
precision mediump float;
in vec2 fragTexCoord;
in vec4 fragColor;
out vec4 finalColor;
uniform vec4 uDraw;
uniform vec4 uFx;
uniform vec4 uTint;
uniform vec4 uTip;
{body}
void main() {{
    vec4 res = evalMark(fragTexCoord, uDraw, uFx, uTint, uTip);
    finalColor = vec4(res.rgb, res.a * fragColor.a);
}}"
            )
        } else {
            format!(
                "#version 100
precision mediump float;
varying vec2 fragTexCoord;
varying vec4 fragColor;
uniform vec4 uDraw;
uniform vec4 uFx;
uniform vec4 uTint;
uniform vec4 uTip;
{body}
void main() {{
    vec4 res = evalMark(fragTexCoord, uDraw, uFx, uTint, uTip);
    gl_FragColor = vec4(res.rgb, res.a * fragColor.a);
}}"
            )
        };
        let Ok(c_src) = std::ffi::CString::new(src) else {
            return empty;
        };
        let shader = unsafe { ffi::LoadShaderFromMemory(std::ptr::null(), c_src.as_ptr()) };
        if shader.id == 0 {
            return empty;
        }
        let loc_draw = unsafe { ffi::GetShaderLocation(shader, c"uDraw".as_ptr()) };
        let loc_fx = unsafe { ffi::GetShaderLocation(shader, c"uFx".as_ptr()) };
        let loc_tint = unsafe { ffi::GetShaderLocation(shader, c"uTint".as_ptr()) };
        let loc_tip = unsafe { ffi::GetShaderLocation(shader, c"uTip".as_ptr()) };
        if loc_draw < 0 || loc_fx < 0 || loc_tint < 0 || loc_tip < 0 {
            unsafe { ffi::UnloadShader(shader) };
            return empty;
        }
        Self { shader, loc_draw, loc_fx, loc_tint, loc_tip }
    }

    fn ready(&self) -> bool {
        self.shader.id != 0
    }
}

impl Drop for MarkShader {
    fn drop(&mut self) {
        if self.shader.id != 0 && unsafe { ffi::IsWindowReady() } {
            unsafe { ffi::UnloadShader(self.shader) };
            self.shader.id = 0;
        }
    }
}

pub struct WelcomeUi {
    pos: Spring,
    swing: Spring,
    initialized: bool,
    pending_bakes: bool,
    tint: [f32; 3],
    setup_scroll: f32,
    aurora: Option<AuroraShader>,
    mark: Option<MarkShader>,
}

impl Default for WelcomeUi {
    fn default() -> Self {
        let initial = Language::CONCRETE[0].meta().aurora_tint;
        Self {
            pos: Spring::at(0.0),
            swing: Spring::default(),
            initialized: false,
            pending_bakes: false,
            tint: [initial[0] as f32 / 255.0, initial[1] as f32 / 255.0, initial[2] as f32 / 255.0],
            setup_scroll: 0.0,
            aurora: None,
            mark: None,
        }
    }
}

/// Pre-warms every fixed-bucket glyph used across all concrete languages in
/// the 3D language carousel, localized welcome animation, and Setup Wizard.
pub fn prewarm_text(p: &mut Painter) {
    for &lang in Language::CONCRETE {
        let m = lang.meta();
        p.prewarm_text(m.script_glyph, 44.0, Weight::Display);
        p.prewarm_text(m.native_name, 26.0, Weight::Display);
        p.prewarm_text(m.badge, 13.0, Weight::Bold);
        p.prewarm_text(m.os_name, 15.0, Weight::Regular);
        p.prewarm_text(m.choose_prompt, 24.0, Weight::Bold);
        p.prewarm_text(m.welcome_line, 32.0, Weight::Display);
        p.prewarm_text(m.tagline, 18.0, Weight::Regular);
        p.prewarm_text(m.switch_hint, 16.0, Weight::Regular);
        p.prewarm_text(m.confirm_hint, 16.0, Weight::Regular);
        p.prewarm_text(m.skip_hint, 15.0, Weight::Bold);

        for tok in [
            T::OobeWifiTitle,
            T::OobeWifiOffTitle,
            T::OobeNoWifiTitle,
            T::OobeReadyTitle,
        ] {
            p.prewarm_text(tok.get(lang), LABEL, Weight::Bold);
        }
        for tok in [
            T::OobeWifiContinue,
            T::OobeWifiTurnOn,
            T::OobeWifiRescan,
            T::OobeWifiSkip,
            T::OobeNoWifiUsbTitle,
            T::OobeNoWifiTfTitle,
            T::OobeNoWifiContinue,
            T::OobeReadyStoreTitle,
            T::OobeReadyRomsTitle,
            T::OobeReadyControlsTitle,
            T::OobeReadyStartBtn,
        ] {
            p.prewarm_text(tok.get(lang), CAPTION, Weight::Bold);
            p.prewarm_text(tok.get(lang), CAPTION, Weight::Regular);
        }
        for tok in [
            T::OobeStepLang,
            T::OobeStepNetwork,
            T::OobeStepReady,
            T::OobeWifiSub,
            T::OobeWifiOffSub,
            T::OobeWifiDetecting,
            T::OobeWifiEmpty,
            T::OobeNoWifiSub,
            T::OobeNoWifiUsbBody,
            T::OobeNoWifiTfBody,
            T::OobeReadyOfflineChip,
            T::OobeReadyStoreBody,
            T::OobeReadyRomsBody,
            T::OobeReadyControlsBody,
            T::OobeHintSelect,
            T::OobeHintConfirm,
            T::OobeHintRescan,
            T::OobeHintSkip,
            T::OobeHintBackLang,
            T::OobeHintBack,
            T::WifiConnected,
            T::WifiConnecting,
            T::WifiSaved,
            T::WifiScanning,
            T::WifiStarting,
        ] {
            p.prewarm_text(tok.get(lang), SMALL, Weight::Bold);
            p.prewarm_text(tok.get(lang), SMALL, Weight::Regular);
        }
    }
    p.prewarm_text("←→↑↓ABXY123·✓→", SMALL, Weight::Bold);
    p.prewarm_text("←→↑↓ABXY123", 15.0, Weight::Bold);
}

impl WelcomeUi {
    pub fn has_pending(&self) -> bool {
        self.pending_bakes
    }

    /// Runs strictly BEFORE `BeginDrawing()`: steps 3D carousel springs, blends aurora tint,
    /// and pre-bakes dirty language card FBOs (`MAX_BAKES_PER_FRAME = 2`).
    pub fn prepare_frame(&mut self, p: &mut Painter, app: &mut App, dt: f32) {
        if app.page() != Page::Welcome {
            self.pending_bakes = false;
            return;
        }
        let now = app.time;
        let Some(st) = app.welcome.as_mut() else {
            self.pending_bakes = false;
            return;
        };
        let langs = WelcomeState::languages();
        let count = langs.len();
        let wraps = WelcomeState::wraps();
        let selected = st.selected.min(count.saturating_sub(1));
        if !self.initialized {
            self.pos = Spring::at(selected as f32);
            self.swing = Spring::default();
            let t = st.focused_meta().aurora_tint;
            self.tint = [t[0] as f32 / 255.0, t[1] as f32 / 255.0, t[2] as f32 / 255.0];
            self.initialized = true;
        }

        for mv in st.take_moves() {
            match mv {
                WelcomeMove::Moved { delta, .. } => {
                    self.swing.velocity -= delta.signum() as f32 * 220.0;
                    self.pos.target += delta as f32;
                }
                WelcomeMove::Edge(dir) => {
                    self.swing.velocity -= dir.signum() as f32 * 160.0;
                }
            }
        }
        if !wraps {
            self.pos.target = selected as f32;
        }

        let motion = p.theme.motion;
        self.pos.step(motion.turn, dt);
        self.swing.step(motion.swing, dt);
        let _ = self.pos.settle();
        let _ = self.swing.settle();

        // Smoothly cross-fade aurora signature tint toward the focused/chosen language.
        let target_rgb = st.focused_meta().aurora_tint;
        for (cur, &tgt) in self.tint.iter_mut().zip(&target_rgb) {
            *cur = approach(*cur, tgt as f32 / 255.0, 5.5, dt);
        }

        // Pre-render the midnight aurora backdrop into a reusable `≤192 px` Color-only FBO
        // and pre-compile `MarkShader` before `BeginDrawing()` (zero mid-frame FBO splits).
        if unsafe { ffi::IsWindowReady() } {
            let _ = self.mark.get_or_insert_with(MarkShader::load);
            let params = aurora_params(now, st);
            let tint = self.tint;
            let aspect = p.w / p.h.max(1.0);
            let long = p.w.max(p.h).max(1.0);
            let scale = (AURORA_MAX_SIDE / long).min(1.0);
            let aw = (p.w * scale).round().max(64.0) as u32;
            let ah = (p.h * scale).round().max(64.0) as u32;
            let shader = self.aurora.get_or_insert_with(AuroraShader::load);
            if shader.ready() {
                let key = (OWNER_ID, AURORA_TARGET_ID);
                let tex = p.paint_target_cached(key, aw, ah, None, (0.0, 0.0), 1.0, |p| {
                    shader.draw_quad(
                        p,
                        aw as f32,
                        ah as f32,
                        now as f32,
                        params.energy,
                        params.ribbon_amp,
                        params.horizon,
                        tint,
                        params.enter_fade,
                        aspect,
                    );
                });
                unsafe {
                    ffi::SetTextureWrap(tex, ffi::TextureWrap::TEXTURE_WRAP_CLAMP as i32);
                }
                p.mark_target_prepared(key);
            }
        }

        // Pre-bake visible language card FBOs only during Picker / Welcome (skip in Setup).
        self.pending_bakes = false;
        p.keep_target_owner(OWNER_ID);
        if let WelcomeStage::Setup { step: SetupStep::Network, selected, .. } = st.stage {
            const ROW_STEP: f32 = 52.0;
            let list_h = (p.h - 226.0).max(160.0);
            let target = ((selected as f32 * ROW_STEP) - list_h * 0.35).max(0.0);
            self.setup_scroll = approach(self.setup_scroll, target, 14.0, dt);
            return;
        }
        if matches!(st.stage, WelcomeStage::Setup { .. }) {
            self.setup_scroll = 0.0;
            return;
        }
        self.setup_scroll = 0.0;
        let stage_s = stage_scale(p);
        let px = p.scale * p.dpi * stage_s;
        let tw = ((CARD_W + 2.0 * CARD_PAD) * px).round().max(1.0) as u32;
        let th = ((CARD_H + 2.0 * CARD_PAD) * px).round().max(1.0) as u32;

        let shown = visible_cards(self.pos.value, count, wraps);
        let mut bake_order = shown;
        bake_order.sort_by(|a, b| a.1.abs().total_cmp(&b.1.abs()));

        let g44 = p.fonts.bucket_generation(Weight::Display, (44.0 * px).round().max(1.0) as u32);
        let g26 = p.fonts.bucket_generation(Weight::Display, (26.0 * px).round().max(1.0) as u32);
        let g15 = p.fonts.bucket_generation(Weight::Regular, (15.0 * px).round().max(1.0) as u32);
        let g13 = p.fonts.bucket_generation(Weight::Bold, (13.0 * px).round().max(1.0) as u32);

        let mut bakes = 0u32;
        for &(idx, _) in &bake_order {
            let Some(&lang) = langs.get(idx) else { continue };
            let meta = lang.meta();
            let cid = card_id(meta.code);
            let key = (OWNER_ID, cid);
            let mut h = DefaultHasher::new();
            (meta.code, meta.card_top, meta.card_bottom, meta.aurora_tint, tw, th, px.to_bits(), g44, g26, g15, g13)
                .hash(&mut h);
            let sig = h.finish();
            if p.has_cached_target(key, tw, th, sig) {
                let _ = p.cached_target(key);
                p.mark_target_prepared(key);
                continue;
            }
            if bakes >= MAX_BAKES_PER_FRAME {
                if p.cached_target(key).is_some() {
                    p.mark_target_prepared(key);
                }
                self.pending_bakes = true;
                continue;
            }
            p.paint_target_cached(key, tw, th, Some(sig), (CARD_PAD, CARD_PAD), px, |p| {
                paint_language_card(p, meta);
            });
            p.mark_target_prepared(key);
            bakes += 1;
        }
    }

    /// Draws the active welcome stage inside `BeginDrawing()`.
    pub fn draw(&mut self, p: &mut Painter, app: &App) {
        let Some(st) = app.welcome.as_ref() else { return };
        p.keep_target_owner(OWNER_ID);
        let params = aurora_params(app.time, st);
        let age = params.age;
        let enter_fade = params.enter_fade;
        let (energy, ribbon_amp, horizon, welcome_t, portal_fade) =
            (params.energy, params.ribbon_amp, params.horizon, params.welcome_t, params.portal_fade);

        // 1. Analytical midnight aurora + silk ribbons backdrop (pre-rendered `≤192 px` FBO quad).
        self.draw_aurora(p, app.time as f32, energy, ribbon_amp, horizon, enter_fade);

        // 2. Ambient rising stardust motes.
        let accent = rgb_from_norm(self.tint);
        draw_stardust(p, app.time as f32, accent, enter_fade * (1.0 - portal_fade), welcome_t.unwrap_or(0.0));

        // 3. Stage-specific choreography.
        match st.stage {
            WelcomeStage::Picker => {
                self.draw_picker(p, app, st, age, enter_fade, 0.0, accent);
            }
            WelcomeStage::Welcome { chosen, .. } => {
                let t = welcome_t.unwrap_or(0.0);
                if t < 0.28 {
                    let exit = ease_out(t / 0.28);
                    self.draw_picker(p, app, st, age, enter_fade, exit, accent);
                }
                let fade_out_start = WELCOME_ANIM_SECONDS as f32 - 0.36;
                let ceremony_a = if t > fade_out_start {
                    1.0 - ease_out(((t - fade_out_start) / 0.36).clamp(0.0, 1.0))
                } else {
                    1.0
                };
                let prev_op = p.opacity;
                p.opacity = prev_op * ceremony_a;
                self.draw_welcome_ceremony(p, app, chosen.meta(), t, accent);
                p.opacity = prev_op;
            }
            WelcomeStage::Setup {
                step,
                entered_at,
                selected,
                moved_at,
                ..
            } => {
                self.draw_setup(p, app, step, entered_at, selected, moved_at, accent);
            }
        }

        // 4. Smooth portal dissolve into Home's midnight background over the final 0.42 s.
        if portal_fade > 0.002 {
            let bg = p.theme.colors.background_bottom;
            p.rect(0.0, 0.0, p.w, p.h, 0.0, alpha(bg, portal_fade));
        }
    }

    fn draw_aurora(&mut self, p: &mut Painter, time: f32, energy: f32, ribbon_amp: f32, horizon: f32, enter_fade: f32) {
        if let Some(tex) = p.take_prepared_target((OWNER_ID, AURORA_TARGET_ID)) {
            let src = ffi::Rectangle {
                x: 0.0,
                y: 0.0,
                width: tex.width as f32,
                height: -(tex.height as f32),
            };
            let dst = ffi::Rectangle {
                x: p.origin.0 * p.scale,
                y: p.origin.1 * p.scale,
                width: p.w * p.scale,
                height: p.h * p.scale,
            };
            let a = (255.0 * p.opacity.clamp(0.0, 1.0)).round() as u8;
            let opaque = a == 255;
            unsafe {
                if opaque {
                    ffi::rlDrawRenderBatchActive();
                    ffi::rlDisableColorBlend();
                }
                ffi::DrawTexturePro(
                    tex,
                    src,
                    dst,
                    ffi::Vector2 { x: 0.0, y: 0.0 },
                    0.0,
                    Color { r: 255, g: 255, b: 255, a },
                );
                if opaque {
                    ffi::rlDrawRenderBatchActive();
                    ffi::rlEnableColorBlend();
                }
            }
            return;
        }
        let shader = self.aurora.get_or_insert_with(AuroraShader::load);
        if !shader.ready() {
            p.gradient_v(0.0, 0.0, p.w, p.h, rgb(0x090e1d), MIDNIGHT);
            return;
        }
        shader.draw_quad(p, p.w, p.h, time, energy, ribbon_amp, horizon, self.tint, enter_fade, p.w / p.h.max(1.0));
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_mark(
        &mut self,
        p: &Painter,
        cx: f32,
        cy: f32,
        height: f32,
        ring: f32,
        hook: f32,
        cursor_off: f32,
        cursor_alpha: f32,
        sheen: f32,
        glow: f32,
        alpha_mul: f32,
    ) {
        if alpha_mul <= 0.002 || height <= 1.0 {
            return;
        }
        // Padded SDF quad covers viewBox u ∈ [13.5, 52.5] (span 39), v ∈ [3.5, 40.5] (span 37).
        let quad_h = height * (37.0 / 26.0);
        let quad_w = quad_h * (39.0 / 37.0);
        let x = cx - quad_w * 0.5;
        let y = cy - quad_h * 0.5;
        let shader = self.mark.get_or_insert_with(MarkShader::load);
        if !shader.ready() {
            // Minimal fallback emblem if shader compilation is unavailable.
            let r = height * 0.28;
            p.outline(cx - r, cy - r, r * 2.0, r * 2.0, r, 4.0, alpha(WHITE, alpha_mul));
            p.rect(cx + r * 0.4, cy + r * 0.55, r * 0.7, 4.0, 2.0, alpha(rgb(0xffce4c), alpha_mul * cursor_alpha));
            return;
        }
        // ViewBox units per screen pixel for exact 1 px analytical anti-aliasing.
        let px_vb = (37.0 / (quad_h * p.scale.max(0.5))).clamp(0.06, 0.8);
        let u_draw = [ring, hook, cursor_off, cursor_alpha];
        let u_fx = [sheen, glow, 1.0 / px_vb, alpha_mul];
        let u_tint = [self.tint[0], self.tint[1], self.tint[2], 1.0];
        let u_tip = mark_pen_tip(ring, hook);
        p.without_pass(|| unsafe {
            ffi::BeginShaderMode(shader.shader);
            ffi::SetShaderValue(
                shader.shader,
                shader.loc_draw,
                u_draw.as_ptr().cast(),
                ShaderUniformDataType::SHADER_UNIFORM_VEC4 as i32,
            );
            ffi::SetShaderValue(
                shader.shader,
                shader.loc_fx,
                u_fx.as_ptr().cast(),
                ShaderUniformDataType::SHADER_UNIFORM_VEC4 as i32,
            );
            ffi::SetShaderValue(
                shader.shader,
                shader.loc_tint,
                u_tint.as_ptr().cast(),
                ShaderUniformDataType::SHADER_UNIFORM_VEC4 as i32,
            );
            ffi::SetShaderValue(
                shader.shader,
                shader.loc_tip,
                u_tip.as_ptr().cast(),
                ShaderUniformDataType::SHADER_UNIFORM_VEC4 as i32,
            );
            draw_shader_quad(p, x, y, quad_w, quad_h, WHITE);
            ffi::EndShaderMode();
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_picker(
        &mut self,
        p: &mut Painter,
        app: &App,
        st: &WelcomeState,
        age: f32,
        enter_fade: f32,
        exit: f32,
        accent: Color,
    ) {
        let langs = WelcomeState::languages();
        let count = langs.len();
        let wraps = WelcomeState::wraps();
        let meta = st.focused_meta();
        let ui_alpha = enter_fade * (1.0 - exit);

        // Compact header g_ emblem + vector globe + localized prompt.
        let header_y = 56.0 - exit * 18.0;
        let pulse = 0.5 + 0.5 * (app.time as f32 * 2.2).sin();
        let sheen_cycle = ((app.time as f32 * 0.42) % 3.2) - 0.4;
        self.draw_mark(p, p.w * 0.5, header_y, 38.0, 1.0, 1.0, 0.0, 1.0, sheen_cycle, 0.38 + 0.24 * pulse, ui_alpha);

        let prompt_age = (app.time - st.focus_changed_at).max(0.0) as f32;
        let prompt_t = ease_out(prompt_age / 0.22);
        let prompt_y = 114.0 + (1.0 - prompt_t) * 6.0 - exit * 16.0;
        let prompt_a = ui_alpha * (0.35 + 0.65 * prompt_t);
        let prompt_w = p.measure(meta.choose_prompt, 24.0, Weight::Bold);
        let globe_r = 9.0;
        let gap = 10.0;
        let total_w = globe_r * 2.0 + gap + prompt_w;
        let start_x = p.w * 0.5 - total_w * 0.5;
        draw_globe_icon(p, start_x + globe_r, prompt_y, globe_r, alpha(accent, prompt_a * 0.92));
        p.text_mid(meta.choose_prompt, start_x + globe_r * 2.0 + gap, prompt_y, 24.0, Weight::Bold, alpha(rgb(0xf2f6ff), prompt_a));

        // 3D Cover Flow cards (using rayui turned_reflection + turned_quads_foil).
        p.keep_target_owner(OWNER_ID);
        let shown = visible_cards(self.pos.value, count, wraps);
        let mut faces = Vec::with_capacity(shown.len());
        for &(idx, d) in &shown {
            let Some(&lang) = langs.get(idx) else { continue };
            let key = (OWNER_ID, card_id(lang.meta().code));
            if let Some(tex) = p.take_prepared_target(key) {
                faces.push((idx, tex, d));
            }
        }

        let s = stage_scale(p);
        let mid_x = p.w * 0.5;
        let mid_y = p.h * 0.505;
        let appear = ease_out_back(age / p.theme.motion.entrance.max(0.01));
        let grow = 0.86 + 0.14 * appear;
        let radius = CARD_RADIUS * s;
        let pop = 1.0 - ease_out(prompt_age / 0.24);
        let arrival_sheen = (pop * (1.0 - pop) * 4.0).clamp(0.0, 1.0);
        let arrival_sweep = -0.15 + (1.0 - pop.clamp(0.0, 1.0)) * 1.45;
        let pad_frac = CARD_PAD / (CARD_H + 2.0 * CARD_PAD);
        let distance = 3.8 * CARD_W * s;

        let card_xform = |d: f32| {
            let pl = LANG_PLACES.place(d);
            let near = (1.0 - d.abs()).max(0.0);
            let launch_scale = 1.0 + 0.18 * exit * near;
            let k = pl[1] * grow * s * launch_scale;
            let spread = 1.0 + 0.26 * exit * (1.0 - near);
            let cx = mid_x + pl[0] * CARD_W * s * spread;
            let w = CARD_W * k;
            let h = CARD_H * k;
            let alpha_mul = pl[3] * enter_fade * (1.0 - exit * if near > 0.5 { 0.92 } else { 1.0 });
            let angle = pl[2] + self.swing.value * near;
            (cx, w, h, k, alpha_mul, angle, near)
        };

        // Drop shadow under front card.
        for &(_, d) in &shown {
            let near = (1.0 - d.abs()).max(0.0);
            if near > 0.05 {
                let (cx, w, h, _, opacity, _, _) = card_xform(d);
                p.shadow_under_opaque(
                    cx - w * 0.5,
                    mid_y - h * 0.5,
                    w,
                    h,
                    radius,
                    22.0,
                    0.46 * near * opacity,
                    opacity >= 0.98,
                );
            }
        }

        // Single premultiplied batch: floor mirror reflections + specular foil cards.
        p.turned_batch(|p| {
            for &(_, tex, d) in &faces {
                let (cx, _, _, k, opacity, angle, _) = card_xform(d);
                let full_w = (CARD_W + 2.0 * CARD_PAD) * k;
                let full_h = (CARD_H + 2.0 * CARD_PAD) * k;
                p.turned_reflection(
                    tex,
                    cx,
                    mid_y,
                    full_w,
                    full_h,
                    angle,
                    0.24 * opacity * (1.0 - exit),
                    0.24,
                    pad_frac,
                    8.0 * s,
                    distance,
                );
            }
            for &(_, tex, d) in &faces {
                let (cx, _, _, k, opacity, angle, near) = card_xform(d);
                let full_w = (CARD_W + 2.0 * CARD_PAD) * k;
                let full_h = (CARD_H + 2.0 * CARD_PAD) * k;
                let tilt_foil = (angle.abs() / 42.0).clamp(0.0, 1.0) * 0.24 * opacity;
                let focus_foil = if near > 0.6 { arrival_sheen * 0.32 * opacity } else { 0.0 };
                let (sweep, foil_strength) = if focus_foil > tilt_foil {
                    (arrival_sweep, focus_foil)
                } else {
                    ((0.54 - angle * 0.015).clamp(0.05, 1.05), tilt_foil)
                };
                p.turned_quads_foil(tex, cx, mid_y, full_w, full_h, angle, opacity, distance, sweep, foil_strength);
            }
        });

        // Luminous pulsing focus ring around the front card.
        if let Some(&(_, d)) = shown.iter().min_by(|a, b| a.1.abs().total_cmp(&b.1.abs())) {
            let ring_vis = (1.0 - 2.4 * d.abs()).clamp(0.0, 1.0) * ui_alpha;
            if ring_vis > 0.01 {
                let (cx, w, h, _, _, _, _) = card_xform(d);
                let rx = cx - w * 0.5;
                let ry = mid_y - h * 0.5;
                let gap = 5.0 + pop * 4.0;
                let ring_c = mix(accent, WHITE, 0.25 + 0.18 * pulse);
                p.outline(
                    rx - gap - 5.0,
                    ry - gap - 5.0,
                    w + 2.0 * (gap + 5.0),
                    h + 2.0 * (gap + 5.0),
                    radius + gap + 5.0,
                    7.0,
                    alpha(ring_c, ring_vis * (0.16 + 0.08 * pulse)),
                );
                p.outline(
                    rx - gap,
                    ry - gap,
                    w + 2.0 * gap,
                    h + 2.0 * gap,
                    radius + gap,
                    3.2,
                    alpha(ring_c, ring_vis * 0.92),
                );
                if arrival_sheen > 0.02 {
                    p.outline(
                        rx - gap - 2.0,
                        ry - gap - 2.0,
                        w + 2.0 * (gap + 2.0),
                        h + 2.0 * (gap + 2.0),
                        radius + gap + 2.0,
                        2.0,
                        alpha(WHITE, arrival_sheen * ring_vis * 0.65),
                    );
                }
            }
        }

        // Subtle left / right carousel direction chevrons.
        if count > 1 && ui_alpha > 0.02 {
            let can_left = wraps || st.selected > 0;
            let can_right = wraps || st.selected + 1 < count;
            let bob = (app.time as f32 * 3.0).sin() * 2.5;
            let chevron_offset = (p.w * 0.44).min(346.0);
            if can_left {
                draw_chevron(p, mid_x - chevron_offset - bob, mid_y, -1.0, alpha(WHITE, ui_alpha * 0.48));
            }
            if can_right {
                draw_chevron(p, mid_x + chevron_offset + bob, mid_y, 1.0, alpha(WHITE, ui_alpha * 0.48));
            }
        }

        // Capsule pagination dots below the reflections.
        let dots_y = p.h - 110.0 + exit * 14.0;
        draw_pagination_dots(p, count, self.pos.value, wraps, dots_y, accent, ui_alpha);

        // Localized gamepad key-hint bar at the bottom.
        let hint_y = p.h - 52.0 + exit * 16.0;
        let confirm_key = if app.swap_ab_hints { "B" } else { "A" };
        draw_picker_hints(p, hint_y, confirm_key, meta.switch_hint, meta.confirm_hint, accent, ui_alpha);
    }

    fn draw_welcome_ceremony(&mut self, p: &mut Painter, app: &App, meta: LanguageMeta, t: f32, accent: Color) {
        let cx = p.w * 0.5;
        let mark_cy = p.h * 0.40;

        // 1. Expanding concentric shockwave ripples on language confirmation (4-vertex SDF rings).
        for (idx, delay, max_r, thick, color) in [
            (0, 0.00f32, 230.0f32, 2.8f32, accent),
            (1, 0.11f32, 180.0f32, 2.0f32, rgb(0x74d4ff)),
        ] {
            let lt = ((t - delay) / 0.92).clamp(0.0, 1.0);
            if lt > 0.0 && lt < 1.0 {
                let r = 46.0 + ease_out(lt) * max_r;
                let a = (1.0 - lt).powi(2) * if idx == 0 { 0.52 } else { 0.36 };
                p.ring(cx, mark_cy, (r - thick).max(0.0), r, 0.0, 360.0, alpha(color, a));
            }
        }

        // 2. Radial burst of 36 deterministic starlight spark particles.
        if t < 1.65 {
            draw_confirm_sparks(p, cx, mark_cy, t, accent);
        }

        // 3. Hero GPU SDF `g_` emblem stroke-on + pen-tip spark + prism sheen.
        let ring = ease_in_out(((t - 0.16) / 0.38).clamp(0.0, 1.0));
        let hook = ease_in_out(((t - 0.44) / 0.48).clamp(0.0, 1.0));
        let cur_in = ease_out(((t - 0.80) / 0.28).clamp(0.0, 1.0));
        let cur_off = -3.8 * (1.0 - cur_in);
        let sheen = if t >= 1.04 && t <= 1.92 {
            -0.35 + ((t - 1.04) / 0.88) * 1.95
        } else {
            -2.0
        };
        let mark_in = ease_out_back(((t - 0.14) / 0.46).clamp(0.0, 1.0));
        let mark_h = 144.0 * (0.86 + 0.14 * mark_in);
        let glow = 0.55 + 0.45 * (t * 3.1).sin().max(0.0);
        let mark_alpha = ease_out(((t - 0.14) / 0.16).clamp(0.0, 1.0));
        self.draw_mark(p, cx, mark_cy, mark_h, ring, hook, cur_off, cur_in, sheen, glow, mark_alpha);

        // 4. Expanding luminous accent divider hairline.
        let line_t = ease_out(((t - 0.84) / 0.42).clamp(0.0, 1.0));
        if line_t > 0.01 {
            let line_w = 132.0 * line_t;
            let line_y = p.h * 0.595;
            p.rect(cx - line_w * 0.5, line_y, line_w, 2.0, 1.0, alpha(accent, 0.58 * line_t));
        }

        // 5. Localized welcome greeting + poetic tagline (fixed font buckets, GPU slide/fade).
        let title_t = ease_out(((t - 0.78) / 0.46).clamp(0.0, 1.0));
        if title_t > 0.005 {
            let ty = p.h * 0.67 + (1.0 - title_t) * 20.0;
            p.text_center(meta.welcome_line, cx, ty + 1.5, 32.0, Weight::Display, alpha(BLACK, 0.38 * title_t));
            p.text_center(meta.welcome_line, cx, ty, 32.0, Weight::Display, alpha(rgb(0xf8fbff), title_t));
        }

        let sub_t = ease_out(((t - 1.06) / 0.44).clamp(0.0, 1.0));
        if sub_t > 0.005 {
            let sy = p.h * 0.755 + (1.0 - sub_t) * 14.0;
            let sub_c = mix(rgb(0xb8d0ee), accent, 0.25);
            p.text_center(meta.tagline, cx, sy, 18.0, Weight::Regular, alpha(sub_c, 0.88 * sub_t));
        }

        // 6. Subtle localized Skip hint after grace period.
        if t >= WELCOME_SKIP_AFTER as f32 {
            let skip_t = ease_out(((t - WELCOME_SKIP_AFTER as f32) / 0.30).clamp(0.0, 1.0));
            let key = if app.swap_ab_hints { "B" } else { "A" };
            draw_skip_hint(p, p.h - 44.0, key, meta.skip_hint, skip_t * 0.65);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_setup(
        &mut self,
        p: &mut Painter,
        app: &App,
        step: SetupStep,
        entered_at: f64,
        selected: usize,
        moved_at: f64,
        accent: Color,
    ) {
        let ent = ease_out(((app.time - entered_at).max(0.0) as f32) / 0.30);
        let prev_op = p.opacity;
        let prev_oy = p.origin.1;
        p.opacity = prev_op * ent;
        p.origin.1 = prev_oy + (1.0 - ent) * 14.0;

        // 1. Compact top progress stepper (`① 语言 ✓ — ② 连接网络 — ③ 准备就绪`).
        draw_setup_stepper(p, app, step, accent);

        // 2. Centered translucent glass card floating over live midnight aurora.
        let card_w = (p.w - 48.0).clamp(400.0, 560.0);
        let card_x = ((p.w - card_w) * 0.5).round();
        let card_y = 56.0;
        let card_h = (p.h - 114.0).max(310.0);
        let card_r = 22.0;

        p.shadow(card_x + 2.0, card_y + 8.0, card_w - 4.0, card_h - 4.0, card_r, 24.0, 0.56);
        p.rect(card_x, card_y, card_w, card_h, card_r, alpha(rgb(0x0d1526), 0.84));
        p.rect(
            card_x + card_r,
            card_y + 1.5,
            card_w - card_r * 2.0,
            1.5,
            0.75,
            alpha(WHITE, 0.24),
        );
        p.outline(card_x, card_y, card_w, card_h, card_r, 1.4, alpha(mix(accent, WHITE, 0.4), 0.26));

        let pop = pop_at(app.time, moved_at);
        match step {
            SetupStep::Network => {
                self.draw_setup_network(p, app, card_x, card_y, card_w, card_h, selected, pop, accent);
            }
            SetupStep::Ready => {
                draw_setup_ready(p, app, card_x, card_y, card_w, card_h, pop, accent);
            }
        }

        // 3. Bottom contextual key-hint pill bar.
        draw_setup_hints(p, app, step, accent);

        p.origin.1 = prev_oy;
        p.opacity = prev_op;
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_setup_network(
        &mut self,
        p: &mut Painter,
        app: &App,
        card_x: f32,
        card_y: f32,
        card_w: f32,
        card_h: f32,
        selected: usize,
        pop: f32,
        accent: Color,
    ) {
        let l = app.lang();
        let mode = app.welcome_network_mode();
        let pad = 20.0;
        let inner_x = card_x + pad;
        let inner_w = card_w - pad * 2.0;

        if mode == SetupNetworkMode::NoHardware {
            draw_setup_no_wifi_card(p, app, inner_x, card_y, inner_w, card_h, pop, accent);
            return;
        }

        // Header badge + title + status subtitle.
        let connected_ssid = app.welcome_connected_ssid();
        let usb_online = app.snapshot.as_ref().is_some_and(|s| s.usb_internet());
        let online = connected_ssid.is_some() || usb_online || app.has_network();

        let badge_s = 42.0;
        let badge_x = inner_x;
        let badge_y = card_y + 18.0;
        let (b_top, b_bot) = if online {
            (rgb(0x2ad18b), rgb(0x167855))
        } else if mode == SetupNetworkMode::WifiOff {
            (rgb(0xe89038), rgb(0x9a4822))
        } else {
            (mix(accent, WHITE, 0.12), rgb(0x1b3a74))
        };
        rounded_gradient(p, badge_x, badge_y, badge_s, badge_s, 13.0, b_top, b_bot);
        let bcx = badge_x + badge_s * 0.5;
        let bcy = badge_y + badge_s * 0.5;
        if online {
            icons::check(p, bcx, bcy + 0.5, 22.0, WHITE);
        } else {
            icons::wifi(p, bcx, bcy + 1.0, 22.0, 3, WHITE, alpha(WHITE, 0.35));
        }

        let text_x = badge_x + badge_s + 14.0;
        let title = match mode {
            SetupNetworkMode::WifiOff => T::OobeWifiOffTitle.get(l),
            _ => T::OobeWifiTitle.get(l),
        };
        p.text_mid(title, text_x, badge_y + 13.0, LABEL, Weight::Bold, WHITE);

        let failed_ssid = app.welcome.as_ref().and_then(|w| w.wifi_failed_ssid.as_deref());
        let (sub_text, sub_col) = if let Some(ssid) = connected_ssid {
            (T::OobeWifiConnectedSub.fmt(l, &[ssid]), mix(rgb(GREEN), WHITE, 0.42))
        } else if usb_online {
            (T::OobeUsbConnectedSub.get(l).into(), mix(rgb(GREEN), WHITE, 0.42))
        } else if let Some(failed) = failed_ssid {
            (T::OobeWifiRetrySub.fmt(l, &[failed]), mix(rgb(RED), WHITE, 0.40))
        } else if mode == SetupNetworkMode::WifiOff {
            (T::OobeWifiOffSub.get(l).into(), rgb(0x9db4d4))
        } else if mode == SetupNetworkMode::Detecting {
            (T::OobeWifiDetecting.get(l).into(), rgb(0x9db4d4))
        } else {
            (T::OobeWifiSub.get(l).into(), rgb(0x9db4d4))
        };
        let sub_max = (inner_x + inner_w - text_x - if app.wifi.scanning { 88.0 } else { 4.0 }).max(100.0);
        let sub_fit = fit_line(p, &sub_text, sub_max, SMALL, Weight::Regular);
        p.text_mid(&sub_fit, text_x, badge_y + 36.0, SMALL, Weight::Regular, sub_col);

        if app.wifi.scanning && mode == SetupNetworkMode::WifiReady {
            let scan_lbl = T::WifiScanning.get(l);
            let sw = p.measure(scan_lbl, SMALL, Weight::Bold);
            let pill_w = (sw + 32.0).min(126.0);
            let px = inner_x + inner_w - pill_w;
            let py = badge_y + 6.0;
            p.rect(px, py, pill_w, 26.0, 13.0, alpha(accent, 0.16));
            icons::spinner(p, px + 14.0, py + 13.0, 5.5, 1.8, mix(accent, WHITE, 0.35));
            let sfit = fit_line(p, scan_lbl, (pill_w - 28.0).max(30.0), SMALL, Weight::Bold);
            p.text_mid(&sfit, px + 24.0, py + 13.0, SMALL, Weight::Bold, mix(accent, WHITE, 0.45));
        }

        // Divider hairline.
        let div_y = card_y + 76.0;
        p.rect(inner_x, div_y, inner_w, 1.0, 0.0, alpha(WHITE, 0.10));

        // Skip rendering the inner list behind an open full-width password keyboard.
        if app.keyboard.is_some() {
            return;
        }

        let rows = app.welcome_network_rows();
        let list_top = div_y + 10.0;
        let list_h = (card_y + card_h - list_top - 12.0).max(120.0);
        const ROW_H: f32 = 46.0;
        const ROW_GAP: f32 = 6.0;
        const ROW_STEP: f32 = ROW_H + ROW_GAP;

        // Inline status banner above rows while waiting for initial scan or when no networks found.
        let mut banner_h = 0.0f32;
        if mode == SetupNetworkMode::Detecting
            || (mode == SetupNetworkMode::WifiReady && app.wifi.networks.is_none())
        {
            banner_h = 54.0;
            let by = list_top;
            p.rect(inner_x, by, inner_w, 46.0, 12.0, alpha(accent, 0.10));
            icons::spinner(p, inner_x + 24.0, by + 23.0, 7.5, 2.2, accent);
            let msg = if mode == SetupNetworkMode::Detecting {
                T::OobeWifiDetecting.get(l)
            } else {
                T::WifiScanning.get(l)
            };
            p.text_mid(msg, inner_x + 44.0, by + 23.0, CAPTION, Weight::Regular, rgb(0xd4e4fa));
        } else if mode == SetupNetworkMode::WifiReady
            && app.wifi.networks.as_ref().is_some_and(|n| n.is_empty())
            && !app.wifi.scanning
        {
            banner_h = 46.0;
            p.text_center(
                T::OobeWifiEmpty.get(l),
                inner_x + inner_w * 0.5,
                list_top + 18.0,
                SMALL,
                Weight::Regular,
                rgb(0x9cb2d0),
            );
        }

        let viewport_y = list_top + banner_h;
        let viewport_h = (list_h - banner_h).max(60.0);
        let total_h = rows.len() as f32 * ROW_STEP;
        let max_scroll = (total_h - viewport_h).max(0.0);
        let scroll = self.setup_scroll.clamp(0.0, max_scroll);
        let has_bar = max_scroll > 1.0;
        let row_w = if has_bar { inner_w - 10.0 } else { inner_w };

        p.push_clip(Rect::new(inner_x - 4.0, viewport_y - 3.0, inner_w + 8.0, viewport_h + 6.0));
        for (idx, row) in rows.iter().enumerate() {
            let ry = viewport_y + idx as f32 * ROW_STEP - scroll;
            if ry + ROW_H < viewport_y - 4.0 || ry > viewport_y + viewport_h + 4.0 {
                continue;
            }
            let focused = idx == selected;
            let cy = ry + ROW_H * 0.5;

            match row {
                SetupNetworkRow::Continue => {
                    let fill = if focused {
                        rgb(GREEN)
                    } else {
                        alpha(rgb(GREEN), 0.22)
                    };
                    let fg = if focused { ink_on(rgb(GREEN)) } else { mix(rgb(GREEN), WHITE, 0.55) };
                    p.rect(inner_x, ry, row_w, ROW_H, 13.0, fill);
                    if focused {
                        p.outline(
                            inner_x - 2.0 - pop * 1.5,
                            ry - 2.0 - pop * 1.5,
                            row_w + 4.0 + pop * 3.0,
                            ROW_H + 4.0 + pop * 3.0,
                            15.0,
                            2.4,
                            mix(rgb(GREEN), WHITE, 0.45),
                        );
                    }
                    icons::check(p, inner_x + 22.0, cy + 0.5, 16.0, fg);
                    p.text_mid(T::OobeWifiContinue.get(l), inner_x + 42.0, cy, CAPTION, Weight::Bold, fg);
                    let key_lbl = chrome::glyph(app, "A");
                    let kcx = inner_x + row_w - 24.0;
                    p.circle(kcx, cy, 11.0, alpha(fg, 0.20));
                    p.text_center(key_lbl, kcx, cy, SMALL, Weight::Bold, fg);
                }
                SetupNetworkRow::TurnOnWifi => {
                    let turning = app.wifi.switching == Some(true);
                    let bg = if focused { alpha(accent, 0.30) } else { alpha(WHITE, 0.06) };
                    p.rect(inner_x, ry, row_w, ROW_H, 12.0, bg);
                    if focused {
                        p.outline(inner_x, ry, row_w, ROW_H, 12.0, 2.2, mix(accent, WHITE, 0.25));
                    }
                    if turning {
                        icons::spinner(p, inner_x + 22.0, cy, 7.0, 2.0, accent);
                    } else {
                        icons::wifi(p, inner_x + 22.0, cy + 1.0, 17.0, 3, WHITE, alpha(WHITE, 0.3));
                    }
                    let lbl = if turning { T::WifiStarting.get(l) } else { T::OobeWifiTurnOn.get(l) };
                    p.text_mid(lbl, inner_x + 42.0, cy, CAPTION, Weight::Bold, WHITE);
                }
                SetupNetworkRow::Wifi {
                    ssid,
                    signal,
                    secured,
                    known,
                    connected,
                    connecting,
                } => {
                    let bg = if focused {
                        alpha(accent, 0.28)
                    } else if *connected {
                        alpha(rgb(GREEN), 0.14)
                    } else {
                        alpha(WHITE, 0.055)
                    };
                    p.rect(inner_x, ry, row_w, ROW_H, 12.0, bg);
                    if focused {
                        p.outline(inner_x, ry, row_w, ROW_H, 12.0, 2.2, mix(accent, WHITE, 0.25));
                    } else if *connected {
                        p.outline(inner_x, ry, row_w, ROW_H, 12.0, 1.2, alpha(rgb(GREEN), 0.45));
                    }

                    let mut rx = inner_x + row_w - 14.0;
                    let bars = 1 + (*signal / 26).min(3);
                    icons::wifi(p, rx - 10.0, cy, 17.0, bars, WHITE, alpha(WHITE, 0.24));
                    rx -= 26.0;
                    if *secured {
                        draw_glyph(p, Glyph::Lock, rx - 7.0, cy, 12.0, rgb(0xb8cae4), rgb(0x0d1526));
                        rx -= 20.0;
                    }
                    if *connecting {
                        let txt = T::WifiConnecting.get(l);
                        let sw = p.measure(txt, SMALL, Weight::Bold);
                        p.text_right(txt, rx, cy, SMALL, Weight::Bold, mix(accent, WHITE, 0.4));
                        icons::spinner(p, rx - sw - 12.0, cy, 6.0, 1.9, accent);
                        rx -= sw + 24.0;
                    } else if *connected {
                        let txt = T::WifiConnected.get(l);
                        let sw = p.measure(txt, SMALL, Weight::Bold);
                        let pw = sw + 18.0;
                        p.rect(rx - pw, cy - 11.0, pw, 22.0, 11.0, alpha(rgb(GREEN), 0.26));
                        p.text_center(txt, rx - pw * 0.5, cy, SMALL, Weight::Bold, mix(rgb(GREEN), WHITE, 0.5));
                        rx -= pw + 8.0;
                    } else if *known {
                        let txt = T::WifiSaved.get(l);
                        let sw = p.measure(txt, SMALL, Weight::Regular);
                        p.text_right(txt, rx, cy, SMALL, Weight::Regular, rgb(0x9bb2d4));
                        rx -= sw + 10.0;
                    }

                    let wt = if focused || *connected { Weight::Bold } else { Weight::Regular };
                    let ssid_max = (rx - (inner_x + 14.0) - 6.0).max(60.0);
                    let ssid_fit = fit_line(p, ssid, ssid_max, CAPTION, wt);
                    p.text_mid(&ssid_fit, inner_x + 14.0, cy, CAPTION, wt, WHITE);
                }
                SetupNetworkRow::Rescan => {
                    let bg = if focused { alpha(accent, 0.26) } else { alpha(WHITE, 0.04) };
                    p.rect(inner_x, ry, row_w, ROW_H, 12.0, bg);
                    if focused {
                        p.outline(inner_x, ry, row_w, ROW_H, 12.0, 2.0, mix(accent, WHITE, 0.25));
                    }
                    if app.wifi.scanning {
                        icons::spinner(p, inner_x + 22.0, cy, 6.5, 2.0, accent);
                    } else {
                        draw_glyph(p, Glyph::Globe, inner_x + 22.0, cy, 15.0, mix(accent, WHITE, 0.4), rgb(0x0d1526));
                    }
                    p.text_mid(
                        T::OobeWifiRescan.get(l),
                        inner_x + 40.0,
                        cy,
                        CAPTION,
                        if focused { Weight::Bold } else { Weight::Regular },
                        if focused { WHITE } else { rgb(0xc4d6f0) },
                    );
                }
                SetupNetworkRow::Skip => {
                    let bg = if focused { alpha(WHITE, 0.16) } else { alpha(WHITE, 0.03) };
                    p.rect(inner_x, ry, row_w, ROW_H, 12.0, bg);
                    if focused {
                        p.outline(inner_x, ry, row_w, ROW_H, 12.0, 2.0, alpha(WHITE, 0.65));
                    }
                    p.text_mid(
                        T::OobeWifiSkip.get(l),
                        inner_x + 16.0,
                        cy,
                        CAPTION,
                        if focused { Weight::Bold } else { Weight::Regular },
                        if focused { WHITE } else { rgb(0x9bb0ce) },
                    );
                    p.text_right("→", inner_x + row_w - 16.0, cy, CAPTION, Weight::Bold, alpha(WHITE, 0.55));
                }
            }
        }
        p.pop_clip();

        if has_bar {
            draw_scrollbar(p, inner_x + inner_w - 4.0, viewport_y + 4.0, (viewport_h - 8.0).max(20.0), scroll, total_h);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_setup_stepper(p: &mut Painter, app: &App, step: SetupStep, accent: Color) {
    let l = app.lang();
    let cy = 30.0;
    let items: [(&str, u8); 3] = [
        (T::OobeStepLang.get(l), 2), // always done once past Picker
        (
            T::OobeStepNetwork.get(l),
            match step {
                SetupStep::Network => 1,
                SetupStep::Ready => 2,
            },
        ),
        (
            T::OobeStepReady.get(l),
            match step {
                SetupStep::Network => 0,
                SetupStep::Ready => 1,
            },
        ),
    ];

    let gap = 10.0;
    let line_w = 24.0;
    let pill_h = 26.0;
    let widths: [f32; 3] = [
        p.measure(items[0].0, SMALL, Weight::Bold) + 34.0,
        p.measure(items[1].0, SMALL, Weight::Bold) + 34.0,
        p.measure(items[2].0, SMALL, Weight::Bold) + 34.0,
    ];
    let total_w = widths[0] + widths[1] + widths[2] + (line_w + gap * 2.0) * 2.0;
    let mut x = ((p.w - total_w) * 0.5).max(12.0);

    for (idx, ((lbl, state), pw)) in items.iter().zip(widths.iter()).enumerate() {
        let (bg, fg, border) = match state {
            2 => (alpha(rgb(GREEN), 0.20), mix(rgb(GREEN), WHITE, 0.55), alpha(rgb(GREEN), 0.45)),
            1 => (alpha(accent, 0.30), WHITE, mix(accent, WHITE, 0.35)),
            _ => (alpha(WHITE, 0.06), rgb(0x7d92b4), alpha(WHITE, 0.12)),
        };
        p.rect(x, cy - pill_h * 0.5, *pw, pill_h, pill_h * 0.5, bg);
        p.outline(x, cy - pill_h * 0.5, *pw, pill_h, pill_h * 0.5, 1.1, border);
        let dcx = x + 13.0;
        if *state == 2 {
            p.circle(dcx, cy, 7.5, rgb(GREEN));
            icons::check(p, dcx, cy + 0.5, 9.0, WHITE);
        } else {
            let num = match idx {
                0 => "1",
                1 => "2",
                _ => "3",
            };
            p.circle(dcx, cy, 7.5, if *state == 1 { accent } else { alpha(WHITE, 0.16) });
            p.text_center(num, dcx, cy, 15.0, Weight::Bold, if *state == 1 { ink_on(accent) } else { rgb(0x9fb2ce) });
        }
        p.text_mid(lbl, x + 25.0, cy, SMALL, Weight::Bold, fg);
        x += *pw;
        if idx < 2 {
            let line_col = if *state == 2 { alpha(rgb(GREEN), 0.55) } else { alpha(WHITE, 0.18) };
            p.rect(x + gap, cy - 1.0, line_w, 2.0, 1.0, line_col);
            x += line_w + gap * 2.0;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_setup_no_wifi_card(
    p: &mut Painter,
    app: &App,
    inner_x: f32,
    card_y: f32,
    inner_w: f32,
    card_h: f32,
    pop: f32,
    accent: Color,
) {
    let l = app.lang();
    let usb_online = app.snapshot.as_ref().is_some_and(|s| s.usb_internet());

    // Header badge + title + subtitle.
    let badge_s = 44.0;
    let badge_y = card_y + 18.0;
    rounded_gradient(p, inner_x, badge_y, badge_s, badge_s, 14.0, rgb(0x28c7b8), rgb(0x1f4f8a));
    draw_glyph(
        p,
        Glyph::Storage,
        inner_x + badge_s * 0.5,
        badge_y + badge_s * 0.5,
        22.0,
        WHITE,
        rgb(0x1f4f8a),
    );
    let tx = inner_x + badge_s + 14.0;
    p.text_mid(T::OobeNoWifiTitle.get(l), tx, badge_y + 14.0, LABEL, Weight::Bold, WHITE);
    let sub = if usb_online {
        T::OobeUsbConnectedSub.get(l)
    } else {
        T::OobeNoWifiSub.get(l)
    };
    let sub_col = if usb_online { mix(rgb(GREEN), WHITE, 0.45) } else { rgb(0xa3b9d8) };
    let sub_max = (inner_x + inner_w - tx - 4.0).max(120.0);
    let sub_fit = fit_line(p, sub, sub_max, SMALL, Weight::Regular);
    p.text_mid(&sub_fit, tx, badge_y + 38.0, SMALL, Weight::Regular, sub_col);

    // Two clear offline / USB / TF-card onboarding cards.
    let rows: [(Color, bool, &str, &str); 2] = [
        (
            rgb(BLUE),
            false,
            T::OobeNoWifiUsbTitle.get(l),
            T::OobeNoWifiUsbBody.get(l),
        ),
        (
            rgb(TEAL),
            true,
            T::OobeNoWifiTfTitle.get(l),
            T::OobeNoWifiTfBody.get(l),
        ),
    ];
    let mut y = card_y + 84.0;
    let box_h = 88.0;
    for (col, is_tf, title, body) in rows {
        p.rect(inner_x, y, inner_w, box_h, 14.0, alpha(WHITE, 0.055));
        p.outline(inner_x, y, inner_w, box_h, 14.0, 1.1, alpha(col, 0.32));
        let ic_s = 40.0;
        let ic_x = inner_x + 14.0;
        let ic_y = y + (box_h - ic_s) * 0.5;
        p.rect(ic_x, ic_y, ic_s, ic_s, 11.0, alpha(col, 0.22));
        if is_tf {
            draw_sd_card_icon(p, ic_x + ic_s * 0.5, ic_y + ic_s * 0.5, 22.0, mix(col, WHITE, 0.35), rgb(0x0d1526));
        } else {
            draw_glyph(p, Glyph::Globe, ic_x + ic_s * 0.5, ic_y + ic_s * 0.5, 20.0, mix(col, WHITE, 0.35), rgb(0x0d1526));
        }
        let bx = ic_x + ic_s + 14.0;
        let bw = (inner_x + inner_w - bx - 14.0).max(120.0);
        let tfit = fit_line(p, title, bw, CAPTION, Weight::Bold);
        p.text_mid(&tfit, bx, y + 23.0, CAPTION, Weight::Bold, WHITE);
        let lines: Vec<String> = p.wrap(body, bw, SMALL, Weight::Regular).into_iter().take(2).collect();
        for (li, line) in lines.iter().enumerate() {
            p.text_mid(line, bx, y + 48.0 + li as f32 * 20.0, SMALL, Weight::Regular, rgb(0xb3c7e2));
        }
        y += box_h + 12.0;
    }

    // Centered primary glowing `[A] 知道了，继续` CTA button.
    let btn_h = 44.0;
    let btn_y = (card_y + card_h - btn_h - 18.0).max(y + 4.0);
    draw_setup_cta(p, app, inner_x + inner_w * 0.5, btn_y + btn_h * 0.5, T::OobeNoWifiContinue.get(l), accent, pop);
}

#[allow(clippy::too_many_arguments)]
fn draw_setup_ready(
    p: &mut Painter,
    app: &App,
    card_x: f32,
    card_y: f32,
    card_w: f32,
    card_h: f32,
    pop: f32,
    accent: Color,
) {
    let l = app.lang();
    let pad = 20.0;
    let inner_x = card_x + pad;
    let inner_w = card_w - pad * 2.0;

    // Header green check emblem + title + network status chip.
    let badge_s = 44.0;
    let badge_y = card_y + 18.0;
    rounded_gradient(p, inner_x, badge_y, badge_s, badge_s, 14.0, rgb(0x2cd892), rgb(0x167855));
    icons::check(p, inner_x + badge_s * 0.5, badge_y + badge_s * 0.5 + 0.5, 24.0, WHITE);

    let tx = inner_x + badge_s + 14.0;
    p.text_mid(T::OobeReadyTitle.get(l), tx, badge_y + 14.0, LABEL, Weight::Bold, WHITE);

    let connected_ssid = app.welcome_connected_ssid();
    let usb_online = app.snapshot.as_ref().is_some_and(|s| s.usb_internet());
    let (chip_txt, chip_col) = if let Some(ssid) = connected_ssid {
        (T::OobeWifiConnectedSub.fmt(l, &[ssid]), rgb(GREEN))
    } else if usb_online {
        (T::OobeUsbConnectedSub.get(l).into(), rgb(GREEN))
    } else {
        (T::OobeReadyOfflineChip.get(l).into(), rgb(ORANGE))
    };
    let chip_max = (inner_x + inner_w - tx - 16.0).max(120.0);
    let chip_fit = fit_line(p, &chip_txt, chip_max, SMALL, Weight::Bold);
    p.circle(tx + 5.0, badge_y + 38.0, 4.0, chip_col);
    p.text_mid(&chip_fit, tx + 15.0, badge_y + 38.0, SMALL, Weight::Bold, mix(chip_col, WHITE, 0.45));

    // Three ultra-clear quick-start rows.
    let tips: [(Color, u8, &str, &str); 3] = [
        (rgb(BLUE), 0, T::OobeReadyStoreTitle.get(l), T::OobeReadyStoreBody.get(l)),
        (rgb(TEAL), 1, T::OobeReadyRomsTitle.get(l), T::OobeReadyRomsBody.get(l)),
        (accent, 2, T::OobeReadyControlsTitle.get(l), T::OobeReadyControlsBody.get(l)),
    ];
    let mut y = card_y + 82.0;
    let row_h = 62.0;
    for (col, kind, title, body) in tips {
        p.rect(inner_x, y, inner_w, row_h, 13.0, alpha(WHITE, 0.055));
        let ic_s = 36.0;
        let ic_x = inner_x + 12.0;
        let ic_y = y + (row_h - ic_s) * 0.5;
        p.rect(ic_x, ic_y, ic_s, ic_s, 10.0, alpha(col, 0.22));
        let ic_cx = ic_x + ic_s * 0.5;
        let ic_cy = ic_y + ic_s * 0.5;
        match kind {
            0 => draw_glyph(p, Glyph::Bag, ic_cx, ic_cy, 18.0, mix(col, WHITE, 0.35), rgb(0x0d1526)),
            1 => draw_sd_card_icon(p, ic_cx, ic_cy, 20.0, mix(col, WHITE, 0.35), rgb(0x0d1526)),
            _ => draw_glyph(p, Glyph::Info, ic_cx, ic_cy, 18.0, mix(col, WHITE, 0.35), rgb(0x0d1526)),
        }
        let bx = ic_x + ic_s + 12.0;
        let bw = (inner_x + inner_w - bx - 12.0).max(120.0);
        p.text_mid(title, bx, y + 20.0, CAPTION, Weight::Bold, WHITE);
        let bfit = fit_line(p, body, bw, SMALL, Weight::Regular);
        p.text_mid(&bfit, bx, y + 44.0, SMALL, Weight::Regular, rgb(0xb3c7e2));
        y += row_h + 8.0;
    }

    // Centered primary glowing `[A] 开始使用` button.
    let btn_h = 44.0;
    let btn_y = (card_y + card_h - btn_h - 16.0).max(y + 4.0);
    draw_setup_cta(p, app, card_x + card_w * 0.5, btn_y + btn_h * 0.5, T::OobeReadyStartBtn.get(l), accent, pop);
}

fn draw_setup_cta(p: &mut Painter, app: &App, cx: f32, cy: f32, lbl: &str, accent: Color, pop: f32) {
    let key_lbl = chrome::glyph(app, "A");
    let tw = p.measure(lbl, CAPTION, Weight::Bold);
    let bw = (tw + 82.0).clamp(200.0, 290.0);
    let bh = 44.0;
    let bx = (cx - bw * 0.5).round();
    let by = (cy - bh * 0.5).round();
    p.shadow(bx, by + 3.0, bw, bh, bh * 0.5, 14.0, 0.48);
    p.rect(bx, by, bw, bh, bh * 0.5, accent);
    let pad = 3.0 + pop * 2.5;
    p.outline(
        bx - pad,
        by - pad,
        bw + pad * 2.0,
        bh + pad * 2.0,
        bh * 0.5 + pad,
        2.6,
        mix(accent, WHITE, 0.45),
    );
    let fg = ink_on(accent);
    let kcx = bx + 28.0;
    p.circle(kcx, cy, 11.0, alpha(fg, 0.20));
    p.text_center(key_lbl, kcx, cy, SMALL, Weight::Bold, fg);
    p.text_center(lbl, cx + 10.0, cy, CAPTION, Weight::Bold, fg);
}

fn draw_setup_hints(p: &mut Painter, app: &App, step: SetupStep, accent: Color) {
    let l = app.lang();
    let cy = p.h - 26.0;
    let key_a = chrome::glyph(app, "A");
    let key_b = chrome::glyph(app, "B");
    let pairs: Vec<(&str, &str, bool)> = match step {
        SetupStep::Network => {
            if app.welcome_network_mode() == SetupNetworkMode::WifiReady {
                vec![
                    ("↑↓", T::OobeHintSelect.get(l), false),
                    (key_a, T::OobeHintConfirm.get(l), true),
                    ("Y", T::OobeHintRescan.get(l), false),
                    ("X", T::OobeHintSkip.get(l), false),
                    (key_b, T::OobeHintBackLang.get(l), false),
                ]
            } else {
                vec![
                    (key_a, T::OobeHintConfirm.get(l), true),
                    ("X", T::OobeHintSkip.get(l), false),
                    (key_b, T::OobeHintBackLang.get(l), false),
                ]
            }
        }
        SetupStep::Ready => vec![
            (key_a, T::OobeReadyStartBtn.get(l), true),
            (key_b, T::OobeHintBack.get(l), false),
        ],
    };

    let gap_in = 6.0;
    let gap_mid = 16.0;
    let mut widths: Vec<(f32, f32)> = Vec::with_capacity(pairs.len());
    let mut inner_w = 0.0f32;
    for (idx, (k, lbl, _)) in pairs.iter().enumerate() {
        let kw = (p.measure(k, 15.0, Weight::Bold) + 12.0).max(22.0);
        let lw = p.measure(lbl, SMALL, Weight::Regular);
        widths.push((kw, lw));
        inner_w += kw + gap_in + lw + if idx + 1 < pairs.len() { gap_mid } else { 0.0 };
    }
    let pill_w = (inner_w + 30.0).min(p.w - 20.0);
    let pill_h = 34.0;
    let px = ((p.w - pill_w) * 0.5).round();
    let py = (cy - pill_h * 0.5).round();

    p.rect(px, py, pill_w, pill_h, pill_h * 0.5, alpha(rgb(0x10182b), 0.78));
    p.outline(px, py, pill_w, pill_h, pill_h * 0.5, 1.1, alpha(WHITE, 0.14));

    let mut x = px + (pill_w - inner_w).max(16.0) * 0.5;
    let cap_h = 22.0;
    for ((k, lbl, primary), (kw, lw)) in pairs.iter().zip(widths.iter()) {
        if x + *kw + gap_in + *lw > px + pill_w - 8.0 {
            break;
        }
        if *primary {
            p.rect(x, cy - cap_h * 0.5, *kw, cap_h, cap_h * 0.5, alpha(accent, 0.28));
            p.outline(x, cy - cap_h * 0.5, *kw, cap_h, cap_h * 0.5, 1.1, alpha(accent, 0.75));
            p.text_center(k, x + *kw * 0.5, cy, 15.0, Weight::Bold, mix(accent, WHITE, 0.55));
        } else {
            p.rect(x, cy - cap_h * 0.5, *kw, cap_h, cap_h * 0.5, alpha(WHITE, 0.12));
            p.text_center(k, x + *kw * 0.5, cy, 15.0, Weight::Bold, rgb(0xe6f0ff));
        }
        x += *kw + gap_in;
        p.text_mid(lbl, x, cy, SMALL, Weight::Regular, if *primary { WHITE } else { rgb(0xcbd9ee) });
        x += *lw + gap_mid;
    }
}

fn paint_language_card(p: &mut Painter, meta: LanguageMeta) {
    let (w, h, r) = (CARD_W, CARD_H, CARD_RADIUS);
    let top_c = rgb(meta.card_top);
    let bot_c = rgb(meta.card_bottom);
    let accent = Color { r: meta.aurora_tint[0], g: meta.aurora_tint[1], b: meta.aurora_tint[2], a: 255 };

    // Seamless rounded vertical jewel gradient (no scissor inside FBO):
    // 1. Full rounded card in bot_c provides the bottom rounded cap [h - r, h].
    // 2. Top rounded rect in top_c provides the top rounded cap [0, r].
    // 3. Middle vertical gradient [r, h - r] smoothly joins top_c -> bot_c and covers the inner corners of step 2.
    p.rect(0.0, 0.0, w, h, r, bot_c);
    p.rect(0.0, 0.0, w, r * 2.0, r, top_c);
    p.gradient_v(0.0, r, w, (h - r * 2.0).max(1.0), top_c, bot_c);

    // Inner accent halo strictly inside the card body (never bleeds into transparent CARD_PAD).
    p.circle_gradient(w * 0.5, 78.0, 66.0, alpha(accent, 0.26), alpha(accent, 0.0));

    // Top language code capsule pill (`ZH · CN` / `EN · INTL`).
    let badge_w = (p.measure(meta.badge, 13.0, Weight::Bold) + 22.0).clamp(64.0, w - 44.0);
    let badge_h = 24.0;
    let bx = (w - badge_w) * 0.5;
    let by = 20.0;
    p.rect(bx, by, badge_w, badge_h, badge_h * 0.5, alpha(accent, 0.16));
    p.outline(bx, by, badge_w, badge_h, badge_h * 0.5, 1.2, alpha(accent, 0.48));
    p.text_center(meta.badge, w * 0.5, by + badge_h * 0.5, 13.0, Weight::Bold, mix(accent, WHITE, 0.52));

    // Hero script emblem (`中` / `Aa`) centered in the upper-middle jewel zone.
    p.text_center(meta.script_glyph, w * 0.5, 83.0 + 1.5, 44.0, Weight::Display, alpha(BLACK, 0.35));
    p.text_center(meta.script_glyph, w * 0.5, 83.0, 44.0, Weight::Display, WHITE);

    // Bold native language name (`简体中文` / `English`).
    p.text_center(meta.native_name, w * 0.5, 137.0, 26.0, Weight::Display, rgb(0xf7faff));

    // Localized OS subtitle (`质子 OS` / `Gizlet OS`).
    p.text_center(meta.os_name, w * 0.5, 166.0, 15.0, Weight::Regular, alpha(rgb(0xc6d8f2), 0.78));

    // Top glass bevel specular line + subtle tinted card contour.
    p.rect(r * 0.85, 1.5, w - r * 1.7, 1.5, 0.75, alpha(WHITE, 0.30));
    p.outline(0.0, 0.0, w, h, r, 1.5, alpha(mix(accent, WHITE, 0.30), 0.40));
}

fn draw_stardust(p: &Painter, time: f32, accent: Color, alpha_mul: f32, boost_t: f32) {
    if alpha_mul <= 0.01 {
        return;
    }
    const COUNT: usize = 24;
    let speed_boost = 1.0 + 1.8 * (boost_t / 0.8).clamp(0.0, 1.0);
    for i in 0..COUNT {
        let f = i as f32;
        let seed_x = (f * 0.618_033_98).fract();
        let seed_y = ((f * 0.381_966_02) + 0.17).fract();
        let speed = (0.014 + (i % 5) as f32 * 0.0045) * speed_boost;
        let y_frac = (seed_y - time * speed).rem_euclid(1.0);
        let drift = (time * (0.45 + (i % 3) as f32 * 0.18) + f * 1.7).sin() * 14.0;
        let x = seed_x * p.w + drift;
        let y = y_frac * p.h;
        let twinkle = 0.42 + 0.58 * (time * (1.8 + (i % 4) as f32 * 0.55) + f * 2.3).sin().abs();
        let r = 1.3 + (i % 3) as f32 * 0.65;
        let col = if i % 3 == 0 { mix(WHITE, accent, 0.65) } else { rgb(0xd4e8ff) };
        p.circle(x, y, r, alpha(col, 0.34 * twinkle * alpha_mul));
    }
}

fn draw_confirm_sparks(p: &Painter, cx: f32, cy: f32, t: f32, accent: Color) {
    const SPARKS: usize = 36;
    for i in 0..SPARKS {
        let f = i as f32;
        let angle = (f / SPARKS as f32) * TAU + (f * 1.618).sin() * 0.14;
        let speed = 135.0 + (i % 7) as f32 * 36.0;
        let life = 0.85 + (i % 5) as f32 * 0.16;
        let u = (t / life).clamp(0.0, 1.0);
        if u >= 1.0 {
            continue;
        }
        // Exponential drag so sparks burst briskly then float smoothly outward.
        let dist = speed * (1.0 - (-3.2 * t).exp()) / 2.2;
        let x = cx + angle.cos() * dist;
        let y = cy + angle.sin() * dist - 14.0 * u * u;
        let fade = (1.0 - u).powi(2) * (0.65 + 0.35 * (t * 14.0 + f * 2.1).sin().abs());
        let r = (2.8 - 1.5 * u).max(0.8) * if i % 4 == 0 { 1.35 } else { 1.0 };
        let col = match i % 3 {
            0 => accent,
            1 => rgb(0x8ae4ff),
            _ => WHITE,
        };
        p.circle(x, y, r, alpha(col, 0.90 * fade));
    }
}

fn draw_globe_icon(p: &Painter, cx: f32, cy: f32, r: f32, col: Color) {
    if col.a == 0 {
        return;
    }
    p.outline(cx - r, cy - r, r * 2.0, r * 2.0, r, 1.6, col);
    // Meridian oval + equator line.
    let rx = r * 0.52;
    p.outline(cx - rx, cy - r, rx * 2.0, r * 2.0, rx, 1.3, alpha(col, 0.82));
    p.rect(cx - r + 1.5, cy - 0.65, (r - 1.5) * 2.0, 1.3, 0.65, alpha(col, 0.85));
}

fn draw_chevron(p: &Painter, cx: f32, cy: f32, dir: f32, col: Color) {
    if col.a == 0 {
        return;
    }
    let sx = (cx + p.origin.0) * p.scale;
    let sy = (cy + p.origin.1) * p.scale;
    let arm = 8.0 * p.scale;
    let thick = 2.4 * p.scale;
    let tip = ffi::Vector2 { x: sx + dir * arm * 0.55, y: sy };
    let top = ffi::Vector2 { x: sx - dir * arm * 0.45, y: sy - arm };
    let bot = ffi::Vector2 { x: sx - dir * arm * 0.45, y: sy + arm };
    unsafe {
        ffi::DrawLineEx(top, tip, thick, col);
        ffi::DrawLineEx(tip, bot, thick, col);
    }
}

fn draw_pagination_dots(p: &Painter, count: usize, pos: f32, wraps: bool, cy: f32, accent: Color, alpha_mul: f32) {
    if count == 0 || alpha_mul <= 0.01 {
        return;
    }
    let gap = 10.0;
    let dot_h = 6.0;
    let widths: Vec<f32> = (0..count)
        .map(|k| {
            let d = card_distance(k, pos, count, wraps).abs();
            let active = (1.0 - d).clamp(0.0, 1.0);
            6.0 + 16.0 * active
        })
        .collect();
    let total_w: f32 = widths.iter().sum::<f32>() + gap * (count.saturating_sub(1) as f32);
    let mut x = p.w * 0.5 - total_w * 0.5;
    for (k, &w) in widths.iter().enumerate() {
        let d = card_distance(k, pos, count, wraps).abs();
        let active = (1.0 - d).clamp(0.0, 1.0);
        let c = mix(alpha(WHITE, 0.28), accent, active);
        p.rect(x, cy - dot_h * 0.5, w, dot_h, dot_h * 0.5, alpha(c, alpha_mul * (0.45 + 0.55 * active)));
        x += w + gap;
    }
}

fn draw_picker_hints(
    p: &mut Painter,
    cy: f32,
    confirm_key: &str,
    switch_hint: &str,
    confirm_hint: &str,
    accent: Color,
    alpha_mul: f32,
) {
    if alpha_mul <= 0.01 {
        return;
    }
    let k1 = "← →";
    let k1_w = p.measure(k1, 15.0, Weight::Bold) + 18.0;
    let l1_w = p.measure(switch_hint, 16.0, Weight::Regular);
    let k2_w = (p.measure(confirm_key, 15.0, Weight::Bold) + 16.0).max(26.0);
    let l2_w = p.measure(confirm_hint, 16.0, Weight::Regular);
    let gap_in = 10.0;
    let gap_mid = 30.0;
    let inner_w = k1_w + gap_in + l1_w + gap_mid + k2_w + gap_in + l2_w;
    let pill_w = inner_w + 36.0;
    let pill_h = 40.0;
    let px = (p.w - pill_w) * 0.5;
    let py = cy - pill_h * 0.5;

    p.rect(px, py, pill_w, pill_h, pill_h * 0.5, alpha(rgb(0x10182b), 0.72 * alpha_mul));
    p.outline(px, py, pill_w, pill_h, pill_h * 0.5, 1.2, alpha(WHITE, 0.14 * alpha_mul));

    let mut x = px + 18.0;
    let cap_h = 26.0;
    let cap_y = cy - cap_h * 0.5;
    p.rect(x, cap_y, k1_w, cap_h, cap_h * 0.5, alpha(WHITE, 0.12 * alpha_mul));
    p.outline(x, cap_y, k1_w, cap_h, cap_h * 0.5, 1.0, alpha(WHITE, 0.24 * alpha_mul));
    p.text_center(k1, x + k1_w * 0.5, cy, 15.0, Weight::Bold, alpha(rgb(0xe8f0ff), alpha_mul));
    x += k1_w + gap_in;
    p.text(switch_hint, x, cy - 8.5, 16.0, Weight::Regular, alpha(rgb(0xd4e1f5), 0.88 * alpha_mul));
    x += l1_w + gap_mid;

    p.rect(x, cap_y, k2_w, cap_h, cap_h * 0.5, alpha(accent, 0.24 * alpha_mul));
    p.outline(x, cap_y, k2_w, cap_h, cap_h * 0.5, 1.2, alpha(accent, 0.72 * alpha_mul));
    p.text_center(confirm_key, x + k2_w * 0.5, cy, 15.0, Weight::Bold, alpha(mix(accent, WHITE, 0.55), alpha_mul));
    x += k2_w + gap_in;
    p.text(confirm_hint, x, cy - 8.5, 16.0, Weight::Regular, alpha(rgb(0xf4f8ff), 0.96 * alpha_mul));
}

fn draw_skip_hint(p: &mut Painter, cy: f32, key: &str, label: &str, alpha_mul: f32) {
    if alpha_mul <= 0.01 {
        return;
    }
    let kw = (p.measure(key, 15.0, Weight::Bold) + 14.0).max(24.0);
    let lw = p.measure(label, 15.0, Weight::Bold);
    let total = kw + 8.0 + lw;
    let x = (p.w - total) * 0.5;
    let ch = 22.0;
    p.rect(x, cy - ch * 0.5, kw, ch, ch * 0.5, alpha(WHITE, 0.14 * alpha_mul));
    p.text_center(key, x + kw * 0.5, cy, 15.0, Weight::Bold, alpha(WHITE, alpha_mul));
    p.text(label, x + kw + 8.0, cy - 8.0, 15.0, Weight::Bold, alpha(rgb(0xd4e2f8), alpha_mul));
}

fn draw_shader_quad(p: &Painter, x: f32, y: f32, w: f32, h: f32, tint: Color) {
    let x0 = (x + p.origin.0) * p.scale;
    let y0 = (y + p.origin.1) * p.scale;
    let x1 = x0 + w * p.scale;
    let y1 = y0 + h * p.scale;
    let a = ((tint.a as f32) * p.opacity.clamp(0.0, 1.0)).round() as u8;
    unsafe {
        ffi::rlSetTexture(ffi::rlGetTextureIdDefault());
        ffi::rlBegin(ffi::RL_QUADS as i32);
        ffi::rlNormal3f(0.0, 0.0, 1.0);
        ffi::rlColor4ub(tint.r, tint.g, tint.b, a);
        ffi::rlTexCoord2f(0.0, 0.0);
        ffi::rlVertex2f(x0, y0);
        ffi::rlTexCoord2f(0.0, 1.0);
        ffi::rlVertex2f(x0, y1);
        ffi::rlTexCoord2f(1.0, 1.0);
        ffi::rlVertex2f(x1, y1);
        ffi::rlTexCoord2f(1.0, 0.0);
        ffi::rlVertex2f(x1, y0);
        ffi::rlEnd();
        ffi::rlSetTexture(0);
    }
}

struct AuroraParams {
    age: f32,
    enter_fade: f32,
    energy: f32,
    ribbon_amp: f32,
    horizon: f32,
    welcome_t: Option<f32>,
    portal_fade: f32,
}

fn aurora_params(now: f64, st: &WelcomeState) -> AuroraParams {
    let age = (now - st.born).max(0.0) as f32;
    let enter_fade = ease_out(age / ENTRANCE_FADE);
    let (energy, ribbon_amp, horizon, welcome_t, portal_fade) = match st.stage {
        WelcomeStage::Picker => (0.0, 0.72, 0.655, None, 0.0),
        WelcomeStage::Welcome { started, .. } => {
            let t = (now - started).max(0.0) as f32;
            let ramp = ease_out(t / 0.45);
            let settle = 1.0 - 0.35 * ease_out((t - 1.2) / 1.4);
            (ramp * settle, 0.72 + 0.55 * ramp, 0.56, Some(t), 0.0)
        }
        WelcomeStage::Setup { .. } => (0.24, 0.68, 0.74, None, 0.0),
    };
    AuroraParams { age, enter_fade, energy, ribbon_amp, horizon, welcome_t, portal_fade }
}

fn mark_pen_tip(ring: f32, hook: f32) -> [f32; 4] {
    const HOOK_STEM: f32 = 13.3;
    const HOOK_ARC: f32 = 9.896_017;
    const HOOK_TAIL: f32 = 4.2;
    let ring_p = ring.clamp(0.0, 1.0);
    let hook_p = hook.clamp(0.0, 1.0);
    let h_len = hook_p * (HOOK_STEM + HOOK_ARC + HOOK_TAIL);
    let arc_sweep = (h_len - HOOK_STEM).clamp(0.0, HOOK_ARC) / 6.3;
    let (arc_sin, arc_cos) = arc_sweep.sin_cos();
    let (tx, ty) = if hook_p > 0.002 && hook_p < 0.995 {
        if h_len <= HOOK_STEM {
            (32.6, 11.7 + h_len)
        } else if h_len <= HOOK_STEM + HOOK_ARC {
            (26.3 + arc_cos * 6.3, 25.0 + arc_sin * 6.3)
        } else {
            (26.3 - (h_len - HOOK_STEM - HOOK_ARC), 31.3)
        }
    } else if ring_p > 0.002 && ring_p < 0.995 {
        let a = -std::f32::consts::FRAC_PI_4 - TAU * ring_p;
        (27.0 + a.cos() * 5.6, 18.0 + a.sin() * 5.6)
    } else {
        (-1000.0, -1000.0)
    };
    [tx, ty, arc_cos, arc_sin]
}

fn stage_scale(p: &Painter) -> f32 {
    let avail_h = (p.h - 270.0).max(160.0);
    (avail_h / (CARD_H * 1.45)).clamp(0.76, 1.08)
}

fn card_id(code: &str) -> Id {
    let mut h = DefaultHasher::new();
    "welcome-lang-card".hash(&mut h);
    code.hash(&mut h);
    h.finish()
}

fn rgb_from_norm(v: [f32; 3]) -> Color {
    Color {
        r: (v[0].clamp(0.0, 1.0) * 255.0).round() as u8,
        g: (v[1].clamp(0.0, 1.0) * 255.0).round() as u8,
        b: (v[2].clamp(0.0, 1.0) * 255.0).round() as u8,
        a: 255,
    }
}

fn ease_in_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        2.0 * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(2) * 0.5
    }
}

fn ease_out_back(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0) - 1.0;
    let c1 = 1.70158;
    1.0 + (c1 + 1.0) * t * t * t + c1 * t * t
}
