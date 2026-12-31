//! **Solstice Kinetic** — Native RAGE 9 GTA VI Showcase Superpower & Turbo Engine (build `1.0.2.1`).
//!
//! Strictly `scrThread`-safe: calls ONLY retail `1.0.2.1` PE-verified natives already validated in
//! [`super::TABLE`] and [`super::ext::EXT_TABLE`], validates every entity with `DOES_ENTITY_EXIST`,
//! uses VEH-guarded [`super::direct::nearby_vehicles`], and clamps every vector to finite bounds.
//!
//! Four showcase pillars:
//! 1. **Psychokinetic / Telekinesis:** 12-vehicle Orbital Vortex (`4–9 m` floating ring above Vice
//!    City streets), Mach-1 Kinetic Yeet (`110 m/s`), 360° Force Shockwave (`40 m`), Zero-G Gravity
//!    Bubble.
//! 2. **Mark-85 Supersonic Flight + Superhero Ground-Slam:** 6-DOF thruster flight (`WASD` +
//!    `Space`/`LCtrl` + `LShift` Mach-2 Afterburner up to `130 m/s`), hover stabilization, and
//!    `-85 m/s` plunge triggering an automatic 360° Force Shockwave on ground impact.
//! 3. **Spider-Man Pendulum Web-Swing & Web-Zip:** Virtual skyscraper anchor (`35 m` forward,
//!    `45 m` up), radial pendulum tension constraint (`v -= dot(v, r_hat) * r_hat`), tangential
//!    boost + automatic upward release arc, and `45 m/s` Web-Zip Dash.
//! 4. **TurboSystemV Ultra Nitro + Benny's Live Street Tuner:** Progressive `0..100%` boost spool
//!    (`1.5x..3.5x`), Aero Downforce Lock, Instant Super-Brake, Hydraulics Lowrider Hop / Slam,
//!    Engine Boost Level (`Stock/Street/Track/Hyper/Warp`), Instant Repair & Wash, and 1-click
//!    Personal Garage Save.

use std::f32::consts::TAU;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering::*};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::ext::{self, ExtN, ext_ent, ext_yes};
use super::{Ctx, N as BaseN, call as base_call, direct, ent as base_ent, f, to_v3, truthy, v3};

// --- Constants & Clamped Physics Bounds ---

pub const MAX_VORTEX_CARS: usize = 12;
pub const VORTEX_SCAN_RADIUS: f32 = 42.0;
pub const MAX_VORTEX_SPEED: f32 = 65.0;
pub const YEET_SPEED: f32 = 110.0;
pub const YEET_MAX_SPEED: f32 = 120.0;
pub const SHOCKWAVE_RADIUS: f32 = 40.0;
pub const SHOCKWAVE_MIN_SPEED: f32 = 35.0;
pub const SHOCKWAVE_MAX_SPEED: f32 = 55.0;
pub const ZERO_G_GRAVITY: f32 = 9.81;

pub const MARK85_CRUISE_SPEED: f32 = 38.0;
pub const MARK85_MACH2_SPEED: f32 = 130.0;
pub const GROUND_SLAM_SPEED: f32 = -85.0;

pub const WEB_ANCHOR_FORWARD: f32 = 35.0;
pub const WEB_ANCHOR_UP: f32 = 45.0;
pub const WEB_ZIP_SPEED: f32 = 45.0;
pub const WEB_MAX_SPEED: f32 = 75.0;

pub const NITRO_MULTS: &[f32] = &[1.5, 2.0, 2.5, 3.0, 3.5];
pub const NITRO_MAX_SPEED: f32 = 125.0;
pub const ENGINE_TIERS: &[(&str, f32)] = &[
    ("Stock", 0.0),
    ("Street", 0.12),
    ("Track", 0.25),
    ("Hyper", 0.45),
    ("Warp", 0.75),
];

// --- Cross-Thread UI / Script Controls ---

static VORTEX_ON: AtomicBool = AtomicBool::new(false);
static ZERO_G_BUBBLE: AtomicBool = AtomicBool::new(false);
static MARK85_FLIGHT: AtomicBool = AtomicBool::new(false);
static WEB_SWING_ON: AtomicBool = AtomicBool::new(false);
static ULTRA_NITRO_ON: AtomicBool = AtomicBool::new(false);
static NITRO_MULT: AtomicU32 = AtomicU32::new(2.5f32.to_bits());
static AERO_DOWNFORCE: AtomicBool = AtomicBool::new(true);
static SUPER_BRAKE_ON: AtomicBool = AtomicBool::new(false);
static ENGINE_TIER: AtomicU8 = AtomicU8::new(0);
static HOTKEYS_ON: AtomicBool = AtomicBool::new(true);

static ASK_YEET: AtomicBool = AtomicBool::new(false);
static ASK_SHOCKWAVE: AtomicBool = AtomicBool::new(false);
static ASK_GROUND_SLAM: AtomicBool = AtomicBool::new(false);
static ASK_WEB_ZIP: AtomicBool = AtomicBool::new(false);
static ASK_HYDRAULICS_HOP: AtomicBool = AtomicBool::new(false);
static ASK_HYDRAULICS_SLAM: AtomicBool = AtomicBool::new(false);
static ASK_REPAIR_WASH: AtomicBool = AtomicBool::new(false);
static ASK_APPLY_ENGINE_TIER: AtomicBool = AtomicBool::new(false);

/// Live HUD telemetry snapshot read by `panels/native_trainer.rs` (lock-free copy via tiny Mutex).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KineticHud {
    pub any_active: bool,
    pub vortex_on: bool,
    pub vortex_count: usize,
    pub zero_g: bool,
    pub flight_on: bool,
    pub flight_speed_ms: f32,
    pub slam_active: bool,
    pub web_swing_on: bool,
    pub web_attached: bool,
    pub nitro_on: bool,
    pub nitro_pct: u8,
    pub aero_downforce: bool,
    pub super_brake: bool,
    pub engine_tier: u8,
}

impl KineticHud {
    /// Compact 1-line HUD badge string summarizing active Kinetic powers.
    pub fn summary_line(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if self.vortex_on {
            parts.push(format!("VORTEX {}", self.vortex_count));
        }
        if self.zero_g {
            parts.push("ZERO-G".into());
        }
        if self.slam_active {
            parts.push("SLAM!".into());
        } else if self.flight_on {
            let mach = (self.flight_speed_ms / 65.0).max(0.0);
            if mach >= 0.8 {
                parts.push(format!("MK-85 M{mach:.1}"));
            } else {
                parts.push(format!("MK-85 {:.0}m/s", self.flight_speed_ms));
            }
        }
        if self.web_swing_on {
            parts.push(if self.web_attached { "WEB SWING".into() } else { "WEB READY".into() });
        }
        if self.nitro_on {
            parts.push(format!("NITRO {}%", self.nitro_pct));
        }
        if self.super_brake {
            parts.push("S-BRAKE".into());
        }
        if self.engine_tier > 0 {
            let name = ENGINE_TIERS.get(usize::from(self.engine_tier)).map_or("TUNE", |t| t.0);
            parts.push(name.to_uppercase());
        }
        if parts.is_empty() {
            "KINETIC STANDBY".into()
        } else {
            format!("KINETIC • {}", parts.join(" | "))
        }
    }
}

