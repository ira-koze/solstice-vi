//! **Solstice VI — Add-On Car Spawner & Visual Vehicle Photo Showroom**.
//!
//! 1. Exact RAGE `1.0.2.1` MurmurHash3 x64-128 (seed 0, low 64 bits) vehicle model key hasher
//!    (`vehicle_model_key`), verified bit-for-bit against every stock entry in `trainer::vehicles`.
//! 2. Multi-source automatic add-on / modded vehicle discovery:
//!    - `<mods>/addon_vehicles.txt` (user-editable + auto-saved when spawning custom model names)
//!    - `<mods>/vicerpf/mods.json` (`vicerpf v0.17.0+` true add-on cars `mods[].cars[].{name, shown}`)
//!    - `<mods>/override/` & `<mods>/addons/` recursive scan for `*.yft` (ignoring `*_hi.yft`) and
//!      `*vehicles*.meta` (`<modelName>...</modelName>`)
//!    - `<mods>/opensix-lite.txt` optional `# vehicle: model | Display Name | Class` annotations
//! 3. Native Windows WIC (`IWICImagingFactory`) thumbnail loader (`mods/vehicle_thumbs/<model>.{png,jpg,jpeg,bmp,webp}`)
//!    with bounded in-memory BGRA cache + 1-click live in-game car photo capture (`snap_live_thumb`).

use std::collections::{HashMap, HashSet};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICBitmapSource, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom,
    WICDecodeMetadataCacheOnLoad,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::core::PCWSTR;

/// Maximum thumbnail dimensions stored in memory for the Showroom Preview Card.
pub const THUMB_MAX_W: u32 = 320;
pub const THUMB_MAX_H: u32 = 180;
const MAX_CACHED_THUMBS: usize = 64;
const MAX_SCAN_DEPTH: usize = 4;

/// Where a discovered add-on vehicle entry came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddonSource {
    /// Listed in `mods/addon_vehicles.txt` (manual or saved via custom spawn input).
    ManualList,
    /// True add-on car registered by `vicerpf` in `mods/vicerpf/mods.json` (`mods[].cars[]`).
    ViceRpf,
    /// Auto-discovered `*.yft` inside `mods/override/` or `mods/addons/`.
    OverrideYft,
    /// Auto-discovered `<modelName>` inside a `vehicles.meta` under `mods/`.
    MetaXml,
    /// Annotated inside `mods/opensix-lite.txt`.
    OpenSixManifest,
}

impl AddonSource {
    pub fn tag(self) -> &'static str {
        match self {
            Self::ManualList => "ADD-ON",
            Self::ViceRpf => "VICERPF",
            Self::OverrideYft => "YFT",
            Self::MetaXml => "META",
            Self::OpenSixManifest => "OPENSIX",
        }
    }
}

/// One discovered modded / add-on vehicle ready to spawn by MurmurHash3-64 model key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddonVehicle {
    pub model: String,
    pub display: String,
    pub class: String,
    pub key: u64,
    pub source: AddonSource,
    pub thumb_hint: Option<String>,
}

/// Decoded straight-alpha BGRA vehicle thumbnail ready for `dfont::Canvas::image_rect`.
#[derive(Clone, Debug)]
pub struct Thumb {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// Exact RAGE `1.0.2.1` vehicle model key: MurmurHash3 x64 128-bit (seed `0`) of the ASCII
/// lower-cased model name, returning the low 64-bit half (`h1`).
pub fn vehicle_model_key(model: &str) -> u64 {
    let lower: Vec<u8> = model.trim().bytes().map(|b| b.to_ascii_lowercase()).collect();
    murmur3_x64_128_lo(&lower, 0)
}

/// MurmurHash3 x64 128-bit (`seed`), returning the low 64-bit word (`h1`).
pub fn murmur3_x64_128_lo(data: &[u8], seed: u64) -> u64 {
    const C1: u64 = 0x87c3_7b91_1142_53d5;
    const C2: u64 = 0x4cf5_ad43_2745_937f;

    let mut h1 = seed;
    let mut h2 = seed;
    let nblocks = data.len() / 16;

    for i in 0..nblocks {
        let base = i * 16;
        let mut k1 = u64::from_le_bytes(data[base..base + 8].try_into().unwrap());
        let mut k2 = u64::from_le_bytes(data[base + 8..base + 16].try_into().unwrap());

        k1 = k1.wrapping_mul(C1).rotate_left(31).wrapping_mul(C2);
        h1 ^= k1;
        h1 = h1.rotate_left(27).wrapping_add(h2).wrapping_mul(5).wrapping_add(0x52dc_e729);

        k2 = k2.wrapping_mul(C2).rotate_left(33).wrapping_mul(C1);
        h2 ^= k2;
        h2 = h2.rotate_left(31).wrapping_add(h1).wrapping_mul(5).wrapping_add(0x3849_5ab5);
    }

    let tail = &data[nblocks * 16..];
    let mut k1: u64 = 0;
    let mut k2: u64 = 0;
    for (idx, &b) in tail.iter().enumerate() {
        if idx < 8 {
            k1 ^= u64::from(b) << (idx * 8);
        } else {
            k2 ^= u64::from(b) << ((idx - 8) * 8);
        }
    }
    if tail.len() > 8 {
        k2 = k2.wrapping_mul(C2).rotate_left(33).wrapping_mul(C1);
        h2 ^= k2;
    }
    if !tail.is_empty() {
        k1 = k1.wrapping_mul(C1).rotate_left(31).wrapping_mul(C2);
        h1 ^= k1;
    }

    let len = data.len() as u64;
    h1 ^= len;
    h2 ^= len;

    h1 = h1.wrapping_add(h2);
    h2 = h2.wrapping_add(h1);

    h1 = fmix64(h1);
    h2 = fmix64(h2);

    h1 = h1.wrapping_add(h2);
    h1
}

#[inline]
fn fmix64(mut k: u64) -> u64 {
    k ^= k >> 33;
    k = k.wrapping_mul(0xff51_afd7_ed55_8ccd);
    k ^= k >> 33;
    k = k.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    k ^= k >> 33;
    k
}

/// Validates a spawnable vehicle model identifier (`a-z`, `0-9`, `_`, `-`, length 1..=48).
pub fn sanitize_model_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() || trimmed.len() > 48 {
        return None;
    }
    if trimmed.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
        Some(trimmed)
    } else {
        None
    }
}

