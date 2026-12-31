//! Live + predicted RX 6950 XT 16 GB VRAM budget engine (Wave 26-F).
//!
//! Combines real-time DXGI / render-pool telemetry (strictly via existing public
//! getters in `crate::render`) with calibrated per-setting `± MiB` delta models
//! so F1 shows live `X.XX / 16.00 GiB` consumption, staged draft predictions,
//! per-row `± MiB` impact pills, and Green / Amber / Red WDDM spillover alerts.

const MIB: u64 = 1u64 << 20;
const GIB: u64 = 1u64 << 30;

/// Calibrated fallback dedicated VRAM size (16.00 GiB — RX 6950 XT reference card)
/// used before DXGI adapter memory is queried (e.g. unit tests or pre-init menus).
pub(crate) const RX_6950_XT_VRAM_BYTES: u64 = 16 * GIB;

/// Real-world Series X 1440p Quality + Hardware RT baseline on RX 6950 XT (`~10.00 GiB`):
/// `textures 1,841 + files_card 1,492 + space 2,400 + rays 1,008 + streamed/runtime 3,499 = 10,240 MiB`.
pub(crate) const SERIES_X_BASELINE_MIB: i32 = 10_240;

/// Severity thresholds against dedicated VRAM budget.
pub(crate) const CAUTION_RATIO: f32 = 0.82;
pub(crate) const SPILLOVER_RATIO: f32 = 0.93;

/// Budget pressure tier driving F1's VRAM bar color and spillover warning.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VramSeverity {
    /// `< 82%` of budget — safe dedicated VRAM headroom (emerald).
    Safe,
    /// `82%..=93%` of budget — approaching WDDM eviction pressure (amber).
    Caution,
    /// `> 93%` of budget — active or imminent WDDM shared-RAM spillover (coral red).
    Spillover,
}

impl VramSeverity {
    pub(crate) fn from_ratio(ratio: f32) -> Self {
        if ratio > SPILLOVER_RATIO {
            Self::Spillover
        } else if ratio >= CAUTION_RATIO {
            Self::Caution
        } else {
            Self::Safe
        }
    }
}

/// Active display & console context used to scale resolution-dependent VRAM deltas
/// (render targets, G-buffer, temporal history, and FSR/DLSS Frame Generation buffers).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct VramContext {
    pub output: (u32, u32),
    pub series_s: bool,
    pub rt_hardware: bool,
}

impl Default for VramContext {
    fn default() -> Self {
        Self {
            output: (2560, 1440),
            series_s: false,
            rt_hardware: true,
        }
    }
}

impl VramContext {
    fn pixel_ratio_vs_1440p(self) -> f32 {
        let pixels = (self.output.0.max(640) as f32) * (self.output.1.max(360) as f32);
        pixels / (2560.0 * 1440.0)
    }
}

/// Point-in-time live + predicted VRAM budget snapshot for F1 UI rendering and tests.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct VramSnapshot {
    /// Currently allocated dedicated VRAM bytes (measured via DXGI when live, else calibrated model).
    pub live_bytes: u64,
    /// Effective dedicated VRAM budget bytes (DXGI budget / dedicated VRAM, fallback `16.00 GiB`).
    pub budget_bytes: u64,
    /// Predicted dedicated VRAM bytes after applying all staged draft edits.
    pub predicted_bytes: u64,
    /// Net delta of staged draft edits in MiB (`predicted - live`).
    pub delta_mib: i32,
    /// Shared system-RAM bytes spilled via WDDM (`figures::memory()[1][0]`, 0 when clean).
    pub shared_bytes: u64,
    /// Retired render-target bytes reclaimed/strayed (`crate::render::pictures_given_up()`).
    pub retired_rt_bytes: u64,
    /// Live render-pool breakdown `[files, free, drawn, buffers]` from `figures::kept()`.
    pub pools_kept: [u64; 4],
    /// Severity tier computed from `predicted_bytes / budget_bytes` (or active shared spillover).
    pub severity: VramSeverity,
    /// `true` when anchored to live DXGI memory counters; `false` when using calibrated offline estimate.
    pub live_measured: bool,
}

impl VramSnapshot {
    pub(crate) fn used_gib(self) -> f32 {
        self.live_bytes as f32 / GIB as f32
    }

