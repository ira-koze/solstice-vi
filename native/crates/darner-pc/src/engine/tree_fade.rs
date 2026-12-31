//! Longer tree imposter-to-3D dither fade (`DARNER_TREE_FADE`, alias `LARP_TREE_FADE`).
//!
//! In retail build 1.0.2.1, `CS_Tree_BatchCull` crossfades every tree between
//! its flat imposter and 3D mesh over a fixed 5 m band copied from
//! `[r15 + 0x334]` at `0x035A_40D8` (trees only, drawable types `6` and `0x1b`).
//! At driving speed (~20 m/s), 5 m finishes in ~0.25 s (6–7 real frames) and
//! reads like a sudden pop-in even though both sides add up to 1.
//!
//! Replacing that single 9-byte load with a RIP-relative load of the game's own
//! `10.0` (`0x0615_9BD0`, default) or `15.0` (`0x0615_B980`) float constant
//! doubles or triples the smooth dither crossfade without altering `0x0615_A2C4`
//! or the CPU's LOD masks. Set `DARNER_TREE_FADE=0` (or `5` / `off`) to keep
//! the stock 5 m fade, or `DARNER_TREE_FADE=15` for 15 m.
//!
//! Adapted from Tequila `ab869c2` / Clancy `bbe7290` (`tree_fade.rs`, GPL-3.0-or-later).

const SWITCH: &str = "DARNER_TREE_FADE";
const ALIAS: &str = "LARP_TREE_FADE";

/// The title build the offsets are of (retail 1.0.2.1).
const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// Tree-only fade-length load inside `0x035A_3B80`:
/// `vmovss xmm0, dword ptr [r15 + 0x334]`.
const LOAD: usize = 0x035A_40D8;
const STOCK: [u8; 9] = [0xC4, 0xC1, 0x7A, 0x10, 0x87, 0x34, 0x03, 0x00, 0x00];

/// Retail `f32` constants in `.rdata`: `10.0` and `15.0`.
const TEN: usize = 0x0615_9BD0;
const FIFTEEN: usize = 0x0615_B980;

/// `vmovss xmm0, dword ptr [rip + (TEN - (LOAD + 8))]; nop`
const PATCH_10M: [u8; 9] = [0xC5, 0xFA, 0x10, 0x05, 0xF0, 0x5A, 0xBB, 0x02, 0x90];
/// `vmovss xmm0, dword ptr [rip + (FIFTEEN - (LOAD + 8))]; nop`
const PATCH_15M: [u8; 9] = [0xC5, 0xFA, 0x10, 0x05, 0xA0, 0x78, 0xBB, 0x02, 0x90];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fade {
    Ten,
    Fifteen,
}

impl Fade {
    const fn meters(self) -> f32 {
        match self {
            Fade::Ten => 10.0,
            Fade::Fifteen => 15.0,
        }
    }

    const fn constant_rva(self) -> usize {
        match self {
            Fade::Ten => TEN,
            Fade::Fifteen => FIFTEEN,
        }
    }

    const fn bytes(self) -> &'static [u8; 9] {
        match self {
            Fade::Ten => &PATCH_10M,
            Fade::Fifteen => &PATCH_15M,
        }
    }
}

fn choice(primary: Option<&str>, alias: Option<&str>) -> Option<Fade> {
    let Some(raw) = primary.or(alias) else {
        return Some(Fade::Ten);
    };
    let s = raw.trim().to_ascii_lowercase();
    match s.as_str() {
        "" | "1" | "on" | "true" | "yes" | "10" | "10m" => Some(Fade::Ten),
        "15" | "15m" => Some(Fade::Fifteen),
        "0" | "5" | "5m" | "off" | "false" | "no" | "stock" => None,
        _ => {
            tracing::warn!("trees: ignoring unknown {SWITCH}={raw:?}; using 10 m");
            Some(Fade::Ten)
        }
    }
}

fn supported(hash: &str) -> bool {
    hash.eq_ignore_ascii_case(BUILD)
}

unsafe fn matches(at: usize, expected: &[u8]) -> bool {
    // SAFETY: caller guarantees `[at, at + expected.len())` is readable inside the mapped image.
    unsafe { std::slice::from_raw_parts(at as *const u8, expected.len()) == expected }
}

/// Lengthens the tree imposter-to-3D crossfade band from 5 m to 10 m (or 15 m)
/// unless `DARNER_TREE_FADE=0` / `5` / `off` (or `LARP_TREE_FADE`).
///
/// # Safety
/// `base` must be the mapped image of the build `hash`, with no title code
/// running yet.
pub(super) unsafe fn install(hash: &str, base: usize) -> bool {
    let primary = std::env::var(SWITCH).ok();
    let alias = std::env::var(ALIAS).ok();
    let Some(fade) = choice(primary.as_deref(), alias.as_deref()) else {
        tracing::info!("trees: imposter fade kept at stock 5 m ({SWITCH})");
        return false;
    };
    if !supported(hash) {
        tracing::warn!("trees: not this title build, imposter fade stays 5 m");
        return false;
    }
    // SAFETY: by contract.
    let on = unsafe { install_at(base, fade) };
    if on {
        tracing::info!(
            "trees: imposter-to-3D crossfade lengthened from 5 m to {:.0} m ({SWITCH}=0 for stock, 15 for 15 m)",
            fade.meters()
        );
    }
    on
}