static HUD: Mutex<KineticHud> = Mutex::new(KineticHud {
    any_active: false,
    vortex_on: false,
    vortex_count: 0,
    zero_g: false,
    flight_on: false,
    flight_speed_ms: 0.0,
    slam_active: false,
    web_swing_on: false,
    web_attached: false,
    nitro_on: false,
    nitro_pct: 0,
    aero_downforce: true,
    super_brake: false,
    engine_tier: 0,
});

// --- Public Getters / Setters / Actions ---

pub fn vortex_on() -> bool { VORTEX_ON.load(Relaxed) }
pub fn set_vortex_on(on: bool) { VORTEX_ON.store(on, Release); refresh_hud_flags(); }
pub fn zero_g_bubble() -> bool { ZERO_G_BUBBLE.load(Relaxed) }
pub fn set_zero_g_bubble(on: bool) { ZERO_G_BUBBLE.store(on, Release); refresh_hud_flags(); }
pub fn mark85_flight() -> bool { MARK85_FLIGHT.load(Relaxed) }
pub fn set_mark85_flight(on: bool) {
    if on {
        WEB_SWING_ON.store(false, Release);
    }
    MARK85_FLIGHT.store(on, Release);
    refresh_hud_flags();
}
pub fn web_swing_on() -> bool { WEB_SWING_ON.load(Relaxed) }
pub fn set_web_swing_on(on: bool) {
    if on {
        MARK85_FLIGHT.store(false, Release);
    }
    WEB_SWING_ON.store(on, Release);
    refresh_hud_flags();
}
pub fn ultra_nitro_on() -> bool { ULTRA_NITRO_ON.load(Relaxed) }
pub fn set_ultra_nitro_on(on: bool) { ULTRA_NITRO_ON.store(on, Release); refresh_hud_flags(); }
pub fn nitro_mult() -> f32 { f32::from_bits(NITRO_MULT.load(Relaxed)).clamp(1.5, 3.5) }
pub fn set_nitro_mult(m: f32) { NITRO_MULT.store(m.clamp(1.5, 3.5).to_bits(), Release); }
pub fn aero_downforce() -> bool { AERO_DOWNFORCE.load(Relaxed) }
pub fn set_aero_downforce(on: bool) { AERO_DOWNFORCE.store(on, Release); refresh_hud_flags(); }
pub fn super_brake_on() -> bool { SUPER_BRAKE_ON.load(Relaxed) }
pub fn set_super_brake_on(on: bool) { SUPER_BRAKE_ON.store(on, Release); refresh_hud_flags(); }
pub fn engine_tier() -> u8 { ENGINE_TIER.load(Relaxed).min((ENGINE_TIERS.len() - 1) as u8) }
pub fn set_engine_tier(tier: u8) {
    let clamped = tier.min((ENGINE_TIERS.len() - 1) as u8);
    ENGINE_TIER.store(clamped, Release);
    if clamped > 0 {
        ASK_APPLY_ENGINE_TIER.store(true, Release);
    }
    refresh_hud_flags();
}
pub fn hotkeys_on() -> bool { HOTKEYS_ON.load(Relaxed) }
pub fn set_hotkeys_on(on: bool) { HOTKEYS_ON.store(on, Release); }

pub fn request_yeet() { ASK_YEET.store(true, Release); }
pub fn request_shockwave() { ASK_SHOCKWAVE.store(true, Release); }
pub fn request_ground_slam() { ASK_GROUND_SLAM.store(true, Release); }
pub fn request_web_zip() { ASK_WEB_ZIP.store(true, Release); }
pub fn request_hydraulics_hop() { ASK_HYDRAULICS_HOP.store(true, Release); }
pub fn request_hydraulics_slam() { ASK_HYDRAULICS_SLAM.store(true, Release); }
pub fn request_repair_wash() { ASK_REPAIR_WASH.store(true, Release); }

pub fn hud_snapshot() -> KineticHud {
    HUD.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

pub fn any_mode_active() -> bool {
    vortex_on() || zero_g_bubble() || mark85_flight() || web_swing_on() || ultra_nitro_on() || super_brake_on() || engine_tier() > 0
}

fn refresh_hud_flags() {
    let mut h = HUD.lock().unwrap_or_else(PoisonError::into_inner);
    h.vortex_on = vortex_on();
    h.zero_g = zero_g_bubble();
    h.flight_on = mark85_flight();
    h.web_swing_on = web_swing_on();
    h.nitro_on = ultra_nitro_on();
    h.aero_downforce = aero_downforce();
    h.super_brake = super_brake_on();
    h.engine_tier = engine_tier();
    h.any_active = any_mode_active() || h.slam_active;
}

pub fn reset_all_toggles() {
    VORTEX_ON.store(false, Release);
    ZERO_G_BUBBLE.store(false, Release);
    MARK85_FLIGHT.store(false, Release);
    WEB_SWING_ON.store(false, Release);
    ULTRA_NITRO_ON.store(false, Release);
    NITRO_MULT.store(2.5f32.to_bits(), Release);
    AERO_DOWNFORCE.store(true, Release);
    SUPER_BRAKE_ON.store(false, Release);
    ENGINE_TIER.store(0, Release);
    ASK_YEET.store(false, Release);
    ASK_SHOCKWAVE.store(false, Release);
    ASK_GROUND_SLAM.store(false, Release);
    ASK_WEB_ZIP.store(false, Release);
    ASK_HYDRAULICS_HOP.store(false, Release);
    ASK_HYDRAULICS_SLAM.store(false, Release);
    ASK_REPAIR_WASH.store(false, Release);
    ASK_APPLY_ENGINE_TIER.store(false, Release);
    let mut h = HUD.lock().unwrap_or_else(PoisonError::into_inner);
    *h = KineticHud { aero_downforce: true, ..KineticHud::default() };
}

// --- Pure Clamped Vector Physics Helpers (100% Unit-Tested!) ---

#[inline]
pub(crate) fn vec_finite(v: [f32; 3]) -> bool {
    v[0].is_finite() && v[1].is_finite() && v[2].is_finite()
}

#[inline]
pub(crate) fn vec_len(v: [f32; 3]) -> f32 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}

#[inline]
pub(crate) fn clamp_vec(v: [f32; 3], max_mag: f32) -> [f32; 3] {
    if !vec_finite(v) || !max_mag.is_finite() || max_mag <= 0.0 {
        return [0.0; 3];
    }
    let mag = vec_len(v);
    if mag <= max_mag || mag < 1e-6 {
        v
    } else {
        let s = max_mag / mag;
        [v[0] * s, v[1] * s, v[2] * s]
    }
}

