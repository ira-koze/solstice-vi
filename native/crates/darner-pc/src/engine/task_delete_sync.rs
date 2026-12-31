//! Synchronizes the title's `g_bAllowImmediateTaskDelete` flag (`0x6C6_FA55`, retail `1.0.2.1`).
//!
//! Ported from PengVIn (`crates/pengvin-game/src/task_delete_sync.rs`, GPL-3.0-or-later).
//!
//! **What goes wrong.** `CTask::Delete` (`0x48_2540`) inspects global byte `0x6C6_FA55`:
//! when `1`, it destroys the task immediately; when `0`, workers enqueue deferred destruction onto
//! `[0x997_5298]`. Every write goes through `0x51E_E620` (`SetImmediateDelete(bool)`) across four
//! independent subsystems (Refcounted DAGs, Ped AI Phase 0, Simulation DAG `[0xAB7_60A0]`, and
//! Scoped guard `0x5BA_6E90`), only one of which tracks the atomic refcount at `0x712_77D8`.
//! Whenever the refcounted DAG finishes while Ped AI Phase 0 is still executing `aiTaskTree::UpdateTask`,
//! `0x509_8920` flips `0x6C6_FA55` back to `1`, letting a concurrent `CTask::Delete` overwrite a live
//! task's vtable with `fwRefAwareBase` and trap with `int3` at `+0x3BF4`.
//!
//! **What this does.** Intercepts all four subsystems (all seven callers of `0x51E_E620`) and
//! linearizes their holds plus the store to `0x6C6_FA55` under one gate mutex. `0x6C6_FA55` is
//! `1` if and only if all four subsystems hold zero disables; `CTask::Delete`'s hot-path read
//! stays lock-free.
//!
//! `DARNER_TASK_DELETE_SYNC=0` disables this module.
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};

const SWITCH: &str = "DARNER_TASK_DELETE_SYNC";

/// `g_bAllowImmediateTaskDelete` (initial value `1` in `.data`).
pub const FLAG_RVA: usize = 0x6C6_FA55;
/// Title's existing atomic DAG disable refcount (initial value `0` in `.bss`).
pub const REFCOUNT_RVA: usize = 0x712_77D8;
/// Offset of the flags dword inside `[0xAB7_60A0]`.
pub const SIM_DAG_FLAGS_OFFSET: usize = 0x480;

/// `SetImmediateDelete(bool cl)`: `mov [rip+...], cl; ret`.
pub const SET_IMMEDIATE_RVA: usize = 0x51E_E620;
pub const SET_IMMEDIATE_BYTES: [u8; 7] = [0x88, 0x0D, 0x2F, 0x14, 0xA8, 0x01, 0xC3];

/// `0x51E_E600`: atomic refcount increment (`0 -> 1` disables immediate delete).
pub const DAG_ACQUIRE_RVA: usize = 0x51E_E600;
pub const DAG_ACQUIRE_BYTES: [u8; 25] = [
    0xB8, 0x01, 0x00, 0x00, 0x00, 0xF0, 0x0F, 0xC1, 0x05, 0xCB, 0x91, 0xF3, 0x01, 0x85, 0xC0, 0x74,
    0x01, 0xC3, 0x31, 0xC9, 0xE9, 0x07, 0x00, 0x00, 0x00,
];

/// `0x509_8920`: atomic refcount decrement (`1 -> 0` re-enables immediate delete).
pub const DAG_RELEASE_RVA: usize = 0x509_8920;
pub const DAG_RELEASE_BYTES: [u8; 17] = [
    0xF0, 0xFF, 0x0D, 0xB1, 0xEE, 0x08, 0x02, 0x74, 0x01, 0xC3, 0xB1, 0x01, 0xE9, 0xEF, 0x5C, 0x15,
    0x00,
];

/// `0x20A_6230`: simulation DAG `[0xAB7_60A0]` flags setter (`[dag+0x480] = edx`).
pub const SIM_DAG_FLAGS_RVA: usize = 0x20A_6230;
pub const SIM_DAG_FLAGS_BYTES: [u8; 51] = [
    0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x89, 0xCF, 0x8B, 0x89, 0x80, 0x04, 0x00, 0x00, 0x89,
    0xD6, 0x83, 0xE1, 0x02, 0xD1, 0xE9, 0x40, 0xF6, 0xC6, 0x02, 0x0F, 0x94, 0xC0, 0x30, 0xC8, 0x75,
    0x05, 0xE8, 0xCA, 0x83, 0x14, 0x03, 0x89, 0xB7, 0x80, 0x04, 0x00, 0x00, 0x48, 0x83, 0xC4, 0x28,
    0x5F, 0x5E, 0xC3,
];

