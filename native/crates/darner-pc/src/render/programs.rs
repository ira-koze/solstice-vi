//! The pipelines of the engine's pipeline objects ([`super::pipelines`] has them by description).
//!
//! The engine draws with an object of its device's; what it described when it created the object was written down then
//! ([`super::device::described`]). An object's address is used again when it is gone, so the description decides: another one at the same address
//! is another pipeline.
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use super::ahead::{Drawn, Wanted};
use super::created;
use super::desc::Pipeline;
use super::fast::Map;
use super::light;
use super::parts;
use super::pipelines::{Made, Pipelines};
use super::slow::{self, On};

/// After so many turns what was drawn with in them is written down ([`Drawn::lately`]).
const LATELY: u32 = 120;

/// What the engine's object stands for.
pub(crate) struct Program {
    of: Pipeline,
    /// The engine's words for it.
    words: Arc<[u8]>,
    /// As drawn as a rule, and the form that leaves out pixels of each four ([`super::engine::quad_pixels`]).
    whole: Arc<Made>,
    quad: OnceLock<Arc<Made>>,
    /// Whether this compute program has a raw reflection form in `render.raw.pack`.
    has_raw: bool,
    /// The raw form of a dispatch behind the reflections ([`super::rr::raw`]), compiled lazily ONLY when RR raw is active.
    raw: OnceLock<Arc<Made>>,
    pub(crate) samples: u32,
    pub(crate) sample_mask: u32,
    /// Which of the passes a player can leave out it is of ([`light::part_of`]).
    light: u8,
    /// What of ours follows it while rays find nothing.
    pub(crate) role: Option<super::recorder::estimate::Role>,
    /// In how many parts an indirect compute dispatch runs at most ([`parts::of`]), and its slot in [`parts::whose`].
    pub(super) parts: u32,
    pub(super) whose: u32,
}

/// The words the engine described an object with.
pub(crate) type Describe = Box<dyn Fn(usize) -> Option<Arc<[u8]>> + Send + Sync>;

/// The pipeline of a dispatch's raw form ([`super::pack::Pack::with_raw`]).
fn raw_form(of: &Pipeline) -> Pipeline {
    Pipeline { compute: of.compute.map(super::pack::raw_of), ..of.clone() }
}

type Known = (Arc<[u8]>, Option<Arc<Program>>);

/// Number of cache-line-padded object-lookup shards (`2^3 = 8`, `recompdev/tequila` `a7bb59a`).
const SET_BITS: usize = 3;
const SETS: usize = 1 << SET_BITS;

#[repr(align(64))]
#[derive(Default)]
struct Shard(RwLock<Map<usize, Known>>);

#[inline]
fn object_set(object: usize) -> usize {
    object.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> (usize::BITS as usize - SET_BITS)
}

/// Bounded 8-way set-associative MRU per-recorder program cache (`64 sets x 8 ways = 512 entries`),
/// validated via ABA-safe `words_ptr` without cliff-clearing (`recompdev/tequila` `a7bb59a`).
const RECENT_SET_BITS: usize = 6;
const RECENT_SETS: usize = 1 << RECENT_SET_BITS;
const RECENT_WAYS: usize = 8;

pub(crate) struct Recent {
    sets: Box<[[Option<(usize, usize, Arc<Program>)>; RECENT_WAYS]]>,
}

impl Default for Recent {
    fn default() -> Self {
        Self::new()
    }
}

impl Recent {
    pub(crate) fn new() -> Self {
        Self { sets: (0..RECENT_SETS).map(|_| std::array::from_fn(|_| None)).collect() }
    }

    #[inline]
    fn set_index(object: usize) -> usize {
        object.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> (usize::BITS as usize - RECENT_SET_BITS)
    }

    #[inline]
    pub(crate) fn get(&mut self, object: usize, words_ptr: usize) -> Option<*const Program> {
        let ways = &mut self.sets[Self::set_index(object)];
        for i in 0..RECENT_WAYS {
            let Some((o, ptr, ref p)) = ways[i] else { break };
            if o == object {
                if ptr != words_ptr {
                    return None;
                }
                let raw = Arc::as_ptr(p);
                if i != 0 {
                    ways[..=i].rotate_right(1);
                }
                return Some(raw);
            }
        }
        None
    }

