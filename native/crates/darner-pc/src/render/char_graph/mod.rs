//! GPU dispatcher for the fused character neural network (`184 -> 2` compute dispatches).
//!
//! Embeds `char_trunk.dxil` (`[numthreads(256,1,1)]`) and `char_wide.dxil` (`[numthreads(64,1,1)]`),
//! extracts their shared 6-root-parameter descriptor-free root signature (`CBV(b0), SRV(t0), SRV(t1),
//! SRV(t2), UAV(u0), UAV(u1)`), reads back each newly seen character model's feature/scatter tables
//! once over `Recorder` via Enhanced Barriers, compiles the fused plan on a background thread, and
//! executes up to [`JOBS`] independent character jobs per frame in 2 compute passes.
//!
//! Ported from LMB `crates/larp-gpu/src/char_graph.rs` onto `darner-pc`'s `Space` + Enhanced Barriers
//! (GPL-3.0-or-later).
mod outcome;
mod plan;

use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::Interface;

use super::hooks;
use super::recorder::{Lists, Recorder};

pub use outcome::{Outcome, count};

const TRUNK_CODE: &[u8] = include_bytes!("../../../shaders/char_trunk.dxil");
const WIDE_CODE: &[u8] = include_bytes!("../../../shaders/char_wide.dxil");
const WIDE_GROUP: u32 = 64;
const MODELS: usize = 128;
pub const JOBS: usize = 32;
const TRUNK_STRIDE: u64 = 4096;
const RETRY_AFTER: u32 = 60;
const UNSWEPT_MOST: u64 = 16;
/// Conservative fallback frame floor when no live [`Lists`] GPU fence tracker is attached (e.g. unit tests).
const READBACK_FRAMES: u64 = 6;
/// Minimum frame boundary paired with real hardware GPU-fence completion (`Lists::through`),
/// covering full triple-buffered swapchain flight depth.
const MIN_FENCE_FRAMES: u64 = 3;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Range {
    pub address: u64,
    pub bytes: u64,
}

impl Range {
    pub fn overlaps(&self, other: &Self) -> bool {
        let end = |range: &Self| range.address.saturating_add(range.bytes);
        self.address.max(other.address) < end(self).min(end(other))
    }
}

/// A place in the title's table of weight buffers and the asset it held.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Slot {
    pub index: u32,
    pub asset: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Key {
    pub identity: u64,
    pub slots: [Slot; 2],
    pub weights: Range,
    pub table: Range,
}

pub struct Model {
    pub key: Key,
    pub features: Vec<u8>,
    pub program: Vec<u8>,
    pub scratch_halves: usize,
    pub inputs: u32,
    pub outputs: u32,
}

pub struct Job {
    pub model: Arc<Bound>,
    pub input: Range,
    pub output: Range,
}

pub enum Found {
    Ready(Arc<Bound>),
    Unknown,
    Left(Outcome),
}

/// Hardware GPU-fence completion gate backed by [`Lists::through`] (`ID3D12Fence::GetCompletedValue`)
/// paired with a conservative frame floor (`MIN_FENCE_FRAMES`), falling back to `READBACK_FRAMES`
/// only in standalone tests without a live submission engine.
#[derive(Clone)]
struct CompletionGate {
    queued_frame: u64,
    queued_at: Instant,
    lists: Option<Arc<dyn Lists>>,
}

impl CompletionGate {
    fn live(queued_frame: u64, queued_at: Instant, lists: Arc<dyn Lists>) -> Self {
        Self { queued_frame, queued_at, lists: Some(lists) }
    }

    fn from_now(lists: Option<Arc<dyn Lists>>) -> Self {
        Self {
            queued_frame: FRAME.load(Ordering::Relaxed),
            queued_at: Instant::now(),
            lists,
        }
    }

    #[inline]
    fn is_complete(&self, now_frame: u64) -> bool {
        match &self.lists {
            Some(lists) => now_frame >= self.queued_frame.saturating_add(MIN_FENCE_FRAMES) && lists.through(self.queued_at),
            None => now_frame >= self.queued_frame.saturating_add(READBACK_FRAMES),
        }
    }
}

struct Reading {
    gate: CompletionGate,
    device: ID3D12Device,
    buffer: ID3D12Resource,
}

impl Drop for Reading {
    fn drop(&mut self) {
        retire(self.buffer.clone(), self.gate.clone());
    }
}

/// A model whose plan is built and backed by both upload (immediate race-free VA) and VRAM default buffer.
pub struct Bound {
    plan: ID3D12Resource,
    upload: ID3D12Resource,
    plan_va: u64,
    upload_va: u64,
    bytes: u64,
    /// Ensures the one-time `upload -> plan` copy is recorded at most once.
    copy_recorded: AtomicBool,
    /// GPU fence completion gate populated once the `upload -> plan` copy is recorded.
    copy_gate: OnceLock<CompletionGate>,
    /// Fast-path latch set once `copy_gate` has proven GPU-complete so later frames skip fence polling.
    plan_promoted: AtomicBool,
    /// Live submission engine handle for fence-accurate resource retirement on drop.
    lists: Option<Arc<dyn Lists>>,
    weights: Range,
    inputs: u32,
    outputs: u32,
}

impl Bound {
    #[inline]
    fn plan_ready(&self, now: u64) -> bool {
        if self.plan_promoted.load(Ordering::Acquire) {
            return true;
        }
        let Some(gate) = self.copy_gate.get() else {
            return false;
        };
        if gate.is_complete(now) {
            self.plan_promoted.store(true, Ordering::Release);
            true
        } else {
            false
        }
    }
}

// SAFETY: D3D12 interfaces are free-threaded; all mutability is atomic or `OnceLock`.
unsafe impl Send for Reading {}
unsafe impl Sync for Reading {}
unsafe impl Send for Bound {}
unsafe impl Sync for Bound {}

impl Drop for Bound {
    fn drop(&mut self) {
        let gate = CompletionGate::from_now(self.lists.clone());
        retire(self.plan.clone(), gate.clone());
        retire(self.upload.clone(), gate);
    }
}

struct Source {
    model: Model,
    network: plan::Network,
    reading: OnceLock<Reading>,
}

enum Stage {
    Reading(Arc<Source>),
    Building(Arc<Made>),
    Ready(Arc<Bound>),
    CopyFailed { why: Outcome, asked: u32 },
    Refused(Outcome),
}

