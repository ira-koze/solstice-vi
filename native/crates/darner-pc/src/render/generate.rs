//! Generated pictures between the engine's frames: how many are wanted and by whom, what of a frame they are made of, and when each is shown.
//!
//! A generator needs three things of each frame: its depth and how its points moved, which the engine names when it has its picture made as large as
//! the screen and may write again before that is shown, so they are copied there ([`copied`]); its camera, read at the same place ([`camera`]); and
//! the picture itself, at the present (`screen_generated.rs`). The engine records the next frame while this one is still to be shown: what was
//! gathered waits until the list it belongs to goes to the card ([`ran`]), which the thread that shows frames does. From Darner's `dlssfg.rs`
//! (GPL-3.0-or-later). There are two generators: NVIDIA's, by way of us ([`super::dlssg`]) or of Streamline ([`super::streamline`]), and AMD's
//! ([`super::fsr::generated`]). Ours and AMD's take what is gathered here, whoever made the engine's picture as large as the screen, as long as that was
//! one of ours and not the engine's own.
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::*};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use darner_game::hooks::{Hooks, Viewports};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use super::textures::Tex;
use crate::d3d::err;

/// The most there are to each of the engine's frames (6x, the most NVIDIA's library makes on any card; what it says of this one counts).
pub(super) const MOST: u32 = 5;

fn held<T>(lock: &'static Mutex<T>) -> MutexGuard<'static, T> {
    lock.lock().unwrap_or_else(|e| e.into_inner())
}

// ---- What is wanted -----------------------------------------------------------------------------------------------------------------------

/// Who makes the pictures.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Generator {
    Dlss,
    Fsr,
    /// Another one the settings know and that is not here yet.
    Later(&'static str),
}

impl Generator {
    /// Its place among those that are here.
    fn place(self) -> Option<usize> {
        match self {
            Generator::Dlss => Some(0),
            Generator::Fsr => Some(1),
            Generator::Later(_) => None,
        }
    }
}

impl std::fmt::Display for Generator {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(match self {
            Generator::Dlss => "DLSS",
            Generator::Fsr => "FSR",
            Generator::Later(name) => name,
        })
    }
}

static ASKED: AtomicU32 = AtomicU32::new(0);
/// As the settings have it: 1 DLSS, 2 FSR, 3 XeSS, else whichever there is ([`chosen`]).
static WHO: AtomicU32 = AtomicU32::new(0);
/// How many each makes at the most on this card, or why none.
static OFFERED: [OnceLock<Result<u32, String>>; 2] = [const { OnceLock::new() }; 2];
static GAVE_UP: [OnceLock<String>; 2] = [const { OnceLock::new() }; 2];
/// Why there is none by one that was never heard of.
const UNHEARD: [&str; 2] = ["DLSS is not to be had here", "AMD's library is not to be had here (`darner get-fsr` fetches it)"];
/// The library refuses pictures like the ones there are now.
static REFUSED: AtomicBool = AtomicBool::new(false);

/// So many pictures to each of the engine's frames from its next present on (0: none).
pub fn ask(count: u32) {
    ASKED.store(count.min(MOST), Relaxed);
}

pub fn ask_generator(who: Option<u32>) {
    WHO.store(who.unwrap_or(0), Relaxed);
}

/// Whom the settings' number means: if they leave it open, DLSS where it makes any, else FSR where that does.
fn chosen(who: u32, can: [bool; 2]) -> Generator {
    match who {
        1 => Generator::Dlss,
        2 => Generator::Fsr,
        3 => Generator::Later("XeSS"),
        _ if !can[0] && can[1] => Generator::Fsr,
        _ => Generator::Dlss,
    }
}

/// How many each makes at the most, or why none.
fn answers() -> [Result<u32, String>; 2] {
    std::array::from_fn(|i| match GAVE_UP[i].get() {
        Some(why) => Err(why.clone()),
        None => {
            let offered = OFFERED[i].get().cloned().unwrap_or_else(|| Err(UNHEARD[i].into()));
            if i == 0 { offered.map(super::mfg::most) } else { offered }
        }
    })
}

/// What its library says of this card.
pub(super) fn offered(who: Generator, most: Result<u32, String>) {
    match &most {
        Ok(most) => tracing::info!("frame generation: {who} makes up to {most} to a frame here"),
        Err(why) => tracing::info!("frame generation: none by {who} here: {why}"),
    }
    if let Some(i) = who.place() {
        let _ = OFFERED[i].set(most);
    }
}

/// It failed too often. (If the player left it open who does it, the other one goes on where it can.)
pub(super) fn give_up(who: Generator, why: String) {
    tracing::warn!("frame generation: {who}'s is given up until the next start: {why}");
    if let Some(i) = who.place() {
        let _ = GAVE_UP[i].set(why);
    }
}

/// Whether the library refuses to begin with pictures like the ones there are now.
pub(super) fn refused(is: bool) {
    REFUSED.store(is, Relaxed);
}

/// None are made while a cutscene plays, if the player wants that.
static NOT_IN_CUTSCENES: AtomicBool = AtomicBool::new(false);

pub(crate) fn rest_in_cutscenes(on: bool) {
    if NOT_IN_CUTSCENES.swap(on, Relaxed) != on {
        tracing::info!("frame generation: {} while a cutscene plays", if on { "rests" } else { "goes on" });
    }
}

/// What it does now, for the menu.
pub(crate) fn status() -> String {
    if asked_of_streamline() > 0
        && let Some(does) = super::streamline::does()
    {
        return does;
    }
    told(&stands(), REFUSED.load(Relaxed))
}

