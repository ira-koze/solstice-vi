//! The game's threads and the process they run in (docs/PC_SYSTEM.md, "Threads").
//!
//! The engine lays its threads out for the console: each on one of fourteen processors, some of them far above the rest. Windows knows better
//! where they run on a PC, so its wishes for places are not passed on. What its arithmetic counts on is kept: numbers next to nothing are nothing.
use std::collections::HashSet;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, GetLastError, HANDLE};
use windows_sys::Win32::Media::timeBeginPeriod;
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::System::Kernel::PROCESSOR_NUMBER;
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::SystemInformation::{
    GROUP_AFFINITY, GetLogicalProcessorInformationEx, RelationCache, RelationProcessorCore, SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
};
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};

use super::imports::Ours;
use super::tasks::lock;

pub(super) fn imports() -> Vec<Ours> {
    const THREADS: &str = "api-ms-win-core-processthreads-l1-1-0.dll";
    vec![
        (THREADS, "CreateThread", create as *const () as usize),
        (THREADS, "SetThreadPriority", priority as *const () as usize),
        ("api-ms-win-core-processthreads-l1-1-2.dll", "SetProcessPriorityBoost", boost as *const () as usize),
        ("api-ms-win-core-processtopology-l1-1-0.dll", "SetThreadGroupAffinity", place as *const () as usize),
        ("api-ms-win-core-synch-l1-2-0.dll", "Sleep", sleep as *const () as usize),
    ]
}

/// Windows does not save power on this process in that way.
fn never(what: u32) -> bool {
    let state = PROCESS_POWER_THROTTLING_STATE { Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION, ControlMask: what, StateMask: 0 };
    let bytes = size_of_val(&state) as u32;
    // SAFETY: a plain setting of this process, which outlives the call.
    unsafe { SetProcessInformation(GetCurrentProcess(), ProcessPowerThrottling, (&raw const state).cast(), bytes) != 0 }
}

/// For a process without a window that somebody waits for: Windows may otherwise keep it on a processor's slow cores. One that works behind
/// everything else (idle priority) is left as it is. Whether it was asked for.
pub(crate) fn somebody_waits() -> bool {
    // SAFETY: a plain question about this process.
    unsafe { GetPriorityClass(GetCurrentProcess()) != IDLE_PRIORITY_CLASS && never(PROCESS_POWER_THROTTLING_EXECUTION_SPEED) }
}

/// What the process asks of Windows for as long as the game runs. On its first thread, before there is a window.
pub(super) fn process() {
    // SAFETY: plain settings of this process and this thread.
    unsafe {
        // It counts in the screen's own pixels.
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        // The engine paces itself with waits of a few milliseconds, which take up to sixteen unless one asks. And it is not slowed down when its
        // window is behind another. (Each by itself: older versions of Windows know only the first.)
        for what in [PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION] {
            never(what);
        }
        timeBeginPeriod(1);
    }
    request_half_ms_timer();
    near_nothing_is_nothing();
}

/// Parses an opt-out/opt-in toggle environment variable (`0`/`off`/`false`/`no` -> `false`; `1`/`on`/`true`/`yes` -> `true`).
fn parse_flag(val: Option<&str>) -> Option<bool> {
    let v = val?.trim();
    if v.is_empty() {
        return None;
    }
    match v.to_ascii_lowercase().as_str() {
        "0" | "false" | "off" | "no" => Some(false),
        "1" | "true" | "on" | "yes" => Some(true),
        _ => None,
    }
}