fn pretty_model_name(model: &str) -> String {
    model
        .split(['_', '-'])
        .filter(|p| !p.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Resolves `<darner-run>/mods` using the same precedence as `opensix_vfs` / `opensix_lite`.
pub fn mods_dir() -> Option<PathBuf> {
    std::env::var_os("DARNER_MODS_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("DARNER_DATA_DIR")
                .filter(|v| !v.is_empty())
                .and_then(|d| PathBuf::from(d).parent().map(|p| p.join("mods")))
        })
        .or_else(|| {
            let exe = std::env::current_exe().ok()?;
            let dir = exe.parent()?;
            if dir.file_name().is_some_and(|n| n.eq_ignore_ascii_case("native")) {
                dir.parent().map(|p| p.join("mods"))
            } else {
                Some(dir.join("mods"))
            }
        })
}

pub fn thumbs_dir() -> Option<PathBuf> {
    Some(mods_dir()?.join("vehicle_thumbs"))
}

fn addon_list_path() -> Option<PathBuf> {
    Some(mods_dir()?.join("addon_vehicles.txt"))
}

/// Parses `addon_vehicles.txt` (`model | Display Name | Class | optional_thumb_file`).
pub fn parse_addon_list(text: &str) -> Vec<AddonVehicle> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for line in text.lines() {
        let trimmed = line.trim().trim_start_matches('\u{FEFF}');
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') || trimmed.starts_with("//") {
            continue;
        }
        let parts: Vec<&str> = trimmed.split('|').map(str::trim).collect();
        let Some(model) = parts.first().and_then(|s| sanitize_model_name(s)) else {
            continue;
        };
        if !seen.insert(model.clone()) {
            continue;
        }
        let display = parts
            .get(1)
            .filter(|s| !s.is_empty())
            .map(|s| (*s).to_owned())
            .unwrap_or_else(|| pretty_model_name(&model));
        let class = parts
            .get(2)
            .filter(|s| !s.is_empty())
            .map(|s| (*s).to_owned())
            .unwrap_or_else(|| "Add-On".to_owned());
        let thumb_hint = parts.get(3).filter(|s| !s.is_empty()).map(|s| (*s).to_owned());
        let key = vehicle_model_key(&model);
        out.push(AddonVehicle { model, display, class, key, source: AddonSource::ManualList, thumb_hint });
    }
    out
}

/// Parses `<modelName>...</modelName>` tags out of a RAGE `vehicles.meta` XML document.
pub fn parse_vehicles_meta_models(xml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(open_idx) = rest.find("<modelName>") {
        let after = &rest[open_idx + "<modelName>".len()..];
        let Some(close_idx) = after.find("</modelName>") else {
            break;
        };
        if let Some(model) = sanitize_model_name(&after[..close_idx]) {
            out.push(model);
        }
        rest = &after[close_idx + "</modelName>".len()..];
    }
    out
}

fn scan_dir_for_addons(dir: &Path, depth: usize, out: &mut Vec<AddonVehicle>, seen: &mut HashSet<String>) {
    if depth > MAX_SCAN_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if path.is_dir() {
            if name_str.eq_ignore_ascii_case("_disabled") || name_str.eq_ignore_ascii_case("vehicle_thumbs") {
                continue;
            }
            scan_dir_for_addons(&path, depth + 1, out, seen);
            continue;
        }
        let low = name_str.to_ascii_lowercase();
        if low.ends_with(".yft") {
            let stem = &low[..low.len() - 4];
            if stem.ends_with("_hi") || stem.ends_with("+hi") || stem.ends_with("_lod") {
                continue;
            }
            if let Some(model) = sanitize_model_name(stem)
                && seen.insert(model.clone())
            {
                out.push(AddonVehicle {
                    display: pretty_model_name(&model),
                    class: "Override YFT".to_owned(),
                    key: vehicle_model_key(&model),
                    model,
                    source: AddonSource::OverrideYft,
                    thumb_hint: None,
                });
            }
        } else if low.ends_with(".meta") && low.contains("vehicle") {
            if let Ok(xml) = std::fs::read_to_string(&path) {
                for model in parse_vehicles_meta_models(&xml) {
                    if seen.insert(model.clone()) {
                        out.push(AddonVehicle {
                            display: pretty_model_name(&model),
                            class: "Add-On Meta".to_owned(),
                            key: vehicle_model_key(&model),
                            model,
                            source: AddonSource::MetaXml,
                            thumb_hint: None,
                        });
                    }
                }
            }
        }
    }
}

