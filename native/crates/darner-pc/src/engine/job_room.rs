//! More room for the engine's jobs (4x expansion: 448 -> 1,792 places, plus 4x waited pool).
//!
//! Prevents the fatal `+0x54a19` / `+0x54d4e` abort when heavy streaming or character swaps flood the
//! engine's 448-slot job descriptor pool across concurrent worker threads.
//!
//! `SOLSTICE_JOB_ROOM=0` (`DARNER_JOB_ROOM=0` / `LARP_JOB_ROOM=0`): both pools keep stock sizes.
//! Adapted from Darner (trustno1-coder, commit `284e2daf`) & Tequila (GPL-3.0-or-later).

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::*};

const JOBS_AT: usize = 0x05B7_B100;
const JOBS_ASKS: [u8; 5] = [0xE8, 0x3B, 0x3E, 0x55, 0xFF];
const WAITED_AT: usize = 0x05B7_B080;
const WAITED_ASKS: [u8; 5] = [0xE8, 0xBB, 0x3E, 0x55, 0xFF];
const LIST: usize = 0x050C_EF40;
type Places = unsafe extern "system" fn(*const usize, u32, u32, u32) -> u32;

const TIMES: u32 = 4;
const QUEUE: u32 = 2000;
const HANDLE: u32 = 0x1_FFFE;

const JOBS: usize = 0x0764_A8F0;
const WAITED: usize = 0x098F_14E8;

static BASE: AtomicUsize = AtomicUsize::new(0);
static MOST: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];

fn room(own: u32, most: u32) -> u32 {
    own.saturating_mul(TIMES).min(most).max(own)
}

unsafe extern "system" fn jobs(list: *const usize, length: u32, name: u32, without: u32) -> u32 {
    // SAFETY: engine's own function with its exact arguments.
    room(unsafe { ask(list, length, name, without) }, QUEUE)
}

unsafe extern "system" fn waited(list: *const usize, length: u32, name: u32, without: u32) -> u32 {
    // SAFETY: as above.
    room(unsafe { ask(list, length, name, without) }, HANDLE - 1)
}

unsafe fn ask(list: *const usize, length: u32, name: u32, without: u32) -> u32 {
    // SAFETY: `install` stored base before engine runs; signature matches `LIST`.
    unsafe { std::mem::transmute::<usize, Places>(BASE.load(Acquire) + LIST)(list, length, name, without) }
}

#[allow(dead_code)]
pub(super) fn look() {
    let base = BASE.load(Relaxed);
    if base == 0 {
        return;
    }
    for (pool, most) in [JOBS, WAITED].into_iter().zip(&MOST) {
        // SAFETY: base saved in `install`.
        if let Some((used, _)) = unsafe { super::object_room::used(base, pool) } {
            most.fetch_max(used, Relaxed);
        }
    }
}

#[allow(dead_code)]
pub(crate) fn line() -> Option<String> {
    let base = BASE.load(Relaxed);
    if base == 0 {
        return None;
    }
    // SAFETY: base saved in `install`.
    let [jobs, waited] = [JOBS, WAITED].map(|pool| unsafe { super::object_room::used(base, pool) });
    let ((now, of), (held, room)) = (jobs?, waited?);
    let [most, held_most] = [&MOST[0], &MOST[1]].map(|m| m.load(Relaxed));
    Some(format!(
        "the engine's jobs written down: {now} of {of}, at most {} when a frame began; waited for: {held} of {room}, at most {}",
        most.max(now),
        held_most.max(held)
    ))
}

/// # Safety
/// The program of this build is mapped at `base` and nothing of it runs yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if !super::enabled_any(&["SOLSTICE_JOB_ROOM", "DARNER_JOB_ROOM", "LARP_JOB_ROOM"]) {
        tracing::info!("the engine: its jobs keep their own number of places (SOLSTICE_JOB_ROOM=0)");
        return Ok(());
    }
    BASE.store(base, Release);
    for (at, asks, ours) in [(WAITED_AT, &WAITED_ASKS, waited as *const () as usize), (JOBS_AT, &JOBS_ASKS, jobs as *const () as usize)] {
        // SAFETY: by contract; bytes are compared, and ours match the callee's ABI.
        match unsafe { darner_loader::call_site(base + at, asks, ours) } {
            Err(darner_loader::DetourError::OtherCode(_)) => {
                tracing::warn!("the engine: room for its jobs: +{at:#x} was already changed; keeping existing code");
                return Ok(());
            }
            done => done.map_err(|e| format!("the engine: room for its jobs at +{at:#x}: {e}"))?,
        }
    }
    tracing::info!("the engine: enlarged job descriptor & waited pools 4x (up to {QUEUE} jobs)");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pool_gets_more_places_and_never_fewer() {
        assert_eq!(room(448, QUEUE), 1792);
        assert_eq!(room(900, QUEUE), 2000);
        const { assert!(QUEUE < 2048) };
        assert_eq!(room(3000, QUEUE), 3000);
        assert_eq!(room(0, QUEUE), 0);
        assert_eq!(room(1024, HANDLE - 1), 4096);
        assert_eq!(room(100_000, HANDLE - 1), 0x1_FFFD);
        assert_eq!(room(u32::MAX, HANDLE - 1), u32::MAX);
    }

    #[test]
    fn both_places_ask_the_engines_list() {
        for (at, asks) in [(JOBS_AT, JOBS_ASKS), (WAITED_AT, WAITED_ASKS)] {
            assert_eq!(asks[0], 0xE8);
            let by = i32::from_le_bytes(asks[1..].try_into().unwrap());
            assert_eq!((at + 5).wrapping_add_signed(by as isize), LIST);
        }
    }
}
