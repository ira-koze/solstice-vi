//! The card's time of our lists, by what they do (`DARNER_PC_RENDER_TIMES`: 1 by programs of dispatches and by targets of draws, 2 by programs of
//! draws too; `DARNER_GPU_PROFILE=1` aliases level 2 and writes a ranked Top-25 GPU table + `queue_idle` report to `gpu-profile.txt` in the log
//! directory; without either there is no clock, and nothing of it is done). `DARNER_PC_RENDER_TIMES_NAMED=<n>`: so many kinds are named.
//!
//! A list takes a timestamp of the card's wherever the kind of its work changes, and one at its end. When the card is through with it
//! ([`super::submit`] knows), the time between two of them is added to what the work was. Nothing waits for a timestamp. Work of two kinds that
//! overlaps on the card counts for the later one, and a queue's time holds whatever the other queue's work took from it.
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock, RwLock};

use windows::Win32::Graphics::Direct3D12::*;

use super::recorder::Open;
use crate::d3d::err;

/// Timestamps of a list at most: what comes behind the last but one counts for the kind before. (1024 gives headroom for granular RT sub-buckets,
/// depth-twin copies, and per-program draw marks without truncating long lists; only allocated when the clock is enabled.)
const MARKS: usize = 1024;
/// Lists that have some, by their number.
const LISTS: usize = 2048;
/// Kinds a report names, on the graphics queue and on the compute queue.
const NAMED: [usize; 2] = [36, 14];
/// Rows shown in the ranked Top-25 GPU profile table.
const TOP_N: usize = 25;

/// The end of a list: what goes back to its layout between lists.
pub(crate) const HOME: u64 = 1;
pub(crate) const COPIES: u64 = 2;
pub(crate) const CLEARS: u64 = 3;
pub(crate) const ASIDE: u64 = 4;
#[allow(dead_code)]
pub(crate) const STRUCTURES: u64 = 5;
/// Granular ray-tracing structure sub-buckets (split out of [`STRUCTURES`]).
pub(crate) const RT_UNPACK: u64 = 6;
pub(crate) const RT_POSITIONS: u64 = 7;
pub(crate) const RT_INSTANCES: u64 = 8;
pub(crate) const RT_BLAS_UPDATE: u64 = 9;
pub(crate) const RT_BLAS_BUILD: u64 = 10;
pub(crate) const RT_TLAS_BUILD: u64 = 11;
pub(crate) const RT_COMPACT: u64 = 12;
/// Upscaler and depth-twin copy sub-buckets.
pub(crate) const FSR_CLEAN: u64 = 13;
pub(crate) const FSR_UPSCALE: u64 = 14;
pub(crate) const DEPTH_TWIN_COPY: u64 = 15;

/// Monotonic per-`Clock` ID for thread-local known-kind caching (prevents ABA collisions across unit-test `Clock` instances).
static NEXT_CLOCK_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
    /// Per-thread cache of `(clock_id, kind)` already registered in `Clock::names`, eliminating global
    /// `RwLock::read()` cacheline ping-pong across all 8 parallel recording threads on every draw/dispatch mark.
    static SEEN_KINDS: RefCell<HashSet<(u64, u64)>> = RefCell::new(HashSet::with_capacity(512));
}

/// Default frame-sampling stride when `DARNER_GPU_PROFILE=1` is enabled (1 sampled frame in every 8 = ~38 frames
/// per 300-frame reporting window). Cuts GPU `EndQuery(TIMESTAMP)` + `ResolveQueryData` packets and CPU `mark_draw`
/// work by 87.5% while preserving full live Top-25 + Pass Breakdown accuracy. Set `DARNER_GPU_PROFILE=full` or
/// `DARNER_GPU_PROFILE_STRIDE=1` (or `DARNER_PC_RENDER_TIMES=2`) to profile every single frame.
const DEFAULT_PROFILE_STRIDE: u64 = 8;

pub(crate) struct Clock {
    id: u64,
    heap: ID3D12QueryHeap,
    answers: ID3D12Resource,
    /// The answers, for the processor.
    seen: usize,
    /// Ticks of a millisecond.
    rate: f64,
    /// Profile 1 in every `stride` frames (`1` = every frame).
    stride: u64,
    /// True while the current frame is being sampled (`stride == 1` or `frame_seq % stride == 0`).
    active: AtomicBool,
    /// Monotonic frame counter driving sampling cadence.
    frame_seq: AtomicU64,
    sums: Mutex<Sums>,
    names: RwLock<HashMap<u64, String>>,
}

