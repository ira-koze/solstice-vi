//! Live D3D12 Per-Pass GPU Timestamp Profiler (`DARNER_GPU_PROFILE=1`).
//!
//! Provides two complementary zero-stall profiling views on the RX 6950 XT:
//! 1. [`GpuPassProfiler`]: a standalone 3-frame-in-flight `ID3D12QueryHeap(TIMESTAMP)` + persistently-mapped
//!    readback ring (zero CPU fence stalls; only harvests frames whose GPU fence has already completed) that
//!    records explicit [`PassGroup`] begin/end scopes (`GBuffer`, `Shadows`, `BVH`, `RTGI`, `RT Reflections`,
//!    `RT Shadows`, `Lighting`, `Volumetrics`, `Water`, `Post/FSR`, `Frame Gen`, `Barriers/Copies`).
//! 2. [`summarize_clock_table`]: classifies `clock::Clock::finish_window()` rows (using verified retail GTA VI
//!    `1.0.2.1` shader hashes from `rr.rs`, `light.rs`, `local_shadow.rs`, `water.rs`, `glass.rs`, `skin.rs`,
//!    plus target-layout heuristics) into a crisp **Top-12 GPU Pass Breakdown (`ms/frame` + `% of GPU frame`)**
//!    printed every 300 frames in the native log and appended to `gpu-profile.txt`.
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Once, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

use super::super::clock;
use crate::d3d::err;

#[cfg(windows)]
unsafe extern "C" {
    fn atexit(func: extern "C" fn()) -> i32;
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetConsoleCtrlHandler(handler: Option<unsafe extern "system" fn(u32) -> i32>, add: i32) -> i32;
}

#[cfg(windows)]
const CTRL_C_EVENT: u32 = 0;
#[cfg(windows)]
const CTRL_BREAK_EVENT: u32 = 1;
#[cfg(windows)]
const CTRL_CLOSE_EVENT: u32 = 2;
#[cfg(windows)]
const CTRL_SHUTDOWN_EVENT: u32 = 6;

static SHUTDOWN_HOOK_INIT: AtomicBool = AtomicBool::new(false);
static SHUTDOWN_HOOK_ONCE: Once = Once::new();
static FLUSH_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

/// Number of frame slots in the zero-stall timestamp readback ring.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) const FRAMES_IN_FLIGHT: usize = 3;
/// Maximum begin/end timestamp scopes recorded within a single frame slot.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) const MAX_SCOPES: usize = 256;
/// Queries per frame slot (begin + end per scope).
#[cfg_attr(not(test), allow(dead_code))]
const QUERIES_PER_FRAME: usize = MAX_SCOPES * 2;
/// Total timestamp queries allocated in the heap (`3 * 512 = 1536` -> `12 KiB` readback buffer).
#[cfg_attr(not(test), allow(dead_code))]
const TOTAL_QUERIES: usize = FRAMES_IN_FLIGHT * QUERIES_PER_FRAME;
/// Default reporting cadence (frames) for [`GpuPassProfiler`].
#[allow(dead_code)]
pub(super) const REPORT_EVERY_FRAMES: u64 = 300;
/// Number of top GPU pass buckets shown in the summary breakdown.
const TOP_PASSES: usize = 12;

/// Major GTA VI render pass groups tracked by the GPU profiler.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(usize)]
pub(super) enum PassGroup {
    GBuffer = 0,
    Shadows = 1,
    Bvh = 2,
    Rtgi = 3,
    RtReflections = 4,
    RtShadows = 5,
    Lighting = 6,
    Volumetrics = 7,
    Water = 8,
    PostFsr = 9,
    FrameGen = 10,
    BarriersCopies = 11,
    Other = 12,
}

impl PassGroup {
    pub(super) const COUNT: usize = 13;

    pub(super) const ALL: [PassGroup; Self::COUNT] = [
        PassGroup::GBuffer,
        PassGroup::Shadows,
        PassGroup::Bvh,
        PassGroup::Rtgi,
        PassGroup::RtReflections,
        PassGroup::RtShadows,
        PassGroup::Lighting,
        PassGroup::Volumetrics,
        PassGroup::Water,
        PassGroup::PostFsr,
        PassGroup::FrameGen,
        PassGroup::BarriersCopies,
        PassGroup::Other,
    ];

    pub(super) const fn label(self) -> &'static str {
        match self {
            PassGroup::GBuffer => "GBuffer & Geometry",
            PassGroup::Shadows => "Shadows (Raster)",
            PassGroup::Bvh => "BVH / RT Structures",
            PassGroup::Rtgi => "RTGI",
            PassGroup::RtReflections => "RT Reflections",
            PassGroup::RtShadows => "RT Shadows",
            PassGroup::Lighting => "Lighting & Skin",
            PassGroup::Volumetrics => "Volumetrics & Sky",
            PassGroup::Water => "Water & Glass",
            PassGroup::PostFsr => "Post / FSR Upscale",
            PassGroup::FrameGen => "Frame Gen / Present",
            PassGroup::BarriersCopies => "Barriers / Copies",
            PassGroup::Other => "Other / Unclassified",
        }
    }
}

/// Parses `DARNER_GPU_PROFILE` (`1`/`true`/`on`/`yes` enables; absent/`0`/`off`/`false`/`no` disables).
pub(super) fn parse_enabled_flag(raw: Option<&str>) -> bool {
    let Some(v) = raw.map(str::trim) else { return false };
    !v.is_empty() && !matches!(v.to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no")
}

/// Whether `DARNER_GPU_PROFILE=1` is enabled (cached once at startup; zero overhead when off).
#[allow(dead_code)]
#[inline]
pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_enabled_flag(std::env::var("DARNER_GPU_PROFILE").ok().as_deref()))
}

#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy)]
struct ScopeRecord {
    group: PassGroup,
    begin_query: u32,
    end_query: u32,
}

#[cfg_attr(not(test), allow(dead_code))]
#[derive(Default)]
struct FrameSlot {
    /// GPU fence value that must complete before reading back this slot's timestamps (`0` = idle/free).
    fence: u64,
    /// Open/closed timestamp scopes recorded in this frame slot.
    scopes: Vec<ScopeRecord>,
    /// Next query index relative to this slot's base (`0..QUERIES_PER_FRAME`).
    next_query: u32,
}

/// Token returned by [`GpuPassProfiler::begin_scope`] and passed to [`GpuPassProfiler::end_scope`].
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug)]
pub(super) struct ScopeToken {
    slot: usize,
    scope_index: usize,
}

/// Per-group accumulated GPU time & scope count over the current window.
#[derive(Clone, Copy, Default, Debug)]
pub(super) struct PassStat {
    pub(super) group: Option<PassGroup>,
    pub(super) ms_per_frame: f64,
    pub(super) pct_of_frame: f64,
    pub(super) calls_per_frame: f64,
}

/// Standalone zero-stall 3-frame-in-flight D3D12 GPU timestamp profiler.
/// Automatically flushes every [`Self::every_frames`] (default `300`) via [`Self::flush_if_due`] AND flushes
/// any remaining partial window cleanly on [`Drop`].
#[cfg_attr(not(test), allow(dead_code))]
pub(super) struct GpuPassProfiler {
    heap: ID3D12QueryHeap,
    readback: ID3D12Resource,
    mapped: *const u64,
    /// GPU timestamp ticks per millisecond (`queue.GetTimestampFrequency() / 1000.0`).
    ticks_per_ms: f64,
    slots: [FrameSlot; FRAMES_IN_FLIGHT],
    cursor: usize,
    /// Accumulated ticks and scope invocations per [`PassGroup`] across resolved frames.
    group_ticks: [u64; PassGroup::COUNT],
    group_calls: [u64; PassGroup::COUNT],
    /// Completed frames harvested into `group_ticks`.
    resolved_frames: u64,
    /// Frames skipped because all 3 ring slots were still in flight on the GPU.
    skipped_frames: u64,
    /// Optional GPU fence queried non-blockingly on [`Self::flush_now`] / [`Drop`] to scoop completed slots.
    fence: Option<ID3D12Fence>,
    /// Optional explicit output file for profile dumps (`None` falls back to `clock::write_profile_dump`).
    dump_path: Option<PathBuf>,
    /// Automatic cadence threshold (frames) for [`Self::flush_if_due`] (default `REPORT_EVERY_FRAMES = 300`).
    every_frames: u64,
}

// SAFETY: D3D12 query heap & mapped readback buffer live as long as `GpuPassProfiler`; synchronized by caller/mutex.
unsafe impl Send for GpuPassProfiler {}

