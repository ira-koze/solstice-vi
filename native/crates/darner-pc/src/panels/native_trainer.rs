//! **Solstice VI — Native Trainer** (`F4`, build `1.0.2.1`).
//!
//! Pure-Rust zero-DLL left-docked GTA V-class overlay rendered via `dfont::Canvas` into a
//! premultiplied BGRA [`super::Pane`] on the `pc-panels` thread (zero extra PSOs, zero idle GPU
//! cost when closed). Styled in Solstice VI's obsidian + Leonida solar-amber / sunset-coral theme.
//!
//! Controls:
//! - `F4`: toggle Solstice Native Trainer (`Shift+F4` or `DARNER_F4_TRAINER=0` keeps legacy FPS bar).
//! - `Up`/`Down` or `Numpad 8`/`2`, `PgUp`/`PgDn`, mouse wheel: move / scroll.
//! - `Left`/`Right` or `Numpad 4`/`6`, LMB on `< value >` halves: step inline values.
//! - `Enter` or `Numpad 5`, LMB on row: activate action / toggle / enter submenu.
//! - `Backspace` / `Esc` / `Numpad 0` / RMB / header `<`: exit search, pop submenu, or close at root.
//! - `/`: live search filter across vehicles, weapons, landmarks, bookmarks, emotes, or rows.
//! - `Del`: delete selected saved bookmark or garage slot.
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use crate::engine::{postfx_purity, rt_ultra, shadows_ultra};
use crate::render::{bisect, capture};
use crate::trainer::{self, addons, bookmarks, ext, garage, kinetic, places, profile, rewind, squad};

use super::Pane;
use super::f1::overlay::dfont::{Canvas, Face, Rgb, border, s, text_px, ui_scale};
use super::motion::Spring;

const MAX_VISIBLE_ROWS: usize = 13;
/// GTA VI `CVehicleModelInfo` true add-on pool headroom (23 add-on vehicle slots).
pub(crate) const ADDON_POOL_LIMIT: usize = 23;

/// 2027 Solstice Obsidian Pro palette (unified 1-to-1 with F1 Control Center & Perf HUD).
mod sol {
    use super::Rgb;
    pub const BG: Rgb = (7, 8, 10);
    pub const SURFACE: Rgb = (13, 15, 20);
    pub const HOVER: Rgb = (19, 22, 30);
    pub const GOLD: Rgb = (232, 184, 98);
    pub const ICE: Rgb = (186, 214, 247);
    pub const AMBER: Rgb = (245, 184, 78);
    pub const CORAL: Rgb = (244, 114, 130);
    pub const MINT: Rgb = (52, 211, 153);
    pub const TEXT: Rgb = (244, 246, 250);
    pub const LABEL: Rgb = (156, 166, 184);
    pub const MUTED: Rgb = (102, 112, 132);
    pub const WHITE: Rgb = (255, 255, 255);
}

/// Category / source filter chips for Vehicle Search & Add-On Garage.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum VehicleFilter {
    #[default]
    All,
    AddOn,
    ViceRpf,
    Super,
    Sports,
    Muscle,
    Suvs,
    Bikes,
    AirSea,
}

impl VehicleFilter {
    const SEARCH_PILLS: &'static [VehicleFilter] = &[
        VehicleFilter::All,
        VehicleFilter::AddOn,
        VehicleFilter::Super,
        VehicleFilter::Sports,
        VehicleFilter::Muscle,
        VehicleFilter::Suvs,
        VehicleFilter::Bikes,
        VehicleFilter::AirSea,
    ];

    const ADDON_PILLS: &'static [VehicleFilter] = &[
        VehicleFilter::All,
        VehicleFilter::ViceRpf,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::AddOn => "Add-On",
            Self::ViceRpf => "VICERPF",
            Self::Super => "Super",
            Self::Sports => "Sports",
            Self::Muscle => "Muscle",
            Self::Suvs => "SUVs",
            Self::Bikes => "Bikes",
            Self::AirSea => "Air/Sea",
        }
    }

    fn matches_stock_class(self, cls_key: &str) -> bool {
        match self {
            Self::All => true,
            Self::AddOn | Self::ViceRpf => false,
            Self::Super => cls_key == "super",
            Self::Sports => matches!(cls_key, "sports" | "sports_classics" | "coupes"),
            Self::Muscle => matches!(cls_key, "muscle" | "sedans" | "compacts"),
            Self::Suvs => matches!(cls_key, "suvs" | "offroad" | "vans" | "utility" | "industrial" | "commercial"),
            Self::Bikes => matches!(cls_key, "motorcycles" | "cycles"),
            Self::AirSea => matches!(cls_key, "helicopters" | "planes" | "boats"),
        }
    }

    fn matches_addon(self, source: addons::AddonSource) -> bool {
        match self {
            Self::All | Self::AddOn => true,
            Self::ViceRpf => source == addons::AddonSource::ViceRpf,
            _ => false,
        }
    }
}

fn addon_pool_stats() -> (usize, usize) {
    let list = addons::list();
    let vicerpf = list.iter().filter(|a| a.source == addons::AddonSource::ViceRpf).count();
    (list.len(), vicerpf)
}

/// Critically-damped spring state for F4 active-row highlight travel & Showroom card hover lift.
struct TrainerMotion {
    row_y: Spring,
    card_lift: Spring,
    last_page: Option<Page>,
    last_scroll: usize,
    last_rows_len: usize,
    row_active: bool,
    last_preview_key: Option<u64>,
}

impl Default for TrainerMotion {
    fn default() -> Self {
        Self {
            row_y: Spring::highlight(),
            card_lift: Spring::unit(),
            last_page: None,
            last_scroll: 0,
            last_rows_len: 0,
            row_active: false,
            last_preview_key: None,
        }
    }
}

impl TrainerMotion {
    fn is_moving(&self) -> bool {
        (self.row_active && self.row_y.is_moving()) || self.card_lift.is_moving()
    }
}

static MOTION: Mutex<Option<TrainerMotion>> = Mutex::new(None);

/// True while F4's active-row or Showroom elevation spring is gliding toward its resting target.
pub(crate) fn animating() -> bool {
    is_open()
        && MOTION
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_some_and(TrainerMotion::is_moving)
}

/// Instant clock presets `(label, hour, minute)` for the World page.
const TIME_PRESETS: &[(&str, u8, u8)] = &[
    ("Dawn 06:00", 6, 0),
    ("Morning 09:00", 9, 0),
    ("Noon 12:00", 12, 0),
    ("Afternoon 15:00", 15, 0),
    ("Golden 17:30", 17, 30),
    ("Dusk 20:00", 20, 0),
    ("Night 23:00", 23, 0),
    ("Midnight 00:00", 0, 0),
];

/// Navigation pages inside the F4 Solstice Native Trainer side-rail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Page {
    Root,
    Player,
    CriminalProfile,
    RewindTime,
    Squad,
    Emotes,
    Teleport,
    Places,
    Bookmarks,
    Vehicles,
    Garage,
    LsCustoms,
    VehicleSearch,
    AddonVehicles,
    VehicleClasses,
    VehicleClass(usize),
    Weapons,
    QuickHeavy,
    WeaponClasses,
    WeaponClass(usize),
    Loadouts,
    World,
    Kinetic,
    VisualDebug,
}

impl Page {
    fn title(self) -> String {
        match self {
            Page::Root => "SOLSTICE VI — TRAINER".to_owned(),
            Page::Player => "PLAYER".to_owned(),
            Page::CriminalProfile => "CRIMINAL PROFILE".to_owned(),
            Page::RewindTime => "REWIND TIME (12S)".to_owned(),
            Page::Squad => "BODYGUARDS / SQUAD".to_owned(),
            Page::Emotes => "EMOTES & SCENARIOS".to_owned(),
            Page::Teleport => "TELEPORT".to_owned(),
            Page::Places => "VICE CITY & LEONIDA".to_owned(),
            Page::Bookmarks => "SAVED BOOKMARKS".to_owned(),
            Page::Vehicles => "VEHICLES & GARAGE".to_owned(),
            Page::Garage => "PERSONAL GARAGE".to_owned(),
            Page::LsCustoms => "LS CUSTOMS & FUN".to_owned(),
            Page::VehicleSearch => "SEARCH VEHICLES".to_owned(),
            Page::AddonVehicles => "ADD-ON & MODDED CARS".to_owned(),
            Page::VehicleClasses => "VEHICLE CLASSES".to_owned(),
            Page::VehicleClass(ci) => trainer::VEHICLE_CLASSES
                .get(ci)
                .map_or_else(|| "VEHICLES".to_owned(), |c| format_class_label("trainer.vehicles", c.key).to_uppercase()),
            Page::Weapons => "WEAPONS".to_owned(),
            Page::QuickHeavy => "HEAVY & EXPLOSIVES".to_owned(),
            Page::WeaponClasses => "WEAPON CLASSES".to_owned(),
            Page::WeaponClass(ci) => trainer::WEAPON_CLASSES
                .get(ci)
                .map_or_else(|| "WEAPONS".to_owned(), |c| format_class_label("trainer.weapons", c.key).to_uppercase()),
            Page::Loadouts => "TACTICAL LOADOUTS".to_owned(),
            Page::World => "WORLD & CHAOS".to_owned(),
            Page::Kinetic => "SOLSTICE KINETIC".to_owned(),
            Page::VisualDebug => "VISUAL DEBUG & BISECT".to_owned(),
        }
    }

