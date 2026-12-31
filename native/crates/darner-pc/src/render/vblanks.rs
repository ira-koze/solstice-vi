//! Integer-divisor V-Sync pacing for fixed-refresh displays (60/120 Hz) with bounded flip-queue draining.
//!
//! When V-Sync is ON without tearing (non-VRR fixed-refresh display), frame generation and warp are OFF,
//! and the player's frame rate cap cleanly divides the display's exact rational refresh rate (e.g. 60 FPS on
//! 120 Hz -> 2 vblanks, 40 FPS on 120 Hz -> 3 vblanks, 30 FPS on 60 Hz -> 2 vblanks, including 59.94 / 119.88 Hz),
//! DXGI `Present(sync_interval, 0)` holds each frame for `k` refreshes so crystal drift never causes 2-1-2 judder.
//!
//! Opt-out: `DARNER_VSYNC_HOLD=0` (or `LARP_VSYNC_HOLD=0`).
//!
//! Adapted from `larp-more-better` v0.8.0 (`b72e757d06`, GPL-3.0-or-later) and `recompdev/tequila`.
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_FRAME_STATISTICS, IDXGIFactory1, IDXGIOutput, IDXGISwapChain3};

const NS_PER_S: u128 = 1_000_000_000;
const MOST_VBLANKS: u128 = 4;
const TOLERANCE_ONE_IN: u128 = 200;
const HOLD_LEAD_PER_MILLE: u128 = 1;
const MOST_AHEAD: u32 = 1;
const MOST_QUEUED: u32 = 16;
const REFRESH_CACHE_TTL: Duration = Duration::from_secs(2);
/// Default headroom (Hz) kept below a VRR display's peak refresh (`165 Hz -> 162 Hz / 6.173 ms`)
/// so `Present(0, DXGI_PRESENT_ALLOW_TEARING)` stays inside FreeSync / G-Sync MPO Independent Flip.
const VRR_HEADROOM_HZ: f64 = 3.0;
/// Minimum display refresh rate (Hz) treated as high-refresh VRR-capable in automatic ceiling mode.
const VRR_MIN_DISPLAY_HZ: f64 = 75.0;

#[derive(Clone, Copy, Debug, PartialEq)]
enum VrrCeilingPolicy {
    Auto,
    Off,
    ExplicitHz(f64),
}

fn parse_vrr_ceiling_policy(raw: Option<&str>) -> VrrCeilingPolicy {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return VrrCeilingPolicy::Auto;
    };
    if matches!(s.to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no") {
        return VrrCeilingPolicy::Off;
    }
    if matches!(s.to_ascii_lowercase().as_str(), "1" | "on" | "true" | "auto") {
        return VrrCeilingPolicy::Auto;
    }
    match s.parse::<f64>() {
        Ok(hz) if hz.is_finite() && (30.0..=1000.0).contains(&hz) => VrrCeilingPolicy::ExplicitHz(hz),
        _ => VrrCeilingPolicy::Auto,
    }
}

fn vrr_ceiling_policy() -> VrrCeilingPolicy {
    static POLICY: OnceLock<VrrCeilingPolicy> = OnceLock::new();
    *POLICY.get_or_init(|| parse_vrr_ceiling_policy(std::env::var("DARNER_VRR_CEILING").ok().as_deref()))
}

/// Computes the minimum inter-present duration (`1 / (refresh_hz - 3.0)`, e.g. `6.172_839 ms` on `165 Hz`)
/// when `ALLOW_TEARING` is active on a high-refresh VRR display (or explicit `DARNER_VRR_CEILING=<hz>`).
fn vrr_floor_with_policy(refresh: Option<Refresh>, tearing_active: bool, policy: VrrCeilingPolicy) -> Option<Duration> {
    if !tearing_active {
        return None;
    }
    let ceiling_hz = match policy {
        VrrCeilingPolicy::Off => return None,
        VrrCeilingPolicy::ExplicitHz(hz) => hz,
        VrrCeilingPolicy::Auto => {
            let r = refresh?;
            if r.den == 0 || r.num <= r.den {
                return None;
            }
            let hz = f64::from(r.num) / f64::from(r.den);
            if hz < VRR_MIN_DISPLAY_HZ {
                return None;
            }
            (hz - VRR_HEADROOM_HZ).max(30.0)
        }
    };
    Some(Duration::from_secs_f64(1.0 / ceiling_hz))
}