fn told((asked, who, wanted): &(u32, Generator, Result<u32, String>), refused: bool) -> String {
    match wanted {
        _ if *asked == 0 => "Frame generation is off".into(),
        Err(why) => format!("No frame generation: {why}"),
        Ok(0) => "Frame generation rests while a cutscene plays".into(),
        Ok(_) if refused => format!("No frame generation: {who} refuses pictures of this size (the log says how)"),
        Ok(made) if made < asked => format!("Frame generation: {}x by {who}, the most it makes here", made + 1),
        Ok(made) => format!("Frame generation: {}x by {who}", made + 1),
    }
}

/// How many the player asks for, who is to make them, and how many are made to each frame, or why none.
pub(super) fn stands() -> (u32, Generator, Result<u32, String>) {
    let (count, number, answers) = (ASKED.load(Relaxed), WHO.load(Relaxed), answers());
    let streamline = super::streamline::live();
    let who = chosen(number, [answers[0].is_ok() || streamline, answers[1].is_ok()]);
    let each = if who == Generator::Dlss { forced(count) } else { count };
    let wanted = match allowed(each, who, number, &answers) {
        // (The window is Streamline's until the game ends.)
        Ok(1..) if streamline && who != Generator::Dlss => Err(format!("{who}'s counts from the next start on")),
        Ok(1..) if super::upscaler::is_own() => Err(OWN.into()),
        Ok(1..) if NOT_IN_CUTSCENES.load(Relaxed) && crate::trainer::cutscene_plays() => Ok(0),
        wanted => wanted,
    };
    (count, who, wanted)
}

/// Why there is none while the engine makes its picture as large as the screen itself.
const OWN: &str = "it needs DLSS or FSR as the upscaler: the game's own does not say what is needed of a frame";

/// How many are made to each frame, or why none.
pub(super) fn wanted() -> Result<u32, String> {
    stands().2
}

/// ("Force 3x": what is 2x becomes 3x where the card makes so many.)
fn forced(count: u32) -> u32 {
    if count == 1 && super::mfg::forced() { 2 } else { count }
}

/// How many Streamline is to make to each frame, where it is the one who does ([`super::streamline`]).
pub(super) fn asked_of_streamline() -> u32 {
    let count = ASKED.load(Relaxed);
    let rests = count > 0 && NOT_IN_CUTSCENES.load(Relaxed) && crate::trainer::cutscene_plays();
    // (Whether DLSS's own library is there besides does not count: Streamline has its own.)
    let who = chosen(WHO.load(Relaxed), [true, false]);
    if who != Generator::Dlss || rests || GAVE_UP[0].get().is_some() { 0 } else { forced(count) }
}

/// `number`: whom the settings name.
fn allowed(count: u32, who: Generator, number: u32, answers: &[Result<u32, String>; 2]) -> Result<u32, String> {
    if count == 0 {
        return Ok(0);
    }
    let Some(i) = who.place() else { return Err(format!("{who}'s is not in this program yet")) };
    match (&answers[i], answers) {
        (Ok(most), _) => Ok(count.min(*most)),
        // (Nobody was named, and neither can.)
        (_, [Err(dlss), Err(fsr)]) if !(1..=2).contains(&number) => Err(format!("DLSS: {dlss}; FSR: {fsr}")),
        (Err(why), _) => Err(format!("{who}: {why}")),
    }
}

// ---- The camera ---------------------------------------------------------------------------------------------------------------------------

/// The engine's camera: its matrix (rows right, up, back and place), how near and far it sees, the angle from top to bottom in degrees, and width by
/// height.
#[derive(Clone, Copy, Debug)]
struct Camera {
    matrix: [[f32; 4]; 4],
    near: f32,
    far: f32,
    degrees: f32,
    aspect: f32,
}

static VIEWPORTS: OnceLock<(Viewports, usize)> = OnceLock::new();

/// Where the camera is found in this build, whose program is at `base`.
pub(super) fn camera_is(base: usize, hooks: &Hooks) {
    if let Some(viewports) = hooks.viewports {
        let _ = VIEWPORTS.set((viewports, base));
    }
}

/// The camera of the frame this thread of the engine's records: the one its upscaler's description is made of, picked as the engine picks it.
fn camera() -> Option<Camera> {
    let (v, base) = VIEWPORTS.get()?;
    let block = crate::engine::thread_block();
    if block == 0 {
        return None;
    }
    // SAFETY: a thread of the engine's with its block; globals of the program, and a record within their table.
    unsafe {
        let flags = ((block + v.thread_flags) as *const u32).read_unaligned();
        let index = ((base + v.index[usize::from(flags & v.thread_mask != 0)]) as *const i32).read_volatile();
        if !(0..16).contains(&index) {
            return None;
        }
        let record = base + v.table + index as usize * v.record;
        let matrix = ((record + v.camera) as *const [[f32; 4]; 4]).read_volatile();
        let [near, far, degrees, aspect] = ((record + v.perspective) as *const [f32; 4]).read_volatile();
        Some(Camera { matrix, near, far, degrees, aspect })
    }
}

pub(super) type M4 = [[f64; 4]; 4];

fn mul(a: &M4, b: &M4) -> M4 {
    std::array::from_fn(|i| std::array::from_fn(|j| (0..4).map(|k| a[i][k] * b[k][j]).sum()))
}

pub(super) fn single(m: &M4) -> [[f32; 4]; 4] {
    m.map(|row| row.map(|v| v as f32))
}

/// A camera as generators want it. Vectors are rows, and a matrix stands to their right.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct View {
    pub(super) to_world: M4,
    pub(super) from_world: M4,
    /// To where it is on the screen (without the picture's movement by parts of a pixel), and back.
    pub(super) to_clip: M4,
    pub(super) from_clip: M4,
    pub(super) near: f32,
    pub(super) far: f32,
    /// Radians.
    pub(super) fov: f32,
    pub(super) aspect: f32,
}

