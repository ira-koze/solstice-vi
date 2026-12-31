//! Darner's F1 Picture and Screen effects rows that the base's menu did not
//! have (the rows themselves are `super::extra::STARTS` entries, placed by
//! `super::look::LAYOUT`): the PRESETS row, the rows that act at once
//! (SHARPENER, TEXTURE LOD BIAS), the names of the PC's cards for the GPU row,
//! and the rows whose feature this build does not have, shown dimmed.
//!
//! PRESETS (Darner's `PRESETS`, `host/menu.rs`): a preset sets the rows it
//! names at once. Left and right show a preset, Enter applies it (as in
//! Darner: a preset never changes the picture rows unseen); a row changed
//! by hand afterwards makes it CUSTOM again. Darner's preset rows map onto
//! the base's own: the console, the resolution (Series X 2560x1440 or
//! 3840x2160, Series S 1920x1080), DLSS's mode as the upscaler's mode
//! (DLAA as native), and texture quality as the base's texture detail. Its
//! ray tracing and light rows are the rows other parts of the menu have for
//! the same switches (`DARNER_MENU_RT`, `DARNER_AMBIENT`,
//! `DARNER_AMBIENT_SPECULAR`, `DARNER_AMBIENT_AIR`), each set where there is
//! one with that value; repainted textures is not in this build (below).

use std::sync::Mutex;

use super::State;
use super::extra::{self, STARTS};
use super::menu;

/// The PRESETS row's key, a `STARTS` entry.
pub(super) const PRESET: &str = "picture_preset";

/// The presets in the row's order (after CUSTOM), from the most frames to
/// the best picture, as Darner's `PRESETS`: console, Series X resolution,
/// Series S scene height, DLSS mode, ray tracing, light estimate,
/// reflection estimate, fog cap, repainted textures, texture quality.
#[rustfmt::skip]
const PRESETS: &[(&str, Preset)] = &[
    ("ultra", Preset { series_s: true, x_res: "1080to1440", s_res: "540", dlss: "performance", rt: "off", ambient: "", specular: "", air: "", painted: "", textures: "low" }),
    ("low", Preset { series_s: true, x_res: "1080to1440", s_res: "540", dlss: "performance", rt: "off", ambient: "0.8", specular: "1", air: "1", painted: "", textures: "half" }),
    ("medium", Preset { series_s: true, x_res: "1080to1440", s_res: "720", dlss: "quality", rt: "off", ambient: "0.8", specular: "1", air: "1", painted: "", textures: "half" }),
    ("high", Preset { series_s: false, x_res: "1080to1440", s_res: "720", dlss: "quality", rt: "off", ambient: "0.8", specular: "1", air: "1", painted: "", textures: "medium" }),
    ("veryhigh", Preset { series_s: false, x_res: "1440", s_res: "720", dlss: "dlaa", rt: "software", ambient: "0.8", specular: "1", air: "1", painted: "", textures: "" }),
    ("max", Preset { series_s: false, x_res: "4k", s_res: "720", dlss: "dlaa", rt: "hardware", ambient: "0.8", specular: "1", air: "1", painted: "4", textures: "" }),
];

/// One of Darner's presets, by its own values.
#[derive(Clone, Copy, Debug)]
struct Preset {
    series_s: bool,
    x_res: &'static str,
    s_res: &'static str,
    dlss: &'static str,
    rt: &'static str,
    ambient: &'static str,
    specular: &'static str,
    air: &'static str,
    #[allow(dead_code)]
    painted: &'static str,
    textures: &'static str,
}

/// What a preset sets in this menu.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Set {
    /// The console of the next start (true: Series S).
    Console(bool),
    /// A title or layer option, by its key, to the choice of this text
    /// (`default`: the option's default).
    Opt(&'static str, &'static str),
    /// The start row whose variable this is, to this value.
    Start(&'static str, &'static str),
    /// A start row identified directly by its key (for live-only rows with `first: None`).
    StartKey(&'static str, &'static str),
}

