//! Self-healing invariant guard for RAGE's main-heap `sysMemSimpleAllocator` doubly-linked free lists
//! (`RemoveFreeList` `+0x055AA4C0`, `InsertFreeList` `+0x055AA500`, `Search1` `+0x055AA530`,
//! `Search2` `+0x055AA580`, retail build `1.0.2.1`).
//!
//! **Root cause of `darner.exe+0x0558FFFF` (`unix 1798413558`, `crashes.log` L464–490).**
//! Retail `sysMemSimpleAllocator` (vtable `+0x06187FE0`, `Allocate` `+0x00069D80`, `Free`
//! `+0x000187B0`, `Resize` `+0x01BF4790`) stores a 16-byte header before each payload:
//! - `+0x00` (`u32`): `(hdr_addr as u32)` self-address guard magic
//! - `+0x04` (`u32`): `payload_size` (bit 0 = alignment-pad flag)
//! - `+0x08` (`u32`): `prev_block_total_size`
//! - `+0x0C` (`u16`): tracking tag
//! - `+0x0E` (`u16`): flags — bit 10 (`0x0400`, byte `+0x0F` bit 2 `0x04`) = `USED`, `0` = `FREE`
//! - `+0x10` (`usize`): `prev_free` (when free; aliases user payload `+0x00`)
//! - `+0x18` (`usize`): `next_free` (when free; aliases user payload `+0x08`)
//!
//! Bucket heads live at `[alloc + 0x30 + bucket*8]` and tails at `[alloc + 0x930 + bucket*8]`
//! (`288` buckets `0..0x120`; `heap_base` at `[alloc + 0x20]`, `heap_size` at `[alloc + 0x1230]`).
//!
//! Retail `RemoveFreeList` (`+0x055AA4C0`) unlinks `node` with zero validation on `prev` or `next`:
//! ```c
//! prev = node->prev; next = node->next;
//! if (prev) prev->next = next; else head[b] = next;
//! if (next) next->prev = prev; else tail[b] = prev;
//! ```
//! When a bucket holds `head[0x86] -> A <-> C <-> B -> NULL` and a stray write clears `A->next`
//! (`[A + 0x18] = 0`) while `A` is free:
//! 1. `Allocate(0x130)` pops `A` for a live `CMapDataContents` (`rsi = A + 0x10 = 0x13356ee50`),
//!    splits `A` down to `0x130` bytes (`USED`, `0x0401`), and `RemoveFreeList(A)` sees `A->next == 0`,
//!    never clearing `C->prev`. `C` stays physically marked `FREE` with stale `C->prev = A` and `C->next = B`.
//! 2. Later, freeing a physical neighbor coalesces `C` and invokes `RemoveFreeList(C)` (`0x000188A1`
//!    or `0x0001890D`). Because `RemoveFreeList` never checks whether `prev` is actually `FREE` or
//!    reciprocally linked (`prev->next == C`), it blindly executes:
//!    - `[A + 0x18] = B` -> overwrites live `CMapDataContents::m_entities` (`[rsi + 0x08]`) with free
//!      block header `B` (`0x133886f00`)!
//!    - `[B + 0x10] = A` -> propagates the dangling pointer to `B->prev = 0x13356ee40` (`rsi - 0x10`)!
//! 3. During streaming unload (`CMapDataStore::Remove -> CMapDataContents::Destroy -> 0x0558FF20`),
//!    reading `m_entities[0]` loads `B`'s header word `[0x133886f00] = 0x00000860_33886f00` as an
//!    entity pointer and faults at `0x0558FFFF` (`cmp byte ptr [r14 + 0x30], 4`, reading `0x86033886f30`).
//!
//! **What this does.**
//! Replaces all 10 retail `call` sites to the four `sysMemSimpleAllocator` free-list helpers
//! (all called under `alloc + 0x1260` lock with standard win64 ABI):
//! - `RemoveFreeList` (`+0x000188A1`, `+0x0001890D`, `+0x00069EC1`, `+0x01BF48C9`): verifies that any
//!   non-null `prev`/`next` lies within `[heap_base, heap_end - 0x20]`, passes self-address magic,
//!   has `USED == 0` (`FREE`), and holds a reciprocal link (`prev->next == node` / `next->prev == node`)
//!   before writing through it. Stale links pointing into live `USED` allocations are never written to,
//!   and valid neighbors are cleanly detached (`prev = 0` / `next = 0`) instead of inheriting a stale
//!   pointer to a live object.
//! - `InsertFreeList` (`+0x0001897C`, `+0x00069F46`, `+0x0006A042`, `+0x01BF4916`): verifies `head[b]`
//!   is a valid `FREE` block before writing `head[b]->prev = node`, protecting live vtables at `+0x00`.
//! - `Search1` (`+0x00069DF5`) & `Search2` (`+0x00069E48`): validates every visited node (`FREE`, magic,
//!   bounds, `cur->prev == expected_prev`, which also guarantees acyclicity in O(1)) and truncates any
//!   corrupted tail link instead of trapping `int3` or returning a `USED` block.
//!
//! `DARNER_SIMPLE_ALLOC_GUARD=0` disables all 10 call-site hooks.
use std::sync::atomic::{AtomicU64, Ordering};

const SWITCH: &str = "DARNER_SIMPLE_ALLOC_GUARD";

