//! The pool table's modes, told by what the game reads.
//!
//! - Moving the cue ball (Space) and the point the cue hits it at (E held, "adjust cue") are the
//!   same two unnamed actions. A pad's stick does nothing else there, but the actions a key sends
//!   reach every reader: WASD would walk the player away from the table, and turn the shot while
//!   the cue is adjusted. So the `[pool_ball]` section goes in front of the others for the first
//!   (its keys send the ball's actions alone) and `[pool_cue]` for the second, where the mouse
//!   moves the point and WASD do nothing.
//! - In the shot's view the mouse doesn't turn the camera.

/// Moving the ball, or the point the cue hits: up / down, left / right (`0x2FE`, `0x2FF`).
const MOVE_UD: usize = 0x2FE;
const MOVE_LR: usize = 0x2FF;
/// `INPUT_MINIGAME_POOL_SHOOT_UD`: cue stroke power / strike axis (`+` back, `-1` strike).
pub const SHOOT_UD: usize = 0x300;
/// `INPUT_MINIGAME_POOL_ADJUST_AIM_LR`: read in all of these modes, so a read of it starts the look at the
/// others.
pub const AIM_LR: usize = 0x302;
/// `INPUT_MINIGAME_POOL_RESET_SPIN`: the shot's view, "adjust cue" included.
pub const RESET_SPIN: usize = 0x303;
/// `INPUT_MINIGAME_POOL_SET_POWER`: the shot's view, but not in "adjust cue".
const SET_POWER: usize = 0x304;
/// Mini-golf detection & putt axis (`INPUT_SPORTS_LEFT_AXIS_X/Y`, `INPUT_GAME_MENU_RS`,
/// `INPUT_MINIGAME_QUIT`, without `INPUT_SPORTS_RIGHT_AXIS_X`).
pub const GOLF_LEFT_X: usize = 0x282;
pub const GOLF_LEFT_Y: usize = 0x283;
const GOLF_RIGHT_X: usize = 0x284;
const GOLF_MENU_RS: usize = 0x1C0;
const GOLF_QUIT: usize = 0x28A;
/// MOVE_LR and SPRINT: the first isn't read in the shot's view, the second not while the ball is
/// placed. (As a mode starts or ends, the game reads nearly everything for a moment.)
const WALK_LR: usize = 0x41;
const SPRINT: usize = 0x30;

pub fn watches_action(id: usize) -> bool {
    matches!(
        id,
        MOVE_UD | MOVE_LR | SHOOT_UD | AIM_LR | RESET_SPIN | SET_POWER
            | GOLF_LEFT_X | GOLF_LEFT_Y | GOLF_RIGHT_X | GOLF_MENU_RS | GOLF_QUIT
            | WALK_LR | SPRINT
    )
}

/// How many frames back a read counts: one that should be there, and one that should not (shorter,
/// so a mode is told soon after the one before it ends).
const THERE: u32 = 20;
const GONE: u32 = 6;

/// The shot's view: aiming, pulling the cue back, "adjust cue". (`read`: the game read this action
/// within so many frames.)
pub fn shot(read: impl Fn(usize, u32) -> bool) -> bool {
    read(AIM_LR, THERE) && read(RESET_SPIN, THERE) && !read(WALK_LR, GONE)
}

/// "Adjust cue" in the shot's view: the point the cue hits.
pub fn adjusting(read: impl Fn(usize, u32) -> bool) -> bool {
    shot(&read) && read(MOVE_UD, GONE) && read(MOVE_LR, GONE) && !read(SET_POWER, GONE)
}

/// The cue ball is being placed.
pub fn placing(read: impl Fn(usize, u32) -> bool) -> bool {
    read(AIM_LR, THERE) && read(MOVE_UD, THERE) && read(MOVE_LR, THERE) && ![SET_POWER, RESET_SPIN, SPRINT].iter().any(|&id| read(id, GONE))
}

