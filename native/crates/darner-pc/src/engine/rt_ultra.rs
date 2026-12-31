//! Beyond-Series-X RT reflection ray distance & roughness cutoff (`RT_REFL_TABLE` `+0x06B4_D760`, build 1.0.2.1).
//!
//! Retail `game_scarlett_master.exe` caps its writable `.data` RT reflection tier table (`+0x06B4_D760`, 0x100 B/tier,
//! getter `+0x545_1E10`) at Xbox Series X limits across Med (`+0x6B4_D860`), High (`+0x6B4_D960`), and Ultra (`+0x6B4_DA60`):
//! - Roughness cutoff (`+0x50..+0x60`): `[0.30, 0.40, 0.30, 0.30]` (drops satin asphalt, damp concrete & brushed metal out of RT).
//! - Max ray / cull distance (`+0xDC..+0xE8`): `[50.0, 50.0, 50.0]` meters (read every frame by `+0x358_DF90` -> FP16 GPU CB).
//!
//! This module byte-verifies the getter and all three active RT tiers at startup, snapshots original values, and updates
//! them atomically live without touching `small.rs`'s `+0x80/+0x90/+0xA0` fix. Defaults are strictly stock (`50.0 m`,
//! `0.0` roughness boost -> zero FPS tax until raised in F1 or via `DARNER_RT_REFLECTION_DISTANCE` / `DARNER_RT_ROUGHNESS_BOOST`).
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::*};

use darner_game::settings::Target;

pub const STOCK_DISTANCE: f32 = 50.0;
pub const MIN_DISTANCE: f32 = 50.0;
pub const MAX_DISTANCE: f32 = 150.0;

pub const STOCK_ROUGHNESS_BOOST: f32 = 0.0;
pub const MIN_ROUGHNESS_BOOST: f32 = 0.0;
pub const MAX_ROUGHNESS_BOOST: f32 = 0.50;
const MAX_ROUGHNESS_CUTOFF: f32 = 0.95;

/// `RT_REFL_TABLE` base RVA in writable `.data`, 0x100 bytes per quality tier (0=Low, 1=Med, 2=High, 3=Ultra).
const TABLE_RVA: usize = 0x06B4_D760;
const TIER_STRIDE: usize = 0x100;
const ACTIVE_TIERS: [usize; 3] = [1, 2, 3];
const OFF_ROUGHNESS: usize = 0x50;
const OFF_DISTANCE: usize = 0xDC;

/// Retail getter `+0x545_1E10` (`cmp ecx, 3; ... lea rax, [rip+0x016fb934]; shl rcx, 8; add rax, rcx; ret`).
const GETTER_RVA: usize = 0x0545_1E10;
const GETTER_BYTES: &[u8] = &[
    0x83, 0xF9, 0x03, 0xB8, 0x03, 0x00, 0x00, 0x00, 0x0F, 0x4C, 0xC1, 0x89, 0xC1, 0xC1, 0xF9, 0x1F, 0xC4, 0xE2, 0x70, 0xF2, 0xC8, 0x48, 0x8D, 0x05, 0x34, 0xB9, 0x6F, 0x01, 0x48, 0xC1, 0xE1, 0x08,
    0x48, 0x01, 0xC8, 0xC3,
];

const STOCK_ROUGHNESS: [f32; 4] = [0.3, 0.4, 0.3, 0.3];
const STOCK_DISTANCES: [f32; 3] = [50.0, 50.0, 50.0];

static BASE: AtomicUsize = AtomicUsize::new(0);
static AVAILABLE: AtomicBool = AtomicBool::new(false);
static DISTANCE: AtomicU32 = AtomicU32::new(STOCK_DISTANCE.to_bits());
static ROUGHNESS_BOOST: AtomicU32 = AtomicU32::new(STOCK_ROUGHNESS_BOOST.to_bits());
static DIST_EXPLICIT: AtomicBool = AtomicBool::new(false);
static ROUGH_EXPLICIT: AtomicBool = AtomicBool::new(false);