/// Converts RAGE gameplay camera Euler rotation `(pitch_deg, _roll_deg, yaw_deg)` into normalized
/// `(forward, right)` basis vectors in world space (`+Y` north at `yaw=0`, `-X` east -> `+X` right).
pub(crate) fn camera_basis(rot_deg: [f32; 3]) -> ([f32; 3], [f32; 3]) {
    if !vec_finite(rot_deg) {
        return ([0.0, 1.0, 0.0], [1.0, 0.0, 0.0]);
    }
    let pitch = rot_deg[0].clamp(-85.0, 85.0).to_radians();
    let yaw = rot_deg[2].to_radians();
    let cp = pitch.cos();
    let fwd = [-yaw.sin() * cp, yaw.cos() * cp, pitch.sin()];
    let right = [yaw.cos(), yaw.sin(), 0.0];
    (fwd, right)
}

/// Spring-damper orbital vortex velocity targeting a tiered `4.5..9.0 m` floating ring around
/// `player_pos` (clamped `<= MAX_VORTEX_SPEED = 65 m/s`).
pub(crate) fn compute_vortex_velocity(
    player_pos: [f32; 3],
    car_pos: [f32; 3],
    car_vel: [f32; 3],
    slot: usize,
    total: usize,
    phase: f32,
) -> [f32; 3] {
    if !vec_finite(player_pos) || !vec_finite(car_pos) || !vec_finite(car_vel) || !phase.is_finite() {
        return [0.0; 3];
    }
    let count = total.clamp(1, MAX_VORTEX_CARS);
    let radius = 10.5 + 2.5 * (slot % 3) as f32;
    let theta = phase + (slot as f32) * TAU / (count as f32);
    let bob = 0.5 + 0.5 * (phase * 1.3 + slot as f32 * 0.9).sin();
    let target = [
        player_pos[0] + radius * theta.cos(),
        player_pos[1] + radius * theta.sin(),
        player_pos[2] + 4.5 + 4.5 * bob,
    ];
    const KP: f32 = 3.6;
    const KD: f32 = 0.45;
    let desired = [
        KP * (target[0] - car_pos[0]) - KD * car_vel[0],
        KP * (target[1] - car_pos[1]) - KD * car_vel[1],
        KP * (target[2] - car_pos[2]) - KD * car_vel[2] + 1.8,
    ];
    clamp_vec(desired, MAX_VORTEX_SPEED)
}

/// Mach-1 Kinetic Yeet velocity (`110 m/s` along aim direction + upward arc, clamped `<= 120 m/s`).
pub(crate) fn compute_yeet_velocity(aim_fwd: [f32; 3]) -> [f32; 3] {
    let dir = if vec_finite(aim_fwd) && vec_len(aim_fwd) > 1e-4 {
        let inv = 1.0 / vec_len(aim_fwd);
        [aim_fwd[0] * inv, aim_fwd[1] * inv, aim_fwd[2] * inv]
    } else {
        [0.0, 1.0, 0.0]
    };
    clamp_vec([dir[0] * YEET_SPEED, dir[1] * YEET_SPEED, dir[2] * YEET_SPEED + 16.0], YEET_MAX_SPEED)
}

/// 360° Force Shockwave radial blast velocity (`35..55 m/s` outward + upward lift within `40 m`).
pub(crate) fn compute_shockwave_velocity(origin: [f32; 3], target: [f32; 3]) -> Option<[f32; 3]> {
    if !vec_finite(origin) || !vec_finite(target) {
        return None;
    }
    let dx = target[0] - origin[0];
    let dy = target[1] - origin[1];
    let dz = target[2] - origin[2];
    let dist = (dx * dx + dy * dy + dz * dz).sqrt();
    if dist > SHOCKWAVE_RADIUS {
        return None;
    }
    let falloff = (1.0 - dist / SHOCKWAVE_RADIUS).clamp(0.0, 1.0);
    let h_speed = SHOCKWAVE_MIN_SPEED + (SHOCKWAVE_MAX_SPEED - SHOCKWAVE_MIN_SPEED) * falloff;
    let z_speed = 16.0 + 10.0 * falloff;
    let h_dist = dx.hypot(dy);
    let (nx, ny) = if h_dist > 0.05 { (dx / h_dist, dy / h_dist) } else { (0.0, 1.0) };
    Some(clamp_vec([nx * h_speed, ny * h_speed, z_speed], 65.0))
}

/// Zero-G Gravity Bubble vertical compensation (`+9.81 * dt` gravity cancel + gentle float damping).
pub(crate) fn compute_zero_g_velocity(cur_vel: [f32; 3], dt: f32) -> [f32; 3] {
    if !vec_finite(cur_vel) || !dt.is_finite() {
        return [0.0; 3];
    }
    let dt = dt.clamp(0.0, 0.1);
    let drag = (1.0 - 0.65 * dt).clamp(0.5, 1.0);
    let target_vz = (cur_vel[2] + (ZERO_G_GRAVITY + 0.55) * dt).clamp(-12.0, 10.0);
    clamp_vec([cur_vel[0] * drag, cur_vel[1] * drag, target_vz], 35.0)
}

/// Mark-85 6-DOF Thruster Flight momentum step (`WASD` + `Space`/`LCtrl` + `LShift` Mach-2 up to `130 m/s`).
pub(crate) fn step_mark85_flight(
    cur_vel: [f32; 3],
    cam_fwd: [f32; 3],
    cam_right: [f32; 3],
    input: [f32; 4], // [fwd, right, up, afterburner]
    dt: f32,
) -> [f32; 3] {
    if !vec_finite(cur_vel) || !vec_finite(cam_fwd) || !vec_finite(cam_right) || !dt.is_finite() {
        return [0.0; 3];
    }
    let dt = dt.clamp(0.0, 0.1);
    let fwd = input[0].clamp(-1.0, 1.0);
    let right = input[1].clamp(-1.0, 1.0);
    let up = input[2].clamp(-1.0, 1.0);
    let afterburner = input[3] > 0.5;

    let mut wish = [
        cam_fwd[0] * fwd + cam_right[0] * right,
        cam_fwd[1] * fwd + cam_right[1] * right,
        cam_fwd[2] * fwd + up,
    ];
    let wish_mag = vec_len(wish);
    let target = if wish_mag > 0.05 {
        let speed = if afterburner { MARK85_MACH2_SPEED } else { MARK85_CRUISE_SPEED };
        let scale = speed / wish_mag.max(1.0);
        wish[0] *= scale;
        wish[1] *= scale;
        wish[2] *= scale;
        wish
    } else {
        // Hover stabilization: gentle zero-drift hold.
        [0.0, 0.0, 0.0]
    };
    let rate = if wish_mag > 0.05 { if afterburner { 4.2 } else { 6.0 } } else { 7.5 };
    let alpha = 1.0 - (-rate * dt).exp();
    let next = [
        cur_vel[0] + (target[0] - cur_vel[0]) * alpha,
        cur_vel[1] + (target[1] - cur_vel[1]) * alpha,
        cur_vel[2] + (target[2] - cur_vel[2]) * alpha,
    ];
    clamp_vec(next, MARK85_MACH2_SPEED)
}

