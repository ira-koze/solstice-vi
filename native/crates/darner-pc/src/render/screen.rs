//! The screen: what the engine shows goes into the buffer its window shows next (`docs/PC_RENDER.md`, "Present").
//!
//! The engine presents its picture and, in most modes, a second one over it: the interface, in a size of its own, its colours multiplied by how
//! much they cover. The console's display lays one over the other. Here a draw does, straight into the swap chain's buffer, when the engine's
//! thread that feeds the queues comes to the present: what drew the pictures is on its way by then, on the same queue, and it is certain which
//! buffer is next.
//!
//! Over both lie the panels of ours that are open ([`crate::panels`]): the draw reads their texels from ordinary memory, as they were painted.
//!
//! The window is the engine's own ([`crate::system`] makes it); [`frames`] counts what it shows, and [`pictures`] of it are for whoever asks.
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, RECT, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::Win32::System::Threading::{CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects, WaitForSingleObject};
use windows::core::{BOOL, GUID, HRESULT, IUnknown, Interface, s, w};

use super::canvas::{self, Canvas};
use super::laid::Wanted;
use super::overlap;
use super::slow::{self, On};
use super::submit::{Submission, lock};
use super::textures::{Tex, Textures};
use super::{cardawake, frames, generate, hdr, pictures, reflex, refresh, streamline, vblanks, warp};
use crate::d3d::err;
use crate::panels::Pane;
use crate::system::{self, window};
use crate::title::get;

#[path = "screen_generated.rs"]
mod generated;
use generated::{Engines, Generated};

/// Buffers of the window: one is on the screen, one waits for it, one is drawn into.
const BUFFERS: u32 = 3;
/// Buffers of the window while frame generation runs its own front queue (`recompdev/tequila` `f0890fd9`):
/// matches `streamline::BUFFERS` so unlocked `pc-generated` presents never stall on back-buffer exhaustion.
const FG_BUFFERS: u32 = 4;

/// Swap-chain buffer count: 4 for FG front-queue presentation, 3 otherwise.
const fn buffer_count(fg_front: bool) -> u32 {
    if fg_front { FG_BUFFERS } else { BUFFERS }
}
/// Lists of a present the card may not be through with. The next one waits.
const IN_THE_AIR: usize = 8;
/// Pictures drawn per in-flight slot at most (`Macko/hustler-amd 6f755aa`): bank 0 engine draw, bank 1 plain copy / first generated, bank 2 front-queue / second generated at 3x.
const OF_ONE: usize = 3;
/// Total picture view slots across all in-flight lists (`OF_ONE * IN_THE_AIR` prevents multi-picture view-slot clobbering on 3x FG, Streamline dual-draws, and queue transitions).
const PICTURES: u32 = (OF_ONE * IN_THE_AIR) as u32;
const CORNER: &[u8] = include_bytes!("../../shaders/screen_corner.dxil");
const TEXEL: &[u8] = include_bytes!("../../shaders/screen_texel.dxil");
const PANE: &[u8] = include_bytes!("../../shaders/screen_pane.dxil");

/// One of the pictures of a present, as the engine describes it. (Each covers the whole screen: it asks for nothing else.)
#[repr(C)]
pub(crate) struct Plane {
    token: u64,
    count: u32,
    resources: *const usize,
    part: [usize; 2],
    colours: u32,
    rest: [u32; 7],
}
const _: () = assert!(size_of::<Plane>() == 72);
/// The colours of a picture for a screen in HDR (`DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020`).
const BRIGHT: u32 = 12;

/// Somebody who wants to have what the window shows.
pub(crate) trait Shots: Send {
    fn wants(&self, frame: u64) -> bool;
    /// Whether a non-FG plain engine frame is required (pausing FG for this frame).
    /// `F11` burst capture overrides this to `false` so generated frames are captured live.
    fn wants_plain(&self, frame: u64) -> bool {
        self.wants(frame)
    }
    fn take(&self, frame: u64, shot: Shot);
}

/// What the window showed.
pub(crate) struct Shot {
    pub(crate) size: [u32; 2],
    pub(crate) format: DXGI_FORMAT,
    /// From one row to the next.
    pub(crate) pitch: usize,
    pub(crate) rows: Vec<u8>,
    /// As [`Laid::white`].
    pub(crate) white: f32,
}

pub(crate) struct Screen(Arc<Mutex<State>>);

/// Which queue the window's swap-chain buffers belong to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Whose {
    /// The engine's primary graphics queue (`queue[0]`).
    Engines,
    /// The high-priority end-of-frame Direct queue (`LAST`, shared with [`overlap`]).
    Ends,
    /// Dedicated high-priority Direct queue for Frame Generation (`FG_BUFFERS = 4`, latency cap 2).
    Fg,
}

struct State {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    textures: Arc<Textures>,
    shots: Box<dyn Shots>,
    /// The window for pictures of a size, once there is one.
    window: fn([u32; 2]) -> Option<usize>,
    /// What of ours lies over a picture of a size.
    over: fn([u32; 2]) -> Vec<Arc<Pane>>,
    sheets: Vec<Sheet>,
    pass: Pass,
    air: Air,
    /// While we make pictures or overlap the end of each frame: what the window shows goes to the card by [`Front`].
    front: Option<Front>,
    whose: Whose,
    chain: Option<Chain>,
    /// True while `pc-generated` is executing an unlocked driver `IDXGISwapChain3::Present` (`recompdev/tequila` `ca3dfe5e`).
    /// Serialized against swap-chain lifecycle calls (`ResizeBuffers`, `let_go`, direct present) via [`Self::presented`].
    presenting: bool,
    presented: Arc<Condvar>,
    generated: Generated,
    /// The picture without what lies over it, for Streamline, and whether that wanted anything of the frame before.
    plain: Option<Plain>,
    gathered: bool,
    /// How large the window is inside.
    inside: Option<[u32; 2]>,
    warp: warp::Warp,
    /// The window is gone, and the run ends.
    lost: bool,
    shown: u64,
    covered: u64,
    microseconds: u64,
    whys: BTreeMap<String, u64>,
}

/// Active `(HWND, tearing_active)` published by [`Chain`] so [`Screen::show_behind`] can refresh
/// `vblanks::update_vrr_floor` completely outside `Screen`'s `Mutex<State>`.
static ACTIVE_VRR_WINDOW: AtomicUsize = AtomicUsize::new(0);
static ACTIVE_VRR_TEARING: AtomicBool = AtomicBool::new(false);

pub(super) fn publish_vrr_target(window: usize, tearing: bool) {
    ACTIVE_VRR_TEARING.store(tearing, Relaxed);
    ACTIVE_VRR_WINDOW.store(window, Relaxed);
}

impl Screen {
    /// `queue`: the one the engine's graphics lists run on.
    pub(crate) fn new(
        device: &ID3D12Device,
        queue: ID3D12CommandQueue,
        textures: Arc<Textures>,
        shots: Box<dyn Shots>,
        window: fn([u32; 2]) -> Option<usize>,
        over: fn([u32; 2]) -> Vec<Arc<Pane>>,
    ) -> Result<Screen, String> {
        Ok(Screen(Arc::new(Mutex::new(State {
            device: device.clone(),
            queue,
            textures,
            shots,
            window,
            over,
            sheets: Vec::new(),
            pass: Pass::new(device)?,
            air: Air::new(device)?,
            front: None,
            whose: Whose::Engines,
            chain: None,
            presenting: false,
            presented: Arc::new(Condvar::new()),
            generated: Generated::default(),
            plain: None,
            gathered: false,
            inside: None,
            warp: warp::Warp::default(),
            lost: false,
            shown: 0,
            covered: 0,
            microseconds: 0,
            whys: BTreeMap::new(),
        }))))
    }

    /// The engine shows a frame of `count` pictures.
    ///
    /// # Safety
    /// So many of them are at `first`, as the engine describes them. What draws them was given to the queue.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) unsafe fn show(&self, count: u32, first: *const Plane) {
        // SAFETY: the caller's.
        unsafe { self.show_behind(count, first, None) };
    }

    /// The same behind what `lists` gave the card's queues. (Its end may run beside the next frame: [`overlap`].)
    ///
    /// # Safety
    /// As [`Self::show`].
    pub(crate) unsafe fn show_behind(&self, count: u32, first: *const Plane, lists: Option<&Submission>) {
        // Refresh monitor Hz / FreeSync VRR ceiling outside `Screen`'s `Mutex<State>` via `MonitorFromWindow`
        // so `REFRESH_CACHE_TTL` expiry never runs under `Mutex<State>` or touches `IDXGISwapChain::GetContainingOutput`.
        let vrr_win = ACTIVE_VRR_WINDOW.load(Relaxed);
        if vrr_win != 0 {
            let _ = vblanks::update_vrr_floor(vrr_win, ACTIVE_VRR_TEARING.load(Relaxed));
        }
        // (From before the lock on: the thread that shows generated pictures may have it.)
        let began = Instant::now();
        let mut s = Locked::new(&self.0);
        if s.lost || count == 0 || first.is_null() {
            return;
        }
        // SAFETY: the caller's.
        let done = show_locked(&mut s, unsafe { std::slice::from_raw_parts(first, count as usize) }, lists);
        s.has_pacer(&self.0);
        s.microseconds += began.elapsed().as_micros() as u64;
        slow::spent(On::Screen, began.elapsed());
        if let Err(why) = done {
            super::neural::not_run();
            // (A device that is gone does not come back.)
            // SAFETY: a plain query.
            if unsafe { s.device.GetDeviceRemovedReason() }.is_err() {
                super::neural::lost();
                system::lost(&format!("a present: {why}{}{}", super::crash::told(&s.device), super::parts::most()));
            }
            note(&mut s.whys, why);
        }
    }

    pub(crate) fn line(&self) -> String {
        let s = lock(&self.0);
        let chain = s.chain.as_ref().map_or("no window yet".into(), |c| {
            let white = if c.white > 0.0 { format!(", in HDR with white at {} nits", c.white) } else { String::new() };
            let cap = c.latency.cap().map_or(String::new(), |n| format!(", latency cap {n}"));
            format!("{}x{} of format {}{}{cap}{white}", c.size[0], c.size[1], c.format.0, if c.tears { ", not held by the screen's refresh" } else { "" })
        });
        format!(
            "screen: {} frames shown, {} with something laid over the picture ({chain}); {:.1} ms in that; {} lists; not shown: {:?}",
            s.shown,
            s.covered,
            s.microseconds as f64 / 1000.0,
            s.air.all.len(),
            s.whys
        )
    }
}

/// Something was not shown. The log has it once.
fn note(whys: &mut BTreeMap<String, u64>, why: String) {
    if !whys.contains_key(&why) {
        tracing::warn!("PC renderer: not shown: {why}");
    }
    *whys.entry(why).or_default() += 1;
}

/// The formats a window shows, without what they say of how colours are kept: what the display is given is what lies in the texture.
fn shown_as(format: u32) -> Option<DXGI_FORMAT> {
    Some(match format {
        27..=29 => DXGI_FORMAT_R8G8B8A8_UNORM,
        87 | 90 | 91 => DXGI_FORMAT_B8G8R8A8_UNORM,
        23 | 24 => DXGI_FORMAT_R10G10B10A2_UNORM,
        9 | 10 => DXGI_FORMAT_R16G16B16A16_FLOAT,
        _ => return None,
    })
}

/// Guard for [`State`] that can pause for an unlocked FG driver `Present` on `pc-generated` before
/// rare swap-chain lifecycle operations (`ResizeBuffers`, `let_go`, Streamline retire, or direct present).
struct Locked<'a> {
    guard: Option<MutexGuard<'a, State>>,
}

impl<'a> Locked<'a> {
    fn new(mutex: &'a Mutex<State>) -> Self {
        Self { guard: Some(lock(mutex)) }
    }

    /// Waits until no unlocked driver `Present` is in flight on `chain.swap`.
    fn wait_present(&mut self) {
        let mut guard = self.guard.take().expect("state guard held");
        while guard.presenting {
            let cv = Arc::clone(&guard.presented);
            guard = cv.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
        self.guard = Some(guard);
    }
}

impl std::ops::Deref for Locked<'_> {
    type Target = State;
    fn deref(&self) -> &State {
        self.guard.as_ref().expect("state guard held")
    }
}

impl std::ops::DerefMut for Locked<'_> {
    fn deref_mut(&mut self) -> &mut State {
        self.guard.as_mut().expect("state guard held")
    }
}

