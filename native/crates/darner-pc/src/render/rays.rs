//! Structures rays are traced through (`docs/PC_RENDER.md`, "Structures").
//!
//! The engine describes geometry, asks how big a structure of it gets, takes memory for it, and has it built, updated and made smaller by the
//! console's builder. Here the card's own builder does that, and the engine deals in the card's own addresses: the memory it takes for
//! structures is a [`Field`] of ours. So what it writes into its lists of instances, binds, compares and gives back is right as it stands, and
//! nothing is looked up or exchanged on the way.
//!
//! Three things a PC's builder does not know are done for it here and in the recorder's part ([`super::recorder`], `structures.rs`):
//!
//! * Triangles whose corners are packed in blocks and positions in 8 bytes are unpacked just before a build ([`Geometry`]).
//! * A structure that comes finished in one of the game's files is the console's own. The geometry it was made of comes with it, and it is
//!   built from that.
//! * A program that hit something reads the triangle's corners out of the console's structure. They are kept in a pool beside ours.
use std::collections::{HashMap, VecDeque};
use std::hash::Hasher;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory4};
use windows::core::{Interface, w};

use super::card::Radeon;
use super::fast::Sum;
use super::field::{ALIGN, Field};
use super::mapper::Mapper;
use super::numbers::{self, Numbers};
use super::views::Mapped;
use crate::d3d::err;
use crate::title::get;

/// Vendor IDs for driver-specific workarounds.
pub(super) const AMD: u32 = 0x1002;
pub(super) const NVIDIA: u32 = 0x10DE;

/// Addresses for structures; and for what is kept beside them, which programs reach by 32 bits.
const SPAN: u64 = 2 << 30;
const POOL: u64 = 4 << 30;
/// "Nowhere", where a program looks for the triangles it hit.
pub(super) const NOWHERE: u32 = u32::MAX;
/// What the list of places says of a structure whose triangles are not kept. (Of memory without one it says [`NOWHERE`].)
const UNKEPT: u32 = NOWHERE - 1;

/// Kinds of structures, as the API numbers them: one of instances, one of geometry.
pub(super) const TOP: u32 = 0;
const BOTTOM: u32 = 1;
pub(super) const ALLOW_UPDATE: u32 = 1;
pub(super) const ALLOW_COMPACTION: u32 = 2;
const FAST_TRACE: u32 = 4;
const FAST_BUILD: u32 = 8;
const PERFORM_UPDATE: u32 = 0x20;
/// The flags a PC has. (The engine's others are the console's own.)
const KNOWN: u32 = 0x3f;

/// Formats the console has and a PC does not: numbers of corners packed in blocks (a PC's "16 bits of any kind"), positions in 8 bytes (a
/// PC's two floats).
const PACKED: u32 = 53;
const SMALL: u32 = 16;
const NUMBERS_16: u32 = 57;
const NUMBERS_32: u32 = 42;
const FLOATS_3: u32 = 6;
/// The bytes in front of positions in 8 bytes that say how to read them.
pub(super) const SMALL_HEAD: u64 = 32;
/// Words before a packed buffer's blocks, and the least it has behind them.
pub(super) const PACKED_HEAD: u64 = 12;

/// What a structure is made of: the API's description of it, as the engine has written it.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Inputs {
    pub(super) kind: u32,
    pub(super) flags: u32,
    /// Geometries, or instances.
    pub(super) count: u32,
    /// Geometries: one behind the other (0), or an address for each.
    layout: u32,
    /// Where they are.
    pub(super) at: u64,
}

/// `DARNER_PC_RENDER_TOP_BUILD=1` (a trial): structures of instances are built the way the engine asks for, fast to build.
fn as_asked() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("DARNER_PC_RENDER_TOP_BUILD").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("PC renderer: structures of instances are built as the engine asks");
        }
        on
    })
}

impl Inputs {
    /// A structure rays go through without hitting anything.
    pub(super) fn of_nothing() -> Inputs {
        Inputs { kind: BOTTOM, flags: FAST_TRACE, count: 0, layout: 0, at: 0 }
    }

    #[cfg(test)]
    pub(super) fn new(kind: u32, flags: u32, count: u32, at: u64) -> Inputs {
        Inputs { kind, flags, count, layout: 0, at }
    }

    /// The flags for the card's builder. Rays go through the structures of instances many times a frame, and they are small: they are built to
    /// be traced fast, not to be built fast.
    pub(super) fn wanted(&self) -> u32 {
        let flags = self.flags & KNOWN & !PERFORM_UPDATE;
        if self.kind == TOP && flags & FAST_BUILD != 0 && !as_asked() { flags & !FAST_BUILD | FAST_TRACE } else { flags }
    }

    /// The geometries of a structure (none of one of instances).
    ///
    /// # Safety
    /// The engine's own, alive for the call.
    pub(super) unsafe fn geometries(&self) -> Vec<Geometry> {
        if self.kind == TOP || self.at == 0 {
            return Vec::new();
        }
        // SAFETY: the caller's: so many descriptions, or addresses of them, of seven words each.
        (0..self.count as usize)
            .map(|i| unsafe { Geometry(if self.layout == 0 { get(self.at as usize + 56 * i) } else { get(get::<usize>(self.at as usize + 8 * i)) }) })
            .collect()
    }

    /// A number for all that must be the same for a structure to be brought up to date and not built anew.
    pub(super) fn sum(&self, geometries: &[Geometry]) -> u64 {
        let mut sum = Sum::default();
        sum.write_u32(self.kind);
        sum.write_u32(self.wanted());
        // (Instances come and go: a structure of them is always built.)
        sum.write_u32(if self.kind == TOP { 0 } else { self.count });
        for g in geometries {
            let [kind, transform, formats, counts, ..] = g.0;
            [kind, u64::from(transform != 0), formats, counts].iter().for_each(|&w| sum.write_u64(w));
        }
        sum.finish()
    }
}

/// One geometry of a structure: the API's description with the console's formats in it. In words of 8 bytes: what it is and its flags; where
/// it is moved to (an address of 3 rows of 4 floats, or 0); the formats of the corners' numbers and of the corners; how many of each; where the
/// numbers are; where the corners are; from one to the next. Boxes have how many, where, and from one to the next from the second word on.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Geometry(pub(super) [u64; 7]);

impl Geometry {
    /// (Everything else the API knows is boxes.)
    pub(super) fn of_triangles(&self) -> bool {
        self.0[0] as u32 == 0
    }
    pub(super) fn transform(&self) -> u64 {
        if self.of_triangles() { self.0[1] } else { 0 }
    }
    /// The formats of the corners' numbers and of the corners.
    fn formats(&self) -> (u32, u32) {
        (self.0[2] as u32, (self.0[2] >> 32) as u32)
    }
    /// How many numbers of corners and how many corners there are.
    pub(super) fn counts(&self) -> (u32, u32) {
        let (numbers, corners) = (self.0[3] as u32, (self.0[3] >> 32) as u32);
        (if self.formats().0 == 0 { 0 } else { numbers }, corners)
    }
    pub(super) fn numbers_at(&self) -> u64 {
        self.0[4]
    }
    /// Where the corners (or the boxes) are.
    pub(super) fn corners_at(&self) -> u64 {
        if self.of_triangles() { self.0[5] } else { self.0[2] }
    }
    /// Bytes from one corner (or box) to the next. (The highest of the 16 bits the console has for it says something else.)
    pub(super) fn stride(&self) -> u64 {
        if self.of_triangles() { self.0[6] & 0x7fff } else { self.0[3] }
    }
    /// A packed triangle's first and last corner change places.
    pub(super) fn turned(&self) -> bool {
        self.of_triangles() && self.0[6] & 0x8000 != 0
    }
    pub(super) fn packed(&self) -> bool {
        self.of_triangles() && self.formats().0 == PACKED
    }
    pub(super) fn small(&self) -> bool {
        self.of_triangles() && self.formats().1 == SMALL
    }

    pub(super) fn triangles(&self) -> u32 {
        if !self.of_triangles() {
            return 0;
        }
        let (numbers, corners) = self.counts();
        (if self.formats().0 == 0 { corners } else { numbers }) / 3
    }

    /// The bytes its corners' numbers take when they are unpacked (two triangles at a time), and its corners.
    pub(super) fn unpacked(&self) -> [u64; 2] {
        let numbers = if self.packed() { 12 * u64::from(self.triangles().div_ceil(2)) } else { 0 };
        let corners = if self.small() { 12 * u64::from(self.counts().1) } else { 0 };
        [numbers, corners].map(|n| n.next_multiple_of(ALIGN))
    }

    /// The bytes of its corners' numbers and of its corners, as the engine has them, at least.
    pub(super) fn bytes(&self) -> [u64; 2] {
        let (numbers, corners) = self.counts();
        let of_numbers = match self.formats().0 {
            0 => 0,
            PACKED => PACKED_HEAD + 4 * u64::from(self.triangles()),
            NUMBERS_32 => 4 * u64::from(numbers),
            _ => 2 * u64::from(numbers),
        };
        let all = if self.of_triangles() { u64::from(corners) } else { self.0[1] };
        [of_numbers, all * self.stride()]
    }

    /// Conservative byte span of a `PACKED` index buffer for [`super::space::Space::stamp`] across 64 KiB granules:
    /// covers header (`12 B`), block headers (`16 B/block`, worst-case `1` block/tri), triangle words (`4 B/tri`),
    /// and trailing 16-bit corner index array (`2 B * max(3 * tris, corners)`), clamped to backed `room`.
    pub(super) fn packed_stamp_bytes(&self, room: u64) -> u64 {
        let tris = u64::from(self.triangles());
        let corners = u64::from(self.counts().1);
        let worst = PACKED_HEAD
            .saturating_add(16u64.saturating_mul(tris))
            .saturating_add(4u64.saturating_mul(tris))
            .saturating_add(2u64.saturating_mul(corners.max(3u64.saturating_mul(tris))));
        let min_span = self.bytes()[0].max(PACKED_HEAD);
        if room == 0 { min_span } else { worst.max(min_span).min(room) }
    }

    /// For the card: `places` are where it is moved to, its corners' numbers and its corners (or boxes), the way the card takes them.
    pub(super) fn for_card(&self, places: [u64; 3]) -> D3D12_RAYTRACING_GEOMETRY_DESC {
        let [transform, numbers_at, corners_at] = places;
        let flags = D3D12_RAYTRACING_GEOMETRY_FLAGS((self.0[0] >> 32) as i32 & 3);
        if !self.of_triangles() {
            let boxes = D3D12_RAYTRACING_GEOMETRY_AABBS_DESC {
                AABBCount: self.0[1],
                AABBs: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE { StartAddress: corners_at, StrideInBytes: self.stride() },
            };
            return D3D12_RAYTRACING_GEOMETRY_DESC {
                Type: D3D12_RAYTRACING_GEOMETRY_TYPE_PROCEDURAL_PRIMITIVE_AABBS,
                Flags: flags,
                Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 { AABBs: boxes },
            };
        }
        let (numbers, corners) = self.counts();
        let (of_numbers, of_corners) = self.formats();
        let triangles = D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
            Transform3x4: transform,
            IndexFormat: DXGI_FORMAT(if self.packed() { NUMBERS_16 } else { of_numbers } as i32),
            VertexFormat: DXGI_FORMAT(self.corners_format() as i32),
            IndexCount: if self.packed() { 3 * self.triangles() } else { numbers },
            VertexCount: corners,
            IndexBuffer: numbers_at,
            VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE { StartAddress: corners_at, StrideInBytes: if of_corners == SMALL { 12 } else { self.stride() } },
        };
        D3D12_RAYTRACING_GEOMETRY_DESC { Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES, Flags: flags, Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 { Triangles: triangles } }
    }

    /// The format of its corners on the card.
    pub(super) fn corners_format(&self) -> u32 {
        if self.small() { FLOATS_3 } else { self.formats().1 }
    }
    /// The bytes of one of its corners' numbers on the card.
    pub(super) fn number_bytes(&self) -> u32 {
        match self.formats().0 {
            0 => 0,
            NUMBERS_32 => 4,
            _ => 2,
        }
    }
}

/// What a structure was built as.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Built {
    pub(super) flags: u32,
    /// See [`Inputs::sum`].
    pub(super) sum: u64,
    /// Made smaller since.
    pub(super) small: bool,
    /// Cached `UpdateScratchDataSizeInBytes` (rounded to [`ALIGN`]) from initial build time so `again == true` refits
    /// skip redundant `GetRaytracingAccelerationStructurePrebuildInfo` driver calls (~292/frame).
    pub(super) update_scratch: u64,
}

/// Memory of one structure.
#[derive(Clone, Copy, Debug, Default)]
struct Taken {
    len: u64,
    /// It lies in the stretch the engine deals out by itself.
    dealt: bool,
    built: Option<Built>,
    /// What is kept beside it, in the pool: where, and how much.
    beside: Option<(u64, u64)>,
    /// One of instances: in which frame it was built last (`None`: it is no such one), and the last one in which rays were sent through it by its address.
    top: Option<u64>,
    traced: Option<u64>,
    /// Something went that it may name, as no rays went through it for some frames, or as too much was kept for its sake ([`HELD`]): none do until it is
    /// built again. (Ported from Macko/hustler-amd Beta 4 / Fidelity `f00b0d7`, `d8f00de`, GPL-3.0-or-later.)
    past: bool,
    /// What the list of places has for it, or gets from the card, since which frame (`None`: no instance may name it).
    says: Option<u32>,
    since: u64,
}

/// A word the card writes: where, and what.
pub(super) type Word = (u64, u32);

/// Entries of the list of places that the card writes, by the frames whose lists do that. When the card is through with these, the processor looks at them.
/// (Ported from Macko/hustler-amd Beta 4 / Fidelity `590d540`, GPL-3.0-or-later.)
#[derive(Default)]
struct Later(VecDeque<(u64, u32)>);

impl Later {
    fn push(&mut self, now: u64, entry: u32) {
        self.0.push_back((now, entry));
    }

    /// Those the card is through with, once.
    fn due(&mut self, now: u64) -> Vec<u32> {
        let many = self.0.iter().take_while(|(since, _)| since + super::field::FRAMES <= now).count();
        self.0.drain(..many).map(|e| e.1).collect()
    }
}

/// Which part of [`Field`] a [`HeldStructure`] releases once no older TLAS may still reference it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LeaveKind {
    /// Normal [`Rays::take`] allocation: virtual addresses and backing memory ([`Field::leave`]).
    Whole,
    /// Piece carved from an engine stretch: backing memory only ([`Field::leave_memory`]).
    Memory,
    /// Bare engine stretch from [`Rays::take_stretch`]: virtual addresses only ([`Field::leave_bare`]).
    Bare,
}

/// A structure or bare stretch whose addresses/memory were given back by the engine, held back from [`Field`] retirement
/// while an older TLAS that may reference it is still traced.
struct HeldStructure {
    since: u64,
    at: u64,
    len: u64,
    kind: LeaveKind,
}

/// Pool memory held back on the same schedule as [`HeldStructure`].
struct HeldPool {
    since: u64,
    place: u64,
    bytes: u64,
}

