//! First load only. Adapted from Tequila v0.8.2 / Zlizz3R's Faster Startup 1.2.0 (MIT).
//! No simulated input. Once the loading picture goes away, none of these
//! callbacks can arm again, including on a manual load or respawn.
//!
//! Default ON (`DARNER_FAST_STARTUP=0` or `LARP_FAST_STARTUP=0` disables).
mod flight;
pub(crate) mod shaders;
#[cfg(test)]
mod tests;

use std::sync::atomic::{
    AtomicU8, AtomicUsize,
    Ordering::{AcqRel, Acquire, Release},
};

use windows_sys::Win32::System::{Diagnostics::Debug::ReadProcessMemory, Threading::GetCurrentProcess};

use crate::{scripthook, title};

const SWITCH: &str = "DARNER_FAST_STARTUP";
const ALIAS: &str = "LARP_FAST_STARTUP";

/// Retail 1.0.2.1 `SizeOfImage`.
pub(super) const IMAGE_BYTES: usize = 0x0B06_D000;

/// Script update entry that `scripthook::install` hooks after `engine::install`.
const UPDATE_ALL: usize = 0x4F6_77A0;
const UPDATE_ALL_PROLOGUE: [u8; 12] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x28];

const OFF: u8 = 0;
const ACCOUNT: u8 = 1;
const PASSED: u8 = 2;
static PHASE: AtomicU8 = AtomicU8::new(OFF);
static BASE: AtomicUsize = AtomicUsize::new(0);

/// Active only during first load AND only while `scripthook` is installed so `flight::tick` is guaranteed to disarm it.
pub(crate) fn active() -> bool {
    PHASE.load(Acquire) != OFF && scripthook::hooked()
}

fn base() -> usize {
    BASE.load(Acquire)
}

/// Safe checked read within this process via `ReadProcessMemory` (never accepts a short read).
pub(super) fn image_read(address: usize, bytes: &mut [u8]) -> bool {
    if address == 0 || address.checked_add(bytes.len()).is_none() {
        return false;
    }
    let mut copied = 0;
    // SAFETY: `bytes` is writable for `bytes.len()`.
    let ok = unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            address as *const _,
            bytes.as_mut_ptr().cast(),
            bytes.len(),
            &mut copied,
        )
    };
    ok != 0 && copied == bytes.len()
}

pub(super) fn image_matches(base: usize, rva: usize, expected: &[u8]) -> bool {
    let Some(addr) = base.checked_add(rva) else {
        return false;
    };
    let mut got = vec![0; expected.len()];
    base != 0 && !expected.is_empty() && image_read(addr, &mut got) && got == expected
}

/// Reads `SizeOfImage` from the PE header at `base` using checked `ReadProcessMemory`.
fn checked_image_size(base: usize) -> Option<usize> {
    let mut e_lfanew = [0u8; 4];
    if !image_read(base.checked_add(0x3C)?, &mut e_lfanew) {
        return None;
    }
    let nt = base.checked_add(u32::from_le_bytes(e_lfanew) as usize)?;
    let mut size = [0u8; 4];
    if !image_read(nt.checked_add(0x50)?, &mut size) {
        return None;
    }
    Some(u32::from_le_bytes(size) as usize)
}

fn enabled_for(primary: Option<&str>, alias: Option<&str>) -> bool {
    !primary
        .or(alias)
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

const PLAYER: usize = 0x27E_D730;
const LOST: usize = 0x264_2FEA;
const LOADING: usize = 0x1F6_A7C0;
const SAME_NAME: usize = 0x2EB_F810;
const ROOM: usize = 0x77A_E264;

static UPDATE: AtomicUsize = AtomicUsize::new(0);
static READY: AtomicUsize = AtomicUsize::new(0);
static HAND_OVER: AtomicUsize = AtomicUsize::new(0);
static SEARCH: AtomicUsize = AtomicUsize::new(0);

struct Hook {
    rva: usize,
    entry: &'static [u8],
    to: usize,
    original: &'static AtomicUsize,
}

// Whole position-independent instructions. Stop before the first RIP-relative
// operand (in particular the TLS index in the loading renderer).
fn hooks() -> [Hook; 7] {
    [
        Hook {
            rva: 0x27E_D280,
            entry: &[0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x28, 0x80, 0xB9, 0x80, 0, 0, 0, 1],
            to: update as *const () as usize,
            original: &UPDATE,
        },
        Hook {
            rva: 0x41_E8C0,
            entry: &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x89, 0xCE],
            to: ready as *const () as usize,
            original: &READY,
        },
        Hook {
            rva: 0x4E3_10F0,
            entry: &[0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x70],
            to: hand_over as *const () as usize,
            original: &HAND_OVER,
        },
        Hook {
            rva: 0x55B_8B50,
            entry: &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x89, 0xCF],
            to: search as *const () as usize,
            original: &SEARCH,
        },
        flight::scenes_hook(),
        flight::create_hook(),
        shaders::hook(),
    ]
}

