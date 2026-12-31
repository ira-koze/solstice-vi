//! The window with generated pictures between the engine's ([`generate`]). A part of [`super`]: it shares the window's lock.
//!
//! The pictures are made of the engine's without the interface, which is copied beside it (the engine draws into its own again before the last of
//! a frame's pictures is shown) and laid over each. A thread of ours shows them, the engine's own last, at even steps from when the card has made them.
//! Each is drawn into the window's buffer as soon as the one before is shown, and only handed over when its time comes: the card does not leave a long
//! piece of work for a picture, and one that is drawn when it is to be seen comes late by what is left of that.
//! A frame that has nothing to be made of (a menu, a film, a load), or nothing before it, is shown as if there were none of this.
use std::sync::{Condvar, Weak};
use std::time::Duration;

use super::super::between_car::{self, Car};
use super::super::bisect;
use super::super::capture;
use super::super::dlssg::{self, For};
use super::super::even::{self, Even};
use super::super::fsr::generated as fsrg;
use super::super::generate::{self, Generator, Lie, Next, One, View};
use super::super::{pace, warp};
use super::*;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentThread, INFINITE, ResetEvent, SetThreadPriority, THREAD_PRIORITY_HIGHEST, WaitForMultipleObjects, WaitForSingleObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, SetWaitableTimer, TIMER_ALL_ACCESS,
};

/// Failures one after the other until it is left alone.
const ENOUGH: u32 = 8;
/// Within this window of a presentation deadline, wait directly with the high-resolution timer + spin-tail.
const DIRECT_WAIT: Duration = Duration::from_micros(3000);
/// Headroom left before a presentation deadline when waiting on a behind GPU fence so `wait_until` lands cleanly.
const FENCE_GUARD: Duration = Duration::from_micros(2000);

/// Manual-reset Win32 event paired with a `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION` timer owned by the pacer thread.
///
/// Waiting with `WaitForMultipleObjects(&[event, high_res_timer])` wakes immediately when the D3D12 fence signals
/// AND guarantees sub-millisecond timeout precision even when Windows system timer resolution is at its default
/// 15.625 ms tick (where `WaitForSingleObject(event, 4)` overshoots by up to 12 ms into frame bunching/eviction).
struct FenceEvent {
    handle: Option<HANDLE>,
    timer: Option<HANDLE>,
    /// Fence value currently armed on `handle`, avoiding duplicate `SetEventOnCompletion` registrations.
    armed: Option<u64>,
}

impl FenceEvent {
    fn new() -> Self {
        // SAFETY: unnamed manual-reset event and high-resolution waitable timer owned exclusively by this thread.
        let handle = unsafe { CreateEventW(None, true, false, None) }.ok().filter(|h| !h.is_invalid());
        let raw_timer = unsafe {
            CreateWaitableTimerExW(std::ptr::null(), std::ptr::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS)
        };
        let timer = (!raw_timer.is_null()).then_some(HANDLE(raw_timer));
        Self { handle, timer, armed: None }
    }

    /// Waits up to `timeout` for `fence >= target`, falling back to a high-res timer sleep if unavailable.
    fn wait_fence(&mut self, fence: &ID3D12Fence, target: u64, timeout: Duration, fallback: Duration) {
        let Some(handle) = self.handle else {
            pace::sleep_high_res(fallback);
            return;
        };
        // SAFETY: `fence` is live and `handle` is owned by `self`.
        if unsafe { fence.GetCompletedValue() } >= target {
            self.armed = None;
            return;
        }
        if self.armed != Some(target) {
            // SAFETY: `handle` is a valid manual-reset event owned by `self`.
            let _ = unsafe { ResetEvent(handle) };
            // SAFETY: `fence` is live; if already reached, D3D12 signals `handle` immediately.
            if unsafe { fence.SetEventOnCompletion(target, handle) }.is_err() {
                self.armed = None;
                pace::sleep_high_res(fallback);
                return;
            }
            self.armed = Some(target);
        }
        if let Some(timer) = self.timer {
            let ticks = (timeout.as_nanos() / 100).clamp(1, i64::MAX as u128) as i64;
            let due = -ticks;
            // SAFETY: `timer` is a live waitable timer created by this thread; `due` lives for the call.
            if unsafe { SetWaitableTimer(timer.0, &due, 0, None, std::ptr::null(), 0) } != 0 {
                // SAFETY: both handles are live and owned by `self`.
                let handles = [handle, timer];
                if unsafe { WaitForMultipleObjects(&handles, false, INFINITE) } == WAIT_OBJECT_0 {
                    self.armed = None;
                }
                return;
            }
        }
        let timeout_ms = (timeout.as_millis() as u32).max(1);
        // SAFETY: `handle` is live and owned by `self`.
        if unsafe { WaitForSingleObject(handle, timeout_ms) } == WAIT_OBJECT_0 {
            self.armed = None;
        }
    }
}

impl Drop for FenceEvent {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            // SAFETY: handle created by `CreateEventW` and closed once here.
            let _ = unsafe { CloseHandle(handle) };
        }
        if let Some(timer) = self.timer.take() {
            // SAFETY: handle created by `CreateWaitableTimerExW` and closed once here.
            let _ = unsafe { CloseHandle(timer) };
        }
    }
}

/// Ours for a frame, at home between lists.
struct Pictures {
    real: ID3D12Resource,
    generated: Vec<ID3D12Resource>,
    over: Option<ID3D12Resource>,
    of: ([u32; 2], DXGI_FORMAT, u32, Option<([u32; 2], DXGI_FORMAT)>),
}

/// What a generator is made for: who it is, and marks of FSR's own.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Made {
    by: Generator,
    of: For,
    marks: u32,
}

enum Library {
    Dlss(dlssg::Feature),
    Fsr(fsrg::Generation),
}

/// A generator. It goes when the last list that used it has run: each keeps it until then.
struct Feature {
    library: Library,
    of: Made,
}

impl Feature {
    /// `list` is open.
    fn new(device: &ID3D12Device, list: &ID3D12GraphicsCommandList7, of: Made) -> Result<Feature, String> {
        let library = match of.by {
            Generator::Dlss => Library::Dlss(dlssg::Feature::new(list, of.of)?),
            Generator::Fsr => Library::Fsr(fsrg::Generation::new(device, of.of, of.marks)?),
            Generator::Later(name) => return Err(format!("{name}'s is not here")),
        };
        Ok(Feature { library, of })
    }
}

