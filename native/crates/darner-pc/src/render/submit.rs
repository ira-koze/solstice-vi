//! Our lists on the card's queues, in the engine's order (`docs/PC_RENDER.md`, "Submission").
//!
//! The engine takes lists, closes them, publishes them in batches, and a thread of its own gives those to its queues. It still does, but the
//! lists and queues it has are ours ([`super::objects`]). A list of the engine's is no more than an order: which lists of ours run, which
//! word it waits for, which it writes behind that ([`Order`]). Its five queues are five of the card's, and each gets that order as it is.
//! (With one of the card's for the four that only have dispatches a frame took as long; and what waits there for a word that is written later
//! has to be held back here, for a queue that waits does nothing else.)
//!
//! **Words.** The engine's queues wait for each other with words in memory whose values only rise. On the card each is a fence
//! ([`Signals`]): the write is a signal, the wait a wait, and either may come first. The memory follows when the card has come that far,
//! which a thread sees to ([`Submission::work`]): the engine's processor looks at some, and at the words of the batches.
//!
//! A list and its memory are used again when the card is through with their batch. What was used last is used next, so that few are in use. To begin
//! them anew takes the driver up to half a millisecond after a long list, so a thread of its own does it ahead ([`Submission::make_ready`]).
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, TryLockError, Weak};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentThread, INFINITE, SetEvent, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_HIGHEST, WaitForSingleObject, WaitOnAddress,
    WakeByAddressAll,
};
use windows::core::{HSTRING, Interface};

use super::card;
use super::clock;
use super::files::word;
use super::labels;
use super::mapper::Mapper;
use super::objects;
use super::overlap::{self, Side, Why};
use super::recorder::{Lists, Open};
use super::slow::{self, On};
use super::space::GpuEpoch;
use crate::d3d::err;

/// The engine's queues: the one for graphics, four for dispatches alone.
pub(crate) const QUEUES: usize = 5;
/// The card's queues: the five engine queues plus two for the end of a frame that runs beside the next ([`overlap`]):
/// `ALONE` (compute-only upscaler path) and `LAST` (high-priority Direct queue for AMD FSR + post-FX + HUD + Present).
pub(crate) const CARDS: usize = QUEUES + 2;
const ALONE: usize = QUEUES;
const LAST: usize = QUEUES + 1;
/// How often words are looked at that no signal of a batch tells of (milliseconds).
const LOOK: u32 = 1;

/// How long [`Submission::still`] waits for the card, and for lists that are not sent yet: another thread may be about to.
const THROUGH: Duration = Duration::from_millis(500);
const UNSENT: Duration = Duration::from_millis(20);

pub(super) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Strictly non-blocking lock helper for `watchdog_diag` so a stalled/suspended thread holding any
/// `Submission` mutex can never deadlock the 4 s watchdog dump.
fn try_guard<T>(m: &Mutex<T>) -> Option<MutexGuard<'_, T>> {
    match m.try_lock() {
        Ok(g) => Some(g),
        Err(TryLockError::Poisoned(p)) => Some(p.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

/// One thing the engine's list has its queue do.
pub(crate) enum Order {
    /// Run a list of ours.
    Run(Open),
    /// Run the upscaler list that begins the end of the frame ([`overlap`]): compute lists run on `ALONE`, Direct lists (AMD FSR) run directly on `LAST`.
    Alone(Open),
    /// Go on when the word there is at least so much.
    Wait { address: u64, value: u64 },
    /// Write it when all before is done. Others may wait for it.
    Write { address: u64, value: u64 },
    /// The same for a word nobody waits for: it may be late.
    Note { address: u64, value: u32 },
}

/// The most a thread sleeps on a word before it looks again by itself (milliseconds): should nobody wake it, that costs a moment and not the game.
const ASLEEP: u32 = 25;

/// How the engine's threads waited for words of ours: over at once, soon, by our call, by the time ([`ASLEEP`]); how long they slept in all.
static WAITS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static SLEPT: AtomicU64 = AtomicU64::new(0);

/// A word of ours that the engine's processor looks at: how far a queue is.
#[repr(C, align(64))]
#[derive(Default)]
pub(crate) struct Word {
    value: AtomicU64,
    /// Events that somebody wants to be set, and from what value on.
    events: Mutex<Vec<(u64, usize)>>,
    /// What it will be when the end of a frame that runs beside the next one is over too ([`Self::wait_soon`]).
    soon: AtomicU64,
}

impl Word {
    pub(crate) fn address(&self) -> u64 {
        self.value.as_ptr() as u64
    }

    pub(crate) fn now(&self) -> u64 {
        self.value.load(Acquire)
    }

    pub(crate) fn reached(&self, value: u64) {
        self.value.store(value, Release);
        self.soon(value);
        // Threads sleep on the word until it changes ([`Word::wait`]): Windows tells them, not the store.
        // SAFETY: an address is all this is: nothing is read there.
        unsafe { WakeByAddressAll(self.value.as_ptr().cast()) };
        lock(&self.events).retain(|&(from, event)| from > value || !set(event));
    }

    /// All of the queue's that `value` stands behind is through but the end of a frame.
    fn soon(&self, value: u64) {
        if !Self::there(self.soon.load(Relaxed), value) {
            self.soon.store(value, Release);
            // SAFETY: as in [`Self::reached`].
            unsafe { WakeByAddressAll(self.soon.as_ptr().cast()) };
        }
    }

    /// Whether `now` is at least `value`, as the engine compares it: 56 bits, which may begin anew.
    fn there(now: u64, value: u64) -> bool {
        now.wrapping_sub(value) & 1 << 55 == 0
    }

    /// The calling thread sleeps until the word is at least `value` ([`Self::there`]).
    pub(crate) fn wait(&self, value: u64) {
        self.waits(&self.value, value);
    }

    /// The same for the thread that begins a frame and lets the card fall so far behind: what is left of the end of a frame is not waited for, if it
    /// is nothing that the frame about to begin could get in the way of ([`overlap::End::is_apart`]).
    pub(crate) fn wait_soon(&self, value: u64) {
        self.waits(&self.soon, value);
    }

    fn waits(&self, word: &AtomicU64, value: u64) {
        let there = |now: u64| Self::there(now, value);
        let over = |how: usize| {
            WAITS[how].fetch_add(1, Relaxed);
        };
        if there(word.load(Acquire)) {
            return over(0);
        }
        // (Going to sleep and being woken takes longer than what is left of many of these waits.)
        for _ in 0..64 {
            std::hint::spin_loop();
            if there(word.load(Acquire)) {
                return over(1);
            }
        }
        let since = Instant::now();
        let mut late = false;
        labels::sleeps(self.address(), value);
        loop {
            let now = word.load(Acquire);
            if there(now) {
                break;
            }
            // SAFETY: the word, and what it was, for as long as the call takes. (It comes back at once if that is not what is there any more.)
            late = unsafe { WaitOnAddress(word.as_ptr().cast(), (&raw const now).cast(), 8, Some(ASLEEP)) }.is_err();
        }
        SLEPT.fetch_add(since.elapsed().as_micros() as u64, Relaxed);
        labels::wakes(self.address(), value);
        slow::spent(On::Card, since.elapsed());
        over(if late { 3 } else { 2 });
    }

    /// `event` is set as soon as the word is at least `value`.
    pub(crate) fn tell(&self, value: u64, event: usize) {
        let mut events = lock(&self.events);
        // (Under the lock: what is reached meanwhile finds it there.)
        if self.now() >= value {
            set(event);
        } else {
            events.push((value, event));
        }
    }
}

/// Sets an event of the engine's. `true`: it is done with.
fn set(event: usize) -> bool {
    // SAFETY: an event the engine gave us for this.
    let _ = unsafe { SetEvent(HANDLE(event as *mut _)) };
    true
}

/// A list and the memory its commands are in.
struct Pair {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList7,
    kind: usize,
    /// It is begun, and the card is not through with it; and whether it was sent to a queue.
    begun: bool,
    sent: bool,
    since: Instant,
    /// Monotonic [`GpuEpoch`] assigned when this pair was opened (`0` when free).
    epoch: u64,
    /// Recorded [`Open::name`] (`listing::number()`) once closed/sent (`0` while open or free).
    list_name: u64,
    /// Recorded [`Open::traces`] (whether the list builds/compacts/traces DXR 1.1 RTAS) once closed/sent.
    traces: bool,
}

/// What goes out with the next call, and what is told of with the next signal.
#[derive(Default)]
struct Going {
    group: Vec<Option<ID3D12CommandList>>,
    ran: Vec<(usize, Vec<u64>)>,
    notes: Vec<(u64, u32)>,
    /// Readback batches staged into VRAM by lists in `group`, kicked onto the hardware COPY queue right behind `ExecuteCommandLists`.
    staged_copies: Vec<PendingCopyList>,
    /// Highest hardware COPY queue fence kicked since the last `signal()`.
    copy_fence: u64,
    /// Wave 21A: Bridge-staged ACE Compute BVH/Update/TLAS flights kicked right behind `ExecuteCommandLists` via `bvh.bridge`.
    staged_bvh: Vec<StagedBvhEntry>,
    /// Highest hardware ACE Compute BVH fence kicked since the last `signal()`.
    bvh_fence: u64,
    signalled: u64,
    /// What the engine's graphics queue is given is the end of a frame, and goes to `LAST`.
    end: bool,
}

/// The end of a frame that ran, or runs, beside the next one.
#[derive(Default)]
struct End {
    /// What it reads and writes.
    of: overlap::End,
    /// Its queue's last signal, the one behind the last end that is over (0: there was none), and `LAST`'s vector clock at `end.n`.
    signalled: u64,
    n: u64,
    vc: [u64; CARDS],
    /// That was the end of the frame that was shown last.
    of_last: bool,
    /// The queues that wait for that one already, or need not.
    waited: [bool; CARDS],
    /// Words it writes: the card's fences for them must not fall.
    words: HashSet<u64>,
    /// Lists of the engine's queue since then ([`overlap::says`]).
    nth: u64,
    /// One began since the last present.
    began: bool,
    light: overlap::Light,
}

/// What happens when a queue has come to signal `n`.
struct Landing {
    n: u64,
    /// Hardware COPY queue fence that must also complete before `word` or `soon` is signalled (0: none).
    copy_n: u64,
    /// Wave 21A: Hardware ACE Compute BVH fence that must also complete before `word` or `soon` is signalled (0: none).
    bvh_n: u64,
    /// The pairs that are free again, and what was in them ([`Open::marks`]).
    ran: Vec<(usize, Vec<u64>)>,
    notes: Vec<(u64, u32)>,
    /// The engine's word for it, and what it says then (`None` for internal `ALONE` queue landings).
    word: Option<(Arc<Word>, u64)>,
    /// And the `LAST` queue for the end of a frame: what of it was in this batch, or is told of before.
    last: u64,
    /// Whether who begins a frame can go on without `last` ([`Word::wait_soon`]).
    soon: bool,
}

/// One of the card's queues.
struct Card {
    queue: ID3D12CommandQueue,
    kind: usize,
    done: ID3D12Fence,
    going: Mutex<Going>,
    landing: Mutex<VecDeque<Landing>>,
}

/// Since the start.
#[derive(Default)]
pub(crate) struct Counts {
    ran: [AtomicU64; CARDS],
    calls: [AtomicU64; CARDS],
    signals: AtomicU64,
    /// Lists that never ran: the engine's began anew or was none of ours, or they are of the wrong kind for the queue.
    stale: AtomicU64,
    nowhere: AtomicU64,
    wrong: AtomicU64,
    /// Time in the queues' `ExecuteCommandLists`.
    microseconds: AtomicU64,
    /// The longest time from a list's beginning until the card was through with it, in microseconds, since the last line. (What lists use is given
    /// back some frames after its last use: they have to be through by then.)
    longest: AtomicU64,
    /// Words that were as good as said while the end of a frame still ran ([`Word::wait_soon`]).
    soon: AtomicU64,
    /// Lists that were begun anew when somebody wanted one, not ahead of that, and the microseconds that took.
    unready: AtomicU64,
    waited: AtomicU64,
}

/// Shared non-blocking forensic tap registered weakly per live [`Submission`] so `watchdog_diag` can inspect
/// queue fences and in-flight command lists via `try_lock` even 10+ s before WDDM sets `GetDeviceRemovedReason()`.
struct WatchdogTap {
    device: ID3D12Device1,
    pairs: Arc<Mutex<Vec<Pair>>>,
    cards: Arc<[Card; CARDS]>,
    end: Arc<Mutex<End>>,
    copy: Option<Arc<CopyOffload>>,
    async_bvh: Option<Arc<AsyncBvhOffload>>,
    epoch: Arc<GpuEpoch>,
}

static ACTIVE_WATCHDOG_TAPS: Mutex<Vec<Weak<WatchdogTap>>> = Mutex::new(Vec::new());

/// See the module.
pub(crate) struct Submission {
    device: ID3D12Device1,
    /// Who puts memory behind addresses our lists use: the queues wait for it.
    mapper: Arc<Mapper>,
    pairs: Arc<Mutex<Vec<Pair>>>,
    /// Pairs nobody uses, by kind: as the card left them, and begun anew.
    free: [Mutex<Vec<usize>>; 2],
    ready: [Mutex<Vec<usize>>; 2],
    /// Whether there are more of the first kind since [`Self::make_ready`] looked.
    more: (Mutex<bool>, Condvar),
    cards: Arc<[Card; CARDS]>,
    /// (Taken behind [`Card::going`].)
    end: Arc<Mutex<End>>,
    overlaps: overlap::Counts,
    /// Dedicated D3D12 `COPY` queue + bounded VRAM staging shelf for offloading `rows_in_place` PCIe readbacks off the graphics queue.
    copy: Option<Arc<CopyOffload>>,
    /// Wave 19A-Async: dedicated hardware `D3D12_COMMAND_LIST_TYPE_COMPUTE` (RDNA 2 ACE) offload for file-streamed RT BLAS builds.
    async_bvh: Option<Arc<AsyncBvhOffload>>,
    /// Lock-free monotonic GPU command-list submission & hardware-fence completion watermark across all queues.
    epoch: Arc<GpuEpoch>,
    signals: Signals,
    pub(crate) counts: Counts,
    _watchdog_tap: Arc<WatchdogTap>,
}

/// Non-blocking (`try_lock`-only) GPU forensic dump invoked from `watchdog_diag::dump_all_threads_to_log()`
/// before `darner_core::logging::written()`. Reports `GetDeviceRemovedReason()` (plus `crash::try_told` if already
/// removed), every active queue's `(submitted_fence, completed_fence)`, and every currently in-flight (`begun` / `sent`)
/// command list's `kind`, `elapsed_ms`, `traces`, queue/fence context, and recorded shader hashes / pass markers
/// from `crash::LISTS` — even when WDDM is 10+ s into a 38 s `LiveKernelReport` dump and fences are not yet `u64::MAX`.
pub(crate) fn try_watchdog_forensics() -> Vec<String> {
    let Some(taps_guard) = try_guard(&ACTIVE_WATCHDOG_TAPS) else {
        return vec!["watchdog gpu: ACTIVE_WATCHDOG_TAPS mutex is locked".into()];
    };
    let live: Vec<Arc<WatchdogTap>> = taps_guard.iter().filter_map(Weak::upgrade).collect();
    drop(taps_guard);
    if live.is_empty() {
        return vec!["watchdog gpu: no active Submission registered".into()];
    }
    let mut out = Vec::new();
    let total = live.len();
    for (idx, tap) in live.iter().enumerate() {
        if total > 1 {
            out.push(format!("watchdog gpu: --- Submission #{}/{} ---", idx + 1, total));
        }
        out.extend(tap.try_forensic_lines());
    }
    out
}

impl WatchdogTap {
    fn queue_label(which: usize) -> &'static str {
        match which {
            0 => "gfx[0]",
            1 => "compute0[1]",
            2 => "compute1[2]",
            3 => "compute2[3]",
            4 => "compute3[4]",
            ALONE => "alone[5]",
            LAST => "last[6]",
            _ => "queue[?]",
        }
    }

    fn try_forensic_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        let dev: ID3D12Device = match self.device.cast() {
            Ok(d) => d,
            Err(e) => {
                lines.push(format!("watchdog gpu: device cast failed ({e})"));
                return lines;
            }
        };
        // SAFETY: plain non-blocking COM status read on live `ID3D12Device`.
        let removed = unsafe { dev.GetDeviceRemovedReason() };
        let ep_cur = self.epoch.current();
        let ep_done = self.epoch.completed();
        match removed {
            Err(why) => {
                lines.push(format!(
                    "watchdog gpu: GetDeviceRemovedReason() = REMOVED ({why}); epoch=(submitted={ep_cur}, completed={ep_done}){}",
                    super::crash::try_told(&dev)
                ));
            }
            Ok(()) => {
                lines.push(format!(
                    "watchdog gpu: GetDeviceRemovedReason() = S_OK (device not yet marked removed; WDDM TDR / LiveKernelReport may still be capturing); epoch=(submitted={ep_cur}, completed={ep_done}), DRED=(faults={}, crumbs={})",
                    super::crash::watched(),
                    super::crash::on(),
                ));
            }
        }

        let end_info = match try_guard(&self.end) {
            Some(end) => Some((end.signalled, end.n)),
            None => None,
        };

        // Map `pair_idx -> queue / fence context` from non-blocking `going` + `landing` snapshots.
        let mut pair_where: HashMap<usize, String> = HashMap::new();
        let mut queue_summaries: Vec<String> = Vec::with_capacity(CARDS + 2);

        for which in 0..CARDS {
            let card = &self.cards[which];
            let label = Self::queue_label(which);
            // SAFETY: plain non-blocking fence value read.
            let completed = unsafe { card.done.GetCompletedValue() };

            let going_part = match try_guard(&card.going) {
                Some(g) => {
                    let submitted = if which == LAST {
                        end_info.map_or(g.signalled, |(sig, _)| sig.max(g.signalled))
                    } else {
                        g.signalled
                    };
                    for (pair_idx, marks) in &g.ran {
                        pair_where.insert(
                            *pair_idx,
                            format!(
                                "queue={label}(unsignalled-batch after fence={submitted}, completed={completed}, end={}, marks={})",
                                g.end,
                                marks.len()
                            ),
                        );
                    }
                    if which == LAST && end_info.is_none() {
                        format!("{label}=(submitted={submitted} [end=<locked>], completed={completed}, batched={})", g.group.len())
                    } else {
                        format!("{label}=(submitted={submitted}, completed={completed}, batched={}", g.group.len())
                            + &if g.end { ", end=true)".to_owned() } else { ")".to_owned() }
                    }
                }
                None => format!("{label}=(submitted=<going locked>, completed={completed})"),
            };

            let landing_part = match try_guard(&card.landing) {
                Some(landing) => {
                    for l in landing.iter() {
                        for (pair_idx, marks) in &l.ran {
                            let mut extra = String::new();
                            if l.last != 0 {
                                extra.push_str(&format!(", last_fence={}", l.last));
                            }
                            if l.bvh_n != 0 {
                                extra.push_str(&format!(", bvh_fence={}", l.bvh_n));
                            }
                            if l.copy_n != 0 {
                                extra.push_str(&format!(", copy_fence={}", l.copy_n));
                            }
                            pair_where.insert(
                                *pair_idx,
                                format!("queue={label}(fence={}/{completed}{extra}, marks={})", l.n, marks.len()),
                            );
                        }
                    }
                    if landing.is_empty() {
                        String::new()
                    } else {
                        let first = landing.front().map(|l| l.n).unwrap_or(0);
                        let last_n = landing.back().map(|l| l.n).unwrap_or(0);
                        format!(" [landings={} fences={first}..={last_n}]", landing.len())
                    }
                }
                None => " [landing=<locked>]".into(),
            };
            queue_summaries.push(format!("{going_part}{landing_part}"));
        }

        if let Some(copy) = &self.copy {
            let completed = copy.completed();
            let bridge = copy.bridge_next.load(Relaxed);
            let pending = copy.pending_count.load(Acquire);
            let desc = match try_guard(&copy.pool) {
                Some(pool) => format!(
                    "copy_offload=(submitted={}, completed={completed}, in_flight={}, staged_lists={pending}, bridge={bridge})",
                    pool.next_copy_fence,
                    pool.in_flight.len(),
                ),
                None => format!("copy_offload=(submitted=<pool locked>, completed={completed}, staged_lists={pending}, bridge={bridge})"),
            };
            queue_summaries.push(desc);
        }

        let mut ace_flights: Vec<String> = Vec::new();
        if let Some(bvh) = &self.async_bvh {
            let completed = bvh.completed();
            let pending_fence = bvh.pending_fence.load(Acquire);
            let bridge = bvh.bridge_next.load(Relaxed);
            let staged = bvh.staged_count.load(Acquire);
            let desc = match try_guard(&bvh.pool) {
                Some(pool) => {
                    for f in &pool.in_flight {
                        ace_flights.push(format!(
                            "  ace_bvh slot#{} fence={}/{completed} epoch={} elapsed_ms={:.1} marks={}",
                            f.slot.idx,
                            f.fence,
                            f.epoch,
                            f.since.elapsed().as_secs_f64() * 1000.0,
                            f.marks.len(),
                        ));
                    }
                    format!(
                        "async_bvh_ace=(submitted={}, pending={pending_fence}, completed={completed}, in_flight={}, staged={staged}, bridge={bridge})",
                        pool.next_fence,
                        pool.in_flight.len(),
                    )
                }
                None => format!(
                    "async_bvh_ace=(submitted=<pool locked>, pending={pending_fence}, completed={completed}, staged={staged}, bridge={bridge})"
                ),
            };
            queue_summaries.push(desc);
        }

        lines.push(format!("watchdog gpu queues: {}", queue_summaries.join(" | ")));
        lines.extend(ace_flights);

        match try_guard(&self.pairs) {
            None => lines.push("watchdog gpu lists: <pairs mutex is locked>".into()),
            Some(pairs) => {
                let mut active: Vec<(usize, &Pair)> = pairs.iter().enumerate().filter(|(_, p)| p.begun).collect();
                let sent_count = active.iter().filter(|(_, p)| p.sent).count();
                let open_count = active.len() - sent_count;
                lines.push(format!(
                    "watchdog gpu in-flight lists: {} begun ({sent_count} sent to GPU, {open_count} open/unsent; pool={} total pairs)",
                    active.len(),
                    pairs.len(),
                ));
                // Sort `sent` lists first, then oldest `elapsed` first (`p.since` smallest Instant first).
                active.sort_by(|(ia, a), (ib, b)| b.sent.cmp(&a.sent).then_with(|| a.since.cmp(&b.since)).then_with(|| ia.cmp(ib)));
                const MAX_LISTS_LOGGED: usize = 64;
                for &(idx, p) in active.iter().take(MAX_LISTS_LOGGED) {
                    let kind = if p.kind == 0 { "Direct" } else { "Compute" };
                    let state = if p.sent { "sent" } else { "open/unsent" };
                    let elapsed_ms = p.since.elapsed().as_secs_f64() * 1000.0;
                    let where_ctx = pair_where
                        .get(&idx)
                        .map(String::as_str)
                        .unwrap_or(if p.sent { "queue=<reclaiming/unmapped>" } else { "queue=<not yet submitted>" });
                    let list_raw = p.list.as_raw() as usize;
                    let crumbs = super::crash::try_recent_crumbs(list_raw, 12).unwrap_or_else(|| {
                        if super::crash::on() {
                            "<no recorded markers>".into()
                        } else {
                            "<DRED crumbs off on this boot; armed watch-the-card.txt for next start>".into()
                        }
                    });
                    lines.push(format!(
                        "  list pair#{idx} name={} kind={kind} state={state} traces={} epoch={} elapsed_ms={elapsed_ms:.1} {where_ctx} raw={list_raw:#x} {crumbs}",
                        p.list_name,
                        p.traces,
                        p.epoch,
                    ));
                }
                if active.len() > MAX_LISTS_LOGGED {
                    lines.push(format!("  ... ({} additional begun lists omitted)", active.len() - MAX_LISTS_LOGGED));
                }
            }
        }

        lines
    }
}

