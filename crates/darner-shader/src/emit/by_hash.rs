//! Rules for single programs, keyed by hash: what the general forms cannot give a program, and
//! what in its console code justifies the exception. The title is never updated, so a program's
//! code never changes and a rule here is for good. A rule belongs here when only that program
//! needs it; what many programs need is a rule of the translation itself.
//!
//! Three kinds of rule, each with the key available where it is consulted:
//!
//! - Replaced code ([`CODE`]): a stretch of the program's GFX10 code is swapped for other
//!   GFX10 code before the program is decoded (a program may have several such stretches),
//!   on a host of 32-lane waves or on every host as the rule says ([`replace_code`],
//!   consulted from [`crate::native::NativeProgram::patched_code`], which every translation
//!   path builds its IR from). What follows – IR, structurisation, lowering – then treats the
//!   program like any other. The key is the length and FNV-1a of the code, the only bytes
//!   that path holds.
//! - Lowering rules ([`Rules`], [`TABLE`]): what the lowering does differently for the
//!   program ([`rules`], entered in `emit` for every form tried). The key is the first 8
//!   bytes of the BLAKE3 hash of the container's `DXIL` part (the console code and its stage
//!   data): the 16 hex digits whose first 8 the `translate` tool prints as `~code` beside a
//!   container's `#hash`.
//!
//! - Rules by the program's own hash ([`Rule`], [`WHOLE`], [`IDLE_LDS_READS`], and the
//!   lowering lists [`ALIKE`], [`HALF_WAVE_LDS`], [`OWN_PART_LDS`], [`BATCHED_LANE_READS`], [`COUNTED_VIEWS`],
//!   [`CHOSEN_SAMPLERS`], [`OWN_BARRIERS`], [`ORDERED_VIEWS`], [`EXCHANGED_ADDS`],
//!   [`STRIPPED_GONE`]): a
//!   form chosen for the program in `emit`, or a lowering detail ([`rule`], [`idle_lds_reads`],
//!   [`lowering`], [`stripped_gone`]: the lists' analyses are general, the lists say for which
//!   programs they are on). The key is the hash a program is known by ([`hash`]): the first 16 hex digits of the BLAKE3 of
//!   its container, which the saved shaders, the logs and the crash reports name it with.
//!
//! Containers that differ only around the code share either of the first two keys, so such a
//! rule holds for each of them; a rule of the third kind is for the one container.

use crate::dxbc::{Container, FourCC};
use crate::ir::Reg;

/// A stretch of one program's code replaced by other code.
pub(crate) struct Code {
    /// The key: the length in bytes and the FNV-1a (64-bit) of the program's GFX10 code as
    /// stored, which is what is replaced. (Containers that differ only around the code share a
    /// rule.)
    pub len: usize,
    pub fnv: u64,
    /// The bytes replaced, `from..to`: `words`, then `s_nop` up to `to`; more words than fit
    /// there go after the program's end, with a branch to them and one back to `to`.
    pub from: usize,
    pub to: usize,
    pub words: &'static [u32],
    /// Whether the rule holds on every host, or only on one of 32-lane waves (code that has
    /// no form there; a host with the console's waves runs the title's code as it is).
    pub every_host: bool,
}

/// The table.
pub(crate) const CODE: &[Code] = include!("by_hash/code.rs");

/// The replacement of CS_DefragHeap_ComputeRelocations' scan (0xcc..0x5dc), for the two builds
/// of the program in [`CODE`]: see the comment of the first.
const DEFRAG_SCAN: &[u32] = include!("by_hash/defrag_scan.rs");

/// The opaque ray-traced reflections' resolve does not take a mean of few rays for certain;
/// see the file. Off with `DARNER_RT_REFLECTION_HISTORY=title`.
/// Ported from Tempo 0.6.2 / Macko/hustler-amd Beta 6 (GPL-3.0-or-later).
const FEW_RAYS: &[Code] = include!("by_hash/few_rays.rs");

/// What the reflections and the light around take for a pixel that came into view a few frames
/// ago. Off with `DARNER_RT_YOUNG_LIGHT=title`.
/// Ported from Tempo 0.6.2 / Macko/hustler-amd Beta 6 (GPL-3.0-or-later).
mod young_light;

#[cfg(test)]
thread_local! {
    /// Overrides `DARNER_RT_REFLECTION_HISTORY` on this thread (`true` = Tempo patch enabled).
    pub(crate) static TEST_RT_REFLECTION_HISTORY: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// Overrides `DARNER_RT_YOUNG_LIGHT` on this thread (`true` = Tempo patch enabled).
    pub(crate) static TEST_RT_YOUNG_LIGHT: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

fn titles_code(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim().eq_ignore_ascii_case("title"))
}

/// Whether Tempo's opaque reflection low-sample variance patch (`FEW_RAYS`, `71883e40620a567a`)
/// is active (default ON; `DARNER_RT_REFLECTION_HISTORY=title` keeps the title's own code).
pub fn rt_reflection_history_enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_RT_REFLECTION_HISTORY.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !titles_code(std::env::var("DARNER_RT_REFLECTION_HISTORY").ok().as_deref()))
}

/// Whether Tempo's newly-disoccluded spatial filter patches (`young_light`, `34fb51b8a0312e82`,
/// `71883e40620a567a`, `4031c6c05fa7ec48`) are active (default ON; `DARNER_RT_YOUNG_LIGHT=title`
/// keeps the title's own code).
pub fn rt_young_light_enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_RT_YOUNG_LIGHT.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !titles_code(std::env::var("DARNER_RT_YOUNG_LIGHT").ok().as_deref()))
}

fn steady_light_rules(len: usize, fnv: u64) -> impl Iterator<Item = &'static Code> {
    let few: &'static [Code] = if rt_reflection_history_enabled() { FEW_RAYS } else { &[] };
    let young: &'static [Code] = if rt_young_light_enabled() { young_light::entries() } else { &[] };
    few.iter().chain(young).filter(move |r| r.len == len && r.fnv == fnv)
}

const S_NOP: u32 = 0xBF80_0000;

/// `s_branch` at byte `at` of the code to byte `to`, both whole words.
/// Adapted from Macko/hustler-amd Beta 4 (Tempo 0.6.2, GPL-3.0-or-later).
fn s_branch(at: usize, to: usize) -> u32 {
    let words = (to as isize - at as isize) / 4 - 1;
    0xBF82_0000 | u32::from(words as i16 as u16)
}

/// A light-sample mega-loop split into two loops: once a pass finds no samples left for a lane,
/// the remaining passes only clear entries. Splitting the clearing tail into its own loop behind
/// the program's end stops the clearing's live values from overlapping the full shading loop,
/// preventing VGPR spills to scratch memory on AMD.
///
/// Ported from Macko/hustler-amd Beta 4/5 (`emit/by_hash/loop_in_two.rs`; originally RYUKI's
/// `make_split2.py`, GPL-3.0-or-later).
#[derive(Debug, Clone, Copy)]
pub(crate) struct TwoLoops {
    pub len: usize,
    pub fnv: u64,
    /// Byte offset of the far-jump `s_add_u32` literal that leads to the clearing.
    pub way: usize,
    /// Byte range of the clearing through the last-pass comparison.
    pub pass: (usize, usize),
    /// Byte range at the top of the loop that computes per-pass state before checking samples.
    pub top: (usize, usize),
    /// Byte offset after the last pass when that comparison holds.
    pub after: usize,
}

const TWO_LOOPS: &[TwoLoops] = &[TwoLoops {
    // CS 39f0e9aeb156a61c (light-sample shading mega-loop; Wave 28 live RX 6950 XT telemetry
    // proved 13.24 ms / 29.1% of the entire outdoor GPU frame with TWO_LOOPS disabled due to VGPR
    // scratch spilling — now default ON on AMD, opt-out via `DARNER_TWO_LOOPS=0`).
    len: 333_760,
    fnv: 0x8631_d364_a1b0_2e46,
    way: 0x1000,
    pass: (0x50ce8, 0x50d6c),
    top: (0xfec, 0xff4),
    after: 0x50d84,
}];

#[cfg(test)]
thread_local! {
    /// Overrides `DARNER_TWO_LOOPS` on this thread for unit tests.
    pub(crate) static TEST_TWO_LOOPS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

pub(crate) fn two_loops_requested(value: Option<&str>) -> bool {
    !value.is_some_and(|v| {
        matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
    })
}

/// `DARNER_TWO_LOOPS` (default ON on AMD RDNA 2 & RDNA 3; `0`/`off` opts out; part of
/// [`crate::SWITCHES`]): splits CS `39f0e9aeb156a61c`'s empty-sample clearing tail into a
/// separate loop to eliminate VGPR spills to VRAM scratch.
fn two_loops_enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_TWO_LOOPS.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| two_loops_requested(std::env::var("DARNER_TWO_LOOPS").ok().as_deref()))
}

pub(crate) fn two_loops_of(len: usize, fnv: u64) -> Option<&'static TwoLoops> {
    (super::host_amd() && two_loops_enabled())
        .then(|| TWO_LOOPS.iter().find(|l| l.len == len && l.fnv == fnv))
        .flatten()
}

impl TwoLoops {
    pub(crate) fn split(&self, code: &mut Vec<u8>) {
        let own = code.len();
        code.extend_from_within(self.pass.0..self.pass.1);
        // s_cbranch_scc1
        let left = 0xBF85_0000 | s_branch(code.len(), self.after) & 0xFFFF;
        code.extend(left.to_le_bytes());
        code.extend_from_within(self.top.0..self.top.1);
        code.extend(s_branch(code.len(), own).to_le_bytes());
        let far = (own + 4 - self.way) as u32;
        code[self.way..self.way + 4].copy_from_slice(&far.to_le_bytes());
    }
}

/// The rules of [`CODE`] and Tempo [`steady_light_rules`] for a program's GFX10 code as stored,
/// on this host, in table order: a program may have several, each a stretch of its own.
fn code_rules(code: &[u8]) -> impl Iterator<Item = &'static Code> {
    code_rules_for(code.len(), code_key(code))
}

fn code_rules_for(len: usize, fnv: u64) -> impl Iterator<Item = &'static Code> {
    CODE.iter()
        .filter(|r| r.every_host || super::host_uses_wave32())
        .filter(move |r| r.len == len && r.fnv == fnv)
        .chain(steady_light_rules(len, fnv))
}

fn apply_code_rules(code: &mut Vec<u8>, rules: impl IntoIterator<Item = &'static Code>) {
    for rule in rules {
        let aside = [s_branch(rule.from, code.len())];
        let fits = 4 * rule.words.len() <= rule.to - rule.from;
        let words = if fits { rule.words } else { &aside };
        let words = words.iter().copied().chain(std::iter::repeat(S_NOP));
        for (at, word) in (rule.from..rule.to).step_by(4).zip(words) {
            code[at..at + 4].copy_from_slice(&word.to_le_bytes());
        }
        if !fits {
            code.extend(rule.words.iter().flat_map(|w| w.to_le_bytes()));
            code.extend(s_branch(code.len(), rule.to).to_le_bytes());
        }
    }
}

