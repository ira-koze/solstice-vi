//! Procedural PC Keyboard & Mouse diagram for GTA 6's `Settings -> Control Scheme`
//! screen (`data\ttdb\ui\platform.ttpf`).
//!
//! In retail Series X `1.0.2.1`, `data\ttdb\ui\platform.ttpf` is an `RDS5`
//! container holding a single `ETPF` texture (`1024 x 512`, `BC7`, console
//! display-tiled `Swizzle::SW_64KB_D`, hash `0xa55e8be9_366fb118`) depicting the
//! Xbox Series X controller. When keyboard prompts are active (either TrueKeys
//! or Darner MnK), Darner's DirectStorage file opener swaps in a procedurally
//! rendered, GTA 6–styled PC Keyboard & Mouse graphic driven by live bindings —
//! highlighting the player's actual movement, action, and mouse controls and
//! rendering live callout pills in the upper and lower margins, refreshed
//! automatically via generation-numbered temp files whenever keys change.
//!
//! Controlled via `DARNER_KBM_DIAGRAM`:
//! - unset / `auto` (default): follows active input device (KBM -> PC diagram,
//!   gamepad -> retail Xbox diagram).
//! - `0` / `off` / `false` / `no` / `xbox`: disabled (always retail Xbox diagram).
//! - `force` / `always` / `kbm` / `1` / `on`: always serve PC KBM diagram.

use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError, RwLock};

use darner_core::pad::PadControl;
use darner_formats::texture::{Desc, Dimension, Layout, Swizzle};

use super::NativePcKeys;

/// Texture dimensions of `data\ttdb\ui\platform.ttpf` (Series X 1.0.2.1).
pub(crate) const TEX_WIDTH: u32 = 1024;
pub(crate) const TEX_HEIGHT: u32 = 512;
const BLOCKS_X: usize = (TEX_WIDTH / 4) as usize;
const BLOCKS_Y: usize = (TEX_HEIGHT / 4) as usize;
const RAW_TEX_BYTES: usize = BLOCKS_X * BLOCKS_Y * 16; // 524,288 bytes (0x80000)

/// The `1024 x 512` texture is displayed on a ~`1.50:1` quad in Settings
/// (`475 x 316` at 1080p), stretching Y by `~1.332x`. We render in virtual
/// screen-proportional coordinates (`1024 x 682`) so circles, keycaps, scroll
/// wheels, and typography appear with true 1:1 proportions on screen.
const VIRTUAL_H: f32 = 682.0;

/// Exact 64-byte `ETPF` header from retail `data\ttdb\ui\platform.ttpf`
/// (`1024 x 512`, 1 mip, `BC7` / `SW_64KB_D`, entry hash `0xa55e8be9_366fb118`),
/// padded with zeros to 4096 bytes (`0x1000`) inside RDS5 block 0.
const ETPF_HEADER_PREFIX: [u8; 64] = [
    0x45, 0x54, 0x50, 0x46, 0x7A, 0x02, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00,
    0xFF, 0xC3, 0x7F, 0x00, 0x11, 0x03, 0x20, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x18, 0xB1, 0x6F, 0x36, 0xE9, 0x8B, 0x5E, 0xA5, 0x30, 0x72, 0xD4, 0xCF, 0x6A, 0x65, 0x6D, 0x76,
    0x95, 0x37, 0x1E, 0x80, 0xE0, 0x5D, 0x53, 0xA9, 0x01, 0x65, 0x18, 0x14, 0x07, 0x52, 0xCA, 0x8F,
];

const RDS5_HEADER_BYTES: usize = 0x100;
const ETPF_BLOCK_BYTES: usize = 0x1000;
/// Uncompressed logical size (`0x1000 + 0x80000 = 0x81000`) plus retail top tag `0x16`.
const RDS5_UNCOMPRESSED_TAG: u64 = 0x1600_0000_0008_1000;
/// Maximum byte length allowed by the title's path normalizer (`0x11348f0`, 255 bytes).
const MAX_TITLE_PATH_BYTES: usize = 240;

const OVERRIDE_PREFIX: &str = "darner-kbm-platform-g";

/// `DARNER_KBM_DIAGRAM` mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagramMode {
    Disabled,
    FollowPrompts,
    Force,
}

fn parse_diagram_mode(raw: Option<&str>) -> DiagramMode {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("0" | "off" | "false" | "no" | "xbox" | "disabled") => DiagramMode::Disabled,
        Some("1" | "on" | "true" | "yes" | "force" | "always" | "kbm") => DiagramMode::Force,
        _ => DiagramMode::FollowPrompts,
    }
}

fn diagram_mode() -> DiagramMode {
    static MODE: OnceLock<DiagramMode> = OnceLock::new();
    *MODE.get_or_init(|| parse_diagram_mode(std::env::var("DARNER_KBM_DIAGRAM").ok().as_deref()))
}

fn should_serve_with(mode: DiagramMode, active: bool) -> bool {
    match mode {
        DiagramMode::Disabled => false,
        DiagramMode::Force => true,
        DiagramMode::FollowPrompts => active,
    }
}

/// Runtime callback reporting whether keyboard & mouse is currently active (true -> PC diagram,
/// false -> retail Xbox controller diagram). Registered by `darner-input`.
static ACTIVE_PROVIDER: RwLock<Option<fn() -> bool>> = RwLock::new(None);
/// Runtime callback invoked before materializing `platform.ttpf` so live `truekeys.ini` or
/// `bindings.ini` edits are synced into [`super::update_bound_keys`] / [`super::update_native_keys`].
static SYNC_HOOK: RwLock<Option<fn()>> = RwLock::new(None);

/// Registers the predicate determining whether KBM is active for `DARNER_KBM_DIAGRAM=auto`.
pub fn set_active_provider(provider: fn() -> bool) {
    let mut slot = ACTIVE_PROVIDER.write().unwrap_or_else(PoisonError::into_inner);
    *slot = Some(provider);
}

/// Registers the hook called before serving `platform.ttpf` to pull live binding changes.
pub fn set_sync_hook(hook: fn()) {
    let mut slot = SYNC_HOOK.write().unwrap_or_else(PoisonError::into_inner);
    *slot = Some(hook);
}

/// Whether the Settings `Control Scheme` texture should serve the PC KBM diagram right now.
pub fn should_serve() -> bool {
    let active = ACTIVE_PROVIDER
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .map_or(true, |f| f());
    should_serve_with(diagram_mode(), active)
}

/// Monotonic generation bumped whenever live bindings change so the next
/// `platform.ttpf` open writes and serves a fresh versioned diagram file.
static DIAGRAM_GENERATION: AtomicU64 = AtomicU64::new(1);

/// Cached `(generation, directory, path)` of the last materialized diagram file.
/// Leaked `CString` entries are tiny (~60 bytes) and stay valid for concurrent
/// DirectStorage callers for the lifetime of the process.
static CACHED_FILE: Mutex<Option<(u64, PathBuf, &'static CString)>> = Mutex::new(None);
/// Per-call monotonic sequence so concurrent DirectStorage threads never race
/// on the same `.tmp` file name.
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Advances the Controls diagram generation after a live binding edit.
pub(crate) fn bump_generation() -> u64 {
    DIAGRAM_GENERATION.fetch_add(1, Ordering::AcqRel) + 1
}

#[cfg(test)]
pub(crate) fn current_generation() -> u64 {
    DIAGRAM_GENERATION.load(Ordering::Acquire)
}

/// Whether `path` (an ASCII/UTF-8 path passed to the title's DirectStorage file
/// opener) refers to `data\ttdb\ui\platform.ttpf`.
pub fn is_platform_ttpf_path(path: &[u8]) -> bool {
    const SUFFIX: &[u8] = b"ttdb/ui/platform.ttpf";
    if path.len() < SUFFIX.len() {
        return false;
    }
    let tail = &path[path.len() - SUFFIX.len()..];
    let matched = tail.iter().zip(SUFFIX.iter()).all(|(&a, &b)| {
        let norm = if a == b'\\' { b'/' } else { a.to_ascii_lowercase() };
        norm == b
    });
    if !matched {
        return false;
    }
    if path.len() == SUFFIX.len() {
        return true;
    }
    let prev = path[path.len() - SUFFIX.len() - 1];
    matches!(prev, b'/' | b'\\' | b':')
}

/// If `path` is `data\ttdb\ui\platform.ttpf` and the PC KBM diagram is enabled/active,
/// syncs live bindings, materializes the generation-versioned `RDS5`/`ETPF` override file,
/// and returns its NUL-terminated UTF-16 Windows path ready for `CreateFileW`.
pub fn override_wide_for_path(path: &[u8]) -> Option<Vec<u16>> {
    if !is_platform_ttpf_path(path) || !should_serve() {
        return None;
    }
    let hook = *SYNC_HOOK.read().unwrap_or_else(PoisonError::into_inner);
    if let Some(sync) = hook {
        sync();
    }
    let cstr = materialize_ttpf_path()?;
    #[cfg(windows)]
    {
        static LOGGED_GEN: AtomicU64 = AtomicU64::new(0);
        let generation = DIAGRAM_GENERATION.load(Ordering::Acquire);
        if LOGGED_GEN.swap(generation, Ordering::AcqRel) != generation {
            tracing::info!(
                generation,
                override_path = %cstr.to_string_lossy(),
                "prompts: serving PC KBM Settings diagram for data\\ttdb\\ui\\platform.ttpf"
            );
        }
    }
    Some(cstr.to_bytes().iter().map(|&b| u16::from(b)).chain([0]).collect())
}

/// Generates and caches our live binding-driven PC Keyboard & Mouse
/// `platform.ttpf` for the current generation, returning a NUL-terminated path
/// short enough for the title's path buffer.
pub fn materialize_ttpf_path() -> Option<&'static CString> {
    let generation = DIAGRAM_GENERATION.load(Ordering::Acquire);
    {
        let cache = CACHED_FILE.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((cached_gen, _, path)) = cache.as_ref()
            && *cached_gen == generation
        {
            return Some(*path);
        }
    }

    let bound = super::bound_keys_snapshot();
    let native = super::native_keys_snapshot();
    let (dir, cstr) = write_ttpf_for_generation(generation, bound.as_deref(), native)?;

    let mut cache = CACHED_FILE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((cached_gen, _, path)) = cache.as_ref()
        && *cached_gen >= generation
    {
        return Some(*path);
    }
    let leaked: &'static CString = Box::leak(Box::new(cstr));
    *cache = Some((generation, dir.clone(), leaked));
    drop(cache);
    // Best-effort cleanup of generations at least 2 behind (leaving `generation - 1`
    // intact in case DirectStorage still holds an open handle to it).
    if generation >= 3 {
        let stale = dir.join(format!("{OVERRIDE_PREFIX}{}.ttpf", generation - 2));
        let _ = std::fs::remove_file(stale);
    }
    Some(leaked)
}

fn candidate_temp_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::with_capacity(5);
    dirs.push(std::env::temp_dir());
    if let Some(cache) = std::env::var_os("DARNER_CACHE_DIR")
        && !cache.is_empty()
    {
        dirs.push(PathBuf::from(cache));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA")
        && !local.is_empty()
    {
        dirs.push(PathBuf::from(local).join("darner"));
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        dirs.push(parent.to_path_buf());
    }
    #[cfg(windows)]
    dirs.push(PathBuf::from(r"C:\Windows\Temp"));
    dirs
}

fn write_ttpf_into_dir(dir: &Path, generation: u64, bytes: &[u8]) -> Option<CString> {
    let filename = format!("{OVERRIDE_PREFIX}{generation}.ttpf");
    let target = dir.join(&filename);
    let raw_text = target.to_str()?;
    let text = raw_text.strip_prefix(r"\\?\").unwrap_or(raw_text);
    // Require ASCII-only paths <= 240 bytes so international Windows usernames
    // (non-ASCII `%TEMP%`) automatically fall back to `DARNER_CACHE_DIR` or `C:\Windows\Temp`.
    if text.is_empty() || !text.is_ascii() || text.len() > MAX_TITLE_PATH_BYTES {
        return None;
    }
    let cstr = CString::new(text).ok()?;
    let _ = std::fs::create_dir_all(dir);
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!("{filename}.{}.{seq}.tmp", std::process::id()));
    if std::fs::write(&tmp, bytes).is_err() {
        return None;
    }
    if std::fs::rename(&tmp, &target).is_err() {
        let _ = std::fs::remove_file(&tmp);
        std::fs::write(&target, bytes).ok()?;
    }
    Some(cstr)
}

fn write_ttpf_for_generation(
    generation: u64,
    bound: Option<&[(PadControl, Vec<u8>)]>,
    native: NativePcKeys,
) -> Option<(PathBuf, CString)> {
    let bytes = build_platform_ttpf_for(bound, native)?;
    for dir in candidate_temp_dirs() {
        if let Some(cstr) = write_ttpf_into_dir(&dir, generation, &bytes) {
            return Some((dir, cstr));
        }
    }
    None
}

/// Builds a complete, bit-compatible `RDS5`/`ETPF` `platform.ttpf` file
/// containing our procedurally rendered PC Keyboard & Mouse diagram for `bound`
/// and `native`.
pub fn build_platform_ttpf_for(
    bound: Option<&[(PadControl, Vec<u8>)]>,
    native: NativePcKeys,
) -> Option<Vec<u8>> {
    let rgba = render_kbm_diagram_rgba_for(bound, native);
    let linear_bc7 = encode_bc7_rgba(&rgba, TEX_WIDTH as usize, TEX_HEIGHT as usize);
    let tiled_bc7 = tile_sw64kb_d(&linear_bc7)?;
    pack_rds5_etpf(&tiled_bc7)
}

fn tile_sw64kb_d(linear_bc7: &[u8]) -> Option<Vec<u8>> {
    let layout = Layout::new(&Desc {
        dimension: Dimension::Tex2d,
        width: TEX_WIDTH,
        height: TEX_HEIGHT,
        depth: 1,
        mips: 1,
        element_bytes: 16,
        block: 4,
        samples: 1,
        swizzle: Swizzle::SW_64KB_D,
    })
    .ok()?;
    if layout.size as usize != RAW_TEX_BYTES {
        return None;
    }
    let mut tiled = vec![0u8; RAW_TEX_BYTES];
    layout
        .tile(&mut tiled, 0, 0, linear_bc7, BLOCKS_X * 16, 0)
        .ok()?;
    Some(tiled)
}

