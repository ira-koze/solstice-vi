//! Rows of the menu's own file that a part of this program reads when it begins, from the variable that is its switch: the menu's file says it unless
//! somebody has said it outside. They count from the next start on.
use std::path::Path;

/// The rows, the variables, and what the variable gets for a value of the row where that is another text.
const ROWS: &[(&str, &str, &[(&str, &str)])] = &[
    ("hdr_paper_white", "DARNER_HDR_PAPER_WHITE", &[]),
    ("hdr_max_nits", "DARNER_HDR_MAX_NITS", &[]),
    ("perf_overlay", "DARNER_PERF_OVERLAY", &[]),
    ("cutscene_bars", "DARNER_CUTSCENE_BARS", &[]),
    ("aniso", "DARNER_ANISO", &[]),
    ("tearing", "DARNER_NO_TEARING", &[("0", "1"), ("1", "0")]),
    ("achievements", "DARNER_ACHIEVEMENTS", &[]),
    ("pause_entries", "DARNER_PAUSE_ENTRIES", &[]),
    ("dlc_owned", "DARNER_DLC_OWNED", &[]),
    ("record_guard", "DARNER_RECORD_GUARD", &[]),
    ("recording_threads", "DARNER_SUBRENDER_WORKERS", &[("title", "5")]),
    ("stream_budget", "DARNER_STREAM_BUDGET_MB", &[]),
    ("prompts", "DARNER_PROMPTS", &[]),
    ("pc_controls", "DARNER_PC_CONTROLS", &[]),
    ("dualsense", "DARNER_DUALSENSE", &[]),
    ("ds_triggers", "DARNER_DS_TRIGGERS", &[]),
    ("ds_trigger_strength", "DARNER_DS_TRIGGER_STRENGTH", &[]),
    ("ds_trigger_strength_left", "DARNER_DS_TRIGGER_STRENGTH_LEFT", &[]),
    ("ds_trigger_strength_right", "DARNER_DS_TRIGGER_STRENGTH_RIGHT", &[]),
    ("ds_lightbar", "DARNER_DS_LIGHTBAR", &[]),
    ("ds_haptics", "DARNER_DS_HAPTICS", &[]),
    ("haptics_gain", "DARNER_HAPTICS_GAIN_DB", &[]),
    ("ds_speaker", "DARNER_DS_SPEAKER", &[]),
    ("ds_speaker_volume", "DARNER_DS_SPEAKER_VOLUME", &[]),
    ("map_key_speed", "DARNER_KEY_STICK_MENU", &[]),
    ("mfg_unlocker", "DARNER_MFG_UNLOCKER", &[]),
    ("force_mfg_rtx40", "DARNER_FORCE_MFG_RTX40", &[]),
    ("fg_backend", "DARNER_FG_BACKEND", &[("auto", ""), ("ngx", ""), ("darner", "ngx")]),
];

/// What the row "Controls" asks of the parts that read pads and keys.
const CONTROLS: &[(&str, &[(&str, &str)])] =
    &[("mnk", &[("DARNER_MNK", "1"), ("DARNER_NO_PADS", "1")]), ("pad", &[("DARNER_MNK", "0")]), ("dualsense", &[("DARNER_MNK", "0"), ("DARNER_DUALSENSE", "1"), ("DARNER_PROMPTS", "playstation")])];

pub(crate) fn has(row: &str) -> bool {
    row == "controls" || ROWS.iter().any(|r| r.0 == row)
}

/// What the row's variable gets.
fn said(row: usize, value: &str) -> String {
    let (.., texts) = ROWS[row];
    texts.iter().find(|(of, _)| *of == value).map_or(value, |(_, text)| text).to_owned()
}

/// Whether an environment variable was set outside the menu and therefore takes precedence.
fn env_outside(variable: &str) -> bool {
    std::env::var_os(variable).is_some_and(|v| !v.is_empty()) && !super::super::by_menu(variable)
}

/// Sets a variable that nobody has set outside.
fn give(variable: &'static str, value: &str, why: &str) {
    if env_outside(variable) {
        return;
    }
    tracing::info!("menu: {why}: {variable}={value}");
    // SAFETY: Windows has a lock of its own for these.
    unsafe { std::env::set_var(variable, value) };
    super::super::set_by_menu(variable);
}

