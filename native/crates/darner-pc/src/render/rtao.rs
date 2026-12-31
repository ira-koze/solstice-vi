//! Standalone FSR-friendly Ray-Traced Ambient Occlusion (Full-Res + Half-Res 2×2 Checkerboard).
//!
//! Runs right behind the retail indirect-diffuse resolve compute pass (`Role::Resolves`) when ray tracing
//! is active and RTAO is enabled (`DARNER_RTAO=half|full`, default `off` for safe live bisecting, toggleable
//! live via `F1 -> Diagnostics` / `F4 -> Visual Debug`).
//!
//! All three shaders (`pt_standalone_ao.dxil`, `pt_ao_trace.dxil`, `pt_ao_apply.dxil`) are `[numthreads(8,8,1)]`
//! Wave64-native SM 6.6 DXR 1.1 `RayQuery` compute kernels ported from LMB `crates/larp-gpu/src/pt/` onto
//! `darner-pc`'s `Recorder::aside_at` + Enhanced Barriers (GPL-3.0-or-later).
use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use super::engine::Pipe;
use super::plan::Plan;
use super::recorder::Recorder;
use super::rr;
use super::textures::Tex;

const FULL_CODE: &[u8] = include_bytes!("../../shaders/pt_standalone_ao.dxil");
const TRACE_CODE: &[u8] = include_bytes!("../../shaders/pt_ao_trace.dxil");
const APPLY_CODE: &[u8] = include_bytes!("../../shaders/pt_ao_apply.dxil");

/// Indirect-diffuse output UAV slot on all 6 `Role::Resolves` compute passes (`estimate.rs:69`).
const RESOLVES_OUT: (u8, u32) = (1, 22);

/// `PtFrame` + `ao_ext` word count (`56 * 4 = 224` B, padded to `512` B per ring frame).
const FRAME_WORDS: usize = 56;
const AO_EXT_OFFSET: u64 = 48 * 4;
const RING_FRAMES: usize = 4;
const UPLOAD_STRIDE: u64 = 512;
const DESCRIPTORS_PER_FRAME: u32 = 8;
const STATS_BYTES: u64 = 64;
const RETIRE_FRAMES: u64 = 6;

const DEPTH_INVERTED: u32 = 1;
const AO_SR_HISTORY: u32 = 2048;
const AO_HISTORY_SHIFT: u32 = 12;
const BLOCK_OFFSETS: [[u32; 2]; 4] = [[0, 0], [1, 1], [1, 0], [0, 1]];

const DEFAULT_RADIUS: f32 = 1.5;
const MIN_RADIUS: f32 = 0.25;
const MAX_RADIUS: f32 = 12.0;
const DEFAULT_STRENGTH: f32 = 0.75;
const HORIZON_WIDTH: f32 = 0.25;
const CONTACT_MASK: u32 = 0xFF;
const NEAR_RADIUS: f32 = 250.0;
const FADE_SHARE: f32 = 2.0 / 15.0;
const BIAS_SHARE: f32 = 0.0005 + 0.0018;
const RECEIVER_BEGIN: f32 = 45.0;
const RECEIVER_END: f32 = 80.0;

/// Live Standalone RTAO execution mode (`DARNER_RTAO=off|half|full`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Mode {
    Off = 0,
    Half = 1,
    Full = 2,
}

impl Mode {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Half,
            2 => Self::Full,
            _ => Self::Off,
        }
    }

    pub(crate) fn parse(raw: Option<&str>) -> Self {
        let Some(s) = raw.map(str::trim) else {
            return Self::Off;
        };
        if s.eq_ignore_ascii_case("half") || s.eq_ignore_ascii_case("1") || s.eq_ignore_ascii_case("on") {
            Self::Half
        } else if s.eq_ignore_ascii_case("full") || s.eq_ignore_ascii_case("2") {
            Self::Full
        } else {
            Self::Off
        }
    }
}

fn mode_cell() -> &'static AtomicU8 {
    static CELL: OnceLock<AtomicU8> = OnceLock::new();
    CELL.get_or_init(|| {
        let m = Mode::parse(std::env::var("DARNER_RTAO").ok().as_deref());
        tracing::info!(?m, "PC renderer: standalone RTAO mode (DARNER_RTAO)");
        AtomicU8::new(m as u8)
    })
}

fn radius_cell() -> &'static AtomicU32 {
    static CELL: OnceLock<AtomicU32> = OnceLock::new();
    CELL.get_or_init(|| {
        let v = std::env::var("DARNER_RTAO_RADIUS")
            .ok()
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(DEFAULT_RADIUS)
            .clamp(MIN_RADIUS, MAX_RADIUS);
        AtomicU32::new(v.to_bits())
    })
}

fn strength_cell() -> &'static AtomicU32 {
    static CELL: OnceLock<AtomicU32> = OnceLock::new();
    CELL.get_or_init(|| {
        let v = std::env::var("DARNER_RTAO_STRENGTH")
            .ok()
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(DEFAULT_STRENGTH)
            .clamp(0.0, 1.0);
        AtomicU32::new(v.to_bits())
    })
}

#[inline]
pub fn mode() -> Mode {
    Mode::from_u8(mode_cell().load(Relaxed))
}

pub fn set_mode(next: Mode) {
    let prev = Mode::from_u8(mode_cell().swap(next as u8, Relaxed));
    if prev != next {
        tracing::info!(?next, "PC renderer: standalone RTAO mode updated");
    }
}

#[inline]
pub fn enabled() -> bool {
    mode() != Mode::Off
}

#[inline]
pub fn radius() -> f32 {
    f32::from_bits(radius_cell().load(Relaxed))
}

pub fn set_radius(v: f32) {
    if v.is_finite() {
        radius_cell().store(v.clamp(MIN_RADIUS, MAX_RADIUS).to_bits(), Relaxed);
    }
}

#[inline]
pub fn strength() -> f32 {
    f32::from_bits(strength_cell().load(Relaxed))
}

