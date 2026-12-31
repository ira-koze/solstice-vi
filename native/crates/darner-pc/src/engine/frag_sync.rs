//! Synchronizes `fragType`'s `+0x40` constraint-array holder lifecycle against concurrent streaming
//! reads (`+0x269E7F9` `0xC0000005` reading `0xFFFFFFFF00000000`, retail build `1.0.2.1`).
//!
//! **What goes wrong.** Each `fragType` (`vtable +0x618CD18`) owns a heap-allocated `0x10`-byte
//! indirection slot at `[frag + 0x40]` pointing to a `0x20`-byte holder (`+0x08` = `ptr_array` of
//! `word [frag + 0x34]` pointers, `+0x10` = root entry, `+0x18` = `m_ready` bool, `+0x19` = count).
//!
//! Three defects in retail `1.0.2.1` race during heavy streaming bursts (such as teleporting into
//! Downtown Vice City):
//! 1. **`0x053E11F0` (`build40`, called from `0x00794A39` and `0x019C8F34`)** allocates a `0x20`-byte
//!    holder via `0x04F97130` (uninitialized memory) and zeroes only the first 16 bytes at
//!    `0x053E123F` (`vmovups xmmword ptr [rax], xmm0`), leaving `+0x10..+0x20` (including `+0x18`
//!    `m_ready`) as uninitialized heap bytes.
//! 2. **`0x053E1289..0x053E1320`** publishes the partially-initialized `new_holder` into
//!    `*[frag + 0x40]` and immediately destroys & frees `old_holder` + `old_holder->ptr_array`
//!    (`0x053E1660`) **without** holding the `0x01E396A0` write lock — and only populates
//!    `new_holder->ptr_array` / writes `+0x18` afterward in `0x053E13A0`. Likewise, `fragType`'s
//!    destructor (`0x008B7C30`) frees `*[frag + 0x40]` without locking.
//! 3. **`0x0269E130` (streaming callback `0x009DA810 -> 0x055184D0 -> 0x01426F30 -> 0x0269E130`)**
//!    acquires the `0x01E396A0` read lock only long enough to read `bl = byte [[frag + 0x40] -> +0x18]`,
//!    releases it at `0x0269E77E`, and then walks `r14 = [[frag + 0x40] -> +0x08]` unlocked. If
//!    `0x053E11F0` or `0x008B7C30` freed `ptr_array` (and the allocator reused that memory) or
//!    published uninitialized `+0x18`, `0x0269E7DC` loads a non-canonical value such as
//!    `0xFFFFFFFF00000000` and faults at `0x0269E7F9` (`mov rcx, [r12]`).
//!
//! **What this does.**
//! 1. Patches `0x053E123F` (`c5 f8 11 00` -> `c5 fc 11 00`, `vmovups xmmword` -> `vmovups ymmword`
//!    after `vxorps xmm0, xmm0, xmm0` which already clears all 256 bits of `ymm0`) so all 32 bytes
//!    of `new_holder` (including `+0x10` and `+0x18`) are zeroed before publication.
//! 2. Serializes `0x053E11F0` (`build40`) and `0x008B7C30` (`~fragType`) as writers against
//!    `0x0269E130` as concurrent readers under a re-entrant-safe `RwLock` (proven cycle-free with
//!    `0x01E396A0`, whose sole writers are `0x02685B40` and `0x037E7610`).
//! 3. Defensively validates every pointer in `[[frag + 0x40] -> +0x08]` before `0x0269E130` enters
//!    its loop, zeroing any non-canonical entry with a rate-limited warning so a corrupted slot can
//!    never fault at `0x0269E7F9`.
//!
//! `DARNER_FRAG_SYNC=0` disables all patches and hooks in this module.
use std::cell::Cell;
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

const SWITCH: &str = "DARNER_FRAG_SYNC";

/// `0x053E11F0`: rebuilds `[rcx + 0x40]` holder (`push rsi; push rdi; push rbp; push rbx; sub rsp, 28h`).
const BUILD40_RVA: usize = 0x053E_11F0;
const BUILD40_ENTRY: [u8; 8] = [0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x28];

/// `0x053E1238..0x053E1243` inside `0x053E11F0`:
/// `vxorps xmm0, xmm0, xmm0; mov rdi, rax; vmovups xmmword ptr [rax], xmm0`.
const ZERO_HOLDER_CTX_RVA: usize = 0x053E_1238;
const ZERO_HOLDER_CTX_OLD: [u8; 11] = [0xC5, 0xF8, 0x57, 0xC0, 0x48, 0x89, 0xC7, 0xC5, 0xF8, 0x11, 0x00];
/// Widens the store at `+0x053E123F` from 16 bytes (`xmmword`, `0xF8`) to 32 bytes (`ymmword`, `0xFC`).
const ZERO_HOLDER_CTX_NEW: [u8; 11] = [0xC5, 0xF8, 0x57, 0xC0, 0x48, 0x89, 0xC7, 0xC5, 0xFC, 0x11, 0x00];

