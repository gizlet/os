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
use super::{approach, ease_out};
use crate::app::{App, Page};
use crate::welcome::{WelcomeMove, WelcomeStage, WelcomeState, WELCOME_ANIM_SECONDS, WELCOME_SKIP_AFTER};
use gizlet_launcher::settings::{Language, LanguageMeta};
use rayui::element::Id;
use rayui::ffi::{self, Color, Shader, ShaderUniformDataType};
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
const PORTAL_EXIT_SECONDS: f32 = 0.42;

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
        unsafe {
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
        }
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
            aurora: None,
            mark: None,
        }
    }
}

/// Pre-warms every fixed-bucket glyph used across all concrete languages in both
/// the 3D language carousel and the localized welcome animation.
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
    }
    p.prewarm_text("←→AB", 15.0, Weight::Bold);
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

        // Pre-bake visible language card FBOs (cached by language code + font bucket generations).
        self.pending_bakes = false;
        p.keep_target_owner(OWNER_ID);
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
                self.draw_welcome_ceremony(p, app, chosen.meta(), t, accent);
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
        unsafe {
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
        }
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
        let globe_gap = 11.0;
        let group_w = globe_r * 2.0 + globe_gap + prompt_w;
        let group_x0 = p.w * 0.5 - group_w * 0.5;
        let globe_cx = group_x0 + globe_r;
        draw_globe_icon(p, globe_cx, prompt_y, globe_r, alpha(accent, prompt_a * 0.92));
        p.text_mid(
            meta.choose_prompt,
            group_x0 + globe_r * 2.0 + globe_gap,
            prompt_y,
            24.0,
            Weight::Bold,
            alpha(rgb(0xf2f6ff), prompt_a),
        );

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

        // 1. Expanding concentric shockwave ripples on language confirmation (smooth 72-seg rings).
        let center_px = ffi::Vector2 { x: (cx + p.origin.0) * p.scale, y: (mark_cy + p.origin.1) * p.scale };
        for (idx, delay, max_r, thick, color) in [
            (0, 0.00f32, 230.0f32, 2.8f32, accent),
            (1, 0.11f32, 180.0f32, 2.0f32, rgb(0x74d4ff)),
        ] {
            let lt = ((t - delay) / 0.92).clamp(0.0, 1.0);
            if lt > 0.0 && lt < 1.0 {
                let r = (46.0 + ease_out(lt) * max_r) * p.scale;
                let a = (1.0 - lt).powi(2) * if idx == 0 { 0.52 } else { 0.36 };
                let c = alpha(color, a * p.opacity);
                unsafe {
                    ffi::DrawRing(center_px, (r - thick * p.scale).max(0.0), r, 0.0, 360.0, 72, c);
                }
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
            let line_y = p.h * 0.575;
            p.rect(cx - line_w * 0.5, line_y, line_w, 2.0, 1.0, alpha(accent, 0.58 * line_t));
        }

        // 5. Localized welcome greeting + poetic tagline (fixed font buckets, GPU slide/fade).
        let title_t = ease_out(((t - 0.78) / 0.46).clamp(0.0, 1.0));
        if title_t > 0.005 {
            let ty = p.h * 0.655 + (1.0 - title_t) * 20.0;
            p.text_center(meta.welcome_line, cx, ty + 1.5, 32.0, Weight::Display, alpha(BLACK, 0.38 * title_t));
            p.text_center(meta.welcome_line, cx, ty, 32.0, Weight::Display, alpha(rgb(0xf8fbff), title_t));
        }

        let sub_t = ease_out(((t - 1.06) / 0.44).clamp(0.0, 1.0));
        if sub_t > 0.005 {
            let sy = p.h * 0.742 + (1.0 - sub_t) * 14.0;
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
            let exit_start = WELCOME_ANIM_SECONDS as f32 - PORTAL_EXIT_SECONDS;
            let portal = ((t - exit_start) / PORTAL_EXIT_SECONDS).clamp(0.0, 1.0);
            (ramp * settle, 0.72 + 0.55 * ramp, 0.56, Some(t), portal * portal)
        }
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
