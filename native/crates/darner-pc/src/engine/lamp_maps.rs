//! Keep shadow-casting local lamps in stable shadow-map atlas slots across frames.
//!
//! At `+0x1518430` the engine ranks local lamps wanting a shadow map and sorts them at
//! `+0x151942C` (`SORT = +0x67948B8`) before assigning up to 16 shadow maps (`+0x6ADD8F4`).
//! Two issues cause blinking/swimming local shadows when moving or turning:
//! 1. When all 16 slots are full, a transient lamp can push an actively-drawn moving-object lamp
//!    out of the top 16 for a single frame (its shadow disappears and returns next frame).
//! 2. When two active lamps swap sort order (~700 times every 2 minutes), they swap shadow-map
//!    atlas slots, causing temporal filters reading last frame's slot to sample another lamp!
//!
//! This hook (1) keeps lamps drawn on the previous frame in front when slots are scarce (up to
//! `PATIENCE = 30` frames so waiting lamps never starve) and (2) preserves active lamps' relative
//! slot order from the previous frame (`stay`).
//!
//! Ported from `diesel/cobalt` v1.0.1 (`937aaafd`, `engine/lamp_maps.rs`, GPL-3.0-or-later).
//! Opt-out: `DARNER_LAMP_MAPS=0` (disables both), `DARNER_LAMP_KEEP=0`, `DARNER_LAMP_PLACE=0`.
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, PoisonError};

const SORTS: (usize, [u8; 6]) = (0x151_942C, [0xFF, 0x15, 0x86, 0xB4, 0x27, 0x05]);
const SORT: usize = 0x679_48B8;
const MAPS: usize = 0x84B_E240;
const MOST: usize = 20;
const MAP: usize = 0x2F0;
const LAMP: usize = 0x238;
const MARKS: usize = 0x240;
const PLACES: usize = 0x6AD_D8F4;

const WANTS: u32 = 0x806;
const FINISHED: u32 = 0x400;
const TAKEN: usize = 4;
const PATIENCE: u32 = 30;
const LAMPS: usize = 384;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct Line {
    rank: f32,
    away: f32,
    marks: u32,
    lamp_at: u16,
    map_at: i16,
    seen: [u8; 8],
    lamp: u64,
}

impl Line {
    fn must(&self) -> bool {
        self.marks & WANTS != 0 && self.marks & FINISHED == 0
    }
}

#[derive(Clone, Copy, Debug)]
struct Known {
    lamp: u64,
    run: u32,
    last: u64,
}

#[derive(Default)]
struct Keeps {
    turn: u64,
    known: Vec<Known>,
    waits: Vec<(u64, u64, u64)>,
    gaps: u64,
    held: u64,
    wanted: usize,
}

static BASE: AtomicUsize = AtomicUsize::new(0);
static KEEP_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
static PLACE_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
static KEEPS: Mutex<Keeps> = Mutex::new(Keeps {
    turn: 0,
    known: Vec::new(),
    waits: Vec::new(),
    gaps: 0,
    held: 0,
    wanted: 0,
});
static CHANGED: AtomicU64 = AtomicU64::new(0);

impl Keeps {
    fn frame(&mut self, drawn: &[u64]) -> Vec<(u64, u64, u32)> {
        self.turn += 1;
        let turn = self.turn;
        let mut back = Vec::new();
        for &lamp in drawn {
            match self.known.iter_mut().find(|k| k.lamp == lamp) {
                Some(k) if k.last == turn => {}
                Some(k) if k.last + 1 == turn => (k.run, k.last) = (k.run + 1, turn),
                Some(k) => {
                    let out = turn - k.last - 1;
                    if out <= 3 && k.run >= 5 {
                        back.push((lamp, out, k.run));
                    }
                    (k.run, k.last) = (1, turn);
                }
                None => self.known.push(Known { lamp, run: 1, last: turn }),
            }
        }
        self.known.retain(|k| k.last + 8 >= turn);
        back
    }

    fn had(&self, lamp: u64) -> bool {
        self.known.iter().any(|k| k.lamp == lamp && k.last == self.turn)
    }

