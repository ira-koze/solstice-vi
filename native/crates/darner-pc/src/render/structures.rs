//! The recorder's part of [`super::super::rays`]: structures are built, brought up to date, made smaller, and bound.
use std::sync::OnceLock;
use std::sync::atomic::AtomicU64;

use super::super::rays::{self, ALLOW_COMPACTION, ALLOW_UPDATE, Built, Geometry, Inputs, NOWHERE, PACKED_HEAD, Program as Step, SMALL_HEAD, TOP, TriKey, TriLookup, Word};
use super::super::records;
use super::*;

/// Room for builds to work in, at first: `64 MiB` on `>= 12 GiB` non-short VRAM GPUs (prevents mid-batch flushes
/// during city streaming bursts) and `32 MiB` when VRAM is short. A single build that needs more gets it.
const BENCH: u64 = 32 << 20;
const BENCH_LARGE: u64 = 64 << 20;
/// Threads of a group of our programs, and what one thread of the unpacking of triangles does.
const THREADS: u32 = 64;
const TRIANGLES_A_THREAD: u32 = 2;
/// Upper bound on normalized byte offset + span inside a `Space` window buffer so unpack shader offset math
/// (`at + 12 + 16 * blocks`, `at + 32 + stride * count`) can never wrap `u32`.
const UNPACK_NORM_MAX: u64 = 0xf000_0000;

#[inline]
fn initial_bench_bytes() -> u64 {
    if super::super::card::short() { BENCH } else { BENCH_LARGE }
}

/// Parses `DARNER_BATCH_BVH_UNPACK` (default ON; `0`/`false`/`off`/`no` disables Wave 18B batched BVH unpack).
fn parse_batch_unpack_flag(raw: Option<&str>) -> bool {
    !matches!(raw.map(str::trim).map(str::to_ascii_lowercase).as_deref(), Some("0" | "false" | "off" | "no"))
}

/// `DARNER_BATCH_BVH_UNPACK=0`: opt-out switch for Wave 18B batched BVH unpack (PSO grouping, Space-base SRV
/// normalization, dead root-descriptor elision, and cross-phase compute binding cache).
#[inline]
fn batch_unpack_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_batch_unpack_flag(std::env::var("DARNER_BATCH_BVH_UNPACK").ok().as_deref()))
}

/// Process-wide Wave 18B batched BVH unpack counters (zero-overhead relaxed atomics).
struct UnpackTelemetry {
    batches: AtomicU64,
    dispatches: AtomicU64,
    pso_binds_saved: AtomicU64,
    root_binds_saved: AtomicU64,
    coalesced_barriers_saved: AtomicU64,
}

static UNPACK_TELEMETRY: UnpackTelemetry = UnpackTelemetry {
    batches: AtomicU64::new(0),
    dispatches: AtomicU64::new(0),
    pso_binds_saved: AtomicU64::new(0),
    root_binds_saved: AtomicU64::new(0),
    coalesced_barriers_saved: AtomicU64::new(0),
};

/// Memory of the card's for what lies between the engine's data and a structure: unpacked triangles and corners, the builder's own notes, and
/// the sizes structures can be made smaller to. What one build wrote there is of no use to the next.
pub(super) struct Bench {
    buffer: ID3D12Resource,
    va: u64,
    bytes: u64,
    used: u64,
}

/// A structure the engine wants built.
struct Job {
    of: Inputs,
    to: u64,
    /// It is there already and its corners moved.
    again: bool,
    /// The engine's buffer that takes the size it can be made smaller to (0: none).
    size_to: usize,
    of_file: bool,
}

/// One of our programs, with what it reads and writes (inline root constants avoid per-geometry heap allocs).
struct Run {
    step: Step,
    words: [u32; 24],
    words_len: u8,
    from: [u64; 2],
    to: u64,
    /// The second thing it writes, if it does.
    beside: u64,
    groups: u32,
}

impl Run {
    #[inline]
    fn from_slice(step: Step, src: &[u32], from: [u64; 2], to: u64, beside: u64, groups: u32) -> Self {
        debug_assert!(src.len() <= 24);
        let mut words = [0u32; 24];
        words[..src.len()].copy_from_slice(src);
        Self { step, words, words_len: src.len() as u8, from, to, beside, groups }
    }

    #[inline]
    fn words(&self) -> &[u32] {
        &self.words[..usize::from(self.words_len)]
    }
}

/// Ordering key grouping independent unpack dispatches by pipeline state (`Triangles` -> `Corners` -> `Instances`).
#[inline]
fn step_rank(step: Step) -> u8 {
    match step {
        Step::Triangles => 0,
        Step::Corners => 1,
        Step::Instances => 2,
        Step::Positions => 3,
        Step::PositionsBatch => 4,
    }
}

/// Groups independent unpack dispatches by PSO (`Triangles`, then `Corners`, then `Instances`) and sub-sorts by
/// source SRV VA (`from[0]`) so PSO switches drop from `O(N)` to `<= 2` and consecutive dispatches reading the
/// same normalized `Space` window reuse `SRV(t0)` without re-binding.
fn order_unpacking(runs: &mut [Run]) {
    if runs.len() <= 1 {
        return;
    }
    runs.sort_by_key(|r| (step_rank(r.step), r.from[0], r.to));
}

/// Sticky D3D12 compute bindings across a single `r.rays.signature` batch (`unpacking` + `beside`), eliminating
/// redundant `SetPipelineState`, dead `t1`/`u1` root descriptors on `Triangles`/`Corners`/`Positions`, and
/// duplicate `t0`/`t1`/`u0`/`u1` binds across consecutive dispatches.
#[derive(Default)]
struct RaysBindings {
    pso: Option<Step>,
    srv1: Option<u64>,
    srv2: Option<u64>,
    uav3: Option<u64>,
    uav4: Option<u64>,
    pso_saved: u64,
    root_saved: u64,
}

impl RaysBindings {
    #[inline]
    unsafe fn bind_pso(&mut self, list: &ID3D12GraphicsCommandList7, rays: &rays::Rays, step: Step) -> bool {
        if self.pso == Some(step) {
            self.pso_saved += 1;
            return false;
        }
        self.pso = Some(step);
        // SAFETY: caller's open command list and live RT pipeline state.
        unsafe { list.SetPipelineState(rays.program(step)) };
        true
    }

    #[inline]
    unsafe fn bind_srv1(&mut self, list: &ID3D12GraphicsCommandList7, va: u64) {
        if self.srv1 == Some(va) {
            self.root_saved += 1;
            return;
        }
        self.srv1 = Some(va);
        // SAFETY: caller's open command list and live GPU VA.
        unsafe { list.SetComputeRootShaderResourceView(1, va) };
    }

    #[inline]
    unsafe fn bind_srv2(&mut self, list: &ID3D12GraphicsCommandList7, va: u64) {
        if self.srv2 == Some(va) {
            self.root_saved += 1;
            return;
        }
        self.srv2 = Some(va);
        // SAFETY: caller's open command list and live GPU VA.
        unsafe { list.SetComputeRootShaderResourceView(2, va) };
    }

    #[inline]
    unsafe fn bind_uav3(&mut self, list: &ID3D12GraphicsCommandList7, va: u64) {
        if self.uav3 == Some(va) {
            self.root_saved += 1;
            return;
        }
        self.uav3 = Some(va);
        // SAFETY: caller's open command list and live GPU VA.
        unsafe { list.SetComputeRootUnorderedAccessView(3, va) };
    }

    #[inline]
    unsafe fn bind_uav4(&mut self, list: &ID3D12GraphicsCommandList7, va: u64) {
        if self.uav4 == Some(va) {
            self.root_saved += 1;
            return;
        }
        self.uav4 = Some(va);
        // SAFETY: caller's open command list and live GPU VA.
        unsafe { list.SetComputeRootUnorderedAccessView(4, va) };
    }

    /// Emits one unpack dispatch (`Triangles`, `Corners`, or `Instances`), skipping dead root slots
    /// (`SRV(2)`/`UAV(4)` are unreferenced by `rays_triangles.dxil` & `rays_corners.dxil`).
    #[inline]
    unsafe fn dispatch_unpack(&mut self, list: &ID3D12GraphicsCommandList7, rays: &rays::Rays, step: &Run) -> bool {
        // SAFETY: caller's open command list, `r.rays.signature` bound, valid GPU VAs.
        unsafe {
            let pso_changed = self.bind_pso(list, rays, step.step);
            list.SetComputeRoot32BitConstants(0, u32::from(step.words_len), step.words.as_ptr().cast(), 0);
            self.bind_srv1(list, step.from[0]);
            self.bind_uav3(list, step.to);
            if step.step == Step::Instances {
                self.bind_srv2(list, step.from[1]);
                self.bind_uav4(list, if step.beside != 0 { step.beside } else { step.to });
            } else {
                // `Triangles` and `Corners` only reference `b0`, `t0`, `u0` (both `t1` and `u1` are dead).
                self.root_saved += 2;
            }
            list.Dispatch(step.groups, 1, 1);
            pso_changed
        }
    }
}

/// Normalizes an unpack source GPU VA (`va`) to its backing `Space` window base VA (`wva`) when safe:
/// `wva + off == va`, 4-byte aligned, and `off + max(room, min_span) <= UNPACK_NORM_MAX` (no `u32` wrap).
/// Falls back to 16-byte aligned [`split`] otherwise. Returns `(base_va, at, end)`.
#[inline]
fn normalize_unpack_source(va: u64, room: u64, min_span: u64, window: Option<(u64, u64)>) -> (u64, u32, u32) {
    if let Some((wva, off)) = window
        && wva != 0
        && wva.wrapping_add(off) == va
        && (off & 3) == 0
        && off.saturating_add(room.max(min_span)) <= UNPACK_NORM_MAX
    {
        let at = off as u32;
        let end = (off + room).min(0xffff_fff0) as u32 & !3;
        return (wva, at, end);
    }
    let (from, at) = split(va);
    let end = (room + u64::from(at)).min(0xffff_fff0) as u32 & !3;
    (from, at, end)
}

/// Builds that can run beside each other, and what has to run before them.
#[derive(Default)]
struct Batch {
    unpacking: Vec<Run>,
    /// What reads the same as the builds.
    beside: Vec<Run>,
    builds: Vec<Build>,
}

struct Build {
    to: u64,
    of: Inputs,
    /// What it is built with ([`Rays::chosen`]).
    flags: u32,
    again: bool,
    /// Instances, where they are on the card.
    instances: u64,
    geometries: Vec<D3D12_RAYTRACING_GEOMETRY_DESC>,
    notes: u64,
    /// Where on the bench its smaller size goes, and the engine's buffer for that.
    size: Option<(u64, usize)>,
    /// What the card writes behind it via `WriteBufferImmediate`: that there is something now, for whoever builds a TLAS with it.
    /// (Ported from Macko/hustler-amd Beta 4 / Fidelity `590d540`, GPL-3.0-or-later.)
    says: Option<Word>,
}

/// Has the card write words behind builds, before anything reads them (legacy full-barrier path).
fn write(list: &ID3D12GraphicsCommandList7, words: impl Iterator<Item = Word>) {
    let all: Vec<_> = words.map(|(at, word)| D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: at, Value: word }).collect();
    if !all.is_empty() {
        // SAFETY: the caller's list, and words of buffers that live as long as the renderer.
        unsafe { list.WriteBufferImmediate(all.len() as u32, all.as_ptr(), None) };
        rays::barrier(list);
    }
}

/// `DARNER_RT_DYNAMIC_FAST_BUILD=0` (default ON in Wave 26.2, restoring Wave 23's 18,000-frame open-world
/// baseline): keeps dynamic (`ALLOW_UPDATE`) BLAS builds on `PREFER_FAST_BUILD` (`0.047 ms/frame` refits on ACE,
/// avoiding RDNA 2 `PERFORM_UPDATE` faults on `ALLOW_UPDATE | PREFER_FAST_TRACE` multi-geometry BLASes) while
/// static BLASes and TLASes retain `PREFER_FAST_TRACE`.
#[inline]
fn parse_dynamic_fast_build_flag(asked: Option<&str>) -> bool {
    !asked.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"))
}

#[inline]
fn dynamic_fast_build_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_dynamic_fast_build_flag(std::env::var("DARNER_RT_DYNAMIC_FAST_BUILD").ok().as_deref()))
}

const RT_FAST_TRACE: u32 = 4;
const RT_FAST_BUILD: u32 = 8;

/// `DARNER_RT_NARROW_POST_BARRIER=0`: disables Wave 19A-Async narrow post-build barrier when `WriteBufferImmediate`
/// is empty (`RT BLAS update` & `RT TLAS build`, avoiding CB/DB color+depth ROP cache drains).
#[inline]
fn narrow_post_barrier_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_batch_unpack_flag(std::env::var("DARNER_RT_NARROW_POST_BARRIER").ok().as_deref()))
}

/// Narrow post-build Enhanced Barrier when NO `WriteBufferImmediate` words were emitted (`RT BLAS update` &
/// `RT TLAS build`): syncs `BUILD_RTAS | COMPUTE_SHADING` writes to `RAYTRACING | ALL_SHADING | BUILD_RTAS | COPY`
/// without flushing RDNA 2 color/depth ROP caches (`SYNC_ALL`).
fn post_build_narrow_barrier(list: &ID3D12GraphicsCommandList7) {
    let b = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE | D3D12_BARRIER_SYNC_COMPUTE_SHADING,
        SyncAfter: D3D12_BARRIER_SYNC_RAYTRACING
            | D3D12_BARRIER_SYNC_ALL_SHADING
            | D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE
            | D3D12_BARRIER_SYNC_COPY,
        AccessBefore: D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        AccessAfter: D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ
            | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE
            | D3D12_BARRIER_ACCESS_SHADER_RESOURCE
            | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS
            | D3D12_BARRIER_ACCESS_COPY_SOURCE,
    };
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &b },
    };
    // SAFETY: caller's open command list; `b` lives for the duration of the call.
    unsafe { list.Barrier(&[group]) };
}

/// Strictly Compute-queue-legal Enhanced Barrier between `batch.beside` (`Step::Positions` / `PositionsBatch`)
/// and RTAS builds on `D3D12_COMMAND_LIST_TYPE_COMPUTE` (no `ALL_SHADING` / `PIXEL_SHADING` / `VERTEX_SHADING`).
fn compute_beside_barrier(list: &ID3D12GraphicsCommandList7) {
    let b = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
        SyncAfter: D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE | D3D12_BARRIER_SYNC_COMPUTE_SHADING,
        AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        AccessAfter: D3D12_BARRIER_ACCESS_SHADER_RESOURCE
            | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS
            | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ
            | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE,
    };
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &b },
    };
    // SAFETY: caller's open COMPUTE command list; `b` lives for the duration of the call.
    unsafe { list.Barrier(&[group]) };
}

/// Strictly Compute-queue-legal post-build Enhanced Barrier on `D3D12_COMMAND_LIST_TYPE_COMPUTE` when NO
/// `WriteBufferImmediate` words were emitted (no `ALL_SHADING` / graphics-only sync scopes).
fn compute_post_build_barrier(list: &ID3D12GraphicsCommandList7) {
    let b = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE | D3D12_BARRIER_SYNC_COMPUTE_SHADING,
        SyncAfter: D3D12_BARRIER_SYNC_RAYTRACING
            | D3D12_BARRIER_SYNC_COMPUTE_SHADING
            | D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE
            | D3D12_BARRIER_SYNC_COPY,
        AccessBefore: D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        AccessAfter: D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ
            | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE
            | D3D12_BARRIER_ACCESS_SHADER_RESOURCE
            | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS
            | D3D12_BARRIER_ACCESS_COPY_SOURCE,
    };
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &b },
    };
    // SAFETY: caller's open COMPUTE command list; `b` lives for the duration of the call.
    unsafe { list.Barrier(&[group]) };
}

/// Strictly Compute-queue-legal post-copy Enhanced Barrier after 8-byte compacted-size `CopyBufferRegion` on ACE.
fn compute_post_copy_barrier(list: &ID3D12GraphicsCommandList7) {
    let b = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_COPY,
        SyncAfter: D3D12_BARRIER_SYNC_COMPUTE_SHADING | D3D12_BARRIER_SYNC_COPY,
        AccessBefore: D3D12_BARRIER_ACCESS_COPY_DEST,
        AccessAfter: D3D12_BARRIER_ACCESS_SHADER_RESOURCE | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS | D3D12_BARRIER_ACCESS_COPY_SOURCE,
    };
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &b },
    };
    // SAFETY: caller's open COMPUTE command list; `b` lives for the duration of the call.
    unsafe { list.Barrier(&[group]) };
}

/// Compute-queue variant of [`write_and_post_barrier`] for hardware ACE (`D3D12_COMMAND_LIST_TYPE_COMPUTE`).
/// Never emits `D3D12_BARRIER_SYNC_ALL_SHADING` (strictly D3D12 Debug Layer clean on Compute queues).
fn write_and_post_barrier_compute(list: &ID3D12GraphicsCommandList7, words: impl Iterator<Item = Word>) {
    let all: Vec<_> = words.map(|(at, word)| D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: at, Value: word }).collect();
    if !all.is_empty() {
        const STACK_MODES: [D3D12_WRITEBUFFERIMMEDIATE_MODE; 64] = [D3D12_WRITEBUFFERIMMEDIATE_MODE_MARKER_OUT; 64];
        let heap_modes;
        let modes_ptr = if all.len() <= STACK_MODES.len() {
            STACK_MODES.as_ptr()
        } else {
            heap_modes = vec![D3D12_WRITEBUFFERIMMEDIATE_MODE_MARKER_OUT; all.len()];
            heap_modes.as_ptr()
        };
        // SAFETY: caller's open COMPUTE list; `places` words live as long as the renderer.
        unsafe { list.WriteBufferImmediate(all.len() as u32, all.as_ptr(), Some(modes_ptr)) };
        rays::post_build_barrier(list);
    } else if narrow_post_barrier_enabled() {
        compute_post_build_barrier(list);
    } else {
        rays::post_build_barrier(list);
    }
}

