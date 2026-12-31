//! Leaves out per-vertex outputs that a mesh program declares and its paired pixel program never reads — or, for
//! depth-only / shadow-cascade mesh passes (`pixel.is_none()`), every user attribute (`TEXCOORD`/`COLOR`/`NORMAL`/...)
//! while strictly preserving all system values (`SV_Position`, `SV_ClipDistance`, `SV_CullDistance`,
//! `SV_RenderTargetArrayIndex`, `SV_ViewportArrayIndex`, etc.) and per-primitive outputs (`PSG1`).
//!
//! On AMD RDNA 2 (`0x1002`), every active user output consumes 128-bit Parameter Cache `exp param<N>` vec4 slots and
//! forces the mesh shader to compute, load, and export unused attributes for every vertex of every meshlet. Stripping
//! unread `dx.op.storeVertexOutput` calls and shrinking `OSG1`/`PSV0`/`dx.viewIdState` lets `amdxc64.dll`'s LLVM DCE
//! eliminate both the dead `exp param<N>` exports and the dead attribute ALU/memory loads with zero visual change.
//! On NVIDIA (`0x10de`), shrinking declared outputs raises concurrent mesh-group occupancy in the texture-cluster store.
//!
//! Core DXBC/LLVM 3.7 bitcode rewriter ported from `recompdev/tequila` `91c48740` (GPL-3.0-or-later), extended for
//! AMD RDNA 2 (`saved_comps >= 4` / `>= 1` `exp param<N>` vec4 slot), lazy pixel-shader parsing when `ISG1` is
//! unchanged, and original `pixel.is_none()` depth-only / shadow-cascade mesh-output stripping.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use super::rays;

/// Active trimming policy (`DARNER_MESH_TRIM`: `0`/`off`/`false` disables, `all` trims every pair saving `>= 1`
/// component, unset/`1` selects the GPU-tuned default: RDNA 2 `>= 4` saved comps on AMD, `groups < 8` on NVIDIA).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    Off,
    /// AMD RDNA 2 (and general non-NVIDIA): trim `(MS, PS)` saving `>= 4` scalar components (`>= 1` `exp param<N>`
    /// vec4 slot in the Parameter Cache), plus depth-only MS (`pixel.is_none()`) dropping any user output.
    Rdna2,
    /// NVIDIA: Tequila's RTX occupancy heuristic (`groups < 8` and strictly more groups after trim), plus depth-only MS.
    Nvidia,
    /// Trim every `(MS, PS)` or depth-only MS dropping `>= 1` component (`DARNER_MESH_TRIM=all`).
    All,
}

impl Mode {
    pub(super) fn of(vendor: u32) -> Self {
        Self::from_env(vendor, std::env::var("DARNER_MESH_TRIM").ok().as_deref())
    }

    fn from_env(vendor: u32, asked: Option<&str>) -> Self {
        match asked.unwrap_or_default().trim().to_ascii_lowercase().as_str() {
            "0" | "off" | "false" | "no" => Self::Off,
            "all" => Self::All,
            _ if vendor == 0x10de => Self::Nvidia,
            _ => Self::Rdna2,
        }
    }

    fn worth_it(self, vertices: u32, primitives: u32, before_comps: u32, after_comps: u32, depth_only: bool) -> bool {
        if after_comps >= before_comps {
            return false;
        }
        match self {
            Self::Off => false,
            Self::All => true,
            Self::Rdna2 => depth_only || (before_comps - after_comps) >= RDNA2_MIN_SAVED_COMPS,
            Self::Nvidia => {
                if depth_only {
                    true
                } else {
                    let before = groups(vertices, primitives, before_comps);
                    before < NVIDIA_ENOUGH && groups(vertices, primitives, after_comps) > before
                }
            }
        }
    }
}

/// Minimum stripped scalar output components on RDNA 2 for `(MS, PS)` pairs: 4 components = 1 full 128-bit
/// `exp param<N>` vec4 slot in the RDNA 2 Parameter Cache.
const RDNA2_MIN_SAVED_COMPS: u32 = 4;

/// NVIDIA concurrent-group ceiling (from Tequila's RTX 4080 measurement).
const NVIDIA_ENOUGH: u32 = 8;

/// Log the active mesh-trim policy once at startup.
pub(super) fn announce(vendor: u32, mode: Mode) {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        let vendor_name = match vendor {
            rays::AMD => "AMD",
            0x10de => "NVIDIA",
            _ => "other",
        };
        tracing::info!("PC renderer: mesh output trimming ({vendor_name}, vendor {vendor:#06x}): {mode:?}");
    });
}

/// Telemetry counters across all pipelines trimmed in this run.
static TRIMMED_PAIRS: AtomicU64 = AtomicU64::new(0);
static TRIMMED_DEPTH: AtomicU64 = AtomicU64::new(0);
static SAVED_COMPS: AtomicU64 = AtomicU64::new(0);
static SAVED_SLOTS: AtomicU64 = AtomicU64::new(0);

/// Summary line appended to `Pipelines::kept()` logs.
pub(super) fn line() -> String {
    let pairs = TRIMMED_PAIRS.load(Relaxed);
    let depth = TRIMMED_DEPTH.load(Relaxed);
    let slots = SAVED_SLOTS.load(Relaxed);
    let comps = SAVED_COMPS.load(Relaxed);
    if pairs == 0 && depth == 0 {
        return String::new();
    }
    format!("mesh trim: trimmed {pairs} MS-PS + {depth} depth-only MS, saved {slots} param slots ({comps} comps)")
}

/// How many concurrent groups an NVIDIA texture-cluster pair holds (Tequila RTX 4080 model).
fn groups(vertices: u32, primitives: u32, components: u32) -> u32 {
    49152 / (vertices * components * 4 + primitives * 3).max(1)
}

/// Cache-key salt for trimmed pipelines (distinct from untrimmed Wave 7A cached blobs so `DARNER_MESH_TRIM=0`
/// cleanly hits the original disk cache without collision).
pub(super) fn version(depth_only: bool) -> &'static [u8] {
    if depth_only {
        b"meshtrim-depth-v1"
    } else {
        b"meshtrim-msps-v1"
    }
}

/// Fast signature-only check: whether `(mesh, pixel)` qualifies for trimming under `mode`.
pub(super) fn may(mesh: &[u8], pixel: &[u8], mode: Mode) -> bool {
    if mode == Mode::Off {
        return false;
    }
    let check = || {
        let (mesh, pixel) = (Container::parse(mesh)?, Container::parse(pixel)?);
        let (outputs, inputs) = (rows(part(&mesh, OSG1)?)?, rows(part(&pixel, ISG1)?)?);
        let (read, vertices, primitives) = reads(&mesh, &outputs, &pixel, &inputs)?;
        let before = comp_count(outputs.iter().map(Row::mask));
        let after = comp_count(read.iter().map(|r| r.1));
        mode.worth_it(vertices, primitives, before, after, false).then_some(())
    };
    check().is_some()
}

/// Fast signature-only check: whether a depth-only (`pixel.is_none()`) mesh shader qualifies for user-output stripping.
pub(super) fn may_depth_only(mesh: &[u8], mode: Mode) -> bool {
    if mode == Mode::Off {
        return false;
    }
    let check = || {
        let mesh = Container::parse(mesh)?;
        let outputs = rows(part(&mesh, OSG1)?)?;
        let (keep, vertices, primitives) = depth_only_plan(&mesh, &outputs)?;
        let before = comp_count(outputs.iter().map(Row::mask));
        let after = comp_count(keep.iter().copied());
        mode.worth_it(vertices, primitives, before, after, true).then_some(())
    };
    check().is_some()
}

/// Trims unread vertex outputs from a `(mesh, pixel)` pair.
/// Returns `Some((trimmed_mesh, optional_trimmed_pixel))` where the second element is `None` when the pixel shader's
/// `ISG1` did not change (the common case when the mesh shader exports extra semantics the pixel shader never declared).
pub(super) fn trim(mesh: &[u8], pixel: &[u8], mode: Mode) -> Option<(Vec<u8>, Option<Vec<u8>>)> {
    if mode == Mode::Off {
        return None;
    }
    let (trimmed_mesh, trimmed_pixel, saved_comps, saved_slots) = trim_pair_inner(mesh, pixel, mode)?;
    TRIMMED_PAIRS.fetch_add(1, Relaxed);
    SAVED_COMPS.fetch_add(u64::from(saved_comps), Relaxed);
    SAVED_SLOTS.fetch_add(u64::from(saved_slots), Relaxed);
    Some((trimmed_mesh, trimmed_pixel))
}

/// Strips unused user vertex outputs from a depth-only (`pixel.is_none()`) mesh shader while preserving all system
/// values (`SV_Position`, `SV_ClipDistance`, `SV_CullDistance`, `SV_RenderTargetArrayIndex`, `SV_ViewportArrayIndex`,
/// etc.) and per-primitive outputs (`PSG1`).
pub(super) fn trim_depth_only(mesh: &[u8], mode: Mode) -> Option<Vec<u8>> {
    if mode == Mode::Off {
        return None;
    }
    let (trimmed_mesh, saved_comps, saved_slots) = trim_depth_inner(mesh, mode)?;
    TRIMMED_DEPTH.fetch_add(1, Relaxed);
    SAVED_COMPS.fetch_add(u64::from(saved_comps), Relaxed);
    SAVED_SLOTS.fetch_add(u64::from(saved_slots), Relaxed);
    Some(trimmed_mesh)
}

fn comp_count(masks: impl Iterator<Item = u8>) -> u32 {
    masks.map(u8::count_ones).sum()
}

/// Count RDNA 2 Parameter Cache `exp param<N>` vec4 slots consumed by non-system user outputs (`system == 0`).
fn user_param_slots(outputs: &[Row], masks: &[u8]) -> u32 {
    let user_comps: u32 = outputs
        .iter()
        .zip(masks)
        .filter(|(r, _)| r.system() == 0)
        .map(|(_, &m)| m.count_ones())
        .sum();
    user_comps.div_ceil(4)
}

/// The columns the pixel program reads of each input. The signature says so of all but those it weighs itself, if
/// Microsoft's compiler made it: that notes only what it has weighed. Then the program tells.
fn taken(pixel: &Container, inputs: &[Row]) -> Vec<u8> {
    const WEIGHTS: u32 = 23;
    static TOLD: Mutex<BTreeMap<[u8; 16], Option<Vec<u8>>>> = Mutex::new(BTreeMap::new());
    let said = inputs.iter().map(Row::used).collect();
    let open = |i: &Row| i.system() == 0 && i.used() == 0;
    if !inputs.iter().any(|i| i.system() == WEIGHTS) || !inputs.iter().any(open) {
        return said;
    }
    let told = || {
        let program = Program::read(pixel, 0, inputs)?;
        let mut taken: Vec<u8> = said.clone();
        for u in &program.uses {
            let row = program.elements[u.element].1;
            taken[row] |= 1 << (inputs[row].first() + u.column);
        }
        Some(taken)
    };
    let mark = *pixel.raw[4..].first_chunk().expect("a container's digest");
    let told = TOLD.lock().unwrap_or_else(|e| e.into_inner()).entry(mark).or_insert_with(told).clone();
    // (One that does not read: all of it, then.)
    told.unwrap_or_else(|| inputs.iter().map(Row::mask).collect())
}

/// The pixel program's input for each of the mesh program's outputs, and the columns it reads of it.
type Read = Vec<(Option<usize>, u8)>;

/// What the pixel program reads, plus mesh output maxima `(vertices, primitives)`.
fn reads(mesh: &Container, outputs: &[Row], pixel: &Container, inputs: &[Row]) -> Option<(Read, u32, u32)> {
    let primitive = part(mesh, PSG1).map_or(Some(Vec::new()), rows)?;
    let maxima = word(part(mesh, PSV0)?, 4 + 12)?;
    let (vertices, primitives) = (maxima & 0xffff, maxima >> 16);

    let taken = taken(pixel, inputs);
    let read: Read = outputs
        .iter()
        .map(|out| {
            let input = inputs.iter().position(|i| i.same(out));
            // (Behind a mesh program a value is found by its name: `super::values`.)
            let fits = |i: &usize| inputs[*i].system() == 0 && inputs[*i].mask().count_ones() == out.mask().count_ones();
            if out.system() != 0 || primitive.iter().any(|p| p.same(out)) || !input.iter().all(fits) {
                (None, out.mask())
            } else {
                (input, input.map_or(0, |i| taken[i] >> inputs[i].first() << out.first()))
            }
        })
        .collect();
    Some((read, vertices, primitives))
}

/// Keep mask for a depth-only (`pixel.is_none()`) mesh shader: keep every system value (`system != 0`, e.g.
/// `SV_Position`, `SV_ClipDistance`, `SV_CullDistance`, `SV_RenderTargetArrayIndex`, `SV_ViewportArrayIndex`) and
/// any semantic overlapping `PSG1`; drop every pure user output (`TEXCOORD`/`COLOR`/`NORMAL`/etc.).
fn depth_only_plan(mesh: &Container, outputs: &[Row]) -> Option<(Vec<u8>, u32, u32)> {
    let primitive = part(mesh, PSG1).map_or(Some(Vec::new()), rows)?;
    let maxima = word(part(mesh, PSV0)?, 4 + 12)?;
    let (vertices, primitives) = (maxima & 0xffff, maxima >> 16);
    let keep: Vec<u8> = outputs
        .iter()
        .map(|out| if out.system() != 0 || primitive.iter().any(|p| p.same(out)) { out.mask() } else { 0 })
        .collect();
    Some((keep, vertices, primitives))
}