/// Maximum size accepted for `<mods>/vicerpf/mods.json` (matches ViceHook's 16 MiB bound).
const MAX_VICERPF_MODS_JSON_BYTES: u64 = 16 << 20;
const MAX_SHOWN_NAME_CHARS: usize = 60;

/// Minimal zero-dependency RFC-8259 JSON value for parsing `<mods>/vicerpf/mods.json` safely.
enum JsonVal {
    Null,
    Bool,
    Number,
    Str(String),
    Arr(Vec<JsonVal>),
    Obj(Vec<(String, JsonVal)>),
}

impl JsonVal {
    fn as_arr(&self) -> Option<&[JsonVal]> {
        match self {
            Self::Arr(v) => Some(v),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s),
            _ => None,
        }
    }

    fn get(&self, key: &str) -> Option<&JsonVal> {
        let Self::Obj(fields) = self else {
            return None;
        };
        fields.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v)
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
}

impl<'a> JsonParser<'a> {
    fn new(text: &'a str) -> Self {
        let stripped = text.strip_prefix('\u{FEFF}').unwrap_or(text);
        Self { bytes: stripped.as_bytes(), pos: 0, depth: 0 }
    }

    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self) -> Option<JsonVal> {
        self.skip_ws();
        let b = self.peek()?;
        match b {
            b'{' => self.parse_object(),
            b'[' => self.parse_array(),
            b'"' => self.parse_string().map(JsonVal::Str),
            b't' => self.expect_lit(b"true").map(|()| JsonVal::Bool),
            b'f' => self.expect_lit(b"false").map(|()| JsonVal::Bool),
            b'n' => self.expect_lit(b"null").map(|()| JsonVal::Null),
            b'-' | b'0'..=b'9' => self.parse_number().map(|()| JsonVal::Number),
            _ => None,
        }
    }

    fn expect_lit(&mut self, lit: &[u8]) -> Option<()> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Some(())
        } else {
            None
        }
    }

    fn parse_number(&mut self) -> Option<()> {
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek()? {
            b'0' => self.pos += 1,
            b'1'..=b'9' => {
                while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                    self.pos += 1;
                }
            }
            _ => return None,
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !self.peek().is_some_and(|c| c.is_ascii_digit()) {
                return None;
            }
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !self.peek().is_some_and(|c| c.is_ascii_digit()) {
                return None;
            }
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        Some(())
    }

    fn parse_hex4(&mut self) -> Option<u16> {
        let slice = self.bytes.get(self.pos..self.pos + 4)?;
        let s = std::str::from_utf8(slice).ok()?;
        let val = u16::from_str_radix(s, 16).ok()?;
        self.pos += 4;
        Some(val)
    }

    fn parse_string(&mut self) -> Option<String> {
        if self.peek() != Some(b'"') {
            return None;
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Some(out);
            }
            if b < 0x20 {
                return None;
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = *self.bytes.get(self.pos)?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code)
                            && self.bytes.get(self.pos..self.pos + 2) == Some(b"\\u")
                        {
                            self.pos += 2;
                            let low = self.parse_hex4()?;
                            if (0xDC00..=0xDFFF).contains(&low) {
                                let cp = 0x1_0000 + (((u32::from(code) - 0xD800) << 10) | (u32::from(low) - 0xDC00));
                                out.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
                            } else {
                                out.push('\u{FFFD}');
                            }
                        } else {
                            out.push(char::from_u32(u32::from(code)).unwrap_or('\u{FFFD}'));
                        }
                    }
                    _ => return None,
                }
            } else {
                let start = self.pos;
                while self.pos < self.bytes.len()
                    && self.bytes[self.pos] != b'"'
                    && self.bytes[self.pos] != b'\\'
                    && self.bytes[self.pos] >= 0x20
                {
                    self.pos += 1;
                }
                out.push_str(std::str::from_utf8(&self.bytes[start..self.pos]).ok()?);
            }
        }
        None
    }

    fn parse_array(&mut self) -> Option<JsonVal> {
        if self.depth >= 64 {
            return None;
        }
        self.depth += 1;
        self.pos += 1; // '['
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            self.depth -= 1;
            return Some(JsonVal::Arr(items));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.peek()? {
                b',' => self.pos += 1,
                b']' => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Some(JsonVal::Arr(items));
                }
                _ => return None,
            }
        }
    }

    fn parse_object(&mut self) -> Option<JsonVal> {
        if self.depth >= 64 {
            return None;
        }
        self.depth += 1;
        self.pos += 1; // '{'
        let mut fields = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            self.depth -= 1;
            return Some(JsonVal::Obj(fields));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return None;
            }
            self.pos += 1;
            let val = self.parse_value()?;
            fields.push((key, val));
            self.skip_ws();
            match self.peek()? {
                b',' => self.pos += 1,
                b'}' => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Some(JsonVal::Obj(fields));
                }
                _ => return None,
            }
        }
    }
}

