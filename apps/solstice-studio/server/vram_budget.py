"""Live + predicted 16.00 GiB RX 6950 XT VRAM Budget Engine for Solstice Studio.

Mirrors the Wave 26 Pillar 4 (`settings/vram_budget.rs`) memory pool accounting so in-game F1
and desktop Solstice Studio report consistent MiB totals, per-setting `± MiB` deltas, and
Green (<82%) / Amber (82-93%) / Red (>93% WDDM spillover) thresholds.
"""

from __future__ import annotations

from typing import Any

DEFAULT_TOTAL_VRAM_MIB: int = 16384  # 16.00 GiB (RX 6950 XT)
SAFE_THRESHOLD_PCT: float = 82.0
CAUTION_THRESHOLD_PCT: float = 93.0

UPSCALER_SCALE_BY_MODE: dict[str, float] = {
    "native": 1.00,
    "85%": 0.85,
    "ultra quality": 0.77,
    "quality": 0.67,
    "balanced": 0.58,
    "performance": 0.50,
    "ultra performance": 0.33,
}

# Settings mutability classification matching `darner-game/src/settings.rs` (`When::Now`/`Reset` vs `When::Start`).
SETTING_APPLY_MODE: dict[str, str] = {
    "pic.resolution": "restart",
    "pic.upscaler": "live",
    "pic.upscaler_mode": "live",
    "pic.frame_generation": "live",
    "pic.frame_rate": "live",
    "pic.upscaler_sharpening": "live",
    "pic.ray_tracing": "restart",
    "pic.distant_rt_shadows": "live",
    "pic.draw_distance": "live",
    "pic.crowd_density": "live",
    "pic.traffic_density": "live",
    "pic.texture_detail": "restart",
    "pic.shadow_cascade_res": "restart",
    "unt.global_illumination_quality": "live",
    "unt.reflection_quality": "live",
    "unt.bvh_quality": "live",
    "unt.rt_directional_shadows": "live",
    "unt.rt_local_shadows": "restart",
    "unt.shadow_cascade_res": "restart",
    "unt.texture_streaming_quality": "live",
    "menu.display_mode": "live",
    "menu.perf_overlay": "live",
    "menu.recording_threads": "restart",
    "menu.aniso": "live",
    "menu.pc_controls": "live",
    "menu.hdr_bool": "restart",
    "menu.skip_intro_bool": "restart",
    "menu.tearing_bool": "live",
    "menu.console_profile": "restart",
    "eng.async_compute": "restart",
    "eng.fast_simulation": "live",
    "eng.fsr_version": "restart",
    "eng.fsr4_int8": "restart",
    "eng.mesh_multidraw": "restart",
    "eng.char_graph": "restart",
    "eng.fsr_rtao": "restart",
    "eng.exact_fp": "restart",
    "eng.aniso_all": "restart",
    "eng.fg_earlier_depth": "restart",
    "eng.fg_car_fix": "restart",
    "eng.fg_edge_fix": "restart",
    "eng.waitable_swapchain": "restart",
    "eng.gpu_profile": "restart",
    "fov.stock_fov": "restart",
    "fov.third_person_fov": "restart",
    "fov.vehicle_fov": "restart",
    "fov.vehicle_speed_fov": "restart",
    "aud.hdr10_peak_nits": "live",
    "aud.spatial_mode": "restart",
    "tk.options.aim_key": "live",
    "tk.options.tap_ms": "live",
    "tk.options.hold_ms": "live",
    "tk.mouse.sensitivity": "live",
    "tk.mouse.aim_sensitivity": "live",
    "tk.mouse.vehicle_sensitivity": "live",
    "tk.mouse.invert_y": "live",
}


def _parse_resolution(raw: Any) -> tuple[int, int]:
    text = str(raw or "1920x1080").strip().lower().replace("×", "x")
    parts = text.split("x")
    if len(parts) == 2:
        try:
            w = max(640, min(7680, int(parts[0].strip())))
            h = max(360, min(4320, int(parts[1].strip())))
            return w, h
        except ValueError:
            pass
    return 1920, 1080