/// One complete per-kind timing entry from [`Clock::finish_window`], covering 100% of observed GPU kinds.
pub(crate) struct KindTiming {
    pub(crate) queue: usize,
    pub(crate) ms: f64,
    pub(crate) calls: f64,
    pub(crate) name: String,
}

/// Complete, untruncated per-window GPU timing snapshot handed off to [`super::hooks::gpu_profile`]
/// so the pass breakdown accounts for 100% of graphics busy time and separates concurrent ACE compute.
pub(crate) struct WindowBreakdown {
    table_hash: u64,
    pub(crate) frames: u64,
    pub(crate) gfx_busy_ms: f64,
    pub(crate) gfx_span_ms: f64,
    pub(crate) gfx_idle_ms: f64,
    pub(crate) cmp_busy_ms: f64,
    pub(crate) cmp_span_ms: f64,
    pub(crate) cmp_idle_ms: f64,
    pub(crate) kinds: Vec<KindTiming>,
}

static LAST_WINDOW: Mutex<Option<WindowBreakdown>> = Mutex::new(None);

fn fnv64(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Takes the complete untruncated [`WindowBreakdown`] matching `(table, frames)`, if one was just
/// produced by [`Clock::finish_window`]. Synthetic tables in unit tests miss `table_hash` cleanly.
pub(crate) fn take_window_for_table(table: &str, frames: u64) -> Option<WindowBreakdown> {
    let hash = fnv64(table.as_bytes());
    let mut slot = lock(&LAST_WINDOW);
    if slot.as_ref().is_some_and(|w| w.frames == frames && w.table_hash == hash) {
        slot.take()
    } else {
        None
    }
}

/// One completed profiling window: single-line summary plus ranked Top-25 table.
pub(crate) struct Report {
    pub(crate) line: String,
    pub(crate) table: String,
    pub(crate) frames: u64,
}

/// Since the last report.
#[derive(Default)]
struct Sums {
    frames: u64,
    /// Sampled frames actually timed in this window (equals `frames` when `stride == 1`).
    sampled_frames: u64,
    queues: [Queue; 2],
    /// Ticks and stretches of a kind, by queue.
    kinds: HashMap<(usize, u64), (u64, u64)>,
    /// Lists beyond [`LISTS`].
    without: u64,
}

#[derive(Default, Clone, Copy)]
struct Queue {
    first: u64,
    last: u64,
    first_frame: u64,
    last_frame: u64,
    busy: u64,
    lists: u64,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Clock {
    pub(crate) fn new(device: &ID3D12Device) -> Result<Clock, String> {
        Self::new_with_stride(device, 1)
    }

    pub(crate) fn new_with_stride(device: &ID3D12Device, stride: u64) -> Result<Clock, String> {
        let count = (MARKS * LISTS) as u32;
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
        let desc = super::space::buffer_desc(u64::from(count) * 8, D3D12_RESOURCE_FLAG_NONE);
        // SAFETY: plain creations; the descriptions live for the calls. The buffer stays mapped as long as it lives.
        unsafe {
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()).map_err(err("a queue to ask"))?;
            let rate = queue.GetTimestampFrequency().map_err(err("the card's clock"))? as f64 / 1000.0;
            let mut marks: Option<ID3D12QueryHeap> = None;
            let of = D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: count, NodeMask: 0 };
            device.CreateQueryHeap(&of, &mut marks).map_err(err("timestamps"))?;
            let mut answers: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut answers)
                .map_err(err("room for timestamps"))?;
            let (heap, answers) = (marks.ok_or("no timestamps")?, answers.ok_or("no room for timestamps")?);
            let mut seen = std::ptr::null_mut();
            answers.Map(0, None, Some(&mut seen)).map_err(err("timestamps for the processor"))?;
            Ok(Clock {
                id: NEXT_CLOCK_ID.fetch_add(1, Relaxed),
                heap,
                answers,
                seen: seen as usize,
                rate,
                stride: stride.max(1),
                active: AtomicBool::new(true),
                frame_seq: AtomicU64::new(0),
                sums: Mutex::default(),
                names: RwLock::default(),
            })
        }
    }

    /// True while the current frame is being sampled (always `true` when `stride == 1`).
    #[inline(always)]
    pub(crate) fn active(&self) -> bool {
        self.active.load(Relaxed)
    }

    /// What is recorded from here on is work of this kind; `name` says what that is, the first time.
    pub(crate) fn mark(&self, open: &mut Open, kind: u64, name: impl FnOnce() -> String) {
        if (open.marks.is_empty() && !self.active.load(Relaxed)) || open.number >= LISTS || open.marks.len() >= MARKS - 1 || open.marks.last() == Some(&kind) {
            return;
        }
        // SAFETY: a list that is open; a place of its own in the heap.
        unsafe { open.list.EndQuery(&self.heap, D3D12_QUERY_TYPE_TIMESTAMP, (open.number * MARKS + open.marks.len()) as u32) };
        open.marks.push(kind);
        let cache_key = (self.id, kind);
        let seen_local = SEEN_KINDS.with(|set| set.borrow().contains(&cache_key));
        if !seen_local {
            let known = self.names.read().unwrap_or_else(|e| e.into_inner()).contains_key(&kind);
            if !known {
                self.names.write().unwrap_or_else(|e| e.into_inner()).entry(kind).or_insert_with(name);
            }
            SEEN_KINDS.with(|set| {
                let mut s = set.borrow_mut();
                if s.len() < 16_384 {
                    s.insert(cache_key);
                }
            });
        }
    }

    /// The list is closed next.
    pub(crate) fn close(&self, open: &mut Open) {
        if open.marks.is_empty() {
            return;
        }
        let first = (open.number * MARKS) as u32;
        let count = open.marks.len() as u32;
        // SAFETY: as above; the answers have a place for each.
        unsafe {
            open.list.EndQuery(&self.heap, D3D12_QUERY_TYPE_TIMESTAMP, first + count);
            open.list.ResolveQueryData(&self.heap, D3D12_QUERY_TYPE_TIMESTAMP, first, count + 1, &self.answers, u64::from(first) * 8);
        }
    }

    /// The card is through with list `number`, which ran on `queue` behind those that were told of before.
    pub(crate) fn landed(&self, queue: usize, number: usize, marks: &[u64]) {
        if marks.is_empty() && number < LISTS && self.stride > 1 {
            // Intentionally unsampled frame under stride sampling: zero overhead, not a missed-clock list.
            return;
        }
        let mut s = lock(&self.sums);
        if number >= LISTS || marks.is_empty() {
            s.without += 1;
            return;
        }
        // SAFETY: the answers of this list, which the card has written: its list is through, and is not used again before this call is.
        let at = unsafe { std::slice::from_raw_parts((self.seen as *const u64).add(number * MARKS), marks.len() + 1) };
        for (i, &kind) in marks.iter().enumerate() {
            let k = s.kinds.entry((queue, kind)).or_default();
            k.0 += at[i + 1].saturating_sub(at[i]);
            k.1 += 1;
        }
        let frame_now = s.frames;
        let q = &mut s.queues[queue];
        let (from, to) = (at[0], at[marks.len()]);
        if q.lists == 0 {
            (q.first, q.last) = (from, from);
            q.first_frame = frame_now;
        }
        q.last_frame = frame_now;
        q.lists += 1;
        q.busy += to.saturating_sub(from.max(q.last));
        q.last = q.last.max(to);
    }

    pub(crate) fn frame(&self) {
        let was_active = self.active.load(Relaxed);
        let next_seq = self.frame_seq.fetch_add(1, Relaxed) + 1;
        let next_active = self.stride <= 1 || next_seq % self.stride == 0;
        self.active.store(next_active, Relaxed);
        let mut s = lock(&self.sums);
        s.frames += 1;
        if was_active {
            s.sampled_frames += 1;
        }
    }

    /// Consumes the window since the last report and returns both the one-line summary and a ranked Top-25 GPU table with `queue_idle`.
    pub(crate) fn finish_window(&self) -> Report {
        let s = std::mem::take(&mut *lock(&self.sums));
        let names = self.names.read().unwrap_or_else(|e| e.into_inner());
        let denom_frames = if self.stride <= 1 { s.frames } else { s.sampled_frames }.max(1) as f64;
        let ms = |ticks: u64| ticks as f64 / self.rate / denom_frames;
        let queue_span_ms = |q: &Queue| -> (f64, f64, f64) {
            let busy_ms = ms(q.busy);
            if q.lists == 0 {
                return (busy_ms, 0.0, 0.0);
            }
            let raw_span = q.last.saturating_sub(q.first);
            let span_ms = if self.stride <= 1 {
                raw_span as f64 / self.rate / denom_frames
            } else {
                // Under stride sampling `q.last - q.first` covers wall-clock time from `first_frame..=last_frame`.
                let span_frames = q.last_frame.saturating_sub(q.first_frame).saturating_add(1).max(1) as f64;
                (raw_span as f64 / self.rate / span_frames).max(busy_ms)
            };
            let idle_ms = (span_ms - busy_ms).max(0.0);
            (busy_ms, span_ms, idle_ms)
        };
        let sampled_note = if self.stride > 1 {
            format!(", sampled {} of {} @ 1/{}", s.sampled_frames, s.frames, self.stride)
        } else {
            String::new()
        };
        let mut text = format!("the card's time per frame over {} frames ({} lists had no clock{sampled_note}):", s.frames, s.without);
        let mut table = format!("=== SOLSTICE VI GPU PROFILE (over {} frames, {} lists had no clock{sampled_note}) ===\n", s.frames, s.without);
        let mut ranked: Vec<(usize, u64, u64, u64)> = Vec::with_capacity(s.kinds.len());
        for (n, q) in s.queues.iter().enumerate() {
            let (busy_ms, span_ms, idle_ms) = queue_span_ms(q);
            let idle_pct = if span_ms > 0.0 { 100.0 * idle_ms / span_ms } else { 0.0 };
            let mut kinds: Vec<(u64, u64, u64)> = s.kinds.iter().filter(|((of, _), _)| *of == n).map(|((_, k), (t, c))| (*t, *c, *k)).collect();
            kinds.sort_by_key(|k| std::cmp::Reverse(k.0));
            for &(ticks, count, kind) in &kinds {
                ranked.push((n, ticks, count, kind));
            }
            let shown = kinds.len().min(named(n));
            text.push_str(&format!(
                " the {} queue worked {:.2} ms of {:.2} (idle {:.2} ms) in {:.0} lists, {:.2} ms of it in {} kinds more than these:",
                ["graphics", "compute"][n],
                busy_ms,
                span_ms,
                idle_ms,
                q.lists as f64 / denom_frames,
                ms(kinds[shown..].iter().map(|k| k.0).sum()),
                kinds.len() - shown,
            ));
            for (ticks, count, kind) in &kinds[..shown] {
                let name = names.get(kind).map_or("?", |n| n.as_str());
                text.push_str(&format!(" | {:.3} ms ({:.1}x) {name}", ms(*ticks), *count as f64 / denom_frames));
            }
            text.push(';');
            table.push_str(&format!(
                "queue {:<8}: busy {:6.2} ms / span {:6.2} ms | queue_idle {:6.2} ms ({:4.1}%) | {:5.1} lists/f\n",
                ["graphics", "compute"][n],
                busy_ms,
                span_ms,
                idle_ms,
                idle_pct,
                q.lists as f64 / denom_frames,
            ));
        }
        ranked.sort_by_key(|entry| std::cmp::Reverse(entry.1));
        table.push_str("rank | queue |  ms/frame | % busy | calls/f |  us/call | kind\n");
        table.push_str("-----+-------+-----------+--------+---------+----------+----------------------------------\n");
        for (idx, &(queue, ticks, count, kind)) in ranked.iter().take(TOP_N).enumerate() {
            let name = names.get(&kind).map_or("?", |n| n.as_str());
            let busy = s.queues[queue].busy;
            let pct = if busy > 0 { 100.0 * ticks as f64 / busy as f64 } else { 0.0 };
            let ms_f = ms(ticks);
            let calls_f = count as f64 / denom_frames;
            let us_call = if count > 0 { (ticks as f64 / self.rate) * 1000.0 / count as f64 } else { 0.0 };
            table.push_str(&format!(
                "{:>4} | {:<5} | {:>9.3} | {:>5.1}% | {:>7.1} | {:>8.1} | {name}\n",
                idx + 1,
                ["gfx", "cmp"][queue],
                ms_f,
                pct,
                calls_f,
                us_call,
            ));
        }
        if s.frames > 0 {
            let all_kinds: Vec<KindTiming> = ranked
                .iter()
                .map(|&(queue, ticks, count, kind)| KindTiming {
                    queue,
                    ms: ms(ticks),
                    calls: count as f64 / denom_frames,
                    name: names.get(&kind).cloned().unwrap_or_else(|| "?".to_owned()),
                })
                .collect();
            let (gfx_busy_ms, gfx_span_ms, gfx_idle_ms) = queue_span_ms(&s.queues[0]);
            let (cmp_busy_ms, cmp_span_ms, cmp_idle_ms) = queue_span_ms(&s.queues[1]);
            *lock(&LAST_WINDOW) = Some(WindowBreakdown {
                table_hash: fnv64(table.as_bytes()),
                frames: s.frames,
                gfx_busy_ms,
                gfx_span_ms,
                gfx_idle_ms,
                cmp_busy_ms,
                cmp_span_ms,
                cmp_idle_ms,
                kinds: all_kinds,
            });
        }
        Report { line: text, table, frames: s.frames }
    }

    /// The time since the last report, per frame.
    #[cfg(test)]
    pub(crate) fn line(&self) -> String {
        self.finish_window().line
    }
}