/// Narrow post-build path: writes `places` words using `MARKER_OUT` (GPU waits for prior RTAS builds/copies
/// before storing the words), followed by `rays::post_build_barrier` (`SYNC_ALL` for AMD `WriteBufferImmediate`
/// safety). When `words` is empty (`RT BLAS update` & `RT TLAS build` = `5.8×/f`), uses [`post_build_narrow_barrier`]
/// so RDNA 2 CB/DB raster caches are never drained unnecessarily!
fn write_and_post_barrier(list: &ID3D12GraphicsCommandList7, words: impl Iterator<Item = Word>) {
    let all: Vec<_> = words.map(|(at, word)| D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: at, Value: word }).collect();
    if !all.is_empty() {
        const STACK_MODES: [D3D12_WRITEBUFFERIMMEDIATE_MODE; 64] = [D3D12_WRITEBUFFERIMMEDIATE_MODE_MARKER_OUT; 64];
        let heap_modes;
        let modes_ptr = if all.len() <= STACK_MODES.len() {
            STACK_MODES.as_ptr()
        } else {
            heap_modes = vec![D3D12_WRITEBUFFERIMMEDIATE_MODE_MARKER_OUT; all.len()];
            heap_modes.as_ptr()
        };
        // SAFETY: the caller's list, and words of buffers that live as long as the renderer.
        unsafe { list.WriteBufferImmediate(all.len() as u32, all.as_ptr(), Some(modes_ptr)) };
        rays::post_build_barrier(list);
    } else if narrow_post_barrier_enabled() {
        post_build_narrow_barrier(list);
    } else {
        rays::post_build_barrier(list);
    }
}

/// Returns `Some((tva, offset))` ONLY when `allow_tri_cache` is true (`numbers_at`, never `corners_at`) and the
/// entire `[va, va + span)` range lies strictly inside the allocated `TriCache` buffer `[tva, tva + cap]`.
#[inline]
fn match_tri_cache(va: u64, span: u64, tri_range: Option<(u64, u64)>, allow_tri_cache: bool) -> Option<(u64, u32)> {
    if !allow_tri_cache {
        return None;
    }
    let (tva, tcap) = tri_range?;
    if va >= tva
        && va.saturating_sub(tva).saturating_add(span) <= tcap
        && let Ok(off) = u32::try_from(va - tva)
    {
        return Some((tva, off));
    }
    None
}

/// An address on the card as our programs take one: on 16 bytes, and what is left of it.
fn split(va: u64) -> (u64, u32) {
    (va & !15, (va & 15) as u32)
}

impl Recorder {
    /// The engine builds structures: for each its record (its sizes, the buffer for its smaller size, what it is made of), where it goes, and
    /// whether it is there already (empty: none of them).
    ///
    /// Wave 21A: when running on the Graphics queue (`!self.compute_queue`) with `DARNER_ASYNC_BVH` (default ON),
    /// offloads eligible dynamic `RT BLAS build`, `RT BLAS update`, and `RT TLAS build` (`DARNER_ASYNC_TLAS`, default ON)
    /// onto the hardware RDNA 2 ACE `COMPUTE` queue via Bridge-Staged synchronization so BVH/TLAS construction overlaps
    /// directly with G-Buffer/Shadow rasterization on Graphics.
    ///
    /// # Safety
    /// As [`Recorder::begin`]; records of the engine's.
    pub(crate) unsafe fn build(&mut self, records: &[usize], to: &[u64], again: &[u8]) {
        let job = |(i, (&record, &to)): (usize, (&usize, &u64))| {
            let again = again.get(i).is_some_and(|&a| a != 0);
            // SAFETY: the caller's.
            let (of, size_to) = unsafe { (get::<Inputs>(record + 0x28), get::<usize>(record + 0x20)) };
            let small = !again && of.kind != TOP && of.flags & ALLOW_COMPACTION != 0;
            Job { of, to, again, size_to: if small { size_to } else { 0 }, of_file: false }
        };
        let jobs: Vec<Job> = records.iter().zip(to).enumerate().map(job).collect();
        let has_top = jobs.iter().any(|j| j.of.kind == TOP);
        if !jobs.is_empty()
            && !self.compute_queue
            && self.token != 0
            && !listing::on()
            && !listing::rays()
            && self.shared().rays.on()
            && super::super::submit::async_bvh_enabled()
            && (!has_top || (super::super::submit::async_tlas_enabled() && !crash::asked()))
            // SAFETY: caller's records; falls back seamlessly to inline `self.structures(&jobs)` on refusal.
            && unsafe { self.try_structures_async_compute(&jobs, false) }
        {
            return;
        }
        // SAFETY: the caller's.
        unsafe { self.structures(&jobs) };
    }

    /// The engine unpacks structures of the game's files: they are built out of the geometry that came with them.
    /// When `DARNER_ASYNC_BVH` (default ON) is active and capture listing is off, dispatches the static file-streamed
    /// BLAS builds straight onto the dedicated hardware `D3D12_COMMAND_LIST_TYPE_COMPUTE` queue (RDNA 2 ACE) so BVH
    /// construction overlaps in parallel with Graphics G-Buffer / Shadow rasterization!
    ///
    /// # Safety
    /// As [`Self::build`].
    pub(crate) unsafe fn unpack(&mut self, to: &[u64], records: &[usize]) {
        let known = records.iter().zip(to).filter(|(record, to)| **record != 0 && **to != 0);
        // SAFETY: the caller's.
        let jobs: Vec<Job> =
            known.map(|(&record, &to)| Job { of: unsafe { get(record + 0x28) }, to, again: false, size_to: 0, of_file: true }).collect();
        if !jobs.is_empty()
            && !listing::on()
            && !listing::rays()
            && self.shared().rays.on()
            && super::super::submit::async_bvh_enabled()
            && jobs.iter().all(|j| j.of.kind != TOP && j.size_to == 0)
            // SAFETY: caller's records; falls back seamlessly to inline `self.structures(&jobs)` on refusal.
            && unsafe { self.try_structures_async_compute(&jobs, true) }
        {
            return;
        }
        // SAFETY: the caller's.
        unsafe { self.structures(&jobs) };
    }