/// Keep at least one output per declared `dx.op.storeVertexOutput.<ty>` overload so DXIL never has an uncalled
/// function declaration (which `dxil.dll` rejects).
fn preserve_store_overloads(m: &Program, outputs: &[Row], keep: &mut [u8]) -> Option<()> {
    let mut stores: BTreeMap<u64, Vec<usize>> = BTreeMap::new();
    for u in &m.uses {
        stores.entry(u.function).or_default().push(m.elements[u.element].1);
    }
    for stored in stores.values() {
        if stored.iter().all(|&row| keep[row] == 0) {
            let &row = stored.iter().min_by_key(|&&row| outputs[row].mask().count_ones())?;
            keep[row] = outputs[row].mask();
        }
    }
    Some(())
}

fn trim_pair_inner(mesh: &[u8], pixel: &[u8], mode: Mode) -> Option<(Vec<u8>, Option<Vec<u8>>, u32, u32)> {
    let (mesh, pixel) = (Container::parse(mesh)?, Container::parse(pixel)?);
    let (outputs, inputs) = (rows(part(&mesh, OSG1)?)?, rows(part(&pixel, ISG1)?)?);
    let (read, vertices, primitives) = reads(&mesh, &outputs, &pixel, &inputs)?;
    let before_masks: Vec<u8> = outputs.iter().map(Row::mask).collect();
    let before_comps = comp_count(before_masks.iter().copied());
    let ideal_after = comp_count(read.iter().map(|r| r.1));
    if !mode.worth_it(vertices, primitives, before_comps, ideal_after, false) {
        return None;
    }

    let m = Program::read(&mesh, 1, &outputs)?;
    // Parse the pixel shader lazily: only needed if any declared PS input is actually narrowed or removed.
    let wants_pixel_edit = outputs
        .iter()
        .zip(&read)
        .any(|(out, &(input, kept))| input.is_some() && kept != out.mask());
    let p = if wants_pixel_edit { Program::read(&pixel, 0, &inputs) } else { None };

    let mut keep: Vec<u8> = Vec::with_capacity(outputs.len());
    for (out, &(input, mut kept)) in outputs.iter().zip(&read) {
        if input.is_some() && p.is_none() {
            // Pixel shader wasn't edited (either unneeded or unsupported opcode): keep declared PS inputs intact
            // while still stripping all outputs absent from PS's ISG1.
            kept = out.mask();
        } else {
            // The new columns are named by constants the programs have: widen until both sides have them.
            while kept != 0
                && !(m.can_keep(out, kept)
                    && input.is_none_or(|i| p.as_ref().is_some_and(|p| p.can_keep(&inputs[i], moved(kept, out, &inputs[i])))))
            {
                let more = out.mask() & !kept;
                kept |= more & more.wrapping_neg();
            }
        }
        keep.push(kept);
    }
    preserve_store_overloads(&m, &outputs, &mut keep)?;

    let after_comps = comp_count(keep.iter().copied());
    if !mode.worth_it(vertices, primitives, before_comps, after_comps, false) {
        return None;
    }

    let mut keep_inputs: Vec<u8> = inputs.iter().map(Row::mask).collect();
    let mut pixel_changed = false;
    for (row, (&(input, _), &kept)) in read.iter().zip(&keep).enumerate() {
        if let Some(input) = input {
            let new_mask = moved(kept, &outputs[row], &inputs[input]);
            if new_mask != inputs[input].mask() {
                pixel_changed = true;
            }
            keep_inputs[input] = new_mask;
        }
    }

    let new_mesh = m.without(&keep)?;
    let new_pixel = if pixel_changed {
        Some(p?.without(&keep_inputs)?)
    } else {
        None
    };
    let saved_comps = before_comps - after_comps;
    let saved_slots = user_param_slots(&outputs, &before_masks).saturating_sub(user_param_slots(&outputs, &keep));
    Some((new_mesh, new_pixel, saved_comps, saved_slots))
}

fn trim_depth_inner(mesh: &[u8], mode: Mode) -> Option<(Vec<u8>, u32, u32)> {
    let mesh = Container::parse(mesh)?;
    let outputs = rows(part(&mesh, OSG1)?)?;
    let (mut keep, vertices, primitives) = depth_only_plan(&mesh, &outputs)?;
    let before_masks: Vec<u8> = outputs.iter().map(Row::mask).collect();
    let before_comps = comp_count(before_masks.iter().copied());
    let ideal_after = comp_count(keep.iter().copied());
    if !mode.worth_it(vertices, primitives, before_comps, ideal_after, true) {
        return None;
    }

    let m = Program::read(&mesh, 1, &outputs)?;
    preserve_store_overloads(&m, &outputs, &mut keep)?;
    let after_comps = comp_count(keep.iter().copied());
    if !mode.worth_it(vertices, primitives, before_comps, after_comps, true) {
        return None;
    }

    let new_mesh = m.without(&keep)?;
    let saved_comps = before_comps - after_comps;
    let saved_slots = user_param_slots(&outputs, &before_masks).saturating_sub(user_param_slots(&outputs, &keep));
    Some((new_mesh, saved_comps, saved_slots))
}

fn word(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

fn put(data: &mut [u8], at: usize, value: u32) {
    data[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn part<'a>(container: &Container<'a>, name: Name) -> Option<&'a [u8]> {
    Some(container.part(name)?.data)
}

/// Columns of one row as those of another that has as many.
fn moved(columns: u8, from: &Row, to: &Row) -> u8 {
    columns >> from.first() << to.first()
}

/// The columns `bits` in the numbering of the columns `kept`.
fn gather(bits: u8, kept: u8) -> u8 {
    let columns = (0..8).filter(|c| kept >> c & 1 != 0);
    columns.enumerate().fold(0, |out, (to, from)| out | (bits >> from & 1) << to)
}

/// The strings of `table` at the places `used`, in ascending offset order, and where they start now.
fn strings(table: &[u8], used: impl Iterator<Item = u32>, start: usize) -> Option<(Vec<u8>, BTreeMap<u32, u32>)> {
    let mut places: BTreeMap<u32, u32> = used.map(|at| (at, 0)).collect();
    let mut out = Vec::new();
    for (&from, to) in &mut places {
        *to = (start + out.len()) as u32;
        let text = table.get(from as usize..)?;
        out.extend_from_slice(&text[..=text.iter().position(|&b| b == 0)?]);
    }
    Some((out, places))
}

/// The strings of `table` at the places `used`, in first-appearance order, and where they start now.
/// Matches `dxil.dll`'s `ISG1`/`OSG1` signature serialization when dropping an earlier row changes
/// which semantic name appears first (e.g. dropping `TEXCOORD20` before `SV_IsFrontFace0`).
fn strings_in_order(table: &[u8], used: impl Iterator<Item = u32>, start: usize) -> Option<(Vec<u8>, HashMap<u32, u32>)> {
    let mut places: HashMap<u32, u32> = HashMap::new();
    let mut out = Vec::new();
    for from in used {
        if places.contains_key(&from) {
            continue;
        }
        places.insert(from, (start + out.len()) as u32);
        let text = table.get(from as usize..)?;
        out.extend_from_slice(&text[..=text.iter().position(|&b| b == 0)?]);
    }
    Some((out, places))
}

/// A row of a signature part: an element of one register.
struct Row<'a> {
    bytes: &'a [u8; 32],
    name: &'a [u8],
}

fn rows(part: &[u8]) -> Option<Vec<Row<'_>>> {
    let row = |i: usize| {
        let bytes: &[u8; 32] = part.get(8 + 32 * i..40 + 32 * i)?.try_into().ok()?;
        let name = part.get(word(bytes, 4)? as usize..)?;
        let name = &name[..name.iter().position(|&b| b == 0)?];
        Some(Row { bytes, name }).filter(|r| (1..16).contains(&r.mask()) && r.narrowed(r.mask()) == r.mask())
    };
    (word(part, 4)? == 8).then(|| (0..word(part, 0)? as usize).map(row).collect())?
}

impl Row<'_> {
    fn at(&self, at: usize) -> u32 {
        word(self.bytes, at).unwrap_or_default()
    }

    fn index(&self) -> u32 {
        self.at(8)
    }

    fn same(&self, other: &Self) -> bool {
        self.name.eq_ignore_ascii_case(other.name) && self.index() == other.index()
    }

    /// The system value, 0 for one of the program's own.
    fn system(&self) -> u32 {
        self.at(12)
    }

    /// The register, none for a system value kept elsewhere.
    fn register(&self) -> Option<usize> {
        Some(self.at(20) as usize).filter(|&r| r < 256)
    }

    fn mask(&self) -> u8 {
        self.bytes[24]
    }

    /// Of an input, the columns the program reads.
    fn used(&self) -> u8 {
        self.bytes[25] & self.mask()
    }

    fn first(&self) -> u32 {
        self.mask().trailing_zeros()
    }

    /// The columns that `kept` of them are in the end.
    fn narrowed(&self, kept: u8) -> u8 {
        ((1 << kept.count_ones()) - 1) << self.first()
    }
}

/// Bits of LLVM bitcode, read.
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    /// `width` is 32 at most.
    fn fixed(&mut self, width: u32) -> Option<u64> {
        let data = self.data.get(self.at / 8..)?;
        let mut bytes = [0; 8];
        let n = data.len().min(8);
        bytes[..n].copy_from_slice(&data[..n]);
        let value = u64::from_le_bytes(bytes) >> (self.at % 8) & ((1 << width) - 1);
        self.at += width as usize;
        (self.at <= self.data.len() * 8).then_some(value)
    }

    fn vbr(&mut self, width: u32) -> Option<u64> {
        let more = 1 << width.checked_sub(1)?;
        let (mut value, mut shift) = (0, 0);
        loop {
            let chunk = self.fixed(width)?;
            value |= (chunk & (more - 1)).checked_shl(shift)?;
            if chunk & more == 0 {
                return Some(value);
            }
            shift += width - 1;
        }
    }

    fn align(&mut self) {
        self.at = self.at.next_multiple_of(32);
    }

    fn abbreviation(&mut self) -> Option<Vec<Op>> {
        let mut ops = Vec::new();
        for _ in 0..self.vbr(5)? {
            ops.push(if self.fixed(1)? != 0 {
                Op::Literal(self.vbr(8)?)
            } else {
                match self.fixed(3)? {
                    1 => Op::Fixed(self.vbr(5)? as u32),
                    2 => Op::Vbr(self.vbr(5)? as u32),
                    3 => Op::Array,
                    4 => Op::Character,
                    _ => return None,
                }
            });
        }
        let known = |op: &Op| !matches!(op, Op::Fixed(33..) | Op::Vbr(0 | 33..));
        ops.iter().all(known).then_some(ops)
    }

    fn operand(&mut self, op: &Op) -> Option<u64> {
        match *op {
            Op::Literal(value) => Some(value),
            Op::Fixed(width) => self.fixed(width),
            Op::Vbr(width) => self.vbr(width),
            Op::Character => {
                let set = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789._";
                Some(set[self.fixed(6)? as usize].into())
            }
            Op::Array => None,
        }
    }

    /// Appends the record's code and operands to `out`.
    fn record(&mut self, abbreviation: Option<&[Op]>, out: &mut Vec<u64>) -> Option<()> {
        let Some(ops) = abbreviation else {
            out.push(self.vbr(6)?);
            for _ in 0..self.vbr(6)? {
                out.push(self.vbr(6)?);
            }
            return Some(());
        };
        let mut ops = ops.iter();
        while let Some(op) = ops.next() {
            if let Op::Array = op {
                let each = ops.next()?;
                for _ in 0..self.vbr(6)? {
                    out.push(self.operand(each)?);
                }
            } else {
                out.push(self.operand(op)?);
            }
        }
        Some(())
    }
}

/// An operand of an abbreviation.
#[derive(Clone)]
enum Op {
    Literal(u64),
    Fixed(u32),
    Vbr(u32),
    Array,
    Character,
}

/// Bits of LLVM bitcode, written.
#[derive(Default)]
struct Out {
    bytes: Vec<u8>,
    held: u64,
    count: u32,
}

impl Out {
    fn fixed(&mut self, value: u64, width: u32) {
        self.held |= value << self.count;
        self.count += width;
        if self.count >= 32 {
            self.bytes.extend_from_slice(&(self.held as u32).to_le_bytes());
            self.held >>= 32;
            self.count -= 32;
        }
    }

    fn vbr(&mut self, mut value: u64, width: u32) {
        let more = 1 << (width - 1);
        while value >= more {
            self.fixed(value & (more - 1) | more, width);
            value >>= width - 1;
        }
        self.fixed(value, width);
    }

    fn align(&mut self) {
        if self.count != 0 {
            self.fixed(0, 32 - self.count);
        }
    }

    fn copy(&mut self, data: &[u8], bits: &Range<usize>) {
        let mut from = Bits { data, at: bits.start };
        while from.at < bits.end {
            let width = (bits.end - from.at).min(32) as u32;
            self.fixed(from.fixed(width).unwrap_or_default(), width);
        }
    }

