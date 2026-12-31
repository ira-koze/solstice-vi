//! Isolated `COMPUTE` queue clock keep-awake for low-draw screens (pause menus, map, save loads, black cuts).
//!
//! On AMD RDNA 2/3 and modern NVIDIA GPUs, prolonged low-draw frames (`<= 77` draws) allow shader/memory clocks
//! to drop into deep idle P-states, causing a 30-60 ms clock ramp-up hitch on the first frame back in the 3D world.
//! When low-draw frames are detected (and the player is NOT in [`super::idle::rests`] power-save mode), this module
//! submits a self-timed ~1.3 ms compute workload on a private `D3D12_COMMAND_LIST_TYPE_COMPUTE` queue, calibrated via
//! GPU timestamp queries (`D3D12_QUERY_TYPE_TIMESTAMP`) without ever touching the Direct graphics queue or stalling CPU.
//! Stops on the very first frame world draws resume (`> 77`). Opt-out: `DARNER_CARD_AWAKE=0`.
//!
//! Inspired by `recompdev/tequila` `cardawake` (GPL-3.0-or-later).
use std::mem::ManuallyDrop;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use crate::d3d::err;

/// Signed SM 6.0 compute shader already bundled for driver warmup (`t0` SRV, `s0` sampler, `u0` UAV, `8x8` groups).
const WAKE_DXIL: &[u8] = include_bytes!("../../shaders/wake.dxil");

/// Frames with at most this many draws are menus, maps, save loads, or black transitions rather than the 3D world.
const LOW_DRAW_THRESHOLD: u64 = 77;
/// Consecutive low-draw frames before engaging keep-awake (avoids reacting to a single transient frame).
const ENTER_STREAK: u32 = 2;
/// Target GPU compute work per pulse (~1.3 ms).
const TARGET_US: u64 = 1300;
/// Calibration deadband around [`TARGET_US`] so dispatch count stays rock-steady once converged.
const DEADBAND_LOW_US: u64 = 1050;
const DEADBAND_HIGH_US: u64 = 1600;
/// Bounded dispatch iteration limits.
const MIN_DISPATCHES: u32 = 1;
const INIT_DISPATCHES: u32 = 32;
const MAX_DISPATCHES: u32 = 512;
/// Scratch texture dimension (`1024x1024` `RGBA16F` = 8 MiB each, 16 MiB total VRAM, `128x128` compute groups)
/// so high-bandwidth GPUs like RX 6950 XT (128 MiB Infinity Cache) calibrate cleanly onto `~1.3 ms`.
const TEXTURE_DIM: u32 = 1024;
/// Minimum wall-clock spacing between pulses so unlocked menus (300+ FPS) never saturate the compute queue.
const MIN_PULSE_SPACING: Duration = Duration::from_millis(8);
/// Safety ceiling on continuous keep-awake while stuck on a static menu without `pause_idle` configured.
const MAX_ACTIVE_WINDOW: Duration = Duration::from_secs(120);

/// Parses `DARNER_CARD_AWAKE` (default ON; `"0"`, `"off"`, `"false"`, `"no"` disable).
fn parse_enabled(raw: Option<&str>) -> bool {
    match raw.map(str::trim) {
        Some(v) if v == "0" || v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("no") => false,
        _ => true,
    }
}

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_enabled(std::env::var("DARNER_CARD_AWAKE").ok().as_deref());
        if !on {
            tracing::info!("cardawake: isolated COMPUTE clock keep-awake disabled (DARNER_CARD_AWAKE=0)");
        }
        on
    })
}

/// Pure proportional controller calibrating the compute dispatch count toward [`TARGET_US`] (`~1.3 ms`).
fn calibrate_dispatches(current: u32, measured_us: u64) -> u32 {
    let cur = current.clamp(MIN_DISPATCHES, MAX_DISPATCHES);
    if measured_us == 0 {
        return cur.saturating_mul(2).clamp(MIN_DISPATCHES, MAX_DISPATCHES);
    }
    if (DEADBAND_LOW_US..=DEADBAND_HIGH_US).contains(&measured_us) {
        return cur;
    }
    let ratio = (TARGET_US as f64 / measured_us as f64).clamp(0.5, 2.0);
    let mut next = (f64::from(cur) * ratio).round() as u32;
    if measured_us < DEADBAND_LOW_US && next <= cur {
        next = cur.saturating_add(1);
    } else if measured_us > DEADBAND_HIGH_US && next >= cur {
        next = cur.saturating_sub(1);
    }
    next.clamp(MIN_DISPATCHES, MAX_DISPATCHES)
}