/// Requests `0.500 ms` Windows timer resolution (`NtSetTimerResolution(5000, TRUE, &actual)`) for tighter
/// frame-pacing and `WaitOnAddress` wake precision (`DARNER_TIMER_HALF_MS=0` opt-out).
fn request_half_ms_timer() {
    if parse_flag(std::env::var("DARNER_TIMER_HALF_MS").ok().as_deref()) == Some(false) {
        return;
    }
    type NtSetTimerResolutionFn = unsafe extern "system" fn(u32, u8, *mut u32) -> i32;
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        const NTDLL: [u16; 10] = [b'n' as u16, b't' as u16, b'd' as u16, b'l' as u16, b'l' as u16, b'.' as u16, b'd' as u16, b'l' as u16, b'l' as u16, 0];
        // SAFETY: `ntdll.dll` is always mapped in every Win32 process; symbol name is NUL-terminated.
        unsafe {
            let module = GetModuleHandleW(NTDLL.as_ptr());
            if module.is_null() {
                return;
            }
            let Some(proc) = GetProcAddress(module, c"NtSetTimerResolution".as_ptr().cast()) else { return };
            let set_res: NtSetTimerResolutionFn = std::mem::transmute(proc);
            let mut actual = 0u32;
            let status = set_res(5000, 1, &mut actual);
            if status >= 0 {
                tracing::info!("threads: timer resolution set to {:.3} ms (DARNER_TIMER_HALF_MS=0: 1.0 ms)", actual as f64 / 10_000.0);
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Wave 8: MMCSS "Games" (DXGKRNL GPU Priority = 8) via runtime `avrt.dll`.
// ---------------------------------------------------------------------------

type AvSetMmThreadCharacteristicsWFn = unsafe extern "system" fn(*const u16, *mut u32) -> HANDLE;
type AvSetMmThreadPriorityFn = unsafe extern "system" fn(HANDLE, i32) -> i32;
type AvRevertMmThreadCharacteristicsFn = unsafe extern "system" fn(HANDLE) -> i32;

struct AvrtApi {
    set_char: AvSetMmThreadCharacteristicsWFn,
    set_prio: Option<AvSetMmThreadPriorityFn>,
    revert: AvRevertMmThreadCharacteristicsFn,
}

// SAFETY: Function pointers exported from `avrt.dll` kept loaded for the process lifetime.
unsafe impl Send for AvrtApi {}
unsafe impl Sync for AvrtApi {}

fn avrt_api() -> Option<&'static AvrtApi> {
    static API: OnceLock<Option<AvrtApi>> = OnceLock::new();
    API.get_or_init(|| {
        const AVRT: [u16; 9] = [b'a' as u16, b'v' as u16, b'r' as u16, b't' as u16, b'.' as u16, b'd' as u16, b'l' as u16, b'l' as u16, 0];
        // SAFETY: standard Win32 system DLL loaded once for process lifetime.
        unsafe {
            let module = LoadLibraryW(AVRT.as_ptr());
            if module.is_null() {
                return None;
            }
            let set_char = GetProcAddress(module, c"AvSetMmThreadCharacteristicsW".as_ptr().cast())?;
            let revert = GetProcAddress(module, c"AvRevertMmThreadCharacteristics".as_ptr().cast())?;
            let set_prio = GetProcAddress(module, c"AvSetMmThreadPriority".as_ptr().cast());
            Some(AvrtApi {
                set_char: std::mem::transmute(set_char),
                set_prio: set_prio.map(|p| std::mem::transmute(p)),
                revert: std::mem::transmute(revert),
            })
        }
    })
    .as_ref()
}

fn mmcss_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_flag(std::env::var("DARNER_MMCSS").ok().as_deref()).unwrap_or(true);
        tracing::info!(on, "threads: MMCSS \"Games\" GPU priority registration (DARNER_MMCSS=0: off)");
        on
    })
}

/// RAII guard reverting MMCSS `"Games"` registration when the owning thread exits.
pub(crate) struct MmcssGuard {
    handle: HANDLE,
}

impl Drop for MmcssGuard {
    fn drop(&mut self) {
        if !self.handle.is_null()
            && let Some(api) = avrt_api()
        {
            // SAFETY: handle returned by `AvSetMmThreadCharacteristicsW` on this thread.
            let _ = unsafe { (api.revert)(self.handle) };
        }
    }
}

/// Registers the calling thread with Windows MMCSS task `"Games"` (`GPU Priority = 8` in DXGKRNL)
/// and raises its MMCSS relative priority to `AVRT_PRIORITY_HIGH`. Reverts automatically on drop.
/// Keep recording workers off MMCSS so `order.rs` `THREAD_PRIORITY_TIME_CRITICAL` boosts stay intact.
pub(crate) fn register_mmcss_games() -> Option<MmcssGuard> {
    if !mmcss_enabled() {
        return None;
    }
    let api = avrt_api()?;
    const GAMES: [u16; 6] = [b'G' as u16, b'a' as u16, b'm' as u16, b'e' as u16, b's' as u16, 0];
    const AVRT_PRIORITY_HIGH: i32 = 1;
    let mut task_index = 0u32;
    // SAFETY: NUL-terminated UTF-16 task name and valid `u32` out-pointer.
    let handle = unsafe { (api.set_char)(GAMES.as_ptr(), &mut task_index) };
    if handle.is_null() {
        return None;
    }
    if let Some(set_prio) = api.set_prio {
        // SAFETY: valid MMCSS handle just acquired on this thread.
        let _ = unsafe { set_prio(handle, AVRT_PRIORITY_HIGH) };
    }
    Some(MmcssGuard { handle })
}