/// Authentic Xbox Series S reference preset (~6.8 GiB VRAM, `fast_simulation_v2 = Off`).
const SERIES_S_SETS: &[Set] = &[
    Set::Console(true),
    Set::Opt("resolution", "1920x1080"),
    Set::Opt("upscaler_mode", "quality"),
    Set::Opt("frame_generation", "off"),
    Set::Opt("frame_rate", "30"),
    Set::Opt("texture_detail", "1 level down"),
    Set::Opt("draw_distance", "80%"),
    Set::Opt("car_detail_distance", "1.0x"),
    Set::Opt("tree_lod_scale", "1.0x"),
    Set::Opt("shadow_cascade_res", "2048"),
    Set::Opt("directional_shadow_quality", "medium"),
    Set::Opt("local_shadow_quality", "medium"),
    Set::Opt("bvh_quality", "low"),
    Set::Opt("global_illumination_quality", "medium"),
    Set::Opt("reflection_quality", "medium"),
    Set::Opt("volumetrics_lighting_quality", "medium"),
    Set::Opt("texture_streaming_quality", "medium"),
    Set::Start("DARNER_MENU_RT", "off"),
    Set::Start("DARNER_ANISO", "8"),
    Set::StartKey("fast_simulation", "0"),
];

/// Authentic Xbox Series X reference preset (~10.0 GiB VRAM, `fast_simulation_v2 = Off`).
const SERIES_X_SETS: &[Set] = &[
    Set::Console(false),
    Set::Opt("resolution", "2560x1440"),
    Set::Opt("upscaler_mode", "quality"),
    Set::Opt("frame_generation", "off"),
    Set::Opt("frame_rate", "60"),
    Set::Opt("texture_detail", "full"),
    Set::Opt("draw_distance", "100%"),
    Set::Opt("car_detail_distance", "1.5x"),
    Set::Opt("tree_lod_scale", "1.0x"),
    Set::Opt("shadow_cascade_res", "2048"),
    Set::Opt("directional_shadow_quality", "high"),
    Set::Opt("local_shadow_quality", "high"),
    Set::Opt("bvh_quality", "high"),
    Set::Opt("global_illumination_quality", "high"),
    Set::Opt("reflection_quality", "high"),
    Set::Opt("rt_directional_shadows", "high"),
    Set::Opt("rt_local_shadows", "high"),
    Set::Opt("volumetrics_lighting_quality", "high"),
    Set::Opt("texture_streaming_quality", "high"),
    Set::Start("DARNER_MENU_RT", "hardware"),
    Set::Start("DARNER_ANISO", "16"),
    Set::StartKey("fast_simulation", "0"),
];

/// Authentic PS5 Pro reference preset (~11.4 GiB VRAM, 0.77x Ultra Quality + Enhanced RT, `fast_simulation_v2 = Off`).
const PS5_PRO_SETS: &[Set] = &[
    Set::Console(false),
    Set::Opt("resolution", "2560x1440"),
    Set::Opt("upscaler_mode", "ultra quality"),
    Set::Opt("frame_generation", "off"),
    Set::Opt("frame_rate", "60"),
    Set::Opt("texture_detail", "full"),
    Set::Opt("draw_distance", "100%"),
    Set::Opt("car_detail_distance", "1.75x"),
    Set::Opt("tree_lod_scale", "1.25x"),
    Set::Opt("shadow_cascade_res", "3072"),
    Set::Opt("directional_shadow_quality", "high"),
    Set::Opt("local_shadow_quality", "high"),
    Set::Opt("bvh_quality", "high"),
    Set::Opt("global_illumination_quality", "ultra"),
    Set::Opt("reflection_quality", "ultra"),
    Set::Opt("rt_directional_shadows", "high"),
    Set::Opt("rt_local_shadows", "high"),
    Set::Opt("rt_reflection_distance", "100m"),
    Set::Opt("rt_reflection_roughness", "+0.10"),
    Set::Opt("volumetrics_lighting_quality", "high"),
    Set::Opt("texture_streaming_quality", "high"),
    Set::Start("DARNER_MENU_RT", "hardware"),
    Set::Start("DARNER_DISTANT_RT_SHADOWS", "1"),
    Set::Start("DARNER_ANISO", "16"),
    Set::StartKey("fast_simulation", "0"),
];