    pub(crate) fn predicted_gib(self) -> f32 {
        self.predicted_bytes as f32 / GIB as f32
    }

    pub(crate) fn budget_gib(self) -> f32 {
        self.budget_bytes.max(MIB) as f32 / GIB as f32
    }

    pub(crate) fn predicted_ratio(self) -> f32 {
        self.predicted_bytes as f32 / self.budget_bytes.max(MIB) as f32
    }

    #[cfg(test)]
    pub(crate) fn spillover_alert(self) -> bool {
        self.severity == VramSeverity::Spillover
    }
}

/// Live telemetry read strictly from existing `pub(crate)` getters in `crate::render`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Telemetry {
    pub dedicated_total: u64,
    pub dedicated_budget: u64,
    pub dedicated_used: u64,
    pub shared_used: u64,
    pub retired_rt_bytes: u64,
    pub pools_kept: [u64; 4],
}

/// Samples live DXGI + render-pool telemetry without introducing any new render-crate hooks.
pub(crate) fn sample_telemetry() -> Telemetry {
    let mut t = Telemetry {
        dedicated_total: crate::render::card_memory(),
        dedicated_budget: crate::render::card_memory_to_be(),
        retired_rt_bytes: crate::render::pictures_given_up(),
        ..Telemetry::default()
    };
    if let Some([used, budget]) = crate::render::card_memory_used() {
        t.dedicated_used = used;
        if budget > 0 {
            t.dedicated_budget = budget;
        }
    }
    if let Some([[local_used, local_budget], [shared_used, _shared_budget]]) = crate::render::figures::memory() {
        if local_used > 0 {
            t.dedicated_used = local_used;
        }
        if local_budget > 0 {
            t.dedicated_budget = local_budget;
        }
        t.shared_used = shared_used;
    }
    let kept = crate::render::figures::kept();
    t.pools_kept = [kept.files, kept.free, kept.drawn, kept.buffers];
    t
}

/// Parses `"WxH"` resolution choice text into `(width, height)`.
pub(crate) fn parse_resolution(text: &str) -> Option<(u32, u32)> {
    let (w, h) = text.split_once('x').or_else(|| text.split_once('X'))?;
    Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
}

