//! Self-healing guard for RAGE's lock-free small-block (`<= 0x4fe0 B`) freelist pop (`title+0x04e986c0`).
//!
//! Retail `1.0.2.1` allocates `<= 0x4fe0`-byte objects from `0x5000`-byte (`20 KiB`) slabs inside the
//! global pool at `*(base + 0x09e47720)` (`num_slabs = *(u32*)(base + 0x09e47728)`). Freed slots store
//! the next-free 32-bit pool offset at `*(u32*)(pool_base + offset)`, and each size-class bucket head
//! packs `(u32 aba_tag << 32) | u32 offset` (`0xFFFFFFFF` = empty).
//!
//! If a post-free write (UAF) corrupts a freed slot's first 4 bytes with a non-offset value, the stock
//! pop at `0x04e986c0` dereferences `[rsi + r11]` at `0x04e986f7` and faults with `0xC0000005` (seen in
//! live play after 21 minutes / 33,996 frames).
//!
//! Hooking the sole call site `0x04e9860e` (`call 0x4e986c0`) inside `0x04e985d0`:
//! - Validates `pool_base != 0`, `num_slabs != 0`, `(offset & 7) == 0`, `(offset % 0x5000) >= 8`,
//!   and `offset + 4 <= num_slabs * 0x5000` before every `[pool_base + offset]` read.
//! - Also validates the popped `next` link before publishing it into the bucket head — using an
//!   ABA-safe CAS so benign concurrent pop+reuse never triggers a false heal, while genuine corruption
//!   atomically resets the bucket head to `(tag + 1) | 0xFFFFFFFF`, logs a rate-limited warning, and
//!   returns `NULL` so `0x04e985d0` seamlessly allocates a fresh `20 KiB` slab via `0x0005af70` (or
//!   `0x001379f0` falls back to `[base + 0x09e47978]`).
//!
//! `DARNER_SMALL_ALLOC_GUARD=0`: keeps the stock retail `0x04e986c0` call untouched.
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// Sole call site of `0x04e986c0` inside `0x04e985d0` (`e8 ad 00 00 00`).
const CALL_SITE: usize = 0x04E9_860E;
const CALL_BYTES: [u8; 5] = [0xE8, 0xAD, 0x00, 0x00, 0x00];
/// Global small-allocator pool base (`*mut u8`) and slab count (`u32`, each slab `0x5000` bytes).
const POOL_BASE: usize = 0x09E4_7720;
const POOL_SLABS: usize = 0x09E4_7728;
/// Size of one small-allocator slab (`20 KiB`) and its leading 8-byte slab header.
const SLAB_BYTES: u64 = 0x5000;
const SLAB_HEADER: u64 = 8;
/// Empty freelist offset sentinel (`0xFFFFFFFF`).
const EMPTY: u32 = u32::MAX;
const TAG_MASK: u64 = 0xFFFF_FFFF_0000_0000;
const TAG_INC: u64 = 1u64 << 32;

const SWITCH: &str = "DARNER_SMALL_ALLOC_GUARD";

static BASE: AtomicUsize = AtomicUsize::new(0);
static HEALED: AtomicU64 = AtomicU64::new(0);

#[inline]
fn is_valid_offset(offset: u32, pool_bytes: u64) -> bool {
    let off = u64::from(offset);
    offset != EMPTY
        && (off & 7) == 0
        && (off % SLAB_BYTES) >= SLAB_HEADER
        && off.checked_add(4).is_some_and(|end| end <= pool_bytes)
}

#[inline]
fn next_tagged(head: u64, offset: u32) -> u64 {
    ((head & TAG_MASK).wrapping_add(TAG_INC)) | u64::from(offset)
}

fn log_healed(bucket: usize, kind: &'static str, bad_offset: u32, pool_bytes: u64) {
    let n = HEALED.fetch_add(1, Ordering::Relaxed) + 1;
    if n <= 8 || n.is_power_of_two() {
        tracing::warn!(
            count = n,
            kind,
            bucket = format_args!("{bucket:#x}"),
            bad_offset = format_args!("{bad_offset:#x}"),
            pool_bytes = format_args!("{pool_bytes:#x}"),
            "[solstice] healed corrupted small-alloc freelist bucket; falling back to fresh 20 KiB slab"
        );
    }
}

