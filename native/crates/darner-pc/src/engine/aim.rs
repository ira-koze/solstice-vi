//! How much of the scene the engine takes up while the player aims.
//!
//! What is loaded and drawn is chosen by distances that grow with the zoom, and by a margin on top of that for the first ten frames of aiming. So
//! each pull of the trigger brought in a lot at once, and letting go of it again, which showed as long frames. Here the 10-frame burst margin is
//! removed to protect against aim-in spikes, while the zoom LOD factor ramps smoothly (`smoothstep`) across `35°..55°` so over-the-shoulder ADS
//! never snaps LODs abruptly in a single frame at `35.0°`, and scopes (`<= 35°`) always receive 100% of the engine's native zoom LOD scale.
//!
//! Ported from Macko/hustler-amd Beta 7 (`6c78810`, by geanpn, larp-more-better PR #120 / Golden Hour 0.6.8 / RYUKI 3.0; GPL-3.0-or-later).
//! `DARNER_SKIP_AIM_PREFETCH=0` (or legacy `LARP_SKIP_AIM_PREFETCH=0`): keep the engine's own distances.
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering, Ordering::Relaxed};
use std::time::Instant;

/// The engine's factor for a zoom (`fn(f32) -> f32`), and where the scene's choice asks for it.
const FACTOR: usize = 0x329_8360;
const ASKS: (usize, [u8; 5]) = (0x3E5_7405, [0xE8, 0x56, 0x0F, 0x44, 0xFF]);
/// Where it writes the margin of the first frames.
const MARGIN: (usize, [u8; 8]) = (0x3E5_7433, [0xC5, 0xFA, 0x11, 0x05, 0xCD, 0x23, 0xE1, 0x02]);
/// 1 while the player aims. (The engine reads it right behind that call.)
const AIMS: usize = 0x98D_7819;

const IDLE: u64 = 0;
const AIMING: u64 = u64::MAX;
// The native scale reached 1.0 after 374-382 ms in recorded exits.
// A paused or replaced camera must not keep the restriction indefinitely.
const MAX_RETURN_US: u64 = 400_000;
/// Scope / deep-zoom FOV at or below which full native LOD widening (`100%`) applies.
const FOV_SCOPE: f32 = 35.0;
/// Wide over-the-shoulder / hip-fire FOV at or above which aim-window LOD widening damps smoothly to `1.0`.
const FOV_WIDE: f32 = 55.0;

/// Smooth C¹ cubic ramp (`smoothstep`) across `35°..55°` between `native` (at `<= 35°`) and `1.0` (at `>= 55°`),
/// eliminating the hard `1.0x -> 1.87x` 1-frame LOD snap at `35.0°` while damping wide-angle aim spikes.
#[inline]
fn smooth_aim_factor(fov: f32, native: f32) -> f32 {
    if !fov.is_finite() || !native.is_finite() || native <= 1.0 || fov <= FOV_SCOPE {
        return native;
    }
    if fov >= FOV_WIDE {
        return 1.0;
    }
    let t = ((FOV_WIDE - fov) / (FOV_WIDE - FOV_SCOPE)).clamp(0.0, 1.0);
    let w = t * t * (3.0 - 2.0 * t);
    1.0 + (native - 1.0) * w
}

// The same camera runs on different workers. The single word is either a
// sentinel above or an absolute deadline. No timer can fire after re-aiming.
#[derive(Default)]
struct Selection(AtomicU64);

impl Selection {
    fn sample(&self, aim: u8, fov: f32, native: f32, now_us: u64) -> f32 {
        let mut old = self.0.load(Relaxed);
        loop {
            let next = if aim == 1 {
                AIMING
            } else if aim != 0 || !fov.is_finite() || fov < FOV_SCOPE || !native.is_finite() || native <= 1.0 {
                IDLE
            } else if old == AIMING && fov < 40.0 {
                // Only the falling edge starts a window. The short zoom
                // releases as before. Crossing 40 on the way out is normal.
                now_us + MAX_RETURN_US
            } else if old != AIMING && now_us < old {
                old
            } else {
                IDLE
            };
            if old != next {
                if let Err(actual) = self.0.compare_exchange_weak(old, next, Relaxed, Relaxed) {
                    old = actual;
                    continue;
                }
            }
            return if next != IDLE && native > 1.0 {
                smooth_aim_factor(fov, native)
            } else {
                native
            };
        }
    }
}

