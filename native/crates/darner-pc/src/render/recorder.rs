//! What a context of the engine draws and dispatches, recorded into lists of ours (`docs/PC_RENDER.md`, "The recorder").
//!
//! One recorder for each context of the engine, used by the thread that has the context. At a draw it reads the state passes stored in the
//! context ([`super::engine`]), compares it with what its list has, and sets what differs. The engine's bits say only which of its tables
//! changed; everything else is read again each time, so nothing can be forgotten because a bit was missed.
//!
//! **Lists.** A list of ours is one of the things a list of the engine's has its queue do (its *token*: the engine goes on taking, closing and
//! publishing those; [`super::submit`]). Before the engine puts a wait or a write into its list, ours is ended ([`Recorder::end`]): what is
//! drawn then comes behind it, in the next one.
//!
//! **Tables.** A program's word for a table says where the words of its entries lie ([`super::views`]). A ready table of the engine's is a
//! run of persistent records, whose words are always there. One the engine would put together for the draw becomes a run of words of ours:
//! the slot of each persistent view, the short address of constants and raw bytes in the engine's arena, and a slot of the ring for the few
//! other views made for one draw.
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use super::bisect;
use super::ends::Ends;
use super::engine::{self, Engine, Pipe, Roots, at, block};
use super::fast::{Map, Rows, Sum};
use super::kept::Kept;
use super::clock;
use super::crash;
use super::layouts::{self, Bound, Layout, Range, Tracker, Writes};
use super::listing;
use super::local_shadow;
use super::mesh_multidraw::{BatchKey, ConstBlock, DirectDraw, MAX_CONST_BLOCKS, MeshBatcher, MultidrawPool, indirect_min_stride};
use super::overlap::{self, By, Touch};
use super::parts::{self, Parts};
use super::pipelines::{Made, Rectangles};
use super::plan::{Plan, Run, Source, StagePlan, WordsAt};
use super::programs::{Program, Programs, Recent};
use super::rays::Rays;
use super::rr;
use super::records::{Says, Words};
use super::resources::{self, Name, What};
use super::slow;
use super::space::{Space, Wants};
use super::targets::Targets;
use super::textures::{self, Shape, Tex, Textures, as_desc};
use super::waits;
use super::work;
use super::decode::BufferView;
use super::views::{BLOCK, Blocks, Mapped, NULL, RECORD_BATCH, RawView, SYSTEM, TITLE, Views, WORDS, short_word};
use crate::d3d::err;
use crate::title::get;

/// A piece of the tables' buffer a recorder writes words and constants to.
const PIECE: u64 = 64 << 10;
/// Zeros that stand for constants and raw bytes nobody bound.
const NOTHING: u64 = 1 << 20;
/// No slot, no place, no value.
const NONE: u32 = u32::MAX;
/// Bytes that are written down of what a program that is looked at reads.
const LOOKED: u64 = 4096;
/// Entries of a table whose layout does not say how many it has.
const UNSAID: u32 = 64;

/// A list of ours that is being recorded.
pub(crate) struct Open {
    pub(crate) list: ID3D12GraphicsCommandList7,
    /// Whatever the lists' keeper wants to know it by.
    pub(crate) number: usize,
    /// Its number in a frame that is written down ([`listing`]).
    pub(crate) name: u64,
    /// The kinds of its work, while the card's time is taken ([`clock`]).
    pub(crate) marks: Vec<u64>,
    /// What its markers stand for, while the runtime keeps its commands ([`crash`]).
    pub(crate) crumbs: Vec<String>,
    /// Something in it sends rays through a structure or builds one.
    pub(crate) traces: bool,
    /// What it reads and writes, when the end of a frame runs beside the next one ([`overlap`]).
    pub(crate) touch: Option<Box<Touch>>,
}

/// What the engine says of textures' states and of memory.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Said {
    /// It wants a texture in a state for the first time in its segment (`written`: shaders write it).
    First { object: usize, range: [u16; 3], written: bool },
    /// A barrier: `[SyncBefore, SyncAfter, AccessBefore, AccessAfter]`, the layouts before and after, the texture, the part.
    Texture { scopes: [u32; 4], layouts: [u32; 2], object: usize, sub: [u32; 6] },
    /// Exact decoded global or buffer Enhanced Barrier sync + access scopes ([`waits::Wait`]).
    Wait(waits::Wait),
    /// Buffers, or all memory: what was written must be seen (coarse fallback when `DARNER_EXACT_WAITS=0`).
    Memory,
}

/// What the engine says outside a draw or dispatch of ours, from inside functions of its own that a recorder calls or that call one: it is
/// written down here, and the recorder reads it before the next thing it records.
#[derive(Default)]
pub(crate) struct Inbox(Mutex<Vec<Said>>, AtomicBool);

impl Inbox {
    pub(crate) fn put(&self, said: impl IntoIterator<Item = Said>) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).extend(said);
        self.1.store(true, Release);
    }
    fn take(&self, said: &mut Vec<Said>) {
        // Avoid unconditional `LOCK XCHG` (`10,514`/frame) when the inbox is empty: on x86-64 `load(Acquire)` is a plain `mov`.
        if self.1.load(Acquire) && self.1.swap(false, Acquire) {
            said.append(&mut self.0.lock().unwrap_or_else(|e| e.into_inner()));
        }
    }
}

/// The barriers that wait in the engine's block at `b`: they are taken out of it and come behind what is in `said`.
///
/// # Safety
/// `b` is a block of a context of the engine's, on the thread that records into it.
pub(crate) unsafe fn waiting(b: usize, said: &mut Vec<Said>) {
    // SAFETY: the caller's; groups and records as the engine wrote them ([`block`]).
    unsafe {
        let groups = get::<u32>(b + block::GROUP_COUNT);
        if groups == 0 {
            return;
        }
        let exact = waits::exact_waits() && bisect::exact_waits();
        for g in 0..groups as usize {
            let group = b + block::GROUPS + 16 * g;
            let (kind, count, records) = (get::<u32>(group), get::<u32>(group + 4), get::<usize>(group + 8));
            if kind == 1 {
                said.extend((0..count as usize).map(|i| {
                    let record = records + 64 * i;
                    Said::Texture { scopes: get(record), layouts: get(record + 16), object: get(record + 24), sub: get(record + 32) }
                }));
                continue;
            }
            if exact && records != 0 && (kind == 0 || kind == 2) {
                // `kind == 0`: `D3D12_GLOBAL_BARRIER` (16 B); `kind == 2`: `D3D12_BUFFER_BARRIER` (40 B).
                // Both start with `[SyncBefore, SyncAfter, AccessBefore, AccessAfter]` (`[u32; 4]`).
                let stride = if kind == 0 { 16 } else { 40 };
                for i in 0..count as usize {
                    if let Some(w) = waits::Wait::from_engine(get::<[u32; 4]>(records + stride * i), false) {
                        said.push(Said::Wait(w));
                    }
                }
                continue;
            }
            said.push(Said::Memory);
        }
        ((b + block::GROUP_COUNT) as *mut [u64; 2]).write([0; 2]);
        ((b + block::GROUP_ROOM) as *mut u64).write(0);
    }
}

/// Who keeps our lists and runs them in the engine's order ([`super::submit`]).
pub(crate) trait Lists: Send + Sync {
    /// `compute`: for the context of a compute queue.
    fn open(&self, compute: bool) -> Result<Open, String>;
    /// The list is closed and runs in front of the engine's list `token`.
    fn send(&self, open: Open, token: usize);
    /// Closed, runs on its own end-of-frame queue (`ALONE` compute or `LAST` high-priority Direct) where the engine's list `token` stands:
    /// from here on the rest of this frame runs beside the next one ([`overlap`]).
    fn send_alone(&self, open: Open, _token: usize) {
        self.waste(open);
    }
    /// Nothing in it is worth running.
    fn waste(&self, open: Open);
    /// Runs `f` when there is no list that was begun and that the card is not through with; none is begun meanwhile. An error: it did not come to
    /// that soon; so many were not sent yet, and so many the card had.
    fn still(&self, f: &mut dyn FnMut()) -> Result<(), [usize; 2]>;
    /// Whether the card is through with every list that was begun before `when`, and none of those is still being recorded.
    fn through(&self, when: Instant) -> bool;
    /// Dedicated hardware COPY queue readback offload owned by this submission engine, if any.
    fn copy_offload(&self) -> Option<&Arc<super::submit::CopyOffload>> {
        None
    }
    /// Shared lock-free GPU submission & hardware-fence completion epoch watermark, if any.
    fn gpu_epoch(&self) -> Option<Arc<super::space::GpuEpoch>> {
        None
    }
}

/// Everything recorders share.
pub(crate) struct Renderer {
    pub(crate) device: ID3D12Device,
    pub(crate) engine: Engine,
    pub(crate) space: Arc<Space>,
    pub(crate) textures: Arc<Textures>,
    pub(crate) views: Arc<Views>,
    /// Pieces of the tables' buffer behind the persistent words.
    pieces: Blocks,
    pub(crate) programs: Programs,
    pub(crate) lists: Arc<dyn Lists>,
    pub(crate) ends: Ends,
    uploads: Uploads,
    queries: Queries,
    /// Indirect arguments: draws, indexed draws, dispatches, mesh draws.
    signatures: [ID3D12CommandSignature; 4],
    nothing: Mapped,
    pub(crate) kept: Kept,
    pub(crate) rays: Rays,
    parts: Parts,
    estimate: Estimate,
    pub(crate) local_shadow: Arc<local_shadow::Pool>,
    pub(crate) multidraw: MultidrawPool,
    pub(crate) counts: Counts,
    whys: Mutex<HashMap<String, u64>>,
}