/// Process-active [`AsyncBvhOffload`] handles (weak so dropped test `Submission`s never leak).
/// Matched strictly by `(device_raw, owner_lists_ptr)` so mock `Lists` (e.g. `AtOnce` in parallel unit tests)
/// NEVER hijack a live `Submission`'s hardware ACE compute queue!
static ACTIVE_ASYNC_BVH: Mutex<Vec<Weak<AsyncBvhOffload>>> = Mutex::new(Vec::new());

/// Returns the active [`AsyncBvhOffload`] bound to BOTH `device_raw` AND the exact `Submission` `Lists` instance
/// at `lists_ptr` (callers invoke `let _ = r.lists.copy_offload();` first so `Submission` binds its concrete address).
pub(super) fn active_async_bvh(device_raw: usize, lists_ptr: usize) -> Option<Arc<AsyncBvhOffload>> {
    if lists_ptr == 0 {
        return None;
    }
    let mut all = lock(&ACTIVE_ASYNC_BVH);
    all.retain(|w| w.strong_count() > 0);
    for w in all.iter().rev() {
        if let Some(bvh) = w.upgrade()
            && bvh.device_raw() == device_raw
            && bvh.owner_lists_ptr() == lists_ptr
        {
            return Some(bvh);
        }
    }
    None
}

/// Parses `DARNER_COVERED_WAIT` (default ON; `0`/`false`/`off`/`no` disables Mothercore v0.4.3 covered-wait coalescing).
pub(crate) fn parse_covered_wait_flag(val: Option<&str>) -> bool {
    !matches!(val.map(str::trim).map(str::to_ascii_lowercase).as_deref(), Some("0" | "false" | "off" | "no"))
}

/// `DARNER_COVERED_WAIT=0`: disables skipping already-satisfied `Order::Wait` flushes + KMD `queue.Wait` barriers.
#[inline]
pub(crate) fn covered_wait_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_covered_wait_flag(std::env::var("DARNER_COVERED_WAIT").ok().as_deref()))
}

/// Parses `DARNER_VECTOR_CLOCK` (default ON; `0`/`false`/`off`/`no` disables 5-queue vector-clock transitive wait elision).
pub(crate) fn parse_vector_clock_flag(val: Option<&str>) -> bool {
    !matches!(val.map(str::trim).map(str::to_ascii_lowercase).as_deref(), Some("0" | "false" | "off" | "no"))
}

/// `DARNER_VECTOR_CLOCK=0`: disables transitive vector-clock elision of redundant cross-queue `queue.Wait` barriers (`-25–28%` KMD waits).
#[inline]
pub(crate) fn vector_clock_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_vector_clock_flag(std::env::var("DARNER_VECTOR_CLOCK").ok().as_deref()))
}

/// Parses `DARNER_ASYNC_BVH` (default ON; `0`/`false`/`off`/`no` disables hardware ACE compute-queue BLAS offload).
pub(crate) fn parse_async_bvh_flag(val: Option<&str>) -> bool {
    !matches!(val.map(str::trim).map(str::to_ascii_lowercase).as_deref(), Some("0" | "false" | "off" | "no"))
}

/// `DARNER_ASYNC_BVH=0`: disables offloading RT BLAS build/update/TLAS onto the hardware `COMPUTE` queue (RDNA 2 ACE).
#[inline]
pub(super) fn async_bvh_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_async_bvh_flag(std::env::var("DARNER_ASYNC_BVH").ok().as_deref()))
}

/// Parses `DARNER_ASYNC_TLAS` (default ON; `0`/`false`/`off`/`no` keeps `RT TLAS build` inline on Graphics while
/// BLAS builds and BLAS updates continue running on hardware ACE Async Compute).
pub(crate) fn parse_async_tlas_flag(val: Option<&str>) -> bool {
    !matches!(val.map(str::trim).map(str::to_ascii_lowercase).as_deref(), Some("0" | "false" | "off" | "no"))
}

/// `DARNER_ASYNC_TLAS=0`: granular opt-out keeping `RT TLAS build` on Graphics while BLAS builds/updates run on ACE.
#[inline]
pub(super) fn async_tlas_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_async_tlas_flag(std::env::var("DARNER_ASYNC_TLAS").ok().as_deref()))
}

