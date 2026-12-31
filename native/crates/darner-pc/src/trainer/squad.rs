//! Bodyguards / Squad manager for Solstice VI (zero `scrThread` spawn/delete hazard!).
//!
//! Recruits up to 7 nearby human NPCs into the player's armed bodyguard squad using strictly
//! `scrThread`-free `1.0.2.1` natives (`GET_PED_NEARBY_PEDS`, `SET_PED_LAW_BEHAVIOUR`,
//! `GET_PED_GROUP_INDEX`, `SET_PED_AS_GROUP_MEMBER`, `SET_BLOCKING_OF_NON_TEMPORARY_EVENTS`,
//! `SET_PED_KEEP_TASK`, `TASK_FOLLOW_TO_OFFSET_OF_ENTITY`, `TASK_COMBAT_PED`).
//!
//! Never calls `VI_CREATE_PED_ASYNC` (requires script TLS program token) or `DELETE_ENTITY`
//! (dereferences `GetActiveThread()`), ensuring 100% crash-free operation from `scripthook`.
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::*};
use std::sync::{Mutex, PoisonError};

/// Maximum active bodyguards in the player's squad.
pub const MAX_GUARDS: usize = 7;

/// Formation offsets `(right_m, forward_m)` around the player leader.
pub const FORMATION: [[f32; 2]; MAX_GUARDS] = [
    [-1.6, -1.4],
    [1.6, -1.4],
    [-2.6, -2.8],
    [2.6, -2.8],
    [0.0, -3.2],
    [-3.4, -0.3],
    [3.4, -0.3],
];

static INVINCIBLE: AtomicBool = AtomicBool::new(true);
static ASK_RECRUIT: AtomicU8 = AtomicU8::new(0);
static ASK_DISMISS: AtomicBool = AtomicBool::new(false);
static GUARDS: Mutex<Vec<[u64; 2]>> = Mutex::new(Vec::new());

fn guards_lock() -> std::sync::MutexGuard<'static, Vec<[u64; 2]>> {
    GUARDS.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn invincible() -> bool {
    INVINCIBLE.load(Acquire)
}

pub fn set_invincible(on: bool) {
    INVINCIBLE.store(on, Release);
}

pub fn count() -> usize {
    guards_lock().len()
}

/// Queues recruiting `n` nearby human NPCs (`1..=7`) into the bodyguard squad.
pub fn request_recruit(n: u8) {
    let prev = ASK_RECRUIT.load(Acquire);
    ASK_RECRUIT.store(prev.saturating_add(n).min(MAX_GUARDS as u8), Release);
}

/// Queues dismissing all active bodyguards cleanly.
pub fn request_dismiss_all() {
    ASK_DISMISS.store(true, Release);
}

pub(super) fn take_recruit() -> usize {
    usize::from(ASK_RECRUIT.swap(0, AcqRel))
}

pub(super) fn take_dismiss() -> bool {
    ASK_DISMISS.swap(false, AcqRel)
}

pub(super) fn has_work() -> bool {
    ASK_RECRUIT.load(Relaxed) > 0 || ASK_DISMISS.load(Relaxed) || !guards_lock().is_empty()
}

pub(super) fn is_member(ped: [u64; 2]) -> bool {
    guards_lock().contains(&ped)
}

pub(super) fn add_member(ped: [u64; 2]) -> bool {
    if ped == [0, 0] {
        return false;
    }
    let mut g = guards_lock();
    if g.len() >= MAX_GUARDS || g.contains(&ped) {
        return false;
    }
    g.push(ped);
    true
}

pub(super) fn snapshot_members() -> Vec<[u64; 2]> {
    guards_lock().clone()
}

pub(super) fn retain_members(pred: impl FnMut(&[u64; 2]) -> bool) {
    guards_lock().retain(pred);
}

pub(super) fn clear_members() -> Vec<[u64; 2]> {
    std::mem::take(&mut *guards_lock())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn squad_caps_at_seven_and_deduplicates_handles() {
        let _ = clear_members();
        for i in 1..=10u64 {
            let added = add_member([i, 0]);
            assert_eq!(added, i <= MAX_GUARDS as u64);
        }
        assert_eq!(count(), MAX_GUARDS);
        assert!(!add_member([1, 0]));
        assert!(is_member([3, 0]));
        assert_eq!(clear_members().len(), MAX_GUARDS);
        assert_eq!(count(), 0);
    }
}