fn pack_rds5_etpf(tiled_bc7: &[u8]) -> Option<Vec<u8>> {
    if tiled_bc7.len() != RAW_TEX_BYTES {
        return None;
    }
    let bound = zlib_rs::compress_bound(tiled_bc7.len());
    let mut compressed = vec![0u8; bound];
    let (written, rc) =
        zlib_rs::compress_slice(&mut compressed, tiled_bc7, zlib_rs::DeflateConfig::new(6));
    if rc != zlib_rs::ReturnCode::Ok {
        return None;
    }
    let zlib_len = written.len();
    let padded_len = zlib_len.next_multiple_of(256);
    let pad = (padded_len - zlib_len) as u64;
    let end_disk = RDS5_HEADER_BYTES + ETPF_BLOCK_BYTES + padded_len;
    let end_256 = (end_disk / 256) as u64;
    if pad >= 4096 || end_256 >= (1u64 << 29) {
        return None;
    }

    let mut out = vec![0u8; end_disk];
    out[0..4].copy_from_slice(b"RDS5");
    out[4..8].copy_from_slice(&3u32.to_le_bytes());
    out[8..16].copy_from_slice(&RDS5_UNCOMPRESSED_TAG.to_le_bytes());
    // Entry 0: disk 0x100 (1 * 256), logical 0x0000, uncompressed.
    let e0: u64 = 0x0000_0000_0000_0001;
    // Entry 1: disk 0x1100 (0x11 * 256), logical 0x1000 (1 << 30), zlib (1 << 29), pad in bits 52..64.
    let e1: u64 = (pad << 52) | (1u64 << 30) | (1u64 << 29) | 0x11;
    // Entry 2 (EOF): disk end_256 * 256, logical 0x81000 (0x81 << 30), repeats previous z + pad.
    let e2: u64 = (pad << 52) | (0x81u64 << 30) | (1u64 << 29) | end_256;
    out[16..24].copy_from_slice(&e0.to_le_bytes());
    out[24..32].copy_from_slice(&e1.to_le_bytes());
    out[32..40].copy_from_slice(&e2.to_le_bytes());

    // Block 0: 4096-byte ETPF texture descriptor.
    out[RDS5_HEADER_BYTES..RDS5_HEADER_BYTES + ETPF_HEADER_PREFIX.len()]
        .copy_from_slice(&ETPF_HEADER_PREFIX);
    // Block 1: zlib-compressed tiled BC7 payload (zero-padded to 256-byte boundary).
    let payload_start = RDS5_HEADER_BYTES + ETPF_BLOCK_BYTES;
    out[payload_start..payload_start + zlib_len].copy_from_slice(&compressed[..zlib_len]);
    Some(out)
}