/// Solstice Ultra RT flagship preset for RX 6950 XT 16 GB (display-matched native resolution,
/// 85% Ultra+ Quality, 2x FSR Frame Generation, 162 FPS FreeSync VRR ceiling + Allow Tearing,
/// Max Textures `full`, 16x AF, `fast_simulation_v2 = Off`).
const SOLSTICE_ULTRA_RT_SETS: &[Set] = &[
    Set::Console(false),
    Set::Opt("resolution", "2560x1440"),
    Set::Opt("upscaler", "fsr"),
    Set::Opt("upscaler_mode", "85%"),
    Set::Opt("frame_generation", "2x"),
    Set::Opt("frame_generator", "fsr"),
    Set::Opt("frame_rate", "162"),
    Set::Opt("texture_detail", "full"),
    Set::Opt("draw_distance", "125%"),
    Set::Opt("car_detail_distance", "2.0x"),
    Set::Opt("tree_lod_scale", "1.5x"),
    Set::Opt("shadow_cascade_res", "3072"),
    Set::Opt("directional_shadow_quality", "ultra"),
    Set::Opt("local_shadow_quality", "ultra"),
    Set::Opt("bvh_quality", "high"),
    Set::Opt("global_illumination_quality", "ultra"),
    Set::Opt("reflection_quality", "ultra"),
    Set::Opt("rt_directional_shadows", "high"),
    Set::Opt("rt_local_shadows", "high"),
    Set::Opt("rt_lod_light_shadows", "on"),
    Set::Opt("rt_reflection_distance", "100m"),
    Set::Opt("rt_reflection_roughness", "+0.20"),
    Set::Opt("volumetrics_lighting_quality", "high"),
    Set::Opt("water_lighting_quality", "ultra"),
    Set::Opt("water_simulation_quality", "ultra"),
    Set::Opt("texture_streaming_quality", "ultra"),
    Set::Start("DARNER_MENU_RT", "hardware"),
    Set::Start("DARNER_DISTANT_RT_SHADOWS", "1"),
    Set::Start("DARNER_TEARING", "1"),
    Set::Start("DARNER_ANISO", "16"),
    Set::StartKey("fast_simulation", "0"),
];

/// Curated Xbox Series X `1.0.2.1` high-FPS hardware-RT native presets (no Frame Gen).
///
/// Maps strictly to real verified retail `1.0.2.1` settings & overrides: keeps hardware RT GI,
/// reflections, high shadows, POM, skin, terrain/deformable surfaces, and water while trimming
/// hidden GPU/CPU taxes (`bvh_quality = medium`, `distant_rt_shadows = off`, `car_detail_distance = 1.0x`,
/// `tree_lod_scale = 1.0x`, `volumetrics_lighting_quality = medium`, `texture_streaming_quality = medium`)
/// and enabling live Fast Simulation for 7800X3D CPU headroom.
const HIGH_FPS_RT_EXTRA: &[Set] = &[
    Set::Opt("frame_generation", "off"),
    Set::Opt("frame_rate", "120"),
    Set::Opt("texture_detail", "default"),
    Set::Opt("car_detail_distance", "1.0x"),
    Set::Opt("tree_lod_scale", "1.0x"),
    Set::Opt("bvh_quality", "medium"),
    Set::Opt("global_illumination_quality", "high"),
    Set::Opt("reflection_quality", "high"),
    Set::Opt("directional_shadow_quality", "high"),
    Set::Opt("local_shadow_quality", "high"),
    Set::Opt("rt_directional_shadows", "low"),
    Set::Opt("rt_local_shadows", "low"),
    Set::Opt("rt_lod_light_shadows", "off"),
    Set::Opt("pom_quality", "high"),
    Set::Opt("subsurface_scatter_quality", "high"),
    Set::Opt("deepsurface_quality", "high"),
    Set::Opt("volumetrics_lighting_quality", "medium"),
    Set::Opt("volumetrics_raymarch_resolution_unclamped", "off"),
    Set::Opt("water_lighting_quality", "high"),
    Set::Opt("water_simulation_quality", "high"),
    Set::Opt("texture_streaming_quality", "medium"),
    Set::Start("DARNER_MENU_RT", "hardware"),
    Set::Start("DARNER_DISTANT_RT_SHADOWS", "0"),
    Set::StartKey("fast_simulation", "1"),
];

