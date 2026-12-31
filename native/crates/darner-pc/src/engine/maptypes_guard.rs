//! Fixes retail `ReleaseModelRef` (`+0x04E89BE0`) out-of-bounds crash on `MI_INVALID` (`+0x04E89BFB`
//! `0xC0000005` writing `table + 0x1FFFFFFFE`) and defensively validates `CMapTypes` archetype-ID
//! arrays in `CMapTypes::Unregister` (`+0x04E89B80`, retail build `1.0.2.1`).
//!
//! **What goes wrong.**
//! 1. **Retail bug in `0x04E89BE0` (`ReleaseModelRef`):**
//!    ```asm
//!    0x04e89be4: mov eax, ecx
//!    0x04e89be6: and eax, 0x3fffff
//!    0x04e89beb: cmp eax, 0x3fffff
//!    0x04e89bf0: je  0x4e89c3c          ; BUG: sets eax = 0xffffffff and jumps back to 0x4e89bf2!
//!    0x04e89bf2: mov rdx, [base+0x77accc8]
//!    0x04e89bf9: mov eax, eax           ; zero-extends 0xffffffff -> 0x00000000ffffffff
//!    0x04e89bfb: lock dec word ptr [rdx + rax*2]  ; writes table + 0x1fffffffe -> 0xC0000005!
//!    ```
//!    Whenever `ecx & 0x3fffff == 0x3fffff` (`MI_INVALID`, e.g., `0x003fffff` or `0xffffffff`),
//!    the branch to `0x04E89C3C` converts it to `0xffffffff` and STILL executes `lock dec` at
//!    `table + 0x1FFFFFFFE` instead of returning cleanly at `0x04E89C02` (`add rsp, 0x28; ret`).
//! 2. **Defensive validation in `0x04E89B80` (`CMapTypes::Unregister`):**
//!    During streaming unload (`0x022A26D0 -> 0x009D94A0 -> 0x0258CA80 -> 0x04E89B80`), the engine
//!    walks `[obj + 0x90]` (`u32` model IDs, length `[obj + 0x8C]`) calling `0x04E89BE0` for each
//!    entry. If external corruption ever overwrote the leading 48 bytes with a `phIntersection`
//!    (`9` zeros followed by `0xffffffff`, `0x0000ffff`, `0`) or out-of-range IDs, iterating raw
//!    zeros would underflow refcount slot `0` (`0x0001 -> 0xFFF8`) before hitting `0xffffffff`.
//!
//! **What this does.**
//! 1. Patches `0x04E89BF0` (`74 4A` -> `74 10`, verified with 7-byte context `3D FF FF 3F 00 74 4A`)
//!    so `MI_INVALID` (`0x3fffff`) jumps directly to `0x04E89C02` (`add rsp, 0x28; ret`) with zero
//!    runtime overhead across all 18 callers.
//! 2. Detours `0x04E89B80` (`CMapTypes::Unregister`) to inspect `[obj + 0x90]` against the live
//!    refcount table count (`*(u32*)(base + 0x077ACCC4)`) and the 48-byte `phIntersection` poison
//!    signature, rewriting any corrupted or out-of-range IDs to `MI_INVALID` (`0x3fffff`) before
//!    delegating to the original function (and logging a rate-limited diagnostic warning).
//!
//! `DARNER_MAPTYPES_GUARD=0` disables both the patch and the hook.
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

const SWITCH: &str = "DARNER_MAPTYPES_GUARD";

/// `0x04E89BEB..0x04E89BF2` inside `ReleaseModelRef` (`0x04E89BE0`):
/// `cmp eax, 0x3fffff; je 0x4e89c3c` (`74 4a`) -> `je 0x4e89c02` (`74 10`, clean epilogue `ret`).
const MI_INVALID_PATCH_RVA: usize = 0x04E8_9BEB;
const MI_INVALID_PATCH_OLD: [u8; 7] = [0x3D, 0xFF, 0xFF, 0x3F, 0x00, 0x74, 0x4A];
const MI_INVALID_PATCH_NEW: [u8; 7] = [0x3D, 0xFF, 0xFF, 0x3F, 0x00, 0x74, 0x10];

/// `0x04E89B80`: `CMapTypesStore::Unregister(module, obj)`.
/// Prologue: `push rsi; push rdi; push rbx; sub rsp, 20h` (7 bytes, zero RIP-relative).
const UNREGISTER_RVA: usize = 0x04E8_9B80;
const UNREGISTER_ENTRY: [u8; 7] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20];

/// Model refcount `atArray<u16>` globals (verified from `0x01D28010..0x01D28068` & `0x04E89BF2`).
const REFCOUNT_COUNT_RVA: usize = 0x077A_CCC4;
const REFCOUNT_DATA_RVA: usize = 0x077A_CCC8;

