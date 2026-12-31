//! Puts the renderer together and in the engine's place (`docs/PC_RENDER.md`, "Switches").
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY};

use super::ahead::{self, Drawn, Wanted};
use super::broken::Broken;
use super::card;
use super::compiled::{self, Compiled, Name};
use super::created;
use super::desc::Pipeline;
use super::device::{self, Device, Parts};
use super::driver;
use super::engine::Engine;
use super::files::Files;
use super::frames;
use super::handles;
use super::hooks;
use super::met::Met;
use super::objects::Objects;
use super::pace::Pace;
use super::pack::Pack;
use super::pipelines::{Pipelines, kept_here};
use super::prepare;
use super::programs::Programs;
use super::recorder::Renderer;
use super::sampler_places;
use super::screen::{Asked, Screen};
use super::space::Space;
use super::submit::Submission;
use super::textures::Textures;
use super::views::{Views, Writer};
use crate::panels::building;
use crate::system::window;

/// The buffer of the tables' words: one for every persistent view, twice, and what draws of [`super::space`]'s frames in flight need besides.
/// Wave 31: doubled from `64 MiB` (`949` 64-KiB pieces = `237/frame` across 4 frames, which overflowed `161,361` times at `349 pieces/frame`
/// during heavy explosions/combat) to `128 MiB` (`1,973` pieces = `493/frame`, +41% headroom above peak combat draws).
const TABLES: u64 = 128 << 20;
/// Stock recording thread count of the retail title (`engine/threads.rs`).
const STOCK_RECORDING_THREADS: usize = 5;
/// How long a draw waits for its pipeline before it is left out.
const WAIT: Duration = Duration::from_secs(5);
/// A turn of the pipelines ([`Pipelines::turn`]).
const TURN: Duration = Duration::from_secs(1);
/// When the driver compiled so many again that it had finished, it has lost some `.parc` entries.
const LOST: u64 = 12;

/// Scales background PSO creation workers (`(cores - 2).clamp(8, 14)` -> `14` on 16-thread Ryzen 7 7800X3D;
/// override via `DARNER_PC_PIPELINE_THREADS`) so boot `pc-ahead` prewarm saturates multi-core CPUs.
fn pipeline_threads_for(cores: usize, asked: Option<&str>) -> usize {
    if let Some(n) = asked.and_then(|v| v.trim().parse::<usize>().ok()).filter(|&n| (1..=32).contains(&n)) {
        return n;
    }
    cores.saturating_sub(2).clamp(8, 14)
}

fn pipeline_threads() -> usize {
    let cores = std::thread::available_parallelism().map_or(8, usize::from);
    pipeline_threads_for(cores, std::env::var("DARNER_PC_PIPELINE_THREADS").ok().as_deref())
}

/// Scales whole-texture tile swizzle/layout workers (`4` on `>= 12`-thread CPUs like 7800X3D, `2` below;
/// override via `DARNER_PC_LOAD_THREADS`) so bursts of loaded assets never overflow `STAGED` onto game threads.
fn load_threads_for(cores: usize, asked: Option<&str>) -> usize {
    if let Some(n) = asked.and_then(|v| v.trim().parse::<usize>().ok()).filter(|&n| (1..=16).contains(&n)) {
        return n;
    }
    if cores >= 12 { 4 } else { 2 }
}

fn load_threads() -> usize {
    let cores = std::thread::available_parallelism().map_or(8, usize::from);
    load_threads_for(cores, std::env::var("DARNER_PC_LOAD_THREADS").ok().as_deref())
}

