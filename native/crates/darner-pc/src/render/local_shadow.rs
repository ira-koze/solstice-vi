//! Isolates sporadic auxiliary full-clears and draws that reuse a live
//! `1024x1024 D16_UNORM` local shadow map after the scene's depth pass, giving
//! the auxiliary list a private write-only scratch depth texture so the main
//! shadow map stays intact for lighting SRV reads.
//!
//! Ported from `larp-more-better` / `skuza-oss/vodka` #3392 (`aaa04468`, GPL-3.0-or-later),
//! adapted for `darner-pc`'s Enhanced-Barrier command recorder with 6-frame GPU retirement
//! and live [`super::bisect::local_shadow_guard`] toggling.
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use super::bisect;
use super::textures::Tex;

/// Retail local-shadow main depth-pass shader pairs `(vertex_hash, pixel_hash)` that qualify
/// a `1024x1024 D16_UNORM` depth target as a recurring main-view local shadow map.
const SKIN_PAIR: (u64, u64) = (0xf0c7_efd2_aceb_2aaa, 0x7d85_c9ca_b3c8_0721);
const LINEAR_PAIR: (u64, u64) = (0x75dd_8eca_4899_1f6f, 0x66a5_8953_109d_f25c);
/// Frames before a retired scratch depth texture returns to the idle pool (matches `darner-pc` `FRAMES`).
const RETIRE_FRAMES: u64 = 6;

mod history {
    //! Track a recurring main-view local-shadow depth target without retaining game resources.
    #[derive(Default)]
    pub(super) struct History {
        key: (u32, usize),
        last: u64,
        streak: u32,
    }

    impl History {
        pub(super) fn observe(&mut self, key: (u32, usize), frame: u64) {
            if self.key == key && self.last == frame {
                return;
            }
            let consecutive = self.key == key && self.last.checked_add(1) == Some(frame);
            self.streak = if consecutive { self.streak.saturating_add(1) } else { 1 };
            self.key = key;
            self.last = frame;
        }

        pub(super) fn matches(&self, key: (u32, usize), frame: u64) -> bool {
            self.streak >= 2 && key == self.key && frame.checked_sub(self.last).is_some_and(|age| age <= 3)
        }
    }

    #[cfg(test)]
    mod tests {
        use super::History;
        const MAP: (u32, usize) = (1, 2);

        #[test]
        fn requires_two_distinct_consecutive_frames() {
            let mut h = History::default();
            h.observe(MAP, 20);
            h.observe(MAP, 20);
            assert!(!h.matches(MAP, 21));
            h.observe(MAP, 22);
            assert!(!h.matches(MAP, 22));
            h.observe(MAP, 23);
            assert!(h.matches(MAP, 23));
            assert!(h.matches(MAP, 26));
            assert!(!h.matches(MAP, 27));
            assert!(!h.matches(MAP, 22));
        }

        #[test]
        fn a_recycled_address_must_requalify() {
            let mut h = History::default();
            h.observe(MAP, 1);
            h.observe(MAP, 2);
            assert!(!h.matches((1, 3), 2));
            assert!(!h.matches((3, 2), 2));
            h.observe((1, 3), 3);
            assert!(!h.matches((1, 3), 4));
            assert!(!h.matches(MAP, 4));
        }
    }
}

use history::History;

/// Frames in a row that asked for a diversion. The extra clear comes for a frame or two;
/// one that comes every frame is the map's own and is left alone.
#[derive(Default)]
struct Run {
    last: u64,
    frames: u32,
}

impl Run {
    const LIMIT: u32 = 4;

    /// Whether `frame` may still be diverted. Frame numbers may skip by up to 3.
    fn allows(&mut self, frame: u64) -> bool {
        if frame > self.last {
            self.frames = if frame - self.last <= 3 { self.frames.saturating_add(1) } else { 1 };
            self.last = frame;
        }
        self.frames <= Self::LIMIT
    }
}

