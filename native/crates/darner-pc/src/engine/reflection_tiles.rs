//! The second list of tiles for the reflections keeps buffers of its own.
//!
//! The engine makes its reflections' pictures and buffers anew whenever a quality changes, each from the object its slot holds (+0x1eea9e0). Light
//! gathered at the screen's size (the finest quality) needs only one of the two lists of tiles, and the second one's slots get the first one's
//! buffers and views (+0x1eece61). At the next lower quality the engine made the second list from what its slots held, which was the first one's: both
//! lists in one buffer, or the first one's given up under it, and reflections broke into squares until the next start. So before the engine makes
//! them, the second list gets back what it had of its own.
//!
//! Two things are other than there. The function is called on frames on which it makes nothing, too: then the slots stay as they are, or the second list
//! would be left without what it shares. And car paint at the full size ([`super::reflections`]) shares its slot in the second finest quality already:
//! it has to look at the same call, so there is one hook for both.
//!
//! Ported from VODKA 0.9.0 (`apps/larp/src/hooks.rs`, `reflection_tiles`), found and made there by man4red, and Macko/hustler-amd Beta 6 (`2bc16e98`);
//! GPL-3.0-or-later.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering::*};

use darner_game::hooks::{Hooks, ReflectionTiles};

type Slots = [AtomicUsize; ReflectionTiles::KINDS];

/// The engine's function that makes them.
static SETUP: AtomicUsize = AtomicUsize::new(0);
/// Where the slots are: of the first list and of the second, buffers and then views.
static AT: OnceLock<[(usize, usize); 2]> = OnceLock::new();
/// What the second list has of its own while its slots hold what is the first one's.
static OWN: [Slots; 2] = [const { [const { AtomicUsize::new(0) }; ReflectionTiles::KINDS] }; 2];

/// Runs `setup` with every slot of `second` that holds the object of the same slot of `first` given back what it held before that, or nothing. What
/// `setup` takes out of `second` for the first one's goes to `own`. How many were shared.
fn with_own(lists: &[(&Slots, &Slots, &Slots)], setup: impl FnOnce()) -> usize {
    let each = || lists.iter().flat_map(|&(first, second, own)| first.iter().zip(second).zip(own));
    let shares = |a: &AtomicUsize, b: &AtomicUsize| {
        let object = b.load(Relaxed);
        object != 0 && object == a.load(Relaxed)
    };
    let mut shared = 0;
    for ((a, b), own) in each() {
        if shares(a, b) {
            b.store(own.swap(0, Relaxed), Relaxed);
            shared += 1;
        }
    }
    let before: Vec<usize> = each().map(|((_, b), _)| b.load(Relaxed)).collect();
    setup();
    for (((a, b), own), before) in each().zip(before) {
        if before != 0 && shares(a, b) {
            own.store(before, Relaxed);
        }
    }
    shared
}

/// `setup`, which makes something only if `now`; `keeps`: with what the second list has of its own.
fn around(now: bool, keeps: bool, lists: &[(&Slots, &Slots, &Slots)], setup: impl FnOnce()) -> usize {
    if now && keeps {
        return with_own(lists, setup);
    }
    setup();
    0
}

/// What slot `i` of the second list (its buffers, a gap, its views) has of its own, for the engine to give back in place of what it shares, or nothing.
pub(super) fn own_of(i: usize) -> u64 {
    OWN[i / 4].get(i % 4).map_or(0, |own| own.swap(0, Relaxed) as u64)
}

/// `DARNER_REFLECTION_TILES=0`: the lists are as the engine has them.
fn keeps() -> bool {
    static KEEPS: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var("DARNER_REFLECTION_TILES").map_or(true, |v| v.trim() != "0"));
    *KEEPS
}

extern "system" fn made(reset: usize) {
    // SAFETY: the function whose place this took, with its own argument.
    let engines: extern "system" fn(usize) = unsafe { std::mem::transmute(SETUP.load(Acquire)) };
    let Some(at) = AT.get() else { return engines(reset) };
    // SAFETY: the engine's function is about to run with this argument, on this thread.
    let now = unsafe { super::reflections::makes(reset) };
    // SAFETY: pointers of the engine's own data, `KINDS` side by side, which only this function of its writes, on the thread that is here.
    let slots = |address: usize| unsafe { &*(address as *const Slots) };
    let lists = [0, 1].map(|i| (slots(at[i].0), slots(at[i].1), &OWN[i]));
    let shared = around(now, keeps(), &lists, || engines(reset));
    if shared != 0 {
        tracing::info!("the engine: {shared} slots of the reflections' second list of tiles got their own objects back");
    }
}

