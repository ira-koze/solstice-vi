//! The programs we wrote ourselves (`shaders/replace` of Darner), compiled when this was built. One binds what the translation of the game's
//! program binds, and the structures for rays its `.views` file names. For a program that does not translate, what it binds is made
//! from the game's own layout and an `.interface` file. (Darner's `shader_replace.rs` has the same rules, its README the files.)
use std::collections::BTreeSet;

use darner_shader::emit::sites::{RTAS_VIEWS, SLOT_RTAS};
use darner_shader::emit::{
    self, EVERY_ENTRY, HostShader, ROOT_CBV_SPACE, ROOTED_CBV, SLOT_SHIFTS, SLOT_STRIDES, SLOT_TABLES, StaticSampler, TABLED_SRV, USER_GROUP_BASE, USER_RAW_SHIFTS, UserData,
};
use darner_shader::{Container, FourCC, HwStage, NativeProgram, ResourceType, RootType};

use crate::bindings::Structure;

/// Descriptor-table register space (`space2`, matching `darner_shader::emit::shader::TABLE_SPACE`).
const TABLE_SPACE: u32 = 2;


include!(concat!(env!("OUT_DIR"), "/ours.rs"));

pub(crate) struct Ours {
    pub(crate) hash: u64,
    pub(crate) stage: &'static str,
    code: &'static [u8],
    /// For sun-shadow kernels compiled with `-DLARP_SUN_BLOCK=1`, the fallback without `LARP_SUN_BLOCK` (`DARNER_SUN_BLOCK=0`).
    sun_block_off: Option<&'static [u8]>,
    views: Option<&'static str>,
    interface: Option<&'static str>,
    /// Promoted-binding sidecars (ported from `recompdev/tequila`, GPL-3.0-or-later):
    /// root CBVs (`b128+ space1`), root raw SRVs (`t128+ space1` + `shift <ud_dword>`),
    /// descriptor-table SRVs (`t0+ space2`), descriptor-table UAVs (`u0+ space2`).
    cbvs: Option<&'static str>,
    srvs: Option<&'static str>,
    tsrvs: Option<&'static str>,
    tuavs: Option<&'static str>,
    /// The form that takes its views from registers the root signature serves, and the list of those (`.tabled`).
    tabled: Option<&'static [u8]>,
    registers: Option<&'static str>,
    /// The code of its raw form, if it has one, as it is and with its views at registers (`build.rs`).
    raw: [Option<&'static [u8]>; 2],
}

/// A native HLSL replacement (`shaders/native/<hash>.<stage>.hlsl`, ported from `recompdev/tequila`,
/// GPL-3.0-or-later) written directly against the translation's exact `VSH5` root-signature bindings
/// and mesh output interface. Verified cryptographically via `binds` + `PSV0` interface + declared
/// register subset before replacing the translated DXIL.
pub(crate) struct Native {
    pub(crate) hash: u64,
    pub(crate) stage: &'static str,
    /// 16-hex BLAKE3 digest of `VSH5` binding bytes for AMD/non-NVIDIA (`USER_RAW_SHIFTS` at `c[4].y`).
    binds_amd: &'static str,
    code_amd: &'static [u8],
    /// 16-hex BLAKE3 digest of `VSH5` binding bytes for NVIDIA (`USER_ZERO` at `c[4].y`, `USER_RAW_SHIFTS` at `c[4].z`).
    binds_nv: &'static str,
    code_nv: &'static [u8],
}

#[cfg(test)]
thread_local! {
    /// Overrides `DARNER_SUN_BLOCK` on this thread for unit tests.
    pub(crate) static TEST_SUN_BLOCK: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// Overrides `DARNER_PROMOTED_REPLACES` on this thread for unit tests.
    pub(crate) static TEST_PROMOTED_REPLACES: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// Overrides `DARNER_NATIVE_MESHES` on this thread for unit tests.
    pub(crate) static TEST_NATIVE_MESHES: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// Overrides `DARNER_NATIVE_PIXELS` on this thread for unit tests.
    pub(crate) static TEST_NATIVE_PIXELS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// Overrides `DARNER_WATER_COLUMNS_OURS` on this thread for unit tests.
    pub(crate) static TEST_WATER_COLUMNS_OURS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

fn opt_out_env(name: &str) -> bool {
    !std::env::var(name)
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

/// Whether promoted-sidecar `shaders/replace` replacements (`.cbvs/.srvs/.tsrvs/.tuavs`:
/// `tiled_sun_shadow`, `tiled_lighting`, `gather_classified`) are enabled (`DARNER_PROMOTED_REPLACES`,
/// default ON; `0`/`off`/`false` falls back cleanly to translated DXIL).
pub(crate) fn promoted_replaces_enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_PROMOTED_REPLACES.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| opt_out_env("DARNER_PROMOTED_REPLACES"))
}

/// Whether the 8×8 sun-shadow write-race fix (`sun_block.hlsli`, `-DLARP_SUN_BLOCK=1`) is enabled
/// (`DARNER_SUN_BLOCK`, default ON; `0`/`off`/`false` selects the unpatched 8×4 form).
pub(crate) fn sun_block_enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_SUN_BLOCK.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| opt_out_env("DARNER_SUN_BLOCK"))
}