pub fn set_strength(v: f32) {
    if v.is_finite() {
        strength_cell().store(v.clamp(0.0, 1.0).to_bits(), Relaxed);
    }
}

// ---- Camera & PtFrame packing ------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
struct Lens {
    rays: [[f32; 3]; 3],
    depth: [f32; 3],
    inv_size: [f32; 2],
    jitter: [f32; 2],
    depth_inverted: bool,
}

impl Lens {
    /// Builds an exact camera-relative world ray reconstruction lens from `darner-pc`'s RH [`rr::View`].
    ///
    /// In `rr::View`, the title's camera looks along `-Z_view` (`projection[2][3] == -1.0`, `projection[3][2] > 0.0`
    /// reverse-Z), so `d = -P[2][2] + P[3][2] / dist`, yielding `dist = P[3][2] / (1.0 * d + P[2][2])` and
    /// `ray_z = -axis(2)` (verified against `render/smooth/water.rs:95,105`).
    fn from_rr_view(view: &rr::View, render: [u32; 2]) -> Option<Self> {
        if render[0] == 0 || render[1] == 0 {
            return None;
        }
        let p = &view.projection;
        let t = &view.turned;
        if !(p[0][0] > 0.0 && p[1][1] > 0.0 && p[2][3] == -1.0 && p[3][2] > 0.0) {
            return None;
        }
        let axis = |c: usize, scale: f32| [t[0][c] * scale, t[1][c] * scale, t[2][c] * scale];
        let lens = Self {
            rays: [axis(0, p[0][0].recip()), axis(1, p[1][1].recip()), axis(2, -1.0)],
            depth: [p[3][2], 1.0, p[2][2]],
            inv_size: render.map(|n| (n as f32).recip()),
            jitter: [view.jitter[0] * render[0] as f32 * -0.5, view.jitter[1] * render[1] as f32 * 0.5],
            depth_inverted: true,
        };
        lens.sane().then_some(lens)
    }

    fn sane(&self) -> bool {
        let len = |v: &[f32; 3]| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
        let [num, mul, add] = self.depth;
        self.rays.iter().all(|r| (1e-3..=1e3).contains(&len(r)))
            && num > 0.0
            && mul != 0.0
            && [num, mul, add].iter().all(|v| v.is_finite())
            && self.inv_size.iter().all(|v| (1.0 / 16384.0..0.1).contains(v))
            && self.jitter.iter().all(|v| v.is_finite())
    }
}

fn pack_frame_words(lens: &Lens, size: [u32; 2], frame_index: u32, gi_radius: f32, gi_strength: f32, history_frames: u32) -> [u32; FRAME_WORDS] {
    let mut words = [0u32; FRAME_WORDS];
    let mut put = |at: usize, values: &[f32]| {
        for (dst, &v) in words[at..].iter_mut().zip(values) {
            *dst = v.to_bits();
        }
    };
    for (i, ray) in lens.rays.iter().enumerate() {
        put(i * 4, ray);
        put(i * 4 + 3, &[lens.depth[i]]);
    }
    put(12, &lens.inv_size);
    put(14, &lens.jitter);
    // `to_sun` / `cone_height` unused by standalone AO, keep finite unit vector.
    put(16, &[0.0, 0.0, 1.0, 0.0]);
    // divider_x = 0.0 (disabled), gi_radius, gi_strength
    put(25, &[0.0, gi_radius, gi_strength]);
    let hist = history_frames.min(7);
    let mut flags = if lens.depth_inverted { DEPTH_INVERTED } else { 0 };
    if hist > 0 {
        flags |= AO_SR_HISTORY | (hist << AO_HISTORY_SHIFT);
    }
    words[20..25].copy_from_slice(&[size[0], size[1], frame_index, flags, 2]);
    // Standalone occlusion fade & horizon/mask fields (words 44..48)
    let near_end = (NEAR_RADIUS * (1.0 - BIAS_SHARE) - gi_radius).max(4.0);
    let near_begin = near_end * (1.0 - FADE_SHARE);
    words[44..47].copy_from_slice(&[near_begin.to_bits(), near_end.to_bits(), HORIZON_WIDTH.to_bits()]);
    words[47] = CONTACT_MASK;
    // `ao_ext` (ByteAddressBuffer bound at CBV + 48*4 = +192 B): [ao_begin, ao_end, trace_w, trace_h, off_x, off_y, 0, 0]
    let ao_end = RECEIVER_END.min(near_end).max(1.0);
    let ao_begin = RECEIVER_BEGIN.min(ao_end * (1.0 - FADE_SHARE)).max(0.0);
    let trace_size = [size[0].div_ceil(2), size[1].div_ceil(2)];
    let block_offset = BLOCK_OFFSETS[(frame_index & 3) as usize];
    words[48..50].copy_from_slice(&[ao_begin.to_bits(), ao_end.to_bits()]);
    words[50..52].copy_from_slice(&trace_size);
    words[52..54].copy_from_slice(&block_offset);
    words[54..56].copy_from_slice(&[0, 0]);
    words
}

// ---- GPU pipelines & private descriptor heap ---------------------------------------------------------------

struct Pass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

struct Passes {
    full: Pass,
    trace: Pass,
    apply: Pass,
}

// SAFETY: immutable D3D12 root signatures and PSOs are free-threaded.
unsafe impl Send for Passes {}
unsafe impl Sync for Passes {}

fn device_supports_rtao(device: &ID3D12Device) -> Result<(), &'static str> {
    let mut opts5 = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
    let mut sm = D3D12_FEATURE_DATA_SHADER_MODEL { HighestShaderModel: D3D_SHADER_MODEL_6_6 };
    // SAFETY: plain feature-support queries on a live D3D12 device.
    let (ok5, ok_sm) = unsafe {
        (
            device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS5, (&raw mut opts5).cast(), size_of_val(&opts5) as u32),
            device.CheckFeatureSupport(D3D12_FEATURE_SHADER_MODEL, (&raw mut sm).cast(), size_of_val(&sm) as u32),
        )
    };
    if ok5.is_err() || opts5.RaytracingTier.0 < D3D12_RAYTRACING_TIER_1_1.0 {
        return Err("no DXR Tier 1.1 inline RayQuery support");
    }
    if ok_sm.is_err() || sm.HighestShaderModel.0 < D3D_SHADER_MODEL_6_6.0 {
        return Err("no Shader Model 6.6 support");
    }
    Ok(())
}

