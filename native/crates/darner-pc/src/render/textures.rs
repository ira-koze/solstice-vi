//! The textures the game draws into and computes, as ordinary textures of the card (`docs/PC_RENDER.md`, "Textures").
//!
//! A texture object of the title that is a target, a depth texture or one shaders write gets a texture of its own here, made from the
//! title's description when something is first done with it: it is bound as a target, copied into, or a barrier of the engine's says that
//! shaders write it next ([`Textures::of`]). The engine makes all it might ever need while it starts, 4 GB at 2560x1440, and works in half of
//! that; until then the views of it show nothing (`views.rs`). Between lists every one of them lies in the layout COMMON: shaders read it and copies take it
//! there without a barrier, on any queue (`barriers.rs` moves it out and home within a list).

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{
    AtomicU8, AtomicU32, AtomicU64,
    Ordering::{AcqRel, Acquire, Relaxed, Release},
};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{HSTRING, Interface};

use super::decode::{self, Part, family, members, pc_format, typeless};
use super::fast::Map;
use super::resources::{self, What};
use super::space::{Space, Wants};
use crate::d3d::err;

pub(crate) const TARGET: u32 = 1;
pub(crate) const DEPTH: u32 = 2;
pub(crate) const UNORDERED: u32 = 4;

/// `DARNER_READONLY_DEPTH=0`: disables Wave 21B native PC read-only depth DSV promotion
/// (`D3D12_DSV_FLAG_READ_ONLY_DEPTH` / `READ_ONLY_STENCIL` + `Layout::DepthRead`) and generalized
/// single-plane depth-twin UAV copy elision.
fn readonly_depth_enabled_for(asked: Option<&str>) -> bool {
    !asked.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"))
}

pub(crate) fn readonly_depth_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| readonly_depth_enabled_for(std::env::var("DARNER_READONLY_DEPTH").ok().as_deref()))
}
/// `D3D12_RESOURCE_FLAGS` the PC knows of the title's.
const PC_FLAGS: u32 = 0xf;
/// Frames after which no list uses a texture that was let go.
const FRAMES: u64 = 6;
/// Of so many MiB made or given up in one frame the log hears.
const MANY: u64 = 64;
/// When so many bytes wait for their frames to pass, they go before the engine makes others ([`Textures::make_room`]).
const WAITING: u64 = 256 << 20;
/// Depth formats and the typeless ones shaders read them through.
const DEPTH_FORMATS: [(u32, u32); 4] = [(20, 19), (40, 39), (45, 44), (55, 53)];
/// Formats shaders cannot write, and the ones they write them through.
const SRGB: [(u32, u32); 3] = [(29, 28), (91, 87), (93, 88)];
/// Formats the title writes as whole numbers and reads as another family (written, read).
const CASTS: [(u32, u32); 1] = [(42, 67)];
/// Formats some cards do not both render to and let shaders write, and what stands in.
const STAND_INS: [(u32, u32); 3] = [(86, 28), (115, 28), (67, 10)];

/// Normalized shape key (without mip count) remembered when an RT shape requires wide casts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct ShapeKey {
    dimension: u32,
    width: u64,
    height: u32,
    depth: u32,
    format: u32,
    samples: u32,
    flags: u32,
}

impl ShapeKey {
    fn of(s: &Shape) -> ShapeKey {
        ShapeKey { dimension: s.dimension, width: s.width, height: s.height, depth: s.depth, format: s.format, samples: s.samples, flags: s.flags }
    }
}

/// The title's description of a texture, read out of `D3D12_RESOURCE_DESC`'s words.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Shape {
    pub(crate) dimension: u32,
    pub(crate) width: u64,
    pub(crate) height: u32,
    /// Slices, or a volume's depth.
    pub(crate) depth: u32,
    pub(crate) mips: u32,
    pub(crate) format: u32,
    pub(crate) samples: u32,
    pub(crate) flags: u32,
}

impl Shape {
    pub(crate) fn of(words: &[u32; 14]) -> Shape {
        Shape {
            dimension: words[0],
            width: u64::from(words[4]) | u64::from(words[5]) << 32,
            height: words[6],
            depth: words[7] & 0xffff,
            mips: words[7] >> 16,
            format: words[8],
            samples: words[9].max(1),
            flags: words[12] & PC_FLAGS,
        }
    }
    pub(crate) fn volume(&self) -> bool {
        self.dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D.0 as u32
    }
    /// Slices a barrier or a view counts (a volume is one).
    pub(crate) fn slices(&self) -> u32 {
        if self.volume() { 1 } else { self.depth.max(1) }
    }
    /// The game draws or computes into it.
    pub(crate) fn drawn(&self) -> bool {
        self.flags & (TARGET | DEPTH | UNORDERED) != 0
    }
}

/// Where the title's processor reads a texture that the card writes: in the title's memory, row by row, as in a buffer of the card's. (On the
/// console it is the texture itself that lies there. What a frame wrote goes there at its end, `Recorder::rows_in_place`: the title looks a frame
/// or more later.)
pub(crate) struct InPlace {
    pub(crate) rows: Rows,
    /// [`InPlace::NOT_YET`], [`InPlace::SHOWN`] or [`InPlace::GIVEN_UP`].
    stage: AtomicU8,
    /// Frames' ends at which the card still had memory of its own there.
    waited: AtomicU8,
}

/// Rows of a texture in the title's memory.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Rows {
    pub(crate) address: u64,
    pub(crate) bytes: u64,
    pub(crate) footprint: D3D12_SUBRESOURCE_FOOTPRINT,
}

impl InPlace {
    const NOT_YET: u8 = 0;
    const SHOWN: u8 = 1;
    const GIVEN_UP: u8 = 2;
    /// So many frames' ends it waits for memory of the card's to go. (What nobody holds any more goes after six frames, see `space.rs`.)
    const WAITS: u8 = 60;

    /// The card has memory of its own there: whether that may go soon, and the rows are to be brought there at a later frame's end.
    pub(crate) fn waits(&self) -> bool {
        self.waited.try_update(AcqRel, Acquire, |n| (n < Self::WAITS).then_some(n + 1)).is_ok()
    }

    /// The title's memory there is shown to the card from now on, for as long as the engine has the texture. `Ok(false)`: not now, because the card
    /// has memory of its own there yet.
    pub(crate) fn show(&self, space: &Space) -> Result<bool, String> {
        if self.stage.load(Acquire) == Self::SHOWN {
            return Ok(true);
        }
        let shown = space.show(self.rows.address, self.rows.bytes, Wants::Buffer)?;
        if shown && self.stage.compare_exchange(Self::NOT_YET, Self::SHOWN, AcqRel, Acquire).is_err() {
            // (Another list was first, or it was given up meanwhile.)
            space.no_longer(self.rows.address, self.rows.bytes);
        }
        Ok(shown)
    }

    pub(crate) fn given_up(&self) -> bool {
        self.stage.load(Acquire) == Self::GIVEN_UP
    }

    /// The engine gave the texture up. Whether the memory was shown for it.
    fn give_up(&self) -> bool {
        self.stage.swap(Self::GIVEN_UP, AcqRel) == Self::SHOWN
    }
}

/// A texture of ours.
pub(crate) struct Tex {
    pub(crate) resource: ID3D12Resource,
    /// Told apart for good (an object's address is used again).
    pub(crate) id: u32,
    /// The title's description it was made from.
    pub(crate) title: Shape,
    /// The card's format, and those it may be viewed in besides.
    pub(crate) format: u32,
    pub(crate) casts: Vec<u32>,
    /// Whether `casts` was narrowed for RDNA 2 DCC + CMASK fast-clear (eligible for reactive [`Textures::widen_casts`]).
    pub(crate) dcc_narrowed: bool,
    /// Its flags on the card.
    pub(crate) flags: u32,
    pub(crate) planes: u32,
    /// The card has no depth texture that shaders write. They write these of the same texels, one for each plane, which lie at home as well;
    /// the copies there and back are made where the engine says who comes next (`layouts.rs`).
    pub(crate) twins: [Option<ID3D12Resource>; 2],
    /// Memory of the card behind all of that.
    pub(crate) bytes: u64,
    pub(crate) in_place: Option<InPlace>,
    /// How the title lays it out in its memory (`D3D12_TEXTURE_LAYOUT`, its own numbers and all).
    pub(crate) laid: u32,
}

// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Tex {}
// SAFETY: as above.
unsafe impl Sync for Tex {}

/// The plain numbers shaders write in place of plane `plane` of a depth texture made in the typeless `format`.
fn twin_format(format: u32, plane: u32) -> u32 {
    match (format, plane) {
        (53, _) => 56,
        (19, 1) => 62,
        _ => 41,
    }
}

impl Tex {
    /// Whether this texture's main `ID3D12Resource` rests in `D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COMMON` (`Darner ef80b712`):
    /// only `TARGET | DEPTH` main resources when `DARNER_DIRECT_HOME=1` / `DARNER_PC_RENDER_NEAR=1` is opted in and title
    /// Async Compute is inactive. Pure `UNORDERED` textures and `depth.twins` always rest in `COMMON`.
    #[inline]
    pub(crate) fn near(&self) -> bool {
        super::layouts::near_for_flags(self.flags)
    }

    /// Cross-list home layout of this texture's main `ID3D12Resource`.
    #[cfg(test)]
    #[inline]
    pub(crate) fn home_layout(&self) -> D3D12_BARRIER_LAYOUT {
        if self.near() {
            D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COMMON
        } else {
            D3D12_BARRIER_LAYOUT_COMMON
        }
    }

    pub(crate) fn depth(&self) -> bool {
        self.flags & DEPTH != 0
    }

    /// Shaders may write it.
    pub(crate) fn written(&self) -> bool {
        self.flags & UNORDERED != 0 || self.twins[0].is_some()
    }

    /// The texture a view for shaders is of, whose plane is `plane`.
    pub(crate) fn viewed(&self, unordered: bool, plane: u32) -> &ID3D12Resource {
        self.twins.get(plane as usize).and_then(Option::as_ref).filter(|_| unordered).unwrap_or(&self.resource)
    }

    /// Whether it is what the title's description asks for. (The number of levels may be given as "all".)
    pub(crate) fn fits(&self, shape: &Shape) -> bool {
        Shape { mips: shape.mips, ..self.title } == *shape
    }

    /// The format a view asks for, as the card can show it of this texture; `None`: it cannot.
    pub(super) fn view_format(&self, asked: u32, unordered: bool, plane: u32) -> Option<u32> {
        let mut f = pc_format(asked);
        if unordered && self.twins[0].is_some() {
            // (Its depth format, or none: the plain numbers. 16-bit depth beside a stencil is 32-bit here, the same number.)
            let plain = twin_format(self.format, plane);
            let own = f == 0 || f == self.format || matches!(f, 20..=22 | 40 | 55) || (self.format, plane, f) == (19, 0, 56);
            let f = if own { plain } else { f };
            return (family(f) == family(plain)).then_some(f);
        }
        if self.depth() {
            // Each plane is read in the one colour format it has.
            return Some(match (self.format, plane) {
                (19, 1) => 22,
                (44, 1) => 47,
                (19, _) if f == 22 => 22,
                (44, _) if f == 47 => 47,
                (19, _) => 21,
                (44, _) => 46,
                (39, _) => 41,
                (53, _) => 56,
                _ => return None,
            });
        }
        if f == 0 {
            f = self.format;
        }
        if unordered && let Some(&(_, plain)) = SRGB.iter().find(|&&(s, _)| s == f) {
            f = plain;
        }
        if f == self.format && !typeless(f) || self.casts.contains(&f) {
            return Some(f);
        }
        if STAND_INS.iter().any(|&(of, by)| of == f && by == self.format) {
            return Some(self.format);
        }
        // A typeless texture with an empty cast list shows as any of its family; a typeless texture created with an explicit
        // DCC-narrowed `pCastableFormats` list (e.g. `R8G8B8A8_TYPELESS` -> `[28, 29]`) only allows formats in `self.casts`.
        (typeless(self.format) && self.casts.is_empty() && family(f) == self.format && f != self.format).then_some(f)
    }

    /// Returns `Some(asked_format)` if `words` failed [`Self::view`] purely because this texture was created with
    /// DCC-narrowed casts and the view requests a valid same-family (or `CASTS`) cross-encoding format.
    pub(crate) fn needs_wider_casts(&self, words: Option<&[u32; 10]>, unordered: bool) -> Option<u32> {
        if !self.dcc_narrowed || self.depth() || (unordered && !self.written()) {
            return None;
        }
        let w = words?;
        let mut asked = pc_format(w[0]);
        if asked == 0 || typeless(asked) {
            return None;
        }
        if unordered && let Some(&(_, plain)) = SRGB.iter().find(|&&(s, _)| s == asked) {
            asked = plain;
        }
        if self.view_format(w[0], unordered, 0).is_some() {
            return None;
        }
        let wide_valid = family(asked) == family(self.format)
            || (self.flags & UNORDERED != 0 && CASTS.iter().any(|&(w_f, r_f)| w_f == self.format && r_f == asked));
        wide_valid.then_some(asked)
    }

    /// Whether a view of this dimension can be of it (`D3D12_SRV_DIMENSION`; those for shaders' writes and for targets have the same numbers). One
    /// that cannot takes the card down.
    fn shows_as(&self, dimension: u32) -> bool {
        let t = &self.title;
        let flat = |samples: bool| t.dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D.0 as u32 && (t.samples > 1) == samples;
        match dimension {
            2 | 3 => t.dimension == D3D12_RESOURCE_DIMENSION_TEXTURE1D.0 as u32,
            4 | 5 => flat(false),
            6 | 7 => flat(true),
            8 => t.volume(),
            9 | 10 => flat(false) && t.depth >= 6 && t.width == u64::from(t.height),
            _ => false,
        }
    }

    /// The whole texture as a shader view's words, for a view with none of its own.
    fn whole(&self, unordered: bool) -> [u32; 10] {
        let array = self.title.slices() > 1;
        let kind = match (self.title.dimension, array, self.title.samples > 1) {
            (2, false, _) => 2,
            (2, true, _) => 3,
            (4, _, _) => 8,
            (_, false, false) => 4,
            (_, true, false) => 5,
            (_, false, true) => 6,
            (_, true, true) => 7,
        };
        let mut w = [0u32; 10];
        w[1] = kind;
        if unordered {
            match kind {
                8 => w[4] = u32::MAX,
                3 | 5 => w[4] = self.title.slices(),
                7 => w[3] = self.title.slices(),
                _ => {}
            }
        } else {
            w[2] = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
            match kind {
                7 => w[5] = self.title.slices(),
                6 => {}
                3 | 5 => (w[5], w[7]) = (u32::MAX, self.title.slices()),
                _ => w[5] = u32::MAX,
            }
        }
        w
    }