def _parse_pct(raw: Any, default: int = 100) -> int:
    text = str(raw or "").strip().rstrip("%")
    try:
        return max(50, min(150, int(float(text))))
    except ValueError:
        return default


def _flat_config(bundle: dict[str, Any]) -> dict[str, Any]:
    """Normalize a settings bundle ({settings:{picture,untested}, menu_style, profile}) into flat keys."""
    sec = bundle.get("settings") if isinstance(bundle.get("settings"), dict) else {}
    pic = sec.get("picture") if isinstance(sec.get("picture"), dict) else {}
    unt = sec.get("untested") if isinstance(sec.get("untested"), dict) else {}
    menu = bundle.get("menu_style") if isinstance(bundle.get("menu_style"), dict) else {}
    prof = bundle.get("profile") if isinstance(bundle.get("profile"), dict) else {}
    eng = prof.get("engine") if isinstance(prof.get("engine"), dict) else {}

    hdr_val = menu.get("hdr")
    hdr_on = str(hdr_val).strip().lower() in ("1", "true", "on")

    return {
        "resolution": str(pic.get("resolution") or "1920x1080").strip().lower(),
        "upscaler": str(pic.get("upscaler") or "fsr").strip().lower(),
        "upscaler_mode": str(pic.get("upscaler_mode") or "quality").strip().lower(),
        "frame_generation": str(pic.get("frame_generation") or "off").strip().lower(),
        "ray_tracing": str(pic.get("ray_tracing") or "hardware").strip().lower(),
        "distant_rt_shadows": str(pic.get("distant_rt_shadows") or "off").strip().lower(),
        "draw_distance": _parse_pct(pic.get("draw_distance"), 100),
        "crowd_density": _parse_pct(pic.get("crowd_density"), 85),
        "traffic_density": _parse_pct(pic.get("traffic_density"), 85),
        "texture_detail": str(pic.get("texture_detail") or "full").strip().lower(),
        "gi": str(unt.get("global_illumination_quality") or "high").strip().lower(),
        "refl": str(unt.get("reflection_quality") or "high").strip().lower(),
        "bvh": str(unt.get("bvh_quality") or "medium").strip().lower(),
        "rt_dir": str(unt.get("rt_directional_shadows") or "low").strip().lower(),
        "rt_local": str(unt.get("rt_local_shadows") or "low").strip().lower(),
        "shadow_cascade_res": str(pic.get("shadow_cascade_res") or unt.get("shadow_cascade_res") or "2048").strip(),
        "texture_streaming": str(unt.get("texture_streaming_quality") or "ultra").strip().lower(),
        "console_profile": str(menu.get("console_profile") or "series_x").strip().lower(),
        "hdr": hdr_on,
        "fsr_rtao": str(eng.get("fsr_rtao") or "off").strip().lower(),
        "fsr4_int8": bool(eng.get("fsr4_int8", True)),
    }