fn make_pass(device: &ID3D12Device, code: &[u8]) -> Result<Pass, String> {
    // SAFETY: DXIL bytecode carries an embedded root signature.
    let root: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, code) }.map_err(|e| format!("root signature: {e}"))?;
    let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        pRootSignature: ManuallyDrop::new(Some(root.clone())),
        CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
        ..Default::default()
    };
    // SAFETY: valid compute pipeline creation.
    let pso = unsafe { device.CreateComputePipelineState(&desc) };
    // SAFETY: balanced drop of cloned root signature handle.
    unsafe { ManuallyDrop::drop(&mut desc.pRootSignature) };
    Ok(Pass { root, pso: pso.map_err(|e| format!("pipeline state: {e}"))? })
}

impl Passes {
    fn new(device: &ID3D12Device) -> Result<Self, String> {
        device_supports_rtao(device)?;
        Ok(Self {
            full: make_pass(device, FULL_CODE).map_err(|e| format!("pt_standalone_ao: {e}"))?,
            trace: make_pass(device, TRACE_CODE).map_err(|e| format!("pt_ao_trace: {e}"))?,
            apply: make_pass(device, APPLY_CODE).map_err(|e| format!("pt_ao_apply: {e}"))?,
        })
    }
}

fn make_committed_buffer(device: &ID3D12Device, heap: D3D12_HEAP_TYPE, bytes: u64, flags: D3D12_RESOURCE_FLAGS) -> Result<ID3D12Resource, String> {
    let device10: ID3D12Device10 = device.cast().map_err(|e| format!("ID3D12Device10: {e}"))?;
    let props = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC1 {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    };
    let mut out = None;
    // SAFETY: committed buffer creation with Enhanced Barriers (`UNDEFINED` layout for buffers).
    unsafe {
        device10
            .CreateCommittedResource3(&props, D3D12_HEAP_FLAG_NONE, &desc, D3D12_BARRIER_LAYOUT_UNDEFINED, None, None, None, &mut out)
            .map_err(|e| format!("buffer alloc: {e}"))?;
    }
    Ok(out.expect("buffer created"))
}

fn make_committed_tex(device: &ID3D12Device, size: [u32; 2], format: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS) -> Result<ID3D12Resource, String> {
    make_committed_tex_in(device, size, format, flags, D3D12_BARRIER_LAYOUT_COMMON)
}

