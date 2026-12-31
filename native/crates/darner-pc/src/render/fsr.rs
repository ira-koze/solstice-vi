//! AMD's FSR in the place of the engine's upscaler: the engine's calls ([`super::dlss`]) passed on to AMD's library for the PC, whose descriptions
//! are the same (`ffx_api.h`, `ffx_upscale.h`), with the console's device, list and textures replaced by ours.
//!
//! The library is loaded from a folder and called through its exports; nothing of it is in this program. It records with the older kind of barriers
//! and wants what it reads and writes as compute programs do: so every texture leaves home for the layout those barriers know for that, and comes
//! back behind it. From Darner's `ffx.rs` and `fsr.rs` (GPL-3.0-or-later).
use std::ffi::{CStr, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use super::engine::Pipe;
use super::generate::{self, Generator};
use super::passes::{Is, Pass, plain as plain_format, texture as pass_texture, turn};
use super::recorder::Recorder;
use super::records::Says;
use super::textures::Tex;

#[path = "fsr_files.rs"]
mod files;
#[path = "fsr_generated.rs"]
pub(super) mod generated;

const LIBRARY: &str = "amd_fidelityfx_loader_dx12.dll";
const UPSCALER: &str = "amd_fidelityfx_upscaler_dx12.dll";
/// Optional drop-in FSR 4 / FSR 4 INT8 filenames detected beside `amd_fidelityfx_loader_dx12.dll` or in `fsr4-int8\`.
const FSR4_DROPIN_NAMES: [&str; 2] = ["amd_fidelityfx_fsr4_dx12.dll", "amd_fidelityfx_upscaler_dx12_int8.dll"];

static OWN: AtomicBool = AtomicBool::new(false);
/// True when the loaded upscaler came from an FSR 4 INT8 drop-in (used for accurate logging & provider classification).
static LOADED_INT8_DROPIN: AtomicBool = AtomicBool::new(false);
/// Human-readable active upscaler label (e.g. `"FSR 4.0.2 INT8"` or `"FSR 3.1.6"`).
static ACTIVE_PROVIDER: Mutex<Option<String>> = Mutex::new(None);

/// The player wants an upscaler of their own in the place of AMD's. Counts at the start.
pub(crate) fn ask_own(on: bool) {
    OWN.store(on, Relaxed);
}

/// Parses `DARNER_FSR4_INT8` opt-in/opt-out (`Some(false)` on `"0"`/`"off"`/`"false"`/`"no"`,
/// `Some(true)` on `"1"`/`"on"`/`"true"`/`"yes"`, `None` = auto-detect drop-in).
fn parse_fsr4_int8_env(raw: Option<&str>) -> Option<bool> {
    let v = raw?.trim();
    if v.is_empty() || v.eq_ignore_ascii_case("auto") {
        return None;
    }
    if matches!(v.to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no") {
        Some(false)
    } else {
        Some(true)
    }
}

/// Discovers an FSR 4 / FSR 4 INT8 drop-in DLL without overwriting the stock `amd_fidelityfx_upscaler_dx12.dll`.
///
/// Priority:
/// 1. Explicit `DARNER_FSR4_DLL` file path.
/// 2. `<amd>\amd_fidelityfx_fsr4_dx12.dll` or `<amd>\amd_fidelityfx_upscaler_dx12_int8.dll` beside the loader.
/// 3. `<amd>\fsr4-int8\{amd_fidelityfx_upscaler_dx12.dll, amd_fidelityfx_fsr4_dx12.dll, ...}` (portable `darner-run\fsr\fsr4-int8\`).
/// 4. `<home>\fsr4-int8\{amd_fidelityfx_upscaler_dx12.dll, amd_fidelityfx_fsr4_dx12.dll, ...}` (`%LOCALAPPDATA%\darner\fsr4-int8\`).
fn find_fsr4_dropin(explicit_dll: Option<&Path>, home: Option<&Path>, amd: &Path) -> Option<PathBuf> {
    if let Some(p) = explicit_dll.filter(|p| p.is_file()) {
        return Some(p.to_path_buf());
    }
    for name in FSR4_DROPIN_NAMES {
        let p = amd.join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    for base in [Some(amd), home].into_iter().flatten() {
        let sub = base.join("fsr4-int8");
        for name in std::iter::once(UPSCALER).chain(FSR4_DROPIN_NAMES) {
            let p = sub.join(name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// Stages a sidecar folder containing all sibling AMD DLLs from `amd` plus `dropin` aliased as
/// `amd_fidelityfx_upscaler_dx12.dll` (required by `amd_fidelityfx_loader_dx12.dll`), leaving the
/// stock `amd` folder untouched so fallback to FSR 3.1.6 stays 100% lossless.
fn stage_dropin(stage_dir: &Path, amd: &Path, dropin: &Path) -> Result<PathBuf, String> {
    if !dropin.is_file() {
        return Err(format!("{} is not there", dropin.display()));
    }
    let copy = |from: &Path, to: &Path| -> std::io::Result<()> {
        // (What is the same already may be in use by another program.)
        let bytes = std::fs::read(from)?;
        if std::fs::read(to).is_ok_and(|b| b == bytes) { Ok(()) } else { std::fs::write(to, bytes) }
    };
    let fill = || -> std::io::Result<()> {
        std::fs::create_dir_all(stage_dir)?;
        for entry in std::fs::read_dir(amd)? {
            let entry = entry?;
            let name = entry.file_name();
            let text = name.to_string_lossy();
            let skip = text.eq_ignore_ascii_case(UPSCALER) || FSR4_DROPIN_NAMES.iter().any(|n| text.eq_ignore_ascii_case(n));
            if entry.file_type()?.is_file() && !skip {
                copy(&entry.path(), &stage_dir.join(name))?;
            }
        }
        // (From another of AMD's folders, and of another version it may be.)
        for entry in std::fs::read_dir(stage_dir)? {
            let name = entry?.file_name();
            let text = name.to_string_lossy().to_ascii_lowercase();
            if text.starts_with("amd_fidelityfx_") && text.ends_with(".dll") && text != UPSCALER && !amd.join(&name).is_file() {
                std::fs::remove_file(stage_dir.join(&name))?;
            }
        }
        copy(dropin, &stage_dir.join(UPSCALER))
    };
    fill().map_err(|e| format!("{} is not made: {e}", stage_dir.display()))?;
    Ok(stage_dir.to_path_buf())
}

/// AMD's folder with the player's upscaler (`home`\fsr4-int8) in the place of AMD's: a copy, `home`\amd-fidelityfx-int8, as in Darner.
#[cfg_attr(not(test), allow(dead_code))]
fn with_own(home: &Path, amd: &Path) -> Result<PathBuf, String> {
    let theirs = home.join("fsr4-int8").join(UPSCALER);
    stage_dropin(&home.join("amd-fidelityfx-int8"), amd, &theirs)
}

/// High-level upscaler classification reported in logs and telemetry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProviderKind {
    Fsr4Int8,
    Fsr4,
    Fsr3,
    Other,
}

/// Classifies an FfxApi provider name (e.g. `"4.0.2"`, `"4.1.2"`, `"3.1.6"`) and drop-in origin.
fn classify_provider(provider_name: &str, int8_dropin: bool) -> (ProviderKind, String) {
    let trimmed = provider_name.trim();
    let major = trimmed.split('.').next().and_then(|s| s.parse::<u32>().ok());
    let has_int8_tag = trimmed.to_ascii_lowercase().contains("int8");
    match major {
        Some(4..) if int8_dropin || has_int8_tag => {
            let label = if has_int8_tag { format!("FSR {trimmed}") } else { format!("FSR {trimmed} INT8") };
            (ProviderKind::Fsr4Int8, label)
        }
        Some(4..) => (ProviderKind::Fsr4, format!("FSR {trimmed}")),
        Some(3) => (ProviderKind::Fsr3, format!("FSR {trimmed}")),
        _ => (ProviderKind::Other, format!("FSR {trimmed}")),
    }
}

/// AMD FidelityFX optimal texture mip-LOD bias (`-log2(output_w / render_w) - 0.5`), clamped to `[-3.0, 0.0]`.
/// Returns `0.0` at native resolution (`render >= output`).
pub(super) fn optimal_mip_bias(render: [u32; 2], output: [u32; 2]) -> f32 {
    if render[0] == 0 || output[0] == 0 || render[0] >= output[0] {
        return 0.0;
    }
    let ratio = f64::from(output[0]) / f64::from(render[0]);
    (-(ratio.log2()) - 0.5).clamp(-3.0, 0.0) as f32
}

/// Returns `(id, name)` when an FSR 4.x provider is available in `available` behind a non-4.x default
/// (e.g. a loader listing `["3.1.6", "4.0.2"]` on RDNA 2), so auto mode promotes FSR 4.x automatically.
fn non_default_fsr4(available: &[(u64, String)]) -> Option<(u64, &str)> {
    let first_is_v4 = available.first().is_some_and(|(_, n)| classify_provider(n, false).0 != ProviderKind::Fsr3 && n.trim().starts_with("4."));
    if first_is_v4 {
        return None;
    }
    available.iter().find(|(_, n)| n.trim().starts_with("4.")).map(|(id, n)| (*id, n.as_str()))
}

/// Returns the most recently initialized FSR upscaler label (e.g. `"FSR 4.0.2 INT8"` or `"FSR 3.1.6"`).
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn active_provider() -> Option<String> {
    ACTIVE_PROVIDER.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

const VERSIONS: u64 = 4;
const OVERRIDE_VERSION: u64 = 5;
const PROVIDER: u64 = 6;
const BACKEND: u64 = 2;
const CREATE: u64 = 0x1_0000;
const RESOURCE_REQUIREMENTS: u64 = 0x1_000A;
const VERSION: u64 = 0x1_000B;

/// `FFX_API_QUERY_RESOURCE_INPUT_REACTIVEMASK` (`ffx_upscale.h`).
const RESOURCE_REACTIVEMASK: u64 = 1 << 4;
/// `FFX_API_QUERY_RESOURCE_INPUT_TRANSPARENCYCOMPOSITION` (`ffx_upscale.h`).
const RESOURCE_TRANSPARENCY: u64 = 1 << 5;
/// `FFX_UPSCALE_ENABLE_DEPTH_INFINITE` (`ffx_upscale.h`).
const DEPTH_INFINITE_FLAG: u32 = 1 << 4;
/// `FFX_UPSCALE_ENABLE_AUTO_EXPOSURE` (`ffx_upscale.h`).
const AUTO_EXPOSURE_FLAG: u32 = 1 << 5;

/// Whether a FidelityFX context was created with `DEPTH_INFINITE` (`1 << 4`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FarPlane {
    Finite,
    Infinite,
}

/// Parses `DARNER_FSR_AUTO_EXPOSURE`: only explicit `"0"` / `"off"` / `"false"` / `"no"` disables
/// `FFX_UPSCALE_ENABLE_AUTO_EXPOSURE`; unset keeps the engine's flag unchanged.
fn parse_without_auto_exposure(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

fn without_auto_exposure() -> bool {
    static OFF: OnceLock<bool> = OnceLock::new();
    *OFF.get_or_init(|| {
        let off = parse_without_auto_exposure(std::env::var("DARNER_FSR_AUTO_EXPOSURE").ok().as_deref());
        if off {
            tracing::info!("FSR: auto-exposure disabled by DARNER_FSR_AUTO_EXPOSURE=0");
        }
        off
    })
}

/// Parses `DARNER_FSR_PRE_EXPOSURE` positive finite override (unset = use sanitized engine value).
fn parse_pre_exposure_override(raw: Option<&str>) -> Option<f32> {
    raw?.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0)
}

fn pre_exposure_override() -> Option<f32> {
    static OVERRIDE: OnceLock<Option<f32>> = OnceLock::new();
    *OVERRIDE.get_or_init(|| {
        let v = parse_pre_exposure_override(std::env::var("DARNER_FSR_PRE_EXPOSURE").ok().as_deref());
        if let Some(val) = v {
            tracing::info!("FSR: pre-exposure override = {val:.4} (DARNER_FSR_PRE_EXPOSURE)");
        }
        v
    })
}

/// Every description begins with its kind and the next one of its chain.
#[repr(C)]
#[derive(Clone, Copy)]
struct Header {
    kind: u64,
    next: *mut Header,
}

const fn alone(kind: u64) -> Header {
    Header { kind, next: std::ptr::null_mut() }
}

#[repr(C)]
struct Backend {
    header: Header,
    device: *mut c_void,
}

#[repr(C)]
struct Version {
    header: Header,
    version: u32,
}

/// `ffxOverrideVersion` (`FFX_API_DESC_TYPE_OVERRIDE_VERSION = 0x5`): pins a specific provider ID from [`Versions`].
#[repr(C)]
struct OverrideVersion {
    header: Header,
    version_id: u64,
}

#[repr(C)]
struct Versions {
    header: Header,
    of: u64,
    device: *mut c_void,
    count: *mut u64,
    ids: *mut u64,
    names: *mut *const i8,
}

#[repr(C)]
struct Provider {
    header: Header,
    id: u64,
    name: *const i8,
}

/// `ffxQueryDescUpscaleGetResourceRequirements` (`FFX_API_QUERY_DESC_TYPE_UPSCALE_GET_RESOURCE_REQUIREMENTS = 0x1_000A`).
#[repr(C)]
struct ResourceRequirements {
    header: Header,
    required: u64,
    optional: u64,
}

type Message = unsafe extern "C" fn(kind: u32, text: *const u16);

#[repr(C)]
#[derive(Clone, Copy)]
struct Create {
    header: Header,
    flags: u32,
    most: [u32; 2],
    output: [u32; 2],
    message: Option<Message>,
}

/// A texture in a description.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct Named {
    resource: *mut c_void,
    kind: u32,
    format: u32,
    width: u32,
    height: u32,
    depth: u32,
    levels: u32,
    flags: u32,
    usage: u32,
    state: u32,
}

const NONE: Named = Named { resource: std::ptr::null_mut(), kind: 0, format: 0, width: 0, height: 0, depth: 0, levels: 0, flags: 0, usage: 0, state: 0 };
/// What a texture is at around the call.
const WRITTEN: u32 = 1 << 1;
const READ: u32 = 1 << 2;

#[repr(C)]
#[derive(Clone, Copy)]
struct Picture {
    header: Header,
    list: *mut c_void,
    /// The picture, depth, movement, exposure, two masks, and where it goes.
    textures: [Named; 7],
    jitter: [f32; 2],
    vectors: [f32; 2],
    render: [u32; 2],
    output: [u32; 2],
    sharpen: u8,
    sharpness: f32,
    milliseconds: f32,
    pre_exposure: f32,
    reset: u8,
    planes: [f32; 2],
    fov: f32,
    meters: f32,
    flags: u32,
}

const _: () = {
    assert!(
        size_of::<Named>() == 0x30
            && size_of::<Create>() == 0x30
            && size_of::<Picture>() == 0x1B0
            && size_of::<OverrideVersion>() == 24
            && size_of::<ResourceRequirements>() == 32
    );
    assert!(std::mem::offset_of!(Picture, jitter) == 0x168 && std::mem::offset_of!(Picture, sharpness) == 0x18C && std::mem::offset_of!(Picture, reset) == 0x198);
};

/// Where the picture goes, in [`Picture::textures`].
pub(super) const OUT: usize = 6;

/// The library's functions. A context is for one thread at a time.
struct Library {
    create: unsafe extern "C" fn(*mut *mut c_void, *mut Header, *const c_void) -> u32,
    destroy: unsafe extern "C" fn(*mut *mut c_void, *const c_void) -> u32,
    query: unsafe extern "C" fn(*mut *mut c_void, *mut Header) -> u32,
    dispatch: unsafe extern "C" fn(*mut *mut c_void, *const Header) -> u32,
    configure: unsafe extern "C" fn(*mut *mut c_void, *const Header) -> u32,
}

static FSR: OnceLock<Library> = OnceLock::new();
/// Upscaler provider `(id, name)` pairs discovered during [`prepare`] for `DARNER_FSR_VERSION`.
static UPSCALER_VERSIONS: OnceLock<Vec<(u64, String)>> = OnceLock::new();

/// Parses `DARNER_FSR_VERSION` (`""`, `"auto"`, `"default"` -> `None`; strips optional `"fsr"` prefix such as `"fsr3.1.6"` or `"fsr4"`).
fn requested_version(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") || trimmed.eq_ignore_ascii_case("default") {
        return None;
    }
    let normalized = if trimmed.len() > 3 && trimmed[..3].eq_ignore_ascii_case("fsr") {
        trimmed[3..].trim_start_matches([' ', '-', '_'])
    } else {
        trimmed
    };
    if normalized.is_empty() || normalized.eq_ignore_ascii_case("auto") {
        None
    } else {
        Some(normalized.to_owned())
    }
}

/// Resolves a requested FSR version name (e.g. `"3.1.6"`, `"3.1"`, `"4.1.2"`) or numeric/hex provider ID
/// against `(id, name)` pairs returned by `ffxQuery(VERSIONS)` (ordered newest first).
fn resolve_version<'a>(want: &str, available: &'a [(u64, String)]) -> Option<(u64, &'a str)> {
    let want = want.trim();
    if want.is_empty() {
        return None;
    }
    if let Some((id, name)) = available.iter().find(|(_, n)| n.eq_ignore_ascii_case(want)) {
        return Some((*id, name.as_str()));
    }
    let dot_prefix = format!("{}.", want.to_ascii_lowercase());
    if let Some((id, name)) = available.iter().find(|(_, n)| n.to_ascii_lowercase().starts_with(&dot_prefix)) {
        return Some((*id, name.as_str()));
    }
    let parsed_id = want
        .strip_prefix("0x")
        .or_else(|| want.strip_prefix("0X"))
        .and_then(|hex| u64::from_str_radix(hex, 16).ok())
        .or_else(|| want.parse::<u64>().ok());
    if let Some(target_id) = parsed_id
        && let Some((id, name)) = available.iter().find(|(id, _)| *id == target_id)
    {
        return Some((*id, name.as_str()));
    }
    None
}

fn env_version() -> Option<String> {
    requested_version(std::env::var("DARNER_FSR_VERSION").ok().as_deref())
}

/// Whether FSR is to be had.
pub(super) fn there() -> bool {
    FSR.get().is_some()
}

/// Loads the library of `folder`: what it can be called by, its file, and its Win32 module handle.
fn load_handle(folder: &Path) -> Result<(Library, PathBuf, *mut c_void), String> {
    use windows_sys::Win32::Foundation::FreeLibrary;
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};
    let path = std::path::absolute(folder.join(LIBRARY)).map_err(|e| e.to_string())?;
    let name: Vec<u16> = std::os::windows::ffi::OsStrExt::encode_wide(path.as_os_str()).chain([0]).collect();
    // SAFETY: a text with an end. (The libraries it needs are looked for beside it.)
    let library = unsafe { LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
    if library.is_null() {
        return Err(format!("{} cannot be loaded: {}", path.display(), std::io::Error::last_os_error()));
    }
    let export = |name: &CStr| {
        // SAFETY: a library that stays, a text with an end.
        unsafe { GetProcAddress(library, name.as_ptr().cast()) }.map(|f| f as usize).ok_or_else(|| format!("{LIBRARY} has no {}", name.to_string_lossy()))
    };
    let made = (|| -> Result<Library, String> {
        // SAFETY: the exports by their header.
        Ok(unsafe {
            Library {
                create: std::mem::transmute::<usize, unsafe extern "C" fn(*mut *mut c_void, *mut Header, *const c_void) -> u32>(export(c"ffxCreateContext")?),
                destroy: std::mem::transmute::<usize, unsafe extern "C" fn(*mut *mut c_void, *const c_void) -> u32>(export(c"ffxDestroyContext")?),
                query: std::mem::transmute::<usize, unsafe extern "C" fn(*mut *mut c_void, *mut Header) -> u32>(export(c"ffxQuery")?),
                dispatch: std::mem::transmute::<usize, unsafe extern "C" fn(*mut *mut c_void, *const Header) -> u32>(export(c"ffxDispatch")?),
                configure: std::mem::transmute::<usize, unsafe extern "C" fn(*mut *mut c_void, *const Header) -> u32>(export(c"ffxConfigure")?),
            }
        })
    })();
    match made {
        Ok(fsr) => Ok((fsr, path, library)),
        Err(why) => {
            // SAFETY: handle loaded above and not published anywhere.
            unsafe { FreeLibrary(library) };
            Err(why)
        }
    }
}

/// Loads the library of `folder`: what it can be called by, and its file.
#[cfg_attr(not(test), allow(dead_code))]
fn load(folder: &Path) -> Result<(Library, PathBuf), String> {
    load_handle(folder).map(|(fsr, path, _)| (fsr, path))
}

/// Loads the library of `folder` and asks it what it has for this card.
fn prepare(device: &ID3D12Device, folder: &Path, int8_dropin: bool) -> Result<String, String> {
    use windows_sys::Win32::Foundation::FreeLibrary;
    let (fsr, path, handle) = load_handle(folder)?;
    let versions = versions(&fsr, device, CREATE);
    if versions.is_empty() {
        // SAFETY: failed probe; release module so fallback `install()` can cleanly load stock AMD DLLs.
        unsafe { FreeLibrary(handle) };
        return Err(format!("{} has no upscaler for this card (is {UPSCALER} beside it?)", path.display()));
    }
    let generators = self::versions(&fsr, device, generated::CREATE);
    let version_names: Vec<&str> = versions.iter().map(|(_, n)| n.as_str()).collect();
    let generator_names: Vec<&str> = generators.iter().map(|(_, n)| n.as_str()).collect();
    let (_, primary_label) = classify_provider(version_names[0], int8_dropin);
    LOADED_INT8_DROPIN.store(int8_dropin, Release);
    *ACTIVE_PROVIDER.lock().unwrap_or_else(|e| e.into_inner()) = Some(primary_label.clone());
    let _ = UPSCALER_VERSIONS.set(versions.clone());
    let _ = FSR.set(fsr);
    let none = || format!("AMD's library has none for this card (is {} beside {LIBRARY}?)", generated::PART);
    generate::offered(Generator::Fsr, if generators.is_empty() { Err(none()) } else { Ok(generated::MOST) });
    let override_note = match env_version() {
        Some(want) => match resolve_version(&want, &versions) {
            Some((id, name)) => format!("; DARNER_FSR_VERSION={want} -> {name} ({id:#x})"),
            None => format!("; DARNER_FSR_VERSION={want} not found, using default"),
        },
        None => String::new(),
    };
    Ok(format!(
        "{} [active: {primary_label}]; versions: {}; of frame generation: {}{override_note}",
        path.display(),
        version_names.join(", "),
        if generator_names.is_empty() { "none".into() } else { generator_names.join(", ") }
    ))
}

fn text(name: *const i8) -> String {
    if name.is_null() {
        return "?".into();
    }
    // SAFETY: a text with an end, which the library keeps.
    unsafe { CStr::from_ptr(name) }.to_string_lossy().into_owned()
}

/// What it has for this card of the kind that `of` makes, the newest first: `(provider_id, name)`.
fn versions(fsr: &Library, device: &ID3D12Device, of: u64) -> Vec<(u64, String)> {
    let mut count = 0u64;
    let mut ask = Versions { header: alone(VERSIONS), of, device: device.as_raw(), count: &mut count, ids: std::ptr::null_mut(), names: std::ptr::null_mut() };
    // SAFETY: a question without a context, and a place for the number.
    if unsafe { (fsr.query)(std::ptr::null_mut(), &mut ask.header) } != 0 || count == 0 {
        return Vec::new();
    }
    let (mut ids, mut names) = (vec![0u64; count as usize], vec![std::ptr::null(); count as usize]);
    (ask.ids, ask.names) = (ids.as_mut_ptr(), names.as_mut_ptr());
    // SAFETY: room for as many as it said.
    if unsafe { (fsr.query)(std::ptr::null_mut(), &mut ask.header) } != 0 {
        return Vec::new();
    }
    ids.into_iter().zip(names.into_iter().map(text)).take(count as usize).collect()
}

/// Gets FSR ready if there is a folder with it ([`files`]), auto-detecting drop-in FSR 4 / FSR 4 INT8
/// DLLs and falling back cleanly to stock FSR 3.1.6 if a drop-in fails to load or probe on this GPU.
pub(super) fn install(device: &ID3D12Device) {
    let home = files::home();
    let stock = match files::first(&files::places(home.as_deref())) {
        Ok((folder, passed)) => {
            if !passed.is_empty() {
                tracing::info!("FSR: from {}; not from {passed}", folder.display());
            }
            folder
        }
        Err(looked) => {
            tracing::info!("FSR: not to be had. Looked in {looked}. `darner get-fsr` fetches AMD's files");
            return;
        }
    };
    let env_int8 = parse_fsr4_int8_env(std::env::var("DARNER_FSR4_INT8").ok().as_deref());
    let explicit_dll = std::env::var_os("DARNER_FSR4_DLL").filter(|v| !v.is_empty()).map(PathBuf::from);
    if env_int8 != Some(false) {
        let dropin = find_fsr4_dropin(explicit_dll.as_deref(), home.as_deref(), &stock);
        if let Some(dropin_path) = dropin {
            let stage_dir = home.as_ref().map_or_else(|| stock.join(".fsr4-stage"), |h| h.join("amd-fidelityfx-int8"));
            match stage_dropin(&stage_dir, &stock, &dropin_path) {
                Ok(staged) => {
                    tracing::info!("FSR: detected FSR 4 INT8 drop-in {} -> staged in {}", dropin_path.display(), staged.display());
                    match prepare(device, &staged, true) {
                        Ok(what) => {
                            tracing::info!("FSR: ready ({what})");
                            return;
                        }
                        Err(why) => tracing::warn!("FSR: FSR 4 INT8 drop-in failed ({why}); falling back cleanly to stock FSR in {}", stock.display()),
                    }
                }
                Err(why) => tracing::warn!("FSR: could not stage FSR 4 INT8 drop-in ({why}); falling back to stock FSR"),
            }
        } else if OWN.load(Relaxed) || env_int8 == Some(true) {
            tracing::warn!("FSR: FSR 4 INT8 requested, but no drop-in DLL found in DARNER_FSR4_DLL, fsr\\amd_fidelityfx_fsr4_dx12.dll, or fsr4-int8\\; using stock FSR");
        }
    }
    match prepare(device, &stock, false) {
        Ok(what) => tracing::info!("FSR: ready ({what})"),
        Err(why) => tracing::warn!("FSR: not to be had: {why}"),
    }
}

/// What the library has to say.
unsafe extern "C" fn message(kind: u32, text: *const u16) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    if text.is_null() || SAID.fetch_add(1, Relaxed) >= 50 {
        return;
    }
    // SAFETY: a text with an end, there for the call.
    let text = unsafe { String::from_utf16_lossy(windows::core::PCWSTR(text).as_wide()) };
    tracing::warn!("FSR: the library says ({}): {}", if kind == 0 { "an error" } else { "a warning" }, text.trim_end());
}

/// Number of active FSR upscaler contexts.
static LIVE_CONTEXTS: AtomicUsize = AtomicUsize::new(0);
/// Number of active FSR contexts that actually consume `reactive` (`(required | optional) & (1 << 4) != 0`,
/// e.g. FSR `3.1.6` = 1, FSR `4.1.2` = 0): lets `recorder.rs` skip reactive capture across 7 threads with one relaxed load.
static REACTIVE_CONTEXTS: AtomicUsize = AtomicUsize::new(0);

/// Abrupt vertical-FOV jump threshold (radians, ~8.6 deg) that triggers a 1-frame temporal
/// history reset (camera cut / sniper scope / teleport) while ignoring smooth ADS zooms
/// (`54 deg -> 33 deg` over ~255 ms = ~0.025 rad/frame at 60 FPS).
pub(super) const FOV_RESET_RAD: f32 = 0.15;
/// Safe default vertical FOV (~54 deg) when an engine frame passes `<= 0` or non-finite FOV.
pub(super) const DEFAULT_FOV_RAD: f32 = 0.942_477_8;
/// Frame-delta threshold (ms) above which temporal history is considered stale (pause/map/Alt+Tab/load)
/// and automatically reset so pre-stall pixels never smear over the resumed frame.
pub(super) const STALL_RESET_MS: f32 = 250.0;
/// Fallback near-plane distance (meters) when both engine camera planes are invalid.
const DEFAULT_NEAR_PLANE: f32 = 0.1;

/// Sanitizes `frameTimeDelta` (milliseconds) for `ffxDispatch`: non-finite or `<= 0` falls back to `16.67` ms,
/// and stalls (e.g. `707.17` ms on loads/Alt+Tab) clamp to `1.0..=250.0` ms.
pub(super) fn sanitize_frame_ms(ms: f32) -> f32 {
    if ms.is_finite() && ms > 0.0 { ms.clamp(1.0, STALL_RESET_MS) } else { 16.67 }
}

/// Sanitizes `preExposure` for `ffxDispatch`: AMD FidelityFX (`ffx_upscale.h`) requires `> 0.0`,
/// and FSR `4.1.2` hard-fails with `rc=6` (`FFX_API_RETURN_ERROR_PARAMETER`) when `preExposure <= 0.0`.
pub(super) fn sanitize_pre_exposure(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { 1.0 }
}

/// Sanitizes sub-pixel camera `jitterOffset` (render pixels): replaces NaN/Inf with `0.0`
/// and clamps finite values to `[-1.0, 1.0]` so poisoned jitter never shifts the temporal grid.
pub(super) fn sanitize_jitter(jitter: [f32; 2]) -> [f32; 2] {
    jitter.map(|v| if v.is_finite() { v.clamp(-1.0, 1.0) } else { 0.0 })
}

/// Sanitizes `motionVectorScale` for `ffxDispatch`: FidelityFX multiplies every MV sample by
/// `motionVectorScale`, so a `0.0` or non-finite component silently zeroes motion vectors and
/// collapses temporal reprojection (`-87%` moving-edge contrast on live FSR `4.1.2`).
pub(super) fn sanitize_mv_scale(scale: [f32; 2]) -> [f32; 2] {
    scale.map(|v| if v.is_finite() && v != 0.0 { v } else { 1.0 })
}

/// Sanitizes `[cameraNear, cameraFar]` in the engine's order for FidelityFX's `DeviceToViewSpaceTransformFactors`.
///
/// A context created without `DEPTH_INFINITE` divides by `far - near` and `near / (far - near)`: passing
/// `+inf` or `f32::MAX` zeroes the second term and produces division-by-zero view depth on sky/far pixels,
/// while equal or non-positive planes invalidate depth separation clipping. On `FarPlane::Finite`, unbounded
/// far planes map to `near / f32::EPSILON`; on `FarPlane::Infinite`, they map to `f32::MAX`.
pub(super) fn sanitize_camera_planes(planes: [f32; 2], far_plane: FarPlane) -> [f32; 2] {
    let infinite = |v: f32| v >= f32::MAX;
    let distance = |v: f32| v > 0.0 && v < f32::MAX;
    let farthest = |near: f32| match far_plane {
        FarPlane::Infinite => f32::MAX,
        FarPlane::Finite => (near / f32::EPSILON).min(f32::MAX),
    };
    let other = |left: f32| if left > DEFAULT_NEAR_PLANE { DEFAULT_NEAR_PLANE } else { farthest(left) };
    let [a, b] = planes;
    match (distance(a), distance(b)) {
        (true, true) if a != b => [a, b],
        (true, false) if infinite(b) => [a, farthest(a)],
        (false, true) if infinite(a) => [farthest(b), b],
        (true, _) => [a, other(a)],
        (false, true) => [other(b), b],
        (false, false) if infinite(a) && !infinite(b) => [farthest(DEFAULT_NEAR_PLANE), DEFAULT_NEAR_PLANE],
        (false, false) => [DEFAULT_NEAR_PLANE, farthest(DEFAULT_NEAR_PLANE)],
    }
}

/// Sanitizes vertical camera FOV (radians): rejects `<= 0`, `>= PI`, or non-finite values.
pub(super) fn sanitize_fov(fov: f32) -> f32 {
    if fov.is_finite() && fov > 0.0 && fov < std::f32::consts::PI { fov } else { DEFAULT_FOV_RAD }
}

/// Sanitizes `sharpness` for `ffxDispatch`: FidelityFX expects `[0.0, 1.0]`.
pub(super) fn sanitize_sharpness(sharpness: f32) -> f32 {
    if sharpness.is_finite() { sharpness.clamp(0.0, 1.0) } else { 0.0 }
}

/// Sanitizes `viewSpaceToMetersFactor` for `ffxDispatch`: FSR 4.x requires a positive finite scale (`1.0` default).
pub(super) fn sanitize_meters(meters: f32) -> f32 {
    if meters.is_finite() && meters > 0.0 { meters } else { 1.0 }
}

/// Returns `true` when consecutive valid frames jump vertical FOV by more than [`FOV_RESET_RAD`],
/// indicating an instantaneous camera cut, scope snap, or teleport that invalidates temporal history.
pub(super) fn should_reset_for_fov_jump(prev: Option<f32>, current: f32) -> bool {
    prev.is_some_and(|p| p.is_finite() && current.is_finite() && (current - p).abs() > FOV_RESET_RAD)
}

/// Forwards context-free (`context == NULL`) AMD FidelityFX queries (jitter phase count `0x1_0004`,
/// jitter offset `0x1_0005`) directly to the loaded FSR library when available.
///
/// # Safety
/// `desc` is the engine's description of a query with valid output pointers.
pub(super) unsafe fn query_null(desc: *const u8) -> Option<u32> {
    let library = FSR.get()?;
    // SAFETY: by contract.
    let words = match unsafe { desc.cast::<u64>().read_unaligned() } {
        0x1_0004 => 4,
        0x1_0005 => 5,
        _ => return None,
    };
    let mut copy = [0u64; 5];
    // SAFETY: as long as a question of its kind is.
    unsafe { std::ptr::copy_nonoverlapping(desc, copy.as_mut_ptr().cast(), 8 * words) };
    copy[1] = 0;
    // SAFETY: `ffx_upscale.h` allows `context == NULL` for `0x1_0004` / `0x1_0005`.
    Some(unsafe { (library.query)(std::ptr::null_mut(), copy.as_mut_ptr().cast()) })
}

/// A context of the library's.
pub(super) struct Context {
    library: &'static Library,
    made: *mut c_void,
    /// The previous frame failed or was skipped (or this is frame 0 of a fresh context),
    /// so temporal history must be reset on the next dispatch.
    missed: bool,
    /// Whether this context was created with `FFX_UPSCALE_ENABLE_DEPTH_INFINITE`.
    far_plane: FarPlane,
    /// Last valid vertical camera FOV (radians) dispatched through this context, for abrupt-jump reset detection.
    last_fov: Option<f32>,
    /// Whether this provider consumes the `reactive` mask (`FFX_API_QUERY_RESOURCE_INPUT_REACTIVEMASK`).
    consumes_reactive: bool,
    /// Whether this provider consumes the `transparencyAndComposition` mask.
    #[cfg_attr(not(test), allow(dead_code))]
    consumes_transparency: bool,
    /// Provider name reported by `ffxQuery(PROVIDER)`.
    #[cfg_attr(not(test), allow(dead_code))]
    provider: String,
}

// SAFETY: the library's name for something, used by one thread at a time (whoever holds the engine's contexts).
unsafe impl Send for Context {}

impl Drop for Context {
    /// (Only when the card is through with all it recorded.)
    fn drop(&mut self) {
        LIVE_CONTEXTS.fetch_sub(1, Relaxed);
        if self.consumes_reactive {
            REACTIVE_CONTEXTS.fetch_sub(1, Relaxed);
        }
        // SAFETY: made by the library, and nobody uses it any more.
        unsafe { (self.library.destroy)(&mut self.made, std::ptr::null()) };
    }
}

impl Context {
    /// What the engine describes, made for our device.
    ///
    /// # Safety
    /// `desc` is the engine's description of an upscaler, with its chain.
    pub(super) unsafe fn new(device: &ID3D12Device, desc: *const u8) -> Result<Context, String> {
        let want = env_version();
        // SAFETY: by contract.
        unsafe { Context::of_version(FSR.get().ok_or("it is not there")?, device, desc, want.as_deref()) }
    }

    /// # Safety
    /// As [`Self::new`].
    #[cfg_attr(not(test), allow(dead_code))]
    unsafe fn of(library: &'static Library, device: &ID3D12Device, desc: *const u8) -> Result<Context, String> {
        // SAFETY: by contract.
        unsafe { Context::of_version(library, device, desc, None) }
    }

    /// # Safety
    /// As [`Self::new`]. When `want_version` is `Some`, chains `FFX_API_DESC_TYPE_OVERRIDE_VERSION` (`0x5`)
    /// with the matching provider ID from `ffxQuery(VERSIONS)`.
    unsafe fn of_version(library: &'static Library, device: &ID3D12Device, desc: *const u8, want_version: Option<&str>) -> Result<Context, String> {
        // SAFETY: by contract.
        let engine = unsafe { desc.cast::<Create>().read_unaligned() };
        // (The headers its descriptions are from: in the chain, beside the console's device.)
        let (mut next, mut version) = (engine.header.next, None);
        for _ in 0..8 {
            if next.is_null() {
                break;
            }
            // SAFETY: by contract; the kind says what it is.
            unsafe {
                let header = next.read_unaligned();
                if header.kind == VERSION {
                    version = Some(next.cast::<Version>().read_unaligned().version);
                }
                next = header.next;
            }
        }
        let queried;
        let available: &[(u64, String)] = match UPSCALER_VERSIONS.get() {
            Some(cached) if std::ptr::eq(library, FSR.get().map_or(std::ptr::null(), |l| l as *const Library)) => cached.as_slice(),
            _ => {
                queried = versions(library, device, CREATE);
                queried.as_slice()
            }
        };
        let resolved = if let Some(want) = requested_version(want_version) {
            match resolve_version(&want, available) {
                Some((id, name)) => Some((want, id, name.to_owned())),
                None => {
                    let names: Vec<&str> = available.iter().map(|(_, n)| n.as_str()).collect();
                    tracing::warn!("FSR: DARNER_FSR_VERSION={want} does not match any available upscaler ({}); using default", names.join(", "));
                    None
                }
            }
        } else {
            None
        };
        let try_create = |override_id: Option<u64>| -> Result<*mut c_void, u32> {
            let mut override_ver = override_id.map(|id| OverrideVersion { header: alone(OVERRIDE_VERSION), version_id: id });
            let mut ver_desc = version.map(|v| Version { header: alone(VERSION), version: v });
            let mut backend = Backend { header: alone(BACKEND), device: device.as_raw() };
            let mut tail: *mut Header = std::ptr::null_mut();
            if let Some(ov) = &mut override_ver {
                ov.header.next = tail;
                tail = &mut ov.header;
            }
            if let Some(ver) = &mut ver_desc {
                ver.header.next = tail;
                tail = &mut ver.header;
            }
            backend.header.next = tail;
            let create_flags = if without_auto_exposure() { engine.flags & !AUTO_EXPOSURE_FLAG } else { engine.flags };
            let mut create = Create { header: Header { kind: CREATE, next: &mut backend.header }, flags: create_flags, message: Some(message), ..engine };
            let mut made = std::ptr::null_mut();
            // SAFETY: a chain of our descriptions, there for the call.
            let said = unsafe { (library.create)(&mut made, &mut create.header, std::ptr::null()) };
            if said == 0 && !made.is_null() { Ok(made) } else { Err(said) }
        };
        let auto_fsr4 = if resolved.is_none() && parse_fsr4_int8_env(std::env::var("DARNER_FSR4_INT8").ok().as_deref()) != Some(false) {
            non_default_fsr4(available).map(|(id, name)| (id, name.to_owned()))
        } else {
            None
        };
        let initial_override = resolved.as_ref().map(|(_, id, _)| *id).or_else(|| auto_fsr4.as_ref().map(|(id, _)| *id));
        let mut fallback_used: Option<(u64, String)> = None;
        let mut made = match try_create(initial_override) {
            Ok(ptr) => ptr,
            Err(first_err) => {
                // Automatic FSR 4.x -> FSR 3.x fallback when no explicit version override was requested.
                if resolved.is_none()
                    && let Some((fsr3_id, fsr3_name)) = resolve_version("3", available)
                {
                    tracing::warn!("FSR: default upscaler context refused (rc={first_err}); falling back cleanly to FSR {fsr3_name} ({fsr3_id:#x})");
                    match try_create(Some(fsr3_id)) {
                        Ok(ptr) => {
                            fallback_used = Some((fsr3_id, fsr3_name.to_owned()));
                            ptr
                        }
                        Err(second_err) => {
                            return Err(format!("{:?} to {:?} is refused ({first_err}; fallback {fsr3_name}: {second_err})", engine.most, engine.output));
                        }
                    }
                } else {
                    return Err(format!("{:?} to {:?} is refused ({first_err})", engine.most, engine.output));
                }
            }
        };
        let mut reqs = ResourceRequirements { header: alone(RESOURCE_REQUIREMENTS), required: 0, optional: 0 };
        // SAFETY: the context just made, and a place for the resource bitfields.
        let queried_reqs = unsafe { (library.query)(&mut made, &mut reqs.header) } == 0;
        let accepted = reqs.required | reqs.optional;
        let consumes_reactive = !queried_reqs || (accepted & RESOURCE_REACTIVEMASK != 0);
        let consumes_transparency = !queried_reqs || (accepted & RESOURCE_TRANSPARENCY != 0);

        let far_plane = if engine.flags & DEPTH_INFINITE_FLAG != 0 { FarPlane::Infinite } else { FarPlane::Finite };
        // Start with `missed: true` so frame 0 of a fresh context always resets internal temporal history
        // even when the engine passes `reset = 0` on its first upscaler dispatch.
        let mut context = Context { library, made, missed: true, far_plane, last_fov: None, consumes_reactive, consumes_transparency, provider: String::new() };
        LIVE_CONTEXTS.fetch_add(1, Relaxed);
        if consumes_reactive {
            REACTIVE_CONTEXTS.fetch_add(1, Relaxed);
        }
        let mut provider = Provider { header: alone(PROVIDER), id: 0, name: std::ptr::null() };
        // SAFETY: the context just made, and a place for the answer.
        let named = unsafe { (library.query)(&mut context.made, &mut provider.header) } == 0;
        context.provider = if named && !provider.name.is_null() {
            text(provider.name)
        } else if let Some((_, ref name)) = fallback_used {
            name.clone()
        } else if let Some((_, _, ref name)) = resolved {
            name.clone()
        } else if let Some((_, ref name)) = auto_fsr4 {
            name.clone()
        } else {
            available.first().map_or_else(|| "?".into(), |(_, n)| n.clone())
        };
        let (_, provider_label) = classify_provider(&context.provider, LOADED_INT8_DROPIN.load(Acquire));
        *ACTIVE_PROVIDER.lock().unwrap_or_else(|e| e.into_inner()) = Some(provider_label.clone());
        let reactive_note = if consumes_reactive { "reactive=consumed" } else { "reactive=unused(auto-bypass)" };
        let mip_bias = optimal_mip_bias(engine.most, engine.output);
        if let Some((want, id, _)) = resolved {
            tracing::info!(
                "FSR: made for at most {:?} to {:?}, marks {:#x}: {provider_label} (DARNER_FSR_VERSION={want}, id {id:#x}, optimal_mip_bias={mip_bias:.2}, {reactive_note})",
                engine.most,
                engine.output,
                engine.flags,
            );
        } else if let Some((id, _)) = fallback_used {
            tracing::info!(
                "FSR: made for at most {:?} to {:?}, marks {:#x}: {provider_label} (auto-fallback id {id:#x}, optimal_mip_bias={mip_bias:.2}, {reactive_note})",
                engine.most,
                engine.output,
                engine.flags,
            );
        } else {
            tracing::info!(
                "FSR: made for at most {:?} to {:?}, marks {:#x}: {provider_label} (optimal_mip_bias={mip_bias:.2}, {reactive_note})",
                engine.most,
                engine.output,
                engine.flags,
            );
        }
        Ok(context)
    }

    /// Whether the active FSR provider consumes the optional `reactive` mask (`false` on FSR `4.1.2`, `true` on FSR `3.1.6`).
    pub(super) fn consumes_reactive(&self) -> bool {
        self.consumes_reactive
    }

    /// Marks the previous frame as missed/failed so the next dispatch resets temporal history.
    pub(super) fn missed(&mut self) {
        self.missed = true;
    }

    /// The engine's question, if the library answers those.
    ///
    /// # Safety
    /// `desc` is the engine's description of a question, with places for the answers.
    pub(super) unsafe fn query(&mut self, desc: *const u8) -> Option<u32> {
        // SAFETY: by contract.
        let words = match unsafe { desc.cast::<u64>().read_unaligned() } {
            0x1_0004 => 4,
            0x1_0005 => 5,
            0x1_0008 => 3,
            _ => return None,
        };
        let mut copy = [0u64; 5];
        // SAFETY: as long as a question of its kind is.
        unsafe { std::ptr::copy_nonoverlapping(desc, copy.as_mut_ptr().cast(), 8 * words) };
        copy[1] = 0;
        // SAFETY: a context of the library's, a question it knows.
        Some(unsafe { (self.library.query)(&mut self.made, copy.as_mut_ptr().cast()) })
    }

    /// Records a picture. The textures, in the order the description has them, are at [`super::passes::Is::Read`], the last at
    /// [`super::passes::Is::Written`]; they are left so.
    ///
    /// # Safety
    /// `desc` is the engine's description of a picture; `list` is open and ours, and what is named stays until the card is through with it.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) unsafe fn record(&mut self, list: &ID3D12GraphicsCommandList7, desc: *const u8, textures: [Option<&ID3D12Resource>; OUT + 1], sharpness: f32) -> Result<(), String> {
        // SAFETY: by contract.
        unsafe { self.record_with_reset(list, desc, textures, sharpness, false) }
    }

    /// As [`Self::record`], additionally forcing a temporal history reset when `force_reset` is true
    /// (e.g. camera teleport / look-behind flip / wall-clock stall detected by `dlss.rs`).
    ///
    /// # Safety
    /// Same contract as [`Self::record`].
    pub(super) unsafe fn record_with_reset(
        &mut self,
        list: &ID3D12GraphicsCommandList7,
        desc: *const u8,
        textures: [Option<&ID3D12Resource>; OUT + 1],
        sharpness: f32,
        force_reset: bool,
    ) -> Result<(), String> {
        // SAFETY: by contract.
        let mut picture = unsafe { desc.cast::<Picture>().read_unaligned() };
        picture.header.next = std::ptr::null_mut();
        picture.list = list.as_raw();
        for (n, (named, texture)) in picture.textures.iter_mut().zip(textures).enumerate() {
            *named = texture.map_or(NONE, |t| describe(t, if n == OUT { WRITTEN } else { READ }));
        }
        let clean_sharp = sanitize_sharpness(sharpness);
        (picture.sharpen, picture.sharpness) = (u8::from(clean_sharp > 0.0), clean_sharp);
        let raw_ms = picture.milliseconds;
        let stall_reset = raw_ms.is_finite() && raw_ms > STALL_RESET_MS;
        picture.jitter = sanitize_jitter(picture.jitter);
        picture.vectors = sanitize_mv_scale(picture.vectors);
        picture.milliseconds = sanitize_frame_ms(raw_ms);
        picture.pre_exposure = pre_exposure_override().unwrap_or_else(|| sanitize_pre_exposure(picture.pre_exposure));
        picture.planes = sanitize_camera_planes(picture.planes, self.far_plane);
        picture.meters = sanitize_meters(picture.meters);
        let raw_fov = picture.fov;
        let fov_valid = raw_fov.is_finite() && raw_fov > 0.0 && raw_fov < std::f32::consts::PI;
        picture.fov = sanitize_fov(raw_fov);
        let fov_jump = fov_valid && should_reset_for_fov_jump(self.last_fov, picture.fov);
        if force_reset || self.missed || fov_jump || stall_reset {
            picture.reset = 1;
        }
        // SAFETY: by contract.
        let said = unsafe { (self.library.dispatch)(&mut self.made, &picture.header) };
        self.missed = said != 0;
        if said == 0 {
            self.last_fov = fov_valid.then_some(picture.fov);
        }
        match said {
            0 => Ok(()),
            said => Err(format!("the library refuses a picture ({said})")),
        }
    }
}

