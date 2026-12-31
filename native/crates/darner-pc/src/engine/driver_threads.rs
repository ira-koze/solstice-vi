//! Keeps the D3D12 runtime's background shader-compiler threads off the
//! title's hot cores (`DARNER_DRIVER_THREADS`: on unless `0` or `off`; `ab`
//! alternates every 10 s for A/B measurement).
//!
//! Ported from `ERROR890 / Mothercore v0.4.3` (`crates/mothercore-gpu/src/driverthreads.rs`,
//! originally from CoinTosser `3d31dabeb2aaff032fe1d8b49998526d51326f27`, GPL-3.0-or-later).
//!
//! The Direct3D 12 runtime runs background driver shader re-optimization on
//! threads named `"D3D Background Thread 0"`..`"7"` at idle priority. Even at
//! idle priority, those threads occupy SMT siblings of the physical cores
//! running the main thread and the 8 parallel D3D12 command-list recording
//! workers, stealing L1/L2 cache and execution ports for minutes after
//! pipeline compilation. Pinning ONLY those named background threads to the
//! last physical core (e.g. logical CPUs 14 & 15, mask `0xC000`, on an
//! 8C/16T Ryzen 7 7800X3D) leaves cores 0..6 completely uncontested. With
//! fewer than 12 logical processors, nothing is moved.

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, LocalFree};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessAffinityMask, GetThreadDescription, GetThreadId, GetThreadTimes, SetThreadAffinityMask,
    THREAD_QUERY_INFORMATION, THREAD_SET_INFORMATION,
};

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    /// The thread after `thread` (null: the first) of `process`, as a new
    /// handle with `access`; negative behind the last.
    fn NtGetNextThread(process: HANDLE, thread: HANDLE, access: u32, attributes: u32, flags: u32, next: *mut HANDLE) -> i32;
}

/// What `DARNER_DRIVER_THREADS` asks for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    /// `0` or `off`: the threads run where Windows puts them.
    Free,
    /// Unset, `1`, `on` or anything else: pinned to the last physical core.
    Kept,
    /// `ab`: alternates kept/free every two ticks (~10 s) for A/B measurement.
    Turns,
}

fn mode_of(value: Option<&str>) -> Mode {
    match value.map(str::trim) {
        Some(v) if v == "0" || v.eq_ignore_ascii_case("off") => Mode::Free,
        Some(v) if v.eq_ignore_ascii_case("ab") => Mode::Turns,
        _ => Mode::Kept,
    }
}

/// Of the processors `allowed` (a bit each), the last physical core's pair:
/// the highest two bits, which Windows numbers side-by-side for one SMT core.
/// `None` with fewer than twelve logical processors.
fn last_core(allowed: usize) -> Option<usize> {
    if allowed.count_ones() < 12 {
        return None;
    }
    let highest = |mask: usize| 1usize << (usize::BITS - 1 - mask.leading_zeros());
    let first = highest(allowed);
    Some(first | highest(allowed & !first))
}

/// One of the runtime's background threads; its handle stays open for the run.
struct Thread {
    id: u32,
    handle: isize,
    /// The processor time it had taken at the last check, in 100 ns.
    ran: u64,
}

#[derive(Default)]
struct State {
    threads: Vec<Thread>,
    ticks: u32,
    kept: bool,
    last: Option<Instant>,
    working: bool,
}

/// The processor time of `thread` so far, in 100 ns (0 if unreadable).
fn ran(thread: isize) -> u64 {
    let mut times = [FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }; 4];
    let [made, gone, kernel, user] = &mut times;
    // SAFETY: an open handle of ours and four places to write to.
    if unsafe { GetThreadTimes(thread as HANDLE, made, gone, kernel, user) } == 0 {
        return 0;
    }
    let whole = |t: &FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
    whole(kernel) + whole(user)
}

/// Whether `thread` is one of the D3D12 runtime's background threads, by its name.
fn background(thread: HANDLE) -> bool {
    let mut text: windows_sys::core::PWSTR = std::ptr::null_mut();
    // SAFETY: an open handle; the returned wide string is freed with `LocalFree`.
    unsafe {
        if GetThreadDescription(thread, &mut text) < 0 || text.is_null() {
            return false;
        }
        let ours = "D3D Background Thread".encode_utf16().enumerate().all(|(i, c)| *text.add(i) == c);
        LocalFree(text.cast());
        ours
    }
}

