//! Beyond-Series-X Post-FX image purity controls: engine sharpen & HDR bloom intensity (build 1.0.2.1).
//!
//! 1. **Engine Post-FX Sharpen (`+0x290_63A0`):**
//!    Retail `game_scarlett_master.exe` computes the built-in post-FX sharpen strength on every frame via:
//!    `final_sharpen = (u8[+0xAB4_680C] != 0 ? f32[+0xAB4_6810] : 0.0) + f32[+0xAB4_6804] * f32[+0xAB4_6808]`
//!    and writes it to the GPU CB at `[rsp+0x38]`. Detouring `+0x290_63A0` (verified 9-byte prologue, zero RIP-rel,
//!    exact 1-arg Win64 ABI `fn(ctx: usize)`) temporarily scales `[+0xAB4_6808]` and `[+0xAB4_6810]` by `postfx_sharpen`
//!    (`0.0..=2.0`, default `1.0` stock) for the duration of the call and restores exact original bit-patterns on return.
//!    Setting `0.0` eliminates double-sharpening ringing cleanly when pairing FSR 3.1.6 / RCAS or native AA.
//!
//! 2. **HDR Bloom Pyramid Intensity (`+0x28E_27C0`):**
//!    Disassembly of `+0x28E_3CA0` (`BLOOM_COMBINE`) proved that the 8 mip weights `[+0x765_A554..+0x765_A570]` are
//!    normalized by `1.0 / sum(w0..w7)` (`vhaddps` + `vdivss`), so scaling mip weights uniformly cancels out completely.
//!    Instead, `BLOOM_BRIGHTPASS` (`+0x28E_27C0`, verified 16-byte prologue, zero RIP-rel, exact 2-arg Win64 ABI
//!    `fn(ctx: usize, only_mip0: u8)`) is called twice per frame:
//!    - Early (`+0x17BF1FA`, `only_mip0 = 1`): builds `mip 0` for exposure/luminance — passed through **untouched**.
//!    - Bloom pyramid (`+0x17BF400`, `only_mip0 = 0`): builds `mip 0` from HDR scene multiplied by `color0.rgb`
//!      (`[+0x765_A580..+0x765_A58C]`, default `(1.0, 1.0, 1.0)`), then cascades `mip 0 -> mip 1 -> ... -> mip 7`
//!      using `color1..color7`. Temporarily scaling ONLY `color0.rgb` by `bloom_intensity` (`0.0..=1.5`, default `1.0`)
//!      when `only_mip0 == 0` scales all 8 bloom octaves strictly linearly by `k^1` (preserving exact artistic halo
//!      falloff and leaving auto-exposure 100% untouched) and restores exact original bits immediately on return.
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::*};

use darner_game::settings::Target;

pub const STOCK_SHARPEN: f32 = 1.0;
pub const MIN_SHARPEN: f32 = 0.0;
pub const MAX_SHARPEN: f32 = 2.0;

pub const STOCK_BLOOM: f32 = 1.0;
pub const MIN_BLOOM: f32 = 0.0;
pub const MAX_BLOOM: f32 = 1.5;

/// `postfx_sharpen_apply(ctx: usize)` RVA.
const SHARPEN_RVA: usize = 0x0290_63A0;
/// `push r14; push rsi; push rdi; push rbx; sub rsp, 0x48` (9 bytes, 0 RIP-rel).
const SHARPEN_ENTRY: &[u8] = &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x48];
/// `vmovss xmm0, [rip+0x08240426]` -> `+0xAB4_6804`.
const SHARPEN_BASE_OFF: usize = 0x36;
const SHARPEN_BASE_BYTES: &[u8] = &[0xC5, 0xFA, 0x10, 0x05, 0x26, 0x04, 0x24, 0x08];
/// `vmovss xmm1, [rip+0x08240418]` -> `+0xAB4_6810`.
const SHARPEN_EXTRA_LOAD_OFF: usize = 0x50;
const SHARPEN_EXTRA_LOAD_BYTES: &[u8] = &[0xC5, 0xFA, 0x10, 0x0D, 0x18, 0x04, 0x24, 0x08];
/// `vfmadd231ss xmm1, xmm0, [rip+0x08240407]` -> `+0xAB4_6808`.
const SHARPEN_FMA_OFF: usize = 0x58;
const SHARPEN_FMA_BYTES: &[u8] = &[0xC4, 0xE2, 0x79, 0xB9, 0x0D, 0x07, 0x04, 0x24, 0x08];
const SHARPEN_MULT_RVA: usize = 0x0AB4_6808;
const SHARPEN_EXTRA_RVA: usize = 0x0AB4_6810;