def predict_vram_pools(bundle: dict[str, Any]) -> dict[str, int]:
    """Compute per-pool VRAM footprint in MiB for a Solstice VI configuration.

    Calibrated to RX 6950 XT 16 GiB measurements (`#686` Pillar 4):
      - Xbox Series S       ~ 6.8 GiB (~6,960 MiB)
      - Xbox Series X       ~10.0 GiB (~10,240 MiB)
      - PS5 Pro             ~11.4 GiB (~11,670 MiB)
      - Solstice Ultra RT   ~12.2 GiB (~12,490 MiB)
    """
    c = _flat_config(bundle)
    is_series_s = c["console_profile"] == "series_s"

    # 1. Engine Core / `space` (buffers, shader heaps, command rings)
    engine_core = 1920 if is_series_s else 2400

    # 2. Textures & Streaming (`textures` + `streamed`)
    tex_detail_mult = {
        "2 levels down": 0.62,
        "low": 0.62,
        "1 level down": 0.85,
        "medium": 0.85,
        "high": 0.85,
        "full": 1.00,
        "default": 1.00,
        "max": 1.00,
    }.get(c["texture_detail"], 1.00)
    stream_base = {"low": 1520, "medium": 1960, "high": 2240, "ultra": 2440}.get(c["texture_streaming"], 2440)
    tex_base = 1320 if is_series_s else 1841
    if is_series_s:
        stream_base = int(stream_base * 0.81)
    textures_mib = int(round((tex_base + stream_base) * tex_detail_mult))

    # 3. Geometry, World & Population (`files_card`)
    world_base = 1080 if is_series_s else 1492
    draw_delta = int(round((c["draw_distance"] - 100) * 6.5))
    pop_delta = int(round(((c["crowd_density"] - 85) + (c["traffic_density"] - 85)) * 3.0))
    world_mib = max(720, world_base + draw_delta + pop_delta)

    # 4. Ray Tracing / BVH / AS Pools (`rays`)
    if c["ray_tracing"] == "off":
        rt_mib = 120
    else:
        rt_mib = 540 if is_series_s else 620
        rt_mib += {"low": 90, "medium": 180, "high": 320, "ultra": 420}.get(c["gi"], 180)
        rt_mib += {"low": 80, "medium": 170, "high": 310, "ultra": 400}.get(c["refl"], 170)
        rt_mib += {"low": 80, "medium": 180, "high": 340, "ultra": 440}.get(c["bvh"], 180)
        rt_mib += {"off": 0, "low": 55, "medium": 135, "high": 230, "ultra": 300}.get(c["rt_dir"], 55)
        rt_mib += {"off": 0, "low": 50, "medium": 130, "high": 210, "ultra": 280}.get(c["rt_local"], 50)
        if c["distant_rt_shadows"] == "on":
            rt_mib += 190
        if c["fsr_rtao"] == "half":
            rt_mib += 95
        elif c["fsr_rtao"] == "full":
            rt_mib += 220

    # 5. Render Targets, GBuffer, Shadow Cascades & Upscaler History
    w, h = _parse_resolution(c["resolution"])
    out_ratio = (w * h) / float(1920 * 1080)
    scale = 1.0 if c["upscaler"] == "off" else UPSCALER_SCALE_BY_MODE.get(c["upscaler_mode"], 0.67)
    internal_ratio = out_ratio * (scale * scale)

    gbuffer_mib = int(round(360.0 * internal_ratio + 240.0 * out_ratio))
    cascade_mib = {"1024": 140, "2048": 320, "3072": 520, "4096": 760}.get(c["shadow_cascade_res"], 320)
    hdr_mib = int(round(95.0 * out_ratio)) if c["hdr"] else 0
    upscaler_hist_mib = int(round((115.0 if c["fsr4_int8"] else 75.0) * out_ratio)) if c["upscaler"] != "off" else 0
    targets_mib = gbuffer_mib + cascade_mib + hdr_mib + upscaler_hist_mib

    # 6. Frame Generation Buffers (`fsr_generated`)
    fg_base = {"off": 0, "2x": 220, "3x": 370, "4x": 780}.get(c["frame_generation"], 0)
    fg_mib = int(round(fg_base * max(1.0, out_ratio ** 0.75))) if fg_base else 0

    return {
        "engine_core": engine_core,
        "textures": textures_mib,
        "world": world_mib,
        "rt_bvh": rt_mib,
        "render_targets": targets_mib,
        "frame_gen": fg_mib,
    }


def _clone_and_override(bundle: dict[str, Any], field_id: str, value: Any) -> dict[str, Any]:
    out = {
        "settings": {
            "picture": dict((bundle.get("settings") or {}).get("picture") or {}),
            "untested": dict((bundle.get("settings") or {}).get("untested") or {}),
        },
        "menu_style": dict(bundle.get("menu_style") or {}),
        "profile": {
            **(bundle.get("profile") or {}),
            "engine": dict(((bundle.get("profile") or {}).get("engine")) or {}),
        },
    }
    if field_id.startswith("pic."):
        out["settings"]["picture"][field_id[4:]] = value
    elif field_id.startswith("unt."):
        out["settings"]["untested"][field_id[4:]] = value
    elif field_id == "menu.hdr_bool":
        out["menu_style"]["hdr"] = "1" if value else "0"
    elif field_id.startswith("menu."):
        out["menu_style"][field_id[5:]] = value
    elif field_id.startswith("eng."):
        out["profile"]["engine"][field_id[4:]] = value
    return out