const CHECKS: &[(usize, &[u8])] = &[
    (
        PLAYER,
        &[0x48, 0x83, 0xEC, 0x28, 0xE8, 0x57, 0xAD, 0xB9, 0xFD, 0x84, 0xC0, 0x74, 9],
    ),
    (
        LOST - 5,
        &[0xE8, 0xD6, 0xB8, 0xDD, 0xFD, 0x89, 0xC1, 0xB0, 2, 0x84, 0xC9, 0x75, 0x0B],
    ),
    (0x21B_7092, &[0xE8, 0x29, 0x78, 0x26, 0xFE, 0x84, 0xC0, 0x75, 0x18]),
    (0x21B_75B8, &[0xE8, 0x03, 0x73, 0x26, 0xFE, 0x84, 0xC0, 0x75, 0x22]),
    (0x27E_9067, &[0xE8, 0x54, 0x58, 0xC3, 0xFD, 0x84, 0xC0, 0x75, 0x18]),
    (0x41_E8CC, &[0x48, 0x8B, 0x89, 0x90, 1, 0, 0]),
    (
        0x41_E8FA,
        &[0x89, 0x3C, 0x1E, 0x42, 0x83, 0x7C, 0x36, 0x18, 0, 0x0F, 0x95, 0xC0],
    ),
    (0x4E3_10FA, &[0x8B, 5, 0x2C, 0x7A, 0xFD, 1]),
    // Frame heap capacities, scene manager, current scene, streaming flag,
    // and subtraction of the two script times. Verify the RIP displacements
    // as well as the functions that use the corresponding data.
    (0xCC_81CD, &[0xC5, 0xF9, 0xD6, 5, 0x8B, 0x60, 0xAE, 6]),
    (0x4C0_E630, &[0x48, 0x8B, 5, 0x91, 0xE4, 0xDD, 5]),
    (0x4DA_3590, &[0x8B, 5, 0x46, 0xF9, 0x25, 3, 0xC3]),
    (0x276_1077, &[0x8A, 5, 0xD0, 0x6C, 0x67, 7]),
    (0x1F6_8F41, &[0x8B, 5, 0x21, 0xA8, 0x9D, 8, 0x2B, 5, 0x23, 0xA8, 0x9D, 8]),
    (
        SAME_NAME,
        &[
            0x44, 0x8B, 2, 0xB8, 1, 0, 0, 0, 0x45, 0x85, 0xC0, 0x74, 0x11, 0x4C, 0x8B, 0x49, 8, 0x45, 0x39, 1, 0x75, 8,
            0x48, 0x8B, 1, 0x48, 0x89, 0x10, 0x31, 0xC0, 0xC3,
        ],
    ),
    (LOADING, &[0xE9, 0x0B, 0xBB, 1, 3]),
    (0x4F8_62D0, &[0x83, 0x3D, 0xF9, 0xDB, 0x4C, 2, 0, 0x0F, 0x95, 0xC0, 0xC3]),
    // Native argument guards load the hashes for GET_ALL_RESPAWN_ANIM_SCENES_FOR_TYPE and CREATE_ANIM_SCENE.
    (0x3C1_9196, &[0x48, 0xB9, 0xB5, 0x48, 0xEB, 0x1E, 0x40, 0x1A, 0x23, 0x57]),
    (0x4BF_318A, &[0x48, 0xB9, 0x78, 0x67, 0x19, 0xB1, 0x4F, 0xC1, 0x60, 0x6E]),
    (0x31_4240, &[0x4C, 0x8B, 0x2D, 0x29, 0xF7, 0x47, 6]),
    (0x92_ECA0, &[0x48, 0xFF, 0x25, 0xF1, 0x4E, 0xE6, 5]),
];

// Only the file polling loops. Other sleeps post render work and must stay paced.
const POLLS: [usize; 8] = [
    0x1E1_011F, 0x1E1_018F, 0x1E1_01D7, 0x1E1_0287, 0x1C8_2BA3, 0x1C8_2C00, 0x1DE_F27D, 0x576_1A6B,
];

pub(crate) fn polling(place: usize, ms: u32) -> bool {
    matches!(ms, 1 | 2) && POLLS.contains(&place)
}

