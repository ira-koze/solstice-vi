//! Views of the textures a recorder draws into.
//!
//! The engine's target and depth views are descriptors of its own heaps; a recorder has two small heaps of ours and makes a view the first
//! time it binds one. A command list takes a target's descriptor in when it is bound, so a slot is free for another as soon as the
//! heap is full: nothing reads it later.
use std::sync::Arc;

use windows::Win32::Graphics::Direct3D12::*;

use super::fast::Map;
use super::layouts::{Bound, Layout, Range};
use super::resources::{Name, What};
use super::textures::{Tex, Textures, as_desc};
use crate::d3d::err;
use crate::title::get;

const COLOURS: u32 = 512;
const DEPTHS: u32 = 128;

/// What an engine's target view shows: the texture's object, its description and the view's words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Shows {
    pub(crate) object: usize,
    pub(crate) shape: [u32; 14],
    pub(crate) words: Option<[u32; 6]>,
}

/// What the engine's device writes for such a view into the 128 bytes there are for it ([`super::device`]).
#[repr(C)]
struct Record {
    tag: u32,
    described: u32,
    object: Name,
    words: [u32; 6],
}

/// Of targets, and of depth.
const TAGS: [u32; 2] = [u32::from_le_bytes(*b"tgPC"), u32::from_le_bytes(*b"dpPC")];

/// Writes the view of an object for the engine (`depth`: as depth; `words`: the view's description, if it has one).
///
/// # Safety
/// `record`: 128 bytes of the engine's for the view.
pub(super) unsafe fn write(record: u64, depth: bool, object: usize, words: Option<&[u32; 6]>) {
    let r = Record { tag: TAGS[usize::from(depth)], described: words.is_some().into(), object: Name::of(object), words: words.copied().unwrap_or_default() };
    // SAFETY: the caller's.
    unsafe { (record as *mut Record).write_unaligned(r) };
}

/// What such a view shows. `None`: it is none, or of nothing.
///
/// # Safety
/// `record`: 128 bytes of the engine's for one, or 0.
unsafe fn read(record: u64, depth: bool) -> Option<Shows> {
    if record == 0 {
        return None;
    }
    // SAFETY: the caller's.
    let r = unsafe { (record as *const Record).read_unaligned() };
    if r.tag != TAGS[usize::from(depth)] {
        return None;
    }
    match r.object.what()? {
        What::Texture { desc, .. } => Some(Shows { object: r.object.object, shape: desc, words: (r.described != 0).then_some(r.words) }),
        What::Buffer { .. } => None,
    }
}

/// A target view of ours. (It does not keep its texture alive: every recorder has hundreds of these, for longer than the engine has the textures.)
pub(crate) struct Target {
    shows: Shows,
    /// The number of its texture.
    of: u32,
    pub(crate) at: D3D12_CPU_DESCRIPTOR_HANDLE,
    /// The part and layout for each plane it is bound with.
    pub(crate) bound: Vec<(Range, Layout)>,
}

impl Target {
    /// The format it is seen in, as the engine has it.
    pub(crate) fn format(&self) -> u32 {
        self.shows.words.map(|w| w[0]).filter(|f| *f != 0).unwrap_or(self.shows.shape[8])
    }

    /// What it is bound as, with its texture.
    pub(crate) fn with<'a>(&'a self, tex: &'a Arc<Tex>) -> impl Iterator<Item = Bound> + 'a {
        self.bound.iter().map(|&(range, layout)| Bound { tex: tex.clone(), range, layout })
    }
}

struct Small {
    heap: ID3D12DescriptorHeap,
    step: usize,
    count: u32,
    next: u32,
}

impl Small {
    fn new(device: &ID3D12Device, kind: D3D12_DESCRIPTOR_HEAP_TYPE, count: u32) -> Result<Small, String> {
        // SAFETY: plain creations and queries.
        unsafe {
            let heap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: kind, NumDescriptors: count, ..Default::default() })
                .map_err(err("a heap for targets"))?;
            Ok(Small { heap, step: device.GetDescriptorHandleIncrementSize(kind) as usize, count, next: 0 })
        }
    }
    fn at(&self, n: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        // SAFETY: a plain query.
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: unsafe { self.heap.GetCPUDescriptorHandleForHeapStart() }.ptr + n as usize * self.step }
    }
}

pub(crate) struct Targets {
    device: ID3D12Device,
    colour: Small,
    depth: Small,
    /// By the handle of the engine's view.
    known: [Map<u64, Target>; 2],
}

impl Targets {
    pub(crate) fn new(device: &ID3D12Device) -> Result<Targets, String> {
        Ok(Targets {
            device: device.clone(),
            colour: Small::new(device, D3D12_DESCRIPTOR_HEAP_TYPE_RTV, COLOURS)?,
            depth: Small::new(device, D3D12_DESCRIPTOR_HEAP_TYPE_DSV, DEPTHS)?,
            known: Default::default(),
        })
    }