    fn shows_search_bar(self) -> bool {
        matches!(
            self,
            Page::Places
                | Page::Bookmarks
                | Page::VehicleSearch
                | Page::AddonVehicles
                | Page::VehicleClasses
                | Page::VehicleClass(_)
                | Page::WeaponClass(_)
                | Page::QuickHeavy
                | Page::Emotes
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ValueKind {
    None,
    Submenu(Option<String>),
    Toggle(bool),
    Step(String),
    Tag(&'static str, bool),
    Info(String),
}

#[derive(Clone, Debug)]
enum RowAction {
    Push(Page),
    TrainerToggle(&'static str),
    TrainerAction(&'static str),
    TrainerList(&'static str),
    FullArmorHeal,
    WantedStep,
    SuperRunStep,
    SuperJumpHeightStep,
    SuperJumpForwardToggle,
    ExplosiveLandingToggle,
    ProfileTargetStep,
    ProfilePresetApply(profile::ProfilePreset),
    ProfileScoreStep,
    ProfileLockToggle,
    RewindRecordingToggle,
    RewindSecs(u8),
    SquadRecruit(u8),
    SquadInvincibleToggle,
    SquadDismissAll,
    EmotePlay { name: &'static str, hash: u32 },
    EmoteStop,
    UndoTeleport,
    PlaceTeleport(usize),
    SaveBookmark,
    BookmarkTeleport(usize),
    GarageSaveCurrent,
    GarageTpIntoActive,
    GarageSummon(usize),
    VehMaxUpgrade,
    VehPaintStep,
    VehRainbowToggle,
    VehTintStep,
    VehRocketBoost,
    VehSuperJump,
    VehDriveOnWaterToggle,
    VehDoorCmd(u8, &'static str),
    WarpInToggle,
    SpawnVehicle {
        name: String,
        model: String,
        class: String,
        key: u64,
        is_addon: bool,
        source: Option<addons::AddonSource>,
        thumb_hint: Option<String>,
    },
    SpawnCustomAddon(String),
    RescanAddons,
    GiveAllWeapons,
    RemoveAllWeapons,
    GiveLoadout { name: String, index: usize },
    GiveWeapon { name: &'static str, id: u32 },
    NoReloadToggle,
    WeaponsAnywhereToggle,
    ExplosiveMeleeToggle,
    TimePresetStep,
    FreezeClockToggle,
    SlowMoStep,
    GravityStep,
    TrafficDensityStep,
    PedDensityStep,
    CopRadarToggle,
    ClearAreaNow,
    QuitToDesktop,
    TriggerBurstCapture,
    BurstStatusInfo,
    RtDistanceStep,
    RtRoughnessStep,
    PostFxSharpenStep,
    BloomStep,
    ShadowCascadeStep,
    BisectToggle(&'static str),
    KineticVortexToggle,
    KineticYeet,
    KineticShockwave,
    KineticZeroGToggle,
    KineticMark85Toggle,
    KineticGroundSlam,
    KineticWebSwingToggle,
    KineticWebZip,
    KineticUltraNitroToggle,
    KineticNitroMultStep,
    KineticAeroDownforceToggle,
    KineticSuperBrakeToggle,
    KineticEngineTierStep,
    KineticHydraulicsHop,
    KineticHydraulicsSlam,
    KineticRepairWash,
    KineticHotkeysToggle,
    KineticAllOff,
}

#[derive(Clone, Debug)]
struct Row {
    label: String,
    value: ValueKind,
    hint: String,
    action: RowAction,
}

#[derive(Clone, Copy, Debug, Default)]
struct HitRect {
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
}

impl HitRect {
    fn contains(self, x: i32, y: i32) -> bool {
        x >= self.x0 && x < self.x1 && y >= self.y0 && y < self.y1
    }
}

#[derive(Clone, Debug, Default)]
struct LayoutHit {
    header_back: HitRect,
    search_box: Option<HitRect>,
    filter_pills: Vec<(VehicleFilter, HitRect)>,
    rows: Vec<(usize, HitRect, i32)>,
}

struct NavEntry {
    page: Page,
    selected: usize,
    scroll: usize,
}

struct TrainerUi {
    stack: Vec<NavEntry>,
    page: Page,
    selected: usize,
    scroll: usize,
    hover: Option<usize>,
    hover_filter: Option<VehicleFilter>,
    vehicle_filter: VehicleFilter,
    search_active: bool,
    search_query: String,
    time_preset_idx: usize,
    paint_idx: usize,
    tint_idx: usize,
    wanted_pick: u8,
    quit_armed: bool,
    status: String,
    layout: LayoutHit,
}

impl Default for TrainerUi {
    fn default() -> Self {
        Self {
            stack: Vec::new(),
            page: Page::Root,
            selected: 0,
            scroll: 0,
            hover: None,
            hover_filter: None,
            vehicle_filter: VehicleFilter::All,
            search_active: false,
            search_query: String::new(),
            time_preset_idx: 4, // Golden 17:30
            paint_idx: 0,
            tint_idx: 0,
            wanted_pick: 0,
            quit_armed: false,
            status: String::new(),
            layout: LayoutHit::default(),
        }
    }
}

static OPEN: AtomicBool = AtomicBool::new(false);
static REV: AtomicU64 = AtomicU64::new(1);
static UI: Mutex<Option<TrainerUi>> = Mutex::new(None);

fn ui_lock() -> std::sync::MutexGuard<'static, Option<TrainerUi>> {
    UI.lock().unwrap_or_else(PoisonError::into_inner)
}

fn with_ui<R>(f: impl FnOnce(&mut TrainerUi) -> R) -> R {
    let mut g = ui_lock();
    let state = g.get_or_insert_with(TrainerUi::default);
    f(state)
}

pub(crate) fn bump() {
    REV.fetch_add(1, Release);
}

pub(crate) fn is_open() -> bool {
    OPEN.load(Acquire)
}

pub(crate) fn revision() -> u64 {
    REV.load(Acquire)
}

pub(crate) fn toggle() -> bool {
    let next = !OPEN.load(Acquire);
    set_open(next);
    next
}

pub(crate) fn set_open(open: bool) {
    let prev = OPEN.swap(open, AcqRel);
    ext::set_telemetry_wanted(open);
    if !open {
        with_ui(|u| {
            u.search_active = false;
            u.hover = None;
            u.hover_filter = None;
            u.quit_armed = false;
        });
        *MOTION.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
    if prev != open {
        bump();
    }
}

pub(crate) fn close() {
    set_open(false);
}

fn format_class_label(i18n_prefix: &str, key: &str) -> String {
    let full = format!("{i18n_prefix}.{key}");
    if let Some(text) = darner_core::i18n::lookup(&full)
        && !text.trim().is_empty()
    {
        return text.to_owned();
    }
    key.split('_')
        .map(|part| match part {
            "suvs" => "SUVs".to_owned(),
            "smgs" => "SMGs".to_owned(),
            "lmgs" => "LMGs".to_owned(),
            "offroad" => "Off-Road".to_owned(),
            other => {
                let mut chars = other.chars();
                match chars.next() {
                    Some(first) => first.to_uppercase().chain(chars).collect(),
                    None => String::new(),
                }
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn format_mult(v: f32) -> String {
    if v <= 1.001 {
        "Off".to_owned()
    } else if v.fract().abs() < 0.01 {
        format!("{v:.1}x")
    } else {
        format!("{v:.2}x").trim_end_matches('0').to_owned()
    }
}

fn format_jump_height(m: f32) -> String {
    if m <= 0.1 { "Off".to_owned() } else { format!("{m:.0} m") }
}

fn step_slice_f32(values: &[f32], cur: f32, back: bool) -> f32 {
    let idx = values
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| (**a - cur).abs().total_cmp(&(**b - cur).abs()))
        .map_or(0, |(i, _)| i);
    let next = if back { idx.saturating_sub(1) } else { (idx + 1).min(values.len().saturating_sub(1)) };
    values[next]
}

fn trainer_toggle_row(label: &str, key: &'static str, hint: &str) -> Row {
    let on = trainer::action_index(key).is_some_and(trainer::is_on);
    Row {
        label: label.to_owned(),
        value: ValueKind::Toggle(on),
        hint: hint.to_owned(),
        action: RowAction::TrainerToggle(key),
    }
}

fn trainer_action_row(label: &str, key: &'static str, tag: &'static str, hint: &str) -> Row {
    Row {
        label: label.to_owned(),
        value: if tag.is_empty() { ValueKind::None } else { ValueKind::Tag(tag, false) },
        hint: hint.to_owned(),
        action: RowAction::TrainerAction(key),
    }
}

fn trainer_list_row(label: &str, key: &'static str, hint: &str) -> Row {
    let text = trainer::action_index(key)
        .map(|i| {
            let (names, pick) = trainer::list_names(i);
            names.get(pick).cloned().unwrap_or_else(|| "Default".to_owned())
        })
        .unwrap_or_else(|| "Default".to_owned());
    Row {
        label: label.to_owned(),
        value: ValueKind::Step(text),
        hint: hint.to_owned(),
        action: RowAction::TrainerList(key),
    }
}

impl TrainerUi {
    fn build_rows(&self) -> Vec<Row> {
        let mut rows = match self.page {
            Page::Root => {
                let veh_total: usize = trainer::VEHICLE_CLASSES.iter().map(|c| c.vehicles.len()).sum();
                let wep_total: usize = trainer::WEAPON_CLASSES.iter().map(|c| c.weapons.len()).sum();
                let bisect_n = bisect::entries().len();
                vec![
                    Row {
                        label: "Player".into(),
                        value: ValueKind::Submenu(None),
                        hint: "God Mode, Super Jump/Run, Criminal Profile, Rewind, Squad, Emotes".into(),
                        action: RowAction::Push(Page::Player),
                    },
                    Row {
                        label: "Teleport".into(),
                        value: ValueKind::Submenu(Some(format!("{} spots", places::PRESETS.len() + bookmarks::count()))),
                        hint: "Waypoint, Undo Stack, Vice City Presets, Bookmarks, Freecam".into(),
                        action: RowAction::Push(Page::Teleport),
                    },
                    Row {
                        label: "Vehicles & Garage".into(),
                        value: ValueKind::Submenu(Some(format!("{veh_total}"))),
                        hint: "Personal 16-Car Garage, LS Customs, Rocket Boost, Jump, Drive on Water".into(),
                        action: RowAction::Push(Page::Vehicles),
                    },
                    Row {
                        label: "Weapons".into(),
                        value: ValueKind::Submenu(Some(format!("{wep_total}"))),
                        hint: "Zero-Drop Give, Grenade Launcher/RPG, No Reload, Explosive Melee".into(),
                        action: RowAction::Push(Page::Weapons),
                    },
                    Row {
                        label: "World & Chaos".into(),
                        value: ValueKind::Submenu(None),
                        hint: "Time, Freeze Clock, Slow-Mo, Gravity, Density, Cop Radar, Quit".into(),
                        action: RowAction::Push(Page::World),
                    },
                    Row {
                        label: "Solstice Kinetic".into(),
                        value: ValueKind::Submenu(Some(if kinetic::any_mode_active() { "LIVE".into() } else { "4 MODES".into() })),
                        hint: "Telekinesis Vortex, Mark-85 Flight & Slam, Spider-Man Web, Ultra Nitro & Benny's".into(),
                        action: RowAction::Push(Page::Kinetic),
                    },
                    Row {
                        label: "Visual Debug & Bisect".into(),
                        value: ValueKind::Submenu(Some(format!("{bisect_n}"))),
                        hint: "F11 12-Frame Burst Capture, Live Bisect Switches, Beyond-Series-X".into(),
                        action: RowAction::Push(Page::VisualDebug),
                    },
                ]
            }
            Page::Player => {
                let tel = ext::telemetry();
                let stars = if tel.valid { tel.wanted } else { self.wanted_pick };
                let stars_label = if stars == 0 { "0 (Clear)".into() } else { format!("{stars} ★") };
                let sq_n = squad::count();
                let rw_s = rewind::buffered_secs();
                vec![
                    trainer_toggle_row("God Mode", "invincible", "Invincible player ped"),
                    Row {
                        label: "Heal, Full Armor & Clean".into(),
                        value: ValueKind::Tag("NOW", true),
                        hint: "Max health + standard armor vest + all vitals + clear blood".into(),
                        action: RowAction::FullArmorHeal,
                    },
                    Row {
                        label: "Super Jump Height".into(),
                        value: ValueKind::Step(format_jump_height(ext::super_jump_height())),
                        hint: "PI gravity-cancelling launch (4m..40m) with safe high-fall landing".into(),
                        action: RowAction::SuperJumpHeightStep,
                    },
                    Row {
                        label: "Super Jump Forward (45° Leap)".into(),
                        value: ValueKind::Toggle(ext::super_jump_forward()),
                        hint: "Adds superhero forward leap velocity on Super Jump takeoff".into(),
                        action: RowAction::SuperJumpForwardToggle,
                    },
                    Row {
                        label: "Explosive Landing".into(),
                        value: ValueKind::Toggle(ext::explosive_landing()),
                        hint: "Shockwave blast on Super Jump touchdown (player shielded)".into(),
                        action: RowAction::ExplosiveLandingToggle,
                    },
                    Row {
                        label: "Super Run".into(),
                        value: ValueKind::Step(format_mult(ext::super_run())),
                        hint: "Ground-force PI sprint booster (1.0x..3.0x, auto air-clamped)".into(),
                        action: RowAction::SuperRunStep,
                    },
                    Row {
                        label: "Criminal Profile & Honor".into(),
                        value: ValueKind::Submenu(Some(profile::snapshot().summary(profile::selected_who()))),
                        hint: "Jason & Lucia live temperament editor, Irredeemable & No Honor lock".into(),
                        action: RowAction::Push(Page::CriminalProfile),
                    },
                    Row {
                        label: "Rewind Time (12 s)".into(),
                        value: ValueKind::Submenu(Some(format!("{rw_s:.0}s"))),
                        hint: "Instant 3s / 5s / 10s rewind of position, velocity & health".into(),
                        action: RowAction::Push(Page::RewindTime),
                    },
                    Row {
                        label: "Bodyguards / Squad".into(),
                        value: ValueKind::Submenu(Some(format!("{sq_n}/{}", squad::MAX_GUARDS))),
                        hint: "Recruit nearby NPCs into armed formation squad (crash-free)".into(),
                        action: RowAction::Push(Page::Squad),
                    },
                    Row {
                        label: "Emotes & Scenarios".into(),
                        value: ValueKind::Submenu(Some(format!("{}", ext::EMOTE_PRESETS.len()))),
                        hint: "Play verified GTA VI ambient scenarios on your character".into(),
                        action: RowAction::Push(Page::Emotes),
                    },
                    trainer_toggle_row("Never Wanted", "never_wanted", "Locks max wanted level at 0"),
                    trainer_action_row("Clear Wanted Now", "clear_wanted", "RUN", "Clears active police pursuit & records"),
                    Row {
                        label: "Wanted Level".into(),
                        value: ValueKind::Step(stars_label),
                        hint: "Left/Right steps 0..5 stars immediately".into(),
                        action: RowAction::WantedStep,
                    },
                    trainer_toggle_row("Unlimited Stamina", "infinite_stamina", "Never tire while sprinting or swimming"),
                    trainer_toggle_row("Fast Health Regen", "fast_regen", "Rapid health recharge multiplier"),
                    trainer_toggle_row("Infinite Focus", "infinite_focus", "Keeps special ability meter topped up"),
                    trainer_toggle_row("No Ragdoll", "no_ragdoll", "Prevents tumbling and knockdown"),
                    trainer_toggle_row("No Fall Damage", "no_fall_damage", "Zero damage from any drop height"),
                    trainer_toggle_row("Bulletproof", "bulletproof", "Immune to gunfire damage"),
                    trainer_toggle_row("Fireproof", "fireproof", "Immune to fire damage"),
                    trainer_toggle_row("Explosion Proof", "explosion_proof", "Immune to blast damage"),
                    trainer_toggle_row("Never Drown", "never_drown", "Unlimited underwater breath"),
                    trainer_toggle_row("Super Strength", "super_strength", "Heavy melee impact force"),
                    trainer_toggle_row("Invisible", "invisible", "Hide player model"),
                    trainer_toggle_row("See-Through", "see_through", "Semi-transparent player model"),
                    trainer_action_row("Add Cash +$10,000", "add_cash_10k", "+$10K", "Adds $10,000 to story wallet"),
                    trainer_action_row("Add Cash +$100,000", "add_cash_100k", "+$100K", "Adds $100,000 to story wallet"),
                    trainer_action_row("Add Cash +$1,000,000", "add_cash_1m", "+$1M", "Adds $1,000,000 to story wallet"),
                    trainer_action_row("Switch Character", "switch_character", "SWAP", "Switch between Jason and Lucia"),
                    trainer_action_row("Turn All Toggles Off", "all_off", "RESET", "Restores every trainer & Solstice toggle"),
                ]
            }
            Page::CriminalProfile => {
                let who = profile::selected_who();
                let who_name = if who == 0 { "Jason" } else { "Lucia" };
                let snap = profile::snapshot();
                let cur_score = profile::current_slider_score(who);
                let mut list = vec![
                    Row {
                        label: "Character".into(),
                        value: ValueKind::Step(who_name.to_owned()),
                        hint: "Left/Right switches between Jason and Lucia".into(),
                        action: RowAction::ProfileTargetStep,
                    },
                    Row {
                        label: format!("{who_name} Live Status"),
                        value: ValueKind::Info(snap.summary(who)),
                        hint: "Current live temperament tier and numeric score (-100..+10)".into(),
                        action: RowAction::ProfileTargetStep,
                    },
                    Row {
                        label: "Fine Temperament Score".into(),
                        value: ValueKind::Step(format!("{cur_score:+.0}")),
                        hint: "Left/Right steps by 5 (-100 Psycho .. +10 Professional)".into(),
                        action: RowAction::ProfileScoreStep,
                    },
                    Row {
                        label: "No Honor Lock (Hold Profile)".into(),
                        value: ValueKind::Toggle(profile::is_locked(who)),
                        hint: "Re-asserts chosen Criminal Profile every second during rampages".into(),
                        action: RowAction::ProfileLockToggle,
                    },
                ];
                for preset in profile::ProfilePreset::ALL {
                    list.push(Row {
                        label: format!("Set {}", preset.label()),
                        value: ValueKind::Tag("APPLY", true),
                        hint: format!("Immediately sets {who_name} to {}", preset.label()),
                        action: RowAction::ProfilePresetApply(preset),
                    });
                }
                list
            }
            Page::RewindTime => {
                let secs = rewind::buffered_secs();
                vec![
                    Row {
                        label: "Rewind Buffer Recording".into(),
                        value: ValueKind::Toggle(rewind::recording()),
                        hint: format!("Rolling 12s 20 Hz history ({secs:.1} s buffered)"),
                        action: RowAction::RewindRecordingToggle,
                    },
                    Row {
                        label: "Rewind 3 Seconds".into(),
                        value: ValueKind::Tag("-3S", secs >= 0.5),
                        hint: "Restores coords, rotation, velocity & health from 3 seconds ago".into(),
                        action: RowAction::RewindSecs(3),
                    },
                    Row {
                        label: "Rewind 5 Seconds".into(),
                        value: ValueKind::Tag("-5S", secs >= 0.5),
                        hint: "Restores coords, rotation, velocity & health from 5 seconds ago".into(),
                        action: RowAction::RewindSecs(5),
                    },
                    Row {
                        label: "Rewind 10 Seconds".into(),
                        value: ValueKind::Tag("-10S", secs >= 0.5),
                        hint: "Restores coords, rotation, velocity & health from 10 seconds ago".into(),
                        action: RowAction::RewindSecs(10),
                    },
                ]
            }
            Page::Squad => {
                let n = squad::count();
                vec![
                    Row {
                        label: "Recruit 1 Bodyguard (Nearby)".into(),
                        value: ValueKind::Tag("+1", n < squad::MAX_GUARDS),
                        hint: format!("Recruits closest NPC into your loyal formation squad ({n}/{})", squad::MAX_GUARDS),
                        action: RowAction::SquadRecruit(1),
                    },
                    Row {
                        label: "Recruit 3 Bodyguards".into(),
                        value: ValueKind::Tag("+3", n < squad::MAX_GUARDS),
                        hint: "Recruits up to 3 nearby human NPCs at once".into(),
                        action: RowAction::SquadRecruit(3),
                    },
                    Row {
                        label: "Invincible Squad".into(),
                        value: ValueKind::Toggle(squad::invincible()),
                        hint: "Keeps every recruited bodyguard invincible & damage-immune".into(),
                        action: RowAction::SquadInvincibleToggle,
                    },
                    Row {
                        label: "Dismiss All Bodyguards".into(),
                        value: ValueKind::Tag("CLEAR", n > 0),
                        hint: "Releases all active squad members cleanly".into(),
                        action: RowAction::SquadDismissAll,
                    },
                ]
            }
            Page::Emotes => {
                let mut list = vec![Row {
                    label: "Stop Current Emote".into(),
                    value: ValueKind::Tag("STOP", true),
                    hint: "Clears active scenario animation immediately".into(),
                    action: RowAction::EmoteStop,
                }];
                for &(name, hash) in ext::EMOTE_PRESETS {
                    list.push(Row {
                        label: name.to_owned(),
                        value: ValueKind::Tag("PLAY", false),
                        hint: format!("Scenario {hash:#010x} (on foot)"),
                        action: RowAction::EmotePlay { name, hash },
                    });
                }
                list
            }
            Page::Teleport => {
                let undo_n = ext::undo_depth();
                let bm_n = bookmarks::count();
                vec![
                    trainer_action_row("Teleport to Waypoint", "waypoint", "TP", "Stepped ground probe to map marker"),
                    trainer_toggle_row("Auto-Teleport Waypoint", "auto_waypoint", "Jump automatically whenever a new waypoint is set"),
                    Row {
                        label: "Undo Last Teleport".into(),
                        value: ValueKind::Tag(if undo_n > 0 { "UNDO" } else { "EMPTY" }, undo_n > 0),
                        hint: format!("10-deep teleport history ({undo_n} saved)"),
                        action: RowAction::UndoTeleport,
                    },
                    trainer_action_row("Teleport to Objective", "objective", "TP", "Jump to active mission GPS endpoint"),
                    Row {
                        label: "Vice City & Leonida Presets".into(),
                        value: ValueKind::Submenu(Some(format!("{}", places::PRESETS.len()))),
                        hint: "20 iconic curated landmarks (searchable with /)".into(),
                        action: RowAction::Push(Page::Places),
                    },
                    Row {
                        label: "Saved Bookmarks".into(),
                        value: ValueKind::Submenu(Some(format!("{bm_n}"))),
                        hint: "Unlimited named spots saved in trainer_bookmarks.ini".into(),
                        action: RowAction::Push(Page::Bookmarks),
                    },
                    trainer_toggle_row("Freecam", "free_camera", "Detach camera to explore freely"),
                    trainer_toggle_row("Noclip", "noclip", "Fly through terrain and walls"),
                    trainer_toggle_row("Fly Mode", "fly", "Free flight movement"),
                    trainer_action_row("Step Forward 5 m", "forward_5", "+5M", "Nudge 5 meters ahead (great for closed doors)"),
                    trainer_action_row("Nearest Road", "nearest_road", "TP", "Snap onto closest road node"),
                    trainer_action_row("Nearest Vehicle", "nearest_vehicle", "WARP", "Warp directly into closest vehicle"),
                ]
            }
            Page::Places => places::search(&self.search_query)
                .into_iter()
                .map(|idx| {
                    let p = places::PRESETS[idx];
                    Row {
                        label: p.name.to_owned(),
                        value: ValueKind::Info(p.region.to_owned()),
                        hint: format!("Teleport to {} ({:.0}, {:.0})", p.name, p.x, p.y),
                        action: RowAction::PlaceTeleport(idx),
                    }
                })
                .collect(),
            Page::Bookmarks => {
                let mut list = vec![Row {
                    label: "+ Save Current Spot".into(),
                    value: ValueKind::Tag("SAVE", true),
                    hint: "Saves current X/Y/Z/Heading to trainer_bookmarks.ini".into(),
                    action: RowAction::SaveBookmark,
                }];
                let all = bookmarks::list();
                for idx in bookmarks::search(&self.search_query) {
                    if let Some(b) = all.get(idx) {
                        list.push(Row {
                            label: b.name.clone(),
                            value: ValueKind::Info(format!("{:.0}, {:.0}", b.x, b.y)),
                            hint: "Enter/Click: Teleport • Del: Delete bookmark".into(),
                            action: RowAction::BookmarkTeleport(idx),
                        });
                    }
                }
                list
            }
            Page::Vehicles => {
                let veh_total: usize = trainer::VEHICLE_CLASSES.iter().map(|c| c.vehicles.len()).sum();
                let gar_n = garage::count();
                let (addon_n, _) = addon_pool_stats();
                vec![
                    Row {
                        label: "Add-On & Modded Cars".into(),
                        value: ValueKind::Submenu(Some(format!("{addon_n}/{ADDON_POOL_LIMIT}"))),
                        hint: "VICERPF & custom add-on showroom (23-slot vehicle pool)".into(),
                        action: RowAction::Push(Page::AddonVehicles),
                    },
                    Row {
                        label: "Personal Garage (Persistent)".into(),
                        value: ValueKind::Submenu(Some(format!("{gar_n}/{}", garage::MAX_SLOTS))),
                        hint: "Save, protect & summon up to 16 custom cars (trainer_garage.ini)".into(),
                        action: RowAction::Push(Page::Garage),
                    },
                    Row {
                        label: "LS Customs & GTA V Fun".into(),
                        value: ValueKind::Submenu(None),
                        hint: "Max Upgrade, Paint, Rainbow, Tint, Rocket Boost, Car Jump, Water Drive".into(),
                        action: RowAction::Push(Page::LsCustoms),
                    },
                    Row {
                        label: "Search All Vehicles".into(),
                        value: ValueKind::Submenu(Some(format!("{}", veh_total + addon_n))),
                        hint: "Instant live search across stock & modded cars with live showroom preview photos".into(),
                        action: RowAction::Push(Page::VehicleSearch),
                    },
                    Row {
                        label: "Browse by Vehicle Class".into(),
                        value: ValueKind::Submenu(Some(format!("{} classes", trainer::VEHICLE_CLASSES.len()))),
                        hint: "Compacts, Sedans, Coupes, Sports, Super, Helicopters, Boats (with live car photos)".into(),
                        action: RowAction::Push(Page::VehicleClasses),
                    },
                    Row {
                        label: "Auto-Warp Into Spawned".into(),
                        value: ValueKind::Toggle(ext::warp_in_spawn()),
                        hint: "Places you directly into the driver seat on spawn".into(),
                        action: RowAction::WarpInToggle,
                    },
                    trainer_action_row("Repair & Clean Vehicle", "fix_vehicle", "FIX", "Restores bodywork, engine & clears dirt"),
                    trainer_action_row("Flip Vehicle Upright", "flip", "FLIP", "Rights overturned vehicle onto its wheels"),
                    trainer_toggle_row("Auto-Flip Upright", "auto_flip", "Automatically rights vehicle when rolled"),
                    trainer_toggle_row("Vehicle God Mode", "invincible_vehicle", "Invincible body, strong chassis & bulletproof tyres"),
                    trainer_toggle_row("Auto-Repair", "auto_repair", "Continuously repairs vehicle damage"),
                    trainer_toggle_row("Always Clean", "always_clean", "Keeps dirt, mud and grime at 0"),
                    trainer_toggle_row("No Dents", "no_dents", "Prevents visible bodywork deformation"),
                    trainer_toggle_row("Bulletproof Tyres", "tyres_never_burst", "Tyres cannot pop"),
                    trainer_action_row("Turbo Boost", "boost", "BOOST", "Instant forward speed impulse"),
                    trainer_action_row("Stop Vehicle Instantly", "stop_vehicle", "STOP", "Zeros current vehicle velocity"),
                    trainer_toggle_row("Freeze Vehicle", "freeze_vehicle", "Locks vehicle position in place"),
                    trainer_toggle_row("Unlimited Nitrous", "unlimited_nitrous", "Fits nitrous kit and holds tank at 100%"),
                    trainer_toggle_row("Infinite Fuel", "infinite_fuel", "Holds fuel tank at 100%"),
                    trainer_toggle_row("Seatbelt (No Eject)", "seatbelt", "Prevents ejection through windshield"),
                    trainer_toggle_row("Neon Underglow", "neon", "Enable all neon underglow sides"),
                    trainer_action_row("Toggle Engine", "engine", "TOG", "Start or shut off engine"),
                    trainer_action_row("Toggle Headlights", "lights", "TOG", "Toggle vehicle lights"),
                    trainer_action_row("Toggle Hazards", "hazards", "TOG", "Toggle hazard flashers"),
                    trainer_action_row("Toggle Sirens", "sirens", "TOG", "Toggle emergency sirens"),
                    trainer_action_row("Lock / Unlock Doors", "lock_vehicle", "LOCK", "Lock or unlock vehicle doors"),
                    trainer_toggle_row("Invisible Vehicle", "invisible_vehicle", "Hide current vehicle model"),
                    trainer_action_row("Next Radio Track", "radio_next", "SKIP", "Skip to next song on radio"),
                    trainer_action_row("Remove Tracker", "remove_tracker", "CLEAN", "Clear stolen / tracker flags"),
                ]
            }
            Page::Garage => {
                let mut list = vec![
                    Row {
                        label: "+ Persist Current Car".into(),
                        value: ValueKind::Tag("SAVE", garage::count() < garage::MAX_SLOTS),
                        hint: "Saves current vehicle model + paint/tint/armor/boost to trainer_garage.ini".into(),
                        action: RowAction::GarageSaveCurrent,
                    },
                    Row {
                        label: "Teleport Into Active Persisted Car".into(),
                        value: ValueKind::Tag("WARP", true),
                        hint: "Warps you directly into your active persisted personal vehicle".into(),
                        action: RowAction::GarageTpIntoActive,
                    },
                ];
                for (i, car) in garage::list().into_iter().enumerate() {
                    list.push(Row {
                        label: car.name,
                        value: ValueKind::Tag("SUMMON", true),
                        hint: "Enter/Click: Summon w/ saved mods • Del: Delete slot".into(),
                        action: RowAction::GarageSummon(i),
                    });
                }
                list
            }
            Page::LsCustoms => {
                let paint_name = ext::PAINT_PRESETS[self.paint_idx % ext::PAINT_PRESETS.len()].0;
                let tint_name = ext::TINT_PRESETS[self.tint_idx % ext::TINT_PRESETS.len()].0;
                vec![
                    Row {
                        label: "Max Upgrade & Full Armor".into(),
                        value: ValueKind::Tag("MAX", true),
                        hint: "Engine Stage 4, Turbo, Tier 4 Body Armor, Bulletproof Tyres & Glass, 2x Nitrous".into(),
                        action: RowAction::VehMaxUpgrade,
                    },
                    Row {
                        label: "Vehicle Paint Preset".into(),
                        value: ValueKind::Step(paint_name.to_owned()),
                        hint: "Left/Right or Enter fits verified 1.0.2.1 paint item live".into(),
                        action: RowAction::VehPaintStep,
                    },
                    Row {
                        label: "Rainbow Paint Cycle".into(),
                        value: ValueKind::Toggle(ext::rainbow_paint()),
                        hint: "Cycles verified vibrant paint finishes live on current car".into(),
                        action: RowAction::VehRainbowToggle,
                    },
                    Row {
                        label: "Window Tint".into(),
                        value: ValueKind::Step(tint_name.to_owned()),
                        hint: "Fits verified Light Smoke, Dark Smoke, or Limo Black tint".into(),
                        action: RowAction::VehTintStep,
                    },
                    Row {
                        label: "Vehicle Rocket Boost".into(),
                        value: ValueKind::Tag("FIRE", true),
                        hint: "High-impulse forward rocket burst".into(),
                        action: RowAction::VehRocketBoost,
                    },
                    Row {
                        label: "Vehicle Super Jump".into(),
                        value: ValueKind::Tag("HOP", true),
                        hint: "Launches current road vehicle 5 m straight up (keeps forward speed)".into(),
                        action: RowAction::VehSuperJump,
                    },
                    Row {
                        label: "Drive on Water".into(),
                        value: ValueKind::Toggle(ext::drive_on_water()),
                        hint: "Keeps your vehicle buoyant and gliding across ocean & canals".into(),
                        action: RowAction::VehDriveOnWaterToggle,
                    },
                    Row {
                        label: "Open All Doors".into(),
                        value: ValueKind::Tag("OPEN", false),
                        hint: "Opens every door, hood, and trunk".into(),
                        action: RowAction::VehDoorCmd(1, "Opened all doors"),
                    },
                    Row {
                        label: "Shut All Doors".into(),
                        value: ValueKind::Tag("SHUT", false),
                        hint: "Closes every door cleanly".into(),
                        action: RowAction::VehDoorCmd(2, "Shut all doors"),
                    },
                    Row {
                        label: "Toggle Hood".into(),
                        value: ValueKind::Tag("HOOD", false),
                        hint: "Opens or shuts the vehicle hood".into(),
                        action: RowAction::VehDoorCmd(3, "Toggled hood"),
                    },
                    Row {
                        label: "Toggle Trunk".into(),
                        value: ValueKind::Tag("TRUNK", false),
                        hint: "Opens or shuts the vehicle trunk".into(),
                        action: RowAction::VehDoorCmd(4, "Toggled trunk"),
                    },
                ]
            }
            Page::VehicleSearch => {
                let words: Vec<String> = self.search_query.split_whitespace().map(|w| w.to_ascii_lowercase()).collect();
                let filter = self.vehicle_filter;
                let mut out = Vec::new();
                let mut exact_seen = false;
                let custom_candidate = addons::sanitize_model_name(&self.search_query);
                for a in addons::list() {
                    let name_low = a.display.to_ascii_lowercase();
                    let model_low = a.model.to_ascii_lowercase();
                    let cls_low = a.class.to_ascii_lowercase();
                    let tag_low = a.source.tag().to_ascii_lowercase();
                    if custom_candidate.as_deref() == Some(model_low.as_str()) {
                        exact_seen = true;
                    }
                    if !filter.matches_addon(a.source) {
                        continue;
                    }
                    if words.is_empty()
                        || words.iter().all(|w| {
                            name_low.contains(w.as_str())
                                || model_low.contains(w.as_str())
                                || cls_low.contains(w.as_str())
                                || tag_low.contains(w.as_str())
                                || "addon".contains(w.as_str())
                        })
                    {
                        out.push(Row {
                            label: a.display.clone(),
                            value: ValueKind::Tag(a.source.tag(), true),
                            hint: format!("{} · Enter Spawn · P Snap Photo", a.model),
                            action: RowAction::SpawnVehicle {
                                name: a.display,
                                model: a.model,
                                class: a.class,
                                key: a.key,
                                is_addon: true,
                                source: Some(a.source),
                                thumb_hint: a.thumb_hint,
                            },
                        });
                    }
                }
                for cls in trainer::VEHICLE_CLASSES {
                    if !filter.matches_stock_class(cls.key) {
                        continue;
                    }
                    let cls_label = format_class_label("trainer.vehicles", cls.key);
                    let cls_low = cls_label.to_ascii_lowercase();
                    for &(name, model, key) in cls.vehicles {
                        let name_low = name.to_ascii_lowercase();
                        let model_low = model.to_ascii_lowercase();
                        if custom_candidate.as_deref() == Some(model_low.as_str()) {
                            exact_seen = true;
                        }
                        if words.is_empty()
                            || words
                                .iter()
                                .all(|w| name_low.contains(w.as_str()) || model_low.contains(w.as_str()) || cls_low.contains(w.as_str()))
                        {
                            out.push(Row {
                                label: name.to_owned(),
                                value: ValueKind::Info(cls_label.clone()),
                                hint: format!("{model} · Enter Spawn · P Snap Photo"),
                                action: RowAction::SpawnVehicle {
                                    name: name.to_owned(),
                                    model: model.to_owned(),
                                    class: cls_label.clone(),
                                    key,
                                    is_addon: false,
                                    source: None,
                                    thumb_hint: None,
                                },
                            });
                        }
                    }
                }
                if let Some(model) = custom_candidate
                    && !exact_seen
                {
                    out.push(Row {
                        label: format!("+ Spawn Custom Model: \"{model}\""),
                        value: ValueKind::Tag("ADD-ON", true),
                        hint: format!("Hash & spawn '{model}' · Saves to addon_vehicles.txt"),
                        action: RowAction::SpawnCustomAddon(model),
                    });
                }
                out
            }
            Page::AddonVehicles => {
                let words: Vec<String> = self.search_query.split_whitespace().map(|w| w.to_ascii_lowercase()).collect();
                let filter = self.vehicle_filter;
                let mut out = Vec::new();
                if let Some(model) = addons::sanitize_model_name(&self.search_query) {
                    out.push(Row {
                        label: format!("+ Spawn & Save Add-On: \"{model}\""),
                        value: ValueKind::Tag("SPAWN", true),
                        hint: format!("Spawns '{model}' by Murmur3-64 hash & saves to addon_vehicles.txt"),
                        action: RowAction::SpawnCustomAddon(model),
                    });
                }
                let all_addons = addons::list();
                for a in all_addons.iter().cloned() {
                    if !filter.matches_addon(a.source) {
                        continue;
                    }
                    let name_low = a.display.to_ascii_lowercase();
                    let model_low = a.model.to_ascii_lowercase();
                    let cls_low = a.class.to_ascii_lowercase();
                    let tag_low = a.source.tag().to_ascii_lowercase();
                    if words.is_empty()
                        || words.iter().all(|w| {
                            name_low.contains(w.as_str())
                                || model_low.contains(w.as_str())
                                || cls_low.contains(w.as_str())
                                || tag_low.contains(w.as_str())
                        })
                    {
                        out.push(Row {
                            label: a.display.clone(),
                            value: ValueKind::Tag(a.source.tag(), true),
                            hint: format!("{} · Enter Spawn · P Snap Photo · Del Remove", a.model),
                            action: RowAction::SpawnVehicle {
                                name: a.display,
                                model: a.model,
                                class: a.class,
                                key: a.key,
                                is_addon: true,
                                source: Some(a.source),
                                thumb_hint: a.thumb_hint,
                            },
                        });
                    }
                }
                out.push(Row {
                    label: "Rescan Add-On Mods".into(),
                    value: ValueKind::Tag("SCAN", false),
                    hint: "Reloads vicerpf/mods.json, addon_vehicles.txt, override & meta".into(),
                    action: RowAction::RescanAddons,
                });
                if all_addons.is_empty() && self.search_query.trim().is_empty() {
                    out.insert(
                        0,
                        Row {
                            label: "Convert GTA V Cars in Solstice Studio".into(),
                            value: ValueKind::Tag("VICERPF", true),
                            hint: "Solstice Studio -> Add-On Garage (1-click vicerpf) · / custom ID".into(),
                            action: RowAction::RescanAddons,
                        },
                    );
                }
                out
            }
            Page::VehicleClasses => trainer::VEHICLE_CLASSES
                .iter()
                .enumerate()
                .map(|(ci, cls)| Row {
                    label: format_class_label("trainer.vehicles", cls.key),
                    value: ValueKind::Submenu(Some(format!("{}", cls.vehicles.len()))),
                    hint: format!("{} native models · Select for showroom photo", cls.vehicles.len()),
                    action: RowAction::Push(Page::VehicleClass(ci)),
                })
                .collect(),
            Page::VehicleClass(ci) => trainer::VEHICLE_CLASSES
                .get(ci)
                .map(|cls| {
                    let cls_label = format_class_label("trainer.vehicles", cls.key);
                    cls.vehicles
                        .iter()
                        .map(|&(name, model, key)| Row {
                            label: name.to_owned(),
                            value: ValueKind::Tag("NATIVE", false),
                            hint: format!("{model} · Enter Spawn · P Snap Photo"),
                            action: RowAction::SpawnVehicle {
                                name: name.to_owned(),
                                model: model.to_owned(),
                                class: cls_label.clone(),
                                key,
                                is_addon: false,
                                source: None,
                                thumb_hint: None,
                            },
                        })
                        .collect()
                })
                .unwrap_or_default(),
            Page::Weapons => {
                let wep_total: usize = trainer::WEAPON_CLASSES.iter().map(|c| c.weapons.len()).sum();
                vec![
                    Row {
                        label: "Quick Heavy, Launchers & Explosives".into(),
                        value: ValueKind::Submenu(Some(format!("{}", trainer::weapons::QUICK_HEAVY.len()))),
                        hint: "GLR40 Grenade Launcher, RPG, LMG, Heavy Sniper, Stun, Flare, Sticky".into(),
                        action: RowAction::Push(Page::QuickHeavy),
                    },
                    Row {
                        label: "Give Full Combat Arsenal (Wheel)".into(),
                        value: ValueKind::Tag("FULL", true),
                        hint: "Fills all usable wheel slots (RPG, Rifle, 2 Handguns, Melee + 4 Throwables) + max ammo".into(),
                        action: RowAction::GiveAllWeapons,
                    },
                    Row {
                        label: "Tactical Loadouts".into(),
                        value: ValueKind::Submenu(Some(format!("{}", trainer::LOADOUTS.len()))),
                        hint: "One-click curated zero-drop weapon kits".into(),
                        action: RowAction::Push(Page::Loadouts),
                    },
                    Row {
                        label: "Browse All Weapon Classes".into(),
                        value: ValueKind::Submenu(Some(format!("{wep_total}"))),
                        hint: "Handguns, SMGs, Shotguns, Rifles, Snipers, Launchers, Melee...".into(),
                        action: RowAction::Push(Page::WeaponClasses),
                    },
                    trainer_toggle_row("Unlimited Ammo", "infinite_ammo", "Infinite reserve ammunition for all weapons"),
                    Row {
                        label: "Weapons Anywhere (Safehouse / Free)".into(),
                        value: ValueKind::Toggle(ext::weapons_anywhere()),
                        hint: "Unlocks drawing, firing & ground weapon pickups in safehouses & Chapter 1 zones".into(),
                        action: RowAction::WeaponsAnywhereToggle,
                    },
                    Row {
                        label: "No Reload (Bottomless Clip)".into(),
                        value: ValueKind::Toggle(ext::no_reload()),
                        hint: "Safe SET_PED_INFINITE_AMMO_CLIP (1.0.2.1 verified)".into(),
                        action: RowAction::NoReloadToggle,
                    },
                    trainer_toggle_row("Explosive Ammo", "explosive_ammo", "Bullets detonate on impact"),
                    trainer_toggle_row("Fire Ammo", "fire_ammo", "Incendiary bullets ignite targets"),
                    Row {
                        label: "Explosive Melee".into(),
                        value: ValueKind::Toggle(ext::explosive_melee()),
                        hint: "Melee swings trigger forward concussive blasts (player shielded)".into(),
                        action: RowAction::ExplosiveMeleeToggle,
                    },
                    trainer_toggle_row("One-Hit Kill", "one_hit_kill", "Extreme weapon damage multiplier"),
                    trainer_toggle_row("3x Weapon Damage", "more_damage", "Triple damage output"),
                    trainer_toggle_row("No Weapon Wear", "no_weapon_wear", "Prevents weapon degradation"),
                    trainer_action_row("Clean Weapon", "clean_weapon", "CLEAN", "Removes dirt and grime from held weapon"),
                    Row {
                        label: "Remove All Weapons".into(),
                        value: ValueKind::Tag("CLEAR", false),
                        hint: "Clears carried weapons & purges stuck locker duplicates cleanly".into(),
                        action: RowAction::RemoveAllWeapons,
                    },
                ]
            }
            Page::QuickHeavy => trainer::weapons::QUICK_HEAVY
                .iter()
                .map(|&(name, id)| Row {
                    label: name.to_owned(),
                    value: ValueKind::Tag("EQUIP", true),
                    hint: format!("Fits free slot first, zero-drop swap if full + max ammo ({id:#010x})"),
                    action: RowAction::GiveWeapon { name, id },
                })
                .collect(),
            Page::Loadouts => trainer::LOADOUTS
                .iter()
                .enumerate()
                .map(|(i, l)| {
                    let name = format_class_label("trainer.loadouts", l.key);
                    Row {
                        label: name.clone(),
                        value: ValueKind::Tag("GIVE", true),
                        hint: format!("Grants {} zero-drop weapons", l.weapons.len()),
                        action: RowAction::GiveLoadout { name, index: i },
                    }
                })
                .collect(),
            Page::WeaponClasses => trainer::WEAPON_CLASSES
                .iter()
                .enumerate()
                .map(|(ci, cls)| Row {
                    label: format_class_label("trainer.weapons", cls.key),
                    value: ValueKind::Submenu(Some(format!("{}", cls.weapons.len()))),
                    hint: format!("{} weapons in class", cls.weapons.len()),
                    action: RowAction::Push(Page::WeaponClass(ci)),
                })
                .collect(),
            Page::WeaponClass(ci) => trainer::WEAPON_CLASSES
                .get(ci)
                .map(|cls| {
                    cls.weapons
                        .iter()
                        .map(|&(name, id)| Row {
                            label: name.to_owned(),
                            value: ValueKind::Tag("EQUIP", false),
                            hint: format!("Zero-drop equip ({id:#010x})"),
                            action: RowAction::GiveWeapon { name, id },
                        })
                        .collect()
                })
                .unwrap_or_default(),
            Page::World => {
                let (preset_name, _, _) = TIME_PRESETS[self.time_preset_idx % TIME_PRESETS.len()];
                let ts_pct = (ext::time_scale() * 100.0).round() as u32;
                let grav_name = ext::GRAVITY_PRESETS[usize::from(ext::gravity_level()).min(ext::GRAVITY_PRESETS.len() - 1)].0;
                let td_pct = (ext::traffic_density() * 100.0).round() as u32;
                let pd_pct = (ext::ped_density() * 100.0).round() as u32;
                vec![
                    Row {
                        label: "Time Preset".into(),
                        value: ValueKind::Step(preset_name.to_owned()),
                        hint: "Left/Right or Enter sets clock immediately".into(),
                        action: RowAction::TimePresetStep,
                    },
                    Row {
                        label: "Freeze Clock".into(),
                        value: ValueKind::Toggle(ext::freeze_clock()),
                        hint: "Freezes world time of day safely (zero-crash engine clock pause)".into(),
                        action: RowAction::FreezeClockToggle,
                    },
                    trainer_toggle_row("Sync PC Clock", "sync_clock", "Matches world clock to local system time"),
                    Row {
                        label: "Bullet-Time / Slow-Mo".into(),
                        value: ValueKind::Step(format!("{ts_pct}%")),
                        hint: "100% (stock) down to 10% cinematic slow motion".into(),
                        action: RowAction::SlowMoStep,
                    },
                    Row {
                        label: "Gravity Level".into(),
                        value: ValueKind::Step(grav_name.to_owned()),
                        hint: "Normal, Moon, Very Low, or Zero-G physics".into(),
                        action: RowAction::GravityStep,
                    },
                    Row {
                        label: "Traffic Density".into(),
                        value: ValueKind::Step(format!("{td_pct}%")),
                        hint: "Controls live road & parked vehicle spawn density (0%..200%)".into(),
                        action: RowAction::TrafficDensityStep,
                    },
                    Row {
                        label: "Pedestrian Density".into(),
                        value: ValueKind::Step(format!("{pd_pct}%")),
                        hint: "Controls live ambient & scenario NPC density (0%..200%)".into(),
                        action: RowAction::PedDensityStep,
                    },
                    Row {
                        label: "Cop Proximity Radar".into(),
                        value: ValueKind::Toggle(ext::cop_radar()),
                        hint: "Live nearby police count, distance & bearing in footer (zero-crash)".into(),
                        action: RowAction::CopRadarToggle,
                    },
                    trainer_list_row("Weather", "weather", "Left/Right steps across all 13 weather presets"),
                    trainer_list_row("Rain Strength", "weather_rain", "Left/Right overrides precipitation density"),
                    trainer_list_row("Wind Strength", "wind", "Left/Right adjusts wind force slider"),
                    trainer_list_row("Ocean Waves", "waves", "Left/Right overrides Beaufort sea state"),
                    trainer_list_row("Sea Level", "sea_level", "Left/Right raises or lowers global ocean height"),
                    Row {
                        label: "Clear Area Now (80 m)".into(),
                        value: ValueKind::Tag("CLEAR", true),
                        hint: "One-shot RAGE CLEAR_AREA around player".into(),
                        action: RowAction::ClearAreaNow,
                    },
                    trainer_toggle_row("Keep Area Clear", "keep_area_clear", "Suppresses both peds and traffic continuously"),
                    trainer_action_row("Reveal Full Map", "reveal_map", "REVEAL", "Clears minimap fog of war"),
                    trainer_toggle_row("Police Ignore Player", "police_ignore", "Law enforcement ignores player actions"),
                    trainer_toggle_row("Everyone Ignores Player", "everyone_ignores", "All NPCs ignore player"),
                    trainer_toggle_row("No Random Police", "no_random_police", "Disables random cop spawns"),
                    trainer_toggle_row("Hide HUD", "hide_hud", "Clean viewport (also bound to F5)"),
                    trainer_toggle_row("Night Vision", "night_vision", "Toggles night vision post-FX"),
                    Row {
                        label: if self.quit_armed { "CONFIRM: Quit to Desktop Now" } else { "Clean Quit to Desktop" }.into(),
                        value: ValueKind::Tag(if self.quit_armed { "CONFIRM" } else { "QUIT" }, self.quit_armed),
                        hint: "Press twice to exit Solstice VI cleanly without hanging".into(),
                        action: RowAction::QuitToDesktop,
                    },
                ]
            }
            Page::Kinetic => {
                let kh = kinetic::hud_snapshot();
                let tier_name = kinetic::ENGINE_TIERS.get(usize::from(kinetic::engine_tier())).map_or("Stock", |t| t.0);
                vec![
                    Row {
                        label: "Orbital Vortex (12 Cars)".into(),
                        value: ValueKind::Toggle(kinetic::vortex_on()),
                        hint: format!("Levitate up to 12 nearby vehicles in a floating RT ring ({} locked)", kh.vortex_count),
                        action: RowAction::KineticVortexToggle,
                    },
                    Row {
                        label: "Mach-1 Kinetic Yeet (F6)".into(),
                        value: ValueKind::Tag("110 M/S", true),
                        hint: "Blast captured Vortex vehicles (or nearest car) forward along camera aim".into(),
                        action: RowAction::KineticYeet,
                    },
                    Row {
                        label: "360° Force Shockwave (F7)".into(),
                        value: ValueKind::Tag("40 M", true),
                        hint: "Radial superhero shockwave launching every vehicle within 40 m".into(),
                        action: RowAction::KineticShockwave,
                    },
                    Row {
                        label: "Zero-G Gravity Bubble".into(),
                        value: ValueKind::Toggle(kinetic::zero_g_bubble()),
                        hint: "Counteract gravity on nearby Vice City traffic so cars float effortlessly".into(),
                        action: RowAction::KineticZeroGToggle,
                    },
                    Row {
                        label: "Mark-85 Supersonic Flight".into(),
                        value: ValueKind::Toggle(kinetic::mark85_flight()),
                        hint: "6-DOF flight: WASD + Space/LCtrl + LShift Mach-2 Afterburner (130 m/s)".into(),
                        action: RowAction::KineticMark85Toggle,
                    },
                    Row {
                        label: "Superhero Ground-Slam (F8)".into(),
                        value: ValueKind::Tag("PLUNGE", true),
                        hint: "While airborne: -85 m/s plunge -> automatic 360° car-launching shockwave".into(),
                        action: RowAction::KineticGroundSlam,
                    },
                    Row {
                        label: "Spider-Man Web-Swing".into(),
                        value: ValueKind::Toggle(kinetic::web_swing_on()),
                        hint: "Hold Space or E to cast skyscraper pendulum line with auto-launch arc".into(),
                        action: RowAction::KineticWebSwingToggle,
                    },
                    Row {
                        label: "Web-Zip Grapple Dash (F9)".into(),
                        value: ValueKind::Tag("45 M/S", true),
                        hint: "Snappy forward-upward grapple launch across streets & rooftops".into(),
                        action: RowAction::KineticWebZip,
                    },
                    Row {
                        label: "TurboSystemV Ultra Nitro".into(),
                        value: ValueKind::Toggle(kinetic::ultra_nitro_on()),
                        hint: format!("Hold LShift in any vehicle for progressive boost (spool {}%)", kh.nitro_pct),
                        action: RowAction::KineticUltraNitroToggle,
                    },
                    Row {
                        label: "Ultra Nitro Multiplier".into(),
                        value: ValueKind::Step(format!("{:.1}x", kinetic::nitro_mult())),
                        hint: "Configurable Mach-1.5 forward acceleration boost (1.5x..3.5x)".into(),
                        action: RowAction::KineticNitroMultStep,
                    },
                    Row {
                        label: "Aero Downforce Lock".into(),
                        value: ValueKind::Toggle(kinetic::aero_downforce()),
                        hint: "Speed-scaled negative-Z tire-planting force for high-speed stability".into(),
                        action: RowAction::KineticAeroDownforceToggle,
                    },
                    Row {
                        label: "Instant Super-Brake".into(),
                        value: ValueKind::Toggle(kinetic::super_brake_on()),
                        hint: "Hold Space or S in a vehicle for instant high-grip deceleration".into(),
                        action: RowAction::KineticSuperBrakeToggle,
                    },
                    Row {
                        label: "Benny's Engine Boost Level".into(),
                        value: ValueKind::Step(tier_name.to_owned()),
                        hint: "Stock / Street / Track / Hyper / Warp live powertrain & turbo upgrade".into(),
                        action: RowAction::KineticEngineTierStep,
                    },
                    Row {
                        label: "Benny's Hydraulics Hop".into(),
                        value: ValueKind::Tag("HOP", false),
                        hint: "Lowrider vertical hydraulics jump impulse on grounded vehicle".into(),
                        action: RowAction::KineticHydraulicsHop,
                    },
                    Row {
                        label: "Benny's Hydraulics Slam".into(),
                        value: ValueKind::Tag("SLAM", false),
                        hint: "Stance suspension slam impulse on current vehicle".into(),
                        action: RowAction::KineticHydraulicsSlam,
                    },
                    Row {
                        label: "Benny's Instant Repair & Wash".into(),
                        value: ValueKind::Tag("CLEAN", true),
                        hint: "Zero-damage repair + spotless wash + decal removal on current vehicle".into(),
                        action: RowAction::KineticRepairWash,
                    },
                    Row {
                        label: "Save Current Car to Garage".into(),
                        value: ValueKind::Tag("SAVE", false),
                        hint: format!("1-click save to 16-slot Persistent Garage ({}/16 used)", garage::count()),
                        action: RowAction::GarageSaveCurrent,
                    },
                    Row {
                        label: "Kinetic Hotkeys (F6–F9)".into(),
                        value: ValueKind::Toggle(kinetic::hotkeys_on()),
                        hint: "F6 Yeet • F7 Shockwave • F8 Ground-Slam • F9 Web-Zip (when menus closed)".into(),
                        action: RowAction::KineticHotkeysToggle,
                    },
                    Row {
                        label: "Disable All Kinetic Powers".into(),
                        value: ValueKind::Tag("RESET", false),
                        hint: "Turn off all Kinetic showcase toggles cleanly".into(),
                        action: RowAction::KineticAllOff,
                    },
                ]
            }
            Page::VisualDebug => {
                let capturing = capture::burst_active();
                let dist = rt_ultra::reflection_distance();
                let rough = rt_ultra::roughness_boost();
                let sharp = (postfx_purity::postfx_sharpen() * 100.0).round() as u32;
                let bloom = (postfx_purity::bloom_intensity() * 100.0).round() as u32;
                let sh_res = shadows_ultra::cascade_resolution();
                let sh_label = match sh_res {
                    shadows_ultra::RES_3072 => "3072 (restart)".into(),
                    shadows_ultra::RES_4096 => "4096 (restart)".into(),
                    _ => "Stock 2048".into(),
                };
                let rough_label = if rough <= 0.001 { "Stock".into() } else { format!("+{rough:.2}") };

                let mut out = vec![
                    Row {
                        label: "Trigger F11 12-Frame Burst Capture".into(),
                        value: ValueKind::Tag(if capturing { "CAPTURING" } else { "F11" }, !capturing),
                        hint: "Writes 12 PNGs + jumpiness_heatmap.png + burst.json to D:\\darner-cache\\captures\\".into(),
                        action: RowAction::TriggerBurstCapture,
                    },
                    Row {
                        label: "Last Burst".into(),
                        value: ValueKind::Info(capture::last_burst_summary()),
                        hint: "Most recent F11 forensics burst result".into(),
                        action: RowAction::BurstStatusInfo,
                    },
                    Row {
                        label: "RT Reflection Distance".into(),
                        value: ValueKind::Step(format!("{dist:.0} m")),
                        hint: "Live Beyond-Series-X RT reflection ray distance (50..150 m)".into(),
                        action: RowAction::RtDistanceStep,
                    },
                    Row {
                        label: "RT Reflection Roughness".into(),
                        value: ValueKind::Step(rough_label),
                        hint: "Live RT reflection roughness cutoff boost (stock..+0.50)".into(),
                        action: RowAction::RtRoughnessStep,
                    },
                    Row {
                        label: "Engine Post-FX Sharpen".into(),
                        value: ValueKind::Step(format!("{sharp}%")),
                        hint: "Live engine sharpen scale (0% eliminates FSR/RCAS double-ringing)".into(),
                        action: RowAction::PostFxSharpenStep,
                    },
                    Row {
                        label: "HDR Bloom Intensity".into(),
                        value: ValueKind::Step(format!("{bloom}%")),
                        hint: "Live HDR bloom pyramid scale (0%..150%, auto-exposure untouched)".into(),
                        action: RowAction::BloomStep,
                    },
                    Row {
                        label: "Sun Shadow Cascade Res".into(),
                        value: ValueKind::Step(sh_label),
                        hint: "Beyond-Series-X cascade atlas width (applies on next launch)".into(),
                        action: RowAction::ShadowCascadeStep,
                    },
                ];
                for entry in bisect::entries() {
                    out.push(Row {
                        label: entry.label.to_owned(),
                        value: ValueKind::Toggle(entry.enabled),
                        hint: format!("Live visual bisect switch [{}] — zero restart needed", entry.id),
                        action: RowAction::BisectToggle(entry.id),
                    });
                }
                out
            }
        };

        if !self.search_query.is_empty() && !matches!(self.page, Page::Places | Page::Bookmarks | Page::VehicleSearch | Page::AddonVehicles) {
            let words: Vec<String> = self.search_query.split_whitespace().map(|w| w.to_ascii_lowercase()).collect();
            rows.retain(|r| {
                let lbl = r.label.to_ascii_lowercase();
                let hint = r.hint.to_ascii_lowercase();
                words.iter().all(|w| lbl.contains(w.as_str()) || hint.contains(w.as_str()))
            });
        }
        rows
    }

    fn clamp_selection(&mut self, len: usize) {
        if len == 0 {
            self.selected = 0;
            self.scroll = 0;
            return;
        }
        if self.selected >= len {
            self.selected = len - 1;
        }
        let max_scroll = len.saturating_sub(MAX_VISIBLE_ROWS);
        if self.scroll > max_scroll {
            self.scroll = max_scroll;
        }
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + MAX_VISIBLE_ROWS {
            self.scroll = self.selected + 1 - MAX_VISIBLE_ROWS;
        }
    }

    fn push_page(&mut self, next: Page) {
        self.stack.push(NavEntry { page: self.page, selected: self.selected, scroll: self.scroll });
        self.page = next;
        self.selected = 0;
        self.scroll = 0;
        self.hover = None;
        self.hover_filter = None;
        self.vehicle_filter = VehicleFilter::All;
        self.quit_armed = false;
        self.search_query.clear();
        if matches!(next, Page::AddonVehicles) {
            let _ = addons::reload();
        }
        self.search_active = matches!(next, Page::VehicleSearch);
    }

    fn cycle_vehicle_filter(&mut self, back: bool) -> bool {
        let pills = match self.page {
            Page::VehicleSearch => VehicleFilter::SEARCH_PILLS,
            Page::AddonVehicles => VehicleFilter::ADDON_PILLS,
            _ => return false,
        };
        let cur = pills.iter().position(|&p| p == self.vehicle_filter).unwrap_or(0);
        let next = if back {
            (cur + pills.len() - 1) % pills.len()
        } else {
            (cur + 1) % pills.len()
        };
        self.vehicle_filter = pills[next];
        self.selected = 0;
        self.scroll = 0;
        true
    }

    fn pop_or_close(&mut self) -> bool {
        self.quit_armed = false;
        if self.search_active {
            self.search_active = false;
            return true;
        }
        if !self.search_query.is_empty() {
            self.search_query.clear();
            self.selected = 0;
            self.scroll = 0;
            return true;
        }
        if let Some(prev) = self.stack.pop() {
            self.page = prev.page;
            self.selected = prev.selected;
            self.scroll = prev.scroll;
            self.hover = None;
            true
        } else {
            false
        }
    }

    fn move_sel(&mut self, delta: isize, len: usize) {
        self.quit_armed = false;
        if len == 0 {
            return;
        }
        let cur = self.selected as isize;
        let next = if delta == -1 && cur == 0 {
            (len - 1) as isize
        } else if delta == 1 && cur + 1 >= len as isize {
            0
        } else {
            (cur + delta).clamp(0, (len - 1) as isize)
        };
        self.selected = next as usize;
        self.clamp_selection(len);
    }

    fn activate(&mut self, row: &Row, step_dir: Option<bool>) {
        if !matches!(row.action, RowAction::QuitToDesktop) {
            self.quit_armed = false;
        }
        match &row.action {
            RowAction::Push(page) => {
                if step_dir.is_none() {
                    self.push_page(*page);
                }
            }
            RowAction::TrainerToggle(key) => {
                if let Some(i) = trainer::action_index(key) {
                    let next = !trainer::is_on(i);
                    trainer::set_on(i, next);
                    self.status = format!("{}: {}", row.label, if next { "ON" } else { "OFF" });
                }
            }
            RowAction::TrainerAction(key) => {
                if step_dir.is_none()
                    && let Some(i) = trainer::action_index(key)
                {
                    trainer::fire(i);
                    self.status = format!("Triggered: {}", row.label);
                }
            }
            RowAction::TrainerList(key) => {
                if let Some(i) = trainer::action_index(key) {
                    let back = step_dir.unwrap_or(false);
                    trainer::step_list(i, back);
                    let (names, pick) = trainer::list_names(i);
                    let cur = names.get(pick).map_or("Updated", String::as_str);
                    self.status = format!("{}: {cur}", row.label);
                }
            }
            RowAction::FullArmorHeal => {
                if step_dir.is_none() {
                    if let Some(i) = trainer::action_index("heal") {
                        trainer::fire(i);
                    }
                    ext::request_full_armor();
                    self.status = "Restoring full health, armor & vitals".into();
                }
            }
            RowAction::WantedStep => {
                let back = step_dir.unwrap_or(false);
                let cur = {
                    let t = ext::telemetry();
                    if t.valid { t.wanted } else { self.wanted_pick }
                };
                let next = if step_dir.is_none() {
                    (cur + 1) % 6
                } else if back {
                    cur.saturating_sub(1)
                } else {
                    (cur + 1).min(5)
                };
                self.wanted_pick = next;
                ext::request_wanted_level(next);
                self.status = if next == 0 { "Wanted level cleared".into() } else { format!("Wanted level -> {next} ★") };
            }
            RowAction::SuperRunStep => {
                let back = step_dir.unwrap_or(false);
                let next = if step_dir.is_none() {
                    let cur = ext::super_run();
                    if cur >= 2.99 { 1.0 } else { step_slice_f32(ext::RUN_MULTS, cur, false) }
                } else {
                    step_slice_f32(ext::RUN_MULTS, ext::super_run(), back)
                };
                ext::set_super_run(next);
                self.status = format!("Super Run: {}", format_mult(next));
            }
            RowAction::SuperJumpHeightStep => {
                let back = step_dir.unwrap_or(false);
                let cur = ext::super_jump_height();
                let next = if step_dir.is_none() {
                    if cur >= 39.5 { 0.0 } else { step_slice_f32(ext::JUMP_HEIGHTS, cur, false) }
                } else {
                    step_slice_f32(ext::JUMP_HEIGHTS, cur, back)
                };
                ext::set_super_jump_height(next);
                self.status = format!("Super Jump: {}", format_jump_height(next));
            }
            RowAction::SuperJumpForwardToggle => {
                let next = !ext::super_jump_forward();
                ext::set_super_jump_forward(next);
                self.status = format!("Super Jump Forward: {}", if next { "ON" } else { "OFF" });
            }
            RowAction::ExplosiveLandingToggle => {
                let next = !ext::explosive_landing();
                ext::set_explosive_landing(next);
                self.status = format!("Explosive Landing: {}", if next { "ON" } else { "OFF" });
            }
            RowAction::ProfileTargetStep => {
                let next = 1 - profile::selected_who();
                profile::set_selected_who(next);
                self.status = format!("Editing {}'s Criminal Profile", if next == 0 { "Jason" } else { "Lucia" });
            }
            RowAction::ProfilePresetApply(preset) => {
                if step_dir.is_none() {
                    let who = profile::selected_who();
                    profile::request_preset(who, *preset);
                    self.status = format!("{} -> {}", if who == 0 { "Jason" } else { "Lucia" }, preset.label());
                }
            }
            RowAction::ProfileScoreStep => {
                let who = profile::selected_who();
                let cur = profile::current_slider_score(who);
                let delta = match step_dir {
                    Some(true) => -5.0,
                    Some(false) | None => 5.0,
                };
                let next = profile::clamp_score((cur + delta).round());
                profile::request_score(who, next);
                self.status = format!("{} score -> {next:+.0}", if who == 0 { "Jason" } else { "Lucia" });
            }
            RowAction::ProfileLockToggle => {
                let who = profile::selected_who();
                let next = !profile::is_locked(who);
                profile::set_locked(who, next);
                self.status = format!("No Honor Lock ({}): {}", if who == 0 { "Jason" } else { "Lucia" }, if next { "ON" } else { "OFF" });
            }
            RowAction::RewindRecordingToggle => {
                let next = !rewind::recording();
                rewind::set_recording(next);
                self.status = format!("Rewind Buffer: {}", if next { "ON" } else { "OFF" });
            }
            RowAction::RewindSecs(secs) => {
                if step_dir.is_none() {
                    if rewind::buffered_secs() >= 0.2 {
                        rewind::request_rewind(*secs);
                        self.status = format!("Rewinding {secs}s...");
                    } else {
                        self.status = "Rewind buffer empty — move around first".into();
                    }
                }
            }
            RowAction::SquadRecruit(n) => {
                if step_dir.is_none() {
                    squad::request_recruit(*n);
                    self.status = format!("Recruiting +{n} nearby bodyguard(s)...");
                }
            }
            RowAction::SquadInvincibleToggle => {
                let next = !squad::invincible();
                squad::set_invincible(next);
                self.status = format!("Invincible Squad: {}", if next { "ON" } else { "OFF" });
            }
            RowAction::SquadDismissAll => {
                if step_dir.is_none() {
                    squad::request_dismiss_all();
                    self.status = "Dismissed all bodyguards".into();
                }
            }
            RowAction::EmotePlay { name, hash } => {
                if step_dir.is_none() {
                    ext::request_emote(*hash);
                    self.status = format!("Playing emote: {name}");
                }
            }
            RowAction::EmoteStop => {
                if step_dir.is_none() {
                    ext::request_emote_stop();
                    self.status = "Stopped emote".into();
                }
            }
            RowAction::UndoTeleport => {
                if step_dir.is_none() {
                    if ext::undo_depth() > 0 {
                        ext::request_undo_teleport();
                        self.status = "Undoing last teleport...".into();
                    } else {
                        self.status = "Teleport undo stack is empty".into();
                    }
                }
            }
            RowAction::PlaceTeleport(idx) => {
                if step_dir.is_none()
                    && let Some(p) = places::PRESETS.get(*idx)
                {
                    ext::request_teleport(p.x, p.y, None);
                    self.status = format!("Teleporting -> {}", p.name);
                }
            }
            RowAction::SaveBookmark => {
                if step_dir.is_none() {
                    let tel = ext::telemetry();
                    let name = (!self.search_query.trim().is_empty()).then_some(self.search_query.as_str());
                    let bm = bookmarks::add(name, tel.coords, tel.heading_deg);
                    self.status = format!("Saved bookmark: {} ({:.0}, {:.0})", bm.name, bm.x, bm.y);
                }
            }
            RowAction::BookmarkTeleport(idx) => {
                if step_dir.is_none()
                    && let Some(bm) = bookmarks::list().get(*idx)
                {
                    ext::request_teleport(bm.x, bm.y, Some(bm.z));
                    self.status = format!("Teleporting -> {}", bm.name);
                }
            }
            RowAction::GarageSaveCurrent => {
                if step_dir.is_none() {
                    ext::request_garage_save();
                    self.status = "Persisting current car to trainer_garage.ini...".into();
                }
            }
            RowAction::GarageTpIntoActive => {
                if step_dir.is_none() {
                    ext::request_garage_tp_into();
                    self.status = "Warping into active persisted vehicle...".into();
                }
            }
            RowAction::GarageSummon(idx) => {
                if step_dir.is_none()
                    && let Some(car) = garage::list().get(*idx)
                {
                    ext::request_garage_summon(*idx);
                    self.status = format!("Summoning {} w/ saved mods...", car.name);
                }
            }
            RowAction::VehMaxUpgrade => {
                if step_dir.is_none() {
                    ext::request_veh_max_upgrade();
                    self.status = "Applied Stage 4 + Turbo + Full Armor + Nitrous".into();
                }
            }
            RowAction::VehPaintStep => {
                let n = ext::PAINT_PRESETS.len();
                self.paint_idx = match step_dir {
                    Some(true) => (self.paint_idx + n - 1) % n,
                    Some(false) | None => (self.paint_idx + 1) % n,
                };
                let (name, hash) = ext::PAINT_PRESETS[self.paint_idx];
                ext::request_veh_paint_primary(hash);
                self.status = format!("Paint -> {name}");
            }
            RowAction::VehRainbowToggle => {
                let next = !ext::rainbow_paint();
                ext::set_rainbow_paint(next);
                self.status = format!("Rainbow Paint: {}", if next { "ON" } else { "OFF" });
            }
            RowAction::VehTintStep => {
                let n = ext::TINT_PRESETS.len();
                self.tint_idx = match step_dir {
                    Some(true) => (self.tint_idx + n - 1) % n,
                    Some(false) | None => (self.tint_idx + 1) % n,
                };
                let (name, hash) = ext::TINT_PRESETS[self.tint_idx];
                ext::request_veh_tint(hash);
                self.status = format!("Window Tint -> {name}");
            }
            RowAction::VehRocketBoost => {
                if step_dir.is_none() {
                    ext::request_veh_rocket_boost();
                    self.status = "Rocket Boost engaged!".into();
                }
            }
            RowAction::VehSuperJump => {
                if step_dir.is_none() {
                    ext::request_veh_jump();
                    self.status = "Vehicle Super Jump!".into();
                }
            }
            RowAction::VehDriveOnWaterToggle => {
                let next = !ext::drive_on_water();
                ext::set_drive_on_water(next);
                self.status = format!("Drive on Water: {}", if next { "ON" } else { "OFF" });
            }
            RowAction::VehDoorCmd(cmd, msg) => {
                if step_dir.is_none() {
                    ext::request_veh_door_cmd(*cmd);
                    self.status = (*msg).to_owned();
                }
            }
            RowAction::WarpInToggle => {
                let next = !ext::warp_in_spawn();
                ext::set_warp_in_spawn(next);
                self.status = format!("Auto-Warp Into Spawned: {}", if next { "ON" } else { "OFF" });
            }
            RowAction::SpawnVehicle { name, model, key, .. } => {
                if step_dir.is_none() {
                    trainer::spawn_vehicle(*key);
                    self.status = format!("Spawning {name} ({model})...");
                }
            }
            RowAction::SpawnCustomAddon(model) => {
                if step_dir.is_none() {
                    let key = addons::vehicle_model_key(model);
                    let saved = addons::save_custom(model, None);
                    trainer::spawn_vehicle(key);
                    let label = saved.as_ref().map_or(model.as_str(), |v| v.display.as_str());
                    self.status = format!("Spawning Add-On {label} ({model} • {key:#018x})...");
                }
            }
            RowAction::RescanAddons => {
                if step_dir.is_none() {
                    let found = addons::reload();
                    self.status = format!("Rescanned mods: {} add-on vehicle(s) found", found.len());
                }
            }
            RowAction::GiveAllWeapons => {
                if step_dir.is_none() {
                    ext::request_give_all_weapons();
                    self.status = "Equipping full combat arsenal (usable wheel + max ammo)...".into();
                }
            }
            RowAction::RemoveAllWeapons => {
                if step_dir.is_none() {
                    ext::request_remove_all_weapons();
                    self.status = "Cleared carried weapons & purged locker duplicates".into();
                }
            }
            RowAction::GiveLoadout { name, index } => {
                if step_dir.is_none() {
                    ext::request_give_loadout(*index);
                    self.status = format!("Equipping loadout: {name}");
                }
            }
            RowAction::GiveWeapon { name, id } => {
                if step_dir.is_none() {
                    ext::request_give_and_equip_weapon(*id);
                    self.status = format!("Giving & equipping: {name}");
                }
            }
            RowAction::NoReloadToggle => {
                let next = !ext::no_reload();
                ext::set_no_reload(next);
                self.status = format!("No Reload: {}", if next { "ON" } else { "OFF" });
            }
            RowAction::WeaponsAnywhereToggle => {
                let next = !ext::weapons_anywhere();
                ext::set_weapons_anywhere(next);
                self.status = format!("Weapons Anywhere: {}", if next { "ON" } else { "OFF" });
            }
            RowAction::ExplosiveMeleeToggle => {
                let next = !ext::explosive_melee();
                ext::set_explosive_melee(next);
                self.status = format!("Explosive Melee: {}", if next { "ON" } else { "OFF" });
            }
            RowAction::TimePresetStep => {
                let n = TIME_PRESETS.len();
                if let Some(back) = step_dir {
                    self.time_preset_idx = if back { (self.time_preset_idx + n - 1) % n } else { (self.time_preset_idx + 1) % n };
                }
                let (label, h, m) = TIME_PRESETS[self.time_preset_idx % n];
                ext::request_clock_time(h, m);
                self.status = format!("Clock -> {label}");
            }
            RowAction::FreezeClockToggle => {
                let next = !ext::freeze_clock();
                ext::set_freeze_clock(next);
                self.status = format!("Freeze Clock: {}", if next { "ON" } else { "OFF" });
            }
            RowAction::SlowMoStep => {
                let cur = ext::time_scale();
                let next = match step_dir {
                    Some(back) => step_slice_f32(ext::TIME_SCALES, cur, back),
                    None => if cur <= 0.11 { 1.0 } else { step_slice_f32(ext::TIME_SCALES, cur, false) },
                };
                ext::set_time_scale(next);
                self.status = format!("Bullet-Time -> {}%", (next * 100.0).round() as u32);
            }
            RowAction::GravityStep => {
                let cur = ext::gravity_level();
                let next = match step_dir {
                    Some(true) => cur.saturating_sub(1),
                    Some(false) => (cur + 1).min(3),
                    None => (cur + 1) % 4,
                };
                ext::set_gravity_level(next);
                let name = ext::GRAVITY_PRESETS[usize::from(next)].0;
                self.status = format!("Gravity -> {name}");
            }
            RowAction::TrafficDensityStep => {
                let cur = ext::traffic_density();
                let next = match step_dir {
                    Some(back) => step_slice_f32(ext::DENSITY_STEPS, cur, back),
                    None => if cur >= 1.99 { 0.0 } else { step_slice_f32(ext::DENSITY_STEPS, cur, false) },
                };
                ext::set_traffic_density(next);
                self.status = format!("Traffic Density -> {}%", (next * 100.0).round() as u32);
            }
            RowAction::PedDensityStep => {
                let cur = ext::ped_density();
                let next = match step_dir {
                    Some(back) => step_slice_f32(ext::DENSITY_STEPS, cur, back),
                    None => if cur >= 1.99 { 0.0 } else { step_slice_f32(ext::DENSITY_STEPS, cur, false) },
                };
                ext::set_ped_density(next);
                self.status = format!("Ped Density -> {}%", (next * 100.0).round() as u32);
            }
            RowAction::CopRadarToggle => {
                let next = !ext::cop_radar();
                ext::set_cop_radar(next);
                self.status = format!("Cop Proximity Radar: {}", if next { "ON" } else { "OFF" });
            }
            RowAction::ClearAreaNow => {
                if step_dir.is_none() {
                    ext::request_clear_area(80.0);
                    self.status = "Cleared area (80 m radius)".into();
                }
            }
            RowAction::QuitToDesktop => {
                if step_dir.is_none() {
                    if self.quit_armed {
                        ext::quit_to_desktop();
                    } else {
                        self.quit_armed = true;
                        self.status = "Press Enter / Click again to quit cleanly to desktop".into();
                    }
                }
            }
            RowAction::TriggerBurstCapture => {
                if step_dir.is_none() {
                    if capture::trigger_burst() {
                        self.status = "F11: Capturing 12-frame burst...".into();
                    } else {
                        self.status = "F11: Burst capture already running".into();
                    }
                }
            }
            RowAction::BurstStatusInfo => {
                self.status = capture::last_burst_summary();
            }
            RowAction::RtDistanceStep => {
                let cur = rt_ultra::reflection_distance();
                let next = match step_dir {
                    Some(true) => (cur - 10.0).max(rt_ultra::MIN_DISTANCE),
                    Some(false) => (cur + 10.0).min(rt_ultra::MAX_DISTANCE),
                    None => if cur >= rt_ultra::MAX_DISTANCE - 0.5 { rt_ultra::STOCK_DISTANCE } else { (cur + 10.0).min(rt_ultra::MAX_DISTANCE) },
                };
                rt_ultra::set_reflection_distance(next);
                self.status = format!("RT Reflection Distance -> {next:.0} m");
            }
            RowAction::RtRoughnessStep => {
                const STEPS: &[f32] = &[0.0, 0.10, 0.20, 0.30, 0.40, 0.50];
                let cur = rt_ultra::roughness_boost();
                let next = match step_dir {
                    Some(back) => step_slice_f32(STEPS, cur, back),
                    None => if cur >= 0.49 { 0.0 } else { step_slice_f32(STEPS, cur, false) },
                };
                rt_ultra::set_roughness_boost(next);
                self.status = if next <= 0.001 { "RT Roughness -> Stock".into() } else { format!("RT Roughness -> +{next:.2}") };
            }
            RowAction::PostFxSharpenStep => {
                const STEPS: &[f32] = &[0.0, 0.25, 0.50, 0.75, 1.0, 1.25, 1.50, 1.75, 2.0];
                let cur = postfx_purity::postfx_sharpen();
                let next = match step_dir {
                    Some(back) => step_slice_f32(STEPS, cur, back),
                    None => if cur >= 1.99 { 0.0 } else { step_slice_f32(STEPS, cur, false) },
                };
                postfx_purity::set_postfx_sharpen(next);
                self.status = format!("Engine Sharpen -> {}%", (next * 100.0).round() as u32);
            }
            RowAction::BloomStep => {
                const STEPS: &[f32] = &[0.0, 0.25, 0.50, 0.75, 1.0, 1.25, 1.50];
                let cur = postfx_purity::bloom_intensity();
                let next = match step_dir {
                    Some(back) => step_slice_f32(STEPS, cur, back),
                    None => if cur >= 1.49 { 0.0 } else { step_slice_f32(STEPS, cur, false) },
                };
                postfx_purity::set_bloom_intensity(next);
                self.status = format!("HDR Bloom -> {}%", (next * 100.0).round() as u32);
            }
            RowAction::ShadowCascadeStep => {
                const STEPS: &[u32] = &[shadows_ultra::STOCK, shadows_ultra::RES_3072, shadows_ultra::RES_4096];
                let cur = shadows_ultra::cascade_resolution();
                let idx = STEPS.iter().position(|&v| v == cur).unwrap_or(0);
                let next = match step_dir {
                    Some(true) => STEPS[idx.saturating_sub(1)],
                    Some(false) => STEPS[(idx + 1).min(STEPS.len() - 1)],
                    None => STEPS[(idx + 1) % STEPS.len()],
                };
                shadows_ultra::set_cascade_resolution(next);
                self.status = format!("Shadow Cascade -> {} (next launch)", if next == 0 { 2048 } else { next });
            }
            RowAction::BisectToggle(id) => {
                if let Some(next) = bisect::toggle(id) {
                    self.status = format!("Bisect {}: {}", row.label, if next { "ON" } else { "OFF" });
                }
            }
            RowAction::KineticVortexToggle => {
                let next = !kinetic::vortex_on();
                kinetic::set_vortex_on(next);
                self.status = format!("Orbital Vortex: {}", if next { "ON (scanning nearby vehicles)" } else { "OFF" });
            }
            RowAction::KineticYeet => {
                if step_dir.is_none() {
                    kinetic::request_yeet();
                    self.status = "Mach-1 Kinetic Yeet fired (110 m/s)!".into();
                }
            }
            RowAction::KineticShockwave => {
                if step_dir.is_none() {
                    kinetic::request_shockwave();
                    self.status = "360° Force Shockwave fired (40 m)!".into();
                }
            }
            RowAction::KineticZeroGToggle => {
                let next = !kinetic::zero_g_bubble();
                kinetic::set_zero_g_bubble(next);
                self.status = format!("Zero-G Gravity Bubble: {}", if next { "ON" } else { "OFF" });
            }
            RowAction::KineticMark85Toggle => {
                let next = !kinetic::mark85_flight();
                kinetic::set_mark85_flight(next);
                self.status = format!("Mark-85 Flight: {}", if next { "ON (WASD + Space/Ctrl + Shift)" } else { "OFF" });
            }
            RowAction::KineticGroundSlam => {
                if step_dir.is_none() {
                    kinetic::request_ground_slam();
                    self.status = "Superhero Ground-Slam engaged!".into();
                }
            }
            RowAction::KineticWebSwingToggle => {
                let next = !kinetic::web_swing_on();
                kinetic::set_web_swing_on(next);
                self.status = format!("Spider-Man Web-Swing: {}", if next { "ON (Hold Space or E)" } else { "OFF" });
            }
            RowAction::KineticWebZip => {
                if step_dir.is_none() {
                    kinetic::request_web_zip();
                    self.status = "Web-Zip Dash launched!".into();
                }
            }
            RowAction::KineticUltraNitroToggle => {
                let next = !kinetic::ultra_nitro_on();
                kinetic::set_ultra_nitro_on(next);
                self.status = format!("Ultra Nitro: {}", if next { "ON (Hold LShift in vehicle)" } else { "OFF" });
            }
            RowAction::KineticNitroMultStep => {
                let cur = kinetic::nitro_mult();
                let next = match step_dir {
                    Some(back) => step_slice_f32(kinetic::NITRO_MULTS, cur, back),
                    None => if cur >= 3.45 { 1.5 } else { step_slice_f32(kinetic::NITRO_MULTS, cur, false) },
                };
                kinetic::set_nitro_mult(next);
                self.status = format!("Ultra Nitro Multiplier -> {next:.1}x");
            }
            RowAction::KineticAeroDownforceToggle => {
                let next = !kinetic::aero_downforce();
                kinetic::set_aero_downforce(next);
                self.status = format!("Aero Downforce Lock: {}", if next { "ON" } else { "OFF" });
            }
            RowAction::KineticSuperBrakeToggle => {
                let next = !kinetic::super_brake_on();
                kinetic::set_super_brake_on(next);
                self.status = format!("Instant Super-Brake: {}", if next { "ON (Space/S)" } else { "OFF" });
            }
            RowAction::KineticEngineTierStep => {
                let n = kinetic::ENGINE_TIERS.len();
                let cur = usize::from(kinetic::engine_tier());
                let next = match step_dir {
                    Some(true) => cur.saturating_sub(1),
                    Some(false) => (cur + 1).min(n - 1),
                    None => (cur + 1) % n,
                };
                kinetic::set_engine_tier(next as u8);
                self.status = format!("Benny's Engine Boost -> {}", kinetic::ENGINE_TIERS[next].0);
            }
            RowAction::KineticHydraulicsHop => {
                if step_dir.is_none() {
                    kinetic::request_hydraulics_hop();
                    self.status = "Benny's Hydraulics Hop!".into();
                }
            }
            RowAction::KineticHydraulicsSlam => {
                if step_dir.is_none() {
                    kinetic::request_hydraulics_slam();
                    self.status = "Benny's Hydraulics Slam!".into();
                }
            }
            RowAction::KineticRepairWash => {
                if step_dir.is_none() {
                    kinetic::request_repair_wash();
                    self.status = "Vehicle repaired & washed spotless!".into();
                }
            }
            RowAction::KineticHotkeysToggle => {
                let next = !kinetic::hotkeys_on();
                kinetic::set_hotkeys_on(next);
                self.status = format!("Kinetic Hotkeys (F6–F9): {}", if next { "ON" } else { "OFF" });
            }
            RowAction::KineticAllOff => {
                if step_dir.is_none() {
                    kinetic::reset_all_toggles();
                    self.status = "All Solstice Kinetic powers turned OFF".into();
                }
            }
        }
    }

    fn delete_selected(&mut self, rows: &[Row]) -> bool {
        if let Some(row) = rows.get(self.selected) {
            match row.action {
                RowAction::BookmarkTeleport(bm_idx) => {
                    if let Some(removed) = bookmarks::remove(bm_idx) {
                        self.status = format!("Deleted bookmark: {}", removed.name);
                        let new_len = self.build_rows().len();
                        self.clamp_selection(new_len);
                        return true;
                    }
                }
                RowAction::GarageSummon(slot_idx) => {
                    if let Some(removed) = garage::delete(slot_idx) {
                        self.status = format!("Deleted garage slot: {}", removed.name);
                        let new_len = self.build_rows().len();
                        self.clamp_selection(new_len);
                        return true;
                    }
                }
                RowAction::SpawnVehicle { ref model, ref name, is_addon: true, .. } => {
                    let model = model.clone();
                    let name = name.clone();
                    if addons::remove_custom(&model) {
                        self.status = format!("Removed add-on entry: {name} ({model})");
                        let new_len = self.build_rows().len();
                        self.clamp_selection(new_len);
                        return true;
                    }
                }
                _ => {}
            }
        }
        false
    }
}

// --- Public Input Handlers ---

pub(crate) fn on_key_down(vk: u8, repeat: bool) -> bool {
    if !is_open() {
        return false;
    }
    const VK_BACK: u8 = 0x08;
    const VK_RETURN: u8 = 0x0D;
    const VK_ESCAPE: u8 = 0x1B;
    const VK_PRIOR: u8 = 0x21;
    const VK_NEXT: u8 = 0x22;
    const VK_LEFT: u8 = 0x25;
    const VK_UP: u8 = 0x26;
    const VK_RIGHT: u8 = 0x27;
    const VK_DOWN: u8 = 0x28;
    const VK_DELETE: u8 = 0x2E;
    const VK_NUMPAD0: u8 = 0x60;
    const VK_NUMPAD2: u8 = 0x62;
    const VK_NUMPAD4: u8 = 0x64;
    const VK_NUMPAD5: u8 = 0x65;
    const VK_NUMPAD6: u8 = 0x66;
    const VK_NUMPAD8: u8 = 0x68;
    const VK_DIVIDE: u8 = 0x6F;
    const VK_OEM_2: u8 = 0xBF;

    let mut should_close = false;
    let changed = with_ui(|u| {
        let rows = u.build_rows();
        u.clamp_selection(rows.len());

        if u.search_active {
            match vk {
                VK_ESCAPE => {
                    u.search_active = false;
                    return true;
                }
                VK_BACK => {
                    u.search_query.pop();
                    u.selected = 0;
                    u.scroll = 0;
                    return true;
                }
                VK_UP => {
                    u.move_sel(-1, rows.len());
                    return true;
                }
                VK_DOWN => {
                    u.move_sel(1, rows.len());
                    return true;
                }
                VK_PRIOR => {
                    u.move_sel(-(MAX_VISIBLE_ROWS as isize / 2), rows.len());
                    return true;
                }
                VK_NEXT => {
                    u.move_sel(MAX_VISIBLE_ROWS as isize / 2, rows.len());
                    return true;
                }
                VK_RETURN if !repeat => {
                    if let Some(row) = rows.get(u.selected).cloned() {
                        u.search_active = false;
                        u.activate(&row, None);
                        return true;
                    }
                    return false;
                }
                _ => return false,
            }
        }

        match vk {
            VK_UP | VK_NUMPAD8 => {
                u.move_sel(-1, rows.len());
                true
            }
            VK_DOWN | VK_NUMPAD2 => {
                u.move_sel(1, rows.len());
                true
            }
            VK_PRIOR => {
                u.move_sel(-(MAX_VISIBLE_ROWS as isize / 2), rows.len());
                true
            }
            VK_NEXT => {
                u.move_sel(MAX_VISIBLE_ROWS as isize / 2, rows.len());
                true
            }
            VK_LEFT | VK_NUMPAD4 => {
                if let Some(row) = rows.get(u.selected).cloned() {
                    u.activate(&row, Some(true));
                    true
                } else {
                    false
                }
            }
            VK_RIGHT | VK_NUMPAD6 => {
                if let Some(row) = rows.get(u.selected).cloned() {
                    u.activate(&row, Some(false));
                    true
                } else {
                    false
                }
            }
            VK_RETURN | VK_NUMPAD5 if !repeat => {
                if let Some(row) = rows.get(u.selected).cloned() {
                    u.activate(&row, None);
                    true
                } else {
                    false
                }
            }
            VK_BACK | VK_ESCAPE | VK_NUMPAD0 if !repeat => {
                if !u.pop_or_close() {
                    should_close = true;
                }
                true
            }
            VK_DELETE if !repeat => u.delete_selected(&rows),
            0x50 /* VK_P */ if !repeat => {
                if let Some(preview) = selected_vehicle_preview(&rows, u.selected) {
                    match addons::snap_live_thumb(&preview.model, &preview.display) {
                        Ok(()) => {
                            u.status = format!("Snapping live car photo -> {}.png...", preview.model);
                        }
                        Err(why) => {
                            u.status = format!("Photo snap failed: {why}");
                        }
                    }
                    true
                } else {
                    false
                }
            }
            VK_OEM_2 | VK_DIVIDE if !repeat => {
                u.search_active = true;
                true
            }
            0x09 /* VK_TAB */ if !repeat => u.cycle_vehicle_filter(false),
            _ => false,
        }
    });

    if should_close {
        close();
        return true;
    }
    if changed {
        bump();
    }
    changed
}

pub(crate) fn on_char(ch: char) -> bool {
    if !is_open() {
        return false;
    }
    let changed = with_ui(|u| {
        if !u.search_active {
            if ch == '/' {
                u.search_active = true;
                return true;
            }
            return false;
        }
        if ch == '/' && u.search_query.is_empty() {
            return false;
        }
        if (ch.is_ascii_graphic() || ch == ' ') && u.search_query.len() < 40 {
            u.search_query.push(ch);
            u.selected = 0;
            u.scroll = 0;
            return true;
        }
        false
    });
    if changed {
        bump();
    }
    changed
}

fn to_picture(mx: i32, my: i32, client: (i32, i32), picture: [u32; 2]) -> (i32, i32) {
    if client.0 <= 0 || client.1 <= 0 || picture[0] == 0 || picture[1] == 0 {
        return (mx, my);
    }
    let px = (i64::from(mx) * i64::from(picture[0]) / i64::from(client.0)) as i32;
    let py = (i64::from(my) * i64::from(picture[1]) / i64::from(client.1)) as i32;
    (px, py)
}

pub(crate) fn on_mouse_move(mx: i32, my: i32, client: (i32, i32), picture: [u32; 2]) {
    if !is_open() {
        return;
    }
    let (px, py) = to_picture(mx, my, client, picture);
    let changed = with_ui(|u| {
        let next_filter = u.layout.filter_pills.iter().find(|(_, r)| r.contains(px, py)).map(|&(f, _)| f);
        let next_row = u.layout.rows.iter().find(|(_, r, _)| r.contains(px, py)).map(|&(idx, _, _)| idx);
        let mut diff = false;
        if next_filter != u.hover_filter {
            u.hover_filter = next_filter;
            diff = true;
        }
        if next_row != u.hover {
            u.hover = next_row;
            if let Some(idx) = next_row {
                u.selected = idx;
            }
            diff = true;
        }
        diff
    });
    if changed {
        bump();
    }
}

pub(crate) fn on_mouse_left(mx: i32, my: i32, client: (i32, i32), picture: [u32; 2]) {
    if !is_open() {
        return;
    }
    let (px, py) = to_picture(mx, my, client, picture);
    let mut should_close = false;
    let changed = with_ui(|u| {
        if u.layout.header_back.contains(px, py) {
            if !u.pop_or_close() {
                should_close = true;
            }
            return true;
        }
        if let Some(sb) = u.layout.search_box
            && sb.contains(px, py)
        {
            u.search_active = true;
            return true;
        }
        if let Some(&(filter, _)) = u.layout.filter_pills.iter().find(|(_, r)| r.contains(px, py)) {
            u.search_active = false;
            if u.vehicle_filter != filter {
                u.vehicle_filter = filter;
                u.selected = 0;
                u.scroll = 0;
            }
            return true;
        }
        if let Some(&(idx, rect, val_mid_x)) = u.layout.rows.iter().find(|(_, r, _)| r.contains(px, py)) {
            u.search_active = false;
            u.selected = idx;
            let rows = u.build_rows();
            if let Some(row) = rows.get(idx).cloned() {
                let step_dir = match row.value {
                    ValueKind::Step(_) if px >= val_mid_x - (rect.x1 - val_mid_x) => Some(px < val_mid_x),
                    _ => None,
                };
                u.activate(&row, step_dir);
                return true;
            }
        }
        false
    });
    if should_close {
        close();
    } else if changed {
        bump();
    }
}

pub(crate) fn on_mouse_right() {
    if !is_open() {
        return;
    }
    let mut should_close = false;
    with_ui(|u| {
        if !u.pop_or_close() {
            should_close = true;
        }
    });
    if should_close {
        close();
    } else {
        bump();
    }
}

pub(crate) fn on_mouse_wheel(delta: i32) {
    if !is_open() || delta == 0 {
        return;
    }
    let step: isize = if delta > 0 { -1 } else { 1 };
    let changed = with_ui(|u| {
        let len = u.build_rows().len();
        if len == 0 {
            return false;
        }
        let next = (u.selected as isize + step).clamp(0, (len - 1) as isize) as usize;
        if next != u.selected {
            u.selected = next;
            u.clamp_selection(len);
            true
        } else {
            false
        }
    });
    if changed {
        bump();
    }
}

// --- Pure-Rust 2027 Solstice Obsidian Pro `dfont::Canvas` -> Premultiplied BGRA `Pane` Renderer ---

fn pool_accent(count: usize) -> Rgb {
    if count >= ADDON_POOL_LIMIT.saturating_sub(1) {
        sol::CORAL
    } else if count >= 17 {
        sol::AMBER
    } else {
        sol::MINT
    }
}

fn tag_style(tag: &str, hi: bool) -> (Rgb, f32, f32) {
    match tag {
        "VICERPF" => (sol::GOLD, 0.16, 0.44),
        "ADD-ON" | "YFT" | "META" | "OPENSIX" => (sol::ICE, 0.14, 0.36),
        "NATIVE" => (sol::LABEL, 0.08, 0.18),
        "CONFIRM" | "CLEAR" | "RESET" | "QUIT" if hi => (sol::CORAL, 0.16, 0.40),
        _ if hi => (sol::GOLD, 0.14, 0.36),
        _ => (sol::LABEL, 0.09, 0.20),
    }
}

pub(crate) fn paint(output: [u32; 2], fps: Option<f32>) -> Option<Pane> {
    if !is_open() || output[0] < 320 || output[1] < 240 {
        return None;
    }
    let pct = ui_scale(output[1]);
    let margin = s(18, pct);
    let pad_x = s(14, pct);
    let header_h = s(44, pct);
    let row_h = s(30, pct);
    let status_h = s(24, pct);
    let footer_h = s(44, pct);
    let div_h = border(pct);
    let width = s(396, pct).min(output[0].saturating_sub(margin * 2)).max(280);
    let now = Instant::now();

    let (title, is_root, show_search, search_active, search_query, rows, selected, hover, hover_filter, vehicle_filter, scroll, status, page) = with_ui(|u| {
        let rows = u.build_rows();
        u.clamp_selection(rows.len());
        (
            u.page.title(),
            u.stack.is_empty(),
            u.page.shows_search_bar() || u.search_active || !u.search_query.is_empty(),
            u.search_active,
            u.search_query.clone(),
            rows,
            u.selected,
            u.hover,
            u.hover_filter,
            u.vehicle_filter,
            u.scroll,
            u.status.clone(),
            u.page,
        )
    });

    let show_pool_bar = matches!(page, Page::AddonVehicles | Page::VehicleSearch);
    let filter_pills_slice: &[VehicleFilter] = match page {
        Page::VehicleSearch => VehicleFilter::SEARCH_PILLS,
        Page::AddonVehicles => VehicleFilter::ADDON_PILLS,
        _ => &[],
    };
    let search_h = if show_search { s(34, pct) } else { 0 };
    let pool_bar_h = if show_pool_bar { s(26, pct) } else { 0 };
    let pills_h = if !filter_pills_slice.is_empty() { s(28, pct) } else { 0 };
    let vis_count = rows.len().clamp(1, MAX_VISIBLE_ROWS);
    let list_h = (vis_count as u32) * row_h + s(8, pct);
    let total_h = (header_h + pool_bar_h + search_h + pills_h + div_h + list_h + div_h + status_h + div_h + footer_h)
        .min(output[1].saturating_sub(margin * 2));

    let at = [margin, margin];
    let mut canvas = Canvas::new(width, total_h)?;
    canvas.clear(sol::BG);

    let f_title = Face::ui(text_px(16, pct), true);
    let f_row = Face::ui(text_px(14, pct), false);
    let f_row_b = Face::ui(text_px(14, pct), true);
    let f_val = Face::mono(text_px(12, pct), true);
    let f_pill = Face::mono(text_px(11, pct), true);
    let f_small = Face::mono(text_px(11, pct), false);
    let f_hint = Face::ui(text_px(12, pct), false);

    // Header surface + subtle 1px top specular accent hairline (Obsidian Pro)
    canvas.shade((0.0, 0.0, width as f32, header_h as f32), sol::SURFACE, sol::BG, 0.88, 0.20);
    canvas.top_specular(1.0, s(12, pct) as f32, (width - s(12, pct)) as f32, sol::GOLD);

    let header_title = if is_root { title } else { format!("‹ {title}") };
    let count_badge = if rows.is_empty() {
        "0 / 0".to_owned()
    } else {
        format!("{} / {}", selected + 1, rows.len())
    };
    let title_mid = (header_h / 2) as i32;
    let emblem_shift = if is_root {
        let er = (s(9, pct) as f32).max(6.5);
        canvas.draw_solstice_emblem((pad_x as f32) + er * 1.15, title_mid as f32, er);
        (er * 2.7).round() as i32
    } else {
        0
    };
    let count_w = canvas.text_width(&count_badge, f_pill) + s(12, pct) as i32;
    let pill_x0 = (width - pad_x) as i32 - count_w;
    canvas.pill(
        (pill_x0 as f32, (title_mid - s(9, pct) as i32) as f32, (width - pad_x) as f32, (title_mid + s(9, pct) as i32) as f32),
        s(5, pct) as f32,
        sol::HOVER,
        0.95,
        sol::WHITE,
        0.10,
    );
    canvas.text_mid((width - pad_x) as i32 - s(6, pct) as i32, title_mid, &count_badge, f_pill, sol::GOLD, true);

    let title_room = pill_x0 - (pad_x as i32 + emblem_shift) - s(10, pct) as i32;
    let fitted_title = canvas.fitted(&header_title, f_title, title_room.max(40)).to_owned();
    canvas.text_mid(pad_x as i32 + emblem_shift, title_mid, &fitted_title, f_title, sol::TEXT, false);

    let mut hit = LayoutHit {
        header_back: HitRect {
            x0: at[0] as i32,
            y0: at[1] as i32,
            x1: (at[0] + width) as i32,
            y1: (at[1] + header_h) as i32,
        },
        search_box: None,
        filter_pills: Vec::new(),
        rows: Vec::with_capacity(vis_count),
    };

    let mut y = header_h;

    // Live Add-On Pool N / 23 + VICERPF capacity bar on Vehicle Showroom / Add-On pages
    if show_pool_bar {
        let (addon_n, vicerpf_n) = addon_pool_stats();
        let p_col = pool_accent(addon_n);
        let mid_py = (y + pool_bar_h / 2) as i32;
        let pool_txt = format!("ADD-ON POOL  {addon_n} / {ADDON_POOL_LIMIT}");
        let pw = canvas.text_width(&pool_txt, f_pill) + s(14, pct) as i32;
        let px0 = pad_x as f32;
        let py0 = (y + s(3, pct)) as f32;
        let py1 = (y + pool_bar_h - s(3, pct)) as f32;
        canvas.pill((px0, py0, px0 + pw as f32, py1), s(5, pct) as f32, p_col, 0.12, p_col, 0.34);
        canvas.text_mid(pad_x as i32 + s(7, pct) as i32, mid_py, &pool_txt, f_pill, p_col, false);

        // Right-side VICERPF status badge
        let src_txt = if vicerpf_n > 0 {
            format!("VICERPF · {vicerpf_n}")
        } else {
            "VICERPF READY".to_owned()
        };
        let src_col = if vicerpf_n > 0 { sol::GOLD } else { sol::ICE };
        let sw = canvas.text_width(&src_txt, f_pill) + s(12, pct) as i32;
        let sx1 = (width - pad_x) as f32;
        let sx0 = sx1 - sw as f32;
        canvas.pill((sx0, py0, sx1, py1), s(5, pct) as f32, src_col, 0.13, src_col, 0.36);
        canvas.text_mid(sx1 as i32 - s(6, pct) as i32, mid_py, &src_txt, f_pill, src_col, true);

        // Miniature inline pool utilization track between badges when room allows
        let track_x0 = px0 + pw as f32 + s(8, pct) as f32;
        let track_x1 = sx0 - s(8, pct) as f32;
        if track_x1 - track_x0 >= s(24, pct) as f32 {
            let ty0 = mid_py as f32 - 2.0;
            let ty1 = mid_py as f32 + 2.0;
            canvas.round_rect((track_x0, ty0, track_x1, ty1), 2.0, sol::WHITE, sol::WHITE, 0.08, None);
            let frac = (addon_n as f32 / ADDON_POOL_LIMIT as f32).clamp(0.0, 1.0);
            if frac > 0.0 {
                let fill_x1 = track_x0 + ((track_x1 - track_x0) * frac).max(4.0);
                canvas.round_rect((track_x0, ty0, fill_x1.min(track_x1), ty1), 2.0, p_col, p_col, 0.92, None);
            }
        }
        y += pool_bar_h;
    }

    // Optional live search input pill
    if show_search {
        let bx0 = pad_x as f32;
        let by0 = (y + s(3, pct)) as f32;
        let bx1 = (width - pad_x) as f32;
        let by1 = (y + search_h - s(4, pct)) as f32;
        canvas.pill(
            (bx0, by0, bx1, by1),
            s(7, pct) as f32,
            if search_active { sol::HOVER } else { sol::SURFACE },
            1.0,
            if search_active { sol::GOLD } else { sol::WHITE },
            if search_active { 0.65 } else { 0.09 },
        );
        let prompt = if search_active {
            format!("/ {search_query}|")
        } else if search_query.is_empty() {
            "/ Filter models or type add-on ID...".to_owned()
        } else {
            format!("/ {search_query}")
        };
        let prompt_col = if search_active || !search_query.is_empty() { sol::TEXT } else { sol::MUTED };
        let fitted = canvas.fitted(&prompt, f_small, (bx1 - bx0) as i32 - s(16, pct) as i32).to_owned();
        canvas.text_mid(bx0 as i32 + s(9, pct) as i32, ((by0 + by1) * 0.5) as i32, &fitted, f_small, prompt_col, false);
        hit.search_box = Some(HitRect {
            x0: at[0] as i32 + bx0 as i32,
            y0: at[1] as i32 + by0 as i32,
            x1: at[0] as i32 + bx1 as i32,
            y1: at[1] as i32 + by1 as i32,
        });
        y += search_h;
    }

    // Clickable Category Filter Pills strip (Vehicle Search / Add-On Garage)
    if !filter_pills_slice.is_empty() {
        let mut cx = pad_x as f32;
        let py0 = (y + s(3, pct)) as f32;
        let py1 = (y + pills_h - s(4, pct)) as f32;
        let mid_py = ((py0 + py1) * 0.5) as i32;
        let gap = s(5, pct) as f32;
        let max_x = (width - pad_x) as f32;
        for &flt in filter_pills_slice {
            let lbl = flt.label();
            let pw = canvas.text_width(lbl, f_pill) as f32 + s(12, pct) as f32;
            if cx + pw > max_x + 1.0 {
                break;
            }
            let active = vehicle_filter == flt;
            let hovered = hover_filter == Some(flt);
            if active {
                canvas.round_rect((cx, py0, cx + pw, py1), s(5, pct) as f32, sol::GOLD, sol::GOLD, 1.0, None);
            } else {
                canvas.pill(
                    (cx, py0, cx + pw, py1),
                    s(5, pct) as f32,
                    if hovered { sol::HOVER } else { sol::SURFACE },
                    0.95,
                    sol::WHITE,
                    if hovered { 0.16 } else { 0.08 },
                );
            }
            let ink = if active { sol::BG } else if hovered { sol::TEXT } else { sol::LABEL };
            canvas.text_mid((cx + s(6, pct) as f32) as i32, mid_py, lbl, f_pill, ink, false);
            hit.filter_pills.push((
                flt,
                HitRect {
                    x0: at[0] as i32 + cx as i32,
                    y0: at[1] as i32 + py0 as i32,
                    x1: at[0] as i32 + (cx + pw) as i32,
                    y1: at[1] as i32 + py1 as i32,
                },
            ));
            cx += pw + gap;
        }
        y += pills_h;
    }

    canvas.shade((pad_x as f32, y as f32, (width - pad_x) as f32, (y + div_h) as f32), sol::WHITE, sol::WHITE, 0.07, 0.07);
    y += div_h + s(4, pct);

    // Visible rows with critically-damped active-row highlight travel
    let scrollbar_w = if rows.len() > MAX_VISIBLE_ROWS { s(7, pct) } else { 0 };
    let right_edge = (width - pad_x - scrollbar_w) as i32;
    if rows.is_empty() {
        {
            let mut mg = MOTION.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(m) = mg.as_mut() {
                m.row_active = false;
            }
        }
        canvas.text_mid(pad_x as i32, (y + row_h / 2) as i32, "No matching items", f_row, sol::MUTED, false);
    } else {
        let end = (scroll + MAX_VISIBLE_ROWS).min(rows.len());
        // Smoothly glide the Obsidian Pro highlight pill to the selected row slot.
        let target_ry = (selected >= scroll && selected < end).then(|| y as f32 + (selected - scroll) as f32 * row_h as f32);
        let glide_ry = {
            let mut mg = MOTION.lock().unwrap_or_else(PoisonError::into_inner);
            let m = mg.get_or_insert_with(TrainerMotion::default);
            let jumped = m.last_page != Some(page) || m.last_scroll != scroll || m.last_rows_len != rows.len();
            m.last_page = Some(page);
            m.last_scroll = scroll;
            m.last_rows_len = rows.len();
            match target_ry {
                Some(ty) => {
                    if jumped || !m.row_active {
                        m.row_y.snap(ty, now);
                    } else {
                        m.row_y.retarget(ty, now);
                    }
                    m.row_active = true;
                    Some(m.row_y.step(now))
                }
                None => {
                    m.row_active = false;
                    None
                }
            }
        };
        if let Some(gy) = glide_ry {
            let hx0 = s(8, pct) as f32;
            let hx1 = (width - scrollbar_w - s(8, pct)) as f32;
            canvas.pill((hx0, gy + 1.5, hx1, gy + row_h as f32 - 1.5), s(6, pct) as f32, sol::HOVER, 0.96, sol::WHITE, 0.11);
            canvas.round_rect(
                (hx0 + 1.0, gy + s(6, pct) as f32, hx0 + 3.5, gy + row_h as f32 - s(6, pct) as f32),
                1.25,
                sol::GOLD,
                sol::GOLD,
                0.96,
                None,
            );
        }

        for (slot, row_idx) in (scroll..end).enumerate() {
            let ry = y + (slot as u32) * row_h;
            let row = &rows[row_idx];
            let is_sel = row_idx == selected;
            let is_hov = hover == Some(row_idx);

            if !is_sel && is_hov {
                canvas.pill(
                    (s(8, pct) as f32, ry as f32 + 1.5, (width - scrollbar_w - s(8, pct)) as f32, (ry + row_h) as f32 - 1.5),
                    s(6, pct) as f32,
                    sol::WHITE,
                    0.04,
                    sol::WHITE,
                    0.06,
                );
            }

            let mid_y = (ry + row_h / 2) as i32;
            let max_val_w = (width as i32 * 46) / 100;
            let val_w = match &row.value {
                ValueKind::None => 0,
                ValueKind::Toggle(on) => {
                    let word = if *on { "ON" } else { "OFF" };
                    let pw = canvas.text_width(word, f_pill) + s(14, pct) as i32;
                    let px0 = (right_edge - pw) as f32;
                    let py0 = (mid_y - s(9, pct) as i32) as f32;
                    let py1 = (mid_y + s(9, pct) as i32) as f32;
                    if *on {
                        canvas.pill((px0, py0, right_edge as f32, py1), s(5, pct) as f32, sol::MINT, 0.15, sol::MINT, 0.38);
                        canvas.text_mid(right_edge - s(7, pct) as i32, mid_y, word, f_pill, sol::MINT, true);
                    } else {
                        canvas.pill((px0, py0, right_edge as f32, py1), s(5, pct) as f32, sol::SURFACE, 0.9, sol::WHITE, 0.08);
                        canvas.text_mid(right_edge - s(7, pct) as i32, mid_y, word, f_pill, sol::MUTED, true);
                    }
                    pw
                }
                ValueKind::Tag(tag, hi) => {
                    let fitted_tag = canvas.fitted(tag, f_pill, max_val_w).to_owned();
                    let pw = canvas.text_width(&fitted_tag, f_pill) + s(12, pct) as i32;
                    let px0 = (right_edge - pw) as f32;
                    let py0 = (mid_y - s(9, pct) as i32) as f32;
                    let py1 = (mid_y + s(9, pct) as i32) as f32;
                    let (col, fill_a, stroke_a) = tag_style(tag, *hi);
                    canvas.pill((px0, py0, right_edge as f32, py1), s(5, pct) as f32, col, fill_a, col, stroke_a);
                    canvas.text_mid(right_edge - s(6, pct) as i32, mid_y, &fitted_tag, f_pill, col, true);
                    pw
                }
                ValueKind::Submenu(Some(extra)) => {
                    let text = format!("{extra} ›");
                    let fitted = canvas.fitted(&text, f_val, max_val_w).to_owned();
                    let w_txt = canvas.text_width(&fitted, f_val);
                    canvas.text_mid(right_edge, mid_y, &fitted, f_val, if is_sel { sol::GOLD } else { sol::ICE }, true);
                    w_txt
                }
                ValueKind::Submenu(None) => {
                    let w_txt = canvas.text_width("›", f_val);
                    canvas.text_mid(right_edge, mid_y, "›", f_val, if is_sel { sol::GOLD } else { sol::MUTED }, true);
                    w_txt
                }
                ValueKind::Step(text) => {
                    let shown = format!("‹ {text} ›");
                    let fitted = canvas.fitted(&shown, f_val, max_val_w).to_owned();
                    let w_txt = canvas.text_width(&fitted, f_val);
                    if is_sel {
                        let pad = s(7, pct) as i32;
                        let px0 = (right_edge - w_txt - pad * 2) as f32;
                        canvas.pill(
                            (px0, (mid_y - s(9, pct) as i32) as f32, right_edge as f32, (mid_y + s(9, pct) as i32) as f32),
                            s(5, pct) as f32,
                            sol::SURFACE,
                            0.95,
                            sol::GOLD,
                            0.32,
                        );
                        canvas.text_mid(right_edge - pad, mid_y, &fitted, f_val, sol::GOLD, true);
                        w_txt + pad * 2
                    } else {
                        canvas.text_mid(right_edge, mid_y, &fitted, f_val, sol::ICE, true);
                        w_txt
                    }
                }
                ValueKind::Info(text) => {
                    let fitted = canvas.fitted(text, f_small, max_val_w).to_owned();
                    let w_txt = canvas.text_width(&fitted, f_small);
                    canvas.text_mid(right_edge, mid_y, &fitted, f_small, sol::MUTED, true);
                    w_txt
                }
            };

            let label_room = (right_edge - pad_x as i32 - val_w - s(10, pct) as i32).max(40);
            let label_face = if is_sel { f_row_b } else { f_row };
            let label_col = if is_sel { sol::TEXT } else { sol::LABEL };
            let fitted_lbl = canvas.fitted(&row.label, label_face, label_room).to_owned();
            canvas.text_mid(pad_x as i32 + s(2, pct) as i32, mid_y, &fitted_lbl, label_face, label_col, false);

            let val_mid_x = at[0] as i32 + right_edge - (val_w / 2).max(20);
            hit.rows.push((
                row_idx,
                HitRect {
                    x0: at[0] as i32,
                    y0: (at[1] + ry) as i32,
                    x1: (at[0] + width - scrollbar_w) as i32,
                    y1: (at[1] + ry + row_h) as i32,
                },
                val_mid_x,
            ));
        }

        if rows.len() > MAX_VISIBLE_ROWS {
            let track_x = (width - s(6, pct)) as f32;
            let track_y0 = y as f32;
            let track_h = ((MAX_VISIBLE_ROWS as u32) * row_h) as f32;
            canvas.round_rect((track_x, track_y0, track_x + 3.0, track_y0 + track_h), 1.5, sol::WHITE, sol::WHITE, 0.06, None);
            let thumb_h = ((track_h * MAX_VISIBLE_ROWS as f32) / rows.len() as f32).max(s(18, pct) as f32);
            let max_scroll = rows.len() - MAX_VISIBLE_ROWS;
            let thumb_y = track_y0 + ((track_h - thumb_h) * scroll as f32 / max_scroll.max(1) as f32);
            canvas.round_rect((track_x, thumb_y, track_x + 3.0, thumb_y + thumb_h), 1.5, sol::WHITE, sol::WHITE, 0.26, None);
        }
    }

    // Concise status / active row hint strip
    let status_y = header_h + pool_bar_h + search_h + pills_h + div_h + list_h;
    canvas.shade((pad_x as f32, status_y as f32, (width - pad_x) as f32, (status_y + div_h) as f32), sol::WHITE, sol::WHITE, 0.06, 0.06);
    let has_status = !status.is_empty();
    let hint_text = if has_status {
        status
    } else {
        rows.get(selected).map(|r| r.hint.clone()).unwrap_or_default()
    };
    let hint_col = if hint_text.contains("failed") || hint_text.contains("empty") || hint_text.contains("quit") {
        sol::CORAL
    } else if has_status {
        sol::GOLD
    } else {
        sol::LABEL
    };
    let fitted_hint = canvas.fitted(&hint_text, f_hint, (width - pad_x * 2) as i32).to_owned();
    canvas.text_mid(pad_x as i32, (status_y + div_h + status_h / 2) as i32, &fitted_hint, f_hint, hint_col, false);

    // Tabular-nums Live Telemetry + Crisp Keybind Footer
    let foot_y = status_y + div_h + status_h;
    canvas.shade((0.0, foot_y as f32, width as f32, (foot_y + div_h) as f32), sol::WHITE, sol::WHITE, 0.07, 0.07);
    canvas.fill_rect(0, foot_y + div_h, width, total_h, sol::SURFACE);

    let tel = ext::telemetry();
    let kh = kinetic::hud_snapshot();
    let fps_str = fps.filter(|f| f.is_finite() && *f > 0.0).map_or_else(|| "-- FPS".to_owned(), |f| format!("{f:4.0} FPS"));
    let (tel_line, tel_col) = if kh.any_active {
        (format!("{}  ·  {fps_str}", kh.summary_line()), sol::GOLD)
    } else if ext::cop_radar() && tel.cops.count > 0 {
        (
            format!(
                "COPS {} ({:.0}m {})  ·  {:02}:{:02}  ·  {fps_str}",
                tel.cops.count, tel.cops.nearest_m, tel.cops.bearing, tel.hour, tel.minute
            ),
            sol::CORAL,
        )
    } else if tel.valid {
        (
            format!(
                "X{:5.0} Y{:5.0} Z{:4.0} · {:03.0}° · {:3.0} km/h · {:02}:{:02} · {fps_str}",
                tel.coords[0], tel.coords[1], tel.coords[2], tel.heading_deg, tel.speed_kmh, tel.hour, tel.minute
            ),
            sol::MINT,
        )
    } else {
        (format!("SOLSTICE VI · 1.0.2.1  ·  {fps_str}"), sol::ICE)
    };
    let fitted_tel = canvas.fitted(&tel_line, f_small, (width - pad_x * 2) as i32).to_owned();
    canvas.text_mid(pad_x as i32, (foot_y + div_h + s(12, pct)) as i32, &fitted_tel, f_small, tel_col, false);

    let keys_line = if search_active {
        "Type ID · Backspace Edit · Enter Spawn · Esc Exit"
    } else if matches!(page, Page::VehicleSearch | Page::AddonVehicles) {
        "Enter Spawn · Tab Filter · P Photo · / Find · F4 Close"
    } else if matches!(page, Page::VehicleClass(_)) {
        "Enter Spawn · P Snap Photo · / Find · F4 Close"
    } else if matches!(page, Page::Bookmarks | Page::Garage) {
        "Enter Act · Del Delete · / Find · Back · F4 Close"
    } else {
        "↑↓ Nav · ←→ Val · Enter Act · / Find · F4 Close"
    };
    let fitted_keys = canvas.fitted(keys_line, f_small, (width - pad_x * 2) as i32).to_owned();
    canvas.text_mid(pad_x as i32, (foot_y + div_h + s(30, pct)) as i32, &fitted_keys, f_small, sol::MUTED, false);

    with_ui(|u| u.layout = hit);

    let texels = canvas.to_rounded_pane_texels(sol::BG, 238, s(10, pct) as f32, sol::WHITE, 0.10);
    Some(Pane { at, size: [width, total_h], texels })
}

struct VehiclePreviewInfo {
    display: String,
    model: String,
    class: String,
    key: u64,
    is_addon: bool,
    source: Option<addons::AddonSource>,
    thumb_hint: Option<String>,
}

enum ShowroomCard {
    Vehicle(VehiclePreviewInfo),
    EmptyAddons,
}

fn selected_vehicle_preview(rows: &[Row], selected: usize) -> Option<VehiclePreviewInfo> {
    let row = rows.get(selected)?;
    match &row.action {
        RowAction::SpawnVehicle { name, model, class, key, is_addon, source, thumb_hint } => Some(VehiclePreviewInfo {
            display: name.clone(),
            model: model.clone(),
            class: class.clone(),
            key: *key,
            is_addon: *is_addon,
            source: *source,
            thumb_hint: thumb_hint.clone(),
        }),
        RowAction::SpawnCustomAddon(model) => Some(VehiclePreviewInfo {
            display: model.to_uppercase(),
            model: model.clone(),
            class: "Custom Add-On".to_owned(),
            key: addons::vehicle_model_key(model),
            is_addon: true,
            source: Some(addons::AddonSource::ManualList),
            thumb_hint: None,
        }),
        RowAction::GarageSummon(slot_idx) => {
            let car = garage::list().get(*slot_idx)?.clone();
            if let Some((model, _disp, class, is_addon, thumb_hint)) = addons::resolve_by_key(car.model_key) {
                let source = if is_addon {
                    addons::list().into_iter().find(|a| a.key == car.model_key).map(|a| a.source)
                } else {
                    None
                };
                Some(VehiclePreviewInfo {
                    display: car.name,
                    model,
                    class: format_class_label("trainer.vehicles", &class),
                    key: car.model_key,
                    is_addon,
                    source,
                    thumb_hint,
                })
            } else {
                Some(VehiclePreviewInfo {
                    display: car.name,
                    model: format!("{:016x}", car.model_key),
                    class: "Personal Garage".to_owned(),
                    key: car.model_key,
                    is_addon: false,
                    source: None,
                    thumb_hint: None,
                })
            }
        }
        _ => None,
    }
}

/// Renders the floating **2027 Solstice Obsidian Pro Vehicle Photo Showroom Card** beside the
/// left-docked F4 Trainer whenever a vehicle row is highlighted, or a crisp empty-state Studio
/// `vicerpf` converter card on the Add-On Vehicles page when 0 add-ons are installed.
pub(crate) fn paint_vehicle_preview(output: [u32; 2]) -> Option<Pane> {
    if !is_open() || output[0] < 720 || output[1] < 320 {
        return None;
    }
    let (card, hovering_row) = with_ui(|u| {
        if !matches!(u.page, Page::VehicleSearch | Page::VehicleClass(_) | Page::AddonVehicles | Page::Garage) {
            return (None, false);
        }
        let rows = u.build_rows();
        u.clamp_selection(rows.len());
        let hovering = u.hover == Some(u.selected);
        if let Some(info) = selected_vehicle_preview(&rows, u.selected) {
            (Some(ShowroomCard::Vehicle(info)), hovering)
        } else if u.page == Page::AddonVehicles && addons::list().is_empty() {
            (Some(ShowroomCard::EmptyAddons), hovering)
        } else {
            (None, false)
        }
    });
    let card = card?;

    let pct = ui_scale(output[1]);
    let margin = s(18, pct);
    let rail_w = s(396, pct).min(output[0].saturating_sub(margin * 2)).max(280);
    let gap = s(14, pct);
    let card_x = margin + rail_w + gap;
    let avail_w = output[0].saturating_sub(card_x + margin);
    let card_w = s(364, pct).min(avail_w);
    if card_w < 220 {
        return None;
    }

    // Subtle critically-damped hover / vehicle-change elevation (0..3 px vertical lift + border glint).
    let now = Instant::now();
    let preview_key = match &card {
        ShowroomCard::Vehicle(info) => Some(info.key),
        ShowroomCard::EmptyAddons => Some(0),
    };
    let lift_t = {
        let mut mg = MOTION.lock().unwrap_or_else(PoisonError::into_inner);
        let m = mg.get_or_insert_with(TrainerMotion::default);
        let target = if hovering_row { 1.0 } else { 0.0 };
        if m.last_preview_key != preview_key {
            m.last_preview_key = preview_key;
            // Start slightly settled and gently elevate on new card focus.
            m.card_lift.snap(if hovering_row { 0.35 } else { 0.0 }, now);
            m.card_lift.retarget(target, now);
        } else {
            m.card_lift.retarget(target, now);
        }
        m.card_lift.step(now)
    };
    let lift_px = (lift_t * s(3, pct) as f32).round() as u32;
    let card_y = margin.saturating_sub(lift_px);
    let edge_alpha = 0.11 + 0.07 * lift_t;

    let pad = s(14, pct);
    let top_strip_h = s(24, pct);
    let f_name = Face::ui(text_px(16, pct), true);
    let f_sub = Face::ui(text_px(13, pct), false);
    let f_badge = Face::mono(text_px(11, pct), true);
    let f_mono = Face::mono(text_px(11, pct), false);

    let (addon_n, _) = addon_pool_stats();
    let pool_col = pool_accent(addon_n);

    match card {
        ShowroomCard::EmptyAddons => {
            let card_h = s(232, pct).min(output[1].saturating_sub(margin * 2));
            let mut canvas = Canvas::new(card_w, card_h)?;
            canvas.clear(sol::BG);
            canvas.shade((0.0, 0.0, card_w as f32, (pad + top_strip_h + s(8, pct)) as f32), sol::SURFACE, sol::BG, 0.9, 0.2);
            canvas.top_specular(1.0, s(14, pct) as f32, (card_w - s(14, pct)) as f32, sol::GOLD);

            // Top row: Add-On Pool 0 / 23 + VICERPF badge
            let mid_top = (pad + top_strip_h / 2) as i32;
            let pool_lbl = format!("ADD-ON POOL  {addon_n} / {ADDON_POOL_LIMIT}");
            let pw = canvas.text_width(&pool_lbl, f_badge) + s(12, pct) as i32;
            canvas.pill(
                (pad as f32, pad as f32, (pad as i32 + pw) as f32, (pad + top_strip_h - s(4, pct)) as f32),
                s(5, pct) as f32,
                pool_col,
                0.13,
                pool_col,
                0.35,
            );
            canvas.text_mid(pad as i32 + s(6, pct) as i32, mid_top - s(2, pct) as i32, &pool_lbl, f_badge, pool_col, false);

            let v_lbl = "VICERPF";
            let vw = canvas.text_width(v_lbl, f_badge) + s(12, pct) as i32;
            canvas.pill(
                ((card_w - pad) as f32 - vw as f32, pad as f32, (card_w - pad) as f32, (pad + top_strip_h - s(4, pct)) as f32),
                s(5, pct) as f32,
                sol::GOLD,
                0.15,
                sol::GOLD,
                0.42,
            );
            canvas.text_mid((card_w - pad) as i32 - s(6, pct) as i32, mid_top - s(2, pct) as i32, v_lbl, f_badge, sol::GOLD, true);

            // Inner elevated studio callout frame
            let box_y0 = (pad + top_strip_h + s(6, pct)) as f32;
            let box_y1 = (card_h - pad - s(26, pct)) as f32;
            canvas.pill((pad as f32, box_y0, (card_w - pad) as f32, box_y1), s(8, pct) as f32, sol::SURFACE, 1.0, sol::WHITE, 0.09);

            let er = s(12, pct) as f32;
            let cx = (card_w / 2) as f32;
            canvas.draw_solstice_emblem(cx, box_y0 + s(24, pct) as f32, er);

            let room = (card_w - pad * 2 - s(20, pct)) as i32;
            let h1 = canvas.fitted("No Add-On Cars Installed", f_name, room).to_owned();
            let h1w = canvas.text_width(&h1, f_name);
            canvas.text_mid(cx as i32 - h1w / 2, box_y0 as i32 + s(54, pct) as i32, &h1, f_name, sol::TEXT, false);

            let step1 = canvas.fitted("Open Solstice Studio -> Add-On Garage", f_sub, room).to_owned();
            let s1w = canvas.text_width(&step1, f_sub);
            canvas.text_mid(cx as i32 - s1w / 2, box_y0 as i32 + s(80, pct) as i32, &step1, f_sub, sol::ICE, false);

            let step2 = canvas.fitted("1-click vicerpf GTA V car converter (up to 23)", f_mono, room).to_owned();
            let s2w = canvas.text_width(&step2, f_mono);
            canvas.text_mid(cx as i32 - s2w / 2, box_y0 as i32 + s(102, pct) as i32, &step2, f_mono, sol::LABEL, false);

            let foot = canvas.fitted("/ Custom Model ID  ·  Click Rescan after convert", f_mono, (card_w - pad * 2) as i32).to_owned();
            canvas.text_mid(pad as i32, (card_h - pad - s(6, pct)) as i32, &foot, f_mono, sol::MUTED, false);

            let texels = canvas.to_rounded_pane_texels(sol::BG, 242, s(12, pct) as f32, sol::WHITE, edge_alpha);
            Some(Pane { at: [card_x, card_y], size: [card_w, card_h], texels })
        }
        ShowroomCard::Vehicle(info) => {
            let img_w = card_w.saturating_sub(pad * 2);
            let img_h = (img_w * 9 / 16).max(110);
            let meta_h = s(76, pct);
            let card_h = (pad + top_strip_h + s(8, pct) + img_h + s(12, pct) + meta_h).min(output[1].saturating_sub(margin * 2));

            let mut canvas = Canvas::new(card_w, card_h)?;
            canvas.clear(sol::BG);
            canvas.shade((0.0, 0.0, card_w as f32, (pad + top_strip_h + s(4, pct)) as f32), sol::SURFACE, sol::BG, 0.85, 0.15);
            canvas.top_specular(1.0, s(14, pct) as f32, (card_w - s(14, pct)) as f32, sol::GOLD);

            // Top strip: live Add-On Pool N / 23 chip + source pill (VICERPF / ADD-ON / NATIVE)
            let top_y0 = pad as f32;
            let top_y1 = (pad + top_strip_h - s(4, pct)) as f32;
            let top_mid = ((top_y0 + top_y1) * 0.5) as i32;
            let pool_txt = format!("POOL {addon_n}/{ADDON_POOL_LIMIT}");
            let pw = canvas.text_width(&pool_txt, f_badge) + s(12, pct) as i32;
            canvas.pill((pad as f32, top_y0, (pad as i32 + pw) as f32, top_y1), s(5, pct) as f32, pool_col, 0.12, pool_col, 0.32);
            canvas.text_mid(pad as i32 + s(6, pct) as i32, top_mid, &pool_txt, f_badge, pool_col, false);

            let (src_text, src_col, src_fill_a, src_stroke_a) = match info.source {
                Some(addons::AddonSource::ViceRpf) => ("VICERPF", sol::GOLD, 0.16, 0.44),
                Some(other) => (other.tag(), sol::ICE, 0.14, 0.36),
                None if info.is_addon => ("ADD-ON", sol::ICE, 0.14, 0.36),
                None => ("NATIVE", sol::LABEL, 0.10, 0.22),
            };
            let sw = canvas.text_width(src_text, f_badge) + s(12, pct) as i32;
            let sx0 = (card_w - pad) as f32 - sw as f32;
            canvas.pill((sx0, top_y0, (card_w - pad) as f32, top_y1), s(5, pct) as f32, src_col, src_fill_a, src_col, src_stroke_a);
            canvas.text_mid((card_w - pad) as i32 - s(6, pct) as i32, top_mid, src_text, f_badge, src_col, true);

            // 16:9 Rounded Photo Card Frame
            let ix0 = pad as f32;
            let iy0 = (pad + top_strip_h + s(6, pct)) as f32;
            let rad = s(8, pct) as f32;
            canvas.round_rect((ix0, iy0, ix0 + img_w as f32, iy0 + img_h as f32), rad, sol::SURFACE, sol::SURFACE, 1.0, None);

            if let Some(thumb) = addons::load_thumb(&info.model, info.thumb_hint.as_deref()) {
                canvas.image_rect(&thumb.bgra, thumb.width, thumb.height, (ix0, iy0, img_w as f32, img_h as f32), rad);
                canvas.hairline_rect((ix0, iy0, ix0 + img_w as f32, iy0 + img_h as f32), rad, sol::WHITE, 0.12);
            } else {
                // Minimalist 2027 Obsidian studio placeholder (quiet 4% architectural grid + emblem)
                let step = s(24, pct).max(16);
                let mut gx = pad + step;
                while gx < pad + img_w {
                    canvas.shade((gx as f32, iy0 + 2.0, (gx + 1) as f32, iy0 + img_h as f32 - 2.0), sol::WHITE, sol::WHITE, 0.04, 0.04);
                    gx += step;
                }
                let mut gy = (iy0 as u32) + step;
                while gy < (iy0 as u32) + img_h {
                    canvas.shade((ix0 + 2.0, gy as f32, ix0 + img_w as f32 - 2.0, (gy + 1) as f32), sol::WHITE, sol::WHITE, 0.04, 0.04);
                    gy += step;
                }
                canvas.hairline_rect((ix0, iy0, ix0 + img_w as f32, iy0 + img_h as f32), rad, sol::WHITE, 0.10);
                let cx = ix0 + img_w as f32 * 0.5;
                let mid_y = (iy0 + img_h as f32 * 0.5) as i32;
                canvas.draw_solstice_emblem(cx, mid_y as f32 - s(22, pct) as f32, s(11, pct) as f32);
                let top_lbl = info.model.to_uppercase();
                let f_top = canvas.fitted(&top_lbl, f_badge, img_w as i32 - s(20, pct) as i32).to_owned();
                let tw = canvas.text_width(&f_top, f_badge);
                canvas.text_mid(cx as i32 - tw / 2, mid_y + s(4, pct) as i32, &f_top, f_badge, sol::TEXT, false);
                let sub_lbl = "Press P to snap showroom photo";
                let f_sub_txt = canvas.fitted(sub_lbl, f_mono, img_w as i32 - s(20, pct) as i32).to_owned();
                let sub_w = canvas.text_width(&f_sub_txt, f_mono);
                canvas.text_mid(cx as i32 - sub_w / 2, mid_y + s(22, pct) as i32, &f_sub_txt, f_mono, sol::MUTED, false);
            }

            // Display Name + Class Pill
            let my = (iy0 as u32) + img_h + s(12, pct);
            let cls_text = info.class.to_uppercase();
            let cw = canvas.text_width(&cls_text, f_badge) + s(12, pct) as i32;
            let cx0 = (card_w - pad) as i32 - cw;
            canvas.pill(
                (cx0 as f32, (my as f32) - 1.0, (card_w - pad) as f32, (my + s(18, pct)) as f32),
                s(5, pct) as f32,
                sol::HOVER,
                1.0,
                sol::WHITE,
                0.10,
            );
            canvas.text_mid((card_w - pad) as i32 - s(6, pct) as i32, (my + s(8, pct)) as i32, &cls_text, f_badge, sol::LABEL, true);

            let name_room = (cx0 - pad as i32 - s(8, pct) as i32).max(60);
            let fitted_name = canvas.fitted(&info.display, f_name, name_room).to_owned();
            canvas.text_mid(pad as i32, (my + s(8, pct)) as i32, &fitted_name, f_name, sol::TEXT, false);

            // Tabular-nums Model ID + Murmur3-64 hash
            let spec_y = my + s(26, pct);
            let spec = format!("{}  ·  {:#018x}", info.model, info.key);
            let fitted_spec = canvas.fitted(&spec, f_mono, (card_w - pad * 2) as i32).to_owned();
            canvas.text_mid(pad as i32, (spec_y + s(5, pct)) as i32, &fitted_spec, f_mono, sol::LABEL, false);

            // Subtle hairline + concise action keys
            let div_y = spec_y + s(18, pct);
            canvas.shade((pad as f32, div_y as f32, (card_w - pad) as f32, (div_y + border(pct)) as f32), sol::WHITE, sol::WHITE, 0.07, 0.07);
            let hint = "Enter Spawn  ·  P Snap Photo";
            let fitted_hint = canvas.fitted(hint, f_mono, (card_w - pad * 2) as i32).to_owned();
            canvas.text_mid(pad as i32, (div_y + s(13, pct)) as i32, &fitted_hint, f_mono, sol::MUTED, false);

            let texels = canvas.to_rounded_pane_texels(sol::BG, 242, s(12, pct) as f32, sol::WHITE, edge_alpha);
            Some(Pane { at: [card_x, card_y], size: [card_w, card_h], texels })
        }
    }
}

/// Renders a compact 2027 Solstice Obsidian Pro Kinetic HUD telemetry pill when any Solstice
/// Kinetic power is active (`None` when all Kinetic powers are idle).
#[allow(dead_code)]
pub(crate) fn paint_kinetic_hud(output: [u32; 2]) -> Option<Pane> {
    let kh = kinetic::hud_snapshot();
    if !kh.any_active || output[0] < 320 || output[1] < 240 {
        return None;
    }
    let pct = ui_scale(output[1]);
    let margin = s(18, pct);
    let pad_x = s(12, pct);
    let f_pill = Face::mono(text_px(12, pct), true);
    let line = kh.summary_line();
    let h = s(32, pct);
    let w = s(288, pct).min(output[0].saturating_sub(margin * 2)).max(180);
    let mut canvas = Canvas::new(w, h)?;
    canvas.clear(sol::BG);
    canvas.round_rect((4.0, 6.0, 6.5, (h - 6) as f32), 1.25, sol::GOLD, sol::GOLD, 0.96, None);
    if kh.nitro_on && kh.nitro_pct > 0 {
        let fill_w = ((w.saturating_sub(s(16, pct))) * u32::from(kh.nitro_pct) / 100).max(4);
        canvas.round_rect(
            (s(8, pct) as f32, (h - 5) as f32, (s(8, pct) + fill_w) as f32, (h - 2) as f32),
            1.5,
            sol::GOLD,
            sol::GOLD,
            0.95,
            None,
        );
    }
    let fitted = canvas.fitted(&line, f_pill, (w - pad_x * 2) as i32).to_owned();
    canvas.text_mid(pad_x as i32, (h / 2) as i32, &fitted, f_pill, sol::TEXT, false);
    let texels = canvas.to_rounded_pane_texels(sol::BG, 228, s(8, pct) as f32, sol::WHITE, 0.11);
    Some(Pane { at: [margin, output[1].saturating_sub(h + margin)], size: [w, h], texels })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reset_ui() {
        set_open(false);
        *ui_lock() = Some(TrainerUi::default());
        ext::reset_all_toggles();
    }

    #[test]
    fn root_menu_has_all_six_categories_and_navigation_works() {
        reset_ui();
        assert!(!is_open());
        assert!(toggle());
        assert!(is_open());

        let root_rows = with_ui(|u| u.build_rows());
        assert_eq!(root_rows.len(), 7);
        assert_eq!(root_rows[0].label, "Player");
        assert_eq!(root_rows[1].label, "Teleport");
        assert_eq!(root_rows[2].label, "Vehicles & Garage");
        assert_eq!(root_rows[3].label, "Weapons");
        assert_eq!(root_rows[4].label, "World & Chaos");
        assert_eq!(root_rows[5].label, "Solstice Kinetic");
        assert_eq!(root_rows[6].label, "Visual Debug & Bisect");

        assert!(on_key_down(0x28, false)); // Down -> Teleport
        assert!(on_key_down(0x0D, false)); // Enter
        assert_eq!(with_ui(|u| u.page), Page::Teleport);
        assert!(on_key_down(0x08, false)); // Backspace -> Root
        assert_eq!(with_ui(|u| u.page), Page::Root);
        assert!(is_open());
        assert!(on_key_down(0x08, false)); // Close
        assert!(!is_open());
        reset_ui();
    }

    #[test]
    fn live_search_filters_vehicles_places_and_heavy_weapons() {
        reset_ui();
        set_open(true);
        with_ui(|u| u.push_page(Page::VehicleSearch));
        let all_veh = with_ui(|u| u.build_rows().len());
        assert!(all_veh > 200);
        for ch in "comet".chars() {
            assert!(on_char(ch));
        }
        let filtered = with_ui(|u| u.build_rows());
        assert!(!filtered.is_empty() && filtered.len() < all_veh);

        with_ui(|u| {
            u.push_page(Page::VehicleClass(0));
        });
        let preview = paint_vehicle_preview([1920, 1080]).expect("stock vehicle preview card");
        assert!(preview.at[0] > 386);
        assert!(preview.size[0] >= 220 && preview.size[1] >= 180);

        with_ui(|u| {
            u.push_page(Page::AddonVehicles);
            u.search_query = "mclarenp1".into();
        });
        let addon_rows = with_ui(|u| u.build_rows());
        assert!(addon_rows[0].label.contains("mclarenp1"));
        let addon_preview = paint_vehicle_preview([1920, 1080]).expect("custom addon preview card");
        assert_eq!(addon_preview.texels.len(), (addon_preview.size[0] * addon_preview.size[1]) as usize);

        with_ui(|u| {
            u.push_page(Page::Places);
            u.search_query = "kalaga".into();
        });
        assert_eq!(with_ui(|u| u.build_rows().len()), 2);

        with_ui(|u| {
            u.push_page(Page::QuickHeavy);
            u.search_query = "grenade launcher".into();
        });
        let gl = with_ui(|u| u.build_rows());
        assert!(!gl.is_empty() && gl.iter().any(|r| r.label.contains("GLR40")));
        reset_ui();
    }

    #[test]
    fn inline_steppers_super_jump_gravity_and_solstice_submenus_work() {
        reset_ui();
        set_open(true);
        // Super Jump Height steps cleanly Off -> 4 m -> Off
        with_ui(|u| {
            u.push_page(Page::Player);
            let rows = u.build_rows();
            u.selected = rows.iter().position(|r| r.label == "Super Jump Height").unwrap();
        });
        assert_eq!(ext::super_jump_height(), 0.0);
        assert!(on_key_down(0x27, false)); // Right -> 4 m
        assert_eq!(ext::super_jump_height(), 4.0);
        assert!(on_key_down(0x25, false)); // Left -> Off
        assert_eq!(ext::super_jump_height(), 0.0);

        // Criminal Profile, Rewind, Squad, Garage, LS Customs, Visual Debug all populate cleanly.
        for page in [
            Page::CriminalProfile,
            Page::RewindTime,
            Page::Squad,
            Page::Emotes,
            Page::Garage,
            Page::LsCustoms,
            Page::QuickHeavy,
            Page::World,
            Page::Kinetic,
            Page::VisualDebug,
        ] {
            with_ui(|u| u.push_page(page));
            assert!(!with_ui(|u| u.build_rows()).is_empty(), "{page:?} should not be empty");
        }
        assert!(paint_kinetic_hud([1920, 1080]).is_none());
        kinetic::set_vortex_on(true);
        let pill = paint_kinetic_hud([1920, 1080]).expect("active Kinetic renders compact HUD pill");
        assert!(pill.size[0] >= 180 && pill.size[1] >= 20);
        reset_ui();
    }

    #[test]
    fn headless_paint_produces_non_empty_pane_and_mouse_hit_tests_work() {
        reset_ui();
        assert!(paint([1920, 1080], Some(65.0)).is_none());
        set_open(true);
        let pane = paint([1920, 1080], Some(65.0)).expect("open trainer renders pane");
        assert!(pane.size[0] >= 300 && pane.size[1] >= 250);
        assert_eq!(pane.texels.len(), (pane.size[0] * pane.size[1]) as usize);
        assert!(pane.texels.iter().any(|&px| (px >> 24) == 0xFF));

        let first_rect = with_ui(|u| u.layout.rows[0].1);
        let cx = (first_rect.x0 + first_rect.x1) / 2;
        let cy = (first_rect.y0 + first_rect.y1) / 2;
        on_mouse_move(cx, cy, (1920, 1080), [1920, 1080]);
        assert_eq!(with_ui(|u| u.hover), Some(0));
        on_mouse_left(cx, cy, (1920, 1080), [1920, 1080]);
        assert_eq!(with_ui(|u| u.page), Page::Player);

        on_mouse_right();
        assert_eq!(with_ui(|u| u.page), Page::Root);
        on_mouse_right();
        assert!(!is_open());
        reset_ui();
    }

    #[test]
    fn showroom_category_filter_pills_addon_pool_and_empty_state_render_cleanly() {
        reset_ui();
        set_open(true);

        // VehicleSearch renders clickable category filter pills & rounded obsidian corners.
        with_ui(|u| u.push_page(Page::VehicleSearch));
        let all_count = with_ui(|u| u.build_rows().len());
        let pane = paint([1920, 1080], Some(60.0)).expect("VehicleSearch renders");
        assert_eq!(pane.texels[0], 0, "SDF rounded outer corner must be transparent at (0,0)");
        let pills = with_ui(|u| u.layout.filter_pills.clone());
        assert!(pills.len() >= 4, "expected category filter pills, got {}", pills.len());

        // Clicking the Super category pill narrows the list cleanly.
        let super_pill = pills.iter().find(|(f, _)| *f == VehicleFilter::Super).expect("Super pill");
        let px = (super_pill.1.x0 + super_pill.1.x1) / 2;
        let py = (super_pill.1.y0 + super_pill.1.y1) / 2;
        on_mouse_left(px, py, (1920, 1080), [1920, 1080]);
        assert_eq!(with_ui(|u| u.vehicle_filter), VehicleFilter::Super);
        let super_count = with_ui(|u| u.build_rows().len());
        assert!(super_count > 0 && super_count < all_count);

        // Tab cycles category filters from keyboard too.
        assert!(on_key_down(0x09, false));
        assert_eq!(with_ui(|u| u.vehicle_filter), VehicleFilter::Sports);

        // Optional visual snapshot dump when DARNER_TEST_PICTURES is set (same convention as f1::tests).
        let dump_composite = |name: &str, panes: &[&Pane]| {
            let Some(dir) = std::env::var_os("DARNER_TEST_PICTURES") else { return };
            let out_dir = std::path::PathBuf::from(dir);
            let _ = std::fs::create_dir_all(&out_dir);
            let [w, h] = [1280u32, 720u32];
            let mut rgb = vec![0u8; (w * h * 3) as usize];
            for y in 0..h {
                for x in 0..w {
                    let i = ((y * w + x) * 3) as usize;
                    rgb[i] = (42 + (x * 48 / w)) as u8;
                    rgb[i + 1] = (54 + (y * 36 / h)) as u8;
                    rgb[i + 2] = (72 + (x * 32 / w)) as u8;
                }
            }
            for p in panes {
                for (idx, &t) in p.texels.iter().enumerate() {
                    let px = p.at[0] + (idx as u32 % p.size[0]);
                    let py = p.at[1] + (idx as u32 / p.size[0]);
                    if px >= w || py >= h {
                        continue;
                    }
                    let a = t >> 24;
                    let off = ((py * w + px) * 3) as usize;
                    for (c, shift) in rgb[off..off + 3].iter_mut().zip([16, 8, 0]) {
                        *c = (u32::from(*c) * (255 - a) / 255 + (t >> shift & 255)).min(255) as u8;
                    }
                }
            }
            let _ = std::fs::write(out_dir.join(name), crate::render::pictures::png([w, h], &rgb));
        };

        // Showroom card renders cleanly across 720p, 1080p, 1440p and 4K with rounded corners.
        for res in [[1280, 720], [1920, 1080], [2560, 1440], [3840, 2160]] {
            let rail = paint(res, Some(120.0)).expect("rail renders");
            assert_eq!(rail.texels[0], 0);
            let card = paint_vehicle_preview(res).expect("showroom card renders");
            assert_eq!(card.texels[0], 0, "showroom card corner rounded at {res:?}");
            assert!(card.at[0] + card.size[0] <= res[0] && card.at[1] + card.size[1] <= res[1]);
            if res == [1280, 720] {
                dump_composite("f4-showroom-720.png", &[&rail, &card]);
            }
        }

        // Empty-state Add-On Vehicles page renders the Solstice Studio vicerpf converter card.
        with_ui(|u| {
            u.push_page(Page::AddonVehicles);
            u.search_query.clear();
        });
        let addon_rows = with_ui(|u| u.build_rows());
        if addons::list().is_empty() {
            assert!(addon_rows.iter().any(|r| r.label.contains("Solstice Studio")));
            let rail_empty = paint([1280, 720], Some(60.0)).expect("empty addon rail");
            let empty_card = paint_vehicle_preview([1280, 720]).expect("empty-state Studio card");
            assert_eq!(empty_card.texels[0], 0);
            assert!(empty_card.size[0] >= 220 && empty_card.size[1] >= 180);
            dump_composite("f4-addons-empty-720.png", &[&rail_empty, &empty_card]);
        }

        // Moving selection triggers smooth highlight spring and closes cleanly to idle.
        with_ui(|u| u.push_page(Page::Player));
        let _ = paint([1920, 1080], Some(60.0));
        assert!(on_key_down(0x28, false));
        let _ = paint([1920, 1080], Some(60.0));
        assert!(animating(), "active-row spring must animate after moving selection");
        reset_ui();
        assert!(!animating(), "closed trainer must report zero animation work");
    }
}