// ---------------------------------------------------------------------------
// Live Binding Resolution for Keyboard Highlights & Action Callouts
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyRole {
    Unbound,
    Modifier,
    NativePc,
    BoundAction,
    MenuAccent,
    MoveAccent,
    Space,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CalloutTone {
    StandardWhite,
    HeroPink,
    NativeCyan,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CalloutSpec {
    badge: String,
    action: &'static str,
    tone: CalloutTone,
}

#[derive(Clone, Debug)]
struct DiagramBindings {
    move_vks: Vec<u8>,
    menu_vks: Vec<u8>,
    action_vks: Vec<u8>,
    native_vks: Vec<u8>,
    lmb_bound: bool,
    rmb_bound: bool,
    mmb_bound: bool,
    m4_bound: bool,
    m5_bound: bool,
    top_callouts: [CalloutSpec; 4],
    bottom_row1: [CalloutSpec; 4],
    bottom_row2: [CalloutSpec; 4],
}

fn canonical_vk(vk: u8) -> u8 {
    match vk {
        0xA0 | 0xA1 => 0x10, // LShift / RShift -> Shift
        0xA2 | 0xA3 => 0x11, // LCtrl / RCtrl -> Ctrl
        0xA4 | 0xA5 => 0x12, // LAlt / RAlt -> Alt
        other => other,
    }
}

fn vk_matches(bound_vks: &[u8], key_vks: &[u8]) -> bool {
    key_vks.iter().any(|&kv| {
        let ck = canonical_vk(kv);
        bound_vks.iter().any(|&bv| bv == kv || canonical_vk(bv) == ck)
    })
}

fn primary_vk(bound: Option<&[(PadControl, Vec<u8>)]>, control: PadControl, default_vk: u8) -> u8 {
    let Some(bound) = bound else {
        return default_vk;
    };
    let mut mentioned = false;
    for (c, keys) in bound {
        if *c == control {
            mentioned = true;
            if let Some(&vk) = keys.iter().find(|&&vk| vk != 0) {
                return vk;
            }
        }
    }
    if mentioned { 0 } else { default_vk }
}

fn all_vks_for(bound: Option<&[(PadControl, Vec<u8>)]>, control: PadControl, default_vk: u8) -> Vec<u8> {
    let Some(bound) = bound else {
        return vec![default_vk];
    };
    let mut mentioned = false;
    let mut found = Vec::new();
    for (c, keys) in bound {
        if *c == control {
            mentioned = true;
            found.extend(keys.iter().copied().filter(|&vk| vk != 0));
        }
    }
    if mentioned {
        found
    } else {
        vec![default_vk]
    }
}

/// Formats any Windows VK into a crisp 1..=4 character uppercase badge label
/// using glyphs supported by [`glyph_segments`].
fn short_badge_label(vk: u8) -> String {
    match vk {
        0 => "---".to_owned(),
        0x01 => "LMB".to_owned(),
        0x02 => "RMB".to_owned(),
        0x04 => "MMB".to_owned(),
        0x05 => "M4".to_owned(),
        0x06 => "M5".to_owned(),
        0x08 => "BKSP".to_owned(),
        0x09 => "TAB".to_owned(),
        0x0D => "ENT".to_owned(),
        0x10 | 0xA0 | 0xA1 => "SHFT".to_owned(),
        0x11 | 0xA2 | 0xA3 => "CTRL".to_owned(),
        0x12 | 0xA4 | 0xA5 => "ALT".to_owned(),
        0x14 => "CAPS".to_owned(),
        0x1B => "ESC".to_owned(),
        0x20 => "SPC".to_owned(),
        0x21 => "PGUP".to_owned(),
        0x22 => "PGDN".to_owned(),
        0x23 => "END".to_owned(),
        0x24 => "HOME".to_owned(),
        0x25 => "<".to_owned(),
        0x26 => "^".to_owned(),
        0x27 => ">".to_owned(),
        0x28 => "v".to_owned(),
        0x2D => "INS".to_owned(),
        0x2E => "DEL".to_owned(),
        0x60..=0x69 => format!("N{}", vk - 0x60),
        0x6A => "N*".to_owned(),
        0x6B => "N+".to_owned(),
        0x6D => "N-".to_owned(),
        0x6E => "N.".to_owned(),
        0x6F => "N/".to_owned(),
        0x70..=0x7B => format!("F{}", vk - 0x6F),
        0xBA => ";".to_owned(),
        0xBB => "=".to_owned(),
        0xBC => ",".to_owned(),
        0xBD => "-".to_owned(),
        0xBE => ".".to_owned(),
        0xBF => "/".to_owned(),
        0xC0 => "~".to_owned(),
        0xDB => "[".to_owned(),
        0xDC => "\\".to_owned(),
        0xDD => "]".to_owned(),
        0xDE => "'".to_owned(),
        b'0'..=b'9' | b'A'..=b'Z' => (vk as char).to_string(),
        _ => "KEY".to_owned(),
    }
}

fn format_move_badge(up: u8, left: u8, down: u8, right: u8) -> String {
    if [up, left, down, right] == [0, 0, 0, 0] {
        return "---".to_owned();
    }
    if [up, left, down, right] == [0x26, 0x25, 0x28, 0x27] {
        return "ARRW".to_owned();
    }
    let parts = [up, left, down, right].map(short_badge_label);
    if [up, left, down, right].iter().all(|&vk| vk != 0) && parts.iter().all(|p| p.len() == 1) {
        parts.concat()
    } else if up != 0 && down != 0 && parts[0].len() <= 2 && parts[2].len() <= 2 {
        format!("{}/{}", parts[0], parts[2])
    } else if up != 0 {
        parts[0].clone()
    } else if let Some(first) = [left, down, right].into_iter().find(|&vk| vk != 0) {
        short_badge_label(first)
    } else {
        "---".to_owned()
    }
}

fn format_pair_badge(a: u8, b: u8) -> String {
    let sa = if a != 0 { short_badge_label(a) } else { "-".to_owned() };
    let sb = if b != 0 { short_badge_label(b) } else { "-".to_owned() };
    if sa.len() + 1 + sb.len() <= 5 {
        format!("{sa}/{sb}")
    } else if a != 0 {
        sa
    } else {
        sb
    }
}

impl DiagramBindings {
    fn from_bound_and_native(bound: Option<&[(PadControl, Vec<u8>)]>, native: NativePcKeys) -> Self {
        use PadControl as C;
        let move_up = primary_vk(bound, C::LeftStickUp, b'W');
        let move_left = primary_vk(bound, C::LeftStickLeft, b'A');
        let move_down = primary_vk(bound, C::LeftStickDown, b'S');
        let move_right = primary_vk(bound, C::LeftStickRight, b'D');

        let sprint = primary_vk(bound, C::A, 0x10);
        let jump = primary_vk(bound, C::X, 0x20);
        let crouch = primary_vk(bound, C::LeftStick, 0x11);
        let vehicle = primary_vk(bound, C::Y, b'F');
        let reload = primary_vk(bound, C::B, b'R');
        let shoot = primary_vk(bound, C::RightTrigger, 0x01);
        let aim = primary_vk(bound, C::LeftTrigger, 0x02);

        let mut move_vks = Vec::new();
        for (c, def) in [
            (C::LeftStickUp, b'W'),
            (C::LeftStickLeft, b'A'),
            (C::LeftStickDown, b'S'),
            (C::LeftStickRight, b'D'),
        ] {
            move_vks.extend(all_vks_for(bound, c, def));
        }
        let menu_vks = all_vks_for(bound, C::Menu, 0x1B);

        let mut action_vks = Vec::new();
        for (c, def) in [
            (C::A, 0x10),
            (C::X, 0x20),
            (C::LeftStick, 0x11),
            (C::Y, b'F'),
            (C::B, b'R'),
            (C::RightShoulder, b'Q'),
            (C::LeftShoulder, 0x09),
            (C::RightStick, b'C'),
            (C::View, b'V'),
            (C::Right, b'E'),
            (C::Up, 0x26),
            (C::Down, 0x28),
            (C::Left, 0x25),
        ] {
            action_vks.extend(all_vks_for(bound, c, def));
        }

        // Native PC shortcuts highlighted with Vice-cyan accents on the keyboard.
        let mut native_vks = Vec::new();
        for vk in [
            native.map,
            native.camera,
            native.holster,
            native.weapon_mode,
            native.reveal_hud,
            native.walk_toggle,
            native.quick_throw,
            native.photo_mode,
        ] {
            if vk != 0 {
                native_vks.push(vk);
            }
        }
        if native.quick_weapon_slots {
            native_vks.extend(b'1'..=b'8');
        }

        // Check mouse buttons across every bound control so M4/M5 glow
        // whenever any action uses them.
        let mut all_vks = action_vks.clone();
        all_vks.extend(&move_vks);
        all_vks.extend(&menu_vks);
        all_vks.extend(&native_vks);
        all_vks.push(shoot);
        all_vks.push(aim);
        if let Some(entries) = bound {
            for (_, keys) in entries {
                all_vks.extend(keys.iter().copied());
            }
        } else {
            all_vks.extend([0x04, 0x05, 0x06]);
        }

        let slots_badge = if native.quick_weapon_slots {
            "1-8".to_owned()
        } else {
            "OFF".to_owned()
        };

        Self {
            move_vks,
            menu_vks,
            action_vks,
            native_vks,
            lmb_bound: all_vks.contains(&0x01),
            rmb_bound: all_vks.contains(&0x02),
            mmb_bound: all_vks.contains(&0x04),
            m4_bound: all_vks.contains(&0x05),
            m5_bound: all_vks.contains(&0x06),
            top_callouts: [
                CalloutSpec {
                    badge: format_move_badge(move_up, move_left, move_down, move_right),
                    action: "MOVE",
                    tone: CalloutTone::HeroPink,
                },
                CalloutSpec {
                    badge: short_badge_label(sprint),
                    action: "SPRINT",
                    tone: CalloutTone::StandardWhite,
                },
                CalloutSpec {
                    badge: short_badge_label(jump),
                    action: "JUMP",
                    tone: CalloutTone::StandardWhite,
                },
                CalloutSpec {
                    badge: short_badge_label(crouch),
                    action: "CROUCH",
                    tone: CalloutTone::StandardWhite,
                },
            ],
            bottom_row1: [
                CalloutSpec {
                    badge: short_badge_label(shoot),
                    action: "SHOOT",
                    tone: CalloutTone::HeroPink,
                },
                CalloutSpec {
                    badge: short_badge_label(aim),
                    action: "AIM",
                    tone: CalloutTone::HeroPink,
                },
                CalloutSpec {
                    badge: short_badge_label(vehicle),
                    action: "USE/VEH",
                    tone: CalloutTone::StandardWhite,
                },
                CalloutSpec {
                    badge: short_badge_label(reload),
                    action: "RELOAD",
                    tone: CalloutTone::StandardWhite,
                },
            ],
            bottom_row2: [
                CalloutSpec {
                    badge: slots_badge,
                    action: "SLOTS",
                    tone: CalloutTone::NativeCyan,
                },
                CalloutSpec {
                    badge: format_pair_badge(native.map, native.camera),
                    action: "MAP/CAM",
                    tone: CalloutTone::NativeCyan,
                },
                CalloutSpec {
                    badge: format_pair_badge(native.holster, native.weapon_mode),
                    action: "HOL/MOD",
                    tone: CalloutTone::NativeCyan,
                },
                CalloutSpec {
                    badge: format_pair_badge(native.reveal_hud, native.walk_toggle),
                    action: "HUD/WLK",
                    tone: CalloutTone::NativeCyan,
                },
            ],
        }
    }

    fn key_role(&self, vks: &[u8], is_modifier: bool, is_space: bool) -> KeyRole {
        if vk_matches(&self.move_vks, vks) {
            return KeyRole::MoveAccent;
        }
        if vk_matches(&self.menu_vks, vks) {
            return KeyRole::MenuAccent;
        }
        if is_space {
            return KeyRole::Space;
        }
        if vk_matches(&self.action_vks, vks) {
            return KeyRole::BoundAction;
        }
        if vk_matches(&self.native_vks, vks) {
            return KeyRole::NativePc;
        }
        if is_modifier {
            KeyRole::Modifier
        } else {
            KeyRole::Unbound
        }
    }
}

// ---------------------------------------------------------------------------
// Procedural PC Keyboard & Mouse Renderer (GTA 6 Vice City Art Direction)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct KeyDef {
    x0: f32,
    x1: f32,
    y0: f32,
    y1: f32,
    label: &'static str,
    role: KeyRole,
    bound_space: bool,
}

/// Top and bottom GTA-style action callout strip geometry (`1024 x 682` virtual).
const STRIP_X0: f32 = 22.0;
const STRIP_X1: f32 = 1000.0;
const PILL_GAP: f32 = 14.0;
const PILL_W: f32 = (STRIP_X1 - STRIP_X0 - 3.0 * PILL_GAP) * 0.25; // 234.0
const PILL_H: f32 = 46.0;
const TOP_STRIP_Y0: f32 = 24.0;
const BOT_ROW1_Y0: f32 = 524.0;
const BOT_ROW2_Y0: f32 = 588.0;

/// Compact 65% ANSI mechanical keyboard geometry in `1024 x 682` virtual space.
const KB_X0: f32 = 22.0;
const KB_X1: f32 = 734.0;
const KB_Y0: f32 = 96.0;
const KB_Y1: f32 = 496.0;
const KB_CX: f32 = (KB_X0 + KB_X1) * 0.5;
const KB_CY: f32 = (KB_Y0 + KB_Y1) * 0.5;
const KB_HX: f32 = (KB_X1 - KB_X0) * 0.5;
const KB_HY: f32 = (KB_Y1 - KB_Y0) * 0.5;
const KB_RADIUS: f32 = 23.0;

const WELL_X0: f32 = 46.0;
const WELL_X1: f32 = 710.0;
const WELL_Y0: f32 = 136.0;
const WELL_Y1: f32 = 442.0;

const GRID_X0: f32 = 54.0;
const GRID_Y0: f32 = 144.0;
const UNIT_W: f32 = 43.2; // 15.0 * 43.2 = 648.0 -> 54.0 .. 702.0
const ROW_H: f32 = 58.0; // 5 * 58.0 = 290.0 -> 144.0 .. 434.0
const KEY_GAP_X: f32 = 4.4;
const KEY_GAP_Y: f32 = 5.2;

/// Ergonomic PC gaming mouse geometry in `1024 x 682` virtual space.
const MOUSE_CX: f32 = 884.0;
const MOUSE_Y0: f32 = 104.0;
const MOUSE_Y1: f32 = 494.0;

fn build_keyboard_rows(bindings: &DiagramBindings) -> [Vec<KeyDef>; 5] {
    // (label, units, matching VKs, is_modifier, is_space)
    type KeySpec = (&'static str, f32, &'static [u8], bool, bool);
    let spec: [&[KeySpec]; 5] = [
        // Row 0: Esc + 1..= + Del/Bksp (15.0u)
        &[
            ("ESC", 1.25, &[0x1B], true, false),
            ("1", 1.0, b"1", false, false),
            ("2", 1.0, b"2", false, false),
            ("3", 1.0, b"3", false, false),
            ("4", 1.0, b"4", false, false),
            ("5", 1.0, b"5", false, false),
            ("6", 1.0, b"6", false, false),
            ("7", 1.0, b"7", false, false),
            ("8", 1.0, b"8", false, false),
            ("9", 1.0, b"9", false, false),
            ("0", 1.0, b"0", false, false),
            ("-", 1.0, &[0xBD], false, false),
            ("=", 1.0, &[0xBB], false, false),
            ("DEL", 1.75, &[0x08, 0x2E], true, false),
        ],
        // Row 1: Tab + QWERTY..[] + \ (15.0u)
        &[
            ("TAB", 1.5, &[0x09], true, false),
            ("Q", 1.0, b"Q", false, false),
            ("W", 1.0, b"W", false, false),
            ("E", 1.0, b"E", false, false),
            ("R", 1.0, b"R", false, false),
            ("T", 1.0, b"T", false, false),
            ("Y", 1.0, b"Y", false, false),
            ("U", 1.0, b"U", false, false),
            ("I", 1.0, b"I", false, false),
            ("O", 1.0, b"O", false, false),
            ("P", 1.0, b"P", false, false),
            ("[", 1.0, &[0xDB], false, false),
            ("]", 1.0, &[0xDD], false, false),
            ("\\", 1.5, &[0xDC], true, false),
        ],
        // Row 2: Caps + ASDF..;' + Enter (15.0u)
        &[
            ("CAPS", 1.75, &[0x14], true, false),
            ("A", 1.0, b"A", false, false),
            ("S", 1.0, b"S", false, false),
            ("D", 1.0, b"D", false, false),
            ("F", 1.0, b"F", false, false),
            ("G", 1.0, b"G", false, false),
            ("H", 1.0, b"H", false, false),
            ("J", 1.0, b"J", false, false),
            ("K", 1.0, b"K", false, false),
            ("L", 1.0, b"L", false, false),
            (";", 1.0, &[0xBA], false, false),
            ("'", 1.0, &[0xDE], false, false),
            ("ENTER", 2.25, &[0x0D], true, false),
        ],
        // Row 3: Shift + ZXCV../ + Shift + Up (15.0u)
        &[
            ("SHIFT", 2.25, &[0x10, 0xA0], true, false),
            ("Z", 1.0, b"Z", false, false),
            ("X", 1.0, b"X", false, false),
            ("C", 1.0, b"C", false, false),
            ("V", 1.0, b"V", false, false),
            ("B", 1.0, b"B", false, false),
            ("N", 1.0, b"N", false, false),
            ("M", 1.0, b"M", false, false),
            (",", 1.0, &[0xBC], false, false),
            (".", 1.0, &[0xBE], false, false),
            ("/", 1.0, &[0xBF], false, false),
            ("SHIFT", 1.75, &[0xA1], true, false),
            ("^", 1.0, &[0x26], true, false),
        ],
        // Row 4: Ctrl + Win + Alt + Space + Alt + Fn + Left Down Right (15.0u)
        &[
            ("CTRL", 1.5, &[0x11, 0xA2], true, false),
            ("WIN", 1.25, &[0x5B], true, false),
            ("ALT", 1.25, &[0x12, 0xA4], true, false),
            ("SPACE", 5.75, &[0x20], true, true),
            ("ALT", 1.25, &[0xA5], true, false),
            ("FN", 1.0, &[], true, false),
            ("<", 1.0, &[0x25], true, false),
            ("v", 1.0, &[0x28], true, false),
            (">", 1.0, &[0x27], true, false),
        ],
    ];

    std::array::from_fn(|r| {
        let mut cursor = GRID_X0;
        let y0 = GRID_Y0 + r as f32 * ROW_H + KEY_GAP_Y * 0.5;
        let y1 = y0 + ROW_H - KEY_GAP_Y;
        spec[r]
            .iter()
            .map(|&(label, units, vks, is_mod, is_space)| {
                let w = units * UNIT_W;
                let key = KeyDef {
                    x0: cursor + KEY_GAP_X * 0.5,
                    x1: cursor + w - KEY_GAP_X * 0.5,
                    y0,
                    y1,
                    label,
                    role: bindings.key_role(vks, is_mod, is_space),
                    bound_space: is_space && vk_matches(&bindings.action_vks, vks),
                };
                cursor += w;
                key
            })
            .collect()
    })
}

/// Renders the `1024 x 512` straight/outline-clean RGBA8 PC Keyboard & Mouse
/// artwork using live `bound` + `native` bindings with 4-sample rotated-grid
/// supersampling in virtual `1024 x 682` screen space.
pub(crate) fn render_kbm_diagram_rgba_for(
    bound: Option<&[(PadControl, Vec<u8>)]>,
    native: NativePcKeys,
) -> Vec<u8> {
    let bindings = DiagramBindings::from_bound_and_native(bound, native);
    let rows = build_keyboard_rows(&bindings);
    let w = TEX_WIDTH as usize;
    let h = TEX_HEIGHT as usize;
    let mut rgba = vec![0u8; w * h * 4];
    let y_scale = VIRTUAL_H / TEX_HEIGHT as f32;
    // Rotated-grid 4x supersampling offsets for crisp diagonal & curved edges.
    const RGSS: [(f32, f32); 4] = [
        (-0.375, -0.125),
        (0.125, -0.375),
        (-0.125, 0.375),
        (0.375, 0.125),
    ];

    for ty in 0..h {
        let base_y = ty as f32 + 0.5;
        let vy_c = base_y * y_scale;
        if !(14.0..=648.0).contains(&vy_c) {
            continue;
        }
        for tx in 0..w {
            let base_x = tx as f32 + 0.5;
            if !(10.0..=1014.0).contains(&base_x) {
                continue;
            }
            let mut acc_r = 0.0f32;
            let mut acc_g = 0.0f32;
            let mut acc_b = 0.0f32;
            let mut acc_a = 0.0f32;
            for &(ox, oy) in &RGSS {
                let vx = base_x + ox;
                let vy = (base_y + oy) * y_scale;
                let [r, g, b, a] = sample_scene(vx, vy, &rows, &bindings);
                acc_r += r * a;
                acc_g += g * a;
                acc_b += b * a;
                acc_a += a;
            }
            let a = acc_a * 0.25;
            if a > 1.0 / 512.0 {
                let inv = 1.0 / acc_a;
                let r = (acc_r * inv).clamp(0.0, 1.0);
                let g = (acc_g * inv).clamp(0.0, 1.0);
                let b = (acc_b * inv).clamp(0.0, 1.0);
                let idx = (ty * w + tx) * 4;
                rgba[idx] = (r * 255.0 + 0.5) as u8;
                rgba[idx + 1] = (g * 255.0 + 0.5) as u8;
                rgba[idx + 2] = (b * 255.0 + 0.5) as u8;
                rgba[idx + 3] = (a.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            }
        }
    }
    rgba
}

#[inline]
fn sample_scene(x: f32, y: f32, rows: &[Vec<KeyDef>; 5], bindings: &DiagramBindings) -> [f32; 4] {
    if y < 82.0 {
        return sample_callout_row(x, y, TOP_STRIP_Y0, &bindings.top_callouts);
    }
    if y > 512.0 {
        if y < 580.0 {
            return sample_callout_row(x, y, BOT_ROW1_Y0, &bindings.bottom_row1);
        }
        return sample_callout_row(x, y, BOT_ROW2_Y0, &bindings.bottom_row2);
    }
    if x < 746.0 {
        sample_keyboard(x, y, rows)
    } else {
        sample_mouse(x, y, bindings)
    }
}

/// Evaluates a horizontal row of 4 crisp GTA-style `[BADGE] ACTION` callout
/// pills with dark translucent obsidian backdrop, thin pearl-lavender border,
/// and embedded keycap badge.
fn sample_callout_row(x: f32, y: f32, y0: f32, specs: &[CalloutSpec; 4]) -> [f32; 4] {
    let cy = y0 + PILL_H * 0.5;
    if (y - cy).abs() > PILL_H * 0.5 + 5.5 || x < STRIP_X0 - 5.0 || x > STRIP_X1 + 5.0 {
        return [0.0, 0.0, 0.0, 0.0];
    }
    let pitch = PILL_W + PILL_GAP;
    let idx = ((x - STRIP_X0 + PILL_GAP * 0.5) / pitch).floor() as isize;
    if !(0..4).contains(&idx) {
        return [0.0, 0.0, 0.0, 0.0];
    }
    let i = idx as usize;
    let px0 = STRIP_X0 + i as f32 * pitch;
    let cx = px0 + PILL_W * 0.5;
    let hx = PILL_W * 0.5;
    let hy = PILL_H * 0.5;
    let d_pill = sd_rounded_box(x - cx, y - cy, hx, hy, 12.0);
    const BORDER_W: f32 = 3.2;
    if d_pill > BORDER_W + 2.0 {
        return [0.0, 0.0, 0.0, 0.0];
    }

    let outer_alpha = smoothstep(BORDER_W + 1.2, BORDER_W - 1.2, d_pill);
    if outer_alpha <= 0.0 {
        return [0.0, 0.0, 0.0, 0.0];
    }

    let ink = [0.055, 0.040, 0.082];
    if d_pill > 1.2 {
        return [ink[0], ink[1], ink[2], outer_alpha];
    }

    let spec = &specs[i];
    // Sleek dark obsidian pill interior with subtle top-to-bottom depth.
    let v = ((y - y0) / PILL_H).clamp(0.0, 1.0);
    let mut col = lerp3([0.145, 0.115, 0.215], [0.095, 0.075, 0.148], v);

    // Subtle luminous pearl-lavender / Vice-pink / Vice-cyan hairline border.
    let inner_rim = smoothstep(-3.4, -0.6, d_pill) * smoothstep(1.0, -0.8, d_pill);
    let rim_col = match spec.tone {
        CalloutTone::HeroPink => [0.955, 0.440, 0.675],
        CalloutTone::NativeCyan => [0.300, 0.865, 0.960],
        CalloutTone::StandardWhite => [0.740, 0.665, 0.865],
    };
    col = lerp3(col, rim_col, inner_rim * 0.85);

    // Embedded left keycap badge (`78 x 32` px).
    let badge_w = 78.0f32;
    let badge_h = 32.0f32;
    let badge_cx = px0 + 8.0 + badge_w * 0.5;
    let d_badge = sd_rounded_box(x - badge_cx, y - cy, badge_w * 0.5, badge_h * 0.5, 7.0);
    if d_badge < 1.5 {
        let bm = smoothstep(1.0, -1.0, d_badge);
        let bv = ((y - (cy - badge_h * 0.5)) / badge_h).clamp(0.0, 1.0);
        let (mut bcol, btext) = match spec.tone {
            CalloutTone::HeroPink => (
                lerp3([0.975, 0.455, 0.690], [0.835, 0.275, 0.545], bv),
                [1.000, 1.000, 1.000],
            ),
            CalloutTone::NativeCyan => (
                lerp3([0.335, 0.905, 0.985], [0.165, 0.720, 0.860], bv),
                [0.065, 0.085, 0.140],
            ),
            CalloutTone::StandardWhite => (
                lerp3([0.995, 0.990, 1.000], [0.895, 0.858, 0.952], bv),
                [0.105, 0.082, 0.155],
            ),
        };
        let n = spec.badge.len().max(1) as f32;
        let width_per_h = n * 0.62 + (n - 1.0).max(0.0) * 0.24;
        let max_w = badge_w - 14.0;
        let gh = 17.5f32.min(max_w / width_per_h);
        let stroke = 2.0 * (gh / 17.5).max(0.50);
        let d_txt = sd_label(x, y, badge_cx, cy + 0.5, &spec.badge, gh, stroke);
        if d_txt < 1.5 {
            bcol = lerp3(bcol, btext, smoothstep(0.95, -0.85, d_txt));
        }
        col = lerp3(col, bcol, bm);
    }

    // Crisp bold uppercase action label on the right half of the pill.
    let label_x0 = px0 + 8.0 + badge_w + 8.0;
    let label_x1 = px0 + PILL_W - 10.0;
    let label_cx = (label_x0 + label_x1) * 0.5;
    let max_lw = (label_x1 - label_x0).max(20.0);
    let ln = spec.action.len().max(1) as f32;
    let l_wph = ln * 0.62 + (ln - 1.0).max(0.0) * 0.24;
    let lh = 16.5f32.min(max_lw / l_wph);
    let lstroke = 1.75 * (lh / 16.5).max(0.78);
    let d_act = sd_label(x, y, label_cx, cy + 0.5, spec.action, lh, lstroke);
    if d_act < 1.5 {
        col = lerp3(col, [0.975, 0.968, 0.995], smoothstep(0.95, -0.85, d_act));
    }

    let body_mask = smoothstep(1.1, -1.1, d_pill);
    let final_rgb = lerp3(ink, col, body_mask);
    [final_rgb[0], final_rgb[1], final_rgb[2], outer_alpha]
}

/// Evaluates the pearl-white + Vice-lavender mechanical keyboard with recessed
/// obsidian key well, 3D beveled keycaps driven by live bindings, and bold
/// black outer silhouette matching GTA 6's Control Scheme art style.
fn sample_keyboard(x: f32, y: f32, rows: &[Vec<KeyDef>; 5]) -> [f32; 4] {
    let d_body = sd_rounded_box(x - KB_CX, y - KB_CY, KB_HX, KB_HY, KB_RADIUS);
    const OUTLINE_W: f32 = 7.5;
    if d_body > OUTLINE_W + 2.5 {
        return [0.0, 0.0, 0.0, 0.0];
    }

    // Outer silhouette alpha (crisp black #0D0A14 outer rim matching Xbox art).
    let outer_alpha = smoothstep(OUTLINE_W + 1.4, OUTLINE_W - 1.4, d_body);
    if outer_alpha <= 0.0 {
        return [0.0, 0.0, 0.0, 0.0];
    }

    let ink = [0.055, 0.040, 0.082];
    if d_body > 1.5 {
        return [ink[0], ink[1], ink[2], outer_alpha];
    }

    // Pearl-white to pale Vice-lavender glossy shell gradient (mirrors retail controller).
    let u = ((x - KB_X0) / (KB_X1 - KB_X0)).clamp(0.0, 1.0);
    let v = ((y - KB_Y0) / (KB_Y1 - KB_Y0)).clamp(0.0, 1.0);
    let mut col = lerp3([0.996, 0.992, 1.000], [0.915, 0.878, 0.968], u * 0.55 + v * 0.45);

    // Subtle diagonal glossy reflection band across the white chassis.
    let diag = (u * 0.72 + v * 0.46 - 0.52).abs();
    let gloss = smoothstep(0.18, 0.02, diag) * 0.065;
    col = add_clamped3(col, [gloss, gloss * 0.98, gloss]);

    // 3D front chassis lip bevel along the bottom edge.
    let lip_y = KB_Y1 - 40.0;
    let lip_t = smoothstep(lip_y - 4.0, lip_y + 8.0, y);
    if lip_t > 0.0 {
        let lip_shade = lerp3(
            [0.855, 0.812, 0.922],
            [0.750, 0.695, 0.848],
            ((y - lip_y) / 40.0).clamp(0.0, 1.0),
        );
        col = lerp3(col, lip_shade, lip_t);
        let ridge = smoothstep(3.5, 0.0, (y - lip_y - 1.0).abs()) * 0.14;
        col = add_clamped3(col, [ridge, ridge, ridge]);
    }

    // Soft lavender ambient bounce along outer rim inside the black border.
    let edge_tint = smoothstep(-20.0, -2.0, d_body) * (0.28 + 0.35 * v);
    col = lerp3(col, [0.805, 0.715, 0.925], edge_tint * 0.55);

    // Subtle top-bezel brand accent bar & 3 status LEDs.
    let bezel_cy = KB_Y0 + 20.0;
    let d_bar = sd_rounded_box(x - 102.0, y - bezel_cy, 44.0, 3.6, 3.4);
    if d_bar < 1.5 {
        let m = smoothstep(1.2, -1.2, d_bar);
        col = lerp3(col, [0.945, 0.435, 0.660], m * 0.88);
    }
    for (idx, &lx) in [660.0f32, 678.0, 696.0].iter().enumerate() {
        let d_led = hypot2(x - lx, y - bezel_cy) - 4.0;
        if d_led < 1.5 {
            let m = smoothstep(1.2, -1.2, d_led);
            let led_col = if idx == 0 {
                [0.955, 0.435, 0.665] // Vice pink power indicator
            } else {
                [0.620, 0.575, 0.710]
            };
            col = lerp3(col, led_col, m);
        }
    }

    // Recessed obsidian key well.
    let well_cx = (WELL_X0 + WELL_X1) * 0.5;
    let well_cy = (WELL_Y0 + WELL_Y1) * 0.5;
    let d_well = sd_rounded_box(
        x - well_cx,
        y - well_cy,
        (WELL_X1 - WELL_X0) * 0.5,
        (WELL_Y1 - WELL_Y0) * 0.5,
        11.0,
    );
    if d_well < 3.0 {
        if d_well > -1.0 {
            let rim = smoothstep(2.5, 0.0, d_well.abs());
            let bevel_col = if y < well_cy {
                [0.72, 0.67, 0.80]
            } else {
                [1.0, 0.99, 1.0]
            };
            col = lerp3(col, bevel_col, rim * 0.55);
        }
        let well_mask = smoothstep(1.2, -1.2, d_well);
        if well_mask > 0.0 {
            let mut well_col = [0.078, 0.062, 0.110];
            if (GRID_Y0..GRID_Y0 + 5.0 * ROW_H).contains(&y) {
                let row_idx = ((y - GRID_Y0) / ROW_H) as usize;
                if let Some(row) = rows.get(row_idx) {
                    for key in row {
                        if x >= key.x0 - 2.0
                            && x <= key.x1 + 2.0
                            && y >= key.y0 - 2.0
                            && y <= key.y1 + 2.0
                        {
                            if let Some((kcol, ka)) = sample_keycap(x, y, key) {
                                well_col = lerp3(well_col, kcol, ka);
                            }
                            break;
                        }
                    }
                }
            }
            col = lerp3(col, well_col, well_mask);
        }
    }

    let body_mask = smoothstep(1.2, -1.2, d_body);
    let final_rgb = lerp3(ink, col, body_mask);
    [final_rgb[0], final_rgb[1], final_rgb[2], outer_alpha]
}

fn sample_keycap(x: f32, y: f32, key: &KeyDef) -> Option<([f32; 3], f32)> {
    let cx = (key.x0 + key.x1) * 0.5;
    let cy = (key.y0 + key.y1) * 0.5;
    let hx = (key.x1 - key.x0) * 0.5;
    let hy = (key.y1 - key.y0) * 0.5;
    let d_base = sd_rounded_box(x - cx, y - cy, hx, hy, 6.5);
    if d_base > 1.5 {
        return None;
    }
    let alpha = smoothstep(1.1, -1.1, d_base);

    let (skirt, top_hi, top_lo, rim_hi, text_col) = match key.role {
        KeyRole::MoveAccent => (
            [0.540, 0.145, 0.345], // rich Vice magenta skirt
            [0.975, 0.455, 0.690], // vibrant Vice pink top highlight
            [0.855, 0.285, 0.555], // deeper pink lower face
            [1.000, 0.725, 0.855], // bright specular top catch-light
            [1.000, 1.000, 1.000], // crisp white letter
        ),
        KeyRole::MenuAccent => (
            [0.480, 0.140, 0.320],
            [0.940, 0.415, 0.650],
            [0.805, 0.260, 0.520],
            [1.000, 0.695, 0.835],
            [1.000, 1.000, 1.000],
        ),
        KeyRole::NativePc => (
            [0.095, 0.185, 0.255], // cool teal-obsidian skirt
            [0.195, 0.345, 0.445], // Vice-cyan tinted cap for native PC shortcuts
            [0.125, 0.230, 0.315],
            [0.440, 0.915, 0.990], // bright Vice-cyan top catch-light
            [0.960, 0.995, 1.000],
        ),
        KeyRole::BoundAction => (
            [0.185, 0.145, 0.265], // luminous slate-lavender skirt
            [0.365, 0.310, 0.475], // brighter violet-charcoal cap so bound keys pop
            [0.245, 0.205, 0.340],
            [0.880, 0.640, 0.820], // soft pink-pearl top catch-light
            [1.000, 1.000, 1.000],
        ),
        KeyRole::Space => (
            [0.135, 0.108, 0.200],
            [0.295, 0.252, 0.395],
            [0.195, 0.165, 0.275],
            [0.720, 0.560, 0.780],
            [0.975, 0.968, 0.995],
        ),
        KeyRole::Unbound => (
            [0.095, 0.080, 0.135],
            [0.205, 0.178, 0.272],
            [0.140, 0.118, 0.190],
            [0.335, 0.295, 0.425],
            [0.835, 0.820, 0.885],
        ),
        KeyRole::Modifier => (
            [0.082, 0.068, 0.120],
            [0.180, 0.155, 0.245],
            [0.122, 0.102, 0.172],
            [0.305, 0.268, 0.390],
            [0.780, 0.760, 0.840],
        ),
    };

    // Sculpted raised top face (shifted up 2.0 px to show the bottom keycap skirt).
    let top_cx = cx;
    let top_cy = cy - 2.0;
    let top_hx = (hx - 3.2).max(2.0);
    let top_hy = (hy - 4.4).max(2.0);
    let d_top = sd_rounded_box(x - top_cx, y - top_cy, top_hx, top_hy, 4.8);
    let top_mask = smoothstep(1.2, -1.2, d_top);

    let tv = ((y - (top_cy - top_hy)) / (2.0 * top_hy)).clamp(0.0, 1.0);
    let mut face = lerp3(top_hi, top_lo, tv);
    let top_rim = smoothstep(3.0, 0.0, (y - (top_cy - top_hy + 1.5)).abs())
        * (1.0 - smoothstep(0.0, 2.0, d_top));
    face = lerp3(face, rim_hi, top_rim * 0.50);

    // Subtle Vice-pink / Vice-cyan bottom micro-bar on bound action & native PC keys.
    if matches!(key.role, KeyRole::BoundAction | KeyRole::NativePc) {
        let bar_hx = (top_hx * 0.42).clamp(4.0, 14.0);
        let d_pip = sd_rounded_box(x - top_cx, y - (top_cy + top_hy - 3.2), bar_hx, 1.6, 1.4);
        if d_pip < 1.2 {
            let pip_col = if matches!(key.role, KeyRole::NativePc) {
                [0.300, 0.880, 0.965]
            } else {
                [0.960, 0.445, 0.680]
            };
            face = lerp3(face, pip_col, smoothstep(1.0, -0.9, d_pip) * 0.92);
        }
    } else if matches!(key.role, KeyRole::Space) && key.bound_space {
        let d_accent = sd_rounded_box(x - top_cx, y - (top_cy + 8.5), 44.0, 2.1, 1.9);
        if d_accent < 1.5 {
            face = lerp3(
                face,
                [0.955, 0.440, 0.675],
                smoothstep(1.1, -1.1, d_accent) * 0.88,
            );
        }
    }

    // Crisp vector SDF legend centered on top face (auto-fitted within cap width).
    if top_mask > 0.01 && !key.label.is_empty() {
        let is_single = key.label.len() == 1;
        let base_h: f32 = if is_single {
            18.5
        } else if matches!(key.role, KeyRole::Space) {
            13.2
        } else {
            11.4
        };
        let n = key.label.len() as f32;
        let width_per_h = n * 0.62 + (n - 1.0).max(0.0) * 0.24;
        let max_w = (top_hx * 2.0 - 7.5).max(8.0);
        let glyph_h = base_h.min(max_w / width_per_h);
        let stroke = if is_single {
            if matches!(key.role, KeyRole::MoveAccent | KeyRole::BoundAction | KeyRole::NativePc) {
                2.20
            } else {
                1.80
            }
        } else {
            1.42 * (glyph_h / base_h).max(0.75)
        };
        let ly = if matches!(key.role, KeyRole::Space) {
            top_cy - 3.0
        } else if matches!(key.role, KeyRole::BoundAction | KeyRole::NativePc) {
            top_cy - 1.2
        } else {
            top_cy + 0.5
        };
        let d_txt = sd_label(x, y, top_cx, ly, key.label, glyph_h, stroke);
        if d_txt < 1.5 {
            let tm = smoothstep(1.05, -0.85, d_txt);
            face = lerp3(face, text_col, tm);
        }
    }

    let col = lerp3(skirt, face, top_mask);
    Some((col, alpha))
}

/// Evaluates the ergonomic pearl-white + Vice-lavender PC gaming mouse with
/// live-highlighted LMB/RMB click zones, ridged Vice-pink-rimmed scroll wheel,
/// and dual left-flank thumb buttons (M5/M4).
fn sample_mouse(x: f32, y: f32, bindings: &DiagramBindings) -> [f32; 4] {
    let d_body = sd_mouse_body(x, y);
    let m5_cy = MOUSE_Y0 + 158.0;
    let m4_cy = MOUSE_Y0 + 218.0;
    let d_m5 = sd_rounded_box(x - 778.0, y - m5_cy, 12.0, 25.0, 7.0);
    let d_m4 = sd_rounded_box(x - 780.0, y - m4_cy, 12.0, 25.0, 7.0);
    let d_union = d_body.min(d_m5).min(d_m4);

    const OUTLINE_W: f32 = 7.5;
    if d_union > OUTLINE_W + 2.5 {
        return [0.0, 0.0, 0.0, 0.0];
    }

    let outer_alpha = smoothstep(OUTLINE_W + 1.4, OUTLINE_W - 1.4, d_union);
    if outer_alpha <= 0.0 {
        return [0.0, 0.0, 0.0, 0.0];
    }

    let ink = [0.055, 0.040, 0.082];
    if d_union > 1.5 {
        return [ink[0], ink[1], ink[2], outer_alpha];
    }

    // Side thumb buttons (M5 forward / M4 back) protruding from left flank.
    let d_thumbs = d_m5.min(d_m4);
    if d_body > 0.0 && d_thumbs <= 1.5 {
        let thumb_mask = smoothstep(1.2, -1.2, d_thumbs);
        let active = (d_m5 <= d_m4 && bindings.m5_bound) || (d_m4 < d_m5 && bindings.m4_bound);
        let mut shade = lerp3(
            [0.32, 0.27, 0.41],
            [0.13, 0.10, 0.19],
            ((x - 766.0) / 22.0).clamp(0.0, 1.0),
        );
        let edge_hi = smoothstep(3.2, 0.0, (x - 769.5).abs());
        if active {
            shade = lerp3(shade, [0.960, 0.440, 0.675], edge_hi * 0.78);
        } else {
            shade = add_clamped3(shade, [edge_hi * 0.14, edge_hi * 0.13, edge_hi * 0.15]);
        }
        let final_rgb = lerp3(ink, shade, thumb_mask);
        return [final_rgb[0], final_rgb[1], final_rgb[2], outer_alpha];
    }

    // Main mouse shell: pearl-white to pale Vice-lavender dome with glossy specular sheen.
    let v = ((y - MOUSE_Y0) / (MOUSE_Y1 - MOUSE_Y0)).clamp(0.0, 1.0);
    let nx = ((x - MOUSE_CX) / 108.0).clamp(-1.0, 1.0);
    let dome = (1.0 - nx * nx * 0.68).max(0.0).sqrt();
    let mut col = lerp3(
        [0.845, 0.790, 0.928],
        [0.996, 0.992, 1.000],
        dome * 0.82 + (1.0 - v) * 0.18,
    );

    let spec_d = ((nx * 0.75 + (v - 0.42) * 0.85) + 0.18).abs();
    let spec = smoothstep(0.24, 0.02, spec_d) * dome * 0.085;
    col = add_clamped3(col, [spec, spec * 0.98, spec]);

    let rim_tint = smoothstep(-22.0, -2.0, d_body) * (0.30 + 0.40 * v);
    col = lerp3(col, [0.790, 0.690, 0.915], rim_tint * 0.58);

    // Curved split-button seam separating LMB/RMB from palm arch.
    let seam_y = MOUSE_Y0 + 172.0 + 16.0 * (nx * nx);
    if y < seam_y {
        let side_bound = if x < MOUSE_CX {
            bindings.lmb_bound
        } else {
            bindings.rmb_bound
        };
        if side_bound {
            let button_zone = smoothstep(seam_y + 2.0, seam_y - 10.0, y);
            let blush = (1.0 - (y - MOUSE_Y0) / (seam_y - MOUSE_Y0)).clamp(0.0, 1.0);
            let tint = lerp3([0.992, 0.955, 0.982], [0.975, 0.815, 0.898], blush * 0.58);
            col = lerp3(col, tint, button_zone * 0.70);
        }
    }

    let d_hseam = (y - seam_y).abs();
    if d_hseam < 3.6 {
        let m = smoothstep(2.8, 0.8, d_hseam);
        col = lerp3(col, [0.135, 0.108, 0.185], m * 0.92);
    }
    if y < seam_y + 2.0 {
        let d_vseam = (x - MOUSE_CX).abs();
        if d_vseam < 3.8 {
            let m = smoothstep(2.8, 0.8, d_vseam);
            col = lerp3(col, [0.135, 0.108, 0.185], m * 0.94);
        }
    }

    // LMB / RMB clean dark-charcoal legends on the trigger paddles.
    let lbl_y = MOUSE_Y0 + 122.0;
    if (y - lbl_y).abs() < 46.0 {
        let d_lmb = sd_label(x, y, MOUSE_CX - 54.0, lbl_y, "LMB", 14.5, 1.85);
        let d_rmb = sd_label(x, y, MOUSE_CX + 54.0, lbl_y, "RMB", 14.5, 1.85);
        let d_lbl = d_lmb.min(d_rmb);
        if d_lbl < 1.5 {
            col = lerp3(col, [0.180, 0.140, 0.245], smoothstep(1.0, -0.8, d_lbl) * 0.88);
        }
    }

    // Scroll wheel recessed dark well + glowing Vice-pink accent rim + ridged 3D wheel.
    let wheel_cy = MOUSE_Y0 + 88.0;
    let d_well = sd_rounded_box(x - MOUSE_CX, y - wheel_cy, 21.0, 48.0, 18.0);
    if d_well < 4.5 {
        let glow_strength = if bindings.mmb_bound { 0.82 } else { 0.45 };
        let glow = smoothstep(4.2, 0.0, (d_well - 1.0).abs());
        col = lerp3(col, [0.955, 0.435, 0.670], glow * glow_strength);
        let well_m = smoothstep(1.2, -1.2, d_well);
        if well_m > 0.0 {
            let mut wcol = [0.082, 0.065, 0.118];
            let d_wheel = sd_rounded_box(x - MOUSE_CX, y - wheel_cy, 14.5, 40.0, 12.5);
            if d_wheel < 1.5 {
                let wm = smoothstep(1.1, -1.1, d_wheel);
                let wy = ((y - (wheel_cy - 40.0)) / 80.0).clamp(0.0, 1.0);
                let wx = ((x - MOUSE_CX) / 14.5).clamp(-1.0, 1.0);
                let cyl = (1.0 - (wy * 2.0 - 1.0).powi(2) * 0.72).max(0.0).sqrt();
                let side_cyl = (1.0 - wx * wx * 0.35).max(0.0).sqrt();
                let ridge = (((y - (wheel_cy - 40.0)) * 0.82).sin() * 0.5 + 0.5).powf(2.0);
                let base = lerp3([0.14, 0.11, 0.20], [0.36, 0.31, 0.44], cyl * side_cyl);
                let mut wheel_rgb = lerp3(base, [0.68, 0.62, 0.78], ridge * cyl * 0.48);
                let flank = smoothstep(0.62, 0.88, wx.abs());
                wheel_rgb = lerp3(wheel_rgb, [0.970, 0.445, 0.685], flank * 0.85);
                wcol = lerp3(wcol, wheel_rgb, wm);
            }
            col = lerp3(col, wcol, well_m);
        }
    }

    // Small sculpted DPI pill button below scroll wheel.
    let d_dpi = sd_rounded_box(x - MOUSE_CX, y - (MOUSE_Y0 + 151.0), 6.8, 10.0, 5.5);
    if d_dpi < 1.5 {
        let dm = smoothstep(1.1, -1.1, d_dpi);
        col = lerp3(col, [0.165, 0.135, 0.225], dm);
    }

    // Subtle sleek Vice-pink ergonomic chevron accent on lower palm dome.
    let p_y = MOUSE_Y1 - 74.0;
    let d_chev = sd_segment(x, y, MOUSE_CX - 22.0, p_y - 6.0, MOUSE_CX, p_y + 7.0)
        .min(sd_segment(x, y, MOUSE_CX, p_y + 7.0, MOUSE_CX + 22.0, p_y - 6.0))
        - 2.6;
    if d_chev < 1.5 {
        let cm = smoothstep(1.2, -1.2, d_chev);
        col = lerp3(col, [0.945, 0.440, 0.670], cm * 0.78);
    }

    if d_thumbs < 1.5 && d_body > -5.5 {
        let seam = smoothstep(-5.5, -0.5, d_body) * smoothstep(1.5, -1.0, d_thumbs);
        col = lerp3(col, ink, seam * 0.75);
    }

    let body_mask = smoothstep(1.2, -1.2, d_body);
    let final_rgb = lerp3(ink, col, body_mask);
    [final_rgb[0], final_rgb[1], final_rgb[2], outer_alpha]
}

/// Smooth ergonomic PC gaming mouse SDF: rounded front nose, wide LMB/RMB
/// shoulders, subtle thumb-grip waist curve, and fuller palm dome.
fn sd_mouse_body(x: f32, y: f32) -> f32 {
    let cy = (MOUSE_Y0 + MOUSE_Y1) * 0.5;
    let hy = (MOUSE_Y1 - MOUSE_Y0) * 0.5;
    let dy = y - cy;
    let t = ((y - MOUSE_Y0) / (MOUSE_Y1 - MOUSE_Y0)).clamp(0.0, 1.0);
    let waist = -8.0 * (-((t - 0.46) / 0.20).powi(2)).exp();
    let palm = 7.5 * (-((t - 0.72) / 0.24).powi(2)).exp();
    let hw = 101.0 + waist + palm;
    let r = if dy < 0.0 { 66.0 } else { 86.0 };
    sd_rounded_box(x - MOUSE_CX, dy, hw, hy, r)
}

#[inline]
fn sd_rounded_box(px: f32, py: f32, bx: f32, by: f32, r: f32) -> f32 {
    let qx = px.abs() - (bx - r);
    let qy = py.abs() - (by - r);
    hypot2(qx.max(0.0), qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

#[inline]
fn sd_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let pax = px - ax;
    let pay = py - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let denom = bax * bax + bay * bay;
    let h = if denom > 1e-6 {
        ((pax * bax + pay * bay) / denom).clamp(0.0, 1.0)
    } else {
        0.0
    };
    hypot2(pax - bax * h, pay - bay * h)
}

#[inline]
fn hypot2(x: f32, y: f32) -> f32 {
    (x * x + y * y).sqrt()
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let s = 1.0 - t;
    [a[0] * s + b[0] * t, a[1] * s + b[1] * t, a[2] * s + b[2] * t]
}

#[inline]
fn add_clamped3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        (a[0] + b[0]).min(1.0),
        (a[1] + b[1]).min(1.0),
        (a[2] + b[2]).min(1.0),
    ]
}

/// Evaluates signed distance to a centered uppercase string drawn with a crisp
/// built-in geometric vector stroke font.
fn sd_label(x: f32, y: f32, cx: f32, cy: f32, text: &str, h: f32, stroke: f32) -> f32 {
    let n = text.len();
    if n == 0 {
        return 1e9;
    }
    let char_w = h * 0.62;
    let gap = h * 0.24;
    let total_w = n as f32 * char_w + (n.saturating_sub(1)) as f32 * gap;
    let start_x = cx - total_w * 0.5;
    let start_y = cy - h * 0.5;

    let pad = stroke + 2.0;
    if x < start_x - pad || x > start_x + total_w + pad || y < start_y - pad || y > start_y + h + pad {
        return 1e9;
    }

    let mut min_d = 1e9f32;
    for (i, ch) in text.bytes().enumerate() {
        let gx0 = start_x + i as f32 * (char_w + gap);
        if x < gx0 - pad || x > gx0 + char_w + pad {
            continue;
        }
        let segs = glyph_segments(ch);
        for &[ax, ay, bx, by] in segs {
            let d = sd_segment(
                x,
                y,
                gx0 + ax * char_w,
                start_y + ay * h,
                gx0 + bx * char_w,
                start_y + by * h,
            );
            if d < min_d {
                min_d = d;
            }
        }
    }
    min_d - stroke
}

/// Normalized `[0, 1] x [0, 1]` line segments for clean geometric keycap legends.
fn glyph_segments(ch: u8) -> &'static [[f32; 4]] {
    match ch {
        b'A' => &[
            [0.05, 1.0, 0.5, 0.0],
            [0.5, 0.0, 0.95, 1.0],
            [0.22, 0.66, 0.78, 0.66],
        ],
        b'B' => &[
            [0.12, 0.0, 0.12, 1.0],
            [0.12, 0.0, 0.72, 0.0],
            [0.72, 0.0, 0.88, 0.18],
            [0.88, 0.18, 0.88, 0.34],
            [0.88, 0.34, 0.70, 0.48],
            [0.12, 0.48, 0.74, 0.48],
            [0.74, 0.48, 0.92, 0.64],
            [0.92, 0.64, 0.92, 0.84],
            [0.92, 0.84, 0.74, 1.0],
            [0.74, 1.0, 0.12, 1.0],
        ],
        b'C' => &[
            [0.90, 0.18, 0.68, 0.0],
            [0.68, 0.0, 0.30, 0.0],
            [0.30, 0.0, 0.10, 0.22],
            [0.10, 0.22, 0.10, 0.78],
            [0.10, 0.78, 0.30, 1.0],
            [0.30, 1.0, 0.68, 1.0],
            [0.68, 1.0, 0.90, 0.82],
        ],
        b'D' => &[
            [0.12, 0.0, 0.12, 1.0],
            [0.12, 0.0, 0.62, 0.0],
            [0.62, 0.0, 0.90, 0.25],
            [0.90, 0.25, 0.90, 0.75],
            [0.90, 0.75, 0.62, 1.0],
            [0.62, 1.0, 0.12, 1.0],
        ],
        b'E' => &[
            [0.88, 0.0, 0.14, 0.0],
            [0.14, 0.0, 0.14, 1.0],
            [0.14, 0.50, 0.76, 0.50],
            [0.14, 1.0, 0.88, 1.0],
        ],
        b'F' => &[
            [0.88, 0.0, 0.14, 0.0],
            [0.14, 0.0, 0.14, 1.0],
            [0.14, 0.50, 0.74, 0.50],
        ],
        b'G' => &[
            [0.88, 0.18, 0.66, 0.0],
            [0.66, 0.0, 0.30, 0.0],
            [0.30, 0.0, 0.10, 0.22],
            [0.10, 0.22, 0.10, 0.78],
            [0.10, 0.78, 0.30, 1.0],
            [0.30, 1.0, 0.74, 1.0],
            [0.74, 1.0, 0.90, 0.82],
            [0.90, 0.82, 0.90, 0.54],
            [0.90, 0.54, 0.52, 0.54],
        ],
        b'H' => &[
            [0.12, 0.0, 0.12, 1.0],
            [0.88, 0.0, 0.88, 1.0],
            [0.12, 0.50, 0.88, 0.50],
        ],
        b'I' => &[
            [0.24, 0.0, 0.76, 0.0],
            [0.50, 0.0, 0.50, 1.0],
            [0.24, 1.0, 0.76, 1.0],
        ],
        b'J' => &[
            [0.26, 0.0, 0.84, 0.0],
            [0.72, 0.0, 0.72, 0.78],
            [0.72, 0.78, 0.52, 1.0],
            [0.52, 1.0, 0.24, 1.0],
            [0.24, 1.0, 0.10, 0.82],
        ],
        b'K' => &[
            [0.14, 0.0, 0.14, 1.0],
            [0.88, 0.0, 0.14, 0.54],
            [0.38, 0.38, 0.90, 1.0],
        ],
        b'L' => &[[0.16, 0.0, 0.16, 1.0], [0.16, 1.0, 0.88, 1.0]],
        b'M' => &[
            [0.06, 1.0, 0.06, 0.0],
            [0.06, 0.0, 0.50, 0.58],
            [0.50, 0.58, 0.94, 0.0],
            [0.94, 0.0, 0.94, 1.0],
        ],
        b'N' => &[
            [0.12, 1.0, 0.12, 0.0],
            [0.12, 0.0, 0.88, 1.0],
            [0.88, 1.0, 0.88, 0.0],
        ],
        b'O' | b'0' => &[
            [0.30, 0.0, 0.70, 0.0],
            [0.70, 0.0, 0.90, 0.22],
            [0.90, 0.22, 0.90, 0.78],
            [0.90, 0.78, 0.70, 1.0],
            [0.70, 1.0, 0.30, 1.0],
            [0.30, 1.0, 0.10, 0.78],
            [0.10, 0.78, 0.10, 0.22],
            [0.10, 0.22, 0.30, 0.0],
        ],
        b'P' => &[
            [0.14, 1.0, 0.14, 0.0],
            [0.14, 0.0, 0.72, 0.0],
            [0.72, 0.0, 0.90, 0.18],
            [0.90, 0.18, 0.90, 0.38],
            [0.90, 0.38, 0.72, 0.54],
            [0.72, 0.54, 0.14, 0.54],
        ],
        b'Q' => &[
            [0.30, 0.0, 0.70, 0.0],
            [0.70, 0.0, 0.90, 0.22],
            [0.90, 0.22, 0.90, 0.74],
            [0.90, 0.74, 0.68, 0.96],
            [0.68, 0.96, 0.30, 0.96],
            [0.30, 0.96, 0.10, 0.74],
            [0.10, 0.74, 0.10, 0.22],
            [0.10, 0.22, 0.30, 0.0],
            [0.58, 0.72, 0.94, 1.04],
        ],
        b'R' => &[
            [0.14, 1.0, 0.14, 0.0],
            [0.14, 0.0, 0.72, 0.0],
            [0.72, 0.0, 0.90, 0.18],
            [0.90, 0.18, 0.90, 0.36],
            [0.90, 0.36, 0.72, 0.52],
            [0.72, 0.52, 0.14, 0.52],
            [0.54, 0.52, 0.92, 1.0],
        ],
        b'S' => &[
            [0.88, 0.16, 0.68, 0.0],
            [0.68, 0.0, 0.28, 0.0],
            [0.28, 0.0, 0.10, 0.18],
            [0.10, 0.18, 0.10, 0.34],
            [0.10, 0.34, 0.28, 0.48],
            [0.28, 0.48, 0.72, 0.52],
            [0.72, 0.52, 0.90, 0.68],
            [0.90, 0.68, 0.90, 0.84],
            [0.90, 0.84, 0.70, 1.0],
            [0.70, 1.0, 0.28, 1.0],
            [0.28, 1.0, 0.08, 0.84],
        ],
        b'T' => &[[0.06, 0.0, 0.94, 0.0], [0.50, 0.0, 0.50, 1.0]],
        b'U' => &[
            [0.12, 0.0, 0.12, 0.78],
            [0.12, 0.78, 0.32, 1.0],
            [0.32, 1.0, 0.68, 1.0],
            [0.68, 1.0, 0.88, 0.78],
            [0.88, 0.78, 0.88, 0.0],
        ],
        b'V' => &[[0.08, 0.0, 0.50, 1.0], [0.50, 1.0, 0.92, 0.0]],
        b'W' => &[
            [0.04, 0.0, 0.26, 1.0],
            [0.26, 1.0, 0.50, 0.38],
            [0.50, 0.38, 0.74, 1.0],
            [0.74, 1.0, 0.96, 0.0],
        ],
        b'X' => &[[0.10, 0.0, 0.90, 1.0], [0.90, 0.0, 0.10, 1.0]],
        b'Y' => &[
            [0.08, 0.0, 0.50, 0.52],
            [0.92, 0.0, 0.50, 0.52],
            [0.50, 0.52, 0.50, 1.0],
        ],
        b'Z' => &[
            [0.10, 0.0, 0.90, 0.0],
            [0.90, 0.0, 0.10, 1.0],
            [0.10, 1.0, 0.90, 1.0],
        ],
        b'1' => &[
            [0.26, 0.20, 0.54, 0.0],
            [0.54, 0.0, 0.54, 1.0],
            [0.24, 1.0, 0.82, 1.0],
        ],
        b'2' => &[
            [0.12, 0.22, 0.32, 0.0],
            [0.32, 0.0, 0.70, 0.0],
            [0.70, 0.0, 0.88, 0.20],
            [0.88, 0.20, 0.88, 0.38],
            [0.88, 0.38, 0.12, 1.0],
            [0.12, 1.0, 0.90, 1.0],
        ],
        b'3' => &[
            [0.14, 0.14, 0.32, 0.0],
            [0.32, 0.0, 0.72, 0.0],
            [0.72, 0.0, 0.88, 0.18],
            [0.88, 0.18, 0.88, 0.34],
            [0.88, 0.34, 0.68, 0.48],
            [0.42, 0.48, 0.68, 0.48],
            [0.68, 0.48, 0.90, 0.64],
            [0.90, 0.64, 0.90, 0.82],
            [0.90, 0.82, 0.70, 1.0],
            [0.70, 1.0, 0.30, 1.0],
            [0.30, 1.0, 0.12, 0.84],
        ],
        b'4' => &[
            [0.72, 1.0, 0.72, 0.0],
            [0.72, 0.0, 0.10, 0.66],
            [0.10, 0.66, 0.92, 0.66],
        ],
        b'5' => &[
            [0.86, 0.0, 0.16, 0.0],
            [0.16, 0.0, 0.14, 0.46],
            [0.14, 0.46, 0.70, 0.46],
            [0.70, 0.46, 0.88, 0.62],
            [0.88, 0.62, 0.88, 0.82],
            [0.88, 0.82, 0.68, 1.0],
            [0.68, 1.0, 0.28, 1.0],
            [0.28, 1.0, 0.10, 0.84],
        ],
        b'6' => &[
            [0.82, 0.14, 0.62, 0.0],
            [0.62, 0.0, 0.32, 0.0],
            [0.32, 0.0, 0.12, 0.24],
            [0.12, 0.24, 0.12, 0.78],
            [0.12, 0.78, 0.32, 1.0],
            [0.32, 1.0, 0.70, 1.0],
            [0.70, 1.0, 0.88, 0.80],
            [0.88, 0.80, 0.88, 0.62],
            [0.88, 0.62, 0.68, 0.46],
            [0.68, 0.46, 0.14, 0.46],
        ],
        b'7' => &[[0.10, 0.0, 0.90, 0.0], [0.90, 0.0, 0.36, 1.0]],
        b'8' => &[
            [0.30, 0.0, 0.70, 0.0],
            [0.70, 0.0, 0.86, 0.18],
            [0.86, 0.18, 0.86, 0.34],
            [0.86, 0.34, 0.68, 0.48],
            [0.68, 0.48, 0.32, 0.48],
            [0.32, 0.48, 0.14, 0.34],
            [0.14, 0.34, 0.14, 0.18],
            [0.14, 0.18, 0.30, 0.0],
            [0.32, 0.48, 0.12, 0.64],
            [0.12, 0.64, 0.12, 0.82],
            [0.12, 0.82, 0.30, 1.0],
            [0.30, 1.0, 0.70, 1.0],
            [0.70, 1.0, 0.88, 0.82],
            [0.88, 0.82, 0.88, 0.64],
            [0.88, 0.64, 0.68, 0.48],
        ],
        b'9' => &[
            [0.86, 0.52, 0.30, 0.52],
            [0.30, 0.52, 0.12, 0.36],
            [0.12, 0.36, 0.12, 0.18],
            [0.12, 0.18, 0.32, 0.0],
            [0.32, 0.0, 0.68, 0.0],
            [0.68, 0.0, 0.88, 0.22],
            [0.88, 0.22, 0.88, 0.76],
            [0.88, 0.76, 0.66, 1.0],
            [0.66, 1.0, 0.26, 1.0],
        ],
        b'-' => &[[0.16, 0.50, 0.84, 0.50]],
        b'+' => &[[0.16, 0.50, 0.84, 0.50], [0.50, 0.18, 0.50, 0.82]],
        b'*' => &[
            [0.50, 0.16, 0.50, 0.84],
            [0.20, 0.32, 0.80, 0.68],
            [0.80, 0.32, 0.20, 0.68],
        ],
        b'=' => &[[0.14, 0.36, 0.86, 0.36], [0.14, 0.66, 0.86, 0.66]],
        b'~' => &[
            [0.08, 0.58, 0.34, 0.36],
            [0.34, 0.36, 0.66, 0.64],
            [0.66, 0.64, 0.92, 0.42],
        ],
        b'[' => &[
            [0.72, 0.0, 0.30, 0.0],
            [0.30, 0.0, 0.30, 1.0],
            [0.30, 1.0, 0.72, 1.0],
        ],
        b']' => &[
            [0.28, 0.0, 0.70, 0.0],
            [0.70, 0.0, 0.70, 1.0],
            [0.70, 1.0, 0.28, 1.0],
        ],
        b'\\' => &[[0.18, 0.0, 0.82, 1.0]],
        b'/' => &[[0.82, 0.0, 0.18, 1.0]],
        b';' => &[[0.50, 0.24, 0.50, 0.34], [0.54, 0.66, 0.36, 0.94]],
        b'\'' => &[[0.50, 0.06, 0.44, 0.34]],
        b',' => &[[0.54, 0.74, 0.36, 0.98]],
        b'.' => &[[0.46, 0.84, 0.54, 0.92]],
        b'^' => &[
            [0.50, 0.12, 0.50, 0.92],
            [0.14, 0.48, 0.50, 0.12],
            [0.86, 0.48, 0.50, 0.12],
        ],
        b'v' => &[
            [0.50, 0.08, 0.50, 0.88],
            [0.14, 0.52, 0.50, 0.88],
            [0.86, 0.52, 0.50, 0.88],
        ],
        b'<' => &[
            [0.10, 0.50, 0.92, 0.50],
            [0.46, 0.16, 0.10, 0.50],
            [0.46, 0.84, 0.10, 0.50],
        ],
        b'>' => &[
            [0.08, 0.50, 0.90, 0.50],
            [0.54, 0.16, 0.90, 0.50],
            [0.54, 0.84, 0.90, 0.50],
        ],
        _ => &[],
    }
}