/// A private `1024x1024 R16_TYPELESS` (`D16_UNORM` DSV) depth texture kept permanently in
/// `D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_WRITE`, never exposed to any title descriptor or SRV.
struct Scratch {
    _texture: ID3D12Resource,
    _heap: ID3D12DescriptorHeap,
    handle: D3D12_CPU_DESCRIPTOR_HANDLE,
}

// SAFETY: D3D12 resources and descriptor heaps are free-threaded.
unsafe impl Send for Scratch {}

impl Scratch {
    fn make(device: &ID3D12Device) -> windows::core::Result<Self> {
        let device10: ID3D12Device10 = device.cast()?;
        let desc = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 1024,
            Height: 1024,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R16_TYPELESS,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
            ..Default::default()
        };
        let props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut texture: Option<ID3D12Resource> = None;
        // SAFETY: single-slice private depth texture created via Enhanced Barriers in `DEPTH_STENCIL_WRITE`.
        unsafe {
            device10.CreateCommittedResource3(
                &props,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_WRITE,
                None,
                None,
                None,
                &mut texture,
            )?;
            let texture = texture.ok_or_else(windows::core::Error::empty)?;
            let heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_DSV,
                NumDescriptors: 1,
                ..Default::default()
            })?;
            let handle = heap.GetCPUDescriptorHandleForHeapStart();
            let view = D3D12_DEPTH_STENCIL_VIEW_DESC {
                Format: DXGI_FORMAT_D16_UNORM,
                ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            device.CreateDepthStencilView(&texture, Some(&view), handle);
            Ok(Self { _texture: texture, _heap: heap, handle })
        }
    }
}

#[derive(Default)]
struct PoolState {
    history: History,
    run: Run,
    idle: Vec<Scratch>,
    /// Retired scratches waiting `RETIRE_FRAMES` before reuse so GPU lists reading/writing them finish first.
    retiring: VecDeque<(u64, Scratch)>,
    diverted: u64,
}

/// Shared across all recorders in [`super::recorder::Renderer`].
#[derive(Default)]
pub(crate) struct Pool {
    state: Mutex<PoolState>,
}

impl Pool {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub(crate) fn frame(&self, now: u64) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while state.retiring.front().is_some_and(|(since, _)| since + RETIRE_FRAMES <= now) {
            let (_, scratch) = state.retiring.pop_front().expect("just seen");
            if state.idle.len() < 4 {
                state.idle.push(scratch);
            }
        }
    }

    pub(crate) fn diverted(&self) -> u64 {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).diverted
    }
}

/// Returns whether a texture matches the retail `1024x1024` single-slice, single-sample `D16_UNORM` / `R16_TYPELESS` local shadow map.
fn eligible_tex(tex: &Tex, dsv_format: u32) -> bool {
    let t = &tex.title;
    dsv_format == DXGI_FORMAT_D16_UNORM.0 as u32
        && t.width == 1024
        && t.height == 1024
        && t.mips <= 1
        && t.slices() == 1
        && t.samples == 1
        && tex.depth()
        && matches!(DXGI_FORMAT(tex.format as i32), DXGI_FORMAT_R16_TYPELESS | DXGI_FORMAT_D16_UNORM)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Empty,
    Skin,
    Pair,
    Other,
    Private,
}

/// Per-recorder state for the currently open Direct command list.
pub(crate) struct OnList {
    pool: Arc<Pool>,
    phase: Phase,
    key: (u32, usize),
    handle: D3D12_CPU_DESCRIPTOR_HANDLE,
    lease: Option<Scratch>,
}

impl OnList {
    pub(crate) fn new(pool: &Arc<Pool>) -> Self {
        Self {
            pool: Arc::clone(pool),
            phase: Phase::Empty,
            key: (0, 0),
            handle: D3D12_CPU_DESCRIPTOR_HANDLE::default(),
            lease: None,
        }
    }