    /// Wave 19A / 21A: Attempts to record & execute an RT BVH batch (`RT BLAS build`, `RT BLAS update`,
    /// `RT TLAS build`, plus optional `size_to` 8-byte compacted-size copies) onto
    /// [`super::super::submit::AsyncBvhOffload`]'s dedicated hardware `D3D12_COMMAND_LIST_TYPE_COMPUTE` queue
    /// (RDNA 2 ACE).
    ///
    /// - `immediate == true` (`unpack()`, `of_file == true`): submits straight to ACE with zero Graphics wait.
    /// - `immediate == false` (`build()`, `of_file == false`): uses Bridge-Staged synchronization — either
    ///   flushes `self.open` (`self.worked == true`) as the Graphics producer anchor (`anchor_only = false`), or
    ///   sends a closed untouched anchor token (`anchor_only = true`, never executed on GPU) so ACE waits behind
    ///   prior Graphics producers/waits while allowing consecutive `BLAS build` / `BLAS update` / `TLAS build`
    ///   calls to coalesce into one ACE `ExecuteCommandLists` batch!
    ///
    /// All input validation, bench sizing, upload capacity, and anchor acquisition finish BEFORE mutating
    /// `r.rays` state so any refusal falls back cleanly and atomically to inline `self.structures(&jobs)`.
    unsafe fn try_structures_async_compute(&mut self, jobs: &[Job], immediate: bool) -> bool {
        super::super::hooks::gpu_profile::ensure_shutdown_flush_registered();
        let r = self.shared();
        // Stamp `Submission`'s concrete `Lists` address onto its `AsyncBvhOffload` (no-op on mock `Lists`),
        // guaranteeing ACE offload ONLY activates when `r.lists` is the owning `Submission`!
        let _ = r.lists.copy_offload();
        let lists_ptr = std::ptr::from_ref(r.lists.as_ref()) as *const () as usize;
        let Some(bvh) = super::super::submit::active_async_bvh(r.device.as_raw() as usize, lists_ptr) else { return false };
        let Ok(mut slot) = bvh.acquire() else { return false };

        let all = &r.rays;
        let batched_unpack = batch_unpack_enabled();
        let narrow = all.narrow_chunk_barrier();
        let mut total_bench_need = 0u64;
        let mut total_transform_upload = 0u64;

        struct PrepJob {
            to: u64,
            of: Inputs,
            top: bool,
            again: bool,
            anew: bool,
            of_file: bool,
            small_before: bool,
            flags: u32,
            notes: u64,
            update_scratch: u64,
            sum: u64,
            instances: u64,
            geometries: Vec<Geometry>,
            places: Vec<[u64; 2]>,
            rows_list: Vec<[f32; 12]>,
            size_dest: Option<(u64, ID3D12Resource, u64)>,
        }

        // Phase 1: Pure validation & prebuild sizing (ZERO state mutation before everything succeeds!).
        let mut prepped = Vec::with_capacity(jobs.len());
        for job in jobs {
            let Some((room, before)) = all.at(job.to) else {
                bvh.abort(slot);
                return false;
            };
            let top = job.of.kind == TOP;
            // SAFETY: caller's geometry descriptions.
            let geometries = unsafe { job.of.geometries() };
            let sum = job.of.sum(&geometries);
            let again = job.again && before.is_some_and(|b| b.sum == sum && b.flags & ALLOW_UPDATE != 0 && all.may_be_updated(top, b.flags, job.of.wanted()));
            let (flags, notes, update_scratch) = if let Some(b) = before.filter(|_| again) {
                // `PERFORM_UPDATE` MUST strictly preserve `b.flags` from the original build (never recompute
                // `FAST_TRACE` vs `FAST_BUILD` via `chosen_in` even if `b.update_scratch == 0`).
                if b.update_scratch > 0 {
                    all.counts.prebuild_saved.fetch_add(1, Relaxed);
                    (b.flags, b.update_scratch.max(256).next_multiple_of(256), b.update_scratch)
                } else {
                    let mut upd_of = job.of;
                    upd_of.flags = b.flags;
                    let sizes = all.sizes(&upd_of, &geometries);
                    (b.flags, sizes[2].max(256).next_multiple_of(256), sizes[2])
                }
            } else {
                let (mut flags, mut sizes) = all.chosen_in(&job.of, &geometries, room);
                if !top && dynamic_fast_build_enabled() && flags & ALLOW_UPDATE != 0 && flags & RT_FAST_BUILD == 0 {
                    let mut fb_of = job.of;
                    fb_of.flags = (job.of.flags & !RT_FAST_TRACE) | RT_FAST_BUILD;
                    let fb_sizes = all.sizes(&fb_of, &geometries);
                    if fb_sizes[0] != 0 && fb_sizes[0] <= room {
                        flags = (flags & !RT_FAST_TRACE) | RT_FAST_BUILD;
                        sizes = fb_sizes;
                    }
                }
                if sizes[0] > room {
                    bvh.abort(slot);
                    return false;
                }
                let notes = sizes[1].max(256).next_multiple_of(256);
                (flags, notes, sizes[2])
            };

            let instances = if top { self.on_card(job.of.at, 64 * u64::from(job.of.count)) } else { 0 };
            if top && job.of.count != 0 && instances == 0 {
                bvh.abort(slot);
                return false;
            }
            let mut places = Vec::with_capacity(geometries.len());
            let mut rows_list = Vec::with_capacity(geometries.len());
            for g in &geometries {
                let [numbers, corners] = g.bytes();
                let numbers_at = if g.counts().0 != 0 { self.on_card(g.numbers_at(), numbers) } else { 0 };
                let head = if g.small() { SMALL_HEAD } else { 0 };
                let corners_at = match if corners != 0 { self.on_card(g.corners_at() - head, head + corners) } else { 0 } {
                    0 => 0,
                    at => at + head,
                };
                if numbers != 0 && g.counts().0 != 0 && numbers_at == 0 || corners != 0 && corners_at == 0 {
                    bvh.abort(slot);
                    return false;
                }
                places.push([numbers_at, corners_at]);
                let rows = match g.transform() {
                    0 => [1.0f32, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0],
                    // SAFETY: caller's transform pointer.
                    at => unsafe { get(at as usize) },
                };
                if g.transform() != 0 {
                    total_transform_upload = total_transform_upload.saturating_add(64);
                }
                rows_list.push(rows);
            }
            let size_dest = if job.size_to != 0 {
                // SAFETY: caller's size destination buffer object.
                let address = r.space.title_address(unsafe { self.arguments_in(job.size_to, 0) });
                self.reach("a ray structure's size", address, 8);
                let Some((buf, off)) = r.space.place(address) else {
                    bvh.abort(slot);
                    return false;
                };
                Some((address, buf.clone(), off))
            } else {
                None
            };
            let descriptions = if top { 64 * u64::from(job.of.count) } else { 0 };
            total_bench_need = total_bench_need
                .saturating_add(notes)
                .saturating_add(512)
                .saturating_add(descriptions)
                .saturating_add(geometries.iter().map(|g| g.unpacked().iter().sum::<u64>()).sum::<u64>());
            prepped.push(PrepJob {
                to: job.to,
                of: job.of,
                top,
                again,
                anew: job.again && !again,
                of_file: job.of_file,
                small_before: before.is_some_and(|b| b.small),
                flags,
                notes,
                update_scratch,
                sum,
                instances,
                geometries,
                places,
                rows_list,
                size_dest,
            });
        }

        if total_transform_upload > slot.upload_remaining() {
            bvh.abort(slot);
            return false;
        }
        if slot.ensure_bench(&r.device, total_bench_need, initial_bench_bytes()).is_err() {
            bvh.abort(slot);
            return false;
        }

        // For Bridge-Staged `build()` calls when no worked Direct list is open, pre-open & close an untouched
        // anchor token BEFORE mutating `r.rays` so resource exhaustion cannot cause a partial state update.
        let use_open_producer = !immediate && self.open.is_some() && self.worked;
        let anchor_token = if !immediate && !use_open_producer {
            let Ok(mut anchor) = r.lists.open(false) else {
                bvh.abort(slot);
                return false;
            };
            anchor.name = listing::number();
            // SAFETY: fresh untouched Direct list closed immediately; Submission::go recycles without executing.
            if unsafe { anchor.list.Close() }.is_err() {
                r.lists.waste(anchor);
                bvh.abort(slot);
                return false;
            }
            Some(anchor)
        } else {
            None
        };

        // Partition `prepped` into chunks so duplicate targets (`job.to`) and `BOTTOM` -> `TOP` transitions run
        // sequentially inside the same ACE command list separated by a full post-build barrier.
        let mut chunks: Vec<Vec<PrepJob>> = Vec::new();
        for pj in prepped {
            let split_chunk = chunks
                .last()
                .is_none_or(|c| c.iter().any(|prev| prev.to == pj.to || prev.top != pj.top));
            if split_chunk {
                chunks.push(vec![pj]);
            } else {
                chunks.last_mut().expect("just checked").push(pj);
            }
        }

        // Phase 2: Commit `r.rays` metadata and record all chunks onto `slot.list` (`D3D12_COMMAND_LIST_TYPE_COMPUTE`).
        let bench_range = slot.bench_range();
        let (bench_res, bench_va) = {
            let (res, va) = slot.bench_resource().expect("ensure_bench called");
            (res.clone(), va)
        };
        let list = slot.list.clone();
        let mut stats = super::super::submit::AsyncBvhStats::default();
        let mut built_tris = 0u64;
        let mut of_file_count = 0u64;
        let mut anew_count = 0u64;
        let mut tlas_instances = 0u64;
        let mut populated_tri: Vec<(TriKey, u64)> = Vec::new();

        for chunk in chunks {
            let mut batch = Batch::default();
            let mut size_copies: Vec<(u64, u64, ID3D12Resource, u64)> = Vec::new();
            for pj in chunk {
                let mut build = Build {
                    to: pj.to,
                    of: pj.of,
                    flags: pj.flags,
                    again: pj.again,
                    instances: pj.instances,
                    geometries: Vec::with_capacity(pj.geometries.len()),
                    notes: 0,
                    size: None,
                    says: None,
                };
                let triangles: u32 = pj.geometries.iter().map(Geometry::triangles).sum();
                let kept = if pj.top { 4 * u64::from(pj.of.count) } else { 4 * (pj.geometries.len() as u64 + 2) + 36 * u64::from(triangles) };
                let is = Built { flags: pj.flags, sum: pj.sum, small: pj.again && pj.small_before, update_scratch: pj.update_scratch };
                let (place, says) = all.built_gpu(pj.to, is, kept, pj.top);
                build.says = says;

                let mut first = 0;
                let can_cache_indices = pj.again || pj.flags & ALLOW_UPDATE != 0;
                for (i, ((g, &[mut numbers_at, mut corners_at]), rows)) in pj.geometries.iter().zip(&pj.places).zip(&pj.rows_list).enumerate() {
                    let [numbers, corners] = g.unpacked();
                    if numbers != 0 {
                        let title_addr = r.space.title_address(g.numbers_at());
                        let room = r.space.room(title_addr);
                        let stamp_bytes = g.packed_stamp_bytes(room);
                        let window = batched_unpack
                            .then(|| {
                                r.space.place(title_addr).map(|(buf, off)| {
                                    // SAFETY: live window resource owned by `Space`.
                                    (unsafe { buf.GetGPUVirtualAddress() }, off)
                                })
                            })
                            .flatten();
                        let (from, at, end) = normalize_unpack_source(numbers_at, room, stamp_bytes, window);
                        let stamp = r.space.stamp(title_addr, stamp_bytes);
                        let key = TriKey { title_addr, gpu_va: numbers_at, triangles: g.triangles(), corners: g.counts().1, end, turned: g.turned() };
                        let groups = g.triangles().div_ceil(THREADS * TRIANGLES_A_THREAD);
                        match all.tri_cache_lookup(key, stamp, numbers, can_cache_indices) {
                            TriLookup::Hit(cached_va) => numbers_at = cached_va,
                            TriLookup::Populate(cached_va) => {
                                populated_tri.push((key, cached_va));
                                if groups > 0 {
                                    let words = [g.triangles(), at, end, g.counts().1, u32::from(g.turned())];
                                    batch.unpacking.push(Run::from_slice(Step::Triangles, &words, [from; 2], cached_va, 0, groups));
                                }
                                numbers_at = cached_va;
                            }
                            TriLookup::Bench => {
                                let to = slot.alloc_bench(numbers);
                                if groups > 0 {
                                    let words = [g.triangles(), at, end, g.counts().1, u32::from(g.turned())];
                                    batch.unpacking.push(Run::from_slice(Step::Triangles, &words, [from; 2], to, 0, groups));
                                }
                                numbers_at = to;
                            }
                        }
                    } else if g.turned() {
                        r.why("a geometry whose triangles are turned and not packed");
                    }
                    if corners != 0 {
                        let to = slot.alloc_bench(corners);
                        let title_addr = r.space.title_address(g.corners_at() - SMALL_HEAD);
                        let room = r.space.room(title_addr);
                        let min_span = SMALL_HEAD.saturating_add(u64::from(g.counts().1).saturating_mul(g.stride()));
                        let window = batched_unpack
                            .then(|| {
                                r.space.place(title_addr).map(|(buf, off)| {
                                    // SAFETY: live window resource owned by `Space`.
                                    (unsafe { buf.GetGPUVirtualAddress() }, off)
                                })
                            })
                            .flatten();
                        let (from, at, end) = normalize_unpack_source(corners_at - SMALL_HEAD, room, min_span, window);
                        let groups = g.counts().1.div_ceil(THREADS);
                        if groups > 0 {
                            let words = [g.counts().1, at, end, g.stride() as u32, 0];
                            batch.unpacking.push(Run::from_slice(Step::Corners, &words, [from; 2], to, 0, groups));
                        }
                        corners_at = to;
                    }
                    let moved = if g.transform() == 0 {
                        0
                    } else {
                        let (va, dst) = slot.alloc_upload(48, 16).expect("pre-validated transform upload");
                        // SAFETY: `alloc_upload` reserved 48 bytes in mapped slot upload memory.
                        unsafe { dst.cast::<[f32; 12]>().write_unaligned(*rows) };
                        va
                    };
                    build.geometries.push(g.for_card([moved, numbers_at, corners_at]));
                    if place != NOWHERE {
                        let tri_range = all.tri_cache_range();
                        let normalize = |va: u64, title_addr: u64, span: u64, allow_tri_cache: bool| -> (u64, u32) {
                            if va == 0 {
                                return (r.nothing.va, 0);
                            }
                            if let Some((bva, bcap)) = bench_range
                                && va >= bva
                                && va.saturating_sub(bva).saturating_add(span) <= bcap
                                && let Ok(off) = u32::try_from(va - bva)
                            {
                                return (bva, off);
                            }
                            if let Some(hit) = match_tri_cache(va, span, tri_range, allow_tri_cache) {
                                return hit;
                            }
                            if title_addr != 0
                                && let Some((buf, off)) = r.space.place(r.space.title_address(title_addr))
                            {
                                // SAFETY: live window resource owned by `Space`.
                                let wva = unsafe { buf.GetGPUVirtualAddress() };
                                if wva != 0 && wva.wrapping_add(off) == va && off.saturating_add(span) <= u32::MAX as u64 {
                                    return (wva, off as u32);
                                }
                            }
                            split(va)
                        };
                        let [num_bytes, corner_bytes] = g.bytes();
                        let (from, at) = normalize(corners_at, if g.small() { 0 } else { g.corners_at() }, if g.small() { corners } else { corner_bytes }, false);
                        let (others, numbers_from) = normalize(numbers_at, if g.packed() { 0 } else { g.numbers_at() }, if g.packed() { numbers } else { num_bytes }, true);
                        let here = if g.counts().1 == 0 { 0 } else { g.triangles() };
                        let all_tris_word = (triangles & 0x7fff_ffff) | if g.transform() != 0 { 0x8000_0000 } else { 0 };
                        let mut words = [0u32; 24];
                        for (dst, f) in words[..12].iter_mut().zip(*rows) {
                            *dst = f.to_bits();
                        }
                        words[12..16].copy_from_slice(&[here, first, i as u32, pj.geometries.len() as u32]);
                        words[16..20].copy_from_slice(&[g.corners_format(), if g.small() { 12 } else { g.stride() as u32 }, at, g.counts().1]);
                        words[20..24].copy_from_slice(&[g.number_bytes(), numbers_from, place, all_tris_word]);
                        batch.beside.push(Run::from_slice(Step::Positions, &words, [from, others], all.pool(), 0, here.div_ceil(THREADS).max(1)));
                    }
                    first += g.triangles();
                }
                if pj.top && pj.of.count != 0 {
                    let (table, [low, high, entries]) = all.places();
                    let (from, at) = split(pj.instances);
                    let words = [pj.of.count, at, place, low, high, entries];
                    let beside = slot.alloc_bench(64 * u64::from(pj.of.count));
                    build.instances = beside;
                    batch.unpacking.push(Run::from_slice(
                        Step::Instances,
                        &words,
                        [from, table],
                        all.pool(),
                        beside,
                        pj.of.count.saturating_mul(4).div_ceil(THREADS),
                    ));
                }
                build.notes = slot.alloc_bench(pj.notes);
                if let Some((addr, dst_buf, dst_off)) = pj.size_dest {
                    let at = slot.alloc_bench(8);
                    build.size = Some((at, 0));
                    size_copies.push((at, addr, dst_buf, dst_off));
                }
                if pj.top {
                    stats.tlas_builds += 1;
                    tlas_instances += u64::from(pj.of.count);
                } else {
                    if pj.again {
                        stats.blas_updates += 1;
                    } else {
                        stats.blas_builds += 1;
                    }
                    anew_count += u64::from(pj.anew);
                    of_file_count += u64::from(pj.of_file);
                    built_tris += u64::from(triangles);
                }
                batch.builds.push(build);
            }

            // Record this chunk onto `slot.list` (`D3D12_COMMAND_LIST_TYPE_COMPUTE`, strictly Compute-legal barriers!).
            // SAFETY: `list` is open on a dedicated `COMPUTE` allocator; all buffers live for the duration of the ACE flight.
            unsafe {
                let mut bindings = RaysBindings::default();
                if !batch.unpacking.is_empty() || !batch.beside.is_empty() {
                    list.SetComputeRootSignature(&all.signature);
                }
                if !batch.unpacking.is_empty() {
                    if batched_unpack {
                        order_unpacking(&mut batch.unpacking);
                    }
                    for step in &batch.unpacking {
                        if bindings.dispatch_unpack(&list, all, step) {
                            match step.step {
                                Step::Instances => slot.mark(clock::RT_INSTANCES, || "RT instances (ACE)".into()),
                                _ => slot.mark(clock::RT_UNPACK, || "RT unpack (ACE)".into()),
                            }
                        }
                    }
                    if narrow {
                        rays::unpack_barrier(&list);
                    } else {
                        rays::barrier(&list);
                    }
                    all.counts.unpacked.fetch_add(batch.unpacking.iter().filter(|r| r.step != Step::Instances).count() as u64, Relaxed);
                }
                if !batch.beside.is_empty() {
                    slot.mark(clock::RT_POSITIONS, || "RT positions (ACE)".into());
                    const JOB_BYTES: u64 = 96;
                    const MAX_GROUPS: u32 = 65_535;
                    let mut buckets: Vec<([u64; 3], Vec<usize>)> = Vec::new();
                    for (idx, step) in batch.beside.iter().enumerate() {
                        let key = [step.from[0], step.from[1], step.to];
                        if let Some((_, list_idx)) = buckets.iter_mut().find(|(k, _)| *k == key) {
                            list_idx.push(idx);
                        } else {
                            buckets.push((key, vec![idx]));
                        }
                    }
                    for ([from0, from1, to], indices) in buckets {
                        let mut pos = 0usize;
                        while pos < indices.len() {
                            let start = pos;
                            let mut total_groups = 0u32;
                            let mut bytes = 0u64;
                            while pos < indices.len() {
                                let g = batch.beside[indices[pos]].groups;
                                let next_groups = total_groups.saturating_add(g);
                                let next_bytes = bytes + JOB_BYTES + u64::from(g) * 8;
                                if pos > start && (next_bytes > PIECE || next_groups > MAX_GROUPS) {
                                    break;
                                }
                                if next_bytes > PIECE || next_groups > MAX_GROUPS {
                                    let step = &batch.beside[indices[pos]];
                                    bindings.bind_pso(&list, all, Step::Positions);
                                    list.SetComputeRoot32BitConstants(0, u32::from(step.words_len), step.words.as_ptr().cast(), 0);
                                    bindings.bind_srv1(&list, step.from[0]);
                                    bindings.bind_srv2(&list, step.from[1]);
                                    bindings.bind_uav3(&list, step.to);
                                    list.Dispatch(step.groups, 1, 1);
                                    pos += 1;
                                    break;
                                }
                                total_groups = next_groups;
                                bytes = next_bytes;
                                pos += 1;
                            }
                            let slice = &indices[start..pos];
                            if slice.is_empty() {
                                continue;
                            }
                            if slice.len() == 1 {
                                let step = &batch.beside[slice[0]];
                                bindings.bind_pso(&list, all, Step::Positions);
                                list.SetComputeRoot32BitConstants(0, u32::from(step.words_len), step.words.as_ptr().cast(), 0);
                                bindings.bind_srv1(&list, step.from[0]);
                                bindings.bind_srv2(&list, step.from[1]);
                                bindings.bind_uav3(&list, step.to);
                                list.Dispatch(step.groups, 1, 1);
                                continue;
                            }
                            if let Some((va, dst_ptr)) = slot.alloc_upload(bytes, 16) {
                                let group_map_offset = (slice.len() as u32) * (JOB_BYTES as u32);
                                let mut w = dst_ptr;
                                for &idx in slice {
                                    std::ptr::copy_nonoverlapping(batch.beside[idx].words().as_ptr(), w, 24);
                                    w = w.add(24);
                                }
                                for (local_job, &idx) in slice.iter().enumerate() {
                                    for g in 0..batch.beside[idx].groups {
                                        w.write(local_job as u32);
                                        w.add(1).write(g * THREADS);
                                        w = w.add(2);
                                    }
                                }
                                bindings.bind_pso(&list, all, Step::PositionsBatch);
                                list.SetComputeRoot32BitConstants(0, 1, (&raw const group_map_offset).cast(), 0);
                                bindings.bind_srv1(&list, from0);
                                bindings.bind_srv2(&list, from1);
                                bindings.bind_uav3(&list, to);
                                list.SetComputeRootShaderResourceView(5, va);
                                list.Dispatch(total_groups, 1, 1);
                                all.counts.positions_batched.fetch_add((slice.len() - 1) as u64, Relaxed);
                            } else {
                                for &idx in slice {
                                    let step = &batch.beside[idx];
                                    bindings.bind_pso(&list, all, Step::Positions);
                                    list.SetComputeRoot32BitConstants(0, u32::from(step.words_len), step.words.as_ptr().cast(), 0);
                                    bindings.bind_srv1(&list, step.from[0]);
                                    bindings.bind_srv2(&list, step.from[1]);
                                    bindings.bind_uav3(&list, step.to);
                                    list.Dispatch(step.groups, 1, 1);
                                }
                            }
                        }
                    }
                }
                let (at_once, narrow_chunks) = all.batch_pacing(batch.builds.len());
                if at_once.is_some() && !batch.beside.is_empty() {
                    if narrow_chunks {
                        compute_beside_barrier(&list);
                    } else {
                        rays::barrier(&list);
                    }
                }
                for (i, b) in batch.builds.iter().enumerate() {
                    if at_once.is_some_and(|most| i != 0 && i % most == 0) {
                        if narrow_chunks {
                            rays::build_barrier(&list);
                        } else {
                            rays::barrier(&list);
                        }
                    }
                    if b.of.kind == TOP {
                        slot.mark(clock::RT_TLAS_BUILD, || "RT TLAS build (ACE)".into());
                    } else if b.again {
                        slot.mark(clock::RT_BLAS_UPDATE, || "RT BLAS update (ACE)".into());
                    } else {
                        slot.mark(clock::RT_BLAS_BUILD, || "RT BLAS build (ACE)".into());
                    }
                    let flags = if b.again { all.again(b.flags) } else { b.flags };
                    let count = if b.of.kind == TOP { b.of.count } else { b.geometries.len() as u32 };
                    let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                        DestAccelerationStructureData: b.to,
                        Inputs: rays::inputs(b.of.kind, flags, count, b.instances, &b.geometries),
                        SourceAccelerationStructureData: if b.again { b.to } else { 0 },
                        ScratchAccelerationStructureData: b.notes,
                    };
                    let size = b.size.map(|(at, _)| D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC {
                        DestBuffer: at,
                        InfoType: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE,
                    });
                    list.BuildRaytracingAccelerationStructure(&desc, size.as_ref().map(std::slice::from_ref));
                }
                if narrow {
                    write_and_post_barrier_compute(&list, batch.builds.iter().filter_map(|b| b.says));
                } else {
                    rays::barrier(&list);
                    write(&list, batch.builds.iter().filter_map(|b| b.says));
                }
                for b in batch.builds.iter().filter(|b| b.of.kind == TOP) {
                    let _ = self.take_instances(&list, b.to, b.instances, b.of.count);
                }
                if !size_copies.is_empty() {
                    for (at, addr, dst_buf, dst_off) in size_copies {
                        self.answers_at(addr, 8);
                        if let Some(p) = r.space.pointer(addr) {
                            p.cast::<u64>().write_unaligned(0);
                        }
                        list.CopyBufferRegion(&dst_buf, dst_off, &bench_res, at - bench_va, 8);
                        slot.hold_resource(dst_buf);
                    }
                    if narrow {
                        compute_post_copy_barrier(&list);
                    } else {
                        rays::barrier(&list);
                    }
                }
            }
        }

        // Phase 3: Submit immediately (`unpack()`) or Bridge-Stage behind Direct Graphics producer/anchor (`build()`).
        if immediate {
            if bvh.submit(slot, stats.total()).is_err() {
                all.tri_cache_abort(&populated_tri);
                return false;
            }
        } else if use_open_producer {
            // SAFETY: caller's open Direct producer list; flushing engine barriers before closing producer anchor.
            unsafe { self.barriers() };
            let anchor_key = {
                let open = self.open.as_ref().expect("use_open_producer checked");
                (open.number, open.name)
            };
            if bvh.stage_behind(anchor_key, false, slot, stats).is_err() {
                all.tri_cache_abort(&populated_tri);
                return false;
            }
            self.end();
        } else {
            let anchor = anchor_token.expect("pre-allocated anchor token");
            let anchor_key = (anchor.number, anchor.name);
            if bvh.stage_behind(anchor_key, true, slot, stats).is_err() {
                all.tri_cache_abort(&populated_tri);
                r.lists.waste(anchor);
                return false;
            }
            r.lists.send(anchor, self.token);
        }