fn clean_shown_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control()) {
        return None;
    }
    let clipped: String = trimmed.chars().take(MAX_SHOWN_NAME_CHARS).collect();
    let clipped = clipped.trim_end();
    (!clipped.is_empty()).then(|| clipped.to_owned())
}

/// Parses `vicerpf v0.17.0+` `<mods>/vicerpf/mods.json` (`{"mods":[{"cars":[{"name","shown"}]}]}`).
/// Follows ViceHook's exact load-order priority (later mods overwrite earlier display names for the
/// same model without duplicating entries) and returns an empty list cleanly on malformed JSON.
pub fn parse_vicerpf_mods_json(json: &str) -> Vec<AddonVehicle> {
    let mut parser = JsonParser::new(json);
    let Some(root) = parser.parse_value() else {
        return Vec::new();
    };
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Vec::new();
    }
    let Some(mods) = root.get("mods").and_then(JsonVal::as_arr) else {
        return Vec::new();
    };
    let mut out: Vec<AddonVehicle> = Vec::new();
    let mut index_by_model: HashMap<String, usize> = HashMap::new();
    for mod_entry in mods {
        let Some(cars) = mod_entry.get("cars").and_then(JsonVal::as_arr) else {
            continue;
        };
        for car in cars {
            let Some(raw_name) = car.get("name").and_then(JsonVal::as_str) else {
                continue;
            };
            let Some(model) = sanitize_model_name(raw_name) else {
                continue;
            };
            let display = car
                .get("shown")
                .and_then(JsonVal::as_str)
                .and_then(clean_shown_name)
                .unwrap_or_else(|| pretty_model_name(&model));
            let key = vehicle_model_key(&model);
            if let Some(&existing_idx) = index_by_model.get(&model) {
                out[existing_idx].display = display;
            } else {
                let idx = out.len();
                index_by_model.insert(model.clone(), idx);
                out.push(AddonVehicle {
                    model,
                    display,
                    class: "Add-On".to_owned(),
                    key,
                    source: AddonSource::ViceRpf,
                    thumb_hint: None,
                });
            }
        }
    }
    out
}

fn scan_vicerpf_mods_json(mods: &Path, out: &mut Vec<AddonVehicle>, seen: &mut HashSet<String>) {
    let path = mods.join("vicerpf").join("mods.json");
    let Ok(meta) = std::fs::metadata(&path) else {
        return;
    };
    if !meta.is_file() || meta.len() > MAX_VICERPF_MODS_JSON_BYTES {
        return;
    }
    let Ok(text) = std::fs::read_to_string(&path) else {
        return;
    };
    for item in parse_vicerpf_mods_json(&text) {
        if seen.insert(item.model.clone()) {
            out.push(item);
        }
    }
}

fn scan_opensix_annotations(mods: &Path, out: &mut Vec<AddonVehicle>, seen: &mut HashSet<String>) {
    for candidate in [mods.join("opensix-lite.txt"), mods.join("opensix").join("opensix-lite.txt")] {
        let Ok(text) = std::fs::read_to_string(&candidate) else {
            continue;
        };
        for line in text.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("# vehicle:").or_else(|| trimmed.strip_prefix("#vehicle:")) {
                for item in parse_addon_list(rest) {
                    if seen.insert(item.model.clone()) {
                        out.push(AddonVehicle { source: AddonSource::OpenSixManifest, ..item });
                    }
                }
            }
        }
    }
}

/// Discovers all modded / add-on vehicles under `mods_root`.
pub fn discover_in(mods_root: &Path) -> Vec<AddonVehicle> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    if let Ok(text) = std::fs::read_to_string(mods_root.join("addon_vehicles.txt")) {
        for item in parse_addon_list(&text) {
            if seen.insert(item.model.clone()) {
                out.push(item);
            }
        }
    }

    scan_vicerpf_mods_json(mods_root, &mut out, &mut seen);
    scan_opensix_annotations(mods_root, &mut out, &mut seen);

    for sub in ["override", "addons", "opensix"] {
        let dir = mods_root.join(sub);
        if dir.is_dir() {
            scan_dir_for_addons(&dir, 0, &mut out, &mut seen);
        }
    }
    out
}

#[derive(Default)]
struct AddonStore {
    loaded: bool,
    items: Vec<AddonVehicle>,
}

static ADDONS: Mutex<AddonStore> = Mutex::new(AddonStore { loaded: false, items: Vec::new() });

fn addons_lock() -> std::sync::MutexGuard<'static, AddonStore> {
    ADDONS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Returns the cached add-on vehicle list, scanning disk once lazily on first call.
pub fn list() -> Vec<AddonVehicle> {
    let mut g = addons_lock();
    if !g.loaded {
        g.loaded = true;
        if let Some(dir) = mods_dir() {
            g.items = discover_in(&dir);
        }
    }
    g.items.clone()
}

/// Forces a fresh rescan of `mods/addon_vehicles.txt`, `mods/override/`, `mods/addons/`, and `opensix-lite.txt`.
pub fn reload() -> Vec<AddonVehicle> {
    let found = mods_dir().map(|d| discover_in(&d)).unwrap_or_default();
    let mut g = addons_lock();
    g.loaded = true;
    g.items = found.clone();
    found
}

