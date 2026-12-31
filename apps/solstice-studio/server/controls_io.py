"""TrueKeys Mouse, Analog Trigger & 4-Way Camera FOV Studio I/O (`controls.ini` + `menu_style.ini`).

Maps every control & camera setting 1:1 to `darner-pc`'s authoritative `Store::Controls`
(`data/7952987A/controls.ini`) and `Store::Menu` (`data/7952987A/menu_style.ini`) keys while
preserving user comments and custom bindings.
"""

from __future__ import annotations

import math
import re
from pathlib import Path
from typing import Any

from . import config_io

DEFAULT_CONTROLS: dict[str, str] = {
    "sensitivity": "1",
    "aim_sensitivity": "0.7",
    "scope_sensitivity": "0.5",
    "vehicle_sensitivity": "1",
    "vertical_sensitivity": "1",
    "mouse_linear_look": "1",
    "invert_y": "0",
    "zoom_scale": "1",
    "vehicle_auto_center": "1",
    "tk_steer_ramp_ms": "120",
    "tk_walk_scale": "0.38",
    "tk_wheel_sensitivity": "1",
    "phone_navigation_sensitivity": "1",
    "tk_map_pan_speed": "300",
    "tk_map_edge_pan_speed": "450",
    "lt_strength": "100",
    "rt_strength": "100",
    "lmb_melee": "1",
}

DEFAULT_CAMERA: dict[str, str] = {
    "pc_controls": "truekeys",
    "prompts": "auto",
    "native_first_person": "1",
    "third_person_fov": "+10",
    "vehicle_fov": "+18",
    "first_person_vehicle_fov": "0",
    "vehicle_speed_fov": "6",
}

SHORTCUTS_MATRIX: list[dict[str, str]] = [
    {"keys": "F1", "action": "Open Solstice In-Game Settings & Live Renderer HUD"},
    {"keys": "F3", "action": "Cycle Performance & Frame-Time Telemetry Overlay"},
    {"keys": "F4", "action": "Open Solstice VI Native Trainer & Kinetic Powers"},
    {"keys": "F11", "action": "Capture 12-Frame Visual Forensics Burst & Heatmap"},
    {"keys": "V", "action": "Cycle Camera Distance / True 1st-Person View"},
    {"keys": "Tab", "action": "Weapon Wheel / Quick Holster"},
    {"keys": "Left Alt", "action": "Character Switch & Context Action Wheel"},
    {"keys": "Q", "action": "Enter / Exit Tactical Cover"},
    {"keys": "Caps Lock", "action": "Toggle Precision Walk / Special Ability"},
    {"keys": "Up / Mouse3", "action": "Open In-Game Phone"},
    {"keys": "M / Esc", "action": "Open Leonida World Map"},
    {"keys": "Alt + Enter", "action": "Toggle Borderless Windowed / Fullscreen"},
]

_FOV_OFFSET_RE = re.compile(r"^\+(\d{1,2})$")
_FOV_ABS_RE = re.compile(r"^(\d{1,3})$")


def _fmt_float(val: float, decimals: int = 2) -> str:
    s = f"{val:.{decimals}f}".rstrip("0").rstrip(".")
    return s or "0"


def _validate_float_range(key: str, raw: Any, lo: float, hi: float, decimals: int = 2) -> str:
    try:
        val = float(str(raw).strip())
    except (TypeError, ValueError) as exc:
        raise ValueError(f"Invalid numeric value for {key}: {raw!r}") from exc
    if not math.isfinite(val) or val < lo or val > hi:
        raise ValueError(f"{key} out of range [{lo}, {hi}]: {val}")
    return _fmt_float(val, decimals=decimals)


def _validate_int_range(key: str, raw: Any, lo: int, hi: int) -> str:
    try:
        val = int(round(float(str(raw).strip())))
    except (TypeError, ValueError) as exc:
        raise ValueError(f"Invalid integer value for {key}: {raw!r}") from exc
    if val < lo or val > hi:
        raise ValueError(f"{key} out of range [{lo}, {hi}]: {val}")
    return str(val)