/// `sysMemSimpleAllocator` field offsets (retail `1.0.2.1`).
const ALLOC_HEAP_BASE_OFF: usize = 0x0020;
const ALLOC_HEADS_OFF: usize = 0x0030;
const ALLOC_TAILS_OFF: usize = 0x0930;
const ALLOC_HEAP_SIZE_OFF: usize = 0x1230;
const NUM_BUCKETS: usize = 0x120; // 288 buckets (`0..=0x11F`)

/// `sysMemSimpleAllocator` block header & free-link field offsets.
const BLK_MAGIC_OFF: usize = 0x00;
const BLK_SIZE_OFF: usize = 0x04;
const BLK_FLAGS_HI_OFF: usize = 0x0F; // bit 2 (`0x04`) == bit 10 (`0x0400`) of word `+0x0E` = USED
const BLK_HDR_BYTES: usize = 0x10;
const BLK_MIN_BYTES: usize = 0x20; // 0x10 header + >= 0x10 payload (holds `prev_free` & `next_free`)
const BLK_PREV_OFF: usize = 0x10;
const BLK_NEXT_OFF: usize = 0x18;
const BLK_USED_BIT_HI: u8 = 0x04;

/// Hard upper bound on nodes visited in a single bucket scan (acyclicity is already enforced by
/// `cur->prev == expected_prev`, so this is purely a belt-and-suspenders bound).
const MAX_SCAN_STEPS: usize = 1_048_576;

/// All 4 call sites of `RemoveFreeList` (`+0x055AA4C0`) in retail `1.0.2.1`.
const REMOVE_SITES: [(usize, [u8; 5], &str); 4] = [
    (0x0001_88A1, [0xE8, 0x1A, 0x1C, 0x59, 0x05], "Free forward-coalesce"),
    (0x0001_890D, [0xE8, 0xAE, 0x1B, 0x59, 0x05], "Free backward-coalesce"),
    (0x0006_9EC1, [0xE8, 0xFA, 0x05, 0x54, 0x05], "Allocate unlink"),
    (0x01BF_48C9, [0xE8, 0xF2, 0x5B, 0x9B, 0x03], "Resize forward-coalesce"),
];

/// All 4 call sites of `InsertFreeList` (`+0x055AA500`) in retail `1.0.2.1`.
const INSERT_SITES: [(usize, [u8; 5], &str); 4] = [
    (0x0001_897C, [0xE8, 0x7F, 0x1B, 0x59, 0x05], "Free insert"),
    (0x0006_9F46, [0xE8, 0xB5, 0x05, 0x54, 0x05], "Allocate front-split"),
    (0x0006_A042, [0xE8, 0xB9, 0x04, 0x54, 0x05], "Allocate tail-split"),
    (0x01BF_4916, [0xE8, 0xE5, 0x5B, 0x9B, 0x03], "Resize tail-split"),
];

/// Sole call site of `Search1` (`+0x055AA530`, first-fit `< 0x1000`) in retail `1.0.2.1`.
const SEARCH1_SITE: (usize, [u8; 5]) = (0x0006_9DF5, [0xE8, 0x36, 0x07, 0x54, 0x05]);

/// Sole call site of `Search2` (`+0x055AA580`, best-fit `>= 0x1000` / fallback) in retail `1.0.2.1`.
const SEARCH2_SITE: (usize, [u8; 5]) = (0x0006_9E48, [0xE8, 0x33, 0x07, 0x54, 0x05]);

static BLOCKED_REMOVES: AtomicU64 = AtomicU64::new(0);
static HEALED_INSERTS: AtomicU64 = AtomicU64::new(0);
static HEALED_SEARCHES: AtomicU64 = AtomicU64::new(0);

#[inline]
unsafe fn heap_bounds(alloc: *mut u8) -> Option<(usize, usize)> {
    if alloc.is_null() {
        return None;
    }
    let base = unsafe { (alloc.add(ALLOC_HEAP_BASE_OFF) as *const usize).read() };
    let size = unsafe { (alloc.add(ALLOC_HEAP_SIZE_OFF) as *const usize).read() };
    if base == 0 || size < BLK_MIN_BYTES {
        return None;
    }
    let end = base.checked_add(size)?;
    Some((base, end))
}

#[inline]
fn is_in_heap(ptr: usize, heap_base: usize, heap_end: usize) -> bool {
    ptr >= heap_base
        && (ptr & 7) == 0
        && ((ptr - heap_base) & 0xF) == 0
        && ptr.checked_add(BLK_MIN_BYTES).is_some_and(|tail| tail <= heap_end)
}

/// Returns `true` iff `ptr` is a structurally valid, currently `FREE` block header within
/// `[heap_base, heap_end)`.
///
/// # Safety
/// `[heap_base, heap_end)` must be readable memory belonging to `alloc`.
#[inline]
unsafe fn is_valid_free_block(ptr: usize, heap_base: usize, heap_end: usize) -> bool {
    if !is_in_heap(ptr, heap_base, heap_end) {
        return false;
    }
    let blk = ptr as *const u8;
    let magic = unsafe { (blk.add(BLK_MAGIC_OFF) as *const u32).read() };
    if magic != (ptr as u32) {
        return false;
    }
    let flags_hi = unsafe { blk.add(BLK_FLAGS_HI_OFF).read() };
    (flags_hi & BLK_USED_BIT_HI) == 0
}

#[inline]
unsafe fn head_slot(alloc: *mut u8, bucket: usize) -> *mut usize {
    unsafe { alloc.add(ALLOC_HEADS_OFF + bucket * 8) as *mut usize }
}