/// Determines whether the title will actually dispatch onto `D3D12_COMMAND_LIST_TYPE_COMPUTE` queues (`queue[1..=4]`),
/// honoring `settings.ini` (`async_compute_enabled = off`), `DARNER_ASYNC_COMPUTE`, and `DARNER_SUBRENDER_WORKERS > 5`.
fn title_async_compute_for(async_bisect: bool, async_env: Option<&str>, workers_env: Option<&str>, setting_val: Option<f64>) -> bool {
    if setting_val == Some(0.0) || !async_bisect {
        return false;
    }
    if async_env.is_some_and(|v| !v.trim().is_empty()) {
        return true;
    }
    let extra_workers = workers_env.and_then(|v| v.trim().parse::<usize>().ok()).is_some_and(|n| n > STOCK_RECORDING_THREADS);
    !extra_workers
}

fn detect_title_async_compute() -> bool {
    let setting_val = darner_game::settings::SETTINGS
        .iter()
        .find(|s| s.key == "async_compute_enabled")
        .and_then(|s| crate::settings::wanted(s.target));
    title_async_compute_for(
        super::bisect::async_compute(),
        std::env::var("DARNER_ASYNC_COMPUTE").ok().as_deref(),
        std::env::var("DARNER_SUBRENDER_WORKERS").ok().as_deref(),
        setting_val,
    )
}

/// Compute pipelines are compiled asynchronously as soon as the engine creates them, behind foreground draws.
/// `DARNER_PC_RENDER_COMPUTE_AHEAD=0`: wait until first dispatch. (Macko/hustler-amd Beta 5 / grumpyOrange, GPL-3.0-or-later.)
fn compute_ahead() -> bool {
    std::env::var("DARNER_PC_RENDER_COMPUTE_AHEAD").map_or(true, |v| v.trim() != "0")
}

/// Wave 8: Brand-new mid-play graphics/mesh pipelines absent from `render.pipelines` + `created.bin` are compiled
/// asynchronously as soon as `device::pipeline()` creates them, eliminating 311–1,407 ms first-draw freezes and
/// parallelizing burst creations across the background worker pool. `DARNER_PC_RENDER_GRAPHICS_AHEAD=0`: opt-out.
fn graphics_ahead_enabled() -> bool {
    std::env::var("DARNER_PC_RENDER_GRAPHICS_AHEAD").map_or(true, |v| v.trim() != "0")
}

/// Safety cap on unique unheard graphics pipelines queued asynchronously in one session (normal sessions see 6–81).
const MAX_UNHEARD_AHEAD: usize = 512;

/// O(1) filter + deduplicator that triggers background `Pipelines::prepare` ONLY for brand-new mid-play graphics/mesh
/// pipelines not already present in the precompiled lists (`render.pipelines` + `created.bin`).
struct GraphicsAhead {
    known: OnceLock<HashSet<Name>>,
    queued: Mutex<HashSet<Name>>,
    cap: usize,
}

impl GraphicsAhead {
    fn new(cap: usize) -> Self {
        Self { known: OnceLock::new(), queued: Mutex::default(), cap }
    }

    fn set_known(&self, names: HashSet<Name>) {
        let _ = self.known.set(names);
    }

    fn consider(&self, words: &[u8], enqueue: impl FnOnce(&Pipeline)) -> bool {
        let Some(known) = self.known.get() else { return false };
        let Ok(of) = created::pipeline(words) else { return false };
        if of.graphics.is_none() {
            return false;
        }
        let name = ahead::name_of(&of, false);
        if known.contains(&name) {
            return false;
        }
        let mut queued = self.queued.lock().unwrap_or_else(|e| e.into_inner());
        if queued.len() >= self.cap || !queued.insert(name) {
            return false;
        }
        drop(queued);
        enqueue(&of);
        true
    }
}

fn load_known_names(lists: &[PathBuf]) -> HashSet<Name> {
    let mut names = HashSet::new();
    for list in lists.iter().filter(|l| l.is_file()) {
        if let Ok(all) = created::pipelines(list) {
            names.extend(all.iter().map(|p| ahead::name_of(p, false)));
        }
    }
    names
}

/// Where this renderer finds its things.
#[derive(Clone)]
pub struct Places {
    /// The pack with the PC programs ([`super::pack`]). Beside it, with the ending `pipelines`, lies the list of the engine's pipelines.
    pub programs: PathBuf,
    /// The folder for what is kept of pipelines from run to run.
    pub pipelines: PathBuf,
}