    pub(crate) fn insert(&mut self, object: usize, words_ptr: usize, program: Arc<Program>) -> *const Program {
        let raw = Arc::as_ptr(&program);
        let ways = &mut self.sets[Self::set_index(object)];
        if let Some(pos) = ways.iter().position(|e| e.as_ref().is_some_and(|(o, _, _)| *o == object)) {
            ways[pos] = Some((object, words_ptr, program));
            if pos != 0 {
                ways[..=pos].rotate_right(1);
            }
            return raw;
        }
        ways.rotate_right(1);
        ways[0] = Some((object, words_ptr, program));
        raw
    }

    pub(crate) fn clear(&mut self) {
        for set in &mut self.sets {
            for way in set.iter_mut() {
                *way = None;
            }
        }
    }
}

pub(crate) struct Programs {
    pub(crate) pipelines: Arc<Pipelines>,
    /// Whether a compute program has a raw form.
    has_raw: Box<dyn Fn(u64) -> bool + Send + Sync>,
    describe: Describe,
    /// Optional lock-free pointer probe (e.g. `device::described_ptr`) avoiding `Arc<[u8]>` clone on hot lookups.
    describe_ptr: Option<fn(usize) -> Option<usize>>,
    by_object: Box<[Shard]>,
    /// Draws wait this long for a pipeline that is not made yet; then they are left out.
    wait: Duration,
    /// The list of what is drawn with, for the next start.
    drawn: Option<Drawn>,
    pub(crate) counts: Counts,
    failed: Mutex<Vec<String>>,
}

#[derive(Default)]
pub(crate) struct Counts {
    objects: AtomicU64,
    /// Objects nobody described, or whose description says something new.
    unknown: AtomicU64,
    /// Draws and dispatches left out because their pipeline was not there yet, and because there never will be one.
    pub(crate) late: AtomicU64,
    pub(crate) without: AtomicU64,
    waited_us: AtomicU64,
    /// Threads whose draw waits now.
    standing: AtomicU64,
}

impl Program {
    /// Its programs' hashes: compute, vertex, pixel.
    pub(super) fn hashes(&self) -> [Option<u64>; 3] {
        [self.of.compute, self.of.vertex, self.of.pixel]
    }

    /// Raw data pointer of the engine's description words for ABA-safe per-recorder cache validation
    /// against [`super::device::described_ptr`] (wired by Wave 7B `recorder.rs`).
    #[allow(dead_code)]
    #[inline]
    pub(crate) fn words_ptr(&self) -> usize {
        Arc::as_ptr(&self.words) as *const u8 as usize
    }

    /// Its programs' hashes, for people.
    pub(crate) fn names(&self) -> String {
        let of = &self.of;
        let mut names: Vec<String> = Vec::new();
        for (stage, hash) in [("cs", of.compute), ("ms", of.mesh), ("vs", of.vertex), ("ps", of.pixel)] {
            names.extend(hash.map(|h| format!("{stage}={h:016x}")));
        }
        names.join(" ")
    }
}

impl Programs {
    pub(crate) fn new(pipelines: impl Into<Arc<Pipelines>>, describe: Describe, wait: Duration) -> Programs {
        Programs {
            pipelines: pipelines.into(),
            has_raw: Box::new(|_| false),
            describe,
            describe_ptr: None,
            by_object: (0..SETS).map(|_| Shard::default()).collect(),
            wait,
            drawn: None,
            counts: Counts::default(),
            failed: Mutex::default(),
        }
    }

    /// Attaches a lock-free raw words-pointer probe (`device::described_ptr`) to skip `Arc<[u8]>` clones
    /// on cache hits and enable Wave 7B per-recorder pipeline caching (`recorder.rs`).
    #[allow(dead_code)]
    pub(crate) fn with_describe_ptr(self, describe_ptr: fn(usize) -> Option<usize>) -> Programs {
        Programs { describe_ptr: Some(describe_ptr), ..self }
    }

