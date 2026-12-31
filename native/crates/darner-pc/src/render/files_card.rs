//! The card's side of the files' textures (`docs/PC_RENDER.md`, "The files' textures"): memory for them, the textures ([`Tex`]), room in which the
//! processor lays their rows out ([`Card::lay`]), and the queue that copies those ([`Worker`]).
//!
//! Nobody writes to such a texture once it can be seen. So it lies in the layout COMMON for good: the copying queue writes it there and every
//! program reads it there, without a barrier. Its memory is a stretch of a heap, in steps of 4 KiB for small textures and of 64 KiB for all
//! others. A stretch is looked for from the first heap on, so that the last ones run empty and can go. When much of the heaps is free and none is
//! empty, the textures of the emptiest move into the others ([`Card::choose`]): a texture is the same one wherever it lies ([`Tex`], [`Made`]).

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, RwLock, Weak};
use std::time::{Duration, Instant};

use darner_formats::texture::Layout;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter3, IDXGIFactory4};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects};
use windows::core::{HSTRING, Interface, w};

use super::decode::{self, family, members, pc_format, typeless};
use super::files_tiles::{self as tiles, Key, Read, Rows};
use super::limit;
use super::slow::{self, On};
use super::space::buffer_desc;
use crate::d3d::err;

/// Steps in which memory is dealt out: to textures whose finest level is small, and to all others.
const STEP: [u64; 2] = [4 << 10, 64 << 10];
/// Bytes of a heap for either. (A larger texture gets one of its own size.)
const HEAP: [u64; 2] = [4 << 20, 32 << 20];
/// A heap with nothing in it stays so long.
const KEPT: Duration = Duration::from_secs(5);
/// Textures that move at a time, and their bytes; the same when the card is short of memory.
const MOVES: [(usize, u64); 2] = [(48, 8 << 20), (256, 48 << 20)];
/// A heap that is not empty after so long is used again, and left alone for a while.
const STUBBORN: Duration = Duration::from_secs(3);
const REST: Duration = Duration::from_secs(20);
/// Severe fragmentation threshold (`>= 256 MiB` free across active heaps AND `>= 1/3` of active heap bytes free)
/// at which compaction moves continue even during continuous `2`-flight texture streaming (`recompdev/tequila` `b08df17`).
const SEVERE_HOLES: u64 = 256 << 20;

fn severe_holes(all: u64, free: u64) -> bool {
    free >= SEVERE_HOLES && free.saturating_mul(3) >= all
}
/// Windows moved so much out of the card, and there is so much room for so long: the textures are laid into new heaps ([`Card::fetch_back`]). What that
/// came to is looked at so long after it. (Ported from `TrustNo1/Darner` `dadeba3`, GPL-3.0-or-later.)
const OUTSIDE: u64 = 192 << 20;
const ROOM: u64 = 384 << 20;
const STEADY: Duration = Duration::from_secs(10);
/// The card is short of memory when Windows lets us have less than so much more.
const SHORT: u64 = 768 << 20;
/// Textures beside the card come back when there is room for them and so much more.
const COMFORT: i64 = 512 << 20;
/// Rows are laid out in buffers of so many bytes, of which there are so many while the card is busy with some.
const CHUNK: u64 = 16 << 20;
const CHUNKS: usize = 16;
/// Buffers for rows that nobody has used for a while go, but for these.
const CHUNKS_KEPT: usize = 2;
/// Bytes of rows the card gets in one go (`DARNER_PC_FILES_AT_ONCE_MIB` overrides).
const AT_ONCE: u64 = 64 << 20;
/// Bytes of rows the card gets in one frame for textures that are shown already and become finer (`DARNER_PC_FINER_MIB` overrides; `0` = unlimited).
/// Prevents bursts of 20 mip upgrades from stalling a single frame (`recompdev/tequila` `a58164b5`, GPL-3.0-or-later).
const FINER_A_FRAME: u64 = 48 << 20;
/// When no frame begins for so long (e.g. loading screens), the next frame budget opens automatically.
const FRAME_MOST: Duration = Duration::from_millis(250);

fn at_once() -> u64 {
    static MOST: LazyLock<u64> =
        LazyLock::new(|| std::env::var("DARNER_PC_FILES_AT_ONCE_MIB").ok().and_then(|v| v.trim().parse::<u64>().ok()).map_or(AT_ONCE, |m| m.max(1) << 20));
    *MOST
}

fn finer_a_frame_for(asked: Option<&str>) -> u64 {
    match asked.and_then(|v| v.trim().parse::<u64>().ok()) {
        Some(0) => u64::MAX,
        Some(mib) => mib.saturating_mul(1 << 20),
        None => FINER_A_FRAME,
    }
}

fn finer_a_frame() -> u64 {
    static MOST: LazyLock<u64> = LazyLock::new(|| finer_a_frame_for(std::env::var("DARNER_PC_FINER_MIB").ok().as_deref()));
    *MOST
}
/// So many lists are on their way at most; what comes meanwhile goes into the next one together. (Some drivers are through with no more than about 200
/// lists a second, however little is in them: with one for each texture thousands wait there, and textures come many seconds late.)
/// `DARNER_PC_COPY_LISTS=<n>`: another number, 0: as many as there is something for.
const FLYING: usize = 3;

fn flying() -> usize {
    static MOST: LazyLock<usize> = LazyLock::new(|| match std::env::var("DARNER_PC_COPY_LISTS").ok().and_then(|v| v.trim().parse().ok()) {
        Some(0) => usize::MAX,
        n => n.unwrap_or(FLYING),
    });
    *MOST
}
/// Where the card wants a level's rows to begin.
const PLACEMENT: u64 = D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT as u64;
const PITCH: u32 = D3D12_TEXTURE_DATA_PITCH_ALIGNMENT;
/// How long the worker sleeps when there is nothing to do, and how often it tidies up.
const NAP: Duration = Duration::from_millis(100);
const TIDY: Duration = Duration::from_millis(250);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What nobody has of a heap, in stretches that do not touch.
#[derive(Default)]
pub(super) struct Stretches {
    free: BTreeMap<u64, u64>,
    by_length: BTreeSet<(u64, u64)>,
}

impl Stretches {
    pub(super) fn of(bytes: u64) -> Stretches {
        Self::between(0, bytes)
    }

    pub(super) fn between(at: u64, bytes: u64) -> Stretches {
        let mut s = Stretches { free: BTreeMap::new(), by_length: BTreeSet::new() };
        if bytes > 0 {
            s.with(at, bytes);
        }
        s
    }

    /// The shortest one that is long enough, or its beginning (`O(log N)` via `by_length`, `Darner 85dcbcf`).
    pub(super) fn take(&mut self, bytes: u64) -> Option<u64> {
        if bytes == 0 {
            return None;
        }
        let &(len, at) = self.by_length.range((bytes, 0)..).next()?;
        self.without(at);
        if len > bytes {
            self.with(at + bytes, len - bytes);
        }
        Some(at)
    }

    pub(super) fn give(&mut self, at: u64, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let (mut at, mut len) = (at, bytes);
        if let Some((&before, &its)) = self.free.range(..at).next_back()
            && before + its == at
        {
            self.without(before);
            (at, len) = (before, its + len);
        }
        if let Some(its) = self.without(at + len) {
            len += its;
        }
        self.with(at, len);
    }

    fn with(&mut self, at: u64, len: u64) {
        self.free.insert(at, len);
        self.by_length.insert((len, at));
    }

    fn without(&mut self, at: u64) -> Option<u64> {
        let len = self.free.remove(&at)?;
        self.by_length.remove(&(len, at));
        Some(len)
    }

    #[cfg(test)]
    fn longest(&self) -> u64 {
        self.by_length.last().map_or(0, |&(len, _)| len)
    }

    #[cfg(test)]
    pub(super) fn all(&self) -> Vec<(u64, u64)> {
        self.free.iter().map(|(&at, &len)| (at, len)).collect()
    }
}

/// Whether a heap of `heap` bytes is to become empty for want of room: one on the card (`Some(false)`), or one beside it, for there is room again
/// (`Some(true)`). `left`: see [`Card::left`].
fn turns(wanted: bool, left: i64, heap: u64) -> Option<bool> {
    if left == i64::MAX {
        None
    } else if left >= COMFORT + heap as i64 {
        Some(true)
    } else {
        (wanted && left < 0).then_some(false)
    }
}

struct Heap {
    heap: ID3D12Heap,
    bytes: u64,
    used: u64,
    stretches: Stretches,
    /// What lies in it, by where it begins.
    of: BTreeMap<u64, Weak<Tex>>,
    /// Nobody has anything of it since then.
    empty: Option<Instant>,
    /// It is to become empty, since then: nothing new goes into it.
    closing: Option<Instant>,
    /// That came to nothing, then.
    rests: Option<Instant>,
    /// It is ordinary memory, which the card reads over the bus ([`limit`]).
    beside: bool,
    born: Instant,
}

impl Heap {
    /// Whether an empty heap goes back to Windows now (`TrustNo1/Darner` `738fa445`):
    /// - When `!short`, closed compaction heaps go immediately while naturally-emptied heaps stay for `KEPT` (`5 s`).
    /// - When `short` (full card), one standard-size VRAM heap per tier stays for `KEPT` (`5 s`) so the next streamed texture
    ///   reuses it without forcing `CreateHeap`/`DestroyHeap` churn, while additional empty heaps go immediately.
    fn goes(&mut self, short: bool, spare: &mut bool) -> bool {
        let Some(empty) = self.empty else { return false };
        if empty.elapsed() >= KEPT {
            return true;
        }
        if !short {
            return self.closing.is_some();
        }
        if self.beside || !std::mem::take(spare) {
            return true;
        }
        self.closing = None;
        false
    }
}

/// How far the textures are with new heaps for those Windows moved out ([`Card::fetch_back`]).
#[derive(Clone, Copy, Default)]
enum Back {
    /// Nothing to do, or not since when there is.
    #[default]
    No,
    Wanted(Instant),
    /// Heaps from before are to become empty. So much was outside.
    Moving(Instant, u64),
    /// All did, then.
    Over(Instant, u64),
}

/// A stretch of a heap: of which kind and number, where, and how long.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Place {
    kind: usize,
    heap: usize,
    at: u64,
    bytes: u64,
}

/// Where a texture lies. Its memory goes back when the last who holds this lets go: whoever shows the resource, or has it in a list, does.
pub(super) struct Made {
    card: Arc<Card>,
    pub(super) resource: ID3D12Resource,
    place: Place,
}

impl Drop for Made {
    fn drop(&mut self) {
        // (Letting go of many takes a while: the worker does, the resource first.)
        lock(&self.card.graves).push((self.resource.clone(), self.place));
    }
}

enum Stand {
    New,
    There(Arc<Made>),
    /// The card would not.
    Failed,
}

/// A texture of the files' on the card, with the levels from one on.
pub(super) struct Tex {
    me: Weak<Tex>,
    card: Arc<Card>,
    desc: D3D12_RESOURCE_DESC1,
    casts: Vec<DXGI_FORMAT>,
    /// Bytes of its finest level.
    finest: u64,
    /// The file's level that is its first one, the first of the file's that is filled, and how many it has.
    pub(super) base: u32,
    pub(super) held: u32,
    pub(super) levels: u32,
    made: Mutex<Stand>,
    /// The card has been told what to fill it with.
    filled: AtomicBool,
    /// Handles that have shown it. (Some do not any more.)
    pub(super) by: Mutex<Vec<u64>>,
}

