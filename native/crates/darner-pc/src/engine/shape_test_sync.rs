//! Eliminates async physics shape-test use-after-free writes (`phShapeTest::ResetResults` at
//! `+0x05487A00`) that overwrite the first 48 bytes (`[0, 0, 0, 0, 0xffffffff00000000, 0xffff]`)
//! of live or freed `sysMemSimpleAllocator` main-heap blocks (`+0x3BF4`, `+0x269E7F9`, `+0x4E89BFB`,
//! `+0x0558FFFF`, `+0x007CB758`, retail build `1.0.2.1`).
//!
//! **What goes wrong.** Retail `CShapeTestManager` (`*(base + 0x07ED0450)`, aliased at
//! `*(base + 0x07ED0448)`) maintains a 300-entry direct active-handle pointer table at
//! `[mgr + 0x730..0x1090]` and a 300-entry pending ring buffer at `[mgr + 0x1090]` (`head` at
//! `+0x19F4`, `count` at `+0x19F8`, mutex at `+0x710`). Each `CShapeTest` holds one or more
//! `phShapeTest` descriptors pointing to a `phIntersection[]` buffer `m_pResults` (`[sub + 0x00]`,
//! `m_nMaxResults` at `[sub + 0x18]`) and back to the owning `CShapeTestResults` (`[sub + 0x10]`).
//!
//! Five defects in retail `1.0.2.1` allow a `phShapeTest` to retain a dangling `m_pResults`
//! pointer across `Free(m_pResults)`:
//! 1. **Re-submission handle clobber (`0x053346F0` -> `0x053347A0`):** `CShapeTest::Start` blindly
//!    overwrites `R->m_asyncHandle` (`[R + 0x18]`) without cancelling any previously queued
//!    `CShapeTest` sharing `R` or `R->m_pResults`.
//! 2. **Non-exhaustive handle-only cancel (`0x04E510E0` `~CShapeTestResults`):** Reads
//!    `R->m_asyncHandle` unlocked before calling `ReleaseAsyncHandle(handle)`, missing orphaned
//!    tests whose handle was clobbered or reset to `-1`.
//! 3. **12 Inlined `~CShapeTestResults` / `Reset()` free sites (`+0x024EE781`..`+0x041B96BB`):**
//!    MSVC inlined `ReleaseAsyncHandle(0x04E71130) -> push_alloc(0x04EC6720) -> Free(0x04D9C130)`
//!    directly at 12 call sites (including 7 in vehicle/camera/ped physics `0x041B12AC..0x041B96BB`),
//!    completely bypassing `0x04E510E0` (`~CShapeTestResults`).
//! 4. **Ring-window vs active slot table gap (`mgr + 0x0730..0x1090`):** Scanning only the pending
//!    ring window `[mgr + 0x1090]` (`head`/`count`) can miss a `CShapeTest` still live/in-flight in
//!    the 300-entry active handle slot table `[mgr + 0x730..0x1090]`.
//! 5. **Non-owning cancel double/invalid free (`0x04E71140` -> `0x00051AA0` -> `0x04F67AAC`):**
//!    Cancelling a `CShapeTestResults` with `m_bResultsAllocated == 0` clears
//!    `phShapeTest->m_pResultsHolder`, causing `CShapeTest::Cleanup` (`0x04F67A50`) to pass the
//!    non-heap `m_pResults` pointer to `operator delete` (`0x04D9C130`).
//!
//! **What this does.**
//! 1. Hooks `EnqueueAsync` (`0x053346F0`) to detach any already-active `CShapeTest` sharing any
//!    `CShapeTestResults*` or `m_pResults` buffer (covering all up to `MAX_SUBTESTS = 256` batch
//!    subtests) under retail's exact lock order (`mgr + 0x710` -> `test + 0x10`).
//! 2. Hooks `~CShapeTestResults` (`0x04E510E0`) AND all **12** inlined `CShapeTestResults`
//!    `Free(m_pResults)` call sites (`+0x024EE781`..`+0x041B96BB`) to exhaustively scan BOTH the
//!    full 300-entry active handle table `[mgr + 0x730..0x1090]` AND the pending ring `[mgr + 0x1090]`
//!    (across both `0x07ED0450` and `0x07ED0448`) and wait for / detach every matching `CShapeTest`
//!    before `Free(m_pResults)` runs.
//! 3. Hooks `ReleaseAsyncHandle` (`0x04E71140`) to clear `sub->m_pResults` / `sub->m_nMaxResults`
//!    when `R->m_bResultsAllocated == 0`.
//! 4. Detours `phShapeTest::ResetResults` (`0x05487A00`) as a second line of defense: whenever
//!    `sub->m_pResults` points inside the live main-heap `sysMemSimpleAllocator` (`*(0x0AAD45B8)`,
//!    vtable `0x06187FE0`) and matches a `FREE` block header, a shifted `FREE` header, a split/smaller
//!    `USED` block (`payload < max_results * 64`), or a reallocated live C++ object (first qword is
//!    a retail `.rdata` vtable pointer in `[base + 0x05F41000 .. base + 0x067E1C0C)`, impossible for
//!    a `phIntersection` `Vec3V` position), blocks the 48-byte write and zeroes `sub->m_pResults` /
//!    `sub->m_nMaxResults` so subsequent hit writes are also neutralized. Stack and inline/embedded
//!    `phIntersection` structs pass untouched with zero false positives.
//!
//! `DARNER_SHAPE_TEST_SYNC=0` disables all hooks in this module.
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

const SWITCH: &str = "DARNER_SHAPE_TEST_SYNC";

/// `g_ShapeTestMgr` singleton pointer globals (`*(base + 0x07ED0450)` & alias `*(base + 0x07ED0448)`).
const MGR_GLOBAL_RVA: usize = 0x07ED_0450;
const MGR_ALIAS_GLOBAL_RVA: usize = 0x07ED_0448;
/// Main-heap `sysMemSimpleAllocator*` global (`0x04FC99C0(0, 0)` returns `*(base + 0x0AAD45B8)`).
const MAIN_ALLOC_GLOBAL_RVA: usize = 0x0AAD_45B8;
/// `sysMemSimpleAllocator` vtable RVA (verified at `0x01D14185`).
const SIMPLE_ALLOC_VTABLE_RVA: usize = 0x0618_7FE0;
/// Retail `1.0.2.1` `.rdata` virtual range (where all C++ vtables such as `CMapDataContents`
/// `0x0655CE30` reside; upper u32 `0x00007FF7` is subnormal `~4.6e-41` so valid `phIntersection`
/// `Vec3V` floats can never collide with it).
const RDATA_START_RVA: usize = 0x05F4_1000;
const RDATA_END_RVA: usize = 0x067E_1C0C;

/// `sysMemSimpleAllocator` & block header offsets (verified in `simple_alloc_guard.rs`).
const ALLOC_HEAP_BASE_OFF: usize = 0x0020;
const ALLOC_HEAP_SIZE_OFF: usize = 0x1230;
const BLK_HDR_BYTES: usize = 0x10;
const BLK_MIN_BYTES: usize = 0x20;
const BLK_MAGIC_OFF: usize = 0x00;
const BLK_SIZE_OFF: usize = 0x04;
const BLK_FLAGS_HI_OFF: usize = 0x0F;
const BLK_USED_BIT_HI: u8 = 0x04;
const PH_INTERSECTION_STRIDE: usize = 0x40;

/// `rage::sysCriticalSectionToken::Lock` (`rcx = token`).
const CS_LOCK_RVA: usize = 0x0000_4B40;
/// `rage::sysCriticalSectionToken::Unlock` (`rcx = token`).
const CS_UNLOCK_RVA: usize = 0x04D9_DAB0;
/// Returns batch descriptor (`+0xC0 = subtests_base`, `+0xC8 = stride`) for `test + 0x30`.
const BATCH_DESC_RVA: usize = 0x04FE_BB80;
/// Retail `operator delete` (`0x04D9C130` -> `0x00003AB0`).
const FREE_RVA: usize = 0x04D9_C130;

