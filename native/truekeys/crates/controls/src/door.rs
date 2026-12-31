//! Locked doors ask for MELEE_ATTACK_HOLD_ON. The native punch binding also
//! fires attack/draw and the other punch actions. At a stationary break-in
//! prompt the group can be ignored, while the single action works
//! (FiveNine/truekeys PR #282).
use crate::config::{Config, What};

pub const HOLD: usize = 0x134; // MELEE_ATTACK_HOLD_ON (0xc70bfbb8)
const PUNCH: usize = 0x135; // MELEE_ATTACK_LIGHT
const STRAFE: usize = 0x133; // MELEE_STRAFE
const INTERACT: usize = 0x2a5; // ID_2A5

pub fn watches(id: usize) -> bool {
    matches!(id, HOLD | PUNCH | STRAFE | INTERACT)
}

/// A standalone HUD token for `INPUT_MELEE_ATTACK_HOLD_ON`, never one component of a combination.
#[allow(dead_code)]
pub fn hint_token(token: &str) -> bool {
    if token.contains(',') {
        return false;
    }
    let body = token.trim_start_matches('~');
    let body = &body[..body.find(['~', '|']).unwrap_or(body.len())];
    if let Some(hex) = body.strip_prefix("INPUTHC_0x").or_else(|| body.strip_prefix("INPUTHC_0X")) {
        return u32::from_str_radix(hex, 16).ok() == Some(0xc70b_fbb8);
    }
    body.eq_ignore_ascii_case("INPUT_MELEE_ATTACK_HOLD_ON")
}

/// The physical key, plus the native source it would normally press.
pub type Source = (u16, u16);

/// Follow the existing punch binding, including a remapped [melee] key.
/// Explicit tap/hold macros or a higher-priority binding keep their own timing.
pub fn source(cfg: &Config, chain: &[usize], key: u16) -> Option<Source> {
    let native = cfg.keybind.iter().find(|(name, _)| name == "MELEE_ATTACK_HOLD_ON")?.1;
    match cfg.lookup(chain, key) {
        Some([t]) if !t.tap && !t.hold && !t.short && !t.toggle && t.what == What::Key(native) => Some((key, native)),
        None if native == key => Some((key, native)),
        _ => None,
    }
}

#[derive(Default)]
pub struct Door {
    watching: bool,
    ready: bool,
    warmup: u8,
    owned: Option<Source>,
    until: u64,
}

impl Door {
    /// The HUD can resolve the token before the reader is running. Only
    /// track reads near this prompt, and never rely on diagnostic logging.
    pub fn observe(&mut self, eligible: bool, hint: Option<bool>, read: impl Fn(usize, u32) -> bool) -> bool {
        if !eligible {
            // Stop the pulse on a menu or device change. If the key is
            // still held, its original punch must still wait for key-up.
            *self = Self { owned: self.owned, ..Self::default() };
            return false;
        }
        if let Some(shown) = hint {
            self.watching = shown;
            self.warmup = if shown { 12 } else { 0 };
        }
        let hold = self.watching && read(HOLD, 4);
        if hold {
            self.warmup = 0;
        } else if self.warmup > 0 {
            self.warmup -= 1;
        } else {
            self.watching = false;
        }
        // Only a real HUD prompt authorizes this route. Combat and a changed prompt still veto it.
        self.ready = hold && !read(PUNCH, 4) && !read(STRAFE, 4);
        self.watching
    }

    pub fn ready(&self) -> bool {
        self.ready && self.owned.is_none()
    }

