//! `tree_quality` and `imposter_quality` above the title's own level without
//! trees that vanish.
//!
//! The title has one factor for its trees (1, 1, 1.5 and 2 for its four
//! levels) and multiplies the distance at which a tree hands over to its flat
//! stand-in by it. The meshes keep the distances of their levels of detail and
//! end where they always did, so above the second level a tree is gone between
//! the two. Here the hand-over stays where it is at level 1 and the factor goes
//! to the distances between a tree's meshes instead ([`factor`]): each detailed
//! mesh is drawn 1.5 or 2 times as far, as long as it ends before the last one
//! does ([`best_fit`]). Only for the title's own trees ([`tree_keys`], by the
//! model's hash) and in every place that chooses a mesh: the two selectors of
//! the scene, the one that chooses again, the bounds' and the distances the
//! drawables give.
//!
//! Composes cleanly with [`super::trees`], which shares the `+0x04EC_70D1`
//! bounds call site: when [`super::trees::available`] is true, `trees::selection`
//! delegates through [`apply_bounds`] instead of re-patching `+0x04EC_70D1`.
//!
//! Adapted from Clancy `bbb1013` (`tree_quality.rs`, GPL-3.0-or-later).
//! Default ON (exact no-op at stock Medium quality where `CURRENT == 1.0`);
//! set `DARNER_TREE_QUALITY=0` to leave stock.

use std::sync::atomic::{AtomicUsize, Ordering};

use super::tree_keys;

const SWITCH: &str = "DARNER_TREE_QUALITY";

/// The title build the offsets are of (retail 1.0.2.1).
const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
/// The factor of the current tree quality (an `f32`).
const CURRENT: usize = 0x068B_D138;
/// The model table: the function that finds a handle's row, how many rows, the
/// rows, the hash table's size and the table.
const LOOKUP: usize = 0x0529_0F80;
const COUNT: usize = 0x0767_65A4;
const ROWS: usize = 0x0767_65A8;
const GROUPS: usize = 0x0767_65B0;
const MAP: usize = 0x0767_65B8;
/// A constant 1 of the title's.
const ONE: usize = 0x05FC_6ED8;
/// What chooses a mesh by the distance, the pass bits of an object's bounds, and
/// two drawables' own distances.
const SCALAR: usize = 0x000B_0760;
const BOUNDS: usize = 0x0006_DFE0;
const DRAW: usize = 0x0557_9CE0;
const DRAW_ALT: usize = 0x04ED_F2B0;
/// Shared bounds call site also hooked by [`super::trees`] when active.
const SHARED_BOUNDS_CALL: usize = 0x04EC_70D1;
/// `vmulss xmm0, xmm0, [CURRENT]` of the hand-over's distance, and with [`ONE`].
const HANDOFF: usize = 0x00DC_576F;
const STOCK: [u8; 8] = [0xC5, 0xFA, 0x59, 0x05, 0xC1, 0x79, 0xAF, 0x05];
const FIXED: [u8; 8] = [0xC5, 0xFA, 0x59, 0x05, 0x61, 0x17, 0x20, 0x05];
/// `mov dword ptr [rsp + 48h], 1.0`: the last argument of the calls to [`SCALAR`].
const UNIT_ARG: [u8; 8] = [0xC7, 0x44, 0x24, 0x48, 0, 0, 0x80, 0x3F];

static BASE: AtomicUsize = AtomicUsize::new(0);
type Ptr = *const u8;
type Lookup = unsafe extern "win64" fn(u32) -> u32;
type Scalar = unsafe extern "win64" fn(*mut u32, *mut i32, Ptr, u32, u32, u32, f32, u32, u8, f32);
type Bounds = extern "win64" fn(usize, usize, usize, f32, usize) -> usize;
type Draw = unsafe extern "win64" fn(Ptr, *mut f32, *mut f32) -> u32;

