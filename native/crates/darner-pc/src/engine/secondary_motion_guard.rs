//! Guards the secondary-motion / expression bone-simulation pipeline (`+0x03BE28C1` -> `+0x002C4000`
//! -> `+0x0518F3B0` & `+0x0518C6F0` -> `+0x05135CA0`, retail build `1.0.2.1`) against unchecked
//! `NULL` and `-1` sentinel dereferences during rapid entity streaming / teleport transitions.
//!
//! **What goes wrong.** Two sibling lookup defects in the same `+0x03BE28C1` animation/secondary-motion
//! worker pipeline fault immediately when teleporting (or when a newly streamed / outfit-swapped ped's
//! expression parameter table does not contain a referenced secondary-motion hash):
//! 1. **Unchecked `NULL` dereference at `+0x0518F642` (`vmovss xmm10, dword ptr [rax]`):**
//!    Inside `0x0518F3B0`, `+0x0518F63D` calls `0x002C4D00` (its sole caller in the entire 120 MB
//!    retail PE), which linearly searches `[rcx + 0x1C8]` (`count = [rcx + 0x1C4]`, stride `0x48`)
//!    for `[entry + 0x24] == edx`. When the hash is not present (e.g., `0x80F7E071` across 7 active
//!    entries), `0x002C4D00` returns `0` (`NULL`) and `+0x0518F642` immediately reads `[0]`.
//!    In the same function, `+0x0518F432` (`call 0x04FE37F0` -> `[rax + 0x30]`) and `+0x0518F690`
//!    (`call 0x050BB780` -> `[rax + 8]`) also dereference nullable model/component lookups without
//!    null checks.
//! 2. **Unchecked `-1` SwissTable sentinel at `+0x05135E20` (`mov ecx, dword ptr [rcx + r10*8 + 0x14]`):**
//!    Inside `0x05135CA0` (called via `0x03BE28C1 -> 0x0518C7D5 -> 0x0518CD93 -> 0x0518D5DE`), both
//!    an empty SwissTable (`+0x05135D34: je 0x051362A5`) and a key-not-found sentinel
//!    (`+0x05135DC7: mov r10d, 0xFFFFFFFF; ... jne 0x05135DE2`) jump into `+0x05135DF7` without
//!    testing `r10d == -1`, indexing `rcx + (0xFFFFFFFF >> 4) * 0x90 + 0x8C` (`+0x8FFFFFF70`) and
//!    faulting on unmapped memory instead of exiting cleanly through `+0x0513616C`.
//!
//! **What this does.**
//! 1. Detours `0x002C4D00` (`FindExpressionParam`, sole caller `0x0518F63D`) with canonical-pointer
//!    validation and returns a pointer to static `0.0f` when not found (so `0x0518F642` loads `0.0f`
//!    and `0x0518F6D4` computes finite `xmm0 * 0.0 - 1.0 = -1.0f` instead of reading `[0]`).
//! 2. Detours `0x0518F3B0` (`SecondaryMotionUpdate`) to verify `rcx`, `rdi = *(rcx + 8) & !0xF`,
//!    `0x04FE37F0`, and `0x050BB780` are non-null before entering the update loop.
//! 3. Patches `0x051362A5` (`mov ebp, [rsp+0x190]; jmp 0x0513616C`) and `0x05135DC7`
//!    (`vpmovmskb r11d, xmm1; test r11d, r11d; jne 0x051362A5`) in place (zero runtime overhead) so
//!    both empty-table and key-not-found paths in `0x05135CA0` exit cleanly through `+0x0513616C`.
//!
//! `DARNER_SECONDARY_MOTION_GUARD=0` disables all patches and hooks in this module.
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

const SWITCH: &str = "DARNER_SECONDARY_MOTION_GUARD";

/// `0x002C4D00`: `FindExpressionParam(rcx = secondary_motion + 0x20, edx = hash) -> *const f32`.
/// Sole caller in retail `1.0.2.1`: `0x0518F63D`.
/// Prologue: `movsxd r8, dword ptr [rcx + 0x1c4]` (7 bytes, zero RIP-relative).
const FIND_PARAM_RVA: usize = 0x002C_4D00;
const FIND_PARAM_ENTRY: [u8; 7] = [0x4C, 0x63, 0x81, 0xC4, 0x01, 0x00, 0x00];