/// The library's number for a format (0: it has none).
fn number(format: DXGI_FORMAT) -> u32 {
    match format {
        DXGI_FORMAT_R32G32B32A32_TYPELESS => 1,
        DXGI_FORMAT_R32G32B32A32_UINT => 2,
        DXGI_FORMAT_R32G32B32A32_FLOAT => 3,
        DXGI_FORMAT_R16G16B16A16_FLOAT => 4,
        DXGI_FORMAT_R32G32_FLOAT => 6,
        DXGI_FORMAT_X32_TYPELESS_G8X24_UINT | DXGI_FORMAT_X24_TYPELESS_G8_UINT | DXGI_FORMAT_R8_UINT => 7,
        DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_D24_UNORM_S8_UINT | DXGI_FORMAT_R24_UNORM_X8_TYPELESS | DXGI_FORMAT_R32_UINT => 8,
        DXGI_FORMAT_R8G8B8A8_TYPELESS => 9,
        DXGI_FORMAT_R8G8B8A8_UNORM => 10,
        DXGI_FORMAT_R8G8B8A8_SNORM => 11,
        DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => 12,
        DXGI_FORMAT_B8G8R8A8_TYPELESS => 13,
        DXGI_FORMAT_B8G8R8A8_UNORM => 14,
        DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => 15,
        DXGI_FORMAT_R11G11B10_FLOAT => 16,
        DXGI_FORMAT_R10G10B10A2_UNORM => 17,
        DXGI_FORMAT_R16G16_FLOAT => 18,
        DXGI_FORMAT_R16G16_UINT => 19,
        DXGI_FORMAT_R16_FLOAT => 21,
        DXGI_FORMAT_R16_UINT => 22,
        DXGI_FORMAT_D16_UNORM | DXGI_FORMAT_R16_UNORM => 23,
        DXGI_FORMAT_R16_SNORM => 24,
        DXGI_FORMAT_R8_UNORM | DXGI_FORMAT_A8_UNORM => 25,
        DXGI_FORMAT_R8G8_UNORM => 26,
        DXGI_FORMAT_R8G8_UINT => 27,
        DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_D32_FLOAT_S8X24_UINT | DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS | DXGI_FORMAT_D32_FLOAT | DXGI_FORMAT_R32_FLOAT => 28,
        DXGI_FORMAT_R9G9B9E5_SHAREDEXP => 29,
        DXGI_FORMAT_R16G16B16A16_TYPELESS => 30,
        DXGI_FORMAT_R32G32_TYPELESS => 31,
        DXGI_FORMAT_R10G10B10A2_TYPELESS => 32,
        DXGI_FORMAT_R16G16_TYPELESS => 33,
        DXGI_FORMAT_R16_TYPELESS => 34,
        DXGI_FORMAT_R8_TYPELESS => 35,
        DXGI_FORMAT_R8G8_TYPELESS => 36,
        DXGI_FORMAT_R32_TYPELESS => 37,
        DXGI_FORMAT_R8_SNORM => 39,
        _ => 0,
    }
}