fn verified(hash: &str, size: usize, base: usize) -> bool {
    let script_ready = (scripthook::hooked() && scripthook::base() == base)
        || image_matches(base, UPDATE_ALL, &UPDATE_ALL_PROLOGUE);
    hash == title::BUILD
        && size == IMAGE_BYTES
        && base != 0
        && base.checked_add(size).is_some()
        && script_ready
        && CHECKS.iter().all(|&(at, bytes)| image_matches(base, at, bytes))
        && POLLS.iter().all(|&end| {
            let mut call = [0; 5];
            image_read(base + end - 5, &mut call) && darner_loader::callhook::is_call_to(&call, end - 5, 0x92_ECA0)
        })
}

// All or none, including on a trampoline allocation failure. Never overwrite
// a later change while undoing ours.
unsafe fn apply(base: usize, sites: &[Hook], mut place: impl FnMut(&Hook) -> Result<(), String>) -> Result<bool, String> {
    if !sites.iter().all(|h| image_matches(base, h.rva, h.entry)) {
        return Ok(false);
    }
    let mut installed: Vec<(usize, Vec<u8>, &[u8])> = Vec::new();
    for h in sites {
        if let Err(why) = place(h) {
            for (addr, jump, entry) in installed.into_iter().rev() {
                // SAFETY: still single-threaded, checking exactly our own jump.
                unsafe { darner_loader::patch(addr, &jump, entry) }
                    .map_err(|e| format!("fast startup: {why}, rollback failed: {e}"))?;
            }
            tracing::warn!(%why, "fast startup: keeping original code");
            return Ok(false);
        }
        let addr = base + h.rva;
        let mut jump = vec![0; h.entry.len()];
        if !image_read(addr, &mut jump) || jump.first() != Some(&0xE9) {
            return Err(format!("fast startup: could not verify jump at +{:#x}", h.rva));
        }
        installed.push((addr, jump, h.entry));
    }
    Ok(true)
}

/// Installs the first-load-only fast startup hooks (`DARNER_FAST_STARTUP=0` disables).
///
/// # Safety
/// Called once before title entry, with the verified, idle program mapped at `base`.
pub(super) unsafe fn install(hash: &str, base: usize) -> Result<(), String> {
    let primary = std::env::var(SWITCH).ok();
    let alias = std::env::var(ALIAS).ok();
    if !enabled_for(primary.as_deref(), alias.as_deref()) {
        tracing::info!("fast startup: stock (off via {SWITCH}=0)");
        return Ok(());
    }
    let Some(size) = checked_image_size(base) else {
        tracing::warn!("fast startup: unreadable PE header, skipped");
        return Ok(());
    };
    if !verified(hash, size, base) {
        tracing::warn!("fast startup: unexpected title code or script entry, skipped");
        return Ok(());
    }
    // SAFETY: checked image and complete prologues above, before title entry.
    let placed = unsafe {
        apply(base, &hooks(), |h| {
            darner_loader::detour(base + h.rva, h.entry, &[], h.to, h.original).map_err(|e| e.to_string())
        })
    }?;
    if placed {
        BASE.store(base, Release);
        PHASE.store(ACCOUNT, Release);
        scripthook::each_update(flight::tick);
        tracing::info!("fast startup: first load only ({SWITCH}=0 disables)");
    } else {
        tracing::warn!("fast startup: another hook or unexpected entry, skipped");
    }
    Ok(())
}

fn loading() -> bool {
    // SAFETY: verified jump and boolean getter, on the script thread.
    unsafe { std::mem::transmute::<usize, extern "system" fn() -> u8>(base() + LOADING)() != 0 }
}

fn confirm(shown: u8, picker: u8, signal: u32) -> bool {
    shown & 1 != 0 && picker & 1 == 0 && signal == 0
}

extern "system" fn update(screen: usize) {
    // SAFETY: title's account screen object, still live after its update.
    unsafe {
        std::mem::transmute::<usize, extern "system" fn(usize)>(UPDATE.load(Acquire))(screen);
        if !active()
            || PHASE.load(Acquire) != ACCOUNT
            || screen == 0
            || !confirm(
                title::get(screen + 0x48),
                title::get(screen + 0x80),
                title::get(screen + 0x18),
            )
        {
            return;
        }
        let player = std::mem::transmute::<usize, extern "system" fn() -> usize>(base() + PLAYER);
        if player() != 0 && PHASE.compare_exchange(ACCOUNT, PASSED, AcqRel, Acquire).is_ok() {
            title::put(screen + 0x18, 0x3CCA_F19Bu32);
        }
    }
}

