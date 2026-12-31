//! Unified PC gameplay camera FOV engine at the title's final camera handoff, build 1.0.2.1.
//!
//! Covers all four independent gameplay camera contexts (plus dynamic vehicle speed FOV) through
//! the single verified publication hook (`PUBLISH_CALL = 0x00c6_cb20` -> `PUBLISH = 0x00f5_1cb0`),
//! benefiting TrueKeys, Darner controls, native 1P/3P, F7 1P, and controller players alike:
//! - **First-person on-foot** (`view_mode == 2` on foot, `DARNER_FIRST_PERSON_FOV` / `set`):
//!   horizontal 16:9 FOV (`70..=120°`) via tangent-space scaling relative to the 54° vertical
//!   reference lens, keeping optical zoom ratios intact.
//! - **First-person vehicle** (`view_mode == 2` in a vehicle, `DARNER_FIRST_PERSON_VEHICLE_FOV` /
//!   `set_first_person_vehicle`): independent cockpit/driver horizontal 16:9 FOV (`70..=120°`) with
//!   a ~255 ms lock-free seat-transition glide between on-foot and in-vehicle 1P views.
//! - **Third-person on-foot** (`view_mode` in `0 | 1 | 3`, `DARNER_THIRD_PERSON_FOV` /
//!   `set_third_person`): additive horizontal 16:9 degree boost (`+1..=+30°`) or target
//!   horizontal FOV (`65..=120°`), with a C1-continuous smoothstep ADS/scope zoom taper
//!   (`34°..=42°` vertical) so sniper scopes, binoculars, and tight iron-sight aim keep 100%
//!   stock optical magnification.
//! - **Third-person vehicle** (`view_mode` in `0 | 1 | 3` while seated in a vehicle,
//!   `DARNER_VEHICLE_FOV` / `set_vehicle`, plus optional dynamic speed-scaled boost
//!   `DARNER_VEHICLE_SPEED_FOV` / `set_vehicle_speed` `0..=10°`): independent wider driving FOV
//!   with a ~255 ms lock-free seat transition glide and ~195 ms speed low-pass so entering,
//!   exiting, or driving over bumps never pops or jitters the camera.
//!
//! References (MIT, no code imported): ChuangHoward902/gta6-fov-wheel,
//! 83a740dc, README (nominal vertical FOV and lens scaling), and
//! erfet/VI-FirstPerson, 03f6642e, src/main.cpp (final frame vs feedback).
//! The director selection, camera class hierarchy (`0x1f13_c983`, `0x12fb_39d9`, `0xa2e9_2989`),
//! and stack call site below come from the local 1.0.2.1 build.
//! See also larpcity/larp#490 for the horizontal 16:9 convention.

use darner_input::Seat;
use darner_loader::callhook::{self, Regs};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

const PUBLISH_CALL: usize = 0x00c6_cb20;
const PUBLISH: usize = 0x00f5_1cb0;
const STACK_FRAME: usize = 0x1d0;
const FOV: usize = 0x50;
const VIEW_STATE: usize = 0x0507_3c20;
const VIEW_VTABLE: usize = 0x065b_7d70;
const VIEW_MODE: usize = 0x98;
const GAMEPLAY_VTABLE: usize = 0x065b_6020;
const GAMEPLAY: usize = 0x099f_ece8;
const DIRECTOR: usize = 0x098c_14e8;
const DIRECTORS: usize = 0x098c_14f4;
const CAMERA: usize = 0x098c_1580;
const CAMERA_CLASS: usize = 0x098c_1590;
const CAMERAS: usize = 0x098c_15b4;

// Verified 1.0.2.1 gameplay camera leaf classes:
// - 0x1f13_c983 (vt 0x065b_60b0): primary gameplay camera
// - 0x12fb_39d9 (vt 0x063d_96d0): sole verified subclass of 0x1f13_c983
// - 0xa2e9_2989 (vt 0x065b_5f10): secondary/POV gameplay camera
const CLASS_GAMEPLAY_PRIMARY: u32 = 0x1f13_c983;
const CLASS_GAMEPLAY_DERIVED: u32 = 0x12fb_39d9;
const CLASS_GAMEPLAY_POV: u32 = 0xa2e9_2989;

const ASPECT_16_9: f64 = 16.0 / 9.0;
const INV_ASPECT_16_9: f64 = 9.0 / 16.0;
const FIRST_PERSON_REF_VFOV: f32 = 54.0;
const THIRD_PERSON_REF_VFOV: f32 = 48.0;
const MAX_THIRD_PERSON_HFOV: f64 = 135.0;

// Smoothstep ADS / optical zoom preservation window (native vertical FOV degrees).
// Sniper scopes & binoculars (~10°..32°) stay <= ZOOM_FLOOR -> 0.0 weight (100% stock zoom).
// Over-the-shoulder ADS (~35°..41°) eases smoothly; normal 3rd-person (~45°..58°) gets full 1.0.
const THIRD_PERSON_ZOOM_FLOOR: f32 = 34.0;
const THIRD_PERSON_ZOOM_FULL: f32 = 42.0;

// Exponential seat-transition time constant (~255 ms to 95% settle).
const SEAT_BLEND_TAU_SECS: f64 = 0.085;
// Smooth velocity low-pass time constant (~195 ms to 95% settle) so bumps never jitter FOV.
const SPEED_BLEND_TAU_SECS: f64 = 0.065;
const SEAT_BLEND_SNAP_GAP_US: u64 = 500_000;
const SEAT_BLEND_EPS: f32 = 0.002;
const MAX_VEHICLE_SPEED_FOV: f32 = 10.0;

/// Atomic sentinel values for runtime third-person / speed FOV overrides:
/// `0` = fall back to env var; `1` = explicit stock/off; `2` = Offset; `3` = Horizontal.
const OVERRIDE_ENV_FALLBACK: u64 = 0;
const OVERRIDE_OFF: u64 = 1;
const OVERRIDE_OFFSET: u64 = 2;
const OVERRIDE_HORIZONTAL: u64 = 3;