    /// `record` is the code and the operands.
    fn record(&mut self, record: &[u64], width: u32) {
        self.fixed(3, width);
        self.vbr(record[0], 6);
        self.vbr(record.len() as u64 - 1, 6);
        for &operand in &record[1..] {
            self.vbr(operand, 6);
        }
    }
}

// The blocks of a module.
const INFO: u32 = 0;
const MODULE: u32 = 8;
const CONSTANTS: u32 = 11;
const FUNCTION: u32 = 12;
const SYMBOLS: u32 = 14;
const METADATA: u32 = 15;
const ATTACHMENTS: u32 = 16;
const TYPES: u32 = 17;

enum What {
    Enter,
    Leave,
    /// Its place in [`Module::records`].
    Record(Range<usize>),
    /// Nothing that matters here.
    Other,
}

struct Item {
    what: What,
    /// The block it stands in, or the one entered.
    block: u32,
    /// Of the abbreviation numbers around it.
    width: u32,
    bits: Range<usize>,
}

/// The bitcode as a list, in its order.
struct Module<'a> {
    data: &'a [u8],
    items: Vec<Item>,
    records: Vec<u64>,
}

/// What stands in the place of an item: records, each its code and operands.
type Edits = HashMap<usize, Vec<Vec<u64>>>;

impl<'a> Module<'a> {
    fn parse(data: &'a [u8]) -> Option<Self> {
        struct Open {
            block: u32,
            width: u32,
            end: usize,
            abbreviations: Vec<Vec<Op>>,
        }
        let mut bits = Bits { data, at: 0 };
        if bits.fixed(32)? != 0xdec0_4342 {
            return None;
        }
        let (mut items, mut records) = (Vec::new(), Vec::new());
        // The abbreviations an info block gives to the blocks of a kind.
        let mut shared: HashMap<u32, Vec<Vec<Op>>> = HashMap::new();
        let mut about = 0;
        let mut open: Vec<Open> = Vec::new();
        loop {
            let from = bits.at;
            let (block, width) = open.last().map_or((INFO, 2), |o| (o.block, o.width));
            let what = match bits.fixed(width)? {
                0 => {
                    bits.align();
                    if open.pop()?.end != bits.at {
                        return None;
                    }
                    What::Leave
                }
                1 => {
                    let (block, inner) = (bits.vbr(8)? as u32, bits.vbr(4)? as u32);
                    let header = from..bits.at;
                    bits.align();
                    let end = bits.fixed(32)? as usize * 32 + bits.at;
                    let known = matches!(block, INFO | MODULE..=FUNCTION | SYMBOLS..=TYPES);
                    if !known || !(2..=32).contains(&inner) || open.is_empty() != (block == MODULE) {
                        return None;
                    }
                    let abbreviations = shared.get(&block).cloned().unwrap_or_default();
                    open.push(Open { block, width: inner, end, abbreviations });
                    items.push(Item { what: What::Enter, block, width, bits: header });
                    continue;
                }
                2 => {
                    let abbreviation = bits.abbreviation()?;
                    match block {
                        INFO => shared.entry(about).or_default().push(abbreviation),
                        _ => open.last_mut()?.abbreviations.push(abbreviation),
                    }
                    What::Other
                }
                number => {
                    let first = records.len();
                    let abbreviations = &open.last()?.abbreviations;
                    let abbreviation = match number {
                        3 => None,
                        n => Some(&abbreviations.get(n as usize - 4)?[..]),
                    };
                    bits.record(abbreviation, &mut records)?;
                    if block == INFO {
                        if let [1, block] = records[first..] {
                            about = block as u32;
                        }
                        What::Other
                    } else {
                        What::Record(first..records.len())
                    }
                }
            };
            items.push(Item { what, block, width, bits: from..bits.at });
            if open.is_empty() {
                return (bits.at == data.len() * 8).then_some(Self { data, items, records });
            }
        }
    }

    /// The code and the operands of the record `item`.
    fn record(&self, item: usize) -> &[u64] {
        match &self.items[item].what {
            What::Record(place) => &self.records[place.clone()],
            _ => &[],
        }
    }

    fn with(&self, edits: &Edits) -> Option<Vec<u8>> {
        let mut out = Out::default();
        let mut lengths = Vec::new();
        out.fixed(0xdec0_4342, 32);
        for (i, item) in self.items.iter().enumerate() {
            match (&item.what, edits.get(&i)) {
                (What::Enter, _) => {
                    out.copy(self.data, &item.bits);
                    out.align();
                    lengths.push(out.bytes.len());
                    out.fixed(0, 32);
                }
                (What::Leave, _) => {
                    out.fixed(0, item.width);
                    out.align();
                    let at = lengths.pop()?;
                    let words = (out.bytes.len() - at) / 4 - 1;
                    put(&mut out.bytes, at, words as u32);
                }
                (_, Some(records)) => records.iter().for_each(|r| out.record(r, item.width)),
                _ => out.copy(self.data, &item.bits),
            }
        }
        Some(out.bytes)
    }
}

/// A call that names an element of the signature.
struct Use {
    item: usize,
    /// Its number among the instructions.
    instruction: u64,
    /// The number of the value made next: operands count back from it.
    next: u64,
    function: u64,
    element: usize,
    column: u32,
}

/// A program, seen from one of its signatures.
struct Program<'a> {
    container: &'a Container<'a>,
    /// 0: its inputs, 1: its outputs.
    side: usize,
    rows: &'a [Row<'a>],
    module: Module<'a>,
    /// The records of the types' number, of the types and of the numbered metadata.
    type_count: usize,
    types: Vec<usize>,
    metadata: Vec<usize>,
    /// The record of each metadata name's content.
    named: HashMap<Vec<u64>, usize>,
    /// Type and record of each constant.
    constants: HashMap<u64, (u64, usize)>,
    /// The constants outside of the function, by width and value.
    shared: HashMap<(u64, i64), u64>,
    /// The metadata and the row of each element, by its number.
    elements: Vec<(u64, usize)>,
    uses: Vec<Use>,
    /// The entry's metadata and that of its signatures.
    entry: u64,
    signatures: u64,
}

