//! The layouts of our textures in the list being recorded, and the barriers between its commands (`docs/PC_RENDER.md`, "Barriers").
//!
//! The rule that keeps lists independent of each other: every texture is at **home** (`COMMON`) when a list begins and when it ends. Home
//! is good for reading and copying on any queue, so only three things leave it: what shaders write, targets, and depth.
//!
//! * What shaders write is what the engine says: its barriers, and its note of the first state it wants a texture in in a segment
//!   ([`Tracker::state`]). That is remembered over the ends of our lists ([`Tracker::enter`]).
//! * A target is one as long as it is bound ([`Tracker::bind`]): the next draw into something else, a dispatch or a copy takes it back to
//!   what the engine said of it. So the engine's own barriers for its targets are not needed, and neither is its book-keeping of them.
//!
//! What a barrier waits for is everything in front of it: the engine's own lists do that too where it counts (its caches are flushed whole),
//! and it is right for every case. It costs this card 1 us, and no less with fewer stages. What does count is that a texture's barrier says
//! exactly what is done in the layout it is written in ([`Layout::uses`]): "anything by anybody" on both sides took 2.6 us instead of a half
//! (measured in `barriers_cost.rs`), and there are some hundred in a frame.
use std::sync::Arc;

use windows::Win32::Graphics::Direct3D12::*;

use super::decode::Part;
use super::fast::Map;
use super::textures::Tex;
use super::waits::{self, Wait, Waits};

/// `DARNER_NARROW_HOME_BARRIER=0`: revert `Layout::Home` texture barriers from narrow read/copy sync
/// (`SYNC_ALL_SHADING | SYNC_COPY`, `ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE | ACCESS_COPY_DEST`)
/// back to `SYNC_ALL / ACCESS_COMMON`. `Layout::Common` (cross-queue `aside` passes) always keeps full sync.
fn narrow_home_barrier_for(asked: Option<&str>) -> bool {
    !asked.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"))
}

fn narrow_home_barrier() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| narrow_home_barrier_for(std::env::var("DARNER_NARROW_HOME_BARRIER").ok().as_deref()))
}

/// `DARNER_SKIP_ENTER_FLUSH=0`: keep redundant `GlobalWait::FULL` in `Tracker::enter()` on consecutive Direct lists.
/// Default ON: previous Direct list's `leave()` already emitted `SYNC_ALL / ACCESS_COMMON`, saving `-426.6 us` median
/// (`-2.17 ms` p95 tail) across 200 lists/frame on live RX 6950 XT while keeping full flushes at segment/compute boundaries.
fn skip_enter_flush_for(asked: Option<&str>) -> bool {
    !asked.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"))
}

pub(crate) fn skip_enter_flush() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| skip_enter_flush_for(std::env::var("DARNER_SKIP_ENTER_FLUSH").ok().as_deref()))
}

/// `DARNER_DIRECT_HOME=1` or `DARNER_PC_RENDER_NEAR=1`: opt target/depth resources into `DIRECT_QUEUE_COMMON` home layout.
/// Defaults OFF (`D3D12_BARRIER_LAYOUT_COMMON`) on all GPUs so cross-queue present/copies and AMD RDNA 2 CB DCC never see
/// undecompressed `DIRECT_QUEUE_COMMON` surfaces unless explicitly opted in.
#[cfg(test)]
fn direct_home_for(asked: Option<&str>) -> bool {
    asked.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes"))
}

/// Whether the running title actually dispatches work onto `D3D12_COMMAND_LIST_TYPE_COMPUTE` queues (`queue[1..=4]`).
/// Configured once by `render::start::install` before any texture is created; defaults to `false` in standalone unit tests.
static TITLE_ASYNC_COMPUTE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// Records whether the title's native async compute queues (`queue[1..=4]`) are active for this session.
/// Must be called before the first [`home_layout`] / [`Textures::new`] call.
pub(super) fn set_title_async_compute(active: bool) {
    let _ = TITLE_ASYNC_COMPUTE.set(active);
}

fn title_async_compute_active() -> bool {
    *TITLE_ASYNC_COMPUTE.get_or_init(|| false)
}

/// Pure policy for whether `TARGET | DEPTH` textures rest in `D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COMMON` (`Darner ef80b712` + `e2862ff6`).
/// Defaults to `false` (`COMMON`); never enabled when title `COMPUTE` queues are active (D3D12 Enhanced Barriers forbid
/// `DIRECT_QUEUE_*` layouts on `COMPUTE` queues). Either `DARNER_DIRECT_HOME=1` or `DARNER_PC_RENDER_NEAR=1` opts in when `!title_async_compute`.
fn rest_near_for(title_async_compute: bool, direct_home_on: bool, near_env: Option<&str>) -> bool {
    if title_async_compute {
        return false;
    }
    match near_env.map(|v| v.trim().to_ascii_lowercase()) {
        Some(v) if matches!(v.as_str(), "0" | "false" | "off" | "no") => false,
        Some(v) if matches!(v.as_str(), "1" | "true" | "on" | "yes") => true,
        _ => direct_home_on,
    }
}

/// Resource creation home layout locked once at first texture creation so live `bisect::direct_home()`
/// toggling never mismatches a texture's initial D3D12 layout.
fn initial_direct_home() -> bool {
    static INITIAL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *INITIAL.get_or_init(|| {
        rest_near_for(
            title_async_compute_active(),
            super::bisect::direct_home(),
            std::env::var("DARNER_PC_RENDER_NEAR").ok().as_deref(),
        )
    })
}

/// Whether a resource with D3D12 resource `flags` rests in `D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COMMON`.
/// Restricted strictly to `TARGET | DEPTH` main resources (`Darner ef80b712`); pure `UNORDERED` textures and `depth.twins`
/// always rest in cross-queue `D3D12_BARRIER_LAYOUT_COMMON`.
#[inline]
pub(crate) fn near_for_flags(flags: u32) -> bool {
    initial_direct_home() && (flags & (super::textures::TARGET | super::textures::DEPTH)) != 0
}

/// Whether Direct-queue home layout (`DIRECT_QUEUE_COMMON`) was opted in at startup.
pub(crate) fn direct_home() -> bool {
    initial_direct_home()
}

/// Cross-list home layout of `TARGET | DEPTH` engine `Tex` resources created by `textures.rs`.
/// Defaults to `D3D12_BARRIER_LAYOUT_COMMON`; uses `D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COMMON` only when opted in
/// (`DARNER_DIRECT_HOME=1` / `DARNER_PC_RENDER_NEAR=1`) while title Async Compute is off.
pub(crate) fn home_layout() -> D3D12_BARRIER_LAYOUT {
    if initial_direct_home() { D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COMMON } else { D3D12_BARRIER_LAYOUT_COMMON }
}

/// A layout a texture of ours can have.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub(crate) enum Layout {
    Home,
    /// Cross-queue `COMMON` layout, bridged temporarily around `Recorder::aside` passes (`passes.rs`, FSR/DLSS/Sharpen, contact sheet).
    Common,
    /// Shaders write it.
    Written,
    Target,
    Depth,
    /// Depth that is tested against and may be read by shaders at the same time.
    DepthRead,
}

impl Layout {
    fn api(self, home_direct: bool, written_direct: bool) -> D3D12_BARRIER_LAYOUT {
        match self {
            Layout::Home => if home_direct { D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COMMON } else { D3D12_BARRIER_LAYOUT_COMMON },
            Layout::Common => D3D12_BARRIER_LAYOUT_COMMON,
            Layout::Written => if written_direct { D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_UNORDERED_ACCESS } else { D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS },
            Layout::Target => D3D12_BARRIER_LAYOUT_RENDER_TARGET,
            Layout::Depth => D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_WRITE,
            Layout::DepthRead => D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_GENERIC_READ,
        }
    }

    /// Who does something with a texture in this layout, and what.
    fn uses(self, narrow_home: bool) -> (D3D12_BARRIER_SYNC, D3D12_BARRIER_ACCESS) {
        match self {
            // Home is only read by shaders (SRV) and copied from/to (COPY_SOURCE | COPY_DEST); narrowing avoids
            // draining unrelated CB/DB raster caches on RDNA 2 (~500+ transitions/frame). `Layout::Common` stays full-sync.
            Layout::Home if narrow_home => (
                D3D12_BARRIER_SYNC(D3D12_BARRIER_SYNC_ALL_SHADING.0 | D3D12_BARRIER_SYNC_COPY.0),
                D3D12_BARRIER_ACCESS(
                    D3D12_BARRIER_ACCESS_SHADER_RESOURCE.0 | D3D12_BARRIER_ACCESS_COPY_SOURCE.0 | D3D12_BARRIER_ACCESS_COPY_DEST.0,
                ),
            ),
            // (Read by anybody, and copied from and into.)
            Layout::Home | Layout::Common => (D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON),
            Layout::Written => (
                D3D12_BARRIER_SYNC(D3D12_BARRIER_SYNC_ALL_SHADING.0 | D3D12_BARRIER_SYNC_CLEAR_UNORDERED_ACCESS_VIEW.0),
                D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            ),
            Layout::Target => (D3D12_BARRIER_SYNC_RENDER_TARGET, D3D12_BARRIER_ACCESS_RENDER_TARGET),
            Layout::Depth => (D3D12_BARRIER_SYNC_DEPTH_STENCIL, D3D12_BARRIER_ACCESS_DEPTH_STENCIL_WRITE),
            Layout::DepthRead => (
                D3D12_BARRIER_SYNC(D3D12_BARRIER_SYNC_DEPTH_STENCIL.0 | D3D12_BARRIER_SYNC_ALL_SHADING.0),
                D3D12_BARRIER_ACCESS(D3D12_BARRIER_ACCESS_DEPTH_STENCIL_READ.0 | D3D12_BARRIER_ACCESS_SHADER_RESOURCE.0),
            ),
        }
    }
}

/// Backward-compatible alias for [`Waits`] used by internal barrier helpers.
type GlobalWait = Waits;

/// A part of a texture: levels, slices and planes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Range {
    pub(crate) mips: [u32; 2],
    pub(crate) slices: [u32; 2],
    pub(crate) planes: [u32; 2],
}

/// `[mips, slices, planes]` of a texture.
fn shape(tex: &Tex) -> [u32; 3] {
    [tex.title.mips.max(1), tex.title.slices(), tex.planes.max(1)]
}

impl Range {
    pub(crate) fn whole(tex: &Tex) -> Range {
        let [m, s, p] = shape(tex);
        Range { mips: [0, m], slices: [0, s], planes: [0, p] }
    }

    /// The engine's short form of a part (`+0x4dbe170`): first level, plane and slice; their numbers; the texture's levels, or everything.
    pub(crate) fn of_engine(words: [u16; 3], tex: &Tex) -> Range {
        if words[2] >= 0xf000 {
            return Range::whole(tex);
        }
        let [first, count, _] = words.map(u32::from);
        Range { mips: [first & 0xf, count & 0xf], slices: [first >> 5, count >> 5], planes: [first >> 4 & 1, 1 + (count >> 4 & 1)] }.within(tex)
    }

    /// A barrier's `D3D12_BARRIER_SUBRESOURCE_RANGE`.
    pub(crate) fn of_barrier(sub: [u32; 6], tex: &Tex) -> Range {
        let [mips, slices, _] = shape(tex);
        if sub[1] != 0 {
            return Range { mips: [sub[0], sub[1]], slices: [sub[2], sub[3]], planes: [sub[4], sub[5]] }.within(tex);
        }
        if sub[0] == u32::MAX {
            return Range::whole(tex);
        }
        Range::one(sub[0], mips, slices).within(tex)
    }

    /// The subresource of number `n`.
    pub(crate) fn one(n: u32, mips: u32, slices: u32) -> Range {
        Range { mips: [n % mips, 1], slices: [n / mips % slices, 1], planes: [n / (mips * slices), 1] }
    }

    /// What a target view names, of plane `plane`.
    pub(crate) fn of_part(part: &Part, plane: u32) -> Range {
        Range { mips: [part.first_mip, part.mips], slices: [part.first_slice, part.slices], planes: [plane, 1] }
    }

    fn within(self, tex: &Tex) -> Range {
        let cut = |[first, count]: [u32; 2], of: u32| {
            let first = first.min(of);
            [first, count.min(of - first)]
        };
        let [m, s, p] = shape(tex);
        Range { mips: cut(self.mips, m), slices: cut(self.slices, s), planes: cut(self.planes, p) }
    }

    /// The numbers of its subresources in a texture of `mips` levels and `slices` slices.
    fn each(self, mips: u32, slices: u32) -> impl Iterator<Item = usize> {
        let run = |[first, count]: [u32; 2]| first..first + count;
        run(self.planes).flat_map(move |p| run(self.slices).flat_map(move |s| run(self.mips).map(move |m| (m + mips * (s + slices * p)) as usize)))
    }

    fn api(self) -> D3D12_BARRIER_SUBRESOURCE_RANGE {
        D3D12_BARRIER_SUBRESOURCE_RANGE {
            IndexOrFirstMipLevel: self.mips[0],
            NumMipLevels: self.mips[1],
            FirstArraySlice: self.slices[0],
            NumArraySlices: self.slices[1],
            FirstPlane: self.planes[0],
            NumPlanes: self.planes[1],
        }
    }
}

struct State {
    tex: Arc<Tex>,
    /// Of each subresource: the layout it has, and the one the engine said.
    now: Box<[Layout]>,
    want: Box<[Layout]>,
    /// The list being recorded may write it.
    wrote: bool,
    /// For [`super::overlap`]: the list being recorded had it in a layout for writing, and in the one for a test against it.
    drawn: bool,
    tested: bool,
    /// True when tracked for engine commands (false if created solely to bridge `aside_timed` to `COMMON`).
    engine: bool,
}

impl State {
    fn marks(&mut self, layout: Layout) {
        self.drawn |= matches!(layout, Layout::Written | Layout::Target | Layout::Depth);
        self.tested |= layout == Layout::DepthRead;
    }
}

/// A bound target: the texture, its part and the layout it must have.
#[derive(Clone)]
pub(crate) struct Bound {
    pub(crate) tex: Arc<Tex>,
    pub(crate) range: Range,
    pub(crate) layout: Layout,
}

impl Bound {
    /// For people.
    pub(crate) fn says(&self) -> String {
        format!("tex{}:{:?}", self.tex.id, self.layout)
    }
}