// SAFETY: D3D12 objects are free-threaded; a list's place among the answers is its own.
unsafe impl Send for Clock {}
// SAFETY: as above.
unsafe impl Sync for Clock {}

static CLOCK: OnceLock<Option<Clock>> = OnceLock::new();

fn parse_profile_flag(val: Option<&str>) -> bool {
    let Some(v) = val.map(str::trim) else { return false };
    !v.is_empty() && !matches!(v.to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no")
}

fn wanted_for(times_env: Option<&str>, profile_env: Option<&str>) -> u32 {
    let times = times_env.and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(0);
    if parse_profile_flag(profile_env) {
        times.max(2)
    } else {
        times
    }
}

/// `DARNER_GPU_PROFILE=1`: enables level-2 GPU timestamp profiling and writes Top-25 tables to `gpu-profile.txt`.
pub(crate) fn profile_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_profile_flag(std::env::var("DARNER_GPU_PROFILE").ok().as_deref()))
}

/// 0: no clock is wanted.
pub(crate) fn wanted() -> u32 {
    static WANTED: OnceLock<u32> = OnceLock::new();
    *WANTED.get_or_init(|| {
        wanted_for(
            std::env::var("DARNER_PC_RENDER_TIMES").ok().as_deref(),
            std::env::var("DARNER_GPU_PROFILE").ok().as_deref(),
        )
    })
}