/// Calibrated VRAM footprint offset (in MiB) of a single setting choice relative to
/// Series X 1440p Quality + Hardware RT stock (`0 MiB` = stock baseline).
///
/// Antisymmetric by construction: `delta_mib(k, a, b) = cost(k, b) - cost(k, a)`.
pub(crate) fn setting_cost_mib(key: &str, choice_text: Option<&str>, ctx: VramContext) -> i32 {
    let raw = match choice_text {
        Some(t) if !t.eq_ignore_ascii_case("default") => t.trim(),
        _ => return 0,
    };
    let lower = raw.to_ascii_lowercase();
    let px_scale = ctx.pixel_ratio_vs_1440p().clamp(0.45, 2.50);

    match key {
        "resolution" => {
            let Some((w, h)) = parse_resolution(&lower) else {
                return 0;
            };
            let pixels = (w as f32) * (h as f32);
            let base_pixels = 2560.0 * 1440.0;
            // Render targets, G-buffer, Hi-Z, temporal history, and swapchain back buffers (~2,400 MiB at 1440p).
            let ratio = pixels / base_pixels;
            if (ratio - 1.0).abs() < 0.02 {
                0
            } else if ratio < 1.0 {
                // 1080p (0.5625x) -> ~ -680 MiB; 720p (0.25x) -> ~ -1,150 MiB.
                ((ratio - 1.0) * 1550.0).round() as i32
            } else {
                // 4K (2.25x) -> ~ +2,180 MiB; 3440x1440 (1.34x) -> ~ +590 MiB.
                ((ratio - 1.0) * 1750.0).round() as i32
            }
        }
        "upscaler_mode" => {
            // Scales internal render targets & temporal/RT buffers relative to Quality (0.67x = 0).
            let base = match lower.as_str() {
                "native" => 760.0,
                "85%" => 480.0,
                "ultra quality" => 340.0,
                "quality" => 0.0,
                "balanced" => -180.0,
                "performance" => -340.0,
                "ultra performance" => -520.0,
                _ => 0.0,
            };
            (base * px_scale.sqrt()).round() as i32
        }
        "frame_generation" => {
            // Optical flow + motion history + generated swapchain surfaces:
            // 1080p ~220 MiB, 1440p ~360 MiB, 4K ~760 MiB for 2x; +55 MiB per extra MFG step.
            let fg_2x = if ctx.output.0 * ctx.output.1 <= 1920 * 1080 + 100_000 {
                220
            } else if ctx.output.0 * ctx.output.1 <= 2560 * 1600 + 200_000 {
                360
            } else {
                760
            };
            match lower.as_str() {
                "off" => 0,
                "2x" => fg_2x,
                "3x" => fg_2x + 55,
                "4x" => fg_2x + 110,
                "5x" => fg_2x + 165,
                "6x" => fg_2x + 220,
                _ => 0,
            }
        }
        "texture_detail" => match lower.as_str() {
            "full" | "max" => 0,
            "1 level down" | "high" | "medium" => -680,
            "2 levels down" | "low" => -1180,
            _ => 0,
        },
        "shadow_cascade_res" => match lower.as_str() {
            "2048" => 0,
            "3072" => 210,
            "4096" => 440,
            _ => 0,
        },
        "supersampling" => match lower.as_str() {
            "off" | "0" => 0,
            "1.25" | "1.25x" => (520.0 * px_scale).round() as i32,
            "1.5" | "1.5x" => (1080.0 * px_scale).round() as i32,
            "2" | "2x" => (2240.0 * px_scale).round() as i32,
            _ => 0,
        },
        "draw_distance" => {
            let pct = lower.trim_end_matches('%').parse::<f32>().unwrap_or(100.0);
            if (pct - 100.0).abs() < 1.0 {
                0
            } else if pct < 100.0 {
                ((pct - 100.0) * 2.0).round() as i32
            } else {
                ((pct - 100.0) * 3.0).round() as i32
            }
        }
        "car_detail_distance" => match lower.as_str() {
            "1.0x" => -30,
            "1.25x" => -15,
            "1.5x" => 0,
            "1.75x" => 75,
            "2.0x" => 120,
            "2.25x" => 175,
            "2.5x" => 235,
            _ => 0,
        },
        "tree_lod_scale" => match lower.as_str() {
            "1.0x" => 0,
            "1.25x" => 60,
            "1.5x" => 90,
            "1.75x" => 135,
            "2.0x" => 185,
            _ => 0,
        },
        "bvh_quality" => match lower.as_str() {
            "low" => -180,
            "medium" => -95,
            "high" => 0,
            "ultra" => 220,
            _ => 0,
        },
        "global_illumination_quality" => match lower.as_str() {
            "low" => -160,
            "medium" => -90,
            "high" => 0,
            "ultra" => 240,
            _ => 0,
        },
        "reflection_quality" => match lower.as_str() {
            "low" => -190,
            "medium" => -110,
            "high" => 0,
            "ultra" => 270,
            _ => 0,
        },
        "rt_directional_shadows" => match lower.as_str() {
            "low" => -65,
            "medium" => -30,
            "high" => 0,
            "ultra" => 95,
            _ => 0,
        },
        "rt_local_shadows" => match lower.as_str() {
            "low" => -75,
            "medium" => -35,
            "high" => 0,
            "ultra" => 110,
            _ => 0,
        },
        "rt_lod_light_shadows" => match lower.as_str() {
            "on" => 35,
            "off" => 0,
            _ => 0,
        },
        "rt_reflection_distance" => match lower.as_str() {
            "50m" => 0,
            "75m" => 55,
            "100m" => 110,
            "125m" => 165,
            "150m" => 220,
            _ => 0,
        },
        "rt_reflection_roughness" => match lower.as_str() {
            "stock" => 0,
            "+0.10" => 45,
            "+0.20" => 65,
            "+0.30" => 95,
            "+0.40" => 125,
            "+0.50" => 155,
            _ => 0,
        },
        "directional_shadow_quality" => match lower.as_str() {
            "low" => -110,
            "medium" => -60,
            "high" => 0,
            "ultra" => 70,
            _ => 0,
        },
        "local_shadow_quality" => match lower.as_str() {
            "low" => -95,
            "medium" => -50,
            "high" => 0,
            "ultra" => 60,
            _ => 0,
        },
        "volumetrics_lighting_quality" => match lower.as_str() {
            "low" => -90,
            "medium" => -50,
            "high" => 0,
            "ultra" => 85,
            _ => 0,
        },
        "volumetrics_raymarch_resolution_unclamped" => match lower.as_str() {
            "on" => 140,
            "off" => 0,
            _ => 0,
        },
        "texture_streaming_quality" => match lower.as_str() {
            "low" => -180,
            "medium" => -90,
            "high" => 0,
            "ultra" => 120,
            _ => 0,
        },
        "water_lighting_quality" => match lower.as_str() {
            "low" => -30,
            "medium" => -15,
            "high" => 0,
            "ultra" => 25,
            _ => 0,
        },
        "water_simulation_quality" => match lower.as_str() {
            "low" => -40,
            "medium" => -20,
            "high" => 0,
            "ultra" => 30,
            _ => 0,
        },
        "pom_quality" | "subsurface_scatter_quality" | "deepsurface_quality" | "tessellation" => match lower.as_str() {
            "low" => -35,
            "medium" => -15,
            "high" => 0,
            "ultra" => 40,
            _ => 0,
        },
        "crowd_density" | "traffic_density" => {
            let pct = lower.trim_end_matches('%').parse::<f32>().unwrap_or(100.0);
            ((pct - 100.0) * 1.4).round() as i32
        }
        "neural_rendering" => match lower.as_str() {
            "on" => 680,
            _ => 0,
        },
        "ray_reconstruction" => match lower.as_str() {
            "on" => 260,
            _ => 0,
        },
        _ => 0,
    }
}