/// A texture as the library has it described.
fn describe(texture: &ID3D12Resource, state: u32) -> Named {
    // SAFETY: a plain query.
    let desc = unsafe { texture.GetDesc() };
    let allow_ds = desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
    let depth = match desc.Format {
        DXGI_FORMAT_D16_UNORM | DXGI_FORMAT_D32_FLOAT => 1 << 2,
        DXGI_FORMAT_D24_UNORM_S8_UINT | DXGI_FORMAT_D32_FLOAT_S8X24_UINT => 1 << 2 | 1 << 5,
        DXGI_FORMAT_R16_TYPELESS | DXGI_FORMAT_R32_TYPELESS if allow_ds => 1 << 2,
        DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_R32G8X24_TYPELESS if allow_ds => 1 << 2 | 1 << 5,
        _ => 0,
    };
    let kind = match (desc.Dimension, desc.DepthOrArraySize) {
        (D3D12_RESOURCE_DIMENSION_TEXTURE1D, _) => 1,
        (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 6) => 3,
        (D3D12_RESOURCE_DIMENSION_TEXTURE2D, _) => 2,
        (D3D12_RESOURCE_DIMENSION_TEXTURE3D, _) => 4,
        _ => 0,
    };
    Named {
        resource: texture.as_raw(),
        kind,
        format: number(desc.Format),
        width: desc.Width as u32,
        height: desc.Height,
        depth: desc.DepthOrArraySize.into(),
        levels: desc.MipLevels.into(),
        flags: 0,
        usage: depth | if desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS) { 1 << 1 } else { 0 },
        state,
    }
}