static BASE: AtomicUsize = AtomicUsize::new(0);
static MOTION_STATE: AtomicUsize = AtomicUsize::new(0);
/// The first-person on-foot angle the player asks for, in degrees from side to side (a float; 0: env fallback / engine's own).
static ASKED: AtomicU32 = AtomicU32::new(0);
static FIRST_PERSON_VEHICLE_OVERRIDE: AtomicU64 = AtomicU64::new(OVERRIDE_ENV_FALLBACK);
static THIRD_PERSON_OVERRIDE: AtomicU64 = AtomicU64::new(OVERRIDE_ENV_FALLBACK);
static VEHICLE_OVERRIDE: AtomicU64 = AtomicU64::new(OVERRIDE_ENV_FALLBACK);
static VEHICLE_SPEED_OVERRIDE: AtomicU64 = AtomicU64::new(OVERRIDE_ENV_FALLBACK);
static SEAT_SMOOTHER: SeatSmoother = SeatSmoother::new();
static SPEED_SMOOTHER: SeatSmoother = SeatSmoother::new();

/// Third-person FOV adjustment specification: either an additive 16:9 horizontal
/// boost (`+1..=+30°`) or a target 16:9 horizontal FOV (`65..=120°`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FovSpec {
    Offset(f32),
    Horizontal(f32),
}

impl FovSpec {
    /// Parses a third-person FOV string (`+1..=+30`, `1..=30`, or `65..=120`,
    /// with optional `deg` / `°` suffix). Returns `None` for off/default/invalid.
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        let stripped = trimmed
            .strip_suffix("deg")
            .or_else(|| trimmed.strip_suffix("DEG"))
            .or_else(|| trimmed.strip_suffix('°'))
            .unwrap_or(trimmed)
            .trim();
        if stripped.is_empty()
            || matches!(
                stripped.to_ascii_lowercase().as_str(),
                "0" | "+0" | "off" | "default" | "stock" | "none" | "false"
            )
        {
            return None;
        }
        if let Some(rest) = stripped.strip_prefix('+') {
            let deg = rest.trim().parse::<f32>().ok()?;
            return (deg.is_finite() && (1.0..=30.0).contains(&deg)).then_some(Self::Offset(deg));
        }
        let val = stripped.parse::<f32>().ok()?;
        if !val.is_finite() {
            return None;
        }
        if (1.0..=30.0).contains(&val) {
            Some(Self::Offset(val))
        } else if (65.0..=120.0).contains(&val) {
            Some(Self::Horizontal(val))
        } else {
            None
        }
    }

    fn encode(spec: Option<Self>) -> u64 {
        match spec {
            None => OVERRIDE_OFF,
            Some(Self::Offset(v)) if v.is_finite() && (1.0..=30.0).contains(&v) => {
                OVERRIDE_OFFSET | (u64::from(v.to_bits()) << 32)
            }
            Some(Self::Horizontal(v)) if v.is_finite() && (65.0..=120.0).contains(&v) => {
                OVERRIDE_HORIZONTAL | (u64::from(v.to_bits()) << 32)
            }
            _ => OVERRIDE_OFF,
        }
    }

    fn decode(packed: u64, env_fallback: impl FnOnce() -> Option<Self>) -> Option<Self> {
        match packed & 0xffff_ffff {
            OVERRIDE_ENV_FALLBACK => env_fallback(),
            OVERRIDE_OFFSET => Some(Self::Offset(f32::from_bits((packed >> 32) as u32))),
            OVERRIDE_HORIZONTAL => Some(Self::Horizontal(f32::from_bits((packed >> 32) as u32))),
            _ => None,
        }
    }
}

/// The first-person on-foot angle through the player's eyes, in degrees from side to side of a 16:9 picture.
pub fn set(angle: Option<f32>) {
    let valid = angle.filter(|v| v.is_finite() && (70.0..=120.0).contains(v));
    ASKED.store(valid.unwrap_or(0.0).to_bits(), Ordering::Release);
}

/// Live first-person in-vehicle horizontal 16:9 FOV override (`70..=120°`, `None` restores stock FOV).
pub fn set_first_person_vehicle(angle: Option<f32>) {
    let encoded = match angle {
        Some(v) if v.is_finite() && (70.0..=120.0).contains(&v) => {
            OVERRIDE_HORIZONTAL | (u64::from(v.to_bits()) << 32)
        }
        _ => OVERRIDE_OFF,
    };
    FIRST_PERSON_VEHICLE_OVERRIDE.store(encoded, Ordering::Release);
}

/// Live third-person on-foot FOV override (`None` restores stock FOV).
pub fn set_third_person(spec: Option<FovSpec>) {
    THIRD_PERSON_OVERRIDE.store(FovSpec::encode(spec), Ordering::Release);
}

/// Live third-person vehicle FOV override (`None` restores stock FOV).
pub fn set_vehicle(spec: Option<FovSpec>) {
    VEHICLE_OVERRIDE.store(FovSpec::encode(spec), Ordering::Release);
}

/// Live dynamic speed-scaled vehicle FOV boost (`0..=10°`, `None` or `<= 0` disables).
pub fn set_vehicle_speed(degrees: Option<f32>) {
    let encoded = match degrees {
        Some(v) if v.is_finite() && v > 0.0 => {
            OVERRIDE_OFFSET | (u64::from(v.min(MAX_VEHICLE_SPEED_FOV).to_bits()) << 32)
        }
        _ => OVERRIDE_OFF,
    };
    VEHICLE_SPEED_OVERRIDE.store(encoded, Ordering::Release);
}

fn trace_lens() -> bool {
    static TRACE: OnceLock<bool> = OnceLock::new();
    *TRACE.get_or_init(|| std::env::var("DARNER_TRACE_FOV").as_deref() == Ok("1"))
}

fn parse_env_spec(name: &str) -> Option<FovSpec> {
    let raw = std::env::var(name).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = FovSpec::parse(trimmed);
    if parsed.is_none()
        && !matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "0" | "+0" | "off" | "default" | "stock" | "none" | "false"
        )
    {
        tracing::warn!(
            env = name,
            raw = trimmed,
            "camera FOV: ignoring invalid override (expected +1..=+30 offset or 65..=120 horizontal)"
        );
    }
    parsed
}

/// Parses a first-person horizontal 16:9 FOV string (`70..=120`, with optional `deg` / `°` suffix).
/// Returns `None` for off/default/stock/invalid.
pub fn parse_first_person_fov(raw: &str) -> Option<f32> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_suffix("deg")
        .or_else(|| trimmed.strip_suffix("DEG"))
        .or_else(|| trimmed.strip_suffix('°'))
        .unwrap_or(trimmed)
        .trim();
    if stripped.is_empty()
        || stripped.starts_with('+')
        || matches!(
            stripped.to_ascii_lowercase().as_str(),
            "0" | "off" | "default" | "stock" | "none" | "false"
        )
    {
        return None;
    }
    stripped
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite() && (70.0..=120.0).contains(v))
}