impl View {
    /// None: that is not the camera the upscaler's description (`planes`, `fov` in radians) was made of.
    #[cfg_attr(not(test), allow(dead_code))]
    fn of(camera: &Camera, planes: [f32; 2], fov: f32, inverted: bool) -> Option<View> {
        Self::of_with(camera, planes, fov, inverted, false)
    }

    /// As [`Self::of`], also permitting an infinite far plane (`FFX_UPSCALE_ENABLE_DEPTH_INFINITE` or `f32::MAX`/`inf`)
    /// when depth is inverted.
    fn of_with(camera: &Camera, planes: [f32; 2], fov: f32, inverted: bool, infinite: bool) -> Option<View> {
        let [right, up, back, at] = camera.matrix.map(|row| [0, 1, 2].map(|i| f64::from(row[i])));
        let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let unit = |a| (dot(a, a) - 1.0).abs() < 0.02;
        let square = |a, b| dot(a, b).abs() < 0.02;
        let axes = unit(right) && unit(up) && unit(back) && square(right, up) && square(up, back) && square(back, right);
        if !axes || !at.iter().all(|v| v.is_finite()) {
            return None;
        }
        let ordered = |a: f32, b: f32| (f64::from(a.min(b)), f64::from(a.max(b)));
        let ((near, far), (least, most)) = (ordered(camera.near, camera.far), ordered(planes[0], planes[1]));
        let (angle, aspect) = (f64::from(camera.degrees).to_radians(), f64::from(camera.aspect));
        let unbounded = |v: f64| !v.is_finite() || v >= f64::from(f32::MAX) * 0.5;
        let infinite_far = infinite || unbounded(most) || unbounded(far);
        let far_sane = if infinite_far { inverted } else { far > near && far.is_finite() };
        let sane = near > 0.0 && far_sane && angle > 0.01 && angle < 3.1 && aspect > 0.1 && aspect < 10.0;
        let close = |a: f64, b: f64| (a - b).abs() <= 1e-3 * a.abs().max(b.abs());
        let far_matches = infinite_far || close(far, most);
        if !(sane && close(near, least) && far_matches && close(angle, f64::from(fov))) {
            return None;
        }
        let row = |a: [f64; 3], w| [a[0], a[1], a[2], w];
        let to_world = [row(right, 0.0), row(up, 0.0), row(back, 0.0), row(at, 1.0)];
        let column = |i: usize| [right[i], up[i], back[i], 0.0];
        let from_world = [column(0), column(1), column(2), [-dot(at, right), -dot(at, up), -dot(at, back), 1.0]];
        // It looks down its third axis the other way.
        let (sx, sy) = (1.0 / ((angle / 2.0).tan() * aspect), 1.0 / (angle / 2.0).tan());
        let (a, b) = if inverted {
            if infinite_far { (0.0, near) } else { (near / (far - near), near * far / (far - near)) }
        } else {
            (far / (near - far), near * far / (near - far))
        };
        let to_clip = [[sx, 0.0, 0.0, 0.0], [0.0, sy, 0.0, 0.0], [0.0, 0.0, a, -1.0], [0.0, 0.0, b, 0.0]];
        let from_clip = [[1.0 / sx, 0.0, 0.0, 0.0], [0.0, 1.0 / sy, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0 / b], [0.0, 0.0, -1.0, a / b]];
        let stored_far = if infinite_far && !far.is_finite() { f32::INFINITY } else { far as f32 };
        Some(View { to_world, from_world, to_clip, from_clip, near: near as f32, far: stored_far, fov: angle as f32, aspect: aspect as f32 })
    }

    /// From this one's screen to `other`'s.
    pub(super) fn to(&self, other: &View) -> M4 {
        mul(&mul(&mul(&self.from_clip, &self.to_world), &other.from_world), &other.to_clip)
    }

    /// Right, up, forward, and where it is.
    pub(super) fn axes(&self) -> [[f32; 3]; 4] {
        let row = |i: usize, sign: f64| [0, 1, 2].map(|j| (self.to_world[i][j] * sign) as f32);
        [row(0, 1.0), row(1, 1.0), row(2, -1.0), row(3, 1.0)]
    }
}

/// Reads and validates the calling thread's current engine camera against the upscaler's planes/FOV.
/// Returns `None` when no camera hook is installed or the viewport record does not match.
pub(super) fn current_view(planes: [f32; 2], fov: f32, inverted: bool, infinite: bool) -> Option<View> {
    let c = camera()?;
    View::of_with(&c, planes, fov, inverted, infinite)
}

/// Detects a hard camera discontinuity shared by both temporal upscalers (FSR/DLSS) and Frame Generation:
/// position teleport `> 25 m`, forward orientation snap `> 60 deg` (`fwd_dot < 0.5`, e.g. look-behind `C`
/// or instant camera switch at identical FOV), roll flip `> 60 deg` (`up_dot < 0.5`), or non-finite axes.
pub(super) fn hard_camera_cut(prev: &View, now: &View) -> bool {
    const MAX_STEP_SQ: f32 = 25.0 * 25.0;
    const MIN_AXIS_DOT: f32 = 0.5;
    let [_, prev_up, prev_fwd, prev_at] = prev.axes();
    let [_, now_up, now_fwd, now_at] = now.axes();
    let dist_sq = (0..3).map(|i| (now_at[i] - prev_at[i]).powi(2)).sum::<f32>();
    let fwd_dot = (0..3).map(|i| prev_fwd[i] * now_fwd[i]).sum::<f32>();
    let up_dot = (0..3).map(|i| prev_up[i] * now_up[i]).sum::<f32>();
    !dist_sq.is_finite()
        || !fwd_dot.is_finite()
        || !up_dot.is_finite()
        || dist_sq > MAX_STEP_SQ
        || fwd_dot < MIN_AXIS_DOT
        || up_dot < MIN_AXIS_DOT
}