/// Path for optional `gpu-profile.txt` dump when [`profile_enabled`] is true.
fn profile_path() -> Option<PathBuf> {
    if let Some(custom) = std::env::var_os("DARNER_GPU_PROFILE_PATH").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(custom));
    }
    let of = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let home = of("DARNER_HOME").or_else(|| Some(of("LOCALAPPDATA")?.join("darner")))?;
    Some(home.join("logs").join("gpu-profile.txt"))
}

/// Writes the latest ranked Top-25 GPU profile table to `gpu-profile.txt` (best-effort; never stalls or panics).
pub(crate) fn write_profile_dump(table: &str) {
    let Some(path) = profile_path() else { return };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        use std::io::Write;
        let _ = writeln!(file, "{table}");
    }
}

/// Kinds a report names of a queue.
fn named(queue: usize) -> usize {
    static ALL: OnceLock<Option<usize>> = OnceLock::new();
    ALL.get_or_init(|| std::env::var("DARNER_PC_RENDER_TIMES_NAMED").ok()?.trim().parse().ok()).unwrap_or(NAMED[queue])
}

fn profile_stride_for(times_env: Option<&str>, profile_env: Option<&str>, stride_env: Option<&str>) -> u64 {
    if let Some(n) = stride_env.and_then(|v| v.trim().parse::<u64>().ok()) {
        return n.clamp(1, 64);
    }
    let explicit_times = times_env.and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(0) > 0;
    let full_profile = profile_env
        .map(|v| v.trim().to_ascii_lowercase())
        .is_some_and(|v| matches!(v.as_str(), "full" | "all" | "every"));
    if explicit_times || full_profile {
        1
    } else if parse_profile_flag(profile_env) {
        DEFAULT_PROFILE_STRIDE
    } else {
        1
    }
}

