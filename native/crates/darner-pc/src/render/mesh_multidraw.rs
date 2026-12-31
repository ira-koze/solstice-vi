//! Native D3D12 Multidraw (`ExecuteIndirect` batching of consecutive compatible direct `Work::Groups`
//! mesh draws and zero-copy coalescing of strided `Work::Indirect { kind: 0 | 1 | 3 }` draw runs).
//!
//! Batches consecutive draws on the same open Direct command list that share
//! `(PSO, RootSignature, RenderTargets, FixedState, DescriptorTables/RootViews)` into a single
//! `ID3D12GraphicsCommandList::ExecuteIndirect` call:
//! - **Direct `Work::Groups` (all constants identical across items)**: 12-byte `[DispatchMesh(count, 1, 1)]`
//!   records using `Renderer::signatures[3]` (zero extra command signature objects).
//! - **Direct `Work::Groups` (up to 2 root-constant blocks captured, e.g. MS + PS; at most 1 block varies)**:
//!   binds invariant constant block(s) once and emits a cached `[CONSTANT(param, 0, n_words), DISPATCH_MESH]`
//!   `ID3D12CommandSignature` per `(root_sig, param, n_words)`.
//! - **Zero-copy `Work::Indirect { kind: 0 | 1 | 3 }` runs**: coalesces consecutive indirect draws
//!   (`DrawInstanced` 16B+, `DrawIndexedInstanced` 20B+, `DispatchMesh` 12B+) in the same argument buffer
//!   with constant 4-byte-aligned stride (`min_stride..=256`, strictly within `BufferWidth`) into a single
//!   `ExecuteIndirect(sig, count, &buffer, start, None, 0)` with zero CPU upload copies.
//! - **Singletons (`len == 1`)** emit plain `DispatchMesh` / `ExecuteIndirect(..., 1, ...)` with zero upload overhead.
//!
//! Zero shader modifications required; live-toggleable via [`super::bisect::mesh_multidraw`] (`DARNER_MESH_MULTIDRAW=0` disables).
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::views::Mapped;
use crate::d3d::err;

/// Maximum consecutive draws merged into a single `ExecuteIndirect` call.
const MAX_BATCH: usize = 256;
/// Wave 32: maximum captured constant/CBV blocks per direct draw (e.g. up to 2 direct `stage.cbvs` + MS/VS + PS `stage.words`).
pub(crate) const MAX_CONST_BLOCKS: usize = 4;
/// Maximum byte stride coalesced for strided zero-copy `Work::Indirect` runs (4-byte aligned, bounds-checked).
const MAX_INDIRECT_STRIDE: u64 = 4096;
/// Upload ring chunk size (2 MiB) and GPU frame-retirement delay (matches `darner-pc` `FRAMES`).
const CHUNK_BYTES: u64 = 2 << 20;
const RETIRE_FRAMES: u64 = 6;
const MAX_IDLE_CHUNKS: usize = 4;

/// Minimum argument size in bytes for `Work::Indirect { kind }` (`0` = Draw, `1` = DrawIndexed, `3` = DispatchMesh).
#[inline]
pub(crate) const fn indirect_min_stride(kind: usize) -> u32 {
    match kind {
        0 => 16,
        1 => 20,
        3 => 12,
        _ => 12,
    }
}

#[inline]
const fn indirect_arg_type(kind: usize) -> Option<D3D12_INDIRECT_ARGUMENT_TYPE> {
    match kind {
        0 => Some(D3D12_INDIRECT_ARGUMENT_TYPE_DRAW),
        1 => Some(D3D12_INDIRECT_ARGUMENT_TYPE_DRAW_INDEXED),
        3 => Some(D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH),
        _ => None,
    }
}

#[derive(Default)]
struct UploadChunks {
    open: Option<(std::sync::Arc<Mapped>, u64)>,
    used: VecDeque<(u64, std::sync::Arc<Mapped>)>,
    free: Vec<std::sync::Arc<Mapped>>,
}

/// Shared upload-ring and cached command-signature pool owned by [`super::recorder::Renderer`].
pub(crate) struct MultidrawPool {
    device: ID3D12Device,
    chunks: Mutex<UploadChunks>,
    /// Cached `[CONSTANT(param, 0, count), DRAW|DRAW_INDEXED|DISPATCH_MESH]` command signatures keyed by `(root_sig, kind, param, count)`.
    signatures: Mutex<HashMap<(usize, usize, u32, u32), Option<ID3D12CommandSignature>>>,
    /// Cached `[CONSTANT_BUFFER_VIEW(param), DRAW|DRAW_INDEXED|DISPATCH_MESH]` command signatures keyed by `(root_sig, kind, param)`.
    cbv_signatures: Mutex<HashMap<(usize, usize, u32), Option<ID3D12CommandSignature>>>,
    strided_signatures: Mutex<HashMap<(usize, u32), Option<ID3D12CommandSignature>>>,
    frame: AtomicU64,
}

// SAFETY: D3D12 device, command signatures, and mapped upload buffers are free-threaded; pool state is mutex-guarded.
unsafe impl Send for MultidrawPool {}
// SAFETY: as above.
unsafe impl Sync for MultidrawPool {}

impl MultidrawPool {
    pub(crate) fn new(device: &ID3D12Device) -> Self {
        Self {
            device: device.clone(),
            chunks: Mutex::default(),
            signatures: Mutex::default(),
            cbv_signatures: Mutex::default(),
            strided_signatures: Mutex::default(),
            frame: AtomicU64::new(0),
        }
    }

    pub(crate) fn frame(&self) {
        let now = self.frame.fetch_add(1, Relaxed) + 1;
        let mut gone = Vec::new();
        let mut c = self.chunks.lock().unwrap_or_else(|e| e.into_inner());
        while c.used.front().is_some_and(|(since, _)| since + RETIRE_FRAMES <= now) {
            let (_, m) = c.used.pop_front().expect("just seen");
            if m.bytes == CHUNK_BYTES && c.free.len() < MAX_IDLE_CHUNKS {
                c.free.push(m);
            } else {
                gone.push(m);
            }
        }
        drop(c);
        drop(gone);
    }

    /// Allocates `bytes` aligned to 16 bytes from the persistent mapped upload ring.
    pub(crate) fn alloc(&self, bytes: u64) -> Result<(std::sync::Arc<Mapped>, u64), String> {
        let now = self.frame.load(Relaxed);
        let mut c = self.chunks.lock().unwrap_or_else(|e| e.into_inner());
        if bytes > CHUNK_BYTES {
            let m = std::sync::Arc::new(Mapped::named(&self.device, bytes.next_multiple_of(65536), "mesh multidraw large")?);
            c.used.push_back((now, m.clone()));
            return Ok((m, 0));
        }
        if let Some((m, used)) = &mut c.open {
            let at = used.next_multiple_of(16);
            if at + bytes <= CHUNK_BYTES {
                *used = at + bytes;
                return Ok((m.clone(), at));
            }
        }
        let next = match c.free.pop() {
            Some(m) => m,
            None => std::sync::Arc::new(Mapped::named(&self.device, CHUNK_BYTES, "mesh multidraw ring")?),
        };
        if let Some((full, _)) = c.open.replace((next.clone(), bytes)) {
            c.used.push_back((now, full));
        }
        Ok((next, 0))
    }

    /// Returns a cached `[CONSTANT(param, 0, count), DRAW|DRAW_INDEXED|DISPATCH_MESH]` command signature for `(root_sig, kind)`.
    pub(crate) fn constant_draw_sig(&self, root_sig: &ID3D12RootSignature, kind: usize, param: u32, count: u32) -> Option<ID3D12CommandSignature> {
        let arg_type = indirect_arg_type(kind)?;
        if count == 0 || count > 64 {
            return None;
        }
        let key = (root_sig.as_raw() as usize, kind, param, count);
        let mut map = self.signatures.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = map.get(&key) {
            return existing.clone();
        }
        let sig = create_constant_draw_signature(&self.device, root_sig, arg_type, indirect_min_stride(kind), param, count)
            .inspect_err(|why| tracing::warn!(kind, param, count, why, "mesh multidraw: command signature unavailable"))
            .ok();
        if map.len() < 1024 {
            map.insert(key, sig.clone());
        }
        sig
    }