impl Submission {
    /// `graphics`: the card's queue that runs the engine's graphics queue. Those for its compute queues and frame-end overlap are made here.
    pub(crate) fn new(device: &ID3D12Device, graphics: ID3D12CommandQueue, mapper: Arc<Mapper>) -> Result<Submission, String> {
        let card = |queue: ID3D12CommandQueue, kind| -> Result<Card, String> {
            // SAFETY: a plain creation.
            let done = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.map_err(err("a fence for our lists"))?;
            Ok(Card { queue, kind, done, going: Mutex::default(), landing: Mutex::default() })
        };
        let compute = || {
            let desc = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_COMPUTE, ..Default::default() };
            // SAFETY: a plain creation.
            card(unsafe { device.CreateCommandQueue(&desc) }.map_err(err("a queue for dispatches"))?, 1)
        };
        // High-priority second Direct queue shared with the window (`screen.rs`) when Frame Generation is off.
        let desc = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, Priority: D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0, ..Default::default() };
        // SAFETY: a plain creation.
        let last = card(unsafe { device.CreateCommandQueue(&desc) }.map_err(err("a queue for the end of a frame"))?, 0)?;
        let _ = unsafe { last.queue.SetName(&HSTRING::from("darner overlap-end direct queue")) };
        overlap::has_queue(device, &last.queue);
        let signals = Signals::new(device, last.done.clone())?;
        let epoch = Arc::new(GpuEpoch::new());
        let copy = if copy_queue_readback_enabled() {
            match CopyOffload::new(device, copy_queue_ring_bytes()) {
                Ok(offload) => Some(Arc::new(offload.with_epoch(epoch.clone()))),
                Err(why) => {
                    tracing::warn!(why, "PC renderer: dedicated copy queue offload unavailable; falling back to direct readbacks");
                    None
                }
            }
        } else {
            None
        };
        let async_bvh = if async_bvh_enabled() {
            match AsyncBvhOffload::new(device, mapper.clone()) {
                Ok(offload) => {
                    let arc = Arc::new(offload.with_epoch(epoch.clone()));
                    let mut all = lock(&ACTIVE_ASYNC_BVH);
                    all.retain(|w| w.strong_count() > 0);
                    all.push(Arc::downgrade(&arc));
                    Some(arc)
                }
                Err(why) => {
                    tracing::warn!(why, "PC renderer: async compute BVH offload unavailable; falling back to graphics queue");
                    None
                }
            }
        } else {
            None
        };
        let device1: ID3D12Device1 = device.cast().map_err(err("a device that waits for several fences"))?;
        let cards = Arc::new([card(graphics, 0)?, compute()?, compute()?, compute()?, compute()?, compute()?, last]);
        let pairs = Arc::new(Mutex::default());
        let end = Arc::new(Mutex::default());
        let watchdog_tap = Arc::new(WatchdogTap {
            device: device1.clone(),
            pairs: pairs.clone(),
            cards: cards.clone(),
            end: end.clone(),
            copy: copy.clone(),
            async_bvh: async_bvh.clone(),
            epoch: epoch.clone(),
        });
        {
            let mut taps = lock(&ACTIVE_WATCHDOG_TAPS);
            taps.retain(|w| w.strong_count() > 0);
            taps.push(Arc::downgrade(&watchdog_tap));
        }
        Ok(Submission {
            cards,
            end,
            overlaps: overlap::Counts::default(),
            device: device1,
            mapper,
            pairs,
            free: Default::default(),
            ready: Default::default(),
            more: Default::default(),
            copy,
            async_bvh,
            epoch,
            signals,
            counts: Counts::default(),
            _watchdog_tap: watchdog_tap,
        })
    }

    /// Returns the dedicated hardware `COMPUTE` queue BVH offload handle, if active.
    #[cfg(test)]
    pub(super) fn async_bvh(&self) -> Option<&Arc<AsyncBvhOffload>> {
        self.async_bvh.as_ref()
    }

    /// The card's queue for one of the engine's.
    pub(crate) fn queue(&self, which: usize) -> &ID3D12CommandQueue {
        &self.cards[which].queue
    }

    /// The engine's queue `which` is given a list with this in it. (It may stay here until [`Self::sent`].)
    pub(crate) fn go(&self, which: usize, orders: Vec<Order>) {
        let card = &self.cards[which];
        let mut g = lock(&card.going);
        for order in orders {
            match order {
                Order::Run(mut open) => {
                    let kind = {
                        let pair = &mut lock(&self.pairs)[open.number];
                        pair.sent = true;
                        pair.list_name = open.name;
                        pair.traces = open.traces;
                        pair.kind
                    };
                    match open.list.cast::<ID3D12CommandList>() {
                        Ok(list) if kind == card.kind => {
                            let staged_bvh = if which == 0 {
                                self.async_bvh.as_ref().and_then(|b| b.take_staged((open.number, open.name)))
                            } else {
                                None
                            };
                            // Wave 21A: untouched anchor-only Direct lists exist strictly as ordering tokens for
                            // Bridge-Staged ACE BVH/Update/TLAS work — NEVER execute an empty Direct list on GPU!
                            // Recycle immediately and coalesce adjacent ACE entries into one ExecuteCommandLists batch.
                            let staged_entry = match staged_bvh {
                                Some(staged) if staged.anchor_only => {
                                    g.staged_bvh.push(staged.entry);
                                    self.give_back(open.number);
                                    continue;
                                }
                                Some(staged) => Some(staged.entry),
                                None => None,
                            };
                            // Wave 21A: kick any already-staged ACE BVH work immediately before queuing the next
                            // real Direct list so (a) non-tracing G-Buffer/Shadow lists overlap with ACE immediately
                            // and (b) tracing lists (`open.traces`) see the updated `bvh.pending_fence` right below!
                            if which == 0 && !g.staged_bvh.is_empty() {
                                self.flush(which, &mut g);
                            }
                            if which == 0 && g.end && staged_entry.is_none() && self.goes_ahead(&open) {
                                self.runs_ahead(&mut g, open, list);
                                continue;
                            }
                            self.keeps_apart(which, &mut g, &mut open);
                            // Wave 19A/21A/24B: before ANY Direct (`0`/`LAST`) or Engine Async Compute (`1..4`) list that
                            // builds/compacts/traces rays (`open.traces`), ensure in-flight ACE BVH/Update/TLAS builds have
                            // landed via GPU fence wait (fixes `#647` #4 where Queue `1..4` tracing lists could race
                            // `unpack()` ACE BLAS builds!). Non-tracing lists skip this wait and overlap 100% with ACE.
                            if open.traces
                                && let Some(bvh) = &self.async_bvh
                                && let Some(wait_val) = bvh.pending_to_wait()
                            {
                                self.flush(which, &mut g);
                                let target_q = &self.cards[if which == 0 && g.end { LAST } else { which }].queue;
                                // SAFETY: `bvh.done` lives as long as `self`; `wait_val` was already signalled on the ACE queue.
                                let _ = unsafe { target_q.Wait(&bvh.done, wait_val) };
                                bvh.record_wait();
                            }
                            super::listing::ran(open.name, which);
                            super::neural::ran(open.name);
                            super::generate::ran(open.name);
                            labels::went("run", which, open.name, 0);
                            if which == 0
                                && let Some(copy) = &self.copy
                                && let Some(pending) = copy.take_pending((open.number, open.name))
                            {
                                g.staged_copies.push(pending);
                            }
                            g.group.push(Some(list));
                            g.ran.push((open.number, open.marks));
                            if let Some(entry) = staged_entry {
                                g.staged_bvh.push(entry);
                            }
                            self.counts.ran[if which == 0 && g.end { LAST } else { which }].fetch_add(1, Relaxed);
                        }
                        _ => self.lost(open, &self.counts.wrong),
                    }
                }
                Order::Alone(open) if which != 0 => self.lost(open, &self.counts.wrong),
                Order::Alone(open) => self.alone(&mut g, open),
                Order::Wait { address, value } => {
                    // Wave 19A-Async (Mothercore v0.4.3 covered-wait): if a followed fence has ALREADY completed >= `value`,
                    // skip BOTH the mid-batch `ExecuteCommandLists` split AND the redundant KMD `queue.Wait` sync bubble!
                    if covered_wait_enabled() && self.signals.is_covered(address, value) {
                        continue;
                    }
                    // Wave 24B (5-queue vector-clock transitive wait elision): if hardware queue ordering ALREADY
                    // guarantees this queue (and `LAST` when `g.end`) executes strictly after a signal `>= value`,
                    // skip BOTH the mid-batch `ExecuteCommandLists` split AND the redundant KMD `queue.Wait`!
                    let also_last = (which == 0 && g.end).then_some(LAST);
                    if vector_clock_enabled() && self.signals.is_vc_covered(which, also_last, address, value) {
                        continue;
                    }
                    self.flush(which, &mut g);
                    labels::went("waits", which, address, value);
                    self.signals.wait(which, &card.queue, address, value);
                    if which == 0 && g.end {
                        self.signals.wait(LAST, &self.cards[LAST].queue, address, value);
                    }
                }
                Order::Write { address, value } => {
                    self.flush(which, &mut g);
                    // Wave 21A: before signalling a cross-queue/CPU fence word from Graphics Queue 0, ensure any
                    // in-flight ACE Compute BVH/TLAS work has landed so async compute queues (`1..4`) and CPU
                    // `size_to` readers waiting on `address` never observe an unfinished RTAS or size!
                    if which == 0
                        && let Some(bvh) = &self.async_bvh
                        && let Some(wait_val) = bvh.pending_to_wait()
                    {
                        let target_q = &self.cards[if g.end { LAST } else { 0 }].queue;
                        // SAFETY: `bvh.done` lives as long as `self`; `wait_val` was signalled on the ACE queue.
                        let _ = unsafe { target_q.Wait(&bvh.done, wait_val) };
                        bvh.record_wait();
                    }
                    labels::went("writes", which, address, value);
                    let copy_wait = (which == 0 && g.copy_fence != 0)
                        .then(|| self.copy.as_ref().filter(|c| c.completed() < g.copy_fence).map(|c| (c.done.clone(), g.copy_fence)))
                        .flatten();
                    let mut end = lock(&self.end);
                    if which == 0 && g.end {
                        end.words.insert(address);
                        self.signals.write(LAST, &self.cards[LAST].queue, address, value, 0, copy_wait);
                    } else if end.words.contains(&address) && self.is_ahead(&mut end, which) {
                        // (The card's fence for the word must not fall: the end's queue says this too, behind both.)
                        g.signalled += 1;
                        let last = &self.cards[LAST].queue;
                        // SAFETY: a fence that lives as long as `self`.
                        unsafe {
                            let _ = card.queue.Signal(&card.done, g.signalled);
                            let _ = last.Wait(&card.done, g.signalled);
                        }
                        self.signals.record_edge(which, LAST);
                        self.signals.write(LAST, last, address, value, 0, copy_wait);
                    } else {
                        self.signals.write(which, &card.queue, address, value, self.ahead(&end), copy_wait);
                    }
                }
                Order::Note { address, value } => g.notes.push((address, value)),
            }
        }
    }

    /// The end of a frame begins: Direct upscalers (AMD FSR) run directly on `LAST` (high-priority Direct queue) behind
    /// all queue 0 work so far; compute-only lists (NVIDIA RR / compute tests) run on `ALONE` with `LAST` waiting behind it.
    /// If overlap is not ready, queue 0 runs or waits for it in-order.
    fn alone(&self, g: &mut Going, open: Open) {
        if g.end {
            // (Two pictures in one frame.)
            self.rejoin(g);
        }
        let kind = lock(&self.pairs)[open.number].kind;
        let Ok(list) = open.list.cast::<ID3D12CommandList>() else {
            return self.lost(open, &self.counts.wrong);
        };
        {
            let pair = &mut lock(&self.pairs)[open.number];
            pair.sent = true;
            pair.list_name = open.name;
            pair.traces = open.traces;
        }
        self.flush(0, g);
        // Wave 21A: ensure all ACE Compute BVH/TLAS flights finish before frame-end upscalers (FSR / RR).
        if let Some(bvh) = &self.async_bvh
            && let Some(wait_val) = bvh.pending_to_wait()
        {
            // SAFETY: `bvh.done` lives as long as `self`; `wait_val` was signalled on the ACE queue.
            let _ = unsafe { self.cards[0].queue.Wait(&bvh.done, wait_val) };
            bvh.record_wait();
        }
        let mut end = lock(&self.end);
        let ours = &self.cards[0];
        // From here on nobody can meet the end before this one. (They come here long after it, as a rule.)
        for (which, card) in self.cards.iter().enumerate().filter(|(which, _)| *which != LAST) {
            if self.is_ahead(&mut end, which) {
                end.waited[which] = true;
                // SAFETY: a fence that lives as long as `self`; its signal is on its queue already.
                let _ = unsafe { card.queue.Wait(&self.cards[LAST].done, end.n) };
                self.signals.join_vc(which, &end.vc);
            }
        }
        end.began = true;
        let overlap_on = overlap::ready() && open.touch.is_some();
        if overlap_on {
            end.light.before(&self.device, &ours.queue);
        }
        g.end = overlap_on;
        if g.end {
            end.of.begin();
            end.words.clear();
            if let Some(touch) = &open.touch {
                end.of.copied(&touch.copied);
            }
            overlap::notes(self.overlaps.ends.load(Relaxed) + 1, open.name, true, open.touch.as_deref());
            end.of.add(open.touch.as_deref());
        }
        if kind == 0 {
            // Direct upscaler list (e.g. AMD FSR 4.1.2 / 3.1.6): execute straight on `LAST` (or queue 0 when overlap is off).
            drop(end);
            if g.end {
                g.signalled += 1;
                // SAFETY: fences that live as long as `self`.
                unsafe {
                    let _ = ours.queue.Signal(&ours.done, g.signalled);
                    let _ = self.cards[LAST].queue.Wait(&ours.done, g.signalled);
                }
                self.signals.record_edge(0, LAST);
            }
            labels::went("alone", if g.end { LAST } else { 0 }, open.name, g.signalled);
            g.group.push(Some(list));
            g.ran.push((open.number, open.marks));
            self.counts.ran[if g.end { LAST } else { 0 }].fetch_add(1, Relaxed);
            self.flush(0, g);
            return;
        }
        // Compute-only upscaler list (e.g. NVIDIA Ray Reconstruction / compute tests): run on `ALONE` compute queue.
        let card = &self.cards[ALONE];
        g.signalled += 1;
        let mut a = lock(&card.going);
        a.signalled += 1;
        let n = a.signalled;
        // SAFETY: fences that live as long as `self`.
        unsafe {
            let _ = ours.queue.Signal(&ours.done, g.signalled);
            let _ = card.queue.Wait(&ours.done, g.signalled);
        }
        self.signals.record_edge(0, ALONE);
        drop(end);
        labels::went("alone", ALONE, open.name, n);
        a.group.push(Some(list));
        self.flush(ALONE, &mut a);
        self.counts.ran[ALONE].fetch_add(1, Relaxed);
        lock(&card.landing).push_back(Landing { n, copy_n: 0, bvh_n: 0, ran: vec![(open.number, open.marks)], notes: Vec::new(), word: None, last: 0, soon: false });
        // SAFETY: as above.
        unsafe {
            let _ = card.queue.Signal(&card.done, n);
            let _ = self.cards[if g.end { LAST } else { 0 }].queue.Wait(&card.done, n);
        }
        self.signals.record_edge(ALONE, if g.end { LAST } else { 0 });
    }

    /// The list only copies what the end of the frame has nothing to do with.
    fn goes_ahead(&self, open: &Open) -> bool {
        !open.traces && open.touch.as_deref().is_some_and(|t| lock(&self.end).of.leaves_alone(t))
    }

    /// So it runs on the engine's queue, behind what was in front of the end: the next frame may write that early on.
    /// The end's queue waits behind it so the end's words stay ordered behind both.
    fn runs_ahead(&self, g: &mut Going, open: Open, list: ID3D12CommandList) {
        self.flush(0, g);
        let card = &self.cards[0];
        let _ = self.mapper.before(&card.queue);
        let staged = self.copy.as_ref().and_then(|c| c.take_pending((open.number, open.name)));
        g.signalled += 1;
        let n = g.signalled;
        super::listing::ran(open.name, 0);
        labels::went("ahead", 0, open.name, n);
        // SAFETY: a closed list of the queue's kind, which nobody records into before the card is through with it; fences that live as long as `self`.
        unsafe {
            card.queue.ExecuteCommandLists(&[Some(list)]);
            if let (Some(copy), Some(pending)) = (&self.copy, staged) {
                let bridge = copy.next_bridge();
                if card.queue.Signal(&copy.bridge, bridge).is_ok() {
                    match copy.submit_batch(bridge, vec![pending]) {
                        Ok(copy_val) => g.copy_fence = g.copy_fence.max(copy_val),
                        Err(why) => tracing::warn!(why, "PC renderer: copy queue offload submit failed (ahead)"),
                    }
                } else {
                    copy.abandon_staged(vec![pending]);
                }
            }
            let _ = card.queue.Signal(&card.done, n);
            let _ = self.cards[LAST].queue.Wait(&card.done, n);
        }
        self.signals.record_edge(0, LAST);
        self.counts.ran[0].fetch_add(1, Relaxed);
        self.counts.calls[0].fetch_add(1, Relaxed);
        lock(&card.landing).push_back(Landing { n, copy_n: 0, bvh_n: 0, ran: vec![(open.number, open.marks)], notes: Vec::new(), word: None, last: 0, soon: false });
    }

    /// The list writes the light's measure: at the end of a frame into our own memory, if it can be ([`overlap::Light`]).
    fn measures(&self, which: usize, g: &mut Going, end: &mut End, touch: &mut overlap::Touch, later: &overlap::Later) {
        if which == 0 && g.end && end.light.leaves(&self.device, later) {
            touch.bytes_written.retain(|w| w[0] != later.va);
            return;
        }
        if which == 0 {
            self.settles(g, end);
        }
        end.light.wrote(later);
    }

    /// What an end left in our own memory goes to its place now, on the queue the engine's lists go to.
    fn settles(&self, g: &mut Going, end: &mut End) {
        if end.light.is_pending() {
            self.flush_with_end(0, g, Some(end));
            if !g.end && self.is_ahead(end, 0) {
                self.waits_for_end(end, 0, g, &[]);
            }
            end.light.settles(&self.device, &self.cards[if g.end { LAST } else { 0 }].queue);
        }
    }

    /// The next signal of the queue for the end of a frame, on its way.
    fn signals_last(&self, end: &mut End) -> u64 {
        end.signalled += 1;
        let last = &self.cards[LAST];
        // SAFETY: the queue's own fence. (If it fails the device is gone, and the next call says it.)
        let _ = unsafe { last.queue.Signal(&last.done, end.signalled) };
        end.signalled
    }

    /// The signal behind the last end, if the card is not there yet.
    fn ahead(&self, end: &End) -> u64 {
        // SAFETY: a plain query.
        if end.n == 0 || unsafe { self.cards[LAST].done.GetCompletedValue() } >= end.n { 0 } else { end.n }
    }

    /// Whether the last end may still run while the queue `which` goes on.
    fn is_ahead(&self, end: &mut End, which: usize) -> bool {
        if end.n == 0 || end.waited[which] {
            return false;
        }
        if self.ahead(end) == 0 {
            end.waited = [true; CARDS];
            self.overlaps.free.fetch_add(u64::from(which == 0), Relaxed);
            return false;
        }
        true
    }

    fn waits_for_end(&self, end: &mut End, which: usize, g: &mut Going, whys: &[Why]) {
        self.flush_with_end(which, g, Some(end));
        end.waited[which] = true;
        labels::went("behind the end", which, end.n, 0);
        // SAFETY: a fence that lives as long as `self`; its signal is on its queue already.
        let _ = unsafe { self.cards[which].queue.Wait(&self.cards[LAST].done, end.n) };
        self.signals.join_vc(which, &end.vc);
        self.overlaps.waits(whys);
        overlap::learn(whys);
    }

    /// A list of the end says what it reads and writes. One behind the end waits for it if the two could meet.
    fn keeps_apart(&self, which: usize, g: &mut Going, open: &mut Open) {
        let end = &mut *lock(&self.end);
        let of_end = which == 0 && g.end;
        if let Some(touch) = open.touch.as_deref_mut().filter(|t| !t.instead.is_empty()) {
            let side = match which {
                0 if g.end => Side::End,
                0 if end.n != 0 => Side::After,
                _ => Side::Neither,
            };
            self.overlaps.shown_anew.fetch_add(end.of.sorts_out(&self.device, touch, side), Relaxed);
        }
        if let Some(touch) = open.touch.as_deref_mut()
            && let Some(later) = touch.later.take()
        {
            self.measures(which, g, end, touch, &later);
        }
        let ends = self.overlaps.ends.load(Relaxed);
        if of_end {
            // (An end is of the frame before the one it ends.)
            overlap::notes(ends + 1, open.name, true, open.touch.as_deref());
            end.of.add(open.touch.as_deref());
            end.of.traces |= open.traces;
            return;
        }
        if end.n == 0 {
            return;
        }
        end.of.wrote_since(open.touch.as_deref());
        if which == 0 && overlap::says() {
            overlap::notes(ends, end.nth + 1, false, open.touch.as_deref());
            end.nth += 1;
            self.overlaps.meets(&end.of.meets(open.touch.as_deref()), end.nth);
        }
        if !self.is_ahead(end, which) {
            return;
        }
        let mut whys = end.of.meets(open.touch.as_deref());
        if open.traces && end.of.traces {
            whys.push(Why::Structures);
        }
        if !whys.is_empty() {
            self.waits_for_end(end, which, g, &whys);
        }
    }

    /// Whether what the engine's queue was given last is the end of a frame beside the next. (All of it is on its way then.)
    pub(super) fn at_the_end(&self) -> bool {
        let mut g = lock(&self.cards[0].going);
        self.flush(0, &mut g);
        g.end
    }

    /// The window's list, which reads these textures, is on the queue for the end of the frame too. What comes next is the next frame.
    pub(super) fn is_over(&self, reads: &[u32]) {
        let mut g = lock(&self.cards[0].going);
        if !g.end {
            return;
        }
        self.flush(0, &mut g);
        let end = &mut *lock(&self.end);
        end.of.tells();
        reads.iter().for_each(|&t| end.of.read(t));
        end.n = self.signals_last(end);
        end.vc = self.signals.record_signal(LAST);
        end.of_last = true;
        end.waited = std::array::from_fn(|which| which == LAST);
        end.nth = 0;
        g.end = false;
        self.overlaps.ends.fetch_add(1, Relaxed);
        self.overlaps.unsaid.fetch_add(u64::from(end.of.is_unsaid()), Relaxed);
    }

    /// The engine's queue goes on behind the end that was begun, as if there had been one queue. Without one: this frame had no such end.
    pub(super) fn goes_on(&self) {
        let mut g = lock(&self.cards[0].going);
        if g.end {
            return self.rejoin(&mut g);
        }
        let end = &mut *lock(&self.end);
        if !std::mem::take(&mut end.began) {
            end.of_last = false;
            self.settles(&mut g, end);
        }
        if end.n != 0 && self.ahead(end) == 0 {
            end.n = 0;
            end.of.begin();
            end.words.clear();
        }
    }

    fn rejoin(&self, g: &mut Going) {
        self.flush(0, g);
        let end = &mut *lock(&self.end);
        end.n = self.signals_last(end);
        end.vc = self.signals.record_signal(LAST);
        end.of_last = false;
        // (The others may still meet it.)
        end.waited = std::array::from_fn(|which| which == LAST || which == 0);
        // SAFETY: a fence that lives as long as `self`; its signal is on its queue already.
        let _ = unsafe { self.cards[0].queue.Wait(&self.cards[LAST].done, end.n) };
        self.signals.join_vc(0, &end.vc);
        g.end = false;
    }

    /// That was all of a call of the engine's: it goes out.
    pub(crate) fn sent(&self, which: usize) {
        self.flush(which, &mut lock(&self.cards[which].going));
    }

    fn flush(&self, which: usize, g: &mut Going) {
        self.flush_with_end(which, g, None);
    }

    /// Flushes pending command lists, copy offloads, and Bridge-Staged ACE BVH/TLAS flights.
    /// Callers that already hold `self.end` (`settles`, `waits_for_end`) pass `Some(end)` so
    /// kicking `g.staged_bvh` never re-entrantly locks `self.end`!
    fn flush_with_end(&self, which: usize, g: &mut Going, held_end: Option<&End>) {
        if g.group.is_empty() && g.staged_bvh.is_empty() {
            return;
        }
        let target = if which == 0 && g.end { LAST } else { which };
        let queue = &self.cards[target].queue;
        if !g.group.is_empty() {
            let began = Instant::now();
            // (If that fails the device is gone, and the next call says it.)
            let _ = self.mapper.before(queue);
            // SAFETY: closed lists of the queue's kind, which nobody records into before the card is through with them.
            unsafe { queue.ExecuteCommandLists(&g.group) };
            labels::went("called", target, began.elapsed().as_micros() as u64, g.group.len() as u64);
            g.group.clear();
            if which == 0 && !g.staged_copies.is_empty() {
                let staged = std::mem::take(&mut g.staged_copies);
                if let Some(copy) = &self.copy {
                    let bridge = copy.next_bridge();
                    // SAFETY: `copy.bridge` lives as long as `copy`; signalled right behind the Direct ExecuteCommandLists (queue 0 or `LAST`).
                    if unsafe { queue.Signal(&copy.bridge, bridge) }.is_ok() {
                        match copy.submit_batch(bridge, staged) {
                            Ok(copy_val) => g.copy_fence = g.copy_fence.max(copy_val),
                            Err(why) => tracing::warn!(why, "PC renderer: copy queue offload submit failed"),
                        }
                    } else {
                        copy.abandon_staged(staged);
                    }
                }
            }
            self.counts.calls[target].fetch_add(1, Relaxed);
            self.counts.microseconds.fetch_add(began.elapsed().as_micros() as u64, Relaxed);
            slow::spent(On::Lists, began.elapsed());
        }
        // Wave 21A: kick Bridge-Staged ACE Compute BVH/Update/TLAS flights right behind the producer Direct list(s)
        // on `queue` (or behind prior work & waits on `queue` when `g.group` was empty from anchor-only lists).
        if which == 0 && !g.staged_bvh.is_empty() {
            let staged = std::mem::take(&mut g.staged_bvh);
            if let Some(bvh) = &self.async_bvh {
                // If previous frame's overlapping end on `LAST` traced rays (`end.of.traces`) and is still in flight,
                // make ACE wait on `LAST.done` before overwriting live BLAS/TLAS memory (without stalling Queue 0!).
                let end_wait = if !g.end {
                    let check = |end: &End| (end.n != 0 && end.of.traces && self.ahead(end) != 0).then(|| (self.cards[LAST].done.clone(), end.n));
                    match held_end {
                        Some(end) => check(end),
                        None => check(&lock(&self.end)),
                    }
                } else {
                    None
                };
                let bridge = bvh.next_bridge();
                // SAFETY: `bvh.bridge` lives as long as `bvh`; signalled right behind Graphics producer work on `queue`.
                if unsafe { queue.Signal(&bvh.bridge, bridge) }.is_ok() {
                    match bvh.submit_staged(bridge, end_wait.as_ref(), staged) {
                        Ok(bvh_val) => g.bvh_fence = g.bvh_fence.max(bvh_val),
                        Err(why) => tracing::warn!(why, "PC renderer: async compute BVH offload submit failed"),
                    }
                } else {
                    bvh.abandon_staged(staged);
                }
            }
        }
    }

    /// The engine wants `word` to say `value` when its queue has come so far: the end of a batch.
    pub(crate) fn signal(&self, which: usize, word: &Arc<Word>, value: u64) {
        let card = &self.cards[which];
        let mut g = lock(&card.going);
        self.flush(which, &mut g);
        let of_end = which == 0 && g.end;
        let (last, soon) = {
            let end = &mut *lock(&self.end);
            if of_end {
                (self.signals_last(end), false)
            } else {
                (self.ahead(end), overlap::runs_on() && end.of_last && end.of.is_apart())
            }
        };
        g.signalled += u64::from(!of_end);
        let n = g.signalled;
        let copy_n = if which == 0 { std::mem::take(&mut g.copy_fence) } else { 0 };
        let bvh_n = if which == 0 { std::mem::take(&mut g.bvh_fence) } else { 0 };
        labels::went("ends", which, word.address(), value);
        let (ran, notes) = (std::mem::take(&mut g.ran), std::mem::take(&mut g.notes));
        lock(&card.landing).push_back(Landing {
            n,
            copy_n,
            bvh_n,
            ran,
            notes,
            word: Some((word.clone(), value)),
            last,
            soon: soon && which == 0 && last != 0,
        });
        self.counts.signals.fetch_add(1, Relaxed);
        if !of_end {
            // SAFETY: the queue's own fence. (If it fails the device is gone, and the next call says it.)
            let _ = unsafe { card.queue.Signal(&card.done, n) };
        }
    }

    /// The engine's processor wrote a word that a queue may wait for.
    pub(crate) fn told(&self, address: u64, value: u64) {
        labels::went("told", 0, address, value);
        self.signals.told(address, value);
    }

    /// Does what waited for the card, as far as it has come. How far that is.
    #[cfg(test)]
    pub(crate) fn land(&self) -> [u64; CARDS] {
        self.land_all().0
    }

    fn land_all(&self) -> ([u64; CARDS], Option<u64>, Option<u64>) {
        // SAFETY: plain queries. (A device that is gone says all ones: nothing of it matters any more.)
        let done: [u64; CARDS] = std::array::from_fn(|which| unsafe { self.cards[which].done.GetCompletedValue() });
        let copy_done = self.copy.as_ref().map(|c| {
            let v = c.completed();
            if v != u64::MAX {
                c.reclaim(v);
            }
            v
        });
        let bvh_done = self.async_bvh.as_ref().map(|b| {
            let v = b.completed();
            if v != u64::MAX {
                b.reclaim(v);
            }
            v
        });
        // (Behind that: a batch that is through finds the words it wrote in memory before its own is.)
        self.signals.look();
        let last = done[LAST];
        for (which, (card, &done)) in self.cards.iter().zip(&done).enumerate() {
            if which == 0 {
                for l in lock(&card.landing)
                    .iter_mut()
                    .take_while(|l| {
                        l.n <= done
                            && (l.copy_n == 0 || copy_done.is_none_or(|cd| l.copy_n <= cd))
                            && (l.bvh_n == 0 || bvh_done.is_none_or(|bd| l.bvh_n <= bd))
                    })
                    .filter(|l| l.soon)
                {
                    l.soon = false;
                    if let Some((word, value)) = &l.word {
                        labels::went("soon", 0, word.address(), *value);
                        self.counts.soon.fetch_add(1, Relaxed);
                        word.soon(*value);
                    }
                }
            }
            loop {
                let l = {
                    let mut landing = lock(&card.landing);
                    if landing.front().is_none_or(|l| {
                        l.n > done
                            || l.last > last
                            || (l.copy_n != 0 && copy_done.is_some_and(|cd| l.copy_n > cd))
                            || (l.bvh_n != 0 && bvh_done.is_some_and(|bd| l.bvh_n > bd))
                    }) {
                        break;
                    }
                    landing.pop_front().expect("just seen")
                };
                // Wake sleeping engine threads FIRST (lowest latency on the critical path: notes + fence word
                // before profiler timestamp reads and allocator recycling!).
                for &(address, value) in &l.notes {
                    if word(address & !7).is_some() {
                        // SAFETY: memory of the title's, which its card's queue was told to write.
                        unsafe { AtomicU32::from_ptr(address as *mut u32) }.store(value, Release);
                    }
                }
                if let Some((word, value)) = l.word {
                    labels::went("through", card.kind, word.address(), value);
                    word.reached(value);
                }
                if !l.ran.is_empty() {
                    if let Some(clock) = clock::running() {
                        for (pair, marks) in &l.ran {
                            clock.landed(card.kind, *pair, marks);
                        }
                    }
                    for (pair, _) in &l.ran {
                        super::work::landed(card.kind, *pair);
                    }
                    self.give_back_batch(&l.ran);
                }
            }
        }
        self.refresh_completed_epoch();
        (done, copy_done, bvh_done)
    }

    /// Recomputes and monotonically advances the lock-free [`GpuEpoch::completed`] watermark across all
    /// hardware queues (`cards[0..7]` pairs + `CopyOffload` + `AsyncBvhOffload`).
    ///
    /// Reading `cur` BEFORE scanning collections guarantees any flight whose `begin()` ran at or before `cur`
    /// is visible in its respective collection lock (every `begin()` runs while holding that collection lock).
    fn refresh_completed_epoch(&self) {
        let cur = self.epoch.current();
        let mut oldest = u64::MAX;
        if let Some(m) = lock(&self.pairs).iter().filter(|p| p.begun && p.epoch != 0).map(|p| p.epoch).min() {
            oldest = oldest.min(m);
        }
        if let Some(c) = &self.copy
            && let Some(m) = c.min_in_flight_epoch()
        {
            oldest = oldest.min(m);
        }
        if let Some(b) = &self.async_bvh
            && let Some(m) = b.min_in_flight_epoch()
        {
            oldest = oldest.min(m);
        }
        let safe = if oldest == u64::MAX { cur } else { cur.min(oldest.saturating_sub(1)) };
        self.epoch.advance_completed(safe);
    }

    /// Follows the queues until the process ends.
    pub(crate) fn work(&self) {
        let _mmcss = crate::system::register_mmcss_games();
        // SAFETY: this thread's own. (The engine's threads wait for what it writes.)
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
        let mut fences: Vec<Option<ID3D12Fence>> = (0..CARDS).map(|which| Some(self.cards[which].done.clone())).collect();
        if let Some(copy) = &self.copy {
            fences.push(Some(copy.done.clone()));
        }
        if let Some(bvh) = &self.async_bvh {
            fences.push(Some(bvh.done.clone()));
        }
        let mut next = [0u64; CARDS + 2];
        let mut gone = false;
        loop {
            let (done, copy_done, bvh_done) = self.land_all();
            if done.contains(&u64::MAX) || copy_done == Some(u64::MAX) || bvh_done == Some(u64::MAX) {
                if !std::mem::replace(&mut gone, true) {
                    tracing::error!("PC renderer: nothing that was sent to the card comes back{}{}", super::crash::told(&self.device), super::parts::most());
                }
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            let mut n = 0usize;
            for &d in &done {
                next[n] = d + 1;
                n += 1;
            }
            if let Some(cd) = copy_done {
                next[n] = cd + 1;
                n += 1;
            }
            if let Some(bd) = bvh_done {
                next[n] = bd + 1;
                n += 1;
            }
            // SAFETY: fences and an event that live as long as `self`; `n == fences.len()`. (It is set at once if one is there by now.)
            let asked = unsafe {
                self.device.SetEventOnMultipleFenceCompletion(
                    fences.as_ptr(),
                    next.as_ptr(),
                    n as u32,
                    D3D12_MULTIPLE_FENCE_WAIT_FLAG_ANY,
                    self.signals.wake.0,
                )
            };
            let limit = if asked.is_err() || self.signals.any_late() { LOOK } else { INFINITE };
            // SAFETY: as above.
            unsafe { WaitForSingleObject(self.signals.wake.0, limit) };
        }
    }

    /// Whether the card is through with every list that was begun before `when`, and none of those is still being written.
    pub(crate) fn through(&self, when: Instant) -> bool {
        lock(&self.pairs).iter().all(|p| !p.begun || p.since > when)
            && self.copy.as_ref().is_none_or(|c| c.through(when))
            && self.async_bvh.as_ref().is_none_or(|b| b.through(when))
    }

    fn give_back(&self, pair: usize) {
        let kind = {
            let pair = &mut lock(&self.pairs)[pair];
            (pair.begun, pair.sent, pair.epoch, pair.list_name, pair.traces) = (false, false, 0, 0, false);
            self.counts.longest.fetch_max(pair.since.elapsed().as_micros() as u64, Relaxed);
            pair.kind
        };
        self.refresh_completed_epoch();
        lock(&self.free[kind]).push(pair);
        *lock(&self.more.0) = true;
        self.more.1.notify_one();
    }

    /// Batched variant of [`Self::give_back`]: acquires `pairs`, `free`, and `more` ONCE per landed batch (~6.6 lists)
    /// instead of once per list, slashing lock traffic and condvar wakes on the critical fence-landing thread.
    fn give_back_batch(&self, ran: &[(usize, Vec<u64>)]) {
        let mut by_kind: [Vec<usize>; 2] = [Vec::new(), Vec::new()];
        let mut max_us = 0u64;
        {
            let mut pairs = lock(&self.pairs);
            for &(idx, _) in ran {
                let p = &mut pairs[idx];
                (p.begun, p.sent, p.epoch, p.list_name, p.traces) = (false, false, 0, 0, false);
                max_us = max_us.max(p.since.elapsed().as_micros() as u64);
                by_kind[p.kind].push(idx);
            }
        }
        self.refresh_completed_epoch();
        if max_us != 0 {
            self.counts.longest.fetch_max(max_us, Relaxed);
        }
        for (kind, list) in by_kind.into_iter().enumerate() {
            if !list.is_empty() {
                lock(&self.free[kind]).extend(list);
            }
        }
        *lock(&self.more.0) = true;
        self.more.1.notify_one();
    }

    /// Begins a pair anew that nobody uses.
    fn anew(&self, number: usize) -> Result<(), String> {
        let (allocator, list) = {
            let p = &lock(&self.pairs)[number];
            (p.allocator.clone(), p.list.clone())
        };
        // SAFETY: the card is through with them, and nobody else has them.
        unsafe {
            allocator.Reset().map_err(err("a list's memory again"))?;
            list.Reset(&allocator, None).map_err(err("a list again"))
        }
    }

    /// Begins those anew that are not, so far. `false`: the device is gone.
    pub(crate) fn all_ready(&self) -> bool {
        for (free, ready) in self.free.iter().zip(&self.ready) {
            loop {
                let Some(number) = lock(free).pop() else { break };
                if self.anew(number).is_err() {
                    // (Whoever wants one says what is wrong.)
                    lock(free).push(number);
                    return false;
                }
                lock(ready).push(number);
            }
        }
        true
    }

    /// Begins lists anew as soon as the card is through with them, until the process ends.
    pub(crate) fn make_ready(&self) {
        let _mmcss = crate::system::register_mmcss_games();
        // SAFETY: this thread's own.
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
        while self.all_ready() {
            let mut more = lock(&self.more.0);
            while !std::mem::take(&mut *more) {
                more = self.more.1.wait(more).unwrap_or_else(|e| e.into_inner());
            }
        }
    }

    /// A list of ours that will not run.
    fn lost(&self, open: Open, how: &AtomicU64) {
        if let Some(copy) = &self.copy {
            copy.cancel((open.number, open.name));
        }
        if let Some(bvh) = &self.async_bvh {
            bvh.cancel((open.number, open.name));
        }
        how.fetch_add(1, Relaxed);
        self.give_back(open.number);
    }

    /// What the engine's list had in it when it began anew.
    pub(crate) fn forgotten(&self, orders: Vec<Order>) {
        for order in orders {
            if let Order::Run(open) | Order::Alone(open) = order {
                self.lost(open, &self.counts.stale);
            }
        }
    }

    pub(crate) fn line(&self) -> String {
        let c = &self.counts;
        let n = |v: &AtomicU64| v.load(Relaxed);
        let all = |v: &[AtomicU64]| v.iter().map(|v| n(v).to_string()).collect::<Vec<_>>().join("+");
        let (open, oldest) = lock(&self.pairs).iter().filter(|p| p.begun).fold((0, Duration::ZERO), |(n, o), p| (n + 1, o.max(p.since.elapsed())));
        self.overlaps.all().iter().for_each(|l| tracing::info!("PC renderer: beside the end of a frame: {l}"));
        let copy_line = self.copy.as_ref().map(|c| format!("; {}", c.line())).unwrap_or_default();
        let bvh_line = self.async_bvh.as_ref().map(|b| format!("; {}", b.line())).unwrap_or_default();
        format!(
            "lists: {} run in {} calls, on the graphics queue, the four compute queues, and the two for the end of a frame{}; {:.1} ms in those calls; {} signals; {} lists made, {} begun anew only \
             when wanted, {:.1} ms; the card was \
             through with one {} ms after its beginning at the latest since the last line, {open} are begun now, the oldest {} ms ago; {} \
             never ran because the engine's list began anew, {} had none to run in, {} of the wrong kind; {}; the engine's threads waited for a queue {} times \
             (over at once + soon + woken + not woken), {:.0} ms asleep in all; {} times all but the end of a frame was through first{copy_line}{bvh_line}",
            all(&c.ran),
            all(&c.calls),
            self.overlaps.line().unwrap_or_default(),
            n(&c.microseconds) as f64 / 1000.0,
            n(&c.signals),
            lock(&self.pairs).len(),
            n(&c.unready),
            n(&c.waited) as f64 / 1000.0,
            c.longest.swap(0, Relaxed) / 1000,
            oldest.as_millis(),
            n(&c.stale),
            n(&c.nowhere),
            n(&c.wrong),
            self.signals.line(),
            all(&WAITS),
            n(&SLEPT) as f64 / 1000.0,
            n(&c.soon),
        )
    }
}

