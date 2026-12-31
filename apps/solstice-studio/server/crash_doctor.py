"""Crash Doctor & 1-Click RX 6950 XT Smart Auto-Optimizer (`crash_doctor.py`).

Inspects `data/7952987A/crashes.log` and `data/7952987A/.crash_dismissed_ts` without
exposing local user paths or PII, supports 1-click `settings.ini` auto-healing & dismissal,
and provides display-aware (`EnumDisplaySettingsW` refresh rate + resolution) RX 6950 XT
1-click optimization (`POST /api/optimize`).
"""

from __future__ import annotations

import ctypes
import datetime as dt
import os
import re
import time
from pathlib import Path
from typing import Any, Callable

from . import config_io
from .launcher import SolsticeRuntime

_UNIX_HDR_RE = re.compile(r"^unix time\s+(\d+)(?:,\s*process\s+(\d+))?", re.IGNORECASE)
_HRESULT_RE = re.compile(r"\b(0x887A00[0-9A-F]{2}|0x8007000E|0xC0000[0-9A-F]{3})\b", re.IGNORECASE)
_MODULE_OFF_RE = re.compile(r"\b(darner(?:_native)?\.(?:exe|dll)\+0x[0-9a-fA-F]+)")
_GPU_READ_VA_RE = re.compile(r"it could not read\s+(0x[0-9a-fA-F]+)")
_CS_HASH_RE = re.compile(r"\b(?:cs|ps|ms|vs)=([0-9a-fA-F]{16})\b")