#[cfg_attr(not(test), allow(dead_code))]
impl GpuPassProfiler {
    /// Creates a 3-frame-in-flight GPU timestamp profiler bound to `device` and `queue`.
    pub(super) fn new(device: &ID3D12Device, queue: &ID3D12CommandQueue) -> Result<Self, String> {
        let freq = unsafe { queue.GetTimestampFrequency() }.map_err(err("gpu_profile timestamp frequency"))?;
        if freq == 0 {
            return Err("gpu_profile: queue reported 0 Hz timestamp frequency".into());
        }
        let ticks_per_ms = freq as f64 / 1000.0;
        let query_desc = D3D12_QUERY_HEAP_DESC {
            Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
            Count: TOTAL_QUERIES as u32,
            NodeMask: 0,
        };
        let mut heap: Option<ID3D12QueryHeap> = None;
        // SAFETY: plain D3D12 query heap creation.
        unsafe { device.CreateQueryHeap(&query_desc, &mut heap) }.map_err(err("gpu_profile query heap"))?;
        let heap = heap.ok_or("gpu_profile: no query heap")?;

        let buf_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: (TOTAL_QUERIES * size_of::<u64>()) as u64,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let heap_props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
        let mut readback: Option<ID3D12Resource> = None;
        // SAFETY: plain readback buffer creation for resolved timestamps.
        unsafe {
            device.CreateCommittedResource(
                &heap_props,
                D3D12_HEAP_FLAG_NONE,
                &buf_desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut readback,
            )
        }
        .map_err(err("gpu_profile readback buffer"))?;
        let readback = readback.ok_or("gpu_profile: no readback buffer")?;

        let mut mapped = std::ptr::null_mut();
        // SAFETY: readback buffers may remain persistently mapped for the lifetime of the resource.
        unsafe { readback.Map(0, None, Some(&mut mapped)) }.map_err(err("gpu_profile map readback"))?;

        ensure_shutdown_flush_registered();
        Ok(Self {
            heap,
            readback,
            mapped: mapped.cast(),
            ticks_per_ms,
            slots: std::array::from_fn(|_| FrameSlot::default()),
            cursor: 0,
            group_ticks: [0; PassGroup::COUNT],
            group_calls: [0; PassGroup::COUNT],
            resolved_frames: 0,
            skipped_frames: 0,
            fence: None,
            dump_path: None,
            every_frames: REPORT_EVERY_FRAMES,
        })
    }

    /// Attaches a GPU fence so [`Self::flush_now`] and [`Drop`] can harvest completed slots without stalling.
    pub(super) fn with_fence(mut self, fence: ID3D12Fence) -> Self {
        self.fence = Some(fence);
        self
    }

    /// Directs flushed Top-12 pass summaries to a specific file path (appended + flushed durably).
    pub(super) fn with_dump_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.dump_path = Some(path.into());
        self
    }

    /// Sets the periodic cadence (in resolved frames) for [`Self::flush_if_due`] (clamped to `>= 1`).
    pub(super) fn with_cadence(mut self, every_frames: u64) -> Self {
        self.every_frames = every_frames.max(1);
        self
    }

    /// Harvests every completed ring slot (`slot.fence <= completed_fence`) without stalling the CPU.
    pub(super) fn harvest(&mut self, completed_fence: u64) {
        for slot_idx in 0..FRAMES_IN_FLIGHT {
            let fence = self.slots[slot_idx].fence;
            if fence == 0 || fence > completed_fence {
                continue;
            }
            let base = slot_idx * QUERIES_PER_FRAME;
            let mut had_scope = false;
            for scope in self.slots[slot_idx].scopes.drain(..) {
                if scope.end_query == u32::MAX {
                    continue;
                }
                // SAFETY: `fence <= completed_fence` guarantees the GPU completed `ResolveQueryData` into `mapped`.
                let (t0, t1) = unsafe {
                    (
                        self.mapped.add(base + scope.begin_query as usize).read_volatile(),
                        self.mapped.add(base + scope.end_query as usize).read_volatile(),
                    )
                };
                let idx = scope.group as usize;
                self.group_ticks[idx] = self.group_ticks[idx].saturating_add(t1.saturating_sub(t0));
                self.group_calls[idx] += 1;
                had_scope = true;
            }
            if had_scope {
                self.resolved_frames += 1;
            }
            self.slots[slot_idx].fence = 0;
            self.slots[slot_idx].next_query = 0;
        }
    }

    /// Begins a profiling frame slot after zero-stall harvesting of completed GPU slots.
    /// Returns `None` if all 3 slots are still busy on the GPU (never blocks).
    pub(super) fn begin_frame(&mut self, completed_fence: u64) -> Option<usize> {
        self.harvest(completed_fence);
        let slot_idx = self.cursor;
        if self.slots[slot_idx].fence != 0 {
            self.skipped_frames += 1;
            return None;
        }
        self.cursor = (slot_idx + 1) % FRAMES_IN_FLIGHT;
        self.slots[slot_idx].scopes.clear();
        self.slots[slot_idx].next_query = 0;
        Some(slot_idx)
    }

    /// Writes a start timestamp for `group` into an open D3D12 graphics command list.
    pub(super) fn begin_scope(&mut self, list: &ID3D12GraphicsCommandList7, slot_idx: usize, group: PassGroup) -> Option<ScopeToken> {
        let slot = self.slots.get_mut(slot_idx)?;
        if slot.scopes.len() >= MAX_SCOPES || (slot.next_query as usize) + 2 > QUERIES_PER_FRAME {
            return None;
        }
        let begin_query = slot.next_query;
        slot.next_query += 1;
        let global = (slot_idx * QUERIES_PER_FRAME) as u32 + begin_query;
        // SAFETY: `list` is open and `global < TOTAL_QUERIES` belongs exclusively to this idle frame slot.
        unsafe { list.EndQuery(&self.heap, D3D12_QUERY_TYPE_TIMESTAMP, global) };
        let scope_index = slot.scopes.len();
        slot.scopes.push(ScopeRecord { group, begin_query, end_query: u32::MAX });
        Some(ScopeToken { slot: slot_idx, scope_index })
    }

    /// Writes an end timestamp matching `token` into an open D3D12 graphics command list.
    pub(super) fn end_scope(&mut self, list: &ID3D12GraphicsCommandList7, token: ScopeToken) {
        let Some(slot) = self.slots.get_mut(token.slot) else { return };
        if (slot.next_query as usize) >= QUERIES_PER_FRAME {
            return;
        }
        let Some(rec) = slot.scopes.get_mut(token.scope_index) else { return };
        if rec.end_query != u32::MAX {
            return;
        }
        let end_query = slot.next_query;
        slot.next_query += 1;
        rec.end_query = end_query;
        let global = (token.slot * QUERIES_PER_FRAME) as u32 + end_query;
        // SAFETY: `list` is open and `global < TOTAL_QUERIES` belongs exclusively to this frame slot.
        unsafe { list.EndQuery(&self.heap, D3D12_QUERY_TYPE_TIMESTAMP, global) };
    }

    /// Resolves all recorded timestamps for `slot_idx` into the readback ring and tags it with `fence_value`.
    pub(super) fn end_frame(&mut self, list: &ID3D12GraphicsCommandList7, slot_idx: usize, fence_value: u64) {
        let Some(slot) = self.slots.get_mut(slot_idx) else { return };
        let count = slot.next_query;
        if count == 0 || fence_value == 0 {
            slot.scopes.clear();
            slot.next_query = 0;
            slot.fence = 0;
            return;
        }
        let start = (slot_idx * QUERIES_PER_FRAME) as u32;
        let dst_offset = u64::from(start) * size_of::<u64>() as u64;
        // SAFETY: `list` is open; `[start..start+count]` is within `heap` and `readback`.
        unsafe {
            list.ResolveQueryData(&self.heap, D3D12_QUERY_TYPE_TIMESTAMP, start, count, &self.readback, dst_offset);
        }
        slot.fence = fence_value;
    }

    /// Returns the number of resolved GPU frames accumulated since the last [`Self::take_report`].
    #[cfg(test)]
    pub(super) fn resolved_frames(&self) -> u64 {
        self.resolved_frames
    }

    /// Consumes accumulated stats and returns a crisp Top-12 GPU Pass Breakdown string (plus structured rows).
    pub(super) fn take_report(&mut self) -> Option<(String, Vec<PassStat>)> {
        if self.resolved_frames == 0 {
            return None;
        }
        let frames = self.resolved_frames;
        let skipped = self.skipped_frames;
        let ticks = self.group_ticks;
        let calls = self.group_calls;
        self.group_ticks = [0; PassGroup::COUNT];
        self.group_calls = [0; PassGroup::COUNT];
        self.resolved_frames = 0;
        self.skipped_frames = 0;

        let ms_by_group: [f64; PassGroup::COUNT] = std::array::from_fn(|i| ticks[i] as f64 / self.ticks_per_ms / frames as f64);
        let calls_by_group: [f64; PassGroup::COUNT] = std::array::from_fn(|i| calls[i] as f64 / frames as f64);
        let (text, stats) = format_pass_breakdown(&ms_by_group, &calls_by_group, frames, skipped);
        Some((text, stats))
    }

    /// Flushes immediately if at least [`Self::every_frames`] (default `300`) have resolved since the last flush.
    pub(super) fn flush_if_due(&mut self) -> Option<(String, Vec<PassStat>)> {
        if self.resolved_frames < self.every_frames {
            return None;
        }
        self.flush_now("cadence")
    }

    /// Harvests any completed GPU slots (when a fence is attached) and durably flushes the accumulated Top-12
    /// breakdown to log + `gpu-profile.txt` (or [`Self::dump_path`]). Safe to call on shutdown or [`Drop`].
    pub(super) fn flush_now(&mut self, reason: &str) -> Option<(String, Vec<PassStat>)> {
        if let Some(fence) = self.fence.clone() {
            // SAFETY: plain non-blocking fence completion query.
            let completed = unsafe { fence.GetCompletedValue() };
            if completed != u64::MAX {
                self.harvest(completed);
            }
        }
        let (text, stats) = self.take_report()?;
        tracing::info!("PC renderer ({reason}):\n{text}");
        if let Some(path) = &self.dump_path {
            let _ = append_profile_file(path, &text);
        } else if enabled() || clock::profile_enabled() {
            clock::write_profile_dump(&text);
        }
        Some((text, stats))
    }
}

