//! The window shown while a start preloads the shaders (`preload::start`): what step it is
//! at, how far, about how long it still takes, and two buttons: play now (the preload stops,
//! what it made is kept, and the next preload goes on from there) or quit (nothing starts).
//! A box, "Start the game when the preload is done", is checked by default (the window closes
//! when the preload ends and the game starts, as before); unchecked, the window stays at 100 %
//! saying "Done" until Play now or Quit. The choice is kept for this run only, as the presets are.
//!
//! The work is `darner preload <exe> <scope> --record` in a process of its own, as before;
//! this reads the lines it prints (they still go to the console too, when there is one) and
//! shows them as a bar. The preload has two steps (`preload.rs`): the shaders translated into
//! the shader cache, then the pipelines made in processes of their own.
//!
//! The window says what the preload is doing as well as how far: the time in the step, and a
//! note when the count of pipelines has stood still for a minute (a large pipeline, not a
//! hang: the preload's own watchdog ends a process that says nothing for three). The
//! preload's lines, printed and logged, are also written to
//! `<Darner folder>\logs\darner-preload-<time>-<pid>.log`, which a player can attach to a report.
//!
//! Drawn by hand with an anti-aliased DIB canvas + GDI text in the 2027 Solstice VI Obsidian Pro
//! palette (`#07080A` canvas, `#0D0F14` elevated surface, crisp 1px translucent hairlines, refined
//! warm-titanium/solar-gold + cool-ice accents, tabular monospace counters, tactile `scale(0.98)`
//! pointer-down feedback, smooth `--ease-out` motion honoring Windows `SPI_GETCLIENTAREAANIMATION`).
//! Needs no manifest and no common controls, and follows Windows' light or dark app theme live.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, ExitStatus, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use darner_core::i18n::{format as tr_format, text as tr};

use crate::preload_gate::{self, Control};

/// What the window says of the work it shows, and which of its controls that work has.
pub(crate) struct Look {
    pub(crate) title: &'static str,
    pub(crate) about: &'static str,
    /// The button that stops the work and starts the game, and the line that explains it.
    pub(crate) play: &'static str,
    pub(crate) play_about: &'static str,
    /// The box "Start the game when the preload is done".
    pub(crate) check: bool,
    /// The load presets and the pause.
    pub(crate) controls: bool,
    /// Keep the popup window hidden unless reported missing pipelines exceed this threshold (`0` = show immediately).
    pub(crate) defer_until_missing: u64,
}

/// The preload's.
static PRELOAD: Look = Look {
    title: "preload.title",
    about: "preload.description",
    play: "preload.play_now",
    play_about: "preload.play_now_description",
    check: true,
    controls: true,
    defer_until_missing: 0,
};
static LOOK: Mutex<&'static Look> = Mutex::new(&PRELOAD);

fn look() -> &'static Look {
    *lock(&LOOK)
}

/// How the preload ended.
pub(crate) enum Outcome {
    /// It ran to its end (or could not be started).
    Finished(std::io::Result<ExitStatus>),
    /// "Play now": stopped by the player; what was made is kept.
    PlayNow,
    /// The window was closed or "Quit" pressed: nothing is started.
    Quit,
}

/// The steps of a preload, as the window names them.
const STEPS: [&str; 2] = ["preload.step.translate", "preload.step.build"];

/// What the preload prints, `preload.rs`: before step 1, its progress, its end, and step 2's.
const SCOPE_LINE: &str = "Pipelines to preload: ";
const TRANSLATING: &str = "translating shaders: ";
const TRANSLATED: &str = " shaders translated in ";
const LISTED: &str = " pipelines listed, ";
const MAKING: &str = "making pipelines: ";
const DONE_LINE: &str = "preload done in ";

/// What the preload is doing, from the last line that said.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Activity {
    None,
    /// Making pipelines; a slow one takes seconds.
    Building,
}

/// A count of pipelines standing still this long gets a note.
const STILL_AFTER: Duration = Duration::from_secs(60);

/// The time left follows the pace of the last this long to twice this long: what the cache
/// already had goes by at once at the start, and big pipelines come in runs.
const PACE_OVER: Duration = Duration::from_secs(60);
/// No time left is said before the pace has been taken over this long.
const PACE_AFTER: f64 = 20.0;
/// Nor before one in this many is made: the slowest pipelines tend to come first (a player's window
/// said over 90 minutes where the whole step took about 9).
const PACE_SHARE: u64 = 20;

#[derive(Clone)]
struct Progress {
    /// 0 before the first line, then 1 or 2 ([`STEPS`]).
    step: usize,
    done: u64,
    total: u64,
    /// The counts the pace is taken from, for the time left: when, and how many were done. The
    /// first is one to two [`PACE_OVER`] old, once the step has run that long.
    pace: [Option<(Instant, u64)>; 2],
    /// When the step began, for the time in it.
    step_since: Option<Instant>,
    /// When the count last changed.
    changed: Option<Instant>,
    activity: Activity,
    /// The preload's last line (`preload done in`) was seen.
    finished: bool,
    /// Other work than the preload's says its own steps ([`step_line`]).
    named: Option<Named>,
}

/// A step of other work than the preload's: of how many, what it is called, and what is counted where that is not what the bar goes by.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Named {
    steps: usize,
    label: &'static str,
    pipelines: Option<(u64, u64)>,
}

impl Progress {
    const NEW: Progress =
        Progress { step: 0, done: 0, total: 0, pace: [None; 2], step_since: None, changed: None, activity: Activity::None, finished: false, named: None };
}

static PROGRESS: Mutex<Progress> = Mutex::new(Progress::NEW);
/// The log file of this preload, for the window.
static LOG_PATH: Mutex<String> = Mutex::new(String::new());
/// `DARNER_PRELOAD_RESUME`: what the last preload left (the window says so), empty when nothing.
static RESUME: Mutex<String> = Mutex::new(String::new());
/// The preload's process ended by itself.
static ENDED: AtomicBool = AtomicBool::new(false);
/// 0: nothing chosen; 1: play now; 2: quit.
static CHOICE: AtomicU8 = AtomicU8::new(0);
/// The button under the pointer: 0 none, 1 play now, 2 quit, 3 to 6 the presets, 7 pause, 8 check.
static HOVER: AtomicU8 = AtomicU8::new(0);
/// The button currently pressed down (for instant pointer-down feedback and drag-away cancel).
static PRESSED: AtomicU8 = AtomicU8::new(0);
/// Tracks whether `TrackMouseEvent(TME_LEAVE)` is currently armed for the window.
static TRACKING_LEAVE: AtomicBool = AtomicBool::new(false);
/// Tracks whether the preload window has actually been shown (supports lazy reveal when `defer_until_missing > 0`).
static SHOWN: AtomicBool = AtomicBool::new(false);

/// Whether the window should be revealed now given progress `p` and `Look::defer_until_missing`.
fn should_show_window(p: &Progress, threshold: u64) -> bool {
    if threshold == 0 {
        return true;
    }
    p.named.and_then(|n| n.pipelines).is_some_and(|(_, missing)| missing > threshold)
}
/// The preload's controls (off with `DARNER_PRELOAD_CONTROLS=0`): the pipe to its stdin, the load
/// asked for in percent, and whether it is paused. Only the window changes them.
static CONTROL: Mutex<Option<ChildStdin>> = Mutex::new(None);
static LOAD: AtomicUsize = AtomicUsize::new(100);
static PAUSED: AtomicBool = AtomicBool::new(false);
/// The window's box "Start the game when the preload is done". Checked is what a start did
/// before the box existed (the window closed when the preload ended and the game started), so
/// that is the default; the choice is kept for this run only, as the presets are.
static START_WHEN_DONE: AtomicBool = AtomicBool::new(true);

/// Whether a window whose preload process has `ended` stays open at its end: only for a preload
/// that really `finished` (its last line came), with the box unchecked. A preload that ended
/// otherwise (it failed) closes the window, as it always did, and the start goes on.
fn stays_open(ended: bool, finished: bool, start_when_done: bool) -> bool {
    ended && finished && !start_when_done
}