/// `0x0518F3B0`: `SecondaryMotionUpdate(rcx = secondary_motion, xmm1 = dt)`.
/// Prologue: `push r15..rbx` (12 bytes, zero RIP-relative).
const UPDATE_RVA: usize = 0x0518_F3B0;
const UPDATE_ENTRY: [u8; 12] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53];

/// Nullable model/component lookup helpers dereferenced unchecked inside `0x0518F3B0`.
const LOOKUP_MODEL_DATA_RVA: usize = 0x04FE_37F0;
const LOOKUP_COMP_DATA_RVA: usize = 0x050B_B780;

/// `0x05135DC7..0x05135DD6` inside `0x05135CA0`:
/// Original (15 B): `mov r10d, -1; vpmovmskb r11d, xmm1; test r11d, r11d; jne 0x5135de2`.
/// Patched  (15 B): `vpmovmskb r11d, xmm1; test r11d, r11d; jne 0x51362a5 (+0x4d1); nop; nop`.
const SWISS_NOT_FOUND_RVA: usize = 0x0513_5DC7;
const SWISS_NOT_FOUND_OLD: [u8; 15] = [
    0x41, 0xBA, 0xFF, 0xFF, 0xFF, 0xFF, // mov r10d, 0xffffffff
    0xC5, 0x79, 0xD7, 0xD9, // vpmovmskb r11d, xmm1
    0x45, 0x85, 0xDB, // test r11d, r11d
    0x75, 0x0C, // jne 0x5135de2
];
const SWISS_NOT_FOUND_NEW: [u8; 15] = [
    0xC5, 0x79, 0xD7, 0xD9, // vpmovmskb r11d, xmm1
    0x45, 0x85, 0xDB, // test r11d, r11d
    0x0F, 0x85, 0xD1, 0x04, 0x00, 0x00, // jne 0x51362a5 (0x5135dd4 + 0x4d1)
    0x90, 0x90, // nop; nop
];

/// `0x051362A5..0x051362B4` inside `0x05135CA0` (reached on empty table `0x5135d34` and key-not-found):
/// Original (15 B): `mov rcx, [rax+0x38]; mov r10d, -1; jmp 0x5135de2`.
/// Patched  (15 B): `mov ebp, [rsp+0x190]; jmp 0x513616c (-0x145); nop; nop; nop`.
const SWISS_EMPTY_RVA: usize = 0x0513_62A5;
const SWISS_EMPTY_OLD: [u8; 15] = [
    0x48, 0x8B, 0x48, 0x38, // mov rcx, [rax + 0x38]
    0x41, 0xBA, 0xFF, 0xFF, 0xFF, 0xFF, // mov r10d, 0xffffffff
    0xE9, 0x2E, 0xFB, 0xFF, 0xFF, // jmp 0x5135de2
];
const SWISS_EMPTY_NEW: [u8; 15] = [
    0x8B, 0xAC, 0x24, 0x90, 0x01, 0x00, 0x00, // mov ebp, dword ptr [rsp + 0x190]
    0xE9, 0xBB, 0xFE, 0xFF, 0xFF, // jmp 0x513616c (0x51362b1 - 0x145)
    0x90, 0x90, 0x90, // nop; nop; nop
];

/// `FindExpressionParam` container field offsets (relative to `rcx = secondary_motion + 0x20`).
const PARAM_COUNT_OFF: usize = 0x1C4;
const PARAM_ENTRIES_OFF: usize = 0x1C8;
const PARAM_VALUES_OFF: usize = 0x1D8;
const PARAM_ENTRY_STRIDE: usize = 0x48;
const PARAM_ENTRY_HASH_OFF: usize = 0x24;
const MAX_PARAMS_SCAN: usize = 4096;

/// Safe static `0.0f` returned when `FindExpressionParam` misses, preventing `[0]` deref at `+0x0518F642`.
static ZERO_F32: f32 = 0.0;

static BASE: AtomicUsize = AtomicUsize::new(0);
static ORIG_FIND_PARAM: AtomicUsize = AtomicUsize::new(0);
static ORIG_UPDATE: AtomicUsize = AtomicUsize::new(0);
static MISSING_PARAM_HITS: AtomicU64 = AtomicU64::new(0);
static SKIPPED_NULL_UPDATES: AtomicU64 = AtomicU64::new(0);