    /// A shader (`unordered`: unordered access) view's words as the card takes them, and the part of the texture they name.
    pub(crate) fn view(&self, words: Option<&[u32; 10]>, unordered: bool) -> Option<([u32; 10], Part)> {
        if unordered && !self.written() {
            return None;
        }
        let mut w = words.copied().unwrap_or_else(|| self.whole(unordered));
        if !self.shows_as(w[1]) {
            return None;
        }
        let depth = if self.title.volume() { self.title.depth } else { self.title.slices() };
        let mut part = decode::part(&w, unordered, self.title.mips, depth, self.title.volume())?;
        if part.plane >= self.planes {
            return None;
        }
        // (The plane follows the format: a stencil view that names plane 0 is of plane 1.)
        let bytes = matches!(pc_format(w[0]), 60..=62);
        if self.planes == 2 && bytes {
            part.plane = 1;
        }
        w[0] = self.view_format(w[0], unordered, part.plane)?;
        if !self.depth() {
            return Some((w, part));
        }
        if unordered {
            // (What shaders write has one plane.)
            match w[1] {
                4 => w[3] = 0,
                5 => w[5] = 0,
                _ => {}
            }
        } else if matches!(w[0], 22 | 47) {
            part.plane = 1;
            match w[1] {
                4 => w[6] = 1,
                5 => w[8] = 1,
                _ => {}
            }
            if bytes {
                // The card shows a stencil in green, a view of plain bytes has it in red.
                let of = |n: u32| [1, 4, 4, 5, 4, 5, 6, 7][(w[2] >> (3 * n) & 7) as usize] << (3 * n);
                w[2] = w[2] & !0xfff | of(0) | of(1) | of(2) | of(3);
            }
        }
        Some((w, part))
    }

    /// The words of a target view (`depth`: a depth view) and the part they name.
    pub(crate) fn target_view(&self, words: Option<&[u32; 6]>, depth: bool) -> Option<([u32; 6], Part)> {
        if self.flags & if depth { DEPTH } else { TARGET } == 0 {
            return None;
        }
        let slices = self.title.slices();
        let multi = self.title.samples > 1;
        let mut w = words.copied().unwrap_or_else(|| {
            let mut w = [0u32; 6];
            if depth {
                w[1] = match (slices > 1, multi) {
                    (false, false) => 3,
                    (true, false) => 4,
                    (false, true) => 5,
                    (true, true) => 6,
                };
                match w[1] {
                    4 => w[5] = slices,
                    6 => w[4] = slices,
                    _ => {}
                }
            } else {
                w[1] = match (self.title.volume(), slices > 1, multi) {
                    (true, _, _) => 8,
                    (_, false, false) => 4,
                    (_, true, false) => 5,
                    (_, false, true) => 6,
                    (_, true, true) => 7,
                };
                match w[1] {
                    5 | 8 => w[4] = if w[1] == 8 { u32::MAX } else { slices },
                    7 => w[3] = slices,
                    _ => {}
                }
            }
            w
        });
        // (The dimensions of depth views are one behind.)
        if !self.shows_as(w[1] + u32::from(depth)) {
            return None;
        }
        let part = |mip: u32, first: u32, count: u32| -> Option<Part> {
            let count = if count == u32::MAX { slices.checked_sub(first)? } else { count };
            (mip < self.title.mips.max(1) && count > 0 && first < slices && count <= slices - first)
                .then_some(Part { first_mip: mip, mips: 1, first_slice: first, slices: count, plane: 0 })
        };
        let part = if depth {
            // (Word 2: the flags.)
            match w[1] {
                1 | 3 => part(w[3], 0, 1),
                2 | 4 => part(w[3], w[4], w[5]),
                5 => part(0, 0, 1),
                6 => part(0, w[3], w[4]),
                _ => None,
            }
        } else {
            match w[1] {
                2 | 4 | 8 => part(w[2], 0, 1),
                3 | 5 => part(w[2], w[3], w[4]),
                6 => part(0, 0, 1),
                7 => part(0, w[2], w[3]),
                _ => None,
            }
        }?;
        w[0] = if depth {
            DEPTH_FORMATS.iter().find(|&&(_, typeless)| typeless == self.format).map(|&(typed, _)| typed).unwrap_or(self.format)
        } else {
            self.view_format(w[0], false, 0)?
        };
        Some((w, part))
    }

    /// Builds a spec-valid 6-word `D3D12_DEPTH_STENCIL_VIEW_DESC` for `range` with native PC
    /// `D3D12_DSV_FLAG_READ_ONLY_DEPTH` (`1`) and/or `D3D12_DSV_FLAG_READ_ONLY_STENCIL` (`2`, guarded to
    /// 2-plane depth+stencil formats only) so simultaneous hardware depth-testing and SRV sampling execute
    /// on the live depth texture with zero `CopyResource` twin copies.
    pub(crate) fn readonly_dsv_words(&self, range: &super::layouts::Range, ro_depth: bool, ro_stencil: bool) -> Option<[u32; 6]> {
        if !self.depth() {
            return None;
        }
        let slices = self.title.slices();
        let multi = self.title.samples > 1;
        let mip = range.mips[0];
        let first_slice = range.slices[0];
        let slice_count = range.slices[1];
        if mip >= self.title.mips.max(1) || slice_count == 0 || first_slice.checked_add(slice_count).is_none_or(|e| e > slices) {
            return None;
        }
        let dim = match self.title.dimension {
            2 => if slices > 1 { 2 } else { 1 },
            3 => match (slices > 1, multi) {
                (false, false) => 3,
                (true, false) => 4,
                (false, true) => 5,
                (true, true) => 6,
            },
            _ => return None,
        };
        let format = DEPTH_FORMATS.iter().find(|&&(_, typeless)| typeless == self.format).map(|&(typed, _)| typed).unwrap_or(self.format);
        // Spec safety: `D3D12_DSV_FLAG_READ_ONLY_STENCIL` (bit 1) is only legal on depth+stencil formats (`planes >= 2`).
        let flags = u32::from(ro_depth) | (u32::from(ro_stencil && self.planes >= 2) << 1);
        let mut w = [format, dim, flags, 0, 0, 0];
        match dim {
            1 | 3 => w[3] = mip,
            2 | 4 => {
                w[3] = mip;
                w[4] = first_slice;
                w[5] = slice_count;
            }
            5 => {}
            6 => {
                w[3] = first_slice;
                w[4] = slice_count;
            }
            _ => return None,
        }
        Some(w)
    }
}

/// What the card says of formats, asked once.
struct Cards {
    /// Of [`STAND_INS`]: whether the other one is needed.
    stand_in: [bool; 3],
    device: ID3D12Device10,
}

/// A texture that was given up: in which frame, and whether it was to go before that has passed, but somebody had it.
struct Gone {
    frame: u64,
    held: bool,
    tex: Arc<Tex>,
}

/// Takes the textures with these numbers out of every view when no list is begun that the card is not through with. An error: it did not come to
/// that, and nothing was done; so many lists were not sent, and so many the card had.
type Room = dyn Fn(&HashSet<u32>) -> Result<(), [usize; 2]> + Send + Sync;

/// See the module.
pub(crate) struct Textures {
    cards: Cards,
    by_object: RwLock<Map<usize, Arc<Tex>>>,
    /// Objects of textures the card writes, by the address of their memory: the last that was made there.
    targets: RwLock<Map<u64, usize>>,
    /// Objects of textures that are only copied into, by the address of their memory or their handle.
    copied: RwLock<Map<u64, usize>>,
    /// Objects and shapes known (proactively from unborn views or reactively from [`Self::widen_casts`]) to need full wide casts.
    wide_objects: RwLock<HashSet<usize>>,
    wide_shapes: RwLock<HashSet<ShapeKey>>,
    next: AtomicU32,
    /// Those with a place in the title's memory ([`Tex::in_place`]) that the frame's lists wrote so far.
    wrote: Mutex<Vec<Arc<Tex>>>,
    pub(crate) counts: Counts,
    /// The last few creations that failed, for the report.
    failed: Mutex<Vec<String>>,
    /// Released or made anew: lists in flight may still use them. The bytes of those that are not held, and with how many they do not wait for the
    /// frames.
    gone: Mutex<VecDeque<Gone>>,
    pub(super) waiting: AtomicU64,
    pub(super) enough: AtomicU64,
    room: OnceLock<Box<Room>>,
    /// The frame in which it did not come to that. (Held by whoever makes room.)
    in_vain: Mutex<Option<u64>>,
    frame: AtomicU64,
    /// Proactively or reactively widened live textures whose rendered contents must be copied from `before -> widened`
    /// on the GPU before first use (`Recorder::sync_widened_carry_overs`).
    carry_overs: Mutex<Vec<WidenedCarryOver>>,
    pending_carry_overs: AtomicU32,
    /// Is told the objects of textures just made.
    born: OnceLock<Box<dyn Fn(usize) + Send + Sync>>,
    /// Is told the bytes of the title's memory that were shown for a texture ([`InPlace::show`]) when it is given up.
    left: OnceLock<Box<dyn Fn(u64, u64) + Send + Sync>>,
    /// IDs of live committed textures already promoted once via proactive WDDM `MakeResident` reclamation.
    reclaimed: Mutex<HashSet<u32>>,
}

/// Pending GPU `CopyResource` carry-over queued by [`Textures::widen_casts`] so reactive DCC widening never discards
/// rendered texels of an already-born live render target.
pub(crate) struct WidenedCarryOver {
    pub(crate) widened: Arc<Tex>,
    pub(crate) before: Arc<Tex>,
    pub(crate) unordered: bool,
}

#[derive(Default)]
pub(crate) struct Counts {
    pub(crate) made: AtomicU64,
    pub(crate) again: AtomicU64,
    pub(crate) failed: AtomicU64,
    pub(crate) released: AtomicU64,
    pub(crate) twins: AtomicU64,
    /// Textures of the files' kind the game copied into.
    pub(crate) taken_over: AtomicU64,
    pub(crate) bytes: AtomicU64,
    /// Textures the title's processor reads in place; copies of rows for it, and their bytes.
    pub(crate) in_place: AtomicU64,
    pub(crate) rows: AtomicU64,
    pub(crate) row_bytes: AtomicU64,
    /// Copies put off to the next frame's end, because the card had memory of its own there.
    pub(crate) rows_later: AtomicU64,
    /// Textures made with a hardware fast-clear value (RDNA 2 HTILE/CMASK/DCC): from the engine vs safe fallback.
    pub(crate) opt_clear_xbox: AtomicU64,
    pub(crate) opt_clear_fallback: AtomicU64,
    /// Wave 10 RDNA 2 `SafeAuto` DCC telemetry: narrowed RTs, proactively wide RTs, and reactively widened RTs.
    pub(crate) dcc_narrowed: AtomicU64,
    pub(crate) dcc_wide_proactive: AtomicU64,
    pub(crate) dcc_widened_reactive: AtomicU64,
    /// Bytes given up so far.
    given_up: AtomicU64,
    /// Bytes made and given up until the frame before.
    before: [AtomicU64; 2],
}

/// Whether a texture's `D3D12_CLEAR_VALUE` came from the engine's resource creation or a safe default fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClearOrigin {
    Xbox,
    Fallback,
}

fn parse_opt_clear_flag(val: Option<&str>) -> bool {
    match val.map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("0") || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("no") || v.eq_ignore_ascii_case("off") => false,
        _ => true,
    }
}

/// `DARNER_OPT_CLEAR`: default ON (`0`/`false`/`no`/`off` disables `pOptimizedClearValue`).
fn opt_clear_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| parse_opt_clear_flag(std::env::var("DARNER_OPT_CLEAR").ok().as_deref()))
}

/// Mode for `DARNER_DCC_CASTS` RDNA 2 DCC-compatible `pCastableFormats` narrowing.
///
/// Clock-locked RX 6950 XT (`SetStablePowerState(TRUE)`, Agility `1.620.2`, 2560x1440) benchmarks proved that
/// leaving cross-encoding `SNORM`/`UNORM`/`UINT`/`SINT` casts on color RTs disables RDNA 2 DCC + CMASK fast-clear,
/// while narrowing to same-encoding casts unlocks:
/// - `R16G16B16A16_FLOAT` (RT & RT+UAV): `20.9x` clear (`38.5 -> 1.8 us`), `-56.9%` smooth W+R (`119.1 -> 51.4 us`)
/// - `R16G16_FLOAT` (RT & RT+UAV): `11.8x` clear (`21.1 -> 1.8 us`), `-49.8%` smooth W+R (`63.4 -> 31.8 us`)
/// - `R32_FLOAT` (RT & RT+UAV): `11.8x` clear (`21.2 -> 1.8 us`), `-41.9%` smooth W+R (`63.3 -> 36.8 us`)
/// - `R8G8B8A8_UNORM/SRGB` (RT & RT+UAV, 53.3% of GTA 6 RTs): `3.36x` clear (`6.0 -> 1.8 us`), `-10.1%` W+R
/// - `R8G8B8A8_TYPELESS` + UAV: explicit `[28, 29]` avoids the `+75.6%` `casts=None` trap!
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DccCastsMode {
    /// Keep full DXGI family `members(format)` casts (`DARNER_DCC_CASTS=off` or `0` rollback switch).
    Off,
    /// Default ON (`DARNER_DCC_CASTS=safe` / unset): narrows ALL non-cross-cast color RTs (both `TARGET` and
    /// `TARGET|UNORDERED`, plus `TYPELESS` RGBA8/BGRA8/BGRX8 -> `[28,29]`/`[87,91]`/`[88,93]`) with proactive
    /// unborn-view cross-cast tracking + reactive self-healing [`Textures::widen_casts`] fallback (0 mismatches).
    SafeAuto,
    /// Narrow pure non-UAV `TARGET` color textures only (`DARNER_DCC_CASTS=pure` or `1`), with self-healing fallback.
    PureTargets,
    /// Narrow both pure `TARGET` and `TARGET | UNORDERED` color textures (`DARNER_DCC_CASTS=all` or `2`), with self-healing fallback.
    AllTargets,
}

fn parse_dcc_casts_mode(val: Option<&str>) -> DccCastsMode {
    match val.map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("0") || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("no") || v.eq_ignore_ascii_case("off") => DccCastsMode::Off,
        Some(v) if v.eq_ignore_ascii_case("all") || v == "2" => DccCastsMode::AllTargets,
        Some(v) if v.eq_ignore_ascii_case("pure") || v == "1" => DccCastsMode::PureTargets,
        _ => DccCastsMode::SafeAuto,
    }
}

/// `DARNER_DCC_CASTS`: default `safe` (`off`/`0` disables; `pure`/`1` pure RTs only; `all`/`2` all RTs).
fn dcc_casts_mode() -> DccCastsMode {
    static MODE: OnceLock<DccCastsMode> = OnceLock::new();
    *MODE.get_or_init(|| parse_dcc_casts_mode(std::env::var("DARNER_DCC_CASTS").ok().as_deref()))
}

