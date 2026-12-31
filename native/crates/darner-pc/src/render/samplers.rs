//! The engine's samplers (`docs/PC_RENDER.md`, "The device").
//!
//! It describes one in the console's words, which name the fields of the card there, and has 16 bytes for it, into which a description of the PC's
//! does not fit. So what is written there is a number: which one of those made so far it is.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

use darner_game::settings::{MIP_AUTO, MIP_AUTO_SOFT};
use windows::Win32::Graphics::Direct3D12::*;

use super::records::Numbers;

/// Sentinel matching `Darner 578f8db` (`MIP_NONE = 102.0`): explicit `0` (suppress even RAGE's word-12 upscaler bias).
const MIP_NONE: f64 = 102.0;

const TAG: u32 = u32::from_le_bytes(*b"smPC");
/// Room for as many as differ. (The engine has 128 at a time.)
const ROOM: usize = 4096;

/// A sampler's record.
pub(super) type Record = [u32; 4];
/// `D3D12_SAMPLER_DESC` as words.
pub(super) type Desc = [u32; 13];

pub(super) struct Samplers {
    numbers: Numbers<Desc>,
    /// Texels an anisotropic sampler takes at least (`DARNER_ANISO`).
    texels: u32,
    /// Whether wrapped 2D trilinear samplers are also promoted to anisotropic (`Darner-upstream 261a761c` + live `bisect::aniso_all()`).
    all: fn() -> bool,
    /// What the player wants added to the level they read, in place of what the engine adds for its upscaler. `None`: keep the engine's word 12.
    bias: fn() -> Option<f32>,
}

impl Samplers {
    pub(super) fn new() -> Samplers {
        Samplers { numbers: Numbers::new(ROOM), texels: finer().0, all: super::bisect::aniso_all, bias }
    }

    /// What the engine keeps for the sampler it describes. `None`: there is no room for another one.
    pub(super) fn record(&self, described: &[u32; 27]) -> Option<Record> {
        let d = sharpened(plain(described), (self.texels, (self.all)()));
        let d = match (self.bias)() {
            Some(bias) => moved(d, bias),
            None => for_its_upscaler(d, f32::from_bits(described[12]), texture_bias()),
        };
        // SAFETY: 52 bytes of numbers.
        let words = unsafe { (&raw const d).cast::<Desc>().read() };
        Some([TAG, self.numbers.number(&words)?.into(), 0, 0])
    }

    /// What a record says.
    pub(super) fn read(&self, r: &Record) -> Option<&Desc> {
        (r[0] == TAG).then(|| self.numbers.at(r[1] as usize)).flatten()
    }
}

