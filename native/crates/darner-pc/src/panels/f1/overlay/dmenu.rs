//! Darner's settings menu (F1) as Darner draws it (its `host/menu.rs`, `render_hits`): a dark
//! box a little more violet to the right, a frame and the pink-to-cyan line along its top; the
//! title and how the box closes; the tabs across, the one shown filled with the gradient and Q
//! and E in boxes at either end; the rows of the tab on the left, the row picked lit by the
//! gradient with a pink edge, a switch for what is off or on and `< value >` with its place
//! among the values for the rest; beside them what the row picked is and does, the values it
//! takes with the current one marked; the note and the build at the foot.
//!
//! What the box shows comes from the menu's own state (`darner-hle`'s settings, which keeps
//! the rows, their values and the keys) as a [`MenuView`]; this file only lays it out and
//! paints it ([`super::dfont`]) into a picture the overlay blends over the middle of the
//! picture ([`super::show_painted`]).

use std::sync::Mutex;
use std::time::Instant;

use super::dfont::{Canvas, Face, Rgb, layout_scale, mix, theme, ui_scale};
use crate::panels::motion::Spring;

/// Critically-damped visual highlight & tab indicator springs for F1 Control Center.
/// Logical input commits immediately; only visual highlight bars glide (~155 ms, zero overshoot).
struct MenuMotion {
    tab_x0: Spring,
    tab_x1: Spring,
    row_y: Spring,
    last_tab: Option<usize>,
    last_top: Option<usize>,
    last_dock: bool,
    last_rows_len: usize,
    row_active: bool,
}

impl Default for MenuMotion {
    fn default() -> Self {
        Self {
            tab_x0: Spring::highlight(),
            tab_x1: Spring::highlight(),
            row_y: Spring::highlight(),
            last_tab: None,
            last_top: None,
            last_dock: false,
            last_rows_len: 0,
            row_active: false,
        }
    }
}

impl MenuMotion {
    fn is_moving(&self) -> bool {
        self.tab_x0.is_moving() || self.tab_x1.is_moving() || (self.row_active && self.row_y.is_moving())
    }
}

static MOTION: Mutex<Option<MenuMotion>> = Mutex::new(None);

/// True while F1's active-row or active-tab spring is gliding toward its resting target.
pub(in crate::panels) fn animating() -> bool {
    MOTION
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(MenuMotion::is_moving)
}

/// True when `text` is primarily numeric / unit telemetry and benefits from tabular-nums alignment.
fn is_tabular_value(text: &str) -> bool {
    let mut digits = 0usize;
    let mut letters = 0usize;
    for ch in text.chars() {
        if ch.is_ascii_digit() {
            digits += 1;
        } else if ch.is_ascii_alphabetic() {
            letters += 1;
        }
    }
    digits > 0 && digits * 2 >= letters
}

/// What a value is, for its colour (Darner's `value_colour`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// On, shown, a frame-generation factor: mint.
    On,
    /// Off, none, the default left as it is: muted.
    Off,
    /// A choice of the picture's size, console or preset: cyan.
    Choice,
    /// Anything else.
    Plain,
}

/// A tag beside a row's value, in one of the box's accents: good (mint), a warning (amber),
/// bad (coral), a fact (cyan) or quiet (muted).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum Mark {
    Good,
    Warn,
    Bad,
    Info,
    Quiet,
}

fn mark_colour(mark: Mark) -> Rgb {
    match mark {
        Mark::Good => theme::MINT,
        Mark::Warn => theme::AMBER,
        Mark::Bad => theme::CORAL,
        Mark::Info => theme::CYAN,
        Mark::Quiet => theme::MUTED,
    }
}

/// Beside the values: what the game runs at now (a big figure, a line under it, and how full
/// the card's memory is, with its line).
#[derive(Clone, Debug, PartialEq)]
pub struct Live {
    pub title: String,
    pub figure: String,
    pub line: String,
    pub memory: Option<f32>,
    pub memory_line: String,
}

/// Beside the values: the rows changed that wait for a restart, and how to restart.
#[derive(Clone, Debug, PartialEq)]
pub struct Waiting {
    pub title: String,
    pub rows: Vec<String>,
    pub how: String,
}

/// Live + predicted RX 6950 XT 16 GB VRAM budget meter in the right inspector (Wave 26-F).
#[derive(Clone, Debug, PartialEq)]
pub struct VramBar {
    /// Current dedicated VRAM usage in GiB.
    pub used_gib: f32,
    /// Predicted dedicated VRAM usage after staged edits in GiB.
    pub predicted_gib: f32,
    /// Dedicated VRAM budget in GiB (e.g. `16.00`).
    pub budget_gib: f32,
    /// Net staged draft delta in MiB (`0` when clean or neutral).
    pub delta_mib: i32,
    /// Severity tier: `0` = Safe (`<82%` Green), `1` = Caution (`82..=93%` Amber), `2` = Spillover (`>93%` Red).
    pub severity: u8,
    /// Compact semantic status pill (`"SAFE"`, `"TIGHT"`, `"WDDM SPILLOVER"`).
    pub badge: String,
    /// Secondary right-aligned telemetry line (`"3 LIVE · 1 RESTART"` or `"LIVE DXGI · 68%"`).
    pub detail: String,
}

/// A line of the list.
#[derive(Clone, Debug, PartialEq)]
pub enum MenuRow {
    /// A section's name over its rows.
    Heading(String),
    /// A setting: its name, its value and the value's tone, a switch when it is off or on
    /// (`toggle`), its place among its values (from 1) otherwise; `pending`: changed, taking
    /// effect at the next start (a `*` after its name, as Darner marks a changed row); `dim`:
    /// it does nothing as the rest stand, or is fixed elsewhere.
    Setting {
        label: String,
        value: String,
        tone: Tone,
        toggle: Option<bool>,
        place: Option<(usize, usize)>,
        pending: bool,
        dim: bool,
        /// Tags between the name and the value (untested, restart, a key used twice...).
        tags: Vec<(String, Mark)>,
        /// How it is drawn: as any setting, or as a button.
        kind: RowKind,
    },
}

/// How a [`MenuRow::Setting`] is drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RowKind {
    #[default]
    Plain,
    /// Done rather than set: its value is a button.
    Action,
}

/// A place on the action bar under the list. The triggers on the left ([`ActionBar::menus`],
/// by index) open a menu upward; the right group is the design's fixed one: the zip link,
/// CLOSE, and the save button's main part act at once, its chevron opens a menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BarSpot {
    Menu(usize),
    Zip,
    Close,
    Save,
    /// The save button's chevron: its menu (restart, close the game).
    SaveMore,
}

impl BarSpot {
    /// The places of a bar with `menus` triggers, left to right: the order Left and Right
    /// move in.
    pub fn order(menus: usize) -> Vec<BarSpot> {
        (0..menus).map(BarSpot::Menu).chain([BarSpot::Zip, BarSpot::Close, BarSpot::Save, BarSpot::SaveMore]).collect()
    }

    /// Whether it opens a menu rather than acting.
    #[allow(dead_code)]
    pub fn opens_menu(self) -> bool {
        matches!(self, BarSpot::Menu(_) | BarSpot::SaveMore)
    }
}

/// A trigger on the bar's left: its label in bold, after an optional plain prefix (the
/// profile trigger's "PROFILE" before the name playing).
#[derive(Clone, Debug, PartialEq)]
pub struct Trigger {
    pub prefix: Option<String>,
    pub label: String,
}

/// How an entry of a bar menu is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryLook {
    Plain,
    /// Amber: it undoes the player's choices.
    Warn,
    /// A profile: the dot marks the one playing.
    Radio(bool),
    /// Lined up with the profiles' names under them (ADD PROFILE).
    UnderRadios,
}

/// A line of a bar menu.
#[derive(Clone, Debug, PartialEq)]
pub enum BarLine {
    /// An entry: its label, a hint at its right (may be empty) and its look.
    Entry { label: String, hint: String, look: EntryLook },
    Divider,
}

/// The menu open over the list, from the bar place `from`.
#[derive(Clone, Debug, PartialEq)]
pub struct BarMenu {
    pub from: BarSpot,
    pub header: Option<String>,
    pub lines: Vec<BarLine>,
    /// Which of `lines` has the keyboard's (or the mouse's) focus.
    pub focus: Option<usize>,
    /// The panel's least width in units (wider when an entry needs it).
    pub min_width: f32,
}

/// The action bar under the list: its labels, the place with the focus, the menu open.
#[derive(Clone, Debug, PartialEq)]
pub struct ActionBar {
    /// The triggers on the left, in order ([`BarSpot::Menu`] indexes them).
    pub menus: Vec<Trigger>,
    pub zip: String,
    pub close: String,
    pub save: String,
    pub focus: Option<BarSpot>,
    pub open: Option<BarMenu>,
    /// The Save data menu among [`ActionBar::menus`]: a button of the simple footer too.
    pub save_data: Option<usize>,
}

/// The reset question over the box: its title, its text, and the two answers.
#[derive(Clone, Debug, PartialEq)]
pub struct Question {
    pub title: String,
    pub text: String,
    pub yes: String,
    pub no: String,
}

/// The text box over the box: what it is for, the text typed, the keyboard's keys (five
/// lines of ten, then a line of five two wide), the key the pad is on, and how to work it.
#[derive(Clone, Debug, PartialEq)]
pub struct TextBox {
    pub title: String,
    pub text: String,
    pub keys: Vec<String>,
    pub at: usize,
    pub hint: String,
}

/// What the box shows.
#[derive(Clone, Debug, PartialEq)]
pub struct MenuView {
    /// The key or pad button the foot's Tools link names (T, View, Create).
    pub tools_key: &'static str,
    /// What that key does there: Tools (T), or Expert mode (a pad's View).
    pub tools_label: &'static str,
    pub scale:u32,
    pub phase:u8,
    pub preview:bool,
    pub graph:Vec<[f32;3]>,
    pub compact:bool,
    /// The box as a column down the left edge (F1 > Display and info > Menu > Menu layout):
    /// narrow and the output's full height, the description under the list.
    pub dock: bool,
    /// The column against the right edge instead.
    pub dock_right: bool,
    pub shortcut: Option<Hit>,
    pub expert: bool,
    pub expert_label: String,
    pub optimize_label: String,
    pub presets: Option<(usize, Vec<String>)>,
    pub title: String,
    /// How the box closes and what the keys do, right of the title.
    pub hint: String,
    pub tabs: Vec<String>,
    pub tab: usize,
    /// The tab under the mouse, lit as a desktop tab is on hover.
    pub hover_tab: Option<usize>,
    /// The list's first row as the menu left it (none: from the picked row), and whether the
    /// picked row may be off it (the wheel scrolled the page, not the selection).
    pub top: Option<(usize, bool)>,
    pub rows: Vec<MenuRow>,
    /// Which of `rows` is picked.
    pub picked: usize,
    /// Beside the list: the row picked, what it does, the values it takes (each with whether
    /// it is the current one), and notes (a note's part after a tab is plain help).
    pub about_title: String,
    pub about: String,
    pub values: Vec<(String, bool)>,
    /// The value the cursor is on while one is chosen from the list (Enter opened it).
    pub choosing: Option<usize>,
    pub notes: Vec<String>,
    /// The note at the foot (what a change did, or that a restart is wanted).
    pub note: String,
    /// The build, as the F3 panel names it.
    pub build: String,
    pub question: Option<Question>,
    /// The text box (F1's typing), over everything while it is open.
    pub text_box: Option<TextBox>,
    /// How much of the box's ground the game shows through, in percent.
    pub see: u8,
    /// The text's own scale (1 the reference).
    pub text: f32,
    /// The QUICK tab: its first `quick` settings drawn as cards, three a line, over the list.
    pub quick: usize,
    /// The search box right of the title: the words typed (none: closed, `search_hint` shown).
    pub search: Option<String>,
    pub search_hint: String,
    /// Under the values beside the list.
    pub live: Option<Live>,
    pub vram: Option<VramBar>,
    pub waiting: Option<Waiting>,
    /// The keys in the boxes at either end of the tabs ("Q" and "E", "LB" and "RB", "L1" and
    /// "R1": the device last used).
    pub prev_key: String,
    pub next_key: String,
    /// The picked QUICK card is taken: its value shows its arrows (left and right change it).
    pub editing: bool,
    /// The action bar under the list (none: the list runs to the foot).
    pub bar: Option<ActionBar>,
}

/// The box in units: its size, the list (its left and right, the first row's top, a row's
/// height and how many rows show), and the description beside it.
const BOX_W: f32 = 1180.0;
const BOX_H: f32 = 700.0;
const LIST_LEFT: f32 = 24.0;
const LIST_RIGHT: f32 = 760.0;
const LIST_TOP: f32 = 136.0;
const ROW_H: f32 = 44.0;
const ROWS: usize = 11;
/// The rows shown over the action bar, and the bar's top: 22 under the tenth row and 20
/// over the foot's line, as the design puts it (one line always, so the box never grows).
const ROWS_OVER_BAR: usize = 10;
const BAR_TOP: f32 = 598.0;
const ABOUT_LEFT: f32 = 800.0;
const FOOT_LINE: f32 = 652.0;
/// The middle of the foot's text.
const FOOT_TEXT: f32 = 674.0;


/// The action bar's measures in units (the design's px on a 1200 px panel, near enough the
/// box's 1180): its height, the room between its places, between the save button's two
/// parts, a pill's padding left and right of its label and the chevron (8 by 5) with its gap.
const BAR_H: f32 = 34.0;
const BAR_GAP: f32 = 10.0;
const SPLIT_GAP: f32 = 1.5;
const CHEVRON_W: f32 = 8.0;
const CHEVRON_H: f32 = 5.0;
/// A bar menu: its room over the bar, padding, an entry's height and inner padding, a
/// divider's height (1 and 5 above and under), the header's, the profiles' dot and the gap
/// after it.
const MENU_OFFSET: f32 = 8.0;
const MENU_PAD: f32 = 6.0;
const ENTRY_H: f32 = 34.0;
const ENTRY_PAD: f32 = 12.0;
const DIVIDER_H: f32 = 11.0;
const HEADER_H: f32 = 26.0;
const DOT: f32 = 6.0;
const DOT_GAP: f32 = 9.0;

/// The scale and size of the box for a picture `height` lines high: pixels a unit (1 at 1080
/// lines), and the box's width and height.
fn layout(height: u32) -> (f32, u32, u32) {
    let k = layout_scale(ui_scale(height.max(1))) as f32 / 117.0;
    (k, (BOX_W * k).round() as u32, (BOX_H * k).round() as u32)
}

/// The column's width in units (about 30% of a 16:9 output at the default size).
const DOCK_W: f32 = 560.0;
/// How far the column's search row moves the tabs and the list down.
const DOCK_SEARCH: f32 = 40.0;

