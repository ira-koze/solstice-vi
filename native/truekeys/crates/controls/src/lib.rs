//! truekeys-controls: keyboard & mouse for game.exe (the supported build) that drives the game's own
//! control actions, per player state, instead of pretending to be a controller.
//!
//! Every frame: read the keys (the game's keyboard table; mouse buttons and wheel from Windows),
//! work out the player's state (on foot, which vehicle, passenger, or a menu that took the pad),
//! look each held key up in `truekeys.ini` (next to the game; written on first start, reloaded
//! when saved), add up the values per action and hand them to the game's action readers
//! ([`hooks`]). The mouse turns the camera inside the cameras' own update ([`camera`]).
//!
//! Log: `truekeys-run<N>.log` next to the game: the bindings read, state changes, and per key
//! press which actions it drove and how often the game read each one (0 reads = that action
//! doesn't do anything this way; try another action or a group).

#![cfg_attr(not(test), no_std)]

extern crate alloc;

#[cfg(not(test))]
extern crate truekeys_host as host;

mod camera;
#[cfg_attr(test, allow(dead_code))]
mod config;
#[cfg(not(test))]
mod devtools;
#[cfg_attr(test, allow(dead_code))]
mod door;
#[cfg_attr(test, allow(dead_code))]
mod gym;
#[cfg(not(test))]
mod hooks;
mod menu;
mod meter;
#[cfg_attr(test, allow(dead_code))]
mod meditation;
mod meter_font;
#[cfg_attr(test, allow(dead_code))]
mod pause_scroll;
mod runfiles;
#[cfg_attr(not(windows), allow(dead_code))]
mod toast;
mod ui;
mod peek;
mod picker;
mod weapons;
#[cfg(not(test))]
mod srclookup;
mod worldmap;
mod fishing;
#[cfg_attr(test, allow(dead_code))]
mod pool;
#[cfg_attr(test, allow(dead_code))]
mod scope;
#[cfg_attr(test, allow(dead_code))]
mod radiomenu;
#[cfg_attr(test, allow(dead_code))]
mod cable;
mod confine;
mod device;
mod native_host;
mod phone_call;
#[cfg(not(test))]
mod phone_hud;
mod phone_navigation;
#[cfg_attr(test, allow(dead_code))]
mod viewfinder;
mod tap_hold;
#[cfg_attr(test, allow(dead_code))]
mod vodka;
/// The native mouse look's call sites are redirected (camera.rs).
#[cfg(not(test))]
static LOOK_HOOKED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Drop a previous page's wheel keys and release them for one frame.
/// Keep only a fresh sample taken on the frame that changed pages (FiveNine/truekeys PR #280).
pub(crate) fn discard_old_wheel(
    fresh: i32,
    held: &mut alloc::vec::Vec<u16>,
    queue: &mut i32,
    until: &mut [u64; 2],
    next: &mut u64,
) {
    held.retain(|&key| !matches!(key, config::WHEEL_UP | config::WHEEL_DOWN));
    *queue = fresh.clamp(-2, 2);
    *until = [0; 2];
    *next = 0;
}

/// Maximum tap duration and inter-tap gap (ms) for opt-in double-tap-W sprint.
pub(crate) const DOUBLE_TAP_WINDOW_MS: u64 = 280;

/// Opt-in double-tap forward key to sprint on foot (`[options] double_tap_sprint = on`).
/// Requires a short first tap (<= 280 ms) followed quickly (<= 280 ms) by a second hold so normal
/// walking stops and resumes never trigger accidental sprinting.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct DoubleTapSprint {
    was_down: bool,
    press_ms: u64,
    armed_release_ms: Option<u64>,
    latched: bool,
}

impl DoubleTapSprint {
    pub(crate) fn reset(&mut self) {
        self.armed_release_ms = None;
        self.latched = false;
    }

    pub(crate) fn step(&mut self, forward_down: bool, now_ms: u64, allow_on_foot: bool, manual_sprint: bool) -> bool {
        if !allow_on_foot {
            self.was_down = forward_down;
            self.armed_release_ms = None;
            self.latched = false;
            return false;
        }
        if manual_sprint {
            self.latched = false;
            self.armed_release_ms = None;
        }
        if forward_down && !self.was_down {
            if self.armed_release_ms.is_some_and(|t| now_ms.saturating_sub(t) <= DOUBLE_TAP_WINDOW_MS) {
                self.latched = true;
                self.armed_release_ms = None;
            } else {
                self.press_ms = now_ms;
                self.armed_release_ms = None;
            }
        } else if !forward_down && self.was_down {
            if !self.latched && now_ms.saturating_sub(self.press_ms) <= DOUBLE_TAP_WINDOW_MS {
                self.armed_release_ms = Some(now_ms);
            } else {
                self.armed_release_ms = None;
            }
            self.latched = false;
        }
        self.was_down = forward_down;
        self.latched && forward_down && !manual_sprint
    }
}

/// Fast `e^x` approximation for `x <= 0` (`no_std`).
fn exp_neg_f32(x: f32) -> f32 {
    if x <= -12.0 {
        return 0.0;
    }
    let s = x * 0.25;
    let p = 1.0 + s * (1.0 + s * (0.5 + s * (1.0 / 6.0 + s / 24.0)));
    let p2 = p * p;
    (p2 * p2).clamp(0.0, 1.0)
}

/// Spring-centered virtual flight stick for opt-in `[mouse] mouse_flight` in planes & helicopters.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct MouseFlightStick {
    x: f32,
    y: f32,
}

impl MouseFlightStick {
    pub(crate) fn reset(&mut self) {
        self.x = 0.0;
        self.y = 0.0;
    }

    /// Advances the virtual flight stick (`x`: right `+`, `y`: pitch up `+` / pitch down `-`).
    pub(crate) fn step(&mut self, dx: i32, dy: i32, sens: f32, invert_y: bool, dt_ms: u64) -> (f32, f32) {
        let decay = exp_neg_f32(-(dt_ms.min(100) as f32) / 220.0);
        let gain = 0.0028 * sens.clamp(0.1, 5.0);
        let y_sign = if invert_y { 1.0 } else { -1.0 };
        let mut x = self.x * decay + dx as f32 * gain;
        let mut y = self.y * decay + dy as f32 * gain * y_sign;
        let len = fast_sqrt(x * x + y * y);
        if len > 1.0 {
            x /= len;
            y /= len;
        }
        if x.abs() < 0.015 {
            x = 0.0;
        }
        if y.abs() < 0.015 {
            y = 0.0;
        }
        self.x = x;
        self.y = y;
        (x, y)
    }
}

/// Drives aircraft pitch + roll (`PitchRoll`) or pitch + yaw (`PitchYaw`) from [`MouseFlightStick`]
/// without fighting simultaneous numpad/rudder overrides (larger magnitude wins).
pub(crate) fn apply_mouse_flight(
    values: &mut alloc::collections::BTreeMap<usize, f32>,
    mode: config::MouseFlight,
    stick: (f32, f32),
    is_plane: bool,
) {
    if mode == config::MouseFlight::Off {
        return;
    }
    let merge = |values: &mut alloc::collections::BTreeMap<usize, f32>, id: usize, v: f32| {
        if v.abs() < 1e-4 {
            return;
        }
        let cur = values.get(&id).copied().unwrap_or(0.0);
        if v.abs() > cur.abs() {
            values.insert(id, v);
        }
    };
    let (x, y) = stick;
    if y.abs() >= 0.015 {
        // Matches @PITCH_UP (+1) / @PITCH_DOWN (-1) in truekeys.ini.
        for id in [0x0E0usize, 0x0E3, 0x09B, 0x042] {
            merge(values, id, y);
        }
        if y > 0.0 {
            merge(values, if is_plane { 0x0E4 } else { 0x0E1 }, y);
        } else {
            merge(values, if is_plane { 0x0E5 } else { 0x0E2 }, -y);
        }
    }
    if x.abs() >= 0.015 {
        match mode {
            config::MouseFlight::PitchRoll => {
                for id in [0x0DAusize, 0x0DD, 0x09A, 0x041] {
                    merge(values, id, x);
                }
                if x > 0.0 {
                    merge(values, if is_plane { 0x0DF } else { 0x0DC }, x);
                } else {
                    merge(values, if is_plane { 0x0DE } else { 0x0DB }, -x);
                }
            }
            config::MouseFlight::PitchYaw => {
                if x > 0.0 {
                    merge(values, 0x0B7, x); // VEH_FLY_YAW_RIGHT
                    merge(values, 0x0B9, x); // VEH_PLANE_YAW_RIGHT
                } else {
                    merge(values, 0x0B6, -x); // VEH_FLY_YAW_LEFT
                    merge(values, 0x0B8, -x); // VEH_PLANE_YAW_LEFT
                }
            }
            config::MouseFlight::Off => {}
        }
    }
}

/// The navigation key a numpad key doubles as with NumLock off (Num6 = Right, Num0 = Insert, ...).
/// Some hosts put an arrow / navigation press in the game's keyboard table as this numpad key too.
pub(crate) fn numpad_twin(numpad: u16) -> Option<u16> {
    Some(match numpad {
        0x60 => 0x2D, // Num0: Insert
        0x61 => 0x23, // Num1: End
        0x62 => 0x28, // Num2: Down
        0x63 => 0x22, // Num3: Page Down
        0x64 => 0x25, // Num4: Left
        0x66 => 0x27, // Num6: Right
        0x67 => 0x24, // Num7: Home
        0x68 => 0x26, // Num8: Up
        0x69 => 0x21, // Num9: Page Up
        0x6E => 0x2E, // Decimal: Delete
        _ => return None,
    })
}

/// Weapon-wheel radial puck deadzone (0.08 / 0.004 = 20 counts at wheel_sensitivity = 1.0).
pub(crate) const WHEEL_DEADZONE: f32 = 0.08;
/// Compact internal tracking puck radius (3.3x tighter than 1.0 -> 4.2x faster opposite-slot switches).
pub(crate) const WHEEL_TRACK_RADIUS: f32 = 0.30;
/// Angular release-jitter hysteresis (~3 degrees: cos(3°) ≈ 0.99863).
pub(crate) const WHEEL_HYSTERESIS_COS: f32 = 0.9986;

/// Normalized compact radial puck for the weapon wheel.
///
/// Retail `game_scarlett_master.exe` (`0x036ABF40` / `0x036AC044`) silently rejects all radial
/// stick vectors with `|v| <= 0.60` and holds the stale slot for 201 ms (`0x036AC095`) before
/// zeroing it. Clamping the internal puck to `R = 0.30` and always emitting a unit-length output
/// (`|out| = 1.0 > 0.60`) once engaged cuts first selection from 150 -> 20 counts (7.5x) and
/// opposite-sector switches from 400 -> 95 counts (4.2x) with zero deadzone stall or release slip.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct WheelRadial {
    ptr: (f32, f32),
    locked: Option<(f32, f32)>,
}

impl WheelRadial {
    pub(crate) fn reset(&mut self) {
        self.ptr = (0.0, 0.0);
        self.locked = None;
    }

    pub(crate) fn step(&mut self, dx: i32, dy: i32, wheel_sens: f32) -> Option<(f32, f32)> {
        let motion = dx.saturating_abs().saturating_add(dy.saturating_abs());
        // Tiny 1-2 count tremor while lifting off Tab never drifts an already-selected sector.
        if self.locked.is_some() && motion <= 2 {
            return self.locked;
        }
        let s = 0.004 * wheel_sens.max(0.05);
        let (mut x, mut y) = (self.ptr.0 + dx as f32 * s, self.ptr.1 + dy as f32 * s);
        let mut len = fast_sqrt(x * x + y * y);
        if len > WHEEL_TRACK_RADIUS {
            let k = WHEEL_TRACK_RADIUS / len;
            x *= k;
            y *= k;
            len = WHEEL_TRACK_RADIUS;
        }
        self.ptr = (x, y);
        if len > WHEEL_DEADZONE {
            let (ux, uy) = (x / len, y / len);
            let keep_locked = self.locked.is_some_and(|(lx, ly)| {
                motion <= 8 && (ux * lx + uy * ly) >= WHEEL_HYSTERESIS_COS
            });
            if !keep_locked {
                self.locked = Some((ux, uy));
            }
        }
        self.locked
    }

    #[cfg(test)]
    pub(crate) fn ptr(&self) -> (f32, f32) {
        self.ptr
    }
}

/// Immediate initial steering bite on tap so keyboard steering never feels sluggish.
pub(crate) const STEER_INITIAL_BITE: f32 = 0.28;
/// Fall-to-center time ratio relative to rise time (55 ms fall at default 120 ms rise).
const STEER_FALL_RATIO: f32 = 55.0 / 120.0;
/// Counter-steer reversal multiplier (2.5x snappy snap when flipping Left <-> Right).
const STEER_COUNTER_MULT: f32 = 2.5;

/// Counter-steer-aware analog steering ramp for keyboard vehicle driving.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SteerRamp {
    value: f32,
    last_ms: u64,
}

impl SteerRamp {
    pub(crate) fn reset(&mut self) {
        self.value = 0.0;
        self.last_ms = 0;
    }

    pub(crate) fn step(&mut self, target: f32, now_ms: u64, rise_ms: u64) -> f32 {
        let target = if target.is_finite() { target.clamp(-1.0, 1.0) } else { 0.0 };
        if rise_ms == 0 {
            self.value = target;
            self.last_ms = 0;
            return self.value;
        }
        let raw_dt = now_ms.saturating_sub(self.last_ms);
        let dt = if self.last_ms == 0 || raw_dt > 100 { 16 } else { raw_dt } as f32;
        self.last_ms = now_ms;
        let rise = rise_ms as f32;
        let fall = (rise * STEER_FALL_RATIO).max(16.0);
        if target.abs() < 1e-4 {
            let step = dt / fall;
            if self.value.abs() <= step {
                self.value = 0.0;
            } else {
                self.value -= self.value.signum() * step;
            }
        } else if target * self.value < 0.0 {
            // Reversing steering direction: fast 2.5x counter-steer snap across zero.
            let step = (dt / rise) * STEER_COUNTER_MULT;
            let sign = target.signum();
            let next = self.value + sign * step;
            if next * sign >= 0.0 {
                self.value = next.abs().max(STEER_INITIAL_BITE.min(target.abs())) * sign;
            } else {
                self.value = next;
            }
        } else {
            let sign = target.signum();
            if self.value.abs() < STEER_INITIAL_BITE && target.abs() >= STEER_INITIAL_BITE {
                self.value = STEER_INITIAL_BITE * sign;
            }
            let step = (1.0 - STEER_INITIAL_BITE) * (dt / rise);
            let diff = target - self.value;
            if diff.abs() <= step {
                self.value = target;
            } else {
                self.value += diff.signum() * step;
            }
        }
        self.value = self.value.clamp(-1.0, 1.0);
        self.value
    }
}

/// Applies [`SteerRamp`] to ground/boat vehicle steering actions while strictly resetting when off
/// or outside land/boat vehicles.
pub(crate) fn apply_vehicle_steer_ramp(
    values: &mut alloc::collections::BTreeMap<usize, f32>,
    ramp: &mut SteerRamp,
    active: bool,
    now_ms: u64,
    rise_ms: u64,
) {
    const LR_IDS: [usize; 4] = [0x09A, 0x122, 0x112, 0x041]; // VEH_MOVE_LR, VEH_CAR_TURN_LR, VEH_BOAT_TURN_LR, MOVE_LR
    const LEFT_IDS: [usize; 4] = [0x09E, 0x123, 0x113, 0x045];
    const RIGHT_IDS: [usize; 4] = [0x09F, 0x124, 0x114, 0x046];
    if !active || rise_ms == 0 {
        ramp.reset();
        return;
    }
    let raw = LR_IDS
        .iter()
        .find_map(|id| values.get(id).copied().filter(|v| v.abs() > 1e-4))
        .unwrap_or_else(|| {
            let r = RIGHT_IDS.iter().filter_map(|id| values.get(id).copied()).fold(0.0f32, f32::max);
            let l = LEFT_IDS.iter().filter_map(|id| values.get(id).copied()).fold(0.0f32, f32::max);
            r - l
        });
    let out = ramp.step(raw, now_ms, rise_ms);
    if out.abs() < 1e-4 {
        return;
    }
    for id in LR_IDS {
        values.insert(id, out);
    }
    let (left, right) = ((-out).max(0.0), out.max(0.0));
    for id in LEFT_IDS {
        if left > 0.0 {
            values.insert(id, left);
        } else {
            values.remove(&id);
        }
    }
    for id in RIGHT_IDS {
        if right > 0.0 {
            values.insert(id, right);
        } else {
            values.remove(&id);
        }
    }
}

/// On-foot slow-walk state (toggle or hold; auto-clears on sprint, vehicle entry, or menu).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct WalkState {
    active: bool,
    was_down: bool,
}

impl WalkState {
    pub(crate) fn step(&mut self, key_down: bool, toggle_mode: bool, allow_on_foot: bool, sprinting: bool) -> bool {
        if !allow_on_foot || sprinting {
            self.active = false;
            self.was_down = key_down;
            return false;
        }
        if toggle_mode {
            if key_down && !self.was_down {
                self.active = !self.active;
            }
            self.was_down = key_down;
            self.active
        } else {
            self.was_down = key_down;
            self.active = key_down;
            self.active
        }
    }
}

/// Scales on-foot movement actions (`MOVE_LR`, `MOVE_UD`, `MOVE_*_ONLY`) by `walk_scale`.
pub(crate) fn apply_walk_scale(values: &mut alloc::collections::BTreeMap<usize, f32>, scale: f32) {
    let scale = if scale.is_finite() { scale.clamp(0.1, 1.0) } else { 0.38 };
    if scale >= 0.999 {
        return;
    }
    for id in [0x041usize, 0x042, 0x043, 0x044, 0x045, 0x046] {
        if let Some(v) = values.get_mut(&id) {
            *v *= scale;
        }
    }
}

fn fast_sqrt(v: f32) -> f32 {
    if v <= 0.0 {
        return 0.0;
    }
    let mut x = f32::from_bits((v.to_bits() >> 1) + 0x1FBD_1DF5);
    for _ in 0..3 {
        x = 0.5 * (x + v / x);
    }
    x
}

/// Release-gated mouse-button swallow across weapon-wheel open/close: any click held while the
/// wheel is open stays suppressed until physically released (zero stray gunfire, zero fixed post-Tab
/// lockout for fresh shots).
pub(crate) fn update_wheel_swallow(swallow: &mut [bool; 2], wheel_held: bool, lmb: bool, rmb: bool) {
    for (slot, down) in swallow.iter_mut().zip([lmb, rmb]) {
        *slot = down && (wheel_held || *slot);
    }
}

pub(crate) fn wheel_button_suppressed(swallow: [bool; 2], vk: u16) -> bool {
    match vk {
        0x01 => swallow[0],
        0x02 => swallow[1],
        _ => false,
    }
}

/// Whether the open phone takes over relative mouse camera movement (`phone_navigation_sensitivity > 0`).
/// Phone button/wheel routing and gunfire suppression always run whenever the phone is visible.
pub(crate) fn phone_takes_camera(phone_here: bool, phone_sensitivity: f32) -> bool {
    phone_here && phone_sensitivity > 0.0
}

/// Action-table IDs for contextual & scripted trigger prompts (`CONTEXT_LT`, `CONTEXT_RT`,
/// `SCRIPT_LT`, `SCRIPT_RT`).
pub(crate) const CONTEXT_TRIGGER_IDS: [usize; 4] = [0x097, 0x098, 0x2C3, 0x2C4];

/// Maximum source-list entries rebound natively by `KEYBIND` and `srclookup`.
pub(crate) const KEYBIND_MAX_ENTRIES: usize = 8;

/// Computes the effective `[left, right, shared]` trigger-pressure levels sent to `hooks::set_pressure`.
///
/// Outside a vehicle (on foot), sub-100% pressure ONLY applies while the trigger-pressure meter is
/// open (`meter_open`) or the safe drill's rings are active (`rings_up`). Otherwise returns full
/// `[1.0; 3]` so foot chores/QTEs (`CONTEXT_LT`/`CONTEXT_RT`/`SCRIPT_LT`/`SCRIPT_RT`) are never
/// silently scaled down or zeroed. Vehicle cruise-throttle persists normally while `in_vehicle`.
pub(crate) fn effective_trigger_pressure(
    pad_mode: bool,
    in_vehicle: bool,
    meter_open: bool,
    rings_up: bool,
    split: Option<[f32; 2]>,
    throttle: f32,
) -> [f32; 3] {
    if pad_mode || (!in_vehicle && !meter_open && !rings_up) {
        return [1.0; 3];
    }
    let [left, right] = split.unwrap_or([throttle; 2]);
    [left, right, throttle]
}

/// Resets `throttle` back to 100% (`1.0`) when closing the trigger-pressure meter outside a
/// vehicle (and outside active safe-drill rings), returning the previous sub-100% level if reset.
pub(crate) fn reset_foot_throttle_on_meter_close(
    throttle: &mut f32,
    was_open: bool,
    is_open: bool,
    in_vehicle: bool,
    rings_up: bool,
) -> Option<f32> {
    if was_open && !is_open && !in_vehicle && !rings_up {
        let prev = *throttle;
        *throttle = 1.0;
        return (prev < 0.999).then_some(prev);
    }
    None
}

/// Suppresses unarmed `[melee]` (`F23`) injection while both mouse buttons are held simultaneously
/// (dual-trigger chords like Fix Steps `PULL` / gym lift) or while any `CONTEXT_LT/RT` /
/// `SCRIPT_LT/RT` trigger prompt is actively polled by the game.
pub(crate) fn suppress_unarmed_melee(lmb: bool, rmb: bool, context_trigger_polled: bool) -> bool {
    (lmb && rmb) || context_trigger_polled
}

/// Configured native VKs used when rebinding hidden context mappings discovered by `srclookup`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HiddenKeys {
    pub wheel: Option<u16>,
    pub focus: Option<u16>,
    pub left_dpad: u16,
    pub rt: u16,
    pub lt: u16,
    pub rb: u16,
    pub a: u16,
    pub b: u16,
    pub x: u16,
    pub y: u16,
}

/// Native key assignment chosen for a hidden context mapping (outside the player's action table).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HiddenBind {
    /// Every entry in the mapping's source list gets the same VK.
    Single(&'static str, u16),
    /// Distinct per-source VKs for a 2-source `LT + RT` (`0x3009` + `0x300C`) chord mapping.
    LtRtCombo(&'static str, u16, u16),
}

/// Classifies a hidden context mapping's pad sources into its native PC binding.
pub(crate) fn classify_hidden_mapping(
    srcs: &[u32],
    by_binding: Option<u16>,
    keypad: Option<u16>,
    keys: HiddenKeys,
) -> Option<HiddenBind> {
    if srcs.is_empty() {
        return None;
    }
    if let Some(vk) = by_binding {
        return Some(HiddenBind::Single("DPADMAP", vk));
    }
    if let Some(vk) = keypad {
        return Some(HiddenBind::Single("KEYPADMAP", vk));
    }
    let only = |src: u32| srcs.iter().all(|&v| v == src);
    let focus = srcs.contains(&0x300A) && srcs.contains(&0x300D) && srcs.iter().all(|&v| v == 0x300A || v == 0x300D);
    let lt_rt = srcs.contains(&0x3009) && srcs.contains(&0x300C) && srcs.iter().all(|&v| v == 0x3009 || v == 0x300C);
    if only(0x3008) {
        keys.wheel.map(|k| HiddenBind::Single("WHEELMAP", k))
    } else if focus {
        keys.focus.map(|k| HiddenBind::Single("FOCUSMAP", k))
    } else if lt_rt && keys.lt != keys.rt {
        Some(HiddenBind::LtRtCombo("CTXCOMBO", keys.lt, keys.rt))
    } else if only(0x3003) {
        Some(HiddenBind::Single("RADIOMAP", keys.left_dpad))
    } else if only(0x3000) {
        Some(HiddenBind::Single("DPADMAP", 0x26))
    } else if only(0x3002) {
        Some(HiddenBind::Single("DPADMAP", 0x28))
    } else if only(0x3001) {
        Some(HiddenBind::Single("DPADMAP", 0x27))
    } else if only(0x300C) {
        Some(HiddenBind::Single("CTXMAP", keys.rt))
    } else if only(0x3009) {
        Some(HiddenBind::Single("CTXMAP", keys.lt))
    } else if only(0x300B) {
        Some(HiddenBind::Single("CTXMAP", keys.rb))
    } else if only(0x3006) {
        Some(HiddenBind::Single("CTXMAP", keys.a))
    } else if only(0x3005) {
        Some(HiddenBind::Single("CTXMAP", keys.b))
    } else if only(0x3007) {
        Some(HiddenBind::Single("CTXMAP", keys.x))
    } else if only(0x3004) {
        Some(HiddenBind::Single("CTXMAP", keys.y))
    } else {
        None
    }
}

/// The door / safe keypad's buttons: hidden mappings on one D-pad direction each, made when a
/// keypad opens. They go to the walk keys (`Config::walk_keys`, as the stick prompts do:
/// W / S / A / D, or Z / S / Q / D where the player walks with those) instead of the arrows: the
/// player can't walk while a keypad is open, and Space presses the digit. Its left (0x2014A)
/// would otherwise go with the other D-pad-left-only mappings to the radio menu's key (F15).
/// Each entry: binding id, walk direction (up, down, left, right), fallback VK when none is bound.
const KEYPAD_BY_BINDING: [(u32, usize, u16); 4] = [(0x201F6, 0, 0x57), (0x2010E, 1, 0x53), (0x2014A, 2, 0x41), (0x20269, 3, 0x44)];

/// Resolves a hidden keypad direction binding to the player's configured walk key, falling back
/// to W / S / A / D when a walk direction is unbound (`Darner 17fabb2c`, Badjo).
pub(crate) fn keypad_key_for(binding: u32, walk: [Option<u16>; 4]) -> Option<u16> {
    KEYPAD_BY_BINDING.iter().find(|&&(b, ..)| b == binding).map(|&(_, way, vk)| walk[way].unwrap_or(vk))
}

#[cfg(test)]
mod keypad_tests {
    use super::keypad_key_for;
    use crate::config::{Config, key_code};

    #[test]
    fn keypad_directions_follow_custom_walk_keys_and_fall_back_to_wasd() {
        let zqsd = [key_code("Z"), key_code("S"), key_code("Q"), key_code("D")];
        assert_eq!(keypad_key_for(0x201F6, zqsd), key_code("Z"));
        assert_eq!(keypad_key_for(0x2010E, zqsd), key_code("S"));
        assert_eq!(keypad_key_for(0x2014A, zqsd), key_code("Q"));
        assert_eq!(keypad_key_for(0x20269, zqsd), key_code("D"));
        assert_eq!(keypad_key_for(0x99999, zqsd), None);

        // Unbound walk directions fall back cleanly to W / S / A / D.
        let partial = [None, key_code("K"), None, key_code("L")];
        assert_eq!(keypad_key_for(0x201F6, partial), Some(0x57));
        assert_eq!(keypad_key_for(0x2010E, partial), key_code("K"));
        assert_eq!(keypad_key_for(0x2014A, partial), Some(0x41));
        assert_eq!(keypad_key_for(0x20269, partial), key_code("L"));

        // End-to-end with parsed AZERTY config.
        let (cfg, notes) = Config::parse("[groups]\n@UP = MOVE_UD*-1\n@DN = MOVE_UD\n@LT = MOVE_LR*-1\n@RT = MOVE_LR\n[foot]\nZ = @UP\nS = @DN\nQ = @LT\nD = @RT\n");
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(keypad_key_for(0x201F6, cfg.walk_keys()), key_code("Z"));
        assert_eq!(keypad_key_for(0x2014A, cfg.walk_keys()), key_code("Q"));
    }
}

/// Computes the per-entry VK codes written by `KEYBIND` for an action mapping with `orig_srcs`.
///
/// For a 2-source `LT + RT` (`0x3009` + `0x300C`) combo mapping without an explicit spare combo
/// partner, assigns distinct `lt_key` and `rt_key` matching each entry's trigger source so holding
/// both mouse buttons counts as held instead of duplicating one key into both slots.
pub(crate) fn keybind_entry_keys(
    orig_srcs: &[u32],
    primary: u16,
    second: Option<u16>,
    lt_key: u16,
    rt_key: u16,
) -> alloc::vec::Vec<u16> {
    if second.is_none()
        && orig_srcs.len() == 2
        && lt_key != rt_key
        && orig_srcs.contains(&0x3009)
        && orig_srcs.contains(&0x300C)
    {
        return orig_srcs
            .iter()
            .map(|&src| if src == 0x3009 { lt_key } else { rt_key })
            .collect();
    }
    (0..orig_srcs.len())
        .map(|i| if i > 0 { second.unwrap_or(primary) } else { primary })
        .collect()
}

/// Parses a `truekeys.ini` text and returns any syntax notes plus actionable keybind conflicts.
pub fn validate_ini(text: &str) -> alloc::vec::Vec<alloc::string::String> {
    let (cfg, mut notes) = config::Config::parse(text);
    for conflict in cfg.detect_conflicts() {
        notes.push(alloc::format!("conflict: {conflict}"));
    }
    notes
}

/// Live keybind snapshot extracted from `truekeys.ini` for rendering the Settings KBM diagram.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiagramKeys {
    pub move_up: u8,
    pub move_left: u8,
    pub move_down: u8,
    pub move_right: u8,
    pub sprint: u8,
    pub jump: u8,
    pub crouch: u8,
    pub vehicle: u8,
    pub reload: u8,
    pub shoot: u8,
    pub aim: u8,
    pub cover: u8,
    pub wheel: u8,
    pub look_behind: alloc::vec::Vec<u8>,
    pub interact: u8,
    pub menu: u8,
    pub up: u8,
    pub down: u8,
    pub left: u8,
    pub map: u8,
    pub camera: u8,
    pub holster: u8,
    pub weapon_mode: u8,
    pub reveal_hud: u8,
    pub walk_toggle: u8,
    pub quick_throw: u8,
    pub photo_mode: u8,
    pub quick_weapon_slots: bool,
    pub extra_mouse_buttons: alloc::vec::Vec<u8>,
}

/// Extracts the live PC key assignments from `truekeys.ini` text so `platform.ttpf` highlights
/// and callout pills stay synchronized with player rebinds.
pub fn diagram_keys(text: &str) -> DiagramKeys {
    use crate::config::{Config, WeaponOp, What};
    let (cfg, _) = Config::parse(text);

    let to_u8 = |vk: u16| -> Option<u8> { (vk != 0 && vk <= 0xFF).then_some(vk as u8) };
    let is_spare = |vk: u16| (0x7C..=0x87).contains(&vk);

    let find_alias = |target_vk: u16, sections: &[&str]| -> Option<u8> {
        for &sec_name in sections {
            let Some(sec) = cfg.sections.iter().find(|s| s.name == sec_name) else {
                continue;
            };
            for (vk, targets) in &sec.binds {
                if !is_spare(*vk)
                    && targets.iter().any(|t| matches!(t.what, What::Key(k) if k == target_vk))
                {
                    if let Some(b) = to_u8(*vk) {
                        return Some(b);
                    }
                }
            }
        }
        None
    };

    let native_key = |actions: &[&str]| -> u8 {
        for &action in actions {
            if let Some((_, vk)) = cfg.keybind.iter().find(|(a, _)| a.eq_ignore_ascii_case(action)) {
                if is_spare(*vk) {
                    if let Some(alias) = find_alias(*vk, &["foot", "common", "aim"]) {
                        return alias;
                    }
                }
                if let Some(b) = to_u8(*vk) {
                    return b;
                }
            }
        }
        0
    };

    let foot_action_key = |action: &str, want_neg: Option<bool>| -> u8 {
        for sec_name in ["foot", "common"] {
            let Some(sec) = cfg.sections.iter().find(|s| s.name == sec_name) else {
                continue;
            };
            for (vk, targets) in &sec.binds {
                if is_spare(*vk) {
                    continue;
                }
                let matched = targets.iter().any(|t| match &t.what {
                    What::Action(name, _, val) if name.eq_ignore_ascii_case(action) => match want_neg {
                        Some(true) => *val < 0.0,
                        Some(false) => *val > 0.0,
                        None => true,
                    },
                    _ => false,
                });
                if matched {
                    if let Some(b) = to_u8(*vk) {
                        return b;
                    }
                }
            }
        }
        0
    };

    let move_up = foot_action_key("MOVE_UP_ONLY", None);
    let move_up = if move_up != 0 { move_up } else { foot_action_key("MOVE_UD", Some(true)) };
    let move_down = foot_action_key("MOVE_DOWN_ONLY", None);
    let move_down = if move_down != 0 { move_down } else { foot_action_key("MOVE_UD", Some(false)) };
    let move_left = foot_action_key("MOVE_LEFT_ONLY", None);
    let move_left = if move_left != 0 { move_left } else { foot_action_key("MOVE_LR", Some(true)) };
    let move_right = foot_action_key("MOVE_RIGHT_ONLY", None);
    let move_right = if move_right != 0 { move_right } else { foot_action_key("MOVE_LR", Some(false)) };

    let wheel = native_key(&["OPEN_WHEEL_MENU"]);
    let holster_tap = if wheel != 0 {
        find_alias(u16::from(wheel), &["foot"]).unwrap_or(0)
    } else {
        0
    };
    let holster = if holster_tap != 0 {
        holster_tap
    } else {
        native_key(&["TOGGLE_HOLSTER"])
    };

    let look_primary = native_key(&["LOOK_BEHIND"]);
    let mut look_behind = alloc::vec::Vec::new();
    if look_primary != 0 {
        look_behind.push(look_primary);
        if let Some(alias) = find_alias(u16::from(look_primary), &["foot", "common"]) {
            if !look_behind.contains(&alias) {
                look_behind.push(alias);
            }
        }
    }

    let aim_native = native_key(&["AIM"]);
    let aim = if aim_native != 0 {
        aim_native
    } else {
        cfg.aim_key.and_then(to_u8).unwrap_or(0)
    };

    let quick_weapon_slots = cfg
        .sections
        .iter()
        .find(|s| s.name == "foot")
        .is_some_and(|foot| {
            let mut count = 0u32;
            for (_, targets) in &foot.binds {
                if targets.iter().any(|t| matches!(t.what, What::Weapon(WeaponOp::Slot(1..=8)))) {
                    count += 1;
                }
            }
            count >= 4
        });

    let mut extra_mouse_buttons = alloc::vec::Vec::new();
    for sec in &cfg.sections {
        for &(vk, ref targets) in &sec.binds {
            if matches!(vk, 0x04 | 0x05 | 0x06) && !targets.is_empty() {
                let b = vk as u8;
                if !extra_mouse_buttons.contains(&b) {
                    extra_mouse_buttons.push(b);
                }
            }
        }
    }

    DiagramKeys {
        move_up,
        move_left,
        move_down,
        move_right,
        sprint: native_key(&["SPRINT"]),
        jump: native_key(&["JUMP"]),
        crouch: native_key(&["DUCK"]),
        vehicle: native_key(&["ENTER"]),
        reload: native_key(&["RELOAD"]),
        shoot: native_key(&["ATTACK"]),
        aim,
        cover: native_key(&["COVER"]),
        wheel,
        look_behind,
        interact: native_key(&["CONTEXT", "CONTEXT_Y", "TALK"]),
        menu: native_key(&["FRONTEND_PAUSE"]),
        up: native_key(&["PHONE", "TOGGLE_WEAPON_SCOPE"]),
        down: native_key(&["DROP_WEAPON", "SELECT_RADAR_MODE"]),
        left: native_key(&["PLAYER_MENU", "ITEM_HAND_SWAP"]),
        map: native_key(&["MAP"]),
        camera: native_key(&["NEXT_CAMERA"]),
        holster,
        weapon_mode: native_key(&["TOGGLE_WEAPON_SCOPE", "SWITCH_FIRING_MODE", "DETONATE"]),
        reveal_hud: native_key(&["REVEAL_HUD", "SELECT_RADAR_MODE"]),
        walk_toggle: cfg.walk_key.and_then(to_u8).unwrap_or(0),
        quick_throw: native_key(&["QUICK_THROW", "QUICK_THROW_AIM"]),
        photo_mode: native_key(&["OPEN_PHOTO_MODE", "FRONTEND_PHOTO_MODE"]),
        quick_weapon_slots,
        extra_mouse_buttons,
    }
}