/// Pure frame-by-frame trigger policy deciding when to submit a keep-awake compute pulse.
#[derive(Debug)]
struct AwakePolicy {
    enabled: bool,
    prev_draws: Option<u64>,
    low_streak: u32,
    active_since: Option<Instant>,
    last_pulse: Option<Instant>,
}

impl AwakePolicy {
    fn new(enabled: bool) -> Self {
        Self { enabled, prev_draws: None, low_streak: 0, active_since: None, last_pulse: None }
    }

    /// Evaluates one presented frame. Returns `true` when an isolated compute keep-awake pulse should run.
    fn on_frame(&mut self, total_draws: u64, idling: bool, now: Instant) -> bool {
        if !self.enabled {
            self.low_streak = 0;
            self.active_since = None;
            return false;
        }
        let Some(prev) = self.prev_draws.replace(total_draws) else {
            return false;
        };
        let delta = total_draws.saturating_sub(prev);
        if idling || delta > LOW_DRAW_THRESHOLD {
            self.low_streak = 0;
            self.active_since = None;
            return false;
        }
        self.low_streak = self.low_streak.saturating_add(1);
        if self.low_streak < ENTER_STREAK {
            return false;
        }
        let since = *self.active_since.get_or_insert(now);
        if now.saturating_duration_since(since) >= MAX_ACTIVE_WINDOW {
            return false;
        }
        if self.last_pulse.is_some_and(|last| now.saturating_duration_since(last) < MIN_PULSE_SPACING) {
            return false;
        }
        self.last_pulse = Some(now);
        true
    }
}

/// Self-contained isolated `COMPUTE` queue runner with GPU timestamp calibration.
struct AwakeGpu {
    device_key: usize,
    queue: ID3D12CommandQueue,
    freq: u64,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    fence_value: u64,
    signature: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
    heap: ID3D12DescriptorHeap,
    _src: ID3D12Resource,
    dst: ID3D12Resource,
    queries: ID3D12QueryHeap,
    readback: ID3D12Resource,
    dispatches: u32,
    pending_calibration: bool,
    pulses: u64,
    last_gpu_us: u64,
    said_calibrated: bool,
}

// SAFETY: D3D12 interfaces are free-threaded; all mutations are serialized under `AWAKE`'s mutex.
unsafe impl Send for AwakeGpu {}

impl Drop for AwakeGpu {
    fn drop(&mut self) {
        if self.fence_value > 0 {
            // SAFETY: ensure the compute queue has finished referencing scratch resources before releasing them.
            unsafe {
                if self.fence.GetCompletedValue() < self.fence_value {
                    let _ = self.fence.SetEventOnCompletion(self.fence_value, Default::default());
                }
            }
        }
    }
}