/// Before those parts begin: the rows as the menu's file has them.
pub(crate) fn rows(settings: &Path) {
    let kept = super::super::menu_values(settings);
    for (i, &(row, variable, _)) in ROWS.iter().enumerate() {
        if let Some(value) = kept.get(row) {
            give(variable, &said(i, value), &format!("{row} is kept"));
        }
    }
    let controls = kept.get("controls").and_then(|value| CONTROLS.iter().find(|(of, _)| of == value));
    for (variable, value) in controls.map_or(&[][..], |(_, all)| all) {
        give(variable, value, "controls is kept");
    }
    // (Without pads they stay on, or nothing would be left to play with.)
    if controls.is_none_or(|(of, _)| *of != "mnk") && darner_input::kept_in_controls_ini("enabled").is_some_and(|on| matches!(on.trim(), "0" | "off" | "false")) {
        give("DARNER_MNK", "0", "mouse and keyboard are off");
    }
    super::at_once::begins(&kept);
    super::engine::choose(kept.get("engine").map_or("native", String::as_str));
    crate::settings::say_the_view(kept.get("view_notice").is_none_or(|v| v != "0"));
    crate::render::generate::rest_in_cutscenes(kept.get("cutscene_gate").is_some_and(|v| v == "1"));
    restore_fov(&kept);
}

/// Restores saved 4-way FOV & native 1P settings from `menu_style.ini` unless overridden by an external env var.
fn restore_fov(kept: &std::collections::BTreeMap<String, String>) {
    use crate::engine::{first_person, view_angle};
    if !env_outside("DARNER_NATIVE_1P") {
        let native = kept
            .get("native_first_person")
            .and_then(|v| first_person::parse_native(v))
            .unwrap_or(true);
        first_person::set_native(native);
    }
    if !env_outside("DARNER_FIRST_PERSON_VEHICLE_FOV") {
        view_angle::set_first_person_vehicle(kept.get("first_person_vehicle_fov").and_then(|v| view_angle::parse_first_person_fov(v)));
    }
    if !env_outside("DARNER_THIRD_PERSON_FOV") {
        view_angle::set_third_person(kept.get("third_person_fov").and_then(|v| view_angle::FovSpec::parse(v)));
    }
    if !env_outside("DARNER_VEHICLE_FOV") {
        view_angle::set_vehicle(kept.get("vehicle_fov").and_then(|v| view_angle::FovSpec::parse(v)));
    }
    if !env_outside("DARNER_VEHICLE_SPEED_FOV") {
        view_angle::set_vehicle_speed(kept.get("vehicle_speed_fov").and_then(|v| view_angle::parse_speed_fov(v)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_are_there_and_say_what_the_parts_read() {
        assert!(super::super::super::extra::start("controls").is_some());
        for (row, ..) in ROWS {
            assert!(super::super::super::extra::start(row).is_some(), "{row}");
        }
        let of = |row: &str, value| said(ROWS.iter().position(|r| r.0 == row).unwrap(), value);
        // (`ngx` in the file is from builds whose automatic was called so.)
        assert_eq!(["auto", "ngx", "darner", "streamline"].map(|v| of("fg_backend", v)), ["", "", "ngx", "streamline"]);
        assert_eq!((of("tearing", "0"), of("recording_threads", "title"), of("stream_budget", "3000")), ("1".into(), "5".into(), "3000".into()));
    }

    #[test]
    fn restore_fov_applies_saved_menu_values_and_clears_when_unset() {
        use crate::engine::view_angle;
        let mut kept = std::collections::BTreeMap::new();
        kept.insert("native_first_person".to_owned(), "0".to_owned());
        kept.insert("first_person_vehicle_fov".to_owned(), "105".to_owned());
        kept.insert("third_person_fov".to_owned(), "+15".to_owned());
        kept.insert("vehicle_fov".to_owned(), "95".to_owned());
        kept.insert("vehicle_speed_fov".to_owned(), "6".to_owned());
        restore_fov(&kept);
        assert!(!crate::engine::first_person::native_enabled());
        assert_eq!(view_angle::first_person_vehicle_target(), Some(105.0));
        assert_eq!(view_angle::third_person_target(), Some(view_angle::FovSpec::Offset(15.0)));
        assert_eq!(view_angle::vehicle_target(), Some(view_angle::FovSpec::Horizontal(95.0)));
        assert_eq!(view_angle::vehicle_speed_fov_target(), 6.0);

        // Clearing menu values restores stock FOV & default native 1P mode.
        restore_fov(&std::collections::BTreeMap::new());
        assert!(crate::engine::first_person::native_enabled());
        assert_eq!(view_angle::first_person_vehicle_target(), None);
        assert_eq!(view_angle::third_person_target(), None);
        assert_eq!(view_angle::vehicle_target(), None);
        assert_eq!(view_angle::vehicle_speed_fov_target(), 0.0);
    }
}