/// `CMapTypes` container field offsets (`obj` passed in `rdx` to `0x04E89B80`).
const OBJ_COUNT_OFF: usize = 0x8C;
const OBJ_IDS_PTR_OFF: usize = 0x90;

const MI_MASK: u32 = 0x003F_FFFF;
const MI_INVALID: u32 = 0x003F_FFFF;
const MAX_IDS_SCAN: usize = 65_536;

/// Exact 12-`u32` (48-byte) `rage::phIntersection` reset signature seen at `+0x00..+0x2F`.
const PH_INTERSECTION_POISON: [u32; 12] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0xFFFF_FFFF, 0x0000_FFFF, 0];

static BASE: AtomicUsize = AtomicUsize::new(0);
static ORIG_UNREGISTER: AtomicUsize = AtomicUsize::new(0);
static SANITIZED_CALLS: AtomicU64 = AtomicU64::new(0);

#[inline]
fn is_canonical_user_ptr(ptr: usize) -> bool {
    ptr >= 0x1_0000 && (ptr >> 47) == 0
}

/// Validates a `CMapTypes` `u32` model-ID array in place, neutralizing any 48-byte
/// `phIntersection` poison prefix or out-of-range model indices to [`MI_INVALID`].
/// Returns `(poison_prefix_found, oob_entries_neutralized)`.
fn sanitize_model_ids(ids: &mut [u32], table_count: u32) -> (bool, usize) {
    let mut poison_prefix = false;
    if ids.len() >= PH_INTERSECTION_POISON.len() && ids[..PH_INTERSECTION_POISON.len()] == PH_INTERSECTION_POISON {
        poison_prefix = true;
        ids[..PH_INTERSECTION_POISON.len()].fill(MI_INVALID);
    }
    let mut oob = 0usize;
    if table_count > 0 {
        for slot in ids.iter_mut() {
            let idx = *slot & MI_MASK;
            if idx != MI_INVALID && idx >= table_count {
                *slot = MI_INVALID;
                oob += 1;
            }
        }
    }
    (poison_prefix, oob)
}

extern "win64" fn unregister_hook(module: *mut u8, obj: *mut u8) {
    let base = BASE.load(Ordering::Acquire);
    if base != 0 && is_canonical_user_ptr(obj as usize) {
        let count = unsafe { (obj.add(OBJ_COUNT_OFF) as *const u32).read_volatile() } as usize;
        if count > 0 && count <= MAX_IDS_SCAN {
            let ids_ptr = unsafe { (obj.add(OBJ_IDS_PTR_OFF) as *const usize).read_volatile() };
            if is_canonical_user_ptr(ids_ptr) && (ids_ptr & 3) == 0 {
                let table_ptr = unsafe { ((base + REFCOUNT_DATA_RVA) as *const usize).read_volatile() };
                let table_count = if is_canonical_user_ptr(table_ptr) {
                    unsafe { ((base + REFCOUNT_COUNT_RVA) as *const u32).read_volatile() }
                } else {
                    0
                };
                // SAFETY: `ids_ptr` is aligned and belongs to this live `CMapTypes` container for
                // the duration of `CMapTypesStore::Unregister`.
                let ids = unsafe { std::slice::from_raw_parts_mut(ids_ptr as *mut u32, count) };
                let (poison, oob) = sanitize_model_ids(ids, table_count);
                if poison || oob > 0 {
                    let n = SANITIZED_CALLS.fetch_add(1, Ordering::Relaxed) + 1;
                    if n <= 8 || n.is_power_of_two() {
                        tracing::warn!(
                            count = n,
                            obj = format_args!("{:p}", obj),
                            ids_ptr = format_args!("{ids_ptr:#x}"),
                            array_len = count,
                            poison_prefix = poison,
                            oob_entries = oob,
                            table_count,
                            "[solstice] neutralized corrupted CMapTypes model-ID entries before ReleaseModelRef"
                        );
                    }
                }
            }
        }
    }
    let orig: extern "win64" fn(*mut u8, *mut u8) = unsafe { std::mem::transmute(ORIG_UNREGISTER.load(Ordering::Acquire)) };
    orig(module, obj);
}

fn disabled() -> bool {
    std::env::var(SWITCH).is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"))
}

