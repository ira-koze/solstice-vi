//! What is known of a card that stopped answering: why, and with `DARNER_D3D12_DRED=1` the address it could not read, what lies there, and what
//! it was at. (`DARNER_D3D12_DRED=faults`: the address alone, which costs next to nothing. `0`: nothing of it.) Without that variable the record is
//! on in the few starts after the card was lost (`settings::watch_next_starts`): a card that stops often stops again, and the log then says where.
//!
//! The runtime then keeps the kinds of the commands of each list and how many of them the card has finished, but not whose they are. So each
//! piece of our work has a marker in front of it, and what the markers stand for is kept here: the n-th marker in what the runtime kept of a
//! list is the n-th name of ours.
use std::collections::{BTreeMap, VecDeque};
use std::fmt::Write;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError, TryLockError};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{Interface, PCSTR, PCWSTR};

use super::recorder::Open;

/// So many names are told of a list that stopped, from the last one before the commands the card was at.
const NAMES: usize = 40;
/// A list is recorded again while the card is still at what it held before, and the runtime's record is of that: so many recordings are kept.
const RECORDINGS: usize = 16;
/// How many fallback lists (at command 0 or already finished) are told when no list stopped mid-way.
const FALLBACK_EACH: usize = 32;

type Names = VecDeque<Vec<String>>;

/// The names of the markers of each list, by the list's address: those of its last recordings, the newest at the end.
static LISTS: Mutex<BTreeMap<usize, Names>> = Mutex::new(BTreeMap::new());

fn lists() -> MutexGuard<'static, BTreeMap<usize, Names>> {
    LISTS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Non-blocking guard for watchdog diagnostics so a thread frozen mid-lock can never stall `watchdog_diag`.
fn try_lists() -> Option<MutexGuard<'static, BTreeMap<usize, Names>>> {
    match LISTS.try_lock() {
        Ok(g) => Some(g),
        Err(TryLockError::Poisoned(p)) => Some(p.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

/// Whether the runtime keeps the commands. (`super::card` switches it on, before there is a device.)
pub(crate) fn on() -> bool {
    kept()[1]
}

/// Whether it keeps what it can say of an address the card could not read.
pub(crate) fn watched() -> bool {
    kept()[0]
}

/// Whether somebody asked for the record: what is slow is only done then.
pub(crate) fn asked() -> bool {
    on() && !AFTER_LOSS.load(Relaxed)
}

/// The card was lost lately. (Before there is a device; what the variable says counts for more.)
pub(crate) fn after_loss() {
    AFTER_LOSS.store(std::env::var_os("DARNER_D3D12_DRED").is_none(), Relaxed);
}

static AFTER_LOSS: AtomicBool = AtomicBool::new(false);

fn kept() -> [bool; 2] {
    static KEPT: OnceLock<[bool; 2]> = OnceLock::new();
    *KEPT.get_or_init(|| wanted(std::env::var_os("DARNER_D3D12_DRED").as_deref().and_then(|v| v.to_str()), AFTER_LOSS.load(Relaxed)))
}

/// Whether the addresses (`[0]`, PageFault) and the commands (`[1]`, AutoBreadcrumbs) are kept.
/// Wave 31: Automatic post-loss watching (`watch-the-card.txt`, `said == None && after_loss`) enables
/// PageFault-only (`[true, false]`, zero VRAM/FPS penalty while still logging exact faulting GPU VA + `Space::what_is`),
/// eliminating the `+2.5–3.0 GiB` RDNA 2 AutoBreadcrumbs VRAM bloat that triggered WDDM PCIe eviction & 15–20 FPS collapse.
/// Explicit `DARNER_D3D12_DRED=1` still enables full AutoBreadcrumbs on demand.
fn wanted(said: Option<&str>, after_loss: bool) -> [bool; 2] {
    match said.map(str::trim) {
        None => [after_loss, false],
        Some("0") => [false, false],
        Some(what) if what.eq_ignore_ascii_case("faults") => [true, false],
        Some(_) => [true, true],
    }
}

/// What follows in the list is this.
pub(super) fn mark(open: &mut Open, name: String) {
    // (A text nobody reads, as the runtime wants one: two letters of 16 bits, the second its end.)
    const TEXT: [u16; 2] = [b'.' as u16, 0];
    // SAFETY: a list that is being recorded; the text is copied.
    unsafe { open.list.SetMarker(0, Some(TEXT.as_ptr().cast()), 4) };
    open.crumbs.push(name);
}

/// The list is about to run.
pub(super) fn sent(open: &mut Open) {
    if on() {
        let mut lists = lists();
        let kept = lists.entry(open.list.as_raw() as usize).or_default();
        if kept.len() == RECORDINGS {
            kept.pop_front();
        }
        kept.push_back(std::mem::take(&mut open.crumbs));
    }
}

/// The names that go with what the runtime kept: as many as there are markers in it. All different answers, the newest first, for two recordings
/// may have the same number.
fn of_history<'a>(kept: &'a Names, history: &[D3D12_AUTO_BREADCRUMB_OP]) -> Vec<&'a Vec<String>> {
    let markers = history.iter().filter(|op| **op == D3D12_AUTO_BREADCRUMB_OP_SETMARKER).count();
    let mut all: Vec<&Vec<String>> = Vec::new();
    for names in kept.iter().rev().filter(|names| names.len() == markers) {
        if !all.contains(&names) {
            all.push(names);
        }
    }
    all
}

