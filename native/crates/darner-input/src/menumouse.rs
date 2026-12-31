//! The mouse on the title's menus and map, ported from Darner's
//! `gameinput.rs` (v2026.12.04.01): the system cursor shows and points.
//!
//! On a menu the item under the cursor is selected (`mouselook`'s screen
//! hook), left click is A, right click B, the wheel the d-pad's up and
//! down, the side buttons the shoulders. On the map the cursor is the map's
//! own: dragging with the left (or middle) button pans it 1:1, the wheel
//! zooms about the cursor, a left click (no drag) is A (a waypoint), right
//! click B, a middle click X.
//!
//! The window's thread feeds it (`window_message`), each frame takes the pad
//! it makes (`pad`), the title's map and menu threads take the cursor, drag
//! and zoom (`mouselook`).

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::UI::WindowsAndMessaging as wm;

use crate::pad::{A, B, DOWN, LEFT_SHOULDER, PadState, RIGHT_SHOULDER, UP, X};

/// What the mouse is for now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UiMode {
    /// The world (or no hooks): not the menus'.
    #[default]
    None,
    Menu,
    Map,
}

/// Drag past this (squared pixels) before the map pans (5 px deadzone prevents high-DPI jitter).
const DRAG_THRESHOLD_SQ: i32 = 25;
/// Maximum interval between two map left-clicks to treat the second as a double-click.
const MAP_DBLCLICK_WINDOW: Duration = Duration::from_millis(350);
/// Maximum squared pixel distance (8 px radius) between two map clicks for double-click detection.
const MAP_DBLCLICK_DIST_SQ: i32 = 64;
/// Clean release gap before re-firing `A` when double-clicking while the first click's pulse is still held.
const MAP_RETRIGGER_GAP: Duration = Duration::from_millis(35);
/// Minimum flick speed (normalized screen units / sec) on map drag release to engage momentum glide.
const MAP_MOMENTUM_MIN_LAUNCH_SPEED: f32 = 0.35;
/// Maximum clamped map momentum launch speed (normalized screen units / sec).
const MAP_MOMENTUM_MAX_SPEED: f32 = 6.0;
/// Speed threshold below which coasting map drag momentum halts cleanly.
const MAP_MOMENTUM_STOP_SPEED: f32 = 0.04;
/// Exponential damping rate (1/sec) for smooth pan inertia (~0.35 s decay).
const MAP_MOMENTUM_DAMPING: f32 = 7.5;
/// If the cursor pauses this long before button-up during a map drag, release stops dead with zero drift.
const MAP_MOMENTUM_PAUSE_CUTOFF: Duration = Duration::from_millis(75);
// WM_MOUSEMOVE carries the button state at the time of the move.
const MK_LBUTTON: usize = 0x0001;
const MK_MBUTTON: usize = 0x0010;
/// Client-pixel motion squared required on the open map before mouse takes over the map cursor
/// (ignores stationary/synthetic `WM_MOUSEMOVE` messages when a gamepad user opens the map).
const MAP_CURSOR_ACTIVATE_SQ: i32 = 4;
/// How long a click's button is pressed.
const PULSE: Duration = Duration::from_millis(80);
/// A frame longer than that shows it anyway, if the click is no older than this.
const LATE: Duration = Duration::from_millis(500);
/// A wheel notch on a menu: pressed this long, then let go this long.
const WHEEL_PULSE: Duration = Duration::from_millis(70);
const WHEEL_GAP: Duration = Duration::from_millis(40);

/// One drag step since the map last took one: where the cursor was and is
/// (normalized to the client area), and by how many pixels it moved.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DragStep {
    pub prev_norm: [f32; 2],
    pub cur_norm: [f32; 2],
    pub dx_px: i32,
    pub dy_px: i32,
}

/// Active coasting inertia after releasing a brisk map drag flick.
#[derive(Clone, Copy, Debug)]
struct MapMomentum {
    vel: [f32; 2],
    anchor_norm: [f32; 2],
    last_tick: Instant,
}

/// Integrates one exponentially damped map drag momentum tick over `dt_secs`.
/// Returns `(delta_norm, next_vel)` while speed remains above the stop threshold.
fn step_map_momentum(vel: [f32; 2], dt_secs: f32) -> Option<([f32; 2], [f32; 2])> {
    if !vel[0].is_finite() || !vel[1].is_finite() || !dt_secs.is_finite() || dt_secs <= 0.0 {
        return None;
    }
    let speed = vel[0].hypot(vel[1]);
    if speed < MAP_MOMENTUM_STOP_SPEED {
        return None;
    }
    let dt = dt_secs.clamp(0.001, 0.05);
    let decay = (-MAP_MOMENTUM_DAMPING * dt).exp();
    // Exact integral of `v0 * exp(-k*t)` over `[0, dt]` so coasting distance is framerate-independent.
    let avg_factor = (1.0 - decay) / MAP_MOMENTUM_DAMPING;
    let delta = [vel[0] * avg_factor, vel[1] * avg_factor];
    let next_vel = [vel[0] * decay, vel[1] * decay];
    if next_vel[0].hypot(next_vel[1]) < MAP_MOMENTUM_STOP_SPEED {
        Some((delta, [0.0, 0.0]))
    } else {
        Some((delta, next_vel))
    }
}