/// `0x053346F0`: `CShapeTestManager::EnqueueAsync(mgr, test) -> i32`.
/// Prologue: `push rsi; push rdi; push rbx; sub rsp, 20h` (7 bytes, zero RIP-relative).
const ENQUEUE_RVA: usize = 0x0533_46F0;
const ENQUEUE_ENTRY: [u8; 7] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20];

/// `0x04E510E0`: `CShapeTestResults::~CShapeTestResults(results)`.
/// Prologue: `push rsi; sub rsp, 20h; mov rsi, rcx` (8 bytes, zero RIP-relative).
const DTOR_RVA: usize = 0x04E5_10E0;
const DTOR_ENTRY: [u8; 8] = [0x56, 0x48, 0x83, 0xEC, 0x20, 0x48, 0x89, 0xCE];

/// `0x04E71140`: `CShapeTestManager::ReleaseAsyncHandle(mgr, handle)`.
/// Prologue: `push r15; push r14; push rsi; push rdi; push rbp; push rbx; sub rsp, 28h` (12 bytes).
const RELEASE_RVA: usize = 0x04E7_1140;
const RELEASE_ENTRY: [u8; 12] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x28];

/// `0x05487A00`: `phShapeTest::ResetResults(subtest)`.
/// First instruction: `mov dword ptr [rcx + 0x1a], 0xffff0000` (7 bytes, zero RIP-relative).
const RESET_RESULTS_RVA: usize = 0x0548_7A00;
const RESET_RESULTS_ENTRY: [u8; 7] = [0xC7, 0x41, 0x1A, 0x00, 0x00, 0xFF, 0xFF];

/// All 12 inlined `~CShapeTestResults` / `Reset()` `call 0x04D9C130` (`Free(m_pResults)`) sites
/// in retail `1.0.2.1` that bypass `0x04E510E0` (`~CShapeTestResults`).
const INLINED_FREE_SITES: [(usize, [u8; 5]); 12] = [
    (0x024E_E781, [0xE8, 0xAA, 0xD9, 0x8A, 0x02]),
    (0x02D9_0728, [0xE8, 0x03, 0xBA, 0x00, 0x02]),
    (0x037F_3547, [0xE8, 0xE4, 0x8B, 0x5A, 0x01]),
    (0x03A3_A390, [0xE8, 0x9B, 0x1D, 0x36, 0x01]),
    (0x03CC_44F7, [0xE8, 0x34, 0x7C, 0x0D, 0x01]),
    (0x041B_12AC, [0xE8, 0x7F, 0xAE, 0xBE, 0x00]),
    (0x041B_1779, [0xE8, 0xB2, 0xA9, 0xBE, 0x00]),
    (0x041B_647E, [0xE8, 0xAD, 0x5C, 0xBE, 0x00]),
    (0x041B_728B, [0xE8, 0xA0, 0x4E, 0xBE, 0x00]),
    (0x041B_8291, [0xE8, 0x9A, 0x3E, 0xBE, 0x00]),
    (0x041B_8C8D, [0xE8, 0x9E, 0x34, 0xBE, 0x00]),
    (0x041B_96BB, [0xE8, 0x70, 0x2A, 0xBE, 0x00]),
];

/// `CShapeTestManager` field offsets (retail `1.0.2.1`).
const MGR_LOCK_OFF: usize = 0x0710;
const MGR_SLOTS_OFF: usize = 0x0730;
const MGR_RING_OFF: usize = 0x1090;
const MGR_HEAD_OFF: usize = 0x19F4;
const MGR_COUNT_OFF: usize = 0x19F8;
const RING_CAP: usize = 0x12C; // 300 entries

/// `CShapeTest` field offsets.
const TEST_HANDLE_OFF: usize = 0x08;
const TEST_STATUS_OFF: usize = 0x0C;
const TEST_LOCK_OFF: usize = 0x10;
const TEST_DESC_OFF: usize = 0x30;
const TEST_NUM_SUBS_OFF: usize = 0x0640;
const TEST_IS_BATCH_OFF: usize = 0x0646;
const TEST_STATUS_CANCELLED: i32 = 3;

/// `phShapeTest` subtest field offsets.
const SUB_RESULTS_PTR_OFF: usize = 0x00;
const SUB_HOLDER_PTR_OFF: usize = 0x10;
const SUB_MAX_RESULTS_OFF: usize = 0x18;
const SUB_RESET_STATE_OFF: usize = 0x1A;

/// `CShapeTestResults` field offsets.
const RES_BUF_OFF: usize = 0x00;
const RES_HANDLE_OFF: usize = 0x18;
const RES_ALLOCATED_OFF: usize = 0x24;

/// Batch descriptor field offsets (returned by `0x04FEBB80`).
const BATCH_BASE_OFF: usize = 0xC0;
const BATCH_STRIDE_OFF: usize = 0xC8;

/// Defensive cap on subtests iterated in one batch test.
const MAX_SUBTESTS: usize = 256;

static BASE: AtomicUsize = AtomicUsize::new(0);
static ORIG_ENQUEUE: AtomicUsize = AtomicUsize::new(0);
static ORIG_DTOR: AtomicUsize = AtomicUsize::new(0);
static ORIG_RELEASE: AtomicUsize = AtomicUsize::new(0);
static ORIG_RESET_RESULTS: AtomicUsize = AtomicUsize::new(0);

static DETACHED_ON_ENQUEUE: AtomicU64 = AtomicU64::new(0);
static DETACHED_ON_DTOR: AtomicU64 = AtomicU64::new(0);
static DETACHED_ON_INLINED_FREE: AtomicU64 = AtomicU64::new(0);
static GUARDED_NON_OWNING: AtomicU64 = AtomicU64::new(0);
static BLOCKED_RESET_UAFS: AtomicU64 = AtomicU64::new(0);

#[inline]
fn is_canonical_user_ptr(ptr: usize) -> bool {
    ptr >= 0x1_0000 && (ptr >> 47) == 0
}

#[inline]
fn ring_slot(head: i32, step_1_based: usize) -> usize {
    // Matches retail `0x04E71170..0x04E7119A`: `(head + ebp) % 300` for `ebp = 1..=count`.
    let raw = i64::from(head).wrapping_add(step_1_based as i64);
    raw.rem_euclid(RING_CAP as i64) as usize
}

/// Abstracts lock/unlock and batch-descriptor resolution so the exact core logic is shared
/// between the live retail hooks and deterministic unit tests.
trait RuntimeOps {
    /// # Safety
    /// `token` must point to a valid `sysCriticalSectionToken`.
    unsafe fn lock(&self, token: *mut u8);
    /// # Safety
    /// `token` must be locked by the calling thread via [`Self::lock`].
    unsafe fn unlock(&self, token: *mut u8);
    /// # Safety
    /// `desc` must be `test + TEST_DESC_OFF` for a batch `CShapeTest` (`is_batch == 1`).
    unsafe fn batch_desc(&self, desc: *mut u8) -> *const u8;
}

struct RetailOps(usize);

impl RuntimeOps for RetailOps {
    #[inline]
    unsafe fn lock(&self, token: *mut u8) {
        let f: extern "win64" fn(*mut u8) = unsafe { std::mem::transmute(self.0 + CS_LOCK_RVA) };
        f(token);
    }

    #[inline]
    unsafe fn unlock(&self, token: *mut u8) {
        let f: extern "win64" fn(*mut u8) = unsafe { std::mem::transmute(self.0 + CS_UNLOCK_RVA) };
        f(token);
    }

    #[inline]
    unsafe fn batch_desc(&self, desc: *mut u8) -> *const u8 {
        let f: extern "win64" fn(*mut u8) -> *const u8 = unsafe { std::mem::transmute(self.0 + BATCH_DESC_RVA) };
        f(desc)
    }
}

struct CsGuard<'a, O: RuntimeOps> {
    ops: &'a O,
    token: *mut u8,
}

