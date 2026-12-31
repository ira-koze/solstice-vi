"""True Add-On Vehicles manager backed by `vicerpf v0.17.0` (`mods/vicerpf/mods.json`).

Enforces GTA VI 1.0.2.1's 350-slot `CVehicleModelInfo` cap (327 vanilla stock cars + 23 add-on slots),
strict path/identifier validation, and a live-game process guard so archives in `mods/rpf/` are never
mutated while `darner.exe` / `game_scarlett_master.exe` is running.
"""

from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import time
import zipfile
from collections.abc import Callable
from pathlib import Path
from typing import Any

VANILLA_VEHICLE_COUNT: int = 327
MAX_VEHICLE_POOL_SLOTS: int = 350
MAX_ADDON_VEHICLE_SLOTS: int = MAX_VEHICLE_POOL_SLOTS - VANILLA_VEHICLE_COUNT  # 23
MAX_MODS_JSON_BYTES: int = 16 * 1024 * 1024  # 16 MiB (matches ViceHook & trainer/addons.rs)
MAX_ADDON_ZIP_BYTES: int = 256 * 1024 * 1024  # 256 MiB uploaded GTA V car zip limit
MAX_ADDON_UNZIPPED_BYTES: int = 512 * 1024 * 1024  # 512 MiB zip-bomb guard
VICERPF_CLI_TIMEOUT_S: float = 300.0

ALLOWED_DONORS: tuple[dict[str, str], ...] = (
    {"id": "banshee", "label": "Banshee (2-Door Sports / Coupe)"},
    {"id": "feroci", "label": "Feroci (4-Door Sedan / SUV)"},
    {"id": "boxville", "label": "Boxville (Van / Utility)"},
    {"id": "double", "label": "Double (Motorbike)"},
)
ALLOWED_DONOR_IDS: frozenset[str] = frozenset(d["id"] for d in ALLOWED_DONORS)

_ADDON_NAME_RE = re.compile(r"^[a-z0-9_]{1,15}$")
_COLOUR_RE = re.compile(r"^[0-9A-Fa-f]{6}$")
_CAR_MODEL_RE = re.compile(r"^[A-Za-z0-9_\-]{1,48}$")
_GAME_PROCESS_NAMES: tuple[str, ...] = ("darner", "game_scarlett_master", "vodka-continued", "larp")
_GTA5_SOURCE_EXTS: frozenset[str] = frozenset({".yft", ".ytd", ".meta", ".rpf", ".oiv", ".zft"})


def detect_vicerpf_exe(runtime_dir: Path) -> Path | None:
    """Locate staged `vicerpf.exe` under `<runtime_dir>/tools/vicerpf/` (or env override)."""
    candidates: list[Path] = []
    env_exe = (os.environ.get("DARNER_VICERPF_EXE") or os.environ.get("VICERPF_EXE") or "").strip()
    if env_exe:
        candidates.append(Path(env_exe))
    candidates.extend([
        runtime_dir / "tools" / "vicerpf" / "vicerpf.exe",
        runtime_dir / "vicerpf" / "vicerpf.exe",
    ])
    for cand in candidates:
        try:
            if cand.is_file() and cand.name.lower() == "vicerpf.exe":
                return cand.resolve()
        except OSError:
            continue
    return None


def detect_running_game_processes() -> list[str]:
    """Query Windows for active GTA VI / compatibility-layer processes via `Get-Process`."""
    if os.name != "nt":
        return []
    names_arg = ",".join(_GAME_PROCESS_NAMES)
    cmd = (
        f"$p = Get-Process -Name {names_arg} -ErrorAction SilentlyContinue; "
        "if ($p) { $p | Select-Object -ExpandProperty ProcessName -Unique | ConvertTo-Json -Compress }"
    )
    try:
        proc = subprocess.run(
            ["powershell", "-NoProfile", "-Command", cmd],
            capture_output=True,
            text=True,
            timeout=4.0,
            check=False,
        )
        out = proc.stdout.strip()
        if proc.returncode != 0 or not out:
            return []
        parsed = json.loads(out)
        if isinstance(parsed, str):
            return [parsed]
        if isinstance(parsed, list):
            return [str(x) for x in parsed if str(x).strip()]
    except (OSError, subprocess.SubprocessError, json.JSONDecodeError):
        pass
    return []