/// Who can say what lies at one of the card's addresses.
type Where = Box<dyn Fn(u64) -> Option<String> + Send + Sync>;
static WHERE: OnceLock<Where> = OnceLock::new();

/// `says` is asked what lies at the address a card could not read.
pub(crate) fn ask(says: Where) {
    let _ = WHERE.set(says);
}

/// All that is known of a device that is gone, for the end of a message.
pub(crate) fn told(device: &ID3D12Device) -> String {
    told_inner(device, false)
}

/// Non-blocking variant of [`told`] for watchdog diagnostics (`try_lock`-only on [`LISTS`]).
pub(crate) fn try_told(device: &ID3D12Device) -> String {
    told_inner(device, true)
}

fn told_inner(device: &ID3D12Device, non_blocking: bool) -> String {
    let mut text = String::new();
    // SAFETY: a plain query.
    if let Err(why) = unsafe { device.GetDeviceRemovedReason() } {
        let _ = write!(text, "; the card's device is gone: {why}");
        crate::settings::watch_next_starts();
    }
    if watched() {
        text += &fault(device);
    }
    if on() {
        text += &lists_of_inner(device, non_blocking);
    }
    text
}

/// Summarizes the newest recorded shader-hash / pass markers for `list_raw` without blocking on [`LISTS`].
/// Safe to call from `watchdog_diag` even while WDDM is mid-`LiveKernelReport` (`GetDeviceRemovedReason() == S_OK`)
/// or while another thread is suspended holding [`LISTS`].
pub(crate) fn try_recent_crumbs(list_raw: usize, max_tail: usize) -> Option<String> {
    let Some(lists) = try_lists() else {
        return Some("<crash::LISTS locked>".into());
    };
    let kept = lists.get(&list_raw)?;
    let latest = kept.back().filter(|v| !v.is_empty())?;
    Some(format_recent_crumbs(latest, max_tail))
}

fn format_recent_crumbs(crumbs: &[String], max_tail: usize) -> String {
    let total = crumbs.len();
    let keep = max_tail.max(1);
    let start = total.saturating_sub(keep);
    let prefix = if start > 0 { "... " } else { "" };
    let tail: Vec<String> = crumbs[start..]
        .iter()
        .enumerate()
        .map(|(i, name)| format!("#{} {}", start + i, name))
        .collect();
    format!("markers={total} [{prefix}{}]", tail.join(" | "))
}

#[cfg(test)]
pub(super) fn record_for_test(list_raw: usize, crumbs: Vec<String>) {
    let mut lists = lists();
    let kept = lists.entry(list_raw).or_default();
    if kept.len() == RECORDINGS {
        kept.pop_front();
    }
    kept.push_back(crumbs);
}

#[cfg(test)]
pub(super) fn lock_lists_for_test() -> MutexGuard<'static, BTreeMap<usize, Names>> {
    lists()
}

