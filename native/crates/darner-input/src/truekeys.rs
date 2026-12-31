//! TrueKeys (`native/truekeys`, by FiveNine): what the keyboard and the mouse do unless the player wants Darner's own controls ([`crate::mnk`]).
//! It gives the engine its own actions, by the player's state, and draws the keys in the prompts. Here is what it needs of this program: when it
//! plays, its file, and the pads, which it takes from [`crate::engine`] ([`Pad`]).
//!
//! Its keys are in `truekeys.ini` in Darner's folder, which it reads again within a second of a change. Darner's own controls are off meanwhile: both
//! would answer the same key, and hook the same places.

use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use darner_core::pad::PadControl;
use darner_core::text::read as text_of;
use darner_game::prompts::{NativePcKeys, controller_diagram};

const FILE: &str = "truekeys.ini";
/// The file as it is made for a player who has none.
const USUAL: &str = include_str!("../../../truekeys/config/truekeys.ini");
/// Radians the camera turns for a count of the mouse at its sensitivity 1.
pub const RADIANS: f32 = 0.0007;

/// Whether TrueKeys has the keyboard and the mouse in this run: unless the player turned them off, or wants Darner's own controls
/// (`DARNER_PC_CONTROLS=darner`, the menu's row).
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let own = std::env::var("DARNER_PC_CONTROLS").ok();
        plays(own.as_deref(), crate::mnk::turned_off())
    })
}

fn plays(asked: Option<&str>, off: bool) -> bool {
    !off && !asked.is_some_and(|asked| asked.trim().eq_ignore_ascii_case("darner"))
}

fn folder() -> Option<PathBuf> {
    let named = std::env::var_os("DARNER_HOME").filter(|home| !home.is_empty()).map(PathBuf::from);
    named.or_else(|| Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("darner")))
}

/// The player's file.
pub fn file() -> Option<PathBuf> {
    folder().map(|folder| folder.join(FILE))
}

/// The first file: the one the player has beside the game from TrueKeys itself, or the usual one, in which the camera turns as it did with Darner's
/// controls where those were played with (`before`: radians for a count, up and down swapped).
fn first(beside: Option<String>, before: Option<(f32, bool)>) -> String {
    if let Some(theirs) = beside {
        return theirs;
    }
    let Some((radians, inverted)) = before else { return USUAL.to_owned() };
    let text = with(USUAL, "sensitivity", &format!("{:.2}", (radians / RADIANS).clamp(0.05, 20.0)));
    if inverted { with(&text, "invert_y", "true") } else { text }
}

fn begin(game: &Path) -> std::io::Result<()> {
    let Some(file) = file() else { return Ok(()) };
    if file.exists() {
        let theirs = text_of(&file)?;
        let boosts = boosting(&theirs);
        if boosts.is_some() {
            tracing::info!(file = %file.display(), "keyboard and mouse: the key for nitro has the horn's action with it now, without which it did nothing");
        }
        let leans = leaning(boosts.as_ref().unwrap_or(&theirs));
        if leans.is_some() {
            tracing::info!(file = %file.display(), "keyboard and mouse: Num8 and Num5 lean on motorbikes and bicycles now");
        }
        if let Some(text) = leans.or(boosts) {
            crate::mnk::save_atomic(&file, &text)?;
        }
        return Ok(());
    }
    let beside = text_of(&game.join(FILE)).ok();
    tracing::info!(file = %file.display(), taken_over = beside.is_some(), "keyboard and mouse: truekeys.ini is made");
    crate::mnk::save_first(&file, &first(beside, crate::mnk::look_before()))
}