fn scale(aim: u8, fov: f32, native: f32) -> f32 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    static CAMERA: Selection = Selection(AtomicU64::new(IDLE));
    CAMERA.sample(aim, fov, native, START.elapsed().as_micros() as u64)
}

static BASE: AtomicUsize = AtomicUsize::new(0);

extern "system" fn factor(fov: f32) -> f32 {
    let base = BASE.load(Ordering::Acquire);
    // SAFETY: put in place for the program mapped there, whose function and byte these are ([`install`]).
    let (native, aim) = unsafe {
        let engines: extern "system" fn(f32) -> f32 = std::mem::transmute(base + FACTOR);
        (engines(fov), ((base + AIMS) as *const u8).read_volatile())
    };
    scale(aim, fov, native)
}

fn disabled() -> bool {
    std::env::var("DARNER_SKIP_AIM_PREFETCH")
        .or_else(|_| std::env::var("LARP_SKIP_AIM_PREFETCH"))
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"))
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if disabled() {
        tracing::info!("the engine: aiming widens what it draws, as it was (DARNER_SKIP_AIM_PREFETCH=0)");
        return Ok(());
    }
    BASE.store(base, Ordering::Release);
    // SAFETY: by contract; the bytes are compared. The margin goes first: if the call does not fit, it comes back.
    unsafe {
        super::change(base, MARGIN.0, &MARGIN.1, &[0x90; 8], "the margin for aiming")?;
        if let Err(why) = darner_loader::call_site(base + ASKS.0, &ASKS.1, factor as *const () as usize) {
            super::change(base, MARGIN.0, &[0x90; 8], &MARGIN.1, "the margin for aiming")?;
            return Err(format!("the engine: the distances for aiming at +{:#x}: {why}", ASKS.0));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_and_short_zoom_ramp_smoothly_without_hard_snap() {
        let s = Selection::default();
        for native in [1.0, 1.0382345, 1.1380424, 1.3116765, 1.8683966, 4.0] {
            assert_eq!(s.sample(0, 43.60, native, 0), native);
            let damped = s.sample(1, 43.60, native, 1);
            assert_eq!(damped, smooth_aim_factor(43.60, native));
            if native > 1.0 {
                assert!(damped > 1.0 && damped < native, "43.6° must smoothly ramp between 1.0 and {native}, got {damped}");
            }
            assert_eq!(s.sample(0, 43.60, native, 2), native);
            assert_eq!(s.sample(2, 43.60, native, 3), native);
        }
        assert_eq!(s.sample(1, 35.05, 0.9, 4), 0.9);
        // Scopes (`<= 35°`) always receive 100% native zoom LOD even while `aim == 1`.
        assert_eq!(s.sample(1, 25.0, 1.8683966, 5), 1.8683966);
        assert_eq!(s.sample(1, 35.0, 1.3116765, 6), 1.3116765);
        // Wide FOV (`>= 55°`) damps fully to `1.0`.
        assert_eq!(s.sample(1, 55.0, 1.5, 7), 1.0);
        assert_eq!(s.sample(1, 60.0, 1.5, 8), 1.0);
    }

    #[test]
    fn smooth_ramp_is_continuous_at_35_degrees_and_monotonic_across_35_to_55() {
        let native = 1.8683966f32;
        let below = smooth_aim_factor(34.99, native);
        let at_35 = smooth_aim_factor(35.00, native);
        let above = smooth_aim_factor(35.01, native);
        assert_eq!(below, native);
        assert_eq!(at_35, native);
        assert!((above - at_35).abs() < 1e-4, "must have zero 1-frame snap across 35.0°: {at_35} vs {above}");

        let mut prev = smooth_aim_factor(35.0, native);
        for deg in 36..=55 {
            let cur = smooth_aim_factor(deg as f32, native);
            assert!(cur <= prev, "ramp must be monotonically non-increasing as FOV widens ({deg}°: {cur} > {prev})");
            prev = cur;
        }
        assert_eq!(prev, 1.0);
    }

    #[test]
    fn returns_as_soon_as_native_scale_recovers() {
        let s = Selection::default();
        assert_eq!(s.sample(0, 35.05, 1.312, 0), 1.312);
        assert!((s.sample(1, 35.05, 1.312, 1) - smooth_aim_factor(35.05, 1.312)).abs() < 1e-6);
        assert!((s.sample(0, 35.05, 1.312, 2) - smooth_aim_factor(35.05, 1.312)).abs() < 1e-6);
        assert!((s.sample(0, 40.15, 1.134, 266_002) - smooth_aim_factor(40.15, 1.134)).abs() < 1e-6);
        assert!((s.sample(0, 44.78, 1.005, 360_002) - smooth_aim_factor(44.78, 1.005)).abs() < 1e-6);
        assert_eq!(s.sample(0, 45.99, 1.0, 382_002), 1.0);
        assert_eq!(s.sample(0, 35.05, 1.312, 390_002), 1.312);
    }

    #[test]
    fn reaim_cancels_and_only_a_new_release_restarts_the_clock() {
        let s = Selection::default();
        s.sample(1, 38.0, 1.202, 0);
        let damped_38 = smooth_aim_factor(38.0, 1.202);
        assert!(damped_38 < 1.202);
        assert_eq!(s.sample(0, 38.0, 1.202, 10_000), damped_38);
        assert_eq!(s.sample(1, 38.0, 1.202, 210_000), damped_38);
        assert_eq!(s.sample(0, 38.0, 1.202, 310_000), damped_38);
        assert_eq!(s.sample(0, 38.0, 1.202, 410_000), damped_38);
        assert_eq!(s.sample(0, 38.0, 1.202, 709_999), damped_38);
        assert_eq!(s.sample(0, 38.0, 1.202, 710_000), 1.202);
        assert_eq!(s.sample(0, 38.0, 1.202, 720_000), 1.202);
    }

    #[test]
    fn other_views_do_not_start_a_hold() {
        for fov in [20.0, 34.9, 40.0, 43.60, f32::NAN] {
            let s = Selection::default();
            s.sample(1, fov, 1.31, 0);
            assert_eq!(s.sample(0, fov, 1.31, 1), 1.31);
        }
    }

    #[test]
    #[ignore = "needs the game's program (HUSTLER_TEST_PROGRAM)"]
    fn aim_sites_match_retail_pe() {
        let file = std::fs::read(std::env::var("HUSTLER_TEST_PROGRAM").unwrap()).unwrap();
        let info = darner_pe::ImageInfo::parse(&file).unwrap();
        let mut image = vec![0u8; info.size_of_image as usize];
        image[..0x1000].copy_from_slice(&file[..0x1000]);
        for section in &info.sections {
            let (from, len) = (section.file_offset as usize, section.file_size.min(section.virtual_size) as usize);
            let len = len.min(file.len().saturating_sub(from));
            if len > 0 {
                image[section.rva as usize..][..len].copy_from_slice(&file[from..][..len]);
            }
        }
        assert_eq!(&image[ASKS.0..ASKS.0 + 5], &ASKS.1, "aim ASKS call-site mismatch");
        let away = i32::from_le_bytes(ASKS.1[1..].try_into().unwrap());
        assert_eq!((ASKS.0 + 5).wrapping_add_signed(away as isize), FACTOR, "aim ASKS target mismatch");
        assert_eq!(&image[MARGIN.0..MARGIN.0 + 8], &MARGIN.1, "aim MARGIN instruction mismatch");
    }
}