/// Whether `shaders/native` bit-exact mesh replacements are enabled (`DARNER_NATIVE_MESHES`,
/// default ON on AMD and NVIDIA; `0`/`off`/`false` falls back cleanly to translated DXIL).
pub(crate) fn native_meshes_enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_NATIVE_MESHES.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| opt_out_env("DARNER_NATIVE_MESHES"))
}

/// Whether `shaders/native` paired G-buffer pixel replacements are enabled (`DARNER_NATIVE_PIXELS`,
/// default ON on AMD and NVIDIA; `0`/`off`/`false` falls back cleanly to translated DXIL).
pub(crate) fn native_pixels_enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_NATIVE_PIXELS.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| opt_out_env("DARNER_NATIVE_PIXELS"))
}

/// Whether `926c46bab3b86bd6` (`WATER_COLUMNS`, submerged water light volume) ships the
/// multi-column `[WaveSize(32)]` `OURS` HLSL replacement (`DARNER_WATER_COLUMNS_OURS`, default ON;
/// `0`/`off`/`false` falls back cleanly to translated DXIL with `emit/columns.rs`).
pub(crate) fn water_columns_ours_enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_WATER_COLUMNS_OURS.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| opt_out_env("DARNER_WATER_COLUMNS_OURS"))
}

/// Short 16-hex BLAKE3 digest of a program's `VSH5` binding bytes (`// BINDS:`).
pub(crate) fn binds(bindings: &[u8]) -> String {
    blake3::hash(bindings).to_hex()[..16].to_owned()
}

/// Native HLSL replacement for program `hash` of `stage`, if enabled and present.
pub(crate) fn native(hash: u64, stage: HwStage) -> Option<&'static Native> {
    let enabled = match stage {
        HwStage::Ms => native_meshes_enabled(),
        HwStage::Ps => native_pixels_enabled(),
        _ => false,
    };
    if !enabled {
        return None;
    }
    NATIVE.iter().find(|o| o.hash == hash && o.stage == name(stage))
}

/// Programs of which the ready pack has the plain translation, its views in the root signature, where our replacement opens each view through
/// the heap: on NVIDIA's cards the pack takes the translation as well. (Those that trace rays: the translator puts
/// the queries in the place of the walks itself.) Not here: what the ready pack has by hand
/// too; the two programs of the shadow atlas, whose layout five more of ours share; and the water's two with guards against broken values.
const TRANSLATED: [u64; 23] = [
    0x07fb_4c72_3c42_41ed,
    0x0873_f80d_d84a_3c5c, // rays
    0x0908_c3a8_5098_c08c,
    0x1369_8681_2880_cead,
    0x1f1f_bd86_759b_3da2,
    0x2dc3_64df_5d32_78b8,
    0x32ed_072b_9f84_5048, // rays
    0x3592_426e_3e91_42d8, // rays
    0x36f0_4a4e_d0ad_1d9b, // rays
    0x7c14_19b5_888b_6d38,
    0x7c64_9c42_2f62_08e4,
    0x926c_46ba_b3b8_6bd6,
    0x940c_2635_dc13_12f4,
    0xa101_79ab_7eda_0dc3,
    0xb58e_b3ca_6ee4_6427, // rays
    0xb968_8048_2a17_f632,
    0xc3f6_5a5e_b6b8_cbb3,
    0xc418_3d3c_bee2_8e8e,
    0xd3c3_3084_7c59_7f3c,
    0xd723_97c7_9be4_bd1a,
    0xecbd_c68c_0c21_db6f,
    0xf22a_76fc_b967_ee59, // rays
    0xf607_780a_a8e5_02d0, // rays
];

fn name(stage: HwStage) -> &'static str {
    match stage {
        HwStage::Vs => "vertex",
        HwStage::Ps => "pixel",
        HwStage::Ms => "mesh",
        HwStage::Cs => "compute",
        _ => "",
    }
}

/// Ours for program `hash`, if there is one that this card's pack takes.
pub(crate) fn of(hash: u64, stage: HwStage) -> Option<&'static Ours> {
    OURS.iter()
        .find(|o| o.hash == hash && o.stage == name(stage) && o.allowed() && has(hash))
}

/// Whether one of ours stands for program `hash` in this card's pack.
/// When `emit::lean()` is active (NVIDIA by default; opt-in on AMD via `DARNER_AMD_LEAN=1`),
/// the 23 shaders in [`TRANSLATED`] use native translated DXIL with direct root/table descriptors.
/// `34fb51b8a0312e82` (GI screen-probe temporal resolve) now ships our `OURS` `.tabled` HLSL
/// (`light_nearby.hlsli`, `Darner-upstream aef59c6` `#1216`) on both AMD and NVIDIA so windy
/// leaves keep diffuse light for 8 frames with 1–2 texel neighbor history and spatial fallback.
/// `926c46bab3b86bd6` (`WATER_COLUMNS`, submerged water light volume) ships our multi-column
/// `[WaveSize(32)]` `OURS` HLSL on AMD (porting `emit/columns.rs`'s exact shared-edge loop into
/// `store_slices`, eliminating 10,576 B/lane scratch spills & cutting ISA 8.2×); `DARNER_WATER_COLUMNS_OURS=0`
/// falls back cleanly to the translated DXIL.
pub(crate) fn has(hash: u64) -> bool {
    (OURS.iter().any(|o| o.hash == hash && o.allowed())
        && !(emit::lean() && TRANSLATED.contains(&hash))
        && !(hash == 0x926c_46ba_b3b8_6bd6 && !water_columns_ours_enabled()))
        || NATIVE.iter().any(|o| {
            o.hash == hash
                && match o.stage {
                    "mesh" => native_meshes_enabled(),
                    "pixel" => native_pixels_enabled(),
                    _ => false,
                }
        })
}