/// `shaders/fsr_clean.hlsl`: replaces NaN, +/-Inf, and negative HDR channels with `0.0` before FSR upscaling.
const CLEAN_COLOR_DXIL: &[u8] = include_bytes!("../../shaders/fsr_clean.dxil");
/// `shaders/fsr_clean_reactive.hlsl`: fused HDR color sanitizer + zero-extra-dispatch `R8_UNORM` FSR reactive mask
/// (water surface/depth, glass layer, isolated specular sparks, and scrubbed NaN/Inf).
const CLEAN_REACTIVE_DXIL: &[u8] = include_bytes!("../../shaders/fsr_clean_reactive.dxil");

/// RAGE compute hashes & table slots matching `rr/water.rs` and `rr/glass.rs` (zero GPU copies, read-only SRV refs).
const WATER_BEGUN: [u64; 2] = [0x0494_59e0_c78e_0d50, 0x1127_6d0c_8bbe_180a];
const WATER_SURFACE: u32 = 9;
const WATER_DEPTH: u32 = 3;
const WATER_FRAME: u32 = 129;
const WATER_ROUGHER: u64 = 0x264;
const GLASS_RESOLVED: u64 = 0x1069_ceb5_74bc_92ca;
const GLASS_LAYER: (u8, u32) = (0, 117);
/// Tight 1-frame freshness window (matching `rr/skin.rs`): handles 7-thread parallel recording overlap
/// while auto-clearing within 1 frame when entering interiors, cutscenes, or `NoRT-60fps`.
const REACTIVE_FRESH: u64 = 1;