/// Where the box's parts sit, in units: the middle box (the constants above) or the column.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Geo {
    dock: bool,
    w: f32,
    h: f32,
    list_right: f32,
    list_top: f32,
    rows: usize,
    rows_over_bar: usize,
    /// The bar's line (the right group's in the column), and the menus' line.
    bar_top: f32,
    menus_top: f32,
    about_left: f32,
    about_top: f32,
    foot_line: f32,
    foot_text: f32,
    /// How far the tabs and everything under them move down.
    shift: f32,
}

impl Geo {
    fn boxed() -> Self {
        Geo {
            dock: false,
            w: BOX_W,
            h: BOX_H,
            list_right: LIST_RIGHT,
            list_top: LIST_TOP,
            rows: ROWS,
            rows_over_bar: ROWS_OVER_BAR,
            bar_top: BAR_TOP,
            menus_top: BAR_TOP,
            about_left: ABOUT_LEFT,
            about_top: 140.0,
            foot_line: FOOT_LINE,
            foot_text: FOOT_TEXT,
            shift: 0.0,
        }
    }

    /// The column for an output `out_h` units high: the search on its own row, the list over
    /// the description, the bar on two lines over the foot.
    fn docked(out_h: f32) -> Self {
        let h = out_h.max(BOX_H);
        // No foot line: the note sits over the buttons, the Tools link beside the
        // lower line's buttons, so the foot is two lines (anth_iv, 12-17).
        let foot_line = h;
        let bar_top = h - 52.0;
        let menus_top = bar_top - 44.0;
        let list_top = LIST_TOP + DOCK_SEARCH;
        // The list takes a little over half of what is between the tabs and the bar.
        let room = menus_top - 12.0 - list_top;
        let rows = ((room * 0.55 / ROW_H).floor() as usize).max(4);
        Geo {
            dock: true,
            w: DOCK_W,
            h,
            list_right: DOCK_W - 40.0,
            list_top,
            rows,
            rows_over_bar: rows,
            bar_top,
            menus_top,
            about_left: LIST_LEFT,
            about_top: list_top + rows as f32 * ROW_H + 24.0,
            foot_line,
            foot_text: foot_line + 22.0,
            shift: DOCK_SEARCH,
        }
    }
}

/// The column's rows when the box last painted was the column (0: the middle box).
static DOCK_ROWS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The first row shown of `total` so that `at` shows, with a row of context under it when
/// there is one, `shown` rows at once.
fn first_shown(at: usize, total: usize, shown: usize) -> usize {
    if total <= shown {
        0
    } else {
        (at + 2).saturating_sub(shown).min(total - shown)
    }
}

/// The list's first row: where the menu left it while the picked row is on it (hovering a
/// row, or the wheel, never moves the list), else the least move that shows the picked row.
pub fn list_top(top: Option<(usize, bool)>, at: Option<usize>, total: usize, shown: usize) -> usize {
    let most = total.saturating_sub(shown);
    // The bar has the focus (no row picked): the list stays where it is.
    let Some(at) = at else { return top.map_or(0, |(t, _)| t.min(most)) };
    match top {
        None => first_shown(at, total, shown),
        Some((t, free)) => {
            let t = t.min(most);
            if free || (at >= t && at < t + shown) {
                t
            } else if at < t {
                at
            } else {
                first_shown(at, total, shown)
            }
        }
    }
}

/// How many list rows a box shows: fewer when the action bar sits under the list.
pub fn rows_shown(has_bar: bool) -> usize {
    match DOCK_ROWS.load(std::sync::atomic::Ordering::Relaxed) {
        0 => if has_bar { ROWS_OVER_BAR } else { ROWS },
        rows => rows,
    }
}

/// The list as last painted: its tab, first row, rows in all and rows shown.
pub fn painted_list() -> Option<(usize, usize, usize, usize)> {
    LAST.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|h| h.list)
}

/// What lies under a point of the box (a click): a tab, a row of [`MenuView::rows`] (and
/// whether on its arrow that steps back), an answer to the reset question, a place on the
/// action bar, an entry (of [`BarMenu::lines`]) of the menu open, or anything else while a
/// menu is open (which only closes it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    More,
    Optimize,
    Expert,
    Search,
    Preset(usize),
    Tab(usize),
    /// A row: `back` on its `<` arrow or left half of its value, `control` on its value / toggle / button area,
    /// `tag` on the tags before its value.
    Row { row: usize, back: bool, control: bool, tag: bool },
    /// A value in the right-hand description values list (index into [`MenuView::values`]).
    Value(usize),
    /// A click on the list scrollbar track (`0..=1000` permille from top to bottom).
    Scrollbar(u16),
    Answer(bool),
    /// A key of the text box's keyboard.
    Key(usize),
    Bar(BarSpot),
    Entry(usize),
    OffMenu,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RowHit {
    row: usize,
    rect: [u32; 4],
    /// Left arrow `<` span (x, from the box's left).
    back_arrow: Option<(u32, u32)>,
    /// Left half of the choice value span (x, from the box's left).
    back_value: Option<(u32, u32)>,
    /// Value / switch / action pill span (x, from the box's left).
    control: Option<(u32, u32)>,
    /// Tags span before the value (x, from the box's left).
    tag: Option<(u32, u32)>,
}

/// Where the parts of the box last painted are, in pixels of the output, and the output's
/// size: what a click is tested against ([`hit_at`]).
#[derive(Clone, Debug, Default, PartialEq)]
struct Hits {
    output: (u32, u32),
    /// The box's place in the output (its upper left corner), as the overlay puts a picture
    /// in the middle.
    at: (u32, u32),
    window:Option<[u32;4]>,
    shortcuts: Vec<(Hit, [u32; 4])>,
    tabs: Vec<(usize, [u32; 4])>,
    /// Each painted row and its clickable horizontal spans.
    rows: Vec<RowHit>,
    /// Each painted value entry in the right-hand description panel.
    values: Vec<(usize, [u32; 4])>,
    /// The list scrollbar track rect when the list overflows.
    scrollbar: Option<[u32; 4]>,
    answers: Vec<(bool, [u32; 4])>,
    /// The text box's keys; while it is open nothing else takes a click.
    keys: Vec<(usize, [u32; 4])>,
    typing: bool,
    /// The list: its tab, first row, rows in all and rows shown ([`painted_list`]).
    list: (usize, usize, usize, usize),
    /// The action bar's places, the open menu's entries (by line) and the menu's panel.
    bar: Vec<(BarSpot, [u32; 4])>,
    entries: Vec<(usize, [u32; 4])>,
    menu: Option<[u32; 4]>,
}

static LAST: Mutex<Option<Hits>> = Mutex::new(None);

/// Keeps `hits` as the places clicks are tested against ([`hit_at`]).
fn keep_places(hits: Hits) {
    *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some(hits);
}

fn inside(r: [u32; 4], (x, y): (u32, u32)) -> bool {
    x >= r[0] && x < r[2] && y >= r[1] && y < r[3]
}

/// The size of the output the menu was last painted for: what the mouse's place in the window
/// is scaled to. None before the first painting.
pub fn painted_output() -> Option<(u32, u32)> {
    LAST.lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|h| h.output)
}

/// What of the box last painted lies at `(x, y)` in the output's pixels.
pub fn hit_at(point: (u32, u32)) -> Option<Hit> {
    LAST.lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()?
        .hit(point)
}

impl Hits {
    fn hit(&self, (x, y): (u32, u32)) -> Option<Hit> {
        let h = self;
        let Some(at) = x.checked_sub(h.at.0).zip(y.checked_sub(h.at.1)) else {
            return h.menu.map(|_| Hit::OffMenu);
        };
        if h.typing {
            return h.keys.iter().find(|(_, r)| inside(*r, at)).map(|(k, _)| Hit::Key(*k));
        }
        if let Some((yes, _)) = h.answers.iter().find(|(_, r)| inside(*r, at)) {
            return Some(Hit::Answer(*yes));
        }
        if !h.answers.is_empty() {
            // The question takes every click while it stands.
            return None;
        }
        // An open menu sits over the list and takes its clicks first; its trigger still
        // answers (a second click closes it, another trigger's opens that one instead), and
        // anywhere else only closes it.
        if let Some(menu) = h.menu {
            if let Some((line, _)) = h.entries.iter().find(|(_, r)| inside(*r, at)) {
                return Some(Hit::Entry(*line));
            }
            if inside(menu, at) {
                return None;
            }
            // The simple footer's triggers answer like the bar's.
            if let Some((hit, _)) = h.shortcuts.iter().find(|(hit, r)| matches!(hit, Hit::Bar(_)) && inside(*r, at)) {
                return Some(*hit);
            }
            return Some(h.bar.iter().find(|(_, r)| inside(*r, at)).map_or(Hit::OffMenu, |(spot, _)| Hit::Bar(*spot)));
        }
        if let Some((hit, _)) = h.shortcuts.iter().find(|(_, r)| inside(*r, at)) {
            return Some(*hit);
        }
        if let Some((spot, _)) = h.bar.iter().find(|(_, r)| inside(*r, at)) {
            return Some(Hit::Bar(*spot));
        }
        if let Some((tab, _)) = h.tabs.iter().find(|(_, r)| inside(*r, at)) {
            return Some(Hit::Tab(*tab));
        }
        if let Some((value, _)) = h.values.iter().find(|(_, r)| inside(*r, at)) {
            return Some(Hit::Value(*value));
        }
        if let Some(track) = h.scrollbar
            && inside(track, at)
        {
            let span = track[3].saturating_sub(track[1]).max(1);
            let permille = ((u64::from(at.1.saturating_sub(track[1])) * 1000) / u64::from(span)).min(1000) as u16;
            return Some(Hit::Scrollbar(permille));
        }
        let row = h.rows.iter().find(|r| inside(r.rect, at))?;
        let in_span = |span: Option<(u32, u32)>| span.is_some_and(|(l, r)| at.0 >= l && at.0 < r);
        Some(Hit::Row {
            row: row.row,
            back: in_span(row.back_arrow) || in_span(row.back_value),
            control: in_span(row.control),
            tag: in_span(row.tag),
        })
    }
}