/// So many bytes of structures that were given back are kept for the sake of older ones of instances, which may name them:
/// Wave 32: `256 MiB` on `>= 12 GB` non-short VRAM GPUs (matching stock Darner; reclaims ~256 MiB of `MAXIMUM`-priority
/// retired RTAS heaps that forced WDDM to evict streamed road textures), `192 MiB` on `< 12 GB`, and `128 MiB` while
/// [`super::card::short()`] is active. Override via `DARNER_PC_RAYS_HELD_MIB=<64..=4096>`.
const HELD_PRESSURE: u64 = 128 << 20;
const HELD_SMALL: u64 = 192 << 20;
const HELD_LARGE: u64 = 256 << 20;
/// `12 GB` (decimal) threshold so 12 GB GPUs (~11.7–12.0 GiB usable) get [`HELD_LARGE`] while 8–10 GB GPUs keep [`HELD_SMALL`].
const LARGE_VRAM: u64 = 12_000_000_000;
const HELD_MIN_MIB: u64 = 64;
const HELD_MAX_MIB: u64 = 4096;

fn parse_held_mib(asked: &str) -> Option<u64> {
    asked.trim().parse::<u64>().ok().map(|mib| mib.clamp(HELD_MIN_MIB, HELD_MAX_MIB))
}

fn held_limit_for(vram: u64, short: bool, asked: Option<&str>) -> u64 {
    if let Some(mib) = asked.and_then(parse_held_mib) {
        return mib << 20;
    }
    if short {
        HELD_PRESSURE
    } else if vram >= LARGE_VRAM {
        HELD_LARGE
    } else {
        HELD_SMALL
    }
}

/// Frames a TLAS stays protected in [`Rays::until`] after its last trace so secondary/probe TLASes traced every ~8-20 frames
/// are not prematurely evicted as `past` (memory remains bounded by [`Self::held_cap`]).
const LATELY: u64 = 24;

/// Frames a structure given back stays visible in `places` so in-flight reflection/GI instance lists still see it instead of popping out.
/// (`DARNER_PC_RAYS_FADE=0` clears `places` immediately; ported from Macko/hustler-amd Beta 6, GPL-3.0-or-later.)
const FADES: u64 = 3;

fn fades_for(asked: Option<&str>) -> u64 {
    if asked.is_some_and(|v| v.trim() == "0") { 0 } else { FADES }
}

fn prefer_static_trace(asked: Option<&str>) -> bool {
    asked.is_none_or(|v| v.trim() != "0")
}

/// `DARNER_RT_PREFER_DYNAMIC_TRACE=1` (default OFF in Wave 26.2): opt-in to promote fresh dynamic
/// (`ALLOW_UPDATE`) BLAS builds to `ALLOW_UPDATE | PREFER_FAST_TRACE`. Default OFF preserves Wave 23's
/// 18,000-frame-proven `PREFER_FAST_BUILD` on dynamic `ALLOW_UPDATE` BLASes (avoiding RDNA 2 `PERFORM_UPDATE`
/// multi-geometry refit faults) while static BLASes and TLASes keep `PREFER_FAST_TRACE`.
fn prefer_dynamic_trace(asked: Option<&str>) -> bool {
    asked.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes"))
}

/// Optional env override for [`Rays::at_once`]: `None` follows `self.radeon` (4 on RDNA 2); `Some(None)` = unlimited (`0`); `Some(Some(n))` = cap at `n`.
fn at_once_override(asked: Option<&str>) -> Option<Option<usize>> {
    let n = asked?.trim().parse::<usize>().ok()?;
    Some((n > 0).then_some(n))
}

/// `DARNER_RT_FULL_BARRIER=1`: keep full `SYNC_ALL` between `at_once` RTAS build chunks instead of narrow `SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE`.
fn full_chunk_barrier_for(asked: Option<&str>) -> bool {
    asked.is_some_and(|v| v.trim() == "1")
}

/// Bounded LRU pool for immutable unpacked `Step::Triangles` 16-bit index buffers (`DARNER_RT_INDEX_CACHE=0` disables;
/// `DARNER_RT_INDEX_CACHE_MIB=<4..=128>` overrides size, default `32 MiB` / `16 MiB` when VRAM is short).
const TRI_CACHE_DEFAULT_MIB: u64 = 32;
const TRI_CACHE_SHORT_MIB: u64 = 16;
const TRI_CACHE_MIN_MIB: u64 = 4;
const TRI_CACHE_MAX_MIB: u64 = 128;
/// Reject individual meshes larger than 4 MiB so one giant static mesh cannot starve hot dynamic BLAS refits.
const TRI_CACHE_MAX_ENTRY: u64 = 4 << 20;
/// Retire entries untouched for ~3 seconds at 60 FPS so free size-class buckets stay recycled.
const TRI_IDLE_FRAMES: u64 = 180;

fn tri_cache_cap_for(short: bool, enabled_env: Option<&str>, mib_env: Option<&str>) -> u64 {
    if enabled_env.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off")) {
        return 0;
    }
    if let Some(mib) = mib_env.and_then(|v| v.trim().parse::<u64>().ok()) {
        return if mib == 0 { 0 } else { mib.clamp(TRI_CACHE_MIN_MIB, TRI_CACHE_MAX_MIB) << 20 };
    }
    (if short { TRI_CACHE_SHORT_MIB } else { TRI_CACHE_DEFAULT_MIB }) << 20
}

/// Key uniquely identifying an unpacked `Step::Triangles` index buffer produced by `rays_triangles.dxil`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct TriKey {
    pub(super) title_addr: u64,
    pub(super) gpu_va: u64,
    pub(super) triangles: u32,
    pub(super) corners: u32,
    pub(super) end: u32,
    pub(super) turned: bool,
}

/// Result of querying the persistent unpacked-triangle index cache.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TriLookup {
    /// Cached unpacked 16-bit indices at this GPU VA are GPU-ready and stamp-verified: skip `Step::Triangles`!
    Hit(u64),
    /// Newly reserved slot at this GPU VA: run `Step::Triangles` writing directly into this VA so future refits hit!
    Populate(u64),
    /// Cache disabled, warming (`now < ready_frame`), unstampable memory, oversized, or full: use recorder bench scratch.
    Bench,
}

#[derive(Clone, Copy, Debug)]
struct TriEntry {
    offset: u64,
    room: u64,
    stamp: u64,
    /// Frame when the populating GPU command list is guaranteed retired (`since + field::FRAMES`).
    ready_frame: u64,
    last_used: u64,
}

/// Persistent GPU buffer pool holding unpacked 16-bit index buffers for dynamic/refitted BLASes.
struct TriCache {
    cap: u64,
    buffer: Option<(ID3D12Resource, u64)>,
    used: u64,
    entries: HashMap<TriKey, TriEntry>,
    free: HashMap<u64, Vec<u64>>,
    /// Evicted/invalidated slots waiting `field::FRAMES` before their byte range may be overwritten.
    retiring: VecDeque<(u64, u64, u64)>,
}

impl TriCache {
    fn new(cap: u64) -> TriCache {
        TriCache {
            cap,
            buffer: None,
            used: 0,
            entries: HashMap::new(),
            free: HashMap::new(),
            retiring: VecDeque::new(),
        }
    }

    fn room(bytes: u64) -> u64 {
        bytes.max(ALIGN).next_multiple_of(ALIGN).next_power_of_two()
    }

    fn alloc_offset(&mut self, room: u64, now: u64) -> Option<u64> {
        if let Some(offset) = self.free.get_mut(&room).and_then(Vec::pop) {
            return Some(offset);
        }
        if self.used + room <= self.cap {
            let offset = self.used;
            self.used += room;
            return Some(offset);
        }
        // Pool is full: evict the oldest GPU-idle entry (`last_used + FRAMES <= now`) of the exact same size class.
        let victim = self
            .entries
            .iter()
            .filter(|(_, e)| e.room == room && e.last_used + super::field::FRAMES <= now)
            .min_by_key(|(_, e)| e.last_used)
            .map(|(&k, _)| k);
        if let Some(k) = victim {
            let old = self.entries.remove(&k).expect("just found");
            return Some(old.offset);
        }
        None
    }

    fn lookup_or_reserve(
        &mut self,
        device: &ID3D12Device,
        key: TriKey,
        stamp: Option<u64>,
        bytes: u64,
        now: u64,
        can_populate: bool,
        counts: &Counts,
    ) -> TriLookup {
        if self.cap == 0 || bytes == 0 || bytes > TRI_CACHE_MAX_ENTRY {
            return TriLookup::Bench;
        }
        let Some(stamp) = stamp else {
            return TriLookup::Bench;
        };
        let room = Self::room(bytes);
        if room > TRI_CACHE_MAX_ENTRY || room > self.cap {
            return TriLookup::Bench;
        }
        if let Some(entry) = self.entries.get_mut(&key) {
            if entry.stamp == stamp {
                entry.last_used = now;
                if now >= entry.ready_frame
                    && let Some((_, va)) = &self.buffer
                {
                    counts.tri_cache_hits.fetch_add(1, Relaxed);
                    return TriLookup::Hit(va + entry.offset);
                }
                // Still warming from a recent populate: fall back to bench to avoid cross-list RAW race.
                return TriLookup::Bench;
            }
            // Source buffer stamp changed (overwritten or remapped): retire old slot safely after `field::FRAMES`.
            let old = self.entries.remove(&key).expect("just found");
            self.retiring.push_back((now, old.offset, old.room));
            counts.tri_cache_invalidated.fetch_add(1, Relaxed);
        }
        if !can_populate {
            return TriLookup::Bench;
        }
        let va = match &self.buffer {
            Some((_, va)) => *va,
            None => {
                let Ok(buf) = own_buffer(device, self.cap) else { return TriLookup::Bench };
                // SAFETY: plain query on a live D3D12 resource we just created.
                let va = unsafe { buf.GetGPUVirtualAddress() };
                self.buffer = Some((buf, va));
                va
            }
        };
        let Some(offset) = self.alloc_offset(room, now) else {
            return TriLookup::Bench;
        };
        self.entries.insert(
            key,
            TriEntry {
                offset,
                room,
                stamp,
                ready_frame: now + super::field::FRAMES,
                last_used: now,
            },
        );
        counts.tri_cache_misses.fetch_add(1, Relaxed);
        TriLookup::Populate(va + offset)
    }

    /// Rolls back a [`TriLookup::Populate`] reservation if the command list failed to submit, so the
    /// unpopulated GPU slot is never promoted to [`TriLookup::Hit`] after `field::FRAMES` and is reused cleanly.
    fn abort_populate(&mut self, key: TriKey, va: u64) {
        let Some((_, base_va)) = &self.buffer else { return };
        if self.entries.get(&key).is_some_and(|e| base_va.wrapping_add(e.offset) == va)
            && let Some(entry) = self.entries.remove(&key)
        {
            self.free.entry(entry.room).or_default().push(entry.offset);
        }
    }

    fn frame(&mut self, now: u64) {
        while self.retiring.front().is_some_and(|&(since, _, _)| since + super::field::FRAMES <= now) {
            let (_, offset, room) = self.retiring.pop_front().expect("just seen");
            self.free.entry(room).or_default().push(offset);
        }
        let free = &mut self.free;
        self.entries.retain(|_, e| {
            let stays = e.last_used + TRI_IDLE_FRAMES > now;
            if !stays {
                // Idle for `TRI_IDLE_FRAMES` (>> `field::FRAMES`): already GPU-idle, immediately reusable.
                free.entry(e.room).or_default().push(e.offset);
            }
            stays
        });
    }

    fn stats(&self) -> (usize, u64) {
        (self.entries.len(), if self.buffer.is_some() { self.used } else { 0 })
    }
}

/// Programs of ours that run for builds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Program {
    Triangles,
    Corners,
    Positions,
    Instances,
    PositionsBatch,
}

const CODE: [&[u8]; 5] = [
    include_bytes!("../../shaders/rays_triangles.dxil"),
    include_bytes!("../../shaders/rays_corners.dxil"),
    include_bytes!("../../shaders/rays_positions.dxil"),
    include_bytes!("../../shaders/rays_instances.dxil"),
    include_bytes!("../../shaders/rays_positions_batch.dxil"),
];

/// Default concurrent RTAS build cap on AMD RDNA 2 (`DARNER_RT_AT_ONCE` overrides; `4` kill-switch, `0` unlimited).
/// Live RX 6950 XT benchmark (292 BLAS refits + 6 TLAS builds, driver 32.0.21045.35002): `32` cuts `-853.7 us` (-59.4%)
/// with `8 us` p95 variance and `0` TDRs across 25–50 consecutive frames.
const RDNA2_AT_ONCE_DEFAULT: usize = 32;
/// Steady driving batch threshold on RDNA 2 (`<= 48` builds/frame, covering normal city driving `13–30`
/// BLAS builds+updates/frame without triggering chunk serialization): keeps `at_once = 32` + narrow barrier.
pub(super) const RDNA2_MED_BURST_THRESHOLD: usize = 48;
/// Medium streaming burst concurrent cap on RDNA 2 (`49..=96` builds/frame) with narrow RTAS barriers.
pub(super) const RDNA2_MED_BURST_AT_ONCE: usize = 12;
/// World-load / teleport mega-burst threshold on RDNA 2 (`> 96` builds/frame, e.g. 100–1,364 BLAS teleport/initial
/// streaming spikes): drops to [`RDNA2_BURST_AT_ONCE`] (`4`) with full `SYNC_ALL` barriers, matching VODKA / Darner `667a533f`.
pub(super) const RDNA2_BURST_THRESHOLD: usize = 96;
/// Burst-safe concurrent RTAS build cap on AMD RDNA 2 when `batch.builds.len() > RDNA2_BURST_THRESHOLD` and `DARNER_RT_AT_ONCE` is unset.
pub(super) const RDNA2_BURST_AT_ONCE: usize = 4;

/// Since the start.
#[derive(Default)]
pub(crate) struct Counts {
    pub(super) built: AtomicU64,
    pub(super) updated: AtomicU64,
    /// Those the engine wanted brought up to date, but there was nothing the same to start from.
    pub(super) anew: AtomicU64,
    pub(super) of_files: AtomicU64,
    pub(super) of_instances: AtomicU64,
    pub(super) instances: AtomicU64,
    pub(super) made_small: AtomicU64,
    pub(super) unpacked: AtomicU64,
    pub(super) triangles: AtomicU64,
    /// Sizes the engine asked for; memory it took and gave back; what there was none for.
    asked: AtomicU64,
    /// Structures built to be traced fast where the engine did not ask for that ([`Rays::chosen`]).
    faster: AtomicU64,
    taken: AtomicU64,
    given_back: AtomicU64,
    refused: AtomicU64,
    /// The most bytes that were ever kept for the sake of structures of instances older than what went.
    held: AtomicU64,
    /// Programs that were given one that has memory, but was never built: they get the one with nothing in it.
    pub(super) early: AtomicU64,
    /// `GetRaytracingAccelerationStructurePrebuildInfo` driver calls eliminated via [`Built::update_scratch`].
    pub(super) prebuild_saved: AtomicU64,
    /// Persistent `Step::Triangles` unpacked-index cache hits, populates (misses), and stamp invalidations.
    pub(super) tri_cache_hits: AtomicU64,
    pub(super) tri_cache_misses: AtomicU64,
    pub(super) tri_cache_invalidated: AtomicU64,
    /// `Step::Positions` dispatches collapsed via `Step::PositionsBatch` mega-dispatches.
    pub(super) positions_batched: AtomicU64,
}