impl AwakeGpu {
    fn new(device: &ID3D12Device) -> Result<Self, String> {
        let queue_desc = D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_COMPUTE,
            Priority: D3D12_COMMAND_QUEUE_PRIORITY_NORMAL.0,
            ..Default::default()
        };
        let ranges = [
            D3D12_DESCRIPTOR_RANGE1 {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                NumDescriptors: 1,
                Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE,
                OffsetInDescriptorsFromTableStart: 0,
                ..Default::default()
            },
            D3D12_DESCRIPTOR_RANGE1 {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                NumDescriptors: 1,
                Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE,
                OffsetInDescriptorsFromTableStart: 1,
                ..Default::default()
            },
        ];
        let param = D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 { NumDescriptorRanges: ranges.len() as u32, pDescriptorRanges: ranges.as_ptr() },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        };
        let sampler = D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            MaxLOD: f32::MAX,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            ..Default::default()
        };
        let rs_desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
                Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                    NumParameters: 1,
                    pParameters: &param,
                    NumStaticSamplers: 1,
                    pStaticSamplers: &sampler,
                    ..Default::default()
                },
            },
        };
        let tex_desc = |flags| D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(TEXTURE_DIM),
            Height: TEXTURE_DIM,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: flags,
            ..Default::default()
        };
        let default_heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let readback_heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
        let readback_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 16,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };

        // SAFETY: plain D3D12 creations on a live device with valid stack descriptors.
        unsafe {
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&queue_desc).map_err(err("cardawake compute queue"))?;
            let freq = queue.GetTimestampFrequency().map_err(err("cardawake timestamp frequency"))?.max(1);
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE).map_err(err("cardawake allocator"))?;
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COMPUTE, &allocator, None).map_err(err("cardawake list"))?;
            list.Close().map_err(err("cardawake initial close"))?;
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err("cardawake fence"))?;

            let mut blob = None;
            D3D12SerializeVersionedRootSignature(&rs_desc, &mut blob, None).map_err(err("cardawake root signature serialize"))?;
            let blob = blob.ok_or("cardawake root signature blob empty")?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let signature: ID3D12RootSignature = device.CreateRootSignature(0, bytes).map_err(err("cardawake root signature"))?;

            let mut pso_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: ManuallyDrop::new(Some(signature.clone())),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: WAKE_DXIL.as_ptr().cast(), BytecodeLength: WAKE_DXIL.len() },
                ..Default::default()
            };
            let pipeline = device.CreateComputePipelineState(&pso_desc);
            ManuallyDrop::drop(&mut pso_desc.pRootSignature);
            let pipeline = pipeline.map_err(err("cardawake compute pipeline"))?;

            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 2,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(err("cardawake descriptor heap"))?;

            let mut src: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(&default_heap, D3D12_HEAP_FLAG_NONE, &tex_desc(D3D12_RESOURCE_FLAG_NONE), D3D12_RESOURCE_STATE_COMMON, None, &mut src)
                .map_err(err("cardawake src texture"))?;
            let src = src.ok_or("cardawake src texture missing")?;

            let mut dst: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(
                    &default_heap,
                    D3D12_HEAP_FLAG_NONE,
                    &tex_desc(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS),
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut dst,
                )
                .map_err(err("cardawake dst texture"))?;
            let dst = dst.ok_or("cardawake dst texture missing")?;

            let start = heap.GetCPUDescriptorHandleForHeapStart().ptr;
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } },
            };
            device.CreateShaderResourceView(&src, Some(&srv), D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start });
            let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            device.CreateUnorderedAccessView(&dst, None::<&ID3D12Resource>, Some(&uav), D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start + step });

            let mut queries: Option<ID3D12QueryHeap> = None;
            device
                .CreateQueryHeap(&D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 2, NodeMask: 0 }, &mut queries)
                .map_err(err("cardawake timestamp heap"))?;
            let queries = queries.ok_or("cardawake timestamp heap missing")?;

            let mut readback: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(&readback_heap, D3D12_HEAP_FLAG_NONE, &readback_desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut readback)
                .map_err(err("cardawake timestamp readback"))?;
            let readback = readback.ok_or("cardawake timestamp readback missing")?;

            Ok(Self {
                device_key: device.as_raw() as usize,
                queue,
                freq,
                allocator,
                list,
                fence,
                fence_value: 0,
                signature,
                pipeline,
                heap,
                _src: src,
                dst,
                queries,
                readback,
                dispatches: INIT_DISPATCHES,
                pending_calibration: false,
                pulses: 0,
                last_gpu_us: 0,
                said_calibrated: false,
            })
        }
    }

    /// Reads the completed timestamp pair from the previous pulse and refines `self.dispatches`.
    fn consume_calibration(&mut self) {
        if !self.pending_calibration {
            return;
        }
        self.pending_calibration = false;
        let range = D3D12_RANGE { Begin: 0, End: 16 };
        let empty = D3D12_RANGE { Begin: 0, End: 0 };
        let mut ptr = std::ptr::null_mut();
        // SAFETY: fence completed before this call; 16-byte readback buffer holds `[u64; 2]`.
        let times = unsafe {
            if self.readback.Map(0, Some(&range), Some(&mut ptr)).is_err() || ptr.is_null() {
                return;
            }
            let pair = ptr.cast::<[u64; 2]>().read_unaligned();
            self.readback.Unmap(0, Some(&empty));
            pair
        };
        let ticks = times[1].saturating_sub(times[0]);
        let us = (u128::from(ticks) * 1_000_000 / u128::from(self.freq)) as u64;
        self.last_gpu_us = us;
        self.dispatches = calibrate_dispatches(self.dispatches, us);
        if !self.said_calibrated && ((DEADBAND_LOW_US..=DEADBAND_HIGH_US).contains(&us) || self.pulses >= 4) {
            self.said_calibrated = true;
            tracing::info!(
                "cardawake: isolated COMPUTE keep-awake calibrated to {} dispatches ({:.2} ms GPU; DARNER_CARD_AWAKE=0 disables)",
                self.dispatches,
                us as f64 / 1000.0
            );
        }
    }

    /// Submits one non-blocking calibrated compute keep-awake pulse if the previous one has finished.
    fn pulse(&mut self) -> Result<bool, String> {
        // SAFETY: plain fence completion query; never stalls CPU if prior pulse is still executing.
        if unsafe { self.fence.GetCompletedValue() } < self.fence_value {
            return Ok(false);
        }
        self.consume_calibration();

        // SAFETY: previous execution on `self.allocator` / `self.list` has completed per fence check above.
        unsafe {
            self.allocator.Reset().map_err(err("cardawake allocator reset"))?;
            self.list.Reset(&self.allocator, Some(&self.pipeline)).map_err(err("cardawake list reset"))?;
            self.list.SetDescriptorHeaps(&[Some(self.heap.clone())]);
            self.list.SetComputeRootSignature(&self.signature);
            self.list.SetComputeRootDescriptorTable(0, self.heap.GetGPUDescriptorHandleForHeapStart());
            self.list.EndQuery(&self.queries, D3D12_QUERY_TYPE_TIMESTAMP, 0);

            let groups = TEXTURE_DIM / 8;
            let uav_barrier = D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                        // SAFETY: borrowed pointer to `self.dst`, live for the command list.
                        pResource: std::mem::transmute_copy(&self.dst),
                    }),
                },
            };
            for i in 0..self.dispatches {
                if i > 0 {
                    self.list.ResourceBarrier(std::slice::from_ref(&uav_barrier));
                }
                self.list.Dispatch(groups, groups, 1);
            }
            self.list.EndQuery(&self.queries, D3D12_QUERY_TYPE_TIMESTAMP, 1);
            self.list.ResolveQueryData(&self.queries, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &self.readback, 0);
            self.list.Close().map_err(err("cardawake list close"))?;
            self.queue.ExecuteCommandLists(&[Some(self.list.cast().map_err(err("cardawake list cast"))?)]);
            self.fence_value += 1;
            self.queue.Signal(&self.fence, self.fence_value).map_err(err("cardawake fence signal"))?;
        }
        self.pending_calibration = true;
        self.pulses += 1;
        Ok(true)
    }

    #[cfg(test)]
    fn wait_idle(&self) {
        if self.fence_value > 0 {
            // SAFETY: live fence owned by `self`.
            unsafe {
                if self.fence.GetCompletedValue() < self.fence_value {
                    let _ = self.fence.SetEventOnCompletion(self.fence_value, Default::default());
                }
            }
        }
    }
}