/// Whether one of ours for program `hash` has a raw form.
pub(crate) fn has_raw(hash: u64) -> bool {
    OURS.iter().any(|o| o.hash == hash && o.raw[0].is_some())
}

/// Whether both raw forms of ours for `hash` are there and other code than the usual ones.
#[cfg(test)]
pub(crate) fn raw_differs(hash: u64) -> bool {
    OURS.iter().filter(|o| o.hash == hash).any(|o| o.raw[0].is_some_and(|raw| raw != o.code) && o.raw[1].is_some() && o.raw[1] != o.tabled)
}

/// The lines of a file without what is said in them.
fn lines(text: &str) -> impl Iterator<Item = Vec<&str>> {
    text.lines().map(|l| l.split('#').next().unwrap_or_default().split_whitespace().collect::<Vec<_>>()).filter(|w| !w.is_empty())
}

fn number<T: std::str::FromStr>(word: &str) -> Result<T, String> {
    word.parse().map_err(|_| format!("`{word}` is no number"))
}

/// Every resource binding a compiled DXIL program declares in `PSV0`: `(kind, space, low..=high)`.
fn declared_all(code: &[u8]) -> Result<Vec<(u32, u32, u32, u32)>, String> {
    let c = Container::parse(code).map_err(|e| e.to_string())?;
    let psv = c.part(FourCC::PSV0).ok_or("our code does not say what it binds")?.data;
    let word = |at: usize| psv.get(at..at + 4).map(|b| u32::from_le_bytes(b.try_into().expect("four"))).ok_or("our code's list of what it binds is cut short");
    let at = 4 + word(0)? as usize;
    let (count, size) = (word(at)?, if word(at)? == 0 { 0 } else { word(at + 4)? as usize });
    let mut out = Vec::new();
    for n in 0..count as usize {
        let [kind, space, low, high] = [0, 4, 8, 12].map(|b| word(at + 8 + n * size + b));
        out.push((kind?, space?, low?, high?));
    }
    Ok(out)
}

/// Formats PSV0 signature elements `[range]` into sorted semantic/type/column/interpolation strings.
fn psv_elements(code: &[u8], prefix: &str, range: impl FnOnce(usize, usize, usize) -> std::ops::Range<usize>) -> Result<Vec<String>, String> {
    let c = Container::parse(code).map_err(|e| e.to_string())?;
    let psv = c.part(FourCC::PSV0).ok_or("the code does not say what it hands on")?.data;
    let short = "the code's list of what it hands on is cut short";
    let byte = |at: usize| psv.get(at).copied().ok_or(short);
    let word = |at: usize| psv.get(at..).and_then(|b| b.first_chunk()).map(|b| u32::from_le_bytes(*b)).ok_or(short);
    let [n_in, n_out, n_prim] = [byte(4 + 28)?, byte(4 + 29)?, byte(4 + 30)?].map(usize::from);
    let slice = range(n_in, n_out, n_prim);
    let mut at = 4 + word(0)? as usize;
    let resources = word(at)? as usize;
    at += if resources == 0 { 4 } else { 8 + resources * word(at + 4)? as usize };
    let names = at + 4;
    at = names + word(at)? as usize;
    let numbers = at + 4;
    at = numbers + 4 * word(at)? as usize;
    let total = n_in + n_out + n_prim;
    let size = if total == 0 { 0 } else { word(at)? as usize };
    let mut elems = Vec::with_capacity(slice.len());
    for value in slice.map(|i| at + 4 + i * size) {
        let name = psv.get(names + word(value)? as usize..).and_then(|s| s.split(|&b| b == 0).next()).ok_or(short)?;
        let (name, number) = (String::from_utf8_lossy(name).to_ascii_lowercase(), word(numbers + 4 * word(value + 4)? as usize)?);
        let [rows, _, columns, system, kind, weighed] = *psv.get(value + 8..).and_then(|b| b.first_chunk()).ok_or(short)?;
        let name = if system == 0 { name } else { format!("system value {system}, number ") };
        elems.push(format!("{prefix}{name}{number} ({rows} x {} of type {kind}, weighed as {weighed})", columns & 15));
    }
    elems.sort();
    Ok(elems)
}