fn with_monitor_resolution(base: &[Set], resolution: &'static str) -> Vec<Set> {
    base.iter()
        .map(|s| match *s {
            Set::Opt("resolution", _) => Set::Opt("resolution", resolution),
            ref other => other.clone(),
        })
        .collect()
}

fn named_sets_for_monitor(name: &str, monitor: (u32, u32)) -> Option<Vec<Set>> {
    match name {
        "series_s" => {
            let res = crate::settings::best_resolution_for_monitor(monitor, Some((1920, 1080)));
            Some(with_monitor_resolution(SERIES_S_SETS, res))
        }
        "series_x" => {
            let res = crate::settings::best_resolution_for_monitor(monitor, None);
            Some(with_monitor_resolution(SERIES_X_SETS, res))
        }
        "ps5_pro" => {
            let res = crate::settings::best_resolution_for_monitor(monitor, None);
            Some(with_monitor_resolution(PS5_PRO_SETS, res))
        }
        "solstice_ultra_rt" => {
            let res = crate::settings::best_resolution_for_monitor(monitor, None);
            Some(with_monitor_resolution(SOLSTICE_ULTRA_RT_SETS, res))
        }
        "high_fps_rt" => {
            let mut out = vec![Set::Console(false), Set::Opt("upscaler_mode", "quality")];
            out.extend(HIGH_FPS_RT_EXTRA.iter().cloned());
            Some(out)
        }
        "high_fps_rt_balanced" => {
            let mut out = vec![Set::Console(false), Set::Opt("upscaler_mode", "balanced")];
            out.extend(HIGH_FPS_RT_EXTRA.iter().cloned());
            Some(out)
        }
        _ => PRESETS
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, p)| p.sets_for_monitor(monitor)),
    }
}

fn named_sets(name: &str) -> Option<Vec<Set>> {
    named_sets_for_monitor(name, crate::settings::primary_monitor_resolution())
}

/// Human-readable display label for presets whose i18n key is not yet in legacy dictionaries.
pub(super) fn preset_display_name(value: &str) -> Option<&'static str> {
    match value {
        "series_s" => Some("Xbox Series S"),
        "series_x" => Some("Xbox Series X"),
        "ps5_pro" => Some("PS5 Pro"),
        "solstice_ultra_rt" => Some("Solstice Ultra RT"),
        "high_fps_rt" => Some("RT Native"),
        "high_fps_rt_balanced" => Some("RT Fast"),
        _ => None,
    }
}

