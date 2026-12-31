//! Native 1P/3P camera toggle (`PR #1208`, build 1.0.2.1) with legacy `select` fallback (`DARNER_NATIVE_1P=0`).
//!
//! Retail `game_scarlett_master.exe` already ships a complete native 1P/3P state machine inside
//! `view_state::Update` (`+0x422_40E0`), driven by input hash `0x5596_A781`, `SetViewMode` (`+0x571_1080`),
//! `UpdatePresets` (`+0x422_4500`), and the cutscene/cover guard (`+0x422_4620`, which drops 1P cleanly when
//! blocked and restores it automatically via `+0xD4` once the block clears).
//!
//! Instead of overwriting `*(view_state + 0x98) = 2` on every frame (which fights cutscenes, cover, and script
//! locks), we detour `view_state::Update` (verified 8-byte prologue) and drive transitions exclusively through
//! native `SetViewMode` + `UpdatePresets` when `!locked && !blocked`, while syncing `on()` whenever the engine's
//! own `0x5596_A781` toggle fires. Setting `DARNER_NATIVE_1P=0` (or calling `set_native(false)` live) falls back
//! cleanly to the legacy `select` hook.
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::*};

use darner_game::hooks::Hooks;

const THROUGH_THE_EYES: u32 = 2;
const THIRD_PERSON: u32 = 0;

/// Verified retail 1.0.2.1 RVAs & byte signatures (`game_scarlett_master.exe`).
const VIEW_STATE_UPDATE_RVA: usize = 0x422_40E0;
/// `push rsi; push rdi; push rbp; push rbx; sub rsp, 68h` (8 bytes, zero RIP-relative operands).
const VIEW_STATE_UPDATE_ENTRY: &[u8] = &[0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x68];
const SET_VIEW_MODE_RVA: usize = 0x571_1080;
/// Exact 25-byte `SetViewMode(this, mode)`: updates `+0x9C` (prev) and `+0x98` (current) when changed.
const SET_VIEW_MODE_BYTES: &[u8] = &[
    0x8B, 0x81, 0x98, 0x00, 0x00, 0x00, 0x39, 0xD0, 0x75, 0x01, 0xC3, 0x89, 0x81, 0x9C, 0x00, 0x00, 0x00, 0x89, 0x91, 0x98, 0x00, 0x00, 0x00, 0xEB, 0xF1,
];
const UPDATE_PRESETS_RVA: usize = 0x422_4500;
/// `push rsi; push rdi; sub rsp, 28h`.
const UPDATE_PRESETS_ENTRY: &[u8] = &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x28];
/// Both `mov r8d, 0x5596A781` sites inside `view_state::Update` verifying native 1P/3P action hash.
const INPUT_1P_HASH_RVAS: [usize; 2] = [0x422_41B2, 0x422_42C6];
const INPUT_1P_HASH_BYTES: &[u8] = &[0x41, 0xB8, 0x81, 0xA7, 0x96, 0x55];

/// Verified `view_state` struct offsets from `0x42240E0` & `0x4224620`.
const OFF_FORCE_3P_GUARD: usize = 0x30;
const OFF_FORCE_3P_FLAG_PTR: usize = 0x38;
const OFF_MODE: usize = 0x98;
const OFF_SUBMODE: usize = 0xA8;
const OFF_BLOCK_FRAME: usize = 0xD3;
const OFF_RESTORE_1P: usize = 0xD4;
const OFF_CONTEXT_BLOCK: usize = 0xD6;
const OFF_PREFER_3P: usize = 0xD8;
const OFF_BLOCK_PERSIST: usize = 0xDE;
const OFF_SWITCHED: usize = 0xDF;
const OFF_SWITCH_LOCKED: usize = 0xE9;