/// Updates EMA map drag velocity from one `prev_norm -> cur_norm` step.
fn update_map_drag_vel(prev_vel: [f32; 2], delta_norm: [f32; 2], dt_secs: f32) -> [f32; 2] {
    if !delta_norm[0].is_finite() || !delta_norm[1].is_finite() {
        return prev_vel;
    }
    let dt = dt_secs.clamp(0.004, 0.05);
    let inst = [delta_norm[0] / dt, delta_norm[1] / dt];
    const ALPHA: f32 = 0.55;
    let vx = prev_vel[0] * (1.0 - ALPHA) + inst[0] * ALPHA;
    let vy = prev_vel[1] * (1.0 - ALPHA) + inst[1] * ALPHA;
    let speed = vx.hypot(vy);
    if speed > MAP_MOMENTUM_MAX_SPEED && speed.is_finite() {
        let s = MAP_MOMENTUM_MAX_SPEED / speed;
        [vx * s, vy * s]
    } else if vx.is_finite() && vy.is_finite() {
        [vx, vy]
    } else {
        [0.0, 0.0]
    }
}

static CURSOR_X: AtomicU32 = AtomicU32::new(0x3f00_0000);
static CURSOR_Y: AtomicU32 = AtomicU32::new(0x3f00_0000);
static HOVER_SEQ: AtomicU64 = AtomicU64::new(0);
static HOVER_TAKEN: AtomicU64 = AtomicU64::new(0);
static MAP_CURSOR_ACTIVE: AtomicBool = AtomicBool::new(false);
static ZOOM_WHEEL: AtomicI32 = AtomicI32::new(0);
static DRAG: Mutex<Option<DragStep>> = Mutex::new(None);
static MAP_MOMENTUM: Mutex<Option<MapMomentum>> = Mutex::new(None);