/// `BLOOM_BRIGHTPASS(ctx: usize, only_mip0: u8)` RVA.
const BLOOM_RVA: usize = 0x028E_27C0;
/// `push r15; push r14; push r12; push rsi; push rdi; push rbx; sub rsp, 0x158` (16 bytes, 0 RIP-rel).
const BLOOM_ENTRY: &[u8] = &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48, 0x81, 0xEC, 0x58, 0x01, 0x00, 0x00];
/// `vmovaps xmm0, xmmword ptr [rip+0x04d77da8]` -> `+0x765_A580` (`color0.rgb`).
const BLOOM_COLOR0_LOAD_OFF: usize = 0x10;
const BLOOM_COLOR0_LOAD_BYTES: &[u8] = &[0xC5, 0xF8, 0x28, 0x05, 0xA8, 0x7D, 0xD7, 0x04];
const BLOOM_COLOR0_RVA: usize = 0x0765_A580;

static BASE: AtomicUsize = AtomicUsize::new(0);
static SHARPEN_SCALE: AtomicU32 = AtomicU32::new(STOCK_SHARPEN.to_bits());
static SHARPEN_EXPLICIT: AtomicBool = AtomicBool::new(false);
static SHARPEN_AVAILABLE: AtomicBool = AtomicBool::new(false);
static SHARPEN_ORIG: AtomicUsize = AtomicUsize::new(0);

static BLOOM_SCALE: AtomicU32 = AtomicU32::new(STOCK_BLOOM.to_bits());
static BLOOM_EXPLICIT: AtomicBool = AtomicBool::new(false);
static BLOOM_AVAILABLE: AtomicBool = AtomicBool::new(false);
static BLOOM_ORIG: AtomicUsize = AtomicUsize::new(0);

fn parse_unit_scale(raw: &str, stock: f32, min: f32, max: f32) -> Option<f32> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(lower.as_str(), "off" | "none" | "false" | "no") {
        return Some(min);
    }
    if matches!(lower.as_str(), "stock" | "default" | "on") {
        return Some(stock);
    }
    let val = match lower.strip_suffix('%') {
        Some(pct) => pct.trim().parse::<f32>().ok()? / 100.0,
        None => lower.strip_suffix('x').unwrap_or(&lower).trim().parse::<f32>().ok()?,
    };
    val.is_finite().then(|| val.clamp(min, max))
}

/// Parses `DARNER_POSTFX_SHARPEN` (`"0%"`/`"off"` -> `0.0`, `"50%"`/`"0.5"` -> `0.5`, `"100%"`/`"stock"` -> `1.0`, `"200%"` -> `2.0`).
pub fn parse_sharpen(raw: &str) -> Option<f32> {
    parse_unit_scale(raw, STOCK_SHARPEN, MIN_SHARPEN, MAX_SHARPEN)
}

/// Parses `DARNER_BLOOM_INTENSITY` (`"0%"`/`"off"` -> `0.0`, `"50%"`/`"0.5"` -> `0.5`, `"100%"`/`"stock"` -> `1.0`, `"150%"` -> `1.5`).
pub fn parse_bloom(raw: &str) -> Option<f32> {
    parse_unit_scale(raw, STOCK_BLOOM, MIN_BLOOM, MAX_BLOOM)
}