/// What it takes to show a frame's pictures.
struct Frame {
    pictures: Arc<Pictures>,
    /// The signal behind the list that makes them ([`State::air`]).
    made: u64,
    /// Engine frame number (`frames::so_far()`) for `F11` FG burst capture attribution.
    frame_no: u64,
    canvas: Canvas,
    bright: bool,
    over_bright: bool,
    panes: Vec<Arc<Pane>>,
}

/// Readback state for a single presented FG frame (`One::Generated` or `One::Real`) captured during an `F11` burst.
/// Read back on `pc-generated` completely outside `Mutex<State>` once `fence >= until`.
struct PendingFgShot {
    fence: ID3D12Fence,
    until: u64,
    bytes: ID3D12Resource,
    footprint: D3D12_SUBRESOURCE_FOOTPRINT,
    size: [u32; 2],
    format: DXGI_FORMAT,
    white: f32,
    frame_no: u64,
    is_generated: bool,
}

impl PendingFgShot {
    fn finish(self) {
        // SAFETY: `self.fence` is owned/live; `SetEventOnCompletion` with default event blocks synchronously until GPU write completes.
        let waited = unsafe {
            if self.fence.GetCompletedValue() < self.until {
                self.fence.SetEventOnCompletion(self.until, Default::default()).map_err(err("a generated frame shot"))
            } else {
                Ok(())
            }
        };
        let result = waited.and_then(|()| {
            let rows = mapped(&self.bytes)?;
            shot_to_rgb(&Shot { size: self.size, format: self.format, pitch: self.footprint.RowPitch as usize, rows, white: self.white })
        });
        capture::give_with_kind(self.frame_no, self.is_generated, result);
    }
}

#[derive(Default)]
pub(super) struct Generated {
    each: u32,
    by: Option<Generator>,
    told: Option<(u32, Generator, Result<u32, String>)>,
    /// Those of the frames that wait, and those free for the next.
    pictures: Vec<Arc<Pictures>>,
    feature: Option<Arc<Feature>>,
    refused: Option<Made>,
    failures: u32,
    /// When the engine showed the frame before.
    shown: Option<Instant>,
    /// The camera of the frame before, if pictures can be made between it and the next.
    earlier: Option<View>,
    pace: generate::Pace<Arc<Frame>>,
    /// What the window's next buffer has already, and the signal behind the list that draws it (`Darner 6f74e82`).
    drawn: Option<(Arc<Frame>, One, u64)>,
    wake: Arc<Condvar>,
    paced: bool,
    made: u64,
    /// The times of what is shown; none inside: they are not to be had.
    even: Option<Option<Even>>,
    /// The picture as neural rendering made it, of a frame that came to nothing here afterwards: it is shown as it is, and that works on it once.
    pub(super) worked: Option<(ID3D12Resource, DXGI_FORMAT)>,
    /// Player-car distortion mask finder for FSR FG (`Macko/hustler-amd 2705618c`).
    car: Option<Car>,
    car_failed: bool,
    /// Set for 1 clean anchor frame whenever the interpolated multiplier changes (`Clancy b4dd095`),
    /// pausing interpolation across the transition so stale history from the previous multiplier never leaks.
    multiplier_paused: bool,
}

impl Generated {
    pub(super) fn on(&self) -> bool {
        self.each > 0
    }

    /// The window's buffers and their queue are other ones from here on.
    pub(super) fn anew(&mut self) {
        (self.even, self.drawn) = (None, None);
    }

    #[cfg(test)]
    pub(super) fn gaps(&self) -> Vec<f64> {
        self.even.iter().flatten().flat_map(|even| even.gaps().to_vec()).collect()
    }

    #[cfg(test)]
    pub(super) fn late(&self) -> usize {
        self.even.iter().flatten().map(Even::late).sum()
    }

    #[cfg(test)]
    pub(super) fn made(&self) -> u64 {
        self.made
    }
}

/// What the engine shows, for [`State::generates`].
pub(super) struct Engines<'a> {
    pub(super) picture: &'a Arc<Tex>,
    pub(super) bright: bool,
    pub(super) over: Option<&'a (Arc<Tex>, DXGI_FORMAT, bool)>,
    pub(super) size: [u32; 2],
    /// Where it lies in the window.
    pub(super) canvas: Canvas,
    pub(super) format: DXGI_FORMAT,
    pub(super) panes: &'a [Arc<Pane>],
}

