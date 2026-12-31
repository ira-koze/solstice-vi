//! The engine's buffers: which bytes of the title's memory have a copy on the card (`docs/PC_RENDER.md`, "Memory").
//!
//! A buffer object of the engine's names bytes of the title's memory. Most are filled by the processor alone: once, when the object is
//! made, or between a lock and its unlock. The card gets a copy then, at the same address of its own space ([`Space`]). Memory in which both
//! are to see each other's writes at any time is shown to the card where it is, and nothing is ever copied. But only what was opened for that when it
//! was new ([`pieces`]). The dents of a car are such buffers in streamed memory: they get a copy when the engine has filled them ([`Buffers::filled`]).
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::{Acquire, Relaxed, Release}};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};

use super::files;
use super::slow::{self, On};
use super::space::{GRANULE, Space, Wants};
use crate::system::{memory, pieces};
use crate::title::get;

/// `O_LOCK` (`+0x5121690`) mode `2`: RAGE's write-only buffer upload lock (98.9% of live unlocks; ~24 MiB/frame).
const MODE_WRITE: u8 = 2;
/// `O_LOCK` (`+0x5121690`) mode `5`: RAGE's sequential write-only dynamic ring append caller (`+0x3a0138a`, `+0x7063d8`).
const MODE_RING_APPEND: u8 = 5;

fn flag_enabled(asked: Option<&str>) -> bool {
    !asked.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"))
}

fn opt_in_enabled(asked: Option<&str>) -> bool {
    asked.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes"))
}

/// `DARNER_SKIP_UNINIT_CREATE=1` (default OFF in Wave 24C): opt-in to skip copying initial CPU bytes on
/// `O_CREATE(init == NULL)`. Default OFF ensures exact Xbox unified-memory contents (zeroed or pre-filled)
/// reach VRAM even on partial `O_UNLOCK` / sparse compute buffers.
fn skip_uninit_create() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| opt_in_enabled(std::env::var("DARNER_SKIP_UNINIT_CREATE").ok().as_deref()))
}

/// `DARNER_REBAR_DIRECT_LOCK=0`: disable zero-copy ReBAR WC redirection for `O_LOCK` ring buffers.
fn rebar_direct_lock() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| flag_enabled(std::env::var("DARNER_REBAR_DIRECT_LOCK").ok().as_deref()))
}

/// Parses `DARNER_REBAR_DIRECT_MODES` bitmask of `O_LOCK` modes eligible for direct ReBAR WC redirection.
/// Wave 26.2 defaults to `MODE_RING_APPEND` (`1 << 5`, `0x20`), restoring Wave 23's 18,000-frame-proven
/// CPU+VRAM coherence on `MODE_WRITE` (`m2`) so system RAM at `orig_from` is never left stale if a RAGE CPU
/// subsystem reads a non-coherent `m2` buffer directly without `O_LOCK(TO_READ)`. Fence-gated `MODE_WRITE`
/// (`1 << 2`, `0x04`) remains available via opt-in `DARNER_REBAR_DIRECT_MODES=0x24`.
fn parse_direct_modes(val: Option<&str>) -> u16 {
    let default = 1u16 << MODE_RING_APPEND;
    let Some(raw) = val.map(str::trim).filter(|s| !s.is_empty()) else {
        return default;
    };
    if let Some(hex) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
        u16::from_str_radix(hex, 16).unwrap_or(default)
    } else {
        raw.parse::<u16>().unwrap_or(default)
    }
}

fn rebar_direct_modes() -> u16 {
    static MASK: OnceLock<u16> = OnceLock::new();
    *MASK.get_or_init(|| parse_direct_modes(std::env::var("DARNER_REBAR_DIRECT_MODES").ok().as_deref()))
}

/// A buffer object of the engine's as it is now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Seen {
    address: u64,
    len: u64,
    bind: u16,
    flags: u16,
}

/// Its bind bit for constants: the object then has a view record of its own.
const CONSTANTS: u16 = 4;
/// The memory flags that say it lies inside another object's bytes.
const INSIDE: u16 = 0x2040;

impl Seen {
    /// # Safety
    /// `object` is a buffer or a texture object of the engine's, alive for the call.
    unsafe fn at(object: usize) -> Seen {
        // SAFETY: the caller's.
        unsafe {
            let bind = get::<u16>(object + 0xe);
            let len = u64::from(get::<u32>(object + 8)) * u64::from(get::<u16>(object + 0xc) & 0xfff);
            let memory = get::<u64>(object + 0x18);
            Seen {
                address: if memory == 0 && bind & CONSTANTS == 0 { get::<u64>(object + 0x38) } else { memory },
                // (What programs read as constants, vertices or indices the engine makes a multiple of 16.)
                len: if bind & 7 != 0 { len.next_multiple_of(16) } else { len },
                bind,
                flags: get::<u16>(object + 0x10),
            }
        }
    }

    fn texture(&self) -> bool {
        self.flags & 0x1f80 == 0x980
    }

    /// The processor and the card see each other's writes in this memory.
    fn coherent(&self) -> bool {
        self.flags & 3 >= 2
    }
}

/// Which bytes are held for which object.
#[derive(Default)]
struct Books {
    by_object: HashMap<usize, (u64, u64)>,
    by_address: BTreeMap<(u64, usize), u64>,
}

/// Lock-free counting bucket sizes so `let_go` / `released` / `filled` skip acquiring global
/// `in_place` and `books` Mutexes on unseen, arena, texture, or zero-len objects.
const IN_PLACE_BUCKETS: usize = 4096;
const BOOKS_BUCKETS: usize = 16384;
const DIRECT_BUCKETS: usize = 4096;

/// Active direct-ReBAR `O_LOCK` entry keyed by `(wc_ptr, object)` so callers that move the 64-byte lock struct
/// by value between `O_LOCK` and `O_UNLOCK` (e.g. retail `+0x133654c`) still match and restore `orig_from` cleanly.
#[derive(Clone, Copy, Debug)]
struct DirectLock {
    orig_from: usize,
    addr: u64,
    len: u64,
    count: u32,
}

#[inline]
fn object_bucket(object: usize, mask: usize) -> usize {
    // Fibonacci mix so 8/16-byte aligned object pointers spread uniformly across buckets.
    (object.wrapping_mul(0x9E37_79B9_7F4A_7C15usize) >> 48) & mask
}

impl Books {
    /// Returns `true` if `object` was newly inserted (not already present).
    fn insert(&mut self, object: usize, address: u64, len: u64) -> bool {
        let prev = self.by_object.insert(object, (address, len));
        if let Some((old_addr, _)) = prev {
            self.by_address.remove(&(old_addr, object));
        }
        self.by_address.insert((address, object), len);
        prev.is_none()
    }
    fn remove(&mut self, object: usize) -> Option<(u64, u64)> {
        let (address, len) = self.by_object.remove(&object)?;
        self.by_address.remove(&(address, object));
        Some((address, len))
    }
}

/// See the module.
pub(crate) struct Buffers {
    space: Arc<Space>,
    books: Mutex<Books>,
    /// Those shown where they lie, by object: address and bytes.
    in_place: Mutex<HashMap<usize, (u64, u64)>>,
    /// Counting membership filters synchronized with `books` and `in_place` under their locks.
    books_buckets: Box<[AtomicU32]>,
    in_place_buckets: Box<[AtomicU32]>,
    /// Active direct-ReBAR `O_LOCK` locks keyed by `(wc_ptr, object)` (survives by-value 64B lock-struct moves like `+0x133654c`).
    direct_locks: Mutex<HashMap<(usize, usize), DirectLock>>,
    /// Lock-free count of open entries in [`Self::direct_locks`] so ordinary unlocks never touch its Mutex.
    direct_active: AtomicU32,
    /// Objects whose latest write bypassed CPU shadow RAM straight to ReBAR VRAM (`object -> (addr, len)`), synced back on any `TO_READ` lock.
    rebar_dirty: Mutex<HashMap<usize, (u64, u64)>>,
    rebar_dirty_buckets: Box<[AtomicU32]>,
    /// Objects that subsequently issued a `TO_READ` / non-direct lock after a direct ReBAR write (kept on CPU RAM copy path thereafter).
    readback_blacklist: Mutex<HashSet<usize>>,
    readback_blacklist_buckets: Box<[AtomicU32]>,
    /// Last GPU submission epoch observed when an object finished `O_UNLOCK(MODE_WRITE)`, preventing
    /// a subsequent direct ReBAR `O_LOCK` from racing a command list that was already open during that unlock.
    last_unlock_epoch: Mutex<HashMap<usize, u64>>,
    last_unlock_buckets: Box<[AtomicU32]>,
    /// Is told of the view record a buffer of constants was made with (the device wrote it, not the function that says so for the others).
    constants: Box<dyn Fn(usize) + Send + Sync>,
    /// Is told of bytes that the card finds somewhere else from now on ([`Space::hold`]): views of them may be there already.
    moved: Box<dyn Fn(u64, u64) + Send + Sync>,
    counts: Counts,
    whys: Mutex<HashMap<String, u64>>,
}