#[cfg(test)]
mod numpad_tests {
    use super::*;

    #[test]
    fn arrows_have_numpad_twins() {
        assert_eq!(numpad_twin(0x66), Some(0x27));
        assert_eq!(numpad_twin(0x68), Some(0x26));
        assert_eq!(numpad_twin(0x64), Some(0x25));
        assert_eq!(numpad_twin(0x62), Some(0x28));
        assert_eq!(numpad_twin(0x65), None); // Num5 has no twin
    }

    #[test]
    fn wheel_radial_normalizes_above_retail_060_threshold_and_guards_release_jitter() {
        let mut r = WheelRadial::default();
        // Below 0.08 deadzone (15 counts -> 0.06): stays neutral so opening Tab never jumps slots.
        assert_eq!(r.step(15, 0, 1.0), None);
        // 20+ counts total (25 counts -> 0.10 > 0.08): immediately outputs unit length 1.0 > 0.60!
        let out = r.step(10, 0, 1.0).expect("selects after 25 counts (was 150!)");
        assert!((out.0 - 1.0).abs() < 1e-4 && out.1.abs() < 1e-4);
        assert!(fast_sqrt(out.0 * out.0 + out.1 * out.1) > 0.99);
        // Far flick clamps internal puck to compact R_TRACK = 0.30 (not 1.0!).
        let _ = r.step(500, 0, 1.0);
        assert!((r.ptr().0 - WHEEL_TRACK_RADIUS).abs() < 1e-3);
        // Tiny 2-count tremor while releasing Tab is ignored (zero adjacent-slot slip).
        let locked = r.step(0, 2, 1.0).expect("stays locked");
        assert_eq!(locked, out);
        // Opposite-sector flick takes only ~95 counts (0.30 -> -0.08 = 0.38 / 0.004 = 95, vs 400 before!).
        let opp = r.step(-96, 0, 1.0).expect("instant opposite flip");
        assert!((opp.0 + 1.0).abs() < 1e-3 && opp.1.abs() < 1e-3, "{opp:?}");
        // Reset on wheel close clears puck & locked direction cleanly.
        r.reset();
        assert_eq!(r.ptr(), (0.0, 0.0));
        assert_eq!(r.step(10, 0, 1.0), None);
    }

    #[test]
    fn steer_ramp_provides_initial_bite_smooth_rise_fast_counter_steer_and_vehicle_gating() {
        let mut ramp = SteerRamp::default();
        // First tap right: immediate 0.28 initial bite + one 16 ms ramp step (~0.376).
        let s1 = ramp.step(1.0, 1000, 120);
        assert!(s1 >= STEER_INITIAL_BITE && s1 < 0.5, "initial bite {s1}");
        // After 120 ms total hold: reaches full 1.0 lock.
        let mut v = s1;
        for i in 1..=8 {
            v = ramp.step(1.0, 1000 + i * 16, 120);
        }
        assert!((v - 1.0).abs() < 1e-4, "full lock {v}");
        // Counter-steer reversal (-1.0): 2.5x faster than normal rise!
        let c1 = ramp.step(-1.0, 1144, 120);
        assert!(c1 < 0.70, "fast counter-steer drop {c1}");
        let mut cv = c1;
        for i in 1..=5 {
            cv = ramp.step(-1.0, 1144 + i * 16, 120);
        }
        assert!(cv < -0.25, "crosses zero cleanly into counter-steer {cv}");
        // Release to 0.0 recenters cleanly over ~55 ms.
        let mut rv = cv;
        for i in 1..=6 {
            rv = ramp.step(0.0, 1240 + i * 16, 120);
        }
        assert_eq!(rv, 0.0);
        // rise_ms = 0 disables ramping completely (instant +/-1.0).
        assert_eq!(ramp.step(1.0, 2000, 0), 1.0);
        assert_eq!(ramp.step(0.0, 2016, 0), 0.0);

        // apply_vehicle_steer_ramp scales vehicle LR/ONLY actions and resets when inactive.
        let mut map = alloc::collections::BTreeMap::new();
        map.insert(0x122, 1.0); // VEH_CAR_TURN_LR
        map.insert(0x124, 1.0); // VEH_CAR_TURN_RIGHT_ONLY
        apply_vehicle_steer_ramp(&mut map, &mut ramp, true, 3000, 120);
        assert!(map[&0x122] >= STEER_INITIAL_BITE && map[&0x122] < 0.5);
        assert!((map[&0x124] - map[&0x122]).abs() < 1e-5);
        assert!(!map.contains_key(&0x123));
        // Inactive (e.g. on foot / heli / plane): resets ramp without altering values.
        let mut foot = alloc::collections::BTreeMap::new();
        foot.insert(0x041, 1.0);
        apply_vehicle_steer_ramp(&mut foot, &mut ramp, false, 3016, 120);
        assert_eq!(foot[&0x041], 1.0);
    }

    #[test]
    fn walk_state_toggles_and_auto_clears_on_sprint_vehicle_or_menu() {
        let mut w = WalkState::default();
        assert!(!w.step(false, true, true, false));
        // Tap Grave (~) toggles walk ON.
        assert!(w.step(true, true, true, false));
        assert!(w.step(true, true, true, false), "holding toggle key does not re-flip");
        assert!(w.step(false, true, true, false), "stays active after release");
        // Sprinting auto-clears walk.
        assert!(!w.step(false, true, true, true));
        assert!(!w.step(false, true, true, false));
        // Re-enable, then enter vehicle/menu (allow_on_foot = false) -> auto-clears.
        assert!(w.step(true, true, true, false));
        assert!(!w.step(false, true, false, false));
        assert!(!w.step(false, true, true, false));
        // Hold mode: active only while held.
        assert!(w.step(true, false, true, false));
        assert!(!w.step(false, false, true, false));

        // apply_walk_scale scales only on-foot movement actions.
        let mut map = alloc::collections::BTreeMap::new();
        map.insert(0x042, -1.0); // MOVE_UD
        map.insert(0x043, 1.0);  // MOVE_UP_ONLY
        map.insert(0x031, 1.0);  // JUMP (untouched)
        apply_walk_scale(&mut map, 0.38);
        assert!((map[&0x042] + 0.38).abs() < 1e-5);
        assert!((map[&0x043] - 0.38).abs() < 1e-5);
        assert_eq!(map[&0x031], 1.0);
    }

    #[test]
    fn wheel_click_swallow_blocks_held_clicks_until_release_with_zero_lockout_for_fresh_shots() {
        let mut sw = [false; 2];
        // Holding LMB while weapon wheel is open latches swallow.
        update_wheel_swallow(&mut sw, true, true, false);
        assert!(wheel_button_suppressed(sw, 0x01));
        assert!(!wheel_button_suppressed(sw, 0x02));
        // Tab released while LMB still held: stays swallowed (no stray gunshot!).
        update_wheel_swallow(&mut sw, false, true, false);
        assert!(wheel_button_suppressed(sw, 0x01));
        // LMB released: clears immediately.
        update_wheel_swallow(&mut sw, false, false, false);
        assert!(!wheel_button_suppressed(sw, 0x01));
        // Fresh LMB click immediately after Tab close shoots with zero 300 ms lockout!
        update_wheel_swallow(&mut sw, false, true, false);
        assert!(!wheel_button_suppressed(sw, 0x01));
    }

    #[test]
    fn phone_camera_takeover_stays_opt_in_while_buttons_always_work() {
        assert!(!phone_takes_camera(true, 0.0));
        assert!(phone_takes_camera(true, 0.5));
        assert!(!phone_takes_camera(false, 1.0));
    }

    #[test]
    fn diagram_keys_extracts_stock_and_rebound_truekeys_bindings() {
        let stock = diagram_keys(include_str!("../../../config/truekeys.ini"));
        assert_eq!((stock.move_up, stock.move_left, stock.move_down, stock.move_right), (b'W', b'A', b'S', b'D'));
        assert_eq!(stock.sprint, 0xA0); // LShift
        assert_eq!(stock.jump, 0x20); // Space
        assert_eq!(stock.crouch, 0xA2); // LCtrl
        assert_eq!(stock.vehicle, b'F');
        assert_eq!(stock.reload, b'R');
        assert_eq!(stock.shoot, 0x01);
        assert_eq!(stock.aim, 0x02);
        assert_eq!(stock.map, b'M');
        assert_eq!(stock.camera, b'V');
        assert_eq!(stock.holster, b'X');
        assert_eq!(stock.reveal_hud, b'Z');
        assert_eq!(stock.walk_toggle, 0xC0); // Grave
        assert_eq!(stock.photo_mode, 0x75); // F6
        assert!(stock.quick_weapon_slots);
        assert!(stock.extra_mouse_buttons.contains(&0x04));

        // Custom ESDF + M->N rebind updates the snapshot cleanly.
        let edited = include_str!("../../../config/truekeys.ini")
            .replace("\nW = @LS_UP", "\nI = @LS_UP")
            .replace("\nM = MAP", "\nN = MAP");
        let custom = diagram_keys(&edited);
        assert_eq!(custom.move_up, b'I');
        assert_eq!(custom.map, b'N');
    }

    #[test]
    fn foot_trigger_pressure_only_scales_while_meter_or_drill_rings_are_active() {
        // On foot with meter closed and drill rings off: ALWAYS 100% full trigger pull!
        assert_eq!(effective_trigger_pressure(false, false, false, false, None, 0.0), [1.0; 3]);
        assert_eq!(effective_trigger_pressure(false, false, false, false, Some([0.1, 0.2]), 0.3), [1.0; 3]);
        // On foot with meter open (gym lift): applies throttle / split pressure.
        assert_eq!(effective_trigger_pressure(false, false, true, false, None, 0.4), [0.4, 0.4, 0.4]);
        // On foot with safe-drill rings active: preserves split levels even if meter_open lags 1 tick.
        assert_eq!(effective_trigger_pressure(false, false, false, true, Some([0.2, 0.7]), 0.5), [0.2, 0.7, 0.5]);
        // In a vehicle with meter closed: preserves cruise-control throttle!
        assert_eq!(effective_trigger_pressure(false, true, false, false, None, 0.35), [0.35, 0.35, 0.35]);
        // Controller active: always 100% full (pad triggers have native pressure).
        assert_eq!(effective_trigger_pressure(true, true, true, true, Some([0.1, 0.2]), 0.2), [1.0; 3]);

        // Closing the meter outside a vehicle auto-resets throttle to 1.0.
        let mut throttle = 0.0;
        assert_eq!(reset_foot_throttle_on_meter_close(&mut throttle, true, false, false, false), Some(0.0));
        assert_eq!(throttle, 1.0);
        // Closing at 100% returns None (no noisy reset log).
        assert_eq!(reset_foot_throttle_on_meter_close(&mut throttle, true, false, false, false), None);
        assert_eq!(throttle, 1.0);
        // Closing in a vehicle preserves car cruise-throttle.
        throttle = 0.45;
        assert_eq!(reset_foot_throttle_on_meter_close(&mut throttle, true, false, true, false), None);
        assert_eq!(throttle, 0.45);
        // Closing while safe-drill rings are still active does not clobber drill state.
        assert_eq!(reset_foot_throttle_on_meter_close(&mut throttle, true, false, false, true), None);
        assert_eq!(throttle, 0.45);
    }

    #[test]
    fn hidden_context_mapping_classification_covers_all_14_pad_buttons_and_lt_rt_combos() {
        let keys = HiddenKeys {
            wheel: Some(0x09), // Tab
            focus: Some(0x14), // CapsLock
            left_dpad: 0x7E,   // F15
            rt: 0x01,          // Mouse1
            lt: 0x02,          // Mouse2
            rb: b'Q' as u16,
            a: 0x20,           // Space
            b: 0xA2,           // LCtrl
            x: b'R' as u16,
            y: b'F' as u16,
        };
        assert_eq!(classify_hidden_mapping(&[0x300C], None, None, keys), Some(HiddenBind::Single("CTXMAP", 0x01)));
        assert_eq!(classify_hidden_mapping(&[0x3009], None, None, keys), Some(HiddenBind::Single("CTXMAP", 0x02)));
        assert_eq!(classify_hidden_mapping(&[0x300B], None, None, keys), Some(HiddenBind::Single("CTXMAP", b'Q' as u16)));
        assert_eq!(classify_hidden_mapping(&[0x3006], None, None, keys), Some(HiddenBind::Single("CTXMAP", 0x20)));
        assert_eq!(classify_hidden_mapping(&[0x3005], None, None, keys), Some(HiddenBind::Single("CTXMAP", 0xA2)));
        assert_eq!(classify_hidden_mapping(&[0x3007], None, None, keys), Some(HiddenBind::Single("CTXMAP", b'R' as u16)));
        assert_eq!(classify_hidden_mapping(&[0x3004], None, None, keys), Some(HiddenBind::Single("CTXMAP", b'F' as u16)));
        assert_eq!(classify_hidden_mapping(&[0x3008], None, None, keys), Some(HiddenBind::Single("WHEELMAP", 0x09)));
        assert_eq!(classify_hidden_mapping(&[0x300A, 0x300D], None, None, keys), Some(HiddenBind::Single("FOCUSMAP", 0x14)));
        assert_eq!(classify_hidden_mapping(&[0x3009, 0x300C], None, None, keys), Some(HiddenBind::LtRtCombo("CTXCOMBO", 0x02, 0x01)));
        assert_eq!(classify_hidden_mapping(&[0x300C, 0x3009], None, None, keys), Some(HiddenBind::LtRtCombo("CTXCOMBO", 0x02, 0x01)));
        // Existing by_binding / keypad overrides win over generic by-source fallback.
        assert_eq!(classify_hidden_mapping(&[0x3000], Some(0x7A), None, keys), Some(HiddenBind::Single("DPADMAP", 0x7A)));
        assert_eq!(classify_hidden_mapping(&[0x3003], None, Some(b'A' as u16), keys), Some(HiddenBind::Single("KEYPADMAP", b'A' as u16)));
        // Unrelated solo L3 / unknown mixed combos stay untouched (None).
        assert_eq!(classify_hidden_mapping(&[0x300A], None, None, keys), None);
        assert_eq!(classify_hidden_mapping(&[0x3006, 0x3007], None, None, keys), None);
    }

    #[test]
    fn keybind_entry_keys_handles_up_to_8_entries_and_distinct_lt_rt_combos() {
        assert_eq!(KEYBIND_MAX_ENTRIES, 8);
        // 2-source LT+RT combo gets distinct Mouse2/Mouse1 matching each entry's source.
        assert_eq!(keybind_entry_keys(&[0x3009, 0x300C], 0x01, None, 0x02, 0x01), alloc::vec![0x02, 0x01]);
        assert_eq!(keybind_entry_keys(&[0x300C, 0x3009], 0x01, None, 0x02, 0x01), alloc::vec![0x01, 0x02]);
        // Explicit spare combo partner (e.g. L3+R3 focus) stays respected.
        assert_eq!(keybind_entry_keys(&[0x300A, 0x300D], 0x14, Some(0x7D), 0x02, 0x01), alloc::vec![0x14, 0x7D]);
        // 6-entry mapping (previously skipped by count > 4) populates all 6 slots cleanly.
        assert_eq!(keybind_entry_keys(&[0x300C; 6], 0x01, None, 0x02, 0x01), alloc::vec![0x01; 6]);
    }

    #[test]
    fn unarmed_melee_f23_suppressed_on_dual_mouse_chord_or_polled_context_triggers() {
        assert_eq!(CONTEXT_TRIGGER_IDS, [0x097, 0x098, 0x2C3, 0x2C4]);
        // Normal unarmed left click punches freely.
        assert!(!suppress_unarmed_melee(true, false, false));
        assert!(!suppress_unarmed_melee(false, true, false));
        // Holding both Mouse1 + Mouse2 (Fix Steps PULL / gym lift) suppresses F23 melee injection.
        assert!(suppress_unarmed_melee(true, true, false));
        // Actively polled CONTEXT_LT/RT or SCRIPT_LT/RT suppresses F23 even on single click.
        assert!(suppress_unarmed_melee(true, false, true));
        assert!(suppress_unarmed_melee(false, false, true));
    }

    #[test]
    fn changing_page_preserves_only_the_new_wheel_sample() {
        for (fresh, expected) in [(0, 0), (-1, -1), (1, 1), (-5, -2), (3, 2)] {
            let other = config::key_code("I").unwrap();
            let mut held = alloc::vec![config::WHEEL_UP, other, config::WHEEL_DOWN];
            let (mut queue, mut until, mut next) = (1, [1120, 1080], 1250);
            discard_old_wheel(fresh, &mut held, &mut queue, &mut until, &mut next);
            assert_eq!(held, [other]);
            assert_eq!((queue, until, next), (expected, [0, 0], 0));
        }
    }

    #[test]
    fn double_tap_sprint_latches_only_on_quick_tap_and_clears_on_release_or_context_loss() {
        let mut s = DoubleTapSprint::default();
        // Quick tap W (100 ms), release, press again 120 ms later -> sprints while held.
        assert!(!s.step(true, 1000, true, false));
        assert!(!s.step(false, 1100, true, false));
        assert!(s.step(true, 1220, true, false));
        assert!(s.step(true, 2000, true, false));
        // Release W clears latch.
        assert!(!s.step(false, 2050, true, false));
        // Long hold (1000 ms) followed by quick re-press does NOT accidentally trigger sprint!
        assert!(!s.step(true, 3000, true, false));
        assert!(!s.step(false, 4000, true, false));
        assert!(!s.step(true, 4100, true, false));
        // Quick double tap clears immediately on leaving foot (vehicle/menu) or manual sprint.
        assert!(!s.step(false, 4200, true, false));
        assert!(s.step(true, 4300, true, false));
        assert!(!s.step(true, 4350, false, false));
        assert!(!s.step(true, 4400, true, false));
        s.reset();
        assert!(!s.step(true, 4500, true, false));
    }

    #[test]
    fn mouse_flight_stick_drives_pitch_roll_and_pitch_yaw_and_springs_to_level() {
        let mut stick = MouseFlightStick::default();
        // Mouse up (dy < 0) + right (dx > 0) -> positive pitch up & positive roll right.
        let (x, y) = stick.step(120, -100, 1.0, false, 16);
        assert!(x > 0.25 && y > 0.20, "{x},{y}");
        let mut map = alloc::collections::BTreeMap::new();
        apply_mouse_flight(&mut map, config::MouseFlight::PitchRoll, (x, y), true);
        assert_eq!(map[&0x0E3], y); // VEH_PLANE_PITCH_UD
        assert_eq!(map[&0x0E4], y); // VEH_PLANE_PITCH_UP_ONLY
        assert_eq!(map[&0x0DD], x); // VEH_PLANE_ROLL_LR
        assert_eq!(map[&0x0DF], x); // VEH_PLANE_ROLL_RIGHT_ONLY
        assert!(!map.contains_key(&0x0B9));

        // PitchYaw routes horizontal mouse to rudder yaw instead of roll.
        let mut yaw_map = alloc::collections::BTreeMap::new();
        apply_mouse_flight(&mut yaw_map, config::MouseFlight::PitchYaw, (-0.5, -0.4), false);
        assert_eq!(yaw_map[&0x0E0], -0.4); // VEH_FLY_PITCH_UD
        assert_eq!(yaw_map[&0x0E2], 0.4);  // VEH_FLY_PITCH_DOWN_ONLY
        assert_eq!(yaw_map[&0x0B6], 0.5);  // VEH_FLY_YAW_LEFT
        assert!(!yaw_map.contains_key(&0x0DA));

        // Off mode leaves map untouched.
        let mut off_map = alloc::collections::BTreeMap::new();
        apply_mouse_flight(&mut off_map, config::MouseFlight::Off, (0.8, 0.8), true);
        assert!(off_map.is_empty());

        // Still mouse decays back to neutral (0, 0), and reset zeroes immediately.
        for _ in 0..80 {
            stick.step(0, 0, 1.0, false, 16);
        }
        assert_eq!(stick.step(0, 0, 1.0, false, 16), (0.0, 0.0));
        let _ = stick.step(120, -100, 1.0, false, 16);
        stick.reset();
        assert_eq!(stick.step(0, 0, 1.0, false, 16), (0.0, 0.0));
    }
}

#[cfg(not(test))]
pub use game::*;

/// Whom to tell what turns the camera.
#[cfg(not(test))]
pub use host::darner as darner_camera;

/// What Darner's own function for the pads calls in the place of the game's writers.
#[cfg(not(test))]
pub mod darner_pad {
    use crate::hooks;

    /// TrueKeys has begun, and takes what the pads read.
    pub fn takes() -> bool {
        hooks::ready()
    }

    /// A panel of the program was opened or closed: the window lets the pointer go, or takes it again. (Pinned, it brings the window no message
    /// that would have it look.)
    pub fn panel_changed(window: host::os::Hwnd) {
        let _ = host::os::post_message_w(window, crate::confine::WM_APP_SYNC_CURSOR, 0, 0);
    }

    /// The map is open and drawn.
    pub fn map_open() -> bool {
        crate::worldmap::open(host::sys::now_ms(), 300)
    }

    /// A finger on a pad's touchpad moves the map by a share of the screen (+x right, +y down).
    pub fn map_drag(x: f32, y: f32) {
        crate::worldmap::touch_drag(x, y);
    }

    /// Two fingers zoom it about its middle, by a wheel's notches (+ in).
    pub fn map_zoom(notches: f32) {
        crate::worldmap::reset_cursor();
        crate::worldmap::zoom(notches);
    }

    /// The program presses a button for the player, and writes it itself: from the next step on the controller is the device in use, until a
    /// key or the mouse is. (While the keys are, no action is on a controller's button, and the press would do nothing.)
    pub fn pressed_for_the_player() {
        hooks::host_presses();
    }

    /// The buttons (by the game's numbers), then both triggers.
    ///
    /// # Safety
    /// `pad` is one of the game's pad objects, on its thread for them, and [`takes`] said yes.
    pub unsafe fn button(pad: *mut u8, number: u32, pressed: u32) {
        hooks::write_button(pad, number, pressed);
    }

    /// # Safety
    /// As [`button`].
    pub unsafe fn trigger(pad: *mut u8, number: u32, pull: f32, rest: f32, end: f32) {
        if number == 0 {
            hooks::write_left_trigger(pad, number, pull, rest, end);
        } else {
            hooks::write_right_trigger(pad, number, pull, rest, end);
        }
    }

    /// # Safety
    /// As [`button`].
    pub unsafe fn sticks(pad: *mut u8, left: [f32; 2], right: [f32; 2]) {
        hooks::write_left_stick(pad, left[0], left[1]);
        hooks::write_right_stick(pad, right[0], right[1]);
    }
}

#[cfg(not(test))]
mod game {
    use alloc::collections::BTreeMap;
    use alloc::string::String;
    use alloc::vec::Vec;
    use core::fmt::Write as _;
    use core::sync::atomic::{AtomicIsize, AtomicU64, Ordering};

    /// A Settings left / right step: the native key held this long, then this long up before the next.
    const LR_HOLD_MS: u64 = 45;
    const LR_GAP_MS: u64 = 30;

    use host::sys::{self, File, WidePath};

    use crate::camera;
    use crate::config::{self, CameraMode, Config, Pad, Target, What};
    use crate::hooks;


    const ACTION_HASH_TABLE: usize = 0x0619_1240;
    const PAD_ONE: usize = 0x0AB7_78D0;
    const LOCAL_PLAYER: usize = 0x0AB5_6E38;
    const VEHICLE_OF_PED: usize = 0x04DD_7510;
    const DRIVER_OF_VEHICLE: usize = 0x04EB_3750;
    const GAMEPLAY_PAD_OF_PED: usize = 0x0507_18B0;
    const KEY_DOWN: u8 = 0x80;
    const INI: &str = "truekeys.ini";
    static DEFAULT_INI: &str = include_str!("../../../config/truekeys.ini");

    /// The run log, `truekeys-run<N>.log`. Written only with `log = on` in truekeys.ini: until the
    /// file has been read, lines wait in memory; `log = off` (the default) drops them and writes
    /// nothing. With it on, each run makes a new file and only the newest [`RUN_LOGS_KEPT`] stay.
    struct Log {
        file: Option<File>,
        buf: String,
        t0: u64,
        mode: LogMode,
    }

    #[derive(Clone, Copy, PartialEq)]
    enum LogMode {
        /// truekeys.ini not read yet: lines are kept (up to [`LOG_WAIT_MAX`] bytes).
        Waiting,
        On,
        Off,
    }

    use crate::runfiles::{next_run_log, status_text, LOG_WAIT_MAX};

    impl Log {
        fn open() -> Log {
            Log { file: None, buf: String::new(), t0: sys::now_ms(), mode: LogMode::Waiting }
        }
        /// `log = on` / `off` from truekeys.ini (read again on every change, so it can be switched
        /// while the game runs).
        fn set_enabled(&mut self, on: bool) {
            match (on, self.mode) {
                (true, LogMode::On) | (false, LogMode::Off) => {}
                (true, _) => {
                    let dir = sys::exe_dir();
                    let (run, old) = next_run_log(&sys::file_names(&dir, "truekeys-run*.log"));
                    for n in old {
                        sys::delete_file(&WidePath::join(&[&dir], &alloc::format!("truekeys-run{n}.log")));
                    }
                    self.file = File::create(&WidePath::join(&[&dir], &alloc::format!("truekeys-run{run}.log")));
                    self.mode = LogMode::On;
                }
                (false, _) => {
                    self.file = None;
                    self.buf.clear();
                    self.mode = LogMode::Off;
                }
            }
        }
        fn line(&mut self, s: &str) {
            if self.mode == LogMode::Off || (self.mode == LogMode::Waiting && self.buf.len() > LOG_WAIT_MAX) {
                return;
            }
            if self.mode == LogMode::Waiting || s.starts_with("CONFIG") {
                host::darner::says(s);
            }
            let t = sys::now_ms().saturating_sub(self.t0);
            let _ = write!(self.buf, "{:>8}.{:03} {}\n", t / 1000, t % 1000, s);
        }
        fn flush(&mut self) {
            if self.buf.is_empty() || self.mode == LogMode::Waiting {
                return;
            }
            // No FlushFileBuffers: the system keeps written data even if the game crashes, and
            // forcing it to disk every frame is what made logging cost frame time.
            if let Some(f) = self.file.as_mut() {
                f.write(self.buf.as_bytes());
            }
            self.buf.clear();
        }
    }

    /// One key press being watched: when, and the read counters of its actions at the press.
    struct Press {
        at: u64,
        state: &'static str,
        actions: Vec<(usize, f32, [u32; 4])>,
        unbound: Vec<String>,
        pads: usize,
    }

    /// A key press that sends pad input, watched to learn which game actions it made the game read.
    struct Learn {
        code: u16,
        label: String,
        pads: String,
        start: Vec<u32>,
        before: Vec<usize>,
        released: Option<u64>,
    }

    /// Action names from data/actions.tsv (id, hash, INPUT_name), for LEARN lines.
    const ACTION_NAMES: &str = include_str!("../../../data/actions.tsv");

    fn table_name(id: usize) -> String {
        for line in ACTION_NAMES.lines() {
            let mut f = line.split('\t');
            let Some(i) = f.next().and_then(|x| usize::from_str_radix(x.trim_start_matches("0x"), 16).ok()) else { continue };
            if i == id {
                let n = f.nth(1).unwrap_or("").trim();
                return if n.is_empty() { alloc::format!("#{id:03x}") } else { n.trim_start_matches("INPUT_").into() };
            }
        }
        alloc::format!("#{id:03x}")
    }

    /// A plausible user-space pointer (not null, not -1, 8-byte aligned).
    fn ptr_ok(p: usize) -> bool {
        p > 0x10000 && p < 0x7FFF_FFFF_0000 && p & 7 == 0
    }

    /// The action's current mapping objects (action+0x00: {cap, count, ptr to mapping pointers}).
    unsafe fn mappings(base: usize, id: usize) -> Vec<usize> {
        mappings_in(base, hooks::PAD_ONE, id)
    }

    fn action_active(base: usize, id: usize) -> bool {
        // SAFETY: the title is mapped and mappings() validates the current list.
        unsafe { mappings(base, id) }.into_iter().any(|mapping| crate::peek::r8(mapping + 0x41) == 1)
    }

    /// GAME_MENU_ACCEPT. The ATM accepts on its [native] key (Space in the stock file), as every
    /// other screen does: nothing moves it there.
    const GAME_MENU_ACCEPT: usize = 0x1A9;
    /// GAME_MENU_DECREASE_AMOUNT (Left) / GAME_MENU_INCREASE_AMOUNT (Right) -> the walk left /
    /// right keys (A / D in the stock layout).
    fn atm_amount_targets(keys: [u16; 2]) -> [(usize, u16, u16); 2] {
        [(0x1C9, 0x25, keys[0]), (0x1C8, 0x27, keys[1])]
    }

    fn picker_is_active(base: usize) -> bool {
        action_active(base, 0x1A9) && !action_active(base, 0x29E) && crate::menu::item_picker_open(base)
    }

    /// [`mappings`] of the action in the control object at `pad_rva`.
    unsafe fn mappings_in(base: usize, pad_rva: usize, id: usize) -> Vec<usize> {
        let Some(st) = hooks::action_state_in(base, pad_rva, id) else { return Vec::new() };
        let action = st - 0xD0;
        let count = ((action + 4) as *const u32).read_unaligned() as usize;
        let array = ((action + 8) as *const usize).read_unaligned();
        if count == 0 || count > 8 || !ptr_ok(array) {
            return Vec::new();
        }
        (0..count).map(|i| ((array + 8 * i) as *const usize).read_unaligned()).filter(|&m| ptr_ok(m)).collect()
    }

    /// Whether the player's mapper has the device attached. The mapper holds 8 device slots
    /// (0x30 bytes each, from mapper+0x2530), the device id byte at +0x28 (0xFF: empty); read
    /// from the game's attach / detach (0x1441C9310 / 0x1441C9760).
    unsafe fn mapper_has_device(mapper: usize, dev: u8) -> bool {
        (0..8).any(|i| ((mapper + 0x2558 + 0x30 * i) as *const u8).read_volatile() == dev)
    }

    /// Points the action's mappings back at the game's lists (only mappings still holding one of
    /// the mod's lists). Returns whether anything changed.
    unsafe fn restore_lists(base: usize, id: usize, lists: &[(usize, usize)]) -> bool {
        let mut changed = false;
        for m in mappings(base, id) {
            let cur = ((m + 0x10) as *const usize).read_unaligned();
            if let Some(&(_, orig)) = lists.iter().find(|&&(mine, _)| mine == cur) {
                ((m + 0x10) as *mut usize).write_unaligned(orig);
                changed = true;
            }
        }
        changed
    }

    /// One of the mod's own source lists (`at`: its header, the 12-byte entries from `at + 0x10`)
    /// in both forms: the keys it was made with, and the controller sources of the list it stands
    /// in for. With `host_pad = auto` the entries are rewritten in place when the device in use
    /// changes. Each mapping keeps the same list of the same length, and nothing of the game's is
    /// written but the routing mark: no mapping is pointed at another list for this, and no hook
    /// is taken out (handing the bindings back mid-game crashed the game before, see 42037d9).
    struct OwnList {
        at: usize,
        keys: Vec<[u32; 3]>,
        pads: Vec<[u32; 3]>,
    }

    impl OwnList {
        /// Writes one form into the list. SAFETY: `at` is a list the mod allocated (never freed),
        /// with room for exactly `keys.len()` entries.
        unsafe fn write(&self, pad: bool) {
            let form = if pad { &self.pads } else { &self.keys };
            for (i, e) in form.iter().take(self.keys.len()).enumerate() {
                ((self.at + 0x10 + 12 * i) as *mut [u32; 3]).write_unaligned(*e);
            }
        }
    }

    /// Takes a list the mod just filled with keys (`count` entries, for a mapping whose list was
    /// `cur` with entries at `entries`) into `own`, and leaves it in the form in use (`pad`: its
    /// controller sources). When `cur` is itself one of the mod's lists (a hidden mapping's, bound
    /// again as its action's), the controller sources are the ones that list remembers.
    /// SAFETY: `list` is the mod's new list, `entries` holds `count` readable entries.
    unsafe fn adopt(own: &mut Vec<OwnList>, pad: bool, list: usize, cur: usize, entries: usize, count: usize) {
        let read = |from: usize| (0..count).map(|i| ((from + 12 * i) as *const [u32; 3]).read_unaligned()).collect::<Vec<_>>();
        let keys = read(list + 0x10);
        let pads = match own.iter().find(|l| l.at == cur && l.pads.len() == count) {
            Some(l) => l.pads.clone(),
            None => read(entries),
        };
        let l = OwnList { at: list, keys, pads };
        if pad {
            l.write(true);
        }
        own.push(l);
    }

    /// A key or mouse-button event put into the game's own input queue (0x041C94D0): source =
    /// the key code (keyboard category), on the keyboard device's id.
    unsafe fn push_key(base: usize, dev: u8, code: u16, down: bool) {
        #[repr(C)]
        struct RawEvent {
            packed: u32,
            flags: u32,
            zero: u32,
            value: f32,
        }
        let ev = RawEvent { packed: (u32::from(code) << 8) | u32::from(dev), flags: if down { 7 } else { 11 }, zero: 0, value: if down { 1.0 } else { 0.0 } };
        let push: unsafe extern "system" fn(usize, *const RawEvent) = core::mem::transmute(base + 0x041C_94D0);
        push(base + 0x0AB7_7B90, &ev);
    }