#[inline]
unsafe fn tail_slot(alloc: *mut u8, bucket: usize) -> *mut usize {
    unsafe { alloc.add(ALLOC_TAILS_OFF + bucket * 8) as *mut usize }
}

/// Core invariant-checked `RemoveFreeList(alloc, node, bucket)` shared by live hooks and unit tests.
///
/// Returns `true` when every link invariant held (normal fast path), or `false` when corruption was
/// detected and neutralized without touching any live `USED` or non-reciprocal block.
///
/// # Safety
/// Caller holds `alloc + 0x1260`; `alloc` is a valid `sysMemSimpleAllocator*` and `node` is a block
/// header inside `alloc`'s heap.
unsafe fn remove_free_list_guarded(alloc: *mut u8, node_ptr: *mut u8, bucket: u32) -> bool {
    let bucket_idx = bucket as usize;
    if bucket_idx >= NUM_BUCKETS || node_ptr.is_null() {
        return false;
    }
    let Some((heap_base, heap_end)) = (unsafe { heap_bounds(alloc) }) else {
        return false;
    };
    let node = node_ptr as usize;
    if !is_in_heap(node, heap_base, heap_end) {
        return false;
    }

    let prev = unsafe { (node_ptr.add(BLK_PREV_OFF) as *const usize).read() };
    let next = unsafe { (node_ptr.add(BLK_NEXT_OFF) as *const usize).read() };
    let head_p = unsafe { head_slot(alloc, bucket_idx) };
    let tail_p = unsafe { tail_slot(alloc, bucket_idx) };
    let cur_head = unsafe { head_p.read() };
    let cur_tail = unsafe { tail_p.read() };

    let prev_valid_node = prev != 0
        && prev != node
        && unsafe { is_valid_free_block(prev, heap_base, heap_end) }
        && unsafe { ((prev + BLK_NEXT_OFF) as *const usize).read() } == node;
    let next_valid_node = next != 0
        && next != node
        && unsafe { is_valid_free_block(next, heap_base, heap_end) }
        && unsafe { ((next + BLK_PREV_OFF) as *const usize).read() } == node;

    let prev_ok = if prev == 0 { cur_head == node } else { prev_valid_node };
    let next_ok = if next == 0 { cur_tail == node } else { next_valid_node };

    if prev_ok && next_ok {
        // Healthy fast path: bit-for-bit identical to retail `0x055AA4C0`.
        if prev != 0 {
            unsafe { ((prev + BLK_NEXT_OFF) as *mut usize).write(next) };
        } else {
            unsafe { head_p.write(next) };
        }
        if next != 0 {
            unsafe { ((next + BLK_PREV_OFF) as *mut usize).write(prev) };
        } else {
            unsafe { tail_p.write(prev) };
        }
        return true;
    }

    // Corrupted / stale-link healing path: NEVER write through an invalid, USED, or non-reciprocal
    // neighbor (prevents overwriting live `[CMapDataContents + 0x08]` / `[hdr + 0x18]`).
    let eff_prev = if prev_valid_node { prev } else { 0 };
    let eff_next = if next_valid_node { next } else { 0 };

    if eff_prev != 0 {
        unsafe { ((eff_prev + BLK_NEXT_OFF) as *mut usize).write(eff_next) };
    } else if cur_head == node {
        unsafe { head_p.write(eff_next) };
    }

    if eff_next != 0 {
        unsafe { ((eff_next + BLK_PREV_OFF) as *mut usize).write(eff_prev) };
    } else if cur_tail == node {
        unsafe { tail_p.write(eff_prev) };
    } else if cur_head == node && eff_prev == 0 {
        // `head[bucket]` just became empty (e.g. `A->next` was zeroed while `cur_tail` still pointed
        // downstream): if `cur_tail` points directly back to `node`, sever that stale back-link too,
        // and reset `tail[bucket]` to match the now-empty `head[bucket]`.
        if cur_tail != 0
            && cur_tail != node
            && unsafe { is_valid_free_block(cur_tail, heap_base, heap_end) }
            && unsafe { ((cur_tail + BLK_PREV_OFF) as *const usize).read() } == node
        {
            unsafe { ((cur_tail + BLK_PREV_OFF) as *mut usize).write(0) };
        }
        unsafe { tail_p.write(0) };
    }

    let prev_used = prev != 0
        && is_in_heap(prev, heap_base, heap_end)
        && (unsafe { ((prev + BLK_FLAGS_HI_OFF) as *const u8).read() } & BLK_USED_BIT_HI) != 0;
    let next_used = next != 0
        && is_in_heap(next, heap_base, heap_end)
        && (unsafe { ((next + BLK_FLAGS_HI_OFF) as *const u8).read() } & BLK_USED_BIT_HI) != 0;

    let n = BLOCKED_REMOVES.fetch_add(1, Ordering::Relaxed) + 1;
    if n <= 8 || n.is_power_of_two() {
        tracing::warn!(
            count = n,
            bucket = format_args!("{bucket_idx:#x}"),
            node = format_args!("{node:#x}"),
            prev = format_args!("{prev:#x}"),
            next = format_args!("{next:#x}"),
            prev_ok,
            next_ok,
            prev_used,
            next_used,
            "[solstice] blocked corrupted sysMemSimpleAllocator free-list unlink (protected live heap block)"
        );
    }
    false
}