/// Makes the numbers since the start ([`Counts`], for all recorders) and those a recorder has counted since it gave its own in ([`Tally`]). A line
/// of the processor's cache that several threads write costs each of them more than the work that is counted there.
macro_rules! counts {
    ($($(#[$doc:meta])* $name:ident,)*) => {
        /// Since the start.
        #[derive(Default)]
        pub(crate) struct Counts {
            $($(#[$doc])* pub(crate) $name: AtomicU64,)*
        }

        #[derive(Default)]
        pub(crate) struct Tally {
            $($name: u64,)*
        }

        impl Counts {
            fn take(&self, tally: &mut Tally) {
                let t = std::mem::take(tally);
                $(if t.$name != 0 {
                    self.$name.fetch_add(t.$name, Relaxed);
                })*
            }
        }
    };
}

counts! {
    /// Calls with barriers, the layouts they change, and of those what a list began with and what copies did.
    barriers,
    changes,
    entered,
    handed,
    elided,
    enter_elided,
    draws,
    dispatches,
    indirect,
    /// Indirect draws of far windows that waited for prior compute dispatches.
    windows,
    /// `EXPOSURE_SUMS` dispatches guarded with `Wait::SUMS` against histogram clear race.
    sums_waits,
    clears,
    /// Those of a depth or stencil through a view that only tests it: nothing is cleared.
    kept,
    copies,
    lists,
    wasted,
    /// Left out: no target or no program (those the engine has not made a pipeline for yet: it leaves them out too), a quad mask that
    /// leaves nothing.
    left_out,
    not_made,
    masked,
    /// Tables put together for a draw, their words, and ready ones that needed words of their own.
    tables,
    table_words,
    ready_copied,
    /// Tables the engine has made itself, bound anew.
    ready,
    runs,
    /// Those that lie in a row already, and those another draw of the frame had copied.
    runs_in_place,
    runs_again,
    /// Entries of ready tables the engine has written.
    ready_written,
    /// Constants copied for a list, and their bytes.
    beside,
    beside_bytes,
    /// Frame-local read-only transient buffer SRV ring slots reused across draws.
    views_reused,
    /// Frame-local bounded (`anywhere`) CBV ring slots reused across draws (34% of retail pipelines).
    cbv_views_reused,
    /// Redundant `OMSetRenderTargets` calls elided when resolved handles did not change.
    rt_binds_elided,
    /// Redundant `vertex_buffers()` `Space` lookups elided when raw context words did not change.
    vb_lookups_elided,
    /// Wave 10: redundant `index_buffer()` `Space` lookups elided via raw-key fast path.
    ib_lookups_elided,
    /// Wave 10: unused `OMSetBlendFactor` / `OMSetDepthBounds` / `OMSetStencilRef` calls elided per PSO usage flags.
    state_elided,
    /// Wave 10: `SetGraphicsRootSignature` / `SetComputeRootSignature` switches observed across command lists.
    rs_switches,
    /// Wave 19A: `SetGraphicsRootSignature` / `SetComputeRootSignature` calls elided via canonical RS reuse.
    rs_elided,
    /// Wave 13: AMD far-structure V-buffer gather pre+post full barriers emitted (`3592426e3e9142d8`, `b58eb3ca6ee46427`).
    gather_barriers,
    /// Wave 13: consecutive `Work::Groups` mesh draws merged into `ExecuteIndirect` multidraw batches.
    mesh_batched_draws,
    /// Wave 13: `ExecuteIndirect` mesh multidraw batches emitted.
    mesh_batches,
    /// Wave 32: multidraw batch miss counters (direct key/const split, indirect stride/key split, early state/barrier flush).
    mesh_md_direct_splits,
    mesh_md_indirect_splits,
    mesh_md_state_flushes,
    /// Wave 21B: graphics passes bound with native PC read-only depth/stencil DSV (`Layout::DepthRead`, zero-copy simultaneous SRV+DSV).
    ro_depth_hits,
    /// Wave 21B: graphics passes requiring writable depth/stencil DSV (or `DARNER_READONLY_DEPTH=0`).
    ro_depth_fallbacks,
}

impl Renderer {
    #[expect(clippy::too_many_arguments, reason = "the parts it is made of")]
    pub(crate) fn new(
        device: &ID3D12Device,
        engine: Engine,
        space: Arc<Space>,
        textures: Arc<Textures>,
        views: Arc<Views>,
        programs: Programs,
        lists: Arc<dyn Lists>,
    ) -> Result<Renderer, String> {
        let signature = |kind, stride| {
            let argument = D3D12_INDIRECT_ARGUMENT_DESC { Type: kind, ..Default::default() };
            let desc = D3D12_COMMAND_SIGNATURE_DESC { ByteStride: stride, NumArgumentDescs: 1, pArgumentDescs: &argument, NodeMask: 0 };
            let mut s: Option<ID3D12CommandSignature> = None;
            // SAFETY: the description lives for the call.
            unsafe { device.CreateCommandSignature(&desc, None, &mut s) }.map_err(err("an indirect signature"))?;
            s.ok_or_else(|| "no indirect signature".to_owned())
        };
        let of = Arc::downgrade(&views);
        textures.on_birth(Box::new(move |object| {
            if let Some(views) = of.upgrade() {
                views.born(object);
            }
        }));
        let of = Arc::downgrade(&space);
        textures.on_leaving(Box::new(move |address, len| {
            if let Some(space) = of.upgrade() {
                space.no_longer(address, len);
            }
        }));
        let (of, all) = (Arc::downgrade(&views), lists.clone());
        textures.on_want_of_room(Box::new(move |these| {
            all.still(&mut || {
                if let Some(views) = of.upgrade() {
                    views.let_go_of(these);
                }
            })
        }));
        let rays = Rays::new(device, space.mapper())?;
        if let Some(ep) = lists.gpu_epoch() {
            space.attach_gpu_epoch(ep.clone());
            rays.attach_gpu_epoch(ep);
        }
        panes::install(device);
        Ok(Renderer {
            signatures: [
                signature(D3D12_INDIRECT_ARGUMENT_TYPE_DRAW, 16)?,
                signature(D3D12_INDIRECT_ARGUMENT_TYPE_DRAW_INDEXED, 20)?,
                signature(D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH, 12)?,
                signature(D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH, 12)?,
            ],
            pieces: Blocks::new((views.tables.bytes - WORDS) / PIECE),
            nothing: Mapped::named(device, NOTHING, "recorder nothing")?,
            kept: Kept::new(space.clone()),
            rays,
            parts: Parts::new(device)?,
            estimate: Estimate::default(),
            local_shadow: local_shadow::Pool::new(),
            multidraw: MultidrawPool::new(device),
            uploads: Uploads::new(device),
            queries: Queries::default(),
            device: device.clone(),
            engine,
            space,
            textures,
            views,
            programs,
            lists,
            ends: Ends::default(),
            counts: Counts::default(),
            whys: Mutex::default(),
        })
    }

    /// The texture of an object, if something was done with it so far or is now (`written`: shaders are to write it).
    pub(crate) fn texture(&self, object: usize, written: bool) -> Option<Arc<Tex>> {
        let there = self.textures.get(object);
        if there.is_some() || !written {
            return there;
        }
        match resources::what(object) {
            Some(What::Texture { desc, .. }) if Shape::of(&desc).drawn() => self.textures.of(object, &desc),
            _ => None,
        }
    }

    /// The texture of the API object `object` is one the card writes: what is in it is in ours, and not in the title's memory.
    pub(crate) fn draws(&self, object: usize) -> bool {
        let drawn = || matches!(resources::what(object), Some(What::Texture { desc, .. }) if Shape::of(&desc).drawn());
        match self.textures.get(object) {
            Some(t) => !t.depth() && t.title.samples == 1,
            None => drawn(),
        }
    }

    /// Counts why something was not drawn, or not as the engine wants it.
    pub(crate) fn why(&self, why: &str) {
        let mut n = self.whys.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = n.get_mut(why) {
            *c += 1;
        } else if n.len() < 200 {
            tracing::warn!(why, "PC renderer: something is not drawn as the engine wants it (counted from here on)");
            n.insert(why.to_owned(), 1);
        }
    }

    /// The same, and says the first few whole.
    pub(crate) fn why_of(&self, why: &str, what: impl FnOnce() -> String) {
        let first = self.whys.lock().unwrap_or_else(|e| e.into_inner()).get(why).is_none_or(|n| *n < 6);
        if first {
            tracing::info!(what = what(), why, "PC renderer: for example");
        }
        self.why(why);
    }

    /// The bytes at a title address as the card has them now, for people: 16 a line, as words and as numbers.
    fn bytes_at(&self, address: u64, len: u64) -> String {
        let len = len.min(LOOKED) & !3;
        let mut words = vec![0u32; (len / 4) as usize];
        // SAFETY: the room is that large. (Somebody may write the bytes meanwhile: they are for people to look at.)
        if !unsafe { self.space.read(address, words.as_mut_ptr().cast(), len) } {
            return "  no memory\n".into();
        }
        let mut text = String::new();
        for (i, row) in words.chunks(4).enumerate() {
            let hex: Vec<String> = row.iter().map(|w| format!("{w:08x}")).collect();
            let numbers: Vec<String> = row.iter().map(|&w| format!("{:.6e}", f32::from_bits(w))).collect();
            text.push_str(&format!("  {:4x}: {} | {}\n", 16 * i, hex.join(" "), numbers.join(" ")));
        }
        text
    }

    /// What a view's record says, for people.
    ///
    /// # Safety
    /// A record of the engine's, or 0.
    pub(crate) unsafe fn of_record(&self, record: u64) -> String {
        if record == 0 {
            return "-".into();
        }
        let of = |resource: Name| match resource.what() {
            Some(What::Buffer { address, bytes }) => format!("buffer {:#x}+{bytes:#x}", self.space.title_address(address)),
            Some(What::Texture { desc, .. }) => match self.textures.get(resource.object) {
                Some(t) => format!("tex{}", t.id),
                None => format!("file({}x{} format {})", desc[4], desc[6], desc[8]),
            },
            None => format!("nobody's {:#x}", resource.object),
        };
        // SAFETY: the caller's.
        unsafe {
            match self.views.read(record) {
                Some(Says::Constant { address, size }) => format!("{:#x}+{size:#x}", self.space.title_address(address)),
                Some(Says::Shader { resource, desc } | Says::Unordered { resource, desc }) => {
                    let words = desc.filter(|d| d[1] == 1 || self.textures.get(resource.object).is_none());
                    of(resource) + &words.map_or(String::new(), |d| format!("{d:x?}").replace(", ", ","))
                }
                Some(Says::Placed { resource, desc, .. }) => {
                    let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                    let ours = || {
                        let object = self.textures.target_at(address).or_else(|| self.textures.copied_at(address))?;
                        self.textures.get(object).map(|t| format!("tex{}", t.id))
                    };
                    match ours().filter(|_| resource[0] != D3D12_RESOURCE_DIMENSION_BUFFER.0 as u32) {
                        Some(tex) => format!("{tex}@{address:#x}[{:x},{:x}]", desc[0], desc[1]),
                        None => format!("placed({}x{},f{},{address:#x})", resource[4], resource[6], desc[0]),
                    }
                }
                None => format!("nothing{:x?}", get::<[u32; 8]>(record as usize)).replace(", ", ","),
            }
        }
    }

    /// The engine ended a frame. What is given back by the number of frames goes on if it counts ([`super::ends`]).
    pub(crate) fn frame(&self) {
        super::card::look();
        rr::frame();
        if !self.ends.frame(Instant::now(), |when| self.lists.through(when)) {
            return;
        }
        self.pieces.frame();
        self.kept.frame();
        self.uploads.frame();
        self.queries.frame();
        self.multidraw.frame();
        self.space.frame();
        self.local_shadow.frame(self.space.frames());
        super::char_graph::note_frame(self.space.frames());
        self.textures.frame();
        self.views.frame();
        self.rays.frame();
        super::capture::note_telemetry(
            self.counts.draws.load(Relaxed),
            self.counts.dispatches.load(Relaxed),
            self.views.blocks.most.load(Relaxed),
            self.views.table_blocks.as_ref().map_or(0, |b| b.most.load(Relaxed)),
            super::generate::wanted().is_ok_and(|n| n > 0),
        );
    }

    pub(crate) fn line(&self) -> String {
        let c = &self.counts;
        let n = |v: &AtomicU64| v.load(Relaxed);
        let mut whys: Vec<(String, u64)> = self.whys.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(k, v)| (k.clone(), *v)).collect();
        whys.sort_by_key(|(_, c)| std::cmp::Reverse(*c));
        whys.truncate(16);
        format!(
            "recorded: {} draws, {} dispatches ({} of both with arguments of the card's, {} of far windows after a wait), {} clears ({} of a depth that is only tested: kept), {} copies in {} lists ({} with nothing in them); left out {} ({} of them because the engine has no pipeline for them yet) and {} by \
             their quad mask; {} tables of {} words, {} ready ones ({} copied); {} runs of views copied, {} in place, {} copied before in the frame; {} entries of ready tables written; {} constants copied for a list ({} KiB); pieces: at most {} a frame, {} too \
             many; {whys:?}",
            n(&c.draws),
            n(&c.dispatches),
            n(&c.indirect),
            n(&c.windows),
            n(&c.clears),
            n(&c.kept),
            n(&c.copies),
            n(&c.lists),
            n(&c.wasted),
            n(&c.left_out),
            n(&c.not_made),
            n(&c.masked),
            n(&c.tables),
            n(&c.table_words),
            n(&c.ready),
            n(&c.ready_copied),
            n(&c.runs),
            n(&c.runs_in_place),
            n(&c.runs_again),
            n(&c.ready_written),
            n(&c.beside),
            n(&c.beside_bytes) >> 10,
            n(&self.pieces.most),
            n(&self.pieces.over),
        ) + &format!(
            "; {} barriers with {} changes of layouts ({} at the beginning of a list, {} enter flushes elided, {} by a copy, {} depth-twin planes elided, {} ro-depth DSVs, {} writable-depth fallbacks, {} exposure-sum waits, {} far-gather barriers, {} local-shadow clears diverted); {} transient buffer SRVs + {} bounded CBVs reused ({} RT binds, {} VB, {} IB, {} fixed-state elided; {} RS switches, {} RS elided; {} mesh draws in {} multidraw batches [splits d:{} i:{} state:{}]); {}",
            n(&c.barriers),
            n(&c.changes),
            n(&c.entered),
            n(&c.enter_elided),
            n(&c.handed),
            n(&c.elided),
            n(&c.ro_depth_hits),
            n(&c.ro_depth_fallbacks),
            n(&c.sums_waits),
            n(&c.gather_barriers),
            self.local_shadow.diverted(),
            n(&c.views_reused),
            n(&c.cbv_views_reused),
            n(&c.rt_binds_elided),
            n(&c.vb_lookups_elided),
            n(&c.ib_lookups_elided),
            n(&c.state_elided),
            n(&c.rs_switches),
            n(&c.rs_elided),
            n(&c.mesh_batched_draws),
            n(&c.mesh_batches),
            n(&c.mesh_md_direct_splits),
            n(&c.mesh_md_indirect_splits),
            n(&c.mesh_md_state_flushes),
            parts::line(),
        )
    }
}

/// What a draw draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Work {
    Vertices { count: u32, instances: u32, first: u32 },
    Indices { count: u32, instances: u32, first: u32, base: i32 },
    Groups { count: u32 },
    /// Arguments the card reads at a title address: of [`Work::Vertices`], [`Work::Indices`] or [`Work::Groups`] (0, 1, 3).
    Indirect { kind: usize, address: u64 },
}

/// The pixel program that draws the lit windows of buildings far away.
const FAR_WINDOWS: u64 = 0xa09d_cf11_2c93_45a7;
/// Far-structure V-buffer gather programs requiring full pre/post barriers on AMD (`LMB bvh.rs`, GPL-3.0-or-later).
const PRIMARY_GATHER_WITH_FAR: u64 = 0x3592_426e_3e91_42d8;
const IRRADIANCE_GATHER_WITH_FAR: u64 = 0xb58e_b3ca_6ee4_6427;

#[inline]
fn is_far_gather(compute: Option<u64>) -> bool {
    matches!(compute, Some(PRIMARY_GATHER_WITH_FAR | IRRADIANCE_GATHER_WITH_FAR))
}

#[inline]
fn needs_amd_rt_isolation(compute: Option<u64>) -> bool {
    is_far_gather(compute) || compute.is_some_and(super::leaves::is_sun_shadow)
}

#[inline]
const fn is_uav_layout(layout: u32) -> bool {
    // `3`: `UNORDERED_ACCESS`, `14`: `DIRECT_QUEUE_UNORDERED_ACCESS`, `20`: `COMPUTE_QUEUE_UNORDERED_ACCESS`.
    matches!(layout, 3 | 14 | 20)
}

#[inline]
const fn is_target_layout(layout: u32) -> bool {
    // `2`: `RENDER_TARGET`, `4`: `DEPTH_STENCIL_WRITE`.
    matches!(layout, 2 | 4)
}

#[inline]
const fn is_copy_dest_layout(layout: u32) -> bool {
    // `8`: `COPY_DEST`, `17`: `DIRECT_QUEUE_COPY_DEST`, `22`: `COMPUTE_QUEUE_COPY_DEST`.
    matches!(layout, 8 | 17 | 22)
}

#[inline]
const fn is_resolve_dest_layout(layout: u32) -> bool {
    // `10`: `RESOLVE_DEST`.
    layout == 10
}

/// Far windows wait for prior dispatches by default (`DARNER_PC_WINDOW_WAIT=0` disables the barrier for diagnostics).
fn window_wait_enabled() -> bool {
    static WAITS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *WAITS.get_or_init(|| !std::env::var("DARNER_PC_WINDOW_WAIT").is_ok_and(|v| v.trim() == "0"))
}

/// Whether a draw waits for what dispatches wrote although the engine does not say so. One dispatch writes which windows far away are to be seen,
/// and how many, right before the draw whose arguments and shaders read both; the engine's own barriers do not cover that (windows stay white or
/// flash at night). Found by BUZZARDGTA, the wait by Obuk0: VODKA 0.9.0 (`larp-gpu`, #4360), GPL-3.0-or-later.
/// Programs that paint a ground/skin tile and pack it into BC1/BC3/BC5/BC7 blocks (`clancy-larp` v3.1.15 `923634fc`).
/// The engine omits barriers between repeated pack steps through shared scratch textures, causing colored squares/blocks.
const PAINTS_A_TILE: u64 = 0x7684_dd77_8f02_c82f;
const MAKES_BLOCKS: [u64; 6] = [
    0x829c_b781_768e_05c0,
    0x542c_f11d_9113_c8ad,
    0x4e29_6b18_85c3_7b29,
    0x9598_8cc1_e16f_1d89,
    0xa2fb_d6dd_5d79_1513,
    0xba2e_a928_faff_d2b0,
];

fn waits_for_blocks([compute, _, pixel]: [Option<u64>; 3], dispatch: bool) -> bool {
    if dispatch {
        compute.is_some_and(|hash| MAKES_BLOCKS.contains(&hash))
    } else {
        pixel == Some(PAINTS_A_TILE)
    }
}

fn waits_for_windows(pixel: Option<u64>, work: Work) -> bool {
    pixel == Some(FAR_WINDOWS) && matches!(work, Work::Indirect { .. })
}

/// Where a table's entry leads.
#[derive(Clone, Copy, Debug)]
struct Cell {
    /// The engine's record (0: nobody bound anything and the layout does not say what stands for it).
    record: u64,
    /// Its slot in our heap, or [`NONE`]: a view made for one draw that none was made for yet.
    slot: u32,
    /// The word with its short address, 0 where it has none (persistent records: ask their slot).
    short: u32,
    /// The card's address of its bytes (0: no bytes).
    va: u64,
    /// How many bytes of a raw buffer view (0: constants or none).
    len: u32,
    /// Whether `slot`, `short` and `va` are found out.
    known: bool,
}

const EMPTY: Cell = Cell { record: 0, slot: NULL, short: 0, va: 0, len: 0, known: true };

/// Which table words a cached entry of a table holds: the plan and stage whose special entries it was built for, the
/// title's slot and whether raw views carry their shift. (Of a table without such entries plan, stage and slot are 0.)
#[derive(Clone, Copy, PartialEq, Eq)]
struct WordsKey {
    packed: bool,
    plan: usize,
    stage: u32,
    slot: u8,
}

/// One of the engine's tables as it is bound now.
#[derive(Default)]
struct Table {
    /// What it was made from: the layout and the ready table's address.
    layout: usize,
    ready: u64,
    dirty: bool,
    /// The slot of the first record of a ready table; [`NONE`]: the cells say what is in it.
    run: u32,
    cells: Vec<Cell>,
    /// A number no other content has (0: there is no table).
    stamp: u64,
    /// Words written for it: for whose special entries, and where.
    words: Vec<(WordsKey, u64)>,
}

impl Table {
    /// There is no table here. (Its memory stays for the next one: layouts with a table and without one take turns all the time.)
    fn none(&mut self) {
        self.cells.clear();
        self.words.clear();
        *self = Table { dirty: true, run: NONE, cells: std::mem::take(&mut self.cells), words: std::mem::take(&mut self.words), ..Default::default() };
    }
}

/// What one kind of root arguments is set to in the list.
struct Set {
    signature: usize,
    system: bool,
    values: [u64; 64],
    /// Parameters of `values` that were set for this signature.
    valid: u64,
    /// The root constants: at which parameter and how many ([`NONE`]: none yet), and the words. (A stage has one block of them, and there are two at most.)
    blocks: [(u32, u32); 2],
    words: [[u32; 64]; 2],
}

impl Default for Set {
    fn default() -> Self {
        Set { signature: 0, system: false, values: [0; 64], valid: 0, blocks: [(NONE, 0); 2], words: [[0; 64]; 2] }
    }
}

impl Set {
    /// Another root signature is set: nothing of its arguments is.
    fn anew(&mut self, signature: usize) {
        (self.signature, self.system, self.valid, self.blocks) = (signature, false, 0, [(NONE, 0); 2]);
    }

    /// The constants at a parameter are to be these. Whether they are already.
    fn has(&mut self, param: u32, words: &[u32]) -> bool {
        let Some(n) = self.blocks.iter().position(|b| b.0 == param).or_else(|| self.blocks.iter().position(|b| b.0 == NONE)) else { return false };
        let kept = &mut self.words[n][..words.len()];
        if self.blocks[n] == (param, words.len() as u32) && *kept == *words {
            return true;
        }
        self.blocks[n] = (param, words.len() as u32);
        kept.copy_from_slice(words);
        false
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Constants,
    Shader,
    Unordered,
    Views,
}

/// The fixed state the list has.
#[derive(Default, PartialEq, Clone, Copy)]
struct Fixed {
    viewport: Option<[u32; 6]>,
    scissor: Option<[i32; 4]>,
    blend: Option<[u32; 4]>,
    stencil: Option<u8>,
    bounds: Option<[u32; 2]>,
    topology: Option<i32>,
    index: Option<(u64, u32, bool)>,
}

/// `DARNER_STATE_ELIDE=0`: disables Wave 10 PSO-gated fixed-state elision (`OMSetBlendFactor`, `OMSetDepthBounds`,
/// `OMSetStencilRef`, `!has_inputs` `IASetVertexBuffers`) and `IASetIndexBuffer` raw-key fast-path.
#[cfg(test)]
fn parse_state_elide(val: Option<&str>) -> bool {
    !matches!(val.map(str::trim), Some(v) if v == "0" || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("no") || v.eq_ignore_ascii_case("off"))
}

#[inline]
fn state_elide_enabled() -> bool {
    bisect::state_elide()
}

/// Whether raw-key IB/VB lookup elision may skip `reads_at` + D3D12 re-bind: requires `DARNER_STATE_ELIDE` enabled,
/// an exact raw-key match, and no active overlap touch tracking (`self.touch().is_none()`).
#[inline]
fn can_elide_raw_binding(elide: bool, matched: bool, touching: bool) -> bool {
    elide && matched && !touching
}

/// `DARNER_PC_VIEW_CACHE=0`: disables frame-local reuse of read-only transient buffer SRV ring slots (live-bisectable).
#[inline]
fn buf_view_cache_enabled() -> bool {
    bisect::view_cache()
}

/// Frame-local deduplication key for immutable read-only transient buffer SRVs (`!v.unordered`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct BufViewKey {
    address: u64,
    count: u32,
    shift: u32,
    stride: u32,
    /// `0` for `Form::Raw`, else `(format << 16) | texel` (always non-zero).
    form: u32,
}

impl BufViewKey {
    #[inline]
    fn of(v: &BufferView) -> BufViewKey {
        let form = match v.form {
            super::decode::Form::Raw => 0,
            super::decode::Form::Typed { format, texel } => (format << 16) | texel,
        };
        BufViewKey { address: v.address, count: v.count, shift: v.shift, stride: v.stride, form }
    }
}

/// Non-owning pointer to a [`Program`] kept alive in [`Recorder::program_cache`] or [`Recorder::program_fallback`].
/// Eliminates per-draw `Arc::clone` / `Arc::drop` (`LOCK XADD`) while keeping `self.program.as_ref()?.1` API-identical.
#[derive(Clone, Copy)]
struct ProgramRef(*const Program);

// SAFETY: `Program` is `Send + Sync`, and `ProgramRef` is always cleared before its owning `Arc<Program>` is removed/dropped.
unsafe impl Send for ProgramRef {}

impl std::ops::Deref for ProgramRef {
    type Target = Program;

    #[inline(always)]
    fn deref(&self) -> &Program {
        // SAFETY: `self.program` is cleared before `program_cache` / `program_fallback` drops or replaces the owning `Arc<Program>`.
        unsafe { &*self.0 }
    }
}

/// Wave 21B: per-PSO depth/stencil write requirements parsed once from `D3D12_DEPTH_STENCIL_DESC1`.
/// Enables promoting writable DSV bindings to `D3D12_DSV_FLAG_READ_ONLY_DEPTH` / `READ_ONLY_STENCIL`
/// (`Layout::DepthRead`) on read-only passes so shaders sample the live depth buffer simultaneously with zero copies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DepthAccess {
    writes_depth: bool,
    writes_stencil: bool,
}

impl DepthAccess {
    const WRITABLE: Self = Self { writes_depth: true, writes_stencil: true };

    fn of_desc(d: &D3D12_DEPTH_STENCIL_DESC1) -> Self {
        let writes_depth = d.DepthEnable.as_bool() && d.DepthWriteMask == D3D12_DEPTH_WRITE_MASK_ALL;
        let op_writes = |f: D3D12_DEPTH_STENCILOP_DESC| {
            f.StencilFailOp != D3D12_STENCIL_OP_KEEP
                || f.StencilDepthFailOp != D3D12_STENCIL_OP_KEEP
                || f.StencilPassOp != D3D12_STENCIL_OP_KEEP
        };
        let writes_stencil = d.StencilEnable.as_bool() && d.StencilWriteMask != 0 && (op_writes(d.FrontFace) || op_writes(d.BackFace));
        Self { writes_depth, writes_stencil }
    }
}

/// Dedicated small CPU DSV descriptor heap on [`Recorder`] for zero-copy read-only DSV variants (`64` slots).
const RO_DSVS: u32 = 64;

/// See the module.
pub(crate) struct Recorder {
    r: Arc<Renderer>,
    ctx: usize,
    /// The engine's block of the context's queue.
    block: usize,
    pub(super) compute_queue: bool,
    /// The engine's list `open` was begun for is closed, but its segment goes on: so does ours, which runs in front of the next one.
    loose: bool,
    open: Option<Open>,
    /// The engine's list that has ours run.
    token: usize,
    /// Our list's number and the calls written down of it ([`listing`]).
    number: u64,
    calls: u32,
    inbox: Arc<Inbox>,
    /// Room for what [`Self::barriers`] reads: empty between its calls.
    said: Vec<Said>,
    /// Something was recorded that is worth running.
    pub(super) worked: bool,
    pub(crate) tracker: Tracker,
    tally: Tally,
    /// Graphics, compute.
    sets: [Set; 2],
    tables: [[Table; 4]; 2],
    stamps: u64,
    fixed: Fixed,
    vertices: Vec<D3D12_VERTEX_BUFFER_VIEW>,
    /// Last raw `(count, objects, places, object_addrs)` resolved by [`Self::vertex_buffers`] in this open list.
    vertex_raw: Option<(usize, [usize; 16], [u64; 16], [u64; 16])>,
    /// Last raw `(object, raw_addr, count, stride)` resolved by [`Self::index_buffer`] in this open list.
    index_raw: Option<(usize, u64, u32, u32)>,
    state: usize,
    targets: Targets,
    /// The targets bound in the list are the context's (views and depth's sampled byte).
    targets_of: Option<([usize; 9], u32)>,
    /// Last D3D12 CPU descriptor handles actually passed to `OMSetRenderTargets` in this open list.
    bound_rt_handles: Option<(u32, [usize; 8], Option<usize>)>,
    bound: Vec<Bound>,
    /// The engine's pipeline record of the last draw, and the program of the API object in use.
    object: usize,
    program: Option<(usize, ProgramRef)>,
    /// Per-recorder bounded 8-way MRU pipeline cache (`object -> (words_ptr, Arc<Program>)`),
    /// validated via [`Programs::words_ptr_of`] without cliff-clearing (`recompdev/tequila` `a7bb59a`).
    program_cache: Recent,
    /// Owning slot when [`Programs::words_ptr_of`] is unavailable (unit tests without `device::described_ptr`).
    program_fallback: Option<Arc<Program>>,
    /// The runs of views copied in a frame, by the slots they were copied from: most draws with other tables show the same ones.
    copies: Rows,
    /// Frame-local read-only transient buffer SRV ring slots, cleared on frame rollover or [`Views::went`].
    buf_views: Map<BufViewKey, u32>,
    /// Frame-local bounded (`anywhere`) CBV descriptor ring slots `(va, size) -> slot` + 1-entry inline fast-path.
    cbv_views: Map<(u64, u32), u32>,
    last_cbv: (u64, u32, u32),
    /// Per-list indexed-ring CBV slot dedup `(va, size) -> slot` + 1-entry inline fast-path (`VCRR 3fc6a13` `ConstRawSrvCache`),
    /// cleared on every list `begin()` so transient ring CBVs never cross command lists.
    ring_cbv_views: Map<(u64, u32), u32>,
    last_ring_cbv: (u64, u32, u32),
    /// Frame-local indexed-ring CBV slot pointing at immutable zero-filled `r.nothing` (`256 B`), reused across draws.
    nothing_cbv_slot: u32,
    /// Last seen `(blocks.over, table_blocks.over)` wrap watermarks so intra-frame ring wrap invalidates cached ring slots.
    ring_over: (u64, u64),
    /// How often textures went from under the views so far ([`Views::let_go_of`]): copies from before that may show one.
    went: u64,
    /// The frame in which the piece and the block of the ring were taken.
    frame: u64,
    /// Constants copied for this list, by the title's address and size: their places in the tables' buffer.
    beside: Map<(u64, u32), (u64, u64)>,
    /// Queries that have begun in this list.
    asking: Vec<Asking>,
    /// Our piece of the tables' buffer and our blocks of the indexed + Tier-3 direct-table rings, and what is used of them.
    piece: (u64, u64),
    ring: (u64, u32),
    table_ring: (u64, u32),
    /// What builds of structures work in.
    bench: Option<structures::Bench>,
    /// Where cut >65,535 indirect dispatch arguments are written ([`parts`]).
    cuts: Option<parts::Room>,
    /// Group-X offset of the current dispatch part ([`Source::FirstGroupX`]).
    first_group: u32,
    /// The picture the engine lays the light under skin over right now ([`rr`]).
    pub(super) skin: Option<Arc<Tex>>,
    /// A draw's own buffer view decoded by [`Self::look_up`], for [`Self::slot_of`] to write without decoding the record again.
    last_view: Option<(u64, BufferView)>,
    /// Words gathered for a table before they are copied into the tables' buffer.
    word_scratch: Vec<u32>,
    /// Copies of textures that may be read instead of them while the end of a frame runs beside the next one ([`overlap`]), and their number.
    known: (u64, Arc<overlap::Known>),
    /// Wave 13: per-list sporadic `1024x1024 D16_UNORM` local shadow clear isolation.
    local_shadow: local_shadow::OnList,
    /// Wave 13/15/32: per-list native `ExecuteIndirect` multidraw batcher (direct draws up to 4 CBV/const blocks + strided `Work::Indirect`).
    mesh_batch: MeshBatcher,
    mesh_capturing: bool,
    mesh_consts: [ConstBlock; MAX_CONST_BLOCKS],
    mesh_consts_len: u8,
    mesh_consts_multi: bool,
    /// Wave 32: monotonic generation bumped on every actual graphics state mutation (O(1) `BatchKey` without per-draw FNV hashing).
    gfx_state_gen: u64,
    /// Last indirect argument buffer `(resource_ptr, width)` to avoid per-draw `GetDesc()` COM calls in multidraw batching.
    last_indirect_buf: (usize, u64),
    /// Last GPU clock mark kind on this open list so `mesh_multidraw` flushes cleanly at pass/PSO timestamp boundaries.
    last_clock_kind: u64,
    /// Wave 21B: dedicated read-only DSV descriptor heap + cache (`(tex_id, dsv_words) -> CPU handle`).
    ro_dsv_heap: ID3D12DescriptorHeap,
    ro_dsv_step: usize,
    ro_dsv_next: u32,
    ro_dsv_cache: Map<(u32, [u32; 6]), D3D12_CPU_DESCRIPTOR_HANDLE>,
    /// Wave 21B: ABA-safe per-recorder PSO depth/stencil write cache (`api_obj -> (words_ptr, DepthAccess)`).
    depth_access_cache: Map<usize, (usize, DepthAccess)>,
    depth_access: DepthAccess,
    bound_depth_ro: (bool, bool),
}

/// Reads a `T` of the context.
macro_rules! ctx {
    ($s:expr, $at:expr) => {
        peek($s.ctx + $at)
    };
    ($s:expr, $at:expr, $t:ty) => {
        peek::<$t>($s.ctx + $at)
    };
}

/// See [`ctx`].
#[inline(always)]
fn peek<T: Copy>(place: usize) -> T {
    // SAFETY: a place in the context, whose thread we are on (every caller's promise).
    unsafe { get(place) }
}

#[path = "transfer.rs"]
mod transfer;
use transfer::{Asking, Queries, Uploads};
#[path = "structures.rs"]
mod structures;
#[path = "panes.rs"]
mod panes;
#[path = "estimate.rs"]
pub(crate) mod estimate;
use estimate::{Estimate, Role};

impl Recorder {
    /// `compute_queue`: the context records for a compute queue.
    pub(crate) fn new(r: Arc<Renderer>, ctx: usize, compute_queue: bool, inbox: Arc<Inbox>) -> Result<Recorder, String> {
        let local_shadow = local_shadow::OnList::new(&r.local_shadow);
        // SAFETY: plain CPU-only DSV descriptor heap creation.
        let (ro_dsv_heap, ro_dsv_step) = unsafe {
            let heap: ID3D12DescriptorHeap = r
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_DSV,
                    NumDescriptors: RO_DSVS,
                    ..Default::default()
                })
                .map_err(err("a heap for read-only depth views"))?;
            let step = r.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_DSV) as usize;
            (heap, step)
        };
        Ok(Recorder {
            targets: Targets::new(&r.device)?,
            r,
            ctx,
            block: ctx + if compute_queue { engine::COMPUTE_BLOCK } else { engine::GRAPHICS_BLOCK },
            compute_queue,
            loose: false,
            open: None,
            token: 0,
            number: 0,
            calls: 0,
            inbox,
            said: Vec::new(),
            worked: false,
            tracker: Tracker::new(compute_queue),
            tally: Tally::default(),
            sets: Default::default(),
            tables: Default::default(),
            stamps: 0,
            fixed: Fixed::default(),
            vertices: Vec::new(),
            vertex_raw: None,
            index_raw: None,
            state: 0,
            targets_of: None,
            bound_rt_handles: None,
            bound: Vec::new(),
            object: 0,
            program: None,
            program_cache: Recent::new(),
            program_fallback: None,
            copies: Rows::default(),
            buf_views: Map::default(),
            cbv_views: Map::default(),
            last_cbv: (0, 0, NONE),
            ring_cbv_views: Map::default(),
            last_ring_cbv: (0, 0, NONE),
            nothing_cbv_slot: NONE,
            ring_over: (0, 0),
            went: 0,
            frame: 0,
            beside: Map::default(),
            asking: Vec::new(),
            piece: (0, PIECE),
            ring: (0, BLOCK),
            table_ring: (0, BLOCK),
            bench: None,
            cuts: None,
            first_group: 0,
            skin: None,
            last_view: None,
            word_scratch: Vec::new(),
            known: (0, Arc::default()),
            local_shadow,
            mesh_batch: MeshBatcher::default(),
            mesh_capturing: false,
            mesh_consts: [ConstBlock::default(); MAX_CONST_BLOCKS],
            mesh_consts_len: 0,
            mesh_consts_multi: false,
            gfx_state_gen: 1,
            last_indirect_buf: (0, 0),
            last_clock_kind: 0,
            ro_dsv_heap,
            ro_dsv_step,
            ro_dsv_next: 0,
            ro_dsv_cache: Map::default(),
            depth_access_cache: Map::default(),
            depth_access: DepthAccess::WRITABLE,
            bound_depth_ro: (false, false),
        })
    }

    pub(crate) fn renderer(&self) -> Arc<Renderer> {
        self.r.clone()
    }

    /// The same for the time of a call, without another count of it: all threads that record would change that count, in one line of the
    /// processor's cache, dozens of times a draw.
    #[inline(always)]
    pub(super) fn shared<'a>(&self) -> &'a Renderer {
        // SAFETY: `self.r` is there until the recorder is gone and never becomes another; nobody keeps this longer than the call it is asked in.
        unsafe { &*Arc::as_ptr(&self.r) }
    }

    /// The work recorded from here on is of this kind ([`clock`], [`crash`]).
    #[inline]
    pub(super) fn mark(&mut self, kind: u64, name: impl Fn() -> String) {
        self.crumb(&name);
        if let Some(clock) = clock::running() {
            if !clock.active() && !self.open.as_ref().is_some_and(|o| !o.marks.is_empty()) {
                return;
            }
            if self.last_clock_kind != kind {
                self.flush_mesh_batch();
                self.last_clock_kind = kind;
            }
            if let Some(open) = &mut self.open {
                clock.mark(open, kind, name);
            }
        }
    }

    /// Says of what comes next what it is, for when the card stops at it ([`crash`]).
    #[inline]
    pub(super) fn crumb(&mut self, name: impl Fn() -> String) {
        if crash::on()
            && let Some(open) = &mut self.open
        {
            crash::mark(open, name());
        }
    }

    /// Gives in what was counted here.
    pub(super) fn tell(&mut self) {
        let c = std::mem::take(&mut self.tracker.counts);
        self.tally.barriers += c.emitted;
        self.tally.changes += c.textures;
        self.tally.entered += c.entered;
        self.tally.handed += c.handed;
        self.tally.elided += c.elided;
        self.tally.enter_elided += c.enter_elided;
        self.r.counts.take(&mut self.tally);
    }

    /// Emits pending barriers, flushing any queued mesh multidraw batch first so barriers stay strictly ordered.
    #[inline]
    pub(super) fn emit_tracker(&mut self, list: &ID3D12GraphicsCommandList7) {
        if self.tracker.has_pending() {
            if !self.mesh_batch.is_empty() {
                self.tally.mesh_md_state_flushes += 1;
            }
            self.flush_mesh_batch_on(list);
        }
        self.tracker.emit_timed(list, self.open.as_mut());
    }

    /// Flushes any pending `Work::Groups` mesh multidraw batch into the currently open command list.
    #[inline]
    pub(super) fn flush_mesh_batch(&mut self) {
        if !self.mesh_batch.is_empty()
            && let Some(open) = &self.open
        {
            let list = open.list.clone();
            self.flush_mesh_batch_on(&list);
        }
    }

    #[inline]
    fn flush_mesh_batch_on(&mut self, list: &ID3D12GraphicsCommandList7) {
        if self.mesh_batch.is_empty() {
            return;
        }
        let flushed = self.mesh_batch.flush(list, &self.r.multidraw, &self.r.signatures);
        if flushed.draws > 0 {
            self.worked = true;
            self.tally.mesh_batched_draws += flushed.batched_draws;
            self.tally.mesh_batches += flushed.batches;
        }
        if flushed.dirtied_constants {
            self.sets[0].blocks = [(NONE, 0); 2];
            self.gfx_state_gen = self.gfx_state_gen.wrapping_add(1);
        }
        if flushed.dirtied_cbv_mask != 0 {
            self.sets[0].valid &= !flushed.dirtied_cbv_mask;
            self.gfx_state_gen = self.gfx_state_gen.wrapping_add(1);
        }
    }

    /// Aborts capturing constant/CBV blocks for the current direct draw (e.g. > `MAX_CONST_BLOCKS`),
    /// flushing any prior batch and immediately replaying already-captured blocks onto `list`.
    fn abort_mesh_const_capture(&mut self, list: &ID3D12GraphicsCommandList7) {
        self.mesh_consts_multi = true;
        self.flush_mesh_batch_on(list);
        let n_prev = self.mesh_consts_len as usize;
        self.mesh_consts_len = 0;
        for i in 0..n_prev {
            let b = self.mesh_consts[i];
            if b.is_view {
                if b.len > 0 {
                    self.sets[0].has(b.param, b.slice());
                }
                self.set(list, 0, b.param, Kind::Constants, b.cbv_va);
            } else if !self.sets[0].has(b.param, b.slice()) {
                self.gfx_state_gen = self.gfx_state_gen.wrapping_add(1);
                // SAFETY: live graphics command list and valid root constant block.
                unsafe { list.SetGraphicsRoot32BitConstants(b.param, b.len, b.words.as_ptr().cast(), 0) };
            }
        }
    }

    fn put<T>(&self, at: usize, value: T) {
        // SAFETY: a place in the context, whose thread we are on (every caller's promise).
        unsafe { ((self.ctx + at) as *mut T).write(value) }
    }

    /// Where the arguments of an indirect draw or dispatch lie: `offset` bytes into a buffer of the engine's.
    ///
    /// # Safety
    /// `buffer` is a buffer object of the engine's, alive for the call.
    pub(crate) unsafe fn arguments_in(&self, buffer: usize, offset: u32) -> u64 {
        // SAFETY: the caller's.
        unsafe { (self.r.engine.address_of)(buffer) + transfer::within(buffer) + u64::from(offset) }
    }

    /// The list, as long as one is open.
    pub(super) fn list(&self) -> ID3D12GraphicsCommandList7 {
        self.open.as_ref().expect("a list is open").list.clone()
    }

    /// Borrows the open command list without COM `AddRef`/`Release` (`>18,000` atomic COM calls/frame eliminated).
    ///
    /// # Safety
    /// `self.open` must remain `Some` and unreplaced while the returned reference is live (re-acquire after any call
    /// that may close or swap `self.open`, such as [`Self::skin_turns`]).
    #[inline(always)]
    unsafe fn list_ref<'a>(&self) -> &'a ID3D12GraphicsCommandList7 {
        // SAFETY: `self.open` is `Some` and its `ID3D12GraphicsCommandList7` stays alive until `self.end()`.
        unsafe { &*std::ptr::from_ref(&self.open.as_ref().expect("a list is open").list) }
    }

    /// Opens a list of ours: the next thing the engine's list has its queue do ([`super::submit::Order`]). `false`: there is none to be had.
    ///
    /// # Safety
    /// This and every other `unsafe` function here: the recorder's context is one of the engine's, and this is the thread that records
    /// into it.
    pub(crate) unsafe fn begin(&mut self) -> bool {
        let r = self.shared();
        let list = self.block + block::LIST;
        let take = if self.compute_queue { r.engine.take_async } else { r.engine.take };
        // SAFETY: the caller's; the engine's own functions for a block of a context of its.
        unsafe {
            let token = get::<usize>(list);
            if self.open.is_some() {
                if self.loose && token != 0 {
                    (self.loose, self.token) = (false, token);
                }
                if token == self.token || self.loose {
                    return true;
                }
                // (The engine closed its list without telling us: a way out we do not know.)
                r.why("a list of the engine's went before ours was ended");
                self.end();
            }
            if get::<usize>(list) == 0 {
                take(self.block);
            }
            self.token = get::<usize>(list);
        }
        if self.token == 0 {
            r.why("no list of the engine's to run ours in front of");
            return false;
        }
        match r.lists.open(self.compute_queue) {
            Ok(mut open) => {
                self.number = listing::number();
                open.name = self.number;
                if overlap::watches() {
                    open.touch = Some(Box::default());
                    overlap::settle(&r.device, &r.textures);
                    if let Some(known) = overlap::known_since(&mut self.known.0) {
                        self.known.1 = known;
                    }
                }
                // SAFETY: a fresh list of ours; heaps that live as long as we do.
                unsafe { open.list.SetDescriptorHeaps(&r.views.heaps()) };
                work::begins(&open);
                self.open = Some(open);
            }
            Err(why) => {
                r.why(&why);
                return false;
            }
        }
        self.worked = false;
        self.calls = 0;
        self.sets = Default::default();
        self.fixed = Fixed::default();
        self.vertices.clear();
        self.vertex_raw = None;
        self.index_raw = None;
        self.state = 0;
        self.targets_of = None;
        self.bound_rt_handles = None;
        self.bound_depth_ro = (false, false);
        self.depth_access = DepthAccess::WRITABLE;
        self.beside.clear();
        self.ring_cbv_views.clear();
        self.last_ring_cbv = (0, 0, NONE);
        // What is left of a piece or a block goes with its frame: some frames on it is another recorder's. (Each of the engine's: a copy shows what a
        // view was then.)
        let frame = r.ends.all();
        if self.frame != frame {
            (self.frame, self.piece.1, self.ring.1, self.table_ring.1) = (frame, PIECE, BLOCK, BLOCK);
            self.copies.clear();
            self.buf_views.clear();
            self.cbv_views.clear();
            self.last_cbv = (0, 0, NONE);
            self.nothing_cbv_slot = NONE;
        }
        if std::mem::replace(&mut self.went, r.views.went()) != self.went {
            self.copies.clear();
            self.buf_views.clear();
            self.cbv_views.clear();
            self.last_cbv = (0, 0, NONE);
            self.nothing_cbv_slot = NONE;
        }
        self.sync_ring_wrap();
        self.tables.iter_mut().flatten().for_each(|t| t.dirty = true);
        self.local_shadow.begin(self.compute_queue);
        self.mesh_batch.clear();
        self.mesh_capturing = false;
        self.mesh_consts_len = 0;
        self.mesh_consts_multi = false;
        self.gfx_state_gen = self.gfx_state_gen.wrapping_add(1);
        self.last_indirect_buf = (0, 0);
        self.last_clock_kind = 0;
        self.tracker.enter();
        true
    }

    /// The engine does something with its own list that ours need not end for; `closes`: it begins another one in the same segment. (The lists of a
    /// segment run one after the other, with nothing of others between.)
    pub(super) fn goes_on(&mut self, closes: bool) {
        // Lists that are only copies end cleanly when overlap is live so they can hoist ahead of the previous frame's end.
        if closes && overlap::live() && self.is_all(false) {
            self.end();
            return;
        }
        self.loose |= closes && self.open.is_some();
    }

    /// Our list ends here, if one is open: it runs in front of the engine's list it was begun for.
    pub(crate) fn end(&mut self) {
        self.loose = false;
        let Some(mut open) = self.open.take() else { return };
        let r = self.shared();
        self.flush_mesh_batch_on(&open.list);
        self.end_queries(&open.list);
        if let Some(touch) = &mut open.touch {
            self.tracker.touched(|texture, written| {
                if written {
                    touch.writes.push(texture);
                } else {
                    touch.reads(texture, By::Test);
                }
            });
        }
        let read = self.tracker.leave();
        r.views.settle();
        if self.worked {
            if let Some(clock) = clock::running()
                && (clock.active() || !open.marks.is_empty())
            {
                clock.mark(&mut open, clock::HOME, || "back to the layouts between lists".into());
            }
            let list = open.list.clone();
            self.tracker.emit_timed(&list, Some(&mut open));
            if self.compute_queue {
                // (The frame's end is on the other queue, which this one need not have come to by then.)
                read.iter().for_each(|t| self.put_in_place(&open.list, t));
            } else {
                r.textures.wrote(read);
            }
            if listing::on() {
                // SAFETY: the list's end; everything went home.
                unsafe { listing::left(self.number, &open.list, &r.device, self.tracker.seen()) };
            }
            if let Some(clock) = clock::running() {
                clock.close(&mut open);
            }
            work::ends(&open);
            // SAFETY: a list of ours, recorded on this thread.
            if let Err(e) = unsafe { open.list.Close() } {
                r.why(&format!("a list that does not close: {e}"));
                r.lists.waste(open);
                return;
            }
            self.tally.lists += 1;
            crash::sent(&mut open);
            r.lists.send(open, self.token);
        } else {
            self.tracker.forget();
            self.tally.wasted += 1;
            // SAFETY: as above.
            let _ = unsafe { open.list.Close() };
            r.lists.waste(open);
        }
        self.local_shadow.finish(self.worked, r.space.frames());
        self.tell();
    }

    /// Records something of our own in a list by itself, with textures of ours at home for it. `false`: there is no list to be had.
    ///
    /// # Safety
    /// See [`Self::begin`].
    pub(crate) unsafe fn aside(&mut self, textures: &[Arc<Tex>], f: impl FnOnce(&ID3D12GraphicsCommandList7)) -> bool {
        // SAFETY: the caller's.
        unsafe { self.aside_timed(textures, |list, _| f(list)) }
    }

    /// Like [`Self::aside`], also passing a lightweight GPU timestamp callback `mark(kind, name)` (no-op when [`clock::running`] is `None`).
    ///
    /// # Safety
    /// See [`Self::begin`].
    pub(crate) unsafe fn aside_timed(
        &mut self,
        textures: &[Arc<Tex>],
        f: impl FnOnce(&ID3D12GraphicsCommandList7, &mut dyn FnMut(u64, &'static str)),
    ) -> bool {
        // SAFETY: the caller's.
        unsafe { self.aside_timed_with(textures, None, f) }
    }

    /// The same for work that reads some and writes others, and nothing else that anybody but the recording of a frame's own lists is at:
    /// the end of the last frame need not be over for it ([`overlap`]).
    ///
    /// # Safety
    /// See [`Self::begin`].
    #[allow(dead_code)]
    pub(super) unsafe fn aside_at(&mut self, reads: &[Arc<Tex>], writes: &[Arc<Tex>], f: impl FnOnce(&ID3D12GraphicsCommandList7)) -> bool {
        // SAFETY: the caller's.
        unsafe { self.aside_timed_with(&[reads, writes].concat(), Some((reads, writes)), |list, _| f(list)) }
    }

    unsafe fn aside_timed_with(
        &mut self,
        textures: &[Arc<Tex>],
        says: Option<(&[Arc<Tex>], &[Arc<Tex>])>,
        f: impl FnOnce(&ID3D12GraphicsCommandList7, &mut dyn FnMut(u64, &'static str)),
    ) -> bool {
        self.end();
        // SAFETY: the caller's.
        if !unsafe { self.begin() } {
            return false;
        }
        textures.iter().for_each(|t| self.tracker.visit_common(t));
        self.mark(clock::ASIDE, || "lists of our own".into());
        if let Some(touch) = self.touch() {
            touch.ours = says.is_none();
            let (reads, writes) = says.unwrap_or((textures, textures));
            reads.iter().for_each(|t| touch.reads(t.id, By::Ours));
            touch.writes.extend(writes.iter().map(|t| t.id));
        }
        let list = self.list();
        self.emit_tracker(&list);
        let mut open = self.open.take();
        {
            let mut mark = |kind: u64, name: &'static str| {
                if let Some(open) = &mut open {
                    if crash::on() {
                        crash::mark(open, name.to_owned());
                    }
                    if let Some(clock) = clock::running() {
                        clock.mark(open, kind, || name.to_owned());
                    }
                }
            };
            f(&list, &mut mark);
        }
        self.open = open;
        textures.iter().for_each(|t| self.tracker.after_visit_common(t));
        self.tracker.memory();
        self.worked = true;
        self.end();
        true
    }

    /// Whether the end of the frame may run beside the next one from here on ([`overlap`]).
    pub(super) fn may_end_beside(&self) -> bool {
        !self.compute_queue && overlap::ready() && overlap::watches()
    }

    /// Records something of our own that only computes, in a list by itself: [`Lists::send_alone`] (`ALONE` compute queue).
    /// Used when `DARNER_DIRECT_HOME=0` and NVIDIA Ray Reconstruction runs compute-only.
    ///
    /// # Safety
    /// See [`Self::begin`].
    pub(super) unsafe fn alone(&mut self, reads: &[u32], writes: &[u32], copied: Vec<Arc<overlap::Twin>>, f: impl FnOnce(&ID3D12GraphicsCommandList7)) -> bool {
        self.end();
        let r = self.shared();
        let mut open = match r.lists.open(true) {
            Ok(open) => open,
            Err(why) => {
                r.why(&why);
                return false;
            }
        };
        open.name = listing::number();
        let mut touch = Box::<Touch>::default();
        reads.iter().for_each(|&t| touch.reads(t, By::View(overlap::RAYS)));
        touch.writes.extend(writes);
        touch.copied = copied;
        open.touch = Some(touch);
        work::begins(&open);
        if let Some(clock) = clock::running() {
            clock.mark(&mut open, clock::ASIDE, || "lists of our own".into());
        }
        f(&open.list);
        if let Some(clock) = clock::running() {
            clock.close(&mut open);
        }
        work::ends(&open);
        // SAFETY: a list of ours, recorded on this thread.
        if let Err(e) = unsafe { open.list.Close() } {
            r.why(&format!("a list that does not close: {e}"));
            r.lists.waste(open);
            return true;
        }
        crash::sent(&mut open);
        r.lists.send_alone(open, self.token);
        true
    }

    /// Records the upscaler directly on the high-priority Direct end-of-frame queue (`LAST`, `kind == 0`),
    /// avoiding any extra compute-queue hop and supporting `DIRECT_QUEUE_COMMON` engine textures on AMD RDNA 2.
    /// Engine textures in `bridge_home` are transitioned `home_layout() -> COMMON` before `f` and `COMMON -> home_layout()`
    /// after `f` (zero-cost no-op when `DARNER_DIRECT_HOME=0`).
    ///
    /// # Safety
    /// See [`Self::begin`].
    pub(super) unsafe fn alone_direct(
        &mut self,
        reads: &[u32],
        writes: &[u32],
        copied: Vec<Arc<overlap::Twin>>,
        bridge_home: &[Arc<Tex>],
        f: impl FnOnce(&ID3D12GraphicsCommandList7, &mut dyn FnMut(u64, &'static str)),
    ) -> bool {
        self.end();
        let r = self.shared();
        let mut open = match r.lists.open(false) {
            Ok(open) => open,
            Err(why) => {
                r.why(&why);
                return false;
            }
        };
        open.name = listing::number();
        let mut touch = Box::<Touch>::default();
        reads.iter().for_each(|&t| touch.reads(t, By::View(overlap::RAYS)));
        touch.writes.extend(writes);
        touch.copied = copied;
        open.touch = Some(touch);
        work::begins(&open);
        if let Some(clock) = clock::running() {
            clock.mark(&mut open, clock::ASIDE, || "lists of our own".into());
        }
        let direct_home = layouts::direct_home();
        if direct_home && !bridge_home.is_empty() {
            let home = layouts::home_layout();
            let barriers: Vec<D3D12_TEXTURE_BARRIER> = bridge_home
                .iter()
                .map(|t| D3D12_TEXTURE_BARRIER {
                    SyncBefore: D3D12_BARRIER_SYNC_ALL,
                    SyncAfter: D3D12_BARRIER_SYNC_ALL,
                    AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
                    AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
                    LayoutBefore: home,
                    LayoutAfter: D3D12_BARRIER_LAYOUT_COMMON,
                    // SAFETY: borrowed COM pointer kept alive by caller until GPU finishes.
                    pResource: unsafe { std::mem::transmute_copy(&t.resource) },
                    Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
                    Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
                })
                .collect();
            let group = [D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_TEXTURE,
                NumBarriers: barriers.len() as u32,
                Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: barriers.as_ptr() },
            }];
            // SAFETY: open Direct list; textures are in `home_layout()`.
            unsafe { open.list.Barrier(&group) };
        }
        let list = open.list.clone();
        {
            let mut mark = |kind: u64, name: &'static str| {
                if crash::on() {
                    crash::mark(&mut open, name.to_owned());
                }
                if let Some(clock) = clock::running() {
                    clock.mark(&mut open, kind, || name.to_owned());
                }
            };
            f(&list, &mut mark);
        }
        if direct_home && !bridge_home.is_empty() {
            let home = layouts::home_layout();
            let barriers: Vec<D3D12_TEXTURE_BARRIER> = bridge_home
                .iter()
                .map(|t| D3D12_TEXTURE_BARRIER {
                    SyncBefore: D3D12_BARRIER_SYNC_ALL,
                    SyncAfter: D3D12_BARRIER_SYNC_ALL,
                    AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
                    AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
                    LayoutBefore: D3D12_BARRIER_LAYOUT_COMMON,
                    LayoutAfter: home,
                    // SAFETY: borrowed COM pointer kept alive by caller until GPU finishes.
                    pResource: unsafe { std::mem::transmute_copy(&t.resource) },
                    Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
                    Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
                })
                .collect();
            let group = [D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_TEXTURE,
                NumBarriers: barriers.len() as u32,
                Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: barriers.as_ptr() },
            }];
            // SAFETY: open Direct list; `f` returned all bridged textures to `COMMON`.
            unsafe { open.list.Barrier(&group) };
        }
        if let Some(clock) = clock::running() {
            clock.close(&mut open);
        }
        work::ends(&open);
        // SAFETY: a list of ours, recorded on this thread.
        if let Err(e) = unsafe { open.list.Close() } {
            r.why(&format!("a list that does not close: {e}"));
            r.lists.waste(open);
            return true;
        }
        crash::sent(&mut open);
        r.lists.send_alone(open, self.token);
        true
    }

    /// Fast lock-free check whether the open list is tracking resource touches for [`overlap`]
    /// (avoids `self.hashes()` + `Option<Box<Touch>>` deref on hot draw/view loops when inactive).
    #[inline(always)]
    fn has_touch(&self) -> bool {
        self.open.as_ref().is_some_and(|o| o.touch.is_some())
    }

    /// What the open list is said to touch, if anybody asks.
    #[inline]
    pub(super) fn touch(&mut self) -> Option<&mut Touch> {
        if !self.has_touch() {
            return None;
        }
        let [compute, vertex, pixel] = self.hashes();
        let touch = self.open.as_mut().and_then(|o| o.touch.as_deref_mut())?;
        touch.program = compute.or(pixel).or(vertex).unwrap_or(0);
        Some(touch)
    }

    /// A program of the draw or dispatch being recorded sees `slot`, which shows the engine's `record`. Where it is to read a copy of a texture, the slot
    /// that shows the copy; `given` has it with `place`, its place in the run.
    unsafe fn sees(&mut self, slot: u32, record: u64, unordered: bool, place: u32, single: bool, given: &mut Vec<(u32, overlap::Instead)>) -> u32 {
        let r = self.shared();
        let Some(touch) = self.touch() else { return slot };
        let texture = r.views.texture_in(slot);
        if texture == 0 {
            let (va, len, _) = r.views.bytes_in(slot);
            if !unordered && record != 0 {
                let program = touch.program;
                // SAFETY: the caller's live record.
                if let Some((to, instead)) = unsafe { self.copy_buf_for(program, slot, single, va, len, record) } {
                    given.push((place, instead));
                    return to;
                }
            }
            if let Some(touch) = self.touch() {
                touch.bytes(va, len, unordered);
                if unordered && touch.program == overlap::MEASURES && len == 16 && r.views.shift(slot) == 0 {
                    // SAFETY: the caller's.
                    return unsafe { self.measures(record, va, place) }.unwrap_or(slot);
                }
            }
            return slot;
        }
        if unordered {
            touch.writes.push(texture);
            return slot;
        }
        let program = touch.program;
        // SAFETY: the caller's.
        if let Some((to, instead)) = unsafe { self.copy_for(program, texture, record) } {
            given.push((place, instead));
            return to;
        }
        if let Some(touch) = self.touch() {
            touch.reads(texture, By::View(program));
        }
        slot
    }

    /// The program writes the light's measure, at the engine's `record`, through a view of its own that can be turned to other memory until the list goes.
    /// `None`: that is not to be had.
    unsafe fn measures(&mut self, record: u64, va: u64, place: u32) -> Option<u32> {
        let r = self.shared();
        // SAFETY: the caller's: a record the engine wrote.
        let (address, _) = (record != 0).then(|| unsafe { r.views.bytes_shown(record) }).flatten()?;
        let (buffer, from) = r.space.place_of_any(address)?;
        let to = self.ring_slots(1);
        // SAFETY: as above.
        if !unsafe { r.views.transient(to, record) } {
            return None;
        }
        let at = r.views.place(to);
        self.touch()?.later = Some(overlap::Later { buffer: buffer.clone(), from, va, place, at });
        Some(to)
    }

    /// A new slot that shows the copy of a texture the program is to read, if there is one, the way the engine's `record` shows the texture.
    unsafe fn copy_for(&mut self, program: u64, texture: u32, record: u64) -> Option<(u32, overlap::Instead)> {
        if self.known.1.is_empty() || !overlap::live() || record == 0 {
            return None;
        }
        let twin = self.known.1.twin(texture, program).cloned()?;
        let tex = twin.of.upgrade()?;
        let (r, to) = (self.shared(), self.ring_slots(1));
        // SAFETY: the caller's: a record the engine wrote.
        let Some(words) = (unsafe { r.views.copy_shown(to, record, &tex, &twin.twin) }) else {
            // SAFETY: as above.
            overlap::cannot_show(texture, program, &unsafe { r.views.read(record) }.map_or_else(String::new, |says| format!("{says:?}")));
            return None;
        };
        Some((to, overlap::Instead::texture(tex, twin, program, r.views.place(to), words)))
    }

    /// Redirects a pure-WAR small buffer SRV read at the end of a frame to its auto-learned private [`overlap::BufTwin`].
    /// Falls back cleanly to original bytes in [`overlap::End::sorts_out`] whenever this list is not in `Side::End` or not yet copied.
    unsafe fn copy_buf_for(&mut self, program: u64, slot: u32, single: bool, va: u64, len: u64, record: u64) -> Option<(u32, overlap::Instead)> {
        if self.known.1.buf_twins.is_empty() || !overlap::live() || va == 0 || len == 0 {
            return None;
        }
        let bt = self.known.1.buf_twin(va, len, program).cloned()?;
        let r = self.shared();
        // SAFETY: the caller's: 32-byte record the engine wrote.
        let words = unsafe { get::<Words>(record as usize) };
        let RawView::Buffer(v) = r.views.raw_view_of(&words) else {
            return None;
        };
        if v.unordered || v.shift != 0 || r.space.may_go(v.address) {
            return None;
        }
        let (src_buf, src_off, room, _, _) = r.space.buffer_place(v.address, bt.len)?;
        let (format, element, raw) = match v.form {
            super::decode::Form::Raw => (DXGI_FORMAT_R32_TYPELESS, 4u64, true),
            super::decode::Form::Typed { format, texel } => (DXGI_FORMAT(format as i32), u64::from(texel), false),
        };
        if element == 12 || src_off % element != 0 || bt.len > room {
            return None;
        }
        let count = u64::from(v.count).min(room / element) as u32;
        if u64::from(count) * element > bt.len.next_multiple_of(256) {
            return None;
        }
        bt.bind_src(src_buf, src_off);
        let mk_desc = |first_element: u64| D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: format,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: first_element,
                    NumElements: count,
                    StructureByteStride: 0,
                    Flags: if raw { D3D12_BUFFER_SRV_FLAG_RAW } else { D3D12_BUFFER_SRV_FLAG_NONE },
                },
            },
        };
        // For single-entry runs, allocate a fresh ring slot so we never mutate a persistent slot;
        // for multi-entry runs, keep `slot` (already initialized in `plain`) for `copy_run` into fresh `table_ring` slots.
        let to = if single {
            let s = self.ring_slots(1);
            r.views.says(s, 0, 0, 0, v.stride);
            s
        } else {
            slot
        };
        let at = r.views.place(to);
        Some((to, overlap::Instead::buffer(va, len, bt, src_buf.clone(), mk_desc(src_off / element), mk_desc(0), program, at)))
    }

    /// The number of the list begun last ([`Open::name`]).
    pub(crate) fn last(&self) -> u64 {
        self.number
    }

    /// The engine's segment ended: what it said of textures is said anew.
    pub(crate) fn segment(&mut self) {
        self.end();
        self.tracker.segment();
        // (Between two segments a recorder keeps no texture alive.)
        self.bound.clear();
        self.skin = None;
        self.program = None;
        self.program_cache.clear();
        self.depth_access_cache.clear();
        self.depth_access = DepthAccess::WRITABLE;
        self.program_fallback = None;
        self.object = 0;
    }

    /// The bits raised for a draw or dispatch, after the passes that want to be called were; and those before that.
    ///
    /// The graphics context keeps two sets, one for its draws and one for its dispatches: what is raised counts for both, and each takes its
    /// own away. A compute queue's context has the raised bits alone.
    unsafe fn raised(&mut self, pipe: Pipe) -> (u64, u64) {
        const SETS: [(usize, u64); 2] = [(at::DRAW_BITS, engine::DRAW_MASK), (at::DISPATCH_BITS, engine::DISPATCH_MASK)];
        let pending: u64 = ctx!(self, at::PENDING);
        let own = usize::from(pipe == Pipe::Compute);
        let before = if pipe == Pipe::Async {
            pending
        } else {
            SETS.iter().for_each(|&(place, mask)| self.put(place, ctx!(self, place, u64) | pending & mask));
            self.put(at::PENDING, 0u64);
            ctx!(self, SETS[own].0)
        };
        let callback: usize = ctx!(self, at::CALLBACK);
        if before & engine::CALL_BACK != 0 && callback != 0 {
            let status: usize = ctx!(self, at::STATUS);
            // SAFETY: the context's status word, which the engine changes with locked instructions too; its callback, as it calls it.
            unsafe {
                let status = &*(status as *const std::sync::atomic::AtomicU32);
                status.fetch_add(0x400_0000, Relaxed);
                std::mem::transmute::<usize, extern "system" fn(usize, u64, usize)>(callback)(self.ctx, before, ctx!(self, at::CALLBACK_DATA));
                status.fetch_sub(0x400_0000, Relaxed);
            }
        }
        // With what the callback raised.
        let more: u64 = ctx!(self, at::PENDING);
        self.put(at::PENDING, 0u64);
        if pipe == Pipe::Async {
            return (before | more, before);
        }
        let ((mine, _), (others, mask)) = (SETS[own], SETS[1 - own]);
        let bits = ctx!(self, mine, u64) | more;
        self.put(mine, 0u64);
        self.put(others, ctx!(self, others, u64) | more & mask);
        (bits, before)
    }

    /// Notes which tables a pipe's bits say are others now.
    fn note_tables(&mut self, pipe: usize, bits: u64) {
        for (i, t) in self.tables[pipe].iter_mut().enumerate() {
            t.dirty |= bits & engine::table_bits(i) != 0;
        }
    }

    /// Preserves rendered texels across any live reactive DCC cast widening (`Textures::widen_casts`):
    /// emits GPU `CopyResource(widened, before)` with Enhanced Barriers and refreshes sibling persistent views
    /// before the next draw/dispatch/clear/copy observes `widened`.
    ///
    /// Fast path: single atomic `Acquire` check (`0` overhead when no widening is pending).
    ///
    /// # Safety
    /// Must be called on the context's thread while `self.open` is `Some` (or harmless no-op when `None`).
    unsafe fn sync_widened_carry_overs(&mut self, post_arguments: bool) {
        if !self.r.textures.has_pending_carry_overs() || self.open.is_none() {
            return;
        }
        let pending = self.r.textures.take_pending_carry_overs(!self.compute_queue);
        if pending.is_empty() {
            return;
        }
        self.flush_mesh_batch();
        let list = self.list();
        for item in pending {
            if self.bound.iter().any(|t| t.tex.id == item.before.id) {
                self.targets_of = None;
                self.bound_rt_handles = None;
                self.gfx_state_gen = self.gfx_state_gen.wrapping_add(1);
            }
            let whole_before = Range::whole(&item.before);
            let whole_widened = Range::whole(&item.widened);
            self.tracker.visit(&item.before, whole_before);
            self.tracker.visit(&item.widened, whole_widened);
            self.tracker.memory();
            self.emit_tracker(&list);
            // SAFETY: `before` and `widened` have identical `Shape`/format-family and stay alive for this list via `Tracker` / `Textures::retire`.
            unsafe { list.CopyResource(&item.widened.resource, &item.before.resource) };
            self.tracker.memory_copy();
            self.tracker.after_visit(&item.before, whole_before);
            if post_arguments && item.unordered && item.widened.written() {
                self.tracker.state(&item.widened, whole_widened, true, true);
            } else {
                self.tracker.after_visit(&item.widened, whole_widened);
            }
            self.worked = true;
        }
        self.r.views.refresh_widened();
    }

    /// Before the engine chooses which pixels of glass get a ray (`CS_RayPrePass_Alpha` -> [`panes`]).
    ///
    /// # Safety
    /// Must be called on the context's thread right before recording `panes::RAYS`.
    unsafe fn one_picture_in_double_glass(&mut self, panes: &panes::Panes, pipe: Pipe) {
        let r = self.shared();
        // SAFETY: reads the compute dispatch's bound glass-surface table entry; `glass` stays alive via `aside_timed`.
        unsafe {
            let Some(roots) = pipe.roots(self.ctx) else { return };
            let Some(at) = roots.table_at(0) else { return };
            // (The dispatch's own arguments come after this.)
            self.table(pipe, 1, at, &roots);
            let record = self.cell(1, at, 117).record;
            let glass = if record == 0 {
                None
            } else {
                match r.views.read(record) {
                    Some(Says::Shader { resource, .. } | Says::Unordered { resource, .. }) => r.textures.get(resource.object),
                    Some(Says::Placed { desc, .. }) => {
                        let address = r.space.title_address(u64::from(desc[10]) | u64::from(desc[11]) << 32);
                        r.textures.target_at(address).or_else(|| r.textures.copied_at(address)).and_then(|o| r.textures.get(o))
                    }
                    _ => None,
                }
            };
            match glass.filter(|t| panes::known(t)) {
                Some(glass) => {
                    self.tracker.wrote(&glass);
                    self.aside_timed(std::slice::from_ref(&glass), |list, mark| {
                        mark(clock::ASIDE, "one picture in double glass");
                        panes.record(list, &glass);
                    });
                }
                None => r.why_of("double glass: not the surfaces we know", || r.of_record(record)),
            }
        }
    }

    /// The engine's barriers that wait in the context: what they say of our textures.
    ///
    /// # Safety
    /// See [`Self::begin`].
    pub(crate) unsafe fn barriers(&mut self) {
        // SAFETY: flushes any pending reactive DCC carry-over copies before engine barriers transition the widened texture.
        unsafe { self.sync_widened_carry_overs(false) };
        // (What was written down came before any barrier that waits now.)
        let mut said = std::mem::take(&mut self.said);
        self.inbox.take(&mut said);
        // SAFETY: the caller's.
        unsafe { waiting(self.block, &mut said) };
        for s in said.drain(..) {
            match s {
                Said::First { object, range, written } => self.first_use(object, range, written),
                Said::Texture { scopes, layouts, object, sub } => self.texture_barrier_scoped(scopes, layouts, object, sub),
                Said::Wait(w) => self.tracker.wait(w),
                Said::Memory => self.tracker.memory(),
            }
        }
        self.said = said;
    }

    /// One texture barrier of the engine's: its layouts before and after, the texture, the part.
    pub(crate) fn texture_barrier(&mut self, layouts: [u32; 2], object: usize, sub: [u32; 6]) {
        self.texture_barrier_scoped([0; 4], layouts, object, sub);
    }

    /// One texture barrier of the engine's, preserving `[SyncBefore, SyncAfter, AccessBefore, AccessAfter]` alongside
    /// `layouts` so queue-specific UAV/copy layouts (`14/20`, `17/22`) and `COMMON -> COMMON` (`0 -> 0`) or same-layout
    /// write barriers never drop their synchronization.
    pub(crate) fn texture_barrier_scoped(&mut self, scopes: [u32; 4], layouts: [u32; 2], object: usize, sub: [u32; 6]) {
        const ACCESS_RT_WRITE: u32 = D3D12_BARRIER_ACCESS_RENDER_TARGET.0 as u32;
        const ACCESS_UAV_WRITE: u32 = D3D12_BARRIER_ACCESS_UNORDERED_ACCESS.0 as u32;
        const ACCESS_DS_WRITE: u32 = D3D12_BARRIER_ACCESS_DEPTH_STENCIL_WRITE.0 as u32;
        const ACCESS_COPY_WRITE: u32 = D3D12_BARRIER_ACCESS_COPY_DEST.0 as u32;
        const ACCESS_RESOLVE_WRITE: u32 = D3D12_BARRIER_ACCESS_RESOLVE_DEST.0 as u32;

        let [before, after] = layouts;
        let before_uav = is_uav_layout(before);
        let after_uav = is_uav_layout(after);
        let target = is_target_layout(after);
        let access_before = scopes[2];
        let tex = self.r.texture(object, after_uav);
        let exited_written = if let Some(tex) = &tex {
            // (Targets become ones when they are bound.)
            self.tracker.state(tex, Range::of_barrier(sub, tex), after_uav, self.open.is_some() && !target)
        } else {
            false
        };
        // What a copy, resolve, or shaders wrote, without an exact `Written -> Home` texture barrier already queued for every subresource.
        if is_resolve_dest_layout(before) || (access_before & ACCESS_RESOLVE_WRITE) != 0 {
            self.tracker.memory();
        } else {
            if (before_uav || (access_before & ACCESS_UAV_WRITE) != 0) && !exited_written {
                if self.compute_queue || !self.tracker.had_target() {
                    self.tracker.memory_compute_uav();
                } else {
                    self.tracker.memory_shading();
                }
            }
            if is_copy_dest_layout(before) || (access_before & ACCESS_COPY_WRITE) != 0 {
                self.tracker.memory_copy();
            }
            if (access_before & (ACCESS_RT_WRITE | ACCESS_DS_WRITE)) != 0
                && (tex.is_none() || before == after || !is_target_layout(before))
            {
                if waits::exact_waits()
                    && bisect::exact_waits()
                    && let Some(w) = waits::Wait::from_engine(scopes, self.compute_queue)
                {
                    self.tracker.wait(w);
                } else {
                    self.tracker.memory();
                }
            }
        }
    }

    /// The engine wants a texture in a state for the first time in its segment (`written`: shaders write it).
    pub(crate) fn first_use(&mut self, object: usize, range: [u16; 3], written: bool) {
        if let Some(tex) = self.r.texture(object, written) {
            self.tracker.state(&tex, Range::of_engine(range, &tex), written, self.open.is_some());
        }
    }

    /// Records a draw with the state in the context.
    ///
    /// # Safety
    /// See [`Self::begin`].
    pub(crate) unsafe fn draw(&mut self, work: Work) {
        // SAFETY: the caller's, all the way down.
        unsafe {
            if !self.begin() {
                return;
            }
            let (bits, before) = self.raised(Pipe::Graphics);
            if before & engine::SHARED != 0 {
                self.put(at::DISPATCH_BITS, ctx!(self, at::DISPATCH_BITS, u64) | engine::SHARED);
            }
            self.note_tables(0, bits);
            if bits & engine::TARGETS != 0 {
                self.targets_of = None;
            }
            self.put(at::WORKED, 1u8);
            self.barriers();
            self.tracker.others();
            let r = self.shared();
            let list = self.list_ref();
            let Some(made) = self.graphics_program(bits) else {
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(Pipe::Graphics, "LEFT OUT (no pipeline)", None, None, None);
                return;
            };
            if let Err(why) = self.bind_targets_with(list, self.depth_access) {
                r.why(&why);
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(Pipe::Graphics, "LEFT OUT (targets)", None, None, None);
                return;
            }
            let (mut made, mut quad) = made;
            if (self.skin.is_some() || rr::on()) && self.skin_turns() {
                // (Ours went between: this draw begins a list of its own, which knows nothing yet.)
                let again = if self.begin() { self.graphics_program(bits) } else { None };
                let bound = again.is_some() && self.bind_targets_with(self.list_ref(), self.depth_access).is_ok();
                let Some(again) = again.filter(|_| bound) else {
                    r.counts.left_out.fetch_add(1, Relaxed);
                    return;
                };
                (made, quad) = again;
            }
            let list = self.list_ref();
            self.mark_draw();
            let role = self.role();
            let mut fixed = self.fixed_state(list, made, work);
            if role == Some(Role::MirrorSky) && fixed.is_some() {
                self.flush_mesh_batch_on(list);
                if self.light_mirror(list) {
                    fixed = self.bind_targets_with(list, self.depth_access).ok().and_then(|()| self.fixed_state(list, made, work));
                }
            }
            let Some(work) = fixed else {
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(Pipe::Graphics, "LEFT OUT (state)", None, None, None);
                return;
            };
            let direct_draw = match work {
                Work::Groups { count } => Some(DirectDraw::Groups { count }),
                Work::Vertices { count, instances, first } => Some(DirectDraw::Vertices { count, instances, first }),
                Work::Indices { count, instances, first, base } => Some(DirectDraw::Indices { count, instances, first, base }),
                _ => None,
            };
            let is_direct_batch = direct_draw.is_some();
            let is_indirect_batch = matches!(work, Work::Indirect { kind: 0 | 1 | 3, .. })
                && !(window_wait_enabled() && waits_for_windows(self.hashes()[2], work))
                && !waits_for_blocks(self.hashes(), false);
            // Wave 15/17/20: batch compatible direct draws (Work::Groups, Work::Vertices, Work::Indices) with up to 2 captured
            // inline root-constant OR Unified 3-RS `WordsAt::View` CBV blocks (up to 1 varying) AND coalesce strided zero-copy
            // Work::Indirect { kind: 0 | 1 | 3 } runs — including under `DARNER_GPU_PROFILE=1` (`mark`/`mark_draw` flush on kind change)!
            let batch_eligible = (is_direct_batch || is_indirect_batch)
                && bisect::mesh_multidraw()
                && !listing::on()
                && !listing::watches()
                && self.asking.is_empty()
                && role.is_none()
                && !rr::on();
            self.mesh_capturing = batch_eligible && is_direct_batch;
            self.mesh_consts_len = 0;
            self.mesh_consts_multi = false;
            let args_ok = self.arguments(list, Pipe::Graphics, made, quad);
            self.mesh_capturing = false;
            if !args_ok {
                self.mesh_consts_len = 0;
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(Pipe::Graphics, "LEFT OUT (arguments)", None, None, None);
                return;
            }
            self.sync_widened_carry_overs(true);
            let list = self.list_ref();
            if let Some(depth_tex) = self.bound_depth() {
                let hashes = self.hashes();
                self.local_shadow.drawn(&depth_tex, hashes[1], hashes[2]);
            }
            if window_wait_enabled() && waits_for_windows(self.hashes()[2], work) {
                if waits::exact_waits() && bisect::exact_waits() {
                    self.tracker.wait(waits::Wait::WINDOWS);
                } else {
                    self.tracker.memory();
                }
                r.counts.windows.fetch_add(1, Relaxed);
            } else if waits_for_blocks(self.hashes(), false) {
                self.tracker.memory();
            }
            self.emit_tracker(list);
            if batch_eligible
                && !self.mesh_consts_multi
                && let Some(draw_item) = direct_draw
            {
                let kind = draw_item.kind();
                let n_blocks = self.mesh_consts_len as usize;
                self.mesh_consts_len = 0;
                let blocks_copy = self.mesh_consts;
                let blocks = &blocks_copy[..n_blocks];
                let mut const_layout = [(u32::MAX, 0u32); MAX_CONST_BLOCKS];
                for (i, b) in blocks.iter().enumerate() {
                    const_layout[i] = b.layout_key();
                }
                let key = BatchKey {
                    pso: self.state,
                    root_sig: self.sets[0].signature,
                    draw_kind: kind as u8,
                    state_gen: self.gfx_state_gen,
                    const_layout,
                };
                if !self.mesh_batch.can_append(&key, blocks) {
                    self.tally.mesh_md_direct_splits += 1;
                    self.flush_mesh_batch_on(list);
                }
                self.mesh_batch.push(key, made.signature.as_ref(), draw_item, blocks);
                self.worked = true;
                self.tally.draws += 1;
                if super::rtao::enabled() {
                    self.tell_of_rtao_camera(Pipe::Graphics);
                }
                return;
            }
            if batch_eligible
                && let Work::Indirect { kind: kind @ (0 | 1 | 3), address } = work
            {
                let min_bytes = u64::from(indirect_min_stride(kind));
                let addr = r.space.title_address(address);
                let resolved = match r.space.backed_place(addr, min_bytes) {
                    Some(found) => Some(found),
                    None => {
                        self.reach("arguments of the card's", addr, min_bytes);
                        r.space.place(addr)
                    }
                };
                if let Some((buffer, at)) = resolved {
                    r.space.note_gpu_read(addr, min_bytes);
                    if let Some(touch) = self.touch() {
                        touch.bytes(r.space.va(addr), min_bytes, false);
                    }
                    let buf_ptr = buffer.as_raw() as usize;
                    let buf_width = if self.last_indirect_buf.0 == buf_ptr {
                        self.last_indirect_buf.1
                    } else {
                        let w = buffer.GetDesc().Width;
                        self.last_indirect_buf = (buf_ptr, w);
                        w
                    };
                    let key = BatchKey {
                        pso: self.state,
                        root_sig: self.sets[0].signature,
                        draw_kind: kind as u8,
                        state_gen: self.gfx_state_gen,
                        const_layout: [(u32::MAX, 0); MAX_CONST_BLOCKS],
                    };
                    // Guard strided `Work::Indirect` coalescing against crossing into an unmapped 64 KiB granule
                    // at the tail (`addr..addr + stride`), since `buf_width` is the 4 GiB reserved window span.
                    let can_append = self.mesh_batch.can_append_indirect(&key, kind, buffer, buf_width, at)
                        && match self.mesh_batch.pending_indirect_stride(at) {
                            Some(stride) if stride > min_bytes => r.space.backed(addr, stride),
                            _ => true,
                        };
                    if !can_append {
                        self.tally.mesh_md_indirect_splits += 1;
                        self.flush_mesh_batch_on(list);
                    }
                    self.mesh_batch.push_indirect(key, kind, buffer, buf_width, at);
                    self.worked = true;
                    self.tally.draws += 1;
                    self.tally.indirect += 1;
                    if super::rtao::enabled() {
                        self.tell_of_rtao_camera(Pipe::Graphics);
                    }
                    return;
                }
            }
            self.flush_mesh_batch_on(list);
            let n_left = self.mesh_consts_len as usize;
            self.mesh_consts_len = 0;
            for i in 0..n_left {
                let b = self.mesh_consts[i];
                if b.is_view {
                    if b.len > 0 {
                        self.sets[0].has(b.param, b.slice());
                    }
                    self.set(list, 0, b.param, Kind::Constants, b.cbv_va);
                } else if !self.sets[0].has(b.param, b.slice()) {
                    self.gfx_state_gen = self.gfx_state_gen.wrapping_add(1);
                    list.SetGraphicsRoot32BitConstants(b.param, b.len, b.words.as_ptr().cast(), 0);
                }
            }
            let counted = if listing::on() { listing::count(list) } else { None };
            let mut drawn = true;
            let began = slow::begins();
            match work {
                Work::Vertices { count, instances, first } => list.DrawInstanced(count, instances, first, 0),
                Work::Indices { count, instances, first, base } => list.DrawIndexedInstanced(count, instances, first, base, 0),
                Work::Groups { count } => list.DispatchMesh(count, 1, 1),
                Work::Indirect { kind, address } => drawn = self.indirect(list, kind, address),
            }
            slow::is_over(began, || format!("to draw with {} ({work:?})", made.past()));
            if let Some(n) = counted {
                listing::counted(list, n);
            }
            if !drawn {
                return;
            }
            if listing::on() {
                let (what, from) = match work {
                    Work::Vertices { count, instances, first } => (format!("draw {count} x {instances} from {first}"), None),
                    Work::Indices { count, instances, first, base } => (format!("indexed {count} x {instances} from {first} base {base}"), None),
                    Work::Groups { count } => (format!("mesh {count}"), None),
                    Work::Indirect { kind, address } => (format!("{} at {address:#x}", ["draw", "indexed", "", "mesh"][kind]), Some((kind, address))),
                };
                self.write_down(Pipe::Graphics, &what, from, Some((made, quad)), counted);
            }
            if listing::watches() {
                self.tell_of_writes(Pipe::Graphics, made, &format!("{work:?}"));
            }
            self.worked = true;
            self.tally.draws += 1;
            if rr::on() {
                self.tell_of_rays(Pipe::Graphics);
            } else if super::rtao::enabled() {
                self.tell_of_rtao_camera(Pipe::Graphics);
            }
            if role == Some(Role::MirrorColours) {
                self.note_mirror(&made.plan);
            }
        }
    }

    /// What an entry of a table of the last draw or dispatch says, by the table's place among the root's parameters.
    ///
    /// # Safety
    /// See [`Self::begin`]; nothing of the engine's ran since that draw.
    pub(super) unsafe fn says(&mut self, pipe: Pipe, slot: u8, entry: u32) -> Option<Says> {
        // SAFETY: the caller's.
        unsafe {
            let roots = pipe.roots(self.ctx)?;
            let i = roots.table_at(slot)?;
            let n = usize::from(pipe != Pipe::Graphics);
            if self.tables[n][i].dirty {
                self.table(pipe, n, i, &roots);
            }
            let record = self.cell(n, i, entry).record;
            if record == 0 { None } else { self.r.views.read(record) }
        }
    }

    /// The bytes such an entry shows, whatever its kind: the title's address, and how many.
    ///
    /// # Safety
    /// As [`Self::says`].
    pub(super) unsafe fn bytes_said(&mut self, pipe: Pipe, slot: u8, entry: u32) -> Option<(u64, u64)> {
        // SAFETY: the caller's.
        unsafe {
            let i = pipe.roots(self.ctx)?.table_at(slot)?;
            let record = self.cell(usize::from(pipe != Pipe::Graphics), i, entry).record;
            if record == 0 { None } else { self.r.views.bytes_shown(record) }
        }
    }

    /// The structure for rays such an entry names (the card's address).
    ///
    /// # Safety
    /// As [`Self::says`].
    pub(super) unsafe fn structure_said(&mut self, pipe: Pipe, slot: u8, entry: u32) -> Option<u64> {
        // SAFETY: the caller's.
        unsafe {
            let i = pipe.roots(self.ctx)?.table_at(slot)?;
            self.structure_named(usize::from(pipe != Pipe::Graphics), i, entry)
        }
    }

    /// The programs of the last draw or dispatch: compute, vertex, pixel.
    pub(super) fn hashes(&self) -> [Option<u64>; 3] {
        self.program.as_ref().map_or([None; 3], |(_, p)| p.hashes())
    }

    /// The first target that is bound for colours.
    pub(super) fn bound_colour(&self) -> Option<Arc<Tex>> {
        self.bound.iter().map(|b| &b.tex).find(|t| !t.depth()).cloned()
    }

    /// Before a draw whose program and targets are known: does the light under skin begin or end with it? Whether ours was recorded for that.
    unsafe fn skin_turns(&mut self) -> bool {
        // SAFETY: the caller's.
        unsafe {
            if self.skin.is_some() && !rr::scatters(self.hashes()[2]) { self.skin_is_over() } else { self.skin_begins() }
        }
    }

    /// The depth texture that is bound.
    pub(super) fn bound_depth(&self) -> Option<Arc<Tex>> {
        self.bound.iter().map(|b| &b.tex).find(|t| t.depth()).cloned()
    }

    /// The engine's context.
    pub(super) fn ctx(&self) -> usize {
        self.ctx
    }

    /// Cuts the numbers of groups the card reads at a title address into `parts` ([`super::parts`]): where the first of them is. `None`: they are nowhere. (The list
    /// has neither the pipeline nor the arguments of a dispatch any more.)
    ///
    /// # Safety
    /// See [`Self::begin`].
    unsafe fn cut(&mut self, list: &ID3D12GraphicsCommandList7, address: u64, [parts, whose]: [u32; 2]) -> Option<(ID3D12Resource, u64)> {
        let r = self.shared();
        let address = r.space.title_address(address);
        self.reach("arguments of the card's", address, parts::EACH);
        let from = r.space.va(address);
        if from == 0 {
            r.why("arguments of the card's outside the space");
            return None;
        }
        if self.cuts.is_none() {
            match parts::Room::new(&r.device) {
                Ok(room) => self.cuts = Some(room),
                Err(why) => {
                    r.why(&why);
                    return None;
                }
            }
        }
        let room = self.cuts.as_mut()?;
        let at = room.take(parts);
        let (buffer, to) = (room.buffer.clone(), room.va + at);
        if waits::exact_waits() {
            self.tracker.wait(waits::Wait::CUT_IN);
        } else {
            self.tracker.memory();
        }
        self.emit_tracker(list);
        // SAFETY: a list of ours; bytes that were seen to be there, and room for the parts.
        unsafe { r.parts.cut(list, from, to, parts, whose) };
        if waits::exact_waits() {
            self.tracker.wait(waits::Wait::CUT_OUT);
        } else {
            self.tracker.memory();
        }
        self.state = 0;
        self.gfx_state_gen = self.gfx_state_gen.wrapping_add(1);
        self.sets[1] = Set::default();
        Some((buffer, at))
    }

    /// Records a dispatch with the state in the context; `indirect`: the card reads the numbers of groups at a title address.
    ///
    /// # Safety
    /// See [`Self::begin`].
    pub(crate) unsafe fn dispatch(&mut self, groups: [u32; 3], indirect: Option<u64>) {
        // SAFETY: the caller's, all the way down.
        unsafe {
            if self.skin.is_some() {
                self.skin_is_over();
            }
            if !self.begin() {
                return;
            }
            self.flush_mesh_batch();
            let pipe = if self.compute_queue { Pipe::Async } else { Pipe::Compute };
            let (bits, before) = self.raised(pipe);
            if pipe == Pipe::Compute && before & engine::SHARED != 0 {
                self.put(at::DRAW_BITS, ctx!(self, at::DRAW_BITS, u64) | engine::SHARED);
            }
            self.note_tables(1, bits);
            self.put(at::WORKED, 1u8);
            self.barriers();
            self.tracker.others();
            let r = self.shared();
            let program: usize = ctx!(self, at::PROGRAM);
            // (A program whose pipeline the engine has not made yet has another number there.)
            let object = if program == 0 || get::<u64>(program + 0x50) & 0x300_0000_0000_0000 == 0x200_0000_0000_0000 { 0 } else { get::<usize>(program + 0x120) };
            let mut made = self.program_of(object).and_then(|p| r.programs.ready(p, false));
            if made.is_none() {
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(pipe, "LEFT OUT (no pipeline)", None, None, None);
                return;
            }
            if let Some(panes) = panes::panes()
                && self.hashes()[0] == Some(panes::RAYS)
            {
                self.one_picture_in_double_glass(panes, pipe);
                if !self.begin() {
                    return;
                }
                made = self.program_of(object).and_then(|p| r.programs.ready(p, false));
            }
            let Some(made) = made else {
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(pipe, "LEFT OUT (no pipeline)", None, None, None);
                return;
            };
            let list = self.list_ref();
            let want_clock = clock::running().is_some_and(|c| c.active() || self.open.as_ref().is_some_and(|o| !o.marks.is_empty()));
            if crash::on()
                && let Some(open) = &mut self.open
            {
                let name = self.program.as_ref().map(|(_, p)| p.names()).unwrap_or_default();
                crash::mark(open, name);
            }
            if want_clock
                && let Some(clock) = clock::running()
            {
                let kind = object as u64;
                if self.last_clock_kind != kind {
                    self.flush_mesh_batch();
                    self.last_clock_kind = kind;
                }
                if let Some(open) = &mut self.open {
                    let program = &self.program;
                    clock.mark(open, kind, || program.as_ref().map(|(_, p)| p.names()).unwrap_or_default());
                }
            }
            if !self.arguments(list, pipe, made, 0) {
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(pipe, "LEFT OUT (arguments)", None, None, None);
                return;
            }
            self.sync_widened_carry_overs(true);
            let list = self.list_ref();
            self.writes_depth(pipe, groups, indirect.is_none());
            let role = self.role();
            if role == Some(Role::Misses) && self.misses_nothing(pipe) {
                self.emit_tracker(list);
                self.reflect_nothing(list, pipe);
                self.worked = true;
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(pipe, "LEFT OUT (no rays)", None, None, None);
                return;
            }
            // More groups than a PC promises (>65,535) go in parts, if the program can tell them apart (`Source::FirstGroupX`).
            let (most, whose) = self.program.as_ref().map_or((1, 0), |(_, p)| (p.parts, p.whose));
            if most > 1 && indirect.is_some() && !made.plan.in_parts() {
                r.why_of("a large dispatch whose program knows of no parts", || made.past().to_string());
            }
            let mut parts = match indirect {
                _ if !made.plan.in_parts() || !parts::enabled() => 1,
                None => groups[0].div_ceil(parts::MOST).max(1),
                Some(_) => most,
            };
            let always_cut = made.plan.in_parts() && parts::always_guard(self.hashes()[0]);
            let cut = indirect.filter(|_| parts > 1 || always_cut).and_then(|address| self.cut(list, address, [parts, whose]));
            if indirect.is_some() && cut.is_none() {
                parts = 1;
            }
            // Fix concurrent exposure histogram clear (`d511f57ab09c0a90`) vs `EXPOSURE_SUMS` race (`recompdev/tequila` f8be5fa3).
            if self.hashes()[0] == Some(waits::EXPOSURE_SUMS) {
                self.tracker.wait(waits::Wait::SUMS);
                self.tally.sums_waits += 1;
            }
            if waits_for_blocks(self.hashes(), true) {
                self.tracker.memory();
            }
            // Wave 13 + Wave 27.3: AMD far-structure V-buffer gather & `RTShadowTrace32*` sun-shadow pre+post full barriers
            // (`LMB bvh.rs`, isolates RDNA 2 RT sun-shadow waves from neighbouring dispatches & separates DRED breadcrumbs).
            let isolate_rt = bisect::amd_gather_barriers() && r.rays.on() && needs_amd_rt_isolation(self.hashes()[0]);
            if isolate_rt {
                self.tracker.memory();
                self.tally.gather_barriers += 1;
            }
            self.emit_tracker(list);
            let began = slow::begins();
            for part in 0..parts {
                if part != 0 || cut.is_some() {
                    self.first_group = part * parts::MOST;
                    if !self.arguments(list, pipe, made, 0) {
                        self.first_group = 0;
                        r.counts.left_out.fetch_add(1, Relaxed);
                        self.write_down(pipe, "LEFT OUT (arguments)", None, None, None);
                        return;
                    }
                }
                match (indirect, &cut) {
                    (None, _) if parts > 1 => list.Dispatch((groups[0] - part * parts::MOST).min(parts::MOST), groups[1], groups[2]),
                    (None, _) => list.Dispatch(groups[0], groups[1], groups[2]),
                    (Some(_), Some((buffer, at))) => {
                        list.ExecuteIndirect(&r.signatures[2], 1, buffer, at + parts::EACH * u64::from(part), None, 0);
                        self.tally.indirect += 1;
                    }
                    (Some(address), None) => {
                        if !self.indirect(list, 2, address) {
                            self.first_group = 0;
                            return;
                        }
                    }
                }
            }
            if isolate_rt {
                self.tracker.memory();
                self.emit_tracker(list);
            }
            self.first_group = 0;
            slow::is_over(began, || format!("to dispatch {} ({pipe:?}, {indirect:x?})", made.past()));
            if listing::on() {
                let mut what = indirect.map_or_else(|| format!("dispatch {} {} {}", groups[0], groups[1], groups[2]), |a| format!("dispatch at {a:#x}"));
                if parts > 1 {
                    what += &format!(" in {parts} parts");
                }
                self.write_down(pipe, &what, indirect.map(|a| (2, a)), Some((made, 0)), None);
            }
            if listing::watches() {
                self.tell_of_writes(pipe, made, &format!("{groups:?} {indirect:x?}"));
            }
            self.worked = true;
            self.tally.dispatches += 1;
            if rr::on() {
                self.tell_of_rays(pipe);
            } else {
                if super::fsr::wants_reactive_capture() {
                    self.tell_of_fsr_reactive(pipe);
                }
                if super::rtao::enabled() {
                    self.tell_of_rtao_camera(pipe);
                }
            }
            if let Some(role) = role {
                self.follow(list, pipe, &made.plan, role);
            }
            if rr::on() {
                self.even_out(pipe);
                self.own_rays(pipe);
            }
            self.smooth(pipe);
            if r.rays.on() && super::rtao::enabled() && self.program.as_ref().and_then(|(_, p)| p.role) == Some(Role::Resolves) {
                self.run_rtao(pipe, &made.plan);
            }
        }
    }

    /// What the dispatch that comes does to depth textures: uses [`layouts::known`] for full-overwrite shaders
    /// (`Writes::All`) AND generalized single-plane UAV detection across bound compute tables (`self.tables[1]`)
    /// Tells [`layouts::Tracker`] which planes of a 2-plane depth texture a known compute dispatch actually writes,
    /// using only the verified [`layouts::known`] allowlist so `Says::Placed` and bindless UAV writes can never be elided.
    ///
    /// # Safety
    /// As [`Self::dispatch`], in front of it.
    #[inline]
    unsafe fn writes_depth(&mut self, pipe: Pipe, groups: [u32; 3], counted: bool) {
        self.tracker.others();
        if !layouts::knows() {
            return;
        }
        let Some((entries, texels)) = self.hashes()[0].and_then(layouts::known) else { return };
        let mut found: Vec<(Arc<Tex>, [Writes; 2])> = Vec::with_capacity(entries.len());
        for &entry in entries {
            // SAFETY: the caller's.
            let Some(Says::Unordered { resource, desc }) = (unsafe { self.says(pipe, 1, entry) }) else { continue };
            let Some(tex) = self.r.textures.get(resource.object).filter(|t| t.twins[0].is_some()) else { continue };
            let Some((_, part)) = tex.view(desc.as_ref(), true) else { continue };
            let all = counted && texels != 0 && [tex.title.width as u32, tex.title.height].iter().zip(groups).all(|(&size, n)| u64::from(n) * u64::from(texels) >= u64::from(size));
            let at = found.iter().position(|f| f.0.id == tex.id).unwrap_or_else(|| {
                found.push((tex, Default::default()));
                found.len() - 1
            });
            found[at].1[part.plane as usize] = if all { Writes::All } else { Writes::Some };
        }
        found.iter().for_each(|(tex, does)| self.tracker.does(tex, *does));
    }

    /// The work of a draw begins: into these targets, and by these programs if that is asked for.
    fn mark_draw(&mut self) {
        if crash::on() {
            let names = self.program.as_ref().map(|(_, p)| p.names()).unwrap_or_default();
            self.crumb(|| format!("draw {names}"));
        }
        if let Some(clock) = clock::running()
            && (clock.active() || self.open.as_ref().is_some_and(|o| !o.marks.is_empty()))
        {
            let mut kind = Sum::default();
            let by_program = clock::wanted() > 1;
            (self.targets_of, by_program.then_some(self.object)).hash(&mut kind);
            let kind = kind.finish() | 1 << 63;
            if self.last_clock_kind != kind {
                self.flush_mesh_batch();
                self.last_clock_kind = kind;
            }
            if let Some(open) = &mut self.open {
                let (bound, program) = (&self.bound, &self.program);
                clock.mark(open, kind, || {
                    let to: Vec<String> = bound.iter().map(|b| b.says()).collect();
                    let names = program.as_ref().filter(|_| by_program).map(|(_, p)| p.names()).unwrap_or_default();
                    format!("draws {names} to [{}]", to.join(" "))
                });
            }
        }
    }

    unsafe fn indirect(&mut self, list: &ID3D12GraphicsCommandList7, kind: usize, address: u64) -> bool {
        const BYTES: [u64; 4] = [16, 20, 12, 12];
        let len = BYTES[kind];
        let r = self.shared();
        let address = r.space.title_address(address);
        let (buffer, at) = match r.space.backed_place(address, len) {
            Some(found) => found,
            None => {
                self.reach("arguments of the card's", address, len);
                let Some(found) = r.space.place(address) else {
                    r.why("arguments of the card's outside the space");
                    return false;
                };
                found
            }
        };
        r.space.note_gpu_read(address, len);
        if let Some(touch) = self.touch() {
            touch.bytes(r.space.va(address), len, false);
        }
        // SAFETY: a live buffer, a signature of ours; the caller's list.
        unsafe { list.ExecuteIndirect(&r.signatures[kind], 1, buffer, at, None, 0) };
        self.tally.indirect += 1;
        true
    }

    /// The list reads bytes of the title's: for [`overlap`].
    pub(super) fn reads_at(&mut self, address: u64, len: u64) {
        if address == 0 || !self.has_touch() {
            return;
        }
        let va = self.r.space.va(address);
        if let Some(touch) = self.touch() {
            touch.bytes(va, len, false);
        }
    }

    /// The card writes there what was asked of it: what its clock says, answers to queries, how large structures are.
    pub(super) fn answers_at(&mut self, address: u64, len: u64) {
        if address == 0 || !self.has_touch() {
            return;
        }
        let va = self.r.space.va(address);
        if let Some(touch) = self.touch() {
            touch.asks = true;
            touch.bytes(va, len, true);
        }
    }

    /// The open list only has the card's clock and the like (`asks`), or only copies.
    fn is_all(&self, asks: bool) -> bool {
        self.open.as_ref().and_then(|o| o.touch.as_deref()).is_some_and(|t| t.is_all(asks))
    }

    /// While the end of a frame runs beside the next one, copies and the card's clock (`asks`) do not mix into one list:
    /// [`overlap::Touch::is_all`].
    ///
    /// # Safety
    /// See [`Self::begin`].
    pub(super) unsafe fn begin_apart(&mut self, asks: bool) -> bool {
        if overlap::live() && self.is_all(!asks) {
            self.end();
        }
        // SAFETY: the caller's.
        unsafe { self.begin() }
    }

    /// Sees to it that memory stands behind bytes named by an address alone, and stamps the granule's
    /// GPU-read epoch so fence-gated direct ReBAR `O_LOCK(MODE_WRITE)` never races an in-flight command list.
    pub(super) fn reach(&self, who: &'static str, address: u64, len: u64) {
        if address != 0 {
            if !self.r.space.backed(address, len)
                && let Err(why) = self.r.space.show(address, len, Wants::Always(who))
            {
                self.r.why_of(&format!("an address without memory: {}", why.split(" at ").next().unwrap_or(&why)), || why.clone());
            }
            self.r.space.note_gpu_read(address, len);
        }
    }

    /// The program of an API object.
    /// Writes a call down, if the frame is ([`listing`]): just behind the call.
    ///
    /// # Safety
    /// As [`Self::draw`].
    unsafe fn write_down(&mut self, pipe: Pipe, call: &str, from: Option<(usize, u64)>, made: Option<(&Made, u32)>, counted: Option<u32>) {
        if !listing::on() {
            return;
        }
        let r = self.shared();
        let list = self.list();
        let mut what = format!(
            "{} {:x} {} {call}",
            match pipe {
                Pipe::Graphics => "G",
                Pipe::Compute => "C",
                Pipe::Async => "A",
            },
            self.ctx,
            self.program.as_ref().map_or_else(|| "?".to_owned(), |(_, p)| p.names()),
        );
        if pipe == Pipe::Graphics {
            let to: Vec<String> = self.bound.iter().map(|b| b.says()).collect();
            what.push_str(&format!(" TO [{}]", to.join(" ")));
        }
        // SAFETY: the caller's.
        unsafe {
            if let (Some((made, quad)), Some(roots)) = (made, pipe.roots(self.ctx)) {
                if pipe == Pipe::Graphics && quad != 0xf {
                    what.push_str(&format!(" QUAD {quad:x}"));
                }
                let n = usize::from(pipe != Pipe::Graphics);
                let (_, _, shader, unordered) = pipe.values();
                let plan = made.plan.clone();
                let looked = self.program.as_ref().is_some_and(|(_, p)| listing::wanted(&p.names()));
                let mut bytes = String::new();
                if looked {
                    for stage in &plan.stages {
                        let views = [("t", &stage.srvs), ("u", &stage.uavs)];
                        let views = views.iter().flat_map(|(l, runs)| runs.iter().flat_map(|run| &run.views).map(move |(_, v)| (*l, v.slot, v.entry)));
                        let plain = stage.cbvs.iter().map(|v| ("b", v.slot, v.entry)).chain(stage.raw_srvs.iter().map(|v| ("r", v.slot, v.entry)));
                        for (letter, slot, entry) in plain.chain(views) {
                            let Some(i) = roots.table_at(slot) else { continue };
                            let record = self.cell(n, i, entry).record;
                            if let Some((address, len)) = r.views.bytes_shown(record) {
                                bytes.push_str(&format!("{letter}{slot}.{entry} at {address:#x}, {len:#x} bytes\n"));
                                bytes.push_str(&r.bytes_at(address, len));
                            }
                        }
                        for (letter, all, (first, count), values) in [("T", &stage.root_srvs, roots.shader, shader), ("U", &stage.root_uavs, roots.unordered, unordered)] {
                            for v in all {
                                let i = v.slot.wrapping_sub(first);
                                let address = if i < count { r.space.title_address(ctx!(self, values + 8 * usize::from(i))) } else { 0 };
                                bytes.push_str(&format!("{letter}{} at {address:#x}\n", v.slot));
                                bytes.push_str(&r.bytes_at(address, LOOKED));
                            }
                        }
                    }
                }
                for stage in &plan.stages {
                    for v in &stage.cbvs {
                        what.push_str(&format!(" b{}.{}={}", v.slot, v.entry, self.of_entry(n, &roots, v.slot, v.entry)));
                    }
                    for v in &stage.raw_srvs {
                        what.push_str(&format!(" r{}.{}={}", v.slot, v.entry, self.of_entry(n, &roots, v.slot, v.entry)));
                    }
                    for (letter, runs) in [("t", &stage.srvs), ("u", &stage.uavs)] {
                        for (_, v) in runs.iter().flat_map(|run| &run.views) {
                            what.push_str(&format!(" {letter}{}.{}={}", v.slot, v.entry, self.of_entry(n, &roots, v.slot, v.entry)));
                        }
                    }
                    for (letter, all, (first, count), values) in [("T", &stage.root_srvs, roots.shader, shader), ("U", &stage.root_uavs, roots.unordered, unordered)] {
                        for v in all {
                            let i = v.slot.wrapping_sub(first);
                            let address = if i < count { r.space.title_address(ctx!(self, values + 8 * usize::from(i))) } else { 0 };
                            what.push_str(&format!(" {letter}{}={address:#x}", v.slot));
                        }
                    }
                    for s in &stage.structures {
                        let at = roots.table_at(s.slot).and_then(|i| self.structure_named(n, i, s.entry)).unwrap_or(0);
                        what.push_str(&format!(" S{}.{}={at:#x}", s.slot, s.entry));
                    }
                }
                // (What a program takes by its number alone, which hand-written ones do: whether it reads or writes there only it knows.)
                for &(slot, entry) in &plan.slot_entries {
                    what.push_str(&format!(" n{slot}.{entry}={}", self.of_entry(n, &roots, slot, entry)));
                }
                if looked {
                    let from: Vec<String> = super::hooks::base().map(engine::callers).unwrap_or_default().iter().map(|at| format!("+{at:x}")).collect();
                    listing::look(&format!("{}.{} {what}\ncalled from {}", self.number, self.calls, from.join(" < ")), &bytes);
                    // Its buffers whole, as they are behind it.
                    let names: String = self.program.as_ref().map(|(_, p)| p.names()).unwrap_or_default().split_whitespace().collect::<Vec<_>>().join("+");
                    for stage in &plan.stages {
                        for (letter, runs) in [("t", &stage.srvs), ("u", &stage.uavs)] {
                            for (_, v) in runs.iter().flat_map(|run| &run.views) {
                                let Some(i) = roots.table_at(v.slot) else { continue };
                                let record = self.cell(n, i, v.entry).record;
                                if let Some((address, len)) = r.views.bytes_shown(record)
                                    && let Some((buffer, at)) = r.space.place(address)
                                {
                                    listing::keep(&list, &r.device, format!("-{names}-{letter}{}.{}.buf", v.slot, v.entry), buffer, at, len);
                                }
                            }
                        }
                    }
                }
            }
            let place = from.and_then(|(kind, address)| r.space.place(r.space.title_address(address)).map(|(b, at)| (kind, b, at)));
            listing::say(self.number, self.calls, what, &list, place, counted);
        }
        self.calls += 1;
    }

    /// Writes down what is neither a draw nor a dispatch.
    fn note(&mut self, what: impl FnOnce() -> String) {
        if listing::on() {
            let list = self.list();
            // SAFETY: the list that is open.
            unsafe { listing::say(self.number, self.calls, format!("- {:x} {}", self.ctx, what()), &list, None, None) };
            self.calls += 1;
        }
    }

    /// Has it logged when the call just recorded writes a texture somebody watches ([`listing::watches`]), or names one by its number alone.
    ///
    /// # Safety
    /// As [`Self::draw`].
    unsafe fn tell_of_writes(&mut self, pipe: Pipe, made: &Made, call: &str) {
        let mut all: Vec<(u32, String)> = Vec::new();
        if pipe == Pipe::Graphics {
            all.extend(self.bound.iter().map(|b| (b.tex.id, "drawn into".to_owned())));
        }
        // SAFETY: the caller's.
        unsafe {
            let Some(roots) = pipe.roots(self.ctx) else { return };
            let n = usize::from(pipe != Pipe::Graphics);
            let plan = made.plan.clone();
            let views = plan.stages.iter().flat_map(|s| &s.uavs).flat_map(|run| &run.views).map(|(_, v)| (v.slot, v.entry, "u"));
            for (slot, entry, how) in views.chain(plan.slot_entries.iter().map(|&(slot, entry)| (slot, entry, "n"))) {
                let says = self.of_entry(n, &roots, slot, entry);
                let number = says.strip_prefix("tex").and_then(|t| t.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok());
                all.extend(number.map(|id| (id, format!("{how}{slot}.{entry}"))));
            }
        }
        let names = || self.program.as_ref().map_or_else(|| "?".to_owned(), |(_, p)| p.names());
        for (id, how) in all.iter().filter(|(id, _)| listing::watched(*id)) {
            tracing::info!("PC renderer: watched: tex{id} {how} in frame {} by {} {call} (list {})", self.r.space.frames(), names(), self.number);
        }
    }

    /// What an entry of a table shows, for people.
    unsafe fn of_entry(&mut self, n: usize, roots: &Roots, slot: u8, entry: u32) -> String {
        let Some(i) = roots.table_at(slot) else { return "no table".into() };
        // SAFETY: the caller's: the record is the engine's, bound now.
        unsafe {
            let c = self.cell(n, i, entry);
            let mut says = self.r.of_record(c.record);
            // (What our slot really shows, where that is not what the record says.)
            if let Some(shown) = self.r.views.shown(c.slot)
                && !says.starts_with(&shown)
            {
                says.push_str(&format!("~{shown}"));
            }
            says
        }
    }

    /// The program of an object of the engine's API. The recorder holds it until the next one is asked for or the segment ends; nobody keeps what
    /// this gives longer than that (another count of it would be another line the threads fight over, see [`Self::shared`]).
    fn program_of<'a>(&mut self, object: usize) -> Option<&'a Program> {
        if object == 0 {
            self.r.counts.not_made.fetch_add(1, Relaxed);
            return None;
        }
        if let Some((o, p)) = self.program
            && o == object
        {
            // SAFETY: `p` stays alive in `self.program_cache` or `self.program_fallback` until replaced or `segment()`.
            return Some(unsafe { &*p.0 });
        }
        // Per-recorder ABA-safe 8-way MRU cache validated via `Programs::words_ptr_of` (zero global `RwLock`, zero `Arc` `LOCK XADD`).
        if let Some(words_ptr) = self.r.programs.words_ptr_of(object) {
            if let Some(raw) = self.program_cache.get(object, words_ptr) {
                self.program = Some((object, ProgramRef(raw)));
                // SAFETY: `p` lives in `self.program_cache` until `segment()` or a later `program_of` miss.
                return Some(unsafe { &*raw });
            }
            match self.r.programs.of(object) {
                Some(p) => {
                    self.program = None;
                    let raw = self.program_cache.insert(object, words_ptr, p);
                    self.program = Some((object, ProgramRef(raw)));
                    // SAFETY: `p` lives in `self.program_cache`.
                    return Some(unsafe { &*raw });
                }
                None => {
                    self.r.why("a pipeline object nobody described");
                    return None;
                }
            }
        }
        match self.r.programs.of(object) {
            Some(p) => {
                self.program = None;
                let raw = Arc::as_ptr(&p);
                self.program_fallback = Some(p);
                self.program = Some((object, ProgramRef(raw)));
                // SAFETY: `p` lives in `self.program_fallback`.
                Some(unsafe { &*raw })
            }
            None => {
                self.r.why("a pipeline object nobody described");
                None
            }
        }
    }

    /// Resolves and caches per-PSO depth/stencil write requirements via lock-free ABA `words_ptr` lookup.
    fn resolve_depth_access(&mut self, api_obj: usize) -> DepthAccess {
        let Some(words_ptr) = self.r.programs.words_ptr_of(api_obj) else {
            return DepthAccess::WRITABLE;
        };
        if let Some(&(cached_ptr, access)) = self.depth_access_cache.get(&api_obj)
            && cached_ptr == words_ptr
        {
            return access;
        }
        let access = super::device::described(api_obj)
            .and_then(|w| super::created::pipeline(&w).ok())
            .and_then(|p| p.graphics.map(|g| DepthAccess::of_desc(&g.depth)))
            .unwrap_or(DepthAccess::WRITABLE);
        if self.depth_access_cache.len() >= 2048 {
            self.depth_access_cache.clear();
        }
        self.depth_access_cache.insert(api_obj, (words_ptr, access));
        access
    }

    /// Allocates or reuses a native PC read-only DSV descriptor slot in this recorder's small DSV heap.
    fn ro_dsv_handle(&mut self, tex: &Tex, words: [u32; 6]) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        let key = (tex.id, words);
        if let Some(&at) = self.ro_dsv_cache.get(&key) {
            return at;
        }
        if self.ro_dsv_next >= RO_DSVS {
            self.ro_dsv_next = 0;
            self.ro_dsv_cache.clear();
            self.bound_rt_handles = None;
            self.gfx_state_gen = self.gfx_state_gen.wrapping_add(1);
        }
        // SAFETY: live CPU-only DSV heap and live depth texture resource.
        let at = unsafe {
            let base = self.ro_dsv_heap.GetCPUDescriptorHandleForHeapStart().ptr;
            let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base + self.ro_dsv_next as usize * self.ro_dsv_step };
            self.r.device.CreateDepthStencilView(&tex.resource, Some(&as_desc::<D3D12_DEPTH_STENCIL_VIEW_DESC, 6>(&words)), at);
            at
        };
        self.ro_dsv_next += 1;
        self.ro_dsv_cache.insert(key, at);
        at
    }

    /// The pipeline of the next draw, and its quad mask. (For how long: see [`Self::program_of`].)
    unsafe fn graphics_program<'a>(&mut self, bits: u64) -> Option<(&'a Made, u32)> {
        // SAFETY: the caller's.
        unsafe {
            let r = self.shared();
            let object = r.engine.graphics_pipeline(self.ctx, bits, self.object);
            self.object = object;
            if object == 0 {
                self.program_of(0)?;
            }
            if ctx!(self, at::PIPELINE_WAIT, u8) == 1 {
                // The engine waits here for its own thread that makes the object.
                while get::<i8>(object + 0x1d) >= 0 && ctx!(self, at::PIPELINE_WAIT, u8) != 0 {
                    std::thread::yield_now();
                }
            }
            let api_obj = get::<usize>(object + 0x38);
            self.depth_access = self.resolve_depth_access(api_obj);
            let p = self.program_of(api_obj)?;
            let quad = engine::quad_pixels(ctx!(self, at::QUAD_MASK), p.samples, p.sample_mask);
            if quad == Some(0) {
                r.counts.masked.fetch_add(1, Relaxed);
                return None;
            }
            let made = r.programs.ready(p, quad.is_some())?;
            Some((made, quad.unwrap_or(0xf)))
        }
    }

    /// Binds the context's targets in writable layouts (used by [`Self::clear`] so `ClearDepthStencilView`
    /// never executes against a read-only promoted DSV / `Layout::DepthRead`).
    pub(crate) unsafe fn bind_targets(&mut self, list: &ID3D12GraphicsCommandList7) -> Result<(), String> {
        // SAFETY: the caller's.
        unsafe { self.bind_targets_with(list, DepthAccess::WRITABLE) }
    }

    /// Binds the context's targets, promoting read-only depth/stencil passes to `Layout::DepthRead` only when
    /// `depth_access` confirms the active draw does not write that plane.
    unsafe fn bind_targets_with(&mut self, list: &ID3D12GraphicsCommandList7, depth_access: DepthAccess) -> Result<(), String> {
        let r = self.shared();
        let count = ctx!(self, at::TARGET_COUNT, u32).min(8);
        let mut views = [0usize; 9];
        let mut colours = 0;
        for (i, v) in views.iter_mut().enumerate().take(count as usize) {
            *v = ctx!(self, at::TARGETS + 8 * i);
            if *v == 0 {
                break;
            }
            colours += 1;
        }
        views[8] = ctx!(self, at::DEPTH);
        let rt_changed = self.targets_of != Some((views, colours));
        let need_upgrade_writable = views[8] != 0
            && ((self.bound_depth_ro.0 && depth_access.writes_depth)
                || (self.bound_depth_ro.1 && depth_access.writes_stencil));
        if rt_changed || need_upgrade_writable {
            let same_depth = self.targets_of.is_some_and(|(old, _)| old[8] != 0 && old[8] == views[8]);
            self.targets_of = None;
            if self.targets.room() {
                // Descriptor heap wrapped back to slot 0: a newly written RTV/DSV can reuse a previously cached CPU handle ptr.
                self.bound_rt_handles = None;
                self.gfx_state_gen = self.gfx_state_gen.wrapping_add(1);
            }
            self.bound.clear();
            let mut handles = [D3D12_CPU_DESCRIPTOR_HANDLE::default(); 8];
            let mut formats = [0; 8];
            for (i, h) in handles.iter_mut().enumerate().take(colours as usize) {
                // SAFETY: a target view the engine has bound.
                let (tex, t) = unsafe { self.targets.get(&r.textures, views[i], false) }?;
                *h = t.at;
                formats[i] = t.format();
                if colours == 1 {
                    super::laid::drawn_into(&tex.title);
                }
                self.bound.extend(t.with(&tex));
            }
            let mut next_ro = (false, false);
            let depth = match views[8] {
                0 => None,
                v => {
                    // SAFETY: as above.
                    let (tex, t) = unsafe { self.targets.get(&r.textures, v, true) }?;
                    if let Some(scratch_dsv) = self.local_shadow.diverted_handle(&tex) {
                        Some(scratch_dsv)
                    } else {
                        let base_at = t.at;
                        let base_ro_d = t.bound.first().is_some_and(|b| b.1 == Layout::DepthRead);
                        let base_ro_s = t.bound.get(1).is_some_and(|b| b.1 == Layout::DepthRead);
                        let base_range = t.bound.first().map(|b| b.0);
                        // Promote writable DSV -> native PC READ_ONLY_DEPTH / READ_ONLY_STENCIL (`Layout::DepthRead`)
                        // on fresh read-only passes (`!same_depth`) or continued read-only depth passes, while
                        // guaranteeing writable `Layout::Depth` whenever `depth_access` writes depth/stencil (incl. `clear()`).
                        let (want_ro_d, want_ro_s) = target_depth_readonly(
                            textures::readonly_depth_enabled(),
                            same_depth,
                            self.bound_depth_ro,
                            (base_ro_d, base_ro_s),
                            tex.planes,
                            depth_access,
                        );
                        let promoted_words = if (want_ro_d != base_ro_d || (tex.planes >= 2 && want_ro_s != base_ro_s))
                            && let Some(range) = base_range
                        {
                            tex.readonly_dsv_words(&range, want_ro_d, want_ro_s)
                        } else {
                            None
                        };
                        if let (Some(dsv_words), Some(range)) = (promoted_words, base_range) {
                            let ro_at = self.ro_dsv_handle(&tex, dsv_words);
                            self.bound.push(Bound {
                                tex: tex.clone(),
                                range: Range { planes: [0, 1], ..range },
                                layout: if want_ro_d { Layout::DepthRead } else { Layout::Depth },
                            });
                            if tex.planes >= 2 {
                                self.bound.push(Bound {
                                    tex: tex.clone(),
                                    range: Range { planes: [1, 1], ..range },
                                    layout: if want_ro_s { Layout::DepthRead } else { Layout::Depth },
                                });
                            }
                            next_ro = (want_ro_d, want_ro_s);
                            self.tally.ro_depth_hits += 1;
                            Some(ro_at)
                        } else {
                            self.bound.extend(t.with(&tex));
                            next_ro = (base_ro_d, base_ro_s);
                            if base_ro_d || base_ro_s {
                                self.tally.ro_depth_hits += 1;
                            } else {
                                self.tally.ro_depth_fallbacks += 1;
                            }
                            Some(base_at)
                        }
                    }
                }
            };
            self.bound_depth_ro = next_ro;
            let mut handle_ptrs = [0usize; 8];
            for i in 0..colours as usize {
                handle_ptrs[i] = handles[i].ptr;
            }
            let next_handles = (colours, handle_ptrs, depth.map(|d| d.ptr));
            if self.bound_rt_handles != Some(next_handles) {
                if !self.mesh_batch.is_empty() {
                    self.tally.mesh_md_state_flushes += 1;
                }
                self.flush_mesh_batch_on(list);
                self.bound_rt_handles = Some(next_handles);
                self.gfx_state_gen = self.gfx_state_gen.wrapping_add(1);
                // SAFETY: descriptors of our own heaps, read during the call.
                unsafe {
                    list.OMSetRenderTargets(colours, (colours != 0).then_some(handles.as_ptr()), false, depth.as_ref().map(std::ptr::from_ref));
                }
            } else {
                self.tally.rt_binds_elided += 1;
            }
            self.targets_of = Some((views, colours));
            if rr::on() || super::rtao::enabled() {
                rr::targets(&formats[..colours as usize], &self.bound, r.space.frames());
            }
        }
        self.tracker.bind(&self.bound);
        Ok(())
    }

    /// The viewport, scissor, factors, vertex and index buffers and the topology of a draw; the draw as the card has to make it.
    unsafe fn fixed_state(&mut self, list: &ID3D12GraphicsCommandList7, made: &Made, work: Work) -> Option<Work> {
        let r = self.shared();
        // SAFETY: the caller's; plain settings on a list of ours, with values on our stack.
        unsafe {
            let viewport: [u32; 6] = ctx!(self, at::VIEWPORT);
            if self.fixed.viewport != Some(viewport) {
                if !self.mesh_batch.is_empty() {
                    self.tally.mesh_md_state_flushes += 1;
                }
                self.flush_mesh_batch_on(list);
                self.fixed.viewport = Some(viewport);
                self.gfx_state_gen = self.gfx_state_gen.wrapping_add(1);
                let [x, y, w, h, from, to] = viewport.map(f32::from_bits);
                list.RSSetViewports(&[D3D12_VIEWPORT { TopLeftX: x, TopLeftY: y, Width: w, Height: h, MinDepth: from, MaxDepth: to }]);
            }
            let [x, y, w, h, ..] = viewport.map(f32::from_bits);
            let scissor = engine::scissor(ctx!(self, at::SCISSOR), [x, y, w, h]);
            if self.fixed.scissor != Some(scissor) {
                if !self.mesh_batch.is_empty() {
                    self.tally.mesh_md_state_flushes += 1;
                }
                self.flush_mesh_batch_on(list);
                self.fixed.scissor = Some(scissor);
                self.gfx_state_gen = self.gfx_state_gen.wrapping_add(1);
                let [left, top, right, bottom] = scissor;
                list.RSSetScissorRects(&[RECT { left, top, right, bottom }]);
            }
            let elide = state_elide_enabled();
            if !elide || made.uses_blend_factor {
                let blend: [u32; 4] = ctx!(self, at::BLEND_FACTOR);
                if self.fixed.blend != Some(blend) {
                    if !self.mesh_batch.is_empty() {
                        self.tally.mesh_md_state_flushes += 1;
                    }
                    self.flush_mesh_batch_on(list);
                    self.fixed.blend = Some(blend);
                    self.gfx_state_gen = self.gfx_state_gen.wrapping_add(1);
                    list.OMSetBlendFactor(Some(&blend.map(f32::from_bits)));
                }
            } else {
                self.tally.state_elided += 1;
            }
            if !elide || made.uses_stencil {
                let stencil = (ctx!(self, at::STENCIL, u32) & 0xff) as u8;
                if self.fixed.stencil != Some(stencil) {
                    if !self.mesh_batch.is_empty() {
                        self.tally.mesh_md_state_flushes += 1;
                    }
                    self.flush_mesh_batch_on(list);
                    self.fixed.stencil = Some(stencil);
                    self.gfx_state_gen = self.gfx_state_gen.wrapping_add(1);
                    list.OMSetStencilRef(u32::from(stencil));
                }
            } else {
                self.tally.state_elided += 1;
            }
            if !elide || made.uses_depth_bounds {
                let bounds = r.engine.depth_bounds(self.ctx).map(f32::to_bits);
                if self.fixed.bounds != Some(bounds) {
                    if !self.mesh_batch.is_empty() {
                        self.tally.mesh_md_state_flushes += 1;
                    }
                    self.flush_mesh_batch_on(list);
                    self.fixed.bounds = Some(bounds);
                    self.gfx_state_gen = self.gfx_state_gen.wrapping_add(1);
                    list.OMSetDepthBounds(f32::from_bits(bounds[0]), f32::from_bits(bounds[1]));
                }
            } else {
                self.tally.state_elided += 1;
            }
            if let Work::Groups { .. } | Work::Indirect { kind: 3, .. } = work {
                return Some(work);
            }
            if !elide || made.has_inputs {
                self.vertex_buffers(list);
            } else {
                self.tally.vb_lookups_elided += 1;
            }
            let topology: u8 = ctx!(self, at::TOPOLOGY);
            let (card, work) = match (topology, work) {
                (engine::RECTANGLES, w) => (4, rectangles(made.rectangles, w).or_else(|| why(&r, "rectangles drawn in a way we cannot"))?),
                (engine::FAN | engine::QUADS, Work::Vertices { count, instances, first }) => {
                    let (object, count) =
                        if topology == engine::FAN { (r.engine.fan_indices, (count * 3).saturating_sub(6)) } else { (r.engine.quad_indices, count * 6 / 4) };
                    self.index_buffer(list, get::<usize>(object));
                    (4, Work::Indices { count, instances, first: 0, base: first as i32 })
                }
                (engine::FAN | engine::QUADS, _) => why(&r, "fans or quads with indices of their own")?,
                (1..=5, w) => (i32::from(topology), w),
                _ => why(&r, &format!("topology {topology}"))?,
            };
            if self.fixed.topology != Some(card) {
                if !self.mesh_batch.is_empty() {
                    self.tally.mesh_md_state_flushes += 1;
                }
                self.flush_mesh_batch_on(list);
                self.fixed.topology = Some(card);
                self.gfx_state_gen = self.gfx_state_gen.wrapping_add(1);
                list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY(card));
            }
            if matches!(work, Work::Indices { .. } | Work::Indirect { kind: 1, .. }) && !matches!(topology, engine::FAN | engine::QUADS) {
                self.index_buffer(list, ctx!(self, at::INDEX));
            }
            Some(work)
        }
    }

    unsafe fn index_buffer(&mut self, list: &ID3D12GraphicsCommandList7, object: usize) {
        // SAFETY: the caller's: an index buffer object of the engine's, or none.
        unsafe {
            let elide = state_elide_enabled();
            let (raw_key, set) = if object == 0 {
                if elide && self.index_raw == Some((0, 0, 0, 0)) {
                    self.tally.ib_lookups_elided += 1;
                    return;
                }
                ((0, 0, 0, 0), (0, 0, false))
            } else {
                let (raw_addr, count, stride) = (get::<u64>(object + 0x38), get::<u32>(object + 8), u32::from(get::<u16>(object + 0xc)) & 0xfff);
                let raw_key = (object, raw_addr, count, stride);
                if can_elide_raw_binding(elide, self.index_raw == Some(raw_key), self.has_touch()) {
                    self.tally.ib_lookups_elided += 1;
                    return;
                }
                let address = self.r.space.title_address(raw_addr);
                self.reach("indices", address, u64::from(count) * u64::from(stride));
                self.reads_at(address, u64::from(count) * u64::from(stride));
                (raw_key, (self.r.space.va(address), count * stride, stride == 4))
            };
            self.index_raw = Some(raw_key);
            if self.fixed.index != Some(set) {
                if !self.mesh_batch.is_empty() {
                    self.tally.mesh_md_state_flushes += 1;
                }
                self.flush_mesh_batch_on(list);
                self.fixed.index = Some(set);
                self.gfx_state_gen = self.gfx_state_gen.wrapping_add(1);
                let view = D3D12_INDEX_BUFFER_VIEW {
                    BufferLocation: set.0,
                    SizeInBytes: set.1,
                    Format: if set.2 { DXGI_FORMAT_R32_UINT } else { DXGI_FORMAT_R16_UINT },
                };
                list.IASetIndexBuffer((set.0 != 0).then_some(&raw const view));
            }
        }
    }

    unsafe fn vertex_buffers(&mut self, list: &ID3D12GraphicsCommandList7) {
        let count = ctx!(self, at::VERTEX_COUNT, u32).min(16) as usize;
        let mut objects = [0usize; 16];
        let mut places = [0u64; 16];
        let mut raw_addrs = [0u64; 16];
        for i in 0..count {
            let object: usize = ctx!(self, at::VERTEX + 8 * i);
            objects[i] = object;
            if object != 0 {
                places[i] = ctx!(self, at::VERTEX_PLACE + 8 * i);
                // SAFETY: the caller's: a live vertex buffer object of the engine's.
                raw_addrs[i] = unsafe { get::<u64>(object + 0x38) };
            }
        }
        let raw_key = (count, objects, places, raw_addrs);
        if can_elide_raw_binding(state_elide_enabled(), self.vertex_raw == Some(raw_key), self.has_touch()) {
            self.tally.vb_lookups_elided += 1;
            return;
        }
        let mut views = [D3D12_VERTEX_BUFFER_VIEW::default(); 16];
        let mut n = 0;
        for i in 0..count {
            let object = objects[i];
            // (Places with nothing in them are left out and the rest moves up, as the engine does it.)
            if object == 0 {
                continue;
            }
            let place = places[i];
            let (offset, step) = (place >> 32, place as u32);
            // SAFETY: the caller's: a vertex buffer object of the engine's.
            let (elements, stride) = unsafe { (get::<u32>(object + 8), u32::from(get::<u16>(object + 0xc)) & 0xfff) };
            let bytes = u64::from(stride) * u64::from(elements);
            let address = self.r.space.title_address(raw_addrs[i]) + offset;
            self.reach("vertices", address, bytes.saturating_sub(offset).max(1));
            self.reads_at(address, bytes.saturating_sub(offset));
            views[n] = D3D12_VERTEX_BUFFER_VIEW {
                BufferLocation: self.r.space.va(address),
                SizeInBytes: bytes.saturating_sub(offset) as u32,
                StrideInBytes: step,
            };
            n += 1;
        }
        self.vertex_raw = Some(raw_key);
        if self.vertices != views[..n] {
            if !self.mesh_batch.is_empty() {
                self.tally.mesh_md_state_flushes += 1;
            }
            self.flush_mesh_batch_on(list);
            self.vertices.clear();
            self.vertices.extend_from_slice(&views[..n]);
            self.gfx_state_gen = self.gfx_state_gen.wrapping_add(1);
            // (What lies in places behind them is not read.)
            if n != 0 {
                // SAFETY: views on our stack.
                unsafe { list.IASetVertexBuffers(0, Some(&views[..n])) };
            }
        }
    }

    /// Sets a pipeline, its root signature and everything its plan names. `false`: it cannot run.
    unsafe fn arguments(&mut self, list: &ID3D12GraphicsCommandList7, pipe: Pipe, made: &Made, quad: u32) -> bool {
        let Some(signature) = made.signature.as_ref() else { return false };
        // Settled PSO fast-path (`VCRR 48552a0`): avoid `Box<State>` pointer chase when the settled PSO is already bound.
        let settled = made.settled_raw();
        let state_raw = if settled != 0 {
            settled
        } else {
            let Some(state) = made.state() else { return false };
            state.as_raw() as usize
        };
        let n = usize::from(pipe != Pipe::Graphics);
        // SAFETY: the caller's.
        let Some(roots) = (unsafe { pipe.roots(self.ctx) }) else {
            self.r.why("a draw or dispatch without the engine's layout");
            return false;
        };
        let needs_tables = made.uses_any_table
            || self.program.as_ref().is_some_and(|(_, p)| p.role.is_some())
            || listing::on()
            || listing::watches();
        if needs_tables {
            for i in 0..4 {
                // SAFETY: the caller's.
                unsafe { self.table(pipe, n, i, &roots) };
            }
        } else {
            // Clear any dirty cached table so post-dispatch/draw hooks (`says`, `seen`) never observe stale `run`/`cells`
            // pointers from an earlier command list or earlier frame when `uses_any_table` skipped eager table decode.
            for t in &mut self.tables[n] {
                if t.dirty && (t.run != NONE || !t.cells.is_empty()) {
                    t.none();
                }
            }
        }
        // SAFETY: the caller's.
        if made.has_structures && self.r.rays.waits() && unsafe { self.traces_unbuilt(n, &roots, &made.plan) } {
            return false;
        }
        // SAFETY: objects that live as long as the pipelines do; a list of ours.
        unsafe {
            if self.state != state_raw {
                if !self.mesh_batch.is_empty() {
                    self.tally.mesh_md_state_flushes += 1;
                }
                self.flush_mesh_batch_on(list);
                self.state = state_raw;
                self.gfx_state_gen = self.gfx_state_gen.wrapping_add(1);
                made.set(list);
            }
            if self.sets[n].signature != signature.as_raw() as usize {
                if n == 0 {
                    if !self.mesh_batch.is_empty() {
                        self.tally.mesh_md_state_flushes += 1;
                    }
                    self.flush_mesh_batch_on(list);
                    self.gfx_state_gen = self.gfx_state_gen.wrapping_add(1);
                }
                self.sets[n].anew(signature.as_raw() as usize);
                self.tally.rs_switches += 1;
                if n == 0 { list.SetGraphicsRootSignature(signature) } else { list.SetComputeRootSignature(signature) }
            } else {
                self.tally.rs_elided += 1;
            }
        }
        let plan = &made.plan;
        if let Some(param) = plan.system
            && !self.sets[n].system
        {
            self.sets[n].system = true;
            let value = self.r.views.card(SYSTEM).ptr;
            self.set(list, n, param, Kind::Views, value);
        }
        for (stage_no, stage) in plan.stages.iter().enumerate() {
            // SAFETY: the caller's.
            unsafe { self.stage(list, pipe, n, &roots, plan, stage_no as u32, stage, quad) };
        }
        true
    }

    #[inline]
    fn set(&mut self, list: &ID3D12GraphicsCommandList7, n: usize, param: u32, kind: Kind, value: u64) {
        let bit = 1u64 << param;
        let set = &mut self.sets[n];
        if set.valid & bit != 0 && set.values[param as usize] == value {
            return;
        }
        if n == 0 {
            if !self.mesh_batch.is_empty() {
                self.tally.mesh_md_state_flushes += 1;
            }
            self.flush_mesh_batch_on(list);
            self.gfx_state_gen = self.gfx_state_gen.wrapping_add(1);
        }
        let set = &mut self.sets[n];
        set.valid |= bit;
        set.values[param as usize] = value;
        let handle = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: value };
        // SAFETY: a parameter of the root signature in place, of this kind (the plan is made with it), and a value for it.
        unsafe {
            match (n, kind) {
                (0, Kind::Constants) => list.SetGraphicsRootConstantBufferView(param, value),
                (0, Kind::Shader) => list.SetGraphicsRootShaderResourceView(param, value),
                (0, Kind::Unordered) => list.SetGraphicsRootUnorderedAccessView(param, value),
                (0, Kind::Views) => list.SetGraphicsRootDescriptorTable(param, handle),
                (_, Kind::Constants) => list.SetComputeRootConstantBufferView(param, value),
                (_, Kind::Shader) => list.SetComputeRootShaderResourceView(param, value),
                (_, Kind::Unordered) => list.SetComputeRootUnorderedAccessView(param, value),
                (_, Kind::Views) => list.SetComputeRootDescriptorTable(param, handle),
            }
        }
    }

    /// Brings table `i` of a pipe up to date: a ready one of the engine's, or the entries of what is bound to the engine's slots now.
    unsafe fn table(&mut self, pipe: Pipe, n: usize, i: usize, roots: &Roots) {
        let Some(layout) = roots.layout(i) else {
            self.tables[n][i].none();
            return;
        };
        let ready: u64 = ctx!(self, pipe.values().0 + 8 * i);
        let r = self.shared();
        let t = &mut self.tables[n][i];
        if !t.dirty && t.stamp != 0 && t.layout == layout.address() && t.ready == ready {
            return;
        }
        (t.dirty, t.layout, t.ready) = (false, layout.address(), ready);
        t.words.clear();
        t.cells.clear();
        if ready != 0 {
            // SAFETY: variables of the engine's.
            let (first, delta) = unsafe { (get::<u64>(r.engine.views), get::<u64>(r.engine.views_delta)) };
            let slot = ready.wrapping_sub(delta).wrapping_sub(first) / 32;
            if slot < u64::from(TITLE) {
                (t.run, t.stamp) = (slot as u32, 1 << 40 | slot);
                self.tally.ready += 1;
                return;
            }
            r.why("a ready table outside the engine's heap");
        }
        self.stamps += 1;
        (t.run, t.stamp) = (NONE, 2 << 40 | self.stamps);
        // SAFETY: the caller's; a layout of the engine's.
        unsafe {
            let size = layout.size();
            t.cells.resize(size as usize, EMPTY);
            if ready != 0 {
                return;
            }
            let (counts, mut lines) = layout.lines();
            for (kind, count) in counts.into_iter().enumerate() {
                for line in lines.by_ref().take(count) {
                    let record = r.engine.record(self.ctx, pipe, kind, line);
                    if let Some(c) = t.cells.get_mut(line.entry as usize) {
                        *c = Cell { record, known: false, ..EMPTY };
                    }
                }
            }
        }
        self.tally.tables += 1;
    }

    /// The persistent place of a record of the engine's, if it has one.
    fn persistent(&self, record: u64) -> Option<u32> {
        // SAFETY: a variable of the engine's.
        let first = unsafe { get::<u64>(self.r.engine.views) };
        let place = record.wrapping_sub(first) / 32;
        (place < u64::from(TITLE)).then_some(place as u32)
    }

    /// The entry of a table, looked up.
    unsafe fn cell(&mut self, n: usize, i: usize, entry: u32) -> Cell {
        let t = &self.tables[n][i];
        if t.run != NONE {
            let place = t.run + entry;
            if place >= TITLE {
                return EMPTY;
            }
            // SAFETY: a variable of the engine's.
            let record = unsafe { get::<u64>(self.r.engine.views) } + 32 * u64::from(place);
            let slot = self.r.views.of(place);
            return Cell { record, slot, short: 0, va: self.r.views.va(slot), len: 0, known: true };
        }
        let Some(&c) = t.cells.get(entry as usize) else { return EMPTY };
        if c.known {
            return c;
        }
        // SAFETY: the caller's: a record the engine wrote.
        let c = unsafe { self.look_up(c.record) };
        self.tables[n][i].cells[entry as usize] = c;
        c
    }

    unsafe fn look_up(&mut self, record: u64) -> Cell {
        if record == 0 {
            return EMPTY;
        }
        let r = self.shared();
        if let Some(place) = self.persistent(record) {
            let slot = r.views.of(place);
            return Cell { record, slot, short: 0, va: r.views.va(slot), len: 0, known: true };
        }
        // Made for this draw. Constants stand whole in their record.
        // SAFETY: the caller's: 32 bytes the engine wrote.
        let words = unsafe { get::<Words>(record as usize) };
        let constants = super::records::constants_of(&words);
        let bytes = match constants {
            // (Constants of nothing have no bytes: the card's address of the title's nought is unmapped, and reading it loses the card; `Clancy 63ea79b`.)
            Some((address, size)) => (address != 0 && size != 0).then_some((address, u64::from(size))),
            None => match r.views.raw_view_of(&words) {
                RawView::Buffer(v) => {
                    let raw = (v.form == super::decode::Form::Raw && !v.unordered)
                        .then(|| (v.address + u64::from(v.shift), v.bytes() - u64::from(v.shift)));
                    self.last_view = Some((record, v));
                    raw
                }
                RawView::Other => {
                    // SAFETY: the caller's: a record the engine wrote.
                    unsafe { r.views.raw_bytes(record) }
                }
                RawView::None => None,
            },
        };
        match bytes {
            Some((address, len)) => {
                let address = r.space.title_address(address);
                let (short, va) = match r.space.known_bytes(address, len) {
                    Some((va, short)) => (if short != 0 { short_word(short) } else { 0 }, va),
                    None => {
                        self.reach("a view of bytes", address, len);
                        // Only real constant buffers allocate `Second` low-address mappings; transient raw SRVs use
                        // lock-free `short_if_known` (falling back to our cached `buf_views` descriptor slot) so
                        // multi-megabyte streaming/geometry buffers never exhaust `Second` or trigger extra tile maps.
                        let short = if address % 16 == 0 {
                            let s = if constants.is_some() {
                                r.space.short(address, len)
                            } else {
                                r.space.short_if_known(address, len)
                            };
                            s.map_or(0, short_word)
                        } else {
                            0
                        };
                        (short, r.space.va(address))
                    }
                };
                if short == 0 && constants.is_some() {
                    // SAFETY: bytes the card would read.
                    if let Some((va, short)) = unsafe { self.copy_constants(address, len as u32) } {
                        return Cell { record, slot: NONE, short: short_word(short), va, len: 0, known: true };
                    }
                    r.why_of("constants of a draw the programs cannot name", || format!("{len} bytes at {address:#x}"));
                }
                let raw_len = if constants.is_some() { 0 } else { len.min(u32::MAX as u64) as u32 };
                Cell { record, slot: NONE, short, va, len: raw_len, known: true }
            }
            None => Cell { record, slot: NONE, short: 0, va: 0, len: 0, known: true },
        }
    }

    /// The view in the slot is about to be read, by work that may be done only once: a texture that is on its way is waited for ([`Views::bring`]).
    /// (Entries a program names itself, nearly all of them the engine's own. What it looks up by numbers of its material comes when it comes.)
    #[inline]
    fn bring(&self, slot: u32) {
        if self.r.views.is_coming(slot) {
            self.r.views.bring(slot);
        }
    }

    /// The slot with the view of an entry, made now if it is a draw's own.
    unsafe fn slot_of(&mut self, n: usize, i: usize, entry: u32) -> u32 {
        // Ready tables are a run of persistent records: their slot is known without making a Cell
        // (which would also read the record and its card address, neither needed here).
        let run = self.tables[n][i].run;
        if run != NONE {
            let place = run + entry;
            if place >= TITLE {
                return NULL;
            }
            let slot = self.r.views.of(place);
            if slot != NONE {
                return slot;
            }
        }
        self.last_view = None;
        // SAFETY: the caller's.
        let c = unsafe { self.cell(n, i, entry) };
        // SAFETY: `c` is the cell of this entry, and `last_view` (if any) is the view `cell` just decoded for it.
        unsafe { self.slot_of_cell(n, i, entry, c) }
    }

    /// The slot of an entry whose cell is already looked up. A ready table resolves its place anew, as [`Self::slot_of`] did (its
    /// persistent place may borrow another's slot); one put together for the draw reuses `c` and the view its lookup decoded.
    unsafe fn slot_after_cell(&mut self, n: usize, i: usize, entry: u32, c: Cell) -> u32 {
        let run = self.tables[n][i].run;
        if run != NONE {
            let place = run + entry;
            if place >= TITLE {
                return NULL;
            }
            let slot = self.r.views.of(place);
            if slot != NONE {
                return slot;
            }
            self.last_view = None;
            // SAFETY: the caller's.
            let c = unsafe { self.cell(n, i, entry) };
            // SAFETY: the cell was just looked up for this entry.
            return unsafe { self.slot_of_cell(n, i, entry, c) };
        }
        if c.slot != NONE {
            return c.slot;
        }
        // SAFETY: the caller's cell and the view its lookup may have decoded.
        unsafe { self.slot_of_cell(n, i, entry, c) }
    }

    /// The slot with the view of an entry whose cell is already looked up. `last_view`, when set, is the buffer view that
    /// lookup just decoded for `c`, so it is used instead of decoding the record a second time.
    unsafe fn slot_of_cell(&mut self, n: usize, i: usize, entry: u32, c: Cell) -> u32 {
        if c.slot != NONE {
            return c.slot;
        }
        // SAFETY: the engine's record of this draw.
        let slot = unsafe {
            match if c.record != 0 && c.va != 0 { Views::constants_at(c.record) } else { None } {
                Some((_, size)) if size != 0 => {
                    let va = if c.va % 256 == 0 { c.va } else { self.beside(n, i, entry).map_or(0, |(va, _)| va) };
                    self.ring_cbv_slot(va, size)
                }
                _ => {
                    if let Some((record, v)) = self.last_view.take()
                        && record == c.record
                    {
                        // Cache only read-only SRV buffer views whose backing cannot relocate mid-frame (`!may_go`).
                        let key = (!v.unordered && buf_view_cache_enabled() && !self.r.space.may_go(v.address)).then(|| BufViewKey::of(&v));
                        if let Some(key) = key
                            && let Some(&cached) = self.buf_views.get(&key)
                        {
                            self.tally.views_reused += 1;
                            cached
                        } else {
                            let slot = self.ring_slots(1);
                            self.r.views.buffer_ring(slot, &v);
                            if let Some(key) = key
                                && self.buf_views.len() < 4096
                            {
                                self.buf_views.insert(key, slot);
                            }
                            slot
                        }
                    } else {
                        let slot = self.ring_slots(1);
                        self.r.views.transient(slot, c.record);
                        slot
                    }
                }
            }
        };
        if let Some(cell) = self.tables[n][i].cells.get_mut(entry as usize) {
            cell.slot = slot;
            if cell.va == 0 {
                cell.va = self.r.views.va(slot);
            }
        }
        slot
    }

    /// The program reads an entry's bytes, which lie at `va` on the card.
    unsafe fn reads_bytes(&mut self, n: usize, i: usize, entry: u32, va: u64) {
        // SAFETY: the caller's.
        let c = unsafe { self.cell(n, i, entry) };
        let views = &self.shared().views;
        let len = if c.slot != NONE { views.bytes_in(c.slot).1 } else { c.len.into() };
        if let Some(touch) = self.touch() {
            touch.bytes(va, len, false);
        }
    }

    /// The card's address of an entry's bytes (0: it has none).
    unsafe fn bytes_of(&mut self, n: usize, i: usize, entry: u32) -> u64 {
        // Ready tables: only the slot's card address is needed, not a whole Cell.
        let run = self.tables[n][i].run;
        if run != NONE {
            let place = run + entry;
            if place >= TITLE {
                return 0;
            }
            let slot = self.r.views.of(place);
            if slot != NONE {
                return self.r.views.va(slot);
            }
        }
        // SAFETY: the caller's.
        unsafe {
            let c = self.cell(n, i, entry);
            if c.va == 0 && c.slot == NONE {
                let slot = self.slot_of(n, i, entry);
                return self.r.views.va(slot);
            }
            c.va
        }
    }

    /// How many bytes of constants an entry says it has (a constant view's most, where it is a view of another kind that says nothing of it).
    unsafe fn constants_end(&mut self, n: usize, i: usize, entry: u32) -> u32 {
        // SAFETY: the caller's: a record the engine wrote.
        unsafe {
            let record = self.cell(n, i, entry).record;
            if record == 0 {
                return 65536;
            }
            let says = Views::constants_at(record).map(|(_, size)| u64::from(size));
            says.or_else(|| self.r.views.raw_bytes(record).map(|(_, bytes)| bytes)).map_or(65536, |bytes| bytes.min(65536) as u32)
        }
    }

    /// The card's address of a copy of an entry's constants that begins on 256 bytes, made once a list, and their size. (Blocks of constants in
    /// the game's files begin on 16 bytes, which a card of a PC does not take as constants.) `None`: they are no constants, or have no memory.
    unsafe fn beside(&mut self, n: usize, i: usize, entry: u32) -> Option<(u64, u32)> {
        // SAFETY: the caller's: a record the engine wrote, and bytes the card would read.
        unsafe {
            let record = self.cell(n, i, entry).record;
            if record == 0 {
                return None;
            }
            let (address, size) = Views::constants_at(record)?;
            let (va, _) = self.copy_constants(self.r.space.title_address(address), size)?;
            Some((va, size.min(65536)))
        }
    }

    /// A copy of constants of the title's on a multiple of 256 bytes: its address on the card, and the short one. It serves until their memory
    /// is written again ([`Kept`]); where nobody sees that it is one of this list's, in the tables' buffer. `None`: they have no memory.
    unsafe fn copy_constants(&mut self, address: u64, size: u32) -> Option<(u64, u64)> {
        let size = size.min(65536);
        if let Some(&found) = self.beside.get(&(address, size)) {
            return Some(found);
        }
        // SAFETY: the caller's: bytes the card would read.
        if let Some(found) = unsafe { self.r.kept.get(address, size) } {
            self.beside.insert((address, size), found);
            return Some(found);
        }
        let (at, to) = self.room(u64::from(size), 256);
        // SAFETY: the caller's: bytes the card would read; the room is this long.
        if !unsafe { self.r.space.read(address, to.cast(), u64::from(size)) } {
            return None;
        }
        self.tally.beside += 1;
        self.tally.beside_bytes += u64::from(size);
        let t = &self.r.views.tables;
        let found = (t.va + at, t.short + at);
        self.beside.insert((address, size), found);
        Some(found)
    }

    /// Invalidates cached ring descriptor slots if either the indexed ring (`blocks.over`) or Tier-3 table ring
    /// (`table_blocks.over`) wrapped while in-flight/intra-frame blocks were still live.
    #[inline]
    fn sync_ring_wrap(&mut self) {
        let over = self.r.views.blocks.over.load(Relaxed);
        if self.ring_over.0 != over {
            self.ring_over.0 = over;
            self.copies.clear();
            self.buf_views.clear();
            self.ring_cbv_views.clear();
            self.last_ring_cbv = (0, 0, NONE);
            self.nothing_cbv_slot = NONE;
            if self.r.views.table_blocks.is_none() {
                self.cbv_views.clear();
                self.last_cbv = (0, 0, NONE);
            }
        }
        if let Some(tb) = self.r.views.table_blocks.as_ref() {
            let tover = tb.over.load(Relaxed);
            if self.ring_over.1 != tover {
                self.ring_over.1 = tover;
                self.cbv_views.clear();
                self.last_cbv = (0, 0, NONE);
            }
        }
    }

    /// `count` slots of the ring in a row.
    fn ring_slots(&mut self, count: u32) -> u32 {
        debug_assert!(count <= BLOCK);
        if self.ring.1 + count > BLOCK {
            let taken = self.r.views.blocks.take();
            self.sync_ring_wrap();
            self.ring = (taken, 0);
        }
        let slot = Views::ring_slot(self.ring.0, self.ring.1);
        self.ring.1 += count;
        slot
    }

    /// Per-list deduplicated indexed-ring CBV slot for `(va, size)` (`VCRR 3fc6a13` `ConstRawSrvCache`).
    fn ring_cbv_slot(&mut self, va: u64, size: u32) -> u32 {
        let size = size.min(65536).next_multiple_of(256);
        if va != 0 && buf_view_cache_enabled() {
            if self.last_ring_cbv.0 == va && self.last_ring_cbv.1 == size && self.last_ring_cbv.2 != NONE {
                self.tally.cbv_views_reused += 1;
                return self.last_ring_cbv.2;
            }
            if let Some(&cached) = self.ring_cbv_views.get(&(va, size)) {
                self.tally.cbv_views_reused += 1;
                self.last_ring_cbv = (va, size, cached);
                return cached;
            }
            let slot = self.ring_slots(1);
            self.r.views.copied(slot, va, size);
            if self.ring_cbv_views.len() < 4096 {
                self.ring_cbv_views.insert((va, size), slot);
            }
            self.last_ring_cbv = (va, size, slot);
            return slot;
        }
        let slot = self.ring_slots(1);
        self.r.views.copied(slot, va, size);
        slot
    }

    /// Frame-local indexed-ring CBV slot over immutable zero-filled `r.nothing` (`256 B`).
    fn nothing_cbv_slot(&mut self) -> u32 {
        if self.nothing_cbv_slot != NONE && buf_view_cache_enabled() {
            self.tally.cbv_views_reused += 1;
            return self.nothing_cbv_slot;
        }
        let slot = self.ring_slots(1);
        let va = self.r.nothing.va;
        self.r.views.copied(slot, va, 256);
        self.nothing_cbv_slot = slot;
        slot
    }

    /// `count` slots of the direct root-descriptor-table ring in a row (Tier-3 `>= SLOTS` region when
    /// available, keeping the `< 999_999` indexed ring free for shader-heap-indexed transient views;
    /// falls back to [`Self::ring_slots`] on Tier 1/2).
    fn table_ring_slots(&mut self, count: u32) -> u32 {
        debug_assert!(count <= BLOCK);
        if !bisect::tier3_table_ring() {
            return self.ring_slots(count);
        }
        let Some(blocks) = self.r.views.table_blocks.as_ref() else {
            return self.ring_slots(count);
        };
        if self.table_ring.1 + count > BLOCK {
            let taken = blocks.take();
            self.sync_ring_wrap();
            self.table_ring = (taken, 0);
        }
        let slot = Views::table_ring_slot(self.table_ring.0, self.table_ring.1);
        self.table_ring.1 += count;
        slot
    }

    /// Room in the tables' buffer: its place there and where to write.
    fn room(&mut self, bytes: u64, align: u64) -> (u64, *mut u32) {
        debug_assert!(bytes <= PIECE);
        let mut at = self.piece.1.next_multiple_of(align);
        if at + bytes > PIECE {
            self.piece.0 = WORDS + self.r.pieces.take() * PIECE;
            at = 0;
        }
        self.piece.1 = at + bytes;
        let place = self.piece.0 + at;
        (place, (self.r.views.tables.cpu + place as usize) as *mut u32)
    }

    /// A program is given the whole table. The views it takes by their numbers are among `numbers`; of all others it can only read bytes.
    /// `copies`: the entries whose numbers are those of copies.
    unsafe fn looks_up(&mut self, n: usize, i: usize, whose: usize, numbers: [&[(u8, u32)]; 2], copies: &[(u32, u32)]) {
        let (stamp, run, count) = (self.tables[n][i].stamp, self.tables[n][i].run, self.tables[n][i].cells.len() as u32);
        let Some(touch) = self.touch() else { return };
        if !touch.stamps.insert((stamp, whose)) {
            return;
        }
        let program = touch.program;
        let r = self.shared();
        let notes = |touch: &mut Touch, entry: u32, slot: u32| {
            let [number, half] = numbers.map(|all| all.binary_search_by_key(&entry, |a| a.1).is_ok());
            let named = number || half;
            let by = if half { By::Half(program) } else { By::Word(program) };
            match r.views.texture_in(slot) {
                _ if copies.iter().any(|c| c.0 == entry) => {}
                0 => {
                    let (va, len, unordered) = r.views.bytes_in(slot);
                    touch.bytes(va, len, unordered && named);
                }
                texture if named => touch.reads(texture, by),
                _ => {}
            }
        };
        if run != NONE {
            // SAFETY: the caller's; a layout of the engine's.
            let said = u32::from(unsafe { get::<u16>(self.tables[n][i].layout + 8) });
            let Some(touch) = self.touch() else { return };
            // (One the engine has made ready, with as many views as it likes.)
            touch.looks_up |= said == 0;
            for entry in (0..said).take_while(|entry| run + entry < TITLE) {
                notes(touch, entry, r.views.of(run + entry));
            }
            return;
        }
        for e in 0..count {
            // SAFETY: the caller's.
            let c = unsafe { self.cell(n, i, e) };
            let slot = if c.slot != NONE || c.record == 0 || c.len != 0 || c.va != 0 { c.slot } else { unsafe { self.slot_of(n, i, e) } };
            let Some(touch) = self.touch() else { return };
            if slot == NONE {
                touch.bytes(c.va, c.len.into(), false);
                continue;
            }
            notes(touch, e, slot);
        }
    }

    /// Where the words of table `i` lie in the tables' buffer, for a program that wants them so.
    ///
    /// Most programs take a word with a short address as well as a slot's number. `plan` names the entries it takes as a number only, and
    /// `halves` those it wants shown another way: a table with such an entry gets words of its own.
    #[expect(clippy::too_many_arguments, reason = "all of it is the call's")]
    unsafe fn words(&mut self, n: usize, i: usize, title_slot: u8, packed: bool, plan: &Plan, stage_no: u32, halves: &[(u8, u32)]) -> u64 {
        let r = self.shared();
        let of_table = |all: &[(u8, u32)]| -> (usize, usize) {
            let from = all.partition_point(|&(s, _)| s < title_slot);
            (from, all[from..].partition_point(|&(s, _)| s == title_slot) + from)
        };
        let ((s0, s1), (h0, h1)) = (of_table(&plan.slot_entries), of_table(halves));
        let (numbers, halves) = (&plan.slot_entries[s0..s1], &halves[h0..h1]);
        if n == 1 {
            for &(_, e) in numbers {
                // SAFETY: the caller's.
                let slot = unsafe { self.slot_of(n, i, e) };
                self.bring(slot);
            }
        }
        let run = self.tables[n][i].run;
        // Entries that show a copy, and in which slots.
        let mut copies: Vec<(u32, u32)> = Vec::new();
        if let Some(program) = self.touch().map(|t| t.program) {
            let is_measures = program == overlap::MEASURES;
            if (!self.known.1.is_empty() && overlap::live()) || is_measures {
                for &(_, e) in numbers.iter().filter(|&&(_, e)| e != u32::MAX && halves.binary_search(&(title_slot, e)).is_err()) {
                    // SAFETY: the caller's.
                    unsafe {
                        let slot = self.slot_of(n, i, e);
                        let (texture, record) = (r.views.texture_in(slot), self.cell(n, i, e).record);
                        if texture != 0
                            && !self.known.1.is_empty()
                            && overlap::live()
                            && let Some((to, instead)) = self.copy_for(program, texture, record)
                            && let Some(touch) = self.touch()
                        {
                            touch.instead.push(instead);
                            copies.push((e, to));
                        } else if texture == 0 && is_measures {
                            let (va, len, unordered) = r.views.bytes_in(slot);
                            if unordered && len == 16 && r.views.shift(slot) == 0 {
                                if let Some(touch) = self.touch() {
                                    touch.bytes(va, len, true);
                                }
                                if let Some(to) = self.measures(record, va, 0) {
                                    copies.push((e, to));
                                }
                            }
                        }
                    }
                }
            }
            // SAFETY: the caller's.
            unsafe { self.looks_up(n, i, std::ptr::from_ref(plan) as usize, [numbers, halves], &copies) };
        }
        // SAFETY: `r.engine.views` and persistent records `[0..TITLE)` live as long as the renderer.
        let views_first = unsafe { get::<u64>(r.engine.views) };
        let special = if run != NONE {
            !halves.is_empty()
                || numbers.iter().any(|&(_, e)| {
                    let place = run + e;
                    if place >= TITLE {
                        return false;
                    }
                    let slot = r.views.of(place);
                    if r.views.is_short(slot) {
                        return true;
                    }
                    let (va, len, _) = r.views.bytes_in(slot);
                    if va % 256 != 0 {
                        // Off-256B constant block (`len == 0`) with `short == 0`: must copy via `beside() + ring_cbv_slot()`.
                        return len == 0;
                    }
                    // Engine null-constants sentinel (`va == 0`, `len == 0`, `texture == 0`, `short == 0`) written as
                    // `Views::null(_, 4)` (`0xd0000000`): must substitute `nothing_cbv_slot()` so AMD RDNA 2 `cbufferLoadLegacy`
                    // reads `[0, 0, 0, 0]` instead of Null Image SRV descriptor-type bits (`[0x08082f2f, ...]`).
                    va == 0
                        && len == 0
                        && r.views.texture_in(slot) == 0
                        && views_first != 0
                        && unsafe { r.engine.no_constants((views_first + 32 * u64::from(place)) as usize) }
                })
        } else {
            !halves.is_empty() || !numbers.is_empty()
        };
        if run != NONE && !special && copies.is_empty() {
            return Views::table(run, packed);
        }
        // (Words without special entries are the same for every program: they are made once a table.)
        let (of_plan, stage, slot) = if special { (std::ptr::from_ref(plan) as usize, stage_no, title_slot) } else { (0, 0, 0) };
        let key = WordsKey { packed, plan: of_plan, stage, slot };
        if copies.is_empty()
            && let Some(&(_, at)) = self.tables[n][i].words.iter().find(|w| w.0 == key)
        {
            return at;
        }
        // SAFETY: the caller's.
        unsafe {
            let last = numbers.last().into_iter().chain(halves.last()).map(|e| e.1 + 1).max().unwrap_or(0);
            let count = if run != NONE {
                self.tally.ready_copied += 1;
                let said = u32::from(get::<u16>(self.tables[n][i].layout + 8));
                if said == 0 { UNSAID.max(last) } else { said.max(last) }
            } else {
                self.tables[n][i].cells.len() as u32
            };
            // (Looked up first: a view made on the way takes room of the ring, not of the words.)
            let mut words = std::mem::take(&mut self.word_scratch);
            words.clear();
            if words.capacity() < count as usize {
                words.reserve(count as usize);
            }
            if halves.is_empty() && numbers.is_empty() && copies.is_empty() {
                if run != NONE {
                    r.views.persistent_words_run(run, count, packed, &mut words);
                } else {
                    let mut batch = [0u32; RECORD_BATCH];
                    let mut batch_len = 0usize;
                    for e in 0..count {
                        let c = self.tables[n][i].cells[e as usize];
                        if !c.known {
                            if c.record == 0 {
                                if batch_len != 0 {
                                    r.views.persistent_words_batch(&batch[..batch_len], packed, &mut words);
                                    batch_len = 0;
                                }
                                words.push(NULL);
                                continue;
                            }
                            let place = c.record.wrapping_sub(views_first) / 32;
                            if views_first != 0 && place < u64::from(TITLE) {
                                // Fast path (~85%+ of table entries): batch up to 32 persistent lookups (`VCRR 3fc6a13`).
                                batch[batch_len] = place as u32;
                                batch_len += 1;
                                if batch_len == RECORD_BATCH {
                                    r.views.persistent_words_batch(&batch, packed, &mut words);
                                    batch_len = 0;
                                }
                                continue;
                            }
                        }
                        if batch_len != 0 {
                            r.views.persistent_words_batch(&batch[..batch_len], packed, &mut words);
                            batch_len = 0;
                        }
                        self.last_view = None;
                        let c = if c.known { c } else { self.cell(n, i, e) };
                        let word = if c.short != 0 {
                            c.short
                        } else {
                            let slot = self.slot_after_cell(n, i, e, c);
                            r.views.word(slot, packed)
                        };
                        words.push(word);
                    }
                    if batch_len != 0 {
                        r.views.persistent_words_batch(&batch[..batch_len], packed, &mut words);
                    }
                }
            } else {
                // Both lists are sorted: one cursor each replaces a binary search for every entry.
                let (mut ni, mut hi) = (0usize, 0usize);
                for e in 0..count {
                    while ni < numbers.len() && numbers[ni].1 < e {
                        ni += 1;
                    }
                    while hi < halves.len() && halves[hi].1 < e {
                        hi += 1;
                    }
                    let half = hi < halves.len() && halves[hi].1 == e;
                    let number = ni < numbers.len() && numbers[ni].1 == e;
                    if !half && !number && copies.is_empty() {
                        if run != NONE {
                            let place = run + e;
                            words.push(if place < TITLE { r.views.persistent_word(place, packed) } else { NULL });
                            continue;
                        }
                        let c = self.tables[n][i].cells[e as usize];
                        if !c.known {
                            if c.record == 0 {
                                words.push(NULL);
                                continue;
                            }
                            let place = c.record.wrapping_sub(views_first) / 32;
                            if views_first != 0 && place < u64::from(TITLE) {
                                words.push(r.views.persistent_word(place as u32, packed));
                                continue;
                            }
                        }
                    }
                    self.last_view = None;
                    let c = self.cell(n, i, e);
                    let word = if let Some(&(_, to)) = copies.iter().find(|c| c.0 == e) {
                        r.views.slot_word(to, packed)
                    } else if half {
                        let twin = self.ring_slots(1);
                        if c.record != 0 && r.views.twin(twin, c.record) {
                            r.views.slot_word(twin, packed)
                        } else {
                            let slot = self.slot_after_cell(n, i, e, c);
                            r.views.slot_word(slot, packed)
                        }
                    } else if number {
                        let copy = if c.va % 256 != 0 { self.beside(n, i, e) } else { None };
                        if let Some((va, size)) = copy {
                            self.ring_cbv_slot(va, size)
                        } else if c.va == 0 && c.record != 0 && r.engine.no_constants(c.record as usize) {
                            // On AMD RDNA 2, indexing a null Texture2D SRV slot (`views.null(_, 4)`) as `ConstantBuffer<T>`
                            // via `ResourceDescriptorHeap[idx]` reads non-zero descriptor bits (`1`) instead of `0`; bind a
                            // real zero-filled CBV over `r.nothing.va` for the engine's null-constants sentinel!
                            self.nothing_cbv_slot()
                        } else {
                            let slot = self.slot_after_cell(n, i, e, c);
                            r.views.slot_word(slot, packed)
                        }
                    } else if c.short != 0 {
                        c.short
                    } else {
                        let slot = self.slot_after_cell(n, i, e, c);
                        r.views.word(slot, packed)
                    };
                    words.push(word);
                }
            }
            let (at, to) = self.room(u64::from(count.max(1)) * 4, 16);
            std::ptr::copy_nonoverlapping(words.as_ptr(), to, words.len());
            self.word_scratch = words;
            self.tally.table_words += u64::from(count);
            if copies.is_empty() {
                self.tables[n][i].words.push((key, at));
            }
            at
        }
    }

    /// Sets what one program of a pipeline wants.
    #[expect(clippy::too_many_arguments, reason = "all of it is the draw's")]
    unsafe fn stage(&mut self, list: &ID3D12GraphicsCommandList7, pipe: Pipe, n: usize, roots: &Roots, plan: &Plan, stage_no: u32, stage: &StagePlan, quad: u32) {
        let r = self.shared();
        let nothing = r.nothing.va;
        let (_, constants, shader, unordered) = pipe.values();
        // SAFETY: the caller's, all the way down.
        unsafe {
            let mut shifts = 0u32;
            let has_touch = self.has_touch();
            for v in &stage.raw_srvs {
                let table_idx = roots.table_at(v.slot);
                let va = match table_idx {
                    Some(i) => self.bytes_of(n, i, v.entry),
                    None => 0,
                };
                if va != 0 && has_touch && let Some(i) = table_idx {
                    self.reads_bytes(n, i, v.entry, va);
                }
                shifts |= ((va % 16 / 4) as u32) << (2 * v.shift_index);
                self.set(list, n, v.param, Kind::Shader, if va == 0 { nothing } else { va & !15 });
            }
            if !stage.structures.is_empty()
                && let Some(open) = &mut self.open
            {
                open.traces = true;
            }
            for v in &stage.structures {
                let at = roots.table_at(v.slot).map_or(r.rays.nothing, |i| self.structure_of(n, i, v.entry));
                self.set(list, n, v.param, Kind::Shader, at);
                if let Some(param) = v.places {
                    let places = r.rays.beside(at).map_or(nothing, |place| r.rays.pool() + place);
                    self.set(list, n, param, Kind::Unordered, places);
                }
            }
            if let Some(param) = stage.pool {
                self.set(list, n, param, Kind::Unordered, r.rays.pool());
            }
            for v in &stage.cbvs {
                let table_idx = roots.table_at(v.slot);
                let (va, copied) = match table_idx {
                    Some(i) => match self.bytes_of(n, i, v.entry) {
                        va if va % 256 == 0 => (va, None),
                        _ => self.beside(n, i, v.entry).map_or((0, None), |(va, size)| (va, Some(size))),
                    },
                    None => (0, None),
                };
                if va == 0 {
                    let c = table_idx.map(|i| self.cell(n, i, v.entry)).filter(|c| c.record != 0);
                    let says = c.and_then(|c| Views::constants_at(c.record));
                    // (The engine has records that say there are none.)
                    if !matches!(says, Some((0, _) | (_, 0))) && !c.is_some_and(|c| r.engine.no_constants(c.record as usize)) {
                        r.why_of("a program's constants that are nowhere", || format!("entry {} of table {}: {:?} says {}", v.entry, v.slot, c.map(|c| (c.slot, c.short)), r.of_record(c.map_or(0, |c| c.record))));
                    }
                }
                if v.bounded {
                    let size = match table_idx {
                        Some(i) if va != 0 => copied.unwrap_or_else(|| self.constants_end(n, i, v.entry)),
                        _ => 0,
                    };
                    let (va, size) = if size == 0 { (nothing, 256) } else { (va, size) };
                    let slot = if buf_view_cache_enabled() {
                        if self.last_cbv.0 == va && self.last_cbv.1 == size && self.last_cbv.2 != NONE {
                            self.tally.cbv_views_reused += 1;
                            self.last_cbv.2
                        } else if let Some(&cached) = self.cbv_views.get(&(va, size)) {
                            self.tally.cbv_views_reused += 1;
                            self.last_cbv = (va, size, cached);
                            cached
                        } else {
                            let slot = self.table_ring_slots(1);
                            r.views.copied(slot, va, size);
                            if self.cbv_views.len() < 4096 {
                                self.cbv_views.insert((va, size), slot);
                            }
                            self.last_cbv = (va, size, slot);
                            slot
                        }
                    } else {
                        let slot = self.table_ring_slots(1);
                        r.views.copied(slot, va, size);
                        slot
                    };
                    self.set(list, n, v.param, Kind::Views, r.views.card(slot).ptr);
                    continue;
                }
                let cbv_va = if va == 0 { nothing } else { va };
                if n == 0 && self.mesh_capturing {
                    if (self.mesh_consts_len as usize) < MAX_CONST_BLOCKS && !self.mesh_consts_multi {
                        let idx = self.mesh_consts_len as usize;
                        self.mesh_consts[idx] = ConstBlock::view(v.param, &[], cbv_va);
                        self.mesh_consts_len += 1;
                        continue;
                    }
                    self.abort_mesh_const_capture(list);
                } else if n == 0 && self.mesh_batch.has_deferred_constants() {
                    self.flush_mesh_batch_on(list);
                }
                self.set(list, n, v.param, Kind::Constants, cbv_va);
            }
            for (all, (first, count), values, kind) in
                [(&stage.root_srvs, roots.shader, shader, Kind::Shader), (&stage.root_uavs, roots.unordered, unordered, Kind::Unordered)]
            {
                for v in all {
                    let i = v.slot.wrapping_sub(first);
                    let mut va = 0;
                    if i < count {
                        let address = r.space.title_address(ctx!(self, values + 8 * usize::from(i)));
                        self.reach("a root address", address, 4);
                        va = r.space.va(address);
                        if let Some(touch) = self.touch() {
                            touch.bytes(va, overlap::UNSAID, matches!(kind, Kind::Unordered));
                        }
                    }
                    self.set(list, n, v.param, kind, if va == 0 { nothing } else { va });
                }
            }
            if !stage.root_cbvs.is_empty() {
                r.why("a root constant view of the title's");
                stage.root_cbvs.iter().for_each(|v| self.set(list, n, v.param, Kind::Constants, nothing));
            }
            for (run, unordered) in stage.srvs.iter().map(|r| (r, false)).chain(stage.uavs.iter().map(|r| (r, true))) {
                let (slot, of_run) = self.run(n, roots, run, &stage.halves, unordered);
                shifts |= of_run;
                self.set(list, n, run.param, Kind::Views, r.views.card(slot).ptr);
            }
            for s in &stage.samplers {
                // (All of them name the engine's sampler heap itself, by number.)
                if s.slot != 0xff {
                    r.why("samplers out of a table");
                }
                self.set(list, n, s.param, Kind::Views, r.views.sampler_card(s.first).ptr);
            }
            let Some(w) = &stage.words else { return };
            let mut words = [0u32; 64];
            for &(i, from) in &w.from {
                let word = match from {
                    Source::Constant { dword, .. } => ctx!(self, constants + 4 * dword as usize),
                    Source::Table { slot, packed } => match roots.table_at(slot) {
                        Some(i) => (self.words(n, i, slot, packed, plan, stage_no, &stage.halves) * 8) as u32,
                        None => {
                            r.why("a program wants a table the engine's layout does not have");
                            0
                        }
                    },
                    Source::Zero => 0,
                    Source::FirstGroupX => self.first_group,
                    Source::Address { slot, entry, high } => {
                        let at = guarded_structure_address(
                            roots.table_at(slot).and_then(|i| self.structure_named(n, i, entry)),
                            |at| r.rays.holds(at),
                            |at| r.rays.traced(at).is_ok(),
                        );
                        if high { (at >> 32) as u32 } else { at as u32 }
                    }
                    Source::QuadMask => quad,
                    Source::RawShifts => shifts,
                    Source::Other(what) => {
                        r.why(&format!("a program wants a word of kind {what:#x}"));
                        0
                    }
                };
                if let Some(to) = words.get_mut(i as usize) {
                    *to = word;
                }
            }
            let words = &words[..(w.count as usize).min(64)];
            match w.at {
                WordsAt::Constants { param } => {
                    if n == 0 && self.mesh_capturing {
                        if (self.mesh_consts_len as usize) < MAX_CONST_BLOCKS && !self.mesh_consts_multi {
                            let idx = self.mesh_consts_len as usize;
                            self.mesh_consts[idx] = ConstBlock::new(param, words);
                            self.mesh_consts_len += 1;
                            return;
                        }
                        self.abort_mesh_const_capture(list);
                    } else if n == 0 && self.mesh_batch.has_deferred_constants() {
                        // A pending direct mesh batch holds deferred root-constant writes that will overwrite
                        // `param` on flush; flush first so `sets[0].blocks` is invalidated before `has()` checks it!
                        self.flush_mesh_batch_on(list);
                    }
                    if self.sets[n].has(param, words) {
                        return;
                    }
                    if n == 0 {
                        if !self.mesh_batch.is_empty() {
                            self.tally.mesh_md_state_flushes += 1;
                        }
                        self.flush_mesh_batch_on(list);
                        self.gfx_state_gen = self.gfx_state_gen.wrapping_add(1);
                        list.SetGraphicsRoot32BitConstants(param, words.len() as u32, words.as_ptr().cast(), 0);
                    } else {
                        list.SetComputeRoot32BitConstants(param, words.len() as u32, words.as_ptr().cast(), 0);
                    }
                }
                WordsAt::View { param } => {
                    if n == 0 && self.mesh_capturing {
                        if (self.mesh_consts_len as usize) < MAX_CONST_BLOCKS && !self.mesh_consts_multi {
                            let idx = self.mesh_consts_len as usize;
                            let va = if let Some(reused) = self.mesh_batch.matching_view_va(idx, param, words) {
                                reused
                            } else {
                                let (at, to) = self.room(256, 256);
                                std::ptr::copy_nonoverlapping(words.as_ptr(), to, words.len());
                                r.views.tables.va + at
                            };
                            self.mesh_consts[idx] = ConstBlock::view(param, words, va);
                            self.mesh_consts_len += 1;
                            return;
                        }
                        self.abort_mesh_const_capture(list);
                    } else if n == 0 && self.mesh_batch.has_deferred_constants() {
                        self.flush_mesh_batch_on(list);
                    }
                    if self.sets[n].has(param, words) {
                        return;
                    }
                    let (at, to) = self.room(256, 256);
                    std::ptr::copy_nonoverlapping(words.as_ptr(), to, words.len());
                    self.set(list, n, param, Kind::Constants, r.views.tables.va + at);
                }
            }
        }
    }

    /// The first of the slots with a run of views: the view's own where it is one, else copies in the ring. And the bits of
    /// [`Source::RawShifts`] that belong to the raw views among them: their descriptors begin on 16 bytes, the program adds the rest.
    ///
    /// (What came of a run is not kept by its tables: that answered 15 of 1000 in 326 runs of players, and a place that names another slot, a
    /// shift that changed or other slots of the same tables all have to be in such a key. Ported from Darner `0bc3f781`, GPL-3.0-or-later.)
    unsafe fn run(&mut self, n: usize, roots: &Roots, run: &Run, halves: &[(u8, u32)], unordered: bool) -> (u32, u32) {
        let mut given = Vec::new();
        // SAFETY: the caller's.
        let (first, shifts) = unsafe { self.run_of(n, roots, run, halves, unordered, &mut given) };
        if !given.is_empty() {
            let r = self.shared();
            for (place, g) in &mut given {
                g.at = r.views.place(first + *place);
                g.write_twin_if_buffer(&r.device);
            }
            if let Some(touch) = self.touch() {
                touch.instead.extend(given.into_iter().map(|g| g.1));
            }
        }
        if unordered {
            let r = self.shared();
            if let Some(later) = self.touch().filter(|t| t.program == overlap::MEASURES).and_then(|t| t.later.as_mut()) {
                later.at = r.views.place(first + later.place);
            }
        }
        (first, shifts)
    }

    unsafe fn run_of(&mut self, n: usize, roots: &Roots, run: &Run, halves: &[(u8, u32)], unordered: bool, given: &mut Vec<(u32, overlap::Instead)>) -> (u32, u32) {
        let r = self.shared();
        let has_touch = self.has_touch();
        let shift = |v: &super::plan::TableView, slot: u32| if v.shift_index < 16 { r.views.shift(slot) << (2 * v.shift_index) } else { 0 };
        // SAFETY: the caller's.
        unsafe {
            if let (1, [(0, v)]) = (run.count, &run.views[..])
                && (halves.is_empty() || halves.binary_search(&(v.slot, v.entry)).is_err())
            {
                return match roots.table_at(v.slot) {
                    Some(i) => {
                        let mut slot = self.slot_of(n, i, v.entry);
                        self.bring(slot);
                        if has_touch {
                            let record = self.cell(n, i, v.entry).record;
                            slot = self.sees(slot, record, unordered, 0, true, given);
                        }
                        (slot, shift(v, slot))
                    }
                    None => (NULL, 0),
                };
            }
            /// Nearly all runs are shorter: those take no memory of the heap's.
            const SHORT: usize = 64;
            let (mut few, mut many);
            let from: &mut [u32] = if run.count as usize <= SHORT {
                few = [NULL; SHORT];
                &mut few[..run.count as usize]
            } else {
                many = vec![NULL; run.count as usize];
                &mut many
            };
            let mut shifts = 0;
            let mut has_later = false;
            for (place, v) in &run.views {
                let Some(i) = roots.table_at(v.slot) else { continue };
                let mut slot = self.slot_of(n, i, v.entry);
                self.bring(slot);
                if !halves.is_empty() && halves.binary_search(&(v.slot, v.entry)).is_ok() {
                    let (twin, record) = (self.ring_slots(1), self.cell(n, i, v.entry).record);
                    if record != 0 && r.views.twin(twin, record) {
                        slot = twin;
                    }
                }
                if has_touch {
                    let record = self.cell(n, i, v.entry).record;
                    slot = self.sees(slot, record, unordered, *place as u32, false, given);
                    if unordered && self.open.as_ref().and_then(|o| o.touch.as_deref()).is_some_and(|t| t.program == overlap::MEASURES && t.later.is_some()) {
                        has_later = true;
                    }
                }
                if let Some(f) = from.get_mut(*place as usize) {
                    *f = slot;
                }
                shifts |= shift(v, slot);
            }
            let own_slots = !given.is_empty() || has_later;
            if !own_slots && from.windows(2).all(|w| w[1] == w[0] + 1) {
                self.tally.runs_in_place += 1;
                return (from[0], shifts);
            }
            if !own_slots
                && let Some(first) = self.copies.get(from)
            {
                self.tally.runs_again += 1;
                return (first, shifts);
            }
            let first = self.table_ring_slots(run.count);
            r.views.copy_run(first, &from);
            self.tally.runs += 1;
            if !own_slots {
                self.copies.insert(from, first);
            }
            (first, shifts)
        }
    }
}