    /// Only a fresh press can start a kick. Swallow its normal mouse/relay
    /// events until key-up so holding through the animation cannot punch.
    /// Return whether to send the isolated action for this frame.
    pub fn route(&mut self, now: u64, press: Option<Source>, held: &[u16], events: &mut alloc::vec::Vec<u16>) -> bool {
        if self.ready() {
            if let Some(src) = press {
                self.watching = false;
                self.ready = false;
                self.warmup = 0;
                self.owned = Some(src);
                self.until = now.saturating_add(170);
            }
        }
        if let Some((key, native)) = self.owned {
            if held.contains(&key) {
                events.retain(|&code| code != key && code != native);
            } else {
                self.owned = None;
            }
        }
        now < self.until
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn door(id: usize, _: u32) -> bool {
        id == HOLD
    }

    #[test]
    fn needs_the_prompt_and_isolated_read_outside_combat() {
        let mut d = Door::default();
        assert!(!d.observe(true, None, door));
        assert!(d.observe(true, Some(true), |_, _| false));
        assert!(!d.ready());
        assert!(d.observe(true, None, |i, _| i == INTERACT));
        assert!(!d.ready());
        for id in [PUNCH, STRAFE] {
            assert!(d.observe(true, None, |i, f| door(i, f) || i == id));
            assert!(!d.ready());
        }
        assert!(d.observe(true, None, door) && d.ready());
        assert!(!d.observe(true, None, |_, _| false));
        assert!(!d.observe(true, None, door));
        assert!(!d.ready());
        assert!(watches(HOLD) && watches(INTERACT) && !watches(0));
    }

    #[test]
    fn hint_token_matches_only_standalone_melee_attack_hold_on() {
        assert!(hint_token("INPUTHC_0xc70bfbb8"));
        assert!(hint_token("~INPUT_MELEE_ATTACK_HOLD_ON~"));
        assert!(hint_token("INPUTHC_0xC70BFBB8|PromptStyle=1"));
        assert!(!hint_token("INPUTHC_0xf2bb78bb"));
        assert!(!hint_token("INPUT_MELEE_ATTACK_HOLD_ON,INPUT_ATTACK"));
        assert!(!hint_token("INPUT_MELEE_ATTACK"));
    }

    #[test]
    fn a_short_click_works_and_a_long_one_does_not_punch_after_entry() {
        let mut d = Door::default();
        let mut events = vec![5, 17, 44];
        d.observe(true, Some(true), door);
        assert!(!d.route(99, None, &[5], &mut events)); // held before the prompt
        assert!(d.route(100, Some((5, 17)), &[5], &mut events));
        assert_eq!(events, [44]);
        assert!(!d.observe(true, Some(false), door)); // E replaces the kick
        events.push(5);
        assert!(!d.route(270, None, &[5], &mut events));
        assert_eq!(events, [44]);
        assert!(!d.route(300, None, &[], &mut events));
        events.push(5);
        assert!(!d.route(320, Some((5, 17)), &[5], &mut events));
        assert_eq!(events, [44, 5]);
        // Losing eligibility ends the pulse while keeping swallow until key-up.
        d.observe(true, Some(true), door);
        assert!(d.route(500, Some((5, 17)), &[5], &mut events));
        d.observe(false, None, door);
        events.extend([5, 17]);
        assert!(!d.route(520, None, &[5], &mut events));
        assert_eq!(events, [44]);
    }

    #[test]
    fn follows_remapped_punch_keys_and_respects_other_layers() {
        let (cfg, notes) = Config::parse("[native]\nF17 = MELEE_ATTACK_HOLD_ON\n[foot]\nT = key:F17\n[melee : -]\nMouse4 = key:F17\n[other : -]\nMouse4 = key:Enter\nT = tap:key:F17\n");
        assert!(notes.is_empty(), "{notes:?}");
        let chain = cfg.with_layer(cfg.chain("foot", false), "melee");
        let mouse = crate::config::key_code("Mouse4").unwrap();
        let other = crate::config::key_code("T").unwrap();
        let relay = crate::config::key_code("F17").unwrap();
        assert_eq!(source(&cfg, &chain, mouse), Some((mouse, relay)));
        assert_eq!(source(&cfg, &chain, other), Some((other, relay)));
        let layer = cfg.with_layer(chain, "other");
        assert_eq!(source(&cfg, &layer, mouse), None);
        assert_eq!(source(&cfg, &layer, other), None);
    }
}