/// Core invariant-checked `InsertFreeList(alloc, node, bucket)` shared by live hooks and unit tests.
///
/// Returns `true` on the normal fast path, or `false` if a corrupted `head[bucket]` was discarded
/// rather than writing `head->prev = node` into an invalid/live block.
///
/// # Safety
/// Caller holds `alloc + 0x1260`; `alloc` is a valid `sysMemSimpleAllocator*` and `node` is a valid
/// free block header inside `alloc`'s heap.
unsafe fn insert_free_list_guarded(alloc: *mut u8, node_ptr: *mut u8, bucket: u32) -> bool {
    let bucket_idx = bucket as usize;
    if bucket_idx >= NUM_BUCKETS || node_ptr.is_null() {
        return false;
    }
    let Some((heap_base, heap_end)) = (unsafe { heap_bounds(alloc) }) else {
        return false;
    };
    let node = node_ptr as usize;
    if !is_in_heap(node, heap_base, heap_end) {
        return false;
    }

    let head_p = unsafe { head_slot(alloc, bucket_idx) };
    let tail_p = unsafe { tail_slot(alloc, bucket_idx) };
    let old_head = unsafe { head_p.read() };

    if old_head == 0 {
        unsafe {
            (node_ptr.add(BLK_NEXT_OFF) as *mut usize).write(0);
            (node_ptr.add(BLK_PREV_OFF) as *mut usize).write(0);
            tail_p.write(node);
            head_p.write(node);
        }
        return true;
    }

    if old_head != node && unsafe { is_valid_free_block(old_head, heap_base, heap_end) } {
        unsafe {
            (node_ptr.add(BLK_NEXT_OFF) as *mut usize).write(old_head);
            ((old_head + BLK_PREV_OFF) as *mut usize).write(node);
            (node_ptr.add(BLK_PREV_OFF) as *mut usize).write(0);
            head_p.write(node);
        }
        return true;
    }

    // Corrupted `old_head` (USED, bad magic, self-duplicate, or out of heap): reset bucket to `[node]`
    // without touching `[old_head + 0x10]`.
    unsafe {
        (node_ptr.add(BLK_NEXT_OFF) as *mut usize).write(0);
        (node_ptr.add(BLK_PREV_OFF) as *mut usize).write(0);
        tail_p.write(node);
        head_p.write(node);
    }
    let n = HEALED_INSERTS.fetch_add(1, Ordering::Relaxed) + 1;
    if n <= 8 || n.is_power_of_two() {
        tracing::warn!(
            count = n,
            bucket = format_args!("{bucket_idx:#x}"),
            node = format_args!("{node:#x}"),
            bad_head = format_args!("{old_head:#x}"),
            "[solstice] healed corrupted sysMemSimpleAllocator bucket head on InsertFreeList"
        );
    }
    false
}

#[inline]
unsafe fn truncate_corrupted_bucket(alloc: *mut u8, bucket_idx: usize, expected_prev: usize, bad_cur: usize, kind: &'static str) {
    let head_p = unsafe { head_slot(alloc, bucket_idx) };
    let tail_p = unsafe { tail_slot(alloc, bucket_idx) };
    if expected_prev != 0 {
        unsafe {
            ((expected_prev + BLK_NEXT_OFF) as *mut usize).write(0);
            tail_p.write(expected_prev);
        }
    } else {
        unsafe {
            head_p.write(0);
            tail_p.write(0);
        }
    }
    let n = HEALED_SEARCHES.fetch_add(1, Ordering::Relaxed) + 1;
    if n <= 8 || n.is_power_of_two() {
        tracing::warn!(
            count = n,
            kind,
            bucket = format_args!("{bucket_idx:#x}"),
            expected_prev = format_args!("{expected_prev:#x}"),
            bad_node = format_args!("{bad_cur:#x}"),
            "[solstice] truncated corrupted sysMemSimpleAllocator free-list during bucket scan"
        );
    }
}

/// Core invariant-checked `Search1` (first-fit `< 0x1000`, matches retail `+0x055AA530`).
///
/// # Safety
/// Caller holds `alloc + 0x1260`; `alloc` is a valid `sysMemSimpleAllocator*`.
unsafe fn search_first_fit_guarded(alloc: *mut u8, bucket: u32, size: usize, align: usize) -> usize {
    let bucket_idx = bucket as usize;
    if bucket_idx >= NUM_BUCKETS || align == 0 || !align.is_power_of_two() {
        return 0;
    }
    let Some((heap_base, heap_end)) = (unsafe { heap_bounds(alloc) }) else {
        return 0;
    };

    let mask_add = align - 1;
    let align_mask = align.wrapping_neg();
    let mut cur = unsafe { head_slot(alloc, bucket_idx).read() };
    let mut expected_prev = 0usize;

    for _ in 0..MAX_SCAN_STEPS {
        if cur == 0 {
            return 0;
        }
        if !unsafe { is_valid_free_block(cur, heap_base, heap_end) }
            || unsafe { ((cur + BLK_PREV_OFF) as *const usize).read() } != expected_prev
        {
            unsafe { truncate_corrupted_bucket(alloc, bucket_idx, expected_prev, cur, "Search1") };
            return 0;
        }
        let payload_size = (unsafe { ((cur + BLK_SIZE_OFF) as *const u32).read() } & !1u32) as usize;
        let Some(end) = cur.checked_add(BLK_HDR_BYTES).and_then(|p| p.checked_add(payload_size)) else {
            unsafe { truncate_corrupted_bucket(alloc, bucket_idx, expected_prev, cur, "Search1-overflow") };
            return 0;
        };
        if end > heap_end {
            unsafe { truncate_corrupted_bucket(alloc, bucket_idx, expected_prev, cur, "Search1-bounds") };
            return 0;
        }
        let aligned = cur.wrapping_add(BLK_HDR_BYTES).wrapping_add(mask_add) & align_mask;
        if end > aligned && (end - aligned) >= size {
            return cur;
        }
        expected_prev = cur;
        cur = unsafe { ((cur + BLK_NEXT_OFF) as *const usize).read() };
    }
    unsafe { truncate_corrupted_bucket(alloc, bucket_idx, expected_prev, cur, "Search1-cap") };
    0
}

