//! Guards `game_scarlett_master.exe`'s imported `vcruntime140.dll!memmove` and `memcpy` IAT slots
//! against unsigned-underflow runaway heap copies (retail build `1.0.2.1`).
//!
//! **Root cause proven from the `unix 1798390545` 6-thread cascade + `VCRUNTIME140.dll+0x1de1e`:**
//! Retail `1.0.2.1` routes all 1,613 `memmove` calls through one 6-byte thunk at `+0x05F40570`
//! (`jmp [rip + 0x853DEA]` -> IAT `+0x06794360`) and all `memcpy` calls through `+0x05F40560`
//! (`jmp [rip + 0x853DF2]` -> IAT `+0x06794358`). Dozens of retail `atArray<T*>::Delete` /
//! `std::vector<T*>::erase` sites compute the remaining tail byte count with an unguarded
//! `lea r8, [rax*8 - 8]` or `sub r8, rdx` (e.g. `+0x01C82279`, `+0x05330C53`, `+0x05173F35`), often
//! after an unlocked callback or destructor call. If the count drops to 0 or shrinks concurrently,
//! `r8` underflows to `0xFFFFFFFF_FFFFFFF8` (~18 EiB) or `0x7_FFFFFFF8` (~34 GiB) and calls
//! `memmove(p, p + 8, r8)`.
//!
//! `VCRUNTIME140.dll!memmove` enters its forward AVX2 non-temporal loop (`+0x1de10: vmovdqu` /
//! `+0x1de23: vmovntdq`) and sweeps across tens of megabytes of the main heap at ~30 GB/s,
//! physically shifting every live object AND its `sysMemSimpleAllocator` header left by 8 bytes
//! before faulting past the heap end at `VCRUNTIME140.dll+0x1de1e`. In the `1798390545` dump,
//! three independent threads across a `22.43 MiB` span of the main heap (`0x1343FE0D0` in T4,
//! `0x13519D020` in T5 with MurmurHash3 H2 bytes verified at `r13 - 8`, and `0x13596B660` in T3
//! with all 3 array elements shifted left 8 bytes) independently recorded that exact `-8`-byte
//! shift within the same millisecond.
//!
//! **What this does.** Verifies the exact thunk bytes at `+0x05F40560` and `+0x05F40570`, saves the
//! original `vcruntime140.dll!memcpy` and `memmove` pointers from `+0x06794358` / `+0x06794360`, and
//! replaces those two IAT slots with ultra-low-overhead wrappers that reject:
//! - Any copy `>= 512 MiB` (`0x2000_0000`, catching all 32-bit and 64-bit unsigned underflows),
//! - Any overlapping small-stride array shift (`dst != src`, `|src - dst| <= 64`) of `>= 16 MiB`
//!   (`0x0100_0000`, i.e., `>= 2,097,152` 8-byte pointers in a single array), and
//! - Any non-zero copy with a null, non-canonical, or address-space-overflowing pointer.
//!
//! On the hot path (`len < 16 MiB` with valid pointers), the wrapper executes two comparisons and
//! tail-calls the original `vcruntime140.dll` routine. When a runaway copy is blocked, zero bytes
//! are written, the caller's stack trace is logged via `tracing::error!` (rate-limited), and `dst`
//! is returned cleanly.
//!
//! `DARNER_MEMMOVE_GUARD=0` disables both IAT guards.
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use windows::Win32::System::Memory::{PAGE_PROTECTION_FLAGS, PAGE_READWRITE, VirtualProtect};
use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;

const SWITCH: &str = "DARNER_MEMMOVE_GUARD";

/// `0x05F40560`: `jmp qword ptr [rip + 0x00853DF2]` -> IAT `0x06794358` (`vcruntime140.dll!memcpy`).
const MEMCPY_THUNK_RVA: usize = 0x05F4_0560;
const MEMCPY_THUNK_BYTES: [u8; 6] = [0xFF, 0x25, 0xF2, 0x3D, 0x85, 0x00];
const MEMCPY_IAT_RVA: usize = 0x0679_4358;

/// `0x05F40570`: `jmp qword ptr [rip + 0x00853DEA]` -> IAT `0x06794360` (`vcruntime140.dll!memmove`).
const MEMMOVE_THUNK_RVA: usize = 0x05F4_0570;
const MEMMOVE_THUNK_BYTES: [u8; 6] = [0xFF, 0x25, 0xEA, 0x3D, 0x85, 0x00];
const MEMMOVE_IAT_RVA: usize = 0x0679_4360;