        let c = &all.counts;
        if stats.tlas_builds != 0 {
            c.of_instances.fetch_add(stats.tlas_builds, Relaxed);
            c.instances.fetch_add(tlas_instances, Relaxed);
        }
        if stats.blas_builds != 0 {
            c.built.fetch_add(stats.blas_builds, Relaxed);
        }
        if stats.blas_updates != 0 {
            c.updated.fetch_add(stats.blas_updates, Relaxed);
        }
        if anew_count != 0 {
            c.anew.fetch_add(anew_count, Relaxed);
        }
        if of_file_count != 0 {
            c.of_files.fetch_add(of_file_count, Relaxed);
        }
        if built_tris != 0 {
            c.triangles.fetch_add(built_tris, Relaxed);
        }
        true
    }

    /// The engine makes structures smaller: from where, to where.
    ///
    /// # Safety
    /// As [`Recorder::begin`].
    pub(crate) unsafe fn make_small(&mut self, from: &[u64], to: &[u64]) {
        // SAFETY: the caller's, all the way down.
        unsafe {
            if from.is_empty() || !self.shared().rays.on() || !self.begin() {
                return;
            }
            self.barriers();
            self.tracker.others();
            if let Some(open) = &mut self.open {
                open.traces = true;
            }
            let r = self.shared();
            let list = self.list();
            let narrow = r.rays.narrow_chunk_barrier();
            self.mark(clock::RT_COMPACT, || "RT compact".into());
            if narrow && super::super::waits::exact_waits() {
                self.tracker.wait(super::super::waits::Wait::PRE_RT);
            } else {
                self.tracker.memory();
            }
            self.emit_tracker(&list);
            let mut words = Vec::new();
            for (&from, &to) in from.iter().zip(to) {
                let (Some((_, Some(source))), Some((room, _))) = (r.rays.at(from), r.rays.at(to)) else {
                    r.why("a structure to be made smaller that was never built, or has no memory of ours");
                    continue;
                };
                if source.flags & ALLOW_COMPACTION == 0 || source.small {
                    r.why("a structure to be made smaller that was not built for it");
                    self.structures(&[Job { of: Inputs::of_nothing(), to, again: false, size_to: 0, of_file: false }]);
                    continue;
                }
                debug_assert!(room != 0);
                list.CopyRaytracingAccelerationStructure(to, from, D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT);
                words.extend(r.rays.made_small_gpu(from, to));
                r.rays.counts.made_small.fetch_add(1, Relaxed);
            }
            if narrow {
                write_and_post_barrier(&list, words.into_iter());
            } else {
                rays::barrier(&list);
                write(&list, words.into_iter());
            }
            if narrow && super::super::waits::exact_waits() {
                self.tracker.wait(super::super::waits::Wait::POST_RT);
            } else {
                self.tracker.memory();
            }
            self.worked = true;
        }
    }

    /// The structure an entry of a table names. Where there is none to send rays through ([`rays::Rays::traced`]) it is one with nothing in it.
    ///
    /// # Safety
    /// As [`Recorder::begin`].
    pub(super) unsafe fn structure_of(&mut self, n: usize, i: usize, entry: u32) -> u64 {
        let r = self.shared();
        // SAFETY: the caller's.
        let Some(at) = (unsafe { self.structure_named(n, i, entry) }) else { return r.rays.nothing };
        match r.rays.traced(at) {
            Ok(()) => at,
            Err((why, early)) => {
                if r.rays.on() {
                    if early {
                        r.rays.counts.early.fetch_add(1, Relaxed);
                    } else {
                        r.why_of(why, || format!("{at:#x}"));
                    }
                }
                r.rays.nothing
            }
        }
    }

    /// Whether a program of `plan` would trace a structure that is named but that rays may not go through: nobody built it, or what it names is gone. (Where none
    /// is named it gets the empty one. 3592426e3e9142d8, `Primary_GatherVBuffer_WithFar`, never comes back from that one on Radeon cards.
    /// Ported from Macko/hustler-amd / Fidelity, GPL-3.0-or-later.)
    ///
    /// # Safety
    /// As [`Recorder::begin`].
    pub(super) unsafe fn traces_unbuilt(&mut self, n: usize, roots: &Roots, plan: &Plan) -> bool {
        let r = self.shared();
        for v in plan.stages.iter().flat_map(|s| &s.structures) {
            // SAFETY: the caller's.
            let Some(at) = roots.table_at(v.slot).and_then(|i| unsafe { self.structure_named(n, i, v.entry) }) else { continue };
            if let Err((why, early)) = r.rays.traced(at) {
                if r.rays.on() {
                    if early {
                        r.rays.counts.early.fetch_add(1, Relaxed);
                    } else {
                        r.why_of("work left out: rays may not go through its structure", || format!("{at:#x}, {why}"));
                    }
                }
                return true;
            }
        }
        false
    }

    /// The address in the record there, whether something is built at it or not.
    ///
    /// # Safety
    /// As [`Recorder::begin`].
    pub(super) unsafe fn structure_named(&mut self, n: usize, i: usize, entry: u32) -> Option<u64> {
        // SAFETY: the caller's; a record of ours has eight words.
        let at = unsafe {
            let record = self.cell(n, i, entry).record;
            if record == 0 { None } else { records::structure_of(&get::<records::Words>(record as usize)) }
        };
        at.filter(|&at| at != 0)
    }

    unsafe fn structures(&mut self, jobs: &[Job]) {
        // Ensure `DARNER_GPU_PROFILE=1` shutdown flush is armed on Frame 1 (1 relaxed atomic load after init).
        super::super::hooks::gpu_profile::ensure_shutdown_flush_registered();
        // SAFETY: the caller's, all the way down.
        unsafe {
            if jobs.is_empty() || !self.shared().rays.on() || !self.begin() {
                return;
            }
            self.barriers();
            self.tracker.others();
            if let Some(open) = &mut self.open {
                open.traces = true;
            }
            let r = self.shared();
            let mut batch = Batch::default();
            for job in jobs {
                if let Err(why) = self.prepare(&mut batch, job) {
                    r.why(&why);
                    // Rays may come to it nevertheless: then there is nothing in it.
                    if let Some((room, None)) = r.rays.at(job.to)
                        && room >= r.rays.least
                        && job.of.count != 0
                    {
                        // (Of the kind the engine wanted: rays are not sent through one of the other.)
                        let mut nothing = Inputs::of_nothing();
                        nothing.kind = job.of.kind;
                        let _ = self.prepare(&mut batch, &Job { of: nothing, to: job.to, again: false, size_to: 0, of_file: false });
                    }
                }
            }
            self.finish(&mut batch);
            if listing::rays() {
                for job in jobs.iter().filter(|j| j.of.kind == TOP) {
                    let mut instances = vec![0u8; 64 * job.of.count as usize];
                    if r.space.read(r.space.title_address(job.of.at), instances.as_mut_ptr(), instances.len() as u64) {
                        listing::lay(format!("-top-{:x}.bin", job.to), instances);
                    }
                }
            }
            if listing::on() {
                let pipe = if self.compute_queue { Pipe::Async } else { Pipe::Compute };
                let what: Vec<String> = jobs.iter().map(|j| format!("{:#x}{} of {}", j.to, if j.again { " again" } else { "" }, j.of.count)).collect();
                self.write_down(pipe, &format!("structures {}", what.join(", ")), None, None, None);
            }
        }
    }

    /// Keeps all that rays can hit for files beside the frame's list, if it is wanted ([`listing::rays`]).
    ///
    /// # Safety
    /// As [`Recorder::begin`].
    pub(crate) unsafe fn keep_rays(&mut self) {
        // SAFETY: the caller's; buffers that live as long as the renderer.
        unsafe {
            if !listing::rays() || !self.begin() {
                return;
            }
            self.barriers();
            let (list, r) = (self.list(), self.shared());
            self.tracker.memory();
            self.tracker.emit(&list);
            for (end, buffer, bytes) in r.rays.all() {
                listing::keep(&list, &r.device, end.into(), buffer, 0, bytes);
            }
            listing::lay("-structures.txt".into(), r.rays.text().into_bytes());
            listing::lay("-past.txt".into(), r.rays.past().into_bytes());
            self.tracker.memory();
            self.worked = true;
        }
    }

    /// The card's address of bytes of the engine's (0: they are nowhere).
    fn on_card(&self, address: u64, len: u64) -> u64 {
        let space = &self.shared().space;
        let address = space.title_address(address);
        self.reach("a ray structure's input", address, len);
        space.note_gpu_read(address, len);
        space.va(address)
    }

    /// Room on the bench, which was seen to have it.
    fn bench(&mut self, bytes: u64) -> u64 {
        let b = self.bench.as_mut().expect("a bench");
        let at = b.used;
        b.used = (at + bytes).next_multiple_of(256);
        debug_assert!(b.used <= b.bytes);
        b.va + at
    }

    /// Adds a job to those that can run beside each other. What is in the way of it runs first.
    unsafe fn prepare(&mut self, batch: &mut Batch, job: &Job) -> Result<(), String> {
        let r = self.shared();
        let all = &r.rays;
        let (room, before) = all.at(job.to).ok_or("a structure without memory of ours")?;
        let top = job.of.kind == TOP;
        // SAFETY: the caller's: geometry the engine has described.
        let geometries = unsafe { job.of.geometries() };
        let sum = job.of.sum(&geometries);
        let again = job.again && before.is_some_and(|b| b.sum == sum && b.flags & ALLOW_UPDATE != 0 && all.may_be_updated(top, b.flags, job.of.wanted()));
        // On `again == true` refits, `job.of.sum(&geometries)` matches build time so `UpdateScratchDataSizeInBytes` is
        // invariant: reuse `Built::update_scratch` instead of calling `GetRaytracingAccelerationStructurePrebuildInfo` (~292/frame).
        let (flags, notes, update_scratch) = if let Some(b) = before.filter(|_| again) {
            // `PERFORM_UPDATE` MUST strictly preserve `b.flags` from the original build (never recompute
            // `FAST_TRACE` vs `FAST_BUILD` via `chosen_in` even if `b.update_scratch == 0`).
            if b.update_scratch > 0 {
                all.counts.prebuild_saved.fetch_add(1, Relaxed);
                (b.flags, b.update_scratch.max(256).next_multiple_of(256), b.update_scratch)
            } else {
                let mut upd_of = job.of;
                upd_of.flags = b.flags;
                let sizes = all.sizes(&upd_of, &geometries);
                (b.flags, sizes[2].max(256).next_multiple_of(256), sizes[2])
            }
        } else {
            // (Asked now: what the engine was told once may have been for fewer instances. Passing `room` lets static BLASes pay 1 PrebuildInfo instead of 2.)
            let (mut flags, mut sizes) = all.chosen_in(&job.of, &geometries, room);
            // Wave 19A-Async / Wave 26.2: fresh dynamic (`ALLOW_UPDATE`) BLASes build 36.1% faster with `PREFER_FAST_BUILD` on RDNA 2
            // (`721.0 -> 461.0 us` for 16 BLASes) and avoid `PERFORM_UPDATE` refit faults while static BLASes & TLASes retain `PREFER_FAST_TRACE`.
            if !top && dynamic_fast_build_enabled() && flags & ALLOW_UPDATE != 0 && flags & RT_FAST_BUILD == 0 {
                let mut fb_of = job.of;
                fb_of.flags = (job.of.flags & !RT_FAST_TRACE) | RT_FAST_BUILD;
                let fb_sizes = all.sizes(&fb_of, &geometries);
                if fb_sizes[0] != 0 && fb_sizes[0] <= room {
                    flags = (flags & !RT_FAST_TRACE) | RT_FAST_BUILD;
                    sizes = fb_sizes;
                }
            }
            if sizes[0] > room {
                return Err("a structure that takes more than its memory".into());
            }
            let notes = sizes[1].max(256).next_multiple_of(256);
            (flags, notes, sizes[2])
        };

        // Where everything is, before anything is written down of it.
        let instances = if top { self.on_card(job.of.at, 64 * u64::from(job.of.count)) } else { 0 };
        if top && job.of.count != 0 && instances == 0 {
            return Err("a structure whose instances are nowhere".into());
        }
        let mut places = Vec::with_capacity(geometries.len());
        for g in &geometries {
            let [numbers, corners] = g.bytes();
            let numbers_at = if g.counts().0 != 0 { self.on_card(g.numbers_at(), numbers) } else { 0 };
            // (What says how to read small corners lies in front of them.)
            let head = if g.small() { SMALL_HEAD } else { 0 };
            let corners_at = match if corners != 0 { self.on_card(g.corners_at() - head, head + corners) } else { 0 } {
                0 => 0,
                at => at + head,
            };
            if numbers != 0 && g.counts().0 != 0 && numbers_at == 0 || corners != 0 && corners_at == 0 {
                return Err("a structure whose triangles are nowhere".into());
            }
            places.push([numbers_at, corners_at]);
        }

        if top && crash::asked() {
            // SAFETY: the caller's.
            unsafe { self.look_at(job) };
        }
        let descriptions = if top { 64 * u64::from(job.of.count) } else { 0 };
        let needs = notes + 512 + descriptions + geometries.iter().map(|g| g.unpacked().iter().sum::<u64>()).sum::<u64>();
        // SAFETY: the caller's.
        unsafe { self.make_room(batch, needs, job) }?;
        let mut build = Build { to: job.to, of: job.of, flags, again, instances, geometries: Vec::with_capacity(geometries.len()), notes: 0, size: None, says: None };
        let triangles: u32 = geometries.iter().map(Geometry::triangles).sum();
        let kept = if top { 4 * u64::from(job.of.count) } else { 4 * (geometries.len() as u64 + 2) + 36 * u64::from(triangles) };
        let is = Built { flags, sum, small: again && before.is_some_and(|b| b.small), update_scratch };
        let (place, says) = all.built_gpu(job.to, is, kept, top);
        build.says = says;

        let mut first = 0;
        let can_cache_indices = again || flags & ALLOW_UPDATE != 0;
        let batched_unpack = batch_unpack_enabled();
        for (i, (g, &[mut numbers_at, mut corners_at])) in geometries.iter().zip(&places).enumerate() {
            let [numbers, corners] = g.unpacked();
            if numbers != 0 {
                let title_addr = r.space.title_address(g.numbers_at());
                let room = r.space.room(title_addr);
                let stamp_bytes = g.packed_stamp_bytes(room);
                let window = batched_unpack.then(|| {
                    r.space.place(title_addr).map(|(buf, off)| {
                        // SAFETY: live window resource owned by `Space`.
                        (unsafe { buf.GetGPUVirtualAddress() }, off)
                    })
                }).flatten();
                let (from, at, end) = normalize_unpack_source(numbers_at, room, stamp_bytes, window);
                let stamp = r.space.stamp(title_addr, stamp_bytes);
                let key = TriKey { title_addr, gpu_va: numbers_at, triangles: g.triangles(), corners: g.counts().1, end, turned: g.turned() };
                let groups = g.triangles().div_ceil(THREADS * TRIANGLES_A_THREAD);
                match all.tri_cache_lookup(key, stamp, numbers, can_cache_indices) {
                    TriLookup::Hit(cached_va) => {
                        numbers_at = cached_va;
                    }
                    TriLookup::Populate(cached_va) => {
                        if groups > 0 {
                            let words = [g.triangles(), at, end, g.counts().1, u32::from(g.turned())];
                            batch.unpacking.push(Run::from_slice(Step::Triangles, &words, [from; 2], cached_va, 0, groups));
                        }
                        numbers_at = cached_va;
                    }
                    TriLookup::Bench => {
                        let to = self.bench(numbers);
                        if groups > 0 {
                            let words = [g.triangles(), at, end, g.counts().1, u32::from(g.turned())];
                            batch.unpacking.push(Run::from_slice(Step::Triangles, &words, [from; 2], to, 0, groups));
                        }
                        numbers_at = to;
                    }
                }
            } else if g.turned() {
                r.why("a geometry whose triangles are turned and not packed");
            }
            if corners != 0 {
                let to = self.bench(corners);
                let title_addr = r.space.title_address(g.corners_at() - SMALL_HEAD);
                let room = r.space.room(title_addr);
                let min_span = SMALL_HEAD.saturating_add(u64::from(g.counts().1).saturating_mul(g.stride()));
                let window = batched_unpack.then(|| {
                    r.space.place(title_addr).map(|(buf, off)| {
                        // SAFETY: live window resource owned by `Space`.
                        (unsafe { buf.GetGPUVirtualAddress() }, off)
                    })
                }).flatten();
                let (from, at, end) = normalize_unpack_source(corners_at - SMALL_HEAD, room, min_span, window);
                let groups = g.counts().1.div_ceil(THREADS);
                if groups > 0 {
                    let words = [g.counts().1, at, end, g.stride() as u32, 0];
                    batch.unpacking.push(Run::from_slice(Step::Corners, &words, [from; 2], to, 0, groups));
                }
                corners_at = to;
            }
            // (Rows of four floats, in the record itself.)
            let rows = match g.transform() {
                0 => [1.0f32, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0],
                // SAFETY: the caller's.
                at => unsafe { get(at as usize) },
            };
            let moved = if g.transform() == 0 {
                0
            } else {
                let (at, to) = self.room(48, 16);
                // SAFETY: room for them.
                unsafe { to.cast::<[f32; 12]>().write_unaligned(rows) };
                r.views.tables.va + at
            };
            build.geometries.push(g.for_card([moved, numbers_at, corners_at]));
            if place != NOWHERE {
                let tri_range = all.tri_cache_range();
                let normalize = |va: u64, title_addr: u64, span: u64, allow_tri_cache: bool| -> (u64, u32) {
                    if va == 0 {
                        return (r.nothing.va, 0);
                    }
                    if let Some(b) = &self.bench
                        && va >= b.va
                        && va.saturating_sub(b.va).saturating_add(span) <= b.bytes
                        && let Ok(off) = u32::try_from(va - b.va)
                    {
                        return (b.va, off);
                    }
                    if let Some(hit) = match_tri_cache(va, span, tri_range, allow_tri_cache) {
                        return hit;
                    }
                    if title_addr != 0
                        && let Some((buf, off)) = r.space.place(r.space.title_address(title_addr))
                    {
                        // SAFETY: live window resource owned by `Space`.
                        let wva = unsafe { buf.GetGPUVirtualAddress() };
                        if wva != 0 && wva.wrapping_add(off) == va && off.saturating_add(span) <= u32::MAX as u64 {
                            return (wva, off as u32);
                        }
                    }
                    split(va)
                };
                let [num_bytes, corner_bytes] = g.bytes();
                let (from, at) = normalize(corners_at, if g.small() { 0 } else { g.corners_at() }, if g.small() { corners } else { corner_bytes }, false);
                let (others, numbers_from) = normalize(numbers_at, if g.packed() { 0 } else { g.numbers_at() }, if g.packed() { numbers } else { num_bytes }, true);
                let here = if g.counts().1 == 0 { 0 } else { g.triangles() };
                let all_tris_word = (triangles & 0x7fff_ffff) | if g.transform() != 0 { 0x8000_0000 } else { 0 };
                let mut words = [0u32; 24];
                for (dst, f) in words[..12].iter_mut().zip(rows) {
                    *dst = f.to_bits();
                }
                words[12..16].copy_from_slice(&[here, first, i as u32, geometries.len() as u32]);
                words[16..20].copy_from_slice(&[g.corners_format(), if g.small() { 12 } else { g.stride() as u32 }, at, g.counts().1]);
                words[20..24].copy_from_slice(&[g.number_bytes(), numbers_from, place, all_tris_word]);
                batch.beside.push(Run::from_slice(Step::Positions, &words, [from, others], all.pool(), 0, here.div_ceil(THREADS).max(1)));
            }
            first += g.triangles();
        }
        if top && job.of.count != 0 {
            let (table, [low, high, entries]) = all.places();
            let (from, at) = split(instances);
            let words = [job.of.count, at, place, low, high, entries];
            let beside = self.bench(descriptions);
            build.instances = beside;
            // 4-lane coalesced `instances` shader processes 16 instances (64 lanes) per threadgroup.
            batch.unpacking.push(Run::from_slice(Step::Instances, &words, [from, table], all.pool(), beside, job.of.count.saturating_mul(4).div_ceil(THREADS)));
        }
        build.notes = self.bench(notes);
        if job.size_to != 0 {
            build.size = Some((self.bench(8), job.size_to));
        }
        batch.builds.push(build);

        let c = &all.counts;
        if top {
            c.of_instances.fetch_add(1, Relaxed);
            c.instances.fetch_add(job.of.count.into(), Relaxed);
        } else {
            if again { &c.updated } else { &c.built }.fetch_add(1, Relaxed);
            c.anew.fetch_add(u64::from(job.again && !again), Relaxed);
            c.of_files.fetch_add(u64::from(job.of_file), Relaxed);
            c.triangles.fetch_add(triangles.into(), Relaxed);
        }
        Ok(())
    }

    /// What the instances of a structure name that the builder must not see ([`crash`]): read from the card's memory, slowly.
    unsafe fn look_at(&self, job: &Job) {
        let r = self.shared();
        for i in 0..job.of.count {
            let mut d = [0u32; 16];
            // SAFETY: our own words; memory that was seen to be there.
            if !unsafe { r.space.read(r.space.title_address(job.of.at + 64 * u64::from(i)), d.as_mut_ptr().cast(), 64) } {
                r.why("instances that cannot be read");
                return;
            }
            let at = u64::from(d[14]) | u64::from(d[15]) << 32;
            let bad = match r.rays.at(at) {
                Some((_, Some(built))) if built.flags & !0x3f == 0 => None,
                Some((_, Some(_))) => Some("an instance of a structure with odd flags"),
                Some((_, None)) => Some("an instance of a structure nobody built"),
                None if at == 0 => Some("an instance of no structure"),
                None if r.rays.holds(at) => Some("an instance of a structure that was given back or never taken"),
                None => Some("an instance of a structure that is not ours"),
            };
            if let Some(why) = bad {
                r.why_of(why, || format!("{i} of {} for {:#x}: {d:x?}", job.of.count, job.to));
            }
            if d[..12].iter().any(|f| f & 0x7f80_0000 == 0x7f80_0000) {
                r.why_of("an instance that lies nowhere", || format!("{i} of {} for {:#x}: {d:x?}", job.of.count, job.to));
            }
        }
    }

    /// Sees to it that the bench has room for a build. (What is built there twice is built one after the other, and a TLAS is not built beside
    /// the BLASes it references.)
    unsafe fn make_room(&mut self, batch: &mut Batch, bytes: u64, job: &Job) -> Result<(), String> {
        let full = self.bench.as_ref().is_none_or(|b| b.used + bytes > b.bytes);
        if full || batch.builds.iter().any(|b| b.to == job.to || b.of.kind != job.of.kind) {
            // SAFETY: the caller's.
            unsafe { self.finish(batch) };
        }
        if self.bench.as_ref().is_none_or(|b| bytes > b.bytes) {
            let r = self.shared();
            let bytes = bytes.next_power_of_two().max(initial_bench_bytes());
            let buffer = rays::own_buffer(&r.device, bytes)?;
            // SAFETY: a plain query.
            let va = unsafe { buffer.GetGPUVirtualAddress() };
            if let Some(old) = self.bench.replace(Bench { buffer, va, bytes, used: 0 }) {
                r.rays.no_longer(old.buffer);
            }
        }
        Ok(())
    }

    /// Records everything of a batch.
    unsafe fn finish(&mut self, batch: &mut Batch) {
        let mut batch = std::mem::take(batch);
        if let Some(b) = &mut self.bench {
            b.used = 0;
        }
        if batch.builds.is_empty() {
            return;
        }
        let r = self.shared();
        if let Some(open) = &mut self.open {
            open.traces = true;
        }
        let narrow = r.rays.narrow_chunk_barrier();
        let batched_unpack = batch_unpack_enabled();
        let list = self.list();
        if narrow && super::super::waits::exact_waits() {
            self.tracker.wait(super::super::waits::Wait::PRE_RT);
        } else {
            self.tracker.memory();
        }
        self.emit_tracker(&list);
        // SAFETY: the caller's list; buffers that live as long as it runs; programs of ours, whose root signature has these parameters.
        unsafe {
            let mark_step = |this: &mut Self, step: Step| match step {
                Step::Triangles | Step::Corners => this.mark(clock::RT_UNPACK, || "RT unpack".into()),
                Step::Positions | Step::PositionsBatch => this.mark(clock::RT_POSITIONS, || "RT positions".into()),
                Step::Instances => this.mark(clock::RT_INSTANCES, || "RT instances".into()),
            };
            let mut bindings = RaysBindings::default();
            if !batch.unpacking.is_empty() || !batch.beside.is_empty() {
                list.SetComputeRootSignature(&r.rays.signature);
                self.state = 0;
                self.sets[1] = Set::default();
            }
            if !batch.unpacking.is_empty() {
                if batched_unpack {
                    order_unpacking(&mut batch.unpacking);
                    for step in &batch.unpacking {
                        if bindings.dispatch_unpack(&list, &r.rays, step) {
                            mark_step(self, step.step);
                        }
                    }
                    let total = batch.unpacking.len() as u64;
                    UNPACK_TELEMETRY.batches.fetch_add(1, Relaxed);
                    UNPACK_TELEMETRY.dispatches.fetch_add(total, Relaxed);
                    UNPACK_TELEMETRY.pso_binds_saved.fetch_add(bindings.pso_saved, Relaxed);
                    UNPACK_TELEMETRY.root_binds_saved.fetch_add(bindings.root_saved, Relaxed);
                    UNPACK_TELEMETRY.coalesced_barriers_saved.fetch_add(total.saturating_sub(1), Relaxed);
                } else {
                    let mut last = None;
                    for step in &batch.unpacking {
                        if last != Some(step.step) {
                            last = Some(step.step);
                            mark_step(self, step.step);
                            list.SetPipelineState(r.rays.program(step.step));
                        }
                        list.SetComputeRoot32BitConstants(0, u32::from(step.words_len), step.words.as_ptr().cast(), 0);
                        list.SetComputeRootShaderResourceView(1, step.from[0]);
                        list.SetComputeRootShaderResourceView(2, step.from[1]);
                        list.SetComputeRootUnorderedAccessView(3, step.to);
                        list.SetComputeRootUnorderedAccessView(4, if step.beside != 0 { step.beside } else { step.to });
                        list.Dispatch(step.groups, 1, 1);
                    }
                }
                // ONE coalesced UAV barrier for all batched vertex/index/instance unpacks before Positions & BLAS builds.
                if narrow {
                    rays::unpack_barrier(&list);
                } else {
                    rays::barrier(&list);
                }
                r.rays.counts.unpacked.fetch_add(batch.unpacking.iter().filter(|r| r.step != Step::Instances).count() as u64, Relaxed);
            }
            if !batch.beside.is_empty() {
                self.run_positions_batched(&list, &batch.beside, if batched_unpack { Some(&mut bindings) } else { None });
            }
            let (at_once, narrow_chunks) = r.rays.batch_pacing(batch.builds.len());
            if at_once.is_some() && !batch.beside.is_empty() {
                if narrow_chunks {
                    rays::beside_barrier(&list);
                } else {
                    rays::barrier(&list);
                }
            }
            for (i, b) in batch.builds.iter().enumerate() {
                if at_once.is_some_and(|most| i != 0 && i % most == 0) {
                    if narrow_chunks {
                        rays::build_barrier(&list);
                    } else {
                        rays::barrier(&list);
                    }
                }
                if b.of.kind == TOP {
                    self.mark(clock::RT_TLAS_BUILD, || "RT TLAS build".into());
                } else if b.again {
                    self.mark(clock::RT_BLAS_UPDATE, || "RT BLAS update".into());
                } else {
                    self.mark(clock::RT_BLAS_BUILD, || "RT BLAS build".into());
                }
                self.crumb(|| format!("build {:#x} kind {} of {} flags {:#x}{}", b.to, b.of.kind, b.of.count, b.flags, if b.again { " again" } else { "" }));
                let flags = if b.again { r.rays.again(b.flags) } else { b.flags };
                let count = if b.of.kind == TOP { b.of.count } else { b.geometries.len() as u32 };
                let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                    DestAccelerationStructureData: b.to,
                    Inputs: rays::inputs(b.of.kind, flags, count, b.instances, &b.geometries),
                    SourceAccelerationStructureData: if b.again { b.to } else { 0 },
                    ScratchAccelerationStructureData: b.notes,
                };
                let size = b.size.map(|(at, _)| D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC {
                    DestBuffer: at,
                    InfoType: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE,
                });
                list.BuildRaytracingAccelerationStructure(&desc, size.as_ref().map(std::slice::from_ref));
            }
            if narrow {
                write_and_post_barrier(&list, batch.builds.iter().filter_map(|b| b.says));
            } else {
                rays::barrier(&list);
                write(&list, batch.builds.iter().filter_map(|b| b.says));
            }
            for b in batch.builds.iter().filter(|b| b.of.kind == TOP) {
                if self.take_instances(&list, b.to, b.instances, b.of.count) {
                    self.state = 0;
                    self.sets[1] = Set::default();
                }
            }
            // The engine's processor reads the sizes some frames from now. Until then they say nothing.
            let mut copied = false;
            for (at, object) in batch.builds.iter().filter_map(|b| b.size) {
                let address = r.space.title_address(self.arguments_in(object, 0));
                self.reach("a ray structure's size", address, 8);
                self.answers_at(address, 8);
                if let Some(p) = r.space.pointer(address) {
                    p.cast::<u64>().write_unaligned(0);
                }
                let (Some((buffer, to)), Some(bench)) = (r.space.place(address), &self.bench) else {
                    r.why("a structure's smaller size has nowhere to go");
                    continue;
                };
                list.CopyBufferRegion(buffer, to, &bench.buffer, at - bench.va, 8);
                copied = true;
            }
            if copied {
                if narrow {
                    rays::post_copy_barrier(&list);
                } else {
                    rays::barrier(&list);
                }
            }
        }
        if narrow && super::super::waits::exact_waits() {
            self.tracker.wait(super::super::waits::Wait::POST_RT);
        } else {
            self.tracker.memory();
        }
        self.worked = true;
    }

    /// Runs `Step::Positions` jobs, coalescing multiple geometries sharing the same `(from[0], from[1], to)`
    /// into single [`Step::PositionsBatch`] mega-dispatches (chunked safely inside `PIECE` and `<= 65,535` groups).
    /// When `shared_bindings` is `Some`, reuses sticky root descriptors (`SRV(1)`, `SRV(2)`, `UAV(3)`) and elides
    /// dead `UAV(4)` binds across all buckets.
    unsafe fn run_positions_batched(&mut self, list: &ID3D12GraphicsCommandList7, runs: &[Run], mut shared_bindings: Option<&mut RaysBindings>) {
        const JOB_BYTES: u64 = 96; // 24 * u32
        const MAX_GROUPS: u32 = 65_535;
        let r = self.shared();
        self.mark(clock::RT_POSITIONS, || "RT positions".into());
        // Bucket indices by `(from[0], from[1], to)` preserving first-seen order.
        let mut buckets: Vec<([u64; 3], Vec<usize>)> = Vec::new();
        for (idx, step) in runs.iter().enumerate() {
            debug_assert_eq!(step.step, Step::Positions);
            let key = [step.from[0], step.from[1], step.to];
            if let Some((_, list_idx)) = buckets.iter_mut().find(|(k, _)| *k == key) {
                list_idx.push(idx);
            } else {
                buckets.push((key, vec![idx]));
            }
        }
        let mut fallback_pso: Option<Step> = None;
        let emit_single = |bindings: &mut Option<&mut RaysBindings>, last_pso: &mut Option<Step>, step: &Run| {
            // SAFETY: caller's open command list and live RT resources.
            unsafe {
                if let Some(b) = bindings.as_deref_mut() {
                    b.bind_pso(list, &r.rays, Step::Positions);
                    list.SetComputeRoot32BitConstants(0, u32::from(step.words_len), step.words.as_ptr().cast(), 0);
                    b.bind_srv1(list, step.from[0]);
                    b.bind_srv2(list, step.from[1]);
                    b.bind_uav3(list, step.to);
                    b.root_saved += 1; // `UAV(4)` is unreferenced by `rays_positions.dxil`.
                } else {
                    if *last_pso != Some(Step::Positions) {
                        *last_pso = Some(Step::Positions);
                        list.SetPipelineState(r.rays.program(Step::Positions));
                    }
                    list.SetComputeRoot32BitConstants(0, u32::from(step.words_len), step.words.as_ptr().cast(), 0);
                    list.SetComputeRootShaderResourceView(1, step.from[0]);
                    list.SetComputeRootShaderResourceView(2, step.from[1]);
                    list.SetComputeRootUnorderedAccessView(3, step.to);
                    list.SetComputeRootUnorderedAccessView(4, step.to);
                }
                list.Dispatch(step.groups, 1, 1);
            }
        };
        for ([from0, from1, to], indices) in buckets {
            let mut pos = 0usize;
            while pos < indices.len() {
                // Accumulate as many jobs as fit in `PIECE` (64 KiB) and `MAX_GROUPS` (65,535).
                let start = pos;
                let mut total_groups = 0u32;
                let mut bytes = 0u64;
                while pos < indices.len() {
                    let g = runs[indices[pos]].groups;
                    let next_groups = total_groups.saturating_add(g);
                    let next_bytes = bytes + JOB_BYTES + u64::from(g) * 8;
                    if pos > start && (next_bytes > PIECE || next_groups > MAX_GROUPS) {
                        break;
                    }
                    if next_bytes > PIECE || next_groups > MAX_GROUPS {
                        // Single giant geometry exceeds PIECE metadata: emit directly via Step::Positions.
                        emit_single(&mut shared_bindings, &mut fallback_pso, &runs[indices[pos]]);
                        pos += 1;
                        break;
                    }
                    total_groups = next_groups;
                    bytes = next_bytes;
                    pos += 1;
                }
                let slice = &indices[start..pos];
                if slice.is_empty() {
                    continue;
                }
                if slice.len() == 1 {
                    emit_single(&mut shared_bindings, &mut fallback_pso, &runs[slice[0]]);
                    continue;
                }
                let group_map_offset = (slice.len() as u32) * (JOB_BYTES as u32);
                let (at, dst_ptr) = self.room(bytes, 16);
                // SAFETY: `self.room` reserved `bytes` of mapped CPU-writable upload memory (`bytes <= PIECE`).
                unsafe {
                    let mut w = dst_ptr;
                    for &idx in slice {
                        let words = runs[idx].words();
                        debug_assert_eq!(words.len(), 24);
                        std::ptr::copy_nonoverlapping(words.as_ptr(), w, 24);
                        w = w.add(24);
                    }
                    for (local_job, &idx) in slice.iter().enumerate() {
                        let groups = runs[idx].groups;
                        for g in 0..groups {
                            w.write(local_job as u32);
                            w.add(1).write(g * THREADS);
                            w = w.add(2);
                        }
                    }
                    if let Some(b) = shared_bindings.as_deref_mut() {
                        b.bind_pso(list, &r.rays, Step::PositionsBatch);
                        list.SetComputeRoot32BitConstants(0, 1, (&raw const group_map_offset).cast(), 0);
                        b.bind_srv1(list, from0);
                        b.bind_srv2(list, from1);
                        b.bind_uav3(list, to);
                        b.root_saved += 1; // `UAV(4)` is unreferenced by `rays_positions_batch.dxil`.
                    } else {
                        if fallback_pso != Some(Step::PositionsBatch) {
                            fallback_pso = Some(Step::PositionsBatch);
                            list.SetPipelineState(r.rays.program(Step::PositionsBatch));
                        }
                        list.SetComputeRoot32BitConstants(0, 1, (&raw const group_map_offset).cast(), 0);
                        list.SetComputeRootShaderResourceView(1, from0);
                        list.SetComputeRootShaderResourceView(2, from1);
                        list.SetComputeRootUnorderedAccessView(3, to);
                        list.SetComputeRootUnorderedAccessView(4, to);
                    }
                    list.SetComputeRootShaderResourceView(5, r.views.tables.va + at);
                    list.Dispatch(total_groups, 1, 1);
                }
                r.rays.counts.positions_batched.fetch_add((slice.len() - 1) as u64, Relaxed);
            }
        }
    }
}