_VRAM_TRACKED_FIELDS: tuple[str, ...] = (
    "pic.resolution",
    "pic.upscaler",
    "pic.upscaler_mode",
    "pic.frame_generation",
    "pic.ray_tracing",
    "pic.distant_rt_shadows",
    "pic.draw_distance",
    "pic.crowd_density",
    "pic.traffic_density",
    "pic.texture_detail",
    "pic.shadow_cascade_res",
    "unt.global_illumination_quality",
    "unt.reflection_quality",
    "unt.bvh_quality",
    "unt.rt_directional_shadows",
    "unt.rt_local_shadows",
    "unt.shadow_cascade_res",
    "unt.texture_streaming_quality",
    "menu.console_profile",
    "menu.hdr_bool",
    "eng.fsr_rtao",
    "eng.fsr4_int8",
)


def _extract_field(bundle: dict[str, Any], field_id: str) -> Any:
    sec = bundle.get("settings") or {}
    if field_id.startswith("pic."):
        return (sec.get("picture") or {}).get(field_id[4:])
    if field_id.startswith("unt."):
        return (sec.get("untested") or {}).get(field_id[4:])
    if field_id == "menu.hdr_bool":
        return str((bundle.get("menu_style") or {}).get("hdr") or "0") == "1"
    if field_id.startswith("menu."):
        return (bundle.get("menu_style") or {}).get(field_id[5:])
    if field_id.startswith("eng."):
        return ((bundle.get("profile") or {}).get("engine") or {}).get(field_id[4:])
    return None


def evaluate_vram_budget(
    saved_bundle: dict[str, Any],
    draft_bundle: dict[str, Any] | None = None,
    total_mib: int = DEFAULT_TOTAL_VRAM_MIB,
) -> dict[str, Any]:
    """Evaluate saved vs predicted VRAM footprint, WDDM tier, and per-setting `± MiB` deltas."""
    total = max(4096, int(total_mib or DEFAULT_TOTAL_VRAM_MIB))
    draft = draft_bundle if draft_bundle is not None else saved_bundle

    saved_pools = predict_vram_pools(saved_bundle)
    draft_pools = predict_vram_pools(draft)
    saved_mib = sum(saved_pools.values())
    predicted_mib = sum(draft_pools.values())
    delta_mib = predicted_mib - saved_mib

    pct = round((predicted_mib / float(total)) * 100.0, 1)
    if pct > CAUTION_THRESHOLD_PCT:
        tier = "spillover"
        wddm_warning = f"Exceeds {CAUTION_THRESHOLD_PCT:.0f}% local VRAM — WDDM shared-RAM spillover & traversal stutter risk"
    elif pct >= SAFE_THRESHOLD_PCT:
        tier = "caution"
        wddm_warning = f"High local VRAM headroom ({pct:.1f}%) — close background overlays during city driving"
    else:
        tier = "safe"
        wddm_warning = ""

    # Per-setting marginal MiB delta comparing draft's value vs saved baseline's value.
    setting_deltas: dict[str, int] = {}
    for fid in _VRAM_TRACKED_FIELDS:
        draft_val = _extract_field(draft, fid)
        saved_val = _extract_field(saved_bundle, fid)
        if draft_val == saved_val:
            continue
        reverted = _clone_and_override(draft, fid, saved_val)
        reverted_mib = sum(predict_vram_pools(reverted).values())
        diff = predicted_mib - reverted_mib
        if diff != 0:
            setting_deltas[fid] = diff

    return {
        "total_mib": total,
        "total_gib": round(total / 1024.0, 2),
        "saved_mib": saved_mib,
        "saved_gib": round(saved_mib / 1024.0, 2),
        "predicted_mib": predicted_mib,
        "predicted_gib": round(predicted_mib / 1024.0, 2),
        "delta_mib": delta_mib,
        "pct": pct,
        "tier": tier,
        "thresholds": {
            "safe_pct": SAFE_THRESHOLD_PCT,
            "caution_pct": CAUTION_THRESHOLD_PCT,
        },
        "wddm_warning": wddm_warning,
        "pools": draft_pools,
        "setting_deltas": setting_deltas,
        "apply_modes": dict(SETTING_APPLY_MODE),
    }