/// Computes whether a bound DSV's `(depth, stencil)` planes should be promoted to native PC read-only
/// (`Layout::DepthRead`), preventing mid-pass `Depth -> DepthRead` thrashing while guaranteeing writable
/// promotion whenever `depth_access` writes depth/stencil (including `Recorder::clear()`).
#[inline]
fn target_depth_readonly(
    enabled: bool,
    same_depth: bool,
    prev_ro: (bool, bool),
    base_ro: (bool, bool),
    planes: u32,
    depth_access: DepthAccess,
) -> (bool, bool) {
    let want_ro_d = base_ro.0 || (enabled && (!same_depth || prev_ro.0) && !depth_access.writes_depth);
    let want_ro_s = planes >= 2 && (base_ro.1 || (enabled && (!same_depth || prev_ro.1) && !depth_access.writes_stencil));
    (want_ro_d, want_ro_s)
}

/// Validates a ray-tracing structure address before passing it to a shader as 64-bit root words (`Source::Address`):
/// only an address inside [`Rays::holds`] that [`Rays::traced`] accepts (built, top-level, not retired) is forwarded;
/// any unheld, unbuilt, or stale VA is zeroed so a shader can never walk an invalid RT address.
fn guarded_structure_address(at: Option<u64>, holds: impl FnOnce(u64) -> bool, traced: impl FnOnce(u64) -> bool) -> u64 {
    at.filter(|&at| holds(at) && traced(at)).unwrap_or(0)
}