/// See the module.
pub(crate) struct Rays {
    device: ID3D12Device5,
    structures: Field,
    /// The structures' addresses reserved in the process address space so streamed engine buffers cannot collide with them ([`numbers`]).
    _numbers: Option<Numbers>,
    /// Where the triangles of a structure's geometry are kept, and for one of instances where each instance's are.
    pool: Field,
    /// For every [`ALIGN`] bytes of the structures' memory: where in the pool the triangles of the one that begins there are.
    /// The card itself writes that behind the build ([`Self::word`]), so that no structure of instances is ever built with one that is not there yet.
    places: Mapped,
    placed: Mutex<Later>,
    /// By their places. Each belongs to whoever took it, until it is given back.
    taken: Mutex<HashMap<u64, Taken>>,
    /// Structures given back whose `places` entries stay live for [`Self::fades`] frames so in-flight instance lists do not pop out. (Locked after `taken`.)
    fading: Mutex<Vec<(u64, u64, Taken)>>,
    fades: u64,
    /// Backing memory held past `field::FRAMES` while recently-traced older TLASes may still reference it (up to [`Self::held_cap`]). (Locked after `taken`.)
    held_structures: Mutex<VecDeque<HeldStructure>>,
    held_pool: Mutex<VecDeque<HeldPool>>,
    /// Maximum zombie BLAS/pool bytes held for older active TLASes before retiring the oldest TLAS.
    held_cap: u64,
    /// True when `DARNER_PC_RAYS_HELD_MIB` explicitly pinned [`Self::held_cap`].
    held_override: bool,
    /// The stretch the engine deals out by itself.
    dealt: Mutex<Vec<(u64, u64)>>,
    pub(super) signature: ID3D12RootSignature,
    programs: [ID3D12PipelineState; 5],
    /// Base GPU VA of `tri_cache`'s single buffer (`0` until lazily allocated), and its byte capacity (`0` if disabled).
    tri_cache_va: AtomicU64,
    tri_cache_cap: u64,
    /// A structure with no instances, for programs whose own is not there.
    pub(super) nothing: u64,
    /// The bytes a structure without geometry takes.
    pub(super) least: u64,
    /// Structures are built (else rays hit nothing: [`super::light::rays`]).
    on: bool,
    /// Flags a structure is not brought up to date with, though it was built with them.
    not_again: u32,
    /// One of AMD's cards: see [`Self::may_be_updated`] and [`Self::at_once`].
    radeon: Option<Radeon>,
    /// Optional `DARNER_RT_AT_ONCE` override for [`Self::at_once`].
    at_once_env: Option<Option<usize>>,
    /// `DARNER_RT_FULL_BARRIER=1`: force full `SYNC_ALL` between `at_once` chunks instead of narrow RTAS build barrier.
    full_chunk_barrier: bool,
    /// Persistent LRU pool caching immutable unpacked `Step::Triangles` index buffers across BLAS refits.
    tri_cache: Mutex<TriCache>,
    /// `DARNER_RT_PREFER_STATIC_TRACE` (default ON; `0` leaves title flags): static BLASes built for fast trace if size fits ([`chosen`]).
    fast: bool,
    /// `DARNER_RT_PREFER_DYNAMIC_TRACE` (default ON; `0` leaves title flags): fresh dynamic (`ALLOW_UPDATE`) BLASes upgraded to `ALLOW_UPDATE | FAST_TRACE` when result fits in `room` and driver reports valid `UpdateScratchDataSizeInBytes`.
    fast_dynamic: bool,
    /// Work that traces an unbuilt/invalid structure is left out rather than tracing [`Self::nothing`] (default ON on AMD; `DARNER_PC_RENDER_RAYS_WAIT=0|1`).
    /// (Ported from Macko/hustler-amd / Fidelity, GPL-3.0-or-later.)
    waits: AtomicBool,
    frame: AtomicU64,
    old: Mutex<Vec<(u64, ID3D12Resource)>>,
    /// What became of each structure, if somebody looks at them ([`super::listing::follows_rays`]): when, what, its address, and a number.
    past: Mutex<Vec<(u64, &'static str, u64, u64)>>,
    /// Most recently built top-level acceleration structure GPU VA (cleared when freed; `0` if none).
    last_top_va: AtomicU64,
    pub(super) counts: Counts,
}

// SAFETY: D3D12 objects are free-threaded; the rest is atomics and mutexes.
unsafe impl Send for Rays {}
// SAFETY: as above.
unsafe impl Sync for Rays {}

/// What reads and writes structures, and what builds them, waits for what did before.
/// (`SyncBefore = ALL` ensures prior raytrace reads and `WriteBufferImmediate` writes finish before subsequent builds on AMD; Macko/hustler-amd Beta 4, GPL-3.0-or-later.)
pub(super) fn barrier(list: &ID3D12GraphicsCommandList7) {
    let structures = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_ALL,
        SyncAfter: D3D12_BARRIER_SYNC_ALL,
        AccessBefore: D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ,
        AccessAfter: D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ,
    };
    let memory = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_ALL,
        SyncAfter: D3D12_BARRIER_SYNC_ALL,
        AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
        AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
    };
    let all = [memory, structures];
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: all.len() as u32,
        Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: all.as_ptr() },
    };
    // SAFETY: a list of the caller's; the barriers live for the call.
    unsafe { list.Barrier(&[group]) };
}

/// Narrow intra-batch barrier between `at_once` chunks of [`ID3D12GraphicsCommandList4::BuildRaytracingAccelerationStructure`].
/// Drains the previous chunk's BVH builder waves on RDNA 2 without emitting a GPU-wide `SYNC_ALL` + `ACCESS_COMMON`
/// flush of graphics ROP, color, and depth caches (preserving full `SYNC_ALL` via `DARNER_RT_FULL_BARRIER=1`).
pub(super) fn build_barrier(list: &ID3D12GraphicsCommandList7) {
    let build = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE,
        SyncAfter: D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE,
        AccessBefore: D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ,
        AccessAfter: D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ,
    };
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &build },
    };
    // SAFETY: a list of the caller's; the barrier lives for the call.
    unsafe { list.Barrier(&[group]) };
}

/// Narrow barrier after `batch.unpacking` (`Step::Triangles`/`Corners`/`Instances` UAV writes -> `Step::Positions` & `BuildRTAS`).
pub(super) fn unpack_barrier(list: &ID3D12GraphicsCommandList7) {
    let b = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
        SyncAfter: D3D12_BARRIER_SYNC_COMPUTE_SHADING | D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE,
        AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        AccessAfter: D3D12_BARRIER_ACCESS_SHADER_RESOURCE
            | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS
            | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ,
    };
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &b },
    };
    // SAFETY: a list of the caller's; the barrier lives for the call.
    unsafe { list.Barrier(&[group]) };
}

/// Barrier between `batch.beside` (`Step::Positions` / `PositionsBatch`) and RTAS builds / subsequent shaders.
/// Syncs `ALL_SHADING` UAV writes into `all.pool()` to both `BUILD_RTAS` and `ALL_SHADING` readers.
pub(super) fn beside_barrier(list: &ID3D12GraphicsCommandList7) {
    let b = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_ALL_SHADING,
        SyncAfter: D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE | D3D12_BARRIER_SYNC_ALL_SHADING,
        AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        AccessAfter: D3D12_BARRIER_ACCESS_SHADER_RESOURCE
            | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS
            | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ
            | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE,
    };
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &b },
    };
    // SAFETY: a list of the caller's; the barrier lives for the call.
    unsafe { list.Barrier(&[group]) };
}

/// Single AMD-safe post-build barrier emitted behind `WriteBufferImmediate(MARKER_OUT)` to make built/compacted AS +
/// `places` words + `Step::Positions` pool writes + compacted-size postbuild info visible to all subsequent work.
/// Uses `SYNC_ALL` so AMD `WriteBufferImmediate` + prior RTAS/compute writes can never race with subsequent TLAS builds,
/// while preserving `DARNER_RT_AT_ONCE=32` and narrow `build_barrier` between chunks.
pub(super) fn post_build_barrier(list: &ID3D12GraphicsCommandList7) {
    barrier(list);
}

/// Narrow barrier after 8-byte compacted-size `CopyBufferRegion`.
pub(super) fn post_copy_barrier(list: &ID3D12GraphicsCommandList7) {
    let b = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_COPY,
        SyncAfter: D3D12_BARRIER_SYNC_ALL_SHADING | D3D12_BARRIER_SYNC_COPY,
        AccessBefore: D3D12_BARRIER_ACCESS_COPY_DEST,
        AccessAfter: D3D12_BARRIER_ACCESS_SHADER_RESOURCE | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS | D3D12_BARRIER_ACCESS_COPY_SOURCE,
    };
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &b },
    };
    // SAFETY: a list of the caller's; the barrier lives for the call.
    unsafe { list.Barrier(&[group]) };
}

/// The API's description of a build's inputs. (`descriptions` has to live as long as it is used.)
pub(super) fn inputs(kind: u32, flags: u32, count: u32, instances: u64, descriptions: &[D3D12_RAYTRACING_GEOMETRY_DESC]) -> D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE(kind as i32),
        Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS(flags as i32),
        NumDescs: count,
        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
        Anonymous: if kind == TOP {
            D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { InstanceDescs: instances }
        } else {
            D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { pGeometryDescs: descriptions.as_ptr() }
        },
    }
}

/// How much a structure takes, a build's own notes, and an update's: what the driver says (nothing, if it does not take the description).
fn says(device: &ID3D12Device5, inputs: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS) -> [u64; 3] {
    let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
    // SAFETY: a description that lives for the call, and our own answer.
    unsafe { device.GetRaytracingAccelerationStructurePrebuildInfo(inputs, &mut info) };
    [info.ResultDataMaxSizeInBytes, info.ScratchDataSizeInBytes, info.UpdateScratchDataSizeInBytes]
}

/// The same, as memory is dealt out.
fn ask(device: &ID3D12Device5, inputs: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS) -> [u64; 3] {
    rounded(says(device, inputs))
}

fn rounded(sizes: [u64; 3]) -> [u64; 3] {
    sizes.map(|n| n.max(1).next_multiple_of(ALIGN))
}

/// The flags a structure of triangles that stays as it is gets built with, and what it takes then (`takes`: the driver's answer for flags). Rays go
/// through it in every frame, so it is built to be traced fast where the engine did not ask for that, if it takes no more than what the engine was
/// told and has taken memory for. (Ported from Macko/hustler-amd Beta 4 / Fidelity `b79aa59`, GPL-3.0-or-later.)
#[cfg(test)]
fn chosen(flags: u32, takes: impl Fn(u32) -> [u64; 3]) -> (u32, [u64; 3]) {
    let own = takes(flags);
    let fast = flags & !FAST_BUILD | FAST_TRACE;
    if flags & ALLOW_UPDATE != 0 || fast == flags || own[0] == 0 {
        return (flags, own);
    }
    let other = takes(fast);
    if other[0] == 0 || other[0] > own[0] { (flags, own) } else { (fast, other) }
}

/// Like [`chosen`], but checks `FAST_TRACE` first against the already-allocated `room` (`job.to`'s capacity) so
/// BLAS builds that fit in `room` pay **1** `GetRaytracingAccelerationStructurePrebuildInfo` call instead of 2!
/// When `allow_dynamic` is `true`, fresh dynamic (`ALLOW_UPDATE`) BLASes are also upgraded to
/// `ALLOW_UPDATE | FAST_TRACE` (strictly preserving `ALLOW_UPDATE` and `ALLOW_COMPACTION`) provided the result
/// fits in `room` and the driver returns non-zero `UpdateScratchDataSizeInBytes` (`other[2] != 0`).
fn chosen_for_room_with_dynamic(flags: u32, room: u64, allow_dynamic: bool, mut takes: impl FnMut(u32) -> [u64; 3]) -> (u32, [u64; 3]) {
    let fast = (flags & !FAST_BUILD) | FAST_TRACE;
    let is_dynamic = flags & ALLOW_UPDATE != 0;
    if (!is_dynamic || allow_dynamic) && fast != flags && room != 0 {
        let other = takes(fast);
        let update_ok = !is_dynamic || other[2] != 0;
        if other[0] != 0 && other[0].next_multiple_of(ALIGN) <= room && update_ok {
            return (fast, other);
        }
    }
    (flags, takes(flags))
}

#[cfg(test)]
fn chosen_for_room(flags: u32, room: u64, takes: impl FnMut(u32) -> [u64; 3]) -> (u32, [u64; 3]) {
    chosen_for_room_with_dynamic(flags, room, false, takes)
}

