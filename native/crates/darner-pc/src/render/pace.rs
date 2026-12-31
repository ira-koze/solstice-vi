//! When the engine's frames begin and its pictures may be shown (`docs/PC_RENDER.md`, "Pace").
//!
//! The engine tells its device how long a frame is to be and then waits for events: the beginning of the next frame, which it only looks at and
//! goes on without, and the turn of the screen's picture, for which it does wait before each present. That holds it to its rate. Here one clock
//! stands for all of them. It ticks once in the length of a frame, counted from its start, so that being late once does not add up; and an event
//! happens once a tick, so no two waits for the same one end on one tick.
use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, INFINITE, SetWaitableTimer, TIMER_ALL_ACCESS, WaitForSingleObject,
};

/// What a wait of the engine's is for: that one counts its frames.
const FRAME: u32 = 0;
/// The engine begins its frame although the wait's time was up.
const BEGINS_ANYWAY: u32 = 2;
/// The shortest frame the engine asks for.
const SIXTIETH: Duration = Duration::from_micros(16_667);
/// Fallback spin margin when a high-resolution waitable timer is unavailable.
const AWAKE: Duration = Duration::from_micros(1500);
/// Adaptive spin-tail bounds when backed by `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`.
/// Windows 11 high-res waitable timers wake on a ~500 us OS tick quantum, so keeping the
/// spin-tail >= 550 us and skipping timer sleeps shorter than 600 us eliminates p99 1-quantum
/// overshoots at 80-165 Hz VRR.
const SPIN_MIN: Duration = Duration::from_micros(550);
const SPIN_INIT: Duration = Duration::from_micros(650);
const SPIN_MAX: Duration = Duration::from_micros(1400);
const MIN_TIMER_SLEEP: Duration = Duration::from_micros(600);
/// Remaining slack thresholds for adapting the spin-tail margin without wasting CPU cores.
const SPIN_LOW_SLACK: Duration = Duration::from_micros(120);
const SPIN_HIGH_SLACK: Duration = Duration::from_micros(750);
const SPIN_TRIM_STEP: Duration = Duration::from_micros(15);
const SPIN_MISS_PAD: Duration = Duration::from_micros(60);

/// Parses `DARNER_PACE_REPHASE` (default ON; `"0"`, `"off"`, `"false"`, `"no"` disable).
fn parse_rephase_flag(raw: Option<&str>) -> bool {
    match raw.map(str::trim) {
        Some(v) if v == "0" || v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("no") => false,
        _ => true,
    }
}

/// Whether post-hitch smooth re-phasing is enabled (`DARNER_PACE_REPHASE=0` disables).
fn rephase_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let on = parse_rephase_flag(std::env::var("DARNER_PACE_REPHASE").ok().as_deref());
        if !on {
            tracing::info!("PC renderer: pace post-hitch re-phasing disabled (DARNER_PACE_REPHASE=0)");
        }
        on
    })
}
/// While more than this is left of a wait, it is looked every so often whether the player is back ([`super::idle`]).
const LONG: Duration = Duration::from_millis(40);
const LOOK: Duration = Duration::from_millis(8);

/// How long a frame is when the engine asks for `asked` and the player wants at most `cap` of them a second. The engine's own settings end at 60,
/// so what is as short as that is as short as the player likes; what it wants longer (a film of 30 pictures a second) stays so.
fn length(asked: Duration, cap: Option<u32>) -> Duration {
    match cap.filter(|&c| c > 0).map(|c| Duration::from_secs(1) / c) {
        Some(least) if asked > SIXTIETH => asked.max(least),
        Some(least) => least,
        None => asked,
    }
}

/// Applies the FreeSync / G-Sync VRR ceiling floor (`1 / (refresh_hz - 3.0)`, e.g. `6.173 ms` / `162 Hz` on `165 Hz`)
/// whenever `ALLOW_TEARING` is active on a high-refresh VRR display, preventing uncapped / `>= 165` caps from tearing above VRR.
fn length_with_vrr(asked: Duration, cap: Option<u32>, vrr_floor: Option<Duration>) -> Duration {
    let base = length(asked, cap);
    match vrr_floor {
        Some(vrr) if base < vrr => vrr,
        _ => base,
    }
}