/// Sets live engine post-FX sharpen multiplier (`0.0..=2.0`; `1.0` = stock, `0.0` = off).
pub fn set_postfx_sharpen(scale: f32) {
    let clamped = if scale.is_finite() { scale.clamp(MIN_SHARPEN, MAX_SHARPEN) } else { STOCK_SHARPEN };
    SHARPEN_SCALE.store(clamped.to_bits(), Release);
    SHARPEN_EXPLICIT.store(true, Release);
}

/// Current active engine post-FX sharpen multiplier (`0.0..=2.0`).
pub fn postfx_sharpen() -> f32 {
    f32::from_bits(SHARPEN_SCALE.load(Acquire))
}

/// Whether the `+0x290_63A0` post-FX sharpen detour is installed.
pub fn sharpen_available() -> bool {
    SHARPEN_AVAILABLE.load(Acquire)
}

/// Sets live HDR bloom pyramid intensity multiplier (`0.0..=1.5`; `1.0` = stock, `0.0` = off).
pub fn set_bloom_intensity(scale: f32) {
    let clamped = if scale.is_finite() { scale.clamp(MIN_BLOOM, MAX_BLOOM) } else { STOCK_BLOOM };
    BLOOM_SCALE.store(clamped.to_bits(), Release);
    BLOOM_EXPLICIT.store(true, Release);
}

/// Current active HDR bloom pyramid intensity multiplier (`0.0..=1.5`).
pub fn bloom_intensity() -> f32 {
    f32::from_bits(BLOOM_SCALE.load(Acquire))
}

/// Whether the `+0x28E_27C0` HDR bloom pyramid detour is installed.
pub fn bloom_available() -> bool {
    BLOOM_AVAILABLE.load(Acquire)
}

#[inline]
unsafe fn read_bits(addr: usize) -> u32 {
    // SAFETY: caller guarantees aligned valid `.data` f32 address.
    unsafe { AtomicU32::from_ptr(addr as *mut u32) }.load(Acquire)
}

#[inline]
unsafe fn write_bits(addr: usize, bits: u32) {
    // SAFETY: caller guarantees aligned valid `.data` f32 address.
    unsafe { AtomicU32::from_ptr(addr as *mut u32) }.store(bits, Release);
}

#[inline]
fn scale_f32_bits(bits: u32, factor: f32) -> u32 {
    let v = f32::from_bits(bits);
    if v.is_finite() { (v * factor).to_bits() } else { bits }
}

extern "win64" fn postfx_sharpen_hook(ctx: usize) {
    // SAFETY: verified retail 1-arg Win64 trampoline at `+0x290_63A0`.
    let orig = unsafe { std::mem::transmute::<usize, extern "win64" fn(usize)>(SHARPEN_ORIG.load(Acquire)) };
    let scale = postfx_sharpen();
    let base = BASE.load(Acquire);
    if base == 0 || (scale - STOCK_SHARPEN).abs() < 1e-6 {
        orig(ctx);
        return;
    }
    let mult_addr = base + SHARPEN_MULT_RVA;
    let extra_addr = base + SHARPEN_EXTRA_RVA;
    // SAFETY: verified writable `.data` f32 slots on the single post-FX render thread; exact bits restored on return.
    unsafe {
        let saved_mult = read_bits(mult_addr);
        let saved_extra = read_bits(extra_addr);
        write_bits(mult_addr, scale_f32_bits(saved_mult, scale));
        write_bits(extra_addr, scale_f32_bits(saved_extra, scale));
        orig(ctx);
        write_bits(mult_addr, saved_mult);
        write_bits(extra_addr, saved_extra);
    }
}