/// `0x008B7C30`: `fragType::~fragType` (`push rsi; push rdi; push rbx; sub rsp, 20h`).
const DTOR_RVA: usize = 0x008B_7C30;
const DTOR_ENTRY: [u8; 7] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20];

/// `0x0269E130`: streaming vehicle/frag DOF builder (`push r15..rbx`, 12 bytes, zero RIP-relative).
const READ_RVA: usize = 0x0269_E130;
const READ_ENTRY: [u8; 12] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53];

/// Defensive upper bound for `word [frag + 0x34]` when sanitizing `ptr_array`.
const MAX_GROUPS: usize = 4096;

static FRAG_LOCK: RwLock<()> = RwLock::new(());
static ORIG_BUILD40: AtomicUsize = AtomicUsize::new(0);
static ORIG_DTOR: AtomicUsize = AtomicUsize::new(0);
static ORIG_READ: AtomicUsize = AtomicUsize::new(0);
static SANITIZED: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// Per-thread write-lock nesting depth so a nested destructor/rebuild never deadlocks itself.
    static WRITE_DEPTH: Cell<u32> = const { Cell::new(0) };
}

#[inline]
fn is_canonical_user_ptr(ptr: usize) -> bool {
    ptr >= 0x1_0000 && (ptr >> 47) == 0
}

fn with_write_lock<R>(f: impl FnOnce() -> R) -> R {
    let nested = WRITE_DEPTH.with(|d| {
        let cur = d.get();
        d.set(cur.saturating_add(1));
        cur > 0
    });
    struct DepthReset;
    impl Drop for DepthReset {
        fn drop(&mut self) {
            WRITE_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
        }
    }
    let _reset = DepthReset;
    if nested {
        f()
    } else {
        let _guard = FRAG_LOCK.write().unwrap_or_else(|e| e.into_inner());
        f()
    }
}

fn with_read_lock<R>(f: impl FnOnce() -> R) -> R {
    if WRITE_DEPTH.with(|d| d.get() > 0) {
        f()
    } else {
        let _guard = FRAG_LOCK.read().unwrap_or_else(|e| e.into_inner());
        f()
    }
}

/// Validates `[[frag + 0x40] -> +0x08]` entries before `0x0269E130` iterates them.
/// Returns the number of corrupted non-canonical slots neutralized.
///
/// # Safety
/// Caller must hold `FRAG_LOCK` (read or write) and `frag` must be either null or a valid `fragType`.
unsafe fn sanitize_holder_entries(frag: *mut u8) -> usize {
    if !is_canonical_user_ptr(frag as usize) {
        return 0;
    }
    // SAFETY: `frag` is a live `fragType` under `FRAG_LOCK`.
    let count = unsafe { frag.add(0x34).cast::<i16>().read_unaligned() };
    if count <= 0 || (count as usize) > MAX_GROUPS {
        return 0;
    }
    let slot_ptr = unsafe { frag.add(0x40).cast::<usize>().read_unaligned() };
    if !is_canonical_user_ptr(slot_ptr) {
        return 0;
    }
    let holder_ptr = unsafe { (slot_ptr as *const usize).read_unaligned() };
    if !is_canonical_user_ptr(holder_ptr) {
        return 0;
    }
    let ready = unsafe { ((holder_ptr + 0x18) as *const u8).read_volatile() };
    if ready == 0 {
        return 0;
    }
    let arr_ptr = unsafe { ((holder_ptr + 0x08) as *const usize).read_unaligned() };
    if !is_canonical_user_ptr(arr_ptr) {
        unsafe { ((holder_ptr + 0x18) as *mut u8).write_volatile(0) };
        let n = SANITIZED.fetch_add(1, Ordering::Relaxed) + 1;
        if n <= 8 || n.is_power_of_two() {
            tracing::warn!(
                count = n,
                frag = format_args!("{:#x}", frag as usize),
                arr_ptr = format_args!("{arr_ptr:#x}"),
                "frag sync: neutralized non-canonical fragType +0x40 holder ptr_array before 0x269e7f9"
            );
        }
        return 1;
    }
    let mut fixed = 0usize;
    let entries = arr_ptr as *mut usize;
    for i in 0..(count as usize) {
        // SAFETY: `arr_ptr` holds `count` 8-byte pointers allocated in `0x053E1259`.
        let entry = unsafe { entries.add(i).read_volatile() };
        if entry != 0 && !is_canonical_user_ptr(entry) {
            unsafe { entries.add(i).write_volatile(0) };
            fixed += 1;
            let n = SANITIZED.fetch_add(1, Ordering::Relaxed) + 1;
            if n <= 8 || n.is_power_of_two() {
                tracing::warn!(
                    count = n,
                    frag = format_args!("{:#x}", frag as usize),
                    index = i,
                    bad_ptr = format_args!("{entry:#x}"),
                    "frag sync: neutralized non-canonical fragType +0x40 entry before 0x269e7f9"
                );
            }
        }
    }
    fixed
}

