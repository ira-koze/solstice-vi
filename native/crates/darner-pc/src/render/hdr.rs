//! The picture for a screen in HDR (`docs/PC_RENDER.md`, "HDR").
//!
//! The engine asks once, as it starts, whether its picture goes out in high dynamic range, and how dark and bright the screen gets. It is told so if
//! the player wants it (`hdr`) and Windows has HDR on for the screen the window is on; Windows' own switch is only read. From then on the window's
//! buffers have ten bits a colour in PQ over BT.2020, for as long as the program runs: what the engine makes for an ordinary screen is brought there by
//! the present's shader. From Darner's `hdr.rs` (GPL-3.0-or-later).
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;
use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect;

use crate::system::window;

static WANTED: AtomicBool = AtomicBool::new(false);
/// What the engine was told: the screen's darkest, its brightest, and that all over, in nits; none: an ordinary screen.
static TOLD: OnceLock<Option<[f32; 3]>> = OnceLock::new();

/// What the player wants. It counts if it comes before the engine asks.
pub(crate) fn set(on: bool) {
    WANTED.store(on, Relaxed);
}

/// The engine asks. The first answer stays.
pub(crate) fn asked() -> Option<[f32; 3]> {
    *TOLD.get_or_init(|| {
        if !WANTED.load(Relaxed) {
            tracing::info!("HDR: off (the setting `hdr`)");
            return None;
        }
        match its_screen().and_then(|screen| range(&screen)) {
            Ok(all) => {
                let [least, most, whole] = all;
                tracing::info!("HDR: on; the screen goes from {least} to {most} nits, {whole} all over");
                Some(all)
            }
            Err(why) => {
                tracing::warn!("HDR: the picture stays an ordinary one: {why}");
                None
            }
        }
    })
}

fn told() -> Option<[f32; 3]> {
    TOLD.get().copied().flatten()
}

/// Whether the window shows it.
pub(super) fn on() -> bool {
    told().is_some()
}

/// The format of the window's buffers for a picture of `format`.
pub(super) fn buffers(format: DXGI_FORMAT) -> DXGI_FORMAT {
    if told().is_some() { DXGI_FORMAT_R10G10B10A2_UNORM } else { format }
}