/// Returns the RDNA 2 DCC-compatible cast list for a non-integer color format:
/// - Typed `UNORM <-> UNORM_SRGB` twins (`28<->29`, `87<->91`, `88<->93`): returns `[twin]`.
/// - `TYPELESS` RGBA8/BGRA8/BGRX8 (`27`, `90`, `92`): returns explicit `[UNORM, SRGB]` pair (avoids the `+75.6%`
///   `TYPELESS+UAV` `pCastableFormats = None` hardware DCC disable on RDNA 2!).
/// - Other typed float/10-bit/single-channel RTs: returns empty (own typed format only = full hardware DCC).
fn dcc_compatible_casts(format: u32) -> Vec<u32> {
    match format {
        27 => vec![28, 29],
        90 => vec![87, 91],
        92 => vec![88, 93],
        _ => {
            if let Some(&(srgb, plain)) = SRGB.iter().find(|&&(s, p)| s == format || p == format) {
                vec![if format == srgb { plain } else { srgb }]
            } else {
                Vec::new()
            }
        }
    }
}

/// Whether viewing a texture of `tex_format` in `view_format` stays within RDNA 2 DCC-compatible same-encoding casts.
pub(crate) fn is_dcc_compatible_view(tex_format: u32, view_format: u32, unordered: bool) -> bool {
    let mut own = pc_format(tex_format);
    let mut asked = pc_format(view_format);
    if asked == 0 {
        return true;
    }
    if unordered {
        if let Some(&(_, plain)) = SRGB.iter().find(|&&(s, _)| s == own) {
            own = plain;
        }
        if let Some(&(_, plain)) = SRGB.iter().find(|&&(s, _)| s == asked) {
            asked = plain;
        }
    }
    if asked == own && !typeless(own) {
        return true;
    }
    if STAND_INS.iter().any(|&(of, by)| (of == asked && (by == own || of == own)) || (of == own && by == asked)) {
        return true;
    }
    dcc_compatible_casts(own).contains(&asked)
}

fn is_integer_format(format: u32) -> bool {
    matches!(format, 3 | 4 | 7 | 8 | 12 | 14 | 17 | 18 | 22 | 25 | 30 | 32 | 36 | 38 | 42 | 43 | 47 | 50 | 52 | 57 | 59 | 62 | 64)
}

fn typed_depth_format(format: u32) -> Option<u32> {
    match format {
        19 | 20 => Some(20),
        39 | 40 => Some(40),
        44 | 45 => Some(45),
        53 | 55 => Some(55),
        _ => None,
    }
}

fn typed_rtv_format(format: u32) -> Option<u32> {
    match format {
        1 => Some(2),
        9 => Some(10),
        15 => Some(16),
        23 => Some(24),
        27 => Some(28),
        33 => Some(34),
        39 => Some(41),
        48 => Some(49),
        53 => Some(54),
        60 => Some(61),
        90 => Some(87),
        92 => Some(88),
        f if f != 0 && !typeless(f) && !decode::compressed(f) && !matches!(f, 5..=8 | 20 | 40 | 45 | 55) => Some(f),
        _ => None,
    }
}

/// Builds a spec-valid `D3D12_CLEAR_VALUE` for RT/DSV textures (`flags & (TARGET | DEPTH) != 0`), never for buffers or plain SRV/UAV textures.
fn build_optimized_clear_inner(used: u32, flags: u32, casts: &[u32], clear: Option<[u32; 5]>, enabled: bool) -> Option<(D3D12_CLEAR_VALUE, ClearOrigin)> {
    if !enabled || flags & (TARGET | DEPTH) == 0 {
        return None;
    }
    if flags & DEPTH != 0 {
        let format = typed_depth_format(used)?;
        if let Some(raw) = clear {
            let depth = f32::from_bits(raw[1]);
            let stencil = (raw[2] & 0xff) as u8;
            let fmt_ok = raw[0] == 0 || family(pc_format(raw[0])) == family(used);
            if fmt_ok && depth.is_finite() && (0.0..=1.0).contains(&depth) {
                return Some((
                    D3D12_CLEAR_VALUE {
                        Format: DXGI_FORMAT(format as i32),
                        Anonymous: D3D12_CLEAR_VALUE_0 { DepthStencil: D3D12_DEPTH_STENCIL_VALUE { Depth: depth, Stencil: stencil } },
                    },
                    ClearOrigin::Xbox,
                ));
            }
        }
        return Some((
            D3D12_CLEAR_VALUE {
                Format: DXGI_FORMAT(format as i32),
                Anonymous: D3D12_CLEAR_VALUE_0 { DepthStencil: D3D12_DEPTH_STENCIL_VALUE { Depth: 0.0, Stencil: 0 } },
            },
            ClearOrigin::Fallback,
        ));
    }
    let fallback_fmt = typed_rtv_format(used)?;
    if let Some(raw) = clear {
        let color = [f32::from_bits(raw[1]), f32::from_bits(raw[2]), f32::from_bits(raw[3]), f32::from_bits(raw[4])];
        if color.iter().all(|c| c.is_finite()) {
            let cf = pc_format(raw[0]);
            let cf_valid = cf != 0
                && !typeless(cf)
                && !decode::compressed(cf)
                && !matches!(cf, 5..=8 | 20 | 40 | 45 | 55)
                && ((typeless(used) && casts.is_empty() && family(cf) == used) || (!typeless(used) && cf == used) || casts.contains(&cf));
            let format = if cf_valid { cf } else { fallback_fmt };
            return Some((D3D12_CLEAR_VALUE { Format: DXGI_FORMAT(format as i32), Anonymous: D3D12_CLEAR_VALUE_0 { Color: color } }, ClearOrigin::Xbox));
        }
    }
    Some((D3D12_CLEAR_VALUE { Format: DXGI_FORMAT(fallback_fmt as i32), Anonymous: D3D12_CLEAR_VALUE_0 { Color: [0.0; 4] } }, ClearOrigin::Fallback))
}

fn build_optimized_clear(used: u32, flags: u32, casts: &[u32], clear: Option<[u32; 5]>) -> Option<(D3D12_CLEAR_VALUE, ClearOrigin)> {
    build_optimized_clear_inner(used, flags, casts, clear, opt_clear_enabled())
}

impl Textures {
    pub(crate) fn new(device: &ID3D12Device) -> Result<Textures, String> {
        let stand_in = STAND_INS.map(|(f, _)| {
            let mut s = D3D12_FEATURE_DATA_FORMAT_SUPPORT { Format: DXGI_FORMAT(f as i32), ..Default::default() };
            let both = D3D12_FORMAT_SUPPORT1_RENDER_TARGET.0 | D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW.0;
            // SAFETY: a plain query into our own structure.
            let r = unsafe { device.CheckFeatureSupport(D3D12_FEATURE_FORMAT_SUPPORT, (&raw mut s).cast(), size_of_val(&s) as u32) };
            r.is_err() || s.Support1.0 & both != both
        });
        Ok(Textures {
            cards: Cards { stand_in, device: device.cast().map_err(err("the device is no ID3D12Device10"))? },
            by_object: RwLock::default(),
            targets: RwLock::default(),
            copied: RwLock::default(),
            wide_objects: RwLock::default(),
            wide_shapes: RwLock::default(),
            next: AtomicU32::new(1),
            wrote: Mutex::default(),
            counts: Counts::default(),
            failed: Mutex::new(Vec::new()),
            gone: Mutex::new(VecDeque::new()),
            waiting: AtomicU64::new(0),
            enough: AtomicU64::new(WAITING),
            room: OnceLock::new(),
            in_vain: Mutex::default(),
            frame: AtomicU64::new(0),
            carry_overs: Mutex::new(Vec::new()),
            pending_carry_overs: AtomicU32::new(0),
            born: OnceLock::new(),
            left: OnceLock::new(),
            reclaimed: Mutex::default(),
        })
    }

    /// Who is told the object of each texture that is made, on the thread that needed it. (Once.)
    pub(crate) fn on_birth(&self, tell: Box<dyn Fn(usize) + Send + Sync>) {
        let _ = self.born.set(tell);
    }

    /// Who is told of memory that was shown for a texture and needs to be no longer. (Once.)
    pub(crate) fn on_leaving(&self, tell: Box<dyn Fn(u64, u64) + Send + Sync>) {
        let _ = self.left.set(tell);
    }

    /// Who makes room before many are made ([`Self::make_room`]). (Once.)
    pub(crate) fn on_want_of_room(&self, make: Box<Room>) {
        let _ = self.room.set(make);
    }

    /// Proactively records that `object` will be viewed in `view_format`. If that view crosses encodings relative to
    /// `tex_format` (e.g. `UINT`/`SNORM` on `UNORM` or `FLOAT`), `object` is marked wide BEFORE [`Self::of`] allocates it.
    #[allow(dead_code)]
    pub(crate) fn note_view_format(&self, object: usize, tex_format: u32, view_format: u32, unordered: bool) {
        if object == 0 || view_format == 0 || is_dcc_compatible_view(tex_format, view_format, unordered) {
            return;
        }
        if !self.wide_objects.read().unwrap_or_else(|e| e.into_inner()).contains(&object) {
            self.wide_objects.write().unwrap_or_else(|e| e.into_inner()).insert(object);
        }
    }

    /// Proactively records BOTH `object` AND its texture `ShapeKey` whenever a view requests a cross-encoding format,
    /// even if `object` is already born, so future allocations/resizes of this shape start wide without reactive copies.
    pub(crate) fn note_view_shape(&self, object: usize, words: &[u32; 14], view_format: u32, unordered: bool) {
        if object == 0 || view_format == 0 || is_dcc_compatible_view(words[8], view_format, unordered) {
            return;
        }
        if !self.wide_objects.read().unwrap_or_else(|e| e.into_inner()).contains(&object) {
            self.wide_objects.write().unwrap_or_else(|e| e.into_inner()).insert(object);
        }
        let key = ShapeKey::of(&Shape::of(words));
        if !self.wide_shapes.read().unwrap_or_else(|e| e.into_inner()).contains(&key) {
            self.wide_shapes.write().unwrap_or_else(|e| e.into_inner()).insert(key);
        }
    }

    /// Fast lock-free check for pending GPU carry-over copies from reactively widened textures.
    #[inline]
    pub(crate) fn has_pending_carry_overs(&self) -> bool {
        self.pending_carry_overs.load(Acquire) != 0
    }

    /// Drains pending GPU carry-over copies (`allow_msaa`: false on compute queues which cannot copy MSAA textures).
    pub(crate) fn take_pending_carry_overs(&self, allow_msaa: bool) -> Vec<WidenedCarryOver> {
        if !self.has_pending_carry_overs() {
            return Vec::new();
        }
        let mut q = self.carry_overs.lock().unwrap_or_else(|e| e.into_inner());
        if allow_msaa {
            self.pending_carry_overs.store(0, Release);
            std::mem::take(&mut *q)
        } else {
            let mut ready = Vec::new();
            let mut deferred = Vec::new();
            for item in q.drain(..) {
                if item.before.title.samples <= 1 {
                    ready.push(item);
                } else {
                    deferred.push(item);
                }
            }
            self.pending_carry_overs.store(deferred.len() as u32, Release);
            *q = deferred;
            ready
        }
    }

    fn is_wide(&self, object: usize, shape: &Shape, clear: Option<[u32; 5]>) -> bool {
        if let Some(raw) = clear
            && raw[0] != 0
            && !is_dcc_compatible_view(shape.format, raw[0], false)
        {
            return true;
        }
        self.wide_objects.read().unwrap_or_else(|e| e.into_inner()).contains(&object)
            || self.wide_shapes.read().unwrap_or_else(|e| e.into_inner()).contains(&ShapeKey::of(shape))
    }

    /// The card's description of a title texture: format, castable formats, flags, and whether DCC-narrowed.
    fn plan(&self, t: &Shape, dcc_casts: DccCastsMode, force_wide: bool) -> (u32, Vec<u32>, u32, bool) {
        self.plan_with_dcc(t, if force_wide { DccCastsMode::Off } else { dcc_casts })
    }

    fn plan_with_dcc(&self, t: &Shape, dcc_casts: DccCastsMode) -> (u32, Vec<u32>, u32, bool) {
        let mut flags = t.flags;
        let mut format = pc_format(t.format);
        if flags & DEPTH != 0 {
            // A PC depth texture is never written by shaders.
            flags &= !UNORDERED;
            if let Some(&(_, typeless)) = DEPTH_FORMATS.iter().find(|&&(typed, _)| typed == format) {
                format = typeless;
            }
            return (format, Vec::new(), flags, false);
        }
        if flags & (TARGET | UNORDERED) != 0
            && let Some(i) = STAND_INS.iter().position(|&(f, _)| f == format)
            && self.cards.stand_in[i]
        {
            format = STAND_INS[i].1;
        }
        // (An sRGB texture shaders write is made in its plain twin: the views say which is meant.)
        if flags & UNORDERED != 0 && let Some(&(_, plain)) = SRGB.iter().find(|&&(s, _)| s == format) {
            format = plain;
        }
        let dcc_casts_for_fmt = dcc_compatible_casts(format);
        let typeless_narrowable = !typeless(format) || !dcc_casts_for_fmt.is_empty();
        let narrow_dcc = typeless_narrowable
            && match dcc_casts {
                DccCastsMode::Off => false,
                DccCastsMode::PureTargets => flags & TARGET != 0 && flags & UNORDERED == 0 && !is_integer_format(format),
                DccCastsMode::SafeAuto | DccCastsMode::AllTargets => flags & TARGET != 0 && !is_integer_format(format),
            };
        let mut casts: Vec<u32> = if narrow_dcc {
            dcc_casts_for_fmt
        } else if typeless(format) {
            Vec::new()
        } else {
            members(format).filter(|&m| m != format).collect()
        };
        if flags & UNORDERED != 0 {
            casts.extend(CASTS.iter().filter(|c| c.0 == format).map(|c| c.1));
        }
        (format, casts, flags, narrow_dcc)
    }

    /// Makes a texture for a description.
    #[cfg(test)]
    pub(crate) fn make(&self, title: Shape) -> Result<Tex, String> {
        self.make_with_clear(title, None, dcc_casts_mode(), false)
    }

