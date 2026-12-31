//! Which of a frame's recording jobs the engine's threads take first.
//!
//! The render thread cuts a frame into some fifty jobs, a stretch of its draws and dispatches each, and puts them into a ring in the frame's order; the
//! recording threads take the oldest there is. On the console recording is cheap and no job stands out. On a PC one does: in the city (583 frames of a
//! drive on a Ryzen 7 7800X3D, 54 ms of recording a frame on eight threads) the lighting's took 9.6 ms. It stands so far back in the ring that it was
//! begun 3.9 ms after the first one, and in 572 of those frames it was the last one done, after 13.9 ms, while the other threads had nothing left.
//!
//! So a thread that comes for a job gets the longest one that waits, if the others would hardly be done with the rest before it ([`choice`]). All the
//! others keep the frame's order, in which the card runs their lists. For the jobs of those frames that comes to 10.0 ms, and 9.6 would be the least.
//!
//! Some jobs cannot begin at once: all are queued together, and the thread stands in such a one until the engine knows what is seen of it. Taken too
//! early it is done no sooner, and its thread is missing for the others. So none is taken ahead of its turn before it can begin ([`ready_at`]). That and
//! how long a job takes is measured whenever one is recorded, so the choice follows the place, the settings and the PC.
//!
//! The engine hands the memory for commands out in the jobs' order: the first one that is not done can always go on, one far behind it waits until those
//! before it are done. Were every thread in a job it took ahead of its turn, the first one could wait in the ring for them, and they for it. So half of
//! the threads keep the order.
//!
//! Whoever records a long job goes before the engine's other threads as long as it does ([`raise`]): the engine's workers stand above its recording
//! threads, and pushed the lighting's off its processor twelve times a frame.
//!
//! `DARNER_PC_JOB_ORDER=0` leaves all of it as the engine has it. What was measured is in the log either way.
use std::cell::Cell;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Instant;

use darner_game::hooks::{Hooks, PhaseRing};
use windows::Win32::System::Threading::{
    GetCurrentThread, GetThreadPriority, SetThreadPriority, THREAD_PRIORITY, THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_TIME_CRITICAL,
};

/// The engine numbers its kinds of jobs; there are fewer than so many. And no more than so many wait at once.
const KINDS: usize = 256;
const MOST: usize = 128;

/// Stock minimum duration a job has to take to go ahead of its turn (microseconds; `DARNER_ORDER_TUNED=0`).
const LONG: u32 = 3_000;
/// Wave 18 tuned minimum duration (microseconds, aligned with ERROR890/Mothercore v0.4.3 `phaseorder.rs`
/// `LONG_US = 1_200`) so medium-heavy 1.2–5.0 ms phases start longest-first without starving short GPU-order jobs.
const LONG_TUNED: u32 = 1_200;
/// Minimum job duration (microseconds) eligible for `THREAD_PRIORITY_TIME_CRITICAL` (capped by `max_critical`
/// so medium 1.2–5 ms jobs run at `HIGHEST` instead of starving `pc-mapping`, `Submission::work`, AMD UMD,
/// and visibility/culling workers on 8C/16T CPUs).
const CRITICAL_US: u32 = 5_000;

// Retail `1.0.2.1` (`b99f876b74d4a77f`) `frame_run_render_phases` batch-wake hold sites
// (adapted from ERROR890/Mothercore v0.4.3 `phaseorder.rs`, GPL-3.0-or-later): holds recording-thread
// wakes until the render thread finishes queueing a batch and releases the ring lock, so workers wake
// seeing the entire batch (including late heavy phases like `lighting` & `scene, water`) rather than
// grabbing early 0.1 ms phases before heavy ones arrive.
const WAKE_SITE: usize = 0x043C_407A;
const UNLOCK_SITES: [usize; 2] = [0x043C_3B96, 0x043C_3C08];
const WAKE_TARGET: usize = 0x0000_5930;
const UNLOCK_TARGET: usize = 0x04E9_B630;
const MOST_WAKES: usize = 16;

static WAKE_BASE: AtomicUsize = AtomicUsize::new(0);
static HOLD_WAKES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static WAKES_ANY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static WAKES: [AtomicUsize; MOST_WAKES] = [const { AtomicUsize::new(0) }; MOST_WAKES];

fn call_bytes(site: usize, target: usize) -> [u8; 5] {
    let rel = (target as i64 - (site as i64 + 5)) as i32;
    let r = rel.to_le_bytes();
    [0xE8, r[0], r[1], r[2], r[3]]
}

fn hold_wake_enabled(val: Option<&str>) -> bool {
    val.map_or(true, |v| !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off"))
}

fn send_held_wakes() {
    let base = WAKE_BASE.load(Relaxed);
    if base == 0 || !WAKES_ANY.swap(false, AcqRel) {
        return;
    }
    let wake_fn = base + WAKE_TARGET;
    for slot in &WAKES {
        let event = slot.swap(0, AcqRel);
        if event != 0 {
            // SAFETY: the title's wake event function with the event handle it passed.
            unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(usize) -> usize>(wake_fn)(event) };
        }
    }
}

unsafe extern "system" fn wake_held(event: usize) -> usize {
    let base = WAKE_BASE.load(Relaxed);
    if event != 0 && HOLD_WAKES.load(Acquire) {
        for slot in &WAKES {
            if slot.compare_exchange(0, event, AcqRel, Relaxed).is_ok() {
                WAKES_ANY.store(true, Release);
                return 1;
            }
        }
    }
    // SAFETY: the call this stands in for (pass-through when disabled, null event, or all slots full).
    unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(usize) -> usize>(base + WAKE_TARGET)(event) }
}

unsafe extern "system" fn unlock_and_wake(mutex: usize) -> usize {
    let base = WAKE_BASE.load(Relaxed);
    // SAFETY: the call this stands in for.
    let unlocked = unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(usize) -> usize>(base + UNLOCK_TARGET)(mutex) };
    send_held_wakes();
    unlocked
}

/// Scheduling policy for out-of-order recording jobs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Policy {
    /// Minimum average job duration (us) to schedule ahead of turn or raise thread priority.
    long_us: u32,
    /// Multiplier on `(threads - 1)` in [`choice_with`]: stock = 2, Wave 7A tuned = 3.
    others_mul: u64,
    /// When true, allow up to `threads.saturating_sub(2).max(threads / 2)` concurrent ahead jobs,
    /// keeping `>= 2` threads strictly in-order whenever `threads >= 3` (and `>= 1` at `threads == 2`)
    /// so ring command memory can never deadlock.
    relaxed_ahead: bool,
}

impl Policy {
    const STOCK: Policy = Policy { long_us: LONG, others_mul: 2, relaxed_ahead: false };
    const TUNED: Policy = Policy { long_us: LONG_TUNED, others_mul: 3, relaxed_ahead: true };