type Made = OnceLock<Result<Arc<Bound>, Outcome>>;

struct Entry {
    key: Key,
    used: u64,
    stage: Stage,
}

struct Models {
    entries: Vec<Entry>,
    clock: u64,
    swept: u64,
}

static KNOWN: Mutex<Models> = Mutex::new(Models::new());
static FRAME: AtomicU64 = AtomicU64::new(0);
static RETIRED: Mutex<VecDeque<(CompletionGate, ID3D12Resource)>> = Mutex::new(VecDeque::new());

fn retire(resource: ID3D12Resource, gate: CompletionGate) {
    let mut retired = RETIRED.lock().unwrap_or_else(|e| e.into_inner());
    retired.push_back((gate, resource));
}

fn drain_retired(now: u64) {
    let mut drop_list = Vec::new();
    {
        let mut retired = RETIRED.lock().unwrap_or_else(|e| e.into_inner());
        let mut keep = VecDeque::with_capacity(retired.len());
        while let Some((gate, res)) = retired.pop_front() {
            if gate.is_complete(now) {
                drop_list.push(res);
            } else {
                keep.push_back((gate, res));
            }
        }
        *retired = keep;
    }
    drop(drop_list);
}

impl Models {
    const fn new() -> Self {
        Self { entries: Vec::new(), clock: 0, swept: 0 }
    }

    fn find(&mut self, key: &Key, now: u64) -> Found {
        self.clock += 1;
        let Some(at) = self.entries.iter().position(|entry| entry.key == *key) else {
            return Found::Unknown;
        };
        let entry = &mut self.entries[at];
        entry.used = self.clock;
        match &mut entry.stage {
            Stage::Ready(bound) => Found::Ready(bound.clone()),
            Stage::Refused(why) => Found::Left(*why),
            Stage::CopyFailed { asked, .. } if *asked == RETRY_AFTER => Found::Unknown,
            Stage::CopyFailed { why, asked } => {
                *asked += 1;
                Found::Left(*why)
            }
            Stage::Reading(source) => match source.reading.get() {
                Some(reading) if reading.gate.is_complete(now) => {
                    entry.stage = Stage::Building(build(source.clone()));
                    Found::Left(Outcome::WaitingPlan)
                }
                None if Arc::strong_count(source) == 1 => {
                    self.entries.swap_remove(at);
                    Found::Unknown
                }
                _ => Found::Left(Outcome::WaitingReadback),
            },
            Stage::Building(made) => match made.get().cloned() {
                Some(Ok(bound)) => {
                    entry.stage = Stage::Ready(bound.clone());
                    Found::Ready(bound)
                }
                Some(Err(why)) => {
                    entry.stage = Stage::Refused(why);
                    Found::Left(why)
                }
                None => Found::Left(Outcome::WaitingPlan),
            },
        }
    }

    fn add(&mut self, key: Key, stage: Stage) {
        if let Some(held) = self.entries.iter().position(|entry| entry.key == key) {
            self.entries.swap_remove(held);
        } else if self.entries.len() == MODELS
            && let Some(oldest) = (0..MODELS).min_by_key(|&at| self.entries[at].used)
        {
            self.entries.swap_remove(oldest);
        }
        self.clock += 1;
        self.entries.push(Entry { key, used: self.clock, stage });
    }

    fn copy_failed(&mut self, key: Key, why: Outcome) {
        let retried = self.entries.iter().any(|entry| entry.key == key && matches!(entry.stage, Stage::CopyFailed { .. }));
        self.add(key, if retried { Stage::Refused(why) } else { Stage::CopyFailed { why, asked: 0 } });
    }

    fn keep_live(&mut self, frame: u64, asset: impl Fn(u32) -> u64) {
        let unwatched = frame.saturating_sub(self.swept) > UNSWEPT_MOST;
        self.swept = frame;
        self.entries.retain(|entry| !unwatched && entry.key.slots.iter().all(|slot| asset(slot.index) == slot.asset));
    }
}

/// Advances the monotonic frame counter from [`Recorder`] / `Renderer::frame`.
pub(crate) fn note_frame(frame: u64) {
    FRAME.store(frame, Ordering::Relaxed);
    drain_retired(frame);
}

pub fn find(key: &Key) -> Found {
    let now = FRAME.load(Ordering::Relaxed);
    KNOWN.try_lock().map_or(Found::Left(Outcome::ModelLockContended), |mut known| known.find(key, now))
}

/// Forgets every model whose weight slots no longer hold the assets it was read from.
pub fn keep_live(asset: impl Fn(u32) -> u64) -> bool {
    let now = FRAME.load(Ordering::Relaxed);
    KNOWN.try_lock().map(|mut known| known.keep_live(now, asset)).is_ok()
}

fn make_buffer(device: &ID3D12Device, heap: D3D12_HEAP_TYPE, bytes: u64, flags: D3D12_RESOURCE_FLAGS) -> Result<ID3D12Resource, windows::core::Error> {
    let aligned = bytes.max(256).next_multiple_of(256);
    let props = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC1 {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: aligned,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    };
    let device10: ID3D12Device10 = device.cast()?;
    let mut out: Option<ID3D12Resource> = None;
    // SAFETY: committed buffer resource with Enhanced Barriers (`D3D12_BARRIER_LAYOUT_UNDEFINED` required for buffers).
    unsafe {
        device10.CreateCommittedResource3(&props, D3D12_HEAP_FLAG_NONE, &desc, D3D12_BARRIER_LAYOUT_UNDEFINED, None, None, None, &mut out)?;
    }
    Ok(out.expect("committed buffer created"))
}

fn build(source: Arc<Source>) -> Arc<Made> {
    let made = Arc::new(OnceLock::new());
    let into = made.clone();
    std::thread::spawn(move || {
        let built = bound(&source).map(Arc::new);
        tracing::info!(refused = ?built.as_ref().err(), "character graph: model bound");
        let _ = into.set(built);
    });
    made
}