/// What the start does with a `choice` (0 none, 1 play now, 2 quit) made when the preload
/// process had `ended` or not. "Play now" after the end is not a stop: everything was made,
/// so it is the finished preload's outcome, not a kept partial one.
fn resolve(choice: u8, ended: bool) -> Resolved {
    match choice {
        1 if !ended => Resolved::PlayNow,
        2 => Resolved::Quit,
        _ => Resolved::Finished,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Resolved {
    Finished,
    PlayNow,
    Quit,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Tells the preload (one line on its stdin). A preload that is gone is not an error here.
fn send(control: Control) {
    if let Some(pipe) = lock(&CONTROL).as_mut() {
        let _ = writeln!(pipe, "{}", control.line()).and_then(|()| pipe.flush());
    }
}

/// A preset button or the pause button was pressed.
fn control(what: Control) {
    match what {
        Control::Limit(p) => LOAD.store(p, Ordering::Relaxed),
        Control::Pause => PAUSED.store(true, Ordering::Relaxed),
        Control::Go => PAUSED.store(false, Ordering::Relaxed),
    }
    send(what);
}

fn progress() -> Progress {
    lock(&PROGRESS).clone()
}

/// `<done> of <total>` at the start of `text`.
fn count_of(text: &str) -> Option<(u64, u64)> {
    let (done, rest) = text.split_once(" of ")?;
    let total: String = rest.chars().take_while(char::is_ascii_digit).collect();
    Some((done.trim().parse().ok()?, total.parse().ok()?))
}

/// The number right before `word` in `line`.
fn number_before(line: &str, word: &str) -> Option<u64> {
    let before = &line[..line.find(word)?];
    let digits: String = before.trim_end().chars().rev().take_while(char::is_ascii_digit).collect();
    digits.chars().rev().collect::<String>().parse().ok()
}

/// The number `line` starts with.
fn leading_number(line: &str) -> Option<u64> {
    line.split(' ').next()?.parse().ok()
}

/// The preload is at `step` with `done` of `total`.
fn at(step: usize, done: u64, total: u64, p: &mut Progress) {
    let now = Instant::now();
    if p.step != step {
        p.pace = [None; 2];
        p.step_since = Some(now);
        p.changed = Some(now);
        p.activity = if step == 2 { Activity::Building } else { Activity::None };
    }
    if done > 0 {
        match p.pace {
            [None, _] => p.pace = [Some((now, done)); 2],
            [_, Some((when, _))] if now.duration_since(when) >= PACE_OVER => p.pace = [p.pace[1], Some((now, done))],
            _ => {}
        }
    }
    if (p.done, p.total) != (done, total) {
        p.changed = Some(now);
    }
    (p.step, p.done, p.total) = (step, done, total);
}

/// The steps other work than the preload's may name.
const LABELS: [&str; 2] = ["native.step.programs", "preload.step.build"];
const STEP: &str = "step ";
/// Its last line, and the one that says why it stopped.
pub(crate) const STEPS_DONE: &str = "steps done";
pub(crate) const FAILED: &str = "failed: ";
/// Why the work shown last stopped, as it said itself.
static WHY: Mutex<Option<String>> = Mutex::new(None);

pub(crate) fn why() -> Option<String> {
    lock(&WHY).clone()
}

/// The line that says how far other work than the preload's is: step `step` of `steps`, called `label` (one of [`LABELS`]), `done` of `total` by
/// what it costs, and the pipelines made of those there are, where it makes some.
pub(crate) fn step_line(step: usize, steps: usize, label: &str, (done, total): (u64, u64), pipelines: Option<(u64, u64)>) -> String {
    let counted = pipelines.map_or(String::new(), |(made, of)| format!(" {made} {of}"));
    format!("{STEP}{step} {steps} {label} {done} {total}{counted}")
}

fn read_step(text: &str, p: &mut Progress) -> Option<()> {
    let words: Vec<&str> = text.split(' ').collect();
    let (&[step, steps, label, done, total], rest) = words.split_first_chunk::<5>()?;
    let label = LABELS.into_iter().find(|l| *l == label)?;
    let (step, steps, done, total) = (step.parse().ok()?, steps.parse().ok()?, done.parse().ok()?, total.parse().ok()?);
    let pipelines = match rest {
        [made, of] => Some((made.parse().ok()?, of.parse().ok()?)),
        _ => None,
    };
    at(step, done, total, p);
    p.activity = if pipelines.is_some() && total > 0 { Activity::Building } else { Activity::None };
    p.named = Some(Named { steps, label, pipelines });
    Some(())
}

/// What a line the preload printed says of its progress (`preload.rs` `run`, `Progress::line`
/// and `make_pipelines`); any other line changes nothing.
fn note(line: &str, p: &mut Progress) {
    let line = line.trim_end();
    if let Some(step) = line.strip_prefix(STEP) {
        let _ = read_step(step, p);
    } else if let Some(why) = line.strip_prefix(FAILED) {
        *lock(&WHY) = Some(why.to_owned());
    } else if line == STEPS_DONE {
        p.finished = true;
    } else if line.starts_with(SCOPE_LINE) {
        // Step 1 begins; its total comes with its first count.
        if p.step == 0 {
            at(1, 0, 0, p);
        }
    } else if let Some((done, total)) = line.strip_prefix(TRANSLATING).and_then(count_of) {
        at(1, done, total, p);
    } else if line.contains(TRANSLATED) {
        // The end of step 1: `<total> shaders translated in <s> s (<n> do not translate)`.
        let total = leading_number(line).unwrap_or(p.total);
        at(1, total, total, p);
    } else if line.contains(LISTED) {
        // `... ; <n> to make, <jobs> processes`: step 2 and its total.
        at(2, 0, number_before(line, " to make").unwrap_or(0), p);
    } else if let Some((done, total)) = line.strip_prefix(MAKING).and_then(count_of) {
        at(2, done, total, p);
    } else if line.starts_with(DONE_LINE) {
        p.finished = true;
    }
}

/// Where the preload stands now, as the record `DARNER_PRELOAD_RESUME` keeps (`preload_resume`).
pub(crate) fn partial() -> crate::preload_resume::Partial {
    let p = progress();
    crate::preload_resume::Partial { step: p.step as u8, done: p.done, total: p.total, finished: p.finished }
}

/// What the window says of an earlier preload that stopped: "resuming: 63,000 pipelines were left".
pub(crate) fn set_resume(left: Option<crate::preload_resume::Left>) {
    let text = match left {
        Some(l) => tr_format(if l.files { "preload.resume_shaders" } else { "preload.resume_pipelines" }, &[&grouped(l.count)]),
        None => tr("preload.resume").to_owned(),
    };
    *lock(&RESUME) = text;
}

/// `n` with a comma every three digits.
fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// "about 32 min left" from the step's recent pace, once there is enough of it to go by.
fn time_left(p: &Progress, now: Instant) -> Option<String> {
    let (when, was) = p.pace[0]?;
    let secs = now.duration_since(when).as_secs_f64();
    if secs < PACE_AFTER || p.done <= was || p.total <= p.done || p.done.saturating_mul(PACE_SHARE) < p.total {
        return None;
    }
    let left = secs * (p.total - p.done) as f64 / (p.done - was) as f64;
    Some(if left < 90.0 {
        tr("preload.progress.minute_left").to_owned()
    } else {
        tr_format("preload.progress.minutes_left", &[&format!("{:.0}", left / 60.0)])
    })
}

/// "7:05" or "1:02:09".
fn clock(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// The line naming what the preload is doing, for the window; `None` when it has nothing to
/// say. After [`STILL_AFTER`] without a new count of pipelines one in the making is said to
/// be slow, not stuck.
#[cfg(test)]
fn activity_line(p: &Progress, now: Instant) -> Option<String> {
    match p.activity {
        Activity::None => None,
        Activity::Building => Some(match p.changed.map(|c| now.duration_since(c)).filter(|q| *q >= STILL_AFTER) {
            Some(quiet) => tr_format("preload.activity.still_working", &[&quiet.as_secs()]),
            None => tr("preload.activity.building").to_owned(),
        }),
    }
}

/// The lines of the window for `p`: the step with the time in it, the count under the bar,
/// and what it is doing.
#[cfg(test)]
fn lines(p: &Progress, now: Instant) -> (String, String, String) {
    if p.finished && p.named.is_some() {
        return (tr("preload.done").to_owned(), "100 %".to_owned(), String::new());
    }
    if p.finished {
        // Made: the step line says so, and nothing is going on any more.
        let count = if p.total > 0 { tr_format("preload.progress.count", &[&grouped(p.total), &grouped(p.total), &tr(if p.step == 1 { "preload.progress.shaders" } else { "preload.progress.pipelines" }), &100]) } else { String::new() };
        return (tr("preload.done").to_owned(), count, String::new());
    }
    let activity = activity_line(p, now).unwrap_or_default();
    if p.step == 0 {
        return (tr("preload.progress.starting").to_owned(), tr("preload.progress.reading_cache").to_owned(), activity);
    }
    let (steps, label) = p.named.map_or_else(|| (STEPS.len(), STEPS[p.step - 1]), |n| (n.steps, n.label));
    let mut step = tr_format("preload.progress.step", &[&p.step, &steps, &tr(label)]);
    if let Some(began) = p.step_since {
        step = tr_format("preload.progress.step_time", &[&step, &clock(now.duration_since(began).as_secs())]);
    }
    if p.total == 0 {
        return (step, tr("preload.progress.counting").to_owned(), activity);
    }
    let what = if p.step == 1 { "preload.progress.shaders" } else { "preload.progress.pipelines" };
    let part = p.done.min(p.total) * 100 / p.total;
    let mut count = match p.named {
        None => tr_format("preload.progress.count", &[&grouped(p.done), &grouped(p.total), &tr(what), &part]),
        Some(Named { pipelines: Some((made, of)), .. }) => {
            tr_format("preload.progress.count", &[&grouped(made), &grouped(of), &tr("preload.progress.pipelines"), &part])
        }
        Some(_) => format!("{part} %"),
    };
    if let Some(left) = time_left(p, now) {
        count.push_str("  ");
        count.push_str(&left);
    }
    (step, count, activity)
}

/// `seconds` since 1970 as `YYYYMMDD-HHMMSS` (UTC), for a log's name.
fn stamp(seconds: u64) -> String {
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    // (Howard Hinnant's civil-from-days.)
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (day, month) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}{month:02}{day:02}-{:02}{:02}{:02}", rest / 3600, rest % 3600 / 60, rest % 60)
}

/// The log file prefix; the five newest of them are kept.
const LOG_PREFIX: &str = "darner-preload-";

/// Where this preload's log goes: `<logs>\darner-preload-<time>-<pid>.log`, the five newest
/// of those kept. `None` when the folder cannot be made (the lines then go to the console only).
fn log_path_in(logs: &Path, now: u64, pid: u32) -> Option<PathBuf> {
    std::fs::create_dir_all(logs).ok()?;
    let mut old: Vec<_> = std::fs::read_dir(logs)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            e.file_name().to_str().is_some_and(|n| n.starts_with(LOG_PREFIX) && n.ends_with(".log"))
                && e.file_type().is_ok_and(|t| t.is_file())
        })
        .map(|e| (e.file_name(), e.path()))
        .collect();
    // The stamp in the name sorts by time.
    old.sort();
    for (_, gone) in old.iter().rev().skip(4) {
        let _ = std::fs::remove_file(gone);
    }
    Some(logs.join(format!("{LOG_PREFIX}{}-{pid}.log", stamp(now))))
}

/// The log of this preload in the Darner folder's `logs` (`darner_core::folders::home`).
fn log_path() -> Option<PathBuf> {
    let logs = darner_core::folders::home()?.join("logs");
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    log_path_in(&logs, now, std::process::id())
}

/// Reads `from` line by line: each line goes to `echo` (the console and the progress), and
/// to the log file. The preload logs to its stderr only, so both streams go to the file.
fn read_lines(from: impl std::io::Read, file: Option<&Mutex<std::fs::File>>, mut echo: impl FnMut(&str)) {
    for line in BufReader::new(from).lines().map_while(Result::ok) {
        echo(&line);
        if let Some(file) = file {
            let _ = writeln!(darner_core::masked::Masked::new(&mut *lock(file)), "{line}");
        }
    }
}

/// Runs `darner preload <exe> <scope> --record` with `program` and shows its window until it
/// ends or the player chooses. Without a window (none could be made) it runs to its end.
pub(crate) fn run(program: &Path, exe: &Path, scope: &str) -> Outcome {
    let mut command = Command::new(program);
    command.arg("preload").arg(exe).arg(scope).arg("--record");
    show(command, &PRELOAD)
}

/// The same for any process that prints the preload's lines or [`step_line`]s.
pub(crate) fn show(mut command: Command, look: &'static Look) -> Outcome {
    *lock(&LOOK) = look;
    *lock(&WHY) = None;
    *lock(&PROGRESS) = Progress::NEW;
    ENDED.store(false, Ordering::Relaxed);
    CHOICE.store(0, Ordering::Relaxed);
    HOVER.store(0, Ordering::Relaxed);
    PRESSED.store(0, Ordering::Relaxed);
    TRACKING_LEAVE.store(false, Ordering::Relaxed);
    SHOWN.store(false, Ordering::Relaxed);
    START_WHEN_DONE.store(true, Ordering::Relaxed);
    let controls = look.controls && preload_gate::enabled();
    LOAD.store(preload_gate::start_percent(), Ordering::Relaxed);
    PAUSED.store(false, Ordering::Relaxed);
    let log = log_path();
    *lock(&LOG_PATH) = log.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
    // The window's buttons write their lines here; without the controls the preload reads nothing.
    command.stdin(if controls { Stdio::piped() } else { Stdio::null() });
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Console::GetConsoleWindow;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        // Translating the shaders takes every core in the preload itself (its children, which
        // make the pipelines, run at idle priority): the player's other programs go first.
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x4000;
        command.creation_flags(BELOW_NORMAL_PRIORITY_CLASS);
        // Without a console of ours the preload would open one of its own: its lines are
        // shown here, so it gets none. With one it shares ours (Ctrl+C ends both).
        // SAFETY: a plain query.
        if unsafe { GetConsoleWindow() }.is_null() {
            command.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
        }
    }
    let child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(e) => return Outcome::Finished(Err(e)),
    };
    *lock(&CONTROL) = child.stdin.take();
    let file = log
        .as_ref()
        .and_then(|p| std::fs::OpenOptions::new().create(true).append(true).open(p).ok())
        .map(|f| std::sync::Arc::new(Mutex::new(f)));
    let err_file = file.clone();
    // `writeln!`, not `println!`: a console that is gone must not end the start.
    let reader = child.stdout.take().map(|out| {
        std::thread::spawn(move || {
            read_lines(out, file.as_deref(), |line| {
                let _ = writeln!(std::io::stdout(), "{line}");
                note(line, &mut lock(&PROGRESS));
            });
            ENDED.store(true, Ordering::Relaxed);
        })
    });
    let err_reader = child.stderr.take().map(|err| {
        std::thread::spawn(move || {
            read_lines(err, err_file.as_deref(), |line| {
                let _ = writeln!(std::io::stderr(), "{line}");
            });
        })
    });
    window::show();
    let choice = CHOICE.load(Ordering::Relaxed);
    // Stopping the child closes stdout and sets ENDED too. Keep the state at the decision.
    let ended = ENDED.load(Ordering::Relaxed);
    if choice != 0 && !ended {
        // The preload makes pipelines in processes of its own: all of them go.
        let _ = Command::new("taskkill")
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    *lock(&CONTROL) = None;
    let status = child.wait();
    if let Some(reader) = reader {
        let _ = reader.join();
    }
    if let Some(reader) = err_reader {
        let _ = reader.join();
    }
    if let Some(log) = &log {
        let _ = writeln!(std::io::stdout(), "{}", tr_format("preload.log", &[&log.display()]));
    }
    match resolve(choice, ended) {
        Resolved::PlayNow => Outcome::PlayNow,
        Resolved::Quit => Outcome::Quit,
        Resolved::Finished => Outcome::Finished(status),
    }
}