const REACTIVE_FLAG_WATER: u32 = 1 << 0;
const REACTIVE_FLAG_GLASS: u32 = 1 << 1;
const REACTIVE_FLAG_SPARK: u32 = 1 << 2;
const REACTIVE_FLAG_DEPTH_INVERTED: u32 = 1 << 3;

/// Parses `DARNER_FSR_CLEAN_COLOR` (default ON; `"0"`, `"off"`, `"false"` disable).
fn parse_clean_color_flag(raw: Option<&str>) -> bool {
    match raw.map(str::trim) {
        Some(v) if v == "0" || v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("false") => false,
        _ => true,
    }
}

/// Whether `DARNER_FSR_CLEAN_COLOR` is enabled (cached once at startup; default ON).
fn clean_color_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let on = parse_clean_color_flag(std::env::var("DARNER_FSR_CLEAN_COLOR").ok().as_deref());
        if !on {
            tracing::info!("FSR: HDR color NaN/Inf/negative sanitizer disabled (DARNER_FSR_CLEAN_COLOR=0)");
        }
        on
    })
}

/// Parses `DARNER_FSR_WATER_REACTIVE` (default ON; `"0"`, `"off"`, `"false"`, `"no"` disable).
fn parse_water_reactive_flag(raw: Option<&str>) -> bool {
    match raw.map(str::trim) {
        Some(v) if v == "0" || v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("no") => false,
        _ => true,
    }
}

