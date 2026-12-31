//! Watchdog hang diagnostics for GTA VI `1.0.2.1`'s `"GPU Loc Sig"` 30-second stall kill (`title+0x023cf620` -> `+0x023cf683`).
//!
//! Retail `1.0.2.1` runs a watchdog thread (`0x02215a60`) that checks the frame heartbeat at
//! `title+0x071b6338` once per second. While the Main Thread waits on the Render Thread semaphore
//! (`0x0a210cf8`) inside `0x023cf6a0`, it installs `0x023cf620` as the watchdog callback in
//! `title+0x071b6348`. If the heartbeat stops advancing for 30 consecutive seconds, the watchdog
//! calls `0x023cf620`, which hashes GPU breadcrumb state (`"GPU Loc Sig"`) and deliberately faults
//! at `0x023cf683` (`mov dword ptr [0], 0x4d8bd421`).
//!
//! Detouring `0x023cf620` captures every other thread's unwound `module+rva` stack directly into
//! the tracing log (deduplicated, without taking loader locks while any thread is suspended) and
//! flushes `darner_core::logging::written()` inside a 4-second timeout before chaining to the
//! retail handler so a future hang leaves full actionable thread forensics on disk.
//!
//! `DARNER_WATCHDOG_DIAG=0`: leaves `0x023cf620` untouched.
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

/// Retail `"GPU Loc Sig"` watchdog callback entry (`sub rsp, 0x48; call 0x2483ea0`).
const CALLBACK_RVA: usize = 0x023C_F620;
const CALLBACK_ENTRY: [u8; 9] = [
    0x48, 0x83, 0xEC, 0x48, // sub rsp, 0x48
    0xE8, 0x77, 0x48, 0x0B, 0x00, // call 0x2483ea0
];
const CALLBACK_RIP_REL: [usize; 1] = [5];

/// Deliberate null-write instruction inside `0x023cf620` (`mov dword ptr [0], 0x4d8bd421`).
#[cfg(test)]
const FAULT_RVA: usize = 0x023C_F683;
#[cfg(test)]
const FAULT_BYTES: [u8; 11] = [0xC7, 0x04, 0x25, 0x00, 0x00, 0x00, 0x00, 0x21, 0xD4, 0x8B, 0x4D];
/// Watchdog heartbeat global (`title+0x071b6338`).
const HEARTBEAT_RVA: usize = 0x071B_6338;

const SWITCH: &str = "DARNER_WATCHDOG_DIAG";
const DUMP_TIMEOUT: Duration = Duration::from_secs(4);

static BASE: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static LOGGED: AtomicBool = AtomicBool::new(false);

/// Groups threads with identical unwound frame vectors into concise log lines (`af94f84d` format).
fn format_stack_groups(
    total_threads: usize,
    raw: Vec<(u32, String, Vec<u64>)>,
    mut locate: impl FnMut(usize) -> String,
) -> Vec<String> {
    let mut groups: Vec<(Vec<u64>, Vec<(u32, String)>)> = Vec::new();
    for (id, name, frames) in raw {
        if frames.is_empty() {
            continue;
        }
        match groups.iter_mut().find(|(stack, _)| *stack == frames) {
            Some((_, owners)) => owners.push((id, name)),
            None => groups.push((frames, vec![(id, name)])),
        }
    }
    let mut lines = Vec::with_capacity(groups.len() + 1);
    lines.push(format!("watchdog stacks: {total_threads} threads in {} distinct places", groups.len()));
    for (stack, owners) in groups {
        let who: Vec<String> = owners
            .into_iter()
            .map(|(id, name)| if name.is_empty() { format!("tid={id}") } else { format!("tid={id} \"{name}\"") })
            .collect();
        let places: Vec<String> = stack.into_iter().take(12).map(|pc| locate(pc as usize)).collect();
        lines.push(format!("  [{}] -> {}", who.join(", "), places.join(" < ")));
    }
    lines
}

