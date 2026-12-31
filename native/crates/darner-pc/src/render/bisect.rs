//! Live F1 / F4 Visual Bisect switches for runtime graphics & scheduling features.
//!
//! Each toggle initializes lazily from its corresponding environment variable on first read and can then be flipped
//! live without restarting the game, making frame-by-frame `F11` burst-capture bisection instant.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// A single live-toggleable runtime diagnostic switch exposed to the F1 Diagnostics & F4 Native Trainer UIs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BisectEntry {
    pub id: &'static str,
    pub label: &'static str,
    pub enabled: bool,
}

struct Flag {
    id: &'static str,
    label: &'static str,
    env: &'static str,
    /// When `true`, `env=1` disables the feature (inverted opt-out like `DARNER_PC_RENDER_HAND_ALL=1`).
    inverted_env: bool,
    default_on: fn() -> bool,
    state: OnceLock<AtomicBool>,
}

impl Flag {
    const fn new(id: &'static str, label: &'static str, env: &'static str, inverted_env: bool, default_on: fn() -> bool) -> Self {
        Self { id, label, env, inverted_env, default_on, state: OnceLock::new() }
    }

    #[inline]
    fn cell(&self) -> &AtomicBool {
        self.state.get_or_init(|| AtomicBool::new(parse_flag(std::env::var(self.env).ok().as_deref(), (self.default_on)(), self.inverted_env)))
    }

    #[inline]
    fn get(&self) -> bool {
        self.cell().load(Relaxed)
    }

    fn set(&self, on: bool) -> bool {
        let cell = self.cell();
        let prev = cell.swap(on, Relaxed);
        if prev != on {
            tracing::info!(id = self.id, enabled = on, "PC renderer: visual bisect switch updated");
        }
        on
    }

    fn toggle(&self) -> bool {
        let next = !self.get();
        self.set(next)
    }
}

fn always_on() -> bool {
    true
}

fn always_off() -> bool {
    false
}

fn is_amd_gpu() -> bool {
    if super::card::radeon().is_some() {
        return true;
    }
    if super::card::get().is_some() {
        return false;
    }
    super::card::names().first().is_some_and(|n| {
        let lower = n.to_ascii_lowercase();
        lower.contains("radeon") || lower.contains("amd")
    })
}

fn is_nvidia_gpu() -> bool {
    if super::card::radeon().is_some() {
        return false;
    }
    super::card::names().first().is_some_and(|n| {
        let lower = n.to_ascii_lowercase();
        lower.contains("nvidia") || lower.contains("geforce") || lower.contains("rtx") || lower.contains("quadro")
    })
}

fn default_amd_gather_barriers() -> bool {
    // Auto-ON on non-NVIDIA (AMD/Intel) GPUs matching LMB `bvh.rs` (`vendor != 0x10DE`).
    !is_nvidia_gpu()
}

fn default_async_compute() -> bool {
    // Default ON on AMD GPUs (4 hardware RDNA 2/3/4 ACEs); overrideable via `DARNER_ASYNC_COMPUTE=0|1`.
    is_amd_gpu()
}

pub(crate) fn parse_flag(val: Option<&str>, default: bool, inverted: bool) -> bool {
    let Some(raw) = val.map(str::trim).filter(|v| !v.is_empty()) else {
        return default;
    };
    let explicit = if raw == "0" || raw.eq_ignore_ascii_case("false") || raw.eq_ignore_ascii_case("no") || raw.eq_ignore_ascii_case("off") {
        Some(false)
    } else if raw == "1" || raw.eq_ignore_ascii_case("true") || raw.eq_ignore_ascii_case("yes") || raw.eq_ignore_ascii_case("on") {
        Some(true)
    } else {
        None
    };
    match explicit {
        Some(v) => if inverted { !v } else { v },
        None => default,
    }
}