impl Lists for Submission {
    fn through(&self, when: Instant) -> bool {
        Submission::through(self, when)
    }

    fn copy_offload(&self) -> Option<&Arc<CopyOffload>> {
        if let Some(bvh) = &self.async_bvh {
            bvh.bind_owner(std::ptr::from_ref(self) as usize);
        }
        self.copy.as_ref()
    }

    fn gpu_epoch(&self) -> Option<Arc<GpuEpoch>> {
        Some(self.epoch.clone())
    }

    fn open(&self, compute: bool) -> Result<Open, String> {
        let kind = usize::from(compute);
        let ready = lock(&self.ready[kind]).pop();
        let number = match ready {
            Some(number) => Some(number),
            None => {
                let number = lock(&self.free[kind]).pop();
                if let Some(number) = number {
                    let began = Instant::now();
                    self.anew(number)?;
                    self.counts.unready.fetch_add(1, Relaxed);
                    self.counts.waited.fetch_add(began.elapsed().as_micros() as u64, Relaxed);
                }
                number
            }
        };
        if let Some(number) = number {
            let mut pairs = lock(&self.pairs);
            let epoch = self.epoch.begin();
            let p = &mut pairs[number];
            (p.begun, p.sent, p.since, p.epoch, p.list_name, p.traces) = (true, false, Instant::now(), epoch, 0, false);
            return Ok(Open { list: p.list.clone(), number, name: 0, marks: Vec::new(), crumbs: Vec::new(), traces: false, touch: None });
        }
        let kind_of = [D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_LIST_TYPE_COMPUTE][kind];
        // SAFETY: plain creations.
        let (allocator, list) = unsafe {
            let allocator: ID3D12CommandAllocator = self.device.CreateCommandAllocator(kind_of).map_err(err("memory for a list"))?;
            let list: ID3D12GraphicsCommandList = self.device.CreateCommandList(0, kind_of, &allocator, None).map_err(err("a list"))?;
            (allocator, list.cast::<ID3D12GraphicsCommandList7>().map_err(err("a list that knows barriers"))?)
        };
        let mut pairs = lock(&self.pairs);
        let epoch = self.epoch.begin();
        pairs.push(Pair { allocator, list: list.clone(), kind, begun: true, sent: false, since: Instant::now(), epoch, list_name: 0, traces: false });
        Ok(Open { list, number: pairs.len() - 1, name: 0, marks: Vec::new(), crumbs: Vec::new(), traces: false, touch: None })
    }

    fn send(&self, open: Open, token: usize) {
        {
            let pair = &mut lock(&self.pairs)[open.number];
            pair.list_name = open.name;
            pair.traces = open.traces;
        }
        // SAFETY: the list a context of the engine's has open.
        match unsafe { objects::List::at(token) } {
            Some(list) => list.put(Order::Run(open)),
            None => self.lost(open, &self.counts.nowhere),
        }
    }

    fn send_alone(&self, open: Open, token: usize) {
        {
            let pair = &mut lock(&self.pairs)[open.number];
            pair.list_name = open.name;
            pair.traces = open.traces;
        }
        // SAFETY: as for `send`.
        match unsafe { objects::List::at(token) } {
            Some(list) => list.put(Order::Alone(open)),
            None => self.lost(open, &self.counts.nowhere),
        }
    }

    fn waste(&self, open: Open) {
        if let Some(copy) = &self.copy {
            copy.cancel((open.number, open.name));
        }
        if let Some(bvh) = &self.async_bvh {
            bvh.cancel((open.number, open.name));
        }
        self.give_back(open.number);
    }

    fn still(&self, f: &mut dyn FnMut()) -> Result<(), [usize; 2]> {
        let began = Instant::now();
        loop {
            {
                // (Whoever begins a list needs these.)
                let pairs = lock(&self.pairs);
                let sent = pairs.iter().filter(|p| p.begun && p.sent).count();
                let unsent = pairs.iter().filter(|p| p.begun).count() - sent;
                let copy_inflight = self.copy.as_ref().map_or(0, |c| c.in_flight_count());
                let bvh_inflight = self.async_bvh.as_ref().map_or(0, |b| b.in_flight_count());
                if unsent + sent + copy_inflight + bvh_inflight == 0 {
                    f();
                    return Ok(());
                }
                if began.elapsed() >= if unsent != 0 { UNSENT } else { THROUGH } {
                    return Err([unsent, sent + copy_inflight + bvh_inflight]);
                }
            }
            // (The thread that follows the queues gives them back.)
            std::thread::sleep(Duration::from_micros(200));
        }
    }
}

/// An event, given back in the end.
struct Event(HANDLE);

// SAFETY: a handle of the process, for any of its threads.
unsafe impl Send for Event {}
// SAFETY: as above.
unsafe impl Sync for Event {}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: ours.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Maximum per-fence causal write history entries kept for vector-clock transitive wait elision.
const VC_HISTORY: usize = 16;

/// Vector clocks across all [`CARDS`] D3D12 queues (`0..5` engine queues + `ALONE` + `LAST`).
///
/// **Soundness invariant:** `known[dst][src] >= t` ONLY when D3D12 hardware queue ordering guarantees
/// every subsequent command on `dst` executes strictly after causal tick `(src, t)` on `src`.
#[derive(Default)]
struct VectorClocks {
    seq: [u64; CARDS],
    known: [[u64; CARDS]; CARDS],
}

impl VectorClocks {
    #[inline]
    fn record_signal(&mut self, src: usize) -> [u64; CARDS] {
        self.seq[src] += 1;
        self.known[src][src] = self.seq[src];
        self.known[src]
    }

    #[inline]
    fn join(&mut self, dst: usize, vc: &[u64; CARDS]) {
        for (d, &s) in self.known[dst].iter_mut().zip(vc) {
            *d = (*d).max(s);
        }
    }

    #[inline]
    fn record_edge(&mut self, src: usize, dst: usize) {
        let vc = self.record_signal(src);
        self.join(dst, &vc);
    }

    #[inline]
    fn dominates(&self, dst: usize, target: &[u64; CARDS]) -> bool {
        self.known[dst].iter().zip(target).all(|(&k, &t)| k >= t)
    }
}

/// A word of the engine's, as the card has it.
struct Signal {
    fence: ID3D12Fence,
    /// Whether somebody signals the fence as the word is written: a queue, or [`Signals::told`].
    followed: bool,
    last: u64,
    /// Bounded ring of `(value, causal_vc)` pairs recorded on monotonic signals (cleared if values ever regress).
    writes_vc: VecDeque<(u64, [u64; CARDS])>,
    /// Set if a non-monotonic write ever occurred on this fence (disables vector-clock elision on this fence).
    fell: bool,
}

impl Signal {
    fn push_vc(&mut self, value: u64, vc: [u64; CARDS]) {
        if self.fell {
            return;
        }
        if self.writes_vc.len() >= VC_HISTORY {
            self.writes_vc.pop_front();
        }
        self.writes_vc.push_back((value, vc));
    }

    /// True if `vc` already proves `dst` is hardware-ordered after some signal `>= value` on this fence.
    fn is_dominated(&self, vc: &VectorClocks, dst: usize, value: u64) -> bool {
        if !self.followed || self.fell {
            return false;
        }
        self.writes_vc.iter().any(|(w_val, w_vc)| *w_val >= value && vc.dominates(dst, w_vc))
    }

    /// Sound causal lower bound guaranteed to have completed before a `queue.Wait(fence, value)` can unblock:
    /// componentwise minimum across all recorded signals `>= value` (handles multi-writer and duplicate-value fences safely!).
    fn join_bound(&self, value: u64) -> Option<[u64; CARDS]> {
        if !self.followed || self.fell {
            return None;
        }
        let mut bound: Option<[u64; CARDS]> = None;
        for (w_val, w_vc) in &self.writes_vc {
            if *w_val >= value {
                bound = Some(match bound {
                    None => *w_vc,
                    Some(mut b) => {
                        for (bi, &wi) in b.iter_mut().zip(w_vc) {
                            *bi = (*bi).min(wi);
                        }
                        b
                    }
                });
            }
        }
        bound
    }
}

#[derive(Default)]
struct SignalBook {
    fences: HashMap<u64, Signal>,
    vc: VectorClocks,
}

/// A word and its fence that do not say the same yet.
struct Late {
    address: u64,
    value: u64,
    fence: ID3D12Fence,
    /// Optional hardware COPY queue fence that must also complete before `value` is mirrored into CPU title memory.
    copy: Option<(ID3D12Fence, u64)>,
    /// The end of the frame before has to be over too, up to this signal: who reads the word takes it that all before it is done.
    last: u64,
    /// The card writes it: the memory follows the fence. Else a queue waits for one that nobody was seen to write: the fence follows the memory.
    by_card: bool,
}

/// The words the engine's queues wait for each other with, by address.
struct Signals {
    device: ID3D12Device,
    all: Mutex<SignalBook>,
    late: Mutex<Vec<Late>>,
    any: AtomicBool,
    wake: Event,
    /// How far the queue for the end of a frame is.
    last: ID3D12Fence,
    waits: AtomicU64,
    waits_covered: AtomicU64,
    waits_vc_elided: AtomicU64,
    writes: AtomicU64,
    told: AtomicU64,
    /// Waits for words nobody was seen to write; writes of less than was there; words whose memory was gone.
    strange: AtomicU64,
    fell: AtomicU64,
    gone: AtomicU64,
}

impl Signals {
    fn new(device: &ID3D12Device, last: ID3D12Fence) -> Result<Signals, String> {
        // SAFETY: a plain creation.
        let wake = Event(unsafe { CreateEventW(None, false, false, None) }.map_err(err("an event for our lists"))?);
        Ok(Signals {
            device: device.clone(),
            all: Mutex::default(),
            late: Mutex::default(),
            any: AtomicBool::new(false),
            wake,
            last,
            waits: AtomicU64::new(0),
            waits_covered: AtomicU64::new(0),
            waits_vc_elided: AtomicU64::new(0),
            writes: AtomicU64::new(0),
            told: AtomicU64::new(0),
            strange: AtomicU64::new(0),
            fell: AtomicU64::new(0),
            gone: AtomicU64::new(0),
        })
    }

    fn record_signal(&self, src: usize) -> [u64; CARDS] {
        lock(&self.all).vc.record_signal(src)
    }

    fn record_edge(&self, src: usize, dst: usize) {
        lock(&self.all).vc.record_edge(src, dst);
    }

    fn join_vc(&self, dst: usize, vc: &[u64; CARDS]) {
        lock(&self.all).vc.join(dst, vc);
    }

    /// The word's fence, for one who writes `value` or waits (`None`); and whether anybody was seen to write it (now, or before).
    fn fence(&self, address: u64, value: Option<u64>) -> Option<(ID3D12Fence, bool)> {
        let mut book = lock(&self.all);
        let s = match book.fences.entry(address) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => {
                // SAFETY: a plain creation. (If it fails the device is gone, and the next call says it.)
                let fence = unsafe { self.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.ok()?;
                e.insert(Signal { fence, followed: false, last: 0, writes_vc: VecDeque::new(), fell: false })
            }
        };
        if let Some(value) = value {
            if value < s.last {
                self.fell.fetch_add(1, Relaxed);
                s.fell = true;
                s.writes_vc.clear();
            }
            s.last = value;
            if !std::mem::replace(&mut s.followed, true) {
                // From now on it is signalled as it is written: nothing may set it to what the memory said some time ago.
                lock(&self.late).retain(|l| l.by_card || l.address != address);
            }
        }
        Some((s.fence.clone(), s.followed))
    }

    fn write(&self, src: usize, queue: &ID3D12CommandQueue, address: u64, value: u64, last: u64, copy: Option<(ID3D12Fence, u64)>) {
        self.writes.fetch_add(1, Relaxed);
        let Some((fence, _)) = self.fence(address, Some(value)) else { return };
        // SAFETY: a fence that lives as long as `self`.
        if unsafe { queue.Signal(&fence, value) }.is_ok() {
            let mut book = lock(&self.all);
            let vc = book.vc.record_signal(src);
            if let Some(s) = book.fences.get_mut(&address) {
                s.push_vc(value, vc);
            }
        }
        self.is_late(Late { address, value, fence, copy, last, by_card: true });
    }

    /// Returns `true` when `address` is a followed fence whose GPU/CPU completed value is already `>= value`
    /// (allowing [`Submission::go`] to elide both the mid-batch `ExecuteCommandLists` flush and `queue.Wait`).
    fn is_covered(&self, address: u64, value: u64) -> bool {
        let fence = {
            let book = lock(&self.all);
            let Some(s) = book.fences.get(&address).filter(|s| s.followed) else { return false };
            s.fence.clone()
        };
        // SAFETY: plain non-blocking fence completion query.
        let done = unsafe { fence.GetCompletedValue() };
        if done != u64::MAX && done >= value {
            self.waits_covered.fetch_add(1, Relaxed);
            return true;
        }
        false
    }

    /// Returns `true` when 5-queue vector-clock causal ordering ALREADY guarantees `dst` (and optional `also`)
    /// execute strictly after a signal `>= value` on `address` — eliding both mid-batch flush and KMD `queue.Wait`.
    fn is_vc_covered(&self, dst: usize, also: Option<usize>, address: u64, value: u64) -> bool {
        let book = lock(&self.all);
        let Some(s) = book.fences.get(&address) else { return false };
        let covered = s.is_dominated(&book.vc, dst, value) && also.is_none_or(|a| s.is_dominated(&book.vc, a, value));
        if covered {
            self.waits_vc_elided.fetch_add(1, Relaxed);
        }
        covered
    }

    fn wait(&self, dst: usize, queue: &ID3D12CommandQueue, address: u64, value: u64) {
        self.waits.fetch_add(1, Relaxed);
        let Some((fence, followed)) = self.fence(address, None) else { return };
        // SAFETY: as above, and a plain query.
        let (waited_ok, there) = unsafe {
            let ok = queue.Wait(&fence, value).is_ok();
            (ok, fence.GetCompletedValue() >= value)
        };
        if waited_ok && followed {
            let mut book = lock(&self.all);
            if let Some(bound) = book.fences.get(&address).and_then(|s| s.join_bound(value)) {
                book.vc.join(dst, &bound);
            }
        }
        // (One that was set once and for all is waited for again and again.)
        if !followed && !there {
            self.strange.fetch_add(1, Relaxed);
            self.is_late(Late { address, value, fence, copy: None, last: 0, by_card: false });
        }
    }

    fn told(&self, address: u64, value: u64) {
        self.told.fetch_add(1, Relaxed);
        let Some((fence, _)) = self.fence(address, Some(value)) else { return };
        // SAFETY: as above.
        if unsafe { fence.Signal(value) }.is_ok() {
            let mut book = lock(&self.all);
            if let Some(s) = book.fences.get_mut(&address) {
                s.push_vc(value, [0; CARDS]);
            }
        }
    }

    fn is_late(&self, l: Late) {
        lock(&self.late).push(l);
        if !self.any.swap(true, Release) {
            // SAFETY: ours.
            let _ = unsafe { SetEvent(self.wake.0) };
        }
    }

    fn any_late(&self) -> bool {
        self.any.load(Acquire)
    }

    /// Lets memory and fences say the same.
    fn look(&self) {
        if !self.any_late() {
            return;
        }
        let mut late = lock(&self.late);
        late.retain(|l| {
            // SAFETY: a plain query.
            if l.by_card
                && (unsafe { l.fence.GetCompletedValue() < l.value || self.last.GetCompletedValue() < l.last }
                    || l.copy.as_ref().is_some_and(|(cf, cv)| unsafe { cf.GetCompletedValue() } < *cv))
            {
                return true;
            }
            let Some(now) = word(l.address) else {
                self.gone.fetch_add(1, Relaxed);
                return false;
            };
            if l.by_card {
                // SAFETY: memory of the title's with a word its queues use, which is there.
                unsafe { AtomicU64::from_ptr(l.address as *mut u64) }.store(l.value, Release);
                labels::went("in memory", 0, l.address, l.value);
                return false;
            }
            if now >= l.value {
                // SAFETY: nobody else signals it (see [`Self::fence`], which takes this lock).
                let _ = unsafe { l.fence.Signal(now) };
            }
            now < l.value
        });
        self.any.store(!late.is_empty(), Release);
    }

    fn line(&self) -> String {
        let n = |v: &AtomicU64| v.load(Relaxed);
        format!(
            "{} words between the queues: {} waits ({} covered-elided, {} vc-elided), {} writes of the card's, {} of the processor's; {} waits for one nobody was seen to write, {} \
             writes of less than was there, {} words whose memory was gone",
            lock(&self.all).fences.len(),
            n(&self.waits),
            n(&self.waits_covered),
            n(&self.waits_vc_elided),
            n(&self.writes),
            n(&self.told),
            n(&self.strange),
            n(&self.fell),
            n(&self.gone),
        )
    }
}

// ---------------------------------------------------------------------------
// Hardware COPY Queue Readback Offload (rows_in_place VRAM shelf + SDMA DMA)
// ---------------------------------------------------------------------------

/// Default VRAM shelf budget on `< 12 GiB` VRAM or memory-constrained systems (`16 MiB`).
const DEFAULT_COPY_SHELF_MIB: u64 = 16;
/// Expanded default VRAM shelf budget on `>= 12 GiB` GPUs (e.g. 16 GiB RX 6950 XT): eliminates the 29.4% (`256K`)
/// synchronous readback fallbacks observed under the 16 MiB / 2 MiB-chunk cap (`4..=128 MiB` via `DARNER_COPY_QUEUE_RING_MIB`).
const LARGE_COPY_SHELF_MIB: u64 = 64;
/// VRAM threshold above which [`LARGE_COPY_SHELF_MIB`] is selected automatically.
const LARGE_COPY_VRAM: u64 = 12 << 30;
/// Standard single-owner VRAM staging chunk size (`512 KiB` => 128 independent chunks in 64 MiB, 32 in 16 MiB —
/// matches the ~294 KiB average live readback size with 4x better density than 2 MiB chunks).
const COPY_CHUNK_BYTES: u64 = 512 << 10;
/// `D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT` (512 bytes).
const COPY_ALIGN: u64 = D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT as u64;

pub(crate) fn parse_copy_queue_readback_flag(val: Option<&str>) -> bool {
    match val.map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("0") || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("no") || v.eq_ignore_ascii_case("off") => false,
        _ => true,
    }
}

/// `DARNER_COPY_QUEUE_READBACK`: default ON (`0`/`false`/`no`/`off` disables Copy-Queue readback offload).
pub(crate) fn copy_queue_readback_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| parse_copy_queue_readback_flag(std::env::var("DARNER_COPY_QUEUE_READBACK").ok().as_deref()))
}

fn default_copy_shelf_mib(vram_bytes: u64, short: bool) -> u64 {
    if !short && vram_bytes >= LARGE_COPY_VRAM { LARGE_COPY_SHELF_MIB } else { DEFAULT_COPY_SHELF_MIB }
}

pub(crate) fn parse_copy_queue_ring_mib_for(val: Option<&str>, default_mib: u64) -> u64 {
    val.and_then(|v| v.trim().parse::<u64>().ok()).map(|m| m.clamp(4, 128)).unwrap_or(default_mib)
}

#[cfg(test)]
pub(crate) fn parse_copy_queue_ring_mib(val: Option<&str>) -> u64 {
    parse_copy_queue_ring_mib_for(val, DEFAULT_COPY_SHELF_MIB)
}

fn copy_queue_ring_bytes() -> u64 {
    static BYTES: OnceLock<u64> = OnceLock::new();
    *BYTES.get_or_init(|| {
        let vram = card::get().map_or_else(card::memory_of_the_first, |c| c.memory);
        let default_mib = default_copy_shelf_mib(vram, card::short());
        parse_copy_queue_ring_mib_for(std::env::var("DARNER_COPY_QUEUE_RING_MIB").ok().as_deref(), default_mib) << 20
    })
}

/// One single-owner VRAM staging buffer (`D3D12_HEAP_TYPE_DEFAULT`, `D3D12_RESOURCE_STATE_COMMON`).
/// Every chunk is exclusively owned by either Direct recording, one Copy Queue flight, or the free pool — never aliased across queues.
struct VramChunk {
    resource: ID3D12Resource,
    bytes: u64,
    used: u64,
}

struct StagedJob {
    chunk_idx: usize,
    src_offset: u64,
    dst: ID3D12Resource,
    dst_offset: u64,
    bytes: u64,
}

struct PendingCopyList {
    chunks: Vec<VramChunk>,
    jobs: Vec<StagedJob>,
}

struct CopyFlight {
    copy_fence: u64,
    since: Instant,
    epoch: u64,
    pair_idx: usize,
    chunks: Vec<VramChunk>,
    /// Keeps `Shown` destination buffers alive for the duration of the Copy Queue DMA.
    dsts: Vec<ID3D12Resource>,
}

struct CopyShelf {
    cap: u64,
    allocated: u64,
    free: Vec<VramChunk>,
    pending: HashMap<(usize, u64), PendingCopyList>,
}