impl<'a> Program<'a> {
    fn read(container: &'a Container<'a>, side: usize, rows: &'a [Row<'a>]) -> Option<Self> {
        let dxil = part(container, DXIL)?;
        if word(dxil, 16)? != 16 || word(dxil, 20)? as usize + 24 != dxil.len() {
            return None;
        }
        let module = Module::parse(&dxil[24..])?;
        let mut p = Self {
            container,
            side,
            rows,
            module,
            type_count: 0,
            types: Vec::new(),
            metadata: Vec::new(),
            named: HashMap::new(),
            constants: HashMap::new(),
            shared: HashMap::new(),
            elements: Vec::new(),
            uses: Vec::new(),
            entry: 0,
            signatures: 0,
        };
        p.scan()?;
        p.find_elements()?;
        Some(p)
    }

    /// Counts the values, types, metadata and instructions as a reader of the module does.
    fn scan(&mut self) -> Option<()> {
        let module = &self.module;
        let mut functions: HashMap<u64, String> = HashMap::new();
        let mut calls = Vec::new();
        let (mut values, mut kind, mut name, mut instruction) = (0, 0, &[][..], 0);
        // The values of the function, which start with those of the module.
        let (mut inside, mut own, mut bodies) = (false, 0, 0);
        for (i, item) in module.items.iter().enumerate() {
            if let (What::Enter | What::Leave, FUNCTION) = (&item.what, item.block) {
                inside = matches!(item.what, What::Enter);
                own = values;
                bodies += usize::from(inside);
            }
            let r = module.record(i);
            let next = if inside { &mut own } else { &mut values };
            match (item.block, r) {
                (_, []) => {}
                (TYPES, [1, _]) => self.type_count = i,
                // The name of the structure that follows.
                (TYPES, [19, ..]) => {}
                (TYPES, _) => self.types.push(i),
                // Operands that count back from the next value.
                (MODULE, [1, version @ ..]) if version != [1] => return None,
                (MODULE, [7 | 9 | 14, ..]) => *next += 1,
                (MODULE, [8, kind, _, declared, ..]) => {
                    // A function with a body takes nothing: its values start with its constants.
                    if *declared == 0 && module.record(*self.types.get(*kind as usize)?).len() != 3 {
                        return None;
                    }
                    *next += 1;
                }
                (CONSTANTS, [1, of]) => kind = *of,
                (CONSTANTS, r) => {
                    self.constants.insert(*next, (kind, i));
                    if let (false, [7, width], Some(value)) = (inside, module.record(*self.types.get(kind as usize)?), integer(r)) {
                        self.shared.entry((*width, value)).or_insert(*next);
                    }
                    *next += 1;
                }
                (METADATA, _) if inside => return None,
                (METADATA, [1 | 2 | 3 | 5, ..]) => self.metadata.push(i),
                (METADATA, [4, text @ ..]) => name = text,
                (METADATA, [10, ..]) => _ = self.named.insert(name.to_vec(), i),
                (METADATA, [6, ..]) => {}
                (METADATA, _) => return None,
                (SYMBOLS, [1, value, text @ ..]) if !inside => {
                    functions.insert(*value, text.iter().map(|&c| char::from(c as u8)).collect());
                }
                // The number of blocks, and places in a source.
                (FUNCTION, [1 | 33 | 35, ..]) => {}
                (FUNCTION, [code, ..]) => {
                    let makes = match (code, r) {
                        (34, [_, _, flags, of, _, ..]) if flags >> 15 & 1 != 0 && flags >> 17 & 1 == 0 => {
                            calls.push((i, instruction, *next));
                            let &[21, _, returns, ..] = module.record(*self.types.get(*of as usize)?) else { return None };
                            module.record(*self.types.get(returns as usize)?) != [2]
                        }
                        // Value-producing LLVM 3.7 instructions: BINOP(2), CAST(3), SELECT(5), EXTRACTELT(6),
                        // INSERTELT(7), SHUFFLEVEC(8), CMP(9), PHI(16), ALLOCA(19), LOAD(20), EXTRACTVAL(26),
                        // INSERTVAL(27), CMP2(28), VSELECT(29), ATOMICRMW(38), GEP(43), CMPXCHG(46).
                        (2 | 3 | 5 | 6 | 7 | 8 | 9 | 16 | 19 | 20 | 26 | 27 | 28 | 29 | 38 | 43 | 46, _) => true,
                        // Void LLVM 3.7 instructions: RET(10), BR(11), SWITCH(12), UNREACHABLE(15), STORE_OLD(24), FENCE(36), STORE(44).
                        (10 | 11 | 12 | 15 | 24 | 36 | 44, _) => false,
                        _ => return None,
                    };
                    *next += u64::from(makes);
                    instruction += 1;
                }
                _ => {}
            }
        }
        let named: &[&str] = match self.side {
            0 => &["loadInput", "evalSnapped", "evalSampleIndex", "evalCentroid", "attributeAtVertex"],
            _ => &["storeVertexOutput"],
        };
        for (item, instruction, next) in calls {
            let r = module.record(item);
            let function = next.checked_sub(r[4])?;
            let Some(name) = functions.get(&function) else { continue };
            if name.split('.').nth(2).is_some_and(|op| named.contains(&op)) {
                let operand = |at: usize| self.integer(next.checked_sub(*r.get(at)?)?);
                let (element, column) = (operand(6)?.try_into().ok()?, operand(8)?.try_into().ok()?);
                self.uses.push(Use { item, instruction, next, function, element, column });
            }
        }
        (bodies == 1).then_some(())
    }

    fn find_elements(&mut self) -> Option<()> {
        let &[10, entry] = self.module.record(*self.named.get(&text("dx.entryPoints"))?) else { return None };
        self.entry = entry + 1;
        self.signatures = *self.meta(self.entry)?.get(3)?;
        let list = match *self.meta(self.signatures)?.get(1 + self.side)? {
            0 => Vec::new(),
            list => self.meta(list)?[1..].to_vec(),
        };
        for (number, element) in list.into_iter().enumerate() {
            let &[_, id, name, _, _, indices, _, _, _, _, _, _] = self.meta(element)? else { return None };
            let ([1, name @ ..], &[_, index]) = (self.meta(name)?, self.meta(indices)?) else { return None };
            let index = self.meta_integer(index)?;
            let row = self.rows.iter().position(|r| i64::from(r.index()) == index && r.name.iter().map(|&b| u64::from(b)).eq(name.iter().copied()))?;
            if self.meta_integer(id)? != number as i64 {
                return None;
            }
            self.elements.push((element, row));
        }
        let known = |u: &Use| self.elements.get(u.element).is_some_and(|e| u.column < self.rows[e.1].mask().count_ones());
        (self.elements.len() == self.rows.len() && self.uses.iter().all(known)).then_some(())
    }

    fn integer(&self, value: u64) -> Option<i64> {
        integer(self.module.record(self.constants.get(&value)?.1))
    }

    /// The metadata record that `reference`, its number and one, names.
    fn meta(&self, reference: u64) -> Option<&[u64]> {
        Some(self.module.record(*self.metadata.get(reference.checked_sub(1)? as usize)?))
    }

    fn meta_integer(&self, reference: u64) -> Option<i64> {
        match *self.meta(reference)? {
            [2, _, value] => self.integer(value),
            _ => None,
        }
    }

    /// A metadata record for a constant of the module.
    fn meta_constant(&self, width: u64, value: u32) -> Option<Vec<u64>> {
        let value = *self.shared.get(&(width, value.into()))?;
        Some(vec![2, self.constants.get(&value)?.0, value])
    }

    /// Of an output the columns the program writes, of an input those it reads.
    fn used(&self, row: &Row) -> u8 {
        if self.side == 0 { row.used() } else { !row.bytes[25] & row.mask() }
    }

    /// Whether the module has the constants that name the columns `kept` of `row`.
    fn can_keep(&self, row: &Row, kept: u8) -> bool {
        let has = |width, value: u32| self.shared.contains_key(&(width, value.into()));
        let count = kept.count_ones();
        kept == row.mask() || has(8, count) && has(32, gather(self.used(row), kept).into()) && (kept == row.narrowed(kept) || (0..count).all(|c| has(8, c)))
    }

    /// The columns of the packed signature with `keep` of each row.
    fn columns(&self, keep: &[u8]) -> usize {
        let rows = self.rows.iter().zip(keep).filter(|&(_, &kept)| kept != 0);
        let end = |(r, &kept): (&Row, &u8)| Some(r.register()? * 4 + 8 - r.narrowed(kept).leading_zeros() as usize);
        rows.filter_map(end).max().unwrap_or(0)
    }

    /// `table`, which has `each` entries for a column of the packed signature, for its `columns`
    /// columns with `keep` of each row.
    fn moved<T: Copy + Default>(&self, keep: &[u8], table: &[T], each: usize, columns: usize) -> Option<Vec<T>> {
        let mut new = vec![T::default(); each * columns];
        for (row, &kept) in self.rows.iter().zip(keep) {
            let Some(register) = row.register() else { continue };
            let from = (0..4).filter(|c| kept >> c & 1 != 0);
            for (to, from) in from.enumerate() {
                let (to, from) = (register * 4 + row.first() as usize + to, register * 4 + from);
                new.get_mut(each * to..each * (to + 1))?.copy_from_slice(table.get(each * from..each * (from + 1))?);
            }
        }
        Some(new)
    }

    /// The container with the columns `keep` of each row of the signature.
    fn without(&self, keep: &[u8]) -> Option<Vec<u8>> {
        if self.rows.iter().map(Row::mask).eq(keep.iter().copied()) {
            return Some(self.container.raw.to_vec());
        }
        let mut dxil = part(self.container, DXIL)?[..24].to_vec();
        let code = self.module.with(&self.edits(keep)?)?;
        put(&mut dxil, 4, ((24 + code.len()) / 4) as u32);
        put(&mut dxil, 20, code.len() as u32);
        dxil.extend(code);
        let signature = [ISG1, OSG1][self.side];
        let mut parts = Vec::new();
        for p in &self.container.parts {
            parts.push((
                p.fourcc,
                match p.fourcc {
                    DXIL => Cow::Owned(std::mem::take(&mut dxil)),
                    PSV0 => Cow::Owned(self.validation(p.data, keep)?),
                    // None, as in every translation.
                    HASH => Cow::Owned(vec![0; p.data.len()]),
                    name if name == signature => Cow::Owned(self.signature(p.data, keep)?),
                    _ => Cow::Borrowed(p.data),
                },
            ));
        }
        Some(whole(&parts))
    }

    /// The changes to the bitcode.
    fn edits(&self, keep: &[u8]) -> Option<Edits> {
        let mut edits = Edits::new();
        // The new number of each element.
        let numbers: Vec<usize> = self
            .elements
            .iter()
            .scan(0, |n, e| Some(std::mem::replace(n, *n + usize::from(keep[e.1] != 0))))
            .collect();
        let mut gone = Vec::new();
        for u in &self.uses {
            let row = self.elements[u.element].1;
            let (kept, place) = (keep[row], 1 << (self.rows[row].first() + u.column));
            if kept & place == 0 {
                // The signature does not list this read.
                if self.side == 0 {
                    return None;
                }
                gone.push(u.instruction);
                edits.insert(u.item, Vec::new());
                continue;
            }
            let mut call = self.module.record(u.item).to_vec();
            let (number, column) = (numbers[u.element], (kept & (place - 1)).count_ones());
            if number != u.element {
                call[6] = u.next - self.shared.get(&(32, number as i64))?;
            }
            if column != u.column {
                call[8] = u.next - self.shared.get(&(8, column.into()))?;
            }
            if (number, column) != (u.element, u.column) {
                edits.insert(u.item, vec![call]);
            }
        }
        // What is attached to an instruction names it by its number.
        for (i, item) in self.module.items.iter().enumerate() {
            let r = self.module.record(i);
            if item.block == ATTACHMENTS && r.len() % 2 == 0 && !r.is_empty() {
                let new = match gone.binary_search(&r[1]) {
                    Ok(_) => Vec::new(),
                    Err(before) => vec![[&[r[0], r[1] - before as u64], &r[2..]].concat()],
                };
                edits.insert(i, new);
            }
        }
        self.edit_view_state(keep, &mut edits)?;

        // The elements that change, their list and what leads to it are written anew behind the
        // old ones, which nothing names any more.
        let mut new: Vec<Vec<u64>> = Vec::new();
        let mut add = |record: Vec<u64>| {
            new.push(record);
            (self.metadata.len() + new.len()) as u64
        };
        let mut list = vec![3];
        for (old, &(reference, row)) in self.elements.iter().enumerate() {
            let (row, kept) = (&self.rows[row], keep[row]);
            if kept == 0 {
                continue;
            }
            let mut element = self.meta(reference)?.to_vec();
            if numbers[old] != old {
                element[1] = add(self.meta_constant(32, numbers[old] as u32)?);
            }
            if kept != row.mask() {
                element[8] = add(self.meta_constant(8, kept.count_ones())?);
                if element[11] != 0 {
                    // Tag 3, the columns used.
                    let &[code, tag, _] = self.meta(element[11])? else { return None };
                    if self.meta_integer(tag)? != 3 {
                        return None;
                    }
                    let used = add(self.meta_constant(32, gather(self.used(row), kept).into())?);
                    element[11] = add(vec![code, tag, used]);
                }
            }
            list.push(if numbers[old] == old && kept == row.mask() { reference } else { add(element) });
        }
        let mut signatures = self.meta(self.signatures)?.to_vec();
        signatures[1 + self.side] = if list.len() == 1 { 0 } else { add(list) };
        let mut entry = self.meta(self.entry)?.to_vec();
        entry[3] = add(signatures);
        let entry = add(entry);
        edits.insert(*self.named.get(&text("dx.entryPoints"))?, vec![vec![10, entry - 1]]);
        self.append(&mut edits, *self.metadata.last()?, new);
        Some(edits)
    }

    /// Puts `new` behind the record `item`.
    fn append(&self, edits: &mut Edits, item: usize, new: Vec<Vec<u64>>) {
        edits.entry(item).or_insert_with(|| vec![self.module.record(item).to_vec()]).extend(new);
    }

    /// The array that says which outputs depend on which inputs: how many columns there are of
    /// both, then a set of outputs for each input. It gets a length of its own, and so a type.
    fn edit_view_state(&self, keep: &[u8], edits: &mut Edits) -> Option<()> {
        let Some(&named) = self.named.get(&text("dx.viewIdState")) else { return Some(()) };
        let &[_, node] = self.module.record(named) else { return None };
        let &[_, reference] = self.meta(node + 1)? else { return None };
        let &[2, kind, value] = self.meta(reference)? else { return None };
        let &[11, length, of] = self.module.record(*self.types.get(kind as usize)?) else { return None };
        let constant = self.constants.get(&value)?.1;
        let old: Vec<u64> = match self.module.record(constant) {
            [2] => vec![0; length as usize],
            [22, words @ ..] => words.to_vec(),
            [7, values @ ..] => values.iter().map(|&v| Some(self.integer(v)? as u32 as u64)).collect::<Option<_>>()?,
            _ => return None,
        };
        let columns = self.columns(keep);
        let new = match (&old[..], self.side) {
            ([0, _, rest @ ..], 1) => [&[0, columns as u64][..], rest].concat(),
            ([inputs, outputs, table @ ..], 0) => {
                let each = outputs.div_ceil(32) as usize;
                if table.len() != *inputs as usize * each {
                    return None;
                }
                [vec![columns as u64, *outputs], self.moved(keep, table, each, columns)?].concat()
            }
            _ => return None,
        };
        let array = [11, new.len() as u64, of];
        let number = self.types.iter().position(|&t| self.module.record(t) == array).unwrap_or(self.types.len()) as u64;
        if number == self.types.len() as u64 {
            edits.insert(self.type_count, vec![vec![1, number + 1]]);
            self.append(edits, *self.types.last()?, vec![array.to_vec()]);
        }
        edits.insert(constant, vec![vec![1, number], [vec![22], new].concat(), vec![1, kind]]);
        edits.insert(self.metadata[reference as usize - 1], vec![vec![2, number, value]]);
        Some(())
    }

    /// The signature part.
    fn signature(&self, old: &[u8], keep: &[u8]) -> Option<Vec<u8>> {
        let kept: Vec<_> = self.rows.iter().zip(keep).filter(|&(_, &kept)| kept != 0).collect();
        let (mut names, places) = strings_in_order(old, kept.iter().map(|(r, _)| r.at(4)), 8 + 32 * kept.len())?;
        // The SDK's compiler fills up the last word (its table for validation is longer, too).
        if word(part(self.container, PSV0)?, 0)? >= 52 {
            names.resize(names.len().next_multiple_of(4), 0);
        }
        let mut out = [(kept.len() as u32).to_le_bytes(), 8u32.to_le_bytes()].concat();
        for (row, &kept) in kept {
            let mut bytes = *row.bytes;
            put(&mut bytes, 4, *places.get(&row.at(4))?);
            if kept != row.mask() {
                let used = gather(self.used(row), kept) << row.first();
                bytes[24] = row.narrowed(kept);
                bytes[25] = if self.side == 0 { used } else { !used & 15 };
            }
            out.extend_from_slice(&bytes);
        }
        out.extend(names);
        Some(out)
    }

    /// The part with what the runtime checks a pipeline by.
    fn validation(&self, old: &[u8], keep: &[u8]) -> Option<Vec<u8>> {
        let size = word(old, 0)? as usize;
        let mut info = old.get(4..4 + size)?.to_vec();
        // From version 1 on; no use of the view's number.
        if size < 36 || info[25] != 0 {
            return None;
        }
        let mut at = 4 + size;
        let mut take = |n: usize| {
            at += n;
            old.get(at - n..at)
        };
        let count = word(take(4)?, 0)? as usize;
        let mut resources = (count as u32).to_le_bytes().to_vec();
        if count != 0 {
            let each = take(4)?;
            resources.extend_from_slice(each);
            resources.extend_from_slice(take(count * word(each, 0)? as usize)?);
        }
        let length = word(take(4)?, 0)? as usize;
        let texts = take(length)?;
        let length = word(take(4)?, 0)? as usize;
        let indices = take(4 * length)?;
        let counts = [info[28], info[29], info[30]].map(usize::from);
        let count: usize = counts.iter().sum();
        if count != 0 && word(take(4)?, 0)? != 16 {
            return None;
        }
        let first = counts[0] * self.side;
        let mut elements: Vec<Vec<u8>> = Vec::new();
        for (i, element) in take(16 * count)?.chunks_exact(16).enumerate() {
            let mut element = element.to_vec();
            if (first..first + counts[self.side]).contains(&i) {
                let kept = keep[self.elements.get(i - first)?.1];
                if kept == 0 {
                    continue;
                }
                element[10] = element[10] & 0xf0 | kept.count_ones() as u8;
            }
            elements.push(element);
        }
        let registers = |keep: &[u8]| self.columns(keep).div_ceil(4);
        let vectors = usize::from(info[31 + self.side]);
        let each = (usize::from(info[32]) * 4).div_ceil(32) * 4;
        let table = &old[at..];
        // A mesh program has no inputs its outputs could depend on.
        let inputs = if self.side == 0 { vectors } else { 0 };
        if table.len() != inputs * 4 * each || self.side == 1 && info[31] != 0 {
            return None;
        }
        let table = if self.side == 0 { self.moved(keep, table, each, registers(keep) * 4)? } else { Vec::new() };
        info[31 + self.side] = registers(keep) as u8;
        info[28 + self.side] = keep.iter().filter(|&&kept| kept != 0).count() as u8;

        // The names and lists of indices still in use, in their order.
        let entry = if size >= 52 { word(&info, 48)? } else { 0 };
        let used = elements.iter().map_while(|e| word(e, 0)).chain([0, entry]);
        let (mut texts, places) = strings(texts, used, 0)?;
        texts.resize(texts.len().next_multiple_of(4), 0);
        if size >= 52 {
            put(&mut info, 48, places[&entry]);
        }
        let mut lists: BTreeMap<(u32, u8), u32> = elements.iter().map_while(|e| Some(((word(e, 4)?, e[8]), 0))).collect();
        let mut new = Vec::new();
        for (&(from, rows), to) in &mut lists {
            *to = new.len() as u32 / 4;
            new.extend_from_slice(indices.get(from as usize * 4..(from as usize + usize::from(rows)) * 4)?);
        }
        for e in &mut elements {
            let list = lists[&(word(e, 4)?, e[8])];
            let name = places[&word(e, 0)?];
            put(e, 0, name);
            put(e, 4, list);
        }
        let mut out = old[..4].to_vec();
        out.extend(info);
        out.extend(resources);
        out.extend((texts.len() as u32).to_le_bytes());
        out.extend(texts);
        out.extend((new.len() as u32 / 4).to_le_bytes());
        out.extend(new);
        if !elements.is_empty() {
            out.extend(16u32.to_le_bytes());
            out.extend(elements.concat());
        }
        out.extend(table);
        Some(out)
    }
}

