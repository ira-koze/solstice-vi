//! The engine's workers look a moment longer for the next job before they go to sleep,
//! plus lossless AVX2 native-job hot-path replacements and live-toggleable Fast Simulation
//! (distance/visibility entity simulation throttling adapted from PengVIn 0.3.3, GPL-3.0-or-later).
//!
//! The engine cuts the work of a frame into thousands of small jobs (5,500+ in the city, of 20 us each),
//! which the thirteen workers of its two pools take out of queues. A worker that finds none goes to sleep
//! at once, at an event of the system's, and whoever has a job for a pool wakes as many as its jobs can
//! keep busy, less those that are awake. On a PC sleeping and waking cost as much as a job, so a worker
//! looks on for a moment ([`Look`]) before sleeping — capped so idle workers do not starve SMT siblings
//! running D3D12 command-list recording threads (e.g. 8C/16T Ryzen 7 7800X3D).
//!
//! `DARNER_PC_JOB_LOOK=<microseconds>[x<workers>]` overrides the spin window and concurrency cap (`0`
//! disables spinning). `DARNER_NATIVE_JOBS=0` disables the 4 lossless AVX2 hot-path replacements.
//! `DARNER_FAST_SIMULATION=1` enables PengVIn-style distance/visibility simulation rate scaling from start
//! (also live-toggleable in F1).
use std::arch::x86_64::{_mm_pause, _rdtsc};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// A call in the engine's code, and the function it is to.
struct Call {
    at: usize,
    is: [u8; 5],
    to: usize,
}

/// A worker asks its pool for a job.
const ASKS: Call = Call { at: 0x0221_C25C, is: [0xE8, 0x8F, 0x17, 0xB8, 0x02], to: 0x04D9_D9F0 };
/// It sleeps at its event.
const SLEEPS: Call = Call { at: 0x0221_C3BD, is: [0xE8, 0x0E, 0xC1, 0xF5, 0xFD], to: 0x0017_84D0 };
/// A pool wakes one of its workers.
const WAKES: Call = Call { at: 0x04DA_42B1, is: [0xE8, 0x7A, 0x16, 0x26, 0xFB], to: 0x0000_5930 };

/// The two pools that have more than one worker. They stand one behind the other, and each takes from the other when it has nothing itself.
const POOLS: usize = 0x071B_FD00;

/// The engine's functions behind those calls.
static TAKE: AtomicUsize = AtomicUsize::new(0);
static SLEEP: AtomicUsize = AtomicUsize::new(0);
static WAKE: AtomicUsize = AtomicUsize::new(0);

type Take = unsafe extern "system" fn(*const Pool) -> usize;

/// A pool of the engine's workers.
#[repr(C)]
struct Pool {
    _workers: usize,
    queues: *const Queue,
    _number: u32,
    count: u32,
    /// The last queue's number, which is also the one it takes from first.
    last: i32,
    /// What is not done yet, in sixteenths of what keeps a worker busy.
    _left: AtomicU32,
    /// Nought when the engine ends.
    runs: AtomicU32,
    _4: u32,
    /// Whose workers it wakes, too, when there is more than its own can do.
    _helped_by: *const Pool,
    /// Where its workers look when it has nothing.
    second: *const Pool,
    _8: usize,
}
const _: () = assert!(size_of::<Pool>() == 0x40);

/// One of its queues, a ring of 2,048 places.
#[repr(C)]
struct Queue {
    put: AtomicU32,
    taken: AtomicU32,
    _places: [AtomicU32; 0x1800],
}
const _: () = assert!(size_of::<Queue>() == 0x6008);

impl Pool {
    fn queues(&self) -> &[Queue] {
        if self.queues.is_null() || self.last < 0 {
            return &[];
        }
        // SAFETY: the engine makes them with the pool, and they stay.
        unsafe { std::slice::from_raw_parts(self.queues, self.last as usize + 1) }
    }

    /// Checks highest-priority rings first (`last..=0`) so frame-critical render/sim continuations are noticed first.
    fn has_some(&self) -> bool {
        self.queues().iter().rev().any(|q| q.put.load(Relaxed) != q.taken.load(Relaxed))
    }
}

/// How long a worker looks on, and how many may at the same time.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Look {
    micros: u32,
    at_once: u32,
}

const ALL: u32 = 64;

/// Hardware-aware default spin window & concurrent spinner cap.
///
/// Live 7800X3D (8C/16T) telemetry showed even `16 us x 4` spinners burned `7.19 ms/frame`
/// across SMT siblings competing with 8 D3D12 recording threads + 4-way lighting split and
/// pushed wake latency to `222.5 us`. Disabling worker spin-polling (`0 us x 0`) on `<= 16T`
/// (paired with TTAS critical-section + MPMC `PAUSE` spin fixes in `engine::spins`) eliminates
/// spin-poll contention and cuts thread wake latency cleanly. Override via `SOLSTICE_JOB_LOOK`
/// or `DARNER_PC_JOB_LOOK`.
fn default_look(cpus: usize) -> Look {
    if cpus <= 16 {
        Look { micros: 0, at_once: 0 }
    } else if cpus <= 24 {
        Look { micros: 16, at_once: 4 }
    } else {
        Look { micros: 24, at_once: 6 }
    }
}

/// So many of them can take turns, and each has so long.
const MOST: usize = 4;
const TURN: Duration = Duration::from_secs(10);
/// Until the world is drawn, what is counted goes here.
const LOADING: usize = MOST;

/// As written in the variable.
fn looks(text: &str) -> Option<Vec<Look>> {
    let one = |text: &str| {
        let (micros, at_once) = text.trim().split_once('x').map_or((text.trim(), None), |(m, n)| (m, Some(n)));
        Some(Look { micros: micros.parse().ok().filter(|&m| m <= 1000)?, at_once: at_once.map_or(Some(ALL), |n| n.parse().ok())? })
    };
    text.split(',').map(one).collect::<Option<Vec<_>>>().filter(|all| all.len() <= MOST)
}

/// What a thread counts of its own.
#[derive(Clone, Copy)]
enum What {
    /// Jobs found while looking on, looks that found none, and how long both took (in ticks of the processor's clock, as all times here).
    Found,
    Nothing,
    Looked,
    /// Times asleep, and how long it took from the call that ended it until the worker was there.
    Slept,
    Late,
    /// Workers woken, and how long that held the caller up.
    Woke,
    Waking,
}
const WHATS: usize = What::Waking as usize + 1;

/// Every thread has one of these, by turn: a count they shared would cost them more than what it counts.
#[repr(align(128))]
#[derive(Default)]
struct Counts([[AtomicU64; WHATS]; MOST + 1]);

static COUNTS: Mutex<Vec<&'static Counts>> = Mutex::new(Vec::new());
thread_local! {
    static MINE: &'static Counts = {
        let mine: &'static Counts = Box::leak(Box::default());
        COUNTS.lock().unwrap_or_else(PoisonError::into_inner).push(mine);
        mine
    };
}

impl Counts {
    /// (Nobody else writes here.)
    fn add(&self, turn: usize, what: What, n: u64) {
        let count = &self.0[turn][what as usize];
        count.store(count.load(Relaxed) + n, Relaxed);
    }
}

/// How long the frames of a turn took: how many there were for each tenth of a millisecond.
struct Frames {
    took: [AtomicU32; 2048],
    micros: AtomicU64,
    jobs: AtomicU64,
}

impl Frames {
    const fn new() -> Frames {
        Frames { took: [const { AtomicU32::new(0) }; 2048], micros: AtomicU64::new(0), jobs: AtomicU64::new(0) }
    }

    fn one(&self, took: Duration) {
        let micros = took.as_micros() as u64;
        self.took[(micros / 100).min(2047) as usize].fetch_add(1, Relaxed);
        self.micros.fetch_add(micros, Relaxed);
    }

    fn count(&self) -> u64 {
        self.took.iter().map(|n| u64::from(n.load(Relaxed))).sum()
    }

    /// So many of a thousand frames took no longer (milliseconds).
    fn no_longer(&self, of_thousand: u64) -> f32 {
        let wanted = (self.count() * of_thousand).div_ceil(1000);
        let mut seen = 0;
        let at = self.took.iter().position(|n| {
            seen += u64::from(n.load(Relaxed));
            seen >= wanted
        });
        at.map_or(0.0, |at| at as f32 / 10.0)
    }
}

static FRAMES: [Frames; MOST + 1] = [const { Frames::new() }; MOST + 1];

struct State {
    looks: Vec<Look>,
    /// Of the processor's clock, in a microsecond.
    ticks: u64,
    base: usize,
    /// Whose turn it is.
    now: AtomicUsize,
    /// Since when, and what had been taken out of each queue then.
    since: Mutex<(Instant, Vec<u32>)>,
    /// How many look on just now.
    looking: Alone,
}

/// (On a line of its own: all of the workers write it.)
#[repr(align(128))]
struct Alone(AtomicU32);

static STATE: OnceLock<State> = OnceLock::new();

fn ticks() -> u64 {
    // SAFETY: every processor of this kind has it.
    unsafe { _rdtsc() }
}

impl State {
    fn new(base: usize, looks: Vec<Look>) -> State {
        let (at, from) = (Instant::now(), ticks());
        while at.elapsed() < Duration::from_millis(2) {
            std::hint::spin_loop();
        }
        let ticks = (ticks() - from) as f64 / (at.elapsed().as_secs_f64() * 1e6);
        State { looks, ticks: ticks.max(1.0) as u64, base, now: AtomicUsize::new(LOADING), since: Mutex::new((at, Vec::new())), looking: Alone(AtomicU32::new(0)) }
    }

    fn look(&self, turn: usize) -> Look {
        self.looks[if turn == LOADING { 0 } else { turn }]
    }

    /// What has been taken out of each queue of the two pools so far.
    fn taken(&self) -> Vec<u32> {
        if self.base == 0 {
            return Vec::new();
        }
        // SAFETY: the engine's own two pools (all noughts until it makes them).
        let pools = unsafe { std::slice::from_raw_parts((self.base + POOLS) as *const Pool, 2) };
        pools.iter().flat_map(|p| p.queues()).map(|q| q.taken.load(Relaxed)).collect()
    }

    /// Puts the jobs since the last time down to the turn that is on.
    fn settle(&self, since: &mut (Instant, Vec<u32>)) {
        let now = self.taken();
        if now.len() == since.1.len() {
            let jobs: u64 = now.iter().zip(&since.1).map(|(now, then)| u64::from(now.wrapping_sub(*then))).sum();
            FRAMES[self.now.load(Relaxed)].jobs.fetch_add(jobs, Relaxed);
        }
        since.1 = now;
    }

    /// A frame of the world's was shown.
    fn frame(&self, took: Duration) {
        let turn = self.now.load(Relaxed);
        if turn != LOADING {
            FRAMES[turn].one(took);
            if self.looks.len() == 1 {
                return;
            }
        }
        let mut since = self.since.lock().unwrap_or_else(PoisonError::into_inner);
        if turn == LOADING || since.0.elapsed() >= TURN {
            self.settle(&mut since);
            since.0 = Instant::now();
            self.now.store(if turn == LOADING { 0 } else { (turn + 1) % self.looks.len() }, Relaxed);
        }
    }