/// Published active VRR inter-present floor in nanoseconds (`0` = inactive).
static ACTIVE_VRR_FLOOR_NS: AtomicU64 = AtomicU64::new(0);

/// Returns the currently active FreeSync/G-Sync VRR minimum frame/present interval, if any.
pub(super) fn active_vrr_floor() -> Option<Duration> {
    let ns = ACTIVE_VRR_FLOOR_NS.load(Relaxed);
    (ns > 0).then(|| Duration::from_nanos(ns))
}

/// Updates and logs the active VRR ceiling floor for `window` (`HWND`) without touching `IDXGISwapChain`
/// (`MonitorFromWindow` + `GetMonitorInfoW` -> `EnumDisplaySettingsW` + `DwmGetCompositionTimingInfo`,
/// avoiding `GetContainingOutput()`'s cross-thread `SendMessageW` to the HWND owner thread).
pub(super) fn update_vrr_floor(window: usize, tearing_active: bool) -> Option<Duration> {
    let policy = vrr_ceiling_policy();
    let refresh = if tearing_active && policy != VrrCeilingPolicy::Off { window_refresh(window) } else { None };
    let floor = vrr_floor_with_policy(refresh, tearing_active, policy);
    let ns = floor.map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(0));
    if ACTIVE_VRR_FLOOR_NS.swap(ns, Relaxed) != ns
        && let Some(d) = floor
    {
        let disp_hz = refresh.map_or(0.0, |r| f64::from(r.num) / f64::from(r.den.max(1)));
        tracing::info!(
            vrr_floor_us = d.as_micros() as u64,
            vrr_ceiling_hz = 1.0 / d.as_secs_f64(),
            display_hz = disp_hz,
            "presents: FreeSync/VRR ceiling guard active ({:.1} Hz / {:.3} ms floor on {:.2} Hz display)",
            1.0 / d.as_secs_f64(),
            d.as_secs_f64() * 1000.0,
            disp_hz,
        );
    }
    floor
}

/// Exact rational display refresh rate (`num / den` Hz, preserving `60000/1001` and `120000/1001`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Refresh {
    pub num: u32,
    pub den: u32,
}

impl Refresh {
    #[cfg(test)]
    pub(super) const fn hz(num: u32) -> Self {
        Self { num, den: 1 }
    }

    fn valid(num: u32, den: u32) -> Option<Self> {
        (den > 0 && num > den).then_some(Self { num, den })
    }
}

/// Active presentation conditions determining whether integer-divisor V-Sync hold engages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Presenting {
    pub vsync: bool,
    pub tearing: bool,
    pub generating: bool,
    pub warping: bool,
    pub cap_pacing: bool,
}

impl Presenting {
    fn engaged(self) -> bool {
        self.vsync && !self.tearing && !self.generating && !self.warping && self.cap_pacing
    }
}

/// Parses `DARNER_VSYNC_HOLD` / `LARP_VSYNC_HOLD` (default ON; `"0"`, `"off"`, `"false"`, `"no"` disable).
fn parse_hold_flag(darner: Option<&str>, larp: Option<&str>) -> bool {
    let raw = darner.or(larp).map(str::trim);
    !matches!(raw, Some(v) if v == "0" || v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("no"))
}

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_hold_flag(std::env::var("DARNER_VSYNC_HOLD").ok().as_deref(), std::env::var("LARP_VSYNC_HOLD").ok().as_deref());
        if !on {
            tracing::info!("presents: integer-divisor vsync hold disabled (DARNER_VSYNC_HOLD=0)");
        }
        on
    })
}

/// Number of display refreshes (`2..=4`) each frame should be held when `interval` divides `refresh` within 0.5%.
pub(super) fn per_frame(refresh: Refresh, interval: Duration) -> u32 {
    if refresh.den == 0 || refresh.num <= refresh.den {
        return 1;
    }
    let frame = u128::from(refresh.num) * interval.as_nanos();
    let vblank = u128::from(refresh.den) * NS_PER_S;
    let vblanks = (frame + vblank / 2) / vblank;
    if !(2..=MOST_VBLANKS).contains(&vblanks) || frame.abs_diff(vblanks * vblank) * TOLERANCE_ONE_IN > vblanks * vblank {
        return 1;
    }
    vblanks as u32
}

