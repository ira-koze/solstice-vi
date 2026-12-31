//! More room for the engine's list of what a frame may draw.
//!
//! The list (`0x940BFF0`) has 47,500 places of 32 bytes, and what appends to it (`0x25E6310`) looks at no limit. Right behind the last place lies the
//! list's own end (`0x957F170`): one thing too many writes over it, and the compactor (`0xD31110`) then swaps blocks through whatever the engine keeps
//! up to that address.
//!
//! Before the engine runs, the list moves to a 32 MiB block of ours with room for 22 times as many entries (with a `PAGE_NOACCESS` guard page at the end);
//! its cursor stays where it is. All 30 RIP-relative references and 10 positive pool displacements are relocated via `darner_loader::move_data`, and all
//! 7 negated reverse-offset fields (`NEGATED`, `pool - queue`) are verified before the move and patched atomically afterward.
//!
//! Ported from Macko/hustler-amd Beta 7 (`6c78810`, after Clancy 2.1's `scene_queue.rs`, GPL-3.0-or-later).
//! `DARNER_SCENE_QUEUE_ROOM=0` (or legacy `LARP_SCENE_QUEUE_ROOM=0`): keep the engine's own 47,500-entry queue.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

const SWITCH: &str = "DARNER_SCENE_QUEUE_ROOM";
const SWITCH_LEGACY: &str = "LARP_SCENE_QUEUE_ROOM";

/// The queue, the cursor right behind its last entry, and an entry's size.
const QUEUE: u32 = 0x940_BFF0;
const CURSOR: u32 = 0x957_F170;
const ENTRY: u32 = 0x20;
/// The entries the title has room for.
const STOCK: usize = 47_500;
const _: () = assert!((CURSOR - QUEUE) as usize == STOCK * ENTRY as usize);
/// The pool in front of the queue, and how far behind its start the queue is.
const POOL: u32 = 0x93F_6820;
const GAP: i32 = (QUEUE - POOL) as i32;
/// The instructions that address the queue by its own address.
const SITES: u32 = 30;

/// The entries there is room for: 32 MiB, 22 times the title's.
const ENTRIES: u32 = 1 << 20;
const ROOM: u32 = ENTRIES * ENTRY;
const PAGE: usize = 0x1000;

/// 32-bit fields that reach the queue from the pool, and their values: an
/// entry, its flags at +0Ch, its word at +18h.
const FIELDS: [(u32, i32); 10] = [
    (0x10E_0D36, GAP),
    (0x10E_0D3E, GAP),
    (0x25F_5512, GAP),
    (0x25F_551A, GAP),
    (0x3D7_5901, GAP),
    (0x3D7_7276, GAP),
    (0x547_C0BF, GAP),
    (0x220_117E, GAP + 0x18),
    (0x266_B929, GAP + 0x18),
    (0x547_BFF7, GAP + 0x0C),
];
/// 32-bit fields that take the way back, from an entry to its offset (`pool - queue = -GAP`).
const NEGATED: [(u32, i32); 7] = [
    (0x220_0F32, -GAP),
    (0x266_B8B4, -GAP),
    (0x3D7_58C0, -GAP),
    (0x3D7_58ED, -GAP),
    (0x3D7_71DB, -GAP),
    (0x546_C607, -GAP),
    (0x547_BF87, -GAP),
];

/// `push r14; push rsi; push rdi; push rbx`: the compactor, which takes the
/// frame's empty entries out.
const COMPACT: usize = 0xD3_1110;
const COMPACT_ENTRY: [u8; 5] = [0x41, 0x56, 0x56, 0x57, 0x53];
/// `sub rsp, 28h; lea rcx, [the pool]`: the reset at the frame's end.
const RESET: usize = 0xE4_9D00;
const RESET_ENTRY: [u8; 11] = [0x48, 0x83, 0xEC, 0x28, 0x48, 0x8D, 0x0D, 0x15, 0xCB, 0x5A, 0x08];

/// Where the queue is, in the image or in the block of ours, and its cursor.
static AT: AtomicUsize = AtomicUsize::new(0);
static CURSOR_AT: AtomicUsize = AtomicUsize::new(0);
/// The entries there is room for.
static HOLDS: AtomicUsize = AtomicUsize::new(STOCK);
/// True once [`room`] has successfully relocated the queue out of the title's image.
static RELOCATED: AtomicBool = AtomicBool::new(false);
/// The most entries seen, and the most the log has told of.
static MOST: AtomicU64 = AtomicU64::new(0);
static TOLD: AtomicU64 = AtomicU64::new(0);
/// The two functions as the title has them.
static COMPACTS: AtomicUsize = AtomicUsize::new(0);
static RESETS: AtomicUsize = AtomicUsize::new(0);