def _validate_bool01(key: str, raw: Any) -> str:
    if isinstance(raw, bool):
        return "1" if raw else "0"
    s = str(raw).strip().lower()
    if s in ("1", "true", "on", "yes"):
        return "1"
    if s in ("0", "false", "off", "no"):
        return "0"
    raise ValueError(f"Invalid boolean flag for {key}: {raw!r}")


def _validate_fov(key: str, raw: Any, allow_offset: bool) -> str:
    s = str(raw).strip().rstrip("°").strip()
    if s in ("0", "default", "stock", "off", ""):
        return "0"
    if allow_offset:
        m_off = _FOV_OFFSET_RE.match(s)
        if m_off:
            deg = int(m_off.group(1))
            if deg == 0:
                return "0"
            if 1 <= deg <= 35:
                return f"+{deg}"
            raise ValueError(f"{key} offset out of range [+1..+35]: {raw!r}")
    m_abs = _FOV_ABS_RE.match(s)
    if m_abs:
        deg = int(m_abs.group(1))
        if allow_offset and 1 <= deg <= 35:
            return f"+{deg}"
        if 55 <= deg <= 125:
            return str(deg)
    raise ValueError(f"Invalid FOV specification for {key}: {raw!r}")


def validate_controls_updates(raw_controls: dict[str, Any]) -> dict[str, str]:
    out: dict[str, str] = {}
    for k, v in raw_controls.items():
        if k not in DEFAULT_CONTROLS:
            raise ValueError(f"Unknown controls key: {k}")
        if k in ("sensitivity", "aim_sensitivity", "scope_sensitivity", "vehicle_sensitivity", "tk_wheel_sensitivity"):
            out[k] = _validate_float_range(k, v, 0.05, 5.0, decimals=2)
        elif k == "vertical_sensitivity":
            out[k] = _validate_float_range(k, v, 0.10, 5.0, decimals=2)
        elif k == "phone_navigation_sensitivity":
            out[k] = _validate_float_range(k, v, 0.0, 5.0, decimals=2)
        elif k == "tk_walk_scale":
            out[k] = _validate_float_range(k, v, 0.10, 1.0, decimals=2)
        elif k == "tk_steer_ramp_ms":
            out[k] = _validate_int_range(k, v, 0, 1000)
        elif k == "tk_map_pan_speed":
            out[k] = _validate_int_range(k, v, 50, 2000)
        elif k == "tk_map_edge_pan_speed":
            out[k] = _validate_int_range(k, v, 0, 2000)
        elif k in ("lt_strength", "rt_strength"):
            out[k] = _validate_int_range(k, v, 10, 100)
        elif k in ("mouse_linear_look", "invert_y", "zoom_scale"):
            out[k] = _validate_bool01(k, v)
        elif k == "vehicle_auto_center":
            s = str(v).strip().lower()
            if s in ("1", "true", "on"):
                out[k] = "1"
            elif s in ("0", "false", "off"):
                out[k] = "0"
            elif s == "auto":
                out[k] = "auto"
            else:
                raise ValueError(f"Invalid vehicle_auto_center: {v!r}")
        elif k == "lmb_melee":
            s = str(v).strip().lower()
            if s not in ("0", "1", "b", "x"):
                raise ValueError(f"Invalid lmb_melee choice: {v!r}")
            out[k] = s
    return out


