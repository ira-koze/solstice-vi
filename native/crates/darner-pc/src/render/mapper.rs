//! The queue that puts memory behind the card's addresses ([`Mapper`]).
//!
//! `UpdateTileMappings` is work of a queue, done some 0.1 ms after it was asked for. Nobody waits for it here: the processor writes through a
//! heap's own address, and what the card does at the new place stands in lists that are submitted later. So whoever submits lists lets their
//! queue wait on the card for what was mapped until then ([`Mapper::before`]), which as a rule is done long before.
//!
//! To ask the queue takes 20 to 40 microseconds, for one tile or for a hundred, and to be told when it is done as long again. When a street comes into sight
//! a thousand buffers do, all at once. So what is asked for is only written down ([`Mapper::map`]), and goes to the queue in one go: a moment later, by a
//! thread that does nothing else ([`Mapper::work`]). Whoever submits lists does not stand still for that thread: a queue may wait for a value of the fence
//! that nobody has asked for yet. So it only wakes the thread. (Ported from TrustNo1/Darner `6decdd9d`, GPL-3.0-or-later.)
use std::collections::BinaryHeap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::AcqRel, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
use windows::core::Interface;

use crate::d3d::err;

/// Tiles in a row: where they lie in the buffer, which of the heap's they are, and how many.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Row {
    pub(super) to: u32,
    pub(super) from: u32,
    pub(super) tiles: u32,
}

/// So long others may come with the first, before the thread goes to the queue with them, unless lists are submitted ([`Pending::wanted`]).
const GATHER: Duration = Duration::from_micros(200);

/// A row as it was asked for.
struct Asked {
    buffer: ID3D12Resource,
    heap: Option<ID3D12Heap>,
    row: Row,
}

/// What the queue has not been told yet.
struct Pending {
    rows: Vec<Asked>,
    /// The fence is given this behind them.
    value: u64,
    /// The thread that goes to the queue sleeps until somebody wakes it.
    asleep: bool,
    /// The card waits for them: the thread goes at once.
    wanted: bool,
}

/// Reusable per-call scratch vectors held under `Mapper::telling` to avoid 4 heap allocations per `UpdateTileMappings`.
#[derive(Default)]
struct CallScratch {
    starts: Vec<D3D12_TILED_RESOURCE_COORDINATE>,
    sizes: Vec<D3D12_TILE_REGION_SIZE>,
    from: Vec<u32>,
    tiles: Vec<u32>,
}

/// See the module.
pub(crate) struct Mapper {
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    pending: Mutex<Pending>,
    /// There is something for the thread.
    some: Condvar,
    /// (One batch after the other, and the fence's values go up; owns reusable `UpdateTileMappings` scratch arrays.)
    telling: Mutex<CallScratch>,
    /// Somebody is in [`Mapper::work`].
    works: AtomicBool,
    /// Highest fence value containing any live mapping that graphics/compute lists must wait for (`unmap_retired` does not bump this).
    asked_gen: AtomicU64,
    /// Cached highest completed value observed on `self.fence` for lock-free [`Self::before`] fast path.
    done_cached: AtomicU64,
    /// Per-queue FIFO watermark: `(queue_raw_ptr, highest_waited_fence_value)` so repeated [`Self::before`]
    /// calls on the same queue for an already-waited fence value skip redundant kernel `queue.Wait` calls.
    queue_waits: [(AtomicUsize, AtomicU64); 8],
    /// The last value the queue was asked for.
    told: AtomicU64,
    calls: AtomicU64,
    asked: AtomicU64,
    waits: AtomicU64,
}

// SAFETY: D3D12 queues and fences are free-threaded.
unsafe impl Send for Mapper {}
// SAFETY: as above.
unsafe impl Sync for Mapper {}