impl Drop for GpuPassProfiler {
    fn drop(&mut self) {
        let _ = self.flush_now("drop");
        // SAFETY: `readback` was persistently mapped in `Self::new` and is no longer read after `flush_now`.
        unsafe { self.readback.Unmap(0, None) };
    }
}

/// Durably appends a profile report block to `path` (creates parent dirs, flushes userspace + OS buffers).
pub(super) fn append_profile_file(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(file, "{text}")?;
    file.flush()?;
    let _ = file.sync_data();
    Ok(())
}

/// Returns true if a `clock::Clock::finish_window()` table has at least one ranked pass row.
fn table_has_rows(table: &str) -> bool {
    table.lines().any(|line| {
        let mut parts = line.split('|');
        parts.next().is_some_and(|col0| col0.trim().parse::<usize>().is_ok())
    })
}

/// Consumes any accumulated `clock` window (even partial `< 300`-frame slices) and emits both the Top-25 raw table
/// and the Top-12 grouped Solstice pass breakdown through `sink` + `tracing::info!`. Returns `true` if flushed.
pub(super) fn flush_clock_window_with(clk: &clock::Clock, reason: &str, mut sink: impl FnMut(&str)) -> bool {
    let report = clk.finish_window();
    if report.frames == 0 && !table_has_rows(&report.table) {
        return false;
    }
    let frames = report.frames.max(1);
    tracing::info!("PC renderer ({reason}): {}", report.line);
    tracing::info!("PC renderer ({reason}):\n{}", report.table);
    sink(&report.table);
    if let Some(pass_summary) = summarize_clock_table(&report.table, frames) {
        tracing::info!("PC renderer ({reason}):\n{pass_summary}");
        sink(&pass_summary);
    }
    true
}

/// Flushes the global live `clock::running()` window to `gpu-profile.txt` + log (idempotent, re-entrancy guarded).
pub(in crate::render) fn flush_live_clock(reason: &str) -> bool {
    if !clock::profile_enabled() {
        return false;
    }
    if FLUSH_IN_PROGRESS.swap(true, Ordering::AcqRel) {
        return false;
    }
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            FLUSH_IN_PROGRESS.store(false, Ordering::Release);
        }
    }
    let _guard = Guard;
    let Some(clk) = clock::running() else { return false };
    flush_clock_window_with(clk, reason, clock::write_profile_dump)
}

#[cfg(windows)]
extern "C" fn flush_on_process_exit() {
    let _ = std::panic::catch_unwind(|| {
        let _ = flush_live_clock("shutdown");
    });
}

#[cfg(windows)]
unsafe extern "system" fn console_ctrl_flush(ctrl_type: u32) -> i32 {
    if matches!(ctrl_type, CTRL_C_EVENT | CTRL_BREAK_EVENT | CTRL_CLOSE_EVENT | CTRL_SHUTDOWN_EVENT) {
        let _ = std::panic::catch_unwind(|| {
            let _ = flush_live_clock("ctrl-exit");
        });
    }
    0 // FALSE: let Windows / process continue normal termination.
}

/// Arms process-exit (`atexit`) and console-close (`SetConsoleCtrlHandler`) GPU profile flush handlers once when
/// `DARNER_GPU_PROFILE=1` is active so even short `< 300`-frame drives write a complete `gpu-profile.txt` + log.
/// Hot path after first call is a single relaxed atomic load (`< 1 ns`).
#[inline]
pub(in crate::render) fn ensure_shutdown_flush_registered() {
    if SHUTDOWN_HOOK_INIT.load(Ordering::Relaxed) {
        return;
    }
    register_shutdown_flush_once();
}

#[cold]
fn register_shutdown_flush_once() {
    SHUTDOWN_HOOK_ONCE.call_once(|| {
        SHUTDOWN_HOOK_INIT.store(true, Ordering::Relaxed);
        if !clock::profile_enabled() {
            return;
        }
        #[cfg(windows)]
        // SAFETY: `flush_on_process_exit` and `console_ctrl_flush` are panic-caught FFI callbacks with static lifetime.
        unsafe {
            let _ = atexit(flush_on_process_exit);
            let _ = SetConsoleCtrlHandler(Some(console_ctrl_flush), 1);
        }
    });
}

/// Formats a crisp Top-12 GPU Pass Breakdown (`ms/frame` + `% of GPU frame` + `calls/f`).
fn format_pass_breakdown(
    ms_by_group: &[f64; PassGroup::COUNT],
    calls_by_group: &[f64; PassGroup::COUNT],
    frames: u64,
    skipped: u64,
) -> (String, Vec<PassStat>) {
    let total_ms: f64 = ms_by_group.iter().sum();
    let mut rows: Vec<PassStat> = PassGroup::ALL
        .into_iter()
        .filter_map(|group| {
            let idx = group as usize;
            let ms = ms_by_group[idx];
            let calls = calls_by_group[idx];
            if ms <= 0.0 && calls <= 0.0 {
                return None;
            }
            let pct = if total_ms > 0.0 { 100.0 * ms / total_ms } else { 0.0 };
            Some(PassStat { group: Some(group), ms_per_frame: ms, pct_of_frame: pct, calls_per_frame: calls })
        })
        .collect();
    rows.sort_by(|a, b| b.ms_per_frame.total_cmp(&a.ms_per_frame));

    let skipped_note = if skipped > 0 { format!(", {skipped} ring-busy skipped") } else { String::new() };
    let mut out = format!(
        "=== SOLSTICE GPU PASS BREAKDOWN (Top-{TOP_PASSES} over {frames} frames, total {total_ms:.2} ms/frame{skipped_note}) ===\n"
    );
    out.push_str("rank | pass group           |  ms/frame | % GPU  | calls/f\n");
    out.push_str("-----+----------------------+-----------+--------+--------\n");
    for (i, row) in rows.iter().take(TOP_PASSES).enumerate() {
        let label = row.group.map_or("?", PassGroup::label);
        out.push_str(&format!(
            "{:>4} | {:<20} | {:>9.3} | {:>5.1}% | {:>7.1}\n",
            i + 1,
            label,
            row.ms_per_frame,
            row.pct_of_frame,
            row.calls_per_frame,
        ));
    }
    (out, rows)
}