#[derive(Default)]
struct Counts {
    made: AtomicU64,
    gone: AtomicU64,
    streamed_out: AtomicU64,
    shown: AtomicU64,
    /// Coherent ones that lie beside memory of the card's: they get a copy at each unlock.
    beside: AtomicU64,
    /// Coherent ones in memory that was not opened when it was new. They get copies, too.
    streamed: AtomicU64,
    /// Those in the block of the frames' data, which is the card's memory itself.
    framed: AtomicU64,
    nowhere: AtomicU64,
    /// Those in the pool of the render targets, which only the card writes: it has memory for them, and there are no bytes to copy.
    pooled: AtomicU64,
    unlocks: AtomicU64,
    parts: AtomicU64,
    bytes: AtomicU64,
    filled: AtomicU64,
    microseconds: AtomicU64,
    /// Uninitialized `O_CREATE` buffer uploads elided while keeping VRAM backing.
    uninit_skipped: AtomicU64,
    uninit_skipped_bytes: AtomicU64,
    /// Zero-copy ReBAR direct-write `O_LOCK` -> `O_UNLOCK` cycles, bytes saved, and fallback reasons.
    direct_locks: AtomicU64,
    direct_unlocks: AtomicU64,
    direct_bytes: AtomicU64,
    direct_miss_contig: AtomicU64,
    direct_miss_arena: AtomicU64,
    direct_miss_range: AtomicU64,
    direct_miss_shown: AtomicU64,
    direct_miss_coherent: AtomicU64,
    /// `MODE_WRITE` locks routed safely to CPU staging because an in-flight GPU list still references the buffer (or no `GpuEpoch` is attached).
    direct_miss_inflight: AtomicU64,
    /// `MODE_WRITE` locks routed safely to CPU staging because a live persistent bindless descriptor covers the buffer while GPU work is in flight.
    direct_miss_persistent: AtomicU64,
    direct_miss_other: AtomicU64,
    /// `TO_READ` locks that triggered automatic VRAM->RAM coherence sync on a direct-written object.
    direct_readbacks: AtomicU64,
    /// Unlocks of shown-in-place buffers elided cleanly without touching `Space::write`.
    shown_unlocks: AtomicU64,
    /// Per-mode histogram of `O_UNLOCK` calls (`0..16`, index 15 = `>= 15`) for live bottleneck diagnosis.
    unlock_modes: [AtomicU64; 16],
}

/// Whether the processor may read all of the bytes, of which there are some.
///
/// The game's memory comes and goes in whole pages of ours, so a byte of each is enough. (Windows has a function that says it, but it goes over all
/// the memory round the address that is of the same kind, a page at a time: up to a millisecond, and a hundred models can arrive in one frame.)
fn readable(address: u64, len: u64) -> bool {
    let next = (address + 1).next_multiple_of(GRANULE);
    std::iter::once(address).chain((next..address + len).step_by(GRANULE as usize)).all(|at| files::copied(at, &mut [0]))
}

impl Buffers {
    pub(crate) fn new(space: Arc<Space>, constants: Box<dyn Fn(usize) + Send + Sync>, moved: Box<dyn Fn(u64, u64) + Send + Sync>) -> Buffers {
        Buffers {
            space,
            books: Mutex::default(),
            in_place: Mutex::default(),
            books_buckets: (0..BOOKS_BUCKETS).map(|_| AtomicU32::new(0)).collect(),
            in_place_buckets: (0..IN_PLACE_BUCKETS).map(|_| AtomicU32::new(0)).collect(),
            direct_locks: Mutex::default(),
            direct_active: AtomicU32::new(0),
            rebar_dirty: Mutex::default(),
            rebar_dirty_buckets: (0..DIRECT_BUCKETS).map(|_| AtomicU32::new(0)).collect(),
            readback_blacklist: Mutex::default(),
            readback_blacklist_buckets: (0..DIRECT_BUCKETS).map(|_| AtomicU32::new(0)).collect(),
            last_unlock_epoch: Mutex::default(),
            last_unlock_buckets: (0..DIRECT_BUCKETS).map(|_| AtomicU32::new(0)).collect(),
            constants,
            moved,
            counts: Counts::default(),
            whys: Mutex::default(),
        }
    }

    #[inline]
    fn in_place_may_hold(&self, object: usize) -> bool {
        self.in_place_buckets[object_bucket(object, IN_PLACE_BUCKETS - 1)].load(Acquire) != 0
    }

    #[inline]
    fn books_may_hold(&self, object: usize) -> bool {
        self.books_buckets[object_bucket(object, BOOKS_BUCKETS - 1)].load(Acquire) != 0
    }

    #[inline]
    fn rebar_dirty_may_hold(&self, object: usize) -> bool {
        self.rebar_dirty_buckets[object_bucket(object, DIRECT_BUCKETS - 1)].load(Acquire) != 0
    }

    #[inline]
    fn readback_blacklisted(&self, object: usize) -> bool {
        if self.readback_blacklist_buckets[object_bucket(object, DIRECT_BUCKETS - 1)].load(Acquire) == 0 {
            return false;
        }
        self.readback_blacklist.lock().unwrap_or_else(|e| e.into_inner()).contains(&object)
    }

    fn note_rebar_dirty(&self, object: usize, addr: u64, len: u64) {
        let mut map = self.rebar_dirty.lock().unwrap_or_else(|e| e.into_inner());
        let end = addr.saturating_add(len);
        match map.get_mut(&object) {
            Some((cur_addr, cur_len)) => {
                let lo = (*cur_addr).min(addr);
                let hi = cur_addr.saturating_add(*cur_len).max(end);
                *cur_addr = lo;
                *cur_len = hi.saturating_sub(lo);
            }
            None => {
                map.insert(object, (addr, len));
                self.rebar_dirty_buckets[object_bucket(object, DIRECT_BUCKETS - 1)].fetch_add(1, Release);
            }
        }
    }

    fn clear_rebar_dirty(&self, object: usize) -> Option<(u64, u64)> {
        if !self.rebar_dirty_may_hold(object) {
            return None;
        }
        let mut map = self.rebar_dirty.lock().unwrap_or_else(|e| e.into_inner());
        let removed = map.remove(&object);
        if removed.is_some() {
            self.rebar_dirty_buckets[object_bucket(object, DIRECT_BUCKETS - 1)].fetch_sub(1, Release);
        }
        removed
    }

    fn mark_readback_blacklisted(&self, object: usize) {
        let mut set = self.readback_blacklist.lock().unwrap_or_else(|e| e.into_inner());
        if set.insert(object) {
            self.readback_blacklist_buckets[object_bucket(object, DIRECT_BUCKETS - 1)].fetch_add(1, Release);
        }
    }

    #[inline]
    fn last_unlock_epoch_of(&self, object: usize) -> u64 {
        if self.last_unlock_buckets[object_bucket(object, DIRECT_BUCKETS - 1)].load(Acquire) == 0 {
            return 0;
        }
        self.last_unlock_epoch.lock().unwrap_or_else(|e| e.into_inner()).get(&object).copied().unwrap_or(0)
    }

    fn note_unlock_epoch(&self, object: usize, epoch: u64) {
        if epoch == 0 {
            return;
        }
        let mut map = self.last_unlock_epoch.lock().unwrap_or_else(|e| e.into_inner());
        let prev = map.insert(object, epoch);
        if prev.is_none() {
            self.last_unlock_buckets[object_bucket(object, DIRECT_BUCKETS - 1)].fetch_add(1, Release);
        }
    }

    fn clear_direct_state(&self, object: usize) {
        let _ = self.clear_rebar_dirty(object);
        if self.last_unlock_buckets[object_bucket(object, DIRECT_BUCKETS - 1)].load(Acquire) != 0 {
            let mut map = self.last_unlock_epoch.lock().unwrap_or_else(|e| e.into_inner());
            if map.remove(&object).is_some() {
                self.last_unlock_buckets[object_bucket(object, DIRECT_BUCKETS - 1)].fetch_sub(1, Release);
            }
        }
        if self.readback_blacklist_buckets[object_bucket(object, DIRECT_BUCKETS - 1)].load(Acquire) != 0 {
            let mut set = self.readback_blacklist.lock().unwrap_or_else(|e| e.into_inner());
            if set.remove(&object) {
                self.readback_blacklist_buckets[object_bucket(object, DIRECT_BUCKETS - 1)].fetch_sub(1, Release);
            }
        }
        if self.direct_active.load(Acquire) != 0 {
            let mut map = self.direct_locks.lock().unwrap_or_else(|e| e.into_inner());
            let before = map.len();
            map.retain(|&(_, obj), _| obj != object);
            let dropped = (before - map.len()) as u32;
            if dropped != 0 {
                self.direct_active.fetch_sub(dropped, Release);
            }
        }
    }

    /// Synchronizes a direct-ReBAR-written buffer back into CPU RAM before a CPU read (`mode == 1` / non-direct lock),
    /// then blacklists `object` from future direct `m2` redirection so subsequent CPU reads stay coherent at zero cost.
    ///
    /// # Safety
    /// `object`'s title address range is live and writable by the CPU.
    unsafe fn sync_rebar_to_cpu(&self, object: usize) {
        let Some((addr, len)) = self.clear_rebar_dirty(object) else { return };
        if len != 0 && readable(addr, len) {
            // SAFETY: `addr..addr+len` is committed live title memory and `space.read` copies VRAM bytes back to it.
            let _ = unsafe { self.space.read(addr, addr as *mut u8, len) };
        }
        self.mark_readback_blacklisted(object);
        self.counts.direct_readbacks.fetch_add(1, Relaxed);
    }

    fn in_place(&self) -> MutexGuard<'_, HashMap<usize, (u64, u64)>> {
        self.in_place.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn books(&self) -> MutexGuard<'_, Books> {
        self.books.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn why(&self, whole: &str) {
        let why = whole;
        // (Without its numbers, so that it is one reason.)
        let why = why.split(" at 0x").next().unwrap_or(why);
        let mut n = self.whys.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = n.get_mut(why) {
            *c += 1;
        } else if n.len() < 50 {
            tracing::warn!(whole, "PC renderer: a buffer the card does not get (counted from here on)");
            n.insert(why.to_owned(), 1);
        }
    }

    /// What an object says, with the title's address of its memory (the processor finds the frames' data elsewhere).
    ///
    /// # Safety
    /// As [`Seen::at`].
    unsafe fn seen(&self, object: usize) -> Seen {
        // SAFETY: the caller's.
        let mut s = unsafe { Seen::at(object) };
        s.address = self.space.title_address(s.address);
        s
    }

    /// Copies the processor's bytes at `from` to where the card reads the title's `address`.
    ///
    /// # Safety
    /// `from` is readable for `len` bytes.
    unsafe fn put(&self, address: u64, from: usize, len: u64) {
        // SAFETY: the caller's.
        match unsafe { self.space.write(address, from as *const u8, len) } {
            Ok(()) => _ = self.counts.bytes.fetch_add(len, Relaxed),
            Err(why) => self.why(&why),
        }
    }