    fn line(&self, turn: usize, counts: &[&'static Counts]) -> Option<String> {
        let (look, f) = (self.look(turn), &FRAMES[turn]);
        let frames = f.count().max(u64::from(turn == LOADING));
        let of = |what: What| counts.iter().map(|c| c.0[turn][what as usize].load(Relaxed)).sum::<u64>();
        let each = |n: u64| n as f64 / frames as f64;
        let micros = |all: u64, n: u64| all as f64 / self.ticks as f64 / n.max(1) as f64;
        (frames > 0 && of(What::Slept) + of(What::Found) > 0).then(|| {
            format!(
                "jobs: {} look on for {} us: {}each with {:.0} jobs; {:.0} found so, {:.0} looks for nothing, {:.2} ms of looking; {:.0} times asleep, up {:.1} us after \
                 the call; {:.0} calls of {:.1} us, {:.2} ms",
                if look.at_once >= ALL { "all".to_string() } else { look.at_once.to_string() },
                look.micros,
                if turn == LOADING {
                    "until the world was there, all of it as one frame, ".to_string()
                } else {
                    let (half, most, nearly) = (f.no_longer(500), f.no_longer(990), f.no_longer(999));
                    format!("{frames} frames of {:.2} ms, half within {half:.1}, 99 of 100 within {most:.1}, 999 of 1000 within {nearly:.1}, ", f.micros.load(Relaxed) as f64 / 1000.0 / frames as f64)
                },
                each(f.jobs.load(Relaxed)),
                each(of(What::Found)),
                each(of(What::Nothing)),
                micros(of(What::Looked), 1000 * frames),
                each(of(What::Slept)),
                micros(of(What::Late), of(What::Slept)),
                each(of(What::Woke)),
                micros(of(What::Waking), of(What::Woke)),
                micros(of(What::Waking), 1000 * frames),
            )
        })
    }
}

/// A frame of the world's was shown, so long after the one before it.
pub(crate) fn frame(took: Duration) {
    if let Some(state) = STATE.get() {
        state.frame(took);
    }
}

/// What the workers did, for the log.
pub(crate) fn lines() -> Vec<String> {
    let Some(state) = STATE.get() else { return Vec::new() };
    state.settle(&mut state.since.lock().unwrap_or_else(PoisonError::into_inner));
    let counts = COUNTS.lock().unwrap_or_else(PoisonError::into_inner);
    (0..state.looks.len()).chain([LOADING]).filter_map(|turn| state.line(turn, &counts)).collect()
}

/// Whether PengVIn-style Fast Simulation (distance/visibility entity rate scaling) is currently enabled.
pub(crate) fn fast_simulation() -> bool {
    fast_sim::enabled()
}

/// Live-toggles Fast Simulation on or off (takes effect on the very next simulation tick).
pub(crate) fn set_fast_simulation(on: bool) {
    fast_sim::set_enabled(on);
}

/// Whether `DARNER_FAST_SIMULATION` in the environment fixed the Fast Simulation toggle.
pub(crate) fn fast_simulation_env_fixed() -> bool {
    fast_sim::env_fixed()
}

/// In place of the engine's function where a worker asks its own pool.
unsafe extern "system" fn next(pool: *const Pool) -> usize {
    // SAFETY: the function this stands in for, and the pool it was called with.
    let (take, pool) = unsafe { (std::mem::transmute::<usize, Take>(TAKE.load(Relaxed)), &*pool) };
    // SAFETY: as above.
    let job = unsafe { take(pool) };
    match STATE.get() {
        // (A pool with one worker has work now and then: that one sleeps.)
        Some(state) if job == 0 && pool.count > 1 => {
            let turn = state.now.load(Relaxed);
            // SAFETY: as above.
            MINE.with(|mine| unsafe { look_on(state, state.look(turn), pool, take, |what, n| mine.add(turn, what, n)) })
        }
        _ => job,
    }
}

/// There was nothing in `pool`: looks there and in its second one until there is something or the time is over (nought).
///
/// # Safety
/// `take` takes a job out of a pool.
unsafe fn look_on(state: &State, look: Look, pool: &Pool, take: Take, count: impl Fn(What, u64)) -> usize {
    if look.micros == 0 || look.at_once == 0 || state.looking.0.load(Relaxed) >= look.at_once {
        return 0;
    }
    let mut found = 0;
    if state.looking.0.fetch_add(1, Relaxed) < look.at_once {
        // SAFETY: the engine's own, or none.
        let second = unsafe { pool.second.as_ref() };
        let (begun, most) = (ticks(), u64::from(look.micros) * state.ticks);
        let half = most / 2;
        let gone = loop {
            for from in [Some(pool), second].into_iter().flatten() {
                if from.has_some() {
                    // SAFETY: by contract. (Somebody else may have been quicker.)
                    found = unsafe { take(from) };
                    if found != 0 {
                        break;
                    }
                }
            }
            let gone = ticks().saturating_sub(begun);
            if found != 0 || gone >= most || pool.runs.load(Relaxed) == 0 {
                break gone;
            }
            // Fast 4-pause catch in the first half of the spin window; calmer 16-pause backoff in
            // the second half to yield SMT execution resources to recording threads on Zen 4.
            let pauses = if gone < half { 4 } else { 16 };
            for _ in 0..pauses {
                _mm_pause();
            }
        };
        count(if found != 0 { What::Found } else { What::Nothing }, 1);
        count(What::Looked, gone);
    }
    state.looking.0.fetch_sub(1, Relaxed);
    found
}

/// When the worker at an event was last woken. (Two events in the same place: a wrong time now and then in a log.)
static WOKEN: [AtomicU64; 1024] = [const { AtomicU64::new(0) }; 1024];

fn woken(event: usize) -> &'static AtomicU64 {
    &WOKEN[(event >> 2) % WOKEN.len()]
}

fn count(all: impl IntoIterator<Item = (What, u64)>) {
    if let Some(state) = STATE.get() {
        let turn = state.now.load(Relaxed);
        MINE.with(|mine| all.into_iter().for_each(|(what, n)| mine.add(turn, what, n)));
    }
}

/// The engine's own, and what it took.
unsafe extern "system" fn sleep(event: usize) -> u32 {
    // SAFETY: the function this stands in for, with its argument.
    let answer = unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(usize) -> u32>(SLEEP.load(Relaxed))(event) };
    let (now, called) = (ticks(), woken(event).swap(0, Relaxed));
    count([(What::Slept, 1), (What::Late, if called == 0 { 0 } else { now.saturating_sub(called) })]);
    answer
}

/// The engine's own, and what it took.
unsafe extern "system" fn wake(event: usize) -> i32 {
    let begun = ticks();
    woken(event).store(begun, Relaxed);
    // SAFETY: the function this stands in for, with its argument.
    let answer = unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(usize) -> i32>(WAKE.load(Relaxed))(event) };
    count([(What::Woke, 1), (What::Waking, ticks().saturating_sub(begun))]);
    answer
}

fn parse_env_flag(val: Option<&str>) -> Option<bool> {
    let v = val?.trim();
    if v.is_empty() {
        return None;
    }
    match v.to_ascii_lowercase().as_str() {
        "0" | "false" | "off" | "no" => Some(false),
        "1" | "true" | "on" | "yes" => Some(true),
        _ => None,
    }
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    let cpus = std::thread::available_parallelism().map_or(8, |n| n.get());
    let asked = std::env::var("SOLSTICE_JOB_LOOK").ok().or_else(|| std::env::var("DARNER_PC_JOB_LOOK").ok());
    let looks = asked.as_deref().and_then(looks).unwrap_or_else(|| {
        if let Some(asked) = &asked {
            tracing::warn!("the engine: DARNER_PC_JOB_LOOK={asked} says nothing: microseconds[xworkers], up to {MOST} of them");
        }
        vec![default_look(cpus)]
    });
    tracing::info!("the engine: its workers look on before they sleep ({cpus} logical CPUs): {looks:?}");
    let _ = STATE.set(State::new(base, looks));
    for (call, ours, engines) in [(&ASKS, next as *const () as usize, &TAKE), (&SLEEPS, sleep as *const () as usize, &SLEEP), (&WAKES, wake as *const () as usize, &WAKE)] {
        engines.store(base + call.to, Release);
        // SAFETY: by contract; the bytes are compared, and ours take and give what the engine's do.
        unsafe { darner_loader::call_site(base + call.at, &call.is, ours) }.map_err(|e| format!("the engine: its workers at +{:#x}: {e}", call.at))?;
    }
    // SAFETY: retail 1.0.2.1 byte-verified lossless AVX2 job-path replacements & live-toggleable Fast Simulation.
    unsafe {
        native_accel::install(base);
        fast_sim::install(base);
    }
    Ok(())
}

// =================================================================================================
// Lossless AVX2/FMA/POPCNT Native Job Hot-Path Replacements (adapted from PengVIn 0.3.3, GPL-3.0)
// =================================================================================================
mod native_accel {
    use std::arch::x86_64::*;

    pub(super) struct Site {
        pub(super) name: &'static str,
        pub(super) rva: usize,
        pub(super) entry: &'static [u8],
    }

