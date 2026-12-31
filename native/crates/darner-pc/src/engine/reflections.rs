//! Car paint reflects at the full size of what is drawn, not at half of it, in the second finest reflection quality (`high`, index 2).
//!
//! The engine traces what is reflected in three layers: solid things (car paint), glass, water. Each quality of its light has a row of numbers, and
//! three of them say how often each layer's width and height are halved: once for all of them, but not at all in the finest quality, which costs far
//! more. Here the second finest gets the solid layer whole (`[0, 1, 1]`). Glass and water stay halved, saving huge GPU time vs Ultra while looking
//! sharper than Xbox Series X.
//!
//! Two things have to follow. The engine makes traced layers as large as the picture in one of two ways, for all three together, and only one of them
//! knows a layer that is whole already: a switch picks it. And such a layer has no texture between, but shares the one it ends in, which the engine
//! would then give back twice.
//!
//! To avoid double-hooking `MAKES` (`+0x1eea9e0`), which [`super::reflection_tiles`] already detours, [`makes`] runs directly inside
//! `reflection_tiles::made` and returns whether `MAKES_NOW` (`+0x0876_E10C`) is `1`.
//!
//! Default ON when drawn pixel count fits `MOST_POINTS` (`2960 * 1664`); `DARNER_FULL_REFLECTIONS=0` opts out, and `DARNER_FULL_REFLECTIONS_ANY_SIZE=1`
//! overrides the pixel guard.
//! (Found by the makers of Sauce, its `full_size_reflections`, and Jaxe, who keeps the switch from frame to frame; read in RYUKI 2.0 / Macko/hustler-amd
//! Beta 6. The programs that filter such a layer are already corrected in `darner-shader`, by zeldapkmn. GPL-3.0.)
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::*};

use darner_game::settings::Target;
use darner_loader::callhook::{self, Regs};

/// The rows of the four qualities, coarse to finest, and where in one the three numbers are.
const ROWS: usize = 0x06B4_D760;
const ROW: usize = 0x100;
const HALVED: usize = 0x20;
const FINE: usize = 2;
const HAS: [u32; 3] = [1, 1, 1];
const GETS: [u32; 3] = [0, 1, 1];
/// A byte: 1 for the way that knows half layers only.
const SWITCH: usize = 0x06B4_DF58;
/// Makes the layers' textures (detoured once by [`super::reflection_tiles`], which calls [`before_makes`]).
const MAKES_NOW: usize = 0x0876_E10C;
const QUALITY: usize = 0x58;
/// Gives them back.
const FREES: usize = 0x0358_D170;
const FREES_BEGINS: [u8; 6] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55];
/// The textures: eight that are traced into, and the eight those end in. Six of them may be shared.
const TEXTURES: usize = 0x0876_E640;
const SHARED: [usize; 6] = [0, 1, 2, 4, 5, 6];

/// The most points a whole layer was seen to work with: 2960 x 1664, the largest part of 3840x2160 that is drawn short of all of it.
///
/// With all of 3840x2160 a RX 7900 XT is lost two seconds after the world is there (0x887A0006), every time, whatever upscales the picture, and never
/// with the layer halved.
const MOST_POINTS: u64 = 2960 * 1664;

/// Whether a layer as large as what is drawn is not too large: `part` of the width and height of `output`.
fn has_room(output: (u32, u32), part: f32) -> bool {
    let [w, h] = [output.0, output.1].map(|side| (f64::from(side) * f64::from(part.clamp(0.0, 1.0))).ceil() as u64);
    w * h <= MOST_POINTS
}