    /// Returns a cached `[CONSTANT_BUFFER_VIEW(param), DRAW|DRAW_INDEXED|DISPATCH_MESH]` command signature
    /// for Unified 3-RS `WordsAt::View` direct multidraw batching (`ByteStride = (8 + arg_bytes).next_multiple_of(8)`).
    pub(crate) fn cbv_draw_sig(&self, root_sig: &ID3D12RootSignature, kind: usize, param: u32) -> Option<ID3D12CommandSignature> {
        let arg_type = indirect_arg_type(kind)?;
        let key = (root_sig.as_raw() as usize, kind, param);
        let mut map = self.cbv_signatures.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = map.get(&key) {
            return existing.clone();
        }
        let sig = create_cbv_draw_signature(&self.device, root_sig, arg_type, indirect_min_stride(kind), param)
            .inspect_err(|why| tracing::warn!(kind, param, why, "mesh multidraw: CBV command signature unavailable"))
            .ok();
        if map.len() < 256 {
            map.insert(key, sig.clone());
        }
        sig
    }

    /// Backwards-compatible helper for `[CONSTANT(param, 0, count), DISPATCH_MESH]`.
    #[cfg(test)]
    pub(crate) fn constant_dispatch_sig(&self, root_sig: &ID3D12RootSignature, param: u32, count: u32) -> Option<ID3D12CommandSignature> {
        self.constant_draw_sig(root_sig, 3, param, count)
    }

    /// Returns a cached single-argument indirect command signature for `(kind, stride)` (`stride >= min_stride`, 4B-aligned).
    pub(crate) fn strided_indirect_sig(&self, kind: usize, stride: u32) -> Option<ID3D12CommandSignature> {
        let arg_type = indirect_arg_type(kind)?;
        let min = indirect_min_stride(kind);
        if stride < min || u64::from(stride) > MAX_INDIRECT_STRIDE || !stride.is_multiple_of(4) {
            return None;
        }
        let key = (kind, stride);
        let mut map = self.strided_signatures.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = map.get(&key) {
            return existing.clone();
        }
        let sig = create_strided_indirect_signature(&self.device, arg_type, stride)
            .inspect_err(|why| tracing::warn!(kind, stride, why, "mesh multidraw: strided indirect signature unavailable"))
            .ok();
        if map.len() < 128 {
            map.insert(key, sig.clone());
        }
        sig
    }
}

/// Builds a D3D12 command signature `[CONSTANT(param, 0, count), arg_type]` with stride `count * 4 + arg_bytes`.
pub(crate) fn create_constant_draw_signature(
    device: &ID3D12Device,
    root_sig: &ID3D12RootSignature,
    arg_type: D3D12_INDIRECT_ARGUMENT_TYPE,
    arg_bytes: u32,
    param: u32,
    count: u32,
) -> Result<ID3D12CommandSignature, String> {
    let args = [
        D3D12_INDIRECT_ARGUMENT_DESC {
            Type: D3D12_INDIRECT_ARGUMENT_TYPE_CONSTANT,
            Anonymous: D3D12_INDIRECT_ARGUMENT_DESC_0 {
                Constant: D3D12_INDIRECT_ARGUMENT_DESC_0_1 {
                    RootParameterIndex: param,
                    DestOffsetIn32BitValues: 0,
                    Num32BitValuesToSet: count,
                },
            },
        },
        D3D12_INDIRECT_ARGUMENT_DESC {
            Type: arg_type,
            ..Default::default()
        },
    ];
    let desc = D3D12_COMMAND_SIGNATURE_DESC {
        ByteStride: count * 4 + arg_bytes,
        NumArgumentDescs: args.len() as u32,
        pArgumentDescs: args.as_ptr(),
        NodeMask: 0,
    };
    let mut out: Option<ID3D12CommandSignature> = None;
    // SAFETY: `args` and `desc` live for the call; `root_sig` matches the pipeline currently bound.
    unsafe { device.CreateCommandSignature(&desc, Some(root_sig), &mut out) }.map_err(err("mesh multidraw command signature"))?;
    out.ok_or_else(|| "mesh multidraw: null command signature".into())
}

/// Builds a D3D12 command signature `[CONSTANT_BUFFER_VIEW(param), arg_type]` with 8-byte-aligned stride
/// `(8 + arg_bytes).next_multiple_of(8)` so every 64-bit GPU VA is naturally aligned.
pub(crate) fn create_cbv_draw_signature(
    device: &ID3D12Device,
    root_sig: &ID3D12RootSignature,
    arg_type: D3D12_INDIRECT_ARGUMENT_TYPE,
    arg_bytes: u32,
    param: u32,
) -> Result<ID3D12CommandSignature, String> {
    let args = [
        D3D12_INDIRECT_ARGUMENT_DESC {
            Type: D3D12_INDIRECT_ARGUMENT_TYPE_CONSTANT_BUFFER_VIEW,
            Anonymous: D3D12_INDIRECT_ARGUMENT_DESC_0 {
                ConstantBufferView: D3D12_INDIRECT_ARGUMENT_DESC_0_2 { RootParameterIndex: param },
            },
        },
        D3D12_INDIRECT_ARGUMENT_DESC {
            Type: arg_type,
            ..Default::default()
        },
    ];
    let desc = D3D12_COMMAND_SIGNATURE_DESC {
        ByteStride: (8 + arg_bytes).next_multiple_of(8),
        NumArgumentDescs: args.len() as u32,
        pArgumentDescs: args.as_ptr(),
        NodeMask: 0,
    };
    let mut out: Option<ID3D12CommandSignature> = None;
    // SAFETY: `args` and `desc` live for the call; `root_sig` matches the pipeline currently bound.
    unsafe { device.CreateCommandSignature(&desc, Some(root_sig), &mut out) }.map_err(err("mesh multidraw CBV command signature"))?;
    out.ok_or_else(|| "mesh multidraw: null CBV command signature".into())
}

/// Builds a single-argument D3D12 command signature with custom `ByteStride` (`>= arg size`, 4-byte aligned).
pub(crate) fn create_strided_indirect_signature(
    device: &ID3D12Device,
    arg_type: D3D12_INDIRECT_ARGUMENT_TYPE,
    stride: u32,
) -> Result<ID3D12CommandSignature, String> {
    let arg = D3D12_INDIRECT_ARGUMENT_DESC { Type: arg_type, ..Default::default() };
    let desc = D3D12_COMMAND_SIGNATURE_DESC {
        ByteStride: stride,
        NumArgumentDescs: 1,
        pArgumentDescs: &arg,
        NodeMask: 0,
    };
    let mut out: Option<ID3D12CommandSignature> = None;
    // SAFETY: `arg` and `desc` live for the call; single draw/dispatch argument requires no root signature.
    unsafe { device.CreateCommandSignature(&desc, None, &mut out) }.map_err(err("mesh multidraw strided signature"))?;
    out.ok_or_else(|| "mesh multidraw: null strided signature".into())
}

/// Captured root-constant or root-CBV block for one shader binding (up to [`MAX_CONST_BLOCKS`] per graphics draw),
/// supporting inline 32-bit root constants (`is_view == false`), Unified 3-RS `WordsAt::View` CBVs (`is_view == true, len > 0`),
/// and direct `stage.cbvs` root CBVs (`is_view == true, len == 0`, matched directly by `cbv_va`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct ConstBlock {
    pub(crate) param: u32,
    pub(crate) len: u32,
    pub(crate) is_view: bool,
    pub(crate) cbv_va: u64,
    pub(crate) words: [u32; 64],
}

impl Default for ConstBlock {
    fn default() -> Self {
        Self { param: 0, len: 0, is_view: false, cbv_va: 0, words: [0; 64] }
    }
}

impl ConstBlock {
    pub(crate) fn new(param: u32, slice: &[u32]) -> Self {
        let mut words = [0u32; 64];
        let len = slice.len().min(64);
        words[..len].copy_from_slice(&slice[..len]);
        Self { param, len: len as u32, is_view: false, cbv_va: 0, words }
    }

