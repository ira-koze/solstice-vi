//! Exact D3D12 Enhanced Barrier decoding and coalescing for engine global/buffer waits.
//!
//! Decodes the Xbox engine's native `(SyncBefore, SyncAfter, AccessBefore, AccessAfter)` Enhanced Barrier
//! bitfields from `D3D12_GLOBAL_BARRIER` (16 B) and `D3D12_BUFFER_BARRIER` (40 B) records instead of
//! collapsing every buffer/global wait into a coarse `ALL_SHADING` or `SYNC_ALL` flush, coalescing up to
//! 6 distinct `D3D12_GLOBAL_BARRIER` entries per emission.
//!
//! Also provides surgical narrow waits (`Wait::WINDOWS`, `Wait::SUMS`, `Wait::CUT_IN`/`CUT_OUT`,
//! `Wait::PRE_RT`/`POST_RT`), including the `Wait::SUMS` UAV barrier before `EXPOSURE_SUMS`
//! (`0x214c_ae4f_6e1e_f745`) that prevents concurrent histogram-clear white-screen glare.
//!
//! Inspired by `recompdev/tequila` (`waits.rs` & `f8be5fa3`, GPL-3.0-or-later).
use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::*;

/// Compute shader (`EXPOSURE_SUMS`) that sums the exposure histogram right after clear (`d511f57ab09c0a90`)
/// without an engine UAV barrier between them: concurrent execution on PC wipes the histogram (white glare).
pub(crate) const EXPOSURE_SUMS: u64 = 0x214c_ae4f_6e1e_f745;

/// Maximum distinct `D3D12_GLOBAL_BARRIER` entries emitted in one `Barrier()` call before union-merging.
pub(crate) const MAX_BARRIERS: usize = 6;

const SYNC_NONE: u32 = D3D12_BARRIER_SYNC_NONE.0 as u32;
const SYNC_ALL: u32 = D3D12_BARRIER_SYNC_ALL.0 as u32;
const SYNC_DRAW: u32 = D3D12_BARRIER_SYNC_DRAW.0 as u32;
const SYNC_INDEX_INPUT: u32 = D3D12_BARRIER_SYNC_INDEX_INPUT.0 as u32;
const SYNC_VERTEX_SHADING: u32 = D3D12_BARRIER_SYNC_VERTEX_SHADING.0 as u32;
const SYNC_PIXEL_SHADING: u32 = D3D12_BARRIER_SYNC_PIXEL_SHADING.0 as u32;
const SYNC_DEPTH_STENCIL: u32 = D3D12_BARRIER_SYNC_DEPTH_STENCIL.0 as u32;
const SYNC_RENDER_TARGET: u32 = D3D12_BARRIER_SYNC_RENDER_TARGET.0 as u32;
const SYNC_COMPUTE_SHADING: u32 = D3D12_BARRIER_SYNC_COMPUTE_SHADING.0 as u32;
const SYNC_RAYTRACING: u32 = D3D12_BARRIER_SYNC_RAYTRACING.0 as u32;
const SYNC_COPY: u32 = D3D12_BARRIER_SYNC_COPY.0 as u32;
const SYNC_RESOLVE: u32 = D3D12_BARRIER_SYNC_RESOLVE.0 as u32;
const SYNC_EXECUTE_INDIRECT: u32 = D3D12_BARRIER_SYNC_EXECUTE_INDIRECT.0 as u32;
const SYNC_PREDICATION: u32 = D3D12_BARRIER_SYNC_PREDICATION.0 as u32;
const SYNC_ALL_SHADING: u32 = D3D12_BARRIER_SYNC_ALL_SHADING.0 as u32;
const SYNC_NON_PIXEL_SHADING: u32 = D3D12_BARRIER_SYNC_NON_PIXEL_SHADING.0 as u32;
const SYNC_EMIT_RTAS_POSTBUILD: u32 = D3D12_BARRIER_SYNC_EMIT_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO.0 as u32;
const SYNC_CLEAR_UAV: u32 = D3D12_BARRIER_SYNC_CLEAR_UNORDERED_ACCESS_VIEW.0 as u32;
const SYNC_BUILD_RTAS: u32 = D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE.0 as u32;
const SYNC_COPY_RTAS: u32 = D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE.0 as u32;
const SYNC_SPLIT: u32 = D3D12_BARRIER_SYNC_SPLIT.0 as u32;

const ACCESS_COMMON: u32 = D3D12_BARRIER_ACCESS_COMMON.0 as u32;
const ACCESS_VERTEX_BUFFER: u32 = D3D12_BARRIER_ACCESS_VERTEX_BUFFER.0 as u32;
const ACCESS_CONSTANT_BUFFER: u32 = D3D12_BARRIER_ACCESS_CONSTANT_BUFFER.0 as u32;
const ACCESS_INDEX_BUFFER: u32 = D3D12_BARRIER_ACCESS_INDEX_BUFFER.0 as u32;
const ACCESS_RENDER_TARGET: u32 = D3D12_BARRIER_ACCESS_RENDER_TARGET.0 as u32;
const ACCESS_UNORDERED_ACCESS: u32 = D3D12_BARRIER_ACCESS_UNORDERED_ACCESS.0 as u32;
const ACCESS_DEPTH_STENCIL_WRITE: u32 = D3D12_BARRIER_ACCESS_DEPTH_STENCIL_WRITE.0 as u32;
const ACCESS_DEPTH_STENCIL_READ: u32 = D3D12_BARRIER_ACCESS_DEPTH_STENCIL_READ.0 as u32;
const ACCESS_SHADER_RESOURCE: u32 = D3D12_BARRIER_ACCESS_SHADER_RESOURCE.0 as u32;
const ACCESS_STREAM_OUTPUT: u32 = D3D12_BARRIER_ACCESS_STREAM_OUTPUT.0 as u32;
const ACCESS_INDIRECT_ARGUMENT: u32 = D3D12_BARRIER_ACCESS_INDIRECT_ARGUMENT.0 as u32;
const ACCESS_PREDICATION: u32 = D3D12_BARRIER_ACCESS_PREDICATION.0 as u32;
const ACCESS_COPY_DEST: u32 = D3D12_BARRIER_ACCESS_COPY_DEST.0 as u32;
const ACCESS_COPY_SOURCE: u32 = D3D12_BARRIER_ACCESS_COPY_SOURCE.0 as u32;
const ACCESS_RESOLVE_DEST: u32 = D3D12_BARRIER_ACCESS_RESOLVE_DEST.0 as u32;
const ACCESS_RESOLVE_SOURCE: u32 = D3D12_BARRIER_ACCESS_RESOLVE_SOURCE.0 as u32;
const ACCESS_RTAS_READ: u32 = D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ.0 as u32;
const ACCESS_RTAS_WRITE: u32 = D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE.0 as u32;
const ACCESS_SHADING_RATE: u32 = D3D12_BARRIER_ACCESS_SHADING_RATE_SOURCE.0 as u32;
const ACCESS_NO_ACCESS: u32 = D3D12_BARRIER_ACCESS_NO_ACCESS.0 as u32;