/// Computes the exact VRAM delta (in MiB) of changing setting `key` from `from_text` to `to_text`.
pub(crate) fn delta_mib(key: &str, from_text: Option<&str>, to_text: Option<&str>, ctx: VramContext) -> i32 {
    setting_cost_mib(key, to_text, ctx) - setting_cost_mib(key, from_text, ctx)
}

/// Computes the VRAM delta (in MiB) of toggling console profile (`Series X` <-> `Series S`) or RT mode.
pub(crate) fn console_cost_mib(series_s: bool, rt_hardware: bool) -> i32 {
    let mut delta = 0;
    if series_s {
        delta -= 760;
    }
    if !rt_hardware {
        delta -= 480;
    }
    delta
}

/// Formats a signed MiB delta into a crisp pill string (`"+360 MiB"`, `"-680 MiB"`), or `None` when 0.
pub(crate) fn format_delta_mib(delta: i32) -> Option<String> {
    if delta == 0 {
        None
    } else if delta > 0 {
        Some(format!("+{delta} MiB"))
    } else {
        Some(format!("{delta} MiB"))
    }
}

/// Computes a full [`VramSnapshot`] from explicit telemetry + current and staged settings.
/// Separated from [`sample_telemetry`] so unit tests can verify RX 6950 XT 16 GB math deterministically.
pub(crate) fn compute_snapshot(
    telemetry: Telemetry,
    current_opts: &[(&str, Option<&str>)],
    staged_opts: &[(&str, Option<&str>)],
    series_s: bool,
    staged_series_s: Option<bool>,
    rt_hardware: bool,
    staged_rt_hardware: Option<bool>,
) -> VramSnapshot {
    let find_res = |opts: &[(&str, Option<&str>)], is_s: bool| -> (u32, u32) {
        opts.iter()
            .find(|(k, _)| *k == "resolution")
            .and_then(|(_, v)| *v)
            .and_then(parse_resolution)
            .unwrap_or(if is_s { (1920, 1080) } else { (2560, 1440) })
    };
    let cur_ctx = VramContext {
        output: find_res(current_opts, series_s),
        series_s,
        rt_hardware,
    };
    let next_series_s = staged_series_s.unwrap_or(series_s);
    let next_rt = staged_rt_hardware.unwrap_or(rt_hardware);
    let mut merged: Vec<(&str, Option<&str>)> = current_opts.to_vec();
    for &(k, v) in staged_opts {
        if let Some(slot) = merged.iter_mut().find(|(ek, _)| *ek == k) {
            slot.1 = v;
        } else {
            merged.push((k, v));
        }
    }
    let next_ctx = VramContext {
        output: find_res(&merged, next_series_s),
        series_s: next_series_s,
        rt_hardware: next_rt,
    };

    let model_mib = |opts: &[(&str, Option<&str>)], ctx: VramContext| -> i32 {
        let mut total = SERIES_X_BASELINE_MIB + console_cost_mib(ctx.series_s, ctx.rt_hardware);
        for &(k, v) in opts {
            total += setting_cost_mib(k, v, ctx);
        }
        total.max(1024)
    };

    let cur_model_mib = model_mib(current_opts, cur_ctx);
    let next_model_mib = model_mib(&merged, next_ctx);
    let delta_mib = next_model_mib - cur_model_mib;

    let budget_bytes = if telemetry.dedicated_total >= 4 * GIB {
        telemetry.dedicated_total
    } else if telemetry.dedicated_budget >= 4 * GIB {
        telemetry.dedicated_budget
    } else {
        RX_6950_XT_VRAM_BYTES
    };

    let (live_bytes, live_measured) = if telemetry.dedicated_used > 0 {
        (telemetry.dedicated_used, true)
    } else {
        ((cur_model_mib as u64) * MIB, false)
    };

    let predicted_mib = ((live_bytes / MIB) as i64 + i64::from(delta_mib)).max(512) as u64;
    let predicted_bytes = predicted_mib * MIB;
    let ratio = predicted_bytes as f32 / budget_bytes.max(MIB) as f32;
    let mut severity = VramSeverity::from_ratio(ratio);
    // Active heavy WDDM shared spillover (> 512 MiB) also raises spillover alert when near budget.
    if telemetry.shared_used >= 512 * MIB && ratio >= CAUTION_RATIO {
        severity = VramSeverity::Spillover;
    }

    VramSnapshot {
        live_bytes,
        budget_bytes,
        predicted_bytes,
        delta_mib,
        shared_bytes: telemetry.shared_used,
        retired_rt_bytes: telemetry.retired_rt_bytes,
        pools_kept: telemetry.pools_kept,
        severity,
        live_measured,
    }
}