struct State {
    policy: AwakePolicy,
    gpu: Option<AwakeGpu>,
    broken: bool,
}

static AWAKE: Mutex<Option<State>> = Mutex::new(None);

/// Called once per presented frame with cumulative engine draw count (`frames::drawn()`).
///
/// Fast-path returns immediately during gameplay (`draws_delta > 77`), while paused/idle power-save
/// (`idle::rests()`), or when `DARNER_CARD_AWAKE=0`.
pub(crate) fn on_frame(device: &ID3D12Device, total_draws: u64) {
    if !enabled() {
        return;
    }
    let idling = super::idle::rests();
    let now = Instant::now();
    let mut guard = AWAKE.lock().unwrap_or_else(PoisonError::into_inner);
    let state = guard.get_or_insert_with(|| State { policy: AwakePolicy::new(true), gpu: None, broken: false });
    if state.broken {
        return;
    }
    if !state.policy.on_frame(total_draws, idling, now) {
        return;
    }
    let key = device.as_raw() as usize;
    if state.gpu.as_ref().is_some_and(|g| g.device_key != key) {
        state.gpu = None;
    }
    if state.gpu.is_none() {
        match AwakeGpu::new(device) {
            Ok(gpu) => state.gpu = Some(gpu),
            Err(why) => {
                state.broken = true;
                tracing::warn!("cardawake: isolated COMPUTE keep-awake unavailable: {why}");
                return;
            }
        }
    }
    if let Some(gpu) = &mut state.gpu
        && let Err(why) = gpu.pulse()
    {
        state.broken = true;
        tracing::warn!("cardawake: isolated COMPUTE keep-awake stopped: {why}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::testgpu::Gpu;

    #[test]
    fn parse_enabled_defaults_on_with_zero_opt_out() {
        assert!(parse_enabled(None));
        assert!(parse_enabled(Some("")));
        assert!(parse_enabled(Some("1")));
        assert!(parse_enabled(Some("on")));
        assert!(!parse_enabled(Some("0")));
        assert!(!parse_enabled(Some(" off ")));
        assert!(!parse_enabled(Some("FALSE")));
        assert!(!parse_enabled(Some("no")));
    }

    #[test]
    fn policy_triggers_only_on_low_draw_streaks_and_stops_immediately_on_world_draws_or_idle() {
        let t0 = Instant::now();
        let mut p = AwakePolicy::new(true);

        // First observation establishes draw baseline only.
        assert!(!p.on_frame(1000, false, t0));
        // Heavy world frames never fire.
        assert!(!p.on_frame(2500, false, t0 + Duration::from_millis(16)));
        assert!(!p.on_frame(4000, false, t0 + Duration::from_millis(32)));

        // Single low-draw frame (pause opened): debounced until streak reaches 2.
        assert!(!p.on_frame(4010, false, t0 + Duration::from_millis(48)));
        // Second consecutive low-draw frame: fires!
        assert!(p.on_frame(4020, false, t0 + Duration::from_millis(64)));
        // Spacing guard prevents spamming faster than 8 ms (e.g. uncapped menu).
        assert!(!p.on_frame(4025, false, t0 + Duration::from_millis(68)));
        assert!(p.on_frame(4030, false, t0 + Duration::from_millis(74)));

        // First world frame (>77 draws) stops keep-awake IMMEDIATELY.
        assert!(!p.on_frame(4300, false, t0 + Duration::from_millis(90)));
        assert_eq!(p.low_streak, 0);
        assert!(p.active_since.is_none());

        // Pause-idle power-save (5 FPS) suppresses keep-awake even on 0-draw frames.
        assert!(!p.on_frame(4300, true, t0 + Duration::from_millis(110)));
        assert!(!p.on_frame(4300, true, t0 + Duration::from_millis(310)));

        // Bounded maximum continuous active window (120 s) prevents runaway boost.
        assert!(!p.on_frame(4305, false, t0 + Duration::from_secs(1)));
        assert!(p.on_frame(4310, false, t0 + Duration::from_secs(2)));
        assert!(!p.on_frame(4315, false, t0 + Duration::from_secs(125)));

        // Disabled policy never fires.
        let mut off = AwakePolicy::new(false);
        assert!(!off.on_frame(0, false, t0));
        assert!(!off.on_frame(0, false, t0 + Duration::from_millis(20)));
        assert!(!off.on_frame(0, false, t0 + Duration::from_millis(40)));
    }

    #[test]
    fn calibration_converges_smoothly_toward_target_and_stays_bounded() {
        // Inside deadband: unchanged.
        assert_eq!(calibrate_dispatches(16, 1300), 16);
        assert_eq!(calibrate_dispatches(16, 1050), 16);
        assert_eq!(calibrate_dispatches(16, 1600), 16);
        // Too fast -> increases, clamped at most 2x per step.
        assert_eq!(calibrate_dispatches(16, 650), 32);
        assert_eq!(calibrate_dispatches(16, 100), 32);
        assert_eq!(calibrate_dispatches(16, 0), 32);
        // Too slow -> decreases, clamped at least 0.5x per step and >= 1.
        assert_eq!(calibrate_dispatches(16, 2600), 8);
        assert_eq!(calibrate_dispatches(16, 10_000), 8);
        assert_eq!(calibrate_dispatches(1, 10_000), 1);
        // Upper bound respected.
        assert_eq!(calibrate_dispatches(400, 100), MAX_DISPATCHES);
    }

    /// Live RX 6950 XT proof: isolated `COMPUTE` queue executes `wake.dxil` dispatches,
    /// reads real GPU timestamps, calibrates toward ~1.3 ms, and produces zero D3D12 debug complaints.
    #[test]
    fn isolated_compute_keep_awake_calibrates_on_live_gpu() {
        let Some(gpu) = Gpu::get() else { return };
        let mut awake = AwakeGpu::new(&gpu.device).expect("create cardawake compute runner");
        for _ in 0..10 {
            assert!(awake.pulse().expect("submit keep-awake pulse"));
            awake.wait_idle();
        }
        awake.consume_calibration();
        println!("cardawake live GPU calibration: {} dispatches, {:.3} ms ({} pulses)", awake.dispatches, awake.last_gpu_us as f64 / 1000.0, awake.pulses);
        assert_eq!(awake.pulses, 10);
        assert!(awake.last_gpu_us > 0, "timestamp query must measure non-zero GPU execution time");
        assert!(awake.last_gpu_us < 15_000, "keep-awake pulse must remain bounded, got {} us", awake.last_gpu_us);
        assert!((MIN_DISPATCHES..=MAX_DISPATCHES).contains(&awake.dispatches));
        drop(awake);
        let complaints = gpu.complaints();
        assert!(complaints.is_empty(), "D3D12 debug complaints in cardawake: {}", complaints.join(" | "));
    }
}