#[inline]
unsafe fn field<T: Copy>(p: Ptr, offset: usize) -> T {
    // SAFETY: caller guarantees `p + offset` is readable within the engine struct.
    unsafe { p.add(offset).cast::<T>().read_unaligned() }
}

/// The most of `requested` (1.5 or 2) by which the distances `d` between a
/// tree's meshes, `last` of them before the last mesh's end, can grow without
/// reaching that end; 1 for distances that make no sense.
#[inline]
fn best_fit(d: &[f32; 4], last: usize, requested: f32) -> f32 {
    if !(1..=3).contains(&last) || (requested != 1.5 && requested != 2.0) {
        return 1.0;
    }
    let mut prev = 0.0;
    for &at in &d[..=last] {
        if !at.is_finite() || at <= prev {
            return 1.0;
        }
        prev = at;
    }
    if requested == 2.0 && d[last - 1] * 2.0 < d[last] {
        2.0
    } else if d[last - 1] * 1.5 < d[last] {
        1.5
    } else {
        1.0
    }
}

/// By how much the distances of the object `obj`'s meshes grow: 1 at the title's
/// own quality, for a model that is no tree and wherever the object's records do
/// not say what they should.
#[inline]
unsafe fn factor(base: usize, obj: Ptr, mesh: Ptr, last: u32) -> f32 {
    if last == 0 || last > 3 || mesh.is_null() || obj.is_null() {
        return 1.0;
    }
    // SAFETY: verified retail 1.0.2.1 globals and drawable/model-table layouts.
    unsafe {
        let k = ((base + CURRENT) as *const f32).read_volatile();
        if (k != 1.5 && k != 2.0) || field::<Ptr>(obj, 8) != mesh || u32::from(field::<u8>(obj, 0x127) & 3) != last {
            return 1.0;
        }
        let handle = field::<u32>(obj, 0x100);
        if handle & 0x3F_FFFF == 0x3F_FFFF {
            return 1.0;
        }
        let count = ((base + COUNT) as *const u32).read_volatile();
        let rows = ((base + ROWS) as *const Ptr).read_volatile();
        let groups = ((base + GROUPS) as *const u32).read_volatile();
        if rows.is_null()
            || count == 0
            || count > 65535
            || !groups.is_power_of_two()
            || ((base + MAP) as *const Ptr).read_volatile().is_null()
        {
            return 1.0;
        }
        let lookup: Lookup = std::mem::transmute(base + LOOKUP);
        let id = lookup(handle);
        if id >= count {
            return 1.0;
        }
        let row = rows.add(id as usize * 0xE0);
        if field::<u32>(row, 0) != handle
            || field::<u8>(row, 0x24) == 0
            || field::<u16>(row, 0x2A) != id as u16
            || tree_keys::TREES.binary_search(&field::<u64>(row, 0x10)).is_err()
        {
            return 1.0;
        }
        for i in 0..4 {
            let present = field::<usize>(mesh, 0x50 + i * 8) != 0;
            if present != (i <= last as usize) {
                return 1.0;
            }
        }
        let d = field::<[f32; 4]>(mesh, 0x70);
        best_fit(&d, last as usize, k)
    }
}

// The three calls of [`SCALAR`] pass a constant 1 as the last argument and hold
// the object in a register: it goes in the argument's place.
#[unsafe(naked)]
unsafe extern "win64" fn ordinary() {
    core::arch::naked_asm!("mov [rsp + 0x50], rbx", "jmp {}", sym scalar)
}

#[unsafe(naked)]
unsafe extern "win64" fn shared() {
    core::arch::naked_asm!("mov [rsp + 0x50], rdi", "jmp {}", sym scalar)
}

#[unsafe(naked)]
unsafe extern "win64" fn reselect() {
    core::arch::naked_asm!("mov [rsp + 0x50], r14", "jmp {}", sym scalar)
}

