//! The title's address space on the card (`docs/PC_RENDER.md`, "Memory").
//!
//! The engine keeps one kind of address for the processor and the graphics chip, does arithmetic on it and stores it in views, tables and
//! root arguments. So the card gets the same space: reserved buffers ("windows") over every address the title can have ([`SPAN`]). A window
//! begins every [`STEP`] and is twice as long, so whatever begins in one and is no longer than a step ends in it; the byte at title address
//! `a` is byte `a % STEP` of window `a / STEP`. Turning an address into the card's is one table entry and one addition.
//!
//! (One buffer over all of it would do without the table, and shaders and address writes take it, but the driver of the card this was
//! written on cuts the offsets of copy commands to 32 bits: a copy from 5 GiB read what lies at 1 GiB. No offset here passes 32 bits.)
//!
//! Card memory stands behind the parts that hold buffers, [`GRANULE`] by granule (the pages the engine's streaming allocator works in),
//! from the first time a buffer lies there ([`Space::hold`]) to a few frames after the last one there went ([`Space::let_go`]). It is
//! memory of the card that the processor writes in place (an upload heap on the card, "resizable BAR"), in heaps of [`HEAP`] bytes that go
//! back to the card some seconds after the last buffer in them went (a thread makes them ahead and lets them go, [`Space::work`]): what the
//! engine writes for the
//! card is copied there once, at the end of its write window, with no staging, no copy list and no order between queues to keep. That is
//! right for the reason it was right on the console: the engine never writes what a list in flight still reads. The engine's block for a
//! frame's small things is that memory itself as far as the engine only writes there ([`Space::arena`]): nothing of it is copied. What it
//! reads there too is ordinary memory, with a copy on the card ([`super::cached`]).
//!
//! What processor and card both use at any time (results the processor reads, memory it writes with no window around it) is the title's own
//! memory on the card too: a buffer of ours lies over it in place ([`Space::show`]), so both see each other's writes as on the console. The
//! card reaches it over the bus, which is for small things. (The driver takes such memory for buffers of their own and not for the windows'
//! tiles; so an address in it leads to the buffer over it.) The title's heaps are sections of Windows', which are opened whole and by their
//! handles: opening memory by its address loses what others write there meanwhile ([`crate::system::pieces`]). But only the granules somebody
//! asked for are the title's from then on, and who asked is kept ([`Wants`]): where nobody needs that memory (any more), a buffer that does not
//! either gets the card's instead ([`Space::hold`]). Else the engine's largest buffers would end up behind the bus, one after the other.
//!
//! The finished programs name constants by a short address, below 2 GiB ([`SHORT`]). Constants that lie higher get a second address there
//! that shows the same memory ([`Space::short`]): addresses nobody else is given, because we take them from the process first. What is
//! shown in place has none, however low it lies: constants there (the engine writes a draw's into heaps of the frame's in its own memory) are
//! copied into memory of ours that has ([`Space::near`]).
//!
//! The card counts a typed view's texels from its buffer's beginning. Texels of three floats begin on any four bytes of the game's buffers,
//! and a window's beginning is no multiple of 12. So the windows can begin one or two granules earlier as well ([`Space::on_twelve`]): a
//! granule is 4 bytes more than a multiple of 12, and one of the three fits.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU16, AtomicU32, AtomicU64, AtomicUsize, Ordering::AcqRel, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::System::Memory::*;
use windows::core::{HSTRING, Interface};

use super::cached::Cached;
use super::card;
use super::cvv;
use super::files;
use super::files_card::Stretches;
use super::mapper::{Mapper, Row};
use super::slow::{self, On};
use super::views::Mapped;
use crate::d3d::err;
use crate::system::pieces;

/// Title addresses lie below this, as all of a program's do. (The title's own heaps lie where Windows puts them: terabytes up.)
pub(crate) const SPAN: u64 = 1 << 47;
/// How far apart the windows begin, and the longest thing that surely lies in one.
pub(crate) const STEP: u64 = 2 << 30;
/// How much is given memory at a time: a tile of the card's.
pub(crate) const GRANULE: u64 = 64 << 10;
/// Granules between the beginnings of two windows.
const PER: u64 = STEP / GRANULE;
/// The size of a standard heap whose granules are dealt out one by one (`64` tiles).
const HEAP: u64 = 4 << 20;
/// Large tiered heap (`256` tiles) used on `>= 12 GiB` VRAM cards for `5..=16 MiB` streaming buffers,
/// giving 1 `UpdateTileMappings` call and contiguous ReBAR CPU pointers across `5..=16 MiB` buffers.
const LARGE_HEAP: u64 = 16 << 20;
const HEAP_TILES: u32 = (HEAP / GRANULE) as u32;
/// `16 MiB` large heaps start at `80` tiles (`5 MiB`, preserving `4..5 MiB` heap-retirement granularity),
/// while Wave 22 adds neighbor-tile contiguous extension + dedicated contiguous `16..32 MiB` heaps (`257..=512` tiles) on `>= 12 GiB` VRAM!
const LARGE_HEAP_MIN_TILES: u32 = 80; // 5..16 MiB (80..=256 tiles)
const LARGE_HEAP_TILES: u32 = (LARGE_HEAP / GRANULE) as u32;
const XL_HEAP_MAX_TILES: u32 = 512; // 16..32 MiB (257..=512 tiles)

fn large_heap_enabled_for(vram_bytes: u64, short: bool, env: Option<&str>) -> bool {
    if short || vram_bytes < LARGE_VRAM {
        return false;
    }
    !env.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"))
}

/// `DARNER_PC_LARGE_HEAP=0`: disable tiered `16 MiB` heaps on `>= 12 GiB` VRAM GPUs (use `4 MiB` heaps only).
fn large_heap_enabled() -> bool {
    static VRAM: OnceLock<u64> = OnceLock::new();
    let vram = *VRAM.get_or_init(|| card::get().map_or_else(card::memory_of_the_first, |c| c.memory));
    static ENV: OnceLock<Option<String>> = OnceLock::new();
    let env = ENV.get_or_init(|| std::env::var("DARNER_PC_LARGE_HEAP").ok());
    large_heap_enabled_for(vram, card::short(), env.as_deref())
}
/// Frames such a heap stays with nothing in it.
/// Wave 32: lowered 300 -> 120 frames (~2.5–4 s) so idle 4 MiB / 16 MiB ReBAR heaps return to VRAM promptly.
const KEPT: u64 = 120;
/// `DARNER_PC_LEFT_TWICE=1`: a granule left twice goes with the first leave, as before (for bisecting).
fn left_twice() -> bool {
    static AS_BEFORE: OnceLock<bool> = OnceLock::new();
    *AS_BEFORE.get_or_init(|| std::env::var("DARNER_PC_LEFT_TWICE").is_ok_and(|v| v.trim() == "1"))
}
/// With fewer free granules than this, heaps are made ahead of need (`32 MiB` on `<12 GiB` VRAM or under memory pressure;
/// Wave 32: `96 MiB` on `>=12 GiB` cards — still 3x `LOW_SHORT` so zero city-block stalls while saving ~96 MiB of idle
/// ReBAR heap headroom for `files.rs`; override via `DARNER_PC_SPACE_LOW_MIB`).
const LOW_SHORT: usize = (32 << 20) / GRANULE as usize;
#[cfg(test)]
const LOW_LARGE: usize = (96 << 20) / GRANULE as usize;
/// VRAM threshold above which the larger pre-allocation floor is used.
const LARGE_VRAM: u64 = 12 << 30;
/// Idle heaps kept for good above the pre-allocation floor (`+4` prevents alloc/free thrashing at the `KEPT` boundary).
const SPARE_SHORT: usize = 12;

fn floor_for(vram_bytes: u64, short: bool, env_mib: Option<&str>) -> (usize, usize) {
    if short {
        return (LOW_SHORT, SPARE_SHORT);
    }
    let low_mib = env_mib
        .and_then(|v| v.trim().parse::<usize>().ok())
        .map(|m| m.clamp(16, 512))
        .unwrap_or(if vram_bytes >= LARGE_VRAM { 96 } else { 32 });
    let low = (low_mib << 20) / GRANULE as usize;
    let low_heaps = (low as u64 * GRANULE).div_ceil(HEAP) as usize;
    let spare = (low_heaps + 4).max(SPARE_SHORT);
    (low, spare)
}

fn prealloc_floor() -> (usize, usize) {
    static VRAM: OnceLock<u64> = OnceLock::new();
    let vram = *VRAM.get_or_init(|| card::get().map_or_else(card::memory_of_the_first, |c| c.memory));
    static ENV: OnceLock<Option<String>> = OnceLock::new();
    let env = ENV.get_or_init(|| std::env::var("DARNER_PC_SPACE_LOW_MIB").ok());
    floor_for(vram, card::short(), env.as_deref())
}
/// The most blocks of the title's memory that the card is shown.
const SHOWS: usize = 4096;
/// How much is taken at the most until two kinds of memory lie in a row.
const TRIED: u64 = 3 << 30;
/// Frames after which no list reads what was let go any more.
const FRAMES: u64 = 6;
/// In [`Part::shown_at`]: nobody needs the title's own memory there (any more).
const LOOSE: u16 = 1 << 15;
/// Likewise: nobody but those who had an address alone ([`Wants::Always`]). A buffer of the card's may take the place of either.
const NAMED: u16 = 1 << 14;
/// What is left of it is the block's number and one.
const BLOCK: u16 = NAMED - 1;
/// Addresses below this have the short form.
pub(crate) const SHORT: u64 = 0x7fff_0000;
/// `MEM_TOP_DOWN`: from the highest free addresses on (low ones are what the title gets for its own 32-bit requests).
const MEM_TOP_DOWN: u32 = 0x10_0000;
/// How much of them we ask for, the first that is to be had.
const SECOND: [u64; 5] = [1 << 30, 768 << 20, 512 << 20, 256 << 20, 128 << 20];
/// Reserved at the end of `Second` exclusively for lasting constant copies & `TABLES` (`Space::near` / `Kept`, Wave 31 raised to `128 MiB` for `TABLES = 128 MiB`).
const ASIDE: u32 = (128 << 20) / GRANULE as u32;

/// Memory of the card that the processor writes in place.
const UPLOAD: D3D12_HEAP_PROPERTIES = D3D12_HEAP_PROPERTIES {
    Type: D3D12_HEAP_TYPE_GPU_UPLOAD,
    CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
    MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
    CreationNodeMask: 0,
    VisibleNodeMask: 0,
};

struct Heap {
    heap: ID3D12Heap,
    /// Kept: its mapping is where the processor writes.
    _whole: ID3D12Resource,
    cpu: usize,
    bytes: u64,
}

/// A heap by its number.
struct Tiles {
    /// (Gone when nothing was in it for a while.)
    heap: Option<Heap>,
    /// How many of its tiles are dealt out.
    used: u32,
    /// Total tile capacity (`HEAP_TILES` = 64 for standard `4 MiB` heaps, `LARGE_HEAP_TILES` = 256 for `16 MiB` heaps).
    capacity: u32,
    /// For each tile the places in the windows it was mapped to; some show another one by now. None for a heap that is somebody's as a whole:
    /// that stays for good.
    shows: Vec<Vec<Place>>,
}

impl Tiles {
    fn whole(heap: Heap) -> Tiles {
        let capacity = (heap.bytes / GRANULE) as u32;
        Tiles { heap: Some(heap), used: 0, capacity, shows: Vec::new() }
    }
    fn dealt(heap: Heap) -> Tiles {
        let capacity = (heap.bytes / GRANULE) as u32;
        Tiles { heap: Some(heap), used: 0, capacity, shows: vec![Vec::new(); capacity as usize] }
    }
    fn there(&self) -> &Heap {
        self.heap.as_ref().expect("a heap something lies in is there")
    }
}

/// A granule of a window: its step, how many granules the window begins earlier, and the number in it.
type Place = (u32, u8, u32);

/// The block the engine writes its frames' data into, in one piece for the processor: the arena, and the frame heaps behind it.
struct Arena {
    /// Where the processor sees it.
    cpu: u64,
    /// Its title address, and its length.
    address: u64,
    len: u64,
    /// How much from its beginning on holds constants, and the address of that below [`SHORT`] (0: none).
    named: u64,
    short: u64,
    /// How much from its beginning on is memory of the card, which the processor writes in place.
    on_card: u64,
    /// The rest, which the processor reads too.
    cached: Option<Cached>,
}

/// Second addresses, below [`SHORT`].
struct Second {
    /// Our stretch of addresses: its beginning and its granules.
    from: u64,
    granules: u32,
    /// Granules available to title constants; the remaining `granules - shared` stay aside for `Space::near`.
    shared: u32,
    /// The first of them for some granules in a row (the first one's number and how many).
    of: HashMap<(u64, u32), u32>,
    /// All of them that show a granule, each paired with its `(first, count)` row for `O(1)` removal (`Darner 3a25bad`).
    at: HashMap<u64, Vec<(u32, (u64, u32))>>,
    /// Contiguous free runs in granules, shared by aliases (`Darner 85dcbcf`, PR #1237).
    free: Stretches,
    /// Contiguous free runs reserved at the end exclusively for memory of ours (`ASIDE`).
    aside: Stretches,
    /// Forgotten `(since_frame, retire_gpu_epoch, from_slot, count)` runs held until both `FRAMES` and `gpu_epoch` retire
    /// before returning to `free`, preventing newly mapped tiles from clobbering in-flight GPU CBVs.
    retiring: VecDeque<(u64, u64, u32, u32)>,
}

#[derive(Default)]
struct Backing {
    second: Option<Second>,
    heaps: Vec<Tiles>,
    /// Numbers of heaps that are gone.
    vacant: BTreeSet<u32>,
    /// Heaps whose last granule went, in which frame and when.
    empty: VecDeque<(u64, u32, Instant)>,
    /// Heaps nothing leads to any more once both the mapper and the graphics GPU epoch have come so far.
    gone: VecDeque<(u64, u64, Heap)>,
    /// What each place in the windows shows that was ever mapped: heap and tile.
    shown: HashMap<Place, (u32, u32)>,
    /// Tiles with nothing in them: heap and number.
    free: BTreeSet<(u32, u32)>,
    /// Where each granule's memory lies.
    places: HashMap<u64, (u32, u32)>,
    /// How many hold each granule that somebody holds.
    held: HashMap<u64, u32>,
    /// How many need the title's own memory in each granule that somebody needs it in ([`Wants`]).
    meant: HashMap<u64, Meant>,
    /// Granules the last holder left, and in which frame.
    leaving: VecDeque<(u64, u64)>,
    /// In which frame each of those was left the last time (prevents premature tile recycle on hold->let_go->hold->let_go).
    left: HashMap<u64, u64>,
    /// Set once any `5..=16 MiB` (`80..=256`-tile) buffer is requested, prompting `pc-memory` to keep 1 unfragmented `16 MiB` spare heap warm.
    large_wanted: bool,
}

/// Who needs the title's own memory in a granule.
#[derive(Default)]
struct Meant {
    /// How many buffers that processor and card both use lie in it.
    buffers: u32,
    named: Option<Named>,
}

/// Bytes of a granule that were named by an address alone.
struct Named {
    who: &'static str,
    /// The first of them in the granule, and the one behind the last.
    from: u32,
    to: u32,
    /// The frame it began in.
    frame: u64,
}

/// Why somebody has the title's own memory shown in place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Wants {
    /// Somebody (by this name) has only an address, of which nobody said what lies there: processor and card both use it, until a buffer of the
    /// card's alone is announced over it.
    Always(&'static str),
    /// A buffer that both use lies there, until [`Space::no_longer`].
    Buffer,
    /// Nobody said what lies there. A buffer may, soon.
    Perhaps,
}

/// `DARNER_PC_RENDER_SPACE=1`: the log has every address that is named without a buffer, and every buffer that lies with others.
fn says() -> bool {
    static SAYS: OnceLock<bool> = OnceLock::new();
    *SAYS.get_or_init(|| std::env::var_os("DARNER_PC_RENDER_SPACE").is_some_and(|v| v == "1"))
}

/// Tiles in a row, in a window and in a heap.
#[derive(Clone, Copy)]
struct Run {
    window: u64,
    /// The window begins so many granules before its step (nearly always none).
    earlier: u32,
    to: u32,
    heap: u32,
    from: u32,
    tiles: u32,
}

/// Tiles to be mapped, those in a row as one.
#[derive(Default)]
struct Runs(Vec<Run>);

impl Runs {
    fn add(&mut self, window: u64, earlier: u32, to: u32, (heap, from): (u32, u32)) {
        match self.0.last_mut() {
            Some(r) if (r.window, r.earlier, r.heap) == (window, earlier, heap) && r.to + r.tiles == to && r.from + r.tiles == from => r.tiles += 1,
            _ => self.0.push(Run { window, earlier, to, heap, from, tiles: 1 }),
        }
    }
}

struct Window {
    resource: ID3D12Resource,
    va: u64,
}

/// Lock-free monotonic GPU command-list submission and hardware-fence retirement watermark.
///
/// Invariant: every command list and offload flight across all queues (Direct, Async Compute,
/// Frame-End, CopyOffload, AsyncBVH) begun at `epoch <= completed()` has retired past its hardware fence.
#[derive(Default)]
pub(crate) struct GpuEpoch {
    next: AtomicU64,
    completed: AtomicU64,
}

impl GpuEpoch {
    #[inline]
    pub(crate) fn new() -> Self {
        Self { next: AtomicU64::new(0), completed: AtomicU64::new(0) }
    }

    /// Allocates the next monotonic epoch (`>= 1`). Callers MUST hold their queue/flight collection lock
    /// across `begin()` and insertion so `advance_completed()` scanning after reading `current()` never misses it.
    #[inline]
    pub(crate) fn begin(&self) -> u64 {
        self.next.fetch_add(1, AcqRel) + 1
    }

    /// Latest allocated submission epoch (`0` before any list has begun).
    #[inline]
    pub(crate) fn current(&self) -> u64 {
        self.next.load(Acquire)
    }

    /// Highest epoch guaranteed hardware-fence-complete across all queues.
    #[inline]
    pub(crate) fn completed(&self) -> u64 {
        self.completed.load(Acquire)
    }

    /// Monotonically advances the hardware-completed watermark to at least `safe_epoch`.
    #[inline]
    pub(crate) fn advance_completed(&self, safe_epoch: u64) {
        self.completed.fetch_max(safe_epoch, Release);
    }
}

/// What is known of the granules from one window's beginning to the next one's. Made when the first of them is used.
struct Part {
    window: OnceLock<Window>,
    /// The same that begin one and two granules earlier, for views of 12-byte texels.
    earlier: [OnceLock<Window>; 2],
    /// In which of those each granule is shown: its own step's (bits 0 and 1), the step's before (bits 2 and 3). It stays so when its memory
    /// goes: the next one's is shown there too.
    in_earlier: Box<[AtomicU8]>,
    /// The processor's address of the memory behind each granule (0: none yet, or not yet mapped in the granule's own window).
    granules: Box<[AtomicUsize]>,
    /// Whether the window before the granule's own has it too (in its second half: something that crosses the seam lies there).
    also_before: Box<[AtomicBool]>,
    /// For each granule the block of the title's own memory that stands for it (its number and one, and [`LOOSE`] or [`NAMED`]; 0: none).
    shown_at: Box<[AtomicU16]>,
    /// How often each granule was written, or got other memory.
    written: Box<[AtomicU32]>,
    /// The second address of each granule for itself, as [`Second::of`] has it (its number and one; 0: none).
    second: Box<[AtomicU32]>,
    /// Highest [`GpuEpoch`] at which a command list explicitly bound or read this granule.
    gpu_read_epoch: Box<[AtomicU64]>,
    /// Count of live persistent descriptor heap slots (`slot < TITLE`) currently referencing this granule.
    persistent_views: Box<[AtomicU32]>,
}

/// A buffer over a block of the title's own memory.
struct Shown {
    resource: ID3D12Resource,
    va: u64,
    from: u64,
    to: u64,
    /// The same without its first granule, and without the first two, for views of 12-byte texels.
    later: [OnceLock<ID3D12Resource>; 2],
    heap: ID3D12Heap,
    flags: D3D12_RESOURCE_FLAGS,
}

/// See the module.
pub(crate) struct Space {
    device: ID3D12Device,
    /// One for every [`STEP`] of the span.
    parts: Box<[OnceLock<Box<Part>>]>,
    shown: Box<[OnceLock<Shown>]>,
    backing: Mutex<Backing>,
    mapper: Arc<Mapper>,
    /// Somebody is in [`Space::work`], and is to look at the books.
    worker: AtomicBool,
    called: Condvar,
    /// Where the stretch of second addresses begins (0: there is none).
    second_from: u64,
    frame: AtomicU64,
    arena: OnceLock<Arena>,
    /// Shared hardware-fence epoch watermark attached by [`super::recorder::Renderer::new`] from [`super::submit::Submission`].
    gpu_epoch: OnceLock<Arc<GpuEpoch>>,
    pub(crate) counts: Counts,
}

/// Since the start.
#[derive(Default)]
pub(crate) struct Counts {
    pub(crate) backed: AtomicU64,
    pub(crate) given_back: AtomicU64,
    /// Bytes in heaps now, and at the most.
    pub(crate) heaps: AtomicU64,
    pub(crate) heaps_most: AtomicU64,
    pub(crate) heaps_gone: AtomicU64,
    /// Heaps made ahead, and by whoever needed one at once.
    pub(crate) ahead: AtomicU64,
    pub(crate) at_once: AtomicU64,
    pub(crate) mappings: AtomicU64,
    pub(crate) mapping_us: AtomicU64,
    /// Granules a second window has too.
    pub(crate) over_seams: AtomicU64,
    pub(crate) writes: AtomicU64,
    pub(crate) written: AtomicU64,
    /// Addresses that lie past the span (nothing was done for them).
    pub(crate) outside: AtomicU64,
    /// Blocks of the title's own memory shown to the card, their bytes, and requests that did not work.
    pub(crate) shows: AtomicU64,
    pub(crate) shown: AtomicU64,
    pub(crate) not_shown: AtomicU64,
    /// Granules shown in place that got memory of the card instead.
    pub(crate) instead: AtomicU64,
    /// Buffers of the card's alone that lie in the title's own memory, because something needs that in the same 64 KiB.
    pub(crate) with_others: AtomicU64,
    /// Blocks that came from somewhere else than the title's heaps.
    pub(crate) by_address: AtomicU64,
    /// Granules with a second address now, and constants that got none.
    pub(crate) second: AtomicU64,
    pub(crate) no_second: AtomicU64,
    /// Granules seen from a window that begins earlier.
    pub(crate) earlier: AtomicU64,
}

// SAFETY: D3D12 objects are free-threaded; the rest is atomics and a mutex.
unsafe impl Send for Space {}
// SAFETY: as above.
unsafe impl Sync for Space {}

/// Describes the nearest resident `Shown` blocks below and above `va` (by GPU VA), with exact signed byte offsets,
/// when `va` does not lie inside any shown block or window.
fn nearest_shown(va: u64, shown: &[(u64, u64, u64)]) -> Option<String> {
    if shown.is_empty() {
        return None;
    }
    let below = shown
        .iter()
        .filter_map(|&(s_va, from, to)| {
            let end = s_va.checked_add(to.checked_sub(from)?)?;
            va.checked_sub(end).map(|dist| (dist, s_va, end, from, to))
        })
        .min_by_key(|x| x.0);
    let above = shown
        .iter()
        .filter_map(|&(s_va, from, to)| {
            let end = s_va.checked_add(to.checked_sub(from)?)?;
            s_va.checked_sub(va).filter(|&dist| dist > 0).map(|dist| (dist, s_va, end, from, to))
        })
        .min_by_key(|x| x.0);
    let mut parts = Vec::new();
    if let Some((dist, s_va, end, from, to)) = below {
        parts.push(format!("+{dist:#x} (+{dist} B) past shown block gpu {s_va:#x}..{end:#x} (title {from:#x}..{to:#x})"));
    }
    if let Some((dist, s_va, end, from, to)) = above {
        parts.push(format!("-{dist:#x} (-{dist} B) before shown block gpu {s_va:#x}..{end:#x} (title {from:#x}..{to:#x})"));
    }
    (!parts.is_empty()).then(|| format!("outside windows/shown; nearest {}", parts.join("; ")))
}

pub(super) fn buffer_desc(bytes: u64, flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Alignment: 0,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
    }
}