impl CopyShelf {
    fn new(cap: u64) -> Self {
        Self { cap, allocated: 0, free: Vec::new(), pending: HashMap::new() }
    }

    fn return_chunks(&mut self, chunks: Vec<VramChunk>) {
        for mut c in chunks {
            c.used = 0;
            self.free.push(c);
        }
    }

    /// Fast-path slice allocation inside `list_key`'s already-open trailing chunk (zero `pool` lock / fence query).
    fn try_take_current(&mut self, list_key: (usize, u64), bytes: u64) -> Option<(usize, ID3D12Resource, u64)> {
        if bytes == 0 || bytes > self.cap {
            return None;
        }
        let entry = self.pending.get_mut(&list_key)?;
        let (idx, chunk) = entry.chunks.iter_mut().enumerate().last()?;
        let at = chunk.used.next_multiple_of(COPY_ALIGN);
        if at.checked_add(bytes).is_some_and(|end| end <= chunk.bytes) {
            chunk.used = at + bytes;
            return Some((idx, chunk.resource.clone(), at));
        }
        None
    }

    /// Allocates a 512-byte-aligned VRAM staging slice inside `list_key`'s exclusive chunks, bounded strictly by `self.cap`.
    fn take(&mut self, device: &ID3D12Device, list_key: (usize, u64), bytes: u64) -> Option<(usize, ID3D12Resource, u64)> {
        if bytes == 0 || bytes > self.cap {
            return None;
        }
        let entry = self.pending.entry(list_key).or_insert_with(|| PendingCopyList { chunks: Vec::new(), jobs: Vec::new() });
        if let Some((idx, chunk)) = entry.chunks.iter_mut().enumerate().last() {
            let at = chunk.used.next_multiple_of(COPY_ALIGN);
            if at.checked_add(bytes).is_some_and(|end| end <= chunk.bytes) {
                chunk.used = at + bytes;
                return Some((idx, chunk.resource.clone(), at));
            }
        }
        // Try smallest fitting free chunk first (zero VRAM allocation in steady state).
        if let Some((best_i, _)) = self.free.iter().enumerate().filter(|(_, c)| c.bytes >= bytes).min_by_key(|(_, c)| c.bytes) {
            let mut chunk = self.free.swap_remove(best_i);
            chunk.used = bytes;
            let res = chunk.resource.clone();
            let idx = entry.chunks.len();
            entry.chunks.push(chunk);
            return Some((idx, res, 0));
        }
        // Lazily allocate a fresh VRAM chunk up to the strict `self.cap` ceiling.
        let need = bytes.max(COPY_CHUNK_BYTES).next_multiple_of(65536).min(self.cap);
        let want = if self.allocated + need <= self.cap {
            need
        } else {
            let tight = bytes.next_multiple_of(65536);
            // Evict idle free chunks only if needed to fit an oversized readback within `self.cap`.
            while self.allocated + tight > self.cap {
                let Some(dropped) = self.free.pop() else { break };
                self.allocated = self.allocated.saturating_sub(dropped.bytes);
            }
            if self.allocated + tight > self.cap {
                return None;
            }
            tight
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Alignment: 0,
            Width: want,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_NONE,
        };
        let mut r: Option<ID3D12Resource> = None;
        // SAFETY: plain committed DEFAULT-heap buffer in COMMON state.
        let ok = unsafe {
            device.CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut r,
            )
        }
        .is_ok();
        let resource = if ok { r? } else { return None };
        // SAFETY: debug name on a newly created VRAM staging buffer.
        let _ = unsafe { resource.SetName(&HSTRING::from(format!("copy offload vram shelf ({} KiB)", want >> 10))) };
        self.allocated += want;
        let idx = entry.chunks.len();
        let cloned = resource.clone();
        entry.chunks.push(VramChunk { resource, bytes: want, used: bytes });
        Some((idx, cloned, 0))
    }
}

struct CopyPool {
    pairs: Vec<(ID3D12CommandAllocator, ID3D12GraphicsCommandList)>,
    free: Vec<usize>,
    in_flight: VecDeque<CopyFlight>,
    next_copy_fence: u64,
}

#[derive(Default)]
struct CopyCounts {
    offloaded: AtomicU64,
    bytes: AtomicU64,
    batches: AtomicU64,
    fallback_full: AtomicU64,
    cancelled: AtomicU64,
}

/// Dedicated D3D12 `COPY` queue + VRAM-scaled staging shelf (64 MiB on >=12 GiB GPUs, 16 MiB below) for `rows_in_place`.
pub(crate) struct CopyOffload {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    bridge: ID3D12Fence,
    bridge_next: AtomicU64,
    done: ID3D12Fence,
    pending_count: AtomicUsize,
    in_flight_hint: AtomicUsize,
    epoch: Arc<GpuEpoch>,
    shelf: Mutex<CopyShelf>,
    pool: Mutex<CopyPool>,
    counts: CopyCounts,
}

impl CopyOffload {
    fn new(device: &ID3D12Device, cap_bytes: u64) -> Result<Self, String> {
        let desc = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_COPY, ..Default::default() };
        // SAFETY: plain creations on live D3D12 device.
        let (queue, bridge, done) = unsafe {
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&desc).map_err(err("a copy queue for readback offload"))?;
            let bridge: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err("a bridge fence for copy offload"))?;
            let done: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err("a completion fence for copy offload"))?;
            let _ = queue.SetName(&HSTRING::from("darner copy-offload queue"));
            (queue, bridge, done)
        };
        Ok(Self {
            device: device.clone(),
            queue,
            bridge,
            bridge_next: AtomicU64::new(0),
            done,
            pending_count: AtomicUsize::new(0),
            in_flight_hint: AtomicUsize::new(0),
            epoch: Arc::new(GpuEpoch::new()),
            shelf: Mutex::new(CopyShelf::new(cap_bytes)),
            pool: Mutex::new(CopyPool { pairs: Vec::new(), free: Vec::new(), in_flight: VecDeque::new(), next_copy_fence: 0 }),
            counts: CopyCounts::default(),
        })
    }

    fn with_epoch(mut self, epoch: Arc<GpuEpoch>) -> Self {
        self.epoch = epoch;
        self
    }

    fn min_in_flight_epoch(&self) -> Option<u64> {
        lock(&self.pool).in_flight.iter().filter(|f| f.epoch != 0).map(|f| f.epoch).min()
    }

    #[inline]
    fn completed(&self) -> u64 {
        // SAFETY: plain fence completion query.
        unsafe { self.done.GetCompletedValue() }
    }

    #[inline]
    fn next_bridge(&self) -> u64 {
        self.bridge_next.fetch_add(1, Relaxed) + 1
    }

    /// Reclaims all completed Copy Queue flights, returning their command lists and VRAM chunks for reuse.
    fn reclaim(&self, done_val: u64) {
        let mut freed_chunks = Vec::new();
        let mut freed_dsts = Vec::new();
        {
            let mut pool = lock(&self.pool);
            while pool.in_flight.front().is_some_and(|f| f.copy_fence <= done_val) {
                let flight = pool.in_flight.pop_front().expect("just seen");
                pool.free.push(flight.pair_idx);
                freed_chunks.extend(flight.chunks);
                freed_dsts.extend(flight.dsts);
            }
            self.in_flight_hint.store(pool.in_flight.len(), Release);
        }
        if !freed_chunks.is_empty() {
            lock(&self.shelf).return_chunks(freed_chunks);
        }
        drop(freed_dsts);
    }

    /// Stages one `rows_in_place` readback into the bounded VRAM shelf for `list_key`.
    /// Returns `Some((vram_buf, src_offset))` for the Direct Queue's `CopyTextureRegion`, or `None` if the shelf is full (caller falls back directly).
    pub(crate) fn stage_readback(&self, list_key: (usize, u64), dst: ID3D12Resource, dst_offset: u64, bytes: u64) -> Option<(ID3D12Resource, u64)> {
        // Fast path: pack into `list_key`'s active trailing chunk without querying the Copy fence or locking `pool`.
        {
            let mut shelf = lock(&self.shelf);
            if let Some((chunk_idx, vram_buf, src_offset)) = shelf.try_take_current(list_key, bytes) {
                shelf
                    .pending
                    .get_mut(&list_key)
                    .expect("present in try_take_current")
                    .jobs
                    .push(StagedJob { chunk_idx, src_offset, dst, dst_offset, bytes });
                return Some((vram_buf, src_offset));
            }
        }
        let completed = self.completed();
        if completed == u64::MAX {
            return None;
        }
        if self.in_flight_hint.load(Acquire) > 0 {
            self.reclaim(completed);
        }
        let mut shelf = lock(&self.shelf);
        let had_key = shelf.pending.contains_key(&list_key);
        let Some((chunk_idx, vram_buf, src_offset)) = shelf.take(&self.device, list_key, bytes) else {
            self.counts.fallback_full.fetch_add(1, Relaxed);
            return None;
        };
        if !had_key {
            self.pending_count.fetch_add(1, Release);
        }
        shelf
            .pending
            .get_mut(&list_key)
            .expect("inserted by take")
            .jobs
            .push(StagedJob { chunk_idx, src_offset, dst, dst_offset, bytes });
        Some((vram_buf, src_offset))
    }

    fn take_pending(&self, list_key: (usize, u64)) -> Option<PendingCopyList> {
        if self.pending_count.load(Acquire) == 0 {
            return None;
        }
        let found = lock(&self.shelf).pending.remove(&list_key);
        if found.is_some() {
            self.pending_count.fetch_sub(1, Release);
        }
        found
    }

    fn cancel(&self, list_key: (usize, u64)) {
        if let Some(pending) = self.take_pending(list_key) {
            self.counts.cancelled.fetch_add(pending.jobs.len() as u64, Relaxed);
            lock(&self.shelf).return_chunks(pending.chunks);
        }
    }

    fn abandon_staged(&self, staged: Vec<PendingCopyList>) {
        let mut shelf = lock(&self.shelf);
        for p in staged {
            self.counts.cancelled.fetch_add(p.jobs.len() as u64, Relaxed);
            shelf.return_chunks(p.chunks);
        }
    }

    /// Kicks a batch of staged VRAM->SystemRAM copies on the dedicated hardware `COPY` queue behind `bridge_val`.
    fn submit_batch(&self, bridge_val: u64, staged: Vec<PendingCopyList>) -> Result<u64, String> {
        let completed = self.completed();
        if completed != u64::MAX {
            self.reclaim(completed);
        }
        let mut pool = lock(&self.pool);
        let pair_idx = match pool.free.pop() {
            Some(idx) => {
                let (ref alloc, ref list) = pool.pairs[idx];
                // SAFETY: completed flight's allocator/list.
                unsafe {
                    alloc.Reset().map_err(err("reset copy offload allocator"))?;
                    list.Reset(alloc, None).map_err(err("reset copy offload list"))?;
                }
                idx
            }
            None => {
                // SAFETY: plain COPY-type allocator and command list creation.
                let (alloc, list) = unsafe {
                    let alloc: ID3D12CommandAllocator = self.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY).map_err(err("copy offload allocator"))?;
                    let list: ID3D12GraphicsCommandList =
                        self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &alloc, None).map_err(err("copy offload list"))?;
                    (alloc, list)
                };
                pool.pairs.push((alloc, list));
                pool.pairs.len() - 1
            }
        };
        let list = pool.pairs[pair_idx].1.clone();
        let mut all_chunks = Vec::new();
        let mut all_dsts = Vec::new();
        let mut job_count = 0u64;
        let mut total_bytes = 0u64;
        for pending in staged {
            let chunk_base = all_chunks.len();
            all_chunks.extend(pending.chunks);
            for job in pending.jobs {
                let src = &all_chunks[chunk_base + job.chunk_idx].resource;
                // SAFETY: both `job.dst` (`Shown` COMMON buffer) and `src` (exclusive VRAM DEFAULT COMMON buffer) live in `CopyFlight` until `copy_fence`.
                unsafe { list.CopyBufferRegion(&job.dst, job.dst_offset, src, job.src_offset, job.bytes) };
                all_dsts.push(job.dst);
                job_count += 1;
                total_bytes += job.bytes;
            }
        }
        // SAFETY: valid COPY command list, GPU-side wait on Direct queue bridge fence, execute, then signal copy completion fence.
        let copy_val = unsafe {
            if let Err(e) = list.Close() {
                pool.free.push(pair_idx);
                drop(pool);
                lock(&self.shelf).return_chunks(all_chunks);
                return Err(err("close copy offload list")(e));
            }
            let cmd: ID3D12CommandList = list.cast().map_err(err("cast copy offload list"))?;
            self.queue.Wait(&self.bridge, bridge_val).map_err(err("copy queue wait on graphics bridge"))?;
            self.queue.ExecuteCommandLists(&[Some(cmd)]);
            pool.next_copy_fence += 1;
            let val = pool.next_copy_fence;
            if let Err(e) = self.queue.Signal(&self.done, val) {
                pool.free.push(pair_idx);
                drop(pool);
                lock(&self.shelf).return_chunks(all_chunks);
                return Err(err("copy queue signal")(e));
            }
            val
        };
        let epoch = self.epoch.begin();
        pool.in_flight.push_back(CopyFlight { copy_fence: copy_val, since: Instant::now(), epoch, pair_idx, chunks: all_chunks, dsts: all_dsts });
        self.in_flight_hint.store(pool.in_flight.len(), Release);
        drop(pool);
        self.counts.offloaded.fetch_add(job_count, Relaxed);
        self.counts.bytes.fetch_add(total_bytes, Relaxed);
        self.counts.batches.fetch_add(1, Relaxed);
        Ok(copy_val)
    }

    fn through(&self, when: Instant) -> bool {
        let completed = self.completed();
        if completed != u64::MAX {
            self.reclaim(completed);
        }
        lock(&self.pool).in_flight.iter().all(|f| f.since > when)
    }

    fn in_flight_count(&self) -> usize {
        let completed = self.completed();
        if completed != u64::MAX {
            self.reclaim(completed);
        }
        lock(&self.pool).in_flight.len()
    }

    fn line(&self) -> String {
        let shelf_mib = lock(&self.shelf).allocated >> 20;
        format!(
            "copy offload: {} readbacks ({} MiB) in {} batches ({} fallback, {} cancelled, {} MiB VRAM shelf)",
            self.counts.offloaded.load(Relaxed),
            self.counts.bytes.load(Relaxed) >> 20,
            self.counts.batches.load(Relaxed),
            self.counts.fallback_full.load(Relaxed),
            self.counts.cancelled.load(Relaxed),
            shelf_mib,
        )
    }
}

// ---------------------------------------------------------------------------
// Hardware COMPUTE Queue (RDNA 2 ACE) Async BVH Offload (Wave 19A-Async)
// ---------------------------------------------------------------------------

/// High clock slot base (`2016..2048` inside `clock::LISTS = 2048`) reserved for async compute BVH lists so
/// `DARNER_GPU_PROFILE=1` reports real `queue compute` ACE utilization without colliding with `Submission::pairs`.
const ASYNC_BVH_CLOCK_BASE: usize = 2016;
const ASYNC_BVH_MAX_SLOTS: usize = 32;
/// Per-flight upload buffer (`4 MiB`) for `Step::PositionsBatch` job descriptors and `Transform3x4` rows.
const ASYNC_BVH_UPLOAD_BYTES: u64 = 4 << 20;

/// Exclusive GPU scratch & upload resources owned by one async compute BVH flight.
pub(super) struct AsyncBvhSlot {
    idx: usize,
    allocator: ID3D12CommandAllocator,
    pub(super) list: ID3D12GraphicsCommandList7,
    bench: Option<(ID3D12Resource, u64, u64)>,
    bench_used: u64,
    upload: ID3D12Resource,
    upload_va: u64,
    upload_cpu: *mut u8,
    upload_bytes: u64,
    upload_used: u64,
    /// Extra referenced resources (e.g. `size_to` destination buffers) kept alive until this ACE flight lands.
    held: Vec<ID3D12Resource>,
    /// Last `clock` kind emitted on this slot so consecutive builds of the same kind coalesce timestamp marks.
    last_clock_kind: u64,
    /// Temporary `clock::Open`-compatible mark vector recorded into `clock` slot `ASYNC_BVH_CLOCK_BASE + idx`.
    clock_open: Option<Open>,
}

// SAFETY: D3D12 resources + persistently mapped upload pointer live as long as `AsyncBvhSlot`; exclusively owned by one thread/flight at a time.
unsafe impl Send for AsyncBvhSlot {}

impl AsyncBvhSlot {
    fn new(device: &ID3D12Device, idx: usize) -> Result<Self, String> {
        // SAFETY: plain COMPUTE command allocator, command list, and persistently mapped upload buffer creation.
        unsafe {
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE).map_err(err("async bvh allocator"))?;
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COMPUTE, &allocator, None).map_err(err("async bvh list"))?;
            let list: ID3D12GraphicsCommandList7 = list.cast().map_err(err("async bvh list7"))?;
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: ASYNC_BVH_UPLOAD_BYTES,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            let mut upload: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                    None,
                    &mut upload,
                )
                .map_err(err("async bvh upload ring"))?;
            let upload = upload.ok_or("no async bvh upload ring")?;
            let upload_va = upload.GetGPUVirtualAddress();
            let mut cpu = std::ptr::null_mut();
            upload.Map(0, None, Some(&mut cpu)).map_err(err("map async bvh upload ring"))?;
            Ok(Self {
                idx,
                allocator,
                list,
                bench: None,
                bench_used: 0,
                upload,
                upload_va,
                upload_cpu: cpu.cast(),
                upload_bytes: ASYNC_BVH_UPLOAD_BYTES,
                upload_used: 0,
                held: Vec::new(),
                last_clock_kind: 0,
                clock_open: None,
            })
        }
    }

    fn reset(&mut self) -> Result<(), String> {
        self.bench_used = 0;
        self.upload_used = 0;
        self.held.clear();
        self.last_clock_kind = 0;
        self.clock_open = None;
        // SAFETY: slot is retired past its GPU fence; exclusive mutable access.
        unsafe {
            self.allocator.Reset().map_err(err("reset async bvh allocator"))?;
            self.list.Reset(&self.allocator, None).map_err(err("reset async bvh list"))
        }
    }

    /// Ensures the slot's exclusive UAV bench buffer has room for at least `total_bytes`.
    pub(super) fn ensure_bench(&mut self, device: &ID3D12Device, total_bytes: u64, min_bytes: u64) -> Result<(u64, u64), String> {
        if let Some((_, va, bytes)) = &self.bench
            && self.bench_used + total_bytes <= *bytes
        {
            return Ok((*va, *bytes));
        }
        let need = (self.bench_used + total_bytes).next_power_of_two().max(min_bytes);
        let buf = super::rays::own_buffer(device, need)?;
        // SAFETY: plain VA query on newly created default UAV buffer.
        let va = unsafe { buf.GetGPUVirtualAddress() };
        self.bench = Some((buf, va, need));
        self.bench_used = 0;
        Ok((va, need))
    }

    /// Allocates 256-byte-aligned scratch/unpack room inside this slot's exclusive bench.
    pub(super) fn alloc_bench(&mut self, bytes: u64) -> u64 {
        let (_, va, cap) = self.bench.as_ref().expect("ensure_bench called");
        let at = self.bench_used;
        self.bench_used = (at + bytes).next_multiple_of(256);
        debug_assert!(self.bench_used <= *cap);
        *va + at
    }

    /// Base VA and byte capacity of this slot's bench, if allocated.
    #[inline]
    pub(super) fn bench_range(&self) -> Option<(u64, u64)> {
        self.bench.as_ref().map(|(_, va, cap)| (*va, *cap))
    }

    /// Backing D3D12 resource and base VA of this slot's exclusive bench (for `size_to` `CopyBufferRegion`).
    #[inline]
    pub(super) fn bench_resource(&self) -> Option<(&ID3D12Resource, u64)> {
        self.bench.as_ref().map(|(res, va, _)| (res, *va))
    }

    /// Keeps an external destination resource (e.g. `size_to` buffer) alive until this ACE flight completes.
    #[inline]
    pub(super) fn hold_resource(&mut self, res: ID3D12Resource) {
        self.held.push(res);
    }

    /// Remaining upload capacity in bytes for pre-validation before recording.
    #[inline]
    pub(super) fn upload_remaining(&self) -> u64 {
        self.upload_bytes.saturating_sub(self.upload_used)
    }

    /// Reserves `align`-aligned upload bytes inside this slot's exclusive upload buffer.
    pub(super) fn alloc_upload(&mut self, bytes: u64, align: u64) -> Option<(u64, *mut u32)> {
        let at = self.upload_used.next_multiple_of(align.max(16));
        if at.checked_add(bytes).is_none_or(|end| end > self.upload_bytes) {
            return None;
        }
        self.upload_used = at + bytes;
        // SAFETY: `[at..at+bytes]` lies strictly inside the mapped upload buffer.
        Some((self.upload_va + at, unsafe { self.upload_cpu.add(at as usize).cast::<u32>() }))
    }

    /// Records a `clock::Clock` GPU timestamp mark on the compute queue (`queue = 1`) when profiling is enabled.
    /// Coalesces consecutive marks of the exact same `kind` to match `Recorder::mark` overhead.
    pub(super) fn mark(&mut self, kind: u64, name: impl FnOnce() -> String) {
        if self.last_clock_kind == kind {
            return;
        }
        self.last_clock_kind = kind;
        let Some(clk) = clock::running() else { return };
        if self.clock_open.is_none() && !clk.active() {
            return;
        }
        if self.idx >= ASYNC_BVH_MAX_SLOTS {
            return;
        }
        let open = self.clock_open.get_or_insert_with(|| Open {
            list: self.list.clone(),
            number: ASYNC_BVH_CLOCK_BASE + self.idx,
            name: 0,
            marks: Vec::new(),
            crumbs: Vec::new(),
            traces: true,
            touch: None,
        });
        clk.mark(open, kind, name);
    }

    fn finish_clock(&mut self) -> Vec<u64> {
        let Some(mut open) = self.clock_open.take() else { return Vec::new() };
        if let Some(clk) = clock::running() {
            clk.close(&mut open);
        }
        open.marks
    }
}

impl Drop for AsyncBvhSlot {
    fn drop(&mut self) {
        // SAFETY: `upload` was persistently mapped in `AsyncBvhSlot::new`.
        unsafe { self.upload.Unmap(0, None) };
    }
}

/// Per-submission breakdown of RTAS work offloaded to the hardware ACE Compute queue.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct AsyncBvhStats {
    pub(super) blas_builds: u64,
    pub(super) blas_updates: u64,
    pub(super) tlas_builds: u64,
}

impl AsyncBvhStats {
    #[inline]
    pub(super) fn total(self) -> u64 {
        self.blas_builds + self.blas_updates + self.tlas_builds
    }
}