    /// Fast raw pointer probe of `object`'s current description without cloning `Arc<[u8]>` or locking `by_object`.
    #[allow(dead_code)]
    #[inline]
    pub(crate) fn words_ptr_of(&self, object: usize) -> Option<usize> {
        self.describe_ptr?(object)
    }

    /// With the raw forms of `pack`.
    pub(crate) fn with_raw_of(self, pack: Arc<super::pack::Pack>) -> Programs {
        Programs { has_raw: Box::new(move |hash| pack.has_raw(hash, super::desc::Stage::Compute)), ..self }
    }

    /// Writes down from now on what is drawn with.
    pub(crate) fn noted_in(self, drawn: Option<Drawn>) -> Programs {
        Programs { drawn, ..self }
    }

    /// Makes what was drawn with in earlier runs, the first of `before` first, and leaves room for what is new. (Behind what a draw waits for.)
    pub(crate) fn ahead(&self, before: &[Wanted]) {
        before.iter().take(self.pipelines.most() * 3 / 4).for_each(|(of, quad)| drop(self.pipelines.prepare(of, *quad)));
    }

    /// Makes what runs usually draw with ([`super::usual`]), as far as the room of [`Self::ahead`] goes, behind the `before` of this PC's own runs.
    /// How many that are.
    pub(crate) fn usual(&self, lists: &[std::path::PathBuf], before: &[Wanted]) -> usize {
        let room = (self.pipelines.most() * 3 / 4).saturating_sub(before.len());
        let mut all = super::usual::wanted(lists, before);
        // (One that is not on disk would be compiled beside the game. That is for the step before play.)
        all.retain(|(of, quad)| self.pipelines.missing(of, *quad).is_ok_and(|(what, _)| what == super::pipelines::Missing::Nothing));
        all.truncate(room);
        all.iter().for_each(|(of, quad)| drop(self.pipelines.prepare(of, *quad)));
        all.len()
    }

    /// Has the driver compile what is in this PC's own list ([`super::met`]) and not kept yet in parallel across
    /// background workers (including `quad = true` fading variants for newly compiled graphics pipelines unless
    /// `DARNER_PC_RENDER_KEEP_QUAD=0`). How many pipelines were compiled.
    pub(crate) fn keep(&self, list: &Path) -> usize {
        let all = created::pipelines(list).unwrap_or_default();
        let with_quad = !std::env::var("DARNER_PC_RENDER_KEEP_QUAD").is_ok_and(|v| v.trim() == "0");
        self.pipelines.keep_batch(&all, with_quad)
    }

    /// A turn of the pipelines is over ([`Pipelines::turn`]). Now and then it is written down what was drawn with lately.
    ///
    /// # Safety
    /// As there.
    pub(crate) unsafe fn turn(&self, through: &dyn Fn(Instant) -> bool) {
        // SAFETY: the caller's.
        let now = unsafe { self.pipelines.turn(through) };
        if now.is_multiple_of(LATELY)
            && let Some(d) = &self.drawn
        {
            d.lately(&self.pipelines.wanted_since(now - LATELY));
        }
    }

    fn note(&self, of: &Pipeline, quad: bool, words: &[u8]) {
        if let Some(d) = &self.drawn {
            d.note(of, quad, words);
        }
    }