fn bound(source: &Source) -> Result<Bound, Outcome> {
    let reading = source.reading.get().ok_or(Outcome::ReadbackMapFailed)?;
    let device = &reading.device;
    pipelines(device).ok_or(Outcome::PipelineCreateFailed)?;
    trunk_buffer(device).ok_or(Outcome::GpuBufferAllocFailed)?;
    let model = &source.model;
    let split = Tables::of(&source.network, model).ok_or(Outcome::PlanValidationFailed)?;
    let tables = read_back(&reading.buffer, split.bytes()).ok_or(Outcome::ReadbackMapFailed)?;
    let plan = planned(source, &split, &tables).ok_or(Outcome::PlanValidationFailed)?;
    let bytes = plan.bytes.len() as u64;
    let upload = make_buffer(device, D3D12_HEAP_TYPE_UPLOAD, bytes, D3D12_RESOURCE_FLAG_NONE).map_err(|_| Outcome::GpuBufferAllocFailed)?;
    let mut mapped = std::ptr::null_mut();
    // SAFETY: CPU write into our own committed upload buffer before unmapping.
    unsafe {
        upload.Map(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }), Some(&mut mapped)).map_err(|_| Outcome::GpuBufferAllocFailed)?;
        if mapped.is_null() {
            upload.Unmap(0, None);
            return Err(Outcome::GpuBufferAllocFailed);
        }
        std::ptr::copy_nonoverlapping(plan.bytes.as_ptr(), mapped.cast::<u8>(), plan.bytes.len());
        upload.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: plan.bytes.len() }));
    }
    let held = make_buffer(device, D3D12_HEAP_TYPE_DEFAULT, bytes, D3D12_RESOURCE_FLAG_NONE).map_err(|_| Outcome::GpuBufferAllocFailed)?;
    // SAFETY: querying live committed buffers' GPU VAs.
    let (plan_va, upload_va) = unsafe { (held.GetGPUVirtualAddress(), upload.GetGPUVirtualAddress()) };
    Ok(Bound {
        plan: held,
        upload,
        plan_va,
        upload_va,
        bytes,
        copy_recorded: AtomicBool::new(false),
        copy_gate: OnceLock::new(),
        plan_promoted: AtomicBool::new(false),
        lists: reading.gate.lists.clone(),
        weights: model.key.weights,
        inputs: model.inputs,
        outputs: model.outputs,
    })
}

fn planned(source: &Source, split: &Tables, bytes: &[u8]) -> Option<plan::Plan> {
    let (model, network) = (&source.model, &source.network);
    let (table, rest) = bytes.split_at(split.table);
    let table: Vec<u16> = table.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
    let header = plan::feature_table(&model.features)?;
    let features = plan::Features::read(&table, header, network.small as usize)?;
    let picks = |at: u32| rest.get(at as usize..);
    let plan = plan::plan(network, &features, picks(network.input_ids)?, picks(network.output_ids)?)?;
    tracing::info!(cells = plan.cells, trunk = plan.trunk_halves, outputs = plan.outputs, "character graph: plan made");
    let agreed = features.inputs == model.inputs && plan.outputs == model.outputs;
    (agreed && u64::from(plan.trunk_halves) * 2 <= TRUNK_STRIDE).then_some(plan)
}

struct Tables {
    table: usize,
    picks: usize,
}

impl Tables {
    fn of(network: &plan::Network, model: &Model) -> Option<Self> {
        let end = |at: u32, count: u32| at as usize + count as usize * 4;
        let picks = end(network.input_ids, network.gathered).max(end(network.output_ids, network.outputs));
        let table = usize::try_from(model.key.table.bytes).ok()?;
        (table <= 1 << 16 && table.is_multiple_of(4) && picks <= 1 << 20).then_some(Self { table, picks })
    }

    fn bytes(&self) -> usize {
        self.table + self.picks
    }
}

fn read_back(buffer: &ID3D12Resource, bytes: usize) -> Option<Vec<u8>> {
    let mut from = std::ptr::null_mut();
    // SAFETY: mapping our own committed readback buffer after GPU completion.
    unsafe {
        buffer.Map(0, Some(&D3D12_RANGE { Begin: 0, End: bytes }), Some(&mut from)).ok()?;
        let held = (!from.is_null()).then(|| std::slice::from_raw_parts(from.cast::<u8>(), bytes).to_vec());
        buffer.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        held
    }
}

struct Pipelines {
    root: ID3D12RootSignature,
    trunk: ID3D12PipelineState,
    wide: ID3D12PipelineState,
}
// SAFETY: D3D12 immutable root signatures and pipeline states are free-threaded.
unsafe impl Send for Pipelines {}
unsafe impl Sync for Pipelines {}

impl Pipelines {
    fn new(device: &ID3D12Device) -> windows::core::Result<Self> {
        // SAFETY: `TRUNK_CODE` carries an embedded DXIL root signature (`CBV(b0), SRV(t0..t2), UAV(u0..u1)`).
        let root: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, TRUNK_CODE)? };
        let pipeline = |code: &'static [u8]| {
            let mut description = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: ManuallyDrop::new(Some(root.clone())),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            };
            // SAFETY: valid DXIL bytecode and matching root signature.
            let made = unsafe { device.CreateComputePipelineState(&description) };
            // SAFETY: balanced manual drop of the cloned COM reference.
            unsafe { ManuallyDrop::drop(&mut description.pRootSignature) };
            made
        };
        let (trunk, wide) = (pipeline(TRUNK_CODE)?, pipeline(WIDE_CODE)?);
        Ok(Self { root, trunk, wide })
    }
}

fn pipelines(device: &ID3D12Device) -> Option<&'static Pipelines> {
    static PIPELINES: OnceLock<Option<Pipelines>> = OnceLock::new();
    PIPELINES
        .get_or_init(|| {
            Pipelines::new(device)
                .inspect_err(|error| tracing::warn!(%error, "character graph: no pipelines"))
                .ok()
        })
        .as_ref()
}

struct Trunk {
    _buffer: ID3D12Resource,
    address: u64,
}
// SAFETY: D3D12 committed buffer is free-threaded.
unsafe impl Send for Trunk {}
unsafe impl Sync for Trunk {}

fn trunk_buffer(device: &ID3D12Device) -> Option<&'static Trunk> {
    static TRUNK: OnceLock<Option<Trunk>> = OnceLock::new();
    TRUNK
        .get_or_init(|| {
            let buffer = make_buffer(device, D3D12_HEAP_TYPE_DEFAULT, TRUNK_STRIDE * JOBS as u64, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
                .inspect_err(|error| tracing::warn!(%error, "character graph: no trunk buffer"))
                .ok()?;
            // SAFETY: querying live committed UAV buffer GPU VA.
            let address = unsafe { buffer.GetGPUVirtualAddress() };
            Some(Trunk { _buffer: buffer, address })
        })
        .as_ref()
}

