//! What is changed in the engine itself, apart from the functions that reached for the console (those are [`crate::render`]'s, [`crate::system`]'s
//! and the sound's): mistakes of its own that a PC brings out, sizes it has for one screen only, and what the player's settings ask of it.
//!
//! All of it is of one build of the game. Every change compares the bytes it replaces first; one that does not fit stops the start, for then the
//! program is not the one these tables are of.
use std::sync::atomic::AtomicUsize;

use darner_game::hooks::{Function, Hooks};

mod aim;
mod at_speed;
pub mod budget;
pub(crate) mod buffer_deadline;
pub(crate) mod by_a_hair;
pub mod car_detail;
mod char_graph;
mod child_guard;
pub mod crowds;
pub mod cutscene_bars;
mod driver_threads;
pub mod effects;
pub(crate) mod fast_startup;
pub mod finer;
pub mod first_person;
mod frag_sync;
mod glass;
mod gpu_suballoc_guard;
mod hair;
mod instance_list;
pub(crate) mod job_room;
mod job_share;
pub(crate) mod jobs;
mod join_wake;
pub(crate) mod lamp_maps;
pub(crate) mod listeners;
mod maptypes_guard;
mod masked_stores;
mod memmove_guard;
mod near_far;
pub(crate) mod object_room;
mod occlusion;
mod opensix_lite;
pub(crate) mod order;
mod phase_room;
pub(crate) mod phone_exposure;
pub mod postfx_purity;
mod queue_put;
mod query_sync;
pub mod rain;
mod rain_range;
mod ranges;
mod record_guard;
mod record_room;
mod reflection_tiles;
pub(crate) mod reflections;
mod release_lists;
mod requests;
pub mod rt_ultra;
pub mod scene_queue;
mod secondary_motion_guard;
pub mod shadows_ultra;
mod shape_test_sync;
pub mod shapes;
mod simple_alloc_guard;
mod small;
mod small_alloc_guard;
mod spins;
mod split;
pub mod sun;
mod tables;
mod task_delete_sync;
mod textures;
pub mod threads;
mod tree_fade;
mod tree_keys;
mod tree_quality;
pub mod trees;
mod uploads;
pub mod view_angle;
mod watchdog_diag;
mod water_order;
mod weather;
mod weathers;

pub use small::leave_out_levels;

/// Optional retail fixes default to ON unless any alias env var is explicitly set to `0`/`off`/`false`/`no`.
fn enabled_any(names: &[&str]) -> bool {
    for &name in names {
        if let Ok(raw) = std::env::var(name) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return !matches!(trimmed.to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no");
            }
        }
    }
    true
}

/// What has to come last of all, right before the title runs, because earlier modules compare the original
/// entry bytes of the sites this replaces (`+0x4B40` critical section lock and `+0x4D9DA60` MPMC job-queue pop).
///
/// # Safety
/// As [`install`], and nothing else patches those sites after it.
pub unsafe fn finish(base: usize) {
    spins::install(base);
}

/// Where the engine has its functions and data.
pub fn places() -> Result<&'static Hooks, String> {
    darner_game::hooks::hooks(crate::title::BUILD).ok_or_else(|| "the engine: no table for this build of the game".into())
}

/// What a table must have for this build.
fn known<T>(entry: Option<T>, what: &str) -> Result<T, String> {
    entry.ok_or_else(|| format!("the engine: {what} is not in the table for this build"))
}

/// Puts `ours` before a function of the engine's, which can be called through `original` from then on.
///
/// # Safety
/// `f` is of the program mapped at `base`, of which nothing runs yet, and `ours` has the function's signature.
unsafe fn before(base: usize, f: &Function, ours: usize, original: &AtomicUsize, what: &str) -> Result<(), String> {
    // SAFETY: by contract; the bytes are compared.
    unsafe { darner_loader::detour(base + f.rva, f.entry, f.rip_relative, ours, original) }.map_err(|e| format!("the engine: {what} at +{:#x}: {e}", f.rva))
}

/// Changes some bytes of the engine's code.
///
/// # Safety
/// `rva` is in the program mapped at `base`, and nobody runs that code now.
unsafe fn change(base: usize, rva: usize, old: &[u8], new: &[u8], what: &str) -> Result<(), String> {
    // SAFETY: by contract; the bytes are compared.
    unsafe { darner_loader::patch(base + rva, old, new) }.map_err(|e| format!("the engine: {what} at +{rva:#x}: {e}"))
}

/// The calling thread's block of the program's thread-local data (nought: it has none).
pub(crate) fn thread_block() -> usize {
    let array: usize;
    // SAFETY: the thread's own pointer to its array of blocks.
    unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags)) };
    match darner_loader::title_tls_index() {
        // SAFETY: the array has a place for every module with such data.
        Some(slot) if array != 0 => unsafe { ((array + slot as usize * 8) as *const usize).read() },
        _ => 0,
    }
}