fn lock<T>(m: &'static Mutex<T>) -> MutexGuard<'static, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The cursor, normalized to the client area (0..1 each way).
pub fn cursor_norm() -> [f32; 2] {
    [f32::from_bits(CURSOR_X.load(Ordering::Relaxed)), f32::from_bits(CURSOR_Y.load(Ordering::Relaxed))]
}

/// The cursor, if it moved since a menu last took it.
pub fn take_hover_if_moved() -> Option<[f32; 2]> {
    let seq = HOVER_SEQ.load(Ordering::Acquire);
    (HOVER_TAKEN.swap(seq, Ordering::AcqRel) != seq).then(cursor_norm)
}

/// The map's cursor follows the mouse (it moved, clicked or scrolled on the map).
pub fn map_cursor_active() -> bool {
    MAP_CURSOR_ACTIVE.load(Ordering::Relaxed)
}

pub fn set_map_cursor_active(on: bool) {
    MAP_CURSOR_ACTIVE.store(on, Ordering::Relaxed);
}

/// The wheel's delta on the map since it was last taken (positive: in).
pub fn take_zoom_wheel() -> i32 {
    ZOOM_WHEEL.swap(0, Ordering::AcqRel)
}

/// Immediately halts any coasting map drag momentum.
fn clear_map_momentum() {
    *lock(&MAP_MOMENTUM) = None;
}

/// The drag since it was last taken, or the next smoothly damped coasting
/// momentum step after a brisk map flick release.
pub fn take_drag() -> Option<DragStep> {
    if let Some(step) = lock(&DRAG).take() {
        *lock(&MAP_MOMENTUM) = None;
        return Some(step);
    }
    let mut momentum = lock(&MAP_MOMENTUM);
    let m = momentum.as_mut()?;
    let now = Instant::now();
    let dt = now.duration_since(m.last_tick).as_secs_f32();
    let Some((delta, next_vel)) = step_map_momentum(m.vel, dt.max(0.004)) else {
        *momentum = None;
        return None;
    };
    let anchor = [m.anchor_norm[0].clamp(0.10, 0.90), m.anchor_norm[1].clamp(0.18, 0.90)];
    let cur = [(anchor[0] + delta[0]).clamp(0.02, 0.98), (anchor[1] + delta[1]).clamp(0.12, 0.98)];
    m.vel = next_vel;
    m.last_tick = now;
    if next_vel == [0.0, 0.0] {
        *momentum = None;
    }
    Some(DragStep {
        prev_norm: anchor,
        cur_norm: cur,
        dx_px: (delta[0] * 1920.0).round() as i32,
        dy_px: (delta[1] * 1080.0).round() as i32,
    })
}

/// The map is open: as Darner's own hook on it sees it, or TrueKeys', whichever is in.
pub(super) fn map_open() -> bool {
    crate::mouselook::map_active() || crate::truekeys::map_open()
}

/// How many pixels the touchpad's width is, where the map cannot be asked what lies under a point.
const TOUCHPAD_PX: f32 = 1280.0;

/// One finger on a PlayStation pad's touchpad moves the map: by so much of the screen since the last report.
pub(super) fn touchpad_drag([x, y]: [f32; 2]) {
    if !x.is_finite() || !y.is_finite() || (x == 0.0 && y == 0.0) {
        return;
    }
    if crate::truekeys::map_open() {
        return crate::truekeys::pad::map_drag(x, y);
    }
    pads_cursor();
    clear_map_momentum();
    add_touchpad_drag(&mut lock(&DRAG), x, y);
}

/// Two fingers zoom it, about its middle: `delta` as a wheel's (120 a notch, positive: in).
pub(super) fn touchpad_zoom(delta: i32) {
    if crate::truekeys::map_open() {
        return crate::truekeys::pad::map_zoom(delta as f32 / 120.0);
    }
    pads_cursor();
    clear_map_momentum();
    ZOOM_WHEEL.fetch_add(delta, Ordering::AcqRel);
}

/// The map's cursor is a pad's again, in the middle, and not where the mouse was last.
fn pads_cursor() {
    set_map_cursor_active(false);
    CURSOR_X.store(0.5_f32.to_bits(), Ordering::Relaxed);
    CURSOR_Y.store(0.5_f32.to_bits(), Ordering::Relaxed);
}

fn add_touchpad_drag(drag: &mut Option<DragStep>, x: f32, y: f32) {
    let step = drag.get_or_insert(DragStep { prev_norm: [0.5; 2], cur_norm: [0.5; 2], dx_px: 0, dy_px: 0 });
    step.cur_norm = [(step.cur_norm[0] + x).clamp(0.05, 0.95), (step.cur_norm[1] + y).clamp(0.15, 0.95)];
    step.dx_px = step.dx_px.saturating_add((x * TOUCHPAD_PX).round() as i32);
    step.dy_px = step.dy_px.saturating_add((y * TOUCHPAD_PX).round() as i32);
}

fn clear_map_inputs() {
    ZOOM_WHEEL.store(0, Ordering::Relaxed);
    *lock(&DRAG) = None;
    *lock(&MAP_MOMENTUM) = None;
}

/// Discard any gesture interrupted by focus loss or a panel of ours.
pub(super) fn cancel() {
    lock(&UI).sync(UiMode::None);
    HOVER_TAKEN.store(HOVER_SEQ.load(Ordering::Acquire), Ordering::Release);
}

/// Real host gamepad input arrived: yield the map cursor back to the controller
/// immediately so a resting Windows cursor never blocks gamepad map navigation,
/// and cancel any in-flight menu clicks, pulses, or wheel scroll state.
pub(super) fn on_pad_activity() {
    let was_cursor = MAP_CURSOR_ACTIVE.swap(false, Ordering::Relaxed);
    let had_wheel = ZOOM_WHEEL.swap(0, Ordering::Relaxed) != 0;
    let had_momentum = lock(&MAP_MOMENTUM).take().is_some();
    let mut ui = lock(&UI);
    let has_gesture = ui.has_active_gesture();
    if !was_cursor && !had_wheel && !had_momentum && !has_gesture {
        return;
    }
    let mode = ui.mode;
    *ui = Ui { mode, ..Default::default() };
    *lock(&DRAG) = None;
    HOVER_TAKEN.store(HOVER_SEQ.load(Ordering::Acquire), Ordering::Release);
}

#[derive(Clone, Copy, Debug, Default)]
struct Held {
    down: bool,
    origin: (i32, i32),
    last: (i32, i32),
    origin_norm: [f32; 2],
    last_norm: [f32; 2],
    dragged: bool,
    consumed: bool,
}

impl Held {
    fn release(&mut self) -> bool {
        let was = std::mem::take(self);
        was.down && !was.dragged && !was.consumed
    }

    fn press(&mut self, at: (i32, i32), norm: [f32; 2]) {
        *self = Held { down: true, origin: at, last: at, origin_norm: norm, last_norm: norm, dragged: false, consumed: false };
    }

    /// The pixels moved and the step's start, `None` short of a drag.
    fn moved(&mut self, at: (i32, i32), norm: [f32; 2]) -> Option<((i32, i32), [f32; 2])> {
        if !self.down || self.consumed {
            return None;
        }
        let from = if self.dragged {
            (self.last, self.last_norm)
        } else {
            let (dx, dy) = (at.0 - self.origin.0, at.1 - self.origin.1);
            if dx * dx + dy * dy < DRAG_THRESHOLD_SQ {
                return None;
            }
            self.dragged = true;
            (self.origin, self.origin_norm)
        };
        self.last = at;
        self.last_norm = norm;
        Some(((at.0 - from.0.0, at.1 - from.0.1), from.1))
    }
}

/// A click's button, since when, and whether a frame had it.
#[derive(Debug)]
struct Pulse {
    button: u32,
    at: Instant,
    shown: bool,
}

#[derive(Debug, Default)]
struct Ui {
    mode: UiMode,
    last_xy: Option<(i32, i32)>,
    lmb: Held,
    mmb: Held,
    rmb: bool,
    xb1: bool,
    xb2: bool,
    pulses: Vec<Pulse>,
    wheel_steps: i32,
    wheel_rest: i32,
    /// The wheel's press: up or down, and since when; then a gap until.
    wheel_now: Option<(bool, Instant)>,
    wheel_free_at: Option<Instant>,
    /// Previous map left-click timestamp & pixel position for double-click waypoint toggle.
    map_last_click: Option<(Instant, (i32, i32))>,
    /// Delayed re-fire time for a map double-click `A` when an earlier `A` pulse was still active.
    map_a_retrigger_at: Option<Instant>,
    /// Exponentially smoothed map drag velocity (normalized screen units / sec) for flick coasting.
    map_drag_vel: [f32; 2],
    /// Timestamp of the most recent map drag motion event.
    map_drag_last_at: Option<Instant>,
}

static UI: Mutex<Ui> = Mutex::new(Ui {
    mode: UiMode::None,
    last_xy: None,
    lmb: Held { down: false, origin: (0, 0), last: (0, 0), origin_norm: [0.5; 2], last_norm: [0.5; 2], dragged: false, consumed: false },
    mmb: Held { down: false, origin: (0, 0), last: (0, 0), origin_norm: [0.5; 2], last_norm: [0.5; 2], dragged: false, consumed: false },
    rmb: false,
    xb1: false,
    xb2: false,
    pulses: Vec::new(),
    wheel_steps: 0,
    wheel_rest: 0,
    wheel_now: None,
    wheel_free_at: None,
    map_last_click: None,
    map_a_retrigger_at: None,
    map_drag_vel: [0.0; 2],
    map_drag_last_at: None,
});

impl Ui {
    fn has_active_gesture(&self) -> bool {
        self.lmb.down
            || self.lmb.dragged
            || self.mmb.down
            || self.mmb.dragged
            || self.rmb
            || self.xb1
            || self.xb2
            || !self.pulses.is_empty()
            || self.wheel_steps != 0
            || self.wheel_now.is_some()
            || self.map_last_click.is_some()
            || self.map_a_retrigger_at.is_some()
    }

    fn poll_buttons(&mut self, buttons_held: u32) {
        let held = |vk: u32| buttons_held & (1 << vk) != 0;
        // A map click is emitted on button-up. The physical poll can see
        // a release before the window receives that message (#218,
        // @hodenbaer in #1201). Use the message order for map gestures.
        if self.mode != UiMode::Map && !held(1) {
            self.lmb = Held::default();
        }
        if !held(2) {
            self.rmb = false;
        }
        if !held(5) {
            self.xb1 = false;
        }
        if !held(6) {
            self.xb2 = false;
        }
    }

    fn map_move_buttons(&mut self, wparam: usize) {
        // If a release was lost outside the client area, the next move
        // must not drag the map or finish the old click.
        if wparam & MK_LBUTTON == 0 {
            self.lmb = Held::default();
            if !self.mmb.down {
                self.map_drag_vel = [0.0; 2];
                self.map_drag_last_at = None;
            }
        }
        if wparam & MK_MBUTTON == 0 {
            self.mmb = Held::default();
            if !self.lmb.down {
                self.map_drag_vel = [0.0; 2];
                self.map_drag_last_at = None;
            }
        }
    }

    fn note_move_xy(&mut self, x: i32, y: i32) -> bool {
        match self.last_xy {
            None => {
                self.last_xy = Some((x, y));
                false
            }
            Some((lx, ly)) => {
                let (dx, dy) = (x - lx, y - ly);
                if dx * dx + dy * dy >= MAP_CURSOR_ACTIVATE_SQ {
                    self.last_xy = Some((x, y));
                    true
                } else {
                    false
                }
            }
        }
    }

    fn pulse_at(&mut self, button: u32, at: Instant) {
        self.pulses.retain(|p| p.button != button);
        self.pulses.push(Pulse { button, at, shown: false });
    }

    fn pulse(&mut self, button: u32) {
        self.pulse_at(button, Instant::now());
    }

    /// Fires a map waypoint `A` press with a guaranteed clean rising edge:
    /// immediate when `A` is currently low, or after [`MAP_RETRIGGER_GAP`] if
    /// an earlier `A` pulse is still active so rapid double-clicks always toggle cleanly.
    fn trigger_map_waypoint_dblclick(&mut self, now: Instant) {
        let a_active = self.pulses.iter().any(|p| {
            p.button == A && now.saturating_duration_since(p.at) < if p.shown { PULSE } else { LATE }
        });
        self.pulses.retain(|p| p.button != A);
        if a_active {
            self.map_a_retrigger_at = Some(now + MAP_RETRIGGER_GAP);
        } else {
            self.map_a_retrigger_at = None;
            self.pulses.push(Pulse { button: A, at: now, shown: false });
        }
    }

    /// Launches smooth coasting map momentum on drag release when the user finished
    /// with a brisk flick (not a slow pause-and-place drag).
    fn finish_map_drag_momentum(&mut self, anchor_norm: [f32; 2], now: Instant) {
        let recent = self.map_drag_last_at.is_some_and(|t| now.saturating_duration_since(t) <= MAP_MOMENTUM_PAUSE_CUTOFF);
        let vel = self.map_drag_vel;
        self.map_drag_vel = [0.0; 2];
        self.map_drag_last_at = None;
        if recent && vel[0].is_finite() && vel[1].is_finite() && vel[0].hypot(vel[1]) >= MAP_MOMENTUM_MIN_LAUNCH_SPEED {
            *lock(&MAP_MOMENTUM) = Some(MapMomentum { vel, anchor_norm, last_tick: now });
        } else {
            *lock(&MAP_MOMENTUM) = None;
        }
    }

    /// Queues menu/fallback scroll wheel notches, dropping stale opposite-direction
    /// backlog immediately when the user reverses scroll direction.
    fn push_wheel_delta(&mut self, delta: i32) {
        if delta == 0 {
            return;
        }
        if self.wheel_rest != 0 && (delta < 0) != (self.wheel_rest < 0) {
            self.wheel_rest = 0;
        }
        if self.wheel_steps != 0 && (delta < 0) != (self.wheel_steps < 0) {
            self.wheel_steps = 0;
        }
        self.wheel_rest = self.wheel_rest.saturating_add(delta);
        let notches = self.wheel_rest / 120;
        self.wheel_rest %= 120;
        self.wheel_steps = (self.wheel_steps + notches).clamp(-16, 16);
    }

    /// The clicks' buttons in the frame made at `now`.
    fn pulsed(&mut self, now: Instant) -> u32 {
        self.pulses.retain(|p| now.saturating_duration_since(p.at) < if p.shown { PULSE } else { LATE });
        self.pulses.iter_mut().fold(0, |all, p| {
            p.shown = true;
            all | p.button
        })
    }

    /// Follows the mode: a new mode starts clean (a button held across
    /// the change is never a click in it). Exiting a menu or the map back to
    /// the world also clears residual raw mouse motion so closing never jerks
    /// the gameplay camera.
    fn sync(&mut self, mode: UiMode) {
        if self.mode != mode {
            let from = self.mode;
            *self = Ui { mode, ..Default::default() };
            clear_map_inputs();
            HOVER_TAKEN.store(HOVER_SEQ.load(Ordering::Acquire), Ordering::Release);
            if mode != UiMode::Map {
                set_map_cursor_active(false);
            }
            if from != UiMode::None && mode == UiMode::None {
                crate::mouselook::clear_motion();
            }
        }
    }
}

fn client(hwnd: *mut std::ffi::c_void) -> Option<(i32, i32)> {
    let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: a plain query on a window of this process.
    (unsafe { wm::GetClientRect(hwnd, &mut rect) } != 0 && rect.right > 0 && rect.bottom > 0)
        .then_some((rect.right, rect.bottom))
}

/// Where the title's interface lies in the window: left, top, width and height, of 1 (their bits).
static INTERFACE: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];