mod window {
    use super::{
        Activity, CHOICE, ENDED, HOVER, LOAD, Named, Ordering, PAUSED, PRESSED, Progress, SHOWN, START_WHEN_DONE, STILL_AFTER, STEPS,
        TRACKING_LEAVE, clock, control, grouped, look, preload_gate, progress, should_show_window, stays_open, time_left,
    };
    use crate::preload_gate::Control;
    use std::sync::{Mutex, OnceLock};
    use std::time::Instant;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, SIZE as SIZE_T, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CreateCompatibleDC, CreateDIBSection, CreateFontW, DIB_RGB_COLORS, DeleteDC,
        DeleteObject, DrawTextW, EndPaint, EnumFontFamiliesExW, GdiFlush, GetDC, GetTextExtentPoint32W, HDC, InvalidateRect, LOGFONTW, PAINTSTRUCT,
        ReleaseDC, SRCCOPY, SelectObject, SetBkMode, SetTextCharacterExtra, SetTextColor,
    };
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
    use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AdjustWindowRect, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW,
        GetSystemMetrics, IDC_ARROW, IDC_HAND, KillTimer, LoadCursorW, LoadIconW, MSG, PostQuitMessage, RegisterClassExW, SM_CXSCREEN, SM_CYSCREEN,
        SW_SHOW, SetCursor, SetForegroundWindow, SetTimer, ShowWindow, SystemParametersInfoW, TranslateMessage, WM_CAPTURECHANGED, WM_CLOSE,
        WM_DESTROY, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_SETCURSOR, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSEXW,
        WS_CAPTION, WS_MINIMIZEBOX, WS_SYSMENU,
    };

    const WM_MOUSELEAVE: u32 = 0x02A3;
    const SPI_GETCLIENTAREAANIMATION: u32 = 0x1042;
    const TIMER_IDLE_MS: u32 = 250;
    const TIMER_ANIM_MS: u32 = 16;

    /// The client area at 96 dots an inch: compact, purposeful Obsidian Pro proportions.
    const SIZE: (i32, i32) = (580, 286);
    const MARGIN: i32 = 24;
    /// The row of the primary actions (at 96 dpi): checkbox at left, Quit and Play now at right.
    const ROW: [i32; 2] = [206, 242];
    /// Checkbox side, horizontal button padding, and inter-button gap.
    const BOX: i32 = 18;
    const PAD: i32 = 18;
    const GAP: i32 = 10;
    /// Font size of the primary and secondary action buttons.
    const BIG: i32 = 13;
    /// Height added when CPU load controls (`10% | 50% | 80% | Max` + `Pause`) are visible.
    const CONTROLS_HEIGHT: i32 = 58;
    /// Load presets in percent, left to right (the last is "no limit").
    const PRESETS: [usize; 4] = [10, 50, 80, 100];
    /// Segmented preset rail (inset capsule) and right-aligned Pause/Resume chip.
    const RAIL: [i32; 4] = [MARGIN, 222, MARGIN + 276, 252];
    const PAUSE: [i32; 4] = [SIZE.0 - MARGIN - 108, 222, SIZE.0 - MARGIN, 252];

    const DT_LEFT: u32 = 0x0;
    const DT_CENTER: u32 = 0x1;
    const DT_RIGHT: u32 = 0x2;
    const DT_VCENTER: u32 = 0x4;
    const DT_SINGLELINE: u32 = 0x20;
    const DT_NOPREFIX: u32 = 0x800;
    const DT_PATH_ELLIPSIS: u32 = 0x4000;
    const DT_END_ELLIPSIS: u32 = 0x8000;

    /// The OS caption bar title: always Solstice VI (never `Darner dev`).
    pub(super) fn window_title() -> &'static str {
        "Solstice VI"
    }

    /// The subtle right-aligned header pill label (`SOLSTICE VI`, never bare `dev`).
    pub(super) fn edition_tag_for(build: &str) -> String {
        let trimmed = build.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("dev") || trimmed.to_ascii_lowercase().contains("solstice") {
            "SOLSTICE VI".to_owned()
        } else {
            format!("SOLSTICE VI  \u{00B7}  {}", trimmed.to_ascii_uppercase())
        }
    }

    /// Font role: display title, UI body, or tabular monospace numeric metrics.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum FontKind {
        Display,
        Ui,
        Mono,
    }

    /// Checks whether a TrueType/OpenType font family is installed on this Windows machine so
    /// `CreateFontW` never silently degrades to a bitmap fallback on Win10 or Wine.
    fn font_installed(name: &str) -> bool {
        unsafe extern "system" fn probe(
            _: *const windows_sys::Win32::Graphics::Gdi::LOGFONTW,
            _: *const windows_sys::Win32::Graphics::Gdi::TEXTMETRICW,
            _: u32,
            lparam: LPARAM,
        ) -> i32 {
            // SAFETY: `lparam` points to the caller's stack `bool` for the synchronous enum call.
            unsafe { *(lparam as *mut bool) = true };
            0
        }
        let mut found = false;
        let mut lf: LOGFONTW = unsafe { std::mem::zeroed() };
        lf.lfCharSet = 1; // DEFAULT_CHARSET
        for (dst, ch) in lf.lfFaceName.iter_mut().zip(name.encode_utf16().take(31)) {
            *dst = ch;
        }
        // SAFETY: screen DC taken and released locally; `found` lives across the synchronous call.
        unsafe {
            let dc = GetDC(std::ptr::null_mut());
            if !dc.is_null() {
                EnumFontFamiliesExW(dc, &lf, Some(probe), (&mut found as *mut bool) as LPARAM, 0);
                ReleaseDC(std::ptr::null_mut(), dc);
            }
        }
        found
    }

    struct Faces {
        display: Vec<u16>,
        ui: Vec<u16>,
        mono: Vec<u16>,
    }

    fn faces() -> &'static Faces {
        static FACES: OnceLock<Faces> = OnceLock::new();
        FACES.get_or_init(|| {
            let pick = |preferred: &str, fallback: &str| wide(if font_installed(preferred) { preferred } else { fallback });
            Faces {
                display: pick("Segoe UI Variable Display", "Segoe UI"),
                ui: pick("Segoe UI Variable Text", "Segoe UI"),
                mono: pick("Cascadia Mono", "Consolas"),
            }
        })
    }

    /// The font face's UTF-16 name for `kind` (CJK uses Microsoft YaHei UI for prose).
    fn face_for(kind: FontKind) -> Vec<u16> {
        if kind != FontKind::Mono && darner_core::i18n::language().starts_with("zh") {
            return wide("Microsoft YaHei UI");
        }
        let f = faces();
        match kind {
            FontKind::Display => f.display.clone(),
            FontKind::Ui => f.ui.clone(),
            FontKind::Mono => f.mono.clone(),
        }
    }

    /// Width of `what` as [`text`] draws it, at 96 dots an inch.
    fn label_width(what: &str, kind: FontKind, size: i32, weight: i32, spacing: i32) -> i32 {
        // SAFETY: a screen DC taken and given back here; the font is selected out and deleted.
        unsafe {
            let dc = GetDC(std::ptr::null_mut());
            let f = face_for(kind);
            let font = CreateFontW(-scaled(size), 0, 0, 0, weight, 0, 0, 0, 1, 0, 0, 5, 0, f.as_ptr());
            let old = SelectObject(dc, font);
            SetTextCharacterExtra(dc, scaled(spacing));
            let w = wide(what);
            let mut extent = SIZE_T { cx: 0, cy: 0 };
            GetTextExtentPoint32W(dc, w.as_ptr(), w.len() as i32 - 1, &mut extent);
            SelectObject(dc, old);
            DeleteObject(font);
            ReleaseDC(std::ptr::null_mut(), dc);
            extent.cx * 96 / dpi()
        }
    }

    /// Play now's and Quit's places (96 dpi; left, top, right, bottom), right-aligned.
    fn buttons() -> ([i32; 4], [i32; 4]) {
        let wide_of = |key: &str| label_width(super::tr(key), FontKind::Ui, BIG, 600, 0) + 2 * PAD;
        let play_w = wide_of(look().play).max(106);
        let quit_w = wide_of("preload.quit").max(74);
        let right = SIZE.0 - MARGIN;
        let play = [right - play_w, ROW[0] + extra(), right, ROW[1] + extra()];
        let quit = [play[0] - GAP - quit_w, play[1], play[0] - GAP, play[3]];
        (play, quit)
    }

    /// The "start the game when done" checkbox square and its clickable label row.
    fn check_places() -> ([i32; 4], [i32; 4]) {
        let (_, quit) = buttons();
        let mid = (quit[1] + quit[3]) / 2;
        let boxed = [MARGIN, mid - BOX / 2, MARGIN + BOX, mid + BOX / 2];
        (boxed, [MARGIN, quit[1], quit[0] - GAP, quit[3]])
    }

    /// Segment `i` (`0..4`) inside the inset CPU load segmented pill rail.
    fn preset(i: usize) -> [i32; 4] {
        let inner_l = RAIL[0] + 3;
        let inner_w = RAIL[2] - RAIL[0] - 6;
        let seg_w = inner_w / PRESETS.len() as i32;
        let left = inner_l + seg_w * i as i32;
        let right = if i + 1 == PRESETS.len() { RAIL[2] - 3 } else { left + seg_w };
        [left, RAIL[1] + 3, right, RAIL[3] - 3]
    }

    fn preset_index(load: usize) -> usize {
        PRESETS.iter().position(|&p| p == load).unwrap_or(PRESETS.len() - 1)
    }

    /// Height added when CPU load controls are shown.
    fn extra() -> i32 {
        if look().controls && preload_gate::enabled() { CONTROLS_HEIGHT } else { 0 }
    }

    /// A colour (sRGB, 0 to 255 each).
    type Rgb = (u8, u8, u8);

    /// 2027 Solstice VI "Obsidian Pro" colour tokens: deep obsidian canvas (`#07080A`), elevated
    /// surface (`#0D0F14`), hover surface (`#13161E`), crisp 1px translucent hairlines, refined
    /// warm-titanium/solar-gold primary accent and restrained cool-ice secondary telemetry accent.
    #[derive(Clone, Copy)]
    pub(super) struct Theme {
        /// Canvas ground, elevated card/button surface, hovered surface, pressed surface, inset track.
        pub(super) bg: Rgb,
        pub(super) surface: Rgb,
        pub(super) surface_hi: Rgb,
        pub(super) surface_press: Rgb,
        pub(super) track: Rgb,
        /// Translucent hairline ink + resting / focus / divider / specular alphas.
        pub(super) hairline: Rgb,
        pub(super) hairline_alpha: f32,
        pub(super) focus_alpha: f32,
        pub(super) divider_alpha: f32,
        pub(super) specular_alpha: f32,
        /// Windows 11 DWM border colour.
        pub(super) caption_border: Rgb,
        /// Refined warm-titanium / solar-gold primary accent and specular highlight.
        pub(super) accent: Rgb,
        pub(super) accent_hi: Rgb,
        /// Restrained cool-ice secondary telemetry accent (paused / focus cues).
        pub(super) ice: Rgb,
        /// Completion emerald and calm warm status notice.
        pub(super) mint: Rgb,
        pub(super) amber: Rgb,
        /// Optical primary ink, secondary telemetry ink, quiet metadata ink.
        pub(super) text: Rgb,
        pub(super) label: Rgb,
        pub(super) muted: Rgb,
        /// Deep obsidian ink on solar-gold controls and checkbox ticks.
        pub(super) on_accent: Rgb,
        /// Soft ivory hover lift target.
        pub(super) lift: Rgb,
    }

    pub(super) const DARK: Theme = Theme {
        bg: (7, 8, 10),
        surface: (13, 15, 20),
        surface_hi: (19, 22, 30),
        surface_press: (10, 12, 16),
        track: (9, 11, 15),
        hairline: (255, 255, 255),
        hairline_alpha: 0.08,
        focus_alpha: 0.16,
        divider_alpha: 0.06,
        specular_alpha: 0.07,
        caption_border: (34, 37, 46),
        accent: (217, 164, 78),
        accent_hi: (238, 204, 138),
        ice: (143, 180, 216),
        mint: (52, 211, 153),
        amber: (235, 199, 130),
        text: (244, 245, 247),
        label: (182, 190, 204),
        muted: (138, 147, 163),
        on_accent: (7, 8, 10),
        lift: (252, 244, 226),
    };

    pub(super) const LIGHT: Theme = Theme {
        bg: (246, 247, 249),
        surface: (255, 255, 255),
        surface_hi: (236, 239, 244),
        surface_press: (226, 230, 238),
        track: (229, 232, 239),
        hairline: (15, 18, 26),
        hairline_alpha: 0.09,
        focus_alpha: 0.22,
        divider_alpha: 0.07,
        specular_alpha: 0.65,
        caption_border: (204, 210, 220),
        accent: (217, 164, 78),
        accent_hi: (238, 204, 138),
        ice: (36, 86, 138),
        mint: (5, 114, 82),
        amber: (140, 74, 12),
        text: (11, 13, 18),
        label: (52, 59, 72),
        muted: (84, 92, 108),
        on_accent: (7, 8, 10),
        lift: (255, 255, 255),
    };

    /// Whether the window is drawn dark; set from the system's theme when made and on live changes.
    static DARK_NOW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

    fn theme() -> &'static Theme {
        if DARK_NOW.load(Ordering::Relaxed) { &DARK } else { &LIGHT }
    }

    /// Queries Windows `SPI_GETCLIENTAREAANIMATION` to honor OS `prefers-reduced-motion`.
    pub(super) fn prefers_reduced_motion() -> bool {
        let mut enabled: i32 = 1;
        // SAFETY: `enabled` is a valid out-pointer for a `BOOL` (4-byte `i32`).
        let ok = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&mut enabled as *mut i32).cast(), 0) };
        ok != 0 && enabled == 0
    }

    /// Applies Windows 11 DWM rounded corners + seamless caption/border colours via runtime
    /// `dwmapi.dll` lookup (no-ops cleanly on Windows 10 / Wine).
    ///
    /// # Safety
    /// `hwnd` is a valid top-level window handle.
    unsafe fn apply_dwm_chrome(hwnd: HWND, t: &Theme) {
        type DwmSetAttr = unsafe extern "system" fn(HWND, u32, *const core::ffi::c_void, u32) -> i32;
        const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
        const DWMWA_BORDER_COLOR: u32 = 34;
        const DWMWA_CAPTION_COLOR: u32 = 35;
        const DWMWA_TEXT_COLOR: u32 = 36;
        const DWMWCP_ROUND: u32 = 2;

        static DWM_FN: OnceLock<Option<DwmSetAttr>> = OnceLock::new();
        let set_attr = *DWM_FN.get_or_init(|| {
            // SAFETY: loading standard system DLL and querying documented export symbol.
            unsafe {
                let lib = LoadLibraryW(wide("dwmapi.dll").as_ptr());
                if lib.is_null() {
                    return None;
                }
                let sym = GetProcAddress(lib, c"DwmSetWindowAttribute".as_ptr().cast())?;
                Some(core::mem::transmute::<unsafe extern "system" fn() -> isize, DwmSetAttr>(sym))
            }
        });
        let Some(set_attr) = set_attr else { return };
        let round = DWMWCP_ROUND;
        let caption = col(t.bg);
        let text_col = col(t.muted);
        let border = col(t.caption_border);
        // SAFETY: `hwnd` is valid and each attribute passes a 4-byte `u32` value.
        unsafe {
            let _ = set_attr(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, (&round as *const u32).cast(), 4);
            let _ = set_attr(hwnd, DWMWA_CAPTION_COLOR, (&caption as *const u32).cast(), 4);
            let _ = set_attr(hwnd, DWMWA_TEXT_COLOR, (&text_col as *const u32).cast(), 4);
            let _ = set_attr(hwnd, DWMWA_BORDER_COLOR, (&border as *const u32).cast(), 4);
        }
    }

    /// Runtime user32 pointer capture / mouse-leave helpers (avoids adding Win32 feature churn).
    #[repr(C)]
    struct TrackMouseEventData {
        cb_size: u32,
        dw_flags: u32,
        hwnd_track: HWND,
        dw_hover_time: u32,
    }

    unsafe fn set_capture(hwnd: HWND) {
        type FnSetCapture = unsafe extern "system" fn(HWND) -> HWND;
        static FN: OnceLock<Option<FnSetCapture>> = OnceLock::new();
        let f = *FN.get_or_init(|| unsafe {
            let m = GetModuleHandleW(wide("user32.dll").as_ptr());
            let sym = if m.is_null() { None } else { GetProcAddress(m, c"SetCapture".as_ptr().cast()) }?;
            Some(core::mem::transmute::<unsafe extern "system" fn() -> isize, FnSetCapture>(sym))
        });
        if let Some(f) = f {
            unsafe { let _ = f(hwnd); }
        }
    }

    unsafe fn release_capture() {
        type FnReleaseCapture = unsafe extern "system" fn() -> i32;
        static FN: OnceLock<Option<FnReleaseCapture>> = OnceLock::new();
        let f = *FN.get_or_init(|| unsafe {
            let m = GetModuleHandleW(wide("user32.dll").as_ptr());
            let sym = if m.is_null() { None } else { GetProcAddress(m, c"ReleaseCapture".as_ptr().cast()) }?;
            Some(core::mem::transmute::<unsafe extern "system" fn() -> isize, FnReleaseCapture>(sym))
        });
        if let Some(f) = f {
            unsafe { let _ = f(); }
        }
    }

    unsafe fn track_mouse_leave(hwnd: HWND) {
        type FnTme = unsafe extern "system" fn(*mut TrackMouseEventData) -> i32;
        const TME_LEAVE: u32 = 0x0000_0002;
        static FN: OnceLock<Option<FnTme>> = OnceLock::new();
        let f = *FN.get_or_init(|| unsafe {
            let m = GetModuleHandleW(wide("user32.dll").as_ptr());
            let sym = if m.is_null() { None } else { GetProcAddress(m, c"TrackMouseEvent".as_ptr().cast()) }?;
            Some(core::mem::transmute::<unsafe extern "system" fn() -> isize, FnTme>(sym))
        });
        if let Some(f) = f {
            let mut data = TrackMouseEventData {
                cb_size: size_of::<TrackMouseEventData>() as u32,
                dw_flags: TME_LEAVE,
                hwnd_track: hwnd,
                dw_hover_time: 0,
            };
            unsafe { let _ = f(&mut data); }
        }
    }

    /// Takes the system's theme: the colours, the title bar, and Windows 11 DWM chrome.
    ///
    /// # Safety
    /// `hwnd` is the window's.
    unsafe fn follow_system(hwnd: HWND) {
        let dark = darner_hle::modules::theme::system_is_dark();
        DARK_NOW.store(dark, Ordering::Relaxed);
        // SAFETY: the caller's window.
        unsafe {
            darner_hle::modules::theme::set_title_dark(hwnd, dark);
            apply_dwm_chrome(hwnd, theme());
        }
    }

    /// Status line severity for the calm 1-line strip below the progress card.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub(super) enum StatusKind {
        Quiet,
        Notice,
        Paused,
    }

    /// Structured, clutter-free display strings for the Obsidian Pro preload card.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(super) struct DisplayMetrics {
        pub(super) step_title: String,
        pub(super) pct_badge: String,
        pub(super) count_left: String,
        pub(super) timing_right: String,
        pub(super) status_line: String,
        pub(super) status_kind: StatusKind,
    }

    /// Formats progress into clean, optical-hierarchy zones with tabular counters and a single
    /// high-signal status line (cutting redundant multi-sentence helper walls).
    pub(super) fn display_metrics(p: &Progress, now: Instant, resume: &str, paused: bool, about: &str) -> DisplayMetrics {
        let (status_line, status_kind) = if paused && !p.finished {
            ("Paused \u{2014} click Resume to continue".to_owned(), StatusKind::Paused)
        } else if !p.finished
            && p.activity == Activity::Building
            && let Some(quiet) = p.changed.map(|c| now.duration_since(c)).filter(|q| *q >= STILL_AFTER)
        {
            (format!("Still working ({} s) \u{2014} large pipeline compiling", quiet.as_secs()), StatusKind::Notice)
        } else if !p.finished && !resume.is_empty() {
            (resume.to_owned(), StatusKind::Notice)
        } else {
            (about.to_owned(), StatusKind::Quiet)
        };

        if p.finished {
            let count_left = if p.named.is_some() {
                "Complete".to_owned()
            } else if p.total > 0 {
                let what = super::tr(if p.step == 1 { "preload.progress.shaders" } else { "preload.progress.pipelines" });
                format!("{} / {} {what}", grouped(p.total), grouped(p.total))
            } else {
                "Complete".to_owned()
            };
            return DisplayMetrics {
                step_title: super::tr("preload.done").to_owned(),
                pct_badge: "100%".to_owned(),
                count_left,
                timing_right: "Ready".to_owned(),
                status_line,
                status_kind,
            };
        }

        if p.step == 0 {
            return DisplayMetrics {
                step_title: super::tr("preload.progress.starting").to_owned(),
                pct_badge: "\u{00B7}\u{00B7}\u{00B7}".to_owned(),
                count_left: super::tr("preload.progress.reading_cache").to_owned(),
                timing_right: if paused { "Paused".to_owned() } else { String::new() },
                status_line,
                status_kind,
            };
        }

        let (steps, label) = p.named.map_or_else(|| (STEPS.len(), STEPS[p.step - 1]), |n| (n.steps, n.label));
        let step_title = if steps > 1 {
            format!("Step {} of {}  \u{00B7}  {}", p.step, steps, super::tr(label))
        } else {
            super::tr(label).to_owned()
        };

        let elapsed = p.step_since.map(|b| clock(now.duration_since(b).as_secs()));
        if p.total == 0 {
            return DisplayMetrics {
                step_title,
                pct_badge: "\u{00B7}\u{00B7}\u{00B7}".to_owned(),
                count_left: format!("{}\u{2026}", super::tr("preload.progress.counting")),
                timing_right: if paused { "Paused".to_owned() } else { elapsed.unwrap_or_default() },
                status_line,
                status_kind,
            };
        }

        let part = p.done.min(p.total) * 100 / p.total;
        let what = super::tr(if p.step == 1 { "preload.progress.shaders" } else { "preload.progress.pipelines" });
        let count_left = match p.named {
            None => format!("{} / {} {what}", grouped(p.done), grouped(p.total)),
            Some(Named { pipelines: Some((made, of)), .. }) => {
                format!("{} / {} {}", grouped(made), grouped(of), super::tr("preload.progress.pipelines"))
            }
            Some(_) => format!("{part}%"),
        };

        let timing_right = if paused {
            match elapsed {
                Some(el) => format!("{el}  \u{00B7}  Paused"),
                None => "Paused".to_owned(),
            }
        } else {
            let eta = time_left(p, now).map(|s| s.strip_prefix("about ").map_or(s.clone(), |rest| format!("~{rest}")));
            match (elapsed, eta) {
                (Some(el), Some(left)) => format!("{el}  \u{00B7}  {left}"),
                (Some(el), None) => el,
                (None, Some(left)) => left,
                (None, None) => String::new(),
            }
        };

        DisplayMetrics {
            step_title,
            pct_badge: format!("{part}%"),
            count_left,
            timing_right,
            status_line,
            status_kind,
        }
    }

    /// Interruptible physical UI motion state (ease-out progress fill, subtle hover blend,
    /// tactile `scale(0.98)` press feedback, segmented thumb slide, and indeterminate sheen).
    #[derive(Clone, Debug)]
    pub(super) struct MotionState {
        pub(super) visual_frac: f32,
        pub(super) hover_alpha: [f32; 9],
        pub(super) press_scale: [f32; 9],
        pub(super) preset_thumb: f32,
        pub(super) shimmer_phase: f32,
        pub(super) reduced_motion: bool,
        last_step: usize,
        initialized: bool,
    }

    impl MotionState {
        pub(super) fn new(reduced_motion: bool) -> Self {
            Self {
                visual_frac: 0.0,
                hover_alpha: [0.0; 9],
                press_scale: [1.0; 9],
                preset_thumb: (PRESETS.len() - 1) as f32,
                shimmer_phase: 0.0,
                reduced_motion,
                last_step: 0,
                initialized: false,
            }
        }

        /// Advances all motion channels by `dt` seconds; returns `true` while any animation is active.
        pub(super) fn step(
            &mut self,
            dt: f32,
            step_idx: usize,
            target_frac: f32,
            indeterminate: bool,
            paused: bool,
            hover: u8,
            pressed: u8,
            target_preset: usize,
        ) -> bool {
            let dt = dt.clamp(0.0, 0.1);
            let target_frac = target_frac.clamp(0.0, 1.0);
            let target_thumb = target_preset.min(PRESETS.len() - 1) as f32;

            if !self.initialized || self.last_step != step_idx {
                self.visual_frac = target_frac;
                if !self.initialized {
                    self.preset_thumb = target_thumb;
                }
                self.last_step = step_idx;
                self.initialized = true;
            }

            let ease_frac = 1.0 - (-dt * 14.0).exp();
            let ease_hover = 1.0 - (-dt * 20.0).exp();
            let ease_press = 1.0 - (-dt * 28.0).exp();
            let ease_thumb = 1.0 - (-dt * 22.0).exp();

            let mut active = false;
            if self.reduced_motion {
                self.visual_frac = target_frac;
                self.preset_thumb = target_thumb;
                self.shimmer_phase = 0.35;
                for i in 1..self.hover_alpha.len() {
                    self.hover_alpha[i] = if hover as usize == i { 1.0 } else { 0.0 };
                    self.press_scale[i] = if pressed as usize == i && hover as usize == i { 0.985 } else { 1.0 };
                }
                return false;
            }

            let df = target_frac - self.visual_frac;
            if df.abs() < 0.0008 {
                self.visual_frac = target_frac;
            } else {
                self.visual_frac += df * ease_frac;
                active = true;
            }

            let dt_thumb = target_thumb - self.preset_thumb;
            if dt_thumb.abs() < 0.003 {
                self.preset_thumb = target_thumb;
            } else {
                self.preset_thumb += dt_thumb * ease_thumb;
                active = true;
            }

            for i in 1..self.hover_alpha.len() {
                let th = if hover as usize == i { 1.0 } else { 0.0 };
                let dh = th - self.hover_alpha[i];
                if dh.abs() < 0.008 {
                    self.hover_alpha[i] = th;
                } else {
                    self.hover_alpha[i] += dh * ease_hover;
                    active = true;
                }
                let tp = if pressed as usize == i && hover as usize == i { 0.98 } else { 1.0 };
                let dp = tp - self.press_scale[i];
                if dp.abs() < 0.0008 {
                    self.press_scale[i] = tp;
                } else {
                    self.press_scale[i] += dp * ease_press;
                    active = true;
                }
            }

            if indeterminate && !paused {
                self.shimmer_phase = (self.shimmer_phase + dt * 0.62) % 1.0;
                active = true;
            }
            active
        }
    }

    static MOTION: Mutex<(MotionState, Option<Instant>, bool)> = Mutex::new((
        MotionState {
            visual_frac: 0.0,
            hover_alpha: [0.0; 9],
            press_scale: [1.0; 9],
            preset_thumb: 3.0,
            shimmer_phase: 0.0,
            reduced_motion: false,
            last_step: 0,
            initialized: false,
        },
        None,
        false,
    ));

    fn target_progress_frac(p: &Progress) -> (f32, bool) {
        if p.finished && (p.total > 0 || p.named.is_some()) {
            (1.0, false)
        } else if p.total > 0 {
            ((p.done.min(p.total) as f32 / p.total as f32).clamp(0.0, 1.0), false)
        } else {
            (0.0, !p.finished)
        }
    }

    /// Commits a button release only when the pointer stayed over the same button pressed down
    /// (supports cancel-by-dragging-away).
    pub(super) fn release_action(pressed: u8, released_over: u8) -> u8 {
        if pressed != 0 && pressed == released_over { pressed } else { 0 }
    }

    /// `a` towards `b` by `t` (0 to 1).
    fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
        let t = t.clamp(0.0, 1.0);
        let m = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
        (m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
    }

    /// GDI's COLORREF.
    fn col((r, g, b): Rgb) -> u32 {
        u32::from(r) | u32::from(g) << 8 | u32::from(b) << 16
    }

    /// Packs `Rgb` into a top-down 32-bit DIBSection pixel (`0x00RRGGBB`, little-endian BGRA).
    #[inline]
    fn bgra((r, g, b): Rgb) -> u32 {
        u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b)
    }

    /// Blends `c` over DIB pixel `dst` with coverage `alpha` in `0.0..=1.0`.
    #[inline]
    fn blend_pixel(dst: &mut u32, (r, g, b): Rgb, alpha: f32) {
        if alpha <= 0.0 {
            return;
        }
        if alpha >= 0.999 {
            *dst = bgra((r, g, b));
            return;
        }
        let inv = 1.0 - alpha;
        let dr = ((*dst >> 16) & 0xFF) as f32;
        let dg = ((*dst >> 8) & 0xFF) as f32;
        let db = (*dst & 0xFF) as f32;
        let nr = (dr * inv + f32::from(r) * alpha).round().clamp(0.0, 255.0) as u32;
        let ng = (dg * inv + f32::from(g) * alpha).round().clamp(0.0, 255.0) as u32;
        let nb = (db * inv + f32::from(b) * alpha).round().clamp(0.0, 255.0) as u32;
        *dst = nr << 16 | ng << 8 | nb;
    }

    /// Scales rectangle `r` around its geometric center by `scale` (for tactile `0.98` press).
    fn scale_rect((x0, y0, x1, y1): (f32, f32, f32, f32), scale: f32) -> (f32, f32, f32, f32) {
        if (scale - 1.0).abs() < 1e-4 {
            return (x0, y0, x1, y1);
        }
        let cx = (x0 + x1) * 0.5;
        let cy = (y0 + y1) * 0.5;
        let hx = (x1 - x0) * 0.5 * scale;
        let hy = (y1 - y0) * 0.5 * scale;
        (cx - hx, cy - hy, cx + hx, cy + hy)
    }

    /// Software anti-aliased surface over a 32-bit top-down DIBSection buffer.
    struct Surface<'a> {
        pixels: &'a mut [u32],
        w: i32,
        h: i32,
    }

    impl<'a> Surface<'a> {
        fn new(pixels: &'a mut [u32], w: i32, h: i32) -> Self {
            Self { pixels, w, h }
        }

        fn fill_rect(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, c: Rgb) {
            let (x0, x1) = (x0.clamp(0, self.w), x1.clamp(0, self.w));
            let (y0, y1) = (y0.clamp(0, self.h), y1.clamp(0, self.h));
            if x0 >= x1 || y0 >= y1 {
                return;
            }
            let packed = bgra(c);
            let stride = self.w as usize;
            for y in y0..y1 {
                let row = y as usize * stride;
                self.pixels[row + x0 as usize..row + x1 as usize].fill(packed);
            }
        }

        fn blend_rect(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, c: Rgb, alpha: f32) {
            let (x0, x1) = (x0.clamp(0, self.w), x1.clamp(0, self.w));
            let (y0, y1) = (y0.clamp(0, self.h), y1.clamp(0, self.h));
            if x0 >= x1 || y0 >= y1 || alpha <= 0.0 {
                return;
            }
            let stride = self.w as usize;
            for y in y0..y1 {
                let row = y as usize * stride;
                for x in x0..x1 {
                    blend_pixel(&mut self.pixels[row + x as usize], c, alpha);
                }
            }
        }

        /// Horizontal specular hairline fading symmetrically from `peak_alpha` at center to `0` at edges.
        fn specular_line(&mut self, x0: i32, y: i32, x1: i32, height: i32, c: Rgb, peak_alpha: f32) {
            let (cx0, cx1) = (x0.clamp(0, self.w), x1.clamp(0, self.w));
            let (cy0, cy1) = (y.clamp(0, self.h), (y + height).clamp(0, self.h));
            if cx0 >= cx1 || cy0 >= cy1 || peak_alpha <= 0.0 {
                return;
            }
            let mid = (x0 + x1) as f32 * 0.5;
            let half = ((x1 - x0) as f32 * 0.5).max(1.0);
            let stride = self.w as usize;
            for x in cx0..cx1 {
                let d = ((x as f32 + 0.5 - mid).abs() / half).clamp(0.0, 1.0);
                let falloff = (1.0 - d * d).powi(2);
                let a = peak_alpha * falloff;
                if a > 0.002 {
                    for py in cy0..cy1 {
                        blend_pixel(&mut self.pixels[py as usize * stride + x as usize], c, a);
                    }
                }
            }
        }

        /// Anti-aliased filled circle (status indicator dot).
        fn circle(&mut self, cx: f32, cy: f32, r: f32, c: Rgb, alpha: f32) {
            let pad = (r + 1.5).ceil() as i32;
            let px0 = (cx.floor() as i32 - pad).max(0);
            let px1 = (cx.ceil() as i32 + pad + 1).min(self.w);
            let py0 = (cy.floor() as i32 - pad).max(0);
            let py1 = (cy.ceil() as i32 + pad + 1).min(self.h);
            let stride = self.w as usize;
            for py in py0..py1 {
                let fy = py as f32 + 0.5;
                for px in px0..px1 {
                    let fx = px as f32 + 0.5;
                    let cov = (r + 0.5 - (fx - cx).hypot(fy - cy)).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        blend_pixel(&mut self.pixels[py as usize * stride + px as usize], c, cov * alpha);
                    }
                }
            }
        }

        /// Anti-aliased SDF rounded rectangle, filled horizontally from `left` to `right` (or
        /// outlined `line` pixels thick when `line` is `Some`), optionally clipped to `[clip_x0, clip_x1]`.
        #[allow(clippy::too_many_arguments)]
        fn round_rect(
            &mut self,
            (x0, y0, x1, y1): (f32, f32, f32, f32),
            radius: f32,
            left: Rgb,
            right: Rgb,
            alpha: f32,
            line: Option<f32>,
            clip_x: Option<(f32, f32)>,
        ) {
            let r = radius.min((x1 - x0) * 0.5).min((y1 - y0) * 0.5).max(0.0);
            let (cx, cy) = ((x0 + x1) * 0.5, (y0 + y1) * 0.5);
            let (hx, hy) = ((x1 - x0) * 0.5 - r, (y1 - y0) * 0.5 - r);
            let span = (x1 - x0).max(1.0);
            let (min_x, max_x) = clip_x.map_or((x0, x1), |(a, b)| (a.max(x0), b.min(x1)));
            if min_x >= max_x || alpha <= 0.0 {
                return;
            }
            let py0 = ((y0.floor() as i32) - 1).max(0);
            let py1 = ((y1.ceil() as i32) + 1).min(self.h);
            let px0 = ((min_x.floor() as i32) - 1).max(0);
            let px1 = ((max_x.ceil() as i32) + 1).min(self.w);
            let stride = self.w as usize;
            for py in py0..py1 {
                let fy = py as f32 + 0.5;
                let qy = (fy - cy).abs() - hy;
                for px in px0..px1 {
                    let fx = px as f32 + 0.5;
                    let clip_cover = clip_x.map_or(1.0, |(a, b)| (fx - a + 0.5).clamp(0.0, 1.0) * (b - fx + 0.5).clamp(0.0, 1.0));
                    if clip_cover <= 0.0 {
                        continue;
                    }
                    let qx = (fx - cx).abs() - hx;
                    let outside = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;
                    let inside = (0.5 - outside).clamp(0.0, 1.0);
                    let cover = match line {
                        None => inside,
                        Some(l) => inside * (0.5 + outside + l).clamp(0.0, 1.0),
                    } * clip_cover;
                    if cover > 0.0 {
                        let t = ((fx - x0) / span).clamp(0.0, 1.0);
                        blend_pixel(&mut self.pixels[py as usize * stride + px as usize], mix(left, right, t), cover * alpha);
                    }
                }
            }
        }

        /// Anti-aliased capsule segment from `(x0, y0)` to `(x1, y1)` with half-width `half_w`.
        fn segment(&mut self, (x0, y0): (f32, f32), (x1, y1): (f32, f32), half_w: f32, c: Rgb) {
            let pad = half_w + 1.5;
            let px0 = (x0.min(x1) - pad).floor().max(0.0) as i32;
            let px1 = (x0.max(x1) + pad).ceil().min(self.w as f32) as i32;
            let py0 = (y0.min(y1) - pad).floor().max(0.0) as i32;
            let py1 = (y0.max(y1) + pad).ceil().min(self.h as f32) as i32;
            let (vx, vy) = (x1 - x0, y1 - y0);
            let len_sq = (vx * vx + vy * vy).max(1e-6);
            let stride = self.w as usize;
            for py in py0..py1 {
                let fy = py as f32 + 0.5;
                for px in px0..px1 {
                    let fx = px as f32 + 0.5;
                    let t = (((fx - x0) * vx + (fy - y0) * vy) / len_sq).clamp(0.0, 1.0);
                    let dist = (fx - (x0 + vx * t)).hypot(fy - (y0 + vy * t));
                    let a = (half_w + 0.5 - dist).clamp(0.0, 1.0);
                    if a > 0.0 {
                        blend_pixel(&mut self.pixels[py as usize * stride + px as usize], c, a);
                    }
                }
            }
        }

        /// Procedural anti-aliased Solstice VI Solar-Eclipse Emblem in restrained warm-titanium
        /// and brushed solar-gold (zero garish neon/magenta).
        fn draw_solstice_emblem(&mut self, cx: f32, cy: f32, radius: f32, t: &Theme) {
            if radius < 2.0 {
                return;
            }
            let pad = (radius * 1.30).ceil() as i32;
            let x0 = (cx.floor() as i32 - pad).max(0);
            let x1 = (cx.ceil() as i32 + pad + 1).min(self.w);
            let y0 = (cy.floor() as i32 - pad).max(0);
            let y1 = (cy.ceil() as i32 + pad + 1).min(self.h);
            if x0 >= x1 || y0 >= y1 {
                return;
            }
            let solar = t.accent;
            let gold = t.accent_hi;
            let crest = t.lift;
            let r_out = radius;
            let r_in = radius * 0.62;
            let hy = cy + radius * 0.12;
            let gap = (radius * 0.16).max(1.5);
            let beam_hx = radius * 1.14;
            let beam_hy = (radius * 0.09).max(0.95);
            let ec_cx = cx + radius * 0.12;
            let ec_cy = cy + radius * 0.085;
            let ec_r = r_in;
            let stride = self.w as usize;
            for py in y0..y1 {
                let fy = py as f32 + 0.5;
                for px in x0..x1 {
                    let fx = px as f32 + 0.5;
                    let dx = fx - cx;
                    let dy = fy - cy;
                    let dist = dx.hypot(dy);
                    let dst = &mut self.pixels[py as usize * stride + px as usize];
                    // Upper brushed titanium-gold eclipse crescent arch above horizon split.
                    if fy < hy {
                        let ec_d = (fx - ec_cx).hypot(fy - ec_cy) - ec_r;
                        let ring_sdf = (dist - r_out).max((r_in - dist).max(-ec_d));
                        let arch_sdf = ring_sdf.max(fy - (hy - gap * 0.55));
                        let a = (0.5 - arch_sdf).clamp(0.0, 1.0);
                        if a > 0.0 {
                            let tx = ((dx + r_out) / (2.0 * r_out)).clamp(0.0, 1.0);
                            let mut c = mix(solar, gold, tx * 0.85);
                            let hi = (1.0 - (dx + radius * 0.12).hypot(dy + radius * 0.76) / (radius * 0.82)).clamp(0.0, 1.0);
                            c = mix(c, crest, hi * 0.50);
                            blend_pixel(dst, c, a);
                        }
                    }
                    // Lower quiet reflection arc below horizon.
                    if fy > hy {
                        let low_sdf = (dist - r_out).max((r_in + radius * 0.09) - dist).max((hy + gap * 0.65) - fy);
                        let a = (0.5 - low_sdf).clamp(0.0, 1.0);
                        if a > 0.0 {
                            let tx = ((dx + r_out) / (2.0 * r_out)).clamp(0.0, 1.0);
                            blend_pixel(dst, mix(solar, gold, tx * 0.45), a * 0.46);
                        }
                    }
                    // Crisp horizontal pill horizon beam.
                    let qx = dx.abs() - (beam_hx - beam_hy).max(0.0);
                    let qy = (fy - hy).abs();
                    let beam_sdf = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - beam_hy;
                    let ba = (0.5 - beam_sdf).clamp(0.0, 1.0);
                    if ba > 0.0 {
                        let center = (1.0 - dx.abs() / beam_hx.max(1.0)).clamp(0.0, 1.0);
                        blend_pixel(dst, mix(solar, crest, center.powf(0.75)), ba);
                    }
                }
            }
        }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn dpi() -> i32 {
        // SAFETY: a plain query.
        (unsafe { GetDpiForSystem() } as i32).max(96)
    }

    fn scaled(v: i32) -> i32 {
        v * dpi() / 96
    }

    fn scaled_f(v: f32) -> f32 {
        v * dpi() as f32 / 96.0
    }

    fn rect(at: [i32; 4]) -> RECT {
        RECT { left: scaled(at[0]), top: scaled(at[1]), right: scaled(at[2]), bottom: scaled(at[3]) }
    }

    fn frect(at: [i32; 4]) -> (f32, f32, f32, f32) {
        let r = rect(at);
        (r.left as f32, r.top as f32, r.right as f32, r.bottom as f32)
    }

    /// Right-aligned header pill rect sized to `tag` plus status dot.
    fn header_pill(tag: &str) -> [i32; 4] {
        let text_w = label_width(tag, FontKind::Ui, 10, 600, 1);
        let pill_w = (text_w + 30).max(94);
        let right = SIZE.0 - MARGIN;
        [right - pill_w, 24, right, 46]
    }

    /// The button at a point of the client area (pixels): 1 play now, 2 quit, 3 to 6 the load
    /// presets, 7 pause or resume, 8 the "start the game when done" box, 0 none.
    fn button_at(x: i32, y: i32) -> u8 {
        let inside = |r: RECT| x >= r.left && x < r.right && y >= r.top && y < r.bottom;
        let (play, quit) = buttons();
        if inside(rect(play)) {
            1
        } else if inside(rect(quit)) {
            2
        } else if look().check && inside(rect(check_places().1)) {
            8
        } else if extra() > 0 {
            if let Some(i) = (0..PRESETS.len()).find(|&i| inside(rect(preset(i)))) {
                3 + i as u8
            } else if inside(rect(PAUSE)) {
                7
            } else {
                0
            }
        } else {
            0
        }
    }

    /// A load preset or the pause button was pressed.
    fn pressed_control(button: u8) {
        match button {
            3..=6 => control(Control::Limit(PRESETS[button as usize - 3])),
            _ if PAUSED.load(Ordering::Relaxed) => control(Control::Go),
            _ => control(Control::Pause),
        }
    }

    /// Draws the primary solar-gold CTA or calm obsidian secondary button with smooth hover blend
    /// and tactile `scale(0.98)` press compression.
    #[allow(clippy::too_many_arguments)]
    fn draw_button_bg(
        surf: &mut Surface<'_>,
        t: &Theme,
        at: [i32; 4],
        radius_dp: f32,
        primary: bool,
        ice_accent: bool,
        hover_t: f32,
        scale: f32,
    ) {
        let fr = scale_rect(frect(at), scale);
        let radius = scaled_f(radius_dp) * scale;
        let stroke = scaled_f(1.0).max(1.0);
        let pressed = scale < 0.995;
        if primary {
            let lift = if pressed { -0.04 } else { 0.14 * hover_t };
            let a = if lift >= 0.0 { mix(t.accent, t.lift, lift) } else { mix(t.accent, t.bg, -lift) };
            let b = if lift >= 0.0 { mix(t.accent_hi, t.lift, lift) } else { mix(t.accent_hi, t.bg, -lift) };
            surf.round_rect(fr, radius, a, b, 1.0, None, None);
            surf.round_rect(fr, radius, t.lift, t.lift, 0.24 + 0.10 * hover_t, Some(stroke), None);
        } else if ice_accent {
            let fill = if pressed { t.surface_press } else { mix(t.surface, t.surface_hi, hover_t) };
            surf.round_rect(fr, radius, fill, fill, 1.0, None, None);
            surf.round_rect(fr, radius, t.ice, t.ice, 0.45 + 0.20 * hover_t, Some(stroke), None);
        } else {
            let fill = if pressed { t.surface_press } else { mix(t.surface, t.surface_hi, hover_t) };
            let edge_alpha = t.hairline_alpha + (t.focus_alpha - t.hairline_alpha) * hover_t;
            surf.round_rect(fr, radius, fill, fill, 1.0, None, None);
            surf.round_rect(fr, radius, t.hairline, t.hairline, edge_alpha, Some(stroke), None);
        }
    }

    /// Draws the vector checkbox (`on`: filled solar-gold + crisp obsidian tick; tactile press scale).
    fn draw_check_bg(surf: &mut Surface<'_>, t: &Theme, on: bool, hover_t: f32, scale: f32) {
        let (box_at, _) = check_places();
        let fr = scale_rect(frect(box_at), scale);
        let radius = scaled_f(5.0) * scale;
        let stroke = scaled_f(1.1).max(1.0);
        if on {
            let a = mix(t.accent, t.lift, 0.12 * hover_t);
            let b = mix(t.accent_hi, t.lift, 0.12 * hover_t);
            surf.round_rect(fr, radius, a, b, 1.0, None, None);
            let (w, h) = (fr.2 - fr.0, fr.3 - fr.1);
            let pt = |fx: f32, fy: f32| (fr.0 + w * fx, fr.1 + h * fy);
            let p0 = pt(0.24, 0.53);
            let p1 = pt(0.43, 0.71);
            let p2 = pt(0.76, 0.33);
            let hw = scaled_f(1.0).max(1.0);
            surf.segment(p0, p1, hw, t.on_accent);
            surf.segment(p1, p2, hw, t.on_accent);
        } else {
            let fill = mix(t.surface, t.surface_hi, hover_t);
            let edge_alpha = t.hairline_alpha + (t.focus_alpha - t.hairline_alpha) * hover_t;
            surf.round_rect(fr, radius, fill, fill, 1.0, None, None);
            surf.round_rect(fr, radius, t.hairline, t.hairline, edge_alpha, Some(stroke), None);
        }
    }

    /// # Safety
    /// `dc` is a device context to draw into.
    #[allow(clippy::too_many_arguments)]
    unsafe fn text(
        dc: HDC,
        what: &str,
        at: [i32; 4],
        kind: FontKind,
        size: i32,
        weight: i32,
        colour: Rgb,
        format: u32,
        spacing: i32,
    ) {
        // SAFETY: `dc` is valid; `f` and `w` live across `CreateFontW` and `DrawTextW`;
        // GDI state is restored and the temporary font object deleted before returning.
        unsafe {
            let f = face_for(kind);
            let font = CreateFontW(-scaled(size), 0, 0, 0, weight, 0, 0, 0, 1, 0, 0, 5, 0, f.as_ptr());
            let old = SelectObject(dc, font);
            SetTextColor(dc, col(colour));
            SetTextCharacterExtra(dc, scaled(spacing));
            let mut r = rect(at);
            let w = wide(what);
            DrawTextW(dc, w.as_ptr(), -1, &mut r, format | DT_SINGLELINE | DT_NOPREFIX);
            SetTextCharacterExtra(dc, 0);
            SelectObject(dc, old);
            DeleteObject(font);
        }
    }

    /// What the window shows: everything [`paint`] reads, so a test can draw any state.
    pub(super) struct View {
        pub(super) progress: Progress,
        pub(super) log: String,
        pub(super) resume: String,
        /// The button under the pointer ([`button_at`]).
        pub(super) hover: u8,
        pub(super) load: usize,
        pub(super) paused: bool,
        pub(super) start_when_done: bool,
        pub(super) motion: MotionState,
        pub(super) now: Instant,
    }

    impl View {
        fn current(hwnd: HWND) -> View {
            let p = progress();
            let hover = HOVER.load(Ordering::Relaxed);
            let pressed = PRESSED.load(Ordering::Relaxed);
            let load = LOAD.load(Ordering::Relaxed);
            let paused = PAUSED.load(Ordering::Relaxed);
            let now = Instant::now();
            let (target_frac, indeterminate) = target_progress_frac(&p);
            let motion = {
                let mut guard = super::lock(&MOTION);
                let dt = guard.1.map_or(0.0, |prev| now.duration_since(prev).as_secs_f32());
                guard.1 = Some(now);
                let animating = guard.0.step(dt, p.step, target_frac, indeterminate, paused, hover, pressed, preset_index(load));
                if guard.2 != animating && !hwnd.is_null() {
                    guard.2 = animating;
                    let period = if animating { TIMER_ANIM_MS } else { TIMER_IDLE_MS };
                    // SAFETY: `hwnd` is the live window on this UI thread.
                    unsafe { SetTimer(hwnd, 1, period, None) };
                }
                guard.0.clone()
            };
            View {
                progress: p,
                log: super::lock(&super::LOG_PATH).clone(),
                resume: super::lock(&super::RESUME).clone(),
                hover,
                load,
                paused,
                start_when_done: START_WHEN_DONE.load(Ordering::Relaxed),
                motion,
                now,
            }
        }
    }

    /// Renders all 2027 Solstice Obsidian Pro vector chrome into a 32-bit BGRA pixel buffer.
    pub(super) fn paint_chrome(pixels: &mut [u32], w: i32, h: i32, t: &Theme, v: &View) {
        let mut surf = Surface::new(pixels, w, h);
        let p = &v.progress;
        let right = SIZE.0 - MARGIN;
        let stroke = scaled_f(1.0).max(1.0);

        // True deep obsidian canvas (#07080A in dark mode).
        surf.fill_rect(0, 0, w, h, t.bg);
        // Subtle 1px translucent outer edge + soft centered top specular light catch.
        let b = scaled(1).max(1);
        surf.blend_rect(0, 0, w, b, t.hairline, t.hairline_alpha);
        surf.blend_rect(0, h - b, w, h, t.hairline, t.hairline_alpha);
        surf.blend_rect(0, 0, b, h, t.hairline, t.hairline_alpha);
        surf.blend_rect(w - b, 0, w, h, t.hairline, t.hairline_alpha);
        surf.specular_line(w / 10, 0, w - w / 10, b, t.accent_hi, 0.34);

        // Procedural Solstice VI Solar-Eclipse Emblem beside header title.
        surf.draw_solstice_emblem(scaled_f(MARGIN as f32 + 12.0), scaled_f(35.0), scaled_f(11.5), t);

        // Right-aligned status pill (`SOLSTICE VI`) with calm 5px status dot.
        let tag = edition_tag_for(crate::header::build_name());
        let pill = header_pill(&tag);
        let pill_f = frect(pill);
        let pill_r = (pill_f.3 - pill_f.1) * 0.5;
        surf.round_rect(pill_f, pill_r, t.surface, t.surface, 1.0, None, None);
        surf.round_rect(pill_f, pill_r, t.hairline, t.hairline, t.hairline_alpha, Some(stroke), None);
        let dot_col = if p.finished {
            t.mint
        } else if v.paused {
            t.ice
        } else {
            t.accent_hi
        };
        surf.circle(pill_f.0 + scaled_f(11.5), (pill_f.1 + pill_f.3) * 0.5, scaled_f(2.6), dot_col, 1.0);

        // Elevated obsidian progress card (#0D0F14) with 1px translucent hairline + top specular edge.
        let card = frect([MARGIN, 64, right, 166]);
        let card_r = scaled_f(12.0);
        surf.round_rect(card, card_r, t.surface, t.surface, 1.0, None, None);
        surf.round_rect(card, card_r, t.hairline, t.hairline, t.hairline_alpha, Some(stroke), None);
        surf.specular_line(card.0 as i32 + scaled(14), card.1 as i32, card.2 as i32 - scaled(14), b, t.hairline, t.specular_alpha);

        // Precision 7px pill progress track + smooth interpolated fill.
        let card_l = MARGIN + 18;
        let card_r_x = right - 18;
        let bar = frect([card_l, 112, card_r_x, 119]);
        let bar_r = (bar.3 - bar.1) * 0.5;
        surf.round_rect(bar, bar_r, t.track, t.track, 1.0, None, None);

        let (target_frac, indeterminate) = target_progress_frac(p);
        let frac = if v.motion.initialized { v.motion.visual_frac } else { target_frac };
        if indeterminate {
            let span = bar.2 - bar.0;
            if v.motion.reduced_motion || v.paused {
                let c = if v.paused { t.ice } else { t.accent };
                surf.round_rect(bar, bar_r, c, c, 0.35, None, Some((bar.0, bar.0 + span * 0.22)));
            } else {
                let pill_w = span * 0.24;
                let travel = span + pill_w;
                let x0 = bar.0 - pill_w + travel * v.motion.shimmer_phase;
                let x1 = x0 + pill_w;
                surf.round_rect(bar, bar_r, t.accent, t.accent_hi, 0.85, None, Some((x0, x1)));
            }
        } else if frac > 0.001 {
            let fill_w = ((bar.2 - bar.0) * frac).max(bar_r * 1.8).min(bar.2 - bar.0);
            let clip_x1 = bar.0 + fill_w;
            let (left_c, right_c) = if p.finished {
                (mix(t.mint, t.accent_hi, 0.12), t.mint)
            } else if v.paused {
                (mix(t.ice, t.surface_hi, 0.15), t.ice)
            } else {
                (t.accent, t.accent_hi)
            };
            surf.round_rect(bar, bar_r, left_c, right_c, 1.0, None, Some((bar.0, clip_x1)));
            // Subtle luminous leading tip while actively compiling.
            if !p.finished && !v.paused && frac < 0.995 {
                let glint_w = scaled_f(6.0);
                surf.round_rect(bar, bar_r, right_c, t.lift, 0.55, None, Some(((clip_x1 - glint_w).max(bar.0), clip_x1)));
            }
        }
        surf.round_rect(bar, bar_r, t.hairline, t.hairline, t.hairline_alpha, Some(stroke), None);

        // Optional CPU load segmented pill rail + Pause/Resume chip.
        if extra() > 0 {
            let rail = frect(RAIL);
            let rail_r = scaled_f(9.0);
            surf.round_rect(rail, rail_r, t.track, t.track, 1.0, None, None);
            surf.round_rect(rail, rail_r, t.hairline, t.hairline, t.hairline_alpha, Some(stroke), None);

            // Subtle hover highlight on non-active segments.
            let active_idx = preset_index(v.load);
            for i in 0..PRESETS.len() {
                let ht = v.motion.hover_alpha[3 + i];
                if i != active_idx && ht > 0.01 {
                    let sr = scale_rect(frect(preset(i)), v.motion.press_scale[3 + i]);
                    surf.round_rect(sr, scaled_f(6.5), t.surface, t.surface, ht * 0.85, None, None);
                }
            }

            // Smooth sliding active thumb pill across the segmented rail.
            let thumb_pos = if v.motion.initialized { v.motion.preset_thumb } else { active_idx as f32 };
            let p0 = frect(preset(0));
            let p_last = frect(preset(PRESETS.len() - 1));
            let seg_step = (p_last.0 - p0.0) / (PRESETS.len() - 1) as f32;
            let seg_w = p0.2 - p0.0;
            let tx0 = p0.0 + seg_step * thumb_pos;
            let thumb_rect = scale_rect((tx0, p0.1, tx0 + seg_w, p0.3), v.motion.press_scale[3 + active_idx]);
            surf.round_rect(thumb_rect, scaled_f(6.5), t.surface_hi, t.surface_hi, 1.0, None, None);
            surf.round_rect(thumb_rect, scaled_f(6.5), t.hairline, t.hairline, t.focus_alpha, Some(stroke), None);
            // Restrained 2px solar-gold indicator tick centered at bottom of active thumb.
            let ind_hw = seg_w * 0.22;
            let ind_cx = (thumb_rect.0 + thumb_rect.2) * 0.5;
            let ind_h = scaled_f(2.0).max(2.0);
            let ind = (ind_cx - ind_hw, thumb_rect.3 - ind_h - scaled_f(1.5), ind_cx + ind_hw, thumb_rect.3 - scaled_f(1.5));
            surf.round_rect(ind, ind_h * 0.5, t.accent, t.accent_hi, 0.95, None, None);

            draw_button_bg(&mut surf, t, PAUSE, 8.0, false, v.paused, v.motion.hover_alpha[7], v.motion.press_scale[7]);
        }

        // Subtle hairline above footer when controls are not shown.
        if extra() == 0 {
            let fy = scaled(199);
            surf.blend_rect(scaled(MARGIN), fy, scaled(right), fy + b, t.hairline, t.divider_alpha);
        }

        // Checkbox.
        if look().check {
            draw_check_bg(&mut surf, t, v.start_when_done, v.motion.hover_alpha[8], v.motion.press_scale[8]);
        }

        // Action buttons: calm obsidian Quit + refined solar-gold Play now.
        let (play, quit) = buttons();
        draw_button_bg(&mut surf, t, play, 8.0, true, false, v.motion.hover_alpha[1], v.motion.press_scale[1]);
        draw_button_bg(&mut surf, t, quit, 8.0, false, false, v.motion.hover_alpha[2], v.motion.press_scale[2]);
    }

    /// Draws all GDI text layers cleanly on top of the vector DIB buffer.
    ///
    /// # Safety
    /// `dc` is a valid device context backed by the DIB canvas of `client`'s size.
    unsafe fn paint_labels(dc: HDC, t: &Theme, v: &View) {
        let p = &v.progress;
        let about = if v.hover == 1 { super::tr(look().play_about) } else { super::tr(look().about) };
        let m = display_metrics(p, v.now, &v.resume, v.paused, about);
        let hover = v.hover;
        let right = SIZE.0 - MARGIN;
        let card_l = MARGIN + 18;
        let card_r_x = right - 18;
        let tag = edition_tag_for(crate::header::build_name());
        let pill = header_pill(&tag);

        // SAFETY: `dc` is the caller's live DIB memory DC; all helpers restore and delete their GDI objects.
        unsafe {
            SetBkMode(dc, 1);

            // Header: clean sentence/title case Display title + right status pill.
            text(dc, super::tr(look().title), [MARGIN + 32, 18, pill[0] - 12, 52], FontKind::Display, 18, 600, t.text, DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS, 0);
            text(dc, &tag, [pill[0] + 19, pill[1], pill[2] - 10, pill[3]], FontKind::Ui, 10, 600, t.label, DT_LEFT | DT_VCENTER, 1);

            // Progress card: step title (left) + tabular percentage hero (right).
            let step_colour = if p.finished { t.mint } else { t.text };
            text(dc, &m.step_title, [card_l, 78, card_r_x - 76, 102], FontKind::Ui, 13, 600, step_colour, DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS, 0);
            let pct_colour = if p.finished {
                t.mint
            } else if v.paused {
                t.ice
            } else {
                t.text
            };
            text(dc, &m.pct_badge, [card_r_x - 74, 76, card_r_x, 102], FontKind::Mono, 15, 700, pct_colour, DT_RIGHT | DT_VCENTER, 0);

            // Progress card: tabular counters (left) + elapsed / ETA (right).
            text(dc, &m.count_left, [card_l, 130, card_l + 270, 152], FontKind::Mono, 12, 400, t.label, DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS, 0);
            if !m.timing_right.is_empty() {
                let time_col = if p.finished {
                    t.mint
                } else if v.paused {
                    t.ice
                } else {
                    t.muted
                };
                text(dc, &m.timing_right, [card_l + 250, 130, card_r_x, 152], FontKind::Mono, 12, 400, time_col, DT_RIGHT | DT_VCENTER | DT_END_ELLIPSIS, 0);
            }

            // Single calm 1-line status strip (high-signal; cuts multi-sentence helper clutter).
            let status_col = match m.status_kind {
                StatusKind::Quiet => t.muted,
                StatusKind::Notice => t.amber,
                StatusKind::Paused => t.ice,
            };
            text(dc, &m.status_line, [MARGIN, 174, right, 194], FontKind::Ui, 12, 400, status_col, DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS, 0);

            // Optional CPU load segmented rail + Pause/Resume chip.
            if extra() > 0 {
                let (load, paused) = (v.load, v.paused);
                let now_label = if paused {
                    super::tr_format("preload.load_paused", &[&load])
                } else if load >= 100 {
                    super::tr("preload.load_max").to_string()
                } else {
                    super::tr_format("preload.load_now", &[&load])
                };
                text(dc, &now_label, [MARGIN, 200, right, 218], FontKind::Ui, 11, 600, t.muted, DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS, 0);
                for (i, preset_pct) in PRESETS.iter().enumerate() {
                    let label = if *preset_pct >= 100 {
                        super::tr("preload.load_max_button").to_string()
                    } else {
                        format!("{preset_pct}%")
                    };
                    let active = load == *preset_pct;
                    let hot = hover as usize == 3 + i;
                    let ink = if active { t.text } else if hot { t.text } else { t.muted };
                    let kind = if *preset_pct >= 100 { FontKind::Ui } else { FontKind::Mono };
                    text(dc, &label, preset(i), kind, 11, if active { 600 } else { 400 }, ink, DT_CENTER | DT_VCENTER, 0);
                }
                let pause_label = super::tr(if paused { "preload.resume_button" } else { "preload.pause" });
                let pause_ink = if paused { t.ice } else if hover == 7 { t.text } else { t.label };
                text(dc, pause_label, PAUSE, FontKind::Ui, 12, 600, pause_ink, DT_CENTER | DT_VCENTER, 0);
            }

            // Checkbox label.
            if look().check {
                let (box_at, row) = check_places();
                let label = [box_at[2] + 10, row[1], row[2], row[3]];
                let ink = if hover == 8 || v.start_when_done { t.text } else { t.label };
                text(dc, super::tr("preload.start_when_done"), label, FontKind::Ui, 12, 400, ink, DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS, 0);
            }

            // Action buttons.
            let (play, quit) = buttons();
            text(dc, super::tr(look().play), play, FontKind::Ui, BIG, 600, t.on_accent, DT_CENTER | DT_VCENTER, 0);
            let quit_ink = if hover == 2 { t.text } else { t.label };
            text(dc, super::tr("preload.quit"), quit, FontKind::Ui, BIG, 600, quit_ink, DT_CENTER | DT_VCENTER, 0);

            // Whisper-quiet log path footer.
            if !v.log.is_empty() {
                let shown = super::tr_format("preload.log", &[&v.log]);
                text(dc, &shown, [MARGIN, 254 + extra(), right, 274 + extra()], FontKind::Mono, 10, 400, t.muted, DT_LEFT | DT_VCENTER | DT_PATH_ELLIPSIS, 0);
            }
        }
    }

    /// # Safety
    /// `dc` is the window's device context and `client` its client area.
    pub(super) unsafe fn paint(dc: HDC, client: &RECT, v: &View) {
        let (w, h) = (client.right.max(1), client.bottom.max(1));
        // SAFETY: `dc` is valid for the call; DIBSection memory is valid until `bitmap` is deleted,
        // selected out before deletion, and `BitBlt` copies the completed frame in one flicker-free blit.
        unsafe {
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..std::mem::zeroed()
            };
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let mem = CreateCompatibleDC(dc);
            let bitmap = CreateDIBSection(mem, &info, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
            if bitmap.is_null() || bits.is_null() {
                DeleteDC(mem);
                return;
            }
            let old = SelectObject(mem, bitmap);
            let pixels = std::slice::from_raw_parts_mut(bits.cast::<u32>(), (w * h) as usize);
            let t = theme();
            paint_chrome(pixels, w, h, t, v);
            paint_labels(mem, t, v);
            GdiFlush();
            BitBlt(dc, 0, 0, w, h, mem, 0, 0, SRCCOPY);
            SelectObject(mem, old);
            DeleteObject(bitmap);
            DeleteDC(mem);
        }
    }

    unsafe extern "system" fn proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        let point = || ((lparam & 0xFFFF) as i16 as i32, (lparam >> 16 & 0xFFFF) as i16 as i32);
        // SAFETY: called on the window's owning UI thread with valid `hwnd`.
        unsafe {
            match message {
                WM_ERASEBKGND => return 1,
                WM_PAINT => {
                    let mut ps: PAINTSTRUCT = std::mem::zeroed();
                    let dc = BeginPaint(hwnd, &mut ps);
                    let mut client: RECT = std::mem::zeroed();
                    GetClientRect(hwnd, &mut client);
                    paint(dc, &client, &View::current(hwnd));
                    EndPaint(hwnd, &ps);
                    return 0;
                }
                WM_TIMER => {
                    let p = progress();
                    let shown = SHOWN.load(Ordering::Relaxed);
                    if ENDED.load(Ordering::Relaxed)
                        && (!shown || !stays_open(true, p.finished, START_WHEN_DONE.load(Ordering::Relaxed)))
                    {
                        DestroyWindow(hwnd);
                    } else if !shown {
                        if should_show_window(&p, look().defer_until_missing) {
                            SHOWN.store(true, Ordering::Relaxed);
                            SetTimer(hwnd, 1, TIMER_IDLE_MS, None);
                            ShowWindow(hwnd, SW_SHOW);
                            SetForegroundWindow(hwnd);
                            InvalidateRect(hwnd, std::ptr::null(), 0);
                        }
                    } else {
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                    }
                    return 0;
                }
                WM_MOUSEMOVE => {
                    if !TRACKING_LEAVE.swap(true, Ordering::Relaxed) {
                        track_mouse_leave(hwnd);
                    }
                    let (x, y) = point();
                    let over = button_at(x, y);
                    if HOVER.swap(over, Ordering::Relaxed) != over {
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                    }
                    return 0;
                }
                WM_MOUSELEAVE => {
                    TRACKING_LEAVE.store(false, Ordering::Relaxed);
                    if HOVER.swap(0, Ordering::Relaxed) != 0 {
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                    }
                    return 0;
                }
                WM_SETCURSOR if (lparam & 0xFFFF) == 1 => {
                    let cursor = if HOVER.load(Ordering::Relaxed) != 0 { IDC_HAND } else { IDC_ARROW };
                    SetCursor(LoadCursorW(std::ptr::null_mut(), cursor));
                    return 1;
                }
                WM_LBUTTONDOWN => {
                    let (x, y) = point();
                    let hit = button_at(x, y);
                    HOVER.store(hit, Ordering::Relaxed);
                    if hit != 0 {
                        PRESSED.store(hit, Ordering::Relaxed);
                        set_capture(hwnd);
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                    }
                    return 0;
                }
                WM_LBUTTONUP => {
                    let was_pressed = PRESSED.swap(0, Ordering::Relaxed);
                    if was_pressed != 0 {
                        release_capture();
                    }
                    let (x, y) = point();
                    let over = button_at(x, y);
                    HOVER.store(over, Ordering::Relaxed);
                    let committed = release_action(was_pressed, over);
                    if committed == 8 {
                        START_WHEN_DONE.fetch_xor(true, Ordering::Relaxed);
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                    } else if committed >= 3 {
                        pressed_control(committed);
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                    } else if committed != 0 {
                        CHOICE.store(committed, Ordering::Relaxed);
                        DestroyWindow(hwnd);
                    } else if was_pressed != 0 {
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                    }
                    return 0;
                }
                WM_CAPTURECHANGED => {
                    if PRESSED.swap(0, Ordering::Relaxed) != 0 {
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                    }
                    return 0;
                }
                // No key plays now: the window comes to the front when it opens, and an Enter
                // meant for another window skipped the preload. Play now is an explicit click.
                WM_SETTINGCHANGE if darner_hle::modules::theme::is_setting_change(lparam) => {
                    follow_system(hwnd);
                    super::lock(&MOTION).0.reduced_motion = prefers_reduced_motion();
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                    return 0;
                }
                WM_CLOSE => {
                    CHOICE.store(2, Ordering::Relaxed);
                    DestroyWindow(hwnd);
                    return 0;
                }
                WM_DESTROY => {
                    KillTimer(hwnd, 1);
                    PostQuitMessage(0);
                    return 0;
                }
                _ => {}
            }
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
    }

    /// Shows the window and returns once it is gone: the preload ended, or a choice was made.
    /// Without a window it waits for the preload's end.
    pub(super) fn show() {
        {
            let mut m = super::lock(&MOTION);
            *m = (MotionState::new(prefers_reduced_motion()), None, false);
        }
        // SAFETY: a window of our own class on this thread, with its message loop.
        let made = unsafe {
            let instance = GetModuleHandleW(std::ptr::null());
            let class = wide("DarnerPreload");
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(proc),
                hInstance: instance,
                hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
                // The program's own icon (the first in its resources, `build.rs`).
                hIcon: LoadIconW(instance, std::ptr::without_provenance(1)),
                lpszClassName: class.as_ptr(),
                ..std::mem::zeroed()
            };
            RegisterClassExW(&wc);
            let style = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
            let mut r = RECT { left: 0, top: 0, right: scaled(SIZE.0), bottom: scaled(SIZE.1 + extra()) };
            AdjustWindowRect(&mut r, style, 0);
            let (w, h) = (r.right - r.left, r.bottom - r.top);
            let (x, y) = ((GetSystemMetrics(SM_CXSCREEN) - w) / 2, (GetSystemMetrics(SM_CYSCREEN) - h) / 2);
            let title = wide(window_title());
            let hwnd = CreateWindowExW(
                0,
                class.as_ptr(),
                title.as_ptr(),
                style,
                x.max(0),
                y.max(0),
                w,
                h,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                std::ptr::null(),
            );
            if hwnd.is_null() {
                use std::io::Write;
                let _ = writeln!(
                    std::io::stdout(),
                    "(The preload's window could not be made: {}. It goes on here.)",
                    std::io::Error::last_os_error()
                );
            } else {
                follow_system(hwnd);
                if look().defer_until_missing == 0 {
                    SHOWN.store(true, Ordering::Relaxed);
                    SetTimer(hwnd, 1, TIMER_IDLE_MS, None);
                    ShowWindow(hwnd, SW_SHOW);
                    SetForegroundWindow(hwnd);
                } else {
                    SHOWN.store(false, Ordering::Relaxed);
                    SetTimer(hwnd, 1, 50, None);
                }
                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            !hwnd.is_null()
        };
        if !made {
            while !ENDED.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_box_decides_whether_a_finished_preload_closes_the_window() {
        // checked (the default, as before the box): the end closes the window and the game starts
        assert!(START_WHEN_DONE.load(Ordering::Relaxed));
        assert!(!stays_open(true, true, true));
        // unchecked: it stays open at 100 % until Play now or Quit
        assert!(stays_open(true, true, false));
        // still running: nothing to close, either way
        assert!(!stays_open(false, false, false));
        assert!(!stays_open(false, true, false));
        // a preload that ended without its last line (it failed) closes the window whatever the box says
        assert!(!stays_open(true, false, false));
    }

    /// WCAG relative luminance and contrast ratio of two sRGB colours.
    fn contrast(a: (u8, u8, u8), b: (u8, u8, u8)) -> f64 {
        let lum = |(r, g, b): (u8, u8, u8)| {
            let lin = |c: u8| {
                let c = f64::from(c) / 255.0;
                if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
        };
        let (x, y) = (lum(a), lum(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    #[test]
    fn both_themes_read_at_wcag_aa() {
        for (name, t) in [("dark", &window::DARK), ("light", &window::LIGHT)] {
            // Every text colour on every surface it is drawn on (window bg, card surface, hovered surface).
            for (what, ink) in [("text", t.text), ("label", t.label), ("muted", t.muted), ("ice", t.ice), ("mint", t.mint), ("amber", t.amber)] {
                for ground in [t.bg, t.surface, t.surface_hi] {
                    let c = contrast(ink, ground);
                    assert!(c >= 4.5, "{name} {what} {ink:?} on {ground:?}: {c:.2}");
                }
            }
            // Deep obsidian ink on warm solar-gold buttons and checkbox ticks.
            for accent in [t.accent, t.accent_hi] {
                let c = contrast(t.on_accent, accent);
                assert!(c >= 4.5, "{name} on_accent on {accent:?}: {c:.2}");
            }
        }
    }

    #[test]
    fn the_light_theme_is_light_and_keeps_the_accents() {
        let (d, l) = (&window::DARK, &window::LIGHT);
        assert_eq!((l.accent, l.accent_hi), (d.accent, d.accent_hi));
        assert!(contrast(l.bg, (255, 255, 255)) < contrast(d.bg, (255, 255, 255)));
        assert!(contrast(l.text, l.bg) > 10.0);
    }

    #[test]
    fn solstice_vi_branding_and_obsidian_pro_chrome_render_cleanly() {
        assert_eq!(window::window_title(), "Solstice VI");
        assert!(!window::window_title().contains("Darner"));
        assert!(!window::window_title().contains("dev"));
        assert_eq!(window::edition_tag_for("dev"), "SOLSTICE VI");
        assert_eq!(window::edition_tag_for(""), "SOLSTICE VI");
        assert_eq!(window::edition_tag_for("solstice-v16"), "SOLSTICE VI");
        assert_eq!(window::edition_tag_for("v2.0.0"), "SOLSTICE VI  \u{00B7}  V2.0.0");

        let (w, h) = (580, 344);
        let mut pixels = vec![0u32; (w * h) as usize];
        let mut motion = window::MotionState::new(false);
        motion.step(0.016, 2, 0.42, false, false, 0, 0, 3);
        let v = window::View {
            progress: Progress { step: 2, done: 4200, total: 10000, ..Progress::NEW },
            log: String::new(),
            resume: String::new(),
            hover: 0,
            load: 100,
            paused: false,
            start_when_done: true,
            motion,
            now: Instant::now(),
        };
        window::paint_chrome(&mut pixels, w, h, &window::DARK, &v);
        let rgb = |x: i32, y: i32| {
            let p = pixels[(y * w + x) as usize];
            (((p >> 16) & 0xFF) as u8, ((p >> 8) & 0xFF) as u8, (p & 0xFF) as u8)
        };
        // Deep obsidian canvas (#07080A) and elevated card (#0D0F14).
        assert_eq!(window::DARK.bg, (7, 8, 10));
        assert_eq!(window::DARK.surface, (13, 15, 20));
        assert_eq!(window::DARK.surface_hi, (19, 22, 30));
        assert_eq!(rgb(10, 180), window::DARK.bg);
        assert_eq!(rgb(80, 90), window::DARK.surface);
        // Subtle warm top specular highlight at center (refined, never loud full-width neon).
        let top_mid = rgb(w / 2, 0);
        assert!(top_mid.0 > window::DARK.bg.0 + 40 && top_mid.0 > top_mid.2, "expected warm top specular, got {top_mid:?}");
        // Zero 2024 pink/magenta (#FF4FA3) or neon cyan (#5CEBFF) pixels anywhere in the rendered frame.
        assert!(
            pixels.iter().all(|&p| {
                let (r, g, b) = (((p >> 16) & 0xFF) as u8, ((p >> 8) & 0xFF) as u8, (p & 0xFF) as u8);
                !(r > 200 && b > 140 && g < 120) && !(b > 220 && g > 200 && r < 140)
            }),
            "unexpected 2024 neon pink/cyan pixel in Solstice Obsidian Pro chrome"
        );
        // Procedural Solar-Eclipse Emblem painted refined warm titanium-gold pixels in header.
        let emblem_warm = (22..48)
            .flat_map(|y| (22..50).map(move |x| rgb(x, y)))
            .filter(|&(r, g, b)| r > 160 && g > 110 && r > b)
            .count();
        assert!(emblem_warm > 40, "expected Solar-Eclipse Emblem pixels, found {emblem_warm}");
    }

    #[test]
    fn motion_state_eases_progress_and_honors_reduced_motion() {
        let mut m = window::MotionState::new(false);
        // First frame initializes to current progress cleanly.
        m.step(0.016, 2, 0.20, false, false, 0, 0, 3);
        assert!((m.visual_frac - 0.20).abs() < 1e-5);
        // Progress advances smoothly via ease-out rather than jumping in 1 frame.
        let active = m.step(0.016, 2, 0.80, false, false, 1, 1, 1);
        assert!(active);
        assert!(m.visual_frac > 0.20 && m.visual_frac < 0.80);
        assert!(m.hover_alpha[1] > 0.0 && m.hover_alpha[1] < 1.0);
        assert!(m.press_scale[1] < 1.0 && m.press_scale[1] >= 0.98);
        assert!(m.preset_thumb < 3.0 && m.preset_thumb > 1.0);
        // Settling across ~350ms lands cleanly on exact target.
        for _ in 0..40 {
            m.step(0.016, 2, 0.80, false, false, 1, 0, 1);
        }
        assert!((m.visual_frac - 0.80).abs() < 0.002);
        assert!((m.press_scale[1] - 1.0).abs() < 0.002);
        assert!((m.preset_thumb - 1.0).abs() < 0.01);

        // Reduced motion snaps immediately and never drives indeterminate animation loops.
        let mut rm = window::MotionState::new(true);
        assert!(!rm.step(0.016, 1, 0.0, true, false, 2, 2, 0));
        assert!(!rm.step(0.016, 2, 0.65, false, false, 2, 2, 2));
        assert!((rm.visual_frac - 0.65).abs() < 1e-5);
        assert_eq!(rm.hover_alpha[2], 1.0);
        assert_eq!(rm.preset_thumb, 2.0);
    }

    #[test]
    fn pointer_release_cancels_when_dragged_off_button() {
        assert_eq!(window::release_action(1, 1), 1);
        assert_eq!(window::release_action(1, 0), 0);
        assert_eq!(window::release_action(1, 2), 0);
        assert_eq!(window::release_action(0, 1), 0);
    }

    #[test]
    fn deferred_window_stays_hidden_for_small_delta_and_reveals_above_threshold() {
        let p_none = Progress::NEW;
        assert!(should_show_window(&p_none, 0));
        assert!(!should_show_window(&p_none, 32));
        let p_small = after(&[&step_line(1, 1, "preload.step.build", (10, 100), Some((0, 32)))]);
        assert!(!should_show_window(&p_small, 32));
        let p_large = after(&[&step_line(1, 1, "preload.step.build", (10, 100), Some((0, 33)))]);
        assert!(should_show_window(&p_large, 32));
    }

    #[test]
    fn display_metrics_formats_tabular_counts_eta_and_cuts_clutter() {
        let now = Instant::now();
        let ago = |s: u64| now.checked_sub(Duration::from_secs(s));
        let p = Progress {
            step: 2,
            done: 21000,
            total: 84000,
            step_since: ago(125),
            pace: [ago(100).map(|w| (w, 17500)), None],
            changed: ago(10),
            activity: Activity::Building,
            ..Progress::NEW
        };
        let dm = window::display_metrics(&p, now, "", false, "Built once.");
        assert_eq!(dm.step_title, "Step 2 of 2  \u{00B7}  Building pipelines");
        assert_eq!(dm.pct_badge, "25%");
        assert_eq!(dm.count_left, "21,000 / 84,000 pipelines");
        assert_eq!(dm.timing_right, "2:05  \u{00B7}  ~30 min left");
        assert_eq!(dm.status_line, "Built once.");
        assert_eq!(dm.status_kind, window::StatusKind::Quiet);

        // Paused overrides quiet status cleanly.
        let paused = window::display_metrics(&p, now, "", true, "Built once.");
        assert_eq!(paused.timing_right, "2:05  \u{00B7}  Paused");
        assert_eq!(paused.status_kind, window::StatusKind::Paused);

        // Slow pipeline (>60s) surfaces calm high-signal notice.
        let slow = Progress { changed: ago(90), ..p.clone() };
        let slow_dm = window::display_metrics(&slow, now, "", false, "Built once.");
        assert!(slow_dm.status_line.contains("90 s"));
        assert_eq!(slow_dm.status_kind, window::StatusKind::Notice);

        // Finished state shows 100% + Ready.
        let done = Progress { done: 84000, finished: true, ..p };
        let done_dm = window::display_metrics(&done, now, "", false, "Built once.");
        assert_eq!(done_dm.step_title, "Done");
        assert_eq!(done_dm.pct_badge, "100%");
        assert_eq!(done_dm.count_left, "84,000 / 84,000 pipelines");
        assert_eq!(done_dm.timing_right, "Ready");
    }

    #[test]
    fn a_choice_and_the_end_make_the_outcome() {
        assert_eq!(resolve(0, true), Resolved::Finished);
        assert_eq!(resolve(0, false), Resolved::Finished);
        // Play now while it runs stops it; after the end it is the finished preload
        assert_eq!(resolve(1, false), Resolved::PlayNow);
        assert_eq!(resolve(1, true), Resolved::Finished);
        assert_eq!(resolve(2, false), Resolved::Quit);
        assert_eq!(resolve(2, true), Resolved::Quit);
    }

    #[test]
    fn a_finished_preload_says_done_at_100_percent() {
        let now = Instant::now();
        let p = Progress { step: 2, done: 62500, total: 62500, finished: true, activity: Activity::Building, ..Progress::NEW };
        assert_eq!(lines(&p, now), ("Done".into(), "62,500 of 62,500 pipelines  (100 %)".into(), String::new()));
    }

    fn after(lines_in: &[&str]) -> Progress {
        let mut p = Progress::NEW;
        for line in lines_in {
            note(line, &mut p);
        }
        p
    }

    #[test]
    fn other_work_says_its_own_steps() {
        let now = Instant::now();
        let p = after(&[&step_line(2, 2, "native.step.programs", (30, 120), None)]);
        assert_eq!((p.step, p.done, p.total, p.activity), (2, 30, 120, Activity::None));
        assert_eq!(lines(&p, now).1, "25 %");
        assert!(lines(&p, now).0.starts_with("Step 2 of 2: "));
        // (The bar goes by the work, the count by the pipelines.)
        let p = after(&[&step_line(1, 1, "preload.step.build", (500, 1000), Some((7000, 99000)))]);
        assert_eq!((lines(&p, now).1.as_str(), p.activity), ("7,000 of 99,000 pipelines  (50 %)", Activity::Building));
        let p = after(&["step 1 1 no.such.step 1 2", "step 1", "step 1 1 preload.step.build x 2"]);
        assert_eq!((p.step, p.named), (0, None));
        let p = after(&[&step_line(1, 1, "preload.step.build", (1, 1), None), STEPS_DONE]);
        assert_eq!(lines(&p, now), ("Done".into(), "100 %".into(), String::new()));
    }

    /// The lines as `preload.rs` prints them (`run`, `Progress::line`, `make_pipelines`).
    const SCOPE: &str = "Pipelines to preload: every listed pipeline (--all)";
    const LISTED_LINE: &str = "83559 pipelines listed, 83559 to preload (12 without a stored shader); \
         21000 made before (0123456789abcdef), 40 the same as another, 3 bad; 62500 to make, 10 processes";

    #[test]
    fn the_preloads_lines_are_read_as_steps_and_counts() {
        // the explanation and anything before the scope line: still starting
        let p = after(&["", "Preloading on 8 threads at a time (DARNER_PRELOAD_JOBS / --jobs)."]);
        assert_eq!((p.step, p.done, p.total), (0, 0, 0));
        // step 1 begins with the scope line, its total with its first count
        let p = after(&[SCOPE]);
        assert_eq!((p.step, p.done, p.total), (1, 0, 0));
        let p = after(&[SCOPE, "translating shaders: 812 of 2410, 17 s"]);
        assert_eq!((p.step, p.done, p.total), (1, 812, 2410));
        // its end line fills the bar, also when no count came
        let p = after(&[SCOPE, "translating shaders: 812 of 2410, 17 s", "2410 shaders translated in 40 s (3 do not translate)"]);
        assert_eq!((p.step, p.done, p.total), (1, 2410, 2410));
        let p = after(&[SCOPE, "0 shaders translated in 0 s (0 do not translate)"]);
        assert_eq!((p.step, p.done, p.total), (1, 0, 0));
        // step 2: its total from the listed line, then the counts
        let p = after(&[SCOPE, "2410 shaders translated in 40 s (3 do not translate)", LISTED_LINE]);
        assert_eq!((p.step, p.done, p.total, p.activity), (2, 0, 62500, Activity::Building));
        let p = after(&[SCOPE, LISTED_LINE, "making pipelines: 3000 of 62500, 95 s"]);
        assert_eq!((p.step, p.done, p.total), (2, 3000, 62500));
        // other lines change nothing
        let p = after(&[
            LISTED_LINE,
            "making pipelines: 3000 of 62500, 95 s",
            "pipeline 12 0123456789abcdef0123456789abcdef: exit code: 0xc0000005",
            "a process to make pipelines ended before it began one (exit code: 1); again in 2 s",
            "40 pipelines were not made (their processes ended early); making them again, round 2 of 5",
            "every pipeline to make answered after 2 rounds",
            "62500 made in 900 s (5 have no host pipeline, 1 ended their process); ms each: median 1.0, p90 2.0, p99 9.0, most 900, sum 90 s",
            "DARNER_PRELOAD_SCHEDULE: 3 early and 4 other pipelines of known time go first, longest first",
            "2026-12-09T10:00:00.000000Z  INFO darner: making 3 of 9",
        ]);
        assert_eq!((p.step, p.done, p.total, p.finished), (2, 3000, 62500, false));
        // the last line
        let p = after(&[LISTED_LINE, "making pipelines: 62500 of 62500, 900 s", "preload done in 15.3 min"]);
        assert!(p.finished);
        // a line ending in \r (a console on Windows) reads the same
        let p = after(&["making pipelines: 7 of 9, 3 s\r"]);
        assert_eq!((p.step, p.done, p.total), (2, 7, 9));
    }

    #[test]
    fn the_preloads_real_progress_line_is_parsed() {
        // The line `preload.rs` `Progress::line` prints, for its two steps' names.
        for (what, step) in [("translating shaders", 1), ("making pipelines", 2)] {
            let p = after(&[&crate::preload::progress_text(what, 41, 977, 12.4)]);
            assert_eq!((p.step, p.done, p.total), (step, 41, 977));
        }
    }

    #[test]
    fn the_record_says_where_the_preload_stood() {
        *lock(&PROGRESS) = after(&[LISTED_LINE, "making pipelines: 3000 of 62500, 95 s"]);
        let p = partial();
        assert_eq!((p.step, p.done, p.total, p.finished), (2, 3000, 62500, false));
        assert_eq!(p.decide(), crate::preload_resume::Resume::Open(Some(crate::preload_resume::Left { count: 59500, files: false })));
        *lock(&PROGRESS) = Progress::NEW;
    }

    #[test]
    fn the_window_says_how_far_and_how_long() {
        assert_eq!(grouped(83559), "83,559");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1000000), "1,000,000");
        let now = Instant::now();
        let p = Progress::NEW;
        assert_eq!(lines(&p, now).0, "Getting started");
        let from = |secs, was| [now.checked_sub(Duration::from_secs(secs)).map(|when| (when, was)), None];
        // Only what was done since the pace began counts, not what the cache had.
        let p = Progress { step: 2, done: 21000, total: 84000, pace: from(100, 17500), ..Progress::NEW };
        let (step, count, _) = lines(&p, now);
        assert_eq!(step, "Step 2 of 2: Building pipelines");
        assert_eq!(count, "21,000 of 84,000 pipelines  (25 %)  about 30 min left");
        let p = Progress { step: 1, done: 812, total: 2410, ..Progress::NEW };
        assert_eq!(lines(&p, now), ("Step 1 of 2: Translating shaders".into(), "812 of 2,410 shaders  (33 %)".into(), String::new()));
        // too early to say
        let p = Progress { step: 2, done: 100, total: 84000, pace: from(2, 1), ..Progress::NEW };
        assert_eq!(lines(&p, now).1, "100 of 84,000 pipelines  (0 %)");
        // the slow ones at the start say nothing about the rest
        let p = Progress { step: 2, done: 1056, total: 88945, pace: from(100, 1), ..Progress::NEW };
        assert_eq!(lines(&p, now).1, "1,056 of 88,945 pipelines  (1 %)");
        // nothing new since the pace began
        let p = Progress { step: 2, done: 21000, total: 84000, pace: from(90, 21000), ..Progress::NEW };
        assert_eq!(lines(&p, now).1, "21,000 of 84,000 pipelines  (25 %)");
        let p = Progress { step: 1, ..Progress::NEW };
        assert_eq!(lines(&p, now).1, "Counting");
    }

    #[test]
    fn the_step_has_its_time_and_a_still_count_its_note() {
        assert_eq!(clock(5), "0:05");
        assert_eq!(clock(725), "12:05");
        assert_eq!(clock(3729), "1:02:09");
        let now = Instant::now();
        let ago = |s: u64| now.checked_sub(Duration::from_secs(s));
        let p = Progress { step: 2, total: 822, step_since: ago(125), changed: ago(30), activity: Activity::Building, ..Progress::NEW };
        let (step, count, activity) = lines(&p, now);
        assert_eq!(step, "Step 2 of 2: Building pipelines  (2:05 in this step)");
        assert_eq!(count, "0 of 822 pipelines  (0 %)");
        assert_eq!(activity, "Making pipelines. A slow one can take seconds.");
        let p = Progress { changed: ago(90), ..p };
        assert_eq!(activity_line(&p, now).unwrap(), "Still working: no new count for 90 s. Large pipelines take a while.");
        assert_eq!(activity_line(&Progress::NEW, now), None);
    }

    #[test]
    fn the_logs_name_has_its_time_and_five_are_kept() {
        assert_eq!(stamp(0), "19700101-000000");
        assert_eq!(stamp(1_796_385_600), "20261204-120000");
        let dir = std::env::temp_dir().join(format!("darner-preload-ui-logs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..7 {
            std::fs::write(dir.join(format!("{LOG_PREFIX}2026120{i}-000000-1.log")), "x").unwrap();
        }
        std::fs::write(dir.join("play.log"), "kept").unwrap();
        let report = format!("{LOG_PREFIX}20261201-report.zip");
        std::fs::write(dir.join(&report), "saved report").unwrap();
        let path = log_path_in(&dir, 1_796_385_600, 42).unwrap();
        let mut left: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(path.file_name().unwrap(), "darner-preload-20261204-120000-42.log");
        // Four old preload logs, the play log and the report ZIP.
        assert_eq!(left.len(), 6, "{left:?}");
        assert!(left.contains(&report));
        assert!(left.contains(&"play.log".to_owned()));
        assert!(!left.contains(&format!("{LOG_PREFIX}20261202-000000-1.log")));
        assert!(left.contains(&format!("{LOG_PREFIX}20261206-000000-1.log")));
    }

    #[test]
    fn every_line_reaches_the_log_and_the_echo() {
        let path = std::env::temp_dir().join(format!("darner-preload-ui-test-{}.log", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let file = Mutex::new(std::fs::OpenOptions::new().create(true).append(true).open(&path).unwrap());
        let text = "2026-12-09T10:00:00.000000Z  INFO darner: hello\nError: creating C:/cache/shaders\n\nCaused by:\n";
        let mut echoed = 0;
        read_lines(text.as_bytes(), Some(&file), |_| echoed += 1);
        drop(file);
        let log = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(echoed, 4);
        assert_eq!(log.lines().count(), 4);
        assert_eq!(log.matches("INFO darner: hello").count(), 1);
        assert_eq!(log.matches("Error: creating C:/cache/shaders").count(), 1);
    }
}

#[cfg(test)]
mod demo {
    use super::*;

    /// `DARNER_PRELOAD_DEMO=<seconds>`: the window with a count that moves, to look at it.
    #[test]
    #[ignore = "opens a window; run with DARNER_PRELOAD_DEMO"]
    fn the_window_for_a_look() {
        let Some(secs) = std::env::var("DARNER_PRELOAD_DEMO").ok().and_then(|v| v.parse::<u64>().ok()) else { return };
        ENDED.store(false, Ordering::Relaxed);
        *lock(&PROGRESS) = Progress {
            step: 2,
            done: 21000,
            total: 83559,
            pace: [Instant::now().checked_sub(Duration::from_secs(640)).map(|when| (when, 0)), None],
            activity: Activity::Building,
            ..Progress::NEW
        };
        std::thread::spawn(move || {
            for _ in 0..secs * 4 {
                std::thread::sleep(Duration::from_millis(250));
                lock(&PROGRESS).done += 40;
            }
            ENDED.store(true, Ordering::Relaxed);
        });
        window::show();
    }
}