/// Verified retail GTA VI (`1.0.2.1`) shader hash prefixes (16-hex lowercase) mapped to pass groups
/// (cross-referenced from `crates/darner-gpu/src/indirect.rs`, `bvh.rs`, and `shaders/replace/*.hlsl`).
const RTGI_HASHES: &[&str] = &[
    "f22a76fcb967ee59", // ScreenProbes_TraceRays_RayBinning_BVH_Mixed_ShaderBinning_WithFar
    "306e8053bb5c7b83", // ScreenProbes_TraceRays 32-bit variant
    "b58eb3ca6ee46427", // IrradianceCache_GatherVBuffer_WithFar
    "f607780aa8e502d0", // IrradianceCache_ShadowTrace_WithFar
    "34fb51b8a0312e82", // Temporal GI reprojection & accumulation
    "940c2635dc1312f4", // FinalGather_1_1_1_0 (Screen-Space Radiance Probe GI sampling)
    "2dc364df5d3278b8", // FinalGather_0_1_1_0 (Screen-Space Radiance Probe GI sampling)
    "02737aba304c298a", // ComputeClosestDepth (8-ray probe depth)
    "3257f01e42c55983", // Voxel resolve of traced hits
    "526c84818961beb6", // Voxel rays
    "697f2629f7dc5be0", // Voxel rays (binned)
    "03e3e26783a5799b", // Ray budget cull (binned)
    "09a73f5bcb3ee2e8", // Ray budget fill
    "88def822f75bd744", // Ray budget cull
    "dd411d22d78b3625", // Ray bin builder
    "f41afb810c1e29c6", // Shader bin builder
    "982f3cccd5c04294", // Classified ray-march reconstruction (no alpha)
    "d9978c76c746d809", // Classified ray-march reconstruction (full)
    "ff6fdf23ce0b9048", // Spatial filter
    "63381c3250b287fa", // Spatial filter (standard form) / rr.rs FILTERED_GROUPS
    // CS_Gather_Classified_0..31 (`darner-gpu/src/indirect.rs`)
    "c7feccae4e01e454", "bc6ca78d5425c179", "8bbcbda6008eaa37", "915ed81ea580a276",
    "7c1419b5888b6d38", "2862e80ae0bfbd1f", "df3aef23e6df0b24", "90f66a7ce8cd6085",
    "0184869d6e47e5fa", "bba90b2f0ff2eada", "ce30cb330ef34306", "919bafe017d59512",
    "b4939788e50c1ed7", "9c6637ef8c1f1d96", "b3077d23eaff71b8", "037ba4fa5aecbf89",
    "84eafa50504bc9ef", "8a7b68076089f7a8", "776d835da5ffa646", "87df99711607dd60",
    "85f8e9aba7fde2a6", "db18772fff8e2c62", "481d8caa494c661c", "a76402b7158613cf",
    "dd1a1a8167ae636e", "26cf79a814c4a7c8", "e5008781a83e9e6d", "5d31643ffcd84085",
    "c33149466b5352ed", "756fa3f4e4b4e935", "ede59e0c382bd4d9", "0a4eca09cad151c0",
    // rr.rs RTGI pre-pass / resolve / filter
    "7168dd781ca7efb9", // rr.rs TRACED[0]
    "fd8393c7f4e0e3da", // rr.rs TRACED[1]
    "4031c6c05fa7ec48", // rr/energy.rs RESOLVED
    "66d484832187660b", // rr.rs FILTERED
    "b0b1393933688a5a", // rr.rs FILTERED_PIXELS[0]
    "791a92afb55bdaf6", // rr.rs FILTERED_PIXELS[1]
];

const RT_REFLECTION_HASHES: &[&str] = &[
    "6d7fe7745ab9c6d8", // RaytraceVBuffer_RayBinning_ShaderBinning_Mixed_WithFar
    "08e50a381bf0a55d", // Visibility-buffer rays (binned, shared)
    "0fa0a1fcb90a8d21", // Visibility-buffer rays (shader binning)
    "381ef16494cc782d", // Visibility-buffer rays (shader binning, far field)
    "41d9434155880e8a", // Visibility-buffer rays (binned, mixed)
    "8e5d070d8d4793ea", // Visibility-buffer rays (binned, shared, far field)
    "3592426e3e9142d8", // Primary_GatherVBuffer_WithFar
    "36f04a4ed0ad1d9b", // GatherAlphaVBuffer_WithFar
    "230256e20bfd61ab", // RT hit-shader (window/alpha glass)
    "381b0f5373ee35d4", // Resolve of traced hits from visibility buffer
    "a6478bc7f3711c07", // Opaque resolve of traced hits from G-buffer
    "bb85ae39b74872a7", // Alpha resolve of traced hits from G-buffer
    "2d16a9b30ad8b6bb", // Reflection blur and history update
    "6fad2980c2774c90", // Reflection history update
    "dce085c07b9414b6", // Reflection blur
    "0ffd3b911e35e7d0", // First opaque temporal resolve with frame statistics
    "3c9d23fa83d63d43", // Opaque temporal resolve (second form)
    "6547aeeef562cc81", // First opaque temporal resolve
    "71883e40620a567a", // Opaque temporal resolve with frame statistics
    "81c535cf85fd9fd5", // Plain opaque resolve without frame statistics
    "5bd8c98d531f1ffb", // Opaque upscale
    "b1ef93ea4cf24e66", // Opaque upscale (form 2)
    "c2e79432ea3aa5fe", // Opaque upscale (form 3)
    "c6e25bcbf786246b", // Opaque upscale (form 4)
    "068786c4b7e04851", // Alpha temporal resolve (form 2)
    "70b205a9bd63b9f0", // Alpha upscale
    "b7953a05b189dfc1", // Alpha sky fallback
    "d2b169b82f67ec5b", // Alpha ray pre-pass
    "edb8e66237fc38e6", // Alpha ray pre-pass with screen-space tracing
    "488b12f581b37bfc", // hustler-amd denoiser/reflection steady-light hash
];

const RT_SHADOW_HASHES: &[&str] = &[
    "a1b20bc47e3c9597", // light.rs DISTANT[0]
    "e8c962358d862e3f", // light.rs DISTANT[1]
    "17829ac71aab4e8d", // light.rs DISTANT[2]
    "afeea48bbb9913ad", // light.rs DISTANT[3]
    "f0c7efd2aceb2aaa", // local_shadow.rs SKIN_PAIR.0
    "7d85c9cab3c80721", // local_shadow.rs SKIN_PAIR.1
    "75dd8eca48991f6f", // local_shadow.rs LINEAR_PAIR.0
    "66a58953109df25c", // local_shadow.rs LINEAR_PAIR.1
    "2f03a2df10503cef", // SUN_TILE_PACK
    "693d1d787d4a22eb", // RTShadowTrace32TemporalHQ_OneOver4RPP_Tiled
    "ffd9788ba9fec033", // RTShadowTrace32TemporalHQ_OneOver2RPP_Tiled
    "96ccb14ef981fd85", // CS_TraceShadowRays_Eighth
    "0873f80dd84a3c5c", // Shadow rays (mixed)
    "51ada146938b49a2", // Shadow rays (shared)
    "559d9f0184e15fe3", // Checkerboard shadow-ray tracer
    "32ed072b9f845048", // Laser light shadows
    "0ea6fac38d096770", // Shadow mask denoiser (packed LDS form)
    "002e93a6cc2aa355", // Local light RT shadow pass (shaders/replace)
    "07c93bfb77fecebb", // Local light RT shadow pass (shaders/replace)
    "0e64f14fae060d04", // Local light RT shadow pass (shaders/replace)
    "191ecaed66eea3b1", // Tiled cascade shadows (shaders/replace)
    "b1eb5db361c10621", // Local light shadow trace
    "dbdbf36298727135", // Local light shadow trace
    "7ec122fc9eedf367", // Tiled shadow trace
];

const WATER_GLASS_HASHES: &[&str] = &[
    "049459e0c78e0d50", // rr/water.rs BEGUN[0]
    "11276d0c8bbe180a", // rr/water.rs BEGUN[1]
    "441c0b3940ddfa2d", // rr/water.rs RESOLVED
    "3b91b8b7fbd36f87", // Water resolve of traced hits from G-buffer
    "780546beec578f2c", // Water temporal resolve (form 2)
    "8673201660135e58", // Water sky fallback
    "9a33a94e28209a2f", // Second water temporal resolve
    "a1e398046e064c21", // Water upscale with blur
    "cdaa46da629ca631", // First water temporal resolve
    "efa08e9c39dd660b", // Water upscale
    "5dc3b25986622949", // light.rs WATER[0] / transmission volumetrics
    "6f225b641c5b0708", // light.rs WATER[1] / transmission volumetrics (local lights)
    "1069ceb574bc92ca", // rr/glass.rs RESOLVED
    "34992f2b65a789a5", // light.rs GLASS / alpha temporal resolve
];