def _pretty_model_name(model: str) -> str:
    parts = [p for p in re.split(r"[_\-]+", model.strip()) if p]
    return " ".join(p[0].upper() + p[1:] for p in parts) if parts else model


def _clean_shown_name(raw: Any, fallback: str) -> str:
    text = str(raw or "").strip()
    if not text or any(ord(ch) < 0x20 or ord(ch) == 0x7F for ch in text):
        return fallback
    clipped = text[:60].rstrip()
    return clipped or fallback


def parse_vicerpf_mods_json(path: Path) -> tuple[list[dict[str, Any]], list[dict[str, Any]]]:
    """Parse `<mods>/vicerpf/mods.json` mirroring ViceHook & `trainer/addons.rs` load-order rules.

    Returns `(installed_mods, deduplicated_cars)`. Malformed/missing JSON returns empty lists cleanly.
    """
    if not path.is_file():
        return [], []
    try:
        if path.stat().st_size > MAX_MODS_JSON_BYTES:
            return [], []
        raw = json.loads(path.read_text(encoding="utf-8-sig"))
    except (OSError, json.JSONDecodeError, ValueError):
        return [], []

    if not isinstance(raw, dict) or not isinstance(raw.get("mods"), list):
        return [], []

    mods_out: list[dict[str, Any]] = []
    cars_out: list[dict[str, Any]] = []
    car_idx_by_name: dict[str, int] = {}

    for entry in raw["mods"]:
        if not isinstance(entry, dict):
            continue
        mod_name = str(entry.get("name") or "").strip()
        if not mod_name:
            continue
        version = str(entry.get("version") or "").strip()
        files = entry.get("files") if isinstance(entry.get("files"), list) else []
        raw_cars = entry.get("cars") if isinstance(entry.get("cars"), list) else []
        mod_car_names: list[str] = []

        for car in raw_cars:
            if not isinstance(car, dict):
                continue
            cname = str(car.get("name") or "").strip().lower()
            if not cname or not _CAR_MODEL_RE.match(cname):
                continue
            shown = _clean_shown_name(car.get("shown"), _pretty_model_name(cname))
            mod_car_names.append(cname)
            if cname in car_idx_by_name:
                idx = car_idx_by_name[cname]
                cars_out[idx]["shown"] = shown
                cars_out[idx]["mod_name"] = mod_name
            else:
                car_idx_by_name[cname] = len(cars_out)
                cars_out.append({
                    "name": cname,
                    "shown": shown,
                    "mod_name": mod_name,
                })

        mods_out.append({
            "name": mod_name,
            "version": version,
            "file_count": len(files),
            "car_count": len(mod_car_names),
            "cars": mod_car_names,
        })

    return mods_out, cars_out


def validate_addon_name(raw: str) -> str:
    """Validate optional `--name` (1..15 of `[a-z0-9_]`, matching `vicerpf gta5 addon`)."""
    cleaned = str(raw or "").strip().lower()
    if not cleaned:
        return ""
    if not _ADDON_NAME_RE.match(cleaned):
        raise ValueError("Model ID must be 1–15 characters of lowercase a–z, 0–9, and _")
    return cleaned


def validate_donor(raw: str) -> str:
    donor = str(raw or "").strip().lower()
    if donor not in ALLOWED_DONOR_IDS:
        allowed = ", ".join(sorted(ALLOWED_DONOR_IDS))
        raise ValueError(f"Unsupported donor '{raw}'. Allowed donors: {allowed}")
    return donor


def validate_colour(raw: str) -> str:
    cleaned = str(raw or "").strip().lstrip("#")
    if not cleaned:
        return ""
    if not _COLOUR_RE.match(cleaned):
        raise ValueError("Body colour must be a 6-digit hex RGB value (e.g. E11D48)")
    return cleaned.upper()


def validate_shown_name(raw: str) -> str:
    text = str(raw or "").strip()
    if not text:
        return ""
    if any(ord(ch) < 0x20 or ord(ch) == 0x7F for ch in text):
        raise ValueError("Display name contains invalid control characters")
    if len(text) > 60:
        raise ValueError("Display name must be at most 60 characters")
    return text


def validate_car_selector(raw: str) -> str:
    text = str(raw or "").strip()
    if not text:
        return ""
    if not _CAR_MODEL_RE.match(text):
        raise ValueError("Car model selector may only contain letters, digits, _ and -")
    return text