impl Tex {
    /// For the levels of `key` from `first` on. The card is asked for it when somebody needs it.
    pub(super) fn new(card: &Arc<Card>, key: &Key, layout: &Layout, first: u32) -> Arc<Tex> {
        let l = &layout.desc;
        let held = first.min(l.mips - 1);
        let top = |n: u32| (n >> held).max(1);
        // (Some cards want whole blocks in the first level.)
        let broken = l.block > 1 && (!top(l.width).is_multiple_of(l.block) || !top(l.height).is_multiple_of(l.block));
        let base = if broken && !card.broken_blocks { 0 } else { held };
        let format = pc_format(key[8]);
        let casts = if typeless(format) { Vec::new() } else { members(format).filter(|&m| m != format).map(|m| DXGI_FORMAT(m as i32)).collect() };
        let depth = if tiles::volume(layout) { (l.depth >> base).max(1) } else { l.depth.max(1) };
        let desc = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION(key[0] as i32),
            Width: u64::from((l.width >> base).max(1)),
            Height: (l.height >> base).max(1),
            DepthOrArraySize: depth as u16,
            MipLevels: (l.mips - base) as u16,
            Format: DXGI_FORMAT(format as i32),
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            ..Default::default()
        };
        let finest = Rows::of(layout, base, 1).bytes();
        Arc::new_cyclic(|me| Tex {
            me: me.clone(),
            card: card.clone(),
            desc,
            casts,
            finest,
            base,
            held,
            levels: l.mips - base,
            made: Mutex::new(Stand::New),
            filled: AtomicBool::new(false),
            by: Mutex::default(),
        })
    }

    /// Where it lies now; it is made if it was not. `None`: the card would not.
    pub(super) fn there(&self) -> Option<Arc<Made>> {
        let mut made = lock(&self.made);
        if let Stand::New = *made {
            *made = self.make(None, false).map_or(Stand::Failed, Stand::There);
        }
        if let Stand::There(m) = &*made { Some(m.clone()) } else { None }
    }

    /// Bytes of its memory (0 while it has none).
    pub(super) fn bytes(&self) -> u64 {
        if let Stand::There(m) = &*lock(&self.made) { m.place.bytes } else { 0 }
    }

    /// (`since`: in a heap that is no older; `compacting`: VRAM-to-VRAM compaction skips empty spare heaps.)
    fn make(&self, since: Option<Instant>, compacting: bool) -> Option<Arc<Made>> {
        let began = Instant::now();
        let made = self.placed(since, compacting).map_err(|why| self.card.failed(&format!("a texture of a file's: {why}"))).ok();
        let c = &self.card.counts;
        c.making.fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        slow::spent(On::Making, began.elapsed());
        if let Some(m) = &made {
            c.made.fetch_add(1, Relaxed);
            c.alive.fetch_add(1, Relaxed);
            c.alive_bytes.fetch_add(m.place.bytes, Relaxed);
        }
        made.map(Arc::new)
    }

    fn placed(&self, since: Option<Instant>, compacting: bool) -> Result<Made, String> {
        let device = &self.card.device;
        let ask = |alignment: u64| {
            let desc = D3D12_RESOURCE_DESC1 { Alignment: alignment, ..self.desc };
            (self.card.allocation_info(&desc), desc)
        };
        let small = (self.finest <= STEP[1]).then(|| ask(STEP[0])).filter(|(i, _)| i.Alignment == STEP[0] && i.SizeInBytes < HEAP[0]);
        let kind = usize::from(small.is_none());
        let (info, desc) = small.unwrap_or_else(|| ask(0));
        if info.SizeInBytes == u64::MAX {
            return Err(format!("{:?}: no texture of a card's", self.desc));
        }
        let (heap, place) = self.card.take(kind, info.SizeInBytes, &self.me, since, compacting)?;
        let mut made: Option<ID3D12Resource> = None;
        let casts = (!self.casts.is_empty()).then_some(&self.casts[..]);
        // SAFETY: a stretch of a heap of ours that nobody else has; the description and the list live for the call.
        let created = unsafe { device.CreatePlacedResource2(&heap, place.at, &desc, D3D12_BARRIER_LAYOUT_COMMON, None, casts, &mut made) };
        match (created, made) {
            (Ok(()), Some(resource)) => Ok(Made { card: self.card.clone(), resource, place }),
            (created, _) => {
                self.card.give(place);
                Err(format!("{:?}: {created:?}", self.desc))
            }
        }
    }

    /// The number the card has for a level (the file's) of a slice.
    fn part(&self, level: u32, slice: u32) -> Option<u32> {
        let own = level.checked_sub(self.base).filter(|&l| l < self.levels)?;
        let slices = if self.desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(self.desc.DepthOrArraySize) };
        (slice < slices).then_some(own + slice * self.levels)
    }

    /// A view's words (`None`: of all there is) with the levels as this texture has them. `None`: the card has no such view of it.
    pub(super) fn view(&self, words: Option<&[u32; 10]>) -> Option<[u32; 10]> {
        let (dimension, depth) = (self.desc.Dimension, u32::from(self.desc.DepthOrArraySize));
        let volume = dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
        let own = self.desc.Format.0 as u32;
        let mut w = words.copied().unwrap_or_else(|| {
            let mut w = [0u32; 10];
            (w[2], w[5]) = (D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, u32::MAX);
            w[1] = match dimension {
                D3D12_RESOURCE_DIMENSION_TEXTURE1D => 2,
                D3D12_RESOURCE_DIMENSION_TEXTURE3D => 8,
                _ => 4,
            };
            if depth > 1 && !volume {
                (w[1], w[7]) = (w[1] + 1, depth);
            }
            w
        });
        // (A view with other dimensions than the texture's takes the card down.)
        let clamp = match (dimension, w[1]) {
            (D3D12_RESOURCE_DIMENSION_TEXTURE1D, 2) | (D3D12_RESOURCE_DIMENSION_TEXTURE3D, 8) => 6,
            (D3D12_RESOURCE_DIMENSION_TEXTURE1D, 3) => 8,
            (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 4) => 7,
            (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 5) => 9,
            (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 9) if depth >= 6 => 6,
            (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 10) if depth >= 6 => 8,
            _ => return None,
        };
        let asked = match pc_format(w[0]) {
            0 => own,
            f => f,
        };
        w[0] = (!typeless(asked) && family(asked) == family(own)).then_some(asked)?;
        let (first, count) = (w[4], w[5]);
        let begin = first.max(self.held).saturating_sub(self.base).min(self.levels - 1);
        if count != u32::MAX {
            w[5] = first.saturating_add(count).saturating_sub(self.base).saturating_sub(begin).clamp(1, self.levels - begin);
        }
        w[4] = begin;
        w[clamp] = (f32::from_bits(w[clamp]) - self.base as f32).max(0.0).to_bits();
        decode::part(&w, false, self.levels, depth, volume)?;
        Some(w)
    }
}

/// A buffer rows are laid out in: ordinary memory the card can read.
struct Chunk {
    resource: ID3D12Resource,
    cpu: usize,
    bytes: u64,
}

#[derive(Default)]
struct Room {
    /// (Whoever has rows in one holds it: one only this list holds is free.)
    all: Vec<Arc<Chunk>>,
    /// The one rows are laid out in just now, and how much of it is taken.
    now: Option<(Arc<Chunk>, u64)>,
    used: Option<Instant>,
}

/// Rows for some levels and slices of a texture, kept until the card has copied them.
pub(super) struct Upload {
    chunk: Arc<Chunk>,
    parts: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
    bytes: u64,
}

/// A texture to be filled, for a handle that shows it when it is.
pub(super) struct Job {
    pub(super) handle: u64,
    pub(super) into: Arc<Tex>,
    pub(super) uploads: Vec<Upload>,
    /// Levels it has in common with an older one: that, and the parts (its, ours).
    pub(super) kept: Option<(Arc<Tex>, Vec<(u32, u32)>)>,
    /// When its first bytes were there.
    pub(super) since: Instant,
}

struct Event(HANDLE);
// SAFETY: an event's handle, which any thread may use.
unsafe impl Send for Event {}
// SAFETY: as above.
unsafe impl Sync for Event {}

impl Event {
    fn new() -> Result<Event, String> {
        // SAFETY: a plain creation.
        unsafe { CreateEventW(None, false, false, None) }.map(Event).map_err(err("an event"))
    }
}

#[derive(Default)]
pub(super) struct Counts {
    made: AtomicU64,
    /// Microseconds.
    making: AtomicU64,
    failed: AtomicU32,
    alive: AtomicU64,
    alive_bytes: AtomicU64,
    lists: AtomicU64,
    uploaded: AtomicU64,
    parts: AtomicU64,
    parts_kept: AtomicU64,
    /// Wave 10: copy-queue `COPY->COPY` mip-upgrade barriers elided (old not written in list) vs targeted.
    copy_barriers_elided: AtomicU64,
    copy_barriers_targeted: AtomicU64,
    /// Times somebody had to wait for room to lay rows out in.
    waits: AtomicU64,
    read_back: AtomicU64,
    /// Textures that moved, their bytes, and heaps that were to become empty: did, did not.
    moved: AtomicU64,
    moved_bytes: AtomicU64,
    emptied: AtomicU64,
    stubborn: AtomicU64,
}

/// Normalized texture-shape key for caching `ID3D12Device10::GetResourceAllocationInfo2` driver queries.
/// GTA VI streams >200k textures across ~684 unique shapes; caching eliminates >99.5% of driver round-trips.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct AllocKey {
    dimension: i32,
    width: u64,
    height: u32,
    depth: u16,
    mips: u16,
    format: i32,
    alignment: u64,
}

impl AllocKey {
    #[inline]
    fn of(desc: &D3D12_RESOURCE_DESC1) -> Self {
        Self {
            dimension: desc.Dimension.0,
            width: desc.Width,
            height: desc.Height,
            depth: desc.DepthOrArraySize,
            mips: desc.MipLevels,
            format: desc.Format.0,
            alignment: desc.Alignment,
        }
    }
}

/// See the module.
pub(super) struct Card {
    device: ID3D12Device10,
    /// Shape-keyed cache for `GetResourceAllocationInfo2` (read-heavy across concurrent streaming threads).
    alloc_info: RwLock<HashMap<AllocKey, D3D12_RESOURCE_ALLOCATION_INFO>>,
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    /// The fence's last value. (Held while a list is sent: the values go up in the lists' order.)
    sent: Mutex<u64>,
    /// Textures in blocks may begin with a level that ends within one.
    broken_blocks: bool,
    heaps: Mutex<[Vec<Option<Heap>>; 2]>,
    graves: Mutex<Vec<(ID3D12Resource, Place)>>,
    /// Textures that are to lie elsewhere.
    moves: Mutex<VecDeque<Weak<Tex>>>,
    /// Windows lets us have little more than we have.
    short: AtomicBool,
    /// Active non-empty VRAM texture heaps have `>= 256 MiB` and `>= 1/3` fragmented holes (`severe_holes`).
    severe_holes: AtomicBool,
    /// Wine/vkd3d-proton: keep empty texture heaps allocated for stretch reuse and skip heap compaction moves.
    keep_heaps: AtomicBool,
    /// What Windows moved out comes back, and how much of it did not the last time.
    back: Mutex<(Back, u64)>,
    /// What is left until textures go beside the card ([`limit::left`]), less what was made since that was looked at.
    left: AtomicI64,
    room: Mutex<Room>,
    jobs: Mutex<VecDeque<Job>>,
    /// How many frames began.
    frames: AtomicU64,
    /// Handles somebody waits for ([`Card::hurry`]).
    hurried: Mutex<Vec<u64>>,
    /// Set when there is something to do; set when the card has come so far.
    woken: [Event; 2],
    adapter: Option<IDXGIAdapter3>,
    failures: Mutex<Vec<String>>,
    pub(super) counts: Counts,
}

impl Drop for Card {
    fn drop(&mut self) {
        let sent = *lock(&self.sent);
        if sent > 0 {
            // SAFETY: our fence; without an event the call returns when it has come so far.
            let _ = unsafe { self.fence.SetEventOnCompletion(sent, HANDLE::default()) };
        }
    }
}