fn make_committed_tex_in(
    device: &ID3D12Device,
    size: [u32; 2],
    format: DXGI_FORMAT,
    flags: D3D12_RESOURCE_FLAGS,
    initial_layout: D3D12_BARRIER_LAYOUT,
) -> Result<ID3D12Resource, String> {
    let device10: ID3D12Device10 = device.cast().map_err(|e| format!("ID3D12Device10: {e}"))?;
    let props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC1 {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(size[0]),
        Height: size[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: flags,
        ..Default::default()
    };
    let mut out = None;
    // SAFETY: committed 2D texture created directly in `initial_layout` for Enhanced Barriers.
    unsafe {
        device10
            .CreateCommittedResource3(&props, D3D12_HEAP_FLAG_NONE, &desc, initial_layout, None, None, None, &mut out)
            .map_err(|e| format!("texture alloc: {e}"))?;
    }
    Ok(out.expect("texture created"))
}

struct Surfaces {
    size: [u32; 2],
    diffuse_format: DXGI_FORMAT,
    diffuse_copy: ID3D12Resource,
    half: [ID3D12Resource; 2],
    parity: usize,
    history_frames: u32,
}

struct State {
    passes: Passes,
    heap: ID3D12DescriptorHeap,
    cpu_base: usize,
    gpu_base: u64,
    step: usize,
    _upload: ID3D12Resource,
    upload_ptr: *mut u8,
    upload_va: u64,
    _stats: ID3D12Resource,
    stats_va: u64,
    slot: usize,
    frame_index: u32,
    surfaces: Option<Surfaces>,
    retired: VecDeque<(u64, ID3D12Resource)>,
}

// SAFETY: protected by a Mutex; D3D12 interfaces are free-threaded; mapped upload pointer lives as long as `upload`.
unsafe impl Send for State {}

impl State {
    fn new(device: &ID3D12Device) -> Result<Self, String> {
        let passes = Passes::new(device)?;
        let desc = D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: (RING_FRAMES as u32) * DESCRIPTORS_PER_FRAME,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        };
        // SAFETY: private shader-visible descriptor heap of 32 slots (`4 frames x 8 descriptors`).
        let heap: ID3D12DescriptorHeap = unsafe { device.CreateDescriptorHeap(&desc) }.map_err(|e| format!("rtao heap: {e}"))?;
        let step = unsafe { device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) } as usize;
        let cpu_base = unsafe { heap.GetCPUDescriptorHandleForHeapStart() }.ptr;
        let gpu_base = unsafe { heap.GetGPUDescriptorHandleForHeapStart() }.ptr;
        let upload = make_committed_buffer(device, D3D12_HEAP_TYPE_UPLOAD, UPLOAD_STRIDE * RING_FRAMES as u64, D3D12_RESOURCE_FLAG_NONE)?;
        let mut ptr = std::ptr::null_mut();
        // SAFETY: persistently mapped upload CBV ring.
        unsafe { upload.Map(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }), Some(&mut ptr)) }.map_err(|e| format!("rtao upload map: {e}"))?;
        let upload_va = unsafe { upload.GetGPUVirtualAddress() };
        let stats = make_committed_buffer(device, D3D12_HEAP_TYPE_DEFAULT, STATS_BYTES, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)?;
        let stats_va = unsafe { stats.GetGPUVirtualAddress() };
        Ok(Self {
            passes,
            heap,
            cpu_base,
            gpu_base,
            step,
            _upload: upload,
            upload_ptr: ptr.cast(),
            upload_va,
            _stats: stats,
            stats_va,
            slot: 0,
            frame_index: 0,
            surfaces: None,
            retired: VecDeque::new(),
        })
    }

    fn drain_retired(&mut self, now: u64) {
        while self.retired.front().is_some_and(|(since, _)| since.saturating_add(RETIRE_FRAMES) <= now) {
            self.retired.pop_front();
        }
    }

    fn ensure_surfaces(&mut self, device: &ID3D12Device, size: [u32; 2], diffuse_format: DXGI_FORMAT, now: u64) -> Result<&mut Surfaces, String> {
        self.drain_retired(now);
        let matches = self.surfaces.as_ref().is_some_and(|s| s.size == size && s.diffuse_format == diffuse_format);
        if !matches {
            if let Some(old) = self.surfaces.take() {
                self.retired.push_back((now, old.diffuse_copy));
                let [a, b] = old.half;
                self.retired.push_back((now, a));
                self.retired.push_back((now, b));
            }
            let diffuse_copy = make_committed_tex(device, size, diffuse_format, D3D12_RESOURCE_FLAG_NONE)?;
            let half_size = [size[0].div_ceil(2), size[1].div_ceil(2)];
            let h0 = make_committed_tex(device, half_size, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)?;
            let h1 = make_committed_tex(device, half_size, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)?;
            self.surfaces = Some(Surfaces {
                size,
                diffuse_format,
                diffuse_copy,
                half: [h0, h1],
                parity: 0,
                history_frames: 0,
            });
        }
        Ok(self.surfaces.as_mut().expect("surfaces ensured"))
    }

    fn handle(&self, base_slot: usize, offset: usize) -> (D3D12_CPU_DESCRIPTOR_HANDLE, D3D12_GPU_DESCRIPTOR_HANDLE) {
        let index = base_slot + offset;
        (
            D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.cpu_base + index * self.step },
            D3D12_GPU_DESCRIPTOR_HANDLE { ptr: self.gpu_base + (index * self.step) as u64 },
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn record(
        &mut self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList7,
        mode: Mode,
        depth: &ID3D12Resource,
        depth_srv_fmt: DXGI_FORMAT,
        normal: &ID3D12Resource,
        normal_srv_fmt: DXGI_FORMAT,
        diffuse_out: &ID3D12Resource,
        diffuse_fmt: DXGI_FORMAT,
        homes: [D3D12_BARRIER_LAYOUT; 3],
        near_tlas_va: u64,
        lens: &Lens,
        size: [u32; 2],
        now: u64,
    ) -> Result<(), String> {
        let [depth_home, normal_home, diffuse_home] = homes;
        let slot = self.slot;
        self.slot = (self.slot + 1) % RING_FRAMES;
        let frame_index = self.frame_index;
        self.frame_index = self.frame_index.wrapping_add(1);
        let desc_base = slot * DESCRIPTORS_PER_FRAME as usize;

        let surfaces = self.ensure_surfaces(device, size, diffuse_fmt, now)?;
        let hist_frames = if mode == Mode::Half { surfaces.history_frames } else { 0 };
        let words = pack_frame_words(lens, size, frame_index, radius(), strength(), hist_frames);

        let cbv_offset = (slot as u64) * UPLOAD_STRIDE;
        let cbv_va = self.upload_va + cbv_offset;
        let ao_ext_va = cbv_va + AO_EXT_OFFSET;
        // SAFETY: slot slice inside persistently mapped upload buffer is not in flight across `RING_FRAMES`.
        unsafe {
            std::ptr::copy_nonoverlapping(words.as_ptr().cast::<u8>(), self.upload_ptr.add(cbv_offset as usize), FRAME_WORDS * 4);
        }

        let (depth_cpu, depth_gpu) = self.handle(desc_base, 0);
        let (normal_cpu, normal_gpu) = self.handle(desc_base, 1);
        let (stock_cpu, stock_gpu) = self.handle(desc_base, 2);
        let (out_cpu, out_gpu) = self.handle(desc_base, 3);
        let (hist_cpu, hist_gpu) = self.handle(desc_base, 4);
        let (curr_uav_cpu, curr_uav_gpu) = self.handle(desc_base, 5);
        let (curr_srv_cpu, curr_srv_gpu) = self.handle(desc_base, 6);

        let surfaces = self.surfaces.as_mut().expect("surfaces present");
        let curr_idx = surfaces.parity;
        let prev_idx = 1 - curr_idx;
        let diffuse_copy = surfaces.diffuse_copy.clone();
        let curr_half = surfaces.half[curr_idx].clone();
        let prev_half = surfaces.half[prev_idx].clone();
        surfaces.parity = prev_idx;
        if mode == Mode::Half {
            surfaces.history_frames = surfaces.history_frames.saturating_add(1).min(8);
        } else {
            surfaces.history_frames = 0;
        }

        let srv_2d = |fmt: DXGI_FORMAT| D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: fmt,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, PlaneSlice: 0, ResourceMinLODClamp: 0.0 },
            },
        };
        let uav_2d = |fmt: DXGI_FORMAT| D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: fmt,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
        };

        // SAFETY: writing SRV/UAV descriptors into our private shader-visible ring slot for live textures.
        unsafe {
            device.CreateShaderResourceView(depth, Some(&srv_2d(depth_srv_fmt)), depth_cpu);
            device.CreateShaderResourceView(normal, Some(&srv_2d(normal_srv_fmt)), normal_cpu);
            device.CreateShaderResourceView(&diffuse_copy, Some(&srv_2d(diffuse_fmt)), stock_cpu);
            device.CreateUnorderedAccessView(diffuse_out, None, Some(&uav_2d(diffuse_fmt)), out_cpu);
            if mode == Mode::Half {
                device.CreateShaderResourceView(&prev_half, Some(&srv_2d(DXGI_FORMAT_R16G16_FLOAT)), hist_cpu);
                device.CreateUnorderedAccessView(&curr_half, None, Some(&uav_2d(DXGI_FORMAT_R16G16_FLOAT)), curr_uav_cpu);
                device.CreateShaderResourceView(&curr_half, Some(&srv_2d(DXGI_FORMAT_R16G16_FLOAT)), curr_srv_cpu);
            }
            list.SetDescriptorHeaps(&[Some(self.heap.clone())]);
        }

        let gx = size[0].div_ceil(8);
        let gy = size[1].div_ceil(8);
        match mode {
            Mode::Full => {
                // `diffuse_out`, `depth`, and `normal` begin in `homes` (`COMMON` inside `aside_at`, or each texture's home layout); copy stock GI -> `diffuse_copy`.
                tex_barriers(
                    list,
                    &[
                        tex_barrier(diffuse_out, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_SYNC_COPY, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_ACCESS_COPY_SOURCE, diffuse_home, D3D12_BARRIER_LAYOUT_COPY_SOURCE),
                        tex_barrier(&diffuse_copy, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_SYNC_COPY, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_ACCESS_COPY_DEST, D3D12_BARRIER_LAYOUT_COMMON, D3D12_BARRIER_LAYOUT_COPY_DEST),
                    ],
                );
                // SAFETY: identical size & format textures in COPY_DEST / COPY_SOURCE.
                unsafe { list.CopyResource(&diffuse_copy, diffuse_out) };
                tex_barriers(
                    list,
                    &[
                        tex_barrier(depth, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_ACCESS_SHADER_RESOURCE, depth_home, D3D12_BARRIER_LAYOUT_SHADER_RESOURCE),
                        tex_barrier(normal, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_ACCESS_SHADER_RESOURCE, normal_home, D3D12_BARRIER_LAYOUT_SHADER_RESOURCE),
                        tex_barrier(&diffuse_copy, D3D12_BARRIER_SYNC_COPY, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_ACCESS_COPY_DEST, D3D12_BARRIER_ACCESS_SHADER_RESOURCE, D3D12_BARRIER_LAYOUT_COPY_DEST, D3D12_BARRIER_LAYOUT_SHADER_RESOURCE),
                        tex_barrier(diffuse_out, D3D12_BARRIER_SYNC_COPY, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_ACCESS_COPY_SOURCE, D3D12_BARRIER_ACCESS_UNORDERED_ACCESS, D3D12_BARRIER_LAYOUT_COPY_SOURCE, D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS),
                    ],
                );
                // SAFETY: `PT_ROOT` binding matches `pt_standalone_ao.hlsl`.
                unsafe {
                    list.SetComputeRootSignature(&self.passes.full.root);
                    list.SetPipelineState(&self.passes.full.pso);
                    list.SetComputeRootConstantBufferView(0, cbv_va);
                    list.SetComputeRootShaderResourceView(1, near_tlas_va);
                    list.SetComputeRootShaderResourceView(2, near_tlas_va);
                    list.SetComputeRootUnorderedAccessView(3, self.stats_va);
                    list.SetComputeRootDescriptorTable(4, depth_gpu);
                    list.SetComputeRootDescriptorTable(5, normal_gpu);
                    list.SetComputeRootDescriptorTable(6, stock_gpu);
                    list.SetComputeRootDescriptorTable(7, out_gpu);
                    list.Dispatch(gx, gy, 1);
                }
                tex_barriers(
                    list,
                    &[
                        tex_barrier(depth, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_SHADER_RESOURCE, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_SHADER_RESOURCE, depth_home),
                        tex_barrier(normal, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_SHADER_RESOURCE, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_SHADER_RESOURCE, normal_home),
                        tex_barrier(&diffuse_copy, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_SHADER_RESOURCE, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_SHADER_RESOURCE, D3D12_BARRIER_LAYOUT_COMMON),
                        tex_barrier(diffuse_out, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_UNORDERED_ACCESS, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS, diffuse_home),
                    ],
                );
            }
            Mode::Half => {
                // Pass 1: half-res 2x2 temporal checkerboard ray trace (`pt_ao_trace.dxil`).
                tex_barriers(
                    list,
                    &[
                        tex_barrier(depth, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_ACCESS_SHADER_RESOURCE, depth_home, D3D12_BARRIER_LAYOUT_SHADER_RESOURCE),
                        tex_barrier(normal, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_ACCESS_SHADER_RESOURCE, normal_home, D3D12_BARRIER_LAYOUT_SHADER_RESOURCE),
                        tex_barrier(&prev_half, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_ACCESS_SHADER_RESOURCE, D3D12_BARRIER_LAYOUT_COMMON, D3D12_BARRIER_LAYOUT_SHADER_RESOURCE),
                        tex_barrier(&curr_half, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_ACCESS_UNORDERED_ACCESS, D3D12_BARRIER_LAYOUT_COMMON, D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS),
                        tex_barrier(diffuse_out, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_SYNC_COPY, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_ACCESS_COPY_SOURCE, diffuse_home, D3D12_BARRIER_LAYOUT_COPY_SOURCE),
                        tex_barrier(&diffuse_copy, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_SYNC_COPY, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_ACCESS_COPY_DEST, D3D12_BARRIER_LAYOUT_COMMON, D3D12_BARRIER_LAYOUT_COPY_DEST),
                    ],
                );
                let tx = size[0].div_ceil(2).div_ceil(8);
                let ty = size[1].div_ceil(2).div_ceil(8);
                // SAFETY: `PT_AO_TRACE_ROOT` binding matches `pt_standalone_ao.hlsl` (`-D HALF_RES_TRACE`).
                unsafe {
                    list.SetComputeRootSignature(&self.passes.trace.root);
                    list.SetPipelineState(&self.passes.trace.pso);
                    list.SetComputeRootConstantBufferView(0, cbv_va);
                    list.SetComputeRootShaderResourceView(1, near_tlas_va);
                    list.SetComputeRootShaderResourceView(2, ao_ext_va);
                    list.SetComputeRootUnorderedAccessView(3, self.stats_va);
                    list.SetComputeRootDescriptorTable(4, depth_gpu);
                    list.SetComputeRootDescriptorTable(5, normal_gpu);
                    list.SetComputeRootDescriptorTable(6, hist_gpu);
                    list.SetComputeRootDescriptorTable(7, curr_uav_gpu);
                    list.Dispatch(tx, ty, 1);
                    list.CopyResource(&diffuse_copy, diffuse_out);
                }
                // Pass 2: 3x3 plane/normal bilateral upsample + modulate (`pt_ao_apply.dxil`).
                tex_barriers(
                    list,
                    &[
                        tex_barrier(&curr_half, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_ACCESS_UNORDERED_ACCESS, D3D12_BARRIER_ACCESS_SHADER_RESOURCE, D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS, D3D12_BARRIER_LAYOUT_SHADER_RESOURCE),
                        tex_barrier(&diffuse_copy, D3D12_BARRIER_SYNC_COPY, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_ACCESS_COPY_DEST, D3D12_BARRIER_ACCESS_SHADER_RESOURCE, D3D12_BARRIER_LAYOUT_COPY_DEST, D3D12_BARRIER_LAYOUT_SHADER_RESOURCE),
                        tex_barrier(diffuse_out, D3D12_BARRIER_SYNC_COPY, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_ACCESS_COPY_SOURCE, D3D12_BARRIER_ACCESS_UNORDERED_ACCESS, D3D12_BARRIER_LAYOUT_COPY_SOURCE, D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS),
                    ],
                );
                // SAFETY: `PT_AO_APPLY_ROOT` binding matches `pt_ao_apply.hlsl`.
                unsafe {
                    list.SetComputeRootSignature(&self.passes.apply.root);
                    list.SetPipelineState(&self.passes.apply.pso);
                    list.SetComputeRootConstantBufferView(0, cbv_va);
                    list.SetComputeRootShaderResourceView(1, ao_ext_va);
                    list.SetComputeRootDescriptorTable(2, depth_gpu);
                    list.SetComputeRootDescriptorTable(3, normal_gpu);
                    list.SetComputeRootDescriptorTable(4, stock_gpu);
                    list.SetComputeRootDescriptorTable(5, curr_srv_gpu);
                    list.SetComputeRootDescriptorTable(6, out_gpu);
                    list.Dispatch(gx, gy, 1);
                }
                // Return external textures to `homes` (`COMMON` inside `aside_at`) and internal ping-pong surfaces to `COMMON`.
                tex_barriers(
                    list,
                    &[
                        tex_barrier(depth, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_SHADER_RESOURCE, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_SHADER_RESOURCE, depth_home),
                        tex_barrier(normal, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_SHADER_RESOURCE, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_SHADER_RESOURCE, normal_home),
                        tex_barrier(&prev_half, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_SHADER_RESOURCE, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_SHADER_RESOURCE, D3D12_BARRIER_LAYOUT_COMMON),
                        tex_barrier(&curr_half, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_SHADER_RESOURCE, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_SHADER_RESOURCE, D3D12_BARRIER_LAYOUT_COMMON),
                        tex_barrier(&diffuse_copy, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_SHADER_RESOURCE, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_SHADER_RESOURCE, D3D12_BARRIER_LAYOUT_COMMON),
                        tex_barrier(diffuse_out, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_UNORDERED_ACCESS, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS, diffuse_home),
                    ],
                );
            }
            Mode::Off => {}
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn tex_barrier(
    resource: &ID3D12Resource,
    sync_before: D3D12_BARRIER_SYNC,
    sync_after: D3D12_BARRIER_SYNC,
    access_before: D3D12_BARRIER_ACCESS,
    access_after: D3D12_BARRIER_ACCESS,
    layout_before: D3D12_BARRIER_LAYOUT,
    layout_after: D3D12_BARRIER_LAYOUT,
) -> D3D12_TEXTURE_BARRIER {
    D3D12_TEXTURE_BARRIER {
        SyncBefore: sync_before,
        SyncAfter: sync_after,
        AccessBefore: access_before,
        AccessAfter: access_after,
        LayoutBefore: layout_before,
        LayoutAfter: layout_after,
        // SAFETY: borrowed COM pointer valid for the synchronous `Barrier()` call in `tex_barriers`.
        pResource: unsafe { std::mem::transmute::<usize, ManuallyDrop<Option<ID3D12Resource>>>(resource.as_raw() as usize) },
        Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
        Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
    }
}

fn tex_barriers(list: &ID3D12GraphicsCommandList7, barriers: &[D3D12_TEXTURE_BARRIER]) {
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_TEXTURE,
        NumBarriers: barriers.len() as u32,
        Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: barriers.as_ptr() },
    };
    // SAFETY: live texture resources referenced by `barriers` stay alive across the call.
    unsafe { list.Barrier(&[group]) };
}