struct Clock {
    asked: Duration,
    /// The length of a frame now, since when, and the tick that was then.
    every: Duration,
    since: Instant,
    first: u64,
    /// The tick the last wait for each event ended on.
    last: [u64; 3],
    /// Consecutive blocking catch-up waits (`left == 0`) on the present pacing event (`2`),
    /// suppressing 80% bogus rephase churn when sustained GPU-bound below the frame-rate cap.
    late_streak: u32,
    /// Timestamp of the last completed blocking present wait while GPU-bound (`late_streak >= 2`),
    /// used to re-anchor cleanly once when frame times drop back into cap-paced territory.
    last_gpu_bound_end: Option<Instant>,
}

impl Clock {
    const fn with_start(every: Duration, since: Instant) -> Clock {
        Clock { asked: every, every, since, first: 0, last: [0; 3], late_streak: 0, last_gpu_bound_end: None }
    }

    /// Frames are `every` long from `now` on.
    fn set(&mut self, every: Duration, now: Instant) {
        // (Ticks only count up.)
        let first = self.last.into_iter().max().unwrap_or(0);
        (self.every, self.since, self.first, self.late_streak, self.last_gpu_bound_end) = (every, now, first, 0, None);
    }

    /// How far past the due tick `event` arrived (`Duration::ZERO` if on time or first wait).
    fn overrun(&self, event: usize, now: Instant) -> Duration {
        let last = self.last[event];
        if last < self.first {
            return Duration::ZERO;
        }
        let due_offset_ns = u128::from(last + 1 - self.first) * self.every.as_nanos().max(1);
        let gone_ns = now.saturating_duration_since(self.since).as_nanos();
        Duration::from_nanos(u64::try_from(gone_ns.saturating_sub(due_offset_ns)).unwrap_or(u64::MAX))
    }

    /// The tick a wait for `event` that begins `now` and lasts `limit` at the most is to end on, and how long that takes. (Longer than `limit`: its
    /// time is up first.)
    fn next(&self, event: usize, limit: Duration, now: Instant) -> (u64, Duration) {
        let (gone, every) = (now.saturating_duration_since(self.since).as_nanos(), self.every.as_nanos().max(1));
        let last = self.last[event];
        let tick = (self.first + (gone / every) as u64 + 1).max(last + 1);
        let left = Duration::from_nanos((u128::from(tick - self.first) * every).saturating_sub(gone) as u64);
        // What has happened since the last wait for it ended is not waited for again: a frame that took longer than a tick goes on at once. (Not
        // for a wait that only looks.)
        if limit >= left && tick > last + 1 { (tick - 1, Duration::ZERO) } else { (tick, left) }
    }

    /// Re-anchors the phase grid to `now` after a hitch (`left == 0` catch-up wait) so the next
    /// frame gets a full `every` interval instead of a `1-3 ms` runt double-tap on VRR displays.
    /// Keeps ticks strictly monotonic and skips double-rephasing when another event already anchored
    /// within the current period.
    fn rephase(&mut self, tick: u64, now: Instant) -> bool {
        if now.saturating_duration_since(self.since) < self.every {
            return false;
        }
        self.first = self.last.into_iter().max().unwrap_or(0).max(tick);
        self.since = now;
        true
    }
}

/// See the module.
pub(super) struct Pace {
    clock: Mutex<Clock>,
    /// The most frames a second the player wants.
    cap: fn() -> Option<u32>,
    /// Whether a length the engine asks for is only the stale echo of the player's previous cap (`Macko/hustler-amd 09c504a`).
    old: fn(Duration) -> bool,
    /// Is told that a frame begins, with the length it should have, and says its number.
    begins: fn(Duration) -> u64,
    /// Waits that ended with their event, of them at once, with their time, microseconds slept, and hitch re-phases.
    counts: [AtomicU64; 5],
}

impl Pace {
    pub(super) fn new(cap: fn() -> Option<u32>, begins: fn(Duration) -> u64) -> Pace {
        Self::with_old(cap, super::frames::is_the_old_one, begins)
    }

    pub(super) fn with_old(cap: fn() -> Option<u32>, old: fn(Duration) -> bool, begins: fn(Duration) -> u64) -> Pace {
        let clock = Clock::with_start(SIXTIETH, Instant::now());
        Pace { clock: Mutex::new(clock), cap, old, begins, counts: Default::default() }
    }