const VOLUMETRIC_HASHES: &[&str] = &[
    "89ed0b981f99573c", // Volumetrics resolve
    "c7fd991b910dc7fe", // Transmission volumetrics temporal pass
    "cad2edef5ecea3ba", // Transmission pass
];

const RASTER_SHADOW_CS_HASHES: &[&str] = &[
    "764ca63daec9c616", // Meshlet batch culler (paraboloid shadows)
    "e8dae012dd07a9ba", // Meshlet batch culler (paraboloid shadows, last frame)
];

const GBUFFER_CS_HASHES: &[&str] = &[
    "3b471c122be79b3e", // Meshlet batch culler
    "fc5e66f8f873d3bb", // Meshlet batch culler (last frame)
    "9146291b38ea9ce1", // Batch cull argument setup
    "1f1fbd86759b3da2", // Decal classification reducer (scalar)
    "b96880482a17f632", // Decal classification reducer (vector)
    "c4183d3cbee28e8e", // Projected-decal resolve (vector)
    "e4a9f58e3acfcf7b", // Projected-decal resolve (scalar)
    "2854b7f2e22168ed", // Near-plane tile classifier (early out)
    "374e035a642e7955", // Near-plane tile classifier (bounds check, early out)
    "5d6ccbb896943e8f", // Near-plane tile classifier
    "6f47c21364591991", // Near-plane tile classifier (bounds check)
    "7cd148448c6f5f5e", // Tile clear
    "d650520811a54b13", // Tile clear (bounds check)
    "aa1b3f9d32f16240", // Tile fill
    "d6328cc01ebc6026", // Tile fill (bounds check)
];

const LIGHTING_HASHES: &[&str] = &[
    "02384a60fda6f2d0", // light.rs PASSES[0]
    "731a39171b568298", // light.rs PASSES[1] / heat haze
    "e070816c3b889df0", // rr/skin.rs SCATTERS[0]
    "3fda18401a281695", // rr/skin.rs SCATTERS[1]
    "39f0e9aeb156a61c", // retail 1.0.2.1 light-sample shading mega-loop
    "8cb27ccf2d50c606", // retail 1.0.2.1 deferred light shading CS (`darner-shader/src/emit/mod.rs`)
    "5cf00dc39042edaf", // retail 1.0.2.1 deferred light shading CS (`darner-shader/src/emit/mod.rs`)
    "0f303afc7d91c03a", // retail 1.0.2.1 deferred light compute
    "3c5dd31989876547", // retail 1.0.2.1 deferred/volumetric lighting CS
    "db40744873920422", // retail 1.0.2.1 deferred/volumetric lighting CS
    "70b1e13de6df8585", // retail 1.0.2.1 deferred/volumetric lighting CS
    "869415c2d19e36f6", // retail 1.0.2.1 deferred/volumetric lighting CS
    "2fe078146e7045ff", // retail 1.0.2.1 deferred/volumetric lighting CS
    "b671c90cad4a71ee", // retail 1.0.2.1 deferred/volumetric lighting CS
    // Ray-marched local-light gather classes 0..31 (`darner-gpu/src/indirect.rs`, incl. 6697dff15287e544)
    "9c15f00bc28065f6", "dafaedf3b3cf3c09", "ab8bd5a9904baf76", "20ab5ea44cad8dca",
    "7398df71d31fc190", "4c97c2ac777ebc3c", "0d6e8ac93ccea91b", "962a7cfc5520cf4f",
    "2dc1a06791036e46", "8d0899ce5fcf72a7", "4a88a9732b2f30c4", "2d1a812e23c2b70f",
    "782e8e19cfa21ce1", "06796b9a23b4a7b1", "a9983f75e1e974a1", "4c9cd93d98b9347f",
    "6697dff15287e544", "d1934235b4c1a802", "b461734931c923ed", "5b919f378a79b1a1",
    "7a071f906f98311b", "542917a7b1af4dcd", "5e197ce95da2d6ad", "e510f34f4e2abadb",
    "e71c92f2a86c8760", "fb251bdc3c450bd3", "b90ad53ea8b086b0", "c5c4a7e31b5aa399",
    "13f18b271bfdaca6", "4fed4bf6248dbea2", "1ac5f63486c4698b", "95233550c259a69e",
];

/// Classifies a `clock.rs` GPU timestamp kind string into a high-level GTA VI [`PassGroup`].
pub(super) fn classify_kind(kind: &str) -> PassGroup {
    let lower = kind.to_ascii_lowercase();
    if lower.starts_with("rt unpack")
        || lower.starts_with("rt positions")
        || lower.starts_with("rt instances")
        || lower.starts_with("rt blas")
        || lower.starts_with("rt tlas")
        || lower.starts_with("rt compact")
        || lower.contains("bvh")
        || lower.contains("structures")
    {
        return PassGroup::Bvh;
    }
    if lower.contains("frame gen") || lower.contains("fsr fg") || lower.contains("dlssg") || lower.contains("present") {
        return PassGroup::FrameGen;
    }
    if lower.starts_with("fsr ") || lower.contains("upscal") || lower.contains("tonemap") || lower.contains("bloom") || lower.contains("post") {
        return PassGroup::PostFsr;
    }
    if lower.starts_with("back to the layouts")
        || lower.starts_with("depth-twin copy")
        || lower == "copies"
        || lower == "clears"
        || lower.starts_with("rows for the title")
        || lower == "lists of our own"
    {
        return PassGroup::BarriersCopies;
    }
    if RTGI_HASHES.iter().any(|h| lower.contains(h)) || lower.contains("rtgi") || lower.contains("diffuse gi") {
        return PassGroup::Rtgi;
    }
    if RT_SHADOW_HASHES.iter().any(|h| lower.contains(h)) || lower.contains("rt shadow") {
        return PassGroup::RtShadows;
    }
    if WATER_GLASS_HASHES.iter().any(|h| lower.contains(h)) || lower.contains("water") || lower.contains("glass") {
        return PassGroup::Water;
    }
    if LIGHTING_HASHES.iter().any(|h| lower.contains(h)) || lower.contains("light") {
        return PassGroup::Lighting;
    }
    if RT_REFLECTION_HASHES.iter().any(|h| lower.contains(h)) || lower.contains("reflect") {
        return PassGroup::RtReflections;
    }
    if VOLUMETRIC_HASHES.iter().any(|h| lower.contains(h))
        || lower.contains("volum")
        || lower.contains("cloud")
        || lower.contains("fog")
        || lower.contains("sky")
        || lower.contains("atmos")
    {
        return PassGroup::Volumetrics;
    }
    if RASTER_SHADOW_CS_HASHES.iter().any(|h| lower.contains(h)) {
        return PassGroup::Shadows;
    }
    if GBUFFER_CS_HASHES.iter().any(|h| lower.contains(h)) {
        return PassGroup::GBuffer;
    }
    // `recorder.rs` draw target notation: `draws ... to [<target1> <target2> ...]`.
    if let Some(targets) = lower.split(" to [").nth(1).and_then(|s| s.strip_suffix(']')) {
        let tokens: Vec<&str> = targets.split_whitespace().collect();
        let count = tokens.len();
        if count > 0
            && tokens.iter().all(|t| t.contains("d32") || t.contains("d16") || t.contains("depth") || t.contains("f40") || t.contains("f19"))
        {
            // Single- or dual-plane depth-only draw (`[tex136:Depth]` or `[tex12:Depth tex12:Depth]`) -> Shadows / Z-prepass.
            return PassGroup::Shadows;
        }
        if count >= 3 {
            return PassGroup::GBuffer;
        }
        if count > 0 {
            return PassGroup::Lighting;
        }
    }
    PassGroup::Other
}