/// The folder for what is kept of pipelines (`DARNER_PC_RENDER_KEEP=0`: nothing is).
pub(super) fn folder(places: &Places) -> Option<PathBuf> {
    let kept = !std::env::var("DARNER_PC_RENDER_KEEP").is_ok_and(|v| v.trim() == "0");
    kept.then(|| places.pipelines.join("pc"))
}

/// The lists of the engine's pipelines: what it was seen to create anywhere, a file beside the pack; what else it created on this PC ([`met`]), also
/// with the renderer before this one. (A few are created only where the game needs them, so no single run knows them all.)
pub(super) fn known(places: &Places) -> Vec<PathBuf> {
    vec![places.programs.with_extension("pipelines"), prepare::own_list(places), places.pipelines.join("created-pipelines.bin")]
}

/// What the driver made of pipelines in earlier runs, and what those drew with. Without a folder, or if somebody else is at its files, the renderer
/// does without: all is compiled at its first use.
pub(super) fn kept(device: &ID3D12Device, queue: &ID3D12CommandQueue, folder: Option<&Path>) -> (Option<Compiled>, Option<Drawn>, Vec<Wanted>) {
    let Some(folder) = folder else { return (None, None, Vec::new()) };
    let say = |why: String| tracing::warn!(why, "PC renderer: pipelines are not kept");
    let compiled = compiled::card(device).and_then(|head| Compiled::open(folder, head));
    let compiled = compiled.and_then(|all| sampler_places::hold(device, queue, folder).map(|()| all)).map_err(say).ok();
    if compiled.is_some() {
        let own = driver::with_its_own(device);
        tracing::info!("PC renderer: compiled pipelines are kept in {}; what Windows and the driver keep of them {own}", folder.display());
    }
    match Drawn::open(folder) {
        Ok((drawn, before)) => {
            if !before.is_empty()
                && let Some(c) = &compiled
            {
                c.read_ahead();
            }
            (compiled, Some(drawn), before)
        }
        Err(why) => {
            say(why);
            (compiled, None, Vec::new())
        }
    }
}

/// The pipelines this driver's compiler crashes on, as far as that is known. The log names them.
pub(super) fn broken(device: &ID3D12Device, folder: Option<&Path>) -> Option<Broken> {
    let broken = Broken::open(folder?, &compiled::card(device).ok()?);
    broken.say();
    Some(broken)
}