/// The interface is not all of the window: the window has another shape, or the picture is wider than the interface.
pub(super) fn interface_at(place: [f32; 4]) {
    INTERFACE.iter().zip(place).for_each(|(to, v)| to.store(v.to_bits(), Ordering::Relaxed));
}

fn interface() -> [f32; 4] {
    let place = [0, 1, 2, 3].map(|i| f32::from_bits(INTERFACE[i].load(Ordering::Relaxed)));
    if place[2] > 0.0 && place[3] > 0.0 { place } else { [0.0, 0.0, 1.0, 1.0] }
}

fn norm_at(x: i32, y: i32, size: (i32, i32)) -> [f32; 2] {
    let [left, top, width, height] = interface();
    let at = [x as f32 / size.0 as f32, y as f32 / size.1 as f32];
    [((at[0] - left) / width).clamp(0.0, 1.0), ((at[1] - top) / height).clamp(0.0, 1.0)]
}

/// The messages the menus do not take while the input is held out: a press or
/// a wheel turn then would queue a pulse, or leave a button held, that presses
/// the title's buttons afterwards. A button pressed then is not held after it;
/// its release is still taken.
fn ignored_while_held_out(message: u32) -> bool {
    matches!(
        message,
        wm::WM_LBUTTONDOWN
            | wm::WM_RBUTTONDOWN
            | wm::WM_MBUTTONDOWN
            | wm::WM_XBUTTONDOWN
            | wm::WM_LBUTTONDBLCLK
            | wm::WM_RBUTTONDBLCLK
            | wm::WM_MBUTTONDBLCLK
            | wm::WM_XBUTTONDBLCLK
            | wm::WM_MOUSEWHEEL
    )
}