fn show_locked(locked: &mut Locked<'_>, planes: &[Plane], lists: Option<&Submission>) -> Result<(), String> {
    let frame = frames::so_far() + 1;
    // The picture is the one for a bright screen, if there is one (it comes second then); else the first.
    let under = planes.iter().position(|p| p.colours == BRIGHT).unwrap_or(0);
    let textures = Arc::clone(&locked.textures);
    let texture = |p: &Plane| -> Result<(Arc<Tex>, DXGI_FORMAT), String> {
        if p.count == 0 || p.resources.is_null() {
            return Err("a present without a picture".into());
        }
        // SAFETY: the engine's array of as many resources.
        let object = unsafe { get::<usize>(p.resources as usize) };
        let tex = textures.get(object).ok_or("nothing was drawn into its picture")?;
        let format = shown_as(tex.format).ok_or_else(|| format!("no window shows format {}", tex.format))?;
        Ok((tex, format))
    };
    let (picture, format) = texture(&planes[under])?;
    // (More than one over the picture never comes.)
    let over = planes.iter().enumerate().find(|&(i, _)| i != under && !crate::trainer::interface_hidden()).map(|(_, p)| texture(p).map(|(t, f)| (t, f, p.colours == BRIGHT))).transpose()?;
    let size = [picture.title.width as u32, picture.title.height];
    super::figures::shows(size);
    let shown = hdr::buffers(format);
    // (While it is put away, a window has no size: it keeps the one it had.)
    locked.inside = window::inside().or(locked.inside);
    let meant = canvas::meant_for(size);
    let canvas = Canvas::of(canvas::on_screen(meant, window::screens_size()), locked.inside);
    let picture_is = size;
    let size = canvas.size;
    let wanted = locked.whose_wanted();
    let stream_ending = locked.chain.as_ref().is_some_and(|c| c.through) && streamline::is_over();
    // The frame's end stays beside the next frame unless the window, format, or queue ownership changes.
    let as_ever = !stream_ending && locked.chain.as_ref().is_some_and(|c| wanted == locked.whose && (c.size, c.format) == (size, shown));
    let mut ended = lists.filter(|l| l.at_the_end());
    if !(as_ever && overlap::ready() && locked.whose == Whose::Ends) {
        ended.take().inspect(|l| l.goes_on());
    }
    if stream_ending {
        locked.wait_present();
        // (A window has one set of buffers at a time: these go first.)
        locked.settle()?;
        locked.let_go();
        locked.plain = None;
    }
    if wanted != locked.whose {
        locked.wait_present();
        locked.has_front()?;
    }
    let window = match &locked.chain {
        Some(chain) => chain.window,
        None => {
            let s: &mut State = locked;
            let window = (s.window)(meant).ok_or("there is no window")?;
            window::shows(meant);
            s.chain = Some(Chain::new(&s.device, s.front.as_ref().map_or(&s.queue, |f| &f.queue), window, size, shown, s.whose == Whose::Fg)?);
            window
        }
    };
    overlap::is_ready(locked.whose == Whose::Ends && locked.chain.as_ref().is_some_and(|c| !c.through));
    if !window::lives(window) {
        locked.lost = true;
        system::end("its window is gone");
        return Ok(());
    }
    locked.generated.worked = None;
    if locked.chain.as_ref().is_some_and(|c| (c.size, c.format) != (size, shown)) {
        locked.wait_present();
        locked.catch_up()?;
        locked.settle()?;
        let s: &mut State = locked;
        let chain = s.chain.as_mut().ok_or("there is no window")?;
        window::shows(meant);
        if chain.through {
            streamline::off();
        }
        if let Err(why) = chain.change(&s.device, size, shown) {
            if chain.through {
                streamline::retire(why.clone());
            }
            return Err(why);
        }
    }
    // (Streamline makes them at the present, or we do, never both.)
    let through = locked.chain.as_ref().is_some_and(|c| c.through);
    let panes = (locked.over)(size);
    let engines = Engines { picture: &picture, bright: planes[under].colours == BRIGHT, over: over.as_ref(), size: picture_is, canvas, format, panes: &panes };
    let wants_shot = locked.shots.wants(frame);
    let wants_plain_shot = locked.shots.wants_plain(frame);
    // Steady-state FG fast path: never blocks on an unlocked `pc-generated` driver `Present`.
    // `F11` burst capture keeps FG active (`wants_plain_shot == false`) and captures actual presented FG frames!
    if !through && locked.generates(&engines, wants_plain_shot)? {
        locked.shown += 1;
        locked.covered += u64::from(over.is_some());
        frames::shown();
        cardawake::on_frame(&locked.device, frames::drawn());
        return Ok(());
    }
    // Non-FG / fallback direct present touches `chain.swap` directly: ensure no unlocked FG `Present` is in flight.
    locked.wait_present();
    let s: &mut State = locked;
    s.catch_up()?;
    let gathers = through && s.gathers();
    let inputs = if gathers { generate::take() } else { None };
    let whole = canvas.is_filled();
    // (Apart from it, if there is something apart.)
    let apart = inputs.is_some() && whole && (over.is_some() || !panes.is_empty());
    // (A frame is not to be lost for it.)
    let plain = apart.then(|| s.plain(size, shown).map_err(streamline::retire).ok()).flatten();
    let chain = s.chain.as_ref().ok_or("there is no window")?;
    // (By the window's own queue, if there is one: behind what the engine drew until now, and before what it draws next, maybe into the same pictures.
    // When overlapping the end of a frame on `LAST`, `LAST` already waited for `queue[0]` at `Order::Alone`, so skip the extra engine->front sync!)
    if ended.is_none()
        && let Some(front) = &s.front
    {
        let n = s.air.mark(&s.queue)?;
        s.air.before(&front.queue, n)?;
    }
    let has_front = s.front.is_some();
    let (air, queue) = match &mut s.front {
        Some(front) => (&mut front.air, &front.queue),
        None => (&mut s.air, &s.queue),
    };
    let n = air.open(&s.device)?;
    let flight = &mut air.all[n];
    let list = flight.list.clone();
    // SAFETY: a plain query.
    let turn = unsafe { chain.swap.GetCurrentBackBufferIndex() } as usize;
    let (buffer, view) = &chain.targets[turn];
    let mut field = None;
    // SAFETY: an open list of ours; the buffer, the pictures (kept with the list) and the panels' sheets live until it has run.
    let (read, warped) = unsafe {
        let bright = planes[under].colours == BRIGHT;
        // (Before the interface and the panels come over it; bridge `DIRECT_QUEUE_COMMON <-> COMMON` around cross-queue `s.front` / `ended`
        // and legacy-barrier `neural`/`warp` passes so AMD RDNA 2 CB DCC decompresses cleanly before presentation.)
        let opens = has_front
            || ended.is_some()
            || (s.generated.worked.is_none() && super::neural::asked())
            || ((gathers || !s.generated.on()) && warp::wanted());
        let distinct_over = over.as_ref().map(|(t, ..)| t).filter(|t| t.id != picture.id);
        if opens {
            lay_open(&list, &picture, true);
            if let Some(over_tex) = distinct_over {
                lay_open(&list, over_tex, true);
            }
        }
        let worked = match s.generated.worked.take() {
            Some(worked) => {
                flight.keeps.push(Box::new(worked.0.clone()));
                Some(worked)
            }
            None => super::neural::over(&s.device, &list, &picture.resource, bright.then_some(chain.white), &mut flight.keeps),
        };
        let (texture, format_of_it) = worked.as_ref().map_or((&picture.resource, format), |(t, f)| (t, *f));
        let turned = if gathers {
            let of = warp::Picture { texture, size: picture_is, format: format_of_it };
            let turned = s.warp.before_streamline(&s.device, &list, of, inputs.as_ref(), size, &mut flight.keeps);
            turned.map(|(texture, said)| {
                field = Some(said);
                texture
            })
        } else if s.generated.on() {
            None
        } else {
            s.warp.shows(&s.device, &list, warp::Picture { texture, size: picture_is, format: format_of_it }, &mut flight.keeps)
        };
        let warped = turned.is_some();
        let under = || Part { texture: turned.as_ref().unwrap_or(texture), format: format_of_it, bright };
        if let Some((plain, view)) = &plain {
            let laid = Laid { under: under(), over: None, white: chain.white };
            target(&list, plain, true);
            s.pass.draw(&s.device, &list, (n + IN_THE_AIR) as u32, *view, canvas, picture_is, shown, &laid, false)?;
            target(&list, plain, false);
            flight.keeps.push(Box::new(plain.clone()));
        }
        barrier(&list, buffer, Use::Shown, Use::Target);
        let laid = Laid {
            under: under(),
            over: over.as_ref().map(|(t, f, bright)| Part { texture: &t.resource, format: *f, bright: *bright }),
            white: chain.white,
        };
        let draw_res = s.pass.draw(&s.device, &list, n as u32, *view, canvas, picture_is, shown, &laid, true);
        if opens {
            if let Some(over_tex) = distinct_over {
                lay_open(&list, over_tex, false);
            }
            lay_open(&list, &picture, false);
        }
        draw_res?;
        for pane in &panes {
            let sheet = Sheet::of(&mut s.sheets, &s.device, pane, air.fence.GetCompletedValue());
            let laid = sheet.and_then(|at| s.pass.lay(&s.device, &list, shown, pane, at, chain.white));
            // (The picture is shown without it, then.)
            if let Err(why) = laid {
                note(&mut s.whys, format!("a panel: {why}"));
            }
        }
        let mut now = Use::Target;
        let read = if wants_shot {
            barrier(&list, buffer, now, Use::CopiedFrom);
            now = Use::CopiedFrom;
            Some(read_back(&s.device, &list, buffer)?)
        } else {
            None
        };
        barrier(&list, buffer, now, Use::Shown);
        (read, warped)
    };
    flight.pictures.push(picture);
    s.covered += u64::from(over.is_some());
    flight.pictures.extend(over.map(|(t, ..)| t));
    let reads: Vec<u32> = if ended.is_some() { flight.pictures.iter().map(|t| t.id).collect() } else { Vec::new() };
    air.fly(n, queue)?;
    s.sheets.iter_mut().filter(|s| s.until == u64::MAX).for_each(|s| s.until = air.n);
    if let Some(lists) = ended {
        lists.is_over(&reads);
    }
    if let Some((bytes, footprint)) = read {
        air.settle(queue)?;
        let shot = Shot { size, format: shown, pitch: footprint.RowPitch as usize, rows: mapped(&bytes)?, white: chain.white };
        s.shots.take(frame, shot);
    }
    if ended.is_none()
        && let Some(front) = &s.front
    {
        front.air.before(&s.queue, front.air.n)?;
    }
    let marked = reflex::present_begin();
    if through {
        let plain = plain.as_ref().map(|p| &p.0);
        streamline::before_present(&streamline::Shows { frame: marked, size, inputs: inputs.as_ref(), plain, field: field.as_ref(), whole });
    }
    // (Who sees to the times of generated pictures wants no wait here; `tequila ef01cac`: any active FG — FSR, DLSS, Streamline, or XeSS — suppresses vblank holds.)
    let paced = if through { streamline::on() } else { s.generated.on() };
    let generating = paced || through || generate::stands().0 > 0;
    let done = chain.present_with(paced, generating, warped);
    reflex::present_end(marked);
    if through && let Err(why) = &done {
        streamline::retire(why.clone());
    }
    done?;
    let between = if through { streamline::after_present() } else { 0 };
    (0..between).for_each(|_| frames::given(true));
    frames::given(false);
    s.shown += 1;
    frames::shown();
    cardawake::on_frame(&s.device, frames::drawn());
    Ok(())
}

impl State {
    /// Until the card is through with all of ours.
    fn settle(&mut self) -> Result<(), String> {
        self.air.settle(&self.queue)?;
        self.front.as_mut().map_or(Ok(()), |front| front.air.settle(&front.queue))
    }

    /// The window's buffers go: a window has one set at a time, and other ones are to come. (The card is through with every present.)
    /// From `TrustNo1/Darner` `4c868110` (GPL-3.0-or-later).
    fn let_go(&mut self) {
        publish_vrr_target(0, false);
        vblanks::invalidate_cache();
        let Some(mut chain) = self.chain.take() else { return };
        // Retire Sim-Origin waitable slot BEFORE resizing/dropping swap chain so `tick_begins()` never races with `ResizeBuffers`.
        chain.latency.retire_sim();
        chain.targets.clear();
        // (Programs that draw into the window's buffers, as overlays do, hold them until these change their size, and hold them for good if they
        // never do.) Preserve creation-time `chain.waitable` so DXGI accepts the shrink resize.
        // SAFETY: nobody of ours has a buffer any more.
        if let Err(e) = unsafe { chain.swap.ResizeBuffers(chain.buffers, 8, 8, chain.format, flags(chain.tears, chain.waitable)) } {
            tracing::info!("PC renderer: the window's old buffers go as they are: {e}");
        }
    }

    /// Which queue the window's buffers should belong to right now.
    fn whose_wanted(&self) -> Whose {
        let through = self.chain.as_ref().is_some_and(|c| c.through) || self.chain.is_none() && streamline::live();
        if through {
            return Whose::Engines;
        }
        // (Not for every film without generated pictures.)
        if generate::wanted().is_ok_and(|each| each > 0 || self.whose == Whose::Fg && generate::stands().0 > 0) {
            return Whose::Fg;
        }
        if overlap::wanted() && overlap::queue(&self.device).is_some() {
            return Whose::Ends;
        }
        Whose::Engines
    }

    /// The window's buffers belong to one queue, so they are made anew when ownership changes between the engine's queue,
    /// the high-priority end-of-frame overlap queue (`LAST`), and the dedicated 4-buffer Frame Generation queue.
    fn has_front(&mut self) -> Result<(), String> {
        let wanted = self.whose_wanted();
        if wanted == self.whose {
            return Ok(());
        }
        self.catch_up()?;
        self.settle()?;
        self.let_go();
        // (Numbers of the other queue's.)
        self.sheets.iter_mut().for_each(|s| s.until = 0);
        self.generated.anew();
        self.front = match wanted {
            Whose::Engines => None,
            Whose::Fg => Some(Front::new(&self.device)?),
            Whose::Ends => match overlap::queue(&self.device) {
                Some(queue) => {
                    tracing::info!("PC renderer: the window has a queue of its own, shared with the end of each frame");
                    Some(Front::on(&self.device, queue)?)
                }
                None => None,
            },
        };
        self.whose = if self.front.is_some() { wanted } else { Whose::Engines };
        overlap::is_ready(self.whose == Whose::Ends);
        Ok(())
    }
}

/// A picture of the window's size and format, and the view it is drawn into by.
struct Plain {
    texture: ID3D12Resource,
    views: ID3D12DescriptorHeap,
    of: ([u32; 2], DXGI_FORMAT),
}

impl State {
    /// Whether pictures are wanted of Streamline now. What was gathered for them goes when they are not.
    fn gathers(&mut self) -> bool {
        generate::sweep();
        let wants = streamline::wants() > 0;
        if std::mem::replace(&mut self.gathered, wants) && !wants {
            self.plain = None;
            generate::let_go();
        }
        wants
    }