/// Computes virtual skyscraper anchor `35 m` forward & `45 m` above `pos` along horizontal aim.
pub(crate) fn compute_web_anchor(pos: [f32; 3], cam_fwd: [f32; 3]) -> ([f32; 3], f32) {
    let h = cam_fwd[0].hypot(cam_fwd[1]);
    let (fx, fy) = if h > 0.01 && vec_finite(cam_fwd) { (cam_fwd[0] / h, cam_fwd[1] / h) } else { (0.0, 1.0) };
    let anchor = [pos[0] + fx * WEB_ANCHOR_FORWARD, pos[1] + fy * WEB_ANCHOR_FORWARD, pos[2] + WEB_ANCHOR_UP];
    let rope_len = vec_len([pos[0] - anchor[0], pos[1] - anchor[1], pos[2] - anchor[2]]).clamp(15.0, 62.0);
    (anchor, rope_len)
}

/// Outcome of one Spider-Man pendulum web-swing physics step.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WebStep {
    pub vel: [f32; 3],
    pub auto_release: bool,
}

/// Enforces real pendulum radial tension (`v -= dot(v, r_hat) * r_hat`), tangential forward swing
/// boost, and automatic upward launch arc once the player swings past the nadir.
pub(crate) fn step_pendulum_swing(
    pos: [f32; 3],
    vel: [f32; 3],
    anchor: [f32; 3],
    rope_len: f32,
    cam_fwd: [f32; 3],
    dt: f32,
) -> WebStep {
    if !vec_finite(pos) || !vec_finite(vel) || !vec_finite(anchor) || !dt.is_finite() || rope_len <= 1.0 {
        return WebStep { vel: [0.0; 3], auto_release: true };
    }
    let dt = dt.clamp(0.0, 0.1);
    let r = [pos[0] - anchor[0], pos[1] - anchor[1], pos[2] - anchor[2]];
    let dist = vec_len(r).max(0.001);
    let r_hat = [r[0] / dist, r[1] / dist, r[2] / dist];

    let h = cam_fwd[0].hypot(cam_fwd[1]);
    let (fx, fy) = if h > 0.01 && vec_finite(cam_fwd) { (cam_fwd[0] / h, cam_fwd[1] / h) } else { (0.0, 1.0) };

    // Gravity + forward tangential pump (projected perpendicular to the rope).
    let raw_boost = [fx * 26.0, fy * 26.0, 0.0];
    let b_rad = raw_boost[0] * r_hat[0] + raw_boost[1] * r_hat[1] + raw_boost[2] * r_hat[2];
    let tang = [
        raw_boost[0] - b_rad * r_hat[0],
        raw_boost[1] - b_rad * r_hat[1],
        raw_boost[2] - b_rad * r_hat[2],
    ];
    let mut v = [
        vel[0] + tang[0] * dt,
        vel[1] + tang[1] * dt,
        vel[2] + (tang[2] - ZERO_G_GRAVITY) * dt,
    ];

    // Pendulum radial tension constraint when taut.
    let v_rad = v[0] * r_hat[0] + v[1] * r_hat[1] + v[2] * r_hat[2];
    if dist >= rope_len * 0.96 && v_rad > 0.0 {
        v[0] -= v_rad * r_hat[0];
        v[1] -= v_rad * r_hat[1];
        v[2] -= v_rad * r_hat[2];
    }
    if dist > rope_len {
        let pull = ((dist - rope_len) * 8.0).min(18.0);
        v[0] -= r_hat[0] * pull * dt;
        v[1] -= r_hat[1] * pull * dt;
        v[2] -= r_hat[2] * pull * dt;
    }

    // Auto-release upward launch arc once player swings past bottom and climbs forward.
    let past_anchor = r[0] * fx + r[1] * fy;
    let auto_release = past_anchor > rope_len * 0.42 && v[2] > 5.0;
    if auto_release {
        v[0] += fx * 12.0;
        v[1] += fy * 12.0;
        v[2] += 10.0;
    }
    WebStep { vel: clamp_vec(v, WEB_MAX_SPEED), auto_release }
}

/// Web-Zip Dash velocity (`45 m/s` snappy forward-upward grapple impulse).
pub(crate) fn compute_web_zip_velocity(cam_fwd: [f32; 3]) -> [f32; 3] {
    let h = cam_fwd[0].hypot(cam_fwd[1]);
    let (fx, fy) = if h > 0.01 && vec_finite(cam_fwd) { (cam_fwd[0] / h, cam_fwd[1] / h) } else { (0.0, 1.0) };
    let fz = cam_fwd[2].clamp(-0.2, 0.75);
    clamp_vec([fx * WEB_ZIP_SPEED, fy * WEB_ZIP_SPEED, (fz * 22.0 + 11.5).clamp(6.0, 26.0)], 56.0)
}

/// TurboSystemV Ultra Nitro step: progressive `0..1` spool + boost impulse + Aero Downforce Lock.
pub(crate) fn step_ultra_nitro(
    cur_vel: [f32; 3],
    veh_fwd: [f32; 3],
    boost_held: bool,
    nitro_mult: f32,
    engine_bonus: f32,
    dt: f32,
    spool: &mut f32,
) -> Option<[f32; 3]> {
    if !vec_finite(cur_vel) || !vec_finite(veh_fwd) || !dt.is_finite() {
        return None;
    }
    let dt = dt.clamp(0.0, 0.1);
    if boost_held {
        *spool = (*spool + dt / 0.75).min(1.0);
    } else {
        *spool = (*spool - dt / 0.55).max(0.0);
    }
    if !boost_held || *spool <= 0.01 {
        return None;
    }
    let fmag = vec_len(veh_fwd).max(1e-4);
    let fwd = [veh_fwd[0] / fmag, veh_fwd[1] / fmag, veh_fwd[2] / fmag];
    let accel = 18.0 * nitro_mult.clamp(1.5, 3.5) * (1.0 + engine_bonus.clamp(0.0, 1.0)) * (0.35 + 0.65 * *spool);
    let next = [
        cur_vel[0] + fwd[0] * accel * dt,
        cur_vel[1] + fwd[1] * accel * dt,
        cur_vel[2] + fwd[2] * accel * dt * 0.25,
    ];
    Some(clamp_vec(next, NITRO_MAX_SPEED))
}

/// Clean negative-Z Aero Downforce proportional to ground speed (`<= 24.0`).
pub(crate) fn compute_aero_downforce(speed_ms: f32) -> f32 {
    if !speed_ms.is_finite() || speed_ms < 12.0 {
        return 0.0;
    }
    -((speed_ms - 12.0) * 0.28).clamp(0.0, 24.0)
}

/// Instant Super-Brake velocity damping when braking at speed.
pub(crate) fn compute_super_brake_velocity(cur_vel: [f32; 3], dt: f32) -> [f32; 3] {
    if !vec_finite(cur_vel) || !dt.is_finite() {
        return [0.0; 3];
    }
    let dt = dt.clamp(0.0, 0.1);
    let keep = (-9.5 * dt).exp();
    [cur_vel[0] * keep, cur_vel[1] * keep, cur_vel[2].min(0.0)]
}

// --- Script-Thread Runtime State ---