    fn from_tuned(tuned: bool) -> Policy {
        if tuned { Self::TUNED } else { Self::STOCK }
    }

    fn ahead_limit(self, threads: u32) -> u32 {
        if self.relaxed_ahead { threads.saturating_sub(2).max(threads / 2) } else { threads / 2 }
    }
}

fn parse_order_tuned(val: Option<&str>) -> bool {
    val.map_or(true, |v| !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off"))
}

fn order_tuned() -> bool {
    parse_order_tuned(std::env::var("DARNER_ORDER_TUNED").ok().as_deref())
}

/// What is known of a kind of job, in microseconds; moments are counted from when the frame's first job was queued.
#[derive(Default)]
struct Kind {
    /// How long it takes to record, on average (nought: none was recorded yet).
    takes: AtomicU32,
    /// When a thread took it last, and from when on it can begin.
    taken: AtomicU32,
    ready: AtomicU32,
    /// When it begins, on average: for the log.
    begins: AtomicU32,
}

/// A job a thread took out of the ring.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Took {
    kind: usize,
    /// Others were before it.
    ahead: bool,
}

thread_local! {
    /// The job this thread is about to record.
    static TOOK: Cell<Option<Took>> = const { Cell::new(None) };
}

/// The frames since the last line in the log.
struct Tally {
    frames: u32,
    jobs: u64,
    /// How many were done within each tenth of a millisecond.
    done: [u32; 600],
    /// Until the next frame's first job was queued, all together (microseconds).
    rest: u64,
    /// How often each kind was the last one done.
    last: [u32; KINDS],
}

impl Tally {
    const NONE: Tally = Tally { frames: 0, jobs: 0, done: [0; 600], rest: 0, last: [0; KINDS] };

    /// So many of a hundred frames were done after so many milliseconds.
    fn within(&self, of_hundred: u32) -> f32 {
        let wanted = (self.frames * of_hundred).div_ceil(100);
        let mut seen = 0;
        let at = self.done.iter().position(|n| {
            seen += n;
            seen >= wanted
        });
        at.unwrap_or(self.done.len()) as f32 / 10.0
    }
}

struct State {
    ring: &'static PhaseRing,
    names: &'static [(u32, &'static str)],
    /// The engine's function that locks the ring, and its count of recording threads.
    lock: usize,
    threads: usize,
    /// Whether anything is changed, and which scheduling policy is active.
    on: bool,
    policy: Policy,
    kinds: [Kind; KINDS],
    since: Instant,
    /// The frame under way: when its first job was queued (microseconds after `since`), how many there are, and which was done last, and when: that times
    /// 256, and its kind.
    began: AtomicU64,
    jobs: AtomicU32,
    last: AtomicU32,
    /// How many threads are in a job they took ahead of its turn.
    ahead: AtomicU32,
    /// Active threads currently elevated to `THREAD_PRIORITY_TIME_CRITICAL` (capped to avoid starving system/driver/culling workers).
    critical: AtomicU32,
    tally: Mutex<Tally>,
}

static STATE: OnceLock<State> = OnceLock::new();
/// The engine's functions these stand in for.
static RECORD: AtomicUsize = AtomicUsize::new(0);
static MADE: AtomicUsize = AtomicUsize::new(0);

/// A job that waits.
#[derive(Clone, Copy, Debug, Default)]
struct Waits {
    takes: u32,
    ready: bool,
}

/// Which of the jobs that wait (the oldest first) one of `threads` threads is to record now under `policy`: the oldest, unless there is one that can begin
/// and takes at least `policy.long_us`, and long enough relative to the remaining ring work. The longest of those, if there are several.
fn choice_with(waits: &[Waits], threads: u32, policy: Policy) -> usize {
    let all: u64 = waits.iter().map(|w| u64::from(w.takes)).sum();
    let others = policy.others_mul * u64::from(threads.max(2) - 1);
    let mut chosen = (0, policy.long_us.saturating_sub(1));
    for (k, w) in waits.iter().enumerate() {
        if w.ready && w.takes > chosen.1 && u64::from(w.takes) * others >= all - u64::from(w.takes) {
            chosen = (k, w.takes);
        }
    }
    chosen.0
}

#[cfg(test)]
fn choice(waits: &[Waits], threads: u32) -> usize {
    choice_with(waits, threads, Policy::STOCK)
}

/// From when on a job can begin, after one that was thought to at `before` was taken at `taken` and began at `began`. If its thread stood in between it could
/// not sooner. One that began at once may have been ready for longer: a little earlier is tried the next time.
fn ready_at(before: u32, taken: u32, began: u32) -> u32 {
    const STOOD: u32 = 300;
    if began > taken.saturating_add(STOOD) {
        if before == 0 { began } else { before - before / 4 + began / 4 }
    } else {
        let at = before.min(began);
        at - at.div_ceil(64)
    }
}

/// The average `before` (nought: there is none) with another reading: an eighth of it, and one far longer than usual counts as four times that.
fn average(before: u32, now: u32) -> u32 {
    if before == 0 {
        return now;
    }
    let now = now.min(before.saturating_mul(4).max(1_000));
    (before - before / 8).saturating_add(now / 8)
}

/// Puts one of the pointers a ring of `len` at `slots` holds behind `read`, the one last taken, in front of the others there, which keep their order.
///
/// # Safety
/// `slots` points to `len` pointers that nobody else touches now, and `read` and `chosen` are below `len`.
unsafe fn put_first(slots: *mut usize, len: usize, read: usize, chosen: usize) {
    // SAFETY (all of it): below `len`, by contract.
    let at = |k: usize| unsafe { slots.add((read + 1 + k) % len) };
    unsafe {
        let job = at(chosen).read();
        for k in (0..chosen).rev() {
            at(k + 1).write(at(k).read());
        }
        at(0).write(job);
    }
}

/// Maximum concurrent `THREAD_PRIORITY_TIME_CRITICAL` recording threads on `threads` recording workers:
/// keeps the 2 longest critical-path jobs (`lighting`, `scene, water`, etc.) unpreempted while leaving
/// physical cores for `pc-mapping`, `Submission::work`, AMD DX12 UMD, and the engine's culling/render thread.
fn max_critical(threads: u32) -> u32 {
    (threads / 4).max(2)
}

/// Decides the target Windows thread priority for a long recording job (`takes >= policy.long_us`).
fn target_rank(takes: u32, logical_cpus: usize, took_critical: bool) -> THREAD_PRIORITY {
    if took_critical && logical_cpus > 12 && takes >= CRITICAL_US {
        THREAD_PRIORITY_TIME_CRITICAL
    } else {
        THREAD_PRIORITY_HIGHEST
    }
}