/// A container of `parts`.
fn whole(parts: &[(Name, Cow<'_, [u8]>)]) -> Vec<u8> {
    let mut out = b"DXBC".to_vec();
    out.extend([0; 16]);
    // The version, the size, the number of parts.
    for word in [1, 0, parts.len() as u32] {
        out.extend(word.to_le_bytes());
    }
    let mut at = 32 + 4 * parts.len();
    for (_, data) in parts {
        out.extend((at as u32).to_le_bytes());
        at += 8 + data.len();
    }
    put(&mut out, 24, at as u32);
    for (name, data) in parts {
        out.extend(name);
        out.extend((data.len() as u32).to_le_bytes());
        out.extend_from_slice(data);
    }
    let digest = digest(&out);
    out[4..20].copy_from_slice(&digest);
    out
}

/// The value of an integer constant's record.
fn integer(record: &[u64]) -> Option<i64> {
    match *record {
        [2] => Some(0),
        [4, value] => Some((value >> 1) as i64 * if value & 1 == 0 { 1 } else { -1 }),
        _ => None,
    }
}

fn text(text: &str) -> Vec<u64> {
    text.bytes().map(u64::from).collect()
}

type Name = [u8; 4];
const DXIL: Name = *b"DXIL";
const PSV0: Name = *b"PSV0";
const ISG1: Name = *b"ISG1";
const OSG1: Name = *b"OSG1";
const PSG1: Name = *b"PSG1";
const HASH: Name = *b"HASH";

struct Part<'a> {
    fourcc: Name,
    data: &'a [u8],
    #[cfg(test)]
    offset: usize,
}

/// A container: its parts, in their order.
struct Container<'a> {
    raw: &'a [u8],
    parts: Vec<Part<'a>>,
}

impl<'a> Container<'a> {
    fn parse(raw: &'a [u8]) -> Option<Self> {
        if raw.get(..4)? != b"DXBC" || word(raw, 24)? as usize != raw.len() {
            return None;
        }
        let part = |i: usize| {
            let offset = word(raw, 32 + 4 * i)? as usize;
            let len = word(raw, offset + 4)? as usize;
            Some(Part {
                fourcc: raw.get(offset..offset + 4)?.try_into().ok()?,
                data: raw.get(offset + 8..(offset + 8).checked_add(len)?)?,
                #[cfg(test)]
                offset,
            })
        };
        let parts = (0..word(raw, 28)? as usize).map(part).collect::<Option<_>>()?;
        Some(Self { raw, parts })
    }

    fn part(&self, name: Name) -> Option<&Part<'a>> {
        self.parts.iter().find(|p| p.fourcc == name)
    }
}

/// The sum D3D12 looks at, of a whole container.
fn digest(container: &[u8]) -> [u8; 16] {
    hash(container.get(20..).unwrap_or_default())
}

const MD5_K: [u32; 64] = [
    0xd76a_a478, 0xe8c7_b756, 0x2420_70db, 0xc1bd_ceee,
    0xf57c_0faf, 0x4787_c62a, 0xa830_4613, 0xfd46_9501,
    0x6980_98d8, 0x8b44_f7af, 0xffff_5bb1, 0x895c_d7be,
    0x6b90_1122, 0xfd98_7193, 0xa679_438e, 0x49b4_0821,
    0xf61e_2562, 0xc040_b340, 0x265e_5a51, 0xe9b6_c7aa,
    0xd62f_105d, 0x0244_1453, 0xd8a1_e681, 0xe7d3_fbc8,
    0x21e1_cde6, 0xc337_07d6, 0xf4d5_0d87, 0x455a_14ed,
    0xa9e3_e905, 0xfcef_a3f8, 0x676f_02d9, 0x8d2a_4c8a,
    0xfffa_3942, 0x8771_f681, 0x6d9d_6122, 0xfde5_380c,
    0xa4be_ea44, 0x4bde_cfa9, 0xf6bb_4b60, 0xbebf_bc70,
    0x289b_7ec6, 0xeaa1_27fa, 0xd4ef_3085, 0x0488_1d05,
    0xd9d4_d039, 0xe6db_99e5, 0x1fa2_7cf8, 0xc4ac_5665,
    0xf429_2244, 0x432a_ff97, 0xab94_23a7, 0xfc93_a039,
    0x655b_59c3, 0x8f0c_cc92, 0xffef_f47d, 0x8584_5dd1,
    0x6fa8_7e4f, 0xfe2c_e6e0, 0xa301_4314, 0x4e08_11a1,
    0xf753_7e82, 0xbd3a_f235, 0x2ad7_d2bb, 0xeb86_d391,
];

/// The container hash D3D12 checks: MD5 whose last block carries the bit
/// count first and `2 * bytes + 1` last instead of standard padding.
fn hash(data: &[u8]) -> [u8; 16] {
    let len = data.len();
    let left = len % 64;
    let mut tail = [0u8; 128];
    let tail_len = if left < 56 {
        tail[..4].copy_from_slice(&((len as u32) << 3).to_le_bytes());
        tail[4..4 + left].copy_from_slice(&data[len - left..]);
        tail[4 + left] = 0x80;
        tail[60..64].copy_from_slice(&(((len as u32) << 1) | 1).to_le_bytes());
        64
    } else {
        tail[..left].copy_from_slice(&data[len - left..]);
        tail[left] = 0x80;
        tail[64..68].copy_from_slice(&((len as u32) << 3).to_le_bytes());
        tail[124..128].copy_from_slice(&(((len as u32) << 1) | 1).to_le_bytes());
        128
    };
    let mut state = [0x6745_2301u32, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
    for block in data[..len - left]
        .as_chunks::<64>()
        .0
        .iter()
        .chain(tail[..tail_len].as_chunks::<64>().0)
    {
        md5_block(&mut state, block);
    }
    let mut out = [0; 16];
    for (o, s) in out.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        o.copy_from_slice(&s.to_le_bytes());
    }
    out
}

#[inline]
fn md5_block(state: &mut [u32; 4], block: &[u8; 64]) {
    const S0: [u32; 4] = [7, 12, 17, 22];
    const S1: [u32; 4] = [5, 9, 14, 20];
    const S2: [u32; 4] = [4, 11, 16, 23];
    const S3: [u32; 4] = [6, 10, 15, 21];

    let mut x = [0u32; 16];
    for (dst, chunk) in x.iter_mut().zip(block.as_chunks::<4>().0) {
        *dst = u32::from_le_bytes(*chunk);
    }
    let [mut a, mut b, mut c, mut d] = *state;

    for i in 0..16 {
        let f = (b & c) | (!b & d);
        let r = a.wrapping_add(f).wrapping_add(MD5_K[i]).wrapping_add(x[i]).rotate_left(S0[i & 3]);
        (a, b, c, d) = (d, b.wrapping_add(r), b, c);
    }
    for i in 16..32 {
        let f = (d & b) | (!d & c);
        let g = (5 * i + 1) & 15;
        let r = a.wrapping_add(f).wrapping_add(MD5_K[i]).wrapping_add(x[g]).rotate_left(S1[i & 3]);
        (a, b, c, d) = (d, b.wrapping_add(r), b, c);
    }
    for i in 32..48 {
        let f = b ^ c ^ d;
        let g = (3 * i + 5) & 15;
        let r = a.wrapping_add(f).wrapping_add(MD5_K[i]).wrapping_add(x[g]).rotate_left(S2[i & 3]);
        (a, b, c, d) = (d, b.wrapping_add(r), b, c);
    }
    for i in 48..64 {
        let f = c ^ (b | !d);
        let g = (7 * i) & 15;
        let r = a.wrapping_add(f).wrapping_add(MD5_K[i]).wrapping_add(x[g]).rotate_left(S3[i & 3]);
        (a, b, c, d) = (d, b.wrapping_add(r), b, c);
    }

    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
}

#[cfg(test)]
mod tests {
    use std::ffi::c_void;
    use std::path::{Path, PathBuf};

    use super::*;

    enum Node {
        Block(u32, Vec<Node>),
        Record(Vec<u64>),
        /// Values and their widths.
        Fields(Vec<(u64, u32)>),
    }
    use Node::*;

    fn write(out: &mut Out, nodes: &[Node], width: u32) {
        for node in nodes {
            match node {
                Record(record) => out.record(record, width),
                Fields(fields) => fields.iter().for_each(|&(value, width)| out.fixed(value, width)),
                Block(number, inner) => {
                    out.fixed(1, width);
                    out.vbr(u64::from(*number), 8);
                    out.vbr(4, 4);
                    out.align();
                    let at = out.bytes.len();
                    out.fixed(0, 32);
                    write(out, inner, 4);
                    out.fixed(0, 4);
                    out.align();
                    let words = (out.bytes.len() - at) / 4 - 1;
                    put(&mut out.bytes, at, words as u32);
                }
            }
        }
    }