    /// Whether a buffer both use lies in memory that was opened for the card when it was new. Opened later, by its address, a page of streamed memory
    /// would never go back to Windows, and what others write into it at that moment could be lost.
    fn may_be_shown(&self, s: &Seen) -> bool {
        /// How many are told of.
        const TOLD: u64 = 8;
        let yes = pieces::around(s.address as usize).is_some();
        if !yes && self.counts.streamed.fetch_add(1, Relaxed) < TOLD {
            tracing::info!("PC renderer: a buffer the processor and the card both use lies in streamed memory, and gets copies: {s:x?}");
        }
        yes
    }

    fn took(&self, began: Instant) {
        let elapsed = began.elapsed();
        let us = elapsed.as_micros() as u64;
        if us > 0 {
            self.counts.microseconds.fetch_add(us, Relaxed);
        }
        // `slow.rs` ignores sub-300 us sums; avoid touching global `slow` atomics on routine microsecond copies.
        if elapsed >= Duration::from_micros(50) {
            slow::spent(On::Buffers, elapsed);
        }
    }

    /// Returns `Some(wc_ptr)` iff every 64 KiB granule of `address..address + len` is backed in `Space`
    /// and mapped contiguously in CPU virtual address space starting at `wc_ptr`.
    fn contiguous_rebar_ptr(&self, address: u64, len: u64) -> Option<*mut u8> {
        let base = self.space.pointer(address)?;
        let mut done = (GRANULE - (address % GRANULE)).min(len);
        while done < len {
            let at = address + done;
            let p = self.space.pointer(at)?;
            if p as usize != (base as usize).wrapping_add(done as usize) {
                return None;
            }
            done = (done + GRANULE).min(len);
        }
        Some(base)
    }

    /// The engine made a buffer, or made it again; its first bytes are in its memory (assuming initialized).
    ///
    /// # Safety
    /// `object` is a buffer object of the engine's, alive for the call.
    #[cfg(test)]
    pub(crate) unsafe fn created(&self, object: usize) {
        // SAFETY: the caller's.
        unsafe { self.created_with(object, true) };
    }

    /// Like [`Self::created`], with `initialized == false` when `O_CREATE` (`+0x6dc20`) received no initial bytes
    /// (`init == NULL` or `init.from == 0 && init.existing == 0`), skipping the redundant PCIe upload of uninitialized heap bytes.
    ///
    /// # Safety
    /// `object` is a buffer object of the engine's, alive for the call.
    pub(crate) unsafe fn created_with(&self, object: usize, initialized: bool) {
        // SAFETY: the caller's.
        let s = unsafe { self.seen(object) };
        self.let_go(object);
        self.counts.made.fetch_add(1, Relaxed);
        if self.space.in_arena(s.address) {
            self.space.in_place(s.address, s.len);
            self.counts.framed.fetch_add(1, Relaxed);
            return;
        }
        if s.texture() || s.len == 0 || !Space::holds(s.address, s.len) {
            self.counts.nowhere.fetch_add(1, Relaxed);
            if s.address != 0 && s.len != 0 && !s.texture() {
                self.why(&format!("a buffer past the space's end at {:#x}: {s:?}", s.address));
            }
            return;
        }
        let began = Instant::now();
        let shown = if s.coherent() && self.may_be_shown(&s) {
            match self.space.show(s.address, s.len, Wants::Buffer) {
                Ok(true) => {
                    self.counts.shown.fetch_add(1, Relaxed);
                    let mut map = self.in_place();
                    if map.insert(object, (s.address, s.len)).is_none() {
                        self.in_place_buckets[object_bucket(object, IN_PLACE_BUCKETS - 1)].fetch_add(1, Release);
                    }
                    true
                }
                Ok(false) => {
                    self.counts.beside.fetch_add(1, Relaxed);
                    false
                }
                Err(why) => {
                    self.why(&why);
                    false
                }
            }
        } else {
            false
        };
        if !shown {
            match self.space.hold(s.address, s.len) {
                Ok(moved) => {
                    {
                        let mut b = self.books();
                        if b.insert(object, s.address, s.len) {
                            self.books_buckets[object_bucket(object, BOOKS_BUCKETS - 1)].fetch_add(1, Release);
                        }
                    }
                    if memory::in_pool(s.address) {
                        self.counts.pooled.fetch_add(1, Relaxed);
                    } else if !initialized && skip_uninit_create() {
                        self.counts.uninit_skipped.fetch_add(1, Relaxed);
                        self.counts.uninit_skipped_bytes.fetch_add(s.len, Relaxed);
                    } else if readable(s.address, s.len) {
                        // SAFETY: just looked.
                        unsafe { self.put(s.address, s.address as usize, s.len) };
                    } else {
                        self.why("memory the processor cannot read");
                    }
                    if moved {
                        (self.moved)(s.address, s.len);
                    }
                }
                Err(why) => self.why(&why),
            }
        }
        if s.bind & CONSTANTS != 0 {
            // SAFETY: the caller's: such an object has its record's address there.
            let record = unsafe { get::<usize>(object + 0x38) };
            if record != 0 {
                (self.constants)(record);
            }
        }
        self.took(began);
    }

    /// Called right after `O_LOCK` (`+0x5121690`) succeeds. For modes in [`rebar_direct_modes`] (default
    /// `mode == 5` sequential ring append; `mode == 2` opt-in via `DARNER_REBAR_DIRECT_MODES=0x24`),
    /// redirects `lock->ptr` straight to contiguous mapped ReBAR `GPU_UPLOAD` VRAM — eliminating the
    /// `O_UNLOCK` double-copy. Keyed by `(wc_ptr, object)` to survive by-value 64B lock moves
    /// (`+0x133654c`), with automatic VRAM->RAM coherence sync on any subsequent `TO_READ` / non-direct lock.
    ///
    /// # Safety
    /// `lock` is a live 64-byte engine lock struct just populated by `O_LOCK`.
    pub(crate) unsafe fn locked(&self, lock: usize) {
        // SAFETY: the caller's.
        unsafe { self.locked_with_modes(lock, rebar_direct_modes()) };
    }

    unsafe fn locked_with_modes(&self, lock: usize, modes: u16) {
        // SAFETY: the caller's.
        let (from, object, mode) = unsafe { (get::<usize>(lock), get::<usize>(lock + 0x30), get::<u8>(lock + 0x3c)) };
        if from == 0 || object == 0 {
            return;
        }
        let eligible = rebar_direct_lock() && mode < 16 && (modes & (1u16 << mode)) != 0;
        if !eligible {
            if self.rebar_dirty_may_hold(object) {
                // SAFETY: `object` is alive and its CPU memory is being locked for CPU access (`TO_READ` / RW).
                unsafe { self.sync_rebar_to_cpu(object) };
            }
            return;
        }
        // SAFETY: the caller's.
        let s = unsafe { self.seen(object) };
        if s.texture() || s.len == 0 {
            return;
        }
        if mode == MODE_WRITE {
            if s.coherent() {
                self.counts.direct_miss_coherent.fetch_add(1, Relaxed);
                return;
            }
            if self.readback_blacklisted(object) {
                self.counts.direct_miss_other.fetch_add(1, Relaxed);
                return;
            }
        }
        if self.space.in_arena(s.address) {
            self.counts.direct_miss_arena.fetch_add(1, Relaxed);
            return;
        }
        let from_u64 = self.space.title_address(from as u64);
        let (addr, lock_len) = if s.flags & INSIDE != 0 {
            // Sub-buffer inside another object's bytes (`O_LOCK` added `[object + 0x14]` into `lock->ptr`).
            (from_u64, s.len)
        } else if from_u64 >= s.address && from_u64 < s.address.saturating_add(s.len) {
            // Full-buffer or sub-offset ring append (`from == s.address + cursor`).
            (from_u64, s.address + s.len - from_u64)
        } else {
            self.counts.direct_miss_range.fetch_add(1, Relaxed);
            return;
        };
        if !Space::holds(addr, lock_len) || self.space.in_arena(addr) {
            self.counts.direct_miss_arena.fetch_add(1, Relaxed);
            return;
        }
        if mode == MODE_WRITE {
            // Wave 25B: Mathematically tear-free hardware-fence gate for `MODE_WRITE`.
            // Fails closed when no `GpuEpoch` is attached or when ANY in-flight GPU command list across
            // Direct, Async Compute, Frame-End, CopyOffload, or ACE BVH may still read `[addr, addr + lock_len)`.
            let Some(epoch) = self.space.gpu_epoch() else {
                self.counts.direct_miss_inflight.fetch_add(1, Relaxed);
                return;
            };
            let completed = epoch.completed();
            let current = epoch.current();
            let Some((last_read_epoch, persistent_views)) = self.space.gpu_read_state(addr, lock_len) else {
                self.counts.direct_miss_other.fetch_add(1, Relaxed);
                return;
            };
            let prev_unlock_epoch = self.last_unlock_epoch_of(object);
            if last_read_epoch > completed || prev_unlock_epoch > completed {
                self.counts.direct_miss_inflight.fetch_add(1, Relaxed);
                return;
            }
            if persistent_views != 0 && completed < current {
                self.counts.direct_miss_persistent.fetch_add(1, Relaxed);
                return;
            }
        }
        if !self.space.backed(addr, lock_len) && self.space.back(addr, lock_len).is_err() {
            self.counts.direct_miss_other.fetch_add(1, Relaxed);
            return;
        }
        let Some(wc_ptr) = self.contiguous_rebar_ptr(addr, lock_len) else {
            let n = self.counts.direct_miss_contig.fetch_add(1, Relaxed);
            if n < 8 {
                let tiles = ((addr + lock_len.max(1) - 1) / GRANULE) - (addr / GRANULE) + 1;
                tracing::info!(
                    n,
                    mode,
                    addr = format_args!("{addr:#x}"),
                    len = lock_len,
                    tiles,
                    off = addr % GRANULE,
                    flags = format_args!("{:#x}", s.flags),
                    "PC renderer: direct ReBAR miss[contig] shape"
                );
            }
            return;
        };
        let wc = wc_ptr as usize;
        // Shown-in-place coherent buffers map `pointer(addr) == addr`: keep CPU pointer as-is.
        if wc == from {
            self.counts.direct_miss_shown.fetch_add(1, Relaxed);
            return;
        }
        {
            let mut map = self.direct_locks.lock().unwrap_or_else(|e| e.into_inner());
            match map.get_mut(&(wc, object)) {
                Some(entry) => {
                    entry.count += 1;
                    entry.len = entry.len.max(lock_len);
                }
                None => {
                    map.insert((wc, object), DirectLock { orig_from: from, addr, len: lock_len, count: 1 });
                    self.direct_active.fetch_add(1, Release);
                }
            }
        }
        self.note_rebar_dirty(object, addr, lock_len);
        // SAFETY: `lock` is writable and `wc` is verified contiguous for `lock_len` bytes in mapped ReBAR VRAM.
        unsafe { (lock as *mut usize).write(wc) };
        self.counts.direct_locks.fetch_add(1, Relaxed);
    }