/// All PC D3D12 sync bits legal on a Direct queue `D3D12_GLOBAL_BARRIER` (excludes `SYNC_SPLIT` and video bits).
const DIRECT_SYNC_MASK: u32 = SYNC_ALL
    | SYNC_DRAW
    | SYNC_INDEX_INPUT
    | SYNC_VERTEX_SHADING
    | SYNC_PIXEL_SHADING
    | SYNC_DEPTH_STENCIL
    | SYNC_RENDER_TARGET
    | SYNC_COMPUTE_SHADING
    | SYNC_RAYTRACING
    | SYNC_COPY
    | SYNC_RESOLVE
    | SYNC_EXECUTE_INDIRECT
    | SYNC_PREDICATION
    | SYNC_ALL_SHADING
    | SYNC_NON_PIXEL_SHADING
    | SYNC_EMIT_RTAS_POSTBUILD
    | SYNC_CLEAR_UAV
    | SYNC_BUILD_RTAS
    | SYNC_COPY_RTAS;

/// Subset of sync bits legal on a `D3D12_COMMAND_LIST_TYPE_COMPUTE` queue.
const COMPUTE_SYNC_MASK: u32 = SYNC_ALL
    | SYNC_COMPUTE_SHADING
    | SYNC_RAYTRACING
    | SYNC_COPY
    | SYNC_EXECUTE_INDIRECT
    | SYNC_ALL_SHADING
    | SYNC_NON_PIXEL_SHADING
    | SYNC_EMIT_RTAS_POSTBUILD
    | SYNC_CLEAR_UAV
    | SYNC_BUILD_RTAS
    | SYNC_COPY_RTAS;

const DIRECT_ACCESS_MASK: u32 = ACCESS_VERTEX_BUFFER
    | ACCESS_CONSTANT_BUFFER
    | ACCESS_INDEX_BUFFER
    | ACCESS_RENDER_TARGET
    | ACCESS_UNORDERED_ACCESS
    | ACCESS_DEPTH_STENCIL_WRITE
    | ACCESS_DEPTH_STENCIL_READ
    | ACCESS_SHADER_RESOURCE
    | ACCESS_STREAM_OUTPUT
    | ACCESS_INDIRECT_ARGUMENT
    | ACCESS_PREDICATION
    | ACCESS_COPY_DEST
    | ACCESS_COPY_SOURCE
    | ACCESS_RESOLVE_DEST
    | ACCESS_RESOLVE_SOURCE
    | ACCESS_RTAS_READ
    | ACCESS_RTAS_WRITE
    | ACCESS_SHADING_RATE
    | ACCESS_NO_ACCESS;

const COMPUTE_ACCESS_MASK: u32 = ACCESS_CONSTANT_BUFFER
    | ACCESS_UNORDERED_ACCESS
    | ACCESS_SHADER_RESOURCE
    | ACCESS_INDIRECT_ARGUMENT
    | ACCESS_COPY_DEST
    | ACCESS_COPY_SOURCE
    | ACCESS_RTAS_READ
    | ACCESS_RTAS_WRITE
    | ACCESS_NO_ACCESS;

const WRITE_ACCESS_MASK: u32 = ACCESS_RENDER_TARGET
    | ACCESS_UNORDERED_ACCESS
    | ACCESS_DEPTH_STENCIL_WRITE
    | ACCESS_STREAM_OUTPUT
    | ACCESS_COPY_DEST
    | ACCESS_RESOLVE_DEST
    | ACCESS_RTAS_WRITE;

const SHADING_SYNC_MASK: u32 = SYNC_DRAW
    | SYNC_VERTEX_SHADING
    | SYNC_PIXEL_SHADING
    | SYNC_COMPUTE_SHADING
    | SYNC_RAYTRACING
    | SYNC_ALL_SHADING
    | SYNC_NON_PIXEL_SHADING;

fn exact_waits_for(darner: Option<&str>, larp: Option<&str>) -> bool {
    let off = |v: &str| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no");
    if let Some(v) = darner {
        return !off(v);
    }
    if let Some(v) = larp {
        return !off(v);
    }
    true
}

/// `DARNER_EXACT_WAITS=0` (or `LARP_PC_RENDER_EXACT_WAITS=0`): revert to coarse `GlobalWait` barriers.
pub(crate) fn exact_waits() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = exact_waits_for(
            std::env::var("DARNER_EXACT_WAITS").ok().as_deref(),
            std::env::var("LARP_PC_RENDER_EXACT_WAITS").ok().as_deref(),
        );
        if !on {
            tracing::info!("PC renderer: exact Enhanced Barriers disabled (DARNER_EXACT_WAITS=0)");
        }
        on
    })
}