    fn words(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    fn named(code: u64, name: &str) -> Vec<u64> {
        [vec![code], text(name)].concat()
    }

    /// Name, index, system value, register, columns, those used.
    type Element = (&'static str, u32, u32, u32, u8, u8);

    /// The names of `elements`, each once, and where each one's starts.
    fn names(elements: &[Element], start: usize) -> (Vec<u8>, Vec<u32>) {
        let mut names: Vec<u8> = Vec::new();
        let place = |e: &Element| {
            let name = [e.0.as_bytes(), &[0]].concat();
            let at = names.windows(name.len()).position(|w| w == name).unwrap_or(names.len());
            if at == names.len() {
                names.extend(name);
            }
            (start + at) as u32
        };
        let places = elements.iter().map(place).collect();
        (names, places)
    }

    /// A program that writes (`side` 1) or reads (0) the used columns of `elements`, for 128
    /// vertices and primitives. Its last instruction has metadata attached. `more` stands behind
    /// the other blocks.
    fn program(side: usize, elements: &[Element], more: Vec<Node>) -> Vec<u8> {
        let packed = elements.iter().map(|e| e.3 * 4 + 8 - e.4.leading_zeros()).max().unwrap();
        let registers = packed.div_ceil(4);
        // Which of the pixel program's four outputs column n goes into: the low bits of n.
        let table: Vec<u32> = (0..packed).map(|n| n % 16).collect();
        let state = if side == 1 { vec![0, packed, 0] } else { [&[packed, 4][..], &table].concat() };

        // The values: two functions, the i32 0 to 40 from 2 on and 171, the i8 0 to 4 from 44
        // on, a float, the array. Those of the function start at 51.
        let number = |n: u64| Record(if n == 0 { vec![2] } else { vec![4, n * 2] });
        let mut constants = vec![Record(vec![1, 1])];
        constants.extend((0..=40).chain([171]).map(number));
        constants.push(Record(vec![1, 2]));
        constants.extend((0..=4).map(number));
        let array = [vec![7], state.iter().map(|&n| u64::from(n) + 2).collect()].concat();
        constants.extend([vec![1, 3], vec![6, 0], vec![1, 7], array].map(Record));

        let mut metadata: Vec<Node> = Vec::new();
        let mut add = |record: Vec<u64>| {
            metadata.push(Record(record));
            metadata.len() as u64
        };
        let mut list = vec![3];
        for (i, &(name, index, system, register, mask, used)) in elements.iter().enumerate() {
            let first = mask.trailing_zeros();
            let [id, index, rows, register, tag, used] =
                [i as u32, index, 1, register, 3, (used >> first).into()].map(|n| add(vec![2, 1, u64::from(n) + 2]));
            let [kind, columns, first] = [system.min(3), mask.count_ones(), first].map(|n| add(vec![2, 2, u64::from(n) + 44]));
            let (name, index, usage) = (add(named(1, name)), add(vec![3, index]), add(vec![3, tag, used]));
            list.push(add(vec![3, id, name, kind, kind, index, kind, rows, columns, register, first, usage]));
        }
        let list = add(list);
        let signatures = add(if side == 1 { vec![3, 0, list, 0] } else { vec![3, list, 0, 0] });
        let (main, name) = (add(vec![2, 4, 0]), add(named(1, "main")));
        let entry = add(vec![3, main, name, signatures, 0, 0]);
        let state_value = add(vec![2, 7, 50]);
        let state_node = add(vec![3, state_value]);
        for (name, node) in [("dx.entryPoints", entry), ("dx.viewIdState", state_node)] {
            metadata.extend([named(4, name), vec![10, node - 1]].map(Record));
        }

        let (mut next, mut body) = (51, vec![Record(vec![1, 1])]);
        for (i, &(_, _, _, _, mask, used)) in elements.iter().enumerate() {
            for column in (0..4).filter(|c| used >> c & 1 != 0) {
                let column = u64::from(column - mask.trailing_zeros());
                // The type, the function, the operation, the element, the row, the column.
                let mut call = vec![34, 0, 1 << 15, 5, next - 1, next - 43, next - 2 - i as u64, next - 2, next - 44 - column];
                call.extend(if side == 1 { vec![next - 49, next - 2] } else { vec![next - 2] });
                body.push(Record(call));
                next += 1 - side as u64;
            }
        }
        let calls = body.len() as u64 - 1;
        body.extend([Record(vec![10]), Block(ATTACHMENTS, vec![Record(vec![11, calls, 0, 0])])]);
        let (op, returns) = if side == 1 { ("dx.op.storeVertexOutput.f32", 0) } else { ("dx.op.loadInput.f32", 3) };
        let types = [
            vec![1, 8],
            vec![2],
            vec![7, 32],
            vec![7, 8],
            vec![3],
            vec![21, 0, 0],
            vec![21, 0, returns, 1, 1, 1, 2],
            vec![16],
            vec![11, state.len() as u64, 1],
        ];
        let mut module = vec![
            Record(vec![1, 1]),
            Block(TYPES, types.map(Record).into()),
            Record(vec![8, 4, 0, 0, 0]),
            Record(vec![8, 5, 0, 1, 0]),
            Block(CONSTANTS, constants),
            Block(METADATA, metadata),
            Block(SYMBOLS, [[vec![1, 0], text("main")].concat(), [vec![1, 1], text(op)].concat()].map(Record).into()),
            Block(FUNCTION, body),
        ];
        module.extend(more);
        let mut code = Out::default();
        code.fixed(0xdec0_4342, 32);
        write(&mut code, &[Block(MODULE, module)], 2);
        let size = code.bytes.len() as u32;
        let dxil = [words(&[0x6_0066, 6 + size / 4, 0x4c49_5844, 0x106, 16, size]), code.bytes].concat();

        let (text, places) = names(elements, 8 + 32 * elements.len());
        let mut signature = words(&[elements.len() as u32, 8]);
        for (&(_, index, system, register, mask, used), name) in elements.iter().zip(places) {
            signature.extend(words(&[0, name, index, system, 3, register]));
            signature.extend([mask, if side == 1 { !used & 15 } else { used }, 0, 0, 0, 0, 0, 0]);
        }
        signature.extend(text);

        let mut validation = words(&[48, 0, 0, 0, 128 | 128 << 16, 0, 0]);
        let (count, registers) = (elements.len() as u8, registers as u8);
        let counts = if side == 1 { [0, count, 0, 0, registers] } else { [count, 0, 0, registers, 1] };
        validation.extend([&[0; 4][..], &counts, &[0; 15]].concat());
        let (mut text, places) = names(elements, 1);
        text.insert(0, 0);
        text.resize(text.len().next_multiple_of(4), 0);
        let mut indices: Vec<u32> = elements.iter().map(|e| e.1).collect();
        indices.sort_unstable();
        indices.dedup();
        validation.extend([words(&[0, text.len() as u32]), text, words(&[indices.len() as u32])].concat());
        validation.extend(words(&indices));
        validation.extend(words(&[16]));
        for (&(_, index, _, register, mask, _), name) in elements.iter().zip(places) {
            let columns = (mask.trailing_zeros() << 4 | mask.count_ones() | 0x40) as u8;
            validation.extend(words(&[name, indices.partition_point(|&i| i < index) as u32]));
            validation.extend([1, register as u8, columns, 0, 3, 2, 0, 0]);
        }
        if side == 0 {
            validation.extend(words(&table));
            validation.resize(validation.len() + (usize::from(registers) * 4 - table.len()) * 4, 0);
        }
        whole(&[([ISG1, OSG1][side], signature.into()), (PSV0, validation.into()), (DXIL, dxil.into())])
    }

    /// What `reference` says, with all it leads to.
    fn told(p: &Program, reference: u64) -> String {
        match p.meta(reference) {
            None => "none".to_owned(),
            Some([1, name @ ..]) => format!("{name:?}"),
            Some(&[2, kind, value]) => format!("{:?} {:?}", p.module.record(p.types[kind as usize]), p.integer(value)),
            Some(node) => node[1..].iter().map(|&r| format!("({})", told(p, r))).collect(),
        }
    }

    /// All that a container says of one side of its interface.
    #[derive(Debug, PartialEq)]
    struct Interface {
        entry: String,
        view_state: Vec<i64>,
        uses: Vec<(usize, u32)>,
        attached: Vec<u64>,
        signature: Vec<u8>,
        validation: Vec<u8>,
    }

    fn interface(bytes: &[u8], side: usize) -> Interface {
        let container = Container::parse(bytes).unwrap();
        assert_eq!(bytes[4..20], digest(bytes));
        let [signature, validation] = [[ISG1, OSG1][side], PSV0].map(|name| part(&container, name).unwrap());
        let rows = rows(signature).unwrap();
        let p = Program::read(&container, side, &rows).unwrap();
        let node = p.module.record(p.named[&text("dx.viewIdState")])[1] + 1;
        let &[2, kind, value] = p.meta(p.meta(node).unwrap()[1]).unwrap() else { panic!() };
        let view_state: Vec<i64> = match p.module.record(p.constants[&value].1) {
            [7, values @ ..] => values.iter().map(|&v| p.integer(v).unwrap()).collect(),
            [22, values @ ..] => values.iter().map(|&v| v as i64).collect(),
            other => panic!("{other:?}"),
        };
        assert_eq!(p.module.record(p.types[kind as usize]), [11, view_state.len() as u64, 1]);
        let attached = |i: &usize| p.module.items[*i].block == ATTACHMENTS && !p.module.record(*i).is_empty();
        Interface {
            entry: told(&p, p.entry),
            view_state,
            uses: p.uses.iter().map(|u| (u.element, u.column)).collect(),
            attached: p.module.record((0..p.module.items.len()).find(attached).unwrap()).to_vec(),
            signature: signature.to_vec(),
            validation: validation.to_vec(),
        }
    }

    /// 32 components: two groups at a time on RTX, 7 user param slots on RDNA 2.
    const OUTPUTS: [Element; 9] = [
        ("SV_Position", 0, 1, 0, 0b1111, 0b1111),
        ("TEXCOORD", 0, 0, 1, 0b1111, 0b1111),
        ("TEXCOORD", 1, 0, 2, 0b1111, 0b1111),
        ("TEXCOORD", 2, 0, 3, 0b0111, 0b0111),
        ("TEXCOORD", 3, 0, 3, 0b1000, 0b1000),
        ("NORMAL", 0, 0, 4, 0b1111, 0b1111),
        ("NORMAL", 1, 0, 5, 0b1111, 0b0111),
        ("COLOR", 0, 0, 6, 0b1111, 0b1111),
        ("COLOR", 1, 0, 7, 0b1111, 0b1111),
    ];
    /// The columns a pixel program reads of each.
    const READ: [u8; 9] = [0b0011, 0b0101, 0, 0b0010, 0b1000, 0b0111, 0, 0b0001, 0];

    fn inputs(read: [u8; 9]) -> [Element; 9] {
        std::array::from_fn(|i| {
            let (name, index, system, register, mask, _) = OUTPUTS[i];
            (name, index, system, register, mask, read[i])
        })
    }

    #[test]
    fn a_trimmed_pair_says_what_one_written_so_does() {
        let (mesh, pixel) = (program(1, &OUTPUTS, Vec::new()), program(0, &inputs(READ), Vec::new()));
        let (new_mesh, new_pixel, saved_comps, saved_slots) = trim_pair_inner(&mesh, &pixel, Mode::Rdna2).unwrap();
        let new_pixel = new_pixel.expect("pixel ISG1 shrank");
        assert_eq!(saved_comps, 20);
        assert_eq!(saved_slots, 5);
        // The registers stay, the columns read move together.
        let mut left = [
            ("SV_Position", 0, 1, 0, 0b1111, 0b1111),
            ("TEXCOORD", 0, 0, 1, 0b0011, 0b0011),
            ("TEXCOORD", 2, 0, 3, 0b0001, 0b0001),
            ("TEXCOORD", 3, 0, 3, 0b1000, 0b1000),
            ("NORMAL", 0, 0, 4, 0b0111, 0b0111),
            ("COLOR", 0, 0, 6, 0b0001, 0b0001),
        ];
        assert_eq!(interface(&new_mesh, 1), interface(&program(1, &left, Vec::new()), 1));

        left[0].5 = 0b0011;
        let mut asked = interface(&program(0, &left, Vec::new()), 0);
        // The outputs a column goes into are those of the column it was.
        let was = [(0, 0), (1, 1), (2, 2), (3, 3), (4, 4), (5, 6), (12, 13), (15, 15), (16, 16), (17, 17), (18, 18), (24, 24)];
        let mut table = [0; 28];
        for (now, before) in was {
            table[now] = before % 16;
        }
        asked.view_state = [25, 4].into_iter().chain(table[..25].iter().map(|&n| n.into())).collect();
        asked.validation.truncate(asked.validation.len() - 4 * table.len());
        asked.validation.extend(words(&table));
        assert_eq!(interface(&new_pixel, 0), asked);
        // Nothing is left to do then.
        assert!(trim_pair_inner(&new_mesh, &new_pixel, Mode::All).is_none());
    }

    /// Regression for Wave 7C native `PS 19acd330dacc8f32` (`ISG1` string-table order):
    /// dropping an earlier unread row (`TEXCOORD20`) before `SV_IsFrontFace0` while keeping later
    /// `TEXCOORD*` rows must serialize the signature string table in kept-row first-appearance order
    /// (`SV_Position`, `COLOR`, `SV_IsFrontFace`, `TEXCOORD`), matching `dxil.dll`'s `ISG1`/`OSG1` check.
    #[test]
    fn dropped_early_row_preserves_signature_string_first_appearance_order() {
        let ms_out: [Element; 6] = [
            ("SV_Position", 0, 1, 0, 0b1111, 0b1111),
            ("COLOR", 0, 0, 1, 0b1111, 0b1111),
            ("TEXCOORD", 20, 0, 2, 0b1111, 0b1111),
            ("NORMAL", 0, 0, 3, 0b1111, 0b1111),
            ("TEXCOORD", 0, 0, 4, 0b1111, 0b1111),
            ("TEXCOORD", 1, 0, 5, 0b1111, 0b1111),
        ];
        // Note: `TEXCOORD20` (rw=0) appears BEFORE `NORMAL0` and `SV_IsFrontFace0`, followed by kept `TEXCOORD0`/`1`.
        let ps_in: [Element; 7] = [
            ("SV_Position", 0, 1, 0, 0b1111, 0b1111),
            ("COLOR", 0, 0, 1, 0b1111, 0b1111),
            ("TEXCOORD", 20, 0, 2, 0b1111, 0),
            ("SV_IsFrontFace", 0, 9, 3, 0b0001, 0b0001),
            ("NORMAL", 0, 0, 4, 0b1111, 0b1111),
            ("TEXCOORD", 0, 0, 5, 0b1111, 0b1111),
            ("TEXCOORD", 1, 0, 6, 0b1111, 0b1111),
        ];
        let (mesh, pixel) = (program(1, &ms_out, Vec::new()), program(0, &ps_in, Vec::new()));
        let (new_mesh, new_pixel, saved_comps, saved_slots) = trim_pair_inner(&mesh, &pixel, Mode::Rdna2).expect("trimmed");
        let new_pixel = new_pixel.expect("pixel ISG1 shrank");
        assert_eq!((saved_comps, saved_slots), (4, 1));

        // Verify both OSG1 (`NORMAL` now before `TEXCOORD`) and ISG1 (`SV_IsFrontFace`, `NORMAL` now before `TEXCOORD`)
        // match freshly serialized signatures byte-for-byte.
        let want_ms: [Element; 5] = [ms_out[0], ms_out[1], ms_out[3], ms_out[4], ms_out[5]];
        let want_ps: [Element; 6] = [ps_in[0], ps_in[1], ps_in[3], ps_in[4], ps_in[5], ps_in[6]];
        let want_ms_prog = program(1, &want_ms, Vec::new());
        let want_ps_prog = program(0, &want_ps, Vec::new());
        let got_osg = part(&Container::parse(&new_mesh).unwrap(), OSG1).unwrap();
        let want_osg = part(&Container::parse(&want_ms_prog).unwrap(), OSG1).unwrap();
        assert_eq!(got_osg, want_osg, "OSG1 string table must follow kept-row first-appearance order");
        assert_eq!(&got_osg[8 + 32 * want_ms.len()..], b"SV_Position\0COLOR\0NORMAL\0TEXCOORD\0");

        let got_isg = part(&Container::parse(&new_pixel).unwrap(), ISG1).unwrap();
        let want_isg = part(&Container::parse(&want_ps_prog).unwrap(), ISG1).unwrap();
        assert_eq!(got_isg, want_isg, "ISG1 string table must follow kept-row first-appearance order");
        assert_eq!(&got_isg[8 + 32 * want_ps.len()..], b"SV_Position\0COLOR\0SV_IsFrontFace\0NORMAL\0TEXCOORD\0");

        // When the retail Wave 7C+7D pack and dxil.dll are present, explicitly validate the exact failing pair too.
        if let (Some(pack_path), Some(mut validator)) = (retail_pack_path(), DxilValidator::load()) {
            use super::super::desc::Stage;
            use super::super::pack::Pack;
            let pack = Pack::open(&pack_path).expect("open pack");
            if let (Some(m), Some(px)) = (pack.find(0x0a2e_a81c_a59d_6510, Stage::Mesh), pack.find(0x19ac_d330_dacc_8f32, Stage::Pixel))
                && let Some((tm, tp, ..)) = trim_pair_inner(&m.code, &px.code, Mode::Rdna2)
            {
                validator.validate(&tm).expect("retail MS 0a2ea81ca59d6510 validates");
                let tp = tp.expect("retail PS 19acd330dacc8f32 trimmed");
                validator.validate(&tp).expect("retail PS 19acd330dacc8f32 validates");
            }
        }
    }

    #[test]
    fn depth_only_mesh_strips_all_user_outputs_and_preserves_system_values() {
        let outputs: [Element; 6] = [
            ("SV_Position", 0, 1, 0, 0b1111, 0b1111),
            ("SV_ClipDistance", 0, 2, 1, 0b0001, 0b0001),
            ("TEXCOORD", 0, 0, 2, 0b1111, 0b1111),
            ("NORMAL", 0, 0, 3, 0b1111, 0b1111),
            ("SV_RenderTargetArrayIndex", 0, 4, 4, 0b0001, 0b0001),
            ("COLOR", 0, 0, 5, 0b1111, 0b1111),
        ];
        let mesh = program(1, &outputs, Vec::new());
        assert!(may_depth_only(&mesh, Mode::Rdna2));
        assert!(may_depth_only(&mesh, Mode::Nvidia));
        assert!(!may_depth_only(&mesh, Mode::Off));
        let (trimmed, saved_comps, saved_slots) = trim_depth_inner(&mesh, Mode::Rdna2).unwrap();
        assert_eq!(saved_comps, 12);
        assert_eq!(saved_slots, 3);
        let expected = [outputs[0], outputs[1], outputs[4]];
        assert_eq!(interface(&trimmed, 1), interface(&program(1, &expected, Vec::new()), 1));
        assert!(!may_depth_only(&trimmed, Mode::All));
        assert!(trim_depth_inner(&trimmed, Mode::All).is_none());
    }

    #[test]
    fn a_pair_stays_as_it_is() {
        let (mesh, pixel) = (program(1, &OUTPUTS, Vec::new()), program(0, &inputs(READ), Vec::new()));
        // All of it is read.
        assert!(trim_pair_inner(&mesh, &program(0, &inputs(OUTPUTS.map(|e| e.4)), Vec::new()), Mode::All).is_none());
        // Small pair saving 4 comps: NVIDIA skips (>= 8 groups), RDNA 2 trims (>= 4 saved comps = 1 param slot!).
        let small = program(1, &OUTPUTS[..2], Vec::new());
        let few = program(0, &inputs([0b0011, 0, 0, 0, 0, 0, 0, 0, 0])[..2], Vec::new());
        assert!(trim_pair_inner(&small, &few, Mode::Nvidia).is_none());
        assert!(trim_pair_inner(&small, &few, Mode::Rdna2).is_some());
        assert!(trim_pair_inner(&small, &few, Mode::All).is_some());
        // Small pair saving only 2 comps: RDNA 2 skips (< 4 comps), All trims.
        let save_two = program(0, &inputs([0b0011, 0b0011, 0, 0, 0, 0, 0, 0, 0])[..2], Vec::new());
        assert!(trim_pair_inner(&small, &save_two, Mode::Rdna2).is_none());
        assert!(trim_pair_inner(&small, &save_two, Mode::All).is_some());
        // Unknown block in mesh causes safe bailout.
        let odd = || vec![Block(18, Vec::new())];
        assert!(trim_pair_inner(&program(1, &OUTPUTS, odd()), &pixel, Mode::All).is_none());
        // Unknown block in pixel falls back safely when PS edits are needed (none of OUTPUTS are absent from inputs(READ)).
        assert!(trim_pair_inner(&mesh, &program(0, &inputs(READ), odd()), Mode::All).is_none());
        // When PS only declares SV_Position (extra MS outputs absent from ISG1), PS is not even parsed or mutated!
        let pos_only_ps = program(0, &[("SV_Position", 0, 1, 0, 0b1111, 0b0011)], odd());
        let (trimmed_m, trimmed_p, saved_comps, _) = trim_pair_inner(&mesh, &pos_only_ps, Mode::Rdna2).unwrap();
        assert!(trimmed_p.is_none(), "PS ISG1 unchanged -> zero PS rewrite");
        assert_eq!(saved_comps, 28);
        assert!(super::super::values::misfit(&super::super::values::handed_on(&trimmed_m).unwrap(), &super::super::values::taken(&pos_only_ps).unwrap(), true).is_none());
        // The program reads a column that its signature does not list.
        let mut hidden = pixel;
        let at = Container::parse(&hidden).unwrap().part(ISG1).unwrap().offset;
        assert_eq!(std::mem::replace(&mut hidden[at + 16 + 32 + 25], 0b0001), 0b0101);
        assert!(trim_pair_inner(&mesh, &hidden, Mode::All).is_none());
    }

    #[test]
    fn a_value_may_lie_elsewhere_in_the_pixel_program() {
        let mesh = program(1, &OUTPUTS, Vec::new());
        let mut elsewhere = inputs(READ);
        // Another register, and the first column of its own in the place of the last beside another value.
        (elsewhere[5].3, elsewhere[4].3, elsewhere[4].4, elsewhere[4].5) = (9, 8, 0b0001, 0b0001);
        let (m1, p1, ..) = trim_pair_inner(&mesh, &program(0, &elsewhere, Vec::new()), Mode::Rdna2).unwrap();
        let (m0, p0, ..) = trim_pair_inner(&mesh, &program(0, &inputs(READ), Vec::new()), Mode::Rdna2).unwrap();
        assert!(m1 == m0);
        let (p1, p0) = (p1.unwrap(), p0.unwrap());
        let (one, other) = (interface(&p1, 0), interface(&p0, 0));
        assert_eq!(one.uses, other.uses);
        let of = |bytes: &[u8]| rows(part(&Container::parse(bytes).unwrap(), ISG1).unwrap()).unwrap().iter().map(|r| (r.register(), r.mask())).collect::<Vec<_>>();
        assert_eq!((of(&p1)[3], of(&p1)[4]), ((Some(8), 0b0001), (Some(9), 0b0111)));
    }

    #[test]
    fn what_the_program_weighs_itself_is_read_though_the_signature_is_silent() {
        let mesh = program(1, &OUTPUTS, Vec::new());
        let elements = [&inputs(READ)[..], &[("SV_Barycentrics", 0, 23, 9, 0b0111, 0b0110)]].concat();
        let said = program(0, &elements, Vec::new());
        let mut silent = said.clone();
        let at = Container::parse(&silent).unwrap().part(ISG1).unwrap().offset;
        assert_eq!(std::mem::replace(&mut silent[at + 16 + 32 + 25], 0), 0b0101);
        // (As the compiler would have marked it.)
        let mark = digest(&silent);
        silent[4..20].copy_from_slice(&mark);
        let (m1, p1, ..) = trim_pair_inner(&mesh, &said, Mode::Rdna2).unwrap();
        let (m2, p2, ..) = trim_pair_inner(&mesh, &silent, Mode::Rdna2).unwrap();
        assert!(m1 == m2);
        assert_eq!(interface(&p1.unwrap(), 0).uses, interface(&p2.unwrap(), 0).uses);
    }

    #[test]
    fn the_switch_and_vendor_policy_work() {
        assert_eq!(Mode::from_env(rays::AMD, None), Mode::Rdna2);
        assert_eq!(Mode::from_env(rays::AMD, Some("1")), Mode::Rdna2);
        assert_eq!(Mode::from_env(0x10de, None), Mode::Nvidia);
        assert_eq!(Mode::from_env(rays::AMD, Some("0")), Mode::Off);
        assert_eq!(Mode::from_env(rays::AMD, Some(" off ")), Mode::Off);
        assert_eq!(Mode::from_env(0x10de, Some("false")), Mode::Off);
        assert_eq!(Mode::from_env(rays::AMD, Some("all")), Mode::All);
        assert_eq!(Mode::from_env(0x10de, Some("all")), Mode::All);
    }

    #[test]
    fn groups_follow_from_what_is_declared() {
        let held = [(9, 9), (23, 4), (24, 3), (31, 3), (32, 2), (47, 2), (48, 1), (62, 1)];
        for (components, n) in held {
            assert_eq!(groups(128, 128, components), n, "{components}");
        }
    }

    #[test]
    fn abbreviated_records_are_read_and_written_whole() {
        // For the constants: code 22, then an array of seven bits each.
        let abbreviation = [(2, 4), (3, 5), (1, 1), (22, 8), (0, 1), (3, 3), (0, 1), (1, 3), (7, 5)];
        let record = [(4, 4), (3, 6), (65, 7), (0, 7), (127, 7)];
        let module = vec![
            Block(INFO, vec![Record(vec![1, CONSTANTS.into()]), Fields(abbreviation.to_vec())]),
            Block(CONSTANTS, vec![Fields(record.to_vec()), Record(vec![1, 1 << 40])]),
        ];
        let mut out = Out::default();
        out.fixed(0xdec0_4342, 32);
        write(&mut out, &[Block(MODULE, module)], 2);
        let module = Module::parse(&out.bytes).unwrap();
        let at = (0..module.items.len()).find(|&i| !module.record(i).is_empty()).unwrap();
        assert_eq!((module.record(at), module.record(at + 1)), (&[22, 65, 0, 127][..], &[1, 1 << 40][..]));
        assert_eq!(module.with(&Edits::new()).unwrap(), out.bytes);

        let new = module.with(&Edits::from([(at, vec![vec![22, 1 << 33], vec![2]])])).unwrap();
        let new = Module::parse(&new).unwrap();
        let records: Vec<_> = (0..new.items.len()).map(|i| new.record(i)).filter(|r| !r.is_empty()).collect();
        assert_eq!(records, [&[22, 1 << 33][..], &[2], &[1, 1 << 40]]);
        // Cut short.
        assert!(Module::parse(&out.bytes[..out.bytes.len() - 4]).is_none());
    }

    // ---- Minimal Microsoft `dxil.dll` validator bridge for live retail verification tests ----

    #[repr(C)]
    struct Guid(u32, u16, u16, [u8; 8]);
    type ComObj = *mut *const usize;

    #[repr(C)]
    struct DxcBlob {
        vtable: *const DxcBlobVtable,
        data: *mut u8,
        len: usize,
    }

    #[repr(C)]
    struct DxcBlobVtable {
        qi: unsafe extern "system" fn(*mut DxcBlob, *const [u8; 16], *mut *mut c_void) -> i32,
        add_ref: unsafe extern "system" fn(*mut DxcBlob) -> u32,
        release: unsafe extern "system" fn(*mut DxcBlob) -> u32,
        ptr: unsafe extern "system" fn(*mut DxcBlob) -> *mut u8,
        len: unsafe extern "system" fn(*mut DxcBlob) -> usize,
    }

    unsafe extern "system" fn blob_qi(this: *mut DxcBlob, iid: *const [u8; 16], out: *mut *mut c_void) -> i32 {
        const IUNKNOWN: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 0, 0xc0, 0, 0, 0, 0, 0, 0, 0x46];
        const IDXC_BLOB: [u8; 16] = [0x08, 0xfb, 0xa5, 0x8b, 0x95, 0x51, 0xe2, 0x40, 0xac, 0x58, 0x0d, 0x98, 0x9c, 0x3a, 0x01, 0x02];
        unsafe {
            if *iid == IUNKNOWN || *iid == IDXC_BLOB {
                *out = this.cast();
                0
            } else {
                *out = std::ptr::null_mut();
                0x8000_4002_u32 as i32
            }
        }
    }
    unsafe extern "system" fn blob_ref(_: *mut DxcBlob) -> u32 {
        1
    }
    unsafe extern "system" fn blob_ptr(this: *mut DxcBlob) -> *mut u8 {
        unsafe { (*this).data }
    }
    unsafe extern "system" fn blob_len(this: *mut DxcBlob) -> usize {
        unsafe { (*this).len }
    }

    static BLOB_VT: DxcBlobVtable = DxcBlobVtable { qi: blob_qi, add_ref: blob_ref, release: blob_ref, ptr: blob_ptr, len: blob_len };

    struct DxilValidator(ComObj);

    impl DxilValidator {
        fn load() -> Option<Self> {
            use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
            let path = std::env::var_os("DARNER_DXIL").map(PathBuf::from).or_else(|| {
                let mut v: Vec<PathBuf> = std::fs::read_dir(r"C:\Program Files (x86)\Windows Kits\10\bin")
                    .ok()?
                    .filter_map(Result::ok)
                    .map(|e| e.path().join(r"x64\dxil.dll"))
                    .filter(|p| p.exists())
                    .collect();
                v.sort();
                v.pop()
            })?;
            let wide: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().chain([0]).collect();
            const CLSID: Guid = Guid(0x8ca3_e215, 0xf728, 0x4cf3, [0x8c, 0xdd, 0x88, 0xaf, 0x91, 0x75, 0x87, 0xa1]);
            const IID: Guid = Guid(0xa6e8_2bd2, 0x1fd7, 0x4826, [0x98, 0x11, 0x28, 0x57, 0xe7, 0x97, 0xf4, 0x9a]);
            unsafe {
                let dll = LoadLibraryW(wide.as_ptr());
                if dll.is_null() {
                    return None;
                }
                let proc = GetProcAddress(dll, c"DxcCreateInstance".as_ptr().cast())?;
                let create: unsafe extern "system" fn(*const Guid, *const Guid, *mut *mut c_void) -> i32 = std::mem::transmute(proc);
                let mut obj = std::ptr::null_mut();
                if create(&CLSID, &IID, &mut obj) < 0 || obj.is_null() {
                    return None;
                }
                Some(Self(obj.cast()))
            }
        }

        fn validate(&mut self, bytes: &[u8]) -> Result<(), String> {
            let mut copy = bytes.to_vec();
            let orig_digest: [u8; 16] = copy[4..20].try_into().unwrap();
            let mut blob = DxcBlob { vtable: &BLOB_VT, data: copy.as_mut_ptr(), len: copy.len() };
            unsafe {
                let slot = |o: ComObj, i: usize| -> usize { *(*o).add(i) };
                let validate: unsafe extern "system" fn(ComObj, *mut DxcBlob, u32, *mut ComObj) -> i32 = std::mem::transmute(slot(self.0, 3));
                let mut res: ComObj = std::ptr::null_mut();
                let hr = validate(self.0, &mut blob, 1, &mut res);
                if hr < 0 || res.is_null() {
                    return Err(format!("Validate hr={hr:#x}"));
                }
                let get_status: unsafe extern "system" fn(ComObj, *mut i32) -> i32 = std::mem::transmute(slot(res, 3));
                let mut status = 0;
                get_status(res, &mut status);
                let mut msg = String::new();
                if status < 0 {
                    let get_err: unsafe extern "system" fn(ComObj, *mut ComObj) -> i32 = std::mem::transmute(slot(res, 5));
                    let mut err: ComObj = std::ptr::null_mut();
                    if get_err(res, &mut err) >= 0 && !err.is_null() {
                        let ptr: unsafe extern "system" fn(ComObj) -> *const u8 = std::mem::transmute(slot(err, 3));
                        let len: unsafe extern "system" fn(ComObj) -> usize = std::mem::transmute(slot(err, 4));
                        msg = String::from_utf8_lossy(std::slice::from_raw_parts(ptr(err), len(err))).trim_end_matches('\0').trim().to_owned();
                        let rel: unsafe extern "system" fn(ComObj) -> u32 = std::mem::transmute(slot(err, 2));
                        rel(err);
                    }
                    if msg.is_empty() {
                        msg = format!("rejected status={status:#x}");
                    }
                }
                let rel: unsafe extern "system" fn(ComObj) -> u32 = std::mem::transmute(slot(res, 2));
                rel(res);
                if status < 0 {
                    return Err(msg);
                }
                if copy[4..20] != orig_digest {
                    return Err("DXBC digest mismatch vs dxil.dll signature".into());
                }
            }
            Ok(())
        }
    }

    impl Drop for DxilValidator {
        fn drop(&mut self) {
            unsafe {
                let rel: unsafe extern "system" fn(ComObj) -> u32 = std::mem::transmute(*(*self.0).add(2));
                rel(self.0);
            }
        }
    }

    fn retail_pack_path() -> Option<PathBuf> {
        if let Some(p) = std::env::var_os("HUSTLER_TEST_PACK").or_else(|| std::env::var_os("DARNER_TEST_PACK")) {
            let p = PathBuf::from(p);
            if p.exists() {
                return Some(p);
            }
        }
        // Default workspace sibling `darner-run/native/render.pack`.
        let candidate = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\..\..\darner-run\native\render.pack");
        candidate.exists().then_some(candidate)
    }

    /// Live RX 6950 XT + Microsoft `dxil.dll` validation of real retail `(MS, PS)` pairs AND real retail
    /// depth-only (`ps.is_none()`) Mesh PSOs from `darner-run\native\render.pack` & `render.pipelines`.
    #[test]
    fn retail_ms_ps_and_depth_only_validate_with_dxil_and_create_pso_on_gpu() {
        use std::collections::BTreeSet;
        use std::sync::Arc;
        use super::super::created;
        use super::super::desc::Stage;
        use super::super::pack::Pack;
        use super::super::pipelines::Pipelines;
        use super::super::testgpu::Gpu;

        let Some(pack_path) = retail_pack_path() else { return };
        let pipes_path = pack_path.with_extension("pipelines");
        if !pipes_path.exists() {
            return;
        }
        let pack = Arc::new(Pack::open(&pack_path).expect("open retail pack"));
        let list = created::pipelines(&pipes_path).expect("read retail pipelines");
        let mut validator = DxilValidator::load().expect("Windows SDK dxil.dll must be present");

        let mut seen_pairs: BTreeSet<(u64, u64)> = BTreeSet::new();
        let mut seen_depth: BTreeSet<u64> = BTreeSet::new();
        let mut pso_ms_ps = Vec::new();
        let mut pso_depth = Vec::new();

        let (mut dxil_pairs, mut dxil_depth, mut total_comps, mut total_slots) = (0usize, 0usize, 0u64, 0u64);

        for p in &list {
            if dxil_pairs >= 64 && dxil_depth >= 128 && pso_ms_ps.len() >= 16 && pso_depth.len() >= 16 {
                break;
            }
            let Some(mh) = p.mesh else { continue };
            let Some(m) = pack.find(mh, Stage::Mesh) else { continue };
            match p.pixel {
                Some(ph) => {
                    if dxil_pairs >= 64 && pso_ms_ps.len() >= 16 {
                        continue;
                    }
                    if !seen_pairs.insert((mh, ph)) {
                        continue;
                    }
                    let Some(px) = pack.find(ph, Stage::Pixel) else { continue };
                    if !may(&m.code, &px.code, Mode::Rdna2) {
                        continue;
                    }
                    let Some((tm, tp, comps, slots)) = trim_pair_inner(&m.code, &px.code, Mode::Rdna2) else {
                        continue;
                    };
                    total_comps += u64::from(comps);
                    total_slots += u64::from(slots);
                    let px_slice = tp.as_deref().unwrap_or(&px.code);
                    if let Some(why) = super::super::values::misfit(
                        &super::super::values::handed_on(&tm).unwrap(),
                        &super::super::values::taken(px_slice).unwrap(),
                        true,
                    ) {
                        panic!("trimmed pair {mh:016x}+{ph:016x} linkage misfit: {why}");
                    }
                    validator.validate(&tm).unwrap_or_else(|e| panic!("dxil.dll rejected trimmed MS {mh:016x} (pair {ph:016x}): {e}"));
                    if let Some(tp_bytes) = &tp {
                        validator.validate(tp_bytes).unwrap_or_else(|e| panic!("dxil.dll rejected trimmed PS {ph:016x} (pair {mh:016x}): {e}"));
                    }
                    dxil_pairs += 1;
                    if pso_ms_ps.len() < 16 {
                        pso_ms_ps.push(p.clone());
                    }
                }
                None => {
                    if !seen_depth.insert(mh) {
                        continue;
                    }
                    if !may_depth_only(&m.code, Mode::Rdna2) {
                        continue;
                    }
                    let Some((tm, comps, slots)) = trim_depth_inner(&m.code, Mode::Rdna2) else {
                        continue;
                    };
                    total_comps += u64::from(comps);
                    total_slots += u64::from(slots);
                    validator.validate(&tm).unwrap_or_else(|e| panic!("dxil.dll rejected depth-only MS {mh:016x}: {e}"));
                    dxil_depth += 1;
                    if pso_depth.len() < 16 {
                        pso_depth.push(p.clone());
                    }
                }
            }
        }
        assert!(dxil_pairs >= 64, "expected >= 64 trimmed retail MS-PS pairs, got {dxil_pairs}");
        assert!(dxil_depth >= 50, "expected >= 50 trimmed retail depth-only MS, got {dxil_depth}");

        // Live RX 6950 XT CreatePipelineState under HUSTLER_D3D_DEBUG=1!
        let Some(gpu) = Gpu::get() else { return };
        let pipelines = Pipelines::new(&gpu.device, pack, 2).expect("pipelines");
        for (kind, sample) in [("MS-PS", &pso_ms_ps), ("depth-only MS", &pso_depth)] {
            for p in sample {
                let made = pipelines.get(p, false);
                let state = made.wait(std::time::Duration::from_secs(30));
                assert!(state.is_some(), "live GPU CreatePipelineState failed for trimmed {kind}: {:?}", made.failed());
            }
        }
        let said = gpu.complaints();
        assert!(said.is_empty(), "D3D12 debug complaints: {}", said.join(" | "));
        println!(
            "MESHTRIM_LIVE | validated {dxil_pairs} MS-PS + {dxil_depth} depth-only MS (0 dxil errors) | live GPU PSOs: {} MS-PS + {} depth-only (0 failures, 0 D3D12 complaints) | sample saved: {total_slots} param slots ({total_comps} comps) | {}",
            pso_ms_ps.len(),
            pso_depth.len(),
            pipelines.kept()
        );
    }

    /// Exhaustive `dxil.dll` sweep across EVERY trimmed retail `(MS, PS)` pair and depth-only MS in the entire pack.
    #[test]
    #[ignore = "exhaustive all-pairs dxil.dll sweep"]
    fn exhaustive_all_retail_pairs_validate_with_dxil() {
        use std::collections::BTreeSet;
        use super::super::created;
        use super::super::desc::Stage;
        use super::super::pack::Pack;

        let pack_path = retail_pack_path().expect("retail pack");
        let pack = Pack::open(&pack_path).expect("open pack");
        let list = created::pipelines(&pack_path.with_extension("pipelines")).expect("pipelines");
        let mut validator = DxilValidator::load().expect("dxil.dll");
        let mut seen_pairs: BTreeSet<(u64, u64)> = BTreeSet::new();
        let mut seen_depth: BTreeSet<u64> = BTreeSet::new();
        let (mut pairs_may, mut pairs_ok, mut pairs_skip, mut depth_may, mut depth_ok, mut depth_skip) = (0, 0, 0, 0, 0, 0);
        let (mut pso_pairs, mut pso_depth, mut saved_comps, mut saved_slots) = (0usize, 0usize, 0u64, 0u64);
        let mut trimmed_pair_set: BTreeSet<(u64, u64)> = BTreeSet::new();
        let mut trimmed_depth_set: BTreeSet<u64> = BTreeSet::new();

        for p in &list {
            let Some(mh) = p.mesh else { continue };
            let Some(m) = pack.find(mh, Stage::Mesh) else { continue };
            match p.pixel {
                Some(ph) => {
                    if seen_pairs.insert((mh, ph)) {
                        if let Some(px) = pack.find(ph, Stage::Pixel) {
                            if may(&m.code, &px.code, Mode::Rdna2) {
                                pairs_may += 1;
                                match trim_pair_inner(&m.code, &px.code, Mode::Rdna2) {
                                    Some((tm, tp, comps, slots)) => {
                                        validator.validate(&tm).unwrap_or_else(|e| panic!("MS {mh:016x}+{ph:016x}: {e}"));
                                        if let Some(tp_bytes) = &tp {
                                            validator.validate(tp_bytes).unwrap_or_else(|e| panic!("PS {mh:016x}+{ph:016x}: {e}"));
                                        }
                                        pairs_ok += 1;
                                        saved_comps += u64::from(comps);
                                        saved_slots += u64::from(slots);
                                        trimmed_pair_set.insert((mh, ph));
                                    }
                                    None => pairs_skip += 1,
                                }
                            }
                        }
                    }
                    if trimmed_pair_set.contains(&(mh, ph)) {
                        pso_pairs += 1;
                    }
                }
                None => {
                    if seen_depth.insert(mh) && may_depth_only(&m.code, Mode::Rdna2) {
                        depth_may += 1;
                        match trim_depth_inner(&m.code, Mode::Rdna2) {
                            Some((tm, comps, slots)) => {
                                validator.validate(&tm).unwrap_or_else(|e| panic!("depth MS {mh:016x}: {e}"));
                                depth_ok += 1;
                                saved_comps += u64::from(comps);
                                saved_slots += u64::from(slots);
                                trimmed_depth_set.insert(mh);
                            }
                            None => depth_skip += 1,
                        }
                    }
                    if trimmed_depth_set.contains(&mh) {
                        pso_depth += 1;
                    }
                }
            }
        }
        println!(
            "MESHTRIM_EXHAUSTIVE | MS-PS: {pairs_ok}/{pairs_may} trimmed ({pairs_skip} safe-skip, {pso_pairs} PSOs) | depth-only MS: {depth_ok}/{depth_may} trimmed ({depth_skip} safe-skip, {pso_depth} PSOs) | 0 dxil.dll errors | unique saved: {saved_slots} param slots ({saved_comps} comps)"
        );
        assert!(pairs_ok > 3000 && depth_ok > 100);
    }
}