static ON: AtomicBool = AtomicBool::new(false);
/// Pending user transition (`set(on)` / F7 / F1 / `settings.ini`) waiting to be applied via native `SetViewMode`.
static WANT_APPLY: AtomicBool = AtomicBool::new(false);
/// True when native `PR #1208` `view_state::Update` mode is active (`DARNER_NATIVE_1P=0` disables).
static NATIVE_ON: AtomicBool = AtomicBool::new(true);
/// True once `view_state::Update` + `SetViewMode` + `UpdatePresets` passed byte verification and installed.
static NATIVE_AVAILABLE: AtomicBool = AtomicBool::new(false);

/// Legacy `select` hook state (used when `DARNER_NATIVE_1P=0` or `set_native(false)`).
static HELD: AtomicBool = AtomicBool::new(false);
static ENGINES: AtomicU32 = AtomicU32::new(0);

/// Engine hook trampolines & addresses.
static CHOICE: AtomicUsize = AtomicUsize::new(0);
static STATE: AtomicUsize = AtomicUsize::new(0);
static MODE_AT: AtomicUsize = AtomicUsize::new(0);
static ORIG_UPDATE: AtomicUsize = AtomicUsize::new(0);
static FN_SET_VIEW_MODE: AtomicUsize = AtomicUsize::new(0);
static FN_UPDATE_PRESETS: AtomicUsize = AtomicUsize::new(0);

/// Parses a boolean toggle string for `DARNER_NATIVE_1P` / F1 menu (`"0"|"off"|"false"|"no"|"legacy"` -> `false`).
pub fn parse_native(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" | "legacy" => Some(false),
        "1" | "on" | "true" | "yes" | "native" => Some(true),
        _ => None,
    }
}

fn env_native_override(val: Option<&str>) -> Option<bool> {
    val.and_then(parse_native)
}

/// Whether native `PR #1208` 1P/3P mode is currently selected (default `true`; `DARNER_NATIVE_1P=0` opts out).
pub fn native_enabled() -> bool {
    NATIVE_ON.load(Acquire)
}

/// Whether the native `view_state::Update` hook is installed and active right now.
pub fn native_active() -> bool {
    NATIVE_AVAILABLE.load(Acquire) && NATIVE_ON.load(Acquire)
}

/// Switches live between native `PR #1208` 1P/3P (`true`) and legacy per-frame `select` lock (`false`).
pub fn set_native(on: bool) {
    let was = NATIVE_ON.swap(on, AcqRel);
    if was != on {
        if on {
            // Release any legacy hold cleanly and let native `view_state::Update` sync the requested state.
            HELD.store(false, Release);
            WANT_APPLY.store(true, Release);
        } else {
            WANT_APPLY.store(false, Release);
        }
    }
}

pub fn set(on: bool) {
    ON.store(on, Release);
    WANT_APPLY.store(true, Release);
}

pub fn on() -> bool {
    ON.load(Acquire)
}

/// Mirrors the engine's own `0x4224620` 1P-block test on `view_state` (`this`).
///
/// # Safety
/// `this` is a live engine `view_state` object on the camera update thread.
#[inline]
unsafe fn is_1p_blocked(this: usize) -> bool {
    // SAFETY: by contract, verified retail offsets from `0x4224620`.
    unsafe {
        let guard = ((this + OFF_FORCE_3P_GUARD) as *const usize).read_unaligned();
        let flag_ptr = ((this + OFF_FORCE_3P_FLAG_PTR) as *const usize).read_unaligned();
        let forced_3p = guard != 0 && flag_ptr != 0 && (flag_ptr as *const u8).read_unaligned() != 0;
        let frame_block = ((this + OFF_BLOCK_FRAME) as *const u8).read_unaligned() != 0;
        let persist_block = ((this + OFF_BLOCK_PERSIST) as *const u8).read_unaligned() != 0;
        let ctx_block = ((this + OFF_CONTEXT_BLOCK) as *const u8).read_unaligned() == 1
            && ((this + OFF_SUBMODE) as *const u32).read_unaligned() == 0;
        forced_3p || frame_block || persist_block || ctx_block
    }
}