// ---------------------------------------------------------------------------
// Wave 8: Physical-core soft ideal-processor placement (7800X3D / X3D / Hybrid).
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CpuSlot {
    pub(crate) group: u16,
    pub(crate) number: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CoreInfo {
    group: u16,
    mask: usize,
    efficiency_class: u8,
    l3_bytes: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Topology {
    /// One primary logical processor per physical core, ordered best-first (highest EfficiencyClass,
    /// then largest L3 / 3D V-Cache CCD, then lowest logical CPU index).
    primary: Vec<CpuSlot>,
    /// Secondary SMT siblings (for background PSO compilers); falls back to reversed `primary` on non-SMT CPUs.
    secondary: Vec<CpuSlot>,
}

fn plan_topology(cores: &[CoreInfo]) -> Topology {
    let mut ranked: Vec<(CoreInfo, Vec<u8>)> = cores
        .iter()
        .filter_map(|&core| {
            let mut bits = Vec::new();
            let mut m = core.mask;
            while m != 0 {
                let idx = m.trailing_zeros() as u8;
                bits.push(idx);
                m &= m - 1;
            }
            (!bits.is_empty()).then_some((core, bits))
        })
        .collect();
    ranked.sort_by_key(|(core, bits)| (std::cmp::Reverse(core.efficiency_class), std::cmp::Reverse(core.l3_bytes), core.group, bits[0]));
    let mut primary = Vec::with_capacity(ranked.len());
    let mut secondary = Vec::with_capacity(ranked.len());
    for (core, bits) in ranked {
        primary.push(CpuSlot { group: core.group, number: bits[0] });
        for &sib in &bits[1..] {
            secondary.push(CpuSlot { group: core.group, number: sib });
        }
    }
    if secondary.is_empty() {
        secondary = primary.iter().rev().copied().collect();
    }
    Topology { primary, secondary }
}

fn query_processor_info(rel: i32) -> Vec<u8> {
    let mut len = 0u32;
    // SAFETY: standard two-call size-probe pattern for `GetLogicalProcessorInformationEx`.
    unsafe {
        let ok = GetLogicalProcessorInformationEx(rel, std::ptr::null_mut(), &mut len);
        if ok != 0 || GetLastError() != ERROR_INSUFFICIENT_BUFFER || len == 0 {
            return Vec::new();
        }
        let mut buf = vec![0u8; len as usize];
        if GetLogicalProcessorInformationEx(rel, buf.as_mut_ptr().cast(), &mut len) == 0 {
            return Vec::new();
        }
        buf.truncate(len as usize);
        buf
    }
}

fn discover_topology() -> Topology {
    let mut l3_domains: Vec<(u16, usize, u32)> = Vec::new();
    let cache_buf = query_processor_info(RelationCache);
    let mut offset = 0usize;
    while offset + size_of::<u32>() * 2 <= cache_buf.len() {
        // SAFETY: buffer filled by `GetLogicalProcessorInformationEx`, walked by reported `Size`.
        let info = unsafe { &*(cache_buf.as_ptr().add(offset).cast::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>()) };
        let size = info.Size as usize;
        if size == 0 || offset + size > cache_buf.len() {
            break;
        }
        if info.Relationship == RelationCache {
            // SAFETY: active union variant matches `RelationCache`.
            let cache = unsafe { &info.Anonymous.Cache };
            if cache.Level == 3 {
                // SAFETY: `GroupMask` is valid when `GroupCount == 0` or `1` (standard cache domain).
                let gm = unsafe { cache.Anonymous.GroupMask };
                l3_domains.push((gm.Group, gm.Mask, cache.CacheSize));
            }
        }
        offset += size;
    }

    let mut cores = Vec::new();
    let core_buf = query_processor_info(RelationProcessorCore);
    offset = 0;
    while offset + size_of::<u32>() * 2 <= core_buf.len() {
        // SAFETY: buffer filled by `GetLogicalProcessorInformationEx`, walked by reported `Size`.
        let info = unsafe { &*(core_buf.as_ptr().add(offset).cast::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>()) };
        let size = info.Size as usize;
        if size == 0 || offset + size > core_buf.len() {
            break;
        }
        if info.Relationship == RelationProcessorCore {
            // SAFETY: active union variant matches `RelationProcessorCore`.
            let proc = unsafe { &info.Anonymous.Processor };
            let gm = proc.GroupMask[0];
            let l3_bytes = l3_domains
                .iter()
                .filter(|&&(g, m, _)| g == gm.Group && (m & gm.Mask) != 0)
                .map(|&(_, _, sz)| sz)
                .max()
                .unwrap_or(0);
            cores.push(CoreInfo { group: gm.Group, mask: gm.Mask, efficiency_class: proc.EfficiencyClass, l3_bytes });
        }
        offset += size;
    }
    plan_topology(&cores)
}

fn core_placement_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_flag(std::env::var("DARNER_CORE_PLACEMENT").ok().as_deref()).unwrap_or(true);
        tracing::info!(on, "threads: physical-core soft ideal-processor placement (DARNER_CORE_PLACEMENT=0: off)");
        on
    })
}