/// Shows what waits, each at its time, for as long as there is a screen.
fn paces(screen: Weak<Mutex<State>>, wake: Arc<Condvar>) {
    /// Fallback poll cadence if a fence event cannot be armed.
    const ASKS: Duration = Duration::from_micros(500);
    let mut fence_event = FenceEvent::new();
    let mut front_event = FenceEvent::new();
    while let Some(screen) = screen.upgrade() {
        let mut s = lock(&screen);
        // Lock-free VRR ceiling read on `"pc-generated"` (`#759`): never call `update_vrr_floor` or `IDXGISwapChain::GetContainingOutput`
        // while holding `Screen`'s `Mutex<State>`, eliminating cross-thread `SendMessageW` deadlocks with the HWND owner thread.
        let vrr_floor = if s.chain.as_ref().is_some_and(|c| c.past_refresh()) {
            vblanks::active_vrr_floor()
        } else {
            None
        };
        s.generated.pace.set_vrr_floor(vrr_floor);
        // Before anchoring a new frame's cadence, submit its first picture's look-ahead composite and wait for
        // `front.queue` to finish it. On busy GPUs (e.g. RDNA 2 under heavy draw/copy load), `front.queue` can
        // finish 3-8 ms after `s.air.fence >= F.made`; presenting at `F.made` shifts `Generated(0)` late into
        // `Real` (`step - Δ` / `step + Δ` half-step bunching). Waiting on `front.air.fence >= until` anchors
        // `Pace::from` at the true display-ready instant with zero extra on-screen latency.
        if s.generated.pace.front_unanchored() {
            let _ = s.draws_ahead();
            if let Some((front_fence, until)) = s.pending_front_composite() {
                drop(s);
                front_event.wait_fence(&front_fence, until, Duration::from_millis(4), ASKS);
                continue;
            }
        }
        // SAFETY: a plain query.
        let done = unsafe { s.air.fence.GetCompletedValue() };
        let now = Instant::now();
        let next = s.generated.pace.next(done, now);
        if !matches!(next, Next::Show(..)) && s.draws_ahead() {
            continue;
        }
        match next {
            Next::Nothing => {
                drop(wake.wait_timeout(s, Duration::from_millis(500)));
            }
            Next::Card => {
                let fence = s.air.fence.clone();
                let target = s.generated.pace.pending_fence();
                drop(s);
                if let Some(made) = target {
                    fence_event.wait_fence(&fence, made, Duration::from_millis(4), ASKS);
                } else {
                    pace::sleep_high_res(ASKS);
                }
            }
            Next::At(at) => {
                let left = at.saturating_duration_since(now);
                let pending = s.generated.pace.pending_fence();
                if left <= DIRECT_WAIT {
                    drop(s);
                    pace::wait_until(at);
                } else if let Some(made) = pending {
                    let fence = s.air.fence.clone();
                    drop(s);
                    let wait = left.saturating_sub(FENCE_GUARD).clamp(Duration::from_micros(500), Duration::from_millis(4));
                    fence_event.wait_fence(&fence, made, wait, ASKS);
                } else if left <= Duration::from_millis(20) {
                    drop(s);
                    pace::wait_until(at);
                } else {
                    let sleep = left.saturating_sub(Duration::from_millis(18)).min(Duration::from_millis(8));
                    drop(wake.wait_timeout(s, sleep));
                }
            }
            Next::Show(frame, one) => match s.put_prepare(&frame, one) {
                Ok((ticket, until, pending_shot)) => {
                    // Release `Mutex<State>` across blocking driver `IDXGISwapChain3::Present` (`recompdev/tequila` `ca3dfe5e`)
                    // so the engine thread can submit the next frame without stalling behind `pc-generated`.
                    s.presenting = true;
                    drop(s);
                    reflex::set_fg_frame_type(one != One::Real);
                    let outcome = ticket.present();
                    let presented_at = even::qpc_now();
                    if let Some(shot) = pending_shot {
                        shot.finish();
                    }
                    let mut s = lock(&screen);
                    s.presenting = false;
                    s.presented.notify_all();
                    let done = match s.chain.as_ref() {
                        Some(chain) => chain.finish_present(outcome),
                        None => outcome.answer.ok().map_err(err("a present")),
                    };
                    match done {
                        Ok(()) => {
                            if let Some(Some(even)) = &mut s.generated.even {
                                even.given_at(until, presented_at);
                            }
                            frames::given(one != One::Real);
                        }
                        Err(why) => note(&mut s.whys, format!("a generated frame: {why}")),
                    }
                }
                Err(why) => note(&mut s.whys, format!("a generated frame: {why}")),
            },
        }
    }
}

/// Records a copy of the first picture of `from`, which is at home, into `to`.
///
/// # Safety
/// An open list; both live until it has run, and `to` is to be copied into.
unsafe fn copy(list: &ID3D12GraphicsCommandList7, from: &ID3D12Resource, to: &ID3D12Resource) {
    let whole = |r: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a borrowed pointer nobody releases.
        pResource: unsafe { std::mem::transmute_copy(r) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    };
    // SAFETY: the caller's.
    unsafe { list.CopyTextureRegion(&whole(to), 0, 0, 0, &whole(from), None) };
}

impl State {
    /// How many are made to each frame from here on; what changes is said, and what is not needed any more goes.
    fn each(&mut self) -> u32 {
        generate::sweep();
        let now = generate::stands();
        let (count, who) = (now.0, now.1);
        let each = now.2.clone().unwrap_or(0);
        let g = &mut self.generated;
        if g.told.as_ref() != Some(&now) {
            match &now.2 {
                Ok(0) if g.told.is_some() => tracing::info!("frame generation: off"),
                Ok(0) => {}
                Ok(n) => tracing::info!("frame generation: on, {}x by {who} ({}x was asked for)", n + 1, count + 1),
                Err(why) => tracing::warn!("frame generation: off, {}x was asked for: {why}", count + 1),
            }
            g.told = Some(now);
        }
        if g.by.replace(who) != Some(who) {
            // (Lists that still use the other's have it.)
            (g.feature, g.refused, g.earlier, g.failures, g.car, g.car_failed) = (None, None, None, 0, None, false);
            generate::refused(false);
        }
        if each != g.each {
            let was = g.each;
            g.each = each;
            g.earlier = None;
            g.drawn = None;
            if let Some(Some(even)) = &mut g.even {
                even.anew();
            }
            if each == 0 {
                // (Lists that still use them have them.)
                (g.pictures, g.feature, g.refused, g.car, g.car_failed, g.multiplier_paused) = (Vec::new(), None, None, None, false, false);
                generate::refused(false);
                generate::let_go();
            } else if was > 0 {
                // `Clancy b4dd095`: changing between non-zero multipliers (e.g. 2x <-> 3x) drains old-multiplier
                // turns and pauses generation for 1 clean anchor frame so temporal history resets cleanly.
                let _ = g.pace.over();
                g.multiplier_paused = true;
            }
        }
        each
    }

    /// The thread that shows them, once there are any.
    pub(super) fn has_pacer(&mut self, of: &Arc<Mutex<State>>) {
        if self.generated.each == 0 || self.generated.paced {
            return;
        }
        self.generated.paced = true;
        let (screen, wake) = (Arc::downgrade(of), self.generated.wake.clone());
        if let Err(e) = std::thread::Builder::new().name("pc-generated".into()).spawn(move || {
            let _mmcss = crate::system::threads::register_mmcss_games();
            // SAFETY: this thread's own priority.
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
            paces(screen, wake);
        }) {
            generate::give_up(generate::stands().1, format!("no thread shows them: {e}"));
        }
    }

    /// Something is shown that is no turn's: the last frame that waits is shown now, and what was generated is left out.
    pub(super) fn catch_up(&mut self) -> Result<(), String> {
        let done = self.generated.pace.over().map_or(Ok(()), |frame| self.put(&frame, One::Real));
        self.generated.drawn = None;
        done
    }