/// Core native `view_state::Update` coordinator, testable without an active detour.
///
/// # Safety
/// `this` is a live `view_state` object; `orig_update`, `set_view_mode`, and `update_presets` are valid for `this`.
unsafe fn run_native_update(
    this: usize,
    orig_update: impl FnOnce(usize),
    set_view_mode: impl FnOnce(usize, u32),
    update_presets: impl FnOnce(usize),
) {
    // SAFETY: `this` is a live `view_state` object on the camera update thread.
    unsafe {
        let mode_before = ((this + OFF_MODE) as *const u32).read_unaligned();
        // Snapshot `+0xD3` BEFORE `orig_update` because `0x4224620` clears `+0xD3` before returning.
        let blocked_before = is_1p_blocked(this);

        orig_update(this);

        if !NATIVE_ON.load(Acquire) {
            return;
        }

        let mode_after = ((this + OFF_MODE) as *const u32).read_unaligned();
        let locked = ((this + OFF_SWITCH_LOCKED) as *const u8).read_unaligned() != 0;
        let blocked = locked || blocked_before || is_1p_blocked(this);
        let switched = ((this + OFF_SWITCHED) as *const u8).read_unaligned() != 0;
        let restore_pending = ((this + OFF_RESTORE_1P) as *const u8).read_unaligned() != 0;

        // If the engine's own `0x5596A781` input toggled 1P/3P during `orig_update` (works for press- and
        // release-triggered bindings; cutscene drops set `+0xD4 = 1`), sync `ON` so F7/F1 stay aligned.
        if switched && (mode_after == THROUGH_THE_EYES) != (mode_before == THROUGH_THE_EYES) && !restore_pending {
            ON.store(mode_after == THROUGH_THE_EYES, Release);
            WANT_APPLY.store(false, Release);
            return;
        }

        if !WANT_APPLY.load(Acquire) {
            return;
        }

        if ON.load(Acquire) {
            if mode_after == THROUGH_THE_EYES {
                WANT_APPLY.store(false, Release);
            } else if !blocked {
                set_view_mode(this, THROUGH_THE_EYES);
                ((this + OFF_PREFER_3P) as *mut u8).write_unaligned(0);
                ((this + OFF_RESTORE_1P) as *mut u8).write_unaligned(0);
                update_presets(this);
                WANT_APPLY.store(false, Release);
            }
            // While blocked/locked (cutscene, cover, scripted camera), leave `WANT_APPLY = true` without fighting it.
        } else if mode_after != THROUGH_THE_EYES {
            // Clear `+0xD4` so a cutscene ending does not unexpectedly restore 1P after the user asked for 3P.
            ((this + OFF_RESTORE_1P) as *mut u8).write_unaligned(0);
            WANT_APPLY.store(false, Release);
        } else if !locked {
            set_view_mode(this, THIRD_PERSON);
            ((this + OFF_PREFER_3P) as *mut u8).write_unaligned(1);
            ((this + OFF_RESTORE_1P) as *mut u8).write_unaligned(0);
            update_presets(this);
            WANT_APPLY.store(false, Release);
        }
    }
}

extern "win64" fn view_state_update(this: usize) {
    // SAFETY: verified retail trampolines installed by `install_native`.
    let orig = unsafe { std::mem::transmute::<usize, extern "win64" fn(usize)>(ORIG_UPDATE.load(Acquire)) };
    if this == 0 || !NATIVE_ON.load(Acquire) {
        orig(this);
        return;
    }
    let set_mode = unsafe { std::mem::transmute::<usize, extern "win64" fn(usize, u32)>(FN_SET_VIEW_MODE.load(Acquire)) };
    let presets = unsafe { std::mem::transmute::<usize, extern "win64" fn(usize)>(FN_UPDATE_PRESETS.load(Acquire)) };
    // SAFETY: `this` is the engine's `view_state` on the camera update thread.
    unsafe { run_native_update(this, |p| orig(p), |p, m| set_mode(p, m), |p| presets(p)) };
}