/// `code` (a program's GFX10 code as stored) with what [`CODE`], Tempo [`steady_light_rules`],
/// and AMD [`TWO_LOOPS`] replace in that program on this host.
pub(crate) fn replace_code(code: &mut Vec<u8>) {
    let two = two_loops_of(code.len(), code_key(code));
    let rules: Vec<&Code> = code_rules(code).collect();
    apply_code_rules(code, rules);
    if let Some(two) = two {
        two.split(code);
    }
}

/// The FNV-1a (64-bit) of a program's code as stored: with the code's length, the key of a
/// [`Code`] rule.
pub fn code_key(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// Shared memory required by replacement code on every host, keyed by the same
/// (length, FNV-1a) as CODE. The last field is the allocation in bytes.
const LDS_BYTES: &[(usize, u64, u32)] = include!("by_hash/lds_bytes.rs");

fn lds_rule(len: usize, fnv: u64) -> Option<u32> {
    LDS_BYTES.iter().find(|e| e.0 == len && e.1 == fnv).map(|e| e.2)
}

/// Only hash candidates. This runs once per lowering attempt, on the original code.
pub(super) fn lds_bytes(code: &[u8], cs: &crate::native::ComputeIo) -> u32 {
    if !LDS_BYTES.iter().any(|e| e.0 == code.len()) {
        return cs.lds_bytes();
    }
    lds_rule(code.len(), code_key(code)).unwrap_or_else(|| cs.lds_bytes())
}

/// What is overridden for one program. The default overrides nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Rules {
    /// `ds_swizzle_b32` gives 0 for a source lane outside EXEC, as the ISA has it (the
    /// instruction reads `thread_valid[j] ? data[j] : 0`), where every lane of the wave walks
    /// the code and EXEC is each lane's guard. Without the rule a swizzle reads whatever the
    /// source lane's register holds.
    pub swizzle_exec: bool,
    /// Registers whose values coming into a join over one of its edges the console never
    /// reads ([`Unread`]): the lowering takes those edges for dead (`Lower::live_edges`), so a
    /// value without a host form there stops nothing. The entry's comment says why no lane
    /// that comes that way reads them.
    pub unread: &'static [Unread],
}

/// Registers no lane carries to a read over one edge into a join: the join's and the
/// predecessor's block, each by the offset of its first instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Unread {
    pub join: usize,
    pub from: usize,
    pub regs: &'static [Reg],
}

/// (code hash, the saved container and the program's name, what is overridden).
const TABLE: &[(u64, &str, Rules)] = include!("by_hash/rules.rs");

/// The key of the program in `c`: see the module notes. None without a `DXIL` part.
fn key(c: &Container) -> Option<u64> {
    let code = c.part(FourCC::DXIL)?.data;
    let hash = blake3::hash(code);
    let mut first = [0u8; 8];
    first.copy_from_slice(&hash.as_bytes()[..8]);
    Some(u64::from_be_bytes(first))
}

/// The rules of the program in `c`.
pub(super) fn rules(c: &Container) -> Rules {
    let Some(key) = key(c) else {
        return Rules::default();
    };
    let Some(row) = TABLE.iter().find(|row| row.0 == key) else {
        return Rules::default();
    };
    row.2
}

thread_local! {
    /// The rules of the program being emitted on this thread ([`enter`]).
    static CURRENT: std::cell::Cell<Rules> =
        const { std::cell::Cell::new(Rules { swizzle_exec: false, unread: &[] }) };
}

/// Restores the rules that held before [`enter`] when dropped.
pub(super) struct Entered(Rules);

impl Drop for Entered {
    fn drop(&mut self) {
        CURRENT.set(self.0);
    }
}

/// Makes `rules` the current ones on this thread until the result is dropped: the lowering
/// reads them ([`current`]) for every form of the program it tries.
pub(super) fn enter(rules: Rules) -> Entered {
    Entered(CURRENT.replace(rules))
}

/// The rules of the program being emitted on this thread; none outside [`enter`].
pub(super) fn current() -> Rules {
    CURRENT.get()
}

thread_local! {
    /// The hash of the program being emitted on this thread ([`enter_hash`]).
    static HASH: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Restores the hash that held before [`enter_hash`] when dropped.
pub(super) struct EnteredHash(u64);

impl Drop for EnteredHash {
    fn drop(&mut self) {
        HASH.set(self.0);
    }
}

/// Makes `hash` ([`hash`]) the current program's on this thread until the result is dropped.
pub(super) fn enter_hash(hash: u64) -> EnteredHash {
    EnteredHash(HASH.replace(hash))
}

/// The hash of the program being emitted on this thread; 0 outside [`enter_hash`].
pub(super) fn current_hash() -> u64 {
    HASH.get()
}

/// What is done differently for a program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Rule {
    /// A console wave64 compute program whose thread group is one console wave, on a host of
    /// 32-lane waves: the program as it is, with the per-lane branches around its cross-lane
    /// code taken by the whole console wave (`widen` in the parent module) and the two host
    /// waves exchanging through group memory – before the forms that leave skips out and
    /// before any approximate form. For a program whose wave is its unit of work (a tile, a probe):
    /// each half-wave on its own would compute half-tile results.
    WaveWide,
    /// A console wave64 compute program on a host of 32-lane waves: before any other form
    /// for such a host, the program as the console runs it with every thread carrying two
    /// console lanes (`lane_pairs` in the parent module). A host wave then is a whole console
    /// wave and gives the wave-wide values itself: no group barrier, no group memory but the
    /// dword the host waves count themselves with. The entry's comment names the wave-wide
    /// values and why each half-wave's own would be wrong.
    LanePairs,
    /// A console wave64 compute program whose thread group is one console wave, on a host of
    /// 32-lane waves: before any approximate form, the program as the console runs it. The
    /// per-lane branches around its wave-wide values are taken by the whole console wave
    /// (`widen` in the parent module, on the program with every skip left in), and the two
    /// host waves exchange those values through group memory. The entry's comment names the
    /// wave-wide values and why each half-wave's own would be wrong.
    ///
    /// Unlike [`Rule::WaveWide`] it is tried after the exact forms, with the resources
    /// (waterfall proofs) tracked on the per-lane form of the program and with the lowering's
    /// rules for console branches (`lower::with_console_branches`: lane loops kept whole in
    /// their regions, values made of scalars read without an exchange).
    ConsoleBranches,
    /// A console wave64 compute program whose thread group is one console wave, on a host of
    /// 32-lane waves: the program as it is, with the per-lane branches around its cross-lane
    /// code taken by the whole console wave (`widen` in the parent module) and the two host
    /// waves exchanging through group memory – before the forms that leave skips out and
    /// before any approximate form – and its first-lane reads of values made of scalars alone
    /// given as what each thread's scalars make (`lower::with_made`, `made`), with no
    /// exchange. For a program whose wave is its unit of work: each half-wave on its own would
    /// compute half-wave results.
    ///
    /// Not `emit`'s own wave-wide form, which starts from the program with its skips left
    /// out: there a wave with no lane in EXEC walks into loops the console never enters with
    /// EXEC empty, and a loop left by a VCC test (`s_cbranch_vccz` back while no lane's compare
    /// holds) never ends, since no lane's compare can hold. It runs to the iteration limit
    /// with every group barrier inside it, which is what stood on the card in four runs
    /// (`ptfx_CS_lightAtlas_Sprite`, 0x3898..0x612c, entered with the skip at 0x377c gone).
    WaveWideMade,
    /// A console wave64 compute program on a host of 32-lane waves whose only wave-wide values
    /// are the allocation idiom's (`lower::wave_local` proves it, or the rule does nothing):
    /// before any other form, each host wave as a wave of its own (`lower::with_local_waves`).
    /// Each host wave counts its own lanes and reserves its own slots with its own atomic add:
    /// no group barrier and no group memory but the dword the host waves count themselves with.
    /// For a program whose first form translates, with the two host waves exchanging lane masks
    /// and the reservation's base through group memory, and loses one host wave's slots on a
    /// host: the entry's comment says what was seen.
    LocalWaves,
}

const WHOLE: &[(u64, Rule)] = include!("by_hash/whole.rs");

/// Programs whose LDS reads stay inside the group's memory in the lanes outside EXEC
/// (`lower::with_idle_lds_reads`). Each of them runs on a host of 32-lane waves in a form that
/// leaves skips or early-outs out, so that every lane walks to the group barriers its LDS
/// accesses need; the lanes the console keeps out of a region then stand at its `ds_read`s
/// with whatever their address registers last held (the places of each program with its
/// entries).
// The same holds for every program that reads LDS under a guard; the rule is by hash only so
// that the other programs' translations stay as they are.
const IDLE_LDS_READS: &[u64] = include!("by_hash/idle_lds_reads.rs");

/// Whether the program in `c` is one of [`IDLE_LDS_READS`].
pub(super) fn idle_lds_reads(c: &Container) -> bool {
    idle_lds_reads_of(hash(c))
}

pub(crate) fn idle_lds_reads_of(h: u64) -> bool {
    IDLE_LDS_READS.contains(&h)
}

/// Programs that are one console wave per group and keep wave-uniform data in VGPRs: the
/// lowering asks [`super::alike`] what every lane of the console wave holds alike and which
/// blocks the wave reaches together, instead of the plainer `lower::lane_uniform` and
/// `lower::all_lane_blocks`. A first-lane read of a value alike in every lane is then the
/// lane's own value (no exchange), and a branch on such values is one the wave takes
/// together (the two host waves can meet behind it).
const ALIKE: &[u64] = include!("by_hash/alike.rs");

/// Programs whose LDS is read and written in one lane-branch region that only lanes of one
/// half of the console wave enter (`lower::lds_meetings` with the lane's number): one host wave
/// holds all of them, and the halves meet before and after the region.
const HALF_WAVE_LDS: &[u64] = include!("by_hash/half_wave_lds.rs");

/// Programs whose every LDS write (stores and atomics) goes to a part of LDS that is the
/// thread's own: no other thread writes there. Of a console wave run as two host waves, neither
/// half's writes then need an order with the other half's, only with its reads: the meetings
/// before a write that no read came before are left out (`lower::lds_left_out`), and the next
/// one before a read stays. What bounds each program's addresses: with the entries.
const OWN_PART_LDS: &[u64] = include!("by_hash/own_part_lds.rs");

/// Programs whose lane reads (`v_readlane_b32` at a lane of the other host wave, in a block
/// every lane runs) that stand together in one block share their two group barriers, one LDS
/// dword each (`Lower::lane_reads`).
const BATCHED_LANE_READS: &[u64] = include!("by_hash/batched_lane_reads.rs");

/// Programs that load a 4-dword buffer view from their table only to read its record count
/// (dword 2) as a number, and use the view for nothing else (`Lower::descriptor_data`): the
/// count is the host view's size over the stride of the program's used-resource entry, as for
/// a view an instruction uses.
const COUNTED_VIEWS: &[u64] = include!("by_hash/counted_views.rs");