    /// The texture for what the window would show without the interface and the panels, at home.
    fn plain(&mut self, size: [u32; 2], format: DXGI_FORMAT) -> Result<(ID3D12Resource, D3D12_CPU_DESCRIPTOR_HANDLE), String> {
        if self.plain.as_ref().is_none_or(|p| p.of != (size, format)) {
            let texture = generate::texture(&self.device, &generate::plain(size, format, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET))?;
            let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 1, ..Default::default() };
            // SAFETY: a plain creation, and a view of a live texture in a heap with room for it.
            let views: ID3D12DescriptorHeap = unsafe {
                let views: ID3D12DescriptorHeap = self.device.CreateDescriptorHeap(&desc).map_err(err("a view of a picture of ours"))?;
                self.device.CreateRenderTargetView(&texture, None, views.GetCPUDescriptorHandleForHeapStart());
                views
            };
            self.plain = Some(Plain { texture, views, of: (size, format) });
        }
        let plain = self.plain.as_ref().ok_or("no picture of ours")?;
        // SAFETY: a plain question.
        Ok((plain.texture.clone(), unsafe { plain.views.GetCPUDescriptorHandleForHeapStart() }))
    }
}

/// Our own picture is drawn into, or at home again.
///
/// # Safety
/// As [`barrier`].
unsafe fn target(list: &ID3D12GraphicsCommandList7, picture: &ID3D12Resource, begins: bool) {
    let home = (D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_COMMON);
    // SAFETY: the caller's.
    unsafe { if begins { turn(list, picture, home, Use::Target.api()) } else { turn(list, picture, Use::Target.api(), home) } };
}

/// Bridges an engine [`Tex`] resting in `DIRECT_QUEUE_COMMON` ([`Tex::near`]) to `COMMON`
/// while cross-queue `front`/`ended`, FG copies, or legacy-barrier passes (`neural::over`, `warp`) read it,
/// and back afterwards (`Darner ef80b712`). Zero-cost no-op when `!picture.near()`.
///
/// # Safety
/// `list` is open on a `DIRECT` queue, and `picture` is at `picture.home_layout()` (when `open`) or `COMMON` (when `!open`).
pub(super) unsafe fn lay_open(list: &ID3D12GraphicsCommandList7, picture: &Tex, open: bool) {
    // SAFETY: the caller's.
    unsafe { lay_open_if_near(list, &picture.resource, picture.near(), open) };
}

pub(super) unsafe fn lay_open_if_near(list: &ID3D12GraphicsCommandList7, resource: &ID3D12Resource, near: bool, open: bool) {
    if !near {
        return;
    }
    let near_lay = (D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COMMON);
    let common = (D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_COMMON);
    let (from, to) = if open { (near_lay, common) } else { (common, near_lay) };
    // SAFETY: the caller's.
    unsafe { turn(list, resource, from, to) };
}

impl Drop for State {
    fn drop(&mut self) {
        // (Nothing goes while the card has it. Of a device that is gone nobody has anything.)
        let _ = self.settle();
    }
}

/// What a buffer of the window's is used for.
#[derive(Clone, Copy)]
enum Use {
    Shown,
    Target,
    CopiedFrom,
}

impl Use {
    fn api(self) -> (D3D12_BARRIER_SYNC, D3D12_BARRIER_ACCESS, D3D12_BARRIER_LAYOUT) {
        match self {
            Use::Shown => (D3D12_BARRIER_SYNC_NONE, D3D12_BARRIER_ACCESS_NO_ACCESS, D3D12_BARRIER_LAYOUT_PRESENT),
            Use::Target => (D3D12_BARRIER_SYNC_RENDER_TARGET, D3D12_BARRIER_ACCESS_RENDER_TARGET, D3D12_BARRIER_LAYOUT_RENDER_TARGET),
            Use::CopiedFrom => (D3D12_BARRIER_SYNC_COPY, D3D12_BARRIER_ACCESS_COPY_SOURCE, D3D12_BARRIER_LAYOUT_COPY_SOURCE),
        }
    }
}

/// # Safety
/// An open list; `buffer` lives until it has run.
unsafe fn barrier(list: &ID3D12GraphicsCommandList7, buffer: &ID3D12Resource, from: Use, to: Use) {
    // SAFETY: the caller's.
    unsafe { turn(list, buffer, from.api(), to.api()) };
}

type How = (D3D12_BARRIER_SYNC, D3D12_BARRIER_ACCESS, D3D12_BARRIER_LAYOUT);

/// # Safety
/// As [`barrier`].
unsafe fn turn(list: &ID3D12GraphicsCommandList7, buffer: &ID3D12Resource, (sync, access, layout): How, (next, wants, then): How) {
    let one = [D3D12_TEXTURE_BARRIER {
        SyncBefore: sync,
        SyncAfter: next,
        AccessBefore: access,
        AccessAfter: wants,
        LayoutBefore: layout,
        LayoutAfter: then,
        // SAFETY: a borrowed pointer the barrier never releases.
        pResource: unsafe { std::mem::transmute_copy(buffer) },
        Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
        Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
    }];
    let group = [D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_TEXTURE,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: one.as_ptr() },
    }];
    // SAFETY: the caller's.
    unsafe { list.Barrier(&group) };
}

/// Records a copy of `buffer`, which is to be copied from, into memory of the processor's.
///
/// # Safety
/// As [`barrier`].
unsafe fn read_back(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList7,
    buffer: &ID3D12Resource,
) -> Result<(ID3D12Resource, D3D12_SUBRESOURCE_FOOTPRINT), String> {
    let (mut at, mut bytes) = (D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(), 0);
    let mut to: Option<ID3D12Resource> = None;
    // SAFETY: questions about a live texture, a plain creation, and a copy of all of it into a buffer made for that.
    unsafe {
        device.GetCopyableFootprints(&buffer.GetDesc(), 0, 1, 0, Some(&mut at), None, None, Some(&mut bytes));
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
        device
            .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut to)
            .map_err(err("memory for a picture of the window"))?;
        let to = to.as_ref().ok_or("no memory for a picture of the window")?;
        let place = |r: &ID3D12Resource, kind, what| D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(r),
            Type: kind,
            Anonymous: what,
        };
        let from = place(buffer, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 });
        let into = place(to, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: at });
        list.CopyTextureRegion(&into, 0, 0, 0, &from, None);
    }
    Ok((to.ok_or("no memory for a picture of the window")?, at.Footprint))
}

/// What is in memory of the processor's that the card wrote.
fn mapped(from: &ID3D12Resource) -> Result<Vec<u8>, String> {
    let mut p = std::ptr::null_mut();
    // SAFETY: the card is through with it (the caller waited); read within its size.
    unsafe {
        from.Map(0, None, Some(&mut p)).map_err(err("a picture of the window"))?;
        let bytes = std::slice::from_raw_parts(p.cast::<u8>(), from.GetDesc().Width as usize).to_vec();
        from.Unmap(0, None);
        Ok(bytes)
    }
}

// ---------------------------------------------------------------------------
// The panels
// ---------------------------------------------------------------------------

/// Memory of the processor's that the card reads a panel from.
struct Sheet {
    buffer: ID3D12Resource,
    /// Where it lies for the processor, and how many texels fit.
    at: *mut u32,
    texels: usize,
    has: Arc<Pane>,
    /// The present that read it last ([`Air`]); [`u64::MAX`]: the one that is made now.
    until: u64,
}

// SAFETY: `at` is the buffer's own memory, which anybody may write who has the sheet.
unsafe impl Send for Sheet {}

impl Sheet {
    /// Where the card finds `pane`; the card is through with every present up to `done`. A sheet has a panel for as long as that is shown; then
    /// another gets it.
    fn of(all: &mut Vec<Sheet>, device: &ID3D12Device, pane: &Arc<Pane>, done: u64) -> Result<u64, String> {
        // (The card reads as many as the size says, whether they are there or not.)
        if pane.texels.len() != pane.size.iter().map(|&n| n as usize).product::<usize>() {
            return Err(format!("{} texels for {:?}", pane.texels.len(), pane.size));
        }
        let i = match all.iter().position(|s| Arc::ptr_eq(&s.has, pane)) {
            Some(i) => i,
            None => {
                let texels = pane.texels.len();
                let free = all.iter().position(|s| s.until <= done && s.texels >= texels);
                let i = match free {
                    Some(i) => i,
                    None => {
                        // (One that is too small is of no use any more.)
                        all.retain(|s| s.until > done);
                        all.push(Sheet::new(device, texels, pane.clone())?);
                        all.len() - 1
                    }
                };
                // SAFETY: there is room for as many; nobody reads it now.
                unsafe { std::ptr::copy_nonoverlapping(pane.texels.as_ptr(), all[i].at, texels) };
                all[i].has = pane.clone();
                i
            }
        };
        all[i].until = u64::MAX;
        // SAFETY: a plain question.
        Ok(unsafe { all[i].buffer.GetGPUVirtualAddress() })
    }

    fn new(device: &ID3D12Device, texels: usize, has: Arc<Pane>) -> Result<Sheet, String> {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 4 * texels.max(1) as u64,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
        let (mut buffer, mut at): (Option<ID3D12Resource>, _) = (None, std::ptr::null_mut());
        // SAFETY: a plain creation; it stays mapped as long as it lives.
        unsafe {
            device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_GENERIC_READ, None, &mut buffer)
                .map_err(err("memory for a panel"))?;
            let buffer = buffer.ok_or("no memory for a panel")?;
            buffer.Map(0, Some(&D3D12_RANGE::default()), Some(&mut at)).map_err(err("memory for a panel"))?;
            Ok(Sheet { buffer, at: at.cast(), texels, has, until: 0 })
        }
    }
}

// ---------------------------------------------------------------------------
// The lists
// ---------------------------------------------------------------------------

/// One list, and what it needs until it has run.
struct Flight {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList7,
    until: u64,
    pictures: Vec<Arc<Tex>>,
    keeps: Vec<Box<dyn std::any::Any + Send>>,
}

/// The window's own queue, and its lists. On the engine's a picture whose time has come would wait for all the engine has drawn since: with a card that has
/// all it can do that is a frame or two, and the pictures between two frames would come out right behind one another. This one goes first.
struct Front {
    queue: ID3D12CommandQueue,
    air: Air,
}

impl Front {
    fn new(device: &ID3D12Device) -> Result<Front, String> {
        let desc = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, Priority: D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0, ..Default::default() };
        // SAFETY: a plain creation.
        let queue = unsafe { device.CreateCommandQueue(&desc) }.map_err(err("a queue for the window"))?;
        Ok(Front { queue, air: Air::new(device)? })
    }

    /// Shares an existing high-priority Direct queue (the [`overlap`] end-of-frame queue `LAST`).
    fn on(device: &ID3D12Device, queue: ID3D12CommandQueue) -> Result<Front, String> {
        Ok(Front { queue, air: Air::new(device)? })
    }
}

/// The present's lists.
struct Air {
    fence: ID3D12Fence,
    n: u64,
    all: Vec<Flight>,
}

impl Air {
    fn new(device: &ID3D12Device) -> Result<Air, String> {
        // SAFETY: a plain creation.
        let fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.map_err(err("a fence for the present"))?;
        Ok(Air { fence, n: 0, all: Vec::new() })
    }

    /// What `queue` is given from now on runs once the card has come to `n`, whose signal is on its way. (0: nothing was ever sent.)
    fn before(&self, queue: &ID3D12CommandQueue, n: u64) -> Result<(), String> {
        if n == 0 {
            return Ok(());
        }
        // SAFETY: a fence of ours.
        unsafe { queue.Wait(&self.fence, n) }.map_err(err("a present"))
    }

    /// Until the card has come to `n`.
    fn wait(&self, n: u64) -> Result<(), String> {
        // SAFETY: a fence of ours. (Without an event the call itself waits.)
        unsafe {
            if self.fence.GetCompletedValue() < n {
                self.fence.SetEventOnCompletion(n, Default::default()).map_err(err("a present"))?;
            }
        }
        Ok(())
    }

    /// Until the card is through with all, the last present as well: it comes after its list, and has the window's buffer until it is done.
    fn settle(&mut self, queue: &ID3D12CommandQueue) -> Result<(), String> {
        let n = self.mark(queue)?;
        self.wait(n)
    }

    /// A signal behind all the queue was given: its number.
    fn mark(&mut self, queue: &ID3D12CommandQueue) -> Result<u64, String> {
        self.n += 1;
        // SAFETY: a fence of ours.
        unsafe { queue.Signal(&self.fence, self.n) }.map_err(err("a present"))?;
        Ok(self.n)
    }

    /// An open list: its place.
    fn open(&mut self, device: &ID3D12Device) -> Result<usize, String> {
        // SAFETY: a plain query.
        let done = unsafe { self.fence.GetCompletedValue() };
        let oldest = (0..self.all.len()).min_by_key(|&i| self.all[i].until);
        let i = match oldest {
            Some(i) if self.all[i].until <= done || self.all.len() >= IN_THE_AIR => i,
            _ => {
                // SAFETY: plain creations. (A new list is open; it is closed so that both kinds begin alike.)
                let (allocator, list) = unsafe {
                    let allocator: ID3D12CommandAllocator =
                        device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(err("memory for the present's list"))?;
                    let list: ID3D12GraphicsCommandList =
                        device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).map_err(err("the present's list"))?;
                    list.Close().map_err(err("the present's list"))?;
                    (allocator, list.cast::<ID3D12GraphicsCommandList7>().map_err(err("a list that knows barriers"))?)
                };
                self.all.push(Flight { allocator, list, until: 0, pictures: Vec::new(), keeps: Vec::new() });
                self.all.len() - 1
            }
        };
        self.wait(self.all[i].until)?;
        let f = &mut self.all[i];
        f.pictures.clear();
        f.keeps.clear();
        // SAFETY: the card is through with both.
        unsafe {
            f.allocator.Reset().map_err(err("the present's list again"))?;
            f.list.Reset(&f.allocator, None).map_err(err("the present's list again"))?;
        }
        Ok(i)
    }

    /// The list at `i` goes to the card.
    fn fly(&mut self, i: usize, queue: &ID3D12CommandQueue) -> Result<(), String> {
        let f = &mut self.all[i];
        self.n += 1;
        f.until = self.n;
        // SAFETY: a list of ours, closed here; what it uses is kept with it.
        unsafe {
            f.list.Close().map_err(err("the present's list closes"))?;
            queue.ExecuteCommandLists(&[Some(f.list.cast().map_err(err("the present's list"))?)]);
            queue.Signal(&self.fence, self.n).map_err(err("a present"))
        }
    }
}