/// Maximum single `memcpy` / `memmove` byte length considered sane (512 MiB).
/// Catches all 32-bit underflows (`>= 32 GiB` for `* 8`, `>= 4 GiB` for `* 1`) and all 64-bit
/// signed-negative underflows (`>= 8 EiB`) while staying well above any single Xbox asset copy.
const MAX_COPY_BYTES: usize = 512 * 1024 * 1024;

/// Maximum byte length for an overlapping small-stride array shift (`0 < |src - dst| <= 64`,
/// e.g. `atArray<T*>::Delete` shifting left by 8 bytes). 16 MiB corresponds to >2,000,000
/// 8-byte pointers in a single contiguous vector, while still well below the 22+ MiB heap sweep
/// observed in the `1798390545` cascade.
const MAX_OVERLAP_SHIFT_BYTES: usize = 16 * 1024 * 1024;
const SMALL_STRIDE_LIMIT: usize = 64;

/// Lowest and highest valid user-mode virtual addresses on x86-64 Windows.
const USER_ADDR_MIN: usize = 0x0001_0000;
const USER_ADDR_MAX: usize = 0x0000_7FFF_FFFF_FFFF;

type MemFn = unsafe extern "win64" fn(*mut u8, *const u8, usize) -> *mut u8;

static ORIG_MEMMOVE: AtomicUsize = AtomicUsize::new(0);
static ORIG_MEMCPY: AtomicUsize = AtomicUsize::new(0);
static BLOCKED_MEMMOVE: AtomicU64 = AtomicU64::new(0);
static BLOCKED_MEMCPY: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RejectReason {
    HugeLength,
    RunawayOverlapShift,
    InvalidPointer,
    AddressOverflow,
}

#[inline(always)]
fn is_valid_range(ptr: usize, len: usize) -> Result<(), RejectReason> {
    if ptr < USER_ADDR_MIN || ptr > USER_ADDR_MAX {
        return Err(RejectReason::InvalidPointer);
    }
    match ptr.checked_add(len) {
        Some(end) if end <= USER_ADDR_MAX + 1 => Ok(()),
        _ => Err(RejectReason::AddressOverflow),
    }
}

#[inline(always)]
fn check_memmove(dst: usize, src: usize, len: usize) -> Result<(), RejectReason> {
    if len == 0 {
        return Ok(());
    }
    if len >= MAX_COPY_BYTES {
        return Err(RejectReason::HugeLength);
    }
    if len >= MAX_OVERLAP_SHIFT_BYTES {
        let delta = src.abs_diff(dst);
        if delta > 0 && delta <= SMALL_STRIDE_LIMIT {
            return Err(RejectReason::RunawayOverlapShift);
        }
    }
    is_valid_range(dst, len)?;
    is_valid_range(src, len)
}

#[inline(always)]
fn check_memcpy(dst: usize, src: usize, len: usize) -> Result<(), RejectReason> {
    if len == 0 {
        return Ok(());
    }
    if len >= MAX_COPY_BYTES {
        return Err(RejectReason::HugeLength);
    }
    is_valid_range(dst, len)?;
    is_valid_range(src, len)
}

#[cold]
#[inline(never)]
fn format_callers() -> String {
    let mut frames = [std::ptr::null_mut::<c_void>(); 12];
    // SAFETY: `frames` has room for 12 pointers; skip 2 frames (`format_callers` + `reject_*`).
    let n = unsafe { RtlCaptureStackBackTrace(2, frames.len() as u32, frames.as_mut_ptr(), std::ptr::null_mut()) };
    frames[..usize::from(n)]
        .iter()
        .map(|&at| darner_loader::locate(at as usize))
        .collect::<Vec<_>>()
        .join(" <- ")
}

#[cold]
#[inline(never)]
fn reject_copy(kind: &'static str, counter: &AtomicU64, reason: RejectReason, dst: *mut u8, src: *const u8, len: usize) -> *mut u8 {
    let n = counter.fetch_add(1, Ordering::Relaxed) + 1;
    if n <= 16 || n.is_power_of_two() {
        let delta = (src as usize).wrapping_sub(dst as usize) as isize;
        let callers = format_callers();
        tracing::error!(
            count = n,
            kind,
            reason = ?reason,
            dst = format_args!("{dst:p}"),
            src = format_args!("{src:p}"),
            src_minus_dst = delta,
            len = format_args!("{len:#x}"),
            callers = %callers,
            "[solstice] BLOCKED runaway {kind} (prevented main-heap corruption / VCRUNTIME140 crash)"
        );
    }
    dst
}

extern "win64" fn guarded_memmove(dst: *mut u8, src: *const u8, len: usize) -> *mut u8 {
    if let Err(reason) = check_memmove(dst as usize, src as usize, len) {
        return reject_copy("memmove", &BLOCKED_MEMMOVE, reason, dst, src, len);
    }
    let orig: MemFn = unsafe { std::mem::transmute(ORIG_MEMMOVE.load(Ordering::Relaxed)) };
    unsafe { orig(dst, src, len) }
}