fn moved() -> darner_loader::Moved {
    darner_loader::Moved { rva: QUEUE, len: CURSOR - QUEUE, room: ROOM, sites: SITES, extra: &[], fields: &FIELDS }
}

/// Computes the relocated negated reverse-offset (`pool - home = old - delta`), returning `None` if out of `i32` range.
fn relocated_negated(old: i32, delta: i64) -> Option<i32> {
    i32::try_from(i64::from(old).checked_sub(delta)?).ok()
}

fn disabled() -> bool {
    std::env::var(SWITCH)
        .or_else(|_| std::env::var(SWITCH_LEGACY))
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"))
}

/// Active `(home, holds)` of the relocated visible-object queue (`None` when keeping the stock 47,500-entry array).
#[inline]
pub(super) fn range() -> Option<(usize, usize)> {
    RELOCATED.load(Ordering::Acquire).then(|| (AT.load(Ordering::Acquire), HOLDS.load(Ordering::Acquire)))
}

/// Gives the queue its room. Without it the engine has its own, which is no reason not to start.
///
/// # Safety
/// The program of this build is mapped at `base`; nothing of it runs yet and nothing in it is changed (a detour's copy of an instruction would keep the
/// old address).
pub unsafe fn room(base: usize) {
    AT.store(base + QUEUE as usize, Ordering::Release);
    CURSOR_AT.store(base + CURSOR as usize, Ordering::Release);
    if disabled() {
        tracing::info!("the engine: its list of what to draw keeps its room for {STOCK} things ({SWITCH}=0)");
        return;
    }
    // Pre-verify every `NEGATED` 32-bit displacement matches before touching the image.
    for &(rva, expected) in &NEGATED {
        // SAFETY: read-only check of mapped build code bytes before any patches.
        let found = unsafe { ((base + rva as usize) as *const i32).read_unaligned() };
        if found != expected {
            tracing::warn!(rva = format_args!("{rva:#x}"), found, expected, "the engine: scene queue negated field mismatch; keeping stock {STOCK} entries");
            return;
        }
    }
    // SAFETY: by contract.
    match unsafe { darner_loader::move_data(base, &[moved()]) } {
        Ok(homes) => {
            let home = homes[0];
            let delta = (home as i128 - (base + QUEUE as usize) as i128) as i64;
            for &(rva, old) in &NEGATED {
                let Some(new) = relocated_negated(old, delta) else {
                    tracing::error!(rva = format_args!("{rva:#x}"), delta, "the engine: scene queue negated displacement overflowed i32");
                    return;
                };
                // SAFETY: pre-verified 4-byte immediate inside mapped code, no title thread runs yet.
                if let Err(e) = unsafe { darner_loader::patch(base + rva as usize, &old.to_le_bytes(), &new.to_le_bytes()) } {
                    tracing::error!(rva = format_args!("{rva:#x}"), %e, "the engine: scene queue negated field patch failed");
                    return;
                }
            }
            fence_off(last_page(home));
            AT.store(home, Ordering::Release);
            HOLDS.store((last_page(home) - home) / ENTRY as usize, Ordering::Release);
            RELOCATED.store(true, Ordering::Release);
            tracing::info!("the engine: its list of what to draw has room for {} things, not {STOCK}", HOLDS.load(Ordering::Relaxed));
        }
        Err(e) => tracing::warn!("the engine: its list of what to draw keeps its room for {STOCK} things: {e}"),
    }
}

/// The last whole page of the room of a queue at `home`.
fn last_page(home: usize) -> usize {
    (home + ROOM as usize) / PAGE * PAGE - PAGE
}

/// Takes all access from the page at `page`.
fn fence_off(page: usize) {
    use windows_sys::Win32::System::Memory::{PAGE_NOACCESS, VirtualProtect};
    let mut old = 0;
    // SAFETY: a whole page inside the block of ours, which nothing has been given an address in yet.
    if unsafe { VirtualProtect(page as *const _, PAGE, PAGE_NOACCESS, &mut old) } == 0 {
        tracing::warn!("the engine: the end of its list of what to draw is not fenced off");
    }
}

/// Counts the entries where they are most: ahead of the compactor and of the reset.
///
/// # Safety
/// See [`super::install`]; after [`room`].
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if AT.load(Ordering::Acquire) == 0 {
        AT.store(base + QUEUE as usize, Ordering::Release);
        CURSOR_AT.store(base + CURSOR as usize, Ordering::Release);
    }
    for (rva, entry, rip, hook, original) in [
        (COMPACT, &COMPACT_ENTRY[..], &[][..], compacting as *const () as usize, &COMPACTS),
        (RESET, &RESET_ENTRY[..], &[7usize][..], resetting as *const () as usize, &RESETS),
    ] {
        // SAFETY: by contract; functions without arguments, whose first bytes are compared.
        unsafe { darner_loader::detour(base + rva, entry, rip, hook, original) }.map_err(|e| format!("the engine: its list of what to draw at +{rva:#x}: {e}"))?;
    }
    Ok(())
}