/// Stages preset `at` into a transactional [`crate::settings::PendingDraft`] without mutating
/// live settings or `settings.ini`, so F1 immediately previews predicted VRAM (`± MiB`) before Apply.
pub(super) fn stage_preset_into(s: &State, i: usize, at: usize, draft: &mut crate::settings::PendingDraft) -> bool {
    let Some(&(name, _)) = STARTS[i].values.get(at) else {
        return false;
    };
    draft.clear();
    let Some(sets) = named_sets(name) else {
        return false;
    };
    draft.set_preset(Some((at, name)));
    for set in sets {
        match set {
            Set::Console(series_s) => {
                if !menu::console_fixed() {
                    draft.stage_console(series_s, menu::series_s(s));
                }
            }
            Set::Opt(key, text) => {
                if let Some(o) = s.opts.iter().position(|o| o.def.key == key)
                    && s.opts[o].env.is_none()
                    && s.opts[o].ready
                    && let Some(pick) = super::parse(s.opts[o].def, text)
                {
                    draft.stage_opt(s.opts[o].def.key, pick, s.opts[o].wanted);
                }
            }
            Set::Start(var, val) => {
                if let Some((si, val_idx)) = start_of(var, val)
                    && !extra::fixed(si)
                    && super::base::ready::start(STARTS[si].key)
                {
                    draft.stage_start(si, val_idx, extra::current(s, si));
                }
            }
            Set::StartKey(key, val) => {
                if let Some((si, val_idx)) = start_by_key(key, val)
                    && !extra::fixed(si)
                    && (key == "fast_simulation" || super::base::ready::start(key))
                {
                    draft.stage_start(si, val_idx, extra::current(s, si));
                }
            }
        }
    }
    true
}

impl Preset {
    fn sets_for_monitor(&self, monitor: (u32, u32)) -> Vec<Set> {
        let cap = if self.series_s {
            Some((1920, 1080))
        } else if self.x_res == "4k" {
            Some((3840, 2160))
        } else {
            Some((2560, 1440))
        };
        let resolution = crate::settings::best_resolution_for_monitor(monitor, cap);
        // Series S: the scene's height is DLSS's mode (Darner's `S_MODES`).
        let dlss = if self.series_s {
            match self.s_res {
                "540" => "performance",
                "626" => "balanced",
                "360" => "ultraperformance",
                _ => "quality",
            }
        } else {
            self.dlss
        };
        let mode = match dlss {
            "dlaa" => "native",
            "ultraperformance" => "ultra performance",
            other => other,
        };
        // Darner's texture quality as the base's texture detail: half and
        // medium a level down, low two, full and high as they come.
        let detail = match self.textures {
            "low" => "2 levels down",
            "half" | "medium" => "1 level down",
            _ => "default",
        };
        vec![
            Set::Console(self.series_s),
            Set::Opt("resolution", resolution),
            Set::Opt("upscaler_mode", mode),
            Set::Opt("texture_detail", detail),
            Set::Start("DARNER_MENU_RT", self.rt),
            Set::Start("DARNER_AMBIENT", self.ambient),
            Set::Start("DARNER_AMBIENT_SPECULAR", self.specular),
            Set::Start("DARNER_AMBIENT_AIR", self.air),
        ]
    }
}

/// The start row of variable `var` and the index of `value` among its
/// values, if the menu has that row with that value.
fn start_of(var: &str, value: &str) -> Option<(usize, usize)> {
    let i = STARTS.iter().position(|o| o.first == Some(var))?;
    Some((i, STARTS[i].values.iter().position(|(v, _)| *v == value)?))
}

/// The start row of key `key` and the index of `value` among its values.
fn start_by_key(key: &str, value: &str) -> Option<(usize, usize)> {
    let i = STARTS.iter().position(|o| o.key == key)?;
    Some((i, STARTS[i].values.iter().position(|(v, _)| *v == value)?))
}

/// Whether `set` holds now; `None` where it cannot be set here (a value
/// the environment or the command line fixes, or no such row).
fn holds(s: &State, set: &Set) -> Option<bool> {
    match *set {
        Set::Console(series_s) => (!menu::console_fixed()).then(|| menu::series_s(s) == series_s),
        Set::Opt(key, text) => {
            let o = s.opts.iter().position(|o| o.def.key == key)?;
            let opt = &s.opts[o];
            if opt.env.is_some() {
                return None;
            }
            if !opt.ready {
                return None;
            }
            Some(opt.wanted == super::parse(opt.def, text)?)
        }
        Set::Start(var, value) => {
            let (i, at) = start_of(var, value)?;
            (!extra::fixed(i) && super::base::ready::start(STARTS[i].key)).then(|| extra::current(s, i) == at)
        }
        Set::StartKey(key, value) => {
            let (i, at) = start_by_key(key, value)?;
            let ready = key == "fast_simulation" || super::base::ready::start(key);
            (!extra::fixed(i) && ready).then(|| extra::current(s, i) == at)
        }
    }
}