pub fn count() -> usize {
    list().len()
}

/// Looks up any vehicle's `(model, display, class, is_addon, thumb_hint)` by its 64-bit model key
/// across both stock `VEHICLE_CLASSES` and discovered add-on vehicles.
pub fn resolve_by_key(key: u64) -> Option<(String, String, String, bool, Option<String>)> {
    for cls in super::VEHICLE_CLASSES {
        for &(name, model, k) in cls.vehicles {
            if k == key {
                return Some((model.to_owned(), name.to_owned(), cls.key.to_owned(), false, None));
            }
        }
    }
    for a in list() {
        if a.key == key {
            return Some((a.model, a.display, a.class, true, a.thumb_hint));
        }
    }
    None
}

/// Saves a custom add-on vehicle model name into `mods/addon_vehicles.txt` (idempotent) and reloads.
pub fn save_custom(raw_model: &str, display: Option<&str>) -> Option<AddonVehicle> {
    let model = sanitize_model_name(raw_model)?;
    let entry = AddonVehicle {
        display: display.filter(|s| !s.trim().is_empty()).map(|s| s.trim().to_owned()).unwrap_or_else(|| pretty_model_name(&model)),
        class: "Add-On".to_owned(),
        key: vehicle_model_key(&model),
        model: model.clone(),
        source: AddonSource::ManualList,
        thumb_hint: None,
    };

    if let Some(path) = addon_list_path() {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let existing = std::fs::read_to_string(&path).unwrap_or_default();
        let already = parse_addon_list(&existing).iter().any(|v| v.model == model);
        if !already {
            let mut next = existing;
            if !next.is_empty() && !next.ends_with('\n') {
                next.push('\n');
            }
            if next.is_empty() {
                next.push_str("# Solstice VI — Add-On & Modded Vehicles (model_name | Display Name | Class | optional_thumb.png)\n");
            }
            next.push_str(&format!("{} | {} | Add-On\n", entry.model, entry.display));
            let _ = std::fs::write(&path, next);
        }
    }
    let _ = reload();
    Some(entry)
}

/// Removes a manual add-on entry from `mods/addon_vehicles.txt` by model name and reloads.
pub fn remove_custom(model: &str) -> bool {
    let Some(target) = sanitize_model_name(model) else {
        return false;
    };
    let Some(path) = addon_list_path() else {
        return false;
    };
    let Ok(existing) = std::fs::read_to_string(&path) else {
        return false;
    };
    let mut removed = false;
    let mut kept = Vec::new();
    for line in existing.lines() {
        let trimmed = line.trim();
        let first = trimmed.split('|').next().and_then(sanitize_model_name);
        if !trimmed.starts_with('#') && !trimmed.starts_with(';') && first.as_deref() == Some(target.as_str()) {
            removed = true;
            continue;
        }
        kept.push(line);
    }
    if removed {
        let mut out = kept.join("\n");
        if !out.is_empty() {
            out.push('\n');
        }
        let _ = std::fs::write(&path, out);
        let _ = reload();
    }
    removed
}

// --- Native Windows WIC Thumbnail Loader, Cache & Live Photo Snapper ---

#[derive(Default)]
struct ThumbCache {
    order: Vec<String>,
    map: HashMap<String, Option<Arc<Thumb>>>,
}

static THUMBS: OnceLock<Mutex<ThumbCache>> = OnceLock::new();
static SNAP_BUSY: AtomicBool = AtomicBool::new(false);

fn thumbs_lock() -> std::sync::MutexGuard<'static, ThumbCache> {
    THUMBS.get_or_init(|| Mutex::new(ThumbCache::default())).lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn invalidate_thumb(model: &str) {
    let key = model.trim().to_ascii_lowercase();
    let mut g = thumbs_lock();
    g.map.remove(&key);
    g.order.retain(|k| k != &key);
}

/// Decodes any WIC-supported image file (`.png`, `.jpg`, `.jpeg`, `.bmp`, `.webp`) into straight
/// BGRA bytes, scaling proportionally to fit inside `(max_w, max_h)`.
pub fn decode_image_file_bgra(path: &Path, max_w: u32, max_h: u32) -> Result<Thumb, String> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: standard COM/WIC calls on caller thread; every COM interface is RAII-released on drop.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let factory: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("WIC factory: {e}"))?;
        let decoder = factory
            .CreateDecoderFromFilename(PCWSTR(wide.as_ptr()), None, GENERIC_READ, WICDecodeMetadataCacheOnLoad)
            .map_err(|e| format!("WIC open {}: {e}", path.display()))?;
        let frame = decoder.GetFrame(0).map_err(|e| format!("WIC frame: {e}"))?;
        let mut src_w = 0u32;
        let mut src_h = 0u32;
        frame.GetSize(&mut src_w, &mut src_h).map_err(|e| format!("WIC size: {e}"))?;
        if src_w == 0 || src_h == 0 {
            return Err("empty image".into());
        }

        let (dst_w, dst_h) = fit_dimensions(src_w, src_h, max_w.max(1), max_h.max(1));
        let source: IWICBitmapSource = if dst_w != src_w || dst_h != src_h {
            let scaler = factory.CreateBitmapScaler().map_err(|e| format!("WIC scaler: {e}"))?;
            scaler
                .Initialize(&frame, dst_w, dst_h, WICBitmapInterpolationModeFant)
                .map_err(|e| format!("WIC scale init: {e}"))?;
            scaler.into()
        } else {
            frame.into()
        };

        let converter = factory.CreateFormatConverter().map_err(|e| format!("WIC converter: {e}"))?;
        converter
            .Initialize(
                &source,
                &GUID_WICPixelFormat32bppBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .map_err(|e| format!("WIC convert init: {e}"))?;

        let stride = dst_w.checked_mul(4).ok_or("stride overflow")?;
        let total = (stride as usize).checked_mul(dst_h as usize).ok_or("buffer overflow")?;
        let mut bgra = vec![0u8; total];
        converter
            .CopyPixels(std::ptr::null(), stride, &mut bgra)
            .map_err(|e| format!("WIC copy pixels: {e}"))?;

        Ok(Thumb { width: dst_w, height: dst_h, bgra })
    }
}