    pub(super) const INDEX_LOOKUP: Site = Site {
        name: "index_lookup",
        rva: 0x0004_7DC0,
        entry: &[0x56, 0x83, 0x79, 0x1C, 0x00],
    };
    pub(super) const RELEASE_DEPENDENCIES: Site = Site {
        name: "release_dependencies",
        rva: 0x04E5_3AD0,
        entry: &[0x48, 0x0F, 0xBF, 0xC2, 0x48, 0xC7, 0xC2, 0xE0, 0xFD, 0xFF, 0xFF],
    };
    pub(super) const RECYCLE_BUCKETS: Site = Site {
        name: "recycle_buckets",
        rva: 0x055A_E100,
        entry: &[0x56, 0x48, 0x8B, 0x81, 0x10, 0x00, 0x0F, 0x00],
    };
    pub(super) const SPHERE_SELECT: Site = Site {
        name: "sphere_select",
        rva: 0x054C_03E0,
        entry: &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x48],
    };

    #[derive(Clone, Copy)]
    #[repr(C)]
    pub(super) struct Spheres {
        pub(super) count: i32,
        pub(super) x: *const f32,
        pub(super) y: *const f32,
        pub(super) z: *const f32,
        pub(super) radius_squared: *const f32,
    }

    #[repr(align(64))]
    struct Lookup([[u8; 8]; 256]);

    static PACK: Lookup = {
        let mut rows = [[0; 8]; 256];
        let mut mask = 0usize;
        while mask < 256 {
            let mut bits = mask;
            let mut row = [mask.trailing_ones() as u8; 8];
            let mut i = 0;
            while bits != 0 {
                row[i] = bits.trailing_zeros() as u8;
                bits &= bits - 1;
                i += 1;
            }
            rows[mask] = row;
            mask += 1;
        }
        Lookup(rows)
    };

    #[target_feature(enable = "avx2,fma,popcnt")]
    pub(super) unsafe extern "win64" fn sphere_select(
        indices: *mut u32,
        distances: *mut f32,
        written: u32,
        spheres: *const Spheres,
        first: u32,
        end: u32,
        center: *const f32,
    ) -> u32 {
        match end.checked_sub(first) {
            None | Some(0) => written,
            Some(1) => unsafe { compact::<1>(indices, distances, written, spheres, first, end, center) },
            Some(2) => unsafe { select_batches::<2>(indices, distances, written, spheres, first, end, center) },
            _ => unsafe { select_batches::<0>(indices, distances, written, spheres, first, end, center) },
        }
    }

    #[inline(never)]
    #[target_feature(enable = "avx2,fma,popcnt")]
    unsafe extern "win64" fn select_batches<const N: u32>(
        indices: *mut u32,
        distances: *mut f32,
        written: u32,
        spheres: *const Spheres,
        first: u32,
        end: u32,
        center: *const f32,
    ) -> u32 {
        unsafe { compact::<N>(indices, distances, written, spheres, first, end, center) }
    }

    #[inline(always)]
    unsafe fn compact<const N: u32>(
        indices: *mut u32,
        distances: *mut f32,
        mut written: u32,
        spheres: *const Spheres,
        first: u32,
        end: u32,
        center: *const f32,
    ) -> u32 {
        unsafe {
            let spheres = *spheres;
            let count = _mm256_set1_epi32(spheres.count);
            let x = _mm256_set1_ps(*center);
            let y = _mm256_set1_ps(*center.add(1));
            let z = _mm256_set1_ps(*center.add(2));
            let lanes = _mm256_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7);
            let mut ids = _mm256_or_si256(_mm256_set1_epi32((first << 3) as i32), lanes);
            let blocks = if N == 0 { end - first } else { N };
            for i in 0..blocks {
                let block = first + i;
                let start = block as usize * 8;
                let dx = _mm256_sub_ps(_mm256_loadu_ps(spheres.x.add(start)), x);
                let dy = _mm256_sub_ps(_mm256_loadu_ps(spheres.y.add(start)), y);
                let dz = _mm256_sub_ps(_mm256_loadu_ps(spheres.z.add(start)), z);
                let xy = _mm256_fmadd_ps(dy, dy, _mm256_mul_ps(dx, dx));
                let d2 = _mm256_fmadd_ps(dz, dz, xy);
                let radius = _mm256_loadu_ps(spheres.radius_squared.add(start));
                let inside = _mm256_cmp_ps::<_CMP_LE_OS>(d2, radius);
                let valid = _mm256_and_ps(inside, _mm256_castsi256_ps(_mm256_cmpgt_epi32(count, ids)));
                let mask = _mm256_movemask_ps(valid) as u8;
                if mask != 0 {
                    let order = _mm256_cvtepu8_epi32(_mm_loadl_epi64(PACK.0[usize::from(mask)].as_ptr().cast()));
                    let positions = _mm256_and_si256(ids, _mm256_castps_si256(valid));
                    let values = _mm256_and_ps(d2, valid);
                    _mm256_storeu_si256(indices.add(written as usize).cast(), _mm256_permutevar8x32_epi32(positions, order));
                    _mm256_storeu_ps(distances.add(written as usize), _mm256_permutevar8x32_ps(values, order));
                    written = written.wrapping_add(mask.count_ones());
                }
                ids = _mm256_add_epi32(ids, _mm256_set1_epi32(8));
            }
        }
        written
    }

    #[repr(C)]
    pub(super) struct Buckets {
        pub(super) slots: *mut *mut Node,
        pub(super) capacity: u32,
        pub(super) _reserved: u32,
        pub(super) count: u32,
        pub(super) _storage: [u8; 20],
        pub(super) free: *mut Node,
    }

    #[repr(C)]
    pub(super) struct Node {
        pub(super) free_next: *mut Node,
        pub(super) _payload: [u8; 24],
        pub(super) next: *mut Node,
    }

    const _: () = {
        assert!(std::mem::offset_of!(Buckets, count) == 0x10);
        assert!(std::mem::offset_of!(Buckets, free) == 0x28);
        assert!(std::mem::offset_of!(Node, next) == 0x20);
    };

    #[target_feature(enable = "avx2")]
    pub(super) unsafe extern "win64" fn recycle_buckets(owner: *mut u8) -> *mut Buckets {
        unsafe {
            let table = owner.add(0x0F_0010).cast::<*mut Buckets>().read();
            let capacity = (*table).capacity as usize;
            let mut left = (*table).count;
            if left != 0 && capacity != 0 {
                let slots = (*table).slots;
                let mut head = (*table).free;
                let mut i = 0;
                while left != 0 && capacity - i >= 16 {
                    let mut used = 0u32;
                    for j in (0..16).step_by(4) {
                        let row = _mm256_loadu_si256(slots.add(i + j).cast());
                        let empty = _mm256_cmpeq_epi64(row, _mm256_setzero_si256());
                        used |= (!(_mm256_movemask_pd(_mm256_castsi256_pd(empty)) as u32) & 15) << j;
                    }
                    while used != 0 && left != 0 {
                        let at = i + used.trailing_zeros() as usize;
                        used &= used - 1;
                        release_chain(slots.add(at), &mut head, &mut left);
                    }
                    i += 16;
                }
                while left != 0 && i < capacity {
                    if !slots.add(i).read().is_null() {
                        release_chain(slots.add(i), &mut head, &mut left);
                    }
                    i += 1;
                }
                (*table).free = head;
            }
            (*table).count = 0;
            owner.add(0x0F_001C).cast::<u32>().write(0x3000);
            table
        }
    }

    #[inline(always)]
    unsafe fn release_chain(slot: *mut *mut Node, head: &mut *mut Node, left: &mut u32) {
        unsafe {
            let mut node = slot.read();
            while !node.is_null() {
                let next = (*node).next;
                (*node).free_next = *head;
                *head = node;
                *left = left.wrapping_sub(1);
                node = next;
            }
            slot.write(std::ptr::null_mut());
        }
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub(super) struct Pair {
        pub(super) key: u32,
        pub(super) value: u32,
    }

    #[repr(C)]
    pub(super) struct Indices {
        pub(super) _header: [u8; 24],
        pub(super) capacity: u32,
        pub(super) entries: u32,
        pub(super) slots: *const Pair,
        pub(super) single: *const u8,
        pub(super) _rest: [u8; 60],
        pub(super) count: u16,
    }

    const _: () = {
        assert!(std::mem::offset_of!(Indices, slots) == 0x20);
        assert!(std::mem::offset_of!(Indices, single) == 0x28);
        assert!(std::mem::offset_of!(Indices, count) == 0x6C);
    };

    pub(super) unsafe extern "win64" fn index_lookup(map: *const Indices, key: u32, result: *mut u32) -> bool {
        unsafe {
            if (*map).entries == 0 {
                let count = u32::from((*map).count);
                if key < count {
                    result.write_unaligned(key);
                    return true;
                }
                if count == 1 && (*map).single.add(0x1C).cast::<u32>().read() == key {
                    result.write_unaligned(0);
                    return true;
                }
                return false;
            }
            let capacity = (*map).capacity;
            if key == u32::MAX || capacity == 0 {
                return false;
            }
            let mask = capacity - 1;
            let mut index = key & mask;
            let slots = (*map).slots;
            loop {
                let pair = slots.add(index as usize);
                let found = (*pair).key;
                if found == key {
                    result.write_unaligned((*pair).value);
                    return true;
                }
                if found == u32::MAX {
                    return false;
                }
                index = (index + 1) & mask;
            }
        }
    }

    pub(super) const STRIDE: usize = 0x220;

    #[target_feature(enable = "avx2")]
    pub(super) unsafe extern "win64" fn release_dependencies(graph: *mut u8, job: i16) {
        unsafe {
            let rows = graph.add(0x1AA0).cast::<*const u8>().read();
            let row = rows.add((job as u32) as usize * STRIDE);
            let counts = graph.add(0x310);
            let update = |offset: usize, half: bool| {
                let load = |p: *const u8| {
                    if half {
                        _mm256_zextsi128_si256(_mm_loadu_si128(p.cast()))
                    } else {
                        _mm256_loadu_si256(p.cast())
                    }
                };
                let store = |p: *mut u8, value| {
                    if half {
                        _mm_storeu_si128(p.cast(), _mm256_castsi256_si128(value));
                    } else {
                        _mm256_storeu_si256(p.cast(), value);
                    }
                };
                let mut carry = load(row.add(offset));
                let mut pending = _mm256_setzero_si256();
                if _mm256_testz_si256(carry, carry) != 0 {
                    for bit in 0..7 {
                        pending = _mm256_or_si256(pending, load(counts.add(bit * STRIDE + offset)));
                    }
                    store(counts.add(7 * STRIDE + offset), pending);
                    return;
                }
                for bit in 0..7 {
                    let plane = counts.add(bit * STRIDE + offset);
                    let old = load(plane);
                    let next = _mm256_xor_si256(old, carry);
                    carry = _mm256_andnot_si256(old, carry);
                    pending = _mm256_or_si256(pending, next);
                    store(plane, next);
                }
                store(counts.add(7 * STRIDE + offset), pending);
            };
            let head = counts.addr() & 16;
            if head != 0 {
                update(0, true);
            }
            for offset in (head..STRIDE - head).step_by(32) {
                update(offset, false);
            }
            if head != 0 {
                update(STRIDE - 16, true);
            }
            graph.add(0x1850).write(1);
        }
    }

    pub(super) unsafe fn install(base: usize) {
        if super::parse_env_flag(std::env::var("DARNER_NATIVE_JOBS").ok().as_deref()) == Some(false) {
            tracing::info!("jobs: native AVX2 hot-path replacements disabled (DARNER_NATIVE_JOBS=0)");
            return;
        }
        let mut active: Vec<&'static str> = Vec::new();
        let mut try_place = |site: &Site, hook: usize| {
            // SAFETY: caller verified `base` is the mapped title image; `darner_loader::replace` checks `entry` bytes first.
            match unsafe { darner_loader::replace(base + site.rva, site.entry, hook) } {
                Ok(()) => active.push(site.name),
                Err(e) => tracing::warn!("jobs: keeping title's {} (+{:#x}): {e}", site.name, site.rva),
            }
        };
        try_place(&INDEX_LOOKUP, index_lookup as *const () as usize);
        if is_x86_feature_detected!("avx2") {
            try_place(&RELEASE_DEPENDENCIES, release_dependencies as *const () as usize);
            try_place(&RECYCLE_BUCKETS, recycle_buckets as *const () as usize);
            if is_x86_feature_detected!("fma") && is_x86_feature_detected!("popcnt") {
                try_place(&SPHERE_SELECT, sphere_select as *const () as usize);
            }
        }
        if !active.is_empty() {
            tracing::info!("jobs: native AVX2 hot-path replacements active ({}) (DARNER_NATIVE_JOBS=0: off)", active.join(", "));
        }
    }
}

// =================================================================================================
// Live-Toggleable Fast Simulation (PengVIn 0.3.3 entity_rates, retail 1.0.2.1, GPL-3.0-or-later)
//
// Keeps the player, aimed targets, seen entities within 14m, fighting peds within 100m (50m unseen),
// and co-posed ped groups at 100% full frame rate while scaling distant/off-screen entity/crowd/driver
// and off-screen vehicle-effect ticks so 60-120 FPS doesn't multiply background CPU sim linearly.
// Zero audio hooks (audio stays 100% stock).
// =================================================================================================
mod fast_sim {
    use super::*;

    const HERTZ: [f32; 2] = [30.0, 15.0];
    pub(super) const LEVEL_HERTZ: [f32; 3] = [30.0, 20.0, 12.0];
    pub(super) const REACH: [f32; 4] = [0.0, 45.0, 90.0, 160.0];
    const UNSEEN: f32 = 40.0;
    pub(super) const NEAR: f32 = 45.0;
    const FIGHT_SEEN: f32 = 100.0;
    const FIGHT_UNSEEN: f32 = 50.0;
    const SEEN: u8 = 0xFB;
    const VIEWS: u8 = 0x0F;
    const DUE: u8 = 0x08;
    const FORCED_RATE: u8 = 0x50;
    const AFTER_PHYSICS: u8 = 0x04;
    const PED: u8 = 3;
    const SECTOR: f32 = 32.0;

    // Retail 1.0.2.1 globals.
    const TURN: usize = 0x0A94_378C;
    const REAL_STEP: usize = 0x0A94_3774;
    const NOW_MS: usize = 0x0A95_5174;
    const PLAYER_PTR: usize = 0x0AB5_6E38;
    const VIEWED_TABLE: usize = 0x0AB7_5FB0;
    const PED_GROUPS: usize = 0x0AB7_EF10;
    const DIRECTOR_KIND: usize = 0x0ABB_E8D0;
    const CLOCK_MS: usize = 0x0ABB_EF40;
    const FRAME_NUM: usize = 0x0ABB_EF44;
    const GAME_STEP: usize = 0x0ABB_EF4C;
    const DRIVER_POOL: usize = 0x0A21_B6A0;