/// Legacy per-frame mode hold (used only when `DARNER_NATIVE_1P=0` or `set_native(false)`).
///
/// # Safety
/// `mode` is the engine's mode of the view, on the thread that chooses the camera.
unsafe fn hold(mode: *mut u32) {
    // SAFETY: by contract.
    let now = unsafe { mode.read_unaligned() };
    let then = if on() {
        if now == THROUGH_THE_EYES {
            return;
        }
        if !HELD.swap(true, Relaxed) {
            ENGINES.store(now, Relaxed);
        }
        THROUGH_THE_EYES
    } else if HELD.swap(false, Relaxed) {
        ENGINES.load(Relaxed)
    } else {
        return;
    };
    // SAFETY: by contract.
    unsafe { mode.write_unaligned(then) };
}

extern "C" fn choosing() {
    if native_active() {
        return;
    }
    // SAFETY: the engine's own function, without arguments, on the thread it is for; what it gives is alive or nothing.
    unsafe {
        let state = std::mem::transmute::<usize, extern "C" fn() -> usize>(STATE.load(Acquire))();
        if state != 0 {
            hold((state + MODE_AT.load(Acquire)) as *mut u32);
        }
    }
}

/// In place of the engine's choice, of whose arguments nothing is known: everything a caller may pass something in is kept.
#[unsafe(naked)]
extern "C" fn choice() {
    core::arch::naked_asm!(
        "pushfq",
        "push rax",
        "push rcx",
        "push rdx",
        "push r8",
        "push r9",
        "push r10",
        "push r11",
        "sub rsp, 0x88",
        "movups [rsp + 0x20], xmm0",
        "movups [rsp + 0x30], xmm1",
        "movups [rsp + 0x40], xmm2",
        "movups [rsp + 0x50], xmm3",
        "movups [rsp + 0x60], xmm4",
        "movups [rsp + 0x70], xmm5",
        "call {choosing}",
        "movups xmm0, [rsp + 0x20]",
        "movups xmm1, [rsp + 0x30]",
        "movups xmm2, [rsp + 0x40]",
        "movups xmm3, [rsp + 0x50]",
        "movups xmm4, [rsp + 0x60]",
        "movups xmm5, [rsp + 0x70]",
        "add rsp, 0x88",
        "pop r11",
        "pop r10",
        "pop r9",
        "pop r8",
        "pop rdx",
        "pop rcx",
        "pop rax",
        "popfq",
        "jmp qword ptr [rip + {engines}]",
        choosing = sym choosing,
        engines = sym CHOICE,
    )
}