    /// Makes the pictures between the last frame and this one, and begins to show them. `false`: the frame is shown as it is. `plain`: it has to be.
    pub(super) fn generates(&mut self, of: &Engines, plain: bool) -> Result<bool, String> {
        let each = self.each();
        if each == 0 || self.whose != Whose::Fg {
            return Ok(false);
        }
        // (Whatever ends this early leaves the next frame without one before it.)
        let earlier = self.generated.earlier.take();
        let now = Instant::now();
        // (Wall-clock gap between presents: stalls >250 ms such as Alt+Tab or loads force a clean reset.)
        let raw_wall_ms = self.generated.shown.replace(now).map(|last| now.saturating_duration_since(last).as_secs_f32() * 1000.0);
        if earlier.is_none() && let Some(Some(even)) = &mut self.generated.even {
            even.anew();
        }
        let Some((inputs, extra, view)) = generate::take_with().filter(|_| !plain).and_then(|(i, extra)| i.view.map(|view| (i, extra, view))) else { return Ok(false) };
        let stalled = raw_wall_ms.is_some_and(|ms| ms > fsrg::MAX_FRAME_MS) || (extra.frame_ms.is_finite() && extra.frame_ms > fsrg::MAX_FRAME_MS);
        let milliseconds = fsrg::resolve_milliseconds(extra.frame_ms, raw_wall_ms.unwrap_or(0.0));
        let by = self.generated.by.unwrap_or(Generator::Dlss);
        let bright = of.format == DXGI_FORMAT_R16G16B16A16_FLOAT || of.bright && self.chain.as_ref().is_some_and(|c| c.white > 0.0);
        let max_render = if extra.max_render[0] >= inputs.said.render[0] && extra.max_render[1] >= inputs.said.render[1] {
            extra.max_render
        } else {
            inputs.said.render
        };
        let made_for = Made {
            by,
            of: For { size: of.size, format: of.format, render: max_render },
            marks: if by == Generator::Fsr { fsrg::marks_with(&inputs.said, extra.infinite, of.format, bright) } else { 0 },
        };
        if self.generated.refused == Some(made_for) {
            generate::refused(true);
            return Ok(false);
        }
        let pictures = match self.pictures(of, each) {
            Ok(pictures) => pictures,
            Err(why) => {
                generate::give_up(by, why);
                return Ok(false);
            }
        };
        let vrr_floor = if let Some(c) = self.chain.as_ref() {
            let tearing = c.past_refresh();
            super::publish_vrr_target(c.window, tearing);
            if tearing {
                vblanks::active_vrr_floor().or_else(|| vblanks::update_vrr_floor(c.window, true))
            } else {
                let _ = vblanks::update_vrr_floor(c.window, false);
                None
            }
        } else {
            None
        };
        self.generated.pace.set_vrr_floor(vrr_floor);
        let multiplier_paused = std::mem::replace(&mut self.generated.multiplier_paused, false);
        let recreated = !self.generated.feature.as_ref().is_some_and(|f| f.of == made_for);
        let cut = earlier.as_ref().is_some_and(|prev| camera_cut(prev, &view));
        let reset = inputs.said.reset || earlier.is_none() || stalled || cut || recreated || multiplier_paused;
        let bright_white = self.chain.as_ref().filter(|_| of.bright).map(|c| c.white);
        let n = self.air.open(&self.device)?;
        let list = self.air.all[n].list.clone();
        let distinct_over = of.over.map(|(t, ..)| t).filter(|t| t.id != of.picture.id);
        // SAFETY: an open list of ours; the engine's pictures are bridged `Home <-> COMMON` across `neural::over` and `copies`
        // (zero-cost no-op when `DARNER_DIRECT_HOME` is default OFF, and decompresses RDNA 2 CB DCC when opted in).
        unsafe {
            super::lay_open(&list, of.picture, true);
            if let Some(over_tex) = distinct_over {
                super::lay_open(&list, over_tex, true);
            }
        }
        let worked = unsafe {
            super::super::neural::over(&self.device, &list, &of.picture.resource, bright_white, &mut self.air.all[n].keeps)
        };
        // (Neural rendering's has the format of the engine's, or a kin the card copies.)
        let copies: Vec<_> = std::iter::once((worked.as_ref().map_or(&of.picture.resource, |w| &w.0), &pictures.real)).chain(of.over.map(|o| &o.0.resource).zip(pictures.over.as_ref())).collect();
        let into: Vec<_> = copies.iter().map(|&(_, to)| to).collect();
        // SAFETY: an open list of ours; the engine's pictures are in `COMMON`, ours transition `Home <-> CopiedInto`, and all are kept with the list.
        unsafe {
            generate::turn(&list, &into, Lie::Home, Lie::CopiedInto);
            copies.iter().for_each(|(from, to)| copy(&list, from, to));
            generate::turn(&list, &into, Lie::CopiedInto, Lie::Home);
            if let Some(over_tex) = distinct_over {
                super::lay_open(&list, over_tex, false);
            }
            super::lay_open(&list, of.picture, false);
        }
        let mut keeps = warp::Keeps::new();
        let turned = warp::Picture { texture: &pictures.real, size: of.size, format: of.format };
        let field = if by == Generator::Dlss {
            self.warp.before_generated(&self.device, &list, turned, &inputs, &view, reset, &mut keeps)
        } else {
            self.warp.stands_aside();
            None
        };
        let feature = match self.generated.feature.clone().filter(|f| f.of == made_for) {
            Some(feature) => Ok(feature),
            None => Feature::new(&self.device, &list, made_for).map(Arc::new),
        };
        let mut car_keep: Option<ID3D12Resource> = None;
        let done = feature.as_ref().map_err(String::clone).and_then(|feature| {
            let field = field.as_ref().map(|f| &f.texture);
            let reads: Vec<_> = [&pictures.real, &inputs.copies.depth, &inputs.copies.vectors].into_iter().chain(field).collect();
            let writes: Vec<_> = pictures.generated.iter().collect();
            let before = earlier.as_ref().filter(|_| !reset);
            let earlier = before.unwrap_or(&view);
            let (picture, into, inputs, view) = (&pictures.real, &pictures.generated[..], &inputs, &view);
            // SAFETY: as above; the feature is kept with the list too.
            unsafe {
                match &feature.library {
                    Library::Dlss(feature) => {
                        generate::turn(&list, &reads, Lie::Home, Lie::Read);
                        generate::turn(&list, &writes, Lie::Home, Lie::Written);
                        let done = dlssg::Work { feature, picture, into, inputs, view, earlier, reset, bright, field }.record(&list);
                        generate::turn(&list, &writes, Lie::Written, Lie::Home);
                        generate::turn(&list, &reads, Lie::Read, Lie::Home);
                        done
                    }
                    Library::Fsr(feature) => {
                        let car = if feature.ours().car() && bisect::fg_car_fix() && !self.generated.car_failed {
                            if self.generated.car.is_none() {
                                match Car::new(&self.device) {
                                    Ok(made) => self.generated.car = Some(made),
                                    Err(why) => {
                                        tracing::warn!("frame generation: car ghost fix disabled: {why}");
                                        self.generated.car_failed = true;
                                    }
                                }
                            }
                            if let Some(finder) = self.generated.car.as_mut() {
                                let flags = (if inputs.said.vectors_size != inputs.said.render { between_car::LARGE_MOTION } else { 0 })
                                    | (if inputs.said.inverted { between_car::INVERTED } else { 0 });
                                let motion_scale = inputs.said.vectors_scale.map(|v| if v == 0.0 { 1.0 } else { v });
                                let of = between_car::Of {
                                    depth: &inputs.copies.depth,
                                    motion: &inputs.copies.vectors,
                                    render: inputs.said.render,
                                    motion_scale,
                                    flags,
                                    angle: inputs.said.fov,
                                    reset,
                                };
                                let car_reads = [&inputs.copies.depth, &inputs.copies.vectors];
                                generate::turn(&list, &car_reads, Lie::Home, Lie::Read);
                                let found = finder.find(&self.device, &list, &of);
                                generate::turn(&list, &car_reads, Lie::Read, Lie::Home);
                                match found {
                                    Ok(tex) => {
                                        car_keep = Some(tex.clone());
                                        car_keep.as_ref()
                                    }
                                    Err(why) => {
                                        static SAID: std::sync::Once = std::sync::Once::new();
                                        SAID.call_once(|| tracing::warn!("frame generation: car mask skipped: {why}"));
                                        None
                                    }
                                }
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        // `fsr_generated` always passes `NO_SWAP_CHAIN` (`FFX_FRAMEGENERATION_FLAG_NO_SWAPCHAIN_CONTEXT_NOTIFY`)
                        // and never drives our swap chain; pass null so the engine thread never touches `chain.swap`
                        // concurrently while `pc-generated` is inside unlocked `IDXGISwapChain3::Present()` (prevents
                        // DXGI/FFX `0x887A002B` `DXGI_ERROR_ACCESS_DENIED` races).
                        feature.record(&list, &fsrg::Work { swap_chain: std::ptr::null_mut(), picture, into, inputs, view, earlier: before, milliseconds, reset, bright, car })
                    }
                }
            }
        });
        let flight = &mut self.air.all[n];
        flight.pictures.extend(std::iter::once(of.picture).chain(of.over.map(|o| &o.0)).cloned());
        flight.keeps.push(Box::new((pictures.clone(), inputs.copies.clone(), feature.clone().ok(), car_keep)));
        flight.keeps.append(&mut keeps);
        if let Some(front) = &self.front {
            // (The pictures it writes may be those of a frame that is on its way to the window.)
            front.air.before(&self.queue, front.air.n)?;
        }
        self.air.fly(n, &self.queue)?;
        let g = &mut self.generated;
        g.worked = worked;
        match feature {
            Ok(feature) => g.feature = Some(feature),
            Err(_) => g.refused = Some(made_for),
        }
        generate::refused(g.refused == Some(made_for));
        let frame = Arc::new(Frame {
            pictures,
            made: self.air.n,
            frame_no: frames::so_far(),
            canvas: of.canvas,
            bright: of.bright,
            over_bright: of.over.is_some_and(|o| o.2),
            panes: of.panes.to_vec(),
        });
        if let Err(why) = done {
            if field.is_some() {
                // (It may be what DLSS does not take: the next goes without.)
                self.warp.refuses(of.size);
            }
            g.failures += 1;
            if by == Generator::Dlss && dlssg::never(&why) {
                // (Where the player left it open who does it, AMD's goes on from the next frame.)
                generate::give_up(by, why.clone());
            } else if g.failures == ENOUGH {
                let help = if by == Generator::Dlss { " (a newer nvngx_dlssg.dll in the folder dlss beside the program may help)" } else { "" };
                generate::give_up(by, format!("{ENOUGH} failures one after the other, the last: {why}{help}"));
            }
            note(&mut self.whys, format!("a generated frame: {why}"));
            self.turn(frame, 0);
            return Ok(true);
        }
        g.failures = 0;
        g.earlier = Some(view);
        if reset {
            // (Between this and what was before there is nothing to be made: the engine's own is shown.)
            self.turn(frame, 0);
            return Ok(true);
        }
        if g.made == 0 {
            tracing::info!(
                "frame generation: the first pictures are made: {}x by {by}, {:?}, interface {}, frame_ms={milliseconds:.2} (engine {:.2}, wall {:.2}), infinite_depth={}",
                each + 1,
                made_for.of,
                if of.over.is_some() { "beside it" } else { "none or in the picture" },
                extra.frame_ms,
                raw_wall_ms.unwrap_or(0.0),
                extra.infinite,
            );
        }
        g.made += u64::from(each);
        self.turn(frame, each);
        Ok(true)
    }

    /// The frame waits for its time with so many generated pictures.
    fn turn(&mut self, frame: Arc<Frame>, each: u32) {
        // (Reflex counts the engine's frames: this is where one is handed over.)
        let marked = reflex::present_begin();
        let made = frame.made;
        self.generated.pace.plan(frame, each, made);
        reflex::present_end(marked);
        self.generated.wake.notify_one();
    }

    fn pictures(&mut self, of: &Engines, each: u32) -> Result<Arc<Pictures>, String> {
        let over = of.over.map(|(t, format, _)| ([t.title.width as u32, t.title.height], *format));
        let key = (of.size, of.format, each, over);
        let g = &mut self.generated;
        g.pictures.retain(|p| p.of == key);
        // (Of the frames that wait each has its own. What the card still has of one that waits no more is over before it writes there: [`Self::generates`].)
        let waits = |p: &Arc<Pictures>| g.pace.waiting().any(|frame| Arc::ptr_eq(&frame.pictures, p));
        if let Some(pictures) = g.pictures.iter().find(|p| !waits(p)) {
            return Ok(pictures.clone());
        }
        let texture = |size, format, flags| generate::texture(&self.device, &generate::plain(size, format, flags));
        let made = Arc::new(Pictures {
            real: texture(of.size, of.format, D3D12_RESOURCE_FLAG_NONE)?,
            generated: (0..each).map(|_| texture(of.size, of.format, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)).collect::<Result<_, _>>()?,
            over: over.map(|(size, format)| texture(size, format, D3D12_RESOURCE_FLAG_NONE)).transpose()?,
            of: key,
        });
        self.generated.pictures.push(made.clone());
        Ok(made)
    }

    /// Composites the next scheduled picture into the swapchain's next backbuffer ahead of its presentation deadline
    /// (`Darner 6f74e82`) so heavy GPU passes on the main queue never delay `Present` into sub-half-step bunching.
    fn draws_ahead(&mut self) -> bool {
        if self.presenting || capture::wanted(0) {
            return false;
        }
        let Some((frame, one)) = self.generated.pace.ahead() else { return false };
        // (What was drawn may be of a frame that was left out since.)
        if self.generated.drawn.as_ref().is_some_and(|(of, which, _)| Arc::ptr_eq(of, &frame) && *which == one) {
            return false;
        }
        // (It is tried again when its time comes, and whoever does that says why it fails.)
        let Ok((until, _)) = self.draw_into_backbuffer(&frame, one, false) else { return false };
        self.generated.drawn = Some((frame, one, until));
        true
    }

    /// If the next picture scheduled by `pace.ahead()` is already queued in `drawn` and its `front.queue`
    /// composite has not yet completed on the GPU, returns `(front.air.fence, until)` to wait on.
    fn pending_front_composite(&self) -> Option<(ID3D12Fence, u64)> {
        let front = self.front.as_ref()?;
        let (frame, one) = self.generated.pace.ahead()?;
        let (of, which, until) = self.generated.drawn.as_ref()?;
        if !Arc::ptr_eq(of, &frame) || *which != one {
            return None;
        }
        // SAFETY: a plain query.
        if unsafe { front.air.fence.GetCompletedValue() } >= *until {
            return None;
        }
        Some((front.air.fence.clone(), *until))
    }

    /// Returns a [`PresentTicket`], its composite fence signal, and optional `F11` burst readback for one of a frame's pictures
    /// (reusing the look-ahead composite when no burst capture is active), so `paces()` can invoke blocking `Present` outside `Mutex<State>`.
    fn put_prepare(&mut self, frame: &Arc<Frame>, one: One) -> Result<(PresentTicket, u64, Option<PendingFgShot>), String> {
        let wants_cap = capture::wanted(frame.frame_no);
        let (until, shot) = match self.generated.drawn.take() {
            Some((of, which, until)) if !wants_cap && Arc::ptr_eq(&of, frame) && which == one => (until, None),
            _ => self.draw_into_backbuffer(frame, one, wants_cap)?,
        };
        let chain = self.chain.as_ref().ok_or("there is no window")?;
        Ok((chain.prepare_present(true), until, shot))
    }

    /// Records and submits one of a frame's pictures into the current swapchain backbuffer on `front.queue`,
    /// returning the signal behind the list that drew it and an optional `F11` readback handle when `readback` is requested.
    fn draw_into_backbuffer(&mut self, frame: &Arc<Frame>, one: One, readback: bool) -> Result<(u64, Option<PendingFgShot>), String> {
        let chain = self.chain.as_ref().ok_or("there is no window")?;
        let front = self.front.as_mut().ok_or("the window has no queue of its own")?;
        let pictures = &frame.pictures;
        let texture = match one {
            One::Generated(i) => &pictures.generated[i],
            One::Real => &pictures.real,
        };
        let n = front.air.open(&self.device)?;
        let list = front.air.all[n].list.clone();
        // SAFETY: a plain query.
        let (buffer, view) = &chain.targets[unsafe { chain.swap.GetCurrentBackBufferIndex() } as usize];
        let over = pictures.over.as_ref().zip(pictures.of.3).map(|(t, (_, format))| Part { texture: t, format, bright: frame.over_bright });
        let laid = Laid { under: Part { texture, format: pictures.of.1, bright: frame.bright }, over, white: chain.white };
        // SAFETY: an open list of ours; the buffer, our pictures (kept with the list) and the panels' sheets live until it has run.
        let read = unsafe {
            barrier(&list, buffer, Use::Shown, Use::Target);
            self.pass.draw(&self.device, &list, (n + 2 * IN_THE_AIR) as u32, *view, frame.canvas, pictures.of.0, chain.format, &laid, true)?;
            for pane in &frame.panes {
                let sheet = Sheet::of(&mut self.sheets, &self.device, pane, front.air.fence.GetCompletedValue());
                if let Err(why) = sheet.and_then(|at| self.pass.lay(&self.device, &list, chain.format, pane, at, chain.white)) {
                    note(&mut self.whys, format!("a panel: {why}"));
                }
            }
            let mut now = Use::Target;
            let read = if readback {
                barrier(&list, buffer, now, Use::CopiedFrom);
                now = Use::CopiedFrom;
                Some(read_back(&self.device, &list, buffer)?)
            } else {
                None
            };
            barrier(&list, buffer, now, Use::Shown);
            read
        };
        // SAFETY: a plain query.
        let (until, done) = (front.air.n + 1, unsafe { front.air.fence.GetCompletedValue() });
        let even = self.generated.even.get_or_insert_with(|| Even::new(&self.device, &front.queue).inspect_err(|e| tracing::warn!("frame generation: no times of its pictures: {e}")).ok());
        if let Some(even) = even {
            even.mark(&list, until, done);
        }
        front.air.all[n].keeps.push(Box::new(pictures.clone()));
        // (What makes them may not have run yet.)
        self.air.before(&front.queue, frame.made)?;
        front.air.fly(n, &front.queue)?;
        self.sheets.iter_mut().filter(|s| s.until == u64::MAX).for_each(|s| s.until = front.air.n);
        let shot = read.map(|(bytes, footprint)| PendingFgShot {
            fence: front.air.fence.clone(),
            until: front.air.n,
            bytes,
            footprint,
            size: chain.size,
            format: chain.format,
            white: chain.white,
            frame_no: frame.frame_no,
            is_generated: one != One::Real,
        });
        Ok((front.air.n, shot))
    }

    /// One of a frame's pictures goes into the window synchronously (used by [`Self::catch_up`], after `wait_present`).
    fn put(&mut self, frame: &Arc<Frame>, one: One) -> Result<(), String> {
        let (ticket, until, pending_shot) = self.put_prepare(frame, one)?;
        reflex::set_fg_frame_type(one != One::Real);
        let outcome = ticket.present();
        let presented_at = even::qpc_now();
        if let Some(shot) = pending_shot {
            shot.finish();
        }
        let chain = self.chain.as_ref().ok_or("there is no window")?;
        chain.finish_present(outcome)?;
        if let Some(Some(even)) = &mut self.generated.even {
            even.given_at(until, presented_at);
        }
        frames::given(one != One::Real);
        Ok(())
    }
}

/// Default per-frame horizontal/vertical whip-pan angle (degrees) above which Frame Generation
/// resets cleanly instead of smearing parked cars/poles/edges across >40% viewport sweep in 1 frame.
/// Override with `DARNER_FG_PAN_RESET_DEG` (`0` disables the whip-pan guard while keeping hard cuts).
const DEFAULT_FG_PAN_RESET_DEG: f32 = 35.0;

fn parse_pan_reset_cos(raw: Option<&str>) -> Option<f32> {
    let deg = match raw.map(str::trim) {
        None | Some("") => DEFAULT_FG_PAN_RESET_DEG,
        Some(v) if v == "0" || v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("false") => return None,
        Some(v) => v.parse::<f32>().ok().filter(|d| d.is_finite() && *d > 0.0).unwrap_or(DEFAULT_FG_PAN_RESET_DEG),
    };
    let clamped = deg.clamp(10.0, 90.0);
    Some(clamped.to_radians().cos())
}

fn fg_pan_reset_cos() -> Option<f32> {
    static COS: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    *COS.get_or_init(|| {
        let c = parse_pan_reset_cos(std::env::var("DARNER_FG_PAN_RESET_DEG").ok().as_deref());
        if let Some(raw) = std::env::var("DARNER_FG_PAN_RESET_DEG").ok().filter(|v| !v.trim().is_empty()) {
            tracing::info!("frame generation: whip-pan reset threshold override DARNER_FG_PAN_RESET_DEG={raw} (cos={c:?})");
        }
        c
    })
}

/// Detects an abrupt camera discontinuity (teleport > 25 m, look-back/roll cut > 60 deg,
/// FOV cut > 0.25 rad, or extreme single-frame whip-pan > 35 deg) so Frame Generation forces a
/// clean 1-frame reset instead of ghost-blending unrelated or heavily disoccluded views.
fn camera_cut(prev: &View, now: &View) -> bool {
    camera_cut_with(prev, now, fg_pan_reset_cos())
}

fn camera_cut_with(prev: &View, now: &View, pan_limit_cos: Option<f32>) -> bool {
    const MAX_FOV_JUMP: f32 = 0.25;
    if generate::hard_camera_cut(prev, now) {
        return true;
    }
    let fov_jump = (now.fov - prev.fov).abs();
    if !fov_jump.is_finite() || fov_jump > MAX_FOV_JUMP {
        return true;
    }
    if let Some(min_cos) = pan_limit_cos {
        let [_, _, prev_fwd, _] = prev.axes();
        let [_, _, now_fwd, _] = now.axes();
        let fwd_dot = (0..3).map(|i| prev_fwd[i] * now_fwd[i]).sum::<f32>();
        if !fwd_dot.is_finite() || fwd_dot < min_cos {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod camera_cut_tests {
    use super::super::super::generate::tests::view_with;
    use super::*;

    #[test]
    fn camera_cut_catches_teleports_lookback_and_fov_jumps_without_false_positives() {
        let a = view_with([0.0, 1.6, 0.0], 0.05, 10_000.0, 50.0, 16.0 / 9.0);
        // Fast driving (5 m/frame = ~300 m/s at 60 fps): never a cut.
        let drive = view_with([0.0, 1.6, -5.0], 0.05, 10_000.0, 50.0, 16.0 / 9.0);
        assert!(!camera_cut(&a, &drive));
        // Smooth ADS zoom (+8 deg = 0.14 rad): never a cut.
        let zoom = view_with([0.0, 1.6, -1.0], 0.05, 10_000.0, 42.0, 16.0 / 9.0);
        assert!(!camera_cut(&a, &zoom));
        // Teleport (60 m in 1 frame): cut!
        let teleport = view_with([60.0, 1.6, 0.0], 0.05, 10_000.0, 50.0, 16.0 / 9.0);
        assert!(camera_cut(&a, &teleport));
        // Abrupt FOV jump (50 -> 25 deg = 0.44 rad): cut!
        let fov_cut = view_with([0.0, 1.6, 0.0], 0.05, 10_000.0, 25.0, 16.0 / 9.0);
        assert!(camera_cut(&a, &fov_cut));
        // 180-degree look-back flip (`to_world` row 2 negated): cut!
        let mut flipped = a;
        flipped.to_world[2] = flipped.to_world[2].map(|v| -v);
        assert!(camera_cut(&a, &flipped));
        // Roll flip (`to_world` row 1 negated): cut!
        let mut rolled = a;
        rolled.to_world[1] = rolled.to_world[1].map(|v| -v);
        assert!(camera_cut(&a, &rolled));
        // Fast whip-pan threshold: 20 deg/frame is NOT a cut; 40 deg/frame IS a cut (unless disabled via `None`).
        let yaw_view = |deg: f64| {
            let mut v = a;
            let (s, c) = deg.to_radians().sin_cos();
            v.to_world[0] = [c, 0.0, -s, 0.0];
            v.to_world[2] = [s, 0.0, c, 0.0];
            v
        };
        let default_cos = parse_pan_reset_cos(None);
        assert!(!camera_cut_with(&a, &yaw_view(20.0), default_cos), "20 deg/frame pan must not false-trigger FG reset");
        assert!(camera_cut_with(&a, &yaw_view(40.0), default_cos), "40 deg/frame whip-pan must reset FG");
        assert!(!camera_cut_with(&a, &yaw_view(40.0), parse_pan_reset_cos(Some("0"))), "DARNER_FG_PAN_RESET_DEG=0 disables whip-pan guard");
        assert!(camera_cut_with(&a, &yaw_view(70.0), parse_pan_reset_cos(Some("0"))), "hard 70 deg snap still resets even with whip-pan off");
    }

    /// Live-GPU + real AMD FSR 3.1.6 busy-card pacing proof (`HUSTLER_FSR_PACE_TEST=1` + `DARNER_FSR_PATH=...`):
    /// runs 120 GPU-bound frames (~26 ms/frame, 2 frames in flight, 2x FSR FG with `draws_ahead` + `earlier_depth` + `between_car`)
    /// on a hidden swapchain and verifies `< 5 of 100` half-step bunching and zero D3D12 debug complaints.
    #[test]
    fn fsr_look_ahead_pacing_stays_even_on_busy_gpu() {
        use super::super::super::{fsr, generate, testgpu::{Gpu, committed}};
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, WINDOW_EX_STYLE, WS_POPUP};
        use windows::core::w;

        if std::env::var("HUSTLER_FSR_PACE_TEST").as_deref() != Ok("1") {
            return;
        }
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
            // SAFETY: a plain creation, with a class of the system's.
            unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!(""), WS_POPUP, 0, 0, width as i32, height as i32, None, None, None, None) }
                .ok()
                .map(|w| w.0 as usize)
        }

        const AHEAD: usize = 2;
        const LISTS: usize = AHEAD + 2;
        const FRAMES: u64 = 120;
        const LOAD_MS: f64 = 26.0;
        const BYTES: u64 = 64 << 20;

        let gpu = Gpu::get().expect("live D3D12 GPU");
        fsr::install(&gpu.device);
        generate::ask_generator(Some(2));
        generate::ask(1);
        assert_eq!(generate::wanted().expect("FSR 2x FG available"), 1);

        let textures = Arc::new(Textures::new(&gpu.device).unwrap());
        let screen = Screen::new(&gpu.device, gpu.queue.clone(), textures.clone(), Box::new(Never), hidden, |_| Vec::new()).unwrap();
        let make = |object: usize, size: [u32; 2], format, flags| {
            textures.of(object, &[3, 0, 0, 0, size[0], 0, size[1], 1 | 1 << 16, format, 1, 0, 0, flags, 0]).unwrap()
        };
        let (scene, over) = (0x100usize, 0x200usize);
        let _held = [make(scene, [1920, 1080], 28, 5), make(over, [1920, 1080], 28, 5)];
        let (depth, vectors) = (make(0x300, [1280, 720], 40, 2), make(0x400, [1280, 720], 34, 5));

        let [from, to] = [0; 2].map(|_| committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, BYTES, D3D12_RESOURCE_FLAG_NONE));
        let works = |l: &ID3D12GraphicsCommandList7, times: u32| {
            // SAFETY: copies inside both buffers, which live longer than the card has them.
            (0..times).for_each(|_| unsafe { l.CopyBufferRegion(&to, 0, &from, 0, BYTES) });
        };
        let mut takes = 0.0;
        for _ in 0..3 {
            let began = Instant::now();
            gpu.run(|l| works(l, 80));
            takes = began.elapsed().as_secs_f64() * 1000.0 / 80.0;
        }
        let times = (LOAD_MS / takes).round().max(1.0) as u32;

        // SAFETY: plain creations.
        let (fence, lists): (ID3D12Fence, Vec<(ID3D12CommandAllocator, ID3D12GraphicsCommandList7)>) = unsafe {
            let list = |_| {
                let a: ID3D12CommandAllocator = gpu.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
                let l: ID3D12GraphicsCommandList = gpu.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &a, None).unwrap();
                l.Close().unwrap();
                (a, l.cast().unwrap())
            };
            (gpu.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap(), (0..LISTS).map(list).collect())
        };
        let plane = |object: &usize| Plane { token: 0, count: 1, resources: object, part: [0; 2], colours: 0, rest: [0; 7] };
        let planes = [plane(&scene), plane(&over)];