    fn clock(&self) -> std::sync::MutexGuard<'_, Clock> {
        self.clock.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The engine wants frames of so many microseconds (0: as it likes).
    pub(super) fn set(&self, microseconds: u32) {
        let raw_asked = if microseconds == 0 { SIXTIETH } else { Duration::from_micros(microseconds.into()) };
        // Ignore the engine's 1-frame stale echo after lifting a 30/40 FPS cap (`Macko/hustler-amd 09c504a`).
        let asked = if (self.old)(raw_asked) { SIXTIETH } else { raw_asked };
        let every = length_with_vrr(asked, (self.cap)(), super::vblanks::active_vrr_floor());
        {
            let mut c = self.clock();
            c.asked = asked;
            c.set(every, Instant::now());
        }
        tracing::info!("PC renderer: the engine wants a frame every {microseconds} microseconds; it gets one every {every:?}");
    }

    /// Waits for an event, `milliseconds` at the most. Whether it came, and the number of the frame that begins with it.
    pub(super) fn wait(&self, event: u32, milliseconds: u32, how: u32) -> (bool, Option<u64>) {
        let place = (event as usize).min(2);
        let limit = Duration::from_millis(milliseconds.into());
        let (tick, left, every, hitch_overrun) = {
            let mut c = self.clock();
            let now = Instant::now();
            // (The player or VRR display floor may have changed it.)
            let every = length_with_vrr(c.asked, (self.cap)(), super::vblanks::active_vrr_floor());
            if every != c.every {
                c.set(every, now);
            } else if !limit.is_zero()
                && c.late_streak >= 2
                && let Some(prev_end) = c.last_gpu_bound_end
                && now.saturating_duration_since(prev_end) < c.every
            {
                // Exiting a sustained GPU-bound stretch back into a fast `< every` frame:
                // anchor once to `prev_end` so this frame waits the exact remainder without runt double-tapping.
                let first = c.last.into_iter().max().unwrap_or(0);
                (c.since, c.first, c.late_streak, c.last_gpu_bound_end) = (prev_end, first, 0, None);
            }
            let overrun = if !limit.is_zero() { c.overrun(place, now) } else { Duration::ZERO };
            let (tick, left) = c.next(place, limit, now);
            (tick, left, every, overrun)
        };
        let came = left <= limit;
        let slept = left.min(limit);
        let low_power = is_low_power_pace(every, super::idle::rests(), super::frames::loading_capped());
        sleep_mode(slept, low_power);
        let mut rephased = false;
        if came {
            let mut c = self.clock();
            c.last[place] = c.last[place].max(tick);
            if !limit.is_zero() {
                if left.is_zero() {
                    let after = Instant::now();
                    c.late_streak = c.late_streak.saturating_add(1);
                    if c.late_streak == 1 {
                        // Rephase only on a genuine isolated hitch (`overrun > every / 8`), ignoring sub-millisecond
                        // scheduler jitter AND suppressing 80% per-frame rephase churn during sustained GPU-bound play.
                        if rephase_enabled() && hitch_overrun > every / 8 {
                            rephased = c.rephase(tick, after);
                        }
                    } else {
                        c.last_gpu_bound_end = Some(after);
                    }
                } else {
                    c.late_streak = 0;
                    c.last_gpu_bound_end = None;
                }
            }
        }
        let [with, at_once, without, time, rephases] = &self.counts;
        if came { with } else { without }.fetch_add(1, Relaxed);
        at_once.fetch_add((came && left.is_zero()).into(), Relaxed);
        time.fetch_add(slept.as_micros() as u64, Relaxed);
        rephases.fetch_add(u64::from(rephased), Relaxed);
        let begins = event == FRAME && (came || how & BEGINS_ANYWAY != 0);
        (came, begins.then(|| (self.begins)(every)))
    }

    pub(super) fn line(&self) -> String {
        let (asked, every) = {
            let c = self.clock();
            (c.asked, c.every)
        };
        let [with, at_once, without, time, rephases] = self.counts.each_ref().map(|c| c.load(Relaxed));
        let rephase_note = if rephases > 0 { format!(", {rephases} rephased") } else { String::new() };
        format!("pace: a frame every {every:?} (the engine asks for {asked:?}); {with} waits for an event, {at_once} of them over at once{rephase_note}, {without} that only looked; slept {} ms in all", time / 1000)
    }
}