    /// Makes a texture for a description, forwarding an optional engine `D3D12_CLEAR_VALUE` for hardware fast-clear (HTILE/CMASK/DCC).
    fn make_with_clear(&self, title: Shape, clear: Option<[u32; 5]>, dcc_casts: DccCastsMode, force_wide: bool) -> Result<Tex, String> {
        let (format, mut casts, flags, mut dcc_narrowed) = self.plan(&title, dcc_casts, force_wide);
        let desc = |format: u32, flags: u32| D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION(title.dimension as i32),
            Width: title.width,
            Height: title.height,
            DepthOrArraySize: title.depth.max(1) as u16,
            MipLevels: title.mips as u16,
            Format: DXGI_FORMAT(format as i32),
            SampleDesc: DXGI_SAMPLE_DESC { Count: title.samples, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAGS(flags as i32),
            ..Default::default()
        };
        let create = |format: u32, flags: u32, casts: &[u32], opt: Option<&D3D12_CLEAR_VALUE>| -> windows::core::Result<Option<ID3D12Resource>> {
            let list: Vec<DXGI_FORMAT> = casts.iter().map(|&f| DXGI_FORMAT(f as i32)).collect();
            let initial_layout = if super::layouts::near_for_flags(flags) {
                D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COMMON
            } else {
                D3D12_BARRIER_LAYOUT_COMMON
            };
            let mut r: Option<ID3D12Resource> = None;
            // SAFETY: a plain creation; the descriptions, optional clear value, and cast list live for the call.
            unsafe {
                self.cards.device.CreateCommittedResource3(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &desc(format, flags),
                    initial_layout,
                    opt.map(|v| v as *const D3D12_CLEAR_VALUE),
                    None,
                    if list.is_empty() { None } else { Some(&list) },
                    &mut r,
                )?;
            }
            Ok(r)
        };
        let mut used = format;
        let mut opt = build_optimized_clear(used, flags, &casts, clear);
        let mut made = create(used, flags, &casts, opt.as_ref().map(|(v, _)| v));
        if !matches!(made, Ok(Some(_))) && opt.is_some() {
            opt = None;
            made = create(used, flags, &casts, None);
        }
        if !matches!(made, Ok(Some(_))) && !casts.is_empty() {
            // Typeless shows as all of its family; only what other families read is lost.
            casts.clear();
            dcc_narrowed = false;
            used = family(format);
            opt = build_optimized_clear(used, flags, &[], clear);
            made = create(used, flags, &[], opt.as_ref().map(|(v, _)| v));
            if !matches!(made, Ok(Some(_))) && opt.is_some() {
                opt = None;
                made = create(used, flags, &[], None);
            }
        }
        let resource = match made {
            Ok(Some(r)) => r,
            Ok(None) => return Err(format!("{title:?}: nothing came back")),
            Err(e) => return Err(format!("{title:?} as format {used}: {e}")),
        };
        match opt.map(|(_, origin)| origin) {
            Some(ClearOrigin::Xbox) => {
                self.counts.opt_clear_xbox.fetch_add(1, Relaxed);
            }
            Some(ClearOrigin::Fallback) => {
                self.counts.opt_clear_fallback.fetch_add(1, Relaxed);
            }
            None => {}
        }
        // SAFETY: a plain query of a live texture's description.
        let bytes = |format: u32, flags: u32| unsafe { self.cards.device.GetResourceAllocationInfo2(0, 1, &desc(format, flags), None) }.SizeInBytes;
        let mut all = bytes(used, flags);
        let planes = if matches!(used, 19 | 44) { 2 } else { 1 };
        // (24-bit depth is copied to and from nothing else; the console has none.)
        let mut twins = [None, None];
        if title.flags & (DEPTH | UNORDERED) == DEPTH | UNORDERED && matches!(used, 19 | 39 | 53) && title.samples == 1 {
            for (plane, twin) in twins.iter_mut().enumerate().take(planes as usize) {
                let format = family(twin_format(used, plane as u32));
                *twin = create(format, UNORDERED, &[], None).map_err(|e| format!("{title:?}, the one shaders write: {e}"))?;
                all += bytes(format, UNORDERED);
            }
            self.counts.twins.fetch_add(1, Relaxed);
        }
        // (All levels: the title may leave their number to the API.)
        // SAFETY: as above.
        let mips = unsafe { resource.GetDesc() }.MipLevels.into();
        self.counts.bytes.fetch_add(all, Relaxed);
        let id = self.next.fetch_add(1, Relaxed);
        super::listing::made(id, title.width, title.height, format);
        if super::crash::watched() {
            let name = HSTRING::from(format!("picture {id}, {}x{}x{} format {format}", title.width, title.height, title.depth));
            for r in [Some(&resource), twins[0].as_ref(), twins[1].as_ref()].into_iter().flatten() {
                // SAFETY: a texture just made; the name is copied.
                let _ = unsafe { r.SetName(&name) };
            }
        }
        // Keep active render targets, depth buffers, and compute UAVs prioritized in local VRAM above streaming file heaps (`card.rs`).
        if let Ok(dev1) = self.cards.device.cast::<ID3D12Device1>() {
            let mut objs: Vec<Option<ID3D12Pageable>> = Vec::with_capacity(3);
            for r in [Some(&resource), twins[0].as_ref(), twins[1].as_ref()].into_iter().flatten() {
                if let Ok(p) = r.cast::<ID3D12Pageable>() {
                    objs.push(Some(p));
                }
            }
            if !objs.is_empty() {
                let prios = [D3D12_RESIDENCY_PRIORITY_HIGH; 3];
                // SAFETY: `objs` and `prios[..objs.len()]` hold live pageables of `self.cards.device`.
                let _ = unsafe { dev1.SetResidencyPriority(objs.len() as u32, objs.as_ptr(), prios.as_ptr()) };
            }
        }
        Ok(Tex {
            resource,
            id,
            title: Shape { mips, ..title },
            format: used,
            casts,
            dcc_narrowed,
            flags,
            planes,
            twins,
            bytes: all,
            in_place: None,
            laid: 0,
        })
    }

    /// Whether the title's processor reads the texture in place, and where: the title lays those out in plain rows (which begin on 256 bytes, as a
    /// copy's into a buffer do), and nothing else that the card writes.
    fn in_place(&self, t: &Tex, object: usize, words: &[u32; 14]) -> Option<InPlace> {
        /// `D3D12_TEXTURE_LAYOUT_ROW_MAJOR`, and the console's own word for it.
        const PLAIN: [u32; 2] = [1, 0x100];
        let simple = t.title.mips == 1 && t.title.depth <= 1 && t.title.samples == 1 && !t.depth() && family(t.format) == family(pc_format(t.title.format));
        if !PLAIN.contains(&words[11]) || !simple {
            return None;
        }
        let Some(What::Texture { address, .. }) = resources::what(object) else { return None };
        if address == 0 || super::files::is_handle(address) || super::files::word(address).is_none() {
            return None;
        }
        let (mut at, mut rows) = (D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(), 0);
        // SAFETY: plain questions about a live texture.
        unsafe { self.cards.device.GetCopyableFootprints(&t.resource.GetDesc(), 0, 1, 0, Some(&mut at), Some(&mut rows), None, None) };
        let bytes = u64::from(at.Footprint.RowPitch) * u64::from(rows);
        Some(InPlace { rows: Rows { address, bytes, footprint: at.Footprint }, stage: AtomicU8::new(InPlace::NOT_YET), waited: AtomicU8::new(0) })
    }

    /// The texture of the title's object at `object`, if something was done with it already. (One of another object that had the address
    /// before goes.)
    pub(crate) fn fitting(&self, object: usize, words: &[u32; 14]) -> Option<Arc<Tex>> {
        let t = self.get(object)?;
        if t.fits(&Shape::of(words)) {
            return Some(t);
        }
        self.counts.again.fetch_add(1, Relaxed);
        self.released(object, t.id);
        None
    }

    /// The same for whoever draws, computes or copies into it: made now if it is not there.
    ///
    /// It is made outside the lock: that takes 0.05 to 0.5 ms, and every draw of every other list looks textures up meanwhile. When two lists want
    /// the same one at the same time, the one that is there first stays.
    pub(crate) fn of(&self, object: usize, words: &[u32; 14]) -> Option<Arc<Tex>> {
        let shape = Shape::of(words);
        let there = |all: &Map<usize, Arc<Tex>>| all.get(&object).filter(|t| t.fits(&shape)).cloned();
        let known = there(&self.by_object.read().unwrap_or_else(|e| e.into_inner()));
        if known.is_some() {
            return known;
        }
        let clear = resources::clear(object);
        let mode = dcc_casts_mode();
        let force_wide = mode != DccCastsMode::Off && self.is_wide(object, &shape, clear);
        match self.make_with_clear(shape, clear, mode, force_wide) {
            Ok(mut t) => {
                (t.laid, t.in_place) = (words[11], self.in_place(&t, object, words));
                let narrowed = t.dcc_narrowed;
                let t = Arc::new(t);
                #[cfg(test)]
                tests::MEANWHILE.take().into_iter().for_each(|f| f());
                let before = {
                    let mut all = self.by_object.write().unwrap_or_else(|e| e.into_inner());
                    if let Some(first) = there(&all) {
                        // (Nobody has seen this one.)
                        self.counts.given_up.fetch_add(t.bytes, Relaxed);
                        return Some(first);
                    }
                    all.insert(object, t.clone())
                };
                self.counts.made.fetch_add(1, Relaxed);
                self.counts.in_place.fetch_add(t.in_place.is_some().into(), Relaxed);
                if narrowed {
                    self.counts.dcc_narrowed.fetch_add(1, Relaxed);
                } else if force_wide {
                    self.counts.dcc_wide_proactive.fetch_add(1, Relaxed);
                }
                if let Some(before) = before {
                    self.counts.again.fetch_add(1, Relaxed);
                    self.retire(before);
                }
                if let Some(tell) = self.born.get() {
                    tell(object);
                }
                Some(t)
            }
            Err(why) => {
                self.counts.failed.fetch_add(1, Relaxed);
                let mut f = self.failed.lock().unwrap_or_else(|e| e.into_inner());
                if f.len() < 16 && !f.contains(&why) {
                    tracing::warn!(why, "PC renderer: a texture could not be made");
                    f.push(why);
                }
                None
            }
        }
    }

    /// Reactive self-healing fallback for [`DccCastsMode::SafeAuto`]: delegates to [`Self::widen_casts_for`] with `unordered = false`.
    pub(crate) fn widen_casts(&self, object: usize, words: &[u32; 14], asked: u32) -> Option<Arc<Tex>> {
        self.widen_casts_for(object, words, asked, false)
    }

    /// Reactive self-healing fallback for [`DccCastsMode::SafeAuto`]: if a late view requests a valid cross-encoding
    /// format outside a narrowed texture's `pCastableFormats`, promotes `object` (and remembers its shape for resizes)
    /// to full wide casts, queues a GPU `CopyResource` carry-over from the previous live resource so rendered texels are
    /// never discarded, retires the old narrow resource safely, and returns the widened texture.
    pub(crate) fn widen_casts_for(&self, object: usize, words: &[u32; 14], asked: u32, unordered: bool) -> Option<Arc<Tex>> {
        let shape = Shape::of(words);
        self.wide_objects.write().unwrap_or_else(|e| e.into_inner()).insert(object);
        self.wide_shapes.write().unwrap_or_else(|e| e.into_inner()).insert(ShapeKey::of(&shape));
        if let Some(cur) = self.by_object.read().unwrap_or_else(|e| e.into_inner()).get(&object).filter(|t| !t.dcc_narrowed && t.fits(&shape)).cloned() {
            return Some(cur);
        }
        let clear = resources::clear(object);
        let mut t = match self.make_with_clear(shape, clear, DccCastsMode::Off, true) {
            Ok(t) => t,
            Err(why) => {
                self.counts.failed.fetch_add(1, Relaxed);
                tracing::warn!(why, "PC renderer: reactive DCC cast widening failed for format {} -> {asked}", shape.format);
                return None;
            }
        };
        (t.laid, t.in_place) = (words[11], self.in_place(&t, object, words));
        let widened = Arc::new(t);
        let before = {
            let mut all = self.by_object.write().unwrap_or_else(|e| e.into_inner());
            if let Some(cur) = all.get(&object).filter(|c| !c.dcc_narrowed && c.fits(&shape)).cloned() {
                self.counts.given_up.fetch_add(widened.bytes, Relaxed);
                return Some(cur);
            }
            if let Some(prev) = all.get(&object).filter(|c| c.fits(&shape)).cloned() {
                let mut q = self.carry_overs.lock().unwrap_or_else(|e| e.into_inner());
                q.push(WidenedCarryOver { widened: widened.clone(), before: prev, unordered });
                self.pending_carry_overs.store(q.len() as u32, Release);
            }
            all.insert(object, widened.clone())
        };
        self.counts.made.fetch_add(1, Relaxed);
        let n = self.counts.dcc_widened_reactive.fetch_add(1, Relaxed);
        if n < 8 {
            tracing::info!("PC renderer: SafeAuto DCC reactively widened object {object:#x} (fmt {} -> view {asked}, {}x{})", shape.format, shape.width, shape.height);
        }
        if let Some(before) = before {
            self.retire(before);
        }
        Some(widened)
    }

    /// The engine made an object for a texture the card writes, whose memory begins at `address`.
    pub(crate) fn made_at(&self, address: u64, object: usize) {
        if address != 0 {
            self.targets.write().unwrap_or_else(|e| e.into_inner()).insert(address, object);
        }
    }
    /// The last one it made there, for a view that names it by the address.
    pub(crate) fn target_at(&self, address: u64) -> Option<usize> {
        self.targets.read().unwrap_or_else(|e| e.into_inner()).get(&address).copied()
    }

    /// The engine gave up an object, whose memory is at `address`: its texture goes when the last list and view that hold it are done, and no view
    /// finds it by the address.
    pub(crate) fn let_go(&self, object: usize, address: u64) {
        for book in [&self.targets, &self.copied] {
            // (Most stand in neither.)
            let its = |all: &Map<u64, usize>| all.get(&address) == Some(&object);
            if its(&book.read().unwrap_or_else(|e| e.into_inner())) {
                let mut all = book.write().unwrap_or_else(|e| e.into_inner());
                if its(&all) {
                    all.remove(&address);
                }
            }
        }
        if self.wide_objects.read().unwrap_or_else(|e| e.into_inner()).contains(&object) {
            self.wide_objects.write().unwrap_or_else(|e| e.into_inner()).remove(&object);
        }
        if let Some(id) = self.get(object).map(|t| t.id) {
            self.released(object, id);
        }
    }

    /// Texture `id` is an object's no longer: it goes as said above. (The object may have another by now.)
    fn released(&self, object: usize, id: u32) {
        let mut all = self.by_object.write().unwrap_or_else(|e| e.into_inner());
        if all.get(&object).is_some_and(|t| t.id == id)
            && let Some(t) = all.remove(&object)
        {
            drop(all);
            self.counts.released.fetch_add(1, Relaxed);
            self.retire(t);
        }
    }

    /// A list wrote these, which the title's processor reads in place.
    pub(crate) fn wrote(&self, these: Vec<Arc<Tex>>) {
        if !these.is_empty() {
            let mut all = self.wrote.lock().unwrap_or_else(|e| e.into_inner());
            for t in these {
                // (The last that was written goes last: two may lie in the same memory.)
                all.retain(|o| o.id != t.id);
                all.push(t);
            }
        }
    }