fn apply(s: &mut State, set: &Set) {
    if holds(s, set) != Some(false) {
        return;
    }
    match *set {
        Set::Console(_) => menu::switch_console(s),
        Set::Opt(key, text) => {
            if let Some(o) = s.opts.iter().position(|o| o.def.key == key)
                && let Some(pick) = super::parse(s.opts[o].def, text)
            {
                menu::change(s, o, pick);
            }
        }
        Set::Start(var, value) => {
            if let Some((i, at)) = start_of(var, value) {
                extra::set(s, i, at);
            }
        }
        Set::StartKey(key, value) => {
            if let Some((i, at)) = start_by_key(key, value) {
                extra::set(s, i, at);
            }
        }
    }
}

/// The preset shown but not applied yet (left and right on the row), by
/// its index in the row's values.
static PENDING: Mutex<Option<usize>> = Mutex::new(None);

pub(super) fn pending() -> Option<usize> {
    *PENDING.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) fn set_pending(to: Option<usize>) {
    *PENDING.lock().unwrap_or_else(|e| e.into_inner()) = to;
}

/// The row's value (an index into its values) for start row `i`: for
/// PRESETS the preset shown, else the one applied while all of its rows
/// still hold (else CUSTOM); for any other row its kept value.
pub(super) fn current(s: &State, i: usize) -> usize {
    if STARTS[i].key != PRESET {
        return extra::current(s, i);
    }
    if let Some(p) = pending() {
        return p;
    }
    let kept = extra::current(s, i);
    let Some(sets) = STARTS[i].values.get(kept).and_then(|(v, _)| named_sets(v)) else {
        return 0;
    };
    if sets.iter().all(|set| holds(s, set) != Some(false)) { kept } else { 0 }
}

/// Whether start row `i` is PRESETS.
pub(super) fn is_preset(i: usize) -> bool {
    STARTS[i].key == PRESET
}

/// Enter on PRESETS: the preset shown is applied (CUSTOM: nothing changes).
pub(super) fn apply_preset(s: &mut State, i: usize, at: usize) {
    set_pending(None);
    let Some(&(name, _)) = STARTS[i].values.get(at) else { return };
    extra::set(s, i, at);
    let Some(sets) = named_sets(name) else {
        return;
    };
    for set in sets {
        apply(s, &set);
    }
    tracing::info!("settings       menu: preset {name} applied");
    s.menu.note = Some(crate::panels::f1::base::core::i18n::text("look.start.picture_preset.done").to_owned());
}

/// Start row `key` was set to `value`: the rows that act at once in Darner
/// do so here too.
pub(super) fn after_set(key: &str, value: &str) {
    match key {
        "sharpener" => crate::panels::f1::base::gpu::sharpen::set_sharpener(value),
        "mip_bias" => crate::panels::f1::base::gpu::mip_bias::set(value),
        _ => {}
    }
}

/// Whether start row `key` acts at once (no "at the next start" note).
pub(super) fn live(key: &str) -> bool {
    matches!(key, "sharpener" | "mip_bias" | "picture_preset")
}