/// Puts all of them in place.
///
/// # Safety
/// The program of this build ([`crate::title::BUILD`]) is mapped at `base` and nothing of it runs yet; the settings are loaded.
pub unsafe fn install(base: usize) -> Result<(), String> {
    let hooks = places()?;
    driver_threads::install();
    // SAFETY: by contract. `join_wake::install` MUST precede `jobs::install` so `WAKE_WORKERS`
    // (`0x04DA_4240`) is checksum-verified before `jobs` patches its internal wake call at `+0x71`.
    unsafe {
        ranges::install(base, hooks)?;
        tables::install(base, hooks)?;
        textures::install(base)?;
        small::install(base, hooks)?;
        join_wake::install(crate::title::BUILD, base);
        jobs::install(base)?;
        job_share::install(base);
        occlusion::install(crate::title::BUILD, base);
        order::install(base, hooks)?;
        effects::install(base)?;
        first_person::install(base, hooks)?;
        view_angle::install(base)?;
        crowds::install(base, hooks)?;
        rain_range::install(base, hooks)?;
        weathers::install(base)?;
    }
    cutscene_bars::install(base);
    // SAFETY: by contract; `reflections::install` runs before `reflection_tiles::install` so the shared `+0x1eea9e0` detour knows `reflections::looks()`.
    unsafe {
        if let Err(why) = reflections::install(base) {
            tracing::warn!(why, "the engine: full-size car paint reflections is left as it is");
        }
        reflection_tiles::install(base, hooks)?;
        finer::install(base);
        trees::install(base);
        // `tree_quality` MUST follow `trees::install` so it sees `trees::available()` for shared `+0x04EC_70D1`.
        if let Err(why) = tree_quality::install(crate::title::BUILD, base) {
            tracing::warn!(why, "the engine: tree quality mesh extension is left as it is");
        }
        tree_fade::install(crate::title::BUILD, base);
        car_detail::install(base);
        rt_ultra::install(base);
        postfx_purity::install(base);
        shadows_ultra::install(base);
        for (what, done) in [
            ("the sun's shadows", sun::install(base)),
            ("sunlit hair shadows", hair::install(base)),
            ("water disturbers", water_order::install(base)),
            ("the area of full detail", near_far::install(base)),
            ("glass behind water", glass::install(base)),
            ("aiming", aim::install(base)),
            ("a queue's put", queue_put::install(base)),
            ("the count of what is drawn", scene_queue::install(base)),
            ("the room for recording jobs", phase_room::install(base)),
            ("the upload list end check", uploads::install(base)),
            ("small-alloc freelist guard", small_alloc_guard::install(base)),
            ("main-heap free-list guard", simple_alloc_guard::install(base)),
            ("fragType +0x40 sync", frag_sync::install(base)),
            ("spatial-query queue sync", query_sync::install(base)),
            ("task delete sync", task_delete_sync::install(base)),
            ("emptied request guard", requests::install(base)),
            ("async shape-test lifecycle sync", shape_test_sync::install(base)),
            ("CMapTypes / ReleaseModelRef guard", maptypes_guard::install(base)),
            ("secondary-motion guard", secondary_motion_guard::install(base)),
            ("GPU sub-allocator SwissTable guard", gpu_suballoc_guard::install(base)),
            ("memmove/memcpy runaway-copy guard", memmove_guard::install(base)),
            ("OpenSix-Lite RPF9 TOC patcher", opensix_lite::install(base)),
            ("watchdog stack diagnostics", watchdog_diag::install(base)),
            ("world & named object pool room", object_room::install(base)),
            ("job descriptor & waited pool room", job_room::install(base)),
            ("finer textures at speed (>100 km/h)", at_speed::install(base)),
            ("listener-list UAF guard", listeners::install(base)),
            ("stable local lamp shadow slots", lamp_maps::install(base)),
            ("occlusion edge-margin anti-blink guard", by_a_hair::install(base)),
        ] {
            if let Err(why) = done {
                tracing::warn!(why, "the engine: {what} is left as it is");
            }
        }
        release_lists::install(base);
        masked_stores::install(base);
    }
    buffer_deadline::install(base);
    phone_exposure::install(base);
    char_graph::install(base);
    // (Ends of the game players met, kept from happening.)
    record_guard::install(crate::title::BUILD, base);
    record_room::install(crate::title::BUILD, base);
    instance_list::install(crate::title::BUILD, base);
    // SAFETY: mapped image at `base`, no title thread runs yet.
    unsafe {
        child_guard::install(crate::title::BUILD, base);
        if let Err(why) = fast_startup::install(crate::title::BUILD, base) {
            tracing::warn!(why, "the engine: fast startup is left as it is");
        }
    }
    // (These two only if they are asked for: `DARNER_WEATHER_FIX=1`, `DARNER_RAIN_FIX=1` or the setting.)
    weather::install(base);
    rain::install(base, weather::installed());
    tracing::info!("the engine: every change is in place");
    Ok(())
}