    /// Makes sure that the targets of one draw find slots without going round: what was bound before may be written over.
    /// Returns `true` if either descriptor heap wrapped back to slot `0`, so callers caching CPU descriptor handles
    /// across `OMSetRenderTargets` must invalidate their cache (slot `0` will receive a new RTV/DSV at the same handle ptr).
    pub(crate) fn room(&mut self) -> bool {
        let mut wrapped = false;
        for (heap, known) in [&mut self.colour, &mut self.depth].into_iter().zip(&mut self.known) {
            if heap.next + 8 > heap.count {
                heap.next = 0;
                known.clear();
                wrapped = true;
            }
        }
        wrapped
    }

    /// The texture of the engine's target view object `view`, and our view of it.
    ///
    /// # Safety
    /// `view` is a target (`depth`: depth) view of the engine's, alive.
    pub(crate) unsafe fn get(&mut self, textures: &Textures, view: usize, depth: bool) -> Result<(Arc<Tex>, &Target), String> {
        // SAFETY: the caller's.
        let handle = unsafe { get::<u64>(view + 0x20) };
        // SAFETY: as above.
        let shows = unsafe { read(handle, depth) }.ok_or("a target view of nothing")?;
        if !depth
            && let Some(w) = shows.words.as_ref()
        {
            textures.note_view_format(shows.object, shows.shape[8], w[0], false);
        }
        let mut tex = textures.of(shows.object, &shows.shape).ok_or("a target without a texture")?;
        let known = &mut self.known[usize::from(depth)];
        if known.get(&handle).is_none_or(|t| t.shows != shows || t.of != tex.id) {
            let heap = if depth { &mut self.depth } else { &mut self.colour };
            debug_assert!(heap.next < heap.count, "room() was not asked for");
            let at = heap.at(heap.next);
            let mut resolved = tex.target_view(shows.words.as_ref(), depth);
            if resolved.is_none()
                && !depth
                && tex.dcc_narrowed
                && let Some(w) = shows.words.as_ref()
            {
                let asked_words = [w[0], 0, 0, 0, 0, 0, 0, 0, 0, 0];
                if let Some(asked) = tex.needs_wider_casts(Some(&asked_words), false)
                    && let Some(widened) = textures.widen_casts(shows.object, &shows.shape, asked)
                {
                    resolved = widened.target_view(shows.words.as_ref(), false);
                    tex = widened;
                }
            }
            let (words, part) = resolved
                .ok_or_else(|| format!("a target view the texture does not have: {:?} of {:?}", shows.words, tex.title))?;
            // SAFETY: a view of a live texture in a slot of ours.
            unsafe {
                if depth {
                    self.device.CreateDepthStencilView(&tex.resource, Some(&as_desc::<D3D12_DEPTH_STENCIL_VIEW_DESC, 6>(&words)), at);
                } else {
                    self.device.CreateRenderTargetView(&tex.resource, Some(&as_desc::<D3D12_RENDER_TARGET_VIEW_DESC, 6>(&words)), at);
                }
            }
            heap.next += 1;
            let bound = if depth {
                // The view says for each plane whether it is only tested against.
                (0..tex.planes.min(2))
                    .map(|p| (Range::of_part(&part, p), if words[2] >> p & 1 != 0 { Layout::DepthRead } else { Layout::Depth }))
                    .collect()
            } else {
                vec![(Range::of_part(&part, part.plane), Layout::Target)]
            };
            known.insert(handle, Target { shows, of: tex.id, at, bound });
        }
        Ok((tex, &known[&handle]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::resources;
    use crate::render::testgpu::Gpu;
    use crate::render::textures::TARGET;

    #[test]
    fn wave11_rtv_widens_narrowed_dcc_texture_proactively_and_reactively_live_gpu() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let mut targets = Targets::new(&gpu.device).expect("targets");

        let make_rt = |desc: [u32; 14]| resources::make(resources::Of { desc, heap: [0; 5], flags: 0, address: 0, clear: None, _memory: None }, None);

        // 1. Reactive path: texture is born narrowed (R8G8B8A8_UNORM = 28), then RTV requests cross-encoding R8G8B8A8_UINT (30).
        let shape = [3, 0, 0, 0, 64, 0, 64, 1 | (1 << 16), 28, 1, 0, 0, TARGET, 0u32];
        let obj1 = make_rt(shape);
        let narrow = textures.of(obj1, &shape).expect("initial narrowed RT");
        let mut rec1 = [0u8; 128];
        let mut view1 = [0u64; 8];
        view1[4] = rec1.as_mut_ptr() as u64;
        let rtv_uint = [30u32, 4, 0, 0, 0, 0]; // R8G8B8A8_UINT Texture2D RTV
        // SAFETY: local aligned test records.
        unsafe { write(view1[4], false, obj1, Some(&rtv_uint)) };
        targets.room();
        let (tex1, t1) = unsafe { targets.get(&textures, view1.as_ptr() as usize, false) }.expect("reactive RTV widen must succeed");
        assert!(!tex1.dcc_narrowed, "reactively widened RT must have full casts");
        assert_eq!(t1.format(), 30);
        if narrow.dcc_narrowed {
            assert_ne!(tex1.id, narrow.id);
        }

        // 2. Proactive path: unborn object gets cross-encoding RTV first -> born wide on first allocation (no reactive re-create!).
        let shape2 = [3, 0, 0, 0, 32, 0, 32, 1 | (1 << 16), 28, 1, 0, 0, TARGET, 0u32];
        let obj2 = make_rt(shape2);
        let mut rec2 = [0u8; 128];
        let mut view2 = [0u64; 8];
        view2[4] = rec2.as_mut_ptr() as u64;
        // SAFETY: local aligned test records.
        unsafe { write(view2[4], false, obj2, Some(&rtv_uint)) };
        targets.room();
        let (tex2, t2) = unsafe { targets.get(&textures, view2.as_ptr() as usize, false) }.expect("proactive wide RTV must succeed");
        assert!(!tex2.dcc_narrowed, "unborn cross-encoding RTV must allocate wide proactively");
        assert_eq!(t2.format(), 30);

        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    #[test]
    fn wave12_targets_room_reports_wrap_when_dsv_heap_recycles_slot_zero() {
        use crate::render::textures::DEPTH;

        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let mut targets = Targets::new(&gpu.device).expect("targets");

        let shape = [3, 0, 0, 0, 16, 0, 16, 1 | (1 << 16), 40, 1, 0, 0, DEPTH, 0u32]; // D32_FLOAT
        let dsv_desc = [40u32, 3, 0, 0, 0, 0]; // D32_FLOAT Texture2D DSV

        let mut recs = vec![[0u8; 128]; (DEPTHS as usize) + 2];
        let mut views = vec![[0u64; 8]; (DEPTHS as usize) + 2];
        let mut first_slot_ptr = 0usize;
        let mut first_tex_id = 0u32;

        // Fill `depth` heap until `next + 8 > DEPTHS` (121 unique views fill slots 0..=120 without wrapping).
        let before_wrap = (DEPTHS - 7) as usize; // 121
        for i in 0..before_wrap {
            let obj = resources::make(resources::Of { desc: shape, heap: [0; 5], flags: 0, address: 0, clear: None, _memory: None }, None);
            views[i][4] = recs[i].as_mut_ptr() as u64;
            // SAFETY: local aligned test records.
            unsafe { write(views[i][4], true, obj, Some(&dsv_desc)) };
            assert!(!targets.room(), "unexpected wrap at slot {i}");
            // SAFETY: live view pointing to local record.
            let (tex, t) = unsafe { targets.get(&textures, views[i].as_ptr() as usize, true) }.expect("dsv");
            if i == 0 {
                first_slot_ptr = t.at.ptr;
                first_tex_id = tex.id;
            }
        }

        // Next `room()` call sees `next == 121` (`121 + 8 > 128`), wraps to slot 0, and returns `true`!
        let mut cached_bound_rt_handles = Some((0u32, [0usize; 8], Some(first_slot_ptr)));
        let wrapped = targets.room();
        assert!(wrapped, "room() must report true when depth descriptor heap wraps back to slot 0");
        if wrapped {
            cached_bound_rt_handles = None;
        }
        assert!(cached_bound_rt_handles.is_none());

        // A brand new depth texture now allocates slot 0 (exact same CPU descriptor ptr as the first texture!).
        let obj_after = resources::make(resources::Of { desc: shape, heap: [0; 5], flags: 0, address: 0, clear: None, _memory: None }, None);
        views[before_wrap][4] = recs[before_wrap].as_mut_ptr() as u64;
        // SAFETY: local aligned test record.
        unsafe { write(views[before_wrap][4], true, obj_after, Some(&dsv_desc)) };
        let (tex_after, t_after) = unsafe { targets.get(&textures, views[before_wrap].as_ptr() as usize, true) }.expect("post-wrap dsv");
        assert_eq!(t_after.at.ptr, first_slot_ptr, "wrapped allocation reuses slot 0 CPU descriptor handle ptr");
        assert_ne!(tex_after.id, first_tex_id, "wrapped slot 0 holds a distinct texture that must not be elided");

        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }
}