impl<'a, O: RuntimeOps> CsGuard<'a, O> {
    /// # Safety
    /// `token` must point to a valid `sysCriticalSectionToken`.
    unsafe fn enter(ops: &'a O, token: *mut u8) -> Self {
        unsafe { ops.lock(token) };
        Self { ops, token }
    }
}

impl<O: RuntimeOps> Drop for CsGuard<'_, O> {
    fn drop(&mut self) {
        unsafe { self.ops.unlock(self.token) };
    }
}

/// Visits every `phShapeTest*` subtest owned by `test`.
///
/// # Safety
/// `test` must be a valid `CShapeTest*`.
unsafe fn for_each_subtest<O: RuntimeOps>(ops: &O, test: *mut u8, mut visit: impl FnMut(*mut u8)) {
    if !is_canonical_user_ptr(test as usize) {
        return;
    }
    let count = unsafe { (test.add(TEST_NUM_SUBS_OFF) as *const u32).read_volatile() } as usize;
    if count == 0 {
        return;
    }
    let capped = count.min(MAX_SUBTESTS);
    let is_batch = unsafe { test.add(TEST_IS_BATCH_OFF).read_volatile() } == 1;
    if is_batch {
        let desc = unsafe { ops.batch_desc(test.add(TEST_DESC_OFF)) };
        if !is_canonical_user_ptr(desc as usize) {
            return;
        }
        let base = unsafe { (desc.add(BATCH_BASE_OFF) as *const usize).read_volatile() };
        let stride = unsafe { (desc.add(BATCH_STRIDE_OFF) as *const u32).read_volatile() } as usize;
        if !is_canonical_user_ptr(base) || stride == 0 {
            return;
        }
        for i in 0..capped {
            let Some(sub) = i.checked_mul(stride).and_then(|off| base.checked_add(off)) else { break };
            if is_canonical_user_ptr(sub) {
                visit(sub as *mut u8);
            }
        }
    } else {
        let sub = unsafe { (test.add(TEST_DESC_OFF) as *const usize).read_volatile() };
        if is_canonical_user_ptr(sub) {
            visit(sub as *mut u8);
        }
    }
}

/// Visits every active `CShapeTest*` in `mgr`: BOTH the full 300-entry active handle slot table
/// `[mgr + 0x730..0x1090]` (catching any test live/in-flight even outside the ring window) AND the
/// pending ring buffer `[mgr + 0x1090]` (`head`/`count`).
///
/// # Safety
/// Caller must hold `mgr + MGR_LOCK_OFF` and `mgr` must be a valid `CShapeTestManager*`.
unsafe fn for_each_active_test(mgr: *mut u8, mut visit: impl FnMut(*mut u8)) {
    // 1. Scan all 300 direct handle slots (`[mgr + 0x730 + i * 8]`).
    let mut visited = [0usize; RING_CAP];
    let mut n_visited = 0usize;
    for i in 0..RING_CAP {
        let test = unsafe { (mgr.add(MGR_SLOTS_OFF + i * 8) as *const usize).read_volatile() };
        if is_canonical_user_ptr(test) {
            visited[n_visited] = test;
            n_visited += 1;
            visit(test as *mut u8);
        }
    }
    // 2. Also scan the pending ring (`[mgr + 0x1090]`) for any entry not already visited above.
    let count = unsafe { (mgr.add(MGR_COUNT_OFF) as *const i32).read_volatile() };
    if count <= 0 {
        return;
    }
    let n = (count as usize).min(RING_CAP);
    let head = unsafe { (mgr.add(MGR_HEAD_OFF) as *const i32).read_volatile() };
    for step in 1..=n {
        let idx = ring_slot(head, step);
        let slot_ptr = unsafe { (mgr.add(MGR_RING_OFF + idx * 8) as *const usize).read_volatile() };
        if !is_canonical_user_ptr(slot_ptr) {
            continue;
        }
        let test = unsafe { (slot_ptr as *const usize).read_volatile() };
        if is_canonical_user_ptr(test) && !visited[..n_visited].contains(&test) {
            visit(test as *mut u8);
        }
    }
}

/// Detaches any active `CShapeTest` in `mgr` whose subtest(s) match `(target_holder, target_buf)`.
///
/// When a match is found:
/// 1. Acquires `test + TEST_LOCK_OFF` (waiting for any physics worker currently inside `Execute()`).
/// 2. Marks `test->m_status = 3` (`CANCELLED`) so unstarted workers skip execution.
/// 3. Clears `sub->m_pResults = NULL`, `sub->m_nMaxResults = 0`, and `sub->m_pResultsHolder = NULL`
///    so neither `0x05487A00` nor `CShapeTest::Cleanup` (`0x04F67AAC`) can touch or free `target_buf`.
///
/// Returns how many active `CShapeTest` objects were detached.
///
/// # Safety
/// `mgr` must be a valid `CShapeTestManager*`.
unsafe fn detach_matching<O: RuntimeOps>(
    ops: &O,
    mgr: *mut u8,
    skip_test: usize,
    target_holder: usize,
    target_buf: usize,
) -> usize {
    if !is_canonical_user_ptr(mgr as usize) || (target_holder == 0 && target_buf == 0) {
        return 0;
    }
    let _mgr_guard = unsafe { CsGuard::enter(ops, mgr.add(MGR_LOCK_OFF)) };
    let mut detached = 0usize;
    unsafe {
        for_each_active_test(mgr, |test| {
            if test as usize == skip_test {
                return;
            }
            // Fast unlocked peek: only acquire `test + TEST_LOCK_OFF` when a subtest actually matches.
            let mut may_match = false;
            for_each_subtest(ops, test, |sub| {
                let buf = (sub.add(SUB_RESULTS_PTR_OFF) as *const usize).read_volatile();
                let holder = (sub.add(SUB_HOLDER_PTR_OFF) as *const usize).read_volatile();
                if (target_holder != 0 && holder == target_holder) || (target_buf != 0 && buf == target_buf) {
                    may_match = true;
                }
            });
            if !may_match {
                return;
            }
            let _test_guard = CsGuard::enter(ops, test.add(TEST_LOCK_OFF));
            let mut matched = false;
            for_each_subtest(ops, test, |sub| {
                let buf = (sub.add(SUB_RESULTS_PTR_OFF) as *const usize).read_volatile();
                let holder = (sub.add(SUB_HOLDER_PTR_OFF) as *const usize).read_volatile();
                if (target_holder != 0 && holder == target_holder) || (target_buf != 0 && buf == target_buf) {
                    matched = true;
                    (sub.add(SUB_RESULTS_PTR_OFF) as *mut usize).write_volatile(0);
                    (sub.add(SUB_MAX_RESULTS_OFF) as *mut u16).write_volatile(0);
                    (sub.add(SUB_HOLDER_PTR_OFF) as *mut usize).write_volatile(0);
                }
            });
            if matched {
                (test.add(TEST_STATUS_OFF) as *mut i32).write_volatile(TEST_STATUS_CANCELLED);
                detached += 1;
            }
        });
    }
    detached
}

/// Before enqueuing `new_test`, detaches any existing active `CShapeTest` sharing any
/// `CShapeTestResults*` holder or `m_pResults` buffer with `new_test` (handles all up to
/// [`MAX_SUBTESTS`] batch subtests in 32-entry chunks with zero heap allocation).
///
/// # Safety
/// `mgr` and `new_test` must be valid pointers as passed to `0x053346F0`.
unsafe fn detach_duplicates_for_enqueue<O: RuntimeOps>(ops: &O, mgr: *mut u8, new_test: *mut u8) -> usize {
    if !is_canonical_user_ptr(mgr as usize) || !is_canonical_user_ptr(new_test as usize) {
        return 0;
    }
    let mut pairs = [(0usize, 0usize); 32];
    let mut pair_count = 0usize;
    let mut total = 0usize;
    unsafe {
        for_each_subtest(ops, new_test, |sub| {
            let buf = (sub.add(SUB_RESULTS_PTR_OFF) as *const usize).read_volatile();
            let holder = (sub.add(SUB_HOLDER_PTR_OFF) as *const usize).read_volatile();
            if holder == 0 && buf == 0 {
                return;
            }
            pairs[pair_count] = (holder, buf);
            pair_count += 1;
            if pair_count == pairs.len() {
                for &(h, b) in &pairs {
                    total += detach_matching(ops, mgr, new_test as usize, h, b);
                }
                pair_count = 0;
            }
        });
    }
    for &(holder, buf) in &pairs[..pair_count] {
        total += unsafe { detach_matching(ops, mgr, new_test as usize, holder, buf) };
    }
    total
}