// ---------------------------------------------------------------------------
// The window's buffers
// ---------------------------------------------------------------------------

/// `DXGI_STATUS_OCCLUDED` (`0x087A0001`): window is hidden or minimized and DWM is not retiring frames.
const DXGI_STATUS_OCCLUDED: i32 = 0x087A_0001;
/// Bounded wait on `GetFrameLatencyWaitableObject` so hidden/occluded windows can never hang.
const LATENCY_WAIT_TIMEOUT_MS: u32 = 50;
/// Consecutive blocking timeouts before failing open to non-blocking `0 ms` probes.
const LATENCY_FAIL_OPEN_STREAK: u32 = 3;

/// Policy governing DXGI `FRAME_LATENCY_WAITABLE_OBJECT` waits for non-Streamline swap chains.
///
/// Caps the DXGI flip queue to 1 unshown frame on AMD/non-Reflex GPUs while remaining strictly
/// non-blocking when Reflex is active, when the FG pacer owns presentation, while the window is
/// occluded (`DXGI_STATUS_OCCLUDED`), on the single transition frame after `ResizeBuffers` or a
/// failed `Present`, or after consecutive timeouts (auto-recovering on the next signaled probe).
#[derive(Clone, Debug, PartialEq, Eq)]
struct LatencyPolicy {
    enabled: bool,
    max_latency: u32,
    occluded: bool,
    probe_next: bool,
    timeouts: u32,
    degraded: bool,
}

impl LatencyPolicy {
    fn new(enabled: bool, max_latency: u32) -> Self {
        Self { enabled, max_latency, occluded: false, probe_next: false, timeouts: 0, degraded: false }
    }

    /// Desired `SetMaximumFrameLatency` value: `1` for normal play, `2` while FG uses a front queue.
    fn desired_latency(fg_front: bool) -> u32 {
        if fg_front { 2 } else { 1 }
    }

    /// Timeout in milliseconds for `WaitForSingleObject`, or `None` when waitable latency is disabled.
    ///
    /// Always drains with a `0 ms` probe when bypassing blocking waits so DXGI's waitable semaphore
    /// stays synchronized with `Present` calls.
    fn wait_timeout_ms(&mut self, paced: bool, reflex_active: bool) -> Option<u32> {
        if !self.enabled {
            return None;
        }
        let probe_only = self.probe_next || self.occluded || self.degraded || paced || reflex_active;
        self.probe_next = false;
        Some(if probe_only { 0 } else { LATENCY_WAIT_TIMEOUT_MS })
    }

    /// Records the outcome of `WaitForSingleObject` to manage fail-open degradation and recovery.
    fn record_wait(&mut self, signaled: bool, timed_out: bool, was_blocking: bool) {
        if signaled {
            self.timeouts = 0;
            self.degraded = false;
        } else if was_blocking && timed_out {
            self.timeouts = self.timeouts.saturating_add(1);
            if self.timeouts >= LATENCY_FAIL_OPEN_STREAK {
                self.degraded = true;
            }
        }
    }

    /// Called after `ResizeBuffers`: use a non-blocking `0 ms` probe on the next present.
    fn on_resize(&mut self) {
        self.probe_next = true;
        self.timeouts = 0;
    }

    /// Records `IDXGISwapChain::Present`'s status code to track occlusion and failed presents.
    fn on_present_result(&mut self, code: i32, ok: bool) {
        if !ok {
            self.probe_next = true;
        } else {
            self.occluded = code == DXGI_STATUS_OCCLUDED;
        }
    }
}

/// Parses `DARNER_SIM_LATENCY_WAIT` (default ON; `"0"`, `"off"`, `"false"`, `"no"` disable).
fn parse_sim_latency_wait(raw: Option<&str>) -> bool {
    !matches!(raw.map(str::trim), Some(v) if v == "0" || v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("no"))
}

fn sim_latency_wait_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_sim_latency_wait(std::env::var("DARNER_SIM_LATENCY_WAIT").ok().as_deref());
        if !on {
            tracing::info!("PC renderer: Sim-Origin DXGI waitable latency pacing disabled (DARNER_SIM_LATENCY_WAIT=0)");
        }
        on
    })
}

/// Cancellation-safe shared slot exposing DXGI's frame-latency waitable HANDLE to `reflex::tick_begins()`
/// so non-Reflex/non-FG frames block BEFORE input polling & simulation instead of right before `Present()`.
///
/// Safety protocol: `retire()` sets `retired = true`, signals the manual-reset `cancel` Win32 event (waking
/// any `WaitForMultipleObjects` in microseconds), and acquires `wait_guard` before returning — guaranteeing
/// `tick_begins()` has left `WaitForMultipleObjects` before `ResizeBuffers` or `CloseHandle(waitable)`.
struct SimLatencySlot {
    waitable: usize,
    cancel: usize,
    wait_guard: Mutex<()>,
    retired: AtomicBool,
    bypass: AtomicBool,
    sim_waited: AtomicBool,
}

impl SimLatencySlot {
    fn new(waitable: usize) -> Option<Arc<Self>> {
        // SAFETY: unnamed manual-reset Win32 event owned exclusively by this slot.
        let cancel = unsafe { CreateEventW(None, true, false, None) }.ok().filter(|h| !h.is_invalid())?;
        Some(Arc::new(Self {
            waitable,
            cancel: cancel.0 as usize,
            wait_guard: Mutex::new(()),
            retired: AtomicBool::new(false),
            bypass: AtomicBool::new(false),
            sim_waited: AtomicBool::new(false),
        }))
    }

    /// Waits once on `[waitable, cancel]` before input/simulation. Strictly `<= 1` wait per `Present()`
    /// via `sim_waited` guard so DXGI's waitable semaphore can never underflow or desynchronize.
    fn wait_once(&self) -> bool {
        if self.retired.load(Acquire) || self.bypass.load(Acquire) {
            return false;
        }
        if self.sim_waited.load(Acquire) {
            return true;
        }
        let _guard = self.wait_guard.lock().unwrap_or_else(PoisonError::into_inner);
        if self.retired.load(Acquire) || self.bypass.load(Acquire) {
            return false;
        }
        if self.sim_waited.load(Acquire) {
            return true;
        }
        let handles = [HANDLE(self.waitable as *mut _), HANDLE(self.cancel as *mut _)];
        let began = Instant::now();
        // SAFETY: both handles remain live while `_guard` is held and `retired == false`.
        let status = unsafe { WaitForMultipleObjects(&handles, false, LATENCY_WAIT_TIMEOUT_MS) };
        if status == WAIT_OBJECT_0 {
            let us = began.elapsed().as_micros() as u64;
            SIM_STATS[0].fetch_add(1, Relaxed);
            SIM_STATS[1].fetch_add(us, Relaxed);
            SIM_STATS[2].fetch_max(us, Relaxed);
            self.sim_waited.store(true, Release);
            true
        } else {
            if status == WAIT_TIMEOUT {
                SIM_STATS[3].fetch_add(1, Relaxed);
            }
            false
        }
    }

    /// Cancels any active wait and synchronizes until no thread is inside `WaitForMultipleObjects`.
    fn pause_or_retire(&self) {
        self.retired.store(true, Release);
        // SAFETY: live manual-reset event owned by `self`.
        let _ = unsafe { SetEvent(HANDLE(self.cancel as *mut _)) };
        let _guard = self.wait_guard.lock().unwrap_or_else(PoisonError::into_inner);
        self.sim_waited.store(false, Release);
    }

    /// Re-arms the slot after `ResizeBuffers` completes.
    fn resume_after_resize(&self) {
        let _guard = self.wait_guard.lock().unwrap_or_else(PoisonError::into_inner);
        // SAFETY: live manual-reset event owned by `self`.
        let _ = unsafe { ResetEvent(HANDLE(self.cancel as *mut _)) };
        self.sim_waited.store(false, Release);
        self.retired.store(false, Release);
    }
}

impl Drop for SimLatencySlot {
    fn drop(&mut self) {
        if self.cancel != 0 {
            // SAFETY: event created in `new` and closed once here after all waiters exited.
            let _ = unsafe { CloseHandle(HANDLE(self.cancel as *mut _)) };
            self.cancel = 0;
        }
    }
}

static SIM_SLOT: Mutex<Option<Arc<SimLatencySlot>>> = Mutex::new(None);
/// Telemetry since last summary: `[waits, total_us, max_us, timeouts]`.
static SIM_STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Called by `reflex::tick_begins()` before input polling & simulation when neither NVIDIA Reflex
/// nor actively-sleeping AMD Anti-Lag 2 is pacing frames. Returns `true` if a waitable permit was acquired.
pub(super) fn sim_wait_before_tick() -> bool {
    if !sim_latency_wait_enabled() {
        return false;
    }
    let slot = { SIM_SLOT.lock().unwrap_or_else(PoisonError::into_inner).clone() };
    slot.is_some_and(|slot| slot.wait_once())
}

/// Telemetry summary of Sim-Origin DXGI waitable latency pacing since the last log interval.
pub(super) fn sim_latency_line() -> Option<String> {
    let [waits, slept_us, max_us, timeouts] = SIM_STATS.each_ref().map(|c| c.swap(0, Relaxed));
    if waits == 0 && timeouts == 0 {
        return None;
    }
    let avg = slept_us as f64 / 1000.0 / waits.max(1) as f64;
    Some(format!(
        "sim-origin latency wait: {waits} waits before tick, {avg:.1} ms avg, {:.1} ms max ({timeouts} timeouts)",
        max_us as f64 / 1000.0
    ))
}

/// RAII owner of DXGI's frame-latency waitable HANDLE (`Send`-safe via `usize`, closed once on `Drop`).
struct LatencyWaiter {
    /// Raw Win32 `HANDLE` cast to `usize` (`0`: disabled / not acquired).
    handle: usize,
    /// Shared cancellation-safe slot registered with `SIM_SLOT` for non-FG Sim-Origin pacing.
    sim_slot: Option<Arc<SimLatencySlot>>,
    policy: RefCell<LatencyPolicy>,
}

impl LatencyWaiter {
    fn disabled() -> Self {
        Self { handle: 0, sim_slot: None, policy: RefCell::new(LatencyPolicy::new(false, 0)) }
    }

    fn attach(swap: &IDXGISwapChain3, fg_front: bool) -> Self {
        let max_latency = LatencyPolicy::desired_latency(fg_front);
        // SAFETY: `swap` was created with `DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT`.
        if let Err(e) = unsafe { swap.SetMaximumFrameLatency(max_latency) } {
            tracing::warn!("PC renderer: SetMaximumFrameLatency({max_latency}) failed: {e}");
            return Self::disabled();
        }
        // SAFETY: fetched once at swapchain creation and closed once in `Drop`.
        let handle = unsafe { swap.GetFrameLatencyWaitableObject() };
        if handle.is_invalid() {
            tracing::warn!("PC renderer: swap chain returned no frame latency waitable handle");
            return Self::disabled();
        }
        let raw = handle.0 as usize;
        let sim_slot = if !fg_front && sim_latency_wait_enabled() {
            SimLatencySlot::new(raw).inspect(|slot| {
                *SIM_SLOT.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(slot));
            })
        } else {
            None
        };
        Self { handle: raw, sim_slot, policy: RefCell::new(LatencyPolicy::new(true, max_latency)) }
    }

    fn cap(&self) -> Option<u32> {
        let p = self.policy.borrow();
        (self.handle != 0 && p.enabled).then_some(p.max_latency)
    }

    fn sync_sim_bypass(&self) {
        if let Some(slot) = &self.sim_slot {
            let p = self.policy.borrow();
            slot.bypass.store(p.occluded || p.degraded || p.probe_next, Release);
        }
    }

    fn pause_sim_for_resize(&self) {
        if let Some(slot) = &self.sim_slot {
            slot.pause_or_retire();
        }
    }

    fn retire_sim(&self) {
        if let Some(slot) = &self.sim_slot {
            {
                let mut global = SIM_SLOT.lock().unwrap_or_else(PoisonError::into_inner);
                if global.as_ref().is_some_and(|g| Arc::ptr_eq(g, slot)) {
                    *global = None;
                }
            }
            slot.pause_or_retire();
        }
    }

    fn wait(&self, paced: bool, driver_pacing_active: bool) {
        if self.handle == 0 {
            return;
        }
        // If `reflex::tick_begins()` already waited and consumed the waitable permit for this frame,
        // ALWAYS skip the present-side wait (even if `paced` or `driver_pacing_active` flipped true
        // mid-frame) so waitable semaphore consumption stays strictly 1:1 with `Present()`.
        if let Some(slot) = &self.sim_slot
            && slot.sim_waited.swap(false, AcqRel)
        {
            if !paced && !driver_pacing_active {
                self.policy.borrow_mut().record_wait(true, false, true);
                self.sync_sim_bypass();
            }
            return;
        }
        let Some(timeout_ms) = self.policy.borrow_mut().wait_timeout_ms(paced, driver_pacing_active) else { return };
        // SAFETY: live waitable handle owned by `self`.
        let status = unsafe { WaitForSingleObject(HANDLE(self.handle as *mut _), timeout_ms) };
        let signaled = status == WAIT_OBJECT_0;
        let timed_out = status == WAIT_TIMEOUT;
        let was_blocking = timeout_ms > 0;
        let mut policy = self.policy.borrow_mut();
        let was_degraded = policy.degraded;
        policy.record_wait(signaled, timed_out, was_blocking);
        let degraded_now = policy.degraded;
        drop(policy);
        self.sync_sim_bypass();
        if !was_degraded && degraded_now {
            tracing::warn!("PC renderer: frame latency wait timed out {} times; failing open to non-blocking probes", LATENCY_FAIL_OPEN_STREAK);
        } else if was_degraded && !degraded_now {
            tracing::info!("PC renderer: frame latency wait recovered");
        }
    }

    fn on_resize(&self) {
        self.policy.borrow_mut().on_resize();
        if let Some(slot) = &self.sim_slot {
            slot.resume_after_resize();
        }
        self.sync_sim_bypass();
    }

    fn on_present_result(&self, code: i32, ok: bool) {
        self.policy.borrow_mut().on_present_result(code, ok);
        self.sync_sim_bypass();
    }
}