#[derive(Default)]
pub(super) struct KineticState {
    last_tick: Option<Instant>,
    last_scan: Option<Instant>,
    vortex_phase: f32,
    vortex_cars: Vec<[u64; 2]>,
    zero_g_cars: Vec<[u64; 2]>,
    flight_vel: [f32; 3],
    flight_protected: bool,
    flight_ped: [u64; 2],
    slam_active: bool,
    slam_started: Option<Instant>,
    web_anchor: Option<[f32; 3]>,
    web_rope_len: f32,
    web_protected: bool,
    web_ped: [u64; 2],
    nitro_spool: f32,
    prev_hk: [bool; 4], // F6 Yeet, F7 Shockwave, F8 Slam, F9 Web-Zip
}

impl KineticState {
    pub(super) fn idle(&self) -> bool {
        !any_mode_active()
            && !self.flight_protected
            && !self.web_protected
            && !self.slam_active
            && self.vortex_cars.is_empty()
            && self.nitro_spool <= 0.001
            && !ASK_YEET.load(Relaxed)
            && !ASK_SHOCKWAVE.load(Relaxed)
            && !ASK_GROUND_SLAM.load(Relaxed)
            && !ASK_WEB_ZIP.load(Relaxed)
            && !ASK_HYDRAULICS_HOP.load(Relaxed)
            && !ASK_HYDRAULICS_SLAM.load(Relaxed)
            && !ASK_REPAIR_WASH.load(Relaxed)
            && !ASK_APPLY_ENGINE_TIER.load(Relaxed)
            && !hotkeys_on()
    }
}

fn key_down(vk: i32) -> bool {
    // SAFETY: plain Windows key state query.
    unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(vk) < 0 }
}

fn game_in_front() -> bool {
    if crate::panels::open() {
        return false;
    }
    // SAFETY: plain foreground PID comparison.
    unsafe {
        let fg = windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
        if fg.is_null() {
            return false;
        }
        let mut pid = 0u32;
        windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(fg, &mut pid);
        pid == std::process::id()
    }
}

fn set_protection(ped: [u64; 2], on: bool, on_bits: u128) {
    if ped == [0, 0] || !truthy(base_ent(BaseN::DoesEntityExist, ped, &[])) {
        return;
    }
    if on {
        base_ent(BaseN::SetEntityInvincible, ped, &[1]);
        ext_ent(ExtN::SetEntityCanBeDamaged, ped, &[0]);
        base_ent(BaseN::SetPedCanRagdoll, ped, &[0]);
        base_ent(BaseN::SetPedFallDamageScale, ped, &[f(-1.0)]);
    } else {
        if (on_bits >> super::idx("invincible")) & 1 == 0 {
            base_ent(BaseN::SetEntityInvincible, ped, &[0]);
            ext_ent(ExtN::SetEntityCanBeDamaged, ped, &[1]);
        }
        if (on_bits >> super::idx("no_ragdoll")) & 1 == 0 {
            base_ent(BaseN::SetPedCanRagdoll, ped, &[1]);
        }
        if (on_bits >> super::idx("no_fall_damage")) & 1 == 0 {
            base_ent(BaseN::SetPedFallDamageScale, ped, &[f(1.0)]);
        }
    }
}

fn current_cam_basis(ped: [u64; 2]) -> ([f32; 3], [f32; 3], f32) {
    if let Some(rot) = base_call(BaseN::GetGameplayCamRot, &[2]).map(|r| to_v3(&r))
        && vec_finite(rot)
    {
        let (fwd, right) = camera_basis(rot);
        return (fwd, right, rot[2]);
    }
    let fwd = ext_ent(ExtN::GetEntityForwardVector, ped, &[]).map(|r| to_v3(&r)).unwrap_or([0.0, 1.0, 0.0]);
    let heading = ext_ent(ExtN::GetEntityHeading, ped, &[]).map_or(0.0, |r| f32::from_bits(r[0] as u32));
    let right = [fwd[1], -fwd[0], 0.0];
    (fwd, right, heading)
}

fn fire_shockwave(origin: [f32; 3], exclude_veh: Option<[u64; 2]>, ped: [u64; 2], on_bits: u128, blast_fx: bool) {
    let cars = direct::nearby_vehicles(origin, exclude_veh, SHOCKWAVE_RADIUS, MAX_VORTEX_CARS);
    for car in cars {
        if !truthy(base_ent(BaseN::DoesEntityExist, car, &[])) {
            continue;
        }
        if let Some(cpos) = base_ent(BaseN::GetEntityCoords, car, &[0]).map(|r| to_v3(&r))
            && let Some(vel) = compute_shockwave_velocity(origin, cpos)
        {
            let pv = v3(vel);
            base_ent(BaseN::SetEntityVelocity, car, &[pv[0], pv[1]]);
        }
    }
    if blast_fx && vec_finite(origin) {
        let pos = v3([origin[0], origin[1], origin[2] - 0.3]);
        base_ent(BaseN::SetEntityInvincible, ped, &[1]);
        base_call(BaseN::AddExplosion, &[pos[0], pos[1], 0, f(1.2), 1, 0, f(0.8)]);
        if (on_bits >> super::idx("invincible")) & 1 == 0 && !mark85_flight() {
            base_ent(BaseN::SetEntityInvincible, ped, &[0]);
        }
    }
}