unsafe fn install_at(base: usize, fade: Fade) -> bool {
    let want_const = fade.meters().to_le_bytes();
    // SAFETY: caller guarantees `base` is the mapped retail image.
    if unsafe { !matches(base + LOAD, &STOCK) || !matches(base + fade.constant_rva(), &want_const) } {
        tracing::warn!("trees: unexpected fade bytes or constant, kept at stock 5 m");
        return false;
    }
    // SAFETY: verified retail bytes; no title code is running yet.
    match unsafe { darner_loader::patch(base + LOAD, &STOCK, fade.bytes()) } {
        Ok(()) if unsafe { matches(base + LOAD, fade.bytes()) } => true,
        Ok(()) => {
            tracing::warn!("trees: fade patch did not stick, kept at stock 5 m");
            false
        }
        Err(error) => {
            tracing::warn!("trees: fade patch failed ({error}), kept at stock 5 m");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choice_parses_default_and_overrides() {
        assert_eq!(choice(None, None), Some(Fade::Ten));
        assert_eq!(choice(Some(""), None), Some(Fade::Ten));
        assert_eq!(choice(Some("1"), None), Some(Fade::Ten));
        assert_eq!(choice(Some("10"), None), Some(Fade::Ten));
        assert_eq!(choice(Some(" 15 "), None), Some(Fade::Fifteen));
        assert_eq!(choice(Some("15m"), None), Some(Fade::Fifteen));
        assert_eq!(choice(None, Some("15")), Some(Fade::Fifteen));
        assert_eq!(choice(Some("0"), Some("15")), None);
        assert_eq!(choice(Some("5"), None), None);
        assert_eq!(choice(Some("off"), None), None);
        assert_eq!(choice(Some("false"), None), None);
        assert_eq!(choice(Some("stock"), None), None);
        assert_eq!(choice(Some("bogus"), None), Some(Fade::Ten));
    }

    #[test]
    fn rip_relative_loads_point_to_the_game_constants() {
        for fade in [Fade::Ten, Fade::Fifteen] {
            let b = fade.bytes();
            assert_eq!(&b[..4], &[0xC5, 0xFA, 0x10, 0x05]);
            assert_eq!(b[8], 0x90);
            let disp = i32::from_le_bytes(b[4..8].try_into().unwrap()) as isize;
            let target = (LOAD as isize + 8 + disp) as usize;
            assert_eq!(target, fade.constant_rva());
        }
    }

    #[test]
    fn only_the_retail_build_is_supported() {
        assert!(supported(BUILD));
        assert!(supported(&BUILD.to_ascii_uppercase()));
        assert!(!supported(&"0".repeat(64)));
        assert!(!supported(""));
    }

    #[test]
    fn non_retail_image_is_left_untouched() {
        let image = vec![0u8; FIFTEEN + 16];
        // SAFETY: private zeroed test buffer covering `FIFTEEN + 16`.
        assert!(!unsafe { install_at(image.as_ptr() as usize, Fade::Ten) });
        assert!(image.iter().all(|&b| b == 0));
    }

    #[test]
    fn matching_image_is_patched_for_both_lengths() {
        for fade in [Fade::Ten, Fade::Fifteen] {
            let mut image = vec![0u8; FIFTEEN + 16];
            image[LOAD..LOAD + 9].copy_from_slice(&STOCK);
            image[fade.constant_rva()..fade.constant_rva() + 4].copy_from_slice(&fade.meters().to_le_bytes());
            // SAFETY: private writable test buffer covering all patched RVAs.
            assert!(unsafe { install_at(image.as_ptr() as usize, fade) });
            assert_eq!(&image[LOAD..LOAD + 9], fade.bytes());
            assert_eq!(&image[fade.constant_rva()..fade.constant_rva() + 4], &fade.meters().to_le_bytes());
        }
    }

    #[test]
    #[ignore = "needs the game's program (HUSTLER_TEST_PROGRAM)"]
    fn tree_fade_sites_match_retail_pe() {
        let file = std::fs::read(std::env::var("HUSTLER_TEST_PROGRAM").expect("HUSTLER_TEST_PROGRAM")).unwrap();
        let info = darner_pe::ImageInfo::parse(&file).unwrap();
        let load_off = info.rva_to_file_offset(LOAD as u32).unwrap() as usize;
        assert_eq!(&file[load_off..load_off + STOCK.len()], &STOCK);
        let ten_off = info.rva_to_file_offset(TEN as u32).unwrap() as usize;
        assert_eq!(&file[ten_off..ten_off + 4], &10.0f32.to_le_bytes());
        let fifteen_off = info.rva_to_file_offset(FIFTEEN as u32).unwrap() as usize;
        assert_eq!(&file[fifteen_off..fifteen_off + 4], &15.0f32.to_le_bytes());
    }
}