/// Closed ACE Compute command list staged behind a Direct producer list (`anchor_only == false`)
/// or an empty ordering-token anchor (`anchor_only == true`).
struct StagedBvhEntry {
    slot: AsyncBvhSlot,
    cmd: ID3D12CommandList,
    marks: Vec<u64>,
    stats: AsyncBvhStats,
    epoch: u64,
}

// SAFETY: `ID3D12CommandList` COM handle + `AsyncBvhSlot` are exclusively owned by this entry until GPU completion.
unsafe impl Send for StagedBvhEntry {}

struct StagedBvh {
    anchor_only: bool,
    entry: StagedBvhEntry,
}

struct AsyncBvhFlight {
    fence: u64,
    since: Instant,
    epoch: u64,
    slot: AsyncBvhSlot,
    marks: Vec<u64>,
}

struct AsyncBvhPool {
    free: Vec<AsyncBvhSlot>,
    in_flight: VecDeque<AsyncBvhFlight>,
    next_idx: usize,
    next_fence: u64,
}

#[derive(Default)]
struct AsyncBvhCounts {
    flights: AtomicU64,
    staged_flights: AtomicU64,
    coalesced_lists: AtomicU64,
    builds: AtomicU64,
    blas_builds: AtomicU64,
    blas_updates: AtomicU64,
    tlas_builds: AtomicU64,
    waits: AtomicU64,
    already_done: AtomicU64,
    cancelled: AtomicU64,
}

/// Dedicated hardware `D3D12_COMMAND_LIST_TYPE_COMPUTE` queue (RDNA 2 ACE) for executing independent
/// (`unpack()`) AND Bridge-Staged (`build()`: dynamic BLAS build, BLAS update, TLAS build) RT acceleration
/// structure work in parallel with Direct Queue rasterization.
pub(super) struct AsyncBvhOffload {
    device: ID3D12Device,
    device_raw: usize,
    owner_lists_ptr: AtomicUsize,
    mapper: Arc<Mapper>,
    queue: ID3D12CommandQueue,
    /// Bridge fence signalled by Direct Queue (`0` or `LAST`) right after Graphics producers, waited by ACE.
    bridge: ID3D12Fence,
    bridge_next: AtomicU64,
    /// Completion fence signalled by ACE right after BVH/Update/TLAS builds, waited by tracing Direct lists.
    done: ID3D12Fence,
    pending_fence: AtomicU64,
    in_flight_hint: AtomicUsize,
    staged_count: AtomicUsize,
    epoch: Arc<GpuEpoch>,
    /// Active [`GpuEpoch`] values covering every staged AND in-flight ACE flight with zero handoff gap.
    live_epochs: Mutex<Vec<u64>>,
    staged: Mutex<HashMap<(usize, u64), StagedBvh>>,
    pool: Mutex<AsyncBvhPool>,
    counts: AsyncBvhCounts,
}

impl AsyncBvhOffload {
    pub(super) fn new(device: &ID3D12Device, mapper: Arc<Mapper>) -> Result<Self, String> {
        let desc = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_COMPUTE, ..Default::default() };
        // SAFETY: plain COMPUTE command queue and fence creation on live D3D12 device.
        let (queue, bridge, done) = unsafe {
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&desc).map_err(err("async bvh compute queue"))?;
            let bridge: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err("async bvh bridge fence"))?;
            let done: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err("async bvh fence"))?;
            let _ = queue.SetName(&HSTRING::from("darner async-bvh compute queue"));
            (queue, bridge, done)
        };
        Ok(Self {
            device_raw: device.as_raw() as usize,
            owner_lists_ptr: AtomicUsize::new(0),
            device: device.clone(),
            mapper,
            queue,
            bridge,
            bridge_next: AtomicU64::new(0),
            done,
            pending_fence: AtomicU64::new(0),
            in_flight_hint: AtomicUsize::new(0),
            staged_count: AtomicUsize::new(0),
            epoch: Arc::new(GpuEpoch::new()),
            live_epochs: Mutex::default(),
            staged: Mutex::default(),
            pool: Mutex::new(AsyncBvhPool { free: Vec::new(), in_flight: VecDeque::new(), next_idx: 0, next_fence: 0 }),
            counts: AsyncBvhCounts::default(),
        })
    }

    fn with_epoch(mut self, epoch: Arc<GpuEpoch>) -> Self {
        self.epoch = epoch;
        self
    }

    fn alloc_live_epoch(&self) -> u64 {
        let mut live = lock(&self.live_epochs);
        let ep = self.epoch.begin();
        live.push(ep);
        ep
    }

    fn release_live_epoch(&self, ep: u64) {
        if ep == 0 {
            return;
        }
        let mut live = lock(&self.live_epochs);
        if let Some(pos) = live.iter().position(|&e| e == ep) {
            live.swap_remove(pos);
        }
    }

    fn min_in_flight_epoch(&self) -> Option<u64> {
        lock(&self.live_epochs).iter().copied().min()
    }

    #[inline]
    pub(super) fn device_raw(&self) -> usize {
        self.device_raw
    }

    #[inline]
    fn bind_owner(&self, ptr: usize) {
        if self.owner_lists_ptr.load(Relaxed) != ptr {
            self.owner_lists_ptr.store(ptr, Release);
        }
    }

    #[inline]
    fn owner_lists_ptr(&self) -> usize {
        self.owner_lists_ptr.load(Acquire)
    }

    #[inline]
    pub(super) fn completed(&self) -> u64 {
        // SAFETY: plain non-blocking fence completion query.
        unsafe { self.done.GetCompletedValue() }
    }

    #[inline]
    fn next_bridge(&self) -> u64 {
        self.bridge_next.fetch_add(1, Relaxed) + 1
    }

    /// Returns `Some(pending)` if any Async Compute BVH flight is still running on the ACE queue,
    /// or `None` if all flights are already complete (counting zero-wait overlaps in `already_done`).
    fn pending_to_wait(&self) -> Option<u64> {
        let pending = self.pending_fence.load(Acquire);
        if pending == 0 {
            return None;
        }
        let done = self.completed();
        if done == u64::MAX || done >= pending {
            self.counts.already_done.fetch_add(1, Relaxed);
            return None;
        }
        Some(pending)
    }

    fn record_wait(&self) {
        self.counts.waits.fetch_add(1, Relaxed);
    }

    /// Reclaims completed ACE compute flights, reporting their `clock` timestamps to `queue compute` (`kind = 1`).
    pub(super) fn reclaim(&self, done_val: u64) {
        let mut released_epochs = Vec::new();
        {
            let mut pool = lock(&self.pool);
            while pool.in_flight.front().is_some_and(|f| f.fence <= done_val) {
                let flight = pool.in_flight.pop_front().expect("just seen");
                if flight.epoch != 0 {
                    released_epochs.push(flight.epoch);
                }
                if !flight.marks.is_empty()
                    && let Some(clk) = clock::running()
                {
                    clk.landed(1, ASYNC_BVH_CLOCK_BASE + flight.slot.idx, &flight.marks);
                }
                pool.free.push(flight.slot);
            }
            self.in_flight_hint.store(pool.in_flight.len(), Release);
        }
        for ep in released_epochs {
            self.release_live_epoch(ep);
        }
    }

    /// Acquires a reset, ready-to-record `COMPUTE` slot (reclaiming completed flights first).
    pub(super) fn acquire(&self) -> Result<AsyncBvhSlot, String> {
        let done = self.completed();
        if done == u64::MAX {
            return Err("async bvh: device removed".into());
        }
        if self.in_flight_hint.load(Acquire) > 0 {
            self.reclaim(done);
        }
        let mut pool = lock(&self.pool);
        if let Some(mut slot) = pool.free.pop() {
            drop(pool);
            slot.reset()?;
            return Ok(slot);
        }
        if pool.next_idx >= ASYNC_BVH_MAX_SLOTS {
            return Err("async bvh: all 32 compute slots busy".into());
        }
        let idx = pool.next_idx;
        pool.next_idx += 1;
        drop(pool);
        AsyncBvhSlot::new(&self.device, idx)
    }

    /// Returns an unused/aborted slot to the free pool without submitting it.
    pub(super) fn abort(&self, mut slot: AsyncBvhSlot) {
        let _ = slot.clock_open.take();
        if slot.reset().is_ok() {
            lock(&self.pool).free.push(slot);
        }
    }

    /// Closes `slot.list` and stages it behind Direct list `list_key` so [`Submission::go`] kicks it on the
    /// hardware ACE `COMPUTE` queue strictly after the Direct producer (or prior work for `anchor_only == true`).
    pub(super) fn stage_behind(
        &self,
        list_key: (usize, u64),
        anchor_only: bool,
        mut slot: AsyncBvhSlot,
        stats: AsyncBvhStats,
    ) -> Result<(), String> {
        let marks = slot.finish_clock();
        // SAFETY: `slot.list` is open on a dedicated `COMPUTE` allocator.
        let cmd: ID3D12CommandList = unsafe {
            if let Err(e) = slot.list.Close() {
                self.abort(slot);
                return Err(err("close staged async bvh list")(e));
            }
            match slot.list.cast() {
                Ok(c) => c,
                Err(e) => {
                    self.abort(slot);
                    return Err(err("cast staged async bvh list")(e));
                }
            }
        };
        let epoch = self.alloc_live_epoch();
        let prev = lock(&self.staged).insert(list_key, StagedBvh { anchor_only, entry: StagedBvhEntry { slot, cmd, marks, stats, epoch } });
        if let Some(old) = prev {
            self.counts.cancelled.fetch_add(1, Relaxed);
            self.release_live_epoch(old.entry.epoch);
            self.abort(old.entry.slot);
        } else {
            self.staged_count.fetch_add(1, Release);
        }
        Ok(())
    }

    fn take_staged(&self, list_key: (usize, u64)) -> Option<StagedBvh> {
        if self.staged_count.load(Acquire) == 0 {
            return None;
        }
        let found = lock(&self.staged).remove(&list_key);
        if found.is_some() {
            self.staged_count.fetch_sub(1, Release);
        }
        found
    }

    fn cancel(&self, list_key: (usize, u64)) {
        if let Some(staged) = self.take_staged(list_key) {
            self.counts.cancelled.fetch_add(1, Relaxed);
            self.release_live_epoch(staged.entry.epoch);
            self.abort(staged.entry.slot);
        }
    }

    fn abandon_staged(&self, entries: Vec<StagedBvhEntry>) {
        for e in entries {
            self.counts.cancelled.fetch_add(1, Relaxed);
            self.release_live_epoch(e.epoch);
            self.abort(e.slot);
        }
    }

    /// Submits one or more coalesced Bridge-Staged ACE Compute lists behind `bridge_val` (and optional `LAST` end wait)
    /// in a single `ExecuteCommandLists` call + single `done` signal.
    fn submit_staged(
        &self,
        bridge_val: u64,
        end_wait: Option<&(ID3D12Fence, u64)>,
        entries: Vec<StagedBvhEntry>,
    ) -> Result<u64, String> {
        if entries.is_empty() {
            return Ok(self.pending_fence.load(Acquire));
        }
        let n_lists = entries.len() as u64;
        let mut cmds: Vec<Option<ID3D12CommandList>> = Vec::with_capacity(entries.len());
        let mut blas_builds = 0u64;
        let mut blas_updates = 0u64;
        let mut tlas_builds = 0u64;
        for e in &entries {
            cmds.push(Some(e.cmd.clone()));
            blas_builds += e.stats.blas_builds;
            blas_updates += e.stats.blas_updates;
            tlas_builds += e.stats.tlas_builds;
        }
        let mut pool = lock(&self.pool);
        let _ = self.mapper.before(&self.queue);
        pool.next_fence += 1;
        let val = pool.next_fence;
        // SAFETY: closed COMPUTE command lists; GPU waits on Graphics `bridge` (and optional previous-frame `LAST`),
        // executes all coalesced lists back-to-back on ACE, and signals `done = val`.
        let submit_res = unsafe {
            let mut r = self.queue.Wait(&self.bridge, bridge_val).map_err(err("async bvh wait on graphics bridge"));
            if r.is_ok()
                && let Some((last_fence, last_val)) = end_wait
            {
                r = self.queue.Wait(last_fence, *last_val).map_err(err("async bvh wait on frame end"));
            }
            if r.is_ok() {
                self.queue.ExecuteCommandLists(&cmds);
                r = self.queue.Signal(&self.done, val).map_err(err("signal staged async bvh fence"));
            }
            r
        };
        if let Err(why) = submit_res {
            drop(pool);
            self.abandon_staged(entries);
            return Err(why);
        }
        let now = Instant::now();
        for e in entries {
            pool.in_flight.push_back(AsyncBvhFlight { fence: val, since: now, epoch: e.epoch, slot: e.slot, marks: e.marks });
        }
        self.in_flight_hint.store(pool.in_flight.len(), Release);
        self.pending_fence.store(val, Release);
        drop(pool);
        let total_builds = blas_builds + blas_updates + tlas_builds;
        self.counts.flights.fetch_add(1, Relaxed);
        self.counts.staged_flights.fetch_add(1, Relaxed);
        if n_lists > 1 {
            self.counts.coalesced_lists.fetch_add(n_lists - 1, Relaxed);
        }
        self.counts.builds.fetch_add(total_builds, Relaxed);
        self.counts.blas_builds.fetch_add(blas_builds, Relaxed);
        self.counts.blas_updates.fetch_add(blas_updates, Relaxed);
        self.counts.tlas_builds.fetch_add(tlas_builds, Relaxed);
        Ok(val)
    }

    /// Closes `slot.list`, commits any pending `Space` tile mappings on the `COMPUTE` queue, executes the list on
    /// the hardware ACE immediately (for independent `of_file` `unpack()` BLAS batches), and signals `done`.
    pub(super) fn submit(&self, mut slot: AsyncBvhSlot, build_count: u64) -> Result<u64, String> {
        let marks = slot.finish_clock();
        // SAFETY: `slot.list` is open; `self.queue` is a live `D3D12_COMMAND_LIST_TYPE_COMPUTE` queue.
        let cmd: ID3D12CommandList = unsafe {
            slot.list.Close().map_err(err("close async bvh list"))?;
            slot.list.cast().map_err(err("cast async bvh list"))?
        };
        let epoch = self.alloc_live_epoch();
        let mut pool = lock(&self.pool);
        let _ = self.mapper.before(&self.queue);
        pool.next_fence += 1;
        let val = pool.next_fence;
        // SAFETY: closed COMPUTE command list whose bench/upload buffers remain exclusively owned inside `in_flight` until `done >= val`.
        unsafe {
            self.queue.ExecuteCommandLists(&[Some(cmd)]);
            if let Err(e) = self.queue.Signal(&self.done, val) {
                drop(pool);
                self.release_live_epoch(epoch);
                return Err(err("signal async bvh fence")(e));
            }
        }
        pool.in_flight.push_back(AsyncBvhFlight { fence: val, since: Instant::now(), epoch, slot, marks });
        self.in_flight_hint.store(pool.in_flight.len(), Release);
        self.pending_fence.store(val, Release);
        drop(pool);
        self.counts.flights.fetch_add(1, Relaxed);
        self.counts.builds.fetch_add(build_count, Relaxed);
        self.counts.blas_builds.fetch_add(build_count, Relaxed);
        Ok(val)
    }

    #[cfg(test)]
    pub(super) fn queue(&self) -> &ID3D12CommandQueue {
        &self.queue
    }

    fn through(&self, when: Instant) -> bool {
        let done = self.completed();
        if done != u64::MAX {
            self.reclaim(done);
        }
        lock(&self.pool).in_flight.iter().all(|f| f.since > when)
    }

    fn in_flight_count(&self) -> usize {
        let done = self.completed();
        if done != u64::MAX {
            self.reclaim(done);
        }
        lock(&self.pool).in_flight.len() + self.staged_count.load(Acquire)
    }

    fn line(&self) -> String {
        format!(
            "async bvh (ACE): {} builds in {} flights ({} blas, {} update, {} tlas; {} staged, {} coalesced, {} gfx waits, {} zero-wait overlaps, {} cancelled)",
            self.counts.builds.load(Relaxed),
            self.counts.flights.load(Relaxed),
            self.counts.blas_builds.load(Relaxed),
            self.counts.blas_updates.load(Relaxed),
            self.counts.tlas_builds.load(Relaxed),
            self.counts.staged_flights.load(Relaxed),
            self.counts.coalesced_lists.load(Relaxed),
            self.counts.waits.load(Relaxed),
            self.counts.already_done.load(Relaxed),
            self.counts.cancelled.load(Relaxed),
        )
    }
}

#[cfg(test)]
mod wave19_submit_tests {
    use super::*;
    use super::super::rays::own_buffer;
    use super::super::testgpu::Gpu;

    #[test]
    fn wave19_flags_and_covered_wait_coalesce_execute_command_lists() {
        assert!(parse_covered_wait_flag(None));
        assert!(parse_covered_wait_flag(Some("1")));
        assert!(!parse_covered_wait_flag(Some("0")));
        assert!(!parse_covered_wait_flag(Some("off")));
        assert!(parse_async_bvh_flag(None));
        assert!(!parse_async_bvh_flag(Some("0")));

        let Some(gpu) = Gpu::get() else { return };
        let s = Arc::new(Submission::new(&gpu.device, gpu.queue.clone(), Mapper::new(&gpu.device).unwrap()).unwrap());
        let buf = own_buffer(&gpu.device, 256).unwrap();
        let copy_list = |from: u64, to: u64| {
            let o = s.open(false).unwrap();
            let tmp = own_buffer(&gpu.device, 64).unwrap();
            let b = D3D12_GLOBAL_BARRIER {
                SyncBefore: D3D12_BARRIER_SYNC_COPY,
                SyncAfter: D3D12_BARRIER_SYNC_COPY,
                AccessBefore: D3D12_BARRIER_ACCESS_COPY_DEST,
                AccessAfter: D3D12_BARRIER_ACCESS_COPY_SOURCE,
            };
            let g = [D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_GLOBAL,
                NumBarriers: 1,
                Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &b },
            }];
            // SAFETY: valid owned buffers and COPY->COPY barrier on open command list.
            unsafe {
                o.list.CopyBufferRegion(&tmp, 0, &buf, from, 4);
                o.list.Barrier(&g);
                o.list.CopyBufferRegion(&buf, to, &tmp, 0, 4);
                o.list.Barrier(&g);
                o.list.Close().unwrap();
                std::mem::forget(tmp);
            }
            Order::Run(o)
        };
        gpu.write_buffer(&buf, 0, &0x1234_5678u32.to_le_bytes());

        // CPU already signalled `addr = 5` via `told`: `Order::Wait(addr, 5)` between two `Order::Run`s MUST NOT split
        // `ExecuteCommandLists` into 2 KMD submissions (1 call instead of 2, `waits_covered == 1`, `waits == 0`)!
        let word = AtomicU64::new(5);
        let addr = word.as_ptr() as u64;
        s.told(addr, 5);
        let done = Arc::new(Word::default());
        s.go(0, vec![copy_list(0, 4), Order::Wait { address: addr, value: 5 }, copy_list(4, 8)]);
        s.signal(0, &done, 1);
        let began = Instant::now();
        while done.now() < 1 {
            assert!(began.elapsed() < Duration::from_secs(5));
            s.land();
            std::thread::sleep(Duration::from_micros(200));
        }
        assert_eq!(s.counts.ran[0].load(Relaxed), 2);
        assert_eq!(s.counts.calls[0].load(Relaxed), 1, "covered Order::Wait must coalesce both lists into ONE ExecuteCommandLists call");
        assert_eq!(s.signals.waits_covered.load(Relaxed), 1);
        assert_eq!(s.signals.waits.load(Relaxed), 0);
        let got = u32::from_le_bytes(gpu.read_buffer(&buf, 8, 4).try_into().unwrap());
        assert_eq!(got, 0x1234_5678);

        // Uncovered wait (`value = 9 > 5`): MUST still flush and emit a real `queue.Wait` until `told(addr, 9)` arrives!
        s.go(0, vec![copy_list(8, 12), Order::Wait { address: addr, value: 9 }, copy_list(12, 16)]);
        s.signal(0, &done, 2);
        assert_eq!(s.signals.waits.load(Relaxed), 1);
        assert_eq!(s.counts.calls[0].load(Relaxed), 3, "uncovered wait splits properly into 2 ExecuteCommandLists calls");
        s.told(addr, 9);
        let began = Instant::now();
        while done.now() < 2 {
            assert!(began.elapsed() < Duration::from_secs(5));
            s.land();
            std::thread::sleep(Duration::from_micros(200));
        }
        let got2 = u32::from_le_bytes(gpu.read_buffer(&buf, 16, 4).try_into().unwrap());
        assert_eq!(got2, 0x1234_5678);
        assert_eq!(s.still(&mut || {}), Ok(()));
        let said: Vec<_> = gpu
            .complaints()
            .into_iter()
            .filter(|m| !m.contains("The clear values do not match those passed to resource creation"))
            .collect();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }
}

#[cfg(test)]
mod wave21_submit_tests {
    use super::*;
    use super::super::rays::own_buffer;
    use super::super::testgpu::Gpu;