/// Summarizes a `clock::Clock::finish_window()` report into a 100%-complete GPU Pass Breakdown
/// (`ms/frame` + `% of Graphics GPU` + `calls/f`), separating Graphics Queue (`queue == 0`, 100% of all
/// observed kinds with zero Top-25 truncation) from concurrent ACE Async Compute Queue (`queue == 1`).
/// Falls back cleanly to parsing `table` directly for synthetic/offline inputs.
pub(super) fn summarize_clock_table(table: &str, frames: u64) -> Option<String> {
    ensure_shutdown_flush_registered();
    if frames == 0 {
        return None;
    }
    if let Some(win) = clock::take_window_for_table(table, frames) {
        let mut gfx_ms = [0.0f64; PassGroup::COUNT];
        let mut gfx_calls = [0.0f64; PassGroup::COUNT];
        let mut cmp_ms = [0.0f64; PassGroup::COUNT];
        let mut cmp_calls = [0.0f64; PassGroup::COUNT];
        let mut gfx_kinds = 0usize;
        let mut cmp_kinds = 0usize;
        let mut other_gfx: Vec<(f64, f64, &str)> = Vec::new();
        for entry in &win.kinds {
            let trimmed = entry.name.trim();
            let group = classify_kind(trimmed);
            let idx = group as usize;
            if entry.queue == 0 {
                let m = entry.ms.max(0.0);
                let c = entry.calls.max(0.0);
                gfx_ms[idx] += m;
                gfx_calls[idx] += c;
                gfx_kinds += 1;
                if group == PassGroup::Other && m > 0.0 {
                    other_gfx.push((m, c, trimmed));
                }
            } else {
                cmp_ms[idx] += entry.ms.max(0.0);
                cmp_calls[idx] += entry.calls.max(0.0);
                cmp_kinds += 1;
            }
        }
        if gfx_kinds == 0 && cmp_kinds == 0 {
            return None;
        }
        let gfx_sum: f64 = gfx_ms.iter().sum();
        let overlap = gfx_sum - win.gfx_busy_ms;
        let (mut summary, _) = format_pass_breakdown(&gfx_ms, &gfx_calls, frames, 0);
        // Annotate complete graphics accounting (100% of observed kinds vs Top-25) and overlap delta.
        let header_detail = format!(
            "graphics queue: busy {:.2} ms / span {:.2} ms (idle {:.2} ms) | 100% of {} gfx kinds = {:.2} ms (list overlap {:+.2} ms)\n",
            win.gfx_busy_ms, win.gfx_span_ms, win.gfx_idle_ms, gfx_kinds, gfx_sum, overlap,
        );
        if let Some(nl) = summary.find('\n') {
            summary.insert_str(nl + 1, &header_detail);
        }
        let cmp_sum: f64 = cmp_ms.iter().sum();
        if cmp_kinds > 0 || win.cmp_busy_ms > 0.0 {
            let cmp_idle_pct = if win.cmp_span_ms > 0.0 { 100.0 * win.cmp_idle_ms / win.cmp_span_ms } else { 0.0 };
            summary.push_str(&format!(
                "--- ACE Async Compute Queue (concurrent, NOT in graphics total): busy {:.2} ms / span {:.2} ms | idle {:.2} ms ({:.1}%) | {} kinds ({:.2} ms) ---\n",
                win.cmp_busy_ms, win.cmp_span_ms, win.cmp_idle_ms, cmp_idle_pct, cmp_kinds, cmp_sum,
            ));
            let mut cmp_rows: Vec<(PassGroup, f64, f64)> = PassGroup::ALL
                .into_iter()
                .filter_map(|g| {
                    let (m, c) = (cmp_ms[g as usize], cmp_calls[g as usize]);
                    (m > 0.0 || c > 0.0).then_some((g, m, c))
                })
                .collect();
            cmp_rows.sort_by(|a, b| b.1.total_cmp(&a.1));
            for (i, (g, m, c)) in cmp_rows.iter().enumerate() {
                let pct = if cmp_sum > 0.0 { 100.0 * m / cmp_sum } else { 0.0 };
                summary.push_str(&format!("{:>4} | {:<20} | {:>9.3} | {:>5.1}% | {:>7.1}\n", i + 1, g.label(), m, pct, c));
            }
        }
        if !other_gfx.is_empty() {
            other_gfx.sort_by(|a, b| b.0.total_cmp(&a.0));
            let other_total = gfx_ms[PassGroup::Other as usize];
            let cs_ms: f64 = other_gfx.iter().filter(|(_, _, n)| n.starts_with("cs=")).map(|(m, _, _)| *m).sum();
            let draw_ms = (other_total - cs_ms).max(0.0);
            summary.push_str(&format!(
                "--- Unclassified gfx split ({} kinds, {other_total:.2} ms = compute {cs_ms:.2} ms + draws/other {draw_ms:.2} ms; Top-8): ---\n",
                other_gfx.len(),
            ));
            for (i, (m, c, name)) in other_gfx.iter().take(8).enumerate() {
                summary.push_str(&format!("  u{}: {:>6.3} ms ({:>5.1}x) {name}\n", i + 1, m, c));
            }
        }
        return Some(summary);
    }
    let mut ms_by_group = [0.0f64; PassGroup::COUNT];
    let mut calls_by_group = [0.0f64; PassGroup::COUNT];
    let mut parsed_any = false;
    for line in table.lines() {
        // Table rows: `   1 | gfx   |     4.250 |  24.1% |    12.0 |    354.2 | <kind>`
        let parts: Vec<&str> = line.split('|').collect();
        if parts.len() < 7 {
            continue;
        }
        if parts[0].trim().parse::<usize>().is_err() {
            continue;
        }
        let Ok(ms) = parts[2].trim().parse::<f64>() else { continue };
        let calls = parts[4].trim().parse::<f64>().unwrap_or(0.0);
        let kind = parts[6..].join("|");
        let group = classify_kind(kind.trim());
        let idx = group as usize;
        ms_by_group[idx] += ms.max(0.0);
        calls_by_group[idx] += calls.max(0.0);
        parsed_any = true;
    }
    if !parsed_any {
        return None;
    }
    let (summary, _) = format_pass_breakdown(&ms_by_group, &calls_by_group, frames, 0);
    Some(summary)
}

#[cfg(test)]
mod tests {
    use super::super::super::testgpu::{Gpu, committed};
    use super::*;