/// One texture barrier to come. Of a depth texture whose twins shaders write ([`Tex::twins`]), [`Layout::Written`] is the twins': the texture
/// itself is at home meanwhile, and the texels go to the other side when that one is next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Change {
    resource: usize,
    /// What shaders write in place of each of its planes (0: the texture has none such).
    twins: [usize; 2],
    /// The levels and slices there are.
    of: [u32; 2],
    from: Layout,
    to: Layout,
    /// `None`: all of it.
    range: Option<Range>,
    /// Of these planes the texels stay behind: whoever writes the twins next writes them all over ([`Tracker::does`]).
    anew: [bool; 2],
    /// Whether `resource` carries `TARGET | DEPTH` flags (eligible for `DIRECT_QUEUE_COMMON` when `direct_home` is opted in).
    target_or_depth: bool,
}

/// What a dispatch does to a plane of a depth texture whose twins shaders write.
/// (Ported from `recompdev/tequila` `2181b3ed`, GPL-3.0-or-later.)
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Writes {
    #[default]
    Nothing,
    /// It writes some of it.
    Some,
    /// Every texel of it, whatever was there.
    All,
}

#[cfg(test)]
fn knows_for(asked: Option<&str>) -> bool {
    !asked.is_some_and(|v| v.trim() == "1")
}

/// `DARNER_PC_RENDER_HAND_ALL=1`: every copy is made that the title's barriers alone would ask for (live-toggleable via `bisect::depth_twin_elide`).
pub(crate) fn knows() -> bool {
    super::bisect::depth_twin_elide()
}

/// The title's programs that are known to do less to a depth texture than its barriers leave open: the entries of their table 1 that show one, and how
/// many texels each way a group writes all over (0: not all). One that lays out what the lights need writes every texel of both planes; one that sorts
/// water writes some of the depth plane; one that makes the depth as large as the screen writes all of that.
/// (Ported from `recompdev/tequila` `2181b3ed`, GPL-3.0-or-later.)
pub(crate) fn known(program: u64) -> Option<(&'static [u32], u32)> {
    match program {
        0xf0c9_1b4d_2578_f5bf => Some((&[2, 6], 8)),
        0xbad0_1f53_f532_48e5 => Some((&[5], 0)),
        0x53bf_43a0_abcc_da0e => Some((&[1], 8)),
        _ => None,
    }
}

/// The texture barriers to come. Those of one batch go into one call, in no order; what changes a part a second time waits for the next.
#[derive(Default)]
struct Pending {
    changes: Vec<Change>,
    /// Where the last batch begins, and those before it.
    batch: usize,
    before: Vec<usize>,
}

impl Pending {
    /// `true`: two changes of a part took each other back, but what was written between must still be seen.
    fn push(&mut self, c: Change) -> bool {
        if let Some(i) = self.changes[self.batch..].iter().position(|o| o.resource == c.resource && o.meets(&c)) {
            let i = self.batch + i;
            if self.changes[i].range == c.range {
                debug_assert_eq!(self.changes[i].to, c.from);
                self.changes[i].to = c.to;
                if self.changes[i].from == c.to {
                    self.changes.swap_remove(i);
                    return true;
                }
                return false;
            }
            self.before.push(self.batch);
            self.batch = self.changes.len();
        }
        self.changes.push(c);
        false
    }
}

/// One texture barrier.
fn barrier(resource: usize, from: Layout, to: Layout, range: Option<Range>, home_direct: bool, written_direct: bool, narrow_home: bool) -> D3D12_TEXTURE_BARRIER {
    let ((before, wrote), (after, does)) = (from.uses(narrow_home), to.uses(narrow_home));
    D3D12_TEXTURE_BARRIER {
        SyncBefore: before,
        SyncAfter: after,
        AccessBefore: wrote,
        AccessAfter: does,
        LayoutBefore: from.api(home_direct, written_direct),
        LayoutAfter: to.api(home_direct, written_direct),
        // SAFETY: the texture's own pointer, which its state keeps alive; it is only lent (nothing counts it).
        pResource: unsafe { std::mem::transmute::<usize, std::mem::ManuallyDrop<Option<ID3D12Resource>>>(resource) },
        Subresources: range.map_or(D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() }, Range::api),
        Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
    }
}

/// One call's barriers: pending global memory sync (`memory`), and these layouts change.
fn put(list: &ID3D12GraphicsCommandList7, memory: GlobalWait, textures: &[D3D12_TEXTURE_BARRIER], compute_queue: bool, narrow: bool) -> bool {
    let (globals, global_count) = memory.to_api(compute_queue, narrow);
    let has_mem = global_count != 0;
    if !has_mem && textures.is_empty() {
        return false;
    }
    let group = |kind, n, anonymous| D3D12_BARRIER_GROUP { Type: kind, NumBarriers: n, Anonymous: anonymous };
    let global = group(D3D12_BARRIER_TYPE_GLOBAL, global_count as u32, D3D12_BARRIER_GROUP_0 { pGlobalBarriers: globals.as_ptr() });
    let texture = group(D3D12_BARRIER_TYPE_TEXTURE, textures.len() as u32, D3D12_BARRIER_GROUP_0 { pTextureBarriers: textures.as_ptr() });
    let groups = [global, texture];
    // SAFETY: the arrays live for the call, the textures in the tracker's states.
    unsafe {
        match (has_mem, !textures.is_empty()) {
            (true, true) => list.Barrier(&groups),
            (true, false) => list.Barrier(&groups[..1]),
            (false, true) => list.Barrier(&groups[1..]),
            (false, false) => unreachable!(),
        }
    }
    true
}

/// Copies the parts of a texture whose twins take over, or give back.
fn hand_over(list: &ID3D12GraphicsCommandList7, c: &Change) {
    let [mips, slices] = c.of;
    for i in c.parts().each(mips, slices) {
        let (plane, of_plane) = (i as u32 / (mips * slices), i as u32 % (mips * slices));
        let place = |resource: usize, part: u32| D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as in [`barrier`].
            pResource: unsafe { std::mem::transmute::<usize, std::mem::ManuallyDrop<Option<ID3D12Resource>>>(resource) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: part },
        };
        if c.is_anew(plane) {
            continue;
        }
        // (A twin has the one plane it stands for.)
        let (own, twin) = (place(c.resource, i as u32), place(c.twins[plane as usize], of_plane));
        let (to, from) = if c.to == Layout::Written { (twin, own) } else { (own, twin) };
        // SAFETY: a plane and a texture of the same shape and family, both at home.
        unsafe { list.CopyTextureRegion(&to, 0, 0, 0, &from, None) };
    }
}

impl Change {
    /// It hands the texels to the twins or back.
    fn hands_over(&self) -> bool {
        self.twins[0] != 0 && (self.from == Layout::Written) != (self.to == Layout::Written)
    }

    /// Of this plane nothing is copied.
    fn is_anew(&self, plane: u32) -> bool {
        self.to == Layout::Written && self.anew[plane as usize]
    }

    /// It copies something.
    fn copies(&self) -> bool {
        let [first, count] = self.parts().planes;
        self.hands_over() && !(first..first + count).all(|p| self.is_anew(p))
    }

    /// The part it is of, of a texture with twins.
    fn parts(&self) -> Range {
        let planes = 1 + u32::from(self.twins[1] != 0);
        self.range.unwrap_or(Range { mips: [0, self.of[0]], slices: [0, self.of[1]], planes: [0, planes] })
    }

    /// The barriers of the twins for its part.
    fn of_twins(&self, from: Layout, to: Layout, home_direct: bool, written_direct: bool, narrow_home: bool) -> impl Iterator<Item = D3D12_TEXTURE_BARRIER> {
        let (twins, of, parts) = (self.twins, self.range, self.parts());
        (parts.planes[0]..parts.planes[0] + parts.planes[1])
            .map(move |plane| barrier(twins[plane as usize], from, to, of.map(|r| Range { planes: [0, 1], ..r }), home_direct, written_direct, narrow_home))
    }

    /// Whether the two have a subresource in common (of the same texture).
    fn meets(&self, other: &Change) -> bool {
        let (Some(a), Some(b)) = (self.range, other.range) else { return true };
        let runs = [(a.mips, b.mips), (a.slices, b.slices), (a.planes, b.planes)];
        runs.iter().all(|(x, y)| x[0] < y[0] + y[1] && y[0] < x[0] + x[1])
    }
}

/// Since the start (one recorder's).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Counts {
    pub(crate) emitted: u64,
    pub(crate) textures: u64,
    pub(crate) entered: u64,
    /// Parts of depth textures copied to what shaders write, or back.
    pub(crate) handed: u64,
    /// Depth/stencil plane copies elided because the upcoming dispatch overwrites or ignores them ([`Tracker::does`]).
    pub(crate) elided: u64,
    /// Redundant `enter()` `SYNC_ALL` flushes elided on consecutive Direct lists after `leave()`.
    pub(crate) enter_elided: u64,
}

/// See the module. One for each context.
#[derive(Default)]
pub(crate) struct Tracker {
    /// True when recording for a `D3D12_COMMAND_LIST_TYPE_COMPUTE` queue (forbids `DIRECT_QUEUE_*` layouts & graphics sync bits).
    compute_queue: bool,
    /// Test-only override to exercise opt-in `DIRECT_QUEUE_COMMON` (`near`) transitions when the process default is `COMMON`.
    #[cfg(test)]
    force_direct_home: bool,
    /// True after a Direct-queue `leave()` flushed all state to `Home`; cleared on `segment()`, `forget()`, or next `enter()`.
    left_flushed: bool,
    /// True once any Render Target or Depth-Stencil target has been bound in the open command list.
    /// When false at `leave()` (compute-only/copy-only list), `leave()` emits [`Wait::LEAVE_NO_TARGET`] instead of `FULL`.
    had_target: bool,
    states: Map<u32, State>,
    bound: Vec<Bound>,
    /// The bound targets are in their layouts.
    settled: bool,
    pending: Pending,
    /// Pending global memory barrier scope.
    memory: GlobalWait,
    /// Scratch lists of barriers, kept between emits.
    before: Vec<D3D12_TEXTURE_BARRIER>,
    after: Vec<D3D12_TEXTURE_BARRIER>,
    /// Textures with a plane that is not where the title said, because the dispatch before did nothing to it ([`Self::does`]).
    behind: Vec<u32>,
    pub(crate) counts: Counts,
}

impl Tracker {
    pub(crate) fn new(compute_queue: bool) -> Self {
        Self { compute_queue, ..Self::default() }
    }

    #[inline]
    fn home_direct(&self) -> bool {
        #[cfg(test)]
        if self.force_direct_home {
            return !self.compute_queue;
        }
        !self.compute_queue && initial_direct_home()
    }

    #[inline]
    fn direct(&self) -> bool {
        #[cfg(test)]
        if self.force_direct_home {
            return !self.compute_queue;
        }
        !self.compute_queue && initial_direct_home() && super::bisect::direct_home()
    }

    #[inline]
    fn tex_near(&self, tex: &Tex) -> bool {
        self.home_direct() && (tex.flags & (super::textures::TARGET | super::textures::DEPTH)) != 0
    }

    /// True once any Render Target or Depth-Stencil target has been bound in the open command list.
    #[inline]
    pub(crate) fn had_target(&self) -> bool {
        self.had_target
    }

    /// True if there are queued texture layout transitions or global memory barriers awaiting emission.
    #[inline]
    pub(crate) fn has_pending(&self) -> bool {
        !self.pending.changes.is_empty() || !self.memory.is_none()
    }

    /// Changes the layout of a part: one barrier where all of it was in one layout, else one for each subresource.
    fn turn(pending: &mut Pending, memory: &mut GlobalWait, state: &mut State, range: Range, to: impl Fn(usize) -> Layout) {
        let [mips, slices, _] = shape(&state.tex);
        let resource = windows::core::Interface::as_raw(&state.tex.resource) as usize;
        let twins = state.tex.twins.each_ref().map(|t| t.as_ref().map_or(0, |t| windows::core::Interface::as_raw(t) as usize));
        let target_or_depth = (state.tex.flags & (super::textures::TARGET | super::textures::DEPTH)) != 0;
        let of = [mips, slices];
        let mut each = range.each(mips, slices);
        let Some(first) = each.next() else { return };
        state.wrote |= range.each(mips, slices).any(|i| !matches!(to(i), Layout::Home | Layout::Common));
        range.each(mips, slices).for_each(|i| state.marks(to(i)));
        let (from, target) = (state.now[first], to(first));
        let alike = each.all(|i| state.now[i] == from && to(i) == target);
        if alike {
            if from != target {
                let whole = range == Range::whole(&state.tex);
                if pending.push(Change { resource, twins, of, from, to: target, range: (!whole).then_some(range), anew: [false; 2], target_or_depth }) {
                    memory.add_full();
                }
                range.each(mips, slices).for_each(|i| state.now[i] = target);
            }
            return;
        }
        for i in range.each(mips, slices) {
            let (from, to) = (state.now[i], to(i));
            if from != to {
                if pending.push(Change { resource, twins, of, from, to, range: Some(Range::one(i as u32, mips, slices)), anew: [false; 2], target_or_depth }) {
                    memory.add_full();
                }
                state.now[i] = to;
            }
        }
    }

    /// Changes the layout of a part to each subresource's recorded `state.want[i]` without cloning `state.want`.
    fn turn_to_want(pending: &mut Pending, memory: &mut GlobalWait, state: &mut State, range: Range) {
        let [mips, slices, _] = shape(&state.tex);
        let resource = windows::core::Interface::as_raw(&state.tex.resource) as usize;
        let twins = state.tex.twins.each_ref().map(|t| t.as_ref().map_or(0, |t| windows::core::Interface::as_raw(t) as usize));
        let target_or_depth = (state.tex.flags & (super::textures::TARGET | super::textures::DEPTH)) != 0;
        let of = [mips, slices];
        let mut each = range.each(mips, slices);
        let Some(first) = each.next() else { return };
        let whole_range = range == Range::whole(&state.tex);
        let State { now, want, wrote, drawn, tested, .. } = state;
        for i in range.each(mips, slices) {
            let target = want[i];
            *wrote |= !matches!(target, Layout::Home | Layout::Common);
            *drawn |= matches!(target, Layout::Written | Layout::Target | Layout::Depth);
            *tested |= target == Layout::DepthRead;
        }
        let (from, target) = (now[first], want[first]);
        let alike = each.all(|i| now[i] == from && want[i] == target);
        if alike {
            if from != target {
                if pending.push(Change { resource, twins, of, from, to: target, range: (!whole_range).then_some(range), anew: [false; 2], target_or_depth }) {
                    memory.add_full();
                }
                range.each(mips, slices).for_each(|i| now[i] = target);
            }
            return;
        }
        for i in range.each(mips, slices) {
            let (from, to) = (now[i], want[i]);
            if from != to {
                if pending.push(Change { resource, twins, of, from, to, range: Some(Range::one(i as u32, mips, slices)), anew: [false; 2], target_or_depth }) {
                    memory.add_full();
                }
                now[i] = to;
            }
        }
    }