/// Replaces the engine's graphics functions. On an error the title must not be started: it would draw with half of each.
///
/// # Safety
/// `base` is where the build all of this is for is mapped, for good, and none of its code has run. Behind [`super::card`].
pub unsafe fn install(base: usize, places: &Places) -> Result<(), String> {
    let card::Card { device, graphics, .. } = card::get().ok_or("PC renderer: there is no device")?;
    let device = device.clone();
    let folder = folder(places);
    prepare::before_play(&device, places);
    let (compiled, drawn, before) = kept(&device, graphics, folder.as_deref());
    let pack = Arc::new(Pack::open(&places.programs)?.with_others(std::env::var_os("DARNER_PC_RENDER_SWAP").map(Into::into)).with_raw(&places.programs.with_file_name("render.raw.pack")));
    super::rr::raw_is_there(pack.any_raw());
    let title_async = detect_title_async_compute();
    super::layouts::set_title_async_compute(title_async);
    let pso_threads = pipeline_threads();
    let tex_load_threads = load_threads();
    tracing::info!(
        "PC renderer: targets and depth rest in {} (title async compute: {}, pipeline workers: {pso_threads}, texture load workers: {tex_load_threads})",
        if super::layouts::direct_home() { "DIRECT_QUEUE_COMMON" } else { "COMMON" },
        if title_async { "on" } else { "off" },
    );
    let most = std::env::var("DARNER_PC_RENDER_PIPELINES").ok().and_then(|v| v.trim().parse().ok()).unwrap_or_else(kept_here);
    let pipelines = Arc::new(Pipelines::with(&device, pack.clone(), pso_threads, compiled)?.at_most(most).without(broken(&device, folder.as_deref())));
    let space = Arc::new(Space::new(&device)?);
    let textures = Arc::new(Textures::new(&device)?);
    let tables = Arc::new(space.near(TABLES)?);
    let files = Files::new(&device)?;
    let views = Views::new(&device, space.clone(), textures.clone(), tables, files.clone())?;
    // A draw waits for its pipeline. What is left out may never come again: the engine fills tables its lighting divides by once, while it
    // starts, and draws into atlases when something appears.
    let wait = if std::env::var("DARNER_PC_RENDER_WAIT").is_ok_and(|v| v.trim() == "0") { Duration::ZERO } else { WAIT };
    let programs = Programs::new(pipelines.clone(), Box::new(device::described), wait)
        .with_describe_ptr(device::described_ptr)
        .noted_in(drawn)
        .with_raw_of(pack.clone());
    super::clock::start(&device);
    {
        let (space, views) = (space.clone(), views.clone());
        super::crash::ask(Box::new(move |va| match (views.beside(va), space.what_is(va)) {
            (Some(v), Some(s)) => Some(format!("{v}; {s}")),
            (a, b) => a.or(b),
        }));
    }
    let lists = Arc::new(Submission::new(&device, graphics.clone(), space.mapper().clone())?);
    let screen = Arc::new(Screen::new(&device, lists.queue(0).clone(), textures.clone(), Box::new(Asked), |_| window::handle(), crate::panels::over)?);
    // SAFETY: the caller's.
    let engine = unsafe { Engine::at(base) };
    let met = Arc::new(Met::new(pack));
    let gfx_ahead_state = graphics_ahead_enabled().then(|| Arc::new(GraphicsAhead::new(MAX_UNHEARD_AHEAD)));
    let made: &'static Device = Box::leak(
        Device::new(Parts {
            objects: Objects::new(lists.clone(), screen.clone(), base),
            writer: Writer::new(views.clone(), engine.views),
            files: files.clone(),
            hears: views.clone(),
            met: met.clone(),
            // SAFETY: as above.
            memory: unsafe { crate::system::allocator(base) },
            pace: Pace::new(frames::most, frames::begins),
            ahead: compute_ahead().then(|| -> Box<dyn Fn(&Pipeline) + Send + Sync> {
                let pipelines = pipelines.clone();
                Box::new(move |of| {
                    if pipelines.known_in_pack(of) {
                        drop(pipelines.prepare(of, false));
                    }
                })
            }),
        })
        .with_graphics_ahead(gfx_ahead_state.clone().map(|state| -> Box<dyn Fn(&[u8]) + Send + Sync> {
            Box::new(move |words| {
                state.consider(words, |of| {
                    if pipelines.known_in_pack(of) {
                        drop(pipelines.prepare(of, false));
                    }
                });
            })
        })),
    );
    super::libraries::device_is(made.address());
    let r = Arc::new(Renderer::new(&device, engine, space, textures, views.clone(), programs, lists.clone())?);
    let thread = |name: String, f: Box<dyn FnOnce() + Send>| {
        let rank = rank(&name, std::env::var("DARNER_PC_RANKS").ok().as_deref());
        let f = move || {
            if rank != 0 {
                // SAFETY: this thread's own priority.
                let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY(rank)) };
            }
            f();
        };
        std::thread::Builder::new().name(name).spawn(f).map(drop).map_err(|e| format!("PC renderer: a thread: {e}"))
    };
    {
        let f = files.clone();
        thread("pc-files".into(), Box::new(move || f.work()))?;
    }
    for i in 0..tex_load_threads {
        let f = files.clone();
        thread(format!("pc-loads-{i}"), Box::new(move || f.work_loads()))?;
    }
    // (The functions in place of its streaming name textures by handles, and write views of them without the device.)
    if !handles::answer(files, Writer::new(views, r.engine.views)) {
        return Err("PC renderer: it is there already".into());
    }
    if let Some(folder) = folder {
        let known = known(places);
        thread("pc-met".into(), Box::new(move || met.work(&folder, &known)))?;
    }
    {
        let l = lists.clone();
        thread("pc-landed".into(), Box::new(move || l.work()))?;
        let l = lists.clone();
        thread("pc-lists".into(), Box::new(move || l.make_ready()))?;
    }
    {
        let (r, mapper) = (r.clone(), r.space.mapper().clone());
        thread("pc-memory".into(), Box::new(move || r.space.work()))?;
        thread("pc-mapping".into(), Box::new(move || mapper.work()))?;
    }
    {
        let (r, lists) = (r.clone(), lists.clone());
        let mut tell = std::env::var("DARNER_PC_RENDER_LEARN").is_ok_and(|v| v.trim() == "0").then(|| device.clone());
        // (AMD's driver stores finished ISA in `.parc` files of its own, and may evict or drop some.)
        let mut watched = (super::rays::maker(&device) == super::rays::AMD).then(|| places.clone());
        let turns = move || {
            let mut driver_last = None;
            for turn in 0u64.. {
                std::thread::sleep(TURN);
                if r.programs.pipelines.stats().compiled_again >= LOST
                    && let Some(places) = watched.take()
                {
                    prepare::look_again(&places);
                }
                if turn.is_multiple_of(5) {
                    driver::look(&mut driver_last);
                }
                if let Some(Err(why)) = tell.as_ref().map(driver::learnt_nothing) {
                    tracing::warn!(why, "PC renderer: the driver goes on learning");
                    tell = None;
                }
                // SAFETY: a draw has a pipeline in its list, or is through with it, within microseconds; or the title stands still for good.
                unsafe { r.programs.turn(&|when| lists.through(when)) };
            }
        };
        thread("pc-pipelines".into(), Box::new(turns))?;
    }
    {
        let r = r.clone();
        let build = blake3::Hash::from_hex(crate::title::BUILD).ok();
        // SAFETY: the engine's own time of its last frame, eight bytes at an address of eight's multiple, there as long as the program is. It is only
        // ever stored to and compared.
        let beats = build.and_then(|build| darner_loader::watchdog_heartbeat(base, &build)).map(|at| unsafe { &*(at as *const AtomicU64) });
        let turns = move || {
            let mut since = None;
            building::turns(&mut || {
                since = beats.and_then(|beats| alive(beats, r.programs.waiting(), since));
                r.programs.waits()
            })
        };
        thread("pc-alive".into(), Box::new(turns))?;
    }
    {
        let (r, own, lists, gfx_ahead_state) = (r.clone(), prepare::own_list(places), known(places), gfx_ahead_state);
        let ahead = move || {
            r.programs.ahead(&before);
            if let Some(state) = gfx_ahead_state {
                let known_names = load_known_names(&lists);
                let count = known_names.len();
                state.set_known(known_names);
                tracing::info!("PC renderer: mid-play unheard graphics pipeline precompile active ({count} known pipelines indexed; DARNER_PC_RENDER_GRAPHICS_AHEAD=0: off)");
            }
            // Drop below game worker priority before secondary background PSO scanning/keeping so active gameplay never loses a Zen 4 core.
            let mut lowered = false;
            let mut yield_to_world = || {
                if !lowered && frames::world_drawn() {
                    // SAFETY: lowers this background helper thread's own scheduling priority (`THREAD_PRIORITY_BELOW_NORMAL = -1`).
                    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY(-1)) };
                    lowered = true;
                }
            };
            yield_to_world();
            let began = Instant::now();
            let usual = r.programs.usual(&lists, &before);
            let took = began.elapsed().as_secs_f64() * 1000.0;
            tracing::info!("PC renderer: made ahead: of {} pipelines this PC drew with, and {usual} more that runs usually draw with ({took:.0} ms)", before.len());
            yield_to_world();
            match driver::wake(&device) {
                Ok(took) => tracing::info!("PC renderer: the driver's compiler is awake after {:.0} ms", took.as_secs_f64() * 1000.0),
                Err(why) => tracing::warn!(why, "PC renderer: the driver's compiler was not woken"),
            }
            tracing::info!("PC renderer: the driver and Windows have open here: {}", driver::said(&driver::files()));
            if !lowered {
                // SAFETY: `keep(&own)` compiles newly met background PSOs that can run into gameplay; always run below normal priority.
                let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY(-1)) };
            }
            let new = r.programs.keep(&own);
            if new > 0 {
                tracing::info!("PC renderer: {new} pipelines the last runs met are compiled and kept");
            }
        };
        thread("pc-ahead".into(), Box::new(ahead))?;
    }
    super::looks::start().map_err(|e| format!("PC renderer: a thread: {e}"))?;
    // SAFETY: as above, and no code of the title runs yet.
    unsafe { hooks::install(base, r, lists, screen, made) }.map_err(|e| format!("PC renderer: {e}"))?;
    tracing::info!("PC renderer: it is in the engine's place");
    Ok(())
}