fn profile_stride() -> u64 {
    static STRIDE: OnceLock<u64> = OnceLock::new();
    *STRIDE.get_or_init(|| {
        profile_stride_for(
            std::env::var("DARNER_PC_RENDER_TIMES").ok().as_deref(),
            std::env::var("DARNER_GPU_PROFILE").ok().as_deref(),
            std::env::var("DARNER_GPU_PROFILE_STRIDE").ok().as_deref(),
        )
    })
}

/// Starts the clock, if one is wanted.
pub(crate) fn start(device: &ID3D12Device) {
    CLOCK.get_or_init(|| {
        if wanted() == 0 {
            return None;
        }
        let stride = profile_stride();
        let made = Clock::new_with_stride(device, stride).inspect_err(|why| tracing::warn!(why, "PC renderer: no clock of the card's")).ok();
        if made.is_some() && stride > 1 {
            tracing::info!(stride, "PC renderer: GPU profiler running in low-overhead sampled mode (1/{stride} frames; DARNER_GPU_PROFILE=full for every frame)");
        }
        made
    });
}

/// The clock, if it runs.
#[inline]
pub(crate) fn running() -> Option<&'static Clock> {
    CLOCK.get()?.as_ref()
}

#[cfg(test)]
mod tests {
    use super::super::testgpu::Gpu;
    use super::*;
    use windows::core::Interface;