#[inline]
fn global_barrier(
    list: &ID3D12GraphicsCommandList7,
    sync_before: D3D12_BARRIER_SYNC,
    sync_after: D3D12_BARRIER_SYNC,
    access_before: D3D12_BARRIER_ACCESS,
    access_after: D3D12_BARRIER_ACCESS,
) {
    let b = D3D12_GLOBAL_BARRIER {
        SyncBefore: sync_before,
        SyncAfter: sync_after,
        AccessBefore: access_before,
        AccessAfter: access_after,
    };
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &b },
    };
    // SAFETY: valid Enhanced Barrier global group on an open graphics command list.
    unsafe { list.Barrier(&[group]) };
}

/// Returns `true` when `token` resolves to an open Direct-queue graphics recorder context.
pub fn takes(token: usize) -> bool {
    hooks::is_direct_token(token)
}

/// Queues the first-sight GPU readback of a newly seen model's feature & scatter tables on `token`.
pub fn bind(token: usize, model: Model) -> Outcome {
    let Ok(mut known) = KNOWN.try_lock() else {
        return Outcome::ModelLockContended;
    };
    let key = model.key;
    let Some(network) = plan::recognise(&model.program, model.scratch_halves, key.weights.bytes) else {
        tracing::info!(bytes = model.program.len(), "character graph: another program, left to the title");
        known.add(key, Stage::Refused(Outcome::UnrecognisedProgram));
        return Outcome::UnrecognisedProgram;
    };
    let Some(split) = Tables::of(&network, &model) else {
        known.copy_failed(key, Outcome::PlanValidationFailed);
        return Outcome::PlanValidationFailed;
    };
    let table = key.table;
    let weights = Range { address: key.weights.address, bytes: split.picks as u64 };
    let copied = hooks::recording_direct(token, |recorder| recorder.char_graph_copy_tables(table, weights, split.bytes() as u64))
        .unwrap_or(Err(Outcome::FirstSightListClosed));
    match copied {
        Ok(reading) => {
            let source = Arc::new(Source { model, network, reading: OnceLock::new() });
            let _ = source.reading.set(reading);
            known.add(key, Stage::Reading(source));
            Outcome::FirstSightQueued
        }
        Err(why) => {
            tracing::warn!(?why, "character graph: a model's tables were not copied");
            known.copy_failed(key, why);
            why
        }
    }
}

/// Records all ready character jobs directly onto the Direct command list identified by `token`.
pub fn record_on(token: usize, jobs: &[Job]) -> Outcome {
    if jobs.is_empty() {
        return Outcome::ListClosed;
    }
    hooks::recording_direct(token, |recorder| recorder.record_char_graph(jobs)).unwrap_or(Outcome::NoDirectList)
}

impl Recorder {
    /// Copies `(table, weights)` from `Space` into a committed readback buffer on the open Direct list.
    fn char_graph_copy_tables(&mut self, table: Range, weights: Range, total_bytes: u64) -> Result<Reading, Outcome> {
        if self.compute_queue || !unsafe { self.begin() } {
            return Err(Outcome::FirstSightListClosed);
        }
        self.flush_mesh_batch();
        // SAFETY: open Direct graphics context on this recording thread.
        unsafe { self.barriers() };
        let r = self.shared();
        let norm_table = r.space.title_address(table.address);
        let norm_weights = r.space.title_address(weights.address);
        self.reach("char graph table", norm_table, table.bytes);
        self.reach("char graph weights", norm_weights, weights.bytes);
        if r.space.run(norm_table, table.bytes) < table.bytes
            || r.space.run(norm_weights, weights.bytes) < weights.bytes
        {
            return Err(Outcome::FirstSightShadowMissing);
        }
        let Some((table_buf, table_off, table_room, table_va, table_backed)) =
            r.space.buffer_place(norm_table, table.bytes)
        else {
            return Err(Outcome::FirstSightShadowMissing);
        };
        let Some((weights_buf, weights_off, weights_room, weights_va, weights_backed)) =
            r.space.buffer_place(norm_weights, weights.bytes)
        else {
            return Err(Outcome::FirstSightShadowMissing);
        };
        if !table_backed
            || !weights_backed
            || table_room < table.bytes
            || weights_room < weights.bytes
            || table_va == 0
            || weights_va == 0
        {
            return Err(Outcome::FirstSightShadowMissing);
        }
        let rb = make_buffer(&r.device, D3D12_HEAP_TYPE_READBACK, total_bytes, D3D12_RESOURCE_FLAG_NONE)
            .map_err(|_| Outcome::FirstSightNoReadback)?;
        // Stamp GPU submission epoch on both source ranges so direct ReBAR `O_LOCK(MODE_WRITE)`
        // cannot overwrite them in place while `CopyBufferRegion` is in flight on the GPU.
        r.space.note_gpu_read(norm_table, table.bytes);
        r.space.note_gpu_read(norm_weights, weights.bytes);
        if let Some(touch) = self.touch() {
            touch.bytes(table_va, table.bytes, false);
            touch.bytes(weights_va, weights.bytes, false);
        }
        let list = self.list();
        self.tracker.emit(&list);
        global_barrier(&list, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_ACCESS_COMMON);
        // SAFETY: source spans validated contiguous inside `Space`; destination committed readback buffer sized `>= total_bytes`.
        unsafe {
            list.CopyBufferRegion(&rb, 0, table_buf, table_off, table.bytes);
            list.CopyBufferRegion(&rb, table.bytes, weights_buf, weights_off, weights.bytes);
        }
        self.tracker.memory_copy();
        self.worked = true;
        let now = r.space.frames();
        let queued_at = Instant::now();
        note_frame(now);
        Ok(Reading {
            gate: CompletionGate::live(now, queued_at, r.lists.clone()),
            device: r.device.clone(),
            buffer: rb,
        })
    }