/// `0x9_383F..0x9_3854` inside `0x9_36B0` (Ped AI entering Phase 0).
pub const PED_AI_ENTER_CONTEXT_RVA: usize = 0x9_383F;
pub const PED_AI_ENTER_CONTEXT_BYTES: [u8; 21] = [
    0x80, 0x3D, 0x0F, 0xC2, 0xBD, 0x06, 0x01, 0x75, 0x0C, 0x31, 0xC9, 0x48, 0x83, 0xC4, 0x30, 0x5E,
    0xE9, 0xCC, 0xAD, 0x15, 0x05,
];
pub const PED_AI_ENTER_JNE_RVA: usize = 0x9_3846;
pub const PED_AI_ENTER_JNE_OLD: [u8; 2] = [0x75, 0x0C];
pub const PED_AI_ENTER_JNE_PATCH: [u8; 2] = [0x90, 0x90];
pub const PED_AI_ENTER_JMP_RVA: usize = 0x9_384F;
pub const PED_AI_ENTER_JMP_BYTES: [u8; 5] = [0xE9, 0xCC, 0xAD, 0x15, 0x05];

/// `0x9_36DF` inside `0x9_36B0` (Ped AI leaving Phase 0): `call 0x51E_E620`.
pub const PED_AI_LEAVE_CALL_RVA: usize = 0x9_36DF;
pub const PED_AI_LEAVE_CALL_BYTES: [u8; 5] = [0xE8, 0x3C, 0xAF, 0x15, 0x05];

/// `0x5BA_6ED7..0x5BA_6EEB` inside `0x5BA_6E90` (scoped guard enter).
pub const SCOPED_ENTER_CONTEXT_RVA: usize = 0x5BA_6ED7;
pub const SCOPED_ENTER_CONTEXT_BYTES: [u8; 20] = [
    0x40, 0x8A, 0x2D, 0x77, 0x8B, 0x0C, 0x01, 0x40, 0x80, 0xFD, 0x01, 0x75, 0x07, 0x31, 0xC9, 0xE8,
    0x35, 0x77, 0x64, 0xFF,
];
pub const SCOPED_ENTER_LOAD_RVA: usize = 0x5BA_6ED7;
pub const SCOPED_ENTER_LOAD_OLD: [u8; 7] = [0x40, 0x8A, 0x2D, 0x77, 0x8B, 0x0C, 0x01];
pub const SCOPED_ENTER_LOAD_PATCH: [u8; 7] = [0x40, 0xB5, 0x01, 0x90, 0x90, 0x90, 0x90];
pub const SCOPED_ENTER_CALL_RVA: usize = 0x5BA_6EE6;
pub const SCOPED_ENTER_CALL_BYTES: [u8; 5] = [0xE8, 0x35, 0x77, 0x64, 0xFF];

/// `0x5BA_6F78..0x5BA_6F84` inside `0x5BA_6E90` (scoped guard leave).
pub const SCOPED_LEAVE_CONTEXT_RVA: usize = 0x5BA_6F78;
pub const SCOPED_LEAVE_CONTEXT_BYTES: [u8; 12] = [
    0x40, 0x84, 0xED, 0x74, 0x07, 0xB1, 0x01, 0xE8, 0x9C, 0x76, 0x64, 0xFF,
];
pub const SCOPED_LEAVE_CALL_RVA: usize = 0x5BA_6F7F;
pub const SCOPED_LEAVE_CALL_BYTES: [u8; 5] = [0xE8, 0x9C, 0x76, 0x64, 0xFF];

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct GateState {
    dag_holds: u32,
    ped_ai_phase0: bool,
    sim_dag_disable: bool,
    scoped_holds: u32,
}

impl GateState {
    const fn new() -> Self {
        Self {
            dag_holds: 0,
            ped_ai_phase0: false,
            sim_dag_disable: false,
            scoped_holds: 0,
        }
    }

    #[inline]
    const fn allows_immediate_delete(&self) -> bool {
        self.dag_holds == 0 && !self.ped_ai_phase0 && !self.sim_dag_disable && self.scoped_holds == 0
    }

    #[inline]
    const fn sim_dag_disables(flags: u32) -> bool {
        (flags & 0x3) == 0x3
    }
}

struct Gate {
    state: Mutex<GateState>,
    underflows: AtomicU64,
}

impl Gate {
    const fn new() -> Self {
        Self {
            state: Mutex::new(GateState::new()),
            underflows: AtomicU64::new(0),
        }
    }