def validate_camera_updates(raw_camera: dict[str, Any]) -> dict[str, str]:
    out: dict[str, str] = {}
    for k, v in raw_camera.items():
        if k not in DEFAULT_CAMERA:
            raise ValueError(f"Unknown camera key: {k}")
        if k == "pc_controls":
            s = str(v).strip().lower()
            if s not in ("truekeys", "darner", "off", "pad", "auto", "mnk", "dualsense"):
                raise ValueError(f"Invalid pc_controls mode: {v!r}")
            out[k] = s
        elif k == "prompts":
            s = str(v).strip().lower()
            if s not in ("auto", "xbox", "playstation", "keys"):
                raise ValueError(f"Invalid prompts glyph set: {v!r}")
            out[k] = s
        elif k == "native_first_person":
            out[k] = _validate_bool01(k, v)
        elif k in ("third_person_fov", "vehicle_fov"):
            out[k] = _validate_fov(k, v, allow_offset=True)
        elif k == "first_person_vehicle_fov":
            out[k] = _validate_fov(k, v, allow_offset=False)
        elif k == "vehicle_speed_fov":
            out[k] = _validate_int_range(k, v, 0, 10)
    return out


def read_controls_bundle(
    controls_ini: Path,
    menu_style_ini: Path,
    profile_json: Path | None = None,
) -> dict[str, Any]:
    """Return `GET /api/controls` payload merged over authoritative TrueKeys/Solstice defaults."""
    raw_ctrl = config_io.read_flat_ini(controls_ini)
    raw_menu = config_io.read_flat_ini(menu_style_ini)
    prof_fov: dict[str, Any] = {}
    if profile_json is not None and profile_json.is_file():
        prof = config_io.read_solstice_profile(profile_json)
        if isinstance(prof.get("fov"), dict):
            prof_fov = prof["fov"]

    controls_out: dict[str, str] = {}
    for key, default_val in DEFAULT_CONTROLS.items():
        val = next((v for k, v in raw_ctrl.items() if k.lower() == key.lower()), None)
        controls_out[key] = str(val).strip() if val is not None and str(val).strip() != "" else default_val

    camera_out: dict[str, str] = {}
    for key, default_val in DEFAULT_CAMERA.items():
        val = next((v for k, v in raw_menu.items() if k.lower() == key.lower()), None)
        if (val is None or str(val).strip() == "") and key in ("third_person_fov", "vehicle_fov", "vehicle_speed_fov"):
            if prof_fov.get("stock_fov"):
                val = "0"
            elif key in prof_fov and prof_fov[key] is not None:
                val = str(prof_fov[key])
        camera_out[key] = str(val).strip() if val is not None and str(val).strip() != "" else default_val

    return {
        "ok": True,
        "controls": controls_out,
        "camera": camera_out,
        "shortcuts": list(SHORTCUTS_MATRIX),
    }


def write_controls_bundle(
    controls_ini: Path,
    menu_style_ini: Path,
    controls_updates: dict[str, Any] | None = None,
    camera_updates: dict[str, Any] | None = None,
    profile_json: Path | None = None,
) -> dict[str, Any]:
    """Validate & persist `controls.ini` + `menu_style.ini` (and sync `solstice_profile.json` FOV)."""
    clean_ctrl = validate_controls_updates(controls_updates or {})
    clean_cam = validate_camera_updates(camera_updates or {})

    if clean_ctrl:
        config_io.write_flat_ini(controls_ini, clean_ctrl)
    if clean_cam:
        config_io.write_flat_ini(menu_style_ini, clean_cam)
        if profile_json is not None and any(k in clean_cam for k in ("third_person_fov", "vehicle_fov", "vehicle_speed_fov")):
            prof = config_io.read_solstice_profile(profile_json)
            fov = prof.setdefault("fov", {})
            if "third_person_fov" in clean_cam:
                fov["third_person_fov"] = clean_cam["third_person_fov"]
            if "vehicle_fov" in clean_cam:
                fov["vehicle_fov"] = clean_cam["vehicle_fov"]
            if "vehicle_speed_fov" in clean_cam:
                fov["vehicle_speed_fov"] = int(clean_cam["vehicle_speed_fov"])
            fov["stock_fov"] = (
                fov.get("third_person_fov") in ("0", "")
                and fov.get("vehicle_fov") in ("0", "")
                and int(fov.get("vehicle_speed_fov") or 0) == 0
            )
            config_io.write_solstice_profile(profile_json, prof)

    return read_controls_bundle(controls_ini, menu_style_ini, profile_json=profile_json)