extern "win64" fn guarded_memcpy(dst: *mut u8, src: *const u8, len: usize) -> *mut u8 {
    if let Err(reason) = check_memcpy(dst as usize, src as usize, len) {
        return reject_copy("memcpy", &BLOCKED_MEMCPY, reason, dst, src, len);
    }
    let orig: MemFn = unsafe { std::mem::transmute(ORIG_MEMCPY.load(Ordering::Relaxed)) };
    unsafe { orig(dst, src, len) }
}

fn disabled() -> bool {
    std::env::var(SWITCH).is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"))
}

/// Replaces one resolved IAT slot after verifying its thunk bytes.
///
/// # Safety
/// `base` is the mapped `1.0.2.1` title image and no title threads are running yet.
unsafe fn hook_iat_slot(
    base: usize,
    thunk_rva: usize,
    expected_thunk: &[u8; 6],
    iat_rva: usize,
    replacement: usize,
    orig_slot: &AtomicUsize,
    label: &str,
) -> Result<(), String> {
    // SAFETY: `base + thunk_rva` is inside the mapped title `.text` section.
    let actual_thunk = unsafe { std::slice::from_raw_parts((base + thunk_rva) as *const u8, expected_thunk.len()) };
    if actual_thunk != expected_thunk {
        return Err(format!("the engine: {label} thunk at +{thunk_rva:#x} did not match expected bytes"));
    }
    let slot_addr = base + iat_rva;
    // SAFETY: `slot_addr` is the resolved IAT qword inside `.rdata`.
    let current = unsafe { (slot_addr as *const usize).read() };
    if current < USER_ADDR_MIN || current > USER_ADDR_MAX {
        return Err(format!("the engine: {label} IAT slot at +{iat_rva:#x} was not resolved ({current:#x})"));
    }
    orig_slot.store(current, Ordering::Release);

    let mut before = PAGE_PROTECTION_FLAGS::default();
    // SAFETY: temporarily makes the 8-byte IAT slot writable before title threads start.
    unsafe {
        VirtualProtect(slot_addr as *const c_void, 8, PAGE_READWRITE, &mut before)
            .map_err(|e| format!("the engine: {label} VirtualProtect at +{iat_rva:#x}: {e}"))?;
        (slot_addr as *mut usize).write(replacement);
        let _ = VirtualProtect(slot_addr as *const c_void, 8, before, &mut before);
    }
    Ok(())
}

