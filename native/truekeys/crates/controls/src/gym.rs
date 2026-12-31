//! Home gym equipment (bench press, pull-ups, squats, deadlifts, kettlebell) with the mouse,
//! adapted from `jfmmm/jf-pc-native-controls` (`native_gym.rs`) for TrueKeys.
//!
//! Holding RMB anchors the set (`Tuning::start`); moving the mouse UP applies full lift force
//! (`1.0`), moving DOWN lowers smoothly at `Tuning::floor` and fades linearly to `0.0` at
//! `-Tuning::reach` (drop). LMB taps `INPUT_SCRIPT_RDOWN` (A: cardio / push harder) so every
//! gym machine plays cleanly one-handed without opening the `LAlt` pressure meter.

/// `INPUT_SCRIPT_LT` & `INPUT_SCRIPT_RT`: trigger depth read throughout a weight set.
pub const SCRIPT_LT: usize = 0x2C3;
pub const SCRIPT_RT: usize = 0x2C4;
/// `INPUT_SCRIPT_RDOWN` (Xbox A: cardio sprint / push harder).
pub const SCRIPT_RDOWN: usize = 0x2BE;
/// `INPUT_MINIGAME_QUIT`: read during gym sets (and not during normal walking).
pub const MINIGAME_QUIT: usize = 0x28A;
/// Safe-drill-only marker (`INPUT_SCRIPT_PAD_DOWN`) and meditation right stick (`0x2BB`/`0x2BC`),
/// plus normal walking (`MOVE_LR` / `SPRINT`), which veto gym mode.
const DRILL_DOWN: usize = 0x2C8;
const MED_RX: usize = 0x2BB;
const MED_RY: usize = 0x2BC;
const WALK_LR: usize = 0x41;
const SPRINT: usize = 0x30;

pub fn watches_action(id: usize) -> bool {
    matches!(
        id,
        SCRIPT_LT | SCRIPT_RT | SCRIPT_RDOWN | MINIGAME_QUIT | DRILL_DOWN | MED_RX | MED_RY | WALK_LR | SPRINT
    )
}

/// True when the game is polling a gym equipment set (and NOT the safe drill, meditation, or
/// normal on-foot freeroam).
pub fn active(read: impl Fn(usize, u32) -> bool) -> bool {
    read(SCRIPT_LT, 20)
        && read(SCRIPT_RT, 20)
        && read(MINIGAME_QUIT, 20)
        && ![DRILL_DOWN, MED_RX, MED_RY, WALK_LR, SPRINT].iter().any(|&id| read(id, 6))
}

/// Anchor-based mouse lift/lower tuning.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tuning {
    /// Initial trigger force when RMB is first pressed (anchor).
    pub start: f32,
    /// Controlled lowering force just below the anchor.
    pub floor: f32,
    /// Fraction of downward `reach` held at `floor` before fading linearly to `0.0`.
    pub fade: f32,
    /// Vertical mouse-count clamp above and below the anchor.
    pub reach: f32,
    /// `+1.0`: mouse up = full lift force; `-1.0`: inverted.
    pub up_sign: f32,
}

impl Default for Tuning {
    fn default() -> Self {
        Self { start: 0.1, floor: 0.05, fade: 0.5, reach: 120.0, up_sign: 1.0 }
    }
}

/// Per-set mouse lift/lower state.
#[derive(Clone, Copy, Debug, Default)]
pub struct Gym {
    force: Option<f32>,
    offset: f32,
}

impl Gym {
    pub const fn new() -> Self {
        Self { force: None, offset: 0.0 }
    }

    pub fn reset(&mut self) {
        self.force = None;
        self.offset = 0.0;
    }

    #[cfg(test)]
    pub fn offset(&self) -> f32 {
        self.offset
    }

    /// Advances one frame while RMB is held in a gym set (`dy`: mouse delta, `+` down).
    /// Returns the analog trigger depth `[0.0, 1.0]` fed to `SCRIPT_LT` and `SCRIPT_RT`.
    pub fn step(&mut self, dy: i32, t: &Tuning) -> f32 {
        // Drop stale camera counts accumulated before RMB went down.
        let Some(f) = self.force else {
            self.force = Some(t.start);
            self.offset = 0.0;
            return t.start;
        };
        self.offset = (self.offset - t.up_sign * dy as f32).clamp(-t.reach, t.reach);
        let next = if self.offset > 0.0 {
            1.0
        } else if self.offset < 0.0 {
            let deep = -self.offset / t.reach;
            if deep <= t.fade {
                t.floor
            } else {
                t.floor * (1.0 - (deep - t.fade) / (1.0 - t.fade)).max(0.0)
            }
        } else {
            f
        };
        self.force = Some(next);
        next
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_matches_gym_and_excludes_drill_meditation_and_walking() {
        let with = |ids: &'static [usize]| active(|id, _| ids.contains(&id));
        assert!(with(&[SCRIPT_LT, SCRIPT_RT, MINIGAME_QUIT]));
        assert!(with(&[SCRIPT_LT, SCRIPT_RT, MINIGAME_QUIT, SCRIPT_RDOWN]));
        assert!(!with(&[SCRIPT_LT, SCRIPT_RT, MINIGAME_QUIT, DRILL_DOWN]));
        assert!(!with(&[SCRIPT_LT, SCRIPT_RT, MINIGAME_QUIT, MED_RX]));
        assert!(!with(&[SCRIPT_LT, SCRIPT_RT, MINIGAME_QUIT, WALK_LR]));
        assert!(!with(&[SCRIPT_LT, SCRIPT_RT, MINIGAME_QUIT, SPRINT]));
        assert!(!with(&[SCRIPT_LT, SCRIPT_RT]));
    }

    #[test]
    fn anchor_lift_controlled_lower_and_drop_match_tuning() {
        let t = Tuning::default();
        let mut g = Gym::new();
        assert_eq!(g.step(-9000, &t), t.start);
        assert_eq!(g.step(0, &t), t.start);
        assert_eq!(g.step(-1, &t), 1.0);
        assert_eq!(g.step(0, &t), 1.0);
        assert_eq!(g.step(-5000, &t), 1.0);
        assert_eq!(g.offset(), t.reach);
        assert_eq!(g.step(t.reach as i32 - 1, &t), 1.0);
        assert_eq!(g.step(2, &t), t.floor);
        let fade = (t.fade * t.reach) as i32;
        assert_eq!(g.step(fade - 1, &t), t.floor);
        let mid = g.step(30, &t);
        assert!(mid > 0.0 && mid < t.floor, "{mid}");
        assert_eq!(g.step(5000, &t), 0.0);
        g.reset();
        assert_eq!(g.step(0, &t), t.start);
        assert_eq!(g.offset(), 0.0);
    }
}