/// The calls that come to the same as `rows` one after the other, each a buffer (by some number), a heap (0: none) and the row: of each place in a buffer
/// only what it shows in the end, and all of one buffer and one heap in one call. With each call the number of one of its rows.
///
/// Interval-sweep coalescer (`O(R log R)` in row count `R`, zero per-tile expansion even for 256-tile `16 MiB` rows):
/// splits overlapping writes per buffer across elementary coordinate endpoints, selects the latest write (`max n`) on each
/// elementary span, groups by `(buffer, heap)`, and merges adjacent runs back into maximal contiguous [`Row`]s.
fn calls(rows: &[(usize, usize, Row)]) -> Vec<(usize, Vec<Row>)> {
    let mut by_buf: Vec<(usize, usize, usize, Row)> = rows
        .iter()
        .enumerate()
        .filter(|(_, (_, _, r))| r.tiles > 0)
        .map(|(n, &(buf, heap, r))| (buf, r.to as usize, n, Row { from: if heap == 0 { 0 } else { r.from }, ..r }))
        .collect();
    if by_buf.is_empty() {
        return Vec::new();
    }
    by_buf.sort_unstable_by_key(|&(buf, to, _, _)| (buf, to));

    // Surviving non-overlapping `(buffer, heap, to, n, from, tiles)` spans.
    let mut spans: Vec<(usize, usize, u32, usize, u32, u32)> = Vec::with_capacity(by_buf.len());
    let mut pts: Vec<u32> = Vec::new();
    // Max-heap by `n` (latest row wins): `(n, end_to, heap, orig_to, orig_from)`.
    let mut active: BinaryHeap<(usize, u32, usize, u32, u32)> = BinaryHeap::new();

    for group in by_buf.chunk_by(|a, b| a.0 == b.0) {
        let buf = group[0].0;
        pts.clear();
        pts.reserve(group.len() * 2);
        for &(_, _, _, r) in group {
            pts.push(r.to);
            pts.push(r.to + r.tiles);
        }
        pts.sort_unstable();
        pts.dedup();
        active.clear();
        let mut idx = 0usize;
        for pair in pts.windows(2) {
            let (start, end) = (pair[0], pair[1]);
            while idx < group.len() && group[idx].3.to == start {
                let n = group[idx].2;
                let r = group[idx].3;
                active.push((n, r.to + r.tiles, rows[n].1, r.to, r.from));
                idx += 1;
            }
            while active.peek().is_some_and(|&(_, end_to, ..)| end_to <= start) {
                active.pop();
            }
            if let Some(&(n, _, heap, orig_to, orig_from)) = active.peek() {
                let from = if heap == 0 { 0 } else { orig_from + (start - orig_to) };
                spans.push((buf, heap, start, n, from, end - start));
            }
        }
    }

    spans.sort_unstable_by_key(|&(buf, heap, to, ..)| (buf, heap, to));
    let mut out = Vec::new();
    for call_spans in spans.chunk_by(|a, b| a.0 == b.0 && a.1 == b.1) {
        let nothing = call_spans[0].1 == 0;
        let first_n = call_spans[0].3;
        let mut merged: Vec<Row> = Vec::with_capacity(call_spans.len());
        for &(_, _, to, _, from, tiles) in call_spans {
            if let Some(prev) = merged.last_mut()
                && prev.to + prev.tiles == to
                && (nothing || prev.from + prev.tiles == from)
            {
                prev.tiles += tiles;
            } else {
                merged.push(Row { to, from: if nothing { 0 } else { from }, tiles });
            }
        }
        out.push((first_n, merged));
    }
    out
}