fn parse_env_first_person(name: &str) -> Option<f32> {
    let raw = std::env::var(name).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = parse_first_person_fov(trimmed);
    if parsed.is_none()
        && !matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "0" | "+0" | "off" | "default" | "stock" | "none" | "false"
        )
    {
        tracing::warn!(
            env = name,
            raw = trimmed,
            "camera FOV: ignoring invalid first-person override (expected 70..=120 horizontal)"
        );
    }
    parsed
}

/// Parses a dynamic vehicle speed FOV boost string (`0..=10`, with optional `+` / `deg` / `°`).
/// Returns `None` for off/default/invalid.
pub fn parse_speed_fov(raw: &str) -> Option<f32> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_suffix("deg")
        .or_else(|| trimmed.strip_suffix("DEG"))
        .or_else(|| trimmed.strip_suffix('°'))
        .unwrap_or(trimmed)
        .trim();
    let stripped = stripped.strip_prefix('+').unwrap_or(stripped).trim();
    if stripped.is_empty()
        || matches!(
            stripped.to_ascii_lowercase().as_str(),
            "0" | "off" | "default" | "stock" | "none" | "false"
        )
    {
        return None;
    }
    stripped
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite() && *v > 0.0 && *v <= MAX_VEHICLE_SPEED_FOV)
}

fn env_first_person_fov() -> Option<f32> {
    static VALUE: OnceLock<Option<f32>> = OnceLock::new();
    *VALUE.get_or_init(|| parse_env_first_person("DARNER_FIRST_PERSON_FOV"))
}

fn env_first_person_vehicle_fov() -> Option<f32> {
    static VALUE: OnceLock<Option<f32>> = OnceLock::new();
    *VALUE.get_or_init(|| parse_env_first_person("DARNER_FIRST_PERSON_VEHICLE_FOV"))
}

fn env_third_person_fov() -> Option<FovSpec> {
    static VALUE: OnceLock<Option<FovSpec>> = OnceLock::new();
    *VALUE.get_or_init(|| parse_env_spec("DARNER_THIRD_PERSON_FOV"))
}

fn env_vehicle_fov() -> Option<FovSpec> {
    static VALUE: OnceLock<Option<FovSpec>> = OnceLock::new();
    *VALUE.get_or_init(|| parse_env_spec("DARNER_VEHICLE_FOV"))
}

fn env_vehicle_speed_fov() -> Option<f32> {
    static VALUE: OnceLock<Option<f32>> = OnceLock::new();
    *VALUE.get_or_init(|| {
        let raw = std::env::var("DARNER_VEHICLE_SPEED_FOV").ok()?;
        let trimmed = raw.trim();
        let parsed = parse_speed_fov(trimmed);
        if parsed.is_none()
            && !trimmed.is_empty()
            && !matches!(
                trimmed.to_ascii_lowercase().as_str(),
                "0" | "+0" | "off" | "default" | "stock" | "none" | "false"
            )
        {
            tracing::warn!(
                raw = trimmed,
                "camera FOV: ignoring invalid DARNER_VEHICLE_SPEED_FOV (expected 0..=10)"
            );
        }
        parsed
    })
}

fn first_person_foot_target() -> Option<f32> {
    let asked = f32::from_bits(ASKED.load(Ordering::Acquire));
    if asked.is_finite() && (70.0..=120.0).contains(&asked) {
        Some(asked)
    } else {
        env_first_person_fov()
    }
}

pub(crate) fn first_person_vehicle_target() -> Option<f32> {
    let packed = FIRST_PERSON_VEHICLE_OVERRIDE.load(Ordering::Acquire);
    match packed & 0xffff_ffff {
        OVERRIDE_ENV_FALLBACK => env_first_person_vehicle_fov(),
        OVERRIDE_HORIZONTAL => Some(f32::from_bits((packed >> 32) as u32)),
        _ => None,
    }
}

pub(crate) fn third_person_target() -> Option<FovSpec> {
    FovSpec::decode(THIRD_PERSON_OVERRIDE.load(Ordering::Acquire), env_third_person_fov)
}

pub(crate) fn vehicle_target() -> Option<FovSpec> {
    FovSpec::decode(VEHICLE_OVERRIDE.load(Ordering::Acquire), env_vehicle_fov)
}

pub(crate) fn vehicle_speed_fov_target() -> f32 {
    let packed = VEHICLE_SPEED_OVERRIDE.load(Ordering::Acquire);
    match packed & 0xffff_ffff {
        OVERRIDE_ENV_FALLBACK => env_vehicle_speed_fov().unwrap_or(0.0),
        OVERRIDE_OFFSET => f32::from_bits((packed >> 32) as u32),
        _ => 0.0,
    }
}