/// A window message while the mouse is the menus' (`mode` not `None`):
/// the cursor's position, clicks, drags and the wheel. Returns whether it
/// was taken (the bindings do not see it).
pub(super) fn window_message(mode: UiMode, hwnd: *mut std::ffi::c_void, message: u32, wparam: usize, lparam: isize) -> bool {
    let mut ui = lock(&UI);
    ui.sync(mode);
    if mode == UiMode::None {
        return false;
    }
    if crate::held_out() && ignored_while_held_out(message) {
        return true;
    }
    let at = ((lparam & 0xffff) as u16 as i16 as i32, ((lparam >> 16) & 0xffff) as u16 as i16 as i32);
    let size = client(hwnd);
    let norm = size.map_or_else(cursor_norm, |s| norm_at(at.0, at.1, s));
    let place = |norm: [f32; 2]| {
        let moved = cursor_norm() != norm;
        CURSOR_X.store(norm[0].to_bits(), Ordering::Relaxed);
        CURSOR_Y.store(norm[1].to_bits(), Ordering::Relaxed);
        if moved {
            HOVER_SEQ.fetch_add(1, Ordering::AcqRel);
        }
    };
    let map = mode == UiMode::Map;
    let raw_lmb_dblclk = message == wm::WM_LBUTTONDBLCLK;
    // A quick second click arrives as WM_*BUTTONDBLCLK when the window class uses CS_DBLCLKS.
    let message = match message {
        wm::WM_LBUTTONDBLCLK => wm::WM_LBUTTONDOWN,
        wm::WM_RBUTTONDBLCLK => wm::WM_RBUTTONDOWN,
        wm::WM_MBUTTONDBLCLK => wm::WM_MBUTTONDOWN,
        wm::WM_XBUTTONDBLCLK => wm::WM_XBUTTONDOWN,
        other => other,
    };
    match message {
        wm::WM_MOUSEMOVE => {
            if map {
                ui.map_move_buttons(wparam);
                let already_active = map_cursor_active();
                let moved_enough = ui.note_move_xy(at.0, at.1);
                if !already_active && !moved_enough && !ui.lmb.down && !ui.mmb.down {
                    return false;
                }
                if size.is_some() {
                    place(norm);
                }
                set_map_cursor_active(true);
                let step = ui.lmb.moved(at, norm).or_else(|| ui.mmb.moved(at, norm));
                if let Some(((dx, dy), prev)) = step {
                    let now = Instant::now();
                    ui.map_last_click = None;
                    clear_map_momentum();
                    let dt = ui.map_drag_last_at.map_or(0.016, |t| now.saturating_duration_since(t).as_secs_f32());
                    let delta_norm = if size.is_some() {
                        [norm[0] - prev[0], norm[1] - prev[1]]
                    } else {
                        [dx as f32 / 1920.0, dy as f32 / 1080.0]
                    };
                    ui.map_drag_vel = update_map_drag_vel(ui.map_drag_vel, delta_norm, dt);
                    ui.map_drag_last_at = Some(now);
                    let mut drag = lock(&DRAG);
                    match drag.as_mut() {
                        Some(s) => {
                            s.cur_norm = norm;
                            s.dx_px = s.dx_px.saturating_add(dx);
                            s.dy_px = s.dy_px.saturating_add(dy);
                        }
                        None => *drag = Some(DragStep { prev_norm: prev, cur_norm: norm, dx_px: dx, dy_px: dy }),
                    }
                }
            } else if size.is_some() {
                place(norm);
            }
        }
        wm::WM_LBUTTONDOWN => {
            place(norm);
            ui.lmb.press(at, norm);
            if map {
                let now = Instant::now();
                ui.last_xy = Some(at);
                set_map_cursor_active(true);
                clear_map_momentum();
                ui.map_drag_vel = [0.0; 2];
                ui.map_drag_last_at = Some(now);
                let near_last = ui.map_last_click.is_some_and(|(t, (lx, ly))| {
                    let (dx, dy) = (at.0 - lx, at.1 - ly);
                    now.saturating_duration_since(t) <= MAP_DBLCLICK_WINDOW && dx * dx + dy * dy <= MAP_DBLCLICK_DIST_SQ
                });
                if raw_lmb_dblclk || near_last {
                    // Double-click LMB on map: suppress accidental jitter drag & duplicate
                    // button-up firing, and emit an edge-guaranteed waypoint A pulse.
                    ui.lmb.consumed = true;
                    ui.map_last_click = None;
                    ui.trigger_map_waypoint_dblclick(now);
                } else {
                    ui.map_last_click = Some((now, at));
                }
            } else {
                ui.pulse(A);
            }
        }
        wm::WM_LBUTTONUP => {
            let was_dragged = ui.lmb.dragged;
            let anchor = ui.lmb.last_norm;
            if ui.lmb.release() && map {
                ui.pulse(A);
            } else if map && was_dragged {
                ui.finish_map_drag_momentum(anchor, Instant::now());
            }
        }
        wm::WM_MBUTTONDOWN if map => {
            place(norm);
            ui.last_xy = Some(at);
            set_map_cursor_active(true);
            clear_map_momentum();
            ui.map_drag_vel = [0.0; 2];
            ui.map_drag_last_at = Some(Instant::now());
            ui.mmb.press(at, norm);
        }
        wm::WM_MBUTTONUP if map => {
            let was_dragged = ui.mmb.dragged;
            let anchor = ui.mmb.last_norm;
            if ui.mmb.release() {
                ui.pulse(X);
            } else if was_dragged {
                ui.finish_map_drag_momentum(anchor, Instant::now());
            }
        }
        wm::WM_MBUTTONDOWN | wm::WM_MBUTTONUP => {}
        wm::WM_RBUTTONDOWN => {
            if map {
                // Cancel any in-flight map drag cleanly so releasing LMB/MMB later
                // cannot leak an unwanted waypoint A / X click.
                ui.lmb = Held::default();
                ui.mmb = Held::default();
                ui.map_last_click = None;
                ui.map_drag_vel = [0.0; 2];
                ui.map_drag_last_at = None;
                clear_map_inputs();
                set_map_cursor_active(true);
            }
            ui.rmb = true;
            ui.pulse(B);
        }
        wm::WM_RBUTTONUP => ui.rmb = false,
        wm::WM_XBUTTONDOWN | wm::WM_XBUTTONUP => {
            let down = message == wm::WM_XBUTTONDOWN;
            let (held, button) =
                if (wparam >> 16) & 0xffff == 2 { (&mut ui.xb2, RIGHT_SHOULDER) } else { (&mut ui.xb1, LEFT_SHOULDER) };
            *held = down;
            if down {
                ui.pulse(button);
            }
        }
        wm::WM_MOUSEWHEEL => {
            let delta = i32::from((wparam >> 16) as u16 as i16);
            if map && crate::mouselook::map_zoom_hooked() {
                clear_map_momentum();
                set_map_cursor_active(true);
                ZOOM_WHEEL.fetch_add(delta, Ordering::Relaxed);
            } else {
                ui.push_wheel_delta(delta);
            }
        }
        _ => return false,
    }
    true
}