/// A buffer of the card's own memory that builds work in: programs of ours and the builder read some of it and write some at the same time.
/// (It is made without a state for the whole of it, which would be one or the other.)
pub(super) fn own_buffer(device: &ID3D12Device, bytes: u64) -> Result<ID3D12Resource, String> {
    let desc = D3D12_RESOURCE_DESC1 {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let properties = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let device: ID3D12Device10 = device.cast().map_err(err("the device is no ID3D12Device10"))?;
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: a plain creation.
    unsafe { device.CreateCommittedResource3(&properties, D3D12_HEAP_FLAG_NONE, &desc, D3D12_BARRIER_LAYOUT_UNDEFINED, None, None, None, &mut made) }
        .map_err(err("a buffer for builds"))?;
    let made = made.ok_or("no buffer for builds")?;
    // SAFETY: a name for whoever looks at a capture.
    let _ = unsafe { made.SetName(w!("the builds' bench")) };
    Ok(made)
}

impl Rays {
    /// `mapper`: who puts memory behind the structures' addresses.
    pub(crate) fn new(device: &ID3D12Device, mapper: &Arc<Mapper>) -> Result<Rays, String> {
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
        // SAFETY: a plain query into our own structure.
        unsafe { device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS5, (&raw mut options).cast(), size_of_val(&options) as u32) }.map_err(err("options 5"))?;
        if options.RaytracingTier.0 < D3D12_RAYTRACING_TIER_1_1.0 {
            return Err("this card traces no rays out of ordinary programs (DXR 1.1), which the game's light needs".into());
        }
        let own: ID3D12Device5 = device.cast().map_err(err("the device's ray tracing"))?;
        // SAFETY: plain creations; programs of ours, whose root signature stands in each of them.
        let (queue, signature, programs) = unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .map_err(err("the structures' queue"))?;
            let signature: ID3D12RootSignature = device.CreateRootSignature(0, CODE[0]).map_err(err("the builds' root signature"))?;
            let make = |code: &[u8]| {
                let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::ManuallyDrop::new(Some(signature.clone())),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                };
                let made = device.CreateComputePipelineState::<ID3D12PipelineState>(&desc);
                std::mem::ManuallyDrop::drop(&mut desc.pRootSignature);
                made.map_err(err("a program for builds"))
            };
            (queue, signature.clone(), [make(CODE[0])?, make(CODE[1])?, make(CODE[2])?, make(CODE[3])?, make(CODE[4])?])
        };
        let (structures, numbers) = numbers::apart(SPAN, || Field::new(device, mapper, SPAN, true), |field| field.va)?;
        tracing::info!("PC renderer: structures for rays lie at {:#x} on, where the game {}", structures.va, if numbers.is_some() { "gets no memory" } else { "may have some" });
        let pool = Field::new(device, mapper, POOL, false)?;
        let places = Mapped::new(device, SPAN / ALIGN * 4)?;
        // SAFETY: the whole mapping, which is ours.
        unsafe { std::ptr::write_bytes(places.cpu as *mut u8, 0xff, places.bytes as usize) };
        let least = ask(&own, &inputs(BOTTOM, FAST_TRACE, 0, 0, &[]))[0];
        let nothing = empty(device, &own, &queue, &structures, mapper)?;
        // (The first of the pool is nobody's and stays noughts: where a program is led there, no triangle is found.)
        pool.take(ALIGN)?;
        let fast = prefer_static_trace(std::env::var("DARNER_RT_PREFER_STATIC_TRACE").ok().as_deref());
        let fast_dynamic = prefer_dynamic_trace(std::env::var("DARNER_RT_PREFER_DYNAMIC_TRACE").ok().as_deref());
        let fades = fades_for(std::env::var("DARNER_PC_RAYS_FADE").ok().as_deref());
        let vram = super::card::get().map_or_else(|| dedicated_memory(device), |c| c.memory);
        let held_env = std::env::var("DARNER_PC_RAYS_HELD_MIB").ok();
        let held_override = held_env.as_deref().and_then(parse_held_mib).is_some();
        let held_cap = held_limit_for(vram, super::card::short(), held_env.as_deref());
        let at_once_env = at_once_override(std::env::var("DARNER_RT_AT_ONCE").ok().as_deref());
        let full_chunk_barrier = full_chunk_barrier_for(std::env::var("DARNER_RT_FULL_BARRIER").ok().as_deref());
        let tri_cache_cap = tri_cache_cap_for(
            super::card::short(),
            std::env::var("DARNER_RT_INDEX_CACHE").ok().as_deref(),
            std::env::var("DARNER_RT_INDEX_CACHE_MIB").ok().as_deref(),
        );
        let radeon = super::card::radeon();
        let at_once = at_once_env.unwrap_or_else(|| (radeon == Some(Radeon::Rdna2)).then_some(RDNA2_AT_ONCE_DEFAULT));
        tracing::info!(
            "PC renderer: rays static FAST_TRACE={}, dynamic FAST_TRACE={}, fade={} frames, held={} MiB (vram={} MiB), at_once={at_once:?}, chunk_barrier={}, tri_cache={} MiB",
            if fast { "on" } else { "off" },
            if fast_dynamic { "on" } else { "off" },
            fades,
            held_cap >> 20,
            vram >> 20,
            if full_chunk_barrier { "full" } else { "narrow" },
            tri_cache_cap >> 20,
        );
        Ok(Rays {
            device: own,
            nothing,
            least,
            on: super::light::rays(),
            not_again: if maker(device) == NVIDIA { ALLOW_COMPACTION } else { 0 },
            radeon,
            at_once_env,
            full_chunk_barrier,
            tri_cache: Mutex::new(TriCache::new(tri_cache_cap)),
            fast,
            fast_dynamic,
            waits: AtomicBool::new(waits_for(maker(device), std::env::var("DARNER_PC_RENDER_RAYS_WAIT").ok().as_deref())),
            structures,
            _numbers: numbers,
            pool,
            places,
            placed: Mutex::default(),
            taken: Mutex::default(),
            fading: Mutex::default(),
            fades,
            held_structures: Mutex::default(),
            held_pool: Mutex::default(),
            held_cap,
            held_override,
            dealt: Mutex::default(),
            signature,
            programs,
            tri_cache_va: AtomicU64::new(0),
            tri_cache_cap,
            frame: AtomicU64::new(0),
            old: Mutex::default(),
            past: Mutex::default(),
            last_top_va: AtomicU64::new(0),
            counts: Counts::default(),
        })
    }

    /// Structures are built.
    pub(super) fn on(&self) -> bool {
        self.on
    }

    /// GPU VA of the most recently built live top-level acceleration structure (`0` if none or freed).
    #[inline]
    pub(crate) fn near_tlas_va(&self) -> u64 {
        self.last_top_va.load(Relaxed)
    }

    /// Work that traces a structure nobody has built yet is left out until it is there. Else it is given [`Self::nothing`], which rays hit nothing
    /// in: on Radeon cards some of the title's programs (e.g. `Primary_GatherVBuffer_WithFar`) never come back from that, and the card is lost.
    /// Always `false` when ray tracing is off (`!self.on`), so `DARNER_PC_RENDER_RAYS=0` still runs lighting/GI passes against [`Self::nothing`] +
    /// fallback estimation instead of skipping them.
    /// (Ported from Macko/hustler-amd / Fidelity, GPL-3.0-or-later.)
    pub(super) fn waits(&self) -> bool {
        self.on && self.waits.load(Relaxed)
    }

    /// Whether a structure built with the flags `was` may be brought up to date with `now`, by its card. On AMD's a structure of instances is built
    /// anew instead (the update can stop the card for good), and any other whose smaller copy is wanted now and was not then, or the other way
    /// round. (From VODKA / Darner `667a533f`, GPL-3.0-or-later: VGLALALA and iceboerg00.)
    pub(super) fn may_be_updated(&self, top: bool, was: u32, now: u32) -> bool {
        self.radeon.is_none() || !top && (was ^ now) & ALLOW_COMPACTION == 0
    }

    /// So many builds run beside each other at the most, if there is a limit. RX 6000 cards default to `32`
    /// (`-853.7 us` / `-59.4%` vs `4` on RX 6950 XT with `0` TDRs). Override via `DARNER_RT_AT_ONCE=<n>` (`4` legacy, `0` = unlimited).
    /// (Origin: VODKA / Darner `667a533f`, GPL-3.0-or-later; Wave 8 RX 6950 XT tuned.)
    pub(super) fn at_once(&self) -> Option<usize> {
        self.at_once_env.unwrap_or_else(|| (self.radeon == Some(Radeon::Rdna2)).then_some(RDNA2_AT_ONCE_DEFAULT))
    }

    /// Whether `at_once` chunk barriers and RT batch barriers use narrow RTAS sync scopes (default) or full `SYNC_ALL` (`DARNER_RT_FULL_BARRIER=1`).
    pub(super) fn narrow_chunk_barrier(&self) -> bool {
        !self.full_chunk_barrier
    }

    /// Returns `(at_once, narrow_chunk_barrier)` for a batch of `builds` RTAS builds:
    /// - Steady driving (`builds <= 48`), non-RDNA2, or explicit `DARNER_RT_AT_ONCE`:
    ///   preserves [`Self::at_once`] (`32` on RDNA 2) and [`Self::narrow_chunk_barrier`] (eliminates the
    ///   Wave 27.3 `> 8` city-driving cliff where 26–28 BLAS/frame serialized ACE to `21 ms`).
    /// - Medium streaming burst (`49..=96` builds on RDNA 2): bounds concurrency to `12` with narrow RTAS barriers.
    /// - Massive world-load / teleport burst (`> 96` builds on RDNA 2, e.g. 1,364-BLAS streaming spike):
    ///   throttles `at_once` to `Some(4)` and forces full [`barrier`] (`SYNC_ALL`), preserving 100% teleport safety.
    pub(super) fn batch_pacing(&self, builds: usize) -> (Option<usize>, bool) {
        if self.at_once_env.is_none() && self.radeon == Some(Radeon::Rdna2) {
            if builds > RDNA2_BURST_THRESHOLD {
                return (Some(RDNA2_BURST_AT_ONCE), false);
            }
            if builds > RDNA2_MED_BURST_THRESHOLD {
                return (Some(RDNA2_MED_BURST_AT_ONCE), self.narrow_chunk_barrier());
            }
        }
        (self.at_once(), self.narrow_chunk_barrier())
    }

    /// Queries or reserves a slot in the persistent unpacked `Step::Triangles` index cache.
    pub(super) fn tri_cache_lookup(&self, key: TriKey, stamp: Option<u64>, bytes: u64, can_populate: bool) -> TriLookup {
        let now = self.frame.load(Relaxed);
        let device: ID3D12Device = self.device.clone().into();
        let mut cache = self.tri_cache.lock().unwrap_or_else(|e| e.into_inner());
        let res = cache.lookup_or_reserve(&device, key, stamp, bytes, now, can_populate, &self.counts);
        if let Some((_, va)) = cache.buffer
            && self.tri_cache_va.load(Relaxed) == 0
        {
            self.tri_cache_va.store(va, Relaxed);
        }
        res
    }

    /// Rolls back [`TriLookup::Populate`] reservations when an ACE build list fails to submit/stage.
    pub(super) fn tri_cache_abort(&self, populated: &[(TriKey, u64)]) {
        if populated.is_empty() {
            return;
        }
        let mut cache = self.tri_cache.lock().unwrap_or_else(|e| e.into_inner());
        for &(key, va) in populated {
            cache.abort_populate(key, va);
        }
    }

    /// Base GPU VA and byte capacity of the persistent `TriCache` buffer (`None` until allocated).
    #[inline]
    pub(super) fn tri_cache_range(&self) -> Option<(u64, u64)> {
        let va = self.tri_cache_va.load(Relaxed);
        (va != 0 && self.tri_cache_cap != 0).then_some((va, self.tri_cache_cap))
    }

    /// The flags a structure built with `flags` is brought up to date with.
    pub(super) fn again(&self, flags: u32) -> u32 {
        flags & !self.not_again | PERFORM_UPDATE
    }

    pub(super) fn program(&self, which: Program) -> &ID3D12PipelineState {
        &self.programs[which as usize]
    }

    fn taken(&self) -> MutexGuard<'_, HashMap<u64, Taken>> {
        self.taken.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The card's address of the pool, and what programs that look instances up in it want to know of the structures' memory.
    pub(super) fn pool(&self) -> u64 {
        self.pool.va
    }
    pub(super) fn places(&self) -> (u64, [u32; 3]) {
        (self.places.va, [self.structures.va as u32, (self.structures.va >> 32) as u32, (SPAN / ALIGN) as u32])
    }

    /// An address lies in the structures' memory.
    pub(crate) fn holds(&self, at: u64) -> bool {
        at.wrapping_sub(self.structures.va) < SPAN
    }

    // -----------------------------------------------------------------------
    // What the engine asks.
    // -----------------------------------------------------------------------

    /// How big a structure gets that is built with these flags, as the driver says it.
    fn says(&self, of: &Inputs, flags: u32, geometries: &[Geometry]) -> [u64; 3] {
        self.counts.asked.fetch_add(1, Relaxed);
        // (The builder looks whether an address is there, not where it is.)
        let there = |address: u64| if address != 0 { ALIGN } else { 0 };
        let all: Vec<_> = geometries.iter().map(|g| g.for_card([there(g.transform()), if g.counts().0 != 0 { ALIGN } else { 0 }, ALIGN])).collect();
        says(&self.device, &inputs(of.kind, flags, if of.kind == TOP { of.count } else { all.len() as u32 }, ALIGN, &all))
    }

    /// How big a structure gets.
    pub(super) fn sizes(&self, of: &Inputs, geometries: &[Geometry]) -> [u64; 3] {
        rounded(self.says(of, of.wanted(), geometries))
    }

    /// The flags a structure is built with, and how big it gets: never bigger than `room` (single `PrebuildInfo` call when `FAST_TRACE` fits!).
    pub(super) fn chosen_in(&self, of: &Inputs, geometries: &[Geometry], room: u64) -> (u32, [u64; 3]) {
        let flags = of.wanted();
        let is_dynamic = flags & ALLOW_UPDATE != 0;
        let want_upgrade = if is_dynamic { self.fast_dynamic } else { self.fast };
        if !want_upgrade || of.kind == TOP || geometries.is_empty() || of.flags & PERFORM_UPDATE != 0 {
            return (flags, self.sizes(of, geometries));
        }
        let (flags, sizes) = chosen_for_room_with_dynamic(flags, room, self.fast_dynamic, |flags| self.says(of, flags, geometries));
        if flags != of.wanted() {
            self.counts.faster.fetch_add(1, Relaxed);
        }
        (flags, rounded(sizes))
    }

    /// The same for a description of the engine's. Where none are built those of geometry take nothing: that is the engine's own word for none, and it
    /// takes no memory and builds nothing then.
    ///
    /// # Safety
    /// It and its geometries are alive for the call.
    pub(crate) unsafe fn sizes_of(&self, description: usize) -> [u64; 3] {
        // SAFETY: the caller's.
        unsafe {
            let of = get::<Inputs>(description);
            if !self.on && of.kind != TOP {
                return [0; 3];
            }
            self.sizes(&of, &of.geometries())
        }
    }

    /// Memory for a structure: its address.
    pub(crate) fn take(&self, bytes: u64) -> Option<u64> {
        match self.structures.take(bytes) {
            Ok(at) => {
                self.counts.taken.fetch_add(1, Relaxed);
                self.notes("taken", at, bytes);
                self.taken().insert(at, Taken { len: bytes, ..Default::default() });
                Some(self.structures.va + at)
            }
            Err(_) => {
                self.counts.refused.fetch_add(1, Relaxed);
                None
            }
        }
    }

    /// A stretch the engine deals out by itself: memory comes behind the pieces.
    pub(crate) fn take_stretch(&self, bytes: u64) -> Option<u64> {
        let at = self.structures.take_bare(bytes)?;
        self.dealt.lock().unwrap_or_else(|e| e.into_inner()).push((at, bytes));
        Some(self.structures.va + at)
    }

    /// The engine dealt out a piece of its stretch. `false`: there is no memory for it.
    pub(crate) fn piece(&self, address: u64, bytes: u64) -> bool {
        if !self.holds(address) || bytes == 0 {
            return false;
        }
        let at = address - self.structures.va;
        if self.structures.back(at, bytes).is_err() {
            self.counts.refused.fetch_add(1, Relaxed);
            return false;
        }
        self.counts.taken.fetch_add(1, Relaxed);
        self.notes("dealt out", at, bytes);
        // Any previously freed stretch piece overlapping this newly dealt range must stop fading immediately.
        self.fade(|_, from, long| from < at + bytes && at < from + long);
        let before = self.taken().insert(at, Taken { len: bytes, dealt: true, ..Default::default() });
        // (One that began there and that nobody told us the end of.)
        if let Some(t) = before {
            self.leaves(at, &t, self.frame.load(Relaxed));
        }
        true
    }

    /// The engine gives an address back (`why`: for whoever looks at it later). `true`: it was ours to deal out, and nobody else has to hear
    /// of it.
    pub(crate) fn given_back(&self, address: u64, why: &'static str) -> bool {
        if !self.holds(address) {
            return false;
        }
        let at = address - self.structures.va;
        self.notes(why, at, 0);
        let now = self.frame.load(Relaxed);
        // (The first piece of a stretch begins where the stretch does. The engine gives the stretch back when nothing of it is used.)
        let gone = self.taken().remove(&at);
        if let Some(t) = gone {
            let _ = self.last_top_va.compare_exchange(address, 0, Relaxed, Relaxed);
            self.leaves(at, &t, now);
            return !t.dealt;
        }
        let mut stretches = self.dealt.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = stretches.iter().position(|s| s.0 == at) {
            let (at, bytes) = stretches.swap_remove(i);
            let cur = self.last_top_va.load(Relaxed);
            if cur >= self.structures.va + at && cur < self.structures.va + at + bytes {
                let _ = self.last_top_va.compare_exchange(cur, 0, Relaxed, Relaxed);
            }
            let left: Vec<_> = self.taken().extract_if(|a, _| (at..at + bytes).contains(a)).collect();
            left.iter().for_each(|(at, t)| self.leaves(*at, t, now));
            // End any fading pieces inside this released stretch immediately before holding the bare VA stretch.
            self.fade(|_, from, _| (at..at + bytes).contains(&from));
            // Hold the bare address stretch behind the same `until` / `field::FRAMES` retirement boundary as
            // `held_structures` so its VA range cannot be recycled while an older in-flight TLAS may still reference it.
            self.held_structures.lock().unwrap_or_else(|e| e.into_inner()).push_back(HeldStructure { since: now, at, len: bytes, kind: LeaveKind::Bare });
            return true;
        }
        // (A piece nobody told us of is the engine's own to give back.)
        !stretches.iter().any(|&(from, bytes)| (from..from + bytes).contains(&at))
    }

    fn notes(&self, what: &'static str, at: u64, number: u64) {
        if super::listing::follows_rays() {
            self.past.lock().unwrap_or_else(|e| e.into_inner()).push((self.frame.load(Relaxed), what, at, number));
        }
    }

    /// What became of each structure, a line each: the frame, what, its address, and a number (bytes, an entry, flags, or another address).
    pub(super) fn past(&self) -> String {
        let all = self.past.lock().unwrap_or_else(|e| e.into_inner());
        let mut text = format!("now {}\n", self.frame.load(Relaxed));
        all.iter().for_each(|(frame, what, at, number)| text.push_str(&format!("{frame} {what} {:#x} {number:#x}\n", self.structures.va + at)));
        text
    }

    fn leaves(&self, at: u64, t: &Taken, now: u64) {
        if t.says.is_some() && self.fades > 0 {
            self.fading.lock().unwrap_or_else(|e| e.into_inner()).push((now, at, *t));
        } else {
            self.goes(at, t, now);
        }
    }

    /// Retires fading structures matched by `chosen` at the current frame. (Never call while holding `taken`.)
    fn fade(&self, chosen: impl Fn(u64, u64, u64) -> bool) {
        let gone: Vec<_> = self.fading.lock().unwrap_or_else(|e| e.into_inner()).extract_if(.., |&mut (since, at, t)| chosen(since, at, t.len)).collect();
        let now = self.frame.load(Relaxed);
        gone.iter().for_each(|(_, at, t)| self.goes(*at, t, now));
    }

    fn goes(&self, at: u64, t: &Taken, now: u64) {
        self.counts.given_back.fetch_add(1, Relaxed);
        // Mark this BLAS slot as NOWHERE in `places` so no newly built TLAS can embed a freed BLAS whose backing memory will be
        // reclaimed once `until` advances past `now` (prevents BLAS use-after-free TDR on AMD; Macko/hustler-amd / Fidelity, GPL-3.0-or-later).
        // Backing memory in `structures` and `pool` stays held in `held_structures` / `held_pool` while any recently-traced older TLAS may still reference it.
        let entry = (at / ALIGN) as u32;
        self.places.put(entry, NOWHERE);
        self.placed.lock().unwrap_or_else(|e| e.into_inner()).push(now, entry);
        if let Some((place, bytes)) = t.beside {
            self.held_pool.lock().unwrap_or_else(|e| e.into_inner()).push_back(HeldPool { since: now, place, bytes });
        }
        let kind = if t.dealt { LeaveKind::Memory } else { LeaveKind::Whole };
        self.held_structures.lock().unwrap_or_else(|e| e.into_inner()).push_back(HeldStructure { since: now, at, len: t.len, kind });
    }

    // -----------------------------------------------------------------------
    // What the recorder does.
    // -----------------------------------------------------------------------

    /// How much memory a structure's address has, and what was built there.
    pub(super) fn at(&self, address: u64) -> Option<(u64, Option<Built>)> {
        if !self.holds(address) {
            return None;
        }
        self.taken().get(&(address - self.structures.va)).map(|t| (t.len, t.built))
    }

    /// Rays are sent through the structure of instances at an address by a list that is recorded now. Whether they may be: something was built there, it is one
    /// of instances (the engine's table may name an address where a BLAS has come to lie since), and what it names is still there. Otherwise an AMD card may
    /// never come back from it. Second tuple value on `Err` is `true` when the address has taken memory that simply has not been built yet (`counts.early`).
    /// (Ported from Macko/hustler-amd Beta 4 / Fidelity, GPL-3.0-or-later.)
    pub(super) fn traced(&self, address: u64) -> Result<(), (&'static str, bool)> {
        if !self.holds(address) {
            return Err(("a structure for rays where none has memory", false));
        }
        let now = self.frame.load(Relaxed);
        let mut taken = self.taken();
        let Some(t) = taken.get_mut(&(address - self.structures.va)) else {
            return Err(("a structure for rays where none has memory", false));
        };
        if t.built.is_none() {
            return Err(("a structure for rays that was not built", true));
        }
        t.top.ok_or(("a structure for rays where one of triangles has come to lie", false))?;
        if t.past {
            return Err(("a structure for rays that is older than what went", false));
        }
        t.traced = Some(now);
        Ok(())
    }

    /// The frame from which on nothing goes that was given back: a structure of instances was built then, and rays went through it lately, which may name it.
    /// (Lately among the frames that sent any: a menu, the map and a load go on for long without, and the first lists behind one trace what was built before.)
    fn until(taken: &HashMap<u64, Taken>) -> u64 {
        let last = taken.values().filter_map(|t| t.traced).max();
        let lately = |t: &&Taken| !t.past && t.traced.zip(last).is_some_and(|(traced, last)| traced + LATELY >= last);
        taken.values().filter(lately).filter_map(|t| t.top).min().unwrap_or(u64::MAX)
    }

    /// A structure is built at an address from here on. `beside`: the bytes that are kept beside it, `top`: it is one of instances, of which there may be
    /// some more next time. Returns where they go (or [`NOWHERE`]) and the word the GPU writes via `WriteBufferImmediate` behind the build.
    pub(super) fn built_gpu(&self, address: u64, built: Built, beside: u64, top: bool) -> (u32, Option<Word>) {
        let at = address.wrapping_sub(self.structures.va);
        let now = self.frame.load(Relaxed);
        self.notes("built", at, built.flags.into());
        let mut taken = self.taken();
        let Some(t) = taken.get_mut(&at) else { return (NOWHERE, None) };
        let serves = |have: u64| have >= beside && have <= 2 * beside.next_multiple_of(4096);
        if let Some((place, bytes)) = t.beside.filter(|&(_, bytes)| beside == 0 || !serves(bytes)) {
            self.held_pool.lock().unwrap_or_else(|e| e.into_inner()).push_back(HeldPool { since: now, place, bytes });
            t.beside = None;
        }
        if t.beside.is_none() && beside != 0 {
            let bytes = if top { beside + beside / 4 } else { beside };
            t.beside = self.pool.take(bytes).ok().map(|place| (place, bytes));
        }
        t.built = Some(built);
        (t.top, t.past) = (top.then_some(now), false);
        if top {
            self.last_top_va.store(address, Relaxed);
        }
        let place = t.beside.map(|(place, _)| place as u32);
        // (Nobody is an instance of one of instances.)
        let word = self.word(at, t, (!top).then(|| place.unwrap_or(UNKEPT)), now);
        (place.unwrap_or(NOWHERE), word)
    }

    /// CPU-immediate variant kept for unit tests that inspect `places` without submitting a GPU command list.
    #[cfg(test)]
    pub(super) fn built(&self, address: u64, built: Built, beside: u64, top: bool) -> u32 {
        let (place, word) = self.built_gpu(address, built, beside, top);
        if let Some((dest, value)) = word {
            let entry = ((dest - self.places.va) / 4) as u32;
            self.places.put(entry, value);
        }
        place
    }

    /// What the list of places has for the structure at `at` from its build on that is recorded now: the word for the card to write behind it, if it is
    /// another one than before. Lists are recorded some frames before they run, and in another order. Were it the processor that wrote this, a structure of
    /// instances could be built with one the card has yet to build, and the card may never come back from that.
    fn word(&self, at: u64, t: &mut Taken, says: Option<u32>, now: u64) -> Option<Word> {
        if t.says == says {
            return None;
        }
        t.says = says;
        let entry = (at / ALIGN) as u32;
        let Some(word) = says else {
            self.places.put(entry, NOWHERE);
            return None;
        };
        t.since = now;
        self.placed.lock().unwrap_or_else(|e| e.into_inner()).push(now, entry);
        Some((self.places.va + 4 * u64::from(entry), word))
    }

    /// The card is through with the lists that wrote these entries: they say what they have to. (One may have been given back before its list ran.)
    fn settle(&self, now: u64) {
        let due = self.placed.lock().unwrap_or_else(|e| e.into_inner()).due(now);
        if due.is_empty() {
            return;
        }
        let taken = self.taken();
        let fading = self.fading.lock().unwrap_or_else(|e| e.into_inner());
        for entry in due {
            let at = u64::from(entry) * ALIGN;
            match taken.get(&at) {
                // (A later list does it.)
                Some(t) if t.says.is_some() && t.since + super::field::FRAMES > now => {}
                None if fading.iter().any(|f| f.1 == at) => {}
                t => self.places.put(entry, t.and_then(|t| t.says).unwrap_or(NOWHERE)),
            }
        }
    }

    /// A structure was made smaller: what is kept beside it goes along. Returns the word the GPU has to write behind the compaction copy.
    pub(super) fn made_small_gpu(&self, from: u64, to: u64) -> Option<Word> {
        let [from, to] = [from, to].map(|a| a.wrapping_sub(self.structures.va));
        self.notes("made smaller at", from, self.structures.va + to);
        let mut taken = self.taken();
        let &source = taken.get(&from)?;
        if !taken.contains_key(&to) {
            return None;
        }
        if let Some(t) = taken.get_mut(&from) {
            t.beside = None;
        }
        let now = self.frame.load(Relaxed);
        let t = taken.get_mut(&to)?;
        if let Some((place, bytes)) = t.beside.take() {
            self.held_pool.lock().unwrap_or_else(|e| e.into_inner()).push_back(HeldPool { since: now, place, bytes });
        }
        (t.built, t.beside, t.top) = (source.built.map(|b| Built { small: true, ..b }), source.beside, None);
        self.word(to, t, Some(source.beside.map_or(UNKEPT, |(place, _)| place as u32)), now)
    }

    /// CPU-immediate variant kept for unit tests that inspect `places` without submitting a GPU command list.
    #[cfg(test)]
    pub(super) fn made_small(&self, from: u64, to: u64) {
        if let Some((dest, value)) = self.made_small_gpu(from, to) {
            let entry = ((dest - self.places.va) / 4) as u32;
            self.places.put(entry, value);
        }
    }

    /// For a structure of instances: where in the pool it is said where each one's triangles are.
    pub(super) fn beside(&self, address: u64) -> Option<u64> {
        self.taken().get(&address.wrapping_sub(self.structures.va))?.beside.map(|(place, _)| place)
    }

    /// Attaches the shared hardware-fence [`super::space::GpuEpoch`] watermark to both RTAS backing fields.
    pub(crate) fn attach_gpu_epoch(&self, epoch: Arc<super::space::GpuEpoch>) {
        self.structures.attach_gpu_epoch(epoch.clone());
        self.pool.attach_gpu_epoch(epoch);
    }

    /// A buffer the lists recorded so far still use.
    pub(super) fn no_longer(&self, buffer: ID3D12Resource) {
        self.old.lock().unwrap_or_else(|e| e.into_inner()).push((self.frame.load(Relaxed), buffer));
    }

    pub(super) fn frame(&self) {
        let now = self.frame.fetch_add(1, Relaxed) + 1;
        // Retire fading structures whose `FADES` window has elapsed before checking `until` and `held_structures`.
        self.fade(|since, _, _| since + self.fades <= now);
        {
            let mut taken = self.taken();
            let mut q_s = self.held_structures.lock().unwrap_or_else(|e| e.into_inner());
            let mut q_p = self.held_pool.lock().unwrap_or_else(|e| e.into_inner());
            let mut went = None::<u64>;
            let mut drain_up_to = |until: u64, q_s: &mut VecDeque<HeldStructure>, q_p: &mut VecDeque<HeldPool>| -> u64 {
                while q_s.front().is_some_and(|h| h.since + super::field::FRAMES <= now && h.since < until) {
                    let h = q_s.pop_front().expect("just seen");
                    went = went.max(Some(h.since));
                    match h.kind {
                        LeaveKind::Whole => self.structures.leave(h.at, h.len, h.since),
                        LeaveKind::Memory => self.structures.leave_memory(h.at, h.len, h.since),
                        LeaveKind::Bare => self.structures.leave_bare(h.at, h.len, h.since),
                    }
                }
                while q_p.front().is_some_and(|h| h.since + super::field::FRAMES <= now && h.since < until) {
                    let h = q_p.pop_front().expect("just seen");
                    went = went.max(Some(h.since));
                    self.pool.leave(h.place, h.bytes, h.since);
                }
                let held_s: u64 = q_s
                    .iter()
                    .take_while(|h| h.since + super::field::FRAMES <= now)
                    .filter(|h| h.kind != LeaveKind::Bare)
                    .map(|h| h.len)
                    .sum();
                let held_p: u64 = q_p.iter().take_while(|h| h.since + super::field::FRAMES <= now).map(|h| h.bytes).sum();
                held_s + held_p
            };
            // (Where memory is short, nothing is kept past `field::FRAMES` for older TLASes.)
            let mut until = if super::card::short() { u64::MAX } else { Self::until(&taken) };
            let mut held = drain_up_to(until, &mut q_s, &mut q_p);
            let held_cap = if super::card::short() && !self.held_override { HELD_PRESSURE } else { self.held_cap };
            // Wave 31: When retired RTAS memory exceeds `held_cap`, progressively retire the oldest TLAS(es)
            // and drain immediately in the same frame so `held` cannot balloon to ~917 MiB and exhaust `SPAN` (`without memory`).
            while held > held_cap && until != u64::MAX {
                taken.values_mut().filter(|t| t.top == Some(until)).for_each(|t| t.past = true);
                let next_until = Self::until(&taken);
                if next_until <= until {
                    break;
                }
                until = next_until;
                held = drain_up_to(until, &mut q_s, &mut q_p);
            }
            // Wave 32: record post-drain held peak so telemetry reflects true retained VRAM after cap enforcement.
            self.counts.held.fetch_max(held, Relaxed);
            if let Some(w) = went {
                taken.values_mut().filter(|t| t.top.is_some_and(|top| top <= w)).for_each(|t| t.past = true);
            }
        }
        self.settle(now);
        self.tri_cache.lock().unwrap_or_else(|e| e.into_inner()).frame(now);
        self.structures.frame(now);
        self.pool.frame(now);
        self.old.lock().unwrap_or_else(|e| e.into_inner()).retain(|(since, _)| since + super::field::FRAMES > now);
    }

    /// The buffers programs look a hit's triangle up in, for files: what their names end in, and the bytes that are used.
    pub(super) fn all(&self) -> [(&'static str, &ID3D12Resource, u64); 2] {
        [("-corners.bin", self.pool.resource(), self.pool.end()), ("-places.bin", &self.places.resource, self.places.bytes)]
    }

    /// Every structure in a line: its address, how much memory it has, what it was built as, and what is kept beside it.
    pub(super) fn text(&self) -> String {
        let mut lines: Vec<(u64, Taken)> = self.taken().iter().map(|(&at, &t)| (at, t)).collect();
        lines.sort_unstable_by_key(|(at, _)| *at);
        let mut text = format!("from {:#x}\n", self.structures.va);
        for (at, t) in lines {
            let built = t.built.map_or("not built".into(), |b| format!("flags {:#x}{}", b.flags, if b.small { " made smaller" } else { "" }));
            let beside = t.beside.map_or("nothing beside".into(), |(place, bytes)| format!("beside {place:#x}+{bytes:#x}"));
            text.push_str(&format!("{:#x} {:#x} {built} {beside}\n", self.structures.va + at, t.len));
        }
        text
    }

    /// The counters in one line.
    pub(crate) fn line(&self) -> String {
        let c = &self.counts;
        let n = |v: &AtomicU64| v.load(Relaxed);
        let (mut alive, mut pieces, mut built) = (0u64, 0u64, 0u64);
        for t in self.taken().values() {
            alive += 1;
            pieces += if t.dealt { t.len } else { 0 };
            built += u64::from(t.built.is_some());
        }
        let stretch: u64 = self.dealt.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|s| s.1).sum();
        let ((taken, memory), (kept, pool)) = (self.structures.bytes(), self.pool.bytes());
        let (tri_entries, tri_bytes) = self.tri_cache.lock().unwrap_or_else(|e| e.into_inner()).stats();
        format!(
            "structures: {} built ({} of the game's files, {} in place of an update), {} brought up to date, {} of instances ({} instances), {} made smaller; {} buffers unpacked, \
             {} triangles kept ({} positions batched); {alive} there ({built} built), {} MiB in pieces of the engine's {} MiB, {} MiB in all with {} MiB of memory, triangles beside them {} of {} MiB; \
             {} sizes asked ({} saved via cached refit scratch), {} built to be traced fast instead, {} taken, {} given back ({} MiB at most kept for older ones of instances), {} without memory; \
             {} times one was named before it was built; index cache: {} hits, {} populates, {} invalidated ({tri_entries} live, {} KiB)",
            n(&c.built),
            n(&c.of_files),
            n(&c.anew),
            n(&c.updated),
            n(&c.of_instances),
            n(&c.instances),
            n(&c.made_small),
            n(&c.unpacked),
            n(&c.triangles),
            n(&c.positions_batched),
            pieces >> 20,
            stretch >> 20,
            taken >> 20,
            memory >> 20,
            kept >> 20,
            pool >> 20,
            n(&c.asked),
            n(&c.prebuild_saved),
            n(&c.faster),
            n(&c.taken),
            n(&c.given_back),
            n(&c.held) >> 20,
            n(&c.refused),
            n(&c.early),
            n(&c.tri_cache_hits),
            n(&c.tri_cache_misses),
            n(&c.tri_cache_invalidated),
            tri_bytes >> 10,
        )
    }
}