    pub(crate) fn view(param: u32, slice: &[u32], cbv_va: u64) -> Self {
        let mut words = [0u32; 64];
        let len = slice.len().min(64);
        words[..len].copy_from_slice(&slice[..len]);
        Self { param, len: len as u32, is_view: true, cbv_va, words }
    }

    #[inline]
    pub(crate) fn layout_key(&self) -> (u32, u32) {
        (self.param, self.len | if self.is_view { 0x8000_0000 } else { 0 })
    }

    #[inline]
    pub(crate) fn slice(&self) -> &[u32] {
        &self.words[..self.len as usize]
    }

    /// True when two captured blocks carry identical bound values (by `cbv_va` for direct `stage.cbvs`,
    /// or by dword payload for inline constants and `WordsAt::View` blocks).
    #[inline]
    pub(crate) fn same_value(&self, other: &Self) -> bool {
        if self.is_view && self.len == 0 {
            self.cbv_va == other.cbv_va
        } else {
            self.slice() == other.slice()
        }
    }
}

/// O(1) compatibility snapshot for batching consecutive draws on the same open command list.
/// Wave 32: `state_gen` monotonically advances on every actual graphics state mutation (PSO, RS, RTs,
/// viewport/scissor/blend/stencil/bounds/topology, VB/IB, or non-captured root parameter), eliminating
/// three per-draw FNV hash loops across 11,000+ draws/frame!
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BatchKey {
    pub(crate) pso: usize,
    pub(crate) root_sig: usize,
    pub(crate) draw_kind: u8,
    pub(crate) state_gen: u64,
    /// Layout signature of captured constant/CBV blocks `[(param, len|is_view); MAX_CONST_BLOCKS]` (`(u32::MAX, 0)` = unused).
    pub(crate) const_layout: [(u32, u32); MAX_CONST_BLOCKS],
}

/// Direct draw geometry payload batched via `ExecuteIndirect` (`DrawInstanced`, `DrawIndexedInstanced`, or `DispatchMesh`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DirectDraw {
    Vertices { count: u32, instances: u32, first: u32 },
    Indices { count: u32, instances: u32, first: u32, base: i32 },
    Groups { count: u32 },
}

impl DirectDraw {
    #[inline]
    pub(crate) const fn kind(self) -> usize {
        match self {
            Self::Vertices { .. } => 0,
            Self::Indices { .. } => 1,
            Self::Groups { .. } => 3,
        }
    }

    #[inline]
    const fn arg_dwords(self) -> usize {
        (indirect_min_stride(self.kind()) / 4) as usize
    }

    #[inline]
    unsafe fn write_args(self, dst: *mut u32) {
        // SAFETY: caller allocated `self.arg_dwords()` dwords at `dst`.
        unsafe {
            match self {
                Self::Vertices { count, instances, first } => {
                    dst.write(count);
                    dst.add(1).write(instances);
                    dst.add(2).write(first);
                    dst.add(3).write(0);
                }
                Self::Indices { count, instances, first, base } => {
                    dst.write(count);
                    dst.add(1).write(instances);
                    dst.add(2).write(first);
                    dst.add(3).write(base as u32);
                    dst.add(4).write(0);
                }
                Self::Groups { count } => {
                    dst.write(count);
                    dst.add(1).write(1);
                    dst.add(2).write(1);
                }
            }
        }
    }

    #[inline]
    unsafe fn emit_direct(self, list: &ID3D12GraphicsCommandList7) {
        // SAFETY: caller bound compatible graphics state on `list`.
        unsafe {
            match self {
                Self::Vertices { count, instances, first } => list.DrawInstanced(count, instances, first, 0),
                Self::Indices { count, instances, first, base } => list.DrawIndexedInstanced(count, instances, first, base, 0),
                Self::Groups { count } => list.DispatchMesh(count, 1, 1),
            }
        }
    }
}

/// One queued direct draw item (`Vertices`, `Indices`, or `Groups`).
#[derive(Clone, Debug)]
struct Item {
    draw: DirectDraw,
    blocks: [ConstBlock; MAX_CONST_BLOCKS],
    block_count: u8,
}

/// Outcome of flushing a [`MeshBatcher`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Flushed {
    /// Total draws emitted in this flush.
    pub(crate) draws: u64,
    /// Number of draws merged via multi-draw `ExecuteIndirect` (`0` for singletons or fallback).
    pub(crate) batched_draws: u64,
    /// `1` if an `ExecuteIndirect` multi-draw call (`count >= 2`) was emitted, `0` otherwise.
    pub(crate) batches: u64,
    /// Whether graphics root-constant state on the command list was modified (caller must clear cached constant blocks).
    pub(crate) dirtied_constants: bool,
    /// Bitmask of graphics root-CBV parameter indices modified during flush (caller must clear `sets[0].valid` bits).
    pub(crate) dirtied_cbv_mask: u64,
}

/// Zero-copy strided indirect draw run (`kind` in `{0, 1, 3}`) coalesced directly from the title's own argument buffer.
/// Wave 22: holds zero owned COM handles; [`MeshBatcher::indirect_buf`] caches the active `Space` window resource so
/// 1.55B indirect singletons incur 0 COM `AddRef`/`Release` atomic operations per draw!
#[derive(Clone, Copy)]
struct IndirectRun {
    kind: usize,
    raw: usize,
    buf_width: u64,
    start: u64,
    /// Locked byte stride (`0` while `count == 1` until a second draw fixes `min_stride..=4096`).
    stride: u32,
    count: u32,
}

/// Per-recorder multidraw batcher (handles both direct `Work::Groups` and strided zero-copy `Work::Indirect { kind: 0 | 1 | 3 }`).
#[derive(Default)]
pub(crate) struct MeshBatcher {
    key: Option<BatchKey>,
    root_sig: Option<ID3D12RootSignature>,
    items: Vec<Item>,
    /// Which of the up-to-2 captured `ConstBlock` slots varies across `items` (`None` while all items match `items[0]`).
    varying_slot: Option<usize>,
    indirect: Option<IndirectRun>,
    /// Cached `(raw_ptr, ID3D12Resource)` for [`Self::indirect`], avoiding COM `AddRef`/`Release` on same-window draws.
    indirect_buf: Option<(usize, ID3D12Resource)>,
}