        let began = Instant::now();
        for n in 0..FRAMES {
            // SAFETY: lists reset only after GPU fence reaches `n + 1 - AHEAD`.
            let inputs = unsafe {
                if n >= AHEAD as u64 {
                    fence.SetEventOnCompletion(n + 1 - AHEAD as u64, Default::default()).unwrap();
                }
                let (a, l) = &lists[n as usize % LISTS];
                a.Reset().unwrap();
                l.Reset(a, None).unwrap();
                works(l, times);
                let inputs = generate::copied(l, &depth, &vectors, generate::tests::SAID_LARGE);
                l.Close().unwrap();
                gpu.queue.ExecuteCommandLists(&[Some(l.cast().unwrap())]);
                gpu.queue.Signal(&fence, n + 1).unwrap();
                inputs
            };
            if let Some(mut inputs) = inputs {
                inputs.view = Some(generate::tests::view_at(n as f32 * 0.1));
                generate::recorded(1 << 40 | n, inputs);
                generate::ran(1 << 40 | n);
            }
            // SAFETY: live plane descriptors backed by `_held` textures.
            unsafe { screen.show(2, planes.as_ptr()) };
        }
        let took = began.elapsed().as_secs_f64() * 1000.0 / FRAMES as f64;
        // SAFETY: wait for the last engine list before dropping buffers, and give pacer a moment to show the last picture.
        unsafe { fence.SetEventOnCompletion(FRAMES, Default::default()) }.unwrap();
        std::thread::sleep(Duration::from_millis(60));