/// The name a start row's value is shown by: for the GPU row's cards, the
/// card's name (`crate::panels::f1::base::gpu::adapter::cards`), else the value's own.
pub(super) fn value_name(key: &str, value: &str, name: &'static str) -> String {
    if key == PRESET
        && let Some(label) = preset_display_name(value)
    {
        return label.to_owned();
    }
    if key == "adapter"
        && let Some(n) = value.strip_prefix('#').and_then(|n| n.parse::<usize>().ok())
    {
        return match crate::panels::f1::base::gpu::adapter::cards().get(n.wrapping_sub(1)) {
            Some(card) => card.clone(),
            None => crate::panels::f1::base::core::i18n::format("look.start.adapter.none", &[&n]),
        };
    }
    extra::name(name).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every option and choice in our Xbox 1.0.2.1 High-FPS RT Native / Balanced presets must
    /// resolve to a real `SETTINGS` or `STARTS` entry (zero fictional or PS5-only knobs).
    #[test]
    fn high_fps_rt_presets_map_strictly_to_real_xbox_1021_settings() {
        let preset_row = &STARTS[extra::start(PRESET).expect("picture_preset")];
        for name in ["high_fps_rt", "high_fps_rt_balanced"] {
            assert!(preset_row.values.iter().any(|(v, _)| *v == name), "missing {name} in PICTURE_PRESETS");
            let sets = named_sets(name).expect(name);
            assert!(sets.contains(&Set::Opt("frame_generation", "off")), "{name} must run native (no FG)");
            assert!(sets.contains(&Set::Opt("bvh_quality", "medium")), "{name} must trim BVH to medium");
            assert!(sets.contains(&Set::Opt("car_detail_distance", "1.0x")), "{name} must restore 1.0x car LOD");
            assert!(sets.contains(&Set::Opt("tree_lod_scale", "1.0x")), "{name} must restore 1.0x tree LOD");
            assert!(sets.contains(&Set::Start("DARNER_MENU_RT", "hardware")), "{name} must keep hardware RT");
            assert!(sets.contains(&Set::Start("DARNER_DISTANT_RT_SHADOWS", "0")), "{name} must trim distant RT shadows");
            assert!(sets.contains(&Set::StartKey("fast_simulation", "1")), "{name} must enable live fast_simulation");
            for set in &sets {
                match *set {
                    Set::Console(_) => {}
                    Set::Opt(key, val) => {
                        let def = super::super::base::settings::SETTINGS
                            .iter()
                            .find(|s| s.key == key)
                            .unwrap_or_else(|| panic!("{name}: unknown setting {key}"));
                        assert!(super::super::parse(def, val).is_some(), "{name}: invalid value `{val}` for `{key}`");
                    }
                    Set::Start(var, val) => {
                        assert!(start_of(var, val).is_some(), "{name}: unknown start var {var}={val}");
                    }
                    Set::StartKey(key, val) => {
                        assert!(start_by_key(key, val).is_some(), "{name}: unknown start key {key}={val}");
                    }
                }
            }
        }
    }

    #[test]
    fn authentic_reference_presets_resolve_cleanly_keep_fast_sim_off_and_match_vram_targets() {
        let preset_row = &STARTS[extra::start(PRESET).expect("picture_preset")];
        let targets: [(&str, f32, f32); 4] = [
            ("series_s", 6.5, 7.2),          // ~6.8 GiB
            ("series_x", 9.7, 10.3),         // ~10.0 GiB
            ("ps5_pro", 11.1, 11.7),         // ~11.4 GiB
            ("solstice_ultra_rt", 11.9, 12.6), // ~12.2 GiB
        ];
        for (idx, &(name, min_gib, max_gib)) in targets.iter().enumerate() {
            assert_eq!(preset_row.values[idx + 1].0, name, "preset slot {} mismatch", idx + 1);
            assert!(preset_display_name(name).is_some(), "{name} missing human-readable display name");
            // Reference VRAM target profiles are calibrated at 1440p monitor baseline (Series S stays 1080p).
            let sets = named_sets_for_monitor(name, (2560, 1440)).expect(name);
            assert!(
                sets.contains(&Set::StartKey("fast_simulation", "0")),
                "{name} must keep fast_simulation_v2 OFF"
            );
            let mut opt_pairs: Vec<(&str, Option<&str>)> = Vec::new();
            let mut series_s = false;
            let mut rt_hardware = true;
            for set in &sets {
                match *set {
                    Set::Console(is_s) => series_s = is_s,
                    Set::Opt(key, val) => {
                        let def = super::super::base::settings::SETTINGS
                            .iter()
                            .find(|s| s.key == key)
                            .unwrap_or_else(|| panic!("{name}: unknown setting {key}"));
                        assert!(super::super::parse(def, val).is_some(), "{name}: invalid value `{val}` for `{key}`");
                        opt_pairs.push((key, Some(val)));
                    }
                    Set::Start(var, val) => {
                        assert!(start_of(var, val).is_some(), "{name}: unknown start var {var}={val}");
                        if var == "DARNER_MENU_RT" {
                            rt_hardware = val != "off";
                        }
                    }
                    Set::StartKey(key, val) => {
                        assert!(start_by_key(key, val).is_some(), "{name}: unknown start key {key}={val}");
                    }
                }
            }
            let est_gib = crate::settings::vram_budget::estimate_profile_gib(&opt_pairs, series_s, rt_hardware);
            assert!(
                (min_gib..=max_gib).contains(&est_gib),
                "{name}: estimated VRAM {est_gib:.2} GiB outside target {min_gib:.1}..={max_gib:.1} GiB"
            );
        }
        // Specific flagship contracts (including 162 FPS VRR cap).
        let ps5 = named_sets_for_monitor("ps5_pro", (2560, 1440)).unwrap();
        assert!(ps5.contains(&Set::Opt("upscaler_mode", "ultra quality")));
        let ultra = named_sets_for_monitor("solstice_ultra_rt", (2560, 1440)).unwrap();
        assert!(ultra.contains(&Set::Opt("upscaler_mode", "85%")));
        assert!(ultra.contains(&Set::Opt("frame_generation", "2x")));
        assert!(ultra.contains(&Set::Opt("frame_rate", "162")));
        assert!(ultra.contains(&Set::Opt("texture_detail", "full")));
        assert!(ultra.contains(&Set::Start("DARNER_ANISO", "16")));
        assert!(ultra.contains(&Set::Start("DARNER_TEARING", "1")));

        // Monitor-native resolution safety across ALL presets in `PICTURE_PRESETS`:
        // NEVER set 2560x1440 or 3840x2160 on a 1920x1080 monitor, and verify 100% of Set::Opt entries.
        for &(name, _) in preset_row.values.iter().skip(1) {
            for (mw, mh, expected_non_s) in [
                (1920u32, 1080u32, "1920x1080"),
                (2560u32, 1440u32, "2560x1440"),
                (3840u32, 2160u32, "3840x2160"),
            ] {
                let sets = named_sets_for_monitor(name, (mw, mh)).expect(name);
                for set in &sets {
                    if let Set::Opt(key, val) = *set {
                        let def = super::super::base::settings::SETTINGS
                            .iter()
                            .find(|s| s.key == key)
                            .unwrap_or_else(|| panic!("{name}: unknown setting {key}"));
                        assert!(super::super::parse(def, val).is_some(), "{name}: invalid `{val}` for `{key}`");
                        if key == "resolution" {
                            let (rw, rh) = crate::settings::vram_budget::parse_resolution(val).expect("WxH");
                            assert!(rw <= mw && rh <= mh, "{name} on {mw}x{mh} chose oversized {val}");
                            if matches!(name, "series_x" | "ps5_pro" | "solstice_ultra_rt") {
                                assert_eq!(val, expected_non_s, "{name} on {mw}x{mh}");
                            }
                            if name == "series_s" {
                                assert_eq!(val, "1920x1080", "series_s on {mw}x{mh}");
                            }
                        }
                    }
                }
            }
            // Series S on a sub-1080p display clamps down to monitor native too.
            let s_720 = named_sets_for_monitor("series_s", (1280, 720)).unwrap();
            assert!(s_720.contains(&Set::Opt("resolution", "1280x720")));
        }
    }
}