/// After [`super::reflections`].
///
/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize, hooks: &'static Hooks) -> Result<(), String> {
    const WHAT: &str = "the reflections' lists of tiles";
    super::reflections::knows(base);
    if !keeps() && !super::reflections::looks() {
        return Ok(());
    }
    let tiles = super::known(hooks.reflection_tiles.as_ref(), WHAT)?;
    AT.set(tiles.slots.map(|(first, second)| (base + first, base + second))).map_err(|_| format!("the engine: {WHAT} are changed already"))?;
    // SAFETY: by contract; the function takes one pointer and answers nothing.
    unsafe { super::before(base, &tiles.setup, made as *const () as usize, &SETUP, WHAT) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slots() -> Slots {
        [const { AtomicUsize::new(0) }; ReflectionTiles::KINDS]
    }

    fn values(of: &Slots) -> [usize; ReflectionTiles::KINDS] {
        of.each_ref().map(|v| v.load(Relaxed))
    }

    /// The engine's: each list from the object in its slot or a new one; at the screen's size the second slots get what the first ones have.
    fn engine(first: &Slots, second: &Slots, full: bool, next: &AtomicUsize) {
        for (a, b) in first.iter().zip(second) {
            for slot in [a, b] {
                if slot.load(Relaxed) == 0 && !(full && std::ptr::eq(slot, b)) {
                    slot.store(next.fetch_add(0x10, Relaxed), Relaxed);
                }
            }
            if full {
                b.store(a.load(Relaxed), Relaxed);
            }
        }
    }

    #[test]
    fn the_second_list_keeps_its_own_over_a_quality_that_needs_one() {
        let (first, second, own, next) = (slots(), slots(), slots(), AtomicUsize::new(0x100));
        let run = |full| with_own(&[(&first, &second, &own)], || engine(&first, &second, full, &next));
        assert_eq!(run(false), 0);
        let (a, b) = (values(&first), values(&second));
        assert!(a.iter().all(|v| !b.contains(v)));
        for _ in 0..3 {
            assert_eq!(run(true), 0);
            assert_eq!((values(&second), values(&own)), (a, b));
            // Once more at the same quality.
            assert_eq!(run(true), 3);
            assert_eq!((values(&second), values(&own)), (a, b));
            assert_eq!(run(false), 3);
            assert_eq!((values(&first), values(&second), values(&own)), (a, b, [0; 3]));
        }
        // None was made or lost on the way.
        assert_eq!(next.load(Relaxed), 0x100 + 6 * 0x10);
    }

    #[test]
    fn a_start_at_the_finest_quality_gets_a_second_list_after_it() {
        let (first, second, own, next) = (slots(), slots(), slots(), AtomicUsize::new(0x100));
        let run = |full| with_own(&[(&first, &second, &own)], || engine(&first, &second, full, &next));
        assert_eq!(run(true), 0);
        assert_eq!(run(false), 3);
        assert!(values(&first).iter().zip(values(&second)).all(|(a, b)| *a != b));
    }

    #[test]
    fn a_call_that_makes_nothing_leaves_what_is_shared() {
        let (first, second, own, next) = (slots(), slots(), slots(), AtomicUsize::new(0x100));
        let lists = [(&first, &second, &own)];
        around(true, true, &lists, || engine(&first, &second, false, &next));
        let b = values(&second);
        around(true, true, &lists, || engine(&first, &second, true, &next));
        assert_eq!((values(&second), values(&own)), (values(&first), b));
        assert_eq!(around(false, true, &lists, || ()), 0);
        assert_eq!((values(&second), values(&own)), (values(&first), b));
        // Switched off, the engine finds what it left.
        assert_eq!(around(true, false, &lists, || assert_eq!(values(&second), values(&first))), 0);
    }

    #[test]
    fn what_the_second_list_has_of_its_own_is_given_back_once() {
        OWN[0][1].store(0x40, Relaxed);
        OWN[1][2].store(0x50, Relaxed);
        assert_eq!([0, 1, 2, 3, 4, 5, 6, 7].map(own_of), [0, 0x40, 0, 0, 0, 0, 0x50, 0]);
        assert_eq!([1, 6].map(own_of), [0, 0]);
    }

    #[test]
    fn car_paint_looks_at_the_same_function_and_slots() {
        let tiles = super::super::places().unwrap().reflection_tiles.as_ref().expect("this build's");
        super::super::reflections::tests::is_beside(tiles);
    }

    #[test]
    fn the_slots_lie_apart() {
        let tiles = super::super::places().unwrap().reflection_tiles.as_ref().expect("this build's");
        let mut all = tiles.slots.map(|(a, b)| [a, b]).concat();
        all.sort_unstable();
        assert!(all.iter().all(|at| at % 8 == 0));
        assert!(all.windows(2).all(|w| w[1] - w[0] >= ReflectionTiles::KINDS * 8));
    }
}