// ---------------------------------------------------------------------------
// Clean-Room BC7 Mode 6 Encoder (Full RGBA8, 4-bit Interpolation Indices)
// ---------------------------------------------------------------------------

const BC7_WEIGHTS4: [u32; 16] = [0, 4, 9, 13, 17, 21, 26, 30, 34, 38, 43, 47, 51, 55, 60, 64];

fn encode_bc7_rgba(rgba: &[u8], width: usize, height: usize) -> Vec<u8> {
    let bx_count = width / 4;
    let by_count = height / 4;
    let mut out = vec![0u8; bx_count * by_count * 16];
    let mut pixels = [[0u8; 4]; 16];

    for by in 0..by_count {
        for bx in 0..bx_count {
            for py in 0..4 {
                let row = ((by * 4 + py) * width + bx * 4) * 4;
                for px in 0..4 {
                    let i = py * 4 + px;
                    pixels[i] = [
                        rgba[row + px * 4],
                        rgba[row + px * 4 + 1],
                        rgba[row + px * 4 + 2],
                        rgba[row + px * 4 + 3],
                    ];
                }
            }
            let block = encode_bc7_mode6_block(&pixels);
            let dst = (by * bx_count + bx) * 16;
            out[dst..dst + 16].copy_from_slice(&block);
        }
    }
    out
}

