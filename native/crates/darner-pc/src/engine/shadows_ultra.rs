//! Beyond-Series-X sun shadow cascade resolution (`ComputeCascadeShadowMapSize` `+0x1CE_8BB0`, build 1.0.2.1).
//!
//! Retail `game_scarlett_master.exe` computes cascade shadow atlas dimensions via `+0x1CE_8BB0`:
//! `extern "win64" fn(out_size: *mut [u32; 2], quality: u32, clamp_1024: u32, secondary_half: u8, out_levels: *mut u32)`
//! indexing `.rdata +0x63DEFF8 = [1536, 1280, 2048, 4096]` and returning `width = w`, `height = w * 4` (4 stacked cascades).
//! Both reciprocal texel-size (`+0x5A4_0F50`) and scale (`+0x5AD_09F0`) automatically adapt to the returned width.
//!
//! Default is `0` (`stock`, i.e. 2048×8192 on High) with zero extra VRAM/GPU cost until the user chooses `3072`
//! (3072×12288, 2.25× pixels) or `4096` (4096×16384, exact D3D12 16K texture limit) at startup via F1 or
//! `DARNER_SHADOW_CASCADE_RES=2048|3072|4096`.
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::*};

use darner_game::settings::Target;

/// `0` means leave the engine's stock cascade table untouched (`2048` on High).
pub const STOCK: u32 = 0;
pub const RES_3072: u32 = 3072;
pub const RES_4096: u32 = 4096;

/// `ComputeCascadeShadowMapSize` RVA.
const COMPUTE_SIZE_RVA: usize = 0x01CE_8BB0;
/// `push rsi; push rdi; push rbx; sub rsp, 0x20; mov esi, 0x400` (12 bytes, 0 RIP-relative operands).
const COMPUTE_SIZE_ENTRY: &[u8] = &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20, 0xBE, 0x00, 0x04, 0x00, 0x00];

/// `.rdata +0x63DEFF8 = [1536, 1280, 2048, 4096]`.
const TABLE_RVA: usize = 0x063D_EFF8;
const TABLE_BYTES: &[u8] = &[0x00, 0x06, 0x00, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00];

/// Retail helper `+0x328_F680` computing shadow filter levels from cascade width (`min(7, ceil(log2(w / 8) - log2(6)))`).
const LEVELS_HELPER_RVA: usize = 0x0328_F680;
const LEVELS_HELPER_HEAD: &[u8] = &[0x48, 0x83, 0xEC, 0x38, 0xC5, 0xF8, 0x29, 0x74, 0x24, 0x20, 0xC1, 0xF9, 0x03];

static OVERRIDE_RES: AtomicU32 = AtomicU32::new(STOCK);
static EXPLICIT: AtomicBool = AtomicBool::new(false);
static AVAILABLE: AtomicBool = AtomicBool::new(false);
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static FN_LEVELS: AtomicUsize = AtomicUsize::new(0);

/// Parses `DARNER_SHADOW_CASCADE_RES` (`"stock"`/`"2048"`/`"0"` -> `0`, `"3072"` -> `3072`, `"4096"` -> `4096`).
pub fn parse_resolution(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    match lower.as_str() {
        "0" | "off" | "stock" | "default" | "2048" => Some(STOCK),
        "3072" => Some(RES_3072),
        "4096" => Some(RES_4096),
        _ => None,
    }
}

/// Normalizes a numeric setting value (`2048` or `<= 0` -> `0` stock; `3072` -> `3072`; `>= 4096` -> `4096`).
pub fn normalize_resolution(val: u32) -> u32 {
    match val {
        0 | 2048 => STOCK,
        3072 => RES_3072,
        4096 => RES_4096,
        v if v > 3500 => RES_4096,
        v if v > 2500 => RES_3072,
        _ => STOCK,
    }
}

/// Configures cascade shadow resolution (`0` / `2048` = stock, `3072` = 3072×12288, `4096` = 4096×16384).
/// Applied at startup / graphics reset when shadow maps are allocated.
pub fn set_cascade_resolution(res: u32) {
    OVERRIDE_RES.store(normalize_resolution(res), Release);
    EXPLICIT.store(true, Release);
}

/// Active override width (`0` = stock, `3072`, or `4096`).
pub fn cascade_resolution() -> u32 {
    OVERRIDE_RES.load(Acquire)
}

/// Whether the `+0x1CE_8BB0` detour is installed.
pub fn available() -> bool {
    AVAILABLE.load(Acquire)
}

/// Mirrors the engine's `r9b == 1` secondary halving and `r8d != 0` `1024`-pixel floor cleanly.
#[inline]
pub(crate) fn effective_width(base_width: u32, clamp_1024: bool, secondary_half: bool) -> u32 {
    let mut w = base_width;
    if secondary_half {
        w >>= 1;
        if clamp_1024 && w < 1024 {
            w = 1024;
        }
    }
    w
}

/// Exact pure-Rust mirror of `+0x328_F680` (`min(7, ceil(log2((w >> 3) as f64) - log2(6.0)))`), used as fallback/test oracle.
#[inline]
fn levels_for_width(w: u32) -> u32 {
    let shifted = (w >> 3).max(1) as f64;
    let v = (shifted.log2() - 6.0f64.log2()).ceil() as i32;
    v.clamp(1, 7) as u32
}

