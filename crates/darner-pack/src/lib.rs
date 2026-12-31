//! Makes `render.pack` from the player's own game files: every program of the game as a PC program (docs/MAKING_THE_PACK.md).
//!
//! The game's programs go through Darner's converter (`darner-shader`); for those it has a better one for, our own is taken ([`ours`]). A
//! program that cannot be made is told with its reason and left out, and the others go on.
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::io::{Read as _, Seek, SeekFrom, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Duration;

use darner_shader::emit::handed::{self, Value};
use darner_shader::emit::{self, HostShader};
use darner_shader::{Container, FourCC, HwStage, NativeProgram};

pub mod bindings;
mod ours;

const TAG: &[u8; 8] = b"HUSTLER2";
const HEAD: u64 = 16;
const ENTRY: u64 = 56;
/// The renderer's slot of nothing behind the game's own views (`render/views.rs`, `NULL`); the arena's view is the next one.
const NULL_VIEW: u32 = 606_782;
/// The last slot of its heap.
const LAST_VIEW: u32 = 999_999;
/// Some of the game's programs nest deep.
const STACK: usize = 64 << 20;
/// Programs the list at the front of the pack has room for. (The game has some 28,000.)
const ROOM: u64 = 1 << 16;

/// The kind of card the programs are for: a pack for one kind is not right for another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Card {
    pub nvidia: bool,
    pub amd: bool,
    /// AMD's cards of the RX 6000 kind ([`is_rdna2`]), whose driver wants other care than the later ones' (`emit::set_radeon`).
    pub rdna2: bool,
    /// The most lanes of a wave.
    pub lanes: u32,
}

/// What stands behind the lanes of AMD's, by [`Card::rdna2`]. (Programs made before there were two kinds had nothing there: they are made again.)
const RDNA2: &str = "-rdna2";
const LATER: &str = "-later";

/// Whether AMD's card with this number is of the RX 6000 kind, those inside a processor among them. (0x73f0 lies between them and is a later one.)
pub fn is_rdna2(device: u32) -> bool {
    device != 0x73f0 && matches!(device, 0x73a0..=0x73ff | 0x7420..=0x743f | 0x163f | 0x1435 | 0x1681 | 0x164e | 0x13c0 | 0x1506)
}

impl std::fmt::Display for Card {
    /// One word, for the name of a file: `nvidia-32`, `amd-64-rdna2`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let maker = if self.nvidia { "nvidia" } else if self.amd { "amd" } else { "other" };
        let kind = if !self.amd { "" } else if self.rdna2 { RDNA2 } else { LATER };
        write!(f, "{maker}-{}{kind}", self.lanes)
    }
}

impl std::str::FromStr for Card {
    type Err = ();

    fn from_str(word: &str) -> Result<Self, ()> {
        let (word, rdna2) = word.strip_suffix(RDNA2).map_or((word, false), |word| (word, true));
        let (word, later) = word.strip_suffix(LATER).map_or((word, false), |word| (word, true));
        let (maker, lanes) = word.split_once('-').ok_or(())?;
        if (maker == "amd") != (rdna2 || later) || rdna2 && later {
            return Err(());
        }
        let lanes = lanes.parse().map_err(|_| ())?;
        matches!(maker, "nvidia" | "amd" | "other").then_some(Self { nvidia: maker == "nvidia", amd: maker == "amd", rdna2, lanes }).ok_or(())
    }
}

/// The renderer's number of a stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Stage {
    Quad = 0,
    Vertex = 1,
    Pixel = 2,
    Compute = 3,
    Mesh = 4,
}

/// A program for the pack.
pub struct Made {
    pub hash: u64,
    pub stage: Stage,
    pub bindings: Vec<u8>,
    pub code: Vec<u8>,
    /// It is one we wrote.
    pub ours: bool,
    /// Its form: [`USUAL`] or [`JOINED`].
    pub form: u8,
}

pub const USUAL: u8 = 0;
/// Half of a pair that hands on only what is read: a pixel program under its hash, or a mesh program under a key ([`numbered`]). What it binds
/// stands with the usual form.
pub const JOINED: u8 = 2;

/// One that could not be made. `stage` is not known of what is no program at all.
#[derive(Clone, Debug)]
pub struct Missing {
    pub hash: u64,
    pub stage: Option<Stage>,
    pub why: String,
}

#[derive(Default, Debug)]
pub struct Went {
    /// How many of each stage, by its number, and how many of all are ours.
    pub made: [usize; 5],
    pub ours: usize,
    /// Joined forms, of mesh and of pixel programs.
    pub joined: usize,
    /// Of all, those a start before this one had made.
    pub kept: usize,
    pub missing: Vec<Missing>,
}

/// Every different container in the files of the game in folder `game`, with its [`hash`], in one order whichever thread was first.
pub fn of_game(game: &Path, threads: usize) -> std::io::Result<Vec<(u64, Vec<u8>)>> {
    of_game_where(game, threads, |_| true)
}

/// Those of [`of_game`] whose programs have a raw form ([`has_raw`]).
pub fn of_game_raw(game: &Path, threads: usize) -> std::io::Result<Vec<(u64, Vec<u8>)>> {
    of_game_where(game, threads, has_raw)
}

fn of_game_where(game: &Path, threads: usize, wanted: impl Fn(u64) -> bool + Sync) -> std::io::Result<Vec<(u64, Vec<u8>)>> {
    let all = Mutex::new(Vec::new());
    darner_archive::each(&darner_archive::files(game)?, threads, |s| {
        if !wanted(s.hash) {
            return;
        }
        let one = (s.hash, s.container.to_vec());
        all.lock().unwrap_or_else(|e| e.into_inner()).push(one);
    })?;
    let mut all = all.into_inner().unwrap_or_else(|e| e.into_inner());
    all.sort_unstable_by_key(|c| c.0);
    Ok(all)
}

/// What a program is called: as the renderer does (`render/created.rs`).
pub fn hash(container: &[u8]) -> u64 {
    u64::from_be_bytes(*blake3::hash(container).as_bytes().first_chunk().expect("thirty-two are more"))
}

/// Says for which card programs are made from now on, in the whole process, and how the renderer lays out its heap.
pub fn set_card(card: Card) {
    emit::set_view_heap_limit(LAST_VIEW);
    emit::set_view_title_limit(NULL_VIEW);
    emit::set_no_root_lists();
    emit::set_host_nvidia(card.nvidia);
    emit::set_host_amd(card.amd);
    emit::set_radeon(card.amd.then_some(if card.rdna2 { emit::Radeon::Rdna2 } else { emit::Radeon::Later }));
    emit::set_host_max_wave(card.lanes);
    // (Compared with a ready pack's on this kind of card alone.)
    // Upstream TrustNo1/Darner (`667a533f`) keeps `lean` OFF on AMD; allow explicit opt-in via
    // `DARNER_AMD_LEAN=1` for A/B experiments while defaulting AMD to `lean = false`.
    let amd_lean = card.amd && std::env::var("DARNER_AMD_LEAN").is_ok_and(|v| v.trim() == "1");
    emit::set_lean(card.nvidia || amd_lean);
    // (The renderer starts on no card without them.)
    emit::set_host_ray_queries(true);
}

fn native(container: &[u8]) -> Result<NativeProgram, String> {
    let c = Container::parse(container).map_err(|e| e.to_string())?;
    let part = c.part(FourCC::DXIL).ok_or("no program in it")?;
    let all = darner_shader::native_programs(part.data).map_err(|e| e.to_string())?;
    all.into_iter().find(|p| matches!(p.stage, HwStage::Vs | HwStage::Ps | HwStage::Cs | HwStage::Ms)).ok_or_else(|| "no program of a stage the renderer has".to_owned())
}

/// Runs a step of the converter; a panic in it is that program's fault alone.
fn guarded<T>(f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|e| {
        let said = e.downcast_ref::<String>().map(String::as_str).or_else(|| e.downcast_ref::<&str>().copied());
        Err(format!("the converter gave up: {}", said.unwrap_or("no reason")))
    })
}

/// Runs `f` with what a program names at fixed places of its tables in the root signature, or with all of it behind the tables' lists: the
/// renderer serves both. In either, lanes that take turns in a loop ask their own half of the console's wave alone (`emit::with_own_turns`).
fn bound<R>(rooted: bool, f: impl FnOnce() -> R) -> R {
    emit::with_own_turns(|| emit::with_rooted(rooted, || emit::with_tables(rooted, f)))
}

/// Programs whose reads of group memory stay inside it in the lanes without work too (`emit::with_idle_lds_reads`), beside those the converter
/// has such a rule for itself. All in which such a lane's address is what its register last held (a float's bits, or a row of the picture): what a
/// card does at such a read is its own affair. Among them is the shadow mask builder with the hair looked up in the picture, for whole tiles
/// (0x2889) and for those with hair alone (0x888a). The engine takes these two in place of the usual ones, which have the rule, with some of the
/// shadow settings raised; a card stopped for good in the second.
const IDLE_READS: [u64; 26] = [
    0x070a_5e1b_3f1b_d670, 0x0ffd_3b91_1e35_e7d0, 0x105a_79da_d3c5_dfbf, 0x1127_6d0c_8bbe_180a, 0x1e39_de85_388c_6540, 0x24a8_3bd1_f400_880f,
    0x2889_c213_28c6_9e58, 0x2da4_beb3_8650_9b77, 0x38a6_5783_327c_30b6, 0x3931_481a_3e2f_f49f, 0x3b4f_6eb5_edb7_9848, 0x3c9d_23fa_83d6_3d43,
    0x3eed_5349_5087_63fb, 0x4031_c6c0_5fa7_ec48, 0x407d_9e8a_4dae_72e5, 0x5787_51e8_c166_1b17, 0x5c62_24a6_bc3a_4066, 0x6b1e_c09d_ad51_d662,
    0x7031_554d_409c_394f, 0x888a_f37a_584a_cf98, 0x926c_46ba_b3b8_6bd6, 0x95ef_e597_345a_9e17, 0x98fe_f92f_7a6d_825e, 0x9b0e_0aa2_2013_6c9b,
    0xb208_a056_b297_b48d, 0xc41e_e784_53b1_eed8,
];

/// Whether program `hash` has a raw form: for Ray Reconstruction, which wants every ray of a frame as it is, the reflections' rays get numbers of
/// their own for each pixel and frame, and none is left out (`emit::with_raw_rays`; from VODKA, by Beer, GPL-3.0-or-later).
pub fn has_raw(hash: u64) -> bool {
    emit::has_raw_rays(hash) || ours::has_raw(hash)
}

/// The program of `container` as the renderer wants it, a pixel program also with the quad mask. A mesh program that hands on more than a
/// PC's may hands on the position alone; [`joined`] makes its others. ([`set_card`] first.)
pub fn program(hash: u64, container: &[u8]) -> Vec<Result<Made, Missing>> {
    form(hash, container, false)
}

/// The raw form of a program that has one ([`has_raw`]).
pub fn raw_program(hash: u64, container: &[u8]) -> Vec<Result<Made, Missing>> {
    if !has_raw(hash) {
        return vec![Err(Missing { hash, stage: None, why: "it has no raw form".to_owned() })];
    }
    form(hash, container, true)
}

