//! Critically-damped spring interpolation for 2027 Solstice Obsidian Pro micro-motion.
//!
//! Used by F1 Control Center and F4 Native Trainer / Vehicle Photo Showroom for smooth,
//! interruptible active-row highlight travel, sliding tab indicators, and subtle card
//! hover elevation. Logical input commits instantaneously (0 ms latency); only visual
//! presentation glides to the target over ~140–190 ms with zero overshoot, and stops
//! repainting immediately upon settling so idle CPU cost stays 0%.

use std::time::Instant;

/// Critically-damped 1D spring (zeta = 1.0, exact closed-form analytical step).
#[derive(Clone, Copy, Debug)]
pub(in crate::panels) struct Spring {
    value: f32,
    velocity: f32,
    target: f32,
    omega: f32,
    epsilon: f32,
    initialized: bool,
    last_step: Option<Instant>,
}

impl Spring {
    /// Creates a fast, crisp UI spring (`omega = 30.0 rad/s` settles in ~160 ms, zero overshoot).
    pub(in crate::panels) const fn new(omega: f32, epsilon: f32) -> Self {
        Self {
            value: 0.0,
            velocity: 0.0,
            target: 0.0,
            omega,
            epsilon,
            initialized: false,
            last_step: None,
        }
    }

    /// Standard menu row / tab highlight travel spring (~145 ms critically damped, zero overshoot).
    pub(in crate::panels) const fn highlight() -> Self {
        Self::new(34.0, 0.35)
    }

    /// Subtle normalized 0..1 hover / card elevation spring (~140 ms).
    pub(in crate::panels) const fn unit() -> Self {
        Self::new(34.0, 0.005)
    }

    /// Teleports immediately to `v` with zero velocity (used on open, tab/page switch, or scroll jump).
    pub(in crate::panels) fn snap(&mut self, v: f32, now: Instant) {
        self.value = v;
        self.target = v;
        self.velocity = 0.0;
        self.initialized = true;
        self.last_step = Some(now);
    }

    /// Sets a new logical target while preserving live position & velocity for seamless retargeting.
    /// On the very first call before initialization, snaps immediately so initial renders are crisp.
    pub(in crate::panels) fn retarget(&mut self, target: f32, now: Instant) {
        if !self.initialized {
            self.snap(target, now);
            return;
        }
        self.target = target;
        if self.last_step.is_none() {
            self.last_step = Some(now);
        }
    }

    /// Advances the spring analytically by elapsed time since the previous step (clamped to 50 ms
    /// so frame hitches never overshoot or stall) and returns the live presentation value.
    pub(in crate::panels) fn step(&mut self, now: Instant) -> f32 {
        if !self.initialized {
            self.snap(self.target, now);
            return self.value;
        }
        let dt = self
            .last_step
            .map_or(0.0, |prev| now.saturating_duration_since(prev).as_secs_f32())
            .clamp(0.0, 0.05);
        self.last_step = Some(now);
        self.step_dt(dt)
    }

    /// Advances by an explicit `dt` in seconds (exact analytical critically-damped solution).
    pub(in crate::panels) fn step_dt(&mut self, dt: f32) -> f32 {
        if !self.initialized {
            self.value = self.target;
            self.velocity = 0.0;
            self.initialized = true;
            return self.value;
        }
        let disp = self.value - self.target;
        let vel_tol = self.epsilon * self.omega * 0.6;
        if disp.abs() <= self.epsilon && self.velocity.abs() <= vel_tol {
            self.value = self.target;
            self.velocity = 0.0;
            return self.value;
        }
        if dt <= 0.0 {
            return self.value;
        }
        let w = self.omega;
        let decay = (-w * dt).exp();
        let coeff = self.velocity + w * disp;
        let next_disp = (disp + coeff * dt) * decay;
        let next_vel = (self.velocity - w * coeff * dt) * decay;
        self.value = self.target + next_disp;
        self.velocity = next_vel;
        if next_disp.abs() <= self.epsilon && next_vel.abs() <= vel_tol {
            self.value = self.target;
            self.velocity = 0.0;
        }
        self.value
    }

    /// Current presentation value without advancing time.
    pub(in crate::panels) fn value(&self) -> f32 {
        self.value
    }

    /// True while the visual presentation is still gliding toward `target`.
    pub(in crate::panels) fn is_moving(&self) -> bool {
        if !self.initialized {
            return false;
        }
        let vel_tol = self.epsilon * self.omega * 0.6;
        (self.value - self.target).abs() > self.epsilon || self.velocity.abs() > vel_tol
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn critically_damped_spring_converges_without_overshoot_and_goes_idle() {
        let mut s = Spring::highlight();
        let t0 = Instant::now();
        s.snap(0.0, t0);
        assert!(!s.is_moving());

        s.retarget(100.0, t0);
        assert!(s.is_moving());
        let mut prev = 0.0;
        for _ in 0..16 {
            let v = s.step_dt(0.016);
            assert!(v >= prev - 1e-4, "must advance monotonically: {prev} -> {v}");
            assert!(v <= 100.001, "critically damped spring must never overshoot: {v}");
            prev = v;
        }
        assert!((s.value() - 100.0).abs() <= 0.35);
        // Settles cleanly to idle within ~280 ms so zero idle repaints occur.
        for _ in 0..4 {
            s.step_dt(0.016);
        }
        assert!(!s.is_moving());
        assert_eq!(s.value(), 100.0);
    }

    #[test]
    fn mid_flight_retargeting_is_continuous_and_interruptible() {
        let mut s = Spring::highlight();
        let t0 = Instant::now();
        s.snap(0.0, t0);
        s.retarget(120.0, t0);
        let mid = s.step_dt(0.032);
        assert!(mid > 10.0 && mid < 100.0);

        // Interrupt mid-flight back to 20.0 — presentation starts continuously from `mid`.
        s.retarget(20.0, t0);
        assert_eq!(s.value(), mid);
        for _ in 0..25 {
            s.step_dt(0.016);
        }
        assert!(!s.is_moving());
        assert_eq!(s.value(), 20.0);
    }
}