/// The calling thread goes before the engine's others from now on. Returns `(previous_priority, claimed_critical_slot)`.
fn raise_for(takes: u32, critical: &AtomicU32, max_crit: u32) -> (Option<i32>, bool) {
    static CPUS: OnceLock<usize> = OnceLock::new();
    let cpus = *CPUS.get_or_init(|| std::thread::available_parallelism().map_or(1, |n| n.get()));
    let want_crit = cpus > 12 && takes >= CRITICAL_US;
    let claimed = want_crit && critical.fetch_update(Relaxed, Relaxed, |c| (c < max_crit).then_some(c + 1)).is_ok();
    let rank = target_rank(takes, cpus, claimed);
    // SAFETY: the calling thread's own.
    let own = unsafe {
        let me = GetCurrentThread();
        let own = GetThreadPriority(me);
        ((-15..rank.0).contains(&own) && SetThreadPriority(me, rank).is_ok()).then_some(own)
    };
    if own.is_none() && claimed {
        critical.fetch_sub(1, Relaxed);
        return (None, false);
    }
    (own, claimed)
}

impl State {
    fn new(ring: &'static PhaseRing, names: &'static [(u32, &'static str)], lock: usize, threads: usize, on: bool, policy: Policy) -> State {
        State {
            ring,
            names,
            lock,
            threads,
            on,
            policy,
            kinds: [const { Kind { takes: AtomicU32::new(0), taken: AtomicU32::new(0), ready: AtomicU32::new(0), begins: AtomicU32::new(0) } }; KINDS],
            since: Instant::now(),
            began: AtomicU64::new(0),
            jobs: AtomicU32::new(0),
            last: AtomicU32::new(0),
            ahead: AtomicU32::new(0),
            critical: AtomicU32::new(0),
            tally: Mutex::new(Tally::NONE),
        }
    }

    fn clock(&self) -> u64 {
        self.since.elapsed().as_micros() as u64
    }

    /// Microseconds since the frame's first job was queued.
    fn now(&self) -> u32 {
        u32::try_from(self.clock().saturating_sub(self.began.load(Relaxed))).unwrap_or(u32::MAX)
    }

    /// The first job of another frame is queued: all of the one before are done.
    fn begins(&self) {
        let now = self.clock();
        let (before, last, jobs) = (self.began.swap(now, Relaxed), self.last.swap(0, Relaxed), self.jobs.swap(0, Relaxed));
        let done = last / 256;
        // (Not what lies between two worlds.)
        if done == 0 || now - before > 1_000_000 {
            return;
        }
        let mut t = self.tally.lock().unwrap_or_else(PoisonError::into_inner);
        t.frames += 1;
        t.jobs += u64::from(jobs);
        let slot = (done as usize / 100).min(t.done.len() - 1);
        t.done[slot] += 1;
        t.rest += (now - before).saturating_sub(u64::from(done));
        t.last[last as usize % 256] += 1;
    }

    /// A thread has locked the ring at `ring` to take a job: puts the one it is to take in front. That one, unless there is none.
    ///
    /// # Safety
    /// The engine's ring, locked by the calling thread, and its jobs.
    unsafe fn take(&self, ring: usize) -> Option<Took> {
        let r = self.ring;
        let now = self.now();
        // SAFETY (all of it): by contract. A job is a record that stays, with its kind's number in it.
        unsafe {
            let count = ((ring + r.count_at) as *const u32).read_volatile() as usize;
            let read = ((ring + r.read_at) as *const u32).read_volatile() as usize;
            if !(1..=r.len).contains(&count) || read >= r.len {
                return None;
            }
            let slots = (ring - r.slots_before) as *mut usize;
            let job = |k: usize| slots.add((read + 1 + k) % r.len).read();
            let kind = |job: usize| ((job + r.task_id) as *const u32).read() as usize;
            // Up to the first that is none: behind a frame's jobs there is one for each thread, which sends it to sleep until the next frame.
            let mut waits = [Waits::default(); MOST];
            let mut n = 0;
            while n < count.min(MOST) && job(n) != 0 {
                if let Some(k) = self.kinds.get(kind(job(n))) {
                    waits[n] = Waits { takes: k.takes.load(Relaxed), ready: k.ready.load(Relaxed) <= now };
                }
                n += 1;
            }
            if n == 0 {
                return None;
            }
            let threads = (self.threads as *const u32).read_volatile();
            let chosen = if self.on && self.ahead.load(Relaxed) < self.policy.ahead_limit(threads) {
                choice_with(&waits[..n], threads, self.policy)
            } else {
                0
            };
            if chosen > 0 {
                put_first(slots, r.len, read, chosen);
            }
            let kind = kind(job(0));
            let Some(k) = self.kinds.get(kind) else {
                return None;
            };
            if chosen > 0 {
                self.ahead.fetch_add(1, Relaxed);
            }
            k.taken.store(now, Relaxed);
            Some(Took { kind, ahead: chosen > 0 })
        }
    }

    /// The job a thread took is recorded now, by `f`.
    fn record<T>(&self, took: Took, f: impl FnOnce() -> T) -> T {
        let kind = &self.kinds[took.kind];
        let began = self.now();
        kind.ready.store(ready_at(kind.ready.load(Relaxed), kind.taken.load(Relaxed), began), Relaxed);
        kind.begins.store(average(kind.begins.load(Relaxed), began.max(1)), Relaxed);
        let takes_avg = kind.takes.load(Relaxed);
        let (own, claimed_crit) = if self.on && takes_avg >= self.policy.long_us {
            // SAFETY: `self.threads` is the engine's live worker-count u32.
            let threads = unsafe { (self.threads as *const u32).read_volatile() };
            raise_for(takes_avg, &self.critical, max_critical(threads))
        } else {
            (None, false)
        };
        let answer = f();
        if let Some(own) = own {
            // SAFETY: the calling thread's own.
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY(own)) };
        }
        if claimed_crit {
            self.critical.fetch_sub(1, Relaxed);
        }
        let ended = self.now();
        // (Two threads with jobs of the same kind may lose one of two readings: it is an average of many.)
        kind.takes.store(average(kind.takes.load(Relaxed), ended.saturating_sub(began).max(1)), Relaxed);
        self.last.fetch_max(ended.min(u32::MAX / 256) * 256 + took.kind as u32, Relaxed);
        if took.ahead {
            self.ahead.fetch_sub(1, Relaxed);
        }
        answer
    }

    fn name(&self, kind: usize) -> String {
        self.names.iter().find(|(id, _)| *id as usize == kind).map_or_else(|| format!("job {kind}"), |(_, name)| name.to_string())
    }