def validate_mod_name(raw: str) -> str:
    text = str(raw or "").strip()
    if not text or len(text) > 128:
        raise ValueError("Invalid vicerpf mod name")
    if any(ch in text for ch in ("/", "\\", "\x00")) or ".." in text or any(ord(ch) < 0x20 for ch in text):
        raise ValueError("Mod name contains disallowed path or control characters")
    return text


def validate_source_dir(raw_dir: str, game_dir: Path, mods_dir: Path) -> Path:
    """Strictly validate a local GTA V Legacy car folder before passing it to `vicerpf.exe`."""
    text = str(raw_dir or "").strip().strip('"')
    if not text or "\x00" in text or "\n" in text or "\r" in text:
        raise ValueError("Please enter a valid path to a GTA V car folder")
    if text.startswith("-"):
        raise ValueError("Source folder path cannot start with '-'")
    raw_path = Path(text)
    if ".." in raw_path.parts:
        raise ValueError("Path traversal ('..') is not allowed in the GTA V car folder path")
    if not raw_path.is_absolute():
        raise ValueError("GTA V car folder must be an absolute local directory path (e.g. D:\\GTA5-Cars\\mycar)")
    if not raw_path.exists() or not raw_path.is_dir():
        raise ValueError(f"GTA V car folder not found: {raw_path}")
    resolved = raw_path.resolve()

    # Never allow pointing directly at the read-only retail game_dir or runtime mods_dir.
    for forbidden_label, forbidden in (("game folder", game_dir), ("mods folder", mods_dir)):
        try:
            forb_res = forbidden.resolve()
        except OSError:
            continue
        if resolved == forb_res or forb_res in resolved.parents:
            raise ValueError(f"Source car folder must be outside the {forbidden_label}")

    # Confirm the folder actually contains at least one GTA V car / model / metadata file (bounded depth).
    found_asset = False
    for root, dirs, files in os.walk(resolved):
        rel_depth = len(Path(root).relative_to(resolved).parts)
        if rel_depth >= 5:
            dirs[:] = []
        for fname in files:
            if Path(fname).suffix.lower() in _GTA5_SOURCE_EXTS:
                found_asset = True
                break
        if found_asset:
            break
    if not found_asset:
        raise ValueError("Folder does not contain any GTA V car files (.yft, .ytd, .meta, .rpf, or .oiv)")

    return resolved


def _parse_cli_output(stdout: str, stderr: str) -> dict[str, Any]:
    """Parse optional newline-delimited JSON summaries emitted by `vicerpf --json`."""
    json_objs: list[Any] = []
    text_lines: list[str] = []
    for raw in stdout.splitlines():
        line = raw.strip()
        if not line:
            continue
        if line.startswith("{") or line.startswith("["):
            try:
                json_objs.append(json.loads(line))
                continue
            except json.JSONDecodeError:
                pass
        text_lines.append(line)
    err_lines = [ln.strip() for ln in stderr.splitlines() if ln.strip()]
    return {
        "json": json_objs,
        "stdout": "\n".join(text_lines[-40:]),
        "stderr": "\n".join(err_lines[-40:]),
    }


def _cli_error_message(step: str, code: int, parsed: dict[str, Any]) -> str:
    for obj in reversed(parsed.get("json") or []):
        if isinstance(obj, dict) and obj.get("error"):
            return f"vicerpf {step} failed: {obj['error']}"
    detail = parsed.get("stderr") or parsed.get("stdout") or f"exit code {code}"
    first = detail.splitlines()[0].strip()
    return f"vicerpf {step} failed (exit {code}): {first}"