/// Takes a stretch of low addresses out of the process: nobody else is given them as long as it lives.
#[cfg(not(test))]
fn second() -> Option<Second> {
    low_addresses()
}

/// The same for tests, of which many have a space at the same time, more than there are low addresses for: it waits until one of them is through.
#[cfg(test)]
fn second() -> Option<Second> {
    let until = Instant::now() + std::time::Duration::from_secs(300);
    loop {
        let found = low_addresses();
        if found.is_some() || Instant::now() > until {
            return found;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

fn low_addresses() -> Option<Second> {
    for bytes in SECOND {
        let mut within =
            MEM_ADDRESS_REQUIREMENTS { LowestStartingAddress: (256 << 20) as *mut _, HighestEndingAddress: (SHORT - 1) as *mut _, Alignment: 0 };
        let mut parameter = MEM_EXTENDED_PARAMETER::default();
        parameter.Anonymous1._bitfield = MemExtendedParameterAddressRequirements.0 as u64;
        parameter.Anonymous2.Pointer = (&raw mut within).cast();
        // SAFETY: a plain reservation; the parameters live for the call.
        let at = unsafe { VirtualAlloc2(None, None, bytes as usize, MEM_RESERVE | VIRTUAL_ALLOCATION_TYPE(MEM_TOP_DOWN), PAGE_NOACCESS.0, Some(&mut [parameter])) } as u64;
        if at != 0 {
            // (Reservations begin on granules.)
            let granules = (bytes / GRANULE) as u32;
            return Some(Second::new(at, granules, ASIDE.min(granules / 8)));
        }
    }
    None
}

impl Drop for Space {
    fn drop(&mut self) {
        self.mapper.settle();
    }
}

impl Drop for Second {
    fn drop(&mut self) {
        if self.from == 0 {
            return;
        }
        // SAFETY: our own reservation, with nothing committed in it.
        let _ = unsafe { VirtualFree(self.from as *mut _, 0, MEM_RELEASE) };
    }
}

impl Backing {
    fn release(&mut self, g: u64, frame: u64) {
        let Some(held) = self.held.get_mut(&g) else {
            return;
        };
        *held -= 1;
        if *held == 0 {
            self.held.remove(&g);
            self.left.insert(g, frame);
            self.leaving.push_back((frame, g));
        }
    }

    fn expired(&mut self, now: u64, legacy_left_twice: bool) -> Option<(u64, u64)> {
        while let Some(&(since, g)) = self.leaving.front()
            && since + FRAMES <= now
        {
            self.leaving.pop_front();
            // (Held again since, and left again: lists that are not over yet may read what lay there then.
            // From pyrodonkey's Hustler-AMD / Macko Beta 6 & Darner e3c3a52, GPL-3.0-or-later.)
            if self.left.get(&g) != Some(&since) && !legacy_left_twice {
                continue;
            }
            self.left.remove(&g);
            if !self.held.contains_key(&g) {
                return Some((since, g));
            }
        }
        None
    }
}

impl Second {
    fn new(from: u64, granules: u32, aside: u32) -> Self {
        let shared = granules - aside;
        let (free, aside) = (Stretches::of(u64::from(shared)), Stretches::between(u64::from(shared), u64::from(aside)));
        Self { from, granules, shared, of: HashMap::new(), at: HashMap::new(), free, aside, retiring: VecDeque::new() }
    }

    fn take(&mut self, count: u32) -> Option<u32> {
        if count == 0 {
            return None;
        }
        Some(self.free.take(u64::from(count))? as u32)
    }

    /// For memory of ours (`Space::near`): prefers shared space while available, falling back to reserved `aside`.
    fn for_ours(&mut self, count: u64) -> Option<u64> {
        self.free.take(count).or_else(|| self.aside.take(count))
    }

    /// Returns a reservation from [`Second::for_ours`] if heap creation failed.
    fn not_for_ours(&mut self, n: u64, count: u64) {
        if n < u64::from(self.shared) {
            self.free.give(n, count);
        } else {
            self.aside.give(n, count);
        }
    }

    fn name(&mut self, first: u64, count: u32) -> Option<u32> {
        let n = self.take(count)?;
        let row = (first, count);
        self.of.insert(row, n);
        for k in 0..count {
            self.at.entry(first + u64::from(k)).or_default().push((n + k, row));
        }
        Some(n)
    }

    /// Exact-row reuse ONLY (`(first, count)`): Wave 31 prohibits sub-slice piggybacking onto a wider
    /// multi-granule row `(rf, rc)` because expiring any sibling granule `g_other` tears down the entire row
    /// and would silently leave a still-live granule's `Part::second[g]` / persistent CBV pointing at recycled slots.
    fn find_covering(&self, first: u64, count: u32) -> Option<u32> {
        self.of.get(&(first, count)).copied()
    }

    /// The memory behind a granule is gone: tear down every second-address row touching `granule`, return
    /// `(gone_granules, affected_granules)` so `Part::second` is defensively cleared for all affected granules,
    /// and defer recycling `(from, count)` into `self.free` until `FRAMES` + `retire_epoch` complete.
    fn forget(&mut self, granule: u64, now: u64, retire_epoch: u64) -> (u64, Vec<u64>) {
        let mut gone = 0u64;
        let mut affected = Vec::new();
        while let Some(&(_, row)) = self.at.get(&granule).and_then(|all| all.last()) {
            let Some(from) = self.of.remove(&row) else {
                self.at.remove(&granule);
                break;
            };
            let (first, count) = row;
            self.retiring.push_back((now, retire_epoch, from, count));
            for g in first..first + u64::from(count) {
                affected.push(g);
                if let Some(all) = self.at.get_mut(&g) {
                    all.retain(|&(_, other)| other != row);
                    if all.is_empty() {
                        self.at.remove(&g);
                    }
                }
            }
            gone += u64::from(count);
        }
        (gone, affected)
    }

    /// Reclaims deferred slot ranges once both `FRAMES` and `gpu_epoch.completed()` have passed.
    fn reclaim(&mut self, now: u64, completed_epoch: u64) -> u64 {
        let mut reclaimed = 0u64;
        while let Some(&(since, epoch, from, count)) = self.retiring.front() {
            if since + FRAMES > now || epoch > completed_epoch {
                break;
            }
            self.retiring.pop_front();
            self.free.give(u64::from(from), u64::from(count));
            reclaimed += u64::from(count);
        }
        reclaimed
    }
}

impl Space {
    pub(crate) fn new(device: &ID3D12Device) -> Result<Space, String> {
        if !cvv::has(device) {
            return Err("the processor cannot write this card's memory in place (resizable BAR is off)".into());
        }
        let second = second();
        Ok(Space {
            second_from: second.as_ref().map_or(0, |s| s.from),
            device: device.clone(),
            parts: (0..SPAN / STEP).map(|_| OnceLock::new()).collect(),
            shown: (0..SHOWS).map(|_| OnceLock::new()).collect(),
            backing: Mutex::new(Backing {
                second,
                heaps: Vec::new(),
                vacant: BTreeSet::new(),
                empty: VecDeque::new(),
                gone: VecDeque::new(),
                shown: HashMap::new(),
                free: BTreeSet::new(),
                places: HashMap::new(),
                held: HashMap::new(),
                meant: HashMap::new(),
                leaving: VecDeque::new(),
                left: HashMap::new(),
                large_wanted: false,
            }),
            mapper: Mapper::new(device)?,
            worker: AtomicBool::new(false),
            called: Condvar::new(),
            frame: AtomicU64::new(0),
            arena: OnceLock::new(),
            gpu_epoch: OnceLock::new(),
            counts: Counts::default(),
        })
    }

    /// Who puts the memory there: queues that run lists wait for it ([`Mapper::wanted`]).
    pub(crate) fn mapper(&self) -> &Arc<Mapper> {
        &self.mapper
    }

    #[inline]
    fn part(&self, step: u64) -> Option<&Part> {
        self.parts.get(step as usize)?.get().map(|p| &**p)
    }

    /// The same, made if nothing of it was used yet. (`step` lies in the span.)
    fn part_of(&self, step: u64) -> &Part {
        self.parts[step as usize].get_or_init(|| {
            Box::new(Part {
                window: OnceLock::new(),
                earlier: Default::default(),
                in_earlier: (0..PER).map(|_| AtomicU8::new(0)).collect(),
                granules: (0..PER).map(|_| AtomicUsize::new(0)).collect(),
                also_before: (0..PER).map(|_| AtomicBool::new(false)).collect(),
                shown_at: (0..PER).map(|_| AtomicU16::new(0)).collect(),
                written: (0..PER).map(|_| AtomicU32::new(0)).collect(),
                second: (0..PER).map(|_| AtomicU32::new(0)).collect(),
                gpu_read_epoch: (0..PER).map(|_| AtomicU64::new(0)).collect(),
                persistent_views: (0..PER).map(|_| AtomicU32::new(0)).collect(),
            })
        })
    }

    /// Attaches the shared hardware-fence [`GpuEpoch`] watermark (called once by `Renderer::new` or unit tests).
    pub(crate) fn attach_gpu_epoch(&self, epoch: Arc<GpuEpoch>) {
        let _ = self.gpu_epoch.set(epoch);
    }

    /// Returns the attached [`GpuEpoch`] watermark, if any.
    #[inline]
    pub(crate) fn gpu_epoch(&self) -> Option<&Arc<GpuEpoch>> {
        self.gpu_epoch.get()
    }

    /// Stamps `[address, address + len)` granules with the current GPU submission epoch so fence-gated
    /// direct ReBAR `O_LOCK(MODE_WRITE)` never overwrites a buffer still referenced by an in-flight command list.
    #[inline]
    pub(crate) fn note_gpu_read(&self, address: u64, len: u64) {
        if len == 0 || !Self::holds(address, len) || self.in_arena(address) {
            return;
        }
        let Some(ep) = self.gpu_epoch.get() else { return };
        let cur = ep.current();
        if cur == 0 {
            return;
        }
        let first = address / GRANULE;
        let last = (address + len - 1) / GRANULE;
        for g in first..=last {
            if let Some(p) = self.part(g / PER) {
                p.gpu_read_epoch[(g % PER) as usize].fetch_max(cur, Release);
            }
        }
    }

    /// Increments the live persistent bindless descriptor refcount across `first_granule..first_granule + count`.
    pub(crate) fn add_persistent_view(&self, first_granule: u32, count: u32) {
        let capped = u64::from(count).min(PER);
        let base = u64::from(first_granule);
        for g in base..base.saturating_add(capped) {
            if g * GRANULE >= SPAN {
                break;
            }
            self.part_of(g / PER).persistent_views[(g % PER) as usize].fetch_add(1, Release);
        }
    }

    /// Decrements the live persistent bindless descriptor refcount across `first_granule..first_granule + count`
    /// using saturating atomic subtraction so underflow is impossible.
    pub(crate) fn sub_persistent_view(&self, first_granule: u32, count: u32) {
        let capped = u64::from(count).min(PER);
        let base = u64::from(first_granule);
        for g in base..base.saturating_add(capped) {
            if g * GRANULE >= SPAN {
                break;
            }
            if let Some(p) = self.part(g / PER) {
                let slot = &p.persistent_views[(g % PER) as usize];
                let _ = slot.try_update(AcqRel, Acquire, |v| Some(v.saturating_sub(1)));
            }
        }
    }

    /// Returns `(max_gpu_read_epoch, max_persistent_views)` across all granules overlapping `[address, address + len)`.
    pub(crate) fn gpu_read_state(&self, address: u64, len: u64) -> Option<(u64, u32)> {
        if len == 0 || !Self::holds(address, len) {
            return None;
        }
        let mut max_epoch = 0u64;
        let mut max_pers = 0u32;
        for g in address / GRANULE..=(address + len - 1) / GRANULE {
            if let Some(p) = self.part(g / PER) {
                let i = (g % PER) as usize;
                max_epoch = max_epoch.max(p.gpu_read_epoch[i].load(Acquire));
                max_pers = max_pers.max(p.persistent_views[i].load(Acquire));
            }
        }
        Some((max_epoch, max_pers))
    }

    /// Where the processor finds a granule's memory (0: it has none).
    #[inline]
    fn granule(&self, g: u64) -> usize {
        self.part(g / PER).map_or(0, |p| p.granules[(g % PER) as usize].load(Acquire))
    }

    fn set_granule(&self, g: u64, cpu: usize) {
        let p = self.part_of(g / PER);
        p.granules[(g % PER) as usize].store(cpu, Release);
        p.written[(g % PER) as usize].fetch_add(1, Release);
    }

    /// A number that changes when somebody has written one of the 64 KiB these bytes lie in ([`Self::write`]). `None`: nobody would see it (the
    /// title's own memory shown in place, the block of the frames' data), or there is no memory.
    pub(crate) fn stamp(&self, address: u64, len: u64) -> Option<u64> {
        if len == 0 || !Self::holds(address, len) || self.shown(address).is_some() || self.in_arena(address) {
            return None;
        }
        let mut all = 0;
        for g in address / GRANULE..=(address + len - 1) / GRANULE {
            let (p, i) = (self.part(g / PER)?, (g % PER) as usize);
            if p.granules[i].load(Acquire) == 0 {
                return None;
            }
            all += u64::from(p.written[i].load(Acquire));
        }
        Some(all)
    }

    fn also_before(&self, g: u64) -> bool {
        self.part(g / PER).is_some_and(|p| p.also_before[(g % PER) as usize].load(Acquire))
    }

    fn set_also_before(&self, g: u64, it: bool) {
        self.part_of(g / PER).also_before[(g % PER) as usize].store(it, Release);
    }

    /// The block of the title's own memory that stands for an address.
    #[inline]
    fn shown(&self, address: u64) -> Option<&Shown> {
        match self.shown_at(address / GRANULE) & BLOCK {
            0 => None,
            n => self.shown[usize::from(n) - 1].get(),
        }
    }

    /// See [`Part::shown_at`].
    #[inline]
    fn shown_at(&self, g: u64) -> u16 {
        self.part(g / PER).map_or(0, |p| p.shown_at[(g % PER) as usize].load(Acquire))
    }

    /// The title's own memory is shown at an address, and no buffer that both use lies there: a buffer of the card's may, soon, and then it is other
    /// memory at another address of the card's.
    #[inline]
    pub(crate) fn may_go(&self, address: u64) -> bool {
        address < SPAN && self.shown_at(address / GRANULE) & (LOOSE | NAMED) != 0
    }

    /// The window an address lies in, if there is one yet.
    #[inline]
    fn window_at(&self, address: u64) -> Option<&Window> {
        self.part(address / STEP)?.window.get()
    }

    /// The buffer an address lies in and the place in it (below [`STEP`]). `None` where nothing was ever put.
    #[inline]
    pub(crate) fn place(&self, address: u64) -> Option<(&ID3D12Resource, u64)> {
        if let Some(s) = self.shown(address) {
            return Some((&s.resource, address - s.from));
        }
        Some((&self.window_at(address)?.resource, address % STEP))
    }

    /// Fused single-lookup resolution of `(resource, offset, room, gpu_va, backed)` for `[address, address + len)`.
    /// Resolves `Part` / `shown_at` / `window` once instead of repeating lookups across `backed`, `place`, `room`, and `va`.
    #[inline]
    pub(crate) fn buffer_place(&self, address: u64, len: u64) -> Option<(&ID3D12Resource, u64, u64, u64, bool)> {
        if address >= SPAN {
            return None;
        }
        let step = address / STEP;
        let in_step = address % STEP;
        let slot = (in_step / GRANULE) as usize;
        let p = self.part(step)?;
        let s_idx = p.shown_at[slot].load(Acquire) & BLOCK;
        if s_idx != 0 {
            let s = self.shown[usize::from(s_idx) - 1].get()?;
            let backed = Self::holds(address, len) && address + len <= s.to;
            return Some((&s.resource, address - s.from, s.to - address, s.va + (address - s.from), backed));
        }
        let w = p.window.get()?;
        let backed = if Self::holds(address, len) {
            if (address % GRANULE) + len <= GRANULE {
                p.granules[slot].load(Acquire) != 0
            } else {
                Self::touched(address, len).all(|(g, over)| self.granule(g) != 0 && (!over || self.also_before(g)))
            }
        } else {
            false
        };
        Some((&w.resource, in_step, 2 * STEP - in_step, w.va + in_step, backed))
    }

    /// Fused check-and-locate for hot indirect argument reads (`7,017`/frame): returns `Some((resource, offset))`
    /// only when `[address, address + len)` is already backed, resolving `Part` / `shown_at` / `window` once.
    #[inline]
    pub(crate) fn backed_place(&self, address: u64, len: u64) -> Option<(&ID3D12Resource, u64)> {
        let (resource, offset, _, _, backed) = self.buffer_place(address, len)?;
        backed.then_some((resource, offset))
    }

    /// Whether the D3D12 resource backing `address` allows UAV creation/writes (`D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS`).
    /// Standard card windows always allow UAVs; title memory shown in place (`OpenExistingHeapFromAddress1`) can fall
    /// back to read-only `ALLOW_CROSS_ADAPTER` without `ALLOW_UNORDERED_ACCESS` on write-combined/read-only sections.
    #[inline]
    pub(crate) fn allows_uav(&self, address: u64) -> bool {
        self.shown(address).is_none_or(|s| (s.flags & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS) != D3D12_RESOURCE_FLAG_NONE)
    }

    /// Lock-free check whether the entire range `[address, address + len)` is shown in place directly from the title's memory
    /// (meaning CPU writes at `address` are already visible to the card with zero `Space::write` copy needed).
    #[inline]
    pub(crate) fn is_shown_span(&self, address: u64, len: u64) -> bool {
        len != 0
            && address.checked_add(len).is_some_and(|end| {
                self.shown(address).is_some_and(|s| end <= s.to)
            })
    }

    /// How many bytes from an address on lie in the buffer [`Self::place`] says.
    pub(crate) fn room(&self, address: u64) -> u64 {
        self.shown(address).map_or(2 * STEP - address % STEP, |s| s.to - address)
    }

    /// How many of `len` bytes from an address on have the same kind of memory, and lie in that buffer.
    pub(crate) fn run(&self, address: u64, len: u64) -> u64 {
        let of = |g| self.shown_at(g) & BLOCK;
        let (first, last) = (address / GRANULE, (address + len.max(1) - 1) / GRANULE);
        let end = (first + 1..=last).find(|&g| of(g) != of(first)).map_or(address + len, |g| g * GRANULE);
        (end - address).min(self.room(address))
    }

    /// The card's address of a title address (0 where nothing was ever put).
    #[inline]
    pub(crate) fn va(&self, address: u64) -> u64 {
        if let Some(s) = self.shown(address) {
            return s.va + (address - s.from);
        }
        self.window_at(address).map_or(0, |w| w.va + address % STEP)
    }

    /// What lies at one of the card's addresses, for the report of a card that stopped.
    pub(crate) fn what_is(&self, va: u64) -> Option<String> {
        if let Some(s) = self.shown.iter().filter_map(OnceLock::get).find(|s| va.wrapping_sub(s.va) < s.to - s.from) {
            return Some(format!("the title's own memory at {:#x}, shown in place ({:#x} to {:#x})", s.from + (va - s.va), s.from, s.to));
        }
        for (step, p) in self.parts.iter().enumerate().filter_map(|(step, p)| Some((step as u64, p.get()?))) {
            for (earlier, w) in [&p.window, &p.earlier[0], &p.earlier[1]].into_iter().enumerate().filter_map(|(i, w)| Some((i as u64, w.get()?))) {
                if va.wrapping_sub(w.va) >= 2 * STEP {
                    continue;
                }
                let address = (step * STEP + (va - w.va)).wrapping_sub(earlier * GRANULE);
                let g = address / GRANULE;
                // (Nobody waits for a lock when everything has stopped.)
                let books = self.backing.try_lock().ok();
                let held = books.as_ref().map_or("?".into(), |b| b.held.get(&g).copied().unwrap_or(0).to_string());
                let shows = books.as_ref().is_some_and(|b| b.shown.contains_key(&(step as u32, earlier as u8, ((va - w.va) / GRANULE) as u32)));
                return Some(format!(
                    "the title's {address:#x} in the window of {:#x} that begins {earlier} granules early: {}, held by {held}, {} there{}",
                    step * STEP,
                    if self.granule(g) == 0 { "no memory of its own" } else { "memory behind it" },
                    if shows { "a tile is shown" } else { "nothing is shown" },
                    if self.in_arena(address) { ", the frames' data" } else { "" },
                ));
            }
        }
        let shown: Vec<(u64, u64, u64)> = self.shown.iter().filter_map(OnceLock::get).map(|s| (s.va, s.from, s.to)).collect();
        nearest_shown(va, &shown)
    }

    /// The same for an address nothing was put at yet: a view may name it (what has no memory reads as nothing).
    pub(crate) fn place_of_any(&self, address: u64) -> Option<(&ID3D12Resource, u64)> {
        if address >= SPAN {
            return None;
        }
        if self.shown(address).is_none() && self.window_at(address).is_none() {
            let _one = self.lock();
            self.window(address / STEP).ok()?;
        }
        self.place(address)
    }

    /// The title address of one the processor used: the engine writes its arena where the card's memory is mapped, and hands such a
    /// pointer on as the address in places.
    #[inline]
    pub(crate) fn title_address(&self, a: u64) -> u64 {
        match self.arena.get() {
            Some(b) if a.wrapping_sub(b.cpu) < b.len => b.address + (a - b.cpu),
            _ => a,
        }
    }

    /// The engine is done with a stretch of memory the processor reads too: the card is to see it ([`Cached::written_back`]). `false`: it is
    /// memory of another kind, where the card sees everything as soon as it is written.
    ///
    /// # Safety
    /// See there.
    pub(crate) unsafe fn written_back(&self, at: usize, bytes: usize) -> bool {
        // SAFETY: the caller's.
        self.arena.get().and_then(|b| b.cached.as_ref()).is_some_and(|c| unsafe { c.written_back(at, bytes) })
    }

    /// The same for a large stretch in which others may be at work ([`Cached::written_back_whole`]).
    ///
    /// # Safety
    /// See there.
    pub(crate) unsafe fn written_back_whole(&self, at: usize, bytes: usize) {
        if let Some(c) = self.cached() {
            // SAFETY: the caller's.
            unsafe { c.written_back_whole(at, bytes) };
        }
    }

    /// Dirty-page-accelerated lasting frame data sync (`MEM_WRITE_WATCH` when available).
    ///
    /// # Safety
    /// See [`Cached::written_back_lasting`].
    pub(crate) unsafe fn written_back_lasting(&self, at: usize, bytes: usize) {
        if let Some(c) = self.cached() {
            // SAFETY: the caller's.
            unsafe { c.written_back_lasting(at, bytes) };
        }
    }

    /// Bytes at a title address in the block of [`Self::arena`] were written in place, and are done with.
    pub(crate) fn in_place(&self, address: u64, len: u64) {
        if self.in_arena(address)
            && let Some(at) = self.pointer(address)
        {
            // SAFETY: in the block, which is one piece for the processor.
            unsafe { self.written_back(at as usize, len as usize) };
        }
    }

    /// The part of the frames' data the processor reads too.
    pub(crate) fn cached(&self) -> Option<&Cached> {
        self.arena.get()?.cached.as_ref()
    }

    /// The bytes at a title address are in the block of [`Self::arena`].
    #[inline]
    pub(crate) fn in_arena(&self, address: u64) -> bool {
        self.arena.get().is_some_and(|b| address.wrapping_sub(b.address) < b.len)
    }

    fn lock(&self) -> MutexGuard<'_, Backing> {
        self.backing.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The window of a step, made at its first use (under the backing's lock).
    fn window(&self, at: u64) -> Result<&Window, String> {
        self.window_from(at, 0)
    }

    /// The same, or the one that begins one or two granules before the step does.
    fn window_from(&self, at: u64, earlier: u32) -> Result<&Window, String> {
        if at >= SPAN / STEP {
            return Err("past the span".into());
        }
        let part = self.part_of(at);
        let cell = if earlier == 0 { &part.window } else { &part.earlier[earlier as usize - 1] };
        if let Some(w) = cell.get() {
            return Ok(w);
        }
        let desc = buffer_desc(2 * STEP, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let mut resource: Option<ID3D12Resource> = None;
        // SAFETY: a plain creation.
        unsafe { self.device.CreateReservedResource(&desc, D3D12_RESOURCE_STATE_COMMON, None, &mut resource) }.map_err(err("a window"))?;
        let resource = resource.ok_or("no window")?;
        // SAFETY: a name for reports; the text is copied.
        let _ = unsafe { resource.SetName(&HSTRING::from(format!("window {:#x} -{earlier}", at * STEP))) };
        // SAFETY: a plain query.
        let va = unsafe { resource.GetGPUVirtualAddress() };
        Ok(cell.get_or_init(|| Window { resource, va }))
    }

    /// Where else a granule is shown: the windows that begin earlier (the step, how many granules), and its place in them.
    fn seen_earlier(&self, g: u64) -> impl Iterator<Item = (u64, u32, u32)> + use<> {
        let bits = self.part(g / PER).map_or(0, |p| p.in_earlier[(g % PER) as usize].load(Acquire));
        (0..4u32).filter(move |b| bits >> b & 1 != 0).map(move |b| {
            let (step, earlier) = (g / PER - u64::from(b / 2), b % 2 + 1);
            (step, earlier, (g - step * PER) as u32 + earlier)
        })
    }

    /// A place for a view of 12-byte texels that begins at an address: a buffer, the place in it, a multiple of 12, and how many bytes lie
    /// there from it on. The `len` bytes are shown there from now on, with whatever memory they have or get. `None`: the address is no
    /// multiple of 4, it lies outside, or in the first granules of a block of the title's own memory, which has nothing in front.
    pub(crate) fn on_twelve(&self, address: u64, len: u64) -> Option<(&ID3D12Resource, u64, u64)> {
        let (buffer, at) = self.place_of_any(address)?;
        let (off, room) = ((at % 12) as u32, self.room(address));
        if off == 0 {
            return Some((buffer, at, room));
        }
        if off % 4 != 0 {
            return None;
        }
        if let Some(s) = self.shown(address) {
            let later = off / 4;
            let from = u64::from(later) * GRANULE;
            if at < from {
                return None;
            }
            let cell = &s.later[later as usize - 1];
            if cell.get().is_none() {
                let made = self.over(&s.heap, from, s.to - s.from - from, s.flags).ok()?;
                let _ = cell.set(made);
            }
            return Some((cell.get()?, at - from, room));
        }
        let earlier = 3 - off / 4;
        let (step, more) = (address / STEP, u64::from(earlier) * GRANULE);
        // (The last granules of the window's second half have moved out of it.)
        let last = ((address + len.max(1) - 1) / GRANULE).min((step + 2) * PER - 1 - u64::from(earlier));
        let bit = |g: u64| 1u8 << (earlier - 1 + 2 * (g / PER - step) as u32);
        let fresh = |g: &u64| self.part(g / PER).is_none_or(|p| p.in_earlier[(g % PER) as usize].load(Acquire) & bit(*g) == 0);
        if (address / GRANULE..=last).any(|g| fresh(&g)) {
            let mut b = self.lock();
            let all: Vec<u64> = (address / GRANULE..=last).filter(fresh).collect();
            let mut runs = Runs::default();
            for g in &all {
                if let Some(&tile) = b.places.get(g) {
                    runs.add(step, earlier, (g - step * PER) as u32 + earlier, tile);
                }
            }
            self.window_from(step, earlier).ok()?;
            self.map(&mut b, runs.0).ok()?;
            for &g in &all {
                self.part_of(g / PER).in_earlier[(g % PER) as usize].fetch_or(bit(g), Release);
            }
            self.counts.earlier.fetch_add(all.len() as u64, Relaxed);
        }
        Some((&self.part(step)?.earlier[earlier as usize - 1].get()?.resource, at + more, room - more))
    }

    /// Whether the bytes lie in the span, all of them.
    #[inline]
    pub(crate) fn holds(address: u64, len: u64) -> bool {
        address != 0 && address < SPAN && len <= SPAN - address
    }

    /// The granules some bytes touch, each with whether the window the bytes begin in holds it in its second half.
    fn touched(address: u64, len: u64) -> impl Iterator<Item = (u64, bool)> {
        let own = address / STEP;
        (address / GRANULE..=(address + len.max(1) - 1) / GRANULE).map(move |g| (g, g * GRANULE / STEP != own))
    }

    /// Whether memory stands behind all of the bytes, in the window they begin in too.
    pub(crate) fn backed(&self, address: u64, len: u64) -> bool {
        if !Self::holds(address, len) {
            return false;
        }
        if let Some(s) = self.shown(address) {
            return address + len <= s.to;
        }
        Self::touched(address, len)
            .all(|(g, over)| self.granule(g) != 0 && (!over || self.also_before(g)))
    }

    /// Shows the title's own memory at these bytes to the card in place: from now on both see what the other writes there. Where memory of
    /// the card stands behind them already it stays (`Ok(false)`).
    pub(crate) fn show(&self, address: u64, len: u64, wants: Wants) -> Result<bool, String> {
        if !Self::holds(address, len) || len > STEP {
            self.counts.outside.fetch_add(1, Relaxed);
            return Err(format!("{address:#x} and {len} bytes behind it have no window"));
        }
        // (All of it is, and whoever needs it for good has said so.)
        let there = |(g, _)| self.shown_at(g) != 0 && (wants == Wants::Perhaps || self.shown_at(g) & LOOSE == 0);
        let end = address + len.max(1);
        let in_one = || self.shown(address).is_some_and(|s| address + len <= s.to);
        if wants != Wants::Buffer && in_one() && Self::touched(address, len).all(there) {
            return Ok(true);
        }
        let mut b = self.lock();
        if Self::touched(address, len).any(|(g, _)| b.places.contains_key(&g)) {
            return Ok(false);
        }
        if let Err(why) = self.show_locked(address, len, &wants) {
            self.counts.not_shown.fetch_add(1, Relaxed);
            return Err(why);
        }
        if wants != Wants::Perhaps {
            for (g, _) in Self::touched(address, len) {
                let meant = b.meant.entry(g).or_default();
                if let Wants::Always(who) = wants {
                    let begin = g * GRANULE;
                    let (from, to) = ((address.max(begin) - begin) as u32, (end.min(begin + GRANULE) - begin) as u32);
                    let named = meant.named.get_or_insert_with(|| Named { who, from, to, frame: self.frame.load(Relaxed) });
                    (named.from, named.to) = (named.from.min(from), named.to.max(to));
                } else {
                    meant.buffers += 1;
                }
                let bits = if meant.buffers == 0 { NAMED } else { 0 };
                self.needed(g, bits);
            }
        }
        if says()
            && let Wants::Always(who) = wants
        {
            tracing::info!("space: {who} names {len} bytes at {address:#x}, frame {}", self.frame.load(Relaxed));
        }
        Ok(true)
    }

    /// The buffer is gone that both used ([`Wants::Buffer`]).
    pub(crate) fn no_longer(&self, address: u64, len: u64) {
        let mut b = self.lock();
        for (g, _) in Self::touched(address, len) {
            let Some(meant) = b.meant.get_mut(&g) else { continue };
            meant.buffers = meant.buffers.saturating_sub(1);
            if meant.buffers == 0 {
                let named = meant.named.is_some();
                if !named {
                    b.meant.remove(&g);
                }
                self.needed(g, if named { NAMED } else { LOOSE });
            }
        }
    }

    /// Writes down who needs a granule of the title's memory that is shown: [`LOOSE`], [`NAMED`], or nought for buffers that both use.
    fn needed(&self, g: u64, bits: u16) {
        // (Under the lock, as all that changes it.)
        let at = &self.part_of(g / PER).shown_at[(g % PER) as usize];
        at.store(at.load(Relaxed) & BLOCK | bits, Release);
    }

    #[cfg(test)]
    pub(crate) fn opened_by_address(&self) -> u64 {
        self.counts.by_address.load(Relaxed)
    }

    /// The card sees the title's own memory at an address.
    #[cfg(test)]
    pub(crate) fn is_shown(&self, address: u64) -> bool {
        address < SPAN && self.shown(address).is_some()
    }

    /// `asks`: who, for the log.
    fn show_locked(&self, address: u64, len: u64, asks: &dyn std::fmt::Debug) -> Result<(), String> {
        let end = address + len.max(1);
        let blocks = self.counts.shows.load(Relaxed) as usize;
        // (Opened already, while the card had memory of its own for these bytes.)
        if let Some(n) = self.shown.iter().take(blocks).position(|s| s.get().is_some_and(|s| s.from <= address && end <= s.to)) {
            self.lies_in(n, address, end);
            return Ok(());
        }
        let cell = self.shown.get(blocks).ok_or("too many blocks of the title's memory")?;
        let made = self.open(address, end, asks)?;
        let (from, to) = (made.from, made.to);
        let _ = cell.set(made);
        self.counts.shows.fetch_add(1, Relaxed);
        self.counts.shown.fetch_add(to - from, Relaxed);
        self.lies_in(blocks, address, end);
        Ok(())
    }

    /// These bytes are those of block `n` of the title's memory from now on, but for the granules the card has memory of its own for. As far as
    /// this knows nobody needs those to be that were not yet.
    fn lies_in(&self, n: usize, from: u64, to: u64) {
        for g in from / GRANULE..to.div_ceil(GRANULE) {
            if self.granule(g) == 0 {
                let loose = match self.shown_at(g) {
                    0 => LOOSE,
                    before => before & !BLOCK,
                };
                self.part_of(g / PER).shown_at[(g % PER) as usize].store((n as u16 + 1) | loose, Release);
            }
        }
    }

    /// Opens the title's memory with these bytes in it for the card.
    fn open(&self, address: u64, end: u64, asks: &dyn std::fmt::Debug) -> Result<Shown, String> {
        let device: ID3D12Device13 = self.device.cast().map_err(err("a device that opens memory in place"))?;
        let (from, to, heap) = match pieces::around(address as usize) {
            Some(piece) if end > piece.to as u64 => return Err(format!("bytes in two pieces of the title's memory at {address:#x}, {} bytes", end - address)),
            Some(pieces::Piece { from, to, heap: Some(heap) }) => {
                // (It was opened when it was new, and let go until somebody wants to see it.)
                let its = heap.cast::<ID3D12Pageable>().map_err(err("a heap that comes and goes"))?;
                // SAFETY: a heap over memory that stays.
                unsafe { device.MakeResident(&[Some(its)]) }.map_err(err("memory of the title's in reach of the card"))?;
                (from as u64, to as u64, Ok(heap))
            }
            // Memory that came from somewhere else: no more of it than somebody asks for, because of what that does to it (see [`pieces`]).
            _ => {
                /// How many are told of; with `DARNER_PC_RENDER_SPACE=1` all.
                const TOLD: u64 = 16;
                let (from, to) = Self::committed(address, end)?;
                if self.counts.by_address.fetch_add(1, Relaxed) < TOLD || says() {
                    tracing::warn!("space: {} bytes at {address:#x} are opened by their address, and stay with this program: {asks:?}", end - address);
                }
                // SAFETY: committed memory of the title's, whole granules of one allocation.
                (from, to, unsafe { device.OpenExistingHeapFromAddress1(from as *const _, (to - from) as usize) })
            }
        };
        let heap: ID3D12Heap = heap.map_err(err("opening memory in place"))?;
        // SAFETY: a plain debug name on an opened heap.
        let _ = unsafe { heap.SetName(&HSTRING::from(format!("space shown heap {from:#x}..{to:#x}"))) };
        // Memory the processor writes combined is for the card to read only.
        let both = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS | D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER;
        let made = |flags| self.over(&heap, 0, to - from, flags).map(|r| (r, flags));
        let (resource, flags) = made(both).or_else(|_| made(D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER))?;
        // SAFETY: a plain query.
        let va = unsafe { resource.GetGPUVirtualAddress() };
        Ok(Shown { resource, va, from, to, later: Default::default(), heap, flags })
    }

    /// The whole granules some bytes lie in, if there is memory behind them that was asked for at one time.
    fn committed(address: u64, end: u64) -> Result<(u64, u64), String> {
        let (from, to) = (address / GRANULE * GRANULE, end.next_multiple_of(GRANULE));
        let (mut at, mut allocation) = (from, None);
        while at < to {
            let mut m = MEMORY_BASIC_INFORMATION::default();
            // SAFETY: a plain query into our own structure.
            let known = unsafe { VirtualQuery(Some(at as *const _), &mut m, size_of_val(&m)) } != 0;
            let good = known && m.State == MEM_COMMIT && m.Protect & (PAGE_NOACCESS | PAGE_GUARD) == PAGE_PROTECTION_FLAGS(0);
            if !good || *allocation.get_or_insert(m.AllocationBase) != m.AllocationBase {
                return Err(format!("no committed memory of the title's in one piece at {address:#x}, {} bytes ({from:#x} to {to:#x})", end - address));
            }
            at = m.BaseAddress as u64 + m.RegionSize as u64;
        }
        Ok((from, to))
    }

    /// A buffer over some of a heap that is the title's own memory. (`from` is a whole number of granules.)
    fn over(&self, heap: &ID3D12Heap, from: u64, bytes: u64, flags: D3D12_RESOURCE_FLAGS) -> Result<ID3D12Resource, String> {
        let mut resource: Option<ID3D12Resource> = None;
        // SAFETY: a plain buffer inside the heap.
        unsafe { self.device.CreatePlacedResource(heap, from, &buffer_desc(bytes, flags), D3D12_RESOURCE_STATE_COMMON, None, &mut resource) }
            .map_err(err("a buffer over memory in place"))?;
        let resource = resource.ok_or("no buffer over memory in place")?;
        // SAFETY: a plain debug name on a newly created placed buffer.
        let _ = unsafe { resource.SetName(&HSTRING::from(format!("space shown buffer +{from:#x} ({} KiB)", bytes >> 10))) };
        Ok(resource)
    }

    /// Puts memory behind the bytes where none is yet. It returns when lists on any queue may use them.
    pub(crate) fn back(&self, address: u64, len: u64) -> Result<(), String> {
        if self.backed(address, len) {
            return Ok(());
        }
        self.back_locked(&mut self.lock(), address, len, false)
    }

    /// A buffer lies in the bytes from now on that only the card uses, and the processor where the engine says so: memory stands behind them until it
    /// is let go. `Ok(true)`: some of them were the title's own memory shown in place, and are the card's now, elsewhere: whatever names them by the
    /// card's address has to be told.
    pub(crate) fn hold(&self, address: u64, len: u64) -> Result<bool, String> {
        let mut b = self.lock();
        let shown = Self::holds(address, len) && len <= STEP && Self::touched(address, len).any(|(g, _)| self.shown_at(g) != 0);
        // Something else may lie in the same 64 KiB that needs the title's memory there, or was given it because of such a one. What was only named by
        // addresses in this buffer was this buffer, before the engine said so, or is gone: no two things lie at one address.
        let end = address + len.max(1);
        let others = |b: &Backing, g: u64| {
            let mine = |n: &Named| address <= g * GRANULE + u64::from(n.from) && g * GRANULE + u64::from(n.to) <= end;
            self.shown_at(g) != 0
                && (b.held.contains_key(&g) || b.meant.get(&g).is_some_and(|m| m.buffers != 0 || m.named.as_ref().is_some_and(|n| !mine(n))))
        };
        let with = Self::touched(address, len).map(|(g, _)| g).find(|&g| shown && others(&b, g));
        let needed = with.is_some();
        if let Some(g) = with {
            /// How many are told of; with `DARNER_PC_RENDER_SPACE=1` all.
            const TOLD: u64 = 32;
            if says() || self.counts.with_others.load(Relaxed) < TOLD {
                let held = b.held.get(&g).copied().unwrap_or(0);
                let (buffers, named) = b.meant.get(&g).map_or((0, None), |m| (m.buffers, m.named.as_ref()));
                let named = named.map(|n| format!(", {} named its bytes {}..{} in frame {}", n.who, n.from, n.to, n.frame)).unwrap_or_default();
                tracing::info!(
                    "space: {len} bytes of the card's at {address:#x} lie with others in the title's memory, frame {}: in the 64 KiB at {:#x} are {held} \
                     others of the card's and {buffers} buffers both use{named}",
                    self.frame.load(Relaxed),
                    g * GRANULE
                );
            }
            // Then all of it is that, as far as it goes: a buffer has one address on the card. (Where that cannot be, what is left gets the card's.)
            self.counts.with_others.fetch_add(1, Relaxed);
            if self.show_locked(address, len, &"what lies there with others").is_err() {
                self.counts.not_shown.fetch_add(1, Relaxed);
            }
        }
        if shown && !needed {
            for (g, _) in Self::touched(address, len) {
                b.meant.remove(&g);
            }
        }
        self.back_locked(&mut b, address, len, shown && !needed)?;
        for (g, _) in Self::touched(address, len) {
            *b.held.entry(g).or_default() += 1;
        }
        Ok(shown && !needed)
    }

    /// The buffer that lay there is gone.
    pub(crate) fn let_go(&self, address: u64, len: u64) {
        if !Self::holds(address, len) {
            return;
        }
        let mut b = self.lock();
        let frame = self.frame.load(Relaxed);
        for (g, _) in Self::touched(address, len) {
            b.release(g, frame);
        }
    }

    /// How many frames there were.
    pub(crate) fn frames(&self) -> u64 {
        self.frame.load(Relaxed)
    }

    /// A frame ended: memory nobody has held for [`FRAMES`] of them (and past GPU hardware-fence retirement) is free for others.
    pub(crate) fn frame(&self) {
        let now = self.frame.fetch_add(1, Relaxed) + 1;
        let completed_epoch = self.gpu_epoch.get().map_or(u64::MAX, |ep| ep.completed());
        let retire_epoch = self.gpu_epoch.get().map_or(0, |ep| ep.current());
        let mut b = self.lock();
        if let Some(second) = &mut b.second {
            second.reclaim(now, completed_epoch);
        }
        let legacy = left_twice();
        let mut deferred = Vec::new();
        while let Some((since, g)) = b.expired(now, legacy) {
            if let Some(p) = self.part(g / PER) {
                let read_epoch = p.gpu_read_epoch[(g % PER) as usize].load(Acquire);
                if read_epoch > completed_epoch {
                    deferred.push((since, g));
                    continue;
                }
            }
            if let Some(tile) = b.places.remove(&g) {
                let heap = &mut b.heaps[tile.0 as usize];
                heap.used -= 1;
                if heap.used == 0 {
                    b.empty.push_back((now, tile.0, Instant::now()));
                }
                // Its old place in the window still shows the tile until the address is used again: nothing reads there.
                self.set_granule(g, 0);
                self.set_also_before(g, false);
                b.free.insert(tile);
                if let Some(second) = &mut b.second {
                    if let Some(p) = self.part(g / PER) {
                        p.second[(g % PER) as usize].store(0, Release);
                    }
                    let (gone, affected) = second.forget(g, now, retire_epoch);
                    for ag in affected {
                        if let Some(p) = self.part(ag / PER) {
                            // Clear cached 1-granule fast-path slot if no dedicated `(ag, 1)` row survives.
                            if !second.of.contains_key(&(ag, 1)) {
                                p.second[(ag % PER) as usize].store(0, Release);
                            }
                        }
                    }
                    self.counts.second.fetch_sub(gone, Relaxed);
                }
                self.counts.given_back.fetch_add(GRANULE, Relaxed);
            }
        }
        for (since, g) in deferred {
            b.left.insert(g, since);
            b.leaving.push_back((since, g));
        }
        self.heaps_go(&mut b, now, retire_epoch);
        if self.worker.load(Acquire) {
            let (low, _) = prealloc_floor();
            let to_do = Self::next_prewarm_bytes(&b, low).is_some()
                || b.gone.front().is_some_and(|(sent, epoch, _)| *sent <= self.mapper.done() && *epoch <= completed_epoch);
            drop(b);
            if to_do {
                self.called.notify_one();
            }
        } else {
            let gone = self.past(&mut b);
            drop(b);
            self.let_heaps_go(gone);
        }
    }

    /// Determines the next unfragmented heap size (`HEAP` = `4 MiB` or `LARGE_HEAP` = `16 MiB`) `pc-memory` should pre-allocate:
    /// 1) Always satisfies `b.free.len() < low` with standard `4 MiB` heaps.
    /// 2) Even when `b.free.len() >= low` across fragmented heaps, keeps at least `2` completely empty `4 MiB` heaps warm
    ///    (and `1` completely empty `16 MiB` heap once `b.large_wanted` has been seen and `!card::short()`), eliminating synchronous `at_once` stalls.
    fn next_prewarm_bytes(b: &Backing, low: usize) -> Option<u64> {
        if b.free.len() < low {
            return Some(HEAP);
        }
        if card::short() {
            return None;
        }
        let mut empty_small = 0usize;
        let mut empty_large = 0usize;
        for t in &b.heaps {
            if t.used == 0 && t.heap.is_some() && !t.shows.is_empty() {
                if t.capacity == HEAP_TILES {
                    empty_small += 1;
                } else if t.capacity == LARGE_HEAP_TILES {
                    empty_large += 1;
                }
            }
        }
        if b.large_wanted && large_heap_enabled() && empty_large < 1 {
            return Some(LARGE_HEAP);
        }
        if !b.heaps.is_empty() && empty_small < 2 {
            return Some(HEAP);
        }
        None
    }

    /// Makes heaps ahead of need and gives those nothing leads to any more back to the card, until the process ends: a heap takes a millisecond
    /// or two either way, which nobody who loads or draws should wait. (Where nobody is in here it happens where it comes up.)
    pub(crate) fn work(&self) {
        self.worker.store(true, Release);
        loop {
            if let Err(why) = self.round(true) {
                // (Whoever needs one at once will say the same, and what went wrong for it.)
                tracing::warn!(why, "PC renderer: no memory of the card's ahead of need");
                std::thread::sleep(std::time::Duration::from_secs(5));
            }
        }
    }

    /// One round of that; `wait`: until there is something to do. Whether there was.
    fn round(&self, wait: bool) -> Result<bool, String> {
        let (gone, more_bytes) = {
            let mut b = self.lock();
            loop {
                let (low, _) = prealloc_floor();
                let (gone, more_bytes) = (self.past(&mut b), Self::next_prewarm_bytes(&b, low));
                if more_bytes.is_some() || !gone.is_empty() {
                    break (gone, more_bytes);
                }
                if !wait {
                    return Ok(false);
                }
                b = self.called.wait(b).unwrap_or_else(|e| e.into_inner());
            }
        };
        self.let_heaps_go(gone);
        if let Some(bytes) = more_bytes {
            let heap = self.heap_of(bytes, UPLOAD, D3D12_HEAP_FLAG_CREATE_NOT_ZEROED)?;
            self.counts.ahead.fetch_add(1, Relaxed);
            Self::deal(&mut self.lock(), heap);
        }
        Ok(true)
    }

    /// Heaps nothing leads to any more, out of the books (gated on BOTH mapper COPY completion AND graphics GPU epoch).
    fn past(&self, b: &mut Backing) -> Vec<Heap> {
        if b.gone.is_empty() {
            return Vec::new();
        }
        let done = self.mapper.done();
        let completed_epoch = self.gpu_epoch.get().map_or(u64::MAX, |ep| ep.completed());
        let count = b.gone.iter().take_while(|(sent, epoch, _)| *sent <= done && *epoch <= completed_epoch).count();
        b.gone.drain(..count).map(|(_, _, h)| h).collect()
    }

    fn let_heaps_go(&self, gone: Vec<Heap>) {
        let bytes: u64 = gone.iter().map(|h| h.bytes).sum();
        self.counts.heaps.fetch_sub(bytes, Relaxed);
        self.counts.heaps_gone.fetch_add(gone.len() as u64, Relaxed);
        if !gone.is_empty() {
            super::slow::freed(gone);
        }
    }

    /// The granules of a heap are there for whoever needs some. Returns its heap index.
    fn deal(b: &mut Backing, heap: Heap) -> u32 {
        let tiles = (heap.bytes / GRANULE) as u32;
        let n = b.vacant.pop_first().unwrap_or(b.heaps.len() as u32);
        match b.heaps.get_mut(n as usize) {
            Some(t) => *t = Tiles::dealt(heap),
            None => b.heaps.push(Tiles::dealt(heap)),
        }
        b.free.extend((0..tiles).map(|t| (n, t)));
        n
    }

    /// Heaps nothing was in for [`KEPT`] frames, or for too long by the clock ([`card::is_done_with`], with minimum [`FRAMES`]
    /// cooldown even under `card::short()`), go back to the card, but for [`SPARE`].
    fn heaps_go(&self, b: &mut Backing, now: u64, retire_epoch: u64) {
        let (mut going, mut spared) = (Vec::new(), Vec::new());
        while let Some(&(since, n, at)) = b.empty.front()
            && (since + KEPT <= now || (since + FRAMES <= now && card::is_done_with(at)))
        {
            b.empty.pop_front();
            let idle = |t: &Tiles| t.used == 0 && t.heap.is_some() && !t.shows.is_empty();
            // (Used again since: if it ran empty again, that is written down behind this one.)
            if !idle(&b.heaps[n as usize]) || b.empty.iter().any(|e| e.1 == n) {
                continue;
            }
            let (_, spare) = prealloc_floor();
            let keep_large_spare = b.large_wanted
                && !card::short()
                && b.heaps[n as usize].capacity == LARGE_HEAP_TILES
                && b.heaps.iter().filter(|t| idle(t) && t.capacity == LARGE_HEAP_TILES).count() <= 1;
            if keep_large_spare || b.heaps.iter().filter(|t| idle(t)).count() <= spare {
                spared.push((now, n, Instant::now()));
                continue;
            }
            going.extend(self.nothing_leads_to(b, n));
        }
        b.empty.extend(spared);
        if !going.is_empty() {
            let after = self.mapper.sent();
            b.gone.extend(going.into_iter().map(|h| (after, retire_epoch, h)));
        }
    }

    /// Takes a heap with nothing in it out of the books. Every place that still shows some of it shows nothing from now on: it reads as noughts.
    fn nothing_leads_to(&self, b: &mut Backing, n: u32) -> Option<Heap> {
        let tiles = &mut b.heaps[n as usize];
        let heap = tiles.heap.take()?;
        let mut places: Vec<Place> = Vec::new();
        for (t, shows) in std::mem::take(&mut tiles.shows).into_iter().enumerate() {
            b.free.remove(&(n, t as u32));
            places.extend(shows.into_iter().filter(|p| b.shown.get(p) == Some(&(n, t as u32)) && b.shown.remove(p).is_some()));
        }
        b.vacant.insert(n);
        places.sort_unstable();
        let mut owned: Vec<(&ID3D12Resource, Vec<Row>)> = Vec::new();
        for of_window in places.chunk_by(|a, b| (a.0, a.1) == (b.0, b.1)) {
            let (step, earlier, _) = of_window[0];
            let Ok(window) = self.window_from(step.into(), earlier.into()) else { continue };
            let rows: Vec<Row> = of_window.chunk_by(|a, b| a.2 + 1 == b.2).map(|r| Row { to: r[0].2, from: 0, tiles: r.len() as u32 }).collect();
            owned.push((&window.resource, rows));
        }
        let batches: Vec<(&ID3D12Resource, &[Row])> = owned.iter().map(|(w, rows)| (*w, rows.as_slice())).collect();
        self.mapper.unmap_retired(&batches);
        Some(heap)
    }

    /// (Under the backing's lock. `instead`: also behind what is shown in place, which it is no longer then.)
    fn back_locked(&self, b: &mut Backing, address: u64, len: u64, instead: bool) -> Result<(), String> {
        if !Self::holds(address, len) || len > STEP {
            self.counts.outside.fetch_add(1, Relaxed);
            return Err(format!("{address:#x} and {len} bytes behind it have no window"));
        }
        if !instead && self.backed(address, len) {
            return Ok(());
        }
        let began = std::time::Instant::now();
        let (mut fresh, mut over_seam): (Vec<u64>, Vec<u64>) = (Vec::new(), Vec::new());
        let mut runs = Runs::default();
        // Wave 20: guarantee contiguous ReBAR CPU pointers and single-run `UpdateTileMappings` for multi-tile
        // buffers (`2..=64` tiles in `4 MiB` heaps, and `65..=256` tiles in `16 MiB` heaps on `>= 12 GiB` VRAM).
        // Previously, `b.free.range((h, 0)..).next()` picked non-contiguous hole tiles in fragmented heaps,
        // causing `19,498` `miss[contig]` locks (`11.95 GiB` / `1,407 ms` CPU memcpy) on `m2` buffers.
        let mut fresh_span: Option<(u64, u64)> = None;
        let mut need_fresh: u32 = 0;
        for (g, _) in Self::touched(address, len) {
            if (instead || self.shown_at(g) == 0) && self.granule(g) == 0 && !b.places.contains_key(&g) {
                need_fresh += 1;
                fresh_span = Some(match fresh_span {
                    Some((lo, hi)) => (lo.min(g), hi.max(g)),
                    None => (g, g),
                });
            }
        }
        let mut remaining_fresh = need_fresh;
        let use_large = large_heap_enabled();
        let find_adjacent_run = |b: &Backing, want: u32, span: Option<(u64, u64)>| -> Option<(u32, u32)> {
            let (first_g, last_g) = span?;
            // Include `want == 1` (`total_tiles >= 1`) so sequential 1-tile (`64 KiB`) streaming buffers pack into
            // adjacent heap tiles `(h, prev_t + 1)` and coalesce into a single `UpdateTileMappings` row & call!
            if want == 0 || last_g.saturating_sub(first_g) + 1 != u64::from(want) {
                return None;
            }
            // Prefer extending the exact heap/tile immediately after an already-backed leading neighbor granule.
            if first_g > 0
                && let Some(&(h, prev_t)) = b.places.get(&(first_g - 1))
                && let Some(start_t) = prev_t.checked_add(1)
                && start_t.checked_add(want).is_some_and(|end| end <= b.heaps[h as usize].capacity)
                && (0..want).all(|k| b.free.contains(&(h, start_t + k)))
            {
                return Some((h, start_t));
            }
            // Or prepending right before an already-backed trailing neighbor granule.
            if let Some(&(h, next_t)) = b.places.get(&(last_g + 1))
                && let Some(start_t) = next_t.checked_sub(want)
                && (0..want).all(|k| b.free.contains(&(h, start_t + k)))
            {
                return Some((h, start_t));
            }
            None
        };
        let find_contiguous_run = |b: &Backing, want: u32, max_cap: u32| -> Option<(u32, u32)> {
            if want < 2 {
                return None;
            }
            for (h, t) in b.heaps.iter().enumerate() {
                if t.heap.is_none() || t.shows.is_empty() || t.capacity > max_cap || t.capacity.saturating_sub(t.used) < want {
                    continue;
                }
                let h = h as u32;
                let (mut run_start, mut run_len, mut prev) = (0u32, 0u32, u32::MAX);
                for &(_, tile) in b.free.range((h, 0)..=(h, u32::MAX)) {
                    if run_len > 0 && tile == prev + 1 {
                        run_len += 1;
                    } else {
                        run_start = tile;
                        run_len = 1;
                    }
                    prev = tile;
                    if run_len == want {
                        return Some((h, run_start));
                    }
                }
            }
            None
        };
        let pick_heap = |b: &Backing, want: u32| -> Option<u32> {
            if want < 2 {
                return None;
            }
            // Prefer standard 4 MiB heaps for small/medium buffers so large 16 MiB heaps stay unfragmented.
            if want < HEAP_TILES {
                if let Some((h, _)) = b
                    .heaps
                    .iter()
                    .enumerate()
                    .find(|(_, t)| t.heap.is_some() && !t.shows.is_empty() && t.capacity <= HEAP_TILES && t.capacity.saturating_sub(t.used) >= want)
                {
                    return Some(h as u32);
                }
            }
            if let Some((h, _)) = b
                .heaps
                .iter()
                .enumerate()
                .find(|(_, t)| t.heap.is_some() && !t.shows.is_empty() && t.capacity.saturating_sub(t.used) >= want)
            {
                return Some(h as u32);
            }
            b.heaps
                .iter()
                .enumerate()
                .filter(|(_, t)| t.heap.is_some() && !t.shows.is_empty() && t.used < t.capacity)
                .max_by_key(|(_, t)| t.capacity - t.used)
                .map(|(h, _)| h as u32)
        };
        let use_large_for_buf = use_large && (LARGE_HEAP_MIN_TILES..=LARGE_HEAP_TILES).contains(&need_fresh);
        if use_large_for_buf {
            b.large_wanted = true;
        }
        let use_xl_for_buf = use_large && (LARGE_HEAP_TILES + 1..=XL_HEAP_MAX_TILES).contains(&need_fresh);
        let mut contiguous_run: Option<(u32, u32)> = if let Some(adj) = find_adjacent_run(b, need_fresh, fresh_span) {
            Some(adj)
        } else if use_xl_for_buf {
            if let Some(found) = find_contiguous_run(b, need_fresh, XL_HEAP_MAX_TILES) {
                Some(found)
            } else {
                let hurry = std::time::Instant::now();
                let bytes = u64::from(need_fresh) * GRANULE;
                let h = Self::deal(b, self.heap_of(bytes, UPLOAD, D3D12_HEAP_FLAG_CREATE_NOT_ZEROED)?);
                self.counts.at_once.fetch_add(1, Relaxed);
                slow::spent(On::Heaps, hurry.elapsed());
                Some((h, 0))
            }
        } else if use_large_for_buf {
            if let Some(found) = find_contiguous_run(b, need_fresh, LARGE_HEAP_TILES) {
                Some(found)
            } else {
                let hurry = std::time::Instant::now();
                let h = Self::deal(b, self.heap_of(LARGE_HEAP, UPLOAD, D3D12_HEAP_FLAG_CREATE_NOT_ZEROED)?);
                self.counts.at_once.fetch_add(1, Relaxed);
                slow::spent(On::Heaps, hurry.elapsed());
                Some((h, 0))
            }
        } else if (2..=HEAP_TILES).contains(&need_fresh) {
            if let Some(found) = find_contiguous_run(b, need_fresh, HEAP_TILES).or_else(|| find_contiguous_run(b, need_fresh, u32::MAX)) {
                Some(found)
            } else {
                let hurry = std::time::Instant::now();
                let h = Self::deal(b, self.heap_of(HEAP, UPLOAD, D3D12_HEAP_FLAG_CREATE_NOT_ZEROED)?);
                self.counts.at_once.fetch_add(1, Relaxed);
                slow::spent(On::Heaps, hurry.elapsed());
                Some((h, 0))
            }
        } else {
            None
        };
        let mut preferred_heap: Option<u32> = contiguous_run.map(|(h, _)| h).or_else(|| pick_heap(b, remaining_fresh));
        for (g, over) in Self::touched(address, len) {
            // (Shown in place: that is its memory.)
            if !instead && self.shown_at(g) != 0 {
                continue;
            }
            if self.granule(g) == 0 {
                // (A mapping that failed half way left a place without a window: it is used now.)
                if !b.places.contains_key(&g) {
                    if b.free.is_empty() {
                        let hurry = std::time::Instant::now();
                        let bytes = if use_large_for_buf { LARGE_HEAP } else { HEAP };
                        let h = Self::deal(b, self.heap_of(bytes, UPLOAD, D3D12_HEAP_FLAG_CREATE_NOT_ZEROED)?);
                        self.counts.at_once.fetch_add(1, Relaxed);
                        slow::spent(On::Heaps, hurry.elapsed());
                        preferred_heap = Some(h);
                    }
                    // Contiguous tile run for 2..=256-tile buffers; same-heap locality for >16 MiB; first-fit for 1-tile (backfills fragmented heaps).
                    let tile = if let Some((h, next_tile)) = &mut contiguous_run
                        && b.free.remove(&(*h, *next_tile))
                    {
                        let chosen = (*h, *next_tile);
                        *next_tile += 1;
                        chosen
                    } else if let Some(h) = preferred_heap
                        && let Some(&found) = b.free.range((h, 0)..=(h, u32::MAX)).next()
                    {
                        b.free.remove(&found);
                        found
                    } else {
                        preferred_heap = pick_heap(b, remaining_fresh);
                        if let Some(h) = preferred_heap
                            && let Some(&found) = b.free.range((h, 0)..=(h, u32::MAX)).next()
                        {
                            b.free.remove(&found);
                            found
                        } else {
                            preferred_heap = None;
                            b.free.pop_first().ok_or("no tile")?
                        }
                    };
                    remaining_fresh = remaining_fresh.saturating_sub(1);
                    b.heaps[tile.0 as usize].used += 1;
                    b.places.insert(g, tile);
                }
                runs.add(g / PER, 0, (g % PER) as u32, b.places[&g]);
                if let Some(second) = &b.second {
                    for &(n, _) in second.at.get(&g).into_iter().flatten() {
                        runs.add(second.from / STEP, 0, (second.from % STEP / GRANULE) as u32 + n, b.places[&g]);
                    }
                }
                for (step, earlier, to) in self.seen_earlier(g) {
                    runs.add(step, earlier, to, b.places[&g]);
                }
                fresh.push(g);
            }
            if over && !self.also_before(g) {
                let before = address / STEP;
                runs.add(before, 0, (g - before * PER) as u32, b.places[&g]);
                over_seam.push(g);
            }
        }
        for &g in &fresh {
            let (heap, tile) = b.places[&g];
            let cpu = b.heaps[heap as usize].there().cpu + tile as usize * GRANULE as usize;
            if instead && self.shown_at(g) != 0 {
                // (What else lies there and was never announced is there still. If some of it cannot be read, zero first so no stale recycled VRAM leaks.)
                // SAFETY: newly allocated or recycled tile owned exclusively by `Space` under lock before mapping.
                let dst = unsafe { std::slice::from_raw_parts_mut(cpu as *mut u8, GRANULE as usize) };
                if !files::copied(g * GRANULE, dst) {
                    dst.fill(0);
                    files::copied(g * GRANULE, dst);
                }
                self.counts.instead.fetch_add(1, Relaxed);
            } else {
                // Wave 24C: deterministically zero newly-allocated (`CREATE_NOT_ZEROED`) and recycled `b.free` VRAM tiles
                // before `UpdateTileMappings` exposes them to the GPU (matches Xbox zeroed unified pages for `in_pool`,
                // partial `O_UNLOCK`, and sparse compute buffers without stale NaN/vertex/count garbage).
                // SAFETY: `cpu` points to our mapped 64 KiB tile (`GRANULE` bytes), not yet published to any GPU window.
                unsafe { std::ptr::write_bytes(cpu as *mut u8, 0, GRANULE as usize) };
            }
        }
        if !fresh.is_empty() {
            // Flush write-combined stores before `UpdateTileMappings` signals the mapper fence to GPU queues.
            // SAFETY: x86_64 `sfence` is always available.
            #[cfg(target_arch = "x86_64")]
            unsafe {
                std::arch::x86_64::_mm_sfence();
            }
        }
        self.map(b, runs.0)?;
        if Self::next_prewarm_bytes(b, prealloc_floor().0).is_some() && self.worker.load(Acquire) {
            self.called.notify_one();
        }
        self.counts.backed.fetch_add(fresh.len() as u64 * GRANULE, Relaxed);
        self.counts.over_seams.fetch_add(over_seam.len() as u64, Relaxed);
        for g in fresh {
            let (heap, tile) = b.places[&g];
            let cpu = b.heaps[heap as usize].there().cpu + tile as usize * GRANULE as usize;
            self.set_granule(g, cpu);
            self.part_of(g / PER).shown_at[(g % PER) as usize].store(0, Release);
        }
        for g in over_seam {
            self.set_also_before(g, true);
        }
        self.counts.mapping_us.fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        slow::spent(On::Mapping, began.elapsed());
        Ok(())
    }

    /// Shows the runs' tiles in their windows. Queues that run lists wait for it ([`Mapper::before`]); nobody does here.
    fn map(&self, b: &mut Backing, mut runs: Vec<Run>) -> Result<(), String> {
        if runs.is_empty() {
            return Ok(());
        }
        // (A call takes as many as there are of one window and one heap, and costs as much as for one;
        // enqueue every chunk in one `map_many` lock+wake so one buffer never splits across two signals.)
        let of = |r: &Run| (r.window, r.earlier, r.heap);
        runs.sort_by_key(of);
        let mut owned: Vec<(&ID3D12Resource, &ID3D12Heap, Vec<Row>)> = Vec::new();
        for some in runs.chunk_by(|a, b| of(a) == of(b)) {
            let w = self.window_from(some[0].window, some[0].earlier)?;
            let heap = &b.heaps[some[0].heap as usize].there().heap;
            let rows: Vec<Row> = some.iter().map(|r| Row { to: r.to, from: r.from, tiles: r.tiles }).collect();
            owned.push((&w.resource, heap, rows));
        }
        let batches: Vec<(&ID3D12Resource, Option<&ID3D12Heap>, &[Row])> = owned.iter().map(|(w, h, rows)| (*w, Some(*h), rows.as_slice())).collect();
        self.mapper.map_many(&batches);
        for r in &runs {
            for i in 0..r.tiles {
                let (place, tile) = ((r.window as u32, r.earlier as u8, r.to + i), (r.heap, r.from + i));
                b.shown.insert(place, tile);
                if let Some(shows) = b.heaps[r.heap as usize].shows.get_mut(tile.1 as usize) {
                    if shows.len() > 4 {
                        shows.retain(|p| *p != place && b.shown.get(p) == Some(&tile));
                    }
                    shows.push(place);
                }
            }
        }
        self.counts.mappings.fetch_add(runs.len() as u64, Relaxed);
        Ok(())
    }

    /// Memory of its own behind the block of the engine's frames, for good; it returns where the processor finds it, in one piece. (Once.) The
    /// first `named` bytes are the arena's pages, with constants in them. What lies before `read` the processor only writes: that is memory
    /// of the card. The rest it reads too (lists of things placed in the world, for one, some thousands a frame): that is ordinary memory for
    /// the processor and other memory for the card, which gets there what the engine is done with ([`Self::written_back`]).
    ///
    /// Windows puts the block anywhere, over the beginning of a window too: then what lies behind that is in both, as with buffers.
    pub(crate) fn arena(&self, address: u64, len: u64, named: u64, read: u64) -> Result<usize, String> {
        if address % GRANULE != 0 || !Self::holds(address, len) || len == 0 || len > STEP {
            return Err(format!("an arena of {len} bytes at {address:#x} does not begin on a granule, or has no window"));
        }
        let tiles = len.div_ceil(GRANULE);
        let mut b = self.lock();
        let (from, to) = (address / GRANULE, address / GRANULE + tiles);
        if (from..to).any(|g| b.places.contains_key(&g)) || self.arena.get().is_some() {
            return Err("something lies in the arena already".into());
        }
        // (The tile both kinds share is of the second.)
        let card = (read / GRANULE).min(tiles);
        let own = tiles - card;
        let (heaps, on_card, write_watch) = self.in_a_row(card * GRANULE, own * GRANULE)?;
        let cpu = heaps[0].1.cpu;
        let copy = (own != 0).then(|| self.heap(own * GRANULE)).transpose()?;
        // SAFETY: two mappings that stay (below), on 64 KiB each; memory of a new heap is nought.
        let cached = copy.as_ref().map(|c| {
            let c = unsafe { Cached::new(cpu + (card * GRANULE) as usize, c.cpu, (own * GRANULE) as usize) };
            if write_watch { c.with_write_watch() } else { c }
        });
        let first = b.heaps.len() as u32;
        b.heaps.extend(heaps.into_iter().map(|(_, h)| Tiles::whole(h)));
        let second = b.heaps.len() as u32;
        b.heaps.extend(copy.map(Tiles::whole));
        let mut runs = Vec::new();
        let begins_in = address / STEP;
        let mut over_seam = Runs::default();
        for (heap, tile, count) in [(first, 0, card), (second, card, own)].into_iter().filter(|(.., count)| *count != 0) {
            runs.push(Run { window: begins_in, earlier: 0, to: (address % STEP / GRANULE + tile) as u32, heap, from: 0, tiles: count as u32 });
            for t in 0..count {
                let (g, place) = (from + tile + t, (heap, t as u32));
                b.places.insert(g, place);
                if g / PER != begins_in {
                    over_seam.add(g / PER, 0, (g % PER) as u32, place);
                }
                runs.extend(self.seen_earlier(g).map(|(window, earlier, to)| Run { window, earlier, to, heap, from: t as u32, tiles: 1 }));
            }
        }
        runs.extend(over_seam.0);
        self.map(&mut b, runs)?;
        for g in (from..to).filter(|g| g / PER != begins_in) {
            self.set_also_before(g, true);
            self.counts.over_seams.fetch_add(1, Relaxed);
        }
        for (tile, g) in (from..to).enumerate() {
            *b.held.entry(g).or_default() += 1;
            self.set_granule(g, cpu + tile * GRANULE as usize);
        }
        drop(b);
        let short = self.short(address, named).unwrap_or(0);
        let _ = self.arena.set(Arena { cpu: cpu as u64, address, len, named, short, on_card, cached });
        super::overlap::frames_data(self.va(address), len, named, read);
        Ok(cpu)
    }

    /// Memory of ours the processor writes in place, with an address below [`SHORT`] too: what is written there the programs can name.
    pub(crate) fn near(&self, bytes: u64) -> Result<Mapped, String> {
        let count = bytes.div_ceil(GRANULE);
        // Reserve before making a heap: Kept can ask again on every miss when full (`Darner e3c3a52`, #1215).
        let (at, short) = {
            let mut b = self.lock();
            let second = b.second.as_mut().ok_or("no low addresses are to be had")?;
            self.window(second.from / STEP)?;
            let Some(at) = second.for_ours(count) else {
                let mib = u64::from(second.granules) * GRANULE >> 20;
                return Err(format!("{mib} MiB of low addresses are too few"));
            };
            (at, second.from + at * GRANULE)
        };
        let h = self.heap(count * GRANULE).inspect_err(|_| {
            if let Some(second) = &mut self.lock().second {
                second.not_for_ours(at, count);
            }
        })?;
        let (resource, cpu) = (h._whole.clone(), h.cpu);
        let mut b = self.lock();
        let n = b.heaps.len() as u32;
        b.heaps.push(Tiles::whole(h));
        self.map(&mut b, vec![Run { window: short / STEP, earlier: 0, to: (short % STEP / GRANULE) as u32, heap: n, from: 0, tiles: count as u32 }])?;
        // SAFETY: a plain question.
        Ok(Mapped { va: unsafe { resource.GetGPUVirtualAddress() }, cpu, resource, bytes: count * GRANULE, short })
    }

    /// The card's address and short address (0: none) of bytes that are already backed for good in memory shown in place or in the arena.
    /// `None`: use the general backing, short and address lookups.
    pub(crate) fn known_bytes(&self, address: u64, len: u64) -> Option<(u64, u64)> {
        if len == 0 {
            return None;
        }
        let end = address.checked_add(len)?;
        if let Some(s) = self.shown(address) {
            return (end <= s.to).then(|| (s.va + (address - s.from), 0));
        }
        let b = self.arena.get()?;
        let offset = address.wrapping_sub(b.address);
        if offset >= b.len || end.wrapping_sub(b.address) > b.len {
            return None;
        }
        let va = self.window_at(address)?.va + address % STEP;
        if address % 16 != 0 {
            return Some((va, 0));
        }
        if end <= SHORT {
            return Some((va, address));
        }
        if offset < b.named && b.short != 0 {
            return Some((va, b.short + offset));
        }
        None
    }

    /// Lock-free lookup of an already-available address below [`SHORT`] (native low address, arena constant
    /// window, or an already-mapped single-granule second address). Never allocates new [`Second`] granules,
    /// never emits `UpdateTileMappings`, and never increments `no_second`: used for transient non-constant raw
    /// buffer SRVs so multi-megabyte streaming/scene buffers never exhaust [`Second`] and starve real constants.
    #[inline]
    pub(crate) fn short_if_known(&self, address: u64, len: u64) -> Option<u64> {
        if !Self::holds(address, len) || self.shown(address).is_some() {
            return None;
        }
        if address + len <= SHORT {
            return Some(address);
        }
        if let Some(b) = self.arena.get()
            && address.wrapping_sub(b.address) < b.named
            && (address - b.address).checked_add(len).is_some_and(|end| end <= b.named)
        {
            return (b.short != 0).then(|| b.short + (address - b.address));
        }
        if self.second_from == 0 {
            return None;
        }
        let first = address / GRANULE;
        let count = (address + len.max(1) - 1) / GRANULE - first + 1;
        if count != 1 {
            return None;
        }
        let n = self.part(first / PER)?.second[(first % PER) as usize].load(Acquire);
        (n != 0).then(|| self.second_from + u64::from(n - 1) * GRANULE + address % GRANULE)
    }

    /// An address below [`SHORT`] that means the same bytes: the address itself where it is one. `None`: they have none (the title's own
    /// memory shown in place has one address only, and the window over that shows nothing).
    pub(crate) fn short(&self, address: u64, len: u64) -> Option<u64> {
        if self.shown(address).is_some() {
            return None;
        }
        if address + len <= SHORT {
            return Some(address);
        }
        if let Some(b) = self.arena.get()
            && address.wrapping_sub(b.address) < b.named
            && (address - b.address).checked_add(len).is_some_and(|end| end <= b.named)
        {
            return (b.short != 0).then(|| b.short + (address - b.address));
        }
        let found = self.second(address, len);
        if found.is_none() {
            self.counts.no_second.fetch_add(1, Relaxed);
        }
        found
    }

    fn second(&self, address: u64, len: u64) -> Option<u64> {
        if !Self::holds(address, len) || self.shown(address).is_some() {
            return None;
        }
        let first = address / GRANULE;
        let count = ((address + len.max(1) - 1) / GRANULE - first + 1) as u32;
        // Constants of a draw, nearly always: inside one granule that has its second address already.
        let alone = if count == 1 { self.part(first / PER).map(|p| &p.second[(first % PER) as usize]) } else { None };
        if let Some(n) = alone.map(|a| a.load(Acquire)).filter(|&n| n != 0) {
            return Some(self.second_from + u64::from(n - 1) * GRANULE + address % GRANULE);
        }
        let mut b = self.lock();
        let b = &mut *b;
        let second = b.second.as_mut()?;
        let (from, window) = (second.from, second.from / STEP);
        let place = |n: u32| Some(from + u64::from(n) * GRANULE + address % GRANULE);
        let known = |n: u32| {
            if let Some(a) = alone {
                a.store(n + 1, Release);
            }
        };
        if let Some(n) = second.find_covering(first, count) {
            known(n);
            return place(n);
        }
        self.window(window).ok()?;
        let n = second.name(first, count)?;
        let mut runs = Runs::default();
        let base_to = ((from % STEP) / GRANULE) as u32 + n;
        for (k, g) in (first..first + u64::from(count)).enumerate() {
            // (Without memory yet: it is shown here too as soon as it has some.)
            if let Some(&tile) = b.places.get(&g) {
                runs.add(window, 0, base_to + k as u32, tile);
            }
        }
        self.counts.second.fetch_add(u64::from(count), Relaxed);
        if !runs.0.is_empty() {
            self.map(b, runs.0).ok()?;
        }
        known(n);
        place(n)
    }

    /// Memory of the card and ordinary memory behind it, in one piece for the processor.
    /// Tries contiguous `MEM_WRITE_WATCH` private memory first so lasting frame data copies only dirty 4 KiB pages.
    fn in_a_row(&self, card: u64, own: u64) -> Result<(Vec<(u64, Heap)>, u64, bool), String> {
        let ordinary = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        };
        if own == 0 {
            return Ok((vec![(card, self.heap(card)?)], card, false));
        }
        if card != 0 {
            // (What does not fit is kept until the end: it fills the holes between others' addresses that the next would go to.)
            let mut others = Vec::new();
            while others.len() < 64 && (others.len() as u64 + 1) * (card + own) <= TRIED {
                let a = self.heap(card)?;
                let (ok, ww) = ordinary_at(a.cpu + card as usize, own as usize);
                if ok {
                    let now = self.counts.heaps.fetch_add(own, Relaxed) + own;
                    self.counts.heaps_most.fetch_max(now, Relaxed);
                    return Ok((vec![(card, a)], card, ww));
                }
                let b = self.heap_of(own, ordinary, D3D12_HEAP_FLAG_NONE)?;
                if b.cpu == a.cpu + card as usize {
                    return Ok((vec![(card, a), (own, b)], card, false));
                }
                others.push((a, b));
            }
        }
        Ok((vec![(card + own, self.heap_of(card + own, ordinary, D3D12_HEAP_FLAG_NONE)?)], 0, false))
    }

    fn heap(&self, bytes: u64) -> Result<Heap, String> {
        self.heap_of(bytes, UPLOAD, D3D12_HEAP_FLAG_NONE)
    }

    fn heap_of(&self, bytes: u64, properties: D3D12_HEAP_PROPERTIES, flags: D3D12_HEAP_FLAGS) -> Result<Heap, String> {
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: bytes,
            Properties: properties,
            Alignment: D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS | flags,
        };
        let mut whole: Option<ID3D12Resource> = None;
        // SAFETY: plain creations; the whole heap as one buffer gives the processor's address of it, mapped for good.
        unsafe {
            let heap = if properties.Type == D3D12_HEAP_TYPE_GPU_UPLOAD {
                cvv::heap(&self.device, &desc)?
            } else {
                let mut heap: Option<ID3D12Heap> = None;
                self.device.CreateHeap(&desc, &mut heap).map_err(err("a heap"))?;
                heap.ok_or("no heap")?
            };
            let kind = match (properties.Type, properties.MemoryPoolPreference) {
                (D3D12_HEAP_TYPE_GPU_UPLOAD, _) => "gpu-upload",
                (D3D12_HEAP_TYPE_DEFAULT, _) => "default",
                (D3D12_HEAP_TYPE_UPLOAD, _) => "upload",
                (D3D12_HEAP_TYPE_CUSTOM, D3D12_MEMORY_POOL_L0) => "custom-l0",
                _ => "custom",
            };
            let _ = heap.SetName(&HSTRING::from(format!("space heap ({kind}, {} KiB)", bytes >> 10)));
            if properties.MemoryPoolPreference != D3D12_MEMORY_POOL_L0 {
                card::stays(&self.device, &heap, false);
            }
            self.device
                .CreatePlacedResource(&heap, 0, &buffer_desc(bytes, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS), D3D12_RESOURCE_STATE_COMMON, None, &mut whole)
                .map_err(err("a heap's buffer"))?;
            let whole = whole.ok_or("no buffer over the heap")?;
            let _ = whole.SetName(&HSTRING::from(format!("space heap buffer ({kind}, {} KiB)", bytes >> 10)));
            let mut cpu = std::ptr::null_mut();
            whole.Map(0, None, Some(&mut cpu)).map_err(err("a heap's mapping"))?;
            let now = self.counts.heaps.fetch_add(bytes, Relaxed) + bytes;
            self.counts.heaps_most.fetch_max(now, Relaxed);
            Ok(Heap { heap, _whole: whole, cpu: cpu as usize, bytes })
        }
    }

    /// Where the processor finds the byte at a title address (as far as its granule goes).
    #[inline]
    pub(crate) fn pointer(&self, address: u64) -> Option<*mut u8> {
        if address >= SPAN {
            return None;
        }
        if self.shown(address).is_some() {
            return Some(address as *mut u8);
        }
        let base = self.granule(address / GRANULE);
        (base != 0).then(|| (base + (address % GRANULE) as usize) as *mut u8)
    }

    /// Copies the bytes at a title address to `to`. `false`: there is no memory behind some of them.
    ///
    /// # Safety
    /// `to` has room for `len` bytes, and nobody writes the bytes meanwhile.
    pub(crate) unsafe fn read(&self, address: u64, to: *mut u8, len: u64) -> bool {
        let mut done = 0;
        while done < len {
            let at = address + done;
            let n = (GRANULE - at % GRANULE).min(len - done);
            let Some(from) = self.pointer(at) else { return false };
            // SAFETY: inside one granule, which has memory; the caller's for the other side.
            unsafe { std::ptr::copy_nonoverlapping(from, to.add(done as usize), n as usize) };
            done += n;
        }
        true
    }

    /// Copies the processor's bytes at `from` to a title address on the card.
    /// Uses AVX2 non-temporal streaming stores (`_mm256_stream_si256`) for `>= 256 B` writes into write-combined
    /// ReBAR card memory so 24 MiB/frame uploads do not thrash CPU L3 / 3D V-Cache, with a single-granule fast path.
    ///
    /// # Safety
    /// `from` is readable for `len` bytes.
    pub(crate) unsafe fn write(&self, address: u64, from: *const u8, len: u64) -> Result<(), String> {
        // Fast path: single already-backed card VRAM granule (resolves `Part` once without `backed()` + `pointer()` + `part()`).
        if len != 0
            && Self::holds(address, len)
            && (address % GRANULE) + len <= GRANULE
            && let Some(p) = self.part(address / STEP)
        {
            let slot = (address % STEP / GRANULE) as usize;
            if p.shown_at[slot].load(Acquire) & BLOCK == 0 {
                let base = p.granules[slot].load(Acquire);
                if base != 0 {
                    let to = (base + (address % GRANULE) as usize) as *mut u8;
                    if from != to {
                        let mut streamed = false;
                        // SAFETY: `len` stays within this single backed granule; `from != to` do not overlap.
                        unsafe { copy_to_card(from, to, len as usize, &mut streamed) };
                        if streamed {
                            // SAFETY: ensures non-temporal WC stores are visible before the `Release` stamp bump.
                            unsafe { std::arch::x86_64::_mm_sfence() };
                        }
                        p.written[slot].fetch_add(1, Release);
                    }
                    self.in_place(address, len);
                    self.counts.writes.fetch_add(1, Relaxed);
                    self.counts.written.fetch_add(len, Relaxed);
                    return Ok(());
                }
            }
        }
        self.back(address, len)?;
        let mut done = 0u64;
        let mut streamed = false;
        let mut wrote_any = false;
        while done < len {
            let at = address + done;
            let mut n = (GRANULE - at % GRANULE).min(len - done);
            let mut is_card = false;
            let to = if let Some(p) = self.part(at / STEP) {
                let slot = (at % STEP / GRANULE) as usize;
                if p.shown_at[slot].load(Acquire) & BLOCK != 0 {
                    at as *mut u8
                } else {
                    let base = p.granules[slot].load(Acquire);
                    if base != 0 {
                        is_card = true;
                        (base + (at % GRANULE) as usize) as *mut u8
                    } else {
                        self.back(at, n)?;
                        is_card = self.shown(at).is_none();
                        self.pointer(at).ok_or("a granule without memory")?
                    }
                }
            } else {
                self.back(at, n)?;
                is_card = self.shown(at).is_none();
                self.pointer(at).ok_or("a granule without memory")?
            };
            // Coalesce immediately following contiguous ReBAR VRAM granules into one AVX2 non-temporal copy span.
            if is_card {
                while done + n < len {
                    let next_at = address + done + n;
                    let Some(p) = self.part(next_at / STEP) else { break };
                    let slot = (next_at % STEP / GRANULE) as usize;
                    if p.shown_at[slot].load(Acquire) & BLOCK != 0 {
                        break;
                    }
                    let next_base = p.granules[slot].load(Acquire);
                    if next_base == 0 || next_base != (to as usize).wrapping_add(n as usize) {
                        break;
                    }
                    n += GRANULE.min(len - (done + n));
                }
            }
            // SAFETY: `n` bytes span backed contiguous VRAM (or one granule); the source is the caller's.
            let src = unsafe { from.add(done as usize) };
            // (Memory shown in place is its own source.)
            if src != to {
                if is_card {
                    // SAFETY: `n` bytes inside contiguous backed card VRAM; `src != to` do not overlap.
                    unsafe { copy_to_card(src, to, n as usize, &mut streamed) };
                } else {
                    // SAFETY: as above; what is not the same place does not overlap.
                    unsafe { std::ptr::copy_nonoverlapping(src, to, n as usize) };
                }
                wrote_any = true;
            }
            done += n;
        }
        if streamed {
            // SAFETY: single fence after all non-temporal WC stores in this write before `Release` stamp bumps.
            unsafe { std::arch::x86_64::_mm_sfence() };
        }
        if wrote_any && len != 0 {
            for g in address / GRANULE..=(address + len - 1) / GRANULE {
                if let Some(p) = self.part(g / PER) {
                    p.written[(g % PER) as usize].fetch_add(1, Release);
                }
            }
        }
        self.in_place(address, len);
        self.counts.writes.fetch_add(1, Relaxed);
        self.counts.written.fetch_add(len, Relaxed);
        Ok(())
    }

    /// Records that bytes in `address..address + len` were modified directly in mapped ReBAR VRAM
    /// (bypassing [`Self::write`]), bumping each touched granule's write stamp so [`super::kept::Kept`]
    /// invalidates any cached constant copies over that range.
    pub(crate) fn mark_written(&self, address: u64, len: u64) {
        if len == 0 || !Self::holds(address, len) {
            return;
        }
        for g in address / GRANULE..=(address + len - 1) / GRANULE {
            if let Some(p) = self.part(g / PER) {
                p.written[(g % PER) as usize].fetch_add(1, Release);
            }
        }
    }

    /// Bytes of the heaps, without what of the frames' data lies in ordinary memory.
    pub(super) fn bytes_on_card(&self) -> u64 {
        self.counts.heaps.load(Relaxed).saturating_sub(self.arena.get().map_or(0, |b| b.len - b.on_card))
    }

    /// The counters in one line.
    pub(crate) fn line(&self) -> String {
        let c = &self.counts;
        let mib = |v: &AtomicU64| v.load(Relaxed) >> 20;
        let (for_good, (dealt, empty, half)) = {
            let b = self.lock();
            let of = b.heaps.iter().filter(|t| t.heap.is_some() && !t.shows.is_empty());
            let heaps = of.fold((0, 0, 0), |(n, empty, half), t| {
                let used = u64::from(t.used) * GRANULE;
                (n + (HEAP >> 20), empty + u64::from(used == 0), half + u64::from(used != 0 && used < HEAP / 2))
            });
            (b.meant.values().filter(|m| m.named.is_some()).count(), heaps)
        };
        format!(
            "space: {} MiB behind addresses, {} MiB in heaps ({dealt} of them dealt out in pieces: {empty} heaps empty, {half} not half full; {} made ahead, {} \
             when needed at once; at most {}; {} went back; {} mappings, {} ms, {} granules over a seam), {} writes with {} MiB, {} outside; title memory shown in place: {} blocks, {} MiB, {} opened by their address, {} refused; {} granules of it got the card's instead, {} are named by addresses alone, {} buffers of the card's lay there with others",
            (c.backed.load(Relaxed) - c.given_back.load(Relaxed)) >> 20,
            mib(&c.heaps),
            c.ahead.load(Relaxed),
            c.at_once.load(Relaxed),
            mib(&c.heaps_most),
            c.heaps_gone.load(Relaxed),
            c.mappings.load(Relaxed),
            c.mapping_us.load(Relaxed) / 1000,
            c.over_seams.load(Relaxed),
            c.writes.load(Relaxed),
            mib(&c.written),
            c.outside.load(Relaxed),
            c.shows.load(Relaxed),
            mib(&c.shown),
            c.by_address.load(Relaxed),
            c.not_shown.load(Relaxed),
            c.instead.load(Relaxed),
            for_good,
            c.with_others.load(Relaxed)
        ) + &format!(
            "; {} granules with a second address, {} constants without one, {} granules in windows for texels of 12 bytes",
            c.second.load(Relaxed),
            c.no_second.load(Relaxed),
            c.earlier.load(Relaxed)
        )
            + &self.arena.get().map_or(String::new(), |b| {
                let cached = b.cached.as_ref().map_or(String::new(), |c| format!(", the last {} MiB with a copy on the card: {}", c.len() >> 20, c.line()));
                format!("; the frames' data: {} MiB of the card's and {} MiB of ordinary memory{cached}", b.on_card >> 20, (b.len - b.on_card) >> 20)
            })
            + "; "
            + &self.mapper.line()
    }
}

/// Allocates `bytes` of private ordinary memory at exact address `at`, trying `MEM_WRITE_WATCH`
/// first (unless disabled via `DARNER_WRITE_WATCH=0` / `SOLSTICE_WRITE_WATCH=0` or running under Wine)
/// so `Cached` can query dirty 4 KiB pages without scanning clean memory. Returns `(allocated, write_watch)`.
fn ordinary_at(at: usize, bytes: usize) -> (bool, bool) {
    const MEM_WRITE_WATCH: VIRTUAL_ALLOCATION_TYPE = VIRTUAL_ALLOCATION_TYPE(0x0020_0000);
    let disabled = ["DARNER_WRITE_WATCH", "SOLSTICE_WRITE_WATCH", "CLANCY_WRITE_WATCH"]
        .into_iter()
        .any(|k| std::env::var(k).is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")));
    let want_ww = !crate::panels::on_wine() && !disabled;
    // SAFETY: allocates private memory strictly at `at`; any other returned address is freed immediately.
    unsafe {
        if want_ww {
            let got = VirtualAlloc(Some(at as *const _), bytes, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE);
            if got as usize == at {
                return (true, true);
            }
            if !got.is_null() {
                let _ = VirtualFree(got, 0, MEM_RELEASE);
            }
        }
        let got = VirtualAlloc(Some(at as *const _), bytes, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
        if !got.is_null() && got as usize != at {
            let _ = VirtualFree(got, 0, MEM_RELEASE);
        }
        (got as usize == at, false)
    }
}

/// Minimum byte count to use AVX2 non-temporal streaming stores into write-combined card memory.
const STREAM_MIN: usize = 256;

/// Copies `len` bytes from `from` to write-combined card memory `to`, using AVX2 `_mm256_stream_si256`
/// for `len >= STREAM_MIN` to avoid polluting L3 / 3D V-Cache. Caller emits `_mm_sfence()` when `*streamed` is set.
///
/// # Safety
/// `from` is readable for `len` bytes, `to` is writable for `len` bytes, and they do not overlap.
#[inline]
unsafe fn copy_to_card(from: *const u8, to: *mut u8, len: usize, streamed: &mut bool) {
    if len >= STREAM_MIN && std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 checked above; caller guarantees valid non-overlapping buffers.
        unsafe { stream_avx2(from, to, len) };
        *streamed = true;
        return;
    }
    // SAFETY: caller's contract.
    unsafe { std::ptr::copy_nonoverlapping(from, to, len) };
}

/// # Safety
/// `from` and `to` are valid, non-overlapping buffers of `len` bytes, and AVX2 is supported.
#[target_feature(enable = "avx2")]
unsafe fn stream_avx2(from: *const u8, to: *mut u8, len: usize) {
    use std::arch::x86_64::{_mm256_loadu_si256, _mm256_stream_si256};
    let head = ((to as usize).wrapping_neg() & 31).min(len);
    // SAFETY: `head <= len`; `to.add(head)` is 32-byte aligned; all accesses stay within `0..len`.
    unsafe {
        if head != 0 {
            std::ptr::copy_nonoverlapping(from, to, head);
        }
        let mut at = head;
        let end64 = head + ((len - head) & !63);
        while at < end64 {
            let a = _mm256_loadu_si256(from.add(at).cast());
            let b = _mm256_loadu_si256(from.add(at + 32).cast());
            _mm256_stream_si256(to.add(at).cast(), a);
            _mm256_stream_si256(to.add(at + 32).cast(), b);
            at += 64;
        }
        let end32 = head + ((len - head) & !31);
        if at < end32 {
            let a = _mm256_loadu_si256(from.add(at).cast());
            _mm256_stream_si256(to.add(at).cast(), a);
            at += 32;
        }
        let tail = len - at;
        if tail != 0 {
            std::ptr::copy_nonoverlapping(from.add(at), to.add(at), tail);
        }
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::System::ProcessStatus::{K32GetPerformanceInfo, PERFORMANCE_INFORMATION};

    use super::*;
    use crate::render::testgpu::Gpu;

    /// Different bytes for every place: a command that takes a wrong one must not find the same.
    fn bytes_of(n: usize, len: u32) -> Vec<u8> {
        (0..len).map(|i| (i.wrapping_mul(31).wrapping_add(n as u32 * 0x9e37) >> 3) as u8 ^ n as u8).collect()
    }

    #[test]
    fn what_lies_high_has_a_short_address_with_the_same_bytes() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let gib = 1u64 << 30;
        assert_eq!(space.short(0x2ff3_0100, 256), Some(0x2ff3_0100), "what is low is its own");
        // Written first, then named; named first, then written; over a granule's end.
        let places = [(5 * gib + 0x100, 256u64), (9 * gib + 0x2_0400, 1024), (7 * gib + GRANULE - 512, 1024)];
        let all: Vec<Vec<u8>> = places.iter().enumerate().map(|(n, p)| bytes_of(n, p.1 as u32)).collect();
        // SAFETY: our own vectors, here and below.
        unsafe { space.write(places[0].0, all[0].as_ptr(), places[0].1) }.expect("written");
        let short: Vec<u64> = places.iter().map(|&(a, n)| space.short(a, n).expect("a short address")).collect();
        for (n, &(address, len)) in places.iter().enumerate().skip(1) {
            unsafe { space.write(address, all[n].as_ptr(), len) }.expect("written");
        }
        for (n, &(address, len)) in places.iter().enumerate() {
            assert!(short[n] + len <= SHORT && short[n] % GRANULE == address % GRANULE);
            let (window, at) = space.place(short[n]).expect("a window");
            assert!(gpu.read_buffer(window, at, len) == all[n], "place {n}: other bytes at its short address");
            assert_eq!(space.short(address, len), Some(short[n]), "it stays the same");
        }
        // Another in the same granule shares it, found without the lock.
        {
            let _held = space.lock();
            assert_eq!(space.short(places[0].0 + 256, 256), Some(short[0] + 256));
        }
        assert_eq!(space.counts.second.load(Relaxed), 4);
        // Memory that goes takes its second address along, and what comes there next is seen there again.
        space.hold(places[0].0, 256).expect("held");
        space.let_go(places[0].0, 256);
        (0..FRAMES + 1).for_each(|_| space.frame());
        assert_eq!(space.counts.second.load(Relaxed), 3);
        let again = bytes_of(9, 256);
        assert_eq!(space.part(places[0].0 / STEP).unwrap().second[(places[0].0 % STEP / GRANULE) as usize].load(Relaxed), 0);
        let named = space.short(places[0].0, 256).expect("a short address");
        unsafe { space.write(places[0].0, again.as_ptr(), 256) }.expect("written");
        let (window, at) = space.place(named).expect("a window");
        assert!(gpu.read_buffer(window, at, 256) == again);
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
        println!("{}", space.line());
    }

    #[test]
    fn what_the_processor_writes_the_card_reads_at_the_same_address_and_back() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let gib = 1u64 << 30;
        // Over a granule's end, the same places 4 GiB apart, over the seam of two windows, right behind it, and at the top.
        let places =
            [gib + 4, 5 * gib + 4, 9 * gib + 4, 5 * GRANULE - 8, 4 * gib + 12, 6 * gib - 32_768, 6 * gib + 16_384, 31 * gib, 2925 * gib + 8, SPAN - 70_000];
        let all: Vec<Vec<u8>> = (0..places.len()).map(|n| bytes_of(n, 70_000)).collect();
        for (&address, bytes) in places.iter().zip(&all) {
            // SAFETY: our own vector.
            unsafe { space.write(address, bytes.as_ptr(), bytes.len() as u64) }.expect("written");
        }
        // The place behind the seam was written last, through the other window, and lies inside the one over it.
        let mut over = all[5].clone();
        over[49_152..].copy_from_slice(&all[6][..70_000 - 49_152]);
        for (n, &address) in places.iter().enumerate() {
            let want = if n == 5 { &over } else { &all[n] };
            let (window, at) = space.place(address).expect("a window");
            assert!(gpu.read_buffer(window, at, 70_000) == *want, "place {n} at {address:#x}: the card read something else");
        }
        // The card writes, the processor reads its bytes in place.
        for (n, &address) in places.iter().enumerate().filter(|(n, _)| *n != 6) {
            let turned: Vec<u8> = all[n].iter().map(|b| !b).collect();
            let (window, at) = space.place(address).expect("a window");
            gpu.write_buffer(window, at, &turned);
            let p = space.pointer(address).expect("memory");
            // SAFETY: the first bytes, inside the granule.
            let first = unsafe { std::slice::from_raw_parts(p, 8) }.to_vec();
            assert_eq!(first, turned[..8], "at {address:#x}, read in place");
        }
        assert!(space.counts.over_seams.load(Relaxed) == 1 && space.back(SPAN - 4, 8).is_err() && !Space::holds(0, 4));
        assert!(space.place(60 * gib).is_none() && space.va(60 * gib) == 0);
        assert!(space.place_of_any(60 * gib + 8).is_some_and(|p| p.1 == 8) && !space.backed(60 * gib, 4) && space.place_of_any(SPAN).is_none());
        println!("{}", space.line());
    }

    #[test]
    fn memory_goes_with_the_last_buffer_and_serves_the_next() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let (a, b) = (3u64 << 30, 40u64 << 30);
        // Two buffers share a granule; the first one's end leaves it to the other.
        space.hold(a, 3 * GRANULE + 100).expect("held");
        space.hold(a + 3 * GRANULE + 256, 1000).expect("held");
        space.let_go(a, 3 * GRANULE + 100);
        for _ in 0..FRAMES {
            assert!(space.backed(a, 4), "lists in flight still read it");
            space.frame();
        }
        assert!(!space.backed(a, 4) && !space.backed(a + 2 * GRANULE, 4) && space.backed(a + 3 * GRANULE, 1256));
        // Held again before it left: it stays.
        space.let_go(a + 3 * GRANULE + 256, 1000);
        space.hold(a + 3 * GRANULE, 8).expect("held");
        (0..2 * FRAMES).for_each(|_| space.frame());
        assert!(space.backed(a + 3 * GRANULE, 8));
        // What was given back serves another address, and the first one gets other memory when it is used again.
        let all: Vec<Vec<u8>> = (0..2).map(|n| bytes_of(n + 40, 3 * GRANULE as u32)).collect();
        for (&address, bytes) in [b, a].iter().zip(&all) {
            // SAFETY: our own vector.
            unsafe { space.write(address, bytes.as_ptr(), bytes.len() as u64) }.expect("written");
        }
        for (&address, bytes) in [b, a].iter().zip(&all) {
            let (window, at) = space.place(address).expect("a window");
            assert!(gpu.read_buffer(window, at, bytes.len() as u64) == *bytes, "at {address:#x}");
        }
        assert_eq!((space.counts.heaps.load(Relaxed), space.counts.given_back.load(Relaxed)), (HEAP, 3 * GRANULE));
        println!("{}", space.line());
    }

    /// Times for people: what heaps of several sizes cost.
    #[test]
    #[ignore = "a measurement"]
    fn what_a_heap_costs() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let window = space.window(9).expect("a window").resource.clone();
        for mib in [1u64, 2, 4, 8, 16, 64] {
            let (bytes, count) = (mib << 20, (512 / mib).min(128));
            let began = std::time::Instant::now();
            let heaps: Vec<Heap> = (0..count).map(|_| space.heap_of(bytes, UPLOAD, D3D12_HEAP_FLAG_CREATE_NOT_ZEROED).expect("a heap")).collect();
            let made = began.elapsed();
            let mut b = space.lock();
            let first = b.heaps.len() as u32;
            b.heaps.extend(heaps.into_iter().map(Tiles::whole));
            let tiles = (bytes / GRANULE) as u32;
            let began = std::time::Instant::now();
            for n in 0..count as u32 {
                space.map(&mut b, vec![Run { window: 9, earlier: 0, to: 0, heap: first + n, from: 0, tiles: tiles.min(16) }]).expect("mapped");
                space.mapper.tell().expect("told");
            }
            let mapped = began.elapsed();
            crate::render::mapper::tests::before(&gpu.device, &gpu.queue);
            gpu.run(|_| {});
            let gone: Vec<Tiles> = b.heaps.split_off(first as usize);
            drop(b);
            let began = std::time::Instant::now();
            drop(gone);
            let each = |d: std::time::Duration| d.as_secs_f64() * 1e6 / count as f64;
            println!("{mib:3} MiB, {count:3} of them: made in {:6.0} us, mapped in {:5.0} us, gone in {:5.0} us each", each(made), each(mapped), each(began.elapsed()));
        }
        // Scattered tiles one by one, and all at once.
        {
            let heap = space.heap_of(HEAP, UPLOAD, D3D12_HEAP_FLAG_CREATE_NOT_ZEROED).expect("a heap");
            let rows: Vec<Row> = (0..32).map(|n| Row { to: 2 * n, from: 2 * n, tiles: 1 }).collect();
            let took = |rows: &[Row]| {
                let began = std::time::Instant::now();
                for _ in 0..100 {
                    space.mapper.map(&window, Some(&heap.heap), rows);
                    space.mapper.tell().expect("told");
                }
                began.elapsed().as_secs_f64() * 1e4
            };
            println!("a mapping's call with its signal {:.1} us, with 32 rows {:.1} us", took(&rows[..1]), took(&rows));
            space.mapper.settle();
        }
        drop(window);
        // Memory only the card sees, alone and with textures.
        for mib in [1u64, 2, 8, 64] {
            let count = (512 / mib).min(64);
            let desc = D3D12_HEAP_DESC {
                SizeInBytes: mib << 20,
                Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS | D3D12_HEAP_FLAG_CREATE_NOT_ZEROED,
                ..Default::default()
            };
            let began = std::time::Instant::now();
            let all: Vec<ID3D12Heap> = (0..count)
                .map(|_| {
                    let mut h = None;
                    // SAFETY: a plain creation.
                    unsafe { gpu.device.CreateHeap(&desc, &mut h) }.unwrap();
                    h.unwrap()
                })
                .collect();
            let made = began.elapsed();
            let began = std::time::Instant::now();
            drop(all);
            let each = |d: std::time::Duration| d.as_secs_f64() * 1e6 / count as f64;
            println!("{mib:3} MiB of the card's alone: made in {:6.0} us, gone in {:5.0} us each", each(made), each(began.elapsed()));
        }
        for (name, side, format, flags) in [("1024 depth", 1024u32, 53u32, 2u32), ("2048 colour", 2048, 10, 1), ("2048 for shaders", 2048, 10, 4), ("256 for shaders", 256, 28, 4)] {
            let textures = super::super::textures::Textures::new(&gpu.device).unwrap();
            let shape = [3, 0, 0, 0, side, 0, side, 1 | 1 << 16, format, 1, 0, 0, flags, 0u32];
            let began = std::time::Instant::now();
            (0..32).for_each(|n| drop(textures.of(0x1000 * (n + 1), &shape).expect("a texture")));
            println!("{name}: {:.0} us each; {}", began.elapsed().as_secs_f64() * 1e6 / 32.0, textures.line().chars().take(40).collect::<String>());
        }
    }

    #[test]
    fn heaps_with_nothing_in_them_go_back_and_nothing_leads_to_them() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let (_, spare_count) = prealloc_floor();
        // So many stay in any case: they are used by something, and let go at the end only.
        let spare = 60u64 << 30;
        space.hold(spare, spare_count as u64 * HEAP).expect("held");
        let there = || (space.counts.heaps.load(Relaxed) / HEAP - spare_count as u64, space.counts.heaps_gone.load(Relaxed));
        let frames = |n: u64| (0..n).for_each(|_| space.frame());
        let put = |address: u64, seed: usize, len: u32| {
            space.hold(address, len.into()).expect("held");
            let bytes = bytes_of(seed, len);
            // SAFETY: our own vector.
            unsafe { space.write(address, bytes.as_ptr(), len.into()) }.expect("written");
            bytes
        };
        let seen = |address: u64, len: u64| {
            let (window, at) = space.place(address).expect("a window");
            gpu.read_buffer(window, at, len)
        };
        // The first fills a heap. The second lies in two others, over a seam between two windows, and has a second address and one for texels
        // of twelve bytes.
        let (a, b, c) = (3u64 << 30, (40u64 << 30) - (1 << 20), 50u64 << 30);
        put(a, 1, HEAP as u32);
        let of_b = put(b, 2, (HEAP + 4 * GRANULE) as u32);
        let before = b / STEP * STEP + STEP;
        assert_eq!(before, 40 << 30);
        let short = space.short(b, 64).expect("a second address");
        assert!(seen(short, 64) == of_b[..64]);
        let (twelve, at, _) = (0..3).filter_map(|n| space.on_twelve(b + 4 * n, 24)).find(|(w, ..)| w.as_raw() != space.place(b).unwrap().0.as_raw()).expect("another window");
        assert_eq!(at % 12, 0);
        assert_eq!(there(), (3, 0));
        // Both go. After `FRAMES` (`a`/`b` expire) + `FRAMES` (Wave 31 deferred `Second::retiring` cooldown),
        // the third lies in the first heap and safely reuses the second address the second one had.
        space.let_go(a, HEAP);
        space.let_go(b, HEAP + 4 * GRANULE);
        frames(FRAMES);
        // Right after expiry, `short` is still cooling down in `Second::retiring` (never clobbered with 0-frame delay).
        assert!(!space.lock().second.as_ref().unwrap().retiring.is_empty(), "forgotten second slot must cool down before reuse");
        frames(FRAMES);
        let of_c = put(c, 3, 100);
        assert_eq!(space.short(c, 64), Some(short), "a second address is used again after cooldown");
        assert!(seen(short, 64) == of_c[..64]);
        assert!(seen(b + GRANULE, 64) == of_b[GRANULE as usize..][..64], "nobody reads there, but it is still to be seen");
        space.let_go(spare, spare_count as u64 * HEAP);
        frames(KEPT - FRAMES - 1);
        assert_eq!(there(), (3, 0));
        frames(FRAMES + 1);
        // (When the queue has come by: it is told of what was mapped when lists are submitted.)
        assert_eq!(there(), (3, 0));
        gpu.run(|_| {});
        space.mapper.settle();
        frames(1);
        assert_eq!(there(), (1, 2), "two of the fourteen empty ones went");
        for from in [b + GRANULE, before + GRANULE] {
            assert_eq!(seen(from, 64), vec![0; 64], "nothing is behind {from:#x}");
        }
        assert_eq!(gpu.read_buffer(twelve, at, 24), vec![0; 24]);
        assert!(seen(short, 64) == of_c[..64] && seen(c, 100) == of_c, "what leads elsewhere by now stays");
        // Used again, they have memory again, and a new heap has the number of one that went.
        let more = 2 + spare_count as u64;
        let of_b = put(b, 4, (more * HEAP) as u32);
        assert!(seen(b, 3 * HEAP / 2) == of_b[..(3 * HEAP / 2) as usize]);
        assert!(seen(before, 1 << 20) == of_b[1 << 20..2 << 20]);
        assert!(seen(b + (more - 1) * HEAP, 64) == of_b[((more - 1) * HEAP) as usize..][..64]);
        assert!(seen(short, 64) == of_c[..64]);
        assert_eq!((there(), space.lock().heaps.len()), ((3, 2), spare_count + 3));
        println!("{}", space.line());
        let said = gpu.complaints();
        assert!(said.is_empty(), "{said:?}");
    }

    #[test]
    fn heaps_are_made_ahead_and_let_go_by_another_thread() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        space.worker.store(true, Release);
        let c = &space.counts;
        let now = || [&c.ahead, &c.at_once, &c.heaps_gone].map(|n| n.load(Relaxed));
        // (The rounds of that thread, one by one.)
        let work = || while space.round(false).expect("a round") {};
        work();
        let (low_granules, spare) = prealloc_floor();
        let low = (low_granules as u64 * GRANULE).div_ceil(HEAP);
        assert_eq!(now(), [low, 0, 0]);
        // Whoever takes no more than is there makes nothing; what was taken is made up for. Who takes more makes the rest themselves.
        let a = 3u64 << 30;
        space.hold(a, low * HEAP).expect("held");
        assert_eq!(now(), [low, 0, 0]);
        work();
        assert_eq!(now(), [2 * low, 0, 0]);
        space.hold(a + (1 << 30), (low + 1) * HEAP).expect("held");
        assert_eq!(now(), [2 * low, 1, 0]);
        // Everything goes, in time; the frames only say so, and the thread does it.
        space.let_go(a, low * HEAP);
        space.let_go(a + (1 << 30), (low + 1) * HEAP);
        (0..FRAMES + KEPT).for_each(|_| space.frame());
        gpu.run(|_| {});
        std::thread::sleep(std::time::Duration::from_millis(50));
        space.frame();
        assert_eq!(now(), [2 * low, 1, 0]);
        work();
        assert_eq!(now(), [2 * low, 1, 2 * low + 1 - spare as u64]);
        assert_eq!(c.heaps.load(Relaxed), spare as u64 * HEAP);
        println!("{}", space.line());
        let said = gpu.complaints();
        assert!(said.is_empty(), "{said:?}");
    }

    #[test]
    fn prealloc_floor_scales_with_vram_pressure_and_env() {
        assert_eq!(floor_for(16 << 30, false, None), (LOW_LARGE, 28));
        assert_eq!(floor_for(12 << 30, false, None), (LOW_LARGE, 28));
        assert_eq!(floor_for(8 << 30, false, None), (LOW_SHORT, SPARE_SHORT));
        // Memory pressure always falls back to the conservative 32 MiB floor.
        assert_eq!(floor_for(16 << 30, true, None), (LOW_SHORT, SPARE_SHORT));
        assert_eq!(floor_for(16 << 30, true, Some("256")), (LOW_SHORT, SPARE_SHORT));
        // Env override scales both floor and spare heaps proportionally (clamped to 16..=512 MiB).
        assert_eq!(floor_for(8 << 30, false, Some("64")), ((64 << 20) / GRANULE as usize, 20));
        assert_eq!(floor_for(16 << 30, false, Some("32")), (LOW_SHORT, SPARE_SHORT));
        assert_eq!(floor_for(16 << 30, false, Some("9999")), ((512 << 20) / GRANULE as usize, 132));
        assert_eq!(floor_for(16 << 30, false, Some("1")), ((16 << 20) / GRANULE as usize, SPARE_SHORT));
    }

    #[test]
    fn the_arena_is_the_cards_memory_in_one_piece() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        // The engine's own: 216 pages of 128 KiB.
        let (address, len) = (0x2ff3_0000u64, 216u64 << 17);
        // (What is read back begins inside a tile.)
        let cpu = space.arena(address, len, 40 << 17, (100 << 17) + 5000).expect("the arena");
        println!("{}", space.line());
        let bytes = bytes_of(77, 5_000_000);
        // SAFETY: inside the arena's mapping.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), (cpu + 8_000_000) as *mut u8, bytes.len()) };
        let (window, at) = space.place(address + 8_000_000).expect("a window");
        assert!(gpu.read_buffer(window, at, bytes.len() as u64) == bytes, "the card read something else");
        assert!(space.in_arena(address) && space.in_arena(address + len - 1) && !space.in_arena(address + len) && !space.in_arena(address - 1));
        assert_eq!((space.title_address(cpu as u64 + 8_000_000), space.title_address(cpu as u64 + len)), (address + 8_000_000, cpu as u64 + len));
        let inside = address + 256;
        assert_eq!(space.known_bytes(inside, 64), Some((space.va(inside), space.short(inside, 64).expect("a short address"))));
        assert_eq!(space.known_bytes(inside + 4, 64), Some((space.va(inside + 4), 0)));
        let beyond = address + 8_000_000;
        assert_eq!(space.known_bytes(beyond, 64), Some((space.va(beyond), space.short(beyond, 64).expect("a low address"))));
        assert_eq!(space.known_bytes(SHORT + 4096, 64), None);
        assert_eq!(space.known_bytes(0, 64), None);
        assert_eq!((space.title_address(address), space.pointer(address + 70_000)), (address, Some((cpu + 70_000) as *mut u8)));
        assert!(space.arena(address, len, len, len).is_err() && space.arena(address + 4, 100, 100, 100).is_err());
        // Over the seam to what the processor reads too: the card sees that part when the engine says so.
        const BEFORE: usize = 3000;
        let seam = address + (100 << 17) - BEFORE as u64;
        let own = cpu + (seam - address) as usize;
        // SAFETY: inside the arena's mapping.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), own as *mut u8, 200_000) };
        let (window, at) = space.place(seam).expect("a window");
        let seen = gpu.read_buffer(window, at, 200_000);
        assert!(seen[..BEFORE] == bytes[..BEFORE] && seen[BEFORE..].iter().all(|b| *b == 0), "the card read something else before");
        // SAFETY: as above, and nobody writes there.
        assert!(unsafe { space.written_back(own, 200_000) } && !unsafe { space.written_back(cpu, 200_000) });
        assert!(gpu.read_buffer(window, at, 200_000) == bytes[..200_000], "the card read something else over the seam");
        // What is written for the engine there is seen at once.
        // SAFETY: memory of the test's.
        unsafe { space.write(seam + 50_000, bytes[7..].as_ptr(), 70_000) }.expect("written");
        assert!(gpu.read_buffer(window, at + 50_000, 70_000) == bytes[7..70_007], "the card read something else afterwards");
        // SAFETY: as above.
        assert!(unsafe { std::slice::from_raw_parts((own + 50_000) as *const u8, 70_000) } == &bytes[7..70_007], "the processor read something else");
        assert_eq!(space.arena.get().map(|b| b.on_card), Some(100 << 17), "the two heaps do not lie in a row");
        // All of it to be read, or nothing: one kind of memory.
        for read in [0, len] {
            let space = Space::new(&gpu.device).expect("the space");
            let cpu = space.arena(address, len, 1 << 17, read).expect("the arena");
            let last = cpu + len as usize - 4;
            // SAFETY: as above.
            assert_eq!(unsafe { (last as *mut u32).write(77); space.written_back(last, 4) }, read == 0);
            let (window, at) = space.place(address + len - 4).expect("a window");
            assert_eq!((gpu.read_buffer(window, at, 4), space.arena.get().map(|b| b.on_card)), (vec![77, 0, 0, 0], Some(read)));
        }
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    /// Where Windows puts the engine's block, it can lie over the beginning of a window: a PC did so at nearly every start, and there was no world.
    #[test]
    fn the_arena_may_lie_over_the_border_of_two_windows() {
        let Some(gpu) = Gpu::get() else { return };
        const PAGE: u64 = 128 << 10;
        const BORDER: u64 = 0x2b_0000_0000;
        let (address, len) = (BORDER - 20 * PAGE - GRANULE, 64 * PAGE);
        assert!(address / STEP + 1 == (address + len - 1) / STEP && BORDER % STEP == 0);
        let bytes = bytes_of(5, len as u32);
        let of = |at: u64, len: u64| &bytes[(at - address) as usize..][..len as usize];
        // The border among what the processor only writes, and among what it reads too.
        for read in [50 * PAGE, 10 * PAGE] {
            let space = Space::new(&gpu.device).expect("the space");
            let cpu = space.arena(address, len, 40 * PAGE, read).expect("the arena");
            // SAFETY: the arena's mapping, all of it; and then what the engine says it is done with.
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), cpu as *mut u8, bytes.len());
                assert!(space.written_back(cpu + read as usize, (len - read) as usize));
            }
            let seen = |at: u64, len: u64| {
                let (window, place) = space.place(at).expect("a window");
                assert!(space.room(at) >= len);
                gpu.read_buffer(window, place, len)
            };
            assert!(seen(address, len) == bytes, "all of it from the window it begins in");
            for at in [BORDER - 100, BORDER, BORDER + 70_004, address + len - 5000] {
                assert!(seen(at, 5000) == of(at, 5000), "{at:#x}");
                assert!(space.backed(at, 5000) && space.in_arena(at) && space.pointer(at) == Some((cpu + (at - address) as usize) as *mut u8));
            }
            assert!(space.place(BORDER - 4).unwrap().0.as_raw() != space.place(BORDER).unwrap().0.as_raw());
            // Constants there have their short address, on both sides.
            for at in [address + 256, BORDER - 256, BORDER, BORDER + 512] {
                let short = space.short(at, 256).expect("a second address");
                assert!(short < SHORT && seen(short, 256) == of(at, 256), "{at:#x}");
            }
            // Texels of twelve bytes over the border.
            let (window, at, _) = (0..3).filter_map(|n| space.on_twelve(BORDER - 24 + 4 * n, 48)).find(|(w, ..)| w.as_raw() != space.place(address).unwrap().0.as_raw()).expect("another window");
            let there = gpu.read_buffer(window, at, 48);
            assert!((0..3).any(|n| there == of(BORDER - 24 + 4 * n, 48)) && at % 12 == 0);
            assert!(space.arena(address, len, len, len).is_err());
        }
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    /// A buffer goes, another comes to its place and goes as well: lists in flight still read that one, however long ago the first one went.
    #[test]
    fn memory_that_was_left_twice_stays_as_long_as_after_the_second_time() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let a = 3u64 << 30;
        for between in 0..FRAMES {
            space.hold(a, 100).expect("held");
            space.let_go(a, 100);
            space.hold(a, 200).expect("held again");
            (0..between).for_each(|_| space.frame());
            space.let_go(a, 200);
            for n in 0..FRAMES {
                assert!(space.backed(a, 4), "gone {n} frames after it was left, {between} after it was left before");
                space.frame();
            }
            assert!(!space.backed(a, 4), "nobody has it any more");
        }
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    #[test]
    fn an_address_and_a_view_reach_the_same_bytes() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let gib = 1u64 << 30;
        // SAFETY: a descriptor heap of our own, one shader-visible and one the clear reads; the buffers live to the end.
        unsafe {
            let heap = |flags| -> ID3D12DescriptorHeap {
                gpu.device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 8, Flags: flags, NodeMask: 0 })
                    .expect("a heap")
            };
            let (seen, plain) = (heap(D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE), heap(D3D12_DESCRIPTOR_HEAP_FLAG_NONE));
            let size = gpu.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            for (n, address) in [3 * gib + 256, 7 * gib + 256, 8 * gib - 4096, 127 * gib].into_iter().enumerate() {
                space.back(address, 8192).expect("backed");
                let (window, at) = space.place(address).expect("a window");
                let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_UAV {
                            FirstElement: at / 4,
                            NumElements: 2048,
                            Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                            ..Default::default()
                        },
                    },
                };
                let mut handle = plain.GetCPUDescriptorHandleForHeapStart();
                handle.ptr += n * size as usize;
                let mut shown = seen.GetCPUDescriptorHandleForHeapStart();
                shown.ptr += n * size as usize;
                gpu.device.CreateUnorderedAccessView(window, None, Some(&desc), handle);
                gpu.device.CreateUnorderedAccessView(window, None, Some(&desc), shown);
                let mut card = seen.GetGPUDescriptorHandleForHeapStart();
                card.ptr += n as u64 * u64::from(size);
                let value = 0xabcd_0000 + n as u32;
                gpu.run(|l| {
                    l.SetDescriptorHeaps(&[Some(seen.clone())]);
                    l.ClearUnorderedAccessViewUint(card, handle, window, &[value; 4], &[]);
                });
                let p = space.pointer(address).expect("memory").cast::<u32>();
                assert_eq!((p.read_volatile(), p.add(512).read_volatile()), (value, value), "a view at {address:#x}");
                gpu.run(|l| l.WriteBufferImmediate(1, &D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: space.va(address), Value: !value }, None));
                assert_eq!(p.read_volatile(), !value, "a write by address at {address:#x}");
            }
        }
    }

    /// Whatever comes first: the view, the memory, or other memory.
    #[test]
    fn texels_of_twelve_bytes_begin_on_any_four() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let gib = 1u64 << 30;
        // In the middle of a step, in its first granule, over a seam, high up: their windows begin on different remainders of 12.
        let all = [5 * gib + 0x1_2340, 6 * gib + 0x100, 8 * gib - GRANULE - 0x200, 3000 * gib + 0x77_7000];
        let len = 3 * GRANULE;
        let same = |n: usize, address: u64, bytes: &[u8]| {
            for more in [0, 4, 8] {
                let (buffer, at, room) = space.on_twelve(address + more, len - more).expect("a place");
                assert!(at % 12 == 0 && room >= len - more);
                let read = gpu.read_buffer(buffer, at, len - more);
                assert!(read == bytes[more as usize..], "buffer {n}, {more} bytes further on");
            }
        };
        for (n, &address) in all.iter().enumerate() {
            if n % 2 == 0 {
                // Looked at before it has memory: nothing, as a view of nothing shows.
                same(n, address, &vec![0; len as usize]);
            }
            space.hold(address, len).expect("held");
            let bytes = bytes_of(n + 70, len as u32);
            // SAFETY: our own vector.
            unsafe { space.write(address, bytes.as_ptr(), len) }.expect("written");
            same(n, address, &bytes);
        }
        // All of it goes, others take the tiles in another order, and the first come again.
        all.iter().for_each(|&a| space.let_go(a, len));
        (0..=FRAMES).for_each(|_| space.frame());
        space.hold(50 * gib, 5 * GRANULE).expect("held");
        for (n, &address) in all.iter().enumerate().rev() {
            assert!(!space.backed(address, 4));
            space.hold(address, len).expect("held");
            let bytes = bytes_of(n + 90, len as u32);
            // SAFETY: as above.
            unsafe { space.write(address, bytes.as_ptr(), len) }.expect("written");
            same(n, address, &bytes);
        }
        assert!(space.on_twelve(5 * gib + 2, 100).is_none() && space.on_twelve(SPAN, 12).is_none());
        assert_eq!(gpu.complaints(), Vec::<String>::new());
        println!("{}", space.line());
    }

    #[test]
    fn mapping_costs_little_and_writing_is_fast() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let t = std::time::Instant::now();
        space.back(1 << 30, 256 << 20).expect("backed");
        let backed = t.elapsed();
        let from = vec![7u8; 64 << 20];
        let t = std::time::Instant::now();
        // SAFETY: our own vector.
        unsafe { space.write((1 << 30) + 4096, from.as_ptr(), from.len() as u64) }.expect("written");
        let s = t.elapsed();
        println!("256 MiB backed in {backed:?}; 64 MiB written in {s:?} ({:.1} GB/s)", from.len() as f64 / s.as_secs_f64() / 1e9);
    }

    /// Ordinary memory behind a window, between two pieces of the card's: both sides see each other's bytes, and the processor reads it at its
    /// own speed.
    #[test]
    fn ordinary_memory_lies_behind_a_window_too() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let size = 32u64 << 20;
        let own = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        };
        let heaps = [space.heap(size).expect("card"), space.heap_of(size, own, D3D12_HEAP_FLAG_NONE).expect("ordinary"), space.heap(size).expect("card")];
        let cpus = heaps.each_ref().map(|h| h.cpu);
        println!("the processor's addresses: {:x?}", cpus);
        let at = 5 * STEP;
        let mut b = space.lock();
        let tiles = (size / GRANULE) as u32;
        let first = b.heaps.len() as u32;
        b.heaps.extend(heaps.into_iter().map(Tiles::whole));
        let runs: Vec<Run> = (0..3).map(|n| Run { window: at / STEP, earlier: 0, to: n * tiles, heap: first + n, from: 0, tiles }).collect();
        space.map(&mut b, runs).expect("mapped");
        drop(b);
        let window = space.window(at / STEP).expect("a window").resource.clone();
        // What the processor writes at the seams the card reads through the window, and back.
        for n in 0..3u64 {
            let bytes = bytes_of(n as usize + 3, 4096);
            let to = (cpus[n as usize] + size as usize - 4096) as *mut u8;
            // SAFETY: the end of a mapped heap.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), to, 4096) };
            assert!(gpu.read_buffer(&window, (n + 1) * size - 4096, 4096) == bytes, "piece {n}");
            let turned: Vec<u8> = bytes.iter().map(|b| !b).collect();
            gpu.write_buffer(&window, (n + 1) * size - 4096, &turned);
            // SAFETY: as above.
            assert!(unsafe { std::slice::from_raw_parts(to, 4096) } == turned, "piece {n} back");
        }
        assert_eq!(gpu.complaints(), Vec::<String>::new());
        for (n, name) in ["the card's memory", "ordinary memory"].into_iter().enumerate() {
            let began = std::time::Instant::now();
            let mut sum = 0u64;
            for i in 0..4096usize {
                // SAFETY: inside the heap.
                sum += u64::from(unsafe { ((cpus[n] + i * 64) as *const u32).read_volatile() });
            }
            let read = began.elapsed().as_nanos() / 4096;
            let mut to = vec![0u8; 1 << 18];
            let began = std::time::Instant::now();
            // SAFETY: as above.
            unsafe { std::ptr::copy_nonoverlapping(cpus[n] as *const u8, to.as_mut_ptr(), to.len()) };
            println!("{name}: {read} ns a read, 256 KiB copied out of it in {} us ({})", began.elapsed().as_micros(), sum & 1);
        }
    }

    #[test]
    fn the_titles_own_memory_is_seen_from_both_sides() {
        let Some(gpu) = Gpu::get() else { return };
        // A piece as the title's heaps are made of, and memory from somewhere else: a reservation with two committed runs in it.
        pieces::open_with(&gpu.device).expect("a device that opens memory");
        let piece = pieces::new(20 << 20, 0).expect("a piece") as u64;
        let runs = 0x11_0000_0000u64;
        // SAFETY: memory of our own at a low address, as the title's is.
        unsafe {
            assert!(!VirtualAlloc(Some(runs as *const _), 64 << 20, MEM_RESERVE, PAGE_READWRITE).is_null(), "the test's addresses are taken");
            for (from, len) in [(0u64, 20usize << 20), (24 << 20, 1 << 20)] {
                assert!(!VirtualAlloc(Some((runs + from) as *const _), len, MEM_COMMIT, PAGE_READWRITE | PAGE_WRITECOMBINE).is_null());
            }
        }
        for (n, at) in [piece, runs].into_iter().enumerate() {
            let space = Space::new(&gpu.device).expect("the space");
            let a = at + (3 << 20) + 100;
            let show = |address, len| space.show(address, len, Wants::Always("a test"));
            assert!(!space.is_shown(a) && show(a, 200_000).expect("shown") && space.backed(a, 200_000) && show(a + 8, 100).expect("shown"));
            // (A piece is opened as a whole, and of the other no more than the granules the bytes lie in. Shown are those, and no others.)
            let (more, end) = (space.is_shown(at + (4 << 20)), if n == 0 { 20 << 20 } else { (3 << 20) + 4 * GRANULE });
            assert_eq!((more, space.room(a), space.counts.by_address.load(Relaxed)), (false, at + end - a, n as u64));
            let bytes = bytes_of(n + 9, 200_000);
            // SAFETY: inside the committed run.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), a as *mut u8, bytes.len()) };
            let (buffer, place) = space.place(a).expect("a buffer");
            assert!(gpu.read_buffer(buffer, place, 200_000) == bytes, "the card read something else");
            let turned: Vec<u8> = bytes.iter().map(|b| !b).collect();
            gpu.write_buffer(buffer, place, &turned);
            // SAFETY: as above.
            assert!(unsafe { std::slice::from_raw_parts(a as *const u8, 200_000) } == turned, "the processor read something else");
            assert_eq!((space.pointer(a), space.va(a + 4) - space.va(a)), (Some(a as *mut u8), 4));
            for more in [0, 4, 8] {
                let far = a + 2 * GRANULE + more;
                let (buffer, place, room) = space.on_twelve(far, 4000).expect("a place for three floats");
                assert_eq!((place % 12, room), (0, space.room(far)));
                let from = (far - a) as usize;
                assert!(gpu.read_buffer(buffer, place, 4000) == turned[from..][..4000], "{more} bytes further on it is something else");
            }
            // Bytes over the end of what is shown: more is opened, if there is more. Behind the memory: nothing.
            let over = at + (3 << 20) + 4 * GRANULE - 1000;
            assert!(show(over, 5000).expect("shown") && space.backed(over, 5000) && space.backed(a, 200_000));
            assert!(show(at + (20 << 20) - 8, 100).is_err());
            assert_eq!(space.counts.shows.load(Relaxed), 1 + n as u64);
            // What has memory of the card keeps it.
            let card = 70u64 << 30;
            space.hold(card, 100).expect("held");
            assert_eq!(show(card, 100), Ok(false));
            assert_eq!(gpu.complaints(), Vec::<String>::new());
            println!("{}", space.line());
        }
        let space = Space::new(&gpu.device).expect("the space");
        let show = |address, len| space.show(address, len, Wants::Always("a test"));
        assert!(show(runs + (20 << 20) - 8, 100).is_err() && show(runs + (30 << 20), 4).is_err());
        assert!(show(runs + (24 << 20) + 64, 4096).expect("shown"));
        // A buffer with memory of the card in a piece, before the piece is opened: that comes to its place when the buffer has gone.
        let held = piece + 5 * GRANULE;
        space.hold(held, 100).expect("held");
        assert!(show(piece, 100).expect("shown") && !space.is_shown(held) && show(held, 8) == Ok(false));
        space.let_go(held, 100);
        (0..FRAMES + 1).for_each(|_| space.frame());
        assert!(!space.is_shown(held) && show(held, 8) == Ok(true) && space.is_shown(held));
        assert_eq!(space.counts.shows.load(Relaxed), 2, "a piece is opened once");
        drop(space);
        // SAFETY: our own allocation, no longer used.
        unsafe { VirtualFree(runs as *mut _, 0, MEM_RELEASE) }.expect("freed");
    }

    /// The engine writes a buffer's views before it says that it made it, so the title's memory can be shown where a buffer of the card's alone is
    /// about to lie. (It was shown for good, and 16 MiB around it: then the engine's largest buffers lay behind the bus, one after the other.)
    #[test]
    fn a_buffer_gets_the_cards_memory_where_nobody_needs_the_titles() {
        let Some(gpu) = Gpu::get() else { return };
        pieces::open_with(&gpu.device).expect("a device that opens memory");
        let piece = pieces::new(16 << 20, 0).expect("a piece") as u64;
        let space = Space::new(&gpu.device).expect("the space");
        let at = |granule: u64| piece + granule * GRANULE;
        // The title's processor writes a granule.
        let fill = |granule: u64, seed: usize| {
            let bytes = bytes_of(seed, GRANULE as u32);
            // SAFETY: inside the piece.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), at(granule) as *mut u8, bytes.len()) };
            bytes
        };
        let card_reads = |address: u64, len: u64| {
            let (buffer, place) = space.place(address).expect("a place");
            gpu.read_buffer(buffer, place, len)
        };
        // A view of bytes nobody has said anything about: their granules are the title's memory, no others, and nobody insists.
        let (first, second) = (fill(2, 5), fill(3, 6));
        assert_eq!(space.show(at(2) + 100, GRANULE, Wants::Perhaps), Ok(true));
        assert_eq!([1, 2, 3, 4].map(|g| (space.is_shown(at(g)), space.may_go(at(g)))), [(false, false), (true, true), (true, true), (false, false)]);
        let (before, va) = (space.place(at(2)).map(|(buffer, place)| (buffer.clone(), place)).expect("a place"), space.va(at(2) + 100));
        // The buffer is announced. It has the card's memory now, somewhere else, with all that lay in those granules.
        assert_eq!(space.hold(at(2) + 100, 2 * GRANULE), Ok(true));
        assert!((2..=4).all(|g| !space.is_shown(at(g)) && !space.may_go(at(g))) && space.backed(at(2) + 100, 2 * GRANULE));
        assert_ne!(space.va(at(2) + 100), va);
        assert!(card_reads(at(2), GRANULE) == first && card_reads(at(3), GRANULE) == second);
        // (A list on its way reads on where it was told to.)
        assert!(gpu.read_buffer(&before.0, before.1, GRANULE) == first);
        assert_eq!((space.hold(at(3) + 8, 16), space.show(at(3), 8, Wants::Always("a test"))), (Ok(false), Ok(false)), "from now on it stays there");

        // Where a buffer lies that both use, one of the card's that reaches into the same 64 KiB is the title's memory too, and all of it.
        assert_eq!(space.show(at(9) + 40, 64, Wants::Buffer), Ok(true));
        assert_eq!((space.may_go(at(9)), space.hold(at(8) + 8, 2 * GRANULE)), (false, Ok(false)));
        assert!((8..=10).all(|g| space.is_shown(at(g))) && space.backed(at(8) + 8, 2 * GRANULE));
        let bytes = fill(10, 7);
        assert!(card_reads(at(8) + 8, 2 * GRANULE)[2 * GRANULE as usize - 8..] == bytes[..8], "both see it at once");
        // The one both use goes. The other has no other memory for that, nor has one that comes beside it; the next that comes alone has the card's.
        space.no_longer(at(9) + 40, 64);
        assert_eq!((space.may_go(at(9)), space.hold(at(9) + 4096, 64), space.is_shown(at(9))), (true, Ok(false), true));
        space.let_go(at(8) + 8, 2 * GRANULE);
        space.let_go(at(9) + 4096, 64);
        assert_eq!(space.hold(at(9) + 4096, 64), Ok(true));
        assert_eq!([8, 9, 10].map(|g| space.is_shown(at(g))), [true, false, true]);
        // A copy goes as far as one kind of memory does.
        assert_eq!([(7, 10), (8, 0), (9, 0), (10, 5)].map(|(g, off)| space.run(at(g) + off, 3 * GRANULE)), [GRANULE - 10, GRANULE, GRANULE, GRANULE - 5]);
        assert_eq!(space.run(at(8) + 5, 8), 8);

        // Two that both use in one granule: until the second has gone too. And what is for good is for good.
        (0..2).for_each(|n| assert_eq!(space.show(at(20) + n * 256, 64, Wants::Buffer), Ok(true)));
        space.no_longer(at(20), 64);
        assert!(!space.may_go(at(20)));
        space.no_longer(at(20) + 256, 64);
        assert!(space.may_go(at(20)));
        // (What an address alone names stays beside others ...)
        assert_eq!(space.show(at(20), 8, Wants::Always("a test")), Ok(true));
        space.no_longer(at(20), 8);
        assert_eq!((space.may_go(at(20)), space.hold(at(20) + 64, 8), space.is_shown(at(20))), (true, Ok(false), true));
        // (... but not under a buffer of the card's that lies over all of it, in every granule.)
        let named = fill(31, 9);
        assert_eq!(space.show(at(30) + 512, 3 * GRANULE, Wants::Always("a test")), Ok(true));
        assert_eq!(space.show(at(30) + 256, 64, Wants::Always("a test")), Ok(true));
        assert_eq!(space.hold(at(30) + 256, 3 * GRANULE + 256), Ok(true));
        assert!((30..=33).all(|g| !space.is_shown(at(g))) && card_reads(at(31), GRANULE) == named);
        assert_eq!(space.show(at(30) + 512, 8, Wants::Always("a test")), Ok(false));
        assert_eq!((space.show(at(40), 2 * GRANULE, Wants::Always("a test")), space.hold(at(40), GRANULE + 8)), (Ok(true), Ok(false)), "more was named");
        let c = &space.counts;
        assert_eq!([&c.instead, &c.with_others, &c.shows].map(|n| n.load(Relaxed)), [3 + 4, 3 + 1, 1], "{}", space.line());
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    /// Others are at work in the title's memory while it is opened for the card. (By its address it would lose some of what they write to the
    /// first bytes of its pages just then: a hundred and more of these counts for each block.)
    #[test]
    fn nothing_written_meanwhile_is_lost() {
        use std::sync::atomic::Ordering::AcqRel;
        let Some(gpu) = Gpu::get() else { return };
        const BYTES: usize = 16 << 20;
        const PAGES: usize = BYTES / 4096;
        let space = Space::new(&gpu.device).expect("the space");
        pieces::open_with(&gpu.device).expect("a device that opens memory");
        for block in 0..6 {
            let at = pieces::new(BYTES, 0).expect("a piece");
            // SAFETY: the first word of each page of the piece, which only counts here.
            let counter = |n: usize| unsafe { &*((at + n % PAGES * 4096) as *const AtomicU64) };
            let stop = AtomicBool::new(false);
            let counted: u64 = std::thread::scope(|s| {
                let threads: Vec<_> = (0..12)
                    .map(|n| {
                        let (stop, counter) = (&stop, &counter);
                        s.spawn(move || {
                            let mut mine = 0;
                            while !stop.load(Relaxed) {
                                (mine..mine + 64).for_each(|m| _ = counter(n * 337 + m).fetch_add(1, AcqRel));
                                mine += 64;
                            }
                            mine as u64
                        })
                    })
                    .collect();
                std::thread::sleep(std::time::Duration::from_millis(3));
                assert_eq!(space.show(at as u64 + 100, 8, Wants::Always("a test")), Ok(true));
                std::thread::sleep(std::time::Duration::from_millis(3));
                stop.store(true, Relaxed);
                threads.into_iter().map(|t| t.join().unwrap()).sum()
            });
            let arrived: u64 = (0..PAGES).map(|n| counter(n).load(Relaxed)).sum();
            assert_eq!(counted, arrived, "block {block}: {} of {counted} counts are lost", counted - arrived);
        }
        assert_eq!(space.counts.by_address.load(Relaxed), 0);
    }

    /// What the card was shown goes with the program. (Windows keeps a section for good when a heap was opened by its handle, whatever is closed: the
    /// PC then had less memory after each start of the game, until its own next one.)
    #[test]
    fn nothing_stays_behind_when_the_program_ends() {
        const ENDS: &str = "HUSTLER_TEST_ENDS";
        const BYTES: usize = 128 << 20;
        let Some(gpu) = Gpu::get() else { return };
        if std::env::var_os(ENDS).is_some() {
            pieces::open_with(&gpu.device).expect("a device that opens memory");
            let space = Space::new(&gpu.device).expect("the space");
            let at = pieces::new(BYTES, 0).expect("a piece") as u64;
            assert_eq!((space.show(at, 100, Wants::Always("a test")), space.room(at)), (Ok(true), BYTES as u64));
            // As the game does, with everything open.
            std::process::exit(7);
        }
        // How much memory Windows has promised to everybody.
        let promised = || {
            let mut all = PERFORMANCE_INFORMATION { cb: size_of::<PERFORMANCE_INFORMATION>() as u32, ..Default::default() };
            // SAFETY: a plain query into our own structure.
            unsafe { K32GetPerformanceInfo(&mut all, all.cb) }.expect("Windows' figures");
            all.CommitTotal * all.PageSize
        };
        let before = promised();
        let of_this = ["--exact", "render::space::tests::nothing_stays_behind_when_the_program_ends", "--test-threads=1"];
        let ended = std::process::Command::new(std::env::current_exe().unwrap()).args(of_this).env(ENDS, "1").output().unwrap();
        assert_eq!(ended.status.code(), Some(7), "{}", String::from_utf8_lossy(&ended.stdout));
        // (Others come and go meanwhile, but nobody with so much; and Windows takes a moment.)
        let left = || promised().saturating_sub(before) >> 20;
        let gone = (0..30).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(100));
            left() < BYTES >> 21
        });
        assert!(gone, "{} MiB of {} stayed behind", left(), BYTES >> 20);
    }

    #[test]
    fn nearest_shown_reports_exact_signed_offsets_below_and_above() {
        assert_eq!(nearest_shown(0x8_4b39_2000, &[]), None);
        let blocks = [
            (0x8_0000_0000, 0x1_0000_0000, 0x1_4940_0000),
            (0x8_4940_0000, 0x2_0000_0000, 0x2_0100_0000),
            (0x8_5000_0000, 0x3_0000_0000, 0x3_0100_0000),
        ];
        let between = nearest_shown(0x8_4b39_2000, &blocks).expect("nearest");
        assert!(
            between.contains("+0xf92000 (+16326656 B) past shown block gpu 0x849400000..0x84a400000 (title 0x200000000..0x201000000)"),
            "{between}"
        );
        assert!(
            between.contains("-0x4c6e000 (-80142336 B) before shown block gpu 0x850000000..0x851000000 (title 0x300000000..0x301000000)"),
            "{between}"
        );
        let below_all = nearest_shown(0x7_ffff_f000, &blocks).expect("below");
        assert!(below_all.contains("-0x1000 (-4096 B) before shown block gpu 0x800000000..0x849400000"), "{below_all}");
        assert!(!below_all.contains("past shown block"), "{below_all}");
        let above_all = nearest_shown(0x8_5200_0000, &blocks).expect("above");
        assert!(above_all.contains("+0x1000000 (+16777216 B) past shown block gpu 0x850000000..0x851000000"), "{above_all}");
        assert!(!above_all.contains("before shown block"), "{above_all}");
    }

    #[test]
    fn avx2_space_write_and_fused_buffer_place_preserve_exact_bytes_across_alignments() {
        // Pure-CPU alignment matrix covering arbitrary src/dst offsets, sub-256B scalar, >=256B AVX2 head+64B+32B+tail.
        let mut src = vec![0u8; 4096];
        for (i, b) in src.iter_mut().enumerate() {
            *b = ((i.wrapping_mul(131) ^ (i >> 3)) & 0xff) as u8;
        }
        let mut dst = vec![0xa5u8; 4096];
        for (src_off, dst_off, len) in [(0, 0, 256), (3, 1, 257), (7, 19, 300), (1, 31, 511), (13, 5, 1025), (2, 17, 64), (5, 0, 288)] {
            dst.fill(0xa5);
            let mut streamed = false;
            // SAFETY: non-overlapping slices within bounds.
            unsafe {
                copy_to_card(src.as_ptr().add(src_off), dst.as_mut_ptr().add(dst_off), len, &mut streamed);
                if streamed {
                    std::arch::x86_64::_mm_sfence();
                }
            }
            assert_eq!(streamed, len >= STREAM_MIN && std::arch::is_x86_feature_detected!("avx2"));
            assert!(dst[..dst_off].iter().all(|&b| b == 0xa5), "guard prefix corrupted for ({src_off},{dst_off},{len})");
            assert_eq!(&dst[dst_off..dst_off + len], &src[src_off..src_off + len], "payload mismatch for ({src_off},{dst_off},{len})");
            assert!(dst[dst_off + len..].iter().all(|&b| b == 0xa5), "guard suffix corrupted for ({src_off},{dst_off},{len})");
        }

        // Live GPU Space::write (single-granule fast path + multi-granule seam) & fused buffer_place / backed_place!
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let addr = (9u64 << 30) + 65536 - 517; // crosses a 64 KiB granule boundary with odd alignment
        let mut payload = vec![0u8; 2048 + 37];
        for (i, b) in payload.iter_mut().enumerate() {
            *b = ((i.wrapping_mul(73) + 19) & 0xff) as u8;
        }
        // Unbacked before write -> backed_place returns None.
        assert!(space.backed_place(addr, 20).is_none());
        // Multi-granule write (backs + streams across boundary).
        // SAFETY: valid slice.
        unsafe { space.write(addr, payload.as_ptr(), payload.len() as u64) }.expect("multi-granule write");
        let stamp1 = space.stamp(addr, payload.len() as u64).expect("stamp after write");
        let mut readback = vec![0u8; payload.len()];
        // SAFETY: valid slice.
        assert!(unsafe { space.read(addr, readback.as_mut_ptr(), readback.len() as u64) });
        assert_eq!(readback, payload, "multi-granule AVX2 write readback mismatch");

        // Single-granule fast path (>256B unaligned inside second granule) + stamp bump.
        let single_addr = (9u64 << 30) + 65536 + 13;
        let single_payload: Vec<u8> = (0..613).map(|i| ((i * 29 + 7) & 0xff) as u8).collect();
        // SAFETY: valid slice.
        unsafe { space.write(single_addr, single_payload.as_ptr(), single_payload.len() as u64) }.expect("single-granule write");
        let stamp2 = space.stamp(addr, payload.len() as u64).expect("stamp after second write");
        assert!(stamp2 > stamp1, "single-granule fast path must increment written stamp");
        let mut single_rb = vec![0u8; single_payload.len()];
        // SAFETY: valid slice.
        assert!(unsafe { space.read(single_addr, single_rb.as_mut_ptr(), single_rb.len() as u64) });
        assert_eq!(single_rb, single_payload);

        // Fused buffer_place & backed_place match place / room / va / backed identically!
        let (res, off, room, va, backed) = space.buffer_place(single_addr, 20).expect("buffer_place");
        let (p_res, p_off) = space.place(single_addr).expect("place");
        assert_eq!((res.as_raw(), off, room, va, backed), (p_res.as_raw(), p_off, space.room(single_addr), space.va(single_addr), true));
        let (bp_res, bp_off) = space.backed_place(single_addr, 20).expect("backed_place");
        assert_eq!((bp_res.as_raw(), bp_off), (p_res.as_raw(), p_off));
        assert!(space.backed_place(addr, payload.len() as u64).is_some());
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    #[test]
    fn short_ranges_join_and_split_without_moving_live_addresses() {
        let mut s = Second::new(0, 5, 0);
        assert_eq!(s.name(9, 1), Some(0));
        assert_eq!(s.name(20, 1), Some(1));
        assert_eq!(s.name(30, 1), Some(2));
        assert_eq!(s.name(40, 2), Some(3));
        assert_eq!(s.take(1), None);
        assert_eq!(s.forget(30, 0, 0).0, 1);
        assert_eq!(s.forget(20, 0, 0).0, 1);
        // Deferred until FRAMES pass: slots are NOT immediately reusable on frame 0.
        assert_eq!(s.take(1), None);
        assert_eq!(s.reclaim(FRAMES, 0), 2);
        assert_eq!(s.take(3), None);
        assert_eq!(s.take(2), Some(1));
        assert_eq!(s.forget(41, FRAMES, 0).0, 2);
        assert_eq!(s.reclaim(2 * FRAMES, 0), 2);
        assert_eq!(s.take(1), Some(3));
        assert_eq!(s.take(1), Some(4));
        assert_eq!(s.take(1), None);
        assert_eq!(s.of[&(9, 1)], 0);
    }

    #[test]
    fn short_ranges_fit_kept_copies_after_the_tail_runs_out() {
        let mut s = Second::new(0, 74, 8);
        assert_eq!(s.for_ours(1), Some(0));
        for g in 0..65 {
            assert!(s.name(g, 1).is_some());
        }
        assert_eq!(s.name(65, 1), None, "shared pool exhausted");
        // Even with shared exhausted, `for_ours` still succeeds from reserved `aside`!
        assert_eq!(s.for_ours(8), Some(66));
        assert_eq!(s.for_ours(1), None);
        s.not_for_ours(66, 8);
        assert_eq!((s.free.all(), s.aside.all()), (vec![], vec![(66, 8)]));
        for g in (0..65).step_by(2) {
            assert_eq!(s.forget(g, 0, 0).0, 1);
        }
        s.reclaim(FRAMES, 0);
        assert_eq!(s.free.take(2), None);
        for g in (1..65).step_by(2) {
            assert_eq!(s.forget(g, FRAMES, 0).0, 1);
        }
        s.reclaim(2 * FRAMES, 0);
        assert_eq!(s.for_ours(64), Some(1));
        assert!(s.at.is_empty() && s.of.is_empty());
    }

    #[test]
    fn short_ranges_wait_for_the_last_release() {
        let mut b = Backing::default();
        b.held.insert(7, 2);
        b.release(7, 0);
        assert_eq!(b.expired(FRAMES, false), None);
        b.release(7, 10);
        b.held.insert(7, 1);
        b.release(7, 14);
        assert_eq!(b.expired(10 + FRAMES, false), None);
        assert_eq!(b.expired(14 + FRAMES - 1, false), None);
        assert_eq!(b.expired(14 + FRAMES, false), Some((14, 7)));
        assert_eq!(b.expired(100, false), None);

        b.held.insert(8, 1);
        b.release(8, 101);
        b.held.insert(8, 1);
        assert_eq!(b.expired(101 + FRAMES, false), None);
        b.release(8, 110);
        b.held.insert(8, 1);
        b.release(8, 110);
        assert_eq!(b.expired(110 + FRAMES, false), Some((110, 8)));
        assert_eq!(b.expired(110 + FRAMES, false), None);
        assert!(b.leaving.is_empty() && b.left.is_empty());
    }

    #[test]
    fn short_ranges_recover_all_space_after_repeated_passes() {
        let mut s = Second::new(0, 16, 0);
        for round in 0..256u64 {
            let now = round * 3 * FRAMES;
            assert_eq!(s.name(10, 4), Some(0));
            assert_eq!(s.name(12, 1), Some(4));
            assert_eq!(s.name(20, 8), Some(5));
            assert_eq!(s.forget(12, now, 0).0, 5);
            assert_eq!(s.forget(12, now, 0).0, 0);
            assert!(!s.at.contains_key(&10));
            assert_eq!(s.take(6), None);
            assert_eq!(s.forget(22, now, 0).0, 8);
            s.reclaim(now + FRAMES, 0);
            assert!(s.at.is_empty() && s.of.is_empty());
            assert_eq!(s.name(50, 16), Some(0));
            assert_eq!(s.take(1), None);
            assert_eq!(s.forget(50, now + FRAMES, 0).0, 16);
            s.reclaim(now + 2 * FRAMES, 0);
        }
    }

    #[test]
    fn short_ranges_reject_oversized_requests_without_losing_room() {
        let mut s = Second::new(0, 16, 0);
        assert_eq!(s.for_ours(1), Some(0));
        assert_eq!(s.take(u32::MAX), None);
        assert_eq!(s.for_ours(u64::MAX), None);
        assert_eq!(s.take(0), None);
        assert_eq!(s.take(15), Some(1));
    }

    #[test]
    fn wave16_multi_tile_buffer_uses_single_heap_for_one_mapping_call() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("space");
        // Fill heap 0 (64 tiles) + 1 tile of heap 1, then release 2 scattered single-tile holes in heap 0.
        let base = 40u64 << 30;
        let mut addrs = Vec::new();
        for i in 0..65u64 {
            let a = base + i * GRANULE;
            space.hold(a, GRANULE).expect("hold single");
            addrs.push(a);
        }
        space.let_go(addrs[1], GRANULE);
        space.let_go(addrs[5], GRANULE);
        for _ in 0..=FRAMES {
            space.frame();
        }
        // Now heap 0 has 2 fragmented free tiles, while heap 1 has 63 free tiles.
        // Holding an 8-tile (512 KiB) buffer MUST draw all 8 tiles from ONE single heap (heap 1) -> 1 mapping run!
        let before_mappings = space.counts.mappings.load(Relaxed);
        let multi = base + 200 * GRANULE;
        space.hold(multi, 8 * GRANULE).expect("hold 8 tiles");
        let added_mappings = space.counts.mappings.load(Relaxed) - before_mappings;
        assert_eq!(added_mappings, 1, "8-tile buffer must coalesce into 1 heap run, got {added_mappings}");
        let b = space.lock();
        let heaps: std::collections::HashSet<u32> = (0..8u64).map(|k| b.places[&(multi / GRANULE + k)].0).collect();
        assert_eq!(heaps.len(), 1, "all 8 tiles should live in one heap, got {heaps:?}");
        drop(b);
        space.mapper.settle();
        let said = gpu.complaints();
        assert!(said.is_empty(), "{said:?}");
    }

    #[test]
    fn wave17_second_address_dedup_short_if_known_and_long_run_churn_stay_zero_misses() {
        // 1. Unit proof of exact-row `Second::find_covering` + deferred retirement + long-run churn with 0 misses.
        let mut s = Second::new(0, 64, 8);
        let base_n = s.name(100, 16).expect("16-granule range");
        assert_eq!(s.find_covering(100, 16), Some(base_n), "exact row reuses existing mapping");
        assert_eq!(s.find_covering(103, 1), None, "Wave 31: sub-slice must NOT piggyback onto wider row");
        assert_eq!(s.find_covering(104, 8), None, "Wave 31: partial sub-slice must NOT piggyback onto wider row");
        assert_eq!(s.find_covering(112, 8), None, "range past covering end does not falsely match");
        assert_eq!(s.forget(100, 0, 5).0, 16);
        // Must NOT reclaim before FRAMES or before GPU epoch 5 completes.
        assert_eq!(s.reclaim(FRAMES - 1, 10), 0);
        assert_eq!(s.reclaim(FRAMES, 4), 0);
        assert_eq!(s.reclaim(FRAMES, 5), 16);
        // Churn 200 rounds x 32 granules (6,400 total > 100x shared capacity of 56) -> 0 misses!
        for round in 0..200u64 {
            let now = (round + 1) * FRAMES;
            let g0 = 1000 + round * 32;
            let n = s.name(g0, 32).expect("churn allocation must never fail");
            assert_eq!(s.find_covering(g0, 32), Some(n));
            assert_eq!(s.forget(g0, now, round).0, 32);
            assert_eq!(s.reclaim(now + FRAMES, round), 32);
        }
        assert!(s.at.is_empty() && s.of.is_empty());

        // 2. Live GPU proof: `short_if_known` never allocates or bumps `no_second` for raw buffers,
        //    multi-granule `short` coalesces runs, independent 1-granule CBVs survive sibling expiry, and churn leaves 0 misses.
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("space");
        let raw_base = 60u64 << 30;
        // 8 MiB raw buffer (`128` granules): `short_if_known` must return None without burning `Second` or `no_second`.
        space.hold(raw_base, 8 << 20).expect("hold 8 MiB raw buffer");
        assert_eq!(space.short_if_known(raw_base, 8 << 20), None);
        assert_eq!(space.counts.second.load(Relaxed), 0, "raw buffer lookup must not allocate Second granules");
        assert_eq!(space.counts.no_second.load(Relaxed), 0, "short_if_known must not bump no_second");

        // Multi-granule real constant (4 granules): coalesces into 1 mapping run, and exact re-query allocates 0 new granules!
        let cb_base = 64u64 << 30;
        space.hold(cb_base, 4 * GRANULE).expect("hold 4-granule constant");
        let maps_before = space.counts.mappings.load(Relaxed);
        let short0 = space.short(cb_base, 4 * GRANULE).expect("4-granule short");
        assert_eq!(space.counts.mappings.load(Relaxed) - maps_before, 1, "4 contiguous granules in 1 heap coalesce into 1 mapping run");
        assert_eq!(space.counts.second.load(Relaxed), 4);
        assert_eq!(space.short(cb_base, 4 * GRANULE), Some(short0), "exact re-query reuses mapping with 0 new granules");
        assert_eq!(space.counts.second.load(Relaxed), 4);
        // Independent 1-granule constant on granule +1 gets its own isolated slot so expiring sibling granule +0 never corrupts it!
        let sub_addr = cb_base + GRANULE + 256;
        let sub_short = space.short(sub_addr, 256).expect("independent 1-granule short");
        assert_eq!(space.counts.second.load(Relaxed), 5);
        assert_eq!(space.short_if_known(sub_addr, 256), Some(sub_short), "lock-free hit after p.second cached");

        // Sustained churn: hold + short + release + expire across 32 rounds -> 0 misses (`no_second == 0`) and clean reclamation!
        for r in 0..32u64 {
            let a = (70u64 << 30) + r * 4 * GRANULE;
            space.hold(a, 2 * GRANULE).expect("hold churn");
            assert!(space.short(a, 2 * GRANULE).is_some());
            space.let_go(a, 2 * GRANULE);
            for _ in 0..=FRAMES {
                space.frame();
            }
        }
        assert_eq!(space.counts.no_second.load(Relaxed), 0, "0 constants without one under churn");
        assert_eq!(space.counts.second.load(Relaxed), 5, "all churned Second granules reclaimed");
        space.let_go(raw_base, 8 << 20);
        space.let_go(cb_base, 4 * GRANULE);
        for _ in 0..=FRAMES {
            space.frame();
        }
        assert_eq!(space.counts.second.load(Relaxed), 0);
        space.mapper.settle();
        let said = gpu.complaints();
        assert!(said.is_empty(), "{said:?}");
    }

    #[test]
    fn wave31_second_sibling_expiry_and_gpu_epoch_protect_live_constants() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("space");
        let epoch = Arc::new(GpuEpoch::new());
        space.attach_gpu_epoch(epoch.clone());

        // Hold two adjacent granules `g0` and `g1`, with an extra refcount on `g1` (live car/object CBV).
        let base = 88u64 << 30;
        let g1_addr = base + GRANULE;
        let g1_bytes = bytes_of(77, 256);
        space.hold(base, 2 * GRANULE).expect("hold 2 granules");
        space.hold(g1_addr, GRANULE).expect("extra hold on g1");
        // SAFETY: local byte vector.
        unsafe { space.write(g1_addr, g1_bytes.as_ptr(), 256) }.expect("write g1");

        // Create a 2-granule multi-granule short on `g0..g1`, then a 1-granule short on `g1`.
        let _wide = space.short(base, 2 * GRANULE).expect("wide short");
        let live_short = space.short(g1_addr, 256).expect("live 1-granule short on g1");

        // Simulate an in-flight GPU list reading `g0` at epoch 1.
        let e1 = epoch.begin();
        space.note_gpu_read(base, GRANULE);

        // Release `g0..g1` once (`g0` drops to refcount 0, `g1` stays held at refcount 1!).
        space.let_go(base, 2 * GRANULE);

        // Advance `FRAMES + 2` CPU frames while GPU epoch 1 has NOT completed yet: `g0` must NOT expire!
        for _ in 0..=FRAMES + 2 {
            space.frame();
        }
        assert!(space.backed(base, GRANULE), "in-flight GPU epoch must block premature granule expiry");

        // Complete GPU epoch 1: now `g0` expires and tears down the wide row, while `g1`'s live 1-granule short stays intact!
        epoch.advance_completed(e1);
        space.frame();
        assert!(!space.backed(base, GRANULE), "g0 expires once GPU epoch completes");
        assert!(space.backed(g1_addr, GRANULE), "g1 remains backed");
        assert_eq!(space.short(g1_addr, 256), Some(live_short), "g1 short address MUST NOT change or vanish");
        let (win, off) = space.place(live_short).expect("live_short still mapped");
        assert_eq!(gpu.read_buffer(win, off, 256), g1_bytes, "g1 constant bytes MUST stay intact");

        space.let_go(g1_addr, GRANULE);
        for _ in 0..=FRAMES + 1 {
            space.frame();
        }
        space.mapper.settle();
        let said = gpu.complaints();
        assert!(said.is_empty(), "{said:?}");
    }

    #[test]
    fn wave18_large_16mib_heap_and_coalesced_multi_granule_write() {
        assert!(large_heap_enabled_for(16 << 30, false, None));
        assert!(large_heap_enabled_for(12 << 30, false, Some("1")));
        assert!(!large_heap_enabled_for(8 << 30, false, None));
        assert!(!large_heap_enabled_for(16 << 30, true, None));
        assert!(!large_heap_enabled_for(16 << 30, false, Some("0")));

        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("space");
        if !large_heap_enabled() {
            return;
        }
        // Hold a 6 MiB (`96`-tile) streaming buffer: must allocate 1 `16 MiB` (`256`-tile) heap in 1 mapping run!
        let base = 80u64 << 30;
        let len = 6u64 << 20;
        let maps_before = space.counts.mappings.load(Relaxed);
        space.hold(base, len).expect("hold 6 MiB buffer");
        assert_eq!(space.counts.mappings.load(Relaxed) - maps_before, 1, "6 MiB buffer must coalesce into 1 UpdateTileMappings run");
        {
            let b = space.lock();
            let heap_idx = b.places[&(base / GRANULE)].0;
            assert_eq!(b.heaps[heap_idx as usize].capacity, LARGE_HEAP_TILES, "must allocate from a 16 MiB (256-tile) heap");
            assert!((0..96u64).all(|k| b.places[&(base / GRANULE + k)].0 == heap_idx), "all 96 tiles must live in one 16 MiB heap");
        }
        // Contiguous ReBAR CPU pointers across all 96 granules and UAV allowed on card windows!
        assert!(space.allows_uav(base), "card window must allow UAVs");
        let ptr0 = space.pointer(base).expect("base ptr") as usize;
        for k in 0..96u64 {
            assert_eq!(space.pointer(base + k * GRANULE).expect("tile ptr") as usize, ptr0 + (k * GRANULE) as usize);
        }
        // Coalesced unaligned multi-granule write (5 MiB + 137 B starting at +37 B) round-trips byte-for-byte via GPU!
        let write_off = 37u64;
        let write_len = (5usize << 20) + 137;
        let src: Vec<u8> = (0..write_len).map(|i| ((i.wrapping_mul(31) ^ (i >> 9)) & 0xFF) as u8).collect();
        // SAFETY: `src` is valid for `write_len` bytes.
        unsafe { space.write(base + write_off, src.as_ptr(), write_len as u64).expect("coalesced multi-granule write") };
        space.mapper.settle();
        let (window, win_off) = space.place(base + write_off).expect("place");
        // Spot-check start, middle across 1 MiB / 4 MiB boundaries, and end on GPU!
        for &check in &[0usize, 65_500, 1 << 20, (4 << 20) - 64, write_len - 256] {
            let got = gpu.read_buffer(window, win_off + check as u64, 256);
            assert_eq!(got, &src[check..check + 256], "mismatch at offset {check}");
        }
        space.let_go(base, len);
        for _ in 0..=FRAMES {
            space.frame();
        }
        let said = gpu.complaints();
        assert!(said.is_empty(), "{said:?}");
    }

    #[test]
    fn wave20_fragmented_free_list_still_yields_contiguous_rebar_run() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("space");
        let base = 90u64 << 30;
        // Fill a full 4 MiB (64-tile) heap, then free every odd tile -> 32 free tiles, max contiguous run == 1!
        for i in 0..64u64 {
            space.hold(base + i * GRANULE, GRANULE).expect("hold single");
        }
        for i in (1..64u64).step_by(2) {
            space.let_go(base + i * GRANULE, GRANULE);
        }
        for _ in 0..=FRAMES {
            space.frame();
        }
        // Hold a 10-tile (640 KiB) buffer — previously split across checkerboard holes in heap 0 -> `miss[contig]`!
        let buf10 = base + 200 * GRANULE;
        let maps_before = space.counts.mappings.load(Relaxed);
        space.hold(buf10, 10 * GRANULE).expect("hold 10-tile buffer");
        assert_eq!(space.counts.mappings.load(Relaxed) - maps_before, 1, "10-tile buffer must map in 1 contiguous run");
        let p0 = space.pointer(buf10).expect("base ReBAR ptr") as usize;
        for k in 0..10u64 {
            assert_eq!(
                space.pointer(buf10 + k * GRANULE).expect("tile ptr") as usize,
                p0 + (k * GRANULE) as usize,
                "tile {k} must be strictly contiguous in ReBAR CPU VA"
            );
        }
        // On >= 12 GiB VRAM GPUs, an 84-tile (5.25 MiB) buffer also lands contiguously in a single 16 MiB heap.
        if large_heap_enabled() {
            let buf84 = base + 400 * GRANULE;
            let maps84 = space.counts.mappings.load(Relaxed);
            space.hold(buf84, 84 * GRANULE).expect("hold 84-tile buffer");
            assert_eq!(space.counts.mappings.load(Relaxed) - maps84, 1, "84-tile buffer must map in 1 contiguous 16 MiB heap run");
            let q0 = space.pointer(buf84).expect("84-tile ptr") as usize;
            for k in 0..84u64 {
                assert_eq!(space.pointer(buf84 + k * GRANULE).expect("tile ptr") as usize, q0 + (k * GRANULE) as usize);
            }
            space.let_go(buf84, 84 * GRANULE);
        }
        space.let_go(buf10, 10 * GRANULE);
        for i in (0..64u64).step_by(2) {
            space.let_go(base + i * GRANULE, GRANULE);
        }
        for _ in 0..=FRAMES {
            space.frame();
        }
        space.mapper.settle();
        let said = gpu.complaints();
        assert!(said.is_empty(), "{said:?}");
    }

    #[test]
    fn wave23_mark_written_advances_granule_stamps_across_boundaries() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("space");
        let base = (96u64 << 30) + GRANULE - 128;
        space.hold(base, 512).expect("hold spanning two granules");
        let before = space.stamp(base, 512).expect("backed stamp");
        let second_before = space.stamp(base + 256, 64).expect("second granule stamp");
        space.mark_written(base, 512);
        let after = space.stamp(base, 512).expect("after stamp");
        let second_after = space.stamp(base + 256, 64).expect("second after stamp");
        assert_ne!(after, before, "mark_written must advance stamp for every touched granule");
        assert_ne!(second_after, second_before, "mark_written must advance trailing granule across 64 KiB seam");
        let first_before = space.stamp(base, 64).expect("first granule stamp");
        space.mark_written(base, 64);
        assert_eq!(space.stamp(base + 256, 64).expect("untouched second granule"), second_after, "untouched second granule stamp stays unchanged");
        assert_ne!(space.stamp(base, 64).expect("touched first granule"), first_before, "touched first granule stamp advances again");
        space.let_go(base, 512);
        for _ in 0..=FRAMES {
            space.frame();
        }
        space.mapper.settle();
        let said = gpu.complaints();
        assert!(said.is_empty(), "{said:?}");
    }

    #[test]
    fn wave24_recycled_free_granules_are_zeroed_before_gpu_reuse() {
        let Some(gpu) = Gpu::get() else { return };
        let _ = gpu.complaints();
        let space = Space::new(&gpu.device).expect("space");
        let a = 98u64 << 30;
        let b = 99u64 << 30;
        // 1. Allocate a 64 KiB granule at `a`, fill every byte with non-zero sentinel `0xA5`, then release it to `b.free`.
        space.hold(a, GRANULE).expect("hold a");
        let dirty = vec![0xA5u8; GRANULE as usize];
        // SAFETY: `dirty` is valid for `GRANULE` bytes.
        unsafe { space.write(a, dirty.as_ptr(), GRANULE) }.expect("write dirty");
        let (win_a, off_a) = space.place(a).expect("place a");
        assert_eq!(gpu.read_buffer(win_a, off_a, 16), vec![0xA5u8; 16]);
        space.let_go(a, GRANULE);
        for _ in 0..=FRAMES {
            space.frame();
        }
        // 2. Re-allocate at `b` (reuses the recycled `b.free` tile): GPU must read 100% zeros, never `0xA5` garbage!
        space.hold(b, GRANULE).expect("hold b");
        space.mapper.settle();
        let (win_b, off_b) = space.place(b).expect("place b");
        let head = gpu.read_buffer(win_b, off_b, 256);
        let tail = gpu.read_buffer(win_b, off_b + GRANULE - 256, 256);
        assert!(head.iter().all(|&x| x == 0), "recycled VRAM head leaked non-zero bytes: {:?}", &head[..16]);
        assert!(tail.iter().all(|&x| x == 0), "recycled VRAM tail leaked non-zero bytes: {:?}", &tail[..16]);
        space.let_go(b, GRANULE);
        for _ in 0..=FRAMES {
            space.frame();
        }
        space.mapper.settle();
        let said = gpu.complaints();
        assert!(said.is_empty(), "{said:?}");
    }

    #[test]
    fn wave26_sequential_single_tile_holds_pack_adjacently_and_prewarm_unfragmented_tiers() {
        let Some(gpu) = Gpu::get() else { return };
        let _ = gpu.complaints();
        let space = Space::new(&gpu.device).expect("space");
        let base = 102u64 << 30;
        // Allocate 16 sequential 1-tile (64 KiB) buffers at adjacent title granules:
        // `find_adjacent_run` now packs all 16 into contiguous `(h, t0..t0+16)` of one heap,
        // so `Mapper::tell` coalesces all 16 rows into ONE `UpdateTileMappings` call!
        for i in 0..16u64 {
            space.hold(base + i * GRANULE, GRANULE).expect("hold 1-tile sequential");
        }
        let p0 = space.pointer(base).expect("base ptr") as usize;
        for i in 1..16u64 {
            assert_eq!(
                space.pointer(base + i * GRANULE).expect("tile ptr") as usize,
                p0 + (i * GRANULE) as usize,
                "sequential 1-tile buffer {i} must pack into adjacent heap tile"
            );
        }
        space.mapper.tell().expect("tell coalesced 1-tile batch");
        assert!(space.mapper.line().contains("16 rows in 1 calls"), "16 adjacent 1-tile rows must coalesce into 1 call: {}", space.mapper.line());

        // Once a 6 MiB (`96`-tile) buffer sets `large_wanted`, `round(false)` pre-warms an unfragmented 16 MiB spare heap
        // so the next 6 MiB buffer hits `0` synchronous `at_once` stalls!
        if large_heap_enabled() {
            let large_a = 104u64 << 30;
            let large_b = 105u64 << 30;
            space.hold(large_a, 96 * GRANULE).expect("first 6 MiB hold");
            while space.round(false).expect("prewarm round") {}
            let at_once_before = space.counts.at_once.load(Relaxed);
            // Hold a second 180-tile (11.25 MiB) buffer that cannot fit in the remaining 160 tiles of `large_a`'s heap -> uses pre-warmed 16 MiB heap!
            space.hold(large_b, 180 * GRANULE).expect("second large hold from prewarmed 16 MiB heap");
            assert_eq!(space.counts.at_once.load(Relaxed), at_once_before, "pre-warmed 16 MiB heap must prevent synchronous at_once stall");
            space.let_go(large_a, 96 * GRANULE);
            space.let_go(large_b, 180 * GRANULE);
        }
        space.let_go(base, 16 * GRANULE);
        for _ in 0..=FRAMES {
            space.frame();
        }
        space.mapper.settle();
        let said = gpu.complaints();
        assert!(said.is_empty(), "{said:?}");
    }
}