fn fit_dimensions(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if w <= max_w && h <= max_h {
        return (w, h);
    }
    let scale_w = max_w as f64 / w as f64;
    let scale_h = max_h as f64 / h as f64;
    let scale = scale_w.min(scale_h);
    (((w as f64 * scale).round() as u32).max(1), ((h as f64 * scale).round() as u32).max(1))
}

fn find_thumb_path(model: &str, thumb_hint: Option<&str>) -> Option<PathBuf> {
    let mods = mods_dir()?;
    let tdir = mods.join("vehicle_thumbs");
    if let Some(hint) = thumb_hint.map(str::trim).filter(|s| !s.is_empty()) {
        let p = PathBuf::from(hint);
        if p.is_absolute() && p.is_file() {
            return Some(p);
        }
        let in_thumbs = tdir.join(hint);
        if in_thumbs.is_file() {
            return Some(in_thumbs);
        }
        let in_mods = mods.join(hint);
        if in_mods.is_file() {
            return Some(in_mods);
        }
    }
    let low = model.trim().to_ascii_lowercase();
    for dir in [&tdir, &mods.join("override"), &mods.join("addons")] {
        for ext in ["png", "jpg", "jpeg", "bmp", "webp"] {
            let p = dir.join(format!("{low}.{ext}"));
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// Loads (or serves from the 64-entry RAM cache) the vehicle thumbnail for `model`.
pub fn load_thumb(model: &str, thumb_hint: Option<&str>) -> Option<Arc<Thumb>> {
    let key = model.trim().to_ascii_lowercase();
    if key.is_empty() {
        return None;
    }
    {
        let g = thumbs_lock();
        if let Some(cached) = g.map.get(&key) {
            return cached.clone();
        }
    }

    let decoded = find_thumb_path(&key, thumb_hint)
        .and_then(|path| decode_image_file_bgra(&path, THUMB_MAX_W, THUMB_MAX_H).ok())
        .map(Arc::new);

    let mut g = thumbs_lock();
    if g.order.len() >= MAX_CACHED_THUMBS
        && let Some(oldest) = g.order.first().cloned()
    {
        g.order.remove(0);
        g.map.remove(&oldest);
    }
    g.order.retain(|k| k != &key);
    g.order.push(key.clone());
    g.map.insert(key, decoded.clone());
    decoded
}

/// Captures the next rendered frame on a background thread, center-crops it to 16:9 `320×180`,
/// saves `<mods>/vehicle_thumbs/<model>.png`, and refreshes the Showroom cache immediately.
pub fn snap_live_thumb(model: &str, display_name: &str) -> Result<(), String> {
    let Some(clean) = sanitize_model_name(model) else {
        return Err("invalid model name".into());
    };
    let Some(tdir) = thumbs_dir() else {
        return Err("mods/vehicle_thumbs folder unavailable".into());
    };
    if SNAP_BUSY.swap(true, Ordering::AcqRel) {
        return Err("photo capture already in progress".into());
    }
    if let Err(e) = std::fs::create_dir_all(&tdir) {
        SNAP_BUSY.store(false, Ordering::Release);
        return Err(format!("create vehicle_thumbs dir: {e}"));
    }
    let tmp = tdir.join(format!(".snap_{clean}_tmp.png"));
    let dst = tdir.join(format!("{clean}.png"));
    let label = display_name.to_owned();
    crate::render::pictures::want_next(&tmp);

    let spawn_res = std::thread::Builder::new().name("pc-veh-thumb".into()).spawn(move || {
        let outcome = (|| -> Result<(), String> {
            let deadline = Instant::now() + Duration::from_secs(6);
            loop {
                if let Some(done) = crate::render::pictures::there(&tmp) {
                    done?;
                    break;
                }
                if Instant::now() >= deadline {
                    return Err("timed out waiting for frame".into());
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            let full = decode_image_file_bgra(&tmp, 1920, 1080)?;
            let _ = std::fs::remove_file(&tmp);
            let rgb = center_crop_16x9_rgb(&full, THUMB_MAX_W, THUMB_MAX_H);
            let png = crate::render::pictures::png([THUMB_MAX_W, THUMB_MAX_H], &rgb);
            std::fs::write(&dst, png).map_err(|e| format!("write {}: {e}", dst.display()))?;
            invalidate_thumb(&clean);
            crate::panels::native_trainer::bump();
            Ok(())
        })();
        let _ = std::fs::remove_file(&tmp);
        SNAP_BUSY.store(false, Ordering::Release);
        match outcome {
            Ok(()) => {
                crate::panels::notice("Car Photo Saved", format!("{label} ({clean}.png)"));
            }
            Err(why) => {
                tracing::warn!("vehicle thumb snap ({clean}): {why}");
                crate::panels::notice("Car Photo Failed", why);
            }
        }
    });

    if let Err(e) = spawn_res {
        SNAP_BUSY.store(false, Ordering::Release);
        return Err(format!("spawn thumb thread: {e}"));
    }
    Ok(())
}

/// Center-crops `src` to a 16:9 aspect ratio (slightly focusing on the center vehicle zone)
/// and bilinearly resamples to `(dst_w, dst_h)` packed RGB.
fn center_crop_16x9_rgb(src: &Thumb, dst_w: u32, dst_h: u32) -> Vec<u8> {
    let sw = src.width.max(1) as f32;
    let sh = src.height.max(1) as f32;
    let target_aspect = dst_w as f32 / dst_h as f32;
    let src_aspect = sw / sh;
    // Slight 0.80 zoom towards the centered player vehicle (trims outer HUD clutter cleanly).
    let (crop_w, crop_h) = if src_aspect >= target_aspect {
        let ch = sh * 0.80;
        (ch * target_aspect, ch)
    } else {
        let cw = sw * 0.80;
        (cw, cw / target_aspect)
    };
    let ox = ((sw - crop_w) * 0.5).max(0.0);
    let oy = ((sh - crop_h) * 0.52).max(0.0).min((sh - crop_h).max(0.0));

    let mut rgb = Vec::with_capacity((dst_w * dst_h * 3) as usize);
    let iw = src.width as usize;
    for y in 0..dst_h {
        let v = oy + ((y as f32 + 0.5) / dst_h as f32) * crop_h;
        let y0 = (v.floor() as u32).min(src.height - 1);
        let y1 = (y0 + 1).min(src.height - 1);
        let fy = (v - y0 as f32).clamp(0.0, 1.0);
        for x in 0..dst_w {
            let u = ox + ((x as f32 + 0.5) / dst_w as f32) * crop_w;
            let x0 = (u.floor() as u32).min(src.width - 1);
            let x1 = (x0 + 1).min(src.width - 1);
            let fx = (u - x0 as f32).clamp(0.0, 1.0);
            let sample = |xx: u32, yy: u32, ch: usize| -> f32 {
                f32::from(src.bgra[(yy as usize * iw + xx as usize) * 4 + ch])
            };
            // BGRA -> RGB
            for ch in [2usize, 1, 0] {
                let top = sample(x0, y0, ch) * (1.0 - fx) + sample(x1, y0, ch) * fx;
                let bot = sample(x0, y1, ch) * (1.0 - fx) + sample(x1, y1, ch) * fx;
                rgb.push((top * (1.0 - fy) + bot * fy).round().clamp(0.0, 255.0) as u8);
            }
        }
    }
    rgb
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn murmur3_matches_every_stock_vehicle_model_key_bit_exact() {
        let mut checked = 0usize;
        for cls in crate::trainer::VEHICLE_CLASSES {
            for &(name, model, expected) in cls.vehicles {
                let got = vehicle_model_key(model);
                assert_eq!(got, expected, "MurmurHash3 mismatch for {name} ({model}): got {got:#018x}, want {expected:#018x}");
                // Case-insensitive check
                assert_eq!(vehicle_model_key(&model.to_ascii_uppercase()), expected);
                checked += 1;
            }
        }
        assert!(checked > 200, "expected full stock vehicle table, checked {checked}");
    }

    #[test]
    fn parses_addon_list_meta_and_override_yft_discovery() {
        let text = "\
# comment
mclarenp1 | McLaren P1 (2014) | Super | mclarenp1.png
tumbler | Batman Tumbler | Special
bare_car
invalid name with spaces | Bad | Bad
mclarenp1 | Duplicate | Super
";
        let list = parse_addon_list(text);
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].model, "mclarenp1");
        assert_eq!(list[0].display, "McLaren P1 (2014)");
        assert_eq!(list[0].class, "Super");
        assert_eq!(list[0].thumb_hint.as_deref(), Some("mclarenp1.png"));
        assert_eq!(list[0].key, vehicle_model_key("mclarenp1"));
        assert_eq!(list[1].model, "tumbler");
        assert_eq!(list[2].display, "Bare Car");

        let meta = "<Item><modelName>agera_rs</modelName></Item><Item><modelName>G63AMG6X6</modelName></Item>";
        assert_eq!(parse_vehicles_meta_models(meta), vec!["agera_rs", "g63amg6x6"]);

        let root = std::env::temp_dir().join(format!("solstice-addons-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("override")).unwrap();
        std::fs::write(root.join("addon_vehicles.txt"), "tumbler | Dark Knight Tumbler | Special\n").unwrap();
        std::fs::write(root.join("override/raptor17.yft"), b"yft").unwrap();
        std::fs::write(root.join("override/raptor17_hi.yft"), b"hi").unwrap();
        std::fs::write(root.join("override/vehicles.meta"), meta).unwrap();

        let found = discover_in(&root);
        let models: Vec<&str> = found.iter().map(|v| v.model.as_str()).collect();
        assert!(models.contains(&"tumbler"));
        assert!(models.contains(&"raptor17"));
        assert!(!models.contains(&"raptor17_hi"));
        assert!(models.contains(&"agera_rs"));
        assert!(models.contains(&"g63amg6x6"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn wic_decodes_png_thumbnail_to_bgra_and_center_crops() {
        let dir = std::env::temp_dir().join(format!("solstice-wic-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("sample.png");
        let mut rgb = Vec::with_capacity(64 * 36 * 3);
        for y in 0..36u8 {
            for x in 0..64u8 {
                rgb.extend_from_slice(&[x * 4, y * 7, 180]);
            }
        }
        let png = crate::render::pictures::png([64, 36], &rgb);
        std::fs::write(&path, png).unwrap();

        let thumb = decode_image_file_bgra(&path, THUMB_MAX_W, THUMB_MAX_H).expect("WIC decode png");
        assert_eq!((thumb.width, thumb.height), (64, 36));
        assert_eq!(thumb.bgra.len(), 64 * 36 * 4);
        // First pixel RGB (0, 0, 180) -> BGRA (180, 0, 0, 255)
        assert_eq!(&thumb.bgra[0..4], &[180, 0, 0, 255]);

        let cropped = center_crop_16x9_rgb(&thumb, 32, 18);
        assert_eq!(cropped.len(), 32 * 18 * 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_vicerpf_mods_json_with_load_order_dedup_and_malformed_safety() {
        let json = r#"{
            "version": 1,
            "mods": [
                {
                    "id": "pack_a",
                    "files": ["stream/porsche911.yft"],
                    "cars": [
                        { "name": "Porsche911", "shown": "Porsche 911 GT3 RS" },
                        { "name": "civic_type_r" },
                        { "name": "bad name with spaces", "shown": "Ignored" },
                        { "name": "ferrari_f40", "shown": "Ferrari F40 \"LM\"" }
                    ],
                    "peds": [
                        { "name": "custom_ped", "shown": "Ignored Ped" }
                    ]
                },
                {
                    "id": "pack_b_override",
                    "cars": [
                        { "name": "porsche911", "shown": "911 GT3 RS (Weissach)" },
                        { "name": "supra_mk4", "shown": "   Toyota Supra MK4   " }
                    ]
                }
            ]
        }"#;
        let cars = parse_vicerpf_mods_json(json);
        assert_eq!(cars.len(), 4);
        assert_eq!(cars[0].model, "porsche911");
        assert_eq!(cars[0].display, "911 GT3 RS (Weissach)", "later mod load order overrides shown name");
        assert_eq!(cars[0].key, vehicle_model_key("porsche911"));
        assert_eq!(cars[0].source, AddonSource::ViceRpf);
        assert_eq!(cars[0].source.tag(), "VICERPF");
        assert_eq!(cars[1].model, "civic_type_r");
        assert_eq!(cars[1].display, "Civic Type R");
        assert_eq!(cars[2].model, "ferrari_f40");
        assert_eq!(cars[2].display, "Ferrari F40 \"LM\"");
        assert_eq!(cars[3].model, "supra_mk4");
        assert_eq!(cars[3].display, "Toyota Supra MK4");

        // Malformed, truncated, or missing-key JSON must never panic and must return empty cleanly.
        for bad in ["", "   ", "{", "{\"mods\": 123}", "{\"mods\": [{\"cars\": [", "[]", "{\"mods\":[]} trailing"] {
            assert!(parse_vicerpf_mods_json(bad).is_empty(), "malformed input must yield empty: {bad}");
        }

        // End-to-end discovery under `<mods>/vicerpf/mods.json` + deduplication against `addon_vehicles.txt`.
        let root = std::env::temp_dir().join(format!("solstice-vicerpf-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("vicerpf")).unwrap();
        std::fs::write(root.join("addon_vehicles.txt"), "porsche911 | Custom Manual Label | Super\n").unwrap();
        std::fs::write(root.join("vicerpf").join("mods.json"), json).unwrap();
        let found = discover_in(&root);
        assert_eq!(found.len(), 4, "manual entry + 3 remaining vicerpf cars without duplicates");
        assert_eq!(found[0].model, "porsche911");
        assert_eq!(found[0].source, AddonSource::ManualList);
        assert_eq!(found[1].model, "civic_type_r");
        assert_eq!(found[1].source, AddonSource::ViceRpf);
        let _ = std::fs::remove_dir_all(&root);

        // Missing `vicerpf/mods.json` must return empty without error.
        let empty_root = std::env::temp_dir().join(format!("solstice-vicerpf-empty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&empty_root);
        std::fs::create_dir_all(&empty_root).unwrap();
        assert!(discover_in(&empty_root).is_empty());
        let _ = std::fs::remove_dir_all(&empty_root);
    }
}