    /// Validates all buffers atomically and records the fused 2-pass (`char_trunk` + `char_wide`) character network.
    pub(crate) fn record_char_graph(&mut self, jobs: &[Job]) -> Outcome {
        if jobs.is_empty() || jobs.len() > JOBS {
            return Outcome::TooManyJobs;
        }
        if self.compute_queue || !unsafe { self.begin() } {
            return Outcome::ListClosed;
        }
        self.flush_mesh_batch();
        // SAFETY: open Direct graphics context on this recording thread.
        unsafe { self.barriers() };
        let r = self.shared();
        let now = r.space.frames();
        note_frame(now);
        let Some(pipes) = pipelines(&r.device) else {
            return Outcome::PipelineCreateFailed;
        };
        let Some(trunk) = trunk_buffer(&r.device) else {
            return Outcome::GpuBufferAllocFailed;
        };

        // Phase 1: atomic read-only validation of every job's weights/input/output spans before mutating state or emitting commands.
        let mut views = [[0u64; 5]; JOBS];
        let mut addrs = [(0u64, 0u64, 0u64); JOBS];
        let mut spans = [(0u64, 0u64, 0u64); JOBS];
        let mut outputs = [0u32; JOBS];
        let mut pending_uploads: Vec<Arc<Bound>> = Vec::new();
        for (i, job) in jobs.iter().enumerate() {
            let input_bytes = u64::from(job.model.inputs) * 2;
            let output_bytes = u64::from(job.model.outputs) * 2;
            let weights = job.model.weights;
            let w_addr = r.space.title_address(weights.address);
            let i_addr = r.space.title_address(job.input.address);
            let o_addr = r.space.title_address(job.output.address);
            if job.input.bytes < input_bytes
                || job.output.bytes < output_bytes
                || ![w_addr, i_addr, o_addr].iter().all(|a| a.is_multiple_of(4))
            {
                return Outcome::BufferTooShortOrMisaligned;
            }
            let aligned_in = input_bytes.next_multiple_of(4).min(job.input.bytes);
            self.reach("char graph weights", w_addr, weights.bytes);
            self.reach("char graph input", i_addr, aligned_in);
            self.reach("char graph output", o_addr, output_bytes);
            if r.space.run(w_addr, weights.bytes) < weights.bytes
                || r.space.run(i_addr, aligned_in) < aligned_in
                || r.space.run(o_addr, output_bytes) < output_bytes
            {
                return Outcome::ShadowLookupFailed;
            }
            let Some((_, _, w_room, w_va, w_backed)) = r.space.buffer_place(w_addr, weights.bytes) else {
                return Outcome::ShadowLookupFailed;
            };
            let Some((_, _, i_room, i_va, i_backed)) = r.space.buffer_place(i_addr, aligned_in) else {
                return Outcome::ShadowLookupFailed;
            };
            let Some((o_res, _, o_room, o_va, o_backed)) = r.space.buffer_place(o_addr, output_bytes) else {
                return Outcome::ShadowLookupFailed;
            };
            // SAFETY: querying live D3D12 resource descriptor of the backing buffer returned by `Space::buffer_place`.
            let o_uav = unsafe { o_res.GetDesc() }.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
            if !w_backed
                || !i_backed
                || !o_backed
                || w_room < weights.bytes
                || i_room < aligned_in
                || o_room < output_bytes
                || w_va == 0
                || i_va == 0
                || o_va == 0
                || !o_uav
            {
                return Outcome::ShadowLookupFailed;
            }
            // Race-free plan promotion: bind `upload_va` immediately until the one-time VRAM copy is fence-complete.
            // Never mutate `copy_recorded` here — only commit in Phase 2 once all jobs pass validation!
            let plan_va = if job.model.plan_ready(now) {
                job.model.plan_va
            } else {
                pending_uploads.push(job.model.clone());
                job.model.upload_va
            };
            views[i] = [plan_va, w_va, i_va, trunk.address + TRUNK_STRIDE * i as u64, o_va];
            addrs[i] = (w_addr, i_addr, o_addr);
            spans[i] = (weights.bytes, aligned_in, output_bytes);
            outputs[i] = job.model.outputs;
        }

        // Phase 2: stamp `Space::note_gpu_read` so direct ReBAR `O_LOCK(MODE_WRITE)` never tears in-flight
        // character buffers, declare exact touched buffer ranges for `overlap`, record one-time VRAM plan
        // copies (if any), then Pass 1 (`trunk`) -> UAV barrier -> Pass 2 (`wide`).
        for i in 0..jobs.len() {
            let (w_addr, i_addr, o_addr) = addrs[i];
            let (w_len, i_len, o_len) = spans[i];
            r.space.note_gpu_read(w_addr, w_len);
            r.space.note_gpu_read(i_addr, i_len);
            r.space.note_gpu_read(o_addr, o_len);
        }
        if let Some(touch) = self.touch() {
            for i in 0..jobs.len() {
                let [_, w_va, i_va, _, o_va] = views[i];
                let (w_len, i_len, o_len) = spans[i];
                touch.bytes(w_va, w_len, false);
                touch.bytes(i_va, i_len, false);
                touch.bytes(o_va, o_len, true);
            }
        }
        let list = self.list();
        self.tracker.emit(&list);
        for model in &pending_uploads {
            if model.copy_recorded.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                // SAFETY: one-time upload of immutable plan bytes to committed DEFAULT buffer.
                unsafe { list.CopyBufferRegion(&model.plan, 0, &model.upload, 0, model.bytes) };
                let _ = model.copy_gate.set(CompletionGate::live(now, Instant::now(), r.lists.clone()));
            }
        }
        global_barrier(
            &list,
            D3D12_BARRIER_SYNC_ALL,
            D3D12_BARRIER_SYNC_ALL,
            D3D12_BARRIER_ACCESS_COMMON,
            D3D12_BARRIER_ACCESS_COMMON,
        );

        let bind = |v: [u64; 5]| {
            // SAFETY: all 5 GPU VAs validated live and contiguous above.
            unsafe {
                list.SetComputeRootConstantBufferView(0, v[0]);
                list.SetComputeRootShaderResourceView(1, v[0]);
                list.SetComputeRootShaderResourceView(2, v[1]);
                list.SetComputeRootShaderResourceView(3, v[2]);
                list.SetComputeRootUnorderedAccessView(4, v[3]);
                list.SetComputeRootUnorderedAccessView(5, v[4]);
            }
        };