/// The pad the mouse makes on the menus now; `buttons` the mouse buttons
/// held now (bits by virtual key), so a release the window missed lets go.
pub(super) fn pad(mode: UiMode, buttons_held: u32) -> PadState {
    let mut ui = lock(&UI);
    ui.sync(mode);
    if mode == UiMode::None {
        return PadState::default();
    }
    ui.poll_buttons(buttons_held);
    let now = Instant::now();
    if mode == UiMode::Map
        && let Some(at) = ui.map_a_retrigger_at
        && now >= at
    {
        ui.map_a_retrigger_at = None;
        ui.pulse_at(A, now);
    }
    let mut buttons = ui.pulsed(now);
    if mode == UiMode::Menu && ui.lmb.down {
        buttons |= A;
    }
    if ui.rmb {
        buttons |= B;
    }
    if ui.xb1 {
        buttons |= LEFT_SHOULDER;
    }
    if ui.xb2 {
        buttons |= RIGHT_SHOULDER;
    }
    // The wheel: one press per notch, a gap between.
    if let Some((_, since)) = ui.wheel_now
        && now.duration_since(since) >= WHEEL_PULSE
    {
        ui.wheel_now = None;
        ui.wheel_free_at = Some(now + WHEEL_GAP);
    }
    if ui.wheel_now.is_none() && ui.wheel_steps != 0 && ui.wheel_free_at.is_none_or(|t| now >= t) {
        let up = ui.wheel_steps > 0;
        ui.wheel_steps -= if up { 1 } else { -1 };
        ui.wheel_now = Some((up, now));
    }
    let mut pad = PadState { buttons, ..Default::default() };
    if let Some((up, _)) = ui.wheel_now {
        match mode {
            UiMode::Menu => pad.buttons |= if up { UP } else { DOWN },
            // The map without the zoom hook: the triggers zoom.
            _ => {
                if up {
                    pad.right_trigger = 1.0;
                } else {
                    pad.left_trigger = 1.0;
                }
            }
        }
    }
    pad
}