/// Adaptive sub-millisecond spin margin for a high-resolution waitable timer.
///
/// Tracks actual OS wakeup jitter so each waiting thread burns ~150-250 us spinning instead of
/// 1,500 us while ramping up quickly when scheduler jitter spikes.
#[derive(Clone, Copy, Debug)]
struct SpinMargin {
    margin: Duration,
}

impl SpinMargin {
    const fn new() -> Self {
        Self { margin: SPIN_INIT }
    }

    fn margin(self) -> Duration {
        self.margin
    }

    /// Updates the margin from how close `woken` landed relative to `deadline`.
    fn record_wake(&mut self, deadline: Instant, woken: Instant) {
        if woken > deadline {
            let overshoot = woken - deadline;
            self.margin = (self.margin + overshoot + SPIN_MISS_PAD).clamp(SPIN_MIN, SPIN_MAX);
        } else {
            let slack = deadline - woken;
            if slack < SPIN_LOW_SLACK {
                let needed = SPIN_LOW_SLACK - slack;
                self.margin = (self.margin + needed).clamp(SPIN_MIN, SPIN_MAX);
            } else if slack > SPIN_HIGH_SLACK {
                self.margin = self.margin.saturating_sub(SPIN_TRIM_STEP).max(SPIN_MIN);
            }
        }
    }
}

/// Per-thread RAII handle for a Windows high-resolution waitable timer (Windows 10 1803+).
struct HighResTimer {
    handle: HANDLE,
    spin: SpinMargin,
}

impl HighResTimer {
    fn new() -> Self {
        // SAFETY: unnamed high-resolution waitable timer owned exclusively by this thread.
        let handle = unsafe { CreateWaitableTimerExW(std::ptr::null(), std::ptr::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS) };
        Self { handle, spin: SpinMargin::new() }
    }

    fn available(&self) -> bool {
        !self.handle.is_null()
    }

    /// Sleeps for `duration` using the high-resolution timer without spinning. Returns `false` if unavailable.
    fn sleep_raw(&self, duration: Duration) -> bool {
        if self.handle.is_null() || duration.is_zero() {
            return !self.handle.is_null();
        }
        // Negative 100 ns units specify a relative due time.
        let ticks = (duration.as_nanos() / 100).clamp(1, i64::MAX as u128) as i64;
        let due = -ticks;
        // SAFETY: `self.handle` is a live waitable timer created by this thread; `due` lives for the call.
        let armed = unsafe { SetWaitableTimer(self.handle, &due, 0, None, std::ptr::null(), 0) } != 0;
        if !armed {
            return false;
        }
        // SAFETY: `self.handle` was just armed above.
        unsafe { WaitForSingleObject(self.handle, INFINITE) };
        true
    }

    fn wait_until(&mut self, deadline: Instant) {
        let now = Instant::now();
        let Some(remaining) = deadline.checked_duration_since(now) else { return };
        if self.available() {
            let margin = self.spin.margin();
            if let Some(sleep_for) = remaining.checked_sub(margin)
                && sleep_for >= MIN_TIMER_SLEEP
                && self.sleep_raw(sleep_for)
            {
                let woken = Instant::now();
                self.spin.record_wake(deadline, woken);
            }
        } else if let Some(most) = remaining.checked_sub(AWAKE) {
            std::thread::sleep(most);
        }
        while Instant::now() < deadline {
            std::hint::spin_loop();
        }
    }
}

impl Drop for HighResTimer {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: handle created by `CreateWaitableTimerExW` and closed once here.
            unsafe { CloseHandle(self.handle) };
        }
    }
}

thread_local! {
    static TIMER: RefCell<HighResTimer> = RefCell::new(HighResTimer::new());
}

/// Waits until `deadline` using a per-thread high-resolution waitable timer and an adaptive
/// sub-millisecond `spin_loop` tail.
pub(super) fn wait_until(deadline: Instant) {
    TIMER.with(|timer| timer.borrow_mut().wait_until(deadline));
}