    // Crowd sleep constants: wall-clock off-screen grace >= 0.5 s (never 95 ms at 86 FPS!).
    const HIDDEN_SECONDS: f32 = 0.5;
    const HIDDEN_FRAMES_MIN: u32 = 8;
    const HIDDEN_FRAMES_MAX: u32 = 180;
    const RETURNED_FRAMES: u32 = 4;
    // 4-way set-associative lock-free entity slot table (1024 sets x 4 ways = 4096 entries).
    const SETS: usize = 1024;
    const WAYS: usize = 4;
    const TABLE_LEN: usize = SETS * WAYS;
    const EMPTY_SLOT: u64 = u64::MAX;
    const ASLEEP_NEAR: f32 = 25.0;
    const ASLEEP_MIDDLE: f32 = 60.0;
    const ASLEEP_FAR: f32 = 120.0;
    const NEAR_SECONDS: f32 = 0.2;
    const MIDDLE_SECONDS: f32 = 0.4;
    const FAR_SECONDS: f32 = 0.8;
    const SLOWEST_HERTZ: f32 = 0.9 / FAR_SECONDS;
    const LONGEST: u32 = 100;
    const AHEAD: usize = 128;

    // Driver throttling constants.
    const DRV_EVERY: f32 = 35.0;
    const DRV_CLOSE: f32 = 55.0;
    const DRV_STOPPED: f32 = 0.25;
    const DRV_LOOKED_MS: u32 = 500;
    const DRV_MOST: usize = 512;
    const DRV_FORCED: u32 = 0x8;
    const DRV_SLICEABLE: u32 = 0x4;
    const DRV_SLICED: u32 = 0x10;
    const DRV_LEAVING: u32 = 0x7FFE;

    // Vehicle effects off-screen cadence (1 of 4 frames) — strictly for genuinely distant off-screen vehicles.
    const FX_TURNS: u32 = 4;
    const FX_VIEWS: u32 = VIEWS as u32;
    const FX_DISTANT: f32 = 60.0;

    #[inline]
    fn pack_slot(id: u32, val: u32) -> u64 {
        let packed = (u64::from(id) << 32) | u64::from(val);
        if packed == EMPTY_SLOT { EMPTY_SLOT - 1 } else { packed }
    }

    #[inline]
    pub(super) fn set_base(id: u32) -> usize {
        let h = (id ^ (id >> 16)).wrapping_mul(0x45D9_F3B);
        (((h ^ (h >> 16)) as usize) & (SETS - 1)) * WAYS
    }

    /// Lock-free 4-way set-associative table tracking per-ped visibility and sleep schedules
    /// without direct-mapped `id % 2048` collision thrashing.
    pub(super) struct SlotTable {
        seen_frame: [AtomicU64; TABLE_LEN],
        seen_again: [AtomicU32; TABLE_LEN],
        wake_at: [AtomicU64; TABLE_LEN],
    }

    impl SlotTable {
        pub(super) const fn new() -> Self {
            Self {
                seen_frame: [const { AtomicU64::new(EMPTY_SLOT) }; TABLE_LEN],
                seen_again: [const { AtomicU32::new(0) }; TABLE_LEN],
                wake_at: [const { AtomicU64::new(EMPTY_SLOT) }; TABLE_LEN],
            }
        }

        #[inline]
        pub(super) fn lookup_seen(&self, id: u32) -> Option<(usize, u32)> {
            let base = set_base(id);
            for way in 0..WAYS {
                let idx = base + way;
                let held = self.seen_frame[idx].load(Relaxed);
                if held != EMPTY_SLOT && (held >> 32) as u32 == id {
                    return Some((idx, held as u32));
                }
            }
            None
        }

        #[inline]
        pub(super) fn last_seen(&self, id: u32) -> Option<u32> {
            self.lookup_seen(id).map(|(_, frame)| frame)
        }

        #[inline]
        pub(super) fn peek_seen_again(&self, id: u32) -> bool {
            self.lookup_seen(id).is_some_and(|(idx, _)| self.seen_again[idx].load(Relaxed) == id)
        }

        /// Inserts or updates `(id, at)` in its 4-way set; evicts the stalest way on a full set
        /// and resets `seen_again`/`wake_at` on victim reuse so stale state never leaks across IDs.
        pub(super) fn upsert_seen(&self, id: u32, at: u32, now_frame: u32) -> usize {
            let base = set_base(id);
            let mut empty = None;
            let mut victim = base;
            let mut oldest_age = 0u32;
            for way in 0..WAYS {
                let idx = base + way;
                let held = self.seen_frame[idx].load(Relaxed);
                if held == EMPTY_SLOT {
                    if empty.is_none() {
                        empty = Some(idx);
                    }
                    continue;
                }
                if (held >> 32) as u32 == id {
                    self.seen_frame[idx].store(pack_slot(id, at), Relaxed);
                    return idx;
                }
                let age = now_frame.wrapping_sub(held as u32);
                if age >= oldest_age {
                    oldest_age = age;
                    victim = idx;
                }
            }
            let target = empty.unwrap_or(victim);
            self.seen_again[target].store(0, Relaxed);
            self.wake_at[target].store(EMPTY_SLOT, Relaxed);
            self.seen_frame[target].store(pack_slot(id, at), Relaxed);
            target
        }

        #[inline]
        pub(super) fn swap_seen_again(&self, slot: usize, next_id: u32) -> u32 {
            self.seen_again[slot].swap(next_id, Relaxed)
        }

        #[inline]
        pub(super) fn load_wake(&self, slot: usize, id: u32) -> Option<u32> {
            let held = self.wake_at[slot].load(Relaxed);
            (held != EMPTY_SLOT && (held >> 32) as u32 == id).then_some(held as u32)
        }

        #[inline]
        pub(super) fn store_wake(&self, slot: usize, id: u32, wake_frame: u32) {
            self.wake_at[slot].store(pack_slot(id, wake_frame), Relaxed);
        }

        #[inline]
        pub(super) fn clear_wake(&self, id: u32) {
            if let Some((idx, _)) = self.lookup_seen(id) {
                self.wake_at[idx].store(EMPTY_SLOT, Relaxed);
            }
        }
    }

    static FAST_SIM: AtomicBool = AtomicBool::new(false);
    static ENV_FIXED: AtomicBool = AtomicBool::new(false);
    static STEP: AtomicU32 = AtomicU32::new(0);
    static ORIG_SLOWEST: AtomicU32 = AtomicU32::new(0);
    static PERIODS: [AtomicU8; 2] = [const { AtomicU8::new(1) }; 2];
    static LEVEL_PERIODS: [AtomicU8; 3] = [const { AtomicU8::new(1) }; 3];
    static SLOTS: SlotTable = SlotTable::new();
    static WAKE_LOAD: [AtomicU32; AHEAD] = [const { AtomicU32::new(0) }; AHEAD];
    static LAST_ASLEEP_FRAME: AtomicU32 = AtomicU32::new(0);
    static DRIVER_FRAME: AtomicU32 = AtomicU32::new(0);

    pub(super) fn enabled() -> bool {
        FAST_SIM.load(Relaxed)
    }

    pub(super) fn set_enabled(on: bool) {
        let prev = FAST_SIM.swap(on, Release);
        if prev != on {
            tracing::info!("fast_simulation: {}", if on { "ON (live)" } else { "OFF (live)" });
        }
    }

    pub(super) fn env_fixed() -> bool {
        ENV_FIXED.load(Relaxed)
    }

    #[repr(C)]
    struct Manager {
        _head: [u8; 0x2C],
        nominal_step: f32,
        _scales: [u8; 0x38],
        slowest: f32,
        _waits: [u8; 0x28],
        rates: [f32; 4],
        _budget: [u8; 0x48],
        growth: f32,
        _shrink: [u8; 0x10],
        distances: [f32; 4],
    }

    #[repr(C)]
    struct List {
        capacity: u32,
        count: u32,
        items: *mut Item,
    }

    #[repr(C)]
    struct Item {
        entity: *const u8,
        cost: f32,
        _reserved: u32,
        score: f32,
        due: u8,
        seen: u8,
        _tail: [u8; 2],
    }

    #[repr(C)]
    struct EntityPool {
        items: *mut u8,
        stride: u32,
        capacity: u32,
        _used: [u8; 0x18],
        states: *const u32,
        live: u32,
    }

    const _: () = {
        assert!(std::mem::offset_of!(Manager, nominal_step) == 0x2C);
        assert!(std::mem::offset_of!(Manager, slowest) == 0x68);
        assert!(std::mem::offset_of!(Manager, rates) == 0x94);
        assert!(std::mem::offset_of!(Manager, growth) == 0xEC);
        assert!(std::mem::offset_of!(Manager, distances) == 0x100);
        assert!(std::mem::offset_of!(List, items) == 8);
        assert!(std::mem::offset_of!(Item, score) == 0x10);
        assert!(std::mem::offset_of!(Item, seen) == 0x15);
        assert!(size_of::<Item>() == 0x18);
        assert!(std::mem::offset_of!(EntityPool, capacity) == 0x0C);
        assert!(std::mem::offset_of!(EntityPool, states) == 0x28);
        assert!(std::mem::offset_of!(EntityPool, live) == 0x30);
    };

    type LevelsFn = unsafe extern "win64" fn(*mut Manager, *const List);
    type PedDataFn = unsafe extern "win64" fn(u32) -> *const u8;
    type ShareFn = unsafe extern "win64" fn(*mut Manager, *const List);
    type DirectorFn = unsafe extern "win64" fn(u32) -> *const u8;
    type AfterPhysicsFn = unsafe extern "win64" fn(*const u8, usize, usize, usize) -> u64;
    type AfterCameraFn = unsafe extern "win64" fn(*mut u8, f32, usize) -> u64;
    type GroupOfFn = unsafe extern "win64" fn(*const u8, u32) -> *const u8;
    type DriversPassFn = unsafe extern "win64" fn();
    type EffectsUpdateFn = unsafe extern "win64" fn(*const u8);

    struct Title {
        base: usize,
        levels: LevelsFn,
        ped_data: PedDataFn,
        share: ShareFn,
        director: DirectorFn,
        after_physics: AfterPhysicsFn,
        after_camera: AfterCameraFn,
        group_of: GroupOfFn,
        drivers_pass: DriversPassFn,
        effects_update: EffectsUpdateFn,
    }

    static TITLE: OnceLock<Title> = OnceLock::new();

    #[inline(always)]
    unsafe fn read<T: Copy>(at: *const u8, offset: usize) -> T {
        unsafe { at.add(offset).cast::<T>().read_unaligned() }
    }

    #[inline(always)]
    unsafe fn global<T: Copy>(base: usize, rva: usize) -> T {
        unsafe { ((base + rva) as *const T).read_volatile() }
    }

    fn advance_step(step: f32) -> f32 {
        let step = step.clamp(0.002, 0.1);
        let held = f32::from_bits(STEP.load(Relaxed));
        let smooth = if held > 0.0 { held + (step - held) * 0.05 } else { step };
        STEP.store(smooth.to_bits(), Relaxed);
        smooth
    }

    fn current_step() -> f32 {
        f32::from_bits(STEP.load(Relaxed))
    }

    unsafe fn scaled_step(base: usize, step: f32) -> f32 {
        let game: f32 = unsafe { global(base, GAME_STEP) };
        let real: f32 = unsafe { global(base, REAL_STEP) };
        if real > 0.0 { step * (game / real).clamp(0.02, 1.0) } else { step }
    }

    pub(super) fn steady<const N: usize>(held: &[AtomicU8; N], hertz: [f32; N], step: f32) -> [u8; N] {
        std::array::from_fn(|i| {
            let wanted = 1.0 / (step * hertz[i]);
            let kept = held[i].load(Relaxed);
            if (wanted - f32::from(kept)).abs() <= 0.65 {
                return kept;
            }
            let period = wanted.round().clamp(1.0, 63.0) as u8;
            held[i].store(period, Relaxed);
            period
        })
    }