    fn order(&mut self, lines: &mut [Line], places: usize) -> usize {
        let room = places.saturating_sub(TAKEN);
        self.wanted = lines.iter().filter(|l| l.marks & WANTS != 0).count();
        if self.wanted <= room {
            self.waits.clear();
            return 0;
        }
        let turn = self.turn;
        let first: Vec<bool> = lines
            .iter()
            .map(|l| {
                l.must()
                    && (self.had(l.lamp)
                        || self.waits.iter().any(|w| w.0 == l.lamp && w.1 + u64::from(PATIENCE) <= turn))
            })
            .collect();
        let lost = first.iter().enumerate().filter(|&(i, &f)| f && i >= places).count();
        for (l, _) in lines.iter().zip(&first).filter(|(l, f)| l.must() && !**f) {
            match self.waits.iter_mut().find(|w| w.0 == l.lamp) {
                Some(w) => w.2 = turn,
                None => self.waits.push((l.lamp, turn, turn)),
            }
        }
        self.waits.retain(|w| w.2 == turn);
        let (front, behind): (Vec<_>, Vec<_>) = lines.iter().copied().zip(first).partition(|(_, f)| *f);
        lines.iter_mut().zip(front.into_iter().chain(behind)).for_each(|(to, (l, _))| *to = l);
        lost
    }
}

fn stay(lines: &mut [Line], places: usize, had: &[u64], only_count: bool) -> usize {
    let at: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.marks & WANTS != 0)
        .map(|(i, _)| i)
        .take(places)
        .collect();
    let place = |l: &Line| had.iter().position(|&h| h == l.lamp).unwrap_or(usize::MAX);
    let mut sorted: Vec<Line> = at.iter().map(|&i| lines[i]).collect();
    let turned = |of: &[Line]| of.windows(2).filter(|w| w[0].must() == w[1].must() && place(&w[0]) > place(&w[1])).count();
    let changed = turned(&sorted);
    if changed > 0 && !only_count {
        sorted.sort_by_key(|l| (!l.must(), place(l)));
        at.iter().zip(sorted).for_each(|(&i, l)| lines[i] = l);
    }
    changed
}

type Sort = unsafe extern "system" fn(*mut Line, usize, usize, usize);

unsafe extern "system" fn sorts(lines: *mut Line, count: usize, size: usize, by: usize) {
    let base = BASE.load(Relaxed);
    // SAFETY: original sort function from the title IAT with the caller's arguments.
    unsafe { ((base + SORT) as *const Sort).read()(lines, count, size, by) };
    if size != size_of::<Line>() || count > LAMPS || lines.is_null() || !lines.is_aligned() {
        return;
    }
    // SAFETY: engine shadow-map table read before the caller writes this frame's entries.
    let drawn: Vec<u64> = (0..MOST)
        .filter_map(|i| unsafe {
            let map = base + MAPS + i * MAP;
            let marks = ((map + MARKS) as *const u32).read();
            (marks & 1 != 0 && marks & FINISHED == 0).then(|| ((map + LAMP) as *const u64).read())
        })
        .collect();
    // SAFETY: engine constant/config byte for shadow-map slot cap.
    let places = usize::from(unsafe { ((base + PLACES) as *const u8).read() });
    let mut keeps = KEEPS.lock().unwrap_or_else(PoisonError::into_inner);
    let back = keeps.frame(&drawn);
    // SAFETY: caller's stack slice of `count` sorted `Line` entries.
    let lines = unsafe { std::slice::from_raw_parts_mut(lines, count) };
    if !back.is_empty() {
        keeps.gaps += back.len() as u64;
    }
    if KEEP_ON.load(Relaxed) {
        let lost = keeps.order(lines, places);
        if lost > 0 {
            keeps.held += lost as u64;
        }
    } else {
        keeps.wanted = lines.iter().filter(|l| l.marks & WANTS != 0).count();
    }
    // SAFETY: as above.
    let had: Vec<u64> = (0..MOST)
        .map(|i| unsafe {
            let map = base + MAPS + i * MAP;
            if ((map + MARKS) as *const u32).read() & 1 != 0 {
                ((map + LAMP) as *const u64).read()
            } else {
                0
            }
        })
        .collect();
    let only_count = !PLACE_ON.load(Relaxed);
    if stay(lines, places, &had, only_count) > 0 {
        CHANGED.fetch_add(1, Relaxed);
    }
}