/// Mini-golf active: sports left stick + hole-camera RS + minigame quit, without sports right stick
/// or on-foot walking (matches `jfmmm/jf-pc-native-controls` `golf_on`).
pub fn golf_active(read: impl Fn(usize, u32) -> bool) -> bool {
    read(GOLF_LEFT_X, THERE)
        && read(GOLF_LEFT_Y, THERE)
        && read(GOLF_MENU_RS, THERE)
        && read(GOLF_QUIT, THERE)
        && !read(GOLF_RIGHT_X, GONE)
        && !read(WALK_LR, GONE)
}

/// The mouse as the stick that moves the point the cue hits (cable.rs's, one for each way).
#[derive(Clone, Copy, Default)]
pub struct Cue {
    x: crate::cable::Stick,
    y: crate::cable::Stick,
}

impl Cue {
    /// One frame: the mouse's counts (right +, down +), the sensitivity, the frame's length. The
    /// values of (MOVE_LR, MOVE_UD): both 0, or neither (the game moves the ball only then).
    pub fn step(&mut self, (dx, dy): (i32, i32), sensitivity: f32, dt_ms: u64) -> (f32, f32) {
        let (x, y) = (self.x.step(dx, sensitivity, dt_ms), self.y.step(dy, sensitivity, dt_ms));
        match (x != 0.0, y != 0.0) {
            (true, false) => (x, NUDGE),
            (false, true) => (NUDGE, y),
            _ => (x, y),
        }
    }
}

/// As `[pool_ball]`'s keys nudge the other axis.
const NUDGE: f32 = 0.01;

/// The actions Cue's values are for.
pub const CUE: (usize, usize) = (MOVE_LR, MOVE_UD);

// --- Upgraded Pool Aim/Stroke/Tip & Mini-Golf Putt (`jfmmm/jf-pc-native-controls`) ----------------

pub const AIM_DEAD: f32 = 0.24;
pub const AIM_PER_COUNT: f32 = 0.00036;
pub const AIM_FAST_FROM: f32 = 400.0;
pub const AIM_FAST_FULL: f32 = 1200.0;
pub const AIM_FAST_GAIN: f32 = 2.0;
pub const AIM_SMOOTH: f32 = 0.5;
pub const AIM_MIN: f32 = 0.08;
pub const AIM_MAX: f32 = 0.75;
pub const AIM_SPREAD: f32 = 0.025;
pub const AIM_LAG: f32 = 0.06;
pub const MANUAL_BACK: f32 = 40.0;
pub const SWING_SECS: f32 = 1.0;
pub const STROKE_RANGE: f32 = 160.0;
pub const STROKE_FORWARD_GAIN: f32 = 1.6;
pub const STROKE_ARM: f32 = 0.1;
pub const STROKE_SHOT_RATE: f32 = 600.0;
pub const STROKE_RATE_SMOOTH: f32 = 0.5;
pub const SHOT_HOLD_MS: u64 = 120;
pub const TIP_RANGE: f32 = 120.0;
pub const TIP_EASE: f32 = 0.3;
pub const TIP_HOLD_MAX_MS: u64 = 1800;
pub const TIP_PRESS_CENTRE_MS: u64 = 120;

fn sqrt_f32(v: f32) -> f32 {
    if v <= 0.0 {
        return 0.0;
    }
    let mut x = f32::from_bits((v.to_bits() >> 1) + 0x1FBD_1DF5);
    for _ in 0..3 {
        x = 0.5 * (x + v / x);
    }
    x
}

fn hypot_f32(x: f32, y: f32) -> f32 {
    sqrt_f32(x * x + y * y)
}

fn swing_at(secs: f32, swing: f32) -> f32 {
    let phase = (secs / swing) % 2.0;
    if phase < 1.0 { phase } else { 2.0 - phase }
}