/// Pacing period that leads `vblanks` refreshes by 0.1% so minor clock drift never slips a refresh.
#[allow(dead_code)]
pub(super) fn hold_period(refresh: Refresh, vblanks: u32) -> Duration {
    let ns = u128::from(vblanks) * u128::from(refresh.den) * NS_PER_S * (1000 - HOLD_LEAD_PER_MILLE) / (u128::from(refresh.num.max(1)) * 1000);
    Duration::from_nanos(u64::try_from(ns).unwrap_or(u64::MAX))
}

/// Returns `Some((vblanks, refresh))` when presenting conditions and cap interval qualify for divisor hold (`vblanks > 1`).
pub(super) fn held(presenting: Presenting, refresh: impl FnOnce() -> Option<Refresh>, interval: impl FnOnce() -> Duration) -> Option<(u32, Refresh)> {
    if !presenting.engaged() {
        return None;
    }
    let refresh = refresh()?;
    let vblanks = per_frame(refresh, interval());
    (vblanks > 1).then_some((vblanks, refresh))
}

/// Effective DXGI `Present` `SyncInterval`, clamped to DXGI's legal maximum (`4`).
pub(super) fn effective_sync(base: u32, vblanks: u32) -> u32 {
    base.saturating_mul(vblanks).min(MOST_VBLANKS as u32)
}

/// Drains queued unshown flips when holding `vblanks > 1` refreshes, bounded to at most `vblanks` waits.
pub(super) fn drain_flips(vblanks: u32, mut queued: impl FnMut() -> Option<u32>, mut wait_vblank: impl FnMut() -> bool) -> u32 {
    let mut waited = 0;
    while vblanks > 1 && waited < vblanks && queued().is_some_and(|flips| (MOST_AHEAD + 1..=MOST_QUEUED).contains(&flips)) && wait_vblank() {
        waited += 1;
    }
    waited
}

/// Whether post-`Present` flip draining should run.
/// - Divisor holds (`held > 1`, e.g. 30 FPS on 60 Hz or 60 FPS on 120 Hz) ALWAYS drain to keep cadence exact.
/// - Native 1-vblank V-Sync (`held <= 1 && sync_interval > 0`) drains ONLY when the DXGI waitable
///   frame latency cap is NOT already capping unshown frames to 1 — preventing double-vblank serialization
///   (60 -> 30 FPS) when `GetFrameStatistics` lags by 1 refresh.
pub(super) fn should_drain_unshown(held: u32, sync_interval: u32, waitable_capped_to_one: bool) -> bool {
    held > 1 || (sync_interval > 0 && !waitable_capped_to_one)
}

/// Low-latency flip-queue drain covering both divisor holds (`vblanks > 1`) and native 1-vblank V-Sync.
pub(super) fn drain_unshown(vblanks: u32, vsync: bool, mut queued: impl FnMut() -> Option<u32>, mut wait_vblank: impl FnMut() -> bool) -> u32 {
    if vblanks > 1 {
        return drain_flips(vblanks, queued, wait_vblank);
    }
    if !vsync || vblanks == 0 {
        return 0;
    }
    if queued().is_some_and(|flips| (MOST_AHEAD + 1..=MOST_QUEUED).contains(&flips)) && wait_vblank() { 1 } else { 0 }
}

/// Logs once whenever the active integer-divisor hold count changes.
pub(super) fn say(vblanks: u32, refresh: Option<Refresh>, interval: Duration) {
    static SAID: AtomicU32 = AtomicU32::new(1);
    if SAID.swap(vblanks, Relaxed) != vblanks {
        tracing::info!(
            sync_interval = vblanks,
            refresh_num = refresh.map_or(0, |r| r.num),
            refresh_den = refresh.map_or(0, |r| r.den),
            frame_interval_us = interval.as_micros() as u64,
            "presents: vsync holds each frame for {vblanks} refreshes"
        );
    }
}