/// Before `ReleaseAsyncHandle(mgr, handle)` runs stock `Cancel()` (which nulls `sub->m_pResultsHolder`
/// and causes `CShapeTest::Cleanup` at `0x04F67AAC` to call `Free(sub->m_pResults)`), checks if any
/// matched subtest's holder has `m_bResultsAllocated == 0` (non-owning / inline buffer). If so,
/// zeroes `sub->m_pResults` and `sub->m_nMaxResults` under `mgr + 0x710` -> `test + 0x10` so
/// `Cleanup` never passes a non-heap pointer to `operator delete`.
///
/// # Safety
/// `mgr` must be a valid `CShapeTestManager*`.
unsafe fn guard_non_owning_on_release<O: RuntimeOps>(ops: &O, mgr: *mut u8, handle: i32) -> usize {
    if !is_canonical_user_ptr(mgr as usize) || handle == -1 {
        return 0;
    }
    let _mgr_guard = unsafe { CsGuard::enter(ops, mgr.add(MGR_LOCK_OFF)) };
    let mut guarded = 0usize;
    unsafe {
        for_each_active_test(mgr, |test| {
            if (test.add(TEST_HANDLE_OFF) as *const i32).read_volatile() != handle {
                return;
            }
            let _test_guard = CsGuard::enter(ops, test.add(TEST_LOCK_OFF));
            for_each_subtest(ops, test, |sub| {
                let holder = (sub.add(SUB_HOLDER_PTR_OFF) as *const usize).read_volatile();
                if is_canonical_user_ptr(holder) {
                    let allocated = (holder as *const u8).add(RES_ALLOCATED_OFF).read_volatile();
                    if allocated == 0 {
                        (sub.add(SUB_RESULTS_PTR_OFF) as *mut usize).write_volatile(0);
                        (sub.add(SUB_MAX_RESULTS_OFF) as *mut u16).write_volatile(0);
                        guarded += 1;
                    }
                }
            });
        });
    }
    guarded
}

/// Checks whether a `phShapeTest::ResetResults` write to `(ptr, max_res)` targets a freed,
/// shifted, undersized-reallocated, or live-C++-vtable-bearing `sysMemSimpleAllocator` main-heap
/// block. Returns `Some(reason)` when the target is provably a UAF and must NOT be written, or
/// `None` when the target is safe (live heap `m_pResults`, stack buffer, or inline/embedded
/// `phIntersection` member).
///
/// # Safety
/// `[heap_base, heap_end)` must be readable memory belonging to the main `sysMemSimpleAllocator`.
unsafe fn detect_reset_results_uaf(
    ptr: usize,
    max_res: usize,
    heap_base: usize,
    heap_end: usize,
    rdata_start: usize,
    rdata_end: usize,
) -> Option<&'static str> {
    if ptr == 0 || max_res == 0 || heap_base == 0 || heap_end <= heap_base {
        return None;
    }
    if ptr < heap_base || ptr >= heap_end {
        // Stack, static, or non-main-heap buffer: always untouched.
        return None;
    }
    if (ptr & 7) != 0 || ((ptr - heap_base) & 0xF) != 0 {
        // Embedded/unaligned member inside another object: not a standalone SimpleAlloc payload.
        return None;
    }

    // Check 1: Is `ptr - 0x10` a `sysMemSimpleAllocator` block header (exact payload start)?
    if let Some(hdr) = ptr.checked_sub(BLK_HDR_BYTES) {
        if hdr >= heap_base {
            let magic = unsafe { ((hdr + BLK_MAGIC_OFF) as *const u32).read_volatile() };
            if magic == (hdr as u32) {
                let flags_hi = unsafe { ((hdr + BLK_FLAGS_HI_OFF) as *const u8).read_volatile() };
                if (flags_hi & BLK_USED_BIT_HI) == 0 {
                    return Some("freed-block");
                }
                let payload_size = (unsafe { ((hdr + BLK_SIZE_OFF) as *const u32).read_volatile() } & !1u32) as usize;
                let needed = max_res.saturating_mul(PH_INTERSECTION_STRIDE);
                if payload_size < needed {
                    return Some("undersized-reallocated-block");
                }
                if ptr + 8 <= heap_end && rdata_start < rdata_end {
                    let first_qword = unsafe { (ptr as *const usize).read_volatile() };
                    if first_qword >= rdata_start && first_qword < rdata_end {
                        return Some("reallocated-cpp-vtable");
                    }
                }
            }
        }
    }

    // Check 2: Did a coalesced/shifted `FREE` block header appear right at `ptr` itself?
    if ptr.checked_add(BLK_MIN_BYTES).is_some_and(|end| end <= heap_end) {
        let self_magic = unsafe { ((ptr + BLK_MAGIC_OFF) as *const u32).read_volatile() };
        if self_magic == (ptr as u32) {
            let self_flags_hi = unsafe { ((ptr + BLK_FLAGS_HI_OFF) as *const u8).read_volatile() };
            if (self_flags_hi & BLK_USED_BIT_HI) == 0 {
                return Some("shifted-free-header");
            }
        }
    }

    None
}

#[inline]
unsafe fn main_simple_alloc_bounds(base: usize) -> Option<(usize, usize)> {
    let alloc = unsafe { ((base + MAIN_ALLOC_GLOBAL_RVA) as *const usize).read_volatile() };
    if !is_canonical_user_ptr(alloc) {
        return None;
    }
    let vtable = unsafe { (alloc as *const usize).read_volatile() };
    if vtable != base + SIMPLE_ALLOC_VTABLE_RVA {
        return None;
    }
    let heap_base = unsafe { ((alloc + ALLOC_HEAP_BASE_OFF) as *const usize).read_volatile() };
    let heap_size = unsafe { ((alloc + ALLOC_HEAP_SIZE_OFF) as *const usize).read_volatile() };
    if heap_base == 0 || heap_size < BLK_MIN_BYTES {
        return None;
    }
    Some((heap_base, heap_base.checked_add(heap_size)?))
}

#[inline]
unsafe fn detach_across_all_managers(base: usize, target_holder: usize, target_buf: usize) -> usize {
    let ops = RetailOps(base);
    let mgr1 = unsafe { ((base + MGR_GLOBAL_RVA) as *const usize).read_volatile() as *mut u8 };
    let mgr2 = unsafe { ((base + MGR_ALIAS_GLOBAL_RVA) as *const usize).read_volatile() as *mut u8 };
    let mut detached = 0usize;
    if is_canonical_user_ptr(mgr1 as usize) {
        detached += unsafe { detach_matching(&ops, mgr1, 0, target_holder, target_buf) };
    }
    if is_canonical_user_ptr(mgr2 as usize) && mgr2 != mgr1 {
        detached += unsafe { detach_matching(&ops, mgr2, 0, target_holder, target_buf) };
    }
    detached
}