    fn line(&self) -> Option<String> {
        let t = std::mem::replace(&mut *self.tally.lock().unwrap_or_else(PoisonError::into_inner), Tally::NONE);
        if t.frames == 0 {
            return None;
        }
        let mut last: Vec<_> = t.last.iter().enumerate().filter(|(_, n)| **n > 0).collect();
        last.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
        let ms = |us: &AtomicU32| f64::from(us.load(Relaxed)) / 1000.0;
        let mut long: Vec<_> = self.kinds.iter().enumerate().collect();
        long.sort_by_key(|(_, k)| std::cmp::Reverse(k.takes.load(Relaxed)));
        let top_long: Vec<usize> = long.iter().take(6).map(|(n, _)| *n).collect();
        let last: Vec<_> = last
            .iter()
            .take(4)
            .map(|&(k, n)| {
                let pct = f64::from(*n) * 100.0 / f64::from(t.frames);
                if !top_long.contains(&k) && pct >= 10.0 {
                    let info = &self.kinds[k];
                    format!("{} {:.0} % ({:.1} ms from {:.1})", self.name(k), pct, ms(&info.takes), ms(&info.begins))
                } else {
                    format!("{} {:.0} %", self.name(k), pct)
                }
            })
            .collect();
        let long: Vec<_> = long.iter().take(6).map(|(n, k)| format!("{} {:.1} ms from {:.1}", self.name(*n), ms(&k.takes), ms(&k.begins))).collect();
        Some(format!(
            "recording{}: {} frames of {:.0} jobs; all done {:.1} ms after the first was queued (half of the frames; 9 of 10 {:.1}, 99 of 100 {:.1}), and {:.1} ms until the \
             next frame's; last done: {}; the longest: {}",
            if self.on { "" } else { " in the engine's order" },
            t.frames,
            t.jobs as f64 / f64::from(t.frames),
            t.within(50),
            t.within(90),
            t.within(99),
            t.rest as f64 / 1000.0 / f64::from(t.frames),
            last.join(", "),
            long.join(", "),
        ))
    }
}

/// How the recording of the frames since the last time went, for the log.
pub(crate) fn line() -> Option<String> {
    STATE.get()?.line()
}

/// In place of the engine's `(job, record, number, index, count)`: a job is about to be queued, as the frame's `index`th.
extern "system" fn made(job: usize, record: usize, number: u32, index: u32, count: u32) {
    super::char_graph::claim(record);
    // SAFETY: the function this stands in for, with its arguments.
    unsafe { std::mem::transmute::<usize, extern "system" fn(usize, usize, u32, u32, u32)>(MADE.load(Acquire))(job, record, number, index, count) };
    if let Some(s) = STATE.get() {
        if index == 0 {
            s.begins();
        }
        s.jobs.fetch_add(1, Relaxed);
    }
}

/// In place of the call a recording thread locks the ring with to take a job.
extern "system" fn lock_to_take(ring: usize) -> usize {
    let s = STATE.get().expect("there before the engine runs");
    // SAFETY: the function the call was to, with its argument.
    let answer = unsafe { std::mem::transmute::<usize, extern "system" fn(usize) -> usize>(s.lock)(ring) };
    // SAFETY: the engine's ring, locked now.
    TOOK.set(unsafe { s.take(ring) });
    answer
}