    /// What an API object of the engine's draws with. `None`: nobody knows it.
    pub(crate) fn of(&self, object: usize) -> Option<Arc<Program>> {
        let shard = &self.by_object[object_set(object)].0;
        // Fast path when `device::described_ptr` is attached: verify identity without cloning `Arc<[u8]>`.
        if let Some(ptr_fn) = self.describe_ptr {
            let words_ptr = ptr_fn(object)?;
            if let Some((w, p)) = shard.read().unwrap_or_else(|e| e.into_inner()).get(&object)
                && (Arc::as_ptr(w) as *const u8 as usize) == words_ptr
            {
                return p.clone();
            }
        }
        let words = (self.describe)(object)?;
        if let Some((w, p)) = shard.read().unwrap_or_else(|e| e.into_inner()).get(&object)
            && Arc::ptr_eq(w, &words)
        {
            return p.clone();
        }
        let program = match created::pipeline(&words) {
            Ok(of) => {
                let whole = self.pipelines.get(&of, false);
                self.note(&of, false, &words);
                // (Wave 8: raw reflection pipelines are compiled lazily inside `ready()` ONLY when `rr::raw()` is on,
                // avoiding wasted `NOW`-priority live compiles of unused NVIDIA-only `raw_rays` shaders on AMD.)
                let has_raw = of.compute.is_some_and(|hash| (self.has_raw)(hash));
                let (samples, sample_mask) = of.graphics.as_ref().map_or((1, 1), |g| (g.samples.Count.max(1), g.sample_mask));
                self.counts.objects.fetch_add(1, Relaxed);
                let light = light::part_of(&of);
                let (parts, whose) = (parts::of(of.compute, crate::settings::output().map(|(w, h)| [w, h])), parts::whose(of.compute));
                Some(Arc::new(Program {
                    light,
                    role: super::recorder::estimate::role_of(&of),
                    of,
                    words: words.clone(),
                    whole,
                    quad: OnceLock::new(),
                    has_raw,
                    raw: OnceLock::new(),
                    samples,
                    sample_mask,
                    parts,
                    whose,
                }))
            }
            Err(why) => {
                self.counts.unknown.fetch_add(1, Relaxed);
                self.say(&format!("a pipeline's description: {why}"));
                None
            }
        };
        shard.write().unwrap_or_else(|e| e.into_inner()).insert(object, (words, program.clone()));
        program
    }

    /// The pipeline to draw with now. `None`: not yet, or never (counted), or the player wants none of it.
    pub(crate) fn ready<'a>(&self, p: &'a Program, quad: bool) -> Option<&'a Arc<Made>> {
        if light::left_out(p.light) {
            return None;
        }
        // (Until it is made, and if it never is, the usual one goes on.)
        if p.has_raw && super::rr::raw() {
            let raw = p.raw.get_or_init(|| self.pipelines.get(&raw_form(&p.of), false));
            if self.pipelines.want(raw) {
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| tracing::info!("Ray Reconstruction: the programs behind the reflections run in their raw forms"));
                return Some(raw);
            }
            if raw.failed().is_none() {
                // (Its state may have gone while nobody wanted it.)
                self.pipelines.request_again(raw, &raw_form(&p.of), false);
            }
        }
        let with_mask = || {
            self.note(&p.of, true, &p.words);
            self.pipelines.get(&p.of, true)
        };
        let made = if quad { p.quad.get_or_init(with_mask) } else { &p.whole };
        if self.pipelines.want(made) {
            return Some(made);
        }
        if let Some(why) = made.failed() {
            self.counts.without.fetch_add(1, Relaxed);
            self.say(why);
            return None;
        }
        // (It may only have been asked for ahead of its time, or its state went because nobody wanted it for long: now it is wanted.)
        self.pipelines.request_again(made, &p.of, quad);
        let began = Instant::now();
        self.counts.standing.fetch_add(1, Relaxed);
        let there = !self.wait.is_zero() && made.wait(self.wait).is_some();
        self.counts.standing.fetch_sub(1, Relaxed);
        self.counts.waited_us.fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        slow::spent(On::Programs, began.elapsed());
        if !there {
            // (Whoever asks only once would else never hear why.)
            made.failed().inspect(|why| self.say(why));
            self.counts.late.fetch_add(1, Relaxed);
        }
        there.then_some(made)
    }

    fn say(&self, why: &str) {
        let mut f = self.failed.lock().unwrap_or_else(|e| e.into_inner());
        if f.len() < 40 && !f.iter().any(|w| w == why) {
            tracing::warn!(why, "PC renderer: a pipeline that will not draw");
            f.push(why.to_owned());
        }
    }

    pub(crate) fn waiting(&self) -> u64 {
        self.pipelines.stats().waiting
    }

    /// How draws wait, for the player ([`crate::panels::building`]).
    pub(super) fn waits(&self) -> crate::panels::building::Counts {
        let s = self.pipelines.stats();
        let [standing, waited] = [&self.counts.standing, &self.counts.waited_us].map(|n| n.load(Relaxed));
        crate::panels::building::Counts { standing, waited, compiled: s.made.saturating_sub(s.from_disk), loaded: s.from_disk }
    }

    /// Draws left out until their pipeline was there, and pipelines made.
    pub(super) fn late(&self) -> u64 {
        self.counts.late.load(Relaxed)
    }

    pub(super) fn made(&self) -> u64 {
        self.pipelines.stats().made
    }

    pub(crate) fn line(&self) -> String {
        let (c, s) = (&self.counts, self.pipelines.stats());
        let n = |v: &AtomicU64| v.load(Relaxed);
        format!(
            "pipelines: {} objects of the engine's ({} not understood), {} made in {:.0} ms of threads (longest {:.0} ms), {} of them from disk in {:.0} ms ({} of these compiled again), {} gone again ({} \
             may stay), {} waiting, {} failed; \
             {} draws left out until theirs is there, {} for good; waited {} ms; {} root signatures; {}; {} drawn with so far, in all runs",
            n(&c.objects),
            n(&c.unknown),
            s.made,
            s.milliseconds,
            s.longest_milliseconds,
            s.from_disk,
            s.from_disk_milliseconds,
            s.compiled_again,
            s.gone,
            self.pipelines.most(),
            s.waiting,
            s.failed,
            n(&c.late),
            n(&c.without),
            n(&c.waited_us) / 1000,
            s.signatures,
            self.pipelines.kept(),
            self.drawn.as_ref().map_or(0, Drawn::len)
        )
    }
}