impl Card {
    pub(super) fn new(device: &ID3D12Device) -> Result<Arc<Card>, String> {
        // SAFETY: plain creations and queries.
        unsafe {
            let desc = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_COPY, ..Default::default() };
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&desc).map_err(err("the files' queue"))?;
            let _ = queue.SetName(w!("files copy queue"));
            let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS8::default();
            let asked = device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS8, (&raw mut o).cast(), size_of_val(&o) as u32);
            let adapter = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0)).and_then(|f| f.EnumAdapterByLuid(device.GetAdapterLuid())).ok();
            Ok(Arc::new(Card {
                queue,
                fence: device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err("the files' fence"))?,
                sent: Mutex::new(0),
                broken_blocks: asked.is_ok() && o.UnalignedBlockTexturesSupported.as_bool(),
                heaps: Mutex::default(),
                graves: Mutex::default(),
                moves: Mutex::default(),
                short: AtomicBool::new(false),
                severe_holes: AtomicBool::new(false),
                keep_heaps: AtomicBool::new(crate::panels::on_wine()),
                back: Mutex::default(),
                left: AtomicI64::new(i64::MAX),
                room: Mutex::default(),
                jobs: Mutex::default(),
                frames: AtomicU64::new(0),
                hurried: Mutex::default(),
                woken: [Event::new()?, Event::new()?],
                adapter,
                failures: Mutex::default(),
                counts: Counts::default(),
                device: device.cast().map_err(err("the device is no ID3D12Device10"))?,
                alloc_info: RwLock::new(HashMap::with_capacity(512)),
            }))
        }
    }

    /// Cached `GetResourceAllocationInfo2` for non-RT/DS immutable streamed texture shapes.
    fn allocation_info(&self, desc: &D3D12_RESOURCE_DESC1) -> D3D12_RESOURCE_ALLOCATION_INFO {
        let key = AllocKey::of(desc);
        if let Some(&info) = self.alloc_info.read().unwrap_or_else(|e| e.into_inner()).get(&key) {
            return info;
        }
        // SAFETY: a plain read-only allocation query for `desc`.
        let info = unsafe { self.device.GetResourceAllocationInfo2(0, 1, desc, None) };
        if info.SizeInBytes != u64::MAX {
            let mut map = self.alloc_info.write().unwrap_or_else(|e| e.into_inner());
            if map.len() < 4096 {
                map.insert(key, info);
            }
        }
        info
    }

    /// Counts what the card would not do, and says the first few.
    fn failed(&self, why: &str) {
        self.counts.failed.fetch_add(1, Relaxed);
        let mut all = lock(&self.failures);
        if all.len() < 12 && !all.iter().any(|w| w == why) {
            tracing::warn!(why, "PC renderer: a file's texture");
            all.push(why.to_owned());
        }
    }

    /// A stretch of a heap of this kind for a texture, and the heap. (`since`: no older than that; `compacting`: skip empty spare heaps.)
    fn take(&self, kind: usize, bytes: u64, of: &Weak<Tex>, since: Option<Instant>, compacting: bool) -> Result<(ID3D12Heap, Place), String> {
        let bytes = bytes.max(1).next_multiple_of(STEP[kind]);
        let size = HEAP[kind].max(bytes);
        let mut heaps = lock(&self.heaps);
        // (What is free on the card costs nothing more. What is beside it is for when no more is to be had there.)
        let full = limit::beside() && self.left.load(Relaxed) < size as i64;
        for beside in [false, true].into_iter().take(1 + usize::from(full)) {
            for (n, h) in heaps[kind].iter_mut().enumerate() {
                if let Some(h) = h
                    && h.beside == beside
                    && h.closing.is_none()
                    && (h.used > 0 || !compacting)
                    && since.is_none_or(|s| h.born >= s)
                    && let Some(at) = h.stretches.take(bytes)
                {
                    h.empty = None;
                    h.used += bytes;
                    h.of.insert(at, of.clone());
                    return Ok((h.heap.clone(), Place { kind, heap: n, at, bytes }));
                }
            }
        }
        let make = |properties: D3D12_HEAP_PROPERTIES| {
            let desc = D3D12_HEAP_DESC {
                SizeInBytes: size,
                Properties: properties,
                Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES | D3D12_HEAP_FLAG_CREATE_NOT_ZEROED,
                ..Default::default()
            };
            let mut heap: Option<ID3D12Heap> = None;
            // SAFETY: a plain creation.
            unsafe { self.device.CreateHeap(&desc, &mut heap) }.map(|()| heap)
        };
        let ordinary = (full && limit::ordinary_has(size)).then(|| make(limit::ordinary()).ok().flatten()).flatten();
        let beside = ordinary.is_some();
        let heap = match ordinary {
            Some(heap) => Some(heap),
            None => {
                let heap = make(D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }).map_err(err("a heap for textures"))?;
                self.left.fetch_sub(size as i64, Relaxed);
                heap
            }
        };
        let heap = heap.ok_or("no heap for textures")?;
        let mut stretches = Stretches::of(size);
        let at = stretches.take(bytes).ok_or("a heap too short")?;
        let of = BTreeMap::from([(at, of.clone())]);
        let new = Some(Heap { heap: heap.clone(), bytes: size, used: bytes, stretches, of, empty: None, closing: None, rests: None, beside, born: Instant::now() });
        let n = match heaps[kind].iter().position(Option::is_none) {
            Some(n) => {
                heaps[kind][n] = new;
                n
            }
            None => {
                heaps[kind].push(new);
                heaps[kind].len() - 1
            }
        };
        let tier = if kind == 0 { "small" } else { "large" };
        let pool = if beside { "beside" } else { "vram" };
        // SAFETY: a plain debug name on a newly created heap.
        let _ = unsafe { heap.SetName(&HSTRING::from(format!("files texture heap ({tier} {pool} #{n}, {} KiB)", size >> 10))) };
        Ok((heap, Place { kind, heap: n, at, bytes }))
    }

    fn is_beside(&self, p: Place) -> bool {
        lock(&self.heaps)[p.kind].get(p.heap).and_then(Option::as_ref).is_some_and(|h| h.beside)
    }

    fn give(&self, p: Place) {
        let mut heaps = lock(&self.heaps);
        if let Some(Some(h)) = heaps[p.kind].get_mut(p.heap) {
            h.stretches.give(p.at, p.bytes);
            h.of.remove(&p.at);
            h.used -= p.bytes;
            if h.used == 0 {
                h.empty = Some(Instant::now());
            }
        }
    }

    /// Chooses the emptiest heap of either kind to become empty, if much of the heaps is free and the others have room for what is in it. Then all of
    /// its textures are to move.
    fn choose(&self) {
        if self.keep_heaps.load(Relaxed) {
            return;
        }
        let short = self.short.load(Relaxed);
        let since = self.moving();
        let (mut moves, mut busy, mut severe) = (Vec::new(), false, false);
        for (kind, heaps) in lock(&self.heaps).iter_mut().enumerate() {
            let (mut all, mut free, mut closing) = (0, 0, 0);
            for h in heaps.iter_mut().flatten() {
                if h.closing.is_some_and(|c| c.elapsed() >= STUBBORN) {
                    (h.closing, h.rests) = (None, Some(Instant::now()));
                    self.counts.stubborn.fetch_add(1, Relaxed);
                }
                closing += usize::from(h.closing.is_some());
                // Exclude empty spare heaps (`h.used == 0`, `TrustNo1/Darner` `738fa445`) so a retained spare never triggers false compaction.
                if !h.beside && h.used > 0 {
                    all += h.bytes;
                    free += h.bytes - h.used;
                }
            }
            severe |= severe_holes(all, free);
            let rested = |h: &Heap| h.closing.is_none() && h.used > 0 && h.rests.is_none_or(|r| r.elapsed() >= REST);
            if let Some(since) = since {
                if closing == 0
                    && let Some(h) = heaps.iter_mut().flatten().filter(|h| !h.beside && h.born < since && rested(h)).min_by_key(|h| h.born)
                {
                    h.closing = Some(Instant::now());
                    closing = 1;
                    moves.extend(h.of.values().cloned());
                }
                busy |= closing > 0;
                continue;
            }
            if closing == 0
                && let Some(from) = turns(limit::beside(), self.left.load(Relaxed), HEAP[kind])
                && (from || limit::ordinary_has(HEAP[kind]))
                && let Some(h) = heaps.iter_mut().flatten().filter(|h| h.beside == from && rested(h) && h.bytes == HEAP[kind]).min_by_key(|h| h.used)
            {
                h.closing = Some(Instant::now());
                moves.extend(h.of.values().cloned());
                continue;
            }
            if closing >= if short { 3 } else { 1 } || free < (2 * HEAP[kind]).max(all / if short { 16 } else { 8 }) {
                continue;
            }
            // (Some is lost where the others have it in short stretches.)
            let fits = |h: &Heap| h.used <= h.bytes / 4 * 3 && h.used + h.used / 4 <= free - (h.bytes - h.used);
            if let Some(h) = heaps.iter_mut().flatten().filter(|h| !h.beside && fits(h) && rested(h)).min_by_key(|h| h.used) {
                h.closing = Some(Instant::now());
                moves.extend(h.of.values().cloned());
            }
        }
        self.severe_holes.store(severe, Relaxed);
        lock(&self.moves).extend(moves);
        if since.is_some() && !busy {
            let mut back = lock(&self.back);
            if let (Back::Moving(_, outside), _) = *back {
                back.0 = Back::Over(Instant::now(), outside);
            }
        }
    }

    /// Since when the textures move out of all heaps there were, if they do.
    fn moving(&self) -> Option<Instant> {
        if let (Back::Moving(since, _), _) = *lock(&self.back) { Some(since) } else { None }
    }

    /// Windows has `outside` bytes of what counts as the card's in ordinary memory ([`super::strayed`]), and we have `used` of the `room` there is. It
    /// does not say which. So when there is room again all textures of the files, which go first, move into new heaps, a few at a time: new memory is the
    /// card's. What stays outside after that is something else, or does not fit: only when more comes to it is it tried again.
    pub(super) fn fetch_back(&self, outside: u64, used: u64, room: u64) {
        if self.keep_heaps.load(Relaxed) {
            return;
        }
        let mut back = lock(&self.back);
        let wanted = |stayed: u64| outside >= stayed + OUTSIDE && used + ROOM <= room;
        let (now, stayed) = *back;
        *back = match now {
            Back::No if wanted(stayed) => (Back::Wanted(Instant::now()), stayed),
            Back::No => (Back::No, stayed.min(outside)),
            Back::Wanted(_) if !wanted(stayed) => (Back::No, stayed),
            Back::Wanted(since) if since.elapsed() >= STEADY => {
                tracing::info!("PC renderer: Windows moved {} MiB of the card's memory out, and there is room again: the files' textures move into new memory", outside >> 20);
                (Back::Moving(Instant::now(), outside), stayed)
            }
            Back::Over(at, before) if at.elapsed() >= STEADY => {
                tracing::info!("PC renderer: of {} MiB outside the card {} are left", before >> 20, outside >> 20);
                if outside >= super::strayed::RECLAIM_OUTSIDE && used + ROOM <= room {
                    super::strayed::ask_reclaim();
                }
                (Back::No, outside)
            }
            _ => return,
        };
    }

    /// Which card it is.
    pub(super) fn luid(&self) -> windows::Win32::Foundation::LUID {
        // SAFETY: a plain question.
        unsafe { self.device.GetAdapterLuid() }
    }

    /// Some of the textures that are to move.
    fn next_moves(&self) -> Vec<Arc<Tex>> {
        let (most, mut bytes) = MOVES[usize::from(self.short.load(Relaxed))];
        let mut moves = lock(&self.moves);
        let mut some = Vec::new();
        while some.len() < most
            && bytes > 0
            && let Some(t) = moves.pop_front()
        {
            if let Some(t) = t.upgrade() {
                bytes = bytes.saturating_sub(t.bytes());
                some.push(t);
            }
        }
        some
    }

    /// Bytes of the heaps on the card, and how many of them nobody has.
    pub(super) fn memory(&self) -> (u64, u64) {
        self.memory_of(false)
    }

    /// The same of those beside it.
    pub(super) fn memory_beside(&self) -> (u64, u64) {
        self.memory_of(true)
    }

    fn memory_of(&self, beside: bool) -> (u64, u64) {
        let heaps = lock(&self.heaps);
        heaps.iter().flatten().flatten().filter(|h| h.beside == beside).fold((0, 0), |(all, free), h| (all + h.bytes, free + h.bytes - h.used))
    }

    /// What we may have of the card's memory, and what we have.
    pub(super) fn budget(&self) -> Option<(u64, u64)> {
        let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        // SAFETY: a plain query into our own structure.
        unsafe { self.adapter.as_ref()?.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info) }.ok()?;
        let (room, used) = (limit::of(info.Budget), info.CurrentUsage);
        self.short.store(used + SHORT > room, Relaxed);
        self.left.store(limit::left([used, room]), Relaxed);
        Some((room, used))
    }

    fn chunk(&self, bytes: u64) -> Result<Arc<Chunk>, String> {
        // (Ordinary memory in the processor's caches: rows are laid out in no order the other kinds would like.)
        let props = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        };
        let mut made: Option<ID3D12Resource> = None;
        let mut cpu = std::ptr::null_mut();
        // SAFETY: a plain creation, mapped for as long as it lives.
        unsafe {
            let desc = buffer_desc(bytes, D3D12_RESOURCE_FLAG_NONE);
            self.device.CreateCommittedResource(&props, D3D12_HEAP_FLAG_CREATE_NOT_ZEROED, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made).map_err(err("room for rows"))?;
            let resource = made.ok_or("no room for rows")?;
            let _ = resource.SetName(&HSTRING::from(format!("files staging chunk ({} KiB)", bytes >> 10)));
            resource.Map(0, None, Some(&mut cpu)).map_err(err("its mapping"))?;
            Ok(Arc::new(Chunk { resource, cpu: cpu as usize, bytes }))
        }
    }

    /// Room for rows: a buffer and where in it. `patient`: if there is none, it is waited for until the card has done some of its work. (Not by
    /// whoever has something the worker needs for that.)
    fn room(&self, bytes: u64, patient: bool) -> Result<(Arc<Chunk>, u64), String> {
        if bytes > CHUNK / 2 {
            return Ok((self.chunk(bytes)?, 0));
        }
        let mut waited = false;
        loop {
            {
                let mut room = lock(&self.room);
                room.used = Some(Instant::now());
                if let Some((chunk, taken)) = &mut room.now {
                    let at = taken.next_multiple_of(PLACEMENT);
                    if at + bytes <= chunk.bytes {
                        *taken = at + bytes;
                        return Ok((chunk.clone(), at));
                    }
                }
                room.now = None;
                let free = room.all.iter().find(|c| Arc::strong_count(c) == 1).cloned();
                // (Only for the card, and only while it has something to do.)
                let next = match free {
                    Some(c) => Some(c),
                    None if room.all.len() < CHUNKS || !patient || !self.busy() => {
                        let c = self.chunk(CHUNK)?;
                        room.all.push(c.clone());
                        Some(c)
                    }
                    None => None,
                };
                if let Some(c) = next {
                    room.now = Some((c.clone(), bytes));
                    return Ok((c, 0));
                }
            }
            if !waited {
                self.counts.waits.fetch_add(1, Relaxed);
                waited = true;
            }
            std::thread::sleep(Duration::from_micros(300));
        }
    }

    /// Whether the card, or the worker, has something of ours to do.
    fn busy(&self) -> bool {
        // SAFETY: a plain query.
        !lock(&self.jobs).is_empty() || unsafe { self.fence.GetCompletedValue() } < *lock(&self.sent)
    }

    /// Lays pieces (level, slice) of a read out for `to`. Also which of them could be.
    pub(super) fn lay(&self, to: &Tex, read: &Read<'_>, pieces: &[(u32, u32)]) -> Option<(Upload, Vec<(u32, u32)>)> {
        let mut bytes = 0u64;
        let rows: Vec<(u64, Rows)> = pieces
            .iter()
            .map(|&(level, _)| {
                let r = Rows::of(read.image, level - read.shift, PITCH);
                let at = bytes.next_multiple_of(PLACEMENT);
                bytes = at + r.bytes();
                (at, r)
            })
            .collect();
        let (chunk, at) = self.room(bytes, true).map_err(|why| self.failed(&why)).ok()?;
        // SAFETY: a stretch of a mapped buffer that is this call's alone.
        let memory = unsafe { std::slice::from_raw_parts_mut((chunk.cpu + at as usize) as *mut u8, bytes as usize) };
        let laid = read.lay(pieces, &rows, memory);
        let (mut parts, mut done) = (Vec::with_capacity(pieces.len()), Vec::with_capacity(pieces.len()));
        for ((&(level, slice), (from, r)), ok) in pieces.iter().zip(&rows).zip(laid) {
            if ok && let Some(part) = to.part(level, slice) {
                parts.push((part, r.footprint(to.desc.Format, at + from)));
                done.push((level, slice));
            }
        }
        Some((Upload { chunk, parts, bytes }, done))
    }

    /// Rows of nothing, for pieces whose bytes never came.
    pub(super) fn blank(&self, to: &Tex, layout: &Layout, pieces: &[(u32, u32)]) -> Option<Upload> {
        let most = pieces.iter().map(|&(level, _)| Rows::of(layout, level, PITCH).bytes()).max()?;
        let (chunk, at) = self.room(most, false).map_err(|why| self.failed(&why)).ok()?;
        // SAFETY: as in `lay`.
        unsafe { std::ptr::write_bytes((chunk.cpu + at as usize) as *mut u8, 0, most as usize) };
        let part = |&(level, slice): &(u32, u32)| Some((to.part(level, slice)?, Rows::of(layout, level, PITCH).footprint(to.desc.Format, at)));
        Some(Upload { chunk, parts: pieces.iter().filter_map(part).collect(), bytes: most })
    }

    /// The parts of two textures of one file that hold the same level of the same slice.
    pub(super) fn common(old: &Tex, new: &Tex, level: u32, slice: u32) -> Option<(u32, u32)> {
        (level >= old.held).then(|| Some((old.part(level, slice)?, new.part(level, slice)?))).flatten()
    }

    /// Asks for a texture to be filled. Those of one handle are done in the order they were asked for.
    pub(super) fn send(&self, job: Job) {
        lock(&self.jobs).push_back(job);
        // SAFETY: our event.
        let _ = unsafe { SetEvent(self.woken[0].0) };
    }

    /// Jobs for one list, those `pace` lets go.
    fn next(&self, pace: &mut Pace) -> Vec<Job> {
        let mut jobs = lock(&self.jobs);
        if jobs.is_empty() {
            return Vec::new();
        }
        pace.turn(self.frames.load(Relaxed), Instant::now());
        pace.hurried.clone_from(&lock(&self.hurried));
        let goes = pace.picks(jobs.iter().map(|j| (j.handle, j.kept.is_some(), j.uploads.iter().map(|u| u.bytes).sum::<u64>())));
        let (go, wait): (Vec<_>, Vec<_>) = jobs.drain(..).zip(goes).partition(|(_, goes)| *goes);
        jobs.extend(wait.into_iter().map(|(j, _)| j));
        go.into_iter().map(|(j, _)| j).collect()
    }

    /// A frame begins: it has bytes for finer levels again, and whatever waits for them goes.
    pub(super) fn begins(&self) {
        self.frames.fetch_add(1, Relaxed);
        if !lock(&self.jobs).is_empty() {
            // SAFETY: our event.
            let _ = unsafe { SetEvent(self.woken[0].0) };
        }
    }

    /// Somebody waits for what a handle is to show: until what this gives back goes, nothing of the handle's is held for a later frame, which may begin
    /// only once the wait is over.
    pub(super) fn hurry(&self, handle: u64) -> Hurry<'_> {
        lock(&self.hurried).push(handle);
        // SAFETY: our event.
        let _ = unsafe { SetEvent(self.woken[0].0) };
        Hurry(self, handle)
    }

    /// Sends a closed list, and says which value the fence has when it is done.
    fn execute(&self, list: &ID3D12GraphicsCommandList7) -> Result<u64, String> {
        let list: ID3D12CommandList = list.cast().map_err(err("a list"))?;
        let mut sent = lock(&self.sent);
        // SAFETY: a closed list of our own; whoever sends it keeps what it names until the fence has come so far.
        unsafe {
            self.queue.ExecuteCommandLists(&[Some(list)]);
            self.queue.Signal(&self.fence, *sent + 1).map_err(err("the files' signal"))?;
        }
        *sent += 1;
        self.counts.lists.fetch_add(1, Relaxed);
        Ok(*sent)
    }

    fn list(&self) -> Result<(ID3D12CommandAllocator, ID3D12GraphicsCommandList7), String> {
        // SAFETY: plain creations.
        unsafe {
            let a: ID3D12CommandAllocator = self.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY).map_err(err("the files' allocator"))?;
            let l: ID3D12GraphicsCommandList7 = self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &a, None).map_err(err("the files' list"))?;
            let _ = l.SetName(w!("files copy list"));
            Ok((a, l))
        }
    }

    /// The rows of a level (the file's) as the card has them, slice after slice without gaps. Waits for the card.
    pub(super) fn read(&self, from: &Tex, layout: &Layout, level: u32) -> Option<Vec<u8>> {
        let read = || -> Result<Vec<u8>, String> {
            let made = from.there().ok_or("no texture")?;
            let texture = &made.resource;
            let r = Rows::of(layout, level, PITCH);
            let step = r.bytes().next_multiple_of(PLACEMENT);
            let slices = tiles::slices(layout);
            let props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
            let desc = buffer_desc(step * u64::from(slices), D3D12_RESOURCE_FLAG_NONE);
            let mut to: Option<ID3D12Resource> = None;
            // SAFETY: a buffer with room for every slice's rows, read when the list that fills it has run.
            unsafe {
                self.device.CreateCommittedResource(&props, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut to).map_err(err("a buffer to read"))?;
                let to = to.ok_or("no buffer to read")?;
                let _ = to.SetName(w!("files readback buffer"));
                let (_allocator, list) = self.list()?;
                for slice in 0..slices {
                    let part = from.part(level, slice).ok_or("a level it does not have")?;
                    let rows = r.footprint(from.desc.Format, step * u64::from(slice));
                    list.CopyTextureRegion(&of_rows(&to, rows), 0, 0, 0, &of_part(texture, part), None);
                }
                list.Close().map_err(err("a list that reads"))?;
                let value = self.execute(&list)?;
                self.fence.SetEventOnCompletion(value, HANDLE::default()).map_err(err("the wait for a read"))?;
                let mut p = std::ptr::null_mut();
                to.Map(0, None, Some(&mut p)).map_err(err("the mapping of a read"))?;
                let mut all = Vec::with_capacity((u64::from(r.row) * u64::from(r.rows * r.depth * slices)) as usize);
                for slice in 0..slices as usize {
                    for row in 0..(r.rows * r.depth) as usize {
                        all.extend_from_slice(std::slice::from_raw_parts(p.cast::<u8>().add(slice * step as usize + row * r.pitch as usize), r.row as usize));
                    }
                }
                self.counts.read_back.fetch_add(1, Relaxed);
                Ok(all)
            }
        };
        read().map_err(|why| self.failed(&format!("read back: {why}"))).ok()
    }

    pub(super) fn line(&self) -> String {
        let c = &self.counts;
        let n = |v: &AtomicU64| v.load(Relaxed);
        let (all, free) = self.memory();
        let (beside, _) = self.memory_beside();
        let (heaps, small) = {
            let h = lock(&self.heaps);
            (h[1].iter().flatten().count(), h[0].iter().flatten().count())
        };
        let room = lock(&self.room).all.len();
        format!(
            "{} textures there with {} MiB in {heaps} heaps and {small} small ones ({} MiB, {} free); {} made in {:.0} ms ({} failed); {} lists copied {} MiB in {} parts and {} \
             from older textures ({} copy barriers elided, {} targeted); {room} buffers for rows, {} waits for room; {} read back; {} moved with {} MiB, {} heaps emptied so, {} not; {} MiB of heaps beside the card, {} MiB moved out by Windows",
            n(&c.alive),
            n(&c.alive_bytes) >> 20,
            all >> 20,
            free >> 20,
            n(&c.made),
            n(&c.making) as f64 / 1000.0,
            c.failed.load(Relaxed),
            n(&c.lists),
            n(&c.uploaded) >> 20,
            n(&c.parts),
            n(&c.parts_kept),
            n(&c.copy_barriers_elided),
            n(&c.copy_barriers_targeted),
            n(&c.waits),
            n(&c.read_back),
            n(&c.moved),
            n(&c.moved_bytes) >> 20,
            n(&c.emptied),
            n(&c.stubborn),
            beside >> 20,
            super::strayed::bytes() >> 20,
        )
    }
}

