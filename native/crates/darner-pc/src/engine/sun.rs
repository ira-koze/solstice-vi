//! How sharp the edges of the sun's shadows are.
//!
//! The engine softens an edge by the sun's size in the sky times how far what casts the shadow is from the ground: 0.53 degrees under a clear sky, up
//! to 10 under clouds. So the shadow of a tall palm is one smudge beside the sharp one of a bush. It turns the degrees into half an angle with one
//! number, at two places of the sun's shadow set-up; both read a number of ours here, which is as much smaller as the player wants the edges sharper.
//! The engine reads it every frame, so a change shows at once, and a smaller sun is no more work to draw.
//!
//! Default ON at `1.5x` (`USUAL`: crisp definition without `4x` cascade stair-stepping); configure via `DARNER_SUN_SHARPNESS=<1..=20>` (`0`/`off`/`1` leaves stock) or disable via `DARNER_SUN_SHADOW_FIX=0`.
//! (Found by thanontos: CNF Inevitable Build 1.0.17, through Golden Hour by SenorFinn and RYUKI / Macko/hustler-amd Beta 6, all GPL-3.0.)

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering::*};

/// `vmulss xmm0, xmm0, [rip + ..]`: how wide the soft edges of the shadow maps are, and the same size for the rest of the sun's shadows.
const AT: [usize; 2] = [0x0097_FEB0, 0x0097_EB10];
const LENGTH: usize = 8;
/// The engine's own number, among its constants: half a degree as an angle.
const CONSTANT: usize = 0x0615_BE20;
const HALF_A_DEGREE: u32 = 0x3C0E_FA35;
/// What the edges are if the player says nothing: `1.5x` sharper than stock (cleaner penumbra without exaggerating cascade stair-stepping).
pub const USUAL: f32 = 1.5;
/// The engine divides by the width, so it is never nothing.
const MOST: f32 = 20.0;

/// The number the engine is to read.
static WANTED: AtomicU32 = AtomicU32::new(HALF_A_DEGREE);
/// Where it reads it.
static READ: OnceLock<&'static AtomicU32> = OnceLock::new();

fn number(sharper: f32) -> u32 {
    if sharper.is_finite() && sharper > 1.0 { (f32::from_bits(HALF_A_DEGREE) / sharper.min(MOST)).to_bits() } else { HALF_A_DEGREE }
}

/// Resolves the desired sharpness multiplier from env (`None` = disabled / leave stock without patching).
fn asked_sharpness(fix_flag: Option<&str>, sharpness: Option<&str>) -> Option<f32> {
    if fix_flag.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")) {
        return None;
    }
    let Some(raw) = sharpness.map(str::trim).filter(|s| !s.is_empty()) else {
        return Some(USUAL);
    };
    if matches!(raw.to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no" | "stock") {
        return None;
    }
    match raw.parse::<f32>() {
        Ok(v) if v.is_finite() && v > 1.0 => Some(v.min(MOST)),
        Ok(v) if v.is_finite() && v <= 1.0 => None,
        _ => Some(USUAL),
    }
}

/// So many times as sharp as the engine's own; none: the usual.
pub fn sharper(times: Option<f32>) {
    WANTED.store(number(times.unwrap_or(USUAL)), Release);
    pass_on();
}

fn pass_on() {
    if let Some(read) = READ.get() {
        read.store(WANTED.load(Acquire), Release);
    }
}