/// Our own code for a program, in the form that takes its things from root tables where the translation beside it has all that form was written for, else
/// in the one that finds them in the heap: a program less in the pack is worse than a slower one.
fn put_own(
    own: &ours::Ours,
    tabled: impl FnOnce() -> Result<HostShader, String>,
    heap: impl FnOnce() -> Result<HostShader, String>,
) -> Result<(HostShader, Vec<bindings::Structure>), String> {
    if own.has_registers()
        && let Ok(host) = tabled().and_then(|host| own.put_into_registers(host))
    {
        return Ok((host, Vec::new()));
    }
    own.put_into(heap()?)
}

fn form(hash: u64, container: &[u8], raw: bool) -> Vec<Result<Made, Missing>> {
    let native = match guarded(|| native(container)) {
        Ok(native) => native,
        Err(why) => return vec![Err(Missing { hash, stage: None, why })],
    };
    let translated = |quad: bool, rooted: bool| {
        let made = || if quad { emit::translate_quad_masked(container) } else { emit::translate(container) };
        let bound = || emit::with_idle_lds_reads(IDLE_READS.contains(&hash), || bound(rooted, made));
        guarded(|| if raw && emit::has_raw_rays(hash) { emit::with_raw_rays(bound) } else { bound() }.map_err(|e| e.to_string()))
    };
    let whole = |stage| -> Result<Made, Missing> {
        let made = || -> Result<Made, String> {
            let finish = |host: HostShader, structures: &[bindings::Structure], ours| {
                Ok(Made { hash, stage, bindings: bindings::written(&host, &native, structures)?, code: host.dxil, ours, form: USUAL })
            };
            // (With the quad mask it is the translation's: ours leave no pixels out.)
            let own = ours::of(hash, native.stage).filter(|_| stage != Stage::Quad);
            let of_raw = own.filter(|_| raw).map(|own| own.raw().ok_or("ours has no raw form")).transpose()?;
            match of_raw.as_ref().or(own) {
                Some(own) => {
                    // Hand-written `shaders/replace` (`OURS`) pre-compiled DXIL references legacy
                    // `register(s0..sN, space0)` static samplers (and optional `.tabled` views);
                    // translate its binding template with `with_unified_bindless(false)` so every
                    // declared `s<n>, space0` static sampler is preserved verbatim in `VSH5` while
                    // all translated shaders stay on the 3 Canonical Unified Root Signatures.
                    let heap = || {
                        emit::with_unified_bindless(false, || {
                            translated(false, false).or_else(|why| own.interface(&native).map_err(|e| format!("{why}; {e}")))
                        })
                    };
                    let tabled = || emit::with_unified_bindless(false, || translated(false, true));
                    let (host, structures) = put_own(own, tabled, heap)?;
                    finish(host, &structures, true)
                }
                None if stage == Stage::Mesh && too_much(container)? => finish(handed::with(Vec::new(), || translated(false, true))?, &[], false),
                None if stage == Stage::Mesh || stage == Stage::Pixel => {
                    let host = translated(false, true)?;
                    let bind = bindings::written(&host, &native, &[])?;
                    if let Some(nat) = ours::native(hash, native.stage) {
                        match nat.code_for(&host.dxil, &bind) {
                            Ok(code) => return Ok(Made { hash, stage, bindings: bind, code: code.to_vec(), ours: true, form: USUAL }),
                            Err(why) => eprintln!("native {} {hash:016x} skipped (using translation): {why}", nat.stage),
                        }
                    }
                    Ok(Made { hash, stage, bindings: bind, code: host.dxil, ours: false, form: USUAL })
                }
                None => finish(translated(stage == Stage::Quad, true)?, &[], false),
            }
        };
        made().map_err(|why| Missing { hash, stage: Some(stage), why })
    };
    match native.stage {
        HwStage::Vs => vec![whole(Stage::Vertex)],
        HwStage::Ms => vec![whole(Stage::Mesh)],
        HwStage::Cs => vec![whole(Stage::Compute)],
        _ => vec![whole(Stage::Pixel), whole(Stage::Quad)],
    }
}

fn too_much(container: &[u8]) -> Result<bool, String> {
    guarded(|| handed::too_much(container).map_err(|e| e.to_string()))
}

/// The key of the `n`th joined form of mesh program `hash` that a pack made here has, as `render/joined.rs` looks for it.
pub fn numbered(hash: u64, n: u32) -> u64 {
    hash ^ u64::from_le_bytes(*blake3::hash(&n.to_le_bytes()).as_bytes().first_chunk().expect("thirty-two are more"))
}

/// A program that may stand in a pair.
struct Whole<'c> {
    container: &'c [u8],
    /// What its usual form binds, by its stage; the renderer binds that for its other form too.
    binds: Vec<(Stage, Vec<u8>)>,
    /// The values it hands on (a mesh program) or takes (a pixel program), as the console's program declares them.
    declares: Vec<Value>,
    /// Those a pixel program reads.
    reads: Vec<Value>,
}

/// One half of a pair to make: a mesh or a pixel program with only what is read.
struct Half<'a> {
    hash: u64,
    stage: Stage,
    of: &'a Whole<'a>,
    reads: &'a [Value],
}

impl Half<'_> {
    fn made(&self) -> Result<Made, Missing> {
        let made = || -> Result<Made, String> {
            let container = self.of.container;
            let usual = self.of.binds.iter().find(|b| b.0 == self.stage).ok_or("its usual form is missing")?;
            let native = guarded(|| native(container))?;
            let translate = || if self.stage == Stage::Quad { emit::translate_quad_masked(container) } else { emit::translate(container) };
            let host = handed::with(self.reads.to_vec(), || guarded(|| bound(true, translate).map_err(|e| e.to_string())))?;
            if bindings::written(&host, &native, &[])? != usual.1 {
                return Err("it binds something else than the usual form".to_owned());
            }
            Ok(Made { hash: self.hash, stage: self.stage, bindings: Vec::new(), code: host.dxil, ours: false, form: JOINED })
        };
        made().map_err(|why| Missing { hash: self.hash, stage: Some(self.stage), why: format!("half of a pair: {why}") })
    }
}

/// The pairs that need it, of `large` (mesh programs that hand on too much) and `pixels`: each mesh program once for every set of values read
/// behind it, and each pixel program once.
///
/// Which programs the game puts together stands in its pipelines, and at a first start nobody has seen those. But the game compiles the two
/// of a pair together: the pixel program declares the very values the mesh program hands on. That finds all 85 pairs a list of 99,168 of its
/// pipelines has, and some that never come.
fn pairs<'a>(large: &'a BTreeMap<u64, Whole<'a>>, pixels: &'a HashMap<u64, Whole<'a>>, missing: &mut Vec<Missing>) -> Vec<Half<'a>> {
    let mut by_values: BTreeMap<&[Value], Vec<u64>> = BTreeMap::new();
    pixels.iter().for_each(|(&hash, p)| by_values.entry(&p.declares).or_default().push(hash));
    let (mut out, mut behind) = (Vec::new(), BTreeSet::new());
    for (&hash, of) in large {
        let mut forms = BTreeMap::new();
        for pixel in by_values.get(&of.declares[..]).into_iter().flatten() {
            match guarded(|| handed::columns(of.container, &pixels[pixel].reads).map_err(|e| e.to_string())) {
                Ok(columns) => {
                    forms.entry(columns).or_insert(&pixels[pixel].reads[..]);
                    behind.insert(*pixel);
                }
                Err(why) => missing.push(Missing { hash, stage: Some(Stage::Mesh), why }),
            }
        }
        out.extend(forms.into_values().map(|reads| Half { hash, stage: Stage::Mesh, of, reads }));
    }
    for hash in behind {
        let of = &pixels[&hash];
        out.extend([Stage::Pixel, Stage::Quad].map(|stage| Half { hash, stage, of, reads: &of.reads }));
    }
    out
}

/// Where a program lies in the pack.
#[derive(Clone, Copy)]
struct Entry {
    code: u32,
    at: u64,
    bindings: u32,
    /// The first bytes of a digest of both: whether what a stopped start left is what it wrote.
    mark: [u8; 24],
}

impl Entry {
    fn bytes(&self, (hash, stage, form): (u64, Stage, u8)) -> [u8; ENTRY as usize] {
        let mut out = [0; ENTRY as usize];
        out[..8].copy_from_slice(&hash.to_le_bytes());
        (out[8], out[9]) = (stage as u8, form);
        out[12..16].copy_from_slice(&self.code.to_le_bytes());
        out[16..24].copy_from_slice(&self.at.to_le_bytes());
        out[24..48].copy_from_slice(&self.mark);
        out[48..52].copy_from_slice(&self.bindings.to_le_bytes());
        out
    }

    fn read(row: &[u8; ENTRY as usize]) -> Option<((u64, Stage, u8), Self)> {
        let word = |at: usize| u32::from_le_bytes(*row[at..].first_chunk().expect("inside a row"));
        let long = |at: usize| u64::from_le_bytes(*row[at..].first_chunk().expect("inside a row"));
        let stage = [Stage::Quad, Stage::Vertex, Stage::Pixel, Stage::Compute, Stage::Mesh].into_iter().find(|&s| s as u8 == row[8])?;
        Some(((long(0), stage, row[9]), Self { code: word(12), at: long(16), bindings: word(48), mark: *row[24..].first_chunk().expect("inside a row") }))
    }
}

fn mark(bindings: &[u8], code: &[u8]) -> [u8; 24] {
    let mut digest = blake3::Hasher::new();
    digest.update(bindings).update(code);
    *digest.finalize().as_bytes().first_chunk().expect("thirty-two are more")
}

/// The pack as it grows: the programs behind a list that is written last, and beside it the rows of that list as they come (`journal`), so that
/// another start goes on behind the last program that is whole.
struct Pack {
    path: PathBuf,
    file: File,
    journal: File,
    at: u64,
    list: BTreeMap<(u64, Stage, u8), Entry>,
}

impl Pack {
    fn open(work: &Path, card: Card) -> std::io::Result<Self> {
        let open = |path: &Path| File::options().read(true).write(true).create(true).truncate(false).open(path);
        let path = work.join(format!("programs-{card}"));
        let (mut file, mut journal) = (open(&path)?, open(&work.join(format!("list-{card}")))?);
        let mut rows = Vec::new();
        journal.read_to_end(&mut rows)?;
        let len = file.metadata()?.len();
        let (mut at, mut whole, mut list) = (HEAD + ENTRY * ROOM, 0, BTreeMap::new());
        file.seek(SeekFrom::Start(at.min(len)))?;
        let mut bytes = Vec::new();
        for row in rows.as_chunks::<{ ENTRY as usize }>().0 {
            let Some((key, entry)) = Entry::read(row) else { break };
            let size = u64::from(entry.bindings) + u64::from(entry.code);
            if entry.at != at || at + size > len {
                break;
            }
            bytes.resize(size as usize, 0);
            file.read_exact(&mut bytes)?;
            let (bindings, code) = bytes.split_at(entry.bindings as usize);
            if mark(bindings, code) != entry.mark {
                break;
            }
            (at, whole) = (at + size, whole + ENTRY);
            // (Pairs are made again: they are numbered in one go.)
            if key.2 == USUAL {
                list.insert(key, entry);
            }
        }
        file.set_len(at)?;
        journal.set_len(whole)?;
        file.seek(SeekFrom::Start(at))?;
        journal.seek(SeekFrom::Start(whole))?;
        Ok(Self { path, file, journal, at, list })
    }