fn of_part(texture: &ID3D12Resource, part: u32) -> D3D12_TEXTURE_COPY_LOCATION {
    location(texture, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: part })
}
fn of_rows(buffer: &ID3D12Resource, rows: D3D12_PLACED_SUBRESOURCE_FOOTPRINT) -> D3D12_TEXTURE_COPY_LOCATION {
    location(buffer, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: rows })
}
fn location(resource: &ID3D12Resource, kind: D3D12_TEXTURE_COPY_TYPE, what: D3D12_TEXTURE_COPY_LOCATION_0) -> D3D12_TEXTURE_COPY_LOCATION {
    // SAFETY: the interface's own pointer, borrowed for a call during which the caller's lives.
    let borrowed = unsafe { std::mem::transmute::<usize, ManuallyDrop<Option<ID3D12Resource>>>(resource.as_raw() as usize) };
    D3D12_TEXTURE_COPY_LOCATION { pResource: borrowed, Type: kind, Anonymous: what }
}

/// What the card is through with.
pub(super) enum Done {
    Filled(Job),
    /// The texture lies elsewhere now: whoever shows it shows that.
    Moved(Arc<Tex>),
}

/// A texture on its way to another place. `copied`: with what is in it; else it has been there since the list was made.
struct Move {
    tex: Arc<Tex>,
    to: Arc<Made>,
    copied: bool,
}

/// `DARNER_PC_MOVE_UNFILLED=1`: textures the card has not filled yet are copied when they move, as before.
fn copies_all() -> bool {
    static AS_BEFORE: LazyLock<bool> = LazyLock::new(|| std::env::var("DARNER_PC_MOVE_UNFILLED").is_ok_and(|v| v.trim() == "1"));
    *AS_BEFORE
}

/// A list on its way: the fence's value when it is done, what it does, what it was recorded with, and all it names.
struct Flight {
    value: u64,
    jobs: Vec<Job>,
    moves: Vec<Move>,
    recorded: Recorded,
    /// Raw `ID3D12Resource` pointers written by this still-in-flight copy list (for cross-flight `COPY_DEST -> COPY_SOURCE` barriers).
    written: Vec<usize>,
    _held: Vec<Arc<Made>>,
}

type Recorded = (ID3D12CommandAllocator, ID3D12GraphicsCommandList7);