impl Mapper {
    pub(crate) fn new(device: &ID3D12Device) -> Result<Arc<Mapper>, String> {
        // SAFETY: plain creations.
        let (queue, fence) = unsafe {
            let desc = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_COPY, ..Default::default() };
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&desc).map_err(err("the mapping queue"))?;
            (queue, device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err("the mapping fence"))?)
        };
        let made = Arc::new(Mapper {
            queue,
            fence,
            pending: Mutex::new(Pending { rows: Vec::new(), value: 1, asleep: false, wanted: false }),
            some: Condvar::new(),
            telling: Mutex::new(CallScratch::default()),
            works: AtomicBool::new(false),
            asked_gen: AtomicU64::new(0),
            done_cached: AtomicU64::new(0),
            queue_waits: std::array::from_fn(|_| (AtomicUsize::new(0), AtomicU64::new(0))),
            told: AtomicU64::new(0),
            calls: AtomicU64::new(0),
            asked: AtomicU64::new(0),
            waits: AtomicU64::new(0),
        });
        #[cfg(test)]
        tests::ALL.lock().unwrap_or_else(|e| e.into_inner()).push((Interface::as_raw(device) as usize, Arc::downgrade(&made)));
        Ok(made)
    }

    fn pending(&self) -> MutexGuard<'_, Pending> {
        self.pending.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Shows tiles of a heap in a reserved buffer, for lists that are submitted from now on. Without a heap nothing is there: it reads as noughts, and what
    /// is written there is lost.
    pub(super) fn map(&self, buffer: &ID3D12Resource, heap: Option<&ID3D12Heap>, rows: &[Row]) {
        if rows.is_empty() {
            return;
        }
        self.map_many(&[(buffer, heap, rows)]);
    }

    /// Atomically enqueues multiple `(buffer, heap, rows)` batches under one lock and one worker wake,
    /// preventing a multi-heap/multi-window buffer map from splitting mid-batch across two `UpdateTileMappings` signals.
    pub(super) fn map_many(&self, batches: &[(&ID3D12Resource, Option<&ID3D12Heap>, &[Row])]) {
        let total: usize = batches.iter().map(|b| b.2.len()).sum();
        if total == 0 {
            return;
        }
        let mut p = self.pending();
        p.rows.reserve(total);
        for &(buffer, heap, rows) in batches {
            p.rows.extend(rows.iter().map(|&row| Asked { buffer: buffer.clone(), heap: heap.cloned(), row }));
        }
        let value = p.value;
        let asleep = std::mem::take(&mut p.asleep);
        drop(p);
        self.asked_gen.fetch_max(value, Release);
        self.asked.fetch_add(total as u64, Relaxed);
        if asleep {
            self.some.notify_one();
        }
    }

    /// Enqueues NULL unmaps for retired idle heaps (`Space::nothing_leads_to`, `>= 306` frames unused).
    /// Executes in FIFO order on the mapping queue so `Space::past()` (`sent() <= done()`) waits before releasing
    /// the `ID3D12Heap`, without bumping `asked_gen` or stalling graphics queues with unnecessary `queue.Wait`s.
    pub(super) fn unmap_retired(&self, batches: &[(&ID3D12Resource, &[Row])]) {
        let total: usize = batches.iter().map(|b| b.1.len()).sum();
        if total == 0 {
            return;
        }
        let mut p = self.pending();
        p.rows.reserve(total);
        for &(buffer, rows) in batches {
            p.rows.extend(rows.iter().map(|&row| Asked { buffer: buffer.clone(), heap: None, row }));
        }
        let asleep = std::mem::take(&mut p.asleep);
        drop(p);
        self.asked.fetch_add(total as u64, Relaxed);
        if asleep {
            self.some.notify_one();
        }
    }

    /// Everything mapped so far is so once the fence has come to this value ([`Self::done`]).
    pub(super) fn sent(&self) -> u64 {
        let p = self.pending();
        p.value - u64::from(p.rows.is_empty())
    }

    /// Tells the queue of what it does not know yet.
    pub(super) fn tell(&self) -> Result<(), String> {
        let mut scratch = self.telling.lock().unwrap_or_else(|e| e.into_inner());
        let (asked, value) = {
            let mut p = self.pending();
            if p.rows.is_empty() {
                return Ok(());
            }
            p.value += 1;
            p.wanted = false;
            (std::mem::take(&mut p.rows), p.value - 1)
        };
        let heap = |a: &Asked| a.heap.as_ref().map_or(0, |h| h.as_raw() as usize);
        let rows: Vec<_> = asked.iter().map(|a| (a.buffer.as_raw() as usize, heap(a), a.row)).collect();
        for (n, rows) in calls(&rows) {
            self.call(&mut scratch, &asked[n].buffer, asked[n].heap.as_ref(), &rows);
        }
        // SAFETY: our queue and fence.
        let done = unsafe { self.queue.Signal(&self.fence, value) }.map_err(err("the mapping's signal"));
        self.told.store(value, Release);
        done
    }

    fn call(&self, scratch: &mut CallScratch, buffer: &ID3D12Resource, heap: Option<&ID3D12Heap>, rows: &[Row]) {
        scratch.starts.clear();
        scratch.sizes.clear();
        scratch.from.clear();
        scratch.tiles.clear();
        let mut all = 0u32;
        for r in rows {
            scratch.starts.push(D3D12_TILED_RESOURCE_COORDINATE { X: r.to, ..Default::default() });
            scratch.sizes.push(D3D12_TILE_REGION_SIZE { NumTiles: r.tiles, ..Default::default() });
            scratch.from.push(r.from);
            scratch.tiles.push(r.tiles);
            all += r.tiles;
        }
        let nothing = D3D12_TILE_RANGE_FLAG_NULL;
        let (ranges, flags, from, tiles) = match heap {
            Some(_) => (rows.len() as u32, None, Some(scratch.from.as_ptr()), scratch.tiles.as_ptr()),
            None => (1, Some(&raw const nothing), None, &raw const all),
        };
        // SAFETY: tiles inside the caller's buffer and heap; `scratch` arrays have length `rows.len()` and live for the call.
        unsafe {
            self.queue.UpdateTileMappings(
                buffer,
                rows.len() as u32,
                Some(scratch.starts.as_ptr()),
                Some(scratch.sizes.as_ptr()),
                heap,
                ranges,
                flags,
                from,
                Some(tiles),
                D3D12_TILE_MAPPING_FLAG_NONE,
            );
        }
        self.calls.fetch_add(1, Relaxed);
    }

    /// Goes to the queue with what is asked for, a moment after the first, until the process ends. (Where nobody is in here that happens when lists are
    /// submitted.)
    pub(crate) fn work(&self) {
        /// (Whoever submits lists does it again if the thread ends after all.)
        struct Works<'a>(&'a AtomicBool);
        impl Drop for Works<'_> {
            fn drop(&mut self) {
                self.0.store(false, Release);
            }
        }
        // SAFETY: this thread. (The card stands still for what it does, and that is short: it goes before the engine's threads, which spin.)
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
        self.works.store(true, Release);
        let _works = Works(&self.works);
        loop {
            let mut p = self.pending();
            while p.rows.is_empty() {
                p.asleep = true;
                p = self.some.wait(p).unwrap_or_else(|e| e.into_inner());
            }
            p.asleep = false;
            drop(self.some.wait_timeout_while(p, GATHER, |p| !p.wanted).unwrap_or_else(|e| e.into_inner()));
            if let Err(why) = self.tell() {
                // (The device is gone. Whoever submits lists says so.)
                tracing::warn!(why, "PC renderer: no memory is put behind the card's addresses");
                std::thread::sleep(Duration::from_secs(5));
            }
        }
    }

    /// How far the card is. (One that is gone says it is through with everything.)
    pub(super) fn done(&self) -> u64 {
        // SAFETY: a plain query.
        let d = unsafe { self.fence.GetCompletedValue() };
        if d != u64::MAX {
            self.done_cached.fetch_max(d, Release);
        }
        d
    }

    /// Waits until everything asked for so far is done: before a buffer or a heap of it goes.
    pub(super) fn settle(&self) {
        let _ = self.tell();
        let n = self.told.load(Acquire);
        if self.done() < n {
            // SAFETY: our fence; without an event the call returns when it has come so far.
            let _ = unsafe { self.fence.SetEventOnCompletion(n, Default::default()) };
            let _ = self.done();
        }
    }

    /// Ensures every mapping up to `need` has been handed (or woken for handoff) to the mapping queue.
    fn hurried(&self, need: u64) -> Result<u64, String> {
        if !self.works.load(Acquire) {
            if self.told.load(Acquire) < need {
                self.tell()?;
            }
            return Ok(need.min(self.told.load(Acquire)));
        }
        if self.told.load(Acquire) >= need {
            return Ok(need);
        }
        let mut p = self.pending();
        if p.rows.is_empty() || p.value > need {
            return Ok(need);
        }
        // (Awake it may be in its moment, or on its way with those before.)
        let first = !std::mem::replace(&mut p.wanted, true);
        p.asleep = false;
        drop(p);
        if first {
            self.some.notify_one();
        }
        Ok(need)
    }

    /// Lock-free read of the highest mapping fence value already waited on by `queue`.
    #[inline]
    fn queue_waited(&self, queue: &ID3D12CommandQueue) -> u64 {
        let key = queue.as_raw() as usize;
        for (slot_q, slot_v) in &self.queue_waits {
            let cur = slot_q.load(Acquire);
            if cur == key {
                return slot_v.load(Acquire);
            }
            if cur == 0 {
                break;
            }
        }
        0
    }

    /// Records that `queue` has issued `queue.Wait(&self.fence, n)` (or observed `done >= n`).
    #[inline]
    fn note_queue_waited(&self, queue: &ID3D12CommandQueue, n: u64) {
        let key = queue.as_raw() as usize;
        for (slot_q, slot_v) in &self.queue_waits {
            let cur = slot_q.load(Acquire);
            if cur == key {
                slot_v.fetch_max(n, Release);
                return;
            }
            if cur == 0 {
                match slot_q.compare_exchange(0, key, AcqRel, Acquire) {
                    Ok(_) => {
                        slot_v.fetch_max(n, Release);
                        return;
                    }
                    Err(other) if other == key => {
                        slot_v.fetch_max(n, Release);
                        return;
                    }
                    Err(_) => continue,
                }
            }
        }
    }

    /// Lists sent to `queue` from now on find all live memory that was asked for before.
    pub(crate) fn before(&self, queue: &ID3D12CommandQueue) -> Result<(), String> {
        // When no background `pc-mapping` thread is running (unit tests / fallback), flush all pending rows
        // (including retired unmaps) synchronously before submitting.
        if !self.works.load(Acquire) {
            self.tell()?;
            let n = self.told.load(Acquire);
            if n <= self.queue_waited(queue) || self.done() >= n {
                return Ok(());
            }
            self.waits.fetch_add(1, Relaxed);
            // SAFETY: a queue of the same device; the signal for `n` is on ours already.
            unsafe { queue.Wait(&self.fence, n) }.map_err(err("a wait for mappings"))?;
            self.note_queue_waited(queue, n);
            return Ok(());
        }
        let need = self.asked_gen.load(Acquire);
        if need <= self.done_cached.load(Acquire) || need <= self.queue_waited(queue) {
            return Ok(());
        }
        if self.done() >= need {
            return Ok(());
        }
        let n = self.hurried(need)?;
        if self.done() >= n {
            return Ok(());
        }
        self.waits.fetch_add(1, Relaxed);
        // SAFETY: a queue of the same device; the signal for the value is on ours already, or the thread that puts it there is on its way. (A device that
        // is gone lets nobody wait.)
        unsafe { queue.Wait(&self.fence, n) }.map_err(err("a wait for mappings"))?;
        self.note_queue_waited(queue, n);
        Ok(())
    }

    pub(crate) fn line(&self) -> String {
        let n = |v: &AtomicU64| v.load(Relaxed);
        format!("mappings: {} rows in {} calls behind {} signals; a queue waited for them {} times", n(&self.asked), n(&self.calls), n(&self.told), n(&self.waits))
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::sync::Weak;

    use super::super::space::buffer_desc;
    use super::super::testgpu::Gpu;
    use super::*;

    /// Every mapper there is, with its device.
    pub(super) static ALL: Mutex<Vec<(usize, Weak<Mapper>)>> = Mutex::new(Vec::new());

    /// The tests' lists run on queues of their own. Those wait for the mappers of their device, as the renderer's do for theirs.
    pub(in super::super) fn before(device: &ID3D12Device, queue: &ID3D12CommandQueue) {
        let mut all = ALL.lock().unwrap_or_else(|e| e.into_inner());
        all.retain(|(_, m)| m.strong_count() > 0);
        for m in all.iter().filter(|(d, _)| *d == device.as_raw() as usize).filter_map(|(_, m)| m.upgrade()) {
            m.before(queue).expect("a wait");
        }
    }

    #[test]
    fn many_rows_become_few_calls() {
        let row = |to, from, tiles| Row { to, from, tiles };
        // Two buffers, three heaps. Neighbours become one row, however they were asked for.
        let asked = [(1, 7, row(5, 30, 1)), (1, 8, row(9, 0, 1)), (2, 7, row(5, 1, 1)), (1, 7, row(4, 29, 1)), (1, 7, row(6, 31, 2)), (1, 7, row(20, 3, 1))];
        assert_eq!(calls(&asked), [(3, vec![row(4, 29, 4), row(20, 3, 1)]), (1, vec![row(9, 0, 1)]), (2, vec![row(5, 1, 1)])]);
        // The last word on a place counts, also where it is in the middle of a row, and that nothing is there.
        let asked = [(1, 7, row(10, 0, 8)), (1, 0, row(12, 0, 3)), (1, 9, row(13, 5, 1)), (1, 0, row(17, 0, 1)), (1, 0, row(18, 0, 1))];
        let told = [(1, vec![row(12, 0, 1), row(14, 0, 1), row(17, 0, 2)]), (0, vec![row(10, 0, 2), row(15, 5, 2)]), (2, vec![row(13, 5, 1)])];
        assert_eq!(calls(&asked), told);
        // Large 256-tile contiguous and adjacent 1-tile rows coalesce into one single 256-tile row without per-tile expansion.
        let many_single: Vec<(usize, usize, Row)> = (0..64u32).map(|i| (1, 7, row(100 + i, i, 1))).collect();
        assert_eq!(calls(&many_single), [(0, vec![row(100, 0, 64)])]);
        assert_eq!(calls(&[(1, 7, row(0, 0, 128)), (1, 7, row(128, 128, 128))]), [(0, vec![row(0, 0, 256)])]);
        assert!(calls(&[]).is_empty());
    }

    #[test]
    fn many_rows_at_once_lie_where_they_should_and_go_again() {
        const TILE: u64 = 65536;
        let Some(gpu) = Gpu::get() else { return };
        let m = Mapper::new(&gpu.device).expect("a mapper");
        // SAFETY: plain creations.
        let (buffer, heap) = unsafe {
            let mut buffer: Option<ID3D12Resource> = None;
            gpu.device.CreateReservedResource(&buffer_desc(64 * TILE, D3D12_RESOURCE_FLAG_NONE), D3D12_RESOURCE_STATE_COMMON, None, &mut buffer).unwrap();
            let desc = D3D12_HEAP_DESC {
                SizeInBytes: 16 * TILE,
                Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
                ..Default::default()
            };
            let mut heap: Option<ID3D12Heap> = None;
            gpu.device.CreateHeap(&desc, &mut heap).unwrap();
            (buffer.unwrap(), heap.unwrap())
        };
        assert_eq!((m.sent(), m.done()), (0, 0), "nothing was mapped so far");
        // Tiles 0..3 at 40, 8 and 9 at 2, and tile 1 a second time at 63.
        let row = |to, from, tiles| Row { to, from, tiles };
        m.map(&buffer, Some(&heap), &[row(40, 0, 3), row(2, 8, 2), row(63, 1, 1)]);
        let n = m.sent();
        assert_eq!((n, m.done(), m.told.load(Relaxed)), (1, 0, 0), "it is only written down");
        for (tile, byte) in [(40u64, 1u8), (41, 2), (42, 3), (2, 4), (3, 5)] {
            gpu.write_buffer(&buffer, tile * TILE + 100, &[byte; 4]);
        }
        assert!(m.done() >= n && m.sent() == n, "lists have run since");
        let seen = |tile: u64| gpu.read_buffer(&buffer, tile * TILE + 100, 4)[0];
        assert_eq!([40, 41, 42, 2, 3, 63, 0].map(seen), [1, 2, 3, 4, 5, 2, 0]);
        m.map(&buffer, None, &[row(41, 0, 2), row(2, 0, 1)]);
        assert!(m.sent() > n);
        assert_eq!([40, 41, 42, 2, 3, 63].map(seen), [1, 0, 0, 0, 5, 2]);
        // In one go what counts is what was asked for last: 41 shows the fourth tile and 40 nothing. And `settle` goes to the queue itself.
        m.map(&buffer, Some(&heap), &[row(41, 1, 1), row(40, 1, 1)]);
        m.map(&buffer, None, &[row(40, 0, 2)]);
        m.map(&buffer, Some(&heap), &[row(41, 9, 1)]);
        let (n, before) = (m.sent(), m.calls.load(Relaxed));
        m.settle();
        assert_eq!((m.done(), m.sent(), m.calls.load(Relaxed) - before), (n, n, 2));
        assert_eq!([40, 41, 3].map(seen), [0, 5, 5]);
        // A thread that does nothing else takes it there soon.
        let worker = m.clone();
        std::thread::spawn(move || worker.work());
        for tile in 0..20 {
            m.map(&buffer, Some(&heap), &[row(10, tile % 4, 1)]);
            let (n, since) = (m.sent(), std::time::Instant::now());
            while m.done() < n {
                assert!(since.elapsed() < Duration::from_secs(5), "nobody went");
                std::thread::yield_now();
            }
        }
        // While it goes, lists are submitted without standing behind it, and find what they should. (All of it, whether it was told already or not.)
        assert!(m.works.load(Relaxed));
        for turn in 0..50u32 {
            let telling = m.telling.lock().unwrap();
            m.map(&buffer, Some(&heap), &[row(10, turn % 4, 1)]);
            let n = m.sent();
            m.before(&gpu.queue).expect("a wait");
            assert!(m.sent() == n && m.done() < n, "nobody could go to the queue");
            drop(telling);
            gpu.write_buffer(&buffer, 10 * TILE + 200, &[turn as u8 + 1; 4]);
            assert!(m.done() >= n);
            m.map(&buffer, Some(&heap), &[row(11, turn % 4, 1)]);
            assert_eq!(gpu.read_buffer(&buffer, 11 * TILE + 200, 4)[0], turn as u8 + 1);
        }
        println!("{}", m.line());
        let said = gpu.complaints();
        assert!(said.is_empty(), "{said:?}");
    }

    #[test]
    fn wave16_unmap_retired_and_lock_free_before_avoid_spurious_queue_waits() {
        const TILE: u64 = 65536;
        let Some(gpu) = Gpu::get() else { return };
        let m = Mapper::new(&gpu.device).expect("a mapper");
        let worker = m.clone();
        std::thread::spawn(move || worker.work());
        // Wait for worker flag to go live.
        while !m.works.load(Acquire) {
            std::thread::yield_now();
        }
        // SAFETY: plain reserved buffer + heap.
        let (buffer, heap) = unsafe {
            let mut buffer: Option<ID3D12Resource> = None;
            gpu.device.CreateReservedResource(&buffer_desc(16 * TILE, D3D12_RESOURCE_FLAG_NONE), D3D12_RESOURCE_STATE_COMMON, None, &mut buffer).unwrap();
            let desc = D3D12_HEAP_DESC {
                SizeInBytes: 8 * TILE,
                Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
                ..Default::default()
            };
            let mut heap: Option<ID3D12Heap> = None;
            gpu.device.CreateHeap(&desc, &mut heap).unwrap();
            (buffer.unwrap(), heap.unwrap())
        };
        let row = |to, from, tiles| Row { to, from, tiles };
        // Live map via `map_many` bumps `asked_gen` and settles cleanly.
        m.map_many(&[(&buffer, Some(&heap), &[row(0, 0, 4)]), (&buffer, Some(&heap), &[row(4, 4, 4)])]);
        m.settle();
        let waits_before = m.waits.load(Relaxed);
        // Repeated `before()` calls with no new mappings take lock-free fast path (0 waits).
        for _ in 0..100 {
            m.before(&gpu.queue).expect("fast before");
        }
        assert_eq!(m.waits.load(Relaxed), waits_before);
        // Hold `telling` so `unmap_retired` stays pending; `before()` MUST NOT stall or emit a queue.Wait!
        let guard = m.telling.lock().unwrap();
        m.unmap_retired(&[(&buffer, &[row(0, 0, 8)])]);
        let retired_sent = m.sent();
        m.before(&gpu.queue).expect("before ignores retired unmap");
        assert_eq!(m.waits.load(Relaxed), waits_before, "retired heap unmap must not stall graphics queue");
        drop(guard);
        m.settle();
        assert!(m.done() >= retired_sent, "settle/done still waits for retired unmap before heap drop");
        let said = gpu.complaints();
        assert!(said.is_empty(), "{said:?}");
    }

    #[test]
    fn wave17_per_queue_watermark_elides_duplicate_queue_waits() {
        const TILE: u64 = 65536;
        let Some(gpu) = Gpu::get() else { return };
        let m = Mapper::new(&gpu.device).expect("a mapper");
        let worker = m.clone();
        std::thread::spawn(move || worker.work());
        while !m.works.load(Acquire) {
            std::thread::yield_now();
        }
        // SAFETY: plain reserved buffer, heap, and second direct queue.
        let (buffer, heap, queue2) = unsafe {
            let mut buffer: Option<ID3D12Resource> = None;
            gpu.device.CreateReservedResource(&buffer_desc(16 * TILE, D3D12_RESOURCE_FLAG_NONE), D3D12_RESOURCE_STATE_COMMON, None, &mut buffer).unwrap();
            let desc = D3D12_HEAP_DESC {
                SizeInBytes: 8 * TILE,
                Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
                ..Default::default()
            };
            let mut heap: Option<ID3D12Heap> = None;
            gpu.device.CreateHeap(&desc, &mut heap).unwrap();
            let qdesc = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() };
            let q2: ID3D12CommandQueue = gpu.device.CreateCommandQueue(&qdesc).unwrap();
            (buffer.unwrap(), heap.unwrap(), q2)
        };
        let row = |to, from, tiles| Row { to, from, tiles };
        // Hold `telling` so the pending fence stays in flight while multiple flushes call `before()`.
        let guard = m.telling.lock().unwrap();
        m.map(&buffer, Some(&heap), &[row(0, 0, 4)]);
        let w0 = m.waits.load(Relaxed);
        m.before(&gpu.queue).expect("first wait on queue 1");
        assert_eq!(m.waits.load(Relaxed), w0 + 1, "first before() on queue 1 waits once");
        for _ in 0..10 {
            m.before(&gpu.queue).expect("duplicate before on queue 1");
        }
        assert_eq!(m.waits.load(Relaxed), w0 + 1, "repeated before() on same FIFO queue for same gen must elide redundant Wait");
        // A distinct queue still needs its own Wait for the same fence value.
        m.before(&queue2).expect("first wait on queue 2");
        assert_eq!(m.waits.load(Relaxed), w0 + 2, "distinct queue must still wait once");
        m.before(&queue2).expect("duplicate before on queue 2");
        assert_eq!(m.waits.load(Relaxed), w0 + 2, "duplicate wait on queue 2 is also elided");
        drop(guard);
        m.settle();
        let said = gpu.complaints();
        assert!(said.is_empty(), "{said:?}");
    }

    #[test]
    fn wave26_2_multi_region_unit_tiles_map_and_unmap_cleanly_on_live_gpu() {
        const TILE: u64 = 65536;
        let Some(gpu) = Gpu::get() else { return };
        let _ = gpu.complaints();
        let m = Mapper::new(&gpu.device).expect("mapper");
        // SAFETY: plain reserved buffer + heap.
        let (buffer, heap) = unsafe {
            let mut buffer: Option<ID3D12Resource> = None;
            gpu.device.CreateReservedResource(&buffer_desc(16 * TILE, D3D12_RESOURCE_FLAG_NONE), D3D12_RESOURCE_STATE_COMMON, None, &mut buffer).unwrap();
            let desc = D3D12_HEAP_DESC {
                SizeInBytes: 8 * TILE,
                Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
                ..Default::default()
            };
            let mut heap: Option<ID3D12Heap> = None;
            gpu.device.CreateHeap(&desc, &mut heap).unwrap();
            (buffer.unwrap(), heap.unwrap())
        };
        let row = |to, from, tiles| Row { to, from, tiles };
        // Disjoint 1-tile regions (`NumResourceRegions = 4`, all `tiles == 1`) exercise explicit `pResourceRegionSizes`.
        m.map(&buffer, Some(&heap), &[row(1, 0, 1), row(4, 2, 1), row(9, 5, 1), row(14, 7, 1)]);
        for (tile, val) in [(1u64, 0x11u8), (4, 0x44), (9, 0x99), (14, 0xEE)] {
            gpu.write_buffer(&buffer, tile * TILE + 64, &[val; 4]);
        }
        let read = |t: u64| gpu.read_buffer(&buffer, t * TILE + 64, 4)[0];
        assert_eq!([1, 4, 9, 14, 2].map(read), [0x11, 0x44, 0x99, 0xEE, 0]);
        // Disjoint 1-tile NULL unmaps.
        m.unmap_retired(&[(&buffer, &[row(4, 0, 1), row(14, 0, 1)])]);
        m.settle();
        assert_eq!([1, 4, 9, 14].map(read), [0x11, 0, 0x99, 0]);
        let said = gpu.complaints();
        assert!(said.is_empty(), "{said:?}");
    }
}