    /// The processor is through with writing, by the engine's record of its lock (before the engine's own function ends that).
    ///
    /// # Safety
    /// `lock` is a lock of the engine's (64 bytes), its object and the memory it hands out alive for the call.
    pub(crate) unsafe fn unlocked(&self, lock: usize) {
        const TO_READ: u8 = 1;
        // SAFETY: the caller's.
        let (from, object, mode) = unsafe { (get::<usize>(lock), get::<usize>(lock + 0x30), get::<u8>(lock + 0x3c)) };
        if from == 0 || object == 0 || mode == TO_READ {
            return;
        }
        if self.direct_active.load(Acquire) != 0 {
            let direct = {
                let mut map = self.direct_locks.lock().unwrap_or_else(|e| e.into_inner());
                let found = if let Some(entry) = map.get_mut(&(from, object)) {
                    let info = (entry.orig_from, entry.addr, entry.len);
                    entry.count -= 1;
                    let remove = entry.count == 0;
                    Some((info, remove))
                } else {
                    None
                };
                if let Some((info, remove)) = found {
                    if remove {
                        map.remove(&(from, object));
                        self.direct_active.fetch_sub(1, Release);
                    }
                    Some(info)
                } else {
                    None
                }
            };
            if let Some((orig_from, addr, len)) = direct {
                self.counts.unlock_modes[(mode as usize).min(15)].fetch_add(1, Relaxed);
                // Restore original system-RAM pointer before `O_UNLOCK` runs, flush Zen 4 WC buffers to ReBAR VRAM,
                // and bump `Space::stamp` so `Kept` invalidates any cached off-256B constant copies over `addr..addr+len`.
                // SAFETY: `lock` is writable; `_mm_sfence` orders prior WC writes before GPU consumption and the Release stamp.
                unsafe {
                    (lock as *mut usize).write(orig_from);
                    std::arch::x86_64::_mm_sfence();
                }
                self.space.mark_written(addr, len);
                if mode == MODE_WRITE
                    && let Some(ep) = self.space.gpu_epoch()
                {
                    self.note_unlock_epoch(object, ep.current());
                }
                self.counts.direct_unlocks.fetch_add(1, Relaxed);
                self.counts.direct_bytes.fetch_add(len, Relaxed);
                return;
            }
        }
        // SAFETY: the caller's.
        let s = unsafe { self.seen(object) };
        if self.space.in_arena(s.address) {
            self.space.in_place(s.address, s.len);
            return;
        }
        if s.texture() {
            // Rows of texels, which the card copies from where it has memory for them.
            // SAFETY: the caller's: the lock says how many bytes it handed out.
            let len = u64::from(unsafe { get::<u32>(lock + 0x18) });
            if len != 0 && self.space.backed(from as u64, len) {
                // SAFETY: the memory of the lock.
                unsafe { self.put(from as u64, from, len) };
            }
            return;
        }
        if s.len == 0 || !Space::holds(s.address, s.len) {
            return;
        }
        self.counts.unlock_modes[(mode as usize).min(15)].fetch_add(1, Relaxed);
        // SAFETY: the caller's: what was written, if the engine says it (from the first byte of the whole).
        let [begin, end] = unsafe { get::<[u64; 2]>(lock + 0x20) };
        let inside = s.flags & INSIDE != 0;
        let part = !inside && begin < end && end <= s.len;
        let (at, len) = if part { (begin, end - begin) } else { (0, s.len) };
        // (Inside another object's bytes the pointer says where.)
        let address = if inside { from as u64 } else { s.address };
        // Shown-in-place coherent buffers already live in GPU-visible title memory (`from == address`): zero copy needed.
        if from + at as usize == (address + at) as usize && self.space.is_shown_span(address + at, len) {
            self.counts.shown_unlocks.fetch_add(1, Relaxed);
            return;
        }
        let began = Instant::now();
        self.counts.unlocks.fetch_add(1, Relaxed);
        self.counts.parts.fetch_add(u64::from(part), Relaxed);
        // SAFETY: the memory of the lock, or the part of it that was written.
        unsafe { self.put(address + at, from + at as usize, len) };
        if mode == MODE_WRITE
            && let Some(ep) = self.space.gpu_epoch()
        {
            self.note_unlock_epoch(object, ep.current());
        }
        self.took(began);
    }

    /// The processor wrote a buffer's bytes without a lock (the engine's copies of vertices for its editor).
    ///
    /// # Safety
    /// As [`Self::created`].
    pub(crate) unsafe fn filled(&self, object: usize) {
        if self.rebar_dirty_may_hold(object) {
            let _ = self.clear_rebar_dirty(object);
            self.mark_readback_blacklisted(object);
        }
        if !self.books_may_hold(object) {
            return;
        }
        let held = self.books().by_object.get(&object).copied();
        if let Some((address, len)) = held {
            self.counts.filled.fetch_add(1, Relaxed);
            // SAFETY: the memory of a live buffer of the engine's.
            unsafe { self.put(address, address as usize, len) };
        }
    }

    /// The engine gives a buffer's memory up.
    pub(crate) fn released(&self, object: usize) {
        if self.let_go(object) {
            self.counts.gone.fetch_add(1, Relaxed);
        }
    }

    fn let_go(&self, object: usize) -> bool {
        self.clear_direct_state(object);
        if self.in_place_may_hold(object) {
            let both = {
                let mut map = self.in_place();
                let removed = map.remove(&object);
                if removed.is_some() {
                    self.in_place_buckets[object_bucket(object, IN_PLACE_BUCKETS - 1)].fetch_sub(1, Release);
                }
                removed
            };
            if let Some((address, len)) = both {
                self.space.no_longer(address, len);
            }
        }
        if !self.books_may_hold(object) {
            return false;
        }
        let held = {
            let mut b = self.books();
            let removed = b.remove(object);
            if removed.is_some() {
                self.books_buckets[object_bucket(object, BOOKS_BUCKETS - 1)].fetch_sub(1, Release);
            }
            removed
        };
        if let Some((address, len)) = held {
            self.space.let_go(address, len);
        }
        held.is_some()
    }

    /// Streamed memory goes back: the buffers that lie in it are gone, whatever becomes of their objects.
    pub(crate) fn streamed_out(&self, address: u64, len: u64) {
        let gone: Vec<(u64, u64)> = {
            let mut b = self.books();
            let objects: Vec<usize> = b.by_address.range((address, 0)..(address + len.max(1), 0)).map(|((_, object), _)| *object).collect();
            objects
                .into_iter()
                .filter_map(|o| {
                    self.clear_direct_state(o);
                    let removed = b.remove(o)?;
                    self.books_buckets[object_bucket(o, BOOKS_BUCKETS - 1)].fetch_sub(1, Release);
                    Some(removed)
                })
                .collect()
        };
        let both: Vec<_> = {
            let mut map = self.in_place();
            map.extract_if(|&o, (a, _)| {
                let drop_it = a.wrapping_sub(address) < len.max(1);
                if drop_it {
                    self.in_place_buckets[object_bucket(o, IN_PLACE_BUCKETS - 1)].fetch_sub(1, Release);
                }
                drop_it
            })
            .map(|(_, bytes)| bytes)
            .collect()
        };
        both.into_iter().for_each(|(address, len)| self.space.no_longer(address, len));
        self.counts.streamed_out.fetch_add(gone.len() as u64, Relaxed);
        for (address, len) in gone {
            self.space.let_go(address, len);
        }
    }

    /// Every buffer there is, by address: its bytes, bind and memory flags, whether the card reads the title's own memory there, and for those
    /// that are meant to be read there what the system says of that memory.
    ///
    /// # Safety
    /// The engine makes and releases no buffer meanwhile (else a line is wrong).
    pub(crate) unsafe fn all(&self) -> String {
        let meant = self.in_place().clone();
        let mut all: Vec<(u64, u64, usize, bool)> = self.books().by_object.iter().map(|(&o, &(a, len))| (a, len, o, false)).collect();
        all.extend(meant.into_iter().map(|(o, (a, len))| (a, len, o, true)));
        all.sort_unstable();
        let mut text = String::new();
        for (address, len, object, meant) in all {
            // SAFETY: the caller's: an object that is alive.
            let s = unsafe { Seen::at(object) };
            let there = self.space.pointer(address) == Some(address as *mut u8);
            text += &format!("{address:#x} +{len:#x} object {object:#x} bind {:#x} flags {:#x} {}", s.bind, s.flags, if there { "title" } else { "card" });
            if meant {
                let mut m = MEMORY_BASIC_INFORMATION::default();
                // SAFETY: a plain query into our own structure.
                unsafe { VirtualQuery(Some(address as *const _), &mut m, size_of_val(&m)) };
                text += &format!(
                    " MEANT allocation {:#x} region {:#x} +{:#x} protect {:#x} type {:#x}",
                    m.AllocationBase as usize, m.BaseAddress as usize, m.RegionSize, m.Protect.0, m.Type.0
                );
            }
            text.push('\n');
        }
        text
    }