/// In place of the engine's call of a job.
extern "system" fn record(what: usize) -> u64 {
    super::char_graph::claim(what);
    // SAFETY: the function this stands in for, with its argument.
    let engines = || unsafe { std::mem::transmute::<usize, extern "system" fn(usize) -> u64>(RECORD.load(Acquire))(what) };
    // (The render thread has some of its own, which never were in the ring.)
    match (STATE.get(), TOOK.take()) {
        (Some(s), Some(took)) => s.record(took, engines),
        _ => engines(),
    }
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize, hooks: &'static Hooks) -> Result<(), String> {
    const WHAT: &str = "the recording jobs' order";
    let phases = super::known(hooks.render_phases.as_ref(), WHAT)?;
    let ring = &phases.ring;
    if super::split::wanted()
        && let Some(workers) = super::threads::installed_workers()
    {
        super::split::install(crate::title::BUILD, super::known(hooks.subrender, WHAT)?, base, workers);
        if super::split::active() {
            // Keep `phases.invoke` and `ring.task_init` wired so `char_graph::claim` still claims
            // serial and parallel character-graph jobs without touching any ring/wake site owned by `split`.
            // SAFETY: by contract; neither site overlaps `split`'s hooks (`SITE_LOCK`/`SITE_WAKE`/`SITE_POP_LOCK`/`SITE_EXEC`).
            unsafe {
                super::before(base, &phases.invoke, record as *const () as usize, &RECORD, WHAT)?;
                super::before(base, &ring.task_init, made as *const () as usize, &MADE, WHAT)?;
            }
            return Ok(());
        }
    }
    let on = std::env::var("SOLSTICE_JOB_ORDER")
        .or_else(|_| std::env::var("DARNER_PC_JOB_ORDER"))
        .map_or(true, |v| v.trim() != "0");
    let tuned = order_tuned();
    let policy = Policy::from_tuned(tuned);
    let to = i32::from_le_bytes(ring.take.bytes[1..].try_into().expect("four bytes"));
    let lock = (base + ring.take.rva + 5).wrapping_add_signed(to as isize);
    let _ = STATE.set(State::new(ring, phases.names, lock, base + ring.threads, on, policy));
    // SAFETY (all of it): by contract; ours take and give what the engine's do.
    unsafe {
        super::before(base, &phases.invoke, record as *const () as usize, &RECORD, WHAT)?;
        super::before(base, &ring.task_init, made as *const () as usize, &MADE, WHAT)?;
        darner_loader::call_site(base + ring.take.rva, &ring.take.bytes, lock_to_take as *const () as usize)
            .map_err(|e| format!("the engine: {WHAT} at +{:#x}: {e}", ring.take.rva))?;
    }
    let mut wake_held_on = false;
    if on && tuned && hold_wake_enabled(std::env::var("DARNER_ORDER_HOLD_WAKE").ok().as_deref()) {
        WAKE_BASE.store(base, Release);
        // Install both unlock flushes FIRST so a held wake can never strand if one unlock site fails to match.
        // SAFETY: exact 5-byte `E8` call sites byte-verified by `darner_loader::call_site` before patching.
        let unlocks_ok = unsafe {
            UNLOCK_SITES.iter().all(|&site| {
                darner_loader::call_site(base + site, &call_bytes(site, UNLOCK_TARGET), unlock_and_wake as *const () as usize).is_ok()
            })
        };
        if unlocks_ok {
            // SAFETY: exact 5-byte `E8` wake call site byte-verified before patching.
            if unsafe { darner_loader::call_site(base + WAKE_SITE, &call_bytes(WAKE_SITE, WAKE_TARGET), wake_held as *const () as usize) }.is_ok() {
                HOLD_WAKES.store(true, Release);
                wake_held_on = true;
            }
        }
    }
    tracing::info!(
        "the engine: {}",
        if !on {
            "its recording jobs keep their order"
        } else if tuned {
            if wake_held_on {
                "the longest recording jobs go first (Wave 18 tuned: up to n-2 ahead, >=2 in-order, 1.2 ms threshold, batch-wake hold ON [Mothercore v0.4.3])"
            } else {
                "the longest recording jobs go first (Wave 18 tuned: up to n-2 ahead, >=2 in-order, 1.2 ms threshold)"
            }
        } else {
            "the longest recording jobs go first (stock: DARNER_ORDER_TUNED=0)"
        }
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready(takes: &[u32]) -> Vec<Waits> {
        takes.iter().map(|&takes| Waits { takes, ready: true }).collect()
    }

    /// Eight threads that each take their next job when they are done with one: when the last is done, and when the first dozen of the ring are. Each job:
    /// how long it takes, and from when on it can begin.
    fn frame(jobs: &[(u32, u32)], order: bool) -> (u32, u32) {
        let mut waits: Vec<_> = jobs.iter().copied().enumerate().collect();
        // Until when each is busy, and whether with a job taken ahead of its turn.
        let mut threads = [(0u32, false); 8];
        let mut first = 0;
        while !waits.is_empty() {
            let free = (0..8).min_by_key(|&i| threads[i].0).unwrap();
            let now = threads[free].0;
            threads[free].1 = false;
            let asked: Vec<_> = waits.iter().map(|&(_, (takes, from))| Waits { takes, ready: from <= now }).collect();
            let k = if order && threads.iter().filter(|t| t.1).count() < 4 { choice(&asked, 8) } else { 0 };
            let (place, (takes, from)) = waits.remove(k);
            threads[free] = (now.max(from) + takes, k > 0);
            if place < 12 {
                first = first.max(threads[free].0);
            }
        }
        (threads.iter().map(|t| t.0).max().unwrap(), first)
    }

    #[test]
    fn the_lighting_no_longer_ends_the_frame() {
        // The city as measured (tenths of a millisecond), in the ring's order: the lighting (98) and the water (65), which can begin after 2.7 ms.
        let city = [
            20, 7, 2, 7, 8, 16, 31, 5, 10, 36, 19, 14, 11, 7, 5, 29, 23, 3, 2, 5, 5, 5, 5, 27, 11, 4, 23, 16, 98, 11, 65, 22, 21, 14, 17, 5,
        ];
        let jobs: Vec<_> = city.iter().map(|&t| (t * 100, if t == 65 { 2_700 } else { 0 })).collect();
        let ((before, first_before), (after, first_after)) = (frame(&jobs, false), frame(&jobs, true));
        assert!(before >= 12_000, "{before}");
        assert!(after <= 10_300, "{after}: no longer than its longest job, or hardly");
        assert!(first_after <= first_before + 1_500, "what the card runs first is not much later: {first_after} and {first_before}");
    }

    #[test]
    fn the_longest_goes_first_and_the_rest_keep_their_order() {
        let mut waits = ready(&[1_600, 500, 5_200, 900, 11_000, 1_200, 8_300, 2_700, 3_300]);
        for next in [11_000, 8_300, 5_200, 3_300] {
            let k = choice(&waits, 8);
            assert_eq!(waits.remove(k).takes, next);
        }
        assert_eq!(choice(&waits, 8), 0, "then the engine's own");
        // One that cannot begin yet is not taken for it.
        let mut waits = ready(&[1_600, 9_000, 4_000]);
        waits[1].ready = false;
        assert_eq!(choice(&waits, 8), 2);
    }

    #[test]
    fn nothing_is_moved_without_need() {
        let choice = |takes: &[u32], threads: u32| choice(&ready(takes), threads);
        assert_eq!(choice(&[], 8), 0);
        assert_eq!(choice(&[500], 8), 0);
        assert_eq!(choice(&[0, 0, 0], 8), 0, "nothing is known yet");
        assert_eq!(choice(&[200, 2_900], 8), 0, "short ones, however few there are");
        assert_eq!(choice(&[4_000; 16], 8), 0, "the others are busy for longer still");
        assert_eq!(choice(&[4_000, 4_000], 8), 0, "the oldest of equally long ones");
        assert_eq!(choice(&[100, 4_000, 4_000], 8), 1);
        assert_eq!(choice(&[100, 4_000], 0), 1, "a count of threads that cannot be");
    }

    #[test]
    fn when_a_job_can_begin_is_learnt() {
        assert_eq!(ready_at(0, 100, 150), 0, "it began when it was taken: no reason to think it has to wait");
        assert_eq!(ready_at(0, 100, 4_100), 4_100, "its thread stood for 4 ms");
        assert_eq!(ready_at(4_000, 100, 4_400), 4_100);
        let at = ready_at(4_000, 4_050, 4_100);
        assert!((3_900..4_000).contains(&at), "{at}: taken when it could begin: a little earlier next time");
        assert_eq!(ready_at(4_000, 9_000, 9_010), at);
        for start in [0, 9_000] {
            let mut ready = start;
            for _ in 0..200 {
                ready = ready_at(ready, ready, ready.max(4_000));
            }
            assert!((3_500..=4_000).contains(&ready), "{ready} from {start}: it settles near the moment it can");
        }
    }

    #[test]
    fn the_average_follows_and_one_hitch_does_not_throw_it() {
        assert_eq!((average(0, 5_000), average(8_000, 8_000), average(8_000, 1_000_000)), (5_000, 8_000, 11_000));
        let after = |from: u32, to: u32, n: u32| (0..n).fold(from, |a, _| average(a, to));
        assert!((9_500..=10_000).contains(&after(2_000, 10_000, 40)));
        assert!(after(1, 6_000, 60) > 5_000, "from next to nothing it still grows");
    }

    /// A ring as the engine has it, and jobs that say no more than their kind.
    struct Ring {
        words: Vec<usize>,
        jobs: Vec<Box<[u32; 4]>>,
        state: State,
    }

    impl Ring {
        fn new(read: u32, on: bool) -> Ring {
            Ring::new_with_policy(read, on, Policy::STOCK)
        }

        fn new_with_policy(read: u32, on: bool, policy: Policy) -> Ring {
            let phases = super::super::places().unwrap().render_phases.as_ref().unwrap();
            let threads = Box::leak(Box::new(8u32));
            let state = State::new(&phases.ring, phases.names, 0, std::ptr::from_ref(threads) as usize, on, policy);
            let mut ring = Ring { words: vec![0; phases.ring.len + 8], jobs: Vec::new(), state };
            ring.set(phases.ring.read_at, read);
            ring
        }

        fn lock(&self) -> usize {
            self.words.as_ptr() as usize + self.state.ring.slots_before
        }

        fn at(&self, offset: usize) -> u32 {
            // SAFETY: words of ours.
            unsafe { ((self.lock() + offset) as *const u32).read() }
        }

        fn set(&mut self, offset: usize, value: u32) {
            let at = (self.words.as_mut_ptr() as usize + self.state.ring.slots_before + offset) as *mut u32;
            // SAFETY: as above.
            unsafe { at.write(value) };
        }

        /// As the render thread queues them; `None`: a thread that takes it is to sleep.
        fn queue(&mut self, kinds: &[Option<u32>]) {
            let r = self.state.ring;
            for kind in kinds {
                let (read, count) = (self.at(r.read_at) as usize, self.at(r.count_at));
                self.words[(read + 1 + count as usize) % r.len] = kind.map_or(0, |kind| {
                    let mut job = Box::new([0u32; 4]);
                    job[r.task_id / 4] = kind;
                    let at = job.as_ptr() as usize;
                    self.jobs.push(job);
                    at
                });
                self.set(r.count_at, count + 1);
            }
        }

        /// What a thread of the engine's does once it has the lock: the kind of job it has then, and what we think it has.
        fn take(&mut self) -> (Option<u32>, Option<Took>) {
            let r = self.state.ring;
            // SAFETY: a ring of ours.
            let took = unsafe { self.state.take(self.lock()) };
            let read = (self.at(r.read_at) + 1) % r.len as u32;
            self.set(r.read_at, read);
            self.set(r.count_at, self.at(r.count_at) - 1);
            let job = self.words[read as usize];
            // SAFETY: a job of ours.
            ((job != 0).then(|| unsafe { ((job + r.task_id) as *const u32).read() }), took)
        }

        fn takes(&self, kinds: &[(usize, u32)]) {
            kinds.iter().for_each(|&(kind, us)| self.state.kinds[kind].takes.store(us, Relaxed));
        }
    }

    #[test]
    fn threads_get_the_longest_across_the_rings_end_and_never_one_of_the_next_frame() {
        for read in [0, 60, 124, 127] {
            let mut ring = Ring::new(read, true);
            ring.takes(&[(1, 10_000), (11, 7_000), (90, 400), (68, 700), (4, 3_100)]);
            ring.queue(&[Some(90), Some(68), Some(68), Some(11), Some(90), Some(1), Some(4), None, None, Some(1)]);
            let kinds: Vec<_> = (0..10).map(|_| ring.take()).collect();
            let took = |kind: usize, ahead| (Some(kind as u32), Some(Took { kind, ahead }));
            assert_eq!(
                kinds,
                [took(1, true), took(11, true), took(4, true), took(90, false), took(68, false), took(68, false), took(90, false), (None, None), (None, None), took(1, false)],
                "from {read}"
            );
            assert_eq!(ring.state.ahead.load(Relaxed), 3);
        }
        // Switched off, nothing moves.
        let mut ring = Ring::new(3, false);
        ring.takes(&[(1, 10_000)]);
        ring.queue(&[Some(90), Some(1)]);
        assert_eq!([ring.take().0, ring.take().0], [Some(90), Some(1)]);
    }

    #[test]
    fn half_of_the_threads_keep_the_order() {
        let mut ring = Ring::new(9, true);
        ring.takes(&[(1, 9_000), (2, 8_000), (3, 7_000), (4, 6_000), (5, 5_000), (90, 10)]);
        ring.queue(&[Some(90), Some(90), Some(5), Some(4), Some(3), Some(2), Some(1)]);
        let took: Vec<_> = (0..4).map(|_| ring.take().1.unwrap()).collect();
        assert_eq!(took.iter().map(|t| t.kind).collect::<Vec<_>>(), [1, 2, 3, 4]);
        assert_eq!(ring.take().1, Some(Took { kind: 90, ahead: false }), "four of eight are ahead");
        // One of them is done.
        ring.state.record(took[2], || ());
        assert_eq!(ring.take().1, Some(Took { kind: 5, ahead: true }));
        assert_eq!(ring.take().1, Some(Took { kind: 90, ahead: false }));
    }

    #[test]
    fn a_long_job_goes_before_others_only_while_it_is_recorded() {
        // SAFETY: the thread's own.
        let rank = || unsafe { GetThreadPriority(GetCurrentThread()) };
        let ring = Ring::new(0, true);
        ring.takes(&[(1, LONG), (2, LONG - 1)]);
        let own = rank();
        assert!(ring.state.record(Took { kind: 1, ahead: false }, rank) > own);
        assert_eq!(rank(), own);
        assert_eq!(ring.state.record(Took { kind: 2, ahead: false }, rank), own);
        let off = Ring::new(0, false);
        off.takes(&[(1, LONG)]);
        assert_eq!(off.state.record(Took { kind: 1, ahead: false }, rank), own);
    }

    #[test]
    fn the_log_says_what_ended_the_frames() {
        let ring = Ring::new(0, true);
        let s = &ring.state;
        assert_eq!(s.line(), None);
        for _ in 0..4 {
            s.begins();
            s.jobs.store(2, Relaxed);
            s.record(Took { kind: 200, ahead: false }, || ());
            s.record(Took { kind: 1, ahead: false }, || std::thread::sleep(std::time::Duration::from_millis(3)));
        }
        s.begins();
        let line = s.line().unwrap();
        assert!(line.starts_with("recording: 4 frames of 2 jobs; all done "), "{line}");
        assert!(line.contains("last done: lighting 100 %; the longest: lighting "), "{line}");
        assert_eq!(s.line(), None);
    }

    /// Simulates `worker_count` recording threads under `policy`, returning
    /// `(makespan_us, first_dozen_done_us, job_start_times_us, max_concurrent_ahead)`.
    fn simulate_city(jobs: &[(u32, u32)], worker_count: usize, order: bool, policy: Policy) -> (u32, u32, Vec<u32>, usize) {
        let mut waits: Vec<_> = jobs.iter().copied().enumerate().collect();
        let mut threads = vec![(0u32, false); worker_count];
        let mut starts = vec![0u32; jobs.len()];
        let mut first = 0u32;
        let mut peak_ahead = 0usize;
        let ahead_limit = policy.ahead_limit(worker_count as u32) as usize;
        while !waits.is_empty() {
            let free = (0..worker_count).min_by_key(|&i| threads[i].0).unwrap();
            let now = threads[free].0;
            threads[free].1 = false;
            let asked: Vec<_> = waits.iter().map(|&(_, (takes, from))| Waits { takes, ready: from <= now }).collect();
            let active_ahead = threads.iter().filter(|t| t.1).count();
            let k = if order && active_ahead < ahead_limit {
                choice_with(&asked, worker_count as u32, policy)
            } else {
                0
            };
            let (place, (takes, from)) = waits.remove(k);
            let start = now.max(from);
            starts[place] = start;
            threads[free] = (start + takes, k > 0);
            peak_ahead = peak_ahead.max(threads.iter().filter(|t| t.1).count());
            if place < 12 {
                first = first.max(threads[free].0);
            }
        }
        (threads.iter().map(|t| t.0).max().unwrap(), first, starts, peak_ahead)
    }

    #[test]
    fn wave7a_tuned_policy_reserves_at_least_two_in_order_threads_and_prevents_deadlock() {
        assert_eq!(Policy::TUNED.ahead_limit(0), 0);
        assert_eq!(Policy::TUNED.ahead_limit(1), 0);
        assert_eq!(Policy::TUNED.ahead_limit(2), 1);
        assert_eq!(Policy::TUNED.ahead_limit(3), 1);
        for n in 3..=16u32 {
            let cap = Policy::TUNED.ahead_limit(n);
            assert!(n - cap >= 2, "threads={n} cap={cap} must reserve >=2 strictly in-order threads");
        }
        assert_eq!(Policy::TUNED.ahead_limit(8), 6);
        assert_eq!(Policy::STOCK.ahead_limit(8), 4);
        assert_eq!(Policy::STOCK.ahead_limit(7), 3);

        // Live ring verification: 8 threads take 6 ahead jobs, then the last 2 stay strictly in-order!
        let mut ring = Ring::new_with_policy(9, true, Policy::TUNED);
        ring.takes(&[(1, 9_700), (2, 9_400), (3, 5_300), (4, 4_900), (5, 4_600), (6, 4_300), (7, 4_100), (90, 200)]);
        ring.queue(&[Some(90), Some(90), Some(7), Some(6), Some(5), Some(4), Some(3), Some(2), Some(1)]);
        let first_six: Vec<_> = (0..6).map(|_| ring.take().1.unwrap()).collect();
        assert_eq!(first_six.iter().map(|t| t.kind).collect::<Vec<_>>(), [1, 2, 3, 4, 5, 6]);
        assert!(first_six.iter().all(|t| t.ahead));
        assert_eq!(ring.state.ahead.load(Relaxed), 6);
        // Threads 7 and 8 MUST keep ring order (job 90, NOT job 7) so oldest ring jobs never starve!
        assert_eq!(ring.take().1, Some(Took { kind: 90, ahead: false }));
        assert_eq!(ring.take().1, Some(Took { kind: 90, ahead: false }));
        // Once one ahead thread finishes, job 7 can go ahead.
        ring.state.record(first_six[5], || ());
        assert_eq!(ring.take().1, Some(Took { kind: 7, ahead: false }), "only job 7 left at ring head");
    }

    #[test]
    fn wave7a_tuned_policy_eliminates_city_tail_stranding_of_water_and_job14() {
        // Exact live RX 6950 XT + 7800X3D heavy city workload (~75 ms total across 47 jobs, matching 034602):
        // 40 smaller jobs early/mid-ring (~33 ms) + 7 heavy jobs near the back of the ring (~42.3 ms):
        // job 78 (9.7ms), lighting (9.4ms), cascade shadows 2 (5.3ms),
        // scene/water (4.9ms, ready at 0.5ms), batch lod (4.6ms), job 14 (4.3ms, ready at 1.5ms), trees (4.1ms).
        let mut jobs: Vec<(u32, u32)> = vec![
            (900, 0), (800, 0), (1_100, 0), (700, 0), (900, 0), (1_200, 0), (800, 0), (900, 0),
            (700, 0), (1_000, 0), (800, 0), (900, 0), (1_000, 0), (700, 0), (1_100, 0), (800, 0),
            (900, 0), (700, 0), (900, 0), (800, 0), (700, 0), (900, 0), (800, 0), (700, 0),
            (900, 0), (800, 0), (700, 0), (900, 0), (800, 0), (700, 0), (900, 0), (800, 0),
            (700, 0), (800, 0), (700, 0), (900, 0), (800, 0), (700, 0), (800, 0), (700, 0),
        ];
        let idx_trees = jobs.len();
        jobs.push((4_100, 0));
        let idx_job14 = jobs.len();
        jobs.push((4_300, 1_500)); // job 14 ready at 1.5 ms
        let idx_batch_lod = jobs.len();
        jobs.push((4_600, 0));
        let idx_water = jobs.len();
        jobs.push((4_900, 500)); // scene, water ready at 0.5 ms
        let idx_cascade2 = jobs.len();
        jobs.push((5_300, 0));
        let idx_lighting = jobs.len();
        jobs.push((9_400, 0));
        let idx_job78 = jobs.len();
        jobs.push((9_700, 0));

        let (stock7_ms, _, stock7_starts, _) = simulate_city(&jobs, 7, true, Policy::STOCK);
        let (stock8_ms, _, _, _) = simulate_city(&jobs, 8, true, Policy::STOCK);
        let (tuned8_ms, first_tuned8, tuned8_starts, peak_ahead) = simulate_city(&jobs, 8, true, Policy::TUNED);

        // Stock 7-thread (Wave 6B/6C default) strands water / job 14 / trees late -> >= 12.0 ms makespan.
        assert!(stock7_ms >= 12_000, "stock 7T expected tail stranding >=12.0 ms, got {stock7_ms} (stock8={stock8_ms}, tuned8={tuned8_ms})");
        assert!(
            stock7_starts[idx_water] >= 5_000 || stock7_starts[idx_job14] >= 7_000,
            "stock 7T expected water/job14 tail-stranded: water={} job14={}",
            stock7_starts[idx_water],
            stock7_starts[idx_job14]
        );

        // Wave 7A tuned 8-thread collapses makespan straight onto the ~9.7-10.3 ms job 78 floor!
        assert!(peak_ahead <= 6, "peak_ahead={peak_ahead} must leave >=2 of 8 threads in-order");
        assert!(
            tuned8_ms <= 10_400 && tuned8_ms < stock8_ms,
            "tuned 8T should beat stock 8T and stay near 9.7 ms floor: tuned8={tuned8_ms} stock8={stock8_ms} stock7={stock7_ms}"
        );
        assert!(
            tuned8_ms + 2_000 <= stock7_ms,
            "expected >=2.0 ms speedup vs stock 7T: tuned8={tuned8_ms} vs stock7={stock7_ms} (stock8={stock8_ms})"
        );
        assert!(tuned8_starts[idx_job78] == 0 && tuned8_starts[idx_lighting] == 0 && tuned8_starts[idx_cascade2] == 0);
        assert!(tuned8_starts[idx_batch_lod] == 0, "batch lod should start at t=0: {}", tuned8_starts[idx_batch_lod]);
        assert!(tuned8_starts[idx_water] <= 4_500, "scene, water should start early: {}", tuned8_starts[idx_water]);
        assert!(tuned8_starts[idx_job14] <= 4_600, "job 14 should start early: {}", tuned8_starts[idx_job14]);
        assert!(tuned8_starts[idx_trees] <= 4_600, "trees should start early: {}", tuned8_starts[idx_trees]);
        assert!(first_tuned8 <= 6_500, "first dozen jobs still advance promptly via >=2 in-order threads: {first_tuned8}");
    }

    #[test]
    fn darner_order_tuned_env_zero_preserves_exact_stock_behavior() {
        assert!(parse_order_tuned(None));
        assert!(parse_order_tuned(Some("1")));
        assert!(parse_order_tuned(Some("true")));
        assert!(!parse_order_tuned(Some("0")));
        assert!(!parse_order_tuned(Some(" 0 ")));
        assert!(!parse_order_tuned(Some("off")));
        assert!(!parse_order_tuned(Some("FALSE")));

        assert_eq!(Policy::from_tuned(false), Policy::STOCK);
        assert_eq!(Policy::from_tuned(true), Policy::TUNED);

        // Under DARNER_ORDER_TUNED=0 (Policy::STOCK), a 2.9 ms job stays in-order; under TUNED it can jump.
        let waits = ready(&[200, 2_900]);
        assert_eq!(choice_with(&waits, 8, Policy::from_tuned(false)), 0);
        assert_eq!(choice_with(&waits, 8, Policy::from_tuned(true)), 1);

        // Under DARNER_ORDER_TUNED=0, ahead cap stays threads / 2 (4 on 8 threads).
        let mut ring = Ring::new_with_policy(9, true, Policy::from_tuned(false));
        ring.takes(&[(1, 9_000), (2, 8_000), (3, 7_000), (4, 6_000), (5, 5_000), (90, 10)]);
        ring.queue(&[Some(90), Some(90), Some(5), Some(4), Some(3), Some(2), Some(1)]);
        for _ in 0..4 {
            assert!(ring.take().1.unwrap().ahead);
        }
        assert_eq!(ring.take().1, Some(Took { kind: 90, ahead: false }), "stock cap stops at 4 of 8");
    }

    #[test]
    fn wave16_critical_priority_cap_prevents_thread_starvation_and_logs_tail_job_timing() {
        // 8 recording threads cap TIME_CRITICAL at 2 concurrent critical-path jobs (>=5 ms);
        // medium 2.5–4.9 ms jobs and overflow slots stay at HIGHEST so pc-mapping / Submission / culling workers never starve.
        assert_eq!(max_critical(8), 2);
        assert_eq!(max_critical(6), 2);
        assert_eq!(max_critical(12), 3);
        assert_eq!(target_rank(9_000, 16, true), THREAD_PRIORITY_TIME_CRITICAL);
        assert_eq!(target_rank(9_000, 16, false), THREAD_PRIORITY_HIGHEST);
        assert_eq!(target_rank(4_000, 16, true), THREAD_PRIORITY_HIGHEST);
        assert_eq!(target_rank(9_000, 12, true), THREAD_PRIORITY_HIGHEST);

        // Verify `last done` prints `(takes ms from begins ms)` when the tail job isn't in the top-6 longest (e.g. job 67).
        let ring = Ring::new_with_policy(0, true, Policy::TUNED);
        let s = &ring.state;
        for (kind, us) in [(1, 9_500), (11, 8_400), (76, 7_600), (14, 7_200), (78, 7_000), (81, 6_200), (67, 2_100)] {
            s.kinds[kind].takes.store(us, Relaxed);
            s.kinds[kind].begins.store(if kind == 67 { 19_400 } else { 400 }, Relaxed);
        }
        {
            let mut t = s.tally.lock().unwrap();
            t.frames = 10;
            t.jobs = 650;
            t.last[67] = 8;
            t.last[1] = 2;
        }
        let line = s.line().unwrap();
        assert!(line.contains("job 67 80 % (2.1 ms from 19.4)"), "tail job timing missing: {line}");
    }

    #[test]
    fn wave18_mothercore_phaseorder_1200us_wake_hold_and_retail_pe_sites() {
        assert_eq!(Policy::TUNED.long_us, 1_200);
        assert_eq!(Policy::STOCK.long_us, 3_000);
        assert!(hold_wake_enabled(None));
        assert!(hold_wake_enabled(Some("1")));
        assert!(!hold_wake_enabled(Some("0")));
        assert!(!hold_wake_enabled(Some("off")));

        // 1.4 ms job jumps ahead under Wave 18 tuned (`1.2 ms`), stays in-order under stock (`3.0 ms`).
        let waits = ready(&[200, 1_400]);
        assert_eq!(choice_with(&waits, 8, Policy::TUNED), 1);
        assert_eq!(choice_with(&waits, 8, Policy::STOCK), 0);

        // Verify exact 5-byte `E8 rel32` call instructions against the live retail PE if `HUSTLER_TEST_PROGRAM` is set.
        let Ok(path) = std::env::var("HUSTLER_TEST_PROGRAM") else { return };
        let pe = std::fs::read(&path).expect("read retail PE");
        let pe_off = u32::from_le_bytes(pe[0x3c..0x40].try_into().unwrap()) as usize;
        let num_sec = u16::from_le_bytes(pe[pe_off + 6..pe_off + 8].try_into().unwrap()) as usize;
        let opt_size = u16::from_le_bytes(pe[pe_off + 20..pe_off + 22].try_into().unwrap()) as usize;
        let sec_start = pe_off + 24 + opt_size;
        let rva_to_raw = |rva: usize| -> usize {
            for i in 0..num_sec {
                let s = sec_start + i * 40;
                let vsize = u32::from_le_bytes(pe[s + 8..s + 12].try_into().unwrap()) as usize;
                let vaddr = u32::from_le_bytes(pe[s + 12..s + 16].try_into().unwrap()) as usize;
                let raw_ptr = u32::from_le_bytes(pe[s + 20..s + 24].try_into().unwrap()) as usize;
                if rva >= vaddr && rva < vaddr + vsize {
                    return raw_ptr + (rva - vaddr);
                }
            }
            panic!("RVA {rva:#x} not found in PE sections");
        };
        let check = |site: usize, target: usize, label: &str| {
            let raw = rva_to_raw(site);
            assert_eq!(&pe[raw..raw + 5], &call_bytes(site, target), "{label} call site {site:#x} -> {target:#x} mismatch");
        };
        check(WAKE_SITE, WAKE_TARGET, "WAKE_SITE");
        check(UNLOCK_SITES[0], UNLOCK_TARGET, "UNLOCK_SITES[0]");
        check(UNLOCK_SITES[1], UNLOCK_TARGET, "UNLOCK_SITES[1]");
    }
}