static DIRECT_HOME: Flag = Flag::new("direct_home", "Direct-Queue Home Layout", "DARNER_DIRECT_HOME", false, always_off);
static EXACT_WAITS: Flag = Flag::new("exact_waits", "Exact Wait Barriers", "DARNER_EXACT_WAITS", false, always_on);
static STATE_ELIDE: Flag = Flag::new("state_elide", "Fixed-State / VB / IB Elision", "DARNER_STATE_ELIDE", false, always_on);
static VIEW_CACHE: Flag = Flag::new("view_cache", "Transient SRV/CBV Cache", "DARNER_PC_VIEW_CACHE", false, always_on);
static DEPTH_TWIN_ELIDE: Flag = Flag::new("depth_twin_elide", "Depth-Twin Plane Elision", "DARNER_PC_RENDER_HAND_ALL", true, always_on);
static TIER3_TABLE_RING: Flag = Flag::new("tier3_table_ring", "Tier-3 Split Descriptor Ring", "DARNER_TIER3_VIEW_RING", false, always_on);
static AMD_GATHER_BARRIERS: Flag = Flag::new("amd_gather_barriers", "AMD Far-Gather Barriers", "DARNER_GATHER_BARRIERS", false, default_amd_gather_barriers);
static LOCAL_SHADOW_GUARD: Flag = Flag::new("local_shadow_guard", "Local Shadow Clear Guard", "DARNER_LOCAL_SHADOW_GUARD", false, always_on);
static WATER_FILTER: Flag = Flag::new("water_filter", "Water Reflections Filter", "DARNER_WATER_FILTER", false, always_on);
static FOG_FILTER: Flag = Flag::new("fog_filter", "Fog & Smoke Filter", "DARNER_FOG_FILTER", false, always_on);
static ASYNC_COMPUTE: Flag = Flag::new("async_compute", "Async Compute Queues (ACE)", "DARNER_ASYNC_COMPUTE", false, default_async_compute);
static MESH_MULTIDRAW: Flag = Flag::new("mesh_multidraw", "Native Mesh Multidraw", "DARNER_MESH_MULTIDRAW", false, always_on);
static FG_CAR_FIX: Flag = Flag::new("fg_car_fix", "FSR FG Car-Ghosting Fix", "DARNER_FG_CAR_FIX", false, always_on);
static ANISO_ALL: Flag = Flag::new("aniso_all", "Anisotropic All Slanted", "DARNER_ANISO_ALL", false, always_on);
static CHAR_GRAPH: Flag = Flag::new("char_graph", "Fused Character Graph (184->2)", "DARNER_CHARGRAPH_FUSE", false, always_on);

static ALL: [&Flag; 15] = [
    &DIRECT_HOME,
    &EXACT_WAITS,
    &STATE_ELIDE,
    &VIEW_CACHE,
    &DEPTH_TWIN_ELIDE,
    &TIER3_TABLE_RING,
    &AMD_GATHER_BARRIERS,
    &LOCAL_SHADOW_GUARD,
    &WATER_FILTER,
    &FOG_FILTER,
    &ASYNC_COMPUTE,
    &MESH_MULTIDRAW,
    &FG_CAR_FIX,
    &ANISO_ALL,
    &CHAR_GRAPH,
];

fn find(id: &str) -> Option<&'static Flag> {
    ALL.iter().copied().find(|f| f.id == id)
}

/// Snapshot of every live visual-bisect switch and its current state (includes mutually exclusive RTAO modes).
pub fn entries() -> Vec<BisectEntry> {
    let mut out: Vec<BisectEntry> = ALL.iter().map(|f| BisectEntry { id: f.id, label: f.label, enabled: f.get() }).collect();
    let rtao_mode = super::rtao::mode();
    out.push(BisectEntry { id: "rtao_half", label: "Standalone RTAO (Half-Res 2x2)", enabled: rtao_mode == super::rtao::Mode::Half });
    out.push(BisectEntry { id: "rtao_full", label: "Standalone RTAO (Full-Res)", enabled: rtao_mode == super::rtao::Mode::Full });
    out
}

/// Toggles switch `id` live, returning its new value (`None` if unknown).
pub fn toggle(id: &str) -> Option<bool> {
    match id {
        "rtao_half" => {
            let next = super::rtao::mode() != super::rtao::Mode::Half;
            super::rtao::set_mode(if next { super::rtao::Mode::Half } else { super::rtao::Mode::Off });
            Some(next)
        }
        "rtao_full" => {
            let next = super::rtao::mode() != super::rtao::Mode::Full;
            super::rtao::set_mode(if next { super::rtao::Mode::Full } else { super::rtao::Mode::Off });
            Some(next)
        }
        _ => Some(find(id)?.toggle()),
    }
}

/// Sets switch `id` live, returning its applied value (`None` if unknown).
pub fn set(id: &str, on: bool) -> Option<bool> {
    match id {
        "rtao_half" => {
            if on {
                super::rtao::set_mode(super::rtao::Mode::Half);
            } else if super::rtao::mode() == super::rtao::Mode::Half {
                super::rtao::set_mode(super::rtao::Mode::Off);
            }
            Some(super::rtao::mode() == super::rtao::Mode::Half)
        }
        "rtao_full" => {
            if on {
                super::rtao::set_mode(super::rtao::Mode::Full);
            } else if super::rtao::mode() == super::rtao::Mode::Full {
                super::rtao::set_mode(super::rtao::Mode::Off);
            }
            Some(super::rtao::mode() == super::rtao::Mode::Full)
        }
        _ => Some(find(id)?.set(on)),
    }
}

#[inline]
pub fn direct_home() -> bool {
    DIRECT_HOME.get()
}

#[inline]
pub fn exact_waits() -> bool {
    EXACT_WAITS.get()
}