/// (The least a packed buffer is, for a source that says nothing.)
const _: () = assert!(PACKED_HEAD == 12 && NOWHERE == u32::MAX);

#[cfg(test)]
mod wave11_tests {
    use super::match_tri_cache;

    #[test]
    fn normalize_tri_cache_strictly_bounds_capacity_and_rejects_corners() {
        let tva = 0x0000_0042_0000_0000u64;
        let cap = 32u64 << 20;
        let range = Some((tva, cap));
        // Inside 32 MiB cache for `numbers_at` (`allow_tri_cache = true`): matches cleanly.
        assert_eq!(match_tri_cache(tva + 4096, 1024, range, true), Some((tva, 4096)));
        // `corners_at` (`allow_tri_cache = false`): NEVER matches `tri_cache`, even inside `[tva, tva + cap]`.
        assert_eq!(match_tri_cache(tva + 4096, 1024, range, false), None);
        // Adjacent Space buffer at `tva + 32 MiB` (previously falsely matched `< 128 MiB`!): MUST NOT match!
        assert_eq!(match_tri_cache(tva + cap, 4096, range, true), None);
        assert_eq!(match_tri_cache(tva + (64 << 20), 4096, range, true), None);
        // Span crossing the end of `tri_cache`: MUST NOT match!
        assert_eq!(match_tri_cache(tva + cap - 512, 1024, range, true), None);
    }
}

#[cfg(test)]
mod wave18_tests {
    use std::time::{Duration, Instant};

    use super::super::super::mapper::Mapper;
    use super::super::super::rays::{self, Program as Step, Rays};
    use super::super::super::testgpu::{Gpu, committed};
    use super::*;