#[unsafe(naked)]
extern "system" fn ready(_devices: usize, _who: i32) -> u8 {
    core::arch::naked_asm!("mov r8, [rsp]", "jmp {check}", check = sym check_device)
}

extern "system" fn check_device(devices: usize, who: i32, caller: usize) -> u8 {
    // SAFETY: same object and indices used by the verified device query.
    unsafe {
        let original = std::mem::transmute::<usize, extern "system" fn(usize, i32) -> u8>(READY.load(Acquire));
        let answer = original(devices, who);
        if answer != 0 || !active() {
            return answer;
        }
        let phase = PHASE.load(Acquire);
        let from = caller.wrapping_sub(base());
        match phase {
            PASSED if from == LOST => 1,
            ACCOUNT if devices != 0 && (0..5).contains(&who) && idle_wait(from) => {
                let which: usize = title::get(devices + 0x190);
                if which == 0 {
                    return 0;
                }
                let index: i32 = title::get(which);
                if !(0..5).contains(&index) {
                    return 0;
                }
                let now: u32 = title::get(devices + who as usize * 0x50);
                title::put(devices + index as usize * 0x50 + 0x18, now);
                original(devices, who)
            }
            _ => 0,
        }
    }
}

// Only the pre-account input waits, never the controller modal itself.
fn idle_wait(from: usize) -> bool {
    matches!(from, 0x21B_7097 | 0x21B_75BD | 0x27E_906C)
}

fn missing_room(phase: u8, b: usize, c: usize, room: u32) -> bool {
    phase != OFF && b != 0 && c == 0 && room == 0
}

extern "system" fn hand_over(a: usize, b: usize, c: usize, d: usize) {
    // SAFETY: the loading renderer's upload path needs an allocated frame arena.
    unsafe {
        if active() && missing_room(PHASE.load(Acquire), b, c, title::get(base() + ROOM)) {
            return;
        }
        std::mem::transmute::<usize, extern "system" fn(usize, usize, usize, usize)>(HAND_OVER.load(Acquire))(a, b, c, d);
    }
}

fn last_named(entries: &[[u32; 3]], name: u32) -> Option<usize> {
    if name == 0 {
        return None;
    }
    if entries.len() >= 8 && is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 is available and each block holds exactly 24 words.
        return unsafe { last_eight(entries, name) };
    }
    entries.iter().rposition(|entry| entry[0] == name)
}

#[target_feature(enable = "avx2")]
unsafe fn last_eight(mut entries: &[[u32; 3]], name: u32) -> Option<usize> {
    use std::arch::x86_64::*;
    let want = _mm256_set1_epi32(name as i32);
    while let Some((rest, block)) = entries.split_last_chunk::<8>() {
        let words = block.as_ptr().cast::<__m256i>();
        let mask = |i| {
            // SAFETY: the three unaligned vectors cover the block exactly.
            let got = unsafe { _mm256_loadu_si256(words.add(i)) };
            _mm256_movemask_ps(_mm256_castsi256_ps(_mm256_cmpeq_epi32(got, want))) as u32
        };
        // Only every third word is a name. The highest hit wins.
        let hits = (mask(0) | mask(1) << 8 | mask(2) << 16) & 0x249249;
        if hits != 0 {
            return Some(rest.len() + hits.ilog2() as usize / 3);
        }
        entries = rest;
    }
    entries.iter().rposition(|entry| entry[0] == name)
}

extern "system" fn search(list: usize, predicate: usize) -> u32 {
    // SAFETY: specialize only the checked equality predicate and its two
    // captures. All other visitors retain their own ordering and side effects.
    unsafe {
        if active() && list != 0 && predicate != 0 && title::get::<usize>(predicate + 0x50) == base() + SAME_NAME {
            let count: i32 = title::get(list + 0x2C);
            let entries: usize = title::get(list + 0x30);
            let captures = (predicate + 15) & !15;
            let out: usize = title::get(captures);
            let key: usize = title::get(captures + 8);
            if (1..=1_000_000).contains(&count) && entries != 0 && entries.is_multiple_of(4) && out != 0 && key != 0 {
                let all = std::slice::from_raw_parts(entries as *const [u32; 3], count as usize);
                if let Some(i) = last_named(all, title::get(key)) {
                    title::put(out, entries + i * 12);
                    return 0;
                }
                return 1;
            }
        }
        std::mem::transmute::<usize, extern "system" fn(usize, usize) -> u32>(SEARCH.load(Acquire))(list, predicate)
    }
}
