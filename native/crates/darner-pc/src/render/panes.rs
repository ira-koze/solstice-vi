//! Double glass that reflects one picture.
//!
//! Ported from Macko/hustler-amd `0ca8b35` (GPL-3.0-or-later).
//!
//! The engine draws two panes that lie one behind the other in turns, as a chessboard or the one in one pixel of four, and traces rays for some of
//! the pixels only, others every few frames. In a door whose two panes are not quite parallel (Vice City Heights, half a degree) those were
//! at times the one pane's and at times the other's, 4 of 16 frames, and all that is reflected jumped to the side and back. So before the rays are
//! chosen both get the direction of one of them. `DARNER_GLASS_PANES=0` (or `LARP_GLASS_PANES=0`): they keep their own.
use std::mem::{ManuallyDrop, transmute_copy};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_R32G32_UINT, DXGI_SAMPLE_DESC};

use crate::d3d::err;
use crate::render::textures::Tex;

/// The engine's program that chooses which pixels of glass get a ray (`CS_RayPrePass_Alpha`).
pub(super) const RAYS: u64 = 0xd2b1_69b8_2f67_ec5b;

const PROGRAM: &[u8] = include_bytes!("../../shaders/glass_panes.dxil");

/// Passes until a place in the heap is used again, and the views of one.
const TURNS: u32 = 256;
const VIEWS: u32 = 2;

pub(super) struct Panes {
    device: ID3D12Device,
    root: ID3D12RootSignature,
    program: ID3D12PipelineState,
    heap: ID3D12DescriptorHeap,
    step: u32,
    next: AtomicU32,
    /// What is written first, by size. (Those of sizes that are not drawn any more stay: a list may still use them, and there are few.)
    ours: Mutex<Vec<([u32; 2], ID3D12Resource)>>,
}

// SAFETY: D3D12 objects are free-threaded; every pass writes places of the heap of its own turn.
unsafe impl Send for Panes {}
// SAFETY: as above.
unsafe impl Sync for Panes {}

static PANES: OnceLock<Panes> = OnceLock::new();

#[inline]
pub(super) fn panes() -> Option<&'static Panes> {
    PANES.get()
}

fn disabled_by_env(darner: Option<&str>, larp: Option<&str>) -> bool {
    let off = |v: Option<&str>| v.is_some_and(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"));
    off(darner) || off(larp)
}

pub(super) fn install(device: &ID3D12Device) {
    if PANES.get().is_some()
        || disabled_by_env(std::env::var("DARNER_GLASS_PANES").ok().as_deref(), std::env::var("LARP_GLASS_PANES").ok().as_deref())
    {
        return;
    }
    match Panes::new(device) {
        Ok(p) => drop(PANES.set(p)),
        Err(why) => tracing::warn!("reflections: double glass stays as the engine has it: {why}"),
    }
}

/// Whether these are the glass's surfaces as we know them: 2D single-mip single-sample `R32G32_TYPELESS` (`15`) or
/// `R32G32_UINT` (`17`), non-depth, non-DCC-narrowed, and legally castable to `DXGI_FORMAT_R32G32_UINT` on D3D12 / RDNA 2.
pub(super) fn known(t: &Tex) -> bool {
    const TYPELESS: u32 = 15;
    let uint2 = DXGI_FORMAT_R32G32_UINT.0 as u32;
    let of = &t.title;
    [TYPELESS, uint2].contains(&t.format)
        && !t.dcc_narrowed
        && !t.depth()
        && of.dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D.0 as u32
        && of.width > 0
        && of.height > 0
        && of.samples <= 1
        && of.mips <= 1
        && of.depth <= 1
        && t.view_format(uint2, false, 0) == Some(uint2)
}

fn barrier_pair(list: &ID3D12GraphicsCommandList7, a: (&ID3D12Resource, Home, Home), b: (&ID3D12Resource, Home, Home)) {
    let one = |(t, from, to): (&ID3D12Resource, Home, Home)| D3D12_TEXTURE_BARRIER {
        SyncBefore: from.0,
        SyncAfter: to.0,
        AccessBefore: from.1,
        AccessAfter: to.1,
        LayoutBefore: from.2,
        LayoutAfter: to.2,
        // SAFETY: only lent for the call.
        pResource: unsafe { transmute_copy(t) },
        Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
        Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
    };
    let barriers = [one(a), one(b)];
    let group = D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_TEXTURE, NumBarriers: 2, Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: barriers.as_ptr() } };
    // SAFETY: an open list; the barriers live for the call.
    unsafe { list.Barrier(&[group]) };
}