/// A file made before the usual one had it, with the horn's action beside the boost's: alone, as a key of the game's own, the boost does nothing.
/// `None`: it says something about that itself, or has no such key.
fn boosting(text: &str) -> Option<String> {
    const BOOST: &str = "VEH_CAR_BOOST";
    let mut section = "";
    let (mut key, mut vehicle) = (None, None);
    let mut in_vehicle = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or("").trim();
        if let Some(name) = line.strip_prefix('[') {
            section = name.split([']', ':']).next().unwrap_or("").trim();
            if section.eq_ignore_ascii_case("vehicle") {
                vehicle = Some(n);
            }
            continue;
        }
        let Some((its, what)) = line.split_once('=') else { continue };
        let boosts = what.split_whitespace().any(|w| w.eq_ignore_ascii_case(BOOST));
        if section.eq_ignore_ascii_case("native") {
            if boosts {
                key = Some(its.trim());
            }
        } else if what.contains(BOOST) {
            return None;
        } else if section.eq_ignore_ascii_case("vehicle") {
            in_vehicle.push(its.trim());
        }
    }
    let (key, at) = (key?, vehicle?);
    if in_vehicle.iter().any(|k| k.eq_ignore_ascii_case(key)) {
        return None;
    }
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let mut new = vec![format!("# Nitro, put in by Darner: the game wants the horn's action with the boost's own. (To have none: {key} = with nothing behind it.)")];
    new.push(format!("{key} = {BOOST} VEH_HORN"));
    // (Then prompts for the horn go on showing its own key.)
    if !in_vehicle.iter().any(|k| k.eq_ignore_ascii_case("G")) && !key.eq_ignore_ascii_case("G") && native_has(text, "G", "VEH_HORN") {
        new.push("G = VEH_HORN".into());
    }
    lines.splice(at + 1..at + 1, new);
    let end = if text.contains("\r\n") { "\r\n" } else { "\n" };
    Some(lines.join(end) + end)
}

/// A file made before the usual one had it, with the lean's own actions on the keys that pressed the pad's stick for it, which does not lean.
/// `None`: those keys are the player's for something else, or the file has no such actions.
fn leaning(text: &str) -> Option<String> {
    const KEYS: [(&str, &str, &str); 2] = [("Num8", "pad:LS_UP", "@LEAN_FORWARD"), ("Num5", "pad:LS_DOWN", "@LEAN_BACK")];
    if !KEYS.iter().all(|(_, _, group)| text.lines().any(|line| named(line, group).is_some())) {
        return None;
    }
    let mut section = "";
    let mut changed = false;
    let lines: Vec<String> = text
        .lines()
        .map(|line| {
            let bare = line.split('#').next().unwrap_or("").trim();
            if let Some(name) = bare.strip_prefix('[') {
                section = name.split([']', ':']).next().unwrap_or("").trim();
            }
            let vehicle = ["vehicle", "motorbike", "bicycle"].iter().any(|s| section.eq_ignore_ascii_case(s));
            let its = KEYS.iter().find(|(key, stick, _)| {
                vehicle
                    && bare
                        .split_once('=')
                        .is_some_and(|(k, what)| k.trim().eq_ignore_ascii_case(key) && what.trim().eq_ignore_ascii_case(stick))
            });
            changed |= its.is_some();
            its.map_or_else(|| line.to_owned(), |(key, _, group)| format!("{key} = {group}"))
        })
        .collect();
    let end = if text.contains("\r\n") { "\r\n" } else { "\n" };
    changed.then(|| lines.join(end) + end)
}

/// Whether a key of the file's section `[native]` has an action.
fn native_has(text: &str, key: &str, action: &str) -> bool {
    let within = text.lines().skip_while(|line| !line.trim().eq_ignore_ascii_case("[native]")).skip(1);
    within.take_while(|line| !line.trim().starts_with('[')).filter_map(|line| named(line, key)).any(|what| what.split_whitespace().any(|w| w == action))
}

static BEGAN: AtomicBool = AtomicBool::new(false);

/// What turns the camera while TrueKeys plays, for [`crate::aim`].
static CAMERA: truekeys_controls::darner_camera::Camera = truekeys_controls::darner_camera::Camera {
    looked: |block, now_ms| {
        // SAFETY: TrueKeys gives the block the game's look just filled.
        unsafe { crate::mouselook::looked(block as u64, now_ms) };
    },
    counts: |right, down| {
        if let Some(told) = crate::aim::told() {
            (told.counts)(right, down);
        }
    },
    taken: |radians| {
        if let Some(told) = crate::aim::told() {
            (told.taken)(radians);
        }
    },
    dropped: || {
        if let Some(told) = crate::aim::told() {
            (told.dropped)();
        }
    },
};