/// One decoded global memory wait (`D3D12_GLOBAL_BARRIER` sync + access scopes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Wait {
    pub(crate) sync_before: u32,
    pub(crate) sync_after: u32,
    pub(crate) access_before: u32,
    pub(crate) access_after: u32,
}

impl Wait {
    /// Full pipeline & cache sync (`SYNC_ALL / ACCESS_COMMON`).
    pub(crate) const FULL: Self = Self {
        sync_before: SYNC_ALL,
        sync_after: SYNC_ALL,
        access_before: ACCESS_COMMON,
        access_after: ACCESS_COMMON,
    };

    /// Shader UAV + prior RT/Copy/RTAS producer wait (ensures UAV transitions never race prior lighting/copy/RTAS writes;
    /// omits `AccessBefore = DEPTH_STENCIL_WRITE` because Windows D3D12 rejects it in `D3D12_GLOBAL_BARRIER` with
    /// `E_INVALIDARG` on `Close()` — `Said::Memory` uses `Wait::FULL` and DSVs use explicit `D3D12_TEXTURE_BARRIER`s).
    pub(crate) const SHADING_UAV: Self = Self {
        sync_before: SYNC_ALL_SHADING | SYNC_CLEAR_UAV | SYNC_RENDER_TARGET | SYNC_COPY | SYNC_BUILD_RTAS,
        sync_after: SYNC_ALL_SHADING | SYNC_CLEAR_UAV | SYNC_RENDER_TARGET | SYNC_DEPTH_STENCIL | SYNC_EXECUTE_INDIRECT | SYNC_COPY | SYNC_BUILD_RTAS | SYNC_INDEX_INPUT,
        access_before: ACCESS_UNORDERED_ACCESS | ACCESS_RENDER_TARGET | ACCESS_COPY_DEST | ACCESS_RTAS_WRITE,
        access_after: ACCESS_UNORDERED_ACCESS
            | ACCESS_SHADER_RESOURCE
            | ACCESS_RENDER_TARGET
            | ACCESS_DEPTH_STENCIL_READ
            | ACCESS_DEPTH_STENCIL_WRITE
            | ACCESS_INDIRECT_ARGUMENT
            | ACCESS_CONSTANT_BUFFER
            | ACCESS_VERTEX_BUFFER
            | ACCESS_INDEX_BUFFER
            | ACCESS_COPY_SOURCE
            | ACCESS_COPY_DEST
            | ACCESS_RTAS_READ,
    };

    /// Narrow no-target UAV/Copy/RTAS producer wait (skips CB/DB ROP flush in `SyncBefore` on RDNA 2 when
    /// `!Tracker::had_target()`, while covering vertex/index, copy, RTAS, and subsequent RT/DS consumers so
    /// compute-generated water/fish/skinned VBs/IBs and BLAS inputs never race).
    pub(crate) const COMPUTE_UAV: Self = Self {
        sync_before: SYNC_ALL_SHADING | SYNC_CLEAR_UAV | SYNC_COPY | SYNC_BUILD_RTAS | SYNC_COPY_RTAS,
        sync_after: SYNC_ALL_SHADING
            | SYNC_CLEAR_UAV
            | SYNC_EXECUTE_INDIRECT
            | SYNC_INDEX_INPUT
            | SYNC_COPY
            | SYNC_BUILD_RTAS
            | SYNC_COPY_RTAS
            | SYNC_RENDER_TARGET
            | SYNC_DEPTH_STENCIL,
        access_before: ACCESS_UNORDERED_ACCESS | ACCESS_COPY_DEST | ACCESS_RTAS_WRITE,
        access_after: ACCESS_UNORDERED_ACCESS
            | ACCESS_SHADER_RESOURCE
            | ACCESS_INDIRECT_ARGUMENT
            | ACCESS_CONSTANT_BUFFER
            | ACCESS_VERTEX_BUFFER
            | ACCESS_INDEX_BUFFER
            | ACCESS_COPY_SOURCE
            | ACCESS_COPY_DEST
            | ACCESS_RTAS_READ
            | ACCESS_RENDER_TARGET
            | ACCESS_DEPTH_STENCIL_READ
            | ACCESS_DEPTH_STENCIL_WRITE,
    };

    /// Narrow list-end boundary flush when a command list never bound a Render Target or Depth-Stencil target
    /// (`!Tracker::had_target()`): flushes shader UAV, ClearUAV, Copy, Resolve, and RTAS writes to any subsequent
    /// list without forcing RDNA 2 to drain CB/DB raster color/depth caches.
    pub(crate) const LEAVE_NO_TARGET: Self = Self {
        sync_before: SYNC_ALL_SHADING | SYNC_CLEAR_UAV | SYNC_COPY | SYNC_RESOLVE | SYNC_BUILD_RTAS | SYNC_COPY_RTAS | SYNC_EMIT_RTAS_POSTBUILD,
        sync_after: SYNC_ALL,
        access_before: ACCESS_UNORDERED_ACCESS | ACCESS_COPY_DEST | ACCESS_RESOLVE_DEST | ACCESS_RTAS_WRITE,
        access_after: ACCESS_COMMON,
    };

    /// Copy / `ResolveQueryData` writes -> shading/indirect/copy/predication/IA/RTAS.
    pub(crate) const COPY_WRITE: Self = Self {
        sync_before: SYNC_COPY,
        sync_after: SYNC_ALL_SHADING | SYNC_CLEAR_UAV | SYNC_EXECUTE_INDIRECT | SYNC_COPY | SYNC_BUILD_RTAS | SYNC_INDEX_INPUT | SYNC_PREDICATION,
        access_before: ACCESS_COPY_DEST,
        access_after: ACCESS_SHADER_RESOURCE
            | ACCESS_UNORDERED_ACCESS
            | ACCESS_INDIRECT_ARGUMENT
            | ACCESS_CONSTANT_BUFFER
            | ACCESS_VERTEX_BUFFER
            | ACCESS_INDEX_BUFFER
            | ACCESS_COPY_SOURCE
            | ACCESS_COPY_DEST
            | ACCESS_PREDICATION
            | ACCESS_RTAS_READ,
    };