#[inline]
pub fn state_elide() -> bool {
    STATE_ELIDE.get()
}

#[inline]
pub fn view_cache() -> bool {
    VIEW_CACHE.get()
}

#[inline]
pub fn depth_twin_elide() -> bool {
    DEPTH_TWIN_ELIDE.get()
}

#[inline]
pub fn tier3_table_ring() -> bool {
    TIER3_TABLE_RING.get()
}

#[inline]
pub fn amd_gather_barriers() -> bool {
    AMD_GATHER_BARRIERS.get()
}

#[inline]
pub fn local_shadow_guard() -> bool {
    LOCAL_SHADOW_GUARD.get()
}

#[inline]
pub fn water_filter() -> bool {
    WATER_FILTER.get()
}

#[inline]
pub fn fog_filter() -> bool {
    FOG_FILTER.get()
}

#[inline]
pub fn async_compute() -> bool {
    ASYNC_COMPUTE.get()
}

#[inline]
pub fn mesh_multidraw() -> bool {
    MESH_MULTIDRAW.get()
}

#[inline]
pub fn fg_car_fix() -> bool {
    FG_CAR_FIX.get()
}

#[inline]
pub fn aniso_all() -> bool {
    ANISO_ALL.get()
}

#[inline]
pub fn char_graph() -> bool {
    CHAR_GRAPH.get()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wave13_bisect_contract_exposes_all_17_switches_and_toggles_live() {
        let list = entries();
        let ids: Vec<&str> = list.iter().map(|e| e.id).collect();
        assert_eq!(
            ids,
            [
                "direct_home",
                "exact_waits",
                "state_elide",
                "view_cache",
                "depth_twin_elide",
                "tier3_table_ring",
                "amd_gather_barriers",
                "local_shadow_guard",
                "water_filter",
                "fog_filter",
                "async_compute",
                "mesh_multidraw",
                "fg_car_fix",
                "aniso_all",
                "char_graph",
                "rtao_half",
                "rtao_full",
            ]
        );
        let was = fog_filter();
        assert_eq!(toggle("fog_filter"), Some(!was));
        assert_eq!(fog_filter(), !was);
        assert_eq!(set("fog_filter", was), Some(was));
        // Verify mutually exclusive RTAO switches stay synchronized with `rtao::mode()`.
        let prev_rtao = super::super::rtao::mode();
        assert_eq!(set("rtao_half", true), Some(true));
        assert_eq!(super::super::rtao::mode(), super::super::rtao::Mode::Half);
        assert_eq!(set("rtao_full", true), Some(true));
        assert_eq!(super::super::rtao::mode(), super::super::rtao::Mode::Full);
        assert_eq!(entries().iter().find(|e| e.id == "rtao_half").unwrap().enabled, false);
        assert_eq!(entries().iter().find(|e| e.id == "rtao_full").unwrap().enabled, true);
        assert_eq!(toggle("rtao_full"), Some(false));
        assert_eq!(super::super::rtao::mode(), super::super::rtao::Mode::Off);
        super::super::rtao::set_mode(prev_rtao);
        assert_eq!(set("fog_filter", was), Some(was));
        assert_eq!(fog_filter(), was);
        assert_eq!(toggle("unknown_switch"), None);
        assert_eq!(set("unknown_switch", true), None);
    }

    #[test]
    fn wave13_bisect_parse_flag_handles_normal_and_inverted_env_values() {
        assert!(parse_flag(None, true, false));
        assert!(!parse_flag(None, false, false));
        assert!(!parse_flag(Some("0"), true, false));
        assert!(!parse_flag(Some("off"), true, false));
        assert!(parse_flag(Some("1"), false, false));
        assert!(parse_flag(Some("ON"), false, false));
        // Inverted (`DARNER_PC_RENDER_HAND_ALL=1` disables `depth_twin_elide`).
        assert!(parse_flag(None, true, true));
        assert!(!parse_flag(Some("1"), true, true));
        assert!(parse_flag(Some("0"), true, true));
        // Native Mesh Multidraw defaults ON (`always_on`), and respects `DARNER_MESH_MULTIDRAW=0` for Safe Bisect.
        assert!(parse_flag(None, (MESH_MULTIDRAW.default_on)(), MESH_MULTIDRAW.inverted_env));
        assert!(!parse_flag(Some("0"), (MESH_MULTIDRAW.default_on)(), MESH_MULTIDRAW.inverted_env));
        // Direct-Queue Home Layout defaults OFF (`COMMON`), and opts in via `DARNER_DIRECT_HOME=1`.
        assert!(!parse_flag(None, (DIRECT_HOME.default_on)(), DIRECT_HOME.inverted_env));
        assert!(parse_flag(Some("1"), (DIRECT_HOME.default_on)(), DIRECT_HOME.inverted_env));
    }
}