/// [`Rays::waits`]: on AMD's cards, unless `DARNER_PC_RENDER_RAYS_WAIT` (`asked`) says 1 or 0.
fn waits_for(maker: u32, asked: Option<&str>) -> bool {
    match asked.map(str::trim) {
        Some("1") => true,
        Some("0") => false,
        _ => maker == AMD,
    }
}

/// The card's vendor and device IDs (`[0, 0]` if DXGI refuses the query).
pub(super) fn ids(device: &ID3D12Device) -> [u32; 2] {
    // SAFETY: plain queries.
    unsafe {
        let of = |f: IDXGIFactory4| f.EnumAdapterByLuid::<IDXGIAdapter1>(device.GetAdapterLuid())?.GetDesc1();
        CreateDXGIFactory1().and_then(of).map_or([0, 0], |d| [d.VendorId, d.DeviceId])
    }
}

/// The card's vendor ID ([`AMD`], [`NVIDIA`], ...).
pub(super) fn maker(device: &ID3D12Device) -> u32 {
    ids(device)[0]
}

/// The card's dedicated video memory in bytes (`0` if DXGI refuses the query).
fn dedicated_memory(device: &ID3D12Device) -> u64 {
    // SAFETY: plain queries.
    unsafe {
        let of = |f: IDXGIFactory4| f.EnumAdapterByLuid::<IDXGIAdapter1>(device.GetAdapterLuid())?.GetDesc1();
        CreateDXGIFactory1().and_then(of).map_or(0, |d| d.DedicatedVideoMemory as u64)
    }
}

