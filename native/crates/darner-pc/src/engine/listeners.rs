//! Serializes concurrent listener removal (`+0x54025C0`) vs target destruction (`+0x87D530`).
//!
//! When a target object is destroyed on one thread it empties its listener list under its lock
//! (`+0x7C`), releases the lock, and frees the list backing. A listener detaching concurrently on
//! another thread that already cached the target pointer acquires `+0x7C` and walks freed memory
//! (crashing at `+0x5402613`).
//!
//! Ported from `Macko/hustler-amd` PR #108 (`2e944125`, GPL-3.0-or-later).
//! Opt-out: `DARNER_PC_LISTENERS=0` or `SOLSTICE_LISTENERS=0`.
use std::cell::Cell;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::*};
use std::time::{Duration, Instant};

use darner_game::hooks::Function;

type Leave = unsafe extern "system" fn(usize, usize);
type End = unsafe extern "system" fn(usize) -> usize;
static LEAVE: AtomicUsize = AtomicUsize::new(0);
static END: AtomicUsize = AtomicUsize::new(0);

const LISTENS_TO: usize = 8;
static HELD: [AtomicUsize; 256] = [const { AtomicUsize::new(0) }; 256];
const LONG: Duration = Duration::from_millis(100);

thread_local! {
    static HOLDS: Cell<bool> = const { Cell::new(false) };
}

static WAITED: AtomicU64 = AtomicU64::new(0);
static IN_VAIN: AtomicU64 = AtomicU64::new(0);
static TOO_LATE: AtomicU64 = AtomicU64::new(0);

fn place(thing: usize) -> &'static AtomicUsize {
    &HELD[(thing >> 4 ^ thing >> 12) % HELD.len()]
}

fn alone<T>(place: &AtomicUsize, thing: usize, long: Duration, f: impl FnOnce() -> T) -> T {
    if HOLDS.get() {
        return f();
    }
    let ours = take(place, thing, long);
    HOLDS.set(true);
    let out = f();
    HOLDS.set(false);
    if ours {
        place.store(0, Release);
    }
    out
}

fn take(place: &AtomicUsize, thing: usize, long: Duration) -> bool {
    let free = || place.compare_exchange(0, thing, AcqRel, Acquire).is_ok();
    if free() {
        return true;
    }
    WAITED.fetch_add(1, Relaxed);
    let since = Instant::now();
    for n in 0_u32.. {
        if n < 64 {
            std::hint::spin_loop();
        } else if since.elapsed() < long {
            std::thread::yield_now();
        } else {
            break;
        }
        if free() {
            return true;
        }
    }
    IN_VAIN.fetch_add(1, Relaxed);
    false
}

unsafe extern "system" fn leave(thing: usize, who: usize) {
    alone(place(thing), thing, LONG, || {
        // SAFETY: `who` is valid for the duration of this engine call; `+LISTENS_TO` may be cleared concurrently on destruction.
        let still = unsafe { AtomicUsize::from_ptr((who + LISTENS_TO) as *mut usize) }.load(Acquire);
        if still != thing {
            TOO_LATE.fetch_add(1, Relaxed);
            return;
        }
        // SAFETY: original engine leave function; `thing` cannot be destroyed while `place(thing)` is held.
        unsafe { std::mem::transmute::<usize, Leave>(LEAVE.load(Acquire))(thing, who) }
    });
}

unsafe extern "system" fn end(thing: usize) -> usize {
    // SAFETY: original engine destructor.
    alone(place(thing), thing, LONG, || unsafe {
        std::mem::transmute::<usize, End>(END.load(Acquire))(thing)
    })
}

pub(crate) fn line() -> Option<String> {
    let [waited, vain, late] = [&WAITED, &IN_VAIN, &TOO_LATE].map(|n| n.load(Relaxed));
    (waited + late > 0).then(|| {
        format!("the engine: listener-list UAF guard: {waited} waits ({vain} timed out), {late} late detaches skipped")
    })
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    const WHAT: &str = "listener-list UAF guard";
    if !super::enabled_any(&["DARNER_PC_LISTENERS", "SOLSTICE_LISTENERS", "LARP_PC_LISTENERS"]) {
        tracing::info!("the engine: listener-list UAF guard disabled (DARNER_PC_LISTENERS=0)");
        return Ok(());
    }
    const LEAVES: Function = Function {
        rva: 0x540_25C0,
        entry: &[0x50, 0x41, 0xB8, 1, 0, 0, 0, 0x31, 0xC0, 0xF0, 0x44, 0x0F, 0xB1, 0x41, 0x7C],
        rip_relative: &[],
    };
    const ENDS: Function = Function {
        rva: 0x87_D530,
        entry: &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x8D, 0x05, 0xF0, 0xD5, 0xAB, 0x05],
        rip_relative: &[12],
    };
    // SAFETY: by contract; signatures verified against retail 1.0.2.1.
    unsafe {
        super::before(base, &LEAVES, leave as *const () as usize, &LEAVE, WHAT)?;
        super::before(base, &ENDS, end as *const () as usize, &END, WHAT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static LISTS: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];
    static READ_WHAT_WAS_GONE: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn concurrent_leave_and_end_never_reads_freed_list() {
        unsafe extern "system" fn leaves(thing: usize, who: usize) {
            let (list, listens) = unsafe {
                (
                    AtomicUsize::from_ptr(thing as *mut usize),
                    AtomicUsize::from_ptr((who + LISTENS_TO) as *mut usize),
                )
            };
            for _ in 0..50 {
                READ_WHAT_WAS_GONE.fetch_add(u64::from(list.load(SeqCst) == 0), SeqCst);
                std::hint::spin_loop();
            }
            listens.store(0, SeqCst);
        }
        unsafe extern "system" fn ends(thing: usize) -> usize {
            unsafe {
                AtomicUsize::from_ptr(LISTS[1].load(SeqCst) as *mut usize).store(0, SeqCst);
                AtomicUsize::from_ptr(thing as *mut usize).store(0, SeqCst);
            }
            7
        }
        LEAVE.store(leaves as *const () as usize, SeqCst);
        END.store(ends as *const () as usize, SeqCst);
        for _ in 0..1000 {
            let list = AtomicUsize::new(1);
            let who = [AtomicUsize::new(0), AtomicUsize::new(0)];
            let thing = list.as_ptr() as usize;
            who[1].store(thing, SeqCst);
            LISTS[1].store(who[1].as_ptr() as usize, SeqCst);
            let both = std::sync::Barrier::new(2);
            std::thread::scope(|s| {
                s.spawn(|| {
                    both.wait();
                    unsafe { leave(thing, who.as_ptr() as usize) };
                });
                both.wait();
                assert_eq!(unsafe { end(thing) }, 7);
            });
            assert_eq!((who[1].load(SeqCst), place(thing).load(SeqCst)), (0, 0));
        }
        assert_eq!(READ_WHAT_WAS_GONE.load(SeqCst), 0);
    }

    #[test]
    fn reentrant_holder_does_not_deadlock() {
        let slot = AtomicUsize::new(0);
        assert_eq!(alone(&slot, 16, Duration::from_secs(60), || alone(&slot, 16, Duration::from_secs(60), || 3)), 3);
        assert_eq!((HOLDS.get(), slot.into_inner()), (false, 0));
    }

    #[test]
    fn stuck_holder_times_out_cleanly() {
        let slot = AtomicUsize::new(32);
        assert_eq!(alone(&slot, 16, Duration::from_millis(2), || 3), 3);
        assert_eq!((HOLDS.get(), slot.into_inner()), (false, 32));
    }
}