/// Installs the `vcruntime140.dll!memmove` + `memcpy` IAT guards for retail build `1.0.2.1`.
///
/// # Safety
/// The `1.0.2.1` title image is mapped at `base`, OS imports for `vcruntime140.dll` are already
/// resolved, and no title threads are executing yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if disabled() {
        tracing::info!("the engine: memmove/memcpy runaway-copy guard disabled ({SWITCH}=0)");
        return Ok(());
    }
    unsafe {
        hook_iat_slot(
            base,
            MEMMOVE_THUNK_RVA,
            &MEMMOVE_THUNK_BYTES,
            MEMMOVE_IAT_RVA,
            guarded_memmove as *const () as usize,
            &ORIG_MEMMOVE,
            "vcruntime140!memmove",
        )?;
        hook_iat_slot(
            base,
            MEMCPY_THUNK_RVA,
            &MEMCPY_THUNK_BYTES,
            MEMCPY_IAT_RVA,
            guarded_memcpy as *const () as usize,
            &ORIG_MEMCPY,
            "vcruntime140!memcpy",
        )?;
    }
    tracing::info!(
        "the engine: memmove/memcpy runaway-copy guard active (IAT memmove +{MEMMOVE_IAT_RVA:#x}, memcpy +{MEMCPY_IAT_RVA:#x}, max_shift=16 MiB, max_copy=512 MiB; {SWITCH}=0 turns it off)"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_copies_and_small_array_shifts_pass() {
        let base = 0x0000_0001_3400_0000usize;
        assert_eq!(check_memmove(0, 0, 0), Ok(()));
        assert_eq!(check_memmove(base, base + 8, 64), Ok(()));
        assert_eq!(check_memmove(base, base + 8, 4 * 1024 * 1024), Ok(()));
        assert_eq!(check_memmove(base, base + 0x0400_0000, 64 * 1024 * 1024), Ok(()));
        assert_eq!(check_memcpy(base, base + 0x1000_0000, 128 * 1024 * 1024), Ok(()));
    }

    #[test]
    fn rejects_32bit_and_64bit_underflow_memmove() {
        let base = 0x0000_0001_343F_E0D0usize;
        // 64-bit underflow: `lea r8, [rax*8 - 8]` with `rax == 0` -> `0xFFFF_FFFF_FFFF_FFF8`
        assert_eq!(check_memmove(base, base + 8, usize::MAX - 7), Err(RejectReason::HugeLength));
        // 32-bit underflow: `(u32)(0 - 1) * 8` -> `0x7_FFFF_FFF8` (~34.36 GiB)
        assert_eq!(check_memmove(base, base + 8, 0x0000_0007_FFFF_FFF8), Err(RejectReason::HugeLength));
        // 32-bit byte underflow: `0xFFFF_FFFF` (~4 GiB)
        assert_eq!(check_memmove(base, base + 8, 0xFFFF_FFFF), Err(RejectReason::HugeLength));
        // 22.43 MiB left-shift by 8 bytes (exact `1798390545` heap-sweep pattern)
        assert_eq!(check_memmove(base, base + 8, 23 * 1024 * 1024), Err(RejectReason::RunawayOverlapShift));
        // Right-shift by 16 bytes over 20 MiB
        assert_eq!(check_memmove(base + 16, base, 20 * 1024 * 1024), Err(RejectReason::RunawayOverlapShift));
    }

    #[test]
    fn rejects_null_non_canonical_and_overflowing_ranges() {
        let base = 0x0000_0001_3400_0000usize;
        assert_eq!(check_memmove(0, base, 8), Err(RejectReason::InvalidPointer));
        assert_eq!(check_memmove(base, 0x100, 8), Err(RejectReason::InvalidPointer));
        assert_eq!(check_memcpy(0xFFFF_8000_0000_0000, base, 16), Err(RejectReason::InvalidPointer));
        assert_eq!(check_memcpy(USER_ADDR_MAX - 4, base, 16), Err(RejectReason::AddressOverflow));
        assert_eq!(check_memcpy(base, base + 0x1000, MAX_COPY_BYTES), Err(RejectReason::HugeLength));
    }

    #[test]
    fn guarded_memmove_roundtrip_and_block_preserve_memory() {
        extern "win64" fn std_memmove(dst: *mut u8, src: *const u8, len: usize) -> *mut u8 {
            unsafe { std::ptr::copy(src, dst, len) };
            dst
        }
        ORIG_MEMMOVE.store(std_memmove as *const () as usize, Ordering::Release);

        // Normal shift-left by 8 bytes succeeds.
        let mut words = [0x1111u64, 0x2222, 0x3333, 0x4444];
        let p = words.as_mut_ptr().cast::<u8>();
        let ret = guarded_memmove(p, unsafe { p.add(8) }, 24);
        assert_eq!(ret, p);
        assert_eq!(words, [0x2222, 0x3333, 0x4444, 0x4444]);

        // Underflowed length is blocked with zero bytes modified.
        let before = words;
        let ret_bad = guarded_memmove(p, unsafe { p.add(8) }, usize::MAX - 7);
        assert_eq!(ret_bad, p);
        assert_eq!(words, before);
    }

    #[test]
    fn retail_pe_memmove_and_memcpy_thunks_and_iat_slots_match() {
        let Ok(path) = std::env::var("HUSTLER_TEST_PROGRAM") else { return };
        let file = std::fs::read(path).expect("read retail PE");
        let info = darner_pe::ImageInfo::parse(&file).expect("parse retail PE");

        let check_thunk = |thunk_rva: usize, expected: &[u8; 6], expected_iat: usize, symbol: &str| {
            let off = info.rva_to_file_offset(thunk_rva as u32).expect("thunk offset") as usize;
            assert_eq!(&file[off..off + 6], expected, "{symbol} thunk bytes mismatch");
            let disp = i32::from_le_bytes(file[off + 2..off + 6].try_into().unwrap());
            let resolved_iat = (thunk_rva as isize + 6 + disp as isize) as usize;
            assert_eq!(resolved_iat, expected_iat, "{symbol} IAT target mismatch");

            let found = info
                .imports
                .iter()
                .filter(|m| m.dll.eq_ignore_ascii_case("vcruntime140.dll"))
                .flat_map(|m| m.entries.iter())
                .any(|e| e.iat_slot_rva as usize == expected_iat && e.symbol.to_string() == symbol);
            assert!(found, "vcruntime140.dll!{symbol} not found at IAT +{expected_iat:#x}");
        };

        check_thunk(MEMCPY_THUNK_RVA, &MEMCPY_THUNK_BYTES, MEMCPY_IAT_RVA, "memcpy");
        check_thunk(MEMMOVE_THUNK_RVA, &MEMMOVE_THUNK_BYTES, MEMMOVE_IAT_RVA, "memmove");
    }
}