// ---- What a frame gives --------------------------------------------------------------------------------------------------------------------

/// What the engine says to its upscaler of a frame.
#[derive(Clone, Copy)]
pub(super) struct Said {
    pub(super) render: [u32; 2],
    /// The part of the movements' texture that is used.
    pub(super) vectors_size: [u32; 2],
    pub(super) vectors_scale: [f32; 2],
    /// In pixels as drawn.
    pub(super) jitter: [f32; 2],
    pub(super) reset: bool,
    pub(super) planes: [f32; 2],
    /// Radians.
    pub(super) fov: f32,
    pub(super) inverted: bool,
    pub(super) vectors_jittered: bool,
}

/// Ours of a frame's depth and movements. Whoever names them in a list keeps them until it has run.
pub(super) struct Copies {
    pub(super) depth: ID3D12Resource,
    pub(super) vectors: ID3D12Resource,
    pub(super) of: [(u64, u32, i32); 2],
}

#[cfg(test)]
impl Copies {
    pub(super) fn for_tests(depth: ID3D12Resource, vectors: ID3D12Resource) -> Copies {
        Copies { depth, vectors, of: Default::default() }
    }
}

pub(super) struct Inputs {
    pub(super) copies: Arc<Copies>,
    pub(super) said: Said,
    pub(super) view: Option<View>,
    /// What the engine had taken of the mouse and the stick when its camera was read, for [`super::warp`].
    pub(super) consumed: super::warp::ConsumedInput,
}

/// Additional per-frame upscaler metadata forwarded to FSR Frame Generation without altering [`Said`]/[`Inputs`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Extra {
    /// Engine simulation delta (`ffxDispatchDescUpscale::frameTimeDelta`, ms).
    pub(super) frame_ms: f32,
    /// Whether the upscaler context uses `FFX_UPSCALE_ENABLE_DEPTH_INFINITE` (`1 << 4`).
    pub(super) infinite: bool,
    /// Maximum render dimensions (`maxRenderSize`) from the upscaler context so DRS does not recreate FG contexts.
    /// `[0, 0]` falls back to per-frame `said.render`.
    pub(super) max_render: [u32; 2],
}

/// Depth/motion-vector copy ring slots (`>= Pace::MOST + 1` so Frame N+1 recording cannot overwrite Frame N before FG `Prepare`).
pub(super) const COPIES_RING: usize = 4;

struct CopyRing {
    slots: Vec<Arc<Copies>>,
    next: usize,
}

impl CopyRing {
    const fn new() -> Self {
        Self { slots: Vec::new(), next: 0 }
    }

    /// Acquires the oldest ring slot matching `of`, lazily growing up to [`COPIES_RING`] slots and retiring mismatched slots to `left`.
    fn acquire(
        &mut self,
        of: [(u64, u32, i32); 2],
        left: &mut Vec<(Instant, Arc<Copies>)>,
        make: impl FnOnce() -> Result<Copies, String>,
    ) -> Result<(Arc<Copies>, bool), String> {
        if self.slots.iter().any(|c| c.of != of) {
            self.retire(left);
        }
        if self.slots.len() < COPIES_RING {
            let made = Arc::new(make()?);
            let first = self.slots.is_empty();
            self.slots.push(made.clone());
            return Ok((made, first));
        }
        let slot = self.slots[self.next].clone();
        self.next = (self.next + 1) % self.slots.len();
        Ok((slot, false))
    }

    fn retire(&mut self, left: &mut Vec<(Instant, Arc<Copies>)>) {
        if self.slots.is_empty() {
            return;
        }
        let now = Instant::now();
        left.extend(self.slots.drain(..).map(|old| (now, old)));
        self.next = 0;
    }
}

static COPIES: Mutex<CopyRing> = Mutex::new(CopyRing::new());
/// Copies nobody makes any more, which lists on their way may still use.
static LEFT: Mutex<Vec<(Instant, Arc<Copies>)>> = Mutex::new(Vec::new());

/// How a texture lies, for a list of ours. All rest [`Lie::Home`].
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Lie {
    Home,
    CopiedInto,
    Read,
    Written,
}

impl Lie {
    fn api(self) -> (D3D12_BARRIER_SYNC, D3D12_BARRIER_ACCESS, D3D12_BARRIER_LAYOUT) {
        match self {
            Lie::Home => (D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_COMMON),
            Lie::CopiedInto => (D3D12_BARRIER_SYNC_COPY, D3D12_BARRIER_ACCESS_COPY_DEST, D3D12_BARRIER_LAYOUT_COPY_DEST),
            Lie::Read => (D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_ACCESS_SHADER_RESOURCE, D3D12_BARRIER_LAYOUT_SHADER_RESOURCE),
            Lie::Written => (D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_ACCESS_UNORDERED_ACCESS, D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS),
        }
    }
}

/// # Safety
/// An open list; the textures lie as `from` says and live until it has run.
pub(super) unsafe fn turn(list: &ID3D12GraphicsCommandList7, textures: &[&ID3D12Resource], from: Lie, to: Lie) {
    let ((sync, access, layout), (next, wants, then)) = (from.api(), to.api());
    let one = |texture: &&ID3D12Resource| D3D12_TEXTURE_BARRIER {
        SyncBefore: sync,
        SyncAfter: next,
        AccessBefore: access,
        AccessAfter: wants,
        LayoutBefore: layout,
        LayoutAfter: then,
        // SAFETY: a borrowed pointer the barrier never releases.
        pResource: unsafe { std::mem::transmute_copy(*texture) },
        Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
        Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
    };
    let all: Vec<_> = textures.iter().map(one).collect();
    if all.is_empty() {
        return;
    }
    let group = D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_TEXTURE, NumBarriers: all.len() as u32, Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: all.as_ptr() } };
    // SAFETY: the caller's.
    unsafe { list.Barrier(&[group]) };
}