fn stock_roughness_bytes() -> [u8; 16] {
    let mut out = [0u8; 16];
    for (slot, val) in out.chunks_exact_mut(4).zip(STOCK_ROUGHNESS) {
        slot.copy_from_slice(&val.to_le_bytes());
    }
    out
}

fn stock_distance_bytes() -> [u8; 12] {
    let mut out = [0u8; 12];
    for (slot, val) in out.chunks_exact_mut(4).zip(STOCK_DISTANCES) {
        slot.copy_from_slice(&val.to_le_bytes());
    }
    out
}

/// Parses `DARNER_RT_REFLECTION_DISTANCE` (`"50m"`, `"100"`, `"stock"`/`"off"` -> `50.0`, clamped `50.0..=150.0`).
pub fn parse_distance(raw: &str) -> Option<f32> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(lower.as_str(), "0" | "off" | "stock" | "default") {
        return Some(STOCK_DISTANCE);
    }
    let stripped = lower.strip_suffix('m').unwrap_or(&lower).trim();
    let val = stripped.parse::<f32>().ok()?;
    (val.is_finite() && val > 0.0).then(|| val.clamp(MIN_DISTANCE, MAX_DISTANCE))
}

/// Parses `DARNER_RT_ROUGHNESS_BOOST` (`"0"`, `"stock"`/`"off"` -> `0.0`, `"+0.15"`, `"0.30"`, `"max"` -> `0.50`).
pub fn parse_roughness_boost(raw: &str) -> Option<f32> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(lower.as_str(), "off" | "stock" | "default") {
        return Some(STOCK_ROUGHNESS_BOOST);
    }
    if lower == "max" {
        return Some(MAX_ROUGHNESS_BOOST);
    }
    let stripped = lower.strip_prefix('+').unwrap_or(&lower).trim();
    let val = stripped.parse::<f32>().ok()?;
    val.is_finite().then(|| val.clamp(MIN_ROUGHNESS_BOOST, MAX_ROUGHNESS_BOOST))
}

#[inline]
fn compute_roughness_row(boost: f32) -> [f32; 4] {
    let b = if boost.is_finite() { boost.clamp(MIN_ROUGHNESS_BOOST, MAX_ROUGHNESS_BOOST) } else { 0.0 };
    if b <= 0.0 {
        STOCK_ROUGHNESS
    } else {
        STOCK_ROUGHNESS.map(|v| (v + b).min(MAX_ROUGHNESS_CUTOFF))
    }
}

#[inline]
fn compute_distance_row(distance: f32) -> [f32; 3] {
    let d = if distance.is_finite() { distance.clamp(MIN_DISTANCE, MAX_DISTANCE) } else { STOCK_DISTANCE };
    [d; 3]
}

fn apply_live() {
    if !AVAILABLE.load(Acquire) {
        return;
    }
    let base = BASE.load(Acquire);
    if base == 0 {
        return;
    }
    let rough = compute_roughness_row(roughness_boost());
    let dist = compute_distance_row(reflection_distance());
    for tier in ACTIVE_TIERS {
        let row = base + TABLE_RVA + tier * TIER_STRIDE;
        for (i, val) in rough.into_iter().enumerate() {
            // SAFETY: verified 4-byte-aligned `.data` f32 slot inside `RT_REFL_TABLE`; atomic store prevents torn reads.
            unsafe { AtomicU32::from_ptr((row + OFF_ROUGHNESS + i * 4) as *mut u32) }.store(val.to_bits(), Release);
        }
        for (i, val) in dist.into_iter().enumerate() {
            // SAFETY: verified 4-byte-aligned `.data` f32 slot inside `RT_REFL_TABLE`; atomic store prevents torn reads.
            unsafe { AtomicU32::from_ptr((row + OFF_DISTANCE + i * 4) as *mut u32) }.store(val.to_bits(), Release);
        }
    }
}

/// Sets live RT reflection max ray / cull distance in meters (`50.0..=150.0`; `50.0` restores exact stock bytes).
pub fn set_reflection_distance(meters: f32) {
    let clamped = if meters.is_finite() { meters.clamp(MIN_DISTANCE, MAX_DISTANCE) } else { STOCK_DISTANCE };
    DISTANCE.store(clamped.to_bits(), Release);
    DIST_EXPLICIT.store(true, Release);
    apply_live();
}