/// Adds any newly spawned `"D3D Background Thread*"` threads to `threads`.
fn look(threads: &mut Vec<Thread>) -> usize {
    let before = threads.len();
    let mut at: HANDLE = std::ptr::null_mut();
    let mut close = false;
    loop {
        let mut next: HANDLE = std::ptr::null_mut();
        // SAFETY: this process, and the previous thread handle, still open.
        let status = unsafe { NtGetNextThread(GetCurrentProcess(), at, THREAD_QUERY_INFORMATION | THREAD_SET_INFORMATION, 0, 0, &mut next) };
        if close {
            // SAFETY: handle from this walk that no entry keeps.
            unsafe { CloseHandle(at) };
        }
        if status < 0 || next.is_null() {
            break;
        }
        at = next;
        // SAFETY: open thread handle.
        let id = unsafe { GetThreadId(at) };
        let keep = background(at) && !threads.iter().any(|t| t.id == id);
        if keep {
            threads.push(Thread { id, handle: at as isize, ran: ran(at as isize) });
        }
        close = !keep;
    }
    threads.len() - before
}

/// Scans for new D3D12 background threads and enforces their affinity mask.
pub(crate) fn tick() {
    static MODE: OnceLock<Mode> = OnceLock::new();
    static PLACES: OnceLock<Option<(usize, usize)>> = OnceLock::new();
    static STATE: Mutex<Option<State>> = Mutex::new(None);
    let mode = *MODE.get_or_init(|| mode_of(std::env::var("DARNER_DRIVER_THREADS").ok().as_deref()));
    if mode == Mode::Free {
        return;
    }
    let places = *PLACES.get_or_init(|| {
        let (mut process, mut system) = (0usize, 0usize);
        // SAFETY: current process pseudo-handle and two valid output pointers.
        let read = unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut process, &mut system) } != 0;
        let core = if read { last_core(process) } else { None };
        match core {
            Some(core) => tracing::info!(
                "driver threads (Mothercore v0.4.3; DARNER_DRIVER_THREADS): {} on processors {core:#x} of {process:#x}",
                if mode == Mode::Turns { "by turns kept" } else { "kept" },
            ),
            None => tracing::info!(
                "driver threads (DARNER_DRIVER_THREADS): left free with {} logical processors",
                process.count_ones(),
            ),
        }
        core.map(|core| (process, core))
    });
    let Some((all, core)) = places else { return };
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let state = state.get_or_insert_with(|| State { kept: true, ..State::default() });
    let now = Instant::now();
    let passed = state.last.replace(now).map_or(0.0, |last| (now - last).as_secs_f64());
    let mut taken = 0u64;
    for t in &mut state.threads {
        let so_far = ran(t.handle);
        taken += so_far.saturating_sub(t.ran);
        t.ran = so_far;
    }
    let busy = if passed > 0.0 { taken as f64 / 1e7 / passed } else { 0.0 };
    let was = state.kept;
    let new = look(&mut state.threads);
    state.ticks = state.ticks.wrapping_add(1);
    if mode == Mode::Turns && state.ticks.is_multiple_of(2) {
        state.kept = !state.kept;
    }
    if new > 0 || state.kept != was {
        let mask = if state.kept { core } else { all };
        for t in &state.threads {
            // SAFETY: open handle with `THREAD_SET_INFORMATION`.
            unsafe { SetThreadAffinityMask(t.handle as HANDLE, mask) };
        }
    }
    let way = |kept: bool| if kept { "on the last core" } else { "free" };
    if mode == Mode::Turns {
        tracing::info!(
            "driver threads (DARNER_DRIVER_THREADS=ab): {} over last window, {} now; {} threads, {busy:.2} CPUs busy",
            way(was),
            way(state.kept),
            state.threads.len(),
        );
    } else if new > 0 {
        tracing::info!("driver threads: {} D3D background thread(s) pinned {}", state.threads.len(), way(state.kept));
    } else if busy > 0.5 && !state.working {
        state.working = true;
        tracing::info!("driver threads: background shader re-optimization active ({busy:.1} CPUs busy)");
    } else if busy < 0.02 && state.working && passed > 0.0 {
        state.working = false;
        tracing::info!("driver threads: background shader re-optimization idle");
    }
}