fn encode_bc7_mode6_block(pixels: &[[u8; 4]; 16]) -> [u8; 16] {
    let first = pixels[0];
    if pixels.iter().all(|&p| p == first) {
        let pbit = u8::from(first.iter().filter(|&&c| c & 1 == 1).count() >= 2);
        let q = [
            quant7(first[0] as f32, pbit),
            quant7(first[1] as f32, pbit),
            quant7(first[2] as f32, pbit),
            quant7(first[3] as f32, pbit),
        ];
        return pack_mode6(q, q, pbit, pbit, &[0u8; 16]);
    }

    let mut mean = [0.0f32; 4];
    for p in pixels {
        for c in 0..4 {
            mean[c] += p[c] as f32;
        }
    }
    for m in &mut mean {
        *m /= 16.0;
    }

    const CH_W: [f32; 4] = [1.0, 1.0, 1.0, 1.5];
    let mut cov = [[0.0f32; 4]; 4];
    for p in pixels {
        let d = [
            (p[0] as f32 - mean[0]) * CH_W[0],
            (p[1] as f32 - mean[1]) * CH_W[1],
            (p[2] as f32 - mean[2]) * CH_W[2],
            (p[3] as f32 - mean[3]) * CH_W[3],
        ];
        for i in 0..4 {
            for j in 0..4 {
                cov[i][j] += d[i] * d[j];
            }
        }
    }

    let mut axis = [1.0f32, 1.0, 1.0, 1.0];
    let mut best_d2 = -1.0f32;
    for p in pixels {
        let d = [
            (p[0] as f32 - mean[0]) * CH_W[0],
            (p[1] as f32 - mean[1]) * CH_W[1],
            (p[2] as f32 - mean[2]) * CH_W[2],
            (p[3] as f32 - mean[3]) * CH_W[3],
        ];
        let d2 = d[0] * d[0] + d[1] * d[1] + d[2] * d[2] + d[3] * d[3];
        if d2 > best_d2 {
            best_d2 = d2;
            axis = d;
        }
    }
    for _ in 0..4 {
        let mut next = [0.0f32; 4];
        for i in 0..4 {
            next[i] = cov[i][0] * axis[0]
                + cov[i][1] * axis[1]
                + cov[i][2] * axis[2]
                + cov[i][3] * axis[3];
        }
        let norm =
            (next[0] * next[0] + next[1] * next[1] + next[2] * next[2] + next[3] * next[3]).sqrt();
        if norm > 1e-6 {
            for i in 0..4 {
                axis[i] = next[i] / norm;
            }
        }
    }

    let mut min_t = f32::INFINITY;
    let mut max_t = f32::NEG_INFINITY;
    let mut min_i = 0usize;
    let mut max_i = 0usize;
    for (idx, p) in pixels.iter().enumerate() {
        let t = (p[0] as f32 - mean[0]) * CH_W[0] * axis[0]
            + (p[1] as f32 - mean[1]) * CH_W[1] * axis[1]
            + (p[2] as f32 - mean[2]) * CH_W[2] * axis[2]
            + (p[3] as f32 - mean[3]) * CH_W[3] * axis[3];
        if t < min_t {
            min_t = t;
            min_i = idx;
        }
        if t > max_t {
            max_t = t;
            max_i = idx;
        }
    }
    let mut e0 = pixels[min_i].map(|v| v as f32);
    let mut e1 = pixels[max_i].map(|v| v as f32);

    let mut indices = [0u8; 16];
    for _ in 0..2 {
        assign_indices(pixels, e0, e1, &mut indices);
        let mut aa = 0.0f32;
        let mut ab = 0.0f32;
        let mut bb = 0.0f32;
        let mut rhs_a = [0.0f32; 4];
        let mut rhs_b = [0.0f32; 4];
        for (i, p) in pixels.iter().enumerate() {
            let b = BC7_WEIGHTS4[indices[i] as usize] as f32 / 64.0;
            let a = 1.0 - b;
            aa += a * a;
            ab += a * b;
            bb += b * b;
            for c in 0..4 {
                let v = p[c] as f32;
                rhs_a[c] += a * v;
                rhs_b[c] += b * v;
            }
        }
        let det = aa * bb - ab * ab;
        if det > 1e-4 {
            let inv = 1.0 / det;
            for c in 0..4 {
                e0[c] = ((bb * rhs_a[c] - ab * rhs_b[c]) * inv).clamp(0.0, 255.0);
                e1[c] = ((aa * rhs_b[c] - ab * rhs_a[c]) * inv).clamp(0.0, 255.0);
            }
        }
    }

    let mut best_err = u64::MAX;
    let mut best_q0 = [0u8; 4];
    let mut best_q1 = [0u8; 4];
    let mut best_p0 = 0u8;
    let mut best_p1 = 0u8;
    let mut best_idx = [0u8; 16];
    let mut trial_idx = [0u8; 16];

    for p0 in 0..=1u8 {
        let q0 = [
            quant7(e0[0], p0),
            quant7(e0[1], p0),
            quant7(e0[2], p0),
            quant7(e0[3], p0),
        ];
        let r0 = q0.map(|v| (v << 1) | p0);
        for p1 in 0..=1u8 {
            let q1 = [
                quant7(e1[0], p1),
                quant7(e1[1], p1),
                quant7(e1[2], p1),
                quant7(e1[3], p1),
            ];
            let r1 = q1.map(|v| (v << 1) | p1);
            let err = quantize_exact_mode6(pixels, r0, r1, &mut trial_idx);
            if err < best_err {
                best_err = err;
                best_q0 = q0;
                best_q1 = q1;
                best_p0 = p0;
                best_p1 = p1;
                best_idx = trial_idx;
            }
        }
    }

    if best_idx[0] >= 8 {
        std::mem::swap(&mut best_q0, &mut best_q1);
        std::mem::swap(&mut best_p0, &mut best_p1);
        for idx in &mut best_idx {
            *idx = 15 - *idx;
        }
    }
    pack_mode6(best_q0, best_q1, best_p0, best_p1, &best_idx)
}

