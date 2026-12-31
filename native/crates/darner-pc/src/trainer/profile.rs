//! Criminal Profile / Honor ("No Honor") live editor for Jason & Lucia (build `1.0.2.1`).
//!
//! Uses exclusively retail-PE-verified `1.0.2.1` temperament natives already proven safe outside a
//! live `scrThread`:
//! - `GET_TEMPER_VALUE` (`0xdbc5fd94e329b1b7`), `SET_TEMPER_VALUE` (`0x4fa3a918d3a62600`)
//! - `GET_TEMPER_CONDITION` (`0x8e7e5529d775cc9f`), `SET_TEMPER_CONDITION` (`0xb99ba0e3611effbb`)
//! - `GET_TEMPER_LEVEL` (`0x6fd083ffcf8d1155`)
//! - `GET_PLAYER_CHARACTER_HASH` (`0x6bb683fc651cce47`)
use std::sync::atomic::{AtomicBool, AtomicI8, AtomicU32, Ordering::*};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::{N as BaseN, call as base_call, f};

/// Character temper hashes (`joaat("jason")`, `joaat("lucia")`).
pub const JASON_HASH: u64 = 0x257E_5BAC;
pub const LUCIA_HASH: u64 = 0x2FE5_AF54;
/// Active lead hashes returned by `GET_PLAYER_CHARACTER_HASH`.
pub const JASON_LEAD: u32 = 0x072B_3FF4;
pub const LUCIA_LEAD: u32 = 0xD058_819F;

pub const MIN_SCORE: f32 = -100.0;
pub const MAX_SCORE: f32 = 10.0;
pub const IRREDEEMABLE_CONDITION: i32 = 3;

/// Preset profiles in UI order (matches GTA VI pause menu + `No Honor` / `Kerosene`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ProfilePreset {
    Professional = 0, // Redeemable / Professional (+4.0, condition 0, level 7)
    Hardened = 1,     // Pragmatic / Hardened (-26.0, condition 0, level 5)
    Violent = 2,      // Violent (-56.0, condition 0, level 4)
    Psycho = 3,       // Chaotic / Psycho (-86.0, condition 0, level 2)
    Irredeemable = 4, // Irredeemable (condition 3)
    Neutral = 5,      // Reset neutral (-15.0, condition 0)
}

impl ProfilePreset {
    pub const ALL: [ProfilePreset; 6] = [
        ProfilePreset::Professional,
        ProfilePreset::Hardened,
        ProfilePreset::Violent,
        ProfilePreset::Psycho,
        ProfilePreset::Irredeemable,
        ProfilePreset::Neutral,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ProfilePreset::Professional => "Professional (Redeemable)",
            ProfilePreset::Hardened => "Hardened",
            ProfilePreset::Violent => "Violent",
            ProfilePreset::Psycho => "Psycho",
            ProfilePreset::Irredeemable => "Irredeemable",
            ProfilePreset::Neutral => "Reset Neutral",
        }
    }

    pub fn target_score_and_condition(self) -> (f32, i32) {
        match self {
            ProfilePreset::Professional => (4.0, 0),
            ProfilePreset::Hardened => (-26.0, 0),
            ProfilePreset::Violent => (-56.0, 0),
            ProfilePreset::Psycho => (-86.0, 0),
            ProfilePreset::Irredeemable => (-86.0, IRREDEEMABLE_CONDITION),
            ProfilePreset::Neutral => (-15.0, 0),
        }
    }
}

/// Decodes a live tier name from `(level, condition, score)` matching `1.0.2.1` rules.
pub fn tier_name(level: i32, condition: i32, score: f32) -> &'static str {
    if condition == IRREDEEMABLE_CONDITION {
        return "Irredeemable";
    }
    if condition == 1 || condition == 2 {
        return "Psycho (Cracked)";
    }
    match level {
        7 => "Professional",
        5 => "Hardened",
        4 => "Violent",
        2 => "Psycho",
        _ => {
            if score > -11.0 {
                "Professional"
            } else if score > -41.0 {
                "Hardened"
            } else if score > -71.0 {
                "Violent"
            } else {
                "Psycho"
            }
        }
    }
}