/// Programs whose immediate sampler is one of two constants by the branch the wave took
/// (`Lower::chosen_samplers`): each constant gets a static sampler of its own, the sample is made
/// with each at the same place and coordinates, and each channel is taken from the sample of the
/// edge the wave came into the join by. The host has no sampler handle that control flow picks
/// (neither a phi nor a select of handles), so the program does not translate otherwise. What
/// the console code does, and the places of each program: with the entries.
const CHOSEN_SAMPLERS: &[u64] = include!("by_hash/chosen_samplers.rs");

/// Programs of several console waves per group, on a host of 32-lane waves, whose LDS needs no
/// barrier beyond the console's own when each host wave runs as a wave of its own (local waves,
/// `lower::with_local_waves`): between two of the console's `s_barrier`s, every LDS dword that
/// one lane writes and another lane reads is touched only by atomics, or by one lane alone. The
/// two host waves of a console wave then keep every order the program relies on without the
/// group barriers a console wave split in two otherwise gets before its LDS accesses
/// (`lower::lds_meetings`), and the wave-wide values are the allocation idiom's, whose
/// reservation may be an atomic add on a counter in LDS (`lower::wave_local`), shared by the
/// whole group as a buffer counter is by every group. These programs' local waves reserve no
/// exchange dwords. (The host waves' own count, `wave_base`, keeps its barrier in the prologue.)
///
/// The number is the LDS the program's own arrays take, in dwords (the console allocates in
/// 512-byte steps): the dword the host waves count themselves with (`wave_base`) goes after it,
/// inside the 32 KiB a host group may have. Every form of the program gets its LDS cut to that
/// number, so the program must not reach past it: say in the entry what bounds its addresses.
const OWN_BARRIERS: &[(u64, u32)] = include!("by_hash/own_barriers.rs");

/// Pixel programs whose unordered views are all rasterizer ordered on the console (its
/// primitive-ordered section, which waits for the earlier overlapping waves before it reads
/// and writes them): every UAV handle of the program is declared rasterizer ordered
/// (`Shader::heap_handle`). What in the console code shows which views the section orders:
/// with the entries.
const ORDERED_VIEWS: &[u64] = include!("by_hash/ordered_views.rs");

/// Compute programs whose LDS atomic adds (`ds_add_u32`, `ds_add_rtn_u32`) are emitted as a
/// compare-exchange loop on the dword (`lower::Lower::lds_exchanged_add`) instead of an
/// `atomicrmw add`: the same value stored, the same old value returned, for a host driver that
/// refuses the pipeline of the program with the atomic add. What the program adds and what
/// the driver refuses: with the entries.
const EXCHANGED_ADDS: &[u64] = include!("by_hash/exchanged_adds.rs");

/// Programs whose scalar buffer reads (`s_buffer_load_dword*`) of a table's SRV at an offset
/// the code computes must stop at the title's view (`Lower::smem`): each such entry is taken
/// as a slot alone (`HostShader::slot_views`), so the host binds a raw view with the title's
/// bounds and D3D12 gives zero past it, as the console's range check does. Elsewhere the
/// entry may be served from the whole-heap view (`BYTES_IN_HEAP`), which keeps the view's
/// start but not its end. What the program reads past its view: with the entries.
const BOUNDED_SCALAR_READS: &[u64] = include!("by_hash/bounded_scalar_reads.rs");

/// Programs whose samples of the console's 2D array dimension read a cube array: the code works
/// out a face (`v_cubeid`) and adds 8 times the slice, and the title binds a cube array view
/// (`lower`, `array_kind`). By program and byte offset of the sample. What each reads: with
/// the entries.
const CUBE_ARRAYS: &[(u64, usize)] = include!("by_hash/cube_arrays.rs");

/// Programs whose immediate point samplers round to the nearest texel as the console's do
/// (`lower`, `point_rounds`). Why: with the entries.
const ROUNDED_POINT_SAMPLES: &[u64] = include!("by_hash/rounded_point_samples.rs");

/// The local shadows' atlas in the layer's layout, `value << 2 | class` for the title's
/// `class << 6 | value`: seven of the nine programs that write or read it (`lower`, `atlas`).
/// The other two (`e6ac855a4cddb16d`, `eb9a057a81d18c42`) are in [`CODE`].
/// Ported from Macko/hustler-amd Beta 4 (GPL-3.0-or-later).
const SHADOW_ATLAS_LAYOUT: &[u64] = &[
    0x002e_93a6_cc2a_a355,
    0x07c9_3bfb_77fe_cebb,
    0x0e64_f14f_ae06_0d04,
    0x96cc_b14e_f981_fd85,
    0xb1eb_5db3_61c1_0621,
    0xc078_2359_1d4c_66c0,
    0xdbdb_f362_9872_7135,
];

/// Submerged water light volume (`CS_TransmissionVolumetricsSubmerged`): writes every volume
/// column overlapping the group's 8 x 8 pixel footprint so non-console resolutions never leave
/// stale unwritten columns (`lower`, `columns`).
/// Ported from Macko/hustler-amd Beta 4 (GPL-3.0-or-later).
const WATER_COLUMNS: u64 = 0x926c_46ba_b3b8_6bd6;

/// Lighting, reflection, GI, and water temporal resolves / denoisers whose arithmetic must stay
/// exact (`emit::fast_fp` disabled): what gathers light from frame to frame keeps for good any
/// NaN or RTZ rounding bias. Ported from Macko/hustler-amd Beta 5/6 (GPL-3.0-or-later).
const FINITE_PRODUCTS: &[u64] = include!("by_hash/finite_products.rs");

/// Water reflection temporal resolve (`9a33a94e28209a2f`). Adapted from TibixDev,
/// `iceboerg00/larp-amd` #720 (`d13781ef`): its two five-tap fallback searches omit the
/// depth-guided taps' ray-ID bit-29 check, letting missed rays sample unwritten aliased memory.
/// These are exact console code byte offsets in this program.
const WATER_RESOLVE: u64 = 0x9a33_a94e_2820_9a2f;
const WATER_FALLBACK_LOADS: &[usize] = &[
    0x12244, 0x12294, 0x122d0, 0x12314, 0x1236c,
    0x1246c, 0x124bc, 0x124f8, 0x1253c, 0x12594,
];
/// `(root table slot, dword in the table)`, as returned by `Lower::table_place`.
const WATER_RADIANCE: (u8, u32) = (1, 13 * 8);
const WATER_RAY_ID: (u8, u32) = (1, 6 * 8);
/// The center and all 85 guided neighbors mask bit 29 before accepting radiance
/// (first `v_and_b32` at `0x5f8`); the no-ray sentinel sets it too.
pub(super) const WATER_REJECT_BIT: u32 = 1 << 29;

pub(super) fn water_ray_load(hash: u64, place: Option<(u8, u32)>) -> bool {
    hash == WATER_RESOLVE && place == Some(WATER_RAY_ID)
}

pub(super) fn water_fallback_load(hash: u64, offset: usize) -> bool {
    hash == WATER_RESOLVE && WATER_FALLBACK_LOADS.contains(&offset)
}

/// Reuse the ray ID only if the same table already supplies its texture SRV.
pub(super) fn water_ray_view(
    radiance: Option<(u8, u32)>,
    user_data: u8,
    used: &[crate::UsedResource],
) -> Option<(u8, u32)> {
    (radiance == Some(WATER_RADIANCE)
        && used.iter().any(|u| {
            u.root == crate::RootType::Table
                && u.kind == crate::ResourceType::Srv
                && u.user_data == user_data
                && (u.slot, u.table_offset_dwords) == WATER_RAY_ID
                && u.dwords == 8
        }))
    .then_some(WATER_RAY_ID)
}

fn feed_water_fallback(f: &mut Feed, hash: u64) -> bool {
    if hash != WATER_RESOLVE {
        return false;
    }
    f.u64(19);
    f.u32(WATER_REJECT_BIT);
    for (slot, dword) in [WATER_RADIANCE, WATER_RAY_ID] {
        f.u8(slot);
        f.u32(dword);
    }
    f.list(WATER_FALLBACK_LOADS, |f, &offset| f.usize(offset));
    true
}

/// Shadow-tile normal-cones classifier (`2620618869072a85`, adapted from Fidelity PR #10):
/// tiles with >15 shadowed lights overflow the 16 packed f16 energy slots (`v23..v30`), so the
/// title's `16 > v38` test at `0x255c` skipped lights 16+ and left flickering dark 16x16 boxes
/// on dense night city streets. Keep lights 16+ active at `0x255c` and substitute safe coarsest
/// rate / non-cull outcomes at the 6 energy-derived comparisons (`0x2714..0x2764`).
const SHADOW_TILE_OVERFLOW: u64 = 0x2620_6188_6907_2a85;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Uncounted {
    /// Byte offset of `v_cmp_gt_i32 s[2:3], 16, v38` (`true` while `v38 < 16`).
    pub count: usize,
    /// `(byte offset, forced result when v38 >= 16)` for energy-dependent comparisons.
    pub past: &'static [(usize, bool)],
}

const SHADOW_TILE_UNCOUNTED: Uncounted = Uncounted {
    count: 0x255c,
    past: &[
        (0x2714, true),
        (0x2720, true),
        (0x2734, true),
        (0x2754, false),
        (0x275c, false),
        (0x2764, false),
    ],
};

pub(super) fn uncounted(hash: u64) -> Option<Uncounted> {
    (hash == SHADOW_TILE_OVERFLOW).then_some(SHADOW_TILE_UNCOUNTED)
}

fn feed_uncounted(f: &mut Feed, hash: u64) -> bool {
    let Some(u) = uncounted(hash) else {
        return false;
    };
    f.u64(20);
    f.usize(u.count);
    f.list(u.past, |f, &(offset, value)| {
        f.usize(offset);
        f.bool(value);
    });
    true
}

/// The lowering details switched on for one program. The default switches nothing on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Lowering {
    /// [`ALIKE`].
    pub alike: bool,
    /// [`HALF_WAVE_LDS`].
    pub halves: bool,
    /// [`OWN_PART_LDS`].
    pub own_part: bool,
    /// [`BATCHED_LANE_READS`].
    pub batch: bool,
    /// [`COUNTED_VIEWS`].
    pub counted: bool,
    /// [`CHOSEN_SAMPLERS`].
    pub chosen_samplers: bool,
    /// [`OWN_BARRIERS`]: the dwords of LDS the program's own arrays take.
    pub own_barriers: Option<u32>,
    /// [`ORDERED_VIEWS`].
    pub ordered_views: bool,
    /// [`EXCHANGED_ADDS`].
    pub exchanged_adds: bool,
    /// [`BOUNDED_SCALAR_READS`].
    pub bounded_scalar_reads: bool,
    /// [`CUBE_ARRAYS`]: the byte offset of the sample.
    pub cube_array_sample: Option<usize>,
    /// [`ROUNDED_POINT_SAMPLES`].
    pub rounded_points: bool,
    /// [`SHADOW_ATLAS_LAYOUT`].
    pub shadow_atlas: bool,
    /// [`WATER_COLUMNS`].
    pub water_columns: bool,
    /// [`FINITE_PRODUCTS`]: disables `fast_fp()` lowering shortcuts and non-strict `FMad`.
    pub finite_products: bool,
    /// Table view containing a scalar unsigned UAV: user-data index and table dword.
    pub uint_buffer: Option<(u8, u32)>,
}