/// Cached `(window, hmonitor, timestamp, refresh)` query (avoids GDI/DWM syscalls on every frame and detects monitor moves immediately).
static CACHED_REFRESH: Mutex<Option<(usize, isize, Instant, Option<Refresh>)>> = Mutex::new(None);
/// Cached `(hmonitor, IDXGIOutput)` for `WaitForVBlank` without ever calling `IDXGISwapChain::GetContainingOutput`.
static CACHED_OUTPUT: Mutex<Option<(isize, IDXGIOutput)>> = Mutex::new(None);

/// Invalidates the cached monitor refresh rate and output handle (called on swap-chain resize or recreation).
pub(super) fn invalidate_cache() {
    *CACHED_REFRESH.lock().unwrap_or_else(PoisonError::into_inner) = None;
    *CACHED_OUTPUT.lock().unwrap_or_else(PoisonError::into_inner) = None;
    ACTIVE_VRR_FLOOR_NS.store(0, Relaxed);
}

pub(super) fn monitor_for_window(window: usize) -> isize {
    use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MonitorFromWindow};
    let flags = if window == 0 { MONITOR_DEFAULTTOPRIMARY } else { MONITOR_DEFAULTTONEAREST };
    // SAFETY: `MonitorFromWindow` reads kernel window/monitor geometry directly without sending Win32 messages to the HWND thread.
    unsafe { MonitorFromWindow(window as *mut c_void, flags) as isize }
}

fn combine_refresh(gdi_hz: Option<u32>, dwm_refresh: Option<Refresh>) -> Option<Refresh> {
    match (gdi_hz, dwm_refresh) {
        (Some(hz), Some(dwm_r)) => {
            let dwm_hz = f64::from(dwm_r.num) / f64::from(dwm_r.den);
            // Prefer DWM's exact rational when it matches the monitor's display frequency (captures 59.94/119.88 Hz).
            if (dwm_hz - f64::from(hz)).abs() <= 1.25 { Some(dwm_r) } else { Refresh::valid(hz, 1) }
        }
        (Some(hz), None) => Refresh::valid(hz, 1),
        (None, Some(dwm_r)) => Some(dwm_r),
        (None, None) => None,
    }
}

/// Reads the exact rational refresh rate of the monitor containing `window` (`HWND`) via `MonitorFromWindow` +
/// `GetMonitorInfoW` -> `EnumDisplaySettingsW` + `DwmGetCompositionTimingInfo` (zero DXGI swapchain lock, zero `SendMessageW`).
pub(super) fn window_refresh(window: usize) -> Option<Refresh> {
    let hmon = monitor_for_window(window);
    let now = Instant::now();
    {
        let cache = CACHED_REFRESH.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((seen_win, seen_mon, at, refresh)) = *cache
            && seen_win == window
            && seen_mon == hmon
            && now.saturating_duration_since(at) < REFRESH_CACHE_TTL
        {
            return refresh;
        }
    }
    let refresh = query_monitor_refresh(hmon);
    *CACHED_REFRESH.lock().unwrap_or_else(PoisonError::into_inner) = Some((window, hmon, now, refresh));
    refresh
}

fn query_monitor_refresh(hmon: isize) -> Option<Refresh> {
    use windows_sys::Win32::Graphics::Dwm::{DWM_TIMING_INFO, DwmGetCompositionTimingInfo};
    use windows_sys::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, GetMonitorInfoW, HMONITOR, MONITORINFOEXW};

    let gdi_hz = if hmon != 0 {
        // SAFETY: `MONITORINFOEXW` and `DEVMODEW` are zeroed with exact `cbSize`/`dmSize`; neither call sends messages to any HWND.
        unsafe {
            let mut info: MONITORINFOEXW = std::mem::zeroed();
            info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
            if GetMonitorInfoW(hmon as HMONITOR, (&raw mut info).cast()) != 0 {
                let mut dm: DEVMODEW = std::mem::zeroed();
                dm.dmSize = size_of::<DEVMODEW>() as u16;
                if EnumDisplaySettingsW(info.szDevice.as_ptr(), ENUM_CURRENT_SETTINGS, &mut dm) != 0 && dm.dmDisplayFrequency > 1 {
                    Some(dm.dmDisplayFrequency)
                } else {
                    None
                }
            } else {
                None
            }
        }
    } else {
        None
    };

    // SAFETY: valid zeroed `DWM_TIMING_INFO` with `cbSize` populated and null HWND (desktop compositor timing).
    let dwm_refresh = unsafe {
        let mut dwm: DWM_TIMING_INFO = std::mem::zeroed();
        dwm.cbSize = size_of::<DWM_TIMING_INFO>() as u32;
        if DwmGetCompositionTimingInfo(std::ptr::null_mut(), &mut dwm) == 0 {
            Refresh::valid(dwm.rateRefresh.uiNumerator, dwm.rateRefresh.uiDenominator)
        } else {
            None
        }
    };

    combine_refresh(gdi_hz, dwm_refresh)
}

