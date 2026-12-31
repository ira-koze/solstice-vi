//! Meditation shows both script axis pairs after its two trigger gauges. Other activities use
//! the same script actions, so their reads alone must never take over the camera.
pub const LEFT_X: usize = 0x2B9;
pub const LEFT_Y: usize = 0x2BA;
pub const RIGHT_X: usize = 0x2BB;
pub const RIGHT_Y: usize = 0x2BC;
pub const AXES: [usize; 4] = [LEFT_X, LEFT_Y, RIGHT_X, RIGHT_Y];

const LEFT: &str = "INPUTHC_0x1f8eef84,INPUTHC_0x5418d8ab";
const RIGHT: &str = "INPUTHC_0xa6b769e9,INPUTHC_0x27a5ebc0";

#[derive(Default)]
pub struct Gauges {
    slots: [Option<(usize, u32)>; 2],
}

impl Gauges {
    pub const fn new() -> Self {
        Self { slots: [None; 2] }
    }

    pub fn observe(&mut self, component: usize, slot: usize, token: Option<&str>, frame: u32) {
        if token == Some([LEFT, RIGHT][slot]) {
            self.slots[slot] = Some((component, frame));
        } else if self.slots[slot].is_some_and(|(owner, _)| owner == component) {
            self.slots[slot] = None;
        }
    }

    /// The HUD updates the two slots separately. Their exact tokens start capture;
    /// subsequent axis reads sustain it even if the neutral right stick isn't polled.
    pub fn active(&self, frame: u32, was_active: bool, axis_read: bool) -> bool {
        let [Some((_, left)), Some((_, right))] = self.slots else { return false };
        // The HUD appears before the script begins polling. Allow that transition
        // only after both cues have started capture.
        let grace = if was_active { 60 } else { 12 };
        (frame.wrapping_sub(left) <= grace && frame.wrapping_sub(right) <= grace)
            || (was_active && axis_read)
    }
}

/// Spring-back mouse & ramped WASD tuning for meditation balance sticks (adapted from
/// `jfmmm/jf-pc-native-controls` `native_meditation.rs`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StickTuning {
    /// Mouse counts for a full stick push.
    pub reach: f32,
    /// Exponential decay time constant (ms) for a resting mouse to spring back.
    pub rest_ms: f32,
    /// Ramp time (ms) for WASD keys to lean from neutral to full push.
    pub lean_ms: f32,
}

impl Default for StickTuning {
    fn default() -> Self {
        Self { reach: 50.0, rest_ms: 250.0, lean_ms: 200.0 }
    }
}

const LEAST: f32 = 0.02;
const BESIDE: f32 = 0.005;
const LONGEST_MS: u64 = 50;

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

/// Fast `e^x` approximation for `x <= 0` (exact to < 1e-4 across `[-10, 0]`).
fn exp_neg(x: f32) -> f32 {
    if x <= -12.0 {
        return 0.0;
    }
    // 4-term Padé/Taylor with range halving: exp(x) = (exp(x/4))^4.
    let s = x * 0.25;
    let p = 1.0 + s * (1.0 + s * (0.5 + s * (1.0 / 6.0 + s / 24.0)));
    let p2 = p * p;
    (p2 * p2).clamp(0.0, 1.0)
}

fn within(at: [f32; 2]) -> [f32; 2] {
    let len = hypot_f32(at[0], at[1]);
    if len > 1.0 { [at[0] / len, at[1] / len] } else { at }
}

/// Smooth thumb-like virtual stick for meditation (spring-return mouse or ramped WASD).
#[derive(Clone, Copy, Debug, Default)]
pub struct Stick {
    at: [f32; 2],
    last_ms: Option<u64>,
}

impl Stick {
    pub const fn new() -> Self {
        Self { at: [0.0; 2], last_ms: None }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    fn dt_ms(&mut self, now_ms: u64) -> Option<u64> {
        self.last_ms.replace(now_ms).map(|last| now_ms.saturating_sub(last).min(LONGEST_MS))
    }

    /// One frame of raw mouse deltas `(dx, dy)` (+ right, + down); drops stale counts on frame 1.
    pub fn mouse(&mut self, (dx, dy): (i32, i32), now_ms: u64, t: &StickTuning) -> [f32; 2] {
        let Some(dt) = self.dt_ms(now_ms) else { return [0.0; 2] };
        let kept = exp_neg(-(dt as f32) / t.rest_ms.max(1.0));
        self.at = within([self.at[0] * kept + dx as f32 / t.reach, self.at[1] * kept + dy as f32 / t.reach]);
        self.push()
    }

    /// One frame of digital WASD axes (`-1.0`, `0.0`, or `1.0`).
    pub fn keys(&mut self, target: [f32; 2], now_ms: u64, t: &StickTuning) -> [f32; 2] {
        let step = self.dt_ms(now_ms).unwrap_or(0) as f32 / t.lean_ms.max(1.0);
        let to = within(target);
        for (at, to) in self.at.iter_mut().zip(to) {
            *at += (to - *at).clamp(-step, step);
        }
        self.push()
    }

    fn push(&self) -> [f32; 2] {
        if hypot_f32(self.at[0], self.at[1]) < LEAST {
            return [0.0; 2];
        }
        self.at.map(|v| if v.abs() < BESIDE { BESIDE } else { v })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staggered_gauges_arm_once_and_left_axis_reads_sustain_capture() {
        let mut g = Gauges::new();
        g.observe(1, 0, Some(LEFT), 100);
        g.observe(2, 1, Some("SCRIPT_RT"), 100);
        assert!(!g.active(100, false, true));
        g.observe(2, 1, Some(RIGHT), 101);
        assert!(g.active(101, false, false));
        g.observe(3, 0, None, 102);
        assert!(g.active(150, true, false));
        assert!(g.active(162, true, true));
        assert!(!g.active(163, true, false));
        assert!(!g.active(164, false, true));
        g.observe(2, 1, None, 165);
        assert!(!g.active(165, true, true));
    }

    #[test]
    fn meditation_stick_springs_back_and_wasd_ramps_smoothly() {
        let t = StickTuning::default();
        let mut s = Stick::new();
        // Frame 1 drops stale camera counts.
        assert_eq!(s.mouse((9000, 0), 100, &t), [0.0; 2]);
        let half = s.mouse((25, 0), 116, &t);
        assert!((half[0] - 0.5).abs() < 0.02, "{half:?}");
        assert!(half[1] != 0.0 && half[1].abs() <= BESIDE);
        let far = s.mouse((9000, 9000), 132, &t);
        assert!(hypot_f32(far[0], far[1]) <= 1.002);
        for i in 1..=200 {
            s.mouse((0, 0), 132 + i * 16, &t);
        }
        assert_eq!(s.mouse((0, 0), 132 + 201 * 16, &t), [0.0; 2]);

        let mut ks = Stick::new();
        assert_eq!(ks.keys([1.0, 0.0], 1000, &t), [0.0; 2]);
        let mid = ks.keys([1.0, 0.0], 1050, &t);
        assert!((mid[0] - 0.25).abs() < 0.02, "{mid:?}");
        for i in 1..=10 {
            ks.keys([1.0, 0.0], 1050 + i * 25, &t);
        }
        assert!((ks.keys([1.0, 0.0], 1325, &t)[0] - 1.0).abs() < 0.01);
    }
}