extern "win64" fn compute_cascade_shadow_map_size(out_size: *mut [u32; 2], quality: u32, clamp_1024: u32, secondary_half: u8, out_levels: *mut u32) {
    // SAFETY: verified retail 5-arg Win64 trampoline.
    let orig = unsafe { std::mem::transmute::<usize, extern "win64" fn(*mut [u32; 2], u32, u32, u8, *mut u32)>(ORIGINAL.load(Acquire)) };
    orig(out_size, quality, clamp_1024, secondary_half, out_levels);

    let custom = OVERRIDE_RES.load(Acquire);
    if custom == STOCK || out_size.is_null() {
        return;
    }
    let w = effective_width(custom, clamp_1024 != 0, secondary_half != 0);
    // SAFETY: `out_size` is the caller's `[u32; 2]` buffer (checked non-null above; just written by `orig`).
    unsafe {
        (*out_size)[0] = w;
        (*out_size)[1] = w.saturating_mul(4);
    }
    if !out_levels.is_null() {
        let levels = if quality >= 2 && secondary_half == 0 {
            7
        } else {
            let helper = FN_LEVELS.load(Acquire);
            if helper != 0 {
                // SAFETY: verified retail `fn(u32) -> u32` at `+0x328_F680`.
                unsafe { std::mem::transmute::<usize, extern "win64" fn(u32) -> u32>(helper)(w) }
            } else {
                levels_for_width(w)
            }
        };
        // SAFETY: `out_levels` is non-null (just written by `orig`).
        unsafe { out_levels.write(levels) };
    }
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) {
    if let Some(env_res) = std::env::var("DARNER_SHADOW_CASCADE_RES").ok().as_deref().and_then(parse_resolution) {
        OVERRIDE_RES.store(env_res, Release);
    } else if !EXPLICIT.load(Acquire) {
        let initial = crate::settings::wanted(Target::ShadowCascadeRes)
            .map(|v| normalize_resolution(v.round().max(0.0) as u32))
            .unwrap_or(STOCK);
        OVERRIDE_RES.store(initial, Release);
    }

    // SAFETY: mapped retail image by contract.
    let slice = |rva: usize, len: usize| unsafe { std::slice::from_raw_parts((base + rva) as *const u8, len) };
    if slice(COMPUTE_SIZE_RVA, COMPUTE_SIZE_ENTRY.len()) != COMPUTE_SIZE_ENTRY {
        tracing::warn!("shadows_ultra: prologue mismatch at +{COMPUTE_SIZE_RVA:#x}; keeping stock cascade shadows");
        return;
    }
    if slice(TABLE_RVA, TABLE_BYTES.len()) != TABLE_BYTES {
        tracing::warn!("shadows_ultra: cascade table mismatch at +{TABLE_RVA:#x}; keeping stock cascade shadows");
        return;
    }
    if slice(LEVELS_HELPER_RVA, LEVELS_HELPER_HEAD.len()) == LEVELS_HELPER_HEAD {
        FN_LEVELS.store(base + LEVELS_HELPER_RVA, Release);
    }

    // SAFETY: 12-byte prologue verified above, 0 RIP-relative operands, no title thread running yet.
    match unsafe {
        darner_loader::detour(
            base + COMPUTE_SIZE_RVA,
            COMPUTE_SIZE_ENTRY,
            &[],
            compute_cascade_shadow_map_size as *const () as usize,
            &ORIGINAL,
        )
    } {
        Ok(()) => {
            AVAILABLE.store(true, Release);
            let res = cascade_resolution();
            if res == STOCK {
                tracing::info!("shadows_ultra: hook active at +{COMPUTE_SIZE_RVA:#x} (stock 2048; DARNER_SHADOW_CASCADE_RES=3072|4096)");
            } else {
                tracing::info!("shadows_ultra: cascade shadow atlas set to {res}x{} via +{COMPUTE_SIZE_RVA:#x}", res * 4);
            }
        }
        Err(e) => tracing::warn!("shadows_ultra: detour at +{COMPUTE_SIZE_RVA:#x} failed: {e}; keeping stock cascade shadows"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parser_and_secondary_halving_respect_d3d12_16k_limit() {
        assert_eq!(parse_resolution("stock"), Some(STOCK));
        assert_eq!(parse_resolution("2048"), Some(STOCK));
        assert_eq!(parse_resolution("3072"), Some(RES_3072));
        assert_eq!(parse_resolution("4096"), Some(RES_4096));
        assert_eq!(parse_resolution("8192"), None);
        assert_eq!(parse_resolution(""), None);

        // Primary cascades: exact 3072x12288 and 4096x16384 (<= D3D12 16384 max).
        assert_eq!(effective_width(3072, false, false), 3072);
        assert_eq!(effective_width(4096, false, false), 4096);
        assert!(effective_width(4096, false, false) * 4 <= 16_384);

        // Secondary halving (`r9b == 1`) with and without 1024 clamp.
        assert_eq!(effective_width(3072, true, true), 1536);
        assert_eq!(effective_width(4096, true, true), 2048);
        assert_eq!(effective_width(1536, true, true), 1024);
        assert_eq!(effective_width(1536, false, true), 768);

        // Levels formula matches retail +0x328_F680 across all cascade widths.
        assert_eq!(levels_for_width(1024), 5);
        assert_eq!(levels_for_width(1536), 5);
        assert_eq!(levels_for_width(2048), 6);
        assert_eq!(levels_for_width(3072), 6);
        assert_eq!(levels_for_width(4096), 7);
    }

    #[test]
    fn setter_normalizes_and_restores_stock() {
        set_cascade_resolution(3072);
        assert_eq!(cascade_resolution(), RES_3072);
        set_cascade_resolution(4096);
        assert_eq!(cascade_resolution(), RES_4096);
        set_cascade_resolution(2048);
        assert_eq!(cascade_resolution(), STOCK);
    }
}