/// Puts TrueKeys into the game, if it is to play. (Its controls begin with the game's first picture of the interface, on the game's thread.)
///
/// # Safety
/// `base` is where the program of this build is mapped, and nothing of it runs yet.
pub(crate) unsafe fn install(base: usize, game: &Path) {
    if !on() {
        return;
    }
    if let Err(e) = begin(game) {
        tracing::warn!("keyboard and mouse: truekeys.ini could not be made ({e}); TrueKeys plays with its usual keys");
    }
    let Some(folder) = folder() else { return };
    crate::mouselook::watched_elsewhere(base);
    truekeys_controls::darner_camera::tell_of_camera(&CAMERA);
    let folder = folder.as_os_str().encode_wide().chain([u16::from(b'\\')]).collect();
    // SAFETY: the caller's promise.
    let began = unsafe { truekeys_runtime::truekeys_start(base, folder, crate::held_out, |line| tracing::info!("TrueKeys: {}", line.trim_end())) };
    BEGAN.store(began, Relaxed);
    if began {
        sync_diagram_bindings();
        controller_diagram::set_active_provider(|| !pad_in_use());
        controller_diagram::set_sync_hook(sync_diagram_bindings);
    } else {
        tracing::warn!("keyboard and mouse: TrueKeys could not begin; F1 has Darner's own controls instead");
    }
}

/// Whether TrueKeys sees a controller as the active input device (`host_pad = auto`).
pub fn pad_in_use() -> bool {
    BEGAN.load(Relaxed) && truekeys_controls::runtime::pad_in_use()
}

fn diagram_bindings_from_text(text: &str) -> (Vec<(PadControl, Vec<u8>)>, NativePcKeys) {
    use PadControl as C;
    let dk = truekeys_controls::diagram_keys(text);
    let single = |vk: u8| if vk != 0 { vec![vk] } else { Vec::new() };
    let mut look_keys = dk.look_behind;
    for vk in dk.extra_mouse_buttons {
        if !look_keys.contains(&vk) {
            look_keys.push(vk);
        }
    }
    let bound = vec![
        (C::LeftStickUp, single(dk.move_up)),
        (C::LeftStickLeft, single(dk.move_left)),
        (C::LeftStickDown, single(dk.move_down)),
        (C::LeftStickRight, single(dk.move_right)),
        (C::A, single(dk.sprint)),
        (C::X, single(dk.jump)),
        (C::LeftStick, single(dk.crouch)),
        (C::Y, single(dk.vehicle)),
        (C::B, single(dk.reload)),
        (C::RightTrigger, single(dk.shoot)),
        (C::LeftTrigger, single(dk.aim)),
        (C::RightShoulder, single(dk.cover)),
        (C::LeftShoulder, single(dk.wheel)),
        (C::RightStick, look_keys),
        (C::View, single(dk.camera)),
        (C::Right, single(dk.interact)),
        (C::Menu, single(dk.menu)),
        (C::Up, single(dk.up)),
        (C::Down, single(dk.down)),
        (C::Left, single(dk.left)),
    ];
    let native = NativePcKeys {
        map: dk.map,
        camera: dk.camera,
        holster: dk.holster,
        weapon_mode: dk.weapon_mode,
        reveal_hud: dk.reveal_hud,
        walk_toggle: dk.walk_toggle,
        quick_throw: dk.quick_throw,
        photo_mode: dk.photo_mode,
        quick_weapon_slots: dk.quick_weapon_slots,
    };
    (bound, native)
}

/// Syncs live `truekeys.ini` bindings into `darner_game::prompts` so the Settings
/// `Control Scheme` KBM diagram reflects player rebinds automatically.
pub fn sync_diagram_bindings() {
    let text = cached_text();
    let (bound, native) = diagram_bindings_from_text(text.as_deref().unwrap_or(USUAL));
    darner_game::prompts::update_bound_keys(bound);
    darner_game::prompts::update_native_keys(native);
}

/// What the pads read goes through TrueKeys from now on: it adds the buttons its keys press, and leaves the pad out while the keys are in use.
pub(crate) fn takes_pads() -> bool {
    BEGAN.load(Relaxed) && truekeys_controls::darner_pad::takes()
}

pub(crate) use truekeys_controls::darner_pad as pad;

/// The map is open, as TrueKeys sees it: with TrueKeys on, its hook on the map is the one that is in.
pub(crate) fn map_open() -> bool {
    BEGAN.load(Relaxed) && pad::map_open()
}