/// Number of unshown presents currently queued in `swap`, if DXGI reports live frame statistics.
pub(super) fn swap_queued_flips(swap: &IDXGISwapChain3) -> Option<u32> {
    // SAFETY: plain DXGI present-count and frame-statistics queries on a live swap chain.
    let last = unsafe { swap.GetLastPresentCount() }.ok()?;
    let mut stats = DXGI_FRAME_STATISTICS::default();
    unsafe { swap.GetFrameStatistics(&mut stats) }.ok()?;
    (stats.PresentCount > 0).then(|| last.saturating_sub(stats.PresentCount))
}

fn output_for_monitor(hmon: isize) -> Option<IDXGIOutput> {
    if hmon == 0 {
        return None;
    }
    if let Some((seen, out)) = CACHED_OUTPUT.lock().unwrap_or_else(PoisonError::into_inner).clone()
        && seen == hmon
    {
        return Some(out);
    }
    // SAFETY: plain DXGI factory / adapter / output enumeration matching `HMONITOR` without calling `IDXGISwapChain::GetContainingOutput`.
    let found = unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut hit = None;
        let mut a = 0u32;
        while let Ok(adapter) = factory.EnumAdapters1(a) {
            a += 1;
            let mut o = 0u32;
            while let Ok(output) = adapter.EnumOutputs(o) {
                o += 1;
                if let Ok(desc) = output.GetDesc()
                    && desc.Monitor.0 as isize == hmon
                {
                    hit = Some(output);
                    break;
                }
            }
            if hit.is_some() {
                break;
            }
        }
        hit
    };
    if let Some(ref out) = found {
        *CACHED_OUTPUT.lock().unwrap_or_else(PoisonError::into_inner) = Some((hmon, out.clone()));
    }
    found
}

/// Resolves the `IDXGIOutput` matching `window` (`HWND`) via `MonitorFromWindow` + `EnumAdapters1`/`EnumOutputs`
/// without calling `IDXGISwapChain::GetContainingOutput`.
pub(super) fn window_output(window: usize) -> Option<IDXGIOutput> {
    output_for_monitor(monitor_for_window(window))
}