        let s = lock(&screen.0);
        let mut gaps = s.generated.gaps();
        let late = s.generated.late();
        let made = s.generated.made();
        let whys = s.whys.clone();
        drop(s);

        // Clean up global FG toggle so sibling tests remain unaffected.
        generate::ask(0);
        // SAFETY: final plain present to tear down FG state cleanly.
        unsafe { screen.show(2, planes.as_ptr()) };

        assert!(gaps.len() >= 100, "expected >=100 paced pictures, got {} (made {made}, whys {whys:?})", gaps.len());
        let sample: Vec<String> = gaps.iter().skip(20).take(24).map(|g| format!("{g:.1}")).collect();
        println!("gaps[20..44] (chronological ms): [{}]", sample.join(", "));
        let mean = gaps.iter().sum::<f64>() / gaps.len() as f64;
        let close = gaps.iter().filter(|&&g| g < mean / 2.0).count() * 100 / gaps.len();
        gaps.sort_by(f64::total_cmp);
        let at = |part: usize| gaps[(gaps.len() - 1) * part / 100];
        println!(
            "FSR 2x busy-GPU proof ({times} copies of {takes:.3} ms, {took:.1} ms/engine frame): {} pictures, {mean:.1} ms avg, p10 < {:.1} ms, p50 {:.1} ms, p90 > {:.1} ms, {close}/100 < half-step, late={late}, made={made}, whys={whys:?}",
            gaps.len(),
            at(10),
            at(50),
            at(90),
        );
        let said_dbg = gpu.complaints();
        assert!(whys.is_empty() && said_dbg.is_empty(), "whys={whys:?} dbg={}", said_dbg.join(" | "));
        assert!(close < 5, "expected < 5/100 half-step bunching, got {close}/100 (p10={:.1}, p90={:.1}, late={late})", at(10), at(90));
    }
}