    pub(super) fn asleep_rest(apart: f32, fights: bool) -> Option<f32> {
        let within = |m: f32| apart <= m * m;
        match fights {
            true if within(FIGHT_UNSEEN) => None,
            true => Some(NEAR_SECONDS),
            false if within(ASLEEP_NEAR) => None,
            false if within(ASLEEP_MIDDLE) => Some(NEAR_SECONDS),
            false if within(ASLEEP_FAR) => Some(MIDDLE_SECONDS),
            false => Some(FAR_SECONDS),
        }
    }

    unsafe fn distance_squared(a: *const u8, b: *const u8) -> f32 {
        unsafe {
            let within = [read::<[f32; 3]>(a, 0x70), read::<[f32; 3]>(b, 0x70)];
            let sector = [read::<[i16; 2]>(a, 0x7C), read::<[i16; 2]>(b, 0x7C)];
            let mut apart = 0.0;
            for i in 0..3 {
                let mut along = within[0][i] - within[1][i];
                if i < 2 {
                    along += (f32::from(sector[0][i]) - f32::from(sector[1][i])) * SECTOR;
                }
                apart += along * along;
            }
            apart
        }
    }

    unsafe fn viewed(base: usize, entity: *const u8, views: u32) -> bool {
        unsafe {
            let kind = usize::from(read::<u8>(entity, 0x30) & 31);
            let marks = ((base + VIEWED_TABLE + kind * 16) as *const *const u32).read_volatile();
            if marks.is_null() {
                return true;
            }
            let index = read::<u32>(entity, 0x9C) as usize & 0x1_FFFF;
            marks.add(index / 8).read_volatile() >> (index % 8 * 4) & views != 0
        }
    }

    unsafe fn fighting(title: &Title, entity: *const u8) -> Option<bool> {
        unsafe {
            if read::<u8>(entity, 0x30) != PED {
                return None;
            }
            let ped = (title.ped_data)(read(entity, 0x9C));
            if ped.is_null() {
                return None;
            }
            let mind: *const u8 = read(ped, 0x1078);
            if mind.is_null() {
                return Some(false);
            }
            let now: u32 = global(title.base, NOW_MS);
            let until: u32 = read(mind, 0x180);
            Some(until.wrapping_sub(now) as i32 > 0 || read::<u32>(mind, 0x1A0).wrapping_add(read(mind, 0x1AC)) != 0)
        }
    }

    unsafe fn player_ptr(base: usize) -> *const u8 {
        unsafe { global(base, PLAYER_PTR) }
    }

    unsafe fn aimed_at(title: &Title, player: *const u8) -> [*const u8; 2] {
        unsafe {
            let ped = (title.ped_data)(read(player, 0x9C));
            let aim: *const u8 = if ped.is_null() { std::ptr::null() } else { read(ped, 0x10B0) };
            if aim.is_null() { [std::ptr::null(); 2] } else { [read(aim, 0x4E0), read(aim, 0xF70)] }
        }
    }

    unsafe fn items<'a>(list: *const List) -> &'a mut [Item] {
        unsafe {
            match (*list).count as usize {
                0 => &mut [],
                count => std::slice::from_raw_parts_mut((*list).items, count),
            }
        }
    }

    unsafe fn rate_of(base: usize, director: *const u8) -> *mut u8 {
        unsafe {
            let kind: u8 = global(base, DIRECTOR_KIND);
            let first = director.add(0x18 + usize::from(kind) * 6);
            for i in 0..6 {
                let slot = first.add(i).read();
                if slot != 0x1E {
                    return read(director, 0xA0 + usize::from(slot) * 8);
                }
            }
            std::ptr::null_mut()
        }
    }

    pub(super) fn hidden_frames_for_step(step: f32) -> u32 {
        let step = if step.is_finite() && step > 0.0 { step.clamp(0.002, 0.1) } else { 1.0 / 60.0 };
        (HIDDEN_SECONDS / step).ceil().clamp(HIDDEN_FRAMES_MIN as f32, HIDDEN_FRAMES_MAX as f32) as u32
    }

    pub(super) fn should_skip_vehicle_fx(turn: u32, entity_salt: u32, seen_in_any_view: bool, apart_sq: Option<f32>) -> bool {
        if seen_in_any_view {
            return false;
        }
        let Some(apart_sq) = apart_sq else {
            return false;
        };
        if apart_sq < FX_DISTANT * FX_DISTANT {
            return false;
        }
        !turn.wrapping_add(entity_salt).is_multiple_of(FX_TURNS)
    }

    fn last_seen(id: u32) -> Option<u32> {
        SLOTS.last_seen(id)
    }

    unsafe fn keep_close(title: &Title, items: &mut [Item]) {
        unsafe {
            let player = player_ptr(title.base);
            if player.is_null() {
                return;
            }
            let targets = aimed_at(title, player);
            let unseen = (REACH[1] / UNSEEN) * (REACH[1] / UNSEEN);
            let every = REACH[1] * REACH[1];
            let often = REACH[2] * REACH[2] * 0.99;
            for item in items {
                if item.entity.is_null() {
                    continue;
                }
                let seen = item.seen & SEEN != 0;
                if !seen {
                    item.score *= unseen;
                }
                if item.score < every {
                    continue;
                }
                if item.entity == player || targets.contains(&item.entity) {
                    item.score = 0.0;
                    continue;
                }
                let apart = distance_squared(item.entity, player);
                if seen && apart < NEAR * NEAR {
                    item.score = 0.0;
                } else if seen && apart < FIGHT_SEEN * FIGHT_SEEN {
                    if fighting(title, item.entity) == Some(true) {
                        item.score = 0.0;
                    }
                } else if !seen && item.score > often && apart < FIGHT_UNSEEN * FIGHT_UNSEEN && fighting(title, item.entity) == Some(true) {
                    item.score = often;
                }
            }
        }
    }

    unsafe extern "win64" fn hook_levels(manager: *mut Manager, list: *const List) {
        let title = TITLE.get().unwrap();
        if !FAST_SIM.load(Relaxed) {
            unsafe { (title.levels)(manager, list) };
            return;
        }
        unsafe {
            let step = advance_step(global(title.base, REAL_STEP));
            keep_close(title, items(list));
            let periods = steady(&LEVEL_PERIODS, LEVEL_HERTZ, step);
            let rates = (*manager).rates;
            let distances = (*manager).distances;
            let growth = (*manager).growth;
            let nominal = (*manager).nominal_step;
            for (i, period) in periods.into_iter().enumerate() {
                (*manager).rates[i + 1] = 1.0 / ((f32::from(period) + 0.5) * nominal);
            }
            (*manager).distances = REACH;
            (*manager).growth = 1.0;
            (title.levels)(manager, list);
            (*manager).rates = rates;
            (*manager).distances = distances;
            (*manager).growth = growth;
        }
    }

