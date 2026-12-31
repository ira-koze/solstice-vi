//! Serializes the title's global async spatial-query queue (`+0x076D57C9..+0x076D57D8`, retail
//! build `1.0.2.1`) to eliminate concurrent double-delete and swap-remove UAF (`int3` at `+0x3BF4`
//! from `+0x054E3485 <- +0x00FD5565`).
//!
//! **What goes wrong.** Three retail functions manipulate the global query pointer array at
//! `0x076D57D0` (`count` at `0x076D57D4`, state byte at `0x076D57C9`) without mutual exclusion:
//! 1. **Producer (`0x01118AF0`, tail-called from `0x054F8300`):** atomically increments `count`
//!    (`lock cmpxchg [0x076D57D4]`) *before* storing the new query pointer into `array[old_count]`.
//! 2. **Runner (`0x014A7170`):** executes `xchg byte [0x076D57C9], 1` and iterates `0..count`
//!    calling `vtable[1]` / `vtable[2]` (`0x014A71D0`), populating `[query + 0x40]` and setting
//!    `[query + 0x0C] = 1`.
//! 3. **Drainer (`0x00FD5510`, worker task `0x00FD5500`):** clears `[0x076D57C9]` via `xchg` at
//!    entry *before* iterating `0..count`, calling `Complete()` + `vtable[0](query, 1)`
//!    (`0x054E33A0`) and swap-removing `array[count - 1]` into `array[i]` followed by `lock dec`.
//!
//! Because `[0x076D57C9]` is cleared at entry to `0x00FD5510`, `0x014A7170` and a second
//! `0x00FD5510` can overlap with an in-progress drain (and `0x01118AF0` can push concurrently with
//! swap-remove). When a `vt_6207e90` query is destroyed twice (`0x054E33A0`), its freed `0xC80`-byte
//! `[query + 0x40]` array is reused by the allocator (`0xFFFFFFFF00000000, 0xFFFF`), causing the
//! second destructor to call `operator delete(0xFFFF)` and trap with `int3` at `+0x3BF4`.
//!
//! **What this does.** Wraps all three entry points (`0x01118AF0`, `0x014A7170`, `0x00FD5510`)
//! under one re-entrant mutex (so a completion callback inside `0x00FD5510` that submits a fresh
//! query on the same thread never deadlocks, while any concurrent thread waits cleanly).
//!
//! `DARNER_QUERY_SYNC=0` disables this module.
use std::cell::Cell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use windows_sys::Win32::System::Threading::GetCurrentThreadId;

const SWITCH: &str = "DARNER_QUERY_SYNC";

/// `0x01118AF0`: producer (`push rsi; push rdi; sub rsp, 28h`, 6 bytes, zero RIP-relative).
const ADD_RVA: usize = 0x0111_8AF0;
const ADD_ENTRY: [u8; 6] = [0x56, 0x57, 0x48, 0x83, 0xEC, 0x28];

/// `0x014A7170`: runner (`push rsi; push rdi; push rbx; sub rsp, 20h`, 7 bytes, zero RIP-relative).
const RUN_RVA: usize = 0x014A_7170;
const RUN_ENTRY: [u8; 7] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20];

/// `0x00FD5510`: drainer (`push rsi; push rdi; push rbx; sub rsp, 20h`, 7 bytes, zero RIP-relative).
const DRAIN_RVA: usize = 0x00FD_5510;
const DRAIN_ENTRY: [u8; 7] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20];

static QUEUE_LOCK: Mutex<()> = Mutex::new(());
static OWNER_TID: AtomicU32 = AtomicU32::new(0);

static ORIG_ADD: AtomicUsize = AtomicUsize::new(0);
static ORIG_RUN: AtomicUsize = AtomicUsize::new(0);
static ORIG_DRAIN: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static LOCK_DEPTH: Cell<u32> = const { Cell::new(0) };
}

fn with_reentrant_lock<R>(f: impl FnOnce() -> R) -> R {
    // SAFETY: Win32 thread ID query, always valid and non-zero.
    let tid = unsafe { GetCurrentThreadId() };
    let reentered = LOCK_DEPTH.with(|d| {
        let cur = d.get();
        if cur > 0 {
            debug_assert_eq!(OWNER_TID.load(Ordering::Relaxed), tid);
            d.set(cur.saturating_add(1));
            true
        } else {
            false
        }
    });
    if reentered {
        struct UnwindDepth;
        impl Drop for UnwindDepth {
            fn drop(&mut self) {
                LOCK_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
            }
        }
        let _unwind = UnwindDepth;
        return f();
    }

    let guard = QUEUE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    OWNER_TID.store(tid, Ordering::Release);
    LOCK_DEPTH.with(|d| d.set(1));
    struct ReleaseOwner<'a>(std::sync::MutexGuard<'a, ()>);
    impl Drop for ReleaseOwner<'_> {
        fn drop(&mut self) {
            LOCK_DEPTH.with(|d| d.set(0));
            OWNER_TID.store(0, Ordering::Release);
        }
    }
    let _release = ReleaseOwner(guard);
    f()
}

extern "win64" fn add_hook(query: *mut u8) -> u8 {
    with_reentrant_lock(|| {
        // SAFETY: verified retail `0x01118AF0` trampoline (`fn(*mut u8) -> u8`).
        let orig: extern "win64" fn(*mut u8) -> u8 = unsafe { std::mem::transmute(ORIG_ADD.load(Ordering::Acquire)) };
        orig(query)
    })
}

extern "win64" fn run_hook() {
    with_reentrant_lock(|| {
        // SAFETY: verified retail `0x014A7170` trampoline (`fn()`).
        let orig: extern "win64" fn() = unsafe { std::mem::transmute(ORIG_RUN.load(Ordering::Acquire)) };
        orig();
    });
}

