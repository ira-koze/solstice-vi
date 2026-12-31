//! Vehicle detail / LOD distance multiplier (`PR #1222`, build 1.0.2.1).
//!
//! Retail `game_scarlett_master.exe` initializes `g_car_detail_distance` at RVA `+0x908_F6E8` (`1.0` on Series X,
//! `0.8` on Series S from `.rdata +0x616_B8B8` via `+0x1A6_6010 -> +0x581_4450`), and reads it exclusively in
//! `car_detail_scale()` at RVA `+0x4E6_FB30` (called by all 12 vehicle LOD distance evaluation sites across
//! `+0x3D4_3BD0`, `+0x4E6_F7B0`, `+0x4E7_5AC0`, and `+0x551_8790`).
//!
//! Detouring `+0x4E6_FB30` (verified 11-byte prologue + verified `vmovss xmm6, [rip+disp]` targeting `+0x908_F6E8`)
//! multiplies the engine's stock vehicle detail scale live without racing against settings reloads (`+0x581_4450`),
//! eliminating close parked-car LOD pop-in. Default is `1.5x` (`1.0x..=2.5x` safe cap); set
//! `DARNER_CAR_DETAIL_DISTANCE=1.0` (or `off`/`stock`) to revert to stock.
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::*};

/// Stock (unmodified) multiplier.
pub const STOCK: f32 = 1.0;
/// Default PC multiplier (`1.5x` eliminates close parked-car LOD pop-in with negligible cost).
pub const DEFAULT: f32 = 1.5;
pub const MIN: f32 = 1.0;
pub const MAX: f32 = 2.5;

/// Sole retail reader of `g_car_detail_distance` (`+0x908_F6E8`).
const CAR_DETAIL_SCALE_RVA: usize = 0x4E6_FB30;
/// `push rsi; sub rsp, 30h; vmovaps xmmword ptr [rsp+20h], xmm6` (11 bytes, zero RIP-relative operands).
const CAR_DETAIL_SCALE_ENTRY: &[u8] = &[0x56, 0x48, 0x83, 0xEC, 0x30, 0xC5, 0xF8, 0x29, 0x74, 0x24, 0x20];
/// Offset inside `+0x4E6_FB30` of `vmovss xmm6, dword ptr [0x14908F6E8]`.
const GLOBAL_LOAD_OFF: usize = 0x1A;
const GLOBAL_LOAD_BYTES: &[u8] = &[0xC5, 0xFA, 0x10, 0x35, 0x96, 0xFB, 0x21, 0x04];
/// Verified RVA of `g_car_detail_distance` (`0x4E6_FB30 + 0x1A + 8 + 0x0421_FB96`).
pub const GLOBAL_RVA: usize = 0x908_F6E8;

static SCALE: AtomicU32 = AtomicU32::new(DEFAULT.to_bits());
static EXPLICIT: AtomicBool = AtomicBool::new(false);
static AVAILABLE: AtomicBool = AtomicBool::new(false);
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

/// Parses a `DARNER_CAR_DETAIL_DISTANCE` or F1 menu value (`"1.5x"`, `"1.5"`, `"off"`/`"stock"`/`"0"` -> `1.0`, `"default"` -> `1.5`).
pub fn parse_scale(raw: &str) -> Option<f32> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(lower.as_str(), "0" | "off" | "false" | "no" | "stock") {
        return Some(STOCK);
    }
    if lower == "default" {
        return Some(DEFAULT);
    }
    let stripped = lower.strip_suffix('x').unwrap_or(&lower).trim();
    let val = stripped.parse::<f32>().ok()?;
    (val.is_finite() && val > 0.0).then(|| val.clamp(MIN, MAX))
}

fn env_scale(primary: Option<&str>, alias: Option<&str>) -> Option<f32> {
    primary.or(alias).and_then(parse_scale)
}

/// Live multiplier (`None` restores `DEFAULT` `1.5x`; non-finite or `<= 0` restores `STOCK` `1.0x`).
pub fn set(value: Option<f32>) {
    let next = match value {
        Some(v) if v.is_finite() && v > 0.0 => v.clamp(MIN, MAX),
        Some(_) => STOCK,
        None => DEFAULT,
    };
    SCALE.store(next.to_bits(), Release);
    EXPLICIT.store(true, Release);
}

/// Current active multiplier (`1.0..=2.5`).
pub fn scale() -> f32 {
    f32::from_bits(SCALE.load(Acquire))
}

/// Whether the verified `+0x4E6_FB30` hook is installed.
pub fn available() -> bool {
    AVAILABLE.load(Acquire)
}

#[inline]
fn apply(stock: f32, multiplier: f32) -> f32 {
    if multiplier <= STOCK || !stock.is_finite() || stock <= 0.0 {
        stock
    } else {
        stock * multiplier
    }
}