    #[test]
    fn gpu_profile_alias_enables_level_two_and_stays_zero_when_off() {
        assert_eq!(wanted_for(None, None), 0);
        assert_eq!(wanted_for(Some("0"), Some("0")), 0);
        assert_eq!(wanted_for(Some("1"), None), 1);
        assert_eq!(wanted_for(Some("2"), None), 2);
        assert_eq!(wanted_for(None, Some("1")), 2);
        assert_eq!(wanted_for(Some("1"), Some("1")), 2);
        assert_eq!(wanted_for(None, Some("false")), 0);
        assert_eq!(wanted_for(None, Some("off")), 0);
        // Sub-bucket constants are strictly distinct and low (< 64) so they never collide with object pointers or draw hashes.
        let ids = [HOME, COPIES, CLEARS, ASIDE, STRUCTURES, RT_UNPACK, RT_POSITIONS, RT_INSTANCES, RT_BLAS_UPDATE, RT_BLAS_BUILD, RT_TLAS_BUILD, RT_COMPACT, FSR_CLEAN, FSR_UPSCALE, DEPTH_TWIN_COPY];
        let unique: std::collections::HashSet<u64> = ids.into_iter().collect();
        assert_eq!(unique.len(), ids.len());
        assert!(ids.iter().all(|&id| (1..64).contains(&id)));
    }