    /// What was made of program `hash` before, if all of it was.
    fn kept(&mut self, hash: u64) -> std::io::Result<Option<Vec<Made>>> {
        let of = |stage| self.list.get(&(hash, stage, USUAL)).map(|e| (stage, *e));
        let alone = [Stage::Vertex, Stage::Compute, Stage::Mesh].into_iter().find_map(of);
        let there: Vec<_> = match (alone, of(Stage::Pixel), of(Stage::Quad)) {
            (Some(one), ..) => vec![one],
            (None, Some(pixel), Some(quad)) => vec![pixel, quad],
            _ => return Ok(None),
        };
        let mut out = Vec::new();
        for (stage, entry) in there {
            let mut bindings = vec![0; entry.bindings as usize];
            let mut code = vec![0; entry.code as usize];
            self.file.seek(SeekFrom::Start(entry.at))?;
            self.file.read_exact(&mut bindings)?;
            self.file.read_exact(&mut code)?;
            let ours = stage != Stage::Quad && ours::has(hash);
            out.push(Made { hash, stage, bindings, code, ours, form: USUAL });
        }
        self.file.seek(SeekFrom::Start(self.at))?;
        Ok(Some(out))
    }

    fn put(&mut self, hash: u64, m: &Made) -> std::io::Result<()> {
        if self.list.len() as u64 == ROOM {
            return Err(std::io::Error::other("more programs than its list has room for"));
        }
        let entry = Entry { code: m.code.len() as u32, at: self.at, bindings: m.bindings.len() as u32, mark: mark(&m.bindings, &m.code) };
        let key = (hash, m.stage, m.form);
        self.file.write_all(&m.bindings)?;
        self.file.write_all(&m.code)?;
        self.journal.write_all(&entry.bytes(key))?;
        self.list.insert(key, entry);
        self.at += (m.bindings.len() + m.code.len()) as u64;
        Ok(())
    }

    /// Writes the list and gives the file the name `out`.
    fn finish(mut self, out: &Path) -> std::io::Result<()> {
        let mut head = TAG.to_vec();
        head.extend((self.list.len() as u32).to_le_bytes());
        head.extend([0; 4]);
        self.list.iter().for_each(|(&key, entry)| head.extend(entry.bytes(key)));
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&head)?;
        self.file.sync_all()?;
        drop(self.file);
        std::fs::rename(&self.path, out)
    }
}

/// What the threads share.
struct State<'c> {
    pack: Pack,
    went: Went,
    failed: Option<std::io::Error>,
    /// How many joined forms each mesh program has so far.
    forms: HashMap<u64, u32>,
    /// The pixel programs, and the mesh programs that hand on too much: for the pairs.
    pixels: HashMap<u64, Whole<'c>>,
    large: BTreeMap<u64, Whole<'c>>,
}

/// Asked for every program before it goes in; what it refuses is missing.
pub type Check<'a> = &'a (dyn Fn(&Made) -> Result<(), String> + Sync);

impl State<'_> {
    fn add(&mut self, made: Result<Made, Missing>, is_kept: bool) {
        let m = match made {
            Ok(_) if self.failed.is_some() => return,
            Ok(m) => m,
            Err(missing) => return self.went.missing.push(missing),
        };
        let mut key = m.hash;
        if m.form == JOINED && m.stage == Stage::Mesh {
            // (Without a gap, whichever could not be made: so the renderer looks for them.)
            let n = self.forms.entry(m.hash).or_default();
            key = numbered(m.hash, *n);
            *n += 1;
        }
        if !is_kept && let Err(e) = self.pack.put(key, &m) {
            self.failed = Some(e);
            return;
        }
        self.went.made[m.stage as usize] += usize::from(m.form == USUAL);
        self.went.joined += usize::from(m.form == JOINED);
        self.went.ours += usize::from(m.ours);
        self.went.kept += usize::from(is_kept);
    }
}

fn checked(made: Result<Made, Missing>, check: Check<'_>) -> Result<Made, Missing> {
    made.and_then(|m| match check(&m) {
        Ok(()) => Ok(m),
        Err(why) => Err(Missing { hash: m.hash, stage: Some(m.stage), why }),
    })
}

/// Runs `one` for every number below `count` on `threads` threads with room for the converter, and tells this thread's `tell` how many are done.
fn each(count: usize, threads: usize, one: &(dyn Fn(usize) + Sync), tell: &dyn Fn(usize)) -> std::io::Result<()> {
    let (next, done) = (AtomicUsize::new(0), AtomicUsize::new(0));
    std::thread::scope(|s| {
        let work = || {
            loop {
                let n = next.fetch_add(1, Relaxed);
                if n >= count {
                    break;
                }
                one(n);
                done.fetch_add(1, Relaxed);
            }
        };
        let mut all = Vec::new();
        for _ in 0..threads.clamp(1, count.max(1)) {
            match std::thread::Builder::new().name("make-pack".into()).stack_size(STACK).spawn_scoped(s, work) {
                Ok(thread) => all.push(thread),
                // (Those there are do it.)
                Err(e) if all.is_empty() => return Err(e),
                Err(_) => break,
            }
        }
        while all.iter().any(|t| !t.is_finished()) {
            std::thread::sleep(Duration::from_millis(50));
            tell(done.load(Relaxed));
        }
        Ok(())
    })
}

/// Makes the pack at `out` from `containers`, each with its [`hash`], on `threads` threads. What it has made stays in the folder `work` (on the
/// same disk as `out`), where another start goes on from it. `tell` hears how much of how much is done, from this thread. The file is
/// there whole or not at all; an error is one of the disk, never of a program.
pub fn make<C: AsRef<[u8]> + Sync>(
    containers: &[(u64, C)],
    card: Card,
    work: &Path,
    out: &Path,
    threads: usize,
    check: Check<'_>,
    tell: &dyn Fn(u64, u64),
) -> Result<Went, String> {
    make_of(containers, card, work, out, threads, check, tell, program)
}

/// [`make`] of the raw forms ([`raw_program`]), each under the program's own hash: a pack to stand beside the other.
pub fn make_raw<C: AsRef<[u8]> + Sync>(
    containers: &[(u64, C)],
    card: Card,
    work: &Path,
    out: &Path,
    threads: usize,
    check: Check<'_>,
    tell: &dyn Fn(u64, u64),
) -> Result<Went, String> {
    make_of(containers, card, work, out, threads, check, tell, raw_program)
}