    /// All of those since the last time it was asked.
    pub(crate) fn written(&self) -> Vec<Arc<Tex>> {
        std::mem::take(&mut *self.wrote.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn retire(&self, t: Arc<Tex>) {
        if let Some(p) = &t.in_place {
            // (Nobody reads it there any more, and by the frame's end the memory may be somebody else's.)
            self.wrote.lock().unwrap_or_else(|e| e.into_inner()).retain(|o| o.id != t.id);
            if p.give_up()
                && let Some(tell) = self.left.get()
            {
                tell(p.rows.address, p.rows.bytes);
            }
        }
        self.counts.given_up.fetch_add(t.bytes, Relaxed);
        self.waiting.fetch_add(t.bytes, Relaxed);
        let mut gone = self.gone.lock().unwrap_or_else(|e| e.into_inner());
        gone.push_back(Gone { frame: self.frame.load(Relaxed), held: false, tex: t });
    }

    /// How many bytes were given up and are not gone yet.
    pub(crate) fn given_up(&self) -> u64 {
        self.gone.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|g| g.tex.bytes).sum()
    }

    /// The engine is about to make a texture the card writes. If much was given up and waits for its frames to pass, that goes first: when a setting
    /// wants other pictures it gives up 2 GB and makes as much in one frame, more than a card has beside the rest; and whoever goes through such a
    /// setting's values in a menu would have one set more with each of them, until there is no memory at all.
    ///
    /// The engine puts the new ones into the memory of the old, so at this moment nobody uses them any more, neither the card nor who records for it.
    /// (Later, when lists are begun again, there is no such moment: they may look at places that still show an old one.)
    pub(crate) fn make_room(&self) {
        let much = || self.waiting.load(Relaxed) >= self.enough.load(Relaxed);
        if !much() {
            return;
        }
        let Some(room) = self.room.get() else { return };
        let mut in_vain = self.in_vain.lock().unwrap_or_else(|e| e.into_inner());
        let frame = Some(self.frame.load(Relaxed));
        // (Another thread may have made room meanwhile, or waited in vain.)
        if !much() || *in_vain == frame {
            return;
        }
        let these: HashSet<u32> = self.gone.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|g| g.tex.id).collect();
        let began = Instant::now();
        let still = room(&these);
        let after = began.elapsed().as_secs_f32() * 1e3;
        if let Err([unsent, sent]) = still {
            *in_vain = frame;
            tracing::warn!(
                "PC renderer: pictures anew: {} given up wait for their frames: {unsent} lists were not sent, the card had {sent}, after {after:.1} ms",
                these.len()
            );
            return;
        }
        let (mut went, mut held) = (Vec::new(), 0);
        {
            let mut gone = self.gone.lock().unwrap_or_else(|e| e.into_inner());
            for mut g in std::mem::take(&mut *gone) {
                // Who still has one may begin a list with it: that waits as before. (Nobody comes to have one any more.)
                if these.contains(&g.tex.id) && !g.held {
                    self.waiting.fetch_sub(g.tex.bytes, Relaxed);
                    g.held = Arc::strong_count(&g.tex) > 1;
                    held += if g.held { g.tex.bytes } else { 0 };
                }
                if these.contains(&g.tex.id) && Arc::strong_count(&g.tex) == 1 { went.push(g.tex) } else { gone.push_back(g) }
            }
        }
        let (count, bytes) = (went.len(), went.iter().map(|t| t.bytes).sum::<u64>());
        // (Released outside the lock.)
        drop(went);
        tracing::info!(
            "PC renderer: pictures anew: {count} given up went before others are made, {} MiB (and {} are held), after {after:.1} + {:.1} ms",
            bytes >> 20,
            held >> 20,
            began.elapsed().as_secs_f32() * 1e3 - after
        );
    }

    /// The texture of an object, if it has one.
    #[inline]
    pub(crate) fn get(&self, object: usize) -> Option<Arc<Tex>> {
        self.by_object.read().unwrap_or_else(|e| e.into_inner()).get(&object).cloned()
    }

    /// A texture in memory at `address` is ours because something is copied into it.
    pub(crate) fn copied(&self, address: u64, object: usize) {
        if address != 0 {
            self.copied.write().unwrap_or_else(|e| e.into_inner()).insert(address, object);
        }
    }
    /// Its object, for a view that names it by the address.
    pub(crate) fn copied_at(&self, address: u64) -> Option<usize> {
        let object = *self.copied.read().unwrap_or_else(|e| e.into_inner()).get(&address)?;
        self.get(object).map(|_| object)
    }

    /// A frame ended: what was released [`FRAMES`] ago is used by no list.
    pub(crate) fn frame(&self) {
        let now = self.frame.fetch_add(1, Relaxed) + 1;
        let mut done = Vec::new();
        {
            let mut gone = self.gone.lock().unwrap_or_else(|e| e.into_inner());
            while gone.front().is_some_and(|g| g.frame + FRAMES <= now) {
                done.extend(gone.pop_front());
            }
        }
        self.waiting.fetch_sub(done.iter().filter(|g| !g.held).map(|g| g.tex.bytes).sum(), Relaxed);
        self.tell_of_many(done.iter().map(|g| g.tex.bytes).sum());
        if !done.is_empty() {
            let mut rec = self.reclaimed.lock().unwrap_or_else(|e| e.into_inner());
            if !rec.is_empty() {
                for g in &done {
                    rec.remove(&g.tex.id);
                }
            }
        }
        // (Freed outside the lock; offload to `pc-frees` unless VRAM is short.)
        if !done.is_empty() {
            super::slow::freed(done);
        }
        if super::strayed::take_reclaim()
            && super::strayed::bytes() >= super::strayed::RECLAIM_OUTSIDE
            && super::card::memory().is_some_and(|[used, room, _]| used.saturating_add(super::strayed::RECLAIM_ROOM) <= room)
        {
            let items = self.unreclaimed_pageables();
            if !items.is_empty() {
                let began = Instant::now();
                let (count, bytes) = super::strayed::reclaim_pageables(&self.cards.device, &items);
                if count > 0 {
                    tracing::info!(
                        count,
                        reclaimed_mib = bytes >> 20,
                        ms = format_args!("{:.1}", began.elapsed().as_secs_f32() * 1e3),
                        "PC renderer: promoted spilled render targets back to local VRAM residency"
                    );
                }
            }
        }
    }

    fn unreclaimed_pageables(&self) -> Vec<(ID3D12Pageable, u64)> {
        let by_obj = self.by_object.read().unwrap_or_else(|e| e.into_inner());
        let mut rec = self.reclaimed.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        for t in by_obj.values() {
            if !rec.insert(t.id) {
                continue;
            }
            if let Ok(p) = t.resource.cast::<ID3D12Pageable>() {
                out.push((p, t.bytes));
            }
            for twin in t.twins.iter().flatten() {
                if let Ok(p) = twin.cast::<ID3D12Pageable>() {
                    out.push((p, 0));
                }
            }
        }
        out
    }

    /// The log hears of a frame in which the game made its pictures anew (after some of its settings changed): both the old and the new ones take
    /// memory of the card for a while.
    fn tell_of_many(&self, freed: u64) {
        let c = &self.counts;
        let [made, given_up] = [&c.bytes, &c.given_up].map(|n| n.load(Relaxed));
        let [made, given_up] = [made - c.before[0].swap(made, Relaxed), given_up - c.before[1].swap(given_up, Relaxed)].map(|n| n >> 20);
        let freed = freed >> 20;
        if made.max(given_up).max(freed) >= MANY {
            let memory = super::card::memory().map(super::card::memory_line).unwrap_or_default();
            tracing::info!("PC renderer: pictures anew in frame {}: {made} MiB made, {given_up} given up, {freed} freed; {memory}", self.frame.load(Relaxed));
        }
    }

    /// Every texture there is, for the debug view.
    pub(crate) fn all(&self) -> Vec<(usize, Arc<Tex>)> {
        self.by_object.read().unwrap_or_else(|e| e.into_inner()).iter().map(|(&o, t)| (o, t.clone())).collect()
    }

    /// The one with this number.
    pub(super) fn numbered(&self, id: u32) -> Option<Arc<Tex>> {
        self.by_object.read().unwrap_or_else(|e| e.into_inner()).values().find(|t| t.id == id).cloned()
    }

    /// The bytes of those that are there.
    pub(super) fn bytes_there(&self) -> u64 {
        self.by_object.read().unwrap_or_else(|e| e.into_inner()).values().map(|t| t.bytes).sum()
    }

    pub(crate) fn line(&self) -> String {
        let c = &self.counts;
        let (there, bytes) = self.by_object.read().unwrap_or_else(|e| e.into_inner()).values().fold((0, 0), |(n, all), t| (n + 1, all + t.bytes));
        format!(
            "textures: {there} there with {} MiB; {} made ({} at a used address, {} released, {} failed, {} depth ones with another for shaders to write, {} in place of a file's; opt-clear {} xbox + {} fallback; dcc {} narrowed / {} proactive-wide / {} reactive-widened), {} MiB asked for in all; {} the title's processor \
             reads, for which {} copies carried {} MiB ({} put off by a frame)",
            bytes >> 20,
            c.made.load(Relaxed),
            c.again.load(Relaxed),
            c.released.load(Relaxed),
            c.failed.load(Relaxed),
            c.twins.load(Relaxed),
            c.taken_over.load(Relaxed),
            c.opt_clear_xbox.load(Relaxed),
            c.opt_clear_fallback.load(Relaxed),
            c.dcc_narrowed.load(Relaxed),
            c.dcc_wide_proactive.load(Relaxed),
            c.dcc_widened_reactive.load(Relaxed),
            c.bytes.load(Relaxed) >> 20,
            c.in_place.load(Relaxed),
            c.rows.load(Relaxed),
            c.row_bytes.load(Relaxed) >> 20,
            c.rows_later.load(Relaxed)
        )
    }
}