    /// Lists with work of two kinds: each has its time, the queue's is no more than from the first list's beginning to the last one's end, and a report
    /// begins anew.
    #[test]
    fn a_list_says_how_long_the_card_took_for_each_kind_of_work() {
        let Some(gpu) = Gpu::get() else { return };
        let clock = Clock::new(&gpu.device).expect("a clock");
        let bytes = 32 << 20;
        let made = |n: u8| super::super::testgpu::committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, bytes, [D3D12_RESOURCE_FLAG_NONE; 2][usize::from(n)]);
        let (from, to) = (made(0), made(1));
        for number in [3usize, 7] {
            let mut marks = Vec::new();
            gpu.run(|list| {
                let mut open = Open { list: list.cast().unwrap(), number, name: 0, marks: Vec::new(), crumbs: Vec::new(), traces: false, touch: None };
                clock.mark(&mut open, RT_BLAS_UPDATE, || "RT BLAS update".into());
                // SAFETY: buffers of this size; nobody else uses them.
                unsafe { open.list.CopyBufferRegion(&to, 0, &from, 0, bytes) };
                clock.mark(&mut open, RT_BLAS_UPDATE, || unreachable!("it is the same kind"));
                clock.mark(&mut open, FSR_CLEAN, || "FSR clean + reactive".into());
                // SAFETY: as above.
                unsafe { open.list.CopyBufferRegion(&to, 0, &from, 0, 256) };
                clock.close(&mut open);
                marks = open.marks;
            });
            assert_eq!(marks, [RT_BLAS_UPDATE, FSR_CLEAN]);
            clock.landed(0, number, &marks);
        }
        clock.landed(1, LISTS, &[RT_BLAS_UPDATE]);
        (0..2).for_each(|_| clock.frame());
        {
            let s = lock(&clock.sums);
            let (large, small, q) = (s.kinds[&(0, RT_BLAS_UPDATE)], s.kinds[&(0, FSR_CLEAN)], s.queues[0]);
            assert_eq!((large.1, small.1, q.lists, s.without), (2, 2, 2, 1));
            assert!(large.0 > small.0, "{large:?} {small:?}");
            assert!(q.busy >= large.0 && q.busy <= q.last - q.first, "{} of {}", q.busy, q.last - q.first);
        }
        let report = clock.finish_window();
        assert!(report.line.contains("over 2 frames") && report.line.contains("idle ") && report.line.contains("RT BLAS update") && report.line.contains("FSR clean + reactive"), "{}", report.line);
        assert!(report.table.contains("queue_idle") && report.table.contains("ms/frame") && report.table.contains("% busy") && report.table.contains("us/call") && report.table.contains("RT BLAS update"), "{}", report.table);
        // Large copy must rank #1 above small copy in the Top-25 table.
        let pos_large = report.table.find("RT BLAS update").unwrap();
        let pos_small = report.table.find("FSR clean + reactive").unwrap();
        assert!(pos_large < pos_small, "Top-25 table must rank larger GPU span first:\n{}", report.table);
        assert!(clock.line().contains("over 0 frames") && lock(&clock.sums).kinds.is_empty());
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    #[test]
    fn wave32_stride_sampling_skips_unsampled_frames_and_keeps_per_frame_math_exact() {
        assert_eq!(profile_stride_for(None, Some("1"), None), DEFAULT_PROFILE_STRIDE);
        assert_eq!(profile_stride_for(None, Some("full"), None), 1);
        assert_eq!(profile_stride_for(Some("2"), Some("1"), None), 1);
        assert_eq!(profile_stride_for(None, Some("1"), Some("4")), 4);
        assert_eq!(profile_stride_for(None, Some("1"), Some("0")), 1);
        assert_eq!(profile_stride_for(None, Some("1"), Some("999")), 64);

        let Some(gpu) = Gpu::get() else { return };
        let clock = Clock::new_with_stride(&gpu.device, 4).expect("sampled clock");
        let bytes = 8 << 20;
        let made = |n: u8| super::super::testgpu::committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, bytes, [D3D12_RESOURCE_FLAG_NONE; 2][usize::from(n)]);
        let (from, to) = (made(0), made(1));
        for frame_idx in 0..8usize {
            let mut marks = Vec::new();
            gpu.run(|list| {
                let mut open = Open { list: list.cast().unwrap(), number: frame_idx, name: 0, marks: Vec::new(), crumbs: Vec::new(), traces: false, touch: None };
                clock.mark(&mut open, FSR_UPSCALE, || "FSR upscale".into());
                // SAFETY: valid test buffers.
                unsafe { open.list.CopyBufferRegion(&to, 0, &from, 0, bytes) };
                clock.close(&mut open);
                marks = open.marks;
            });
            if frame_idx % 4 == 0 {
                assert_eq!(marks, [FSR_UPSCALE], "sampled frame {frame_idx} must record timestamp mark");
            } else {
                assert!(marks.is_empty(), "unsampled frame {frame_idx} must emit zero timestamp queries");
            }
            clock.landed(0, frame_idx, &marks);
            clock.frame();
        }
        let report = clock.finish_window();
        assert_eq!(report.frames, 8);
        assert!(report.line.contains("0 lists had no clock, sampled 2 of 8 @ 1/4"), "{}", report.line);
        assert!(report.table.contains("FSR upscale"), "{}", report.table);
        assert!(gpu.complaints().is_empty());
    }
}