    /// One line: an action's row 0 (12 dwords), its history ring (newest first) and the clocks.
    unsafe fn ring_dump(base: usize, id: usize) -> Option<String> {
        let st = hooks::action_state(base, id)? as *const u8;
        let count = st.add(4).cast::<u32>().read_unaligned();
        let rows = st.add(8).cast::<*const u32>().read_unaligned();
        if count == 0 || rows.is_null() {
            return None;
        }
        let mut l = alloc::format!("RING {} state+0x48:", table_name(id));
        for i in 0..4 {
            let _ = write!(l, " {:08x}", st.add(0x48 + 4 * i).cast::<u32>().read_unaligned());
        }
        let _ = write!(
            l,
            " | clk c74={} b3f50={} frame={} | row:",
            ((base + 0x09AB_1C74) as *const u32).read_unaligned(),
            ((base + 0x0A9B_3F50) as *const u32).read_unaligned(),
            ((base + 0x0A95_835C) as *const u32).read_unaligned()
        );
        for i in 0..12 {
            let _ = write!(l, " {:08x}", rows.add(i).read_unaligned());
        }
        let row = rows.cast::<u8>();
        let cap = row.add(0x18).cast::<u32>().read_unaligned();
        let n = row.add(0x1C).cast::<u32>().read_unaligned();
        let ring = row.add(0x20).cast::<*const u32>().read_unaligned();
        let head = row.add(0x28).cast::<u32>().read_unaligned();
        let _ = write!(l, " | ring cap={cap} n={n} head={head}:");
        if !ring.is_null() && cap > 0 && cap < 4096 {
            for i in 0..n.min(8) {
                let idx = if head >= i { head - i } else { head + cap - i } % cap;
                let e = ring.add(3 * idx as usize);
                let _ = write!(
                    l,
                    " [{:08x} {} {}]",
                    e.read_unaligned(),
                    f32::from_bits(e.add(1).read_unaligned()),
                    e.add(2).read_unaligned()
                );
            }
        }
        Some(l)
    }

    struct Controls {
        /// The host's mouse keys were filtered from the keyboard device (once, at the first attach).
        kb_filtered: bool,
        /// "Keyboard device not registered" was logged.
        kb_unregistered_logged: bool,
        /// The game's whole binding table was written to truekeys-bindings-dump.tsv (once per load).
        binds_dumped: bool,
        /// Native keys: action id -> (key, [(the mod's list, the game's list it replaced)]).
        keybound: BTreeMap<usize, (u16, Vec<(usize, usize)>)>,
        /// The second key of a two-button action (a spare key, F13-F24) the bound lists use.
        keycombo: BTreeMap<usize, u16>,
        /// Axis actions on two keys ([native] `ACTION-` / `ACTION+`): the halves (key, negative)
        /// and (mod list, game list) per mapping.
        axisbound: BTreeMap<usize, (Vec<(u16, bool)>, Vec<(usize, usize)>)>,
        /// Mappings outside the action table that held only LB, rebound to OPEN_WHEEL_MENU's key
        /// (the weapon wheel's input context): (mapping, the mod's list, the game's list).
        lbmaps: Vec<(usize, usize, usize)>,
        /// Every source list the mod made (the three kinds above), in both forms.
        own_lists: Vec<OwnList>,
        /// The form those lists are in: their controller sources (the controller is in use).
        lists_pad: bool,
        /// `host_pad = auto`: the device in use.
        device: crate::device::Device,
        /// Why `host_pad = auto` can't work here was logged.
        auto_warned: bool,
        /// Frames left to tell the game its input listeners are stale in ([`LISTENERS_STALE`]).
        relisten: u8,
        /// Hidden mappings already looked at: (mapping, its source list then).
        lookup_seen: Vec<(usize, usize)>,
        mg_was: bool,
        meditation: bool,
        mg_ptr: (f32, f32),
        /// The keyboard device's id (0xFF: not attached).
        kb_dev: u8,
        /// Keys the mod holds down in the game's input queue (key: targets, native mouse buttons).
        virt_down: Vec<u16>,
        door: crate::door::Door,
        /// Held keys that don't open [talk] until they are let go: a mouse button it binds was already
        /// held for the game when they went down.
        talk_shut: Vec<u16>,
        picker_open: bool,
        picker_scan_at: u64,
        key_taps: Vec<(u16, u64, u64)>,
        /// Settings `<` / `>` and slider steps still to press (menu.rs), and when the next may go.
        shop_hints: (bool, bool),
        shop_scan_at: u64,
        /// In a car shop with the engine rev prompt up: the key that revs (the [menu] alias of
        /// GAME_MENU_EXTRA_OPTION, Tab in the stock file), so W stays free to move the selection.
        shop_throttle_key: Option<u16>,
        lr_queue: i32,
        lr_next: u64,
        /// Keys whose `toggle:` targets are on (the key, those targets), until pressed again or
        /// the state changes.
        toggled: Vec<(u16, Vec<Target>)>,
        /// Keys whose `short:` / `hold:` targets are split by press length (tap_hold.rs).
        tap_hold: crate::tap_hold::TapHold,
        /// The world map (worldmap.rs): open last tick, when the last pan step was, the left
        /// button held on it, how far the mouse moved since (counts), whether that is a drag,
        /// DPI-safe cursor anchor, RMB mid-drag cancel state, and flick inertia.
        map_open: bool,
        pause_tab: bool,
        map_pan_run: Option<(i32, i32, u64)>,
        map_step_ms: u64,
        map_button: bool,
        map_moved: i32,
        map_dragging: bool,
        map_anchor: Option<(f32, f32)>,
        map_last_pos: Option<(f32, f32)>,
        map_cancelled: bool,
        map_rmb_swallow: bool,
        map_cursor_moved: bool,
        map_momentum: crate::worldmap::MapMomentum,
        steer_ramp: crate::SteerRamp,
        walk_state: crate::WalkState,
        walk_on: bool,
        double_tap_sprint: crate::DoubleTapSprint,
        flight_stick: crate::MouseFlightStick,
        flight_ms: u64,
        gym_on: bool,
        gym: crate::gym::Gym,
        med_mouse: crate::meditation::Stick,
        med_keys: crate::meditation::Stick,
        pool_shot_ctrl: crate::pool::Shot,
        golf_on: bool,
        golf_putt: crate::pool::Putt,
        /// Previous focus and Darner panel state for flushing buffered input on transitions.
        was_focused: bool,
        was_held_out: bool,
        /// Smooth 100 ms cubic Hermite ADS sensitivity transition.
        ads_blend: crate::camera::AdsBlend,
        /// Release-gated LMB/RMB click swallow while closing the weapon wheel.
        wheel_swallow: [bool; 2],
        /// The trigger pressure meter (`*level` values, config::LEVEL, and `pressure_actions`): 1 to
        /// begin with; set with the pressure key + the mouse's up / down, kept where it is set.
        throttle: f32,
        /// Rollback & stale-delta guard for the trigger pressure meter (`meter.rs`).
        throttle_session: crate::meter::ThrottleSession,
        /// Whether the player was seated in a vehicle on the previous frame (resets throttle on transitions).
        was_in_vehicle: bool,
        /// The meter is open (on screen, has the mouse): the pressure key held, or tapped.
        pressure_held: bool,
        /// There is a player character (none while the game loads).
        world: bool,
        /// The trigger pressure note on loading into the world (toast.rs).
        pressure_note: crate::toast::Notice,
        /// VODKA's keyboard mode was switched off this start: the note asking for a restart.
        vodka_note: Option<crate::toast::Notice>,
        /// Until when the help box shows a note of ours (another waits: one box).
        note_until: u64,
        /// The pressure key's tap / hold state (meter.rs).
        pressure_toggle: crate::meter::Toggle,
        /// Held trigger buttons are being let go for the game (meter at zero, or a rep's turn).
        pressure_let_go: bool,
        /// The bottom-of-a-rep re-press (meter.rs).
        repress: crate::meter::Repress,
        /// The triggers at a level each (meter.rs), for the safe drill.
        split: crate::meter::Split,
        split_ms: u64,
        /// The safe drill's ring gauges are on screen (meter.rs), and the meter was opened for them.
        rings: crate::meter::Rings,
        rings_opened: bool,
        /// Since when the reads the drill is told by are kept (0: they aren't).
        drill_watch_ms: u64,
        /// The camera cable at the safe is being guided (cable.rs): the mouse as its stick, the
        /// last step's time, and since when its reads are kept (0: they aren't).
        cable: bool,
        cable_stick: crate::cable::Stick,
        cable_ms: u64,
        cable_watch_ms: u64,
        /// When the pressure actions' states were last looked up.
        pressure_states_ms: u64,
        /// The meter on the game's own UI (ui.rs).
        meter_ui: crate::ui::Meter,
        /// `log_reads`: the actions read lately (by id), when they were last compared.
        reads_seen: Vec<bool>,
        reads_check_at: u64,
        native_warned: alloc::collections::BTreeSet<usize>,
        copied: BTreeMap<usize, (usize, [u32; 4])>,
        /// Rebound actions: id -> (address of the binding source, original value).
        rebound: BTreeMap<usize, (usize, u32)>,
        scanned: Option<String>,
        trace_last: BTreeMap<usize, [u32; 11]>,
        stamp_seen: BTreeMap<usize, u32>,
        stamp_delta: Option<u32>,
        /// (action state, id) for every bound action, sorted by state.
        learn_map: Vec<(usize, usize)>,
        /// SNAP lines due: (key, at ms).
        snaps: Vec<(u16, u64)>,
        /// Write-side test per action: (value written last tick, ticks kept, ticks overwritten).
        written: BTreeMap<usize, (f32, u32, u32)>,
        /// Value changes per driven action (value, input-clock ms), oldest first.
        hist: BTreeMap<usize, Vec<(f32, u32)>>,
        learns: Vec<Learn>,
        learn_map_state: &'static str,
        log: Log,
        hashes: Vec<u32>,
        cfg: Config,
        cfg_stamp: Option<(u64, u64)>,
        /// truekeys-status.txt: its text, how many times the file was read, when it is next written.
        status: String,
        status_loads: u32,
        cfg_check_at: u64,
        keys: Vec<u16>,
        map_pan_keys: [Option<u16>; 4],
        walk_keys: [Option<u16>; 4],
        /// The shop's previous-tab key and the ATM amount keys (Config::shop_prev_tab_key,
        /// Config::atm_amount_keys).
        shop_prev_key: u16,
        atm_amount_keys: [u16; 2],
        down: BTreeMap<u16, bool>,
        presses: BTreeMap<u16, Press>,
        /// tap targets running: (action id, value, from ms, until ms) / (pad input, from, until).
        taps: Vec<(usize, f32, u64, u64)>,
        pad_taps: Vec<(Pad, u64, u64)>,
        /// Mouse wheel: key held until (ms).
        wheel_until: [u64; 2],
        fishing_probe_at: u64,
        fishing_active: bool,
        fishing_wheel: crate::fishing::FishingWheel,
        fishing_phase: crate::fishing::FishingPhase,
        fishing_fast: bool,
        wheel_queue: i32,
        /// The wheel zooming a scope (scope.rs), and which way it was last tick (Some(in?)).
        scope_zoom: crate::scope::Zoom,
        scope_zooming: Option<bool>,
        /// The zoom key waits until then (a wheel tap goes first).
        zoom_after: u64,
        /// The radio menu's section was on last tick.
        radio_was: bool,
        /// pool.rs: the cue ball is being placed; the shot's view; "adjust cue" in it and the mouse
        /// as its stick; the last tick; since when the reads are watched.
        pool_ball: bool,
        /// weapons.rs: the right hand's item and whether it is a firearm; [melee] is in front.
        hand: Option<((u64, u64), bool)>,
        hand_raw: Option<Option<(u64, u64)>>,
        hand_dumped: Vec<(u64, u64)>,
        melee: bool,
        pool_shot: bool,
        pool_cue: bool,
        pool_stick: crate::pool::Cue,
        pool_ms: u64,
        pool_watch_ms: u64,
        wheel_next: u64,
        last: BTreeMap<usize, f32>,
        /// A screen of the game's own, and a dialog of its, over the game.
        screen: [bool; 2],
        state: &'static str,
        kind: u8,
        installed: hooks::Installed,
        /// The world map's hook is in (worldmap.rs).
        installed_map: bool,
        names: BTreeMap<usize, String>,
        /// Mouse: camera functions checked and raw input found.
        cam_ok: bool,
        /// Last camera request: (heading read, pitch read, heading asked, pitch asked).
        cam_pending: Option<(f32, f32, f32, f32)>,
        /// Per-second mouse report: counts, asked and done (radians), since `stats_at`.
        stats: [f32; 6],
        stats_at: u64,
        wheel_radial: crate::WheelRadial,
        wheel_was_open: bool,
        ids: Ids,
        diag_at: u64,
        /// Zoomed-aim slow-down from the field of view (set by the slow tick, which has the game).
        zoom: f32,
        /// The per-frame step runs from the game (its input update, or its pad update).
        frame_driven: bool,
        frame_steps: u32,
        last_frame_step: u64,
        frame_report_at: u64,
        /// The frame of the last camera request and its target (heading, pitch).
        cam_frame: Option<u32>,
        cam_target: (f32, f32),
        /// Ticks and game frames since the last mouse report.
        ticks: u32,
        frames_at: u32,
        diag_last: (i32, i32, i32, i32),
        diag_warned: bool,
        started_at: u64,
        /// Weapon slots (weapons.rs): installed, the slots, what equip calls are queued this tick.
        weapons_ok: bool,
        slots: crate::weapons::Slots,
        /// Menu hover (menu.rs): installed, the plug-in's own pointer, menu trees dumped so far.
        menu_ok: bool,
        menu_ptr: (f32, f32),
        menu_on: bool,
        menu_dumps: u32,
        phone_on: bool,
        /// The phone shows and no call is on: the mouse is the phone's.
        phone_browsed: bool,
        phone_call: crate::phone_call::PhoneCall,
        phone_call_on: bool,
        /// Mouse buttons (left, right) still down from browsing the phone.
        phone_buttons: [bool; 2],
        phone_scan_at: u64,
        phone_click_down: bool,
        phone_accept_until: u64,
        phone_navigation: crate::phone_navigation::PhoneNavigation,
        /// When the weapon wheel's key was last held; a blocked wheel step was logged.
        wheel_key_ms: u64,
        viewfinder: crate::viewfinder::Viewfinder,
        wheel_ui_noted: bool,
        /// Keys hold the right stick (`pad:RS_*`).
        rstick_keys: bool,
        /// F11 / F8 (devtools.rs).
        dev: crate::devtools::Dev,
    }

    /// Actions the mouse drives.
    #[derive(Default, Clone, Copy)]
    struct Ids {
        wheel: Option<usize>,
        look_lr: Option<usize>,
        look_ud: Option<usize>,
        wheel_x: [Option<usize>; 2],
        wheel_y: [Option<usize>; 2],
    }

    // --- The state, shared by the per-frame step and the slow work ----------------------------

    /// The state, behind a try-lock: the per-frame step (from the game's input update, see
    /// [`hooks::set_frame_hook`]) skips a frame rather than wait; the slow paths (start-up,
    /// unload) wait.
    struct Shared {
        busy: core::sync::atomic::AtomicBool,
        cell: core::cell::UnsafeCell<Option<Controls>>,
    }
    // SAFETY: every access goes through `busy`.
    unsafe impl Sync for Shared {}

    static CONTROLS: Shared = Shared { busy: core::sync::atomic::AtomicBool::new(false), cell: core::cell::UnsafeCell::new(None) };