/// `text` with `value` for a name of `section` (e.g. `"[mouse]"` or `"[options]"`).
fn with_section(text: &str, section: &str, name: &str, value: &str) -> String {
    let head = |line: &str| line.trim().starts_with('[');
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let line = format!("{name} = {value}");
    let Some(begin) = lines.iter().position(|line| line.trim().eq_ignore_ascii_case(section)) else {
        lines.extend([section.to_owned(), line]);
        return lines.join("\n") + "\n";
    };
    let end = lines[begin + 1..].iter().position(|line| head(line)).map_or(lines.len(), |n| begin + 1 + n);
    match lines[begin + 1..end].iter().position(|line| named(line, name).is_some()) {
        Some(n) => lines[begin + 1 + n] = line,
        None => lines.insert(begin + 1, line),
    }
    lines.join("\n") + "\n"
}

/// `text` with `value` for a name of its section `[mouse]`.
fn with(text: &str, name: &str, value: &str) -> String {
    with_section(text, "[mouse]", name, value)
}

fn named<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let (its, value) = line.split_once('=')?;
    its.trim().eq_ignore_ascii_case(name).then(|| value.split('#').next().unwrap_or("").trim())
}

fn value_in<'a>(text: &'a str, section: &str, name: &str) -> Option<&'a str> {
    let within = text.lines().skip_while(|line| !line.trim().eq_ignore_ascii_case(section)).skip(1);
    within.take_while(|line| !line.trim().starts_with('[')).find_map(|line| named(line, name))
}

fn value<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    value_in(text, "[mouse]", name)
}

static READ: Mutex<Option<(Instant, Option<String>)>> = Mutex::new(None);

fn cached_text() -> Option<String> {
    // (The menu asks in every frame while it is open.)
    let mut read = READ.lock().unwrap_or_else(PoisonError::into_inner);
    if read.as_ref().is_none_or(|(at, _)| at.elapsed() > Duration::from_millis(500)) {
        *read = Some((Instant::now(), file().and_then(|file| text_of(&file).ok())));
    }
    read.as_ref().and_then(|(_, text)| text.clone())
}

/// A line of the file's section about the mouse, as the menu shows it.
pub fn mouse(name: &str) -> Option<String> {
    let text = cached_text();
    value(text.as_deref().unwrap_or(USUAL), name).or_else(|| value(USUAL, name)).map(str::to_owned)
}

/// A line of the file's `[options]` section, as the menu shows it.
pub fn option(name: &str) -> Option<String> {
    let text = cached_text();
    value_in(text.as_deref().unwrap_or(USUAL), "[options]", name)
        .or_else(|| value_in(USUAL, "[options]", name))
        .map(str::to_owned)
}

/// Changes such a line in `section`; the game has it within a second.
fn set_in_section(section: &str, name: &str, value: &str) -> Result<PathBuf, String> {
    let file = file().ok_or("there is no folder for truekeys.ini")?;
    let text = match text_of(&file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => USUAL.to_owned(),
        // (It is not written over.)
        Err(e) => return Err(format!("{}: {e}", file.display())),
    };
    *READ.lock().unwrap_or_else(PoisonError::into_inner) = None;
    crate::mnk::save_atomic(&file, &with_section(&text, section, name, value)).map_err(|e| format!("{}: {e}", file.display()))?;
    sync_diagram_bindings();
    Ok(file)
}

/// Changes such a line in `[mouse]`; the game has it within a second.
pub fn set_mouse(name: &str, value: &str) -> Result<PathBuf, String> {
    set_in_section("[mouse]", name, value)
}

/// Changes such a line in `[options]`; the game has it within a second.
pub fn set_option(name: &str, value: &str) -> Result<PathBuf, String> {
    set_in_section("[options]", name, value)
}

/// Parses `text` and returns any `truekeys.ini` syntax problems or keybind conflicts.
pub fn conflicts_of(text: &str) -> Vec<String> {
    truekeys_controls::validate_ini(text)
}

/// Any syntax problems or keybind conflicts in the live `truekeys.ini` (cached for 500 ms).
pub fn conflicts() -> Vec<String> {
    let text = cached_text();
    conflicts_of(text.as_deref().unwrap_or(USUAL))
}