fn topology() -> &'static Topology {
    static TOPO: OnceLock<Topology> = OnceLock::new();
    TOPO.get_or_init(|| {
        let topo = discover_topology();
        tracing::info!(
            "threads: CPU topology: {} physical primary cores ({:?}), {} secondary SMT slots ({:?})",
            topo.primary.len(),
            topo.primary.iter().map(|s| s.number).collect::<Vec<_>>(),
            topo.secondary.len(),
            topo.secondary.iter().map(|s| s.number).collect::<Vec<_>>(),
        );
        topo
    })
}

fn set_ideal_processor(thread: HANDLE, slot: CpuSlot) -> bool {
    let ideal = PROCESSOR_NUMBER { Group: slot.group, Number: slot.number, Reserved: 0 };
    // SAFETY: soft OS scheduler hint on a valid thread handle; never restricts affinity.
    unsafe { SetThreadIdealProcessorEx(thread, &ideal, std::ptr::null_mut()) != 0 }
}

/// Soft-places a background worker thread (e.g. `pipelines 0..7` PSO compiler) on a secondary SMT sibling
/// so background compiles stay off primary physical Zen 4 / P-core recording threads.
pub(crate) fn place_background_worker(index: usize) {
    if !core_placement_enabled() {
        return;
    }
    let topo = topology();
    if let Some(&slot) = topo.secondary.get(index % topo.secondary.len().max(1)) {
        // SAFETY: current thread pseudo-handle.
        let _ = set_ideal_processor(unsafe { GetCurrentThread() }, slot);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RenderRole {
    Draws,
    Records,
}

static RECORD_SLOT: AtomicUsize = AtomicUsize::new(0);

/// On this thread numbers too small to be written in the usual way count as zero, as in every thread of the game's on the console.
fn near_nothing_is_nothing() {
    const RESULTS: u32 = 0x8000;
    const OPERANDS: u32 = 0x0040;
    let mut control = 0u32;
    // SAFETY: the thread's own control word for such arithmetic.
    unsafe {
        std::arch::asm!("stmxcsr [{}]", in(reg) &raw mut control, options(nostack));
        control |= RESULTS | OPERANDS;
        std::arch::asm!("ldmxcsr [{}]", in(reg) &raw const control, options(nostack));
    }
}

struct Begins {
    routine: LPTHREAD_START_ROUTINE,
    own: *mut c_void,
    mmcss_games: bool,
}

unsafe extern "system" fn begins(at: *mut c_void) -> u32 {
    // SAFETY: made by `create` for this thread alone.
    let Begins { routine, own, mmcss_games } = *unsafe { Box::from_raw(at.cast::<Begins>()) };
    near_nothing_is_nothing();
    let _mmcss = if mmcss_games { register_mmcss_games() } else { None };
    // SAFETY: the engine's routine, with what it wants to have there.
    routine.map_or(0, |routine| unsafe { routine(own) })
}

unsafe extern "system" fn create(
    security: *const SECURITY_ATTRIBUTES,
    stack: usize,
    routine: LPTHREAD_START_ROUTINE,
    own: *mut c_void,
    flags: u32,
    number: *mut u32,
) -> HANDLE {
    // SAFETY: `base` is the mapped build image when non-zero; `own` is the engine's start block.
    let role = if super::base() != 0 {
        unsafe { render_role(super::base(), routine.map_or(0, |r| r as usize), own as usize) }
    } else {
        None
    };
    let at = Box::into_raw(Box::new(Begins { routine, own, mmcss_games: role == Some(RenderRole::Draws) }));
    // SAFETY: as the engine asked, with ours in front.
    unsafe {
        let thread = CreateThread(security, stack, Some(begins), at.cast(), flags, number);
        if thread.is_null() {
            drop(Box::from_raw(at));
        } else {
            let which = GetThreadId(thread);
            if core_placement_enabled()
                && let Some(r) = role
            {
                let topo = topology();
                if !topo.primary.is_empty() {
                    let slot = match r {
                        RenderRole::Records => {
                            let idx = RECORD_SLOT.fetch_add(1, Relaxed);
                            topo.primary[idx % topo.primary.len()]
                        }
                        RenderRole::Draws => topo.primary[0],
                    };
                    if set_ideal_processor(thread, slot) {
                        tracing::info!("threads: {r:?} ({which}) ideal processor -> group {} cpu {}", slot.group, slot.number);
                    }
                }
            }
            if effective_holds() {
                // (A number that was another thread's before is no longer that one's.)
                let draws = role.is_some();
                let mut held = lock(&HELD);
                let held = held.get_or_insert_default();
                if draws && held.insert(which) {
                    SetThreadPriority(thread, at_most(THREAD_PRIORITY_HIGHEST, processors()));
                    tracing::info!("threads: one that draws ({which}) stands as high as the game's other workers");
                } else if !draws {
                    held.remove(&which);
                }
            }
        }
        thread
    }
}

/// The engine's threads that draw and record are to stand as high as its workers, which spin while they wait.
static HOLDS: AtomicBool = AtomicBool::new(false);
static HELD: Mutex<Option<HashSet<u32>>> = Mutex::new(None);

/// Resolves whether render/recording threads are held at `THREAD_PRIORITY_HIGHEST`.
/// On `>= 16` logical CPUs (e.g. 7800X3D 8C/16T), defaults ON unless `DARNER_RECORD_SIDE=0`.
fn resolve_holds(asked: bool, env: Option<&str>, cpus: usize) -> bool {
    if let Some(explicit) = parse_flag(env) {
        return explicit;
    }
    asked || cpus >= 16
}

fn effective_holds() -> bool {
    resolve_holds(HOLDS.load(Relaxed), std::env::var("DARNER_RECORD_SIDE").ok().as_deref(), processors())
}

/// Before the engine makes its threads. From Darner's `recordside.rs` (GPL-3.0-or-later).
pub(crate) fn hold_render_threads(on: bool) {
    HOLDS.store(on, Relaxed);
}

/// Whether a thread that begins at `routine` with `own` is the title's render (`Draws`) or recording (`Records`)
/// thread: the engine begins all of its threads at one place, with a block whose first word is what the thread is for.
///
/// # Safety
/// `base`: the program of the build this is for; `own`: what it gives the thread.
unsafe fn render_role(base: usize, routine: usize, own: usize) -> Option<RenderRole> {
    const BEGINS: usize = 0x221_5EA0;
    const DRAWS: usize = 0x23C_EFB0;
    const RECORDS: usize = 0x43C_4140;
    if routine != base + BEGINS || own == 0 {
        return None;
    }
    // SAFETY: by contract; what begins there reads the same word.
    match unsafe { (own as *const usize).read_unaligned() }.wrapping_sub(base) {
        DRAWS => Some(RenderRole::Draws),
        RECORDS => Some(RenderRole::Records),
        _ => None,
    }
}

/// Whether a thread that begins at `routine` with `own` is one of those.
///
/// # Safety
/// Same as [`render_role`].
#[cfg(test)]
unsafe fn draws(base: usize, routine: usize, own: usize) -> bool {
    unsafe { render_role(base, routine, own).is_some() }
}

fn processors() -> usize {
    static PROCESSORS: OnceLock<usize> = OnceLock::new();
    *PROCESSORS.get_or_init(|| std::thread::available_parallelism().map_or(1, |n| n.get()))
}

/// How high a thread may stand where there are few processors: the engine's many threads far above the rest would leave the driver's none.
fn at_most(wish: i32, processors: usize) -> i32 {
    const FEW: usize = 12;
    if processors <= FEW && (THREAD_PRIORITY_ABOVE_NORMAL + 1..THREAD_PRIORITY_TIME_CRITICAL).contains(&wish) {
        THREAD_PRIORITY_ABOVE_NORMAL
    } else {
        wish
    }
}

/// How low a thread may stand: the engine's "idle" and "lowest" ones, the one that loads the streamed world among them, are "below normal". On the
/// console they have what the rest of the game leaves of its processors. On a PC other programs and the driver's compiler stand there as well, and
/// with all processors busy such a thread stood ready for seconds and did not run. Below normal is still under every thread that works on a frame.
/// The rule is Darner's (`darner-hle` `placement.rs`, `title_priority`), as is `DARNER_TITLE_PRIORITIES=0`, which passes the wish on.
fn at_least(wish: i32) -> i32 {
    if (THREAD_PRIORITY_IDLE..=THREAD_PRIORITY_LOWEST).contains(&wish) { THREAD_PRIORITY_BELOW_NORMAL } else { wish }
}

fn lifts() -> bool {
    static LIFTS: OnceLock<bool> = OnceLock::new();
    *LIFTS.get_or_init(|| {
        let lifts = std::env::var_os("DARNER_TITLE_PRIORITIES").is_none_or(|value| value != "0");
        tracing::info!(lifts, "threads: the game's idle and lowest ones stand below normal (DARNER_TITLE_PRIORITIES=0: as it asks)");
        lifts
    })
}

extern "system" fn priority(thread: HANDLE, wish: i32) -> i32 {
    // SAFETY: the engine's thread.
    unsafe {
        let held = effective_holds() && lock(&HELD).as_ref().is_some_and(|held| held.contains(&GetThreadId(thread)));
        let wish = if held { THREAD_PRIORITY_HIGHEST } else if lifts() { at_least(wish) } else { wish };
        SetThreadPriority(thread, at_most(wish, processors()))
    }
}

/// (Windows lifts a thread that was just woken a little. The console's games do without.)
extern "system" fn boost(_process: HANDLE, _off: i32) -> i32 {
    1
}

/// The thread stays where Windows puts it.
extern "system" fn place(thread: HANDLE, _wish: *const GROUP_AFFINITY, before: *mut GROUP_AFFINITY) -> i32 {
    // SAFETY: the engine's thread, and its room for the answer.
    if before.is_null() { 1 } else { unsafe { GetThreadGroupAffinity(thread, before) } }
}

/// `Sleep`. Captures the caller's return address so first-load file-polling sleeps
/// (`crate::engine::fast_startup::polling`) spin briefly and yield instead of sleeping 1–2 ms.
#[unsafe(naked)]
extern "system" fn sleep(_ms: u32) {
    core::arch::naked_asm!("mov rdx, [rsp]", "jmp {from}", from = sym sleep_from)
}

extern "system" fn sleep_from(ms: u32, caller: usize) {
    let base = super::base();
    if base != 0 && crate::engine::fast_startup::active() {
        let place = caller.wrapping_sub(base);
        if crate::engine::fast_startup::polling(place, ms) {
            let began = std::time::Instant::now();
            while began.elapsed().as_micros() < 25 {
                std::hint::spin_loop();
            }
            std::thread::yield_now();
            return;
        }
    }
    // SAFETY: as the engine asked.
    unsafe { Sleep(ms) };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn control() -> u32 {
        let mut control = 0u32;
        // SAFETY: as above.
        unsafe { std::arch::asm!("stmxcsr [{}]", in(reg) &raw mut control, options(nostack)) };
        control & 0x8040
    }

    #[test]
    fn a_thread_of_the_games_begins_with_its_arithmetic() {
        unsafe extern "system" fn routine(own: *mut c_void) -> u32 {
            // SAFETY: the test's own number.
            unsafe { own.cast::<u32>().write(control()) };
            41
        }
        let mut seen = 0u32;
        // SAFETY: a thread that is waited for.
        unsafe {
            let thread = create(std::ptr::null(), 0, Some(routine), (&raw mut seen).cast(), 0, std::ptr::null_mut());
            assert!(!thread.is_null());
            WaitForSingleObject(thread, INFINITE);
            let mut code = 0;
            assert!(GetExitCodeThread(thread, &mut code) != 0 && code == 41);
        }
        assert_eq!((seen, control()), (0x8040, 0));
    }

    #[test]
    fn the_threads_that_draw_are_known_by_what_they_are_for() {
        const BASE: usize = 0x1_4000_0000;
        let of = |begins: usize, what: usize| {
            let own = [BASE + what, 0];
            // SAFETY: a block of the test's.
            unsafe { draws(BASE, BASE + begins, own.as_ptr() as usize) }
        };
        assert!(of(0x221_5EA0, 0x23C_EFB0) && of(0x221_5EA0, 0x43C_4140));
        assert!(!of(0x221_5EA0, 0x221_C1F0) && !of(0x1234, 0x23C_EFB0));
    }

    #[test]
    fn few_processors_hold_priorities_down() {
        let all = [-15, -1, 0, 1, 2, 15];
        assert_eq!(all.map(|wish| at_most(wish, 8)), [-15, -1, 0, 1, 1, 15]);
        assert_eq!(all.map(|wish| at_most(wish, 16)), all);
    }

    #[test]
    fn a_thread_that_asks_for_idle_stands_below_normal() {
        assert_eq!([-15, -2, -1, 0, 1, 2, 15].map(at_least), [-1, -1, -1, 0, 1, 2, 15]);
        // What Windows is told, on a thread of the test's.
        let stands = |wish| {
            std::thread::spawn(move || {
                // SAFETY: the thread's own handle.
                unsafe {
                    assert!(priority(GetCurrentThread(), wish) != 0);
                    GetThreadPriority(GetCurrentThread())
                }
            })
            .join()
            .unwrap()
        };
        assert_eq!([THREAD_PRIORITY_IDLE, THREAD_PRIORITY_LOWEST, THREAD_PRIORITY_NORMAL].map(stands), [-1, -1, 0]);
    }

    #[test]
    fn places_are_asked_for_and_not_taken() {
        // SAFETY: this thread, and room for the answer.
        unsafe {
            let (mut now, mut before): (GROUP_AFFINITY, GROUP_AFFINITY) = (std::mem::zeroed(), std::mem::zeroed());
            let wish = GROUP_AFFINITY { Mask: 1, Group: 0, Reserved: [0; 3] };
            assert_eq!(place(GetCurrentThread(), &wish, &mut before), 1);
            assert!(GetThreadGroupAffinity(GetCurrentThread(), &mut now) != 0);
            assert!(before.Mask == now.Mask && now.Mask.count_ones() > 1);
        }
    }

    #[test]
    fn a_process_somebody_waits_for_is_not_slowed_down() {
        // SAFETY: a plain question about this process.
        let behind_everything = unsafe { GetPriorityClass(GetCurrentProcess()) } == IDLE_PRIORITY_CLASS;
        // (The tests may run at that priority themselves: then nothing is asked for.)
        assert_eq!(somebody_waits(), !behind_everything);
        assert!(never(PROCESS_POWER_THROTTLING_EXECUTION_SPEED));
        let mut state = PROCESS_POWER_THROTTLING_STATE { Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION, ControlMask: 0, StateMask: 0 };
        let bytes = size_of_val(&state) as u32;
        // SAFETY: a plain question about this process.
        let said = unsafe { GetProcessInformation(GetCurrentProcess(), ProcessPowerThrottling, (&raw mut state).cast(), bytes) };
        assert!(said != 0 && state.ControlMask & PROCESS_POWER_THROTTLING_EXECUTION_SPEED != 0);
        assert_eq!(state.StateMask & PROCESS_POWER_THROTTLING_EXECUTION_SPEED, 0);
    }

    #[test]
    fn topology_planner_spreads_primary_cores_and_prefers_vcache_and_pcores() {
        // 1. Ryzen 7 7800X3D: 8C/16T single CCD with 96 MiB L3.
        let r7800x3d: Vec<CoreInfo> = (0..8)
            .map(|c| CoreInfo { group: 0, mask: 0b11usize << (c * 2), efficiency_class: 0, l3_bytes: 96 << 20 })
            .collect();
        let t = plan_topology(&r7800x3d);
        assert_eq!(t.primary.iter().map(|s| s.number).collect::<Vec<_>>(), vec![0, 2, 4, 6, 8, 10, 12, 14]);
        assert_eq!(t.secondary.iter().map(|s| s.number).collect::<Vec<_>>(), vec![1, 3, 5, 7, 9, 11, 13, 15]);

        // 2. Dual-CCD 7950X3D: CCD0 (96 MiB V-Cache, CPUs 0..15) vs CCD1 (32 MiB, CPUs 16..31) passed unsorted.
        let mut r7950x3d = Vec::new();
        for c in 8..16 {
            r7950x3d.push(CoreInfo { group: 0, mask: 0b11usize << (c * 2), efficiency_class: 0, l3_bytes: 32 << 20 });
        }
        for c in 0..8 {
            r7950x3d.push(CoreInfo { group: 0, mask: 0b11usize << (c * 2), efficiency_class: 0, l3_bytes: 96 << 20 });
        }
        let t2 = plan_topology(&r7950x3d);
        assert_eq!(t2.primary[..8].iter().map(|s| s.number).collect::<Vec<_>>(), vec![0, 2, 4, 6, 8, 10, 12, 14]);

        // 3. Hybrid Intel (4 P-cores Eff=1 SMT + 4 E-cores Eff=0 non-SMT): P-cores must sort first.
        let hybrid = vec![
            CoreInfo { group: 0, mask: 1 << 8, efficiency_class: 0, l3_bytes: 24 << 20 },
            CoreInfo { group: 0, mask: 1 << 9, efficiency_class: 0, l3_bytes: 24 << 20 },
            CoreInfo { group: 0, mask: 0b11 << 0, efficiency_class: 1, l3_bytes: 24 << 20 },
            CoreInfo { group: 0, mask: 0b11 << 2, efficiency_class: 1, l3_bytes: 24 << 20 },
        ];
        let t3 = plan_topology(&hybrid);
        assert_eq!(t3.primary.iter().map(|s| s.number).collect::<Vec<_>>(), vec![0, 2, 8, 9]);
        assert_eq!(t3.secondary.iter().map(|s| s.number).collect::<Vec<_>>(), vec![1, 3]);

        // 4. Non-SMT 4C/4T: secondary falls back cleanly to reversed primary (never empty).
        let nosmt: Vec<CoreInfo> = (0..4).map(|c| CoreInfo { group: 0, mask: 1 << c, efficiency_class: 0, l3_bytes: 16 << 20 }).collect();
        let t4 = plan_topology(&nosmt);
        assert_eq!(t4.primary.iter().map(|s| s.number).collect::<Vec<_>>(), vec![0, 1, 2, 3]);
        assert_eq!(t4.secondary.iter().map(|s| s.number).collect::<Vec<_>>(), vec![3, 2, 1, 0]);
    }

    #[test]
    fn live_topology_mmcss_and_record_side_defaults_work() {
        // Live Windows topology discovery on this CPU.
        let topo = discover_topology();
        assert!(!topo.primary.is_empty(), "must discover >= 1 physical core");
        assert!(!topo.secondary.is_empty(), "must provide >= 1 secondary slot");
        if processors() > topo.primary.len() {
            // On SMT CPUs like 7800X3D, primary and secondary logical CPU sets are disjoint.
            let prim: HashSet<u8> = topo.primary.iter().map(|s| s.number).collect();
            assert!(topo.secondary.iter().all(|s| !prim.contains(&s.number)), "SMT siblings must not overlap primary cores");
        }
        // Soft ideal-processor assignment succeeds on a test thread without locking affinity.
        let slot = topo.secondary[0];
        let ok = std::thread::spawn(move || set_ideal_processor(unsafe { GetCurrentThread() }, slot)).join().unwrap();
        assert!(ok, "SetThreadIdealProcessorEx must succeed");

        // Live MMCSS "Games" registration + clean Drop revert on a worker thread.
        let mmcss_ok = std::thread::spawn(|| {
            let guard = register_mmcss_games();
            let active = guard.is_some();
            drop(guard);
            active
        })
        .join()
        .unwrap();
        assert!(mmcss_ok, "MMCSS \"Games\" registration must succeed on Windows 11");

        // Record-side default policy: ON for >= 16 logical CPUs unless DARNER_RECORD_SIDE=0.
        assert!(resolve_holds(false, None, 16));
        assert!(!resolve_holds(false, Some("0"), 16));
        assert!(!resolve_holds(true, Some("off"), 16));
        assert!(!resolve_holds(false, None, 12));
        assert!(resolve_holds(true, None, 12));
        assert!(resolve_holds(false, Some("1"), 8));

        // Render role classification distinguishes Draws vs Records vs other workers.
        const BASE: usize = 0x1_4000_0000;
        let d_block = [BASE + 0x23C_EFB0, 0];
        let r_block = [BASE + 0x43C_4140, 0];
        let o_block = [BASE + 0x221_C1F0, 0];
        unsafe {
            assert_eq!(render_role(BASE, BASE + 0x221_5EA0, d_block.as_ptr() as usize), Some(RenderRole::Draws));
            assert_eq!(render_role(BASE, BASE + 0x221_5EA0, r_block.as_ptr() as usize), Some(RenderRole::Records));
            assert_eq!(render_role(BASE, BASE + 0x221_5EA0, o_block.as_ptr() as usize), None);
        }
    }

    #[test]
    fn fast_startup_sleep_thunk_returns_cleanly() {
        let ours: extern "system" fn(u32) = sleep;
        ours(0);
        ours(1);
    }
}