extern "win64" fn car_detail_scale() -> f32 {
    // SAFETY: verified retail zero-arg `fn() -> f32` trampoline.
    let original = unsafe { std::mem::transmute::<usize, extern "win64" fn() -> f32>(ORIGINAL.load(Acquire)) };
    apply(original(), scale())
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) {
    if let Some(env_val) = env_scale(
        std::env::var("DARNER_CAR_DETAIL_DISTANCE").ok().as_deref(),
        std::env::var("LARP_CAR_DETAIL_DISTANCE").ok().as_deref(),
    ) {
        SCALE.store(env_val.to_bits(), Release);
    } else if !EXPLICIT.load(Acquire) {
        SCALE.store(DEFAULT.to_bits(), Release);
    }
    // SAFETY: mapped retail image by contract.
    let code = |rva: usize, len: usize| unsafe { std::slice::from_raw_parts((base + rva) as *const u8, len) };
    if code(CAR_DETAIL_SCALE_RVA, CAR_DETAIL_SCALE_ENTRY.len()) != CAR_DETAIL_SCALE_ENTRY {
        tracing::warn!("car_detail: prologue mismatch at +{CAR_DETAIL_SCALE_RVA:#x}; keeping stock vehicle LOD");
        return;
    }
    if code(CAR_DETAIL_SCALE_RVA + GLOBAL_LOAD_OFF, GLOBAL_LOAD_BYTES.len()) != GLOBAL_LOAD_BYTES {
        tracing::warn!("car_detail: +{GLOBAL_RVA:#x} load mismatch at +{:#x}; keeping stock vehicle LOD", CAR_DETAIL_SCALE_RVA + GLOBAL_LOAD_OFF);
        return;
    }
    // SAFETY: 11-byte prologue verified above, zero RIP-relative operands, no title thread running yet.
    match unsafe {
        darner_loader::detour(
            base + CAR_DETAIL_SCALE_RVA,
            CAR_DETAIL_SCALE_ENTRY,
            &[],
            car_detail_scale as *const () as usize,
            &ORIGINAL,
        )
    } {
        Ok(()) => {
            AVAILABLE.store(true, Release);
            tracing::info!(
                "car_detail: vehicle detail distance scale {:.2}x active via +{CAR_DETAIL_SCALE_RVA:#x} (+{GLOBAL_RVA:#x}; DARNER_CAR_DETAIL_DISTANCE=1.0 for stock)",
                scale()
            );
        }
        Err(e) => tracing::warn!("car_detail: detour at +{CAR_DETAIL_SCALE_RVA:#x} failed: {e}; keeping stock vehicle LOD"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retail_load_instruction_targets_exact_global_rva() {
        let disp = i32::from_le_bytes(GLOBAL_LOAD_BYTES[4..8].try_into().unwrap());
        let next_rip = (CAR_DETAIL_SCALE_RVA + GLOBAL_LOAD_OFF + GLOBAL_LOAD_BYTES.len()) as isize;
        assert_eq!((next_rip + disp as isize) as usize, GLOBAL_RVA);
    }

    #[test]
    fn parse_scale_clamps_safely_and_handles_stock_aliases() {
        assert_eq!(parse_scale(""), None);
        assert_eq!(parse_scale("bad"), None);
        assert_eq!(parse_scale("0"), Some(STOCK));
        assert_eq!(parse_scale("off"), Some(STOCK));
        assert_eq!(parse_scale("stock"), Some(STOCK));
        assert_eq!(parse_scale("default"), Some(DEFAULT));
        assert_eq!(parse_scale("1.0"), Some(1.0));
        assert_eq!(parse_scale("1.5x"), Some(1.5));
        assert_eq!(parse_scale("2.25X"), Some(2.25));
        assert_eq!(parse_scale("99.0"), Some(MAX));
        assert_eq!(parse_scale("0.25"), Some(MIN));
        assert_eq!(env_scale(Some("2.0"), Some("1.0")), Some(2.0));
        assert_eq!(env_scale(None, Some("1.75x")), Some(1.75));
    }

    #[test]
    fn apply_preserves_stock_and_non_finite_values() {
        assert_eq!(apply(1.0, 1.0), 1.0);
        assert_eq!(apply(1.0, 1.5), 1.5);
        assert_eq!(apply(0.8, 2.5), 2.0);
        assert_eq!(apply(0.0, 2.0), 0.0);
        assert_eq!(apply(-1.0, 2.0), -1.0);
        assert!(apply(f32::NAN, 2.0).is_nan());
    }

    #[test]
    fn live_setter_clamps_and_restores_default() {
        set(Some(2.0));
        assert_eq!(scale(), 2.0);
        set(Some(50.0));
        assert_eq!(scale(), MAX);
        set(Some(0.5));
        assert_eq!(scale(), MIN);
        set(Some(0.0));
        assert_eq!(scale(), STOCK);
        set(None);
        assert_eq!(scale(), DEFAULT);
    }
}