fn state(device: &ID3D12Device) -> Option<&'static Mutex<State>> {
    static STATE: OnceLock<Option<Mutex<State>>> = OnceLock::new();
    STATE
        .get_or_init(|| {
            State::new(device)
                .inspect_err(|why| tracing::warn!(%why, "PC renderer: standalone RTAO unavailable"))
                .map(Mutex::new)
                .ok()
        })
        .as_ref()
}

fn depth_srv_format(tex: &Tex) -> Option<DXGI_FORMAT> {
    match DXGI_FORMAT(tex.format as i32) {
        DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_D32_FLOAT_S8X24_UINT => Some(DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS),
        DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_D32_FLOAT | DXGI_FORMAT_R32_FLOAT => Some(DXGI_FORMAT_R32_FLOAT),
        DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_D24_UNORM_S8_UINT => Some(DXGI_FORMAT_R24_UNORM_X8_TYPELESS),
        DXGI_FORMAT_R16_TYPELESS | DXGI_FORMAT_D16_UNORM | DXGI_FORMAT_R16_UNORM => Some(DXGI_FORMAT_R16_UNORM),
        _ => None,
    }
}

fn color_view_format(tex: &Tex) -> Option<DXGI_FORMAT> {
    match DXGI_FORMAT(tex.format as i32) {
        DXGI_FORMAT_R16G16B16A16_TYPELESS | DXGI_FORMAT_R16G16B16A16_FLOAT => Some(DXGI_FORMAT_R16G16B16A16_FLOAT),
        DXGI_FORMAT_R11G11B10_FLOAT => Some(DXGI_FORMAT_R11G11B10_FLOAT),
        DXGI_FORMAT_R8G8B8A8_TYPELESS | DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => Some(DXGI_FORMAT_R8G8B8A8_UNORM),
        _ => None,
    }
}