/// Installs the `ReleaseModelRef` `MI_INVALID` patch and `CMapTypes::Unregister` sanitizer.
///
/// # Safety
/// The `1.0.2.1` title image is mapped at `base` and no title threads are executing yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if disabled() {
        tracing::info!("the engine: CMapTypes / ReleaseModelRef guard disabled ({SWITCH}=0)");
        return Ok(());
    }
    BASE.store(base, Ordering::Release);
    unsafe { super::change(base, MI_INVALID_PATCH_RVA, &MI_INVALID_PATCH_OLD, &MI_INVALID_PATCH_NEW, "ReleaseModelRef MI_INVALID early-return") }?;
    unsafe { darner_loader::detour(base + UNREGISTER_RVA, &UNREGISTER_ENTRY, &[], unregister_hook as *const () as usize, &ORIG_UNREGISTER) }
        .map_err(|why| format!("the engine: CMapTypes::Unregister guard at +{UNREGISTER_RVA:#x}: {why}"))?;
    tracing::info!(
        "the engine: CMapTypes / ReleaseModelRef guard active (MI_INVALID ret +{MI_INVALID_PATCH_RVA:#x}, Unregister +{UNREGISTER_RVA:#x}; {SWITCH}=0 turns it off)"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_model_id_array_is_completely_untouched() {
        let mut ids = [0x0B00_6ADCu32, 0x0B00_A4D4, 0x0B00_C072, 0x0B00_43B6, MI_INVALID];
        let orig = ids;
        assert_eq!(sanitize_model_ids(&mut ids, 0x0010_0000), (false, 0));
        assert_eq!(ids, orig);
    }

    #[test]
    fn exact_crash_poison_prefix_neutralized_without_touching_trailing_valid_ids() {
        // Reproduces the exact `0x4e89bfb` crash memory dump at `0x136123850`:
        // 48-byte phIntersection poison prefix followed by intact `0x0b00xxxx` model IDs at `+0x30`.
        let mut ids = [
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0xFFFF_FFFF, 0x0000_FFFF, 0,
            0x0B00_6ADC, 0x0B00_A4D4, 0x0B00_C072, 0x0B00_43B6,
        ];
        assert_eq!(sanitize_model_ids(&mut ids, 0x000E_A600), (true, 0));
        assert_eq!(&ids[..12], &[MI_INVALID; 12], "all 12 poisoned slots (including leading zeros) must become MI_INVALID");
        assert_eq!(&ids[12..], &[0x0B00_6ADC, 0x0B00_A4D4, 0x0B00_C072, 0x0B00_43B6], "intact trailing IDs preserved");
    }

    #[test]
    fn out_of_bounds_model_ids_neutralized_to_mi_invalid() {
        let mut ids = [0x0B00_0005u32, 0x0B0F_FFFF, 0x0B00_0010, 0x003F_FFFE];
        assert_eq!(sanitize_model_ids(&mut ids, 0x0008_0000), (false, 2));
        assert_eq!(ids, [0x0B00_0005, MI_INVALID, 0x0B00_0010, MI_INVALID]);
    }

    #[test]
    fn retail_pe_release_model_ref_and_unregister_match_live_binary() {
        let Ok(path) = std::env::var("HUSTLER_TEST_PROGRAM") else { return };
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

        // 1. Verify `0x04E89B80` prologue.
        let unreg = rva_to_off(UNREGISTER_RVA);
        assert_eq!(&bytes[unreg..unreg + UNREGISTER_ENTRY.len()], &UNREGISTER_ENTRY);

        // 2. Verify `0x04E89BEB`: `cmp eax, 0x3fffff; je 0x4e89c3c` AND clean `ret` epilogue at `0x04E89C02`.
        let patch_off = rva_to_off(MI_INVALID_PATCH_RVA);
        assert_eq!(&bytes[patch_off..patch_off + MI_INVALID_PATCH_OLD.len()], &MI_INVALID_PATCH_OLD);
        // `0x04E89BF2 + 0x10 = 0x04E89C02`: `add rsp, 0x28; ret` (`48 83 c4 28 c3`).
        let epilogue_off = rva_to_off(0x04E8_9C02);
        assert_eq!(&bytes[epilogue_off..epilogue_off + 5], &[0x48, 0x83, 0xC4, 0x28, 0xC3]);

        // 3. Verify `0x04E89BF2: mov rdx, [rip + 0x29230cf]` targets `REFCOUNT_DATA_RVA` (`0x077ACCC8`).
        let mov_tbl = rva_to_off(0x04E8_9BF2);
        assert_eq!(&bytes[mov_tbl..mov_tbl + 3], &[0x48, 0x8B, 0x15]);
        let disp = i32::from_le_bytes(bytes[mov_tbl + 3..mov_tbl + 7].try_into().unwrap()) as isize;
        assert_eq!((0x04E8_9BF9isize + disp) as usize, REFCOUNT_DATA_RVA);

        // 4. Verify `0x01D28062: mov [rip + 0x5a84c5c], esi` targets `REFCOUNT_COUNT_RVA` (`0x077ACCC4`).
        let mov_cnt = rva_to_off(0x01D2_8062);
        assert_eq!(&bytes[mov_cnt..mov_cnt + 2], &[0x89, 0x35]);
        let cdisp = i32::from_le_bytes(bytes[mov_cnt + 2..mov_cnt + 6].try_into().unwrap()) as isize;
        assert_eq!((0x01D2_8068isize + cdisp) as usize, REFCOUNT_COUNT_RVA);
    }
}