    #[test]
    fn wave21_flags_anchor_coalescing_cancel_and_order_write_sync() {
        assert!(parse_async_tlas_flag(None));
        assert!(parse_async_tlas_flag(Some("1")));
        assert!(parse_async_tlas_flag(Some("true")));
        assert!(!parse_async_tlas_flag(Some("0")));
        assert!(!parse_async_tlas_flag(Some("FALSE")));
        assert!(!parse_async_tlas_flag(Some("off")));
        assert!(!parse_async_tlas_flag(Some("no")));

        if !async_bvh_enabled() {
            return;
        }
        let Some(gpu) = Gpu::get() else { return };
        let s = Arc::new(Submission::new(&gpu.device, gpu.queue.clone(), Mapper::new(&gpu.device).unwrap()).unwrap());
        let bvh = s.async_bvh().expect("AsyncBvhOffload active").clone();

        // Buffers for end-to-end GPU dependency chain:
        // Direct producer writes `seed -> stage_a` -> Bridge fence -> ACE slot 1 copies `stage_a -> stage_b`
        // -> coalesced ACE slot 2 (via anchor_only token) copies `stage_b -> stage_c`
        // -> Direct non-tracing list runs in parallel (`other_src -> other_dst`)
        // -> `Order::Write` synchronizes behind ACE before signalling CPU word -> Direct consumer reads `stage_c`!
        let seed = own_buffer(&gpu.device, 256).unwrap();
        let stage_a = own_buffer(&gpu.device, 256).unwrap();
        let stage_b = own_buffer(&gpu.device, 256).unwrap();
        let stage_c = own_buffer(&gpu.device, 256).unwrap();
        let final_out = own_buffer(&gpu.device, 256).unwrap();
        let other_src = own_buffer(&gpu.device, 256).unwrap();
        let other_dst = own_buffer(&gpu.device, 256).unwrap();
        gpu.write_buffer(&seed, 0, &0xDEAD_BEEFu32.to_le_bytes());
        gpu.write_buffer(&other_src, 0, &0xCAFE_BABEu32.to_le_bytes());

        // 1) Producer Direct list (`anchor_only = false`) + ACE slot 1 (`stage_a -> stage_b`).
        let mut prod = s.open(false).unwrap();
        prod.name = 21_001;
        unsafe {
            prod.list.CopyBufferRegion(&stage_a, 0, &seed, 0, 4);
            prod.list.Close().unwrap();
        }
        let slot1 = bvh.acquire().unwrap();
        unsafe {
            slot1.list.CopyBufferRegion(&stage_b, 0, &stage_a, 0, 4);
        }
        bvh.stage_behind((prod.number, prod.name), false, slot1, AsyncBvhStats { blas_updates: 4, ..Default::default() })
            .expect("stage slot1 behind producer");

        // 2) Untouched anchor-only Direct list (`anchor_only = true`) + ACE slot 2 (`stage_b -> stage_c`).
        //    Must coalesce into the EXACT same ACE `ExecuteCommandLists` flight as slot 1 and NEVER run on Direct!
        let mut anchor = s.open(false).unwrap();
        anchor.name = 21_002;
        unsafe { anchor.list.Close().unwrap() };
        let slot2 = bvh.acquire().unwrap();
        unsafe {
            slot2.list.CopyBufferRegion(&stage_c, 0, &stage_b, 0, 4);
        }
        bvh.stage_behind((anchor.number, anchor.name), true, slot2, AsyncBvhStats { tlas_builds: 1, ..Default::default() })
            .expect("stage slot2 behind anchor_only");

        // 3) Parallel non-tracing Direct list (`traces = false`): kicks [prod] + ACE [slot1, slot2], runs without waiting on ACE.
        let mut parallel = s.open(false).unwrap();
        parallel.name = 21_003;
        unsafe {
            parallel.list.CopyBufferRegion(&other_dst, 0, &other_src, 0, 4);
            parallel.list.Close().unwrap();
        }

        // 4) Tracing Direct consumer (`traces = true`): waits on `bvh.done`, copies `stage_c -> final_out`.
        let mut consumer = s.open(false).unwrap();
        consumer.name = 21_004;
        consumer.traces = true;
        unsafe {
            consumer.list.CopyBufferRegion(&final_out, 0, &stage_c, 0, 4);
            consumer.list.Close().unwrap();
        }

        // 5) Also test cancellation via `waste()` on a discarded anchor list (zero slot leak).
        let mut wasted = s.open(false).unwrap();
        wasted.name = 21_005;
        unsafe { wasted.list.Close().unwrap() };
        let wasted_slot = bvh.acquire().unwrap();
        bvh.stage_behind((wasted.number, wasted.name), true, wasted_slot, AsyncBvhStats { blas_builds: 1, ..Default::default() })
            .expect("stage wasted slot");
        s.waste(wasted);
        assert_eq!(bvh.counts.cancelled.load(Relaxed), 1);

        let done = Arc::new(Word::default());
        s.go(0, vec![Order::Run(prod), Order::Run(anchor), Order::Run(parallel), Order::Run(consumer)]);
        s.signal(0, &done, 1);

        let began = Instant::now();
        while done.now() < 1 {
            assert!(began.elapsed() < Duration::from_secs(5), "Wave 21A bridge-staged ACE chain timed out");
            s.land();
            std::thread::sleep(Duration::from_micros(200));
        }

        // Verify bit-exact propagation across Direct Producer -> Bridge -> ACE Slot 1 -> ACE Slot 2 -> Direct Consumer!
        let got_final = u32::from_le_bytes(gpu.read_buffer(&final_out, 0, 4).try_into().unwrap());
        let got_other = u32::from_le_bytes(gpu.read_buffer(&other_dst, 0, 4).try_into().unwrap());
        assert_eq!(got_final, 0xDEAD_BEEF, "Graphics -> Bridge -> ACE slot1 -> ACE slot2 -> Graphics consumer chain must be bit-exact");
        assert_eq!(got_other, 0xCAFE_BABE, "Parallel non-tracing Direct list must execute cleanly");

        // Verify anchor_only was NOT executed on Direct Queue 0 (only 3 real lists: prod, parallel, consumer) and
        // both ACE lists coalesced into 1 single ACE flight!
        assert_eq!(s.counts.ran[0].load(Relaxed), 3, "anchor_only Direct list must never be executed on Graphics Queue 0");
        assert_eq!(bvh.counts.flights.load(Relaxed), 1, "consecutive producer + anchor_only ACE slots must coalesce into 1 flight");
        assert_eq!(bvh.counts.staged_flights.load(Relaxed), 1);
        assert_eq!(bvh.counts.coalesced_lists.load(Relaxed), 1);
        assert_eq!(bvh.counts.blas_updates.load(Relaxed), 4);
        assert_eq!(bvh.counts.tlas_builds.load(Relaxed), 1);
        assert_eq!(s.still(&mut || {}), Ok(()));
        let said = gpu.complaints();
        assert!(said.is_empty(), "D3D12 debug complaints in wave21_submit_tests: {}", said.join(" | "));
    }
}

#[cfg(test)]
#[path = "submit_tests.rs"]
mod tests;