impl Recorder {
    /// Runs Standalone FSR RTAO right behind `Role::Resolves` (indirect diffuse resolve) when enabled.
    ///
    /// # Safety
    /// Called immediately after `Role::Resolves` dispatch in [`Recorder::dispatch`].
    pub(super) unsafe fn run_rtao(&mut self, pipe: Pipe, plan: &Plan) {
        let m = mode();
        if m == Mode::Off || self.compute_queue {
            return;
        }
        let r = self.shared();
        if !r.rays.on() {
            return;
        }
        let near_tlas_va = r.rays.near_tlas_va();
        if near_tlas_va == 0 || r.rays.traced(near_tlas_va).is_err() {
            return;
        }
        // SAFETY: `Role::Resolves` just dispatched with its root tables bound.
        let Some(roots) = (unsafe { pipe.roots(self.ctx()) }) else { return };
        let Some(diffuse) = (unsafe { self.seen(1, &roots, RESOLVES_OUT) }) else { return };
        let size = diffuse.size();
        if size[0] < 8 || size[1] < 8 {
            return;
        }
        let Some(depth) = (unsafe { self.read_by(1, &roots, plan, |s| s.shows_depth(true) && s.size() == size) }) else { return };
        let now = r.space.frames();
        let Some((normal, view)) = rr::latest_normal_and_view(depth.tex.id, size, now) else { return };
        let Some(lens) = Lens::from_rr_view(&view, size) else { return };
        let (Some(depth_fmt), Some(normal_fmt), Some(diffuse_fmt)) =
            (depth_srv_format(&depth.tex), color_view_format(&normal), color_view_format(&diffuse.tex))
        else {
            return;
        };
        let Some(state_lock) = state(&r.device) else { return };
        let device = r.device.clone();
        let reads = [depth.tex.clone(), normal.clone()];
        let writes = [diffuse.tex.clone()];
        // SAFETY: `aside_at` bridges `reads` & `writes` cleanly via Enhanced Barriers (`Home <-> COMMON`) and closes its own list.
        unsafe {
            self.aside_at(&reads, &writes, |list| {
                let mut guard = state_lock.lock().unwrap_or_else(|e| e.into_inner());
                if let Err(why) = guard.record(
                    &device,
                    list,
                    m,
                    &depth.tex.resource,
                    depth_fmt,
                    &normal.resource,
                    normal_fmt,
                    &diffuse.tex.resource,
                    diffuse_fmt,
                    [D3D12_BARRIER_LAYOUT_COMMON; 3],
                    near_tlas_va,
                    &lens,
                    size,
                    now,
                ) {
                    r.why(&format!("standalone RTAO: {why}"));
                }
            });
        }
        self.forget_state(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::testgpu::Gpu;

    #[test]
    fn wave13c_rtao_lens_math_and_controls_work() {
        assert_eq!(Mode::parse(None), Mode::Off);
        assert_eq!(Mode::parse(Some("off")), Mode::Off);
        assert_eq!(Mode::parse(Some("half")), Mode::Half);
        assert_eq!(Mode::parse(Some("full")), Mode::Full);

        // Verify RH reverse-Z `rr::View` -> `Lens` recovers exact camera-relative 3D point `(x, y, -dist)`.
        let near = 0.1f32;
        let far = 1000.0f32;
        let p22 = near / (far - near);
        let p32 = near * far / (far - near);
        let view = rr::View::for_rtao_test(
            [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ],
            [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, p22, -1.0],
                [0.0, 0.0, p32, 0.0],
            ],
            [0.0, 0.0],
        );
        let lens = Lens::from_rr_view(&view, [1920, 1080]).expect("valid RH reverse-Z lens");
        assert!(lens.depth_inverted);
        // Forward center ray must point along `-Z` (`[0, 0, -1]`) in RH world coordinates.
        assert_eq!(lens.rays[2], [0.0, 0.0, -1.0]);
        // At dist = 10.0m, reverse-Z depth is `d = -p22 + p32 / 10.0`, and `LinearZ(d) = depth_num / (depth_mul * d + depth_add)` == 10.0!
        let d = -p22 + p32 / 10.0;
        let lin_z = lens.depth[0] / (lens.depth[1] * d + lens.depth[2]);
        assert!((lin_z - 10.0).abs() < 1e-4, "expected 10.0m, got {lin_z}");

        let words = pack_frame_words(&lens, [1920, 1080], 5, 1.5, 0.75, 4);
        assert_eq!(words[20], 1920);
        assert_eq!(words[21], 1080);
        assert_eq!(words[22], 5);
        assert_ne!(words[23] & DEPTH_INVERTED, 0);
        assert_ne!(words[23] & AO_SR_HISTORY, 0);
        assert_eq!(words[47], CONTACT_MASK);
        assert_eq!(words[50], 960);
        assert_eq!(words[51], 540);
        assert_eq!([words[52], words[53]], BLOCK_OFFSETS[1]);

        // Live controls clamp cleanly and restore defaults.
        let prev_mode = mode();
        let prev_r = radius();
        let prev_s = strength();
        set_mode(Mode::Half);
        assert_eq!(mode(), Mode::Half);
        assert!(enabled());
        set_mode(Mode::Full);
        assert_eq!(mode(), Mode::Full);
        set_radius(99.0);
        assert_eq!(radius(), MAX_RADIUS);
        set_radius(0.01);
        assert_eq!(radius(), MIN_RADIUS);
        set_strength(2.5);
        assert_eq!(strength(), 1.0);
        set_mode(prev_mode);
        set_radius(prev_r);
        set_strength(prev_s);
    }

    #[test]
    fn wave13c_rtao_all_three_psos_compile_and_execute_with_zero_d3d_debug_errors() {
        let Some(gpu) = Gpu::get() else { return };
        if device_supports_rtao(&gpu.device).is_err() {
            return;
        }
        let mut st = State::new(&gpu.device).expect("all 3 RTAO DXIL PSOs + heap + upload ring must compile");
        let size = [64u32, 64u32];
        let depth = make_committed_tex(&gpu.device, size, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE).expect("depth");
        let normal = make_committed_tex(&gpu.device, size, DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_NONE).expect("normal");
        let diffuse = make_committed_tex(&gpu.device, size, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS).expect("diffuse");

        // Build a real empty DXR 1.1 TLAS on live RX 6950 XT so `TraceRayInline` executes against valid HW BVH!
        let dev5: ID3D12Device5 = gpu.device.cast().expect("ID3D12Device5");
        let inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
            Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
            NumDescs: 0,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { InstanceDescs: 0 },
        };
        let mut prebuild = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        unsafe { dev5.GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut prebuild) };
        let tlas_bytes = prebuild.ResultDataMaxSizeInBytes.max(256).next_multiple_of(256);
        let scratch_bytes = prebuild.ScratchDataSizeInBytes.max(256).next_multiple_of(256);
        let tlas = make_committed_buffer(
            &gpu.device,
            D3D12_HEAP_TYPE_DEFAULT,
            tlas_bytes,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS | D3D12_RESOURCE_FLAG_RAYTRACING_ACCELERATION_STRUCTURE,
        )
        .expect("tlas resource");
        let scratch = make_committed_buffer(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, scratch_bytes, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS).expect("scratch");
        let tlas_va = unsafe { tlas.GetGPUVirtualAddress() };
        let scratch_va = unsafe { scratch.GetGPUVirtualAddress() };