/// `DARNER_ANISO`: 16 texels unless it says otherwise (0: as the engine wants it, which is one).
/// `DARNER_ANISO_ALL=0`: disable upgrading wrapped 2D trilinear samplers (`MIN_MAG_MIP_LINEAR`, `WRAP && WRAP`) to anisotropic.
/// Defaults ON (`Darner-upstream 261a761c` + live-bisectable via `bisect::aniso_all()`), while `CLAMP`/`MIRROR`/`BORDER`
/// water/reflection/cubemap/LUT mip pyramids remain excluded by [`is_wrapped_2d_surface`].
fn aniso_all(asked: Option<&str>) -> bool {
    !asked.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

/// Whether the sampler addresses a tiled 2D world surface (`AddressU == WRAP && AddressV == WRAP`).
/// Excludes `CLAMP`/`MIRROR`/`BORDER` samplers used for screen-space water reflection/refraction buffers,
/// water heightfield/normal/foam mip pyramids, cubemaps, and LUTs.
fn is_wrapped_2d_surface(d: &D3D12_SAMPLER_DESC) -> bool {
    d.AddressU == D3D12_TEXTURE_ADDRESS_MODE_WRAP && d.AddressV == D3D12_TEXTURE_ADDRESS_MODE_WRAP
}

fn finer() -> (u32, bool) {
    static SAID: OnceLock<(u32, bool)> = OnceLock::new();
    *SAID.get_or_init(|| {
        let var = |name| std::env::var(name).ok();
        let texels = var("DARNER_ANISO").and_then(|v| v.trim().parse::<u32>().ok()).map_or(16, |n| n.min(16));
        (texels, aniso_all(var("DARNER_ANISO_ALL").as_deref()))
    })
}

/// `DARNER_PC_STATIC_ANISO=0`: disable upgrading embedded static samplers (`rootsig.rs` + Unified Bindless palette)
/// to 16x anisotropic filtering (`recompdev/tequila` `cabaf60`). Also follows `DARNER_ANISO` (`0`/`1` disables).
fn static_aniso_enabled(asked: Option<&str>, texels: u32) -> bool {
    texels >= 2 && !asked.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

pub(super) fn programs_finer() -> bool {
    static SAID: OnceLock<bool> = OnceLock::new();
    *SAID.get_or_init(|| static_aniso_enabled(std::env::var("DARNER_PC_STATIC_ANISO").ok().as_deref(), finer().0))
}

/// Effective `MaxAnisotropy` for an embedded static sampler (pure helper for unit tests + `rootsig.rs`).
#[inline]
pub(super) fn static_aniso_texels_with(filter: u32, max_anisotropy: u32, texels: u32, enabled: bool) -> u32 {
    if enabled && texels >= 2 && filter == D3D12_FILTER_ANISOTROPIC.0 as u32 && max_anisotropy > 1 {
        max_anisotropy.max(texels).min(16)
    } else {
        max_anisotropy
    }
}

/// Effective `MaxAnisotropy` for an embedded static sampler using the configured `DARNER_ANISO` texel cap.
#[inline]
pub(super) fn static_aniso_texels(filter: u32, max_anisotropy: u32, enabled: bool) -> u32 {
    static_aniso_texels_with(filter, max_anisotropy, finer().0, enabled)
}

/// Upgrades an embedded static sampler descriptor for the Unified Bindless `SamplerDescriptorHeap[1984..2011]` palette:
/// promotes anisotropic (`D3D12_FILTER_ANISOTROPIC`, `MaxAnisotropy > 1`) embedded samplers to 16x AF (respecting
/// `DARNER_ANISO` and `DARNER_PC_STATIC_ANISO=0`) and applies any configured F1 texture LOD bias on wrapped 2D surfaces.
pub(super) fn upgrade_static_sampler_desc_with(
    mut d: D3D12_SAMPLER_DESC,
    texels: u32,
    enabled: bool,
    player_bias: Option<f32>,
) -> D3D12_SAMPLER_DESC {
    d.MaxAnisotropy = static_aniso_texels_with(d.Filter.0 as u32, d.MaxAnisotropy, texels, enabled);
    if let Some(b) = player_bias {
        d = moved(d, b);
    }
    d
}

pub(super) fn upgrade_static_sampler_desc(d: D3D12_SAMPLER_DESC) -> D3D12_SAMPLER_DESC {
    upgrade_static_sampler_desc_with(d, finer().0, programs_finer(), bias())
}

/// `DARNER_TEXTURE_BIAS`: how the engine's second LOD bias (word 12, `log2(drawn / output) - 1`) is applied when
/// the player's F1 `Texture LOD bias` is `"off"` (default):
/// - unset / `""` / `"raw"` (default): `Some(0.0)` — apply RAGE's word-12 upscaler bias verbatim (matches console,
///   restores full texture sharpness under FSR 4.1.2, and fixes RT hit-shader `230256e20bfd61ab` opaque-black window-alpha glass reflections).
/// - `"off"` / `"none"` / `"false"`: `None` — ignore word 12 (legacy soft look).
/// - `<0.0..=2.0>`: soften negative word-12 bias toward 0 by that many mip levels (e.g. `0.5` for less grating/cloth shimmer).
///
/// Ported from `TrustNo1/Darner` (`578f8db`) + `Macko/hustler-amd` (`49fc650`, GPL-3.0-or-later).
fn texture_bias_said(said: Option<&str>) -> Option<f32> {
    match said.map(str::trim) {
        None | Some("") => Some(0.0),
        Some(v) if v.eq_ignore_ascii_case("raw") => Some(0.0),
        Some(v) if v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("none") || v.eq_ignore_ascii_case("false") => None,
        Some(n) => n.parse::<f32>().ok().filter(|n| n.is_finite()).map(|n| n.clamp(0.0, 2.0)),
    }
}

fn texture_bias() -> Option<f32> {
    static SAID: OnceLock<Option<f32>> = OnceLock::new();
    *SAID.get_or_init(|| {
        let v = texture_bias_said(std::env::var("DARNER_TEXTURE_BIAS").ok().as_deref());
        tracing::info!(?v, "PC renderer: samplers: word-12 upscaler LOD bias (DARNER_TEXTURE_BIAS=raw|off|<0..2>)");
        v
    })
}

/// What the player wants added to the level of every sampler of surfaces, the bits of it ([`darner_game::settings::Target::MipBias`]).
static BIAS: AtomicU32 = AtomicU32::new(0);

/// Counts for the samplers the engine makes from then on, which it does as it starts.
pub(crate) fn set_bias(bias: Option<f64>) {
    BIAS.store((bias.unwrap_or(0.0) as f32).to_bits(), Relaxed);
}

fn bias() -> Option<f32> {
    let wanted = f32::from_bits(BIAS.load(Relaxed));
    if wanted == 0.0 {
        return None;
    }
    let part = super::upscaler::part();
    let added = added(wanted, part);
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::info!("PC renderer: {added:+.3} is added to the level of textures (part of the output that is drawn: {part:?})"));
    Some(added)
}

/// `part`: how much of the output's width is drawn for an upscaler of ours. The scene has fewer pixels than the screen then, and textures would be read
/// a level too coarse for it; NVIDIA's guide for DLSS wants one level more on top. At Native AA (`part >= 0.99`, i.e. DLAA or FSR 4.1.2 Native AA),
/// render resolution already matches output resolution so automatic bias stays `0.0` (preventing `-1.0` mip shimmer).
fn added(wanted: f32, part: Option<f32>) -> f32 {
    let coarser = part.filter(|&p| p > 0.0 && p < 0.99).map(f32::log2);
    match f64::from(wanted) {
        MIP_AUTO => coarser.map_or(0.0, |c| c - 1.0),
        MIP_AUTO_SOFT => coarser.unwrap_or(0.0),
        MIP_NONE => 0.0,
        _ => wanted,
    }
}

/// Applies RAGE's second per-sampler LOD bias (`second`, console word 12: `log2(drawn / output) - 1` on material
/// samplers while an upscaler enlarges the image, `0` on all others). Console hardware clamps it to `[-2.0, 31/16]`.
/// Restores crisp mip selection under FSR 4.1.2 and fixes RT hit-shader `230256e20bfd61ab` opaque-black window-alpha glass!
fn for_its_upscaler(mut d: D3D12_SAMPLER_DESC, second: f32, soften: Option<f32>) -> D3D12_SAMPLER_DESC {
    let Some(soften) = soften else { return d };
    if second.is_finite() && second != 0.0 {
        let clamped = second.clamp(-2.0, 31.0 / 16.0);
        let effective = if clamped < 0.0 { (clamped + soften).min(0.0) } else { clamped };
        d.MipLODBias = (d.MipLODBias + effective).clamp(D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX);
    }
    d
}

/// True when the sampler spans at least one full mip transition (filters out single-mip and sub-1.0 fractional clamps).
fn is_multi_mip(d: &D3D12_SAMPLER_DESC) -> bool {
    d.MinLOD.is_finite() && d.MaxLOD.is_finite() && (d.MaxLOD - d.MinLOD) >= 1.0
}

/// With `bias` added to the level it reads. Restricted strictly to wrapped 2D multi-mip linear/anisotropic material
/// samplers (`WRAP && WRAP`, both `MIN_LINEAR` and `MAG_LINEAR` or `ANISOTROPIC`) so point-filtered LUTs,
/// virtual-texture indirection tables, `CLAMP` water/reflection/SDF/UI samplers, cubemaps, comparison, and min/max
/// samplers are never biased. (From Darner's `mip_bias.rs`, GPL-3.0-or-later.)
fn moved(mut d: D3D12_SAMPLER_DESC, bias: f32) -> D3D12_SAMPLER_DESC {
    let filter = d.Filter.0;
    let linear_material = (filter & 0x40) != 0 || (filter & 0x14) == 0x14;
    let looks = filter >> 7 == 0 && d.ComparisonFunc.0 <= 1 && is_multi_mip(&d) && linear_material && is_wrapped_2d_surface(&d);
    if bias != 0.0 && looks {
        d.MipLODBias = (d.MipLODBias + bias).clamp(D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX);
    }
    d
}

/// The engine's description as the PC has it. Its words: flags; how it mixes texels when it magnifies and when it shrinks (0 not, 1 four of them,
/// 2 and 3 the same with several samples), levels (0: there is only the first, 1 not, 2 two of them) and depth; what it makes of the texels (0 their mix,
/// 1 the least, 2 the greatest); how it goes on past the edges, three words; the least and the greatest level and what is added to it (decimals);
/// another such; samples; two words on those; the comparison; the colour past the edges, four words; the rest is the console's.
fn plain(w: &[u32; 27]) -> D3D12_SAMPLER_DESC {
    const COMPARES: std::ops::RangeInclusive<u32> = 2..=7;
    let number = |i: usize| f32::from_bits(w[i]);
    let mixes = |f: u32| u32::from(f == 1 || f == 3);
    let several = w[1] >= 2 || w[2] >= 2;
    // (There the instruction says that it compares, and the sampler only how. Here a sampler that compares is another one.)
    let makes = match w[5] {
        1 => 2,
        2 => 3,
        _ => u32::from(COMPARES.contains(&w[16])),
    };
    let filter = if several { 0x55 } else { mixes(w[2]) << 4 | mixes(w[1]) << 2 | u32::from(w[3] == 2) };
    let past = |i: usize| D3D12_TEXTURE_ADDRESS_MODE(w[i] as i32);
    D3D12_SAMPLER_DESC {
        Filter: D3D12_FILTER((makes << 7 | filter) as i32),
        AddressU: past(6),
        AddressV: past(7),
        AddressW: past(8),
        MipLODBias: number(11),
        MaxAnisotropy: if several { w[13].clamp(1, 16) } else { 1 },
        ComparisonFunc: D3D12_COMPARISON_FUNC(w[16].max(1) as i32),
        BorderColor: [17, 18, 19, 20].map(number),
        MinLOD: number(9),
        MaxLOD: number(if w[3] == 0 { 9 } else { 10 }),
    }
}

/// The picture setting of every game on the PC: surfaces seen at a slant are read with up to `texels` samples.
/// Strictly excludes comparison, min/max, single-mip/sub-1-mip, point/mixed-point LUT & indirection samplers,
/// intentional blur pyramids (`MipLODBias >= 2.0`), and non-`WRAP` (`CLAMP`/`MIRROR`/`BORDER`) water/UI/SDF samplers.
fn sharpened(mut d: D3D12_SAMPLER_DESC, (texels, all): (u32, bool)) -> D3D12_SAMPLER_DESC {
    let filter = d.Filter.0;
    let looks = filter >> 7 == 0 && d.ComparisonFunc.0 <= 1 && is_multi_mip(&d);
    let (several, two_levels) = (filter & 0x40 != 0, filter & 0x15 == 0x15);
    let blur_pyramid = d.MipLODBias >= 2.0;
    if texels >= 2 && looks && (several || two_levels && all && !blur_pyramid && is_wrapped_2d_surface(&d)) {
        d.Filter = D3D12_FILTER_ANISOTROPIC;
        d.MaxAnisotropy = d.MaxAnisotropy.max(texels).min(16);
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::textures::as_desc;

    fn described_addressed(filters: [u32; 3], makes: u32, compares: u32, address: [u32; 3]) -> [u32; 27] {
        let mut w = [0; 27];
        w[1..4].copy_from_slice(&filters);
        (w[5], w[16]) = (makes, compares);
        w[6..9].copy_from_slice(&address);
        (w[9], w[10], w[11], w[13]) = (0, 8f32.to_bits(), (-0.5f32).to_bits(), 1);
        w[17..21].copy_from_slice(&[1f32, 0.5, 0.25, 1.0].map(f32::to_bits));
        w
    }

    fn described(filters: [u32; 3], makes: u32, compares: u32) -> [u32; 27] {
        described_addressed(filters, makes, compares, [1, 2, 3])
    }

    #[test]
    fn a_sampler_is_the_same_on_the_pc() {
        let filter = |filters, makes, compares| plain(&described(filters, makes, compares)).Filter;
        assert_eq!(filter([0, 0, 1], 0, 0), D3D12_FILTER_MIN_MAG_MIP_POINT);
        assert_eq!(filter([1, 1, 2], 0, 0), D3D12_FILTER_MIN_MAG_MIP_LINEAR);
        assert_eq!(filter([1, 0, 1], 0, 0), D3D12_FILTER_MIN_POINT_MAG_LINEAR_MIP_POINT);
        assert_eq!(filter([1, 1, 1], 0, 4), D3D12_FILTER_COMPARISON_MIN_MAG_LINEAR_MIP_POINT);
        assert_eq!(filter([1, 1, 1], 0, 8), D3D12_FILTER_MIN_MAG_LINEAR_MIP_POINT, "always is no comparison");
        assert_eq!(filter([1, 1, 2], 1, 0), D3D12_FILTER_MINIMUM_MIN_MAG_MIP_LINEAR);
        assert_eq!(filter([0, 0, 1], 2, 0), D3D12_FILTER_MAXIMUM_MIN_MAG_MIP_POINT);
        assert_eq!(filter([3, 3, 2], 0, 0), D3D12_FILTER_ANISOTROPIC);
        let d = plain(&described([3, 3, 2], 0, 0));
        assert_eq!((d.AddressU.0, d.AddressV.0, d.AddressW.0, d.MaxAnisotropy, d.ComparisonFunc.0), (1, 2, 3, 1, 1));
        assert_eq!((d.MipLODBias, d.MinLOD, d.MaxLOD, d.BorderColor), (-0.5, 0.0, 8.0, [1.0, 0.5, 0.25, 1.0]));
        assert_eq!(plain(&described([1, 1, 0], 0, 0)).MaxLOD, 0.0, "only the first level");
    }

    #[test]
    fn slanted_surfaces_are_read_with_more_texels() {
        let of = |filters, makes, compares, address, finer| {
            let d = sharpened(plain(&described_addressed(filters, makes, compares, address)), finer);
            (d.Filter, d.MaxAnisotropy)
        };
        assert_eq!(of([3, 3, 2], 0, 0, [1, 1, 1], (16, false)), (D3D12_FILTER_ANISOTROPIC, 16));
        assert_eq!(of([3, 3, 2], 0, 0, [1, 1, 1], (0, false)), (D3D12_FILTER_ANISOTROPIC, 1));
        assert_eq!(of([1, 1, 2], 0, 0, [1, 1, 1], (16, false)), (D3D12_FILTER_MIN_MAG_MIP_LINEAR, 1));
        assert_eq!(of([1, 1, 2], 0, 0, [1, 1, 1], (8, true)), (D3D12_FILTER_ANISOTROPIC, 8));
        // CLAMP / MIRROR / BORDER trilinear samplers (water pyramids, reflection buffers, cubemaps, LUTs) must never be promoted.
        for non_wrap in [[3, 3, 3], [1, 3, 3], [3, 1, 3], [1, 2, 3], [4, 4, 4]] {
            assert_eq!(of([1, 1, 2], 0, 0, non_wrap, (16, true)), (D3D12_FILTER_MIN_MAG_MIP_LINEAR, 1), "{non_wrap:?}");
        }
        assert_eq!(of([1, 1, 2], 0, 4, [1, 1, 1], (8, true)), (D3D12_FILTER_COMPARISON_MIN_MAG_MIP_LINEAR, 1));
        assert_eq!(of([3, 3, 2], 2, 0, [1, 1, 1], (8, true)), (D3D12_FILTER_MAXIMUM_ANISOTROPIC, 1));
        assert_eq!(of([3, 3, 0], 0, 0, [1, 1, 1], (8, true)), (D3D12_FILTER_ANISOTROPIC, 1), "one level");
    }

    #[test]
    fn surfaces_are_read_finer_or_coarser() {
        let near = |a: f32, b: f32| assert!((a - b).abs() < 1e-3, "{a} {b}");
        let (auto, soft) = (MIP_AUTO as f32, MIP_AUTO_SOFT as f32);
        near(added(auto, Some(0.5)), -2.0);
        near(added(auto, Some(2.0 / 3.0)), -1.585);
        near(added(soft, Some(0.5)), -1.0);
        // Native AA (DLAA / FSR 4.1.2 Native AA, part >= 0.99) keeps automatic mip bias at 0.0 instead of -1.0.
        assert_eq!([added(auto, Some(1.0)), added(soft, Some(1.0)), added(auto, Some(0.995))], [0.0, 0.0, 0.0]);
        assert_eq!([added(auto, None), added(soft, None), added(-1.5, None), added(0.5, Some(0.5))], [0.0, 0.0, -1.5, 0.5]);
        let of = |filters, makes, compares, address, by| moved(plain(&described_addressed(filters, makes, compares, address)), by).MipLODBias;
        assert_eq!(of([1, 1, 2], 0, 0, [1, 1, 1], -1.0), -1.5, "wrapped 2D surface gets bias on top of the engine's own");
        assert_eq!(of([3, 3, 2], 0, 0, [1, 1, 3], -20.0), D3D12_MIP_LOD_BIAS_MIN, "wrapped U/V surface clamps to D3D12 min");
        for non_wrap in [[3, 3, 3], [1, 3, 3], [3, 1, 3], [1, 2, 3], [4, 4, 4]] {
            assert_eq!(of([1, 1, 2], 0, 0, non_wrap, -1.0), -0.5, "CLAMP/non-wrap sampler {non_wrap:?} must not be biased");
            assert_eq!(of([3, 3, 2], 0, 0, non_wrap, -1.0), -0.5, "CLAMP/non-wrap aniso {non_wrap:?} must not be biased");
        }
        for kept in [
            of([1, 1, 2], 0, 4, [1, 1, 1], -1.0),
            of([1, 1, 2], 1, 0, [1, 1, 1], -1.0),
            of([1, 1, 0], 0, 0, [1, 1, 1], -1.0),
            of([0, 0, 2], 0, 0, [1, 1, 1], -1.0),
            of([1, 1, 2], 0, 0, [1, 1, 1], 0.0),
        ] {
            assert_eq!(kept, -0.5);
        }
    }

    /// Without word 12 the glass of a window was opaque-black solid to RT hit-shader `230256e20bfd61ab`
    /// (its texture is 1024 texels wide, of which 128 are loaded) and textures read up to 2 mips too coarse under FSR 4.1.2.
    #[test]
    fn what_the_engine_adds_for_its_upscaler_is_kept_unless_the_player_chose() {
        assert_eq!(
            [None, Some(""), Some("raw"), Some("off"), Some("none"), Some(" 0.5 "), Some("9"), Some("NaN")].map(texture_bias_said),
            [Some(0.0), Some(0.0), Some(0.0), None, None, Some(0.5), Some(2.0), None]
        );
        let level = |second: f32, address: [u32; 3], bias_fn: fn() -> Option<f32>| {
            let all = Samplers { numbers: Numbers::new(1), texels: 16, all: || true, bias: bias_fn };
            let mut w = described_addressed([1, 1, 2], 0, 0, address);
            w[12] = second.to_bits();
            let d: D3D12_SAMPLER_DESC = as_desc(all.read(&all.record(&w).unwrap()).unwrap());
            d.MipLODBias
        };
        assert_eq!(level(-1.75, [1, 1, 1], || None), -2.25, "word 12 added on top of word 11 by default");
        // Even CLAMP glass/window samplers carry RAGE's own word 12 when RAGE requests it!
        assert_eq!(level(-1.75, [3, 3, 3], || None), -2.25, "CLAMP material sampler honors RAGE word 12");
        assert_eq!([level(0.0, [1, 1, 1], || None), level(f32::NAN, [1, 1, 1], || None)], [-0.5; 2]);
        assert_eq!(level(-9.0, [1, 1, 1], || None), -2.5, "clamped to console hardware min -2.0");
        assert_eq!(level(9.0, [1, 1, 1], || None), -0.5 + 31.0 / 16.0, "clamped to console hardware max 31/16");
        assert_eq!(level(-1.75, [1, 1, 1], || Some(-1.0)), -1.5, "player F1 bias replaces word 12, not stacks");
        assert_eq!(level(-1.75, [1, 1, 1], || Some(added(MIP_NONE as f32, Some(0.5)))), -0.5, "MIP_NONE suppresses word 12");
        // Softening & off via `DARNER_TEXTURE_BIAS`.
        let base = plain(&described_addressed([1, 1, 2], 0, 0, [1, 1, 1]));
        assert_eq!(for_its_upscaler(base, -1.0, None).MipLODBias, -0.5);
        assert_eq!(for_its_upscaler(base, -1.0, Some(0.25)).MipLODBias, -1.25);
        assert_eq!(for_its_upscaler(base, -0.5, Some(1.0)).MipLODBias, -0.5, "softening never turns negative bias positive");
    }

    #[test]
    fn a_record_says_which_sampler_it_is() {
        let all = Samplers { numbers: Numbers::new(2), texels: 16, all: || false, bias: || None };
        let (a, b) = (described([1, 1, 2], 0, 0), described([0, 0, 1], 0, 0));
        let (first, second) = (all.record(&a).unwrap(), all.record(&b).unwrap());
        assert_ne!(first, second);
        assert_eq!(all.record(&a), Some(first));
        let d: D3D12_SAMPLER_DESC = as_desc(all.read(&second).unwrap());
        assert_eq!((d.Filter, d.MaxLOD), (D3D12_FILTER_MIN_MAG_MIP_POINT, 8.0));
        assert!(all.record(&described([3, 3, 2], 0, 0)).is_none(), "there is no room");
        assert!(all.read(&[0; 4]).is_none() && all.read(&[TAG, 7, 0, 0]).is_none());
    }

    #[test]
    fn trilinear_anisotropy_defaults_on_with_zero_opt_out_and_live_toggle() {
        assert!(aniso_all(None));
        assert!(aniso_all(Some("1")));
        assert!(aniso_all(Some("true")));
        assert!(!aniso_all(Some("0")));
        assert!(!aniso_all(Some(" 0 ")));
        assert!(!aniso_all(Some("off")));
        assert!(!aniso_all(Some("FALSE")));
        let promoted = Samplers { numbers: Numbers::new(4), texels: 16, all: || true, bias: || None };
        let wrap_trilinear = described_addressed([1, 1, 2], 0, 0, [1, 1, 1]);
        let r = promoted.record(&wrap_trilinear).unwrap();
        let d: D3D12_SAMPLER_DESC = as_desc(promoted.read(&r).unwrap());
        assert_eq!((d.Filter, d.MaxAnisotropy), (D3D12_FILTER_ANISOTROPIC, 16));
    }

    #[test]
    fn point_luts_indirection_sub_mip_and_blur_samplers_are_never_altered() {
        // Mixed point/linear lookup/indirection samplers must NEVER receive negative MipBias or forced AF.
        for mixed in [[1, 0, 2], [0, 1, 2], [0, 0, 2], [1, 0, 1], [0, 1, 1]] {
            let base = plain(&described_addressed(mixed, 0, 0, [1, 1, 1]));
            let after_af = sharpened(base, (16, true));
            let after_bias = moved(after_af, -1.0);
            assert_eq!(after_af.Filter, base.Filter, "mixed/point filter {mixed:?} must not be promoted to AF");
            assert_eq!(after_af.MaxAnisotropy, 1);
            assert_eq!(after_bias.MipLODBias, base.MipLODBias, "mixed/point filter {mixed:?} must not receive MipBias");
        }
        // Sub-1.0 fractional mip range (`MinLOD=0.0, MaxLOD=0.5`) is single-mip and must not be promoted or biased.
        let mut sub_mip = described_addressed([1, 1, 2], 0, 0, [1, 1, 1]);
        sub_mip[10] = 0.5f32.to_bits();
        let sub_desc = plain(&sub_mip);
        assert_eq!(sharpened(sub_desc, (16, true)).Filter, D3D12_FILTER_MIN_MAG_MIP_LINEAR);
        assert_eq!(moved(sub_desc, -1.0).MipLODBias, sub_desc.MipLODBias);
        // Intentional blur/bloom pyramid (`MipLODBias >= 2.0`) must not be forced to 16x AF.
        let mut blur = described_addressed([1, 1, 2], 0, 0, [1, 1, 1]);
        blur[11] = 2.0f32.to_bits();
        let blur_desc = plain(&blur);
        assert_eq!(sharpened(blur_desc, (16, true)).Filter, D3D12_FILTER_MIN_MAG_MIP_LINEAR);
    }

    #[test]
    fn embedded_static_samplers_upgrade_aniso_to_16x_with_opt_out_and_lod_bias() {
        assert!(static_aniso_enabled(None, 16));
        assert!(static_aniso_enabled(Some("1"), 8));
        assert!(!static_aniso_enabled(Some("0"), 16));
        assert!(!static_aniso_enabled(Some("off"), 16));
        assert!(!static_aniso_enabled(None, 1));
        assert!(!static_aniso_enabled(None, 0));

        // Existing anisotropic static samplers (2x/4x/8x) promote to 16x; non-aniso & 1x stay untouched.
        assert_eq!(static_aniso_texels_with(0x55, 4, 16, true), 16);
        assert_eq!(static_aniso_texels_with(0x55, 8, 16, true), 16);
        assert_eq!(static_aniso_texels_with(0x55, 2, 16, true), 16);
        assert_eq!(static_aniso_texels_with(0x55, 8, 4, true), 8, "never downgrade below original aniso");
        assert_eq!(static_aniso_texels_with(0x55, 4, 16, false), 4, "opt-out keeps original aniso");
        assert_eq!(static_aniso_texels_with(0x55, 1, 16, true), 1);
        assert_eq!(static_aniso_texels_with(0x15, 4, 16, true), 4, "trilinear filter untouched");
        assert_eq!(static_aniso_texels_with(0x00, 1, 16, true), 1, "point filter untouched");
        assert_eq!(static_aniso_texels_with(0x95, 1, 16, true), 1, "comparison filter untouched");

        // Unified Bindless palette upgrade promotes all 5 anisotropic entries (indices 10, 13, 15, 17, 18) to 16x
        // and only applies player LOD bias to wrapped 2D multi-mip surfaces (leaving CLAMP/BORDER untouched).
        let mut promoted = 0usize;
        super::super::sampler_places::populate_unified(|_slot, desc| {
            let up = upgrade_static_sampler_desc_with(*desc, 16, true, Some(-1.0));
            if desc.Filter == D3D12_FILTER_ANISOTROPIC && desc.MaxAnisotropy > 1 {
                assert_eq!(up.MaxAnisotropy, 16);
                promoted += 1;
            } else {
                assert_eq!(up.MaxAnisotropy, desc.MaxAnisotropy);
            }
            if desc.AddressU != D3D12_TEXTURE_ADDRESS_MODE_WRAP || desc.AddressV != D3D12_TEXTURE_ADDRESS_MODE_WRAP {
                assert_eq!(up.MipLODBias, desc.MipLODBias, "non-wrap static sampler must not get LOD bias");
            }
        });
        assert_eq!(promoted, 5, "all 5 anisotropic unified static samplers must upgrade to 16x AF");
    }
}