extern "win64" fn build40_hook(frag: *mut u8) {
    with_write_lock(|| {
        // SAFETY: verified retail `0x053E11F0` trampoline (`fn(*mut u8)`).
        let orig: extern "win64" fn(*mut u8) = unsafe { std::mem::transmute(ORIG_BUILD40.load(Ordering::Acquire)) };
        orig(frag);
    });
}

extern "win64" fn dtor_hook(frag: *mut u8) {
    with_write_lock(|| {
        // SAFETY: verified retail `0x008B7C30` trampoline (`fn(*mut u8)`).
        let orig: extern "win64" fn(*mut u8) = unsafe { std::mem::transmute(ORIG_DTOR.load(Ordering::Acquire)) };
        orig(frag);
    });
}

extern "win64" fn read_hook(frag: *mut u8, out_a: *mut u8, out_b: *mut u8, out_c: *mut u8) {
    with_read_lock(|| {
        // SAFETY: holding `FRAG_LOCK.read()`; `frag` is the title's live `fragType*`.
        unsafe { sanitize_holder_entries(frag) };
        // SAFETY: verified retail `0x0269E130` trampoline (`fn(*mut u8, *mut u8, *mut u8, *mut u8)`).
        let orig: extern "win64" fn(*mut u8, *mut u8, *mut u8, *mut u8) =
            unsafe { std::mem::transmute(ORIG_READ.load(Ordering::Acquire)) };
        orig(frag, out_a, out_b, out_c);
    });
}

fn disabled() -> bool {
    std::env::var(SWITCH).is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"))
}