/// Sleeps briefly with high-resolution timer accuracy and no busy-spin tail (falls back to `std::thread::sleep`).
pub(super) fn sleep_high_res(duration: Duration) {
    if duration.is_zero() {
        return;
    }
    let slept = TIMER.with(|timer| timer.borrow().sleep_raw(duration));
    if !slept {
        std::thread::sleep(duration);
    }
}

/// Returns true when the pacer should sleep via timer only (skipping the CPU `spin_loop` tail):
/// either while idle/minimized or during the 60 FPS pre-world loading cap (`larp-more-better` `L425`).
fn is_low_power_pace(every: Duration, idle: bool, loading_capped: bool) -> bool {
    idle || (loading_capped && every >= Duration::from_micros(16_000))
}

fn sleep_mode(time: Duration, low_power: bool) {
    if time.is_zero() {
        return;
    }
    let until = Instant::now() + time;
    // (A long wait is one while nobody plays, or for a film: whoever touches something then is not kept waiting.)
    while until.saturating_duration_since(Instant::now()) > LONG {
        std::thread::sleep(LOOK);
        if super::idle::stirs() {
            return;
        }
    }
    if low_power {
        let left = until.saturating_duration_since(Instant::now());
        sleep_high_res(left);
    } else {
        wait_until(until);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn a_frame_is_as_long_as_the_engine_and_the_player_want() {
        let of = |us, cap| length(Duration::from_micros(us), cap).as_micros();
        assert_eq!([None, Some(0), Some(60), Some(240), Some(40), Some(30)].map(|cap| of(16_667, cap)), [16_667, 16_667, 16_666, 4_166, 25_000, 33_333]);
        // Shorter than its shortest is no shorter than the player's.
        assert_eq!((of(8_333, None), of(8_333, Some(60))), (8_333, 16_666));
        // What it wants longer stays; a player who wants fewer gets fewer.
        assert_eq!([None, Some(240), Some(20)].map(|cap| of(33_333, cap)), [33_333, 33_333, 50_000]);
    }

    #[test]
    fn an_event_happens_once_a_tick_and_lateness_does_not_add_up() {
        let start = Instant::now();
        let mut c = Clock::with_start(10 * MS, start);
        let ever = 1000 * MS;
        assert_eq!(c.next(2, ever, start + 3 * MS), (1, 7 * MS));
        c.last[2] = 1;
        // Woken a little early: the next one is a tick later all the same. Another event has its own.
        assert_eq!(c.next(2, ever, start + 9 * MS), (2, 11 * MS));
        assert_eq!(c.next(0, ever, start + 9 * MS), (1, MS));
        // A little late: the wait is shorter by that.
        assert_eq!(c.next(2, ever, start + 12 * MS), (2, 8 * MS));
        // Late by more than a tick: over at once, on the tick that passed; and then in step again.
        assert_eq!(c.next(2, ever, start + 34 * MS), (3, Duration::ZERO));
        c.last[2] = 3;
        assert_eq!(c.next(2, ever, start + 34 * MS), (4, 6 * MS));
        // One that only looks finds nothing unless the tick is that near.
        assert_eq!(c.next(0, Duration::ZERO, start + 34 * MS), (4, 6 * MS));
        // Frames of another length count on from the last tick.
        c.set(20 * MS, start + 50 * MS);
        assert_eq!(c.next(2, ever, start + 55 * MS), (4, 15 * MS));
        assert_eq!(c.next(0, ever, start + 55 * MS), (3, Duration::ZERO));
    }

    #[test]
    fn a_frame_is_counted_where_it_begins() {
        static BEGAN: AtomicU64 = AtomicU64::new(0);
        let p = Pace::new(|| Some(200), |every| {
            assert_eq!(every, 5 * MS);
            BEGAN.fetch_add(1, Relaxed) + 1
        });
        p.set(16_667);
        // The engine's loop: it looks whether its frame may begin and begins it, and waits for the turn of the picture.
        let began = Instant::now();
        for n in 1..=10 {
            assert_eq!(p.wait(FRAME, 0, BEGINS_ANYWAY).1, Some(n));
            assert_eq!(p.wait(2, u32::MAX, 0), (true, None));
        }
        let took = began.elapsed();
        assert!(took >= 49 * MS && took < 90 * MS, "{took:?}");
        // One that only looks, and does not begin it.
        assert_eq!(p.wait(FRAME, 0, 0), (false, None));
        assert_eq!(BEGAN.load(Relaxed), 10);
        // And one that waits for it.
        assert_eq!(p.wait(FRAME, u32::MAX, 0), (true, Some(11)));
    }

    #[test]
    fn adaptive_spin_margin_trims_on_clean_wakes_and_ramps_on_jitter() {
        let base = Instant::now();
        let mut s = SpinMargin::new();
        assert_eq!(s.margin(), SPIN_INIT);

        // Clean wake with > SPIN_HIGH_SLACK (750 us) trims gently toward SPIN_MIN (550 us).
        for _ in 0..20 {
            s.record_wake(base + Duration::from_micros(2000), base + Duration::from_micros(1000));
        }
        assert_eq!(s.margin(), SPIN_MIN);

        // Near-miss (< SPIN_LOW_SLACK = 120 us) proactively bumps margin before missing a deadline.
        let before = s.margin();
        s.record_wake(base + Duration::from_micros(2000), base + Duration::from_micros(1950));
        assert_eq!(s.margin(), before + Duration::from_micros(70));

        // Missed deadline (+120 us overshoot) jumps up by overshoot + SPIN_MISS_PAD and clamps to SPIN_MAX.
        let before = s.margin();
        s.record_wake(base + Duration::from_micros(2000), base + Duration::from_micros(2120));
        assert_eq!(s.margin(), before + Duration::from_micros(120) + SPIN_MISS_PAD);

        // Huge OS stall still stays clamped at SPIN_MAX.
        s.record_wake(base + Duration::from_micros(2000), base + Duration::from_millis(5));
        assert_eq!(s.margin(), SPIN_MAX);
    }

    #[test]
    fn vrr_hitch_rephasing_eliminates_runt_double_taps_and_honors_opt_out() {
        assert!(parse_rephase_flag(None));
        assert!(parse_rephase_flag(Some("1")));
        assert!(parse_rephase_flag(Some("on")));
        assert!(!parse_rephase_flag(Some("0")));
        assert!(!parse_rephase_flag(Some(" off ")));
        assert!(!parse_rephase_flag(Some("FALSE")));
        assert!(!parse_rephase_flag(Some("no")));

        // 80 FPS VRR (12.5 ms target): a 23.5 ms hitch lands at t = 36.0 ms (1.5 ms before old grid t = 37.5 ms).
        let start = Instant::now();
        let every = Duration::from_micros(12_500);
        let ever = 1000 * MS;
        let mut c = Clock { asked: SIXTIETH, ..Clock::with_start(every, start) };

        // Frame 1 finishes on time at t = 12.5 ms.
        assert_eq!(c.next(2, ever, start + Duration::from_micros(5_000)), (1, Duration::from_micros(7_500)));
        c.last[2] = 1;

        // Frame 2 hitches to t = 36.0 ms -> catch-up wait returns immediately (`left == 0`).
        let hitch_at = start + Duration::from_micros(36_000);
        let (tick, left) = c.next(2, ever, hitch_at);
        assert_eq!((tick, left), (2, Duration::ZERO));
        c.last[2] = tick;

        // Without re-phasing, a quick Frame 3 arriving 1.0 ms later would get a 0.5 ms wait -> 1.5 ms runt frame!
        let unphased = Clock { asked: c.asked, every: c.every, since: c.since, first: c.first, last: c.last, late_streak: 0, last_gpu_bound_end: None };
        let frame3_at = hitch_at + Duration::from_micros(1_000);
        assert_eq!(unphased.next(2, ever, frame3_at), (3, Duration::from_micros(500)));

        // With re-phasing, Frame 3 gets a full 12.5 ms interval from `hitch_at` (11.5 ms wait -> 0 runt double-tap)!
        assert!(c.rephase(tick, hitch_at));
        assert_eq!(c.next(2, ever, frame3_at), (3, Duration::from_micros(11_500)));
        // A second rephase attempt within the same period (e.g. another event) is a no-op.
        assert!(!c.rephase(tick, frame3_at));
        // Ticks remain strictly monotonic after re-phasing.
        c.last[2] = 3;
        let (next_tick, next_left) = c.next(2, ever, hitch_at + every + Duration::from_micros(2_000));
        assert_eq!(next_tick, 4);
        assert_eq!(next_left, Duration::from_micros(10_500));
    }

    #[test]
    fn high_res_wait_until_reaches_deadline_accurately() {
        let start = Instant::now();
        let target = start + Duration::from_millis(4);
        wait_until(target);
        let elapsed = start.elapsed();
        assert!(elapsed >= Duration::from_millis(4), "woke early: {elapsed:?}");
        assert!(elapsed < Duration::from_millis(25), "overshot excessively: {elapsed:?}");

        // Already-passed deadline returns immediately.
        let past = Instant::now();
        wait_until(start);
        assert!(past.elapsed() < Duration::from_millis(2));
    }

    #[test]
    fn low_power_loading_and_idle_pace_skips_spin_tail() {
        assert!(is_low_power_pace(Duration::from_micros(16_666), false, true));
        assert!(is_low_power_pace(Duration::from_micros(33_333), false, true));
        assert!(!is_low_power_pace(Duration::from_micros(5_000), false, true));
        assert!(!is_low_power_pace(Duration::from_micros(16_666), false, false));
        assert!(is_low_power_pace(Duration::from_micros(8_333), true, false));
        let began = Instant::now();
        sleep_mode(Duration::from_millis(4), true);
        assert!(began.elapsed() >= Duration::from_millis(3) && began.elapsed() < Duration::from_millis(30));
    }

    #[test]
    fn a_limit_that_was_lifted_does_not_stay() {
        let p = Pace::with_old(|| Some(120), |asked| asked == Duration::from_micros(33_333), |_| 1);
        p.set(33_333);
        assert_eq!(p.clock().every, Duration::from_secs(1) / 120);
        // Genuine 30 FPS cutscene when no cap was just lifted stays at 33.333 ms.
        let p = Pace::with_old(|| Some(120), |_| false, |_| 1);
        p.set(33_333);
        assert_eq!(p.clock().every, Duration::from_micros(33_333));
    }

    #[test]
    fn vrr_ceiling_floors_overshoot_caps_and_gpu_bound_hysteresis_stops_rephase_churn() {
        let vrr_165 = Some(Duration::from_secs_f64(1.0 / 162.0));
        // Caps at or above 165 Hz (165, 240, unlimited=1000) floor cleanly to 162 Hz (6.173 ms) on a 165 Hz VRR display.
        for cap in [Some(165), Some(240), Some(1000)] {
            assert_eq!(length_with_vrr(SIXTIETH, cap, vrr_165), vrr_165.unwrap(), "cap={cap:?}");
        }
        // Caps below 162 Hz (60, 120, 158) and 30 FPS cutscenes remain untouched.
        for cap in [Some(60), Some(120), Some(158)] {
            assert_eq!(length_with_vrr(SIXTIETH, cap, vrr_165), length(SIXTIETH, cap));
        }
        assert_eq!(length_with_vrr(Duration::from_micros(33_333), Some(1000), vrr_165), Duration::from_micros(33_333));

        // Sustained GPU-bound stretch (36 FPS / 27.5 ms frames under a 120 FPS / 8.333 ms cap):
        // rephases at most ONCE on entry, NEVER churns across subsequent GPU-bound frames,
        // and anchors cleanly without a runt frame when GPU load drops back to 3 ms!
        let p = Pace::with_old(|| Some(120), |_| false, |_| 1);
        p.set(16_667);
        let base = Instant::now();
        {
            let mut c = p.clock();
            c.since = base - Duration::from_millis(30);
        }
        // Simulate 20 consecutive already-overdue GPU-bound frames.
        for i in 0..20u64 {
            {
                let mut c = p.clock();
                if i > 0 {
                    // Advance virtual clock backward by 27.5 ms so each wait sees a full GPU-bound frame without sleeping 550 ms in real time.
                    c.since -= Duration::from_micros(27_500);
                    if let Some(prev) = c.last_gpu_bound_end.as_mut() {
                        *prev -= Duration::from_micros(27_500);
                    }
                }
            }
            assert_eq!(p.wait(2, 1000, 0), (true, None));
        }
        let rephases = p.counts[4].load(Relaxed);
        assert_eq!(rephases, 1, "20 consecutive GPU-bound frames must rephase once on entry, not churn every frame ({rephases})");
    }
}