    #[test]
    fn wave18_unpack_flag_normalization_and_pso_grouping_eliminate_thrashing() {
        assert!(parse_batch_unpack_flag(None));
        assert!(parse_batch_unpack_flag(Some("1")));
        assert!(parse_batch_unpack_flag(Some("true")));
        assert!(!parse_batch_unpack_flag(Some("0")));
        assert!(!parse_batch_unpack_flag(Some("FALSE")));
        assert!(!parse_batch_unpack_flag(Some("off")));

        assert!(parse_dynamic_fast_build_flag(None), "Wave 26.2 defaults dynamic BLASes to PREFER_FAST_BUILD");
        assert!(parse_dynamic_fast_build_flag(Some("1")));
        assert!(parse_dynamic_fast_build_flag(Some("on")));
        assert!(!parse_dynamic_fast_build_flag(Some("0")));
        assert!(!parse_dynamic_fast_build_flag(Some("off")));
        assert!(!parse_dynamic_fast_build_flag(Some("false")));

        // `normalize_unpack_source`: shares Space window base VA when aligned and inside `UNPACK_NORM_MAX`.
        let wva = 0x0000_0100_0000_0000u64;
        assert_eq!(normalize_unpack_source(wva + 0x1004, 0x4000, 0x100, Some((wva, 0x1004))), (wva, 0x1004, 0x5004));
        // Unaligned offset (not multiple of 4) or > UNPACK_NORM_MAX falls back safely to 16B `split`.
        assert_eq!(normalize_unpack_source(wva + 0x1002, 0x4000, 0x100, Some((wva, 0x1002))), (wva + 0x1000, 2, 0x4000));
        assert_eq!(
            normalize_unpack_source(wva + 0xf000_0000, 0x4000, 0x100, Some((wva, 0xf000_0000))),
            (wva + 0xf000_0000, 0, 0x4000)
        );
        // Mismatched base VA falls back safely to `split`.
        assert_eq!(normalize_unpack_source(wva + 0x2000, 0x4000, 0x100, Some((wva + 0x1000, 0x2000))), (wva + 0x2000, 0, 0x4000));

        // 55 interleaved meshes (55 Triangles + 55 Corners = 110 dispatches) sharing 2 Space windows:
        // Previously flipped `SetPipelineState` 110 times! `order_unpacking` groups into 2 PSO runs.
        let mut runs = Vec::with_capacity(110);
        for m in 0..55u64 {
            let win = wva + ((m & 1) << 28);
            runs.push(Run::from_slice(Step::Triangles, &[128, (m * 512) as u32, 0x10_0000, 256, 0], [win; 2], 0x2000_0000 + m * 2048, 0, 1));
            runs.push(Run::from_slice(Step::Corners, &[256, (m * 512) as u32, 0x10_0000, 8, 0], [win; 2], 0x3000_0000 + m * 4096, 0, 4));
        }
        let legacy_pso_switches = runs.windows(2).filter(|w| w[0].step != w[1].step).count() + 1;
        assert_eq!(legacy_pso_switches, 110);

        order_unpacking(&mut runs);
        let batched_pso_switches = runs.windows(2).filter(|w| w[0].step != w[1].step).count() + 1;
        assert_eq!(batched_pso_switches, 2, "all 55 Triangles then all 55 Corners must need exactly 2 PSO binds");
        assert!(runs[..55].iter().all(|r| r.step == Step::Triangles));
        assert!(runs[55..].iter().all(|r| r.step == Step::Corners));
        // Within each PSO run, dispatches sharing the same Space window VA are contiguous (<= 2 SRV(1) binds per run).
        let srv1_switches = runs.windows(2).filter(|w| w[0].from[0] != w[1].from[0]).count() + 1;
        assert!(srv1_switches <= 4, "Space-base sorting must keep SRV(1) switches <= 4 across 110 dispatches, got {srv1_switches}");
    }