/// Whether `DARNER_FSR_WATER_REACTIVE` is enabled (cached once at startup; default ON).
fn water_reactive_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let on = parse_water_reactive_flag(std::env::var("DARNER_FSR_WATER_REACTIVE").ok().as_deref());
        if !on {
            tracing::info!("FSR: fused water/glass/spark reactive mask disabled (DARNER_FSR_WATER_REACTIVE=0)");
        }
        on
    })
}

/// Parses `DARNER_FSR_REACTIVE_STRENGTH` multiplier (default `1.0`, clamped `0.0..=1.5`).
fn parse_reactive_strength(raw: Option<&str>) -> f32 {
    match raw.and_then(|v| v.trim().parse::<f32>().ok()) {
        Some(v) if v.is_finite() => v.clamp(0.0, 1.5),
        _ => 1.0,
    }
}

fn reactive_strength() -> f32 {
    static STRENGTH: OnceLock<f32> = OnceLock::new();
    *STRENGTH.get_or_init(|| {
        let s = parse_reactive_strength(std::env::var("DARNER_FSR_REACTIVE_STRENGTH").ok().as_deref());
        if (s - 1.0).abs() > 1e-4 {
            tracing::info!("FSR: fused reactive mask strength override = {s:.2} (DARNER_FSR_REACTIVE_STRENGTH)");
        }
        s
    })
}