/// The lowering details of the program in `c`.
pub(super) fn lowering(c: &Container) -> Lowering {
    lowering_of(hash(c))
}

fn lowering_of(h: u64) -> Lowering {
    Lowering {
        alike: ALIKE.contains(&h),
        halves: HALF_WAVE_LDS.contains(&h),
        own_part: OWN_PART_LDS.contains(&h),
        batch: BATCHED_LANE_READS.contains(&h),
        counted: COUNTED_VIEWS.contains(&h),
        chosen_samplers: CHOSEN_SAMPLERS.contains(&h),
        own_barriers: OWN_BARRIERS.iter().find(|e| e.0 == h).map(|e| e.1),
        ordered_views: ORDERED_VIEWS.contains(&h),
        exchanged_adds: EXCHANGED_ADDS.contains(&h),
        bounded_scalar_reads: BOUNDED_SCALAR_READS.contains(&h),
        cube_array_sample: CUBE_ARRAYS.iter().find(|e| e.0 == h).map(|e| e.1),
        rounded_points: ROUNDED_POINT_SAMPLES.contains(&h),
        shadow_atlas: SHADOW_ATLAS_LAYOUT.contains(&h),
        water_columns: h == WATER_COLUMNS,
        finite_products: FINITE_PRODUCTS.contains(&h),
        // The shadow and raster classifiers access packed tile flags through R32_UINT.
        uint_buffer: matches!(h, 0x9991e29feaa26e3e | 0x67353810417f6c19 | 0x4e9b58cc637d9272)
            .then_some((4, 480)),
    }
}

thread_local! {
    /// The lowering details of the program being emitted on this thread ([`enter_lowering`]).
    static LOWERING: std::cell::Cell<Lowering> =
        const { std::cell::Cell::new(Lowering {
            alike: false,
            halves: false,
            own_part: false,
            batch: false,
            counted: false,
            chosen_samplers: false,
            own_barriers: None,
            ordered_views: false,
            exchanged_adds: false,
            bounded_scalar_reads: false,
            cube_array_sample: None,
            rounded_points: false,
            shadow_atlas: false,
            water_columns: false,
            finite_products: false,
            uint_buffer: None,
        }) };
}

/// Restores the details that held before [`enter_lowering`] when dropped.
pub(super) struct EnteredLowering(Lowering);

impl Drop for EnteredLowering {
    fn drop(&mut self) {
        LOWERING.set(self.0);
    }
}

/// Makes `l` the current details on this thread until the result is dropped: the lowering
/// reads them ([`current_lowering`]) for every form of the program it tries.
pub(super) fn enter_lowering(l: Lowering) -> EnteredLowering {
    EnteredLowering(LOWERING.replace(l))
}

/// The lowering details of the program being emitted on this thread; none outside
/// [`enter_lowering`].
pub(super) fn current_lowering() -> Lowering {
    LOWERING.get()
}

/// Programs whose stripped forms (`ir::without_early_outs`, `ir::without_skips`, alone or under
/// the wave-wide branches) keep each `s_cbranch_execz` they leave out as a mark, and keep a wave
/// that has no lane left there from what the console does not run behind it (`ir::gone_on`,
/// `lower::Lower::gone`): at an early-out it ends; behind a skip it loads and stores nothing and
/// leaves every loop at its next test. What in the console code asks for it: with the entries.
///
/// Keyed by hash so that no other program reaches the code: CS_ClusterLightsWorldSpace
/// (d3e5b737ea7cc150), whose APPROXIMATE local-waves form also leaves early-outs out, chose
/// another form with it and stays as it was.
pub(super) const STRIPPED_GONE: &[u64] = include!("by_hash/stripped_gone.rs");

/// Whether the program in `c` is one of [`STRIPPED_GONE`].
pub(super) fn stripped_gone(c: &Container) -> bool {
    stripped_gone_of(hash(c))
}

fn stripped_gone_of(h: u64) -> bool {
    STRIPPED_GONE.contains(&h)
}

/// Programs never paired for their counters ([`super::counts_in_order`]): the six tiled shadow
/// programs with code that moves values between lanes, for which lane pairs draw dark blocks on
/// 32-lane hosts, why is open (the note in `by_hash/stripped_gone.rs`).
const UNPAIRED: [u64; 6] = [
    0xf133e35efed2a48a,
    0x20b78ee12ecdb57d,
    0xce79e9eba7ae0348,
    0xfa0bd10a35bfef3c,
    0x922e1d0ee1e19a85,
    0xbe6ce5d849d51127,
];

/// Whether the program in `c` is one of [`UNPAIRED`].
pub(super) fn unpaired(c: &Container) -> bool {
    UNPAIRED.contains(&hash(c))
}

/// Whether program `h` reads its tables' constants only through the tables' lists, never through
/// root constant buffers ([`super::HostShader::rooted`]): the sun's two 16x16 tile programs, whose
/// tiles went dark with their constants bound so in Vodka on NVIDIA (PandaChanMan's report there).
pub(super) fn reads_lists(h: u64) -> bool {
    matches!(h, 0x2f03a2df10503cef | 0x9991e29feaa26e3e)
}

/// The hash `c` is known by, as a number (its 16 hex digits).
pub(super) fn hash(c: &Container) -> u64 {
    let h = blake3::hash(c.raw);
    u64::from_be_bytes(h.as_bytes()[..8].try_into().expect("8 bytes"))
}

/// The rule for the program in `c`, if it has one.
pub(super) fn rule(c: &Container) -> Option<Rule> {
    rule_of(hash(c))
}

fn rule_of(h: u64) -> Option<Rule> {
    WHOLE.iter().find(|e| e.0 == h).map(|e| e.1)
}

/// [`rules_for`] of a program no table names.
pub const NO_RULES: [u8; 32] = [0; 32];

/// What marks a program as one a subsystem has a part in: the subsystem's name. (Its source, until
/// 2026-12-23: an edit made every such program's translation again, changed or not.)
fn scoped_digest(cell: &'static std::sync::OnceLock<[u8; 32]>, name: &'static str) -> &'static [u8; 32] {
    cell.get_or_init(|| *blake3::hash(name.as_bytes()).as_bytes())
}

fn scoped_rayquery_digest() -> &'static [u8; 32] {
    static DIGEST: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    scoped_digest(&DIGEST, "rayquery")
}

fn scoped_alike_digest() -> &'static [u8; 32] {
    static DIGEST: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    scoped_digest(&DIGEST, "alike")
}

fn scoped_own_bits_digest() -> &'static [u8; 32] {
    static DIGEST: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    scoped_digest(&DIGEST, "own bits")
}

fn scoped_sites_plan_digest() -> &'static [u8; 32] {
    static DIGEST: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    scoped_digest(&DIGEST, "sites plan")
}

fn scoped_pairs_digest() -> &'static [u8; 32] {
    static DIGEST: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    scoped_digest(&DIGEST, "pairs")
}

fn scoped_intersect_digest() -> &'static [u8; 32] {
    static DIGEST: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    scoped_digest(&DIGEST, "intersect")
}

fn scoped_perm_digest() -> &'static [u8; 32] {
    static DIGEST: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    scoped_digest(&DIGEST, "perm")
}

fn scoped_counted_digest() -> &'static [u8; 32] {
    static DIGEST: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    scoped_digest(&DIGEST, "counted")
}

pub(super) fn tag13_gate(program: &crate::native::NativeProgram, host_wave32: bool) -> bool {
    host_wave32
        && program.wave64
        && matches!(
            program.io,
            crate::native::StageIo::Cs(cs) if cs.threads.iter().product::<u32>() > 32
        )
}

/// The rules by hash and optional subsystem sources that apply to `container`,
/// as one digest (tags 1–7 for rules/tables, and tags 11–17 for scoped
/// subsystems: `rayquery.rs` + `sites/plan.rs` for `sites`, `alike.rs` for
/// `ALIKE`, `own_bits.rs` for wave64 CS > 32 threads on wave32 hosts,
/// `bitcode/pairs.rs` for `Rule::LanePairs` on wave64 CS targeting wave32 and for a group of
/// one console wave with several counters in group memory,
/// `intersect.rs` for BVH ops, `lower/perm.rs` for `v_perm_b32`/`v_movrel*`,
/// and `counted.rs` for backward branches); [`NO_RULES`] when none applies.
pub fn rules_for(container: &[u8]) -> [u8; 32] {
    let Ok(c) = Container::parse(container) else {
        return NO_RULES;
    };
    let h = hash(&c);
    let program = super::translated_program(&c).ok();
    let r = rules(&c);
    rules_digest(
        h,
        program.as_ref(),
        r,
        super::host_uses_wave32(),
        #[cfg(test)]
        None,
    )
}

fn rules_digest(
    h: u64,
    program: Option<&crate::native::NativeProgram>,
    r: Rules,
    host_wave32: bool,
    #[cfg(test)] tags: Option<&mut Vec<u64>>,
) -> [u8; 32] {
    rules_digest_with_scoped(
        h,
        program,
        r,
        host_wave32,
        scoped_rayquery_digest(),
        scoped_sites_plan_digest(),
        scoped_alike_digest(),
        scoped_own_bits_digest(),
        scoped_pairs_digest(),
        scoped_intersect_digest(),
        scoped_perm_digest(),
        scoped_counted_digest(),
        #[cfg(test)]
        tags,
    )
}