impl Drop for LatencyWaiter {
    fn drop(&mut self) {
        self.retire_sim();
        if self.handle != 0 {
            // SAFETY: all Sim-Origin waiters have exited (`retire_sim` acquired `wait_guard`); close handle once.
            let _ = unsafe { CloseHandle(HANDLE(self.handle as *mut _)) };
            self.handle = 0;
        }
    }
}

/// DirectComposition visual overlay for a window whose old HWND swap chain is still held by an external overlay.
/// Ported from `TrustNo1/Darner` `4c868110` (GPL-3.0-or-later) via direct `dcomp.dll` COM vtable calls
/// (SDK `dcomp.h` `IDCompositionDesktopDevice` / `IDCompositionTarget` / `IDCompositionVisual`).
mod over {
    use super::*;

    /// `IID_IDCompositionDesktopDevice` (`5F4633FE-1E08-4CB8-8C75-CE24333F5602`, `dcomp.h`).
    const IID_DESKTOP_DEVICE: GUID = GUID::from_u128(0x5f46_33fe_1e08_4cb8_8c75_ce24333f5602);
    const VTABLE_RELEASE: usize = 2;
    const VTABLE_DEVICE2_COMMIT: usize = 3;
    const VTABLE_DEVICE2_CREATE_VISUAL: usize = 6;
    const VTABLE_DESKTOP_CREATE_TARGET_FOR_HWND: usize = 24;
    const VTABLE_TARGET_SET_ROOT: usize = 3;
    const VTABLE_VISUAL_SET_CONTENT: usize = 15;

    /// RAII COM pointer released via `IUnknown::Release` on drop.
    struct ComPtr(*mut c_void);

    // SAFETY: DirectComposition objects may be used across threads; serialized under `Screen`'s mutex.
    unsafe impl Send for ComPtr {}

    impl ComPtr {
        /// # Safety
        /// `self.0` is a live COM object whose vtable has at least `slot + 1` entries.
        unsafe fn vtable_fn(&self, slot: usize) -> *const c_void {
            // SAFETY: COM object begins with a pointer to its vtable.
            unsafe { (*self.0.cast::<*const *const c_void>()).add(slot).read() }
        }
    }

    impl Drop for ComPtr {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: live COM interface owned by `self`.
                unsafe {
                    let release: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(self.vtable_fn(VTABLE_RELEASE));
                    release(self.0);
                }
                self.0 = std::ptr::null_mut();
            }
        }
    }

    /// Pictures on a window laid by DirectComposition for as long as this lives.
    /// Field order guarantees drop order: `_picture` -> `target` -> `device` after `Drop::drop` detaches root.
    pub(super) struct Over {
        _picture: ComPtr,
        target: ComPtr,
        device: ComPtr,
    }

    /// Loads `dcomp.dll` on demand so systems without DirectComposition still start cleanly.
    fn device() -> Result<ComPtr, String> {
        type Create = unsafe extern "system" fn(rendering: *mut c_void, of: *const GUID, to: *mut *mut c_void) -> HRESULT;
        // SAFETY: system `dcomp.dll` stays loaded for process lifetime; `DCompositionCreateDevice2` called per SDK contract.
        unsafe {
            let library = LoadLibraryExW(w!("dcomp.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).map_err(err("dcomp.dll"))?;
            let create: Create = std::mem::transmute(GetProcAddress(library, s!("DCompositionCreateDevice2")).ok_or("dcomp.dll without its function")?);
            let mut made = std::ptr::null_mut();
            create(std::ptr::null_mut(), &IID_DESKTOP_DEVICE, &mut made).ok().map_err(err("the desktop's composition"))?;
            if made.is_null() {
                return Err("the desktop's composition returned null".into());
            }
            Ok(ComPtr(made))
        }
    }

    impl Over {
        pub(super) fn new(window: usize, buffers: &IDXGISwapChain1) -> Result<Over, String> {
            let device = device()?;
            let content: IUnknown = buffers.cast().map_err(err("a picture on the window"))?;
            // SAFETY: valid HWND of this process and live DirectComposition interfaces verified against SDK `dcomp.h`.
            unsafe {
                let create_target: unsafe extern "system" fn(*mut c_void, HWND, BOOL, *mut *mut c_void) -> HRESULT =
                    std::mem::transmute(device.vtable_fn(VTABLE_DESKTOP_CREATE_TARGET_FOR_HWND));
                let mut target = std::ptr::null_mut();
                create_target(device.0, HWND(window as *mut _), BOOL(1), &mut target).ok().map_err(err("a place on the window"))?;
                if target.is_null() {
                    return Err("a place on the window returned null".into());
                }
                let target = ComPtr(target);

                let create_visual: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT =
                    std::mem::transmute(device.vtable_fn(VTABLE_DEVICE2_CREATE_VISUAL));
                let mut picture = std::ptr::null_mut();
                create_visual(device.0, &mut picture).ok().map_err(err("a picture on the window"))?;
                if picture.is_null() {
                    return Err("a picture on the window returned null".into());
                }
                let picture = ComPtr(picture);

                let set_content: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT =
                    std::mem::transmute(picture.vtable_fn(VTABLE_VISUAL_SET_CONTENT));
                set_content(picture.0, content.as_raw()).ok().map_err(err("a picture on the window"))?;

                let set_root: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT =
                    std::mem::transmute(target.vtable_fn(VTABLE_TARGET_SET_ROOT));
                set_root(target.0, picture.0).ok().map_err(err("a picture on the window"))?;

                let commit: unsafe extern "system" fn(*mut c_void) -> HRESULT =
                    std::mem::transmute(device.vtable_fn(VTABLE_DEVICE2_COMMIT));
                commit(device.0).ok().map_err(err("a picture on the window"))?;

                Ok(Over { _picture: picture, target, device })
            }
        }
    }

    impl Drop for Over {
        fn drop(&mut self) {
            // SAFETY: live DirectComposition target and device; detaches visual root before COM release.
            let gone = unsafe {
                let set_root: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT =
                    std::mem::transmute(self.target.vtable_fn(VTABLE_TARGET_SET_ROOT));
                let commit: unsafe extern "system" fn(*mut c_void) -> HRESULT =
                    std::mem::transmute(self.device.vtable_fn(VTABLE_DEVICE2_COMMIT));
                set_root(self.target.0, std::ptr::null_mut()).ok().and_then(|()| commit(self.device.0).ok())
            };
            if let Err(e) = gone {
                tracing::warn!("PC renderer: what lay on the window: {e}");
            }
        }
    }
}

/// `DXGI_ERROR_ACCESS_DENIED` (`0x887A002B`): another swap chain is still bound to this HWND.
const DXGI_ERROR_ACCESS_DENIED: HRESULT = HRESULT(0x887A_002B_u32 as i32);

/// Detached swap-chain handle + present parameters so `pc-generated` can invoke a blocking driver
/// `IDXGISwapChain3::Present` outside `Screen`'s `Mutex<State>` (`recompdev/tequila` `ca3dfe5e`).
pub(super) struct PresentTicket {
    swap: IDXGISwapChain3,
    window: usize,
    interval: u32,
    how: DXGI_PRESENT,
    held_vblanks: u32,
    drain_unshown: bool,
}

/// Raw result of an unlocked `IDXGISwapChain3::Present` call, finalized under `Mutex<State>`.
pub(super) struct PresentOutcome {
    pub(super) answer: HRESULT,
    interval: u32,
    how: DXGI_PRESENT,
}

impl PresentTicket {
    pub(super) fn present(self) -> PresentOutcome {
        // SAFETY: serialized against swap-chain lifecycle calls by `State::presenting` + `presented`;
        // `self.swap` holds a strong COM reference until `Present` returns.
        let answer = unsafe { self.swap.Present(self.interval, self.how) };
        if answer.is_ok() && answer.0 != DXGI_STATUS_OCCLUDED && self.drain_unshown {
            let _ = vblanks::drain_unshown(
                self.held_vblanks,
                self.interval > 0,
                || vblanks::swap_queued_flips(&self.swap),
                || vblanks::wait_window_vblank(self.window),
            );
        }
        PresentOutcome { answer, interval: self.interval, how: self.how }
    }
}

struct Chain {
    swap: IDXGISwapChain3,
    window: usize,
    size: [u32; 2],
    format: DXGI_FORMAT,
    /// A present need not wait for the screen's refresh (one of variable refresh follows it).
    tears: bool,
    /// Creation-time `DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT` state (immutable for `ResizeBuffers`).
    waitable: bool,
    latency: LatencyWaiter,
    views: ID3D12DescriptorHeap,
    targets: Vec<(ID3D12Resource, D3D12_CPU_DESCRIPTOR_HANDLE)>,
    /// As [`Laid::white`].
    white: f32,
    buffers: u32,
    /// They are Streamline's, which generates at their present ([`streamline`]).
    through: bool,
    /// They lie on the window and are not its own: it still has others that somebody holds.
    _lies: Option<over::Over>,
    /// Presents so far; what the last answered; how Windows brought them to the screen.
    presents: Cell<u64>,
    answered: Cell<i32>,
    brought: Cell<i32>,
}

impl Chain {
    fn new(device: &ID3D12Device, queue: &ID3D12CommandQueue, window: usize, size: [u32; 2], format: DXGI_FORMAT, fg_front: bool) -> Result<Chain, String> {
        // SAFETY: a plain creation.
        let factory: IDXGIFactory5 = unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)) }.map_err(err("a window's buffers"))?;
        let by_streamline = |rests| streamline::makes_buffers(&factory, rests).map(|by| by.and_then(|(front, queue)| Chain::made(device, &factory, (&front, &queue, streamline::BUFFERS), window, size, format, true, false)));
        match by_streamline(false) {
            Some(Ok(chain)) => {
                streamline::buffers_made();
                return Ok(chain);
            }
            Some(Err(why)) => streamline::retire(why),
            None => {}
        }
        let own = factory.cast().map_err(err("a window's buffers"))?;
        let buffers = buffer_count(fg_front);
        let plain = Chain::made(device, &factory, (&own, queue, buffers), window, size, format, false, fg_front);
        let Err(why) = &plain else { return plain };
        if let Some(Ok(chain)) = by_streamline(true) {
            // (What it had of the window did not go: its buffers show pictures all the same, and it makes none.)
            tracing::warn!("PC renderer: the window's buffers stay Streamline's, which does nothing with them");
            return Ok(Chain { through: false, ..chain });
        }
        // (Somebody holds the ones before, and nothing would be seen any more but the last picture in them.)
        match Chain::lies_on(device, &factory, (&own, queue), window, size, format, fg_front) {
            Ok(chain) => {
                tracing::warn!("PC renderer: the window has buffers already that another program holds ({why}): ours lie on it");
                Ok(chain)
            }
            Err(also) => {
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| tracing::warn!("PC renderer: buffers on the window: {also}"));
                plain
            }
        }
    }

    /// Buffers that Windows' desktop lays on a window which has others.
    fn lies_on(
        device: &ID3D12Device,
        factory: &IDXGIFactory5,
        (front, queue): (&IDXGIFactory2, &ID3D12CommandQueue),
        window: usize,
        size: [u32; 2],
        format: DXGI_FORMAT,
        fg_front: bool,
    ) -> Result<Chain, String> {
        let buffers = buffer_count(fg_front);
        let mut waitable = !on("DARNER_NO_WAITABLE_SWAPCHAIN");
        // SAFETY: plain creations for a window of this process.
        let swap = unsafe {
            match front.CreateSwapChainForComposition(queue, &described(size, format, buffers, false, waitable), None) {
                Ok(swap) => swap,
                Err(first_err) if waitable => {
                    tracing::warn!("PC renderer: waitable composition swap chain refused ({first_err}); retrying without frame latency waitable flag");
                    waitable = false;
                    front.CreateSwapChainForComposition(queue, &described(size, format, buffers, false, false), None).map_err(err("a window's buffers"))?
                }
                Err(e) => return Err(err("a window's buffers")(e)),
            }
        };
        let lies = over::Over::new(window, &swap)?;
        Chain::with(device, factory, swap, window, (size, format, buffers, false, waitable, false, fg_front), Some(lies))
    }

    /// `by`: whose factory and queue make them, and how many.
    #[allow(clippy::too_many_arguments)]
    fn made(
        device: &ID3D12Device,
        factory: &IDXGIFactory5,
        by: (&IDXGIFactory2, &ID3D12CommandQueue, u32),
        window: usize,
        size: [u32; 2],
        format: DXGI_FORMAT,
        through: bool,
        fg_front: bool,
    ) -> Result<Chain, String> {
        let (front, queue, buffers) = by;
        let hwnd = HWND(window as *mut _);
        // SAFETY: plain creations for a window of this process.
        let (tears, waitable, swap) = unsafe {
            let mut can = BOOL(0);
            let asked = factory.CheckFeatureSupport(DXGI_FEATURE_PRESENT_ALLOW_TEARING, (&raw mut can).cast(), size_of::<BOOL>() as u32);
            let tears = asked.is_ok() && can.as_bool() && tearing_wanted();
            let mut waitable = !through && !on("DARNER_NO_WAITABLE_SWAPCHAIN");
            let swap = match front.CreateSwapChainForHwnd(queue, hwnd, &described(size, format, buffers, tears, waitable), None, None) {
                Ok(swap) => swap,
                Err(first_err) if waitable && first_err.code() != DXGI_ERROR_ACCESS_DENIED => {
                    tracing::warn!("PC renderer: waitable swap chain refused ({first_err}); retrying without frame latency waitable flag");
                    waitable = false;
                    front.CreateSwapChainForHwnd(queue, hwnd, &described(size, format, buffers, tears, false), None, None).map_err(err("a window's buffers"))?
                }
                Err(e) => return Err(err("a window's buffers")(e)),
            };
            (tears, waitable, swap)
        };
        Chain::with(device, factory, swap, window, (size, format, buffers, tears, waitable, through, fg_front), None)
    }

    fn with(
        device: &ID3D12Device,
        factory: &IDXGIFactory5,
        swap: IDXGISwapChain1,
        window: usize,
        what: ([u32; 2], DXGI_FORMAT, u32, bool, bool, bool, bool),
        lies: Option<over::Over>,
    ) -> Result<Chain, String> {
        let (size, format, buffers, tears, waitable, through, fg_front) = what;
        // SAFETY: plain creations for a window of this process.
        let mut chain = unsafe {
            // (Alt+Enter is the window's own affair: what DXGI makes of it shows nothing of a chain like this.)
            if let Err(e) = factory.MakeWindowAssociation(HWND(window as *mut _), DXGI_MWA_NO_ALT_ENTER) {
                tracing::warn!("PC renderer: DXGI still handles Alt+Enter: {e}");
            }
            let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: buffers, ..Default::default() };
            let views = device.CreateDescriptorHeap(&desc).map_err(err("views of a window's buffers"))?;
            let swap = swap.cast::<IDXGISwapChain3>().map_err(err("a window's buffers"))?;
            let latency = if waitable { LatencyWaiter::attach(&swap, fg_front) } else { LatencyWaiter::disabled() };
            Chain { swap, window, size, format, tears, waitable, latency, views, targets: Vec::new(), white: 0.0, buffers, through, _lies: lies, presents: Cell::new(0), answered: Cell::new(0), brought: Cell::new(-1) }
        };
        chain.take(device)?;
        let tearing = chain.past_refresh() && (fg_front || refresh::interval() == 0);
        publish_vrr_target(window, tearing);
        let _ = vblanks::update_vrr_floor(window, tearing);
        let cap = chain.latency.cap().map_or(String::new(), |n| format!(", waitable latency cap {n}"));
        tracing::info!(
            "PC renderer: the window shows {}x{} of format {}, {buffers} buffers, on a screen of {:?}{}{cap}",
            size[0],
            size[1],
            format.0,
            window::screens_size().unwrap_or_default(),
            if chain.past_refresh() { ", not held by the screen's refresh" } else { "" }
        );
        Ok(chain)
    }

    /// The buffers as they are now.
    fn take(&mut self, device: &ID3D12Device) -> Result<(), String> {
        // SAFETY: views of live buffers in a heap that has room for them.
        unsafe {
            let first = self.views.GetCPUDescriptorHandleForHeapStart().ptr;
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize;
            for i in 0..self.buffers {
                let buffer: ID3D12Resource = self.swap.GetBuffer(i).map_err(err("a window's buffer"))?;
                let view = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: first + step * i as usize };
                let desc = D3D12_RENDER_TARGET_VIEW_DESC { Format: self.format, ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D, ..Default::default() };
                device.CreateRenderTargetView(&buffer, Some(&desc), view);
                self.targets.push((buffer, view));
            }
        }
        self.white = hdr::dress(&self.swap);
        Ok(())
    }

    /// The engine's picture has another size or format. (The card is through with every present.)
    fn change(&mut self, device: &ID3D12Device, size: [u32; 2], format: DXGI_FORMAT) -> Result<(), String> {
        self.latency.pause_sim_for_resize();
        vblanks::invalidate_cache();
        self.targets.clear();
        // SAFETY: nobody has a buffer any more; creation-time waitable flag is preserved verbatim.
        let resized = unsafe { self.swap.ResizeBuffers(self.buffers, size[0], size[1], format, flags(self.tears, self.waitable)) }.map_err(err("a window's buffers in another size"));
        self.latency.on_resize();
        resized?;
        (self.size, self.format) = (size, format);
        self.take(device)?;
        let tearing = self.past_refresh() && refresh::interval() == 0;
        publish_vrr_target(self.window, tearing);
        let _ = vblanks::update_vrr_floor(self.window, tearing);
        tracing::info!("PC renderer: the window shows {}x{} of format {} now", size[0], size[1], format.0);
        Ok(())
    }

    /// Whether a present goes past the screen's refresh. Pictures larger than the screen the window is on now are left to the desktop, which makes them
    /// smaller.
    pub(super) fn past_refresh(&self) -> bool {
        self.tears && !window::larger_than_screen(self.size)
    }

    /// Prepares a present under `Mutex<State>` and drains/caps the waitable flip queue.
    /// `paced`: a thread of ours sees to the time, and nobody waits here.
    pub(super) fn prepare_present(&self, paced: bool) -> PresentTicket {
        self.prepare_present_with(paced, paced, false)
    }

    fn prepare_present_with(&self, paced: bool, generating: bool, warping: bool) -> PresentTicket {
        let fg_active = paced || generating;
        let even = !fg_active && refresh::wait(self.swap.as_raw() as usize, self.window, frames::drawn());
        let base_interval = if paced { 0 } else { refresh::interval() };
        let (base_interval, how) = match (base_interval, !even && self.past_refresh()) {
            (0, true) => (0, DXGI_PRESENT_ALLOW_TEARING),
            (n, _) => (n, DXGI_PRESENT(0)),
        };
        if !paced {
            let tearing = how == DXGI_PRESENT_ALLOW_TEARING;
            publish_vrr_target(self.window, tearing);
            let _ = vblanks::update_vrr_floor(self.window, tearing);
        }
        // `tequila ef01cac`: whenever Frame Generation (FSR, DLSS, Streamline, or XeSS) is active,
        // never engage multi-vblank divisor holds (`vblanks::held` always stays disengaged).
        let (held_vblanks, interval) = if !fg_active && base_interval > 0 && how.0 == 0 && !even && vblanks::enabled() {
            let cap_fps = frames::most();
            let cap_interval = cap_fps.map_or(Duration::ZERO, |fps| Duration::from_secs(1) / fps.max(1));
            let presenting = vblanks::Presenting {
                vsync: true,
                tearing: false,
                generating: fg_active,
                warping,
                cap_pacing: cap_fps.is_some(),
            };
            match vblanks::held(presenting, || vblanks::window_refresh(self.window), || cap_interval) {
                Some((k, refresh)) => {
                    vblanks::say(k, Some(refresh), cap_interval);
                    (k, vblanks::effective_sync(base_interval, k))
                }
                None => {
                    vblanks::say(1, None, cap_interval);
                    (1, base_interval)
                }
            }
        } else {
            (1, base_interval)
        };
        // Waitable flip-queue cap on non-Streamline, non-Reflex/AL2-sleeping, non-FG-paced presents
        // (skips cleanly if `reflex::tick_begins()` already acquired this frame's waitable permit!).
        self.latency.wait(paced, reflex::driver_pacing_active());
        let waitable_capped_to_one = self.latency.cap() == Some(1);
        let drain_unshown = !fg_active && how.0 == 0 && vblanks::should_drain_unshown(held_vblanks, interval, waitable_capped_to_one);
        PresentTicket { swap: self.swap.clone(), window: self.window, interval, how, held_vblanks, drain_unshown }
    }

    /// Finalizes telemetry and waitable latency policy after [`PresentTicket::present`] completes.
    pub(super) fn finish_present(&self, outcome: PresentOutcome) -> Result<(), String> {
        let PresentOutcome { answer, interval, how } = outcome;
        self.latency.on_present_result(answer.0, answer.is_ok());
        // (Some answers are no failures and yet say that nothing was seen.)
        if answer.is_ok() && self.answered.replace(answer.0) != answer.0 {
            tracing::info!("PC renderer: a present answers {:#010x} now (0: shown; 0x087a0001: nobody sees the window)", answer.0);
        }
        self.says_how(interval, how);
        answer.ok().map_err(err("a present"))
    }

    /// `paced`: a thread of ours sees to the time, and nobody waits here.
    #[cfg_attr(not(test), allow(dead_code))]
    fn present(&self, paced: bool) -> Result<(), String> {
        self.present_with(paced, paced, false)
    }

    fn present_with(&self, paced: bool, generating: bool, warping: bool) -> Result<(), String> {
        let outcome = self.prepare_present_with(paced, generating, warping).present();
        self.finish_present(outcome)
    }

    /// Says in the log how Windows brings the pictures to the screen, when that changes.
    fn says_how(&self, interval: u32, how: DXGI_PRESENT) {
        /// It is asked on the first present and with every so many presents thereafter.
        const ASKS: u64 = 64;
        let n = self.presents.get() + 1;
        self.presents.set(n);
        if self.through || (n != 1 && !n.is_multiple_of(ASKS)) {
            return;
        }
        let mut now = DXGI_FRAME_STATISTICS_MEDIA::default();
        // SAFETY: a plain question about the window's own buffers. (Without an answer nothing is said.)
        if unsafe { self.swap.cast::<IDXGISwapChainMedia>().and_then(|media| media.GetFrameStatisticsMedia(&mut now)) }.is_err() {
            return;
        }
        let mode = now.CompositionMode;
        LAST_PRESENTATION_MODE.store(mode.0, std::sync::atomic::Ordering::Relaxed);
        if self.brought.replace(mode.0) != mode.0 {
            let by = match mode {
                DXGI_FRAME_PRESENTATION_MODE_COMPOSED => "the desktop composes them",
                DXGI_FRAME_PRESENTATION_MODE_OVERLAY => "the display's own hardware lays them on the screen",
                DXGI_FRAME_PRESENTATION_MODE_NONE => "neither the desktop nor an overlay",
                _ => "Windows could not compose them",
            };
            tracing::info!("PC renderer: how the window's pictures get to the screen: {by} ({}); {}x{}, interval {interval}, flags {:#x}", mode.0, self.size[0], self.size[1], how.0);
        }
    }
}