        // Pass 1: `char_trunk` (`[numthreads(256,1,1)]`, 1 group per character job).
        // SAFETY: live root signature and PSO matching `TRUNK_CODE`.
        unsafe {
            list.SetComputeRootSignature(&pipes.root);
            list.SetPipelineState(&pipes.trunk);
        }
        for &v in &views[..jobs.len()] {
            bind(v);
            // SAFETY: valid bound views for `char_trunk`.
            unsafe { list.Dispatch(1, 1, 1) };
        }

        // Single UAV->SRV/UAV barrier separating `char_trunk` and `char_wide`.
        global_barrier(
            &list,
            D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            D3D12_BARRIER_ACCESS_SHADER_RESOURCE | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        );

        // Pass 2: `char_wide` (`[numthreads(64,1,1)]` Wave64 native).
        // SAFETY: live PSO sharing `pipes.root`.
        unsafe { list.SetPipelineState(&pipes.wide) };
        for i in 0..jobs.len() {
            bind(views[i]);
            // SAFETY: valid bound views for `char_wide`.
            unsafe { list.Dispatch(outputs[i].div_ceil(WIDE_GROUP), 1, 1) };
        }

        // Publish compute writes back to subsequent engine graphics/compute passes.
        global_barrier(
            &list,
            D3D12_BARRIER_SYNC_ALL,
            D3D12_BARRIER_SYNC_ALL,
            D3D12_BARRIER_ACCESS_COMMON,
            D3D12_BARRIER_ACCESS_COMMON,
        );

        self.forget_state(1);
        self.worked = true;
        outcome::DISPATCHED.add(jobs.len() as u32);
        Outcome::Fused
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::testgpu::Gpu;