/// Reads a DRED allocation's debug name from wide (`ObjectNameW`) or narrow (`ObjectNameA`) string, falling back to `"without a name"`.
unsafe fn allocation_name(wide: PCWSTR, narrow: *const u8) -> String {
    // SAFETY: caller guarantees any non-null pointer is valid and null-terminated.
    unsafe {
        if !wide.is_null() {
            let name = wide.to_string().unwrap_or_default();
            if !name.is_empty() {
                return name;
            }
        }
        if !narrow.is_null() {
            let name = PCSTR(narrow).to_string().unwrap_or_default();
            if !name.is_empty() {
                return name;
            }
        }
    }
    "without a name".into()
}

/// The address the card could not read, what is there now, and what was there and went lately.
fn fault(device: &ID3D12Device) -> String {
    let Ok(kept) = device.cast::<ID3D12DeviceRemovedExtendedData>() else { return "; the runtime keeps nothing".into() };
    // SAFETY: what the runtime kept is there as long as the device; the nodes are walked as they are linked, their names end with a nought.
    unsafe {
        let found = match kept.GetPageFaultAllocationOutput() {
            Ok(found) if found.PageFaultVA != 0 => found,
            Ok(_) => return "; no address it could not read".into(),
            Err(e) => return format!("; nothing of an address it could not read ({e})"),
        };
        let mut text = format!("; it could not read {:#x}", found.PageFaultVA);
        if let Some(what) = WHERE.get().and_then(|says| says(found.PageFaultVA)) {
            let _ = write!(text, ": {what}");
        }
        for (what, mut node) in [("there now", found.pHeadExistingAllocationNode), ("gone lately", found.pHeadRecentFreedAllocationNode)] {
            let mut all = Vec::new();
            while let Some(n) = node.as_ref()
                && all.len() < 12
            {
                let name = allocation_name(n.ObjectNameW, n.ObjectNameA);
                all.push(format!("{name} (kind {})", n.AllocationType.0));
                node = n.pNext;
            }
            let _ = write!(text, "; {what}: {}", if all.is_empty() { "nothing".into() } else { all.join(", ") });
        }
        text
    }
}

/// One DRED breadcrumb node unpacked for pure reporting and tests.
struct Node<'a> {
    done: usize,
    count: usize,
    history: &'a [D3D12_AUTO_BREADCRUMB_OP],
    kept: Option<&'a Names>,
    list: String,
    queue: String,
}

/// What the runtime kept of the lists the card did not finish: of ours by our names, of any other (the window's, Streamline's, a library's) what it is called.
fn lists_of_inner(device: &ID3D12Device, non_blocking: bool) -> String {
    let Ok(kept) = device.cast::<ID3D12DeviceRemovedExtendedData>() else { return "; the runtime keeps no breadcrumbs".into() };
    // SAFETY: what the runtime kept is there as long as the device; the nodes are walked as they are linked, each record has its count.
    unsafe {
        let crumbs = match kept.GetAutoBreadcrumbsOutput() {
            Ok(crumbs) => crumbs,
            Err(e) => return format!("; nothing of the lists the card ran ({e})"),
        };
        let lists = if non_blocking {
            let Some(g) = try_lists() else {
                return "; crash::LISTS is locked".into();
            };
            g
        } else {
            lists()
        };
        let mut nodes = Vec::new();
        let mut node = crumbs.pHeadAutoBreadcrumbNode;
        while let Some(n) = node.as_ref() {
            node = n.pNext;
            let done = n.pLastBreadcrumbValue.as_ref().map_or(0, |&d| d as usize);
            let count = n.BreadcrumbCount as usize;
            let history = if n.pCommandHistory.is_null() || count == 0 {
                &[]
            } else {
                std::slice::from_raw_parts(n.pCommandHistory, count)
            };
            let kept = n.pCommandList.as_ref().and_then(|l| lists.get(&(l.as_raw() as usize)));
            let called = |wide: PCWSTR, narrow: *const u8| match () {
                () if !wide.is_null() => wide.to_string().unwrap_or_default(),
                () if !narrow.is_null() => PCSTR(narrow).to_string().unwrap_or_default(),
                () => String::new(),
            };
            nodes.push(Node {
                done,
                count,
                history,
                kept,
                list: called(n.pCommandListDebugNameW, n.pCommandListDebugNameA),
                queue: called(n.pCommandQueueDebugNameW, n.pCommandQueueDebugNameA),
            });
        }
        report_nodes(&nodes)
    }
}