def _iso_utc(unix_ts: int) -> str:
    return dt.datetime.fromtimestamp(max(0, unix_ts), tz=dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def detect_primary_refresh_hz() -> int:
    """Query live primary display refresh rate via Win32 `EnumDisplaySettingsW` (`dmDisplayFrequency`)."""
    if os.name != "nt":
        return 60
    try:

        class _DEVMODEW(ctypes.Structure):
            _fields_ = [
                ("dmDeviceName", ctypes.c_wchar * 32),
                ("dmSpecVersion", ctypes.c_ushort),
                ("dmDriverVersion", ctypes.c_ushort),
                ("dmSize", ctypes.c_ushort),
                ("dmDriverExtra", ctypes.c_ushort),
                ("dmFields", ctypes.c_ulong),
                ("dmPositionX", ctypes.c_long),
                ("dmPositionY", ctypes.c_long),
                ("dmDisplayOrientation", ctypes.c_ulong),
                ("dmDisplayFixedOutput", ctypes.c_ulong),
                ("dmColor", ctypes.c_short),
                ("dmDuplex", ctypes.c_short),
                ("dmYResolution", ctypes.c_short),
                ("dmTTOption", ctypes.c_short),
                ("dmCollate", ctypes.c_short),
                ("dmFormName", ctypes.c_wchar * 32),
                ("dmLogPixels", ctypes.c_ushort),
                ("dmBitsPerPel", ctypes.c_ulong),
                ("dmPelsWidth", ctypes.c_ulong),
                ("dmPelsHeight", ctypes.c_ulong),
                ("dmDisplayFlags", ctypes.c_ulong),
                ("dmDisplayFrequency", ctypes.c_ulong),
            ]

        devmode = _DEVMODEW()
        devmode.dmSize = ctypes.sizeof(_DEVMODEW)
        ENUM_CURRENT_SETTINGS = -1
        ok = ctypes.windll.user32.EnumDisplaySettingsW(None, ENUM_CURRENT_SETTINGS, ctypes.byref(devmode))
        if ok and int(devmode.dmDisplayFrequency) >= 24:
            return int(devmode.dmDisplayFrequency)
    except (AttributeError, OSError, ValueError):
        pass
    return 0


def target_fps_cap_for_refresh(refresh_hz: int) -> str:
    if refresh_hz >= 160:
        return "162"
    if refresh_hz >= 115:
        return "120"
    return "60"


def _classify_crash_entry(unix_time: int, body_lines: list[str]) -> dict[str, Any]:
    joined = " ".join(ln.strip() for ln in body_lines if ln.strip())
    low = joined.lower()

    codes = [m.upper() for m in _HRESULT_RE.findall(joined)]
    # Prefer specific root-cause code (0x887A0006 / 0x887A0007 / 0xC0000005) over generic 0x887A0005 wrapper.
    code = "UNKNOWN"
    for preferred in ("0X887A0006", "0X887A0007", "0X887A0020", "0X8007000E", "0XC0000005"):
        if preferred in codes:
            code = "0x" + preferred[2:]
            break
    if code == "UNKNOWN" and codes:
        code = "0x" + codes[0][2:]

    va_match = _GPU_READ_VA_RE.search(joined)
    mod_match = _MODULE_OFF_RE.search(joined)
    shader_match = _CS_HASH_RE.search(joined)

    if "0x887a0006" in low or "0x887a0005" in low or "host gpu failure" in low or "device removed" in low:
        kind = "gpu_device_removed"
        if code == "UNKNOWN":
            code = "0x887A0006"
        title = f"D3D12 GPU Device Removed ({code})"
        details: list[str] = ["The DirectX 12 adapter stopped responding during frame submission"]
        if va_match:
            details.append(f"faulting GPU read VA {va_match.group(1)}")
        if shader_match:
            details.append(f"near shader {shader_match.group(1)}")
        summary = ", ".join(details) + "."
        recommendation = (
            "Click Heal & Dismiss to clamp oversized resolutions to your monitor, normalize texture_detail "
            "and shadow settings, and keep dynamic RT BLAS fast-build & VRR tearing active."
        )
    elif "0x8007000e" in low or "out of memory" in low or "no memory" in low:
        kind = "out_of_memory"
        if code == "UNKNOWN":
            code = "0x8007000E"
        title = f"VRAM / System Memory Exhaustion ({code})"
        summary = "An allocation exceeded available local VRAM or WDDM shared memory budget."
        recommendation = (
            "Click Heal & Dismiss or Auto-Tune to fit texture streaming, shadow cascades, and resolution "
            "safely under 82% of your GPU's local VRAM."
        )
    elif "0xc0000005" in low or "unhandled exception" in low:
        kind = "access_violation"
        if code == "UNKNOWN":
            code = "0xC0000005"
        where = mod_match.group(1) if mod_match else "title thread"
        title = f"Engine Memory Access Violation ({code})"
        summary = f"Unhandled memory fault recorded at {where}."
        recommendation = (
            "Verify installed ASI/Luau mods in Mod Forge if the crash repeats, and run Heal & Dismiss "
            "to ensure settings.ini uses canonical Solstice VI values."
        )
    else:
        kind = "engine_fault"
        title = f"Engine Runtime Fault ({code})" if code != "UNKNOWN" else "Engine Runtime Fault"
        snippet = re.sub(r"[A-Za-z]:\\[^\s;]+", "<path>", joined)[:180].strip()
        summary = snippet or "A runtime termination entry was recorded in crashes.log."
        recommendation = "Run Heal & Dismiss to validate settings.ini and clear this alert."

    return {
        "unix_time": unix_time,
        "iso_time": _iso_utc(unix_time),
        "kind": kind,
        "code": code,
        "title": title,
        "summary": summary,
        "recommendation": recommendation,
    }


def parse_latest_crash(crashes_log: Path) -> dict[str, Any] | None:
    """Parse the most recent entry in `data/7952987A/crashes.log`."""
    if not crashes_log.is_file():
        return None
    try:
        size = crashes_log.stat().st_size
        if size <= 0:
            return None
        # Read at most the last 256 KiB so large historical logs parse in < 1 ms.
        with open(crashes_log, "rb") as fh:
            if size > 262_144:
                fh.seek(size - 262_144)
            raw = fh.read().decode("utf-8", errors="replace")
    except OSError:
        return None

    lines = raw.splitlines()
    last_hdr_idx = -1
    last_unix = 0
    for idx, ln in enumerate(lines):
        m = _UNIX_HDR_RE.match(ln.strip())
        if m:
            last_hdr_idx = idx
            last_unix = int(m.group(1))

    if last_hdr_idx >= 0:
        body = lines[last_hdr_idx + 1 :]
        return _classify_crash_entry(last_unix, body)

    non_empty = [ln for ln in lines if ln.strip()]
    if not non_empty:
        return None
    try:
        fallback_ts = int(crashes_log.stat().st_mtime)
    except OSError:
        fallback_ts = int(time.time())
    return _classify_crash_entry(fallback_ts, non_empty[-12:])


class CrashDoctor:
    """Manages `GET /api/crash-doctor`, `POST /api/crash-doctor/heal`, and `POST /api/optimize`."""

    def __init__(
        self,
        runtime: SolsticeRuntime,
        refresh_probe: Callable[[], int] | None = None,
    ) -> None:
        self.runtime = runtime
        self._refresh_probe = refresh_probe or detect_primary_refresh_hz

    @property
    def crashes_log(self) -> Path:
        return self.runtime.title_data_dir / "crashes.log"

    @property
    def dismissed_ts_file(self) -> Path:
        return self.runtime.title_data_dir / ".crash_dismissed_ts"

    def _read_dismissed_ts(self) -> int:
        if not self.dismissed_ts_file.is_file():
            return 0
        try:
            return int(self.dismissed_ts_file.read_text(encoding="utf-8").strip() or "0")
        except (OSError, ValueError):
            return 0

    def status(self) -> dict[str, Any]:
        latest = parse_latest_crash(self.crashes_log)
        if latest is None:
            return {
                "ok": True,
                "has_recent_crash": False,
                "latest": None,
            }
        dismissed_ts = self._read_dismissed_ts()
        is_dismissed = dismissed_ts >= int(latest["unix_time"])
        latest_with_flag = {**latest, "dismissed": is_dismissed}
        return {
            "ok": True,
            "has_recent_crash": not is_dismissed,
            "latest": latest_with_flag,
        }

    def heal_or_dismiss(self, action: str = "heal") -> dict[str, Any]:
        act = str(action or "heal").strip().lower()
        if act not in ("heal", "dismiss"):
            raise ValueError(f"Invalid Crash Doctor action: {action!r} (expected 'heal' or 'dismiss')")

        healed = self.runtime.heal_settings_ini() if act == "heal" else {"healed": False, "changes": []}
        latest = parse_latest_crash(self.crashes_log)
        stamp = max(int(time.time()), int(latest["unix_time"]) if latest else 0)
        config_io.atomic_write_text(self.dismissed_ts_file, f"{stamp}\n")
        return {
            "ok": True,
            "healed": healed,
            "crash_doctor": self.status(),
        }

    def optimize_for_hardware(self) -> dict[str, Any]:
        """1-Click RX 6950 XT Smart Auto-Optimizer (`POST /api/optimize`)."""
        dw, dh = self.runtime._detect_display_resolution()
        display = f"{dw}x{dh}"

        hz = int(self._refresh_probe() or 0)
        if hz <= 0:
            with self.runtime._lock:
                if self.runtime._health_cache:
                    gpu = self.runtime._health_cache[1].get("gpu") or {}
                    hz = int(gpu.get("refresh_hz") or gpu.get("max_refresh_hz") or 0)
        if hz <= 0:
            gpu = self.runtime._probe_gpu_wmi()
            hz = int(gpu.get("refresh_hz") or gpu.get("max_refresh_hz") or 0)
        if hz <= 0:
            hz = 60

        target_cap = target_fps_cap_for_refresh(hz)
        vram_mib = self.runtime.total_vram_mib()
        if vram_mib >= 12 * 1024:
            preset_id = "solstice_ultra_rt"
            upscaler_mode = "85%"
            texture_detail = "full"
        elif vram_mib >= 10 * 1024:
            preset_id = "xbox_series_x"
            upscaler_mode = "quality"
            texture_detail = "full"
        else:
            preset_id = "xbox_series_s"
            upscaler_mode = "quality"
            texture_detail = "1 level down"

        self.runtime.apply_preset(preset_id)
        config_io.write_sectioned_ini(
            self.runtime.settings_ini,
            {
                "picture": {
                    "resolution": display,
                    "upscaler": "fsr",
                    "upscaler_mode": upscaler_mode,
                    "frame_rate": target_cap,
                    "texture_detail": texture_detail,
                }
            },
        )
        config_io.write_flat_ini(
            self.runtime.menu_style_ini,
            {
                "tearing": "1",
                "fast_simulation": "0",
            },
        )
        prof = config_io.read_solstice_profile(self.runtime.profile_json)
        prof["active_preset"] = preset_id
        prof.setdefault("engine", {})["fast_simulation"] = False
        config_io.write_solstice_profile(self.runtime.profile_json, prof)

        self.runtime.heal_settings_ini()
        vram = self.runtime.estimate_vram_budget()
        return {
            "ok": True,
            "applied_preset": preset_id,
            "display": display,
            "refresh_hz": hz,
            "target_fps_cap": target_cap,
            "predicted_vram_gib": float(vram["predicted_gib"]),
        }