/// Counts why and gives nothing.
fn why<T>(r: &Renderer, why: &str) -> Option<T> {
    r.why(why);
    None
}

/// A list of rectangles as the pipeline draws them.
fn rectangles(how: Rectangles, work: Work) -> Option<Work> {
    match (how, work) {
        (Rectangles::GeometryStage, w) => Some(w),
        (Rectangles::Itself, Work::Vertices { count, instances, first }) => Some(Work::Vertices { count: 2 * count, instances, first: 2 * first }),
        _ => None,
    }
}

#[cfg(test)]
#[path = "recorder_tests.rs"]
mod tests;

#[cfg(test)]
mod wave5k_tests {
    use super::super::decode::{BufferView, Form};
    use super::{BufViewKey, Inbox, Said, guarded_structure_address};

    #[test]
    fn source_address_guard_zeroes_unheld_and_unbuilt_vas() {
        let tlas = 0x0000_0040_0001_0000u64;
        let stale = 0x0000_0001_6ff2_c000u64;
        assert_eq!(guarded_structure_address(None, |_| true, |_| true), 0);
        assert_eq!(guarded_structure_address(Some(stale), |_| false, |_| true), 0, "unheld VA outside RTAS arena must be zeroed");
        assert_eq!(guarded_structure_address(Some(tlas), |_| true, |_| false), 0, "unbuilt/BLAS/retired VA must be zeroed");
        assert_eq!(guarded_structure_address(Some(tlas), |_| true, |_| true), tlas, "valid held traced TLAS VA passes through");
    }