    fn entry_in<'a>(states: &'a mut Map<u32, State>, tex: &Arc<Tex>) -> &'a mut State {
        let s = states.entry(tex.id).or_insert_with(|| {
            let n = shape(tex).iter().product::<u32>() as usize;
            State { tex: tex.clone(), now: vec![Layout::Home; n].into(), want: vec![Layout::Home; n].into(), wrote: false, drawn: false, tested: false, engine: true }
        });
        s.engine = true;
        s
    }

    fn entry(&mut self, tex: &Arc<Tex>) -> &mut State {
        Self::entry_in(&mut self.states, tex)
    }

    /// The engine says how a part of a texture is used from here on: shaders write it, or not. `now`: the change is due (a list of ours is
    /// being recorded, and it is no target the part becomes, which binding it sees to).
    /// Returns `true` iff `now && !written` and every subresource in `range` transitioned directly out of `Layout::Written` into `Layout::Home`
    /// (guaranteeing an explicit `Written -> Home` texture barrier — or full memory barrier if cancelled — covering `range`).
    pub(crate) fn state(&mut self, tex: &Arc<Tex>, range: Range, written: bool, now: bool) -> bool {
        let to = if written && tex.written() { Layout::Written } else { Layout::Home };
        if to == Layout::Home && !self.states.contains_key(&tex.id) {
            return false;
        }
        let [mips, slices, _] = shape(tex);
        let state = Self::entry_in(&mut self.states, tex);
        let mut was_all_written = now && to == Layout::Home;
        let mut any = false;
        for i in range.each(mips, slices) {
            any = true;
            if was_all_written && state.now[i] != Layout::Written {
                was_all_written = false;
            }
            state.want[i] = to;
        }
        let exited_written = any && was_all_written;
        if now {
            Self::turn(&mut self.pending, &mut self.memory, state, range, |_| to);
        }
        if self.bound.iter().any(|b| b.tex.id == tex.id) {
            self.settled = false;
        }
        exited_written
    }

    /// The dispatch that comes next does this to the planes of a texture with twins, and nothing more. What it writes all over is not brought to the
    /// twin first, and a plane it leaves alone stays where it is, until something else comes ([`Self::others`]).
    /// (Ported from `recompdev/tequila` `2181b3ed`, GPL-3.0-or-later.)
    pub(crate) fn does(&mut self, tex: &Tex, does: [Writes; 2]) {
        let Some(state) = self.states.get_mut(&tex.id) else { return };
        if shape(tex)[..2] != [1, 1] || tex.twins[0].is_none() {
            return;
        }
        let resource = windows::core::Interface::as_raw(&tex.resource) as usize;
        let mut of_it = self.pending.changes.iter_mut().filter(|c| c.resource == resource);
        // (More than one: it went to and fro since the last command. Then it is as the title says.)
        let (Some(c), None) = (of_it.next(), of_it.next()) else { return };
        if c.to != Layout::Written || !c.hands_over() {
            return;
        }
        let [first, count] = c.parts().planes;
        c.anew = does.map(|d| d == Writes::All);
        for p in first..first + count {
            if c.anew[p as usize] {
                self.counts.elided += 1;
            }
        }
        if count == 2
            && let Some(left) = (first..first + count).find(|&p| does[p as usize] == Writes::Nothing)
            && does[1 - left as usize] != Writes::Nothing
        {
            c.range = Some(Range { mips: [0, 1], slices: [0, 1], planes: [1 - left, 1] });
            state.now[left as usize] = c.from;
            self.behind.push(tex.id);
            self.counts.elided += 1;
        }
    }

    /// Something else comes next: planes that stayed behind go where the title said.
    #[inline]
    pub(crate) fn others(&mut self) {
        if !self.behind.is_empty() {
            self.catch_up();
        }
    }

    #[cold]
    fn catch_up(&mut self) {
        for id in std::mem::take(&mut self.behind) {
            // Only skip an actively settled bound target; after `state(..., true, true)` clears `self.settled`,
            // `tex` still sits in `self.bound` from an earlier draw and must NOT drop its deferred plane handover.
            let Some(state) = self.states.get_mut(&id).filter(|_| !self.settled || !self.bound.iter().any(|b| b.tex.id == id)) else { continue };
            for i in 0..state.now.len() {
                if state.want[i] == Layout::Written && state.now[i] != Layout::Written {
                    Self::turn(&mut self.pending, &mut self.memory, state, Range::one(i as u32, 1, 1), |_| Layout::Written);
                }
            }
        }
    }

    /// What was written before is seen by what comes (full pipeline & cache sync).
    pub(crate) fn memory(&mut self) {
        self.memory.add_full();
    }

    /// Shader UAV writes are seen by subsequent shading, indirect, copy, vertex/index, or RTAS work (no CB/DB RT/DS flush).
    pub(crate) fn memory_shading(&mut self) {
        self.memory.add(Wait::SHADING_UAV);
    }

    /// Compute-chain UAV writes (`COMPUTE_SHADING | CLEAR_UAV`) are seen by subsequent shading, indirect, or UAV work.
    pub(crate) fn memory_compute_uav(&mut self) {
        self.memory.add(Wait::COMPUTE_UAV);
    }

    /// Copy / `ResolveQueryData` writes are seen by subsequent shading, indirect, copy, predication, vertex/index, or RTAS work (no CB/DB RT/DS flush).
    pub(crate) fn memory_copy(&mut self) {
        self.memory.add(Wait::COPY_WRITE);
    }

    /// Adds an exact decoded or surgical narrow global wait ([`waits::Wait`]), coalescing up to 6 distinct scopes.
    pub(crate) fn wait(&mut self, wait: Wait) {
        self.memory.add(wait);
    }

    /// The next draw's targets. (Told again for every draw: nothing to do as long as they are the same and nothing moved them.)
    pub(crate) fn bind(&mut self, targets: &[Bound]) {
        if !targets.is_empty() {
            self.had_target = true;
        }
        let same = self.bound.len() == targets.len()
            && self.bound.iter().zip(targets).all(|(a, b)| a.tex.id == b.tex.id && a.range == b.range && a.layout == b.layout);
        if same && self.settled {
            return;
        }
        if !same {
            // What is no target any more goes back; what stays one keeps its layout.
            let before = std::mem::take(&mut self.bound);
            for b in before.iter().filter(|b| !targets.iter().any(|t| t.tex.id == b.tex.id && t.range == b.range)) {
                self.back(b);
            }
            self.bound = targets.to_vec();
        }
        for b in targets {
            let state = Self::entry_in(&mut self.states, &b.tex);
            Self::turn(&mut self.pending, &mut self.memory, state, b.range, |_| b.layout);
        }
        self.settled = true;
    }

    /// Nothing is drawn into for now: targets go back to what the engine said of them.
    #[cfg(test)]
    pub(crate) fn unbind(&mut self) {
        for b in std::mem::take(&mut self.bound) {
            self.back(&b);
        }
        self.settled = false;
    }

    fn back(&mut self, b: &Bound) {
        if let Some(state) = self.states.get_mut(&b.tex.id) {
            Self::turn_to_want(&mut self.pending, &mut self.memory, state, b.range);
        }
    }

    /// A command of ours (a copy) takes the part at home; [`Self::after_visit`] says that it is over.
    pub(crate) fn visit(&mut self, tex: &Arc<Tex>, range: Range) {
        if let Some(state) = self.states.get_mut(&tex.id) {
            Self::turn(&mut self.pending, &mut self.memory, state, range, |_| Layout::Home);
        }
    }

    /// What was at home for a command goes back to what the engine said.
    pub(crate) fn after_visit(&mut self, tex: &Arc<Tex>, range: Range) {
        if let Some(state) = self.states.get_mut(&tex.id) {
            Self::turn_to_want(&mut self.pending, &mut self.memory, state, range);
        }
        if self.bound.iter().any(|b| b.tex.id == tex.id) {
            self.settled = false;
        }
    }

    /// Brings the whole texture to cross-queue `COMMON` for a `Recorder::aside` pass (`passes.rs`, FSR/DLSS/Sharpen, contact sheet).
    /// When `Home` is already `COMMON`, behaves identically to [`Self::visit`].
    pub(crate) fn visit_common(&mut self, tex: &Arc<Tex>) {
        let whole = Range::whole(tex);
        if !self.tex_near(tex) {
            self.visit(tex, whole);
            // When `Home` is already `COMMON` (default, pure-UAV, or Async Compute active), ensure full visibility
            // for `aside` passes even while `Layout::Home` uses narrow read/copy sync.
            self.memory();
            return;
        }
        let state = self.states.entry(tex.id).or_insert_with(|| {
            let n = shape(tex).iter().product::<u32>() as usize;
            State { tex: tex.clone(), now: vec![Layout::Home; n].into(), want: vec![Layout::Home; n].into(), wrote: false, drawn: false, tested: false, engine: false }
        });
        Self::turn(&mut self.pending, &mut self.memory, state, whole, |_| Layout::Common);
    }

    /// Returns a texture from [`Self::visit_common`] to what the engine said of it.
    pub(crate) fn after_visit_common(&mut self, tex: &Arc<Tex>) {
        self.after_visit(tex, Range::whole(tex));
    }

    /// The list being recorded copies something into the texture.
    pub(crate) fn wrote(&mut self, tex: &Arc<Tex>) {
        if tex.in_place.is_some() {
            self.entry(tex).wrote = true;
        }
    }

    /// The textures the list may have written so far (since this was last asked) that the title's processor reads in place ([`Tex::in_place`]).
    pub(crate) fn written(&mut self) -> Vec<Arc<Tex>> {
        let read = |s: &mut State| (std::mem::take(&mut s.wrote) && s.tex.in_place.is_some()).then(|| s.tex.clone());
        self.states.values_mut().filter_map(read).collect()
    }

    /// A list begins: what the engine said of textures in this segment holds for it too.
    pub(crate) fn enter(&mut self) {
        if !self.compute_queue && self.left_flushed && skip_enter_flush() {
            self.counts.enter_elided += 1;
        } else {
            self.memory.add_full();
        }
        self.left_flushed = false;
        self.had_target = false;
        self.settled = false;
        debug_assert!(self.pending.changes.is_empty());
        for state in self.states.values_mut() {
            if state.want.iter().any(|w| *w != Layout::Home) {
                self.counts.entered += 1;
                let whole = Range::whole(&state.tex);
                Self::turn_to_want(&mut self.pending, &mut self.memory, state, whole);
            }
        }
    }

    /// What the list being recorded wrote or tested against so far, since this was last asked.
    pub(crate) fn touched(&mut self, mut written: impl FnMut(u32, bool)) {
        for (id, state) in &mut self.states {
            if std::mem::take(&mut state.drawn) {
                written(*id, true);
            }
            if std::mem::take(&mut state.tested) {
                written(*id, false);
            }
        }
    }

    /// A list ends: everything goes home. Its [`Self::written`].
    pub(crate) fn leave(&mut self) -> Vec<Arc<Tex>> {
        let written = self.written();
        self.bound.clear();
        self.behind.clear();
        self.settled = false;
        if !self.had_target && waits::exact_waits() && super::bisect::exact_waits() {
            self.memory.add(Wait::LEAVE_NO_TARGET);
        } else {
            self.memory.add_full();
        }
        self.left_flushed = !self.compute_queue;
        self.had_target = false;
        for state in self.states.values_mut() {
            let whole = Range::whole(&state.tex);
            Self::turn(&mut self.pending, &mut self.memory, state, whole, |_| Layout::Home);
        }
        written
    }

    /// Nothing recorded in the list is worth running: it is as if it had not begun (nothing was sent, everything is at home).
    pub(crate) fn forget(&mut self) {
        self.pending.changes.clear();
        self.pending.before.clear();
        self.pending.batch = 0;
        self.behind.clear();
        self.memory.clear();
        self.left_flushed = false;
        self.had_target = false;
    }

    /// The textures that left home in this segment.
    pub(crate) fn seen(&self) -> Vec<Arc<Tex>> {
        self.states.values().filter(|s| s.engine).map(|s| s.tex.clone()).collect()
    }

    /// A segment of the engine's ended (no list is open): it says anew what it wants of a texture from here on.
    pub(crate) fn segment(&mut self) {
        debug_assert!(self.states.values().all(|s| s.now.iter().all(|l| *l == Layout::Home)));
        self.states.clear();
        self.behind.clear();
        self.left_flushed = false;
        self.had_target = false;
    }

    /// Whether a texture is written by shaders as far as the engine said (for the log).
    #[cfg(test)]
    fn layout(&self, tex: &Tex, subresource: usize) -> Layout {
        self.states.get(&tex.id).map_or(Layout::Home, |s| s.now[subresource])
    }

    /// Puts the barriers that wait into the list.
    pub(crate) fn emit(&mut self, list: &ID3D12GraphicsCommandList7) {
        self.emit_timed(list, None);
    }

    /// Puts the barriers that wait into the list, bracketing depth-twin copies with [`super::clock::DEPTH_TWIN_COPY`]
    /// when GPU profiling is active and `open` is provided.
    pub(crate) fn emit_timed(&mut self, list: &ID3D12GraphicsCommandList7, mut open: Option<&mut super::recorder::Open>) {
        let home_direct = self.home_direct();
        let written_direct = self.direct();
        let narrow = waits::exact_waits() && super::bisect::exact_waits();
        let narrow_home = narrow && narrow_home_barrier();
        if self.pending.changes.is_empty() {
            if !self.memory.is_none() {
                self.counts.emitted += u64::from(put(list, self.memory, &[], self.compute_queue, narrow));
                self.memory.clear();
                self.pending.before.clear();
                self.pending.batch = 0;
            }
            return;
        }
        let changes = std::mem::take(&mut self.pending.changes);
        let mut starts = std::mem::take(&mut self.pending.before);
        starts.push(self.pending.batch);
        let mut before = std::mem::take(&mut self.before);
        let mut after = std::mem::take(&mut self.after);
        for (n, &from) in starts.iter().enumerate() {
            let of = &changes[from..starts.get(n + 1).copied().unwrap_or(changes.len())];
            // What hands texels to twins or back has the copy between two barriers: both sides at home, then where they go.
            before.clear();
            after.clear();
            for c in of {
                let c_home_direct = home_direct && c.target_or_depth;
                let c_written_direct = written_direct && c.target_or_depth;
                if !c.hands_over() {
                    before.push(barrier(c.resource, c.from, c.to, c.range, c_home_direct, c_written_direct, narrow_home));
                    continue;
                }
                match (c.from, c.to) {
                    (Layout::Written, to) => {
                        // `depth.twins` are pure `UNORDERED` resources and always rest in cross-queue `COMMON`.
                        before.extend(c.of_twins(Layout::Written, Layout::Home, false, false, narrow_home));
                        if to != Layout::Home {
                            after.push(barrier(c.resource, Layout::Home, to, c.range, c_home_direct, c_written_direct, narrow_home));
                        }
                    }
                    (from, _) => {
                        if from != Layout::Home {
                            before.push(barrier(c.resource, from, Layout::Home, c.range, c_home_direct, c_written_direct, narrow_home));
                        }
                        after.extend(c.of_twins(Layout::Home, Layout::Written, false, false, narrow_home));
                    }
                }
            }
            let hands = of.iter().filter(|c| c.copies()).count() as u64;
            if hands == 0 {
                before.append(&mut after);
            }
            let mut full = GlobalWait::NONE;
            full.add_full();
            let wait = if hands != 0 {
                full
            } else if n == 0 {
                self.memory
            } else {
                GlobalWait::NONE
            };
            self.counts.emitted += u64::from(put(list, wait, &before, self.compute_queue, narrow));
            if hands != 0 {
                let mut prev_mark = None;
                if let (Some(clock), Some(open)) = (super::clock::running(), open.as_deref_mut()) {
                    prev_mark = open.marks.last().copied();
                    clock.mark(open, super::clock::DEPTH_TWIN_COPY, || "depth-twin copy".into());
                }
                of.iter().filter(|c| c.copies()).for_each(|c| hand_over(list, c));
                self.counts.handed += hands;
                self.counts.emitted += u64::from(put(list, full, &after, self.compute_queue, narrow));
                if let (Some(clock), Some(open), Some(prev)) = (super::clock::running(), open.as_deref_mut(), prev_mark) {
                    clock.mark(open, prev, String::new);
                }
            }
        }
        self.before = before;
        self.after = after;
        self.counts.textures += changes.len() as u64;
        self.memory.clear();
        self.pending.batch = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::testgpu::Gpu;
    use crate::render::textures::{DEPTH, Shape, TARGET, Textures, UNORDERED};

    fn texture(textures: &Textures, mips: u32, slices: u32, format: u32, flags: u32) -> Arc<Tex> {
        Arc::new(textures.make(Shape { dimension: 3, width: 64, height: 64, depth: slices, mips, format, samples: 1, flags }).expect("a texture"))
    }

    #[test]
    fn the_engines_short_ranges_and_barriers_name_the_same_parts() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let t = texture(&textures, 5, 3, 28, TARGET);
        let r = |mips, slices, planes| Range { mips, slices, planes };
        assert_eq!(Range::of_engine([0xffff, 0xffff, 0xffff], &t), r([0, 5], [0, 3], [0, 1]));
        // Level 2 to 3 of slice 1.
        assert_eq!(Range::of_engine([2 | 1 << 5, 2 | 1 << 5, 0x5003], &t), r([2, 2], [1, 1], [0, 1]));
        assert_eq!(Range::of_barrier([2, 2, 1, 1, 0, 1], &t), r([2, 2], [1, 1], [0, 1]));
        assert_eq!(Range::of_barrier([u32::MAX, 0, 0, 0, 0, 0], &t), Range::whole(&t));
        assert_eq!(Range::of_barrier([7, 0, 0, 0, 0, 0], &t), r([2, 1], [1, 1], [0, 1]));
        // Past the end: what there is of it.
        assert_eq!(Range::of_barrier([4, 9, 2, 9, 0, 9], &t), r([4, 1], [2, 1], [0, 1]));
        assert_eq!(r([1, 2], [1, 2], [0, 1]).each(5, 3).collect::<Vec<_>>(), [6, 7, 11, 12]);
    }

    /// Goes through what a frame does to textures; the debug layer checks every barrier against the ones before it.
    #[test]
    fn textures_leave_home_and_come_back_with_barriers_the_card_takes() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let colour = texture(&textures, 4, 2, 28, TARGET | UNORDERED);
        let other = texture(&textures, 1, 1, 10, TARGET);
        let depth = texture(&textures, 1, 1, 45, DEPTH);
        let mut t = Tracker::default();
        let target = |tex: &Arc<Tex>, range, layout| Bound { tex: tex.clone(), range, layout };
        let level = |m| Range { mips: [m, 1], slices: [0, 1], planes: [0, 1] };
        let work = crate::render::testgpu::committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 256, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        // (The second time level 3 is written already, so its neighbours change one by one, and level 2 in the barrier that waits for it.)
        for calls in [4, 2] {
            t.enter();
            gpu.run(|l| {
                // (A list of barriers alone is something the debug layer remarks on.)
                // SAFETY: a buffer of ours that outlives the run.
                unsafe { l.WriteBufferImmediate(1, &D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: work.GetGPUVirtualAddress(), Value: 1 }, None) };
                // Shaders write two levels, one is then drawn into and back.
                t.state(&colour, Range { mips: [1, 2], slices: [0, 2], planes: [0, 1] }, true, true);
                t.emit(l);
                assert_eq!((t.layout(&colour, 0), t.layout(&colour, 1), t.layout(&colour, 6)), (Layout::Home, Layout::Written, Layout::Written));
                let planes = |p| Range { mips: [0, 1], slices: [0, 1], planes: [p, 1] };
                let first = [target(&colour, level(1), Layout::Target), target(&depth, planes(0), Layout::DepthRead), target(&depth, planes(1), Layout::Depth)];
                t.bind(&first);
                t.emit(l);
                let before = t.counts.textures;
                t.bind(&first);
                t.emit(l);
                assert_eq!((t.counts.textures, t.layout(&colour, 1)), (before, Layout::Target), "the same targets again cost nothing");
                // The engine reads the level while it is still bound; the next draw takes it back.
                t.state(&colour, level(1), false, true);
                t.emit(l);
                assert_eq!(t.layout(&colour, 1), Layout::Home);
                t.bind(&first);
                t.emit(l);
                assert_eq!(t.layout(&colour, 1), Layout::Target);
                // Another target: the first goes to what was said last, depth stays.
                t.bind(&[target(&other, Range::whole(&other), Layout::Target), first[1].clone(), first[2].clone()]);
                t.emit(l);
                assert_eq!((t.layout(&colour, 1), t.layout(&colour, 2), t.layout(&depth, 0)), (Layout::Home, Layout::Written, Layout::DepthRead));
                t.unbind();
                t.emit(l);
                assert_eq!((t.layout(&other, 0), t.layout(&depth, 1)), (Layout::Home, Layout::Home));
                // Changed twice before a command: one barrier where it is the same part, two calls where it is not.
                let before = (t.counts.emitted, t.counts.textures);
                t.state(&colour, level(2), false, true);
                t.bind(&[target(&colour, level(2), Layout::Target)]);
                t.emit(l);
                assert_eq!((t.counts.emitted - before.0, t.counts.textures - before.1), (1, 1));
                t.unbind();
                t.state(&colour, Range { mips: [1, 3], slices: [0, 1], planes: [0, 1] }, true, true);
                t.visit(&colour, level(2));
                t.emit(l);
                assert_eq!((t.counts.emitted - before.0, t.layout(&colour, 2), t.layout(&colour, 3)), (calls, Layout::Home, Layout::Written));
                t.after_visit(&colour, level(2));
                t.emit(l);
                assert_eq!(t.layout(&colour, 2), Layout::Written);
                t.leave();
                t.emit(l);
            });
            assert!((0..8).all(|i| t.layout(&colour, i) == Layout::Home), "everything is home at the end of a list");
        }
        // The second list began with what shaders write; a new segment does not.
        assert_eq!(t.counts.entered, 1);
        t.segment();
        t.enter();
        assert!(t.pending.changes.is_empty() && !t.memory.is_none());
        // Without a list only the wish is noted.
        t.state(&colour, level(3), true, false);
        assert!(t.pending.changes.is_empty());
        t.enter();
        assert_eq!(t.pending.changes.len(), 1);
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    /// The card has no depth texture that shaders write: the texels go to another one, and come back when something else is next.
    #[test]
    fn what_shaders_write_of_a_depth_texture_goes_there_and_comes_back() {
        const ROW: u64 = 256;
        const SLICE: u64 = 64 * ROW;
        let Some(gpu) = Gpu::get() else { return };
        let device = &gpu.device;
        let textures = Textures::new(device).expect("textures");
        let tex = texture(&textures, 1, 3, 53, DEPTH | UNORDERED);
        let twin = tex.twins[0].clone().expect("one for shaders to write");
        let bytes = crate::render::testgpu::committed(device, D3D12_HEAP_TYPE_DEFAULT, 6 * SLICE, D3D12_RESOURCE_FLAG_NONE);
        let texels: Vec<u8> = (0..3 * SLICE / 2).flat_map(|i| ((i * 37 + 11) as u16).to_le_bytes()).collect();
        gpu.write_buffer(&bytes, 0, &texels);
        let slice = |s| Range { mips: [0, 1], slices: [s, 1], planes: [0, 1] };
        let lent = |r: &ID3D12Resource| std::mem::ManuallyDrop::new(Some(r.clone()));
        let texel_side = |s: u32| D3D12_TEXTURE_COPY_LOCATION {
            pResource: lent(&tex.resource),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: s },
        };
        let byte_side = |at: u64| D3D12_TEXTURE_COPY_LOCATION {
            pResource: lent(&bytes),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: at,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(53), Width: 64, Height: 64, Depth: 1, RowPitch: ROW as u32 },
                },
            },
        };
        // Views of what shaders write, one for each slice: where the processor finds them, and where the card does.
        // SAFETY: heaps of our own, views of a live texture.
        let (seen, plain, step) = unsafe {
            let heap = |flags| -> ID3D12DescriptorHeap {
                let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 3, Flags: flags, NodeMask: 0 };
                device.CreateDescriptorHeap(&desc).expect("a heap")
            };
            let (seen, plain) = (heap(D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE), heap(D3D12_DESCRIPTOR_HEAP_FLAG_NONE));
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            for s in 0..3 {
                let asked = [57, 5, 0, s, 1, 0, 0, 0, 0, 0];
                let (w, _) = tex.view(Some(&asked), true).expect("a view for shaders to write");
                let w = crate::render::textures::as_desc::<D3D12_UNORDERED_ACCESS_VIEW_DESC, 10>(&w);
                for h in [&seen, &plain] {
                    let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: h.GetCPUDescriptorHandleForHeapStart().ptr + (s * step) as usize };
                    device.CreateUnorderedAccessView(tex.viewed(true, 0), None, Some(&w), at);
                }
            }
            (seen, plain, step)
        };
        let write = |l: &ID3D12GraphicsCommandList7, s: u32, value: u32| {
            // SAFETY: the views just made; the heap stays until the work is done.
            unsafe {
                l.SetDescriptorHeaps(&[Some(seen.clone())]);
                let card = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: seen.GetGPUDescriptorHandleForHeapStart().ptr + u64::from(s * step) };
                let here = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: plain.GetCPUDescriptorHandleForHeapStart().ptr + (s * step) as usize };
                l.ClearUnorderedAccessViewUint(card, here, &twin, &[value; 4], &[]);
            }
        };
        let mut t = Tracker::default();
        t.enter();
        gpu.run(|l| {
            t.emit(l);
            // SAFETY: whole slices, both sides at home.
            (0..3).for_each(|s| unsafe { l.CopyTextureRegion(&texel_side(s), 0, 0, 0, &byte_side(u64::from(s) * SLICE), None) });
            t.memory();
            // Slice 1: from home and home again.
            t.state(&tex, slice(1), true, true);
            t.emit(l);
            assert_eq!((t.counts.handed, t.layout(&tex, 1), t.layout(&tex, 0)), (1, Layout::Written, Layout::Home));
            write(l, 1, 0x1234);
            // Said twice before a command, there and back: nothing to do.
            t.state(&tex, slice(1), false, true);
            t.state(&tex, slice(1), true, true);
            t.memory();
            t.emit(l);
            assert_eq!(t.counts.handed, 1);
            t.state(&tex, slice(1), false, true);
            // Slice 2: a target, then written, then a target again, and home with the list's end.
            let target = [Bound { tex: tex.clone(), range: slice(2), layout: Layout::Depth }];
            t.bind(&target);
            t.emit(l);
            t.unbind();
            t.state(&tex, slice(2), true, true);
            t.emit(l);
            write(l, 2, 0x4321);
            t.state(&tex, slice(2), false, false);
            t.bind(&target);
            t.emit(l);
            assert_eq!((t.counts.handed, t.layout(&tex, 2)), (4, Layout::Depth));
            t.leave();
            t.emit(l);
        });
        let read_back = || {
            gpu.run(|l| {
                // SAFETY: as above.
                (0..3).for_each(|s| unsafe { l.CopyTextureRegion(&byte_side((3 + u64::from(s)) * SLICE), 0, 0, 0, &texel_side(s), None) });
            });
            let all = gpu.read_buffer(&bytes, 3 * SLICE, 3 * SLICE);
            // (Of each row what the texture has: 128 bytes.)
            move |s: u64, y: u64| all[(s * SLICE + y * ROW) as usize..][..128].to_vec()
        };
        let of = |value: u16| value.to_le_bytes().repeat(64);
        let row = read_back();
        for y in [0, 63] {
            assert_eq!(row(0, y), texels[(y * ROW) as usize..][..128], "nobody wrote the first slice");
            assert_eq!((row(1, y), row(2, y)), (of(0x1234), of(0x4321)));
        }
        // On a compute queue too (hand off from Direct-queue home to cross-queue COMMON first when DARNER_DIRECT_HOME is on;
        // standalone barrier-only command lists use SYNC_NONE + NO_ACCESS per D3D12 Enhanced Barriers specification).
        let standalone_bridge = |res: &ID3D12Resource, from: D3D12_BARRIER_LAYOUT, to: D3D12_BARRIER_LAYOUT| D3D12_TEXTURE_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC_NONE,
            SyncAfter: D3D12_BARRIER_SYNC_NONE,
            AccessBefore: D3D12_BARRIER_ACCESS_NO_ACCESS,
            AccessAfter: D3D12_BARRIER_ACCESS_NO_ACCESS,
            LayoutBefore: from,
            LayoutAfter: to,
            // SAFETY: borrowed COM pointer valid for the `Barrier` call.
            pResource: unsafe { std::mem::transmute_copy(res) },
            Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
            Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
        };
        if direct_home() {
            gpu.run(|l| {
                let b = [
                    standalone_bridge(&tex.resource, home_layout(), D3D12_BARRIER_LAYOUT_COMMON),
                    standalone_bridge(&twin, home_layout(), D3D12_BARRIER_LAYOUT_COMMON),
                ];
                let group = D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_TEXTURE, NumBarriers: 2, Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: b.as_ptr() } };
                // SAFETY: live textures in Direct-queue home layout transitioning to cross-queue COMMON for the compute queue.
                unsafe { l.Barrier(&[group]) };
            });
        }
        let mut ct = Tracker::new(true);
        // SAFETY: objects of our own; the wait returns when the queue is done.
        unsafe {
            let queue: ID3D12CommandQueue =
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_COMPUTE, ..Default::default() }).expect("a queue");
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE).expect("an allocator");
            let l: ID3D12GraphicsCommandList7 = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COMPUTE, &allocator, None).expect("a list");
            ct.segment();
            ct.enter();
            ct.state(&tex, slice(0), true, true);
            ct.emit(&l);
            write(&l, 0, 0x777);
            ct.leave();
            ct.emit(&l);
            l.Close().expect("closed");
            queue.ExecuteCommandLists(&[Some(windows::core::Interface::cast(&l).expect("a list"))]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("a fence");
            queue.Signal(&fence, 1).expect("a signal");
            fence.SetEventOnCompletion(1, Default::default()).expect("done");
        }
        if direct_home() {
            gpu.run(|l| {
                let b = [
                    standalone_bridge(&tex.resource, D3D12_BARRIER_LAYOUT_COMMON, home_layout()),
                    standalone_bridge(&twin, D3D12_BARRIER_LAYOUT_COMMON, home_layout()),
                ];
                let group = D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_TEXTURE, NumBarriers: 2, Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: b.as_ptr() } };
                // SAFETY: live textures returning to Direct-queue home layout after compute queue completion.
                unsafe { l.Barrier(&[group]) };
            });
        }
        let row = read_back();
        assert_eq!((row(0, 0), row(0, 63), row(1, 5), row(2, 5)), (of(0x777), of(0x777), of(0x1234), of(0x4321)));
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }
    /// Depth with a stencil: compute programs write each half on its own, and the other one keeps what it has.
    #[test]
    fn both_halves_of_depth_with_a_stencil_go_there_and_come_back() {
        const ROW: u64 = 256;
        const PART: u64 = 64 * ROW;
        let Some(gpu) = Gpu::get() else { return };
        let device = &gpu.device;
        let textures = Textures::new(device).expect("textures");
        // Two slices; the parts in the buffer as the texture numbers them: depth, depth, stencil, stencil.
        let tex = texture(&textures, 1, 2, 118, DEPTH | UNORDERED);
        let bytes = crate::render::testgpu::committed(device, D3D12_HEAP_TYPE_DEFAULT, 8 * PART, D3D12_RESOURCE_FLAG_NONE);
        let mut first = vec![0u8; 4 * PART as usize];
        for i in 0..2 * PART as usize / 4 {
            first[4 * i..][..4].copy_from_slice(&((i % 9973) as f32 / 9973.0).to_le_bytes());
        }
        for (i, b) in first[2 * PART as usize..].iter_mut().enumerate() {
            *b = if i % 256 < 64 { (i * 7 / 3) as u8 } else { 0 };
        }
        gpu.write_buffer(&bytes, 0, &first);
        let lent = |r: &ID3D12Resource| std::mem::ManuallyDrop::new(Some(r.clone()));
        let texels = |part: u32| D3D12_TEXTURE_COPY_LOCATION {
            pResource: lent(&tex.resource),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: part },
        };
        let place = |at: u64, part: u32| D3D12_TEXTURE_COPY_LOCATION {
            pResource: lent(&bytes),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: at + u64::from(part) * PART,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(if part < 2 { 39 } else { 60 }),
                        Width: 64,
                        Height: 64,
                        Depth: 1,
                        RowPitch: ROW as u32,
                    },
                },
            },
        };
        // The views compute programs write through: 16-bit numbers and bytes, as the engine asks for them.
        // SAFETY: heaps of our own, views of a live texture.
        let (seen, plain, step) = unsafe {
            let heap = |flags| -> ID3D12DescriptorHeap {
                let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 4, Flags: flags, NodeMask: 0 };
                device.CreateDescriptorHeap(&desc).expect("a heap")
            };
            let (seen, plain) = (heap(D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE), heap(D3D12_DESCRIPTOR_HEAP_FLAG_NONE));
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            for part in 0..4 {
                let (slice, plane) = (part % 2, part / 2);
                let (w, of) = tex.view(Some(&[[56, 62][plane as usize], 5, 0, slice, 1, plane, 0, 0, 0, 0]), true).expect("a view");
                assert_eq!(of.plane, plane);
                let w = crate::render::textures::as_desc::<D3D12_UNORDERED_ACCESS_VIEW_DESC, 10>(&w);
                for h in [&seen, &plain] {
                    let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: h.GetCPUDescriptorHandleForHeapStart().ptr + (part * step) as usize };
                    device.CreateUnorderedAccessView(tex.viewed(true, plane), None, Some(&w), at);
                }
            }
            (seen, plain, step)
        };
        // A kind of light, as the engine writes it down and compares it, and bits beside it.
        let kind = |k: u32| k as f32 * 1.525_902_2e-5;
        let write = |l: &ID3D12GraphicsCommandList7, part: u32, value: u32| {
            // SAFETY: the views just made; the heap stays until the work is done.
            unsafe {
                l.SetDescriptorHeaps(&[Some(seen.clone())]);
                let card = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: seen.GetGPUDescriptorHandleForHeapStart().ptr + u64::from(part * step) };
                let here = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: plain.GetCPUDescriptorHandleForHeapStart().ptr + (part * step) as usize };
                if part < 2 {
                    l.ClearUnorderedAccessViewFloat(card, here, tex.viewed(true, 0), &[kind(value); 4], &[]);
                } else {
                    l.ClearUnorderedAccessViewUint(card, here, tex.viewed(true, 1), &[value; 4], &[]);
                }
            }
        };
        let read_back = || {
            gpu.run(|l| {
                // SAFETY: whole parts, both sides at home.
                (0..4).for_each(|p| unsafe { l.CopyTextureRegion(&place(4 * PART, p), 0, 0, 0, &texels(p), None) });
            });
            let all = gpu.read_buffer(&bytes, 4 * PART, 4 * PART);
            // (Of each row what the part has.)
            move |part: usize, y: usize| all[part * PART as usize + y * ROW as usize..][..if part < 2 { 256 } else { 64 }].to_vec()
        };
        let before = |part: usize, y: usize| first[part * PART as usize + y * ROW as usize..][..if part < 2 { 256 } else { 64 }].to_vec();
        let depth = |k: u32| kind(k).to_le_bytes().repeat(64);
        let mut t = Tracker::default();
        t.enter();
        gpu.run(|l| {
            t.emit(l);
            // SAFETY: whole parts, both sides at home.
            (0..4).for_each(|p| unsafe { l.CopyTextureRegion(&texels(p), 0, 0, 0, &place(0, p), None) });
            t.memory();
            // The stencil of the second slice alone, then both halves of the first.
            t.state(&tex, Range { mips: [0, 1], slices: [1, 1], planes: [1, 1] }, true, true);
            t.emit(l);
            assert_eq!((t.counts.handed, t.layout(&tex, 3), t.layout(&tex, 1)), (1, Layout::Written, Layout::Home));
            write(l, 3, 0x85);
            t.state(&tex, Range { mips: [0, 1], slices: [0, 1], planes: [0, 2] }, true, true);
            t.emit(l);
            write(l, 0, 3);
            write(l, 2, 7);
            t.leave();
            t.emit(l);
        });
        let row = read_back();
        for y in [0, 31, 63] {
            assert_eq!((row(0, y), row(2, y)), (depth(3), vec![7; 64]), "row {y}: both halves written");
            assert_eq!((row(1, y), row(3, y)), (before(1, y), vec![0x85; 64]), "row {y}: the stencil alone");
        }
        // All of it at once, of which one part is written, on its way to be a target that is only compared.
        t.segment();
        t.enter();
        gpu.run(|l| {
            t.state(&tex, Range::whole(&tex), true, true);
            t.emit(l);
            write(l, 1, 254);
            t.state(&tex, Range::whole(&tex), false, false);
            t.bind(&[Bound { tex: tex.clone(), range: Range::whole(&tex), layout: Layout::DepthRead }]);
            t.emit(l);
            assert_eq!(t.layout(&tex, 1), Layout::DepthRead);
            t.leave();
            t.emit(l);
        });
        let row = read_back();
        for y in [0, 63] {
            assert_eq!((row(0, y), row(1, y), row(2, y), row(3, y)), (depth(3), depth(254), vec![7; 64], vec![0x85; 64]), "row {y}");
        }
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    /// Of a program that is known to write all of a depth texture nothing is brought to where it writes, and what one leaves alone stays behind.
    /// (Ported from `recompdev/tequila` `2181b3ed`, GPL-3.0-or-later.)
    #[test]
    fn what_a_dispatch_is_known_to_do_saves_copies_and_changes_nothing() {
        assert!(knows_for(None));
        assert!(knows_for(Some("0")));
        assert!(!knows_for(Some("1")));
        assert_eq!(known(0xf0c9_1b4d_2578_f5bf), Some((&[2, 6][..], 8)));
        assert_eq!(known(0xbad0_1f53_f532_48e5), Some((&[5][..], 0)));
        assert_eq!(known(0x53bf_43a0_abcc_da0e), Some((&[1][..], 8)));
        assert_eq!(known(0x1234), None);

        const PART: u64 = 64 * 256;
        let Some(gpu) = Gpu::get() else { return };
        let device = &gpu.device;
        let textures = Textures::new(device).expect("textures");
        let tex = texture(&textures, 1, 1, 118, DEPTH | UNORDERED);
        let bytes = crate::render::testgpu::committed(device, D3D12_HEAP_TYPE_DEFAULT, 2 * PART, D3D12_RESOURCE_FLAG_NONE);
        // SAFETY: heaps of our own, views of live textures.
        let (seen, plain, step) = unsafe {
            let heap = |flags| -> ID3D12DescriptorHeap {
                let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 2, Flags: flags, NodeMask: 0 };
                device.CreateDescriptorHeap(&desc).expect("a heap")
            };
            let (seen, plain) = (heap(D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE), heap(D3D12_DESCRIPTOR_HEAP_FLAG_NONE));
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            for (plane, format) in [(0, 0), (1, 62)] {
                let (w, part) = tex.view(Some(&[format, 4, 0, plane, 0, 0, 0, 0, 0, 0]), true).expect("a view for shaders to write");
                assert_eq!(part.plane, plane);
                let w = crate::render::textures::as_desc::<D3D12_UNORDERED_ACCESS_VIEW_DESC, 10>(&w);
                for h in [&seen, &plain] {
                    let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: h.GetCPUDescriptorHandleForHeapStart().ptr + (plane * step) as usize };
                    device.CreateUnorderedAccessView(tex.viewed(true, plane), None, Some(&w), at);
                }
            }
            (seen, plain, step)
        };
        let write = |l: &ID3D12GraphicsCommandList7, plane: u32, value: u32| {
            // SAFETY: the views just made; the heap stays until the work is done.
            unsafe {
                l.SetDescriptorHeaps(&[Some(seen.clone())]);
                let card = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: seen.GetGPUDescriptorHandleForHeapStart().ptr + u64::from(plane * step) };
                let here = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: plain.GetCPUDescriptorHandleForHeapStart().ptr + (plane * step) as usize };
                let bits = if plane == 0 { (value as f32 / 256.0).to_bits() } else { value };
                l.ClearUnorderedAccessViewUint(card, here, tex.viewed(true, plane), &[bits; 4], &[]);
            }
        };
        let has = || {
            gpu.run(|l| {
                for plane in 0..2 {
                    let side = |r: &ID3D12Resource, to: Option<D3D12_PLACED_SUBRESOURCE_FOOTPRINT>| D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::ManuallyDrop::new(Some(r.clone())),
                        Type: if to.is_some() { D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT } else { D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX },
                        Anonymous: to.map_or(D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: plane }, |placed_footprint| D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: placed_footprint }),
                    };
                    let format = windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(if plane == 0 { 39 } else { 60 });
                    let place = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: u64::from(plane) * PART,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: 64, Height: 64, Depth: 1, RowPitch: 256 },
                    };
                    // SAFETY: whole parts, both sides at home.
                    unsafe { l.CopyTextureRegion(&side(&bytes, Some(place)), 0, 0, 0, &side(&tex.resource, None), None) };
                }
            });
            let (d, s) = (gpu.read_buffer(&bytes, 0, PART), gpu.read_buffer(&bytes, PART, PART));
            assert!((0..64).all(|y| d[y * 256..][..256] == d[..4].repeat(64)[..] && s[y * 256..][..64] == [s[0]; 64]), "all alike");
            ((f32::from_le_bytes([d[0], d[1], d[2], d[3]]) * 256.0) as u32, u32::from(s[0]))
        };
        let (mut t, whole) = (Tracker::default(), Range::whole(&tex));
        use Writes::{All, Nothing, Some as Part};
        let all = [
            ([Part, Part], 1, [true, true], [Some(3), Some(7)], (3, 7)),
            ([Part, Nothing], 1, [true, false], [Some(9), None], (9, 7)),
            ([Nothing, Part], 1, [false, true], [None, Some(8)], (9, 8)),
            ([All, All], 0, [true, true], [Some(11), Some(5)], (11, 5)),
            ([All, Nothing], 0, [true, false], [Some(12), None], (12, 5)),
            ([Part, All], 1, [true, true], [None, Some(6)], (12, 6)),
            ([Nothing, Nothing], 1, [true, true], [None, None], (12, 6)),
        ];
        for (does, copied, theirs, writes, then) in all {
            for more in [false, true] {
                t.segment();
                t.enter();
                let before = t.counts.handed;
                gpu.run(|l| {
                    t.state(&tex, whole, true, true);
                    t.does(&tex, does);
                    t.emit(l);
                    assert_eq!(t.counts.handed - before, copied, "{does:?}");
                    assert_eq!([0, 1].map(|i| t.layout(&tex, i) == Layout::Written), theirs, "{does:?}");
                    (0..2).filter_map(|p| Some((p, writes[p as usize]?))).for_each(|(p, value)| write(l, p, value));
                    if more {
                        t.others();
                        t.memory();
                        t.emit(l);
                        assert_eq!([0, 1].map(|i| t.layout(&tex, i)), [Layout::Written; 2], "{does:?}");
                    }
                    t.state(&tex, whole, false, true);
                    t.emit(l);
                    t.leave();
                    t.emit(l);
                });
                assert_eq!(has(), then, "{does:?}, more: {more}");
            }
        }
        assert!(t.counts.elided > 0, "expected elided depth-twin plane copies");
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    /// Wave 11 regression (`#441`/`#443`): when a depth-stencil texture was previously bound as DSV in the same list,
    /// `state(..., true, true)` clears `settled` while leaving `tex` in `bound`. A subsequent `does([Some, Nothing])` +
    /// `others()` MUST still hand plane-1 stencil over to its UAV twin instead of permanently dropping it.
    #[test]
    fn wave11_bound_depth_then_uav_does_not_drop_stencil_handover() {
        const PART: u64 = 64 * 256;
        let Some(gpu) = Gpu::get() else { return };
        let device = &gpu.device;
        let textures = Textures::new(device).expect("textures");
        let tex = texture(&textures, 1, 1, 118, DEPTH | UNORDERED);
        let bytes = crate::render::testgpu::committed(device, D3D12_HEAP_TYPE_DEFAULT, 2 * PART, D3D12_RESOURCE_FLAG_NONE);
        // SAFETY: heaps of our own, views of live textures.
        let (seen, plain, step) = unsafe {
            let heap = |flags| -> ID3D12DescriptorHeap {
                let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 2, Flags: flags, NodeMask: 0 };
                device.CreateDescriptorHeap(&desc).expect("a heap")
            };
            let (seen, plain) = (heap(D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE), heap(D3D12_DESCRIPTOR_HEAP_FLAG_NONE));
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            for (plane, format) in [(0, 0), (1, 62)] {
                let (w, _) = tex.view(Some(&[format, 4, 0, plane, 0, 0, 0, 0, 0, 0]), true).expect("a view");
                let w = crate::render::textures::as_desc::<D3D12_UNORDERED_ACCESS_VIEW_DESC, 10>(&w);
                for h in [&seen, &plain] {
                    let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: h.GetCPUDescriptorHandleForHeapStart().ptr + (plane * step) as usize };
                    device.CreateUnorderedAccessView(tex.viewed(true, plane), None, Some(&w), at);
                }
            }
            (seen, plain, step)
        };
        let write_uav = |l: &ID3D12GraphicsCommandList7, plane: u32, value: u32| unsafe {
            l.SetDescriptorHeaps(&[Some(seen.clone())]);
            let card = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: seen.GetGPUDescriptorHandleForHeapStart().ptr + u64::from(plane * step) };
            let here = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: plain.GetCPUDescriptorHandleForHeapStart().ptr + (plane * step) as usize };
            let bits = if plane == 0 { (value as f32 / 256.0).to_bits() } else { value };
            l.ClearUnorderedAccessViewUint(card, here, tex.viewed(true, plane), &[bits; 4], &[]);
        };

        let mut t = Tracker::default();
        let whole = Range::whole(&tex);
        let dsv_planes = [
            Bound { tex: tex.clone(), range: Range { mips: [0, 1], slices: [0, 1], planes: [0, 1] }, layout: Layout::Depth },
            Bound { tex: tex.clone(), range: Range { mips: [0, 1], slices: [0, 1], planes: [1, 1] }, layout: Layout::Depth },
        ];
        t.enter();
        gpu.run(|l| {
            // 1. Earlier draw binds depth+stencil (`tex` now in `t.bound` with `settled == true`).
            t.bind(&dsv_planes);
            t.emit(l);
            assert_eq!([t.layout(&tex, 0), t.layout(&tex, 1)], [Layout::Depth, Layout::Depth]);
            // 2. Engine transitions `tex` to UAV (`settled = false`, `tex` remains in `t.bound`).
            t.state(&tex, whole, true, true);
            // 3. Water depth sort (`0xbad0_1f53_f532_48e5`) touches plane 0 only -> plane 1 deferred in `t.behind`.
            t.does(&tex, [Writes::Some, Writes::Nothing]);
            t.emit(l);
            assert_eq!([t.layout(&tex, 0), t.layout(&tex, 1)], [Layout::Written, Layout::Depth]);
            write_uav(l, 0, 19);
            // 4. Subsequent dispatch calls `others()` -> MUST catch up plane 1 to `Layout::Written`!
            t.others();
            t.memory();
            t.emit(l);
            assert_eq!(
                [t.layout(&tex, 0), t.layout(&tex, 1)],
                [Layout::Written, Layout::Written],
                "plane-1 stencil handover must NOT be dropped after prior bind()"
            );
            write_uav(l, 1, 0x5A);
            t.state(&tex, whole, false, true);
            t.emit(l);
            t.leave();
            t.emit(l);
        });
        // Verify stencil value `0x5A` was copied back from plane-1 twin into `tex.resource`.
        gpu.run(|l| {
            let side = |r: &ID3D12Resource, to: Option<D3D12_PLACED_SUBRESOURCE_FOOTPRINT>| D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::ManuallyDrop::new(Some(r.clone())),
                Type: if to.is_some() { D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT } else { D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX },
                Anonymous: to.map_or(D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 1 }, |pf| D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: pf }),
            };
            let place = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: PART,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(60), Width: 64, Height: 64, Depth: 1, RowPitch: 256 },
            };
            // SAFETY: plane 1 at home.
            unsafe { l.CopyTextureRegion(&side(&bytes, Some(place)), 0, 0, 0, &side(&tex.resource, None), None) };
        });
        let s = gpu.read_buffer(&bytes, PART, PART);
        assert_eq!(s[0], 0x5A, "plane-1 stencil must reflect twin UAV write after catch_up()");
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    #[test]
    fn direct_home_env_and_global_wait_scope() {
        assert!(!direct_home_for(None), "DARNER_DIRECT_HOME must default OFF (COMMON)");
        assert!(direct_home_for(Some("1")));
        assert!(direct_home_for(Some("true")));
        assert!(direct_home_for(Some("ON")));
        assert!(direct_home_for(Some(" yes ")));
        assert!(!direct_home_for(Some("0")));
        assert!(!direct_home_for(Some("false")));
        assert!(!direct_home_for(Some("off")));
        assert!(!direct_home_for(Some(" NO ")));
        assert!(!rest_near_for(false, false, None), "default rests in COMMON");
        assert!(rest_near_for(false, true, None), "DARNER_DIRECT_HOME=1 opts in");
        assert!(rest_near_for(false, false, Some("1")), "DARNER_PC_RENDER_NEAR=1 opts in");
        assert!(!rest_near_for(false, true, Some("0")), "DARNER_PC_RENDER_NEAR=0 overrides off");
        assert!(!rest_near_for(true, true, Some("1")), "title async compute forbids DIRECT_QUEUE_COMMON");

        let mut g = GlobalWait::NONE;
        assert!(g.is_none());
        g.add(Wait::SHADING_UAV);
        let (bs, n) = g.to_api(false, true);
        assert_eq!(n, 1);
        let b = bs[0];
        assert_ne!(b.SyncBefore.0 & D3D12_BARRIER_SYNC_RENDER_TARGET.0, 0, "ShadingUav must sync prior RT writes");
        assert_eq!(
            b.AccessBefore.0 & D3D12_BARRIER_ACCESS_DEPTH_STENCIL_WRITE.0,
            0,
            "ShadingUav must not set global AccessBefore=DEPTH_STENCIL_WRITE (rejected by D3D12 Close with E_INVALIDARG)"
        );
        assert_ne!(b.SyncAfter.0 & D3D12_BARRIER_SYNC_DEPTH_STENCIL.0, 0, "ShadingUav must sync subsequent DS readers/writers");
        assert_ne!(b.SyncBefore.0 & D3D12_BARRIER_SYNC_COPY.0, 0, "ShadingUav must sync prior Copy writes");
        assert_ne!(b.SyncBefore.0 & D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE.0, 0, "ShadingUav must sync prior RTAS writes");
        assert_ne!(b.AccessBefore.0 & D3D12_BARRIER_ACCESS_UNORDERED_ACCESS.0, 0);
        assert_ne!(b.SyncAfter.0 & D3D12_BARRIER_SYNC_EXECUTE_INDIRECT.0, 0);

        let mut c = GlobalWait::NONE;
        c.add(Wait::COPY_WRITE);
        let (bcs, nc) = c.to_api(false, true);
        assert_eq!(nc, 1);
        let bc = bcs[0];
        assert_eq!(bc.SyncBefore, D3D12_BARRIER_SYNC_COPY);
        assert_eq!(bc.AccessBefore, D3D12_BARRIER_ACCESS_COPY_DEST);
        assert_eq!(bc.SyncBefore.0 & D3D12_BARRIER_SYNC_RENDER_TARGET.0, 0, "CopyWrite must not flush CB");
        assert_ne!(bc.SyncAfter.0 & D3D12_BARRIER_SYNC_PREDICATION.0, 0);

        // Distinct SHADING_UAV + COPY_WRITE stay two narrow barriers without widening to SYNC_ALL.
        g.add(Wait::COPY_WRITE);
        let (both, nb) = g.to_api(false, true);
        assert_eq!(nb, 2);
        assert_ne!(both[0].SyncBefore.0 & D3D12_BARRIER_SYNC_RENDER_TARGET.0, 0);
        assert_eq!(both[1].SyncBefore.0 & D3D12_BARRIER_SYNC_RENDER_TARGET.0, 0);

        // Kill switch (`narrow = false`) or FULL widens to SYNC_ALL / ACCESS_COMMON.
        assert_eq!(g.to_api(false, false).0[0].SyncBefore, D3D12_BARRIER_SYNC_ALL);
        g.add_full();
        let (full, nf) = g.to_api(false, true);
        assert_eq!(nf, 1);
        assert_eq!(full[0].SyncBefore, D3D12_BARRIER_SYNC_ALL);
        assert_eq!(full[0].AccessAfter, D3D12_BARRIER_ACCESS_COMMON);

        // Consecutive Direct list enter() elides duplicate GlobalWait::FULL after leave(), while segment() restores it.
        assert!(skip_enter_flush_for(None));
        assert!(!skip_enter_flush_for(Some("0")));
        let mut tr = Tracker::new(false);
        tr.enter();
        assert!(!tr.memory.is_none(), "first enter in segment must flush");
        tr.memory.clear();
        tr.leave();
        assert!(tr.left_flushed);
        tr.memory.clear();
        tr.enter();
        assert!(tr.memory.is_none(), "consecutive Direct enter after leave elides redundant FULL");
        assert_eq!(tr.counts.enter_elided, 1);
        tr.segment();
        tr.enter();
        assert!(!tr.memory.is_none(), "enter after segment() must flush");
    }

    #[test]
    fn direct_queue_home_common_bridge_and_narrow_globals_pass_d3d_debug() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let rt = texture(&textures, 1, 1, 10, TARGET | UNORDERED);
        let ds = texture(&textures, 1, 1, 45, DEPTH);
        let dst = texture(&textures, 1, 1, 10, TARGET);
        let mut t = Tracker::new(false);
        let work = crate::render::testgpu::committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 256, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        t.enter();
        gpu.run(|l| {
            // SAFETY: live test buffer and textures.
            unsafe { l.WriteBufferImmediate(1, &D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: work.GetGPUVirtualAddress(), Value: 1 }, None) };
            // Exercise every narrow GlobalWait combination on a real Direct queue under HUSTLER_D3D_DEBUG=1.
            t.memory_shading();
            t.emit(l);
            t.memory_copy();
            t.emit(l);
            t.memory_shading();
            t.memory_copy();
            t.emit(l);
            // RT + DS leave Direct-queue home and return without COMMON decompress.
            let targets = [
                Bound { tex: rt.clone(), range: Range::whole(&rt), layout: Layout::Target },
                Bound { tex: ds.clone(), range: Range::whole(&ds), layout: Layout::Depth },
            ];
            t.bind(&targets);
            t.emit(l);
            t.unbind();
            t.emit(l);
            // CopyTextureRegion directly between two DIRECT_QUEUE_COMMON textures (no CopyDest barrier!).
            let loc = |r: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::ManuallyDrop::new(Some(r.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            // SAFETY: identical 64x64 R16G16B16A16_FLOAT textures at home.
            unsafe { l.CopyTextureRegion(&loc(&dst.resource), 0, 0, 0, &loc(&rt.resource), None) };
            t.memory_copy();
            // Bridge temporarily to cross-queue COMMON (as `Recorder::aside_timed` does for passes.rs/FSR/DLSS) and back.
            t.visit_common(&rt);
            t.visit_common(&ds);
            t.emit(l);
            assert_eq!(t.layout(&rt, 0), if t.direct() { Layout::Common } else { Layout::Home });
            t.after_visit_common(&rt);
            t.after_visit_common(&ds);
            t.leave();
            t.emit(l);
        });
        assert_eq!((t.layout(&rt, 0), t.layout(&ds, 0)), (Layout::Home, Layout::Home));
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    #[test]
    #[ignore = "a measurement"]
    fn benchmark_direct_queue_home_layouts_on_rx6950xt() {
        let Some(gpu) = Gpu::get() else { return };
        let device: ID3D12Device10 = windows::core::Interface::cast(&gpu.device).unwrap();
        let make = |format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS, init: D3D12_BARRIER_LAYOUT| -> ID3D12Resource {
            let desc = D3D12_RESOURCE_DESC1 {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 2560,
                Height: 1440,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: flags,
                ..Default::default()
            };
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let mut r = None;
            unsafe { device.CreateCommittedResource3(&heap, D3D12_HEAP_FLAG_NONE, &desc, init, None, None, None, &mut r) }.unwrap();
            r.unwrap()
        };
        let mut queries: Option<ID3D12QueryHeap> = None;
        unsafe { gpu.device.CreateQueryHeap(&D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 2, NodeMask: 0 }, &mut queries) }.unwrap();
        let queries = queries.unwrap();
        let times = crate::render::testgpu::committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 16, D3D12_RESOURCE_FLAG_NONE);
        let rate = unsafe { gpu.queue.GetTimestampFrequency() }.unwrap() as f64;

        let rt_use = (D3D12_BARRIER_SYNC_RENDER_TARGET, D3D12_BARRIER_ACCESS_RENDER_TARGET, D3D12_BARRIER_LAYOUT_RENDER_TARGET);
        let ds_use = (D3D12_BARRIER_SYNC_DEPTH_STENCIL, D3D12_BARRIER_ACCESS_DEPTH_STENCIL_WRITE, D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_WRITE);
        let uav_gen = (D3D12_BARRIER_SYNC_ALL_SHADING, D3D12_BARRIER_ACCESS_UNORDERED_ACCESS, D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS);
        let uav_dir = (D3D12_BARRIER_SYNC_ALL_SHADING, D3D12_BARRIER_ACCESS_UNORDERED_ACCESS, D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_UNORDERED_ACCESS);
        let read_sync = D3D12_BARRIER_SYNC(D3D12_BARRIER_SYNC_ALL_SHADING.0 | D3D12_BARRIER_SYNC_DEPTH_STENCIL.0 | D3D12_BARRIER_SYNC_COPY.0);
        let read_acc = D3D12_BARRIER_ACCESS(D3D12_BARRIER_ACCESS_SHADER_RESOURCE.0 | D3D12_BARRIER_ACCESS_DEPTH_STENCIL_READ.0 | D3D12_BARRIER_ACCESS_COPY_SOURCE.0);
        let rt_read_sync = D3D12_BARRIER_SYNC(D3D12_BARRIER_SYNC_ALL_SHADING.0 | D3D12_BARRIER_SYNC_COPY.0);
        let rt_read_acc = D3D12_BARRIER_ACCESS(D3D12_BARRIER_ACCESS_SHADER_RESOURCE.0 | D3D12_BARRIER_ACCESS_COPY_SOURCE.0);
        let srv_sync = D3D12_BARRIER_SYNC_ALL_SHADING;
        let srv_acc = D3D12_BARRIER_ACCESS_SHADER_RESOURCE;

        let candidates: &[(&str, D3D12_BARRIER_LAYOUT, D3D12_BARRIER_SYNC, D3D12_BARRIER_ACCESS, D3D12_BARRIER_SYNC, D3D12_BARRIER_ACCESS, (D3D12_BARRIER_SYNC, D3D12_BARRIER_ACCESS, D3D12_BARRIER_LAYOUT))] = &[
            ("COMMON (all/common) + UAV", D3D12_BARRIER_LAYOUT_COMMON, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, uav_gen),
            ("DQ_COMMON (all/common) + UAV", D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COMMON, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, uav_gen),
            ("DQ_COMMON (all/common) + DQ_UAV", D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COMMON, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, uav_dir),
            ("DQ_GENERIC_READ + UAV", D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_GENERIC_READ, rt_read_sync, rt_read_acc, read_sync, read_acc, uav_gen),
            ("DQ_GENERIC_READ + DQ_UAV", D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_GENERIC_READ, rt_read_sync, rt_read_acc, read_sync, read_acc, uav_dir),
            ("DQ_SHADER_RESOURCE + DQ_UAV", D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_SHADER_RESOURCE, srv_sync, srv_acc, srv_sync, srv_acc, uav_dir),
        ];

        const ITERS: u32 = 100;
        let run_pair = |tex: &ID3D12Resource, a: (D3D12_BARRIER_SYNC, D3D12_BARRIER_ACCESS, D3D12_BARRIER_LAYOUT), b: (D3D12_BARRIER_SYNC, D3D12_BARRIER_ACCESS, D3D12_BARRIER_LAYOUT)| -> f64 {
            let mut best = f64::MAX;
            for _ in 0..3 {
                gpu.run(|l| unsafe {
                    l.EndQuery(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 0);
                    for _ in 0..ITERS {
                        let b1 = D3D12_TEXTURE_BARRIER {
                            SyncBefore: a.0, SyncAfter: b.0, AccessBefore: a.1, AccessAfter: b.1, LayoutBefore: a.2, LayoutAfter: b.2,
                            pResource: std::mem::transmute_copy(tex),
                            Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
                            Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
                        };
                        let b2 = D3D12_TEXTURE_BARRIER {
                            SyncBefore: b.0, SyncAfter: a.0, AccessBefore: b.1, AccessAfter: a.1, LayoutBefore: b.2, LayoutAfter: a.2,
                            pResource: std::mem::transmute_copy(tex),
                            Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
                            Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
                        };
                        l.Barrier(&[D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_TEXTURE, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: &b1 } }]);
                        l.Barrier(&[D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_TEXTURE, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: &b2 } }]);
                    }
                    l.EndQuery(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                    l.ResolveQueryData(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &times, 0);
                });
                let t: Vec<u64> = gpu.read_buffer(&times, 0, 16).chunks(8).map(|b| u64::from_le_bytes(b.try_into().unwrap())).collect();
                best = best.min((t[1] - t[0]) as f64 / rate * 1e6 / f64::from(ITERS));
            }
            best
        };

        let run_six = |texs: &[ID3D12Resource; 6], a: (D3D12_BARRIER_SYNC, D3D12_BARRIER_ACCESS, D3D12_BARRIER_LAYOUT), b: (D3D12_BARRIER_SYNC, D3D12_BARRIER_ACCESS, D3D12_BARRIER_LAYOUT)| -> f64 {
            let mut best = f64::MAX;
            for _ in 0..3 {
                gpu.run(|l| unsafe {
                    l.EndQuery(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 0);
                    for _ in 0..ITERS {
                        let b1: [D3D12_TEXTURE_BARRIER; 6] = std::array::from_fn(|i| D3D12_TEXTURE_BARRIER {
                            SyncBefore: a.0, SyncAfter: b.0, AccessBefore: a.1, AccessAfter: b.1, LayoutBefore: a.2, LayoutAfter: b.2,
                            pResource: std::mem::transmute_copy(&texs[i]),
                            Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
                            Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
                        });
                        let b2: [D3D12_TEXTURE_BARRIER; 6] = std::array::from_fn(|i| D3D12_TEXTURE_BARRIER {
                            SyncBefore: b.0, SyncAfter: a.0, AccessBefore: b.1, AccessAfter: a.1, LayoutBefore: b.2, LayoutAfter: a.2,
                            pResource: std::mem::transmute_copy(&texs[i]),
                            Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
                            Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
                        });
                        l.Barrier(&[D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_TEXTURE, NumBarriers: 6, Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: b1.as_ptr() } }]);
                        l.Barrier(&[D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_TEXTURE, NumBarriers: 6, Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: b2.as_ptr() } }]);
                    }
                    l.EndQuery(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                    l.ResolveQueryData(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &times, 0);
                });
                let t: Vec<u64> = gpu.read_buffer(&times, 0, 16).chunks(8).map(|b| u64::from_le_bytes(b.try_into().unwrap())).collect();
                best = best.min((t[1] - t[0]) as f64 / rate * 1e6 / f64::from(ITERS));
            }
            best
        };

        for &(label, layout, s_rt, a_rt, s_ds, a_ds, uav) in candidates {
            let rt = make(windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, layout);
            let ds = make(windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_D32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, layout);
            let ua = make(windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, layout);
            let gbuf: [ID3D12Resource; 6] = std::array::from_fn(|_| make(windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, layout));
            let rt_us = run_pair(&rt, (s_rt, a_rt, layout), rt_use);
            let ds_us = run_pair(&ds, (s_ds, a_ds, layout), ds_use);
            let ua_us = run_pair(&ua, (s_rt, a_rt, layout), uav);
            let six_us = run_six(&gbuf, (s_rt, a_rt, layout), rt_use);
            println!("HOME_BENCH | {label:<34} | RT={rt_us:5.2}us | 6RT={six_us:5.2}us | DS={ds_us:5.2}us | UAV={ua_us:5.2}us");
        }
        // Verify DIRECT_QUEUE_COMMON legally supports CopyTextureRegion as BOTH src & dst with 0 debug complaints!
        let src = make(windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COMMON);
        let dst = make(windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COMMON);
        gpu.run(|l| unsafe {
            let loc = |r: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::ManuallyDrop::new(Some(r.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            l.CopyTextureRegion(&loc(&dst), 0, 0, 0, &loc(&src), None);
        });
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    /// Wave 13: validates that when Async Compute is active (`COMMON` cross-queue home layout),
    /// a Compute-queue `Tracker::new(true)` list and a Direct-queue `Tracker::new(false)` list
    /// can safely share the same UAV/RT texture across queues with a fence sync and ZERO D3D12
    /// Enhanced Barrier debug-layer errors on live RX 6950 XT!
    #[test]
    fn wave13_async_compute_cross_queue_common_layout_zero_debug_errors() {
        use windows::core::Interface;
        let Some(gpu) = Gpu::get() else { return };
        let device10: ID3D12Device10 = gpu.device.cast().expect("ID3D12Device10");
        let desc = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 64,
            Height: 64,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS | D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut res_opt: Option<ID3D12Resource> = None;
        // SAFETY: committed 2D texture in cross-queue `COMMON` home layout.
        unsafe {
            device10
                .CreateCommittedResource3(&props, D3D12_HEAP_FLAG_NONE, &desc, D3D12_BARRIER_LAYOUT_COMMON, None, None, None, &mut res_opt)
                .expect("shared async compute texture");
        }
        let resource = res_opt.unwrap();
        let tex = Arc::new(Tex {
            id: 9001,
            resource: resource.clone(),
            twins: [None, None],
            format: 28,
            casts: vec![28],
            dcc_narrowed: false,
            flags: TARGET | UNORDERED,
            planes: 1,
            bytes: 64 * 64 * 4,
            title: Shape { dimension: 3, width: 64, height: 64, depth: 1, mips: 1, format: 28, samples: 1, flags: TARGET | UNORDERED },
            in_place: None,
            laid: 0,
        });
        let work = crate::render::testgpu::committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 256, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);

        // 1. Execute a real D3D12 COMPUTE-queue command list using `Tracker::new(true)` (`COMMON -> UNORDERED_ACCESS -> COMMON`).
        let compute_queue: ID3D12CommandQueue = unsafe {
            gpu.device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_COMPUTE, ..Default::default() })
                .expect("compute queue")
        };
        let compute_alloc: ID3D12CommandAllocator = unsafe { gpu.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE).expect("compute alloc") };
        let compute_list: ID3D12GraphicsCommandList7 =
            unsafe { gpu.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COMPUTE, &compute_alloc, None).expect("compute list") };
        let mut ct = Tracker::new(true);
        ct.enter();
        ct.state(&tex, Range::whole(&tex), true, true);
        ct.emit(&compute_list);
        // SAFETY: dummy buffer write so list has real GPU work between barriers.
        unsafe { compute_list.WriteBufferImmediate(1, &D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: work.GetGPUVirtualAddress(), Value: 42 }, None) };
        ct.leave();
        ct.emit(&compute_list);
        unsafe { compute_list.Close().expect("close compute list") };
        let fence: ID3D12Fence = unsafe { gpu.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("fence") };
        let cl: ID3D12CommandList = compute_list.cast().unwrap();
        unsafe {
            compute_queue.ExecuteCommandLists(&[Some(cl)]);
            compute_queue.Signal(&fence, 1).expect("signal compute fence");
            fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).expect("wait compute fence");
        }

        // 2. Now execute a Direct-queue list using `COMMON -> RENDER_TARGET -> COMMON` on the exact same texture!
        let mut dt = Tracker::new(false);
        assert!(!ct.home_direct(), "compute tracker must never use DIRECT_QUEUE_* layouts");
        gpu.run(|l| {
            // Directly validate `COMMON -> RENDER_TARGET -> COMMON` transition after compute-queue completion.
            let to_rt = D3D12_TEXTURE_BARRIER {
                SyncBefore: D3D12_BARRIER_SYNC_ALL,
                SyncAfter: D3D12_BARRIER_SYNC_RENDER_TARGET,
                AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
                AccessAfter: D3D12_BARRIER_ACCESS_RENDER_TARGET,
                LayoutBefore: D3D12_BARRIER_LAYOUT_COMMON,
                LayoutAfter: D3D12_BARRIER_LAYOUT_RENDER_TARGET,
                pResource: unsafe { std::mem::transmute_copy(&resource) },
                Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
                Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
            };
            let to_common = D3D12_TEXTURE_BARRIER {
                SyncBefore: D3D12_BARRIER_SYNC_RENDER_TARGET,
                SyncAfter: D3D12_BARRIER_SYNC_ALL,
                AccessBefore: D3D12_BARRIER_ACCESS_RENDER_TARGET,
                AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
                LayoutBefore: D3D12_BARRIER_LAYOUT_RENDER_TARGET,
                LayoutAfter: D3D12_BARRIER_LAYOUT_COMMON,
                pResource: unsafe { std::mem::transmute_copy(&resource) },
                Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
                Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
            };
            let g1 = [D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_TEXTURE, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: &to_rt } }];
            let g2 = [D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_TEXTURE, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: &to_common } }];
            unsafe {
                l.Barrier(&g1);
                l.WriteBufferImmediate(1, &D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: work.GetGPUVirtualAddress(), Value: 43 }, None);
                l.Barrier(&g2);
            }
            dt.forget();
        });
        let said = gpu.complaints();
        assert!(said.is_empty(), "Async Compute cross-queue D3D12 debug complaints: {}", said.join(" | "));
    }

    #[test]
    fn wave16_state_written_to_home_elides_redundant_global_shading_wait_and_preserves_cancellation() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let tex = texture(&textures, 2, 1, 10, TARGET | UNORDERED);
        let work = crate::render::testgpu::committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 256, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let whole = Range::whole(&tex);
        let mip0 = Range { mips: [0, 1], slices: [0, 1], planes: [0, 1] };
        let mut t = Tracker::new(false);
        t.enter();
        t.memory.clear();
        // Home -> Home does NOT exit Written.
        assert!(!t.state(&tex, whole, false, true));
        // Home -> Written does NOT exit Written.
        assert!(!t.state(&tex, whole, true, true));
        // Written -> Written (UAV-to-UAV) does NOT exit Written (caller keeps memory_shading!).
        assert!(!t.state(&tex, whole, true, true));
        // Written -> Home with `now = false` (target transition) does NOT exit immediately.
        assert!(!t.state(&tex, whole, false, false));
        // Restore want=Written, emit Written barrier so `now` is settled, then exit Written -> Home with `now = true`.
        assert!(!t.state(&tex, whole, true, true));
        gpu.run(|l| {
            // (A list of barriers alone is something the debug layer remarks on.)
            // SAFETY: live test buffer outliving the run.
            unsafe { l.WriteBufferImmediate(1, &D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: work.GetGPUVirtualAddress(), Value: 1 }, None) };
            t.emit(l);
            assert!(t.state(&tex, mip0, false, true), "mip0 transitioned Written -> Home with explicit texture barrier");
            assert!(t.memory.is_none(), "no redundant global barrier needed on direct Written -> Home");
            // Re-entering Written before emit cancels pending Written->Home and MUST trigger full memory barrier!
            assert!(!t.state(&tex, mip0, true, true));
            assert!(!t.memory.is_none(), "cancelled Written->Home->Written must retain full memory sync");
            t.emit(l);
            t.leave();
            t.emit(l);
        });
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    #[test]
    fn wave18_narrow_home_barrier_and_no_target_leave_pass_d3d12_debug_on_direct_and_compute() {
        use windows::core::Interface;
        assert!(narrow_home_barrier_for(None));
        assert!(narrow_home_barrier_for(Some("1")));
        assert!(!narrow_home_barrier_for(Some("0")));
        assert!(!narrow_home_barrier_for(Some("false")));
        assert!(!narrow_home_barrier_for(Some("off")));

        // Narrow `Layout::Home` avoids SYNC_ALL / ACCESS_COMMON while `Layout::Common` stays full-sync.
        assert_eq!(
            Layout::Home.uses(true),
            (
                D3D12_BARRIER_SYNC(D3D12_BARRIER_SYNC_ALL_SHADING.0 | D3D12_BARRIER_SYNC_COPY.0),
                D3D12_BARRIER_ACCESS(
                    D3D12_BARRIER_ACCESS_SHADER_RESOURCE.0 | D3D12_BARRIER_ACCESS_COPY_SOURCE.0 | D3D12_BARRIER_ACCESS_COPY_DEST.0,
                ),
            )
        );
        assert_eq!(Layout::Home.uses(false), (D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON));
        assert_eq!(Layout::Common.uses(true), (D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON));

        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let tex = texture(&textures, 1, 1, 28, TARGET | UNORDERED);
        let work = crate::render::testgpu::committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 256, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);

        // 1. Direct compute-only list (`!had_target`): `leave()` emits narrow `LEAVE_NO_TARGET` (not FULL) and keeps `left_flushed`.
        let mut dt = Tracker::new(false);
        dt.enter();
        assert!(!dt.had_target());
        gpu.run(|l| {
            dt.state(&tex, Range::whole(&tex), true, true);
            dt.emit(l);
            // SAFETY: live test buffer.
            unsafe { l.WriteBufferImmediate(1, &D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: work.GetGPUVirtualAddress(), Value: 11 }, None) };
            dt.memory_compute_uav();
            dt.emit(l);
            dt.leave();
            assert!(!dt.memory.is_full(), "compute-only list leave() must NOT emit GlobalWait::FULL");
            assert!(dt.left_flushed, "Direct leave() must keep left_flushed so next Direct enter() elides flush");
            dt.emit(l);
        });
        // 2. Direct raster list (`bind()` sets `had_target`): `leave()` emits `FULL` and `enter()` elided its redundant flush!
        dt.enter();
        assert_eq!(dt.counts.enter_elided, 1);
        gpu.run(|l| {
            dt.bind(&[Bound { tex: tex.clone(), range: Range::whole(&tex), layout: Layout::Target }]);
            assert!(dt.had_target());
            dt.emit(l);
            // SAFETY: live test buffer.
            unsafe { l.WriteBufferImmediate(1, &D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: work.GetGPUVirtualAddress(), Value: 12 }, None) };
            dt.leave();
            assert!(dt.memory.is_full(), "raster list with bound target must keep GlobalWait::FULL on leave()");
            assert!(!dt.had_target());
            dt.emit(l);
        });

        // 3. Real Compute queue executes narrow `Layout::Home` + `COMPUTE_UAV` + `LEAVE_NO_TARGET` cleanly under D3D12 debug!
        // Bridge `tex` from Direct-queue home (`DIRECT_QUEUE_COMMON`) to cross-queue `COMMON` before `COMPUTE` queue access.
        let standalone_bridge = |res: &ID3D12Resource, from: D3D12_BARRIER_LAYOUT, to: D3D12_BARRIER_LAYOUT| D3D12_TEXTURE_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC_NONE,
            SyncAfter: D3D12_BARRIER_SYNC_NONE,
            AccessBefore: D3D12_BARRIER_ACCESS_NO_ACCESS,
            AccessAfter: D3D12_BARRIER_ACCESS_NO_ACCESS,
            LayoutBefore: from,
            LayoutAfter: to,
            // SAFETY: borrowed COM pointer valid for the `Barrier` call.
            pResource: unsafe { std::mem::transmute_copy(res) },
            Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
            Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
        };
        if direct_home() {
            gpu.run(|l| {
                let b = [standalone_bridge(&tex.resource, home_layout(), D3D12_BARRIER_LAYOUT_COMMON)];
                let group = D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_TEXTURE, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: b.as_ptr() } };
                // SAFETY: live texture transitioning from Direct-queue home to cross-queue COMMON on Direct queue.
                unsafe { l.Barrier(&[group]) };
            });
        }
        let cdesc = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_COMPUTE, ..Default::default() };
        // SAFETY: plain D3D12 compute queue / list setup.
        unsafe {
            let cq: ID3D12CommandQueue = gpu.device.CreateCommandQueue(&cdesc).expect("compute queue");
            let ca: ID3D12CommandAllocator = gpu.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE).expect("compute alloc");
            let cl: ID3D12GraphicsCommandList7 = gpu.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COMPUTE, &ca, None).expect("compute list");
            let mut ct = Tracker::new(true);
            ct.enter();
            ct.state(&tex, Range::whole(&tex), true, true);
            ct.emit(&cl);
            cl.WriteBufferImmediate(1, &D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: work.GetGPUVirtualAddress(), Value: 13 }, None);
            ct.memory_compute_uav();
            ct.emit(&cl);
            ct.leave();
            assert!(!ct.memory.is_full(), "compute-queue leave() must use narrow LEAVE_NO_TARGET");
            ct.emit(&cl);
            cl.Close().expect("close compute list");
            let fence: ID3D12Fence = gpu.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("fence");
            let raw: ID3D12CommandList = cl.cast().unwrap();
            cq.ExecuteCommandLists(&[Some(raw)]);
            cq.Signal(&fence, 1).expect("signal");
            fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).expect("wait");
        }
        if direct_home() {
            gpu.run(|l| {
                let b = [standalone_bridge(&tex.resource, D3D12_BARRIER_LAYOUT_COMMON, home_layout())];
                let group = D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_TEXTURE, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: b.as_ptr() } };
                // SAFETY: live texture returning to Direct-queue home after compute queue completion.
                unsafe { l.Barrier(&[group]) };
            });
        }
        let said = gpu.complaints();
        assert!(said.is_empty(), "wave18 narrow barriers D3D12 complaints: {}", said.join(" | "));
    }

    #[test]
    fn targets_rest_near_when_title_async_compute_is_off_and_respect_switches() {
        assert!(rest_near_for(false, true, None));
        assert!(rest_near_for(false, true, Some("1")));
        assert!(rest_near_for(false, true, Some(" on ")));
        assert!(!rest_near_for(false, true, Some("0")));
        assert!(!rest_near_for(false, true, Some("off")));
        assert!(!rest_near_for(false, false, None));
        assert!(rest_near_for(false, false, Some("1")));
        assert!(!rest_near_for(false, false, Some("0")));
        // Never rest in DIRECT_QUEUE_COMMON when title COMPUTE queues are active.
        assert!(!rest_near_for(true, true, None));
        assert!(!rest_near_for(true, true, Some("1")));
    }

    #[test]
    fn wave27_1_opt_in_near_keeps_pure_uavs_and_depth_twins_in_common_live_gpu() {
        use windows::core::Interface;
        use windows::Win32::Graphics::Direct3D12::ID3D12Device10;
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT, DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC,
        };

        let Some(gpu) = Gpu::get() else { return };
        let _ = gpu.complaints();
        let dev10: ID3D12Device10 = gpu.device.cast().expect("ID3D12Device10");
        let props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mk_res = |fmt, flags, layout, casts: &[DXGI_FORMAT]| -> ID3D12Resource {
            let desc = D3D12_RESOURCE_DESC1 {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 16,
                Height: 16,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: fmt,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: flags,
                ..Default::default()
            };
            let mut out: Option<ID3D12Resource> = None;
            unsafe {
                dev10
                    .CreateCommittedResource3(
                        &props,
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        layout,
                        None,
                        None,
                        if casts.is_empty() { None } else { Some(casts) },
                        &mut out,
                    )
                    .expect("test resource");
            }
            out.unwrap()
        };

        // 1. `TARGET | UNORDERED` main resource in `DIRECT_QUEUE_COMMON`.
        let rt_res = mk_res(
            DXGI_FORMAT_R8G8B8A8_UNORM,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COMMON,
            &[],
        );
        let rt = Arc::new(Tex {
            resource: rt_res,
            id: 9701,
            title: super::super::textures::Shape { dimension: 3, width: 16, height: 16, depth: 1, mips: 1, format: 28, samples: 1, flags: TARGET | UNORDERED },
            format: 28,
            casts: Vec::new(),
            dcc_narrowed: false,
            flags: TARGET | UNORDERED,
            planes: 1,
            twins: [None, None],
            bytes: 1024,
            in_place: None,
            laid: 0,
        });

        // 2. Pure `UNORDERED` resource in `COMMON` (`target_or_depth == false`).
        let uav_res = mk_res(DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_BARRIER_LAYOUT_COMMON, &[]);
        let pure_uav = Arc::new(Tex {
            resource: uav_res,
            id: 9702,
            title: super::super::textures::Shape { dimension: 3, width: 16, height: 16, depth: 1, mips: 1, format: 28, samples: 1, flags: UNORDERED },
            format: 28,
            casts: Vec::new(),
            dcc_narrowed: false,
            flags: UNORDERED,
            planes: 1,
            twins: [None, None],
            bytes: 1024,
            in_place: None,
            laid: 0,
        });

        // 3. `DEPTH | UNORDERED` resource: main depth in `DIRECT_QUEUE_COMMON`, shader-writable `twins[0]` in `COMMON`!
        let ds_casts = [windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_R32_FLOAT];
        let ds_res = mk_res(DXGI_FORMAT_R32_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COMMON, &ds_casts);
        let twin_res = mk_res(DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_BARRIER_LAYOUT_COMMON, &[]);
        let ds = Arc::new(Tex {
            resource: ds_res,
            id: 9703,
            title: super::super::textures::Shape { dimension: 3, width: 16, height: 16, depth: 1, mips: 1, format: 39, samples: 1, flags: DEPTH | UNORDERED },
            format: 39,
            casts: vec![40, 41],
            dcc_narrowed: false,
            flags: DEPTH | UNORDERED,
            planes: 1,
            twins: [Some(twin_res), None],
            bytes: 2048,
            in_place: None,
            laid: 0,
        });

        let work = crate::render::testgpu::committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 256, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let mut t = Tracker { force_direct_home: true, ..Tracker::new(false) };
        t.enter();
        gpu.run(|l| {
            let step = |l: &ID3D12GraphicsCommandList7, v: u32| unsafe {
                l.WriteBufferImmediate(1, &D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: work.GetGPUVirtualAddress(), Value: v }, None);
            };
            t.bind(&[
                Bound { tex: rt.clone(), range: Range::whole(&rt), layout: Layout::Target },
                Bound { tex: ds.clone(), range: Range::whole(&ds), layout: Layout::Depth },
            ]);
            t.state(&pure_uav, Range::whole(&pure_uav), true, true);
            t.emit(l);
            step(l, 1);

            // Unbind targets & hand depth over to `twins[0]` (`COMMON -> UNORDERED_ACCESS`), while `pure_uav` returns to `COMMON`.
            t.unbind();
            t.state(&pure_uav, Range::whole(&pure_uav), false, true);
            t.state(&ds, Range::whole(&ds), true, true);
            t.emit(l);
            step(l, 2);

            // `aside_timed` (`visit_common` / `after_visit_common`) across all three mixed-home textures!
            t.visit_common(&rt);
            t.visit_common(&pure_uav);
            t.visit_common(&ds);
            t.emit(l);
            step(l, 3);
            t.after_visit_common(&ds);
            t.after_visit_common(&pure_uav);
            t.after_visit_common(&rt);
            t.emit(l);
            step(l, 4);

            t.leave();
            t.emit(l);
        });
        let said = gpu.complaints();
        assert!(said.is_empty(), "D3D12 debug complaints in mixed DIRECT_QUEUE_COMMON + COMMON tracker test: {}", said.join(" | "));
    }
}