/// Tells Windows what is in the window's new buffers. How bright white is there that nobody made for such a screen (nits); 0: they are ordinary ones.
pub(super) fn dress(swap: &IDXGISwapChain3) -> f32 {
    let Some(range) = told() else {
        // Explicitly set standard sRGB color space when HDR is off so mode switches never inherit stale PQ state.
        // SAFETY: plain DXGI queries/configuration on the live swap chain.
        unsafe {
            if let Ok(support) = swap.CheckColorSpaceSupport(DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709)
                && (support & DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT.0 as u32) != 0
            {
                let _ = swap.SetColorSpace1(DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
            }
        }
        return 0.0;
    };
    // SAFETY: plain calls on the window's buffers; the description lives for the call.
    unsafe {
        match swap.CheckColorSpaceSupport(DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020) {
            Ok(support) if (support & DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT.0 as u32) != 0 => {}
            Ok(support) => {
                tracing::warn!("HDR: swap chain does not support HDR10 PQ color space (support={support:#x}); staying in SDR");
                return 0.0;
            }
            Err(e) => {
                tracing::warn!("HDR: CheckColorSpaceSupport(HDR10) failed: {e}; staying in SDR");
                return 0.0;
            }
        }
        if let Err(e) = swap.SetColorSpace1(DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020) {
            tracing::warn!("HDR: the window does not take its colours: {e}; they will look wrong until `hdr` is off");
            return 0.0;
        }
        let of = metadata(range);
        let bytes = std::slice::from_raw_parts((&raw const of).cast::<u8>(), size_of_val(&of));
        // (Without it the screen goes by what it is itself.)
        if let Err(e) = swap.cast::<IDXGISwapChain4>().and_then(|swap| swap.SetHDRMetaData(DXGI_HDR_METADATA_TYPE_HDR10, Some(bytes))) {
            tracing::warn!("HDR: Windows is not told how bright the picture gets: {e}");
        }
    }
    let (white, source) = white_with_source();
    tracing::info!("HDR: the window shows HDR10 (PQ, BT.2020), white of the interface at {white:.0} nits ({source})");
    white
}

fn metadata([least, most, whole]: [f32; 3]) -> DXGI_HDR_METADATA_HDR10 {
    // BT.2020's colours, in parts of 50000.
    DXGI_HDR_METADATA_HDR10 {
        RedPrimary: [35400, 14600],
        GreenPrimary: [8500, 39850],
        BluePrimary: [6550, 2300],
        WhitePoint: [15635, 16450],
        // Whole nits, but the darkest in parts of 10000.
        MaxMasteringLuminance: most.round() as u32,
        MinMasteringLuminance: (least * 10_000.0).round() as u32,
        MaxContentLightLevel: most.round() as u16,
        MaxFrameAverageLightLevel: whole.round() as u16,
    }
}

/// Converts Windows' `DISPLAYCONFIG_SDR_WHITE_LEVEL::SDRWhiteLevel` (`1000` = `80 nits`, `2500` = `200 nits`, ...)
/// into clamped HDR paper-white nits (`80..=500`). Returns `None` for zero/invalid values.
fn sdr_white_level_to_nits(level: u32) -> Option<f32> {
    (level > 0).then(|| ((level as f32) * 80.0 / 1000.0).clamp(80.0, 500.0))
}

/// Resolves HDR UI paper-white nits: explicit `DARNER_HDR_PAPER_WHITE` -> Windows 11 SDR Content Brightness -> `150.0` fallback.
fn resolve_white(env_override: Option<&str>, windows_sdr_nits: Option<f32>) -> (f32, &'static str) {
    if let Some(v) = nits(env_override, 80.0, 500.0) {
        (v, "DARNER_HDR_PAPER_WHITE")
    } else if let Some(v) = windows_sdr_nits.filter(|v| v.is_finite()).map(|v| v.clamp(80.0, 500.0)) {
        (v, "Windows SDR white level")
    } else {
        (150.0, "default")
    }
}

/// Queries Windows 11's SDR Content Brightness slider (`DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL`)
/// for the monitor matching `device_name` (or the first active display if `device_name` is `None`).
fn query_windows_sdr_white_nits(device_name: Option<&[u16]>) -> Option<f32> {
    const QDC_ONLY_ACTIVE_PATHS: u32 = 2;
    const GET_SOURCE_NAME: i32 = 1;
    const GET_SDR_WHITE_LEVEL: i32 = 11;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Luid {
        low: u32,
        high: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Header {
        kind: i32,
        size: u32,
        adapter_id: Luid,
        id: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct SourceName {
        header: Header,
        view_gdi_device_name: [u16; 32],
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct SdrWhiteLevel {
        header: Header,
        sdr_white_level: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct PathSourceInfo {
        adapter_id: Luid,
        id: u32,
        mode_info_idx: u32,
        status_flags: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct PathTargetInfo {
        adapter_id: Luid,
        id: u32,
        mode_info_idx: u32,
        output_technology: u32,
        rotation: u32,
        scaling: u32,
        refresh_num: u32,
        refresh_den: u32,
        scanline_ordering: u32,
        target_available: i32,
        status_flags: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct PathInfo {
        source: PathSourceInfo,
        target: PathTargetInfo,
        flags: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct ModeInfo {
        _raw: [u8; 64],
    }

    const _: () = {
        assert!(size_of::<Header>() == 20);
        assert!(size_of::<SourceName>() == 84);
        assert!(size_of::<SdrWhiteLevel>() == 24);
        assert!(size_of::<PathInfo>() == 72);
        assert!(size_of::<ModeInfo>() == 64);
    };

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetDisplayConfigBufferSizes(flags: u32, num_paths: *mut u32, num_modes: *mut u32) -> i32;
        fn QueryDisplayConfig(
            flags: u32,
            num_paths: *mut u32,
            paths: *mut PathInfo,
            num_modes: *mut u32,
            modes: *mut ModeInfo,
            current_topology_id: *mut u32,
        ) -> i32;
        fn DisplayConfigGetDeviceInfo(packet: *mut Header) -> i32;
    }

    let want_name = device_name.map(|n| &n[..n.iter().position(|&c| c == 0).unwrap_or(n.len())]);
    // SAFETY: standard Win32 DisplayConfig buffer-size + query + device-info structs verified against Win32 ABI.
    unsafe {
        let (mut num_paths, mut num_modes) = (0u32, 0u32);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut num_paths, &mut num_modes) != 0 || num_paths == 0 {
            return None;
        }
        let mut paths = vec![PathInfo::default(); num_paths as usize];
        let mut modes = vec![ModeInfo { _raw: [0; 64] }; num_modes as usize];
        if QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut num_paths, paths.as_mut_ptr(), &mut num_modes, modes.as_mut_ptr(), std::ptr::null_mut()) != 0 {
            return None;
        }
        let mut fallback = None;
        for path in paths.iter().take(num_paths as usize) {
            let mut sdr = SdrWhiteLevel {
                header: Header {
                    kind: GET_SDR_WHITE_LEVEL,
                    size: size_of::<SdrWhiteLevel>() as u32,
                    adapter_id: path.target.adapter_id,
                    id: path.target.id,
                },
                sdr_white_level: 0,
            };
            if DisplayConfigGetDeviceInfo(&mut sdr.header) != 0 {
                continue;
            }
            let Some(level_nits) = sdr_white_level_to_nits(sdr.sdr_white_level) else {
                continue;
            };
            if fallback.is_none() {
                fallback = Some(level_nits);
            }
            if let Some(want) = want_name {
                let mut src = SourceName {
                    header: Header {
                        kind: GET_SOURCE_NAME,
                        size: size_of::<SourceName>() as u32,
                        adapter_id: path.source.adapter_id,
                        id: path.source.id,
                    },
                    view_gdi_device_name: [0; 32],
                };
                if DisplayConfigGetDeviceInfo(&mut src.header) == 0 {
                    let end = src.view_gdi_device_name.iter().position(|&c| c == 0).unwrap_or(src.view_gdi_device_name.len());
                    if &src.view_gdi_device_name[..end] == want {
                        return Some(level_nits);
                    }
                }
            } else {
                return Some(level_nits);
            }
        }
        fallback
    }
}

/// `DARNER_HDR_PAPER_WHITE`: how bright the interface's white is, 80 to 500 nits.
/// Falls back to Windows 11's SDR Content Brightness slider for the window's monitor, then `150.0` nits.
fn white_with_source() -> (f32, &'static str) {
    let env_val = std::env::var("DARNER_HDR_PAPER_WHITE").ok();
    let win_nits = its_screen().ok().and_then(|s| query_windows_sdr_white_nits(Some(&s.DeviceName)));
    resolve_white(env_val.as_deref(), win_nits)
}

fn nits(text: Option<&str>, least: f32, most: f32) -> Option<f32> {
    text?.trim().parse::<f32>().ok().filter(|n| n.is_finite()).map(|n| n.clamp(least, most))
}

/// What the engine is told of a screen, if that is in HDR.
fn range(screen: &DXGI_OUTPUT_DESC1) -> Result<[f32; 3], String> {
    if screen.ColorSpace != DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 {
        return Err(format!("HDR is not on in Windows for the screen the window is on (its colours are of kind {})", screen.ColorSpace.0));
    }
    let said = |name: &str, least, most| nits(std::env::var(name).ok().as_deref(), least, most);
    let wish = [said("DARNER_HDR_MIN_NITS", 0.0001, 10.0), said("DARNER_HDR_MAX_NITS", 200.0, 10_000.0)];
    Ok(usable([screen.MinLuminance, screen.MaxLuminance, screen.MaxFullFrameLuminance], wish))
}

/// Some screens leave these out, or say what cannot be: 0.001 and 1000 nits stand for that. `wish`: the darkest and the brightest, as the player has them.
fn usable([least, most, whole]: [f32; 3], wish: [Option<f32>; 2]) -> [f32; 3] {
    let bright = |v: f32| (v.is_finite() && v > 100.0).then_some(v.min(10_000.0));
    let its = bright(most).unwrap_or(1000.0);
    let most = wish[1].unwrap_or(its);
    let least = wish[0].unwrap_or(if least.is_finite() && least > 0.0 { least.min(1.0) } else { 0.001 });
    [least, most, bright(whole).unwrap_or(its).min(most)]
}

type Place = [i32; 4];

fn place(r: RECT) -> Place {
    [r.left, r.top, r.right, r.bottom]
}

/// The screen with most of the window; before there is one, the first screen, where it will be.
fn its_screen() -> Result<DXGI_OUTPUT_DESC1, String> {
    let mut at = windows_sys::Win32::Foundation::RECT { left: 0, top: 0, right: 1, bottom: 1 };
    if let Some(window) = window::handle() {
        let mut its = at;
        // SAFETY: a plain question; Windows takes any number for a window.
        if unsafe { GetWindowRect(HWND(window as *mut _).0, &mut its) } != 0 {
            at = its;
        }
    }
    let mut all = Vec::new();
    // SAFETY: plain questions about what is plugged in.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(|e| format!("Windows does not name its screens: {e}"))?;
        for card in (0..).map_while(|i| factory.EnumAdapters1(i).ok()) {
            for screen in (0..).map_while(|i| card.EnumOutputs(i).ok()) {
                all.extend(screen.cast::<IDXGIOutput6>().and_then(|screen| screen.GetDesc1()).ok());
            }
        }
    }
    let places: Vec<_> = all.iter().map(|screen| place(screen.DesktopCoordinates)).collect();
    pick([at.left, at.top, at.right, at.bottom], &places).map(|i| all[i]).ok_or_else(|| "Windows names no screen".into())
}

/// Which screen has most of the window, the first of equals; of a window on none, the one whose middle is nearest.
fn pick(window: Place, screens: &[Place]) -> Option<usize> {
    let shared = |s: &Place| {
        let [w, h] = [0, 1].map(|i| i64::from(window[i + 2].min(s[i + 2])) - i64::from(window[i].max(s[i])));
        w.max(0) * h.max(0)
    };
    // (Twice the middle.)
    let middle = |r: &Place| [0, 1].map(|i| i64::from(r[i]) + i64::from(r[i + 2]));
    let far = |s: &Place| {
        let ([x, y], [a, b]) = (middle(&window), middle(s));
        (x - a).pow(2) + (y - b).pow(2)
    };
    (0..screens.len()).min_by_key(|&i| match shared(&screens[i]) {
        0 => (0, far(&screens[i])),
        n => (-n, 0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_is_on_the_screen_that_has_most_of_it() {
        const A: Place = [0, 0, 1920, 1080];
        const B: Place = [1920, 0, 3840, 1080];
        let on = |window| pick(window, &[A, B]);
        assert_eq!([[100, 100, 1000, 900], [1500, 100, 2900, 900], [1500, 100, 2300, 900]].map(on), [Some(0), Some(1), Some(0)]);
        // As much on either; on none.
        assert_eq!([[1420, 0, 2420, 1080], [4000, 0, 4100, 100], [-500, 0, -400, 100]].map(on), [Some(0), Some(1), Some(0)]);
        // Before there is a window: the first screen, wherever it stands in the list.
        assert_eq!((pick([0, 0, 1, 1], &[B, A]), pick(A, &[])), (Some(1), None));
    }

    #[test]
    fn a_screen_that_says_nothing_usable_gets_usual_values() {
        assert_eq!(usable([0.0; 3], [None; 2]), [0.001, 1000.0, 1000.0]);
        assert_eq!(usable([0.01, 800.0, 400.0], [None; 2]), [0.01, 800.0, 400.0]);
        assert_eq!(usable([0.01, 800.0, 0.0], [None; 2]), [0.01, 800.0, 800.0]);
        assert_eq!(usable([f32::NAN, f32::INFINITY, 50.0], [None; 2]), [0.001, 1000.0, 1000.0]);
        assert_eq!(usable([0.01, 800.0, 700.0], [None, Some(600.0)]), [0.01, 600.0, 600.0]);
        assert_eq!(usable([0.01, 800.0, 700.0], [Some(0.0005), None]), [0.0005, 800.0, 700.0]);
    }

    #[test]
    fn only_a_screen_in_hdr_counts() {
        let mut screen = DXGI_OUTPUT_DESC1 { MaxLuminance: 800.0, MaxFullFrameLuminance: 400.0, MinLuminance: 0.01, ..Default::default() };
        assert!(range(&screen).unwrap_err().contains("not on in Windows"));
        screen.ColorSpace = DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
        assert!(range(&screen).is_ok());
    }

    #[test]
    fn windows_is_told_in_its_own_units() {
        let of = metadata([0.005, 1000.0, 400.0]);
        assert_eq!((of.MaxMasteringLuminance, of.MinMasteringLuminance, of.MaxContentLightLevel, of.MaxFrameAverageLightLevel), (1000, 50, 1000, 400));
        assert_eq!((of.RedPrimary, of.WhitePoint), ([35400, 14600], [15635, 16450]));
    }

    #[test]
    fn a_number_of_nits_is_kept_in_its_range() {
        let of = |text| nits(text, 80.0, 500.0);
        assert_eq!([None, Some("x"), Some(" 250 "), Some("20"), Some("9000")].map(of), [None, None, Some(250.0), Some(80.0), Some(500.0)]);
    }

    /// (Nothing in the tests turns it on.)
    #[test]
    fn without_the_setting_everything_is_as_it_was() {
        assert_eq!(asked(), None);
        assert_eq!(buffers(DXGI_FORMAT_R8G8B8A8_UNORM), DXGI_FORMAT_R8G8B8A8_UNORM);
    }

    #[test]
    fn windows_sdr_white_level_and_color_space_dress_rules() {
        // Windows DISPLAYCONFIG_SDR_WHITE_LEVEL scale: 1000 = 80 nits, 2500 = 200 nits, clamped 80..=500.
        assert_eq!(sdr_white_level_to_nits(0), None);
        assert_eq!(sdr_white_level_to_nits(500), Some(80.0));
        assert_eq!(sdr_white_level_to_nits(1000), Some(80.0));
        assert_eq!(sdr_white_level_to_nits(2500), Some(200.0));
        assert_eq!(sdr_white_level_to_nits(3000), Some(240.0));
        assert_eq!(sdr_white_level_to_nits(6250), Some(500.0));
        assert_eq!(sdr_white_level_to_nits(9000), Some(500.0));

        // Precedence: explicit DARNER_HDR_PAPER_WHITE > Windows SDR white level > 150.0 default.
        assert_eq!(resolve_white(Some("280"), Some(200.0)), (280.0, "DARNER_HDR_PAPER_WHITE"));
        assert_eq!(resolve_white(Some("bad"), Some(200.0)), (200.0, "Windows SDR white level"));
        assert_eq!(resolve_white(None, Some(240.0)), (240.0, "Windows SDR white level"));
        assert_eq!(resolve_white(None, Some(900.0)), (500.0, "Windows SDR white level"));
        assert_eq!(resolve_white(None, Some(f32::NAN)), (150.0, "default"));
        assert_eq!(resolve_white(None, None), (150.0, "default"));

        // Live Windows 11 DisplayConfig query must never panic and must return either None or 80..=500 nits.
        if let Some(live_nits) = query_windows_sdr_white_nits(None) {
            assert!((80.0..=500.0).contains(&live_nits), "live SDR white level out of range: {live_nits}");
        }
        if let Ok(screen) = its_screen()
            && let Some(mon_nits) = query_windows_sdr_white_nits(Some(&screen.DeviceName))
        {
            assert!((80.0..=500.0).contains(&mon_nits), "monitor SDR white level out of range: {mon_nits}");
        }

        // Live RX 6950 XT swapchain check: SDR `dress()` explicitly checks & sets G22_NONE_P709 cleanly.
        let Some(gpu) = super::super::testgpu::Gpu::get() else { return };
        // SAFETY: standard DXGI composition swapchain creation on the test GPU queue.
        let swap: IDXGISwapChain3 = unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: 64,
                Height: 32,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                ..Default::default()
            };
            factory.CreateSwapChainForComposition(&gpu.queue, &desc, None).unwrap().cast().unwrap()
        };
        assert_eq!(dress(&swap), 0.0);
        let support = unsafe { swap.CheckColorSpaceSupport(DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709) }.unwrap();
        assert_ne!(support & DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT.0 as u32, 0);
        assert!(gpu.complaints().is_empty(), "{:?}", gpu.complaints());
    }
}