    #[test]
    fn gpu_profile_flag_and_clock_table_classifier_group_passes_cleanly() {
        assert!(!parse_enabled_flag(None));
        assert!(!parse_enabled_flag(Some("")));
        assert!(!parse_enabled_flag(Some("0")));
        assert!(!parse_enabled_flag(Some("off")));
        assert!(!parse_enabled_flag(Some("FALSE")));
        assert!(parse_enabled_flag(Some("1")));
        assert!(parse_enabled_flag(Some("true")));

        assert_eq!(classify_kind("RT BLAS update"), PassGroup::Bvh);
        assert_eq!(classify_kind("RT TLAS build"), PassGroup::Bvh);
        assert_eq!(classify_kind("FSR upscale"), PassGroup::PostFsr);
        assert_eq!(classify_kind("FSR clean + reactive"), PassGroup::PostFsr);
        assert_eq!(classify_kind("dispatch 7168dd781ca7efb9"), PassGroup::Rtgi);
        assert_eq!(classify_kind("cs=f22a76fcb967ee59"), PassGroup::Rtgi);
        assert_eq!(classify_kind("cs=34fb51b8a0312e82"), PassGroup::Rtgi);
        assert_eq!(classify_kind("cs=b58eb3ca6ee46427"), PassGroup::Rtgi);
        assert_eq!(classify_kind("cs=6d7fe7745ab9c6d8"), PassGroup::RtReflections);
        assert_eq!(classify_kind("cs=3592426e3e9142d8"), PassGroup::RtReflections);
        assert_eq!(classify_kind("dispatch a1b20bc47e3c9597"), PassGroup::RtShadows);
        assert_eq!(classify_kind("dispatch 049459e0c78e0d50"), PassGroup::Water);
        assert_eq!(classify_kind("dispatch 02384a60fda6f2d0"), PassGroup::Lighting);
        assert_eq!(classify_kind("back to the layouts between lists"), PassGroup::BarriersCopies);
        assert_eq!(classify_kind("draws mesh to [1920x1080f10 1920x1080f28 1920x1080f28 1920x1080f40]"), PassGroup::GBuffer);
        assert_eq!(classify_kind("draws shadow to [2048x2048f40]"), PassGroup::Shadows);
        assert_eq!(classify_kind("draws ms=d4111a6e6ea49d91 ps=c0a7fe77b1862e10 to [tex12:Depth tex12:Depth]"), PassGroup::Shadows);
        assert_eq!(classify_kind("cs=6697dff15287e544"), PassGroup::Lighting);
        assert_eq!(classify_kind("cs=2dc364df5d3278b8"), PassGroup::Rtgi);
        assert_eq!(classify_kind("cs=02737aba304c298a"), PassGroup::Rtgi);
        assert_eq!(classify_kind("cs=bc6ca78d5425c179"), PassGroup::Rtgi);
        assert_eq!(classify_kind("cs=96ccb14ef981fd85"), PassGroup::RtShadows);
        assert_eq!(classify_kind("cs=693d1d787d4a22eb"), PassGroup::RtShadows);
        assert_eq!(classify_kind("cs=764ca63daec9c616"), PassGroup::Shadows);
        assert_eq!(classify_kind("cs=230256e20bfd61ab"), PassGroup::RtReflections);
        assert_eq!(classify_kind("FSR FG interpolate"), PassGroup::FrameGen);

        let sample_table = "\
=== DARNER GPU PROFILE (over 300 frames, 0 lists had no clock) ===
queue graphics: busy  18.00 ms / span  20.00 ms | queue_idle   2.00 ms (10.0%) |  42.0 lists/f
rank | queue |  ms/frame | % busy | calls/f |  us/call | kind
-----+-------+-----------+--------+---------+----------+----------------------------------
   1 | gfx   |     4.500 |  25.0% |     2.0 |   2250.0 | dispatch 7168dd781ca7efb9
   2 | gfx   |     3.000 |  16.7% |    40.0 |     75.0 | draws mesh to [1920x1080f10 1920x1080f28 1920x1080f28 1920x1080f40]
   3 | gfx   |     2.500 |  13.9% |     4.0 |    625.0 | RT BLAS update
   4 | gfx   |     2.000 |  11.1% |     1.0 |   2000.0 | RT TLAS build
   5 | gfx   |     1.800 |  10.0% |     1.0 |   1800.0 | FSR upscale
   6 | gfx   |     1.500 |   8.3% |     2.0 |    750.0 | dispatch a1b20bc47e3c9597
   7 | gfx   |     1.200 |   6.7% |     2.0 |    600.0 | dispatch 049459e0c78e0d50
   8 | gfx   |     1.000 |   5.6% |     6.0 |    166.7 | back to the layouts between lists
   9 | gfx   |     0.500 |   2.8% |     1.0 |    500.0 | draws shadow to [2048x2048f40]
";
        let summary = summarize_clock_table(sample_table, 300).expect("summary");
        assert!(summary.contains("over 300 frames, total 18.00 ms/frame"), "{summary}");
        // BVH (2.5 + 2.0 = 4.5 ms) and RTGI (4.5 ms) tie at #1/#2 (25.0% each), ahead of GBuffer (3.0 ms, 16.7%).
        assert!(summary.contains("BVH / RT Structures") && summary.contains("4.500") && summary.contains("25.0%"), "{summary}");
        assert!(summary.contains("RTGI") && summary.contains("GBuffer & Geometry") && summary.contains("Post / FSR Upscale"), "{summary}");
        assert!(summary.contains("RT Shadows") && summary.contains("Water & Glass") && summary.contains("Shadows (Raster)"), "{summary}");
        assert_eq!(summarize_clock_table(sample_table, 0), None);
    }