#[inline]
fn is_canonical_user_ptr(ptr: usize) -> bool {
    ptr >= 0x1_0000 && (ptr >> 47) == 0
}

/// Safe implementation of `0x002C4D00` (`FindExpressionParam`), returning `Some(ptr)` on match
/// or `None` if the container is uninitialized, malformed, or the hash is absent.
///
/// # Safety
/// `container` must be either null/non-canonical or a readable expression-parameter container.
unsafe fn lookup_param_ptr(container: *const u8, hash: u32) -> Option<*const f32> {
    if !is_canonical_user_ptr(container as usize) {
        return None;
    }
    let count = unsafe { (container.add(PARAM_COUNT_OFF) as *const i32).read_volatile() };
    if count <= 0 {
        return None;
    }
    let n = (count as usize).min(MAX_PARAMS_SCAN);
    let entries = unsafe { (container.add(PARAM_ENTRIES_OFF) as *const usize).read_volatile() };
    let values = unsafe { (container.add(PARAM_VALUES_OFF) as *const usize).read_volatile() };
    if !is_canonical_user_ptr(entries) || !is_canonical_user_ptr(values) {
        return None;
    }
    for i in 0..n {
        let slot_addr = entries.wrapping_add(i.wrapping_mul(PARAM_ENTRY_STRIDE));
        let desc = unsafe { (slot_addr as *const usize).read_volatile() };
        if !is_canonical_user_ptr(desc) {
            continue;
        }
        let entry_hash = unsafe { ((desc + PARAM_ENTRY_HASH_OFF) as *const u32).read_volatile() };
        if entry_hash == hash {
            return Some((values.wrapping_add(i.wrapping_mul(4))) as *const f32);
        }
    }
    None
}

extern "win64" fn find_param_hook(container: *const u8, hash: u32) -> *const f32 {
    if let Some(ptr) = unsafe { lookup_param_ptr(container, hash) } {
        return ptr;
    }
    let n = MISSING_PARAM_HITS.fetch_add(1, Ordering::Relaxed) + 1;
    if n <= 8 || n.is_power_of_two() {
        let count = if is_canonical_user_ptr(container as usize) {
            unsafe { (container.add(PARAM_COUNT_OFF) as *const i32).read_volatile() }
        } else {
            -1
        };
        tracing::warn!(
            count = n,
            container = format_args!("{:p}", container),
            hash = format_args!("{hash:#010x}"),
            param_count = count,
            "[solstice] missing secondary-motion expression param in 0x2c4d00; returning 0.0f fallback (prevented +0x518f642 null read)"
        );
    }
    &raw const ZERO_F32
}

extern "win64" fn update_hook(motion: *mut u8, dt: f32) {
    let base = BASE.load(Ordering::Acquire);
    if base != 0 {
        let valid = if is_canonical_user_ptr(motion as usize) {
            let entity = unsafe { (motion.add(8) as *const usize).read_volatile() } & !0xFusize;
            if is_canonical_user_ptr(entity) {
                let entity_id = unsafe { ((entity + 0x9C) as *const u32).read_volatile() };
                let lookup_model: extern "win64" fn(u32) -> usize = unsafe { std::mem::transmute(base + LOOKUP_MODEL_DATA_RVA) };
                let lookup_comp: extern "win64" fn(u32) -> usize = unsafe { std::mem::transmute(base + LOOKUP_COMP_DATA_RVA) };
                is_canonical_user_ptr(lookup_model(entity_id)) && is_canonical_user_ptr(lookup_comp(entity_id))
            } else {
                false
            }
        } else {
            false
        };
        if !valid {
            let n = SKIPPED_NULL_UPDATES.fetch_add(1, Ordering::Relaxed) + 1;
            if n <= 8 || n.is_power_of_two() {
                tracing::warn!(
                    count = n,
                    motion = format_args!("{:p}", motion),
                    "[solstice] skipped SecondaryMotionUpdate (+0x518f3b0) for entity with null model/component data"
                );
            }
            return;
        }
    }
    let orig: extern "win64" fn(*mut u8, f32) = unsafe { std::mem::transmute(ORIG_UPDATE.load(Ordering::Acquire)) };
    orig(motion, dt);
}