extern "win64" fn enqueue_hook(mgr: *mut u8, new_test: *mut u8) -> i32 {
    let base = BASE.load(Ordering::Acquire);
    if base != 0 {
        let ops = RetailOps(base);
        let detached = unsafe { detach_duplicates_for_enqueue(&ops, mgr, new_test) };
        if detached > 0 {
            let n = DETACHED_ON_ENQUEUE.fetch_add(detached as u64, Ordering::Relaxed) + detached as u64;
            if n <= 8 || n.is_power_of_two() {
                tracing::warn!(
                    count = n,
                    detached,
                    new_test = format_args!("{:p}", new_test),
                    "[solstice] detached duplicate/orphaned async shape test before enqueue (preventing phIntersection UAF)"
                );
            }
        }
    }
    let orig: extern "win64" fn(*mut u8, *mut u8) -> i32 = unsafe { std::mem::transmute(ORIG_ENQUEUE.load(Ordering::Acquire)) };
    orig(mgr, new_test)
}

extern "win64" fn dtor_hook(results: *mut u8) {
    let base = BASE.load(Ordering::Acquire);
    if base != 0 && is_canonical_user_ptr(results as usize) {
        let buf = unsafe { (results.add(RES_BUF_OFF) as *const usize).read_volatile() };
        let detached = unsafe { detach_across_all_managers(base, results as usize, buf) };
        if detached > 0 {
            // `results` is now fully detached from every active test; clear `m_asyncHandle` so
            // stock `~CShapeTestResults` skips redundant cancellation and frees `buf` once if owned.
            unsafe { (results.add(RES_HANDLE_OFF) as *mut i32).write_volatile(-1) };
            let n = DETACHED_ON_DTOR.fetch_add(detached as u64, Ordering::Relaxed) + detached as u64;
            if n <= 8 || n.is_power_of_two() {
                tracing::warn!(
                    count = n,
                    detached,
                    results = format_args!("{:p}", results),
                    buf = format_args!("{buf:#x}"),
                    "[solstice] detached live async shape test(s) in ~CShapeTestResults before freeing m_pResults"
                );
            }
        }
    }
    let orig: extern "win64" fn(*mut u8) = unsafe { std::mem::transmute(ORIG_DTOR.load(Ordering::Acquire)) };
    orig(results);
}

extern "win64" fn inlined_free_hook(buf: *mut u8) {
    let base = BASE.load(Ordering::Acquire);
    if base != 0 && is_canonical_user_ptr(buf as usize) {
        let detached = unsafe { detach_across_all_managers(base, 0, buf as usize) };
        if detached > 0 {
            let n = DETACHED_ON_INLINED_FREE.fetch_add(detached as u64, Ordering::Relaxed) + detached as u64;
            if n <= 8 || n.is_power_of_two() {
                tracing::warn!(
                    count = n,
                    detached,
                    buf = format_args!("{:p}", buf),
                    "[solstice] detached live async shape test(s) at inlined CShapeTestResults free before freeing m_pResults"
                );
            }
        }
    }
    if base != 0 {
        let free_fn: extern "win64" fn(*mut u8) = unsafe { std::mem::transmute(base + FREE_RVA) };
        free_fn(buf);
    }
}

extern "win64" fn release_hook(mgr: *mut u8, handle: i32) {
    let base = BASE.load(Ordering::Acquire);
    if base != 0 {
        let ops = RetailOps(base);
        let guarded = unsafe { guard_non_owning_on_release(&ops, mgr, handle) };
        if guarded > 0 {
            let n = GUARDED_NON_OWNING.fetch_add(guarded as u64, Ordering::Relaxed) + guarded as u64;
            if n <= 8 || n.is_power_of_two() {
                tracing::warn!(
                    count = n,
                    guarded,
                    handle = format_args!("{handle:#x}"),
                    "[solstice] cleared non-owning phShapeTest m_pResults on async cancel to prevent invalid free"
                );
            }
        }
    }
    let orig: extern "win64" fn(*mut u8, i32) = unsafe { std::mem::transmute(ORIG_RELEASE.load(Ordering::Acquire)) };
    orig(mgr, handle);
}

extern "win64" fn reset_results_hook(sub: *mut u8) {
    let base = BASE.load(Ordering::Acquire);
    if base != 0 && is_canonical_user_ptr(sub as usize) {
        let ptr = unsafe { (sub.add(SUB_RESULTS_PTR_OFF) as *const usize).read_volatile() };
        let max_res = unsafe { (sub.add(SUB_MAX_RESULTS_OFF) as *const u16).read_volatile() } as usize;
        if ptr != 0 && max_res != 0 {
            if let Some((heap_base, heap_end)) = unsafe { main_simple_alloc_bounds(base) } {
                if let Some(reason) = unsafe {
                    detect_reset_results_uaf(ptr, max_res, heap_base, heap_end, base + RDATA_START_RVA, base + RDATA_END_RVA)
                } {
                    // Neutralize both `0x05487A00` and any subsequent physics trace hit writes into `ptr`.
                    unsafe {
                        (sub.add(SUB_RESET_STATE_OFF) as *mut u32).write_volatile(0xFFFF_0000);
                        (sub.add(SUB_RESULTS_PTR_OFF) as *mut usize).write_volatile(0);
                        (sub.add(SUB_MAX_RESULTS_OFF) as *mut u16).write_volatile(0);
                    }
                    let first_qword = if ptr + 8 <= heap_end {
                        unsafe { (ptr as *const usize).read_volatile() }
                    } else {
                        0
                    };
                    let n = BLOCKED_RESET_UAFS.fetch_add(1, Ordering::Relaxed) + 1;
                    if n <= 8 || n.is_power_of_two() {
                        tracing::warn!(
                            count = n,
                            reason,
                            sub = format_args!("{:p}", sub),
                            ptr = format_args!("{ptr:#x}"),
                            max_res,
                            first_qword = format_args!("{first_qword:#x}"),
                            "[solstice] blocked phShapeTest::ResetResults UAF write into freed/reallocated main-heap block"
                        );
                    }
                    return;
                }
            }
        }
    }
    let orig: extern "win64" fn(*mut u8) = unsafe { std::mem::transmute(ORIG_RESET_RESULTS.load(Ordering::Acquire)) };
    orig(sub);
}

fn disabled() -> bool {
    std::env::var(SWITCH).is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"))
}