/// One frame of pool shot-view input.
#[derive(Clone, Copy, Debug, Default)]
pub struct ShotFrame {
    pub dx: i32,
    pub dy: i32,
    /// LMB held (starts auto-swing, or transitions to manual cue stroke on vertical drag).
    pub fire: bool,
    /// Spin / adjust-cue button held (`E` / `RESET_SPIN`).
    pub tip: bool,
}

/// Outputs driven into pool shot-view actions this frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ShotOut {
    /// Rate-accumulated `AIM_LR` (`0x302`) turn value past deadzone.
    pub aim_x: f32,
    /// Cue stroke Y (`SHOOT_UD` `0x300`: `+` pull back, `-1.0` strike), when active.
    pub stroke_y: Option<f32>,
    /// Cue tip position `(MOVE_LR, MOVE_UD)` in the unit disc when adjusting spin.
    pub tip_xy: Option<[f32; 2]>,
    /// Keep `RESET_SPIN` held briefly after physical release so the game's eased tip arrives.
    pub tip_hold: bool,
}

/// Deadzone-compensated rate aim + hybrid auto-swing / manual stroke + cue-tip ease hold.
#[derive(Clone, Copy, Debug, Default)]
pub struct Shot {
    fired_at: Option<u64>,
    net: f32,
    manual: Option<u64>,
    swing: f32,
    release_shot: Option<u64>,
    stroke: f32,
    armed: bool,
    fwd_rate: f32,
    shot_at: Option<u64>,
    tip: [f32; 2],
    tip_at: [f32; 2],
    tip_was: bool,
    tip_released: Option<u64>,
    tip_pressed: Option<u64>,
    aim_owed: f32,
    aim_fed: f32,
    aim_speed: f32,
    last_ms: Option<u64>,
}

impl Shot {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    fn ease_tip(&mut self, step: f32) {
        let d = [self.tip[0] - self.tip_at[0], self.tip[1] - self.tip_at[1]];
        let dist = hypot_f32(d[0], d[1]);
        if dist <= step {
            self.tip_at = self.tip;
        } else {
            self.tip_at = [self.tip_at[0] + d[0] / dist * step, self.tip_at[1] + d[1] / dist * step];
        }
    }

    fn aim(&mut self, dx: i32, dt: f32) -> f32 {
        self.aim_owed = self.aim_owed.signum() * (self.aim_owed.abs() - self.aim_fed * dt).max(0.0);
        if (dx as f32) * self.aim_owed < 0.0 {
            (self.aim_owed, self.aim_speed) = (0.0, 0.0);
        }
        self.aim_speed += (dx.unsigned_abs() as f32 / dt.max(0.004) - self.aim_speed) * AIM_SMOOTH;
        let fast = ((self.aim_speed - AIM_FAST_FROM) / (AIM_FAST_FULL - AIM_FAST_FROM)).clamp(0.0, 1.0);
        let turn = dx as f32 * AIM_PER_COUNT * (1.0 + (AIM_FAST_GAIN - 1.0) * fast);
        self.aim_owed = (self.aim_owed + turn).clamp(-AIM_MAX * AIM_LAG, AIM_MAX * AIM_LAG);
        let owed = self.aim_owed.abs();
        if owed == 0.0 || owed < AIM_MIN * dt {
            self.aim_fed = 0.0;
            return 0.0;
        }
        self.aim_fed = (owed / AIM_SPREAD.max(dt)).clamp(AIM_MIN, AIM_MAX);
        self.aim_owed.signum() * (AIM_DEAD + (1.0 - AIM_DEAD) * self.aim_fed)
    }