fn enabled_for(asked: Option<&str>) -> bool {
    !asked.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

/// `DARNER_FULL_REFLECTIONS_ANY_SIZE=1`: whatever the size, to look into this.
fn any_size() -> bool {
    std::env::var_os("DARNER_FULL_REFLECTIONS_ANY_SIZE").is_some_and(|v| v == "1")
}

/// The picture's size, once car paint is whole in this run.
static WHOLE_OF: std::sync::OnceLock<(u32, u32)> = std::sync::OnceLock::new();

static BASE: AtomicUsize = AtomicUsize::new(0);
/// Car paint is to be whole where it can.
static LOOKS: AtomicBool = AtomicBool::new(false);
/// The switch is ours: a layer is whole.
static WHOLE: AtomicBool = AtomicBool::new(false);
/// The quality of the last textures, and one more (nought: none yet).
static LAST: AtomicU32 = AtomicU32::new(0);

/// Where the program is, whether or not car paint is to be whole.
pub(super) fn knows(base: usize) {
    BASE.store(base, Relaxed);
}

pub(super) fn looks() -> bool {
    LOOKS.load(Acquire)
}

/// Before the engine makes the textures (`+0x1eea9e0`, called from [`super::reflection_tiles`]): which way they are made as large as the picture,
/// and whether the engine actually makes any now (`MAKES_NOW == 1`).
///
/// # Safety
/// `reset` is what the engine's function was called with; [`knows`] was told the running program's place.
pub(super) unsafe fn makes(reset: usize) -> bool {
    let base = BASE.load(Relaxed);
    if base == 0 {
        return false;
    }
    // SAFETY: the engine's own data, and its function's argument, which it reads itself once that byte is 1.
    unsafe {
        if ((base + MAKES_NOW) as *const u8).read() != 1 {
            return false;
        }
        if !looks() || reset == 0 {
            return true;
        }
        let quality = ((reset + QUALITY) as *const i32).read().clamp(0, 3) as usize;
        let halved = ((base + ROWS + quality * ROW + HALVED) as *const [u32; 3]).read();
        let whole = halved[0] == 0;
        if whole {
            ((base + SWITCH) as *mut u8).write_volatile(0);
        } else if WHOLE.load(Relaxed) {
            ((base + SWITCH) as *mut u8).write_volatile(1);
        }
        WHOLE.store(whole, Release);
        if LAST.swap(quality as u32 + 1, Relaxed) != quality as u32 + 1 {
            tracing::info!(
                "reflections: the light's quality is {quality} of 0 to 3, its layers are halved {halved:?} times: car paint is {}",
                if whole { "whole" } else { "half" }
            );
        }
    }
    true
}

/// Whether that part of the width and height can be drawn while the engine runs without exceeding [`MOST_POINTS`].
#[allow(dead_code)]
pub(crate) fn may_draw(part: f32) -> bool {
    any_size() || WHOLE_OF.get().is_none_or(|&output| has_room(output, part))
}

/// Once a frame: a setting of the engine's writes the switch now and then.
pub(crate) fn keep() {
    if WHOLE.load(Acquire) {
        // SAFETY: a byte of the engine's; only `before_makes` sets `WHOLE`, on the program it is in.
        unsafe { ((BASE.load(Relaxed) + SWITCH) as *mut u8).write_volatile(0) };
    }
}

/// Takes every shared texture out of the first eight, for what `own` has for its place.
fn once(textures: &mut [u64; 16], own: impl Fn(usize) -> u64) -> usize {
    let (traced, ends) = textures.split_at_mut(8);
    let shared = SHARED.into_iter().filter(|&i| traced[i] != 0 && traced[i] == ends[i]).collect::<Vec<_>>();
    shared.iter().for_each(|&i| traced[i] = own(i));
    shared.len()
}

/// Before the engine gives the textures back.
unsafe extern "C" fn frees(_: *mut Regs) {
    // SAFETY: the engine's own places for them, which it is about to read on this thread.
    once(unsafe { &mut *((BASE.load(Relaxed) + TEXTURES) as *mut [u64; 16]) }, super::reflection_tiles::own_of);
}

fn bytes(numbers: [u32; 3]) -> [u8; 12] {
    let mut bytes = [0; 12];
    bytes.chunks_exact_mut(4).zip(numbers).for_each(|(to, n)| to.copy_from_slice(&n.to_le_bytes()));
    bytes
}

/// # Safety
/// See [`super::install`]. Must run alongside [`super::reflection_tiles::install`], which owns the single detour on `+0x1eea9e0`.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if !enabled_for(std::env::var("DARNER_FULL_REFLECTIONS").ok().as_deref()) {
        tracing::info!("reflections: full-size car paint off (DARNER_FULL_REFLECTIONS=0)");
        return Ok(());
    }
    if crate::render::rr_on() {
        tracing::info!("reflections: Ray Reconstruction is on and manages full-resolution reflection grids itself");
        return Ok(());
    }
    // (Without a size of the player's the engine draws 3840x2160.)
    let output = crate::settings::output().unwrap_or((3840, 2160));
    let part = crate::settings::wanted(Target::UpscalerScale).map_or(1.0, |v| v as f32);
    let whole = has_room(output, part) || any_size();
    if !whole {
        tracing::warn!("reflections: car paint stays at half the size: {part} of {output:?} at the full size loses the card");
        return Ok(());
    }
    // SAFETY: the engine's own byte and table, which nobody writes yet.
    if unsafe { ((base + SWITCH) as *const u8).read() } != 1 {
        return Err("the engine: how reflections are made larger is another".into());
    }
    let at = ROWS + FINE * ROW + HALVED;
    // SAFETY: table of three u32s in mapped image.
    let current = unsafe { ((base + at) as *const [u32; 3]).read_unaligned() };
    if current != HAS {
        tracing::info!("reflections: quality 2 halving at +{at:#x} is already {current:?}; leaving as-is");
        return Ok(());
    }
    BASE.store(base, Relaxed);
    // SAFETY: by contract; the bytes are compared. (`+0x1eea9e0` is already detoured once by `reflection_tiles`.)
    unsafe {
        callhook::hook_entry(base + FREES, &FREES_BEGINS, frees).map_err(|e| format!("the engine: giving reflections back: {e}"))?;
        super::change(base, at, &bytes(HAS), &bytes(GETS), "how large reflections are")?;
    }
    LOOKS.store(true, Release);
    let _ = WHOLE_OF.set(output);
    tracing::info!(
        "reflections: car paint is full-size in reflection_quality=high (glass/water remain half-res; DARNER_FULL_REFLECTIONS=0 turns it off)"
    );
    Ok(())
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// The second list of tiles is the first four and the next four of the textures here, the first list the eight behind.
    pub(in crate::engine) fn is_beside(tiles: &darner_game::hooks::ReflectionTiles) {
        assert_eq!(tiles.setup.rva, 0x01EE_A9E0);
        assert_eq!(tiles.slots, [(TEXTURES + 8 * 8, TEXTURES), (TEXTURES + 12 * 8, TEXTURES + 4 * 8)]);
    }

    #[test]
    fn a_shared_texture_is_given_back_once() {
        let mut t = [0u64; 16];
        // One shared, one of its own, one in a place that is never shared, one shared again.
        (t[0], t[8], t[1], t[9], t[3], t[11], t[6], t[14]) = (1, 1, 2, 3, 4, 4, 5, 5);
        // (The first has one of its own beside.)
        assert_eq!(once(&mut t, |i| if i == 0 { 9 } else { 0 }), 2);
        assert_eq!(t, [9, 2, 0, 4, 0, 0, 0, 0, 1, 3, 0, 4, 0, 0, 5, 0]);
        assert_eq!(once(&mut t, |_| 0), 0);
    }

    #[test]
    fn a_layer_of_a_picture_of_3840x2160_is_not_whole() {
        assert!(has_room((1920, 1080), 1.0));
        assert!(has_room((2560, 1440), 1.0) && has_room((3840, 2160), 0.77) && has_room((3840, 2160), 2.0 / 3.0));
        assert!(!has_room((3840, 2160), 1.0));
    }

    #[test]
    fn a_whole_layer_keeps_the_picture_from_growing_too_large_for_it() {
        // Halved from the start on it takes any.
        assert!(may_draw(1.0) && may_draw(0.5));
        WHOLE_OF.set((3840, 2160)).unwrap();
        assert!(!may_draw(1.0) && may_draw(0.77) && may_draw(0.5));
    }

    #[test]
    fn nothing_is_kept_before_a_layer_is_whole() {
        // (There is no program at nought: a write would end the test.)
        keep();
        // SAFETY: `BASE` is 0, so `makes` returns `false` without dereferencing memory.
        assert!(!unsafe { makes(0) });
    }

    #[test]
    fn full_reflections_defaults_on_with_zero_opt_out() {
        assert!(enabled_for(None));
        assert!(enabled_for(Some("1")));
        assert!(!enabled_for(Some("0")));
        assert!(!enabled_for(Some(" off ")));
    }
}