#[allow(clippy::too_many_arguments)]
fn rules_digest_with_scoped(
    h: u64,
    program: Option<&crate::native::NativeProgram>,
    r: Rules,
    host_wave32: bool,
    scoped_rayquery: &[u8; 32],
    scoped_sites_plan: &[u8; 32],
    scoped_alike: &[u8; 32],
    scoped_own_bits: &[u8; 32],
    scoped_pairs: &[u8; 32],
    scoped_intersect: &[u8; 32],
    scoped_perm: &[u8; 32],
    scoped_counted: &[u8; 32],
    #[cfg(test)] mut tags: Option<&mut Vec<u64>>,
) -> [u8; 32] {
    let mut f = Feed(blake3::Hasher::new());
    let mut any = false;
    macro_rules! push_tag {
        ($tag:expr) => {{
            f.u64($tag);
            #[cfg(test)]
            if let Some(log) = tags.as_deref_mut() {
                log.push($tag);
            }
        }};
    }
    // [`CODE`], by the code of the program `translate` builds from
    // (`NativeProgram::patched_code`), on this host
    for rule in program.into_iter().flat_map(|p| code_rules(&p.code)) {
        let Code { len, fnv, from, to, words, every_host } = rule;
        push_tag!(1);
        f.usize(*len);
        f.u64(*fnv);
        f.usize(*from);
        f.usize(*to);
        f.list(words, |f, &w| f.u32(w));
        f.bool(*every_host);
        any = true;
    }
    // [`TWO_LOOPS`] (AMD light-sample mega-loop split)
    if let Some(two) = program.and_then(|p| two_loops_of(p.code.len(), code_key(&p.code))) {
        let TwoLoops { len, fnv, way, pass, top, after } = two;
        push_tag!(18);
        f.usize(*len);
        f.u64(*fnv);
        f.usize(*way);
        f.usize(pass.0);
        f.usize(pass.1);
        f.usize(top.0);
        f.usize(top.1);
        f.usize(*after);
        any = true;
    }
    // [`LDS_BYTES`], by the same code
    if let Some(bytes) = program.and_then(|p| lds_rule(p.code.len(), code_key(&p.code))) {
        push_tag!(10);
        f.u32(bytes);
        any = true;
    }
    // [`TABLE`], by the code's key
    if r != Rules::default() {
        let Rules { swizzle_exec, unread } = r;
        push_tag!(2);
        f.bool(swizzle_exec);
        f.list(unread, |f, u| {
            let Unread { join, from, regs } = u;
            f.usize(*join);
            f.usize(*from);
            f.list(regs, |f, &r| f.reg(r));
        });
        any = true;
    }
    // [`WHOLE`]
    if let Some(rule) = rule_of(h) {
        push_tag!(3);
        f.u64(match rule {
            Rule::WaveWide => 0,
            Rule::LanePairs => 1,
            Rule::ConsoleBranches => 2,
            Rule::WaveWideMade => 3,
            Rule::LocalWaves => 4,
        });
        any = true;
    }
    // the lowering lists
    let l = lowering_of(h);
    if l != Lowering::default() {
        let Lowering {
            alike, halves, batch, counted, chosen_samplers, own_barriers, ordered_views, exchanged_adds,
            bounded_scalar_reads, cube_array_sample, rounded_points, shadow_atlas, water_columns,
            finite_products, uint_buffer, own_part,
        } = l;
        push_tag!(4);
        for on in [alike, halves, batch, counted, chosen_samplers] {
            f.bool(on);
        }
        match own_barriers {
            None => f.u64(0),
            Some(dwords) => {
                f.u64(1);
                f.u32(dwords);
            }
        }
        f.bool(ordered_views);
        f.bool(exchanged_adds);
        if let Some((user_data, dword)) = uint_buffer {
            f.u64(8);
            f.u64(u64::from(user_data));
            f.u32(dword);
        }
        // Only when on: the digest of every program the list does not name stays as it was.
        if bounded_scalar_reads {
            f.u64(9);
        }
        if let Some(offset) = cube_array_sample {
            f.u64(13);
            f.usize(offset);
        }
        if rounded_points {
            f.u64(14);
        }
        if own_part {
            f.u64(15);
        }
        if shadow_atlas {
            f.u64(16);
        }
        if water_columns {
            f.u64(17);
        }
        if finite_products {
            f.u64(18);
        }
        any = true;
    }
    if idle_lds_reads_of(h) {
        push_tag!(5);
        any = true;
    }
    if stripped_gone_of(h) {
        push_tag!(6);
        any = true;
    }
    // (tag 7 + tag 11 for scoped `emit/rayquery.rs` and `emit/sites/plan.rs`)
    let has_site = super::sites::feed(h, &mut f);
    if has_site {
        #[cfg(test)]
        if let Some(log) = tags.as_deref_mut() {
            log.push(7);
        }
        push_tag!(11);
        f.bytes(scoped_rayquery);
        f.bytes(scoped_sites_plan);
        any = true;
    }
    if l.alike {
        push_tag!(12);
        f.bytes(scoped_alike);
        any = true;
    }
    if program.is_some_and(|p| tag13_gate(p, host_wave32)) {
        push_tag!(13);
        f.bytes(scoped_own_bits);
        any = true;
    }
    let features = program.map_or(crate::gfx10::CodeFeatures::ALL, |p| {
        crate::gfx10::scan_features(&p.patched_code())
    });
    // (paired by name, or for its counters: `emit`'s `counts_in_order`)
    let named = rule_of(h) == Some(Rule::LanePairs)
        && program.is_none_or(|p| p.stage == crate::native::HwStage::Cs && p.wave64);
    if host_wave32 && (named || features.group_counters && program.is_some_and(super::one_console_wave)) {
        push_tag!(14);
        f.bytes(scoped_pairs);
        any = true;
    }
    if features.bvh {
        push_tag!(15);
        f.bytes(scoped_intersect);
        any = true;
    }
    if features.perm_or_indexed_vgpr {
        push_tag!(16);
        f.bytes(scoped_perm);
        any = true;
    }
    if features.backward_branch || has_site {
        push_tag!(17);
        f.bytes(scoped_counted);
        any = true;
    }
    if feed_water_fallback(&mut f, h) {
        #[cfg(test)]
        if let Some(log) = tags.as_deref_mut() {
            log.push(19);
        }
        any = true;
    }
    if feed_uncounted(&mut f, h) {
        #[cfg(test)]
        if let Some(log) = tags.as_deref_mut() {
            log.push(20);
        }
        any = true;
    }
    if any { *f.0.finalize().as_bytes() } else { NO_RULES }
}

/// The encoding [`rules_for`] digests: every number as 8 bytes little-endian, a list with its
/// length first, a choice by a number of its own.
pub(super) struct Feed(blake3::Hasher);

impl Feed {
    pub(super) fn u64(&mut self, v: u64) {
        self.0.update(&v.to_le_bytes());
    }

    pub(super) fn usize(&mut self, v: usize) {
        self.u64(v as u64);
    }

    pub(super) fn u32(&mut self, v: u32) {
        self.u64(u64::from(v));
    }

    pub(super) fn u8(&mut self, v: u8) {
        self.u64(u64::from(v));
    }

    pub(super) fn bool(&mut self, v: bool) {
        self.u64(u64::from(v));
    }

    pub(super) fn reg(&mut self, r: Reg) {
        match r {
            Reg::S(n) => {
                self.u64(0);
                self.u8(n);
            }
            Reg::Scc => self.u64(1),
            Reg::V(n) => {
                self.u64(2);
                self.u8(n);
            }
        }
    }

    pub(super) fn list<T>(&mut self, items: &[T], mut each: impl FnMut(&mut Self, &T)) {
        self.usize(items.len());
        for item in items {
            each(self, item);
        }
    }