extern "win64" fn bloom_brightpass_hook(ctx: usize, only_mip0: u8) {
    // SAFETY: verified retail 2-arg Win64 trampoline at `+0x28E_27C0`.
    let orig = unsafe { std::mem::transmute::<usize, extern "win64" fn(usize, u8)>(BLOOM_ORIG.load(Acquire)) };
    // Never alter the early `only_mip0 == 1` pass (`+0x17BF1FA`) so auto-exposure / luminance stays 100% stock.
    let scale = bloom_intensity();
    let base = BASE.load(Acquire);
    if only_mip0 != 0 || base == 0 || (scale - STOCK_BLOOM).abs() < 1e-6 {
        orig(ctx, only_mip0);
        return;
    }
    let color0 = base + BLOOM_COLOR0_RVA;
    // SAFETY: verified writable `.data` float3 (`+0x765_A580..+0x765_A58C`) on the single post-FX render thread.
    unsafe {
        let saved = [read_bits(color0), read_bits(color0 + 4), read_bits(color0 + 8)];
        for (i, bits) in saved.into_iter().enumerate() {
            write_bits(color0 + i * 4, scale_f32_bits(bits, scale));
        }
        orig(ctx, only_mip0);
        for (i, bits) in saved.into_iter().enumerate() {
            write_bits(color0 + i * 4, bits);
        }
    }
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) {
    if let Some(env_val) = std::env::var("DARNER_POSTFX_SHARPEN").ok().as_deref().and_then(parse_sharpen) {
        SHARPEN_SCALE.store(env_val.to_bits(), Release);
    } else if !SHARPEN_EXPLICIT.load(Acquire) {
        let initial = crate::settings::wanted(Target::PostfxSharpen)
            .map(|v| (v as f32).clamp(MIN_SHARPEN, MAX_SHARPEN))
            .unwrap_or(STOCK_SHARPEN);
        SHARPEN_SCALE.store(initial.to_bits(), Release);
    }

    if let Some(env_val) = std::env::var("DARNER_BLOOM_INTENSITY").ok().as_deref().and_then(parse_bloom) {
        BLOOM_SCALE.store(env_val.to_bits(), Release);
    } else if !BLOOM_EXPLICIT.load(Acquire) {
        let initial = crate::settings::wanted(Target::BloomIntensity)
            .map(|v| (v as f32).clamp(MIN_BLOOM, MAX_BLOOM))
            .unwrap_or(STOCK_BLOOM);
        BLOOM_SCALE.store(initial.to_bits(), Release);
    }

    BASE.store(base, Release);
    // SAFETY: mapped retail image by contract.
    let slice = |rva: usize, len: usize| unsafe { std::slice::from_raw_parts((base + rva) as *const u8, len) };

    // 1. Engine post-FX sharpen detour (+0x290_63A0)
    if slice(SHARPEN_RVA, SHARPEN_ENTRY.len()) != SHARPEN_ENTRY
        || slice(SHARPEN_RVA + SHARPEN_BASE_OFF, SHARPEN_BASE_BYTES.len()) != SHARPEN_BASE_BYTES
        || slice(SHARPEN_RVA + SHARPEN_EXTRA_LOAD_OFF, SHARPEN_EXTRA_LOAD_BYTES.len()) != SHARPEN_EXTRA_LOAD_BYTES
        || slice(SHARPEN_RVA + SHARPEN_FMA_OFF, SHARPEN_FMA_BYTES.len()) != SHARPEN_FMA_BYTES
    {
        tracing::warn!("postfx_purity: sharpen signature mismatch at +{SHARPEN_RVA:#x}; keeping stock engine sharpen");
    } else {
        // SAFETY: 9-byte prologue verified above, 0 RIP-rel operands, no title thread running yet.
        match unsafe {
            darner_loader::detour(base + SHARPEN_RVA, SHARPEN_ENTRY, &[], postfx_sharpen_hook as *const () as usize, &SHARPEN_ORIG)
        } {
            Ok(()) => {
                SHARPEN_AVAILABLE.store(true, Release);
                tracing::info!(
                    "postfx_purity: engine sharpen hook active at +{SHARPEN_RVA:#x} (scale={:.0}%; DARNER_POSTFX_SHARPEN)",
                    postfx_sharpen() * 100.0
                );
            }
            Err(e) => tracing::warn!("postfx_purity: sharpen detour at +{SHARPEN_RVA:#x} failed: {e}"),
        }
    }

    // 2. HDR bloom pyramid intensity detour (+0x28E_27C0)
    if slice(BLOOM_RVA, BLOOM_ENTRY.len()) != BLOOM_ENTRY
        || slice(BLOOM_RVA + BLOOM_COLOR0_LOAD_OFF, BLOOM_COLOR0_LOAD_BYTES.len()) != BLOOM_COLOR0_LOAD_BYTES
    {
        tracing::warn!("postfx_purity: bloom brightpass signature mismatch at +{BLOOM_RVA:#x}; keeping stock bloom");
    } else {
        // SAFETY: 16-byte prologue verified above, 0 RIP-rel operands, no title thread running yet.
        match unsafe {
            darner_loader::detour(base + BLOOM_RVA, BLOOM_ENTRY, &[], bloom_brightpass_hook as *const () as usize, &BLOOM_ORIG)
        } {
            Ok(()) => {
                BLOOM_AVAILABLE.store(true, Release);
                tracing::info!(
                    "postfx_purity: HDR bloom pyramid hook active at +{BLOOM_RVA:#x} (intensity={:.0}%; DARNER_BLOOM_INTENSITY)",
                    bloom_intensity() * 100.0
                );
            }
            Err(e) => tracing::warn!("postfx_purity: bloom detour at +{BLOOM_RVA:#x} failed: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    static LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn rip_displacements_resolve_to_exact_retail_globals() {
        let target = |site: usize, bytes: &[u8]| -> usize {
            let disp = i32::from_le_bytes(bytes[bytes.len() - 4..].try_into().unwrap());
            ((site + bytes.len()) as isize + disp as isize) as usize
        };
        assert_eq!(target(SHARPEN_RVA + SHARPEN_BASE_OFF, SHARPEN_BASE_BYTES), 0x0AB4_6804);
        assert_eq!(target(SHARPEN_RVA + SHARPEN_EXTRA_LOAD_OFF, SHARPEN_EXTRA_LOAD_BYTES), SHARPEN_EXTRA_RVA);
        assert_eq!(target(SHARPEN_RVA + SHARPEN_FMA_OFF, SHARPEN_FMA_BYTES), SHARPEN_MULT_RVA);
        assert_eq!(target(BLOOM_RVA + BLOOM_COLOR0_LOAD_OFF, BLOOM_COLOR0_LOAD_BYTES), BLOOM_COLOR0_RVA);
    }

    #[test]
    fn parsers_clamp_and_handle_keywords() {
        assert_eq!(parse_sharpen("off"), Some(0.0));
        assert_eq!(parse_sharpen("0%"), Some(0.0));
        assert_eq!(parse_sharpen("50%"), Some(0.5));
        assert_eq!(parse_sharpen("stock"), Some(1.0));
        assert_eq!(parse_sharpen("2.0"), Some(2.0));
        assert_eq!(parse_sharpen("999%"), Some(MAX_SHARPEN));
        assert_eq!(parse_sharpen(""), None);

        assert_eq!(parse_bloom("off"), Some(0.0));
        assert_eq!(parse_bloom("25%"), Some(0.25));
        assert_eq!(parse_bloom("stock"), Some(1.0));
        assert_eq!(parse_bloom("150%"), Some(1.5));
        assert_eq!(parse_bloom("3.0"), Some(MAX_BLOOM));
        assert_eq!(parse_bloom(""), None);
    }

    #[test]
    fn sharpen_and_bloom_hooks_scale_during_call_and_restore_exact_bits() {
        let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut mem = vec![0u8; SHARPEN_EXTRA_RVA + 16];
        let base = mem.as_mut_ptr() as usize;

        // Seed stock floats: sharpen mult = 0.75, extra = 0.25; bloom color0 = [1.0, 0.9, 0.8].
        // SAFETY: synthetic buffer owns all bytes through `SHARPEN_EXTRA_RVA + 16`.
        unsafe {
            write_bits(base + SHARPEN_MULT_RVA, 0.75f32.to_bits());
            write_bits(base + SHARPEN_EXTRA_RVA, 0.25f32.to_bits());
            write_bits(base + BLOOM_COLOR0_RVA, 1.0f32.to_bits());
            write_bits(base + BLOOM_COLOR0_RVA + 4, 0.9f32.to_bits());
            write_bits(base + BLOOM_COLOR0_RVA + 8, 0.8f32.to_bits());
        }

        static OBSERVED_SHARPEN: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];
        static OBSERVED_BLOOM: [AtomicU32; 3] = [AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0)];

        extern "win64" fn fake_sharpen(ctx_base: usize) {
            // SAFETY: synthetic test buffer passed as `ctx`.
            unsafe {
                OBSERVED_SHARPEN[0].store(read_bits(ctx_base + SHARPEN_MULT_RVA), Release);
                OBSERVED_SHARPEN[1].store(read_bits(ctx_base + SHARPEN_EXTRA_RVA), Release);
            }
        }
        extern "win64" fn fake_bloom(ctx_base: usize, _only_mip0: u8) {
            // SAFETY: synthetic test buffer passed as `ctx`.
            unsafe {
                for (i, slot) in OBSERVED_BLOOM.iter().enumerate() {
                    slot.store(read_bits(ctx_base + BLOOM_COLOR0_RVA + i * 4), Release);
                }
            }
        }

        BASE.store(base, Release);
        SHARPEN_ORIG.store(fake_sharpen as *const () as usize, Release);
        BLOOM_ORIG.store(fake_bloom as *const () as usize, Release);

        // Sharpen = 0% -> observed 0.0 / 0.0 during call, exact stock 0.75 / 0.25 restored after!
        set_postfx_sharpen(0.0);
        postfx_sharpen_hook(base);
        assert_eq!(f32::from_bits(OBSERVED_SHARPEN[0].load(Acquire)), 0.0);
        assert_eq!(f32::from_bits(OBSERVED_SHARPEN[1].load(Acquire)), 0.0);
        // SAFETY: synthetic buffer still live.
        unsafe {
            assert_eq!(f32::from_bits(read_bits(base + SHARPEN_MULT_RVA)), 0.75);
            assert_eq!(f32::from_bits(read_bits(base + SHARPEN_EXTRA_RVA)), 0.25);
        }

        // Bloom = 50%: early `only_mip0 = 1` must stay 100% untouched (exposure safety)!
        set_bloom_intensity(0.5);
        bloom_brightpass_hook(base, 1);
        assert_eq!(f32::from_bits(OBSERVED_BLOOM[0].load(Acquire)), 1.0);
        assert_eq!(f32::from_bits(OBSERVED_BLOOM[1].load(Acquire)), 0.9);
        assert_eq!(f32::from_bits(OBSERVED_BLOOM[2].load(Acquire)), 0.8);

        // Bloom = 50%: full pyramid `only_mip0 = 0` scales RGB linearly by 0.5 and restores exact stock bits!
        bloom_brightpass_hook(base, 0);
        assert!((f32::from_bits(OBSERVED_BLOOM[0].load(Acquire)) - 0.5).abs() < 1e-6);
        assert!((f32::from_bits(OBSERVED_BLOOM[1].load(Acquire)) - 0.45).abs() < 1e-6);
        assert!((f32::from_bits(OBSERVED_BLOOM[2].load(Acquire)) - 0.4).abs() < 1e-6);
        // SAFETY: synthetic buffer still live.
        unsafe {
            assert_eq!(read_bits(base + BLOOM_COLOR0_RVA), 1.0f32.to_bits());
            assert_eq!(read_bits(base + BLOOM_COLOR0_RVA + 4), 0.9f32.to_bits());
            assert_eq!(read_bits(base + BLOOM_COLOR0_RVA + 8), 0.8f32.to_bits());
        }

        // Reset statics so synthetic pointer cannot dangle.
        set_postfx_sharpen(STOCK_SHARPEN);
        set_bloom_intensity(STOCK_BLOOM);
        BASE.store(0, Release);
    }
}