/// Output interface of a mesh shader from `PSV0`: `[max_v/max_p/topology, sorted output elements]`.
/// Behind a mesh shader D3D12 matches outputs by semantic name+index regardless of row order, so
/// sorting the element lines verifies exact semantic/type/column/interpolation parity.
fn mesh_interface(code: &[u8]) -> Result<Vec<String>, String> {
    let c = Container::parse(code).map_err(|e| e.to_string())?;
    let psv = c.part(FourCC::PSV0).ok_or("the code does not say what it hands on")?.data;
    let short = "the code's list of what it hands on is cut short";
    let byte = |at: usize| psv.get(at).copied().ok_or(short);
    let word = |at: usize| psv.get(at..).and_then(|b| b.first_chunk()).map(|b| u32::from_le_bytes(*b)).ok_or(short);
    let maxima = word(4 + 12)?;
    let header = format!("{} vertices and {} primitives of kind {}", maxima & 0xffff, maxima >> 16, byte(4 + 27)?);
    let elems = psv_elements(code, "", |n_in, n_out, n_prim| n_in..n_in + n_out + n_prim)?;
    let mut out = Vec::with_capacity(1 + elems.len());
    out.push(header);
    out.extend(elems);
    Ok(out)
}

/// Input and output interface of a pixel shader from `PSV0`: depth/sample flags + sorted `ISG1`
/// inputs + sorted `OSG1` outputs (verifying exact semantic/type/column/interpolation parity).
/// Rasterizer-generated `SV_Barycentrics` (`system value 28`, packing location `-1`, never linked
/// to upstream VS/MS outputs) is excluded so dead-barycentric pruning on `without_live_quads`
/// does not reject an otherwise ABI-identical native pixel replacement.
fn pixel_interface(code: &[u8]) -> Result<Vec<String>, String> {
    let c = Container::parse(code).map_err(|e| e.to_string())?;
    let psv = c.part(FourCC::PSV0).ok_or("the code does not say what it hands on")?.data;
    let short = "the code's list of what it hands on is cut short";
    let byte = |at: usize| psv.get(at).copied().ok_or(short);
    let header = format!("pixel depth={} sample={}", byte(4)?, byte(5)?);
    let ins = psv_elements(code, "in:", |n_in, _, _| 0..n_in)?
        .into_iter()
        .filter(|e| !e.starts_with("in:system value 28,"));
    let outs = psv_elements(code, "out:", |n_in, n_out, _| n_in..n_in + n_out)?;
    let mut out = Vec::with_capacity(1 + outs.len());
    out.push(header);
    out.extend(ins);
    out.extend(outs);
    Ok(out)
}

/// Minimum wave size declared in `PSV0` (`0` = unrestricted) fits the host card's wave size.
fn waves_fit(code: &[u8]) -> bool {
    let fewest = || {
        let c = Container::parse(code).ok()?;
        let psv = c.part(FourCC::PSV0)?.data;
        Some(u32::from_le_bytes(psv.get(20..24)?.try_into().ok()?))
    };
    fewest().is_none_or(|n| n <= emit::host_max_wave())
}

impl Native {
    /// Verifies that our native HLSL replacement matches `translation`'s exact `VSH5` `bindings`,
    /// mesh output interface (`PSV0`), declared resource bindings across all register spaces, and
    /// host wave size. Uses the `c[4].z` build on NVIDIA (`USER_ZERO` at dword 17) and the `c[4].y`
    /// build on AMD/non-NVIDIA (no `USER_ZERO`).
    pub(crate) fn code_for(&self, translation: &[u8], bindings: &[u8]) -> Result<&'static [u8], String> {
        let (want_binds, code) = if emit::host_nvidia() {
            (self.binds_nv, self.code_nv)
        } else {
            (self.binds_amd, self.code_amd)
        };
        let there = binds(bindings);
        if !want_binds.split(',').map(str::trim).any(|b| b == there) {
            return Err(format!("written for bindings {want_binds}, translation has {there}"));
        }
        let (own_if, tr_if) = match self.stage {
            "mesh" => (mesh_interface(code)?, mesh_interface(translation)?),
            "pixel" => (pixel_interface(code)?, pixel_interface(translation)?),
            other => return Err(format!("unsupported native stage `{other}`")),
        };
        if own_if != tr_if {
            let diff = own_if.iter().zip(&tr_if).find(|(a, b)| a != b);
            return Err(diff.map_or_else(
                || format!("hands on {} values, translation {}", own_if.len().saturating_sub(1), tr_if.len().saturating_sub(1)),
                |(a, b)| format!("hands on `{a}`, translation `{b}`"),
            ));
        }
        let tr_binds = declared_all(translation)?;
        for (kind, space, lo, hi) in declared_all(code)? {
            let covered = tr_binds
                .iter()
                .any(|&(tk, ts, tlo, thi)| tk == kind && ts == space && tlo <= lo && hi <= thi);
            if !covered {
                return Err(format!("binds kind={kind} space={space} r{lo}..={hi}, which the translation does not"));
            }
        }
        if !waves_fit(code) {
            return Err(format!("requires wider waves than host max {}", emit::host_max_wave()));
        }
        Ok(code)
    }
}