    fn manual_stroke(&mut self, dy: i32, now_ms: u64, dt: f32) {
        let inst = (-dy).max(0) as f32 / dt;
        self.fwd_rate += (inst - self.fwd_rate) * STROKE_RATE_SMOOTH;
        if dy > 0 {
            self.stroke = (self.stroke + dy as f32 / STROKE_RANGE).min(1.0);
        } else if dy < 0 {
            let next = self.stroke + dy as f32 * STROKE_FORWARD_GAIN / STROKE_RANGE;
            if next <= 0.0 && self.armed && self.fwd_rate >= STROKE_SHOT_RATE {
                self.shot_at = Some(now_ms);
            }
            self.stroke = next.max(0.0);
        }
        if self.stroke >= STROKE_ARM {
            self.armed = true;
        } else if self.stroke == 0.0 && self.shot_at.is_none() {
            self.armed = false;
        }
    }

    pub fn step(&mut self, f: ShotFrame, now_ms: u64) -> ShotOut {
        let mut out = ShotOut::default();
        let dt = self
            .last_ms
            .map_or(0.016, |t| now_ms.saturating_sub(t) as f32 / 1000.0)
            .clamp(0.004, 0.1);
        if f.fire {
            if self.fired_at.is_none() {
                (self.release_shot, self.swing) = (None, 0.0);
            }
            let at = *self.fired_at.get_or_insert(now_ms);
            if self.manual.is_none() && !f.tip && !self.tip_was {
                self.swing = swing_at(now_ms.saturating_sub(at) as f32 / 1000.0, SWING_SECS);
            }
        } else {
            if self.fired_at.is_some() && self.manual.is_none() && !self.tip_was {
                self.release_shot = Some(now_ms);
            }
            self.fired_at = None;
            (self.manual, self.net, self.shot_at, self.swing) = (None, 0.0, None, 0.0);
            (self.stroke, self.armed, self.fwd_rate) = (0.0, false, 0.0);
        }
        if f.tip && !self.tip_was {
            (self.tip, self.tip_at, self.tip_released, self.tip_pressed) = ([0.0; 2], [0.0; 2], None, Some(now_ms));
        }
        if f.tip && self.manual.is_none() {
            (self.aim_owed, self.aim_fed, self.aim_speed) = (0.0, 0.0, 0.0);
            self.tip[0] += f.dx as f32 / TIP_RANGE;
            self.tip[1] += f.dy as f32 / TIP_RANGE;
            let len = hypot_f32(self.tip[0], self.tip[1]);
            if len > 1.0 {
                self.tip = [self.tip[0] / len, self.tip[1] / len];
            }
            self.ease_tip(TIP_EASE * dt);
            self.tip_released = None;
            let settling = self.tip_pressed.is_some_and(|t| now_ms.saturating_sub(t) < TIP_PRESS_CENTRE_MS);
            if settling {
                self.tip_at = [0.0; 2];
            }
            out.tip_xy = Some(if settling { [0.0; 2] } else { self.tip });
        } else if !f.tip && (self.tip_was || self.tip_released.is_some()) {
            let since = *self.tip_released.get_or_insert(now_ms);
            self.ease_tip(TIP_EASE * dt);
            let arrived = (self.tip_at[0] - self.tip[0]).abs() < 1e-4 && (self.tip_at[1] - self.tip[1]).abs() < 1e-4;
            if arrived || f.fire || now_ms.saturating_sub(since) > TIP_HOLD_MAX_MS {
                self.tip_released = None;
                self.tip_at = self.tip;
            } else {
                out.tip_hold = true;
                out.tip_xy = Some(self.tip);
                out.aim_x = self.aim(f.dx, dt);
            }
        }
        self.tip_was = f.tip;
        let tipping = (f.tip && self.manual.is_none()) || out.tip_hold;
        if tipping {
            self.net = 0.0;
        } else if f.fire {
            (self.aim_owed, self.aim_fed, self.aim_speed) = (0.0, 0.0, 0.0);
            match self.manual {
                None => {
                    self.net += f.dy as f32;
                    if self.net.abs() >= MANUAL_BACK {
                        self.manual = Some(now_ms);
                        self.stroke = self.swing.clamp(0.0, 1.0);
                        (self.armed, self.fwd_rate, self.shot_at) = (self.stroke >= STROKE_ARM, 0.0, None);
                    }
                }
                Some(_) if self.shot_at.is_none() => self.manual_stroke(f.dy, now_ms, dt),
                Some(_) => {}
            }
        } else {
            out.aim_x = self.aim(f.dx, dt);
        }
        self.last_ms = Some(now_ms);
        if self.fired_at.is_some() && !tipping {
            let y = match (self.manual, self.shot_at) {
                (None, _) => self.swing,
                (Some(_), None) => self.stroke,
                (Some(_), Some(t)) if now_ms.saturating_sub(t) < SHOT_HOLD_MS => -1.0,
                (Some(_), Some(_)) => 0.0,
            };
            out.stroke_y = Some(y);
        } else if let Some(t) = self.release_shot {
            if now_ms.saturating_sub(t) < SHOT_HOLD_MS {
                out.stroke_y = Some(-1.0);
            } else {
                self.release_shot = None;
            }
        }
        out
    }
}