/// A texture of ours, at home.
pub(super) fn texture(device: &ID3D12Device, desc: &D3D12_RESOURCE_DESC1) -> Result<ID3D12Resource, String> {
    let device: ID3D12Device10 = device.cast().map_err(err("a device that knows layouts"))?;
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made = None;
    // SAFETY: a plain creation; the descriptions live for the call.
    unsafe { device.CreateCommittedResource3(&heap, D3D12_HEAP_FLAG_NONE, desc, D3D12_BARRIER_LAYOUT_COMMON, None, None, None, &mut made) }
        .map_err(err("a texture of ours"))?;
    made.ok_or_else(|| "no texture".into())
}

/// What a picture of ours is like.
pub(super) fn plain([width, height]: [u32; 2], format: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC1 {
    D3D12_RESOURCE_DESC1 {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: width.into(),
        Height: height,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: flags,
        ..Default::default()
    }
}

fn copies(device: &ID3D12Device, depth: &ID3D12Resource, vectors: &ID3D12Resource) -> Result<Arc<Copies>, String> {
    // SAFETY: plain questions about live textures.
    let descs = [depth, vectors].map(|t| unsafe { t.GetDesc() });
    let of = descs.map(|d| (d.Width, d.Height, d.Format.0));
    let like = |d: &D3D12_RESOURCE_DESC| D3D12_RESOURCE_DESC1 {
        DepthOrArraySize: d.DepthOrArraySize,
        MipLevels: d.MipLevels,
        ..plain([d.Width as u32, d.Height], d.Format, d.Flags & D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)
    };
    let mut ring = held(&COPIES);
    let mut left = held(&LEFT);
    let (slot, first) = ring.acquire(of, &mut left, || {
        Ok(Copies { depth: texture(device, &like(&descs[0]))?, vectors: texture(device, &like(&descs[1]))?, of })
    })?;
    if first {
        tracing::info!("copies of a frame's depth and movement (width, height, format, ring {COPIES_RING}): {of:?}");
    }
    Ok(slot)
}

/// Copies the frame's depth and movements behind what is in `list`, which is open.
pub(super) fn copy(list: &ID3D12GraphicsCommandList7, depth: &Tex, vectors: &Tex) -> Result<Arc<Copies>, String> {
    let mut device: Option<ID3D12Device> = None;
    // SAFETY: a plain question.
    unsafe { depth.resource.GetDevice(&mut device) }.map_err(err("the card of a texture"))?;
    let copies = copies(&device.ok_or("a texture without a card")?, &depth.resource, &vectors.resource)?;
    let ours = [&copies.depth, &copies.vectors];
    // SAFETY: an open list; the engine's two textures are at home, where copies read them, and kept with it; ours are kept long enough ([`LEFT`]).
    unsafe {
        turn(list, &ours, Lie::Home, Lie::CopiedInto);
        list.CopyResource(&copies.depth, &depth.resource);
        list.CopyResource(&copies.vectors, &vectors.resource);
        turn(list, &ours, Lie::CopiedInto, Lie::Home);
    }
    Ok(copies)
}

/// The upscaler's work is in `list`, which is open: the frame's depth and movements are copied behind it. Nothing, if nobody wants them.
/// [`recorded`] has to follow.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn copied(list: &ID3D12GraphicsCommandList7, depth: &Tex, vectors: &Tex, said: Said) -> Option<Inputs> {
    copied_with(list, depth, vectors, said, Extra::default())
}

/// As [`copied`], with per-frame [`Extra`] metadata (`frame_ms`, `infinite`). [`recorded_with`] has to follow.
pub(super) fn copied_with(list: &ID3D12GraphicsCommandList7, depth: &Tex, vectors: &Tex, said: Said, extra: Extra) -> Option<Inputs> {
    if !matches!(wanted(), Ok(1..)) && super::streamline::wants() == 0 && !super::warp::wanted() {
        return None;
    }
    let copies = match copy(list, depth, vectors) {
        Ok(copies) => copies,
        Err(why) => {
            give_up(stands().1, why);
            return None;
        }
    };
    let camera = camera();
    let view = camera.as_ref().and_then(|c| View::of_with(c, said.planes, said.fov, said.inverted, extra.infinite));
    static SAID: AtomicBool = AtomicBool::new(false);
    if view.is_none() && !SAID.swap(true, Relaxed) {
        tracing::warn!("frame generation: a frame without: the camera is not the one of the upscaler: {camera:?}, planes {:?}, angle {}", said.planes, said.fov);
    }
    let consumed = super::warp::seen(view.filter(|_| !said.reset));
    Some(Inputs { copies, said, view, consumed })
}

/// What was gathered, on its way to a present.
struct Way {
    /// By the number of the list it was recorded in.
    pending: Vec<(u64, Inputs, Extra)>,
    /// Its list went to the card, and no present took it yet.
    ran: Option<(Inputs, Extra)>,
}

static WAY: Mutex<Way> = Mutex::new(Way { pending: Vec::new(), ran: None });
static ANY: AtomicBool = AtomicBool::new(false);

impl Way {
    fn recorded(&mut self, list: u64, inputs: Inputs, extra: Extra) {
        // (Lists that never go to the card leave theirs here.)
        if self.pending.len() >= 8 {
            self.pending.remove(0);
        }
        self.pending.push((list, inputs, extra));
    }

    fn ran(&mut self, list: u64) {
        let Some(i) = self.pending.iter().position(|&(of, _, _)| of == list) else { return };
        let (_, mut inputs, extra) = self.pending.remove(i);
        // Any frame that ran without being presented leaves FG's previous backbuffer one or more frames behind
        // this frame's 1-frame motion vectors (and breaks `earlier_depth` reprojection); always force a clean reset.
        inputs.said.reset |= self.ran.is_some();
        self.ran = Some((inputs, extra));
    }
}