/// `DARNER_COPY_TARGETED_BARRIER=0`: restores the stock unconditional `D3D12_BARRIER_TYPE_GLOBAL` `COPY->COPY`
/// barrier on every mip-upgrade job. Default ON: elides barriers when `old` was not written earlier in the same
/// copy list (`-33.5%` copy-queue GPU time measured on live RX 6950 XT) and uses a targeted `D3D12_TEXTURE_BARRIER`
/// on `old` only when it was written earlier in the same list.
fn parse_targeted_copy_barrier(val: Option<&str>) -> bool {
    !matches!(val.map(str::trim), Some(v) if v == "0" || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("no") || v.eq_ignore_ascii_case("off"))
}

fn targeted_copy_barrier_enabled() -> bool {
    static ENABLED: LazyLock<bool> = LazyLock::new(|| parse_targeted_copy_barrier(std::env::var("DARNER_COPY_TARGETED_BARRIER").ok().as_deref()));
    *ENABLED
}

/// Emits a targeted `COPY_DEST -> COPY_SOURCE` texture barrier for `resource` on the copy queue.
#[inline]
unsafe fn copy_texture_barrier(list: &ID3D12GraphicsCommandList7, resource: &ID3D12Resource) {
    let b = [D3D12_TEXTURE_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_COPY,
        SyncAfter: D3D12_BARRIER_SYNC_COPY,
        AccessBefore: D3D12_BARRIER_ACCESS_COPY_DEST,
        AccessAfter: D3D12_BARRIER_ACCESS_COPY_SOURCE,
        LayoutBefore: D3D12_BARRIER_LAYOUT_COMMON,
        LayoutAfter: D3D12_BARRIER_LAYOUT_COMMON,
        pResource: ManuallyDrop::new(Some(resource.clone())),
        Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
        Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
    }];
    // SAFETY: valid live texture in COMMON layout on an open copy command list.
    unsafe {
        list.Barrier(&[D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_TEXTURE,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: b.as_ptr() },
        }]);
        for mut tb in b {
            ManuallyDrop::drop(&mut tb.pResource);
        }
    }
}

/// Records the copies of some jobs; `held`: what lists that name it need to live.
/// Returns `(written_resources, finer_record_us)` measuring ONLY CPU recording time for finer-mip jobs.
fn fill(
    card: &Card,
    list: &ID3D12GraphicsCommandList7,
    jobs: &[Job],
    in_flight_written: &[usize],
    held: &mut Vec<Arc<Made>>,
) -> (Vec<usize>, u64) {
    let c = &card.counts;
    let targeted = targeted_copy_barrier_enabled();
    let mut written_in_list: Vec<usize> = Vec::new();
    let mut finer_us: u64 = 0;
    for job in jobs {
        let Some(into) = job.into.there() else { continue };
        let is_finer = job.kept.is_some();
        let job_started = is_finer.then(Instant::now);
        let did_write = is_finer || !job.uploads.is_empty();
        if did_write {
            job.into.filled.store(true, Relaxed);
        }
        // SAFETY: the list names textures and buffers the jobs and `held` hold, which are kept until it has run.
        unsafe {
            if let Some((old, parts)) = &job.kept
                && let Some(old) = old.there()
            {
                let old_raw = old.resource.as_raw() as usize;
                if !targeted {
                    // Rollback path: unconditional global COPY->COPY barrier.
                    let b = [D3D12_GLOBAL_BARRIER {
                        SyncBefore: D3D12_BARRIER_SYNC_COPY,
                        SyncAfter: D3D12_BARRIER_SYNC_COPY,
                        AccessBefore: D3D12_BARRIER_ACCESS_COPY_DEST,
                        AccessAfter: D3D12_BARRIER_ACCESS_COPY_SOURCE,
                    }];
                    list.Barrier(&[D3D12_BARRIER_GROUP {
                        Type: D3D12_BARRIER_TYPE_GLOBAL,
                        NumBarriers: 1,
                        Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: b.as_ptr() },
                    }]);
                } else if written_in_list.contains(&old_raw) || in_flight_written.contains(&old_raw) {
                    // `old` was written earlier in this list OR in a still-in-flight prior copy list: emit targeted COPY_DEST -> COPY_SOURCE barrier.
                    copy_texture_barrier(list, &old.resource);
                    c.copy_barriers_targeted.fetch_add(1, Relaxed);
                } else {
                    // `old` was filled by an already-completed earlier copy list: no intra-list COPY->COPY hazard exists.
                    c.copy_barriers_elided.fetch_add(1, Relaxed);
                }
                for &(from, to) in parts {
                    list.CopyTextureRegion(&of_part(&into.resource, to), 0, 0, 0, &of_part(&old.resource, from), None);
                }
                c.parts_kept.fetch_add(parts.len() as u64, Relaxed);
                held.push(old);
            }
            for u in &job.uploads {
                for (part, rows) in &u.parts {
                    list.CopyTextureRegion(&of_part(&into.resource, *part), 0, 0, 0, &of_rows(&u.chunk.resource, *rows), None);
                }
                c.parts.fetch_add(u.parts.len() as u64, Relaxed);
                c.uploaded.fetch_add(u.bytes, Relaxed);
            }
        }
        if did_write {
            written_in_list.push(into.resource.as_raw() as usize);
        }
        if let Some(t0) = job_started {
            finer_us = finer_us.saturating_add(t0.elapsed().as_micros().min(u128::from(u64::MAX)) as u64);
        }
        held.push(into);
    }
    (written_in_list, finer_us)
}

/// See [`Card::hurry`].
pub(super) struct Hurry<'a>(&'a Card, u64);

impl Drop for Hurry<'_> {
    fn drop(&mut self) {
        let mut all = lock(&self.0.hurried);
        if let Some(at) = all.iter().position(|&h| h == self.1) {
            all.swap_remove(at);
        }
    }
}

/// How many of a frame's bytes and microseconds for finer levels are spent ([`FINER_A_FRAME`], `DARNER_MIPS_FRAME_BUDGET_US`).
#[derive(Default)]
struct Pace {
    frame: u64,
    since: Option<Instant>,
    spent: u64,
    /// Microseconds spent recording/staging non-urgent finer-level mip residency work in this frame.
    spent_us: u64,
    /// Handles nothing is held of ([`Card::hurry`]).
    hurried: Vec<u64>,
}

impl Pace {
    /// Everything may be spent again once another frame began, or none did for a while.
    fn turn(&mut self, frame: u64, now: Instant) {
        if self.frame != frame || self.since.is_none_or(|t| now.duration_since(t) >= FRAME_MOST) {
            (self.frame, self.since, self.spent, self.spent_us) = (frame, Some(now), 0, 0);
        }
    }

    fn note_finer_us(&mut self, us: u64) {
        self.spent_us = self.spent_us.saturating_add(us);
    }

    /// Which of the waiting jobs go in one list; of each its handle, whether it makes a texture finer that is shown already, and its bytes. One that
    /// shows a texture for the first time always goes. Of the finer ones as many go as the frame has bytes & time budget for, and one at least; the others wait, and
    /// with them what was asked for later for the same handles. What somebody waits for is not held ([`Card::hurry`]).
    fn picks(&mut self, jobs: impl Iterator<Item = (u64, bool, u64)>) -> Vec<bool> {
        self.picks_budgeted(jobs, at_once(), finer_a_frame(), super::files::mips_frame_budget_us())
    }

    #[cfg(test)]
    fn picks_with(&mut self, jobs: impl Iterator<Item = (u64, bool, u64)>, list_cap: u64, finer_cap: u64) -> Vec<bool> {
        self.picks_budgeted(jobs, list_cap, finer_cap, 0)
    }

    fn picks_budgeted(&mut self, jobs: impl Iterator<Item = (u64, bool, u64)>, list_cap: u64, finer_cap: u64, time_budget_us: u64) -> Vec<bool> {
        let (mut waiting, mut list) = (Vec::new(), 0);
        let time_exhausted = time_budget_us > 0 && self.spent_us >= time_budget_us;
        jobs.map(|(handle, finer, bytes)| {
            if list >= list_cap || waiting.contains(&handle) {
                return false;
            }
            if finer && !self.hurried.contains(&handle) {
                let over_bytes = bytes > 0 && self.spent > 0 && self.spent.saturating_add(bytes) > finer_cap;
                let over_time = time_exhausted && self.spent > 0;
                if over_bytes || over_time {
                    waiting.push(handle);
                    return false;
                }
            }
            self.spent = self.spent.saturating_add(if finer { bytes } else { 0 });
            list = list.saturating_add(bytes);
            true
        })
        .collect()
    }
}

/// The thread that sends textures to the card and says when they are there.
#[derive(Default)]
pub(super) struct Worker {
    pace: Pace,
    flights: VecDeque<Flight>,
    idle: Vec<Recorded>,
    tidied: Option<Instant>,
}

impl Worker {
    /// Sends what is to be sent, and gives `done` every job the card is through with, in their order. Whether it tidied up.
    pub(super) fn turn(&mut self, card: &Card, done: &mut dyn FnMut(Done)) -> bool {
        // (What the card is through with makes room for more. A card that is gone says it is through with everything.)
        // SAFETY: a plain query.
        self.land(card, unsafe { card.fence.GetCompletedValue() }, done);
        while self.flights.len() < flying() {
            let jobs = card.next(&mut self.pace);
            if jobs.is_empty() {
                break;
            }
            // (What cannot be sent is over as well: its handle must not wait for it.)
            let mut held = Vec::new();
            let in_flight: Vec<usize> = self.flights.iter().flat_map(|f| f.written.iter().copied()).collect();
            let mut written = Vec::new();
            let mut finer_us = 0u64;
            match self.record(card, |list| {
                (written, finer_us) = fill(card, list, &jobs, &in_flight, &mut held);
            }) {
                Ok((value, recorded)) => {
                    if finer_us > 0 {
                        self.pace.note_finer_us(finer_us);
                    }
                    self.flights.push_back(Flight { value, jobs, moves: Vec::new(), recorded, written, _held: held });
                }
                Err(why) => {
                    card.failed(&why);
                    self.land(card, u64::MAX, done);
                    jobs.into_iter().for_each(|j| done(Done::Filled(j)));
                }
            }
        }
        if self.flights.len() < 2 || (self.flights.len() < flying() && card.severe_holes.load(Relaxed)) {
            self.moves(card);
        }
        // SAFETY: a plain query. (A card that is gone says it is through with everything.)
        let reached = unsafe { card.fence.GetCompletedValue() };
        self.land(card, reached, done);
        let graves = std::mem::take(&mut *lock(&card.graves));
        for (resource, place) in graves {
            drop(resource);
            card.give(place);
            card.counts.alive.fetch_sub(1, Relaxed);
            card.counts.alive_bytes.fetch_sub(place.bytes, Relaxed);
        }
        let tidy = self.tidied.is_none_or(|t| t.elapsed() >= TIDY);
        if tidy {
            self.tidied = Some(Instant::now());
            Self::tidy(card);
        }
        tidy
    }

    /// Whether the card has nothing to do for us.
    #[cfg(test)]
    pub(super) fn idle(&self, card: &Card) -> bool {
        self.flights.is_empty() && lock(&card.jobs).is_empty() && lock(&card.moves).is_empty()
    }

    /// Sends some textures to other places.
    fn moves(&mut self, card: &Card) {
        let some = card.next_moves();
        if some.is_empty() {
            return;
        }
        let since = card.moving();
        // (Copies of whole textures nobody writes. What was in their places before is of no interest.)
        let (mut moves, mut held) = (Vec::with_capacity(some.len()), Vec::with_capacity(some.len()));
        let spilling = limit::beside() && card.left.load(Relaxed) < 0;
        for t in some {
            let Some(old) = t.there() else { continue };
            let compacting = since.is_none() && !spilling && !card.is_beside(old.place);
            if let Some(new) = t.make(since, compacting) {
                let copied = t.filled.load(Relaxed) || copies_all();
                if !copied {
                    // There is nothing to copy yet. What fills it may come before the card is through with this, and behind the copy it would be lost in
                    // the old place: so it goes to the new one from now on. (From pyrodonkey's Hustler-AMD / Macko Beta 6, GPL-3.0-or-later.)
                    *lock(&t.made) = Stand::There(new.clone());
                }
                held.push(old);
                moves.push(Move { tex: t, to: new, copied });
            }
        }
        let in_flight: Vec<usize> = self.flights.iter().flat_map(|f| f.written.iter().copied()).collect();
        let written: Vec<usize> = moves.iter().filter(|m| m.copied).map(|m| m.to.resource.as_raw() as usize).collect();
        // SAFETY: two textures of one description each; both are held until the list has run.
        // Emit targeted COPY_DEST -> COPY_SOURCE barrier for any `old` still written by a live prior copy flight!
        let copies = |list: &ID3D12GraphicsCommandList7| {
            for (old, m) in held.iter().zip(&moves).filter(|(_, m)| m.copied) {
                if in_flight.contains(&(old.resource.as_raw() as usize)) {
                    // SAFETY: `old` is a live texture in COMMON layout written by an active flight on this copy queue.
                    unsafe { copy_texture_barrier(list, &old.resource) };
                    card.counts.copy_barriers_targeted.fetch_add(1, Relaxed);
                }
                // SAFETY: valid matching-desc textures held until flight completes.
                unsafe { list.CopyResource(&m.to.resource, &old.resource) };
            }
        };
        match self.record(card, copies) {
            Ok((value, recorded)) => self.flights.push_back(Flight { value, jobs: Vec::new(), moves, recorded, written, _held: held }),
            Err(why) => {
                // (Nobody hears of the new places.)
                moves.into_iter().zip(held).filter(|(m, _)| !m.copied).for_each(|(m, old)| *lock(&m.tex.made) = Stand::There(old));
                card.failed(&why);
            }
        }
    }