    /// Narrow barrier for distant lit windows (`FAR_WINDOWS` indirect draw reading compute-built list & args).
    pub(crate) const WINDOWS: Self = Self {
        sync_before: SYNC_COMPUTE_SHADING,
        sync_after: SYNC_ALL_SHADING | SYNC_EXECUTE_INDIRECT,
        access_before: ACCESS_UNORDERED_ACCESS,
        access_after: ACCESS_SHADER_RESOURCE | ACCESS_INDIRECT_ARGUMENT,
    };

    /// Narrow UAV barrier before `EXPOSURE_SUMS` (`0x214c_ae4f_6e1e_f745`) after histogram clear (`f8be5fa3`).
    pub(crate) const SUMS: Self = Self {
        sync_before: SYNC_COMPUTE_SHADING,
        sync_after: SYNC_COMPUTE_SHADING,
        access_before: ACCESS_UNORDERED_ACCESS,
        access_after: ACCESS_UNORDERED_ACCESS | ACCESS_SHADER_RESOURCE,
    };

    /// Narrow pre-cut barrier before `parts.cut` reads indirect dispatch counts written by prior compute/copy.
    pub(crate) const CUT_IN: Self = Self {
        sync_before: SYNC_ALL_SHADING | SYNC_COPY,
        sync_after: SYNC_COMPUTE_SHADING,
        access_before: ACCESS_UNORDERED_ACCESS | ACCESS_COPY_DEST,
        access_after: ACCESS_SHADER_RESOURCE,
    };

    /// Narrow post-cut barrier after `parts.cut` writes indirect dispatch arguments for `ExecuteIndirect`.
    pub(crate) const CUT_OUT: Self = Self {
        sync_before: SYNC_COMPUTE_SHADING,
        sync_after: SYNC_EXECUTE_INDIRECT,
        access_before: ACCESS_UNORDERED_ACCESS,
        access_after: ACCESS_INDIRECT_ARGUMENT,
    };

    /// Narrow entry barrier before `structures()` RT unpack/positions/BVH build batch (no CB/DB ROP flush).
    pub(crate) const PRE_RT: Self = Self {
        sync_before: SYNC_ALL_SHADING | SYNC_COPY | SYNC_BUILD_RTAS | SYNC_COPY_RTAS,
        sync_after: SYNC_COMPUTE_SHADING | SYNC_BUILD_RTAS | SYNC_COPY_RTAS,
        access_before: ACCESS_UNORDERED_ACCESS | ACCESS_COPY_DEST | ACCESS_RTAS_WRITE,
        access_after: ACCESS_SHADER_RESOURCE | ACCESS_UNORDERED_ACCESS | ACCESS_RTAS_READ | ACCESS_RTAS_WRITE,
    };

    /// Narrow exit barrier after `structures()` / `make_small()` RT batch (no CB/DB ROP flush).
    pub(crate) const POST_RT: Self = Self {
        sync_before: SYNC_BUILD_RTAS | SYNC_COPY_RTAS | SYNC_COMPUTE_SHADING | SYNC_COPY,
        sync_after: SYNC_ALL_SHADING | SYNC_BUILD_RTAS | SYNC_COPY_RTAS | SYNC_COPY,
        access_before: ACCESS_RTAS_WRITE | ACCESS_UNORDERED_ACCESS | ACCESS_COPY_DEST,
        access_after: ACCESS_RTAS_READ | ACCESS_RTAS_WRITE | ACCESS_SHADER_RESOURCE | ACCESS_UNORDERED_ACCESS | ACCESS_COPY_SOURCE,
    };

    #[inline]
    pub(crate) fn is_full(self) -> bool {
        self.sync_before == SYNC_ALL
            && self.sync_after == SYNC_ALL
            && self.access_before == ACCESS_COMMON
            && self.access_after == ACCESS_COMMON
    }

    /// Sanitizes raw Xbox Enhanced Barrier `[SyncBefore, SyncAfter, AccessBefore, AccessAfter]` words into a
    /// strictly valid PC `D3D12_GLOBAL_BARRIER` scope, returning `None` for pure no-ops or read-to-read barriers.
    pub(crate) fn from_engine(raw: [u32; 4], compute_queue: bool) -> Option<Self> {
        let (sb, ab) = sanitize_half(raw[0], raw[2], compute_queue);
        let (sa, aa) = sanitize_half(raw[1], raw[3], compute_queue);
        if sb == SYNC_NONE && sa == SYNC_NONE {
            return None;
        }
        // Pure read-to-read global barriers never synchronize any write hazard; skip unless execution-only (`NO_ACCESS`).
        let before_read_only = ab != ACCESS_COMMON && ab != ACCESS_NO_ACCESS && (ab & WRITE_ACCESS_MASK) == 0;
        let after_read_only = aa != ACCESS_COMMON && aa != ACCESS_NO_ACCESS && (aa & WRITE_ACCESS_MASK) == 0;
        if before_read_only && after_read_only {
            return None;
        }
        let (sb, ab, sa, aa) = normalize_global_pair(sb, ab, sa, aa);
        Some(Self { sync_before: sb, sync_after: sa, access_before: ab, access_after: aa })
    }