/// Core ABA-safe guarded pop shared by the live retail hook and unit tests.
///
/// # Safety
/// `bucket_head` must point to a valid 8-byte aligned `AtomicU64` freelist head, and `pool_base`
/// must be readable for `pool_bytes` bytes whenever `pool_base != 0 && pool_bytes != 0`.
unsafe fn pop_guarded(bucket_head: &AtomicU64, pool_base: usize, pool_bytes: u64) -> usize {
    if pool_base == 0 || pool_bytes == 0 {
        return 0;
    }
    let mut head = bucket_head.load(Ordering::Acquire);
    loop {
        let offset = head as u32;
        if offset == EMPTY {
            return 0;
        }
        if !is_valid_offset(offset, pool_bytes) {
            // Corrupted bucket head: atomically reset to `(tag + 1) | EMPTY` so `0x4e985d0` pulls a fresh slab.
            let healed = next_tagged(head, EMPTY);
            match bucket_head.compare_exchange_weak(head, healed, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => {
                    log_healed(std::ptr::from_ref(bucket_head) as usize, "head", offset, pool_bytes);
                    return 0;
                }
                Err(actual) => {
                    head = actual;
                    continue;
                }
            }
        }
        // SAFETY: `offset` is 8-byte aligned and strictly within `[pool_base .. pool_base + pool_bytes - 4]`.
        let next = unsafe { ((pool_base + offset as usize) as *const u32).read_volatile() };
        if next != EMPTY && !is_valid_offset(next, pool_bytes) {
            // Either a benign concurrent pop+reuse overwrote this slot (in which case `head` already changed and
            // the CAS fails harmlessly) OR a genuine UAF overwrote the freed slot's next-link while still at head.
            let healed = next_tagged(head, EMPTY);
            match bucket_head.compare_exchange_weak(head, healed, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => {
                    log_healed(std::ptr::from_ref(bucket_head) as usize, "next", next, pool_bytes);
                    return 0;
                }
                Err(actual) => {
                    head = actual;
                    continue;
                }
            }
        }
        let replacement = next_tagged(head, next);
        match bucket_head.compare_exchange_weak(head, replacement, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return pool_base + offset as usize,
            Err(actual) => head = actual,
        }
    }
}

extern "system" fn guarded_pop(bucket_head: *const AtomicU64) -> usize {
    if bucket_head.is_null() {
        return 0;
    }
    let base = BASE.load(Ordering::Acquire);
    if base == 0 {
        return 0;
    }
    // SAFETY: `POOL_BASE` and `POOL_SLABS` are permanent globals in the mapped retail `1.0.2.1` image.
    let (pool_base, num_slabs) = unsafe {
        let p = ((base + POOL_BASE) as *const usize).read_volatile();
        let slabs = ((base + POOL_SLABS) as *const u32).read_volatile();
        (p, slabs)
    };
    let pool_bytes = u64::from(num_slabs).saturating_mul(SLAB_BYTES);
    // SAFETY: `bucket_head` is the non-null aligned bucket head pointer passed by `0x04e985d0`.
    unsafe { pop_guarded(&*bucket_head, pool_base, pool_bytes) }
}

fn disabled() -> bool {
    std::env::var(SWITCH).is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"))
}