    fn update(&self, flag: &AtomicU8, refcount: &AtomicU32, mutate: impl FnOnce(&mut GateState) -> bool) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let underflow = mutate(&mut guard);
        refcount.store(guard.dag_holds, Ordering::Release);
        flag.store(u8::from(guard.allows_immediate_delete()), Ordering::Release);
        drop(guard);
        if underflow {
            let count = self.underflows.fetch_add(1, Ordering::Relaxed) + 1;
            if count == 1 || count.is_power_of_two() {
                tracing::warn!(count, "task delete sync: hold count underflow saturated at zero");
            }
        }
    }

    fn dag_acquire(&self, flag: &AtomicU8, refcount: &AtomicU32) {
        self.update(flag, refcount, |s| {
            s.dag_holds = s.dag_holds.saturating_add(1);
            false
        });
    }

    fn dag_release(&self, flag: &AtomicU8, refcount: &AtomicU32) {
        self.update(flag, refcount, |s| {
            if let Some(next) = s.dag_holds.checked_sub(1) {
                s.dag_holds = next;
                false
            } else {
                true
            }
        });
    }

    fn ped_ai_enter(&self, flag: &AtomicU8, refcount: &AtomicU32) {
        self.update(flag, refcount, |s| {
            s.ped_ai_phase0 = true;
            false
        });
    }

    fn ped_ai_leave(&self, flag: &AtomicU8, refcount: &AtomicU32) {
        self.update(flag, refcount, |s| {
            s.ped_ai_phase0 = false;
            false
        });
    }

    fn sim_dag_set_flags(&self, flag: &AtomicU8, refcount: &AtomicU32, new_flags: u32) {
        self.update(flag, refcount, |s| {
            s.sim_dag_disable = GateState::sim_dag_disables(new_flags);
            false
        });
    }

    fn scoped_acquire(&self, flag: &AtomicU8, refcount: &AtomicU32) {
        self.update(flag, refcount, |s| {
            s.scoped_holds = s.scoped_holds.saturating_add(1);
            false
        });
    }

    fn scoped_release(&self, flag: &AtomicU8, refcount: &AtomicU32) {
        self.update(flag, refcount, |s| {
            if let Some(next) = s.scoped_holds.checked_sub(1) {
                s.scoped_holds = next;
                false
            } else {
                true
            }
        });
    }
}

static GATE: Gate = Gate::new();
static FLAG_ADDR: AtomicUsize = AtomicUsize::new(0);
static REFCOUNT_ADDR: AtomicUsize = AtomicUsize::new(0);

#[inline]
fn guest_targets() -> (&'static AtomicU8, &'static AtomicU32) {
    let flag_ptr = FLAG_ADDR.load(Ordering::Acquire) as *mut u8;
    let refcount_ptr = REFCOUNT_ADDR.load(Ordering::Acquire) as *mut u32;
    // SAFETY: `install` stores aligned mapped image globals before patching any site.
    unsafe { (AtomicU8::from_ptr(flag_ptr), AtomicU32::from_ptr(refcount_ptr)) }
}

extern "win64" fn dag_acquire_hook() {
    let (flag, refcount) = guest_targets();
    GATE.dag_acquire(flag, refcount);
}

extern "win64" fn dag_release_hook() {
    let (flag, refcount) = guest_targets();
    GATE.dag_release(flag, refcount);
}

extern "win64" fn ped_ai_enter_hook(_allow: u8) {
    let (flag, refcount) = guest_targets();
    GATE.ped_ai_enter(flag, refcount);
}

extern "win64" fn ped_ai_leave_hook(_allow: u8) {
    let (flag, refcount) = guest_targets();
    GATE.ped_ai_leave(flag, refcount);
}

extern "win64" fn sim_dag_set_flags_hook(dag: *mut u8, new_flags: u32) {
    let (flag, refcount) = guest_targets();
    GATE.sim_dag_set_flags(flag, refcount, new_flags);
    if !dag.is_null() {
        // SAFETY: `dag` is the title's `[0xAB7_60A0]` simulation DAG instance.
        unsafe { dag.add(SIM_DAG_FLAGS_OFFSET).cast::<u32>().write(new_flags) };
    }
}

extern "win64" fn scoped_acquire_hook(_allow: u8) {
    let (flag, refcount) = guest_targets();
    GATE.scoped_acquire(flag, refcount);
}

extern "win64" fn scoped_release_hook(_allow: u8) {
    let (flag, refcount) = guest_targets();
    GATE.scoped_release(flag, refcount);
}