/// They were recorded in the list of this number.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn recorded(list: u64, inputs: Inputs) {
    recorded_with(list, inputs, Extra::default());
}

/// As [`recorded`], carrying per-frame [`Extra`] metadata.
pub(super) fn recorded_with(list: u64, inputs: Inputs, extra: Extra) {
    held(&WAY).recorded(list, inputs, extra);
    ANY.store(true, Release);
}

/// The list of this number goes to the card.
#[inline]
pub(super) fn ran(list: u64) {
    if ANY.load(Acquire) {
        let mut way = held(&WAY);
        way.ran(list);
        ANY.store(!way.pending.is_empty(), Release);
    }
}

/// What the frame that is shown now is made of; none: nothing was made as large as the screen for it (a menu, a film, a load).
pub(super) fn take() -> Option<Inputs> {
    held(&WAY).ran.take().map(|(inputs, _)| inputs)
}

/// As [`take`], with the frame's [`Extra`] metadata for FSR Frame Generation.
pub(super) fn take_with() -> Option<(Inputs, Extra)> {
    held(&WAY).ran.take()
}

/// Copies left long ago go. (Once a frame.)
pub(super) fn sweep() {
    held(&LEFT).retain(|(since, _)| since.elapsed() < Duration::from_secs(5));
}

/// Nobody wants any more pictures.
pub(super) fn let_go() {
    let mut way = held(&WAY);
    way.pending.clear();
    way.ran = None;
    drop(way);
    copies_go();
}

/// Nobody wants the copies; who still does has them made anew.
pub(super) fn copies_go() {
    let mut ring = held(&COPIES);
    let mut left = held(&LEFT);
    ring.retire(&mut left);
}

// ---- When each is shown --------------------------------------------------------------------------------------------------------------------

/// One of a frame's pictures.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum One {
    Generated(usize),
    /// The engine's own.
    Real,
}

/// What [`Pace::next`] says.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Next<T> {
    /// No frame waits.
    Nothing,
    /// The card is not through with the next frame.
    Card,
    /// Nothing before this.
    At(Instant),
    /// This one of that frame's, now.
    Show(T, One),
}

/// A frame whose pictures wait for their time.
struct Turn<T> {
    of: T,
    each: u32,
    /// The card's signal behind the list that makes them, and when it was seen.
    made: u64,
    ready: Option<Instant>,
    /// When the first is shown, and how far apart they are.
    from: Option<(Instant, Duration)>,
    next: u32,
}

/// The frames whose pictures wait for their time. The steps begin when the card has made them, not when the engine shows the frame: with all it can do it is
/// frames behind, and what was sent to it at even steps would come out all at once.
pub(super) struct Pace<T> {
    turns: VecDeque<Turn<T>>,
    /// When the card was through with the last frame, and how long one takes it lately.
    last: Option<Instant>,
    every: Duration,
    /// Where the steps of the last frame end.
    free: Option<Instant>,
    /// When the last picture was emitted (`Next::Show`), preventing `<0.5x`-step double-taps on `late` catch-up.
    last_shown: Option<Instant>,
    /// Consecutive frames slower than `every` (distinguishes isolated hitches from sustained heavier scenes).
    behind_streak: u32,
    /// Consecutive calm frames (`<= every`) for `VCRR 2608160` 30-frame accelerated recovery.
    calm_streak: u32,
    /// Optional FreeSync / G-Sync VRR minimum inter-present floor (`1 / (refresh_hz - 3.0)`, e.g. `6.173 ms` @ `165 Hz`).
    vrr_floor: Option<Duration>,
}

impl<T> Default for Pace<T> {
    fn default() -> Self {
        Pace {
            turns: VecDeque::new(),
            last: None,
            every: Duration::ZERO,
            free: None,
            last_shown: None,
            behind_streak: 0,
            calm_streak: 0,
            vrr_floor: None,
        }
    }
}

impl<T: Clone> Pace<T> {
    /// The most frames that wait. (The engine is two ahead of the card, and one is being shown.)
    pub(super) const MOST: usize = 3;
    /// Maximum single-frame upward slowdown factor on `every` for isolated hitches (`VCRR 2608160`: `1.08 -> 1.04`).
    pub(super) const MOST_SLOWDOWN: f64 = 1.04;
    /// Calm-frame threshold after which `every` steps down faster toward equilibrium (`VCRR 2608160`: `60 -> 30`).
    pub(super) const CALM_RECOVERY_FRAMES: u32 = 30;

    /// Sets or clears the FreeSync / G-Sync VRR minimum inter-present floor (`6.173 ms` on `165 Hz`).
    pub(super) fn set_vrr_floor(&mut self, floor: Option<Duration>) {
        self.vrr_floor = floor;
    }

    /// A frame with `each` pictures and its own; the card has made them at signal `made`. Where too many wait, the oldest is left out.
    pub(super) fn plan(&mut self, of: T, each: u32, made: u64) {
        self.turns.push_back(Turn { of, each, made, ready: None, from: None, next: 0 });
        while self.turns.len() > Self::MOST {
            self.turns.pop_front();
        }
    }

    pub(super) fn waiting(&self) -> impl Iterator<Item = &T> {
        self.turns.iter().map(|turn| &turn.of)
    }

    /// Whether the card still makes something of what waits.
    #[cfg(test)]
    pub(super) fn makes(&self) -> bool {
        self.turns.iter().any(|turn| turn.ready.is_none())
    }

    /// The earliest fence value the card has not yet reached among queued frames.
    pub(super) fn pending_fence(&self) -> Option<u64> {
        self.turns.iter().find(|turn| turn.ready.is_none()).map(|turn| turn.made)
    }

