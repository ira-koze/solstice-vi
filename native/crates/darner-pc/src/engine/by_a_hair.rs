//! Prevents moving characters/objects from blinking out of shadow maps on edge-pixel occlusion jitter.
//!
//! All CPU software-occlusion queries converge on `+0x4835F10`. Under temporal upscaling camera
//! jitter (FSR/DLSS), a box right on the edge of the coarse occlusion buffer can flip to "hidden"
//! on periodic jitter frames (e.g. frames 0, 4, 8 of a 32-frame sequence), making a character's
//! shadow blink out for one frame.
//!
//! When the engine reports a box as hidden (`!(says[0] > 0.0)`), we re-query once with a small
//! distance-scaled margin `(0.1 + away * 0.01).min(2.0)` meters so borderline objects stay drawn.
//!
//! Ported from `diesel/cobalt` v1.0.1 (`937aaafd`, `engine/by_a_hair.rs`, GPL-3.0-or-later).
//! Opt-out: `DARNER_BY_A_HAIR=0` or `SOLSTICE_BY_A_HAIR=0`.
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

use darner_game::hooks::Function;

const SEEN: Function = Function {
    rva: 0x483_5F10,
    entry: &[0x56, 0x57, 0x48, 0x81, 0xEC, 0x18, 0x01, 0x00, 0x00],
    rip_relative: &[],
};
static ENGINES: AtomicUsize = AtomicUsize::new(0);
static KEPT: AtomicU64 = AtomicU64::new(0);

#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, PartialEq)]
struct Four([f32; 4]);

type Asks = unsafe extern "system" fn(
    *mut Four,
    u8,
    usize,
    usize,
    f32,
    usize,
    *const Four,
    *const Four,
    *const Four,
    usize,
    usize,
    usize,
);

fn margin(away: f32) -> f32 {
    (0.1 + away * 0.01).min(2.0)
}

fn larger(least: Four, most: Four, camera: Four) -> (Four, Four) {
    let away = (0..3)
        .map(|i| (least.0[i] - camera.0[i]).max(camera.0[i] - most.0[i]).max(0.0).powi(2))
        .sum::<f32>()
        .sqrt();
    let by = if away.is_finite() { margin(away) } else { 0.0 };
    let (mut a, mut b) = (least, most);
    for i in 0..3 {
        a.0[i] -= by;
        b.0[i] += by;
    }
    (a, b)
}

fn hidden(says: Four) -> bool {
    !(says.0[0] > 0.0)
}

#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn seen(
    says: *mut Four,
    mode: u8,
    a: usize,
    b: usize,
    c: f32,
    d: usize,
    camera: *const Four,
    least: *const Four,
    most: *const Four,
    e: usize,
    f: usize,
    g: usize,
) {
    // SAFETY: original engine occlusion test with caller-provided stack arguments.
    unsafe {
        let engines = std::mem::transmute::<usize, Asks>(ENGINES.load(Relaxed));
        let (from, to, eye) = (least.read(), most.read(), camera.read());
        engines(says, mode, a, b, c, d, camera, least, most, e, f, g);
        if !hidden(says.read()) {
            return;
        }
        let was = says.read();
        let (from, to) = larger(from, to, eye);
        engines(says, mode, a, b, c, d, camera, &from, &to, e, f, g);
        if hidden(says.read()) {
            says.write(was);
            return;
        }
    }
    KEPT.fetch_add(1, Relaxed);
}

pub(crate) fn line() -> Option<String> {
    let n = KEPT.load(Relaxed);
    (n > 0).then(|| format!("the engine: occlusion edge-margin guard kept {n} borderline shadow/cull boxes"))
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if !super::enabled_any(&["DARNER_BY_A_HAIR", "SOLSTICE_BY_A_HAIR"]) {
        tracing::info!("the engine: occlusion edge-margin guard disabled (DARNER_BY_A_HAIR=0)");
        return Ok(());
    }
    // SAFETY: by contract; entry bytes verified against retail 1.0.2.1.
    unsafe { super::before(base, &SEEN, seen as *const () as usize, &ENGINES, "occlusion edge-margin guard") }?;
    tracing::info!("the engine: occlusion edge-margin shadow anti-blink guard installed (DARNER_BY_A_HAIR=0 to disable)");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn margin_expands_box_safely() {
        let (a, b) = (Four([10.0, -1.0, 0.0, 7.0]), Four([11.0, 1.0, 2.0, 7.0]));
        let (c, d) = larger(a, b, Four([0.0, 0.0, 1.0, 1.0]));
        let by = margin(10.0);
        assert!((a.0[0] - c.0[0] - by).abs() < 1e-5);
        assert!((d.0[2] - b.0[2] - by).abs() < 1e-5);
        assert_eq!((c.0[3], d.0[3]), (7.0, 7.0));
        assert!(margin(100.0) > margin(1.0) && margin(1e9) == 2.0);
        assert!(hidden(Four([0.0; 4])) && hidden(Four([-1.0; 4])) && hidden(Four([f32::NAN; 4])));
        assert!(!hidden(Four([0.01; 4])));
    }
}