    pub(super) fn bytes(&mut self, v: &[u8]) {
        self.usize(v.len());
        self.0.update(v);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each program once per table: of a hash [`TABLE`], [`WHOLE`] or [`OWN_BARRIERS`] names
    /// twice only the first entry would be read, and a list that names one twice holds a copy
    /// meant for another program. ([`CODE`] may hold several stretches of one program's code.)
    /// The tables are grouped by program family, not sorted; lookups and [`rules_for`] do not
    /// depend on the order.
    #[test]
    fn tables_name_each_program_once() {
        let tables: [(&str, Vec<u64>); 17] = [
            ("TABLE", TABLE.iter().map(|e| e.0).collect()),
            ("WHOLE", WHOLE.iter().map(|e| e.0).collect()),
            ("OWN_BARRIERS", OWN_BARRIERS.iter().map(|e| e.0).collect()),
            ("IDLE_LDS_READS", IDLE_LDS_READS.to_vec()),
            ("ALIKE", ALIKE.to_vec()),
            ("HALF_WAVE_LDS", HALF_WAVE_LDS.to_vec()),
            ("OWN_PART_LDS", OWN_PART_LDS.to_vec()),
            ("BATCHED_LANE_READS", BATCHED_LANE_READS.to_vec()),
            ("BOUNDED_SCALAR_READS", BOUNDED_SCALAR_READS.to_vec()),
            ("CUBE_ARRAYS", CUBE_ARRAYS.iter().map(|e| e.0).collect()),
            ("ROUNDED_POINT_SAMPLES", ROUNDED_POINT_SAMPLES.to_vec()),
            ("SHADOW_ATLAS_LAYOUT", SHADOW_ATLAS_LAYOUT.to_vec()),
            ("COUNTED_VIEWS", COUNTED_VIEWS.to_vec()),
            ("CHOSEN_SAMPLERS", CHOSEN_SAMPLERS.to_vec()),
            ("ORDERED_VIEWS", ORDERED_VIEWS.to_vec()),
            ("EXCHANGED_ADDS", EXCHANGED_ADDS.to_vec()),
            ("STRIPPED_GONE", STRIPPED_GONE.to_vec()),
        ];
        for (name, table) in tables {
            let mut seen = std::collections::HashSet::new();
            let twice: Vec<String> = table
                .iter()
                .filter(|&&h| !seen.insert(h))
                .map(|h| format!("{h:016x}"))
                .collect();
            assert!(twice.is_empty(), "{name} names {twice:?} more than once");
        }
    }

    #[test]
    fn scoped_and_core_sources_are_disjoint_and_unparsed_rules_stay_empty() {
        let core = crate::sources();
        let scoped = crate::scoped_sources();
        let aux = crate::aux_sources();
        assert!(!core.is_empty());
        assert_eq!(scoped.len(), 9);
        assert_eq!(aux.len(), 10);
        for s in scoped {
            assert!(!core.contains(s), "scoped source leaked into core sources");
            assert!(!aux.contains(s), "scoped source overlapped aux sources");
        }
        for s in aux {
            assert!(!core.contains(s), "aux source leaked into core sources");
        }
        assert_eq!(rules_for(b"not-a-dxbc"), NO_RULES);
    }

    fn cs_program(wave64: bool, threads: [u32; 3]) -> crate::native::NativeProgram {
        crate::native::NativeProgram {
            stage: crate::native::HwStage::Cs,
            wave64,
            vgprs: 0,
            layout: Vec::new(),
            used: Vec::new(),
            io: crate::native::StageIo::Cs(crate::native::ComputeIo { rsrc2: 0, threads }),
            code: 0xBF81_0000u32.to_le_bytes().to_vec(),
        }
    }

    #[test]
    fn tag13_gate_respects_wave64_cs_threads_and_host() {
        const UNLISTED: u64 = 0xDEAD_BEEF_CAFE_0001;
        assert_eq!(rule_of(UNLISTED), None);
        for threads in [[64, 1, 1], [8, 8, 1], [128, 1, 1]] {
            let p = cs_program(true, threads);
            let mut tags = Vec::new();
            let d = rules_digest(UNLISTED, Some(&p), Rules::default(), true, Some(&mut tags));
            assert!(tags.contains(&13), "threads {threads:?} on wave32 host must emit tag 13");
            assert_ne!(d, NO_RULES);

            tags.clear();
            let d_off = rules_digest(UNLISTED, Some(&p), Rules::default(), false, Some(&mut tags));
            assert!(!tags.contains(&13), "wave64 host must not emit tag 13");
            assert_eq!(d_off, NO_RULES);
        }

        let small = cs_program(true, [32, 1, 1]);
        let mut tags = Vec::new();
        let d_small = rules_digest(UNLISTED, Some(&small), Rules::default(), true, Some(&mut tags));
        assert!(!tags.contains(&13));
        assert_eq!(d_small, NO_RULES);

        let w32 = cs_program(false, [64, 1, 1]);
        tags.clear();
        let _ = rules_digest(UNLISTED, Some(&w32), Rules::default(), true, Some(&mut tags));
        assert!(!tags.contains(&13));

        for stage in [crate::native::HwStage::Ps, crate::native::HwStage::Vs] {
            let mut gfx = cs_program(true, [64, 1, 1]);
            gfx.stage = stage;
            gfx.io = crate::native::StageIo::None;
            tags.clear();
            let _ = rules_digest(UNLISTED, Some(&gfx), Rules::default(), true, Some(&mut tags));
            assert!(!tags.contains(&13), "{stage:?} must not emit tag 13");
        }
    }

    #[test]
    fn tag13_includes_local_waves() {
        // A program listed with `Rule::LocalWaves` falls back to `own_bits::find`. The water's
        // `0x1aa247ed3653b616`, the last one listed, moved to `Rule::LanePairs` (issue 664), so
        // the check runs only while one is listed.
        let Some(&(H, _)) = WHOLE.iter().find(|(_, r)| *r == Rule::LocalWaves) else {
            assert_eq!(rule_of(0x1aa2_47ed_3653_b616), Some(Rule::LanePairs));
            return;
        };
        let p = cs_program(true, [128, 1, 1]);
        let mut tags = Vec::new();
        let _ = rules_digest(H, Some(&p), Rules::default(), true, Some(&mut tags));
        assert!(tags.contains(&3));
        assert!(tags.contains(&13), "LocalWaves fallback must keep tag 13");
    }

    #[test]
    fn tag12_iff_alike() {
        let p = cs_program(true, [32, 1, 1]);
        let mut tags = Vec::new();
        let _ = rules_digest(ALIKE[0], Some(&p), Rules::default(), false, Some(&mut tags));
        assert!(tags.contains(&4));
        assert!(tags.contains(&12), "ALIKE entry must emit tag 12: {tags:?}");

        tags.clear();
        let _ = rules_digest(0xDEAD_BEEF_CAFE_0002, Some(&p), Rules::default(), false, Some(&mut tags));
        assert!(!tags.contains(&12));
    }

    #[test]
    fn tag11_iff_sites() {
        let h_site = super::super::sites::first_table_hash();
        let p = cs_program(false, [64, 1, 1]);
        let mut tags = Vec::new();
        let _ = rules_digest(h_site, Some(&p), Rules::default(), false, Some(&mut tags));
        assert!(
            tags.contains(&7) && tags.contains(&11) && tags.contains(&17),
            "sites entry must emit tags 7, 11, and 17: {tags:?}"
        );

        tags.clear();
        let _ = rules_digest(0xDEAD_BEEF_CAFE_0003, Some(&p), Rules::default(), false, Some(&mut tags));
        assert!(!tags.contains(&7) && !tags.contains(&11) && !tags.contains(&17));
    }

    #[test]
    fn tags_14_to_17_gate_by_rule_and_code_features() {
        let to_bytes = |words: &[u32]| -> Vec<u8> { words.iter().flat_map(|w| w.to_le_bytes()).collect() };
        const UNLISTED: u64 = 0xDEAD_BEEF_CAFE_0004;

        // Tag 14: Rule::LanePairs only on wave64 CS targeting wave32 host.
        let h_pairs = WHOLE
            .iter()
            .find(|(_, r)| *r == Rule::LanePairs)
            .expect("LanePairs rule entry")
            .0;
        let cs64 = cs_program(true, [64, 1, 1]);
        let mut tags = Vec::new();
        let _ = rules_digest(h_pairs, Some(&cs64), Rules::default(), true, Some(&mut tags));
        assert!(tags.contains(&14), "LanePairs wave64 CS on wave32 must emit tag 14: {tags:?}");
        tags.clear();
        let _ = rules_digest(h_pairs, Some(&cs64), Rules::default(), false, Some(&mut tags));
        assert!(!tags.contains(&14), "wave64 host must not emit tag 14: {tags:?}");

        // Tag 15: BVH opcode (`image_bvh64_intersect_ray`: MIMG op 0xE7 => bit 7 in bit 0).
        let mut p_bvh = cs_program(false, [64, 1, 1]);
        p_bvh.code = to_bytes(&[0xF000_0000 | (0x67u32 << 18) | 1, 0x0000_0000, 0xBF81_0000]);
        tags.clear();
        let _ = rules_digest(UNLISTED, Some(&p_bvh), Rules::default(), false, Some(&mut tags));
        assert!(tags.contains(&15) && !tags.contains(&16) && !tags.contains(&17), "{tags:?}");

        // Tag 16: v_perm_b32 / v_movrel*.
        let mut p_perm = cs_program(false, [64, 1, 1]);
        p_perm.code = to_bytes(&[0xD400_0000 | (0x344 << 16), 0x0402_0000, 0xBF81_0000]);
        tags.clear();
        let _ = rules_digest(UNLISTED, Some(&p_perm), Rules::default(), false, Some(&mut tags));
        assert!(tags.contains(&16) && !tags.contains(&15) && !tags.contains(&17), "{tags:?}");

        // Tag 17: backward branch.
        let mut p_loop = cs_program(false, [64, 1, 1]);
        p_loop.code = to_bytes(&[0x0600_0200, 0xBF82_FFFE, 0xBF81_0000]);
        tags.clear();
        let _ = rules_digest(UNLISTED, Some(&p_loop), Rules::default(), false, Some(&mut tags));
        assert!(tags.contains(&17) && !tags.contains(&15) && !tags.contains(&16), "{tags:?}");

        // None program fails closed on code feature tags (15..=17).
        tags.clear();
        let _ = rules_digest(UNLISTED, None, Rules::default(), false, Some(&mut tags));
        assert!(tags.contains(&15) && tags.contains(&16) && tags.contains(&17), "{tags:?}");
    }

    #[test]
    fn flipping_each_scoped_digest_changes_only_matching_programs() {
        let to_bytes = |words: &[u32]| -> Vec<u8> { words.iter().flat_map(|w| w.to_le_bytes()).collect() };
        const UNLISTED: u64 = 0xDEAD_BEEF_CAFE_0011;
        let h_site = super::super::sites::first_table_hash();
        let h_alike = ALIKE[0];
        let h_pairs = WHOLE.iter().find(|(_, r)| *r == Rule::LanePairs).unwrap().0;

        let p_plain = cs_program(false, [64, 1, 1]);
        let p_own_off = cs_program(true, [32, 1, 1]);
        let p_own_on = cs_program(true, [64, 1, 1]);
        let p_pairs = {
            let mut p = cs_program(true, [32, 1, 1]);
            p.code = vec![0x00, 0x00, 0x81, 0xBF]; // s_endpgm
            p
        };
        let mut p_bvh = cs_program(false, [64, 1, 1]);
        p_bvh.code = to_bytes(&[0xF000_0000 | (0x67u32 << 18) | 1, 0x0000_0000, 0xBF81_0000]);
        let mut p_perm = cs_program(false, [64, 1, 1]);
        p_perm.code = to_bytes(&[0xD400_0000 | (0x344 << 16), 0x0402_0000, 0xBF81_0000]);
        let mut p_loop = cs_program(false, [64, 1, 1]);
        p_loop.code = to_bytes(&[0x0600_0200, 0xBF82_FFFE, 0xBF81_0000]);

        let base: [[u8; 32]; 8] = std::array::from_fn(|i| [0x10 + i as u8; 32]);
        let eval = |d: &[[u8; 32]; 8]| -> Vec<[u8; 32]> {
            vec![
                rules_digest_with_scoped(h_site, Some(&p_plain), Rules::default(), true, &d[0], &d[1], &d[2], &d[3], &d[4], &d[5], &d[6], &d[7], None),
                rules_digest_with_scoped(h_alike, Some(&p_own_off), Rules::default(), true, &d[0], &d[1], &d[2], &d[3], &d[4], &d[5], &d[6], &d[7], None),
                rules_digest_with_scoped(UNLISTED, Some(&p_own_on), Rules::default(), true, &d[0], &d[1], &d[2], &d[3], &d[4], &d[5], &d[6], &d[7], None),
                rules_digest_with_scoped(h_pairs, Some(&p_pairs), Rules::default(), true, &d[0], &d[1], &d[2], &d[3], &d[4], &d[5], &d[6], &d[7], None),
                rules_digest_with_scoped(UNLISTED, Some(&p_bvh), Rules::default(), true, &d[0], &d[1], &d[2], &d[3], &d[4], &d[5], &d[6], &d[7], None),
                rules_digest_with_scoped(UNLISTED, Some(&p_perm), Rules::default(), true, &d[0], &d[1], &d[2], &d[3], &d[4], &d[5], &d[6], &d[7], None),
                rules_digest_with_scoped(UNLISTED, Some(&p_loop), Rules::default(), true, &d[0], &d[1], &d[2], &d[3], &d[4], &d[5], &d[6], &d[7], None),
                rules_digest_with_scoped(UNLISTED, Some(&p_plain), Rules::default(), true, &d[0], &d[1], &d[2], &d[3], &d[4], &d[5], &d[6], &d[7], None),
            ]
        };

        let ref_out = eval(&base);
        // Expected changed indices when each scoped module digest flips:
        // 0:rayquery -> [0], 1:sites/plan -> [0], 2:alike -> [1], 3:own_bits -> [2],
        // 4:pairs -> [3], 5:intersect -> [4], 6:perm -> [5], 7:counted -> [0, 6]
        let expected: [&[usize]; 8] = [&[0], &[0], &[1], &[2], &[3], &[4], &[5], &[0, 6]];
        for (slot, want_changed) in expected.iter().enumerate() {
            let mut mutated = base;
            mutated[slot][0] ^= 1;
            let got = eval(&mutated);
            for (idx, (g, r)) in got.iter().zip(ref_out.iter()).enumerate() {
                assert_eq!(
                    g != r,
                    want_changed.contains(&idx),
                    "slot {slot} flip mismatched at program index {idx}"
                );
            }
        }
    }

    /// #3683's three-bucket flip test, kept beside #3875's eight-bucket one (merge of
    /// both): the other five scoped digests are held fixed.
    #[test]
    fn flipping_rayquery_alike_own_bits_changes_only_matching_programs() {
        const UNLISTED: u64 = 0xDEAD_BEEF_CAFE_0010;
        let h_site = super::super::sites::first_table_hash();
        let h_alike = ALIKE[0];
        let p_w32 = cs_program(false, [64, 1, 1]);
        let p_own_off = cs_program(true, [32, 1, 1]);
        let p_own_on = cs_program(true, [64, 1, 1]);

        let d_rq0 = [0x11u8; 32];
        let d_al0 = [0x22u8; 32];
        let d_ob0 = [0x33u8; 32];
        let flip = |mut d: [u8; 32]| {
            d[0] ^= 1;
            d
        };
        let compute = |h, p: &crate::native::NativeProgram, hw32, rq: &[u8; 32], al: &[u8; 32], ob: &[u8; 32]| {
            let k = [0x44u8; 32];
            rules_digest_with_scoped(h, Some(p), Rules::default(), hw32, rq, &k, al, ob, &k, &k, &k, &k, None)
        };
        let baseline = [
            compute(h_site, &p_w32, true, &d_rq0, &d_al0, &d_ob0),
            compute(h_alike, &p_own_off, true, &d_rq0, &d_al0, &d_ob0),
            compute(UNLISTED, &p_own_on, true, &d_rq0, &d_al0, &d_ob0),
            compute(UNLISTED, &p_w32, true, &d_rq0, &d_al0, &d_ob0),
        ];

        let after_rq = [
            compute(h_site, &p_w32, true, &flip(d_rq0), &d_al0, &d_ob0),
            compute(h_alike, &p_own_off, true, &flip(d_rq0), &d_al0, &d_ob0),
            compute(UNLISTED, &p_own_on, true, &flip(d_rq0), &d_al0, &d_ob0),
            compute(UNLISTED, &p_w32, true, &flip(d_rq0), &d_al0, &d_ob0),
        ];
        assert_ne!(after_rq[0], baseline[0]);
        assert_eq!(after_rq[1..], baseline[1..]);

        let after_al = [
            compute(h_site, &p_w32, true, &d_rq0, &flip(d_al0), &d_ob0),
            compute(h_alike, &p_own_off, true, &d_rq0, &flip(d_al0), &d_ob0),
            compute(UNLISTED, &p_own_on, true, &d_rq0, &flip(d_al0), &d_ob0),
            compute(UNLISTED, &p_w32, true, &d_rq0, &flip(d_al0), &d_ob0),
        ];
        assert_ne!(after_al[1], baseline[1]);
        assert_eq!(after_al[0], baseline[0]);
        assert_eq!(after_al[2..], baseline[2..]);

        let after_ob = [
            compute(h_site, &p_w32, true, &d_rq0, &d_al0, &flip(d_ob0)),
            compute(h_alike, &p_own_off, true, &d_rq0, &d_al0, &flip(d_ob0)),
            compute(UNLISTED, &p_own_on, true, &d_rq0, &d_al0, &flip(d_ob0)),
            compute(UNLISTED, &p_w32, true, &d_rq0, &d_al0, &flip(d_ob0)),
        ];
        assert_ne!(after_ob[2], baseline[2]);
        assert_eq!(after_ob[..2], baseline[..2]);
        assert_eq!(after_ob[3], baseline[3]);

        let w64_base = compute(UNLISTED, &p_own_on, false, &d_rq0, &d_al0, &d_ob0);
        let w64_flip = compute(UNLISTED, &p_own_on, false, &d_rq0, &d_al0, &flip(d_ob0));
        assert_eq!(w64_flip, w64_base);
    }

    /// The decoration blur's two programs, and no other, read their table's SRV with bounds.
    #[test]
    fn bounded_scalar_reads_name_the_decoration_blur_only() {
        for h in [0xfd67_a8f1_ed9d_bd52, 0x99c7_7b68_6a2d_332c] {
            let on = Lowering { bounded_scalar_reads: true, ..Lowering::default() };
            assert_eq!(lowering_of(h), on, "{h:016x}");
        }
        assert!(!lowering_of(0xfd67_a8f1_ed9d_bd53).bounded_scalar_reads);
        assert_eq!(BOUNDED_SCALAR_READS.len(), 2);
    }

    /// The cube array samples and the rounded point samples are on for the programs named, at
    /// the place named, and for no neighbour.
    #[test]
    fn cube_arrays_and_rounded_points_are_named_programs_only() {
        for &(h, at) in CUBE_ARRAYS {
            assert_eq!(lowering_of(h), Lowering { cube_array_sample: Some(at), ..Lowering::default() });
        }
        for &h in ROUNDED_POINT_SAMPLES {
            assert!(lowering_of(h).rounded_points);
            assert!(!lowering_of(h ^ 1).rounded_points);
        }
        assert_eq!(lowering_of(0), Lowering::default());
    }

    /// Code that keeps more in group memory than its header allocates has the rules that make
    /// it do so, reads nothing past the larger size, and other code keeps the header's size.
    #[test]
    fn larger_group_memory_goes_with_replaced_code() {
        for &(len, fnv, bytes) in LDS_BYTES {
            assert!(CODE.iter().any(|r| r.len == len && r.fnv == fnv && r.every_host));
            assert_eq!(lds_rule(len, fnv), Some(bytes));
            assert_eq!(lds_rule(len, fnv ^ 1), None);
            assert!(bytes % 512 == 0 && bytes >= 3332 + 4 * 256);
        }
    }

    /// Every replacement fits in its stretch, on whole instructions' words, inside the code.
    #[test]
    fn replacements_fit_their_stretch() {
        for r in CODE {
            assert!(r.from < r.to && r.to <= r.len && r.from % 4 == 0 && r.to % 4 == 0);
            assert!(r.words.len() * 4 <= r.to - r.from, "{:x} at {:x}", r.fnv, r.from);
        }
    }

    /// The light grid's program (`Darner-upstream 7ff8c26`) takes the view's true width and height
    /// while it still has the buffer that size is in, and computes each 32x32 tile's four edges of it.
    #[test]
    fn a_tile_of_the_light_grid_has_its_edges_by_the_views_size() {
        let rule = CODE.iter().find(|r| r.len == 47232 && r.fnv == 0xe7e7_54db_dba2_9163).unwrap();
        const S_ENDPGM: u32 = 0xBF81_0000;
        let code: Vec<u8> = rule.words.iter().chain([&S_ENDPGM]).flat_map(|w| w.to_le_bytes()).collect();
        let text: Vec<String> = crate::gfx10::decode(&code).unwrap().iter().map(|i| i.text(true)).collect();
        let at = |what: &str| text.iter().position(|t| t == what).unwrap_or_else(|| panic!("no {what} in {text:#?}"));
        assert!(at("s_buffer_load_dwordx2 s[44:45], s[16:19], 0x000044") < at("s_buffer_load_dwordx4 s[16:19], s[16:19], 0x00001c"));
        let loaded = text.iter().rposition(|t| t == "s_waitcnt lgkmcnt(0)").unwrap();
        for (size, over, edges) in [
            ("v_rcp_iflag_f32 v7, s44", "v_mul_legacy_f32 v7, lit(0x42000000), v7", ["v_mul_legacy_f32 v44, v6, v7", "v_mul_legacy_f32 v42, v5, v7 clamp"]),
            ("v_rcp_iflag_f32 v2, s45", "v_mul_legacy_f32 v2, lit(0x42000000), v2", ["v_mul_legacy_f32 v43, v4, v2", "v_mul_legacy_f32 v41, v11, v2 clamp"]),
        ] {
            assert!(loaded < at(size) && at(size) < at(over));
            assert!(edges.iter().all(|edge| at(over) < at(edge)));
        }
        assert_eq!(rule.words.len() * 4, rule.to - rule.from);
        assert_eq!(text.last().unwrap(), "s_endpgm");
    }

    /// The local exposure grid has [`Lowering::own_part`] and [`Lowering::finite_products`]
    /// (`amd-choice.txt` `exact`) on, and its cache key takes them.
    #[test]
    fn the_exposure_grid_is_lowered_with_its_own_part_of_lds() {
        const GRID: u64 = 0xfd46_5200_3220_8bed;
        const UNLISTED: u64 = 0xDEAD_BEEF_CAFE_0001;
        assert_eq!(
            lowering_of(GRID),
            Lowering { own_part: true, finite_products: true, ..Lowering::default() }
        );
        assert_eq!(lowering_of(UNLISTED), Lowering::default());
        for host_wave32 in [false, true] {
            let digest = |h| rules_digest(h, None, Rules::default(), host_wave32, None);
            assert_ne!(digest(GRID), digest(UNLISTED), "wave32 host {host_wave32}");
        }
    }

    #[test]
    fn digest_injective_over_tables() {
        let mut all_hashes: Vec<u64> = WHOLE
            .iter()
            .map(|e| e.0)
            .chain(OWN_BARRIERS.iter().map(|e| e.0))
            .chain(IDLE_LDS_READS.iter().copied())
            .chain(ALIKE.iter().copied())
            .chain(HALF_WAVE_LDS.iter().copied())
            .chain(OWN_PART_LDS.iter().copied())
            .chain(BATCHED_LANE_READS.iter().copied())
            .chain(BOUNDED_SCALAR_READS.iter().copied())
            .chain(CUBE_ARRAYS.iter().map(|e| e.0))
            .chain(ROUNDED_POINT_SAMPLES.iter().copied())
            .chain(SHADOW_ATLAS_LAYOUT.iter().copied())
            .chain([WATER_COLUMNS])
            .chain(FINITE_PRODUCTS.iter().copied())
            .chain(COUNTED_VIEWS.iter().copied())
            .chain(CHOSEN_SAMPLERS.iter().copied())
            .chain(ORDERED_VIEWS.iter().copied())
            .chain(EXCHANGED_ADDS.iter().copied())
            .chain(STRIPPED_GONE.iter().copied())
            .chain([0x9991e29feaa26e3e, 0x67353810417f6c19, 0x4e9b58cc637d9272])
            .chain(super::super::sites::table_hashes())
            .collect();
        all_hashes.sort_unstable();
        all_hashes.dedup();

        let site_digest = |h: u64| -> Option<[u8; 32]> {
            let mut f = Feed(blake3::Hasher::new());
            super::super::sites::feed(h, &mut f).then(|| *f.0.finalize().as_bytes())
        };
        let mut rows: Vec<(u64, [u8; 32])> = all_hashes
            .into_iter()
            .map(|h| (h, rules_digest(h, None, Rules::default(), false, None)))
            .collect();
        for i in 0..rows.len() {
            for j in (i + 1)..rows.len() {
                let (h1, d1) = rows[i];
                let (h2, d2) = rows[j];
                let eq_vals = rule_of(h1) == rule_of(h2)
                    && lowering_of(h1) == lowering_of(h2)
                    && idle_lds_reads_of(h1) == idle_lds_reads_of(h2)
                    && stripped_gone_of(h1) == stripped_gone_of(h2)
                    && site_digest(h1) == site_digest(h2)
                    && (h1 == WATER_RESOLVE) == (h2 == WATER_RESOLVE)
                    && (h1 == SHADOW_TILE_OVERFLOW) == (h2 == SHADOW_TILE_OVERFLOW);
                assert_eq!(d1 == d2, eq_vals, "digest equality mismatch for {h1:#018x} vs {h2:#018x}");
            }
        }
        rows.clear();
    }
}

#[cfg(test)]
mod tiled_shadow_tests {
    use super::stripped_gone_of;