    fn wake_load(frame: u32) -> &'static AtomicU32 {
        &WAKE_LOAD[frame as usize % AHEAD]
    }

    unsafe fn asleep_begin(manager: *mut Manager, frame: u32) -> bool {
        let last = LAST_ASLEEP_FRAME.swap(frame, Relaxed);
        for past in 0..frame.wrapping_sub(last).min(AHEAD as u32) {
            wake_load(last.wrapping_add(past)).store(0, Relaxed);
        }
        unsafe {
            let hertz = (*manager).slowest;
            if !(hertz > 0.0 && hertz <= 60.0) {
                return false;
            }
            if ORIG_SLOWEST.load(Relaxed) == 0 {
                ORIG_SLOWEST.store(hertz.to_bits(), Relaxed);
            }
            (*manager).slowest = hertz.min(SLOWEST_HERTZ);
        }
        true
    }

    fn asleep_next(frame: u32, frames: u32) -> u32 {
        let wait = (frames - frames / 4..=frames)
            .min_by_key(|&w| (wake_load(frame.wrapping_add(w)).load(Relaxed), frames - w))
            .unwrap();
        wake_load(frame.wrapping_add(wait)).fetch_add(1, Relaxed);
        wait
    }

    unsafe fn asleep_keep(rate: *mut u8, slot: usize, id: u32, frame: u32, seconds: f32, step: f32) {
        let frames = (seconds / step).clamp(1.0, LONGEST as f32) as u32;
        let waited: f32 = unsafe { read(rate, 0x10C) };
        let left = if waited + step > 1.0 / SLOWEST_HERTZ {
            0
        } else if let Some(wake_frame) = SLOTS.load_wake(slot, id) {
            wake_frame.wrapping_sub(frame) as i32
        } else {
            i32::from(unsafe { read::<u8>(rate, 0x116) })
        }
        .clamp(0, frames as i32) as u32;
        let wait = if left == 0 { asleep_next(frame, frames) } else { left };
        SLOTS.store_wake(slot, id, frame.wrapping_add(wait));
        unsafe { rate.add(0x116).write(left as u8) };
    }

    /// Clears `rate+0x116` before `(title.share)` executes whenever a returning ped re-enters view,
    /// preventing the 1-frame frozen stale pose and violent snap on camera pan.
    pub(super) unsafe fn clear_returned_countdown(rate: *mut u8) -> bool {
        if rate.is_null() {
            return false;
        }
        unsafe {
            if read::<u8>(rate, 0x119) & FORCED_RATE == 0 && read::<u8>(rate, 0x116) != 0 {
                rate.add(0x116).write(0);
                return true;
            }
        }
        false
    }

    unsafe extern "win64" fn hook_crowd_share(manager: *mut Manager, list: *const List) {
        let title = TITLE.get().unwrap();
        if !FAST_SIM.load(Relaxed) {
            let saved = ORIG_SLOWEST.swap(0, Relaxed);
            if saved != 0 {
                unsafe { (*manager).slowest = f32::from_bits(saved) };
            }
            unsafe { (title.share)(manager, list) };
            return;
        }
        unsafe {
            let list_items = items(list);
            let frame: u32 = global(title.base, FRAME_NUM);
            let step = current_step().max(global::<f32>(title.base, REAL_STEP).clamp(0.002, 0.1));
            let hidden_frames = hidden_frames_for_step(step);

            // Pass 1 (PRE-SHARE): wake returning peds BEFORE `(title.share)` reads `rate+0x116` (at `0x5008173`).
            for item in list_items.iter() {
                let entity = item.entity;
                if entity.is_null() || read::<u8>(entity, 0x30) != PED {
                    continue;
                }
                let seen = item.seen & VIEWS != 0;
                if !seen {
                    continue;
                }
                let id: u32 = read(entity, 0x9C);
                let last = SLOTS.last_seen(id);
                let returned = last.is_none_or(|l| frame.wrapping_sub(l) > RETURNED_FRAMES);
                let again = SLOTS.peek_seen_again(id);
                if !(returned || again) {
                    continue;
                }
                let director = (title.director)(id);
                if director.is_null() {
                    continue;
                }
                let rate = rate_of(title.base, director);
                if clear_returned_countdown(rate) {
                    SLOTS.clear_wake(id);
                }
            }

            (title.share)(manager, list);

            // Pass 2 (POST-SHARE): update 4-way slot state, sleep genuinely distant/off-screen peds (> 0.5 s),
            // and keep returned peds awake on their settle frame.
            let player = player_ptr(title.base);
            let sleeping = asleep_begin(manager, frame) && !player.is_null();
            for item in list_items {
                let entity = item.entity;
                if entity.is_null() || read::<u8>(entity, 0x30) != PED {
                    continue;
                }
                let id: u32 = read(entity, 0x9C);
                let last = SLOTS.last_seen(id);
                let seen = item.seen & VIEWS != 0;
                let slot = if seen || last.is_none() {
                    let at = if seen { frame } else { frame.wrapping_sub(hidden_frames + 1) };
                    SLOTS.upsert_seen(id, at, frame)
                } else {
                    SLOTS.lookup_seen(id).map_or_else(|| SLOTS.upsert_seen(id, frame.wrapping_sub(hidden_frames + 1), frame), |(idx, _)| idx)
                };
                let returned = seen && last.is_none_or(|l| frame.wrapping_sub(l) > RETURNED_FRAMES);
                let again = seen && SLOTS.swap_seen_again(slot, if returned { id } else { 0 }) == id;
                let resting = sleeping && !seen && last.is_some_and(|l| frame.wrapping_sub(l) > hidden_frames);
                if !(returned || again || resting) {
                    continue;
                }
                let director = (title.director)(id);
                if director.is_null() {
                    continue;
                }
                let rate = rate_of(title.base, director);
                if rate.is_null() || read::<u8>(rate, 0x119) & FORCED_RATE != 0 {
                    continue;
                }
                if resting {
                    let fights = fighting(title, entity) == Some(true);
                    if entity != player
                        && let Some(seconds) = asleep_rest(distance_squared(entity, player), fights)
                    {
                        asleep_keep(rate, slot, id, frame, seconds, step);
                    }
                } else if read::<u8>(rate, 0x116) != 0 && read::<u8>(rate, 0x11A) & DUE != 0 {
                    rate.add(0x116).write(0);
                }
            }
        }
    }

    unsafe fn grouped(title: &Title, id: u32) -> bool {
        unsafe {
            let groups: *const u8 = global(title.base, PED_GROUPS);
            if groups.is_null() {
                return false;
            }
            let group = (title.group_of)(groups.add(0x280), id);
            !group.is_null() && read::<u32>(group, 4) > 1
        }
    }

    unsafe fn unwatched(title: &Title, director: *const u8, rate: *const u8, frame: u32) -> bool {
        let hidden_frames = hidden_frames_for_step(current_step());
        unsafe {
            let entity: *const u8 = read(director, 0);
            !rate.is_null()
                && read::<u8>(entity, 0x30) == PED
                && entity != player_ptr(title.base)
                && read::<u8>(rate, 0xE8) & VIEWS == 0
                && read::<u8>(rate, 0x119) & FORCED_RATE == 0
                && last_seen(read(entity, 0x9C)).is_some_and(|l| frame.wrapping_sub(l) > hidden_frames)
                && !grouped(title, read(entity, 0x9C))
        }
    }

    unsafe extern "win64" fn hook_after_physics(part: *const u8, second: usize, third: usize, counter: usize) -> u64 {
        let title = TITLE.get().unwrap();
        if !FAST_SIM.load(Relaxed) {
            return unsafe { (title.after_physics)(part, second, third, counter) };
        }
        unsafe {
            let director: *const u8 = read(part, 0x30);
            let rate = rate_of(title.base, director);
            if !unwatched(title, director, rate, global(title.base, FRAME_NUM)) {
                return (title.after_physics)(part, second, third, counter);
            }
            let marks: u8 = read(rate, 0x119);
            if marks & DUE != 0 || read::<u8>(rate, 0x116) == 0 && read::<u8>(rate, 0x11A) & DUE != 0 {
                rate.add(0x119).write(marks | AFTER_PHYSICS);
            }
            1
        }
    }

    unsafe extern "win64" fn hook_after_camera(director: *mut u8, step: f32, counter: usize) -> u64 {
        let title = TITLE.get().unwrap();
        if !FAST_SIM.load(Relaxed) {
            return unsafe { (title.after_camera)(director, step, counter) };
        }
        unsafe {
            let frame: u32 = global(title.base, FRAME_NUM);
            if !unwatched(title, director, rate_of(title.base, director), frame) {
                return (title.after_camera)(director, step, counter);
            }
            if read::<u32>(director, 0x408) == frame || read::<u32>(director, 0x418) == 1 {
                director.add(0x40C).cast::<u32>().write_unaligned(frame);
            }
            1
        }
    }

    /// Pre-marks a held driver (`[driver+0x60]=0`, `[driver+0x63]=1`) BEFORE `drivers_pass` (`0x1032b10`)
    /// so retail `cmp byte ptr [rbx+0x63], 0; jne 0x1032d08` skips it cleanly before `0x55b8110` or
    /// `[0x6C, 0x74, 0x84, 0x88]` are ever mutated — zero post-execution rollback desync!
    #[inline]
    pub(super) unsafe fn begin_hold_driver(driver: *mut u8) {
        unsafe {
            driver.add(0x60).write(0);
            driver.add(0x63).write(1);
        }
    }

    /// Restores ONLY `[driver+0x63]=0` after `drivers_pass` returns.
    #[inline]
    pub(super) unsafe fn end_hold_driver(driver: *mut u8) {
        unsafe {
            driver.add(0x63).write(0);
        }
    }

    unsafe fn driver_period(driver: *const u8, player: *const u8, every: [u8; 2], now: u32) -> u32 {
        unsafe {
            let entity = (read::<usize>(driver, 8) & !15) as *const u8;
            let reach = read::<f32>(driver, 0x4C).clamp(0.0, 40.0);
            let apart = distance_squared(entity, player);
            if apart < (DRV_EVERY + reach) * (DRV_EVERY + reach) {
                return 1;
            }
            let looked = read::<u8>(driver, 0x62) != 0 || now.wrapping_sub(read(driver, 0x8C)) < DRV_LOOKED_MS;
            if looked && apart < (DRV_CLOSE + reach) * (DRV_CLOSE + reach) {
                return u32::from(every[0].div_ceil(2));
            }
            let moves = read::<f32>(driver, 0x64) >= DRV_STOPPED;
            let sliceable = read::<u32>(driver, 0x28) & DRV_SLICEABLE != 0;
            u32::from(every[usize::from(sliceable && !(looked && moves))])
        }
    }

    unsafe fn each_pool_slot(at: usize, mut visit: impl FnMut(u32, *mut u8)) {
        unsafe {
            let pool = (at as *const *const EntityPool).read();
            if pool.is_null() || (*pool).items.is_null() || (*pool).states.is_null() {
                return;
            }
            let pool = &*pool;
            for slot in 0..pool.capacity.min(0x1_FFFF) {
                if !pool.states.add(slot as usize).read() & pool.live == 0 {
                    visit(slot, pool.items.add(slot as usize * pool.stride as usize));
                }
            }
        }
    }

    unsafe extern "win64" fn hook_drivers() {
        let title = TITLE.get().unwrap();
        if !FAST_SIM.load(Relaxed) {
            unsafe { (title.drivers_pass)() };
            return;
        }
        let frame = DRIVER_FRAME.fetch_add(1, Relaxed);
        let mut held = [std::ptr::null_mut::<u8>(); DRV_MOST];
        let mut count = 0usize;
        unsafe {
            let player = player_ptr(title.base);
            let now: u32 = global(title.base, CLOCK_MS);
            let step = current_step();
            if !player.is_null() && step > 0.0 {
                let every = steady(&PERIODS, HERTZ, step);
                let scaled = scaled_step(title.base, step);
                each_pool_slot(title.base + DRIVER_POOL, |slot, driver| {
                    let entity = (read::<usize>(driver, 8) & !15) as *const u8;
                    if entity.is_null()
                        || read::<u32>(entity, 0xA4) & 0xFFFE == DRV_LEAVING
                        || read::<u8>(driver, 0x63) != 0
                        || read::<u32>(driver, 0x28) & DRV_SLICED != 0
                        || read::<u32>(driver, 0x10) & DRV_FORCED != 0
                        || count == DRV_MOST
                    {
                        return;
                    }
                    let period = driver_period(driver, player, every, now);
                    let waited: f32 = read(driver, 0x68);
                    if frame.wrapping_add(slot) % period == 0 || waited >= (period as f32 + 1.25) * scaled {
                        return;
                    }
                    begin_hold_driver(driver);
                    held[count] = driver;
                    count += 1;
                });
            }
            (title.drivers_pass)();
            for &driver in &held[..count] {
                end_hold_driver(driver);
            }
        }
    }

    unsafe extern "win64" fn hook_effects(effects: *const u8) {
        let title = TITLE.get().unwrap();
        if !FAST_SIM.load(Relaxed) {
            unsafe { (title.effects_update)(effects) };
            return;
        }
        unsafe {
            let turn: u32 = global(title.base, TURN);
            let entity = (read::<usize>(effects, 8) & !15) as *const u8;
            let waits = if entity.is_null() {
                false
            } else {
                let player = player_ptr(title.base);
                let apart_sq = (!player.is_null()).then(|| distance_squared(entity, player));
                let seen_any = viewed(title.base, entity, FX_VIEWS);
                should_skip_vehicle_fx(turn, read::<u32>(entity, 0xF8), seen_any, apart_sq)
            };
            if !waits {
                (title.effects_update)(effects);
            }
        }
    }

    pub(super) const HASH_CHECKS: &[(usize, usize, &str)] = &[
        (0x500_7760, 0x500_7875, "426c465d876f13ef0887d91b1f7c25ff33ccb1b4cbf487217aae6f3025e46059"),
        (0x500_7880, 0x500_7AA7, "91e9bc05a7a0227079a806c9378a5479f66f7ed594044ecb27ac77c3edc79947"),
        (0x014_12A0, 0x014_16B7, "4508f7f6c587e329ae8a1595bd988568cd7efb83abb06690c1e9672ae68469da"),
        (0x4DA_6540, 0x4DA_658B, "bc7112e28a700645c1f575a9e0a076650def43900f16fad7897e014ae489f2f2"),
        (0x500_8010, 0x500_85D6, "c2ea445ec77e39ffe1fe5dfb83bfc721b3942d25b0054e2e5423c5cc0110f390"),
        (0x506_4F50, 0x506_502D, "fc26e0c9d445cf72eb75cc68605b14b2b01813688a607d7609adcbf7bbb8970c"),
        (0x500_1B40, 0x500_1CAB, "85775994050069c31343b4feb3dd52de67f4c236af213a74b07ef8b9ed797779"),
        (0x4EC_A8C0, 0x4EC_AA05, "1a3eef293eaea2056edc964f213bf414d5671a79f5c365f66966dccaf7ebb6cb"),
        (0x103_2AF0, 0x103_2B03, "49139f588122c974ea2e30610924be2eddc4bc8a4b7e97ec6b9928b0d50ca035"),
        (0x103_2B10, 0x103_3245, "72c3218feb0a63736e4b2cf6a6cf618062c4679a5afade03222a3158b3783e9e"),
        (0x4EC_12D0, 0x4EC_12FD, "da348628d61b4c6abcaa610928acaf4cbb2b429ff5996d3fe8a06710d11afaf0"),
    ];

    pub(super) const CALL_SITES: &[(&str, usize, [u8; 5], usize)] = &[
        ("entity_rates", 0x500_77B1, [0xE8, 0xEA, 0x9A, 0x13, 0xFB], 0x014_12A0),
        ("crowd_rates", 0x500_77BC, [0xE8, 0x4F, 0x08, 0x00, 0x00], 0x500_8010),
        ("unwatched_after_physics", 0x506_4F30, [0xE8, 0x1B, 0x00, 0x00, 0x00], 0x506_4F50),
        ("unwatched_after_camera", 0x399_458D, [0xE8, 0xAE, 0xD5, 0x66, 0x01], 0x500_1B40),
        ("entity_drivers", 0x2E2_7BE4, [0xE8, 0x07, 0xAF, 0x20, 0xFE], 0x103_2AF0),
        ("vehicle_effects_0", 0x3D9_0AA8, [0xE8, 0x33, 0x07, 0x13, 0x01], 0x4EC_11E0),
        ("vehicle_effects_1", 0x3D9_0AF9, [0xE8, 0xE2, 0x06, 0x13, 0x01], 0x4EC_11E0),
        ("vehicle_effects_2", 0x3D9_0C81, [0xE8, 0x5A, 0x05, 0x13, 0x01], 0x4EC_11E0),
        ("vehicle_effects_3", 0x3D9_0CCB, [0xE8, 0x10, 0x05, 0x13, 0x01], 0x4EC_11E0),
        ("vehicle_effects_4", 0x3D9_0E2A, [0xE8, 0xB1, 0x03, 0x13, 0x01], 0x4EC_11E0),
        ("vehicle_effects_5", 0x3D9_0E7A, [0xE8, 0x61, 0x03, 0x13, 0x01], 0x4EC_11E0),
    ];

    pub(super) fn hashes_match(image: &[u8]) -> bool {
        HASH_CHECKS.iter().all(|&(start, end, expected)| {
            end <= image.len() && blake3::hash(&image[start..end]).to_hex().as_str() == expected
        })
    }

    pub(super) unsafe fn install(base: usize) {
        if let Some(flag) = super::parse_env_flag(std::env::var("DARNER_FAST_SIMULATION").ok().as_deref()) {
            FAST_SIM.store(flag, Release);
            ENV_FIXED.store(true, Release);
        }
        if super::parse_env_flag(std::env::var("DARNER_NATIVE_JOBS").ok().as_deref()) == Some(false) {
            return;
        }
        let all_match = HASH_CHECKS.iter().all(|&(start, end, expected)| {
            // SAFETY: caller guarantees `base` is the mapped title PE image.
            let slice = unsafe { std::slice::from_raw_parts((base + start) as *const u8, end - start) };
            blake3::hash(slice).to_hex().as_str() == expected
        });
        if !all_match {
            tracing::warn!("fast_simulation: retail 1.0.2.1 hashes differ; keeping title simulation untouched");
            return;
        }
        let title = unsafe {
            Title {
                base,
                levels: std::mem::transmute::<usize, LevelsFn>(base + 0x014_12A0),
                ped_data: std::mem::transmute::<usize, PedDataFn>(base + 0x4DA_6540),
                share: std::mem::transmute::<usize, ShareFn>(base + 0x500_8010),
                director: std::mem::transmute::<usize, DirectorFn>(base + 0x4D9_FA40),
                after_physics: std::mem::transmute::<usize, AfterPhysicsFn>(base + 0x506_4F50),
                after_camera: std::mem::transmute::<usize, AfterCameraFn>(base + 0x500_1B40),
                group_of: std::mem::transmute::<usize, GroupOfFn>(base + 0x4EC_A8C0),
                drivers_pass: std::mem::transmute::<usize, DriversPassFn>(base + 0x103_2AF0),
                effects_update: std::mem::transmute::<usize, EffectsUpdateFn>(base + 0x4EC_11E0),
            }
        };
        if TITLE.set(title).is_err() {
            return;
        }
        let hooks: [usize; 11] = [
            hook_levels as *const () as usize,
            hook_crowd_share as *const () as usize,
            hook_after_physics as *const () as usize,
            hook_after_camera as *const () as usize,
            hook_drivers as *const () as usize,
            hook_effects as *const () as usize,
            hook_effects as *const () as usize,
            hook_effects as *const () as usize,
            hook_effects as *const () as usize,
            hook_effects as *const () as usize,
            hook_effects as *const () as usize,
        ];
        let mut ok_count = 0usize;
        for (&(name, at, old, _), hook) in CALL_SITES.iter().zip(hooks) {
            // SAFETY: bytes verified above and again by `call_site`; each hook passes straight through when `FAST_SIM == false`.
            match unsafe { darner_loader::call_site(base + at, &old, hook) } {
                Ok(()) => ok_count += 1,
                Err(e) => tracing::warn!("fast_simulation: keeping title's {name} (+{at:#x}): {e}"),
            }
        }
        tracing::info!(
            "fast_simulation: {ok_count}/{} hooks ready (state: {}; live-toggleable in F1 or DARNER_FAST_SIMULATION=1)",
            CALL_SITES.len(),
            if FAST_SIM.load(Relaxed) { "ON" } else { "OFF" }
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_USUAL: Look = Look { micros: 16, at_once: 4 };

    #[test]
    fn the_calls_go_where_it_says() {
        for call in [ASKS, SLEEPS, WAKES] {
            let away = i32::from_le_bytes(call.is[1..].try_into().unwrap());
            assert_eq!((call.is[0], (call.at + 5).wrapping_add_signed(away as isize)), (0xE8, call.to));
        }
        for &(name, at, old, target) in fast_sim::CALL_SITES {
            let away = i32::from_le_bytes(old[1..].try_into().unwrap());
            assert_eq!((old[0], (at + 5).wrapping_add_signed(away as isize)), (0xE8, target), "{name}");
        }
    }

    #[test]
    fn how_long_and_how_many() {
        let look = |micros, at_once| Look { micros, at_once };
        assert_eq!(looks("30"), Some(vec![look(30, ALL)]));
        assert_eq!(looks("50x4, 0,20x13"), Some(vec![look(50, 4), look(0, ALL), look(20, 13)]));
        for not in ["", "x4", "30x", "a", "30,", "1001", "1,2,3,4,5"] {
            assert_eq!(looks(not), None, "{not}");
        }
        // Hardware-aware defaults: tight SMT cap on 7800X3D (16T), scaled gently on wider CPUs.
        assert_eq!(default_look(8), look(0, 0));
        assert_eq!(default_look(16), look(0, 0));
        assert_eq!(default_look(24), look(16, 4));
        assert_eq!(default_look(32), look(24, 6));
    }

    /// Two pools as the engine has them, each the other's second.
    fn pools(counts: [u32; 2]) -> &'static [Pool; 2] {
        let queues = || -> &'static [Queue] { Vec::leak((0..7).map(|_| Queue { put: AtomicU32::new(0), taken: AtomicU32::new(0), _places: [const { AtomicU32::new(0) }; 0x1800] }).collect()) };
        let all: &'static mut [Pool; 2] = Box::leak(Box::new(counts.map(|count| Pool {
            _workers: 0,
            queues: queues().as_ptr(),
            _number: 0,
            count,
            last: 6,
            _left: AtomicU32::new(0),
            runs: AtomicU32::new(1),
            _4: 0,
            _helped_by: std::ptr::null(),
            second: std::ptr::null(),
            _8: 0,
        })));
        let first = &raw const all[0];
        all[0].second = &raw const all[1];
        all[1].second = first;
        all
    }

    /// As the engine's, but a job is the number of its queue and how many there were before it.
    unsafe extern "system" fn take(pool: *const Pool) -> usize {
        for (number, q) in unsafe { &*pool }.queues().iter().enumerate().rev() {
            let one = q.taken.fetch_update(AcqRel, Acquire, |taken| (taken != q.put.load(Acquire)).then(|| taken + 1));
            if let Ok(before) = one {
                return (number + 1) * 1000 + before as usize;
            }
        }
        0
    }

    fn look_for(state: &State, look: Look, pool: &Pool) -> (usize, [u64; 3]) {
        let counted = [const { std::cell::Cell::new(0) }; 3];
        let job = unsafe { look_on(state, look, pool, take, |what, n| counted[what as usize].set(counted[what as usize].get() + n)) };
        (job, counted.map(|n| n.get()))
    }

    #[test]
    fn what_comes_while_it_looks_is_found_in_either_pool() {
        let state = State::new(0, vec![TEST_USUAL]);
        let long = Look { micros: 2_000_000, at_once: 1 };
        for from in [0, 1] {
            let pools = pools([8, 5]);
            let (job, counted) = std::thread::scope(|s| {
                let (state, at) = (&state, &raw const pools[0] as usize);
                let looks = s.spawn(move || look_for(state, long, unsafe { &*(at as *const Pool) }));
                while state.looking.0.load(Relaxed) == 0 {
                    std::thread::yield_now();
                }
                // One in the third queue and one in the fifth, which goes first.
                pools[from].queues()[4].put.fetch_add(1, Release);
                looks.join().unwrap()
            });
            assert_eq!((job, counted[What::Found as usize], counted[What::Nothing as usize]), (5000, 1, 0));
            assert!(counted[What::Looked as usize] < u64::from(long.micros) * state.ticks);
            assert_eq!(state.looking.0.load(Relaxed), 0);
        }
    }

    #[test]
    fn it_ends_when_its_time_is_over_or_the_engine_ends() {
        let (state, pools) = (State::new(0, vec![TEST_USUAL]), pools([8, 5]));
        let begun = Instant::now();
        let (job, counted) = look_for(&state, Look { micros: 3000, at_once: 1 }, &pools[1]);
        assert_eq!((job, counted[0], counted[1]), (0, 0, 1));
        assert!(begun.elapsed() >= Duration::from_micros(2900) && counted[2] >= 3000 * state.ticks);

        pools[1].runs.store(0, Relaxed);
        let begun = Instant::now();
        assert_eq!(look_for(&state, Look { micros: 60_000_000, at_once: 1 }, &pools[1]).0, 0);
        assert!(begun.elapsed() < Duration::from_secs(20));
    }

    #[test]
    fn only_so_many_look_on_at_the_same_time() {
        let (state, pools) = (State::new(0, vec![TEST_USUAL]), pools([8, 5]));
        pools[0].queues()[2].put.store(1, Relaxed);
        state.looking.0.store(4, Relaxed);
        assert_eq!(look_for(&state, Look { micros: 100, at_once: 4 }, &pools[0]), (0, [0; 3]));
        assert_eq!(look_for(&state, Look { micros: 0, at_once: ALL }, &pools[0]), (0, [0; 3]));
        assert_eq!(look_for(&state, Look { micros: 100, at_once: 0 }, &pools[0]), (0, [0; 3]));
        assert_eq!(state.looking.0.load(Relaxed), 4);
        assert_eq!(look_for(&state, Look { micros: 100, at_once: 5 }, &pools[0]).0, 3000);
    }

    #[test]
    fn frames_are_told_apart_by_how_long_they_took() {
        let f = Frames::new();
        (0..980).for_each(|_| f.one(Duration::from_micros(16_640)));
        (0..15).for_each(|_| f.one(Duration::from_micros(25_000)));
        (0..5).for_each(|_| f.one(Duration::from_secs(1)));
        assert_eq!((f.count(), f.no_longer(500), f.no_longer(990), f.no_longer(999)), (1000, 16.6, 25.0, 204.7));
    }

    #[test]
    fn several_take_turns_once_the_world_is_there() {
        let state = State::new(0, vec![TEST_USUAL, Look { micros: 0, at_once: ALL }]);
        assert_eq!((state.now.load(Relaxed), state.look(LOADING)), (LOADING, TEST_USUAL));
        state.frame(Duration::from_millis(16));
        assert_eq!(state.now.load(Relaxed), 0);
        state.frame(Duration::from_millis(16));
        assert_eq!(state.now.load(Relaxed), 0);
        for turn in [1, 0, 1] {
            state.since.lock().unwrap().0 = Instant::now() - TURN;
            state.frame(Duration::from_millis(16));
            assert_eq!(state.now.load(Relaxed), turn);
        }
    }

    #[test]
    fn native_accel_index_lookup_sphere_select_recycle_and_deps_match_scalar() {
        use native_accel::*;
        // 1. index_lookup (direct & hashed)
        let slots = [
            Pair { key: u32::MAX, value: 0 },
            Pair { key: 9, value: 42 },
            Pair { key: 17, value: 99 },
            Pair { key: u32::MAX, value: 0 },
            Pair { key: u32::MAX, value: 0 },
            Pair { key: u32::MAX, value: 0 },
            Pair { key: u32::MAX, value: 0 },
            Pair { key: u32::MAX, value: 0 },
        ];
        let map = Indices { _header: [0; 24], capacity: 8, entries: 2, slots: slots.as_ptr(), single: std::ptr::null(), _rest: [0; 60], count: 0 };
        let mut out = 0u32;
        assert!(unsafe { index_lookup(&map, 9, &mut out) } && out == 42);
        assert!(unsafe { index_lookup(&map, 17, &mut out) } && out == 99);
        assert!(!unsafe { index_lookup(&map, 25, &mut out) });
        assert!(!unsafe { index_lookup(&map, u32::MAX, &mut out) });

        // 2. sphere_select (AVX2 + FMA + POPCNT)
        if is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma") && is_x86_feature_detected!("popcnt") {
            let xs = [0.0f32, 10.0, 2.0, 100.0, 1.0, 0.5, 50.0, 3.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
            let ys = [0.0f32; 16];
            let zs = [0.0f32; 16];
            let r2 = [5.0f32, 5.0, 5.0, 5.0, 5.0, 5.0, 5.0, 9.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0];
            let spheres = Spheres { count: 9, x: xs.as_ptr(), y: ys.as_ptr(), z: zs.as_ptr(), radius_squared: r2.as_ptr() };
            let center = [0.0f32, 0.0, 0.0];
            let mut idx = [0u32; 16];
            let mut dist = [0.0f32; 16];
            let n = unsafe { sphere_select(idx.as_mut_ptr(), dist.as_mut_ptr(), 0, &spheres, 0, 2, center.as_ptr()) };
            assert_eq!(&idx[..n as usize], &[0, 2, 4, 5, 7, 8]);
            assert!((dist[1] - 4.0).abs() < 1e-5 && (dist[4] - 9.0).abs() < 1e-5);
        }

        // 3. recycle_buckets (AVX2)
        if is_x86_feature_detected!("avx2") {
            let mut n1 = Node { free_next: std::ptr::null_mut(), _payload: [0; 24], next: std::ptr::null_mut() };
            let mut n2 = Node { free_next: std::ptr::null_mut(), _payload: [0; 24], next: &mut n1 };
            let mut n3 = Node { free_next: std::ptr::null_mut(), _payload: [0; 24], next: std::ptr::null_mut() };
            let mut slot_arr = [std::ptr::null_mut::<Node>(); 20];
            slot_arr[3] = &mut n2;
            slot_arr[18] = &mut n3;
            let mut buckets = Buckets { slots: slot_arr.as_mut_ptr(), capacity: 20, _reserved: 0, count: 3, _storage: [0; 20], free: std::ptr::null_mut() };
            let mut owner = vec![0u8; 0x0F_0040];
            unsafe { owner.as_mut_ptr().add(0x0F_0010).cast::<*mut Buckets>().write(&mut buckets) };
            let ret = unsafe { recycle_buckets(owner.as_mut_ptr()) };
            assert_eq!(ret, &mut buckets as *mut Buckets);
            assert_eq!(buckets.count, 0);
            assert!(slot_arr.iter().all(|p| p.is_null()));
            assert!(!buckets.free.is_null());
            assert_eq!(unsafe { owner.as_ptr().add(0x0F_001C).cast::<u32>().read() }, 0x3000);
        }

        // 4. release_dependencies (AVX2 bit-sliced 7-plane decrement)
        if is_x86_feature_detected!("avx2") {
            let mut graph = vec![0u8; 0x2000];
            let mut rows = vec![0u8; STRIDE * 2];
            // Job 1 depends on slots 0 and 1 (bits 0 and 1 in byte 0).
            rows[STRIDE] = 0b0000_0011;
            // Initial dependency counts: slot 0 has count=2 (bit1=1), slot 1 has count=1 (bit0=1).
            graph[0x310 + 0 * STRIDE] = 0b0000_0010; // bit 0
            graph[0x310 + 1 * STRIDE] = 0b0000_0001; // bit 1
            unsafe { graph.as_mut_ptr().add(0x1AA0).cast::<*const u8>().write(rows.as_ptr()) };
            unsafe { release_dependencies(graph.as_mut_ptr(), 1) };
            // After decrement: slot 0 -> count=1 (bit0=1, bit1=0), slot 1 -> count=0 (bit0=0, bit1=0).
            assert_eq!(graph[0x310 + 0 * STRIDE], 0b0000_0001);
            assert_eq!(graph[0x310 + 1 * STRIDE], 0b0000_0000);
            // Pending mask (plane 7): slot 0 still pending, slot 1 ready (0).
            assert_eq!(graph[0x310 + 7 * STRIDE], 0b0000_0001);
            assert_eq!(graph[0x1850], 1);
        }
    }

    #[test]
    fn fast_sim_rate_tiers_and_live_toggle_behave_safely() {
        let held = [const { AtomicU8::new(1) }; 3];
        // Wave 24D smooth visible cadence: 30/20/12 Hz at 60 FPS -> periods [2, 3, 5].
        assert_eq!(fast_sim::NEAR, 45.0);
        assert_eq!(fast_sim::REACH, [0.0, 45.0, 90.0, 160.0]);
        assert_eq!(fast_sim::LEVEL_HERTZ, [30.0, 20.0, 12.0]);
        let p60 = fast_sim::steady(&held, fast_sim::LEVEL_HERTZ, 1.0 / 60.0);
        assert_eq!(p60, [2, 3, 5]);
        // Hysteresis keeps steady periods on tiny frametime jitter.
        let p60_jitter = fast_sim::steady(&held, fast_sim::LEVEL_HERTZ, 1.0 / 58.0);
        assert_eq!(p60_jitter, [2, 3, 5]);
        // Nearby & fighting unseen entities stay awake (`None`), distant idle peds sleep smoothly.
        assert_eq!(fast_sim::asleep_rest(10.0 * 10.0, false), None);
        assert_eq!(fast_sim::asleep_rest(40.0 * 40.0, true), None);
        assert_eq!(fast_sim::asleep_rest(40.0 * 40.0, false), Some(0.2));
        assert_eq!(fast_sim::asleep_rest(150.0 * 150.0, false), Some(0.8));

        let was = fast_simulation();
        set_fast_simulation(true);
        assert!(fast_simulation());
        set_fast_simulation(false);
        assert!(!fast_simulation());
        set_fast_simulation(was);
    }

    #[test]
    fn fast_sim_wall_clock_hidden_frames_and_slot_table_are_collision_free() {
        // Wall-clock >= 0.5 s grace across 30/60/86/120/240 FPS (never 95 ms at 86 FPS!).
        assert_eq!(fast_sim::hidden_frames_for_step(1.0 / 30.0), 15);
        assert_eq!(fast_sim::hidden_frames_for_step(1.0 / 60.0), 30);
        assert_eq!(fast_sim::hidden_frames_for_step(1.0 / 86.0), 43);
        assert_eq!(fast_sim::hidden_frames_for_step(1.0 / 120.0), 60);
        assert_eq!(fast_sim::hidden_frames_for_step(1.0 / 240.0), 120);
        assert_eq!(fast_sim::hidden_frames_for_step(0.0), 30);

        // Find 5 distinct IDs that intentionally map to the exact same 4-way set!
        let target_set = fast_sim::set_base(1);
        let colliding: Vec<u32> = (1u32..100_000).filter(|&id| fast_sim::set_base(id) == target_set).take(5).collect();
        assert_eq!(colliding.len(), 5);

        let table = fast_sim::SlotTable::new();
        for (i, &id) in colliding[..4].iter().enumerate() {
            let slot = table.upsert_seen(id, 100 + i as u32, 200);
            table.store_wake(slot, id, 300 + i as u32);
        }
        // All 4 colliding IDs coexist with zero thrashing!
        for (i, &id) in colliding[..4].iter().enumerate() {
            let (slot, frame) = table.lookup_seen(id).expect("4-way set must hold all 4 IDs");
            assert_eq!(frame, 100 + i as u32);
            assert_eq!(table.load_wake(slot, id), Some(300 + i as u32));
        }
        // 5th ID in the same set evicts ONLY the oldest way (`colliding[0]` at frame 100) and resets wake_at.
        let slot5 = table.upsert_seen(colliding[4], 200, 200);
        assert_eq!(table.last_seen(colliding[0]), None);
        assert_eq!(table.load_wake(slot5, colliding[4]), None);
        for &id in &colliding[1..5] {
            assert!(table.last_seen(id).is_some(), "recent ID {id} must stay resident");
        }
    }

    #[test]
    fn fast_sim_pre_share_wake_driver_hold_and_vehicle_fx_guards() {
        // 1. Pre-share countdown clear resets `rate+0x116` before `(title.share)` runs, respecting FORCED_RATE.
        let mut rate = [0u8; 0x120];
        rate[0x116] = 12;
        assert!(unsafe { fast_sim::clear_returned_countdown(rate.as_mut_ptr()) });
        assert_eq!(rate[0x116], 0);
        // Forced-rate peds must remain untouched.
        rate[0x116] = 7;
        rate[0x119] = 0x50;
        assert!(!unsafe { fast_sim::clear_returned_countdown(rate.as_mut_ptr()) });
        assert_eq!(rate[0x116], 7);

        // 2. Driver hold pre-marks `[+0x60]=0, [+0x63]=1` and leaves `[0x6C, 0x74, 0x84, 0x88]` untouched.
        let mut drv = [0u8; 0xA0];
        drv[0x60] = 1;
        drv[0x63] = 0;
        unsafe {
            drv.as_mut_ptr().add(0x6C).cast::<u32>().write_unaligned(0x1122_3344);
            drv.as_mut_ptr().add(0x84).cast::<u32>().write_unaligned(0x5566_7788);
            fast_sim::begin_hold_driver(drv.as_mut_ptr());
        }
        assert_eq!((drv[0x60], drv[0x63]), (0, 1));
        unsafe { fast_sim::end_hold_driver(drv.as_mut_ptr()) };
        assert_eq!((drv[0x60], drv[0x63]), (0, 0));
        assert_eq!(unsafe { drv.as_ptr().add(0x6C).cast::<u32>().read_unaligned() }, 0x1122_3344);
        assert_eq!(unsafe { drv.as_ptr().add(0x84).cast::<u32>().read_unaligned() }, 0x5566_7788);

        // 3. Vehicle FX never skips reflection/pan-visible or close (< 60 m) vehicles; only distant unseen vehicles throttle 1/4.
        assert!(!fast_sim::should_skip_vehicle_fx(1, 0, true, Some(200.0 * 200.0)));
        assert!(!fast_sim::should_skip_vehicle_fx(1, 0, false, None));
        assert!(!fast_sim::should_skip_vehicle_fx(1, 0, false, Some(59.0 * 59.0)));
        assert!(fast_sim::should_skip_vehicle_fx(1, 0, false, Some(65.0 * 65.0)));
        assert!(!fast_sim::should_skip_vehicle_fx(4, 0, false, Some(65.0 * 65.0)));
    }

    #[test]
    #[ignore = "needs the game's program (HUSTLER_TEST_PROGRAM)"]
    fn native_accel_and_fast_sim_match_retail_pe() {
        let file = std::fs::read(std::env::var("HUSTLER_TEST_PROGRAM").unwrap()).unwrap();
        let info = darner_pe::ImageInfo::parse(&file).unwrap();
        let mut image = vec![0u8; info.size_of_image as usize];
        image[..0x1000].copy_from_slice(&file[..0x1000]);
        for section in &info.sections {
            let (from, len) = (section.file_offset as usize, section.file_size.min(section.virtual_size) as usize);
            let len = len.min(file.len().saturating_sub(from));
            if len > 0 {
                image[section.rva as usize..][..len].copy_from_slice(&file[from..][..len]);
            }
        }
        for site in [&native_accel::INDEX_LOOKUP, &native_accel::RELEASE_DEPENDENCIES, &native_accel::RECYCLE_BUCKETS, &native_accel::SPHERE_SELECT] {
            assert_eq!(&image[site.rva..site.rva + site.entry.len()], site.entry, "prologue mismatch for {}", site.name);
        }
        for &(name, at, old, _) in fast_sim::CALL_SITES {
            assert_eq!(&image[at..at + 5], &old, "call site mismatch for {name} (+{at:#x})");
        }
        assert!(fast_sim::hashes_match(&image), "retail 1.0.2.1 blake3 hashes mismatch");
    }
}