/// Samples live GPU telemetry and computes the current + staged VRAM snapshot for F1.
pub(crate) fn snapshot_live(
    current_opts: &[(&str, Option<&str>)],
    staged_opts: &[(&str, Option<&str>)],
    series_s: bool,
    staged_series_s: Option<bool>,
    rt_hardware: bool,
    staged_rt_hardware: Option<bool>,
) -> VramSnapshot {
    compute_snapshot(
        sample_telemetry(),
        current_opts,
        staged_opts,
        series_s,
        staged_series_s,
        rt_hardware,
        staged_rt_hardware,
    )
}

/// Estimates the total RX 6950 XT VRAM footprint (in GiB) for a set of option choices,
/// console mode, and RT mode (used by preset unit tests).
#[cfg(test)]
pub(crate) fn estimate_profile_gib(opts: &[(&str, Option<&str>)], series_s: bool, rt_hardware: bool) -> f32 {
    let snap = compute_snapshot(Telemetry::default(), opts, &[], series_s, None, rt_hardware, None);
    snap.used_gib()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn severity_thresholds_match_82_and_93_percent_wddm_bands() {
        assert_eq!(VramSeverity::from_ratio(0.62), VramSeverity::Safe);
        assert_eq!(VramSeverity::from_ratio(0.819), VramSeverity::Safe);
        assert_eq!(VramSeverity::from_ratio(0.82), VramSeverity::Caution);
        assert_eq!(VramSeverity::from_ratio(0.93), VramSeverity::Caution);
        assert_eq!(VramSeverity::from_ratio(0.931), VramSeverity::Spillover);
        assert_eq!(VramSeverity::from_ratio(1.05), VramSeverity::Spillover);
    }

    #[test]
    fn per_setting_deltas_are_antisymmetric_and_physically_calibrated() {
        let ctx_1440 = VramContext { output: (2560, 1440), series_s: false, rt_hardware: true };
        let ctx_4k = VramContext { output: (3840, 2160), series_s: false, rt_hardware: true };
        let ctx_1080 = VramContext { output: (1920, 1080), series_s: false, rt_hardware: true };

        // FSR/DLSS 2x Frame Generation scales cleanly across 1080p / 1440p / 4K.
        assert_eq!(delta_mib("frame_generation", Some("off"), Some("2x"), ctx_1080), 220);
        assert_eq!(delta_mib("frame_generation", Some("off"), Some("2x"), ctx_1440), 360);
        assert_eq!(delta_mib("frame_generation", Some("off"), Some("2x"), ctx_4k), 760);
        assert_eq!(delta_mib("frame_generation", Some("2x"), Some("off"), ctx_1440), -360);

        // Texture detail drops reclaim substantial VRAM; legacy aliases match canonical values.
        assert_eq!(delta_mib("texture_detail", Some("full"), Some("1 level down"), ctx_1440), -680);
        assert_eq!(delta_mib("texture_detail", Some("max"), Some("high"), ctx_1440), -680);
        assert_eq!(delta_mib("texture_detail", Some("max"), Some("low"), ctx_1440), -1180);
        assert_eq!(delta_mib("texture_detail", Some("full"), Some("2 levels down"), ctx_1440), -1180);
        assert_eq!(delta_mib("upscaler_mode", Some("quality"), Some("85%"), ctx_1440), 480);
        assert_eq!(delta_mib("upscaler_mode", Some("85%"), Some("quality"), ctx_1440), -480);
        assert_eq!(delta_mib("upscaler_mode", Some("quality"), Some("ultra quality"), ctx_1440), 340);
        assert_eq!(delta_mib("shadow_cascade_res", Some("2048"), Some("4096"), ctx_1440), 440);

        // Zero delta formats as None; non-zero includes sign and MiB unit.
        assert_eq!(format_delta_mib(0), None);
        assert_eq!(format_delta_mib(360).as_deref(), Some("+360 MiB"));
        assert_eq!(format_delta_mib(-680).as_deref(), Some("-680 MiB"));
    }

    #[test]
    fn rx_6950_xt_16gb_live_and_staged_spillover_prediction() {
        let rx6950 = Telemetry {
            dedicated_total: RX_6950_XT_VRAM_BYTES,
            dedicated_budget: 15 * GIB,
            dedicated_used: 11_800 * MIB, // 11.52 GiB live (72% -> Safe)
            shared_used: 0,
            retired_rt_bytes: 128 * MIB,
            pools_kept: [1492 * MIB, 512 * MIB, 2400 * MIB, 1841 * MIB],
        };
        let cur = [("resolution", Some("2560x1440")), ("upscaler_mode", Some("quality")), ("frame_generation", Some("off"))];
        // Clean baseline -> Safe (< 82%).
        let base = compute_snapshot(rx6950, &cur, &[], false, None, true, None);
        assert!(base.live_measured);
        assert_eq!(base.budget_bytes, RX_6950_XT_VRAM_BYTES);
        assert_eq!(base.delta_mib, 0);
        assert_eq!(base.severity, VramSeverity::Safe);
        assert!(!base.spillover_alert());

        // Staging 4K + Native + 2x FG pushes RX 6950 XT past 93% -> Red Spillover alert!
        let heavy = [
            ("resolution", Some("3840x2160")),
            ("upscaler_mode", Some("native")),
            ("frame_generation", Some("2x")),
        ];
        let pred = compute_snapshot(rx6950, &cur, &heavy, false, None, true, None);
        assert!(pred.delta_mib > 3500, "4K+Native+2xFG must predict >3.5 GiB increase, got {}", pred.delta_mib);
        assert_eq!(pred.severity, VramSeverity::Spillover);
        assert!(pred.spillover_alert());
        assert!(pred.predicted_gib() > 15.0 && pred.predicted_gib() < 16.5, "got {:.2} GiB", pred.predicted_gib());

        // Staging 1080p + 1 level down textures drops into Caution/Safe cleanly.
        let light = [("texture_detail", Some("1 level down")), ("upscaler_mode", Some("balanced"))];
        let trim = compute_snapshot(rx6950, &cur, &light, false, None, true, None);
        assert!(trim.delta_mib < -800, "expected <-800 MiB, got {}", trim.delta_mib);
        assert_eq!(trim.severity, VramSeverity::Safe);
    }
}