/// Most recently observed `DXGI_FRAME_PRESENTATION_MODE` (`-1` = not yet reported).
static LAST_PRESENTATION_MODE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

#[allow(dead_code)]
pub(crate) fn presentation_mode() -> Option<i32> {
    let m = LAST_PRESENTATION_MODE.load(std::sync::atomic::Ordering::Relaxed);
    (m >= 0).then_some(m)
}

pub(super) fn on(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true"))
}

/// Parses tearing policy (`Water 0.4.0 a41a3a2` + Solstice Studio `DARNER_TEARING`):
/// defaults `DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING` ON across native, FSR, DLSS, and XeSS FG so
/// FreeSync / G-Sync MPO Independent Flip can track every frame (`DARNER_TEARING=0`, `DARNER_NO_TEARING=1`,
/// or `DARNER_XESS_ALLOW_TEARING=0` when XeSS FG is selected disables it).
fn parse_tearing_wanted(darner_tearing: Option<&str>, no_tearing: Option<&str>, xess_fg: bool, xess_tearing: Option<&str>) -> bool {
    let is_off = |raw: Option<&str>| raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"));
    let is_on = |raw: Option<&str>| raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"));
    if is_off(darner_tearing) || is_on(no_tearing) {
        return false;
    }
    if xess_fg && is_off(xess_tearing) {
        return false;
    }
    true
}

fn tearing_wanted() -> bool {
    let (_, who, _) = generate::stands();
    let xess_fg = matches!(who, generate::Generator::Later("XeSS"));
    let xess_env = std::env::var("DARNER_XESS_ALLOW_TEARING").ok().or_else(|| std::env::var("LARP_XESS_ALLOW_TEARING").ok());
    parse_tearing_wanted(
        std::env::var("DARNER_TEARING").ok().as_deref(),
        std::env::var("DARNER_NO_TEARING").ok().as_deref(),
        xess_fg,
        xess_env.as_deref(),
    )
}

fn described(size: [u32; 2], format: DXGI_FORMAT, buffers: u32, tears: bool, waitable: bool) -> DXGI_SWAP_CHAIN_DESC1 {
    DXGI_SWAP_CHAIN_DESC1 {
        Width: size[0],
        Height: size[1],
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: buffers,
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
        Flags: flags(tears, waitable).0 as u32,
        ..Default::default()
    }
}

fn flags(tears: bool, waitable: bool) -> DXGI_SWAP_CHAIN_FLAG {
    let mut f = DXGI_SWAP_CHAIN_FLAG(0);
    if tears {
        f |= DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING;
    }
    if waitable {
        f |= DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT;
    }
    f
}

// ---------------------------------------------------------------------------
// The draw
// ---------------------------------------------------------------------------

/// A picture of the engine's.
struct Part<'a> {
    texture: &'a ID3D12Resource,
    format: DXGI_FORMAT,
    /// It is made for a screen in HDR.
    bright: bool,
}

/// What the window is to show.
struct Laid<'a> {
    under: Part<'a>,
    over: Option<Part<'a>>,
    /// On a screen in HDR: how bright white is that nobody made for it (nits). 0: the screen is none.
    white: f32,
}

struct Pass {
    signature: ID3D12RootSignature,
    /// Two views for each picture that is drawn, up to [`OF_ONE`] per in-flight list ([`PICTURES`] total).
    views: ID3D12DescriptorHeap,
    /// The pipelines for each format of a window: for the pictures, for a panel (true).
    made: Vec<((DXGI_FORMAT, bool), ID3D12PipelineState)>,
    /// What the player wants of the picture.
    wanted: fn() -> Wanted,
}