/// Smoothstep normalized vehicle speed `[0.0, 1.0]` from the title's verified motion globals
/// (`speed` at `+0x10`, `vehicle` at `+0x1d`, `threshold` at `+0x30`). Returns `0.0` below
/// `0.25x` threshold (~parking/crawling) and saturates at `1.75x` threshold (~highway/supercar).
fn speed_norm_of(vehicle: bool, speed: f32, threshold: f32) -> f32 {
    if !vehicle || !speed.is_finite() || !threshold.is_finite() || threshold <= 0.0 || speed <= 0.0 {
        return 0.0;
    }
    let ratio = speed / threshold;
    let t = ((ratio - 0.25) / 1.50).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn live_vehicle_speed_norm() -> f32 {
    let state = MOTION_STATE.load(Ordering::Acquire);
    if state == 0 {
        return 0.0;
    }
    // SAFETY: verified 1.0.2.1 motion globals mapped for the lifetime of the process.
    unsafe {
        let vehicle = ((state + 0x1d) as *const u8).read_volatile() == 1;
        let speed = ((state + 0x10) as *const f32).read_volatile();
        let threshold = ((state + 0x30) as *const f32).read_volatile();
        speed_norm_of(vehicle, speed, threshold)
    }
}

fn half_tan(degrees: f32) -> f64 {
    (f64::from(degrees).to_radians() * 0.5).tan()
}

/// The reference is approximate. Apply a constant magnification change to
/// the actual lens so a zoom, including its easing, keeps the same ratio.
/// The frame copy at 0x53afaa0 accepts 1..=130 vertical degrees.
fn adjusted(native: f32, horizontal: f32) -> Option<f32> {
    if !(70.0..=120.0).contains(&horizontal) || !(1.0..=130.0).contains(&native) {
        return None;
    }
    let scale = half_tan(horizontal) * INV_ASPECT_16_9 / half_tan(FIRST_PERSON_REF_VFOV);
    let vertical = (2.0 * (half_tan(native) * scale).atan()).to_degrees() as f32;
    (1.0..=130.0).contains(&vertical).then_some(vertical)
}

/// C1-continuous smoothstep weight preserving sniper scopes, binoculars, and ADS zoom.
fn third_person_zoom_weight(native: f32) -> f32 {
    if !native.is_finite() || native <= THIRD_PERSON_ZOOM_FLOOR {
        return 0.0;
    }
    if native >= THIRD_PERSON_ZOOM_FULL {
        return 1.0;
    }
    let t = (native - THIRD_PERSON_ZOOM_FLOOR) / (THIRD_PERSON_ZOOM_FULL - THIRD_PERSON_ZOOM_FLOOR);
    t * t * (3.0 - 2.0 * t)
}

/// Computes the adjusted vertical FOV for a third-person camera (`view_mode` in `0 | 1 | 3`).
/// Returns `None` when stock zoom should remain completely untouched (e.g. sniper scopes).
fn third_person_adjusted(native: f32, spec: FovSpec) -> Option<f32> {
    if !(1.0..=130.0).contains(&native) {
        return None;
    }
    let weight = third_person_zoom_weight(native);
    if weight <= 0.0 {
        return None;
    }
    let vertical = match spec {
        FovSpec::Offset(boost_h) => {
            if !boost_h.is_finite() || boost_h <= 0.0 || boost_h > 30.0 {
                return None;
            }
            let native_h = (2.0 * (half_tan(native) * ASPECT_16_9).atan()).to_degrees();
            let target_h = (native_h + f64::from(boost_h) * f64::from(weight)).min(MAX_THIRD_PERSON_HFOV);
            let target_tan = (target_h.to_radians() * 0.5).tan() * INV_ASPECT_16_9;
            (2.0 * target_tan.atan()).to_degrees() as f32
        }
        FovSpec::Horizontal(requested_h) => {
            if !requested_h.is_finite() || !(65.0..=120.0).contains(&requested_h) {
                return None;
            }
            let raw_scale = half_tan(requested_h) * INV_ASPECT_16_9 / half_tan(THIRD_PERSON_REF_VFOV);
            let scale = 1.0 + (raw_scale - 1.0) * f64::from(weight);
            let max_v_tan = (MAX_THIRD_PERSON_HFOV.to_radians() * 0.5).tan() * INV_ASPECT_16_9;
            let clamped_tan = (half_tan(native) * scale).min(max_v_tan);
            (2.0 * clamped_tan.atan()).to_degrees() as f32
        }
    };
    (1.0..=130.0).contains(&vertical).then_some(vertical)
}

fn add_horizontal_boost(base_v: f32, native: f32, boost_h: f32) -> Option<f32> {
    if !(1.0..=130.0).contains(&base_v) || !boost_h.is_finite() || boost_h <= 0.0 {
        return None;
    }
    let weight = third_person_zoom_weight(native);
    if weight <= 0.0 {
        return None;
    }
    let base_h = (2.0 * (half_tan(base_v) * ASPECT_16_9).atan()).to_degrees();
    let target_h = (base_h + f64::from(boost_h) * f64::from(weight))
        .min(MAX_THIRD_PERSON_HFOV)
        .max(base_h);
    let target_tan = (target_h.to_radians() * 0.5).tan() * INV_ASPECT_16_9;
    let vertical = (2.0 * target_tan.atan()).to_degrees() as f32;
    (1.0..=130.0).contains(&vertical).then_some(vertical)
}

fn blended_first_person(
    native: f32,
    foot: Option<f32>,
    vehicle: Option<f32>,
    vehicle_blend: f32,
    vehicle_speed_boost_h: f32,
) -> Option<f32> {
    if !(1.0..=130.0).contains(&native) || !vehicle_blend.is_finite() {
        return None;
    }
    let foot_v = foot.and_then(|h| adjusted(native, h));
    let veh_base = vehicle.and_then(|h| adjusted(native, h));
    let veh_v = if vehicle_speed_boost_h > 0.0 {
        add_horizontal_boost(veh_base.unwrap_or(native), native, vehicle_speed_boost_h).or(veh_base)
    } else {
        veh_base
    };
    if vehicle_blend <= 0.0 {
        return foot_v;
    }
    if vehicle_blend >= 1.0 {
        return veh_v;
    }
    if foot_v.is_none() && veh_v.is_none() {
        return None;
    }
    let t = f64::from(vehicle_blend.clamp(0.0, 1.0));
    let mixed_tan = half_tan(foot_v.unwrap_or(native)) * (1.0 - t) + half_tan(veh_v.unwrap_or(native)) * t;
    let vertical = (2.0 * mixed_tan.atan()).to_degrees() as f32;
    (1.0..=130.0).contains(&vertical).then_some(vertical)
}

fn blended_third_person(
    native: f32,
    foot: Option<FovSpec>,
    vehicle: Option<FovSpec>,
    vehicle_blend: f32,
    vehicle_speed_boost_h: f32,
) -> Option<f32> {
    if !(1.0..=130.0).contains(&native) || !vehicle_blend.is_finite() {
        return None;
    }
    let foot_v = foot.and_then(|spec| third_person_adjusted(native, spec));
    let veh_base = vehicle.and_then(|spec| third_person_adjusted(native, spec));
    let veh_v = if vehicle_speed_boost_h > 0.0 {
        add_horizontal_boost(veh_base.unwrap_or(native), native, vehicle_speed_boost_h).or(veh_base)
    } else {
        veh_base
    };
    if vehicle_blend <= 0.0 {
        return foot_v;
    }
    if vehicle_blend >= 1.0 {
        return veh_v;
    }
    if foot_v.is_none() && veh_v.is_none() {
        return None;
    }
    let t = f64::from(vehicle_blend.clamp(0.0, 1.0));
    let mixed_tan = half_tan(foot_v.unwrap_or(native)) * (1.0 - t) + half_tan(veh_v.unwrap_or(native)) * t;
    let vertical = (2.0 * mixed_tan.atan()).to_degrees() as f32;
    (1.0..=130.0).contains(&vertical).then_some(vertical)
}

fn smooth_blend_tau(current: f32, target: f32, dt_secs: f64, tau_secs: f64) -> f32 {
    if !target.is_finite() {
        return 0.0;
    }
    if !current.is_finite() || (current - target).abs() <= SEAT_BLEND_EPS {
        return target;
    }
    let dt = dt_secs.clamp(0.0, 0.1);
    let alpha = (1.0 - (-dt / tau_secs).exp()) as f32;
    let next = current + (target - current) * alpha;
    if (next - target).abs() <= SEAT_BLEND_EPS {
        target
    } else {
        next.clamp(0.0, 1.0)
    }
}

struct SeatSmoother {
    last_us: AtomicU64,
    blend_bits: AtomicU32,
}

impl SeatSmoother {
    const fn new() -> Self {
        Self { last_us: AtomicU64::new(0), blend_bits: AtomicU32::new(0) }
    }

    fn step_now(&self, in_vehicle: bool) -> f32 {
        self.step_value_now(if in_vehicle { 1.0 } else { 0.0 }, SEAT_BLEND_TAU_SECS)
    }

    fn step_value_now(&self, target: f32, tau_secs: f64) -> f32 {
        static EPOCH: OnceLock<Instant> = OnceLock::new();
        let now_us = EPOCH.get_or_init(Instant::now).elapsed().as_micros() as u64;
        self.step_value_at(target, now_us.max(1), tau_secs)
    }

    #[cfg(test)]
    fn step_at(&self, in_vehicle: bool, now_us: u64) -> f32 {
        self.step_value_at(if in_vehicle { 1.0 } else { 0.0 }, now_us, SEAT_BLEND_TAU_SECS)
    }

    fn step_value_at(&self, target: f32, now_us: u64, tau_secs: f64) -> f32 {
        let target = if target.is_finite() { target.clamp(0.0, 1.0) } else { 0.0 };
        let prev_us = self.last_us.swap(now_us.max(1), Ordering::Relaxed);
        if prev_us == 0 || now_us.saturating_sub(prev_us) > SEAT_BLEND_SNAP_GAP_US {
            self.blend_bits.store(target.to_bits(), Ordering::Relaxed);
            return target;
        }
        let dt_secs = now_us.saturating_sub(prev_us) as f64 * 1e-6;
        let current = f32::from_bits(self.blend_bits.load(Ordering::Relaxed));
        let next = smooth_blend_tau(current, target, dt_secs, tau_secs);
        self.blend_bits.store(next.to_bits(), Ordering::Relaxed);
        next
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct GameplayLens {
    native: f32,
    view_mode: u32,
    class: u32,
}

#[derive(Clone, Copy)]
struct Selection {
    gameplay: usize,
    director: usize,
    directors: u32,
    camera: usize,
    cameras: u32,
    class: u32,
}

impl Selection {
    // The title's exclusive gameplay check (0x34fbb0), plus the camera
    // list built at 0xc6c7d9. Only accept the verified gameplay camera classes
    // (0x1f13_c983, its sole subclass 0x12fb_39d9, and POV 0xa2e9_2989).
    // Skip blends, cinematics, scripted cameras, and separate optical cameras.
    fn gameplay_only(self) -> bool {
        self.directors == 1
            && self.gameplay != 0
            && self.director == self.gameplay
            && self.cameras == 1
            && self.camera != 0
            && matches!(
                self.class,
                CLASS_GAMEPLAY_PRIMARY | CLASS_GAMEPLAY_DERIVED | CLASS_GAMEPLAY_POV
            )
    }

    /// # Safety
    /// A live gameplay selection with its director and a live or null view.
    unsafe fn gameplay_frame(self, base: usize, view: usize) -> Option<GameplayLens> {
        let director = self.director;
        // SAFETY: the live gameplay director's vtable, render state (0x5406d30),
        // contributing camera (0x53af744) and current child (0x420d51a).
        unsafe {
            if (director as *const usize).read() != base + GAMEPLAY_VTABLE
                || ((director + 0x258) as *const u32).read() != 1
                || ((director + 0x25e) as *const u8).read() != 0
                || ((director + 0x238) as *const usize).read() != self.camera
                || ((director + 0x910) as *const usize).read() != self.camera
            {
                return None;
            }
        }

        // Read actual active view mode (0/1/3 = 3rd-person Near/Med/Far, 2 = 1st-person).
        // SAFETY: the accessor returns a live view component or null. The
        // director's independent output frame was copied at 0x53af717.
        unsafe {
            if view == 0 || (view as *const usize).read() != base + VIEW_VTABLE {
                return None;
            }
            let view_mode = ((view + VIEW_MODE) as *const u32).read();
            if view_mode > 3 {
                return None;
            }
            let native = ((director + 0x180 + FOV) as *const f32).read();
            Some(GameplayLens { native, view_mode, class: self.class })
        }
    }

    /// # Safety
    /// A live gameplay selection with its director and a live or null view.
    #[cfg(test)]
    unsafe fn lens(self, base: usize, view: usize) -> Option<f32> {
        // SAFETY: forwarded from caller.
        let frame = unsafe { self.gameplay_frame(base, view)? };
        (frame.view_mode == 2).then_some(frame.native)
    }
}

// SAFETY: called synchronously by the camera thread between selection
// and publication, with the verified image mapped. The title holds both
// winning objects alive here. No object pointer survives this call.
unsafe fn gameplay_frame(base: usize) -> Option<GameplayLens> {
    // SAFETY: the list counts, winners and class have just been committed
    // by 0xc6c9a7..0xc6caf5. All globals are in this build's mapped data.
    let selected = unsafe {
        Selection {
            gameplay: ((base + GAMEPLAY) as *const usize).read(),
            director: ((base + DIRECTOR) as *const usize).read(),
            directors: ((base + DIRECTORS) as *const u32).read(),
            camera: ((base + CAMERA) as *const usize).read(),
            cameras: ((base + CAMERAS) as *const u32).read(),
            class: ((base + CAMERA_CLASS) as *const u32).read(),
        }
    };
    if trace_lens() {
        static PREVIOUS: AtomicUsize = AtomicUsize::new(0);
        let state = ((selected.directors as usize) << 48)
            | ((selected.cameras as usize) << 32)
            | selected.class as usize;
        if PREVIOUS.swap(state, Ordering::Relaxed) != state {
            tracing::info!(
                "camera FOV: directors={} cameras={} class={:08x} gameplay={}",
                selected.directors,
                selected.cameras,
                selected.class,
                selected.gameplay_only()
            );
        }
    }
    if !selected.gameplay_only() {
        return None;
    }

    // SAFETY: same zero-argument accessor as the F7 selector.
    let view_state =
        unsafe { std::mem::transmute::<usize, extern "C" fn() -> usize>(base + VIEW_STATE) };
    // SAFETY: selected is the live gameplay selection and the accessor
    // returns a live view component or null.
    unsafe { selected.gameplay_frame(base, view_state()) }
}

#[cfg(test)]
fn apply(lens: &mut f32, native: f32, horizontal: f32) {
    // A different value is a later override or a reused, already adjusted
    // frame. Never derive a new angle from our previous output.
    if lens.to_bits() == native.to_bits()
        && let Some(value) = adjusted(native, horizontal)
    {
        *lens = value;
    }
}

fn apply_first_person(
    lens: &mut f32,
    native: f32,
    foot: Option<f32>,
    vehicle: Option<f32>,
    vehicle_blend: f32,
    vehicle_speed_boost_h: f32,
) {
    // Same idempotency guard: never rescale an already-adjusted or overridden frame.
    if lens.to_bits() == native.to_bits()
        && let Some(value) =
            blended_first_person(native, foot, vehicle, vehicle_blend, vehicle_speed_boost_h)
    {
        *lens = value;
    }
}

fn apply_third_person(
    lens: &mut f32,
    native: f32,
    foot: Option<FovSpec>,
    vehicle: Option<FovSpec>,
    vehicle_blend: f32,
    vehicle_speed_boost_h: f32,
) {
    // Same idempotency guard: never rescale an already-adjusted or overridden frame.
    if lens.to_bits() == native.to_bits()
        && let Some(value) =
            blended_third_person(native, foot, vehicle, vehicle_blend, vehicle_speed_boost_h)
    {
        *lens = value;
    }
}

unsafe extern "C" fn before_publish(regs: *mut Regs) {
    let fp_foot = first_person_foot_target();
    let fp_veh = first_person_vehicle_target();
    let tp_foot = third_person_target();
    let tp_veh = vehicle_target();
    let speed_max = vehicle_speed_fov_target();
    if fp_foot.is_none()
        && fp_veh.is_none()
        && tp_foot.is_none()
        && tp_veh.is_none()
        && speed_max <= 0.0
    {
        return;
    }
    let base = BASE.load(Ordering::Acquire);
    // SAFETY: callhook stores the original return slot at the end of Regs.
    let regs = unsafe { &*regs };
    let caller_sp = std::ptr::addr_of!(regs.ret) as usize + size_of::<u64>();
    if base == 0
        || regs.ret as usize != base + PUBLISH_CALL + 5
        || regs.rcx as usize != caller_sp + STACK_FRAME
    {
        return;
    }
    // SAFETY: checked publisher call, during the camera update.
    let Some(frame) = (unsafe { gameplay_frame(base) }) else {
        return;
    };
    // SAFETY: RCX points at the caller's aligned, private stack frame.
    // Only this field changes. The title publishes it at 0xf5202a.
    let lens = unsafe { &mut *((regs.rcx as usize + FOV) as *mut f32) };
    let before = *lens;

    // SAFETY: `base` is the verified mapped build 1.0.2.1 title image.
    let seat = unsafe { darner_input::seat_in_image(base) };
    let in_vehicle = seat != Seat::None;
    let blend = SEAT_SMOOTHER.step_now(in_vehicle);
    let speed_boost = if speed_max > 0.0 {
        let raw_norm = if in_vehicle { live_vehicle_speed_norm() } else { 0.0 };
        SPEED_SMOOTHER.step_value_now(raw_norm, SPEED_BLEND_TAU_SECS) * speed_max
    } else {
        let _ = SPEED_SMOOTHER.step_value_now(0.0, SPEED_BLEND_TAU_SECS);
        0.0
    };

    let ctx = if frame.view_mode == 2 {
        if fp_foot.is_none() && fp_veh.is_none() && speed_max <= 0.0 {
            return;
        }
        apply_first_person(lens, frame.native, fp_foot, fp_veh, blend, speed_boost);
        if in_vehicle { "fp-veh" } else { "fp-foot" }
    } else {
        if tp_foot.is_none() && tp_veh.is_none() && speed_max <= 0.0 {
            return;
        }
        apply_third_person(lens, frame.native, tp_foot, tp_veh, blend, speed_boost);
        if in_vehicle { "tp-veh" } else { "tp-foot" }
    };

    if trace_lens() {
        static FRAMES: AtomicUsize = AtomicUsize::new(0);
        let n = FRAMES.fetch_add(1, Ordering::Relaxed);
        if n < 3 || n.is_multiple_of(30) {
            tracing::info!(
                "camera FOV: frame={n} ctx={ctx} mode={} class={:08x} native={:.3} input={before:.3} output={:.3}",
                frame.view_mode,
                frame.class,
                frame.native,
                *lens
            );
        }
    }
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    // lea rcx,[rsp+1d0h] immediately before the sole call to the publisher.
    // Check the stack argument, the publisher's copy and the FOV store.
    const CHECKS: &[(usize, &[u8])] = &[
        (PUBLISH_CALL - 8, &[0x48, 0x8d, 0x8c, 0x24, 0xd0, 1, 0, 0]),
        (0x00f5_202a, &[0xe8, 0x81, 0xd8, 0x45, 0x04]),
        (0x053a_fac5, &[0xc5, 0xfa, 0x11, 0x41, 0x50]),
        (VIEW_STATE, &[0x48, 0x83, 0xec, 0x28, 0xe8, 0xa7, 0, 0, 0]),
    ];
    for &(rva, expected) in CHECKS {
        // SAFETY: the hash pins all four ranges to mapped title code.
        if unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) }
            != expected
        {
            return Err(format!("the engine: the view's angle: other code at +{rva:#x}"));
        }
    }

    // SAFETY: verified idle image. redirect_call also checks the original
    // call target and preserves the publisher's ABI and registers.
    unsafe { callhook::redirect_call(base + PUBLISH_CALL, base + PUBLISH, before_publish) }
        .map_err(|e| format!("the engine: the view's angle at +{PUBLISH_CALL:#x}: {e}"))?;
    if let Some(m) = super::places().ok().and_then(|h| h.mip_counts) {
        MOTION_STATE.store(base + m.motion, Ordering::Release);
    }
    BASE.store(base, Ordering::Release);
    let fp_foot = env_first_person_fov();
    let fp_veh = env_first_person_vehicle_fov();
    let tp_foot = env_third_person_fov();
    let tp_veh = env_vehicle_fov();
    let speed_env = env_vehicle_speed_fov();
    if fp_foot.is_some()
        || fp_veh.is_some()
        || tp_foot.is_some()
        || tp_veh.is_some()
        || speed_env.is_some()
    {
        tracing::info!(
            ?fp_foot,
            ?fp_veh,
            ?tp_foot,
            ?tp_veh,
            ?speed_env,
            "the engine: 4-way camera FOV active at +{PUBLISH_CALL:#x}"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const GAME: Selection = Selection {
        gameplay: 1,
        director: 1,
        directors: 1,
        camera: 2,
        cameras: 1,
        class: CLASS_GAMEPLAY_PRIMARY,
    };

    fn horiz_16_9(vertical: f32) -> f32 {
        (2.0 * (half_tan(vertical) * ASPECT_16_9).atan()).to_degrees() as f32
    }

    #[test]
    fn only_the_single_gameplay_camera_qualifies() {
        assert!(GAME.gameplay_only());
        assert!(Selection { class: CLASS_GAMEPLAY_DERIVED, ..GAME }.gameplay_only());
        assert!(Selection { class: CLASS_GAMEPLAY_POV, ..GAME }.gameplay_only());
        for other in [
            Selection { director: 3, ..GAME },
            Selection { gameplay: 0, director: 0, ..GAME },
            Selection { directors: 2, ..GAME },
            Selection { camera: 0, ..GAME },
            Selection { cameras: 2, ..GAME },
            Selection { class: 0, ..GAME },
        ] {
            assert!(!other.gameplay_only());
        }
    }

    #[test]
    fn requires_a_current_first_person_view_and_matching_child() {
        let mut director = [0usize; 0x918 / 8];
        let mut view = [0usize; 0x100 / 8];
        director[0] = GAMEPLAY_VTABLE;
        director[0x258 / 8] = 1;
        director[0x238 / 8] = GAME.camera;
        director[0x910 / 8] = GAME.camera;
        director[(0x180 + FOV) / 8] = 54.0f32.to_bits() as usize;
        view[0] = VIEW_VTABLE;
        let read = |director: &[usize], view: &[usize]| {
            let address = director.as_ptr() as usize;
            let selected = Selection { director: address, gameplay: address, ..GAME };
            // SAFETY: aligned local arrays covering all the fields above.
            unsafe { selected.lens(0, view.as_ptr() as usize) }
        };
        for mode in [0, 1, 3] {
            view[VIEW_MODE / 8] = mode;
            assert_eq!(read(&director, &view), None);
        }
        view[VIEW_MODE / 8] = 2;
        assert_eq!(read(&director, &view), Some(54.0));
        for offset in [0, 0x238, 0x258, 0x910] {
            let mut other = director;
            other[offset / 8] = 0;
            assert_eq!(read(&other, &view), None);
        }
        view[0] = 0;
        assert_eq!(read(&director, &view), None);
    }

    #[test]
    fn horizontal_reference_and_relative_zoom_are_preserved() {
        for degrees in 70..=120 {
            let requested = degrees as f32;
            let normal = adjusted(54.0, requested).unwrap();
            let zoom = adjusted(27.0, requested).unwrap();
            let tangent = |v: f32| (v.to_radians() * 0.5).tan();
            let horizontal = (2.0 * (tangent(normal) * (16.0 / 9.0)).atan()).to_degrees();
            assert!((horizontal - requested).abs() < 0.0001);
            assert!(
                (tangent(zoom) / tangent(normal) - tangent(27.0) / tangent(54.0)).abs() < 0.00001
            );
        }
    }

    #[test]
    fn never_rescales_a_reused_frame_or_replaces_an_override() {
        let mut frame = 54.0;
        let expected = adjusted(54.0, 110.0).unwrap();
        for _ in 0..100 {
            apply(&mut frame, 54.0, 110.0);
            assert_eq!(frame, expected);
        }
        let mut other = 24.0;
        apply(&mut other, 54.0, 110.0);
        assert_eq!(other, 24.0);
    }

    #[test]
    fn invalid_lenses_are_untouched() {
        for native in [0.0, -1.0, 131.0, f32::NAN, f32::INFINITY] {
            assert_eq!(adjusted(native, 90.0), None);
        }
        for target in [0.0, 69.0, 121.0, f32::NAN, f32::INFINITY] {
            assert_eq!(adjusted(54.0, target), None);
        }
        assert_eq!(adjusted(130.0, 120.0), None);
    }

    #[test]
    fn fov_spec_and_speed_fov_parse_valid_and_reject_invalid() {
        assert_eq!(FovSpec::parse("+10"), Some(FovSpec::Offset(10.0)));
        assert_eq!(FovSpec::parse("12°"), Some(FovSpec::Offset(12.0)));
        assert_eq!(FovSpec::parse("90deg"), Some(FovSpec::Horizontal(90.0)));
        assert_eq!(FovSpec::parse("105"), Some(FovSpec::Horizontal(105.0)));
        for off in ["", "0", "+0", "off", "default", "stock", "35", "125", "-5", "abc"] {
            assert_eq!(FovSpec::parse(off), None, "{off}");
        }
        assert_eq!(parse_speed_fov("+6°"), Some(6.0));
        assert_eq!(parse_speed_fov("10deg"), Some(10.0));
        for off in ["", "0", "off", "11", "-2", "nan"] {
            assert_eq!(parse_speed_fov(off), None, "{off}");
        }
    }

    #[test]
    fn third_person_preserves_scopes_and_smoothsteps_ads_zoom() {
        // Sniper scopes & binoculars (<= 34 deg vertical) stay 100% stock.
        for scope in [10.0, 20.0, 34.0] {
            assert_eq!(third_person_zoom_weight(scope), 0.0);
            assert_eq!(third_person_adjusted(scope, FovSpec::Offset(15.0)), None);
            assert_eq!(third_person_adjusted(scope, FovSpec::Horizontal(100.0)), None);
        }
        // Over-the-shoulder ADS (34..42 deg) eases smoothly and monotonically.
        let w36 = third_person_zoom_weight(36.0);
        let w38 = third_person_zoom_weight(38.0);
        let w40 = third_person_zoom_weight(40.0);
        assert!(0.0 < w36 && w36 < w38 && (w38 - 0.5).abs() < 1e-6 && w38 < w40 && w40 < 1.0);
        // Normal third-person (>= 42 deg) gets full additive or horizontal target.
        assert_eq!(third_person_zoom_weight(48.0), 1.0);
        let boosted = third_person_adjusted(48.0, FovSpec::Offset(12.0)).unwrap();
        assert!((horiz_16_9(boosted) - (horiz_16_9(48.0) + 12.0)).abs() < 0.01);
        let targeted = third_person_adjusted(48.0, FovSpec::Horizontal(95.0)).unwrap();
        assert!((horiz_16_9(targeted) - 95.0).abs() < 0.01);
    }

    #[test]
    fn seat_smoother_glides_on_transition_and_snaps_after_idle_gap() {
        let s = SeatSmoother::new();
        // First sample snaps immediately to current state (on foot = 0.0).
        assert_eq!(s.step_at(false, 100_000), 0.0);
        // Entering vehicle glides smoothly across ~250 ms without a 1-frame pop.
        let b1 = s.step_at(true, 116_667);
        let b2 = s.step_at(true, 180_000);
        let b3 = s.step_at(true, 350_000);
        assert!(b1 > 0.05 && b1 < 0.35, "b1={b1}");
        assert!(b2 > b1 && b2 < 0.85, "b2={b2}");
        assert!(b3 > b2 && b3 <= 1.0, "b3={b3}");
        // Long cutscene / pause gap (> 500 ms) snaps straight to target.
        let snapped = s.step_at(false, 1_000_000);
        assert_eq!(snapped, 0.0);
    }

    #[test]
    fn vehicle_speed_norm_and_blended_third_person_work_idempotently() {
        assert_eq!(speed_norm_of(false, 50.0, 20.0), 0.0);
        assert_eq!(speed_norm_of(true, 4.0, 20.0), 0.0); // below 0.25x crawl
        let mid = speed_norm_of(true, 20.0, 20.0); // ratio 1.0 -> t = 0.5 -> s = 0.5
        assert!((mid - 0.5).abs() < 1e-6);
        assert_eq!(speed_norm_of(true, 40.0, 20.0), 1.0); // above 1.75x highway

        // Cross-fade between on-foot (+6°) and vehicle (+14° + 6° speed boost) is monotonic & idempotent.
        let foot = Some(FovSpec::Offset(6.0));
        let veh = Some(FovSpec::Offset(14.0));
        let v_foot = blended_third_person(48.0, foot, veh, 0.0, 6.0).unwrap();
        let v_mid = blended_third_person(48.0, foot, veh, 0.5, 6.0).unwrap();
        let v_veh = blended_third_person(48.0, foot, veh, 1.0, 6.0).unwrap();
        assert!(v_foot < v_mid && v_mid < v_veh);
        assert!((horiz_16_9(v_veh) - (horiz_16_9(48.0) + 20.0)).abs() < 0.01);

        let mut frame = 48.0;
        for _ in 0..10 {
            apply_third_person(&mut frame, 48.0, foot, veh, 1.0, 6.0);
            assert_eq!(frame, v_veh);
        }
    }

    #[test]
    fn four_way_first_person_fov_blends_smoothly_and_stays_independent() {
        assert_eq!(parse_first_person_fov("95"), Some(95.0));
        assert_eq!(parse_first_person_fov("105°"), Some(105.0));
        assert_eq!(parse_first_person_fov("120deg"), Some(120.0));
        for off in ["", "0", "off", "default", "stock", "69", "121", "+10", "abc"] {
            assert_eq!(parse_first_person_fov(off), None, "{off}");
        }

        // 1P on-foot only (1P vehicle unset = stock).
        let foot_only = blended_first_person(54.0, Some(100.0), None, 0.0, 0.0).unwrap();
        assert!((horiz_16_9(foot_only) - 100.0).abs() < 0.01);
        assert_eq!(blended_first_person(54.0, Some(100.0), None, 1.0, 0.0), None);
        // Transition glides smoothly from 100 deg on foot toward stock (~83.9 deg) in vehicle.
        let mid_to_stock = blended_first_person(54.0, Some(100.0), None, 0.5, 0.0).unwrap();
        assert!(mid_to_stock > 54.0 && mid_to_stock < foot_only);

        // 1P vehicle only (1P on-foot unset = stock).
        assert_eq!(blended_first_person(54.0, None, Some(110.0), 0.0, 0.0), None);
        let veh_only = blended_first_person(54.0, None, Some(110.0), 1.0, 0.0).unwrap();
        assert!((horiz_16_9(veh_only) - 110.0).abs() < 0.01);

        // Independent 1P foot (90 deg) and 1P vehicle (110 deg + 5 deg speed boost) with monotonic glide.
        let v_foot = blended_first_person(54.0, Some(90.0), Some(110.0), 0.0, 5.0).unwrap();
        let v_mid = blended_first_person(54.0, Some(90.0), Some(110.0), 0.5, 5.0).unwrap();
        let v_veh = blended_first_person(54.0, Some(90.0), Some(110.0), 1.0, 5.0).unwrap();
        assert!((horiz_16_9(v_foot) - 90.0).abs() < 0.01);
        assert!(v_foot < v_mid && v_mid < v_veh);
        assert!((horiz_16_9(v_veh) - 115.0).abs() < 0.01);

        // Idempotency guard on apply_first_person.
        let mut frame = 54.0;
        for _ in 0..10 {
            apply_first_person(&mut frame, 54.0, Some(90.0), Some(110.0), 1.0, 5.0);
            assert_eq!(frame, v_veh);
        }

        // Live setter round-trip.
        set_first_person_vehicle(Some(105.0));
        assert_eq!(first_person_vehicle_target(), Some(105.0));
        set_first_person_vehicle(Some(50.0)); // out of range -> off
        assert_eq!(first_person_vehicle_target(), None);
        set_first_person_vehicle(None);
        assert_eq!(first_person_vehicle_target(), None);
    }
}