/// Fast-path gate for `recorder.rs` compute dispatches: one relaxed atomic load, zero mutex contention,
/// auto-bypassed when only FSR `4.1.2` (`consumes_reactive == false`) is active, and never enables
/// NVIDIA Ray Reconstruction (`rr::on()`).
#[inline]
pub(super) fn wants_reactive_capture() -> bool {
    REACTIVE_CONTEXTS.load(Relaxed) != 0 && clean_color_enabled() && water_reactive_enabled() && reactive_strength() > 0.0
}

fn wants_reactive_mask() -> bool {
    clean_color_enabled() && water_reactive_enabled() && reactive_strength() > 0.0
}

struct WaterCapture {
    frame: u64,
    surface: Weak<Tex>,
    depth: Weak<Tex>,
    rougher: f32,
}

struct GlassCapture {
    frame: u64,
    layer: Weak<Tex>,
}

#[derive(Default)]
struct ReactiveTold {
    water: Option<WaterCapture>,
    glass: Option<GlassCapture>,
}

static REACTIVE_TOLD: Mutex<ReactiveTold> = Mutex::new(ReactiveTold { water: None, glass: None });

impl Recorder {
    /// Captures RAGE's live water surface/depth or glass layer `Weak<Tex>` on compute dispatches
    /// for zero-copy FSR reactive mask generation, without touching `rr::on()`.
    ///
    /// # Safety
    /// Same contract as [`Recorder::tell_of_rays`], called immediately after a compute dispatch.
    pub(super) unsafe fn tell_of_fsr_reactive(&mut self, pipe: Pipe) {
        let Some(hash) = self.hashes()[0].filter(|h| *h == GLASS_RESOLVED || WATER_BEGUN.contains(h)) else {
            return;
        };
        let r = self.shared();
        let frame = r.space.frames();
        // SAFETY: the caller's.
        unsafe {
            let mut seen = |slot: u8, entry: u32| match self.says(pipe, slot, entry) {
                Some(Says::Shader { resource, .. } | Says::Unordered { resource, .. }) => r.textures.get(resource.object).map(|t| Arc::downgrade(&t)),
                _ => None,
            };
            if hash == GLASS_RESOLVED {
                if let Some(layer) = seen(GLASS_LAYER.0, GLASS_LAYER.1) {
                    REACTIVE_TOLD.lock().unwrap_or_else(|e| e.into_inner()).glass = Some(GlassCapture { frame, layer });
                }
                return;
            }
            let (Some(surface), Some(depth)) = (seen(1, WATER_SURFACE), seen(1, WATER_DEPTH)) else {
                return;
            };
            let mut rougher_bytes = [0u8; 4];
            let rougher = match self.says(pipe, 0, WATER_FRAME) {
                Some(Says::Constant { address, size: bytes })
                    if u64::from(bytes) >= WATER_ROUGHER + 4
                        && r.space.read(r.space.title_address(address) + WATER_ROUGHER, rougher_bytes.as_mut_ptr(), 4) =>
                {
                    let v = f32::from_le_bytes(rougher_bytes);
                    if v.is_finite() { v } else { 0.0 }
                }
                _ => 0.0,
            };
            REACTIVE_TOLD.lock().unwrap_or_else(|e| e.into_inner()).water = Some(WaterCapture { frame, surface, depth, rougher });
        }
    }
}

/// Validated render-resolution water & glass references captured on the current frame (`<= REACTIVE_FRESH`).
#[derive(Default)]
pub(super) struct ReactiveInputs {
    pub(super) water: Option<(Arc<Tex>, Arc<Tex>, f32)>,
    pub(super) glass: Option<Arc<Tex>>,
}

impl ReactiveInputs {
    pub(super) fn textures(&self) -> impl Iterator<Item = &Arc<Tex>> {
        self.water.iter().flat_map(|(s, d, _)| [s, d]).chain(self.glass.iter())
    }
}

fn tex_size(t: &Tex) -> [u32; 2] {
    [t.title.width as u32, t.title.height]
}

fn look_reactive_inputs(told: &ReactiveTold, render: [u32; 2], now: u64) -> ReactiveInputs {
    let water = told
        .water
        .as_ref()
        .filter(|w| now.abs_diff(w.frame) <= REACTIVE_FRESH)
        .and_then(|w| Some((w.surface.upgrade()?, w.depth.upgrade()?, w.rougher)))
        .filter(|(surface, depth, _)| {
            tex_size(surface) == render
                && tex_size(depth) == render
                && surface.view_format(28, false, 0) == Some(28)
                && depth.view_format(41, false, 0) == Some(41)
        });
    let glass = told
        .glass
        .as_ref()
        .filter(|g| now.abs_diff(g.frame) <= REACTIVE_FRESH)
        .and_then(|g| g.layer.upgrade())
        .filter(|layer| tex_size(layer) == render && layer.view_format(17, false, 0) == Some(17));
    ReactiveInputs { water, glass }
}

/// Resolves fresh (`<= REACTIVE_FRESH`) render-res water & glass textures for the current FSR frame.
pub(super) fn find_reactive_inputs(render: [u32; 2], now: u64) -> ReactiveInputs {
    if !wants_reactive_mask() {
        return ReactiveInputs::default();
    }
    let told = REACTIVE_TOLD.lock().unwrap_or_else(|e| e.into_inner());
    look_reactive_inputs(&told, render, now)
}

/// Only floating-point HDR color targets can carry NaN, +/-Inf, or negative radiance values.
fn is_float_color_format(format: DXGI_FORMAT) -> bool {
    matches!(
        format,
        DXGI_FORMAT_R16G16B16A16_FLOAT
            | DXGI_FORMAT_R16G16B16A16_TYPELESS
            | DXGI_FORMAT_R11G11B10_FLOAT
            | DXGI_FORMAT_R32G32B32A32_FLOAT
            | DXGI_FORMAT_R32G32B32A32_TYPELESS
    )
}

/// Outputs of the single-dispatch pre-FSR compute pass, positioned at [`Is::Read`].
pub(super) struct CleanOutput {
    pub(super) color: ID3D12Resource,
    pub(super) reactive: Option<ID3D12Resource>,
    pub(super) has_water: bool,
    pub(super) has_glass: bool,
}

impl CleanOutput {
    pub(super) fn reactive_tag(&self) -> &'static str {
        if self.reactive.is_none() {
            return "off";
        }
        match (self.has_water, self.has_glass) {
            (true, true) => "water+glass+spark",
            (true, false) => "water+spark",
            (false, true) => "glass+spark",
            (false, false) => "spark",
        }
    }
}

/// Inputs for fused reactive-mask generation (all textures already positioned at [`Is::Read`]).
pub(super) struct ReactiveParams<'a> {
    pub(super) depth: Option<(&'a ID3D12Resource, DXGI_FORMAT)>,
    pub(super) water_surface: Option<&'a ID3D12Resource>,
    pub(super) water_depth: Option<&'a ID3D12Resource>,
    pub(super) water_rough_bias: f32,
    pub(super) glass_layer: Option<&'a ID3D12Resource>,
    pub(super) depth_inverted: bool,
    pub(super) engine_has_mask: bool,
}

#[derive(Default)]
struct CleanState {
    device: usize,
    pass: Option<Pass>,
    reactive_pass: Option<Pass>,
    made: Option<([u32; 2], ID3D12Resource)>,
    reactive_made: Option<([u32; 2], ID3D12Resource)>,
    /// 1x1 `R32G32_UINT` zero dummy bound to `t4` (`Texture2D<uint2>`) when glass is absent so
    /// D3D12 Debug Layer never sees an `R32_FLOAT` null SRV bound to a `uint2` register.
    dummy_u32x2: Option<ID3D12Resource>,
    left: Vec<(Instant, ID3D12Resource)>,
    broken: bool,
    reactive_broken: bool,
    said: bool,
    said_reactive: bool,
    said_water: bool,
    said_glass: bool,
}

// SAFETY: D3D12 objects are free-threaded; all mutations are serialized under `CLEAN`.
unsafe impl Send for CleanState {}