    #[inline]
    pub(crate) fn api(self, compute_queue: bool) -> D3D12_GLOBAL_BARRIER {
        let (sb, ab) = if compute_queue { sanitize_half(self.sync_before, self.access_before, true) } else { (self.sync_before, self.access_before) };
        let (sa, aa) = if compute_queue { sanitize_half(self.sync_after, self.access_after, true) } else { (self.sync_after, self.access_after) };
        let (sb, ab, sa, aa) = normalize_global_pair(sb, ab, sa, aa);
        D3D12_GLOBAL_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC(sb as i32),
            SyncAfter: D3D12_BARRIER_SYNC(sa as i32),
            AccessBefore: D3D12_BARRIER_ACCESS(ab as i32),
            AccessAfter: D3D12_BARRIER_ACCESS(aa as i32),
        }
    }
}

/// Enforces cross-half `D3D12_GLOBAL_BARRIER` legality rules verified empirically on live RX 6950 XT + Windows D3D12:
/// - `AccessBefore` containing `ACCESS_DEPTH_STENCIL_WRITE` fails `Close()` with `E_INVALIDARG` even with `SYNC_ALL`;
///   promote to `Wait::FULL` (`SYNC_ALL / ACCESS_COMMON`) to legally flush prior depth/stencil writes.
/// - `AccessBefore == ACCESS_COMMON` with `AccessAfter != ACCESS_COMMON` fails `Close()` with `E_INVALIDARG`;
///   promote to `Wait::FULL` so split/unknown/common barriers never poison a command list.
/// - `SYNC_CLEAR_UAV` paired with `ACCESS_COMMON` fails `Close()` with `E_INVALIDARG`; widen that half to `SYNC_ALL`.
#[inline]
fn normalize_global_pair(mut sb: u32, ab: u32, mut sa: u32, aa: u32) -> (u32, u32, u32, u32) {
    if (ab & ACCESS_DEPTH_STENCIL_WRITE) != 0 || (ab == ACCESS_COMMON && aa != ACCESS_COMMON) {
        return (SYNC_ALL, ACCESS_COMMON, SYNC_ALL, ACCESS_COMMON);
    }
    if ab == ACCESS_COMMON && (sb & SYNC_CLEAR_UAV) != 0 {
        sb = SYNC_ALL;
    }
    if aa == ACCESS_COMMON && (sa & SYNC_CLEAR_UAV) != 0 {
        sa = SYNC_ALL;
    }
    (sb, ab, sa, aa)
}

/// Sanitizes one side (`Before` or `After`) of a `D3D12_GLOBAL_BARRIER` so every access bit is legal on the
/// target queue type and backed by a compatible `D3D12_BARRIER_SYNC` stage bit.
fn sanitize_half(sync: u32, access: u32, compute_queue: bool) -> (u32, u32) {
    let sync_mask = if compute_queue { COMPUTE_SYNC_MASK } else { DIRECT_SYNC_MASK };
    let access_mask = if compute_queue { COMPUTE_ACCESS_MASK } else { DIRECT_ACCESS_MASK };
    // Never collapse `D3D12_BARRIER_SYNC_SPLIT` (`0x8000_0000`) to `SYNC_NONE`: Darner emits non-split barriers,
    // so a split begin/end half must conservatively upgrade to full sync/access instead of dropping synchronization.
    if (sync & SYNC_SPLIT) != 0 {
        return (SYNC_ALL, ACCESS_COMMON);
    }
    let mut s = sync & sync_mask;
    if s == SYNC_NONE {
        // If the engine passed non-zero sync bits that were all stripped (unknown Xbox bit or graphics-only bit on compute),
        // conservatively upgrade to full sync instead of dropping the barrier half.
        return if sync != SYNC_NONE { (SYNC_ALL, ACCESS_COMMON) } else { (SYNC_NONE, ACCESS_NO_ACCESS) };
    }
    if (access & ACCESS_NO_ACCESS) != 0 {
        return (s, ACCESS_NO_ACCESS);
    }
    let a = if access == ACCESS_COMMON {
        ACCESS_COMMON
    } else {
        let masked = access & access_mask;
        // If console-only or graphics-only access bits were all stripped on a compute queue, fall back to COMMON
        // (never silently drop to NO_ACCESS when the engine asked to flush caches!).
        if masked == 0 { ACCESS_COMMON } else { masked }
    };
    if a == ACCESS_COMMON || (s & SYNC_ALL) != 0 {
        return (s, a);
    }
    // Ensure every access bit has a D3D12-compatible sync bit present so the runtime/driver never rejects the barrier.
    if (a & (ACCESS_VERTEX_BUFFER | ACCESS_INDEX_BUFFER)) != 0 && (s & (SYNC_DRAW | SYNC_INDEX_INPUT | SYNC_VERTEX_SHADING)) == 0 {
        s |= SYNC_INDEX_INPUT;
    }
    if (a & ACCESS_CONSTANT_BUFFER) != 0 && (s & SHADING_SYNC_MASK) == 0 {
        s |= if compute_queue { SYNC_COMPUTE_SHADING } else { SYNC_ALL_SHADING };
    }
    if (a & ACCESS_RENDER_TARGET) != 0 && (s & (SYNC_DRAW | SYNC_RENDER_TARGET)) == 0 {
        s |= SYNC_RENDER_TARGET;
    }
    if (a & ACCESS_UNORDERED_ACCESS) != 0 && (s & (SHADING_SYNC_MASK | SYNC_CLEAR_UAV | SYNC_BUILD_RTAS)) == 0 {
        s |= if compute_queue { SYNC_COMPUTE_SHADING } else { SYNC_ALL_SHADING };
    }
    if (a & (ACCESS_DEPTH_STENCIL_WRITE | ACCESS_DEPTH_STENCIL_READ)) != 0 && (s & (SYNC_DRAW | SYNC_DEPTH_STENCIL)) == 0 {
        s |= SYNC_DEPTH_STENCIL;
    }
    if (a & ACCESS_SHADER_RESOURCE) != 0 && (s & (SHADING_SYNC_MASK | SYNC_BUILD_RTAS)) == 0 {
        s |= if compute_queue { SYNC_COMPUTE_SHADING } else { SYNC_ALL_SHADING };
    }
    if (a & ACCESS_STREAM_OUTPUT) != 0 && (s & (SYNC_DRAW | SYNC_VERTEX_SHADING)) == 0 {
        s |= SYNC_VERTEX_SHADING;
    }
    if (a & ACCESS_INDIRECT_ARGUMENT) != 0 && (s & SYNC_EXECUTE_INDIRECT) == 0 {
        s |= SYNC_EXECUTE_INDIRECT;
    }
    if (a & ACCESS_PREDICATION) != 0 && (s & SYNC_PREDICATION) == 0 {
        s |= SYNC_PREDICATION;
    }
    if (a & (ACCESS_COPY_DEST | ACCESS_COPY_SOURCE)) != 0 && (s & SYNC_COPY) == 0 {
        s |= SYNC_COPY;
    }
    if (a & (ACCESS_RESOLVE_DEST | ACCESS_RESOLVE_SOURCE)) != 0 && (s & SYNC_RESOLVE) == 0 {
        s |= SYNC_RESOLVE;
    }
    if (a & ACCESS_RTAS_READ) != 0 && (s & (SHADING_SYNC_MASK | SYNC_BUILD_RTAS | SYNC_COPY_RTAS)) == 0 {
        s |= SYNC_BUILD_RTAS | SYNC_COMPUTE_SHADING;
    }
    if (a & ACCESS_RTAS_WRITE) != 0 && (s & (SYNC_BUILD_RTAS | SYNC_COPY_RTAS)) == 0 {
        s |= SYNC_BUILD_RTAS;
    }
    if (a & ACCESS_SHADING_RATE) != 0 && (s & (SYNC_DRAW | SYNC_PIXEL_SHADING)) == 0 {
        s |= SYNC_PIXEL_SHADING;
    }
    (s & sync_mask, a)
}