fn disabled() -> bool {
    std::env::var(SWITCH).is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"))
}

/// Installs the secondary-motion expression param guard and SwissTable not-found patches.
///
/// # Safety
/// The `1.0.2.1` title image is mapped at `base` and no title threads are executing yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if disabled() {
        tracing::info!("the engine: secondary-motion guard disabled ({SWITCH}=0)");
        return Ok(());
    }
    BASE.store(base, Ordering::Release);
    unsafe {
        super::change(base, SWISS_EMPTY_RVA, &SWISS_EMPTY_OLD, &SWISS_EMPTY_NEW, "secondary-motion SwissTable empty exit")?;
        super::change(base, SWISS_NOT_FOUND_RVA, &SWISS_NOT_FOUND_OLD, &SWISS_NOT_FOUND_NEW, "secondary-motion SwissTable not-found exit")?;
        darner_loader::detour(
            base + FIND_PARAM_RVA,
            &FIND_PARAM_ENTRY,
            &[],
            find_param_hook as *const () as usize,
            &ORIG_FIND_PARAM,
        )
        .map_err(|why| format!("the engine: FindExpressionParam guard at +{FIND_PARAM_RVA:#x}: {why}"))?;
        darner_loader::detour(
            base + UPDATE_RVA,
            &UPDATE_ENTRY,
            &[],
            update_hook as *const () as usize,
            &ORIG_UPDATE,
        )
        .map_err(|why| format!("the engine: SecondaryMotionUpdate guard at +{UPDATE_RVA:#x}: {why}"))?;
    }
    tracing::info!(
        "the engine: secondary-motion guard active (0x2c4d00 fallback, +0x518f3b0 null guard, 0x5135ca0 SwissTable not-found exit; {SWITCH}=0 turns it off)"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_param_returns_matching_value_ptr_and_zero_fallback_on_miss() {
        let mut container = vec![0u8; 0x200];
        let mut desc0 = vec![0u8; 0x30];
        let mut desc1 = vec![0u8; 0x30];
        desc0[PARAM_ENTRY_HASH_OFF..PARAM_ENTRY_HASH_OFF + 4].copy_from_slice(&0x1111_2222u32.to_le_bytes());
        desc1[PARAM_ENTRY_HASH_OFF..PARAM_ENTRY_HASH_OFF + 4].copy_from_slice(&0x3333_4444u32.to_le_bytes());

        // 3 entries (stride 0x48), middle entry null to test resilience.
        let mut entries = vec![0u8; PARAM_ENTRY_STRIDE * 3];
        entries[0..8].copy_from_slice(&(desc0.as_ptr() as usize).to_le_bytes());
        entries[PARAM_ENTRY_STRIDE * 2..PARAM_ENTRY_STRIDE * 2 + 8].copy_from_slice(&(desc1.as_ptr() as usize).to_le_bytes());

        let values = [0.25f32, 0.5f32, 0.75f32];
        container[PARAM_COUNT_OFF..PARAM_COUNT_OFF + 4].copy_from_slice(&3i32.to_le_bytes());
        container[PARAM_ENTRIES_OFF..PARAM_ENTRIES_OFF + 8].copy_from_slice(&(entries.as_ptr() as usize).to_le_bytes());
        container[PARAM_VALUES_OFF..PARAM_VALUES_OFF + 8].copy_from_slice(&(values.as_ptr() as usize).to_le_bytes());

        // Exact hits return the exact element in `values`.
        let p0 = find_param_hook(container.as_ptr(), 0x1111_2222);
        assert_eq!(p0, &raw const values[0]);
        assert_eq!(unsafe { *p0 }, 0.25);

        let p2 = find_param_hook(container.as_ptr(), 0x3333_4444);
        assert_eq!(p2, &raw const values[2]);
        assert_eq!(unsafe { *p2 }, 0.75);

        // Missing hash (the exact 0x80f7e071 crash condition) returns `&ZERO_F32` instead of NULL!
        let miss = find_param_hook(container.as_ptr(), 0x80F7_E071);
        assert!(!miss.is_null());
        assert_eq!(miss, &raw const ZERO_F32);
        assert_eq!(unsafe { *miss }, 0.0);

        // Null container / zero count also safely return `&ZERO_F32`.
        assert_eq!(find_param_hook(std::ptr::null(), 0x80F7_E071), &raw const ZERO_F32);
        container[PARAM_COUNT_OFF..PARAM_COUNT_OFF + 4].copy_from_slice(&0i32.to_le_bytes());
        assert_eq!(find_param_hook(container.as_ptr(), 0x1111_2222), &raw const ZERO_F32);
    }

    #[test]
    fn swisstable_patch_branch_targets_are_exact() {
        // `0x05135DCE: 0F 85 D1 04 00 00` -> next RIP `0x05135DD4` + `0x4D1` = `0x051362A5`.
        let disp_not_found = i32::from_le_bytes(SWISS_NOT_FOUND_NEW[9..13].try_into().unwrap()) as isize;
        assert_eq!((SWISS_NOT_FOUND_RVA as isize + 13 + disp_not_found) as usize, SWISS_EMPTY_RVA);

        // `0x051362AC: E9 BB FE FF FF` -> next RIP `0x051362B1` + `-0x145` = `0x0513616C`.
        let disp_exit = i32::from_le_bytes(SWISS_EMPTY_NEW[8..12].try_into().unwrap()) as isize;
        assert_eq!((SWISS_EMPTY_RVA as isize + 12 + disp_exit) as usize, 0x0513_616C);
    }

    #[test]
    fn retail_pe_secondary_motion_sites_match_live_binary() {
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

        // 1. Verify hook prologues.
        assert_eq!(&bytes[rva_to_off(FIND_PARAM_RVA)..rva_to_off(FIND_PARAM_RVA) + FIND_PARAM_ENTRY.len()], &FIND_PARAM_ENTRY);
        assert_eq!(&bytes[rva_to_off(UPDATE_RVA)..rva_to_off(UPDATE_RVA) + UPDATE_ENTRY.len()], &UPDATE_ENTRY);

        // 2. Verify sole call `0x0518F63D: call 0x2c4d00` and crashing `0x0518F642: vmovss xmm10, [rax]`.
        let call_off = rva_to_off(0x0518_F63D);
        assert_eq!(bytes[call_off], 0xE8);
        let disp = i32::from_le_bytes(bytes[call_off + 1..call_off + 5].try_into().unwrap()) as isize;
        assert_eq!((0x0518_F642isize + disp) as usize, FIND_PARAM_RVA);
        assert_eq!(&bytes[call_off + 5..call_off + 9], &[0xC5, 0x7A, 0x10, 0x10]);

        // 3. Verify `0x05135CA0` SwissTable patch sites and clean epilogue `0x0513616C: vpxor xmm0, xmm0, xmm0`.
        assert_eq!(&bytes[rva_to_off(SWISS_NOT_FOUND_RVA)..rva_to_off(SWISS_NOT_FOUND_RVA) + SWISS_NOT_FOUND_OLD.len()], &SWISS_NOT_FOUND_OLD);
        assert_eq!(&bytes[rva_to_off(SWISS_EMPTY_RVA)..rva_to_off(SWISS_EMPTY_RVA) + SWISS_EMPTY_OLD.len()], &SWISS_EMPTY_OLD);
        assert_eq!(&bytes[rva_to_off(0x0513_616C)..rva_to_off(0x0513_616C) + 4], &[0xC5, 0xF9, 0xEF, 0xC0]);

        // 4. Verify `0x0518F432: call 0x4fe37f0` and `0x0518F690: call 0x50bb780`.
        let c1 = rva_to_off(0x0518_F432);
        assert_eq!(bytes[c1], 0xE8);
        let d1 = i32::from_le_bytes(bytes[c1 + 1..c1 + 5].try_into().unwrap()) as isize;
        assert_eq!((0x0518_F437isize + d1) as usize, LOOKUP_MODEL_DATA_RVA);

        let c2 = rva_to_off(0x0518_F690);
        assert_eq!(bytes[c2], 0xE8);
        let d2 = i32::from_le_bytes(bytes[c2 + 1..c2 + 5].try_into().unwrap()) as isize;
        assert_eq!((0x0518_F695isize + d2) as usize, LOOKUP_COMP_DATA_RVA);
    }
}