/// Live snapshot of both protagonists' Criminal Profiles for the F4 UI.
#[derive(Clone, Copy, Debug)]
pub struct ProfileSnapshot {
    pub valid: bool,
    pub active_who: usize, // 0 = Jason, 1 = Lucia
    pub scores: [f32; 2],
    pub levels: [i32; 2],
    pub conditions: [i32; 2],
}

impl Default for ProfileSnapshot {
    fn default() -> Self {
        Self { valid: false, active_who: 0, scores: [0.0; 2], levels: [7, 7], conditions: [0, 0] }
    }
}

impl ProfileSnapshot {
    pub fn summary(&self, who: usize) -> String {
        if !self.valid {
            return "Reading...".to_owned();
        }
        let w = who.min(1);
        format!("{} ({:.0})", tier_name(self.levels[w], self.conditions[w], self.scores[w]), self.scores[w])
    }
}

static SNAPSHOT: Mutex<ProfileSnapshot> = Mutex::new(ProfileSnapshot {
    valid: false,
    active_who: 0,
    scores: [0.0; 2],
    levels: [7, 7],
    conditions: [0, 0],
});

/// Pending commands per character (`0 = Jason`, `1 = Lucia`).
#[derive(Default)]
struct Pending {
    apply: [Option<(f32, i32)>; 2],
    lock_target: [(f32, i32); 2],
}

static PENDING: Mutex<Pending> = Mutex::new(Pending {
    apply: [None, None],
    lock_target: [(4.0, 0), (4.0, 0)],
});
static LOCK_ENABLED: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
static TARGET_WHO: AtomicI8 = AtomicI8::new(0); // 0 = Jason, 1 = Lucia
static UI_SCORE: [AtomicU32; 2] = [AtomicU32::new(0.0f32.to_bits()), AtomicU32::new(0.0f32.to_bits())];

fn snap_lock() -> std::sync::MutexGuard<'static, ProfileSnapshot> {
    SNAPSHOT.lock().unwrap_or_else(PoisonError::into_inner)
}

fn pend_lock() -> std::sync::MutexGuard<'static, Pending> {
    PENDING.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn clamp_score(v: f32) -> f32 {
    if v.is_finite() { v.clamp(MIN_SCORE, MAX_SCORE) } else { 0.0 }
}

pub fn snapshot() -> ProfileSnapshot {
    *snap_lock()
}

pub fn selected_who() -> usize {
    (TARGET_WHO.load(Acquire).max(0) as usize).min(1)
}

pub fn set_selected_who(who: usize) {
    TARGET_WHO.store((who.min(1)) as i8, Release);
}

pub fn is_locked(who: usize) -> bool {
    LOCK_ENABLED[who.min(1)].load(Acquire)
}

pub fn set_locked(who: usize, on: bool) {
    let w = who.min(1);
    LOCK_ENABLED[w].store(on, Release);
    if on {
        let s = snapshot();
        let target = if s.valid { (s.scores[w], s.conditions[w]) } else { (4.0, 0) };
        pend_lock().lock_target[w] = target;
    }
}

pub fn request_preset(who: usize, preset: ProfilePreset) {
    let w = who.min(1);
    let (score, cond) = preset.target_score_and_condition();
    let score = clamp_score(score);
    UI_SCORE[w].store(score.to_bits(), Release);
    let mut p = pend_lock();
    p.apply[w] = Some((score, cond));
    if is_locked(w) {
        p.lock_target[w] = (score, cond);
    }
}

pub fn request_score(who: usize, score: f32) {
    let w = who.min(1);
    let clamped = clamp_score(score);
    UI_SCORE[w].store(clamped.to_bits(), Release);
    let mut p = pend_lock();
    p.apply[w] = Some((clamped, 0));
    if is_locked(w) {
        p.lock_target[w] = (clamped, 0);
    }
}

pub fn current_slider_score(who: usize) -> f32 {
    let w = who.min(1);
    let s = snapshot();
    if s.valid {
        s.scores[w]
    } else {
        f32::from_bits(UI_SCORE[w].load(Acquire))
    }
}

pub fn reset_locks() {
    LOCK_ENABLED[0].store(false, Release);
    LOCK_ENABLED[1].store(false, Release);
}