#[inline]
fn merge_access(a: u32, b: u32) -> u32 {
    if a == ACCESS_NO_ACCESS {
        return b;
    }
    if b == ACCESS_NO_ACCESS {
        return a;
    }
    if a == ACCESS_COMMON || b == ACCESS_COMMON {
        return ACCESS_COMMON;
    }
    a | b
}

#[inline]
fn merge_sync(a: u32, b: u32) -> u32 {
    if (a | b) & SYNC_ALL != 0 { SYNC_ALL } else { a | b }
}

/// Coalesced set of up to [`MAX_BARRIERS`] pending global barriers (`D3D12_GLOBAL_BARRIER`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Waits {
    items: [Wait; MAX_BARRIERS],
    len: u8,
    full: bool,
}

impl Default for Waits {
    fn default() -> Self {
        Self::NONE
    }
}

impl Waits {
    pub(crate) const NONE: Self = Self { items: [Wait::FULL; MAX_BARRIERS], len: 0, full: false };

    #[inline]
    pub(crate) fn is_none(&self) -> bool {
        !self.full && self.len == 0
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn is_full(&self) -> bool {
        self.full
    }

    #[inline]
    pub(crate) fn clear(&mut self) {
        self.len = 0;
        self.full = false;
    }

    #[inline]
    pub(crate) fn add_full(&mut self) {
        self.full = true;
        self.len = 0;
    }

    /// Adds a decoded or named [`Wait`], coalescing identical/matching sync or access scopes up to [`MAX_BARRIERS`].
    pub(crate) fn add(&mut self, wait: Wait) {
        if self.full {
            return;
        }
        if wait.is_full() {
            self.add_full();
            return;
        }
        let n = usize::from(self.len);
        for item in &mut self.items[..n] {
            if *item == wait {
                return;
            }
            if item.sync_before == wait.sync_before && item.sync_after == wait.sync_after {
                item.access_before = merge_access(item.access_before, wait.access_before);
                item.access_after = merge_access(item.access_after, wait.access_after);
                if item.is_full() {
                    self.add_full();
                }
                return;
            }
            if item.access_before == wait.access_before && item.access_after == wait.access_after {
                item.sync_before = merge_sync(item.sync_before, wait.sync_before);
                item.sync_after = merge_sync(item.sync_after, wait.sync_after);
                if item.is_full() {
                    self.add_full();
                }
                return;
            }
        }
        if n < MAX_BARRIERS {
            self.items[n] = wait;
            self.len += 1;
        } else {
            // Merge into slot 0 via union when >6 distinct scopes accumulate before one emit.
            let dst = &mut self.items[0];
            dst.sync_before = merge_sync(dst.sync_before, wait.sync_before);
            dst.sync_after = merge_sync(dst.sync_after, wait.sync_after);
            dst.access_before = merge_access(dst.access_before, wait.access_before);
            dst.access_after = merge_access(dst.access_after, wait.access_after);
            if dst.is_full() {
                self.add_full();
            }
        }
    }

    /// Materializes the pending global barriers into a stack array for `list.Barrier()`.
    pub(crate) fn to_api(&self, compute_queue: bool, narrow: bool) -> ([D3D12_GLOBAL_BARRIER; MAX_BARRIERS], usize) {
        let mut out = [D3D12_GLOBAL_BARRIER::default(); MAX_BARRIERS];
        if self.is_none() {
            return (out, 0);
        }
        if self.full || !narrow {
            out[0] = Wait::FULL.api(compute_queue);
            return (out, 1);
        }
        let n = usize::from(self.len);
        for i in 0..n {
            out[i] = self.items[i].api(compute_queue);
        }
        (out, n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::testgpu::Gpu;

    #[test]
    fn env_toggle_defaults_on_and_respects_opt_out() {
        assert!(exact_waits_for(None, None));
        assert!(exact_waits_for(Some("1"), None));
        assert!(!exact_waits_for(Some("0"), None));
        assert!(!exact_waits_for(Some("off"), None));
        assert!(!exact_waits_for(None, Some("0")));
        assert!(exact_waits_for(Some("1"), Some("0")), "DARNER_EXACT_WAITS takes precedence");
    }

    #[test]
    fn from_engine_sanitizes_and_skips_noops_and_rar() {
        // Pure SYNC_NONE -> ignored.
        assert_eq!(Wait::from_engine([SYNC_NONE, SYNC_NONE, ACCESS_NO_ACCESS, ACCESS_NO_ACCESS], false), None);
        // Pure read-to-read -> skipped.
        assert_eq!(
            Wait::from_engine([SYNC_PIXEL_SHADING, SYNC_COMPUTE_SHADING, ACCESS_SHADER_RESOURCE, ACCESS_CONSTANT_BUFFER], false),
            None
        );
        // Compute UAV -> Indirect + SRV preserved bit-exact.
        let w = Wait::from_engine(
            [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING | SYNC_EXECUTE_INDIRECT, ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE | ACCESS_INDIRECT_ARGUMENT],
            false,
        )
        .expect("valid write-to-read wait");
        assert_eq!(w, Wait::WINDOWS);
        // Unknown non-split Xbox bit (bit 28) is stripped safely when paired with known sync bits.
        let stripped = Wait::from_engine([SYNC_COMPUTE_SHADING | 0x1000_0000, SYNC_COMPUTE_SHADING, ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS], false).unwrap();
        assert_eq!(stripped.sync_before, SYNC_COMPUTE_SHADING);
        // Wave 11: `SYNC_SPLIT` (`0x8000_0000`), unknown-only sync bits, `AccessBefore = DEPTH_STENCIL_WRITE`, and
        // `AccessBefore = COMMON -> non-COMMON` MUST upgrade legally (never `SYNC_NONE` and never `E_INVALIDARG`!).
        let split_end = Wait::from_engine([SYNC_SPLIT, SYNC_PIXEL_SHADING, ACCESS_NO_ACCESS, ACCESS_SHADER_RESOURCE], false).unwrap();
        assert_eq!(split_end, Wait::FULL);
        let split_begin = Wait::from_engine([SYNC_COMPUTE_SHADING, SYNC_SPLIT, ACCESS_UNORDERED_ACCESS, ACCESS_NO_ACCESS], false).unwrap();
        assert_eq!((split_begin.sync_before, split_begin.access_before), (SYNC_COMPUTE_SHADING, ACCESS_UNORDERED_ACCESS));
        assert_eq!((split_begin.sync_after, split_begin.access_after), (SYNC_ALL, ACCESS_COMMON));
        let unknown_only = Wait::from_engine([0x1000_0000, SYNC_COMPUTE_SHADING, ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE], false).unwrap();
        assert_eq!(unknown_only, Wait::FULL);
        let ds_write_global = Wait::from_engine([SYNC_DEPTH_STENCIL, SYNC_PIXEL_SHADING, ACCESS_DEPTH_STENCIL_WRITE, ACCESS_SHADER_RESOURCE], false).unwrap();
        assert_eq!(ds_write_global, Wait::FULL);
        let common_to_srv = Wait::from_engine([SYNC_ALL, SYNC_PIXEL_SHADING, ACCESS_COMMON, ACCESS_SHADER_RESOURCE], false).unwrap();
        assert_eq!(common_to_srv, Wait::FULL);
        let clear_uav_common = Wait::from_engine([SYNC_CLEAR_UAV, SYNC_COMPUTE_SHADING, ACCESS_COMMON, ACCESS_COMMON], false).unwrap();
        assert_eq!((clear_uav_common.sync_before, clear_uav_common.access_before), (SYNC_ALL, ACCESS_COMMON));
        // Compute queue strips graphics-only sync & access bits when valid compute bits remain, and upgrades graphics-only halves safely.
        let cq = Wait::from_engine([SYNC_RENDER_TARGET | SYNC_COMPUTE_SHADING, SYNC_PIXEL_SHADING | SYNC_COMPUTE_SHADING, ACCESS_RENDER_TARGET | ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE], true).unwrap();
        assert_eq!(cq.sync_before, SYNC_COMPUTE_SHADING);
        assert_eq!(cq.sync_after, SYNC_COMPUTE_SHADING);
        assert_eq!(cq.access_before, ACCESS_UNORDERED_ACCESS);
        assert_eq!(cq.access_after, ACCESS_SHADER_RESOURCE);
        let cq_gfx_only = Wait::from_engine([SYNC_RENDER_TARGET, SYNC_COMPUTE_SHADING, ACCESS_RENDER_TARGET, ACCESS_SHADER_RESOURCE], true).unwrap();
        assert_eq!(cq_gfx_only, Wait::FULL);
    }

    #[test]
    fn coalesces_up_to_six_distinct_waits_and_merges_matching_scopes() {
        let mut w = Waits::NONE;
        assert!(w.is_none());
        // Same sync -> merges accesses.
        w.add(Wait { sync_before: SYNC_COMPUTE_SHADING, sync_after: SYNC_COMPUTE_SHADING, access_before: ACCESS_UNORDERED_ACCESS, access_after: ACCESS_UNORDERED_ACCESS });
        w.add(Wait { sync_before: SYNC_COMPUTE_SHADING, sync_after: SYNC_COMPUTE_SHADING, access_before: ACCESS_UNORDERED_ACCESS, access_after: ACCESS_SHADER_RESOURCE });
        assert_eq!(w.len, 1);
        assert_eq!(w.items[0], Wait::SUMS);
        // Same access -> merges syncs.
        w.add(Wait { sync_before: SYNC_PIXEL_SHADING, sync_after: SYNC_COMPUTE_SHADING, access_before: ACCESS_UNORDERED_ACCESS, access_after: ACCESS_UNORDERED_ACCESS | ACCESS_SHADER_RESOURCE });
        assert_eq!(w.len, 1);
        assert_eq!(w.items[0].sync_before, SYNC_COMPUTE_SHADING | SYNC_PIXEL_SHADING);
        // Distinct scopes accumulate up to MAX_BARRIERS (6), and 7th merges into slot 0 without panic or FULL escalation.
        for extra in [
            Wait::COPY_WRITE,
            Wait::WINDOWS,
            Wait::CUT_IN,
            Wait::CUT_OUT,
            Wait::PRE_RT,
            Wait::POST_RT,
        ] {
            w.add(extra);
        }
        assert!(!w.is_full());
        assert_eq!(w.len as usize, MAX_BARRIERS);
        // FULL subsumes all.
        w.add(Wait::FULL);
        assert!(w.is_full());
        assert_eq!(w.to_api(false, true).1, 1);
    }

    #[test]
    fn all_named_waits_execute_cleanly_on_live_gpu() {
        use windows::core::Interface;
        let Some(gpu) = Gpu::get() else { return };
        let work = crate::render::testgpu::committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 256, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let named: &[(&str, Wait)] = &[
            ("FULL", Wait::FULL),
            ("SHADING_UAV", Wait::SHADING_UAV),
            ("COMPUTE_UAV", Wait::COMPUTE_UAV),
            ("LEAVE_NO_TARGET", Wait::LEAVE_NO_TARGET),
            ("COPY_WRITE", Wait::COPY_WRITE),
            ("WINDOWS", Wait::WINDOWS),
            ("SUMS", Wait::SUMS),
            ("CUT_IN", Wait::CUT_IN),
            ("CUT_OUT", Wait::CUT_OUT),
            ("PRE_RT", Wait::PRE_RT),
            ("POST_RT", Wait::POST_RT),
            ("ENGINE_SPLIT_END", Wait::from_engine([SYNC_SPLIT, SYNC_PIXEL_SHADING, ACCESS_NO_ACCESS, ACCESS_SHADER_RESOURCE], false).unwrap()),
            ("ENGINE_SPLIT_BEGIN", Wait::from_engine([SYNC_COMPUTE_SHADING, SYNC_SPLIT, ACCESS_UNORDERED_ACCESS, ACCESS_NO_ACCESS], false).unwrap()),
            ("ENGINE_DS_WRITE", Wait::from_engine([SYNC_DEPTH_STENCIL, SYNC_PIXEL_SHADING, ACCESS_DEPTH_STENCIL_WRITE, ACCESS_SHADER_RESOURCE], false).unwrap()),
            ("ENGINE_COMMON_TO_SRV", Wait::from_engine([SYNC_ALL, SYNC_PIXEL_SHADING, ACCESS_COMMON, ACCESS_SHADER_RESOURCE], false).unwrap()),
            ("ENGINE_CLEAR_UAV_COMMON", Wait::from_engine([SYNC_CLEAR_UAV, SYNC_COMPUTE_SHADING, ACCESS_COMMON, ACCESS_COMMON], false).unwrap()),
            ("ENGINE_EXEC_ONLY", Wait::from_engine([SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING, ACCESS_NO_ACCESS, ACCESS_NO_ACCESS], false).unwrap()),
        ];
        // Drain any prior test's intentional debug messages from the shared InfoQueue.
        let _ = gpu.complaints();
        for &(name, wait) in named {
            // SAFETY: fresh command list per barrier so any validation error pinpoints the exact wait & info-queue message.
            unsafe {
                let a: ID3D12CommandAllocator = gpu.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("allocator");
                let l: ID3D12GraphicsCommandList = gpu.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &a, None).expect("list");
                let l: ID3D12GraphicsCommandList7 = l.cast().expect("list 7");
                // Bracket with real GPU work so D3D12 debug does not warn about barrier-only command lists.
                let wbi = D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: work.GetGPUVirtualAddress(), Value: 1 };
                l.WriteBufferImmediate(1, &wbi, None);
                let b = wait.api(false);
                let grp = D3D12_BARRIER_GROUP {
                    Type: D3D12_BARRIER_TYPE_GLOBAL,
                    NumBarriers: 1,
                    Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &b },
                };
                l.Barrier(&[grp]);
                l.WriteBufferImmediate(1, &wbi, None);
                let close = l.Close();
                let said = gpu.complaints();
                assert!(close.is_ok(), "{name} Direct Close failed: {close:?}; complaints: {}", said.join(" | "));
                assert!(said.is_empty(), "{name} Direct complaints: {}", said.join(" | "));
                gpu.execute(&l);
                let exec_said = gpu.complaints();
                assert!(exec_said.is_empty(), "{name} Direct Execute complaints: {}", exec_said.join(" | "));
            }
        }
        // Also verify compute-queue sanitization (`api(true)`) closes cleanly on a real `D3D12_COMMAND_LIST_TYPE_COMPUTE` list.
        for &(name, wait) in named {
            // SAFETY: fresh compute command list per barrier.
            unsafe {
                let a: ID3D12CommandAllocator = gpu.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE).expect("compute allocator");
                let l: ID3D12GraphicsCommandList = gpu.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COMPUTE, &a, None).expect("compute list");
                let l: ID3D12GraphicsCommandList7 = l.cast().expect("compute list 7");
                let b = wait.api(true);
                let grp = D3D12_BARRIER_GROUP {
                    Type: D3D12_BARRIER_TYPE_GLOBAL,
                    NumBarriers: 1,
                    Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &b },
                };
                l.Barrier(&[grp]);
                let close = l.Close();
                let said = gpu.complaints();
                assert!(close.is_ok(), "{name} Compute Close failed: {close:?}; complaints: {}", said.join(" | "));
                assert!(said.is_empty(), "{name} Compute complaints: {}", said.join(" | "));
            }
        }
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }
}