    /// Everything until the fence's value `reached` is done.
    fn land(&mut self, card: &Card, reached: u64, done: &mut dyn FnMut(Done)) {
        while let Some(f) = self.flights.front() {
            if f.value > reached {
                break;
            }
            if reached == u64::MAX {
                // SAFETY: our fence; without an event the call returns when it has come so far.
                let _ = unsafe { card.fence.SetEventOnCompletion(f.value, HANDLE::default()) };
            }
            let f = self.flights.pop_front().expect("just seen");
            f.jobs.into_iter().for_each(|j| done(Done::Filled(j)));
            for Move { tex, to, copied } in f.moves {
                card.counts.moved.fetch_add(1, Relaxed);
                card.counts.moved_bytes.fetch_add(to.place.bytes, Relaxed);
                if copied {
                    *lock(&tex.made) = Stand::There(to);
                }
                done(Done::Moved(tex));
            }
            self.idle.push(f.recorded);
        }
    }

    fn record(&mut self, card: &Card, what: impl FnOnce(&ID3D12GraphicsCommandList7)) -> Result<(u64, Recorded), String> {
        // SAFETY: a list of our own whose last run is over.
        unsafe {
            let (allocator, list) = match self.idle.pop() {
                Some((a, l)) => {
                    a.Reset().map_err(err("the files' allocator again"))?;
                    l.Reset(&a, None).map_err(err("the files' list again"))?;
                    (a, l)
                }
                None => card.list()?,
            };
            what(&list);
            list.Close().map_err(err("the files' list"))?;
            Ok((card.execute(&list)?, (allocator, list)))
        }
    }

    /// Gives back what nobody has used for a while.
    fn tidy(card: &Card) {
        let mut gone = Vec::new();
        if !card.keep_heaps.load(Relaxed) {
            let short = card.short.load(Relaxed);
            let moving = card.moving().is_some() || (limit::beside() && card.left.load(Relaxed) < 0);
            for (kind, heaps) in lock(&card.heaps).iter_mut().enumerate() {
                let mut spare = !moving;
                for h in heaps.iter_mut() {
                    let Some(is) = h.as_mut() else { continue };
                    if is.empty.is_none() {
                        continue;
                    }
                    let closed = is.closing.is_some();
                    let mut one = spare && is.bytes == HEAP[kind];
                    let had = one;
                    card.counts.emptied.fetch_add(u64::from(closed), Relaxed);
                    if is.goes(short, &mut one) {
                        gone.extend(h.take());
                    } else if had && !one {
                        spare = false;
                    }
                }
            }
            card.choose();
        }
        let chunks = {
            let mut room = lock(&card.room);
            if room.used.is_some_and(|u| u.elapsed() >= KEPT) && room.all.len() > CHUNKS_KEPT {
                room.now = None;
                let (free, held): (Vec<_>, Vec<_>) = room.all.drain(..).partition(|c| Arc::strong_count(c) == 1);
                let mut free = free.into_iter();
                room.all = held;
                room.all.extend(free.by_ref().take(CHUNKS_KEPT));
                free.collect()
            } else {
                Vec::new()
            }
        };
        // (Outside the locks: it takes a while; offload to `pc-frees` unless VRAM is short.)
        if !gone.is_empty() || !chunks.is_empty() {
            slow::freed((gone, chunks));
        }
    }

    /// Sleeps until there is something to do.
    pub(super) fn wait(&self, card: &Card) {
        if let Some(f) = self.flights.front() {
            // SAFETY: our fence and event.
            let _ = unsafe { card.fence.SetEventOnCompletion(f.value, card.woken[1].0) };
        }
        // SAFETY: our events.
        unsafe { WaitForMultipleObjects(&[card.woken[0].0, card.woken[1].0], false, NAP.as_millis() as u32) };
    }
}

#[cfg(test)]
mod tests {
    use super::super::files_tiles::tests::{described, painted};
    use super::super::testgpu::Gpu;
    use super::*;

    #[test]
    fn stretches_are_dealt_out_the_shortest_first_and_join_again() {
        let mut s = Stretches::of(100);
        assert_eq!((s.take(30), s.take(10), s.take(40), s.take(30)), (Some(0), Some(30), Some(40), None));
        s.give(0, 30);
        s.give(40, 40);
        // 0..30, 40..100: the shortest that is long enough.
        assert_eq!((s.longest(), s.take(25), s.take(5)), (60, Some(0), Some(25)));
        s.give(30, 10);
        assert_eq!((s.longest(), s.free.clone()), (70, BTreeMap::from([(30, 70)])));
        s.give(25, 5);
        s.give(0, 25);
        assert_eq!((s.longest(), s.free.clone()), (100, BTreeMap::from([(0, 100)])));
        assert_eq!(s.take(100), Some(0));
        assert_eq!((s.longest(), s.take(1)), (0, None));
    }

    #[test]
    fn thousands_of_free_pieces_cost_no_time() {
        let mut s = Stretches::of(28_000);
        (0..28_000).for_each(|n| assert_eq!(s.take(1), Some(n)));
        (0..28_000).step_by(2).for_each(|n| s.give(n, 1));
        let began = Instant::now();
        for _ in 0..20_000 {
            let n = s.take(1).expect("one of them");
            s.give(n, 1);
        }
        assert!(began.elapsed().as_millis() < 500, "{:?}", began.elapsed());
        (1..28_000).step_by(2).for_each(|n| s.give(n, 1));
        assert_eq!(s.all(), [(0, 28_000)]);
    }

    /// The first levels of twenty 4096x4096 BC7 textures: paced at 48 MiB per frame.
    #[test]
    fn twenty_first_levels_leave_within_each_frames_bytes() {
        let (now, mut pace, mut sent) = (Instant::now(), Pace::default(), Vec::new());
        let mut waiting: Vec<(u64, bool, u64)> = (0..20).map(|n| (n, true, 16 << 20)).collect();
        while !waiting.is_empty() {
            pace.turn(sent.len() as u64 + 1, now);
            let goes = pace.picks_with(waiting.iter().copied(), AT_ONCE, FINER_A_FRAME);
            sent.push(goes.iter().filter(|&&g| g).count() * 16);
            let mut goes = goes.into_iter();
            waiting.retain(|_| goes.next() == Some(false));
            // (A second list in the same frame brings none of them.)
            assert!(!pace.picks_with(waiting.iter().copied(), AT_ONCE, FINER_A_FRAME).contains(&true));
        }
        assert_eq!(sent, [48, 48, 48, 48, 48, 48, 32]);
    }

    #[test]
    fn what_shows_a_texture_first_does_not_wait_and_each_handle_keeps_its_order() {
        let mut pace = Pace::default();
        pace.turn(1, Instant::now());
        let jobs = [(1, true, 48 << 20), (3, true, 1 << 20), (4, false, 8 << 20), (3, false, 1 << 20), (5, true, 0)];
        assert_eq!(pace.picks_with(jobs.into_iter(), AT_ONCE, FINER_A_FRAME), [true, false, true, false, true]);
    }

    #[test]
    fn a_frame_or_a_while_without_one_brings_new_bytes() {
        let (now, mut pace) = (Instant::now(), Pace::default());
        let mut goes = |frame, at| {
            pace.turn(frame, at);
            pace.picks_with([(1, true, FINER_A_FRAME)].into_iter(), AT_ONCE, FINER_A_FRAME) == [true]
        };
        assert!(goes(1, now) && !goes(1, now + FRAME_MOST / 2));
        assert!(goes(2, now + FRAME_MOST / 2) && !goes(2, now + FRAME_MOST));
        assert!(goes(2, now + FRAME_MOST / 2 + FRAME_MOST));
    }

    #[test]
    fn what_somebody_waits_for_is_not_held() {
        let mut pace = Pace { spent: FINER_A_FRAME, hurried: vec![2], ..Pace::default() };
        let jobs = [(1, true, 16 << 20), (2, true, 16 << 20), (2, true, 1 << 20), (3, true, 1 << 20)];
        assert_eq!(pace.picks_with(jobs.into_iter(), AT_ONCE, FINER_A_FRAME), [false, true, true, false]);
    }

    #[test]
    fn a_level_larger_than_a_frames_bytes_goes_first_or_waits() {
        let (now, mut pace) = (Instant::now(), Pace::default());
        pace.turn(1, now);
        assert_eq!(pace.picks_with([(1, true, 1 << 20), (2, true, 85 << 20)].into_iter(), AT_ONCE, FINER_A_FRAME), [true, false]);
        pace.turn(2, now);
        assert_eq!(pace.picks_with([(2, true, 85 << 20), (3, true, 1 << 20)].into_iter(), AT_ONCE, FINER_A_FRAME), [true, false]);
        assert_eq!(finer_a_frame_for(None), FINER_A_FRAME);
        assert_eq!(finer_a_frame_for(Some("0")), u64::MAX);
        assert_eq!(finer_a_frame_for(Some("32")), 32 << 20);
        assert_eq!(finer_a_frame_for(Some("bad")), FINER_A_FRAME);
    }

    fn settle(card: &Card, worker: &mut Worker) -> Vec<u64> {
        let mut done = Vec::new();
        loop {
            worker.turn(card, &mut |d| {
                if let Done::Filled(j) = d {
                    done.push(j.handle);
                }
            });
            if worker.idle(card) {
                return done;
            }
            worker.wait(card);
        }
    }