/// Starts the ultra-lightweight background watcher thread (once per process)
/// that pins D3D12 runtime background threads onto the last physical core.
pub fn install() {
    static STARTED: OnceLock<()> = OnceLock::new();
    let mode = mode_of(std::env::var("DARNER_DRIVER_THREADS").ok().as_deref());
    if mode == Mode::Free {
        tracing::info!("driver threads: off (DARNER_DRIVER_THREADS=0)");
        return;
    }
    STARTED.get_or_init(|| {
        let _ = std::thread::Builder::new().name("solstice-driver-threads".into()).spawn(|| {
            // Catch D3D Background Threads quickly during initial pipeline load, then poll every 5 s.
            tick();
            std::thread::sleep(Duration::from_millis(1500));
            tick();
            std::thread::sleep(Duration::from_millis(2500));
            loop {
                tick();
                std::thread::sleep(Duration::from_secs(5));
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::{Mode, background, last_core, look, mode_of};

    #[test]
    fn the_switch_is_on_unless_it_says_off() {
        for (value, mode) in [
            (None, Mode::Kept),
            (Some(""), Mode::Kept),
            (Some("0"), Mode::Free),
            (Some(" Off "), Mode::Free),
            (Some("1"), Mode::Kept),
            (Some(" On "), Mode::Kept),
            (Some("ab"), Mode::Turns),
            (Some("AB\r\n"), Mode::Turns),
        ] {
            assert_eq!(mode_of(value), mode, "{value:?}");
        }
    }

    #[test]
    fn the_last_core_is_the_highest_two_processors_allowed() {
        // 8C/16T Ryzen 7 7800X3D (`0xFFFF`) -> logical CPUs 14 & 15 (`0xC000`).
        assert_eq!(last_core(0xFFFF), Some(0xC000));
        assert_eq!(last_core(0x0FFF), Some(0x0C00));
        assert_eq!(last_core(0xFFFF_FFFF), Some(0xC000_0000));
        assert_eq!(last_core(usize::MAX), Some(0b11 << (usize::BITS - 2)));
        assert_eq!(last_core(0b1011_1111_1111_1111), Some(0b1010_0000_0000_0000));
        assert_eq!(last_core(0x07FF), None);
        assert_eq!(last_core(0xFF), None);
        assert_eq!(last_core(0), None);
    }

    #[test]
    fn finds_threads_by_their_name_once_each() {
        use std::sync::mpsc::channel;
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetCurrentThreadId, SetThreadDescription};

        let (named, ready) = channel();
        let mut hold = Vec::new();
        let mut made = Vec::new();
        for name in ["D3D Background Thread 0", "D3D Background Thread 1", "D3D Background", "solstice-relay"] {
            let (go, wait) = channel::<()>();
            let named = named.clone();
            hold.push(go);
            made.push(std::thread::spawn(move || {
                let text: Vec<u16> = name.encode_utf16().chain([0]).collect();
                // SAFETY: current thread pseudo-handle and null-terminated UTF-16 string.
                unsafe { SetThreadDescription(GetCurrentThread(), text.as_ptr()) };
                // SAFETY: current thread id and pseudo-handle.
                named.send(unsafe { (GetCurrentThreadId(), background(GetCurrentThread())) }).unwrap();
                let _ = wait.recv();
            }));
        }
        let answers: Vec<(u32, bool)> = (0..4).map(|_| ready.recv().unwrap()).collect();
        assert_eq!(answers.iter().filter(|a| a.1).count(), 2);

        let mut threads = Vec::new();
        for again in [false, true] {
            look(&mut threads);
            for &(id, ours) in &answers {
                let found = threads.iter().filter(|t| t.id == id).count();
                assert_eq!(found, usize::from(ours), "thread {id}, looked again: {again}");
            }
        }
        drop(hold);
        for t in made {
            t.join().unwrap();
        }
    }
}