extern "system" fn compacting() -> usize {
    look();
    // SAFETY: the function as it was: no arguments.
    let original: extern "system" fn() -> usize = unsafe { std::mem::transmute(COMPACTS.load(Ordering::Acquire)) };
    original()
}

extern "system" fn resetting() -> usize {
    look();
    // SAFETY: the function as it was: no arguments.
    let original: extern "system" fn() -> usize = unsafe { std::mem::transmute(RESETS.load(Ordering::Acquire)) };
    original()
}

/// The entries between the queue's start and its cursor; none before the
/// title has set the cursor.
fn entries(at: usize, cursor: usize) -> u64 {
    (cursor.saturating_sub(at) / ENTRY as usize) as u64
}

/// How many more entries than last told make a new line: twenty lines up
/// to the title's room, few past it.
fn worth_telling(most: u64, told: u64) -> bool {
    let step = if most > STOCK as u64 { 10_000 } else { 2_500 };
    most >= told + step || (most > STOCK as u64 && told <= STOCK as u64)
}

fn look() {
    // SAFETY: a word of the title's image, written with locked adds.
    let cursor = unsafe { (*(CURSOR_AT.load(Ordering::Relaxed) as *const AtomicUsize)).load(Ordering::Relaxed) };
    let now = entries(AT.load(Ordering::Relaxed), cursor);
    if now > MOST.fetch_max(now, Ordering::Relaxed) && worth_telling(now, TOLD.load(Ordering::Relaxed)) {
        TOLD.store(now, Ordering::Relaxed);
        tell(now, HOLDS.load(Ordering::Relaxed) as u64);
    }
}

#[cold]
fn tell(most: u64, holds: u64) {
    let of = most * 100 / STOCK as u64;
    if most > holds {
        tracing::error!(
            "the engine: {most} things on its list of what to draw, which has room for {holds}: they lie over other things of the engine's, and it will likely end (without {SWITCH}=0 there is more room)"
        );
    } else if most > STOCK as u64 {
        tracing::warn!("the engine: {most} things to draw in a frame, more than the {STOCK} it has room for by itself ({of} %)");
    } else {
        tracing::info!("the engine: up to {most} things to draw in a frame, {of} % of the {STOCK} it has room for by itself");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_room_is_the_titles_and_more_and_its_end_is_a_page_of_its_own() {
        assert_eq!(GAP, 0x1_57D0);
        assert_eq!(QUEUE % 64, 0x30);
        let home = 0x1_5000_0030;
        let end = last_page(home);
        assert!(end.is_multiple_of(PAGE));
        assert!(end + PAGE <= home + ROOM as usize);
        assert!((end - home) / ENTRY as usize > 20 * STOCK);
        const { assert!(ENTRIES / 64 + ENTRIES / 128 < 131_071 / 4) };
    }

    #[test]
    fn entries_are_counted_from_the_queues_start() {
        assert_eq!(entries(0x1000, 0), 0);
        assert_eq!(entries(0x1000, 0x1000), 0);
        assert_eq!(entries(0x1000, 0x1000 + 47_500 * 0x20), 47_500);
    }

    #[test]
    fn the_log_tells_of_steps_and_of_the_titles_room_passed() {
        assert!(!worth_telling(2_499, 0));
        assert!(worth_telling(2_500, 0));
        assert!(!worth_telling(47_500, 46_000));
        assert!(worth_telling(47_501, 46_000));
        assert!(!worth_telling(50_100, 47_501));
        assert!(worth_telling(57_501, 47_501));
    }

    #[test]
    fn wave13_negated_displacement_math_maps_relocated_queue_back_to_pool() {
        let base: i64 = 0x0000_7FF6_0000_0000;
        let pool = base + i64::from(POOL);
        let queue = base + i64::from(QUEUE);
        for delta in [0x1000_0000i64, -0x2000_0000i64, 0x0500_0000i64] {
            let home = queue + delta;
            let new_neg = relocated_negated(-GAP, delta).expect("fits in i32");
            assert_eq!(home + i64::from(new_neg), pool, "home + new_neg must land exactly on pool");
        }
        assert!(relocated_negated(-GAP, i64::from(i32::MAX) * 2).is_none());
    }

    #[test]
    fn wave13_1_range_is_none_until_relocated() {
        assert_eq!(range(), None);
    }
}