#[allow(clippy::too_many_arguments)]
fn make_of<C: AsRef<[u8]> + Sync>(
    containers: &[(u64, C)],
    card: Card,
    work: &Path,
    out: &Path,
    threads: usize,
    check: Check<'_>,
    tell: &dyn Fn(u64, u64),
    of_container: fn(u64, &[u8]) -> Vec<Result<Made, Missing>>,
) -> Result<Went, String> {
    set_card(card);
    let of = |e: std::io::Error| format!("{}: {e}", out.display());
    let mut seen = HashSet::new();
    let containers: Vec<(u64, &[u8])> = containers.iter().map(|c| (c.0, c.1.as_ref())).filter(|c| seen.insert(c.0)).collect();
    // (The pairs, which take as long as a few hundred programs.)
    let total = (containers.len() + containers.len() / 50) as u64;
    let pack = Pack::open(work, card).map_err(of)?;
    let state = Mutex::new(State { pack, went: Went::default(), failed: None, forms: HashMap::new(), pixels: HashMap::new(), large: BTreeMap::new() });
    let hold = || state.lock().unwrap_or_else(|e| e.into_inner());

    let program = |n: usize| {
        let (hash, container) = containers[n];
        let kept = {
            let mut state = hold();
            if state.failed.is_some() {
                return;
            }
            state.pack.kept(hash).unwrap_or_else(|e| {
                state.failed = Some(e);
                None
            })
        };
        let is_kept = kept.is_some();
        let made = kept.map_or_else(|| of_container(hash, container).into_iter().map(|m| checked(m, check)).collect(), |kept| kept.into_iter().map(Ok).collect::<Vec<_>>());
        // (Ours are the whole program and stand in no pair that needs this.)
        let good = || made.iter().filter_map(|m| m.as_ref().ok());
        let first = good().next().filter(|m| !m.ours);
        let pixel = first.filter(|m| m.stage == Stage::Pixel);
        let large = first.is_some_and(|m| m.stage == Stage::Mesh) && too_much(container).unwrap_or(false);
        let whole = (large || pixel.is_some()).then(|| {
            let declares = guarded(|| handed::declared(container, large).map_err(|e| e.to_string()))?;
            let reads = pixel.map_or(Ok(Vec::new()), |m| handed::read(&m.code).map_err(|e| e.to_string()))?;
            Ok::<_, String>(Whole { container, binds: good().map(|m| (m.stage, m.bindings.clone())).collect(), declares, reads })
        });
        let mut state = hold();
        match whole {
            Some(Ok(whole)) if large => drop(state.large.insert(hash, whole)),
            Some(Ok(whole)) => drop(state.pixels.insert(hash, whole)),
            _ => {}
        }
        made.into_iter().for_each(|m| state.add(m, is_kept));
    };
    let mut all = each(containers.len(), threads, &program, &|done| tell(done as u64, total));

    if all.is_ok() {
        let (pixels, large) = {
            let mut state = hold();
            (std::mem::take(&mut state.pixels), std::mem::take(&mut state.large))
        };
        let mut missing = Vec::new();
        let halves = pairs(&large, &pixels, &mut missing);
        hold().went.missing.extend(missing);
        let half = |n: usize| {
            let half: &Half<'_> = &halves[n];
            let made = checked(half.made(), check);
            hold().add(made, false);
        };
        let from = containers.len() as u64;
        all = each(halves.len(), threads, &half, &|done| tell(from + (total - from) * done as u64 / halves.len().max(1) as u64, total));
    }

    let State { pack, mut went, failed, .. } = state.into_inner().unwrap_or_else(|e| e.into_inner());
    all.and(failed.map_or(Ok(()), Err)).and_then(|()| pack.finish(out)).map_err(of)?;
    tell(total, total);
    went.missing.sort_by_key(|m| (m.hash, m.stage));
    Ok(went)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CARD: Card = Card { nvidia: true, amd: false, rdna2: false, lanes: 32 };
    const AMDS: Card = Card { nvidia: false, amd: true, rdna2: false, lanes: 64 };
    const RDNA2_CARD: Card = Card { rdna2: true, ..AMDS };

    #[test]
    fn a_kind_of_card_is_one_word() {
        for card in [CARD, AMDS, RDNA2_CARD, Card { nvidia: false, amd: false, rdna2: false, lanes: 16 }] {
            assert_eq!(card.to_string().parse(), Ok(card));
        }
        assert_eq!(RDNA2_CARD.to_string(), "amd-64-rdna2");
        assert_eq!(AMDS.to_string(), "amd-64-later");
        assert_eq!("".parse::<Card>(), Err(()));
        for no in ["matrox-32", "amd-64", "nvidia-32-rdna2", "amd-64-later-rdna2"] {
            assert_eq!(no.parse::<Card>(), Err(()), "{no}");
        }
    }

    #[test]
    fn the_cards_of_the_older_kind_are_known() {
        // (RX 6950 XT 0x73a5/0x73af, 6750 XT, 6600, 6650 XT, 6500; then RX 7900 XTX, 7600M XT, 9070 XT, 9060 XT.)
        assert_eq!(
            [0x73a5, 0x73af, 0x73df, 0x73ff, 0x73ef, 0x743f, 0x744c, 0x73f0, 0x7550, 0x7590].map(is_rdna2),
            [true, true, true, true, true, true, false, false, false, false]
        );
    }

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let at = std::env::temp_dir().join(format!("darner-pack-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&at);
            std::fs::create_dir_all(&at).unwrap();
            Self(at)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn one(hash: u64, stage: Stage, code: &[u8]) -> Made {
        Made { hash, stage, bindings: vec![7; 5], code: code.to_vec(), ours: false, form: USUAL }
    }

    #[test]
    fn what_is_no_program_is_missing_and_the_pack_is_still_made() {
        let at = Folder::new("missing");
        let out = at.0.join("render.pack");
        let told = std::cell::Cell::new((0, 0));
        let containers = [(1, b"no container"), (2, b"no container"), (1, b"no container")];
        let went = make(&containers, CARD, &at.0, &out, 2, &|_| Ok(()), &|done, total| told.set((done, total))).unwrap();
        assert_eq!(went.missing.iter().map(|m| m.hash).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(told.get(), (2, 2));
        let pack = std::fs::read(&out).unwrap();
        assert_eq!((&pack[..8], &pack[8..16]), (&TAG[..], &[0; 8][..]));
    }

    #[test]
    fn a_stopped_pack_goes_on_behind_the_last_whole_program() {
        let at = Folder::new("stopped");
        let mut pack = Pack::open(&at.0, CARD).unwrap();
        for m in [one(3, Stage::Compute, b"three"), one(4, Stage::Pixel, b"four"), one(4, Stage::Quad, b"four, masked"), one(5, Stage::Pixel, b"five"), one(6, Stage::Mesh, b"six")] {
            pack.put(m.hash, &m).unwrap();
        }
        pack.put(99, &Made { form: JOINED, ..one(6, Stage::Mesh, b"a pair") }).unwrap();
        let (path, end) = (pack.path.clone(), pack.at);
        drop(pack);
        // Half a row more, as a stop in the middle leaves it; and nothing of it is lost.
        std::fs::File::options().append(true).open(at.0.join("list-nvidia-32")).unwrap().write_all(&[1; 20]).unwrap();
        let mut pack = Pack::open(&at.0, CARD).unwrap();
        assert_eq!((pack.at, pack.list.len()), (end, 5));
        assert_eq!(pack.kept(3).unwrap().unwrap()[0].code, b"three");
        assert_eq!(pack.kept(4).unwrap().unwrap().iter().map(|m| m.stage).collect::<Vec<_>>(), [Stage::Pixel, Stage::Quad]);
        // One form of two, and none.
        assert!(pack.kept(5).unwrap().is_none() && pack.kept(7).unwrap().is_none());
        drop(pack);
        // The last bytes did not reach the disk: what lies before them stays.
        std::fs::File::options().write(true).open(&path).unwrap().set_len(end - 8).unwrap();
        assert_eq!(Pack::open(&at.0, CARD).unwrap().list.len(), 5);
        // The second program is damaged: the first stays.
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[(HEAD + ENTRY * ROOM) as usize + 12] ^= 1;
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(Pack::open(&at.0, CARD).unwrap().list.len(), 1);
        // Another kind of card begins anew.
        assert!(Pack::open(&at.0, AMDS).unwrap().list.is_empty());
        assert!(Pack::open(&at.0, RDNA2_CARD).unwrap().list.is_empty());
    }

    #[test]
    fn the_list_is_sorted_and_names_every_program() {
        let at = Folder::new("list");
        let mut pack = Pack::open(&at.0, CARD).unwrap();
        for m in [one(9, Stage::Mesh, b"nine"), one(2, Stage::Pixel, b"two"), one(2, Stage::Quad, b"two, masked")] {
            pack.put(m.hash, &m).unwrap();
        }
        let out = at.0.join("render.pack");
        pack.finish(&out).unwrap();
        let bytes = std::fs::read(&out).unwrap();
        let rows = bytes[HEAD as usize..].as_chunks::<{ ENTRY as usize }>().0[..3].iter().map(|r| Entry::read(r).unwrap()).collect::<Vec<_>>();
        assert_eq!(rows.iter().map(|r| (r.0.0, r.0.1)).collect::<Vec<_>>(), [(2, Stage::Quad), (2, Stage::Pixel), (9, Stage::Mesh)]);
        let of = |e: &Entry| bytes[(e.at + u64::from(e.bindings)) as usize..][..e.code as usize].to_vec();
        assert_eq!(rows.iter().map(|r| of(&r.1)).collect::<Vec<_>>(), [&b"two, masked"[..], b"two", b"nine"]);
    }

    #[test]
    fn a_program_without_a_raw_form_gets_none() {
        assert!(raw_program(1, b"no container").iter().all(|m| m.as_ref().is_err_and(|m| m.why == "it has no raw form")));
        // The four that are translated, and the one of ours, with other code in each of its forms.
        let all = [0xfd83_93c7_f4e0_e3da, 0x0494_59e0_c78e_0d50, 0x1127_6d0c_8bbe_180a, 0x03e3_e267_83a5_799b, 0xf0c9_1b4d_2578_f5bf];
        assert!(all.into_iter().all(has_raw) && !has_raw(1));
        assert!(ours::raw_differs(all[4]));
    }

    /// All of ours name structures that can be read, and say what they bind.
    #[test]
    fn our_own_programs_are_whole() {
        assert!(ours::all(), "one of ours cannot be read");
    }

    static CARD_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn amd_wave64_card_configures_rdna2_safety_and_disables_lean_by_default() {
        let _guard = CARD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_card(RDNA2_CARD);
        assert!(!emit::lean(), "amd-64-rdna2 must keep lean OFF by default (matching upstream 667a533f)");
        assert!(emit::host_amd());
        assert_eq!(emit::radeon(), Some(emit::Radeon::Rdna2));
        assert!(!emit::host_nvidia());
        assert!(!emit::host_uses_wave32(), "amd-64-rdna2 must not report wave32");
        assert_eq!(emit::host_max_wave(), 64);
        assert!(emit::heap_first_lane_enabled(), "amd-64-rdna2 must enable heap_first_lane");
        assert!(emit::coherent_views_enabled(), "amd-64-rdna2 must enable coherent_views");
        assert!(emit::bvh_fences_enabled(), "amd-64-rdna2 must enable bvh_fences");
        assert!(emit::plain_ints_enabled(), "amd-64-rdna2 must enable plain_ints");
        assert!(emit::both_ballot_words_enabled(), "amd-64-rdna2 must enable both_ballot_words");
        assert!(emit::amd_safe_opt_enabled(), "amd-64-rdna2 must enable DARNER_AMD_SAFE_OPT by default");
        assert!(emit::amd_wave7_opt_enabled(), "amd-64-rdna2 must enable DARNER_AMD_WAVE7_OPT by default");
        assert!(emit::amd_early_depth_enabled(), "amd-64-rdna2 must enable DARNER_AMD_EARLY_DEPTH by default");
        assert!(emit::amd_fold_mesh_enabled(), "amd-64-rdna2 must enable DARNER_AMD_FOLD_MESH by default");
        assert_eq!(emit::amd_fold_mesh_threshold(), Some(64), "amd-64-rdna2 folds high-VGPR (>64) MS to 64 threads");
        assert_eq!(emit::coherent_views_mode(), emit::CoherentViews::PerUav, "Wave 16: amd-64-rdna2 defaults to PerUav coherent_views");
        assert_eq!(emit::amd_exact_cs_mode(), emit::AmdExactCsMode::Surgical, "Wave 16: amd-64-rdna2 defaults to Surgical exact CS");
        assert!(emit::amd_exact_cs_enabled(), "amd-64-rdna2 must enable DARNER_AMD_EXACT_CS by default");
        assert_eq!(
            emit::amd_exact_draw_mode(),
            emit::AmdExactDrawMode::Off,
            "Wave 16: amd-64-rdna2 defaults exact draw to Off (1-op legacyF32ToF16 + med3_fast, zero LLVM 0x1f flags)"
        );
        assert!(
            ours::of(0xf0c9_1b4d_2578_f5bf, HwStage::Cs)
                .expect("f0c91b4d2578f5bf OURS")
                .has_registers(),
            "amd-64-rdna2 enables .tabled root-sig registers on OURS (backed by put_own heap fallback)"
        );
        assert!(
            ours::has(0x34fb_51b8_a031_2e82)
                && ours::of(0x34fb_51b8_a031_2e82, HwStage::Cs)
                    .expect("34fb51b8a0312e82 OURS")
                    .has_registers(),
            "amd-64-rdna2 ships tabled OURS (light_nearby.hlsli, 8-frame leaf hold + neighbor fallback) for 34fb51b8a0312e82"
        );
        assert!(
            ours::has(0x926c_46ba_b3b8_6bd6),
            "amd-64-rdna2 ships multi-column WaveSize(32) OURS for WATER_COLUMNS (926c46bab3b86bd6) by default"
        );
        set_card(AMDS);
        assert!(!emit::lean(), "amd-64-later keeps lean OFF by default");
        assert_eq!(emit::radeon(), Some(emit::Radeon::Later));
        assert_eq!(emit::coherent_views_mode(), emit::CoherentViews::PerUav, "amd-64-later keeps PerUav coherent_views");
        assert_eq!(emit::amd_exact_cs_mode(), emit::AmdExactCsMode::Surgical, "Wave 16: amd-64-later defaults to Surgical exact CS");
        assert_eq!(emit::amd_exact_draw_mode(), emit::AmdExactDrawMode::Off, "amd-64-later keeps exact draw OFF");
        let other = Card { nvidia: false, amd: false, rdna2: false, lanes: 32 };
        set_card(other);
        assert!(!emit::lean(), "non-NVIDIA/non-AMD fallback stays non-lean");
        assert_eq!(emit::radeon(), None);
        assert!(!emit::heap_first_lane_enabled());
        assert!(!emit::coherent_views_enabled());
        assert!(!emit::bvh_fences_enabled());
        assert!(!emit::plain_ints_enabled());
        assert!(!emit::both_ballot_words_enabled());
        assert!(!emit::amd_exact_cs_enabled(), "nvidia-32 keeps fast FP on CS");
        assert_eq!(emit::amd_exact_draw_mode(), emit::AmdExactDrawMode::Off, "non-AMD keeps exact draw OFF");
        assert!(!emit::amd_fold_mesh_enabled(), "non-AMD keeps AMD 64-thread mesh fold OFF");
        set_card(CARD);
        assert!(emit::lean(), "nvidia-32 keeps lean mode");
        assert!(!emit::amd_fold_mesh_enabled(), "nvidia-32 keeps AMD 64-thread mesh fold OFF");
        assert_eq!(emit::amd_exact_draw_mode(), emit::AmdExactDrawMode::Off, "nvidia-32 keeps exact draw OFF");
        assert!(
            ours::of(0xf0c9_1b4d_2578_f5bf, HwStage::Cs)
                .expect("f0c91b4d2578f5bf OURS")
                .has_registers(),
            "nvidia-32 keeps tabled root-sig registers on OURS that provide them"
        );
        assert!(
            ours::has(0x34fb_51b8_a031_2e82)
                && ours::of(0x34fb_51b8_a031_2e82, HwStage::Cs)
                    .expect("34fb51b8a0312e82 OURS")
                    .has_registers(),
            "nvidia-32 also ships tabled OURS for 34fb51b8a0312e82 (Darner-upstream aef59c6)"
        );
        assert_eq!(emit::radeon(), None);
        assert!(emit::host_uses_wave32(), "nvidia-32 keeps wave32");
        assert!(!emit::heap_first_lane_enabled());
        assert!(!emit::coherent_views_enabled());
        assert!(!emit::bvh_fences_enabled());
        assert!(!emit::plain_ints_enabled());
        assert!(!emit::both_ballot_words_enabled());
        assert!(!emit::amd_exact_cs_enabled(), "nvidia-32 keeps fast FP on CS");
        assert!(
            !ours::has(0x0873_f80d_d84a_3c5c),
            "nvidia-32 keeps translated RT ray shaders via TRANSLATED"
        );
    }

    /// Live retail validation (runs when `SOLSTICE_TEST_SHADERS_BIN` and Windows SDK
    /// `dxil.dll` are present): proves `amd-64-rdna2` (Wave 5L: `667a533f` + `959e7db3` + `2fd59515` +
    /// Hustler Beta 6 `look_at_both_ballot_words`) translates & validates key retail shaders (CS
    /// `39f0e9aeb156a61c`, `3e28ebd6128bd351`, `1f1fbd86759b3da2`, `06cf47dbd76827cd`, hair-shadow
    /// `IDLE_READS` `2889c21328c69e58` & `888af37a584acf98`, `TEXTURED_EIGHT` `c5d4ff74b695d1f2`,
    /// plus pixel shaders with kills & uniform heap handles) with zero Microsoft `dxil.dll` refusals.
    #[test]
    fn amd_wave64_validates_target_retail_shaders_with_dxil_dll() {
        let _guard = CARD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(path_env) = std::env::var_os("SOLSTICE_TEST_SHADERS_BIN") else { return };
        let Ok(data) = std::fs::read(&path_env) else { return };
        let Some(dxil_path) = darner_shader::emit::validator::Validator::default_path() else { return };
        let mut validator = darner_shader::emit::validator::Validator::load(Some(&dxil_path)).expect("load dxil.dll");

        const TARGETS: [u64; 31] = [
            0x39f0_e9ae_b156_a61c, // TwoLoops OFF on RDNA 2
            0x3e28_ebd6_128b_d351, // DECALS_CUT NonUniform on RDNA 2
            0x1f1f_bd86_759b_3da2, // TURNS (projected decals tiles)
            0x2889_c213_28c6_9e58, // IDLE_READS shadow mask builder (whole tiles)
            0x888a_f37a_584a_cf98, // IDLE_READS shadow mask builder (hair only)
            0x06cf_47db_d768_27cd, // idle_lds_reads static sphere emitter
            0xc5d4_ff74_b695_d1f2, // TEXTURED_EIGHT pixel shader (excluded from kills_go_on)
            0xf22a_76fc_b967_ee59, // RT ray-binning
            0x0873_f80d_d84a_3c5c, // RT probe
            0x926c_46ba_b3b8_6bd6, // WATER_COLUMNS + IDLE_READS (translated not OURS)
            0x7188_3e40_620a_567a, // Tempo 0.6.2 few_rays + young_light + FINITE_PRODUCTS
            0x4031_c6c0_5fa7_ec48, // Tempo 0.6.2 young_light + FINITE_PRODUCTS
            0x34fb_51b8_a031_2e82, // Wave 13B tabled OURS (light_nearby.hlsli 8-frame leaf hold) + native translation check
            0x488b_12f5_81b3_7bfc, // FINITE_PRODUCTS RT denoiser
            0x9a33_a94e_2820_9a2f, // FINITE_PRODUCTS + WATER_FALLBACK_LOADS (#720) water reflection resolve
            0x52a8_6f2c_41d1_882b, // ROUNDED_POINT_SAMPLES sun shadow atlas
            0x2620_6188_6907_2a85, // Wave 7A shadow-tile overflow Uncounted fix (Fidelity #10)
            0x4e9b_58cc_637d_9272, // Wave 7A Per-UAV coherent_views classifier
            0x6735_3810_417f_6c19, // Wave 7A Per-UAV coherent_views classifier
            0x35df_f737_5942_8365, // RDNA_DISCARD_PROGRAMS[0]
            0x43fc_2af1_f709_20f1, // RDNA_DISCARD_PROGRAMS[1]
            0x59b1_ba49_4f18_c894, // RDNA_DISCARD_PROGRAMS[2]
            0xb375_6505_5f2f_7d3b, // RDNA_DISCARD_PROGRAMS[3]
            0xc10e_7d95_d826_6d2a, // RDNA_DISCARD_PROGRAMS[4]
            0xf0c9_1b4d_2578_f5bf, // .tabled OURS (Bionov #552 256-frame IGN) + OPT_MORE_HELD
            0xc1ee_e35d_bc50_a9ef, // OPT_MORE_HELD particle CS
            0xa6a6_702e_5c2a_8ba9, // Wave 7B native mesh: ground-cover plants
            0xdf4b_2c77_98c1_4c90, // Wave 7B native mesh: fluttering/touched ground-cover plants
            0x0a2e_a81c_a59d_6510, // Wave 7B native mesh: 1-bone skinned meshes
            0x29f7_805f_fefc_2e63, // Wave 7B native mesh: 4-bone skinned meshes
            0xfd08_d25a_8c75_5b78, // Wave 7B native mesh: 2-UV 1-bone skinned meshes
        ];
        let want: HashSet<u64> = TARGETS.into_iter().collect();

        let mut rest = data.strip_prefix(b"VICPSHD1").expect("VICPSHD1 header");
        let mut blobs: Vec<(u64, &[u8])> = Vec::new();
        let mut extra_ps = 0usize;
        let mut extra_depth_ps = 0usize;
        let mut extra_ms = 0usize;
        while let Some((len, behind)) = rest.split_first_chunk::<4>() {
            let Some((one, behind)) = behind.split_at_checked(u32::from_le_bytes(*len) as usize) else { break };
            let h = hash(one);
            if want.contains(&h) {
                blobs.push((h, one));
            } else if extra_depth_ps < 8
                && native(one).is_ok_and(|n| {
                    matches!(n.io, darner_shader::native::StageIo::Ps { cb_shader_mask: 0, .. })
                })
            {
                // Exercise depth-only shadow-cascade pixel shaders (excluded from DARNER_KILLS_GO_ON).
                blobs.push((h, one));
                extra_depth_ps += 1;
            } else if extra_ps < 16 && native(one).is_ok_and(|n| n.stage == HwStage::Ps) {
                // Exercise real retail pixel shaders through `DARNER_KILLS_GO_ON`,
                // `DARNER_AMD_SAFE_OPT`, `look_at_both_ballot_words`, and post-opt `views_of_the_first_lane`.
                blobs.push((h, one));
                extra_ps += 1;
            } else if extra_ms < 8 && native(one).is_ok_and(|n| n.stage == HwStage::Ms) {
                // Exercise real retail mesh shaders through unconditional `max_vertices/max_primitives <= threads`.
                blobs.push((h, one));
                extra_ms += 1;
            }
            rest = behind;
        }
        assert!(blobs.len() >= 45, "expected target + retail PS/depth-PS/MS containers in created-shaders.bin, found {}", blobs.len());

        set_card(RDNA2_CARD);
        let mut validated = 0usize;
        for (h, blob) in blobs {
            for res in program(h, blob) {
                let mut made = res.unwrap_or_else(|m| panic!("amd-64-rdna2 failed {h:016x} {:?}: {}", m.stage, m.why));
                if h == 0x34fb_51b8_a031_2e82 {
                    assert!(
                        made.ours,
                        "34fb51b8a0312e82 must ship tabled OURS (light_nearby.hlsli, Darner-upstream aef59c6)"
                    );
                }
                if h == 0x926c_46ba_b3b8_6bd6 {
                    assert!(made.ours, "926c46bab3b86bd6 must ship multi-column WaveSize(32) OURS by default");
                    let prev_wc = ours::TEST_WATER_COLUMNS_OURS.replace(Some(false));
                    let mut tr = program(h, blob).pop().unwrap().unwrap_or_else(|m| panic!("926c46ba opt-out: {}", m.why));
                    ours::TEST_WATER_COLUMNS_OURS.set(prev_wc);
                    assert!(!tr.ours, "DARNER_WATER_COLUMNS_OURS=0 must fall back to translated WATER_COLUMNS DXIL");
                    validator
                        .validate(&mut tr.code)
                        .unwrap_or_else(|e| panic!("dxil.dll refused WATER_COLUMNS opt-out fallback: {e}"));
                }
                validator
                    .validate(&mut made.code)
                    .unwrap_or_else(|e| panic!("dxil.dll refused {h:016x} {:?}: {e}", made.stage));
                if h == 0x9a33_a94e_2820_9a2f {
                    // Also verify heap-mode (with_tables=false) translation of WATER_FALLBACK_LOADS validates cleanly.
                    let mut heap = darner_shader::emit::with_tables(false, || {
                        darner_shader::emit::translate(blob)
                    })
                    .expect("heap-mode translate 9a33a94e28209a2f");
                    validator
                        .validate(&mut heap.dxil)
                        .unwrap_or_else(|e| panic!("dxil.dll refused heap-mode 9a33a94e28209a2f: {e}"));
                }
                validated += 1;
            }
            if h == 0xf0c9_1b4d_2578_f5bf {
                // Also validate the `.raw` / `.tabled.raw` compiled form of f0c91b4d2578f5bf after Bionov PR #552.
                for res in raw_program(h, blob) {
                    let mut made = res.unwrap_or_else(|m| panic!("amd-64-rdna2 raw failed {h:016x}: {}", m.why));
                    validator
                        .validate(&mut made.code)
                        .unwrap_or_else(|e| panic!("dxil.dll refused raw {h:016x}: {e}"));
                    validated += 1;
                }
            }
        }
        set_card(CARD);
        assert!(validated >= 65, "expected >=65 validated shader outputs, got {validated}");
        eprintln!("amd-64-rdna2 Wave 7B live dxil.dll PASS: {validated} retail shader outputs validated (0 refused)");
    }

    /// Wave 7B: verifies all 5 bit-exact native HLSL mesh shaders (`shaders/native/*.mesh.hlsl`)
    /// match our `amd-64-rdna2` (and `nvidia-32`) `VSH5` binding digests, output interfaces, and
    /// declared registers, validate live with Microsoft `dxil.dll 1.8.2502.11`, and fall back
    /// cleanly to translated DXIL with identical bindings when `DARNER_NATIVE_MESHES=0`.
    #[test]
    fn wave7b_native_mesh_shaders_match_amd_rdna2_bindings_and_validate_with_dxil_dll() {
        let _guard = CARD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(path_env) = std::env::var_os("SOLSTICE_TEST_SHADERS_BIN") else { return };
        let Ok(data) = std::fs::read(&path_env) else { return };
        let Some(dxil_path) = darner_shader::emit::validator::Validator::default_path() else { return };
        let mut validator = darner_shader::emit::validator::Validator::load(Some(&dxil_path)).expect("load dxil.dll");

        const NATIVE_MESHES: [u64; 5] = [
            0xa6a6_702e_5c2a_8ba9,
            0xdf4b_2c77_98c1_4c90,
            0x0a2e_a81c_a59d_6510,
            0x29f7_805f_fefc_2e63,
            0xfd08_d25a_8c75_5b78,
        ];
        let want: HashSet<u64> = NATIVE_MESHES.into_iter().collect();
        let mut rest = data.strip_prefix(b"VICPSHD1").expect("VICPSHD1");
        let mut found: HashMap<u64, &[u8]> = HashMap::new();
        while let Some((len, behind)) = rest.split_first_chunk::<4>() {
            let Some((one, behind)) = behind.split_at_checked(u32::from_le_bytes(*len) as usize) else { break };
            let h = hash(one);
            if want.contains(&h) {
                found.insert(h, one);
            }
            rest = behind;
        }
        assert_eq!(found.len(), 5, "all 5 native mesh containers must exist in created-shaders.bin");

        let prev = ours::TEST_NATIVE_MESHES.replace(Some(true));
        let mut misses: Vec<String> = Vec::new();
        // Legacy space2 BINDS digest verification runs under DARNER_UNIFIED_BINDLESS=0.
        emit::with_unified_bindless(false, || {
        for card in [RDNA2_CARD, CARD] {
            set_card(card);
            for &h in &NATIVE_MESHES {
                let blob = found[&h];
                ours::TEST_NATIVE_MESHES.set(Some(true));
                let mut res = program(h, blob);
                assert_eq!(res.len(), 1);
                let mut made_native = res.pop().unwrap().unwrap_or_else(|m| panic!("{card} {h:016x}: {}", m.why));
                let digest = ours::binds(&made_native.bindings);
                eprintln!("[wave7b-native] {card} {h:016x}: binds={digest} ours={} bytes={}", made_native.ours, made_native.code.len());
                if !made_native.ours {
                    misses.push(format!("{card} {h:016x} binds={digest}"));
                    continue;
                }
                validator
                    .validate(&mut made_native.code)
                    .unwrap_or_else(|e| panic!("dxil.dll refused native mesh {card} {h:016x}: {e}"));

                // Opt-out (`DARNER_NATIVE_MESHES=0`) falls back to translated DXIL with identical VSH5 bindings.
                ours::TEST_NATIVE_MESHES.set(Some(false));
                let mut res_off = program(h, blob);
                let mut made_tr = res_off.pop().unwrap().unwrap_or_else(|m| panic!("{card} off {h:016x}: {}", m.why));
                assert!(!made_tr.ours, "DARNER_NATIVE_MESHES=0 must fall back to translated DXIL");
                assert_eq!(made_tr.bindings, made_native.bindings, "native mesh and translation must have identical VSH5 bindings");
                assert_ne!(made_tr.code, made_native.code, "native HLSL DXIL must differ from translated DXIL");
                validator
                    .validate(&mut made_tr.code)
                    .unwrap_or_else(|e| panic!("dxil.dll refused fallback mesh {card} {h:016x}: {e}"));
            }
        }
        });
        ours::TEST_NATIVE_MESHES.set(prev);
        set_card(CARD);
        assert!(misses.is_empty(), "native meshes missed:\n{}", misses.join("\n"));
    }

    /// Wave 7C Deliverable 1: verifies all 8 RT sun-shadow compute shaders (`sun_block.hlsli`,
    /// `-DLARP_SUN_BLOCK=1`) compile cleanly, differ from their unpatched `DARNER_SUN_BLOCK=0`
    /// fallback, preserve identical `VSH5` bindings, and pass live Microsoft `dxil.dll 1.8.2502.11`.
    #[test]
    fn wave7c_sun_block_compute_shaders_validate_and_opt_out_cleanly() {
        let _guard = CARD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(path_env) = std::env::var_os("SOLSTICE_TEST_SHADERS_BIN") else { return };
        let Ok(data) = std::fs::read(&path_env) else { return };
        let Some(dxil_path) = darner_shader::emit::validator::Validator::default_path() else { return };
        let mut validator = darner_shader::emit::validator::Validator::load(Some(&dxil_path)).expect("load dxil.dll");

        const SUN_SHADOWS: [u64; 8] = [
            0x1250_dc06_56b3_c091,
            0x43ce_3255_529b_200a,
            0x534b_3645_dd34_4ab2,
            0x8137_8347_8ebb_80e6,
            0x8816_46f6_29ed_5b13,
            0xb1e1_f8b5_8b12_a8bb,
            0xe9c3_9e7e_fe3c_508d,
            0xfb51_5ca9_5d69_4c18,
        ];
        let want: HashSet<u64> = SUN_SHADOWS.into_iter().collect();
        let mut rest = data.strip_prefix(b"VICPSHD1").expect("VICPSHD1");
        let mut found: HashMap<u64, &[u8]> = HashMap::new();
        while let Some((len, behind)) = rest.split_first_chunk::<4>() {
            let Some((one, behind)) = behind.split_at_checked(u32::from_le_bytes(*len) as usize) else { break };
            let h = hash(one);
            if want.contains(&h) {
                found.insert(h, one);
            }
            rest = behind;
        }
        assert_eq!(found.len(), 8, "all 8 sun-shadow compute containers must exist in created-shaders.bin");

        let prev = ours::TEST_SUN_BLOCK.replace(Some(true));
        set_card(RDNA2_CARD);
        for &h in &SUN_SHADOWS {
            let blob = found[&h];
            ours::TEST_SUN_BLOCK.set(Some(true));
            let mut res_on = program(h, blob);
            assert_eq!(res_on.len(), 1);
            let mut made_on = res_on.pop().unwrap().unwrap_or_else(|m| panic!("sun_block on {h:016x}: {}", m.why));
            assert!(made_on.ours, "sun-shadow {h:016x} must use OURS");
            validator
                .validate(&mut made_on.code)
                .unwrap_or_else(|e| panic!("dxil.dll refused sun_block ON {h:016x}: {e}"));

            ours::TEST_SUN_BLOCK.set(Some(false));
            let mut res_off = program(h, blob);
            assert_eq!(res_off.len(), 1);
            let mut made_off = res_off.pop().unwrap().unwrap_or_else(|m| panic!("sun_block off {h:016x}: {}", m.why));
            assert!(made_off.ours, "sun-shadow opt-out {h:016x} must still use OURS");
            assert_eq!(made_on.bindings, made_off.bindings, "sun_block ON/OFF bindings must match for {h:016x}");
            assert_ne!(made_on.code, made_off.code, "sun_block ON/OFF DXIL must differ for {h:016x}");
            validator
                .validate(&mut made_off.code)
                .unwrap_or_else(|e| panic!("dxil.dll refused sun_block OFF {h:016x}: {e}"));
            eprintln!("[wave7c-sun-block] {h:016x}: on={} B, off={} B (dxil.dll PASS)", made_on.code.len(), made_off.code.len());
        }
        ours::TEST_SUN_BLOCK.set(prev);
        set_card(CARD);
    }

    /// Wave 7C Deliverable 2: verifies all 3 paired native G-buffer pixel shaders
    /// (`shaders/native/*.pixel.hlsl`) match `amd-64-rdna2` and `nvidia-32` `VSH5` binding digests,
    /// `PSV0` input+output interfaces, and declared register subsets, keep `Stage::Quad` translated,
    /// validate live with Microsoft `dxil.dll 1.8.2502.11`, and fall back cleanly when
    /// `DARNER_NATIVE_PIXELS=0`.
    #[test]
    fn wave7c_native_pixel_shaders_match_bindings_and_validate_with_dxil_dll() {
        let _guard = CARD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(path_env) = std::env::var_os("SOLSTICE_TEST_SHADERS_BIN") else { return };
        let Ok(data) = std::fs::read(&path_env) else { return };
        let Some(dxil_path) = darner_shader::emit::validator::Validator::default_path() else { return };
        let mut validator = darner_shader::emit::validator::Validator::load(Some(&dxil_path)).expect("load dxil.dll");

        const NATIVE_PIXELS: [u64; 3] = [
            0xd9fc_b8a4_425f_c59b,
            0x19ac_d330_dacc_8f32,
            0x2af1_5279_e972_b948,
        ];
        let want: HashSet<u64> = NATIVE_PIXELS.into_iter().collect();
        let mut rest = data.strip_prefix(b"VICPSHD1").expect("VICPSHD1");
        let mut found: HashMap<u64, &[u8]> = HashMap::new();
        while let Some((len, behind)) = rest.split_first_chunk::<4>() {
            let Some((one, behind)) = behind.split_at_checked(u32::from_le_bytes(*len) as usize) else { break };
            let h = hash(one);
            if want.contains(&h) {
                found.insert(h, one);
            }
            rest = behind;
        }
        assert_eq!(found.len(), 3, "all 3 native pixel containers must exist in created-shaders.bin");

        let prev = ours::TEST_NATIVE_PIXELS.replace(Some(true));
        let mut misses: Vec<String> = Vec::new();
        // Legacy space2 BINDS digest verification runs under DARNER_UNIFIED_BINDLESS=0.
        emit::with_unified_bindless(false, || {
        for card in [RDNA2_CARD, CARD] {
            set_card(card);
            for &h in &NATIVE_PIXELS {
                let blob = found[&h];
                ours::TEST_NATIVE_PIXELS.set(Some(true));
                let res = program(h, blob);
                assert_eq!(res.len(), 2, "pixel container must emit Pixel + Quad");
                let mut iter = res.into_iter();
                let mut made_pixel = iter.next().unwrap().unwrap_or_else(|m| panic!("{card} {h:016x} Pixel: {}", m.why));
                let mut made_quad = iter.next().unwrap().unwrap_or_else(|m| panic!("{card} {h:016x} Quad: {}", m.why));
                assert_eq!(made_pixel.stage, Stage::Pixel);
                assert_eq!(made_quad.stage, Stage::Quad);
                assert!(!made_quad.ours, "Stage::Quad must stay translated for {card} {h:016x}");
                validator
                    .validate(&mut made_quad.code)
                    .unwrap_or_else(|e| panic!("dxil.dll refused Quad {card} {h:016x}: {e}"));

                let digest = ours::binds(&made_pixel.bindings);
                eprintln!("[wave7c-native-ps] {card} {h:016x}: binds={digest} ours={} bytes={}", made_pixel.ours, made_pixel.code.len());
                if !made_pixel.ours {
                    misses.push(format!("{card} {h:016x} binds={digest}"));
                    continue;
                }
                validator
                    .validate(&mut made_pixel.code)
                    .unwrap_or_else(|e| panic!("dxil.dll refused native pixel {card} {h:016x}: {e}"));

                // Opt-out (`DARNER_NATIVE_PIXELS=0`) falls back to translated DXIL with identical VSH5 bindings.
                ours::TEST_NATIVE_PIXELS.set(Some(false));
                let mut made_tr = program(h, blob)
                    .into_iter()
                    .next()
                    .unwrap()
                    .unwrap_or_else(|m| panic!("{card} off {h:016x}: {}", m.why));
                assert!(!made_tr.ours, "DARNER_NATIVE_PIXELS=0 must fall back to translated DXIL");
                assert_eq!(made_tr.bindings, made_pixel.bindings, "native pixel and translation must have identical VSH5 bindings");
                assert_ne!(made_tr.code, made_pixel.code, "native HLSL DXIL must differ from translated DXIL");
                validator
                    .validate(&mut made_tr.code)
                    .unwrap_or_else(|e| panic!("dxil.dll refused fallback pixel {card} {h:016x}: {e}"));
            }
        }
        });
        ours::TEST_NATIVE_PIXELS.set(prev);
        set_card(CARD);
        assert!(misses.is_empty(), "native pixels missed:\n{}", misses.join("\n"));
    }

    /// Parse `VSH5` fields needed to assert promoted-sidecar ABI invariants cleanly in tests.
    fn parse_vsh5_summary(data: &[u8]) -> (Vec<[u32; 4]>, Vec<u8>, Vec<u8>, Vec<[u32; 3]>, Vec<[u32; 4]>, Vec<[u32; 4]>, Vec<[u32; 4]>) {
        let mut rest = data.strip_prefix(b"VSH5").expect("VSH5 header");
        rest = &rest[..rest.len() - 32]; // strip trailing 32-byte digest
        let rd_u32 = |r: &mut &[u8]| -> u32 {
            let (w, tail) = r.split_first_chunk::<4>().expect("u32");
            *r = tail;
            u32::from_le_bytes(*w)
        };
        let rd_bytes = |r: &mut &[u8]| -> Vec<u8> {
            let n = rd_u32(r) as usize;
            let (b, tail) = r.split_at(n);
            *r = tail;
            b.to_vec()
        };
        let rd_rows4 = |r: &mut &[u8]| -> Vec<[u32; 4]> {
            let n = rd_u32(r) as usize;
            (0..n).map(|_| [rd_u32(r), rd_u32(r), rd_u32(r), rd_u32(r)]).collect()
        };
        let rd_rows3 = |r: &mut &[u8]| -> Vec<[u32; 3]> {
            let n = rd_u32(r) as usize;
            (0..n).map(|_| [rd_u32(r), rd_u32(r), rd_u32(r)]).collect()
        };
        let rd_rows2 = |r: &mut &[u8]| -> Vec<[u32; 2]> {
            let n = rd_u32(r) as usize;
            (0..n).map(|_| [rd_u32(r), rd_u32(r)]).collect()
        };
        let _stage = rd_u32(&mut rest);
        let _code = rd_bytes(&mut rest);
        let user = rd_rows4(&mut rest);
        let _console_samplers = rd_rows4(&mut rest);
        let n_static = rd_u32(&mut rest) as usize;
        for _ in 0..n_static * 10 {
            let _ = rd_u32(&mut rest);
        }
        let cbvs = rd_bytes(&mut rest);
        let srvs = rd_bytes(&mut rest);
        let _uavs = rd_bytes(&mut rest);
        let n_root_idx = rd_u32(&mut rest) as usize;
        for _ in 0..n_root_idx * 5 {
            let _ = rd_u32(&mut rest);
        }
        let _halves = rd_rows2(&mut rest);
        let _counts = [rd_u32(&mut rest), rd_u32(&mut rest), rd_u32(&mut rest)];
        let _const_reads = rd_rows4(&mut rest);
        let _slot_views = rd_rows2(&mut rest);
        let rooted = rd_rows3(&mut rest);
        let addressed = rd_rows4(&mut rest);
        let t_views = rd_rows4(&mut rest);
        let _shared = rd_u32(&mut rest);
        let _t_samplers = rd_rows4(&mut rest);
        let t_uavs = rd_rows4(&mut rest);
        let _packed = rd_u32(&mut rest);
        let _u_base = rd_u32(&mut rest);
        assert!(rest.is_empty(), "VSH5 trailing bytes: {}", rest.len());
        (user, cbvs, srvs, rooted, addressed, t_views, t_uavs)
    }

    /// Wave 7D Deliverable 1: verifies the 4 `NonUniformResourceIndex`-patched compute shaders
    /// (`recompdev/tequila` `d3dfe1d3`) ship cleanly on `amd-64-rdna2` and pass live `dxil.dll`.
    #[test]
    fn wave7d_nonuniform_compute_fixes_validate_with_dxil_dll() {
        let _guard = CARD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(path_env) = std::env::var_os("SOLSTICE_TEST_SHADERS_BIN") else { return };
        let Ok(data) = std::fs::read(&path_env) else { return };
        let Some(dxil_path) = darner_shader::emit::validator::Validator::default_path() else { return };
        let mut validator = darner_shader::emit::validator::Validator::load(Some(&dxil_path)).expect("load dxil.dll");

        const TARGETS: [u64; 4] = [
            0x08e5_0a38_1bf0_a55d,
            0x0fa0_a1fc_b90a_8d21,
            0xc418_3d3c_bee2_8e8e,
            0xcaf9_6a32_2914_5fa6,
        ];
        let want: HashSet<u64> = TARGETS.into_iter().collect();
        let mut rest = data.strip_prefix(b"VICPSHD1").expect("VICPSHD1");
        let mut found: HashMap<u64, &[u8]> = HashMap::new();
        while let Some((len, behind)) = rest.split_first_chunk::<4>() {
            let Some((one, behind)) = behind.split_at_checked(u32::from_le_bytes(*len) as usize) else { break };
            let h = hash(one);
            if want.contains(&h) {
                found.insert(h, one);
            }
            rest = behind;
        }
        assert_eq!(found.len(), 4, "all 4 NonUniformResourceIndex containers must exist in created-shaders.bin");

        set_card(RDNA2_CARD);
        for &h in &TARGETS {
            let mut res = program(h, found[&h]);
            assert_eq!(res.len(), 1);
            let mut made = res.pop().unwrap().unwrap_or_else(|m| panic!("amd-64-rdna2 {h:016x}: {}", m.why));
            assert!(made.ours, "{h:016x} must ship OURS on amd-64-rdna2");
            validator
                .validate(&mut made.code)
                .unwrap_or_else(|e| panic!("dxil.dll refused NonUniform fix {h:016x}: {e}"));
            eprintln!("[wave7d-nonuniform] {h:016x}: {} B (dxil.dll PASS)", made.code.len());
        }
        set_card(CARD);
    }

    /// Wave 7D Deliverables 2 & 3: verifies all 32 promoted-sidecar Wave 7D shaders
    /// (`tiled_sun_shadow` 2 CS, `tiled_lighting` 3 PS, `gather_classified` 27 CS with `[WaveSize(32)]`)
    /// pass live Microsoft `dxil.dll 1.8.2502.11`, satisfy exact `VSH5` `USER_RAW_SHIFTS` & `ud[3].w == 0`
    /// ABI invariants, keep `Stage::Quad` translated on pixel shaders, and opt out cleanly via
    /// `DARNER_PROMOTED_REPLACES=0`.
    #[test]
    fn wave7d_promoted_replaces_validate_abi_and_dxil_dll() {
        let _guard = CARD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(path_env) = std::env::var_os("SOLSTICE_TEST_SHADERS_BIN") else { return };
        let Ok(data) = std::fs::read(&path_env) else { return };
        let Some(dxil_path) = darner_shader::emit::validator::Validator::default_path() else { return };
        let mut validator = darner_shader::emit::validator::Validator::load(Some(&dxil_path)).expect("load dxil.dll");

        const TILED_SUN_SHADOW: [u64; 2] = [0x65de_113e_23fa_4fdd, 0x804b_342c_b4b9_d1e9];
        const TILED_LIGHTING: [u64; 3] = [0x1cd9_bc63_4417_a981, 0xa9a0_b814_cd93_8ec0, 0x48e7_4d16_cbfa_45e3];
        const GATHER_CLASSIFIED: [u64; 27] = [
            0x0184_869d_6e47_e5fa, 0x037b_a4fa_5aec_bf89, 0x0a4e_ca09_cad1_51c0, 0x26cf_79a8_14c4_a7c8,
            0x2862_e80a_e0bf_bd1f, 0x5d31_643f_fcd8_4085, 0x756f_a3f4_e4b4_e935, 0x84ea_fa50_504b_c9ef,
            0x85f8_e9ab_a7fd_e2a6, 0x87df_9971_1607_dd60, 0x8a7b_6807_6089_f7a8, 0x915e_d81e_a580_a276,
            0x919b_afe0_17d5_9512, 0x9c66_37ef_8c1f_1d96, 0xa764_02b7_1586_13cf, 0xb307_7d23_eaff_71b8,
            0xb493_9788_e50c_1ed7, 0xbba9_0b2f_0ff2_eada, 0xbc6c_a78d_5425_c179, 0xc331_4946_6b53_52ed,
            0xc7fe_ccae_4e01_e454, 0xce30_cb33_0ef3_4306, 0xdb18_772f_ff8e_2c62, 0xdd1a_1a81_67ae_636e,
            0xdf3a_ef23_e6df_0b24, 0xe500_8781_a83e_9e6d, 0xede5_9e0c_382b_d4d9,
        ];

        let want: HashSet<u64> = TILED_SUN_SHADOW
            .into_iter()
            .chain(TILED_LIGHTING)
            .chain(GATHER_CLASSIFIED)
            .collect();
        let mut rest = data.strip_prefix(b"VICPSHD1").expect("VICPSHD1");
        let mut found: HashMap<u64, &[u8]> = HashMap::new();
        while let Some((len, behind)) = rest.split_first_chunk::<4>() {
            let Some((one, behind)) = behind.split_at_checked(u32::from_le_bytes(*len) as usize) else { break };
            let h = hash(one);
            if want.contains(&h) {
                found.insert(h, one);
            }
            rest = behind;
        }
        assert_eq!(found.len(), 32, "all 32 Wave 7D containers must exist in created-shaders.bin (got {})", found.len());

        let prev = ours::TEST_PROMOTED_REPLACES.replace(Some(true));
        set_card(RDNA2_CARD);
        // Legacy space2 promoted-sidecar verification runs under DARNER_UNIFIED_BINDLESS=0.
        emit::with_unified_bindless(false, || {

        // 1. tiled_sun_shadow (2 CS)
        for &h in &TILED_SUN_SHADOW {
            let mut made = program(h, found[&h]).pop().unwrap().unwrap_or_else(|m| panic!("sun_shadow {h:016x}: {}", m.why));
            assert!(made.ours, "tiled_sun_shadow {h:016x} must use OURS");
            let (user, cbvs, srvs, rooted, addressed, t_views, t_uavs) = parse_vsh5_summary(&made.bindings);
            let raw_shifts: Vec<u32> = user.iter().filter(|u| u[2] == 273).map(|u| u[0]).collect();
            assert_eq!(raw_shifts, vec![8], "tiled_sun_shadow {h:016x} must place USER_RAW_SHIFTS uniquely at dword 8");
            assert_eq!(rooted.len(), 6);
            assert_eq!(addressed.len(), 4);
            assert_eq!(t_views.len(), 19);
            assert_eq!(t_uavs.len(), 3);
            for r in 128..=133u8 {
                assert!(cbvs.contains(&r), "{h:016x} missing b{r} in VSH5 cbvs");
            }
            for r in 128..=131u8 {
                assert!(srvs.contains(&r), "{h:016x} missing t{r} in VSH5 srvs");
            }
            validator
                .validate(&mut made.code)
                .unwrap_or_else(|e| panic!("dxil.dll refused tiled_sun_shadow {h:016x}: {e}"));
            eprintln!("[wave7d-sun-shadow] {h:016x}: {} B (shift=8, dxil.dll PASS)", made.code.len());
        }

        // 2. tiled_lighting (3 PS; Stage::Quad stays translated; ud[3].w == 0 invariant!)
        for &h in &TILED_LIGHTING {
            let res = program(h, found[&h]);
            assert_eq!(res.len(), 2);
            let mut iter = res.into_iter();
            let mut made_ps = iter.next().unwrap().unwrap_or_else(|m| panic!("tiled_lighting PS {h:016x}: {}", m.why));
            let mut made_quad = iter.next().unwrap().unwrap_or_else(|m| panic!("tiled_lighting Quad {h:016x}: {}", m.why));
            assert_eq!(made_ps.stage, Stage::Pixel);
            assert_eq!(made_quad.stage, Stage::Quad);
            assert!(made_ps.ours, "tiled_lighting {h:016x} Pixel must use OURS");
            assert!(!made_quad.ours, "tiled_lighting {h:016x} Quad must stay translated");
            let (user, cbvs, srvs, rooted, addressed, t_views, t_uavs) = parse_vsh5_summary(&made_ps.bindings);
            let raw_shifts: Vec<u32> = user.iter().filter(|u| u[2] == 273).map(|u| u[0]).collect();
            assert_eq!(raw_shifts, vec![16], "tiled_lighting {h:016x} must place USER_RAW_SHIFTS uniquely at dword 16");
            // CRITICAL ABI GUARD: dword 15 (ud[3].w) MUST be absent or ZERO (272), NEVER RAW_SHIFTS (273) or QUAD_MASK (271)!
            for u in &user {
                if u[0] == 15 {
                    assert_eq!(u[2], 272, "tiled_lighting {h:016x} dword 15 (ud[3].w) must be ZERO if present, got {u:?}");
                }
            }
            assert_eq!(rooted.len(), 2);
            assert_eq!(addressed.len(), 1);
            assert_eq!(t_views.len(), 15);
            assert!(t_uavs.is_empty());
            assert!(cbvs.contains(&128) && cbvs.contains(&129));
            assert!(srvs.contains(&128) && srvs.contains(&252));
            validator
                .validate(&mut made_ps.code)
                .unwrap_or_else(|e| panic!("dxil.dll refused tiled_lighting PS {h:016x}: {e}"));
            validator
                .validate(&mut made_quad.code)
                .unwrap_or_else(|e| panic!("dxil.dll refused tiled_lighting Quad {h:016x}: {e}"));
            eprintln!("[wave7d-tiled-light] {h:016x}: {} B (shift=16, ud[3].w=0, Quad translated, dxil.dll PASS)", made_ps.code.len());
        }

        // 3. gather_classified (all 27 CS with [WaveSize(32)] locked for RDNA 2 32/32 SIMD!)
        for &h in &GATHER_CLASSIFIED {
            let mut made = program(h, found[&h]).pop().unwrap().unwrap_or_else(|m| panic!("gather_classified {h:016x}: {}", m.why));
            assert!(made.ours, "gather_classified {h:016x} must use OURS");
            let (user, _cbvs, srvs, rooted, addressed, _t_views, t_uavs) = parse_vsh5_summary(&made.bindings);
            let raw_shifts: Vec<u32> = user.iter().filter(|u| u[2] == 273).map(|u| u[0]).collect();
            assert_eq!(raw_shifts, vec![6], "gather_classified {h:016x} must place USER_RAW_SHIFTS uniquely at dword 6");
            assert!(matches!(rooted.len(), 4 | 5));
            assert_eq!(addressed.len(), 4);
            assert_eq!(t_uavs.len(), 10);
            for r in 128..=131u8 {
                assert!(srvs.contains(&r), "{h:016x} missing t{r} in VSH5 srvs");
            }
            // Verify PSV0 min_wave == 32 ([WaveSize(32)]) and threads == [8, 4, 1].
            let c = Container::parse(&made.code).expect("parse DXIL");
            let psv = c.part(FourCC::PSV0).expect("PSV0").data;
            let min_wave = u32::from_le_bytes(psv[20..24].try_into().unwrap());
            let threads = [
                u32::from_le_bytes(psv[4 + 36..4 + 40].try_into().unwrap()),
                u32::from_le_bytes(psv[4 + 40..4 + 44].try_into().unwrap()),
                u32::from_le_bytes(psv[4 + 44..4 + 48].try_into().unwrap()),
            ];
            assert_eq!(min_wave, 32, "gather_classified {h:016x} must declare [WaveSize(32)] for RDNA 2 full-SIMD");
            assert_eq!(threads, [8, 4, 1]);
            validator
                .validate(&mut made.code)
                .unwrap_or_else(|e| panic!("dxil.dll refused gather_classified {h:016x}: {e}"));
        }
        eprintln!("[wave7d-gather-classified] 27/27 CS validated (shift=6, [WaveSize(32)], [8,4,1], 0 dxil.dll refusals)");

        // 4. Opt-out (`DARNER_PROMOTED_REPLACES=0`) falls back cleanly to translated DXIL across all 3 families.
        ours::TEST_PROMOTED_REPLACES.set(Some(false));
        for &h in &[TILED_SUN_SHADOW[0], TILED_LIGHTING[0], GATHER_CLASSIFIED[1]] {
            let mut made = program(h, found[&h]).into_iter().next().unwrap().unwrap_or_else(|m| panic!("opt-out {h:016x}: {}", m.why));
            assert!(!made.ours, "DARNER_PROMOTED_REPLACES=0 must fall back to translated DXIL for {h:016x}");
            validator
                .validate(&mut made.code)
                .unwrap_or_else(|e| panic!("dxil.dll refused opt-out fallback {h:016x}: {e}"));
        }

        // 5. Verify nvidia-32 card compatibility across all 3 families too (including USER_ZERO at dword 15 on tiled_lighting).
        ours::TEST_PROMOTED_REPLACES.set(Some(true));
        set_card(CARD);
        for &h in &[TILED_SUN_SHADOW[0], TILED_LIGHTING[0], TILED_LIGHTING[2], GATHER_CLASSIFIED[1]] {
            let mut made = program(h, found[&h]).into_iter().next().unwrap().unwrap_or_else(|m| panic!("nvidia-32 {h:016x}: {}", m.why));
            assert!(made.ours, "nvidia-32 {h:016x} must use OURS");
            validator
                .validate(&mut made.code)
                .unwrap_or_else(|e| panic!("dxil.dll refused nvidia-32 {h:016x}: {e}"));
        }
        });

        ours::TEST_PROMOTED_REPLACES.set(prev);
        set_card(CARD);
    }

    /// Wave 19B (`CONVERTER = 10`): verifies default `DARNER_UNIFIED_BINDLESS` ON produces ZERO
    /// `space2` descriptor tables and validates cleanly with live `dxil.dll` on retail MS/PS/CS.
    #[test]
    fn wave19b_converter10_unified_bindless_default_on_zero_space2() {
        let _guard = CARD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert!(emit::unified_bindless_enabled(), "CONVERTER = 10 must default DARNER_UNIFIED_BINDLESS ON");
        let Some(path_env) = std::env::var_os("SOLSTICE_TEST_SHADERS_BIN") else { return };
        let Ok(data) = std::fs::read(&path_env) else { return };
        let Some(dxil_path) = darner_shader::emit::validator::Validator::default_path() else { return };
        let mut validator = darner_shader::emit::validator::Validator::load(Some(&dxil_path)).expect("load dxil.dll");

        const TARGETS: [u64; 6] = [
            0xa6a6_702e_5c2a_8ba9, // MS
            0xd9fc_b8a4_425f_c59b, // PS
            0x6697_dff1_5287_e544, // Top-10 FINITE_PRODUCTS CS
            0x39f0_e9ae_b156_a61c, // Top-10 FINITE_PRODUCTS CS
            0x8cb2_7ccf_2d50_c606, // Top-10 FINITE_PRODUCTS CS
            0x5cf0_0dc3_9042_edaf, // Top-10 FINITE_PRODUCTS CS
        ];
        let want: HashSet<u64> = TARGETS.into_iter().collect();
        let mut rest = data.strip_prefix(b"VICPSHD1").expect("VICPSHD1");
        let mut found: HashMap<u64, &[u8]> = HashMap::new();
        while let Some((len, behind)) = rest.split_first_chunk::<4>() {
            let Some((one, behind)) = behind.split_at_checked(u32::from_le_bytes(*len) as usize) else { break };
            let h = hash(one);
            if want.contains(&h) {
                found.insert(h, one);
            }
            rest = behind;
        }
        set_card(RDNA2_CARD);
        for &h in &TARGETS {
            let Some(&blob) = found.get(&h) else { continue };
            for res in program(h, blob) {
                let mut made = res.unwrap_or_else(|m| panic!("CONVERTER=10 {h:016x}: {}", m.why));
                let (_u, _cbvs, _srvs, _rooted, _addr, t_views, t_uavs) = parse_vsh5_summary(&made.bindings);
                assert!(t_views.is_empty(), "CONVERTER=10 {h:016x} {:?} must emit 0 space2 views", made.stage);
                assert!(t_uavs.is_empty(), "CONVERTER=10 {h:016x} {:?} must emit 0 space2 uavs", made.stage);
                validator
                    .validate(&mut made.code)
                    .unwrap_or_else(|e| panic!("dxil.dll refused CONVERTER=10 {h:016x}: {e}"));
            }
        }
        // Verify OURS replacements that declare `register(s<n>, space0)` preserve exact static_samplers
        // under default CONVERTER=10 (`#612` regression guard: 0 unserved space0 samplers!).
        const OURS_STATIC_SAMP_CS: [u64; 3] = [
            0x08e5_0a38_1bf0_a55d,
            0x0fa0_a1fc_b90a_8d21,
            0x1250_dc06_56b3_c091,
        ];
        let want_ours: HashSet<u64> = OURS_STATIC_SAMP_CS.into_iter().collect();
        let mut rest2 = data.strip_prefix(b"VICPSHD1").expect("VICPSHD1");
        let mut found_ours: HashMap<u64, &[u8]> = HashMap::new();
        while let Some((len, behind)) = rest2.split_first_chunk::<4>() {
            let Some((one, behind)) = behind.split_at_checked(u32::from_le_bytes(*len) as usize) else { break };
            let h = hash(one);
            if want_ours.contains(&h) {
                found_ours.insert(h, one);
            }
            rest2 = behind;
        }
        for &h in &OURS_STATIC_SAMP_CS {
            let Some(&blob) = found_ours.get(&h) else { continue };
            let mut made = program(h, blob).pop().unwrap().unwrap_or_else(|m| panic!("OURS {h:016x}: {}", m.why));
            assert!(made.ours, "{h:016x} must remain OURS under CONVERTER=10");
            // Count static samplers serialized in VSH5 (after header, empty bytes, user rows, console sampler rows).
            let mut r = made.bindings.strip_prefix(b"VSH5").expect("VSH5");
            let rd = |b: &mut &[u8]| -> u32 {
                let v = u32::from_le_bytes(*b.first_chunk::<4>().unwrap());
                *b = &b[4..];
                v
            };
            let _stage = rd(&mut r);
            let n_code = rd(&mut r) as usize;
            r = &r[n_code..];
            let n_user = rd(&mut r) as usize;
            r = &r[n_user * 16..];
            let n_raw_s = rd(&mut r) as usize;
            r = &r[n_raw_s * 16..];
            let n_stat_s = rd(&mut r) as usize;
            assert!(n_stat_s > 0, "OURS {h:016x} must preserve VSH5 static_samplers for its s<n> space0 bindings");
            validator
                .validate(&mut made.code)
                .unwrap_or_else(|e| panic!("dxil.dll refused OURS {h:016x}: {e}"));
        }
        set_card(CARD);
    }
}