#[cfg(test)]
mod tests {
    use super::*;

    static SERIAL: Mutex<()> = Mutex::new(());

    #[test]
    fn a_poll_before_the_map_receives_button_up_must_not_lose_the_click() {
        let mut ui = Ui { mode: UiMode::Map, ..Default::default() };
        ui.lmb.press((100, 100), [0.5; 2]);
        ui.mmb.press((100, 100), [0.5; 2]);
        // The poll sees the physical release before Windows dispatches either up message.
        ui.poll_buttons(0);
        assert!(ui.lmb.release());
        assert!(ui.mmb.release());
        assert!(!ui.lmb.release());
        assert!(!ui.mmb.release());
    }

    #[test]
    fn queued_drag_and_missed_release_do_not_set_waypoints() {
        let mut ui = Ui { mode: UiMode::Map, ..Default::default() };
        ui.lmb.press((100, 100), [0.5; 2]);
        ui.poll_buttons(0);
        ui.map_move_buttons(MK_LBUTTON);
        assert!(ui.lmb.moved((120, 120), [0.6; 2]).is_some());
        assert!(!ui.lmb.release());

        ui.lmb.press((100, 100), [0.5; 2]);
        ui.mmb.press((100, 100), [0.5; 2]);
        ui.map_move_buttons(0);
        assert!(ui.lmb.moved((120, 120), [0.6; 2]).is_none());
        assert!(ui.mmb.moved((120, 120), [0.6; 2]).is_none());
        assert!(!ui.lmb.release());
        assert!(!ui.mmb.release());
    }

    #[test]
    fn menu_hold_still_ends_even_when_button_up_is_lost() {
        let mut ui = Ui { mode: UiMode::Menu, ..Default::default() };
        ui.lmb.press((100, 100), [0.5; 2]);
        ui.poll_buttons(0);
        assert!(!ui.lmb.down);
    }

    #[test]
    fn presses_and_the_wheel_are_a_panels_but_releases_are_not() {
        for down in [wm::WM_LBUTTONDOWN, wm::WM_RBUTTONDOWN, wm::WM_MBUTTONDOWN, wm::WM_XBUTTONDOWN, wm::WM_MOUSEWHEEL] {
            assert!(ignored_while_held_out(down));
        }
        for other in [wm::WM_LBUTTONUP, wm::WM_RBUTTONUP, wm::WM_MBUTTONUP, wm::WM_XBUTTONUP, wm::WM_MOUSEMOVE] {
            assert!(!ignored_while_held_out(other));
        }
    }

    #[test]
    fn the_touchpads_reports_add_up_to_one_drag_from_the_middle() {
        let mut drag = None;
        add_touchpad_drag(&mut drag, 0.1, -0.05);
        add_touchpad_drag(&mut drag, 0.15, -0.05);
        let step = drag.unwrap();
        assert_eq!(step.prev_norm, [0.5, 0.5]);
        assert!((step.cur_norm[0] - 0.75).abs() < 1e-5 && (step.cur_norm[1] - 0.4).abs() < 1e-5);
        assert_eq!((step.dx_px, step.dy_px), (320, -128));
        add_touchpad_drag(&mut drag, 5.0, -5.0);
        assert_eq!(drag.unwrap().cur_norm, [0.95, 0.15]);
    }