    /// Textures of the kinds there are in the files: filled by the copying queue in the layout they stay in, with levels of an older one, read back
    /// byte for byte, and their memory dealt out again; and the debug layer has nothing to say.
    #[test]
    fn textures_are_filled_and_read_back_as_they_were_painted() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        let mut worker = Worker::default();
        for (n, k) in [
            described(3, 512, 256, 1, 10, 98),
            described(3, 256, 256, 3, 9, 71),
            described(3, 60, 36, 1, 1, 28),
            described(3, 128, 128, 6, 8, 95),
            described(4, 64, 64, 32, 7, 28),
            described(3, 2048, 2048, 1, 12, 98),
        ]
        .into_iter()
        .enumerate()
        {
            let l = tiles::layout(&k).expect("a layout");
            let (tiled, painted) = painted(&l, 77 + n as u32);
            let read = Read { bytes: &tiled, offset: 0, image: &l, shift: 0 };
            // The levels from 2 on by themselves (of what has as many), then all, for which those are taken over.
            let first = if l.desc.mips > 4 && !tiles::volume(&l) { 2 } else { 0 };
            let old = Tex::new(&card, &k, &l, first);
            let (upload, done) = card.lay(&old, &read, &read.pieces((first, l.desc.mips)).0).expect("room");
            assert_eq!(done.len() as u32, (l.desc.mips - first) * tiles::slices(&l));
            let now = Instant::now();
            card.send(Job { handle: 1, into: old.clone(), uploads: vec![upload], kept: None, since: now });
            let new = Tex::new(&card, &k, &l, 0);
            let kept: Vec<(u32, u32)> = (first..l.desc.mips).flat_map(|m| (0..tiles::slices(&l)).map(move |s| (m, s))).filter_map(|(m, s)| Card::common(&old, &new, m, s)).collect();
            let uploads = if first > 0 { vec![card.lay(&new, &read, &read.pieces((0, first)).0).expect("room").0] } else { Vec::new() };
            card.send(Job { handle: 2, into: new.clone(), uploads, kept: Some((old.clone(), kept)), since: now });
            assert_eq!(settle(&card, &mut worker), [1, 2]);
            for level in 0..l.desc.mips {
                let want: Vec<u8> = (0..tiles::slices(&l)).flat_map(|s| painted[&(level, s)].clone()).collect();
                assert_eq!(card.read(&new, &l, level).expect("read"), want, "level {level} of {k:?}");
                assert_eq!(card.read(&old, &l, level), (level >= first).then_some(want), "level {level} of the older one");
            }
            // Views, with the file's levels.
            let mut view = [0u32; 10];
            (view[1], view[2], view[4], view[5]) = (if tiles::volume(&l) { 8 } else { 4 }, 0x1688, 1, l.desc.mips - 1);
            if l.desc.mips > 1 {
                let w = old.view(Some(&view)).expect("a view");
                assert_eq!((w[0], w[4], w[5]), (k[8], 1u32.max(first) - first, l.desc.mips - first.max(1)));
            }
            assert!(new.view(None).is_some());
            view[1] = if tiles::volume(&l) { 4 } else { 8 };
            assert!(new.view(Some(&view)).is_none(), "other dimensions");
            view[1] = 9;
            assert_eq!(new.view(Some(&view)).is_some(), l.slices == 6 && !tiles::volume(&l), "a cube");
        }
        println!("{}", card.line());
        let (all, _) = card.memory();
        settle(&card, &mut worker);
        assert_eq!(card.memory(), (all, all), "all of it is free again");
        // (Four of the older ones were asked for the two levels they do not have.)
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 4 * 2), "{:?}", lock(&card.failures));
        println!("{:?}", card.budget());
    }

    /// While the card is behind, what comes waits for the next list and goes in it together; the order stays, and nothing is lost.
    #[test]
    fn a_card_that_is_behind_gets_few_lists_with_much_in_them() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        let mut worker = Worker::default();
        // SAFETY: a plain creation.
        let gate: ID3D12Fence = unsafe { gpu.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.expect("a fence");
        // SAFETY: our queue and fence.
        unsafe { card.queue.Wait(&gate, 1) }.expect("a wait");
        let k = described(3, 60, 36, 1, 1, 28);
        let l = tiles::layout(&k).expect("a layout");
        let (tiled, painted) = painted(&l, 9);
        let read = Read { bytes: &tiled, offset: 0, image: &l, shift: 0 };
        let mut textures = Vec::new();
        let mut order = Vec::new();
        let mut take = |d: Done| {
            if let Done::Filled(j) = d {
                order.push(j.handle);
            }
        };
        for n in 0..200 {
            let t = Tex::new(&card, &k, &l, 0);
            let upload = card.lay(&t, &read, &read.pieces((0, l.desc.mips)).0).expect("room").0;
            card.send(Job { handle: n, into: t.clone(), uploads: vec![upload], kept: None, since: Instant::now() });
            worker.turn(&card, &mut take);
            textures.push(t);
        }
        assert_eq!((worker.flights.len(), lock(&card.jobs).len()), (FLYING, 200 - FLYING));
        // SAFETY: our fence.
        unsafe { gate.Signal(1) }.expect("a signal");
        while !worker.idle(&card) {
            worker.wait(&card);
            worker.turn(&card, &mut take);
        }
        assert_eq!(order, (0..200).collect::<Vec<u64>>());
        assert_eq!(card.counts.lists.load(Relaxed), FLYING as u64 + 1, "the rest goes in one");
        assert!(textures.iter().all(|t| card.read(t, &l, 0).as_ref() == Some(&painted[&(0, 0)])));
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 0));
    }

    /// A texture has its place before the card fills it, and may have to leave that in between: what it is filled with then goes to where it lies next.
    #[test]
    fn one_that_moves_before_it_is_filled_is_filled_where_it_lies_then() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        let mut worker = Worker::default();
        let k = described(3, 256, 256, 1, 9, 98);
        let l = tiles::layout(&k).expect("a layout");
        let (tiled, pieces) = painted(&l, 11);
        let read = Read { bytes: &tiled, offset: 0, image: &l, shift: 0 };
        let same = |t: &Tex| (0..l.desc.mips).all(|level| card.read(t, &l, level).expect("read") == pieces[&(level, 0)]);
        for filled_before in [false, true] {
            // (As the thread that lays its rows out leaves it.)
            let t = Tex::new(&card, &k, &l, 0);
            let upload = card.lay(&t, &read, &read.pieces((0, l.desc.mips)).0).expect("room").0;
            let was = t.there().expect("a texture").place;
            let mut job = Some(Job { handle: 1, into: t.clone(), uploads: vec![upload], kept: None, since: Instant::now() });
            if filled_before {
                card.send(job.take().expect("a job"));
                settle(&card, &mut worker);
            }
            // Its heap is to become empty, and the worker sends what lies there elsewhere; only then the rows come.
            lock(&card.heaps).iter_mut().flatten().flatten().for_each(|h| h.closing = Some(Instant::now()));
            lock(&card.moves).push_back(Arc::downgrade(&t));
            worker.moves(&card);
            job.into_iter().for_each(|j| card.send(j));
            settle(&card, &mut worker);
            assert!(t.there().expect("a texture").place != was, "it lies elsewhere");
            assert!(same(&t), "filled before it moved: {filled_before}");
        }
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 0));
    }

    /// ... and may have to leave the next place as well, before the card is through with the first move: only the last place counts.
    #[test]
    fn one_that_moves_twice_before_it_is_filled_is_filled_where_it_stays() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        let mut worker = Worker::default();
        let k = described(3, 256, 256, 1, 9, 98);
        let l = tiles::layout(&k).expect("a layout");
        let (tiled, pieces) = painted(&l, 13);
        let read = Read { bytes: &tiled, offset: 0, image: &l, shift: 0 };
        let t = Tex::new(&card, &k, &l, 0);
        let upload = card.lay(&t, &read, &read.pieces((0, l.desc.mips)).0).expect("room").0;
        let place = || t.there().expect("a texture").place;
        let mut places = vec![place()];
        for _ in 0..2 {
            lock(&card.heaps).iter_mut().flatten().flatten().for_each(|h| h.closing = Some(Instant::now()));
            lock(&card.moves).push_back(Arc::downgrade(&t));
            worker.moves(&card);
            places.push(place());
        }
        assert!(places[0] != places[1] && places[1] != places[2] && worker.flights.len() == 2, "{places:?}");
        // The card is through with the first move, and what fills the texture comes before the worker hears of the second.
        let first = worker.flights[0].value;
        // SAFETY: our fence; without an event the call returns when it has come so far.
        unsafe { card.fence.SetEventOnCompletion(first, HANDLE::default()) }.expect("the first move");
        worker.land(&card, first, &mut |_| ());
        assert_eq!(place(), places[2], "it stays where it was sent last");
        card.send(Job { handle: 1, into: t.clone(), uploads: vec![upload], kept: None, since: Instant::now() });
        settle(&card, &mut worker);
        assert_eq!(place(), places[2]);
        assert!((0..l.desc.mips).all(|level| card.read(&t, &l, level).expect("read") == pieces[&(level, 0)]));
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 0));
    }

    /// With no room left on the card textures go beside it, and come back when there is room; they are the same everywhere.
    #[test]
    fn what_the_card_has_no_room_for_lies_beside_it() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        card.keep_heaps.store(false, Relaxed);
        let mut worker = Worker::default();
        let k = described(3, 1024, 1024, 1, 11, 98);
        let l = tiles::layout(&k).expect("a layout");
        let (tiled, painted) = painted(&l, 5);
        let read = Read { bytes: &tiled, offset: 0, image: &l, shift: 0 };
        let mut textures = Vec::new();
        let mut fill = |worker: &mut Worker, n: u64| {
            let t = Tex::new(&card, &k, &l, 0);
            let upload = card.lay(&t, &read, &read.pieces((0, l.desc.mips)).0).expect("room").0;
            card.send(Job { handle: n, into: t.clone(), uploads: vec![upload], kept: None, since: Instant::now() });
            settle(&card, worker);
            textures.push(t);
        };
        limit::set_beside(true);
        card.left.store(i64::MAX, Relaxed);
        fill(&mut worker, 0);
        assert_eq!((card.memory().0, card.memory_beside().0), (HEAP[1], 0));
        // (What is free of a heap on the card is taken first.)
        card.left.store(0, Relaxed);
        (1..40).for_each(|n| fill(&mut worker, n));
        assert_eq!(card.memory().0, HEAP[1]);
        assert!(card.memory_beside().0 >= HEAP[1], "{}", card.line());
        // More than the card is to have: what is left there goes as well.
        card.left.store(-1, Relaxed);
        let mut until = |so: &dyn Fn() -> bool| {
            let began = Instant::now();
            while !so() && began.elapsed() < Duration::from_secs(5) {
                worker.turn(&card, &mut |_| ());
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(so(), "{}", card.line());
        };
        until(&|| card.memory().0 == 0);
        for t in &textures {
            assert_eq!(card.read(t, &l, 0).expect("read"), painted[&(0, 0)]);
        }
        // Room again.
        card.left.store(1 << 40, Relaxed);
        until(&|| card.memory_beside().0 == 0);
        limit::set_beside(false);
        for t in &textures {
            assert_eq!(card.read(t, &l, 0).expect("read"), painted[&(0, 0)]);
        }
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 0), "{:?}", lock(&card.failures));
    }

    /// Many textures, most of which go again: those that are left move together, are the same as before, and the memory goes back.
    #[test]
    fn what_is_left_in_many_heaps_moves_into_few() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        card.keep_heaps.store(false, Relaxed);
        let mut worker = Worker::default();
        let kinds = [described(3, 1024, 1024, 1, 11, 98), described(3, 128, 128, 1, 8, 28)];
        let mut all = Vec::new();
        for n in 0..960u32 {
            let k = kinds[usize::from(n >= 160)];
            let l = tiles::layout(&k).expect("a layout");
            let t = Tex::new(&card, &k, &l, 0);
            // (A few are looked into later.)
            let shown = n % 40 == 7;
            let mut painted_ = BTreeMap::new();
            let mut uploads = Vec::new();
            if shown {
                let (tiled, pieces) = painted(&l, n);
                let read = Read { bytes: &tiled, offset: 0, image: &l, shift: 0 };
                uploads.push(card.lay(&t, &read, &read.pieces((0, l.desc.mips)).0).expect("room").0);
                painted_ = pieces;
            }
            card.send(Job { handle: u64::from(n), into: t.clone(), uploads, kept: None, since: Instant::now() });
            all.push((t, l, painted_));
        }
        settle(&card, &mut worker);
        let (before, _) = card.memory();
        let was: Vec<Arc<Made>> = all.iter().filter(|(.., p)| !p.is_empty()).filter_map(|(t, ..)| t.there()).collect();
        // One of eight stays, among them those that are looked into.
        let mut n = 0;
        all.retain(|(.., p)| {
            n += 1;
            n % 8 == 0 || !p.is_empty()
        });
        let began = Instant::now();
        let mut moved = 0;
        while began.elapsed() < Duration::from_secs(8) {
            worker.turn(&card, &mut |d| moved += usize::from(matches!(d, Done::Moved(_))));
            worker.wait(&card);
            // (What was shown is held for some frames in the game.)
            let (all, free) = card.memory();
            if was.is_empty() && all < before / 3 && free < all / 2 {
                break;
            }
            if began.elapsed() > Duration::from_secs(1) && !was.is_empty() {
                break;
            }
        }
        drop(was);
        while began.elapsed() < Duration::from_secs(8) && card.memory().0 >= before / 3 {
            worker.turn(&card, &mut |d| moved += usize::from(matches!(d, Done::Moved(_))));
            worker.wait(&card);
        }
        println!("{} -> {} MiB, {moved} moved: {}", before >> 20, card.memory().0 >> 20, card.line());
        assert!(moved > 20 && card.memory().0 < before / 3, "{}", card.line());
        settle(&card, &mut worker);
        for (t, l, pieces) in all.iter().filter(|(.., p)| !p.is_empty()) {
            for level in 0..l.desc.mips {
                assert!(card.read(t, l, level).expect("read") == pieces[&(level, 0)], "level {level}");
            }
        }
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 0));
    }

    /// Windows moved something out: when there is room all textures move into heaps of their own time, and are the same as before. Only when more is outside
    /// than was left the last time do they move again.
    #[test]
    fn what_windows_moved_out_comes_back_in_new_heaps() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        card.keep_heaps.store(false, Relaxed);
        let mut worker = Worker::default();
        let kinds = [described(3, 1024, 1024, 1, 11, 98), described(3, 128, 128, 1, 8, 28)];
        let mut all = Vec::new();
        for n in 0..120u32 {
            let k = kinds[usize::from(n >= 60)];
            let l = tiles::layout(&k).expect("a layout");
            let t = Tex::new(&card, &k, &l, 0);
            let (tiled, pieces) = painted(&l, n);
            let read = Read { bytes: &tiled, offset: 0, image: &l, shift: 0 };
            let uploads = vec![card.lay(&t, &read, &read.pieces((0, l.desc.mips)).0).expect("room").0];
            card.send(Job { handle: u64::from(n), into: t.clone(), uploads, kept: None, since: Instant::now() });
            all.push((t, l, pieces));
            settle(&card, &mut worker);
        }
        let (before, _) = card.memory();
        let (much, room) = (900 << 20, 8 << 30);
        let state = |card: &Card| lock(&card.back).0;
        // No room; then too little outside; then room, but not for long yet.
        card.fetch_back(much, room, room);
        card.fetch_back(OUTSIDE - 1, 0, room);
        assert!(matches!(state(&card), Back::No));
        card.fetch_back(much, 0, room);
        card.fetch_back(much, 0, room);
        assert!(matches!(state(&card), Back::Wanted(_)));
        let long_ago = Instant::now() - STEADY;
        lock(&card.back).0 = Back::Wanted(long_ago);
        card.fetch_back(much, 0, room);
        let since = card.moving().expect("they move");
        let (began, mut moved) = (Instant::now(), 0);
        while card.moving().is_some() && began.elapsed() < Duration::from_secs(20) {
            worker.turn(&card, &mut |d| moved += usize::from(matches!(d, Done::Moved(_))));
            worker.wait(&card);
        }
        settle(&card, &mut worker);
        assert!(matches!(state(&card), Back::Over(..)), "{}", card.line());
        assert_eq!(moved, all.len(), "{}", card.line());
        assert!(lock(&card.heaps).iter().flatten().flatten().all(|h| h.born >= since), "{}", card.line());
        assert!(card.memory().0 <= before + 2 * HEAP[1], "{} -> {}", before >> 20, card.memory().0 >> 20);
        for (t, l, pieces) in &all {
            assert!((0..l.desc.mips).all(|level| card.read(t, l, level).expect("read") == pieces[&(level, 0)]));
        }
        // Something else stays outside: that is no reason to do it again, more than that is.
        lock(&card.back).0 = Back::Over(long_ago, much);
        card.fetch_back(500 << 20, 0, room);
        card.fetch_back(500 << 20, 0, room);
        assert!(matches!(state(&card), Back::No));
        card.fetch_back(much, 0, room);
        assert!(matches!(state(&card), Back::Wanted(_)));
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 0));
    }

    /// Of an sRGB texture and one without a kind of numbers, views of every kind its bits are read as.
    #[test]
    fn a_texture_shows_as_any_of_its_family() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        for (format, views, not) in [(99, vec![98, 99, 0], 71), (70, vec![71, 72], 0), (29, vec![28, 29, 30], 24)] {
            let k = described(3, 64, 64, 1, 7, format);
            let t = Tex::new(&card, &k, &tiles::layout(&k).expect("a layout"), 1);
            let made = t.there().expect("a texture");
            let heap: ID3D12DescriptorHeap = {
                let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 1, ..Default::default() };
                // SAFETY: a plain creation.
                unsafe { gpu.device.CreateDescriptorHeap(&desc) }.expect("a heap")
            };
            let view = |f: u32| t.view(Some(&[f, 4, 0x1688, 0, 0, 7, 0, 0, 0, 0]));
            for f in views {
                let w = view(f).unwrap_or_else(|| panic!("{format} as {f}"));
                assert_eq!((w[4], w[5]), (0, 6));
                let desc = super::super::textures::as_desc::<D3D12_SHADER_RESOURCE_VIEW_DESC, 10>(&w);
                // SAFETY: a view of a live texture in a heap of ours.
                unsafe { gpu.device.CreateShaderResourceView(&made.resource, Some(&desc), heap.GetCPUDescriptorHandleForHeapStart()) };
            }
            assert!(view(not).is_none(), "{format} as {not}");
        }
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    /// With `keep_heaps` enabled (Wine/vkd3d-proton), `tidy` neither queues compaction moves nor drops empty heaps,
    /// while freed texture stretches are still reclaimed and reused in-place.
    #[test]
    fn keep_heaps_skips_compaction_and_retains_empty_heaps_for_reuse() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        card.keep_heaps.store(true, Relaxed);
        card.short.store(true, Relaxed);
        let mut worker = Worker::default();
        let k = described(3, 128, 128, 1, 8, 28);
        let l = tiles::layout(&k).expect("a layout");
        let mut all: Vec<Arc<Tex>> = (0..120).map(|_| Tex::new(&card, &k, &l, 0)).collect();
        for t in &all {
            assert!(t.there().is_some());
        }
        let (before_all, _) = card.memory();
        assert!(before_all >= 2 * HEAP[0], "expected multiple small heaps, got {}", card.line());
        // Drop most textures so at least one heap becomes empty or eligible for compaction.
        all.truncate(10);
        let mut moved = 0;
        for _ in 0..4 {
            worker.tidied = None;
            worker.turn(&card, &mut |d| moved += usize::from(matches!(d, Done::Moved(_))));
            worker.wait(&card);
        }
        let (after_all, after_free) = card.memory();
        assert_eq!(moved, 0, "keep_heaps must not compact/move textures: {}", card.line());
        assert_eq!(card.counts.emptied.load(Relaxed), 0, "keep_heaps must not empty heaps: {}", card.line());
        assert_eq!(after_all, before_all, "keep_heaps must retain allocated heaps: {}", card.line());
        assert!(after_free > 0, "freed stretches must return to heap free lists: {}", card.line());
        // Re-allocating textures reuses existing heap stretches without growing total heap bytes.
        let reused: Vec<Arc<Tex>> = (0..60).map(|_| Tex::new(&card, &k, &l, 0)).collect();
        for t in &reused {
            assert!(t.there().is_some());
        }
        assert_eq!(card.memory().0, before_all, "reused allocations should fit in retained heaps: {}", card.line());
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 0));
    }

    /// Wave 10: mip upgrades whose `old` texture was filled in a previous copy list elide the global `COPY->COPY`
    /// barrier cleanly, while same-list chained mip upgrades emit a targeted `D3D12_TEXTURE_BARRIER` on `old` only
    /// with zero D3D12 complaints and bit-exact pixels.
    #[test]
    fn targeted_copy_barrier_elides_cross_list_and_syncs_same_list_upgrades() {
        assert!(parse_targeted_copy_barrier(None));
        assert!(parse_targeted_copy_barrier(Some("1")));
        assert!(!parse_targeted_copy_barrier(Some("0")));
        assert!(!parse_targeted_copy_barrier(Some("off")));

        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        let mut worker = Worker::default();
        let k = described(3, 128, 128, 1, 8, 28);
        let l = tiles::layout(&k).expect("a layout");
        let (tiled, painted) = painted(&l, 77);
        let read = Read { bytes: &tiled, offset: 0, image: &l, shift: 0 };

        // Case 1: Cross-list mip upgrade (t1 uploaded & settled in list 1; t2 keeps mips 2..8 from t1 in list 2 -> barrier elided!).
        let t1 = Tex::new(&card, &k, &l, 2);
        let u1 = card.lay(&t1, &read, &read.pieces((2, l.desc.mips)).0).expect("room").0;
        card.send(Job { handle: 10, into: t1.clone(), uploads: vec![u1], kept: None, since: Instant::now() });
        settle(&card, &mut worker);

        let t2 = Tex::new(&card, &k, &l, 0);
        let u2 = card.lay(&t2, &read, &read.pieces((0, 2)).0).expect("room").0;
        let kept_parts: Vec<(u32, u32)> = (2..l.desc.mips).map(|m| (m - 2, m)).collect();
        card.send(Job { handle: 10, into: t2.clone(), uploads: vec![u2], kept: Some((t1.clone(), kept_parts)), since: Instant::now() });
        settle(&card, &mut worker);
        if targeted_copy_barrier_enabled() {
            assert_eq!(card.counts.copy_barriers_elided.load(Relaxed), 1, "cross-list upgrade must elide barrier");
            assert_eq!(card.counts.copy_barriers_targeted.load(Relaxed), 0);
        }
        for level in 0..l.desc.mips {
            assert_eq!(card.read(&t2, &l, level).expect("read"), painted[&(level, 0)], "cross-list level {level}");
        }

        // Case 2: Same-list chained upgrade (t3 uploaded + t4 keeps mips from t3 in the SAME copy list -> targeted texture barrier!).
        let t3 = Tex::new(&card, &k, &l, 2);
        let u3 = card.lay(&t3, &read, &read.pieces((2, l.desc.mips)).0).expect("room").0;
        let t4 = Tex::new(&card, &k, &l, 0);
        let u4 = card.lay(&t4, &read, &read.pieces((0, 2)).0).expect("room").0;
        let kept_same: Vec<(u32, u32)> = (2..l.desc.mips).map(|m| (m - 2, m)).collect();
        card.send(Job { handle: 20, into: t3.clone(), uploads: vec![u3], kept: None, since: Instant::now() });
        card.send(Job { handle: 21, into: t4.clone(), uploads: vec![u4], kept: Some((t3.clone(), kept_same)), since: Instant::now() });
        settle(&card, &mut worker);
        if targeted_copy_barrier_enabled() {
            assert_eq!(card.counts.copy_barriers_targeted.load(Relaxed), 1, "same-list chained upgrade must emit targeted texture barrier");
        }
        for level in 0..l.desc.mips {
            assert_eq!(card.read(&t4, &l, level).expect("read"), painted[&(level, 0)], "same-list level {level}");
        }
        assert!(card.line().contains("copy barriers elided"));
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 0));
    }

    #[test]
    fn wave13_mips_frame_time_budget_defers_excess_finer_uploads_until_next_frame() {
        let now = Instant::now();
        let mut pace = Pace::default();
        pace.turn(1, now);
        // First finer job goes even with a tight 3 ms budget; then recording crosses 3 ms.
        assert_eq!(pace.picks_budgeted([(10, true, 4 << 20)].into_iter(), AT_ONCE, FINER_A_FRAME, 3000), [true]);
        pace.note_finer_us(3200);
        // Excess non-urgent finer upgrade is deferred, while first-show (`finer == false`) & hurried jobs still go!
        pace.hurried.push(30);
        let jobs = [(20, true, 4 << 20), (25, false, 4 << 20), (30, true, 4 << 20), (20, false, 1 << 20)];
        assert_eq!(pace.picks_budgeted(jobs.into_iter(), AT_ONCE, FINER_A_FRAME, 3000), [false, true, true, false]);
        // Next frame resets both byte & microsecond budgets cleanly.
        pace.turn(2, now);
        assert_eq!(pace.picks_budgeted([(20, true, 4 << 20)].into_iter(), AT_ONCE, FINER_A_FRAME, 3000), [true]);
    }

    #[test]
    fn a_full_card_keeps_one_empty_heap_for_a_moment_and_severe_holes_thresholds_hold() {
        assert!(!severe_holes(512 << 20, 200 << 20));
        assert!(!severe_holes(1024 << 20, 256 << 20));
        assert!(severe_holes(768 << 20, 256 << 20));

        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        if card.keep_heaps.load(Relaxed) {
            return;
        }
        card.short.store(true, Relaxed);
        // Allocate two separate small heaps by holding > 4 MiB across two textures or forcing two small-tier heaps.
        let k = described(3, 512, 512, 1, 1, 28); // 1 MiB RGBA8 -> large tier (`HEAP[1] = 32 MiB`)
        let l = tiles::layout(&k).expect("layout");
        let mut group1 = Vec::new();
        let mut group2 = Vec::new();
        for _ in 0..32 {
            let t = Tex::new(&card, &k, &l, 0);
            assert!(t.there().is_some());
            group1.push(t);
        }
        for _ in 0..32 {
            let t = Tex::new(&card, &k, &l, 0);
            assert!(t.there().is_some());
            group2.push(t);
        }
        assert_eq!(card.memory().0, 2 * HEAP[1]);
        // Drop both groups so two `32 MiB` heaps become empty under `short == true`; `tidy` keeps ONE spare and frees the second!
        let mut worker = Worker::default();
        drop(group1);
        drop(group2);
        worker.turn(&card, &mut |_| {});
        Worker::tidy(&card);
        assert_eq!(card.memory(), (HEAP[1], HEAP[1]), "exactly one empty spare heap must stay under short VRAM");
        assert!(!card.severe_holes.load(Relaxed), "empty spare heap must not count toward severe_holes");
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 0));
    }

    #[test]
    fn wave32_allocation_info_cache_matches_driver_and_reuses_shapes() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        let desc = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: 512,
            Height: 512,
            DepthOrArraySize: 1,
            MipLevels: 10,
            Format: DXGI_FORMAT_BC7_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            ..Default::default()
        };
        let first = card.allocation_info(&desc);
        let second = card.allocation_info(&desc);
        // SAFETY: read-only driver query for comparison.
        let direct = unsafe { card.device.GetResourceAllocationInfo2(0, 1, &desc, None) };
        assert_eq!((first.SizeInBytes, first.Alignment), (direct.SizeInBytes, direct.Alignment));
        assert_eq!((second.SizeInBytes, second.Alignment), (direct.SizeInBytes, direct.Alignment));
        assert_eq!(card.alloc_info.read().unwrap().len(), 1, "identical texture shape must reuse single cache entry");
        assert!(gpu.complaints().is_empty());
    }
}