const VERIFY_ALL: [(usize, &[u8], &str); 8] = [
    (SET_IMMEDIATE_RVA, &SET_IMMEDIATE_BYTES, "SetImmediateDelete"),
    (DAG_ACQUIRE_RVA, &DAG_ACQUIRE_BYTES, "dag_acquire"),
    (DAG_RELEASE_RVA, &DAG_RELEASE_BYTES, "dag_release"),
    (SIM_DAG_FLAGS_RVA, &SIM_DAG_FLAGS_BYTES, "sim_dag_flags"),
    (PED_AI_ENTER_CONTEXT_RVA, &PED_AI_ENTER_CONTEXT_BYTES, "Ped AI Phase 0 enter"),
    (PED_AI_LEAVE_CALL_RVA, &PED_AI_LEAVE_CALL_BYTES, "Ped AI Phase 0 leave"),
    (SCOPED_ENTER_CONTEXT_RVA, &SCOPED_ENTER_CONTEXT_BYTES, "scoped guard enter"),
    (SCOPED_LEAVE_CONTEXT_RVA, &SCOPED_LEAVE_CONTEXT_BYTES, "scoped guard leave"),
];

fn disabled() -> bool {
    std::env::var(SWITCH).is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"))
}

/// Installs the retail `1.0.2.1` `g_bAllowImmediateTaskDelete` synchronization fix.
///
/// # Safety
/// The `1.0.2.1` title image is mapped at `base` and no title threads are executing yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if disabled() {
        tracing::info!("the engine: task delete sync disabled ({SWITCH}=0)");
        return Ok(());
    }
    for &(rva, expected, what) in &VERIFY_ALL {
        // SAFETY: mapped title image by contract.
        let found = unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) };
        if found != expected {
            return Err(format!("the engine: task delete sync: {what} at +{rva:#x} bytes differ"));
        }
    }

    FLAG_ADDR.store(base + FLAG_RVA, Ordering::Release);
    REFCOUNT_ADDR.store(base + REFCOUNT_RVA, Ordering::Release);

    // SAFETY: all 8 sites verified above; no title threads running yet.
    unsafe {
        darner_loader::replace(base + DAG_ACQUIRE_RVA, &DAG_ACQUIRE_BYTES[..5], dag_acquire_hook as *const () as usize)
            .map_err(|e| format!("task_delete_sync::dag_acquire: {e}"))?;
        darner_loader::replace(base + DAG_RELEASE_RVA, &DAG_RELEASE_BYTES[..5], dag_release_hook as *const () as usize)
            .map_err(|e| format!("task_delete_sync::dag_release: {e}"))?;
        darner_loader::replace(base + SIM_DAG_FLAGS_RVA, &SIM_DAG_FLAGS_BYTES[..6], sim_dag_set_flags_hook as *const () as usize)
            .map_err(|e| format!("task_delete_sync::sim_dag_flags: {e}"))?;
        darner_loader::replace(base + PED_AI_ENTER_JMP_RVA, &PED_AI_ENTER_JMP_BYTES, ped_ai_enter_hook as *const () as usize)
            .map_err(|e| format!("task_delete_sync::ped_ai_enter: {e}"))?;
        darner_loader::call_site(base + PED_AI_LEAVE_CALL_RVA, &PED_AI_LEAVE_CALL_BYTES, ped_ai_leave_hook as *const () as usize)
            .map_err(|e| format!("task_delete_sync::ped_ai_leave: {e}"))?;
        darner_loader::call_site(base + SCOPED_ENTER_CALL_RVA, &SCOPED_ENTER_CALL_BYTES, scoped_acquire_hook as *const () as usize)
            .map_err(|e| format!("task_delete_sync::scoped_enter: {e}"))?;
        darner_loader::call_site(base + SCOPED_LEAVE_CALL_RVA, &SCOPED_LEAVE_CALL_BYTES, scoped_release_hook as *const () as usize)
            .map_err(|e| format!("task_delete_sync::scoped_leave: {e}"))?;
        super::change(base, PED_AI_ENTER_JNE_RVA, &PED_AI_ENTER_JNE_OLD, &PED_AI_ENTER_JNE_PATCH, "task_delete_sync::ped_ai_jne")?;
        super::change(base, SCOPED_ENTER_LOAD_RVA, &SCOPED_ENTER_LOAD_OLD, &SCOPED_ENTER_LOAD_PATCH, "task_delete_sync::scoped_load")?;
    }
    tracing::info!("the engine: task delete sync active (unified all 4 g_bAllowImmediateTaskDelete holders [PengVIn]; {SWITCH}=0: off)");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};

    #[test]
    fn dag_release_keeps_immediate_delete_disabled_while_ped_ai_phase0_is_active() {
        let gate = Gate::new();
        let flag = AtomicU8::new(1);
        let refcount = AtomicU32::new(0);

        gate.sim_dag_set_flags(&flag, &refcount, 3);
        gate.dag_acquire(&flag, &refcount);
        assert_eq!((flag.load(Ordering::Acquire), refcount.load(Ordering::Acquire)), (0, 1));

        gate.sim_dag_set_flags(&flag, &refcount, 0);
        assert_eq!(flag.load(Ordering::Acquire), 0);
        gate.ped_ai_enter(&flag, &refcount);
        assert_eq!(flag.load(Ordering::Acquire), 0);

        gate.dag_release(&flag, &refcount);
        assert_eq!(refcount.load(Ordering::Acquire), 0);
        assert_eq!(flag.load(Ordering::Acquire), 0);

        gate.ped_ai_leave(&flag, &refcount);
        assert_eq!(flag.load(Ordering::Acquire), 1);
    }

    #[test]
    fn sim_dag_transitions_across_frames_preserve_other_holds_and_never_leak() {
        let gate = Gate::new();
        let flag = AtomicU8::new(1);
        let refcount = AtomicU32::new(0);
        for _ in 0..3 {
            gate.sim_dag_set_flags(&flag, &refcount, 3);
            gate.dag_acquire(&flag, &refcount);
            assert_eq!(flag.load(Ordering::Acquire), 0);
            gate.sim_dag_set_flags(&flag, &refcount, 0);
            gate.ped_ai_enter(&flag, &refcount);
            gate.ped_ai_leave(&flag, &refcount);
            assert_eq!(flag.load(Ordering::Acquire), 0);
            gate.sim_dag_set_flags(&flag, &refcount, 3);
            gate.dag_release(&flag, &refcount);
            assert_eq!(flag.load(Ordering::Acquire), 0);
            gate.sim_dag_set_flags(&flag, &refcount, 2);
            assert_eq!(flag.load(Ordering::Acquire), 1);
        }
    }

    #[test]
    fn concurrent_transitions_never_publish_allow_while_ped_ai_holds_gate() {
        let gate = Arc::new(Gate::new());
        let flag = Arc::new(AtomicU8::new(1));
        let refcount = Arc::new(AtomicU32::new(0));
        let start = Arc::new(Barrier::new(4));

        gate.ped_ai_enter(&flag, &refcount);
        let observed_one = Arc::new(AtomicU8::new(0));
        let mut handles = Vec::new();
        {
            let (g, f, r, s) = (Arc::clone(&gate), Arc::clone(&flag), Arc::clone(&refcount), Arc::clone(&start));
            handles.push(std::thread::spawn(move || {
                s.wait();
                for _ in 0..2_000 {
                    g.dag_acquire(&f, &r);
                    g.dag_release(&f, &r);
                }
            }));
        }
        {
            let (g, f, r, s) = (Arc::clone(&gate), Arc::clone(&flag), Arc::clone(&refcount), Arc::clone(&start));
            handles.push(std::thread::spawn(move || {
                s.wait();
                for _ in 0..2_000 {
                    g.sim_dag_set_flags(&f, &r, 3);
                    g.sim_dag_set_flags(&f, &r, 0);
                    g.sim_dag_set_flags(&f, &r, 2);
                }
            }));
        }
        {
            let (g, f, r, s) = (Arc::clone(&gate), Arc::clone(&flag), Arc::clone(&refcount), Arc::clone(&start));
            handles.push(std::thread::spawn(move || {
                s.wait();
                for _ in 0..2_000 {
                    g.scoped_acquire(&f, &r);
                    g.scoped_release(&f, &r);
                }
            }));
        }
        start.wait();
        for _ in 0..4_000 {
            if flag.load(Ordering::Acquire) != 0 {
                observed_one.store(1, Ordering::Relaxed);
            }
        }
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(observed_one.load(Ordering::Relaxed), 0);
        gate.ped_ai_leave(&flag, &refcount);
        assert_eq!((flag.load(Ordering::Acquire), refcount.load(Ordering::Acquire)), (1, 0));
    }

    #[test]
    #[ignore = "needs the game's program (HUSTLER_TEST_PROGRAM)"]
    fn task_delete_sync_sites_match_retail_pe() {
        let path = std::env::var("HUSTLER_TEST_PROGRAM").expect("HUSTLER_TEST_PROGRAM");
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
            panic!("RVA {rva:#x} not mapped in PE");
        };
        for &(rva, expected, what) in &VERIFY_ALL {
            let off = rva_to_off(rva);
            assert_eq!(&bytes[off..off + expected.len()], expected, "{what} at +{rva:#x}");
        }
    }
}