/// Builds a structure without instances, and waits for it: its address.
fn empty(device: &ID3D12Device, own: &ID3D12Device5, queue: &ID3D12CommandQueue, structures: &Field, mapper: &Mapper) -> Result<u64, String> {
    let of = inputs(TOP, FAST_TRACE, 0, 0, &[]);
    let [bytes, notes, _] = ask(own, &of);
    let at = structures.va + structures.take(bytes)?;
    let scratch = own_buffer(device, notes)?;
    // SAFETY: a list of our own with one build into memory of ours, run to its end before anything of it goes.
    unsafe {
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(err("an allocator"))?;
        let list: ID3D12GraphicsCommandList7 = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).map_err(err("a list"))?;
        let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: at,
            Inputs: of,
            SourceAccelerationStructureData: 0,
            ScratchAccelerationStructureData: scratch.GetGPUVirtualAddress(),
        };
        list.BuildRaytracingAccelerationStructure(&desc, None);
        list.Close().map_err(err("the empty structure's list"))?;
        mapper.before(queue)?;
        queue.ExecuteCommandLists(&[Some(list.cast().map_err(err("a list"))?)]);
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err("a fence"))?;
        queue.Signal(&fence, 1).map_err(err("a signal"))?;
        fence.SetEventOnCompletion(1, Default::default()).map_err(err("a wait"))?;
        device.GetDeviceRemovedReason().map_err(err("the card, after an empty structure"))?;
    }
    Ok(at)
}

#[cfg(test)]
#[path = "rays_tests.rs"]
mod tests;

#[cfg(test)]
mod amd_tests {
    use super::*;

    #[test]
    fn static_blas_prefers_fast_trace_only_when_it_fits() {
        // Static FAST_BUILD upgrades to FAST_TRACE when prebuild size <= engine allocation.
        let (flags, sizes) = chosen(FAST_BUILD, |f| if f & FAST_TRACE != 0 { [4096, 1024, 0] } else { [8192, 1024, 0] });
        assert_eq!((flags, sizes), (FAST_TRACE, [4096, 1024, 0]));
        // Refuses upgrade when FAST_TRACE needs more bytes than the engine allocated.
        let (flags, sizes) = chosen(FAST_BUILD, |f| if f & FAST_TRACE != 0 { [12288, 1024, 0] } else { [8192, 1024, 0] });
        assert_eq!((flags, sizes), (FAST_BUILD, [8192, 1024, 0]));
        // Never touches dynamic (ALLOW_UPDATE) structures.
        let (flags, _) = chosen(FAST_BUILD | ALLOW_UPDATE, |_| [4096, 1024, 512]);
        assert_eq!(flags, FAST_BUILD | ALLOW_UPDATE);
        // `chosen_for_room` takes ONLY 1 driver query when `FAST_TRACE` fits in `room`, and falls back cleanly when it exceeds `room`.
        let calls = std::cell::Cell::new(0u32);
        let (flags, sizes) = chosen_for_room(FAST_BUILD, 8192, |f| {
            calls.set(calls.get() + 1);
            if f & FAST_TRACE != 0 { [4096, 1024, 0] } else { [8192, 1024, 0] }
        });
        assert_eq!((flags, sizes, calls.get()), (FAST_TRACE, [4096, 1024, 0], 1));
        calls.set(0);
        let (flags, sizes) = chosen_for_room(FAST_BUILD, 8192, |f| {
            calls.set(calls.get() + 1);
            if f & FAST_TRACE != 0 { [12288, 1024, 0] } else { [8192, 1024, 0] }
        });
        assert_eq!((flags, sizes, calls.get()), (FAST_BUILD, [8192, 1024, 0], 2));
    }

    #[test]
    fn gpu_written_places_queue_settles_after_frames() {
        let mut later = Later::default();
        later.push(10, 1);
        later.push(12, 2);
        assert!(later.due(10 + super::super::field::FRAMES - 1).is_empty());
        assert_eq!(later.due(10 + super::super::field::FRAMES), [1]);
        assert_eq!(later.due(12 + super::super::field::FRAMES), [2]);
        assert!(later.due(100).is_empty());
    }

    #[test]
    fn traced_rejects_blas_reusing_tlas_slot_and_holds_zombie_memory() {
        let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
        let r = Rays::new(&gpu.device, &crate::render::mapper::Mapper::new(&gpu.device).unwrap()).expect("rays");
        let is = Built { flags: FAST_TRACE, sum: 1, small: false, update_scratch: 0 };
        let blas = r.take(4096).unwrap();
        let tlas = r.take(4096).unwrap();
        // Unbuilt returns early=true.
        assert_eq!(r.traced(tlas), Err(("a structure for rays that was not built", true)));
        // Built as BLAS (top=false) cannot be traced as TLAS!
        let (_, word) = r.built_gpu(blas, is, 0, false);
        assert!(word.is_some(), "BLAS build emits GPU WriteBufferImmediate word");
        assert_eq!(r.traced(blas), Err(("a structure for rays where one of triangles has come to lie", false)));
        // Built as TLAS (top=true) emits no BLAS places word and can be traced!
        let (_, tlas_word) = r.built_gpu(tlas, is, 0, true);
        assert!(tlas_word.is_none());
        assert_eq!(r.traced(tlas), Ok(()));
        // Give back `blas` while `tlas` is actively traced -> memory is held across FADES + field::FRAMES!
        assert!(r.given_back(blas, ""));
        for _ in 0..=(FADES + super::super::field::FRAMES) {
            r.frame();
        }
        assert!(r.counts.held.load(Relaxed) >= 4096, "zombie BLAS held for active TLAS");
        assert_ne!(r.take(4096).unwrap(), blas, "held BLAS address not reused while TLAS is active");
        assert_eq!(r.traced(tlas), Ok(()));
    }

    #[test]
    fn given_back_fades_then_clears_places_preventing_uaf_and_waits_defaults_amd() {
        assert!(waits_for(AMD, None));
        assert!(!waits_for(AMD, Some(" 0 ")));
        assert!(waits_for(AMD, Some("1")));
        assert!(!waits_for(NVIDIA, None));
        assert!(waits_for(NVIDIA, Some("1")));
        assert!(!waits_for(NVIDIA, Some("0")));

        let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
        let mut r = Rays::new(&gpu.device, &crate::render::mapper::Mapper::new(&gpu.device).unwrap()).expect("rays");
        r.fades = FADES;
        let place = |at: u64| unsafe { ((r.places.cpu + ((at - r.structures.va) / ALIGN * 4) as usize) as *const u32).read() };
        let is = Built { flags: FAST_TRACE, sum: 9, small: false, update_scratch: 0 };
        let blas = r.take(4096).unwrap();
        let older_tlas = r.take(4096).unwrap();
        let newer_tlas = r.take(4096).unwrap();

        // Build `blas` and `older_tlas` at frame 0.
        r.built(blas, is, 0, false);
        r.built(older_tlas, is, 0, true);
        assert_eq!(place(blas), UNKEPT);
        assert_eq!(r.traced(older_tlas), Ok(()));
        // Frame 1: `blas` is given back. With `FADES = 3`, `places[blas]` stays live for 2 more frames so in-flight
        // reflection/GI instance lists do not pop out, while backing memory stays pinned.
        r.frame();
        assert!(r.given_back(blas, ""));
        for _ in 1..FADES {
            r.frame();
            assert_eq!(place(blas), UNKEPT, "fading BLAS stays visible to in-flight instance lists");
        }
        // Frame 1 + FADES: `blas` retires to `NOWHERE` and enters `held_structures` with `since == 1 + FADES`.
        r.frame();
        assert_eq!(place(blas), NOWHERE, "retired BLAS becomes NOWHERE after FADES frames");
        // Build `newer_tlas` AFTER retirement (frame 1 + FADES + 1): it never embeds `blas`.
        r.frame();
        r.built(newer_tlas, is, 0, true);
        assert_eq!(r.traced(newer_tlas), Ok(()));
        // Advance past field::FRAMES while only `newer_tlas` is traced: secondary TLAS `older_tlas` stays protected
        // across the `LATELY` (24-frame) window so periodic probe/reflection TLASes never spuriously drop out.
        for _ in 0..=super::super::field::FRAMES {
            r.frame();
            assert_eq!(r.traced(newer_tlas), Ok(()));
        }
        assert_ne!(r.take(4096).unwrap(), blas, "older TLAS stays protected within LATELY (24) frames");
        // Advance past `LATELY + field::FRAMES` while only `newer_tlas` is traced -> `older_tlas` retires cleanly and `blas` is reclaimed!
        for _ in 0..=(LATELY + super::super::field::FRAMES) {
            r.frame();
            assert_eq!(r.traced(newer_tlas), Ok(()));
        }
        assert_eq!(place(blas), NOWHERE);
        assert_eq!(r.take(4096).unwrap(), blas, "reclaimed safely once only newer TLAS is traced past LATELY");

        // With `DARNER_PC_RAYS_FADE=0`, `given_back` clears `places` immediately without waiting for `FADES`.
        r.fades = 0;
        let instant = r.take(4096).unwrap();
        r.built(instant, is, 0, false);
        assert_eq!(place(instant), UNKEPT);
        assert!(r.given_back(instant, ""));
        assert_eq!(place(instant), NOWHERE, "fade=0 clears immediately");
    }

    #[test]
    fn wave6_rays_defaults_and_overrides() {
        assert!(prefer_static_trace(None));
        assert!(prefer_static_trace(Some("1")));
        assert!(!prefer_static_trace(Some("0")));
        assert!(!prefer_static_trace(Some(" 0 ")));

        assert_eq!(fades_for(None), FADES);
        assert_eq!(fades_for(Some("1")), FADES);
        assert_eq!(fades_for(Some("0")), 0);

        assert_eq!(at_once_override(None), None);
        assert_eq!(at_once_override(Some("bad")), None);
        assert_eq!(at_once_override(Some("0")), Some(None));
        assert_eq!(at_once_override(Some("6")), Some(Some(6)));
    }

    #[test]
    fn bare_stretch_retirement_waits_for_active_tlas_before_reclaim() {
        let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
        let r = Rays::new(&gpu.device, &crate::render::mapper::Mapper::new(&gpu.device).unwrap()).expect("rays");
        let is = Built { flags: FAST_TRACE, sum: 11, small: false, update_scratch: 0 };
        let stretch_bytes = 1 << 20;
        let stretch = r.take_stretch(stretch_bytes).unwrap();
        assert!(r.piece(stretch, 4096));
        let older_tlas = r.take(4096).unwrap();
        let newer_tlas = r.take(4096).unwrap();

        // Frame 0: build piece BLAS inside the bare stretch and trace `older_tlas` (top == 0).
        r.built(stretch, is, 0, false);
        r.built(older_tlas, is, 0, true);
        assert_eq!(r.traced(older_tlas), Ok(()));

        // Frame 1: engine frees the piece and then frees the bare stretch while `older_tlas` stays actively traced.
        r.frame();
        assert!(!r.given_back(stretch, ""), "first piece given back");
        assert!(r.given_back(stretch, ""), "bare stretch given back");

        // Advance well past `field::FRAMES` while `older_tlas` is still traced: the bare stretch VA MUST NOT be recycled!
        for _ in 0..=(super::super::field::FRAMES + 2) {
            r.frame();
            assert_eq!(r.traced(older_tlas), Ok(()));
        }
        let other = r.take_stretch(stretch_bytes).unwrap();
        assert_ne!(other, stretch, "bare stretch VA must stay held while older TLAS is actively traced");

        // Now build & trace `newer_tlas` (top > 1) and stop tracing `older_tlas`.
        r.built(newer_tlas, is, 0, true);
        assert_eq!(r.traced(newer_tlas), Ok(()));
        for _ in 0..=(LATELY + super::super::field::FRAMES + 1) {
            r.frame();
            assert_eq!(r.traced(newer_tlas), Ok(()));
        }
        // Once `until` advances past frame 1 (after LATELY frames), the bare stretch VA is cleanly reclaimed and reusable!
        assert_eq!(r.take_stretch(stretch_bytes).unwrap(), stretch, "bare stretch VA reclaimed once older TLAS retired");
        assert!(r.given_back(other, ""));
    }