    impl Shared {
        fn try_with<R>(&self, f: impl FnOnce(&mut Controls) -> R) -> Option<R> {
            if self.busy.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
                return None;
            }
            // SAFETY: we hold `busy`.
            let r = unsafe { (*self.cell.get()).as_mut().map(f) };
            self.busy.store(false, Ordering::Release);
            r
        }
        fn set(&self, k: Option<Controls>) {
            while self.busy.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
                core::hint::spin_loop();
            }
            // SAFETY: we hold `busy`.
            unsafe { *self.cell.get() = k };
            self.busy.store(false, Ordering::Release);
        }
    }

    /// Called by the pad-update hook once per game frame.
    fn on_frame() {
        CONTROLS.try_with(|k| {
            k.frame_steps += 1;
            k.last_frame_step = sys::now_ms();
            tick(k);
            runtime::frame(k);
        });
    }

    // --- Mouse wheel ---------------------------------------------------------------------

    // Keep raw scroll units and legacy wheel-key steps in the same sample.
    static WHEEL: AtomicU64 = AtomicU64::new(0);
    /// How long the game's reads are kept before they tell whether the safe drill is on.
    const DRILL_WATCH_MS: u64 = 120;
    /// The same for the pool table's modes (pool.rs).
    const POOL_WATCH_MS: u64 = 120;
    const WM_SYSCOMMAND: u32 = 0x0112;
    const SC_KEYMENU: usize = 0xF100;
    /// The pressure key is an Alt key (the window procedure keeps Alt from opening the system menu).
    static PRESSURE_ALT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
    static HOOKED_HWND: AtomicIsize = AtomicIsize::new(0);
    static OLD_WNDPROC: AtomicIsize = AtomicIsize::new(0);

    unsafe extern "system" fn wheel_wndproc(hwnd: host::os::Hwnd, msg: u32, wparam: usize, lparam: isize) -> isize {
        // The cursor: kept in the window, out while a menu is up, back when it closes (confine.rs);
        // over the game's picture the arrow in a menu, and none in play.
        crate::confine::before(hwnd, msg, wparam, lparam);
        if msg == crate::confine::WM_APP_SYNC_CURSOR {
            crate::confine::after(hwnd, msg);
            return 0;
        }
        if msg == host::os::WM_SETCURSOR && crate::confine::set_cursor(hwnd, lparam) {
            crate::confine::after(hwnd, msg);
            return 1;
        }
        if msg == host::os::WM_ACTIVATE {
            camera::set_focused((wparam & 0xFFFF) != 0);
        } else if msg == host::os::WM_SETFOCUS {
            camera::set_focused(true);
        } else if msg == host::os::WM_KILLFOCUS {
            camera::set_focused(false);
        }
        if msg == camera::WM_INPUT {
            camera::on_main_window_raw_input(lparam);
        }
        // Alt let go on its own opens the window's system menu, which stops the game until Esc:
        // not while Alt is the pressure key.
        if msg == WM_SYSCOMMAND && wparam & 0xFFF0 == SC_KEYMENU && PRESSURE_ALT.load(Ordering::Relaxed) {
            return 0;
        }
        if msg == host::os::WM_MOUSEWHEEL && !host::darner::held_out() {
            add_wheel(i32::from(((wparam >> 16) as u16) as i16));
        }
        let r = host::os::call_window_proc(OLD_WNDPROC.load(Ordering::Acquire), hwnd, msg, wparam, lparam);
        crate::confine::after(hwnd, msg);
        crate::confine::activation_result(msg, lparam, r)
    }

    /// Wheel units (120 a notch, + up), as WM_MOUSEWHEEL has them.
    fn add_wheel(delta: i32) {
        if delta != 0 {
            let _ = WHEEL.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |sample| {
                let steps = (sample as i32).saturating_add(delta.signum());
                let units = ((sample >> 32) as i32).saturating_add(delta);
                Some((u64::from(units as u32) << 32) | u64::from(steps as u32))
            });
        }
    }

    /// When to try listening to the display server (again), ms; 0 = at once, MAX = it listens.
    static NATIVE_START: AtomicU64 = AtomicU64::new(0);

    /// The mouse on a native host (host::native): there are no window messages to take it from.
    fn native_mouse(k: &mut Controls, now: u64) {
        use host::native::pointer;
        let at = NATIVE_START.load(Ordering::Relaxed);
        if at != u64::MAX && now >= at {
            let (next, l) = match pointer::start() {
                Ok(how) => (u64::MAX, alloc::format!("MOUSE listening: {how}")),
                Err(e) => (now + 10_000, alloc::format!("MOUSE not listening ({e}): no mouse; trying again in 10 s")),
            };
            NATIVE_START.store(next, Ordering::Relaxed);
            k.log.line(&l);
        }
        pointer::poll();
        let (dx, dy) = pointer::take_motion();
        camera::add_counts(dx, dy);
        add_wheel(pointer::take_wheel());
        camera::SEEN.store(pointer::events() as i32, Ordering::Relaxed);
    }

    /// Set once the window subclass is in: (hwnd, previous window procedure), for the log.
    static HOOK_NOTE: AtomicIsize = AtomicIsize::new(0);

    fn hook_wheel(hwnd: host::os::Hwnd) {
        if hwnd.is_null() || HOOKED_HWND.load(Ordering::Relaxed) != 0 {
            return;
        }
        // SAFETY: subclassing the game's own window, chaining to its previous window procedure.
        unsafe {
            let prev = host::os::get_window_long_ptr(hwnd, host::os::GWLP_WNDPROC);
            if prev != 0 {
                OLD_WNDPROC.store(prev, Ordering::Release);
                HOOKED_HWND.store(hwnd as isize, Ordering::Release);
                host::os::set_window_long_ptr(hwnd, host::os::GWLP_WNDPROC, wheel_wndproc as *const () as isize);
                HOOK_NOTE.store(hwnd as isize, Ordering::Release);
            }
        }
    }

    fn has_fishing_binding(base: usize, id: usize) -> bool {
        // SAFETY: the supported title is mapped and mappings() validates the current list.
        let maps = unsafe { mappings(base, id) };
        maps.into_iter().any(|mapping| crate::peek::r8(mapping + 0x41) == 1)
    }

    // --- Player state ----------------------------------------------------------------------

    /// (state name, vehicle kind byte). The kind maps to a section through `kind.N` options.
    unsafe fn play_state(base: usize) -> (bool, bool, bool, u8) {
        let player = ((base + LOCAL_PLAYER) as *const *const u8).read();
        if player.is_null() {
            return (false, false, false, 0);
        }
        let gameplay_pad: unsafe extern "system" fn(*const u8, u8) -> *const u8 =
            core::mem::transmute(base + GAMEPLAY_PAD_OF_PED);
        let own_pad = gameplay_pad(player, 1) as usize == base + PAD_ONE;
        let vehicle_of: unsafe extern "system" fn(u32) -> *const u8 = core::mem::transmute(base + VEHICLE_OF_PED);
        let vehicle = vehicle_of(player.add(0x9C).cast::<u32>().read_unaligned());
        if vehicle.is_null() {
            return (own_pad, false, false, 0);
        }
        let driver_of: unsafe extern "system" fn(u32) -> *const u8 = core::mem::transmute(base + DRIVER_OF_VEHICLE);
        let driver = driver_of(vehicle.add(0x9C).cast::<u32>().read_unaligned()) == player;
        (own_pad, true, driver, vehicle.add(0xFA).read())
    }

    fn state_name(cfg: &Config, own_pad: bool, in_vehicle: bool, driver: bool, kind: u8) -> &'static str {
        if !own_pad {
            return "menu";
        }
        if !in_vehicle {
            return "foot";
        }
        if !driver {
            return "passenger";
        }
        match cfg.kind_section(kind) {
            Some("car") => "car",
            Some("motorbike") => "motorbike",
            Some("bicycle") => "bicycle",
            Some("boat") => "boat",
            Some("heli") => "heli",
            Some("plane") => "plane",
            _ => "vehicle",
        }
    }

    // --- Bindings file -----------------------------------------------------------------------

    fn ini_path() -> WidePath {
        WidePath::join(&[&sys::exe_dir()], INI)
    }

    use crate::runfiles::STATUS_FILE;

    impl Controls {
        fn write_status(&mut self) {
            sys::write_file_atomic(&WidePath::join(&[&sys::exe_dir()], STATUS_FILE), self.status.as_bytes());
        }

        fn action_id(&self, name: &str) -> Option<usize> {
            // `ID_<hex>`: an action by its index (the ones with no known name, #xxx in the dump).
            if let Some(hex) = name.strip_prefix("ID_") {
                return usize::from_str_radix(hex, 16).ok().filter(|&i| i < self.hashes.len());
            }
            let h = host::hash::joaat(&alloc::format!("INPUT_{name}"));
            self.hashes.iter().position(|&x| x == h)
        }

        /// Reads the bindings file if it changed (or `force`).
        fn load_config(&mut self, force: bool) {
            let path = ini_path();
            if sys::file_attributes(&path).is_none() {
                let ok = sys::write_file_atomic(&path, DEFAULT_INI.as_bytes());
                let l = alloc::format!("CONFIG {INI} not found: wrote the default ({})", if ok { "ok" } else { "FAILED" });
                self.log.line(&l);
            }
            let stamp = sys::file_stamp(&path);
            if !force && stamp == self.cfg_stamp {
                return;
            }
            self.cfg_stamp = stamp;
            let text = match sys::read_file(&path, 1 << 20) {
                Some(b) => String::from_utf8_lossy(&b).into_owned(),
                None => {
                    self.log.line("CONFIG could not read the file; keeping the bindings in use");
                    return;
                }
            };
            let (mut cfg, mut notes) = Config::parse(&text);
            self.log.set_enabled(cfg.log || cfg.log_reads);
            for n in &notes {
                let l = alloc::format!("CONFIG {INI} {n}");
                self.log.line(&l);
            }
            for conflict in cfg.detect_conflicts() {
                let msg = alloc::format!("conflict: {conflict}");
                let l = alloc::format!("CONFIG {INI} {msg}");
                self.log.line(&l);
                notes.push(msg);
            }
            let missing = cfg.resolve(|n| self.action_id(n));
            if !missing.is_empty() {
                let l = alloc::format!("CONFIG not in the game's action table (ignored): {}", missing.join(" "));
                self.log.line(&l);
            }
            self.names.clear();
            for s in &cfg.sections {
                for (_, ts) in &s.binds {
                    for t in ts {
                        if let What::Action(n, Some(id), _) = &t.what {
                            self.names.insert(*id, n.clone());
                        }
                    }
                }
            }
            if cfg.uses_pad() && !self.installed.pad {
                self.log.line("CONFIG uses pad: targets but the pad hooks are not installed (another hook holds them?)");
            }
            let l = alloc::format!(
                "CONFIG loaded: {} problem line(s); aim key {}; pressure key {} ({} pressure action(s)); {}",
                notes.len(),
                cfg.aim_key.map(config::key_name).unwrap_or_else(|| String::from("none")),
                cfg.pressure_key.map(config::key_name).unwrap_or_else(|| String::from("none")),
                cfg.pressure_actions.len(),
                cfg.summary()
            );
            self.log.line(&l);
            self.status_loads += 1;
            self.status = status_text(self.status_loads, &notes);
            self.write_status();
            self.keys = cfg.keys();
            self.tap_hold.clear();
            self.map_pan_keys = cfg.map_pan_keys();
            self.walk_keys = cfg.walk_keys();
            self.shop_prev_key = cfg.shop_prev_tab_key();
            self.atm_amount_keys = cfg.atm_amount_keys();
            PRESSURE_ALT.store(matches!(cfg.pressure_key, Some(0x12 | 0xA4 | 0xA5)), Ordering::Relaxed);
            crate::confine::CONFINE.store(cfg.mouse.confine_cursor, Ordering::Relaxed);
            crate::confine::set_guard_key(cfg.pressure_key.unwrap_or(0xA4));
            self.cfg = cfg;
        }

        fn name(&self, id: usize) -> String {
            self.names.get(&id).cloned().unwrap_or_else(|| alloc::format!("#{id:03x}"))
        }
    }

    fn reads(id: usize) -> [u32; 4] {
        [
            hooks::READ_NOW[id].load(Ordering::Relaxed),
            hooks::READ_PREV[id].load(Ordering::Relaxed),
            hooks::READ_PRESS[id].load(Ordering::Relaxed),
            hooks::READ_HIST[id].load(Ordering::Relaxed),
        ]
    }

    // --- Per frame ---------------------------------------------------------------------------

    /// Square root without libm (Newton steps from a bit-level guess).
    fn sqrt(v: f32) -> f32 {
        if v <= 0.0 {
            return 0.0;
        }
        let mut x = f32::from_bits((v.to_bits() >> 1) + 0x1FBD_1DF5);
        for _ in 0..3 {
            x = 0.5 * (x + v / x);
        }
        x
    }

    /// The mouse: the camera (direct requests or look actions), or the weapon wheel's pointer.
    #[allow(clippy::too_many_arguments)]
    fn mouse(k: &mut Controls, base: usize, state: &str, aim: bool, ads_mult: f32, wheel_held: bool, dx: i32, dy: i32, values: &mut BTreeMap<usize, f32>) {
        let m = k.cfg.mouse;
        // The wheel is open while a key holds its action or the pad's LB (Tab = pad:LB).
        let wheel_open = wheel_held || k.ids.wheel.is_some_and(|id| values.contains_key(&id));
        if wheel_open {
            if !k.wheel_was_open {
                k.wheel_radial.reset();
            }
            k.wheel_was_open = true;
            let active = k.wheel_radial.step(dx, dy, m.wheel_sensitivity);
            if let Some((x, y)) = active {
                for (ids, v) in [(k.ids.wheel_x, x), (k.ids.wheel_y, y)] {
                    for id in ids.into_iter().flatten() {
                        *values.entry(id).or_insert(0.0) += v;
                    }
                }
                // Also as the right stick (stick y: down is +, like the mouse).
                hooks::set_right_stick(Some((x, y)));
            } else {
                hooks::set_right_stick(None);
            }
            return;
        }
        if k.wheel_was_open {
            hooks::set_right_stick(None);
        }
        k.wheel_was_open = false;
        let mut mult = m.sensitivity;
        if state != "foot" {
            mult *= m.vehicle_sensitivity;
        }
        mult *= ads_mult;
        if aim && m.zoom_scale {
            mult *= k.zoom;
        }
        let ydir = if m.invert_y { 1.0 } else { -1.0 };
        match m.camera {
            CameraMode::Direct if k.cam_ok => {
                // SAFETY: the game thread, functions checked at start.
                let frame = unsafe { camera::frame(base) };
                let same_frame = k.cam_frame == Some(frame);
                if !same_frame {
                    if let Some((h0, p0, ah, ap)) = k.cam_pending.take() {
                        // The camera has used the last request: what did it do?
                        // SAFETY: as above.
                        let (h, p) = unsafe { camera::relative(base) };
                        k.stats[2] += ah;
                        k.stats[3] += ap;
                        k.stats[4] += camera::diff(h0, h);
                        k.stats[5] += p - p0;
                    }
                }
                if dx == 0 && dy == 0 {
                    return;
                }
                let r = camera::RADIANS_PER_COUNT * mult;
                let (dh, dp) = (-(dx as f32) * r, ydir * dy as f32 * r * m.vertical_sensitivity);
                // Several ticks in one frame: add onto this frame's request (the camera hasn't
                // moved yet, so reading it again would drop the earlier movement). New frame:
                // start from where the camera is now.
                let (h, p, ah0, ap0, h0, p0) = match (same_frame, k.cam_pending) {
                    (true, Some((h0, p0, ah, ap))) => (k.cam_target.0, k.cam_target.1, ah, ap, h0, p0),
                    _ => {
                        // SAFETY: as above.
                        let (h, p) = unsafe { camera::relative(base) };
                        (h, p, 0.0, 0.0, h, p)
                    }
                };
                // SAFETY: as above.
                k.cam_target = unsafe { camera::turn(base, h, p, dh, dp) };
                k.cam_frame = Some(frame);
                k.cam_pending = Some((h0, p0, ah0 + dh, ap0 + dp));
                k.stats[0] += dx as f32;
                k.stats[1] += dy as f32;
            }
            CameraMode::Look => {
                // Stick-like: counts per tick to a deflection (full at ~40 counts a frame).
                let s = 0.025 * mult;
                let (x, y) = ((dx as f32 * s).clamp(-1.0, 1.0), (-ydir * dy as f32 * s * m.vertical_sensitivity).clamp(-1.0, 1.0));
                for (id, v) in [(k.ids.look_lr, x), (k.ids.look_ud, y)] {
                    if let Some(id) = id {
                        if v != 0.0 {
                            *values.entry(id).or_insert(0.0) += v;
                        }
                    }
                }
                k.stats[0] += dx as f32;
                k.stats[1] += dy as f32;
            }
            _ => {}
        }
    }

    /// Hidden mappings (not in the action table) that belong with one action, by binding id
    /// (0x20000 + the control's index, as the F11 dump's `ctl`): they go to that action's native
    /// key instead of the arrow their D-pad source would give them.
    /// * 0x20075: INPUT_PICKUP (on LB originally): keep on PICKUP's own native key (F21), never
    ///   rebound to Tab by WHEELMAP.
    /// * 0x20103: INPUT_PHONE_CAMERA, not in the action table: a timed (`steps`) mapping on the
    ///   D-pad up, in the input context that holds the D-pad's long presses (with
    ///   SELECT_RADAR_MODE's). Held, it opens the Waink app; on PHONE's key, one key does the tap
    ///   (PHONE) and the hold, as the pad's button does.
    /// * 0x2021E: PHONE's own mapping in another input context.
    /// * 0x20234, 0x2013A, 0x200A1: the radar's (the D-pad down) SELECT_RADAR_MODE (timed: held
    ///   shows nearby locations), MAINTAIN_RADAR_MODE and REVEAL_HUD (a tap shows the minimap) in
    ///   other input contexts.
    /// * 0x2001D, 0x2005A: the scopes' zoom (the D-pad up / down): the wheel's, not the arrows'.
    const HIDDEN_BY_BINDING: [(u32, &str); 8] = [
        (0x20075, "PICKUP"),
        (0x20103, "PHONE"),
        (0x2021E, "PHONE"),
        (0x20234, "SELECT_RADAR_MODE"),
        (0x2013A, "MAINTAIN_RADAR_MODE"),
        (0x200A1, "REVEAL_HUD"),
        (0x2001D, "SNIPER_ZOOM_IN_SECONDARY"),
        (0x2005A, "SNIPER_ZOOM_OUT_SECONDARY"),
    ];

    /// Slow jobs, a few times a second: bindings file, field of view, log.
    /// The slow work (settings reload, caught mappings, scans, reports), a few times a second.
    /// `fov`: the gameplay camera's field of view (0 = unknown).
    fn slow_tick(fov: f32, k: &mut Controls) {
        let now = sys::now_ms();
        // Mappings outside the action table, caught as the game walks them (srclookup), rebound to
        // the native key of the action they stand in for, as every action mapping is:
        // * only LB: the weapon wheel's input context (one keeps the wheel open while held) ->
        //   OPEN_WHEEL_MENU's key;
        // * L3 + R3 together: focus mode's combo in another context (aiming: focus dropped after
        //   about a second with only the action table's mapping on the key) -> SPECIAL_ABILITY's key.
        // Other L3 / R3 mappings are logged once and left alone.
        {
            let caught = crate::srclookup::take_lb_mappings();
            let key_of = |n: &str| k.cfg.keybind.iter().find(|(a, _)| a == n).map(|&(_, c)| c);
            let hidden_keys = crate::HiddenKeys {
                wheel: key_of("OPEN_WHEEL_MENU"),
                focus: key_of("SPECIAL_ABILITY"),
                // The D-pad's left: its hidden mappings (the vehicle / radio menu's hold) go to a
                // spare key, F15, that nothing else is on: the default file toggles it with Q in
                // vehicles and holds it with the left arrow (key:F15), without the arrow's indicator.
                left_dpad: 0x7Eu16,
                rt: key_of("CONTEXT_RT").or_else(|| key_of("ATTACK")).unwrap_or(0x01),
                lt: key_of("CONTEXT_LT").or_else(|| key_of("AIM")).unwrap_or(0x02),
                rb: key_of("COVER").unwrap_or(0x51),
                a: key_of("JUMP").unwrap_or(0x20),
                b: key_of("DUCK").unwrap_or(0xA2),
                x: key_of("RELOAD").unwrap_or(0x52),
                y: key_of("ENTER").unwrap_or(0x46),
            };
            if !caught.is_empty() {
                let base = host::hooks::game_base();
                // Snapshot all mapping pointers owned by the player's action table (0..ACTIONS) so
                // `srclookup` NEVER rebinds action-table mappings (e.g. VEH_ACCELERATE on RT or
                // actions intentionally left to [foot]/[car] injection / KEYBIND).
                let mut table_maps: Vec<usize> = Vec::new();
                for id in 0..hooks::ACTIONS {
                    // SAFETY: `base` is the mapped supported image; `mappings()` validates pointers.
                    table_maps.extend(unsafe { mappings(base, id) });
                }
                table_maps.sort_unstable();
                table_maps.dedup();
                for m in caught {
                    if table_maps.binary_search(&m).is_ok() {
                        continue;
                    }
                    // SAFETY: a live mapping object the game's own walk just passed (0x60 bytes),
                    // its source list checked before use; the new list comes from the game's
                    // allocator, as for the action mappings.
                    let line = unsafe {
                        let binding = ((m + 0x18) as *const u32).read_unaligned();
                        let cur = ((m + 0x10) as *const usize).read_unaligned();
                        // One of the mod's own lists, caught because it holds its controller
                        // sources (the controller is in use): bound already.
                        if k.lookup_seen.contains(&(m, cur))
                            || k.lbmaps.iter().any(|&(mm, mine, _)| mm == m && mine == cur)
                            || k.own_lists.iter().any(|l| l.at == cur)
                        {
                            continue;
                        }
                        if k.lookup_seen.len() < 1024 {
                            k.lookup_seen.push((m, cur));
                        }
                        let mut srcs = Vec::new();
                        let mut count = 0usize;
                        let mut entries = 0usize;
                        if ptr_ok(cur) {
                            count = ((cur + 4) as *const u32).read_unaligned() as usize;
                            entries = ((cur + 8) as *const usize).read_unaligned();
                            if count <= crate::KEYBIND_MAX_ENTRIES && ptr_ok(entries) {
                                for i in 0..count {
                                    srcs.push(((entries + 12 * i) as *const u32).read_unaligned());
                                }
                            }
                        }
                        // A hidden mapping known by its binding goes to the native key of the
                        // action it belongs with (when that action has one), before the
                        // by-source rules below.
                        let by_binding = HIDDEN_BY_BINDING.iter().find(|&&(b, _)| b == binding).and_then(|&(_, a)| key_of(a));
                        let keypad = crate::keypad_key_for(binding, k.cfg.walk_keys());
                        let plan = crate::classify_hidden_mapping(&srcs, by_binding, keypad, hidden_keys);
                        let tag = match plan {
                            Some(crate::HiddenBind::Single(t, _)) | Some(crate::HiddenBind::LtRtCombo(t, _, _)) => t,
                            None => "LOOKUP",
                        };
                        let mut what = String::from("left alone");
                        if let (Some(bind), true) = (plan, count > 0 && count <= crate::KEYBIND_MAX_ENTRIES && srcs.len() == count) {
                            let alloc_fn: unsafe extern "system" fn(usize, usize) -> usize = core::mem::transmute(base + 0x04D9_C140);
                            let list = alloc_fn(8, 0x10 + 12 * count + 4);
                            if ptr_ok(list) {
                                (list as *mut u32).write_unaligned(count as u32);
                                ((list + 4) as *mut u32).write_unaligned(count as u32);
                                ((list + 8) as *mut usize).write_unaligned(list + 0x10);
                                for i in 0..count {
                                    let third = ((entries + 12 * i + 8) as *const u32).read_unaligned();
                                    let kc = match bind {
                                        crate::HiddenBind::Single(_, key) => key,
                                        crate::HiddenBind::LtRtCombo(_, lt_key, rt_key) => {
                                            if srcs[i] == 0x3009 { lt_key } else { rt_key }
                                        }
                                    };
                                    ((list + 0x10 + 12 * i) as *mut [u32; 3]).write_unaligned([u32::from(kc), 0xF000, third]);
                                }
                                adopt(&mut k.own_lists, k.lists_pad, list, cur, entries, count);
                                ((m + 0x10) as *mut usize).write_unaligned(list);
                                match k.lbmaps.iter().position(|&(mm, _, _)| mm == m) {
                                    Some(i) => k.lbmaps[i] = (m, list, k.lbmaps[i].2),
                                    None => k.lbmaps.push((m, list, cur)),
                                }
                                let mark: unsafe extern "system" fn(usize) = core::mem::transmute(base + 0x01BA_5250);
                                mark(base + 0x0AB7_7B90);
                                // (Darner: its listeners are filed by the sources it had.)
                                k.relisten = relisten(base);
                                what = match bind {
                                    crate::HiddenBind::Single(_, key) => {
                                        alloc::format!("rebound to {} (native)", config::key_name(key))
                                    }
                                    crate::HiddenBind::LtRtCombo(_, lt_key, rt_key) => alloc::format!(
                                        "rebound to {} + {} (native combo)",
                                        config::key_name(lt_key),
                                        config::key_name(rt_key)
                                    ),
                                };
                            }
                        }
                        alloc::format!("{tag} mapping {m:#x} binding {binding:x} sources {srcs:x?}: {what}")
                    };
                    k.log.line(&line);
                }
                // The hook stays: a vehicle's mappings (the radio menu's hold) are made when the
                // player gets in, after the start-up walk. A rebound mapping no longer holds a
                // watched source, so the hook passes it straight through from then on.
            }
        }
        // Weapon slots: the inventory read again every 2 s on foot.
        if k.weapons_ok && k.state == "foot" && now.saturating_sub(k.slots.synced_ms) >= 2000 {
            if let Some(l) = k.slots.sync(host::hooks::game_base(), now) {
                k.log.line(&l);
            }
        }
        k.dev.write_watch = k.cfg.write_watch;
        let dumps = crate::menu::dumps();
        if dumps != k.menu_dumps {
            let l = alloc::format!("MENU focus trees written: truekeys-menu-tree-{}..{dumps}.txt", k.menu_dumps + 1);
            k.log.line(&l);
            k.menu_dumps = dumps;
        }
        // `log_reads`: which actions the game starts / stops reading (twice a second).
        hooks::learn::set_tracking(hooks::learn::LOG_READS, k.cfg.log_reads);
        if k.cfg.log_reads && now >= k.reads_check_at {
            k.reads_check_at = now + 500;
            let frame = hooks::learn::frame();
            let now_read: Vec<bool> = (0..hooks::ACTIONS)
                .map(|id| {
                    let at = hooks::learn::READ[id].load(Ordering::Relaxed);
                    at != 0 && frame.wrapping_sub(at) <= 20
                })
                .collect();
            if k.reads_seen.len() == now_read.len() {
                let names = |want: bool| -> Vec<String> {
                    (0..now_read.len()).filter(|&i| now_read[i] == want && k.reads_seen[i] != want).map(table_name).collect()
                };
                let (started, stopped) = (names(true), names(false));
                if !started.is_empty() || !stopped.is_empty() {
                    let l = alloc::format!(
                        "READS in {}: started {} | stopped {}",
                        k.state,
                        if started.is_empty() { String::from("-") } else { started.join(" ") },
                        if stopped.is_empty() { String::from("-") } else { stopped.join(" ") }
                    );
                    k.log.line(&l);
                }
            } else {
                let all: Vec<String> = (0..now_read.len()).filter(|&i| now_read[i]).map(table_name).collect();
                let l = alloc::format!("READS in {}: {}", k.state, all.join(" "));
                k.log.line(&l);
            }
            k.reads_seen = now_read;
        }
        if now >= k.cfg_check_at {
            k.cfg_check_at = now + 1000;
            k.load_config(false);
        }
        // (Darner: the status file is written when truekeys.ini was read, not every few seconds: this is the game's own thread.)
        k.zoom = if fov > 1.0 { (fov / 50.0).clamp(0.05, 1.0) } else { 1.0 };

        // REBIND: an action's binding source (action+0x28) set to another input, so the game's
        // own input update drives it. The original is put back when the line goes away or the
        // mod unloads.
        let want: Vec<(usize, u32)> = k.cfg.rebind.iter().filter_map(|(n, v)| k.action_id(n).map(|id| (id, *v))).collect();
        let base_now = host::hooks::game_base();
        // Undo rebinds no longer wanted.
        let stale: Vec<usize> = k.rebound.keys().copied().filter(|id| !want.iter().any(|(w, _)| w == id)).collect();
        for id in stale {
            let (addr, orig) = k.rebound.remove(&id).unwrap();
            // SAFETY: the address the mod wrote before, inside the live action object.
            unsafe { (addr as *mut u32).write_unaligned(orig) };
            let l = alloc::format!("REBIND {} back to {orig:#x}", table_name(id));
            k.log.line(&l);
        }
        for (id, v) in want {
            // SAFETY: action+0x28 is the first binding entry's source in the live action object.
            if let Some(st) = unsafe { hooks::action_state(base_now, id) } {
                // The live list: action+0x10 -> mapping object, +0x10 -> source list
                // {count, cap, entries}, first entry's source.
                let addr = unsafe {
                    let m = ((st - 0xD0 + 0x10) as *const usize).read_unaligned();
                    let list = if m > 0x10000 { ((m + 0x10) as *const usize).read_unaligned() } else { 0 };
                    let entries = if list > 0x10000 { ((list + 8) as *const usize).read_unaligned() } else { 0 };
                    if entries > 0x10000 { entries } else { st - 0xD0 + 0x28 }
                };
                let cur = unsafe { (addr as *const u32).read_unaligned() };
                if cur != v {
                    let orig = k.rebound.get(&id).map_or(cur, |r| r.1);
                    unsafe { (addr as *mut u32).write_unaligned(v) };
                    k.rebound.insert(id, (addr, orig));
                    let l = alloc::format!("REBIND {} source {orig:#x} -> {v:#x}", table_name(id));
                    k.log.line(&l);
                }
            }
        }

        let entry_of = |id: usize| -> Option<usize> {
            // A plausible user-space pointer (not null, not -1, 8-byte aligned).
            let ok = |p: usize| p > 0x10000 && p < 0x7FFF_FFFF_0000 && p & 7 == 0;
            // SAFETY: action+0x10 -> mapping object, +0x10 -> list {count, cap, entries}; every
            // pointer is checked before it is read through. Actions without a mapping are skipped.
            unsafe {
                let st = hooks::action_state(base_now, id)?;
                let m = ((st - 0xD0 + 0x10) as *const usize).read_unaligned();
                if !ok(m) { return None }
                let list = ((m + 0x10) as *const usize).read_unaligned();
                if !ok(list) { return None }
                let n = (list as *const u32).read_unaligned();
                if n == 0 || n > 16 { return None }
                let e = ((list + 8) as *const usize).read_unaligned();
                ok(e).then_some(e)
            }
        };
        // KEYBIND (native keyboard). The game has a keyboard device (0x149AB1BC0) that it polls
        // but never attaches to the player's controls, and no action has a key in its bindings.
        // The mod attaches the device (0x041C9310), and again whenever the game takes it off: a
        // change of the active user (0x142232BB0) detaches devices and attaches the user's (on
        // VODKA the first step comes before the start screen has its user, and the keyboard was
        // dropped for good: issue 90). It gives each action in [native] its own
        // source list holding the key (source category 0x0000 = keyboard, the VK code), then
        // marks the routing for rebuild (0x01BA5250); the game drives the action from then on.
        //
        // Layout (read from 0x141405630 / 0x141405790 / 0x1452467C0): action+0x00 is
        // {cap, count, ptr} of mapping pointers; mapping+0x10 points at a source list
        // {u32, u32 count, entries*} with 12-byte entries {source, second source (0xF000 = none),
        // u32}. The list belongs to the control preset and is shared by every action using that
        // preset mapping, so it is never edited: the mapping is pointed at a list of the mod's
        // instead. The mapping's per-source arrays were sized for the original count, so the
        // mod's list always has exactly that many entries (all the same key).
        {
            const KEYBOARD_DEVICE: usize = 0x09AB_1BC0;
            const GET_DEVICE_ID: usize = 0x0545_79F0;
            const ATTACH_DEVICE: usize = 0x041C_9310;
            const MARK_ROUTING_DIRTY: usize = 0x01BA_5250;
            const MAPPER: usize = 0x0AB7_7B90;
            const ALLOC: usize = 0x04D9_C140;
            let mut want: BTreeMap<usize, u16> = BTreeMap::new();
            let mut want_combo: BTreeMap<usize, u16> = BTreeMap::new();
            // `ACTION-` / `ACTION+`: one half of a stick axis on a key (both halves -> one list).
            let mut want_axis: BTreeMap<usize, Vec<(u16, bool)>> = BTreeMap::new();
            for (n, c) in &k.cfg.keybind {
                let half = n.strip_suffix('-').map(|b| (b, true)).or_else(|| n.strip_suffix('+').map(|b| (b, false)));
                if let Some((bare, neg)) = half {
                    if let Some(id) = k.action_id(bare) {
                        let v = want_axis.entry(id).or_default();
                        if !v.iter().any(|&(kc, ng)| kc == *c && ng == neg) {
                            v.push((*c, neg));
                        }
                    }
                    continue;
                }
                if let Some(id) = k.action_id(n) {
                    if let Some(first) = want.get(&id) {
                        // A spare key (F13-F24) as an action's second key: its combo partner. A
                        // pad combo (focus mode: L3 + R3) needs two different sources held; one key
                        // in both entries fires once but never counts as held. The second entry
                        // gets the spare key, which a `key:` alias holds with the first.
                        if first != c && (0x7C..=0x87).contains(c) && !want_combo.contains_key(&id) {
                            want_combo.insert(id, *c);
                        } else if first != c && k.native_warned.insert(id | 0x1000_0000) {
                            let l = alloc::format!(
                                "KEYBIND {n}: one key per action ({} kept, {} ignored); use a key: alias for more",
                                config::key_name(*first),
                                config::key_name(*c)
                            );
                            k.log.line(&l);
                        }
                    } else {
                        want.insert(id, *c);
                    }
                }
            }
            // Not while the game has a full rebind pending (it would replace the mappings).
            // SAFETY: a flag byte in the mapped image.
            let rebind_pending = unsafe { ((base_now + MAPPER + 0x2788) as *const u8).read_volatile() } != 0;
            let atm_screen = crate::menu::atm_screen(base_now);
            let mut remap_atm = |(id, original, replacement)| {
                if want.get(&id) != Some(&original) || want_combo.contains_key(&id) {
                    return false;
                }
                want.insert(id, replacement);
                true
            };
            let mut atm_amount = [false; 2];
            if atm_screen == Some(crate::menu::AtmScreen::Amount) && !rebind_pending
                && k.cfg.atm_amount_moves() != [false; 2]
                && action_active(base_now, GAME_MENU_ACCEPT)
                && atm_amount_targets(k.atm_amount_keys).iter().all(|&(id, _, _)| action_active(base_now, id))
            {
                atm_amount = atm_amount_targets(k.atm_amount_keys).map(&mut remap_atm);
            }
            let mut changed = false;
            let (mut fresh, mut again) = (0u32, 0u32);
            // SAFETY: game functions at their checked addresses, called with the game's own
            // objects; every pointer is checked before it is followed, and a mapping is only
            // touched while it is in its action's current mapping array.
            unsafe {
                // `host_pad = auto`, the device in use changed: every list of the mod's gets its
                // controller sources, or its keys again (OwnList), and the routing is rebuilt.
                if k.lists_pad != k.device.pad {
                    k.lists_pad = k.device.pad;
                    for l in &k.own_lists {
                        l.write(k.lists_pad);
                    }
                    // With their controller sources the lists look like hidden mappings to the
                    // lookup hook: it rests until the keys are back.
                    crate::srclookup::set_paused(k.lists_pad);
                    changed = true;
                    // The game's listeners are filed by source: it files them again.
                    k.relisten = relisten(base_now);
                    let l = alloc::format!(
                        "DEVICE {} binding lists hold their {}",
                        k.own_lists.len(),
                        if k.lists_pad { "controller sources" } else { "keys again" }
                    );
                    k.log.line(&l);
                }
                if !want.is_empty() {
                    let get_id: unsafe extern "system" fn(usize) -> u8 = core::mem::transmute(base_now + GET_DEVICE_ID);
                    let dev = get_id(base_now + KEYBOARD_DEVICE);
                    if dev < 32 && !mapper_has_device(base_now + MAPPER, dev) {
                        let attach: unsafe extern "system" fn(u8) = core::mem::transmute(base_now + ATTACH_DEVICE);
                        attach(dev);
                        let again = k.kb_dev < 32;
                        k.kb_dev = dev;
                        if !k.kb_filtered && host::native::on() {
                            let l = match crate::native_host::filter_keys(base_now + KEYBOARD_DEVICE, base_now + MAPPER, base_now + 0x041C_94D0) {
                                Ok(()) => String::from("KEYBIND the host's mouse keys (F13-F19) are kept from the game"),
                                Err(e) => alloc::format!("KEYBIND WARNING: the host's mouse keys (F13-F19) reach the game ({e})"),
                            };
                            k.log.line(&l);
                        }
                        k.kb_filtered = true;
                        changed = true;
                        let l = if again {
                            alloc::format!("KEYBIND keyboard device id {dev} attached again (the game had taken it off the player's mapper)")
                        } else {
                            alloc::format!("KEYBIND keyboard device id {dev} attached to the player's mapper")
                        };
                        k.log.line(&l);
                    } else if dev >= 32 && !k.kb_unregistered_logged {
                        k.kb_unregistered_logged = true;
                        let l = alloc::format!("KEYBIND keyboard device id {dev}: not registered yet, not attached (tried again each frame)");
                        k.log.line(&l);
                    }
                }
                // Undo actions no longer wanted, or whose key changed.
                let stale: Vec<usize> = k
                    .keybound
                    .iter()
                    .filter(|(id, b)| want.get(id) != Some(&b.0) || want_combo.get(id) != k.keycombo.get(id))
                    .map(|(id, _)| *id)
                    .collect();
                for id in stale {
                    let (_, lists) = k.keybound.remove(&id).unwrap();
                    k.keycombo.remove(&id);
                    changed |= restore_lists(base_now, id, &lists);
                    let l = alloc::format!("KEYBIND {} back to its controller binding", table_name(id));
                    k.log.line(&l);
                }
                let kb_key_of = |n: &str| k.cfg.keybind.iter().find(|(a, _)| a == n).map(|&(_, c)| c);
                let combo_lt_key = kb_key_of("CONTEXT_LT").or_else(|| kb_key_of("AIM")).unwrap_or(0x02);
                let combo_rt_key = kb_key_of("CONTEXT_RT").or_else(|| kb_key_of("ATTACK")).unwrap_or(0x01);
                if !rebind_pending {
                    for (&id, &key) in &want {
                        let maps = mappings(base_now, id);
                        if maps.is_empty() {
                            if k.native_warned.insert(id | 0x2000_0000) {
                                let l = alloc::format!("KEYBIND {}: no mapping (not bound in this control scheme); skipped", table_name(id));
                                k.log.line(&l);
                            }
                            continue;
                        }
                        let known = k.keybound.contains_key(&id);
                        let second = want_combo.get(&id).copied();
                        match second {
                            Some(c2) => {
                                k.keycombo.insert(id, c2);
                            }
                            None => {
                                k.keycombo.remove(&id);
                            }
                        }
                        let rec = k.keybound.entry(id).or_insert((key, Vec::new()));
                        for m in maps {
                            let cur = ((m + 0x10) as *const usize).read_unaligned();
                            if rec.1.iter().any(|&(mine, _)| mine == cur) {
                                continue;
                            }
                            if !ptr_ok(cur) {
                                continue;
                            }
                            let count = ((cur + 4) as *const u32).read_unaligned() as usize;
                            let entries = ((cur + 8) as *const usize).read_unaligned();
                            if count == 0 || count > crate::KEYBIND_MAX_ENTRIES || !ptr_ok(entries) {
                                continue;
                            }
                            let alloc_fn: unsafe extern "system" fn(usize, usize) -> usize = core::mem::transmute(base_now + ALLOC);
                            let list = alloc_fn(8, 0x10 + 12 * count + 4);
                            if !ptr_ok(list) {
                                continue;
                            }
                            let orig_srcs: Vec<u32> = (0..count)
                                .map(|i| ((entries + 12 * i) as *const u32).read_unaligned())
                                .collect();
                            let entry_keys = crate::keybind_entry_keys(&orig_srcs, key, second, combo_lt_key, combo_rt_key);
                            (list as *mut u32).write_unaligned(count as u32);
                            ((list + 4) as *mut u32).write_unaligned(count as u32);
                            ((list + 8) as *mut usize).write_unaligned(list + 0x10);
                            for i in 0..count {
                                let third = ((entries + 12 * i + 8) as *const u32).read_unaligned();
                                ((list + 0x10 + 12 * i) as *mut [u32; 3]).write_unaligned([u32::from(entry_keys[i]), 0xF000, third]);
                            }
                            adopt(&mut k.own_lists, k.lists_pad, list, cur, entries, count);
                            ((m + 0x10) as *mut usize).write_unaligned(list);
                            rec.1.push((list, cur));
                            changed = true;
                            if known { again += 1 } else { fresh += 1 }
                        }
                    }
                }
                // Axis halves: one list per mapping with an entry per half, the entry's flag byte
                // (low byte of the third field) 1 = negative half, 0 = positive half, as the game's
                // own stick entries (GAME_MENU_STICK_UP: 0x3011 / 1; _DOWN: 0x3011 / 0).
                let stale_axis: Vec<usize> = k.axisbound.iter().filter(|(id, b)| want_axis.get(id) != Some(&b.0)).map(|(id, _)| *id).collect();
                for id in stale_axis {
                    let (_, lists) = k.axisbound.remove(&id).unwrap();
                    changed |= restore_lists(base_now, id, &lists);
                }
                if !rebind_pending {
                    for (&id, halves) in &want_axis {
                        let maps = mappings(base_now, id);
                        if maps.is_empty() {
                            if k.native_warned.insert(id | 0x2000_0000) {
                                let l = alloc::format!("KEYBIND {}: no mapping (not bound in this control scheme); skipped", table_name(id));
                                k.log.line(&l);
                            }
                            continue;
                        }
                        let rec = k.axisbound.entry(id).or_insert((halves.clone(), Vec::new()));
                        for m in maps {
                            let cur = ((m + 0x10) as *const usize).read_unaligned();
                            if rec.1.iter().any(|&(mine, _)| mine == cur) || !ptr_ok(cur) {
                                continue;
                            }
                            let count = ((cur + 4) as *const u32).read_unaligned() as usize;
                            let entries = ((cur + 8) as *const usize).read_unaligned();
                            if count == 0 || count > crate::KEYBIND_MAX_ENTRIES || !ptr_ok(entries) {
                                continue;
                            }
                            let third0 = ((entries + 8) as *const u32).read_unaligned() & 0xFFFF_FF00;
                            let n = halves.len();
                            // The game sizes a mapping's per-entry state by its own list: a list of
                            // another length overruns it (crash). Same length only.
                            if n != count {
                                if k.native_warned.insert(id | 0x4000_0000) {
                                    let l = alloc::format!("KEYBIND {}: {n} axis halves but the game's list has {count} entr(y/ies); skipped", table_name(id));
                                    k.log.line(&l);
                                }
                                continue;
                            }
                            let alloc_fn: unsafe extern "system" fn(usize, usize) -> usize = core::mem::transmute(base_now + ALLOC);
                            let list = alloc_fn(8, 0x10 + 12 * n + 4);
                            if !ptr_ok(list) {
                                continue;
                            }
                            (list as *mut u32).write_unaligned(n as u32);
                            ((list + 4) as *mut u32).write_unaligned(n as u32);
                            ((list + 8) as *mut usize).write_unaligned(list + 0x10);
                            for (i, &(key, neg)) in halves.iter().enumerate() {
                                ((list + 0x10 + 12 * i) as *mut [u32; 3]).write_unaligned([u32::from(key), 0xF000, third0 | u32::from(neg)]);
                            }
                            adopt(&mut k.own_lists, k.lists_pad, list, cur, entries, count);
                            ((m + 0x10) as *mut usize).write_unaligned(list);
                            rec.1.push((list, cur));
                            changed = true;
                            fresh += 1;
                        }
                    }
                }
                // Once per load: every action's bindings as the game set them up (the game's own
                // lists, not the mod's), to truekeys-bindings-dump.tsv: id, name, then per mapping
                // `kind:binding=source[+second][/third] ...` (kind = the descriptor's vtable RVA).
                // Only with `log = on`, as the logs: no files of ours in the game's folder otherwise.
                if !k.binds_dumped && !rebind_pending && k.cfg.log {
                    k.binds_dumped = true;
                    let mut out = String::from("id\tname\tmappings\n");
                    let mut bound = 0;
                    for id in 0..hooks::ACTIONS {
                        let mut line = alloc::format!("{id:#05x}\t{}\t", table_name(id));
                        let mine = k.keybound.get(&id).map(|b| b.1.clone()).unwrap_or_default();
                        let maps = mappings(base_now, id);
                        if !maps.is_empty() {
                            bound += 1;
                        }
                        for (mi, m) in maps.iter().enumerate() {
                            let desc = ((m + 0x08) as *const usize).read_unaligned();
                            let kind = if ptr_ok(desc) { ((desc as *const usize).read_unaligned()).wrapping_sub(base_now) } else { 0 };
                            let binding = ((m + 0x18) as *const u32).read_unaligned();
                            let mut cur = ((m + 0x10) as *const usize).read_unaligned();
                            if let Some(&(_, orig)) = mine.iter().find(|&&(l, _)| l == cur) {
                                cur = orig;
                            }
                            if mi > 0 {
                                line.push_str(" | ");
                            }
                            let _ = core::fmt::Write::write_fmt(&mut line, format_args!("{kind:x}:{binding:x}="));
                            if !ptr_ok(cur) {
                                line.push('?');
                                continue;
                            }
                            let count = ((cur + 4) as *const u32).read_unaligned() as usize;
                            let entries = ((cur + 8) as *const usize).read_unaligned();
                            if count > 8 || !ptr_ok(entries) {
                                line.push('?');
                                continue;
                            }
                            for i in 0..count {
                                let e = ((entries + 12 * i) as *const [u32; 3]).read_unaligned();
                                let _ = core::fmt::Write::write_fmt(&mut line, format_args!("{}{:x}", if i > 0 { "," } else { "" }, e[0]));
                                if e[1] != 0xF000 {
                                    let _ = core::fmt::Write::write_fmt(&mut line, format_args!("+{:x}", e[1]));
                                }
                                if e[2] != 0 {
                                    let _ = core::fmt::Write::write_fmt(&mut line, format_args!("/{:x}", e[2]));
                                }
                            }
                        }
                        out.push_str(&line);
                        out.push('\n');
                    }
                    let ok = sys::write_file_atomic(&WidePath::join(&[&sys::exe_dir()], "truekeys-bindings-dump.tsv"), out.as_bytes());
                    let l = alloc::format!("BINDDUMP {bound} of {} actions have bindings -> truekeys-bindings-dump.tsv ({})", hooks::ACTIONS, if ok { "written" } else { "FAILED" });
                    k.log.line(&l);
                }
                let is_bound = |(id, _, key)| k.keybound.get(&id).is_some_and(|(vk, lists)| *vk == key && !lists.is_empty());
                runtime::set_atm_hints(
                    [0, 1].map(|i| atm_amount[i] && is_bound(atm_amount_targets(k.atm_amount_keys)[i])),
                );
                if changed {
                    let mark: unsafe extern "system" fn(usize) = core::mem::transmute(base_now + MARK_ROUTING_DIRTY);
                    mark(base_now + MAPPER);
                    // Darner: the game files its listeners again here too, not only where the device in use changes. A control scheme picked in
                    // the game's menu has it make all mappings anew, with a controller's sources; they get their keys again above, and a menu's
                    // prompt filed before that stayed behind as it went (a crash at 0x1406F9B34).
                    k.relisten = relisten(base_now);
                    let l = alloc::format!(
                        "KEYBIND {fresh} actions bound to keys, {again} bound again after the game rebuilt them; routing marked for rebuild"
                    );
                    k.log.line(&l);
                    if fresh > 0 {
                        let mut by_key: BTreeMap<u16, Vec<String>> = BTreeMap::new();
                        for (id, (key, _)) in &k.keybound {
                            by_key.entry(*key).or_default().push(table_name(*id));
                        }
                        for (key, names) in by_key {
                            let l = alloc::format!("KEYBIND {} = {}", config::key_name(key), names.join(" "));
                            k.log.line(&l);
                        }
                    }
                }
            }
        }

        // REBIND_COPY: an action's first live source entry (16 bytes) replaced by another
        // action's, e.g. COVER=JUMP. Put back on change/unload.
        let wantc: Vec<(usize, usize)> = k.cfg.rebind_copy.iter().filter_map(|(a, b)| Some((k.action_id(a)?, k.action_id(b)?))).collect();
        let stalec: Vec<usize> = k.copied.keys().copied().filter(|id| !wantc.iter().any(|(w, _)| w == id)).collect();
        for id in stalec {
            let (addr, orig) = k.copied.remove(&id).unwrap();
            // SAFETY: the entry the mod overwrote before.
            unsafe { (addr as *mut [u32; 4]).write_unaligned(orig) };
            let l = alloc::format!("REBIND_COPY {} back to {:08x?}", table_name(id), orig);
            k.log.line(&l);
        }
        for (dst, src) in wantc {
            if let (Some(d), Some(sa)) = (entry_of(dst), entry_of(src)) {
                // SAFETY: two live 16-byte source entries.
                unsafe {
                    let new = (sa as *const [u32; 4]).read_unaligned();
                    let cur = (d as *const [u32; 4]).read_unaligned();
                    if cur != new {
                        let orig = k.copied.get(&dst).map_or(cur, |c| c.1);
                        (d as *mut [u32; 4]).write_unaligned(new);
                        k.copied.insert(dst, (d, orig));
                        let l = alloc::format!("REBIND_COPY {} entry {:08x?} -> {:08x?} (from {})", table_name(dst), orig, new, table_name(src));
                        k.log.line(&l);
                    }
                }
            }
        }

        // SCAN: where the scan action's binding lives (read-only search, once per action name):
        // its learned source code, its action pointer and state pointer, in the pad object and
        // the action block.
        if let Some(name) = k.cfg.scan_action.clone() {
            if k.scanned.as_deref() != Some(name.as_str()) {
                k.scanned = Some(name.clone());
                if let Some(id) = k.action_id(&name) {
                    let base = host::hooks::game_base();
                    // SAFETY: reads inside the pad object (its known size) and the action block
                    // the pad points at (count * 0x160 bytes, as the game's own reset loop uses).
                    unsafe {
                        if let Some(st) = hooks::action_state(base, id) {
                            let action = st - 0xD0;
                            let src = hooks::learn::SOURCES[id].load(Ordering::Relaxed);
                            let pad = base + 0x0AB7_78D0;
                            let mut l = alloc::format!("SCAN {name}: id {id:#x} action {action:#x} state {st:#x} source {src:#x} | binding u32 {:08x}", ((pad + 0x2A50 + 4 * id) as *const u32).read_unaligned());
                            let look = |from: usize, len: usize, tag: &str, l: &mut String| {
                                let mut n = 0;
                                let mut off = 0;
                                while off + 8 <= len && n < 40 {
                                    let p = from + off;
                                    let v32 = (p as *const u32).read_unaligned();
                                    let v64 = (p as *const usize).read_unaligned();
                                    if (src != 0 && v32 == src) || v64 == action || v64 == st || (v32 & 0xFFFF == id as u32 && v32 >> 16 != 0 && off % 4 == 0 && false) {
                                        let what = if v64 == action { "action" } else if v64 == st { "state" } else { "source" };
                                        let _ = write!(l, " | {tag}+{off:#x}={what}");
                                        n += 1;
                                    }
                                    off += 4;
                                }
                            };
                            look(pad, 0x3000, "pad", &mut l);
                            // The action block: from the lowest to the highest resolved action
                            // (all live objects), so the search stays in mapped memory.
                            let lo = k.learn_map.iter().map(|&(s, _)| s - 0xD0).min().unwrap_or(0);
                            let hi = k.learn_map.iter().map(|&(s, _)| s - 0xD0 + 0x160).max().unwrap_or(0);
                            let _ = write!(l, " | actions {lo:#x}..{hi:#x}");
                            if lo != 0 && hi > lo && hi - lo <= 900 * 0x160 {
                                look(lo, hi - lo, "block", &mut l);
                            }
                            k.log.line(&l);
                            // The object's first 0x40 bytes, and 0x40 bytes where +0x08 / +0x10 /
                            // +0x20 point (the binding list the input update may really use).
                            let mut l = alloc::format!("SCAN {name} object:");
                            for i in 0..16 {
                                let _ = write!(l, " {:08x}", ((action + 4 * i) as *const u32).read_unaligned());
                            }
                            k.log.line(&l);
                            for off in [0x08usize, 0x10, 0x20] {
                                let p = ((action + off) as *const usize).read_unaligned();
                                let mut l = alloc::format!("SCAN {name} +{off:#x} -> {p:#x} (action{:+#x}):", p as isize - action as isize);
                                if p > 0x10000 && p < 0x7FFF_FFFF_0000 && (p & 0xFFF) <= 0xFC0 {
                                    for i in 0..16 {
                                        let _ = write!(l, " {:08x}", ((p + 4 * i) as *const u32).read_unaligned());
                                    }
                                }
                                k.log.line(&l);
                            }
                            // The mapping object +0x10 points at, and what its own pointers lead to.
                            let m = ((action + 0x10) as *const usize).read_unaligned();
                            let ok = |p: usize| p > 0x10000 && p < 0x7FFF_FFFF_0000 && (p & 0xFFF) <= 0xF80;
                            let dump = |tag: &str, p: usize, l: &mut String| {
                                let _ = write!(l, " || {tag} {p:#x}:");
                                if ok(p) {
                                    for i in 0..32 {
                                        let _ = write!(l, " {:08x}", ((p + 4 * i) as *const u32).read_unaligned());
                                    }
                                }
                            };
                            if ok(m) {
                                let mut l = alloc::format!("SCAN {name} mapping (game vtable rva {:#x})", ((m as *const usize).read_unaligned()).wrapping_sub(host::hooks::game_base()));
                                dump("M", m, &mut l);
                                for off in [0x08usize, 0x10] {
                                    let p = ((m + off) as *const usize).read_unaligned();
                                    dump(if off == 8 { "M+8->" } else { "M+0x10->" }, p, &mut l);
                                }
                                k.log.line(&l);
                            }
                            // Binding sources of every bound action (+0x00 count, +0x28.. entries
                            // of 0x10 bytes: source u32, ?, ?): types by the high byte.
                            let mut types: BTreeMap<u32, (u32, String)> = BTreeMap::new();
                            for &(st2, id2) in &k.learn_map {
                                let a2 = st2 - 0xD0;
                                let n = ((a2) as *const u32).read_unaligned().min(4);
                                for j in 0..n as usize {
                                    let src = ((a2 + 0x28 + 0x10 * j) as *const u32).read_unaligned();
                                    let e = types.entry(src >> 8).or_insert((0, String::new()));
                                    e.0 += 1;
                                    if e.1.len() < 120 {
                                        let _ = write!(e.1, " {}={src:#x}", table_name(id2));
                                    }
                                }
                            }
                            for (t, (n, ex)) in types {
                                let l = alloc::format!("SCAN source type {t:#x}: {n} bindings, e.g.{ex}");
                                k.log.line(&l);
                            }
                        }
                    }
                }
            }
        }


        // The per-frame step: if the game stopped calling it for a second, run it from here.
        let stalled = k.frame_driven && now.saturating_sub(k.last_frame_step) > 1000 && k.last_frame_step != 0;
        if !k.frame_driven || stalled {
            tick(k);
        }
        if now >= k.frame_report_at + 5000 {
            let fallback = hooks::FALLBACK_STEPS.swap(0, Ordering::Relaxed);
            let input = hooks::INPUT_STEPS.swap(0, Ordering::Relaxed);
            let pad = hooks::PAD_STEPS.swap(0, Ordering::Relaxed);
            let mut from = Vec::new();
            for (n, what) in [(input, "the input update"), (pad, "the pad update"), (fallback, "the camera / action reads")] {
                if n > 0 {
                    from.push(alloc::format!("{n} from {what}"));
                }
            }
            let l = alloc::format!(
                "FRAME {} per-frame steps in the last {} ms{}{}",
                k.frame_steps,
                now.saturating_sub(k.frame_report_at),
                if from.is_empty() { String::new() } else { alloc::format!(" ({})", from.join(", ")) },
                if stalled { " (stalled: running from the slow work)" } else { "" }
            );
            k.log.line(&l);
            k.frame_steps = 0;
            k.frame_report_at = now;
        }
        k.log.flush();
    }

    /// The game's own "the bindings changed" byte. Its control update sets it when it applies a
    /// binding change (0x141C82242) and clears it at the start of the next one (0x142232C80);
    /// while it is set, the registry of input listeners (prompts and the like, filed by the input
    /// sources of their actions) is filed again from the bindings (0x14097C340). A change of
    /// sources without it leaves a listener under its old sources: it isn't found there when it
    /// goes, and the game walks a dead object (0x140613B56).
    const LISTENERS_STALE: usize = 0x0AB7_B151;
    /// The registry's read of that byte (cmp byte [rip+..], 1): `host_pad = auto` needs it there.
    const LISTENERS_STALE_READ: (usize, [u8; 7]) = (0x0097_C37C, [0x80, 0x3D, 0xCE, 0xED, 0x1F, 0x0A, 0x01]);
    /// The mapper's routing-dirty byte (MARK_ROUTING_DIRTY sets it, the rebuild clears it).
    const ROUTING_DIRTY: usize = 0x0AB7_7B90 + 0x2787;
    /// Frames the byte is set for after a change of sources, at most.
    const RELISTEN_FRAMES: u8 = 30;

    /// Whether the registry of input listeners reads that byte where the supported build does.
    /// SAFETY: the game image is mapped at `base`.
    unsafe fn listeners_known(base: usize) -> bool {
        core::slice::from_raw_parts((base + LISTENERS_STALE_READ.0) as *const u8, 7) == LISTENERS_STALE_READ.1
    }

    /// The binding lists changed their sources: the game files its input listeners again, now and for as many frames as this says
    /// ([`Controls::relisten`]), at most until the routing is rebuilt.
    /// SAFETY: the game image is mapped at `base`, on the game's own thread.
    unsafe fn relisten(base: usize) -> u8 {
        if !listeners_known(base) {
            return 0;
        }
        ((base + LISTENERS_STALE) as *mut u8).write(1);
        RELISTEN_FRAMES
    }

    /// The per-frame step: keys, state, actions, mouse.
    fn tick(k: &mut Controls) {
        let base = host::hooks::game_base();
        if base == 0 {
            return;
        }
        let now = sys::now_ms();

        // Keys. The game's keyboard table has the keyboard (only while the game has focus);
        // mouse buttons come from Windows while the game's window is in front.
        if host::native::on() {
            native_mouse(k, now);
        }
        let focus = host::os::focused_window();
        let held_out = host::darner::held_out();
        let focused = focus.is_some();
        camera::set_focused(focused);
        if focused != k.was_focused || held_out != k.was_held_out {
            k.was_focused = focused;
            k.was_held_out = held_out;
            let _ = WHEEL.swap(0, Ordering::Relaxed);
            let _ = host::os::take_presses();
            camera::clear_pending();
            k.wheel_queue = 0;
            k.wheel_until = [0; 2];
            k.wheel_next = 0;
            k.ads_blend.reset();
            k.wheel_swallow = [false; 2];
            if !focused || held_out {
                if k.kb_dev < 32 && !k.virt_down.is_empty() {
                    // SAFETY: the game's own event queue function, with the attached keyboard's id.
                    unsafe {
                        for &c in &k.virt_down {
                            push_key(base, k.kb_dev, c, false);
                        }
                    }
                    k.virt_down.clear();
                }
                k.taps.clear();
                k.pad_taps.clear();
                k.key_taps.clear();
            }
        }
        crate::confine::poll_guarded_releases();
        if let Some(h) = focus.filter(|_| !host::native::on()) {
            hook_wheel(h);
            if k.cfg.mouse.camera != CameraMode::Off {
                camera::start_raw_input_thread();
            }
        }
        // Scroll notches become key presses one at a time: each press lasts wheel_ms, then the key
        // stays up for a gap before the next, and at most 2 notches wait (a fast spin is 1-2
        // steps, not a jump through the whole list).
        let wheel_pending = k.wheel_queue != 0 || now < k.wheel_until[0] || now < k.wheel_until[1];
        let wheel_sample = WHEEL.swap(0, Ordering::Relaxed);
        let (wheel_delta, mut wheel) = if focused && !held_out {
            ((wheel_sample >> 32) as i32, wheel_sample as i32)
        } else {
            (0, 0)
        };
        // Hovering a Settings slider/arrow and scrolling adjusts that control directly instead of
        // scrolling the whole Settings list away.
        if k.menu_on && crate::menu::on_slider() && wheel != 0 {
            k.lr_queue = (k.lr_queue + wheel).clamp(-10, 10);
            wheel = 0;
        }
        if wheel != 0 {
            if k.wheel_queue.signum() != wheel.signum() {
                k.wheel_queue = 0;
            }
            k.wheel_queue = (k.wheel_queue + wheel).clamp(-2, 2);
        }
        if k.wheel_queue != 0 && now >= k.wheel_next {
            let i = if k.wheel_queue > 0 { 0 } else { 1 };
            k.wheel_until[i] = now + k.cfg.wheel_ms;
            k.wheel_next = now + k.cfg.wheel_ms + k.cfg.wheel_gap_ms;
            k.wheel_queue -= k.wheel_queue.signum();
            // In a menu the notch moves the selection: the hover leaves it there until the mouse moves.
            if k.menu_on {
                crate::menu::wheel_moved();
            }
        }
        let mut table = host::keys::read_game_keyboard();
        if host::native::on() {
            for (code, down) in table.0.iter_mut().enumerate() {
                if crate::native_host::mouse_key(code as u32) {
                    *down = 0;
                }
            }
        }
        // Clicks shorter than the time between two steps: down for this step all the same.
        let presses = host::os::take_presses();
        let mut held: Vec<u16> = Vec::new();
        for &code in &k.keys {
            let down = match code {
                config::WHEEL_UP => now < k.wheel_until[0],
                config::WHEEL_DOWN => now < k.wheel_until[1],
                c if config::is_mouse_button(c) => focus.is_some() && crate::confine::key_down_or(c, c < 32 && presses >> c & 1 != 0),
                // Extended keys: also as the OS has them (some hosts give the game their scan codes
                // without the 0xE0, so the game's table has them as numpad keys).
                c @ (0x21..=0x28 | 0x2D | 0x2E) => {
                    let raw = table.0[usize::from(c)] & KEY_DOWN != 0 || (focus.is_some() && host::os::async_key_down(i32::from(c)));
                    crate::confine::key_allowed(c, raw)
                }
                // The same hosts put an arrow / navigation key in the game's table as its numpad
                // twin too (Right arrow = Num6): a numpad key counts only when the OS doesn't have
                // its twin down, or has the numpad key itself down.
                c @ (0x60..=0x69 | 0x6E) if focus.is_some() && crate::numpad_twin(c).is_some_and(|t| host::os::async_key_down(i32::from(t))) => {
                    let raw = table.0[usize::from(c)] & KEY_DOWN != 0 && host::os::async_key_down(i32::from(c));
                    crate::confine::key_allowed(c, raw)
                }
                c => crate::confine::key_allowed(c, table.0[usize::from(c)] & KEY_DOWN != 0),
            };
            if down {
                held.push(code);
            }
        }

        // The device in use (`host_pad = auto`, device.rs): the keyboard and mouse, until the host
        // writes pad input while they are quiet (a controller); then the controller, until a key,
        // a mouse button, a wheel notch or the mouse moving. The spare keys (F13-F24) are the
        // mod's own presses. Only where this step runs after the game's input update: the binding
        // lists then change between two updates, never inside one.
        let pad_seen = hooks::take_host_pad_seen();
        let host_presses = hooks::take_host_presses();
        let moved = camera::take_moved();
        let spare = |c: usize| (0x7C..=0x87).contains(&c);
        let keys_down = wheel != 0
            || held.iter().any(|&c| !spare(usize::from(c)))
            || table.0.iter().enumerate().any(|(c, &d)| d & KEY_DOWN != 0 && !spare(c));
        let auto = k.cfg.host_pad == config::HostPad::Auto;
        // SAFETY: the game image is mapped at `base`; seven bytes of its code.
        let auto_ok = k.installed.pad
            && k.installed.input
            && auto
            && unsafe { listeners_known(base) };
        if auto && !auto_ok && !k.auto_warned {
            k.auto_warned = true;
            k.log.line("DEVICE host_pad = auto needs the pad hooks, the input update hook and the supported build's listener registry, which are not all there: the host's pad is ignored");
        }
        let switched = if auto && auto_ok {
            k.device.step(now, keys_down, moved, pad_seen && focus.is_some() || host_presses)
        } else {
            k.device.reset()
        };
        let pad_mode = k.device.pad;
        if switched {
            k.log.line(if pad_mode {
                "DEVICE controller in use: the host's pad goes through, the native keys' actions are on their controller buttons"
            } else {
                "DEVICE keyboard and mouse in use: the host's pad is ignored, the native keys have their actions"
            });
            if pad_mode {
                k.toggled.clear();
                k.wheel_queue = 0;
            }
            runtime::set_pad_in_use(pad_mode);
            if pad_mode {
                k.log.line(if runtime::pad_is_playstation() {
                    "DEVICE a PlayStation controller is connected: prompts show its buttons"
                } else {
                    "DEVICE no PlayStation controller found: prompts keep the game's Xbox buttons"
                });
            }
            // The slow work changes the lists: now, in this frame.
            runtime::slow_now();
        }
        if pad_mode {
            held.clear();
        }
        // The lists changed their sources: the game files its input listeners again, in every
        // frame until the routing is rebuilt (the slow work set the byte for this one).
        if k.relisten != 0 {
            // SAFETY: bytes of the supported image (LISTENERS_STALE_READ matched before any change).
            unsafe {
                ((base + LISTENERS_STALE) as *mut u8).write(1);
                k.relisten = crate::device::relisten_left(k.relisten, ((base + ROUTING_DIRTY) as *const u8).read() != 0);
            }
        }

        // State.
        // SAFETY: the supported image is mapped at `base`; plain reads of the game's player data.
        let (own_pad, in_vehicle, driver, kind) = unsafe { play_state(base) };
        let screen = crate::menu::screen_flags(base);
        let state = state_name(&k.cfg, own_pad && screen == [false; 2], in_vehicle, driver, kind);
        if own_pad && screen != k.screen {
            k.log.line(&alloc::format!("SCREEN over the game: its own {}, a dialog {}", screen[0], screen[1]));
        }
        k.screen = screen;
        // The trigger pressure note, once per load into the world.
        // SAFETY: as above.
        let world = unsafe { !((base + LOCAL_PLAYER) as *const *const u8).read().is_null() };
        if world != k.world {
            k.world = world;
            k.log.line(if world { "WORLD loaded: there is a player character" } else { "WORLD gone (loading)" });
        }
        let vodka_due = k.vodka_note.as_mut().is_some_and(|n| n.due(world, state != "menu", now));
        if let (true, Some(note)) = (vodka_due, k.vodka_note.as_mut()) {
            // SAFETY: as for the pressure note below.
            match unsafe { crate::toast::post(base, crate::vodka::RESTART_NOTE) } {
                Ok(true) => {
                    note.done();
                    k.note_until = now + crate::toast::SHOW_MS;
                    k.log.line(&alloc::format!("TOAST shown: {}", crate::vodka::RESTART_NOTE));
                }
                Ok(false) => {}
                Err(e) => {
                    note.done();
                    k.log.line(&alloc::format!("TOAST not shown: {e}"));
                }
            }
        }
        if now >= k.note_until && k.pressure_note.due(world, state != "menu", now) && k.cfg.pressure_note {
            if let Some(key) = k.cfg.pressure_key {
                let text = crate::toast::text(&config::key_name(key));
                // SAFETY: the supported image is mapped at `base`; this is the per-frame step.
                match unsafe { crate::toast::post(base, &text) } {
                    Ok(true) => {
                        k.pressure_note.done();
                        k.log.line(&alloc::format!("TOAST shown: {text}"));
                    }
                    Ok(false) => {}
                    Err(e) => {
                        k.pressure_note.done();
                        k.log.line(&alloc::format!("TOAST not shown: {e}"));
                    }
                }
            }
        }
        if let Some(prev) = crate::meter::reset_throttle_on_vehicle_transition(
            &mut k.throttle,
            &mut k.throttle_session,
            &mut k.was_in_vehicle,
            k.kind,
            in_vehicle,
            kind,
        ) {
            k.log.line(&alloc::format!(
                "PRESSURE vehicle transition: throttle reset from {}% to 100%",
                (prev * 100.0 + 0.5) as i32
            ));
        }
        let menu_changed = (state == "menu") != (k.state == "menu");
        if state != k.state || (in_vehicle && kind != k.kind) {
            let l = alloc::format!("STATE {state}{}", if in_vehicle { alloc::format!(" (kind {kind})") } else { String::new() });
            k.log.line(&l);
            k.state = state;
            k.kind = kind;
            if !k.toggled.is_empty() {
                k.toggled.clear();
                k.log.line("TOGGLE all off (state changed)");
            }
            k.tap_hold.clear();
        }
        // The world map (worldmap.rs): movement keys pan it, the wheel zooms it, a left-button drag pans
        // it (with flick inertia and RMB mid-drag cancel); a left click without a drag does what [menu]
        // says (accept: a waypoint). The map camera may still be running behind the pause stats page.
        let watch_tabs = state == "menu" && focus.is_some() && !pad_mode;
        hooks::learn::set_tracking(hooks::learn::PAUSE_READS, watch_tabs);
        let pause_tab = watch_tabs && crate::pause_scroll::active(hooks::learn::read_within);
        let on_map = state == "menu" && !pause_tab && k.installed_map && crate::worldmap::open(now, 300);
        if wheel_pending && (menu_changed || on_map != k.map_open || pause_tab != k.pause_tab) {
            let fresh = if focus.is_some() && !pad_mode { wheel } else { 0 };
            crate::discard_old_wheel(fresh, &mut held, &mut k.wheel_queue, &mut k.wheel_until, &mut k.wheel_next);
        }
        k.pause_tab = pause_tab;
        let mut map_click: Option<u16> = None;
        let map_dt = if on_map && k.map_open { now.saturating_sub(k.map_step_ms).min(100) } else { 0 };
        let map_cursor_now = if on_map {
            focus
                .and_then(host::os::cursor_in_client)
                .filter(|&(_, _, showing)| showing && !host::os::cursor_pinned())
                .map(|(x, y, _)| (x, y))
        } else {
            None
        };
        if on_map && !k.map_open {
            crate::worldmap::reset_cursor();
            k.map_momentum.stop();
            k.map_cursor_moved = false;
            if let Some((x, y)) = map_cursor_now {
                crate::worldmap::cursor_to(x, y, false);
                k.map_last_pos = Some((x, y));
            }
            k.log.line("MAP open: the mouse moves the map's cursor, a left drag pans, the wheel zooms");
        }
        let mut map_wheel_delta = 0i32;
        if on_map {
            k.map_step_ms = now;
            let (x, y) = crate::worldmap::take_pan(&mut held, k.map_pan_keys);
            if (x, y) == (0, 0) || focus.is_none() {
                k.map_pan_run = None;
            } else {
                k.map_momentum.stop();
                let start = k.map_pan_run.filter(|&(old_x, old_y, _)| (old_x, old_y) == (x, y)).map_or(now, |(_, _, start)| start);
                k.map_pan_run = Some((x, y, start));
                if map_dt != 0 {
                    let (dx, dy) = crate::worldmap::keyboard_pan_step(x, y, now.saturating_sub(start), map_dt, k.cfg.map_pan_speed);
                    crate::worldmap::pan(dx, dy);
                }
            }
            // The wheel's own scroll (120 a notch), applied right after cursor sync below so
            // same-frame move + scroll pivots around the exact new cursor position.
            if wheel_delta != 0 && focus.is_some() {
                k.map_momentum.stop();
                map_wheel_delta = wheel_delta;
            }
            // RMB mid-drag cancel: cleanly cancels an active drag without closing the map.
            if k.map_rmb_swallow {
                if !held.contains(&0x02) {
                    k.map_rmb_swallow = false;
                } else {
                    held.retain(|&c| c != 0x02);
                }
            }
            if k.map_dragging && held.contains(&0x02) {
                k.map_dragging = false;
                k.map_cancelled = true;
                k.map_rmb_swallow = true;
                k.map_momentum.stop();
                held.retain(|&c| c != 0x02);
                k.log.line("MAP drag cancelled by right click");
            }
            let button = held.contains(&0x01);
            if button && !k.map_button {
                k.map_moved = 0;
                k.map_dragging = false;
                k.map_cancelled = false;
                k.map_anchor = map_cursor_now;
                k.map_last_pos = map_cursor_now;
                k.map_momentum.stop();
            }
            if !button && k.map_button {
                if k.map_dragging {
                    k.map_momentum.release(now);
                } else if !k.map_cancelled {
                    map_click = Some(0x01);
                }
                k.map_dragging = false;
                k.map_cancelled = false;
                k.map_anchor = None;
                k.map_last_pos = None;
            }
            if !button && map_dt != 0 {
                if let Some((gx, gy)) = k.map_momentum.step(map_dt) {
                    let (px, py) = crate::worldmap::momentum_pan_pixels(gx, gy, k.cfg.map_drag_invert);
                    crate::worldmap::pan(px, py);
                }
            }
            k.map_button = button;
            held.retain(|&c| c != 0x01);
        } else if k.map_open {
            k.map_pan_run = None;
            crate::worldmap::clear();
            k.map_button = false;
            k.map_dragging = false;
            k.map_anchor = None;
            k.map_last_pos = None;
            k.map_cancelled = false;
            k.map_rmb_swallow = false;
            k.map_cursor_moved = false;
            k.map_momentum.stop();
        }
        k.map_open = on_map;
        // Lockpick minigames (slim jim, hotwire, snap gun): open while the game reads their stick
        // actions (hooks.rs minigame_seen). The mouse is then a stick of its own: moved by the
        // mouse, held where it is left, inside the stick's circle; it drives the right-stick
        // actions (LOCKPICK_RIGHT_*, LOCKPICK_SINGLE_STICK_*) as their values, natively. The snap gun's
        // one stick (SNAPGUN_*) is the mouse too: it wants a direction at full tilt, finer than WASD.
        const MG: [&str; 8] = [
            "LOCKPICK_LEFT_LR", "LOCKPICK_LEFT_UD", "LOCKPICK_RIGHT_LR", "LOCKPICK_RIGHT_UD",
            "LOCKPICK_SINGLE_STICK_LR", "LOCKPICK_SINGLE_STICK_UD", "SNAPGUN_LR", "SNAPGUN_UD",
        ];
        let mg_ids: Vec<Option<usize>> = MG.iter().map(|n| k.action_id(n)).collect();
        for (slot, id) in hooks::MINIGAME_STATES.iter().zip(&mg_ids) {
            // SAFETY: as for play_state; reads only.
            let st = id.and_then(|id| unsafe { hooks::action_state(base, id) }).unwrap_or(0);
            slot.store(st, Ordering::Relaxed);
        }
        let seen = hooks::MINIGAME_FRAME.load(Ordering::Relaxed);
        let frame = hooks::learn::frame();
        for (slot, axis) in hooks::MEDITATION_STATES.iter().zip(crate::meditation::AXES) {
            let ptr = if state == "foot" { unsafe { hooks::action_state(base, axis) }.unwrap_or(0) } else { 0 };
            slot.store(ptr, Ordering::Relaxed);
        }
        let axis_frame = hooks::MEDITATION_FRAME.load(Ordering::Relaxed);
        let meditation = state == "foot" && runtime::MEDITATION_GAUGES.lock().active(
            frame, k.meditation, axis_frame != 0 && frame.wrapping_sub(axis_frame) <= 6,
        );
        if meditation != k.meditation {
            k.meditation = meditation;
            k.mg_ptr = (0.0, 0.0);
            k.med_mouse.reset();
            k.med_keys.reset();
            let _ = camera::take();
            k.log.line(if meditation { "MEDITATION balancing: spring-return mouse right stick + ramped WASD left stick" } else { "MEDITATION balancing ended" });
        }
        let lockpick = !meditation && seen != 0 && frame.wrapping_sub(seen) <= 6;
        let minigame = meditation || lockpick;
        if lockpick != k.mg_was {
            k.mg_was = lockpick;
            k.mg_ptr = (0.0, 0.0);
            let l = alloc::format!("MINIGAME {} ({state})", if lockpick { "open: mouse = right stick, WASD = left stick ([minigame] keys too)" } else { "closed" });
            k.log.line(&l);
        }
        // The camera cable at the safe (cable.rs): looked for while the game reads its push / pull.
        // SAFETY: as for play_state; reads only.
        hooks::CABLE_STATE.store(unsafe { hooks::action_state(base, crate::cable::MOVE) }.unwrap_or(0), Ordering::Relaxed);
        let seen = hooks::CABLE_FRAME.load(Ordering::Relaxed);
        let cable_watch = seen != 0 && state == "foot" && hooks::learn::frame().wrapping_sub(seen) <= 20;
        hooks::learn::set_tracking(hooks::learn::CABLE_READS, cable_watch);
        if !cable_watch {
            k.cable_watch_ms = 0;
        } else if k.cable_watch_ms == 0 {
            k.cable_watch_ms = now;
        }
        let cable = cable_watch && !minigame && now.saturating_sub(k.cable_watch_ms) >= DRILL_WATCH_MS
            && crate::cable::guiding(hooks::learn::read_recently);
        if cable != k.cable {
            k.cable = cable;
            k.cable_stick = Default::default();
            k.log.line(if cable { "CABLE guided: the mouse sideways = LOOK_LR" } else { "CABLE no longer guided" });
        }
        let cable_dt = now.saturating_sub(core::mem::replace(&mut k.cable_ms, now));
        // The pool table's modes and mini-golf (pool.rs), looked for while on foot.
        // SAFETY: as for play_state; reads only.
        hooks::POOL_STATE.store(unsafe { hooks::action_state(base, crate::pool::AIM_LR) }.unwrap_or(0), Ordering::Relaxed);
        let seen = hooks::POOL_FRAME.load(Ordering::Relaxed);
        let pool_watch = seen != 0 && state == "foot" && hooks::learn::frame().wrapping_sub(seen) <= 20;
        let golf_watch = state == "foot" && !minigame && !on_map && !k.fishing_active && !k.gym_on && focus.is_some() && !pad_mode;
        hooks::learn::set_tracking(hooks::learn::POOL_READS, pool_watch || golf_watch);
        if !pool_watch {
            k.pool_watch_ms = 0;
        } else if k.pool_watch_ms == 0 {
            k.pool_watch_ms = now;
        }
        let pool_told = pool_watch && now.saturating_sub(k.pool_watch_ms) >= POOL_WATCH_MS;
        let pool_ball = pool_told && k.cfg.has_section("pool_ball") && crate::pool::placing(hooks::learn::read_within);
        let pool_shot = pool_told && crate::pool::shot(hooks::learn::read_within);
        let pool_cue = pool_told && crate::pool::adjusting(hooks::learn::read_within);
        let golf_on = golf_watch && !pool_told && crate::pool::golf_active(hooks::learn::read_within);
        let pool_dt = now.saturating_sub(core::mem::replace(&mut k.pool_ms, now));
        if pool_ball != k.pool_ball {
            k.pool_ball = pool_ball;
            k.log.line(if pool_ball { "POOL placing the cue ball: WASD move it ([pool_ball])" } else { "POOL no longer placing the cue ball" });
        }
        if pool_cue != k.pool_cue {
            k.pool_cue = pool_cue;
            k.pool_stick = Default::default();
            k.log.line(if pool_cue { "POOL adjusting the cue: the mouse moves the point it hits ([pool_cue])" } else { "POOL no longer adjusting the cue" });
        }
        if golf_on != k.golf_on {
            k.golf_on = golf_on;
            k.golf_putt.reset();
            k.log.line(if golf_on { "GOLF putt: LMB auto-swings or flick forward to putt" } else { "GOLF ended" });
        }
        // A firearm in the right hand (weapons.rs): read every tick on foot, so holstering and the
        // game's own equips count. An item not among the carried weapons yet reads them again.
        let mut gun = false;
        if k.weapons_ok && state == "foot" && base != 0 {
            let raw = crate::weapons::in_hand(base);
            if raw != k.hand_raw {
                k.hand_raw = raw;
                let what = raw.flatten().map_or_else(|| String::from("empty"), |g| alloc::format!("{} (gun: {:?})", k.slots.describe(g), k.slots.firearm(g)));
                let l = alloc::format!("HAND right hand: {} | loadout: {}", if raw.is_none() { String::from("unreadable") } else { what }, crate::weapons::loadout_line(base));
                k.log.line(&l);
                // Each weapon's memory once, for finding what marks a gun.
                if let Some(g) = raw.flatten() {
                    if k.cfg.log && !k.hand_dumped.contains(&g) {
                        k.hand_dumped.push(g);
                        let mut rows = Vec::new();
                        crate::weapons::item_dump(base, g, &mut rows);
                        for r in rows {
                            k.log.line(&alloc::format!("HANDDUMP {r}"));
                        }
                    }
                }
            }
            match raw {
                Some(Some(g)) => {
                    if k.hand.map(|h| h.0) != Some(g) {
                        let mut f = k.slots.firearm(g);
                        if f.is_none() && now.saturating_sub(k.slots.synced_ms) >= 250 {
                            if let Some(l) = k.slots.sync(base, now) {
                                k.log.line(&l);
                            }
                            f = k.slots.firearm(g);
                        }
                        if let Some(f) = f {
                            k.hand = Some((g, f));
                        }
                    }
                    gun = k.hand.is_some_and(|h| h.0 == g && h.1);
                }
                Some(None) => k.hand = None,
                None => gun = k.hand.is_some_and(|h| h.1),
            }
        }
        if pool_shot != k.pool_shot {
            k.pool_shot = pool_shot;
            k.pool_shot_ctrl.reset();
            k.log.line(if pool_shot { "POOL shot: rate aim + hybrid LMB stroke + spin tip" } else { "POOL shot over: the mouse turns the camera" });
        }
        // Menus (not the map): the pointer moves the focus (menu.rs). A left click only goes through
        // over something the pointer can focus (as the pointer last found it).
        let menu_here = k.menu_ok && k.cfg.mouse.menu_hover && state == "menu" && !on_map && focus.is_some() && !pad_mode;
        if menu_here && k.menu_on && held.iter().any(|&c| matches!(c, 0x25..=0x28 | 0x57 | 0x41 | 0x53 | 0x44) && !k.down.get(&c).copied().unwrap_or(false)) {
            crate::menu::clear_focus_cache();
        }
        crate::menu::set_button(menu_here && k.menu_on && held.contains(&0x01));
        // Settings `<` / `>`, slider bars and the scrollbar take the left button instead of accept.
        let on_control = menu_here && k.menu_on && crate::menu::on_control();
        if on_control || (menu_here && k.menu_on && k.cfg.mouse.menu_click_on_item && !crate::menu::click_allowed()) {
            held.retain(|&c| c != 0x01);
        }
        // Their left / right steps: the native Left / Right keys, one press at a time.
        if menu_here && k.menu_on {
            k.lr_queue = (k.lr_queue + crate::menu::take_lr()).clamp(-10, 10);
        } else {
            k.lr_queue = 0;
        }
        if k.lr_queue != 0 && now >= k.lr_next {
            if let Some(code) = config::key_code(if k.lr_queue > 0 { "Right" } else { "Left" }) {
                k.key_taps.push((code, now, now + LR_HOLD_MS));
            }
            k.lr_next = now + LR_HOLD_MS + LR_GAP_MS;
            k.lr_queue -= k.lr_queue.signum();
        }
        let phone_sensitivity = k.cfg.mouse.phone_navigation_sensitivity;
        let phone_was = k.phone_browsed;
        // Always detect the open phone HUD so mouse clicks/scroll work and stray gunfire is
        // suppressed even with default `phone_navigation_sensitivity = 0` (relative mouse-flick
        // D-pad steering remains opt-in via `phone_navigation_sensitivity > 0`).
        if focus.is_none() || !own_pad || minigame || pad_mode {
            k.phone_on = false;
            k.phone_scan_at = 0;
        } else if now >= k.phone_scan_at {
            k.phone_on = crate::phone_hud::visible(base);
            k.phone_scan_at = now + 50;
        }
        // In a call the phone only shows: the mouse stays the camera's.
        hooks::learn::set_tracking(hooks::learn::PHONE_READS, k.phone_on);
        let call = k.phone_call.step(now, k.phone_on, hooks::learn::read_within);
        if call != k.phone_call_on {
            k.phone_call_on = call;
            k.log.line(if call { "PHONE in a call: the mouse is the camera's" } else { "PHONE call over" });
        }
        let phone_here = k.phone_on && !call;
        k.phone_browsed = phone_here;
        // A click that started the call (or put the phone away) is no attack: its button counts
        // again once let go.
        for (down, code) in k.phone_buttons.iter_mut().zip([0x01, 0x02]) {
            *down = held.contains(&code) && (phone_here || *down);
            if *down && !phone_here {
                held.retain(|&c| c != code);
            }
        }
        let shop_ready = focus.is_some() && matches!(state, "foot" | "car") && !minigame && !phone_here;
        let prev_tab = k.shop_prev_key;
        let q_pressed = held.contains(&prev_tab) && !k.down.get(&prev_tab).copied().unwrap_or(false);
        let shop_accept_active = || !action_active(base, 0x29E) // FEED_MESSAGE_ACCEPT is a separate dialog.
            && (action_active(base, 0x1A9) || action_active(base, 0x18C)); // GAME_MENU_ACCEPT / FRONTEND_ACCEPT
        if !shop_ready {
            k.shop_hints = (false, false);
            k.shop_throttle_key = None;
            k.shop_scan_at = 0;
        } else if q_pressed || now >= k.shop_scan_at {
            let open = crate::menu::shop_open(base);
            k.shop_throttle_key = if open && state == "car" && (action_active(base, 0x0A5) || action_active(base, 0x125)) {
                k.cfg.menu_extra_alias() // VEH_ACCELERATE / VEH_CAR_ACCELERATE asked for
            } else {
                None
            };
            k.shop_hints = if open {
                (
                    action_active(base, 0x1B1) || action_active(base, 0x1C5), // GAME_MENU_TAB_LEFT[_ALT]
                    shop_accept_active(),
                )
            } else {
                (false, false)
            };
            k.shop_scan_at = now + 80;
        }
        let (shop_tabs, shop_accept) = k.shop_hints;
        let rev_key = k.shop_throttle_key.filter(|_| state == "car" && (shop_tabs || shop_accept));
        runtime::set_shop_hints(shop_tabs, shop_accept, rev_key);
        // Consume the rev key here so a rev does not also open the wheel or press its menu target.
        let rev = rev_key.is_some_and(|key| held.contains(&key));
        if let Some(key) = rev_key {
            held.retain(|&code| code != key);
        }
        if shop_tabs {
            // In this shop context Q reaches the old Tab binding.
            held.retain(|&code| code != 0x09);
        }
        let picker_ready = world && state == "foot" && shop_ready && !shop_accept
            && !held.contains(&0xA2); // Left Ctrl cancels by default.
        if !picker_ready {
            k.picker_open = false;
            k.picker_scan_at = 0;
        } else if now >= k.picker_scan_at {
            k.picker_open = picker_is_active(base);
            k.picker_scan_at = now + 80;
        }
        let phone_click = held.contains(&0x01);
        if !phone_here {
            k.phone_accept_until = 0;
        } else if phone_was && phone_click && !k.phone_click_down {
            k.phone_accept_until = now + k.cfg.tap_ms;
        }
        k.phone_click_down = phone_click;
        let phone_takes_cam = crate::phone_takes_camera(phone_here, phone_sensitivity);
        let phone_motion = if phone_takes_cam {
            camera::NATIVE_ON.store(false, Ordering::Release);
            Some(camera::take())
        } else {
            if phone_was && phone_sensitivity > 0.0 {
                k.phone_navigation = Default::default();
                let _ = camera::take();
            }
            None
        };
        let phone_nav_key = phone_motion.and_then(|(dx, dy)| {
            let other_input = held.iter().any(|&code| matches!(code,
                0x01 | 0x02 | 0x0D | 0x25..=0x28 | 0xA2 | config::WHEEL_UP | config::WHEEL_DOWN));
            k.phone_navigation.update(now, dx, dy, phone_sensitivity, !phone_was || other_input)
        });
        let phone_menu = phone_here.then(|| k.cfg.chain("menu", false));
        // Reuse only the phone menu's mouse controls. Their gameplay bindings would fire
        // or change weapons behind the phone.
        let phone_mouse = |code| matches!(code, 0x01 | 0x02 | config::WHEEL_UP | config::WHEEL_DOWN);
        let hook_pressed = held.contains(&0x01) && !k.down.get(&0x01).copied().unwrap_or(false);
        let fishing_axes = if focus.is_some() && state == "foot" && !on_map && !minigame
            && !phone_here && !k.picker_open && !shop_tabs && !shop_accept
            && !crate::menu::system_paused(base)
        {
            if wheel_delta != 0 || hook_pressed
                || (now >= k.fishing_probe_at && (k.fishing_active || held.contains(&0x02)))
            {
                k.fishing_active = has_fishing_binding(base, crate::fishing::REEL_HORIZONTAL)
                    && has_fishing_binding(base, crate::fishing::REEL_VERTICAL);
                k.fishing_probe_at = now + 80;
            }
            if k.fishing_active {
                // Consume both the raw detent and its queued synthetic scroll key.
                held.retain(|&code| !matches!(code, config::WHEEL_UP | config::WHEEL_DOWN));
                k.wheel_queue = 0;
                k.wheel_until = [0; 2];
                k.wheel_next = 0;
                let reads = crate::fishing::FishingReads::from_recent(hooks::learn::read_recently);
                let automatic = k.fishing_phase.update(now, reads, hook_pressed);
                if automatic != k.fishing_fast {
                    k.log.line(if automatic {
                        "FISHING phase: hooked, automatic 90 deg/detent"
                    } else {
                        "FISHING phase: cast, automatic 30 deg/detent"
                    });
                    k.fishing_fast = automatic;
                }
                let faster = automatic || host::os::async_key_down(0xA4); // Left Alt override
                k.fishing_wheel.update(now, wheel_delta, faster)
            } else {
                None
            }
        } else {
            k.fishing_active = false;
            None
        };
        hooks::learn::set_tracking(hooks::learn::FISHING_READS, k.fishing_active);
        if !k.fishing_active {
            k.fishing_wheel = crate::fishing::FishingWheel::default();
            k.fishing_phase = crate::fishing::FishingPhase::default();
            if k.fishing_fast {
                k.log.line("FISHING phase: left fishing, automatic 30 deg/detent");
                k.fishing_fast = false;
            }
        }
        let aim = k.cfg.aim_key.is_some_and(|a| held.contains(&a)) && !phone_here;
        // A car shop uses the same navigation as on foot, including the stick axes on WASD.
        let car_shop = state == "car" && (shop_tabs || shop_accept);
        let binding_state = if car_shop { "foot" } else { state };
        let mut chain = k.cfg.chain(binding_state, aim);
        // The viewfinder closes the phone HUD but still polls the flash binding (PR #283).
        let keyboard_live = focus.is_some() && world && !pad_mode;
        let camera_keys = keyboard_live && own_pad && !in_vehicle
            && binding_state == "foot" && !phone_here && !minigame;
        // SAFETY: as for play_state. The hooks only compare these addresses.
        let state_for = |id| unsafe { hooks::action_state(base, id) }.unwrap_or(0);
        hooks::SHUTTER_STATE.store(if camera_keys { state_for(crate::viewfinder::TAKE) } else { 0 }, Ordering::Relaxed);
        let watch_camera = camera_keys && crate::viewfinder::recent(
            hooks::learn::frame(), hooks::SHUTTER_FRAME.load(Ordering::Relaxed),
        );
        hooks::learn::set_tracking(hooks::learn::VIEWFINDER_READS, watch_camera);
        let viewfinder = watch_camera && crate::viewfinder::matches(hooks::learn::read_within);
        let flash = k.viewfinder.step(keyboard_live, viewfinder, &k.cfg, &chain, &held);
        if let Some(key) = flash.filter(|_| !viewfinder) {
            held.retain(|&c| c != key);
        }
        let blocked = if flash.is_some() { state_for(crate::viewfinder::HOLSTER) } else { 0 };
        let blocked_wheel = if crate::viewfinder::shares_wheel(&k.cfg, flash) { state_for(crate::viewfinder::WHEEL) } else { 0 };
        hooks::MUTED_WHEEL.store(blocked_wheel, Ordering::Relaxed);
        if hooks::MUTED_HOLSTER.load(Ordering::Relaxed) != blocked {
            hooks::MUTED_HOLSTER.store(blocked, Ordering::Relaxed);
            k.log.line(if blocked != 0 { "VIEWFINDER flash only" } else { "VIEWFINDER holster restored" });
        }
        // A key holding the weapon wheel (Tab = pad:LB): the [wheel] section first, no aim layer.
        let wheel_key = held.iter().any(|&c| {
            if flash == Some(c) { return false; }
            k.cfg.lookup(&chain, c).is_some_and(Config::holds_wheel)
                || k.cfg.keybind.iter().any(|(n, kc)| *kc == c && n == "OPEN_WHEEL_MENU")
        });
        if wheel_key {
            chain = k.cfg.with_wheel(k.cfg.chain(binding_state, false));
            k.wheel_key_ms = now;
        }
        runtime::set_wheel_open(wheel_key);
        let aim = aim && !wheel_key;
        // Home gym equipment (gym.rs): RMB anchor lift/lower + LMB taps A without opening LAlt meter.
        let gym_eligible = k.cfg.gym_mouse && keyboard_live && state == "foot" && !in_vehicle
            && !minigame && !phone_here && !on_map && !k.pressure_held && !k.rings.up
            && !k.fishing_active && !wheel_key && !pool_shot && !pool_ball && !pool_cue && !golf_on && !viewfinder;
        hooks::learn::set_tracking(hooks::learn::GYM_READS, gym_eligible);
        let gym_on = gym_eligible && crate::gym::active(hooks::learn::read_within);
        if gym_on != k.gym_on {
            k.gym_on = gym_on;
            k.gym.reset();
            k.log.line(if gym_on { "GYM mouse on: hold RMB + move up/down to lift/lower, LMB taps A" } else { "GYM mouse off" });
        }
        // `layer:` sections: from toggles that are on, then from held keys.
        let mut layers: Vec<String> = Vec::new();
        for (_, ts) in &k.toggled {
            for t in ts {
                if let What::Layer(n) = &t.what {
                    layers.push(n.clone());
                }
            }
        }
        // [melee]: on foot while no firearm is in hand (unarmed, a melee weapon, a throwable), behind
        // every other layer. Its left button adds the punches to the native one (which keeps
        // pressing); with a gun out the native left button only shoots. Suppressed while aiming a
        // throwable (67c78ac/580f277), in Snapmatic viewfinder (PR #283), in gym/golf, when both
        // Mouse1+Mouse2 are held (dual-trigger chores like Fix Steps PULL), or when
        // CONTEXT_LT/RT / SCRIPT_LT/RT are actively polled.
        let throws = aim && k.hand_raw.flatten().is_some_and(|g| k.slots.thrown(g));
        let melee_base = !viewfinder && !gym_on && !golf_on && state == "foot" && !gun && !throws
            && !wheel_key && !phone_here && k.cfg.has_section("melee");
        hooks::learn::set_tracking(hooks::learn::CONTEXT_TRIGGER_READS, melee_base);
        let context_trigger_polled = melee_base
            && crate::CONTEXT_TRIGGER_IDS.iter().any(|&id| hooks::learn::read_within(id, 4));
        let melee_suppressed = crate::suppress_unarmed_melee(
            held.contains(&0x01),
            held.contains(&0x02),
            context_trigger_polled,
        );
        if melee_base != k.melee {
            k.melee = melee_base;
            k.log.line(if melee_base {
                "MELEE no firearm in hand: [melee] in front (left click punches / swings)"
            } else if throws {
                "MELEE something to throw is aimed: left click only throws"
            } else {
                "MELEE firearm in hand: left click only shoots"
            });
        }
        if melee_base && !melee_suppressed {
            layers.insert(0, String::from("melee"));
        }
        // The world map, the lockpick minigames and the cue ball have sections of their own, as layers.
        for (on, n) in [(on_map, "map"), (lockpick, "minigame"), (pool_ball, "pool_ball"), (pool_cue, "pool_cue")] {
            if on && k.cfg.has_section(n) && !layers.iter().any(|l| l == n) {
                layers.push(String::from(n));
            }
        }
        for n in &layers {
            chain = k.cfg.with_layer(chain, n);
        }
        // E doesn't open [talk] while the game already has a mouse button that it binds: that would
        // let go of the button. In a taxi, the right mouse button held shows the driver's options and
        // E held with it skips the ride (#43).
        k.talk_shut.retain(|c| held.contains(c));
        for &c in &held {
            if k.down.get(&c).copied().unwrap_or(false) || k.talk_shut.contains(&c) {
                continue;
            }
            if let Some(b) = k.cfg.talk_takes(&chain, c, &k.virt_down) {
                k.talk_shut.push(c);
                k.log.line(&alloc::format!("TALK not opened by {}: {} is already held", config::key_name(c), config::key_name(b)));
            }
        }
        // Held keys' layers, looked up with the toggled ones in front (a layer's key can name
        // another layer, e.g. [radio] Mouse2 = layer:radio_tabs).
        let layer_keys: Vec<u16> = held.iter().copied().filter(|&c| !(phone_here && phone_mouse(c)) && !k.talk_shut.contains(&c)).collect();
        let (with_held, held_layers) = k.cfg.with_held_layers(chain, &layers, &layer_keys);
        chain = with_held;
        layers.extend(held_layers);
        // The radio menu's episode list has a section of its own (radiomenu.rs).
        let radio = layers.iter().any(|n| n == "radio");
        hooks::learn::set_tracking(hooks::learn::RADIO_READS, radio);
        // Scroll notches still waiting when the menu closes were for the menu: they don't switch
        // weapons after it.
        if core::mem::replace(&mut k.radio_was, radio) && !radio {
            held.retain(|&code| !matches!(code, config::WHEEL_UP | config::WHEEL_DOWN));
            k.wheel_queue = 0;
            k.wheel_until = [0; 2];
            k.wheel_next = 0;
        }
        let episodes = radio && k.cfg.has_section("radio_episodes") && crate::radiomenu::episodes_open(hooks::learn::read_recently);
        if episodes {
            chain = k.cfg.with_layer(chain, "radio_episodes");
            layers.push(String::from("radio_episodes"));
        }
        runtime::set_layers(&layers);
        let frame = hooks::learn::next_frame();
        if k.learn_map_state != state {
            k.learn_map_state = state;
            let mut map = Vec::with_capacity(hooks::ACTIONS);
            for id in 0..hooks::ACTIONS {
                // SAFETY: as for play_state.
                if let Some(st) = unsafe { hooks::action_state(base, id) } {
                    map.push((st, id));
                }
            }
            map.sort_unstable();
            hooks::learn::set_map(&map);
            k.learn_map = map;
        }
        let layer_names: String = layers.iter().map(|n| alloc::format!("+{n}")).collect();
        let layer = if wheel_key { String::from("+wheel") } else if aim { String::from("+aim") } else { layer_names };

        // Add up what the held keys drive.
        let mut values: BTreeMap<usize, f32> = BTreeMap::new();
        if pause_tab && !minigame && !phone_here {
            if let Some(value) = crate::pause_scroll::axis(&k.cfg, &chain, &held) {
                values.insert(crate::pause_scroll::RIGHT_Y, value);
            }
        }
        if rev {
            values.insert(0x0A5, k.throttle); // VEH_ACCELERATE
            values.insert(0x125, k.throttle); // VEH_CAR_ACCELERATE
        }
        let mut buttons = 0u32;
        let (mut lt, mut rt) = (0.0f32, 0.0f32);
        let mut stick: Option<(f32, f32)> = None;
        // `pad:RS_*`: the right stick, from keys (it wins over the mouse's use of it).
        let rstick: core::cell::Cell<Option<(f32, f32)>> = core::cell::Cell::new(None);
        let pad = |p: Pad, buttons: &mut u32, lt: &mut f32, rt: &mut f32, stick: &mut Option<(f32, f32)>| match p {
            Pad::RightStick(x, y) => {
                let (sx, sy) = rstick.get().unwrap_or((0.0, 0.0));
                rstick.set(Some(((sx + x).clamp(-1.0, 1.0), (sy + y).clamp(-1.0, 1.0))));
            }
            Pad::Button(i) => *buttons |= 1 << i,
            Pad::LeftTrigger => *lt = 1.0,
            Pad::RightTrigger => *rt = 1.0,
            Pad::LeftStick(x, y) => {
                let (sx, sy) = stick.unwrap_or((0.0, 0.0));
                *stick = Some(((sx + x).clamp(-1.0, 1.0), (sy + y).clamp(-1.0, 1.0)));
            }
        };
        // `*level` values: the throttle level (config::LEVEL).
        let throttle = k.throttle;
        let level = |v: f32| if v == config::LEVEL { throttle } else { v };
        let mut level_step = 0.0f32;
        let mut new_presses: Vec<(u16, Vec<Target>)> = Vec::new();
        // Keys the mod presses in the game's input queue this tick.
        let mut virt: Vec<u16> = phone_nav_key.into_iter().collect();
        let mut weapon_ops: Vec<config::WeaponOp> = Vec::new();
        if shop_tabs && held.contains(&k.shop_prev_key) {
            virt.push(0x7C); // The native previous-tab slot (F13).
        }
        if let Some(menu) = phone_menu.as_deref() {
            for code in [0x01, 0x02, config::WHEEL_UP, config::WHEEL_DOWN] {
                let active = if code == 0x01 { now < k.phone_accept_until } else { phone_was && held.contains(&code) };
                if active {
                    virt.extend(k.cfg.lookup(menu, code).unwrap_or_default().iter().filter_map(|target| {
                        if let What::Key(key) = target.what { Some(key) } else { None }
                    }));
                }
            }
        }
        // The wheel on a scope's zoom keys: one press for as long as it turns (scope.rs), not the
        // queued notches; none of those are left to switch weapons when the aim ends.
        let passenger = state == "passenger" && kind == 5 && focus.is_some()
            && !phone_here && !minigame && !wheel_key && layers.is_empty();
        hooks::learn::set_tracking(hooks::learn::BINOCULAR_READS, passenger);
        let mut zoom_keys = [config::WHEEL_UP, config::WHEEL_DOWN].map(|code| {
            k.cfg.lookup(&chain, code)?.iter().find_map(|t| match t.what {
                What::Key(c) if k.cfg.keybind.iter().any(|(a, kc)| *kc == c && crate::scope::is_zoom(a)) => Some(c),
                _ => None,
            })
        });
        if passenger && zoom_keys == [None, None] {
            if let Some(keys) = crate::scope::binocular_keys(&k.cfg, &chain, hooks::learn::read_within) {
                zoom_keys = keys.map(Some);
            }
        }
        let mut zooming = None;
        if let ([Some(zoom_in), Some(zoom_out)], false) = (zoom_keys, phone_here) {
            held.retain(|&code| !matches!(code, config::WHEEL_UP | config::WHEEL_DOWN));
            k.wheel_queue = 0;
            k.wheel_until = [0; 2];
            k.wheel_next = 0;
            let delta = if focus.is_some() { wheel_delta } else { 0 };
            if let Some(inward) = k.scope_zoom.step(now, delta, k.cfg.wheel_ms) {
                zooming = Some(inward);
                if k.scope_zooming != zooming {
                    // The wheel line's `tap:key:` targets: once per spin, not per notch ([aim]
                    // WheelUp's aim down the sight). The zoom waits until they are let go: the
                    // game doesn't take aim down the sight while the zoom key is down.
                    let code = if inward { config::WHEEL_UP } else { config::WHEEL_DOWN };
                    let mut tapped = String::new();
                    for t in k.cfg.lookup(&chain, code).unwrap_or_default() {
                        if let (What::Key(c), true) = (&t.what, t.tap) {
                            k.key_taps.push((*c, now, now + k.cfg.tap_ms));
                            tapped.push_str(" + tap ");
                            tapped.push_str(&config::key_name(*c));
                        }
                    }
                    if !tapped.is_empty() {
                        k.scope_zoom.delay(k.cfg.tap_ms);
                        k.zoom_after = now + k.cfg.tap_ms;
                    }
                    let l = alloc::format!("ZOOM {} (wheel){tapped}", if inward { "in" } else { "out" });
                    k.log.line(&l);
                }
                if now >= k.zoom_after {
                    virt.push(if inward { zoom_in } else { zoom_out });
                }
            }
        } else {
            k.scope_zoom = Default::default();
        }
        k.scope_zooming = zooming;
        for &code in &held {
            if phone_here && phone_mouse(code) {
                continue;
            }
            let Some(targets) = k.cfg.lookup(&chain, code) else { continue };
            let pressed = !k.down.get(&code).copied().unwrap_or(false);
            if pressed {
                new_presses.push((code, targets.to_vec()));
                if targets.iter().any(|t| t.toggle) {
                    if let Some(i) = k.toggled.iter().position(|(c, _)| *c == code) {
                        k.toggled.remove(i);
                        let l = alloc::format!("TOGGLE {} off", config::key_name(code));
                        k.log.line(&l);
                    } else {
                        k.toggled.push((code, targets.iter().filter(|t| t.toggle).cloned().collect()));
                        let l = alloc::format!("TOGGLE {} on", config::key_name(code));
                        k.log.line(&l);
                    }
                }
            }
            for t in targets {
                if t.toggle || t.short || t.hold {
                    continue;
                }
                let (on, off) = match t.window {
                    (0, 0) => (now, now + k.cfg.tap_ms),
                    (from, to) => (now + u64::from(from), now + u64::from(to)),
                };
                match (&t.what, t.tap) {
                    (What::Action(_, Some(id), v), false) => {
                        *values.entry(*id).or_insert(0.0) += level(*v);
                    }
                    (What::Action(_, Some(id), v), true) if pressed => k.taps.push((*id, level(*v), on, off)),
                    (What::Level(d), _) if pressed => level_step += *d,
                    (What::Pad(p), false) => pad(*p, &mut buttons, &mut lt, &mut rt, &mut stick),
                    (What::Pad(p), true) if pressed => k.pad_taps.push((*p, on, off)),
                    (What::Key(c), false) => virt.push(*c),
                    (What::Key(c), true) if pressed => k.key_taps.push((*c, on, off)),
                    (What::Weapon(op), _) if pressed => weapon_ops.push(*op),
                    _ => {}
                }
            }
        }
        for (_, ts) in &k.toggled {
            for t in ts {
                match &t.what {
                    What::Action(_, Some(id), v) => {
                        *values.entry(*id).or_insert(0.0) += level(*v);
                    }
                    What::Pad(p) => pad(*p, &mut buttons, &mut lt, &mut rt, &mut stick),
                    What::Key(c) => virt.push(*c),
                    _ => {}
                }
            }
        }
        let tap_hold_held: Vec<u16> = held.iter().copied().filter(|&c| !(phone_here && phone_mouse(c))).collect();
        let tap_hold_step = k.tap_hold.step(
            now,
            k.cfg.hold_ms,
            k.cfg.tap_ms,
            focus.is_some(),
            &tap_hold_held,
            |c| k.down.get(&c).copied().unwrap_or(false),
            |c| k.cfg.lookup(&chain, c),
        );
        for t in &tap_hold_step.held {
            match &t.what {
                What::Action(_, Some(id), v) => {
                    *values.entry(*id).or_insert(0.0) += level(*v);
                }
                What::Pad(p) => pad(*p, &mut buttons, &mut lt, &mut rt, &mut stick),
                What::Key(c) => virt.push(*c),
                _ => {}
            }
        }
        for (t, on, off) in tap_hold_step.fired {
            match t.what {
                What::Action(_, Some(id), v) => k.taps.push((id, level(v), on, off)),
                What::Pad(p) => k.pad_taps.push((p, on, off)),
                What::Key(c) => k.key_taps.push((c, on, off)),
                _ => {}
            }
        }
        // The wheel's weapon cycling stays out for half a second after the weapon wheel's key is let
        // go (while it is held, [wheel] has the wheel).
        // (Reads of the wheel's own actions can't tell: the game reads some of them with no wheel up.)
        let wheel_ui = now.saturating_sub(k.wheel_key_ms) < 500;
        for op in weapon_ops {
            if wheel_ui && matches!(op, config::WeaponOp::Next | config::WeaponOp::Prev) {
                if !k.wheel_ui_noted {
                    k.wheel_ui_noted = true;
                    k.log.line("WEAPON wheel step skipped: the weapon wheel was open a moment ago");
                }
                continue;
            }
            k.wheel_ui_noted = false;
            weapon_press(k, base, op, now);
        }
        if let Some(code) = map_click {
            // The left click on the map, on release (no drag): its [menu] keys as a tap.
            if let Some(targets) = k.cfg.lookup(&chain, code) {
                for t in targets {
                    if let What::Key(c) = t.what {
                        k.key_taps.push((c, now, now + k.cfg.tap_ms));
                    }
                }
            }
        }
        // `level:` presses step the pressure meter (this tick's value already went out; the next
        // tick has the new level). It stays where it is set.
        if level_step != 0.0 {
            // Whole percents (no f32::round without std): +0.5 and truncate, then 0..100.
            let pct = (((k.throttle + level_step) * 100.0 + 0.5) as i32).clamp(0, 100);
            k.throttle = pct as f32 / 100.0;
            let l = alloc::format!("PRESSURE {pct}% (level step)");
            k.log.line(&l);
        }
        let wheel_held = buttons & (1 << 2) != 0 || wheel_key;
        k.taps.retain(|&(_, _, _, until)| now < until);
        k.pad_taps.retain(|&(_, _, until)| now < until);
        k.key_taps.retain(|&(_, _, until)| now < until);
        virt.extend(k.key_taps.iter().filter(|&&(_, on, _)| now >= on).map(|&(c, _, _)| c));
        // Native mouse buttons: the game's keyboard device doesn't see them, so the mod
        // presses their codes for it.
        // Extended keys (arrows, Page Up / Down, Home, End, Insert, Delete) with a native
        // binding: pressed in the game's queue too. Some hosts give the game their scan codes
        // without the 0xE0 (Wine's MapVirtualKeyW), so the game reads them as numpad keys;
        // where the host's code is right this is the same key down twice, which changes
        // nothing.
        for &c in &held {
            if matches!(c, 0x21..=0x28 | 0x2D | 0x2E) && k.cfg.keybind.iter().any(|(_, kc)| *kc == c) {
                virt.push(c);
            }
        }
        // Not while a layer that is on binds the button itself (the radio menu's clicks don't
        // also shoot or aim).
        // Release-gated click swallow for the weapon wheel: clicks held while Tab is held stay
        // suppressed until physically released, while fresh clicks after releasing Tab shoot
        // immediately with zero artificial lockout.
        crate::update_wheel_swallow(&mut k.wheel_swallow, wheel_key, held.contains(&0x01), held.contains(&0x02));
        // [melee] only adds to the native left button (its other actions: photos, minigames, the gym).
        let layer_binds = |c: u16| {
            layers.iter().any(|n| n != "melee" && k.cfg.binds_in(n, c))
                || (wheel_key && k.cfg.binds_in("wheel", c))
                || crate::wheel_button_suppressed(k.wheel_swallow, c)
        };
        // The open pressure meter at zero: a held button that natively presses a pressure action is
        // let go for the game (a real release), and pressed again when the meter comes back up. The
        // same at the bottom of a rep (the meter came down and turns back up), briefly: the way up
        // is a real new press, so the gym's next rep starts without clicking again. Only while the
        // meter is open: the same buttons shoot and aim.
        let (repress, turned) = k.repress.step(k.throttle, now);
        let meter_zero = k.pressure_held && (k.throttle <= hooks::RELEASED_AT || repress);
        // Split (meter.rs): each trigger's button goes by its own level, and there are no reps.
        let split = k.split.levels;
        if turned && k.pressure_held && split.is_none() {
            let pct = (k.throttle * 100.0 + 0.5) as i32;
            k.log.line(&alloc::format!("PRESSURE meter turned back up at {pct}%: a new press of the held trigger buttons"));
        }
        let pressure_button = |c: u16| k.cfg.keybind.iter().any(|(a, kc)| *kc == c && k.cfg.pressure_actions.iter().any(|p| p == a));
        // The button of the left (0) / right (1) trigger: a pressure action of that side is on it.
        let trigger_button = |c: u16, side: usize| {
            k.cfg.keybind.iter().any(|(a, kc)| *kc == c && crate::meter::side(a) == Some(side) && k.cfg.pressure_actions.iter().any(|p| p == a))
        };
        let triggers_held = [0, 1].map(|side| held.iter().any(|&c| trigger_button(c, side)));
        let at_zero = |c: u16| match split {
            Some(levels) => k.pressure_held && (0..2).any(|i| levels[i] <= hooks::RELEASED_AT && trigger_button(c, i)),
            None => meter_zero && pressure_button(c),
        };
        let mut let_go = false;
        for &c in &held {
            if config::is_mouse_button(c) && k.cfg.keybind.iter().any(|(_, kc)| *kc == c) && !layer_binds(c)
                && !(phone_here && phone_mouse(c))
                && !(gym_on && matches!(c, 0x01 | 0x02))
                && !((pool_shot || golf_on) && c == 0x01)
            {
                if at_zero(c) {
                    let_go = true;
                    continue;
                }
                virt.push(c);
            }
        }
        if gym_on && held.contains(&0x01) {
            values.entry(crate::gym::SCRIPT_RDOWN).or_insert(1.0);
        }
        if let_go != k.pressure_let_go {
            k.pressure_let_go = let_go;
            k.log.line(if let_go { "PRESSURE trigger buttons let go for the game" } else { "PRESSURE trigger buttons pressed for the game again" });
        }
        // Break In uses one native action (PR #282). The input group also presses ATTACK and the
        // punch actions, which can cancel a stationary kick.
        let wheel_open_now = wheel_held || k.ids.wheel.is_some_and(|id| values.contains_key(&id));
        let door_eligible = focus.is_some() && world && state == "foot" && !in_vehicle && !viewfinder
            && !pad_mode && !aim && !phone_here && !on_map && !minigame && !k.picker_open
            && !shop_tabs && !shop_accept && !pool_shot && !pool_ball && !pool_cue && !golf_on
            && !gym_on && !k.pressure_held && !k.fishing_active && !wheel_held && !wheel_open_now;
        let ready_before = k.door.ready();
        let hint = runtime::take_door_hint();
        let watch = k.door.observe(door_eligible, hint, hooks::learn::read_within);
        if !ready_before && k.door.ready() {
            k.log.line("DOOR break-in hint confirmed by isolated MELEE_ATTACK_HOLD_ON");
        }
        hooks::learn::set_tracking(hooks::learn::DOOR_READS, watch);
        let mut door_press = None;
        if k.door.ready() {
            for &key in &held {
                if k.down.get(&key).copied().unwrap_or(false) || layer_binds(key) {
                    continue;
                }
                if let Some(pair) = crate::door::source(&k.cfg, &chain, key) {
                    door_press = Some(pair);
                    k.log.line(&alloc::format!("DOOR {} -> MELEE_ATTACK_HOLD_ON", config::key_name(key)));
                    break;
                }
            }
        }
        if k.door.route(now, door_press, &held, &mut virt) {
            values.entry(crate::door::HOLD).or_insert(1.0);
        }
        // Opt-in double-tap forward key to sprint on foot (`[options] double_tap_sprint = on`).
        let allow_double_tap = k.cfg.double_tap_sprint && focus.is_some() && !pad_mode && state == "foot"
            && !minigame && !pool_ball && !pool_cue && !pool_shot && !golf_on && !gym_on
            && !on_map && !phone_here && !k.picker_open && !shop_tabs && !shop_accept && !wheel_key && !aim;
        let manual_sprint = held.iter().any(|&c| k.cfg.keybind.iter().any(|(a, kc)| *kc == c && a == "SPRINT"));
        let forward_down = k.walk_keys[0].is_some_and(|fk| held.contains(&fk));
        let dt_sprinting = if k.cfg.double_tap_sprint {
            k.double_tap_sprint.step(forward_down, now, allow_double_tap, manual_sprint)
        } else {
            k.double_tap_sprint.reset();
            false
        };
        if dt_sprinting {
            values.entry(0x030).or_insert(1.0); // INPUT_SPRINT
            if let Some(&(_, sk)) = k.cfg.keybind.iter().find(|(a, _)| a == "SPRINT") {
                virt.push(sk);
            }
        }
        virt.sort_unstable();
        virt.dedup();
        if k.kb_dev < 32 {
            // SAFETY: the game's own event queue function, with the attached keyboard's id.
            unsafe {
                for &c in &virt {
                    if !k.virt_down.contains(&c) {
                        push_key(base, k.kb_dev, c, true);
                    }
                }
                for &c in &k.virt_down {
                    if !virt.contains(&c) {
                        push_key(base, k.kb_dev, c, false);
                    }
                }
            }
            k.virt_down = virt;
        }
        for &(id, v, on, _) in &k.taps {
            if now >= on {
                *values.entry(id).or_insert(0.0) += v;
            }
        }
        for &(p, on, _) in &k.pad_taps {
            if now >= on {
                pad(p, &mut buttons, &mut lt, &mut rt, &mut stick);
            }
        }

        if let Some((horizontal, vertical)) = fishing_axes {
            use crate::fishing::{REEL_DOWN, REEL_HORIZONTAL, REEL_VERTICAL};
            for (id, value) in [
                (REEL_HORIZONTAL, horizontal),
                (REEL_VERTICAL, vertical),
                (REEL_DOWN, vertical.max(0.0)),
            ] {
                *values.entry(id).or_insert(0.0) += value;
            }
        }

        // Dedicated on-foot slow walk (auto-clears on sprint, vehicle entry, minigame, or menu).
        let allow_walk = focus.is_some() && !pad_mode && state == "foot" && !minigame
            && !pool_ball && !pool_cue && !on_map && !k.picker_open && !shop_tabs && !shop_accept;
        let sprinting = manual_sprint
            || dt_sprinting
            || values.get(&0x030).is_some_and(|&v| v.abs() > 0.1);
        let walk_down = k.cfg.walk_key.is_some_and(|wk| held.contains(&wk));
        let walking = k.walk_state.step(walk_down, k.cfg.walk_toggle, allow_walk, sprinting);
        if walking != k.walk_on {
            k.walk_on = walking;
            k.log.line(if walking { "WALK on" } else { "WALK off" });
        }
        if walking {
            crate::apply_walk_scale(&mut values, k.cfg.walk_scale);
        }

        // Counter-steer-aware analog steering ramp (strictly ground/boat vehicles, never foot/air/minigame/menu).
        let steer_vehicle = focus.is_some() && !pad_mode && !minigame && !phone_here && !on_map && !car_shop
            && matches!(state, "car" | "motorbike" | "bicycle" | "boat" | "vehicle");
        crate::apply_vehicle_steer_ramp(&mut values, &mut k.steer_ramp, steer_vehicle, now, k.cfg.steer_ramp_ms);

        // The pressure meter: on screen while it is open; its level for the action reads.
        {
            let (level, key) = (k.throttle, k.cfg.pressure_key.map(config::key_name).unwrap_or_default());
            let mut lines: Vec<String> = Vec::new();
            let both = triggers_held == [true; 2];
            let picture = |_: f32, _: f32| match split {
                Some(levels) => crate::meter::spec_split(levels, &key),
                None => crate::meter::spec(level, &key, both),
            };
            k.meter_ui.update(base, now, k.pressure_held, picture, &mut |l| lines.push(String::from(l)));
            for l in &lines {
                k.log.line(l);
            }
        }
        // A controller's triggers have their own pressure; on foot, sub-100% pressure ONLY applies
        // while the meter is open or the safe drill's rings are up (full 100% pull for chores/QTEs).
        let eff_pressure = crate::effective_trigger_pressure(
            pad_mode,
            in_vehicle,
            k.pressure_held,
            k.rings.up,
            split,
            k.throttle,
        );
        hooks::set_pressure(eff_pressure);
        if eff_pressure[0].min(eff_pressure[1]).min(eff_pressure[2]) < 1.0
            && !k.cfg.pressure_actions.is_empty()
            && now.saturating_sub(k.pressure_states_ms) >= 250
        {
            k.pressure_states_ms = now;
            let mut states: Vec<(usize, usize)> = Vec::new();
            for n in &k.cfg.pressure_actions {
                // SAFETY: as for play_state; reads only.
                if let Some(st) = k.action_id(n).and_then(|id| unsafe { hooks::action_state(base, id) }) {
                    states.push((st, crate::meter::side(n).unwrap_or(hooks::SHARED)));
                }
            }
            hooks::set_pressure_states(&states);
        }

        // The mouse (only for the game's own window, not in menus that took the pad).
        let wheel_now = wheel_held || k.ids.wheel.is_some_and(|id| values.contains_key(&id));
        let live = focus.is_some() && state != "menu" && !phone_takes_cam && !pad_mode;
        let play_cursor = focus.is_some() && state != "menu";
        let menu_blocks_look = k.picker_open || shop_accept;
        let native = k.cfg.mouse.camera == CameraMode::Native && crate::LOOK_HOOKED.load(Ordering::Relaxed);
        camera::NATIVE_Y_FACTOR.store(k.cfg.mouse.vertical_sensitivity.to_bits(), Ordering::Relaxed);
        camera::NATIVE_ZOOM_SCALE.store(k.cfg.mouse.zoom_scale, Ordering::Relaxed);
        camera::NATIVE_SCOPE_SCALE.store(k.cfg.mouse.scope_sensitivity.to_bits(), Ordering::Relaxed);
        // With a controller the right stick looks as the game has it: coasting, the vehicle
        // camera swinging back.
        camera::NO_COAST.store(k.cfg.mouse.no_coast && !pad_mode, Ordering::Relaxed);
        camera::BYPASS_ON.store(native, Ordering::Relaxed);
        camera::IN_VEHICLE.store(in_vehicle && !pad_mode, Ordering::Relaxed);
        camera::AUTO_CENTER_MODE.store(k.cfg.mouse.vehicle_auto_center, Ordering::Relaxed);
        crate::worldmap::DRAG_INVERT.store(k.cfg.map_drag_invert, Ordering::Relaxed);
        let mut rec_mouse = (0, 0);
        let mut want_out = false;
        // The pressure meter open (a tap of the pressure key opens / closes it, holding the key
        // opens it while held): the mouse's up / down sets the meter (up = more) and nothing else
        // gets the mouse meanwhile. The meter shows on screen while it is open.
        // Fishing uses Alt for the fast reel rate and owns it while the line is out.
        let pressure_live = live && !k.fishing_active && !meditation;
        // The safe drill, by what the game reads (meter.rs): watched while the triggers are in use
        // or asked for, and told only once the game has had the time to read everything it does.
        let hint_ms = runtime::trigger_hint_ms();
        let watch = k.pressure_held || k.split.levels.is_some() || triggers_held != [false; 2] || k.rings.watch(now, hint_ms);
        hooks::learn::set_tracking(hooks::learn::PRESSURE_READS, watch);
        if !watch {
            k.drill_watch_ms = 0;
        } else if k.drill_watch_ms == 0 {
            k.drill_watch_ms = now;
        }
        let drill = watch && state == "foot" && now.saturating_sub(k.drill_watch_ms) >= DRILL_WATCH_MS
            && crate::meter::drill(hooks::learn::read_recently);
        // Its gauges come up: the meter opens with them (their pictures say to move the mouse), both
        // triggers let go, and closes with them.
        if k.rings.step(now, pressure_live && state == "foot", drill, hint_ms) {
            if k.rings.up {
                k.split.empty();
                k.pressure_toggle.set(true);
                k.rings_opened = true;
            } else if core::mem::take(&mut k.rings_opened) {
                k.pressure_toggle.set(false);
            }
            k.log.line(if k.rings.up { "DRILL gauges up: meter opened, split, from 0%" } else { "DRILL gauges gone" });
        }
        let is_alt_pressure = matches!(k.cfg.pressure_key, Some(0x12 | 0xA4 | 0xA5));
        let alt_chord_msg = crate::confine::take_alt_chord();
        let raw_pressure_down = k.cfg.pressure_key.is_some_and(|p| {
            held.contains(&p) || (focus.is_some() && crate::confine::key_down(p))
        });
        let alt_chord = is_alt_pressure
            && (alt_chord_msg
                || (raw_pressure_down
                    && (host::os::async_key_down(0x09)
                        || host::os::async_key_down(0x0D)
                        || host::os::async_key_down(0x73))));
        if alt_chord {
            k.pressure_toggle.set(false);
        }
        let pressure_key = pressure_live
            && !alt_chord
            && !k.throttle_session.chord_aborted()
            && k.cfg.pressure_key.is_some_and(|p| crate::confine::key_allowed(p, raw_pressure_down));
        let (raw_pressure_dx, raw_pressure_dy) = if pressure_live && (pressure_key || k.pressure_toggle.latched) {
            camera::NATIVE_ON.store(false, Ordering::Release);
            camera::take()
        } else {
            (0, 0)
        };
        // Discard stale pre-press camera motion on frame 1 so holding LAlt never jerks throttle.
        let (pressure_dx, pressure_dy) = if k.pressure_held { (raw_pressure_dx, raw_pressure_dy) } else { (0, 0) };
        let pressure_down = k.pressure_toggle.step(pressure_key, pressure_live, now, pressure_dy)
            && !alt_chord
            && !k.throttle_session.chord_aborted();
        let was_pressure_open = k.pressure_held;
        if pressure_down != k.pressure_held {
            k.pressure_held = pressure_down;
            let pct = (k.throttle * 100.0 + 0.5) as i32;
            let how = if k.pressure_toggle.latched { "tapped: open until the next tap" } else { "held" };
            let l = if let Some([left, right]) = k.split.levels {
                let state = if pressure_down { "open" } else { "closed" };
                alloc::format!("PRESSURE meter {state} ({how}), split: left {}% right {}%", (left * 100.0 + 0.5) as i32, (right * 100.0 + 0.5) as i32)
            } else if pressure_down {
                alloc::format!("PRESSURE meter open ({how}): the mouse sets it ({pct}%)")
            } else {
                alloc::format!("PRESSURE meter closed at {pct}%")
            };
            k.log.line(&l);
        }
        let was_split = k.split.levels.is_some();
        let split_input = crate::meter::SplitInput {
            open: pressure_down,
            drill,
            held: triggers_held,
            mouse: (pressure_dx, pressure_dy),
            shared: k.throttle,
            counts: k.cfg.pressure_counts,
            dt_ms: now.saturating_sub(k.split_ms),
        };
        k.split_ms = now;
        let split_changed = k.split.step(split_input);
        runtime::SPLIT_TRIGGERS.store(k.split.levels.is_some(), Ordering::Relaxed);
        if split_changed {
            let pct = (k.throttle * 100.0 + 0.5) as i32;
            k.log.line(&if k.split.levels.is_some() {
                let why = if drill { "the safe drill" } else { "moved sideways" };
                alloc::format!("PRESSURE triggers split ({why}): up / down sets the left one, sideways the right one")
            } else {
                alloc::format!("PRESSURE triggers joined again at {pct}%")
            });
        }
        let throttle_event = k.throttle_session.step(
            &mut k.throttle,
            crate::meter::ThrottleStep {
                open: pressure_down,
                key_down: raw_pressure_down,
                focused,
                held_out,
                alt_chord,
                split: was_split,
                dy: pressure_dy,
                counts: k.cfg.pressure_counts,
            },
        );
        if let Some(prev) = crate::reset_foot_throttle_on_meter_close(
            &mut k.throttle,
            was_pressure_open,
            pressure_down,
            in_vehicle,
            k.rings.up,
        ) {
            hooks::set_pressure([1.0; 3]);
            k.log.line(&alloc::format!(
                "PRESSURE foot meter closed: throttle reset from {}% to 100%",
                (prev * 100.0 + 0.5) as i32
            ));
        }
        match throttle_event {
            crate::meter::ThrottleEvent::RolledBack => {
                let pct = (k.throttle * 100.0 + 0.5) as i32;
                k.log.line(&alloc::format!("PRESSURE meter aborted (focus/chord): throttle restored to {pct}%"));
            }
            crate::meter::ThrottleEvent::ClosedPartial(lvl) if in_vehicle && !k.rings.up && now >= k.note_until => {
                if let Some(key) = k.cfg.pressure_key {
                    let msg = crate::meter::partial_throttle_toast(lvl, &config::key_name(key));
                    // SAFETY: the supported image is mapped at `base`; per-frame step.
                    if let Ok(true) = unsafe { crate::toast::post(base, &msg) } {
                        k.note_until = now + crate::toast::SHOW_MS;
                        k.log.line(&alloc::format!("TOAST shown: {msg}"));
                    }
                }
            }
            _ => {}
        }
        let ads_mult = k.ads_blend.step(aim && live && !wheel_now, now, k.cfg.mouse.aim_sensitivity);
        let mouse_flight_on = live && !wheel_now && !menu_blocks_look
            && matches!(state, "plane" | "heli")
            && k.cfg.mouse.mouse_flight != config::MouseFlight::Off
            && !held.contains(&0x02);
        if !mouse_flight_on {
            k.flight_stick.reset();
            k.flight_ms = now;
        }
        let gym_lifting = gym_on && live && held.contains(&0x02);
        if !gym_lifting {
            k.gym.reset();
        }
        if pressure_down {
            camera::NATIVE_ON.store(false, Ordering::Release);
            k.cam_pending = None;
        } else if gym_lifting {
            camera::NATIVE_ON.store(false, Ordering::Release);
            let (_, dy) = camera::take();
            let force = k.gym.step(dy, &crate::gym::Tuning::default());
            values.insert(crate::gym::SCRIPT_LT, force);
            values.insert(crate::gym::SCRIPT_RT, force);
            k.cam_pending = None;
        } else if minigame && live {
            camera::NATIVE_ON.store(false, Ordering::Release);
            let (dx, dy) = camera::take();
            if meditation {
                let t = crate::meditation::StickTuning::default();
                let [rx, ry] = k.med_mouse.mouse((dx, dy), now, &t);
                values.insert(crate::meditation::RIGHT_X, rx);
                values.insert(crate::meditation::RIGHT_Y, ry);
                let up = k.walk_keys[0].is_some_and(|c| held.contains(&c));
                let down = k.walk_keys[1].is_some_and(|c| held.contains(&c));
                let left = k.walk_keys[2].is_some_and(|c| held.contains(&c));
                let right = k.walk_keys[3].is_some_and(|c| held.contains(&c));
                let [lx, ly] = k.med_keys.keys([
                    f32::from(u8::from(right)) - f32::from(u8::from(left)),
                    f32::from(u8::from(down)) - f32::from(u8::from(up)),
                ], now, &t);
                values.insert(crate::meditation::LEFT_X, lx);
                values.insert(crate::meditation::LEFT_Y, ly);
            } else {
                let sens = 0.004 * k.cfg.mouse.wheel_sensitivity;
                let (mut x, mut y) = (k.mg_ptr.0 + dx as f32 * sens, k.mg_ptr.1 + dy as f32 * sens);
                let len = sqrt(x * x + y * y);
                if len > 1.0 {
                    x /= len;
                    y /= len;
                }
                k.mg_ptr = (x, y);
                for (id, v) in mg_ids[2..].iter().zip([x, y, x, y, x, y]) {
                    let Some(id) = *id else { continue };
                    if v != 0.0 {
                        *values.entry(id).or_insert(0.0) += v;
                    }
                }
            }
            k.cam_pending = None;
        } else if cable && live {
            camera::NATIVE_ON.store(false, Ordering::Release);
            let (dx, _) = camera::take();
            let v = k.cable_stick.step(dx, k.cfg.mouse.wheel_sensitivity, cable_dt);
            if let (Some(id), true) = (k.ids.look_lr, v != 0.0) {
                *values.entry(id).or_insert(0.0) += v;
            }
            k.cam_pending = None;
        } else if pool_shot && live && !wheel_now {
            // Upgraded shot view (pool.rs): deadzone-compensated rate aim + hybrid LMB auto-swing /
            // manual cue stroke + cue-tip ease hold-back.
            camera::NATIVE_ON.store(false, Ordering::Release);
            let (dx, dy) = camera::take();
            let fire = held.contains(&0x01);
            let tip = pool_cue || held.iter().any(|&c| {
                k.cfg.keybind.iter().any(|(a, kc)| *kc == c && a == "MINIGAME_POOL_RESET_SPIN")
            });
            let out = k.pool_shot_ctrl.step(crate::pool::ShotFrame { dx, dy, fire, tip }, now);
            if out.aim_x != 0.0 {
                *values.entry(crate::pool::AIM_LR).or_insert(0.0) += out.aim_x;
            }
            if let Some(sy) = out.stroke_y {
                values.insert(crate::pool::SHOOT_UD, sy);
            }
            if let Some([tx, ty]) = out.tip_xy {
                values.insert(crate::pool::CUE.0, tx);
                values.insert(crate::pool::CUE.1, ty);
            } else if pool_cue {
                let (x, y) = k.pool_stick.step((dx, dy), k.cfg.mouse.wheel_sensitivity, pool_dt);
                for (id, v) in [(crate::pool::CUE.0, x), (crate::pool::CUE.1, y)] {
                    if v != 0.0 {
                        *values.entry(id).or_insert(0.0) += v;
                    }
                }
            }
            if out.tip_hold {
                values.entry(crate::pool::RESET_SPIN).or_insert(1.0);
            }
            k.cam_pending = None;
        } else if golf_on && live && !wheel_now {
            camera::NATIVE_ON.store(false, Ordering::Release);
            let (_, dy) = camera::take();
            if let Some(putt_y) = k.golf_putt.step(dy, held.contains(&0x01), now) {
                values.insert(crate::pool::GOLF_LEFT_Y, putt_y);
                values.entry(crate::pool::GOLF_LEFT_X).or_insert(0.01);
            }
            k.cam_pending = None;
        } else if mouse_flight_on {
            camera::NATIVE_ON.store(false, Ordering::Release);
            let (dx, dy) = camera::take();
            let dt = now.saturating_sub(core::mem::replace(&mut k.flight_ms, now)).min(100);
            let stick = k.flight_stick.step(dx, dy, k.cfg.mouse.mouse_flight_sensitivity, k.cfg.mouse.invert_y, dt);
            crate::apply_mouse_flight(&mut values, k.cfg.mouse.mouse_flight, stick, state == "plane");
            k.cam_pending = None;
        } else if native && live && !wheel_now && !menu_blocks_look {
            // The cameras take the counts themselves (camera.rs look_pull), inside their update.
            let m = k.cfg.mouse;
            let mut mult = m.sensitivity;
            if state != "foot" {
                mult *= m.vehicle_sensitivity;
            }
            mult *= ads_mult;
            camera::NATIVE_SCALE.store((camera::RADIANS_PER_COUNT * mult).to_bits(), Ordering::Relaxed);
            camera::NATIVE_INVERT.store(m.invert_y, Ordering::Relaxed);
            camera::NATIVE_ON.store(true, Ordering::Release);
            if k.wheel_was_open {
                hooks::set_right_stick(None);
                k.wheel_was_open = false;
            }
            k.cam_pending = None;
        } else {
            camera::NATIVE_ON.store(false, Ordering::Release);
            let (mdx, mdy) = phone_motion.unwrap_or_else(camera::take);
            rec_mouse = (mdx, mdy);
            if menu_here {
                // The Windows cursor where the host shows it; else the plug-in's own pointer, moved
                // by the mouse (counts as pixels of a 1920 x 1080 window).
                match focus.and_then(host::os::cursor_in_client) {
                    Some((x, y, true)) => k.menu_ptr = (x, y),
                    _ => {
                        let s = k.cfg.mouse.menu_pointer_speed;
                        k.menu_ptr = ((k.menu_ptr.0 + mdx as f32 * s / 1920.0).clamp(0.0, 1.0), (k.menu_ptr.1 + mdy as f32 * s / 1080.0).clamp(0.0, 1.0));
                    }
                }
                crate::menu::set_pointer(true, k.menu_ptr.0, k.menu_ptr.1);
                want_out = k.cfg.mouse.menu_cursor;
                if !k.menu_on {
                    k.menu_on = true;
                    k.log.line("MENU hover on: the item under the mouse gets the focus");
                }
            }
            if on_map {
                // Keep the Windows cursor unpinned and visible across Pause -> Map transitions so
                // 1:1 cursor tracking, zoom-toward-cursor, and edge panning stay seamless.
                if focus.is_some() && !pad_mode {
                    want_out = k.cfg.mouse.menu_cursor;
                }
                if (mdx, mdy) != (0, 0) || map_cursor_now != k.map_last_pos {
                    if (mdx, mdy) != (0, 0)
                        || match (k.map_last_pos, map_cursor_now) {
                            (Some((lx, ly)), Some((x, y))) => (x - lx).abs() * 1920.0 + (y - ly).abs() * 1080.0 > 2.0,
                            _ => false,
                        }
                    {
                        k.map_cursor_moved = true;
                    }
                    // The map's cursor follows the mouse; past click slop with the left button held it
                    // drags the map point under it along (DPI-normalized screen pixels when Windows
                    // cursor is visible, falling back to raw counts when pinned/hidden).
                    if k.map_button && !k.map_cancelled {
                        let exceeded = match (k.map_anchor, map_cursor_now) {
                            (Some(anchor), Some(cur)) => crate::worldmap::exceeds_click_slop(anchor, cur, k.cfg.map_click_slop),
                            _ => {
                                k.map_moved = k.map_moved.saturating_add(mdx.abs() + mdy.abs());
                                k.map_moved > k.cfg.map_click_slop
                            }
                        };
                        if exceeded && !k.map_dragging {
                            k.map_dragging = true;
                            k.log.line("MAP drag: the map point under the cursor goes with it");
                        }
                    }
                    // Where the host shows the Windows cursor on the map (it lets the mouse go there), the
                    // map's cursor sits under it; else it moves by the counts.
                    match map_cursor_now {
                        Some((x, y)) => {
                            if k.map_dragging {
                                if let Some((lx, ly)) = k.map_last_pos {
                                    k.map_momentum.record(x - lx, y - ly, map_dt.max(1), now);
                                }
                            }
                            k.map_last_pos = Some((x, y));
                            crate::worldmap::cursor_to(x, y, k.map_dragging);
                        }
                        None => {
                            let s = k.cfg.map_cursor_speed;
                            let (dx, dy) = (mdx as f32 * s / 1920.0, mdy as f32 * s / 1080.0);
                            if k.map_dragging {
                                k.map_momentum.record(dx, dy, map_dt.max(1), now);
                                crate::worldmap::drag_cursor(dx, dy);
                            } else {
                                crate::worldmap::move_cursor(dx, dy);
                            }
                        }
                    }
                }
                if map_wheel_delta != 0 {
                    let notches = map_wheel_delta as f32 / 120.0;
                    let signed = if k.cfg.map_wheel_invert { -notches } else { notches };
                    if let Some((px, py)) = map_cursor_now.or_else(crate::worldmap::cursor_pos_norm) {
                        crate::worldmap::zoom_at(signed, px, py);
                    } else {
                        crate::worldmap::zoom(signed);
                    }
                }
                if focus.is_some()
                    && !pad_mode
                    && k.map_cursor_moved
                    && !k.map_button
                    && !k.map_dragging
                    && !crate::worldmap::interior_open()
                    && k.cfg.map_edge_pan_speed > 0.0
                    && map_dt != 0
                {
                    if let Some((cx, cy)) = map_cursor_now.or_else(crate::worldmap::cursor_pos_norm) {
                        let (ex, ey) = crate::worldmap::edge_pan_step(cx, cy, map_dt, k.cfg.map_edge_pan_speed);
                        if ex != 0.0 || ey != 0.0 {
                            k.map_momentum.stop();
                            crate::worldmap::pan(ex, ey);
                        }
                    }
                }
            }
            if live {
                let mut cfg_mouse = k.cfg.mouse;
                if menu_blocks_look {
                    // This in-world menu still reports `foot`. Drain camera deltas
                    // while leaving button and scroll-wheel input alone.
                    cfg_mouse.camera = CameraMode::Off;
                    k.cam_pending = None;
                } else if cfg_mouse.camera == CameraMode::Native {
                    // Not hooked: the old way.
                    cfg_mouse.camera = CameraMode::Direct;
                }
                let keep = k.cfg.mouse;
                k.cfg.mouse = cfg_mouse;
                mouse(k, base, state, aim, ads_mult, wheel_held, mdx, mdy, &mut values);
                k.cfg.mouse = keep;
            } else {
                k.cam_pending = None;
                hooks::set_right_stick(None);
            }
        }
        crate::confine::sync_state(focus, play_cursor, want_out, now);
        match rstick.get() {
            Some(rs) => {
                hooks::set_right_stick(Some(rs));
                k.rstick_keys = true;
            }
            _ if k.rstick_keys => {
                hooks::set_right_stick(None);
                k.rstick_keys = false;
            }
            _ => {}
        }
        if !menu_here && k.menu_on {
            k.menu_on = false;
            k.menu_ptr = (0.5, 0.5);
            crate::menu::set_pointer(false, 0.5, 0.5);
        }
        // Mouse input diagnostics: the window hook, and what reaches it (every 3 s while it changes).
        let note = HOOK_NOTE.swap(0, Ordering::AcqRel);
        if note != 0 {
            let l = alloc::format!(
                "MOUSE window hook on window {note:#x} (previous procedure {:#x})",
                OLD_WNDPROC.load(Ordering::Relaxed)
            );
            k.log.line(&l);
        }
        if now >= k.diag_at + 3000 {
            k.diag_at = now;
            let seen = camera::SEEN.load(Ordering::Relaxed);
            let d = (
                seen,
                camera::raw_events(),
                camera::FAILED.load(Ordering::Relaxed),
                camera::ABSOLUTE.load(Ordering::Relaxed),
            );
            if d != k.diag_last {
                let l = if host::native::on() {
                    alloc::format!(
                        "MOUSE input so far: {} events seen, {} moves read, {} reads failed (last {}), {} absolute (ignored); focus {}",
                        d.0, d.1, d.2, camera::LAST_FAIL.load(Ordering::Relaxed), d.3, focus.is_some()
                    )
                } else {
                    let (rt_state, rt_events) = camera::raw_thread_status();
                    let rt_label = match rt_state {
                        2 => "active",
                        3 => "fallback",
                        1 => "starting",
                        _ => "off",
                    };
                    alloc::format!(
                        "MOUSE input so far: {} WM_INPUT seen ({} raw-thread, status={}), {} moves read, {} reads failed (last {}), {} absolute (ignored); focus {}",
                        d.0, rt_events, rt_label, d.1, d.2, camera::LAST_FAIL.load(Ordering::Relaxed), d.3, focus.is_some()
                    )
                };
                k.log.line(&l);
                k.diag_last = d;
            } else if seen == 0 && !k.diag_warned && focus.is_some() && now > k.started_at + 15000 {
                k.diag_warned = true;
                k.log.line(if host::native::on() { "MOUSE nothing has come from the display server in 15 s (click into the game's window once)" } else { "MOUSE no WM_INPUT has reached the mod's window hook in 15 s (does the host pass raw mouse input? does the hook sit on the right window?)" });
            }
        }
        k.ticks += 1;
        if now >= k.stats_at + 1000 {
            {
                let calls = camera::LOOK_CALLS_SEEN.swap(0, Ordering::Relaxed);
                let (dx, dy) = (camera::LOOK_DX.swap(0, Ordering::Relaxed), camera::LOOK_DY.swap(0, Ordering::Relaxed));
                let (h, p) = (camera::LOOK_MRAD_H.swap(0, Ordering::Relaxed), camera::LOOK_MRAD_P.swap(0, Ordering::Relaxed));
                if dx != 0 || dy != 0 {
                    let deg = 180.0 / core::f32::consts::PI / 1000.0;
                    let l = alloc::format!(
                        "MOUSE 1s (native): counts {dx:+},{dy:+} | turned heading {:+.1}° pitch {:+.1}° | camera look updates {calls}",
                        h as f32 * deg,
                        p as f32 * deg
                    );
                    k.log.line(&l);
                }
            }
            let s = k.stats;
            // SAFETY: as for play_state.
            let frame_now = unsafe { camera::frame(base) };
            let frames = frame_now.wrapping_sub(k.frames_at);
            k.frames_at = frame_now;
            let ticks = core::mem::take(&mut k.ticks);
            if s[0] != 0.0 || s[1] != 0.0 {
                let l = alloc::format!("MOUSE cadence: {ticks} mod ticks, {frames} game frames in {} ms", now - k.stats_at);
                k.log.line(&l);
                let deg = 180.0 / core::f32::consts::PI;
                let l = alloc::format!(
                    "MOUSE 1s ({}): counts {:+.0},{:+.0} | asked heading {:+.1}° pitch {:+.1}° | camera moved {:+.1}° / {:+.1}° | raw events {}",
                    k.cfg.mouse.camera.name(),
                    s[0], s[1], s[2] * deg, s[3] * deg, s[4] * deg, s[5] * deg,
                    camera::raw_events()
                );
                k.log.line(&l);
            }
            k.stats = [0.0; 6];
            k.stats_at = now;
        }

        // Publish: every action with a value now or last tick (so "just released" reads right).
        let mut drive = Vec::new();
        let mut unbound: Vec<usize> = Vec::new();
        let mut next_last = BTreeMap::new();
        for (&id, &v) in values.iter() {
            let v = v.clamp(-1.0, 1.0);
            if v != 0.0 {
                next_last.insert(id, v);
            }
        }
        // History per action (value changes on the game's input clock), kept 3 s after the last
        // change to 0 so hold-time and tap checks after a release still see the press.
        // SAFETY: the input clock is a u32 in the mapped image.
        let clock = unsafe { ((base + hooks::INPUT_CLOCK) as *const u32).read_unaligned() };
        let ids: Vec<usize> = next_last.keys().chain(k.last.keys()).chain(k.hist.keys()).copied().collect();
        for &id in &ids {
            let v = next_last.get(&id).copied().unwrap_or(0.0);
            let h = k.hist.entry(id).or_default();
            if h.last().map(|e| e.0) != Some(v) && !(h.is_empty() && v == 0.0) {
                h.push((v, clock));
                if h.len() > hooks::RING {
                    h.remove(0);
                }
            }
        }
        k.hist.retain(|_, h| h.last().is_some_and(|&(v, t)| v != 0.0 || clock.wrapping_sub(t) < 3000));
        for id in ids {
            if drive.iter().any(|d: &hooks::Drive| d.id == id) || unbound.contains(&id) {
                continue;
            }
            // SAFETY: as for play_state.
            match unsafe { hooks::action_state(base, id) } {
                Some(state) => drive.push(hooks::Drive {
                    state,
                    id,
                    cur: next_last.get(&id).copied().unwrap_or(0.0),
                    prev: k.last.get(&id).copied().unwrap_or(0.0),
                    history: k.hist.get(&id).cloned().unwrap_or_default(),
                }),
                None => unbound.push(id),
            }
        }
        // Write-side test: also write these actions into the game's real row 0 (value, sources,
        // a history entry on change, the "has value" flag), and check next tick whether the game
        // kept what was written.
        // NATIVE: actions pressed through the game's own per-action input entry
        // (0x1441CBF80, the function the input update calls per action): a packet with the
        // action's index (+0x18), scheme (+0x1A) and one (source, value) pair (+0x2C count, +0x30
        // pairs). The game then sets the value, history, flags and stamp itself and calls the
        // action's listeners (what makes cover, jump... happen). Sent every tick the key holds it.
        if !k.cfg.native_actions.is_empty() {
            if !k.native_warned.contains(&0x4000_0000) {
                k.native_warned.insert(0x4000_0000);
                let ids: Vec<Option<usize>> = k.cfg.native_actions.iter().map(|n| k.action_id(n)).collect();
                let l = alloc::format!("NATIVE on for {:?} -> ids {:?}", k.cfg.native_actions, ids);
                k.log.line(&l);
            }
            const INPUT_ENTRY: usize = 0x041C_BF80;
            const PAD_ONE: usize = 0x0AB7_78D0;
            for d in &drive {
                if !k.cfg.native_actions.iter().any(|n| k.action_id(n) == Some(d.id)) {
                    continue;
                }
                if d.cur == 0.0 {
                    continue;
                }
                // SAFETY: the binding table and action array are the pad's own (PAD_ONE); the
                // index is checked against the action's address before calling the game.
                unsafe {
                    let pad = base + PAD_ONE;
                    let binding = ((pad + 0x2A50 + 4 * d.id) as *const u32).read_unaligned();
                    let index = (binding & 0xFFFF) as usize;
                    let scheme = (binding >> 16) as u8;
                    let array = ((pad + 0x308) as *const usize).read_unaligned();
                    let action = d.state - 0xD0;
                    if array == 0 || array + index * 0x160 != action {
                        if k.native_warned.insert(d.id) {
                            let l = alloc::format!("NATIVE {}: index {index:#x} does not point at the action ({:#x} vs {action:#x}); not sent", k.name(d.id), array + index * 0x160);
                            k.log.line(&l);
                        }
                        continue;
                    }
                    // Source in row form: the live binding entry's source << 8 | 1 (RB 0x300b ->
                    // 0x00300b01, as a real press writes it).
                    let src = hooks::binding_source(action).unwrap_or(0x00F0_00FF);
                    #[repr(C, align(16))]
                    struct Packet([u8; 0x60]);
                    let mut pk = Packet([0; 0x60]);
                    let pair: [u32; 2] = [src, d.cur.to_bits()];
                    pk.0[0x18..0x1A].copy_from_slice(&(index as u16).to_le_bytes());
                    pk.0[0x1A] = scheme;
                    pk.0[0x2C..0x30].copy_from_slice(&1u32.to_le_bytes());
                    pk.0[0x30..0x38].copy_from_slice(&(pair.as_ptr() as u64).to_le_bytes());
                    let f: unsafe extern "system" fn(*mut u8, u32) = core::mem::transmute(base + INPUT_ENTRY);
                    f(pk.0.as_mut_ptr(), 1);
                    if k.native_warned.insert(d.id | 0x8000_0000) {
                        let l = alloc::format!("NATIVE {}: sent through the game's input entry (index {index:#x}, scheme {scheme}, source {src:#x})", k.name(d.id));
                        k.log.line(&l);
                    }
                }
            }
        }
        if !k.cfg.write_actions.is_empty() {
            let wanted: Vec<usize> = k.cfg.write_actions.iter().filter_map(|n| k.action_id(n)).collect();
            let frame_now = unsafe { camera::frame(base) };
            // Learn the stamp counter: when a wanted action changes and the mod didn't write it
            // (a real press), its +0x114 stamp minus the frame counter is the offset.
            for &id in &wanted {
                if drive.iter().any(|d| d.id == id && (d.cur != 0.0 || d.prev != 0.0)) {
                    continue;
                }
                // SAFETY: as for play_state; reads only.
                if let Some(st) = unsafe { hooks::action_state(base, id) } {
                    let stamp = unsafe { ((st - 0xD0 + 0x114) as *const u32).read_unaligned() };
                    let real = unsafe { (((st + 8) as *const *const u32).read_unaligned()).read_unaligned() } != 0x00F0_00FF;
                    let last = k.stamp_seen.insert(id, stamp);
                    if real && last.is_some_and(|l| l != stamp) {
                        let delta = (stamp & 0xFF).wrapping_sub(frame_now) & 0xFF;
                        if k.stamp_delta != Some(delta) {
                            k.stamp_delta = Some(delta);
                            let l = alloc::format!("STAMP {}: real change, stamp {stamp:#x}, frame {frame_now:#x}, offset {delta:#x}", k.name(id));
                            k.log.line(&l);
                        }
                    }
                }
            }
            // Per tick, the way the game's own update treats a pressed action:
            // previous <- current, current <- the key's value, a ring entry when the value
            // changes, the stamp's low byte = frame + offset every tick, flags 0x04 "just
            // pressed" on the first tick, 0x01 while held. Kept up one extra tick after release
            // so "previous" drops back to 0 too.
            let mut track: Vec<usize> = drive.iter().filter(|d| wanted.contains(&d.id) && (d.cur != 0.0 || d.prev != 0.0)).map(|d| d.id).collect();
            for &id in k.written.keys() {
                if !track.contains(&id) {
                    track.push(id);
                }
            }
            for id in track {
                let v = drive.iter().find(|d| d.id == id).map_or(0.0, |d| d.cur);
                // SAFETY: as for play_state; the state's row array has a row (checked), the ring
                // index stays below its capacity.
                let Some(st) = (unsafe { hooks::action_state(base, id) }) else { continue };
                let w = k.written.entry(id).or_insert((0.0, 0, 0));
                let finished;
                let src;
                unsafe {
                    let st = st as *mut u8;
                    let rows = st.add(8).cast::<*mut u32>().read_unaligned();
                    if st.add(4).cast::<u32>().read_unaligned() == 0 || rows.is_null() {
                        continue;
                    }
                    // The source of a real press: a value from "none" (0x00F000FF) counts for nothing
                    // with who reads the row itself. Without a press so far, the binding says it (69bfe63).
                    src = match hooks::learn::SOURCES[id].load(Ordering::Relaxed) {
                        0 => hooks::binding_source(st as usize - 0xD0).unwrap_or(0x00F0_00FF),
                        s => s,
                    };
                    let (old_src, old) = (rows.read_unaligned(), f32::from_bits(rows.add(1).read_unaligned()));
                    if w.0 != 0.0 {
                        if old == w.0 { w.1 += 1 } else { w.2 += 1 }
                    }
                    rows.add(2).write_unaligned(old_src);
                    rows.add(3).write_unaligned(old.to_bits());
                    rows.write_unaligned(if v != 0.0 { src } else { 0x00F0_00FF });
                    rows.add(1).write_unaligned(v.to_bits());
                    if old != v {
                        let cap = rows.add(6).read_unaligned();
                        let n = rows.add(7).read_unaligned();
                        let ring = (rows.add(8).cast::<u64>().read_unaligned()) as *mut u32;
                        let head = rows.add(10).read_unaligned();
                        if !ring.is_null() && cap > 0 && cap <= 1024 {
                            let h = (head + 1) % cap;
                            let e = ring.add(3 * h as usize);
                            e.write_unaligned(if v != 0.0 { src } else { 0x00F0_00FF });
                            e.add(1).write_unaligned(v.to_bits());
                            e.add(2).write_unaligned(clock);
                            rows.add(10).write_unaligned(h);
                            rows.add(7).write_unaligned((n + 1).min(cap));
                        }
                    }
                    let action = st.sub(0xD0);
                    let sp = action.add(0x114).cast::<u32>();
                    let lo = frame_now.wrapping_add(k.stamp_delta.unwrap_or(0x24)) & 0xFF;
                    sp.write_unaligned(0x0100_0000 | (sp.read_unaligned() & 0x00FF_FF00) | lo);
                    let flags = action.add(0x158);
                    let mut f = flags.read();
                    if v != 0.0 {
                        f = (f | 0x01) & !0x10;
                        if old == 0.0 { f |= 0x04 } else { f &= !0x04 }
                    } else {
                        f &= !0x05;
                    }
                    flags.write(f);
                    w.0 = v;
                    finished = v == 0.0 && old == 0.0;
                }
                if finished {
                    let (_, kept, lost) = k.written.remove(&id).unwrap();
                    let l = alloc::format!(
                        "WRITE {}: the game kept the written value on {kept} ticks, overwrote it on {lost} (source {src:08x})",
                        k.name(id)
                    );
                    k.log.line(&l);
                }
            }
        }
        hooks::publish(&drive);
        if k.installed.pad {
            hooks::set_pad(buttons, lt, rt, stick);
            // Keys a host also puts on its stand-in pad (for start-up screens): while
            // the mod is on, their pad presses are dropped and only the mod's actions count.
            let mut mask = 0u32;
            for (vk, index) in hooks::STAND_IN {
                if table.0[usize::from(vk)] & KEY_DOWN != 0 {
                    mask |= 1 << index;
                }
            }
            hooks::set_suppress(mask);
            hooks::set_take_keys(true);
            hooks::set_drop_host_pad(match k.cfg.host_pad {
                config::HostPad::Ignore => true,
                config::HostPad::Keep => false,
                config::HostPad::Auto => !pad_mode,
            });
        }
        k.last = next_last;


        // Learn: for a key that sends pad input, which game actions the game read (non-zero)
        // from the press until shortly after release, leaving out ones already active before.
        // Native keys (keybind) get a learn window too, labelled "native".
        let native_new: Vec<u16> = held
            .iter()
            .copied()
            .filter(|c| !k.down.get(c).copied().unwrap_or(false) && k.cfg.keybind.iter().any(|(_, kc)| kc == c))
            .filter(|c| !new_presses.iter().any(|(nc, _)| nc == c))
            .collect();
        for code in native_new {
            let start: Vec<u32> = hooks::learn::HITS.iter().map(|h| h.load(Ordering::Relaxed)).collect();
            let before: Vec<usize> = (0..hooks::ACTIONS)
                .filter(|&id| frame.wrapping_sub(hooks::learn::LAST[id].load(Ordering::Relaxed)) <= 3)
                .collect();
            let l = alloc::format!("DOWN {} in {state}{layer}: native", config::key_name(code));
            k.log.line(&l);
            k.learns.push(Learn { code, label: alloc::format!("{state}{layer}"), pads: String::from("native"), start, before, released: None });
        }
        for (code, targets) in &new_presses {
            let pads: Vec<String> = targets
                .iter()
                .filter_map(|t| match t.what {
                    What::Pad(p) => Some(alloc::format!("pad:{}", config::pad_name(p))),
                    What::Key(c) => Some(alloc::format!("key:{}", config::key_name(c))),
                    _ => None,
                })
                .collect();
            if pads.is_empty() {
                continue;
            }
            let start: Vec<u32> = hooks::learn::HITS.iter().map(|h| h.load(Ordering::Relaxed)).collect();
            let before: Vec<usize> = (0..hooks::ACTIONS)
                .filter(|&id| frame.wrapping_sub(hooks::learn::LAST[id].load(Ordering::Relaxed)) <= 3)
                .collect();
            k.learns.push(Learn {
                code: *code,
                label: alloc::format!("{state}{layer}"),
                pads: pads.join("+"),
                start,
                before,
                released: None,
            });
        }
        let mut done = Vec::new();
        for (i, l) in k.learns.iter_mut().enumerate() {
            if l.released.is_none() && !held.contains(&l.code) {
                l.released = Some(now);
            }
            if l.released.is_some_and(|t| now > t + 100) {
                done.push(i);
            }
        }
        for i in done.into_iter().rev() {
            let l = k.learns.remove(i);
            let mut got: Vec<(u32, usize)> = (0..hooks::ACTIONS)
                .filter(|id| !l.before.contains(id))
                .map(|id| (hooks::learn::HITS[id].load(Ordering::Relaxed).wrapping_sub(l.start[id]), id))
                .filter(|&(n, _)| n > 0)
                .collect();
            got.sort_unstable_by(|a, b| b.0.cmp(&a.0));
            let mut line = alloc::format!("LEARN {} in {} via {}:", config::key_name(l.code), l.label, l.pads);
            if got.is_empty() {
                line.push_str(" nothing read");
            }
            for (n, id) in got.iter().take(16) {
                let _ = write!(line, " {}({n})", table_name(*id));
            }
            k.log.line(&line);
            // RING: the first learned action's row and its history ring, as the game wrote them.
            if let Some(&(_, id)) = got.first() {
                // SAFETY: as for play_state; the row and ring are the game's own live data.
                if let Some(line) = unsafe { ring_dump(base, id) } {
                    k.log.line(&line);
                }
            }
        }

        // SNAP: the snap action's whole object and row 0, 80 ms into each key press.
        let snap_ids: Vec<usize> = k.cfg.snap_action.as_deref().unwrap_or("").split_whitespace().filter_map(|n| k.action_id(n)).collect();
        if !snap_ids.is_empty() {
            for (code, _) in &new_presses {
                k.snaps.push((*code, now + 80));
            }
            let due: Vec<(u16, u64)> = k.snaps.iter().copied().filter(|&(_, t)| now >= t).collect();
            k.snaps.retain(|&(_, t)| now < t);
            for (code, _) in due {
              for &id in &snap_ids {
                // SAFETY: as for play_state; reads only.
                if let Some(st) = unsafe { hooks::action_state(base, id) } {
                    let mut l = alloc::format!(
                        "SNAP {} via {} held={} frame={:#x}:",
                        table_name(id),
                        config::key_name(code),
                        held.contains(&code),
                        unsafe { camera::frame(base) }
                    );
                    unsafe {
                        let a = (st - 0xD0) as *const u8;
                        for i in 0..0x160 / 4 {
                            if i % 8 == 0 {
                                let _ = write!(l, " |{:03x}", i * 4);
                            }
                            let _ = write!(l, " {:08x}", a.add(i * 4).cast::<u32>().read_unaligned());
                        }
                        let rows = (st as *const u8).add(8).cast::<*const u32>().read_unaligned();
                        if !rows.is_null() {
                            let _ = write!(l, " || row0:");
                            for i in 0..12 {
                                let _ = write!(l, " {:08x}", rows.add(i).read_unaligned());
                            }
                        }
                    }
                    k.log.line(&l);
                }
              }
            }
        }

        // TRACE: the snap actions' key fields on every tick they change (whole-press comparison).
        for &id in &snap_ids {
            // SAFETY: as for play_state; reads only.
            if let Some(st) = unsafe { hooks::action_state(base, id) } {
                let f = unsafe {
                    let a = (st - 0xD0) as *const u8;
                    let r = |o: usize| a.add(o).cast::<u32>().read_unaligned();
                    [r(0xE0), r(0xE4), r(0xE8), r(0xEC), r(0x108), r(0x114), r(0x158), r(0x118), r(0x11C), r(0x10C), r(0x110)]
                };
                if k.trace_last.get(&id) != Some(&f) {
                    let keys: Vec<String> = held.iter().map(|&c| String::from(config::key_name(c))).collect();
                    let l = alloc::format!(
                        "TRACE {} f={:#x} keys={} | src {:08x} cur {:08x} psrc {:08x} prev {:08x} head {} stamp {:08x} flags {:08x} 118 {:08x} 11c {:08x} 10c {:08x} 110 {:08x}",
                        table_name(id), unsafe { camera::frame(base) } & 0xFFF, keys.join("+"),
                        f[0], f[1], f[2], f[3], f[4], f[5], f[6], f[7], f[8], f[9], f[10]
                    );
                    k.log.line(&l);
                    k.trace_last.insert(id, f);
                }
            }
        }

        // Watch presses: at release, log what the key drove and how often the game read it.
        for (code, targets) in new_presses {
            // DOWN: the press as it happens, for the live view (tools/guide.py /live).
            let sends: Vec<String> = targets
                .iter()
                .map(|t| {
                    let w = match &t.what {
                        What::Action(n, _, v) if *v == config::LEVEL => alloc::format!("{n}*level"),
                        What::Action(n, _, v) if *v != 1.0 => alloc::format!("{n}*{v}"),
                        What::Action(n, _, _) => n.clone(),
                        What::Pad(p) => alloc::format!("pad:{}", config::pad_name(*p)),
                        What::Key(c) => alloc::format!("key:{}", config::key_name(*c)),
                        What::Layer(n) => alloc::format!("layer:{n}"),
                        What::Level(d) => alloc::format!("level:{d:+}"),
                        What::Weapon(config::WeaponOp::Slot(n)) => alloc::format!("weapon:{n}"),
                        What::Weapon(config::WeaponOp::Next) => String::from("weapon:next"),
                        What::Weapon(config::WeaponOp::Prev) => String::from("weapon:prev"),
                    };
                    if t.tap {
                        alloc::format!("tap:{w}")
                    } else if t.short {
                        alloc::format!("short:{w}")
                    } else if t.hold {
                        alloc::format!("hold:{w}")
                    } else if t.toggle {
                        alloc::format!("toggle:{w}")
                    } else {
                        w
                    }
                })
                .collect();
            let l = alloc::format!("DOWN {} in {state}{layer}: {}", config::key_name(code), sends.join(" "));
            k.log.line(&l);
            let mut actions = Vec::new();
            let mut names_unbound = Vec::new();
            let mut pads = 0;
            for t in &targets {
                match &t.what {
                    What::Action(n, Some(id), v) => {
                        if unbound.contains(id) {
                            names_unbound.push(n.clone());
                        } else {
                            actions.push((*id, *v, reads(*id)));
                        }
                    }
                    What::Action(n, None, _) => names_unbound.push(alloc::format!("{n}?")),
                    What::Pad(_) | What::Key(_) => pads += 1,
                    What::Layer(_) | What::Level(_) | What::Weapon(_) => {}
                }
            }
            k.presses.insert(code, Press { at: now, state, actions, unbound: names_unbound, pads });
        }
        let released: Vec<u16> = k.presses.keys().copied().filter(|c| !held.contains(c)).collect();
        for code in released {
            let p = k.presses.remove(&code).unwrap();
            let mut l = alloc::format!(
                "KEY {} {:.2}s in {}{}:",
                config::key_name(code),
                (now - p.at) as f32 / 1000.0,
                p.state,
                if aim { "+aim" } else { "" }
            );
            for (id, v, r0) in &p.actions {
                let r = reads(*id);
                let _ = write!(
                    l,
                    " {}{} {}/{}/{}/{}",
                    k.name(*id),
                    if *v != 1.0 { alloc::format!("*{v}") } else { String::new() },
                    r[0].wrapping_sub(r0[0]),
                    r[1].wrapping_sub(r0[1]),
                    r[2].wrapping_sub(r0[2]),
                    r[3].wrapping_sub(r0[3])
                );
            }
            if !p.unbound.is_empty() {
                let _ = write!(l, " | not bound now: {}", p.unbound.join(" "));
            }
            if p.pads > 0 {
                let _ = write!(l, " | {} pad input(s)", p.pads);
            }
            k.log.line(&l);
        }
        // F11 / F8 (devtools.rs).
        {
            // LarpCity uses F7 to toggle first-person view.
            // (Darner: these two keys write files for TrueKeys' own development; here they do nothing.)
            let (f11, f8) = (false, false);
            let hashes = &k.hashes;
            let name_of = |h: u32| hashes.iter().position(|&x| x == h).map_or_else(|| alloc::format!("{h:#010x}"), table_name);
            let names = &k.names;
            let name = |id: usize| names.get(&id).cloned().unwrap_or_else(|| table_name(id));
            k.dev.frame(base, &crate::devtools::Frame { state, layer: &layer, held: &held, values: &k.last, mouse: rec_mouse, name: &name }, &name_of);
            if k.dev.wants(f11, f8) {
                let keys: Vec<String> = held.iter().map(|&c| config::key_name(c)).collect();
                let header = alloc::format!(
                    "truekeys {}: state {state}{layer}, keys {}, menu pointer {:.3},{:.3}",
                    env!("CARGO_PKG_VERSION"),
                    keys.join("+"),
                    k.menu_ptr.0,
                    k.menu_ptr.1
                );
                let slots = &k.slots;
                let mut extra = |out: &mut Vec<String>| crate::weapons::dump(base, slots, out);
                for l in k.dev.keys(base, f11, f8, &header, hashes, &name_of, &mut extra) {
                    k.log.line(&l);
                }
            }
        }
        k.down.clear();
        for code in held {
            k.down.insert(code, true);
        }
    }

    /// A `weapon:` target pressed: equips that slot's item / the next or previous weapon through the
    /// game's equip function (weapons.rs). The wheel ones zoom instead while a scope or binoculars
    /// are up, and fall back to the game's own weapon cycling when the slots can't be used.
    fn weapon_press(k: &mut Controls, base: usize, op: config::WeaponOp, now: u64) {
        use config::WeaponOp;
        let tap = |k: &mut Controls, name: &str| {
            if let Some(id) = k.action_id(name) {
                k.taps.push((id, 1.0, now, now + k.cfg.tap_ms));
            }
        };
        let fallback = |k: &mut Controls| match op {
            WeaponOp::Next => tap(k, "SELECT_NEXT_WEAPON"),
            WeaponOp::Prev => tap(k, "SELECT_PREV_WEAPON"),
            WeaponOp::Slot(_) => {}
        };
        if matches!(op, WeaponOp::Next | WeaponOp::Prev) {
            // The look block's zoom (+0x20: ~1 on foot, lower through a scope or binoculars).
            let block = camera::LAST_BLOCK.load(Ordering::Relaxed);
            let z = if crate::peek::ptr(block) { crate::peek::rf32(block + 0x20) } else { 1.0 };
            if z.is_finite() && z > 0.02 && z < 0.95 {
                // Scopes read the _SECONDARY pair, binoculars the _ONLY pair (#22).
                let (secondary, only) = if op == WeaponOp::Next {
                    ("SNIPER_ZOOM_OUT_SECONDARY", "SNIPER_ZOOM_OUT_ONLY")
                } else {
                    ("SNIPER_ZOOM_IN_SECONDARY", "SNIPER_ZOOM_IN_ONLY")
                };
                tap(k, secondary);
                tap(k, only);
                return;
            }
        }
        if !k.weapons_ok || base == 0 {
            fallback(k);
            return;
        }
        // A drop, swap or character change can happen between the periodic inventory scans.
        if let Some(l) = k.slots.sync(base, now) {
            k.log.line(&l);
        }
        k.slots.follow();
        let pick = match op {
            WeaponOp::Slot(n) => k.slots.pick(n),
            WeaponOp::Next => k.slots.step(1),
            WeaponOp::Prev => k.slots.step(-1),
        };
        match pick {
            Some(item) => {
                let r = crate::weapons::equip(base, item);
                let l = match item {
                    Some(i) if r.is_none() => alloc::format!("WEAPON key {} skipped {:08x} (already in hand or unavailable)", k.slots.active, i.weapon),
                    Some(i) => alloc::format!("WEAPON key {} -> {:08x} (equip returned {r:?})", k.slots.active, i.weapon),
                    None => alloc::format!("WEAPON unarmed (equip returned {r:?})"),
                };
                k.log.line(&l);
            }
            None => {
                let l = match op {
                    WeaponOp::Slot(n) => alloc::format!("WEAPON key {n}: nothing in that slot"),
                    _ => String::from("WEAPON no weapons found in the inventory: the game's own cycling instead"),
                };
                k.log.line(&l);
                fallback(k);
            }
        }
    }

    /// Reads the action table, installs the hooks and starts the per-frame step. False when the
    /// game isn't the supported build (nothing installed).
    fn start() -> bool {
            let base = host::hooks::game_base();
            let mut log = Log::open();
            let mut hashes = Vec::with_capacity(hooks::ACTIONS);
            for id in 0..hooks::ACTIONS {
                // SAFETY: the hash table is static data in the mapped supported image.
                hashes.push(unsafe { ((base + ACTION_HASH_TABLE) as *const u32).add(id).read_unaligned() });
            }
            let l = alloc::format!("START truekeys base={base:#x}");
            log.line(&l);
            if hashes[0x33] != host::hash::joaat("INPUT_ATTACK") {
                log.line("WARNING: action table does not match the supported build (INPUT_ATTACK not at 0x33); not starting");
                // Nothing else will say why: this one is written whatever truekeys.ini says.
                log.set_enabled(true);
                log.flush();
                return false;
            }
            let mut notes = Vec::new();
            let installed = hooks::install(base, host::hooks::game_size(), &mut notes);
            let l = alloc::format!(
                "HOOKS action values {}, pressed bit {}, pad {}, input update {}",
                if installed.rows { "on" } else { "OFF" },
                if installed.digital { "on" } else { "OFF" },
                if installed.pad { "on" } else { "off" },
                if installed.input { "on" } else { "off" }
            );
            log.line(&l);
            for n in notes {
                let l = alloc::format!("HOOKS {n}");
                log.line(&l);
            }
            match hooks::install_lookup(base, host::hooks::game_size()) {
                Ok(()) => {
                    log.line("WHEELMAP hidden mappings (the wheel's LB, focus mode's L3+R3, the radio menu's D-pad left) are caught as the game walks them and rebound natively");
                }
                Err(e) => {
                    let l = alloc::format!("WHEELMAP lookups not hooked (the wheel will not stay open on its key): {e}");
                    log.line(&l);
                }
            }
            let installed_map = match hooks::install_map(base, host::hooks::game_size()) {
                Ok(taken) => {
                    log.line("MAP movement keys and a left-button drag pan the world map, the wheel zooms it (the map's own camera)");
                    if taken > 0 {
                        let l = alloc::format!("MAP took {taken} map call(s) over from another mod (the host's own map mouse): truekeys drives the map");
                        log.line(&l);
                    }
                    true
                }
                Err(e) => {
                    let l = alloc::format!("MAP not hooked: {e}");
                    log.line(&l);
                    false
                }
            };
            let weapons_ok = if !crate::weapons::functions_match(base, host::hooks::game_size()) {
                log.line("WEAPONS the equip function is not the supported build's: weapon: targets off");
                false
            } else {
                // SAFETY: each site is checked byte for byte against its stock `call rel32` first.
                match unsafe { host::hooks::redirect_with_tail_jumps(base, host::hooks::game_size(), &crate::weapons::sites(), &[]) } {
                    Ok(_) => {
                        crate::weapons::set_base(base);
                        log.line("WEAPONS weapon:1-9 / weapon:next / weapon:prev equip through the game's own equip function");
                        true
                    }
                    Err(e) => {
                        let l = alloc::format!("WEAPONS equip calls not hooked ({e}): weapon: targets off");
                        log.line(&l);
                        false
                    }
                }
            };
            let menu_ok = if !crate::menu::functions_match(base, host::hooks::game_size()) {
                log.line("MENU the UI functions are not the supported build's: menu hover off");
                false
            } else {
                // SAFETY: both sites are checked byte for byte against their stock `call rel32` first.
                match unsafe { host::hooks::redirect_with_tail_jumps(base, host::hooks::game_size(), &crate::menu::sites(), &[]) } {
                    Ok(_) if crate::menu::install_handler(base) => {
                        log.line("MENU hover: the menu item under the mouse gets the focus ([mouse] menu_hover)");
                        true
                    }
                    Ok(_) => {
                        log.line("MENU the UI message handler slot could not be written: menu hover off");
                        false
                    }
                    Err(e) => {
                        let l = alloc::format!("MENU frame job not hooked ({e}): menu hover off");
                        log.line(&l);
                        false
                    }
                }
            };
            match hooks::install_look(base, host::hooks::game_size()) {
                Ok(()) => {
                    crate::LOOK_HOOKED.store(true, core::sync::atomic::Ordering::Release);
                    log.line("MOUSE native look: the mouse goes into the cameras' own look input (camera = native)");
                    // A host's own mouse camera hooked on the look function's entry would add its turn
                    // to ours (then [mouse] sensitivity sets only part of it): the plug-in calls the
                    // stock function past that hook while it is on.
                    match camera::make_bypass(base) {
                        Ok(true) => log.line("MOUSE another mouse camera hooks the look function (the host's): bypassed while truekeys is on (the host's camera only works without truekeys)"),
                        Ok(false) => {}
                        Err(e) => {
                            let l = alloc::format!("MOUSE WARNING: no bypass of other look hooks ({e}); a host's own mouse camera would add its turn to ours");
                            log.line(&l);
                        }
                    }
                }
                Err(e) => {
                    let l = alloc::format!("MOUSE native look not hooked ({e}): camera = native falls back to direct");
                    log.line(&l);
                }
            }
            match hooks::install_auto_center(base, host::hooks::game_size()) {
                Ok(0) => log.line("MOUSE vehicle camera auto-center hooked ([mouse] vehicle_auto_center)"),
                Ok(_) => log.line("MOUSE vehicle camera auto-center hooked; another mod's hook on it taken over ([mouse] vehicle_auto_center)"),
                Err(e) => {
                    let l = alloc::format!("MOUSE vehicle camera auto-center not hooked ({e}): the game's auto-center stays");
                    log.line(&l);
                }
            }
            let mut state = Controls {
                log,
                hashes,
                cfg: Config::default(),
                cfg_stamp: None,
                status: String::new(),
                status_loads: 0,
                cfg_check_at: 0,
                keys: Vec::new(),
                map_pan_keys: [None; 4],
                walk_keys: [None; 4],
                shop_prev_key: 0x51,
                atm_amount_keys: [0x41, 0x44],
                down: BTreeMap::new(),
                presses: BTreeMap::new(),
                learns: Vec::new(),
                hist: BTreeMap::new(),
                written: BTreeMap::new(),
                snaps: Vec::new(),
                learn_map: Vec::new(),
                stamp_seen: BTreeMap::new(),
                trace_last: BTreeMap::new(),
                scanned: None,
                rebound: BTreeMap::new(),
                copied: BTreeMap::new(),
                native_warned: alloc::collections::BTreeSet::new(),
                kb_filtered: false,
                kb_unregistered_logged: false,
                binds_dumped: false,
                keybound: BTreeMap::new(),
                keycombo: BTreeMap::new(),
                axisbound: BTreeMap::new(),
                lbmaps: Vec::new(),
                own_lists: Vec::new(),
                lists_pad: false,
                device: crate::device::Device::default(),
                auto_warned: false,
                relisten: 0,
                lookup_seen: Vec::new(),
                mg_was: false,
                meditation: false,
                mg_ptr: (0.0, 0.0),
                kb_dev: 0xFF,
                virt_down: Vec::new(),
                door: Default::default(),
                talk_shut: Vec::new(),
                picker_open: false,
                picker_scan_at: 0,
                key_taps: Vec::new(),
                shop_hints: (false, false),
                shop_scan_at: 0,
                shop_throttle_key: None,
                lr_queue: 0,
                lr_next: 0,
                toggled: Vec::new(),
                tap_hold: crate::tap_hold::TapHold::default(),
                map_open: false,
                pause_tab: false,
                map_pan_run: None,
                map_step_ms: 0,
                map_button: false,
                map_moved: 0,
                map_dragging: false,
                map_anchor: None,
                map_last_pos: None,
                map_cancelled: false,
                map_rmb_swallow: false,
                map_cursor_moved: false,
                map_momentum: Default::default(),
                steer_ramp: Default::default(),
                walk_state: Default::default(),
                walk_on: false,
                double_tap_sprint: Default::default(),
                flight_stick: Default::default(),
                flight_ms: 0,
                gym_on: false,
                gym: crate::gym::Gym::new(),
                med_mouse: crate::meditation::Stick::new(),
                med_keys: crate::meditation::Stick::new(),
                pool_shot_ctrl: Default::default(),
                golf_on: false,
                golf_putt: Default::default(),
                was_focused: false,
                was_held_out: false,
                ads_blend: crate::camera::AdsBlend::new(),
                wheel_swallow: [false; 2],
                throttle: 1.0,
                throttle_session: crate::meter::ThrottleSession::default(),
                was_in_vehicle: false,
                pressure_held: false,
                world: false,
                pressure_note: crate::toast::Notice::default(),
                vodka_note: None,
                note_until: 0,
                pressure_toggle: crate::meter::Toggle::default(),
                pressure_let_go: false,
                repress: crate::meter::Repress::default(),
                split: crate::meter::Split::default(),
                split_ms: 0,
                rings: crate::meter::Rings::default(),
                rings_opened: false,
                drill_watch_ms: 0,
                cable: false,
                cable_stick: Default::default(),
                cable_ms: 0,
                cable_watch_ms: 0,
                pressure_states_ms: 0,
                meter_ui: crate::ui::Meter::default(),
                reads_seen: Vec::new(),
                reads_check_at: 0,
                stamp_delta: None,
                        learn_map_state: "",
                taps: Vec::new(),
                pad_taps: Vec::new(),
                wheel_until: [0; 2],
                fishing_probe_at: 0,
                fishing_active: false,
                fishing_wheel: crate::fishing::FishingWheel::default(),
                fishing_phase: Default::default(),
                fishing_fast: false,
                wheel_queue: 0,
                scope_zoom: Default::default(),
                scope_zooming: None,
                zoom_after: 0,
                radio_was: false,
                pool_ball: false,
                hand: None,
                hand_raw: None,
                hand_dumped: Vec::new(),
                melee: false,
                pool_shot: false,
                pool_cue: false,
                pool_stick: Default::default(),
                pool_ms: 0,
                pool_watch_ms: 0,
                wheel_next: 0,
                last: BTreeMap::new(),
                screen: [false; 2],
                state: "",
                kind: 0,
                installed,
                installed_map,
                names: BTreeMap::new(),
                cam_ok: false,
                cam_pending: None,
                stats: [0.0; 6],
                stats_at: 0,
                wheel_radial: crate::WheelRadial::default(),
                wheel_was_open: false,
                ids: Ids::default(),
                diag_at: 0,
                zoom: 1.0,
                frame_driven: false,
                frame_steps: 0,
                last_frame_step: 0,
                frame_report_at: 0,
                cam_frame: None,
                cam_target: (0.0, 0.0),
                ticks: 0,
                frames_at: 0,
                diag_last: (0, 0, 0, 0),
                diag_warned: false,
                started_at: sys::now_ms(),
                weapons_ok,
                slots: crate::weapons::Slots::new(),
                menu_ok,
                menu_ptr: (0.5, 0.5),
                menu_on: false,
                menu_dumps: 0,
                phone_on: false,
                phone_browsed: false,
                phone_call: Default::default(),
                phone_call_on: false,
                phone_buttons: [false; 2],
                phone_scan_at: 0,
                phone_click_down: false,
                phone_accept_until: 0,
                phone_navigation: Default::default(),
                wheel_key_ms: 0,
                viewfinder: Default::default(),
                wheel_ui_noted: false,
                rstick_keys: false,
                dev: crate::devtools::Dev::new(),
            };
            let raw = camera::resolve_raw_input();
            let checked = camera::check(base);
            state.cam_ok = checked && !raw.contains("not found");
            let l = alloc::format!(
                "MOUSE raw input: {raw}; camera functions {}",
                if checked { "match the supported build" } else { "DIFFERENT (direct camera off)" }
            );
            state.log.line(&l);
            let id = |s: &Controls, n: &str| s.action_id(n);
            state.ids = Ids {
                wheel: id(&state, "OPEN_WHEEL_MENU"),
                look_lr: id(&state, "LOOK_LR"),
                look_ud: id(&state, "LOOK_UD"),
                wheel_x: [id(&state, "HUD_QUICK_SELECT_RIGHT_AXIS_X"), id(&state, "RADIAL_MENU_NAV_LR")],
                wheel_y: [id(&state, "HUD_QUICK_SELECT_RIGHT_AXIS_Y"), id(&state, "RADIAL_MENU_NAV_UD")],
            };
            state.load_config(true);
            state.cfg_check_at = sys::now_ms() + 1000;
            // VODKA's own keyboard mode (vodka.rs): once, from the file VODKA's launcher passed.
            let (found, l) = crate::vodka::check(state.cfg.vodka);
            if !l.is_empty() {
                state.log.line(&l);
            }
            if found == crate::vodka::Found::SwitchedOff {
                state.vodka_note = Some(crate::toast::Notice::default());
            }
            state.log.flush();
            // The per-frame step runs from the game's input update (or its pad update) when that
            // hook is in (a timer tick came only 2-6 times a second, against 15-25 game frames).
            state.frame_driven = state.installed.input || state.installed.pad;
            let l = alloc::format!(
                "FRAME per-frame step from {}",
                if state.installed.input {
                    "the game's input update (once per game frame)"
                } else if state.installed.pad {
                    "the game's pad update (only while a pad is there; else the camera / action reads)"
                } else {
                    "nowhere (input update and pad hooks missing)"
                }
            );
            state.log.line(&l);
            state.log.flush();
            let driven = state.frame_driven;
            CONTROLS.set(Some(state));
            if driven {
                hooks::set_frame_hook(Some(on_frame));
            }
        true
    }

    // Started by the runtime; the slow work runs from the per-frame step.
    pub mod runtime {
        use super::*;
        use core::sync::atomic::{AtomicBool, AtomicU64};

        // Only the keycap renderer reports an actual on-screen prompt (PR #282).
        // 0: no update, 1: break in, 2: ordinary interact (door open).
        static DOOR_HINT: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
        pub fn note_door_hint(action: &str) {
            match action {
                "MELEE_ATTACK_HOLD_ON" => DOOR_HINT.store(1, Ordering::Relaxed),
                "ID_2A5" => DOOR_HINT.store(2, Ordering::Relaxed),
                _ => {}
            }
        }
        pub(super) fn take_door_hint() -> Option<bool> {
            if DOOR_HINT.load(Ordering::Relaxed) == 0 {
                return None;
            }
            match DOOR_HINT.swap(0, Ordering::Relaxed) {
                1 => Some(true),
                2 => Some(false),
                _ => None,
            }
        }

        static SHOP_HINTS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

        pub(crate) fn set_shop_hints(tabs: bool, accept: bool, throttle: Option<u16>) {
            SHOP_HINTS.store(u32::from(tabs) | (u32::from(accept) << 1) | (u32::from(throttle.unwrap_or(0)) << 2), Ordering::Relaxed);
        }

        /// The car shop's rev key while its rev prompt is up.
        pub fn shop_throttle_key() -> Option<u16> {
            let key = (SHOP_HINTS.load(Ordering::Relaxed) >> 2) as u16;
            (key != 0).then_some(key)
        }

        pub fn shop_hints() -> (bool, bool) {
            let flags = SHOP_HINTS.load(Ordering::Relaxed);
            (flags & 1 != 0, flags & 2 != 0)
        }
        /// When the game last asked for the button of SCRIPT_LT / SCRIPT_RT in a prompt or a gauge.
        static TRIGGER_HINT_MS: AtomicU64 = AtomicU64::new(0);

        pub(super) static MEDITATION_GAUGES: host::lock::Lock<crate::meditation::Gauges> =
            host::lock::Lock::new(crate::meditation::Gauges::new());

        pub fn note_axis_gauge(component: usize, slot: usize, token: Option<&str>) {
            MEDITATION_GAUGES.lock().observe(component, slot, token, hooks::learn::frame());
        }

        /// The triggers are split (the safe drill, or split by the mouse): their gauges show which
        /// way the mouse moves each one. Otherwise (meditation's hold of both) just the buttons.
        pub(super) static SPLIT_TRIGGERS: AtomicBool = AtomicBool::new(false);

        pub fn split_triggers() -> bool {
            SPLIT_TRIGGERS.load(Ordering::Relaxed)
        }

        pub fn note_trigger_hint() {
            TRIGGER_HINT_MS.store(sys::now_ms(), Ordering::Relaxed);
        }

        pub(crate) fn trigger_hint_ms() -> u64 {
            TRIGGER_HINT_MS.load(Ordering::Relaxed)
        }

        static STARTED: AtomicBool = AtomicBool::new(false);
        static SLOW_AT: AtomicU64 = AtomicU64::new(0);

        /// The slow work runs in this frame (the device in use changed: the lists follow).
        pub(crate) fn slow_now() {
            SLOW_AT.store(0, Ordering::Relaxed);
        }

        static PAD_IN_USE: AtomicBool = AtomicBool::new(false);

        static PAD_PLAYSTATION: AtomicBool = AtomicBool::new(false);

        pub(crate) fn set_pad_in_use(pad: bool) {
            if pad {
                PAD_PLAYSTATION.store(host::os::sony_pad_connected(), Ordering::Relaxed);
            }
            PAD_IN_USE.store(pad, Ordering::Relaxed);
        }

        /// The controller in use is a PlayStation one, as far as Windows shows (looked up each
        /// time a controller takes over): prompts get its buttons' pictures (glyphs.rs).
        pub fn pad_is_playstation() -> bool {
            PAD_PLAYSTATION.load(Ordering::Relaxed)
        }

        /// `host_pad = auto` with a controller in use: prompts keep the game's own buttons (glyphs.rs).
        pub fn pad_in_use() -> bool {
            PAD_IN_USE.load(Ordering::Relaxed)
        }
        /// The ATM's amount screen is up. Its prompt is drawn as the screen opens, a step before
        /// the controls move the amount keys, so the keycaps ask here too (glyphs.rs).
        pub fn atm_amount_screen(base: usize) -> bool {
            crate::menu::atm_screen(base) == Some(crate::menu::AtmScreen::Amount)
        }

        static ATM_HINTS: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

        /// The ATM amount keys moved to the walk keys (`Config::atm_amount_keys`).
        pub(crate) fn set_atm_hints(amount: [bool; 2]) {
            ATM_HINTS.store(u8::from(amount[0]) | (u8::from(amount[1]) << 1), Ordering::Relaxed);
        }

        pub fn atm_hints() -> [bool; 2] {
            let hints = ATM_HINTS.load(Ordering::Relaxed);
            [hints & 1 != 0, hints & 2 != 0]
        }

        static WHEEL_OPEN: AtomicBool = AtomicBool::new(false);

        pub(crate) fn set_wheel_open(open: bool) {
            WHEEL_OPEN.store(open, Ordering::Relaxed);
        }

        /// Whether a key holds the weapon wheel ([wheel] in front), for the keycaps (glyphs.rs).
        pub fn wheel_open() -> bool {
            WHEEL_OPEN.load(Ordering::Relaxed)
        }
        /// The `layer:` sections on now, as name hashes (for the keycaps: glyphs.rs).
        static LAYERS: [core::sync::atomic::AtomicU32; 8] = [const { core::sync::atomic::AtomicU32::new(0) }; 8];

        fn name_hash(name: &str) -> u32 {
            name.bytes().fold(0x811C_9DC5u32, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193)) | 1
        }

        pub(crate) fn set_layers(names: &[String]) {
            for (i, slot) in LAYERS.iter().enumerate() {
                slot.store(names.get(i).map_or(0, |n| name_hash(n)), Ordering::Relaxed);
            }
        }

        /// Whether the `layer:` section `name` is on (e.g. "radio": the vehicle / radio menu).
        pub fn layer_on(name: &str) -> bool {
            let h = name_hash(name);
            LAYERS.iter().any(|s| s.load(Ordering::Relaxed) == h)
        }

        /// Whether a screen of the game's own or a dialog has the keys ([`crate::menu::screen_or_dialog`]).
        pub fn screen_or_dialog(base: usize) -> bool {
            crate::menu::screen_or_dialog(base)
        }

        /// Whether the game read the pool cue's aim within about two seconds. Its prompts are built
        /// just before the shot's view is told (pool.rs), so this is the wider sign for them.
        pub fn pool_near() -> bool {
            let seen = crate::hooks::POOL_FRAME.load(Ordering::Relaxed);
            seen != 0 && crate::hooks::learn::frame().wrapping_sub(seen) <= 120
        }

        /// Starts the controls once (from a game thread, after the game's start-up code ran).
        pub fn start() -> bool {
            if STARTED.swap(true, Ordering::AcqRel) {
                return false;
            }
            super::start()
        }

        pub(super) fn frame(k: &mut Controls) {
            let now = sys::now_ms();
            if now >= SLOW_AT.load(Ordering::Relaxed) {
                SLOW_AT.store(now + 250, Ordering::Relaxed);
                slow_tick(host::game::gameplay_fov(), k);
            }
        }
    }

}