    /// The card has come to `done`.
    pub(super) fn next(&mut self, done: u64, now: Instant) -> Next<T> {
        for turn in self.turns.iter_mut().filter(|turn| turn.ready.is_none() && turn.made <= done) {
            turn.ready = Some(now);
            if let Some(last) = self.last.replace(now) {
                let raw = now.saturating_duration_since(last);
                // Two frames observed ready at the exact same instant say nothing about per-frame duration.
                if raw.is_zero() {
                    continue;
                }
                // (Neither a hitch nor two frames at once say how long the next takes.)
                let took = raw.clamp(Duration::from_millis(4), Duration::from_millis(160));
                self.every = if self.every.is_zero() {
                    (self.behind_streak, self.calm_streak) = (0, 0);
                    took
                } else if took > self.every {
                    self.behind_streak = self.behind_streak.saturating_add(1);
                    self.calm_streak = 0;
                    let max_up = self.every.mul_f64(Self::MOST_SLOWDOWN);
                    if self.behind_streak <= 2 {
                        // Isolated hitch or brief 1-2 frame spike (`VCRR 2608160`): cap upward pull at `MOST_SLOWDOWN` (+4%)
                        // so transient stutters never hold frame rates below equilibrium for seconds.
                        ((self.every * 3 + took) / 4).min(max_up)
                    } else if took > self.every * 2 {
                        let capped = (self.every * 3) / 2;
                        (self.every * 3 + capped) / 4
                    } else {
                        (self.every * 3 + took) / 4
                    }
                } else {
                    self.behind_streak = 0;
                    self.calm_streak = self.calm_streak.saturating_add(1);
                    if took * 4 < self.every * 3 {
                        // Sustained speedup (>25% faster, e.g. exiting a heavy scene or burst): recover quickly
                        // so generated pictures are not scheduled behind the next real frame and dropped.
                        (self.every + took) / 2
                    } else if self.calm_streak >= Self::CALM_RECOVERY_FRAMES {
                        // After 30 calm frames (`VCRR 2608160`), step down faster (`0.996` / 50% blend) toward `took`.
                        ((self.every + took) / 2).min(self.every.mul_f64(0.996)).max(took)
                    } else {
                        (self.every * 3 + took) / 4
                    }
                };
            }
        }
        let behind = self.turns.get(1).and_then(|turn| turn.ready);
        let sole_turn = self.turns.len() == 1;
        let queue_full = self.turns.len() >= Self::MOST;
        let Some(turn) = self.turns.front_mut() else { return Next::Nothing };
        let Some(ready) = turn.ready else { return Next::Card };
        let (from, step) = *turn.from.get_or_insert_with(|| {
            let raw_step = self.every / (turn.each + 1);
            let step = self.vrr_floor.map_or(raw_step, |vrr| raw_step.max(vrr));
            // When FG is active and no newer frame is queued at all, allow up to 3/4 of a step of
            // alignment to `self.free` (up from 1/2) so early GPU completions don't bunch behind the previous Real frame.
            // Keep the tighter 1/2-step bound whenever newer frames are queued so we never push into queue eviction.
            let slack = if turn.each > 0 && sole_turn { (step * 3) / 4 } else { step / 2 };
            let mut from = self.free.map_or(ready, |free| free.clamp(ready, ready + slack)).max(now);
            if let Some((prev, vrr)) = self.last_shown.zip(self.vrr_floor) {
                from = from.max(prev + vrr);
            }
            (from, step)
        });
        let at = from + step * turn.next;
        // (The frame behind it has waited for a step already: the engine's own is shown, and that one follows.)
        let late = behind.is_some_and(|ready| ready + step < now);
        // Enforce a minimum inter-present floor (`3/8 step` when `!queue_full`, raised unconditionally to
        // `vrr_floor` across all consecutive presents when FreeSync/G-Sync VRR ceiling guard is active so
        // surplus generated frames skip via `late` instead of ever bursting above the display's VRR ceiling!).
        let intra_gap = if !queue_full && turn.each > 0 && turn.next > 0 { (step * 3) / 8 } else { Duration::ZERO };
        let min_gap = self.vrr_floor.map_or(intra_gap, |vrr| intra_gap.max(vrr));
        if !min_gap.is_zero()
            && let Some(floor) = self.last_shown.map(|prev| prev + min_gap)
            && floor > now
        {
            return Next::At(if late { floor } else { at.max(floor) });
        }
        if at > now && !late {
            return Next::At(at);
        }
        // Generated ones that the next has overtaken are left out, the engine's own never.
        while turn.next < turn.each && (late || from + step * (turn.next + 1) <= now) {
            turn.next += 1;
        }
        let (of, one) = (turn.of.clone(), if turn.next < turn.each { One::Generated(turn.next as usize) } else { One::Real });
        turn.next += 1;
        self.last_shown = Some(now);
        if one == One::Real {
            let planned_end = from + step * (turn.each + 1);
            self.free = Some(if late && !step.is_zero() { planned_end.min(now + step) } else { planned_end });
            self.turns.pop_front();
        }
        Next::Show(of, one)
    }

    /// What is shown next, if nothing is left out for being late (`Darner 6f74e82` look-ahead composite).
    pub(super) fn ahead(&self) -> Option<(T, One)> {
        let turn = self.turns.front()?;
        Some((turn.of.clone(), if turn.next < turn.each { One::Generated(turn.next as usize) } else { One::Real }))
    }

    /// True while the front queued frame has not yet anchored its presentation cadence (`turn.from.is_none()`),
    /// so `paces()` can wait for its look-ahead composite on `front.queue` before anchoring `from` and presenting.
    pub(super) fn front_unanchored(&self) -> bool {
        self.turns.front().is_some_and(|turn| turn.from.is_none())
    }