impl MeshBatcher {
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.items.is_empty() && self.indirect.is_none()
    }

    /// True if a queued direct mesh batch holds deferred root-constant/CBV writes that have not been bound to the command list yet.
    #[inline]
    pub(crate) fn has_deferred_constants(&self) -> bool {
        self.items.first().is_some_and(|it| it.block_count > 0)
    }

    /// Reuses an already-uploaded `WordsAt::View` CBV GPU VA when `slot` matches `items[0]` (saves 256 B upload per invariant stage).
    #[inline]
    pub(crate) fn matching_view_va(&self, slot: usize, param: u32, words: &[u32]) -> Option<u64> {
        let first = self.items.first()?;
        if slot >= first.block_count as usize {
            return None;
        }
        let b = &first.blocks[slot];
        (b.is_view && b.len > 0 && b.param == param && b.slice() == words).then_some(b.cbv_va)
    }

    /// Appends a direct draw if compatible with the current batch; returns `false`
    /// if the caller should flush the existing batch first (incompatible key, >1 varying constant block, active indirect run, or batch full).
    pub(crate) fn can_append(&self, key: &BatchKey, blocks: &[ConstBlock]) -> bool {
        if self.indirect.is_some() {
            return false;
        }
        if self.items.is_empty() {
            return true;
        }
        if self.items.len() >= MAX_BATCH || self.key.as_ref() != Some(key) {
            return false;
        }
        let first = &self.items[0];
        let count = first.block_count as usize;
        if blocks.len() != count {
            return false;
        }
        let mut diff_slot = self.varying_slot;
        for (i, b) in blocks.iter().enumerate() {
            let fb = &first.blocks[i];
            if b.param != fb.param || b.len != fb.len || b.is_view != fb.is_view {
                return false;
            }
            if !b.same_value(fb) {
                match diff_slot {
                    None => diff_slot = Some(i),
                    Some(slot) if slot == i => {}
                    Some(_) => return false,
                }
            }
        }
        true
    }

    /// Returns the indirect byte stride that would be used if `offset` were appended to the pending indirect run.
    /// Returns `None` when no indirect run is pending or `offset` does not advance past `run.start`.
    pub(crate) fn pending_indirect_stride(&self, offset: u64) -> Option<u64> {
        let run = self.indirect.as_ref()?;
        if run.count == 1 {
            offset.checked_sub(run.start)
        } else {
            Some(u64::from(run.stride))
        }
    }

    /// Returns `true` if a `Work::Indirect { kind }` draw in `buffer` at `offset` can coalesce zero-copy into the pending run.
    pub(crate) fn can_append_indirect(&self, key: &BatchKey, kind: usize, buffer: &ID3D12Resource, buf_width: u64, offset: u64) -> bool {
        if !self.items.is_empty() || indirect_arg_type(kind).is_none() {
            return false;
        }
        let Some(run) = &self.indirect else {
            return true;
        };
        if (run.count as usize) >= MAX_BATCH
            || run.kind != kind
            || self.key.as_ref() != Some(key)
            || run.raw != buffer.as_raw() as usize
        {
            return false;
        }
        let min = u64::from(indirect_min_stride(kind));
        if run.count == 1 {
            let Some(diff) = offset.checked_sub(run.start) else { return false };
            diff >= min
                && diff <= MAX_INDIRECT_STRIDE
                && diff.is_multiple_of(4)
                && offset.checked_add(diff).is_some_and(|end| end <= buf_width)
        } else {
            let stride = u64::from(run.stride);
            run.start.checked_add(u64::from(run.count) * stride) == Some(offset)
                && offset.checked_add(stride).is_some_and(|end| end <= run.buf_width)
        }
    }

    /// Pushes a compatible direct draw (`Vertices`, `Indices`, or `Groups`) into the pending batch.
    pub(crate) fn push(&mut self, key: BatchKey, root_sig: Option<&ID3D12RootSignature>, draw: DirectDraw, blocks: &[ConstBlock]) {
        let mut arr = [ConstBlock::default(); MAX_CONST_BLOCKS];
        let n = blocks.len().min(MAX_CONST_BLOCKS);
        arr[..n].copy_from_slice(&blocks[..n]);
        if self.items.is_empty() {
            self.key = Some(key);
            self.root_sig = root_sig.cloned();
            self.varying_slot = None;
        } else if self.varying_slot.is_none() {
            let first = &self.items[0];
            for (i, b) in arr.iter().take(n).enumerate() {
                if !b.same_value(&first.blocks[i]) {
                    self.varying_slot = Some(i);
                    break;
                }
            }
        }
        self.items.push(Item { draw, blocks: arr, block_count: n as u8 });
    }

    /// Pushes a compatible zero-copy `Work::Indirect` draw into the pending indirect run.
    pub(crate) fn push_indirect(&mut self, key: BatchKey, kind: usize, buffer: &ID3D12Resource, buf_width: u64, offset: u64) {
        if let Some(run) = &mut self.indirect {
            if run.count == 1 {
                run.stride = (offset - run.start) as u32;
            }
            run.count += 1;
        } else {
            let raw = buffer.as_raw() as usize;
            if self.indirect_buf.as_ref().is_none_or(|(cached_raw, _)| *cached_raw != raw) {
                self.indirect_buf = Some((raw, buffer.clone()));
            }
            self.key = Some(key);
            self.root_sig = None;
            self.varying_slot = None;
            self.indirect = Some(IndirectRun {
                kind,
                raw,
                buf_width,
                start: offset,
                stride: indirect_min_stride(kind),
                count: 1,
            });
        }
    }

    /// Discards queued items without emitting (e.g. aborted list).
    pub(crate) fn clear(&mut self) {
        self.items.clear();
        self.indirect = None;
        self.indirect_buf = None;
        self.key = None;
        self.root_sig = None;
        self.varying_slot = None;
    }

    /// Flushes all queued draws into `list` (emitting plain `DispatchMesh` for direct singletons,
    /// `ExecuteIndirect` for `>= 2` direct draws, or zero-copy `ExecuteIndirect(count)` for indirect runs).
    pub(crate) fn flush(
        &mut self,
        list: &ID3D12GraphicsCommandList7,
        pool: &MultidrawPool,
        plain_sigs: &[ID3D12CommandSignature; 4],
    ) -> Flushed {
        if let Some(run) = self.indirect.take() {
            self.key = None;
            self.root_sig = None;
            self.varying_slot = None;
            let Some((_, buffer)) = self.indirect_buf.as_ref().filter(|(raw, _)| *raw == run.raw) else {
                return Flushed::default();
            };
            let min = indirect_min_stride(run.kind);
            if run.count == 1 || run.stride == min {
                // SAFETY: caller validated live `Space` buffer covering `run.count * min` bytes at `run.start` and bound compatible state.
                unsafe { list.ExecuteIndirect(&plain_sigs[run.kind], run.count, buffer, run.start, None, 0) };
                let batched = if run.count >= 2 { u64::from(run.count) } else { 0 };
                return Flushed { draws: u64::from(run.count), batched_draws: batched, batches: u64::from(run.count >= 2), dirtied_constants: false, dirtied_cbv_mask: 0 };
            }
            if let Some(sig) = pool.strided_indirect_sig(run.kind, run.stride) {
                // SAFETY: `can_append_indirect` verified `run.start + run.count * run.stride <= run.buf_width`.
                unsafe { list.ExecuteIndirect(&sig, run.count, buffer, run.start, None, 0) };
                return Flushed { draws: u64::from(run.count), batched_draws: u64::from(run.count), batches: 1, dirtied_constants: false, dirtied_cbv_mask: 0 };
            }
            // Fallback: emit individual ExecuteIndirect calls using plain signature.
            for i in 0..run.count {
                let at = run.start + u64::from(i) * u64::from(run.stride);
                // SAFETY: each slot was validated individually before queuing.
                unsafe { list.ExecuteIndirect(&plain_sigs[run.kind], 1, buffer, at, None, 0) };
            }
            return Flushed { draws: u64::from(run.count), batched_draws: 0, batches: 0, dirtied_constants: false, dirtied_cbv_mask: 0 };
        }

        let count = self.items.len();
        if count == 0 {
            return Flushed::default();
        }
        let _key = self.key.take();
        let root_sig = self.root_sig.take();
        let varying_slot = self.varying_slot.take();
        let has_consts = self.items[0].block_count > 0;
        let bind_block = |b: &ConstBlock, cbv_mask: &mut u64| unsafe {
            if b.is_view {
                list.SetGraphicsRootConstantBufferView(b.param, b.cbv_va);
                if b.param < 64 {
                    *cbv_mask |= 1u64 << b.param;
                }
            } else if b.len > 0 {
                list.SetGraphicsRoot32BitConstants(b.param, b.len, b.words.as_ptr().cast(), 0);
            }
        };

        // Singleton: plain DrawInstanced / DrawIndexedInstanced / DispatchMesh (zero upload/ExecuteIndirect overhead).
        if count == 1 {
            let item = self.items.pop().expect("len == 1");
            let mut cbv_mask = 0u64;
            // SAFETY: caller bound PSO, root signature, RTs, fixed state, and descriptor arguments.
            unsafe {
                for b in item.blocks.iter().take(item.block_count as usize) {
                    bind_block(b, &mut cbv_mask);
                }
                item.draw.emit_direct(list);
            }
            return Flushed { draws: 1, batched_draws: 0, batches: 0, dirtied_constants: has_consts, dirtied_cbv_mask: cbv_mask };
        }

        let draw_kind = self.items[0].draw.kind();
        let arg_dwords = self.items[0].draw.arg_dwords();
        let arg_bytes = indirect_min_stride(draw_kind);
        let result = if let Some(var_idx) = varying_slot {
            let var_block = self.items[0].blocks[var_idx];
            if var_block.is_view {
                if let Some(rs) = root_sig.as_ref()
                    && let Some(sig) = pool.cbv_draw_sig(rs, draw_kind, var_block.param)
                {
                    let stride = (8 + arg_bytes).next_multiple_of(8) as usize;
                    let bytes = (count as u64) * (stride as u64);
                    match pool.alloc(bytes) {
                        Ok((mapped, offset)) => {
                            let mut cbv_mask = if var_block.param < 64 { 1u64 << var_block.param } else { 0 };
                            // SAFETY: mapped upload buffer holds `count * stride` bytes at 16B-aligned `offset`.
                            unsafe {
                                let first = &self.items[0];
                                for (i, b) in first.blocks.iter().take(first.block_count as usize).enumerate() {
                                    if i != var_idx {
                                        bind_block(b, &mut cbv_mask);
                                    }
                                }
                                let base = (mapped.cpu + offset as usize) as *mut u8;
                                for (i, item) in self.items.iter().enumerate() {
                                    let row = base.add(i * stride);
                                    (row as *mut u64).write(item.blocks[var_idx].cbv_va);
                                    item.draw.write_args(row.add(8) as *mut u32);
                                }
                                std::arch::x86_64::_mm_sfence();
                                list.ExecuteIndirect(&sig, count as u32, &mapped.resource, offset, None, 0);
                            }
                            Flushed { draws: count as u64, batched_draws: count as u64, batches: 1, dirtied_constants: true, dirtied_cbv_mask: cbv_mask }
                        }
                        Err(_) => self.emit_fallback(list, has_consts),
                    }
                } else {
                    self.emit_fallback(list, has_consts)
                }
            } else if var_block.len > 0
                && let Some(rs) = root_sig.as_ref()
                && let Some(sig) = pool.constant_draw_sig(rs, draw_kind, var_block.param, var_block.len)
            {
                let words_per_cmd = var_block.len as usize + arg_dwords;
                let bytes = (count as u64) * (words_per_cmd as u64) * 4;
                match pool.alloc(bytes) {
                    Ok((mapped, offset)) => {
                        let mut cbv_mask = 0u64;
                        // SAFETY: mapped upload buffer holds `count * words_per_cmd` dwords at `offset`.
                        unsafe {
                            // Bind any invariant sibling constant block (e.g. PS constants while VS/MS varies) once before the batch.
                            let first = &self.items[0];
                            for (i, b) in first.blocks.iter().take(first.block_count as usize).enumerate() {
                                if i != var_idx {
                                    bind_block(b, &mut cbv_mask);
                                }
                            }
                            let dst = (mapped.cpu + offset as usize) as *mut u32;
                            let n = var_block.len as usize;
                            for (i, item) in self.items.iter().enumerate() {
                                let row = dst.add(i * words_per_cmd);
                                std::ptr::copy_nonoverlapping(item.blocks[var_idx].words.as_ptr(), row, n);
                                item.draw.write_args(row.add(n));
                            }
                            std::arch::x86_64::_mm_sfence();
                            list.ExecuteIndirect(&sig, count as u32, &mapped.resource, offset, None, 0);
                        }
                        Flushed { draws: count as u64, batched_draws: count as u64, batches: 1, dirtied_constants: true, dirtied_cbv_mask: cbv_mask }
                    }
                    Err(_) => self.emit_fallback(list, has_consts),
                }
            } else {
                self.emit_fallback(list, has_consts)
            }
        } else {
            // Pure Draw/DrawIndexed/DispatchMesh ExecuteIndirect (all captured constant/CBV blocks identical across items).
            let bytes = (count as u64) * (arg_dwords as u64) * 4;
            match pool.alloc(bytes) {
                Ok((mapped, offset)) => {
                    let mut cbv_mask = 0u64;
                    // SAFETY: mapped upload buffer holds at least `bytes` at `offset`.
                    unsafe {
                        let first = &self.items[0];
                        for b in first.blocks.iter().take(first.block_count as usize) {
                            bind_block(b, &mut cbv_mask);
                        }
                        let dst = (mapped.cpu + offset as usize) as *mut u32;
                        for (i, item) in self.items.iter().enumerate() {
                            item.draw.write_args(dst.add(i * arg_dwords));
                        }
                        std::arch::x86_64::_mm_sfence();
                        list.ExecuteIndirect(&plain_sigs[draw_kind], count as u32, &mapped.resource, offset, None, 0);
                    }
                    Flushed { draws: count as u64, batched_draws: count as u64, batches: 1, dirtied_constants: has_consts, dirtied_cbv_mask: cbv_mask }
                }
                Err(_) => self.emit_fallback(list, has_consts),
            }
        };

        self.items.clear();
        result
    }

    fn emit_fallback(&self, list: &ID3D12GraphicsCommandList7, has_consts: bool) -> Flushed {
        let mut cbv_mask = 0u64;
        // SAFETY: caller bound compatible graphics state on `list`.
        unsafe {
            for item in &self.items {
                for b in item.blocks.iter().take(item.block_count as usize) {
                    if b.is_view {
                        list.SetGraphicsRootConstantBufferView(b.param, b.cbv_va);
                        if b.param < 64 {
                            cbv_mask |= 1u64 << b.param;
                        }
                    } else if b.len > 0 {
                        list.SetGraphicsRoot32BitConstants(b.param, b.len, b.words.as_ptr().cast(), 0);
                    }
                }
                item.draw.emit_direct(list);
            }
        }
        Flushed { draws: self.items.len() as u64, batched_draws: 0, batches: 0, dirtied_constants: has_consts, dirtied_cbv_mask: cbv_mask }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::testgpu::Gpu;

    fn test_key(pso: usize, const_layout: [(u32, u32); 2]) -> BatchKey {
        BatchKey {
            pso,
            root_sig: 2,
            draw_kind: 3,
            state_gen: 1,
            const_layout: [const_layout[0], const_layout[1], (u32::MAX, 0), (u32::MAX, 0)],
        }
    }

    #[test]
    fn wave13_mesh_batcher_splits_on_incompatible_key_and_caps_at_max_batch() {
        let mut b = MeshBatcher::default();
        let k1 = test_key(1, [(0, 4), (u32::MAX, 0)]);
        let k2 = test_key(99, [(0, 4), (u32::MAX, 0)]);
        let blk = [ConstBlock::new(0, &[1, 2, 3, 4])];
        assert!(b.can_append(&k1, &blk));
        for i in 0..MAX_BATCH {
            let cur = [ConstBlock::new(0, &[i as u32, 2, 3, 4])];
            assert!(b.can_append(&k1, &cur));
            b.push(k1, None, DirectDraw::Groups { count: i as u32 + 1 }, &cur);
        }
        assert!(!b.can_append(&k1, &blk), "must stop appending at MAX_BATCH");
        assert!(!b.can_append(&k2, &blk), "must reject different PSO key");
        b.clear();
        assert!(b.is_empty());
        assert!(b.can_append(&k2, &blk));
    }

    #[test]
    fn wave15_two_stage_ms_ps_constants_batch_when_only_one_stage_varies() {
        let mut b = MeshBatcher::default();
        let key = test_key(1, [(0, 4), (1, 2)]);
        let ms0 = ConstBlock::new(0, &[10, 20, 30, 40]);
        let ms1 = ConstBlock::new(0, &[11, 21, 31, 41]);
        let ms2 = ConstBlock::new(0, &[12, 22, 32, 42]);
        let ps_same = ConstBlock::new(1, &[0xF, 0]);
        let ps_diff = ConstBlock::new(1, &[0xA, 1]);

        assert!(b.can_append(&key, &[ms0, ps_same]));
        b.push(key, None, DirectDraw::Groups { count: 4 }, &[ms0, ps_same]);
        assert!(b.has_deferred_constants());
        assert_eq!(b.varying_slot, None);

        // MS changes while PS stays identical -> locks varying_slot = Some(0) and batches!
        assert!(b.can_append(&key, &[ms1, ps_same]));
        b.push(key, None, DirectDraw::Groups { count: 8 }, &[ms1, ps_same]);
        assert_eq!(b.varying_slot, Some(0));

        assert!(b.can_append(&key, &[ms2, ps_same]));
        b.push(key, None, DirectDraw::Groups { count: 12 }, &[ms2, ps_same]);
        assert_eq!(b.items.len(), 3);

        // Changing PS too while MS is already varying must split cleanly!
        assert!(!b.can_append(&key, &[ms2, ps_diff]));
        b.clear();
        assert!(!b.has_deferred_constants());
    }

    #[test]
    fn wave13_mesh_multidraw_command_signatures_and_execute_indirect_validate_on_live_gpu() {
        let Some(gpu) = Gpu::get() else { return };
        let pool = MultidrawPool::new(&gpu.device);

        // 1. Plain DISPATCH_MESH command signature (12B stride) + strided signatures (16B mesh, 32B indexed, 24B draw).
        let plain_arg = D3D12_INDIRECT_ARGUMENT_DESC { Type: D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH, ..Default::default() };
        let plain_desc = D3D12_COMMAND_SIGNATURE_DESC { ByteStride: 12, NumArgumentDescs: 1, pArgumentDescs: &plain_arg, NodeMask: 0 };
        let mut plain_sig: Option<ID3D12CommandSignature> = None;
        // SAFETY: plain signature creation.
        unsafe { gpu.device.CreateCommandSignature(&plain_desc, None, &mut plain_sig) }.expect("plain DispatchMesh sig");
        let plain_sig = plain_sig.unwrap();

        let s_mesh16 = pool.strided_indirect_sig(3, 16).expect("16B strided DispatchMesh sig");
        let s_mesh16_b = pool.strided_indirect_sig(3, 16).expect("cached 16B sig");
        assert_eq!(s_mesh16.as_raw(), s_mesh16_b.as_raw());
        let s_idx32 = pool.strided_indirect_sig(1, 32).expect("32B strided DrawIndexed sig");
        let s_draw24 = pool.strided_indirect_sig(0, 24).expect("24B strided Draw sig");
        assert!(pool.strided_indirect_sig(3, 8).is_none(), "below min stride must be rejected");
        assert!(pool.strided_indirect_sig(3, 14).is_none(), "unaligned stride must be rejected");

        // 2. Root signature with 4x 32-bit root constants at parameter 0 + cached [CONSTANT(4), DISPATCH_MESH] signature (28B stride).
        let param = D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER_0 { Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: 4 } },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        };
        let rs_desc = D3D12_ROOT_SIGNATURE_DESC { NumParameters: 1, pParameters: &param, ..Default::default() };
        let root_sig: ID3D12RootSignature = unsafe {
            let mut blob = None;
            D3D12SerializeRootSignature(&rs_desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None).unwrap();
            let blob = blob.unwrap();
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            gpu.device.CreateRootSignature(0, bytes).expect("root sig")
        };
        let sig_a = pool.constant_dispatch_sig(&root_sig, 0, 4).expect("[CONSTANT(4), DISPATCH_MESH] command signature");
        let sig_b = pool.constant_dispatch_sig(&root_sig, 0, 4).expect("cached signature hit");
        assert_eq!(sig_a.as_raw(), sig_b.as_raw(), "command signature must be cached");

        // 3. Allocate & populate indirect argument buffer via MultidrawPool and retire cleanly across frames.
        let (mapped, offset) = pool.alloc(4 * 28).expect("alloc upload ring");
        // SAFETY: mapped buffer holds 4 * 28 bytes at offset.
        unsafe {
            let ptr = (mapped.cpu + offset as usize) as *mut u32;
            for i in 0..4usize {
                ptr.add(i * 7).write(i as u32);
                ptr.add(i * 7 + 4).write(0);
                ptr.add(i * 7 + 5).write(1);
                ptr.add(i * 7 + 6).write(1);
            }
        }
        drop((plain_sig, s_mesh16, s_mesh16_b, s_idx32, s_draw24, sig_a, sig_b, mapped, root_sig));
        for _ in 0..=RETIRE_FRAMES {
            pool.frame();
        }
        let complaints = gpu.complaints();
        assert!(complaints.is_empty(), "D3D12 debug complaints: {}", complaints.join(" | "));
    }

    #[test]
    fn wave14_indirect_mesh_run_coalesces_contiguous_and_strided_slots_and_enforces_buffer_bounds() {
        let Some(gpu) = Gpu::get() else { return };
        let pool = MultidrawPool::new(&gpu.device);
        let (mapped, base_off) = pool.alloc(256).expect("alloc indirect args");
        let width = unsafe { mapped.resource.GetDesc().Width };
        let k1 = test_key(10, [(u32::MAX, 0); 2]);
        let k2 = test_key(11, [(u32::MAX, 0); 2]);

        // 1. Contiguous 12B mesh indirect run.
        let mut b = MeshBatcher::default();
        assert!(b.can_append_indirect(&k1, 3, &mapped.resource, width, base_off));
        b.push_indirect(k1, 3, &mapped.resource, width, base_off);
        assert!(b.can_append_indirect(&k1, 3, &mapped.resource, width, base_off + 12));
        b.push_indirect(k1, 3, &mapped.resource, width, base_off + 12);
        assert!(b.can_append_indirect(&k1, 3, &mapped.resource, width, base_off + 24));
        b.push_indirect(k1, 3, &mapped.resource, width, base_off + 24);
        assert!(!b.can_append_indirect(&k1, 3, &mapped.resource, width, base_off + 48));
        assert!(!b.can_append_indirect(&k2, 3, &mapped.resource, width, base_off + 36));
        assert!(!b.can_append_indirect(&k1, 1, &mapped.resource, width, base_off + 36), "different indirect kind must split");
        assert!(!b.can_append(&k1, &[]), "direct draw must flush indirect run first");
        b.clear();

        // 2. Strided 16B mesh indirect run + strict buffer-width end check.
        assert!(b.can_append_indirect(&k1, 3, &mapped.resource, 48, 0));
        b.push_indirect(k1, 3, &mapped.resource, 48, 0);
        assert!(b.can_append_indirect(&k1, 3, &mapped.resource, 48, 16));
        b.push_indirect(k1, 3, &mapped.resource, 48, 16);
        assert!(b.can_append_indirect(&k1, 3, &mapped.resource, 48, 32));
        b.push_indirect(k1, 3, &mapped.resource, 48, 32);
        // Offset 48 + stride 16 > width 48 -> rejected cleanly!
        assert!(!b.can_append_indirect(&k1, 3, &mapped.resource, 48, 48));
        // Tight buffer width where trailing padding would cross end (width=44, offset=32, stride=16 -> 48 > 44) -> rejected!
        b.clear();
        b.push_indirect(k1, 3, &mapped.resource, 44, 16);
        assert!(!b.can_append_indirect(&k1, 3, &mapped.resource, 44, 32));
        b.clear();

        drop(mapped);
        for _ in 0..=RETIRE_FRAMES {
            pool.frame();
        }
        let complaints = gpu.complaints();
        assert!(complaints.is_empty(), "{}", complaints.join(" | "));
    }

    #[test]
    fn wave15_flush_records_real_d3d12_multidraw_batches_for_direct_and_strided_indirect_with_zero_debug_errors() {
        let Some(gpu) = Gpu::get() else { return };
        let _ = gpu.complaints();
        let pool = MultidrawPool::new(&gpu.device);
        let mk_sig = |ty: D3D12_INDIRECT_ARGUMENT_TYPE, stride: u32| -> ID3D12CommandSignature {
            create_strided_indirect_signature(&gpu.device, ty, stride).expect("plain sig")
        };
        let plain_sigs = [
            mk_sig(D3D12_INDIRECT_ARGUMENT_TYPE_DRAW, 16),
            mk_sig(D3D12_INDIRECT_ARGUMENT_TYPE_DRAW_INDEXED, 20),
            mk_sig(D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH, 12),
            mk_sig(D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH, 12),
        ];
        // Root signature with 2 inline root-constant blocks: param 0 (MS, 4 words) + param 1 (PS, 2 words).
        let params = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 { Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: 4 } },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 { Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 1, RegisterSpace: 0, Num32BitValues: 2 } },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let rs_desc = D3D12_ROOT_SIGNATURE_DESC { NumParameters: params.len() as u32, pParameters: params.as_ptr(), ..Default::default() };
        let root_sig: ID3D12RootSignature = unsafe {
            let mut blob = None;
            D3D12SerializeRootSignature(&rs_desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None).unwrap();
            let blob = blob.unwrap();
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            gpu.device.CreateRootSignature(0, bytes).expect("root sig")
        };
        let vs_pso: Option<ID3D12PipelineState> = super::super::pipelines::tests::compiled(
            "vs_6_0",
            "cbuffer A:register(b0){uint4 a;}; cbuffer B:register(b1){uint2 b;}; float4 main():SV_Position{return float4(a.x+b.x,0,0,1);}",
        )
        .and_then(|vs| {
            let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::ManuallyDrop::new(Some(root_sig.clone())),
                VS: D3D12_SHADER_BYTECODE { pShaderBytecode: vs.as_ptr().cast(), BytecodeLength: vs.len() },
                RasterizerState: D3D12_RASTERIZER_DESC { FillMode: D3D12_FILL_MODE_SOLID, CullMode: D3D12_CULL_MODE_NONE, ..Default::default() },
                SampleMask: u32::MAX,
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                ..Default::default()
            };
            let pso = unsafe { gpu.device.CreateGraphicsPipelineState(&desc) }.ok();
            let _ = std::mem::ManuallyDrop::into_inner(desc.pRootSignature);
            pso
        });
        let ms_pso: Option<ID3D12PipelineState> = super::super::pipelines::tests::compiled(
            "ms_6_5",
            "struct V{float4 p:SV_Position;};[outputtopology(\"triangle\")][numthreads(1,1,1)]void main(out vertices V v[3],out indices uint3 t[1]){SetMeshOutputCounts(3,1);v[0].p=float4(0,0,0,1);v[1].p=float4(1,0,0,1);v[2].p=float4(0,1,0,1);t[0]=uint3(0,1,2);}",
        )
        .and_then(|ms| {
            #[repr(C, align(8))]
            struct Sub<T>(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE, T);
            #[repr(C)]
            struct Stream {
                rs: Sub<*mut std::ffi::c_void>,
                ms: Sub<D3D12_SHADER_BYTECODE>,
            }
            let stream = Stream {
                rs: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, root_sig.as_raw()),
                ms: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, D3D12_SHADER_BYTECODE { pShaderBytecode: ms.as_ptr().cast(), BytecodeLength: ms.len() }),
            };
            let desc = D3D12_PIPELINE_STATE_STREAM_DESC {
                SizeInBytes: std::mem::size_of::<Stream>(),
                pPipelineStateSubobjectStream: (&stream as *const Stream as *mut std::ffi::c_void),
            };
            let dev2: ID3D12Device2 = gpu.device.cast().ok()?;
            unsafe { dev2.CreatePipelineState(&desc) }.ok()
        });
        let alloc: ID3D12CommandAllocator = unsafe { gpu.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }.expect("alloc");
        let list: ID3D12GraphicsCommandList7 = unsafe { gpu.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, ms_pso.as_ref()) }.expect("list");
        unsafe {
            list.SetGraphicsRootSignature(&root_sig);
            list.IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        }

        let mut b = MeshBatcher::default();
        // 1. Direct 2-stage MS(varying) + PS(constant) batch -> 3 draws merged into 1 ExecuteIndirect batch!
        let k_direct = test_key(1, [(0, 4), (1, 2)]);
        let ps = ConstBlock::new(1, &[0xF, 0]);
        for i in 0..3u32 {
            let ms = ConstBlock::new(0, &[i, 2, 3, 4]);
            assert!(b.can_append(&k_direct, &[ms, ps]));
            b.push(k_direct, Some(&root_sig), DirectDraw::Groups { count: i + 1 }, &[ms, ps]);
        }
        let f_direct = b.flush(&list, &pool, &plain_sigs);
        assert_eq!(f_direct, Flushed { draws: 3, batched_draws: 3, batches: 1, dirtied_constants: true, dirtied_cbv_mask: 0 });

        // 1b. Direct Work::Vertices & Work::Indices (with varying constants + negative base vertex!) on live GPU!
        if let Some(pso) = vs_pso.as_ref() {
            unsafe { list.SetPipelineState(pso) };
        }
        let k_verts = test_key(4, [(0, 4), (1, 2)]);
        for i in 0..4u32 {
            let vs = ConstBlock::new(0, &[i + 100, 1, 2, 3]);
            assert!(b.can_append(&k_verts, &[vs, ps]));
            b.push(k_verts, Some(&root_sig), DirectDraw::Vertices { count: 6, instances: 1, first: i * 6 }, &[vs, ps]);
        }
        let f_verts = b.flush(&list, &pool, &plain_sigs);
        assert_eq!(f_verts, Flushed { draws: 4, batched_draws: 4, batches: 1, dirtied_constants: true, dirtied_cbv_mask: 0 });

        let k_indices = test_key(5, [(0, 4), (1, 2)]);
        for i in 0..3u32 {
            let vs = ConstBlock::new(0, &[i + 200, 1, 2, 3]);
            assert!(b.can_append(&k_indices, &[vs, ps]));
            b.push(k_indices, Some(&root_sig), DirectDraw::Indices { count: 36, instances: 2, first: i * 36, base: -(i as i32) }, &[vs, ps]);
        }
        let f_indices = b.flush(&list, &pool, &plain_sigs);
        assert_eq!(f_indices, Flushed { draws: 3, batched_draws: 3, batches: 1, dirtied_constants: true, dirtied_cbv_mask: 0 });

        // 2. Strided 16B & wide 1024B zero-copy Work::Indirect runs -> merged into 1 ExecuteIndirect each!
        if let Some(pso) = ms_pso.as_ref() {
            unsafe { list.SetPipelineState(pso) };
        }
        let (mapped, base) = pool.alloc(4096).expect("indirect args");
        let width = unsafe { mapped.resource.GetDesc().Width };
        let k_ind = test_key(2, [(u32::MAX, 0); 2]);
        for i in 0..4u64 {
            let off = base + i * 16;
            assert!(b.can_append_indirect(&k_ind, 3, &mapped.resource, width, off));
            b.push_indirect(k_ind, 3, &mapped.resource, width, off);
        }
        let f_mesh_ind = b.flush(&list, &pool, &plain_sigs);
        assert_eq!(f_mesh_ind, Flushed { draws: 4, batched_draws: 4, batches: 1, dirtied_constants: false, dirtied_cbv_mask: 0 });

        // Wide 1024B strided indirect draw run (previously split at MAX_INDIRECT_STRIDE=256).
        let k_wide = test_key(6, [(u32::MAX, 0); 2]);
        for i in 0..4u64 {
            let off = base + i * 1024;
            let expected_stride = (i > 0).then_some(1024);
            assert_eq!(b.pending_indirect_stride(off), expected_stride);
            assert!(b.can_append_indirect(&k_wide, 3, &mapped.resource, width, off));
            b.push_indirect(k_wide, 3, &mapped.resource, width, off);
        }
        let f_wide = b.flush(&list, &pool, &plain_sigs);
        assert_eq!(f_wide, Flushed { draws: 4, batched_draws: 4, batches: 1, dirtied_constants: false, dirtied_cbv_mask: 0 });

        // 3. Strided 32B zero-copy Work::Indirect { kind: 1 } indexed batch -> 3 draws merged into 1 ExecuteIndirect!
        if let Some(pso) = vs_pso.as_ref() {
            unsafe { list.SetPipelineState(pso) };
        }
        let k_idx = test_key(3, [(u32::MAX, 0); 2]);
        for i in 0..3u64 {
            let off = base + i * 32;
            assert!(b.can_append_indirect(&k_idx, 1, &mapped.resource, width, off));
            b.push_indirect(k_idx, 1, &mapped.resource, width, off);
        }
        let f_idx_ind = b.flush(&list, &pool, &plain_sigs);
        assert_eq!(f_idx_ind, Flushed { draws: 3, batched_draws: 3, batches: 1, dirtied_constants: false, dirtied_cbv_mask: 0 });

        unsafe { list.Close() }.expect("close multidraw test list");
        drop((list, alloc, vs_pso, ms_pso, mapped, root_sig, plain_sigs));
        for _ in 0..=RETIRE_FRAMES {
            pool.frame();
        }
        let complaints = gpu.complaints();
        assert!(complaints.is_empty(), "D3D12 debug complaints: {}", complaints.join(" | "));
    }

    #[test]
    fn wave20_cbv_multidraw_batches_under_unified_rs_with_zero_debug_errors() {
        let Some(gpu) = Gpu::get() else { return };
        let _ = gpu.complaints();
        let pool = MultidrawPool::new(&gpu.device);
        let mk_sig = |ty: D3D12_INDIRECT_ARGUMENT_TYPE, stride: u32| -> ID3D12CommandSignature {
            create_strided_indirect_signature(&gpu.device, ty, stride).expect("plain sig")
        };
        let plain_sigs = [
            mk_sig(D3D12_INDIRECT_ARGUMENT_TYPE_DRAW, 16),
            mk_sig(D3D12_INDIRECT_ARGUMENT_TYPE_DRAW_INDEXED, 20),
            mk_sig(D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH, 12),
            mk_sig(D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH, 12),
        ];
        // Unified-RS-style root signature with 2 root CBVs (`b0` MS/VS at param 0, `b0` PS at param 1).
        let params = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
                Anonymous: D3D12_ROOT_PARAMETER_0 { Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: 0, RegisterSpace: 0 } },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
                Anonymous: D3D12_ROOT_PARAMETER_0 { Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: 1, RegisterSpace: 0 } },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let rs_desc = D3D12_ROOT_SIGNATURE_DESC { NumParameters: params.len() as u32, pParameters: params.as_ptr(), ..Default::default() };
        let root_sig: ID3D12RootSignature = unsafe {
            let mut blob = None;
            D3D12SerializeRootSignature(&rs_desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None).unwrap();
            let blob = blob.unwrap();
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            gpu.device.CreateRootSignature(0, bytes).expect("CBV root sig")
        };
        // Compile a minimal VS PSO so `ExecuteIndirect` validates with 0 D3D12SDKLayers complaints (even PSO-bound check!).
        let vs_pso: Option<ID3D12PipelineState> = super::super::pipelines::tests::compiled(
            "vs_6_0",
            "cbuffer A:register(b0){uint4 a;}; cbuffer B:register(b1){uint4 b;}; float4 main():SV_Position{return float4(a.x+b.x,0,0,1);}",
        )
        .and_then(|vs| {
            let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::ManuallyDrop::new(Some(root_sig.clone())),
                VS: D3D12_SHADER_BYTECODE { pShaderBytecode: vs.as_ptr().cast(), BytecodeLength: vs.len() },
                RasterizerState: D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    ..Default::default()
                },
                SampleMask: u32::MAX,
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                ..Default::default()
            };
            let pso = unsafe { gpu.device.CreateGraphicsPipelineState(&desc) }.ok();
            let _ = std::mem::ManuallyDrop::into_inner(desc.pRootSignature);
            pso
        });
        let (cbv_buf, cbv_off) = pool.alloc(2048).expect("cbv upload");
        let cbv_base_va = (cbv_buf.va + cbv_off).next_multiple_of(256);
        let alloc: ID3D12CommandAllocator = unsafe { gpu.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }.expect("alloc");
        let list: ID3D12GraphicsCommandList7 = unsafe { gpu.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, vs_pso.as_ref()) }.expect("list");
        unsafe {
            list.SetGraphicsRootSignature(&root_sig);
            list.IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        }

        // Validate cached [CBV(param), DISPATCH_MESH] command signature creation on live GPU.
        let ms_sig_a = pool.cbv_draw_sig(&root_sig, 3, 0).expect("[CBV(0), DISPATCH_MESH] sig");
        let ms_sig_b = pool.cbv_draw_sig(&root_sig, 3, 0).expect("cached CBV sig");
        assert_eq!(ms_sig_a.as_raw(), ms_sig_b.as_raw());

        let mut b = MeshBatcher::default();
        let ps = ConstBlock::view(1, &[0xF, 0], cbv_base_va + 1024);
        for (draw_kind, draw_fn) in [
            (0usize, (|i| DirectDraw::Vertices { count: 6, instances: 1, first: i * 6 }) as fn(u32) -> DirectDraw),
            (1usize, (|i| DirectDraw::Indices { count: 36, instances: 1, first: i * 36, base: 0 }) as fn(u32) -> DirectDraw),
        ] {
            let ms0 = ConstBlock::view(0, &[0, 2, 3, 4], cbv_base_va);
            let key = BatchKey {
                pso: 100 + draw_kind,
                root_sig: root_sig.as_raw() as usize,
                draw_kind: draw_kind as u8,
                state_gen: 1,
                const_layout: [ms0.layout_key(), ps.layout_key(), (u32::MAX, 0), (u32::MAX, 0)],
            };
            for i in 0..3u32 {
                let ms = ConstBlock::view(0, &[i, 2, 3, 4], cbv_base_va + u64::from(i) * 256);
                assert!(b.can_append(&key, &[ms, ps]));
                if i > 0 {
                    assert_eq!(b.matching_view_va(1, 1, &[0xF, 0]), Some(cbv_base_va + 1024));
                }
                b.push(key, Some(&root_sig), draw_fn(i), &[ms, ps]);
            }
            let flushed = b.flush(&list, &pool, &plain_sigs);
            assert_eq!(flushed, Flushed { draws: 3, batched_draws: 3, batches: 1, dirtied_constants: true, dirtied_cbv_mask: 0b11 });
        }
        unsafe { list.Close() }.expect("close CBV multidraw test list");
        drop((list, alloc, vs_pso, ms_sig_a, ms_sig_b, cbv_buf, root_sig, plain_sigs));
        for _ in 0..=RETIRE_FRAMES {
            pool.frame();
        }
        let complaints = gpu.complaints();
        assert!(complaints.is_empty(), "D3D12 debug complaints: {}", complaints.join(" | "));
    }

    #[test]
    fn wave32_direct_stage_cbv_blocks_compare_by_va_and_batch_up_to_four_blocks() {
        let mut b = MeshBatcher::default();
        let cbv0_a = ConstBlock::view(0, &[], 0x1000_0000);
        let cbv0_b = ConstBlock::view(0, &[], 0x1000_0100);
        let cbv1 = ConstBlock::view(1, &[], 0x2000_0000);
        let ms_w = ConstBlock::view(2, &[1, 2, 3, 4], 0x3000_0000);
        let ps_w = ConstBlock::view(3, &[5, 6], 0x3000_0100);
        let key = BatchKey {
            pso: 7,
            root_sig: 9,
            draw_kind: 3,
            state_gen: 42,
            const_layout: [cbv0_a.layout_key(), cbv1.layout_key(), ms_w.layout_key(), ps_w.layout_key()],
        };
        assert!(!cbv0_a.same_value(&cbv0_b), "direct stage.cbvs blocks must compare cbv_va, never empty word slice");
        assert!(cbv0_a.same_value(&ConstBlock::view(0, &[], 0x1000_0000)));
        assert!(b.can_append(&key, &[cbv0_a, cbv1, ms_w, ps_w]));
        b.push(key, None, DirectDraw::Groups { count: 4 }, &[cbv0_a, cbv1, ms_w, ps_w]);
        assert_eq!(b.varying_slot, None);
        // Varying only cbv0 VA while cbv1 + ms_w + ps_w stay identical must lock varying_slot = Some(0) and batch!
        assert!(b.can_append(&key, &[cbv0_b, cbv1, ms_w, ps_w]));
        b.push(key, None, DirectDraw::Groups { count: 8 }, &[cbv0_b, cbv1, ms_w, ps_w]);
        assert_eq!(b.varying_slot, Some(0));
        assert_eq!(b.items.len(), 2);
        // Varying a second block (`cbv1`) in the same batch must split cleanly!
        let cbv1_diff = ConstBlock::view(1, &[], 0x2000_0200);
        assert!(!b.can_append(&key, &[cbv0_b, cbv1_diff, ms_w, ps_w]));
    }
}