extern "win64" fn drain_hook() {
    with_reentrant_lock(|| {
        // SAFETY: verified retail `0x00FD5510` trampoline (`fn()`).
        let orig: extern "win64" fn() = unsafe { std::mem::transmute(ORIG_DRAIN.load(Ordering::Acquire)) };
        orig();
    });
}

fn disabled() -> bool {
    std::env::var(SWITCH).is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"))
}

/// Installs the re-entrant synchronization hooks on the global spatial-query queue.
///
/// # Safety
/// The `1.0.2.1` title image is mapped at `base` and no title threads are executing yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if disabled() {
        tracing::info!("the engine: spatial-query queue sync disabled ({SWITCH}=0)");
        return Ok(());
    }
    for (what, rva, expected) in [
        ("query_add", ADD_RVA, &ADD_ENTRY[..]),
        ("query_run", RUN_RVA, &RUN_ENTRY[..]),
        ("query_drain", DRAIN_RVA, &DRAIN_ENTRY[..]),
    ] {
        // SAFETY: mapped title image by contract.
        let found = unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) };
        if found != expected {
            return Err(format!("the engine: query sync: {what} at +{rva:#x} bytes differ"));
        }
    }

    // SAFETY: all 3 prologues verified above, zero RIP-relative bytes, no title threads running yet.
    unsafe {
        darner_loader::detour(base + ADD_RVA, &ADD_ENTRY, &[], add_hook as *const () as usize, &ORIG_ADD)
            .map_err(|e| format!("the engine: query sync add at +{ADD_RVA:#x}: {e}"))?;
        darner_loader::detour(base + RUN_RVA, &RUN_ENTRY, &[], run_hook as *const () as usize, &ORIG_RUN)
            .map_err(|e| format!("the engine: query sync run at +{RUN_RVA:#x}: {e}"))?;
        darner_loader::detour(base + DRAIN_RVA, &DRAIN_ENTRY, &[], drain_hook as *const () as usize, &ORIG_DRAIN)
            .map_err(|e| format!("the engine: query sync drain at +{DRAIN_RVA:#x}: {e}"))?;
    }
    tracing::info!(
        "the engine: spatial-query queue sync active (+{ADD_RVA:#x}/+{RUN_RVA:#x}/+{DRAIN_RVA:#x}; {SWITCH}=0: off)"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Barrier};

    #[test]
    fn reentrant_lock_allows_same_thread_nesting_and_excludes_other_threads() {
        let nested = with_reentrant_lock(|| with_reentrant_lock(|| 42u32));
        assert_eq!(nested, 42);
        assert_eq!(OWNER_TID.load(Ordering::Acquire), 0);

        let start = Arc::new(Barrier::new(4));
        let in_cs = Arc::new(AtomicBool::new(false));
        let violated = Arc::new(AtomicBool::new(false));
        let mut threads = Vec::new();
        for _ in 0..3 {
            let (s, c, v) = (Arc::clone(&start), Arc::clone(&in_cs), Arc::clone(&violated));
            threads.push(std::thread::spawn(move || {
                s.wait();
                for _ in 0..2_000 {
                    with_reentrant_lock(|| {
                        if c.swap(true, Ordering::SeqCst) {
                            v.store(true, Ordering::SeqCst);
                        }
                        // Exercise re-entrancy inside critical section (mirrors Complete() -> add()).
                        with_reentrant_lock(|| std::hint::spin_loop());
                        c.store(false, Ordering::SeqCst);
                    });
                }
            }));
        }
        start.wait();
        for t in threads {
            t.join().unwrap();
        }
        assert!(!violated.load(Ordering::SeqCst), "mutual exclusion violated across threads");
    }

    #[test]
    #[ignore = "needs the game's program (HUSTLER_TEST_PROGRAM)"]
    fn query_sync_sites_match_retail_pe() {
        let path = std::env::var("HUSTLER_TEST_PROGRAM").expect("HUSTLER_TEST_PROGRAM");
        let bytes = std::fs::read(&path).expect("read retail PE");
        let pe = u32::from_le_bytes(bytes[0x3c..0x40].try_into().unwrap()) as usize;
        let nsec = u16::from_le_bytes(bytes[pe + 6..pe + 8].try_into().unwrap()) as usize;
        let opt = u16::from_le_bytes(bytes[pe + 20..pe + 22].try_into().unwrap()) as usize;
        let sec_start = pe + 24 + opt;
        let rva_to_off = |rva: usize| -> usize {
            for i in 0..nsec {
                let s = sec_start + i * 40;
                let vs = u32::from_le_bytes(bytes[s + 8..s + 12].try_into().unwrap()) as usize;
                let va = u32::from_le_bytes(bytes[s + 12..s + 16].try_into().unwrap()) as usize;
                let rs = u32::from_le_bytes(bytes[s + 16..s + 20].try_into().unwrap()) as usize;
                let ro = u32::from_le_bytes(bytes[s + 20..s + 24].try_into().unwrap()) as usize;
                if rva >= va && rva < va + vs.max(rs) {
                    return ro + (rva - va);
                }
            }
            panic!("RVA {rva:#x} not mapped in PE");
        };
        for (name, rva, expected) in [
            ("query_add", ADD_RVA, &ADD_ENTRY[..]),
            ("query_run", RUN_RVA, &RUN_ENTRY[..]),
            ("query_drain", DRAIN_RVA, &DRAIN_ENTRY[..]),
        ] {
            let off = rva_to_off(rva);
            assert_eq!(&bytes[off..off + expected.len()], expected, "{name} at +{rva:#x}");
        }
    }
}