pub(crate) fn line() -> Option<String> {
    let changed = CHANGED.load(Relaxed);
    let (held, gaps) = {
        let k = KEEPS.lock().unwrap_or_else(PoisonError::into_inner);
        (k.held, k.gaps)
    };
    (changed + held + gaps > 0).then(|| {
        format!(
            "the engine: stable local lamp shadow slots: {changed} frames prevented slot swaps, {held} turns preserved, {gaps} brief gaps"
        )
    })
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if !super::enabled_any(&["DARNER_LAMP_MAPS", "SOLSTICE_LAMP_MAPS"]) {
        tracing::info!("the engine: stable local lamp shadow slots disabled (DARNER_LAMP_MAPS=0)");
        return Ok(());
    }
    KEEP_ON.store(super::enabled_any(&["DARNER_LAMP_KEEP", "SOLSTICE_LAMP_KEEP"]), Relaxed);
    PLACE_ON.store(super::enabled_any(&["DARNER_LAMP_PLACE", "SOLSTICE_LAMP_PLACE"]), Relaxed);
    let at = base + SORTS.0;
    darner_loader::near_data(at, 8)
        .and_then(|near| {
            // SAFETY: 8 bytes allocated within RIP-relative reach; original 6-byte indirect call verified before patching.
            unsafe {
                (near as *mut usize).write_unaligned(sorts as *const () as usize);
                let away = i32::try_from(near as i64 - (at + 6) as i64).map_err(|_| darner_loader::DetourError::NoRoom(at))?;
                let mut new = SORTS.1;
                new[2..].copy_from_slice(&away.to_le_bytes());
                BASE.store(base, Relaxed);
                darner_loader::patch(at, &SORTS.1, &new)
            }
        })
        .map_err(|e| format!("stable local lamp shadow slots at +{:#x}: {e}", SORTS.0))?;
    tracing::info!("the engine: stable local lamp shadow-map slots installed (DARNER_LAMP_MAPS=0 to disable)");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(lamp: u64, marks: u32) -> Line {
        Line { rank: 1.0, away: 1.0, marks, lamp_at: 0, map_at: 0, seen: [0; 8], lamp }
    }

    #[test]
    fn line_layout_and_sort_iat_displacement_match_1021() {
        assert_eq!(
            (size_of::<Line>(), std::mem::offset_of!(Line, marks), std::mem::offset_of!(Line, map_at), std::mem::offset_of!(Line, lamp)),
            (32, 8, 14, 24)
        );
        let away = i32::from_le_bytes(SORTS.1[2..].try_into().unwrap());
        assert_eq!((SORTS.0 + 6).wrapping_add_signed(away as isize), SORT);
    }

    #[test]
    fn previously_drawn_lamps_keep_slots_and_order() {
        let mut k = Keeps::default();
        let old: Vec<u64> = (1..=16).collect();
        k.frame(&old);
        let mut lines: Vec<Line> = std::iter::once(99).chain(1..=16).map(|l| line(l, 4)).collect();
        assert_eq!(k.order(&mut lines, 16), 1);
        assert_eq!(lines[0].lamp, 1);
        assert_eq!(lines[16].lamp, 99);

        let had = [1, 2, 3, 8, 9];
        let mut swapped = [line(3, 2), line(5, 2), line(1, 2), line(9, 0x402), line(8, 0x402)];
        assert!(stay(&mut swapped, 16, &had, false) > 0);
        let lamps: Vec<u64> = swapped.iter().map(|l| l.lamp).collect();
        assert_eq!(lamps, [1, 3, 5, 8, 9]);
        assert_eq!(stay(&mut swapped, 16, &had, false), 0);
    }
}