    /// Live RX 6950 XT silicon proof: 3-frame-in-flight timestamp ring measures real GPU workloads across 9 frames
    /// with zero CPU stalls, exact sub-millisecond readback ordering (heavy > medium > light), and 0 D3D12 debug complaints.
    #[test]
    fn live_gpu_three_frame_ring_measures_pass_breakdown_with_zero_debug_complaints() {
        let Some(gpu) = Gpu::get() else { return };
        let mut profiler = GpuPassProfiler::new(&gpu.device, &gpu.queue).expect("GpuPassProfiler::new on live RX 6950 XT");

        let large_bytes = 32u64 << 20;
        let medium_bytes = 8u64 << 20;
        let small_bytes = 256u64;
        let src = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, large_bytes, D3D12_RESOURCE_FLAG_NONE);
        let dst = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, large_bytes, D3D12_RESOURCE_FLAG_NONE);

        // Run 9 frames (3 full wraps of the 3-frame ring!).
        for frame in 1..=9u64 {
            let completed = frame.saturating_sub(1);
            let slot = profiler.begin_frame(completed).expect("ring slot available after previous fence completed");
            gpu.run(|list| {
                let s_rtgi = profiler.begin_scope(list, slot, PassGroup::Rtgi).unwrap();
                // SAFETY: valid 32 MiB device buffers.
                unsafe { list.CopyBufferRegion(&dst, 0, &src, 0, large_bytes) };
                profiler.end_scope(list, s_rtgi);

                let s_bvh = profiler.begin_scope(list, slot, PassGroup::Bvh).unwrap();
                // SAFETY: valid 8 MiB slice.
                unsafe { list.CopyBufferRegion(&dst, 0, &src, 0, medium_bytes) };
                profiler.end_scope(list, s_bvh);

                let s_fsr = profiler.begin_scope(list, slot, PassGroup::PostFsr).unwrap();
                // SAFETY: valid 256 B slice.
                unsafe { list.CopyBufferRegion(&dst, 0, &src, 0, small_bytes) };
                profiler.end_scope(list, s_fsr);

                profiler.end_frame(list, slot, frame);
            });
        }
        // Harvest final frame (fence 9 completed inside `gpu.run`).
        profiler.harvest(9);
        assert_eq!(profiler.resolved_frames(), 9);

        let (report, stats) = profiler.take_report().expect("non-empty GPU pass breakdown");
        println!("{report}");
        assert_eq!(stats.len(), 3, "exactly 3 pass groups recorded: {stats:?}");
        assert_eq!(stats[0].group, Some(PassGroup::Rtgi), "32 MiB RTGI workload must rank #1: {stats:?}");
        assert_eq!(stats[1].group, Some(PassGroup::Bvh), "8 MiB BVH workload must rank #2: {stats:?}");
        assert_eq!(stats[2].group, Some(PassGroup::PostFsr), "256 B FSR workload must rank #3: {stats:?}");
        assert!(stats[0].ms_per_frame > stats[1].ms_per_frame && stats[1].ms_per_frame > stats[2].ms_per_frame, "{stats:?}");
        let pct_sum: f64 = stats.iter().map(|s| s.pct_of_frame).sum();
        assert!((pct_sum - 100.0).abs() < 0.2, "percentages must sum to ~100%: {pct_sum}");
        assert!(profiler.take_report().is_none(), "window resets cleanly after take_report");

        let complaints = gpu.complaints();
        assert!(complaints.is_empty(), "D3D12 debug complaints on gpu_profile: {}", complaints.join(" | "));
    }

    /// Wave 18B silicon proof: verifies BOTH automatic cadence flushing (`flush_if_due`) AND automatic partial-window
    /// `Drop` + `Clock` shutdown flushing write complete Top-12 pass summaries to disk (`gpu-profile.txt`) even for
    /// short `< 300`-frame sessions, with zero duplicate writes and `0` D3D12 debug complaints.
    #[test]
    fn live_gpu_cadence_drop_and_clock_shutdown_flush_write_complete_profile() {
        use super::super::super::recorder::Open;
        use windows::core::Interface;

        let Some(gpu) = Gpu::get() else { return };
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
        let prof_path = std::env::temp_dir().join(format!("darner-wave18b-gpu-profile-{}-{stamp}.txt", std::process::id()));
        let clock_path = std::env::temp_dir().join(format!("darner-wave18b-clock-profile-{}-{stamp}.txt", std::process::id()));
        struct Cleanup(PathBuf, PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
                let _ = std::fs::remove_file(&self.1);
            }
        }
        let _cleanup = Cleanup(prof_path.clone(), clock_path.clone());

        let bytes = 8u64 << 20;
        let src = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, bytes, D3D12_RESOURCE_FLAG_NONE);
        let dst = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, bytes, D3D12_RESOURCE_FLAG_NONE);

        // 1) `GpuPassProfiler` cadence flush (every 3 frames) + partial 2-frame `Drop` flush (with `ID3D12Fence` auto-harvest!).
        {
            let fence: ID3D12Fence = unsafe { gpu.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.expect("CreateFence");
            let mut profiler = GpuPassProfiler::new(&gpu.device, &gpu.queue)
                .expect("GpuPassProfiler::new")
                .with_fence(fence.clone())
                .with_dump_path(&prof_path)
                .with_cadence(3);
            for frame in 1..=5u64 {
                let slot = profiler.begin_frame(frame.saturating_sub(1)).expect("slot");
                gpu.run(|list| {
                    let s_bvh = profiler.begin_scope(list, slot, PassGroup::Bvh).unwrap();
                    // SAFETY: valid 8 MiB buffers.
                    unsafe { list.CopyBufferRegion(&dst, 0, &src, 0, bytes) };
                    profiler.end_scope(list, s_bvh);
                    let s_fsr = profiler.begin_scope(list, slot, PassGroup::PostFsr).unwrap();
                    // SAFETY: valid 256 B slice.
                    unsafe { list.CopyBufferRegion(&dst, 0, &src, 0, 256) };
                    profiler.end_scope(list, s_fsr);
                    profiler.end_frame(list, slot, frame);
                });
                // Signal fence to match completed `gpu.run`; leave final frame unharvested to prove `Drop` harvests via `fence`!
                unsafe { fence.Signal(frame) }.expect("Signal");
                if frame < 5 {
                    profiler.harvest(frame);
                }
                let flushed = profiler.flush_if_due();
                if frame == 3 {
                    assert!(flushed.is_some(), "cadence flush must trigger exactly at frame 3");
                } else {
                    assert!(flushed.is_none(), "no premature cadence flush at frame {frame}");
                }
            }
            assert_eq!(profiler.resolved_frames(), 1, "frame 4 harvested; frame 5 awaits Drop fence harvest");
            // `profiler` drops here -> MUST auto-harvest frame 5 via `fence` and flush the 2-frame window to `prof_path`!
        }
        let prof_disk = std::fs::read_to_string(&prof_path).expect("gpu-profile dump written by cadence + Drop");
        assert!(prof_disk.contains("over 3 frames"), "cadence dump missing:\n{prof_disk}");
        assert!(prof_disk.contains("over 2 frames"), "partial-window Drop dump missing:\n{prof_disk}");
        assert!(prof_disk.contains("BVH / RT Structures") && prof_disk.contains("Post / FSR Upscale"), "{prof_disk}");

        // 2) `clock::Clock` partial-window shutdown flush (`4` frames < 300-frame `say()` boundary!).
        let clk = clock::Clock::new(&gpu.device).expect("Clock::new");
        for f in 0..4usize {
            let mut marks = Vec::new();
            gpu.run(|list| {
                let mut open = Open { list: list.cast().unwrap(), number: f, name: 0, marks: Vec::new(), crumbs: Vec::new(), traces: false, touch: None };
                clk.mark(&mut open, clock::RT_UNPACK, || "RT unpack".into());
                // SAFETY: valid 8 MiB copy.
                unsafe { open.list.CopyBufferRegion(&dst, 0, &src, 0, bytes) };
                clk.mark(&mut open, clock::FSR_UPSCALE, || "FSR upscale".into());
                // SAFETY: valid 256 B copy.
                unsafe { open.list.CopyBufferRegion(&dst, 0, &src, 0, 256) };
                clk.close(&mut open);
                marks = open.marks;
            });
            clk.landed(0, f, &marks);
            clk.frame();
        }
        assert!(
            flush_clock_window_with(&clk, "shutdown", |text| {
                append_profile_file(&clock_path, text).expect("append shutdown profile");
            }),
            "partial 4-frame window must flush cleanly on shutdown"
        );
        // Immediate second shutdown flush must be an idempotent no-op (zero duplicate empty tables).
        assert!(
            !flush_clock_window_with(&clk, "shutdown", |text| {
                append_profile_file(&clock_path, text).expect("append");
            }),
            "already-flushed window must not write duplicate empty output"
        );
        let clock_disk = std::fs::read_to_string(&clock_path).expect("clock shutdown dump written");
        assert!(clock_disk.contains("=== SOLSTICE VI GPU PROFILE (over 4 frames"), "{clock_disk}");
        assert!(clock_disk.contains("=== SOLSTICE GPU PASS BREAKDOWN (Top-12 over 4 frames"), "{clock_disk}");
        assert!(clock_disk.contains("BVH / RT Structures") && clock_disk.contains("Post / FSR Upscale"), "{clock_disk}");

        let complaints = gpu.complaints();
        assert!(complaints.is_empty(), "D3D12 debug complaints on shutdown flush test: {}", complaints.join(" | "));
    }

    /// Wave 25B proof: verifies that `summarize_clock_table` aggregates 100% of `Clock::finish_window()` kinds
    /// (including >25 long-tail kinds truncated out of Top-25!), separates concurrent ACE compute (`queue 1`)
    /// from Graphics (`queue 0`), and accurately classifies `f22a76fcb967ee59` (RTGI) + `6d7fe7745ab9c6d8` (RT Reflections).
    #[test]
    fn wave25_full_window_pass_breakdown_aggregates_all_kinds_and_separates_ace() {
        use super::super::super::recorder::Open;
        use windows::core::Interface;

        let Some(gpu) = Gpu::get() else { return };
        let clk = clock::Clock::new(&gpu.device).expect("Clock::new");
        let bytes = 512u64 << 10;
        let src = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, bytes, D3D12_RESOURCE_FLAG_NONE);
        let dst = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, bytes, D3D12_RESOURCE_FLAG_NONE);

        // Record 32 distinct graphics kinds (> TOP_N = 25!) plus 1 ACE compute kind.
        let mut gfx_marks = Vec::new();
        gpu.run(|list| {
            let mut open = Open { list: list.cast().unwrap(), number: 0, name: 0, marks: Vec::new(), crumbs: Vec::new(), traces: false, touch: None };
            clk.mark(&mut open, 0xf22a_76fc_b967_ee59, || "cs=f22a76fcb967ee59".into());
            // SAFETY: valid 512 KiB copy.
            unsafe { open.list.CopyBufferRegion(&dst, 0, &src, 0, bytes) };
            clk.mark(&mut open, 0x6d7f_e774_5ab9_c6d8, || "cs=6d7fe7745ab9c6d8".into());
            // SAFETY: valid 256 KiB copy.
            unsafe { open.list.CopyBufferRegion(&dst, 0, &src, 0, bytes / 2) };
            // 30 distinct G-Buffer draw permutations (ranks #3..#32 -> 7+ fall below TOP_N = 25!).
            for k in 0..30u64 {
                let id = 0x1000 + k;
                clk.mark(&mut open, id, || format!("draws ms=a{k:015x} ps=b{k:015x} to [tex45:Target tex55:Target tex79:Target tex35:Depth]"));
                // SAFETY: valid 4 KiB copy per draw kind.
                unsafe { open.list.CopyBufferRegion(&dst, 0, &src, 0, 4096) };
            }
            clk.close(&mut open);
            gfx_marks = open.marks;
        });
        clk.landed(0, 0, &gfx_marks);

        let mut cmp_marks = Vec::new();
        gpu.run(|list| {
            let mut open = Open { list: list.cast().unwrap(), number: 1, name: 0, marks: Vec::new(), crumbs: Vec::new(), traces: false, touch: None };
            clk.mark(&mut open, clock::RT_TLAS_BUILD, || "RT TLAS build (ACE)".into());
            // SAFETY: valid 256 KiB copy representing ACE compute work.
            unsafe { open.list.CopyBufferRegion(&dst, 0, &src, 0, bytes / 2) };
            clk.close(&mut open);
            cmp_marks = open.marks;
        });
        clk.landed(1, 1, &cmp_marks);
        clk.frame();

        let report = clk.finish_window();
        let summary = summarize_clock_table(&report.table, report.frames).expect("full breakdown");
        assert!(summary.contains("100% of 32 gfx kinds"), "must aggregate all 32 gfx kinds past TOP_N=25:\n{summary}");
        assert!(summary.contains("RTGI"), "f22a76fcb967ee59 must classify as RTGI:\n{summary}");
        assert!(summary.contains("RT Reflections"), "6d7fe7745ab9c6d8 must classify as RT Reflections:\n{summary}");
        assert!(summary.contains("GBuffer & Geometry"), "all 30 GBuffer kinds must aggregate:\n{summary}");
        assert!(summary.contains("ACE Async Compute Queue (concurrent, NOT in graphics total)"), "ACE must be separated:\n{summary}");
        // Verify GBuffer calls/f equals all 30.0 (not truncated to 22.0 by TOP_N=25!).
        let gbuf_line = summary.lines().find(|l| l.contains("GBuffer & Geometry")).expect("GBuffer row");
        assert!(gbuf_line.contains("30.0"), "expected all 30 GBuffer kinds counted (not truncated by TOP_N=25): {gbuf_line}");

        let complaints = gpu.complaints();
        assert!(complaints.is_empty(), "D3D12 debug complaints: {}", complaints.join(" | "));
    }
}