/// Installs the `CShapeTestManager` + `CShapeTestResults` + `phShapeTest::ResetResults` lifecycle
/// synchronization & UAF guards.
///
/// # Safety
/// The `1.0.2.1` title image is mapped at `base` and no title threads are executing yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if disabled() {
        tracing::info!("the engine: async shape-test lifecycle sync disabled ({SWITCH}=0)");
        return Ok(());
    }
    BASE.store(base, Ordering::Release);
    for (rva, entry, hook, orig, label) in [
        (ENQUEUE_RVA, ENQUEUE_ENTRY.as_slice(), enqueue_hook as *const () as usize, &ORIG_ENQUEUE, "EnqueueAsync"),
        (DTOR_RVA, DTOR_ENTRY.as_slice(), dtor_hook as *const () as usize, &ORIG_DTOR, "~CShapeTestResults"),
        (RELEASE_RVA, RELEASE_ENTRY.as_slice(), release_hook as *const () as usize, &ORIG_RELEASE, "ReleaseAsyncHandle"),
        (
            RESET_RESULTS_RVA,
            RESET_RESULTS_ENTRY.as_slice(),
            reset_results_hook as *const () as usize,
            &ORIG_RESET_RESULTS,
            "phShapeTest::ResetResults",
        ),
    ] {
        unsafe { darner_loader::detour(base + rva, entry, &[], hook, orig) }
            .map_err(|why| format!("the engine: shape-test sync {label} at +{rva:#x}: {why}"))?;
    }
    for (rva, bytes) in INLINED_FREE_SITES {
        unsafe { darner_loader::call_site(base + rva, &bytes, inlined_free_hook as *const () as usize) }
            .map_err(|why| format!("the engine: shape-test inlined free at +{rva:#x}: {why}"))?;
    }
    tracing::info!(
        "the engine: async shape-test lifecycle sync active (EnqueueAsync +{ENQUEUE_RVA:#x}, ~CShapeTestResults +{DTOR_RVA:#x}, ReleaseAsyncHandle +{RELEASE_RVA:#x}, ResetResults +{RESET_RESULTS_RVA:#x}, {} inlined free sites, full 300-slot scan; {SWITCH}=0 turns it off)",
        INLINED_FREE_SITES.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    struct MockOps {
        locks: Cell<usize>,
        unlocks: Cell<usize>,
        batch_desc_ptr: Cell<*const u8>,
    }

    impl MockOps {
        fn new() -> Self {
            Self { locks: Cell::new(0), unlocks: Cell::new(0), batch_desc_ptr: Cell::new(std::ptr::null()) }
        }
    }

    impl RuntimeOps for MockOps {
        unsafe fn lock(&self, _token: *mut u8) {
            self.locks.set(self.locks.get() + 1);
        }
        unsafe fn unlock(&self, _token: *mut u8) {
            self.unlocks.set(self.unlocks.get() + 1);
        }
        unsafe fn batch_desc(&self, _desc: *mut u8) -> *const u8 {
            self.batch_desc_ptr.get()
        }
    }

    fn make_single_test(handle: i32, status: i32, sub: &mut [u8; 0x30]) -> Vec<u8> {
        let mut test = vec![0u8; 0x690];
        test[TEST_HANDLE_OFF..TEST_HANDLE_OFF + 4].copy_from_slice(&handle.to_le_bytes());
        test[TEST_STATUS_OFF..TEST_STATUS_OFF + 4].copy_from_slice(&status.to_le_bytes());
        test[TEST_DESC_OFF..TEST_DESC_OFF + 8].copy_from_slice(&(sub.as_mut_ptr() as usize).to_le_bytes());
        test[TEST_NUM_SUBS_OFF..TEST_NUM_SUBS_OFF + 4].copy_from_slice(&1u32.to_le_bytes());
        test[TEST_IS_BATCH_OFF] = 0;
        test
    }

    fn set_sub(sub: &mut [u8], buf: usize, holder: usize, max_res: u16) {
        sub[SUB_RESULTS_PTR_OFF..SUB_RESULTS_PTR_OFF + 8].copy_from_slice(&buf.to_le_bytes());
        sub[SUB_HOLDER_PTR_OFF..SUB_HOLDER_PTR_OFF + 8].copy_from_slice(&holder.to_le_bytes());
        sub[SUB_MAX_RESULTS_OFF..SUB_MAX_RESULTS_OFF + 2].copy_from_slice(&max_res.to_le_bytes());
    }

    #[test]
    fn enqueue_detaches_orphaned_duplicate_and_wraps_ring_buffer() {
        let ops = MockOps::new();
        let mut mgr = vec![0u8; 0x1A08];
        let mut buf = [0u8; 0x40];
        let mut results = [0u8; 0x30];
        let buf_addr = buf.as_mut_ptr() as usize;
        let res_addr = results.as_mut_ptr() as usize;

        let mut sub_old = [0u8; 0x30];
        set_sub(&mut sub_old, buf_addr, res_addr, 1);
        let mut test_old = make_single_test(0x1_0005, 1, &mut sub_old);

        let mut sub_new = [0u8; 0x30];
        set_sub(&mut sub_new, buf_addr, res_addr, 1);
        let mut test_new = make_single_test(-1, 0, &mut sub_new);

        // Place `test_old` across the 299 -> 0 wrap boundary (head = 299, count = 1 => slot 0).
        let slot_off = MGR_SLOTS_OFF + 5 * 8;
        let test_old_ptr = test_old.as_mut_ptr() as usize;
        mgr[slot_off..slot_off + 8].copy_from_slice(&test_old_ptr.to_le_bytes());
        let slot_addr = unsafe { mgr.as_mut_ptr().add(slot_off) } as usize;
        mgr[MGR_RING_OFF..MGR_RING_OFF + 8].copy_from_slice(&slot_addr.to_le_bytes());
        mgr[MGR_HEAD_OFF..MGR_HEAD_OFF + 4].copy_from_slice(&299i32.to_le_bytes());
        mgr[MGR_COUNT_OFF..MGR_COUNT_OFF + 4].copy_from_slice(&1i32.to_le_bytes());

        let detached = unsafe { detach_duplicates_for_enqueue(&ops, mgr.as_mut_ptr(), test_new.as_mut_ptr()) };
        assert_eq!(detached, 1);
        assert_eq!(ops.locks.get(), ops.unlocks.get(), "every acquired lock must be released");
        assert_eq!(ops.locks.get(), 2, "must lock mgr + test_old");

        assert_eq!(i32::from_le_bytes(test_old[TEST_STATUS_OFF..TEST_STATUS_OFF + 4].try_into().unwrap()), TEST_STATUS_CANCELLED);
        assert_eq!(usize::from_le_bytes(sub_old[SUB_RESULTS_PTR_OFF..SUB_RESULTS_PTR_OFF + 8].try_into().unwrap()), 0);
        assert_eq!(u16::from_le_bytes(sub_old[SUB_MAX_RESULTS_OFF..SUB_MAX_RESULTS_OFF + 2].try_into().unwrap()), 0);
        assert_eq!(usize::from_le_bytes(sub_old[SUB_HOLDER_PTR_OFF..SUB_HOLDER_PTR_OFF + 8].try_into().unwrap()), 0);

        assert_eq!(usize::from_le_bytes(sub_new[SUB_RESULTS_PTR_OFF..SUB_RESULTS_PTR_OFF + 8].try_into().unwrap()), buf_addr);
        assert_eq!(usize::from_le_bytes(sub_new[SUB_HOLDER_PTR_OFF..SUB_HOLDER_PTR_OFF + 8].try_into().unwrap()), res_addr);
    }

    #[test]
    fn active_slot_table_scan_catches_in_flight_test_outside_ring_window() {
        let ops = MockOps::new();
        let mut mgr = vec![0u8; 0x1A08];
        let mut buf = [0u8; 0x40];
        let buf_addr = buf.as_mut_ptr() as usize;

        let mut sub = [0u8; 0x30];
        set_sub(&mut sub, buf_addr, 0, 1);
        let mut in_flight = make_single_test(0x3_007B, 1, &mut sub);

        // `count = 0` in the pending ring, but `in_flight` is STILL present in `mgr + 0x730` slot #123!
        let slot_off = MGR_SLOTS_OFF + 123 * 8;
        mgr[slot_off..slot_off + 8].copy_from_slice(&(in_flight.as_mut_ptr() as usize).to_le_bytes());
        mgr[MGR_COUNT_OFF..MGR_COUNT_OFF + 4].copy_from_slice(&0i32.to_le_bytes());

        let detached = unsafe { detach_matching(&ops, mgr.as_mut_ptr(), 0, 0, buf_addr) };
        assert_eq!(detached, 1, "must catch test live in mgr+0x730 even when ring count == 0");
        assert_eq!(ops.locks.get(), ops.unlocks.get());
        assert_eq!(usize::from_le_bytes(sub[SUB_RESULTS_PTR_OFF..SUB_RESULTS_PTR_OFF + 8].try_into().unwrap()), 0);
        assert_eq!(u16::from_le_bytes(sub[SUB_MAX_RESULTS_OFF..SUB_MAX_RESULTS_OFF + 2].try_into().unwrap()), 0);
    }

    #[test]
    fn dtor_detaches_by_buffer_even_when_handle_was_clobbered_and_supports_batches() {
        let ops = MockOps::new();
        let mut mgr = vec![0u8; 0x1A08];
        let mut buf = [0u8; 0x40];
        let mut results = [0u8; 0x30];
        let buf_addr = buf.as_mut_ptr() as usize;
        let res_addr = results.as_mut_ptr() as usize;

        let mut sub_storage = vec![0u8; 0x100];
        set_sub(&mut sub_storage[0x00..0x80], 0xDEAD_0000, 0xBEEF_0000, 4);
        set_sub(&mut sub_storage[0x80..0x100], buf_addr, 0, 1);

        let mut batch_desc = vec![0u8; 0xE0];
        batch_desc[BATCH_BASE_OFF..BATCH_BASE_OFF + 8].copy_from_slice(&(sub_storage.as_mut_ptr() as usize).to_le_bytes());
        batch_desc[BATCH_STRIDE_OFF..BATCH_STRIDE_OFF + 4].copy_from_slice(&0x80u32.to_le_bytes());
        ops.batch_desc_ptr.set(batch_desc.as_ptr());

        let mut test = vec![0u8; 0x690];
        test[TEST_HANDLE_OFF..TEST_HANDLE_OFF + 4].copy_from_slice(&0x2_0007i32.to_le_bytes());
        test[TEST_STATUS_OFF..TEST_STATUS_OFF + 4].copy_from_slice(&1i32.to_le_bytes());
        test[TEST_NUM_SUBS_OFF..TEST_NUM_SUBS_OFF + 4].copy_from_slice(&2u32.to_le_bytes());
        test[TEST_IS_BATCH_OFF] = 1;

        let slot_off = MGR_SLOTS_OFF + 7 * 8;
        mgr[slot_off..slot_off + 8].copy_from_slice(&(test.as_mut_ptr() as usize).to_le_bytes());
        let slot_addr = unsafe { mgr.as_mut_ptr().add(slot_off) } as usize;
        mgr[MGR_RING_OFF + 8..MGR_RING_OFF + 16].copy_from_slice(&slot_addr.to_le_bytes());
        mgr[MGR_HEAD_OFF..MGR_HEAD_OFF + 4].copy_from_slice(&0i32.to_le_bytes());
        mgr[MGR_COUNT_OFF..MGR_COUNT_OFF + 4].copy_from_slice(&1i32.to_le_bytes());

        let detached = unsafe { detach_matching(&ops, mgr.as_mut_ptr(), 0, res_addr, buf_addr) };
        assert_eq!(detached, 1);
        assert_eq!(ops.locks.get(), ops.unlocks.get());
        assert_eq!(i32::from_le_bytes(test[TEST_STATUS_OFF..TEST_STATUS_OFF + 4].try_into().unwrap()), TEST_STATUS_CANCELLED);
        assert_eq!(usize::from_le_bytes(sub_storage[0x00..0x08].try_into().unwrap()), 0xDEAD_0000);
        assert_eq!(usize::from_le_bytes(sub_storage[0x80..0x88].try_into().unwrap()), 0);
        assert_eq!(u16::from_le_bytes(sub_storage[0x80 + SUB_MAX_RESULTS_OFF..0x80 + SUB_MAX_RESULTS_OFF + 2].try_into().unwrap()), 0);
    }

    #[test]
    fn release_guard_clears_non_owning_results_ptr_and_preserves_owning() {
        let ops = MockOps::new();
        let mut mgr = vec![0u8; 0x1A08];
        let mut inline_buf = [0u8; 0x40];
        let mut non_owning_res = [0u8; 0x30];
        non_owning_res[RES_ALLOCATED_OFF] = 0;

        let mut heap_buf = [0u8; 0x40];
        let mut owning_res = [0u8; 0x30];
        owning_res[RES_ALLOCATED_OFF] = 1;

        let mut sub0 = [0u8; 0x30];
        set_sub(&mut sub0, inline_buf.as_mut_ptr() as usize, non_owning_res.as_mut_ptr() as usize, 1);
        let mut test0 = make_single_test(0x1_0001, 1, &mut sub0);

        let mut sub1 = [0u8; 0x30];
        set_sub(&mut sub1, heap_buf.as_mut_ptr() as usize, owning_res.as_mut_ptr() as usize, 2);
        let mut test1 = make_single_test(0x1_0002, 1, &mut sub1);

        let s0 = MGR_SLOTS_OFF + 8;
        let s1 = MGR_SLOTS_OFF + 16;
        mgr[s0..s0 + 8].copy_from_slice(&(test0.as_mut_ptr() as usize).to_le_bytes());
        mgr[s1..s1 + 8].copy_from_slice(&(test1.as_mut_ptr() as usize).to_le_bytes());
        let a0 = unsafe { mgr.as_mut_ptr().add(s0) } as usize;
        let a1 = unsafe { mgr.as_mut_ptr().add(s1) } as usize;
        mgr[MGR_RING_OFF + 8..MGR_RING_OFF + 16].copy_from_slice(&a0.to_le_bytes());
        mgr[MGR_RING_OFF + 16..MGR_RING_OFF + 24].copy_from_slice(&a1.to_le_bytes());
        mgr[MGR_HEAD_OFF..MGR_HEAD_OFF + 4].copy_from_slice(&0i32.to_le_bytes());
        mgr[MGR_COUNT_OFF..MGR_COUNT_OFF + 4].copy_from_slice(&2i32.to_le_bytes());

        assert_eq!(unsafe { guard_non_owning_on_release(&ops, mgr.as_mut_ptr(), 0x1_0001) }, 1);
        assert_eq!(usize::from_le_bytes(sub0[SUB_RESULTS_PTR_OFF..SUB_RESULTS_PTR_OFF + 8].try_into().unwrap()), 0);
        assert_eq!(u16::from_le_bytes(sub0[SUB_MAX_RESULTS_OFF..SUB_MAX_RESULTS_OFF + 2].try_into().unwrap()), 0);

        assert_eq!(unsafe { guard_non_owning_on_release(&ops, mgr.as_mut_ptr(), 0x1_0002) }, 0);
        assert_eq!(
            usize::from_le_bytes(sub1[SUB_RESULTS_PTR_OFF..SUB_RESULTS_PTR_OFF + 8].try_into().unwrap()),
            heap_buf.as_mut_ptr() as usize
        );
        assert_eq!(ops.locks.get(), ops.unlocks.get());
    }

    #[repr(align(16))]
    struct AlignedHeap([u8; 0x4000]);

    #[test]
    fn reset_results_uaf_detector_blocks_all_four_uaf_cases_with_zero_false_positives() {
        let mut heap = Box::new(AlignedHeap([0u8; 0x4000]));
        let hbase = heap.0.as_mut_ptr() as usize;
        let hend = hbase + heap.0.len();
        let fake_image_base = 0x7FF7_6000_0000usize;
        let rdata_s = fake_image_base + RDATA_START_RVA;
        let rdata_e = fake_image_base + RDATA_END_RVA;

        let init_blk = |buf: &mut [u8], off: usize, payload_sz: u32, used: bool| -> usize {
            let hdr = hbase + off;
            buf[off..off + 4].copy_from_slice(&(hdr as u32).to_le_bytes());
            buf[off + 4..off + 8].copy_from_slice(&payload_sz.to_le_bytes());
            buf[off + BLK_FLAGS_HI_OFF] = if used { BLK_USED_BIT_HI } else { 0 };
            hdr + BLK_HDR_BYTES
        };

        // 1. Freed 0x810-byte main-heap block (the exact bucket 0x80..0x85 corruption!) -> BLOCKED.
        let freed_ptr = init_blk(&mut heap.0, 0x0000, 0x810, false);
        assert_eq!(
            unsafe { detect_reset_results_uaf(freed_ptr, 1, hbase, hend, rdata_s, rdata_e) },
            Some("freed-block")
        );

        // 2. Reallocated live `0x130`-byte `CMapDataContents` with vtable `0x0655CE30` (exact `0x7CB758` crash!) -> BLOCKED.
        let map_data_ptr = init_blk(&mut heap.0, 0x0900, 0x130, true);
        let map_vtable = fake_image_base + 0x0655_CE30;
        heap.0[0x0910..0x0918].copy_from_slice(&map_vtable.to_le_bytes());
        assert_eq!(
            unsafe { detect_reset_results_uaf(map_data_ptr, 1, hbase, hend, rdata_s, rdata_e) },
            Some("reallocated-cpp-vtable")
        );

        // 3. Undersized reallocated block (`0x130 < 8 * 0x40 = 0x200`) even without vtable -> BLOCKED.
        let small_ptr = init_blk(&mut heap.0, 0x0B00, 0x130, true);
        assert_eq!(
            unsafe { detect_reset_results_uaf(small_ptr, 8, hbase, hend, rdata_s, rdata_e) },
            Some("undersized-reallocated-block")
        );

        // 4. Shifted coalesced `FREE` header starting at `ptr` itself -> BLOCKED.
        let shifted_hdr_off = 0x1000;
        let shifted_ptr = hbase + shifted_hdr_off;
        heap.0[shifted_hdr_off..shifted_hdr_off + 4].copy_from_slice(&(shifted_ptr as u32).to_le_bytes());
        heap.0[shifted_hdr_off + 4..shifted_hdr_off + 8].copy_from_slice(&0x860u32.to_le_bytes());
        heap.0[shifted_hdr_off + BLK_FLAGS_HI_OFF] = 0;
        assert_eq!(
            unsafe { detect_reset_results_uaf(shifted_ptr, 1, hbase, hend, rdata_s, rdata_e) },
            Some("shifted-free-header")
        );

        // 5. Valid live `USED` heap `phIntersection[]` (with float position bytes) -> ALLOWED.
        let valid_ptr = init_blk(&mut heap.0, 0x2000, 0x800, true);
        let pos_xy = [1234.5f32.to_bits(), (-567.25f32).to_bits()];
        heap.0[0x2010..0x2014].copy_from_slice(&pos_xy[0].to_le_bytes());
        heap.0[0x2014..0x2018].copy_from_slice(&pos_xy[1].to_le_bytes());
        assert_eq!(unsafe { detect_reset_results_uaf(valid_ptr, 32, hbase, hend, rdata_s, rdata_e) }, None);

        // 6. Inline/embedded `phIntersection` inside a larger live object (no header at `ptr - 0x10`) -> ALLOWED.
        let embedded_ptr = valid_ptr + 0x100;
        assert_eq!(unsafe { detect_reset_results_uaf(embedded_ptr, 1, hbase, hend, rdata_s, rdata_e) }, None);

        // 7. Stack / outside-heap buffer -> ALLOWED.
        let stack_buf = [0u8; 0x40];
        assert_eq!(
            unsafe { detect_reset_results_uaf(stack_buf.as_ptr() as usize, 1, hbase, hend, rdata_s, rdata_e) },
            None
        );
    }

    #[test]
    fn retail_pe_shape_test_sites_and_globals_match_live_binary() {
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

        // 1. Verify hook prologues (including `phShapeTest::ResetResults` at `0x05487A00`).
        assert_eq!(&bytes[rva_to_off(ENQUEUE_RVA)..rva_to_off(ENQUEUE_RVA) + ENQUEUE_ENTRY.len()], &ENQUEUE_ENTRY);
        assert_eq!(&bytes[rva_to_off(DTOR_RVA)..rva_to_off(DTOR_RVA) + DTOR_ENTRY.len()], &DTOR_ENTRY);
        assert_eq!(&bytes[rva_to_off(RELEASE_RVA)..rva_to_off(RELEASE_RVA) + RELEASE_ENTRY.len()], &RELEASE_ENTRY);
        assert_eq!(
            &bytes[rva_to_off(RESET_RESULTS_RVA)..rva_to_off(RESET_RESULTS_RVA) + RESET_RESULTS_ENTRY.len()],
            &RESET_RESULTS_ENTRY
        );

        // 2. Verify all 12 inlined `~CShapeTestResults` / `Reset()` `call 0x04D9C130` call sites.
        for (rva, expected) in INLINED_FREE_SITES {
            let off = rva_to_off(rva);
            assert_eq!(&bytes[off..off + 5], &expected, "inlined shape-test free site +{rva:#x}");
            let rel = i32::from_le_bytes(expected[1..5].try_into().unwrap()) as isize;
            assert_eq!((rva as isize + 5 + rel) as usize, FREE_RVA);
        }

        // 3. Verify `g_ShapeTestMgr` (`0x07ED0450`) & alias (`0x07ED0448`) globals.
        let mov_mgr = rva_to_off(0x0005_1A82);
        assert_eq!(&bytes[mov_mgr..mov_mgr + 3], &[0x48, 0x8B, 0x0D]);
        let disp = i32::from_le_bytes(bytes[mov_mgr + 3..mov_mgr + 7].try_into().unwrap()) as isize;
        assert_eq!((0x0005_1A89isize + disp) as usize, MGR_GLOBAL_RVA);

        let mov_alias = rva_to_off(0x01DA_80C7);
        assert_eq!(&bytes[mov_alias..mov_alias + 3], &[0x48, 0x89, 0x35]);
        let adisp = i32::from_le_bytes(bytes[mov_alias + 3..mov_alias + 7].try_into().unwrap()) as isize;
        assert_eq!((0x01DA_80CEisize + adisp) as usize, MGR_ALIAS_GLOBAL_RVA);

        // 4. Verify `0x05334707: call 0x4B40` and `0x0533477E: call 0x4D9DAB0` lock/unlock helpers.
        let lock_call = rva_to_off(0x0533_4707);
        assert_eq!(bytes[lock_call], 0xE8);
        let ldisp = i32::from_le_bytes(bytes[lock_call + 1..lock_call + 5].try_into().unwrap()) as isize;
        assert_eq!((0x0533_470Cisize + ldisp) as usize, CS_LOCK_RVA);

        let unlock_call = rva_to_off(0x0533_477E);
        assert_eq!(bytes[unlock_call], 0xE8);
        let udisp = i32::from_le_bytes(bytes[unlock_call + 1..unlock_call + 5].try_into().unwrap()) as isize;
        assert_eq!((0x0533_4783isize + udisp) as usize, CS_UNLOCK_RVA);

        // 5. Verify `.rdata` section bounds and `sysMemSimpleAllocator` main global + vtable.
        let mut found_rdata = false;
        for i in 0..nsec {
            let s = sec_start + i * 40;
            if &bytes[s..s + 6] == b".rdata" {
                let vs = u32::from_le_bytes(bytes[s + 8..s + 12].try_into().unwrap()) as usize;
                let va = u32::from_le_bytes(bytes[s + 12..s + 16].try_into().unwrap()) as usize;
                assert_eq!(va, RDATA_START_RVA);
                assert_eq!(va + vs, RDATA_END_RVA);
                found_rdata = true;
            }
        }
        assert!(found_rdata, ".rdata section not found in retail PE");

        let lea_vt = rva_to_off(0x01D1_4185);
        assert_eq!(&bytes[lea_vt..lea_vt + 3], &[0x48, 0x8D, 0x05]);
        let vdisp = i32::from_le_bytes(bytes[lea_vt + 3..lea_vt + 7].try_into().unwrap()) as isize;
        assert_eq!((0x01D1_418Cisize + vdisp) as usize, SIMPLE_ALLOC_VTABLE_RVA);

        let lea_alloc = rva_to_off(0x04FC_99C3);
        assert_eq!(&bytes[lea_alloc..lea_alloc + 3], &[0x48, 0x8D, 0x0D]);
        let mdisp = i32::from_le_bytes(bytes[lea_alloc + 3..lea_alloc + 7].try_into().unwrap()) as isize;
        assert_eq!((0x04FC_99CAisize + mdisp) as usize + 8, MAIN_ALLOC_GLOBAL_RVA);

        // 6. Verify `0x05487A1F` (`phShapeTest::ResetResults`) loads `0xFFFFFFFF00000000` + `0xFFFF`.
        let reset_movabs = rva_to_off(0x0548_7A1F);
        assert_eq!(&bytes[reset_movabs..reset_movabs + 10], &[0x49, 0xB8, 0x00, 0x00, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0xFF]);
        let reset_ffff = rva_to_off(0x0548_7A49);
        assert_eq!(&bytes[reset_ffff..reset_ffff + 7], &[0x66, 0x41, 0xC7, 0x04, 0x01, 0xFF, 0xFF]);
    }
}