#[cfg(test)]
mod wave7a_programs_tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;
    use crate::render::pack::tests::pack as test_pack;
    use crate::render::testgpu::Gpu;

    #[test]
    fn with_describe_ptr_skips_arc_clone_on_cached_hit_and_detects_reuse() {
        let Some(gpu) = Gpu::get() else { return };
        let pack = Arc::new(test_pack("wave7a_programs", &[]));
        let pipelines = Arc::new(Pipelines::new(&gpu.device, pack, 1).unwrap());
        // Track how many times the Arc-cloning `describe` callback fires.
        static CLONES: AtomicUsize = AtomicUsize::new(0);
        static WORDS_SLOT: Mutex<Option<Arc<[u8]>>> = Mutex::new(None);
        fn probe(object: usize) -> Option<usize> {
            if object != 0x1000 {
                return None;
            }
            WORDS_SLOT.lock().unwrap().as_ref().map(|w| Arc::as_ptr(w) as *const u8 as usize)
        }
        let describe: Describe = Box::new(|object| {
            if object != 0x1000 {
                return None;
            }
            CLONES.fetch_add(1, Relaxed);
            WORDS_SLOT.lock().unwrap().clone()
        });
        let programs = Programs::new(pipelines, describe, Duration::ZERO).with_describe_ptr(probe);
        // Install an invalid/minimal description so `of()` caches `(words, None)` in `by_object` without needing a pack shader.
        let first: Arc<[u8]> = vec![0xAAu8; 16].into();
        let first_ptr = Arc::as_ptr(&first) as *const u8 as usize;
        *WORDS_SLOT.lock().unwrap() = Some(first.clone());
        CLONES.store(0, Relaxed);
        assert_eq!(programs.words_ptr_of(0x1000), Some(first_ptr));
        assert_eq!(programs.words_ptr_of(0x2000), None);
        // First lookup populates `by_object` (calls `describe` once).
        assert!(programs.of(0x1000).is_none());
        assert_eq!(CLONES.load(Relaxed), 1);
        // Repeated lookups hit the lock-free `describe_ptr` fast path with ZERO `describe` Arc clones!
        for _ in 0..8 {
            assert!(programs.of(0x1000).is_none());
        }
        assert_eq!(CLONES.load(Relaxed), 1, "describe_ptr hit must avoid cloning Arc<[u8]>");
        // Replacing the object's words at the same address (`object = 0x1000`) changes `words_ptr` and invalidates cleanly!
        let second: Arc<[u8]> = vec![0xBBu8; 16].into();
        let second_ptr = Arc::as_ptr(&second) as *const u8 as usize;
        assert_ne!(first_ptr, second_ptr);
        *WORDS_SLOT.lock().unwrap() = Some(second.clone());
        assert_eq!(programs.words_ptr_of(0x1000), Some(second_ptr));
        assert!(programs.of(0x1000).is_none());
        assert_eq!(CLONES.load(Relaxed), 2, "object address reuse with new words_ptr must re-parse");
        // Clear static Arc so test leaves no leaked state.
        *WORDS_SLOT.lock().unwrap() = None;
        assert!(gpu.complaints().is_empty());
    }

    #[test]
    fn raw_reflection_pipeline_is_not_compiled_when_rr_raw_is_off() {
        let Some(gpu) = Gpu::get() else { return };
        let pack = Arc::new(test_pack("wave8_lazy_raw", &[]));
        let pipelines = Arc::new(Pipelines::new(&gpu.device, pack, 0).unwrap());
        let cs_hash = 0x03e3_e267_83a5_799bu64;
        let mut cs_words = vec![1u8, 5u8];
        cs_words.extend(cs_hash.to_le_bytes());
        cs_words.push(0u8);
        let words: Arc<[u8]> = cs_words.into();
        let words_for_cb = words.clone();
        let mut programs = Programs::new(pipelines.clone(), Box::new(move |obj| (obj == 0x2000).then(|| words_for_cb.clone())), Duration::ZERO);
        // Simulate `render.raw.pack` having a raw form for `cs_hash` while `rr::raw()` is OFF (AMD / non-RR).
        programs.has_raw = Box::new(move |h| h == cs_hash);
        assert!(!super::super::rr::raw(), "rr::raw() must default to false in test");
        let prog = programs.of(0x2000).expect("parsed compute program");
        assert!(prog.has_raw, "program must record that raw form exists");
        assert!(prog.raw.get().is_none(), "raw pipeline must remain uninitialized while rr::raw() is off");
        // Calling `ready()` while `rr::raw()` is off must NOT trigger compilation of `raw_form(&of)`.
        let _ = programs.ready(&prog, false);
        assert!(prog.raw.get().is_none(), "raw pipeline must NOT be queued when rr::raw() is off");
        assert!(gpu.complaints().is_empty());
    }

    #[test]
    fn wave26_sharded_lookup_and_recent_mru_aba_validation() {
        let Some(gpu) = Gpu::get() else { return };
        let pack = Arc::new(test_pack("wave26_recent", &[]));
        let pipelines = Arc::new(Pipelines::new(&gpu.device, pack, 0).unwrap());
        let mut cs_words = vec![1u8, 5u8];
        cs_words.extend(0x1111_2222_3333_4444u64.to_le_bytes());
        cs_words.push(0u8);
        let words: Arc<[u8]> = cs_words.into();
        let w_cb = words.clone();
        let programs = Programs::new(pipelines, Box::new(move |_| Some(w_cb.clone())), Duration::ZERO);

        // Verify 8-way shard spread across objects and bounded 8-way MRU replacement + ABA pointer validation.
        let mut hit_shards = [false; SETS];
        for i in 0..64usize {
            hit_shards[object_set(0x10000 + i * 0x40)] = true;
        }
        assert!(hit_shards.iter().all(|&b| b), "object_set must distribute across all 8 shards");

        let p1 = programs.of(0x3000).expect("program 1");
        let p2 = programs.of(0x3040).expect("program 2");
        let ptr1 = p1.words_ptr();
        let ptr2 = p2.words_ptr();
        let mut recent = Recent::new();
        assert!(recent.get(0x3000, ptr1).is_none());
        let raw1 = recent.insert(0x3000, ptr1, p1.clone());
        assert_eq!(recent.get(0x3000, ptr1), Some(raw1));
        assert!(recent.get(0x3000, ptr1 + 1).is_none(), "ABA mismatch on words_ptr must miss");
        // Replace same object with new words_ptr in-place.
        let raw2 = recent.insert(0x3000, ptr2 + 8, p2);
        assert_eq!(recent.get(0x3000, ptr2 + 8), Some(raw2));
        assert!(recent.get(0x3000, ptr1).is_none());
        recent.clear();
        assert!(recent.get(0x3000, ptr2 + 8).is_none());
        assert!(gpu.complaints().is_empty());
    }
}