fn dump_all_threads_to_log() {
    let base = BASE.load(Ordering::Acquire);
    let heartbeat = if base != 0 {
        // SAFETY: `HEARTBEAT_RVA` is the permanent aligned u64 watchdog heartbeat in the mapped image.
        unsafe { &*((base + HEARTBEAT_RVA) as *const AtomicU64) }.load(Ordering::Relaxed)
    } else {
        0
    };
    tracing::error!(
        heartbeat,
        fault_rva = "+0x23cf683",
        "the game stood still for 30 s while main waited on render thread (GPU Loc Sig watchdog); capturing all thread stacks:"
    );
    // Capture every thread stack before calling `locate()` (which queries module info / loader lock).
    let threads = darner_loader::Thread::others();
    let total = threads.len();
    let mut captured = Vec::with_capacity(total);
    let mut frames = Vec::new();
    for thread in &threads {
        thread.stack(&mut frames);
        captured.push((thread.id(), thread.name(), frames.clone()));
    }
    drop(threads);
    for line in format_stack_groups(total, captured, darner_loader::locate) {
        tracing::error!("{line}");
    }
    // Arm DRED PageFault + AutoBreadcrumbs (`watch-the-card.txt`) for the next start even when this 30 s watchdog
    // terminates the process before WDDM finishes capturing its kernel dump and sets `GetDeviceRemovedReason()`.
    crate::settings::watch_next_starts();
    for line in crate::render::submit::try_watchdog_forensics() {
        tracing::error!("{line}");
    }
    darner_core::logging::written();
}

extern "system" fn on_gpu_loc_sig_watchdog() {
    if !LOGGED.swap(true, Ordering::AcqRel) {
        let (tx, rx) = mpsc::channel();
        if std::thread::Builder::new()
            .name("pc-watchdog-diag".into())
            .spawn(move || {
                dump_all_threads_to_log();
                let _ = tx.send(());
            })
            .is_ok()
        {
            let _ = rx.recv_timeout(DUMP_TIMEOUT);
        } else {
            dump_all_threads_to_log();
        }
    }
    let orig = ORIGINAL.load(Ordering::Acquire);
    if orig != 0 {
        // SAFETY: `ORIGINAL` holds the trampoline for retail `0x023cf620` (`extern "system" fn()`).
        unsafe { std::mem::transmute::<usize, extern "system" fn()>(orig)() };
    }
}

fn disabled() -> bool {
    std::env::var(SWITCH).is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"))
}