    /// Resets per-list tracking when a new command list opens.
    pub(crate) fn begin(&mut self, compute_queue: bool) {
        debug_assert!(self.lease.is_none());
        self.phase = if !compute_queue && bisect::local_shadow_guard() { Phase::Empty } else { Phase::Other };
        self.key = (0, 0);
        self.handle = D3D12_CPU_DESCRIPTOR_HANDLE::default();
    }

    /// Finalizes the closing list: publishes recurring `PAIR` observations and safely retires any leased scratch.
    pub(crate) fn finish(&mut self, worked: bool, frame: u64) {
        if worked && self.phase == Phase::Pair && bisect::local_shadow_guard() {
            self.pool.state.lock().unwrap_or_else(|e| e.into_inner()).history.observe(self.key, frame);
        }
        if let Some(scratch) = self.lease.take() {
            let mut state = self.pool.state.lock().unwrap_or_else(|e| e.into_inner());
            if worked {
                state.retiring.push_back((frame, scratch));
            } else if state.idle.len() < 4 {
                state.idle.push(scratch);
            }
        }
        self.phase = Phase::Other;
        self.key = (0, 0);
        self.handle = D3D12_CPU_DESCRIPTOR_HANDLE::default();
    }

    /// Returns the private scratch DSV handle if this open list has diverted `tex`.
    #[inline]
    pub(crate) fn diverted_handle(&self, tex: &Tex) -> Option<D3D12_CPU_DESCRIPTOR_HANDLE> {
        let key = (tex.id, tex.resource.as_raw() as usize);
        (self.phase == Phase::Private && self.key == key).then_some(self.handle)
    }

    /// Observes a depth draw with shader hashes `(vertex, pixel)`.
    #[inline]
    pub(crate) fn drawn(&mut self, tex: &Tex, vertex: Option<u64>, pixel: Option<u64>) {
        let key = (tex.id, tex.resource.as_raw() as usize);
        match self.phase {
            Phase::Other | Phase::Private => {}
            Phase::Empty => {
                if is_pair(vertex, pixel, SKIN_PAIR) {
                    self.key = key;
                    self.phase = Phase::Skin;
                } else {
                    self.phase = Phase::Other;
                }
            }
            _ if self.key != key => self.phase = Phase::Other,
            Phase::Skin if is_pair(vertex, pixel, LINEAR_PAIR) => self.phase = Phase::Pair,
            _ => {}
        }
    }

    /// Evaluates a depth clear of `tex` (`dsv_format`) on an open Direct list.
    /// Returns `Some(private_dsv)` when the clear is a sporadic auxiliary clear targeting the live main
    /// `1024x1024 D16_UNORM` shadow map, keeping the real shadow map completely untouched!
    pub(crate) fn clear(
        &mut self,
        device: &ID3D12Device,
        tex: &Tex,
        dsv_format: u32,
        frame: u64,
    ) -> Option<D3D12_CPU_DESCRIPTOR_HANDLE> {
        if !bisect::local_shadow_guard() {
            return None;
        }
        let key = (tex.id, tex.resource.as_raw() as usize);
        match self.phase {
            Phase::Other => return None,
            Phase::Private => return (self.key == key).then_some(self.handle),
            Phase::Empty => self.phase = Phase::Other,
            Phase::Skin | Phase::Pair => {
                self.phase = Phase::Other;
                return None;
            }
        }
        if !eligible_tex(tex, dsv_format) {
            return None;
        }
        let idle = {
            let mut state = self.pool.state.lock().unwrap_or_else(|e| e.into_inner());
            if !state.history.matches(key, frame) || !state.run.allows(frame) {
                return None;
            }
            state.diverted += 1;
            state.idle.pop()
        };
        let scratch = match idle {
            Some(s) => s,
            None => Scratch::make(device)
                .map_err(|error| tracing::warn!(%error, "local shadow scratch unavailable, keeping original target"))
                .ok()?,
        };
        let handle = scratch.handle;
        self.lease = Some(scratch);
        self.key = key;
        self.handle = handle;
        self.phase = Phase::Private;
        Some(handle)
    }
}