/// The buffers a compiled program declares in the space of root views (`PSV0`): kind (2 constants, 4 read, 7 written) and register.
fn declared(code: &[u8]) -> Result<Vec<(u32, u8)>, String> {
    let c = Container::parse(code).map_err(|e| e.to_string())?;
    let psv = c.part(FourCC::PSV0).ok_or("our code does not say what it binds")?.data;
    let word = |at: usize| psv.get(at..at + 4).map(|b| u32::from_le_bytes(b.try_into().expect("four"))).ok_or("our code's list of what it binds is cut short");
    let at = 4 + word(0)? as usize;
    let (count, size) = (word(at)?, if word(at)? == 0 { 0 } else { word(at + 4)? as usize });
    let mut out = Vec::new();
    for n in 0..count as usize {
        let [kind, space, low, high] = [0, 4, 8, 12].map(|b| word(at + 8 + n * size + b));
        if space? == ROOT_CBV_SPACE {
            let (low, high) = (low?, high?);
            let kind = kind?;
            for r in low..=high.min(low + 255) {
                out.push((kind, u8::try_from(r).map_err(|_| format!("our code binds register {r}"))?));
            }
        }
    }
    Ok(out)
}

/// A view's shape by its name in `.tsrvs` and `.tuavs`: DXIL's kind of resource, with bit 7 for whole numbers.
fn shape(word: &str) -> Result<u8, String> {
    let kind = |w: &str| {
        Some(match w {
            "raw" => 11,
            "buf" => 10,
            "tex1d" => 1,
            "tex2d" => 2,
            "tex3d" => 4,
            "texcube" => 5,
            "tex1darray" => 6,
            "tex2darray" => 7,
            _ => return None,
        })
    };
    kind(word)
        .or_else(|| Some(kind(word.strip_suffix('u')?)? | 0x80))
        .ok_or_else(|| format!("`{word}` is no shape of a view"))
}

/// What the sidecar files beside a replacement say it binds.
#[derive(Default)]
struct Named {
    structures: Vec<Structure>,
    /// `(b_reg, slot, entry)`, required contiguous starting at [`ROOTED_CBV`] (`128`).
    cbvs: Vec<(u8, u8, u32)>,
    /// `(t_reg, slot, entry, max_bytes)` in `TABLED_SRV..SLOT_RTAS`.
    srvs: Vec<(u8, u8, u32, u32)>,
    /// `(t_reg, slot, entry, shape)` in `space2`, sorted by rising `t_reg`.
    tsrvs: Vec<(u8, u8, u32, u8)>,
    /// `(u_reg, slot, entry, shape)` in `space2`, sorted by rising `u_reg`.
    tuavs: Vec<(u8, u8, u32, u8)>,
    /// User-data dword index holding packed 2-bit raw-view shifts (`USER_RAW_SHIFTS`).
    shifts: Option<u32>,
}

impl Ours {
    fn has_promoted(&self) -> bool {
        [self.cbvs, self.srvs, self.tsrvs, self.tuavs].iter().any(Option::is_some)
    }

    fn allowed(&self) -> bool {
        (!self.has_promoted() || (promoted_replaces_enabled() && !emit::unified_bindless_enabled()))
            && waves_fit(self.active_code())
    }

    /// The same with the code of its raw form; `None` where it has none.
    pub(crate) fn raw(&self) -> Option<Self> {
        let [code, tabled] = self.raw;
        Some(Self { code: code?, tabled: self.tabled.and(tabled), raw: [None; 2], ..*self })
    }

    fn named(&self) -> Result<Named, String> {
        let mut out = Named::default();
        for line in lines(self.views.unwrap_or_default()) {
            let (words, places) = match &line[..] {
                ["heap"] => continue,
                [k, slot, dword] => ([k, slot, dword], false),
                [k, slot, dword, "positions"] => ([k, slot, dword], true),
                _ => return Err(format!("a line of structures: {line:?}")),
            };
            let (k, slot, dword) = (number::<u8>(words[0])?, number(words[1])?, number::<u32>(words[2])?);
            if k >= RTAS_VIEWS || dword % 8 != 0 {
                return Err(format!("a structure at {line:?}"));
            }
            out.structures.push(Structure { k, slot, entry: dword / 8, places });
        }
        for line in lines(self.cbvs.unwrap_or_default()) {
            let [b, slot, entry] = line[..] else {
                return Err(format!("a line of constants: {line:?}"));
            };
            out.cbvs.push((number(b)?, number(slot)?, number(entry)?));
        }
        let mut set_shift = |word: &str| -> Result<(), String> {
            let at = number(word)?;
            if out.shifts.replace(at).is_some_and(|before| before != at) {
                Err("two words for the shifts".to_owned())
            } else {
                Ok(())
            }
        };
        for line in lines(self.srvs.unwrap_or_default()) {
            match line[..] {
                ["shift", at] => set_shift(at)?,
                [t, slot, entry, end] => out.srvs.push((number(t)?, number(slot)?, number(entry)?, number(end)?)),
                _ => return Err(format!("a line of raw buffers: {line:?}")),
            }
        }
        for (text, rows) in [(self.tsrvs, &mut out.tsrvs), (self.tuavs, &mut out.tuavs)] {
            for line in lines(text.unwrap_or_default()) {
                match line[..] {
                    ["shift", at] => set_shift(at)?,
                    [register, slot, entry, kind] => rows.push((number(register)?, number(slot)?, number(entry)?, shape(kind)?)),
                    _ => return Err(format!("a line of views: {line:?}")),
                }
            }
        }
        out.tsrvs.sort_unstable();
        out.tuavs.sort_unstable();
        for (i, &(b, _, _)) in out.cbvs.iter().enumerate() {
            if u32::from(b) != u32::from(ROOTED_CBV) + i as u32 {
                return Err(format!("promoted CBV b{b} is not contiguous from b{ROOTED_CBV}"));
            }
        }
        if out.srvs.iter().any(|t| !(TABLED_SRV..SLOT_RTAS).contains(&t.0)) {
            return Err("a promoted SRV register outside t128..t248".to_owned());
        }
        let has_raw = !out.srvs.is_empty()
            || out.tsrvs.iter().any(|v| v.3 & 0x7f == 11)
            || out.tuavs.iter().any(|v| v.3 & 0x7f == 11);
        if has_raw && out.shifts.is_none() {
            return Err("raw promoted views without a `shift <dword>` line".to_owned());
        }
        Ok(out)
    }