/// Core invariant-checked `Search2` (best-fit `>= 0x1000` / fallback, matches retail `+0x055AA580`).
///
/// # Safety
/// Caller holds `alloc + 0x1260`; `alloc` is a valid `sysMemSimpleAllocator*`.
unsafe fn search_best_fit_guarded(alloc: *mut u8, bucket: u32, size: usize, align: usize) -> usize {
    let bucket_idx = bucket as usize;
    if bucket_idx >= NUM_BUCKETS || align == 0 || !align.is_power_of_two() {
        return 0;
    }
    let Some((heap_base, heap_end)) = (unsafe { heap_bounds(alloc) }) else {
        return 0;
    };

    let mask_add = align - 1;
    let align_mask = align.wrapping_neg();
    let exact_plus_hdr = size.wrapping_add(BLK_HDR_BYTES);
    let mut cur = unsafe { head_slot(alloc, bucket_idx).read() };
    let mut expected_prev = 0usize;
    let mut best = 0usize;
    let mut best_avail = usize::MAX;

    for _ in 0..MAX_SCAN_STEPS {
        if cur == 0 {
            return best;
        }
        if !unsafe { is_valid_free_block(cur, heap_base, heap_end) }
            || unsafe { ((cur + BLK_PREV_OFF) as *const usize).read() } != expected_prev
        {
            unsafe { truncate_corrupted_bucket(alloc, bucket_idx, expected_prev, cur, "Search2") };
            return best;
        }
        let payload_size = (unsafe { ((cur + BLK_SIZE_OFF) as *const u32).read() } & !1u32) as usize;
        let Some(end) = cur.checked_add(BLK_HDR_BYTES).and_then(|p| p.checked_add(payload_size)) else {
            unsafe { truncate_corrupted_bucket(alloc, bucket_idx, expected_prev, cur, "Search2-overflow") };
            return best;
        };
        if end > heap_end {
            unsafe { truncate_corrupted_bucket(alloc, bucket_idx, expected_prev, cur, "Search2-bounds") };
            return best;
        }
        let aligned = cur.wrapping_add(BLK_HDR_BYTES).wrapping_add(mask_add) & align_mask;
        if end > aligned {
            let avail = end - aligned;
            if avail >= size {
                if avail == size || avail == exact_plus_hdr {
                    return cur;
                }
                if avail < best_avail {
                    best = cur;
                    best_avail = avail;
                }
            }
        }
        expected_prev = cur;
        cur = unsafe { ((cur + BLK_NEXT_OFF) as *const usize).read() };
    }
    unsafe { truncate_corrupted_bucket(alloc, bucket_idx, expected_prev, cur, "Search2-cap") };
    best
}

extern "win64" fn guarded_remove_free_list(alloc: *mut u8, node: *mut u8, bucket: u32) {
    unsafe { remove_free_list_guarded(alloc, node, bucket) };
}

extern "win64" fn guarded_insert_free_list(alloc: *mut u8, node: *mut u8, bucket: u32) {
    unsafe { insert_free_list_guarded(alloc, node, bucket) };
}

extern "win64" fn guarded_search_first_fit(alloc: *mut u8, bucket: u32, size: usize, align: usize) -> usize {
    unsafe { search_first_fit_guarded(alloc, bucket, size, align) }
}

extern "win64" fn guarded_search_best_fit(alloc: *mut u8, bucket: u32, size: usize, align: usize) -> usize {
    unsafe { search_best_fit_guarded(alloc, bucket, size, align) }
}

fn disabled() -> bool {
    std::env::var(SWITCH).is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"))
}