    #[test]
    fn a_click_lasts_and_no_frame_is_too_long_for_it() {
        let mut ui = Ui { mode: UiMode::Menu, ..Default::default() };
        ui.pulse(A);
        let clicked = ui.pulses[0].at;
        let after = |ui: &mut Ui, ms| ui.pulsed(clicked + Duration::from_millis(ms));
        assert_eq!([after(&mut ui, 10), after(&mut ui, 79), after(&mut ui, 81)], [A, A, 0]);
        ui.pulse(B);
        let clicked = ui.pulses[0].at;
        let after = |ui: &mut Ui, ms| ui.pulsed(clicked + Duration::from_millis(ms));
        assert_eq!([after(&mut ui, 300), after(&mut ui, 316)], [B, 0]);
        ui.pulse(B);
        assert_eq!(after(&mut ui, 5000), 0);
    }

    #[test]
    fn stationary_mouse_does_not_steal_map_cursor_and_pad_yields_it_back() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut ui = Ui::default();
        assert!(!ui.note_move_xy(500, 300));
        assert!(!ui.note_move_xy(500, 300));
        assert!(!ui.note_move_xy(501, 300));
        assert!(ui.note_move_xy(503, 300));

        set_map_cursor_active(true);
        ZOOM_WHEEL.store(120, Ordering::Relaxed);
        on_pad_activity();
        assert!(!map_cursor_active());
        assert_eq!(ZOOM_WHEEL.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn map_double_click_guarantees_clean_rising_edge_for_waypoint_toggle() {
        let mut ui = Ui { mode: UiMode::Map, ..Default::default() };
        let t0 = Instant::now();
        // First click already fired A and is still active.
        ui.pulse_at(A, t0);
        assert_eq!(ui.pulsed(t0 + Duration::from_millis(10)), A);
        // Rapid double-click 20 ms later must drop active A and schedule clean retrigger.
        ui.trigger_map_waypoint_dblclick(t0 + Duration::from_millis(20));
        assert_eq!(ui.pulsed(t0 + Duration::from_millis(25)), 0);
        let retrigger = ui.map_a_retrigger_at.expect("retrigger scheduled");
        assert!(retrigger >= t0 + Duration::from_millis(20) + MAP_RETRIGGER_GAP);
        // Once elapsed, re-firing emits a fresh A pulse.
        ui.map_a_retrigger_at = None;
        ui.pulse_at(A, retrigger);
        assert_eq!(ui.pulsed(retrigger + Duration::from_millis(5)), A);

        // When no A pulse is active, double-click fires A immediately.
        let later = retrigger + PULSE + Duration::from_millis(20);
        assert_eq!(ui.pulsed(later), 0);
        ui.trigger_map_waypoint_dblclick(later);
        assert!(ui.map_a_retrigger_at.is_none());
        assert_eq!(ui.pulsed(later + Duration::from_millis(5)), A);
    }

    #[test]
    fn map_momentum_glides_smoothly_and_stops_dead_after_pause() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        // Brisk flick coasts smoothly and decays monotonically to stop.
        let mut vel = [1.5_f32, -0.5_f32];
        let mut total_x = 0.0_f32;
        let mut steps = 0;
        while let Some((delta, next)) = step_map_momentum(vel, 0.016) {
            total_x += delta[0];
            assert!(next[0].hypot(next[1]) < vel[0].hypot(vel[1]));
            vel = next;
            steps += 1;
            assert!(steps < 120, "momentum must terminate promptly");
            if vel == [0.0, 0.0] {
                break;
            }
        }
        // Exact integral of 1.5 * exp(-7.5 * t) from 0..inf is 1.5 / 7.5 = 0.20.
        assert!((total_x - 0.20).abs() < 0.015, "total_x={total_x}");

        // Pause before button-up stops dead with zero drift.
        let mut ui = Ui { mode: UiMode::Map, ..Default::default() };
        let t0 = Instant::now();
        ui.map_drag_vel = [2.0, 0.0];
        ui.map_drag_last_at = Some(t0);
        ui.finish_map_drag_momentum([0.5, 0.5], t0 + MAP_MOMENTUM_PAUSE_CUTOFF + Duration::from_millis(10));
        assert!(lock(&MAP_MOMENTUM).is_none());
    }

    #[test]
    fn menu_wheel_reversal_clears_stale_backlog_immediately() {
        let mut ui = Ui { mode: UiMode::Menu, ..Default::default() };
        ui.push_wheel_delta(360);
        ui.push_wheel_delta(60);
        assert_eq!((ui.wheel_steps, ui.wheel_rest), (3, 60));
        // Reversing direction drops both stale steps and fractional remainder.
        ui.push_wheel_delta(-120);
        assert_eq!((ui.wheel_steps, ui.wheel_rest), (-1, 0));
    }

    #[test]
    fn pad_activity_clears_in_flight_menu_gestures_even_without_map_cursor() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut ui = lock(&UI);
        *ui = Ui { mode: UiMode::Menu, ..Default::default() };
        ui.lmb.press((100, 100), [0.5; 2]);
        ui.pulse(A);
        ui.push_wheel_delta(240);
        drop(ui);
        set_map_cursor_active(false);
        on_pad_activity();
        let ui = lock(&UI);
        assert_eq!(ui.mode, UiMode::Menu);
        assert!(!ui.has_active_gesture());
    }
}