#[inline]
fn quant7(v: f32, pbit: u8) -> u8 {
    (((v - pbit as f32) * 0.5).round().clamp(0.0, 127.0)) as u8
}

fn assign_indices(pixels: &[[u8; 4]; 16], e0: [f32; 4], e1: [f32; 4], out: &mut [u8; 16]) {
    let d = [
        e1[0] - e0[0],
        e1[1] - e0[1],
        e1[2] - e0[2],
        e1[3] - e0[3],
    ];
    let len2 = d[0] * d[0] + d[1] * d[1] + d[2] * d[2] + 2.25 * d[3] * d[3];
    if len2 < 1e-4 {
        out.fill(0);
        return;
    }
    let inv = 15.0 / len2;
    for (i, p) in pixels.iter().enumerate() {
        let dot = (p[0] as f32 - e0[0]) * d[0]
            + (p[1] as f32 - e0[1]) * d[1]
            + (p[2] as f32 - e0[2]) * d[2]
            + 2.25 * (p[3] as f32 - e0[3]) * d[3];
        out[i] = (dot * inv).round().clamp(0.0, 15.0) as u8;
    }
}

fn quantize_exact_mode6(
    pixels: &[[u8; 4]; 16],
    ep0: [u8; 4],
    ep1: [u8; 4],
    out: &mut [u8; 16],
) -> u64 {
    let mut palette = [[0i32; 4]; 16];
    for i in 0..16 {
        let w = BC7_WEIGHTS4[i];
        let inv = 64 - w;
        for c in 0..4 {
            palette[i][c] = ((inv * u32::from(ep0[c]) + w * u32::from(ep1[c]) + 32) >> 6) as i32;
        }
    }
    let mut total = 0u64;
    for (pi, p) in pixels.iter().enumerate() {
        let mut best_i = 0u8;
        let mut best_e = u64::MAX;
        for (i, pal) in palette.iter().enumerate() {
            let dr = i32::from(p[0]) - pal[0];
            let dg = i32::from(p[1]) - pal[1];
            let db = i32::from(p[2]) - pal[2];
            let da = i32::from(p[3]) - pal[3];
            let e = (dr * dr + dg * dg + db * db + 2 * da * da) as u64;
            if e < best_e {
                best_e = e;
                best_i = i as u8;
            }
        }
        out[pi] = best_i;
        total += best_e;
    }
    total
}