/// Installs the self-healing small-allocator freelist pop guard at `base + 0x04e9860e`.
///
/// # Safety
/// The `1.0.2.1` title image is mapped at `base` and no title threads are executing yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if disabled() {
        tracing::info!("the engine: small-alloc freelist guard disabled ({SWITCH}=0)");
        return Ok(());
    }
    BASE.store(base, Ordering::Release);
    // SAFETY: call-site bytes at `0x04e9860e` are verified before patching.
    unsafe { darner_loader::call_site(base + CALL_SITE, &CALL_BYTES, guarded_pop as *const () as usize) }
        .map_err(|why| format!("the engine: small-alloc freelist guard at +{CALL_SITE:#x}: {why}"))?;
    tracing::info!("the engine: small-alloc freelist guard active at +{CALL_SITE:#x} ({SWITCH}=0 turns it off)");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_pop_empty_pop_and_aba_tag_increment() {
        let mut pool = vec![0u8; (SLAB_BYTES * 2) as usize];
        let base = pool.as_mut_ptr() as usize;
        // Build 2-node chain: offset 0x0018 -> offset 0x5010 -> EMPTY.
        unsafe {
            ((base + 0x0018) as *mut u32).write(0x5010);
            ((base + 0x5010) as *mut u32).write(EMPTY);
        }
        let head = AtomicU64::new((7u64 << 32) | 0x0018);
        let p1 = unsafe { pop_guarded(&head, base, pool.len() as u64) };
        assert_eq!(p1, base + 0x0018);
        assert_eq!(head.load(Ordering::Relaxed), (8u64 << 32) | 0x5010);

        let p2 = unsafe { pop_guarded(&head, base, pool.len() as u64) };
        assert_eq!(p2, base + 0x5010);
        assert_eq!(head.load(Ordering::Relaxed), (9u64 << 32) | u64::from(EMPTY));

        let p3 = unsafe { pop_guarded(&head, base, pool.len() as u64) };
        assert_eq!(p3, 0);
        assert_eq!(head.load(Ordering::Relaxed), (9u64 << 32) | u64::from(EMPTY));
    }

    #[test]
    fn corrupted_head_and_corrupted_next_self_heal_with_aba_tag() {
        let mut pool = vec![0u8; (SLAB_BYTES * 2) as usize];
        let base = pool.as_mut_ptr() as usize;
        let len = pool.len() as u64;

        // 1. Out-of-bounds corrupted head (the exact 0x04e986f7 0xC0000005 crash condition).
        let oob_head = AtomicU64::new((3u64 << 32) | 0xBF80_0000);
        assert_eq!(unsafe { pop_guarded(&oob_head, base, len) }, 0);
        assert_eq!(oob_head.load(Ordering::Relaxed), (4u64 << 32) | u64::from(EMPTY));

        // 2. Unaligned corrupted head (`& 7 != 0`).
        let unaligned_head = AtomicU64::new((11u64 << 32) | 0x0013);
        assert_eq!(unsafe { pop_guarded(&unaligned_head, base, len) }, 0);
        assert_eq!(unaligned_head.load(Ordering::Relaxed), (12u64 << 32) | u64::from(EMPTY));

        // 3. Slab header offset (`offset % 0x5000 < 8`) is invalid and healed cleanly.
        let header_head = AtomicU64::new((20u64 << 32) | 0x5000);
        assert_eq!(unsafe { pop_guarded(&header_head, base, len) }, 0);
        assert_eq!(header_head.load(Ordering::Relaxed), (21u64 << 32) | u64::from(EMPTY));

        // 4. Valid head whose freed slot's first 4 bytes were overwritten by UAF (`next = 0xDEADBEEF`).
        unsafe { ((base + 0x0020) as *mut u32).write(0xDEAD_BEEF) };
        let uaf_head = AtomicU64::new((42u64 << 32) | 0x0020);
        assert_eq!(unsafe { pop_guarded(&uaf_head, base, len) }, 0);
        assert_eq!(uaf_head.load(Ordering::Relaxed), (43u64 << 32) | u64::from(EMPTY));

        // 5. Null pool base or zero length returns 0 without touching head.
        let untouched = AtomicU64::new((5u64 << 32) | 0x0018);
        assert_eq!(unsafe { pop_guarded(&untouched, 0, len) }, 0);
        assert_eq!(unsafe { pop_guarded(&untouched, base, 0) }, 0);
        assert_eq!(untouched.load(Ordering::Relaxed), (5u64 << 32) | 0x0018);
    }

    #[test]
    fn retail_pe_call_site_and_globals_match_live_binary() {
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
        let off = rva_to_off(CALL_SITE);
        assert_eq!(&bytes[off..off + 5], &CALL_BYTES, "call site +{CALL_SITE:#x} bytes mismatch");
        // Verify `0x04e986ea: mov rsi, [rip + disp32]` targets `POOL_BASE` (`0x09e47720`).
        let mov_rsi = rva_to_off(0x04E9_86EA);
        assert_eq!(&bytes[mov_rsi..mov_rsi + 3], &[0x48, 0x8B, 0x35]);
        let disp = i32::from_le_bytes(bytes[mov_rsi + 3..mov_rsi + 7].try_into().unwrap()) as isize;
        assert_eq!((0x04E9_86EAisize + 7 + disp) as usize, POOL_BASE);
        // Verify `0x00018cf5: mov edx, [rip + disp32]` targets `POOL_SLABS` (`0x09e47728`).
        let mov_slabs = rva_to_off(0x0001_8CF5);
        assert_eq!(&bytes[mov_slabs..mov_slabs + 2], &[0x8B, 0x15]);
        let disp2 = i32::from_le_bytes(bytes[mov_slabs + 2..mov_slabs + 6].try_into().unwrap()) as isize;
        assert_eq!((0x0001_8CF5isize + 6 + disp2) as usize, POOL_SLABS);
    }
}