/// Installs the `"GPU Loc Sig"` watchdog diagnostics hook at `base + 0x023cf620`.
///
/// # Safety
/// The `1.0.2.1` title image is mapped at `base` and no title threads are executing yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if disabled() {
        tracing::info!("the engine: watchdog stack diagnostics disabled ({SWITCH}=0)");
        return Ok(());
    }
    BASE.store(base, Ordering::Release);
    // SAFETY: exact 9-byte prologue verified by `darner_loader::detour`, RIP-relative call disp at +5 relocated.
    unsafe {
        darner_loader::detour(
            base + CALLBACK_RVA,
            &CALLBACK_ENTRY,
            &CALLBACK_RIP_REL,
            on_gpu_loc_sig_watchdog as *const () as usize,
            &ORIGINAL,
        )
    }
    .map_err(|why| format!("the engine: watchdog stack diagnostics at +{CALLBACK_RVA:#x}: {why}"))?;
    tracing::info!("the engine: watchdog stack diagnostics active at +{CALLBACK_RVA:#x} ({SWITCH}=0 turns it off)");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watchdog_stack_snapshot_groups_identical_stacks_and_formats_cleanly() {
        let raw = vec![
            (101, "main".to_owned(), vec![0x1000, 0x2000]),
            (102, "worker-1".to_owned(), vec![0x3000, 0x4000]),
            (103, String::new(), vec![0x3000, 0x4000]),
            (104, "ended".to_owned(), vec![]),
        ];
        let lines = format_stack_groups(4, raw, |pc| format!("mod+{pc:#x}"));
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], "watchdog stacks: 4 threads in 2 distinct places");
        assert!(lines[1].contains("tid=101 \"main\"") && lines[1].contains("mod+0x1000 < mod+0x2000"));
        assert!(lines[2].contains("tid=102 \"worker-1\", tid=103") && lines[2].contains("mod+0x3000 < mod+0x4000"));
    }

    #[test]
    fn retail_pe_watchdog_sites_match_live_binary() {
        let Ok(path) = std::env::var("HUSTLER_TEST_PROGRAM") else { return };
        let bytes = std::fs::read(&path).expect("read retail PE");
        let pe = u32::from_le_bytes(bytes[0x3c..0x40].try_into().unwrap()) as usize;
        let nsec = u16::from_le_bytes(bytes[pe + 6..pe + 8].try_into().unwrap()) as usize;
        let opt = u16::from_le_bytes(bytes[pe + 20..pe + 22].try_into().unwrap()) as usize;
        let sec_start = pe + 24 + opt;
        let rva_to_off = |rva: usize| -> usize {
            for i in 0..nsec {
                let s = sec_start + i * 40;
                let vs = u32::from_le_bytes(bytes[s + 8..s + 12].try_into().unwrap()) as usize;
                let va = u32::from_le_bytes(bytes[s + 12..s + 16].try_into().unwrap()) as usize;
                let rs = u32::from_le_bytes(bytes[s + 16..s + 20].try_into().unwrap()) as usize;
                let ro = u32::from_le_bytes(bytes[s + 20..s + 24].try_into().unwrap()) as usize;
                if rva >= va && rva < va + vs.max(rs) {
                    return ro + (rva - va);
                }
            }
            panic!("RVA {rva:#x} not mapped in retail PE");
        };

        // 1. Callback prologue at +0x023cf620 (`sub rsp, 0x48; call 0x2483ea0`).
        let cb_off = rva_to_off(CALLBACK_RVA);
        assert_eq!(&bytes[cb_off..cb_off + CALLBACK_ENTRY.len()], &CALLBACK_ENTRY, "callback prologue mismatch");

        // 2. Deliberate watchdog null-write at +0x023cf683 (`mov dword ptr [0], 0x4d8bd421`).
        let fault_off = rva_to_off(FAULT_RVA);
        assert_eq!(&bytes[fault_off..fault_off + FAULT_BYTES.len()], &FAULT_BYTES, "fault site mismatch");

        // 3. Registration inside RenderThread wait `0x023cf6a0` (`0x023cf6f7: lea rcx, [rip - 0xde]` -> `0x023cf620`).
        let reg_off = rva_to_off(0x023C_F6F7);
        assert_eq!(&bytes[reg_off..reg_off + 3], &[0x48, 0x8D, 0x0D], "lea rcx opcode mismatch");
        let disp = i32::from_le_bytes(bytes[reg_off + 3..reg_off + 7].try_into().unwrap());
        assert_eq!((0x023C_F6F7isize + 7 + disp as isize) as usize, CALLBACK_RVA, "lea target must be 0x023cf620");

        // 4. Watchdog thread `0x02215a60` heartbeat load (`0x02215c5d: mov rax, [rip + 0x4fa06d4]` -> `0x071b6338`).
        let hb_off = rva_to_off(0x0221_5C5D);
        assert_eq!(&bytes[hb_off..hb_off + 3], &[0x48, 0x8B, 0x05], "heartbeat load opcode mismatch");
        let hb_disp = i32::from_le_bytes(bytes[hb_off + 3..hb_off + 7].try_into().unwrap());
        assert_eq!((0x0221_5C5Disize + 7 + hb_disp as isize) as usize, HEARTBEAT_RVA, "heartbeat RVA mismatch");
    }
}