    /// Active compiled DXIL for this replacement (`sun_block_off` when `DARNER_SUN_BLOCK=0`).
    fn active_code(&self) -> &'static [u8] {
        if !sun_block_enabled() {
            if let Some(off) = self.sun_block_off {
                return off;
            }
        }
        self.code
    }

    /// `host`, the translation, with our code in the place of its own; and the structures the code traces.
    pub(crate) fn put_into(&self, mut host: HostShader) -> Result<(HostShader, Vec<Structure>), String> {
        let named = self.named()?;
        let structures = named.structures;
        for s in &structures {
            if !host.root_srvs.contains(&(SLOT_RTAS + s.k)) {
                host.root_srvs.push(SLOT_RTAS + s.k);
            }
        }
        let active = self.active_code();
        if self.has_promoted() {
            // CRITICAL ABI GUARD: strip the translation's existing promoted bindings and
            // `USER_RAW_SHIFTS` before inserting the sidecars' promoted layout and `shift <idx>`,
            // so AMD `ud[3].w` (dword 15) on tiled_lighting stays 0 and shift slots never collide.
            host.root_cbvs.retain(|&r| r < ROOTED_CBV);
            host.root_srvs.retain(|&r| !(TABLED_SRV..SLOT_RTAS).contains(&r));
            host.user_data.retain(|u| u.root != RootType::Other(USER_RAW_SHIFTS));
            host.rooted.clear();
            host.tables = Default::default();

            host.rooted.extend(named.cbvs.iter().map(|&(_, slot, entry)| (slot, entry)));
            host.root_cbvs.extend(named.cbvs.iter().map(|c| c.0));
            host.root_srvs.extend(named.srvs.iter().map(|t| t.0));
            for slot in [SLOT_TABLES, SLOT_SHIFTS] {
                if !host.root_srvs.contains(&slot) {
                    host.root_srvs.push(slot);
                }
            }
            let raw = |rows: &[(u8, u8, u32, u8)]| rows.iter().any(|v| v.3 & 0x7f == 11);
            if !named.srvs.is_empty() || raw(&named.tsrvs) || raw(&named.tuavs) {
                let index = named.shifts.ok_or("raw views, and no word for their shifts")?;
                if host.user_data.iter().any(|u| u.index == index) {
                    return Err(format!("word {index} has the shifts and something of the translation"));
                }
                host.user_data.push(UserData {
                    index,
                    slot: 0,
                    root: RootType::Other(USER_RAW_SHIFTS),
                    dword: 0,
                });
                host.user_data.sort_by_key(|u| u.index);
            }
            host.tables.unordered_shift_base = named
                .tsrvs
                .iter()
                .filter(|t| t.3 & 0x7f == 11)
                .map(|t| t.0 + 1)
                .max()
                .filter(|_| raw(&named.tuavs))
                .unwrap_or(0);
            host.tables.raw = named.srvs.clone();
            host.tables.views = named.tsrvs;
            host.tables.shared = 0;
            host.tables.unordered = named.tuavs;
            host.tables.packed = false;

            // Verify every space-2 resource and static sampler declared by `active` is provided.
            for (kind, space, lo, hi) in declared_all(active)? {
                for r in lo..=hi.min(lo + 255) {
                    match (space, kind) {
                        (TABLE_SPACE, 3 | 4) => {
                            if !host.tables.views.iter().any(|v| u32::from(v.0) == r) {
                                return Err(format!("our code binds t{r} space2 (kind {kind}), which .tsrvs does not name"));
                            }
                        }
                        (TABLE_SPACE, 6 | 7) => {
                            if !host.tables.unordered.iter().any(|v| u32::from(v.0) == r) {
                                return Err(format!("our code binds u{r} space2 (kind {kind}), which .tuavs does not name"));
                            }
                        }
                        (0, 1) => {
                            if r as usize >= host.static_samplers.len() {
                                return Err(format!("our code binds s{r} space0, translation only has {} static samplers", host.static_samplers.len()));
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        // Verify every static sampler (`s<r>, space0`) declared by `active` is provided in `host.static_samplers`.
        for (kind, space, lo, hi) in declared_all(active)? {
            if space == 0 && kind == 1 {
                for r in lo..=hi.min(lo + 255) {
                    if r as usize >= host.static_samplers.len() {
                        return Err(format!(
                            "our code binds s{r} space0, translation only has {} static samplers",
                            host.static_samplers.len()
                        ));
                    }
                }
            }
        }
        host.dxil = active.to_vec();
        // It binds what it declares: the lists its translation wants for walks through the game's memory are not among that.
        let declared = declared(active)?;
        for (kind, list) in [(2, &mut host.root_cbvs), (4, &mut host.root_srvs), (7, &mut host.root_uavs)] {
            let mut own: Vec<u8> = declared.iter().filter(|d| d.0 == kind).map(|d| d.1).collect();
            // `darner-pc`'s `without_taken_out` requires every `tables.raw` register (`t128+`)
            // and structure register (`t248..251`) to remain listed in `VSH5` `root_srvs`.
            if kind == 4 && self.has_promoted() {
                for &(t, _, _, _) in &host.tables.raw {
                    own.push(t);
                }
            }
            own.sort_unstable();
            own.dedup();
            // (What a structure's row stands for is added with it.)
            if let Some(more) = own.iter().find(|&&r| !list.contains(&r) && (kind != 7 || r < SLOT_RTAS)) {
                return Err(format!("our code binds register {more} of kind {kind}, which nothing here fills"));
            }
            if kind == 2 && self.has_promoted() {
                // `bindings::written` appends `host.rooted` (`b128+`) into `VSH5` `cbvs` itself.
                own.retain(|&r| r < ROOTED_CBV);
            }
            *list = own;
        }
        // Our code takes every entry of its tables for the number of a view, and shows none another way.
        host.half_views.clear();
        host.half_accesses = 0;
        host.lds_meetings = [0; 2];
        host.root_indexed_views.clear();
        host.constant_reads.clear();
        let tables: BTreeSet<u8> = host.user_data.iter().filter(|u| u.root == RootType::Table).map(|u| u.slot).collect();
        host.slot_views = tables.into_iter().map(|slot| (slot, EVERY_ENTRY)).collect();
        Ok((host, structures))
    }

    /// The form with its views at registers, for a pack that binds so.
    /// Enabled on both `lean()` (NVIDIA) and AMD (`host_amd()`): `put_own` automatically falls
    /// back to heap bindings if any tabled register mismatches the translation (`2fd59515`).
    pub(crate) fn has_registers(&self) -> bool {
        (emit::lean() || emit::host_amd()) && self.tabled.is_some()
    }

    /// `host`, the translation with its views at registers, with our code of that form in the place of its own. An error where a register our
    /// code was written for shows something else.
    pub(crate) fn put_into_registers(&self, mut host: HostShader) -> Result<HostShader, String> {
        let (code, registers) = self.tabled.zip(self.registers).ok_or("ours has no form with registers")?;
        for line in lines(registers) {
            let n = |at: usize| line.get(at).ok_or_else(|| format!("a register's line: {line:?}")).and_then(|w| number::<u32>(w));
            let b = |at: usize| n(at).and_then(|v| u8::try_from(v).map_err(|e| e.to_string()));
            let there = match line[0] {
                "user" => {
                    let at = n(1)?;
                    host.user_data.iter().any(|u| {
                        u.index == at
                            && match line.get(2) {
                                Some(&"constant") => u.root == RootType::Constants,
                                Some(&"group") => u.root == RootType::Other(USER_GROUP_BASE),
                                Some(&"shifts") => u.root == RootType::Other(USER_RAW_SHIFTS),
                                _ => false,
                            }
                    })
                }
                "constants" => host.rooted.get(usize::from(b(1)?).wrapping_sub(usize::from(ROOTED_CBV))) == Some(&(b(2)?, n(3)?)),
                "raw" => {
                    let (row, end) = ((b(1)?, b(2)?, n(3)?), n(4)?);
                    let found = host.tables.raw.iter_mut().find(|r| (r.0, r.1, r.2) == row);
                    // (Ours reads whole rows, and says how far.)
                    found.map(|r| r.3 = r.3.max(end)).is_some()
                }
                "view" => host.tables.views.contains(&(b(1)?, b(2)?, n(3)?, b(4)?)),
                "unordered" => host.tables.unordered.contains(&(b(1)?, b(2)?, n(3)?, b(4)?)),
                other => return Err(format!("a register's kind: {other}")),
            };
            if !there {
                return Err(format!("our code was written for `{}`, which the translation does not have so", line.join(" ")));
            }
        }
        for (kind, space, lo, hi) in declared_all(code)? {
            if space == 0 && kind == 1 {
                for r in lo..=hi.min(lo + 255) {
                    if r as usize >= host.static_samplers.len() {
                        return Err(format!(
                            "our tabled code binds s{r} space0, translation only has {} static samplers",
                            host.static_samplers.len()
                        ));
                    }
                }
            }
        }
        host.dxil = code.to_vec();
        Ok(host)
    }

    /// What our code binds, for a program that does not translate.
    pub(crate) fn interface(&self, native: &NativeProgram) -> Result<HostShader, String> {
        let text = self.interface.ok_or("nothing says what our own code binds")?;
        if darner_shader::spill::is_spilled(native) {
            return Err("its words lie in memory".to_owned());
        }
        let mut host = HostShader {
            stage: native.stage,
            dxil: Vec::new(),
            user_data: Vec::new(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0; 2],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
            rooted: Vec::new(),
            tables: Default::default(),
        };
        for p in &native.layout {
            match p.root {
                RootType::Constants | RootType::Table => {
                    for dword in 0..p.sgprs.max(1) {
                        let index = u32::from(p.user_data) + dword;
                        if !host.user_data.iter().any(|u| u.index == index) {
                            host.user_data.push(UserData { index, slot: p.slot, root: p.root, dword });
                        }
                    }
                }
                RootType::Descriptor => {
                    let list = match native.used.iter().find(|u| u.slot == p.slot && u.root == p.root).map(|u| u.kind) {
                        Some(ResourceType::Cbv) => &mut host.root_cbvs,
                        Some(ResourceType::Srv) => &mut host.root_srvs,
                        Some(ResourceType::Uav) => &mut host.root_uavs,
                        kind => return Err(format!("root view {} read as {kind:?}", p.slot)),
                    };
                    if !list.contains(&p.slot) {
                        list.push(p.slot);
                    }
                }
                RootType::ImmediateSampler | RootType::ResourceHeap | RootType::SamplerHeap => {}
                RootType::Other(n) => return Err(format!("a root parameter of kind {n}")),
            }
        }
        let tables = native.used.iter().any(|u| u.root == RootType::Table && u.kind != ResourceType::Sampler);
        let mut strides = false;
        for line in lines(text) {
            match &line[..] {
                ["strides"] => strides = true,
                ["user", index, "group-base"] => {
                    let index = number(index)?;
                    if host.user_data.iter().any(|u| u.index == index) {
                        return Err(format!("word {index} twice"));
                    }
                    host.user_data.push(UserData { index, slot: 0, root: RootType::Other(USER_GROUP_BASE), dword: 0 });
                }
                ["sampler", _, a, b, c, d, compare @ ..] => {
                    let word = |w: &str| u32::from_str_radix(w.trim_start_matches("0x"), 16).map_err(|_| format!("`{w}` is no word of a sampler"));
                    let words = [word(a)?, word(b)?, word(c)?, word(d)?];
                    let mut s = StaticSampler::from_words(words);
                    if compare == ["compare"] {
                        s.filter |= 0x80;
                    }
                    host.samplers.push(words);
                    host.static_samplers.push(s);
                }
                _ => return Err(format!("a line of what it binds: {line:?}")),
            }
        }
        for (there, slot) in [(tables, SLOT_TABLES), (strides, SLOT_STRIDES), (tables || strides, SLOT_SHIFTS)] {
            if there {
                host.root_srvs.push(slot);
            }
        }
        host.user_data.sort_by_key(|u| u.index);
        Ok(host)
    }
}

/// Whether every one of ours can be read: its structures, sidecars, and every declared binding.
#[cfg(test)]
pub(crate) fn all() -> bool {
    !OURS.is_empty()
        && OURS.iter().all(|o| {
            let Ok(named) = o.named() else { return false };
            let Ok(all_decl) = declared_all(o.code) else { return false };
            let sidecar_ok = all_decl.iter().all(|&(kind, space, lo, hi)| {
                (lo..=hi.min(lo + 255)).all(|r| match (space, kind) {
                    (ROOT_CBV_SPACE, 2) if r >= u32::from(ROOTED_CBV) => named.cbvs.iter().any(|v| u32::from(v.0) == r),
                    (ROOT_CBV_SPACE, 4) if (u32::from(TABLED_SRV)..u32::from(SLOT_RTAS)).contains(&r) => {
                        named.srvs.iter().any(|v| u32::from(v.0) == r)
                    }
                    (TABLE_SPACE, 3 | 4) => named.tsrvs.iter().any(|v| u32::from(v.0) == r),
                    (TABLE_SPACE, 6 | 7) => named.tuavs.iter().any(|v| u32::from(v.0) == r),
                    _ => true,
                })
            });
            declared(o.code).is_ok()
                && o.sun_block_off.is_none_or(|c| declared(c).is_ok())
                && sidecar_ok
        })
        && OURS.iter().filter(|o| o.sun_block_off.is_some()).count() == 8
        && OURS.iter().filter(|o| o.has_promoted()).count() == 32
        && NATIVE.len() == 8
        && NATIVE.iter().all(|n| {
            [n.code_amd, n.code_nv].into_iter().all(|c| {
                let iface = match n.stage {
                    "mesh" => mesh_interface(c).is_ok(),
                    "pixel" => pixel_interface(c).is_ok(),
                    _ => false,
                };
                declared_all(c).is_ok() && iface && waves_fit(c)
            })
        })
}