/// Installs the `sysMemSimpleAllocator` free-list invariant guards at all 10 retail call sites.
///
/// # Safety
/// The `1.0.2.1` title image is mapped at `base` and no title threads are executing yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if disabled() {
        tracing::info!("the engine: main-heap free-list guard disabled ({SWITCH}=0)");
        return Ok(());
    }
    for (rva, bytes, label) in REMOVE_SITES {
        unsafe { darner_loader::call_site(base + rva, &bytes, guarded_remove_free_list as *const () as usize) }
            .map_err(|why| format!("the engine: simple-alloc RemoveFreeList ({label}) at +{rva:#x}: {why}"))?;
    }
    for (rva, bytes, label) in INSERT_SITES {
        unsafe { darner_loader::call_site(base + rva, &bytes, guarded_insert_free_list as *const () as usize) }
            .map_err(|why| format!("the engine: simple-alloc InsertFreeList ({label}) at +{rva:#x}: {why}"))?;
    }
    unsafe { darner_loader::call_site(base + SEARCH1_SITE.0, &SEARCH1_SITE.1, guarded_search_first_fit as *const () as usize) }
        .map_err(|why| format!("the engine: simple-alloc Search1 at +{:#x}: {why}", SEARCH1_SITE.0))?;
    unsafe { darner_loader::call_site(base + SEARCH2_SITE.0, &SEARCH2_SITE.1, guarded_search_best_fit as *const () as usize) }
        .map_err(|why| format!("the engine: simple-alloc Search2 at +{:#x}: {why}", SEARCH2_SITE.0))?;
    tracing::info!(
        "the engine: main-heap free-list guard active (4 RemoveFreeList + 4 InsertFreeList + Search1 + Search2 call sites; {SWITCH}=0 turns it off)"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[repr(align(16))]
    struct AlignedArena([u8; 0x8000]);

    struct FakeAlloc {
        alloc: Vec<u8>,
        arena: Box<AlignedArena>,
    }

    impl FakeAlloc {
        fn new() -> Self {
            let mut alloc = vec![0u8; 0x1300];
            let mut arena = Box::new(AlignedArena([0u8; 0x8000]));
            let base = arena.0.as_mut_ptr() as usize;
            let size = arena.0.len();
            alloc[ALLOC_HEAP_BASE_OFF..ALLOC_HEAP_BASE_OFF + 8].copy_from_slice(&base.to_le_bytes());
            alloc[ALLOC_HEAP_SIZE_OFF..ALLOC_HEAP_SIZE_OFF + 8].copy_from_slice(&size.to_le_bytes());
            Self { alloc, arena }
        }

        fn alloc_ptr(&mut self) -> *mut u8 {
            self.alloc.as_mut_ptr()
        }

        fn block_addr(&self, offset: usize) -> usize {
            assert_eq!(offset & 0xF, 0);
            self.arena.0.as_ptr() as usize + offset
        }

        fn init_block(&mut self, offset: usize, payload_size: u32, used: bool) -> usize {
            let addr = self.block_addr(offset);
            let s = &mut self.arena.0[offset..offset + BLK_MIN_BYTES];
            s[BLK_MAGIC_OFF..BLK_MAGIC_OFF + 4].copy_from_slice(&(addr as u32).to_le_bytes());
            s[BLK_SIZE_OFF..BLK_SIZE_OFF + 4].copy_from_slice(&payload_size.to_le_bytes());
            s[BLK_FLAGS_HI_OFF] = if used { BLK_USED_BIT_HI } else { 0 };
            s[BLK_PREV_OFF..BLK_PREV_OFF + 8].copy_from_slice(&0usize.to_le_bytes());
            s[BLK_NEXT_OFF..BLK_NEXT_OFF + 8].copy_from_slice(&0usize.to_le_bytes());
            addr
        }

        fn read_u64(&self, addr: usize) -> usize {
            unsafe { (addr as *const usize).read() }
        }

        fn write_u64(&mut self, addr: usize, val: usize) {
            unsafe { (addr as *mut usize).write(val) };
        }

        fn head(&self, bucket: usize) -> usize {
            usize::from_le_bytes(self.alloc[ALLOC_HEADS_OFF + bucket * 8..ALLOC_HEADS_OFF + bucket * 8 + 8].try_into().unwrap())
        }

        fn tail(&self, bucket: usize) -> usize {
            usize::from_le_bytes(self.alloc[ALLOC_TAILS_OFF + bucket * 8..ALLOC_TAILS_OFF + bucket * 8 + 8].try_into().unwrap())
        }
    }

    #[test]
    fn healthy_insert_search_and_remove_preserve_exact_doubly_linked_invariants() {
        let mut f = FakeAlloc::new();
        let b = f.init_block(0x0000, 0x860, false);
        let c = f.init_block(0x1000, 0x860, false);
        let a = f.init_block(0x2000, 0x860, false);
        let bucket = 0x86u32;

        // Insert B, then C, then A -> head = A <-> C <-> B = tail.
        assert!(unsafe { insert_free_list_guarded(f.alloc_ptr(), b as *mut u8, bucket) });
        assert!(unsafe { insert_free_list_guarded(f.alloc_ptr(), c as *mut u8, bucket) });
        assert!(unsafe { insert_free_list_guarded(f.alloc_ptr(), a as *mut u8, bucket) });
        assert_eq!(f.head(0x86), a);
        assert_eq!(f.tail(0x86), b);
        assert_eq!(f.read_u64(a + BLK_PREV_OFF), 0);
        assert_eq!(f.read_u64(a + BLK_NEXT_OFF), c);
        assert_eq!(f.read_u64(c + BLK_PREV_OFF), a);
        assert_eq!(f.read_u64(c + BLK_NEXT_OFF), b);
        assert_eq!(f.read_u64(b + BLK_PREV_OFF), c);
        assert_eq!(f.read_u64(b + BLK_NEXT_OFF), 0);

        // Search1 returns first fit (`A`), Search2 returns best fit (`A` since all equal).
        assert_eq!(unsafe { search_first_fit_guarded(f.alloc_ptr(), bucket, 0x130, 0x10) }, a);
        assert_eq!(unsafe { search_best_fit_guarded(f.alloc_ptr(), bucket, 0x860, 0x10) }, a);

        // Remove middle (`C`) -> head = A <-> B = tail.
        assert!(unsafe { remove_free_list_guarded(f.alloc_ptr(), c as *mut u8, bucket) });
        assert_eq!(f.head(0x86), a);
        assert_eq!(f.tail(0x86), b);
        assert_eq!(f.read_u64(a + BLK_NEXT_OFF), b);
        assert_eq!(f.read_u64(b + BLK_PREV_OFF), a);

        // Simulate `Allocate`: marks `A` USED *before* calling `RemoveFreeList(A)`!
        unsafe { ((a + BLK_FLAGS_HI_OFF) as *mut u8).write(BLK_USED_BIT_HI) };
        assert!(unsafe { remove_free_list_guarded(f.alloc_ptr(), a as *mut u8, bucket) });
        assert_eq!(f.head(0x86), b);
        assert_eq!(f.tail(0x86), b);
        assert_eq!(f.read_u64(b + BLK_PREV_OFF), 0);
        assert_eq!(f.read_u64(b + BLK_NEXT_OFF), 0);

        // Remove last (`B`) -> empty bucket.
        assert!(unsafe { remove_free_list_guarded(f.alloc_ptr(), b as *mut u8, bucket) });
        assert_eq!(f.head(0x86), 0);
        assert_eq!(f.tail(0x86), 0);
    }

    #[test]
    fn exact_0558ffff_scenario_protects_live_map_data_contents_entities_pointer() {
        let mut f = FakeAlloc::new();
        let b = f.init_block(0x0000, 0x860, false); // mirrors 0x133886f00 (free 0x860 block)
        let c = f.init_block(0x1000, 0x860, false); // intermediate free block later coalesced
        let a = f.init_block(0x2000, 0x860, false); // mirrors 0x13356ee40 (soon to become CMapDataContents)
        let bucket = 0x86u32;

        assert!(unsafe { insert_free_list_guarded(f.alloc_ptr(), b as *mut u8, bucket) });
        assert!(unsafe { insert_free_list_guarded(f.alloc_ptr(), c as *mut u8, bucket) });
        assert!(unsafe { insert_free_list_guarded(f.alloc_ptr(), a as *mut u8, bucket) });

        // Step 1: A stray write clears `A->next` (`[A + 0x18] = 0`) while `A` is free at `head[0x86]`.
        f.write_u64(a + BLK_NEXT_OFF, 0);

        // Step 2: `Allocate(0x130)` marks `A` USED and unlinks `A`. Guard detects `cur_tail != A`
        // and cleanly resets empty bucket without crashing.
        unsafe { ((a + BLK_FLAGS_HI_OFF) as *mut u8).write(BLK_USED_BIT_HI) };
        assert!(!unsafe { remove_free_list_guarded(f.alloc_ptr(), a as *mut u8, bucket) });
        assert_eq!(f.head(0x86), 0);
        assert_eq!(f.tail(0x86), 0);

        // Step 3: `A` is now a live 0x130-byte `CMapDataContents` (`rsi = A + 0x10`), with vtable at
        // `[A + 0x10]` and valid `m_entities` array pointer at `[A + 0x18]` (`[rsi + 0x08]`).
        let fake_vtable = 0x14655_CE30usize;
        let live_entities_ptr = 0x1_3399_0000usize;
        unsafe { ((a + BLK_SIZE_OFF) as *mut u32).write(0x130) };
        f.write_u64(a + 0x10, fake_vtable);
        f.write_u64(a + 0x18, live_entities_ptr);

        // Step 4: Freeing a physical neighbor coalesces `C` (which still holds stale `C->prev = A`
        // and `C->next = B`) -> retail `RemoveFreeList(C)` would overwrite `[A + 0x18] = B` and
        // `[B + 0x10] = A`! Our guard MUST refuse to touch `A` and clear `B->prev = 0`.
        assert!(!unsafe { remove_free_list_guarded(f.alloc_ptr(), c as *mut u8, bucket) });
        assert_eq!(f.read_u64(a + 0x10), fake_vtable, "live CMapDataContents vtable must stay intact");
        assert_eq!(f.read_u64(a + 0x18), live_entities_ptr, "live CMapDataContents::m_entities must NOT be overwritten with B");
        assert_eq!(f.read_u64(b + BLK_PREV_OFF), 0, "B->prev must be cleared to 0 instead of inheriting stale A");
        assert_eq!(f.read_u64(b + BLK_NEXT_OFF), 0);
    }

    #[test]
    fn insert_guard_protects_live_object_when_bucket_head_is_corrupted() {
        let mut f = FakeAlloc::new();
        let live_obj = f.init_block(0x0000, 0x130, true);
        let live_vtable = 0x14655_CE30usize;
        f.write_u64(live_obj + 0x10, live_vtable);
        let fresh_free = f.init_block(0x1000, 0x130, false);

        // Corrupt `head[0x13]` to point to `live_obj` (USED!).
        unsafe { head_slot(f.alloc_ptr(), 0x13).write(live_obj) };
        unsafe { tail_slot(f.alloc_ptr(), 0x13).write(live_obj) };

        assert!(!unsafe { insert_free_list_guarded(f.alloc_ptr(), fresh_free as *mut u8, 0x13) });
        assert_eq!(f.read_u64(live_obj + 0x10), live_vtable, "live object vtable at +0x10 must NOT be clobbered");
        assert_eq!(f.head(0x13), fresh_free);
        assert_eq!(f.tail(0x13), fresh_free);
        assert_eq!(f.read_u64(fresh_free + BLK_NEXT_OFF), 0);
        assert_eq!(f.read_u64(fresh_free + BLK_PREV_OFF), 0);
    }

    #[test]
    fn search_guards_truncate_corrupted_used_or_cyclic_links_and_respect_best_fit() {
        let mut f = FakeAlloc::new();
        let big = f.init_block(0x0000, 0x1800, false);
        let exact = f.init_block(0x2000, 0x1000, false);
        let used_corrupt = f.init_block(0x4000, 0x1000, true);
        let bucket = 0x10Cu32;

        // Build `head -> big -> used_corrupt` (where `used_corrupt` is USED and has `prev = big`).
        assert!(unsafe { insert_free_list_guarded(f.alloc_ptr(), big as *mut u8, bucket) });
        f.write_u64(big + BLK_NEXT_OFF, used_corrupt);
        f.write_u64(used_corrupt + BLK_PREV_OFF, big);

        // Search2 visits `big` (usable), then encounters `used_corrupt` -> truncates at `big` and returns `big`.
        assert_eq!(unsafe { search_best_fit_guarded(f.alloc_ptr(), bucket, 0x1000, 0x10) }, big);
        assert_eq!(f.read_u64(big + BLK_NEXT_OFF), 0, "corrupted next pointer must be truncated");
        assert_eq!(f.tail(bucket as usize), big);

        // Search1 on a 2-node cyclic chain (`exact -> exact`) must terminate cleanly and empty the bucket.
        assert!(unsafe { insert_free_list_guarded(f.alloc_ptr(), exact as *mut u8, 0x40) });
        f.write_u64(exact + BLK_NEXT_OFF, exact);
        // Request larger than `exact` (`0x2000 > 0x1000`) so Search1 follows `exact->next` into the cycle.
        assert_eq!(unsafe { search_first_fit_guarded(f.alloc_ptr(), 0x40, 0x2000, 0x10) }, 0);
        assert_eq!(f.read_u64(exact + BLK_NEXT_OFF), 0, "cyclic back-edge must be severed");
    }

    #[test]
    fn retail_pe_simple_alloc_sites_and_crash_loop_match_live_binary() {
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

        // 1. Verify all 4 RemoveFreeList (`0x055AA4C0`) call sites.
        for (rva, expected, label) in REMOVE_SITES {
            let off = rva_to_off(rva);
            assert_eq!(&bytes[off..off + 5], &expected, "RemoveFreeList ({label}) +{rva:#x}");
            let rel = i32::from_le_bytes(expected[1..5].try_into().unwrap()) as isize;
            assert_eq!((rva as isize + 5 + rel) as usize, 0x055A_A4C0);
        }

        // 2. Verify all 4 InsertFreeList (`0x055AA500`) call sites.
        for (rva, expected, label) in INSERT_SITES {
            let off = rva_to_off(rva);
            assert_eq!(&bytes[off..off + 5], &expected, "InsertFreeList ({label}) +{rva:#x}");
            let rel = i32::from_le_bytes(expected[1..5].try_into().unwrap()) as isize;
            assert_eq!((rva as isize + 5 + rel) as usize, 0x055A_A500);
        }

        // 3. Verify Search1 (`0x055AA530`) & Search2 (`0x055AA580`) sole call sites.
        let s1_off = rva_to_off(SEARCH1_SITE.0);
        assert_eq!(&bytes[s1_off..s1_off + 5], &SEARCH1_SITE.1);
        assert_eq!(
            (SEARCH1_SITE.0 as isize + 5 + i32::from_le_bytes(SEARCH1_SITE.1[1..5].try_into().unwrap()) as isize) as usize,
            0x055A_A530
        );
        let s2_off = rva_to_off(SEARCH2_SITE.0);
        assert_eq!(&bytes[s2_off..s2_off + 5], &SEARCH2_SITE.1);
        assert_eq!(
            (SEARCH2_SITE.0 as isize + 5 + i32::from_le_bytes(SEARCH2_SITE.1[1..5].try_into().unwrap()) as isize) as usize,
            0x055A_A580
        );

        // 4. Verify `sysMemSimpleAllocator` struct offsets (`+0x20` heap_base, `+0x1230` heap_size,
        //    `+0x0F` USED bit `0x04`, `+0x30` heads, `+0x930` tails).
        let free_bounds = rva_to_off(0x0001_8831);
        assert_eq!(
            &bytes[free_bounds..free_bounds + 11],
            &[0x48, 0x8B, 0x4F, 0x20, 0x48, 0x8B, 0x97, 0x30, 0x12, 0x00, 0x00],
            "Free heap_base (+0x20) / heap_size (+0x1230) loads"
        );
        let free_used = rva_to_off(0x0001_884B);
        assert_eq!(&bytes[free_used..free_used + 4], &[0xF6, 0x40, 0x0F, 0x04], "Free USED bit test byte [rax+0xf], 4");
        let remove_body = rva_to_off(0x055A_A4C0);
        assert_eq!(
            &bytes[remove_body..remove_body + 31],
            &[
                0x48, 0x8B, 0x42, 0x10, 0x4C, 0x8B, 0x4A, 0x18, 0x4C, 0x8D, 0x50, 0x18, 0x48, 0x85, 0xC0, 0x44,
                0x89, 0xC0, 0x4C, 0x8D, 0x44, 0xC1, 0x30, 0x48, 0x8D, 0x84, 0xC1, 0x30, 0x09, 0x00, 0x00,
            ],
            "RemoveFreeList +0x10/+0x18/+0x30/+0x930 offsets"
        );

        // 5. Verify `0x0558FFFF` crash site (`cmp byte ptr [r14 + 0x30], 4`) inside `0x0558FF20`.
        let crash_loop = rva_to_off(0x0558_FFF6);
        assert_eq!(
            &bytes[crash_loop..crash_loop + 14],
            &[0x4F, 0x8B, 0x34, 0xE7, 0x4D, 0x85, 0xF6, 0x74, 0x07, 0x41, 0x80, 0x7E, 0x30, 0x04],
            "CMapDataContents::Destroy 0x0558FFFF entity loop"
        );
    }
}