#[allow(clippy::too_many_arguments)]
unsafe extern "win64" fn scalar(
    index: *mut u32,
    fade: *mut i32,
    mesh: Ptr,
    flags: u32,
    shift: u32,
    last: u32,
    distance: f32,
    forced: u32,
    lock: u8,
    obj: Ptr,
) {
    let base = BASE.load(Ordering::Acquire);
    // SAFETY: verified retail SCALAR target and caller-owned pointers.
    unsafe {
        let original: Scalar = std::mem::transmute(base + SCALAR);
        let k = factor(base, obj, mesh, last);
        original(index, fade, mesh, flags, shift, last, distance, forced, lock, k);
    }
}

/// Shared bounds-selection wrapper invoked by both [`bounds`] and
/// [`super::trees::selection`] so `DARNER_TREE_LOD_SCALE` and `tree_quality`
/// High/Ultra compose cleanly on the shared `+0x04EC_70D1` call site.
///
/// # Safety
/// `obj`, `entity`, `pass`, `mask` must match the retail `0x0006_DFE0` ABI.
#[inline]
pub(super) unsafe fn apply_bounds(
    original: Bounds,
    obj: usize,
    entity: usize,
    pass: usize,
    scale: f32,
    mask: usize,
) -> usize {
    let base = BASE.load(Ordering::Acquire);
    if base != 0 && obj != 0 && mask != 0 && scale.is_finite() && scale > 0.0 {
        // SAFETY: verified drawable object and output visibility-mask pointer.
        unsafe {
            let obj_ptr = obj as Ptr;
            let mask_ptr = mask as *mut u16;
            let last = u32::from(field::<u8>(obj_ptr, 0x127) & 3);
            if last != 0 {
                let k = factor(base, obj_ptr, field(obj_ptr, 8), last);
                if k == 2.0 && (scale * 2.0).is_finite() {
                    let ret = original(obj, entity, pass, scale * 2.0, mask);
                    if mask_ptr.read_unaligned() & 31 != 0 {
                        return ret;
                    }
                }
                if k >= 1.5 && (scale * 1.5).is_finite() {
                    let ret = original(obj, entity, pass, scale * 1.5, mask);
                    if mask_ptr.read_unaligned() & 31 != 0 {
                        return ret;
                    }
                }
            }
        }
    }
    original(obj, entity, pass, scale, mask)
}

extern "win64" fn bounds(obj: usize, entity: usize, pass: usize, scale: f32, mask: usize) -> usize {
    let base = BASE.load(Ordering::Acquire);
    // SAFETY: verified retail `BOUNDS` target and arguments from call site.
    unsafe {
        let original: Bounds = std::mem::transmute(base + BOUNDS);
        apply_bounds(original, obj, entity, pass, scale, mask)
    }
}

unsafe extern "win64" fn distances<const RVA: usize>(obj: Ptr, out: *mut f32, fades: *mut f32) -> u32 {
    let base = BASE.load(Ordering::Acquire);
    // SAFETY: verified retail drawable distance getter and caller buffers.
    unsafe {
        let original: Draw = std::mem::transmute(base + RVA);
        let last = original(obj, out, fades);
        if (1..=3).contains(&last) {
            let k = factor(base, obj, field(obj, 8), last);
            if k > 1.0 {
                let d = out.cast::<[f32; 4]>().read_unaligned();
                let k = best_fit(&d, last as usize, k);
                if k > 1.0 {
                    for (i, &v) in d[..last as usize].iter().enumerate() {
                        out.add(i).write_unaligned(v * k);
                    }
                }
            }
        }
        last
    }
}

unsafe fn matches(at: usize, expected: &[u8]) -> bool {
    // SAFETY: caller guarantees `[at, at + expected.len())` is readable inside the mapped image.
    unsafe { std::slice::from_raw_parts(at as Ptr, expected.len()) == expected }
}

unsafe fn restore(at: usize, old: &[u8]) -> Result<(), String> {
    // SAFETY: single-threaded startup rollback on mapped image bytes.
    unsafe {
        if !matches(at, old) {
            let now = std::slice::from_raw_parts(at as Ptr, old.len()).to_vec();
            let _ = darner_loader::patch(at, &now, old);
            if !matches(at, old) {
                return Err(format!("tree quality: could not restore {at:#x}"));
            }
        }
    }
    Ok(())
}