    #[test]
    fn inbox_take_skips_empty_and_drains_put_items() {
        let inbox = Inbox::default();
        let mut out = Vec::new();
        inbox.take(&mut out);
        assert!(out.is_empty());
        inbox.put([Said::Memory, Said::First { object: 0x100, range: [1, 2, 3], written: true }]);
        inbox.take(&mut out);
        assert_eq!(out, [Said::Memory, Said::First { object: 0x100, range: [1, 2, 3], written: true }]);
        out.clear();
        inbox.take(&mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn transient_buf_view_key_distinguishes_raw_typed_and_geometry_fields() {
        let raw = BufferView { unordered: false, form: Form::Raw, address: 0x1000, count: 64, shift: 4, stride: 1 };
        let typed = BufferView { unordered: false, form: Form::Typed { format: 2, texel: 16 }, address: 0x1000, count: 64, shift: 4, stride: 1 };
        let diff_shift = BufferView { shift: 8, ..raw };
        let diff_count = BufferView { count: 128, ..raw };
        let diff_stride = BufferView { stride: 16, ..raw };
        let k_raw = BufViewKey::of(&raw);
        assert_eq!(k_raw.form, 0);
        assert_ne!(k_raw, BufViewKey::of(&typed));
        assert_ne!(k_raw, BufViewKey::of(&diff_shift));
        assert_ne!(k_raw, BufViewKey::of(&diff_count));
        assert_ne!(k_raw, BufViewKey::of(&diff_stride));
        assert_eq!(k_raw, BufViewKey::of(&raw));
    }

    #[test]
    fn waiting_decodes_exact_global_and_buffer_enhanced_barriers() {
        use super::super::engine::block;
        use super::super::waits::Wait;
        use super::waiting;
        use windows::Win32::Graphics::Direct3D12::*;

        let mut blk = vec![0u8; block::GROUP_ROOM + 16];
        let base = blk.as_mut_ptr() as usize;
        // 1 global barrier (16B): COMPUTE UAV -> ALL_SHADING|INDIRECT SRV|INDIRECT_ARG (`Wait::WINDOWS`).
        let globals: [[u32; 4]; 1] = [[
            D3D12_BARRIER_SYNC_COMPUTE_SHADING.0 as u32,
            (D3D12_BARRIER_SYNC_ALL_SHADING.0 | D3D12_BARRIER_SYNC_EXECUTE_INDIRECT.0) as u32,
            D3D12_BARRIER_ACCESS_UNORDERED_ACCESS.0 as u32,
            (D3D12_BARRIER_ACCESS_SHADER_RESOURCE.0 | D3D12_BARRIER_ACCESS_INDIRECT_ARGUMENT.0) as u32,
        ]];
        // 2 buffer barriers (40B each): first is COMPUTE UAV -> COMPUTE UAV|SRV (`Wait::SUMS`), second is pure read-to-read (skipped!).
        let mut bufs = [0u8; 80];
        let b0: [u32; 4] = [
            D3D12_BARRIER_SYNC_COMPUTE_SHADING.0 as u32,
            D3D12_BARRIER_SYNC_COMPUTE_SHADING.0 as u32,
            D3D12_BARRIER_ACCESS_UNORDERED_ACCESS.0 as u32,
            (D3D12_BARRIER_ACCESS_UNORDERED_ACCESS.0 | D3D12_BARRIER_ACCESS_SHADER_RESOURCE.0) as u32,
        ];
        let b1: [u32; 4] = [
            D3D12_BARRIER_SYNC_PIXEL_SHADING.0 as u32,
            D3D12_BARRIER_SYNC_COMPUTE_SHADING.0 as u32,
            D3D12_BARRIER_ACCESS_SHADER_RESOURCE.0 as u32,
            D3D12_BARRIER_ACCESS_CONSTANT_BUFFER.0 as u32,
        ];
        // SAFETY: local aligned stack buffers.
        unsafe {
            (bufs.as_mut_ptr() as *mut [u32; 4]).write_unaligned(b0);
            (bufs.as_mut_ptr().add(40) as *mut [u32; 4]).write_unaligned(b1);
            // Group 0: kind=0 (GLOBAL), count=1
            let g0 = (base + block::GROUPS) as *mut u8;
            (g0 as *mut u32).write_unaligned(0);
            (g0.add(4) as *mut u32).write_unaligned(1);
            (g0.add(8) as *mut usize).write_unaligned(globals.as_ptr() as usize);
            // Group 1: kind=2 (BUFFER), count=2
            let g1 = (base + block::GROUPS + 16) as *mut u8;
            (g1 as *mut u32).write_unaligned(2);
            (g1.add(4) as *mut u32).write_unaligned(2);
            (g1.add(8) as *mut usize).write_unaligned(bufs.as_ptr() as usize);
            ((base + block::GROUP_COUNT) as *mut u32).write_unaligned(2);
        }
        let mut said = Vec::new();
        // SAFETY: `blk` holds the complete barrier group layout.
        unsafe { waiting(base, &mut said) };
        assert_eq!(said, [Said::Wait(Wait::WINDOWS), Said::Wait(Wait::SUMS)]);
    }

    #[test]
    fn state_elide_kill_switch_and_8bit_stencil_cache() {
        use super::{Fixed, parse_state_elide};
        assert!(parse_state_elide(None));
        assert!(parse_state_elide(Some("1")));
        assert!(parse_state_elide(Some("on")));
        assert!(!parse_state_elide(Some("0")));
        assert!(!parse_state_elide(Some("off")));
        assert!(!parse_state_elide(Some("FALSE")));

        // Verify Fixed::stencil stores u8 so upper 24 garbage bits never force redundant OMSetStencilRef calls.
        let mut f = Fixed::default();
        let a = (0xDEAD_BE05u32 & 0xff) as u8;
        let b = (0xCAFE_BA05u32 & 0xff) as u8;
        f.stencil = Some(a);
        assert_eq!(f.stencil, Some(b));
    }

    #[test]
    fn wave12_raw_binding_elision_respects_kill_switch_and_overlap_touch() {
        use super::can_elide_raw_binding;
        assert!(can_elide_raw_binding(true, true, false));
        assert!(!can_elide_raw_binding(false, true, false), "DARNER_STATE_ELIDE=0 must disable VB/IB raw-key elision");
        assert!(!can_elide_raw_binding(true, false, false), "mismatched raw key must not elide");
        assert!(!can_elide_raw_binding(true, true, true), "active overlap touch must never skip reads_at");
        assert!(!can_elide_raw_binding(false, true, true));
    }

    #[test]
    fn wave13_far_gather_hash_matcher_identifies_both_amd_gather_shaders() {
        use super::{
            IRRADIANCE_GATHER_WITH_FAR, PRIMARY_GATHER_WITH_FAR, is_copy_dest_layout, is_far_gather,
            is_resolve_dest_layout, is_target_layout, is_uav_layout, needs_amd_rt_isolation,
        };
        assert!(is_far_gather(Some(PRIMARY_GATHER_WITH_FAR)));
        assert!(is_far_gather(Some(IRRADIANCE_GATHER_WITH_FAR)));
        assert!(!is_far_gather(Some(0x1234)));
        assert!(!is_far_gather(None));

        assert!(needs_amd_rt_isolation(Some(PRIMARY_GATHER_WITH_FAR)));
        assert!(needs_amd_rt_isolation(Some(IRRADIANCE_GATHER_WITH_FAR)));
        for h in super::super::leaves::SUN_SHADOW_SHADERS {
            assert!(needs_amd_rt_isolation(Some(h)), "sun-shadow shader {h:#018x} must receive AMD RT isolation");
        }
        assert!(!needs_amd_rt_isolation(Some(0xf607_780a_a8e5_02d0)));
        assert!(!needs_amd_rt_isolation(None));

        for l in [3, 14, 20] {
            assert!(is_uav_layout(l), "layout {l} must be recognized as UAV");
        }
        assert!(!is_uav_layout(0) && !is_uav_layout(6) && !is_uav_layout(13));
        for l in [8, 17, 22] {
            assert!(is_copy_dest_layout(l), "layout {l} must be recognized as COPY_DEST");
        }
        assert!(is_resolve_dest_layout(10) && !is_resolve_dest_layout(8));
        assert!(is_target_layout(2) && is_target_layout(4) && !is_target_layout(3));
    }

    #[test]
    fn wave21_depth_access_classifies_readonly_vs_writable_depth_and_stencil_psos() {
        use super::DepthAccess;
        use windows::Win32::Graphics::Direct3D12::*;
        let keep = D3D12_DEPTH_STENCILOP_DESC {
            StencilFailOp: D3D12_STENCIL_OP_KEEP,
            StencilDepthFailOp: D3D12_STENCIL_OP_KEEP,
            StencilPassOp: D3D12_STENCIL_OP_KEEP,
            StencilFunc: D3D12_COMPARISON_FUNC_ALWAYS,
        };
        let replace = D3D12_DEPTH_STENCILOP_DESC { StencilPassOp: D3D12_STENCIL_OP_REPLACE, ..keep };

        // 1. Read-only depth test (`DepthEnable=TRUE, DepthWriteMask=ZERO`) + stencil disabled -> both read-only!
        let ro_both = D3D12_DEPTH_STENCIL_DESC1 {
            DepthEnable: true.into(),
            DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ZERO,
            StencilEnable: false.into(),
            StencilWriteMask: 0xff,
            FrontFace: replace,
            BackFace: replace,
            ..Default::default()
        };
        assert_eq!(DepthAccess::of_desc(&ro_both), DepthAccess { writes_depth: false, writes_stencil: false });

        // 2. Depth test disabled (`DepthEnable=FALSE` even with `ALL` mask) + stencil test-only (all KEEP ops) -> both read-only!
        let ro_stencil_test = D3D12_DEPTH_STENCIL_DESC1 {
            DepthEnable: false.into(),
            DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ALL,
            StencilEnable: true.into(),
            StencilWriteMask: 0xff,
            FrontFace: keep,
            BackFace: keep,
            ..Default::default()
        };
        assert_eq!(DepthAccess::of_desc(&ro_stencil_test), DepthAccess { writes_depth: false, writes_stencil: false });

        // 3. Stencil enabled with REPLACE op but `StencilWriteMask == 0` -> stencil is read-only!
        let ro_zero_mask = D3D12_DEPTH_STENCIL_DESC1 {
            DepthEnable: true.into(),
            DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ZERO,
            StencilEnable: true.into(),
            StencilWriteMask: 0,
            FrontFace: replace,
            BackFace: keep,
            ..Default::default()
        };
        assert_eq!(DepthAccess::of_desc(&ro_zero_mask), DepthAccess { writes_depth: false, writes_stencil: false });

        // 4. Depth read-only + stencil write active -> depth read-only, stencil writable!
        let ro_d_rw_s = D3D12_DEPTH_STENCIL_DESC1 {
            DepthEnable: true.into(),
            DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ZERO,
            StencilEnable: true.into(),
            StencilWriteMask: 0x0f,
            FrontFace: keep,
            BackFace: replace,
            ..Default::default()
        };
        assert_eq!(DepthAccess::of_desc(&ro_d_rw_s), DepthAccess { writes_depth: false, writes_stencil: true });

        // 5. Standard G-Buffer opaque draw (`DepthEnable=TRUE, DepthWriteMask=ALL`) -> depth writable!
        let rw_d = D3D12_DEPTH_STENCIL_DESC1 {
            DepthEnable: true.into(),
            DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ALL,
            StencilEnable: false.into(),
            ..Default::default()
        };
        assert_eq!(DepthAccess::of_desc(&rw_d), DepthAccess { writes_depth: true, writes_stencil: false });
    }

    #[test]
    fn wave23_bind_targets_readonly_policy_never_leaves_clear_in_depth_read_and_avoids_midpass_thrash() {
        use super::{DepthAccess, target_depth_readonly};
        let ro = DepthAccess { writes_depth: false, writes_stencil: false };
        let rw = DepthAccess::WRITABLE;
        // 1. Fresh read-only pass (different depth buffer or after TARGETS reset) promotes both planes to DepthRead.
        assert_eq!(target_depth_readonly(true, false, (false, false), (false, false), 2, ro), (true, true));
        // 2. `Recorder::clear()` passes `DepthAccess::WRITABLE`: MUST stay writable on BOTH fresh AND previously DepthRead targets!
        assert_eq!(target_depth_readonly(true, false, (false, false), (false, false), 2, rw), (false, false));
        assert_eq!(target_depth_readonly(true, true, (true, true), (false, false), 2, rw), (false, false));
        // 3. Continuing a read-only pass on the same depth buffer (e.g. RTV change) stays DepthRead (no bounce).
        assert_eq!(target_depth_readonly(true, true, (true, true), (false, false), 2, ro), (true, true));
        // 4. Mid-pass RO draw inside an already-writable depth pass stays writable (no `Depth -> DepthRead -> Depth` thrash).
        assert_eq!(target_depth_readonly(true, true, (false, false), (false, false), 2, ro), (false, false));
        // 5. Mid-pass writable depth draw after DepthRead upgrades depth while preserving read-only stencil.
        let write_d_only = DepthAccess { writes_depth: true, writes_stencil: false };
        assert_eq!(target_depth_readonly(true, true, (true, true), (false, false), 2, write_d_only), (false, true));
        // 6. Single-plane depth format never promotes plane 1.
        assert_eq!(target_depth_readonly(true, false, (false, false), (false, false), 1, ro), (true, false));
        // 7. Kill switch (`enabled = false`) preserves only engine-native `base_ro`.
        assert_eq!(target_depth_readonly(false, false, (false, false), (true, false), 2, ro), (true, false));
    }

    #[test]
    fn wave23_amd_rdna2_query_staging_and_shown_resolve_are_exact_and_debug_clean() {
        use super::super::pipelines::tests::compiled;
        use super::super::space::{Space, Wants};
        use super::super::testgpu::{Gpu, committed};
        use super::transfer::{Queries, query_scratch_barrier};
        use windows::Win32::Foundation::RECT;
        use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::*;
        use windows::core::Interface;

        let Some(gpu) = Gpu::get() else { return };
        let _ = gpu.complaints();
        let Some(vs) = compiled("vs_6_0", "float4 main(uint id:SV_VertexID):SV_Position{float2 p[3]={float2(-1,1),float2(-1,-3),float2(3,1)};return float4(p[id],0.6,1);}") else { return };
        let Some(ps) = compiled("ps_6_0", "float4 main():SV_Target{return float4(1,0,0,1);}") else { return };
        unsafe {
            let rs_desc = D3D12_ROOT_SIGNATURE_DESC::default();
            let mut blob = None;
            D3D12SerializeRootSignature(&rs_desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None).unwrap();
            let blob = blob.unwrap();
            let rs_bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let rs: ID3D12RootSignature = gpu.device.CreateRootSignature(0, rs_bytes).unwrap();
            let mut pso_desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::ManuallyDrop::new(Some(rs.clone())),
                VS: D3D12_SHADER_BYTECODE { pShaderBytecode: vs.as_ptr().cast(), BytecodeLength: vs.len() },
                PS: D3D12_SHADER_BYTECODE { pShaderBytecode: ps.as_ptr().cast(), BytecodeLength: ps.len() },
                BlendState: D3D12_BLEND_DESC { RenderTarget: [D3D12_RENDER_TARGET_BLEND_DESC { RenderTargetWriteMask: 0xf, ..Default::default() }; 8], ..Default::default() },
                SampleMask: u32::MAX,
                RasterizerState: D3D12_RASTERIZER_DESC { FillMode: D3D12_FILL_MODE_SOLID, CullMode: D3D12_CULL_MODE_NONE, DepthClipEnable: true.into(), ..Default::default() },
                DepthStencilState: D3D12_DEPTH_STENCIL_DESC { DepthEnable: true.into(), DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ZERO, DepthFunc: D3D12_COMPARISON_FUNC_GREATER_EQUAL, ..Default::default() },
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                NumRenderTargets: 1,
                RTVFormats: [DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_FORMAT_UNKNOWN, DXGI_FORMAT_UNKNOWN, DXGI_FORMAT_UNKNOWN, DXGI_FORMAT_UNKNOWN, DXGI_FORMAT_UNKNOWN, DXGI_FORMAT_UNKNOWN],
                DSVFormat: DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                ..Default::default()
            };
            let pso: ID3D12PipelineState = gpu.device.CreateGraphicsPipelineState(&pso_desc).unwrap();
            std::mem::ManuallyDrop::drop(&mut pso_desc.pRootSignature);

            let dev10: ID3D12Device10 = gpu.device.cast().unwrap();
            let hp = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let make_tex = |fmt, flags, clear: Option<&D3D12_CLEAR_VALUE>| -> ID3D12Resource {
                let d = D3D12_RESOURCE_DESC1 { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width: 8, Height: 8, DepthOrArraySize: 1, MipLevels: 1, Format: fmt, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Flags: flags, ..Default::default() };
                let mut r = None;
                dev10.CreateCommittedResource3(&hp, D3D12_HEAP_FLAG_NONE, &d, D3D12_BARRIER_LAYOUT_COMMON, clear.map(|c| c as *const _), None, None, &mut r).unwrap();
                r.unwrap()
            };
            let rt = make_tex(DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, None);
            let ds_clear = D3D12_CLEAR_VALUE {
                Format: DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
                Anonymous: D3D12_CLEAR_VALUE_0 { DepthStencil: D3D12_DEPTH_STENCIL_VALUE { Depth: 0.5, Stencil: 7 } },
            };
            let ds = make_tex(DXGI_FORMAT_R32G8X24_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, Some(&ds_clear));
            let rtv_h: ID3D12DescriptorHeap = gpu.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 1, ..Default::default() }).unwrap();
            let dsv_h: ID3D12DescriptorHeap = gpu.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_DSV, NumDescriptors: 1, ..Default::default() }).unwrap();
            let rtv = rtv_h.GetCPUDescriptorHandleForHeapStart();
            let dsv = dsv_h.GetCPUDescriptorHandleForHeapStart();
            gpu.device.CreateRenderTargetView(&rt, None, rtv);
            let dsv_desc = D3D12_DEPTH_STENCIL_VIEW_DESC { Format: DXGI_FORMAT_D32_FLOAT_S8X24_UINT, ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2D, ..Default::default() };
            gpu.device.CreateDepthStencilView(&ds, Some(&dsv_desc), dsv);

            let mut qh = None;
            gpu.device.CreateQueryHeap(&D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_OCCLUSION, Count: 4, NodeMask: 0 }, &mut qh).unwrap();
            let qh: ID3D12QueryHeap = qh.unwrap();
            let mut ts_qh = None;
            gpu.device.CreateQueryHeap(&D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 4, NodeMask: 0 }, &mut ts_qh).unwrap();
            let ts_qh: ID3D12QueryHeap = ts_qh.unwrap();

            let def_buf = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 256, D3D12_RESOURCE_FLAG_NONE);
            let space = Space::new(&gpu.device).unwrap();
            let far = 0x7_0000_0000u64;
            space.hold(far, 6 << 20).unwrap();
            let (win, off) = space.place(far).unwrap();

            // Also allocate a `Space::show` (`OpenExistingHeapFromAddress1`) region to verify direct `ResolveQueryData` on `is_shown_span`.
            crate::system::pieces::open_with(&gpu.device).unwrap();
            let shown_addr = crate::system::pieces::new(2 << 20, 0).unwrap() as u64;
            assert!(space.show(shown_addr, 65536, Wants::Always("wave23 query test")).unwrap());
            assert!(space.is_shown_span(shown_addr, 16));
            let (shown_buf, shown_off) = space.place(shown_addr).unwrap();

            let queries = Queries::default();
            gpu.run(|l| {
                let tb = |res: &ID3D12Resource, sb, sa, ab, aa, lb, la| D3D12_TEXTURE_BARRIER {
                    SyncBefore: sb, SyncAfter: sa, AccessBefore: ab, AccessAfter: aa, LayoutBefore: lb, LayoutAfter: la,
                    pResource: std::mem::transmute_copy(res),
                    Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
                    Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
                };
                let b_in = [
                    tb(&rt, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_SYNC_RENDER_TARGET, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_ACCESS_RENDER_TARGET, D3D12_BARRIER_LAYOUT_COMMON, D3D12_BARRIER_LAYOUT_RENDER_TARGET),
                    tb(&ds, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_SYNC_DEPTH_STENCIL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_ACCESS_DEPTH_STENCIL_WRITE, D3D12_BARRIER_LAYOUT_COMMON, D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_WRITE),
                ];
                l.Barrier(&[D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_TEXTURE, NumBarriers: 2, Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: b_in.as_ptr() } }]);
                l.OMSetRenderTargets(1, Some(&rtv), false, Some(&dsv));
                l.ClearDepthStencilView(dsv, D3D12_CLEAR_FLAG_DEPTH | D3D12_CLEAR_FLAG_STENCIL, 0.5, 7, None);
                l.SetPipelineState(&pso);
                l.SetGraphicsRootSignature(&rs);
                l.RSSetViewports(&[D3D12_VIEWPORT { Width: 8.0, Height: 8.0, MaxDepth: 1.0, ..Default::default() }]);
                l.RSSetScissorRects(&[RECT { right: 8, bottom: 8, ..Default::default() }]);
                l.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);

                l.BeginQuery(&qh, D3D12_QUERY_TYPE_OCCLUSION, 0);
                l.DrawInstanced(3, 1, 0, 0);
                l.EndQuery(&qh, D3D12_QUERY_TYPE_OCCLUSION, 0);
                l.BeginQuery(&qh, D3D12_QUERY_TYPE_OCCLUSION, 1);
                l.DrawInstanced(3, 1, 0, 0);
                l.EndQuery(&qh, D3D12_QUERY_TYPE_OCCLUSION, 1);

                // Direct resolve into committed DEFAULT buffer and `Space::show` placed buffer.
                l.ResolveQueryData(&qh, D3D12_QUERY_TYPE_OCCLUSION, 0, 2, &def_buf, 0);
                l.ResolveQueryData(&qh, D3D12_QUERY_TYPE_OCCLUSION, 0, 2, shown_buf, shown_off);

                // Two back-to-back staged resolves through `Queries::stage` into the tiled `Space` window
                // in the same command list (validates both `COPY_DEST -> COPY_SOURCE` and `COPY_SOURCE -> COPY_DEST`).
                for pass in 0..2u64 {
                    let (scratch, scratch_at) = queries.stage(&gpu.device, false, 16).unwrap();
                    l.ResolveQueryData(&qh, D3D12_QUERY_TYPE_OCCLUSION, 0, 2, &scratch, scratch_at);
                    query_scratch_barrier(l, &scratch, D3D12_BARRIER_ACCESS_COPY_DEST, D3D12_BARRIER_ACCESS_COPY_SOURCE);
                    l.CopyBufferRegion(win, off + pass * 64, &scratch, scratch_at, 16);
                    query_scratch_barrier(l, &scratch, D3D12_BARRIER_ACCESS_COPY_SOURCE, D3D12_BARRIER_ACCESS_COPY_DEST);
                }

                // Two back-to-back staged timestamp resolves into the tiled `Space` window in the same list.
                for i in 0..2u32 {
                    l.EndQuery(&ts_qh, D3D12_QUERY_TYPE_TIMESTAMP, i);
                    let (scratch, scratch_at) = queries.stage(&gpu.device, false, 8).unwrap();
                    l.ResolveQueryData(&ts_qh, D3D12_QUERY_TYPE_TIMESTAMP, i, 1, &scratch, scratch_at);
                    query_scratch_barrier(l, &scratch, D3D12_BARRIER_ACCESS_COPY_DEST, D3D12_BARRIER_ACCESS_COPY_SOURCE);
                    l.CopyBufferRegion(win, off + 128 + u64::from(i) * 8, &scratch, scratch_at, 8);
                    query_scratch_barrier(l, &scratch, D3D12_BARRIER_ACCESS_COPY_SOURCE, D3D12_BARRIER_ACCESS_COPY_DEST);
                }

                let b_out = [
                    tb(&rt, D3D12_BARRIER_SYNC_RENDER_TARGET, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_RENDER_TARGET, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_RENDER_TARGET, D3D12_BARRIER_LAYOUT_COMMON),
                    tb(&ds, D3D12_BARRIER_SYNC_DEPTH_STENCIL, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_DEPTH_STENCIL_WRITE, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_WRITE, D3D12_BARRIER_LAYOUT_COMMON),
                ];
                l.Barrier(&[D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_TEXTURE, NumBarriers: 2, Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: b_out.as_ptr() } }]);
            });

            let u64_2 = |b: Vec<u8>| [u64::from_le_bytes(b[0..8].try_into().unwrap()), u64::from_le_bytes(b[8..16].try_into().unwrap())];
            let def_v = u64_2(gpu.read_buffer(&def_buf, 0, 16));
            let shown_v = u64_2(gpu.read_buffer(shown_buf, shown_off, 16));
            let win_p0 = u64_2(gpu.read_buffer(win, off, 16));
            let win_p1 = u64_2(gpu.read_buffer(win, off + 64, 16));
            let ts_v = u64_2(gpu.read_buffer(win, off + 128, 16));
            assert_eq!(def_v, [64, 64], "committed DEFAULT query resolve");
            assert_eq!(win_p0, [64, 64], "staged query resolve pass 0 into tiled Space window");
            assert_eq!(win_p1, [64, 64], "staged query resolve pass 1 into tiled Space window");
            assert!(ts_v[0] > 0 && ts_v[1] >= ts_v[0], "staged timestamp resolves must be non-zero monotonic, got {ts_v:?}");
            assert_eq!(shown_v, [64, 64], "direct query resolve into Space::show (is_shown_span) placed buffer");
            assert_eq!(gpu.complaints(), Vec::<String>::new(), "D3D12 debug layer must report zero complaints");
        }
    }
}