fn debug_tag(list: &str, queue: &str) -> String {
    match (list.is_empty(), queue.is_empty()) {
        (true, true) => String::new(),
        (false, true) => format!(" (\"{list}\")"),
        (true, false) => format!(" (on the queue \"{queue}\")"),
        (false, false) => format!(" (\"{list}\", on the queue \"{queue}\")"),
    }
}

fn append_ours(text: &mut String, kept: &Names, history: &[D3D12_AUTO_BREADCRUMB_OP], idx: usize) {
    match &of_history(kept, history)[..] {
        [] => {
            let markers = history.iter().filter(|op| **op == D3D12_AUTO_BREADCRUMB_OP_SETMARKER).count();
            let _ = write!(text, ": {} (none of its {} recordings has {markers} markers", at(history, &[], idx), kept.len());
            if let Some(newest) = kept.back() {
                let first = newest.first().map_or("?", String::as_str);
                let last = newest.last().map_or("?", String::as_str);
                let _ = write!(text, "; newest has {}: first \"{first}\", last \"{last}\"", newest.len());
            }
            text.push(')');
        }
        all => {
            for names in all.iter().take(3) {
                let _ = write!(text, ": {}", at(history, names, idx));
            }
        }
    }
}

fn report_nodes(nodes: &[Node<'_>]) -> String {
    let mut text = String::new();
    let mid: Vec<&Node<'_>> = nodes.iter().filter(|n| n.done > 0 && n.done < n.history.len()).collect();
    if !mid.is_empty() {
        for n in mid {
            match n.kept {
                Some(kept) => {
                    let tag = debug_tag(&n.list, &n.queue);
                    let _ = write!(text, "; a list of the PC renderer{tag} stopped at command {} of {}", n.done, n.history.len());
                    append_ours(&mut text, kept, n.history, n.done);
                }
                None => {
                    let _ = write!(text, "; {}", other(&n.list, &n.queue, n.history, n.done));
                }
            }
        }
        let waiting = nodes.iter().filter(|n| n.done == 0 && n.count != 0).count();
        if waiting != 0 {
            let _ = write!(text, "; {waiting} lists with no command done");
        }
        return text;
    }
    if nodes.is_empty() {
        return "; no breadcrumb lists from the runtime".into();
    }
    let at_zero: Vec<&Node<'_>> = nodes.iter().filter(|n| n.done == 0 && !n.history.is_empty()).collect();
    let finished: Vec<&Node<'_>> = nodes.iter().filter(|n| n.done >= n.history.len() && !n.history.is_empty()).collect();
    let empty: Vec<&Node<'_>> = nodes.iter().filter(|n| n.history.is_empty()).collect();
    let _ = write!(
        text,
        "; no list stopped mid-way (saw {} breadcrumb nodes: {} at 0, {} finished, {} empty)",
        nodes.len(),
        at_zero.len(),
        finished.len(),
        empty.len()
    );
    // Keep non-renderer named lists (`files copy list`, `screen`, FSR) at the same priority as renderer lists; only completely unnamed non-renderer lists sort last.
    let priority = |n: &&Node<'_>| n.kept.is_none() && n.list.is_empty() && n.queue.is_empty();
    let mut at_zero_sorted = at_zero;
    at_zero_sorted.sort_by_key(priority);
    for n in at_zero_sorted.iter().take(FALLBACK_EACH) {
        match n.kept {
            Some(kept) => {
                let tag = debug_tag(&n.list, &n.queue);
                let _ = write!(text, "; a list of the PC renderer{tag} was at command 0 of {}", n.history.len());
                append_ours(&mut text, kept, n.history, 0);
            }
            None => {
                let _ = write!(text, "; {}", other_at(&n.list, &n.queue, n.history, 0, "was at command 0"));
            }
        }
    }
    let mut finished_sorted = finished;
    finished_sorted.sort_by_key(priority);
    for n in finished_sorted.iter().take(FALLBACK_EACH) {
        let tail = n.history.len() - 1;
        match n.kept {
            Some(kept) => {
                let tag = debug_tag(&n.list, &n.queue);
                let _ = write!(text, "; a list of the PC renderer{tag} finished command {} of {} (tail)", n.done, n.history.len());
                append_ours(&mut text, kept, n.history, tail);
            }
            None => {
                let _ = write!(text, "; {}", other_at(&n.list, &n.queue, n.history, tail, &format!("finished command {} (tail)", n.done)));
            }
        }
    }
    if at_zero_sorted.is_empty() && finished_sorted.is_empty() {
        let mut empty_sorted = empty;
        empty_sorted.sort_by_key(priority);
        for n in empty_sorted.iter().take(FALLBACK_EACH) {
            let called = |name: &str| if name.is_empty() { "without a name".to_owned() } else { format!("\"{name}\"") };
            let _ = write!(
                text,
                "; an empty breadcrumb list ({}, on the queue {}) had done {} of {}",
                called(&n.list),
                called(&n.queue),
                n.done,
                n.count
            );
            if let Some(newest) = n.kept.and_then(VecDeque::back)
                && !newest.is_empty()
            {
                let first = newest.first().map_or("?", String::as_str);
                let last = newest.last().map_or("?", String::as_str);
                let _ = write!(text, " (newest recording has {} markers: first \"{first}\", last \"{last}\")", newest.len());
            }
        }
    }
    text
}

/// A list without names of ours that stopped at command `done`: whose it is, and the kinds of the commands around that one.
fn other(list: &str, queue: &str, history: &[D3D12_AUTO_BREADCRUMB_OP], done: usize) -> String {
    other_at(list, queue, history, done, &format!("stopped at command {done}"))
}

fn other_at(list: &str, queue: &str, history: &[D3D12_AUTO_BREADCRUMB_OP], idx: usize, state: &str) -> String {
    let called = |name: &str| if name.is_empty() { "without a name".to_owned() } else { format!("\"{name}\"") };
    let (from, to) = (idx.saturating_sub(4), (idx + 4).min(history.len()));
    let around: Vec<_> = (from..to).map(|i| format!("{}{}", history[i].0, if i == idx { " HERE" } else { "" })).collect();
    format!("another list ({}, on the queue {}) {state} of {}; the ops there: {}", called(list), called(queue), history.len(), around.join(", "))
}

/// The work between the barriers around command `done`, which may all have been under way: nothing there waits for another.
fn at(history: &[D3D12_AUTO_BREADCRUMB_OP], names: &[String], done: usize) -> String {
    let barrier = |op: &D3D12_AUTO_BREADCRUMB_OP| *op == D3D12_AUTO_BREADCRUMB_OP_RESOURCEBARRIER || *op == D3D12_AUTO_BREADCRUMB_OP_BARRIER;
    let marker = |op: &&D3D12_AUTO_BREADCRUMB_OP| **op == D3D12_AUTO_BREADCRUMB_OP_SETMARKER;
    let from = history[..done].iter().rposition(barrier).map_or(0, |b| b + 1);
    let to = history[done..].iter().position(barrier).map_or(history.len(), |b| (done + b).max(done + 1));
    // The marker in front of the first of them stands for it, wherever it is.
    let first = history[..from].iter().filter(marker).count().saturating_sub(1);
    let here = history[..=done].iter().filter(marker).count().saturating_sub(1);
    let last = history[..to].iter().filter(marker).count();
    let mut text = format!("commands {from} to {to} between barriers, it was at op {} of \"{}\"; there:", history[done].0, names.get(here).map_or("?", |n| n));
    for (i, name) in names.iter().enumerate().take(last).skip(first.max(here.saturating_sub(NAMES / 2))).take(NAMES) {
        let _ = write!(text, " [{i}{} {name}]", if i == here { " HERE" } else { "" });
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_record_is_on_when_asked_for_and_after_a_loss() {
        // Wave 31: Post-loss auto-arm (`watch-the-card.txt`) enables lightweight PageFault-only (`[true, false]`),
        // while explicit `DARNER_D3D12_DRED=1` / `all` enables full AutoBreadcrumbs (`[true, true]`).
        assert_eq!([wanted(None, false), wanted(None, true)], [[false, false], [true, false]]);
        assert_eq!(
            [wanted(Some("0"), true), wanted(Some("faults"), false), wanted(Some("faults"), true), wanted(Some("1"), false), wanted(Some("all"), false)],
            [[false, false], [true, false], [true, false], [true, true], [true, true]]
        );
    }

    #[test]
    fn allocation_name_falls_back_from_wide_to_narrow_cstr() {
        let wide: Vec<u16> = "wide heap\0".encode_utf16().collect();
        let empty_wide: [u16; 1] = [0];
        let narrow = b"fsr ansi heap\0";
        // SAFETY: valid null-terminated test buffers.
        unsafe {
            assert_eq!(allocation_name(PCWSTR(wide.as_ptr()), narrow.as_ptr()), "wide heap");
            assert_eq!(allocation_name(PCWSTR::null(), narrow.as_ptr()), "fsr ansi heap");
            assert_eq!(allocation_name(PCWSTR(empty_wide.as_ptr()), narrow.as_ptr()), "fsr ansi heap");
            assert_eq!(allocation_name(PCWSTR::null(), std::ptr::null()), "without a name");
        }
    }

    #[test]
    fn a_list_that_is_not_the_renderers_is_told_too() {
        const D: D3D12_AUTO_BREADCRUMB_OP = D3D12_AUTO_BREADCRUMB_OP_DISPATCH;
        const B: D3D12_AUTO_BREADCRUMB_OP = D3D12_AUTO_BREADCRUMB_OP_BARRIER;
        let says = other("theirs", "", &[B, D, B], 1);
        assert!(says.contains("(\"theirs\", on the queue without a name) stopped at command 1 of 3"), "{says}");
        assert!(says.ends_with(&format!("{}, {} HERE, {}", B.0, D.0, B.0)), "{says}");
    }

    #[test]
    fn the_name_of_the_command_the_card_was_at_is_found() {
        const M: D3D12_AUTO_BREADCRUMB_OP = D3D12_AUTO_BREADCRUMB_OP_SETMARKER;
        const D: D3D12_AUTO_BREADCRUMB_OP = D3D12_AUTO_BREADCRUMB_OP_DISPATCH;
        const B: D3D12_AUTO_BREADCRUMB_OP = D3D12_AUTO_BREADCRUMB_OP_BARRIER;
        let names: Vec<String> = ["a", "b", "c", "d"].map(String::from).to_vec();
        let history = [M, D, B, M, D, M, D, D, B, M, D];
        // At the second dispatch of "c", which "b" may still run beside; the markers' own places count as what they stand for.
        for done in [6, 7] {
            let says = at(&history, &names, done);
            assert!(says.contains("commands 3 to 8") && says.contains("of \"c\"") && says.contains("[1 b] [2 HERE c]") && !says.contains(" d]"), "{says}");
        }
        assert!(at(&history, &names, 10).contains("[3 HERE d]"));
        // A barrier between a marker and its command: the name is still told.
        assert!(at(&[M, B, D, D], &names, 2).contains("[0 HERE a]"));
    }

    #[test]
    fn the_names_are_those_of_the_recording_the_card_was_at() {
        const M: D3D12_AUTO_BREADCRUMB_OP = D3D12_AUTO_BREADCRUMB_OP_SETMARKER;
        const D: D3D12_AUTO_BREADCRUMB_OP = D3D12_AUTO_BREADCRUMB_OP_DISPATCH;
        let named = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let kept: Names = [named(&["a", "b"]), named(&["c", "d"]), named(&["c", "d"]), named(&["rows"])].into();
        assert_eq!(of_history(&kept, &[M, D, M, D]), [&named(&["c", "d"]), &named(&["a", "b"])]);
        assert_eq!(of_history(&kept, &[M, D]), [&named(&["rows"])]);
        assert!(of_history(&kept, &[D]).is_empty());
    }

    #[test]
    fn zero_and_finished_nodes_are_reported_when_no_list_stopped_mid_way() {
        const M: D3D12_AUTO_BREADCRUMB_OP = D3D12_AUTO_BREADCRUMB_OP_SETMARKER;
        const D: D3D12_AUTO_BREADCRUMB_OP = D3D12_AUTO_BREADCRUMB_OP_DISPATCH;
        const B: D3D12_AUTO_BREADCRUMB_OP = D3D12_AUTO_BREADCRUMB_OP_BARRIER;
        let named = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let kept_zero: Names = [named(&["cs_first_frame"])].into();
        let kept_done: Names = [named(&["cs_early", "cs_tail_async"])].into();
        let h_zero = [M, D];
        let h_done = [M, D, B, M, D];
        let nodes = [
            Node { done: 0, count: h_zero.len(), history: &h_zero, kept: Some(&kept_zero), list: "direct-0".into(), queue: "direct".into() },
            Node { done: h_done.len(), count: h_done.len(), history: &h_done, kept: Some(&kept_done), list: "async-1".into(), queue: "compute".into() },
            Node { done: 0, count: 1, history: &[D], kept: None, list: "files copy list".into(), queue: "files copy queue".into() },
        ];
        let says = report_nodes(&nodes);
        assert!(says.contains("no list stopped mid-way (saw 3 breadcrumb nodes: 2 at 0, 1 finished, 0 empty)"), "{says}");
        assert!(says.contains("(\"direct-0\", on the queue \"direct\") was at command 0 of 2"), "{says}");
        assert!(says.contains("[0 HERE cs_first_frame]"), "{says}");
        assert!(says.contains("(\"async-1\", on the queue \"compute\") finished command 5 of 5 (tail)"), "{says}");
        assert!(says.contains("[1 HERE cs_tail_async]"), "{says}");
        assert!(says.contains("(\"files copy list\", on the queue \"files copy queue\") was at command 0 of 1"), "{says}");

        // When a mid-list node exists, only the mid-list node is reported.
        let mid_nodes = [
            Node { done: 0, count: h_zero.len(), history: &h_zero, kept: Some(&kept_zero), list: "idle".into(), queue: String::new() },
            Node { done: 4, count: h_done.len(), history: &h_done, kept: Some(&kept_done), list: "active".into(), queue: String::new() },
        ];
        let mid_says = report_nodes(&mid_nodes);
        assert!(mid_says.contains("stopped at command 4 of 5") && mid_says.contains("[1 HERE cs_tail_async]"), "{mid_says}");
        assert!(!mid_says.contains("cs_first_frame"), "{mid_says}");

        // Empty list of nodes still says something explicit.
        assert!(report_nodes(&[]).contains("no breadcrumb lists from the runtime"));

        // Non-renderer named lists (`files copy list`, `FSR`) are NOT hidden even when >6 renderer lists exist.
        let mut many: Vec<Node<'_>> = (0..10)
            .map(|i| Node { done: 0, count: h_zero.len(), history: &h_zero, kept: Some(&kept_zero), list: format!("r-{i}"), queue: "direct".into() })
            .collect();
        many.push(Node { done: 0, count: 1, history: &[D], kept: None, list: "fsr-upscaler".into(), queue: "direct".into() });
        let many_says = report_nodes(&many);
        assert!(many_says.contains("(\"fsr-upscaler\", on the queue \"direct\") was at command 0 of 1"), "{many_says}");
        assert!(many_says.contains("(\"r-9\", on the queue \"direct\") was at command 0 of 2"), "{many_says}");
    }

    #[test]
    fn try_recent_crumbs_formats_tail_and_never_blocks_when_lists_mutex_is_held() {
        let key = 0xDEAD_2720usize;
        let markers: Vec<String> = (0..6).map(|i| format!("cs=f22a76fcb967ee5{i}")).collect();
        record_for_test(key, markers);
        let summary = try_recent_crumbs(key, 3).expect("crumbs present");
        assert_eq!(
            summary,
            "markers=6 [... #3 cs=f22a76fcb967ee53 | #4 cs=f22a76fcb967ee54 | #5 cs=f22a76fcb967ee55]"
        );

        let all = try_recent_crumbs(key, 10).expect("full crumbs");
        assert!(all.starts_with("markers=6 [#0 cs=f22a76fcb967ee50 |") && !all.contains("..."), "{all}");

        // Hold `LISTS` on this thread; `try_recent_crumbs` MUST return immediately with `<crash::LISTS locked>` (zero deadlock).
        let guard = lock_lists_for_test();
        assert_eq!(try_recent_crumbs(key, 3).as_deref(), Some("<crash::LISTS locked>"));
        drop(guard);
        lists().remove(&key);
    }
}