static CLEAN: Mutex<Option<CleanState>> = Mutex::new(None);

/// Runs the lightweight `fsr_clean` compute pass on HDR `color` (already at [`Is::Read`]) and
/// returns a sanitized `R16G16B16A16_FLOAT` texture positioned at [`Is::Read`] for FSR upscaling.
#[cfg(test)]
fn clean_color_with(device: &ID3D12Device, list: &ID3D12GraphicsCommandList7, color: &ID3D12Resource, render: [u32; 2], enabled: bool) -> Option<ID3D12Resource> {
    let params = ReactiveParams {
        depth: None,
        water_surface: None,
        water_depth: None,
        water_rough_bias: 0.0,
        glass_layer: None,
        depth_inverted: true,
        engine_has_mask: true,
    };
    clean_and_reactive_with(device, list, color, render, &params, enabled, false, 1.0).map(|o| o.color)
}

/// Runs the single-dispatch pre-FSR compute pass on HDR `color` (already at [`Is::Read`]):
/// - When `DARNER_FSR_WATER_REACTIVE=1` (default) and `engine_has_mask == false`, runs fused
///   `fsr_clean_reactive.dxil` writing sanitized color (`u0`) AND `R8_UNORM` FSR reactive mask (`u1`)
///   in one 8×8 dispatch (0 extra dispatches, 0 extra copies).
/// - When disabled or `engine_has_mask == true`, runs stock 1-SRV/1-UAV `fsr_clean.dxil` (0 extra VRAM/bandwidth).
/// The caller must transition returned `color` and optional `reactive` from [`Is::Read`] back to [`Is::Home`] after FSR.
pub(super) fn clean_and_reactive(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList7,
    color: &ID3D12Resource,
    render: [u32; 2],
    params: &ReactiveParams<'_>,
) -> Option<CleanOutput> {
    clean_and_reactive_with(
        device,
        list,
        color,
        render,
        params,
        clean_color_enabled(),
        water_reactive_enabled(),
        reactive_strength(),
    )
}

#[allow(clippy::too_many_arguments)]
fn clean_and_reactive_with(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList7,
    color: &ID3D12Resource,
    render: [u32; 2],
    params: &ReactiveParams<'_>,
    clean_on: bool,
    reactive_on: bool,
    strength: f32,
) -> Option<CleanOutput> {
    if !clean_on || render[0] == 0 || render[1] == 0 {
        return None;
    }
    // SAFETY: plain descriptor query on a live texture.
    let desc = unsafe { color.GetDesc() };
    if !is_float_color_format(desc.Format) || desc.Width < u64::from(render[0]) || desc.Height < render[1] {
        return None;
    }
    let src_format = plain_format(desc.Format);
    let device_key = device.as_raw() as usize;
    let mut guard = CLEAN.lock().unwrap_or_else(|e| e.into_inner());
    let state = guard.get_or_insert_default();
    if state.device != device_key {
        *state = CleanState { device: device_key, ..CleanState::default() };
    }
    if state.broken {
        return None;
    }
    state.left.retain(|(since, _)| since.elapsed() < Duration::from_secs(5));
    if state.made.as_ref().is_some_and(|(size, _)| *size != render) {
        if let Some((_, old)) = state.made.take() {
            state.left.push((Instant::now(), old));
        }
        if let Some((_, old)) = state.reactive_made.take() {
            state.left.push((Instant::now(), old));
        }
    }
    if state.made.is_none() {
        match pass_texture(device, render, DXGI_FORMAT_R16G16B16A16_FLOAT) {
            Ok(tex) => state.made = Some((render, tex)),
            Err(why) => {
                state.broken = true;
                tracing::warn!("FSR: HDR color sanitizer disabled (texture): {why}");
                return None;
            }
        }
    }

    let want_reactive = reactive_on && !params.engine_has_mask && strength > 0.0 && !state.reactive_broken;
    if want_reactive {
        if state.reactive_made.is_none() {
            match pass_texture(device, render, DXGI_FORMAT_R8_UNORM) {
                Ok(tex) => state.reactive_made = Some((render, tex)),
                Err(why) => {
                    state.reactive_broken = true;
                    tracing::warn!("FSR: fused reactive mask disabled (texture): {why}");
                }
            }
        }
        if !state.reactive_broken && state.dummy_u32x2.is_none() {
            match pass_texture(device, [1, 1], DXGI_FORMAT_R32G32_UINT) {
                Ok(tex) => state.dummy_u32x2 = Some(tex),
                Err(why) => {
                    state.reactive_broken = true;
                    tracing::warn!("FSR: fused reactive mask disabled (dummy): {why}");
                }
            }
        }
        if !state.reactive_broken && state.reactive_pass.is_none() {
            match Pass::new(device, CLEAN_REACTIVE_DXIL, 5, 5, 2) {
                Ok(pass) => state.reactive_pass = Some(pass),
                Err(why) => {
                    state.reactive_broken = true;
                    tracing::warn!("FSR: fused reactive mask disabled (pipeline): {why}");
                }
            }
        }
    }

    if want_reactive && !state.reactive_broken {
        if let (Some(pass), Some((_, target)), Some((_, reactive_target)), Some(dummy)) =
            (&mut state.reactive_pass, &state.made, &state.reactive_made, &state.dummy_u32x2)
        {
            let has_water = params.depth.is_some() && params.water_surface.is_some() && params.water_depth.is_some();
            let has_glass = params.depth.is_some() && params.glass_layer.is_some();
            let mut flags = REACTIVE_FLAG_SPARK;
            if has_water {
                flags |= REACTIVE_FLAG_WATER;
            }
            if has_glass {
                flags |= REACTIVE_FLAG_GLASS;
            }
            if params.depth_inverted {
                flags |= REACTIVE_FLAG_DEPTH_INVERTED;
            }
            let glass_srv = if has_glass {
                params.glass_layer.map(|g| (g, DXGI_FORMAT_R32G32_UINT))
            } else {
                turn(list, dummy, Is::Home, Is::Read);
                Some((dummy, DXGI_FORMAT_R32G32_UINT))
            };
            turn(list, target, Is::Home, Is::Written);
            turn(list, reactive_target, Is::Home, Is::Written);
            let reads = [
                Some((color, src_format)),
                if has_water || has_glass { params.depth } else { None },
                if has_water { params.water_surface.map(|w| (w, DXGI_FORMAT_R8G8B8A8_UNORM)) } else { None },
                if has_water { params.water_depth.map(|d| (d, DXGI_FORMAT_R32_FLOAT)) } else { None },
                glass_srv,
            ];
            let writes = [(target, DXGI_FORMAT_R16G16B16A16_FLOAT), (reactive_target, DXGI_FORMAT_R8_UNORM)];
            let rough_bias = if params.water_rough_bias.is_finite() { params.water_rough_bias } else { 0.0 };
            let constants = [render[0], render[1], flags, rough_bias.to_bits(), strength.clamp(0.0, 1.5).to_bits()];
            pass.run(device, list, &constants, &reads, &writes, render.map(|s| s.div_ceil(8)));
            turn(list, target, Is::Written, Is::Read);
            turn(list, reactive_target, Is::Written, Is::Read);
            if !has_glass {
                turn(list, dummy, Is::Read, Is::Home);
            }
            if !state.said_reactive {
                state.said_reactive = true;
                tracing::info!(
                    "FSR: fused HDR clean + reactive mask active ({}x{}, src {:?}, strength {:.2}; DARNER_FSR_WATER_REACTIVE=0 disables)",
                    render[0],
                    render[1],
                    src_format,
                    strength
                );
            }
            if has_water && !state.said_water {
                state.said_water = true;
                tracing::info!("FSR: fused reactive mask locked onto live RAGE water surface+depth ({}x{}, rough_bias {:.3})", render[0], render[1], rough_bias);
            }
            if has_glass && !state.said_glass {
                state.said_glass = true;
                tracing::info!("FSR: fused reactive mask locked onto live RAGE glass layer ({}x{})", render[0], render[1]);
            }
            return Some(CleanOutput {
                color: target.clone(),
                reactive: Some(reactive_target.clone()),
                has_water,
                has_glass,
            });
        }
    }

    if state.pass.is_none() {
        match Pass::new(device, CLEAN_COLOR_DXIL, 2, 1, 1) {
            Ok(pass) => state.pass = Some(pass),
            Err(why) => {
                state.broken = true;
                tracing::warn!("FSR: HDR color sanitizer disabled (pipeline): {why}");
                return None;
            }
        }
    }
    let (Some(pass), Some((_, target))) = (&mut state.pass, &state.made) else { return None };
    turn(list, target, Is::Home, Is::Written);
    pass.run(
        device,
        list,
        &[render[0], render[1]],
        &[Some((color, src_format))],
        &[(target, DXGI_FORMAT_R16G16B16A16_FLOAT)],
        render.map(|s| s.div_ceil(8)),
    );
    turn(list, target, Is::Written, Is::Read);
    if !state.said {
        state.said = true;
        tracing::info!("FSR: HDR color NaN/Inf/negative sanitizer active ({}x{}, src {:?}; DARNER_FSR_CLEAN_COLOR=0 disables)", render[0], render[1], src_format);
    }
    Some(CleanOutput {
        color: target.clone(),
        reactive: None,
        has_water: false,
        has_glass: false,
    })
}

#[cfg(test)]
#[path = "fsr_tests.rs"]
mod tests;