/// Byte-verifies `view_state::Update`, `SetViewMode`, `UpdatePresets`, and both `0x5596A781` sites before detouring.
///
/// # Safety
/// `base` is the mapped retail 1.0.2.1 image and no title thread is running yet.
unsafe fn install_native(base: usize) -> Result<(), String> {
    // SAFETY: mapped image by contract.
    let bytes = |rva: usize, len: usize| unsafe { std::slice::from_raw_parts((base + rva) as *const u8, len) };
    if bytes(VIEW_STATE_UPDATE_RVA, VIEW_STATE_UPDATE_ENTRY.len()) != VIEW_STATE_UPDATE_ENTRY {
        return Err(format!("view_state::Update bytes mismatch at +{VIEW_STATE_UPDATE_RVA:#x}"));
    }
    if bytes(SET_VIEW_MODE_RVA, SET_VIEW_MODE_BYTES.len()) != SET_VIEW_MODE_BYTES {
        return Err(format!("SetViewMode bytes mismatch at +{SET_VIEW_MODE_RVA:#x}"));
    }
    if bytes(UPDATE_PRESETS_RVA, UPDATE_PRESETS_ENTRY.len()) != UPDATE_PRESETS_ENTRY {
        return Err(format!("UpdatePresets bytes mismatch at +{UPDATE_PRESETS_RVA:#x}"));
    }
    for rva in INPUT_1P_HASH_RVAS {
        if bytes(rva, INPUT_1P_HASH_BYTES.len()) != INPUT_1P_HASH_BYTES {
            return Err(format!("0x5596a781 action hash mismatch at +{rva:#x}"));
        }
    }
    FN_SET_VIEW_MODE.store(base + SET_VIEW_MODE_RVA, Release);
    FN_UPDATE_PRESETS.store(base + UPDATE_PRESETS_RVA, Release);
    // SAFETY: 8-byte prologue verified above, zero RIP-relative operands, title not running yet.
    unsafe {
        darner_loader::detour(
            base + VIEW_STATE_UPDATE_RVA,
            VIEW_STATE_UPDATE_ENTRY,
            &[],
            view_state_update as *const () as usize,
            &ORIG_UPDATE,
        )
    }
    .map_err(|e| format!("view_state::Update detour at +{VIEW_STATE_UPDATE_RVA:#x}: {e}"))?;
    NATIVE_AVAILABLE.store(true, Release);
    Ok(())
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize, hooks: &'static Hooks) -> Result<(), String> {
    const WHAT: &str = "the choice of the camera";
    let p = super::known(hooks.first_person.as_ref(), WHAT)?;
    STATE.store(base + p.view_state, Release);
    MODE_AT.store(p.view_mode_at, Release);
    if let Some(env_on) = env_native_override(std::env::var("DARNER_NATIVE_1P").ok().as_deref()) {
        NATIVE_ON.store(env_on, Release);
    }
    // Always install legacy `select` hook (no-op when `native_active()`) so `DARNER_NATIVE_1P=0` / live fallback always works.
    // SAFETY: by contract; the hook keeps the function's registers and stack.
    unsafe { super::before(base, &p.select, choice as *const () as usize, &CHOICE, WHAT) }?;
    // Install native `PR #1208` `view_state::Update` hook (non-fatal fallback to legacy on unexpected binary layout).
    // SAFETY: by contract.
    match unsafe { install_native(base) } {
        Ok(()) => {
            if ON.load(Acquire) {
                WANT_APPLY.store(true, Release);
            }
            tracing::info!(
                "first_person: native 1P/3P view_state::Update (+{VIEW_STATE_UPDATE_RVA:#x}) installed (mode={}, DARNER_NATIVE_1P=0 for legacy)",
                if native_enabled() { "native" } else { "legacy" }
            );
        }
        Err(why) => {
            NATIVE_AVAILABLE.store(false, Release);
            tracing::warn!(why, "first_person: native 1P/3P unavailable, staying on legacy select hook");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static SERIAL: Mutex<()> = Mutex::new(());

    fn reset_globals() {
        ON.store(false, Release);
        WANT_APPLY.store(false, Release);
        NATIVE_ON.store(true, Release);
        NATIVE_AVAILABLE.store(false, Release);
        HELD.store(false, Release);
        ENGINES.store(0, Release);
    }

    #[test]
    fn the_view_is_held_and_given_back() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        reset_globals();
        let mut mode = 1u32;
        // SAFETY: a number of the test's.
        let mut choose = || unsafe {
            hold(&mut mode);
            mode
        };
        assert_eq!(choose(), 1);
        set(true);
        // (A second look does not take the 2 for the engine's.)
        assert_eq!([choose(), choose()], [2, 2]);
        set(false);
        assert_eq!([choose(), choose()], [1, 1]);
    }

    #[test]
    fn native_1p_respects_cutscene_locks_and_syncs_native_toggle() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        reset_globals();
        let mut vs = [0u8; 0x100];
        let base = vs.as_mut_ptr() as usize;
        let read_u32 = |off: usize| unsafe { ((base + off) as *const u32).read_unaligned() };
        let write_u8 = |off: usize, v: u8| unsafe { ((base + off) as *mut u8).write_unaligned(v) };

        let set_mode = |p: usize, m: u32| unsafe {
            let prev = ((p + OFF_MODE) as *const u32).read_unaligned();
            if prev != m {
                ((p + 0x9C) as *mut u32).write_unaligned(prev);
                ((p + OFF_MODE) as *mut u32).write_unaligned(m);
            }
        };

        // 1. Cutscene active (`+0xD3 = 1`, cleared during `orig_update` just like `0x4224620`): requesting 1P must NOT fight the cutscene.
        write_u8(OFF_BLOCK_FRAME, 1);
        set(true);
        let mut presets_calls = 0u32;
        unsafe {
            run_native_update(
                base,
                |p| ((p + OFF_BLOCK_FRAME) as *mut u8).write_unaligned(0),
                set_mode,
                |_| presets_calls += 1,
            );
        }
        assert_eq!(read_u32(OFF_MODE), 0, "blocked frame must stay in 3P");
        assert_eq!(presets_calls, 0);
        assert!(WANT_APPLY.load(Acquire), "pending 1P request waits for cutscene to end");

        // 2. Cutscene ends (`+0xD3 == 0`, `+0xE9 == 0`): next update transitions cleanly to 1P via SetViewMode + UpdatePresets.
        unsafe {
            run_native_update(base, |_| {}, set_mode, |_| presets_calls += 1);
        }
        assert_eq!(read_u32(OFF_MODE), THROUGH_THE_EYES);
        assert_eq!(read_u32(0x9C), THIRD_PERSON);
        assert_eq!(presets_calls, 1);
        assert!(!WANT_APPLY.load(Acquire));

        // 3. Steady-state cutscene drops 1P inside `orig_update` and sets `+0xD4 = 1`: hook does NOT fight it.
        unsafe {
            run_native_update(
                base,
                |p| {
                    set_mode(p, THIRD_PERSON);
                    ((p + OFF_RESTORE_1P) as *mut u8).write_unaligned(1);
                },
                set_mode,
                |_| presets_calls += 1,
            );
        }
        assert_eq!(read_u32(OFF_MODE), THIRD_PERSON, "engine cutscene drop must not be overwritten");
        assert_eq!(presets_calls, 1);

        // 4. Native `0x5596A781` input switches back to 1P inside `orig_update`: `on()` stays synced.
        ON.store(false, Release);
        write_u8(OFF_RESTORE_1P, 0);
        unsafe {
            run_native_update(
                base,
                |p| {
                    set_mode(p, THROUGH_THE_EYES);
                    ((p + OFF_SWITCHED) as *mut u8).write_unaligned(1);
                },
                set_mode,
                |_| presets_calls += 1,
            );
        }
        assert!(on(), "native 0x5596A781 switch to 1P must sync on()");

        // 5. User presses F7 to return to 3P -> calls SetViewMode(0) + UpdatePresets and clears `+0xD4`.
        write_u8(OFF_SWITCHED, 0);
        write_u8(OFF_RESTORE_1P, 1);
        set(false);
        unsafe {
            run_native_update(base, |_| {}, set_mode, |_| presets_calls += 1);
        }
        assert_eq!(read_u32(OFF_MODE), THIRD_PERSON);
        assert_eq!(presets_calls, 2);
        assert_eq!(unsafe { ((base + OFF_RESTORE_1P) as *const u8).read_unaligned() }, 0);
        assert_eq!(unsafe { ((base + OFF_PREFER_3P) as *const u8).read_unaligned() }, 1);
    }

    #[test]
    fn parse_native_and_live_fallback_toggle_work() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        reset_globals();
        assert_eq!(parse_native("0"), Some(false));
        assert_eq!(parse_native("off"), Some(false));
        assert_eq!(parse_native("legacy"), Some(false));
        assert_eq!(parse_native("1"), Some(true));
        assert_eq!(parse_native("native"), Some(true));
        assert_eq!(parse_native("garbage"), None);
        assert_eq!(env_native_override(None), None);
        assert_eq!(env_native_override(Some("0")), Some(false));
        assert!(native_enabled());
        set_native(false);
        assert!(!native_enabled());
        set_native(true);
        assert!(native_enabled());
        assert!(WANT_APPLY.load(Acquire));
    }
}