/// Mini-golf putt strike: LMB hold auto-swings power; release or a fast forward mouse push strikes
/// with a `120 ms` full-forward `-1.0` pulse (`jfmmm/jf-pc-native-controls` `Putt`).
#[derive(Clone, Copy, Debug, Default)]
pub struct Putt {
    fired_at: Option<u64>,
    last_ms: Option<u64>,
    fwd_rate: f32,
    pushed: f32,
    struck: Option<u64>,
}

impl Putt {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn step(&mut self, dy: i32, fire: bool, now_ms: u64) -> Option<f32> {
        let dt = self
            .last_ms
            .map_or(0.016, |t| now_ms.saturating_sub(t) as f32 / 1000.0)
            .clamp(0.004, 0.1);
        self.last_ms = Some(now_ms);
        if fire {
            if self.fired_at.is_none() {
                (self.fwd_rate, self.pushed, self.struck) = (0.0, 0.0, None);
            }
            let held = now_ms.saturating_sub(*self.fired_at.get_or_insert(now_ms)) as f32 / 1000.0;
            let inst = dy.min(0).unsigned_abs() as f32 / dt;
            self.fwd_rate += (inst - self.fwd_rate) * STROKE_RATE_SMOOTH;
            self.pushed = if self.fwd_rate >= STROKE_SHOT_RATE { self.pushed - dy.min(0) as f32 } else { 0.0 };
            if self.struck.is_none() && self.pushed >= MANUAL_BACK && held >= STROKE_ARM * SWING_SECS {
                self.struck = Some(now_ms);
            }
            if self.struck.is_none() {
                return Some(swing_at(held, SWING_SECS));
            }
        } else if self.fired_at.take().is_some() {
            self.struck.get_or_insert(now_ms);
        }
        let striking = self.struck.is_some_and(|t| now_ms.saturating_sub(t) < SHOT_HOLD_MS);
        if striking { Some(-1.0) } else { fire.then_some(0.0) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_modes_are_told_by_the_reads() {
        #[derive(Debug, PartialEq)]
        struct Mode { placing: bool, shot: bool, adjusting: bool }
        let mode = |ids: &'static [usize]| {
            let read = |id: usize, _: u32| ids.contains(&id);
            Mode { placing: placing(read), shot: shot(read), adjusting: adjusting(read) }
        };
        const NONE: Mode = Mode { placing: false, shot: false, adjusting: false };
        // As logged.
        assert_eq!(mode(&[MOVE_UD, MOVE_LR, 0x301, AIM_LR, WALK_LR, 0x42]), Mode { placing: true, ..NONE });
        assert_eq!(mode(&[SPRINT, 0x300, AIM_LR, RESET_SPIN, SET_POWER]), Mode { shot: true, ..NONE });
        assert_eq!(mode(&[SPRINT, MOVE_UD, MOVE_LR, AIM_LR, RESET_SPIN]), Mode { shot: true, adjusting: true, ..NONE });
        assert_eq!(mode(&[MOVE_UD, MOVE_LR, 0x301, WALK_LR, 0x42]), NONE, "walking round the table");
        assert_eq!(mode(&[SPRINT, WALK_LR, 0x42]), NONE, "on foot");
        assert_eq!(mode(&[]), NONE);
        let all = |_: usize, _: u32| true;
        assert!(!placing(all) && !shot(all) && !adjusting(all), "nearly everything at once");
    }