    /// Something else is shown now: the last frame that waits, whose own picture was not shown yet.
    pub(super) fn over(&mut self) -> Option<T> {
        let last = self.turns.pop_back().map(|turn| turn.of);
        (self.last, self.free, self.last_shown, self.behind_streak, self.calm_streak) = (None, None, None, 0, 0);
        self.turns.clear();
        last
    }
}

#[cfg(test)]
#[path = "generate_tests.rs"]
pub(super) mod tests;

#[cfg(test)]
mod wave8_pace_tests {
    use super::*;

    #[test]
    fn fg_pace_eliminates_sub_half_step_bunching_under_dynamic_jitter_and_late_catch_up() {
        let start = Instant::now();
        let mut pace = Pace::default();
        // Warm up steady 20 ms real cadence (`every = 20 ms`, 2x FG -> `step = 10 ms`, `min_gap = 3.75 ms`).
        for n in 1..=6u64 {
            let t = start + Duration::from_millis(20 * n);
            pace.plan(n, 0, n);
            assert_eq!(pace.next(n, t), Next::Show(n, One::Real));
        }
        assert_eq!(pace.every, Duration::from_millis(20));

        // Case 1: Early single-frame completion (`sole_turn`) aligns up to `3/4 step` to `self.free`
        // instead of stopping at `1/2 step`. Frame 6 ended at `t = 120 ms` (`free = 140 ms`).
        // Frame 7 (2x FG) arrives early at `t = 133 ms` (raw 13 ms -> fast-recovery `every = 16.5 ms`, `step = 8.25 ms`):
        // old `1/2 step` would clamp at `133 + 4.125 = 137.125 ms`, while new `3/4 step` reaches `133 + 6.1875 = 139.1875 ms`!
        let t_early = start + Duration::from_millis(133);
        pace.plan(7, 1, 7);
        assert_eq!(pace.next(7, t_early), Next::At(start + Duration::from_nanos(139_187_500)), "sole_turn allows 3/4-step alignment to free");
        assert_eq!(pace.next(7, start + Duration::from_nanos(139_187_500)), Next::Show(7, One::Generated(0)));
        assert_eq!(pace.next(7, start + Duration::from_nanos(147_437_500)), Next::Show(7, One::Real));

        // Case 2: `late` catch-up right after `Generated(0)` enforces `min_gap = 3/8 step`
        // instead of double-tapping `Real` `1 ms` behind `Generated(0)`.
        let mut p2 = Pace::default();
        for n in 1..=6u64 {
            let t = start + Duration::from_millis(20 * n);
            p2.plan(n, 0, n);
            assert_eq!(p2.next(n, t), Next::Show(n, One::Real));
        }
        p2.plan(7, 1, 7);
        p2.plan(8, 1, 8);
        // Poll at `t = 136` observes BOTH 7 and 8 ready (`behind = Some(136)`): raw 16 ms -> `every = 19 ms`, `step = 9.5 ms`, `min_gap = 3.5625 ms`.
        // `free = 140` delays 7's start to `140`.
        assert_eq!(p2.next(8, start + Duration::from_millis(136)), Next::At(start + Duration::from_millis(140)));
        // Show `Generated(0)` of 7 at `t = 145` (just before `late`, `136 + 9.5 = 145.5 ms`):
        assert_eq!(p2.next(8, start + Duration::from_millis(145)), Next::Show(7, One::Generated(0)));
        // 1 ms later (`t = 146`), `behind` (`136 + 9.5 < 146`) triggers `late == true`!
        // Without `min_gap`, `Real` would double-tap 1 ms after `Generated(0)`; with `min_gap = 3.5625 ms`, it waits until `148.5625 ms`!
        assert_eq!(p2.next(8, start + Duration::from_millis(146)), Next::At(start + Duration::from_nanos(148_562_500)));
        assert_eq!(p2.next(8, start + Duration::from_nanos(148_562_500)), Next::Show(7, One::Real));

        // Case 3: Stress test 80 realistic jittery 60 FPS frames (13..24 ms alternating early/late completions)
        // at 2x FG (`each = 1`) and verify ZERO real frames dropped and ZERO sub-3/8-step double-taps!
        let mut p3 = Pace::default();
        let deltas_ms: [u64; 8] = [16, 22, 13, 19, 14, 24, 15, 17];
        let mut made = Vec::new();
        let mut acc = 0u64;
        for i in 0..80usize {
            acc += deltas_ms[i % deltas_ms.len()];
            made.push(Duration::from_millis(acc));
        }
        let mut shown = Vec::new();
        let mut planned = 0usize;
        for tick in 0..20_000u32 {
            let now = start + Duration::from_micros(100) * tick;
            while planned < made.len() && (planned < 2 || start + made[planned - 2] <= now) {
                p3.plan(planned as u64, 1, planned as u64 + 1);
                planned += 1;
            }
            let done = made.iter().filter(|&&at| start + at <= now).count() as u64;
            while let Next::Show(of, one) = p3.next(done, now) {
                shown.push((of, one, (now - start).as_secs_f64() * 1000.0, p3.every.as_secs_f64() * 1000.0 / 2.0));
            }
        }
        assert_eq!(shown.iter().filter(|s| s.1 == One::Real).count(), 80, "must never drop any real frame");
        let bunched: Vec<_> = shown
            .windows(2)
            .skip(10)
            .filter_map(|w| {
                let gap = w[1].2 - w[0].2;
                let floor_ms = w[1].3 * 0.375;
                (w[0].1 != One::Real && w[1].1 == One::Real && gap + 0.15 < floor_ms).then_some((w[0].0, w[1].0, gap, floor_ms))
            })
            .collect();
        assert!(bunched.is_empty(), "FG pace must produce zero <3/8-step Generated->Real double-taps: {bunched:?}");
    }
}