    #[test]
    fn wave13c_char_graph_pipelines_and_two_pass_dispatch_validate_on_live_gpu() {
        let Some(gpu) = Gpu::get() else { return };
        let pipes = Pipelines::new(&gpu.device).expect("char_trunk + char_wide DXIL PSOs must compile");

        // Zeroed shape buffer with passes=0, levels=0, outputs=64, part_width=8 exercises both shaders'
        // root signatures, Enhanced Barriers, and Wave64 wide output writeback safely on live RX 6950 XT!
        let plan_bytes = 4096u64;
        let plan_buf = make_buffer(&gpu.device, D3D12_HEAP_TYPE_UPLOAD, plan_bytes, D3D12_RESOURCE_FLAG_NONE).expect("plan buf");
        let mut ptr = std::ptr::null_mut();
        unsafe {
            plan_buf.Map(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }), Some(&mut ptr)).expect("map plan");
            std::ptr::write_bytes(ptr.cast::<u8>(), 0, plan_bytes as usize);
            let words = ptr.cast::<u32>();
            // passes = 0, levels = 0, outputs = 64, part_width = 8, operations_at = 2048, scatter_at = 2048
            *words.add(0) = 0;
            *words.add(1) = 0;
            *words.add(2) = 64;
            *words.add(3) = 8;
            *words.add(4) = 2048;
            *words.add(5) = 2048;
            // Fill identity scatter table (u16[64]) at byte offset 2048 so wide writes deterministically to output[0..64].
            let scatter = ptr.cast::<u8>().add(2048).cast::<u16>();
            for i in 0..64u16 {
                *scatter.add(i as usize) = i;
            }
            plan_buf.Unmap(0, None);
        }

        let weights = make_buffer(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 4096, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS).expect("weights");
        let input = make_buffer(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 1024, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS).expect("input");
        let trunk = make_buffer(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, TRUNK_STRIDE, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS).expect("trunk");
        let output = make_buffer(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 1024, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS).expect("output");

        let (p_va, w_va, i_va, t_va, o_va) = unsafe {
            (
                plan_buf.GetGPUVirtualAddress(),
                weights.GetGPUVirtualAddress(),
                input.GetGPUVirtualAddress(),
                trunk.GetGPUVirtualAddress(),
                output.GetGPUVirtualAddress(),
            )
        };

        gpu.run(|list| {
            global_barrier(
                list,
                D3D12_BARRIER_SYNC_ALL,
                D3D12_BARRIER_SYNC_ALL,
                D3D12_BARRIER_ACCESS_COMMON,
                D3D12_BARRIER_ACCESS_COMMON,
            );
            unsafe {
                list.SetComputeRootSignature(&pipes.root);
                list.SetPipelineState(&pipes.trunk);
                list.SetComputeRootConstantBufferView(0, p_va);
                list.SetComputeRootShaderResourceView(1, p_va);
                list.SetComputeRootShaderResourceView(2, w_va);
                list.SetComputeRootShaderResourceView(3, i_va);
                list.SetComputeRootUnorderedAccessView(4, t_va);
                list.SetComputeRootUnorderedAccessView(5, o_va);
                list.Dispatch(1, 1, 1);
            }
            global_barrier(
                list,
                D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                D3D12_BARRIER_ACCESS_SHADER_RESOURCE | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            );
            unsafe {
                list.SetPipelineState(&pipes.wide);
                list.SetComputeRootConstantBufferView(0, p_va);
                list.SetComputeRootShaderResourceView(1, p_va);
                list.SetComputeRootShaderResourceView(2, w_va);
                list.SetComputeRootShaderResourceView(3, i_va);
                list.SetComputeRootUnorderedAccessView(4, t_va);
                list.SetComputeRootUnorderedAccessView(5, o_va);
                list.Dispatch(64u32.div_ceil(WIDE_GROUP), 1, 1);
            }
            global_barrier(
                list,
                D3D12_BARRIER_SYNC_ALL,
                D3D12_BARRIER_SYNC_ALL,
                D3D12_BARRIER_ACCESS_COMMON,
                D3D12_BARRIER_ACCESS_COMMON,
            );
            let pre_close = gpu.complaints();
            assert!(pre_close.is_empty(), "D3D12 debug complaints before Close: {}", pre_close.join(" | "));
        });

        let said = gpu.complaints();
        assert!(said.is_empty(), "D3D12 debug complaints in char_graph 2-pass dispatch: {}", said.join(" | "));
    }

    /// Serializes tests that assert on the process-global `FRAME` / `RETIRED` queue so plain parallel `cargo test` passes.
    static RETIRED_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn clear_retired(base_frame: u64) {
        note_frame(base_frame.saturating_add(READBACK_FRAMES + 10));
        assert!(RETIRED.lock().unwrap_or_else(|e| e.into_inner()).is_empty(), "RETIRED must drain cleanly");
    }

    #[test]
    fn wave13_2_reading_drop_retires_readback_buffer_until_gpu_complete() {
        let Some(gpu) = Gpu::get() else { return };
        let _guard = RETIRED_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let base = FRAME.load(Ordering::Relaxed).max(1000) + 100;
        clear_retired(base);
        let queued = base + 50;
        note_frame(queued);

        let rb = make_buffer(&gpu.device, D3D12_HEAP_TYPE_READBACK, 4096, D3D12_RESOURCE_FLAG_NONE).expect("readback buf");
        let reading = Reading {
            gate: CompletionGate { queued_frame: queued, queued_at: Instant::now(), lists: None },
            device: gpu.device.clone(),
            buffer: rb,
        };
        let source = Arc::new(Source {
            model: Model {
                key: Key {
                    identity: 1,
                    slots: [Slot { index: 0, asset: 10 }, Slot { index: 1, asset: 20 }],
                    weights: Range::default(),
                    table: Range::default(),
                },
                features: Vec::new(),
                program: Vec::new(),
                scratch_halves: 0,
                inputs: 0,
                outputs: 0,
            },
            network: plan::Network {
                small: 0,
                gathered: 0,
                outputs: 0,
                input_ids: 0,
                output_ids: 0,
                products: Vec::new(),
            },
            reading: OnceLock::new(),
        });
        assert!(source.reading.set(reading).is_ok());

        let mut models = Models::new();
        models.swept = queued;
        models.add(source.model.key, Stage::Reading(source));
        // Simulate weight-slot change on the very next frame while GPU CopyBufferRegion into `rb` is still in flight.
        models.keep_live(queued + 1, |_| 999);
        assert!(models.entries.is_empty(), "evicted during Stage::Reading");

        // Bug D1 regression: `rb` MUST stay alive inside `RETIRED` until `queued + READBACK_FRAMES`!
        assert_eq!(RETIRED.lock().unwrap_or_else(|e| e.into_inner()).len(), 1, "Reading::drop must retire readback buffer");
        note_frame(queued + READBACK_FRAMES - 1);
        assert_eq!(RETIRED.lock().unwrap_or_else(|e| e.into_inner()).len(), 1, "readback buffer must not drain early");
        note_frame(queued + READBACK_FRAMES);
        assert!(RETIRED.lock().unwrap_or_else(|e| e.into_inner()).is_empty(), "readback buffer must drain once GPU-complete");
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    #[test]
    fn wave13_2_bound_drop_before_copy_never_stalls_retired_queue() {
        let Some(gpu) = Gpu::get() else { return };
        let _guard = RETIRED_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let base = FRAME.load(Ordering::Relaxed).max(2000) + 100;
        clear_retired(base);
        let now = base + 50;
        note_frame(now);

        let upload = make_buffer(&gpu.device, D3D12_HEAP_TYPE_UPLOAD, 4096, D3D12_RESOURCE_FLAG_NONE).expect("upload");
        let plan = make_buffer(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 4096, D3D12_RESOURCE_FLAG_NONE).expect("plan");
        // SAFETY: querying live buffers' GPU VAs.
        let (plan_va, upload_va) = unsafe { (plan.GetGPUVirtualAddress(), upload.GetGPUVirtualAddress()) };
        let bound = Bound {
            plan,
            upload,
            plan_va,
            upload_va,
            bytes: 4096,
            copy_recorded: AtomicBool::new(false),
            copy_gate: OnceLock::new(),
            plan_promoted: AtomicBool::new(false),
            lists: None,
            weights: Range::default(),
            inputs: 16,
            outputs: 64,
        };
        // Uncopied bound must NEVER report `plan_ready` (Bug D2 guard).
        assert!(!bound.plan_ready(now));
        assert!(!bound.plan_ready(now + 1000));

        // Drop before first dispatch (Bug D4 guard): must retire at `now`, never `u64::MAX`!
        drop(bound);
        assert_eq!(RETIRED.lock().unwrap_or_else(|e| e.into_inner()).len(), 2);
        note_frame(now + READBACK_FRAMES - 1);
        assert_eq!(RETIRED.lock().unwrap_or_else(|e| e.into_inner()).len(), 2);
        note_frame(now + READBACK_FRAMES);
        assert!(RETIRED.lock().unwrap_or_else(|e| e.into_inner()).is_empty(), "uncopied Bound::drop must never lock up RETIRED");
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    #[test]
    fn wave13_2_plan_upload_copy_and_promotion_validate_on_live_gpu() {
        let Some(gpu) = Gpu::get() else { return };
        let _guard = RETIRED_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let pipes = Pipelines::new(&gpu.device).expect("char_trunk + char_wide DXIL PSOs");
        let plan_bytes = 4096u64;
        let upload = make_buffer(&gpu.device, D3D12_HEAP_TYPE_UPLOAD, plan_bytes, D3D12_RESOURCE_FLAG_NONE).expect("upload");
        let plan = make_buffer(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, plan_bytes, D3D12_RESOURCE_FLAG_NONE).expect("plan");
        let mut ptr = std::ptr::null_mut();
        // SAFETY: mapping our own upload buffer to populate a minimal valid plan header + scatter table.
        unsafe {
            upload.Map(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }), Some(&mut ptr)).expect("map upload");
            std::ptr::write_bytes(ptr.cast::<u8>(), 0, plan_bytes as usize);
            let words = ptr.cast::<u32>();
            *words.add(2) = 64;
            *words.add(3) = 8;
            *words.add(4) = 2048;
            *words.add(5) = 2048;
            let scatter = ptr.cast::<u8>().add(2048).cast::<u16>();
            for i in 0..64u16 {
                *scatter.add(i as usize) = i;
            }
            upload.Unmap(0, None);
        }
        // SAFETY: querying live buffers' GPU VAs.
        let (plan_va, upload_va) = unsafe { (plan.GetGPUVirtualAddress(), upload.GetGPUVirtualAddress()) };
        let bound = Bound {
            plan,
            upload,
            plan_va,
            upload_va,
            bytes: plan_bytes,
            copy_recorded: AtomicBool::new(false),
            copy_gate: OnceLock::new(),
            plan_promoted: AtomicBool::new(false),
            lists: None,
            weights: Range::default(),
            inputs: 16,
            outputs: 64,
        };
        let weights = make_buffer(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 4096, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS).expect("weights");
        let input = make_buffer(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 1024, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS).expect("input");
        let trunk = make_buffer(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, TRUNK_STRIDE, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS).expect("trunk");
        let output = make_buffer(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 1024, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS).expect("output");
        // SAFETY: querying live buffers' GPU VAs.
        let (w_va, i_va, t_va, o_va) = unsafe {
            (weights.GetGPUVirtualAddress(), input.GetGPUVirtualAddress(), trunk.GetGPUVirtualAddress(), output.GetGPUVirtualAddress())
        };

        // Frame F: record one-time `CopyBufferRegion(&plan, 0, &upload, 0, bytes)` + dispatch reading `upload_va`.
        let frame0 = FRAME.load(Ordering::Relaxed).max(3000) + 100;
        assert!(!bound.plan_ready(frame0));
        gpu.run(|list| {
            assert!(bound.copy_recorded.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok());
            unsafe {
                list.CopyBufferRegion(&bound.plan, 0, &bound.upload, 0, bound.bytes);
            }
            let _ = bound.copy_gate.set(CompletionGate { queued_frame: frame0, queued_at: Instant::now(), lists: None });
            global_barrier(list, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_ACCESS_COMMON);
            unsafe {
                list.SetComputeRootSignature(&pipes.root);
                list.SetPipelineState(&pipes.trunk);
                list.SetComputeRootConstantBufferView(0, bound.upload_va);
                list.SetComputeRootShaderResourceView(1, bound.upload_va);
                list.SetComputeRootShaderResourceView(2, w_va);
                list.SetComputeRootShaderResourceView(3, i_va);
                list.SetComputeRootUnorderedAccessView(4, t_va);
                list.SetComputeRootUnorderedAccessView(5, o_va);
                list.Dispatch(1, 1, 1);
            }
            global_barrier(
                list,
                D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                D3D12_BARRIER_ACCESS_SHADER_RESOURCE | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            );
            unsafe {
                list.SetPipelineState(&pipes.wide);
                list.Dispatch(1, 1, 1);
            }
            global_barrier(list, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_ACCESS_COMMON);
        });
        assert!(!bound.plan_ready(frame0 + READBACK_FRAMES - 1));
        assert!(bound.plan_ready(frame0 + READBACK_FRAMES));

        // Frame F + READBACK_FRAMES: promote to VRAM `plan_va` and verify clean 2-pass execution on live RX 6950 XT!
        gpu.run(|list| {
            global_barrier(list, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_ACCESS_COMMON);
            unsafe {
                list.SetComputeRootSignature(&pipes.root);
                list.SetPipelineState(&pipes.trunk);
                list.SetComputeRootConstantBufferView(0, bound.plan_va);
                list.SetComputeRootShaderResourceView(1, bound.plan_va);
                list.SetComputeRootShaderResourceView(2, w_va);
                list.SetComputeRootShaderResourceView(3, i_va);
                list.SetComputeRootUnorderedAccessView(4, t_va);
                list.SetComputeRootUnorderedAccessView(5, o_va);
                list.Dispatch(1, 1, 1);
            }
            global_barrier(
                list,
                D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                D3D12_BARRIER_ACCESS_SHADER_RESOURCE | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            );
            unsafe {
                list.SetPipelineState(&pipes.wide);
                list.Dispatch(1, 1, 1);
            }
            global_barrier(list, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_ACCESS_COMMON);
        });
        drop(bound);
        clear_retired(frame0 + READBACK_FRAMES);
        let said = gpu.complaints();
        assert!(said.is_empty(), "D3D12 debug complaints in plan upload+promotion: {}", said.join(" | "));
    }

    struct FenceMockLists(AtomicBool);

    impl Lists for FenceMockLists {
        fn open(&self, _compute: bool) -> Result<super::super::recorder::Open, String> {
            Err("mock".into())
        }
        fn send(&self, _open: super::super::recorder::Open, _token: usize) {}
        fn waste(&self, _open: super::super::recorder::Open) {}
        fn still(&self, _f: &mut dyn FnMut()) -> Result<(), [usize; 2]> {
            Ok(())
        }
        fn through(&self, _when: Instant) -> bool {
            self.0.load(Ordering::Acquire)
        }
    }

    #[test]
    fn wave24d_models_cache_holds_128_and_completion_gate_enforces_real_gpu_fence() {
        assert_eq!(MODELS, 128);
        let mut models = Models::new();
        for i in 0..MODELS as u64 {
            let key = Key { identity: i + 1, ..Key::default() };
            models.add(key, Stage::Refused(Outcome::UnrecognisedProgram));
        }
        assert_eq!(models.entries.len(), 128, "all 128 models must remain resident without LRU thrashing");
        // Touch entry 0 so entry 1 becomes oldest LRU victim.
        let k0 = Key { identity: 1, ..Key::default() };
        assert!(matches!(models.find(&k0, 10), Found::Left(Outcome::UnrecognisedProgram)));
        let k129 = Key { identity: 129, ..Key::default() };
        models.add(k129, Stage::Refused(Outcome::UnrecognisedProgram));
        assert_eq!(models.entries.len(), 128);
        assert!(matches!(models.find(&k0, 11), Found::Left(Outcome::UnrecognisedProgram)), "MRU entry must survive");
        let k1 = Key { identity: 2, ..Key::default() };
        assert!(matches!(models.find(&k1, 11), Found::Unknown), "LRU victim must be evicted on 129th insert");

        // Real GPU-fence gate: even 100 frames later, gate MUST stay closed until `Lists::through` reports GPU completion!
        let mock = Arc::new(FenceMockLists(AtomicBool::new(false)));
        let gate = CompletionGate::live(10, Instant::now(), mock.clone());
        assert!(!gate.is_complete(10));
        assert!(!gate.is_complete(10 + READBACK_FRAMES));
        assert!(!gate.is_complete(10 + 100), "must never complete before hardware GPU fence lands");
        mock.0.store(true, Ordering::Release);
        assert!(!gate.is_complete(10), "conservative frame floor still holds on same frame");
        assert!(!gate.is_complete(10 + MIN_FENCE_FRAMES - 1), "conservative triple-buffer frame floor still holds");
        assert!(gate.is_complete(10 + MIN_FENCE_FRAMES), "completes cleanly once GPU fence lands + frame floor advances");
    }
}