/// Forgets where the box was (it is closed): no click lands on it, and highlight springs reset.
pub fn forget() {
    *LAST.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *MOTION.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// The colour of a value of `tone`.
fn tone_colour(tone: Tone) -> Rgb {
    match tone {
        Tone::On => theme::MINT,
        Tone::Off => theme::MUTED,
        Tone::Choice => theme::CYAN,
        Tone::Plain => theme::TEXT,
    }
}

/// `text` broken into lines at most `room` pixels wide in `face`: its words, and each Chinese
/// character on its own (Chinese has no spaces between words).
fn wrapped(c: &mut Canvas, text: &str, face: Face, room: i32) -> Vec<String> {
    let wide = |ch: char| {
        ('\u{3000}'..='\u{9fff}').contains(&ch) || ('\u{ff00}'..='\u{ffef}').contains(&ch)
    };
    let mut pieces: Vec<(String, bool)> = Vec::new();
    for word in text.split_whitespace() {
        let mut spaced = true;
        let mut run = String::new();
        for ch in word.chars() {
            if wide(ch) {
                if !run.is_empty() {
                    pieces.push((std::mem::take(&mut run), spaced));
                    spaced = false;
                }
                pieces.push((ch.to_string(), spaced));
                spaced = false;
            } else {
                run.push(ch);
            }
        }
        if !run.is_empty() {
            pieces.push((run, spaced));
        }
    }
    let mut lines = Vec::new();
    let mut line = String::new();
    for (word, spaced) in pieces {
        let tried = match (line.is_empty(), spaced) {
            (true, _) => word.clone(),
            (false, true) => format!("{line} {word}"),
            (false, false) => format!("{line}{word}"),
        };
        if !line.is_empty() && c.text_width(&tried, face) > room {
            lines.push(std::mem::replace(&mut line, word));
        } else {
            line = tried;
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// `text` as it is when it is at most `room` pixels wide in `face`, else cut short and ended
/// with "\u{2026}".
/// `text` split at a space into a first line that fits `room` (as many words as fit) and the
/// rest; a single word too long is cut where it fills the line.
fn two_lines(c: &mut Canvas, text: &str, face: Face, room: i32) -> (String, String) {
    let words: Vec<&str> = text.split(' ').collect();
    let mut first = String::new();
    for (n, word) in words.iter().enumerate() {
        let tried = if first.is_empty() { (*word).to_owned() } else { format!("{first} {word}") };
        if c.text_size(&tried, face).0 > room {
            if first.is_empty() {
                // At least one character, so that the rest gets shorter.
                let end = c.fitted(word, face, room).len().max(word.chars().next().map_or(0, char::len_utf8));
                return (word[..end].to_owned(), format!("{}{}", &word[end..], words[n + 1..].iter().map(|w| format!(" {w}")).collect::<String>()));
            }
            return (first, words[n..].join(" "));
        }
        first = tried;
    }
    (first, String::new())
}

fn cut(c: &mut Canvas, text: &str, face: Face, room: i32) -> String {
    if c.text_width(text, face) <= room {
        return text.to_owned();
    }
    let mark = c.text_width("\u{2026}", face);
    let mut keep = c.fitted(text, face, room - mark).trim_end();
    loop {
        let shown = format!("{keep}\u{2026}");
        if c.text_width(&shown, face) <= room {
            return shown;
        }
        match keep.char_indices().next_back() {
            Some((at, _)) => keep = keep[..at].trim_end(),
            None => return String::new(),
        }
    }
}

/// The action bar laid out: each place's left and right in units, the faces of its labels,
/// and the zip link's label as drawn.
struct BarPlaces {
    /// Each place: its left and right, and its line's top.
    spots: Vec<(BarSpot, f32, f32, f32)>,
    bold: Face,
    plain: Face,
    zip: String,
    /// The box's width (a menu stays inside it).
    box_w: f32,
}

impl BarPlaces {
    fn of(&self, spot: BarSpot) -> (f32, f32) {
        self.spots.iter().find(|s| s.0 == spot).map_or((0.0, 0.0), |s| (s.1, s.2))
    }

    /// The top of `spot`'s line.
    fn top_of(&self, spot: BarSpot) -> f32 {
        self.spots.iter().find(|s| s.0 == spot).map_or(BAR_TOP, |s| s.3)
    }
}

/// Lays `bar` out on one line under the list, at scale `k` with the text at `text` times its
/// size: the triggers from the left, the zip link, CLOSE and the save button from the
/// right. The bar never wraps (a second line ran into the foot and the NOW card), so a large
/// text or long words take a smaller face first, as the tabs do, and only past the smallest
/// is the zip link's label cut. Measured with `c`'s fonts only (any canvas will do).
fn place_bar(c: &mut Canvas, bar: &ActionBar, text: f32, k: f32, g: &Geo) -> BarPlaces {
    let room = g.w - 2.0 * LIST_LEFT;
    let mut size = 13.0 * text.clamp(0.8, 1.6);
    loop {
        let face = |bold: bool| Face::ui(((size * k).round() as u32).max(8), bold);
        let (bold, plain) = (face(true), face(false));
        let mut wide = |text: &str, face: Face| c.text_width(text, face) as f32 / k;
        // A trigger: 17 left of its label, 15 right of the chevron, 9 between.
        let trigger = |label: f32| 17.0 + label + 9.0 + CHEVRON_W + 15.0;
        let mut widths: Vec<(BarSpot, f32)> = Vec::with_capacity(bar.menus.len() + 4);
        for (i, menu) in bar.menus.iter().enumerate() {
            let label = match &menu.prefix {
                Some(prefix) => wide(prefix, plain) + 5.0 + wide(&menu.label, bold),
                None => wide(&menu.label, bold),
            };
            widths.push((BarSpot::Menu(i), trigger(label)));
        }
        // The right group starts at the zip link.
        let zip_at = widths.len();
        widths.extend([
            (BarSpot::Zip, 12.0 + wide(&bar.zip, plain)),
            (BarSpot::Close, 20.0 + wide(&bar.close, bold)),
            (BarSpot::Save, 34.0 + wide(&bar.save, bold)),
            (BarSpot::SaveMore, 11.0 + CHEVRON_W + 14.0),
        ]);
        // A gap of 10 between each two neighbours (the flexible one between the groups at
        // least that), but the split's between the save button's two parts.
        let gaps = (widths.len() - 2) as f32 * BAR_GAP + SPLIT_GAP;
        // The column puts the two groups on two lines: the wider one must fit.
        let need = if g.dock {
            let left = widths[..zip_at].iter().map(|w| w.1).sum::<f32>() + zip_at.saturating_sub(1) as f32 * BAR_GAP;
            let right = widths[zip_at..].iter().map(|w| w.1).sum::<f32>() + 2.0 * BAR_GAP + SPLIT_GAP;
            left.max(right)
        } else {
            widths.iter().map(|w| w.1).sum::<f32>() + gaps
        };
        if need > room && size > 9.0 {
            size -= 0.5;
            continue;
        }
        let mut zip = bar.zip.clone();
        if need > room {
            let keep = widths[zip_at].1 - 12.0 - (need - room);
            zip = cut(c, &bar.zip, plain, (keep * k) as i32);
            widths[zip_at].1 = 12.0 + c.text_width(&zip, plain) as f32 / k;
        }
        let mut spots = Vec::with_capacity(widths.len());
        let mut x = LIST_LEFT;
        for &(spot, w) in &widths[..zip_at] {
            spots.push((spot, x, x + w, g.menus_top));
            x += w + BAR_GAP;
        }
        let mut x = g.w - LIST_LEFT;
        for &(spot, w) in widths[zip_at..].iter().rev() {
            spots.push((spot, x - w, x, g.bar_top));
            x -= w + if spot == BarSpot::SaveMore { SPLIT_GAP } else { BAR_GAP };
        }
        spots.sort_by(|a, b| a.3.total_cmp(&b.3).then(a.1.total_cmp(&b.1)));
        return BarPlaces { spots, bold, plain, zip, box_w: g.w };
    }
}

/// A solid triangle pointing up, `w` wide and `h` high, its middle at `(cx, cy)`; in pixels.
fn chevron_up(c: &mut Canvas, (cx, cy): (f32, f32), (w, h): (f32, f32), colour: Rgb) {
    let top = cy - h / 2.0;
    for py in top.floor() as i32..(top + h).ceil() as i32 {
        let (y0, y1) = ((py as f32).max(top), ((py + 1) as f32).min(top + h));
        let half = w / 2.0 * (((y0 + y1) / 2.0 - top) / h).clamp(0.0, 1.0);
        c.shade((cx - half, y0, cx + half, y1), colour, colour, 1.0, 1.0);
    }
}

/// A pill cut in two: rounded at the left end only (`left_end`) or the right only, the
/// colour running from `from` to `to` across it, over what is there by `alpha`; in pixels.
fn half_pill(c: &mut Canvas, (x0, y0, x1, y1): (f32, f32, f32, f32), left_end: bool, (from, to): (Rgb, Rgb), alpha: f32) {
    let r = (y1 - y0) / 2.0;
    let at = |x: f32| mix(from, to, (x - x0) / (x1 - x0).max(1.0));
    if left_end {
        c.round_rect((x0, y0, x0 + 2.0 * r, y1), r, from, at(x0 + 2.0 * r), alpha, None);
        c.shade((x0 + r, y0, x1, y1), at(x0 + r), to, alpha, alpha);
    } else {
        c.round_rect((x1 - 2.0 * r, y0, x1, y1), r, at(x1 - 2.0 * r), to, alpha, None);
        c.shade((x0, y0, x1 - r, y1), from, at(x1 - r), alpha, alpha);
    }
}

/// Paints the action bar where `places` put it, and keeps where its places are.
fn draw_bar(c: &mut Canvas, bar: &ActionBar, places: &BarPlaces, k: f32, hits: &mut Hits) {
    let p = |x: f32| x * k;
    let open = bar.open.as_ref().map(|m| m.from);
    // The focus (or a menu open from it): the place turns into a solid light pill with dark
    // ink. A faint white wash (the first design's hover) could not be told from the rest.
    let lit = |spot: BarSpot| bar.focus == Some(spot) || open == Some(spot);
    let ink = |spot: BarSpot| if lit(spot) { theme::BG } else { theme::TEXT };
    let pill = BAR_H / 2.0;
    for &(spot, x0, x1, y0) in &places.spots {
        let y1 = y0 + BAR_H;
        let mid = p(y0 + BAR_H / 2.0).round() as i32;
        hits.bar.push((spot, [p(x0).round() as u32, p(y0).round() as u32, p(x1).round() as u32, p(y1).round() as u32]));
        let rect = (p(x0), p(y0), p(x1), p(y1));
        match spot {
            BarSpot::Menu(i) => {
                let Some(menu) = bar.menus.get(i) else { continue };
                if lit(spot) {
                    c.round_rect(rect, p(pill), theme::TEXT, theme::TEXT, 1.0, None);
                } else {
                    c.pill(rect, p(pill), theme::ROW_HI, 0.92, theme::WHITE, 0.14);
                }
                let mut x = p(x0 + 17.0).round() as i32;
                if let Some(prefix) = &menu.prefix {
                    let prefix_ink = if lit(spot) { theme::BORDER } else { theme::MUTED };
                    x += c.text_mid(x, mid, prefix, places.plain, prefix_ink, false) + p(5.0).round() as i32;
                }
                c.text_mid(x, mid, &menu.label, places.bold, ink(spot), false);
                let cx = x1 - 15.0 - CHEVRON_W / 2.0;
                chevron_up(c, (p(cx), p(y0 + BAR_H / 2.0)), (p(CHEVRON_W), p(CHEVRON_H)), ink(spot));
            }
            BarSpot::Zip | BarSpot::Close => {
                let (label, face, pad) = if spot == BarSpot::Zip { (&places.zip, places.plain, 6.0) } else { (&bar.close, places.bold, 10.0) };
                let revert_draft = spot == BarSpot::Close && label.to_ascii_uppercase().contains("REVERT");
                if lit(spot) {
                    c.round_rect(rect, p(pill), theme::TEXT, theme::TEXT, 1.0, None);
                } else if revert_draft {
                    c.pill(rect, p(pill), theme::AMBER, 0.14, theme::AMBER, 0.55);
                } else if spot == BarSpot::Close {
                    c.pill(rect, p(pill), theme::GRAPH_BG, 0.75, theme::WHITE, 0.09);
                }
                let text_col = if lit(spot) {
                    theme::BG
                } else if revert_draft {
                    theme::AMBER
                } else {
                    ink(spot)
                };
                let w = c.text_mid(p(x0 + pad).round() as i32, mid, label, face, text_col, false);
                // The link is underlined subtly; CLOSE has no line.
                if spot == BarSpot::Zip {
                    let under = mid as f32 + face.px as f32 * 0.45 + p(2.0);
                    let left = p(x0 + pad).round();
                    c.shade((left, under, left + w as f32, under + p(1.0).max(1.0)), ink(spot), ink(spot), 0.55, 0.55);
                }
            }
            BarSpot::Save | BarSpot::SaveMore => {
                let left_end = spot == BarSpot::Save;
                let fill = if lit(spot) { theme::WHITE } else { theme::PINK };
                let ends = (fill, fill);
                half_pill(c, rect, left_end, ends, 1.0);
                if spot == BarSpot::Save {
                    c.text_mid(p(x0 + 19.0).round() as i32, mid, &bar.save, places.bold, theme::BG, false);
                } else {
                    let cx = x0 + 11.0 + CHEVRON_W / 2.0;
                    chevron_up(c, (p(cx), p(y0 + BAR_H / 2.0)), (p(CHEVRON_W), p(CHEVRON_H)), theme::BG);
                }
            }
        }
    }
}

/// The open menu's panel in units (left, top, right, bottom) and where each of its lines
/// starts: over its trigger, left edges lined up (the save menu's right edge with the save
/// button's), `MENU_OFFSET` over the bar, as wide as its widest entry and at least its
/// `min_width`.
fn place_menu(c: &mut Canvas, menu: &BarMenu, places: &BarPlaces, faces: (Face, Face, Face), k: f32) -> ((f32, f32, f32, f32), Vec<f32>) {
    let (entry, hint, header) = faces;
    let least = menu.min_width;
    let mut wide = |text: &str, face: Face| c.text_width(text, face) as f32 / k;
    let mut inner = menu.header.as_deref().map_or(0.0, |h| 2.0 * ENTRY_PAD + wide(h, header));
    for line in &menu.lines {
        if let BarLine::Entry { label, hint: said, look } = line {
            let indent = if matches!(look, EntryLook::Radio(_) | EntryLook::UnderRadios) { DOT + DOT_GAP } else { 0.0 };
            let right = if said.is_empty() { 0.0 } else { 24.0 + wide(said, hint) };
            inner = inner.max(2.0 * ENTRY_PAD + indent + wide(label, entry) + right);
        }
    }
    let width = (inner + 2.0 * MENU_PAD).max(least).min(places.box_w - 16.0);
    let mut tops = Vec::with_capacity(menu.lines.len());
    let mut y = MENU_PAD + if menu.header.is_some() { HEADER_H } else { 0.0 };
    for line in &menu.lines {
        tops.push(y);
        y += if matches!(line, BarLine::Divider) { DIVIDER_H } else { ENTRY_H };
    }
    let height = y + MENU_PAD;
    let (tx0, tx1) = places.of(menu.from);
    let x0 = if menu.from == BarSpot::SaveMore { tx1 - width } else { tx0 };
    let x0 = x0.clamp(8.0, places.box_w - 8.0 - width);
    // Over the bar's top line (the column's menus' line).
    let bottom = places.spots.iter().map(|s| s.3).fold(places.top_of(menu.from), f32::min) - MENU_OFFSET;
    let top = bottom - height;
    (
        (x0, top, x0 + width, bottom),
        tops.into_iter().map(|t| top + t).collect(),
    )
}

/// A bar menu's faces at the text's scale: its entries, their hints and its header.
fn menu_faces(text: f32, k: f32) -> (Face, Face, Face) {
    let face = |size: f32| Face::ui(((size * text.clamp(0.8, 1.6) * k).round() as u32).max(8), false);
    (face(13.0), face(12.0), face(11.0))
}

/// Paints the open menu over everything under it, and keeps where its entries are.
fn draw_menu(c: &mut Canvas, menu: &BarMenu, places: &BarPlaces, text: f32, k: f32, hits: &mut Hits) {
    let p = |x: f32| x * k;
    let (entry, hint, header) = menu_faces(text, k);
    let ((x0, y0, x1, y1), tops) = place_menu(c, menu, places, (entry, hint, header), k);
    let rect = |a: f32, b: f32, cc: f32, d: f32| [p(a).round() as u32, p(b).round() as u32, p(cc).round() as u32, p(d).round() as u32];
    hits.menu = Some(rect(x0, y0, x1, y1));
    c.round_rect((p(x0), p(y0), p(x1), p(y1)), p(10.0), theme::MENU_BG, theme::MENU_BG, 1.0, None);
    c.hairline_rect((p(x0), p(y0), p(x1), p(y1)), p(10.0), theme::WHITE, 0.14);
    if let Some(title) = &menu.header {
        let mid = p(y0 + MENU_PAD + 6.0 + (HEADER_H - 10.0) / 2.0).round() as i32;
        c.text_mid(p(x0 + MENU_PAD + ENTRY_PAD).round() as i32, mid, title, header, theme::MUTED, false);
    }
    let (ex0, ex1) = (x0 + MENU_PAD, x1 - MENU_PAD);
    for (n, (line, &top)) in menu.lines.iter().zip(&tops).enumerate() {
        let BarLine::Entry { label, hint: said, look } = line else {
            let y = p(top + 5.0);
            c.shade((p(ex0 + 6.0), y, p(ex1 - 6.0), y + p(1.0).max(1.0)), theme::WHITE, theme::WHITE, 0.08, 0.08);
            continue;
        };
        hits.entries.push((n, rect(ex0, top, ex1, top + ENTRY_H)));
        let mid = p(top + ENTRY_H / 2.0).round() as i32;
        let warn = *look == EntryLook::Warn;
        if menu.focus == Some(n) {
            let r = (p(ex0), p(top), p(ex1), p(top + ENTRY_H));
            if warn {
                c.pill(r, p(6.0), theme::CORAL, 0.16, theme::CORAL, 0.30);
            } else {
                c.pill(r, p(6.0), theme::WHITE, 0.08, theme::WHITE, 0.12);
            }
        }
        let mut x = ex0 + ENTRY_PAD;
        match look {
            EntryLook::Radio(on) => {
                if *on {
                    let cy = top + ENTRY_H / 2.0;
                    c.round_rect((p(x), p(cy - DOT / 2.0), p(x + DOT), p(cy + DOT / 2.0)), p(DOT / 2.0), theme::PINK, theme::PINK, 1.0, None);
                }
                x += DOT + DOT_GAP;
            }
            EntryLook::UnderRadios => x += DOT + DOT_GAP,
            EntryLook::Plain | EntryLook::Warn => {}
        }
        c.text_mid(p(x).round() as i32, mid, label, entry, if warn { theme::AMBER } else { theme::TEXT }, false);
        if !said.is_empty() {
            c.text_mid(p(ex1 - ENTRY_PAD).round() as i32, mid, said, hint, theme::LABEL, true);
        }
    }
}

/// The box's picture for a picture `height` lines high: its size and the canvas.
#[allow(dead_code)]
fn render(v: &MenuView, height: u32) -> Option<(Canvas, Hits)> {
    render_in(v, height, height)
}

/// [`render`] on an output `out_h` pixels high (the column takes its whole height).
fn render_in(v: &MenuView, height: u32, out_h: u32) -> Option<(Canvas, Hits)> {
    let (k, width, box_h) = layout(height);
    let g = if v.dock { Geo::docked(out_h as f32 / k) } else { Geo::boxed() };
    DOCK_ROWS.store(if g.dock { g.rows } else { 0 }, std::sync::atomic::Ordering::Relaxed);
    let (width, box_h) = if g.dock { ((g.w * k).round() as u32, out_h.max(1)) } else { (width, box_h) };
    let rect = |x0: f32, y0: f32, x1: f32, y1: f32| {
        [
            (x0 * k).round().max(0.0) as u32,
            (y0 * k).round().max(0.0) as u32,
            (x1 * k).round() as u32,
            (y1 * k).round() as u32,
        ]
    };
    let p = |x: f32| x * k;
    let px = |x: f32| (x * k).round() as i32;
    let font = |size: f32, bold: bool| {
        Face::ui(
            ((size * v.text.clamp(0.8, 1.6) * k).round() as u32).max(8),
            bold,
        )
    };
    let mono = |size: f32, bold: bool| {
        Face::mono(
            ((size * v.text.clamp(0.8, 1.6) * k).round() as u32).max(8),
            bold,
        )
    };
    let mut c = Canvas::new(width, box_h)?;
    let mut hits = Hits::default();
    let (w, h) = (g.w, g.h);
    let hair = p(1.0).max(1.0);
    let now = Instant::now();

    // 2027 Solstice Obsidian Pro canvas (#07080A) + subtle elevated header band + 1px top specular hairline.
    c.clear(theme::BG);
    c.shade((0.0, 0.0, p(w), p(74.0 + g.shift)), theme::GRAPH_BG, theme::BG, 0.65, 0.20);
    c.top_specular(1.0, p(18.0), p(w - 18.0), theme::PINK);

    // Solstice VI Solar-Eclipse Emblem + crisp obsidian title.
    c.draw_solstice_emblem(p(48.0), p(44.0), p(15.0));
    c.text_mid(
        px(80.0),
        px(44.0),
        &v.title,
        font(28.0, true),
        theme::TEXT,
        false,
    );
    // Search capsule right of the title.
    let title_end = px(80.0) + c.text_size(&v.title, font(28.0, true)).0;
    let (sx0, sx1, sy0, sy1) = if g.dock {
        (px(LIST_LEFT), px(w - LIST_LEFT), px(72.0), px(104.0))
    } else {
        (title_end + px(24.0), title_end + px(24.0) + px(280.0), px(28.0), px(60.0))
    };
    let searching = v.search.is_some();
    let srect = (sx0 as f32, sy0 as f32, sx1 as f32, sy1 as f32);
    c.pill(
        srect,
        p(8.0),
        if searching { theme::ROW_HI } else { theme::GRAPH_BG },
        1.0,
        if searching { theme::PINK } else { theme::WHITE },
        if searching { 0.72 } else { 0.09 },
    );
    let search_face = font(15.0, false);
    let (said, ink) = match &v.search {
        Some(words) => (format!("{words}|"), theme::TEXT),
        None => (v.search_hint.clone(), theme::MUTED),
    };
    let said = cut(&mut c, &said, search_face, sx1 - sx0 - px(26.0));
    c.text_mid(sx0 + px(13.0), (sy0 + sy1) / 2, &said, search_face, ink, false);
    hits.shortcuts.push((Hit::Search, [sx0 as u32, sy0 as u32, sx1 as u32, sy1 as u32]));
    let switch = w - 74.0;
    let caption = font(14.5, true);
    let label = cut(&mut c, &v.expert_label, caption, px(135.0));
    let tw = c.text_mid(px(switch - 10.0), px(44.0), &label, caption, if v.expert { theme::TEXT } else { theme::LABEL }, true);
    if v.shortcut == Some(Hit::Expert) {
        c.hairline_rect((p(switch - 4.0), p(30.0), p(switch + 42.0), p(58.0)), p(14.0), theme::WHITE, 0.65);
    }
    if v.expert {
        c.round_rect((p(switch), p(34.0), p(switch + 38.0), p(54.0)), p(10.0), theme::PINK, theme::PINK, 1.0, None);
    } else {
        c.pill((p(switch), p(34.0), p(switch + 38.0), p(54.0)), p(10.0), theme::GRAPH_BG, 1.0, theme::WHITE, 0.14);
    }
    let knob = switch + if v.expert { 21.0 } else { 3.0 };
    let ink = if v.expert { theme::BG } else { theme::LABEL };
    c.round_rect((p(knob), p(37.0), p(knob + 14.0), p(51.0)), p(7.0), ink, ink, 1.0, None);
    let end = px(switch - 34.0) - tw;
    hits.shortcuts.push((Hit::Expert, rect(end as f32 / k + 20.0, 26.0, w - 26.0, 62.0)));
    let hint_room = if g.dock { 0 } else { end - sx1 - px(16.0) };
    let hint_face = [13.5, 12.5, 11.5]
        .into_iter()
        .map(|size| font(size, false))
        .find(|&face| c.text_size(&v.hint, face).0 <= hint_room)
        .unwrap_or(font(11.5, false));
    if hint_room > 0 {
        let hint = cut(&mut c, &v.hint, hint_face, hint_room);
        c.text_mid(end, px(44.0), &hint, hint_face, theme::MUTED, true);
    }

    // Tab strip with refined obsidian keycaps & spring-gliding active pill indicator.
    let (tab_top, tab_bottom) = (78.0 + g.shift, 112.0 + g.shift);
    let tab_mid = px((tab_top + tab_bottom) / 2.0);
    let n = v.tabs.len().max(1);
    let keycap_face = mono(12.5, true);
    for (x0, key, to) in [
        (30.0, v.prev_key.as_str(), (v.tab.min(n - 1) + n - 1) % n),
        (w - 60.0, v.next_key.as_str(), (v.tab.min(n - 1) + 1) % n),
    ] {
        hits.tabs
            .push((to, rect(x0, tab_top, x0 + 30.0, tab_bottom)));
        c.pill(
            (p(x0), p(tab_top + 6.0), p(x0 + 30.0), p(tab_bottom - 6.0)),
            p(6.0),
            theme::ROW_HI,
            1.0,
            theme::WHITE,
            0.13,
        );
        let kw = c.text_size(key, keycap_face).0;
        c.text_mid(
            px(x0 + 15.0) - kw / 2,
            tab_mid,
            key,
            keycap_face,
            theme::TEXT,
            false,
        );
    }
    let (first, last) = (70.0, w - 70.0);
    let only = g.dock.then(|| v.tab.min(n - 1));
    let slots: Vec<usize> = match only {
        Some(at) => {
            let face = font(16.0, true);
            let mut need = |i: usize| c.text_size(&v.tabs[i], face).0 as f32 / k + 18.0;
            (1..=n.min(3))
                .rev()
                .map(|count| {
                    let start = at.saturating_sub(if count >= 3 { 1 } else { 0 }).min(n - count);
                    (start..start + count).collect::<Vec<usize>>()
                })
                .find(|run| run.iter().map(|&i| need(i)).sum::<f32>() <= last - first)
                .unwrap_or_else(|| vec![at])
        }
        None => Vec::new(),
    };
    let slot_of = |i: usize| slots.iter().position(|&s| s == i);
    let icon = if n <= 7 && only.is_none() { 22.0 } else { 0.0 };
    let tab_margin = 18.0 + icon;
    let mut size: f32 = if only.is_some() { 19.0 } else if n > 10 { 13.0 } else { 17.0 };
    let (face, mut widths) = loop {
        let face = font(size, true);
        let widths: Vec<f32> = v.tabs.iter().enumerate()
            .map(|(i, t)| if only.is_some() && slot_of(i).is_none() { 0.0 } else { c.text_size(t, face).0 as f32 / k + tab_margin })
            .collect();
        if widths.iter().sum::<f32>() <= last - first || size <= 11.0 {
            break (face, widths);
        }
        size -= 1.0;
    };
    let total: f32 = widths.iter().sum();
    if total <= last - first {
        let shown = if only.is_some() { slots.len().max(1) } else { n };
        let more = (last - first - total) / shown as f32;
        widths.iter_mut().filter(|w| **w > 0.0).for_each(|w| *w += more);
    } else {
        widths.iter_mut().for_each(|w| *w *= (last - first) / total);
    }
    // Precompute tab spans so the spring-gliding active tab pill draws cleanly beneath tab text.
    let mut tab_spans: Vec<(usize, f32, f32)> = Vec::with_capacity(v.tabs.len());
    let mut tx = first;
    for (i, _) in v.tabs.iter().enumerate() {
        let (x0, x1) = (tx, tx + widths[i]);
        tx = x1;
        if only.is_some() && slot_of(i).is_none() {
            continue;
        }
        tab_spans.push((i, x0, x1));
    }
    if let Some(&(_, ax0, ax1)) = tab_spans.iter().find(|&&(i, _, _)| i == v.tab) {
        let (gx0, gx1) = {
            let mut m_guard = MOTION.lock().unwrap_or_else(|e| e.into_inner());
            let m = m_guard.get_or_insert_with(MenuMotion::default);
            if m.last_dock != g.dock || m.last_tab.is_none() {
                m.tab_x0.snap(ax0, now);
                m.tab_x1.snap(ax1, now);
            } else {
                m.tab_x0.retarget(ax0, now);
                m.tab_x1.retarget(ax1, now);
            }
            (m.tab_x0.step(now), m.tab_x1.step(now))
        };
        c.pill(
            (p(gx0 + 2.0), p(tab_top + 1.0), p(gx1 - 2.0), p(tab_bottom - 1.0)),
            p(7.0),
            theme::ROW_HI,
            0.96,
            theme::WHITE,
            0.10,
        );
        let inset = ((gx1 - gx0) * 0.16).clamp(8.0, 26.0);
        c.round_rect(
            (p(gx0 + inset), p(tab_bottom - 2.5), p(gx1 - inset), p(tab_bottom)),
            p(1.25),
            theme::PINK,
            theme::PINK,
            0.95,
            None,
        );
    }
    for &(i, x0, x1) in &tab_spans {
        let name = &v.tabs[i];
        hits.tabs.push((i, rect(x0, tab_top, x1, tab_bottom)));
        if i != v.tab && v.hover_tab == Some(i) {
            c.pill(
                (p(x0 + 2.0), p(tab_top + 2.0), p(x1 - 2.0), p(tab_bottom - 2.0)),
                p(7.0),
                theme::WHITE,
                0.04,
                theme::WHITE,
                0.06,
            );
        }
        let name = cut(&mut c, name, face, px(x1 - x0 - 8.0 - icon));
        let tw = c.text_size(&name, face).0;
        let centre = px((x0 + x1 + icon) / 2.0) - tw / 2;
        if icon > 0.0 {
            let x = centre as f32 - p(15.0);
            let y = tab_mid as f32;
            let ink = if i == v.tab { theme::PINK } else if v.hover_tab == Some(i) { theme::TEXT } else { theme::MUTED };
            let mut box_at = |dx: f32, dy: f32, bw: f32, bh: f32, outline: bool| {
                c.round_rect((x + p(dx - bw / 2.0), y + p(dy - bh / 2.0), x + p(dx + bw / 2.0), y + p(dy + bh / 2.0)), p(1.4), ink, ink, 1.0, outline.then_some(hair));
            };
            match i {
                0 => for (dx, dy) in [(-3., -5.), (3., 0.), (-1., 5.)] { box_at(0., dy, 14., 1.5, false); box_at(dx, dy, 4., 4., false); },
                1 => { box_at(0., -2., 15., 10., true); box_at(0., 5., 9., 1.8, false); },
                2 => for (dx, dy) in [(0., -5.), (5., 0.), (-5., 0.), (0., 5.)] { box_at(dx, dy, 5., 5., false); },
                3 => { box_at(0., 0., 16., 11., true); box_at(-4., 0., 5., 1.5, false); box_at(-4., 0., 1.5, 5., false); box_at(4., 0., 3., 3., false); },
                4 => for dx in [-4., 4.] { for dy in [-4., 4.] { box_at(dx, dy, 6., 6., true); } },
                5 => for (dx, bh) in [(-5., 6.), (0., 14.), (5., 10.)] { box_at(dx, 6. - bh / 2., 3., bh, false); },
                _ => { box_at(0., 0., 13., 13., true); box_at(0., 0., 6., 6., false); }
            }
        }
        let fill = if i == v.tab { theme::TEXT } else if v.hover_tab == Some(i) { theme::TEXT } else { theme::LABEL };
        c.text_mid(centre, tab_mid, &name, face, fill, false);
    }
    c.shade(
        (p(LIST_LEFT), p(124.0 + g.shift), p(w - LIST_LEFT), p(124.0 + g.shift) + hair),
        theme::WHITE,
        theme::WHITE,
        0.07,
        0.07,
    );

    // The list: the rows, fewer over the action bar.
    let listed: Vec<usize> = (0..v.rows.len()).collect();
    let shown = if v.bar.is_some() { g.rows_over_bar } else { g.rows };
    // The QUICK tab's cards: its first settings, three a line, over the rest of the list.
    let cards: Vec<usize> = listed
        .iter()
        .copied()
        .filter(|&i| matches!(v.rows[i], MenuRow::Setting { .. }))
        .take(v.quick)
        .collect();
    // The heading over the cards is the cards' own: not a line of the list.
    let last_card = cards.last().copied();
    let listed: Vec<usize> = listed
        .into_iter()
        .filter(|&i| !cards.contains(&i) && !(last_card.is_some_and(|c| i < c) && matches!(v.rows[i], MenuRow::Heading(_))))
        .collect();
    // More than two lines of cards: shorter ones, so that four lines fit.
    let compact = cards.len() > 6;
    let card_h: f32 = if compact { 84.0 } else { 104.0 };
    const CARD_GAP: f32 = 10.0;
    let card_lines = cards.len().div_ceil(3);
    let cards_h = card_lines as f32 * (card_h + CARD_GAP);
    let list_top_at = g.list_top + cards_h;
    let shown = if cards.is_empty() {
        shown
    } else {
        shown.saturating_sub((cards_h / ROW_H).ceil() as usize).max(1)
    };
    for (n, &i) in cards.iter().enumerate() {
        let MenuRow::Setting { label, value, tone, toggle, tags, dim, .. } = &v.rows[i] else {
            continue;
        };
        let cw = (g.list_right - LIST_LEFT - 2.0 * CARD_GAP) / 3.0;
        let x0 = LIST_LEFT + (n % 3) as f32 * (cw + CARD_GAP);
        let y0 = g.list_top + (n / 3) as f32 * (card_h + CARD_GAP);
        let (x1, y1) = (x0 + cw, y0 + card_h);
        let picked = v.picked == i;
        c.pill(
            (p(x0), p(y0), p(x1), p(y1)),
            p(8.0),
            if picked { theme::ROW_HI } else { theme::GRAPH_BG },
            1.0,
            if picked { theme::PINK } else { theme::WHITE },
            if picked { 0.55 } else { 0.08 },
        );
        if picked {
            c.round_rect(
                (p(x0 + 1.0), p(y0 + 10.0), p(x0 + 3.5), p(y1 - 10.0)),
                p(1.25),
                theme::PINK,
                theme::PINK,
                0.95,
                None,
            );
        }
        let small = font(14.0, false);
        let name = cut(&mut c, label, small, px(cw - 28.0));
        c.text_mid(px(x0 + 14.0), px(y0 + if compact { 18.0 } else { 20.0 }), &name, small, if *dim { theme::MUTED } else { theme::LABEL }, false);
        let colour = if *dim { theme::MUTED } else { tone_colour(*tone) };
        let shown_value = match toggle {
            Some(_) => value.clone(),
            None if picked && v.editing => format!("< {value} >"),
            None => value.clone(),
        };
        // As large as fits on one line; else two lines, smaller (cut only past that).
        let room = px(cw - 28.0);
        let one = [22.0, 20.0, 18.5].into_iter().map(|size| font(size, true)).find(|&face| c.text_size(&shown_value, face).0 <= room);
        match one {
            Some(face) => {
                c.text_mid(px(x0 + 14.0), px(y0 + if compact { 48.0 } else { 52.0 }), &shown_value, face, colour, false);
            }
            None => {
                let face = font(17.0, true);
                let (first, second) = two_lines(&mut c, &shown_value, face, room);
                c.text_mid(px(x0 + 14.0), px(y0 + 43.0), &first, face, colour, false);
                let second = cut(&mut c, &second, face, room);
                c.text_mid(px(x0 + 14.0), px(y0 + 64.0), &second, face, colour, false);
            }
        }
        let mut tx = px(x0 + 14.0);
        let tag_face = mono(11.5, true);
        for (word, mark) in tags.iter().take(2) {
            let tw = c.text_size(word, tag_face).0 + px(14.0);
            if tx + tw > px(x1 - 10.0) {
                break;
            }
            let (ty0, ty1) = (px(y0 + 74.0), px(y0 + 94.0));
            let mc = mark_colour(*mark);
            c.pill((tx as f32, ty0 as f32, (tx + tw) as f32, ty1 as f32), p(5.0), mc, 0.12, mc, 0.36);
            c.text_mid(tx + px(7.0), (ty0 + ty1) / 2, word, tag_face, mc, false);
            tx += tw + px(6.0);
        }
        let card_rect = rect(x0, y0, x1, y1);
        hits.rows.push(RowHit {
            row: i,
            rect: card_rect,
            back_arrow: None,
            back_value: None,
            control: Some((card_rect[0], card_rect[2])),
            tag: None,
        });
    }
    let total = listed.len();
    let picked_at = listed.iter().position(|&i| i == v.picked);
    let top_row = list_top(v.top, picked_at, total, shown);
    hits.list = (v.tab, top_row, total, shown);
    // Smooth critically-damped active-row highlight bar (glides beneath visible rows with zero input delay).
    let target_row_y = picked_at
        .filter(|&pos| pos >= top_row && pos < top_row + shown)
        .and_then(|pos| {
            let row_idx = listed[pos];
            let is_presets = row_idx == 1 && v.presets.as_ref().is_some_and(|(_, names)| !names.is_empty());
            (!is_presets && matches!(v.rows[row_idx], MenuRow::Setting { .. }))
                .then(|| list_top_at + (pos - top_row) as f32 * ROW_H)
        });
    let glide_row_y = {
        let mut m_guard = MOTION.lock().unwrap_or_else(|e| e.into_inner());
        let m = m_guard.get_or_insert_with(MenuMotion::default);
        let context_changed = m.last_tab != Some(v.tab)
            || m.last_top != Some(top_row)
            || m.last_dock != g.dock
            || m.last_rows_len != total;
        m.last_tab = Some(v.tab);
        m.last_top = Some(top_row);
        m.last_dock = g.dock;
        m.last_rows_len = total;
        match target_row_y {
            Some(ty) => {
                if context_changed || !m.row_active {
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
    if let Some(gy) = glide_row_y {
        c.pill(
            (p(LIST_LEFT), p(gy + 2.0), p(g.list_right), p(gy + ROW_H - 2.0)),
            p(7.0),
            theme::ROW_HI,
            0.96,
            theme::WHITE,
            0.10,
        );
        c.round_rect(
            (p(LIST_LEFT + 1.0), p(gy + 9.0), p(LIST_LEFT + 3.5), p(gy + ROW_H - 9.0)),
            p(1.25),
            theme::PINK,
            theme::PINK,
            0.95,
            None,
        );
    }
    for (slot, (i, row)) in listed
        .iter()
        .map(|&i| (i, &v.rows[i]))
        .skip(top_row)
        .take(shown)
        .enumerate()
    {
        let top = list_top_at + slot as f32 * ROW_H;
        let mid = px(top + ROW_H / 2.0);
        let picked = v.picked == i;
        let (label, value, tone, toggle, place, pending, dim, tags, kind) = match row {
            MenuRow::Heading(name) => {
                let primary = i == 0 && v.presets.is_some();
                if primary {
                    let focused = v.shortcut == Some(Hit::Optimize);
                    let x = g.list_right - 160.0;
                    if focused {
                        c.round_rect((p(x), p(top + 4.0), p(g.list_right), p(top + 36.0)), p(7.0), theme::PINK, theme::PINK, 1.0, None);
                    } else {
                        c.pill((p(x), p(top + 4.0), p(g.list_right), p(top + 36.0)), p(7.0), theme::ROW_HI, 1.0, theme::CYAN, 0.35);
                    }
                    let face = font(14.5, true);
                    let label = cut(&mut c, &v.optimize_label, face, px(146.0));
                    let left = px(x + 80.0) - c.text_size(&label, face).0 / 2;
                    c.text_mid(left, px(top + 20.0), &label, face, if focused { theme::BG } else { theme::CYAN }, false);
                    hits.shortcuts.push((Hit::Optimize, rect(x, top, g.list_right, top + ROW_H)));
                }
                let face = font(if primary { 20.0 } else { 12.5 }, true);
                c.text_mid(
                    px(LIST_LEFT + 14.0),
                    px(top + ROW_H / 2.0 + 6.0),
                    name,
                    face,
                    if primary { theme::TEXT } else { theme::MUTED },
                    false,
                );
                c.shade(
                    (
                        p(LIST_LEFT + 10.0),
                        p(top + ROW_H) - hair,
                        p(g.list_right - 10.0),
                        p(top + ROW_H),
                    ),
                    theme::WHITE,
                    theme::WHITE,
                    0.06,
                    0.06,
                );
                continue;
            }
            MenuRow::Setting {
                label,
                value,
                tone,
                toggle,
                place,
                pending,
                dim,
                tags,
                kind,
            } => (label, value, *tone, *toggle, *place, *pending, *dim, tags, *kind),
        };
        if i == 1 && let Some((selected, names)) = &v.presets && !names.is_empty() {
            let face = font(13.5, true);
            let widths: Vec<f32> = names.iter().map(|n| c.text_size(n, face).0 as f32 / k + 24.0).collect();
            let spare = g.list_right - LIST_LEFT - widths.iter().sum::<f32>();
            let mut edge = LIST_LEFT;
            for (index, name) in names.iter().enumerate() {
                let unit = if spare < 0.0 { (g.list_right - LIST_LEFT) / names.len() as f32 }
                    else { widths[index] + spare / names.len() as f32 };
                let x = edge;
                edge += unit;
                let active = index == *selected;
                let bounds = (p(x + 2.0), p(top + 4.0), p(x + unit - 2.0), p(top + ROW_H - 4.0));
                if active {
                    c.round_rect(bounds, p(7.0), theme::PINK, theme::PINK, 1.0, None);
                } else {
                    c.pill(bounds, p(7.0), theme::GRAPH_BG, 1.0, theme::WHITE, 0.08);
                }
                let name = cut(&mut c, name, face, px(unit - 10.0));
                let left = px(x + unit / 2.0) - c.text_size(&name, face).0 / 2;
                c.text_mid(left, mid, &name, face, if active { theme::BG } else { theme::LABEL }, false);
                hits.shortcuts.push((Hit::Preset(index), rect(x, top, x + unit, top + ROW_H)));
            }
            if picked {
                c.hairline_rect((p(LIST_LEFT), p(top + 1.0), p(g.list_right), p(top + ROW_H - 1.0)), p(8.0), theme::WHITE, 0.24);
            }
            continue;
        }
        if !picked {
            c.shade(
                (
                    p(LIST_LEFT + 12.0),
                    p(top + ROW_H) - hair,
                    p(g.list_right - 12.0),
                    p(top + ROW_H),
                ),
                theme::WHITE,
                theme::WHITE,
                0.04,
                0.04,
            );
        }
        let ink = if dim {
            theme::MUTED
        } else if picked {
            theme::TEXT
        } else {
            theme::LABEL
        };
        let face = font(18.0, picked);
        let val_face = if is_tabular_value(value) { mono(16.0, picked) } else { font(17.5, picked) };
        let colour = if dim { theme::MUTED } else if picked && toggle.is_none() { theme::CYAN } else { tone_colour(tone) };
        let label_x = px(LIST_LEFT + 16.0);
        let right = g.list_right - 16.0;
        let mut back_arrow = None;
        let mut back_value = None;
        let value_left = match toggle {
            Some(on) => {
                let (x0, x1) = (right - 44.0, right);
                let (t0, t1) = (top + ROW_H / 2.0 - 11.0, top + ROW_H / 2.0 + 11.0);
                if on {
                    c.round_rect(
                        (p(x0), p(t0), p(x1), p(t1)),
                        p(11.0),
                        theme::MINT,
                        theme::MINT,
                        0.92,
                        None,
                    );
                    c.round_rect(
                        (p(x1 - 19.0), p(t0 + 3.0), p(x1 - 3.0), p(t1 - 3.0)),
                        p(8.0),
                        theme::BG,
                        theme::BG,
                        1.0,
                        None,
                    );
                } else {
                    c.pill(
                        (p(x0), p(t0), p(x1), p(t1)),
                        p(11.0),
                        theme::GRAPH_BG,
                        1.0,
                        theme::WHITE,
                        0.14,
                    );
                    c.round_rect(
                        (p(x0 + 3.0), p(t0 + 3.0), p(x0 + 19.0), p(t1 - 3.0)),
                        p(8.0),
                        theme::MUTED,
                        theme::MUTED,
                        0.9,
                        None,
                    );
                }
                let pill_face = mono(12.5, true);
                let pill_w = c.text_size(value, pill_face).0 + px(14.0);
                let px1 = px(x0 - 10.0);
                let px0 = px1 - pill_w;
                let (py0, py1) = (px(top + ROW_H / 2.0 - 10.0), px(top + ROW_H / 2.0 + 10.0));
                if on {
                    c.pill((px0 as f32, py0 as f32, px1 as f32, py1 as f32), p(5.0), theme::MINT, 0.13, theme::MINT, 0.34);
                } else {
                    c.pill((px0 as f32, py0 as f32, px1 as f32, py1 as f32), p(5.0), theme::GRAPH_BG, 0.9, theme::WHITE, 0.08);
                }
                c.text_mid(px1 - px(7.0), mid, value, pill_face, if dim { theme::MUTED } else if on { theme::MINT } else { theme::MUTED }, true);
                px0
            }
            None if kind == RowKind::Action => {
                let word_face = font(13.0, true);
                let tw = c.text_size(value, word_face).0 as f32 / k + 28.0;
                let (x0, x1) = (right - tw, right);
                let (t0, t1) = (top + ROW_H / 2.0 - 13.0, top + ROW_H / 2.0 + 13.0);
                let ink = if dim { theme::MUTED } else if picked { theme::BG } else { theme::CYAN };
                if picked && !dim {
                    c.round_rect((p(x0), p(t0), p(x1), p(t1)), p(7.0), theme::PINK, theme::PINK, 1.0, None);
                } else {
                    c.pill((p(x0), p(t0), p(x1), p(t1)), p(7.0), theme::GRAPH_BG, 1.0, ink, 0.36);
                }
                c.text_mid(px(x1 - 14.0), mid, value, word_face, ink, true);
                px(x0)
            }
            None => {
                let chev_col = if dim { theme::MUTED } else if picked { theme::PINK } else { theme::MUTED };
                let chev_face = mono(15.0, true);
                c.text_mid(px(right), mid, ">", chev_face, chev_col, true);
                c.text_mid(px(right - 26.0), mid, "<", chev_face, chev_col, true);
                let arrow_l = p(right - 40.0).round().max(0.0) as u32;
                let arrow_r = p(right - 14.0).round().max(0.0) as u32;
                back_arrow = Some((arrow_l, arrow_r));
                let mut end = px(right - 48.0);
                if let Some((at, of)) = place {
                    let count = format!("{at}/{of}");
                    end -= c.text_mid(
                        end,
                        mid,
                        &count,
                        mono(11.5, false),
                        if picked { theme::LABEL } else { theme::MUTED },
                        true,
                    ) + px(12.0);
                }
                let shown = cut(&mut c, value, val_face, px(if g.dock { 220.0 } else if v.expert { 330.0 } else { 405.0 }));
                let val_left = end - c.text_mid(end, mid, &shown, val_face, colour, true);
                let val_l = val_left.max(0) as u32;
                if arrow_l > val_l + 4 {
                    back_value = Some((val_l, val_l + (arrow_l - val_l) / 2));
                }
                val_left
            }
        };
        let control_span = Some((value_left.max(0) as u32, p(g.list_right).round().max(0.0) as u32));
        // Status & metadata pills right-to-left before the value.
        let tag_face = mono(11.0, true);
        let mut value_left = value_left;
        let mut tag_span: Option<(u32, u32)> = None;
        for (word, mark) in tags.iter().rev() {
            let tw = c.text_size(word, tag_face).0 + px(14.0);
            let x1 = value_left - px(10.0);
            let x0 = x1 - tw;
            if x0 < label_x + px(160.0) {
                break;
            }
            let (ty0, ty1) = (px(top + ROW_H / 2.0 - 10.0), px(top + ROW_H / 2.0 + 10.0));
            let mc = mark_colour(*mark);
            c.pill((x0 as f32, ty0 as f32, x1 as f32, ty1 as f32), p(5.0), mc, 0.13, mc, 0.36);
            c.text_mid(x0 + px(7.0), mid, word, tag_face, mc, false);
            tag_span = Some((x0.max(0) as u32, tag_span.map_or(x1.max(0) as u32, |(_, r)| r)));
            value_left = x0;
        }
        let room = value_left - px(16.0) - label_x;
        let name = if pending {
            format!("{label} *")
        } else {
            label.clone()
        };
        let name = cut(&mut c, &name, face, room);
        c.text_mid(label_x, mid, &name, face, ink, false);
        hits.rows.push(RowHit {
            row: i,
            rect: rect(LIST_LEFT, top, g.list_right, top + ROW_H),
            back_arrow,
            back_value,
            control: control_span,
            tag: tag_span,
        });
    }
    // Sleek minimal obsidian scrollbar when not every row fits.
    if total > shown {
        let (top, height) = (list_top_at, shown as f32 * ROW_H);
        hits.scrollbar = Some(rect(g.list_right + 1.0, top, g.list_right + 15.0, top + height));
        c.round_rect(
            (
                p(g.list_right + 6.0),
                p(top),
                p(g.list_right + 9.0),
                p(top + height),
            ),
            p(1.5),
            theme::WHITE,
            theme::WHITE,
            0.07,
            None,
        );
        let part = (height * shown as f32 / total as f32).max(20.0);
        let max_top = total.saturating_sub(shown).max(1) as f32;
        let at = top + (height - part) * (top_row as f32 / max_top).clamp(0.0, 1.0);
        c.round_rect(
            (
                p(g.list_right + 5.5),
                p(at),
                p(g.list_right + 9.5),
                p(at + part),
            ),
            p(2.0),
            theme::WHITE,
            theme::WHITE,
            0.26,
            None,
        );
    }

    // Subtle vertical hairline separating list & inspector in wide layout.
    if !g.dock {
        let sep_bottom = if v.bar.is_some() { g.menus_top - 12.0 } else { g.foot_line - 10.0 };
        c.shade(
            (p(g.about_left - 20.0), p(g.list_top), p(g.about_left - 20.0) + hair, p(sep_bottom)),
            theme::WHITE,
            theme::WHITE,
            0.06,
            0.06,
        );
    }

    // Beside the list: what the row picked is and does.
    let right = px(w - 36.0);
    let left = px(g.about_left);
    // The description stops above the bar.
    let mut floor = if g.dock {
        // The column: over the note's line above the buttons.
        px(g.menus_top - 30.0)
    } else if v.bar.is_none() {
        px(g.foot_line - 10.0)
    } else {
        px(g.menus_top - 12.0)
    };
    // The column stacks the cards under the list, the description under them; no gap
    // between the description and the cards at the foot (anth_iv, 12-17).
    let mut stack = g.dock.then(|| px(g.about_top));
    // The cards at the foot of the column: what the game runs at, and what waits for a restart.
    let card_face = font(13.0, true);
    let line_face = font(14.0, false);
    // Two lines each, so the row's text and values keep the room (F1 feedback, 12-16).
    if let Some(waiting) = &v.waiting {
        let height = px(48.0);
        let (y0, y1) = match stack { Some(t) => (t, t + height), None => (floor - height, floor) };
        c.pill((left as f32, y0 as f32, right as f32, y1 as f32), p(8.0), theme::GRAPH_BG, 1.0, theme::AMBER, 0.38);
        c.round_rect((left as f32, y0 as f32, right as f32, y1 as f32), p(8.0), theme::AMBER, theme::AMBER, 0.06, None);
        let title = if waiting.title.contains('(') || waiting.title.contains("QUEUED") {
            waiting.title.clone()
        } else {
            format!("{} ({})", waiting.title, waiting.rows.len())
        };
        let tw = c.text_mid(left + px(12.0), y0 + px(15.0), &title, card_face, theme::AMBER, false);
        let how = cut(&mut c, &waiting.how, line_face, right - left - tw - px(36.0));
        c.text_mid(left + px(24.0) + tw, y0 + px(15.0), &how, line_face, theme::LABEL, false);
        let rows = cut(&mut c, &waiting.rows.join(", "), line_face, right - left - px(24.0));
        c.text_mid(left + px(12.0), y0 + px(34.0), &rows, line_face, theme::TEXT, false);
        match stack.as_mut() { Some(t) => *t = y1 + px(8.0), None => floor = y0 - px(8.0) }
    }
    if let Some(vram) = &v.vram {
        let height = px(78.0);
        let (y0, y1) = match stack { Some(t) => (t, t + height), None => (floor - height, floor) };
        if g.dock || y0 > px(g.about_top + 140.0) {
            let sev_col = match vram.severity {
                2 => theme::CORAL,
                1 => theme::AMBER,
                _ => theme::MINT,
            };
            let border_col = if vram.severity == 0 { theme::WHITE } else { sev_col };
            let border_a = match vram.severity {
                2 => 0.58,
                1 => 0.42,
                _ => 0.10,
            };
            c.pill((left as f32, y0 as f32, right as f32, y1 as f32), p(8.0), theme::GRAPH_BG, 1.0, border_col, border_a);
            if vram.severity == 2 {
                c.round_rect((left as f32, y0 as f32, right as f32, y1 as f32), p(8.0), theme::CORAL, theme::CORAL, 0.06, None);
            }
            // Top header: title left, tabular-nums GiB readout right.
            c.text_mid(left + px(12.0), y0 + px(17.0), "VRAM BUDGET", font(11.5, true), theme::MUTED, false);
            let readout = if vram.delta_mib != 0 {
                format!("{:.2} \u{2192} {:.2} / {:.2} GiB", vram.used_gib, vram.predicted_gib, vram.budget_gib)
            } else {
                format!("{:.2} / {:.2} GiB", vram.used_gib, vram.budget_gib)
            };
            let readout_face = mono(13.5, true);
            let readout_col = if vram.severity == 2 { theme::CORAL } else if vram.severity == 1 { theme::AMBER } else { theme::TEXT };
            let shown_readout = cut(&mut c, &readout, readout_face, right - left - px(112.0));
            c.text_mid(right - px(12.0), y0 + px(17.0), &shown_readout, readout_face, readout_col, true);

            // Progress track with live fill, staged +/- delta segment, and 82% / 93% WDDM markers.
            let (bx0, bx1, by0, by1) = (left + px(12.0), right - px(12.0), y0 + px(33.0), y0 + px(41.0));
            let bw = (bx1 - bx0).max(1) as f32;
            c.round_rect((bx0 as f32, by0 as f32, bx1 as f32, by1 as f32), p(4.0), theme::WHITE, theme::WHITE, 0.08, None);
            let budget = vram.budget_gib.max(1.0);
            let used_f = (vram.used_gib / budget).clamp(0.0, 1.0);
            let pred_f = (vram.predicted_gib / budget).clamp(0.0, 1.0);
            let base_f = used_f.min(pred_f);
            let base_x = bx0 as f32 + bw * base_f;
            if base_x > bx0 as f32 + p(3.0) {
                let base_col = if vram.delta_mib < 0 { theme::CYAN } else { sev_col };
                c.round_rect((bx0 as f32, by0 as f32, base_x, by1 as f32), p(4.0), base_col, base_col, 0.90, None);
            }
            if vram.delta_mib > 0 {
                let pred_x = bx0 as f32 + bw * pred_f;
                let seg_col = match vram.severity {
                    2 => theme::CORAL,
                    1 => theme::AMBER,
                    _ => theme::PINK,
                };
                if pred_x > base_x + 1.5 {
                    c.round_rect((base_x.max(bx0 as f32), by0 as f32, pred_x, by1 as f32), p(3.0), seg_col, seg_col, 0.95, None);
                }
            } else if vram.delta_mib < 0 {
                let used_x = bx0 as f32 + bw * used_f;
                if used_x > base_x + 1.5 {
                    c.round_rect((base_x.max(bx0 as f32), by0 as f32, used_x, by1 as f32), p(3.0), theme::MINT, theme::MINT, 0.42, None);
                }
            }
            // Subtle 82% caution and 93% WDDM spillover ticks.
            let t82 = bx0 as f32 + bw * 0.82;
            let t93 = bx0 as f32 + bw * 0.93;
            c.shade((t82, by0 as f32 - p(2.0), t82 + hair.max(1.0), by1 as f32 + p(2.0)), theme::AMBER, theme::AMBER, 0.55, 0.55);
            c.shade((t93, by0 as f32 - p(2.0), t93 + hair.max(1.0), by1 as f32 + p(2.0)), theme::CORAL, theme::CORAL, 0.70, 0.70);

            // Bottom row: semantic status pill + signed MiB delta pill left; telemetry detail right.
            let pill_face = mono(10.5, true);
            let mut px_cur = left + px(12.0);
            let (py0, py1, pmid) = (y0 + px(49.0), y0 + px(68.0), y0 + px(58.5));
            let bw_pill = c.text_size(&vram.badge, pill_face).0 + px(12.0);
            c.pill((px_cur as f32, py0 as f32, (px_cur + bw_pill) as f32, py1 as f32), p(5.0), sev_col, 0.14, sev_col, 0.42);
            c.text_mid(px_cur + px(6.0), pmid, &vram.badge, pill_face, sev_col, false);
            px_cur += bw_pill + px(6.0);
            if vram.delta_mib != 0 {
                let d_txt = if vram.delta_mib > 0 { format!("+{} MiB", vram.delta_mib) } else { format!("{} MiB", vram.delta_mib) };
                let d_col = if vram.delta_mib > 0 { if vram.severity == 2 { theme::CORAL } else { theme::AMBER } } else { theme::MINT };
                let dw = c.text_size(&d_txt, pill_face).0 + px(12.0);
                c.pill((px_cur as f32, py0 as f32, (px_cur + dw) as f32, py1 as f32), p(5.0), d_col, 0.13, d_col, 0.38);
                c.text_mid(px_cur + px(6.0), pmid, &d_txt, pill_face, d_col, false);
                px_cur += dw + px(6.0);
            }
            let det_room = (right - px(12.0) - px_cur).max(0);
            if det_room > px(36.0) && !vram.detail.is_empty() {
                let det_face = mono(10.5, false);
                let det = cut(&mut c, &vram.detail, det_face, det_room);
                c.text_mid(right - px(12.0), pmid, &det, det_face, theme::MUTED, true);
            }
            match stack.as_mut() { Some(t) => *t = y1 + px(8.0), None => floor = y0 - px(8.0) }
        }
    }
    if let Some(live) = &v.live {
        let height = px(if live.memory.is_some() { 60.0 } else { 36.0 });
        let (y0, y1) = match stack { Some(t) => (t, t + height), None => (floor - height, floor) };
        if g.dock || y0 > px(g.about_top + 160.0) {
            c.pill((left as f32, y0 as f32, right as f32, y1 as f32), p(8.0), theme::GRAPH_BG, 1.0, theme::WHITE, 0.09);
            let tw = c.text_mid(left + px(12.0), y0 + px(18.0), &live.title, card_face, theme::MUTED, false);
            let big = mono(18.5, true);
            let fw = c.text_mid(left + px(20.0) + tw, y0 + px(18.0), &live.figure, big, theme::MINT, false);
            let rest = cut(&mut c, &live.line, mono(12.5, false), right - left - tw - fw - px(44.0));
            c.text_mid(left + px(30.0) + tw + fw, y0 + px(18.0), &rest, mono(12.5, false), theme::LABEL, false);
            if let Some(full) = live.memory {
                let (bx0, bx1, by) = (left + px(12.0), right - px(12.0), y0 + px(32.0));
                c.round_rect((bx0 as f32, by as f32, bx1 as f32, (by + px(5.0)) as f32), p(2.5), theme::WHITE, theme::WHITE, 0.08, None);
                let fill = bx0 + ((bx1 - bx0) as f32 * full.clamp(0.0, 1.0)) as i32;
                let bar_col = if full >= 0.9 { theme::CORAL } else if full >= 0.78 { theme::AMBER } else { theme::CYAN };
                if fill > bx0 + px(5.0) {
                    c.round_rect((bx0 as f32, by as f32, fill as f32, (by + px(5.0)) as f32), p(2.5), bar_col, bar_col, 0.92, None);
                }
                let warning = if full >= 0.9 { format!("High VRAM • {}", live.memory_line) } else { live.memory_line.clone() };
                let memory_face = mono(12.0, false);
                let memory = cut(&mut c, &warning, memory_face, right - left - px(24.0));
                c.text_mid(left + px(12.0), y0 + px(48.0), &memory, memory_face, if full >= 0.9 { theme::AMBER } else { theme::MUTED }, false);
            }
            match stack.as_mut() { Some(t) => *t = y1 + px(8.0), None => floor = y0 - px(8.0) }
        }
    }
    let graph_room = match stack { Some(t) => floor - t > px(260.), None => floor > px(g.about_top + 280.) };
    if !v.graph.is_empty() && graph_room {
        let y = stack.unwrap_or(floor - px(88.));
        for (j,(name,ink)) in [("Frame ms",theme::CYAN),("GPU %",theme::PINK),("VRAM %",theme::MINT)].into_iter().enumerate() {
            let mid=y+px(12.+j as f32*25.);
            c.text_mid(left,mid,name,font(13.,true),ink,false);
            let step=(right-left-px(84.)) as f32/48.;
            for (i,sample) in v.graph.iter().enumerate() {
                let x=(left+px(84.)) as f32+i as f32*step;
                let h=p(19.)*(sample[j]/if j==0 {50.}else{100.}).clamp(0.,1.);
                let base=(mid+px(10.)) as f32;
                c.shade((x,base-h,x+step*0.8,base),ink,ink,1.,1.);
            }
        }
        match stack.as_mut() { Some(t) => *t = y + px(96.), None => floor = y }
    }
    let head = font(23.0, true);
    let mut top = stack.map_or(px(g.about_top), |t| t + px(10.0));
    if v.preview && !g.dock && v.question.is_none() && v.bar.as_ref().is_none_or(|b|b.open.is_none()) && floor>px(440.) {
        hits.window=Some(rect(g.about_left,140.,w-36.,242.));
        let hold = if v.tools_key == "T" { "Hold V for fullscreen" } else { "Hold L3 for fullscreen" };
        c.text_mid(left,px(256.),&format!("Live scene    •    {hold}"),font(14.,true),theme::CYAN,false);
        top=px(274.);
    }
    for line in wrapped(&mut c, &v.about_title, head, right - left) {
        let lh = c.text_size(&line, head).1;
        if top + lh > floor {
            break;
        }
        c.text_mid(left, top + lh / 2, &line, head, theme::TEXT, false);
        top += lh;
    }
    top += px(8.0);
    c.shade(
        (left as f32, top as f32, right as f32, top as f32 + hair),
        theme::PINK,
        theme::DIVIDER,
        0.55,
        0.15,
    );
    top += px(14.0);
    let body = font(17.0, false);
    // The row's values keep their room (up to five lines, the marked one among them): a long
    // description used to push them out of the panel (F1 feedback, 12-16).
    let value_rows = if v.values.len() >= 2 { v.values.len().min(5) as i32 } else { 0 };
    let value_room = if value_rows > 0 { value_rows * (c.text_size("0", body).1 + px(2.0)) + px(8.0) } else { 0 };
    let text_floor = (floor - value_room).max(top);
    // The parts of the description, in order: text, colour, gap after.
    let mut parts: Vec<(&str, Rgb, i32)> = vec![(v.about.as_str(), theme::LABEL, px(10.0))];
    for note in &v.notes {
        // The notes: the pink part, and after a tab plain help in the label's colour.
        let (lead, plain) = note.split_once('\t').unwrap_or((note, ""));
        if !lead.trim().is_empty() {
            parts.push((lead, theme::AMBER, px(2.0)));
        }
        if !plain.trim().is_empty() {
            parts.push((plain, theme::CYAN, px(2.0)));
        }
    }
    let height_of = |c: &mut Canvas, face: Face| -> i32 {
        parts
            .iter()
            .map(|&(text, _, gap)| {
                wrapped(c, text, face, right - left).iter().map(|l| c.text_size(l, face).1 + px(2.0)).sum::<i32>() + gap
            })
            .sum()
    };
    // The largest face it fits in, down to 13 points; else the smallest, cut with an ellipsis.
    let text_face = [17.0, 15.5, 14.0, 13.0]
        .into_iter()
        .map(|size| font(size, false))
        .find(|&face| top + height_of(&mut c, face) <= text_floor)
        .unwrap_or_else(|| font(13.0, false));
    // Every line with its colour and the gap after it (the last line of a part has its gap).
    let mut lines: Vec<(String, Rgb, i32)> = Vec::new();
    for &(text, colour, gap) in &parts {
        let wrapped = wrapped(&mut c, text, text_face, right - left);
        let last = wrapped.len().saturating_sub(1);
        lines.extend(wrapped.into_iter().enumerate().map(|(n, line)| (line, colour, if n == last { gap } else { 0 })));
    }
    for (n, (line, colour, gap)) in lines.iter().enumerate() {
        let lh = c.text_size(line, text_face).1;
        if top + lh > text_floor {
            break;
        }
        // The last line there is room for, with more after it: it ends with an ellipsis.
        let more = n + 1 < lines.len() && top + 2 * (lh + px(2.0)) + gap > text_floor;
        let shown = if more { cut(&mut c, &format!("{line} \u{2026}"), text_face, right - left) } else { line.clone() };
        c.text_mid(left, top + lh / 2, &shown, text_face, *colour, false);
        top += lh + px(2.0) + gap;
        if more {
            break;
        }
    }
    top += px(8.0);
    // The values the row takes, the current one (or the one being chosen) marked.
    if v.values.len() >= 2 {
        let step = c.text_size("0", body).1 + px(2.0);
        let fit = (((floor - top) / step.max(1)).max(0) as usize).min(v.values.len());
        let marked = v
            .choosing
            .unwrap_or_else(|| v.values.iter().position(|(_, now)| *now).unwrap_or(0));
        if fit > 0 {
            let first = marked.saturating_sub(fit / 2).min(v.values.len() - fit);
            for (n, (value, current)) in v.values[first..first + fit].iter().enumerate() {
                let index = first + n;
                let chosen = v.choosing == Some(index);
                let face = if *current || chosen {
                    font(17.0, true)
                } else {
                    body
                };
                let lh = c.text_size(value, face).1;
                let line = top + n as i32 * step;
                if chosen || *current {
                    c.pill(
                        (left as f32, (line - px(1.0)) as f32, right as f32, (line + lh + px(1.0)) as f32),
                        p(5.0),
                        if chosen { theme::ROW_HI } else { theme::GRAPH_BG },
                        0.95,
                        if chosen { theme::PINK } else { theme::WHITE },
                        if chosen { 0.35 } else { 0.08 },
                    );
                }
                if *current {
                    c.round_rect(
                        (
                            left as f32 + 1.0,
                            (line + px(2.0)) as f32,
                            (left + px(3.5)) as f32,
                            (line + lh - px(2.0)) as f32,
                        ),
                        p(1.25),
                        theme::PINK,
                        theme::PINK,
                        1.0,
                        None,
                    );
                }
                let shown = cut(&mut c, value, face, right - left - px(14.0));
                c.text_mid(
                    left + px(14.0),
                    line + lh / 2,
                    &shown,
                    face,
                    if *current || chosen {
                        theme::TEXT
                    } else {
                        theme::LABEL
                    },
                    false,
                );
                hits.values.push((
                    index,
                    [
                        left.max(0) as u32,
                        line.max(0) as u32,
                        right.max(0) as u32,
                        (line + lh).max(0) as u32,
                    ],
                ));
            }
        }
    }

    // The note, and where this build comes from.
    let foot = font(14.0, false);
    if g.dock {
        let note = cut(&mut c, &v.note, foot, px(w - 2.0 * LIST_LEFT));
        c.text_mid(px(LIST_LEFT), px(g.menus_top - 14.0), &note, foot, theme::AMBER, false);
    } else {
    c.shade(
        (
            p(LIST_LEFT),
            p(g.foot_line),
            p(w - LIST_LEFT),
            p(g.foot_line) + hair,
        ),
        theme::WHITE,
        theme::WHITE,
        0.07,
        0.07,
    );
    let label = format!("{}   {}", v.tools_key, v.tools_label);
    let link_w = c.text_mid(px(w-36.0),px(g.foot_text),&label,font(16.0,true),theme::CYAN,true);
    // On a pad the link is View's: Expert mode.
    let link_hit = if v.tools_label == "Tools" { Hit::More } else { Hit::Expert };
    hits.shortcuts.push((link_hit,rect(w-144.0,g.foot_line,w-16.0,h)));
    let note = cut(&mut c, &v.note, foot, px(w - 72.0) - link_w - px(24.0));
    c.text_mid(px(36.0), px(g.foot_text), &note, foot, theme::AMBER, false);
    }

    // The action bar under the list, on one line, and its open menu over the list and the
    // description, painted after them so it is on top.
    if v.compact && let Some(bar) = &v.bar {
        // The simple footer: the profile playing (its menu switches or adds one), the tools,
        // Close, and Save changes with its chevron (save and restart, save and quit).
        let profile = bar.menus.iter().position(|m| m.prefix.is_some());
        let profile_label = profile.map(|i| {
            let m = &bar.menus[i];
            format!("{} {}", m.prefix.clone().unwrap_or_default(), m.label)
        });
        let mut buttons: Vec<(Hit, f32, f32, String, f32)> = Vec::with_capacity(5);
        // The column: the profile and More on the upper line, Close and Save under them.
        let (t1, t2) = (g.menus_top, g.bar_top);
        let at = |x0: f32, x1: f32, dx0: f32, dx1: f32| if g.dock { (dx0, dx1) } else { (x0, x1) };
        if let (Some(i), Some(label)) = (profile, profile_label) {
            let (x0, x1) = at(28., 300., 24., 206.);
            buttons.push((Hit::Bar(BarSpot::Menu(i)), x0, x1, label, t1));
        }
        // Save data (import, export) as a button of its own (Albagon, 12-17).
        if let Some(i) = bar.save_data.filter(|&i| i < bar.menus.len()) {
            let (x0, x1) = at(310., 480., 214., 372.);
            buttons.push((Hit::Bar(BarSpot::Menu(i)), x0, x1, bar.menus[i].label.clone(), t1));
        }
        let (x0, x1) = at(490., 680., 380., w - 24.);
        buttons.push((Hit::More, x0, x1, "More actions".to_owned(), t1));
        let (x0, x1) = at(700., 830., 24., 160.);
        let close_label = if bar.close.is_empty() { "Close".to_owned() } else { bar.close.clone() };
        buttons.push((Hit::Bar(BarSpot::Close), x0, x1, close_label, t2));
        let (x0, x1) = at(840., 1098., 170., w - 78.);
        let save_label = if bar.save.is_empty() { "Save changes".to_owned() } else { bar.save.clone() };
        buttons.push((Hit::Bar(BarSpot::Save), x0, x1, save_label, t2));
        let (x0, x1) = at(1102., 1152., w - 74., w - 24.);
        buttons.push((Hit::Bar(BarSpot::SaveMore), x0, x1, String::new(), t2));
        let open_from = bar.open.as_ref().map(|m| m.from);
        for (target, x0, x1, label, top) in &buttons {
            let (x0, x1, top) = (*x0, *x1, *top);
            let opened = matches!(target, Hit::Bar(spot) if open_from == Some(*spot));
            let focused = v.shortcut == Some(*target) || opened;
            let save_part = matches!(target, Hit::Bar(BarSpot::Save | BarSpot::SaveMore));
            let revert_part = matches!(target, Hit::Bar(BarSpot::Close)) && label.to_ascii_uppercase().contains("REVERT");
            let primary = focused || (v.shortcut.is_none() && open_from.is_none() && save_part);
            let rect_f = (p(x0), p(top), p(x1), p(top + BAR_H));
            if focused {
                c.round_rect(rect_f, p(8.0), theme::WHITE, theme::WHITE, 1.0, None);
            } else if primary {
                c.round_rect(rect_f, p(8.0), theme::PINK, theme::PINK, 1.0, None);
            } else if revert_part {
                c.pill(rect_f, p(8.0), theme::AMBER, 0.14, theme::AMBER, 0.55);
            } else {
                c.pill(rect_f, p(8.0), theme::ROW_HI, 0.92, theme::WHITE, 0.12);
            }
            let text_ink = if primary { theme::BG } else if revert_part { theme::AMBER } else { theme::TEXT };
            if label.is_empty() {
                // The chevron: a small downward triangle in the button's middle.
                let (cx, cy) = ((x0 + x1) * 0.5, top + BAR_H * 0.5 - 2.0);
                for i in 0..6 {
                    let half = 6.0 - i as f32;
                    let y = cy + i as f32;
                    c.shade((p(cx - half), p(y), p(cx + half), p(y + 1.0)), text_ink, text_ink, 1.0, 1.0);
                }
            } else {
                let face = font(16., true);
                let label = cut(&mut c, label, face, px(x1 - x0 - 20.0));
                let tx = px((x0+x1)*0.5) - c.text_size(&label, face).0/2;
                c.text_mid(tx, px(top+BAR_H/2.), &label, face, text_ink, false);
            }
            hits.shortcuts.push((*target, rect(x0,top,x1,top+BAR_H)));
        }
        if let Some(menu) = &bar.open {
            let mut places = place_bar(&mut c, bar, v.text, k, &g);
            places.spots = buttons
                .iter()
                .filter_map(|(target, x0, x1, _, top)| match target {
                    Hit::Bar(spot) => Some((*spot, *x0, *x1, *top)),
                    _ => None,
                })
                .collect();
            // The chevron's menu opens under the whole save button, as on the full bar.
            if let Some(save) = places.spots.iter().find(|s| s.0 == BarSpot::Save).map(|s| s.1) {
                if let Some(more) = places.spots.iter_mut().find(|s| s.0 == BarSpot::SaveMore) {
                    more.1 = save;
                }
            }
            draw_menu(&mut c, menu, &places, v.text, k, &mut hits);
        }
    } else if let Some(bar) = &v.bar {
        let places = place_bar(&mut c, bar, v.text, k, &g);
        draw_bar(&mut c, bar, &places, k, &mut hits);
        if g.dock {
            // The Tools link left of the lower line's buttons, where it fits.
            let face = font(15.0, true);
            let label = format!("{}   {}", v.tools_key, v.tools_label);
            let lw = c.text_size(&label, face).0 as f32 / k;
            let room = places.spots.iter().filter(|s| s.3 == g.bar_top).map(|s| s.1).fold(w, f32::min) - BAR_GAP;
            if LIST_LEFT + lw <= room {
                c.text_mid(px(LIST_LEFT + 4.0), px(g.bar_top + BAR_H / 2.0), &label, face, theme::CYAN, false);
                let link_hit = if v.tools_label == "Tools" { Hit::More } else { Hit::Expert };
                hits.shortcuts.push((link_hit, rect(LIST_LEFT, g.bar_top, LIST_LEFT + lw + 8.0, g.bar_top + BAR_H)));
            }
        }
        if let Some(menu) = &bar.open {
            draw_menu(&mut c, menu, &places, v.text, k, &mut hits);
        }
    }

    // The reset question over the middle of the box.
    if let Some(q) = &v.question {
        let half = (w / 2.0 - 16.0).min(300.0);
        let (x0, y0, x1, y1) = (
            w / 2.0 - half,
            h / 2.0 - 110.0,
            w / 2.0 + half,
            h / 2.0 + 110.0,
        );
        c.pill((p(x0), p(y0), p(x1), p(y1)), p(12.0), theme::GRAPH_BG, 1.0, theme::WHITE, 0.16);
        c.top_specular(p(y0) + 1.0, p(x0 + 16.0), p(x1 - 16.0), theme::PINK);
        c.text_mid(
            px(x0 + 28.0),
            px(y0 + 40.0),
            &q.title,
            font(22.0, true),
            theme::TEXT,
            false,
        );
        let mut at = px(y0 + 70.0);
        for line in wrapped(&mut c, &q.text, body, px(x1 - x0 - 56.0)) {
            let lh = c.text_size(&line, body).1;
            c.text_mid(px(x0 + 28.0), at + lh / 2, &line, body, theme::LABEL, false);
            at += lh + px(2.0);
        }
        let face = font(14.5, true);
        let mut x = x1 - 28.0;
        for (word, filled) in [(&q.no, false), (&q.yes, true)] {
            let bw = c.text_size(word, face).0 as f32 / k + 32.0;
            let (bx0, by0, by1) = (x - bw, y1 - 64.0, y1 - 28.0);
            let mid = px((by0 + by1) / 2.0);
            hits.answers.push((filled, rect(bx0, by0, x, by1)));
            if filled {
                c.round_rect(
                    (p(bx0), p(by0), p(x), p(by1)),
                    p(9.0),
                    theme::PINK,
                    theme::PINK,
                    1.0,
                    None,
                );
                c.text_mid(px(bx0 + 16.0), mid, word, face, theme::BG, false);
            } else {
                c.pill(
                    (p(bx0), p(by0), p(x), p(by1)),
                    p(9.0),
                    theme::ROW_HI,
                    1.0,
                    theme::WHITE,
                    0.14,
                );
                c.text_mid(px(bx0 + 16.0), mid, word, face, theme::TEXT, false);
            }
            x = bx0 - 12.0;
        }
    }

    // The text box: a field, then the keyboard, over the middle of the box.
    if let Some(tb) = &v.text_box {
        hits.typing = true;
        let half = (w / 2.0 - 16.0).min(330.0);
        let (x0, y0, x1, y1) = (w / 2.0 - half, h / 2.0 - 200.0, w / 2.0 + half, h / 2.0 + 200.0);
        c.pill((p(x0), p(y0), p(x1), p(y1)), p(12.0), theme::GRAPH_BG, 1.0, theme::WHITE, 0.16);
        c.top_specular(p(y0) + 1.0, p(x0 + 16.0), p(x1 - 16.0), theme::PINK);
        c.text_mid(px(x0 + 24.0), px(y0 + 32.0), &tb.title, font(20.0, true), theme::TEXT, false);
        // The field, with a caret.
        let (fx0, fy0, fx1, fy1) = (x0 + 24.0, y0 + 56.0, x1 - 24.0, y0 + 96.0);
        c.pill((p(fx0), p(fy0), p(fx1), p(fy1)), p(8.0), theme::BG, 1.0, theme::PINK, 0.55);
        let face = font(17.0, false);
        let mut shown = format!("{}|", tb.text);
        let room = px(fx1 - fx0 - 24.0);
        while shown.chars().count() > 1 && c.text_size(&shown, face).0 > room {
            shown.remove(0);
        }
        c.text_mid(px(fx0 + 12.0), px((fy0 + fy1) / 2.0), &shown, face, theme::TEXT, false);
        // The keys: ten a line, the last line's five two wide.
        let (kx0, ky0) = (x0 + 24.0, fy1 + 16.0);
        let kw = (x1 - x0 - 48.0) / 10.0;
        let kh = 38.0;
        let key_face = mono(14.5, true);
        for (i, label) in tb.keys.iter().enumerate() {
            let (row, col, span) = if i < 50 { (i / 10, i % 10, 1.0) } else { (5, (i - 50) * 2, 2.0) };
            let bx0 = kx0 + col as f32 * kw + 2.0;
            let by0 = ky0 + row as f32 * (kh + 4.0);
            let (bx1, by1) = (bx0 + kw * span - 4.0, by0 + kh);
            hits.keys.push((i, rect(bx0, by0, bx1, by1)));
            let on = i == tb.at;
            if on {
                c.round_rect((p(bx0), p(by0), p(bx1), p(by1)), p(6.0), theme::PINK, theme::PINK, 1.0, None);
            } else {
                c.pill((p(bx0), p(by0), p(bx1), p(by1)), p(6.0), theme::ROW_HI, 1.0, theme::WHITE, 0.08);
            }
            let tw = c.text_size(label, key_face).0 as f32 / k;
            c.text_mid(px((bx0 + bx1) / 2.0 - tw / 2.0), px((by0 + by1) / 2.0), label, key_face, if on { theme::BG } else { theme::TEXT }, false);
        }
        let hy = ky0 + 6.0 * (kh + 4.0) + 14.0;
        for (n, line) in wrapped(&mut c, &tb.hint, body, px(x1 - x0 - 48.0)).into_iter().enumerate() {
            c.text_mid(px(x0 + 24.0), px(hy) + n as i32 * px(18.0), &line, body, theme::LABEL, false);
        }
    }
    Some((c, hits))
}

/// Whether a pixel is the box's ground (its dark gradient), which the game may show through.
fn ground(r: u8, g: u8, b: u8) -> bool {
    let near = |a: u8, lo: u8, hi: u8| (lo.saturating_sub(3)..=hi.saturating_add(3)).contains(&a);
    near(r, theme::BG.0, theme::ROW_HI.0)
        && near(g, theme::BG.1, theme::ROW_HI.1)
        && near(b, theme::BG.2, theme::ROW_HI.2)
}

/// The menu painted for an output `width` x `height` as the overlay takes a painted picture:
/// its size and RGBA pixels, the ground `v.see` percent see-through; none if it does not fit.
/// Where its parts are is kept for clicks ([`hit_at`]).
pub fn paint(v: &MenuView, width: u32, height: u32) -> Option<(u32, u32, Vec<[u8; 4]>)> {
    let side = if !v.dock { 0 } else if v.dock_right { 2 } else { 1 };
    super::MENU_DOCK.store(side, std::sync::atomic::Ordering::Relaxed);
    let (picture, hits) = paint_scaled(v, (width, height), height.saturating_mul(v.scale)/100)?;
    keep_places(hits);
    Some(picture)
}

/// Whether the menu can be painted for an output `width` x `height` (`darner-hle`'s
/// `look::show` asks at 1280x720 before it shows the menu). Unlike [`paint`] it leaves the
/// parts' places as they are: a click is tested against the box on screen, and a trial
/// at another size in between made the box's rows and tabs jump under the mouse.
pub fn fits(v: &MenuView, width: u32, height: u32) -> bool {
    paint_scaled(v, (width, height), height.saturating_mul(v.scale)/100).is_some()
}

/// [`paint`], the box laid out as for a picture `scale` lines high, with where its parts are.
fn paint_scaled(
    v: &MenuView,
    (width, height): (u32, u32),
    scale: u32,
) -> Option<((u32, u32, Vec<[u8; 4]>), Hits)> {
    let (c, mut hits) = render_in(v, scale, height)?;
    if c.width > width.max(1) || c.height > height.max(1) {
        // A picture smaller than the box (a small window): the box at the scale it fits.
        let fits = (scale as f32 * width as f32 / c.width as f32)
            .min(scale as f32 * height as f32 / c.height as f32) as u32;
        if fits < 200 || fits >= scale {
            return None;
        }
        return paint_scaled(v, (width, height), fits);
    }
    let ground_alpha = ((100 - u32::from(v.see.min(100))) * 255 / 100) as u8;
    let mut px = c.rgba(theme::BG, 0xFF);
    if ground_alpha < 0xFF {
        for p in &mut px {
            if ground(p[0], p[1], p[2]) {
                p[3] = ground_alpha;
            }
        }
    }
    if let Some([x,y,right,bottom])=hits.window {
        for row in y..bottom.min(c.height){
            let offset=(row*c.width) as usize;
            for pixel in &mut px[offset+x as usize..offset+right.min(c.width) as usize]{pixel[3]=0;}
        }
    }
    // True SDF anti-aliased rounded outer corners + crisp 1px translucent hairline outer frame.
    let (wf, hf) = (c.width as f32, c.height as f32);
    let r = if v.dock { 0.0 } else { (wf / 96.0).clamp(8.0, 18.0).min(hf * 0.5) };
    let (cx, cy) = (wf * 0.5, hf * 0.5);
    let (hx, hy) = (wf * 0.5 - r, hf * 0.5 - r);
    for y in 0..c.height {
        let fy = y as f32 + 0.5;
        let row_off = (y * c.width) as usize;
        for x in 0..c.width {
            let fx = x as f32 + 0.5;
            let qx = (fx - cx).abs() - hx;
            let qy = (fy - cy).abs() - hy;
            let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - r;
            let mask = (0.5 - outside).clamp(0.0, 1.0);
            let p = &mut px[row_off + x as usize];
            if mask <= 0.0 {
                p[3] = 0;
                continue;
            }
            let edge_cov = (mask * (0.5 + outside + 1.0).clamp(0.0, 1.0) * 0.11).clamp(0.0, 1.0);
            if edge_cov > 0.0 {
                for ch in 0..3 {
                    p[ch] = (f32::from(p[ch]) + (255.0 - f32::from(p[ch])) * edge_cov).round().clamp(0.0, 255.0) as u8;
                }
                p[3] = p[3].max((edge_cov * 255.0).round() as u8);
            }
            if mask < 1.0 {
                p[3] = (f32::from(p[3]) * mask).round() as u8;
            }
        }
    }
    // Where the overlay puts it: the menu's place (the middle unless moved, `super::middle_at`).
    hits.output = (width, height);
    hits.at = super::middle_at((c.width, c.height), (width, height));
    Some(((c.width, c.height, px), hits))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_view() -> MenuView {
        let mut rows = vec![MenuRow::Heading("CAMERA".to_owned())];
        for i in 0..14 {
            rows.push(MenuRow::Setting {
                label: format!("Setting {i}"),
                value: if i == 0 { "90°".to_owned() } else { "Default".to_owned() },
                tone: Tone::Choice,
                toggle: None,
                place: Some((2, 4)),
                pending: false,
                dim: false,
                tags: Vec::new(),
                kind: RowKind::Plain,
            });
        }
        MenuView {
            tools_key: "T",
            tools_label: "Tools",
            scale: 100,
            phase: 3,
            preview: false,
            graph: Vec::new(),
            compact: false,
            dock: false,
            dock_right: false,
            shortcut: None,
            expert: true,
            expert_label: "Expert".to_owned(),
            optimize_label: "Optimize".to_owned(),
            presets: None,
            title: "SOLSTICE VI".to_owned(),
            hint: String::new(),
            tabs: vec!["Controls".to_owned(), "Picture".to_owned()],
            tab: 0,
            hover_tab: None,
            top: Some((0, false)),
            rows,
            picked: 1,
            about_title: "SETTING 0".to_owned(),
            about: "Adjusts field of view.".to_owned(),
            values: vec![
                ("Default".to_owned(), false),
                ("85°".to_owned(), false),
                ("90°".to_owned(), true),
                ("100°".to_owned(), false),
            ],
            choosing: None,
            notes: Vec::new(),
            note: String::new(),
            build: "test".to_owned(),
            question: None,
            text_box: None,
            see: 20,
            text: 1.0,
            quick: 0,
            search: None,
            search_hint: "Search".to_owned(),
            live: None,
            vram: None,
            waiting: None,
            prev_key: "Q".to_owned(),
            next_key: "E".to_owned(),
            editing: false,
            bar: None,
        }
    }

    #[test]
    fn hit_testing_distinguishes_label_value_halves_arrows_values_and_scrollbar() {
        let mut hits = Hits::default();
        hits.at = (100, 50);
        hits.rows.push(RowHit {
            row: 2,
            rect: [24, 136, 760, 180],
            back_arrow: Some((704, 730)),
            back_value: Some((580, 642)),
            control: Some((580, 760)),
            tag: None,
        });
        hits.values.push((0, [800, 200, 1140, 224]));
        hits.values.push((1, [800, 226, 1140, 250]));
        hits.scrollbar = Some([761, 136, 775, 536]);

        // Label click (outside control span): focuses without stepping back.
        assert_eq!(
            hits.hit((100 + 120, 50 + 155)),
            Some(Hit::Row { row: 2, back: false, control: false, tag: false })
        );
        // Left half of value: steps back directly.
        assert_eq!(
            hits.hit((100 + 600, 50 + 155)),
            Some(Hit::Row { row: 2, back: true, control: true, tag: false })
        );
        // Right half of value: steps forward directly.
        assert_eq!(
            hits.hit((100 + 670, 50 + 155)),
            Some(Hit::Row { row: 2, back: false, control: true, tag: false })
        );
        // Left `<` arrow: steps back directly.
        assert_eq!(
            hits.hit((100 + 715, 50 + 155)),
            Some(Hit::Row { row: 2, back: true, control: true, tag: false })
        );
        // Right `>` arrow: steps forward directly.
        assert_eq!(
            hits.hit((100 + 748, 50 + 155)),
            Some(Hit::Row { row: 2, back: false, control: true, tag: false })
        );
        // Right-pane value list click: jumps straight to value index 1.
        assert_eq!(hits.hit((100 + 860, 50 + 235)), Some(Hit::Value(1)));
        // Scrollbar track click: top -> 0, midpoint -> 500.
        assert_eq!(hits.hit((100 + 766, 50 + 136)), Some(Hit::Scrollbar(0)));
        assert_eq!(hits.hit((100 + 766, 50 + 336)), Some(Hit::Scrollbar(500)));
    }

    #[test]
    fn render_records_scrolled_rows_controls_values_and_scrollbar() {
        let mut v = sample_view();
        v.top = Some((3, true));
        let (_, hits) = render_in(&v, 1080, 1080).expect("menu renders at 1080p");
        // Heading is at index 0; starting at top = 3 means first painted row is index 3.
        assert_eq!(hits.rows.first().map(|r| r.row), Some(3));
        assert!(hits.scrollbar.is_some(), "overflowing list must record scrollbar hit rect");
        assert_eq!(hits.values.len(), 4, "all four right-pane values must be clickable");
        let first_row = hits.rows[0];
        let mid_y = (first_row.rect[1] + first_row.rect[3]) / 2;
        assert_eq!(
            hits.hit((first_row.rect[0] + 20, mid_y)),
            Some(Hit::Row { row: 3, back: false, control: false, tag: false })
        );
        let arrow = first_row.back_arrow.expect("choice row must expose left arrow span");
        assert_eq!(
            hits.hit(((arrow.0 + arrow.1) / 2, mid_y)),
            Some(Hit::Row { row: 3, back: true, control: true, tag: false })
        );
        let val2 = hits.values[2].1;
        assert_eq!(
            hits.hit(((val2[0] + val2[2]) / 2, (val2[1] + val2[3]) / 2)),
            Some(Hit::Value(2))
        );
    }

    #[test]
    fn obsidian_pro_renders_rounded_frame_and_glides_row_highlight_cleanly() {
        forget();
        let mut v = sample_view();
        for (w, h) in [(1280, 720), (1920, 1080), (2560, 1440), (3840, 2160)] {
            let (pw, ph, px) = paint(&v, w, h).expect("F1 renders at resolution");
            assert!(pw <= w && ph <= h);
            assert_eq!(px[0][3], 0, "SDF rounded outer corner must be transparent at {w}x{h}");
        }
        // Moving selection to another row activates the critically-damped highlight spring.
        let _ = paint(&v, 1920, 1080);
        v.picked = 4;
        let _ = paint(&v, 1920, 1080);
        assert!(animating(), "row selection move must initiate highlight spring");
        forget();
        assert!(!animating(), "closing menu resets springs to idle");
    }

    #[test]
    fn vram_budget_card_and_transactional_apply_bar_render_across_severity_tiers() {
        forget();
        for (sev, used, pred, delta, badge) in [
            (0u8, 10.00f32, 12.24f32, 2294i32, "SAFE"),
            (1u8, 12.20f32, 13.85f32, 1690i32, "82%+ TIGHT"),
            (2u8, 13.40f32, 15.42f32, 2068i32, "WDDM SPILLOVER"),
        ] {
            let mut v = sample_view();
            v.compact = true;
            v.presets = Some((
                4,
                vec![
                    "Custom".into(),
                    "Xbox Series S".into(),
                    "Xbox Series X".into(),
                    "PS5 Pro".into(),
                    "Solstice Ultra RT".into(),
                ],
            ));
            v.vram = Some(VramBar {
                used_gib: used,
                predicted_gib: pred,
                budget_gib: 16.00,
                delta_mib: delta,
                severity: sev,
                badge: badge.into(),
                detail: "3 LIVE · 1 RESTART".into(),
            });
            v.waiting = Some(Waiting {
                title: "1 SETTING QUEUED".into(),
                rows: vec!["Sun shadow cascade res".into()],
                how: "Restart Now / Keep Playing".into(),
            });
            v.bar = Some(ActionBar {
                menus: vec![Trigger { prefix: Some("PROFILE".into()), label: "DEFAULT".into() }],
                zip: "ZIP LOGS".into(),
                close: "Revert Draft".into(),
                save: "Apply (4)".into(),
                focus: None,
                open: None,
                save_data: None,
            });
            let (pw, ph, px) = paint(&v, 2560, 1440).expect("F1 renders with VRAM bar and transactional bar");
            assert!(pw > 1000 && ph > 600);
            assert!(px.iter().any(|p| p[3] == 255));
        }
        forget();
    }
}