fn pack_mode6(q0: [u8; 4], q1: [u8; 4], p0: u8, p1: u8, indices: &[u8; 16]) -> [u8; 16] {
    let mut bits: u128 = 1u128 << 6; // Mode 6
    let mut pos = 7u32;
    let mut push = |val: u8, width: u32| {
        bits |= u128::from(val & ((1u8 << width) - 1)) << pos;
        pos += width;
    };
    push(q0[0], 7);
    push(q1[0], 7);
    push(q0[1], 7);
    push(q1[1], 7);
    push(q0[2], 7);
    push(q1[2], 7);
    push(q0[3], 7);
    push(q1[3], 7);
    push(p0, 1);
    push(p1, 1);
    debug_assert!(indices[0] < 8);
    push(indices[0], 3);
    for &idx in &indices[1..] {
        push(idx, 4);
    }
    debug_assert_eq!(pos, 128);
    bits.to_le_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_mode6_block(block: &[u8; 16]) -> [[u8; 4]; 16] {
        let bits = u128::from_le_bytes(*block);
        assert_eq!(bits & 0x7F, 0x40, "expected BC7 Mode 6");
        let mut pos = 7u32;
        let mut take = |w: u32| -> u8 {
            let v = ((bits >> pos) & ((1u128 << w) - 1)) as u8;
            pos += w;
            v
        };
        let r0 = take(7);
        let r1 = take(7);
        let g0 = take(7);
        let g1 = take(7);
        let b0 = take(7);
        let b1 = take(7);
        let a0 = take(7);
        let a1 = take(7);
        let p0 = take(1);
        let p1 = take(1);
        let ep0 = [(r0 << 1) | p0, (g0 << 1) | p0, (b0 << 1) | p0, (a0 << 1) | p0];
        let ep1 = [(r1 << 1) | p1, (g1 << 1) | p1, (b1 << 1) | p1, (a1 << 1) | p1];
        let mut out = [[0u8; 4]; 16];
        for i in 0..16 {
            let idx = take(if i == 0 { 3 } else { 4 }) as usize;
            let w = BC7_WEIGHTS4[idx];
            let inv = 64 - w;
            for c in 0..4 {
                out[i][c] = ((inv * u32::from(ep0[c]) + w * u32::from(ep1[c]) + 32) >> 6) as u8;
            }
        }
        assert_eq!(pos, 128);
        out
    }

    #[test]
    fn diagram_mode_env_parsing_and_active_gating() {
        assert_eq!(parse_diagram_mode(None), DiagramMode::FollowPrompts);
        assert_eq!(parse_diagram_mode(Some("auto")), DiagramMode::FollowPrompts);
        assert_eq!(parse_diagram_mode(Some("0")), DiagramMode::Disabled);
        assert_eq!(parse_diagram_mode(Some("xbox")), DiagramMode::Disabled);
        assert_eq!(parse_diagram_mode(Some("force")), DiagramMode::Force);
        assert_eq!(parse_diagram_mode(Some("kbm")), DiagramMode::Force);

        assert!(!should_serve_with(DiagramMode::Disabled, true));
        assert!(!should_serve_with(DiagramMode::Disabled, false));
        assert!(should_serve_with(DiagramMode::Force, true));
        assert!(should_serve_with(DiagramMode::Force, false));
        assert!(should_serve_with(DiagramMode::FollowPrompts, true));
        assert!(!should_serve_with(DiagramMode::FollowPrompts, false));
    }

    #[test]
    fn platform_ttpf_path_matching_handles_separators_and_case() {
        assert!(is_platform_ttpf_path(b"G:\\data\\ttdb\\ui\\platform.ttpf"));
        assert!(is_platform_ttpf_path(b"\\\\?\\G:\\data\\ttdb\\ui\\platform.ttpf"));
        assert!(is_platform_ttpf_path(b"xg:/data/ttdb/ui/platform.ttpf"));
        assert!(is_platform_ttpf_path(b"DATA\\TTDB\\UI\\PLATFORM.TTPF"));
        assert!(is_platform_ttpf_path(b"ttdb/ui/platform.ttpf"));
        assert!(!is_platform_ttpf_path(b"G:\\data\\ttdb\\ui\\ttdb_ui.ttpf"));
        assert!(!is_platform_ttpf_path(b"G:\\data\\ttdb\\ui\\my_platform.ttpf"));
        assert!(!is_platform_ttpf_path(b"platform.ttpf"));
        assert!(!is_platform_ttpf_path(b""));
    }

    #[test]
    fn override_wide_for_path_intercepts_platform_ttpf_and_skips_others() {
        assert!(override_wide_for_path(b"g:\\data\\ttdb\\ui\\ttdb_ui.ttpf").is_none());
        let wide = override_wide_for_path(b"g:\\data\\ttdb\\ui\\platform.ttpf")
            .expect("must materialize override for platform.ttpf");
        assert_eq!(wide.last(), Some(&0));
        let path_str = String::from_utf16_lossy(&wide[..wide.len() - 1]);
        assert!(path_str.contains("darner-kbm-platform-g"), "{path_str}");
        let bytes = std::fs::read(&path_str).expect("materialized override exists on disk");
        assert_eq!(&bytes[..4], b"RDS5");
    }

    #[test]
    fn live_rebind_changes_highlighted_keys_and_callout_labels() {
        use PadControl as C;

        let def_native = NativePcKeys::default();
        let stock = DiagramBindings::from_bound_and_native(None, def_native);
        assert_eq!(stock.top_callouts[0].badge, "WASD");
        assert_eq!(stock.top_callouts[1].badge, "SHFT");
        assert_eq!(stock.top_callouts[2].badge, "SPC");
        assert_eq!(stock.bottom_row1[0].badge, "LMB");
        assert_eq!(stock.bottom_row1[1].badge, "RMB");
        assert_eq!(stock.bottom_row2[0].badge, "1-8");
        assert_eq!(stock.bottom_row2[1].badge, "M/B");
        assert_eq!(stock.bottom_row2[2].badge, "H/T");
        assert_eq!(stock.bottom_row2[3].badge, "Z/~");

        let custom = vec![
            (C::LeftStickUp, vec![b'E']),
            (C::LeftStickLeft, vec![b'S']),
            (C::LeftStickDown, vec![b'D']),
            (C::LeftStickRight, vec![b'F']),
            (C::X, vec![b'V']),
            (C::RightTrigger, vec![0x02]),  // RMB shoot
            (C::LeftTrigger, vec![0x01]),   // LMB aim
            (C::RightShoulder, vec![0x06]), // Mouse5 cover
        ];
        let custom_native = NativePcKeys {
            map: b'N',
            camera: b'K',
            holster: b'U',
            weapon_mode: b'I',
            reveal_hud: b'O',
            walk_toggle: 0x14, // Caps
            quick_weapon_slots: false,
            ..def_native
        };
        let rebound = DiagramBindings::from_bound_and_native(Some(&custom), custom_native);
        assert_eq!(rebound.top_callouts[0].badge, "ESDF");
        assert_eq!(rebound.top_callouts[2].badge, "V");
        assert_eq!(rebound.bottom_row1[0].badge, "RMB");
        assert_eq!(rebound.bottom_row1[1].badge, "LMB");
        assert_eq!(rebound.bottom_row2[0].badge, "OFF");
        assert_eq!(rebound.bottom_row2[1].badge, "N/K");
        assert_eq!(rebound.bottom_row2[2].badge, "U/I");
        assert!(rebound.m5_bound);

        let stock_rows = build_keyboard_rows(&stock);
        let rebound_rows = build_keyboard_rows(&rebound);
        let w_key = stock_rows[1].iter().find(|k| k.label == "W").unwrap();
        let e_key = stock_rows[1].iter().find(|k| k.label == "E").unwrap();
        let m_key = stock_rows[3].iter().find(|k| k.label == "M").unwrap();
        let w_stock = sample_keyboard(w_key.x0 + 7.0, w_key.y0 + 7.0, &stock_rows);
        let e_stock = sample_keyboard(e_key.x0 + 7.0, e_key.y0 + 7.0, &stock_rows);
        let m_stock = sample_keyboard(m_key.x0 + 7.0, m_key.y0 + 7.0, &stock_rows);
        let w_rebound = sample_keyboard(w_key.x0 + 7.0, w_key.y0 + 7.0, &rebound_rows);
        let e_rebound = sample_keyboard(e_key.x0 + 7.0, e_key.y0 + 7.0, &rebound_rows);
        let m_rebound = sample_keyboard(m_key.x0 + 7.0, m_key.y0 + 7.0, &rebound_rows);
        assert!(w_stock[0] > 0.75 && e_stock[0] < 0.50, "stock W={w_stock:?} E={e_stock:?}");
        assert!(e_rebound[0] > 0.75 && w_rebound[0] < 0.50, "rebound W={w_rebound:?} E={e_rebound:?}");
        assert!(m_stock[2] > m_rebound[2] + 0.08, "stock cyan M={m_stock:?} vs unbound M={m_rebound:?}");
    }

    #[test]
    fn generation_bump_materializes_distinct_versioned_ttpf_file() {
        let g1 = current_generation();
        let g2 = bump_generation();
        assert!(g2 > g1);

        let def_native = NativePcKeys::default();
        let (_, p_a) = write_ttpf_for_generation(9901, None, def_native).expect("write g9901");
        let (_, p_b) =
            write_ttpf_for_generation(9902, Some(&[(PadControl::X, vec![b'V'])]), def_native)
                .expect("write g9902");
        let s_a = p_a.to_str().unwrap();
        let s_b = p_b.to_str().unwrap();
        assert!(s_a.ends_with("darner-kbm-platform-g9901.ttpf"), "{s_a}");
        assert!(s_b.ends_with("darner-kbm-platform-g9902.ttpf"), "{s_b}");
        assert_ne!(s_a, s_b);
        let bytes_a = std::fs::read(s_a).unwrap();
        let bytes_b = std::fs::read(s_b).unwrap();
        assert_eq!(&bytes_a[..4], b"RDS5");
        assert_eq!(&bytes_b[..4], b"RDS5");
        assert_ne!(bytes_a, bytes_b, "rebound diagram must produce distinct texture bytes");
        let _ = std::fs::remove_file(s_a);
        let _ = std::fs::remove_file(s_b);

        let overlong = PathBuf::from("C:\\".to_owned() + &"a".repeat(240));
        assert!(write_ttpf_into_dir(&overlong, 9903, &bytes_a).is_none());
        let non_ascii = PathBuf::from(r"C:\Users\Jörg\AppData\Local\Temp");
        assert!(write_ttpf_into_dir(&non_ascii, 9904, &bytes_a).is_none());
    }

    #[test]
    fn pair_badge_keeps_both_keys_up_to_five_chars() {
        assert_eq!(format_pair_badge(b'M', 0x09), "M/TAB");
        assert_eq!(format_pair_badge(0x79, b'B'), "F10/B");
        assert_eq!(format_pair_badge(0x05, 0x06), "M4/M5");
        assert_eq!(format_pair_badge(0x08, 0x14), "BKSP");
        assert_eq!(format_pair_badge(0, 0), "-/-");
    }

    #[test]
    fn worst_case_long_and_unbound_bindings_never_clip_and_keep_high_bc7_psnr() {
        use PadControl as C;

        let extreme_bound = vec![
            (C::LeftStickUp, vec![0x21]),    // PageUp -> "PGUP"
            (C::LeftStickLeft, vec![0x14]),  // CapsLock -> "CAPS"
            (C::LeftStickDown, vec![0x22]),  // PageDown -> "PGDN"
            (C::LeftStickRight, vec![0x08]), // Backspace -> "BKSP"
            (C::A, vec![0xA1]),              // RShift -> "SHFT"
            (C::X, vec![]),                  // Explicitly unbound -> "---"
            (C::LeftStick, vec![0x08]),      // Backspace -> "BKSP"
            (C::Y, vec![0x14]),              // CapsLock -> "CAPS"
            (C::B, vec![0x06]),              // Mouse5 -> "M5"
            (C::RightTrigger, vec![0x22]),   // PageDown -> "PGDN"
            (C::LeftTrigger, vec![0x6A]),    // Num* -> "N*"
        ];
        let extreme_native = NativePcKeys {
            map: 0x08,         // Backspace
            camera: 0x14,      // CapsLock
            holster: 0x22,     // PageDown
            weapon_mode: 0x24, // Home
            reveal_hud: 0,     // Unbound
            walk_toggle: 0,    // Unbound
            quick_throw: 0x06, // Mouse5
            photo_mode: 0x7B,  // F12
            quick_weapon_slots: true,
        };
        let bindings = DiagramBindings::from_bound_and_native(Some(&extreme_bound), extreme_native);
        assert_eq!(bindings.top_callouts[0].badge, "PGUP");
        assert_eq!(bindings.top_callouts[1].badge, "SHFT");
        assert_eq!(bindings.top_callouts[2].badge, "---");
        assert_eq!(bindings.top_callouts[3].badge, "BKSP");
        assert_eq!(bindings.bottom_row1[0].badge, "PGDN");
        assert_eq!(bindings.bottom_row1[1].badge, "N*");
        assert_eq!(bindings.bottom_row1[2].badge, "CAPS");
        assert_eq!(bindings.bottom_row1[3].badge, "M5");
        assert_eq!(bindings.bottom_row2[1].badge, "BKSP");
        assert_eq!(bindings.bottom_row2[2].badge, "PGDN");
        assert_eq!(bindings.bottom_row2[3].badge, "-/-");

        for pill in bindings
            .top_callouts
            .iter()
            .chain(bindings.bottom_row1.iter())
            .chain(bindings.bottom_row2.iter())
        {
            assert!(
                !pill.badge.is_empty() && pill.badge.len() <= 5,
                "badge too wide: {:?}",
                pill
            );
            for ch in pill.badge.bytes() {
                assert!(
                    !glyph_segments(ch).is_empty(),
                    "missing glyph segments for badge char {:?} in {:?}",
                    ch as char,
                    pill.badge
                );
            }
        }

        let orig = render_kbm_diagram_rgba_for(Some(&extreme_bound), extreme_native);
        let linear_bc7 = encode_bc7_rgba(&orig, TEX_WIDTH as usize, TEX_HEIGHT as usize);
        let mut decoded = vec![0u8; orig.len()];
        for by in 0..BLOCKS_Y {
            for bx in 0..BLOCKS_X {
                let off = (by * BLOCKS_X + bx) * 16;
                let block: [u8; 16] = linear_bc7[off..off + 16].try_into().unwrap();
                let pixels = decode_mode6_block(&block);
                for py in 0..4 {
                    for px in 0..4 {
                        let dst = ((by * 4 + py) * TEX_WIDTH as usize + bx * 4 + px) * 4;
                        decoded[dst..dst + 4].copy_from_slice(&pixels[py * 4 + px]);
                    }
                }
            }
        }
        let mse: f64 = orig
            .iter()
            .zip(decoded.iter())
            .map(|(&a, &b)| {
                let d = f64::from(a) - f64::from(b);
                d * d
            })
            .sum::<f64>()
            / orig.len() as f64;
        let psnr = 10.0 * (255.0f64 * 255.0 / mse.max(1e-9)).log10();
        assert!(psnr > 38.0, "worst-case BC7 Mode 6 PSNR too low: {psnr:.2} dB");
    }

    #[test]
    fn generated_platform_ttpf_round_trips_rds5_etpf_swizzle_and_bc7() {
        let def_native = NativePcKeys::default();
        let ttpf = build_platform_ttpf_for(None, def_native).expect("build platform.ttpf");
        assert_eq!(&ttpf[0..4], b"RDS5");
        assert_eq!(u32::from_le_bytes(ttpf[4..8].try_into().unwrap()), 3);
        assert_eq!(
            u64::from_le_bytes(ttpf[8..16].try_into().unwrap()),
            RDS5_UNCOMPRESSED_TAG
        );
        let e0 = u64::from_le_bytes(ttpf[16..24].try_into().unwrap());
        let e1 = u64::from_le_bytes(ttpf[24..32].try_into().unwrap());
        let e2 = u64::from_le_bytes(ttpf[32..40].try_into().unwrap());
        assert_eq!(e0, 1);
        assert_eq!((e1 & 0x1FFF_FFFF) * 256, 0x1100);
        assert_eq!((e1 >> 29) & 1, 1);
        assert_eq!(((e1 >> 30) & 0x3F_FFFF) * 4096, 0x1000);
        let end_disk = ((e2 & 0x1FFF_FFFF) * 256) as usize;
        assert_eq!(end_disk, ttpf.len());
        assert_eq!(((e2 >> 30) & 0x3F_FFFF) * 4096, 0x81000);
        let pad = (e1 >> 52) as usize;
        assert_eq!(e2 >> 52, e1 >> 52);
        assert_eq!(&ttpf[0x100..0x140], &ETPF_HEADER_PREFIX);
        assert!(ttpf[0x140..0x1100].iter().all(|&b| b == 0));

        // Decompress block 1 with zlib and verify exact 524,288-byte tiled BC7 payload.
        let zstream = &ttpf[0x1100..ttpf.len() - pad];
        assert_eq!(zstream[0], 0x78, "standard RFC 1950 zlib header");
        let mut tiled = vec![0u8; RAW_TEX_BYTES];
        let (decompressed, rc) =
            zlib_rs::decompress_slice(&mut tiled, zstream, Default::default());
        assert_eq!(rc, zlib_rs::ReturnCode::Ok);
        assert_eq!(decompressed.len(), RAW_TEX_BYTES);

        // Detile SW_64KB_D back into linear BC7 and decode to 1024x512 RGBA.
        let layout = Layout::new(&Desc {
            dimension: Dimension::Tex2d,
            width: TEX_WIDTH,
            height: TEX_HEIGHT,
            depth: 1,
            mips: 1,
            element_bytes: 16,
            block: 4,
            samples: 1,
            swizzle: Swizzle::SW_64KB_D,
        })
        .unwrap();
        let mut linear = vec![0u8; RAW_TEX_BYTES];
        layout
            .detile(&tiled, 0, 0, &mut linear, BLOCKS_X * 16, 0)
            .unwrap();

        let mut decoded = vec![0u8; TEX_WIDTH as usize * TEX_HEIGHT as usize * 4];
        for by in 0..BLOCKS_Y {
            for bx in 0..BLOCKS_X {
                let off = (by * BLOCKS_X + bx) * 16;
                let block: [u8; 16] = linear[off..off + 16].try_into().unwrap();
                let pixels = decode_mode6_block(&block);
                for py in 0..4 {
                    for px in 0..4 {
                        let dst = ((by * 4 + py) * TEX_WIDTH as usize + bx * 4 + px) * 4;
                        decoded[dst..dst + 4].copy_from_slice(&pixels[py * 4 + px]);
                    }
                }
            }
        }

        let px = |x: usize, y: usize| -> [u8; 4] {
            let i = (y * TEX_WIDTH as usize + x) * 4;
            [decoded[i], decoded[i + 1], decoded[i + 2], decoded[i + 3]]
        };
        assert_eq!(px(0, 0)[3], 0, "top-left corner must be transparent");
        assert_eq!(px(1023, 511)[3], 0, "bottom-right corner must be transparent");
        let kb_bezel = px(360, 87);
        assert!(kb_bezel[3] >= 250 && kb_bezel[0] > 220 && kb_bezel[1] > 210, "{kb_bezel:?}");
        let mouse_palm = px(884, 278);
        assert!(mouse_palm[3] >= 250 && mouse_palm[0] > 210 && mouse_palm[2] > 215, "{mouse_palm:?}");
        let top_badge = px(68, 35);
        assert!(top_badge[3] >= 250 && top_badge[0] > 200, "{top_badge:?}");

        let orig = render_kbm_diagram_rgba_for(None, def_native);
        let mse: f64 = orig
            .iter()
            .zip(decoded.iter())
            .map(|(&a, &b)| {
                let d = f64::from(a) - f64::from(b);
                d * d
            })
            .sum::<f64>()
            / orig.len() as f64;
        let psnr = 10.0 * (255.0f64 * 255.0 / mse.max(1e-9)).log10();
        assert!(psnr > 38.0, "BC7 Mode 6 PSNR too low: {psnr:.2} dB");
    }
}