/// The instruction at `at`, reading the number at `from`; none if that is too far away.
fn multiply(at: usize, from: usize) -> Option<[u8; LENGTH]> {
    let far = i32::try_from(from as i64 - (at + LENGTH) as i64).ok()?.to_le_bytes();
    Some([0xC5, 0xFA, 0x59, 0x05, far[0], far[1], far[2], far[3]])
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    let Some(times) = asked_sharpness(
        std::env::var("DARNER_SUN_SHADOW_FIX").ok().as_deref(),
        std::env::var("DARNER_SUN_SHARPNESS").ok().as_deref(),
    ) else {
        tracing::info!("the sun's shadows: stock (off via DARNER_SUN_SHADOW_FIX=0 / DARNER_SUN_SHARPNESS)");
        return Ok(());
    };
    WANTED.store(number(times), Release);
    // SAFETY: the engine's own constant, by contract.
    if unsafe { ((base + CONSTANT) as *const u32).read_unaligned() } != HALF_A_DEGREE {
        return Err(format!("the engine: the sun's size at +{CONSTANT:#x} is another"));
    }
    let ours = darner_loader::near_data(base + AT[0], 4096).map_err(|e| format!("the engine: no room for the sun's size: {e}"))?;
    // SAFETY: zeroed, writable memory of ours that starts a page and is never freed.
    let read: &'static AtomicU32 = unsafe { AtomicU32::from_ptr(ours as *mut u32) };
    // (It has its value before any instruction reads it.)
    read.store(WANTED.load(Acquire), Release);
    for at in AT {
        let far = || format!("the engine: the sun's size is too far from +{at:#x}");
        let (old, new) = (multiply(at, CONSTANT).ok_or_else(far)?, multiply(base + at, ours).ok_or_else(far)?);
        // SAFETY: by contract; one whole instruction for another of the same length.
        unsafe { super::change(base, at, &old, &new, "the size of the sun") }?;
    }
    _ = READ.set(read);
    pass_on();
    tracing::info!(
        "the sun's shadows: {:.1} times as sharp as the engine's own (0 GPU cost; DARNER_SUN_SHADOW_FIX=0 turns it off)",
        f32::from_bits(HALF_A_DEGREE) / f32::from_bits(WANTED.load(Acquire))
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sharper_edges_are_a_smaller_sun_and_never_none() {
        assert_eq!(f32::from_bits(HALF_A_DEGREE), 0.5f32.to_radians());
        for own in [1.0, 0.0, -3.0, f32::NAN, f32::INFINITY] {
            assert_eq!(number(own), HALF_A_DEGREE);
        }
        assert_eq!(USUAL, 1.5);
        assert!((f32::from_bits(number(1.5)) - (0.5f32 / 1.5).to_radians()).abs() < 1e-8);
        assert!((f32::from_bits(number(4.0)) - 0.125f32.to_radians()).abs() < 1e-8);
        assert_eq!(number(500.0), number(MOST));
        assert!(f32::from_bits(number(500.0)) > 0.0);
    }

    #[test]
    fn sun_sharpness_env_defaults_to_usual_with_opt_out() {
        assert_eq!(asked_sharpness(None, None), Some(USUAL));
        assert_eq!(asked_sharpness(Some("0"), None), None);
        assert_eq!(asked_sharpness(Some("off"), Some("6")), None);
        assert_eq!(asked_sharpness(None, Some("0")), None);
        assert_eq!(asked_sharpness(None, Some("1")), None);
        assert_eq!(asked_sharpness(None, Some("6.5")), Some(6.5));
        assert_eq!(asked_sharpness(None, Some("99")), Some(MOST));
    }

    #[test]
    fn both_instructions_read_ours_and_another_program_is_left_alone() {
        // (A stand-in for the program: its own memory, so that ours can be near it.)
        let size = CONSTANT + 0x1000;
        let mut image = vec![0u8; size];
        let base = image.as_mut_ptr() as usize;
        image[CONSTANT..][..4].copy_from_slice(&HALF_A_DEGREE.to_le_bytes());
        for at in AT {
            image[at..][..LENGTH].copy_from_slice(&multiply(at, CONSTANT).unwrap());
        }
        assert_eq!(image[AT[0]..][..LENGTH], [0xC5, 0xFA, 0x59, 0x05, 0x68, 0xBF, 0x7D, 0x05]);
        assert_eq!(image[AT[1]..][..LENGTH], [0xC5, 0xFA, 0x59, 0x05, 0x08, 0xD3, 0x7D, 0x05]);
        sharper(None);
        // SAFETY: this test's own memory.
        unsafe { install(base) }.unwrap();
        let reads = |at: usize| {
            let far = i32::from_le_bytes(image[at + 4..][..4].try_into().unwrap());
            // SAFETY: what the instruction there would read.
            unsafe { ((base + at + LENGTH).wrapping_add_signed(far as isize) as *const u32).read_volatile() }
        };
        assert_eq!(AT.map(reads), [number(USUAL); 2]);
        sharper(Some(1.0));
        assert_eq!(AT.map(reads), [HALF_A_DEGREE; 2]);
        // (Its instructions are others now.)
        // SAFETY: as above.
        assert!(unsafe { install(base) }.is_err());
    }
}