class ViceRpfManager:
    """Manages `vicerpf v0.17.0` true add-on vehicles, slot budget, and replacer status."""

    def __init__(
        self,
        runtime_dir: Path,
        game_dir: Path,
        mods_dir: Path,
        is_runtime_running: Callable[[], bool] | None = None,
        process_probe: Callable[[], list[str]] | None = None,
        runner: Callable[..., subprocess.CompletedProcess[str]] | None = None,
        popen: Callable[..., Any] | None = None,
    ) -> None:
        self.runtime_dir = runtime_dir
        self.game_dir = game_dir
        self.mods_dir = mods_dir
        self._is_runtime_running = is_runtime_running or (lambda: False)
        self._process_probe = process_probe or detect_running_game_processes
        self._runner = runner or subprocess.run
        self._popen = popen or subprocess.Popen
        self._version_cache: tuple[str, int, int, str] | None = None

    @property
    def mods_json_path(self) -> Path:
        return self.mods_dir / "vicerpf" / "mods.json"

    @property
    def rpf_dir(self) -> Path:
        return self.mods_dir / "rpf"

    @property
    def disabled_replacer_dir(self) -> Path:
        return self.mods_dir / "_disabled" / "real-vehicles-replacer"

    def _probe_version(self, exe: Path) -> str:
        try:
            st = exe.stat()
            sig = (str(exe), int(st.st_mtime_ns), int(st.st_size))
        except OSError:
            return ""
        if self._version_cache and self._version_cache[:3] == sig:
            return self._version_cache[3]
        version = ""
        try:
            proc = self._runner(
                [str(exe), "--version"],
                capture_output=True,
                text=True,
                timeout=4.0,
                check=False,
            )
            if proc.returncode == 0:
                version = proc.stdout.strip().splitlines()[0].strip() if proc.stdout.strip() else ""
        except (OSError, subprocess.SubprocessError):
            version = ""
        self._version_cache = (*sig, version)
        return version

    def _scan_replacer_status(self) -> dict[str, Any]:
        """Inspect whether legacy stock-car replacer packs are safely parked OFF in `_disabled/`."""
        parked_files: list[str] = []
        parked_bytes = 0
        if self.disabled_replacer_dir.is_dir():
            for child in sorted(self.disabled_replacer_dir.iterdir(), key=lambda p: p.name.lower()):
                if child.is_file():
                    parked_files.append(child.name)
                    try:
                        parked_bytes += child.stat().st_size
                    except OSError:
                        pass

        active_markers: list[str] = []
        for marker in ("levels.o6meta", "packs.o6meta", "opensix-lite.txt", "addon_vehicles.txt"):
            cand = self.mods_dir / marker
            if cand.is_file():
                active_markers.append(marker)

        parked_off = bool(parked_files) and not active_markers
        stock_vanilla = not active_markers
        if active_markers:
            summary = f"Active replacer files detected in mods/: {', '.join(active_markers)}"
        elif parked_off:
            summary = (
                f"Safely parked OFF in mods/_disabled/real-vehicles-replacer/ "
                f"({len(parked_files)} files · {round(parked_bytes / (1024 ** 3), 2)} GiB) — "
                f"all {VANILLA_VEHICLE_COUNT} stock vehicles stay 100% vanilla"
            )
        else:
            summary = f"Clean install — all {VANILLA_VEHICLE_COUNT} stock vehicles are 100% vanilla"

        return {
            "stock_vanilla": stock_vanilla,
            "parked_off": parked_off,
            "parked_dir": str(self.disabled_replacer_dir),
            "parked_files": parked_files,
            "parked_gib": round(parked_bytes / (1024 ** 3), 2),
            "active_markers": active_markers,
            "summary": summary,
        }

    def _ensure_game_not_running(self) -> None:
        running: list[str] = []
        if self._is_runtime_running():
            running.append("darner")
        for pname in self._process_probe():
            if pname.lower() not in {r.lower() for r in running}:
                running.append(pname)
        if running:
            joined = ", ".join(running)
            raise ValueError(
                f"Game process is currently running ({joined}). Close GTA VI before installing or removing vicerpf add-on vehicles."
            )

    def status(self) -> dict[str, Any]:
        exe = detect_vicerpf_exe(self.runtime_dir)
        version = self._probe_version(exe) if exe else ""
        installed_mods, cars = parse_vicerpf_mods_json(self.mods_json_path)

        rebuilt_rpfs: list[dict[str, Any]] = []
        if self.rpf_dir.is_dir():
            for p in sorted(self.rpf_dir.glob("*.rpf"), key=lambda x: x.name.lower()):
                if p.is_file():
                    try:
                        sz = p.stat().st_size
                    except OSError:
                        sz = 0
                    rebuilt_rpfs.append({
                        "name": p.name,
                        "size_mib": round(sz / (1024 * 1024), 2),
                    })

        slot_count = len(cars)
        slots_remaining = max(0, MAX_ADDON_VEHICLE_SLOTS - slot_count)
        return {
            "ok": True,
            "detected": exe is not None,
            "exe_path": str(exe) if exe else "",
            "version": version or ("vicerpf 0.17.0" if exe else ""),
            "mods_json_path": str(self.mods_json_path),
            "mods_json_exists": self.mods_json_path.is_file(),
            "loader_dll_present": (self.mods_dir / "vicerpf_mods.dll").is_file(),
            "vicehook_dll_present": (self.mods_dir / "ViceHook.dll").is_file(),
            "game_dir": str(self.game_dir),
            "mods_dir": str(self.mods_dir),
            "vanilla_vehicles": VANILLA_VEHICLE_COUNT,
            "pool_limit": MAX_VEHICLE_POOL_SLOTS,
            "pool_used": VANILLA_VEHICLE_COUNT + slot_count,
            "slot_count": slot_count,
            "slot_limit": MAX_ADDON_VEHICLE_SLOTS,
            "slots_remaining": slots_remaining,
            "slots_full": slot_count >= MAX_ADDON_VEHICLE_SLOTS,
            "donors": list(ALLOWED_DONORS),
            "installed_mods": installed_mods,
            "cars": cars,
            "rebuilt_rpfs": rebuilt_rpfs,
            "replacer": self._scan_replacer_status(),
            "game_running": bool(self._is_runtime_running()),
        }

    def install_gta5_addon(
        self,
        source_dir: str,
        donor: str = "banshee",
        name: str = "",
        shown: str = "",
        colour: str = "",
        car: str = "",
    ) -> dict[str, Any]:
        """Convert a GTA V Legacy car folder with `vicerpf gta5 addon` and install it via `vicerpf mod install`."""
        self._ensure_game_not_running()

        exe = detect_vicerpf_exe(self.runtime_dir)
        if exe is None:
            raise ValueError(
                f"vicerpf.exe not found under {self.runtime_dir / 'tools' / 'vicerpf'} — stage vicerpf v0.17.0 first."
            )
        if not self.game_dir.is_dir() or not (self.game_dir / "game_scarlett_master.exe").is_file():
            raise ValueError(f"Retail GTA VI folder invalid or missing game_scarlett_master.exe: {self.game_dir}")

        clean_donor = validate_donor(donor)
        clean_name = validate_addon_name(name)
        clean_shown = validate_shown_name(shown)
        clean_colour = validate_colour(colour)
        clean_car = validate_car_selector(car)
        clean_src = validate_source_dir(source_dir, game_dir=self.game_dir, mods_dir=self.mods_dir)

        _, existing_cars = parse_vicerpf_mods_json(self.mods_json_path)
        if len(existing_cars) >= MAX_ADDON_VEHICLE_SLOTS:
            raise ValueError(
                f"All {MAX_ADDON_VEHICLE_SLOTS} / {MAX_ADDON_VEHICLE_SLOTS} GTA VI add-on vehicle slots are full "
                f"(350 CVehicleModelInfo cap). Uninstall an existing add-on car first."
            )

        self.mods_dir.mkdir(parents=True, exist_ok=True)
        staging_root = self.mods_dir / ".vicerpf_staging"
        staging_root.mkdir(parents=True, exist_ok=True)
        slug = clean_name or re.sub(r"[^a-z0-9_]+", "_", clean_src.name.lower()).strip("_")[:15] or "addon"
        stage_dir = staging_root / f"{slug}_{int(time.time() * 1000)}"

        convert_cmd: list[str] = [
            str(exe),
            "gta5",
            "addon",
            str(clean_src),
            "--to",
            clean_donor,
            "--game",
            str(self.game_dir),
            "--mods",
            str(self.mods_dir),
            "--out",
            str(stage_dir),
            "--json",
        ]
        if clean_name:
            convert_cmd.extend(["--name", clean_name])
        if clean_shown:
            convert_cmd.extend(["--shown", clean_shown])
        if clean_colour:
            convert_cmd.extend(["--colour", clean_colour])
        if clean_car:
            convert_cmd.extend(["--car", clean_car])

        install_cmd: list[str] = [
            str(exe),
            "mod",
            "install",
            str(self.game_dir),
            str(stage_dir),
            "--mods",
            str(self.mods_dir),
            "--json",
        ]

        try:
            conv_proc = self._runner(
                convert_cmd,
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=VICERPF_CLI_TIMEOUT_S,
                check=False,
                cwd=str(exe.parent),
            )
            conv_parsed = _parse_cli_output(conv_proc.stdout or "", conv_proc.stderr or "")
            if conv_proc.returncode != 0:
                raise ValueError(_cli_error_message("gta5 addon", conv_proc.returncode, conv_parsed))

            inst_proc = self._runner(
                install_cmd,
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=VICERPF_CLI_TIMEOUT_S,
                check=False,
                cwd=str(exe.parent),
            )
            inst_parsed = _parse_cli_output(inst_proc.stdout or "", inst_proc.stderr or "")
            if inst_proc.returncode != 0:
                raise ValueError(_cli_error_message("mod install", inst_proc.returncode, inst_parsed))
        finally:
            if stage_dir.exists():
                shutil.rmtree(stage_dir, ignore_errors=True)
            try:
                if staging_root.is_dir() and not any(staging_root.iterdir()):
                    staging_root.rmdir()
            except OSError:
                pass

        return {
            "ok": True,
            "donor": clean_donor,
            "name": clean_name,
            "shown": clean_shown,
            "source_dir": str(clean_src),
            "convert": conv_parsed,
            "install": inst_parsed,
            "status": self.status(),
        }

    def uninstall_mod(self, mod_name: str) -> dict[str, Any]:
        """Remove an installed `vicerpf` mod cleanly and rebuild affected archives in `mods/rpf/`."""
        self._ensure_game_not_running()
        clean_mod = validate_mod_name(mod_name)

        exe = detect_vicerpf_exe(self.runtime_dir)
        if exe is None:
            raise ValueError(f"vicerpf.exe not found under {self.runtime_dir / 'tools' / 'vicerpf'}")
        if not self.game_dir.is_dir() or not (self.game_dir / "game_scarlett_master.exe").is_file():
            raise ValueError(f"Retail GTA VI folder invalid or missing game_scarlett_master.exe: {self.game_dir}")

        installed_mods, _ = parse_vicerpf_mods_json(self.mods_json_path)
        if not any(m["name"] == clean_mod for m in installed_mods):
            raise ValueError(f"vicerpf mod '{clean_mod}' is not installed in {self.mods_json_path.name}")

        cmd = [
            str(exe),
            "mod",
            "uninstall",
            str(self.game_dir),
            clean_mod,
            "--mods",
            str(self.mods_dir),
            "--json",
        ]
        proc = self._runner(
            cmd,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=VICERPF_CLI_TIMEOUT_S,
            check=False,
            cwd=str(exe.parent),
        )
        parsed = _parse_cli_output(proc.stdout or "", proc.stderr or "")
        if proc.returncode != 0:
            raise ValueError(_cli_error_message("mod uninstall", proc.returncode, parsed))
        return {
            "ok": True,
            "mod_name": clean_mod,
            "output": parsed,
            "status": self.status(),
        }

    def launch_gui(self) -> dict[str, Any]:
        """Launch the native `vicerpf.exe` desktop GUI pre-pointed at `<game_dir>` and `<mods_dir>`."""
        exe = detect_vicerpf_exe(self.runtime_dir)
        if exe is None:
            return {
                "ok": False,
                "error": f"vicerpf.exe not found under {self.runtime_dir / 'tools' / 'vicerpf'}",
            }
        if not self.game_dir.is_dir():
            return {"ok": False, "error": f"Retail GTA VI folder not found: {self.game_dir}"}
        self.mods_dir.mkdir(parents=True, exist_ok=True)
        cmd = [str(exe), "gui", str(self.game_dir), "--mods", str(self.mods_dir)]
        self._popen(cmd, cwd=str(exe.parent))
        return {
            "ok": True,
            "exe_path": str(exe),
            "game_dir": str(self.game_dir),
            "mods_dir": str(self.mods_dir),
        }

    def pick_source_folder(self) -> dict[str, Any]:
        """Open a native Windows folder dialog so users can browse to a GTA V Legacy car folder."""
        if os.name != "nt":
            return {"ok": False, "error": "Folder picker requires Windows"}
        ps_script = (
            "Add-Type -AssemblyName System.Windows.Forms; "
            "$dlg = New-Object System.Windows.Forms.FolderBrowserDialog; "
            "$dlg.Description = 'Select a GTA V Legacy Add-On Car folder (.yft / .ytd / .meta)'; "
            "$dlg.ShowNewFolderButton = $false; "
            "$owner = New-Object System.Windows.Forms.Form; "
            "$owner.TopMost = $true; "
            "$res = $dlg.ShowDialog($owner); "
            "$owner.Dispose(); "
            "if ($res -eq [System.Windows.Forms.DialogResult]::OK) { Write-Output $dlg.SelectedPath }"
        )
        try:
            proc = self._runner(
                ["powershell", "-NoProfile", "-STA", "-Command", ps_script],
                capture_output=True,
                text=True,
                timeout=120.0,
                check=False,
            )
            chosen = (proc.stdout or "").strip()
            if proc.returncode == 0 and chosen:
                return {"ok": True, "path": chosen}
            return {"ok": False, "cancelled": True}
        except (OSError, subprocess.SubprocessError) as exc:
            return {"ok": False, "error": f"Folder dialog failed: {exc}"}

    def install_gta5_addon_zip(
        self,
        filename: str,
        payload: bytes,
        donor: str = "banshee",
        name: str = "",
        shown: str = "",
        colour: str = "",
        car: str = "",
    ) -> dict[str, Any]:
        """Safely extract a dragged-and-dropped GTA V Legacy car .zip archive and convert/install it via vicerpf."""
        self._ensure_game_not_running()
        clean_fname = Path(str(filename or "car.zip")).name
        if Path(clean_fname).suffix.lower() not in (".zip", ".oiv"):
            raise ValueError("Drop a GTA V Legacy car .zip or .oiv archive, or pick a local folder")
        if not payload or len(payload) > MAX_ADDON_ZIP_BYTES:
            raise ValueError(f"Archive size must be between 1 byte and {MAX_ADDON_ZIP_BYTES // (1024 * 1024)} MiB")

        # Validate early before extracting anything to disk.
        validate_donor(donor)
        validate_addon_name(name)
        validate_shown_name(shown)
        validate_colour(colour)
        validate_car_selector(car)

        import io

        if not zipfile.is_zipfile(io.BytesIO(payload)):
            raise ValueError(f"'{clean_fname}' is not a valid zip-formatted archive")

        # Extract outside mods_dir (in runtime_dir/.vicerpf_uploads) so validate_source_dir accepts it safely.
        upload_root = self.runtime_dir / ".vicerpf_uploads"
        upload_root.mkdir(parents=True, exist_ok=True)
        slug = re.sub(r"[^a-z0-9_]+", "_", Path(clean_fname).stem.lower()).strip("_")[:24] or "carzip"
        extract_dir = (upload_root / f"{slug}_{int(time.time() * 1000)}").resolve()
        extract_dir.mkdir(parents=True, exist_ok=True)

        try:
            total_unpacked = 0
            with zipfile.ZipFile(io.BytesIO(payload)) as zf:
                infos = zf.infolist()
                if len(infos) > 4096:
                    raise ValueError("Archive contains too many entries (>4096)")
                for info in infos:
                    if info.is_dir():
                        continue
                    # Reject symlinks (POSIX mode 0o120000 in external_attr >> 16)
                    unix_mode = (info.external_attr >> 16) & 0o170000
                    if unix_mode == 0o120000:
                        raise ValueError(f"Symlink entry rejected in archive: {info.filename}")
                    rel = Path(info.filename.replace("\\", "/"))
                    if rel.is_absolute() or ".." in rel.parts or any(p.endswith(":") for p in rel.parts):
                        raise ValueError(f"Unsafe zip path rejected: {info.filename}")
                    dest = (extract_dir / rel).resolve()
                    try:
                        dest.relative_to(extract_dir)
                    except ValueError as exc:
                        raise ValueError(f"Zip-slip escape rejected: {info.filename}") from exc
                    total_unpacked += info.file_size
                    if total_unpacked > MAX_ADDON_UNZIPPED_BYTES:
                        raise ValueError("Unpacked archive exceeds 512 MiB safety limit")
                    dest.parent.mkdir(parents=True, exist_ok=True)
                    with zf.open(info, "r") as src_f, dest.open("wb") as dst_f:
                        shutil.copyfileobj(src_f, dst_f, 1024 * 256)

            # If archive wrapped everything inside a single top-level directory, step into it.
            children = [p for p in extract_dir.iterdir() if p.name != "__MACOSX"]
            target_dir = children[0] if len(children) == 1 and children[0].is_dir() else extract_dir
            return self.install_gta5_addon(
                source_dir=str(target_dir),
                donor=donor,
                name=name,
                shown=shown,
                colour=colour,
                car=car,
            )
        finally:
            if extract_dir.exists():
                shutil.rmtree(extract_dir, ignore_errors=True)
            try:
                if upload_root.is_dir() and not any(upload_root.iterdir()):
                    upload_root.rmdir()
            except OSError:
                pass