/// Installs the `fragType` `+0x40` holder zero-init patch and RW-lock synchronization.
///
/// # Safety
/// The `1.0.2.1` title image is mapped at `base` and no title threads are running yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if disabled() {
        tracing::info!("the engine: fragType +0x40 sync disabled ({SWITCH}=0)");
        return Ok(());
    }
    // Verify all 4 sites up-front before patching anything.
    for (what, rva, expected) in [
        ("fragType::build40", BUILD40_RVA, &BUILD40_ENTRY[..]),
        ("fragType::build40 zero-init", ZERO_HOLDER_CTX_RVA, &ZERO_HOLDER_CTX_OLD[..]),
        ("fragType::~fragType", DTOR_RVA, &DTOR_ENTRY[..]),
        ("fragType::dof_read", READ_RVA, &READ_ENTRY[..]),
    ] {
        // SAFETY: mapped title image by contract.
        let found = unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) };
        if found != expected {
            return Err(format!("the engine: frag sync: {what} at +{rva:#x} bytes differ"));
        }
    }

    // SAFETY: all 4 retail sites verified above, zero RIP-relative instructions in the 3 prologues,
    // no title threads running yet.
    unsafe {
        super::change(base, ZERO_HOLDER_CTX_RVA, &ZERO_HOLDER_CTX_OLD, &ZERO_HOLDER_CTX_NEW, "fragType +0x40 full 32B zero-init")?;
        darner_loader::detour(base + BUILD40_RVA, &BUILD40_ENTRY, &[], build40_hook as *const () as usize, &ORIG_BUILD40)
            .map_err(|e| format!("the engine: frag sync build40 at +{BUILD40_RVA:#x}: {e}"))?;
        darner_loader::detour(base + DTOR_RVA, &DTOR_ENTRY, &[], dtor_hook as *const () as usize, &ORIG_DTOR)
            .map_err(|e| format!("the engine: frag sync dtor at +{DTOR_RVA:#x}: {e}"))?;
        darner_loader::detour(base + READ_RVA, &READ_ENTRY, &[], read_hook as *const () as usize, &ORIG_READ)
            .map_err(|e| format!("the engine: frag sync read at +{READ_RVA:#x}: {e}"))?;
    }
    tracing::info!(
        "the engine: fragType +0x40 sync active (32B ymm0 zero-init +{ZERO_HOLDER_CTX_RVA:#x}, RW-lock on +{BUILD40_RVA:#x}/+{DTOR_RVA:#x}/+{READ_RVA:#x}; {SWITCH}=0: off)"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Barrier};

    #[test]
    fn canonical_pointer_check_rejects_poison_and_null_page() {
        assert!(!is_canonical_user_ptr(0));
        assert!(!is_canonical_user_ptr(0xffff));
        assert!(!is_canonical_user_ptr(0xFFFF_FFFF_0000_0000usize));
        assert!(!is_canonical_user_ptr(usize::MAX));
        assert!(is_canonical_user_ptr(0x0000_0001_3810_44E0usize));
        assert!(is_canonical_user_ptr(0x0000_7FF6_F8EA_0000usize));
    }

    #[test]
    fn sanitize_neutralizes_poison_entries_and_preserves_valid_pointers() {
        let mut dummy_obj = [0u64; 4];
        let valid_ptr = dummy_obj.as_mut_ptr() as usize;
        let mut entries: [usize; 8] = [valid_ptr, 0, valid_ptr, 0, 0, 0, 0xFFFF_FFFF_0000_0000, 0xFFFF];
        let mut holder = [0u8; 0x20];
        holder[0x08..0x10].copy_from_slice(&(entries.as_mut_ptr() as usize).to_le_bytes());
        holder[0x18] = 1;
        let mut slot: usize = holder.as_mut_ptr() as usize;
        let mut frag = [0u8; 0x50];
        frag[0x34..0x36].copy_from_slice(&(8i16).to_le_bytes());
        frag[0x40..0x48].copy_from_slice(&(&mut slot as *mut usize as usize).to_le_bytes());

        let fixed = unsafe { sanitize_holder_entries(frag.as_mut_ptr()) };
        assert_eq!(fixed, 2);
        assert_eq!(entries[0], valid_ptr);
        assert_eq!(entries[2], valid_ptr);
        assert_eq!(entries[6], 0, "0xffffffff00000000 must be cleared");
        assert_eq!(entries[7], 0, "0xffff must be cleared");
        assert_eq!(holder[0x18], 1);
    }

    #[test]
    fn nested_write_and_read_locks_do_not_deadlock_and_exclude_other_threads() {
        with_write_lock(|| {
            with_write_lock(|| {
                with_read_lock(|| {});
            });
        });

        let start = Arc::new(Barrier::new(3));
        let writer_inside = Arc::new(AtomicBool::new(false));
        let overlap = Arc::new(AtomicBool::new(false));

        let (s1, w1, o1) = (Arc::clone(&start), Arc::clone(&writer_inside), Arc::clone(&overlap));
        let t_write = std::thread::spawn(move || {
            s1.wait();
            for _ in 0..2_000 {
                with_write_lock(|| {
                    w1.store(true, Ordering::SeqCst);
                    std::hint::spin_loop();
                    w1.store(false, Ordering::SeqCst);
                });
            }
            let _ = o1;
        });
        let (s2, w2, o2) = (Arc::clone(&start), Arc::clone(&writer_inside), Arc::clone(&overlap));
        let t_read = std::thread::spawn(move || {
            s2.wait();
            for _ in 0..2_000 {
                with_read_lock(|| {
                    if w2.load(Ordering::SeqCst) {
                        o2.store(true, Ordering::SeqCst);
                    }
                });
            }
        });
        start.wait();
        t_write.join().unwrap();
        t_read.join().unwrap();
        assert!(!overlap.load(Ordering::SeqCst), "reader must never overlap with writer");
    }

    #[test]
    fn zero_holder_ymm0_patch_clears_all_32_bytes() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree};
        // fn(rax = rcx): mov rax, rcx; <ZERO_HOLDER_CTX_NEW>; ret
        let mut code = vec![0x48, 0x89, 0xC8];
        code.extend_from_slice(&ZERO_HOLDER_CTX_NEW);
        code.push(0xC3);
        let mut buf = [0xA5u8; 0x28];
        unsafe {
            let page = VirtualAlloc(std::ptr::null(), code.len(), MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE);
            assert!(!page.is_null());
            page.cast::<u8>().copy_from_nonoverlapping(code.as_ptr(), code.len());
            let f: extern "win64" fn(*mut u8) = std::mem::transmute(page);
            f(buf.as_mut_ptr());
            VirtualFree(page, 0, MEM_RELEASE);
        }
        assert_eq!(&buf[0..0x20], &[0u8; 0x20], "all 32 bytes incl. +0x10 and +0x18 must be zeroed");
        assert_eq!(&buf[0x20..0x28], &[0xA5u8; 8], "bytes past 0x20 must stay untouched");
    }

    #[test]
    #[ignore = "needs the game's program (HUSTLER_TEST_PROGRAM)"]
    fn frag_sync_sites_match_retail_pe() {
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
            ("build40", BUILD40_RVA, &BUILD40_ENTRY[..]),
            ("zero_holder", ZERO_HOLDER_CTX_RVA, &ZERO_HOLDER_CTX_OLD[..]),
            ("dtor", DTOR_RVA, &DTOR_ENTRY[..]),
            ("read", READ_RVA, &READ_ENTRY[..]),
        ] {
            let off = rva_to_off(rva);
            assert_eq!(&bytes[off..off + expected.len()], expected, "{name} at +{rva:#x}");
        }
    }
}