    pub(crate) fn line(&self) -> String {
        let c = &self.counts;
        let n = |v: &AtomicU64| v.load(Relaxed);
        let held = self.books().by_object.len();
        let modes: Vec<String> = c
            .unlock_modes
            .iter()
            .enumerate()
            .filter_map(|(m, v)| {
                let count = n(v);
                (count != 0).then(|| format!("m{m}:{count}"))
            })
            .collect();
        let (miss_c, miss_a, miss_r, miss_s, miss_coh, miss_inf, miss_pers, miss_o) = (
            n(&c.direct_miss_contig),
            n(&c.direct_miss_arena),
            n(&c.direct_miss_range),
            n(&c.direct_miss_shown),
            n(&c.direct_miss_coherent),
            n(&c.direct_miss_inflight),
            n(&c.direct_miss_persistent),
            n(&c.direct_miss_other),
        );
        let mut diag = String::new();
        if !modes.is_empty() {
            diag.push_str(&format!(" modes[{}]", modes.join(",")));
        }
        let readbacks = n(&c.direct_readbacks);
        let shown_unlocks = n(&c.shown_unlocks);
        if shown_unlocks != 0 {
            diag.push_str(&format!(" shown_unlocks:{shown_unlocks}"));
        }
        if readbacks != 0 {
            diag.push_str(&format!(" readbacks:{readbacks}"));
        }
        if (miss_c | miss_a | miss_r | miss_s | miss_coh | miss_inf | miss_pers | miss_o) != 0 {
            diag.push_str(&format!(
                " miss[contig:{miss_c},arena:{miss_a},range:{miss_r},shown:{miss_s},coh:{miss_coh},inflight:{miss_inf},pers:{miss_pers},other:{miss_o}]"
            ));
        }
        format!(
            "buffers: {} made ({} shown in place, {} beside memory of the card's, {} in the frames' data, {} the card's alone, {} uninit skipped [{} MiB], {} without memory), {} gone, {} streamed out, {held} held; {} unlocks ({} of a part, {} direct ReBAR [{} MiB]{diag}), \
             {} filled; {} MiB copied, {:.1} ms; {:?}",
            n(&c.made),
            n(&c.shown),
            n(&c.beside),
            n(&c.framed),
            n(&c.pooled),
            n(&c.uninit_skipped),
            n(&c.uninit_skipped_bytes) >> 20,
            n(&c.nowhere),
            n(&c.gone),
            n(&c.streamed_out),
            n(&c.unlocks),
            n(&c.parts),
            n(&c.direct_unlocks),
            n(&c.direct_bytes) >> 20,
            n(&c.filled),
            n(&c.bytes) >> 20,
            n(&c.microseconds) as f64 / 1000.0,
            self.whys.lock().unwrap_or_else(|e| e.into_inner()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::testgpu::Gpu;
    use windows::Win32::System::Memory::{MEM_COMMIT, MEM_DECOMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};

    /// Memory at an address of the title's, for good.
    fn memory(at: usize, bytes: usize) -> usize {
        // SAFETY: a plain reservation of our own.
        let p = unsafe { VirtualAlloc(Some(at as *const _), bytes, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
        assert_eq!(p, at, "the place is free");
        p
    }

    fn put<T>(at: usize, value: T) {
        // SAFETY: memory of the test's.
        unsafe { (at as *mut T).write_unaligned(value) }
    }

    /// An engine's buffer: its bytes' address, count, stride, bind and memory flags.
    fn object(address: usize, count: u32, stride: u16, bind: u16, flags: u16) -> Box<[u64; 9]> {
        let o = Box::new([0u64; 9]);
        let at = o.as_ptr() as usize;
        put(at + 8, count);
        put(at + 0xc, stride);
        put(at + 0xe, bind);
        put(at + 0x10, flags);
        put(at + 0x18, address);
        o
    }

    fn lock(pointer: usize, object: usize, part: [u64; 2], mode: u8) -> Box<[u64; 8]> {
        let l = Box::new([0u64; 8]);
        let at = l.as_ptr() as usize;
        put(at, pointer);
        put(at + 0x20, part);
        put(at + 0x30, object);
        put(at + 0x3c, mode);
        l
    }

    #[test]
    fn bytes_with_a_page_missing_are_not_read() {
        const AT: usize = 0x9_4e00_0000;
        const BYTES: usize = 4 * GRANULE as usize;
        // Memory behind the first, the second and the fourth page.
        // SAFETY: plain reservations of our own.
        unsafe {
            assert_eq!(VirtualAlloc(Some(AT as *const _), BYTES, MEM_RESERVE, PAGE_READWRITE) as usize, AT, "the place is free");
            for page in [0, 1, 3] {
                assert!(!VirtualAlloc(Some((AT + page * GRANULE as usize) as *const _), GRANULE as usize, MEM_COMMIT, PAGE_READWRITE).is_null());
            }
        }
        let (at, page) = (AT as u64, GRANULE);
        for (from, len, there) in [
            (0, 1, true),
            (0, 2 * page, true),
            (page - 1, 2, true),
            (8, 2 * page - 8, true),
            (8, 2 * page - 7, false),
            (2 * page - 1, 1, true),
            (2 * page - 1, 2, false),
            (2 * page, 16, false),
            (page, 3 * page, false),
            (3 * page, page, true),
            (3 * page + 5, page, false),
        ] {
            assert_eq!(readable(at + from, len), there, "{from:#x} +{len:#x}");
        }
        assert!(!readable(0x10, 16));
    }

    #[test]
    fn the_card_has_what_the_processor_wrote_as_long_as_the_buffer_lives() {
        let Some(gpu) = Gpu::get() else { return };
        const AT: usize = 0x9_4000_0000;
        let m = memory(AT, 1 << 20);
        let space = Arc::new(Space::new(&gpu.device).expect("the space"));
        let (told, went) = (Arc::new(Mutex::new(Vec::new())), Arc::new(Mutex::new(Vec::new())));
        let buffers = Buffers::new(space.clone(), {
            let told = told.clone();
            Box::new(move |record| told.lock().unwrap().push(record))
        }, {
            let went = went.clone();
            Box::new(move |address, len| went.lock().unwrap().push((address, len)))
        });
        // SAFETY: the card's memory behind an address the test has backed.
        let on_card = |at: usize| unsafe { space.pointer(at as u64).expect("memory of the card's").cast::<u32>().read_unaligned() };
        let at = |o: &Box<[u64; 9]>| o.as_ptr() as usize;

        // Made with bytes in it, 20 of them rounded up to 32 (vertices).
        put(m + 0x100, [1u32, 2, 3, 4, 5]);
        let a = object(m + 0x100, 5, 4, 1, 0);
        // SAFETY: objects and locks of the test's, here and below.
        unsafe { buffers.created(at(&a)) };
        assert_eq!([0, 4, 16].map(|i| on_card(m + 0x100 + i)), [1, 2, 5]);
        assert_eq!(buffers.books().by_object[&at(&a)], ((m + 0x100) as u64, 32));
        // Written again, but the lock says only which part; then all of it; a lock to read changes nothing.
        put(m + 0x100, [10u32, 20, 30, 40, 50]);
        unsafe { buffers.unlocked(lock(m + 0x100, at(&a), [4, 12], 2).as_ptr() as usize) };
        assert_eq!([0, 4, 8, 12].map(|i| on_card(m + 0x100 + i)), [1, 20, 30, 4]);
        put(m + 0x100, [11u32, 21]);
        unsafe { buffers.unlocked(lock(m + 0x100, at(&a), [0, 0], 1).as_ptr() as usize) };
        assert_eq!(on_card(m + 0x100), 1);
        unsafe { buffers.unlocked(lock(m + 0x100, at(&a), [0, 0], 2).as_ptr() as usize) };
        assert_eq!([0, 4, 8].map(|i| on_card(m + 0x100 + i)), [11, 21, 30]);
        // Without a lock.
        put(m + 0x100, 12u32);
        unsafe { buffers.filled(at(&a)) };
        assert_eq!(on_card(m + 0x100), 12);

        // Memory both write is shown in place, if it was opened when it was new: nothing is copied, nothing is held.
        pieces::open_with(&gpu.device).expect("a device that opens memory");
        let new = pieces::new(1 << 20, 0).expect("a piece") + 0x2_0000;
        let b = object(new, 64, 4, 0, 2);
        unsafe { buffers.created(at(&b)) };
        put(new, 77u32);
        assert_eq!((on_card(new), space.pointer(new as u64).unwrap() as usize), (77, new));
        // Streamed memory was not: a copy when it is made and whenever the engine has filled it, and Windows gets the page back.
        let dents = object(m + 0x8_0000, 16, 4, 1, 2);
        put(m + 0x8_0000, 70u32);
        unsafe { buffers.created(at(&dents)) };
        put(m + 0x8_0000, 71u32);
        assert_eq!((space.is_shown((m + 0x8_0000) as u64), on_card(m + 0x8_0000)), (false, 70));
        unsafe { buffers.filled(at(&dents)) };
        assert_eq!((on_card(m + 0x8_0000), space.opened_by_address()), (71, 0));
        buffers.released(at(&dents));
        // SAFETY: memory of the test's that nobody has any more.
        unsafe { VirtualFree((m + 0x8_0000) as *mut _, 0x1_0000, MEM_DECOMMIT) }.expect("the page goes back");
        // Shown because a view of it came first: the buffer has the card's memory all the same, and who has views of it is told.
        let early = (m + 0x5_0000) as u64;
        assert_eq!(space.show(early, 64, Wants::Perhaps), Ok(true));
        let f = object(m + 0x5_0000, 16, 4, 0, 0);
        put(m + 0x5_0000, 8u32);
        unsafe { buffers.created(at(&f)) };
        assert_eq!((space.is_shown(early), on_card(m + 0x5_0000), std::mem::take(&mut *went.lock().unwrap())), (false, 8, vec![(early, 64)]));
        put(m + 0x5_0000, 9u32);
        assert_eq!(on_card(m + 0x5_0000), 8);
        buffers.released(at(&f));
        // The one both use goes, and nobody needs the title's memory there any more; made again it does.
        assert!(!space.may_go(new as u64));
        buffers.released(at(&b));
        assert!(space.may_go(new as u64));
        unsafe { buffers.created(at(&b)) };
        unsafe { buffers.created(at(&b)) };
        buffers.released(at(&b));
        assert!(space.may_go(new as u64) && went.lock().unwrap().is_empty());
        // Beside memory of the card's it gets a copy like the others.
        put(m + 0x200, 5u32);
        let c = object(m + 0x200, 4, 4, 0, 3);
        unsafe { buffers.created(at(&c)) };
        put(m + 0x200, 6u32);
        assert_eq!(on_card(m + 0x200), 5);
        unsafe { buffers.unlocked(lock(m + 0x200, at(&c), [0, 0], 2).as_ptr() as usize) };
        assert_eq!(on_card(m + 0x200), 6);

        // Constants: the record is passed on.
        let d = object(m + 0x3000, 4, 16, CONSTANTS, 0);
        put(at(&d) + 0x38, 0x1234usize);
        unsafe { buffers.created(at(&d)) };
        assert_eq!(*told.lock().unwrap(), [0x1234]);

        // Gone: by the engine's word, by streaming, and because the object was made again.
        let far = memory(AT + (32 << 20), 1 << 20);
        buffers.released(at(&a));
        buffers.released(at(&a));
        put(at(&d) + 0x18, far);
        unsafe { buffers.created(at(&d)) };
        assert_eq!(buffers.books().by_address.keys().copied().collect::<Vec<_>>(), [((m + 0x200) as u64, at(&c)), (far as u64, at(&d))]);
        assert!(space.backed(far as u64, 64));
        buffers.streamed_out(far as u64, 0x1000);
        assert_eq!(buffers.books().by_object.len(), 1);
        buffers.released(at(&d));
        // (The memory goes some frames later, and only what nobody holds.)
        (0..10).for_each(|_| space.frame());
        assert!(space.backed((m + 0x200) as u64, 16) && !space.backed(far as u64, 16));
        // An object whose memory cannot be read has some on the card all the same.
        let e = object(AT + (64 << 20), 4, 4, 0, 0);
        unsafe { buffers.created(at(&e)) };
        assert_eq!(buffers.whys.lock().unwrap().keys().cloned().collect::<Vec<_>>(), ["memory the processor cannot read"]);
        // One in the pool of the render targets has too, and there it is as it should be.
        let pool = memory::pool_range(1 << 20);
        let f = object(pool + 0x100, 4, 4, 0, 1);
        // SAFETY: an object of the test's.
        unsafe { buffers.created(at(&f)) };
        assert!(space.backed(pool as u64 + 0x100, 16) && memory::in_pool(pool as u64) && !memory::in_pool(pool as u64 + (1 << 20)));
        assert_eq!((buffers.whys.lock().unwrap().values().sum::<u64>(), buffers.counts.pooled.load(Relaxed)), (1, 1));
        // Counting bucket filters stay exact across every create, re-create, release, and streamed_out!
        let books_sum: u32 = buffers.books_buckets.iter().map(|b| b.load(Relaxed)).sum();
        let in_place_sum: u32 = buffers.in_place_buckets.iter().map(|b| b.load(Relaxed)).sum();
        assert_eq!(books_sum as usize, buffers.books().by_object.len(), "books bucket filter count must match map len");
        assert_eq!(in_place_sum as usize, buffers.in_place().len(), "in_place bucket filter count must match map len");
        // Unseen objects skip both global Mutexes cleanly via lock-free bucket filters.
        assert!(!buffers.books_may_hold(0xdead_beef));
        assert!(!buffers.in_place_may_hold(0xdead_beef));
        buffers.released(0xdead_beef);
        assert!(gpu.complaints().is_empty());
    }

    #[test]
    fn wave8_uninit_create_copies_by_default_and_mode5_lock_writes_directly_to_rebar() {
        assert!(flag_enabled(None));
        assert!(flag_enabled(Some("1")));
        assert!(!flag_enabled(Some("0")));
        assert!(!flag_enabled(Some("false")));
        assert!(!flag_enabled(Some("off")));
        assert!(!opt_in_enabled(None));
        assert!(opt_in_enabled(Some("1")));
        assert!(!opt_in_enabled(Some("0")));

        let Some(gpu) = Gpu::get() else { return };
        const AT: usize = 0x9_5800_0000;
        let m = memory(AT, 256 << 10);
        let space = Arc::new(Space::new(&gpu.device).expect("the space"));
        space.attach_gpu_epoch(Arc::new(super::super::space::GpuEpoch::new()));
        let buffers = Buffers::new(space.clone(), Box::new(|_| {}), Box::new(|_, _| {}));
        let at = |b: &Box<[u64; 9]>| b.as_ptr() as usize;
        let on_card = |addr: usize| {
            let (window, off) = space.place(addr as u64).expect("backed");
            u32::from_le_bytes(gpu.read_buffer(window, off, 4).try_into().unwrap())
        };

        // 1. Default (`DARNER_SKIP_UNINIT_CREATE` unset = OFF): `O_CREATE(NULL)` faithfully mirrors Xbox CPU bytes
        // into freshly zeroed VRAM so partial `O_UNLOCK` / sparse compute buffers never observe recycled VRAM garbage.
        put(m, 0xDEAD_BEEFu32);
        let uninit_obj = object(m, 64, 4, 0, 1);
        let bytes_before = buffers.counts.bytes.load(Relaxed);
        // SAFETY: live test object and committed memory.
        unsafe { buffers.created_with(at(&uninit_obj), false) };
        assert!(space.backed(m as u64, 256), "VRAM backing must still exist");
        assert!(buffers.counts.bytes.load(Relaxed) >= bytes_before + 256, "default uninit create must mirror CPU bytes");
        assert_eq!(buffers.counts.uninit_skipped.load(Relaxed), 0);
        assert_eq!(on_card(m), 0xDEAD_BEEF, "GPU must see exact CPU initial bytes");

        // 2. Coherent (`flags & 3 == 3`) non-shown mode 2 (`WRITE`) lock must NOT be redirected (stays on CPU RAM copy path).
        let coh_m2_obj = object(m + 0x1000, 64, 4, 0, 3);
        // SAFETY: live test object and committed memory.
        unsafe { buffers.created_with(at(&coh_m2_obj), false) };
        let l_mode2_coh = lock(m + 0x1000, at(&coh_m2_obj), [0, 0], MODE_WRITE);
        // SAFETY: live lock struct.
        unsafe { buffers.locked(l_mode2_coh.as_ptr() as usize) };
        assert_eq!(l_mode2_coh[0] as usize, m + 0x1000, "coherent mode 2 must keep CPU pointer");
        assert_eq!(buffers.direct_active.load(Acquire), 0);
        buffers.released(at(&coh_m2_obj));

        // 3. Mode 5 (`MODE_RING_APPEND`) lock redirects lock->ptr directly to contiguous ReBAR WC VRAM!
        let l_mode5 = lock(m, at(&uninit_obj), [0, 0], MODE_RING_APPEND);
        // SAFETY: live lock struct.
        unsafe { buffers.locked(l_mode5.as_ptr() as usize) };
        let wc_ptr = l_mode5[0] as usize;
        assert_ne!(wc_ptr, m, "mode 5 must redirect to mapped ReBAR WC pointer");
        assert_eq!(buffers.direct_active.load(Acquire), 1);
        assert_eq!(buffers.counts.direct_locks.load(Relaxed), 1);
        // Engine writes directly through lock->ptr (without touching system RAM `m`!) and calls unlock:
        put(wc_ptr, 0xCAFE_BABEu32);
        let copies_before = buffers.counts.bytes.load(Relaxed);
        // SAFETY: live lock struct.
        unsafe { buffers.unlocked(l_mode5.as_ptr() as usize) };
        assert_eq!(l_mode5[0] as usize, m, "unlocked must restore original CPU pointer before O_UNLOCK");
        assert_eq!(buffers.direct_active.load(Acquire), 0);
        assert_eq!(buffers.counts.direct_unlocks.load(Relaxed), 1);
        assert_eq!(buffers.counts.bytes.load(Relaxed), copies_before, "direct ReBAR unlock must do 0 memcpy bytes");
        assert_eq!(on_card(m), 0xCAFE_BABE, "GPU must see bytes written straight to ReBAR WC VRAM");
        buffers.released(at(&uninit_obj));
        assert!(gpu.complaints().is_empty());
    }

    #[test]
    fn wave18_rebar_direct_lock_handles_suboffset_inside_and_mode_histogram() {
        assert_eq!(parse_direct_modes(None), 1 << MODE_RING_APPEND);
        assert_eq!(parse_direct_modes(Some("0x20")), 1 << MODE_RING_APPEND);
        assert_eq!(parse_direct_modes(Some("0x24")), (1 << 5) | (1 << 2));
        assert_eq!(parse_direct_modes(Some("32")), 1 << 5);

        let Some(gpu) = Gpu::get() else { return };
        const AT: usize = 0x9_5c00_0000;
        let m = memory(AT, 256 << 10);
        let space = Arc::new(Space::new(&gpu.device).expect("the space"));
        // Intentionally omit `space.attach_gpu_epoch(...)` here so 1b verifies MODE_WRITE fails closed without a live GpuEpoch!
        let buffers = Buffers::new(space.clone(), Box::new(|_| {}), Box::new(|_, _| {}));
        let at = |b: &Box<[u64; 9]>| b.as_ptr() as usize;
        let on_card = |addr: usize| {
            let (window, off) = space.place(addr as u64).expect("backed");
            u32::from_le_bytes(gpu.read_buffer(window, off, 4).try_into().unwrap())
        };

        // 1. Sub-offset mode-5 lock inside a 16 KiB buffer (`from = m + 0x1000`): redirects straight to ReBAR WC VRAM
        //    AND bumps `Space::stamp()` on unlock so `Kept` never serves stale constant copies!
        let ring_obj = object(m, 4096, 4, 0, 1);
        // SAFETY: live test object & committed memory.
        unsafe { buffers.created_with(at(&ring_obj), false) };
        let sub_from = m + 0x1000;
        let stamp_before = space.stamp(sub_from as u64, 256);
        let l_sub = lock(sub_from, at(&ring_obj), [0, 0], MODE_RING_APPEND);
        // SAFETY: live lock struct.
        unsafe { buffers.locked(l_sub.as_ptr() as usize) };
        let wc_sub = l_sub[0] as usize;
        assert_ne!(wc_sub, sub_from, "sub-offset mode 5 lock must redirect to ReBAR WC pointer");
        put(wc_sub, 0x1357_9BDFu32);
        let copied_before = buffers.counts.bytes.load(Relaxed);
        // SAFETY: live lock struct.
        unsafe { buffers.unlocked(l_sub.as_ptr() as usize) };
        assert_eq!(l_sub[0] as usize, sub_from, "original sub-offset CPU pointer must be restored");
        assert_eq!(buffers.counts.bytes.load(Relaxed), copied_before, "sub-offset direct lock must do 0 memcpy");
        assert_ne!(space.stamp(sub_from as u64, 256), stamp_before, "direct ReBAR unlock must advance Space::stamp()");
        assert_eq!(on_card(sub_from), 0x1357_9BDF, "GPU must see bytes written at sub-offset");

        // 1b. Default modes keep non-coherent `MODE_WRITE` (`m2`) on the safe CPU RAM copy path (no shadow-RAM bypass!).
        let l_m2_default = lock(m, at(&ring_obj), [0, 0], MODE_WRITE);
        // SAFETY: live lock struct.
        unsafe { buffers.locked(l_m2_default.as_ptr() as usize) };
        assert_eq!(l_m2_default[0] as usize, m, "default direct modes must keep MODE_WRITE on safe CPU RAM copy path");

        // 2. `INSIDE` (`0x2040`) sub-buffer mode-5 lock (even before explicit `created`): backs & redirects to ReBAR!
        let inside_addr = m + 0x2_0000;
        let inside_obj = object(m, 64, 4, 0, INSIDE | 1);
        let l_inside = lock(inside_addr, at(&inside_obj), [0, 0], MODE_RING_APPEND);
        // SAFETY: live lock struct.
        unsafe { buffers.locked(l_inside.as_ptr() as usize) };
        let wc_inside = l_inside[0] as usize;
        assert_ne!(wc_inside, inside_addr, "INSIDE mode 5 lock must back and redirect to ReBAR WC pointer");
        put(wc_inside, 0x2468_ACE0u32);
        // SAFETY: live lock struct.
        unsafe { buffers.unlocked(l_inside.as_ptr() as usize) };
        assert_eq!(l_inside[0] as usize, inside_addr);
        assert_eq!(on_card(inside_addr), 0x2468_ACE0);

        // 3. Coherent (`flags & 3 == 3`) non-shown `mode == 5` buffer (streamed/beside ring backed in ReBAR VRAM):
        //    must redirect directly to ReBAR WC pointer instead of rejecting via `s.coherent()`!
        let coh_addr = m + 0x3_0000;
        let coh_obj = object(coh_addr, 64, 4, 0, 3);
        // SAFETY: live test object & committed memory (not in `pieces`, so `created_with` backs it in ReBAR VRAM).
        unsafe { buffers.created_with(at(&coh_obj), false) };
        let l_coh = lock(coh_addr, at(&coh_obj), [0, 0], MODE_RING_APPEND);
        // SAFETY: live lock struct.
        unsafe { buffers.locked(l_coh.as_ptr() as usize) };
        let wc_coh = l_coh[0] as usize;
        assert_ne!(wc_coh, coh_addr, "coherent non-shown mode 5 buffer must redirect to ReBAR WC pointer");
        put(wc_coh, 0xCAFE_1234u32);
        // SAFETY: live lock struct.
        unsafe { buffers.unlocked(l_coh.as_ptr() as usize) };
        assert_eq!(l_coh[0] as usize, coh_addr);
        assert_eq!(on_card(coh_addr), 0xCAFE_1234);

        // 4. Normal mode-2 unlock + histogram in `Buffers::line()`.
        put(m + 0x200, 0x55AA_33CCu32);
        let l_m2 = lock(m, at(&ring_obj), [0x200, 0x204], 2);
        // SAFETY: live lock struct.
        unsafe { buffers.unlocked(l_m2.as_ptr() as usize) };
        assert_eq!(buffers.counts.unlock_modes[5].load(Relaxed), 3);
        assert_eq!(buffers.counts.unlock_modes[2].load(Relaxed), 1);
        let summary = buffers.line();
        assert!(summary.contains("modes[m2:1,m5:3]"), "expected mode histogram in Buffers::line(): {summary}");
        buffers.released(at(&coh_obj));
        buffers.released(at(&ring_obj));
        assert!(gpu.complaints().is_empty());
    }

    #[test]
    fn wave19_mode2_rebar_direct_lock_moved_struct_readback_sync_and_benchmark() {
        let Some(gpu) = Gpu::get() else { return };
        const AT: usize = 0x9_6000_0000;
        const BUF_BYTES: usize = 256 << 10;
        let m = memory(AT, 2 * BUF_BYTES);
        let space = Arc::new(Space::new(&gpu.device).expect("the space"));
        space.attach_gpu_epoch(Arc::new(super::super::space::GpuEpoch::new()));
        let buffers = Buffers::new(space.clone(), Box::new(|_| {}), Box::new(|_, _| {}));
        let at = |b: &Box<[u64; 9]>| b.as_ptr() as usize;
        let on_card = |addr: usize| {
            let (window, off) = space.place(addr as u64).expect("backed");
            u32::from_le_bytes(gpu.read_buffer(window, off, 4).try_into().unwrap())
        };

        // 1. Explicit opt-in `DARNER_REBAR_DIRECT_MODES=0x24` non-coherent (`flags = 1`) mode 2 lock redirects to
        //    contiguous ReBAR WC VRAM, survives 64B struct move (`+0x133654c`), and advances `Space::stamp()`!
        const OPT_IN_M2: u16 = (1 << MODE_RING_APPEND) | (1 << MODE_WRITE);
        put(m, 0x1111_2222u32);
        let obj = object(m, (BUF_BYTES / 4) as u32, 4, 1, 1);
        // SAFETY: live test object & committed memory.
        unsafe { buffers.created_with(at(&obj), false) };
        let stamp_before = space.stamp(m as u64, BUF_BYTES as u64);
        let l_stack = lock(m, at(&obj), [0, 0], MODE_WRITE);
        // SAFETY: live lock struct.
        unsafe { buffers.locked_with_modes(l_stack.as_ptr() as usize, OPT_IN_M2) };
        let wc = l_stack[0] as usize;
        assert_ne!(wc, m, "opt-in non-coherent mode 2 must redirect straight to ReBAR WC VRAM");
        assert_eq!(buffers.direct_active.load(Acquire), 1);
        // Engine writes via `lock->ptr` (never touching CPU RAM `m`!) then copies the 64B lock struct to a new address!
        put(wc, 0xA5A5_5A5Au32);
        put(wc + BUF_BYTES - 4, 0xDEAD_C0DEu32);
        let l_moved = Box::new(*l_stack);
        assert_ne!(l_moved.as_ptr() as usize, l_stack.as_ptr() as usize);
        let copied_before = buffers.counts.bytes.load(Relaxed);
        // SAFETY: moved 64B lock struct unlocked at its new address.
        unsafe { buffers.unlocked(l_moved.as_ptr() as usize) };
        assert_eq!(l_moved[0] as usize, m, "moved lock struct must match by (wc, object) and restore orig_from");
        assert_eq!(buffers.direct_active.load(Acquire), 0, "direct_locks must not leak on moved struct");
        assert_eq!(buffers.counts.bytes.load(Relaxed), copied_before, "direct mode 2 unlock must copy 0 bytes");
        assert_ne!(space.stamp(m as u64, BUF_BYTES as u64), stamp_before, "direct mode 2 unlock must advance Space::stamp()");
        assert_eq!(on_card(m), 0xA5A5_5A5A);
        assert_eq!(on_card(m + BUF_BYTES - 4), 0xDEAD_C0DE);

        // 2. Subsequent `mode == 1` (`TO_READ`) lock automatically syncs VRAM -> CPU RAM bit-exact and blacklists `obj`!
        let l_read = lock(m, at(&obj), [0, 0], 1);
        // SAFETY: live CPU memory at `m`.
        unsafe { buffers.locked_with_modes(l_read.as_ptr() as usize, OPT_IN_M2) };
        assert_eq!(unsafe { get::<u32>(m) }, 0xA5A5_5A5A, "TO_READ must sync direct VRAM bytes back to CPU RAM");
        assert_eq!(unsafe { get::<u32>(m + BUF_BYTES - 4) }, 0xDEAD_C0DE);
        assert_eq!(buffers.counts.direct_readbacks.load(Relaxed), 1);
        // Next mode 2 lock on this blacklisted object stays on CPU RAM copy path even under opt-in `0x24`.
        let l_after = lock(m, at(&obj), [0, 0], MODE_WRITE);
        // SAFETY: live lock struct.
        unsafe { buffers.locked_with_modes(l_after.as_ptr() as usize, OPT_IN_M2) };
        assert_eq!(l_after[0] as usize, m, "readback-blacklisted object must stay on CPU RAM path");
        buffers.released(at(&obj));

        // 3. Real silicon throughput benchmark (100 x 256 KiB = 25.6 MiB == 1 live GTA VI frame of m2 uploads):
        //    compare legacy double-copy (CPU staging memcpy -> RAM -> Space::write) vs Wave 19A single-pass direct ReBAR.
        let src = vec![0x3Cu8; BUF_BYTES];
        let bench_addr = m + BUF_BYTES;
        let bench_obj = object(bench_addr, (BUF_BYTES / 4) as u32, 4, 1, 1);
        // SAFETY: live test object & committed memory.
        unsafe { buffers.created_with(at(&bench_obj), false) };
        const ITERS: usize = 100;
        let t_legacy = Instant::now();
        for _ in 0..ITERS {
            // SAFETY: non-overlapping 256 KiB staging -> CPU RAM -> VRAM copy.
            unsafe {
                std::ptr::copy_nonoverlapping(src.as_ptr(), bench_addr as *mut u8, BUF_BYTES);
                buffers.put(bench_addr as u64, bench_addr, BUF_BYTES as u64);
            }
        }
        let legacy_ms = t_legacy.elapsed().as_secs_f64() * 1000.0;

        let t_direct = Instant::now();
        for _ in 0..ITERS {
            let l = lock(bench_addr, at(&bench_obj), [0, 0], MODE_WRITE);
            // SAFETY: direct ReBAR single-pass write + zero-copy unlock.
            unsafe {
                buffers.locked_with_modes(l.as_ptr() as usize, OPT_IN_M2);
                let dst = l[0] as *mut u8;
                debug_assert_ne!(dst as usize, bench_addr);
                std::ptr::copy_nonoverlapping(src.as_ptr(), dst, BUF_BYTES);
                buffers.unlocked(l.as_ptr() as usize);
            }
        }
        let direct_ms = t_direct.elapsed().as_secs_f64() * 1000.0;
        println!(
            "wave19 m2 25.6 MiB upload bench ({ITERS} x 256 KiB): legacy double-copy = {legacy_ms:.2} ms ({:.1} GiB/s), direct ReBAR = {direct_ms:.2} ms ({:.1} GiB/s), speedup = {:.2}x",
            (ITERS * BUF_BYTES) as f64 / (legacy_ms / 1000.0) / (1u64 << 30) as f64,
            (ITERS * BUF_BYTES) as f64 / (direct_ms / 1000.0) / (1u64 << 30) as f64,
            legacy_ms / direct_ms.max(0.001),
        );
        assert_eq!(on_card(bench_addr), 0x3C3C_3C3C);
        assert_eq!(on_card(bench_addr + BUF_BYTES - 4), 0x3C3C_3C3C);
        buffers.released(at(&bench_obj));
        assert!(gpu.complaints().is_empty());
    }

    /// Wave 25B tear-free fence-gated `MODE_WRITE` (`m2`) Direct ReBAR proof on live RX 6950 XT silicon:
    /// 1) In-flight explicit GPU read (`last_read_epoch > completed`) -> safe CPU staging fallback (`direct_miss_inflight`).
    /// 2) Live persistent bindless descriptor while GPU lists are in flight -> safe CPU staging fallback (`direct_miss_persistent`).
    /// 3) Hardware fence completion (`completed >= last_read_epoch`) -> zero-copy direct ReBAR + `_mm_sfence` + `Space::mark_written`.
    /// 4) Real D3D12 `Submission` end-to-end proof: live open/submitted list blocks `m2`, hardware `land()` unlocks zero-copy `m2`.
    #[test]
    fn wave25_mode2_fence_gated_rebar_blocks_inflight_and_allows_completed() {
        use super::super::recorder::Lists;
        use super::super::space::GpuEpoch;
        use super::super::submit::Submission;

        let Some(gpu) = Gpu::get() else { return };
        const AT: usize = 0x9_6800_0000;
        const BUF_BYTES: usize = 128 << 10;
        let m = memory(AT, 2 * BUF_BYTES);
        let space = Arc::new(Space::new(&gpu.device).expect("the space"));
        let epoch = Arc::new(GpuEpoch::new());
        space.attach_gpu_epoch(epoch.clone());
        let buffers = Buffers::new(space.clone(), Box::new(|_| {}), Box::new(|_, _| {}));
        let at = |b: &Box<[u64; 9]>| b.as_ptr() as usize;
        let on_card = |addr: usize| {
            let (window, off) = space.place(addr as u64).expect("backed");
            u32::from_le_bytes(gpu.read_buffer(window, off, 4).try_into().unwrap())
        };

        const OPT_IN_M2: u16 = (1 << MODE_RING_APPEND) | (1 << MODE_WRITE);
        put(m, 0x1111_1111u32);
        let obj = object(m, (BUF_BYTES / 4) as u32, 4, 1, 1);
        // SAFETY: live test object & committed memory.
        unsafe { buffers.created_with(at(&obj), false) };
        assert_eq!(on_card(m), 0x1111_1111);

        // 0) Default `DARNER_REBAR_DIRECT_MODES` (`0x20`) keeps `MODE_WRITE` on CPU RAM staging even when `GpuEpoch` is idle.
        let l_def = lock(m, at(&obj), [0, 0], MODE_WRITE);
        // SAFETY: live lock struct.
        unsafe { buffers.locked(l_def.as_ptr() as usize) };
        assert_eq!(l_def[0] as usize, m, "default 0x20 must keep MODE_WRITE on CPU RAM staging path");

        // 1) Simulate an in-flight GPU command list reading `[m, m + BUF_BYTES)` at epoch 1 (`completed == 0`) under opt-in `0x24`.
        let ep1 = epoch.begin();
        assert_eq!(ep1, 1);
        space.note_gpu_read(m as u64, BUF_BYTES as u64);
        let l_inflight = lock(m, at(&obj), [0, 0], MODE_WRITE);
        // SAFETY: live lock struct.
        unsafe { buffers.locked_with_modes(l_inflight.as_ptr() as usize, OPT_IN_M2) };
        assert_eq!(l_inflight[0] as usize, m, "in-flight GPU read MUST force staging fallback (0% tearing risk)");
        assert_eq!(buffers.counts.direct_miss_inflight.load(Relaxed), 1);
        // CPU writes to RAM while in flight: live VRAM must stay untouched (`0x1111_1111`) until unlock!
        put(m, 0x2222_2222u32);
        assert_eq!(on_card(m), 0x1111_1111, "live GPU VRAM must NOT be torn while CPU writes to staging RAM");
        // SAFETY: live lock struct.
        unsafe { buffers.unlocked(l_inflight.as_ptr() as usize) };
        assert_eq!(on_card(m), 0x2222_2222, "staging unlock must upload cleanly");
        assert_eq!(buffers.counts.direct_unlocks.load(Relaxed), 0);

        // 2) Retire epoch 1 (`completed = 1`), then open epoch 2 on another list while a persistent bindless view covers `m`.
        epoch.advance_completed(ep1);
        let ep2 = epoch.begin();
        assert_eq!(ep2, 2);
        let first_g = (m as u64 / GRANULE) as u32;
        space.add_persistent_view(first_g, 2);
        let l_pers = lock(m, at(&obj), [0, 0], MODE_WRITE);
        // SAFETY: live lock struct.
        unsafe { buffers.locked_with_modes(l_pers.as_ptr() as usize, OPT_IN_M2) };
        assert_eq!(l_pers[0] as usize, m, "live persistent bindless view with in-flight GPU work MUST fall back to staging");
        assert_eq!(buffers.counts.direct_miss_persistent.load(Relaxed), 1);
        space.sub_persistent_view(first_g, 2);

        // 3) Retire epoch 2 (`completed = 2`): now GPU is confirmed done reading `m` -> zero-copy Direct ReBAR under opt-in `0x24`!
        epoch.advance_completed(ep2);
        let stamp_before = space.stamp(m as u64, BUF_BYTES as u64);
        let copied_before = buffers.counts.bytes.load(Relaxed);
        let l_ok = lock(m, at(&obj), [0, 0], MODE_WRITE);
        // SAFETY: live lock struct.
        unsafe { buffers.locked_with_modes(l_ok.as_ptr() as usize, OPT_IN_M2) };
        let wc = l_ok[0] as usize;
        assert_ne!(wc, m, "completed GPU fence MUST enable zero-copy direct ReBAR on MODE_WRITE");
        put(wc, 0x3333_3333u32);
        // SAFETY: live lock struct.
        unsafe { buffers.unlocked(l_ok.as_ptr() as usize) };
        assert_eq!(l_ok[0] as usize, m, "original CPU pointer must be restored on unlock");
        assert_eq!(buffers.counts.direct_unlocks.load(Relaxed), 1);
        assert_eq!(buffers.counts.bytes.load(Relaxed), copied_before, "direct ReBAR unlock must copy 0 bytes");
        assert_ne!(space.stamp(m as u64, BUF_BYTES as u64), stamp_before, "direct ReBAR unlock must advance Space::stamp()");
        assert_eq!(on_card(m), 0x3333_3333);
        buffers.released(at(&obj));

        // 4) Real D3D12 `Submission` end-to-end hardware-fence integration proof!
        let m2 = m + BUF_BYTES;
        let space2 = Arc::new(Space::new(&gpu.device).expect("space2"));
        let lists = Submission::new(&gpu.device, gpu.queue.clone(), space2.mapper().clone()).expect("Submission::new");
        space2.attach_gpu_epoch(lists.gpu_epoch().expect("Submission must expose GpuEpoch"));
        let buffers2 = Buffers::new(space2.clone(), Box::new(|_| {}), Box::new(|_, _| {}));
        put(m2, 0x4444_4444u32);
        let obj2 = object(m2, (BUF_BYTES / 4) as u32, 4, 1, 1);
        // SAFETY: live test object & committed memory.
        unsafe { buffers2.created_with(at(&obj2), false) };
        // Open a real D3D12 command list on `Submission` and mark `m2` as read by it -> MUST block `m2` direct ReBAR!
        let open = lists.open(false).expect("Submission::open");
        space2.note_gpu_read(m2 as u64, BUF_BYTES as u64);
        let l_live_block = lock(m2, at(&obj2), [0, 0], MODE_WRITE);
        // SAFETY: live lock struct.
        unsafe { buffers2.locked_with_modes(l_live_block.as_ptr() as usize, OPT_IN_M2) };
        assert_eq!(l_live_block[0] as usize, m2, "open Submission list must block MODE_WRITE direct ReBAR");
        // Retire the command list (`waste` calls `give_back` -> `refresh_completed_epoch`!) -> MUST allow direct ReBAR!
        lists.waste(open);
        let l_live_ok = lock(m2, at(&obj2), [0, 0], MODE_WRITE);
        // SAFETY: live lock struct.
        unsafe { buffers2.locked_with_modes(l_live_ok.as_ptr() as usize, OPT_IN_M2) };
        let wc2 = l_live_ok[0] as usize;
        assert_ne!(wc2, m2, "retired Submission epoch must unlock zero-copy MODE_WRITE direct ReBAR");
        put(wc2, 0x5555_5555u32);
        // SAFETY: live lock struct.
        unsafe { buffers2.unlocked(l_live_ok.as_ptr() as usize) };
        let (win2, off2) = space2.place(m2 as u64).expect("backed");
        assert_eq!(u32::from_le_bytes(gpu.read_buffer(win2, off2, 4).try_into().unwrap()), 0x5555_5555);
        buffers2.released(at(&obj2));

        let said = gpu.complaints();
        assert!(said.is_empty(), "D3D12 debug complaints on Wave 25B fence-gated m2 ReBAR: {}", said.join(" | "));
    }
}