/// Runs Solstice Kinetic on the title's script thread after each update.
pub(super) fn tick(ks: &mut KineticState, c: &Ctx, now: Instant, on_bits: u128) {
    let dt = ks.last_tick.map_or(1.0 / 60.0, |prev| now.duration_since(prev).as_secs_f32().clamp(0.0, 0.1));
    ks.last_tick = Some(now);

    let fg = game_in_front();

    // Optional gameplay hotkeys (edge-triggered when game foreground & menus closed):
    // F6 = Kinetic Yeet | F7 = 360° Force Shockwave | F8 = Ground-Slam | F9 = Web-Zip Dash
    if fg && hotkeys_on() {
        let cur = [key_down(0x75), key_down(0x76), key_down(0x77), key_down(0x78)];
        if cur[0] && !ks.prev_hk[0] { ASK_YEET.store(true, Release); }
        if cur[1] && !ks.prev_hk[1] { ASK_SHOCKWAVE.store(true, Release); }
        if cur[2] && !ks.prev_hk[2] { ASK_GROUND_SLAM.store(true, Release); }
        if cur[3] && !ks.prev_hk[3] { ASK_WEB_ZIP.store(true, Release); }
        ks.prev_hk = cur;
    } else {
        ks.prev_hk = [false; 4];
    }

    let Some(ped_pos) = base_ent(BaseN::GetEntityCoords, c.ped, &[0]).map(|r| to_v3(&r)).filter(|&p| vec_finite(p)) else {
        return;
    };
    let (cam_fwd, cam_right, cam_yaw) = current_cam_basis(c.ped);

    // -------------------------------------------------------------------------
    // 1. Psychokinetic / Telekinesis: Orbital Vortex, Mach-1 Yeet, Shockwave, Zero-G
    // -------------------------------------------------------------------------
    let scan_due = ks.last_scan.is_none_or(|t| now.duration_since(t) >= Duration::from_millis(320));
    if vortex_on() {
        ks.vortex_phase = (ks.vortex_phase + 1.15 * dt) % TAU;
        ks.vortex_cars.retain(|&v| Some(v) != c.veh && truthy(base_ent(BaseN::DoesEntityExist, v, &[])));
        if scan_due && ks.vortex_cars.len() < MAX_VORTEX_CARS {
            ks.last_scan = Some(now);
            for car in direct::nearby_vehicles(ped_pos, c.veh, VORTEX_SCAN_RADIUS, MAX_VORTEX_CARS) {
                if ks.vortex_cars.len() >= MAX_VORTEX_CARS {
                    break;
                }
                if !ks.vortex_cars.contains(&car) {
                    ks.vortex_cars.push(car);
                }
            }
        }
        let total = ks.vortex_cars.len();
        for (slot, &car) in ks.vortex_cars.iter().enumerate() {
            if let Some(cpos) = base_ent(BaseN::GetEntityCoords, car, &[0]).map(|r| to_v3(&r)) {
                let cvel = ext_ent(ExtN::GetEntitySpeedVector, car, &[0]).map(|r| to_v3(&r)).unwrap_or([0.0; 3]);
                let vel = compute_vortex_velocity(ped_pos, cpos, cvel, slot, total, ks.vortex_phase);
                let pv = v3(vel);
                base_ent(BaseN::SetEntityVelocity, car, &[pv[0], pv[1]]);
            }
        }
    } else if !ks.vortex_cars.is_empty() {
        ks.vortex_cars.clear();
    }

    if ASK_YEET.swap(false, AcqRel) {
        let yeet_vel = compute_yeet_velocity(cam_fwd);
        let pv = v3(yeet_vel);
        let targets: Vec<[u64; 2]> = if !ks.vortex_cars.is_empty() {
            VORTEX_ON.store(false, Release);
            std::mem::take(&mut ks.vortex_cars)
        } else {
            direct::nearby_vehicles(ped_pos, c.veh, 45.0, 1)
        };
        for car in targets {
            if truthy(base_ent(BaseN::DoesEntityExist, car, &[])) {
                base_ent(BaseN::SetEntityVelocity, car, &[pv[0], pv[1]]);
            }
        }
    }

    if ASK_SHOCKWAVE.swap(false, AcqRel) {
        fire_shockwave(ped_pos, c.veh, c.ped, on_bits, false);
    }

    if zero_g_bubble() {
        if scan_due {
            ks.last_scan = Some(now);
            ks.zero_g_cars = direct::nearby_vehicles(ped_pos, c.veh, SHOCKWAVE_RADIUS, MAX_VORTEX_CARS);
        }
        ks.zero_g_cars.retain(|&v| Some(v) != c.veh && !ks.vortex_cars.contains(&v) && truthy(base_ent(BaseN::DoesEntityExist, v, &[])));
        for &car in &ks.zero_g_cars {
            let cvel = ext_ent(ExtN::GetEntitySpeedVector, car, &[0]).map(|r| to_v3(&r)).unwrap_or([0.0; 3]);
            let vel = compute_zero_g_velocity(cvel, dt);
            let pv = v3(vel);
            base_ent(BaseN::SetEntityVelocity, car, &[pv[0], pv[1]]);
        }
    } else {
        ks.zero_g_cars.clear();
    }

    // -------------------------------------------------------------------------
    // 2. Iron Man Mark-85 Supersonic Flight + Superhero Ground-Slam
    // -------------------------------------------------------------------------
    if ASK_GROUND_SLAM.swap(false, AcqRel) && c.veh.is_none() {
        let in_air = ext_yes(ExtN::IsEntityInAir, c.ped, &[]) || mark85_flight();
        if in_air {
            ks.slam_active = true;
            ks.slam_started = Some(now);
            ks.web_anchor = None;
            set_protection(c.ped, true, on_bits);
            ks.flight_protected = true;
            ks.flight_ped = c.ped;
        }
    }

    if ks.slam_active {
        let timed_out = ks.slam_started.is_some_and(|s| now.duration_since(s) >= Duration::from_secs(4));
        let mut gz = 0u64;
        let mut norm = [0u64; 2];
        let probe = v3([ped_pos[0], ped_pos[1], ped_pos[2] + 1.5]);
        let has_ground = truthy(base_call(BaseN::GetGroundZAndNormal, &[probe[0], probe[1], &raw mut gz as u64, norm.as_mut_ptr() as u64]));
        let ground_z = f32::from_bits(gz as u32);
        let hit_ground = timed_out
            || !ext_yes(ExtN::IsEntityInAir, c.ped, &[])
            || (has_ground && ground_z.is_finite() && ped_pos[2] <= ground_z + 1.45);
        if hit_ground {
            ks.slam_active = false;
            ks.slam_started = None;
            ks.flight_vel = [0.0; 3];
            let zero = v3([0.0; 3]);
            base_ent(BaseN::SetEntityVelocity, c.ped, &[zero[0], zero[1]]);
            fire_shockwave(ped_pos, c.veh, c.ped, on_bits, true);
            if !mark85_flight() && ks.flight_protected {
                set_protection(ks.flight_ped, false, on_bits);
                ks.flight_protected = false;
            }
        } else {
            let plunge = v3([0.0, 0.0, GROUND_SLAM_SPEED]);
            base_ent(BaseN::SetEntityVelocity, c.ped, &[plunge[0], plunge[1]]);
        }
    } else if mark85_flight() && c.veh.is_none() {
        if !ks.flight_protected || ks.flight_ped != c.ped {
            set_protection(c.ped, true, on_bits);
            ks.flight_protected = true;
            ks.flight_ped = c.ped;
            ks.flight_vel = ext_ent(ExtN::GetEntitySpeedVector, c.ped, &[0]).map(|r| to_v3(&r)).unwrap_or([0.0; 3]);
        }
        let input = if fg {
            let k = |vk: i32| if key_down(vk) { 1.0f32 } else { 0.0 };
            [k(0x57) - k(0x53), k(0x44) - k(0x41), k(0x20) - k(0x11), k(0x10)]
        } else {
            [0.0; 4]
        };
        ks.flight_vel = step_mark85_flight(ks.flight_vel, cam_fwd, cam_right, input, dt);
        // Cancel gravity cleanly so Mark-85 hovers rock-solid when idle.
        let send = [ks.flight_vel[0], ks.flight_vel[1], ks.flight_vel[2] + ZERO_G_GRAVITY * dt * 0.85];
        let pv = v3(clamp_vec(send, MARK85_MACH2_SPEED));
        base_ent(BaseN::SetEntityVelocity, c.ped, &[pv[0], pv[1]]);
        if input[0].abs() > 0.1 || input[1].abs() > 0.1 {
            ext_ent(ExtN::SetEntityHeading, c.ped, &[f(cam_yaw)]);
        }
    } else if ks.flight_protected {
        set_protection(ks.flight_ped, false, on_bits);
        ks.flight_protected = false;
        ks.flight_vel = [0.0; 3];
    }

    // -------------------------------------------------------------------------
    // 3. Spider-Man Pendulum Web-Swing & Web-Zip Dash
    // -------------------------------------------------------------------------
    if ASK_WEB_ZIP.swap(false, AcqRel) && c.veh.is_none() {
        set_protection(c.ped, true, on_bits);
        ks.web_protected = true;
        ks.web_ped = c.ped;
        let zv = v3(compute_web_zip_velocity(cam_fwd));
        base_ent(BaseN::SetEntityVelocity, c.ped, &[zv[0], zv[1]]);
    }

    if web_swing_on() && c.veh.is_none() && !ks.slam_active {
        if !ks.web_protected || ks.web_ped != c.ped {
            set_protection(c.ped, true, on_bits);
            ks.web_protected = true;
            ks.web_ped = c.ped;
        }
        let hold_swing = fg && (key_down(0x20) || key_down(0x45)); // Space or E
        if hold_swing {
            let (anchor, rope_len) = match ks.web_anchor {
                Some(a) => (a, ks.web_rope_len),
                None => {
                    let (a, len) = compute_web_anchor(ped_pos, cam_fwd);
                    ks.web_anchor = Some(a);
                    ks.web_rope_len = len;
                    // Crisp initial upward lift if swinging off the street.
                    let cur = ext_ent(ExtN::GetEntitySpeedVector, c.ped, &[0]).map(|r| to_v3(&r)).unwrap_or([0.0; 3]);
                    let kick = v3(clamp_vec([cur[0] + cam_fwd[0] * 14.0, cur[1] + cam_fwd[1] * 14.0, cur[2].max(10.5)], WEB_MAX_SPEED));
                    base_ent(BaseN::SetEntityVelocity, c.ped, &[kick[0], kick[1]]);
                    (a, len)
                }
            };
            let cur_vel = ext_ent(ExtN::GetEntitySpeedVector, c.ped, &[0]).map(|r| to_v3(&r)).unwrap_or([0.0; 3]);
            let step = step_pendulum_swing(ped_pos, cur_vel, anchor, rope_len, cam_fwd, dt);
            let pv = v3(step.vel);
            base_ent(BaseN::SetEntityVelocity, c.ped, &[pv[0], pv[1]]);
            if step.auto_release {
                ks.web_anchor = None;
            }
        } else {
            ks.web_anchor = None;
        }
    } else if ks.web_protected && !ext_yes(ExtN::IsEntityInAir, ks.web_ped, &[]) {
        ks.web_anchor = None;
        set_protection(ks.web_ped, false, on_bits);
        ks.web_protected = false;
    }

    // -------------------------------------------------------------------------
    // 4. TurboSystemV Ultra Nitro + Benny's Live Street Tuner
    // -------------------------------------------------------------------------
    if let Some(veh) = c.veh {
        if ASK_REPAIR_WASH.swap(false, AcqRel) {
            base_ent(BaseN::SetVehicleFixed, veh, &[]);
            base_ent(BaseN::ResetAllVehicleDirt, veh, &[]);
            base_ent(BaseN::RemoveDecalsFromVehicle, veh, &[]);
            base_ent(BaseN::SetVehicleDirtLevel, veh, &[f(0.0)]);
        }
        if ASK_APPLY_ENGINE_TIER.swap(false, AcqRel) && engine_tier() > 0 {
            ext::apply_engine_tuner_parts(veh, engine_tier());
        }
        if ASK_HYDRAULICS_HOP.swap(false, AcqRel) && !ext_yes(ExtN::IsEntityInAir, veh, &[]) {
            let imp = v3([0.0, 0.0, 6.8]);
            ext_ent(ExtN::ApplyForceToEntityCenterOfMass, veh, &[1, imp[0], imp[1], 0, 0, 1, 0]);
        }
        if ASK_HYDRAULICS_SLAM.swap(false, AcqRel) {
            let imp = v3([0.0, 0.0, -5.5]);
            ext_ent(ExtN::ApplyForceToEntityCenterOfMass, veh, &[1, imp[0], imp[1], 0, 0, 1, 0]);
        }

        let cur_vel = ext_ent(ExtN::GetEntitySpeedVector, veh, &[0]).map(|r| to_v3(&r)).unwrap_or([0.0; 3]);
        let speed = vec_len(cur_vel);
        let in_air = ext_yes(ExtN::IsEntityInAir, veh, &[]);
        let tier_bonus = ENGINE_TIERS.get(usize::from(engine_tier())).map_or(0.0, |t| t.1);

        // Ultra Nitro (`LShift`) + Engine Boost
        let boost_held = fg && ultra_nitro_on() && key_down(0x10);
        if let Some(veh_fwd) = ext_ent(ExtN::GetEntityForwardVector, veh, &[]).map(|r| to_v3(&r))
            && let Some(next_vel) = step_ultra_nitro(cur_vel, veh_fwd, boost_held, nitro_mult(), tier_bonus, dt, &mut ks.nitro_spool)
        {
            let pv = v3(next_vel);
            base_ent(BaseN::SetEntityVelocity, veh, &[pv[0], pv[1]]);
        } else if !boost_held {
            let _ = step_ultra_nitro(cur_vel, [0.0, 1.0, 0.0], false, nitro_mult(), tier_bonus, dt, &mut ks.nitro_spool);
        }

        // Passive Engine Boost assist while holding W (even without holding Shift)
        if fg && tier_bonus > 0.0 && key_down(0x57) && !boost_held && !in_air && speed > 4.0 && speed < 95.0 {
            if let Some(veh_fwd) = ext_ent(ExtN::GetEntityForwardVector, veh, &[]).map(|r| to_v3(&r)) {
                let push = 8.5 * tier_bonus * dt;
                let next = clamp_vec(
                    [cur_vel[0] + veh_fwd[0] * push, cur_vel[1] + veh_fwd[1] * push, cur_vel[2]],
                    NITRO_MAX_SPEED,
                );
                let pv = v3(next);
                base_ent(BaseN::SetEntityVelocity, veh, &[pv[0], pv[1]]);
            }
        }

        // Aero Downforce Lock
        if (ultra_nitro_on() || engine_tier() > 0) && aero_downforce() && !in_air && !ext_yes(ExtN::IsEntityInWater, veh, &[]) {
            let df = compute_aero_downforce(speed);
            if df < -0.1 {
                let imp = v3([0.0, 0.0, df * dt]);
                ext_ent(ExtN::ApplyForceToEntityCenterOfMass, veh, &[1, imp[0], imp[1], 0, 0, 1, 0]);
            }
        }

        // Instant Super-Brake (`Space` or `S` without `W`)
        let brake_held = fg && super_brake_on() && (key_down(0x20) || (key_down(0x53) && !key_down(0x57)));
        if brake_held && !in_air && speed > 2.5 {
            let damped = compute_super_brake_velocity(cur_vel, dt);
            let pv = v3(damped);
            base_ent(BaseN::SetEntityVelocity, veh, &[pv[0], pv[1]]);
        }
    } else {
        ks.nitro_spool = 0.0;
        ASK_HYDRAULICS_HOP.store(false, Release);
        ASK_HYDRAULICS_SLAM.store(false, Release);
        ASK_REPAIR_WASH.store(false, Release);
        ASK_APPLY_ENGINE_TIER.store(false, Release);
    }

    // Update live HUD snapshot.
    let mut h = HUD.lock().unwrap_or_else(PoisonError::into_inner);
    h.vortex_on = vortex_on();
    h.vortex_count = ks.vortex_cars.len();
    h.zero_g = zero_g_bubble();
    h.flight_on = mark85_flight();
    h.flight_speed_ms = vec_len(ks.flight_vel);
    h.slam_active = ks.slam_active;
    h.web_swing_on = web_swing_on();
    h.web_attached = ks.web_anchor.is_some();
    h.nitro_on = ultra_nitro_on();
    h.nitro_pct = (ks.nitro_spool * 100.0).round().clamp(0.0, 100.0) as u8;
    h.aero_downforce = aero_downforce();
    h.super_brake = super_brake_on();
    h.engine_tier = engine_tier();
    h.any_active = any_mode_active() || ks.slam_active;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vortex_spring_damper_orbits_above_street_and_clamps_speed() {
        let player = [100.0, 200.0, 15.0];
        let car = [140.0, 240.0, 15.0];
        let v = compute_vortex_velocity(player, car, [0.0; 3], 0, 12, 0.0);
        assert!(vec_finite(v));
        assert!(vec_len(v) <= MAX_VORTEX_SPEED + 0.01);
        assert!(v[2] > 0.0, "car below orbital ring must lift upward: {v:?}");

        // Extreme distance still clamps strictly to MAX_VORTEX_SPEED.
        let far = compute_vortex_velocity(player, [5000.0, -5000.0, -200.0], [0.0; 3], 5, 12, 1.0);
        assert!(vec_len(far) <= MAX_VORTEX_SPEED + 0.01);

        // Non-finite input safely zeroes out.
        assert_eq!(compute_vortex_velocity([f32::NAN, 0.0, 0.0], car, [0.0; 3], 0, 12, 0.0), [0.0; 3]);
    }

    #[test]
    fn yeet_shockwave_and_zero_g_physics_stay_bounded_and_directional() {
        let yeet = compute_yeet_velocity([0.0, 1.0, 0.0]);
        assert!(yeet[1] > 100.0 && yeet[2] > 10.0 && vec_len(yeet) <= YEET_MAX_SPEED + 0.01);

        let blast = compute_shockwave_velocity([0.0, 0.0, 0.0], [10.0, 0.0, 0.0]).expect("within 40m");
        assert!(blast[0] >= SHOCKWAVE_MIN_SPEED && blast[0] <= SHOCKWAVE_MAX_SPEED + 1.0);
        assert!(blast[2] >= 16.0);
        assert!(compute_shockwave_velocity([0.0; 3], [55.0, 0.0, 0.0]).is_none(), "beyond 40m ignored");

        let zg = compute_zero_g_velocity([2.0, 0.0, -1.0], 0.05);
        assert!(zg[2] > -1.0, "zero-g lifts against gravity");
        assert!(vec_len(zg) <= 35.0);
    }

    #[test]
    fn mark85_flight_accelerates_to_mach2_and_hovers_when_idle() {
        let (fwd, right) = camera_basis([0.0, 0.0, 0.0]);
        let mut vel = [0.0; 3];
        for _ in 0..120 {
            vel = step_mark85_flight(vel, fwd, right, [1.0, 0.0, 0.0, 1.0], 1.0 / 60.0);
        }
        assert!(vel[1] > 115.0 && vec_len(vel) <= MARK85_MACH2_SPEED + 0.01, "Mach-2 afterburner: {vel:?}");
        // Idle hover damps smoothly toward zero.
        for _ in 0..90 {
            vel = step_mark85_flight(vel, fwd, right, [0.0; 4], 1.0 / 60.0);
        }
        assert!(vec_len(vel) < 1.0, "hover stabilization failed: {vel:?}");
    }

    #[test]
    fn spiderman_pendulum_enforces_radial_tension_and_auto_releases_upward() {
        let player = [0.0, 0.0, 20.0];
        let (anchor, rope_len) = compute_web_anchor(player, [0.0, 1.0, 0.0]);
        assert!((anchor[1] - WEB_ANCHOR_FORWARD).abs() < 0.01);
        assert!((anchor[2] - (20.0 + WEB_ANCHOR_UP)).abs() < 0.01);
        assert!((15.0..=62.0).contains(&rope_len));

        // Falling straight downward at taut rope length must remove outward radial speed.
        let under = [anchor[0], anchor[1], anchor[2] - rope_len];
        let step = step_pendulum_swing(under, [0.0, 15.0, -25.0], anchor, rope_len, [0.0, 1.0, 0.0], 1.0 / 60.0);
        assert!(step.vel[2] > -2.0, "radial tension must cancel downward fall: {:?}", step.vel);
        assert!(!step.auto_release);

        // Past bottom climbing upward triggers automatic release arc.
        let past = [anchor[0], anchor[1] + rope_len * 0.55, anchor[2] - rope_len * 0.75];
        let release = step_pendulum_swing(past, [0.0, 25.0, 12.0], anchor, rope_len, [0.0, 1.0, 0.0], 1.0 / 60.0);
        assert!(release.auto_release);
        assert!(release.vel[2] > 15.0 && vec_len(release.vel) <= WEB_MAX_SPEED + 0.01);

        let zip = compute_web_zip_velocity([0.0, 1.0, 0.2]);
        assert!(zip[1] > 35.0 && zip[2] > 8.0);
    }

    #[test]
    fn ultra_nitro_spool_downforce_and_super_brake_work_cleanly() {
        let mut spool = 0.0f32;
        let mut vel = [0.0, 10.0, 0.0];
        for _ in 0..60 {
            if let Some(next) = step_ultra_nitro(vel, [0.0, 1.0, 0.0], true, 3.0, 0.45, 1.0 / 60.0, &mut spool) {
                vel = next;
            }
        }
        assert!((spool - 1.0).abs() < 0.01, "spool should reach 100%: {spool}");
        assert!(vel[1] > 55.0 && vec_len(vel) <= NITRO_MAX_SPEED + 0.01);
        assert_eq!(compute_aero_downforce(5.0), 0.0);
        assert!(compute_aero_downforce(60.0) < -10.0 && compute_aero_downforce(200.0) >= -24.0);

        let braked = compute_super_brake_velocity([0.0, 60.0, 0.0], 0.1);
        assert!(braked[1] < 25.0, "super brake must strongly damp speed: {braked:?}");
    }

    #[test]
    fn kinetic_toggles_and_hud_summary_track_state() {
        reset_all_toggles();
        assert!(!any_mode_active());
        assert_eq!(hud_snapshot().summary_line(), "KINETIC STANDBY");
        set_mark85_flight(true);
        assert!(mark85_flight() && !web_swing_on());
        set_web_swing_on(true);
        assert!(web_swing_on() && !mark85_flight(), "Mark-85 and Web-Swing stay mutually exclusive");
        set_vortex_on(true);
        set_ultra_nitro_on(true);
        set_engine_tier(4);
        let line = hud_snapshot().summary_line();
        assert!(line.contains("VORTEX") && line.contains("WEB") && line.contains("NITRO") && line.contains("WARP"), "{line}");
        reset_all_toggles();
        assert!(!any_mode_active());
    }
}