pub(super) fn has_work() -> bool {
    LOCK_ENABLED[0].load(Relaxed)
        || LOCK_ENABLED[1].load(Relaxed)
        || {
            let p = pend_lock();
            p.apply[0].is_some() || p.apply[1].is_some()
        }
}

/// Runs on the script thread (called from `ext::tick`).
pub(super) fn tick(now: Instant, last_poll: &mut Option<Instant>, want_poll: bool, active_char_hash: Option<u32>) {
    const HASHES: [u64; 2] = [JASON_HASH, LUCIA_HASH];

    // 1. Apply any pending UI edits immediately.
    let pending = {
        let mut p = pend_lock();
        [p.apply[0].take(), p.apply[1].take()]
    };
    let mut changed = false;
    for (who, req) in pending.into_iter().enumerate() {
        if let Some((score, cond)) = req {
            let ch = HASHES[who];
            base_call(BaseN::SetTemperCondition, &[ch, cond as u32 as u64]);
            if cond == 0 {
                base_call(BaseN::SetTemperValue, &[ch, f(clamp_score(score))]);
            }
            changed = true;
        }
    }

    // 2. Periodically enforce locks & refresh live snapshot (~2 Hz when open or locked).
    let due = changed || last_poll.is_none_or(|at| now.duration_since(at) >= Duration::from_millis(500));
    if !due || (!want_poll && !LOCK_ENABLED[0].load(Relaxed) && !LOCK_ENABLED[1].load(Relaxed) && !changed) {
        return;
    }
    *last_poll = Some(now);

    let mut snap = ProfileSnapshot::default();
    if let Some(h) = active_char_hash {
        snap.active_who = usize::from(h == LUCIA_LEAD);
    }
    let mut got_any = false;
    let lock_targets = pend_lock().lock_target;
    for (who, &ch) in HASHES.iter().enumerate() {
        let score = base_call(BaseN::GetTemperValue, &[ch]).map(|r| f32::from_bits(r[0] as u32));
        let cond = base_call(BaseN::GetTemperCondition, &[ch]).map(|r| r[0] as u32 as i32);
        let lvl = base_call(BaseN::GetTemperLevel, &[ch]).map(|r| r[0] as u32 as i32);
        if let (Some(sc), Some(co), Some(lv)) = (score, cond, lvl) {
            got_any = true;
            if is_locked(who) {
                let (want_sc, want_co) = lock_targets[who];
                if co != want_co {
                    base_call(BaseN::SetTemperCondition, &[ch, want_co as u32 as u64]);
                }
                if want_co == 0 && sc.is_finite() && (sc - want_sc).abs() >= 0.5 {
                    base_call(BaseN::SetTemperValue, &[ch, f(clamp_score(want_sc))]);
                }
            }
            snap.scores[who] = if sc.is_finite() { sc } else { 0.0 };
            snap.conditions[who] = co;
            snap.levels[who] = lv;
        }
    }
    snap.valid = got_any;
    if got_any {
        *snap_lock() = snap;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tier_decoding_matches_1_0_2_1_temperament_bands() {
        assert_eq!(tier_name(7, 0, 4.0), "Professional");
        assert_eq!(tier_name(5, 0, -26.0), "Hardened");
        assert_eq!(tier_name(4, 0, -56.0), "Violent");
        assert_eq!(tier_name(2, 0, -86.0), "Psycho");
        assert_eq!(tier_name(7, IRREDEEMABLE_CONDITION, 4.0), "Irredeemable");
        assert_eq!(tier_name(2, 1, -90.0), "Psycho (Cracked)");
        assert_eq!(tier_name(0, 0, -5.0), "Professional");
        assert_eq!(tier_name(0, 0, -80.0), "Psycho");
    }

    #[test]
    fn score_clamping_and_presets_stay_in_bounds() {
        assert_eq!(clamp_score(-999.0), MIN_SCORE);
        assert_eq!(clamp_score(500.0), MAX_SCORE);
        assert_eq!(clamp_score(f32::NAN), 0.0);
        for p in ProfilePreset::ALL {
            let (s, c) = p.target_score_and_condition();
            assert!((MIN_SCORE..=MAX_SCORE).contains(&s));
            assert!(c == 0 || c == IRREDEEMABLE_CONDITION);
        }
    }
}