    /// The nine tiled shadow programs this test names: a stripped form of any of them keeps its
    /// marks. On a 32-lane host three (`d7db57731ada919b`, `b4b0427232707598`,
    /// `abd7a22106898c66`) take lane pairs first (`Rule::LanePairs` in `WHOLE`), so for them a
    /// stripped form, and the whole stall guard in it, runs only if lane pairs refuse the
    /// program.
    const SHADOWS: [u64; 9] = [
        0xd7db57731ada919b,
        0xb4b0427232707598,
        0xabd7a22106898c66,
        0xf133e35efed2a48a,
        0x20b78ee12ecdb57d,
        0xce79e9eba7ae0348,
        0xfa0bd10a35bfef3c,
        0x922e1d0ee1e19a85,
        0xbe6ce5d849d51127,
    ];

    #[test]
    fn every_shadow_program_is_stripped_gone() {
        for h in SHADOWS {
            assert!(stripped_gone_of(h), "{h:#018x}");
        }
    }
}

#[cfg(test)]
mod steady_light_tests {
    use super::{
        Code, S_NOP, TEST_RT_REFLECTION_HISTORY, TEST_RT_YOUNG_LIGHT, apply_code_rules,
        code_rules_for, rt_reflection_history_enabled, rt_young_light_enabled,
    };