#[cfg(test)]
mod copy_offload_tests {
    use super::*;
    use super::super::layouts::home_layout;
    use super::super::space::{Space, Wants};
    use super::super::testgpu::Gpu;
    use super::super::textures::{Shape, TARGET, Textures, as_desc};
    use windows::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};

    #[test]
    fn copy_offload_env_parsers_and_shelf_bounds_work() {
        assert!(parse_copy_queue_readback_flag(None));
        assert!(parse_copy_queue_readback_flag(Some("1")));
        assert!(parse_copy_queue_readback_flag(Some("true")));
        assert!(!parse_copy_queue_readback_flag(Some("0")));
        assert!(!parse_copy_queue_readback_flag(Some("FALSE")));
        assert!(!parse_copy_queue_readback_flag(Some("off")));
        assert!(!parse_copy_queue_readback_flag(Some("no")));

        assert_eq!(parse_copy_queue_ring_mib(None), 16);
        assert_eq!(parse_copy_queue_ring_mib(Some("1")), 4);
        assert_eq!(parse_copy_queue_ring_mib(Some("16")), 16);
        assert_eq!(parse_copy_queue_ring_mib(Some("24")), 24);
        assert_eq!(parse_copy_queue_ring_mib(Some("256")), 128);
        // VRAM-aware default shelf: 64 MiB on >=12 GiB GPUs (e.g. 16 GiB RX 6950 XT), 16 MiB below or under short memory.
        assert_eq!(default_copy_shelf_mib(16 << 30, false), 64);
        assert_eq!(default_copy_shelf_mib(12 << 30, false), 64);
        assert_eq!(default_copy_shelf_mib(8 << 30, false), 16);
        assert_eq!(default_copy_shelf_mib(16 << 30, true), 16);
        assert_eq!(parse_copy_queue_ring_mib_for(None, 64), 64);
        assert_eq!(parse_copy_queue_ring_mib_for(Some("96"), 64), 96);

        let Some(gpu) = Gpu::get() else { return };
        let offload = CopyOffload::new(&gpu.device, 4 << 20).expect("copy offload");
        let dummy_dst = super::super::testgpu::committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 4 << 20, D3D12_RESOURCE_FLAG_NONE);

        // Two small allocations pack into the same 512 KiB chunk on 512-byte alignment (fast path).
        let (buf_a, off_a) = offload.stage_readback((0, 100), dummy_dst.clone(), 0, 300).expect("first stage");
        let (buf_b, off_b) = offload.stage_readback((0, 100), dummy_dst.clone(), 512, 300).expect("second stage");
        assert_eq!((off_a, off_b), (0, COPY_ALIGN));
        assert_eq!(buf_a.as_raw(), buf_b.as_raw());
        assert_eq!(lock(&offload.shelf).allocated, COPY_CHUNK_BYTES);

        // Cancel returns chunks cleanly without leaking VRAM.
        offload.cancel((0, 100));
        assert_eq!(offload.counts.cancelled.load(Relaxed), 2);
        assert_eq!(lock(&offload.shelf).free.len(), 1);
        assert_eq!(offload.pending_count.load(Acquire), 0);

        // 512 KiB chunk granularity fits 8 concurrent 300 KiB lists inside 4 MiB with ZERO fallbacks
        // (under the old 2 MiB chunk size, 4 MiB overflowed after just 2 lists!).
        for i in 0..8u64 {
            assert!(offload.stage_readback((10 + i as usize, 300 + i), dummy_dst.clone(), 0, 300 << 10).is_some(), "list {i} should fit in 4 MiB");
        }
        assert_eq!(offload.counts.fallback_full.load(Relaxed), 0);
        assert_eq!(lock(&offload.shelf).allocated, 4 << 20);
        assert!(offload.stage_readback((99, 999), dummy_dst.clone(), 0, 4096).is_none(), "must enforce strict cap");
        assert_eq!(offload.counts.fallback_full.load(Relaxed), 1);

        for i in 0..8u64 {
            offload.cancel((10 + i as usize, 300 + i));
        }
        assert_eq!(lock(&offload.shelf).free.len(), 8);
        let said: Vec<_> = gpu
            .complaints()
            .into_iter()
            .filter(|m| !m.contains("The clear values do not match those passed to resource creation"))
            .collect();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    #[test]
    fn copy_queue_offload_delivers_bit_exact_multiframe_readbacks_with_zero_d3d_complaints() {
        if !copy_queue_readback_enabled() {
            return;
        }
        let _overlap = overlap::test_guard();
        let Some(gpu) = Gpu::get() else { return };
        let submission = Arc::new(Submission::new(&gpu.device, gpu.queue.clone(), Mapper::new(&gpu.device).expect("mapper")).expect("submission"));
        let offload = submission.copy_offload().expect("Submission owns CopyOffload").clone();
        let weak_offload = Arc::downgrade(&offload);
        let space = Space::new(&gpu.device).expect("space");
        let textures = Textures::new(&gpu.device).expect("textures");

        // Allocate 4 MiB of real title-style system RAM and expose it through Space::show (`Shown` buffer over OpenExistingHeapFromAddress1).
        // SAFETY: committed RW allocation freed cleanly at end of test.
        let own = unsafe { VirtualAlloc(None, 4 << 20, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
        assert_ne!(own, 0);

        let dims = [(64u64, 64u32), (128, 64), (256, 256)];
        let mut texes = Vec::new();
        let mut footprints = Vec::new();
        let mut addrs = Vec::new();
        let mut cursor = own + (512 << 10);
        for &(w, h) in &dims {
            let tex = textures
                .make(Shape { dimension: 3, width: w, height: h, depth: 1, mips: 1, format: 28, samples: 1, flags: TARGET })
                .expect("target texture in home_layout");
            let (mut fp, mut rows) = (D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(), 0u32);
            // SAFETY: query live texture copy footprint.
            unsafe { gpu.device.GetCopyableFootprints(&tex.resource.GetDesc(), 0, 1, 0, Some(&mut fp), Some(&mut rows), None, None) };
            let bytes = u64::from(fp.Footprint.RowPitch) * u64::from(rows);
            cursor = cursor.next_multiple_of(512);
            assert_eq!(space.show(cursor, bytes, Wants::Buffer), Ok(true));
            texes.push(tex);
            footprints.push((fp.Footprint, bytes, rows));
            addrs.push(cursor);
            cursor += bytes;
        }

        // Create RTVs for each texture so we can ClearRenderTargetView unique per-frame colors on the Direct Queue.
        // SAFETY: live D3D12 RTV descriptor heap owned by this test.
        let (rtv_heap, rtv_inc) = unsafe {
            let h: ID3D12DescriptorHeap = gpu
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: dims.len() as u32,
                    ..Default::default()
                })
                .expect("rtv heap");
            let inc = gpu.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize;
            let start = h.GetCPUDescriptorHandleForHeapStart();
            for (i, tex) in texes.iter().enumerate() {
                let (d, _) = tex.target_view(None, false).expect("rtv desc");
                let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start.ptr + i * inc };
                gpu.device.CreateRenderTargetView(&tex.resource, Some(&as_desc::<D3D12_RENDER_TARGET_VIEW_DESC, 6>(&d)), at);
            }
            (h, inc)
        };
        // SAFETY: handle from live heap.
        let rtv_start = unsafe { rtv_heap.GetCPUDescriptorHandleForHeapStart() };

        // Also put a GPU-written CPU fence word in `own` to verify `Order::Write` waits for BOTH Direct and Copy queues!
        let cpu_fence_addr = own;
        // SAFETY: committed 8-byte aligned zeroed word inside `own`.
        let cpu_fence = unsafe { AtomicU64::from_ptr(cpu_fence_addr as *mut u64) };
        let done = Arc::new(Word::default());
        let home = home_layout();

        for frame in 1u64..=6 {
            let mut open = submission.open(false).expect("open direct list");
            open.name = 10_000 + frame;
            let list_key = (open.number, open.name);

            // SAFETY: valid enhanced barriers, RTV clears, and Direct-queue VRAM-to-VRAM CopyTextureRegion into CopyOffload shelf.
            unsafe {
                // 1. Transition all 3 textures home_layout() (DIRECT_QUEUE_COMMON) -> RENDER_TARGET and clear with unique colors.
                let to_rt: Vec<D3D12_TEXTURE_BARRIER> = texes
                    .iter()
                    .map(|tex| D3D12_TEXTURE_BARRIER {
                        SyncBefore: D3D12_BARRIER_SYNC_COPY,
                        SyncAfter: D3D12_BARRIER_SYNC_RENDER_TARGET,
                        AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
                        AccessAfter: D3D12_BARRIER_ACCESS_RENDER_TARGET,
                        LayoutBefore: home,
                        LayoutAfter: D3D12_BARRIER_LAYOUT_RENDER_TARGET,
                        pResource: std::mem::ManuallyDrop::new(Some(tex.resource.clone())),
                        Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
                        Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
                    })
                    .collect();
                let g1 = D3D12_BARRIER_GROUP {
                    Type: D3D12_BARRIER_TYPE_TEXTURE,
                    NumBarriers: to_rt.len() as u32,
                    Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: to_rt.as_ptr() },
                };
                open.list.Barrier(&[g1]);
                for mut b in to_rt {
                    std::mem::ManuallyDrop::drop(&mut b.pResource);
                }

                for i in 0..dims.len() {
                    let r = ((frame * 37 + i as u64 * 53) & 0xff) as f32 / 255.0;
                    let g = ((frame * 71 + i as u64 * 29) & 0xff) as f32 / 255.0;
                    let b = ((frame * 19 + i as u64 * 97) & 0xff) as f32 / 255.0;
                    let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: rtv_start.ptr + i * rtv_inc };
                    open.list.ClearRenderTargetView(at, &[r, g, b, 1.0], None);
                }

                // 2. Transition RENDER_TARGET -> home_layout() (DIRECT_QUEUE_COMMON) — NO transition to COMMON needed!
                let to_home: Vec<D3D12_TEXTURE_BARRIER> = texes
                    .iter()
                    .map(|tex| D3D12_TEXTURE_BARRIER {
                        SyncBefore: D3D12_BARRIER_SYNC_RENDER_TARGET,
                        SyncAfter: D3D12_BARRIER_SYNC_COPY,
                        AccessBefore: D3D12_BARRIER_ACCESS_RENDER_TARGET,
                        AccessAfter: D3D12_BARRIER_ACCESS_COPY_SOURCE,
                        LayoutBefore: D3D12_BARRIER_LAYOUT_RENDER_TARGET,
                        LayoutAfter: home,
                        pResource: std::mem::ManuallyDrop::new(Some(tex.resource.clone())),
                        Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
                        Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
                    })
                    .collect();
                let g2 = D3D12_BARRIER_GROUP {
                    Type: D3D12_BARRIER_TYPE_TEXTURE,
                    NumBarriers: to_home.len() as u32,
                    Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: to_home.as_ptr() },
                };
                open.list.Barrier(&[g2]);
                for mut b in to_home {
                    std::mem::ManuallyDrop::drop(&mut b.pResource);
                }

                // 3. Stage VRAM copy on Direct Queue; hardware COPY queue will DMA VRAM -> Shown system RAM!
                for (i, tex) in texes.iter().enumerate() {
                    let (footprint, bytes, _) = footprints[i];
                    let (dst_buf, dst_off) = space.place(addrs[i]).expect("shown place");
                    let (vram_buf, src_off) = offload.stage_readback(list_key, dst_buf.clone(), dst_off, bytes).expect("staged in VRAM shelf");
                    let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::ManuallyDrop::new(Some(vram_buf)),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: src_off, Footprint: footprint },
                        },
                    };
                    let src_loc = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::ManuallyDrop::new(Some(tex.resource.clone())),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                    };
                    open.list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
                    let mut dst_loc = dst_loc;
                    let mut src_loc = src_loc;
                    std::mem::ManuallyDrop::drop(&mut dst_loc.pResource);
                    std::mem::ManuallyDrop::drop(&mut src_loc.pResource);
                }

                open.list.Close().expect("close direct list");
            }

            submission.go(0, vec![Order::Run(open), Order::Write { address: cpu_fence_addr, value: frame }]);
            submission.signal(0, &done, frame);

            let began = Instant::now();
            while done.now() < frame || cpu_fence.load(Acquire) < frame {
                assert!(began.elapsed() < Duration::from_secs(5), "frame {frame} copy offload timed out");
                submission.land();
                std::thread::sleep(Duration::from_micros(200));
            }

            // 4. Verify 100% bit-exact readback in system RAM across ALL pixels of ALL 3 textures!
            for (i, &(w, h)) in dims.iter().enumerate() {
                let r = ((frame * 37 + i as u64 * 53) & 0xff) as u32;
                let g = ((frame * 71 + i as u64 * 29) & 0xff) as u32;
                let b = ((frame * 19 + i as u64 * 97) & 0xff) as u32;
                let expected = r | (g << 8) | (b << 16) | (0xff << 24);
                let pitch = u64::from(footprints[i].0.RowPitch);
                let base = addrs[i];
                for y in 0..u64::from(h) {
                    for x in 0..w {
                        // SAFETY: inside committed `own` allocation written by Copy Queue.
                        let got = unsafe { ((base + y * pitch + x * 4) as *const u32).read_volatile() };
                        assert_eq!(got, expected, "frame {frame} tex {i} ({w}x{h}) mismatch at ({x},{y}): got {got:#010x} want {expected:#010x}");
                    }
                }
            }
        }

        assert_eq!(offload.counts.offloaded.load(Relaxed), 18);
        assert_eq!(offload.counts.batches.load(Relaxed), 6);
        assert_eq!(offload.counts.fallback_full.load(Relaxed), 0);

        // 5. Pipelined burst: submit Frames 7, 8, 9 back-to-back without waiting between them so Direct and Copy queues overlap on separate VRAM chunks.
        for frame in 7u64..=9 {
            let mut open = submission.open(false).expect("open pipelined direct list");
            open.name = 10_000 + frame;
            let list_key = (open.number, open.name);
            // SAFETY: valid enhanced barriers, RTV clears, and Direct-queue VRAM staging.
            unsafe {
                let to_rt: Vec<D3D12_TEXTURE_BARRIER> = texes
                    .iter()
                    .map(|tex| D3D12_TEXTURE_BARRIER {
                        SyncBefore: D3D12_BARRIER_SYNC_COPY,
                        SyncAfter: D3D12_BARRIER_SYNC_RENDER_TARGET,
                        AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
                        AccessAfter: D3D12_BARRIER_ACCESS_RENDER_TARGET,
                        LayoutBefore: home,
                        LayoutAfter: D3D12_BARRIER_LAYOUT_RENDER_TARGET,
                        pResource: std::mem::ManuallyDrop::new(Some(tex.resource.clone())),
                        Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
                        Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
                    })
                    .collect();
                let g1 = D3D12_BARRIER_GROUP {
                    Type: D3D12_BARRIER_TYPE_TEXTURE,
                    NumBarriers: to_rt.len() as u32,
                    Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: to_rt.as_ptr() },
                };
                open.list.Barrier(&[g1]);
                for mut b in to_rt {
                    std::mem::ManuallyDrop::drop(&mut b.pResource);
                }
                for i in 0..dims.len() {
                    let r = ((frame * 37 + i as u64 * 53) & 0xff) as f32 / 255.0;
                    let g = ((frame * 71 + i as u64 * 29) & 0xff) as f32 / 255.0;
                    let b = ((frame * 19 + i as u64 * 97) & 0xff) as f32 / 255.0;
                    let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: rtv_start.ptr + i * rtv_inc };
                    open.list.ClearRenderTargetView(at, &[r, g, b, 1.0], None);
                }
                let to_home: Vec<D3D12_TEXTURE_BARRIER> = texes
                    .iter()
                    .map(|tex| D3D12_TEXTURE_BARRIER {
                        SyncBefore: D3D12_BARRIER_SYNC_RENDER_TARGET,
                        SyncAfter: D3D12_BARRIER_SYNC_COPY,
                        AccessBefore: D3D12_BARRIER_ACCESS_RENDER_TARGET,
                        AccessAfter: D3D12_BARRIER_ACCESS_COPY_SOURCE,
                        LayoutBefore: D3D12_BARRIER_LAYOUT_RENDER_TARGET,
                        LayoutAfter: home,
                        pResource: std::mem::ManuallyDrop::new(Some(tex.resource.clone())),
                        Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
                        Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
                    })
                    .collect();
                let g2 = D3D12_BARRIER_GROUP {
                    Type: D3D12_BARRIER_TYPE_TEXTURE,
                    NumBarriers: to_home.len() as u32,
                    Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: to_home.as_ptr() },
                };
                open.list.Barrier(&[g2]);
                for mut b in to_home {
                    std::mem::ManuallyDrop::drop(&mut b.pResource);
                }
                for (i, tex) in texes.iter().enumerate() {
                    let (footprint, bytes, _) = footprints[i];
                    let (dst_buf, dst_off) = space.place(addrs[i]).expect("shown place");
                    let (vram_buf, src_off) = offload.stage_readback(list_key, dst_buf.clone(), dst_off, bytes).expect("staged in VRAM shelf");
                    let mut dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::ManuallyDrop::new(Some(vram_buf)),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: src_off, Footprint: footprint },
                        },
                    };
                    let mut src_loc = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::ManuallyDrop::new(Some(tex.resource.clone())),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                    };
                    open.list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
                    std::mem::ManuallyDrop::drop(&mut dst_loc.pResource);
                    std::mem::ManuallyDrop::drop(&mut src_loc.pResource);
                }
                open.list.Close().expect("close pipelined list");
            }
            submission.go(0, vec![Order::Run(open), Order::Write { address: cpu_fence_addr, value: frame }]);
            submission.signal(0, &done, frame);
        }
        let began = Instant::now();
        while done.now() < 9 || cpu_fence.load(Acquire) < 9 {
            assert!(began.elapsed() < Duration::from_secs(5), "pipelined burst timed out");
            submission.land();
            std::thread::sleep(Duration::from_micros(200));
        }
        // Final system RAM must match Frame 9 bit-for-bit across all 3 textures (strict FIFO ordering on Copy Queue).
        for (i, &(w, h)) in dims.iter().enumerate() {
            let r = ((9 * 37 + i as u64 * 53) & 0xff) as u32;
            let g = ((9 * 71 + i as u64 * 29) & 0xff) as u32;
            let b = ((9 * 19 + i as u64 * 97) & 0xff) as u32;
            let expected = r | (g << 8) | (b << 16) | (0xff << 24);
            let pitch = u64::from(footprints[i].0.RowPitch);
            let base = addrs[i];
            for y in 0..u64::from(h) {
                for x in 0..w {
                    // SAFETY: inside committed `own` allocation written by Copy Queue.
                    let got = unsafe { ((base + y * pitch + x * 4) as *const u32).read_volatile() };
                    assert_eq!(got, expected, "pipelined frame 9 tex {i} mismatch at ({x},{y})");
                }
            }
        }

        assert_eq!(offload.counts.offloaded.load(Relaxed), 27);
        assert_eq!(offload.counts.batches.load(Relaxed), 9);
        assert_eq!(offload.counts.fallback_full.load(Relaxed), 0);
        assert!(lock(&offload.shelf).allocated <= copy_queue_ring_bytes());
        assert_eq!(submission.still(&mut || {}), Ok(()));
        assert!(submission.line().contains("copy offload: 27 readbacks"), "{}", submission.line());

        let said: Vec<_> = gpu
            .complaints()
            .into_iter()
            .filter(|m| !m.contains("The clear values do not match those passed to resource creation"))
            .collect();
        assert!(said.is_empty(), "{}", said.join(" | "));
        // SAFETY: live device query.
        unsafe { gpu.device.GetDeviceRemovedReason() }.expect("device healthy after 9 frames of Copy-Queue offload");

        drop(offload);
        drop(submission);
        assert_eq!(weak_offload.strong_count(), 0, "Submission::drop must release CopyOffload");
        drop(space);
        drop(gpu);
        // SAFETY: all GPU work completed and Space dropped; retry briefly if another test thread's singleton device is finishing WDDM unpin.
        let mut freed = unsafe { VirtualFree(own as *mut _, 0, MEM_RELEASE) };
        for _ in 0..20 {
            if freed.is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
            freed = unsafe { VirtualFree(own as *mut _, 0, MEM_RELEASE) };
        }
        freed.expect("freed");
    }

    /// Live RX 6950 XT GPU-timestamp microbenchmark comparing 8.32 MiB (26 x 320 KiB) direct PCIe readbacks on the Direct Queue
    /// vs VRAM-shelf staging on the Direct Queue + async hardware COPY queue PCIe offload.
    #[test]
    fn copy_queue_offload_8mib_silicon_direct_queue_benchmark() {
        if !copy_queue_readback_enabled() {
            return;
        }
        let _overlap = overlap::test_guard();
        let Some(gpu) = Gpu::get() else { return };
        let submission = Arc::new(Submission::new(&gpu.device, gpu.queue.clone(), Mapper::new(&gpu.device).expect("mapper")).expect("submission"));
        let offload = submission.copy_offload().expect("CopyOffload").clone();
        let space = Space::new(&gpu.device).expect("space");
        let textures = Textures::new(&gpu.device).expect("textures");

        const COUNT: usize = 26;
        // 256 x 320 RGBA8 = 327,680 B (320 KiB) x 26 = 8.125 MiB (~8.34 MiB/f real GTA 6 footprint!).
        let tex = textures
            .make(Shape { dimension: 3, width: 256, height: 320, depth: 1, mips: 1, format: 28, samples: 1, flags: TARGET })
            .expect("bench tex");
        let (mut fp, mut rows) = (D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(), 0u32);
        // SAFETY: plain footprint query.
        unsafe { gpu.device.GetCopyableFootprints(&tex.resource.GetDesc(), 0, 1, 0, Some(&mut fp), Some(&mut rows), None, None) };
        let one_bytes = u64::from(fp.Footprint.RowPitch) * u64::from(rows);
        let total_bytes = one_bytes * COUNT as u64;
        // SAFETY: committed system RAM freed cleanly below.
        let own = unsafe { VirtualAlloc(None, (total_bytes as usize + (2 << 20)).next_multiple_of(65536), MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
        assert_ne!(own, 0);
        let base = (own + 65536).next_multiple_of(512);
        assert_eq!(space.show(base, total_bytes, Wants::Buffer), Ok(true));
        let (shown_buf, shown_base_off) = space.place(base).expect("shown place");

        // SAFETY: live timestamp query heap + readback buffer.
        let (qheap, qread, freq) = unsafe {
            let mut h: Option<ID3D12QueryHeap> = None;
            gpu.device
                .CreateQueryHeap(&D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 4, NodeMask: 0 }, &mut h)
                .expect("timestamp heap");
            let rb = super::super::testgpu::committed(&gpu.device, D3D12_HEAP_TYPE_READBACK, 64, D3D12_RESOURCE_FLAG_NONE);
            let freq = gpu.queue.GetTimestampFrequency().expect("freq");
            (h.unwrap(), rb, freq)
        };

        let measure = |use_offload: bool, iters: u64, base_frame: u64| -> Vec<f64> {
            let mut us_samples = Vec::new();
            let done = Arc::new(Word::default());
            for it in 0..iters {
                let mut open = submission.open(false).expect("open");
                open.name = base_frame + it;
                let key = (open.number, open.name);
                // SAFETY: valid CopyTextureRegion + timestamp queries.
                unsafe {
                    open.list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
                    for i in 0..COUNT as u64 {
                        let dst_off = shown_base_off + i * one_bytes;
                        let (dst_res, off) = if use_offload {
                            offload.stage_readback(key, shown_buf.clone(), dst_off, one_bytes).expect("staged")
                        } else {
                            (shown_buf.clone(), dst_off)
                        };
                        let mut dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                            pResource: std::mem::ManuallyDrop::new(Some(dst_res)),
                            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: off, Footprint: fp.Footprint },
                            },
                        };
                        let mut src_loc = D3D12_TEXTURE_COPY_LOCATION {
                            pResource: std::mem::ManuallyDrop::new(Some(tex.resource.clone())),
                            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                        };
                        open.list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
                        std::mem::ManuallyDrop::drop(&mut dst_loc.pResource);
                        std::mem::ManuallyDrop::drop(&mut src_loc.pResource);
                    }
                    open.list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                    open.list.ResolveQueryData(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &qread, 0);
                    open.list.Close().expect("close");
                }
                submission.go(0, vec![Order::Run(open)]);
                submission.signal(0, &done, it + 1);
                let began = Instant::now();
                while done.now() < it + 1 {
                    assert!(began.elapsed() < Duration::from_secs(5));
                    submission.land();
                    std::thread::sleep(Duration::from_micros(100));
                }
                // SAFETY: read resolved 2 x u64 timestamps from readback buffer.
                let ts = unsafe {
                    let mut ptr = std::ptr::null_mut();
                    qread.Map(0, None, Some(&mut ptr)).expect("map");
                    let vals = *(ptr as *const [u64; 2]);
                    qread.Unmap(0, None);
                    vals
                };
                if it >= 2 {
                    us_samples.push((ts[1].saturating_sub(ts[0]) as f64) * 1_000_000.0 / (freq as f64));
                }
            }
            us_samples.sort_by(f64::total_cmp);
            us_samples
        };

        let direct_us = measure(false, 12, 20_000);
        let offload_us = measure(true, 12, 30_000);
        let direct_med = direct_us[direct_us.len() / 2];
        let offload_med = offload_us[offload_us.len() / 2];
        println!(
            "SILICON 8.13 MiB ({COUNT}x320 KiB) Direct Queue GPU time: direct PCIe = {direct_med:.1} us | VRAM-shelf + Copy Queue offload = {offload_med:.1} us ({:.2}x faster on Direct Queue!)",
            direct_med / offload_med.max(0.1)
        );
        assert!(lock(&offload.shelf).allocated <= copy_queue_ring_bytes());
        assert_eq!(submission.still(&mut || {}), Ok(()));
        let said: Vec<_> = gpu
            .complaints()
            .into_iter()
            .filter(|m| !m.contains("The clear values do not match those passed to resource creation"))
            .collect();
        assert!(said.is_empty(), "{}", said.join(" | "));
        drop(offload);
        drop(submission);
        drop(space);
        drop(gpu);
        // SAFETY: all GPU work completed and Space + Shown buffer dropped; retry briefly if WDDM deferred unpin is finishing.
        let mut freed = unsafe { VirtualFree(own as *mut _, 0, MEM_RELEASE) };
        for _ in 0..20 {
            if freed.is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
            freed = unsafe { VirtualFree(own as *mut _, 0, MEM_RELEASE) };
        }
        freed.expect("freed");
    }

    #[test]
    fn wave24_vector_clock_transitive_elision_and_multiwriter_soundness() {
        assert!(parse_vector_clock_flag(None));
        assert!(parse_vector_clock_flag(Some("1")));
        assert!(!parse_vector_clock_flag(Some("0")));
        assert!(!parse_vector_clock_flag(Some("off")));
        assert!(!parse_vector_clock_flag(Some("FALSE")));

        let Some(gpu) = Gpu::get() else { return };
        let make_sig = || Signal {
            // SAFETY: plain fence creation.
            fence: unsafe { gpu.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.expect("fence"),
            followed: true,
            last: 0,
            writes_vc: VecDeque::new(),
            fell: false,
        };

        let mut vc = VectorClocks::default();
        let mut sig_a = make_sig();
        let mut sig_b = make_sig();

        // Q1 writes A=10 -> self-wait on Q1 is immediately dominated; Q0 is NOT dominated yet.
        let vc_a10 = vc.record_signal(1);
        sig_a.last = 10;
        sig_a.push_vc(10, vc_a10);
        assert!(sig_a.is_dominated(&vc, 1, 10), "same-queue self-wait dominated");
        assert!(!sig_a.is_dominated(&vc, 0, 10), "Q0 has not synced with Q1 yet");

        // Q2 waits on A=10 (joins Q1's clock) and writes B=5.
        vc.join(2, &sig_a.join_bound(10).expect("bound A=10"));
        let vc_b5 = vc.record_signal(2);
        sig_b.last = 5;
        sig_b.push_vc(5, vc_b5);

        // Q0 waits on B=5 -> transitively dominates A=10 (and older A=9) without waiting on A!
        vc.join(0, &sig_b.join_bound(5).expect("bound B=5"));
        assert!(sig_a.is_dominated(&vc, 0, 10), "transitive Q1->Q2->Q0 must dominate A=10");
        assert!(sig_a.is_dominated(&vc, 0, 9), "transitive Q1->Q2->Q0 must dominate older A=9");
        assert!(!sig_a.is_dominated(&vc, 0, 11), "future A=11 must not be dominated");

        // Multi-writer soundness: Q3 writes F=10, independent Q4 writes F=11 without syncing Q3.
        // A waiter on F=10 can unblock via Q4 alone, so `join_bound(10)` must NOT claim Q3 completed!
        let mut sig_f = make_sig();
        let vc_q3 = vc.record_signal(3);
        sig_f.last = 10;
        sig_f.push_vc(10, vc_q3);
        let vc_q4 = vc.record_signal(4);
        sig_f.last = 11;
        sig_f.push_vc(11, vc_q4);
        let bound = sig_f.join_bound(10).expect("multi-writer bound");
        assert_eq!(bound[3], 0, "multi-writer min must not claim unordered Q3 completed");
        assert_eq!(bound[4], 0, "multi-writer min must not claim unordered Q4 completed");

        // Non-monotonic regression disables VC elision on that fence cleanly (fail-closed).
        sig_a.fell = true;
        sig_a.writes_vc.clear();
        assert!(!sig_a.is_dominated(&vc, 0, 10));
        assert!(sig_a.join_bound(10).is_none());
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    #[test]
    fn wave24_live_gpu_vector_clock_elides_in_flight_transitive_wait() {
        if !vector_clock_enabled() {
            return;
        }
        let _overlap = overlap::test_guard();
        let Some(gpu) = Gpu::get() else { return };
        let submission = Submission::new(&gpu.device, gpu.queue.clone(), Mapper::new(&gpu.device).expect("mapper")).expect("submission");

        // Hold Queue 1 behind an unsignalled GPU gate so `fence_A` stays strictly IN FLIGHT (`is_covered == false`).
        // SAFETY: plain fence creation & GPU wait on Queue 1.
        let gate: ID3D12Fence = unsafe { gpu.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.expect("gate fence");
        unsafe { submission.queue(1).Wait(&gate, 1) }.expect("gate Q1");

        let word_a = Box::new(AtomicU64::new(0));
        let word_b = Box::new(AtomicU64::new(0));
        let addr_a = word_a.as_ptr() as u64;
        let addr_b = word_b.as_ptr() as u64;

        // Q1 writes A=1 (blocked on GPU by `gate`); Q2 waits A=1 & writes B=1; Q0 waits B=1, queues L1, waits A=1 (ELIDED!), queues L2.
        submission.go(1, vec![Order::Write { address: addr_a, value: 1 }]);
        submission.go(2, vec![Order::Wait { address: addr_a, value: 1 }, Order::Write { address: addr_b, value: 1 }]);

        let l1 = submission.open(false).expect("open l1");
        let l2 = submission.open(false).expect("open l2");
        // SAFETY: close empty valid Direct command lists.
        unsafe {
            l1.list.Close().expect("close l1");
            l2.list.Close().expect("close l2");
        }
        let calls_before = submission.counts.calls[0].load(Relaxed);
        submission.go(
            0,
            vec![
                Order::Wait { address: addr_b, value: 1 },
                Order::Run(l1),
                Order::Wait { address: addr_a, value: 1 },
                Order::Run(l2),
            ],
        );
        let done = Arc::new(Word::default());
        submission.signal(0, &done, 1);

        assert_eq!(submission.signals.waits_covered.load(Relaxed), 0, "gated in-flight fence must not be covered-completed yet");
        assert_eq!(submission.signals.waits_vc_elided.load(Relaxed), 1, "transitive Q1->Q2->Q0 wait on A=1 must be vector-clock elided");
        assert_eq!(
            submission.counts.calls[0].load(Relaxed) - calls_before,
            1,
            "L1 and L2 must coalesce into ONE ExecuteCommandLists call across the elided wait"
        );
        assert!(submission.line().contains("1 vc-elided"), "{}", submission.line());

        // Release the GPU gate and verify the entire 3-queue chain lands cleanly with 0 D3D12 debug complaints.
        // SAFETY: release gate fence.
        unsafe { gate.Signal(1) }.expect("release gate");
        let began = Instant::now();
        while done.now() < 1 || word_a.load(Acquire) < 1 || word_b.load(Acquire) < 1 {
            assert!(began.elapsed() < Duration::from_secs(5), "vector-clock GPU chain timed out");
            submission.land();
            std::thread::sleep(Duration::from_micros(200));
        }
        assert_eq!(submission.still(&mut || {}), Ok(()));
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    #[test]
    fn wave24_async_compute_queue_traces_waits_for_ace_bvh() {
        if !async_bvh_enabled() {
            return;
        }
        let _overlap = overlap::test_guard();
        let Some(gpu) = Gpu::get() else { return };
        let submission = Submission::new(&gpu.device, gpu.queue.clone(), Mapper::new(&gpu.device).expect("mapper")).expect("submission");
        let bvh = submission.async_bvh().expect("AsyncBvhOffload");

        // Hold the ACE compute queue behind an unsignalled gate so its submitted flight stays in flight.
        // SAFETY: plain fence creation & GPU wait on ACE queue.
        let gate: ID3D12Fence = unsafe { gpu.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.expect("ace gate");
        unsafe { bvh.queue.Wait(&gate, 1) }.expect("gate ace");

        let slot = bvh.acquire().expect("acquire ace slot");
        let bvh_val = bvh.submit(slot, 1).expect("submit ace flight");
        assert!(bvh_val >= 1);

        // Submit an engine Async Compute Queue 1 list with `open.traces == true`: MUST wait on `bvh.done` (`#647` #4 / `#648`)!
        let waits_before = bvh.counts.waits.load(Relaxed);
        let mut comp = submission.open(true).expect("open compute list");
        comp.traces = true;
        // SAFETY: close empty valid Compute command list.
        unsafe { comp.list.Close().expect("close compute list") };
        submission.go(1, vec![Order::Run(comp)]);
        let done = Arc::new(Word::default());
        submission.signal(1, &done, 1);

        assert_eq!(
            bvh.counts.waits.load(Relaxed) - waits_before,
            1,
            "engine async compute queue (which=1) tracing list must wait on in-flight ACE BVH fence"
        );
        // Release the ACE gate and confirm clean completion with zero D3D12 debug complaints.
        // SAFETY: release ACE gate fence.
        unsafe { gate.Signal(1) }.expect("release ace gate");
        let began = Instant::now();
        while done.now() < 1 || bvh.completed() < bvh_val {
            assert!(began.elapsed() < Duration::from_secs(5), "async compute -> ACE BVH sync timed out");
            submission.land();
            std::thread::sleep(Duration::from_micros(200));
        }
        assert_eq!(submission.still(&mut || {}), Ok(()));
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    #[test]
    fn wave27_2_watchdog_forensics_dumps_inflight_fences_and_shader_crumbs_while_device_s_ok() {
        let _overlap = overlap::test_guard();
        let Some(gpu) = Gpu::get() else { return };
        let submission = Submission::new(&gpu.device, gpu.queue.clone(), Mapper::new(&gpu.device).expect("mapper")).expect("submission");

        // Gate Graphics Queue 0 behind an unsignalled fence so the submitted list stays genuinely in flight on GPU
        // while `GetDeviceRemovedReason()` is still `S_OK` (exact 30 s watchdog vs 38 s WDDM kernel-dump window!).
        // SAFETY: plain fence creation and GPU queue wait.
        let gate: ID3D12Fence = unsafe { gpu.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.expect("gate fence");
        unsafe { submission.queue(0).Wait(&gate, 1) }.expect("gate gfx queue 0");

        let mut direct = submission.open(false).expect("open direct list");
        direct.name = 27_201;
        direct.traces = true;
        let direct_raw = direct.list.as_raw() as usize;
        // SAFETY: close valid Direct command list.
        unsafe { direct.list.Close().expect("close direct list") };
        super::super::crash::record_for_test(
            direct_raw,
            vec![
                "gbuffer draw vs=1122334455667788 ps=8877665544332211".into(),
                "rtgi cs=f22a76fcb967ee59".into(),
            ],
        );

        // Also keep a second Compute list open (`begun = true, sent = false`) to verify unsent recording visibility.
        let mut open_comp = submission.open(true).expect("open compute list");
        open_comp.name = 27_202;

        let done = Arc::new(Word::default());
        submission.go(0, vec![Order::Run(direct)]);
        submission.signal(0, &done, 1);

        let lines = submission._watchdog_tap.try_forensic_lines();
        let joined = lines.join("\n");
        assert!(
            joined.contains("GetDeviceRemovedReason() = S_OK"),
            "must report S_OK mid-WDDM-dump state:\n{joined}"
        );
        assert!(
            joined.contains("gfx[0]=(submitted=1, completed=0"),
            "must report exact submitted vs completed fence on gated gfx[0]:\n{joined}"
        );
        assert!(
            joined.contains("name=27201 kind=Direct state=sent traces=true")
                && joined.contains("queue=gfx[0](fence=1/0")
                && joined.contains("markers=2 [#0 gbuffer draw vs=1122334455667788 ps=8877665544332211 | #1 rtgi cs=f22a76fcb967ee59]"),
            "must report in-flight Direct list metadata + recorded shader hashes from crash::LISTS:\n{joined}"
        );
        assert!(
            joined.contains("kind=Compute state=open/unsent"),
            "must report open/unsent Compute list:\n{joined}"
        );

        // Global entry point `try_watchdog_forensics()` called by `watchdog_diag` must include this live Submission too.
        let global_joined = try_watchdog_forensics().join("\n");
        assert!(global_joined.contains("rtgi cs=f22a76fcb967ee59"), "{global_joined}");

        // Clean up open compute list and release GPU gate.
        unsafe { open_comp.list.Close().expect("close open_comp") };
        submission.waste(open_comp);
        // SAFETY: signal gate fence so Queue 0 finishes cleanly.
        unsafe { gate.Signal(1) }.expect("release gate");
        let began = Instant::now();
        while done.now() < 1 {
            assert!(began.elapsed() < Duration::from_secs(5), "gated watchdog test list timed out");
            submission.land();
            std::thread::sleep(Duration::from_micros(200));
        }
        assert_eq!(submission.still(&mut || {}), Ok(()));
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    #[test]
    fn wave27_2_watchdog_forensics_never_blocks_when_submission_or_crash_mutexes_are_held() {
        let _overlap = overlap::test_guard();
        let Some(gpu) = Gpu::get() else { return };
        let submission = Submission::new(&gpu.device, gpu.queue.clone(), Mapper::new(&gpu.device).expect("mapper")).expect("submission");

        // Hold mutexes on THIS thread (where any `.lock()` inside `try_watchdog_forensics` would deadlock forever!).
        let _g0 = submission.cards[0].going.lock().unwrap();
        let _l0 = submission.cards[0].landing.lock().unwrap();
        let _end = submission.end.lock().unwrap();
        let _pairs = submission.pairs.lock().unwrap();
        let _crash = super::super::crash::lock_lists_for_test();

        let began = Instant::now();
        let joined = submission._watchdog_tap.try_forensic_lines().join("\n");
        assert!(began.elapsed() < Duration::from_millis(250), "try_forensic_lines blocked!");
        assert!(joined.contains("gfx[0]=(submitted=<going locked>"), "{joined}");
        assert!(joined.contains("[landing=<locked>]"), "{joined}");
        assert!(joined.contains("last[6]=(submitted=0 [end=<locked>]"), "{joined}");
        assert!(joined.contains("watchdog gpu lists: <pairs mutex is locked>"), "{joined}");
    }
}