    #[test]
    fn waits_disabled_when_rays_off() {
        let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
        let mut r = Rays::new(&gpu.device, &crate::render::mapper::Mapper::new(&gpu.device).unwrap()).expect("rays");
        r.waits.store(true, Relaxed);
        r.on = true;
        assert!(r.waits(), "waits active on AMD when ray tracing is on");
        r.on = false;
        assert!(!r.waits(), "waits must be false when ray tracing is off (DARNER_PC_RENDER_RAYS=0)");
    }

    #[test]
    fn radeon_tlas_rebuilds_anew_and_rdna2_caps_at_four() {
        let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
        let mut r = Rays::new(&gpu.device, &crate::render::mapper::Mapper::new(&gpu.device).unwrap()).expect("rays");
        r.radeon = None;
        assert!(r.may_be_updated(true, ALLOW_UPDATE, ALLOW_UPDATE));
        assert!(r.may_be_updated(false, ALLOW_UPDATE, ALLOW_UPDATE | ALLOW_COMPACTION));
        assert_eq!(r.at_once(), None);

        r.radeon = Some(Radeon::Rdna2);
        assert!(!r.may_be_updated(true, ALLOW_UPDATE, ALLOW_UPDATE), "AMD TLAS always rebuilds anew");
        assert!(r.may_be_updated(false, ALLOW_UPDATE | ALLOW_COMPACTION, ALLOW_UPDATE | ALLOW_COMPACTION));
        assert!(!r.may_be_updated(false, ALLOW_UPDATE, ALLOW_UPDATE | ALLOW_COMPACTION), "compaction flip rebuilds anew");
        assert_eq!(r.at_once(), Some(RDNA2_AT_ONCE_DEFAULT), "RDNA 2 defaults to 32 concurrent RTAS builds");
        r.at_once_env = Some(Some(4));
        assert_eq!(r.at_once(), Some(4), "DARNER_RT_AT_ONCE=4 legacy kill-switch overrides cap");
        r.at_once_env = Some(Some(8));
        assert_eq!(r.at_once(), Some(8), "DARNER_RT_AT_ONCE=8 overrides cap");
        r.at_once_env = Some(None);
        assert_eq!(r.at_once(), None, "DARNER_RT_AT_ONCE=0 disables cap");
        r.at_once_env = None;

        r.radeon = Some(Radeon::Rdna3);
        assert!(!r.may_be_updated(true, ALLOW_UPDATE, ALLOW_UPDATE));
        assert_eq!(r.at_once(), None);
    }

    #[test]
    fn rdna2_burst_pacing_throttles_above_eight_and_preserves_steady_state_and_env_override() {
        let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
        let mut r = Rays::new(&gpu.device, &crate::render::mapper::Mapper::new(&gpu.device).unwrap()).expect("rays");
        r.radeon = Some(Radeon::Rdna2);
        r.at_once_env = None;
        r.full_chunk_barrier = false;

        // Steady driving (`<= 48` builds): keeps fast `32` cap + narrow chunk barrier (`0.00 ms` overhead).
        for steady in [0, 1, 8, 28, 48] {
            assert_eq!(r.batch_pacing(steady), (Some(RDNA2_AT_ONCE_DEFAULT), true), "steady={steady}");
        }
        // Medium streaming burst (`49..=96` builds): bounds concurrency to `12` with narrow RTAS barrier.
        for medium in [49, 64, 96] {
            assert_eq!(r.batch_pacing(medium), (Some(RDNA2_MED_BURST_AT_ONCE), true), "medium={medium}");
        }
        // World-load / teleport mega-burst (`> 96` builds) on RDNA 2 without env override: throttles to `4` + full `SYNC_ALL` barrier.
        for burst in [97, 256, 1364] {
            assert_eq!(r.batch_pacing(burst), (Some(RDNA2_BURST_AT_ONCE), false), "burst={burst}");
        }

        // Explicit `DARNER_RT_AT_ONCE` overrides are honored even during `> 8` bursts.
        r.at_once_env = Some(Some(32));
        assert_eq!(r.batch_pacing(1364), (Some(32), true));
        r.full_chunk_barrier = true;
        assert_eq!(r.batch_pacing(1364), (Some(32), false));
        r.full_chunk_barrier = false;
        r.at_once_env = Some(None);
        assert_eq!(r.batch_pacing(1364), (None, true));
        r.at_once_env = None;

        // Non-RDNA2 adapters (RDNA 3+, NVIDIA/Intel) never trigger the RDNA 2 burst throttle.
        for other in [Some(Radeon::Rdna3), None] {
            r.radeon = other;
            assert_eq!(r.batch_pacing(4), (None, true));
            assert_eq!(r.batch_pacing(1364), (None, true));
        }
    }

    #[test]
    fn held_limit_scales_with_vram_and_env_override() {
        assert_eq!(held_limit_for(8 << 30, false, None), HELD_SMALL);
        assert_eq!(held_limit_for(10 << 30, false, None), HELD_SMALL);
        assert_eq!(held_limit_for(12_000_000_000, false, None), HELD_LARGE);
        assert_eq!(held_limit_for(16_337 << 20, false, None), HELD_LARGE);
        assert_eq!(held_limit_for(16_337 << 20, true, None), HELD_PRESSURE, "short VRAM tightens retired RTAS retention to 128 MiB");
        assert_eq!(held_limit_for(8 << 30, false, Some("512")), 512 << 20);
        assert_eq!(held_limit_for(16 << 30, false, Some("16")), 64 << 20, "clamps low override to 64 MiB");
        assert_eq!(held_limit_for(16 << 30, false, Some("99999")), 4096 << 20, "clamps high override to 4096 MiB");
        assert_eq!(held_limit_for(16 << 30, false, Some("bad")), HELD_LARGE, "invalid override falls back");
    }

    #[test]
    fn raised_held_cap_keeps_active_tlas_valid_until_cap_exceeded() {
        let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
        let mut r = Rays::new(&gpu.device, &crate::render::mapper::Mapper::new(&gpu.device).unwrap()).expect("rays");
        r.fades = 0;
        r.held_cap = 16384;
        r.held_override = true;
        let is = Built { flags: FAST_TRACE, sum: 3, small: false, update_scratch: 0 };
        let blas_a = r.take(12288).unwrap();
        let blas_b = r.take(8192).unwrap();
        let tlas = r.take(4096).unwrap();
        r.built(blas_a, is, 0, false);
        r.built(blas_b, is, 0, false);
        r.built(tlas, is, 0, true);
        assert_eq!(r.traced(tlas), Ok(()));

        // 12 KiB held <= 16 KiB cap: active TLAS remains traceable (no city RT shadow dropout).
        r.frame();
        assert!(r.given_back(blas_a, ""));
        for _ in 0..=super::super::field::FRAMES {
            r.frame();
            assert_eq!(r.traced(tlas), Ok(()), "held 12 KiB <= 16 KiB cap must keep TLAS live");
        }
        // Adding 8 KiB pushes held to 20 KiB > 16 KiB cap -> oldest TLAS retires cleanly once FRAMES elapses.
        assert!(r.given_back(blas_b, ""));
        for _ in 0..super::super::field::FRAMES {
            r.frame();
        }
        assert!(r.traced(tlas).is_err(), "exceeding held_cap must mark oldest TLAS past");
    }

    #[test]
    fn wave31_held_cap_drains_multiple_tlas_generations_same_frame() {
        let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
        let mut r = Rays::new(&gpu.device, &crate::render::mapper::Mapper::new(&gpu.device).unwrap()).expect("rays");
        r.fades = 0;
        r.held_cap = 8192;
        r.held_override = true;
        let is = Built { flags: FAST_TRACE, sum: 7, small: false, update_scratch: 0 };

        // Two distinct TLAS generations built on frames 0 and 1, with 2x 8 KiB BLASes retired after frame 1.
        let blas1 = r.take(8192).unwrap();
        let blas2 = r.take(8192).unwrap();
        let tlas1 = r.take(4096).unwrap();
        let tlas2 = r.take(4096).unwrap();
        r.built(blas1, is, 0, false);
        r.built(blas2, is, 0, false);
        r.built(tlas1, is, 0, true);
        assert_eq!(r.traced(tlas1), Ok(()));
        r.frame();
        r.built(tlas2, is, 0, true);
        assert_eq!(r.traced(tlas2), Ok(()));
        r.frame();

        assert!(r.given_back(blas1, ""));
        assert!(r.given_back(blas2, ""));
        for _ in 0..super::super::field::FRAMES {
            r.frame();
        }
        // In the SAME frame that `blas1 + blas2 = 16 KiB` exceeds `8 KiB`, BOTH `tlas1` and `tlas2`
        // are retired and `held_structures` is drained immediately instead of ballooning across frames.
        assert!(r.traced(tlas1).is_err(), "tlas1 must retire when held exceeds cap");
        assert!(r.traced(tlas2).is_err(), "tlas2 must retire in same frame when held still exceeds cap");
        assert!(r.held_structures.lock().unwrap().is_empty(), "held_structures must drain immediately once over cap");
    }