        let near = 0.1f32;
        let far = 1000.0f32;
        let view = rr::View::for_rtao_test(
            [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ],
            [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, near / (far - near), -1.0],
                [0.0, 0.0, near * far / (far - near), 0.0],
            ],
            [0.0, 0.0],
        );
        let lens = Lens::from_rr_view(&view, size).expect("lens");

        gpu.run(|list| {
            let build = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                DestAccelerationStructureData: tlas_va,
                Inputs: inputs,
                SourceAccelerationStructureData: 0,
                ScratchAccelerationStructureData: scratch_va,
            };
            unsafe { list.BuildRaytracingAccelerationStructure(&build, None) };
            let gb = D3D12_GLOBAL_BARRIER {
                SyncBefore: D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE,
                SyncAfter: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                AccessBefore: D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE,
                AccessAfter: D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ,
            };
            let group = D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_GLOBAL,
                NumBarriers: 1,
                Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &gb },
            };
            unsafe { list.Barrier(&[group]) };

            // Execute BOTH Half-Res (`pt_ao_trace` + `pt_ao_apply`) and Full-Res (`pt_standalone_ao`) on live RX 6950 XT!
            st.record(
                &gpu.device,
                list,
                Mode::Half,
                &depth,
                DXGI_FORMAT_R32_FLOAT,
                &normal,
                DXGI_FORMAT_R8G8B8A8_UNORM,
                &diffuse,
                DXGI_FORMAT_R16G16B16A16_FLOAT,
                [D3D12_BARRIER_LAYOUT_COMMON; 3],
                tlas_va,
                &lens,
                size,
                1,
            )
            .expect("half-res RTAO dispatch");
            st.record(
                &gpu.device,
                list,
                Mode::Full,
                &depth,
                DXGI_FORMAT_R32_FLOAT,
                &normal,
                DXGI_FORMAT_R8G8B8A8_UNORM,
                &diffuse,
                DXGI_FORMAT_R16G16B16A16_FLOAT,
                [D3D12_BARRIER_LAYOUT_COMMON; 3],
                tlas_va,
                &lens,
                size,
                2,
            )
            .expect("full-res RTAO dispatch");
        });

        // Also verify `State::record` honors per-texture `DIRECT_QUEUE_COMMON` home layouts when invoked directly on `near` targets.
        let depth_near =
            make_committed_tex_in(&gpu.device, size, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COMMON)
                .expect("near depth");
        let normal_near = make_committed_tex_in(
            &gpu.device,
            size,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COMMON,
        )
        .expect("near normal");
        let homes_near = [D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COMMON, D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COMMON, D3D12_BARRIER_LAYOUT_COMMON];
        gpu.run(|list| {
            st.record(&gpu.device, list, Mode::Half, &depth_near, DXGI_FORMAT_R32_FLOAT, &normal_near, DXGI_FORMAT_R8G8B8A8_UNORM, &diffuse, DXGI_FORMAT_R16G16B16A16_FLOAT, homes_near, tlas_va, &lens, size, 3)
                .expect("half-res RTAO with near homes");
            st.record(&gpu.device, list, Mode::Full, &depth_near, DXGI_FORMAT_R32_FLOAT, &normal_near, DXGI_FORMAT_R8G8B8A8_UNORM, &diffuse, DXGI_FORMAT_R16G16B16A16_FLOAT, homes_near, tlas_va, &lens, size, 4)
                .expect("full-res RTAO with near homes");
        });

        let said = gpu.complaints();
        assert!(said.is_empty(), "D3D12 debug complaints in RTAO full+half passes: {}", said.join(" | "));
    }
}