/// Current active RT reflection ray distance (`50.0..=150.0` m).
pub fn reflection_distance() -> f32 {
    f32::from_bits(DISTANCE.load(Acquire))
}

/// Sets live RT reflection roughness cutoff boost (`0.0..=0.50`; `0.0` restores exact stock `[0.3, 0.4, 0.3, 0.3]`).
pub fn set_roughness_boost(boost: f32) {
    let clamped = if boost.is_finite() { boost.clamp(MIN_ROUGHNESS_BOOST, MAX_ROUGHNESS_BOOST) } else { STOCK_ROUGHNESS_BOOST };
    ROUGHNESS_BOOST.store(clamped.to_bits(), Release);
    ROUGH_EXPLICIT.store(true, Release);
    apply_live();
}

/// Current active RT reflection roughness cutoff boost (`0.0..=0.50`).
pub fn roughness_boost() -> f32 {
    f32::from_bits(ROUGHNESS_BOOST.load(Acquire))
}

/// Whether `RT_REFL_TABLE` passed retail byte verification and is live-writable.
pub fn available() -> bool {
    AVAILABLE.load(Acquire)
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) {
    if let Some(env_dist) = std::env::var("DARNER_RT_REFLECTION_DISTANCE").ok().as_deref().and_then(parse_distance) {
        DISTANCE.store(env_dist.to_bits(), Release);
    } else if !DIST_EXPLICIT.load(Acquire) {
        let initial = crate::settings::wanted(Target::RtReflectionDistance)
            .map(|v| (v as f32).clamp(MIN_DISTANCE, MAX_DISTANCE))
            .unwrap_or(STOCK_DISTANCE);
        DISTANCE.store(initial.to_bits(), Release);
    }
    if let Some(env_rough) = std::env::var("DARNER_RT_ROUGHNESS_BOOST").ok().as_deref().and_then(parse_roughness_boost) {
        ROUGHNESS_BOOST.store(env_rough.to_bits(), Release);
    } else if !ROUGH_EXPLICIT.load(Acquire) {
        let initial = crate::settings::wanted(Target::RtReflectionRoughness)
            .map(|v| (v as f32).clamp(MIN_ROUGHNESS_BOOST, MAX_ROUGHNESS_BOOST))
            .unwrap_or(STOCK_ROUGHNESS_BOOST);
        ROUGHNESS_BOOST.store(initial.to_bits(), Release);
    }

    // SAFETY: mapped retail image by contract.
    let slice = |rva: usize, len: usize| unsafe { std::slice::from_raw_parts((base + rva) as *const u8, len) };
    if slice(GETTER_RVA, GETTER_BYTES.len()) != GETTER_BYTES {
        tracing::warn!("rt_ultra: getter mismatch at +{GETTER_RVA:#x}; keeping stock RT reflection table");
        return;
    }
    let want_rough = stock_roughness_bytes();
    let want_dist = stock_distance_bytes();
    for tier in ACTIVE_TIERS {
        let row = TABLE_RVA + tier * TIER_STRIDE;
        if slice(row + OFF_ROUGHNESS, want_rough.len()) != want_rough {
            tracing::warn!("rt_ultra: roughness mismatch at +{:#x}; keeping stock RT reflection table", row + OFF_ROUGHNESS);
            return;
        }
        if slice(row + OFF_DISTANCE, want_dist.len()) != want_dist {
            tracing::warn!("rt_ultra: ray-distance mismatch at +{:#x}; keeping stock RT reflection table", row + OFF_DISTANCE);
            return;
        }
    }
    BASE.store(base, Release);
    AVAILABLE.store(true, Release);
    apply_live();
    tracing::info!(
        "rt_ultra: RT_REFL_TABLE +{TABLE_RVA:#x} verified (distance={:.0} m, roughness_boost=+{:.2}; DARNER_RT_REFLECTION_DISTANCE / DARNER_RT_ROUGHNESS_BOOST)",
        reflection_distance(),
        roughness_boost(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn getter_rip_disp_targets_exact_rt_refl_table() {
        // `48 8d 05 34 b9 6f 01` starts at byte 21 of `GETTER_BYTES` (length 7).
        let disp = i32::from_le_bytes(GETTER_BYTES[24..28].try_into().unwrap());
        let next_rip = (GETTER_RVA + 28) as isize;
        assert_eq!((next_rip + disp as isize) as usize, TABLE_RVA);
    }

    #[test]
    fn parsers_and_math_clamp_safely() {
        assert_eq!(parse_distance("stock"), Some(50.0));
        assert_eq!(parse_distance("75m"), Some(75.0));
        assert_eq!(parse_distance("150"), Some(150.0));
        assert_eq!(parse_distance("999"), Some(MAX_DISTANCE));
        assert_eq!(parse_distance("10"), Some(MIN_DISTANCE));
        assert_eq!(parse_distance(""), None);

        assert_eq!(parse_roughness_boost("stock"), Some(0.0));
        assert_eq!(parse_roughness_boost("+0.15"), Some(0.15));
        assert_eq!(parse_roughness_boost("0.30"), Some(0.30));
        assert_eq!(parse_roughness_boost("max"), Some(0.50));
        assert_eq!(parse_roughness_boost("2.0"), Some(MAX_ROUGHNESS_BOOST));
        assert_eq!(parse_roughness_boost("-1.0"), Some(MIN_ROUGHNESS_BOOST));

        assert_eq!(compute_roughness_row(0.0), [0.3, 0.4, 0.3, 0.3]);
        assert_eq!(compute_roughness_row(0.50), [0.8, 0.9, 0.8, 0.8]);
        assert_eq!(compute_distance_row(100.0), [100.0, 100.0, 100.0]);
    }

    #[test]
    fn install_verifies_patches_live_and_restores_exact_stock_bytes() {
        let size = TABLE_RVA + 4 * TIER_STRIDE;
        let mut image = vec![0u8; size];
        image[GETTER_RVA..][..GETTER_BYTES.len()].copy_from_slice(GETTER_BYTES);
        let want_rough = stock_roughness_bytes();
        let want_dist = stock_distance_bytes();
        for tier in ACTIVE_TIERS {
            let row = TABLE_RVA + tier * TIER_STRIDE;
            image[row + OFF_ROUGHNESS..][..16].copy_from_slice(&want_rough);
            image[row + OFF_DISTANCE..][..12].copy_from_slice(&want_dist);
        }
        let stock_snapshot = image.clone();

        // Reset globals and install against synthetic image.
        set_reflection_distance(STOCK_DISTANCE);
        set_roughness_boost(STOCK_ROUGHNESS_BOOST);
        // SAFETY: synthetic image owns all bytes through `size`.
        unsafe { install(image.as_mut_ptr() as usize) };
        assert!(available());
        assert_eq!(image, stock_snapshot, "stock defaults must leave table bytes untouched");

        // Boost live and verify all 3 active tiers (Med/High/Ultra) update cleanly.
        set_reflection_distance(125.0);
        set_roughness_boost(0.30);
        for tier in ACTIVE_TIERS {
            let row = TABLE_RVA + tier * TIER_STRIDE;
            let r: Vec<f32> = image[row + OFF_ROUGHNESS..][..16].chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect();
            let d: Vec<f32> = image[row + OFF_DISTANCE..][..12].chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect();
            assert!((r[0] - 0.6).abs() < 1e-6 && (r[1] - 0.7).abs() < 1e-6 && (r[2] - 0.6).abs() < 1e-6 && (r[3] - 0.6).abs() < 1e-6);
            assert_eq!(d, vec![125.0, 125.0, 125.0]);
        }

        // Restore to stock and verify byte-exact equality with original snapshot!
        set_reflection_distance(STOCK_DISTANCE);
        set_roughness_boost(STOCK_ROUGHNESS_BOOST);
        assert_eq!(image, stock_snapshot, "restoring stock must be 100% byte-exact");

        // Detach synthetic pointer so later tests cannot dangle.
        AVAILABLE.store(false, Release);
        BASE.store(0, Release);
    }
}