    const REFLECTIONS: (usize, u64) = (8512, 0x425f_4f8e_ab8c_7578); // 71883e40620a567a
    const REFLECTIONS_FULL: (usize, u64) = (8768, 0xe827_beb1_db4e_c962); // 4031c6c05fa7ec48
    const PROBES: (usize, u64) = (7808, 0xe36f_ad00_adf6_e332); // 34fb51b8a0312e82

    fn rules((len, fnv): (usize, u64)) -> Vec<&'static Code> {
        code_rules_for(len, fnv).collect()
    }

    fn texts(words: &[u32]) -> Vec<String> {
        let code: Vec<u8> = words
            .iter()
            .copied()
            .chain([0xBF81_0000])
            .flat_map(u32::to_le_bytes)
            .collect();
        let insts = crate::gfx10::decode(&code).unwrap();
        assert!(insts.iter().all(|i| i.name().is_some()));
        assert_eq!(4 * insts.iter().map(|i| i.words.len()).sum::<usize>(), code.len());
        insts[..insts.len() - 1].iter().map(|i| i.text(true)).collect()
    }

    #[test]
    fn tempo_few_rays_and_young_light_decode_and_do_not_overlap() {
        let prev_h = TEST_RT_REFLECTION_HISTORY.replace(Some(true));
        let prev_y = TEST_RT_YOUNG_LIGHT.replace(Some(true));
        assert!(rt_reflection_history_enabled() && rt_young_light_enabled());

        // FEW_RAYS (71883e40620a567a at 0xCD4): 3-word trampolined patch preserving |v34| before sqrt
        let few = rules(REFLECTIONS)
            .into_iter()
            .find(|r| r.from == 0xCD4)
            .expect("FEW_RAYS entry");
        assert_eq!(few.words.len(), 3);
        let text = texts(few.words);
        assert!(
            text[0].contains("v_fmac_f32 v34, v39, v36") && text[1].contains("v_sqrt_f32 v17, abs(v34)"),
            "{text:?}"
        );

        // young_light entries for all 3 temporal resolves
        for (program, places) in [
            (REFLECTIONS, &[0x1800, 0x1B4C, 0x1C6C][..]),
            (REFLECTIONS_FULL, &[0x105C, 0x1C64, 0x1EAC, 0x1EBC]),
            (PROBES, &[0x1138, 0x11D8, 0x14D4]),
        ] {
            let rs = rules(program);
            for &at in places {
                let rule = rs
                    .iter()
                    .find(|r| r.from == at)
                    .unwrap_or_else(|| panic!("no young_light entry at {at:#x}"));
                assert!(rule.every_host);
                texts(rule.words);
            }
            let mut spans: Vec<_> = rs.iter().map(|r| (r.from, r.to)).collect();
            spans.sort_unstable();
            assert!(spans.windows(2).all(|w| w[0].1 <= w[1].0), "{spans:x?}");
        }

        // Turning switches off removes only the Tempo entries while preserving `CODE` entries.
        let tempo_offsets: [usize; 4] = [0x0CD4, 0x1800, 0x1B4C, 0x1C6C];
        TEST_RT_REFLECTION_HISTORY.set(Some(false));
        assert!(rules(REFLECTIONS).iter().all(|r| r.from != 0x0CD4));
        assert!(
            super::steady_light_rules(REFLECTIONS.0, REFLECTIONS.1).count() == 3,
            "young_light still active on REFLECTIONS"
        );
        TEST_RT_YOUNG_LIGHT.set(Some(false));
        assert_eq!(super::steady_light_rules(REFLECTIONS.0, REFLECTIONS.1).count(), 0);
        assert!(
            rules(REFLECTIONS).iter().all(|r| !tempo_offsets.contains(&r.from)),
            "all Tempo entries removed from REFLECTIONS"
        );
        assert!(rules(REFLECTIONS_FULL).is_empty());
        assert!(rules(PROBES).is_empty());

        TEST_RT_REFLECTION_HISTORY.set(prev_h);
        TEST_RT_YOUNG_LIGHT.set(prev_y);
    }

    #[test]
    fn apply_code_rules_trampolines_oversized_patch_and_branches_back() {
        static PATCH: [u32; 3] = [S_NOP, S_NOP, S_NOP];
        static RULE: Code = Code {
            len: 16,
            fnv: 0,
            from: 4,
            to: 8,
            words: &PATCH,
            every_host: true,
        };
        let mut code: Vec<u8> = [S_NOP, S_NOP, S_NOP, 0xBF81_0000u32]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect();
        apply_code_rules(&mut code, [&RULE]);
        // Original 4 words + 3 patch words + 1 return s_branch = 8 words (32 bytes).
        assert_eq!(code.len(), 32);
        let words: Vec<u32> = code
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
            .collect();
        // Word 1 (offset 4) branches forward to offset 16: rel = (16 - 4)/4 - 1 = 2.
        assert_eq!(words[1], 0xBF82_0002);
        // Word 7 (offset 28) branches backward to rule.to (offset 8): rel = (8 - 28)/4 - 1 = -6.
        assert_eq!(words[7], 0xBF82_0000 | ((-6i16) as u16 as u32));
    }

    #[test]
    fn finite_products_disables_fast_fp_for_denoisers_and_keeps_others_fast() {
        let prev_fast = crate::emit::TEST_FAST_FP.replace(Some(true));
        let unlisted = {
            let _in = super::enter_lowering(super::lowering_of(0x1));
            crate::emit::fast_fp()
        };
        assert!(unlisted, "unlisted shader keeps fast_fp");
        for hash in [
            0x7188_3e40_620a_567a,
            0x4031_c6c0_5fa7_ec48,
            0x34fb_51b8_a031_2e82,
            0x488b_12f5_81b3_7bfc,
            0x9a33_a94e_2820_9a2f,
            // Wave 12 shadow mask / HBO / shadow rasterizer / amd-choice exact CS coverage:
            0x888a_f37a_584a_cf98,
            0xbc76_c37f_9fa3_672b,
            0x12b0_005a_30bc_18a9,
            0x2f03_a2df_1050_3cef,
            0x2620_6188_6907_2a85,
            0xf133_e35e_fed2_a48a,
            0xab54_55fc_6abb_804f,
            0xf0c9_1b4d_2578_f5bf,
            0x3e28_ebd6_128b_d351,
        ] {
            let l = super::lowering_of(hash);
            assert!(l.finite_products, "{hash:016x} must be in FINITE_PRODUCTS");
            let _in = super::enter_lowering(l);
            assert!(!crate::emit::fast_fp(), "{hash:016x} must force exact FP");
        }
        let mut sorted = super::FINITE_PRODUCTS.to_vec();
        sorted.sort_unstable();
        let before = sorted.len();
        sorted.dedup();
        assert_eq!(before, sorted.len(), "FINITE_PRODUCTS must not contain duplicate hashes");
        crate::emit::TEST_FAST_FP.set(prev_fast);
    }
}

#[cfg(test)]
mod water_fallback_tests {
    use super::*;
    use crate::{ResourceType, RootType, UsedResource};

    #[test]
    fn water_fallback_loads_and_cache_key_match_water_resolve_only() {
        for &offset in WATER_FALLBACK_LOADS {
            assert!(water_fallback_load(0x9a33_a94e_2820_9a2f, offset));
            assert!(!water_fallback_load(WATER_RESOLVE ^ 1, offset));
        }
        assert!(!water_fallback_load(WATER_RESOLVE, 0x112bc)); // depth-guided tap
        assert!(!water_fallback_load(WATER_RESOLVE, 0x127b8)); // history input

        let mut actual = Feed(blake3::Hasher::new());
        assert!(!feed_water_fallback(&mut actual, WATER_RESOLVE ^ 1));
        assert!(feed_water_fallback(&mut actual, WATER_RESOLVE));

        let mut tags = Vec::new();
        let d_water = rules_digest(WATER_RESOLVE, None, Rules::default(), false, Some(&mut tags));
        assert!(tags.contains(&19), "WATER_RESOLVE must emit tag 19: {tags:?}");
        tags.clear();
        let d_other = rules_digest(0x488b_12f5_81b3_7bfc, None, Rules::default(), false, Some(&mut tags));
        assert!(!tags.contains(&19), "other FINITE_PRODUCTS shader must not emit tag 19: {tags:?}");
        assert_ne!(d_water, d_other);
    }

    #[test]
    fn water_ray_load_and_view_require_exact_table_entry() {
        assert!(water_ray_load(WATER_RESOLVE, Some((1, 48))));
        assert!(!water_ray_load(WATER_RESOLVE ^ 1, Some((1, 48))));
        for wrong in [None, Some((0, 48)), Some((1, 40)), Some((1, 104))] {
            assert!(!water_ray_load(WATER_RESOLVE, wrong));
        }
        let id = UsedResource {
            root: RootType::Table,
            slot: 1,
            user_data: 4,
            table_offset_dwords: 48,
            kind: ResourceType::Srv,
            dwords: 8,
            stride: 0,
            lower_bound: 0,
        };
        let color = Some((1, 104));
        assert_eq!(water_ray_view(color, 4, &[id]), Some((1, 48)));
        for wrong in [None, Some((0, 104)), Some((1, 96))] {
            assert_eq!(water_ray_view(wrong, 4, &[id]), None);
        }
        assert_eq!(water_ray_view(color, 4, &[]), None);
        assert_eq!(water_ray_view(color, 5, &[id]), None);
        for wrong in [
            UsedResource { root: RootType::Descriptor, ..id },
            UsedResource { kind: ResourceType::Uav, ..id },
            UsedResource { slot: 0, ..id },
            UsedResource { table_offset_dwords: 40, ..id },
            UsedResource { dwords: 4, ..id },
        ] {
            assert_eq!(water_ray_view(color, 4, &[wrong]), None);
        }
    }
}

#[cfg(test)]
mod shadow_overflow_tests {
    use super::*;

    #[test]
    fn shadow_tile_overflow_matches_only_2620618869072a85_and_emits_tag20() {
        let u = uncounted(SHADOW_TILE_OVERFLOW).expect("2620618869072a85 uncounted rule");
        assert_eq!(u.count, 0x255c);
        assert_eq!(u.past.len(), 6);
        assert!(uncounted(SHADOW_TILE_OVERFLOW ^ 1).is_none());

        let mut tags = Vec::new();
        let d_hit = rules_digest(SHADOW_TILE_OVERFLOW, None, Rules::default(), false, Some(&mut tags));
        assert!(tags.contains(&20), "2620618869072a85 must emit tag 20: {tags:?}");
        tags.clear();
        let d_other = rules_digest(0xDEAD_BEEF_CAFE_2620, None, Rules::default(), false, Some(&mut tags));
        assert!(!tags.contains(&20), "unlisted shader must not emit tag 20: {tags:?}");
        assert_ne!(d_hit, d_other);
    }
}