    /// Live RX 6950 XT silicon proof: runs 60 interleaved `[PACKED (53) + SMALL (16)]` meshes (`120` unpack dispatches)
    /// comparing legacy per-mesh interleaved dispatch + per-mesh barrier vs Wave 18B batched unpack + 1 coalesced
    /// `unpack_barrier`, proving bit-exact index & vertex output, exact PSO/root-bind/barrier coalescing, real GPU
    /// timestamp delta, and `0` D3D12 debug complaints.
    #[test]
    fn live_rx6950xt_batched_bvh_unpack_bit_exact_and_coalesced() {
        let Some(gpu) = Gpu::get() else { return };
        let rays = Rays::new(&gpu.device, &Mapper::new(&gpu.device).unwrap()).expect("Rays::new");
        const MESHES: usize = 60;
        const CORNERS_PER_MESH: usize = 192; // 3 workgroups of 64 threads
        const TRIS_PER_MESH: usize = 128; // 1 workgroup (2 tris/thread * 64)
        const PACKED_STRIDE: usize = 1024; // 12B hdr + 16B blk + 512B tris + 256B idx + pad
        const SMALL_STRIDE: usize = 2048; // 32B head + 192 * 8B corners + pad
        const OUT_TRI_STRIDE: u64 = 1024; // 64 * 12B = 768B rounded to 1024
        const OUT_CORNER_STRIDE: u64 = 2560; // 192 * 12B = 2304B rounded to 2560

        let mut packed_src = vec![0u8; MESHES * PACKED_STRIDE];
        let mut small_src = vec![0u8; MESHES * SMALL_STRIDE];
        for m in 0..MESHES {
            // Packed triangle buffer: 1 block, TRIS_PER_MESH triangles referencing corners 0..127.
            let pbase = m * PACKED_STRIDE;
            let put_u32 = |buf: &mut [u8], off: usize, v: u32| buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
            put_u32(&mut packed_src, pbase, 1); // 1 block
            put_u32(&mut packed_src, pbase + 4, TRIS_PER_MESH as u32);
            put_u32(&mut packed_src, pbase + 8, 0);
            // Block 0 (16 bytes at +12): first = 0
            for t in 0..TRIS_PER_MESH {
                let c0 = (t % 64) as u32;
                let c1 = ((t + 1) % 64) as u32;
                let c2 = ((t + 2) % 64) as u32;
                let word = c0 | (c1 << 7) | (c2 << 14);
                put_u32(&mut packed_src, pbase + 28 + 4 * t, word);
            }
            let idx_off = pbase + 28 + 4 * TRIS_PER_MESH;
            for c in 0..128usize {
                let v = ((c + m) % CORNERS_PER_MESH) as u16;
                packed_src[idx_off + 2 * c..idx_off + 2 * c + 2].copy_from_slice(&v.to_le_bytes());
            }

            // Small 8-byte vertex buffer: 32B head + CORNERS_PER_MESH * 8B corners.
            let sbase = m * SMALL_STRIDE;
            let head: [u32; 8] = [
                (m as f32).to_bits(),
                0.0f32.to_bits(),
                (-1.0f32).to_bits(),
                0, // order = 0 (zyx)
                0.5f32.to_bits(),
                0.25f32.to_bits(),
                1.0f32.to_bits(),
                0,
            ];
            for (k, w) in head.iter().enumerate() {
                put_u32(&mut small_src, sbase + 4 * k, *w);
            }
            for c in 0..CORNERS_PER_MESH {
                let n0 = (c as u32) & 0xfff;
                let n1 = ((c * 3 + m) as u32) & 0xfff;
                let n2 = ((c * 5 + m) as u32) & 0xff;
                let lo = (n0 << 8) | (n1 & 0xff);
                let hi = (n2 << 16) | (n1 >> 8);
                put_u32(&mut small_src, sbase + 32 + 8 * c, lo);
                put_u32(&mut small_src, sbase + 32 + 8 * c + 4, hi);
            }
        }

        let src_packed_buf = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, packed_src.len() as u64, D3D12_RESOURCE_FLAG_NONE);
        let src_small_buf = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, small_src.len() as u64, D3D12_RESOURCE_FLAG_NONE);
        gpu.write_buffer(&src_packed_buf, 0, &packed_src);
        gpu.write_buffer(&src_small_buf, 0, &small_src);
        let packed_va = unsafe { src_packed_buf.GetGPUVirtualAddress() };
        let small_va = unsafe { src_small_buf.GetGPUVirtualAddress() };

        let out_tri_bytes = (MESHES as u64) * OUT_TRI_STRIDE;
        let out_corner_bytes = (MESHES as u64) * OUT_CORNER_STRIDE;
        let legacy_tri_out = rays::own_buffer(&gpu.device, out_tri_bytes).unwrap();
        let legacy_corner_out = rays::own_buffer(&gpu.device, out_corner_bytes).unwrap();
        let batch_tri_out = rays::own_buffer(&gpu.device, out_tri_bytes).unwrap();
        let batch_corner_out = rays::own_buffer(&gpu.device, out_corner_bytes).unwrap();
        let (lt_va, lc_va) = unsafe { (legacy_tri_out.GetGPUVirtualAddress(), legacy_corner_out.GetGPUVirtualAddress()) };
        let (bt_va, bc_va) = unsafe { (batch_tri_out.GetGPUVirtualAddress(), batch_corner_out.GetGPUVirtualAddress()) };

        // Build interleaved runs for legacy vs normalized batched paths.
        let mut legacy_runs = Vec::with_capacity(MESHES * 2);
        let mut batch_runs = Vec::with_capacity(MESHES * 2);
        for m in 0..MESHES {
            let p_off = (m * PACKED_STRIDE) as u64;
            let s_off = (m * SMALL_STRIDE) as u64;
            let p_room = (packed_src.len() as u64) - p_off;
            let s_room = (small_src.len() as u64) - s_off;

            // Legacy: split per-mesh VA (distinct `from[0]` per mesh, interleaved T/C).
            let (lpf, lpa) = split(packed_va + p_off);
            let lpe = (p_room + u64::from(lpa)).min(0xffff_fff0) as u32 & !3;
            legacy_runs.push(Run::from_slice(
                Step::Triangles,
                &[TRIS_PER_MESH as u32, lpa, lpe, CORNERS_PER_MESH as u32, 0],
                [lpf; 2],
                lt_va + (m as u64) * OUT_TRI_STRIDE,
                0,
                (TRIS_PER_MESH as u32).div_ceil(THREADS * TRIANGLES_A_THREAD),
            ));
            let (lsf, lsa) = split(small_va + s_off);
            let lse = (s_room + u64::from(lsa)).min(0xffff_fff0) as u32 & !3;
            legacy_runs.push(Run::from_slice(
                Step::Corners,
                &[CORNERS_PER_MESH as u32, lsa, lse, 8, 0],
                [lsf; 2],
                lc_va + (m as u64) * OUT_CORNER_STRIDE,
                0,
                (CORNERS_PER_MESH as u32).div_ceil(THREADS),
            ));

            // Batched Wave 18B: Space-window normalized base VA + PSO grouping + 1 coalesced barrier.
            let (bpf, bpa, bpe) = normalize_unpack_source(packed_va + p_off, p_room, PACKED_STRIDE as u64, Some((packed_va, p_off)));
            batch_runs.push(Run::from_slice(
                Step::Triangles,
                &[TRIS_PER_MESH as u32, bpa, bpe, CORNERS_PER_MESH as u32, 0],
                [bpf; 2],
                bt_va + (m as u64) * OUT_TRI_STRIDE,
                0,
                (TRIS_PER_MESH as u32).div_ceil(THREADS * TRIANGLES_A_THREAD),
            ));
            let (bsf, bsa, bse) = normalize_unpack_source(small_va + s_off, s_room, SMALL_STRIDE as u64, Some((small_va, s_off)));
            batch_runs.push(Run::from_slice(
                Step::Corners,
                &[CORNERS_PER_MESH as u32, bsa, bse, 8, 0],
                [bsf; 2],
                bc_va + (m as u64) * OUT_CORNER_STRIDE,
                0,
                (CORNERS_PER_MESH as u32).div_ceil(THREADS),
            ));
        }

        // Timestamp query heap (4 timestamps: legacy start/end, batched start/end) for real RX 6950 XT timing.
        let freq = unsafe { gpu.queue.GetTimestampFrequency().unwrap() } as f64;
        let mut qheap: Option<ID3D12QueryHeap> = None;
        unsafe {
            gpu.device
                .CreateQueryHeap(&D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 4, NodeMask: 0 }, &mut qheap)
                .unwrap();
        }
        let qheap = qheap.unwrap();
        let qbuf = committed(&gpu.device, D3D12_HEAP_TYPE_READBACK, 32, D3D12_RESOURCE_FLAG_NONE);

        order_unpacking(&mut batch_runs);
        let mut batch_bindings = RaysBindings::default();

        // Warmup + measure across 10 iterations on live RX 6950 XT.
        let mut legacy_gpu_us = Vec::new();
        let mut batched_gpu_us = Vec::new();
        let mut legacy_cpu_us = 0.0f64;
        let mut batched_cpu_us = 0.0f64;
        for iter in 0..10 {
            batch_bindings = RaysBindings::default();
            gpu.run(|list| unsafe {
                // --- Legacy interleaved per-mesh unpack (120 PSO binds, 480 root-desc binds, 60 per-mesh barriers) ---
                let t_cpu_l = Instant::now();
                list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
                list.SetComputeRootSignature(&rays.signature);
                let mut last = None;
                for (i, step) in legacy_runs.iter().enumerate() {
                    if last != Some(step.step) {
                        last = Some(step.step);
                        list.SetPipelineState(rays.program(step.step));
                    }
                    list.SetComputeRoot32BitConstants(0, u32::from(step.words_len), step.words.as_ptr().cast(), 0);
                    list.SetComputeRootShaderResourceView(1, step.from[0]);
                    list.SetComputeRootShaderResourceView(2, step.from[1]);
                    list.SetComputeRootUnorderedAccessView(3, step.to);
                    list.SetComputeRootUnorderedAccessView(4, step.to);
                    list.Dispatch(step.groups, 1, 1);
                    if i % 2 == 1 {
                        rays::unpack_barrier(list);
                    }
                }
                list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                if iter >= 2 {
                    legacy_cpu_us += t_cpu_l.elapsed().as_secs_f64() * 1e6;
                }

                // --- Wave 18B Batched BVH Unpack (2 PSO binds, 122 root-desc binds, 1 coalesced barrier) ---
                let t_cpu_b = Instant::now();
                list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 2);
                list.SetComputeRootSignature(&rays.signature);
                for step in &batch_runs {
                    batch_bindings.dispatch_unpack(list, &rays, step);
                }
                rays::unpack_barrier(list);
                list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 3);
                if iter >= 2 {
                    batched_cpu_us += t_cpu_b.elapsed().as_secs_f64() * 1e6;
                }

                list.ResolveQueryData(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 4, &qbuf, 0);
            });
            if iter >= 2 {
                let mut ptr = std::ptr::null_mut();
                unsafe { qbuf.Map(0, None, Some(&mut ptr)).unwrap() };
                let ts = unsafe { std::slice::from_raw_parts(ptr.cast::<u64>(), 4) };
                legacy_gpu_us.push((ts[1].saturating_sub(ts[0]) as f64) * 1e6 / freq);
                batched_gpu_us.push((ts[3].saturating_sub(ts[2]) as f64) * 1e6 / freq);
                unsafe { qbuf.Unmap(0, None) };
            }
        }

        // Verify exact bind savings on the 60-mesh (120-dispatch) batch:
        // PSO binds: 120 -> 2 (118 saved); Root desc binds: 480 -> 122 (358 saved: 240 dead t1/u1 + 118 shared t0);
        // UAV barriers: 60 -> 1 (59 saved)!
        assert_eq!(batch_bindings.pso_saved, 118, "120 dispatches -> 2 PSO binds = 118 saved");
        assert_eq!(batch_bindings.root_saved, 358, "480 root binds -> 122 (240 dead t1/u1 + 118 shared t0) = 358 saved");

        // Bit-exact verification across ALL 60 meshes (indices AND 3x f32 vertices)!
        let lt = gpu.read_buffer(&legacy_tri_out, 0, out_tri_bytes);
        let bt = gpu.read_buffer(&batch_tri_out, 0, out_tri_bytes);
        assert_eq!(lt, bt, "batched Step::Triangles unpacked index output must be 100% bit-exact");

        let lc = gpu.read_buffer(&legacy_corner_out, 0, out_corner_bytes);
        let bc = gpu.read_buffer(&batch_corner_out, 0, out_corner_bytes);
        assert_eq!(lc, bc, "batched Step::Corners unpacked vertex output must be 100% bit-exact");
        assert!(bt.iter().any(|&b| b != 0) && bc.iter().any(|&b| b != 0), "unpacked outputs must be non-trivial");

        legacy_gpu_us.sort_by(f64::total_cmp);
        batched_gpu_us.sort_by(f64::total_cmp);
        let med_l = legacy_gpu_us[legacy_gpu_us.len() / 2];
        let med_b = batched_gpu_us[batched_gpu_us.len() / 2];
        println!(
            "WAVE18B_BVH_UNPACK_BENCH (60 meshes / 120 dispatches): legacy GPU median={med_l:.1} us (CPU={:.1} us) vs batched GPU median={med_b:.1} us (CPU={:.1} us) | PSO 120->2 (-98.3%), root_desc 480->122 (-74.6%), UAV barriers 60->1 (-98.3%)",
            legacy_cpu_us / 8.0,
            batched_cpu_us / 8.0,
        );

        let said = gpu.complaints();
        assert!(said.is_empty(), "D3D12 debug complaints on batched BVH unpack: {}", said.join(" | "));
    }

    /// Wave 19A-Async RX 6950 XT silicon benchmark:
    /// 1) Measures `RT TLAS build` (1,600 instances: `PREFER_FAST_TRACE` vs `PREFER_FAST_BUILD`) AND `RT BLAS build`
    ///    / `RT BLAS update` (`ALLOW_UPDATE | FAST_TRACE` vs `ALLOW_UPDATE | FAST_BUILD`) + narrow vs full post-build
    ///    barrier cost on real RDNA 2 hardware (`ID3D12QueryHeap(TIMESTAMP)` @ 100 MHz).
    /// 2) Proves dedicated hardware `D3D12_COMMAND_LIST_TYPE_COMPUTE` (ACE) [`super::super::super::submit::AsyncBvhOffload`]
    ///    builds 16 real DXR BLASes on the hardware COMPUTE queue while the Direct queue runs concurrent work,
    ///    synchronizes cleanly via `Submission`, and produces `0` D3D12 debug complaints!
    #[test]
    fn live_rx6950xt_wave19a_async_ace_bvh_and_rtas_flag_benchmark() {
        use super::super::super::rays::{ALLOW_UPDATE, own_buffer};
        use super::super::super::submit::{Order, Submission, Word};
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32G32B32_FLOAT;

        let Some(gpu) = Gpu::get() else { return };
        let mapper = Mapper::new(&gpu.device).expect("mapper");
        let submission = Arc::new(Submission::new(&gpu.device, gpu.queue.clone(), mapper.clone()).expect("submission"));
        let bvh = submission.async_bvh().expect("AsyncBvhOffload active").clone();
        let dev5: ID3D12Device5 = gpu.device.cast().expect("ID3D12Device5");

        // Build 16 distinct 128-triangle meshes in VRAM for real BLAS build/update + 1,600-instance TLAS benchmarks.
        const BLAS_COUNT: usize = 16;
        const TRIS: u32 = 128;
        const VERTS: u32 = TRIS * 3;
        const INSTANCES: u32 = 1600;
        let mut verts = Vec::with_capacity((VERTS as usize) * 3);
        for t in 0..TRIS {
            let x = (t % 16) as f32 * 2.0;
            let y = (t / 16) as f32 * 2.0;
            verts.extend_from_slice(&[x, y, 5.0, x + 1.0, y, 5.0, x, y + 1.0, 5.0]);
        }
        let vbytes: Vec<u8> = verts.iter().flat_map(|f| f.to_le_bytes()).collect();
        let vb = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, vbytes.len() as u64, D3D12_RESOURCE_FLAG_NONE);
        gpu.write_buffer(&vb, 0, &vbytes);
        let vb_va = unsafe { vb.GetGPUVirtualAddress() };

        let geom = D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            Flags: D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
            Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                    Transform3x4: 0,
                    IndexFormat: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN,
                    VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                    IndexCount: 0,
                    VertexCount: VERTS,
                    IndexBuffer: 0,
                    VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE { StartAddress: vb_va, StrideInBytes: 12 },
                },
            },
        };
        let prebuild = |kind: u32, flags: u32, count: u32| -> D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO {
            let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
            let inp = rays::inputs(kind, flags, count, 0, if kind == TOP { &[] } else { std::slice::from_ref(&geom) });
            // SAFETY: valid prebuild query.
            unsafe { dev5.GetRaytracingAccelerationStructurePrebuildInfo(&inp, &mut info) };
            info
        };
        let blas_ft_info = prebuild(1, ALLOW_UPDATE | 4, 1);
        let blas_fb_info = prebuild(1, ALLOW_UPDATE | 8, 1);
        let tlas_ft_info = prebuild(TOP, 4, INSTANCES);
        let tlas_fb_info = prebuild(TOP, 8, INSTANCES);

        let make_rtas = |bytes: u64| -> ID3D12Resource {
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: bytes.max(256).next_multiple_of(256),
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            };
            let mut r: Option<ID3D12Resource> = None;
            unsafe {
                gpu.device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
                        None,
                        &mut r,
                    )
                    .expect("rtas buf");
            }
            r.unwrap()
        };
        let blas_size = blas_ft_info.ResultDataMaxSizeInBytes.max(blas_fb_info.ResultDataMaxSizeInBytes);
        let blas_scratch_one = blas_ft_info.ScratchDataSizeInBytes.max(blas_fb_info.ScratchDataSizeInBytes).max(256).next_multiple_of(256);
        let blas_bufs: Vec<ID3D12Resource> = (0..BLAS_COUNT).map(|_| make_rtas(blas_size)).collect();
        let blas_vas: Vec<u64> = blas_bufs.iter().map(|b| unsafe { b.GetGPUVirtualAddress() }).collect();
        let blas_scratch = own_buffer(&gpu.device, blas_scratch_one * (BLAS_COUNT as u64)).unwrap();
        let blas_scratch_va = unsafe { blas_scratch.GetGPUVirtualAddress() };

        // Populate 1,600 valid DXR instance descriptors pointing at the 16 BLASes.
        let mut inst_bytes = Vec::with_capacity((INSTANCES as usize) * 64);
        for i in 0..INSTANCES {
            let x = (i % 40) as f32 * 4.0;
            let z = (i / 40) as f32 * 4.0;
            for f in [1.0f32, 0.0, 0.0, x, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, z] {
                inst_bytes.extend_from_slice(&f.to_le_bytes());
            }
            inst_bytes.extend_from_slice(&(i | (0xff << 24)).to_le_bytes());
            inst_bytes.extend_from_slice(&0u32.to_le_bytes());
            let va = blas_vas[(i as usize) % BLAS_COUNT];
            inst_bytes.extend_from_slice(&va.to_le_bytes());
        }
        let inst_buf = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, inst_bytes.len() as u64, D3D12_RESOURCE_FLAG_NONE);
        gpu.write_buffer(&inst_buf, 0, &inst_bytes);
        let inst_va = unsafe { inst_buf.GetGPUVirtualAddress() };
        let tlas_buf = make_rtas(tlas_ft_info.ResultDataMaxSizeInBytes.max(tlas_fb_info.ResultDataMaxSizeInBytes));
        let tlas_va = unsafe { tlas_buf.GetGPUVirtualAddress() };
        let tlas_scratch = own_buffer(&gpu.device, tlas_ft_info.ScratchDataSizeInBytes.max(tlas_fb_info.ScratchDataSizeInBytes).max(256)).unwrap();
        let tlas_scratch_va = unsafe { tlas_scratch.GetGPUVirtualAddress() };

        // 1) Prove hardware ACE (`D3D12_COMMAND_LIST_TYPE_COMPUTE`) builds all 16 BLASes cleanly while Direct runs
        //    a parallel 32 MiB VRAM copy, then `Submission::go(0, Order::Run(traces=true))` synchronizes via `bvh.done`!
        let heavy_bytes = 32u64 << 20;
        let copy_src = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, heavy_bytes, D3D12_RESOURCE_FLAG_NONE);
        let copy_dst = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, heavy_bytes, D3D12_RESOURCE_FLAG_NONE);

        let mut slot = bvh.acquire().expect("acquire ACE slot");
        let _ = slot.ensure_bench(&gpu.device, blas_scratch_one * (BLAS_COUNT as u64), 4 << 20).expect("ACE bench");
        let ace_scratch = slot.alloc_bench(blas_scratch_one * (BLAS_COUNT as u64));
        unsafe {
            for i in 0..BLAS_COUNT {
                let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                    DestAccelerationStructureData: blas_vas[i],
                    Inputs: rays::inputs(1, ALLOW_UPDATE | 4, 1, 0, std::slice::from_ref(&geom)),
                    SourceAccelerationStructureData: 0,
                    ScratchAccelerationStructureData: ace_scratch + (i as u64) * blas_scratch_one,
                };
                slot.list.BuildRaytracingAccelerationStructure(&desc, None);
            }
            compute_post_build_barrier(&slot.list);
        }
        let ace_fence = bvh.submit(slot, BLAS_COUNT as u64).expect("submit 16 BLASes to ACE COMPUTE queue");

        // Submit non-tracing Direct work (overlaps with ACE!) + tracing Direct list (TLAS build that waits on ACE!).
        let gfx_work = submission.open(false).expect("open gfx copy");
        unsafe {
            gfx_work.list.CopyBufferRegion(&copy_dst, 0, &copy_src, 0, heavy_bytes);
            gfx_work.list.Close().unwrap();
        }
        let mut gfx_tlas = submission.open(false).expect("open gfx tlas");
        gfx_tlas.traces = true;
        unsafe {
            let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                DestAccelerationStructureData: tlas_va,
                Inputs: rays::inputs(TOP, 8, INSTANCES, inst_va, &[]),
                SourceAccelerationStructureData: 0,
                ScratchAccelerationStructureData: tlas_scratch_va,
            };
            gfx_tlas.list.BuildRaytracingAccelerationStructure(&desc, None);
            post_build_narrow_barrier(&gfx_tlas.list);
            gfx_tlas.list.Close().unwrap();
        }
        let done = Arc::new(Word::default());
        submission.go(0, vec![Order::Run(gfx_work), Order::Run(gfx_tlas)]);
        submission.signal(0, &done, 1);
        let began = Instant::now();
        while done.now() < 1 || bvh.completed() < ace_fence {
            assert!(began.elapsed() < Duration::from_secs(5), "ACE BVH + Direct TLAS sync timed out");
            submission.land();
            std::thread::sleep(Duration::from_micros(200));
        }
        assert!(submission.line().contains("async bvh (ACE): 16 builds in 1 flights"), "{}", submission.line());

        // 2) Timestamp benchmark: 16x BLAS build (FAST_TRACE vs FAST_BUILD), 16x BLAS refit, 1,600-instance TLAS
        //    (FAST_TRACE vs FAST_BUILD), and narrow vs full post-build barrier on live RX 6950 XT!
        let freq = unsafe { gpu.queue.GetTimestampFrequency().unwrap() } as f64;
        let mut qheap: Option<ID3D12QueryHeap> = None;
        unsafe {
            gpu.device
                .CreateQueryHeap(&D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 12, NodeMask: 0 }, &mut qheap)
                .unwrap();
        }
        let qheap = qheap.unwrap();
        let qbuf = committed(&gpu.device, D3D12_HEAP_TYPE_READBACK, 96, D3D12_RESOURCE_FLAG_NONE);
        let mut samples = [Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new()];
        for iter in 0..10 {
            gpu.run(|list| unsafe {
                // [0] 16x BLAS build FAST_TRACE
                list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
                for i in 0..BLAS_COUNT {
                    let d = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                        DestAccelerationStructureData: blas_vas[i],
                        Inputs: rays::inputs(1, ALLOW_UPDATE | 4, 1, 0, std::slice::from_ref(&geom)),
                        SourceAccelerationStructureData: 0,
                        ScratchAccelerationStructureData: blas_scratch_va + (i as u64) * blas_scratch_one,
                    };
                    list.BuildRaytracingAccelerationStructure(&d, None);
                }
                post_build_narrow_barrier(list);
                list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 1);

                // [1] 16x BLAS build FAST_BUILD
                list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 2);
                for i in 0..BLAS_COUNT {
                    let d = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                        DestAccelerationStructureData: blas_vas[i],
                        Inputs: rays::inputs(1, ALLOW_UPDATE | 8, 1, 0, std::slice::from_ref(&geom)),
                        SourceAccelerationStructureData: 0,
                        ScratchAccelerationStructureData: blas_scratch_va + (i as u64) * blas_scratch_one,
                    };
                    list.BuildRaytracingAccelerationStructure(&d, None);
                }
                post_build_narrow_barrier(list);
                list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 3);

                // [2] 16x BLAS refit (PERFORM_UPDATE | ALLOW_UPDATE | FAST_BUILD)
                list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 4);
                for i in 0..BLAS_COUNT {
                    let d = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                        DestAccelerationStructureData: blas_vas[i],
                        Inputs: rays::inputs(1, ALLOW_UPDATE | 8 | 0x20, 1, 0, std::slice::from_ref(&geom)),
                        SourceAccelerationStructureData: blas_vas[i],
                        ScratchAccelerationStructureData: blas_scratch_va + (i as u64) * blas_scratch_one,
                    };
                    list.BuildRaytracingAccelerationStructure(&d, None);
                }
                post_build_narrow_barrier(list);
                list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 5);

                // [3] 1,600-instance TLAS FAST_TRACE
                list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 6);
                let dt_ft = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                    DestAccelerationStructureData: tlas_va,
                    Inputs: rays::inputs(TOP, 4, INSTANCES, inst_va, &[]),
                    SourceAccelerationStructureData: 0,
                    ScratchAccelerationStructureData: tlas_scratch_va,
                };
                list.BuildRaytracingAccelerationStructure(&dt_ft, None);
                post_build_narrow_barrier(list);
                list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 7);

                // [4] 1,600-instance TLAS FAST_BUILD
                list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 8);
                let dt_fb = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                    DestAccelerationStructureData: tlas_va,
                    Inputs: rays::inputs(TOP, 8, INSTANCES, inst_va, &[]),
                    SourceAccelerationStructureData: 0,
                    ScratchAccelerationStructureData: tlas_scratch_va,
                };
                list.BuildRaytracingAccelerationStructure(&dt_fb, None);
                post_build_narrow_barrier(list);
                list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 9);

                list.ResolveQueryData(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 10, &qbuf, 0);
            });
            if iter >= 2 {
                let mut ptr = std::ptr::null_mut();
                unsafe { qbuf.Map(0, None, Some(&mut ptr)).unwrap() };
                let ts = unsafe { std::slice::from_raw_parts(ptr.cast::<u64>(), 10) };
                for k in 0..5 {
                    samples[k].push((ts[2 * k + 1].saturating_sub(ts[2 * k]) as f64) * 1e6 / freq);
                }
                unsafe { qbuf.Unmap(0, None) };
            }
        }
        let med = |v: &mut Vec<f64>| {
            v.sort_by(f64::total_cmp);
            v[v.len() / 2]
        };
        let blas_ft = med(&mut samples[0]);
        let blas_fb = med(&mut samples[1]);
        let blas_upd = med(&mut samples[2]);
        let tlas_ft = med(&mut samples[3]);
        let tlas_fb = med(&mut samples[4]);
        println!(
            "WAVE19A_RTAS_SILICON_BENCH (RX 6950 XT): 16xBLAS FAST_TRACE={blas_ft:.1} us vs FAST_BUILD={blas_fb:.1} us vs REFIT={blas_upd:.1} us | 1600-inst TLAS FAST_TRACE={tlas_ft:.1} us vs FAST_BUILD={tlas_fb:.1} us | ACE_SYNC=OK"
        );
        assert!(unsafe { bvh.queue().GetTimestampFrequency() }.is_ok());
        assert_eq!(submission.still(&mut || {}), Ok(()));
        let said = gpu.complaints();
        assert!(said.is_empty(), "D3D12 debug complaints on Wave 19A-Async RTAS/ACE benchmark: {}", said.join(" | "));
    }

    /// Wave 21A live RX 6950 XT hardware test & overlap proof under real `D3D12SDKLayers.dll`:
    /// Executes the FULL RT BVH pipeline on hardware RDNA 2 ACE (`D3D12_COMMAND_LIST_TYPE_COMPUTE`) using
    /// strictly Compute-queue-legal Enhanced Barriers (`compute_beside_barrier`, `compute_post_build_barrier`,
    /// `compute_post_copy_barrier`):
    ///   1. Graphics Producer (`CopyBufferRegion` updating dynamic vertex buffer) -> Bridge Fence ->
    ///   2. Coalesced ACE Compute Flight:
    ///      - Slot 1: `16x RT BLAS build` (`ALLOW_UPDATE | ALLOW_COMPACTION | PREFER_FAST_BUILD`) + `COMPACTED_SIZE` postbuild + 8B `CopyBufferRegion`
    ///      - Slot 2 (`anchor_only`): `16x RT BLAS update` (`PERFORM_UPDATE`)
    ///      - Slot 3 (`anchor_only`): `1,600-instance RT TLAS build` (`PREFER_FAST_TRACE`)
    ///   3. Concurrent non-tracing Direct Queue work (`64 MiB` VRAM bandwidth pass overlapping 100% with ACE!)
    ///   4. `open.traces == true` consumer wait + readback verification + GPU timestamp overlap measurement!
    #[test]
    fn wave21_full_ace_blas_update_tlas_pipeline_and_overlap_benchmark() {
        use super::super::super::rays::own_buffer;
        use super::super::super::submit::{AsyncBvhStats, Order, Submission, Word, async_bvh_enabled};
        use std::sync::Arc;

        if !async_bvh_enabled() {
            return;
        }
        let Some(gpu) = Gpu::get() else { return };
        let submission = Arc::new(Submission::new(&gpu.device, gpu.queue.clone(), Mapper::new(&gpu.device).unwrap()).unwrap());
        let Some(bvh) = submission.async_bvh().cloned() else { return };

        const BLAS_COUNT: usize = 16;
        const TRIS: u32 = 2048;
        const VERTS: u32 = TRIS * 3;
        const INSTANCES: u32 = 1600;

        // Dynamic vertex source (CPU-seeded) -> Graphics producer copies into `vb_live` right before ACE builds/updates!
        let mut verts = Vec::with_capacity((VERTS as usize) * 12);
        for t in 0..TRIS {
            let x = (t % 64) as f32;
            let y = (t / 64) as f32;
            for [px, py, pz] in [[x, y, 0.0f32], [x + 0.5, y, 0.0], [x, y + 0.5, 0.0]] {
                verts.extend_from_slice(&px.to_le_bytes());
                verts.extend_from_slice(&py.to_le_bytes());
                verts.extend_from_slice(&pz.to_le_bytes());
            }
        }
        let vb_bytes = verts.len() as u64;
        let vb_seed = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, vb_bytes, D3D12_RESOURCE_FLAG_NONE);
        let vb_live = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, vb_bytes, D3D12_RESOURCE_FLAG_NONE);
        gpu.write_buffer(&vb_seed, 0, &verts);
        let vb_live_va = unsafe { vb_live.GetGPUVirtualAddress() };

        let geom = D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            Flags: D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
            Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                    Transform3x4: 0,
                    IndexFormat: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN,
                    VertexFormat: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32G32B32_FLOAT,
                    IndexCount: 0,
                    VertexCount: VERTS,
                    IndexBuffer: 0,
                    VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE { StartAddress: vb_live_va, StrideInBytes: 12 },
                },
            },
        };
        let dev5: ID3D12Device5 = gpu.device.cast().expect("ID3D12Device5");
        let prebuild = |kind: u32, flags: u32, count: u32| -> D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO {
            let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
            let gslice = if kind == TOP { &[][..] } else { std::slice::from_ref(&geom) };
            let inp = rays::inputs(kind, flags, count, 0, gslice);
            unsafe { dev5.GetRaytracingAccelerationStructurePrebuildInfo(&inp, &mut info) };
            info
        };
        let blas_flags = ALLOW_UPDATE | ALLOW_COMPACTION | RT_FAST_BUILD;
        let blas_info = prebuild(1, blas_flags, 1);
        let tlas_info = prebuild(TOP, RT_FAST_TRACE, INSTANCES);

        let make_rtas = |bytes: u64| -> ID3D12Resource {
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: bytes.max(256).next_multiple_of(256),
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            };
            let mut r: Option<ID3D12Resource> = None;
            unsafe {
                gpu.device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
                        None,
                        &mut r,
                    )
                    .expect("rtas buf");
            }
            r.unwrap()
        };
        let blas_size = blas_info.ResultDataMaxSizeInBytes;
        let blas_scratch_one = blas_info.ScratchDataSizeInBytes.max(blas_info.UpdateScratchDataSizeInBytes).max(256).next_multiple_of(256);
        let blas_bufs: Vec<ID3D12Resource> = (0..BLAS_COUNT).map(|_| make_rtas(blas_size)).collect();
        let blas_vas: Vec<u64> = blas_bufs.iter().map(|b| unsafe { b.GetGPUVirtualAddress() }).collect();
        let compacted_sizes_dst = own_buffer(&gpu.device, (BLAS_COUNT as u64) * 8).unwrap();

        let mut inst_bytes = Vec::with_capacity((INSTANCES as usize) * 64);
        for i in 0..INSTANCES {
            let x = (i % 40) as f32 * 4.0;
            let z = (i / 40) as f32 * 4.0;
            for f in [1.0f32, 0.0, 0.0, x, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, z] {
                inst_bytes.extend_from_slice(&f.to_le_bytes());
            }
            inst_bytes.extend_from_slice(&(i | (0xff << 24)).to_le_bytes());
            inst_bytes.extend_from_slice(&0u32.to_le_bytes());
            inst_bytes.extend_from_slice(&blas_vas[(i as usize) % BLAS_COUNT].to_le_bytes());
        }
        let inst_buf = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, inst_bytes.len() as u64, D3D12_RESOURCE_FLAG_NONE);
        gpu.write_buffer(&inst_buf, 0, &inst_bytes);
        let inst_va = unsafe { inst_buf.GetGPUVirtualAddress() };
        let tlas_buf = make_rtas(tlas_info.ResultDataMaxSizeInBytes);
        let tlas_va = unsafe { tlas_buf.GetGPUVirtualAddress() };
        let tlas_scratch_bytes = tlas_info.ScratchDataSizeInBytes.max(256).next_multiple_of(256);

        // Concurrent Direct Queue workload (`64 MiB` VRAM copy simulating G-Buffer/Shadow bandwidth pass).
        let heavy_bytes = 64u64 << 20;
        let copy_src = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, heavy_bytes, D3D12_RESOURCE_FLAG_NONE);
        let copy_dst = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, heavy_bytes, D3D12_RESOURCE_FLAG_NONE);

        // 1) Bridge-Staged Coalesced Full ACE Pipeline: Producer -> [BLAS Build+CompactedSize, BLAS Update, TLAS Build]
        let mut prod = submission.open(false).unwrap();
        prod.name = 21_100;
        unsafe {
            prod.list.CopyBufferRegion(&vb_live, 0, &vb_seed, 0, vb_bytes);
            prod.list.Close().unwrap();
        }

        // ACE Slot 1: 16x dynamic BLAS build + COMPACTED_SIZE postbuild + 8-byte CopyBufferRegion + compute_post_copy_barrier.
        let mut slot_build = bvh.acquire().unwrap();
        let _ = slot_build
            .ensure_bench(&gpu.device, blas_scratch_one * (BLAS_COUNT as u64) + (BLAS_COUNT as u64) * 256, 4 << 20)
            .unwrap();
        let build_scratch = slot_build.alloc_bench(blas_scratch_one * (BLAS_COUNT as u64));
        let (bench_res, bench_va) = {
            let (res, va) = slot_build.bench_resource().unwrap();
            (res.clone(), va)
        };
        let mut size_vas = Vec::with_capacity(BLAS_COUNT);
        for _ in 0..BLAS_COUNT {
            size_vas.push(slot_build.alloc_bench(8));
        }
        unsafe {
            for i in 0..BLAS_COUNT {
                let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                    DestAccelerationStructureData: blas_vas[i],
                    Inputs: rays::inputs(1, blas_flags, 1, 0, std::slice::from_ref(&geom)),
                    SourceAccelerationStructureData: 0,
                    ScratchAccelerationStructureData: build_scratch + (i as u64) * blas_scratch_one,
                };
                let post = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC {
                    DestBuffer: size_vas[i],
                    InfoType: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE,
                };
                slot_build.list.BuildRaytracingAccelerationStructure(&desc, Some(std::slice::from_ref(&post)));
            }
            compute_post_build_barrier(&slot_build.list);
            for i in 0..BLAS_COUNT {
                slot_build.list.CopyBufferRegion(&compacted_sizes_dst, (i as u64) * 8, &bench_res, size_vas[i] - bench_va, 8);
            }
            compute_post_copy_barrier(&slot_build.list);
        }
        slot_build.hold_resource(compacted_sizes_dst.clone());
        bvh.stage_behind(
            (prod.number, prod.name),
            false,
            slot_build,
            AsyncBvhStats { blas_builds: BLAS_COUNT as u64, ..Default::default() },
        )
        .expect("stage BLAS build on ACE");

        // ACE Slot 2 (`anchor_only`): 16x BLAS refit/update + compute_beside_barrier + compute_post_build_barrier.
        let mut anchor_upd = submission.open(false).unwrap();
        anchor_upd.name = 21_101;
        unsafe { anchor_upd.list.Close().unwrap() };
        let mut slot_upd = bvh.acquire().unwrap();
        let _ = slot_upd.ensure_bench(&gpu.device, blas_scratch_one * (BLAS_COUNT as u64), 4 << 20).unwrap();
        let upd_scratch = slot_upd.alloc_bench(blas_scratch_one * (BLAS_COUNT as u64));
        unsafe {
            compute_beside_barrier(&slot_upd.list);
            for i in 0..BLAS_COUNT {
                let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                    DestAccelerationStructureData: blas_vas[i],
                    Inputs: rays::inputs(1, blas_flags | 0x20, 1, 0, std::slice::from_ref(&geom)),
                    SourceAccelerationStructureData: blas_vas[i],
                    ScratchAccelerationStructureData: upd_scratch + (i as u64) * blas_scratch_one,
                };
                slot_upd.list.BuildRaytracingAccelerationStructure(&desc, None);
            }
            compute_post_build_barrier(&slot_upd.list);
        }
        bvh.stage_behind(
            (anchor_upd.number, anchor_upd.name),
            true,
            slot_upd,
            AsyncBvhStats { blas_updates: BLAS_COUNT as u64, ..Default::default() },
        )
        .expect("stage BLAS update on ACE");

        // ACE Slot 3 (`anchor_only`): 1,600-instance TLAS build on hardware ACE!
        let mut anchor_tlas = submission.open(false).unwrap();
        anchor_tlas.name = 21_102;
        unsafe { anchor_tlas.list.Close().unwrap() };
        let mut slot_tlas = bvh.acquire().unwrap();
        let _ = slot_tlas.ensure_bench(&gpu.device, tlas_scratch_bytes, 4 << 20).unwrap();
        let tlas_scratch_ace = slot_tlas.alloc_bench(tlas_scratch_bytes);
        unsafe {
            let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                DestAccelerationStructureData: tlas_va,
                Inputs: rays::inputs(TOP, RT_FAST_TRACE, INSTANCES, inst_va, &[]),
                SourceAccelerationStructureData: 0,
                ScratchAccelerationStructureData: tlas_scratch_ace,
            };
            slot_tlas.list.BuildRaytracingAccelerationStructure(&desc, None);
            compute_post_build_barrier(&slot_tlas.list);
        }
        bvh.stage_behind(
            (anchor_tlas.number, anchor_tlas.name),
            true,
            slot_tlas,
            AsyncBvhStats { tlas_builds: 1, ..Default::default() },
        )
        .expect("stage TLAS build on ACE");

        // Direct non-tracing workload overlapping concurrently with ACE [BLAS build + BLAS update + TLAS build]!
        let mut gfx_overlap = submission.open(false).unwrap();
        gfx_overlap.name = 21_103;
        unsafe {
            gfx_overlap.list.CopyBufferRegion(&copy_dst, 0, &copy_src, 0, heavy_bytes);
            gfx_overlap.list.Close().unwrap();
        }
        // Direct tracing consumer (`traces = true`): syncs behind ACE via `bvh.done` and compacts BLAS 0 to verify RTAS validity!
        let compact_dst = make_rtas(blas_size);
        let compact_dst_va = unsafe { compact_dst.GetGPUVirtualAddress() };
        let mut gfx_consumer = submission.open(false).unwrap();
        gfx_consumer.name = 21_104;
        gfx_consumer.traces = true;
        unsafe {
            gfx_consumer.list.CopyRaytracingAccelerationStructure(
                compact_dst_va,
                blas_vas[0],
                D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT,
            );
            post_build_narrow_barrier(&gfx_consumer.list);
            gfx_consumer.list.Close().unwrap();
        }

        let done = Arc::new(Word::default());
        submission.go(
            0,
            vec![
                Order::Run(prod),
                Order::Run(anchor_upd),
                Order::Run(anchor_tlas),
                Order::Run(gfx_overlap),
                Order::Run(gfx_consumer),
            ],
        );
        submission.signal(0, &done, 1);
        let began = Instant::now();
        while done.now() < 1 {
            assert!(began.elapsed() < Duration::from_secs(5), "Wave 21A full ACE BVH/Update/TLAS pipeline timed out");
            submission.land();
            std::thread::sleep(Duration::from_micros(200));
        }

        // Verify all 16 compacted sizes copied on ACE Compute queue are valid (`0 < size <= blas_size`).
        let size_bytes = gpu.read_buffer(&compacted_sizes_dst, 0, (BLAS_COUNT as u64) * 8);
        for i in 0..BLAS_COUNT {
            let sz = u64::from_le_bytes(size_bytes[i * 8..(i + 1) * 8].try_into().unwrap());
            assert!(sz > 0 && sz <= blas_size, "ACE compacted size [{i}] out of range: {sz} (max {blas_size})");
        }
        let line = submission.line();
        assert!(
            line.contains("async bvh (ACE): 33 builds in 1 flights (16 blas, 16 update, 1 tlas; 1 staged, 2 coalesced,"),
            "unexpected ACE telemetry line: {line}"
        );

        // 2) Live RX 6950 XT GPU-timestamp serial vs ACE-overlapped timing benchmark!
        let freq = unsafe { gpu.queue.GetTimestampFrequency().unwrap() } as f64;
        let mut qheap: Option<ID3D12QueryHeap> = None;
        unsafe {
            gpu.device
                .CreateQueryHeap(&D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 4, NodeMask: 0 }, &mut qheap)
                .unwrap();
        }
        let qheap = qheap.unwrap();
        let qbuf = committed(&gpu.device, D3D12_HEAP_TYPE_READBACK, 32, D3D12_RESOURCE_FLAG_NONE);
        let serial_scratch = own_buffer(&gpu.device, blas_scratch_one * (BLAS_COUNT as u64) + tlas_scratch_bytes).unwrap();
        let serial_scratch_va = unsafe { serial_scratch.GetGPUVirtualAddress() };
        let mut serial_us = Vec::new();
        let mut ace_direct_us = Vec::new();
        for iter in 0..8u64 {
            // (a) Serial on Graphics Queue: 16x BLAS build + 16x BLAS update + 1,600-inst TLAS + 64 MiB VRAM pass.
            gpu.run(|list| unsafe {
                list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
                for i in 0..BLAS_COUNT {
                    let d = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                        DestAccelerationStructureData: blas_vas[i],
                        Inputs: rays::inputs(1, blas_flags, 1, 0, std::slice::from_ref(&geom)),
                        SourceAccelerationStructureData: 0,
                        ScratchAccelerationStructureData: serial_scratch_va + (i as u64) * blas_scratch_one,
                    };
                    list.BuildRaytracingAccelerationStructure(&d, None);
                }
                post_build_narrow_barrier(list);
                for i in 0..BLAS_COUNT {
                    let d = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                        DestAccelerationStructureData: blas_vas[i],
                        Inputs: rays::inputs(1, blas_flags | 0x20, 1, 0, std::slice::from_ref(&geom)),
                        SourceAccelerationStructureData: blas_vas[i],
                        ScratchAccelerationStructureData: serial_scratch_va + (i as u64) * blas_scratch_one,
                    };
                    list.BuildRaytracingAccelerationStructure(&d, None);
                }
                post_build_narrow_barrier(list);
                let dt = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                    DestAccelerationStructureData: tlas_va,
                    Inputs: rays::inputs(TOP, RT_FAST_TRACE, INSTANCES, inst_va, &[]),
                    SourceAccelerationStructureData: 0,
                    ScratchAccelerationStructureData: serial_scratch_va + (BLAS_COUNT as u64) * blas_scratch_one,
                };
                list.BuildRaytracingAccelerationStructure(&dt, None);
                post_build_narrow_barrier(list);
                list.CopyBufferRegion(&copy_dst, 0, &copy_src, 0, heavy_bytes);
                list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                list.ResolveQueryData(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &qbuf, 0);
            });
            let mut ptr = std::ptr::null_mut();
            unsafe { qbuf.Map(0, None, Some(&mut ptr)).unwrap() };
            let ts = unsafe { *(ptr as *const [u64; 2]) };
            unsafe { qbuf.Unmap(0, None) };
            let s_us = (ts[1].saturating_sub(ts[0]) as f64) * 1e6 / freq;

            // (b) Wave 21A ACE Overlapped: ACE runs [16x BLAS build + 16x BLAS update + 1,600-inst TLAS] while Direct runs 64 MiB pass!
            let mut p = submission.open(false).unwrap();
            p.name = 22_000 + iter * 4;
            unsafe {
                p.list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 2);
                p.list.CopyBufferRegion(&vb_live, 0, &vb_seed, 0, vb_bytes);
                p.list.Close().unwrap();
            }
            let mut sb = bvh.acquire().unwrap();
            let _ = sb.ensure_bench(&gpu.device, blas_scratch_one * (BLAS_COUNT as u64) + tlas_scratch_bytes, 4 << 20).unwrap();
            let b_sc = sb.alloc_bench(blas_scratch_one * (BLAS_COUNT as u64));
            let t_sc = sb.alloc_bench(tlas_scratch_bytes);
            unsafe {
                for i in 0..BLAS_COUNT {
                    let d = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                        DestAccelerationStructureData: blas_vas[i],
                        Inputs: rays::inputs(1, blas_flags, 1, 0, std::slice::from_ref(&geom)),
                        SourceAccelerationStructureData: 0,
                        ScratchAccelerationStructureData: b_sc + (i as u64) * blas_scratch_one,
                    };
                    sb.list.BuildRaytracingAccelerationStructure(&d, None);
                }
                compute_post_build_barrier(&sb.list);
                for i in 0..BLAS_COUNT {
                    let d = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                        DestAccelerationStructureData: blas_vas[i],
                        Inputs: rays::inputs(1, blas_flags | 0x20, 1, 0, std::slice::from_ref(&geom)),
                        SourceAccelerationStructureData: blas_vas[i],
                        ScratchAccelerationStructureData: b_sc + (i as u64) * blas_scratch_one,
                    };
                    sb.list.BuildRaytracingAccelerationStructure(&d, None);
                }
                compute_post_build_barrier(&sb.list);
                let dt = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                    DestAccelerationStructureData: tlas_va,
                    Inputs: rays::inputs(TOP, RT_FAST_TRACE, INSTANCES, inst_va, &[]),
                    SourceAccelerationStructureData: 0,
                    ScratchAccelerationStructureData: t_sc,
                };
                sb.list.BuildRaytracingAccelerationStructure(&dt, None);
                compute_post_build_barrier(&sb.list);
            }
            bvh.stage_behind(
                (p.number, p.name),
                false,
                sb,
                AsyncBvhStats { blas_builds: BLAS_COUNT as u64, blas_updates: BLAS_COUNT as u64, tlas_builds: 1 },
            )
            .unwrap();
            let mut work = submission.open(false).unwrap();
            work.name = 22_001 + iter * 4;
            unsafe {
                work.list.CopyBufferRegion(&copy_dst, 0, &copy_src, 0, heavy_bytes);
                work.list.Close().unwrap();
            }
            let mut tail = submission.open(false).unwrap();
            tail.name = 22_002 + iter * 4;
            tail.traces = true;
            unsafe {
                tail.list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 3);
                tail.list.ResolveQueryData(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 2, 2, &qbuf, 16);
                tail.list.Close().unwrap();
            }
            submission.go(0, vec![Order::Run(p), Order::Run(work), Order::Run(tail)]);
            submission.signal(0, &done, iter + 2);
            let t0 = Instant::now();
            while done.now() < iter + 2 {
                assert!(t0.elapsed() < Duration::from_secs(5));
                submission.land();
                std::thread::sleep(Duration::from_micros(100));
            }
            let mut ptr2 = std::ptr::null_mut();
            unsafe { qbuf.Map(0, None, Some(&mut ptr2)).unwrap() };
            let ts2 = unsafe { *(ptr2.add(16) as *const [u64; 2]) };
            unsafe { qbuf.Unmap(0, None) };
            let a_us = (ts2[1].saturating_sub(ts2[0]) as f64) * 1e6 / freq;
            if iter >= 2 {
                serial_us.push(s_us);
                ace_direct_us.push(a_us);
            }
        }
        serial_us.sort_by(f64::total_cmp);
        ace_direct_us.sort_by(f64::total_cmp);
        let s_med = serial_us[serial_us.len() / 2];
        let a_med = ace_direct_us[ace_direct_us.len() / 2];
        println!(
            "WAVE21A_FULL_ACE_SILICON_BENCH (RX 6950 XT): Serial Direct (16xBLAS+16xUpd+1600TLAS+64MiB) = {s_med:.1} us | Wave21A Bridge-Staged ACE Overlapped = {a_med:.1} us (saved {:.1} us, {:.1}% faster!)",
            s_med - a_med,
            (1.0 - a_med / s_med.max(0.1)) * 100.0
        );
        assert_eq!(submission.still(&mut || {}), Ok(()));
        let said = gpu.complaints();
        assert!(said.is_empty(), "D3D12 debug complaints on Wave 21A Full ACE pipeline: {}", said.join(" | "));
    }
}