impl Pass {
    fn new(device: &ID3D12Device) -> Result<Pass, String> {
        let parameters = [
            D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER1_0 { Constants: D3D12_ROOT_CONSTANTS { Num32BitValues: 15, ..Default::default() } },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
            // A panel's texels.
            D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
                Anonymous: D3D12_ROOT_PARAMETER1_0 { Descriptor: D3D12_ROOT_DESCRIPTOR1::default() },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
        ];
        let stretch = [D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            MaxLOD: D3D12_FLOAT32_MAX,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            ..Default::default()
        }];
        let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
                Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                    NumParameters: parameters.len() as u32,
                    pParameters: parameters.as_ptr(),
                    NumStaticSamplers: 1,
                    pStaticSamplers: stretch.as_ptr(),
                    Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED,
                },
            },
        };
        // SAFETY: descriptions that live for the calls.
        unsafe {
            let mut blob = None;
            D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).map_err(err("the present's root signature"))?;
            let blob = blob.ok_or("no root signature for the present")?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let heap = D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 2 * PICTURES,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                ..Default::default()
            };
            Ok(Pass {
                signature: device.CreateRootSignature(0, bytes).map_err(err("the present's root signature"))?,
                views: device.CreateDescriptorHeap(&heap).map_err(err("views for the present"))?,
                made: Vec::new(),
                wanted: Wanted::now,
            })
        }
    }

    fn pipeline(&mut self, device: &ID3D12Device, format: DXGI_FORMAT, pane: bool) -> Result<ID3D12PipelineState, String> {
        if let Some((_, p)) = self.made.iter().find(|(of, _)| *of == (format, pane)) {
            return Ok(p.clone());
        }
        let code = |c: &[u8]| D3D12_SHADER_BYTECODE { pShaderBytecode: c.as_ptr().cast(), BytecodeLength: c.len() };
        let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            pRootSignature: ManuallyDrop::new(Some(self.signature.clone())),
            VS: code(CORNER),
            PS: code(if pane { PANE } else { TEXEL }),
            SampleMask: u32::MAX,
            RasterizerState: D3D12_RASTERIZER_DESC { FillMode: D3D12_FILL_MODE_SOLID, CullMode: D3D12_CULL_MODE_NONE, ..Default::default() },
            PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            NumRenderTargets: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        desc.RTVFormats[0] = format;
        let blend = &mut desc.BlendState.RenderTarget[0];
        blend.RenderTargetWriteMask = D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8;
        if pane {
            // (Its colours are multiplied by how much it covers.)
            blend.BlendEnable = true.into();
            (blend.SrcBlend, blend.DestBlend, blend.BlendOp) = (D3D12_BLEND_ONE, D3D12_BLEND_INV_SRC_ALPHA, D3D12_BLEND_OP_ADD);
            (blend.SrcBlendAlpha, blend.DestBlendAlpha, blend.BlendOpAlpha) = (D3D12_BLEND_ZERO, D3D12_BLEND_ONE, D3D12_BLEND_OP_ADD);
        }
        // SAFETY: a description that lives for the call, with programs of ours.
        let made = unsafe { device.CreateGraphicsPipelineState::<ID3D12PipelineState>(&desc) };
        // SAFETY: the reference it took above, once.
        unsafe { ManuallyDrop::drop(&mut desc.pRootSignature) };
        let made = made.map_err(err("the present's pipeline"))?;
        self.made.push(((format, pane), made.clone()));
        Ok(made)
    }

    /// Lays a panel over what [`Self::draw`] has drawn; its texels are at `sheet` for the card. `white`: as [`Laid::white`].
    ///
    /// # Safety
    /// The list [`Self::draw`] was called with last, still open; the sheet lives until it has run.
    unsafe fn lay(
        &mut self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList7,
        format: DXGI_FORMAT,
        pane: &Pane,
        sheet: u64,
        white: f32,
    ) -> Result<(), String> {
        let pipeline = self.pipeline(device, format, true)?;
        let ([x, y], [width, height]) = (pane.at, pane.size);
        let constants = [x, y, width, height, white.to_bits()];
        let room = RECT { left: x as i32, top: y as i32, right: (x + width) as i32, bottom: (y + height) as i32 };
        // SAFETY: the caller's.
        unsafe {
            list.SetPipelineState(&pipeline);
            list.SetGraphicsRoot32BitConstants(0, constants.len() as u32, constants.as_ptr().cast(), 0);
            list.SetGraphicsRootShaderResourceView(1, sheet);
            list.RSSetScissorRects(&[room]);
            list.DrawInstanced(3, 1, 0, 0);
        }
        Ok(())
    }

    /// Draws it, a picture of the size `picture`, into `target`, a buffer as `canvas` says and of `format`. `n`: the list's place. `shown`: the window shows
    /// this one (what is only for Streamline says nothing of where the interface is).
    ///
    /// # Safety
    /// An open list; the pictures lie as the renderer leaves them (`layouts.rs`), and live until it has run.
    #[allow(clippy::too_many_arguments)]
    unsafe fn draw(
        &mut self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList7,
        n: u32,
        target: D3D12_CPU_DESCRIPTOR_HANDLE,
        canvas: Canvas,
        picture: [u32; 2],
        format: DXGI_FORMAT,
        laid: &Laid,
        shown: bool,
    ) -> Result<(), String> {
        const COVERED: u32 = 1;
        const UNDER_IS_PLAIN: u32 = 2;
        const OVER_IS_PLAIN: u32 = 4;
        let pipeline = self.pipeline(device, format, false)?;
        let slot = 2 * (n % PICTURES);
        // SAFETY: the caller's; the slots are this list's alone.
        unsafe {
            let first = self.views.GetCPUDescriptorHandleForHeapStart().ptr;
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            for (i, part) in [Some(&laid.under), laid.over.as_ref()].into_iter().enumerate() {
                let Some(part) = part else { continue };
                let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: part.format,
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } },
                };
                let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: first + step * (slot as usize + i) };
                device.CreateShaderResourceView(part.texture, Some(&desc), at);
            }
            let bright = laid.white > 0.0;
            let mut what = 0;
            if bright && !laid.under.bright {
                what |= UNDER_IS_PLAIN;
            }
            if let Some(over) = &laid.over {
                what |= COVERED | if bright && !over.bright { OVER_IS_PLAIN } else { 0 };
            }
            let wanted = (self.wanted)();
            let size = canvas.picture;
            let own = laid.over.as_ref().map_or(size, |over| {
                let desc = over.texture.GetDesc();
                [desc.Width as u32, desc.Height]
            });
            let places = wanted.places(size, own);
            if shown {
                darner_input::interface_at(canvas.interface(places[0]));
            }
            let [fit, radar, edge] = places.map(f32::to_bits);
            let [left, top] = canvas.at.map(|n| (n as f32).to_bits());
            // (Only beside an interface there is something to make black.)
            let beside = if places[0] < 1.0 && laid.over.is_some() { canvas::beside() } else { 0.0 };
            let by = picture[0] as f32 / size[0] as f32;
            let [width, height] = size.map(|n| (n as f32).to_bits());
            let constants =
                [slot, slot + 1, what, laid.white.to_bits(), width, height, wanted.times().to_bits(), fit, radar, edge, left, top, by.to_bits(), beside.to_bits(), wanted.lift.to_bits()];
            list.SetDescriptorHeaps(&[Some(self.views.clone())]);
            list.SetGraphicsRootSignature(&self.signature);
            list.SetPipelineState(&pipeline);
            list.SetGraphicsRoot32BitConstants(0, constants.len() as u32, constants.as_ptr().cast(), 0);
            list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            list.RSSetViewports(&[D3D12_VIEWPORT { Width: canvas.size[0] as f32, Height: canvas.size[1] as f32, MaxDepth: 1.0, ..Default::default() }]);
            list.RSSetScissorRects(&[RECT { right: canvas.size[0] as i32, bottom: canvas.size[1] as i32, ..Default::default() }]);
            list.OMSetRenderTargets(1, Some(&target), false, None);
            list.DrawInstanced(3, 1, 0, 0);
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Pictures of the window for the test scenes
// ---------------------------------------------------------------------------

/// For whoever asked for one ([`pictures`]).
pub(super) struct Asked;

impl Shots for Asked {
    fn wants(&self, frame: u64) -> bool {
        pictures::wanted(frame) || super::capture::wanted(frame)
    }

    fn wants_plain(&self, frame: u64) -> bool {
        pictures::wanted(frame)
    }

    fn take(&self, frame: u64, shot: Shot) {
        let result = shot_to_rgb(&shot);
        let wants_cap = super::capture::wanted(frame);
        if pictures::wanted(frame) {
            let cap_copy = wants_cap.then(|| result.clone());
            pictures::give(frame, result);
            if let Some(copy) = cap_copy {
                super::capture::give(frame, copy);
            }
        } else if wants_cap {
            super::capture::give(frame, result);
        }
    }
}

/// Converts a swap-chain backbuffer [`Shot`] (SDR 8-bit or HDR 10-bit PQ) into tightly packed RGB8 texels.
pub(super) fn shot_to_rgb(shot: &Shot) -> Result<([u32; 2], Vec<u8>), String> {
    let [width, height] = shot.size.map(|n| n as usize);
    let order = if shot.format == DXGI_FORMAT_B8G8R8A8_UNORM { [2, 1, 0] } else { [0, 1, 2] };
    let texels = plain(shot).map(|rows| {
        let rows = rows.chunks(shot.pitch).take(height).flat_map(|row| row[..4 * width].chunks_exact(4));
        rows.flat_map(|t| order.map(|c| t[c])).collect()
    });
    let why = || format!("a picture of format {} is not written down", shot.format.0);
    texels.map(|texels| (shot.size, texels)).ok_or_else(why)
}

/// The picture with eight bits a colour, as an ordinary screen would show it.
fn plain(shot: &Shot) -> Option<Vec<u8>> {
    match shot.format {
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM => Some(shot.rows.clone()),
        DXGI_FORMAT_R10G10B10A2_UNORM => {
            let word = |w: &[u8]| {
                let w = u32::from_le_bytes([w[0], w[1], w[2], w[3]]);
                let c = [w & 1023, w >> 10 & 1023, w >> 20 & 1023].map(|c| f64::from(c) / 1023.0);
                let [r, g, b] = if shot.white > 0.0 { dimmed(c, f64::from(shot.white)) } else { c }.map(|c| (c * 255.0).round() as u8);
                [r, g, b, 255]
            };
            Some(shot.rows.chunks_exact(4).flat_map(word).collect())
        }
        _ => None,
    }
}

/// A colour for a screen in HDR as an ordinary one shows it, where white is `white` nits: brighter ones are white.
fn dimmed(c: [f64; 3], white: f64) -> [f64; 3] {
    let nits = c.map(|c| {
        let p = c.powf(1.0 / 78.84375);
        10000.0 * ((p - 0.8359375).max(0.0) / (18.8515625 - 18.6875 * p)).powf(1.0 / 0.1593017578125)
    });
    // BT.2020 to BT.709.
    const NARROW: [[f64; 3]; 3] = [[1.6604910, -0.5876411, -0.0728499], [-0.1245505, 1.1328999, -0.0083494], [-0.0181508, -0.1005789, 1.1187297]];
    NARROW.map(|row| (row.iter().zip(nits).map(|(m, n)| m * n).sum::<f64>() / white).clamp(0.0, 1.0).powf(1.0 / 2.2))
}

#[cfg(test)]
#[path = "screen_tests.rs"]
mod tests;

#[cfg(test)]
mod over_tests {
    use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, WINDOW_EX_STYLE, WS_POPUP};

    use super::super::testgpu::Gpu;
    use super::*;

    struct Never;
    impl Shots for Never {
        fn wants(&self, _: u64) -> bool {
            false
        }
        fn take(&self, _: u64, _: Shot) {
            unreachable!()
        }
    }

    fn hidden([width, height]: [u32; 2]) -> Option<usize> {
        // SAFETY: plain hidden test window using system STATIC class.
        unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!(""), WS_POPUP, 0, 0, width as i32, height as i32, None, None, None, None) }
            .ok()
            .map(|h| h.0 as usize)
    }

    /// An overlay that keeps the window's old swap chain when `let_go()` drops it:
    /// DirectComposition fallback shows new buffers cleanly (with waitable latency cap preserved),
    /// and returns to a native HWND swap chain once the external holder drops its reference.
    #[test]
    fn a_window_whose_old_buffers_somebody_holds_shows_new_ones() {
        fn the_window(size: [u32; 2]) -> Option<usize> {
            static ONE: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
            *ONE.get_or_init(|| hidden(size))
        }
        let Some(gpu) = Gpu::get() else { return };
        let textures = Arc::new(Textures::new(&gpu.device).unwrap());
        let screen = Screen::new(&gpu.device, gpu.queue.clone(), textures.clone(), Box::new(Never), the_window, |_| Vec::new()).unwrap();
        let scene = 0x100usize;
        let _held = textures.of(scene, &[3, 0, 0, 0, 64, 0, 32, 1 | 1 << 16, 28, 1, 0, 0, 5, 0]).unwrap();
        let plane = Plane { token: 0, count: 1, resources: &scene, part: [0; 2], colours: 0, rest: [0; 7] };
        // SAFETY: `plane` and `scene` outlive every `show` call.
        let show = || (0..5).for_each(|_| unsafe { screen.show(1, &plane) });
        let anew = || {
            let mut s = lock(&screen.0);
            s.settle().unwrap();
            s.let_go();
        };
        let state = || {
            let s = lock(&screen.0);
            (s.chain.as_ref().map(|c| (c._lies.is_some(), c.size, c.presents.get(), c.waitable)), s.whys.clone())
        };
        show();
        assert_eq!(state(), (Some((false, [64, 32], 5, true)), Default::default()));
        let somebody = lock(&screen.0).chain.as_ref().unwrap().swap.clone();
        anew();
        show();
        assert_eq!(state(), (Some((true, [64, 32], 5, true)), Default::default()), "they lie on it");
        // Once more, and when the external holder releases the old swap chain, native HWND buffers return.
        anew();
        show();
        assert_eq!(state(), (Some((true, [64, 32], 5, true)), Default::default()));
        drop(somebody);
        anew();
        show();
        assert_eq!(state(), (Some((false, [64, 32], 5, true)), Default::default()));
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }
}