/// Waits for one vertical blank on the output containing `window` (`HWND`) without `IDXGISwapChain::GetContainingOutput`.
pub(super) fn wait_window_vblank(window: usize) -> bool {
    let Some(output) = window_output(window) else { return false };
    // SAFETY: plain DXGI output VBlank wait on the matched monitor output.
    unsafe { output.WaitForVBlank() }.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NTSC_60: Refresh = Refresh { num: 60_000, den: 1001 };

    fn fps(fps: u64) -> Duration {
        Duration::from_micros((1_000_000 + fps / 2) / fps)
    }

    fn on() -> Presenting {
        Presenting { vsync: true, tearing: false, generating: false, warping: false, cap_pacing: true }
    }

    fn vblanks(presenting: Presenting, refresh: Option<Refresh>, interval: Duration) -> u32 {
        held(presenting, || refresh, || interval).map_or(1, |(k, _)| k)
    }

    #[test]
    fn hold_flag_defaults_on_and_honors_darner_and_larp_opt_outs() {
        assert!(parse_hold_flag(None, None));
        assert!(parse_hold_flag(Some("1"), None));
        assert!(parse_hold_flag(None, Some("on")));
        assert!(!parse_hold_flag(Some("0"), None));
        assert!(!parse_hold_flag(Some(" off "), Some("1")));
        assert!(!parse_hold_flag(None, Some("0")));
        assert!(!parse_hold_flag(None, Some("false")));
        assert!(parse_hold_flag(Some("1"), Some("0")), "DARNER_VSYNC_HOLD takes precedence over LARP_VSYNC_HOLD");
    }

    #[test]
    fn a_cap_that_divides_the_refresh_is_held_for_that_many_vblanks() {
        assert_eq!(vblanks(on(), Some(Refresh::hz(60)), fps(30)), 2);
        assert_eq!(vblanks(on(), Some(NTSC_60), fps(30)), 2);
        assert_eq!(vblanks(on(), Some(Refresh::hz(120)), fps(60)), 2);
        assert_eq!(vblanks(on(), Some(Refresh::hz(120)), fps(40)), 3);
        assert_eq!(vblanks(on(), Some(Refresh::hz(120)), fps(30)), 4);
        assert_eq!(vblanks(on(), Some(Refresh { num: 120_000, den: 1001 }), fps(40)), 3);
    }

    #[test]
    fn a_cap_that_does_not_divide_the_refresh_keeps_one_vblank() {
        assert_eq!(vblanks(on(), Some(Refresh::hz(144)), fps(30)), 1);
        assert_eq!(vblanks(on(), Some(Refresh::hz(60)), fps(45)), 1);
        assert_eq!(vblanks(on(), Some(Refresh::hz(60)), fps(60)), 1);
        assert_eq!(vblanks(on(), Some(Refresh::hz(240)), fps(30)), 1);
        assert_eq!(vblanks(on(), Some(Refresh::hz(165)), fps(40)), 1);
        assert_eq!(vblanks(on(), Some(Refresh::hz(60)), Duration::from_micros(34_000)), 1);
        assert_eq!(vblanks(on(), Some(Refresh::hz(60)), fps(1000)), 1);
        assert_eq!(vblanks(on(), None, fps(30)), 1);
        assert_eq!(vblanks(on(), Some(Refresh { num: 60, den: 0 }), fps(30)), 1);
    }

    #[test]
    fn vsync_off_tearing_generation_warp_and_uncapped_keep_one_vblank_and_never_read_display() {
        let off = [
            Presenting { vsync: false, ..on() },
            Presenting { tearing: true, ..on() },
            Presenting { generating: true, ..on() },
            Presenting { warping: true, ..on() },
            Presenting { cap_pacing: false, ..on() },
        ];
        for presenting in off {
            let read = held(presenting, || panic!("display read while {presenting:?}"), || panic!("clock read while {presenting:?}"));
            assert_eq!(read, None, "{presenting:?}");
        }
    }

    #[test]
    fn the_hold_leads_the_vblanks_by_a_thousandth() {
        assert_eq!(hold_period(Refresh::hz(60), 2), Duration::from_nanos(33_300_000));
        assert_eq!(hold_period(Refresh::hz(120), 3), Duration::from_nanos(24_975_000));
        let ntsc = hold_period(NTSC_60, 2).as_nanos();
        assert!(ntsc < 33_366_667 && ntsc > 33_300_000, "{ntsc}");
    }

    #[test]
    fn effective_sync_and_drain_unshown_protect_both_divisor_and_native_vsync() {
        assert_eq!(effective_sync(1, 2), 2);
        assert_eq!(effective_sync(1, 4), 4);
        assert_eq!(effective_sync(1, 1), 1);
        assert_eq!(effective_sync(0, 2), 0);

        // Waitable swap chain capping at 1 skips redundant 1-vblank VSync drain (prevents
        // double-vblank 30 FPS serialization when GetFrameStatistics lags 1 refresh), while
        // divisor holds (held > 1) and non-waitable chains still drain cleanly.
        assert!(!should_drain_unshown(1, 1, true));
        assert!(should_drain_unshown(1, 1, false));
        assert!(!should_drain_unshown(1, 0, false));
        assert!(should_drain_unshown(2, 2, true));
        assert!(should_drain_unshown(2, 2, false));

        assert_eq!(drain_unshown(1, false, || panic!("stats with vsync off"), || panic!("wait with vsync off")), 0);
        assert_eq!(drain_unshown(1, true, || Some(1), || panic!("no wait at 1")), 0);
        assert_eq!(drain_unshown(1, true, || Some(2), || true), 1);
        assert_eq!(drain_unshown(1, true, || Some(MOST_QUEUED + 1), || true), 0);
        assert_eq!(drain_flips(2, || Some(2), || false), 0);
    }

    #[test]
    fn a_held_cap_locks_every_frame_to_exact_vblanks_under_clock_drift() {
        struct Display {
            refresh: Refresh,
        }
        impl Display {
            fn at(&self, vblank: u128) -> u128 {
                (vblank * u128::from(self.refresh.den) * NS_PER_S).div_ceil(u128::from(self.refresh.num))
            }
            fn first_at_or_after(&self, ns: u128) -> u128 {
                (ns * u128::from(self.refresh.num)).div_ceil(u128::from(self.refresh.den) * NS_PER_S)
            }
        }
        let ppm = |hz: u32, shift: i64| Refresh { num: (i64::from(hz) * 1_000_000 + i64::from(hz) * shift) as u32, den: 1_000_000 };
        for (refresh, cap) in [(Refresh::hz(60), fps(30)), (NTSC_60, fps(30)), (ppm(120, 50), fps(60)), (Refresh::hz(120), fps(40)), (Refresh::hz(120), fps(30))] {
            let (k, r) = held(on(), || Some(refresh), || cap).expect("cap divides refresh");
            let clock_ns = cap.min(hold_period(r, k)).as_nanos();
            let display = Display { refresh };
            let mut last_tick = 0u128;
            let mut free = 0u128;
            let mut shown: Vec<u128> = Vec::with_capacity(2000);
            for _ in 0..2000 {
                let due = (free / clock_ns + 1).max(last_tick + 1);
                let start = if due > last_tick + 1 {
                    last_tick = due - 1;
                    free
                } else {
                    last_tick = due;
                    due * clock_ns
                };
                let presented = start + 9_000_000;
                let earliest = display.first_at_or_after(presented + 1);
                let vb = shown.last().map_or(earliest, |&s| earliest.max(s + u128::from(k)));
                if let Some(&prev) = shown.last()
                    && shown.len() > 8
                {
                    assert_eq!(vb - prev, u128::from(k), "{refresh:?} cap={cap:?}");
                }
                shown.push(vb);
                let now = std::cell::Cell::new(presented);
                drain_flips(
                    k,
                    || u32::try_from(shown.iter().rev().take_while(|&&v| display.at(v) > now.get()).count()).ok(),
                    || {
                        now.set(display.at(display.first_at_or_after(now.get() + 1)));
                        true
                    },
                );
                free = shown.len().checked_sub(4).map_or(now.get(), |i| now.get().max(display.at(shown[i])));
            }
        }
    }

    #[test]
    fn freesync_vrr_ceiling_guard_computes_exact_162hz_floor_on_165hz_and_honors_policy() {
        assert_eq!(parse_vrr_ceiling_policy(None), VrrCeilingPolicy::Auto);
        assert_eq!(parse_vrr_ceiling_policy(Some("auto")), VrrCeilingPolicy::Auto);
        assert_eq!(parse_vrr_ceiling_policy(Some("1")), VrrCeilingPolicy::Auto);
        assert_eq!(parse_vrr_ceiling_policy(Some("0")), VrrCeilingPolicy::Off);
        assert_eq!(parse_vrr_ceiling_policy(Some("off")), VrrCeilingPolicy::Off);
        assert_eq!(parse_vrr_ceiling_policy(Some("158")), VrrCeilingPolicy::ExplicitHz(158.0));

        // 165 Hz FreeSync display with tearing ON -> 162.0 Hz ceiling (`6,172,839 ns`).
        let f165 = vrr_floor_with_policy(Some(Refresh::hz(165)), true, VrrCeilingPolicy::Auto).expect("165 Hz VRR floor");
        assert!((f165.as_secs_f64() * 1000.0 - (1000.0 / 162.0)).abs() < 1e-6, "{f165:?}");
        // 120 Hz VRR display -> 117.0 Hz ceiling.
        let f120 = vrr_floor_with_policy(Some(Refresh::hz(120)), true, VrrCeilingPolicy::Auto).expect("120 Hz VRR floor");
        assert!((f120.as_secs_f64() * 1000.0 - (1000.0 / 117.0)).abs() < 1e-6, "{f120:?}");
        // 60 Hz non-high-refresh display -> None in Auto mode.
        assert_eq!(vrr_floor_with_policy(Some(Refresh::hz(60)), true, VrrCeilingPolicy::Auto), None);
        // Tearing OFF (fixed V-Sync) or policy Off -> None.
        assert_eq!(vrr_floor_with_policy(Some(Refresh::hz(165)), false, VrrCeilingPolicy::Auto), None);
        assert_eq!(vrr_floor_with_policy(Some(Refresh::hz(165)), true, VrrCeilingPolicy::Off), None);
        // Explicit Hz override -> exact reciprocal when tearing ON.
        let explicit = vrr_floor_with_policy(Some(Refresh::hz(60)), true, VrrCeilingPolicy::ExplicitHz(160.0)).unwrap();
        assert_eq!(explicit, Duration::from_micros(6250));
    }

    #[test]
    fn wave27_2_monitor_from_window_detects_live_refresh_and_vrr_floor_on_frozen_owner_thread() {
        use std::sync::{Arc, Barrier};
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_POPUP};
        use windows::core::w;

        // Verify rational DWM + GDI combination across dual-monitor mismatched Hz (e.g. 165 Hz primary + 60 Hz secondary).
        assert_eq!(combine_refresh(Some(165), Some(Refresh { num: 165_000, den: 1000 })), Some(Refresh { num: 165_000, den: 1000 }));
        assert_eq!(combine_refresh(Some(60), Some(Refresh::hz(165))), Some(Refresh::hz(60)), "secondary monitor must keep its own GDI Hz");
        assert_eq!(combine_refresh(Some(60), Some(NTSC_60)), Some(NTSC_60), "59.94 Hz rational preserved");

        // Create a real Win32 HWND on an owner thread that immediately freezes on a Barrier WITHOUT pumping Win32 messages!
        let ready = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let (tx, rx) = std::sync::mpsc::channel();
        let ready_owner = Arc::clone(&ready);
        let release_owner = Arc::clone(&release);
        let owner = std::thread::spawn(move || {
            // SAFETY: plain hidden Win32 popup window owned by this thread.
            let hwnd = unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!(""), WS_POPUP, 0, 0, 64, 32, None, None, None, None) }
                .expect("test HWND");
            tx.send(hwnd.0 as usize).unwrap();
            ready_owner.wait();
            // Park without pumping GetMessageW/PeekMessageW: any synchronous cross-thread SendMessageW to `hwnd` would deadlock here!
            release_owner.wait();
            unsafe { DestroyWindow(hwnd) }.unwrap();
        });

        let hwnd_raw = rx.recv().unwrap();
        ready.wait();
        invalidate_cache();

        let refresh = window_refresh(hwnd_raw).expect("live monitor refresh via MonitorFromWindow + GetMonitorInfoW");
        let hz = f64::from(refresh.num) / f64::from(refresh.den.max(1));
        assert!((30.0..=1000.0).contains(&hz), "unexpected monitor refresh {refresh:?} ({hz} Hz)");

        let floor = update_vrr_floor(hwnd_raw, true);
        assert_eq!(floor, active_vrr_floor());
        if vrr_ceiling_policy() == VrrCeilingPolicy::Auto && hz >= VRR_MIN_DISPLAY_HZ {
            let d = floor.expect("high-refresh VRR display must publish active VRR ceiling floor");
            let expected_us = (1_000_000.0 / (hz - VRR_HEADROOM_HZ)).round() as u64;
            let got_us = (d.as_secs_f64() * 1_000_000.0).round() as u64;
            assert!(got_us.abs_diff(expected_us) <= 1, "expected ~{expected_us} us floor on {hz:.2} Hz display, got {got_us} us");
            if (hz - 165.0).abs() < 0.5 {
                assert_eq!(got_us, 6173, "165 Hz display must produce 162.0 Hz / 6,173 us VRR ceiling floor");
            }
        }

        release.wait();
        owner.join().unwrap();
    }
}
