//! Built-in Rewind Time (12-second rolling ring buffer, `RewindVI`-inspired) for Solstice VI.
//!
//! Records player/vehicle coordinates, rotation, velocity, heading, and health at 20 Hz (`50 ms`
//! cadence, 240 samples = 12.0 s, ~11 KiB RAM) using exclusively `scrThread`-free `1.0.2.1`
//! natives. Lets the player rewind 3 s, 5 s, or 10 s instantaneously at any moment.
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::*};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Sampling cadence (`50 ms` = `20 Hz`).
pub const SAMPLE_INTERVAL_MS: u64 = 50;
/// Maximum stored samples (`240 * 50 ms = 12.0 s`).
pub const MAX_SAMPLES: usize = 240;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    pub coords: [f32; 3],
    pub rot: [f32; 3],
    pub vel: [f32; 3],
    pub heading: f32,
    pub health: u32,
    pub in_vehicle: bool,
}

static RECORDING: AtomicBool = AtomicBool::new(true);
/// Pending rewind request in seconds (`0` = none).
static ASK_REWIND_SECS: AtomicU8 = AtomicU8::new(0);
static RING: Mutex<VecDeque<Sample>> = Mutex::new(VecDeque::new());

fn ring_lock() -> std::sync::MutexGuard<'static, VecDeque<Sample>> {
    RING.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn recording() -> bool {
    RECORDING.load(Acquire)
}

pub fn set_recording(on: bool) {
    RECORDING.store(on, Release);
    if !on {
        ring_lock().clear();
    }
}

/// Queues a rewind of `secs` seconds (`1..=12`).
pub fn request_rewind(secs: u8) {
    ASK_REWIND_SECS.store(secs.clamp(1, 12), Release);
}

/// How many seconds of history are currently buffered (`0.0..=12.0`).
pub fn buffered_secs() -> f32 {
    ring_lock().len() as f32 * (SAMPLE_INTERVAL_MS as f32 / 1000.0)
}

/// Pushes a fresh sample into the rolling 12-second buffer.
pub fn push(sample: Sample) {
    if !sample.coords.iter().all(|v| v.is_finite()) {
        return;
    }
    let mut ring = ring_lock();
    if ring.len() >= MAX_SAMPLES {
        ring.pop_front();
    }
    ring.push_back(sample);
}

/// Pops back `secs` seconds (`secs * 20` samples) from the ring buffer, returning the target sample
/// and trimming all newer samples so chained rewinds walk further back cleanly!
pub fn pop_back_secs(secs: u8) -> Option<Sample> {
    let mut ring = ring_lock();
    if ring.is_empty() {
        return None;
    }
    let steps = (usize::from(secs) * 1000 / SAMPLE_INTERVAL_MS as usize).max(1);
    let target_idx = ring.len().saturating_sub(steps + 1);
    let sample = *ring.get(target_idx)?;
    ring.truncate(target_idx + 1);
    Some(sample)
}

pub(super) fn take_pending_rewind() -> Option<u8> {
    let s = ASK_REWIND_SECS.swap(0, AcqRel);
    (s > 0).then_some(s)
}

pub(super) fn should_sample(now: Instant, last: &mut Option<Instant>) -> bool {
    if !recording() {
        return false;
    }
    if last.is_none_or(|at| now.duration_since(at) >= Duration::from_millis(SAMPLE_INTERVAL_MS)) {
        *last = Some(now);
        true
    } else {
        false
    }
}

pub(super) fn has_work() -> bool {
    recording() || ASK_REWIND_SECS.load(Relaxed) > 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(x: f32) -> Sample {
        Sample { coords: [x, 0.0, 10.0], rot: [0.0; 3], vel: [0.0; 3], heading: 90.0, health: 200, in_vehicle: false }
    }

    #[test]
    fn ring_caps_at_12_seconds_and_rewinds_accurately() {
        ring_lock().clear();
        for i in 0..300 {
            push(mk(i as f32));
        }
        assert_eq!(ring_lock().len(), MAX_SAMPLES);
        assert!((buffered_secs() - 12.0).abs() < 0.01);

        // Latest sample is x = 299. Rewind 3s (60 samples back) -> x = 239.
        let s3 = pop_back_secs(3).expect("rewind 3s");
        assert!((s3.coords[0] - 239.0).abs() < 1e-4);

        // Chained rewind 5s (100 samples back) -> x = 139.
        let s5 = pop_back_secs(5).expect("rewind 5s");
        assert!((s5.coords[0] - 139.0).abs() < 1e-4);

        // Rewind past start clamps cleanly to oldest buffered sample (x = 60).
        let oldest = pop_back_secs(10).expect("clamp oldest");
        assert!((oldest.coords[0] - 60.0).abs() < 1e-4);
        ring_lock().clear();
    }
}