    #[test]
    fn the_mouse_moves_the_cue_both_ways() {
        let step = |d| Cue::default().step(d, 1.0, 16);
        assert_eq!(step((0, 0)), (0.0, 0.0));
        // Right and down are +, as the stick's; a straight move still moves the other axis a hair.
        assert_eq!(step((200, 0)), (1.0, NUDGE));
        assert_eq!(step((0, -200)), (NUDGE, -1.0));
        assert_eq!(step((-200, 200)), (-1.0, 1.0));
    }

    #[test]
    fn pool_shot_auto_swings_manual_strokes_and_rate_aims_cleanly() {
        let mut s = Shot::default();
        let aim = s.step(ShotFrame { dx: 12, ..ShotFrame::default() }, 100);
        assert!(aim.aim_x >= 0.3 && aim.stroke_y.is_none());
        // Hold LMB -> auto-swing power climbs, release fires 120 ms strike (-1.0).
        let mut t = 116;
        let mut out = ShotOut::default();
        for _ in 0..32 {
            out = s.step(ShotFrame { fire: true, ..ShotFrame::default() }, t);
            t += 16;
        }
        assert!(out.stroke_y.unwrap() > 0.4);
        assert_eq!(s.step(ShotFrame::default(), t).stroke_y, Some(-1.0));
        assert_eq!(s.step(ShotFrame::default(), t + SHOT_HOLD_MS + 16).stroke_y, None);

        // Pulling back past MANUAL_BACK switches to manual stroke; fast push forward shoots.
        let mut s2 = Shot::default();
        let mut t = 1000;
        for _ in 0..10 {
            s2.step(ShotFrame { dy: 10, fire: true, ..ShotFrame::default() }, t);
            t += 16;
        }
        let mut struck = false;
        for _ in 0..15 {
            if s2.step(ShotFrame { dy: -40, fire: true, ..ShotFrame::default() }, t).stroke_y == Some(-1.0) {
                struck = true;
            }
            t += 16;
        }
        assert!(struck);
    }

    #[test]
    fn mini_golf_detection_and_putt_strike_on_release_or_fast_push() {
        let on = |ids: &'static [usize]| golf_active(|id, _| ids.contains(&id));
        assert!(on(&[GOLF_LEFT_X, GOLF_LEFT_Y, GOLF_MENU_RS, GOLF_QUIT]));
        assert!(!on(&[GOLF_LEFT_X, GOLF_LEFT_Y, GOLF_MENU_RS, GOLF_QUIT, GOLF_RIGHT_X]));
        assert!(!on(&[GOLF_LEFT_X, GOLF_LEFT_Y, GOLF_MENU_RS, GOLF_QUIT, WALK_LR]));

        let mut p = Putt::default();
        let mut t = 100;
        for _ in 0..40 {
            assert!(p.step(0, true, t).unwrap() >= 0.0);
            t += 16;
        }
        assert_eq!(p.step(0, false, t), Some(-1.0));
        assert_eq!(p.step(0, false, t + SHOT_HOLD_MS), None);

        // Fast forward mouse push strikes once while fire stays held.
        let mut p2 = Putt::default();
        let mut t = 500;
        for _ in 0..20 {
            p2.step(0, true, t);
            t += 16;
        }
        let mut hit = false;
        for _ in 0..10 {
            if p2.step(-30, true, t) == Some(-1.0) {
                hit = true;
            }
            t += 16;
        }
        assert!(hit);
    }
}