type Home = (D3D12_BARRIER_SYNC, D3D12_BARRIER_ACCESS, D3D12_BARRIER_LAYOUT);
const HOME: Home = (D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_COMMON);
const READ: Home = (D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_ACCESS_SHADER_RESOURCE, D3D12_BARRIER_LAYOUT_SHADER_RESOURCE);
const WRITTEN: Home = (D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_ACCESS_UNORDERED_ACCESS, D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS);
const FROM: Home = (D3D12_BARRIER_SYNC_COPY, D3D12_BARRIER_ACCESS_COPY_SOURCE, D3D12_BARRIER_LAYOUT_COPY_SOURCE);
const TO: Home = (D3D12_BARRIER_SYNC_COPY, D3D12_BARRIER_ACCESS_COPY_DEST, D3D12_BARRIER_LAYOUT_COPY_DEST);

impl Panes {
    fn new(device: &ID3D12Device) -> Result<Panes, String> {
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let views = D3D12_DESCRIPTOR_HEAP_DESC { Type: kind, NumDescriptors: VIEWS * TURNS, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, NodeMask: 0 };
        // SAFETY: a program of ours with its root signature inside; the descriptions live for the calls.
        unsafe {
            let root: ID3D12RootSignature = device.CreateRootSignature(0, PROGRAM).map_err(err("the root signature for double glass"))?;
            let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: ManuallyDrop::new(Some(root.clone())),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: PROGRAM.as_ptr().cast(), BytecodeLength: PROGRAM.len() },
                ..Default::default()
            };
            let made = device.CreateComputePipelineState(&desc);
            ManuallyDrop::drop(&mut desc.pRootSignature);
            let program = made.map_err(err("the program for double glass"))?;
            let heap = device.CreateDescriptorHeap(&views).map_err(err("the views for double glass"))?;
            let step = device.GetDescriptorHandleIncrementSize(kind);
            Ok(Panes { device: device.clone(), root, program, heap, step, next: AtomicU32::new(0), ours: Mutex::default() })
        }
    }

    /// The texture of ours of this size.
    fn ours(&self, size: [u32; 2]) -> Option<ID3D12Resource> {
        let mut ours = self.ours.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, t)) = ours.iter().find(|(of, _)| *of == size) {
            return Some(t.clone());
        }
        let desc = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: size[0].into(),
            Height: size[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R32G32_UINT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut made: Option<ID3D12Resource> = None;
        let device: ID3D12Device10 = windows::core::Interface::cast(&self.device).ok()?;
        // SAFETY: a plain creation.
        unsafe { device.CreateCommittedResource3(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_BARRIER_LAYOUT_COMMON, None, None, None, &mut made) }.ok()?;
        tracing::info!("reflections: double glass reflects one picture, {}x{}", size[0], size[1]);
        ours.push((size, made.clone()?));
        made
    }

    /// Records the pass. The list's heaps, root signature and program are others afterwards.
    ///
    /// # Safety
    /// `list` is open and waits for what drew `surfaces`; it is [`known`], at home in the list, and lives until it has run.
    pub(super) unsafe fn record(&self, list: &ID3D12GraphicsCommandList7, surfaces: &Arc<Tex>) {
        let size = [surfaces.title.width as u32, surfaces.title.height];
        let Some(ours) = self.ours(size) else { return };
        let first = self.next.fetch_add(1, Relaxed) % TURNS * VIEWS;
        let read = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32G32_UINT,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } },
        };
        let written = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT(DXGI_FORMAT_R32G32_UINT.0),
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV::default() },
        };
        // SAFETY: only lent for the copy.
        let whole = |t: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
            pResource: unsafe { transmute_copy(t) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        // SAFETY: the caller's; places of the heap that are this pass's.
        unsafe {
            let start = self.heap.GetCPUDescriptorHandleForHeapStart().ptr;
            let at = |i: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start + ((first + i) * self.step) as usize };
            self.device.CreateShaderResourceView(&surfaces.resource, Some(&read), at(0));
            self.device.CreateUnorderedAccessView(&ours, None::<&ID3D12Resource>, Some(&written), at(1));
            barrier_pair(list, (&ours, HOME, WRITTEN), (&surfaces.resource, HOME, READ));
            list.SetDescriptorHeaps(&[Some(self.heap.clone())]);
            list.SetComputeRootSignature(&self.root);
            list.SetPipelineState(&self.program);
            list.SetComputeRoot32BitConstants(0, 2, size.as_ptr().cast(), 0);
            let table = self.heap.GetGPUDescriptorHandleForHeapStart().ptr + u64::from(first * self.step);
            list.SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: table });
            list.Dispatch(size[0].div_ceil(8), size[1].div_ceil(8), 1);
            barrier_pair(list, (&ours, WRITTEN, FROM), (&surfaces.resource, READ, TO));
            list.CopyTextureRegion(&whole(&surfaces.resource), 0, 0, 0, &whole(&ours), None);
            barrier_pair(list, (&surfaces.resource, TO, HOME), (&ours, FROM, HOME));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::testgpu::{Gpu, committed};
    use crate::render::textures::Shape;

    /// 64 texels a row are 512 bytes, which a copy likes.
    const W: u32 = 64;
    const H: u32 = 32;
    const ROW: u64 = 512;

    /// The two panes of the door in Vice City Heights, with the mark the engine puts above their directions.
    const FRONT: u32 = 0x4075_4f4e;
    const BEHIND: u32 = 0x4076_2f5c;

    fn surfaces(gpu: &Gpu) -> Arc<Tex> {
        let desc = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: W.into(),
            Height: H,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R32G32_UINT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let device: ID3D12Device10 = windows::core::Interface::cast(&gpu.device).unwrap();
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: a plain creation.
        unsafe { device.CreateCommittedResource3(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_BARRIER_LAYOUT_COMMON, None, None, None, &mut made) }.unwrap();
        let format = DXGI_FORMAT_R32G32_UINT.0 as u32;
        let title = Shape { dimension: 3, width: W.into(), height: H, depth: 1, mips: 1, format, samples: 1, flags: 0 };
        Arc::new(Tex {
            resource: made.unwrap(),
            id: 1,
            title,
            format,
            casts: vec![],
            dcc_narrowed: false,
            flags: 0,
            planes: 1,
            twins: [None, None],
            bytes: 0,
            in_place: None,
            laid: 0,
        })
    }

    /// What becomes of a piece of glass.
    fn run(gpu: &Gpu, of: impl Fn(u32, u32) -> (u32, f32)) -> Vec<(u32, f32)> {
        let glass = surfaces(gpu);
        assert!(known(&glass));
        let bytes = ROW * u64::from(H);
        let from = committed(&gpu.device, D3D12_HEAP_TYPE_UPLOAD, bytes, D3D12_RESOURCE_FLAG_NONE);
        let back = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, bytes, D3D12_RESOURCE_FLAG_NONE);
        let footprint = D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R32G32_UINT, Width: W, Height: H, Depth: 1, RowPitch: ROW as u32 };
        // SAFETY: only lent for the copies.
        let rows = |r: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
            pResource: unsafe { transmute_copy(r) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: 0, Footprint: footprint } },
        };
        // SAFETY: as above.
        let whole = || D3D12_TEXTURE_COPY_LOCATION {
            pResource: unsafe { transmute_copy(&glass.resource) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        let panes = Panes::new(&gpu.device).unwrap();
        // SAFETY: mapped, and written inside; everything outlives the lists, which are over when `run` returns.
        unsafe {
            let mut p = std::ptr::null_mut();
            from.Map(0, None, Some(&mut p)).unwrap();
            for i in 0..W * H {
                p.cast::<(u32, f32)>().add(i as usize).write(of(i % W, i / W));
            }
            gpu.run(|l| l.CopyTextureRegion(&whole(), 0, 0, 0, &rows(&from), None));
            gpu.run(|l| panes.record(l, &glass));
            gpu.run(|l| l.CopyTextureRegion(&rows(&back), 0, 0, 0, &whole(), None));
        }
        let word = |b: &[u8]| u32::from_le_bytes(b.try_into().unwrap());
        gpu.read_buffer(&back, 0, bytes).chunks_exact(8).map(|b| (word(&b[..4]), f32::from_bits(word(&b[4..])))).collect()
    }

    #[test]
    fn two_panes_get_one_direction() {
        assert!(!disabled_by_env(None, None));
        assert!(disabled_by_env(Some("0"), None));
        assert!(disabled_by_env(None, Some("0")));
        let Some(gpu) = Gpu::get() else { return };
        let _ = gpu.complaints();
        // (As the engine draws them: a chessboard, or the one pane in one pixel of four.)
        let patterns: [fn(u32, u32) -> bool; 3] = [|x, y| (x + y) % 2 == 0, |x, y| x % 2 == 0 && y % 2 == 1, |x, y| !(x % 2 == 0 && y % 2 == 1)];
        patterns.into_iter().for_each(|front| one_direction(&gpu, front));
    }

    fn one_direction(gpu: &Gpu, front: fn(u32, u32) -> bool) {
        // (A frame of no glass around it, and other marks on the pane behind, which stay.)
        let inside = |x: u32, y: u32| (4..60).contains(&x) && (4..28).contains(&y);
        let of = |x: u32, y: u32| match (inside(x, y), front(x, y)) {
            (false, _) => (0, 0.0),
            (true, true) => (FRONT, 0.01098),
            (true, _) => (BEHIND | 0x0300_0000, 0.01097),
        };
        let now = run(gpu, of);
        let mut ways = std::collections::BTreeSet::new();
        for (i, &(word, depth)) in now.iter().enumerate() {
            let (x, y) = (i as u32 % W, i as u32 / W);
            let was = of(x, y);
            assert_eq!((word >> 24, depth), (was.0 >> 24, was.1), "{x} {y}");
            // (At the edge a pixel may have nothing to both sides of it.)
            if (5..59).contains(&x) && (5..27).contains(&y) {
                ways.insert(word & 0xff_ffff);
            }
        }
        assert_eq!(ways.len(), 1, "{ways:x?}");
        assert!([FRONT, BEHIND].map(|w| w & 0xff_ffff).contains(ways.first().unwrap()));
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    #[test]
    fn other_glass_stays_as_it_is() {
        let Some(gpu) = Gpu::get() else { return };
        let _ = gpu.complaints();
        let chess = |x: u32, y: u32| (x + y) % 2 == 0;
        let cases: [(&str, &dyn Fn(u32, u32) -> (u32, f32)); 4] = [
            ("one pane", &|_, _| (FRONT, 0.01)),
            ("a bent pane", &|x, y| (0x40_0000 + ((0x700 + 4 * y) << 12) + 0x600 + 6 * x, 0.01)),
            ("panes far behind each other", &|x, y| if chess(x, y) { (FRONT, 0.01) } else { (BEHIND, 0.008) }),
            ("panes that face different ways", &|x, y| if chess(x, y) { (FRONT, 0.01) } else { (0x4080_0800, 0.01) }),
        ];
        for (what, of) in cases {
            let now = run(&gpu, of);
            assert!(now.iter().enumerate().all(|(i, &t)| t == of(i as u32 % W, i as u32 / W)), "{what}");
        }
        // Reject DCC-narrowed, incompatible-cast, or non-2D surfaces before creating an `R32G32_UINT` SRV.
        let mut narrowed = surfaces(&gpu);
        Arc::get_mut(&mut narrowed).unwrap().dcc_narrowed = true;
        assert!(!known(&narrowed));
        let mut incompatible_cast = surfaces(&gpu);
        {
            let t = Arc::get_mut(&mut incompatible_cast).unwrap();
            t.format = 15; // DXGI_FORMAT_R32G32_TYPELESS
            t.casts = vec![16]; // R32G32_FLOAT only (excludes R32G32_UINT = 17)
        }
        assert!(!known(&incompatible_cast));
        let mut non_2d = surfaces(&gpu);
        Arc::get_mut(&mut non_2d).unwrap().title.dimension = 4;
        assert!(!known(&non_2d));
        // Live GPU verification on the real GTA VI configuration: `DXGI_FORMAT_R32G32_TYPELESS` (`15`) + `ALLOW_RENDER_TARGET`.
        let rt_desc = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: W.into(),
            Height: H,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32G32_TYPELESS,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let dev10: ID3D12Device10 = windows::core::Interface::cast(&gpu.device).unwrap();
        let mut rt_res: Option<ID3D12Resource> = None;
        // SAFETY: plain D3D12 resource creation on test device.
        unsafe { dev10.CreateCommittedResource3(&heap, D3D12_HEAP_FLAG_NONE, &rt_desc, D3D12_BARRIER_LAYOUT_COMMON, None, None, None, &mut rt_res) }.unwrap();
        let typeless_rt = Arc::new(Tex {
            resource: rt_res.unwrap(),
            id: 2,
            title: Shape { dimension: 3, width: W.into(), height: H, depth: 1, mips: 1, format: 15, samples: 1, flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0 as u32 },
            format: 15,
            casts: vec![],
            dcc_narrowed: false,
            flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0 as u32,
            planes: 1,
            twins: [None, None],
            bytes: 0,
            in_place: None,
            laid: 0,
        });
        assert!(known(&typeless_rt));
        let panes = Panes::new(&gpu.device).unwrap();
        // SAFETY: live command list & valid `COMMON`-home typeless RT.
        unsafe { gpu.run(|l| panes.record(l, &typeless_rt)) };
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }
}