/// The engine ends itself when none of its frames got anywhere for 30 seconds. A draw waits for its pipeline, and where a world is entered for the
/// first time on a PC that has none of them yet, one frame waits for hundreds, half a minute and more. So the engine is told that it gets on for as long
/// as pipelines are being made; when none is, a frame that stands still ends it as before. Returns since when they are made without a pause.
fn alive(beats: &AtomicU64, waiting: u64, since: Option<Instant>) -> Option<Instant> {
    if waiting == 0 {
        if let Some(began) = since.filter(|s| s.elapsed() >= Duration::from_secs(10)) {
            tracing::info!("PC renderer: pipelines were being made for {:.0} s without a pause; they are there now", began.elapsed().as_secs_f64());
        }
        return None;
    }
    beats.fetch_add(1, Ordering::Relaxed);
    since.or_else(|| Some(Instant::now()))
}

/// How high a thread of ours stands (0: as any other's), by the beginning of its name. The engine's workers stand above the usual, so a thread of ours
/// that holds what one of them waits for may not get a processor until they all sleep (10 to 20 ms, starving the GPU).
/// `asked` (`DARNER_PC_RANKS`): overrides as `pc-mapping=2,pc-files=0`. (Ported from Macko/hustler-amd Beta 4, GPL-3.0-or-later.)
fn rank(name: &str, asked: Option<&str>) -> i32 {
    const OWN: &[(&str, i32)] = &[("pc-mapping", 15), ("pc-files", 2), ("pc-memory", 1), ("pc-loads", 1)];
    let asked = asked.into_iter().flat_map(|a| a.split(',')).filter_map(|a| a.split_once('=')).filter_map(|(n, r)| Some((n.trim(), r.trim().parse::<i32>().ok()?)));
    let known = |r: &i32| (-2..=2).contains(r) || *r == 15;
    asked.filter(|(n, r)| name.starts_with(n) && known(r)).map(|(_, r)| r).next_back().or_else(|| OWN.iter().find(|(n, _)| name.starts_with(n)).map(|&(_, r)| r)).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thread_stands_as_high_as_somebody_asks() {
        let asked = Some("pc-mapping=15, pc-loads=1,pc-files=3,pc-x,pc-loads-1=-1");
        assert_eq!(["pc-mapping", "pc-loads-0", "pc-loads-1", "pc-files", "pc-x"].map(|n| rank(n, asked)), [15, 1, -1, rank("pc-files", None), 0]);
    }

    #[test]
    fn the_engine_is_told_that_it_gets_on_only_while_pipelines_are_made() {
        let beats = AtomicU64::new(7);
        assert_eq!((alive(&beats, 0, None), beats.load(Ordering::Relaxed)), (None, 7));
        let since = alive(&beats, 3, None);
        assert_eq!((since.is_some(), beats.load(Ordering::Relaxed)), (true, 8));
        assert_eq!((alive(&beats, 1, since), beats.load(Ordering::Relaxed)), (since, 9));
        assert_eq!((alive(&beats, 0, since), beats.load(Ordering::Relaxed)), (None, 9));
    }

    #[test]
    fn graphics_ahead_filters_known_deduplicates_and_caps_unheard() {
        let make_gfx = |mesh_hash: u64, pixel_hash: u64| {
            let mut words = vec![2, 7];
            words.extend(mesh_hash.to_le_bytes());
            words.push(1);
            words.extend(pixel_hash.to_le_bytes());
            words.push(1);
            words
        };
        let make_compute = |cs_hash: u64| {
            let mut words = vec![1, 5];
            words.extend(cs_hash.to_le_bytes());
            words.push(0);
            words
        };
        let known_w = make_gfx(1, 2);
        let new1_w = make_gfx(10, 20);
        let new2_w = make_gfx(30, 40);
        let new3_w = make_gfx(50, 60);
        let cs_w = make_compute(99);

        let state = GraphicsAhead::new(2);
        let mut seen = 0usize;
        // Before known set is published: zero work.
        assert!(!state.consider(&new1_w, |_| seen += 1));
        assert_eq!(seen, 0);

        let known_p = created::pipeline(&known_w).unwrap();
        let mut set = HashSet::new();
        set.insert(ahead::name_of(&known_p, false));
        state.set_known(set);

        // Known boot pipeline is skipped in O(1); compute pipeline is skipped.
        assert!(!state.consider(&known_w, |_| seen += 1));
        assert!(!state.consider(&cs_w, |_| seen += 1));
        assert_eq!(seen, 0);

        // Unheard graphics pipeline enqueues once; duplicate is deduplicated.
        assert!(state.consider(&new1_w, |_| seen += 1));
        assert!(!state.consider(&new1_w, |_| seen += 1));
        assert_eq!(seen, 1);

        // Second unheard enqueues; third hits the cap=2 safety rail.
        assert!(state.consider(&new2_w, |_| seen += 1));
        assert!(!state.consider(&new3_w, |_| seen += 1));
        assert_eq!(seen, 2);
    }

    #[test]
    fn worker_scaling_and_title_async_compute_detection_match_7800x3d_and_settings() {
        // 7800X3D (16 logical threads) -> 14 PSO workers, 4 texture layout workers.
        assert_eq!(pipeline_threads_for(16, None), 14);
        assert_eq!(pipeline_threads_for(8, None), 8);
        assert_eq!(pipeline_threads_for(32, None), 14);
        assert_eq!(pipeline_threads_for(16, Some("10")), 10);
        assert_eq!(load_threads_for(16, None), 4);
        assert_eq!(load_threads_for(12, None), 4);
        assert_eq!(load_threads_for(8, None), 2);
        assert_eq!(load_threads_for(16, Some("6")), 6);

        // `settings.ini` `async_compute_enabled = off` (Some(0.0)) disables title async compute -> unlocks DIRECT_QUEUE_COMMON!
        assert!(!title_async_compute_for(true, None, None, Some(0.0)));
        // `DARNER_SUBRENDER_WORKERS=8` without explicit `DARNER_ASYNC_COMPUTE=1` disables title async compute -> unlocks DIRECT_QUEUE_COMMON!
        assert!(!title_async_compute_for(true, None, Some("8"), None));
        // Stock 5 threads with `async_compute_enabled` on/unset keeps title async compute active.
        assert!(title_async_compute_for(true, None, None, None));
        assert!(title_async_compute_for(true, None, Some("5"), Some(1.0)));
        assert!(title_async_compute_for(true, Some("1"), Some("8"), Some(1.0)));
        assert!(!title_async_compute_for(false, Some("0"), None, Some(1.0)));
    }
}