/// A view description from its words.
pub(crate) fn as_desc<T, const N: usize>(words: &[u32; N]) -> T {
    assert!(size_of::<T>() <= size_of::<[u32; N]>());
    // SAFETY: the D3D12 view descriptions are plain words in this order (`decode`'s test holds the layout to it).
    unsafe { words.as_ptr().cast::<T>().read_unaligned() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::testgpu::Gpu;

    thread_local! {
        /// What another thread does while a texture is made and not known yet ([`Textures::of`]).
        pub(super) static MEANWHILE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    }

    fn words(dimension: u32, width: u32, height: u32, depth: u32, mips: u32, format: u32, samples: u32, flags: u32) -> [u32; 14] {
        [dimension, 0, 0, 0, width, 0, height, depth | mips << 16, format, samples, 0, 0, flags, 0]
    }

    #[test]
    fn a_description_reads_as_the_api_lays_it_out() {
        let d = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE3D,
            Alignment: 65536,
            Width: 64,
            Height: 32,
            DepthOrArraySize: 16,
            MipLevels: 3,
            Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        };
        // SAFETY: 56 bytes of plain data.
        let w: [u32; 14] = unsafe { std::mem::transmute(d) };
        let s = Shape::of(&w);
        assert_eq!((s.dimension, s.width, s.height, s.depth, s.mips, s.format, s.samples, s.flags), (4, 64, 32, 16, 3, 10, 1, 4));
        assert!(s.volume() && s.slices() == 1 && s.drawn());
    }

    /// While one thread makes a texture others find theirs, and the same one if they want it: the first in stays.
    #[test]
    fn nobody_waits_while_a_texture_is_made() {
        let Some(gpu) = Gpu::get() else { return };
        let all = Arc::new(Textures::new(&gpu.device).expect("textures"));
        let born = Arc::new(Mutex::new(Vec::new()));
        let told = born.clone();
        all.on_birth(Box::new(move |object| told.lock().unwrap().push(object)));
        let shape = words(3, 64, 64, 1, 1, 10, 1, TARGET);
        let other = all.of(0x1000, &shape).unwrap();
        // (A lock held here would stop this thread for good.)
        let (find, seen) = (all.clone(), Arc::new(Mutex::new(None)));
        let first = seen.clone();
        MEANWHILE.set(Some(Box::new(move || {
            assert_eq!(find.get(0x1000).map(|t| t.id), Some(other.id));
            assert!(find.get(0x2000).is_none());
            *first.lock().unwrap() = find.of(0x2000, &shape);
        })));
        let mine = all.of(0x2000, &shape).unwrap();
        let first = seen.lock().unwrap().take().expect("made meanwhile");
        assert!(Arc::ptr_eq(&mine, &first) && Arc::ptr_eq(&mine, &all.get(0x2000).unwrap()));
        assert_eq!(*born.lock().unwrap(), [0x1000, 0x2000]);
        let c = &all.counts;
        assert_eq!([&c.made, &c.again, &c.released].map(|n| n.load(Relaxed)), [2, 0, 0]);
        // One of another shape is put in its place, and the one before goes with the frames.
        let next = all.of(0x2000, &words(3, 128, 64, 1, 1, 10, 1, TARGET)).unwrap();
        assert!(next.id != first.id && all.given_up() == first.bytes);
        assert_eq!([&c.made, &c.again].map(|n| n.load(Relaxed)), [3, 1]);
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    /// Every kind of texture the game draws into, made on the card, with views of every kind made of it: the debug layer has no word
    /// against any (`HUSTLER_D3D_DEBUG=1`), and formats turn out as the views need them.
    #[test]
    fn textures_and_their_views_are_what_the_card_takes() {
        let Some(gpu) = Gpu::get() else { return };
        let all = Textures::new(&gpu.device).expect("textures");
        // SAFETY: heaps of our own; views of live textures.
        unsafe {
            let heap = |ty| -> D3D12_CPU_DESCRIPTOR_HANDLE {
                let h: ID3D12DescriptorHeap =
                    gpu.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: ty, NumDescriptors: 1, ..Default::default() }).expect("heap");
                let at = h.GetCPUDescriptorHandleForHeapStart();
                std::mem::forget(h);
                at
            };
            let (views, targets, depths) = (heap(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV), heap(D3D12_DESCRIPTOR_HEAP_TYPE_RTV), heap(D3D12_DESCRIPTOR_HEAP_TYPE_DSV));
            let cases = [
                (words(3, 256, 256, 1, 1, 10, 1, TARGET | UNORDERED), "a half-float target shaders write"),
                (words(3, 256, 256, 1, 9, 29, 1, TARGET | UNORDERED), "an sRGB target shaders write"),
                (words(3, 256, 256, 1, 1, 91, 1, TARGET), "a BGRA sRGB target"),
                (words(3, 256, 256, 4, 1, 40, 1, DEPTH), "a depth array"),
                (words(3, 256, 256, 1, 1, 20, 1, DEPTH | UNORDERED), "depth with a stencil plane the title says shaders write"),
                (words(3, 256, 256, 1, 1, 55, 1, DEPTH), "16-bit depth"),
                (words(3, 128, 128, 6, 1, 53, 1, DEPTH | UNORDERED), "16-bit depth shaders write"),
                (words(3, 128, 128, 1, 1, 40, 1, DEPTH | UNORDERED), "32-bit depth shaders write"),
                (words(3, 256, 128, 1, 1, 118, 1, DEPTH | UNORDERED), "16-bit depth with stencil shaders write"),
                (words(3, 256, 256, 1, 1, 42, 1, UNORDERED), "whole numbers read as shared exponents"),
                (words(3, 256, 256, 1, 1, 67, 1, TARGET), "shared exponents rendered to"),
                (words(4, 64, 64, 64, 4, 10, 1, UNORDERED), "a volume"),
                (words(3, 256, 256, 6, 3, 26, 1, TARGET | UNORDERED), "a cube"),
                (words(3, 256, 256, 1, 1, 27, 1, TARGET | UNORDERED), "a typeless one"),
                (words(2, 256, 1, 1, 1, 41, 1, UNORDERED), "one dimension"),
                (words(3, 256, 256, 1, 1, 61, 1, TARGET | UNORDERED), "one channel of eight bits"),
                (words(3, 256, 256, 1, 1, 24, 1, TARGET | UNORDERED), "ten bits a channel"),
                (words(3, 256, 256, 1, 1, 10, 4, TARGET), "four samples"),
            ];
            for (n, (w, name)) in cases.iter().enumerate() {
                let t = all.of(0x1000 + n, w).unwrap_or_else(|| panic!("{name}: not made: {:?} {:?}", all.failed.lock().unwrap(), gpu.complaints()));
                assert!(Arc::ptr_eq(&t, &all.of(0x1000 + n, w).unwrap()), "{name}: made twice");
                // A view of everything needs a format where the texture has none itself.
                let typed = |w: &mut Option<[u32; 10]>, unordered: bool| {
                    if typeless(t.format) && !t.depth() {
                        let mut all = t.whole(unordered);
                        all[0] = 28;
                        *w = Some(all);
                    }
                };
                let mut asked = None;
                typed(&mut asked, false);
                let (d, _) = t.view(asked.as_ref(), false).unwrap_or_else(|| panic!("{name}: no shader view"));
                gpu.device.CreateShaderResourceView(&t.resource, Some(&as_desc::<D3D12_SHADER_RESOURCE_VIEW_DESC, 10>(&d)), views);
                for cast in t.casts.iter().copied() {
                    let mut asked = t.whole(false);
                    asked[0] = cast;
                    let (d, _) = t.view(Some(&asked), false).unwrap_or_else(|| panic!("{name}: no view as {cast}"));
                    gpu.device.CreateShaderResourceView(&t.resource, Some(&as_desc::<D3D12_SHADER_RESOURCE_VIEW_DESC, 10>(&d)), views);
                }
                if t.written() {
                    let mut asked = None;
                    typed(&mut asked, true);
                    let (d, _) = t.view(asked.as_ref(), true).unwrap_or_else(|| panic!("{name}: no unordered view"));
                    gpu.device.CreateUnorderedAccessView(t.viewed(true, 0), None, Some(&as_desc::<D3D12_UNORDERED_ACCESS_VIEW_DESC, 10>(&d)), views);
                } else {
                    assert!(t.view(None, true).is_none(), "{name}");
                }
                if t.flags & TARGET != 0 {
                    let mut asked = None;
                    if t.format == 27 {
                        asked = Some([28, 4, 0, 0, 0, 0]);
                    }
                    let (d, _) = t.target_view(asked.as_ref(), false).unwrap_or_else(|| panic!("{name}: no target view"));
                    gpu.device.CreateRenderTargetView(&t.resource, Some(&as_desc::<D3D12_RENDER_TARGET_VIEW_DESC, 6>(&d)), targets);
                }
                if t.flags & DEPTH != 0 {
                    let (d, _) = t.target_view(None, true).unwrap_or_else(|| panic!("{name}: no depth view"));
                    gpu.device.CreateDepthStencilView(&t.resource, Some(&as_desc::<D3D12_DEPTH_STENCIL_VIEW_DESC, 6>(&d)), depths);
                }
                let said = gpu.complaints();
                assert!(said.is_empty(), "{name}: {:?} casts {:?}: {}", t.format, t.casts, said.join(" | "));
            }
            // The stencil plane, named by its format alone.
            let t = all.of(0x1004, &cases[4].0).unwrap();
            let mut stencil = t.whole(false);
            stencil[0] = 22;
            let (d, part) = t.view(Some(&stencil), false).expect("the stencil plane");
            assert_eq!((d[0], d[6], part.plane, t.planes), (22, 1, 1, 2));
            gpu.device.CreateShaderResourceView(&t.resource, Some(&as_desc::<D3D12_SHADER_RESOURCE_VIEW_DESC, 10>(&d)), views);
            // The engine's 16-bit depth with stencil: compute programs write its halves as 16-bit numbers and as bytes, others read the
            // stencil as bytes, in red.
            let (n, _) = cases.iter().enumerate().find(|(_, c)| c.0[8] == 118).expect("a case");
            let t = all.of(0x1000 + n, &cases[n].0).unwrap();
            for (asked, plane, is, dimension) in [(56, 0, 41, 4), (62, 1, 62, 4), (62, 0, 62, 4), (62, 1, 62, 5)] {
                let asked = if dimension == 4 { [asked, 4, 0, plane, 0, 0, 0, 0, 0, 0] } else { [asked, 5, 0, 0, 1, plane, 0, 0, 0, 0] };
                let (d, part) = t.view(Some(&asked), true).expect("a half shaders write");
                assert_eq!((d[0], part.plane, d[if dimension == 4 { 3 } else { 5 }]), (is, u32::from(is == 62), 0));
                let of = t.viewed(true, part.plane);
                gpu.device.CreateUnorderedAccessView(of, None, Some(&as_desc::<D3D12_UNORDERED_ACCESS_VIEW_DESC, 10>(&d)), views);
            }
            let mut asked = t.whole(false);
            (asked[0], asked[6]) = (62, 1);
            let (d, part) = t.view(Some(&asked), false).expect("the stencil as bytes");
            assert_eq!((d[0], d[2] & 0xfff, d[6], part.plane), (22, 0o5441, 1, 1));
            gpu.device.CreateShaderResourceView(&t.resource, Some(&as_desc::<D3D12_SHADER_RESOURCE_VIEW_DESC, 10>(&d)), views);
            let said = gpu.complaints();
            assert!(said.is_empty(), "{}", said.join(" | "));
            gpu.device.GetDeviceRemovedReason().expect("every view was one the card takes");
        }
        // An address used again with another shape is another texture; a released one goes.
        let first = all.of(0x1000, &cases_first()).unwrap();
        let other = all.of(0x1000, &words(3, 128, 128, 1, 1, 10, 1, TARGET)).unwrap();
        assert_ne!(first.id, other.id);
        // (Word of the first one that comes late does not take the second away.)
        all.released(0x1000, first.id);
        assert_eq!(all.get(0x1000).map(|t| t.id), Some(other.id));
        all.released(0x1000, other.id);
        assert!(all.get(0x1000).is_none());
        assert_eq!((all.counts.again.load(Relaxed), all.counts.released.load(Relaxed), all.counts.failed.load(Relaxed)), (1, 1, 0));
        println!("{}", all.line());
    }

    fn cases_first() -> [u32; 14] {
        words(3, 256, 256, 1, 1, 10, 1, TARGET | UNORDERED)
    }

    #[test]
    fn optimized_clear_value_rules_and_live_gpu_fast_clears() {
        assert_eq!(size_of::<D3D12_CLEAR_VALUE>(), 20, "D3D12_CLEAR_VALUE ABI must be 5 u32 words");

        // Env flag parsers: opt-clear defaults ON, SafeAuto DCC casts defaults ON (off/0 rollback).
        assert!(parse_opt_clear_flag(None));
        assert!(parse_opt_clear_flag(Some("1")));
        assert!(parse_opt_clear_flag(Some("true")));
        assert!(!parse_opt_clear_flag(Some("0")));
        assert!(!parse_opt_clear_flag(Some("FALSE")));
        assert!(!parse_opt_clear_flag(Some("off")));
        assert_eq!(parse_dcc_casts_mode(None), DccCastsMode::SafeAuto);
        assert_eq!(parse_dcc_casts_mode(Some("safe")), DccCastsMode::SafeAuto);
        assert_eq!(parse_dcc_casts_mode(Some("AUTO")), DccCastsMode::SafeAuto);
        assert_eq!(parse_dcc_casts_mode(Some("0")), DccCastsMode::Off);
        assert_eq!(parse_dcc_casts_mode(Some("off")), DccCastsMode::Off);
        assert_eq!(parse_dcc_casts_mode(Some("FALSE")), DccCastsMode::Off);
        assert_eq!(parse_dcc_casts_mode(Some("1")), DccCastsMode::PureTargets);
        assert_eq!(parse_dcc_casts_mode(Some("pure")), DccCastsMode::PureTargets);
        assert_eq!(parse_dcc_casts_mode(Some("all")), DccCastsMode::AllTargets);
        assert_eq!(parse_dcc_casts_mode(Some("2")), DccCastsMode::AllTargets);

        // Pure clear-value resolution rules.
        assert!(build_optimized_clear_inner(28, TARGET, &[], None, false).is_none());
        assert!(build_optimized_clear_inner(28, UNORDERED, &[], None, true).is_none(), "UAV-only must never get clear value");
        assert!(build_optimized_clear_inner(28, 0, &[], None, true).is_none(), "SRV-only must never get clear value");

        // Depth: Xbox console format 118 -> typed D32_S8 (20), valid depth/stencil preserved; out-of-range/NaN falls back to 0.0/0.
        let (ds, origin) = build_optimized_clear_inner(19, DEPTH, &[], Some([118, 0.25f32.to_bits(), 0x0000_0007, 0, 0]), true).unwrap();
        assert_eq!(origin, ClearOrigin::Xbox);
        assert_eq!(ds.Format.0, 20);
        // SAFETY: DEPTH builds the DepthStencil variant.
        unsafe {
            assert_eq!(ds.Anonymous.DepthStencil.Depth, 0.25);
            assert_eq!(ds.Anonymous.DepthStencil.Stencil, 7);
        }
        let (ds_bad, origin_bad) = build_optimized_clear_inner(39, DEPTH, &[], Some([40, f32::NAN.to_bits(), 9, 0, 0]), true).unwrap();
        assert_eq!(origin_bad, ClearOrigin::Fallback);
        assert_eq!(ds_bad.Format.0, 40);
        // SAFETY: DEPTH builds the DepthStencil variant.
        unsafe {
            assert_eq!(ds_bad.Anonymous.DepthStencil.Depth, 0.0);
            assert_eq!(ds_bad.Anonymous.DepthStencil.Stencil, 0);
        }
        let (ds_oor, origin_oor) = build_optimized_clear_inner(53, DEPTH, &[], Some([55, 1.5f32.to_bits(), 1, 0, 0]), true).unwrap();
        assert_eq!(origin_oor, ClearOrigin::Fallback);
        assert_eq!(ds_oor.Format.0, 55);
        // SAFETY: DEPTH builds the DepthStencil variant.
        unsafe {
            assert_eq!(ds_oor.Anonymous.DepthStencil.Depth, 0.0);
        }

        // Color RT: exact Xbox format/color, castable SRGB, typeless RT, stand-in remapped, and NaN color fallback.
        let rgba = [0.25f32, 0.5, 0.75, 1.0];
        let raw_rt = [29u32, rgba[0].to_bits(), rgba[1].to_bits(), rgba[2].to_bits(), rgba[3].to_bits()];
        let (rt_cast, origin_cast) = build_optimized_clear_inner(28, TARGET | UNORDERED, &[29, 30, 31, 32], Some(raw_rt), true).unwrap();
        assert_eq!(origin_cast, ClearOrigin::Xbox);
        assert_eq!(rt_cast.Format.0, 29);
        // SAFETY: TARGET builds the Color variant.
        unsafe { assert_eq!(rt_cast.Anonymous.Color, rgba) };

        let (rt_standin, origin_standin) =
            build_optimized_clear_inner(10, TARGET, &[11, 12, 13, 14], Some([67, rgba[0].to_bits(), rgba[1].to_bits(), rgba[2].to_bits(), rgba[3].to_bits()]), true).unwrap();
        assert_eq!(origin_standin, ClearOrigin::Xbox);
        assert_eq!(rt_standin.Format.0, 10, "stand-in target must use stand-in typed format");
        // SAFETY: TARGET builds the Color variant.
        unsafe { assert_eq!(rt_standin.Anonymous.Color, rgba) };

        let (rt_typeless, origin_typeless) = build_optimized_clear_inner(27, TARGET, &[], None, true).unwrap();
        assert_eq!(origin_typeless, ClearOrigin::Fallback);
        assert_eq!(rt_typeless.Format.0, 28);
        // SAFETY: TARGET builds the Color variant.
        unsafe { assert_eq!(rt_typeless.Anonymous.Color, [0.0; 4]) };

        let (rt_nan, origin_nan) = build_optimized_clear_inner(28, TARGET, &[], Some([28, f32::INFINITY.to_bits(), 0, 0, 0]), true).unwrap();
        assert_eq!(origin_nan, ClearOrigin::Fallback);
        // SAFETY: TARGET builds the Color variant.
        unsafe { assert_eq!(rt_nan.Anonymous.Color, [0.0; 4]) };

        // Live GPU check: DCC cast narrowing + end-to-end resources::make -> Textures::of -> ClearRenderTargetView / ClearDepthStencilView.
        let Some(gpu) = Gpu::get() else { return };
        let all = Textures::new(&gpu.device).expect("textures");

        let float_rt = Shape::of(&words(3, 128, 128, 1, 1, 2, 1, TARGET));
        assert_eq!(all.plan_with_dcc(&float_rt, DccCastsMode::Off).1, vec![3, 4]);
        assert!(all.plan_with_dcc(&float_rt, DccCastsMode::PureTargets).1.is_empty(), "DCC strips integer casts on pure float RT");

        let hdr_rt = Shape::of(&words(3, 128, 128, 1, 1, 10, 1, TARGET));
        assert_eq!(all.plan_with_dcc(&hdr_rt, DccCastsMode::Off).1, vec![11, 12, 13, 14]);
        assert!(all.plan_with_dcc(&hdr_rt, DccCastsMode::PureTargets).1.is_empty(), "RDNA 2 DCC strips UNORM/SNORM/UINT/SINT from RGBA16F RT");

        let rgba_rt = Shape::of(&words(3, 128, 128, 1, 1, 28, 1, TARGET));
        assert_eq!(all.plan_with_dcc(&rgba_rt, DccCastsMode::Off).1, vec![29, 30, 31, 32]);
        assert_eq!(all.plan_with_dcc(&rgba_rt, DccCastsMode::PureTargets).1, vec![29], "RDNA 2 DCC keeps same-encoding UNORM<->SRGB twin only (strips SNORM/UINT/SINT)");

        let bgra_srgb_rt = Shape::of(&words(3, 128, 128, 1, 1, 91, 1, TARGET));
        assert_eq!(all.plan_with_dcc(&bgra_srgb_rt, DccCastsMode::PureTargets).1, vec![87], "BGRA sRGB keeps BGRA UNORM twin");

        let uav_rt = Shape::of(&words(3, 128, 128, 1, 1, 28, 1, TARGET | UNORDERED));
        assert_eq!(all.plan_with_dcc(&uav_rt, DccCastsMode::PureTargets).1, vec![29, 30, 31, 32], "PureTargets leaves TARGET|UNORDERED full cast list intact");
        assert_eq!(all.plan_with_dcc(&uav_rt, DccCastsMode::AllTargets).1, vec![29], "AllTargets narrows TARGET|UNORDERED to sRGB twin for full RDNA 2 DCC");
        assert_eq!(all.plan_with_dcc(&uav_rt, DccCastsMode::SafeAuto).1, vec![29], "SafeAuto narrows TARGET|UNORDERED to sRGB twin for full RDNA 2 DCC");
        assert!(all.plan_with_dcc(&uav_rt, DccCastsMode::SafeAuto).3, "SafeAuto marks narrowed RT");

        // Critical RX 6950 XT silicon trap: TYPELESS+UAV must keep explicit [28, 29] (never empty casts=None!).
        let typeless_uav_rt = Shape::of(&words(3, 128, 128, 1, 1, 27, 1, TARGET | UNORDERED));
        assert_eq!(all.plan_with_dcc(&typeless_uav_rt, DccCastsMode::SafeAuto).1, vec![28, 29], "SafeAuto preserves [28,29] on R8G8B8A8_TYPELESS+UAV");
        assert!(all.plan_with_dcc(&typeless_uav_rt, DccCastsMode::SafeAuto).3);
        let typeless_bgra = Shape::of(&words(3, 128, 128, 1, 1, 90, 1, TARGET | UNORDERED));
        assert_eq!(all.plan_with_dcc(&typeless_bgra, DccCastsMode::SafeAuto).1, vec![87, 91]);

        let rt_desc = words(3, 128, 128, 1, 1, 28, 1, TARGET);
        let ds_desc = words(3, 128, 128, 1, 1, 20, 1, DEPTH);
        let rt_obj = resources::make(
            resources::Of {
                desc: rt_desc,
                heap: [1, 0, 0, 1, 1],
                flags: 0,
                address: 0x1000_0000,
                clear: Some([28, 0.25f32.to_bits(), 0.5f32.to_bits(), 0.75f32.to_bits(), 1.0f32.to_bits()]),
                _memory: None,
            },
            None,
        );
        let ds_obj = resources::make(
            resources::Of {
                desc: ds_desc,
                heap: [1, 0, 0, 1, 1],
                flags: 0,
                address: 0x2000_0000,
                clear: Some([20, 0.0f32.to_bits(), 3, 0, 0]),
                _memory: None,
            },
            None,
        );
        let rt_tex = all.of(rt_obj, &rt_desc).expect("live RT with Xbox fast-clear");
        let ds_tex = all.of(ds_obj, &ds_desc).expect("live DSV with Xbox fast-clear");
        if opt_clear_enabled() {
            assert_eq!(all.counts.opt_clear_xbox.load(Relaxed), 2);
            assert_eq!(all.counts.opt_clear_fallback.load(Relaxed), 0);
        }

        // Record actual ClearRenderTargetView + ClearDepthStencilView into a command list and verify zero D3D12 complaints.
        // SAFETY: live D3D12 device, heaps, views, and command list owned by this test.
        unsafe {
            let rtv_heap: ID3D12DescriptorHeap = gpu
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 1, ..Default::default() })
                .expect("rtv heap");
            let dsv_heap: ID3D12DescriptorHeap = gpu
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_DSV, NumDescriptors: 1, ..Default::default() })
                .expect("dsv heap");
            let rtv = rtv_heap.GetCPUDescriptorHandleForHeapStart();
            let dsv = dsv_heap.GetCPUDescriptorHandleForHeapStart();
            let (rtv_words, _) = rt_tex.target_view(None, false).expect("rtv desc");
            let (dsv_words, _) = ds_tex.target_view(None, true).expect("dsv desc");
            gpu.device.CreateRenderTargetView(&rt_tex.resource, Some(&as_desc::<D3D12_RENDER_TARGET_VIEW_DESC, 6>(&rtv_words)), rtv);
            gpu.device.CreateDepthStencilView(&ds_tex.resource, Some(&as_desc::<D3D12_DEPTH_STENCIL_VIEW_DESC, 6>(&dsv_words)), dsv);

            gpu.run(|list| {
                let tex_barriers = [
                    D3D12_TEXTURE_BARRIER {
                        SyncBefore: D3D12_BARRIER_SYNC_NONE,
                        SyncAfter: D3D12_BARRIER_SYNC_RENDER_TARGET,
                        AccessBefore: D3D12_BARRIER_ACCESS_NO_ACCESS,
                        AccessAfter: D3D12_BARRIER_ACCESS_RENDER_TARGET,
                        LayoutBefore: rt_tex.home_layout(),
                        LayoutAfter: D3D12_BARRIER_LAYOUT_RENDER_TARGET,
                        pResource: std::mem::ManuallyDrop::new(Some(rt_tex.resource.clone())),
                        Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
                        Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
                    },
                    D3D12_TEXTURE_BARRIER {
                        SyncBefore: D3D12_BARRIER_SYNC_NONE,
                        SyncAfter: D3D12_BARRIER_SYNC_DEPTH_STENCIL,
                        AccessBefore: D3D12_BARRIER_ACCESS_NO_ACCESS,
                        AccessAfter: D3D12_BARRIER_ACCESS_DEPTH_STENCIL_WRITE,
                        LayoutBefore: ds_tex.home_layout(),
                        LayoutAfter: D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_WRITE,
                        pResource: std::mem::ManuallyDrop::new(Some(ds_tex.resource.clone())),
                        Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
                        Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
                    },
                ];
                let group = D3D12_BARRIER_GROUP {
                    Type: D3D12_BARRIER_TYPE_TEXTURE,
                    NumBarriers: tex_barriers.len() as u32,
                    Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: tex_barriers.as_ptr() },
                };
                list.Barrier(&[group]);
                list.ClearRenderTargetView(rtv, &[0.25, 0.5, 0.75, 1.0], None);
                list.ClearDepthStencilView(dsv, D3D12_CLEAR_FLAG_DEPTH | D3D12_CLEAR_FLAG_STENCIL, 0.0, 3, None);
                for mut b in tex_barriers {
                    std::mem::ManuallyDrop::drop(&mut b.pResource);
                }
            });
            let said = gpu.complaints();
            assert!(said.is_empty(), "{}", said.join(" | "));
            gpu.device.GetDeviceRemovedReason().expect("device healthy after fast clears");
        }
        assert!(all.line().contains("opt-clear"));
        super::super::objects::tests::call!(rt_obj, 0x10);
        super::super::objects::tests::call!(ds_obj, 0x10);
        assert_eq!(resources::clear(rt_obj), None);
        assert_eq!(resources::clear(ds_obj), None);
    }

    #[test]
    fn safe_auto_dcc_proactive_and_reactive_widening_live_gpu() {
        let Some(gpu) = Gpu::get() else { return };
        let all = Textures::new(&gpu.device).expect("textures");

        // Proactive unborn-view cross-encoding tracking: UINT view registered before birth -> allocates wide upfront.
        let proactive_desc = words(3, 128, 128, 1, 1, 28, 1, TARGET | UNORDERED);
        all.note_view_format(0xCAFE_0001, 28, 30, false);
        let proactive_tex = all.of(0xCAFE_0001, &proactive_desc).expect("proactive wide RT");
        assert!(!proactive_tex.dcc_narrowed, "proactive cross-encoding view must allocate wide upfront");
        assert!(proactive_tex.view(Some(&[30, 4, 0x1688, 0, 0, 1, 0, 0, 0, 0]), false).is_some(), "UINT view works immediately");
        if dcc_casts_mode() != DccCastsMode::Off {
            assert!(all.counts.dcc_wide_proactive.load(Relaxed) >= 1);
        }

        // Reactive self-healing widen_casts(): narrow RT born clean, then late cross-encoding UINT view arrives.
        let reactive_desc = words(3, 128, 128, 1, 1, 28, 1, TARGET | UNORDERED);
        let narrow_tex = all.of(0xCAFE_0002, &reactive_desc).expect("narrow SafeAuto RT");
        let uint_srv = [30u32, 4, 0x1688, 0, 0, 1, 0, 0, 0, 0];
        if narrow_tex.dcc_narrowed {
            assert!(narrow_tex.view(Some(&uint_srv), false).is_none());
            assert_eq!(narrow_tex.needs_wider_casts(Some(&uint_srv), false), Some(30));
            let widened = all.widen_casts(0xCAFE_0002, &reactive_desc, 30).expect("reactive widen");
            assert!(!widened.dcc_narrowed);
            assert_ne!(widened.id, narrow_tex.id);
            let (w_words, _) = widened.view(Some(&uint_srv), false).expect("UINT SRV valid after reactive widen");
            // SAFETY: live D3D12 device and descriptor heap owned by this test.
            unsafe {
                let srv_heap: ID3D12DescriptorHeap = gpu
                    .device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 1, ..Default::default() })
                    .expect("srv heap");
                gpu.device.CreateShaderResourceView(&widened.resource, Some(&as_desc::<D3D12_SHADER_RESOURCE_VIEW_DESC, 10>(&w_words)), srv_heap.GetCPUDescriptorHandleForHeapStart());
            }
            assert!(all.counts.dcc_widened_reactive.load(Relaxed) >= 1);
            let next_same_shape = all.of(0xCAFE_0003, &reactive_desc).expect("remembers wide shape");
            assert!(!next_same_shape.dcc_narrowed);
            all.let_go(0xCAFE_0003, 0);
        }
        // TYPELESS + UAV happy path (keeps [28, 29]) + reactive widening to UINT (30)!
        let typeless_desc = words(3, 128, 128, 1, 1, 27, 1, TARGET | UNORDERED);
        let tl_tex = all.of(0xCAFE_0004, &typeless_desc).expect("TYPELESS+UAV RT");
        if tl_tex.dcc_narrowed {
            assert_eq!(tl_tex.casts, vec![28, 29]);
            assert!(tl_tex.view(Some(&[28, 4, 0x1688, 0, 0, 1, 0, 0, 0, 0]), false).is_some());
            assert!(tl_tex.view(Some(&uint_srv), false).is_none());
            let tl_wide = all.widen_casts(0xCAFE_0004, &typeless_desc, 30).expect("widened typeless");
            assert!(tl_wide.casts.is_empty());
            assert!(tl_wide.view(Some(&uint_srv), false).is_some());
        }
        all.let_go(0xCAFE_0001, 0);
        all.let_go(0xCAFE_0002, 0);
        all.let_go(0xCAFE_0004, 0);
        assert!(all.line().contains("dcc "));
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    #[test]
    fn wave21_readonly_dsv_and_depth_srv_sample_simultaneously_with_zero_debug_errors() {
        use super::super::layouts::Range;
        use super::super::pipelines::tests::compiled;
        use windows::Win32::Foundation::RECT;
        use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;

        // 1. Env kill-switch (`DARNER_READONLY_DEPTH=0`) and single-plane stencil-flag guard.
        assert!(readonly_depth_enabled_for(None));
        assert!(readonly_depth_enabled_for(Some("1")));
        assert!(!readonly_depth_enabled_for(Some("0")));
        assert!(!readonly_depth_enabled_for(Some("off")));
        assert!(!readonly_depth_enabled_for(Some("FALSE")));

        let Some(gpu) = Gpu::get() else { return };
        let _ = gpu.complaints();
        let all = Textures::new(&gpu.device).expect("textures");

        // Single-plane D32_FLOAT (`format=39`, `planes=1`) must NEVER set `READ_ONLY_STENCIL` (bit 1).
        let d32_tex = all.of(0xD320_0001, &words(3, 4, 4, 1, 1, 40, 1, DEPTH)).expect("D32_FLOAT depth");
        let d32_w = d32_tex.readonly_dsv_words(&Range::whole(&d32_tex), true, true).expect("D32 readonly DSV words");
        assert_eq!(d32_w[0], 40);
        assert_eq!(d32_w[2], D3D12_DSV_FLAG_READ_ONLY_DEPTH.0 as u32, "single-plane depth must not set READ_ONLY_STENCIL");

        // 2-plane D32_FLOAT_S8X24_UINT (`format=20`, `DEPTH | UNORDERED` with twins!) sets BOTH read-only flags.
        let ds_tex = all.of(0xD328_0001, &words(3, 4, 4, 1, 1, 20, 1, DEPTH | UNORDERED)).expect("D32S8 depth");
        assert!(ds_tex.twins[0].is_some(), "DEPTH|UNORDERED texture has UAV twins");
        let ro_w = ds_tex.readonly_dsv_words(&Range::whole(&ds_tex), true, true).expect("D32S8 readonly DSV words");
        assert_eq!(ro_w[0], 20);
        assert_eq!(ro_w[2], (D3D12_DSV_FLAG_READ_ONLY_DEPTH | D3D12_DSV_FLAG_READ_ONLY_STENCIL).0 as u32);
        let rw_w = ds_tex.readonly_dsv_words(&Range::whole(&ds_tex), false, false).expect("D32S8 writable DSV words");
        assert_eq!(rw_w[2], 0);
        let (srv_w, _) = ds_tex.view(None, false).expect("depth SRV words");

        // Live GPU execution: HTILE fast-clear depth=0.0, write left-half=0.75 and right-half=0.25, transition ONCE to
        // DIRECT_QUEUE_GENERIC_READ, then depth-test (z=0.50, DepthWriteMask=ZERO, LESS) AND sample the EXACT
        // SAME live depth buffer as an SRV in the pixel shader with ZERO CopyResource and ZERO debug complaints!
        const VS_WRITE: &str = "
            float4 main(uint id : SV_VertexID) : SV_Position {
                float3 p[12] = {
                    float3(-1, 1, 0.75), float3(0, 1, 0.75), float3(-1, -1, 0.75),
                    float3(0, 1, 0.75), float3(0, -1, 0.75), float3(-1, -1, 0.75),
                    float3(0, 1, 0.25), float3(1, 1, 0.25), float3(0, -1, 0.25),
                    float3(1, 1, 0.25), float3(1, -1, 0.25), float3(0, -1, 0.25)
                };
                return float4(p[id], 1);
            }";
        const VS_FULL: &str = "
            float4 main(uint id : SV_VertexID) : SV_Position {
                float2 p[3] = { float2(-1, 1), float2(3, 1), float2(-1, -3) };
                return float4(p[id], 0.50, 1);
            }";
        const PS_SAMPLE_DEPTH: &str = "
            Texture2D<float> depthTex : register(t0);
            float main(float4 pos : SV_Position) : SV_Target {
                return depthTex.Load(int3(pos.xy, 0));
            }";
        let (Some(vs_write), Some(vs_full), Some(ps_sample)) = (compiled("vs_6_0", VS_WRITE), compiled("vs_6_0", VS_FULL), compiled("ps_6_0", PS_SAMPLE_DEPTH)) else {
            all.let_go(0xD320_0001, 0);
            all.let_go(0xD328_0001, 0);
            return;
        };
        let rt_tex = all.of(0xCC00_0001, &words(3, 4, 4, 1, 1, 41, 1, TARGET)).expect("R32_FLOAT RT");
        // SAFETY: live D3D12 device and isolated test heaps/resources.
        unsafe {
            let range = D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                NumDescriptors: 1,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: 0,
            };
            let param = D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 1, pDescriptorRanges: &range },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            };
            let rs_desc = D3D12_ROOT_SIGNATURE_DESC { NumParameters: 1, pParameters: &param, ..Default::default() };
            let mut blob = None;
            D3D12SerializeRootSignature(&rs_desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None).unwrap();
            let blob = blob.unwrap();
            let rs_bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let rs: ID3D12RootSignature = gpu.device.CreateRootSignature(0, rs_bytes).expect("RS");

            let mk_pso = |vs: &[u8], ps: Option<&[u8]>, write_depth: bool, func: D3D12_COMPARISON_FUNC, has_rt: bool| -> ID3D12PipelineState {
                let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::ManuallyDrop::new(Some(rs.clone())),
                    VS: D3D12_SHADER_BYTECODE { pShaderBytecode: vs.as_ptr().cast(), BytecodeLength: vs.len() },
                    PS: ps.map_or(D3D12_SHADER_BYTECODE::default(), |p| D3D12_SHADER_BYTECODE { pShaderBytecode: p.as_ptr().cast(), BytecodeLength: p.len() }),
                    BlendState: D3D12_BLEND_DESC {
                        RenderTarget: [D3D12_RENDER_TARGET_BLEND_DESC { RenderTargetWriteMask: 0xf, ..Default::default() }; 8],
                        ..Default::default()
                    },
                    SampleMask: u32::MAX,
                    RasterizerState: D3D12_RASTERIZER_DESC { FillMode: D3D12_FILL_MODE_SOLID, CullMode: D3D12_CULL_MODE_NONE, DepthClipEnable: true.into(), ..Default::default() },
                    DepthStencilState: D3D12_DEPTH_STENCIL_DESC {
                        DepthEnable: true.into(),
                        DepthWriteMask: if write_depth { D3D12_DEPTH_WRITE_MASK_ALL } else { D3D12_DEPTH_WRITE_MASK_ZERO },
                        DepthFunc: func,
                        ..Default::default()
                    },
                    PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                    NumRenderTargets: u32::from(has_rt),
                    DSVFormat: DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    ..Default::default()
                };
                if has_rt {
                    desc.RTVFormats[0] = DXGI_FORMAT_R32_FLOAT;
                }
                let pso = gpu.device.CreateGraphicsPipelineState(&desc).expect("PSO");
                let _ = std::mem::ManuallyDrop::into_inner(desc.pRootSignature);
                pso
            };
            let pso_write = mk_pso(&vs_write, None, true, D3D12_COMPARISON_FUNC_ALWAYS, false);
            let pso_ro = mk_pso(&vs_full, Some(&ps_sample), false, D3D12_COMPARISON_FUNC_LESS, true);

            let dsv_heap: ID3D12DescriptorHeap = gpu.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_DSV,
                NumDescriptors: 2,
                ..Default::default()
            }).unwrap();
            let dsv_step = gpu.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_DSV) as usize;
            let dsv_rw = dsv_heap.GetCPUDescriptorHandleForHeapStart();
            let dsv_ro = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: dsv_rw.ptr + dsv_step };
            gpu.device.CreateDepthStencilView(&ds_tex.resource, Some(&as_desc::<D3D12_DEPTH_STENCIL_VIEW_DESC, 6>(&rw_w)), dsv_rw);
            gpu.device.CreateDepthStencilView(&ds_tex.resource, Some(&as_desc::<D3D12_DEPTH_STENCIL_VIEW_DESC, 6>(&ro_w)), dsv_ro);

            let rtv_heap: ID3D12DescriptorHeap = gpu.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: 1,
                ..Default::default()
            }).unwrap();
            let rtv = rtv_heap.GetCPUDescriptorHandleForHeapStart();
            gpu.device.CreateRenderTargetView(&rt_tex.resource, None, rtv);

            let srv_heap: ID3D12DescriptorHeap = gpu.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 1,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                ..Default::default()
            }).unwrap();
            gpu.device.CreateShaderResourceView(&ds_tex.resource, Some(&as_desc::<D3D12_SHADER_RESOURCE_VIEW_DESC, 10>(&srv_w)), srv_heap.GetCPUDescriptorHandleForHeapStart());

            let readback = crate::render::testgpu::committed(&gpu.device, D3D12_HEAP_TYPE_READBACK, 1024, D3D12_RESOURCE_FLAG_NONE);
            let ds_home = ds_tex.home_layout();
            let rt_home = rt_tex.home_layout();
            let tb = |res: &ID3D12Resource, sb, sa, ab, aa, lb, la| D3D12_TEXTURE_BARRIER {
                SyncBefore: sb,
                SyncAfter: sa,
                AccessBefore: ab,
                AccessAfter: aa,
                LayoutBefore: lb,
                LayoutAfter: la,
                pResource: std::mem::transmute_copy(res),
                Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
                Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
            };
            let emit_barriers = |l: &ID3D12GraphicsCommandList7, b: &[D3D12_TEXTURE_BARRIER]| {
                let g = [D3D12_BARRIER_GROUP {
                    Type: D3D12_BARRIER_TYPE_TEXTURE,
                    NumBarriers: b.len() as u32,
                    Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: b.as_ptr() },
                }];
                l.Barrier(&g);
            };

            gpu.run(|l| {
                // Pass 1: Home -> DepthWrite / RenderTarget, HTILE fast-clear depth=0.0 & RT=0.0, write left=0.75, right=0.25.
                emit_barriers(l, &[
                    tb(&ds_tex.resource, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_SYNC_DEPTH_STENCIL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_ACCESS_DEPTH_STENCIL_WRITE, ds_home, D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_WRITE),
                    tb(&rt_tex.resource, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_SYNC_RENDER_TARGET, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_ACCESS_RENDER_TARGET, rt_home, D3D12_BARRIER_LAYOUT_RENDER_TARGET),
                ]);
                l.ClearDepthStencilView(dsv_rw, D3D12_CLEAR_FLAG_DEPTH | D3D12_CLEAR_FLAG_STENCIL, 0.0, 0, None);
                l.ClearRenderTargetView(rtv, &[0.0; 4], None);
                l.RSSetViewports(&[D3D12_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: 4.0, Height: 4.0, MinDepth: 0.0, MaxDepth: 1.0 }]);
                l.RSSetScissorRects(&[RECT { left: 0, top: 0, right: 4, bottom: 4 }]);
                l.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                l.SetGraphicsRootSignature(&rs);
                l.SetPipelineState(&pso_write);
                l.OMSetRenderTargets(0, None, false, Some(&dsv_rw));
                l.DrawInstanced(12, 1, 0, 0);

                // Pass 2: Single Enhanced Barrier DepthWrite -> DIRECT_QUEUE_GENERIC_READ (ZERO twin copy!).
                // Simultaneously depth-test (z=0.35 < depth, DepthWriteMask=ZERO) + sample live depth SRV!
                emit_barriers(l, &[tb(
                    &ds_tex.resource,
                    D3D12_BARRIER_SYNC_DEPTH_STENCIL,
                    D3D12_BARRIER_SYNC_DEPTH_STENCIL | D3D12_BARRIER_SYNC_PIXEL_SHADING,
                    D3D12_BARRIER_ACCESS_DEPTH_STENCIL_WRITE,
                    D3D12_BARRIER_ACCESS_DEPTH_STENCIL_READ | D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
                    D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_WRITE,
                    D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_GENERIC_READ,
                )]);
                l.SetDescriptorHeaps(&[Some(srv_heap.clone())]);
                l.SetPipelineState(&pso_ro);
                l.SetGraphicsRootDescriptorTable(0, srv_heap.GetGPUDescriptorHandleForHeapStart());
                l.OMSetRenderTargets(1, Some(&rtv), false, Some(&dsv_ro));
                l.DrawInstanced(3, 1, 0, 0);

                // Copy RT to readback & return both resources cleanly to home layout.
                emit_barriers(l, &[
                    tb(&ds_tex.resource, D3D12_BARRIER_SYNC_DEPTH_STENCIL | D3D12_BARRIER_SYNC_PIXEL_SHADING, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_DEPTH_STENCIL_READ | D3D12_BARRIER_ACCESS_SHADER_RESOURCE, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_GENERIC_READ, ds_home),
                    tb(&rt_tex.resource, D3D12_BARRIER_SYNC_RENDER_TARGET, D3D12_BARRIER_SYNC_COPY, D3D12_BARRIER_ACCESS_RENDER_TARGET, D3D12_BARRIER_ACCESS_COPY_SOURCE, D3D12_BARRIER_LAYOUT_RENDER_TARGET, D3D12_BARRIER_LAYOUT_COPY_SOURCE),
                ]);
                let dst = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&readback),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R32_FLOAT, Width: 4, Height: 4, Depth: 1, RowPitch: 256 },
                        },
                    },
                };
                let src = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&rt_tex.resource),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                l.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
                emit_barriers(l, &[tb(&rt_tex.resource, D3D12_BARRIER_SYNC_COPY, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COPY_SOURCE, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_COPY_SOURCE, rt_home)]);
            });

            let mut ptr = std::ptr::null_mut();
            readback.Map(0, None, Some(&mut ptr)).unwrap();
            for y in 0..4usize {
                let row = std::slice::from_raw_parts(ptr.byte_add(y * 256) as *const f32, 4);
                assert_eq!(row[0], 0.75, "row {y} col 0 must pass depth test (0.50 < 0.75) AND sample live depth SRV == 0.75");
                assert_eq!(row[1], 0.75, "row {y} col 1 must pass depth test (0.50 < 0.75) AND sample live depth SRV == 0.75");
                assert_eq!(row[2], 0.0, "row {y} col 2 must fail depth test (0.50 > 0.25)");
                assert_eq!(row[3], 0.0, "row {y} col 3 must fail depth test (0.50 > 0.25)");
            }
            readback.Unmap(0, None);
        }
        all.let_go(0xD320_0001, 0);
        all.let_go(0xD328_0001, 0);
        all.let_go(0xCC00_0001, 0);
        let said = gpu.complaints();
        assert!(said.is_empty(), "D3D12 debug complaints on simultaneous read-only DSV + SRV: {}", said.join(" | "));
    }

    #[test]
    fn wave24_reactive_dcc_widening_carry_over_preserves_rendered_texels_on_live_gpu() {
        let Some(gpu) = Gpu::get() else { return };
        let _ = gpu.complaints();
        let all = Textures::new(&gpu.device).expect("textures");
        let obj = 0xDCCC_2401usize;
        let shape = words(3, 4, 4, 1, 1, 28, 1, TARGET | UNORDERED);
        let before = all.of(obj, &shape).expect("initial RT");

        // SAFETY: self-contained live GPU texture upload -> CopyResource carry-over -> readback test.
        unsafe {
            let upload = crate::render::testgpu::committed(&gpu.device, D3D12_HEAP_TYPE_UPLOAD, 1024, D3D12_RESOURCE_FLAG_NONE);
            let readback = crate::render::testgpu::committed(&gpu.device, D3D12_HEAP_TYPE_READBACK, 1024, D3D12_RESOURCE_FLAG_NONE);
            let mut up_ptr = std::ptr::null_mut();
            upload.Map(0, None, Some(&mut up_ptr)).unwrap();
            for y in 0..4usize {
                let row = std::slice::from_raw_parts_mut(up_ptr.byte_add(y * 256) as *mut [u8; 4], 4);
                row.fill([64, 128, 191, 255]);
            }
            upload.Unmap(0, None);
            let footprint = D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R8G8B8A8_UNORM, Width: 4, Height: 4, Depth: 1, RowPitch: 256 };
            let placed = |buf: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(buf),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: 0, Footprint: footprint } },
            };
            let sub0 = |res: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(res),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };

            // 1. Populate distinct non-black color `[64, 128, 191, 255]` into the narrow RT.
            gpu.run(|l| {
                l.CopyTextureRegion(&sub0(&before.resource), 0, 0, 0, &placed(&upload), None);
            });

            // 2. Trigger reactive DCC widening (`R8G8B8A8_UINT = 30`) and verify queued carry-over preserves texels via CopyResource.
            let widened = all.widen_casts_for(obj, &shape, 30, false).expect("widened RT");
            assert!(!widened.dcc_narrowed);
            if before.dcc_narrowed {
                let pending = all.take_pending_carry_overs(true);
                assert_eq!(pending.len(), 1);
                assert_eq!(pending[0].before.id, before.id);
                assert_eq!(pending[0].widened.id, widened.id);
                gpu.run(|l| {
                    l.CopyResource(&pending[0].widened.resource, &pending[0].before.resource);
                    let gb = D3D12_GLOBAL_BARRIER {
                        SyncBefore: D3D12_BARRIER_SYNC_COPY,
                        SyncAfter: D3D12_BARRIER_SYNC_COPY,
                        AccessBefore: D3D12_BARRIER_ACCESS_COPY_DEST,
                        AccessAfter: D3D12_BARRIER_ACCESS_COPY_SOURCE,
                    };
                    l.Barrier(&[D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_GLOBAL, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &gb } }]);
                    l.CopyTextureRegion(&placed(&readback), 0, 0, 0, &sub0(&pending[0].widened.resource), None);
                });
                let mut ptr = std::ptr::null_mut();
                readback.Map(0, None, Some(&mut ptr)).unwrap();
                let first_px = std::slice::from_raw_parts(ptr as *const u8, 4);
                assert_eq!(first_px, &[64, 128, 191, 255], "widened RT must retain rendered texels via GPU carry-over");
                readback.Unmap(0, None);
            }
            // 3. Subsequent RT of the same shape starts wide upfront via `wide_shapes`.
            let second = all.of(0xDCCC_2402, &shape).expect("second RT");
            assert!(!second.dcc_narrowed, "remembered cross-cast ShapeKey must start wide upfront");
        }
        all.let_go(obj, 0);
        all.let_go(0xDCCC_2402, 0);
        let said = gpu.complaints();
        assert!(said.is_empty(), "D3D12 debug complaints on reactive DCC carry-over: {}", said.join(" | "));
    }
}