/// The usual keys and options again; what the player had is kept beside the file.
pub fn reset() -> Result<PathBuf, String> {
    let file = file().ok_or("there is no folder for truekeys.ini")?;
    crate::mnk::keep_old(&file, USUAL).map_err(|e| format!("what truekeys.ini says now cannot be kept: {e}"))?;
    *READ.lock().unwrap_or_else(PoisonError::into_inner) = None;
    crate::mnk::save_atomic(&file, USUAL).map_err(|e| format!("{}: {e}", file.display()))?;
    sync_diagram_bindings();
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_plays_unless_the_player_wants_something_else() {
        assert!(plays(None, false) && plays(Some("truekeys"), false) && plays(Some(""), false));
        assert!(!plays(Some(" Darner "), false) && !plays(None, true) && !plays(Some("truekeys"), true));
    }

    #[test]
    fn the_menu_changes_a_line_of_the_mouses_and_nothing_else() {
        let new = with(USUAL, "sensitivity", "2.50");
        assert_eq!((value(USUAL, "sensitivity"), value(&new, "sensitivity")), (Some("1.0"), Some("2.50")));
        let differ: Vec<_> = USUAL.lines().zip(new.lines()).filter(|(a, b)| a != b).collect();
        assert_eq!(differ, [("sensitivity = 1.0", "sensitivity = 2.50")]);
        assert_eq!(USUAL.lines().count(), new.lines().count());
        // (A name that is also in another section, and one that is not there yet.)
        let text = "[options]\nx = 1\n[mouse]\n# x = 5\n[groups]\nx = 2\n";
        assert_eq!(value(text, "x"), None);
        assert_eq!(with(text, "x", "3"), "[options]\nx = 1\n[mouse]\nx = 3\n# x = 5\n[groups]\nx = 2\n");
        assert_eq!(value(&with("a = 1", "x", "3"), "x"), Some("3"));
    }

    #[test]
    fn the_first_file_is_the_players_own_or_turns_as_before() {
        assert_eq!(first(None, None), USUAL);
        assert_eq!(first(Some("theirs".into()), Some((0.0015, true))), "theirs");
        let text = first(None, Some((0.0014, true)));
        assert_eq!((value(&text, "sensitivity"), value(&text, "invert_y")), (Some("2.00"), Some("true")));
    }

    #[test]
    fn a_file_from_before_gets_its_boost() {
        // The usual one as it was, with a player's own change in it.
        let before: String = with(USUAL, "sensitivity", "2.50")
            .lines()
            .filter(|l| *l != "B = VEH_CAR_BOOST VEH_HORN" && *l != "G = VEH_HORN")
            .map(|l| format!("{l}\r\n"))
            .collect::<String>()
            .replace("H = VEH_HEADLIGHT_NEXT", "G = VEH_HORN\r\nH = VEH_HEADLIGHT_NEXT");
        assert!(native_has(&before, "G", "VEH_HORN") && !before.contains("VEH_CAR_BOOST VEH_HORN"));
        let after = boosting(&before).expect("it is put in");
        let new: Vec<_> = after.lines().filter(|l| !before.lines().any(|b| b == *l)).collect();
        assert_eq!((new.len(), new[1]), (2, "B = VEH_CAR_BOOST VEH_HORN"), "{new:?}");
        assert_eq!(after.lines().count(), before.lines().count() + 3);
        assert_eq!(value(&after, "sensitivity"), Some("2.50"));
        assert!(after.lines().skip_while(|l| *l != "[vehicle]").nth(2) == Some("B = VEH_CAR_BOOST VEH_HORN") && !after.replace("\r\n", "").contains('\n'));
        // Once. And who says something about it is left alone, as is who has no such key.
        assert_eq!((boosting(&after), boosting(USUAL)), (None, None));
        assert_eq!(boosting("[native]\nN = VEH_CAR_BOOST # nitro\n[vehicle]\nLShift = VEH_CAR_BOOST VEH_HORN\n"), None);
        assert_eq!(boosting("[native]\nN = VEH_CAR_BOOST\n[vehicle]\nn =\n"), None);
        assert_eq!(boosting("[native]\nG = VEH_HORN\n[vehicle]\n"), None);
        assert_eq!(boosting("[native]\nN = VEH_CAR_BOOST\n[foot]\n"), None);
        // His own key for it.
        let own = boosting("[native]\nN = PHONE VEH_CAR_BOOST\n[vehicle]\nA = @STEER_LEFT\n").unwrap();
        assert!(own.starts_with("[native]\nN = PHONE VEH_CAR_BOOST\n[vehicle]\n# Nitro") && own.ends_with("\nN = VEH_CAR_BOOST VEH_HORN\nA = @STEER_LEFT\n"), "{own}");
    }

    #[test]
    fn a_file_from_before_leans_with_the_actions_for_it() {
        let own = with(USUAL, "sensitivity", "2.50").replace("\r\n", "\n");
        let before = own.replace("Num8 = @LEAN_FORWARD", "Num8 = pad:LS_UP").replace("Num5 = @LEAN_BACK", "Num5 = pad:LS_DOWN   # back");
        assert_ne!(before, own);
        assert_eq!(leaning(&before.replace('\n', "\r\n")), Some(own.replace('\n', "\r\n")));
        // Once, not in the usual one, and only what was the usual one's.
        assert_eq!((leaning(&own), leaning(USUAL)), (None, None));
        let groups = "[groups]\n@LEAN_FORWARD = A\n@LEAN_BACK = B\n";
        assert_eq!(leaning(&format!("{groups}[vehicle]\nNum8 = PHONE\nX = pad:LS_UP\n[foot]\nNum8 = pad:LS_UP\n")), None);
        assert_eq!(leaning("[vehicle]\nNum8 = pad:LS_UP\n"), None);
        let new = leaning(&format!("{groups}[motorbike : vehicle]\nnum8 = PAD:LS_UP\n")).unwrap();
        assert!(new.ends_with("[motorbike : vehicle]\nNum8 = @LEAN_FORWARD\n"), "{new}");
    }

    #[test]
    fn wave8_truekeys_mouse_tunables_round_trip_in_mouse_section() {
        let mut text = USUAL.to_owned();
        for (k, v) in [
            ("aim_sensitivity", "0.60"),
            ("scope_sensitivity", "0.50"),
            ("vehicle_sensitivity", "1.25"),
            ("vertical_sensitivity", "0.85"),
            ("zoom_scale", "false"),
            ("wheel_sensitivity", "1.50"),
            ("phone_navigation_sensitivity", "1.00"),
        ] {
            text = with(&text, k, v);
            assert_eq!(value(&text, k), Some(v), "{k}");
        }
    }

    #[test]
    fn wave10_truekeys_options_round_trip_and_conflict_validation() {
        assert!(conflicts_of(USUAL).is_empty(), "stock truekeys.ini must be conflict-free");
        let mut text = USUAL.to_owned();
        for (k, v) in [
            ("map_edge_pan_speed", "600"),
            ("map_pan_speed", "450"),
            ("map_drag_invert", "on"),
            ("map_wheel_invert", "on"),
            ("steer_ramp_ms", "160"),
            ("walk_scale", "0.45"),
        ] {
            text = with_section(&text, "[options]", k, v);
            assert_eq!(value_in(&text, "[options]", k), Some(v), "{k}");
        }
        assert!(conflicts_of(&text).is_empty(), "edited options stay conflict-free");
        let bad = format!("{text}\n[native]\nF5 = JUMP\n");
        let issues = conflicts_of(&bad);
        assert!(issues.iter().any(|s| s.contains("F5") && s.contains("clean HUD")), "{issues:?}");
    }

    #[test]
    fn wave11_truekeys_diagram_bindings_sync_and_build_valid_ttpf() {
        let (stock_bound, stock_native) = diagram_bindings_from_text(USUAL);
        assert_eq!(stock_native.map, b'M');
        assert_eq!(stock_native.camera, b'V');
        assert_eq!(stock_native.holster, b'X');
        assert_eq!(stock_native.reveal_hud, b'Z');
        assert_eq!(stock_native.walk_toggle, 0xC0);
        assert!(stock_native.quick_weapon_slots);
        let stock_ttpf = controller_diagram::build_platform_ttpf_for(Some(&stock_bound), stock_native)
            .expect("stock truekeys diagram");
        assert_eq!(&stock_ttpf[..4], b"RDS5");

        let edited = USUAL.replace("\nW = @LS_UP", "\nI = @LS_UP").replace("\nM = MAP", "\nK = MAP");
        let (rebound, rebound_native) = diagram_bindings_from_text(&edited);
        assert_eq!(rebound_native.map, b'K');
        let rebound_ttpf = controller_diagram::build_platform_ttpf_for(Some(&rebound), rebound_native)
            .expect("rebound truekeys diagram");
        assert_eq!(&rebound_ttpf[..4], b"RDS5");
        assert_ne!(stock_ttpf, rebound_ttpf, "rebound truekeys.ini must change rendered diagram");
    }
}