fn enabled_for(raw: Option<&str>) -> bool {
    !raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

fn supported(hash: &str) -> bool {
    hash.eq_ignore_ascii_case(BUILD)
}

/// Puts the fix into the image at `base` if it is the build it is for: whether it
/// is in, and the settings may ask for more than the title's own quality.
///
/// Must be called AFTER [`super::trees::install`] so it detects whether
/// `+0x04EC_70D1` is already delegated through [`super::trees::selection`].
///
/// # Safety
/// `base` must be the mapped image of the build `hash`, with no title code
/// running yet.
pub(super) unsafe fn install(hash: &str, base: usize) -> Result<bool, String> {
    if !enabled_for(std::env::var(SWITCH).ok().as_deref()) {
        tracing::info!("tree quality: stock (off via {SWITCH}=0)");
        return Ok(false);
    }
    if !supported(hash) {
        tracing::warn!("tree quality: not this title build, tree quality stays the title's own");
        return Ok(false);
    }
    let shared_by_trees = super::trees::available();
    // SAFETY: by contract.
    let on = unsafe { install_at(base, shared_by_trees) }?;
    if on {
        tracing::info!(
            shared_by_trees,
            "tree quality: detailed meshes reach further above Medium without vanishing ({SWITCH}=0 turns it off)"
        );
    }
    Ok(on)
}

unsafe fn install_at(base: usize, shared_by_trees: bool) -> Result<bool, String> {
    let check = |rva, expected: &[u8]| unsafe { matches(base + rva, expected) };

    let world: &[(usize, &[u8])] = &[
        (HANDOFF, &STOCK),
        (ONE, &[0, 0, 128, 63]),
        (0x0620_34B8, &[0, 0, 128, 63, 0, 0, 128, 63, 0, 0, 192, 63, 0, 0, 0, 64]),
        (0x0556_43BE, &[0x48, 0x8B, 0x15, 0xB3, 0x22, 0x11, 2]),
        (0x054E_4AE3, &[0xC5, 0xFA, 0xC2, 5, 0x34, 0x25, 0xAE, 0, 1]),
    ];
    for &(at, want) in world {
        if !check(at, want) {
            tracing::warn!("tree quality: unexpected code or settings, left alone, at {at:#x}");
            return Ok(false);
        }
    }
    // SAFETY: verified retail bytes; no title code is running yet.
    unsafe {
        if darner_loader::patch(base + HANDOFF, &STOCK, &FIXED).is_err() || !check(HANDOFF, &FIXED) {
            restore(base + HANDOFF, &STOCK)?;
            tracing::warn!("tree quality: left alone, the hand-over could not be held");
            return Ok(false);
        }
    }

    let guards: &[(usize, &[u8])] = &[
        (
            LOOKUP,
            &[0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x8B, 0x05, 0x24, 0x56, 0x3E, 0x02],
        ),
        (SCALAR, &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53]),
        (BOUNDS, &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53]),
        (DRAW, &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20, 0xC5]),
        (DRAW_ALT, &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x28]),
        (0x0005_1BE1, &[0x48, 0x89, 0xCB]),
        (0x0008_FE5E, &[0x48, 0x89, 0xCF]),
        (0x0509_3273, &[0x49, 0x89, 0xCE]),
        (0x0005_1C76, &UNIT_ARG),
        (0x0008_FF16, &UNIT_ARG),
        (0x0509_3F36, &UNIT_ARG),
        (0x0646_D1E0, &(base + 0x04E6_56E0).to_le_bytes()),
        (0x0646_D850, &(base + 0x04E6_56E0).to_le_bytes()),
        (0x0646_DEB0, &(base + 0x04ED_F480).to_le_bytes()),
    ];
    let all_calls = [
        (0x0005_1C8C, [0xE8, 0xCF, 0xEA, 0x05, 0x00], ordinary as *const () as usize),
        (0x0008_FF2C, [0xE8, 0x2F, 0x08, 0x02, 0x00], shared as *const () as usize),
        (0x0509_3F4A, [0xE8, 0x11, 0xC8, 0x01, 0xFB], reselect as *const () as usize),
        (SHARED_BOUNDS_CALL, [0xE8, 0x0A, 0x6F, 0x1A, 0xFB], bounds as *const () as usize),
        (0x0557_9B17, [0xE8, 0xC4, 0x44, 0xAF, 0xFA], bounds as *const () as usize),
    ];
    let calls: Vec<(usize, [u8; 5], usize)> = all_calls
        .into_iter()
        .filter(|&(at, _, _)| !(shared_by_trees && at == SHARED_BOUNDS_CALL))
        .collect();
    // When `trees` already patched `+0x04EC_70D1` to `trees::selection`, verify the call opcode is intact.
    let shared_ok = !shared_by_trees || check(SHARED_BOUNDS_CALL, &[0xE8]);
    let slots = [
        (0x0646_D1E8, (base + DRAW).to_le_bytes(), distances::<DRAW> as *const () as usize),
        (0x0646_D858, (base + DRAW).to_le_bytes(), distances::<DRAW> as *const () as usize),
        (0x0646_DEB8, (base + DRAW_ALT).to_le_bytes(), distances::<DRAW_ALT> as *const () as usize),
    ];
    if !shared_ok
        || guards.iter().any(|&(a, want)| !check(a, want))
        || calls.iter().any(|(a, want, _)| !check(*a, want))
        || slots.iter().any(|(a, want, _)| !check(*a, want))
    {
        tracing::warn!("tree quality: only the hand-over is held, the code that chooses meshes is not as expected");
        return Ok(false);
    }

    let mut undo: Vec<(usize, Vec<u8>)> = Vec::with_capacity(calls.len() + slots.len());
    // SAFETY: verified call sites and vtable slots before any title thread runs.
    unsafe {
        let result = (|| -> Result<(), String> {
            for (at, old, target) in &calls {
                undo.push((base + at, old.to_vec()));
                darner_loader::call_site(base + at, old, *target).map_err(|e| e.to_string())?;
                if check(*at, old) {
                    return Err(format!("tree quality: unchanged call at {at:#x}"));
                }
            }
            for (at, old, target) in &slots {
                undo.push((base + at, old.to_vec()));
                let new = target.to_le_bytes();
                darner_loader::patch(base + at, old, &new).map_err(|e| e.to_string())?;
                if !check(*at, &new) {
                    return Err(format!("tree quality: slot not written at {at:#x}"));
                }
            }
            Ok(())
        })();
        if let Err(error) = result {
            for (at, old) in undo.into_iter().rev() {
                restore(at, &old)?;
            }
            tracing::warn!("tree quality: only the hand-over is held ({error})");
            return Ok(false);
        }
    }
    BASE.store(base, Ordering::Release);
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primary_tree_keys_only() {
        let keys = &tree_keys::TREES;
        assert_eq!(keys.len(), 403);
        assert!(keys.windows(2).all(|a| a[0] < a[1]));
        for key in [0xD54A_AFF5_2FB7_79D4, 0x180D_045C_67D3_186B, 0x864A_2D1A_6219_793F] {
            assert!(keys.binary_search(&key).is_ok());
        }
        for proxy in [0xA8D4_A1BC_E1A0_5953, 0x2D44_C031_0B64_CAE6, 0x6540_53D6_EE21_87C9] {
            assert!(keys.binary_search(&proxy).is_err());
        }
    }

    #[test]
    fn finite_ends_preserve_high_when_doubling_would_fail() {
        for (end, high, ultra) in [
            (9998.0, 1.5, 2.0),
            (91.0, 1.5, 2.0),
            (90.0, 1.5, 1.5),
            (80.0, 1.5, 1.5),
            (67.5, 1.0, 1.0),
            (40.0, 1.0, 1.0),
            (f32::NAN, 1.0, 1.0),
            (f32::INFINITY, 1.0, 1.0),
        ] {
            let d = [18.0, 30.0, 45.0, end];
            assert_eq!(best_fit(&d, 3, 1.0), 1.0);
            assert_eq!(best_fit(&d, 3, 1.5), high);
            assert_eq!(best_fit(&d, 3, 2.0), ultra);
        }
        assert_eq!(best_fit(&[10.0, 17.0, 0.0, 0.0], 1, 2.0), 1.5);
        assert_eq!(best_fit(&[10.0, 20.0, 30.0, 0.0], 2, 2.0), 1.0);
    }

    #[test]
    fn invalid_inputs_keep_stock() {
        let royal = [18.0, 30.0, 45.0, 9998.0];
        assert_eq!(best_fit(&royal, 0, 2.0), 1.0);
        assert_eq!(best_fit(&royal, 4, 2.0), 1.0);
        assert_eq!(best_fit(&royal, 3, f32::NAN), 1.0);
        assert_eq!(best_fit(&[0.0, 15.0, 30.0, 9998.0], 3, 2.0), 1.0);
        assert_eq!(best_fit(&royal, 3, 1.0), 1.0);
        assert_eq!(best_fit(&royal, 3, 3.0), 1.0);
        assert_eq!(best_fit(&[18.0, 18.0, 45.0, 9998.0], 3, 2.0), 1.0);
        assert_eq!(best_fit(&[18.0, 30.0, 25.0, 9998.0], 3, 2.0), 1.0);
    }

    #[test]
    fn a_lookup_without_a_selector_slot_or_object_keeps_stock() {
        let mesh = [0u8; 0x100];
        let obj = [0u8; 0x200];
        for last in [0, 4, 9] {
            // SAFETY: null/out-of-range early returns before dereferencing `base`.
            assert_eq!(unsafe { factor(0, obj.as_ptr(), mesh.as_ptr(), last) }, 1.0);
        }
        // SAFETY: null early returns.
        assert_eq!(unsafe { factor(0, std::ptr::null(), mesh.as_ptr(), 2) }, 1.0);
        assert_eq!(unsafe { factor(0, obj.as_ptr(), std::ptr::null(), 2) }, 1.0);
    }

    #[test]
    fn the_fixed_handoff_reads_the_games_own_constant_one() {
        assert_eq!(STOCK[..4], FIXED[..4]);
        assert_ne!(STOCK[4..], FIXED[4..]);
        let fixed = u32::from_le_bytes(FIXED[4..].try_into().unwrap());
        assert_eq!(HANDOFF + 8 + fixed as usize, ONE);
        assert_ne!(HANDOFF + 8 + u32::from_le_bytes(STOCK[4..].try_into().unwrap()) as usize, ONE);
    }

    #[test]
    fn switch_defaults_on_and_only_retail_build_is_supported() {
        assert!(enabled_for(None));
        assert!(enabled_for(Some("1")));
        assert!(!enabled_for(Some("0")));
        assert!(!enabled_for(Some("off")));
        assert!(supported(BUILD));
        assert!(supported(&BUILD.to_ascii_uppercase()));
        assert!(!supported(&"0".repeat(64)));
        assert!(!supported(""));
        assert!(!supported(&BUILD[1..]));
    }

    #[test]
    fn an_image_that_is_not_the_retail_one_is_left_untouched_and_the_hook_stays_inactive() {
        let image = vec![0u8; 0x0770_0000];
        // SAFETY: private zeroed test buffer covering checked RVAs.
        assert!(!unsafe { install_at(image.as_ptr() as usize, false) }.unwrap());
        assert_eq!(BASE.load(Ordering::Acquire), 0);
        assert!(image.iter().all(|&b| b == 0));
    }

    #[test]
    fn apply_bounds_forwards_return_value_when_inactive() {
        extern "win64" fn fake_bounds(_o: usize, _e: usize, _p: usize, scale: f32, mask: usize) -> usize {
            unsafe { (mask as *mut u16).write_unaligned(0x1F) };
            scale.to_bits() as usize
        }
        let mut mask = 0u16;
        // SAFETY: test-owned mask pointer; `BASE` is 0 so `apply_bounds` calls `fake_bounds` directly.
        let ret = unsafe { apply_bounds(fake_bounds, 0x100, 0x200, 0x300, 2.5, &raw mut mask as usize) };
        assert_eq!(ret, 2.5f32.to_bits() as usize);
        assert_eq!(mask, 0x1F);
    }

    #[test]
    #[ignore = "needs the game's program (HUSTLER_TEST_PROGRAM)"]
    fn tree_quality_sites_match_retail_pe() {
        let file = std::fs::read(std::env::var("HUSTLER_TEST_PROGRAM").expect("HUSTLER_TEST_PROGRAM")).unwrap();
        let info = darner_pe::ImageInfo::parse(&file).unwrap();
        let img_base = info.image_base as usize;
        let check = |rva: usize, want: &[u8]| {
            let off = info.rva_to_file_offset(rva as u32).unwrap() as usize;
            assert_eq!(&file[off..off + want.len()], want, "retail 1.0.2.1 tree_quality site +{rva:#x}");
        };

        // World + constant table checks.
        check(HANDOFF, &STOCK);
        check(ONE, &[0, 0, 128, 63]);
        check(0x0620_34B8, &[0, 0, 128, 63, 0, 0, 128, 63, 0, 0, 192, 63, 0, 0, 0, 64]);
        check(0x0556_43BE, &[0x48, 0x8B, 0x15, 0xB3, 0x22, 0x11, 2]);
        check(0x054E_4AE3, &[0xC5, 0xFA, 0xC2, 5, 0x34, 0x25, 0xAE, 0, 1]);

        // Function prologues & call-site arguments.
        check(LOOKUP, &[0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x8B, 0x05, 0x24, 0x56, 0x3E, 0x02]);
        check(SCALAR, &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53]);
        check(BOUNDS, &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53]);
        check(DRAW, &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20, 0xC5]);
        check(DRAW_ALT, &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x28]);
        check(0x0005_1BE1, &[0x48, 0x89, 0xCB]);
        check(0x0008_FE5E, &[0x48, 0x89, 0xCF]);
        check(0x0509_3273, &[0x49, 0x89, 0xCE]);
        check(0x0005_1C76, &UNIT_ARG);
        check(0x0008_FF16, &UNIT_ARG);
        check(0x0509_3F36, &UNIT_ARG);

        // Five call sites.
        check(0x0005_1C8C, &[0xE8, 0xCF, 0xEA, 0x05, 0x00]);
        check(0x0008_FF2C, &[0xE8, 0x2F, 0x08, 0x02, 0x00]);
        check(0x0509_3F4A, &[0xE8, 0x11, 0xC8, 0x01, 0xFB]);
        check(SHARED_BOUNDS_CALL, &[0xE8, 0x0A, 0x6F, 0x1A, 0xFB]);
        check(0x0557_9B17, &[0xE8, 0xC4, 0x44, 0xAF, 0xFA]);

        // Unrelocated vtable guard & target slots (preferred image base `0x140000000`).
        check(0x0646_D1E0, &(img_base + 0x04E6_56E0).to_le_bytes());
        check(0x0646_D850, &(img_base + 0x04E6_56E0).to_le_bytes());
        check(0x0646_DEB0, &(img_base + 0x04ED_F480).to_le_bytes());
        check(0x0646_D1E8, &(img_base + DRAW).to_le_bytes());
        check(0x0646_D858, &(img_base + DRAW).to_le_bytes());
        check(0x0646_DEB8, &(img_base + DRAW_ALT).to_le_bytes());
    }
}