#[cfg(test)]
mod wave6c_tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, WINDOW_EX_STYLE, WS_POPUP};

    use super::super::testgpu::Gpu;
    use super::*;

    struct Never;
    impl Shots for Never {
        fn wants(&self, _: u64) -> bool {
            false
        }
        fn take(&self, _: u64, _: Shot) {
            unreachable!()
        }
    }

    fn hidden([width, height]: [u32; 2]) -> Option<usize> {
        // SAFETY: plain hidden test window using system STATIC class.
        unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!(""), WS_POPUP, 0, 0, width as i32, height as i32, None, None, None, None) }
            .ok()
            .map(|h| h.0 as usize)
    }

    fn settle_queue(device: &ID3D12Device, queue: &ID3D12CommandQueue) {
        // SAFETY: fence signal + wait drains in-flight `Present` work before raw `Chain` teardown under `HUSTLER_D3D_DEBUG=1`.
        unsafe {
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("fence");
            queue.Signal(&fence, 1).expect("signal");
            fence.SetEventOnCompletion(1, Default::default()).expect("wait");
        }
    }

    #[test]
    fn fg_swapchain_uses_four_buffers_and_non_fg_uses_three() {
        assert_eq!(buffer_count(false), 3);
        assert_eq!(buffer_count(true), 4);
        assert_eq!(FG_BUFFERS, streamline::BUFFERS);

        let Some(gpu) = Gpu::get() else { return };
        let non_fg_window = hidden([64, 32]).expect("hidden window");
        let non_fg = Chain::new(&gpu.device, &gpu.queue, non_fg_window, [64, 32], DXGI_FORMAT_R8G8B8A8_UNORM, false).unwrap();
        // SAFETY: plain query on a live swap chain.
        let non_fg_desc = unsafe { non_fg.swap.GetDesc1() }.unwrap();
        assert_eq!((non_fg.buffers, non_fg.targets.len(), non_fg_desc.BufferCount, non_fg.latency.cap()), (3, 3, 3, Some(1)));
        non_fg.present(false).unwrap();
        settle_queue(&gpu.device, &gpu.queue);
        drop(non_fg);

        let fg_window = hidden([64, 32]).expect("hidden fg window");
        let mut fg_front = Front::new(&gpu.device).unwrap();
        let fg = Chain::new(&gpu.device, &fg_front.queue, fg_window, [64, 32], DXGI_FORMAT_R8G8B8A8_UNORM, true).unwrap();
        // SAFETY: plain query on a live swap chain.
        let fg_desc = unsafe { fg.swap.GetDesc1() }.unwrap();
        assert_eq!((fg.buffers, fg.targets.len(), fg_desc.BufferCount, fg.latency.cap()), (4, 4, 4, Some(2)));
        // Detached PresentTicket path used by unlocked `pc-generated` presents.
        let ticket = fg.prepare_present(true);
        let outcome = ticket.present();
        fg.finish_present(outcome).unwrap();

        // DirectComposition fallback with `fg_front = true` also allocates 4 buffers + latency cap 2.
        let factory: IDXGIFactory5 = unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)) }.unwrap();
        let own: IDXGIFactory2 = factory.cast().unwrap();
        let comp = Chain::lies_on(&gpu.device, &factory, (&own, &fg_front.queue), fg_window, [64, 32], DXGI_FORMAT_R8G8B8A8_UNORM, true).unwrap();
        // SAFETY: plain query on a live swap chain.
        let comp_desc = unsafe { comp.swap.GetDesc1() }.unwrap();
        assert_eq!((comp.buffers, comp.targets.len(), comp_desc.BufferCount, comp.latency.cap()), (4, 4, 4, Some(2)));
        fg_front.air.settle(&fg_front.queue).unwrap();
        drop(comp);
        drop(fg);

        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    #[test]
    fn unlocked_fg_present_allows_concurrent_state_access_and_serializes_resize_wait() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Arc::new(Textures::new(&gpu.device).unwrap());
        let screen = Screen::new(&gpu.device, gpu.queue.clone(), textures, Box::new(Never), hidden, |_| Vec::new()).unwrap();

        // Fast path: `wait_present()` does not block when no unlocked Present is in flight.
        {
            let mut locked = Locked::new(&screen.0);
            assert!(!locked.presenting);
            locked.wait_present();
        }

        // Simulate `paces()` setting `presenting = true` and dropping `Mutex<State>` across driver `Present`.
        {
            let mut s = lock(&screen.0);
            s.presenting = true;
        }

        // While unlocked driver Present is in flight, the engine thread can acquire `State` immediately without stalling!
        let concurrent = Arc::clone(&screen.0);
        let fast_read = std::thread::spawn(move || {
            let s = lock(&concurrent);
            s.presenting
        })
        .join()
        .unwrap();
        assert!(fast_read, "engine thread must acquire State immediately while FG Present runs unlocked");

        // Rare swap-chain lifecycle path (`wait_present()`) MUST wait until `presenting` clears + notifies.
        let waiter_done = Arc::new(AtomicBool::new(false));
        let waiter_screen = Arc::clone(&screen.0);
        let waiter_flag = Arc::clone(&waiter_done);
        let waiter = std::thread::spawn(move || {
            let mut locked = Locked::new(&waiter_screen);
            locked.wait_present();
            assert!(!locked.presenting);
            waiter_flag.store(true, Ordering::Release);
        });

        std::thread::sleep(Duration::from_millis(25));
        assert!(!waiter_done.load(Ordering::Acquire), "wait_present() must block until unlocked FG Present finishes");

        {
            let mut s = lock(&screen.0);
            s.presenting = false;
            s.presented.notify_all();
        }
        waiter.join().unwrap();
        assert!(waiter_done.load(Ordering::Acquire));

        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    #[test]
    fn sim_origin_waitable_slot_wakes_immediately_on_retire_and_avoids_double_wait() {
        assert!(parse_sim_latency_wait(None));
        assert!(parse_sim_latency_wait(Some("1")));
        assert!(!parse_sim_latency_wait(Some("0")));
        assert!(!parse_sim_latency_wait(Some("off")));

        // 1. Cancellation safety: a sleeping `wait_once()` wakes immediately on `pause_or_retire()`.
        // SAFETY: unnamed unsignaled manual-reset event simulating an unsignaled DXGI waitable object.
        let fake_waitable = unsafe { CreateEventW(None, true, false, None) }.unwrap();
        let slot = SimLatencySlot::new(fake_waitable.0 as usize).unwrap();
        let worker_slot = Arc::clone(&slot);
        let started = Instant::now();
        let handle = std::thread::spawn(move || worker_slot.wait_once());
        std::thread::sleep(Duration::from_millis(5));
        slot.pause_or_retire();
        let waited = handle.join().unwrap();
        assert!(!waited, "canceled wait must return false");
        assert!(started.elapsed() < Duration::from_millis(40), "retire must wake WaitForMultipleObjects before timeout");

        // 2. Resume after resize + 1:1 semaphore discipline: signaled waitable succeeds once and
        // subsequent tick calls do not double-consume until `sim_waited` is cleared at Present.
        slot.resume_after_resize();
        // SAFETY: live test event.
        unsafe { SetEvent(fake_waitable) }.unwrap();
        assert!(slot.wait_once());
        assert!(slot.sim_waited.load(Acquire));
        // Second call before Present returns true immediately without consuming another semaphore permit.
        // SAFETY: clear event to prove second `wait_once()` never blocks on it!
        unsafe { ResetEvent(fake_waitable) }.unwrap();
        assert!(slot.wait_once());
        assert!(slot.sim_waited.swap(false, AcqRel));
        // After Present clears `sim_waited` and bypass is set (occluded), wait_once returns false immediately.
        slot.bypass.store(true, Release);
        assert!(!slot.wait_once());
        drop(slot);
        // SAFETY: closed once after `SimLatencySlot` dropped.
        let _ = unsafe { CloseHandle(fake_waitable) };

        // 3. Live RX 6950 XT swapchain test: non-FG chain registers `SIM_SLOT`, sim_wait_before_tick()
        // acquires permit cleanly, Present skips double-wait, and dropping Chain retires its `SIM_SLOT`.
        let Some(gpu) = Gpu::get() else { return };
        let win = hidden([64, 32]).expect("hidden window");
        let chain = Chain::new(&gpu.device, &gpu.queue, win, [64, 32], DXGI_FORMAT_R8G8B8A8_UNORM, false).unwrap();
        let chain_slot = Arc::clone(chain.latency.sim_slot.as_ref().expect("non-FG chain registers SimLatencySlot"));
        assert!(chain_slot.wait_once(), "live non-FG swapchain must signal Sim-Origin waitable object");
        assert!(chain_slot.sim_waited.load(Acquire));
        chain.present(false).unwrap();
        assert!(!chain_slot.sim_waited.load(Acquire), "Present must consume sim_waited flag");
        settle_queue(&gpu.device, &gpu.queue);
        drop(chain);
        assert!(chain_slot.retired.load(Acquire), "dropping non-FG Chain must retire its SimLatencySlot");
        assert!(
            !SIM_SLOT.lock().unwrap().as_ref().is_some_and(|g| Arc::ptr_eq(g, &chain_slot)),
            "dropping non-FG Chain must unregister its slot from SIM_SLOT"
        );
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    #[test]
    fn latency_waiter_skips_present_wait_on_mid_frame_paced_or_driver_transition() {
        // Auto-reset event: if `LatencyWaiter::wait` ever fell through to `WaitForSingleObject`,
        // it would consume the single signal and leave the event unsignaled!
        // SAFETY: unnamed signaled auto-reset Win32 event owned exclusively by this test.
        let permit = unsafe { CreateEventW(None, false, true, None) }.unwrap();
        let raw = permit.0 as usize;
        let slot = SimLatencySlot::new(raw).unwrap();
        let waiter = LatencyWaiter { handle: raw, sim_slot: Some(Arc::clone(&slot)), policy: RefCell::new(LatencyPolicy::new(true, 1)) };

        // 1. Mid-frame `paced = true` transition after Sim-Origin already consumed this frame's permit.
        slot.sim_waited.store(true, Release);
        waiter.wait(true, false);
        assert!(!slot.sim_waited.load(Acquire), "sim_waited must be cleared");
        // Permit must still be signaled (NOT double-consumed by a fall-through 0 ms probe!).
        // SAFETY: live test event; 0 ms poll verifies it was untouched.
        assert_eq!(unsafe { WaitForSingleObject(permit, 0) }, WAIT_OBJECT_0, "paced transition must not double-consume permit");

        // 2. Mid-frame `driver_pacing_active = true` transition (e.g. Anti-Lag 2 flipping S_FALSE -> S_OK).
        // SAFETY: re-signal permit before testing second transition case.
        unsafe { SetEvent(permit) }.unwrap();
        slot.sim_waited.store(true, Release);
        waiter.wait(false, true);
        assert!(!slot.sim_waited.load(Acquire), "sim_waited must be cleared");
        // SAFETY: 0 ms poll verifies permit was untouched.
        assert_eq!(unsafe { WaitForSingleObject(permit, 0) }, WAIT_OBJECT_0, "driver_pacing_active transition must not double-consume permit");

        // `LatencyWaiter::drop` closes `waiter.handle` (`permit`) cleanly.
        drop(waiter);
    }

    #[test]
    fn wave26_2_lay_open_bridges_direct_queue_common_for_legacy_barriers() {
        let Some(gpu) = Gpu::get() else { return };
        let _ = gpu.complaints();
        let textures = Textures::new(&gpu.device).expect("textures");
        let tex = textures
            .make(super::super::textures::Shape {
                dimension: 3,
                width: 32,
                height: 32,
                depth: 1,
                mips: 1,
                format: 28,
                samples: 1,
                flags: 1,
            })
            .expect("RT tex in home_layout()");
        // Also verify an explicit `DIRECT_QUEUE_COMMON` RT resource bridges cleanly `DIRECT_QUEUE_COMMON <-> COMMON`
        // across legacy `ResourceBarrier` transitions even when `DARNER_DIRECT_HOME` defaults OFF (`COMMON`).
        let dev10: windows::Win32::Graphics::Direct3D12::ID3D12Device10 = windows::core::Interface::cast(&gpu.device).expect("ID3D12Device10");
        let desc = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 32,
            Height: 32,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut near_res: Option<ID3D12Resource> = None;
        unsafe {
            dev10
                .CreateCommittedResource3(&props, D3D12_HEAP_FLAG_NONE, &desc, D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COMMON, None, None, None, &mut near_res)
                .expect("near RT");
        }
        let near_res = near_res.unwrap();
        gpu.run(|list| unsafe {
            lay_open(list, &tex, true);
            lay_open_if_near(list, &near_res, true, true);
            let to_read = D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: std::mem::transmute_copy(&near_res),
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: D3D12_RESOURCE_STATE_COMMON,
                        StateAfter: D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                    }),
                },
            };
            let to_common = D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: std::mem::transmute_copy(&near_res),
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                        StateAfter: D3D12_RESOURCE_STATE_COMMON,
                    }),
                },
            };
            list.ResourceBarrier(&[to_read]);
            list.ResourceBarrier(&[to_common]);
            lay_open_if_near(list, &near_res, true, false);
            lay_open(list, &tex, false);
        });
        let said = gpu.complaints();
        assert!(said.is_empty(), "D3D12 debug complaints on lay_open bridge: {}", said.join(" | "));
    }
}