    #[test]
    fn wave7a_tri_cache_warming_hit_invalidation_and_env_bounds() {
        assert_eq!(tri_cache_cap_for(false, Some("0"), None), 0);
        assert_eq!(tri_cache_cap_for(false, Some("false"), None), 0);
        assert_eq!(tri_cache_cap_for(false, None, None), TRI_CACHE_DEFAULT_MIB << 20);
        assert_eq!(tri_cache_cap_for(true, None, None), TRI_CACHE_SHORT_MIB << 20);
        assert_eq!(tri_cache_cap_for(false, None, Some("0")), 0);
        assert_eq!(tri_cache_cap_for(false, None, Some("1")), TRI_CACHE_MIN_MIB << 20);
        assert_eq!(tri_cache_cap_for(false, None, Some("999")), TRI_CACHE_MAX_MIB << 20);
        assert!(!full_chunk_barrier_for(None));
        assert!(full_chunk_barrier_for(Some("1")));

        let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
        let r = Rays::new(&gpu.device, &crate::render::mapper::Mapper::new(&gpu.device).unwrap()).expect("rays");
        let key = TriKey { title_addr: 0x1000_0000, gpu_va: 0x2000_0000, triangles: 128, corners: 256, end: 4096, turned: false };
        // Static non-updatable (`can_populate=false`) never allocates or pollutes cache.
        assert_eq!(r.tri_cache_lookup(key, Some(1), 1024, false), TriLookup::Bench);
        // Unstampable memory (`stamp=None`) always falls back to bench.
        assert_eq!(r.tri_cache_lookup(key, None, 1024, true), TriLookup::Bench);
        // First dynamic miss reserves a Populate slot.
        let TriLookup::Populate(va1) = r.tri_cache_lookup(key, Some(10), 1024, true) else {
            panic!("expected Populate on first dynamic miss");
        };
        // Same frame / before `field::FRAMES` elapses: warming entry falls back to Bench (zero cross-list RAW hazard!).
        assert_eq!(r.tri_cache_lookup(key, Some(10), 1024, true), TriLookup::Bench);
        for _ in 0..(super::super::field::FRAMES - 1) {
            r.frame();
            assert_eq!(r.tri_cache_lookup(key, Some(10), 1024, true), TriLookup::Bench);
        }
        // Once `field::FRAMES` frames elapse, lookup becomes an immediate cache Hit at the same VA!
        r.frame();
        assert_eq!(r.tri_cache_lookup(key, Some(10), 1024, true), TriLookup::Hit(va1));
        assert_eq!(r.counts.tri_cache_hits.load(Relaxed), 1);
        // Stamp change invalidates immediately and puts `va1` on the retiring queue (NOT reused immediately!).
        let TriLookup::Populate(va2) = r.tri_cache_lookup(key, Some(11), 1024, true) else {
            panic!("expected re-Populate after stamp change");
        };
        assert_ne!(va2, va1, "invalidated slot must not be overwritten before field::FRAMES");
        assert_eq!(r.counts.tri_cache_invalidated.load(Relaxed), 1);
        // Narrow RTAS build barrier passes D3D12 Debug Layer with zero complaints (paired with real GPU work so Agility 1.620.2 does not emit a barrier-only list hint).
        let _ = gpu.complaints();
        let src = crate::render::testgpu::committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 256, D3D12_RESOURCE_FLAG_NONE);
        let dst = crate::render::testgpu::committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 256, D3D12_RESOURCE_FLAG_NONE);
        gpu.run(|l| unsafe {
            l.CopyBufferRegion(&dst, 0, &src, 0, 64);
            build_barrier(l);
            l.CopyBufferRegion(&dst, 64, &src, 64, 64);
        });
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    #[test]
    fn built_update_scratch_survives_compaction() {
        let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
        let r = Rays::new(&gpu.device, &crate::render::mapper::Mapper::new(&gpu.device).unwrap()).expect("rays");
        let a = r.take(4096).unwrap();
        let b = r.take(4096).unwrap();
        let is = Built { flags: ALLOW_UPDATE | ALLOW_COMPACTION, sum: 42, small: false, update_scratch: 2048 };
        r.built(a, is, 0, false);
        r.made_small(a, b);
        assert_eq!(r.at(b), Some((4096, Some(Built { small: true, ..is }))));
    }

    #[test]
    fn wave8_coalesced_instances_and_narrow_rt_barriers_live_gpu() {
        let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
        let r = Rays::new(&gpu.device, &crate::render::mapper::Mapper::new(&gpu.device).unwrap()).expect("rays");
        let blas = r.take(4096).unwrap();
        let is = Built { flags: FAST_TRACE, sum: 77, small: false, update_scratch: 0 };
        let kept_place = r.built(blas, is, 128, false);
        assert!(kept_place != NOWHERE && kept_place != UNKEPT);

        // 3 instances: [0] valid BLAS + finite transform, [1] valid BLAS + NaN transform (must zero mask & VA!), [2] unknown BLAS (must zero mask & VA!).
        let mut src = Vec::new();
        let push_inst = |out: &mut Vec<u8>, m00: f32, id_mask: u32, flags: u32, addr: u64| {
            let rows = [m00, 0.0, 0.0, 1.0, 0.0, 1.0, 0.0, 2.0, 0.0, 0.0, 1.0, 3.0];
            for f in rows {
                out.extend(f.to_le_bytes());
            }
            out.extend(id_mask.to_le_bytes());
            out.extend(flags.to_le_bytes());
            out.extend((addr as u32).to_le_bytes());
            out.extend(((addr >> 32) as u32).to_le_bytes());
        };
        push_inst(&mut src, 1.0, 0xFF00_0001, 0xC000_0005, blas);
        push_inst(&mut src, f32::NAN, 0xFF00_0002, 0x0000_0001, blas);
        push_inst(&mut src, 1.0, 0xFF00_0003, 0x0000_0001, 0xDEAD_BEEF_0000);

        let from = crate::render::testgpu::committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 256, D3D12_RESOURCE_FLAG_NONE);
        let beside = own_buffer(&gpu.device, 256).unwrap();
        let answers = own_buffer(&gpu.device, 256).unwrap();
        gpu.write_buffer(&from, 0, &src);
        let (table, [low, high, entries]) = r.places();
        let words = [3u32, 0, 0, low, high, entries];
        gpu.run(|l| unsafe {
            l.SetComputeRootSignature(&r.signature);
            l.SetPipelineState(r.program(Program::Instances));
            l.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
            l.SetComputeRootShaderResourceView(1, from.GetGPUVirtualAddress());
            l.SetComputeRootShaderResourceView(2, table);
            l.SetComputeRootUnorderedAccessView(3, answers.GetGPUVirtualAddress());
            l.SetComputeRootUnorderedAccessView(4, beside.GetGPUVirtualAddress());
            l.Dispatch((3u32 * 4).div_ceil(64), 1, 1);
            unpack_barrier(l);
            beside_barrier(l);
            build_barrier(l);
            post_build_barrier(l);
            post_copy_barrier(l);
        });
        let out_inst = gpu.read_buffer(&beside, 0, 192);
        let word_at = |buf: &[u8], off: usize| u32::from_le_bytes(buf[off..off + 4].try_into().unwrap());
        // Instance 0: intact mask (0xFF), upper console flag bits 0xC0 stripped (`0x0000_0005`), valid BLAS address kept!
        assert_eq!(word_at(&out_inst, 48), 0xFF00_0001);
        assert_eq!(word_at(&out_inst, 52), 0x0000_0005);
        assert_eq!(u64::from(word_at(&out_inst, 56)) | (u64::from(word_at(&out_inst, 60)) << 32), blas);
        // Instance 1 (NaN transform): mask cleared (0x0000_0002) and BLAS address zeroed!
        assert_eq!(word_at(&out_inst, 64 + 48), 0x0000_0002);
        assert_eq!(word_at(&out_inst, 64 + 56), 0);
        assert_eq!(word_at(&out_inst, 64 + 60), 0);
        // Instance 2 (unknown BLAS): mask cleared (0x0000_0003) and BLAS address zeroed!
        assert_eq!(word_at(&out_inst, 128 + 48), 0x0000_0003);
        assert_eq!(word_at(&out_inst, 128 + 56), 0);
        assert_eq!(word_at(&out_inst, 128 + 60), 0);
        // Answers table: inst 0 -> kept_place, inst 1 -> kept_place, inst 2 -> NOWHERE.
        let out_ans = gpu.read_buffer(&answers, 0, 12);
        assert_eq!(word_at(&out_ans, 0), kept_place);
        assert_eq!(word_at(&out_ans, 8), NOWHERE);
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    #[test]
    fn wave11_packed_stamp_covers_full_packed_buffer_and_clamps_to_room() {
        // 4,000 triangles, 3,000 corners, PACKED format (53) + FLOATS_3 (6):
        // g.bytes()[0] = 12 + 4*4000 = 16,012 B (would miss granules past 16 KiB!),
        // whereas packed_stamp_bytes covers 12 + 16*4000 + 4*4000 + 2*12000 = 104,012 B (> 64 KiB granule boundary!).
        let g = Geometry([0, 0, u64::from(PACKED) | (u64::from(FLOATS_3) << 32), u64::from(12_000u32) | (u64::from(3_000u32) << 32), 0x1000, 0x2000, 12]);
        assert_eq!(g.triangles(), 4_000);
        assert_eq!(g.bytes()[0], PACKED_HEAD + 16_000);
        assert_eq!(g.packed_stamp_bytes(1 << 20), PACKED_HEAD + 64_000 + 16_000 + 24_000);
        assert!(g.packed_stamp_bytes(1 << 20) > 65_536, "must span past first 64 KiB granule");
        // Strictly clamps to backed `room` so `Space::stamp` never walks into an unbacked granule.
        assert_eq!(g.packed_stamp_bytes(32_768), 32_768);
        assert_eq!(g.packed_stamp_bytes(0), PACKED_HEAD + 16_000);
    }

    #[test]
    fn wave24_tri_cache_abort_populate_rolls_back_and_recycles_offset() {
        let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
        let mut cache = TriCache::new(4 << 20);
        let counts = Counts::default();
        let key = TriKey { title_addr: 0x1_0000_0000, gpu_va: 0x2_0000_0000, triangles: 128, corners: 64, end: 4096, turned: false };
        let va1 = match cache.lookup_or_reserve(&gpu.device, key, Some(42), 1024, 1, true, &counts) {
            TriLookup::Populate(va) => va,
            other => panic!("expected Populate, got {other:?}"),
        };
        assert_eq!(cache.entries.len(), 1);
        // Simulate ACE submit/stage failure: abort must evict the unpopulated entry and return its offset to `free`.
        cache.abort_populate(key, va1);
        assert!(cache.entries.is_empty(), "aborted Populate must not stay registered");
        // Even well past `field::FRAMES`, lookup must NOT return a stale `Hit` for the unpopulated slot.
        let va2 = match cache.lookup_or_reserve(&gpu.device, key, Some(42), 1024, 1 + crate::render::field::FRAMES + 10, true, &counts) {
            TriLookup::Populate(va) => va,
            other => panic!("expected fresh Populate after abort, got {other:?}"),
        };
        assert_eq!(va2, va1, "aborted slot offset must be recycled without VRAM leak");
        // Once legitimately populated (not aborted), lookup past `ready_frame` becomes a `Hit`.
        assert_eq!(
            cache.lookup_or_reserve(&gpu.device, key, Some(42), 1024, 1 + 2 * crate::render::field::FRAMES + 10, true, &counts),
            TriLookup::Hit(va2)
        );
        // Stale abort with a mismatched VA must NOT evict the live entry.
        cache.abort_populate(key, va2 + 256);
        assert_eq!(cache.entries.len(), 1);
    }

    /// Wave 25B proof: `ALLOW_UPDATE | FAST_BUILD` dynamic BLASes upgrade to `ALLOW_UPDATE | FAST_TRACE`
    /// (preserving `ALLOW_UPDATE` + `ALLOW_COMPACTION`) when fitting in `room`, fall back cleanly when
    /// `room` is too small or `allow_dynamic == false`, and execute real build + `PERFORM_UPDATE` refit
    /// + compaction on live RX 6950 XT silicon with zero D3D12 debug complaints.
    #[test]
    fn wave25_dynamic_blas_prefers_fast_trace_and_refits_cleanly_on_live_gpu() {
        assert!(!prefer_dynamic_trace(None));
        assert!(prefer_dynamic_trace(Some("1")));
        assert!(prefer_dynamic_trace(Some("on")));
        assert!(!prefer_dynamic_trace(Some("0")));
        assert!(!prefer_dynamic_trace(Some("off")));

        // Unit check: upgrades `ALLOW_UPDATE | ALLOW_COMPACTION | FAST_BUILD` -> `ALLOW_UPDATE | ALLOW_COMPACTION | FAST_TRACE` in 1 query.
        let mut queries = 0usize;
        let (f_up, s_up) = chosen_for_room_with_dynamic(ALLOW_UPDATE | ALLOW_COMPACTION | FAST_BUILD, 16384, true, |f| {
            queries += 1;
            if f & FAST_TRACE != 0 { [8192, 4096, 2048] } else { [8192, 2048, 1024] }
        });
        assert_eq!(queries, 1, "must take 1 PrebuildInfo query when FAST_TRACE fits in room");
        assert_eq!(f_up, ALLOW_UPDATE | ALLOW_COMPACTION | FAST_TRACE);
        assert_eq!(s_up, [8192, 4096, 2048]);

        // Falls back cleanly to FAST_BUILD if FAST_TRACE result exceeds `room` or update scratch is 0.
        let (f_fit, _) = chosen_for_room_with_dynamic(ALLOW_UPDATE | FAST_BUILD, 8192, true, |f| {
            if f & FAST_TRACE != 0 { [16384, 4096, 2048] } else { [8192, 2048, 1024] }
        });
        assert_eq!(f_fit, ALLOW_UPDATE | FAST_BUILD);
        let (f_off, _) = chosen_for_room_with_dynamic(ALLOW_UPDATE | FAST_BUILD, 16384, false, |_| [8192, 2048, 1024]);
        assert_eq!(f_off, ALLOW_UPDATE | FAST_BUILD);

        // Live RX 6950 XT silicon proof: build `ALLOW_UPDATE | ALLOW_COMPACTION | FAST_TRACE`, refit with `PERFORM_UPDATE`, and compact!
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R32G32B32_FLOAT, DXGI_FORMAT_UNKNOWN};
        let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
        let dev5: ID3D12Device5 = gpu.device.cast().expect("ID3D12Device5");
        let _ = gpu.complaints();
        let verts: [f32; 9] = [0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
        let vb = crate::render::testgpu::committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 256, D3D12_RESOURCE_FLAG_NONE);
        let vb_bytes: Vec<u8> = verts.iter().flat_map(|f| f.to_le_bytes()).collect();
        gpu.write_buffer(&vb, 0, &vb_bytes);
        let geom = D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            Flags: D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
            Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                    Transform3x4: 0,
                    IndexFormat: DXGI_FORMAT_UNKNOWN,
                    VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                    IndexCount: 0,
                    VertexCount: 3,
                    IndexBuffer: 0,
                    VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                        StartAddress: unsafe { vb.GetGPUVirtualAddress() },
                        StrideInBytes: 12,
                    },
                },
            },
        };
        let base_flags = ALLOW_UPDATE | ALLOW_COMPACTION | FAST_BUILD;
        let base_sizes = ask(&dev5, &inputs(BOTTOM, base_flags, 1, 0, std::slice::from_ref(&geom)));
        let (chosen_flags, chosen_sizes) = chosen_for_room_with_dynamic(base_flags, base_sizes[0].max(65536), true, |f| {
            says(&dev5, &inputs(BOTTOM, f, 1, 0, std::slice::from_ref(&geom)))
        });
        assert_eq!(chosen_flags, ALLOW_UPDATE | ALLOW_COMPACTION | FAST_TRACE);
        assert!(chosen_sizes[0] > 0 && chosen_sizes[1] > 0 && chosen_sizes[2] > 0, "{chosen_sizes:?}");

        let blas_sz = chosen_sizes[0].next_multiple_of(ALIGN);
        let scratch_sz = chosen_sizes[1].max(chosen_sizes[2]).next_multiple_of(ALIGN);
        let make_rtas = |sz: u64| {
            let mut r: Option<ID3D12Resource> = None;
            let desc = super::super::space::buffer_desc(sz, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            // SAFETY: plain RTAS resource creation in RAYTRACING_ACCELERATION_STRUCTURE initial state.
            unsafe {
                gpu.device
                    .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE, None, &mut r)
                    .expect("RTAS")
            };
            r.unwrap()
        };
        let blas = make_rtas(blas_sz);
        let compact_dst = make_rtas(blas_sz);
        let scratch = own_buffer(&gpu.device, scratch_sz).expect("scratch");
        let post_size = own_buffer(&gpu.device, 256).expect("post_size");
        let (blas_va, compact_va, scratch_va, post_va) = unsafe {
            (blas.GetGPUVirtualAddress(), compact_dst.GetGPUVirtualAddress(), scratch.GetGPUVirtualAddress(), post_size.GetGPUVirtualAddress())
        };
        gpu.run(|l| unsafe {
            // 1) Fresh build with `ALLOW_UPDATE | ALLOW_COMPACTION | PREFER_FAST_TRACE` + postbuild compacted size.
            let build_desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                DestAccelerationStructureData: blas_va,
                Inputs: inputs(BOTTOM, chosen_flags, 1, 0, std::slice::from_ref(&geom)),
                SourceAccelerationStructureData: 0,
                ScratchAccelerationStructureData: scratch_va,
            };
            let post = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC {
                DestBuffer: post_va,
                InfoType: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE,
            };
            l.BuildRaytracingAccelerationStructure(&build_desc, Some(std::slice::from_ref(&post)));
            build_barrier(l);
            // 2) In-place `PERFORM_UPDATE` refit using exact matching `chosen_flags | PERFORM_UPDATE`.
            let update_desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                DestAccelerationStructureData: blas_va,
                Inputs: inputs(BOTTOM, chosen_flags | PERFORM_UPDATE, 1, 0, std::slice::from_ref(&geom)),
                SourceAccelerationStructureData: blas_va,
                ScratchAccelerationStructureData: scratch_va,
            };
            l.BuildRaytracingAccelerationStructure(&update_desc, None);
            build_barrier(l);
            // 3) Compaction copy.
            l.CopyRaytracingAccelerationStructure(compact_va, blas_va, D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT);
        });
        let sz_bytes = gpu.read_buffer(&post_size, 0, 8);
        let compacted = u64::from_le_bytes(sz_bytes[..8].try_into().unwrap());
        assert!(compacted > 0 && compacted <= blas_sz, "invalid compacted size {compacted} (max {blas_sz})");
        let said = gpu.complaints();
        assert!(said.is_empty(), "D3D12 debug complaints on FAST_TRACE dynamic BLAS build+refit+compact: {}", said.join(" | "));
    }

    #[test]
    fn wave26_2_default_dynamic_blas_keeps_fast_build_while_static_and_tlas_keep_fast_trace() {
        let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
        let r = Rays::new(&gpu.device, &crate::render::mapper::Mapper::new(&gpu.device).unwrap()).expect("rays");
        assert!(r.fast, "static BLASes default to PREFER_FAST_TRACE");
        assert!(!r.fast_dynamic, "Wave 26.2 defaults dynamic ALLOW_UPDATE BLASes out of PREFER_FAST_TRACE");

        let g = Geometry([0, 0, u64::from(FLOATS_3) << 32, 3u64 << 32, 0, 0x1000, 12]);
        let dyn_in = Inputs::new(BOTTOM, ALLOW_UPDATE | ALLOW_COMPACTION | FAST_BUILD, 1, 0);
        let (dyn_flags, _) = r.chosen_in(&dyn_in, &[g], 65536);
        assert_eq!(dyn_flags, ALLOW_UPDATE | ALLOW_COMPACTION | FAST_BUILD, "dynamic BLAS must preserve PREFER_FAST_BUILD by default");

        let stat_in = Inputs::new(BOTTOM, FAST_BUILD, 1, 0);
        let (stat_flags, _) = r.chosen_in(&stat_in, &[g], 65536);
        assert_eq!(stat_flags, FAST_TRACE, "static BLAS must upgrade to PREFER_FAST_TRACE");

        let tlas_in = Inputs::new(TOP, FAST_BUILD, 4, 0x1000);
        assert_eq!(tlas_in.wanted(), FAST_TRACE, "TLAS must upgrade to PREFER_FAST_TRACE");
    }
}