#[inline]
fn is_pair(a: Option<u64>, b: Option<u64>, pair: (u64, u64)) -> bool {
    (a == Some(pair.0) && b == Some(pair.1)) || (a == Some(pair.1) && b == Some(pair.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::testgpu::Gpu;
    use crate::render::textures::{Shape, Tex};

    fn make_d16_tex(device: &ID3D12Device, id: u32) -> Tex {
        let scratch = Scratch::make(device).expect("d16 tex");
        Tex {
            id,
            resource: scratch._texture,
            twins: [None, None],
            format: DXGI_FORMAT_R16_TYPELESS.0 as u32,
            casts: vec![DXGI_FORMAT_D16_UNORM.0 as u32, DXGI_FORMAT_R16_UNORM.0 as u32],
            dcc_narrowed: false,
            flags: 2,
            planes: 1,
            bytes: 1024 * 1024 * 2,
            title: Shape {
                dimension: 3,
                width: 1024,
                height: 1024,
                depth: 1,
                mips: 1,
                format: 54,
                samples: 1,
                flags: 2,
            },
            in_place: None,
            laid: 0,
        }
    }

    #[test]
    fn a_clear_in_every_frame_is_left_alone_and_a_rare_one_is_not() {
        let mut r = Run::default();
        let asked: Vec<bool> = [100, 101, 101, 103, 104, 105, 108, 109].map(|f| r.allows(f)).into();
        assert_eq!(asked, [true, true, true, true, true, false, false, false]);
        assert!(r.allows(113) && r.allows(114));
    }

    #[test]
    fn wave13_local_shadow_guard_tracks_pair_and_diverts_sporadic_clear_on_live_gpu() {
        let Some(gpu) = Gpu::get() else { return };
        let pool = Pool::new();
        let main = make_d16_tex(&gpu.device, 42);
        let mut list = OnList::new(&pool);

        // Two consecutive frames observe SKIN -> LINEAR on the same 1024x1024 D16 target.
        for frame in [10u64, 11] {
            list.begin(false);
            list.drawn(&main, Some(SKIN_PAIR.0), Some(SKIN_PAIR.1));
            list.drawn(&main, Some(LINEAR_PAIR.0), Some(LINEAR_PAIR.1));
            assert_eq!(list.phase, Phase::Pair);
            list.finish(true, frame);
        }

        // Sporadic auxiliary list on frame 12 tries to clear the live main local shadow map -> diverted!
        list.begin(false);
        let scratch_dsv = list.clear(&gpu.device, &main, DXGI_FORMAT_D16_UNORM.0 as u32, 12).expect("diverted to private scratch");
        assert_eq!(list.diverted_handle(&main).map(|h| h.ptr), Some(scratch_dsv.ptr));
        assert_eq!(pool.diverted(), 1);

        // Execute a real D3D12 ClearDepthStencilView on the private scratch DSV to validate Enhanced Barriers + DSV format.
        gpu.run(|cmd| {
            // SAFETY: scratch texture created in `DEPTH_STENCIL_WRITE` with matching `D16_UNORM` DSV.
            unsafe { cmd.ClearDepthStencilView(scratch_dsv, D3D12_CLEAR_FLAG_DEPTH, 1.0, 0, None::<&[windows::Win32::Foundation::RECT]>) };
        });

        list.finish(true, 12);
        pool.frame(12 + RETIRE_FRAMES);
        assert_eq!(pool.state.lock().unwrap().idle.len(), 1, "retired scratch returned to idle pool after 6 frames");
        let complaints = gpu.complaints();
        assert!(complaints.is_empty(), "D3D12 debug complaints: {}", complaints.join(" | "));
    }
}
