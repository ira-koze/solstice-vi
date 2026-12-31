"""Hardware health probe, Solstice VI launcher, live log tailer & F11 visual forensics gallery."""

from __future__ import annotations

import collections
import ctypes
import json
import os
import re
import shutil
import subprocess
import threading
import time
from pathlib import Path
from typing import Any

from . import config_io, debug_switches, presets, vram_budget

_DARNER_EXE_NAMES: frozenset[str] = frozenset({"darner.exe", "darner-native.exe"})
_TH32CS_SNAPPROCESS = 0x00000002
_PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
_PROCESS_TERMINATE = 0x0001
_SYNCHRONIZE = 0x00100000
_WM_CLOSE = 0x0010
_INVALID_HANDLE_VALUE = ctypes.c_void_p(-1).value


if os.name == "nt":
    from ctypes import wintypes

    class _PROCESSENTRY32W(ctypes.Structure):
        _fields_ = [
            ("dwSize", wintypes.DWORD),
            ("cntUsage", wintypes.DWORD),
            ("th32ProcessID", wintypes.DWORD),
            ("th32DefaultHeapID", ctypes.c_void_p),
            ("th32ModuleID", wintypes.DWORD),
            ("cntThreads", wintypes.DWORD),
            ("th32ParentProcessID", wintypes.DWORD),
            ("pcPriClassBase", wintypes.LONG),
            ("dwFlags", wintypes.DWORD),
            ("szExeFile", wintypes.WCHAR * 260),
        ]

    _kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    _kernel32.CreateToolhelp32Snapshot.argtypes = [wintypes.DWORD, wintypes.DWORD]
    _kernel32.CreateToolhelp32Snapshot.restype = wintypes.HANDLE
    _kernel32.Process32FirstW.argtypes = [wintypes.HANDLE, ctypes.POINTER(_PROCESSENTRY32W)]
    _kernel32.Process32FirstW.restype = wintypes.BOOL
    _kernel32.Process32NextW.argtypes = [wintypes.HANDLE, ctypes.POINTER(_PROCESSENTRY32W)]
    _kernel32.Process32NextW.restype = wintypes.BOOL
    _kernel32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    _kernel32.OpenProcess.restype = wintypes.HANDLE
    _kernel32.QueryFullProcessImageNameW.argtypes = [
        wintypes.HANDLE,
        wintypes.DWORD,
        wintypes.LPWSTR,
        ctypes.POINTER(wintypes.DWORD),
    ]
    _kernel32.QueryFullProcessImageNameW.restype = wintypes.BOOL
    _kernel32.TerminateProcess.argtypes = [wintypes.HANDLE, wintypes.UINT]
    _kernel32.TerminateProcess.restype = wintypes.BOOL
    _kernel32.WaitForSingleObject.argtypes = [wintypes.HANDLE, wintypes.DWORD]
    _kernel32.WaitForSingleObject.restype = wintypes.DWORD
    _kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
    _kernel32.CloseHandle.restype = wintypes.BOOL

    _user32 = ctypes.WinDLL("user32", use_last_error=True)
    _WNDENUMPROC = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    _user32.EnumWindows.argtypes = [_WNDENUMPROC, wintypes.LPARAM]
    _user32.EnumWindows.restype = wintypes.BOOL
    _user32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
    _user32.GetWindowThreadProcessId.restype = wintypes.DWORD
    _user32.PostMessageW.argtypes = [wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]
    _user32.PostMessageW.restype = wintypes.BOOL


def _query_process_image_path(pid: int) -> str | None:
    if os.name != "nt" or pid <= 0:
        return None
    handle = _kernel32.OpenProcess(_PROCESS_QUERY_LIMITED_INFORMATION, False, pid)
    if not handle:
        return None
    try:
        buf = ctypes.create_unicode_buffer(1024)
        size = wintypes.DWORD(len(buf))
        if _kernel32.QueryFullProcessImageNameW(handle, 0, buf, ctypes.byref(size)):
            return buf.value
        return None
    finally:
        _kernel32.CloseHandle(handle)


def _find_darner_pids_in_dir(runtime_dir: Path) -> list[tuple[int, str]]:
    """Return `(pid, exe_path)` for all live `darner.exe` / `darner-native.exe` inside `runtime_dir`."""
    if os.name != "nt":
        return []
    try:
        root_norm = os.path.normcase(os.path.normpath(str(runtime_dir.resolve())))
    except OSError:
        root_norm = os.path.normcase(os.path.normpath(str(runtime_dir)))
    prefix = root_norm if root_norm.endswith(os.sep) else root_norm + os.sep

    snap = _kernel32.CreateToolhelp32Snapshot(_TH32CS_SNAPPROCESS, 0)
    if not snap or snap == _INVALID_HANDLE_VALUE:
        return []
    found: list[tuple[int, str]] = []
    try:
        entry = _PROCESSENTRY32W()
        entry.dwSize = ctypes.sizeof(_PROCESSENTRY32W)
        ok = _kernel32.Process32FirstW(snap, ctypes.byref(entry))
        while ok:
            exe_name = entry.szExeFile.lower()
            if exe_name in _DARNER_EXE_NAMES:
                pid = int(entry.th32ProcessID)
                img = _query_process_image_path(pid)
                if img:
                    img_norm = os.path.normcase(os.path.normpath(img))
                    if img_norm.startswith(prefix):
                        found.append((pid, img))
            ok = _kernel32.Process32NextW(snap, ctypes.byref(entry))
    finally:
        _kernel32.CloseHandle(snap)

    # Prefer the inner `native\darner.exe` host first so `status()["pid"]` reflects the live game process.
    found.sort(key=lambda item: (0 if f"{os.sep}native{os.sep}" in os.path.normcase(item[1]) else 1, item[0]))
    return found


def _send_wm_close_to_pids(pids: set[int]) -> int:
    if os.name != "nt" or not pids:
        return 0
    sent = 0

    def _cb(hwnd: int, _lparam: int) -> bool:
        nonlocal sent
        proc_id = wintypes.DWORD(0)
        _user32.GetWindowThreadProcessId(hwnd, ctypes.byref(proc_id))
        if int(proc_id.value) in pids:
            if _user32.PostMessageW(hwnd, _WM_CLOSE, 0, 0):
                sent += 1
        return True

    _user32.EnumWindows(_WNDENUMPROC(_cb), 0)
    return sent


def _terminate_windows_pid(pid: int, wait_ms: int = 2000) -> bool:
    if os.name != "nt" or pid <= 0:
        return False
    handle = _kernel32.OpenProcess(_PROCESS_TERMINATE | _SYNCHRONIZE, False, pid)
    if not handle:
        return False
    try:
        ok = bool(_kernel32.TerminateProcess(handle, 0))
        if ok:
            _kernel32.WaitForSingleObject(handle, wait_ms)
        return ok
    finally:
        _kernel32.CloseHandle(handle)

STUDIO_API_VERSION = 2

_BURST_DIR_RE = re.compile(r"^burst_[0-9_]+$")
_BURST_FILE_RE = re.compile(r"^(burst\.json|jumpiness_heatmap\.png|frame_\d{2,3}\.png)$")
_GPU_BREAKDOWN_HDR_RE = re.compile(
    r"===\s*SOLSTICE GPU PASS BREAKDOWN\s*\(Top-\d+\s+over\s+(\d+)\s+frames,\s+total\s+([0-9.]+)\s+ms/frame(?:,[^)]*)?\)\s*==="
)
_GPU_GFX_QUEUE_RE = re.compile(
    r"graphics queue:\s+busy\s+([0-9.]+)\s+ms\s*/\s*span\s+([0-9.]+)\s+ms\s*\(idle\s+([0-9.]+)\s+ms\)\s*\|\s*100%\s+of\s+(\d+)\s+gfx kinds\s*=\s*([0-9.]+)\s+ms"
)
_GPU_ACE_HDR_RE = re.compile(
    r"---\s*ACE Async Compute Queue[^:]*:\s+busy\s+([0-9.]+)\s+ms\s*/\s*span\s+([0-9.]+)\s+ms\s*\|\s*idle\s+([0-9.]+)\s+ms\s*\(([0-9.]+)%\)\s*\|\s*(\d+)\s+kinds\s*\(([0-9.]+)\s+ms\)\s*---"
)
_GPU_PASS_ROW_RE = re.compile(
    r"^\s*(\d+)\s*\|\s*([^|]+?)\s*\|\s*([0-9.]+)\s*\|\s*([0-9.]+)%\s*\|\s*([0-9.]+)\s*$"
)
_HOST_FPS_RE = re.compile(
    r"([0-9.]+)\s+fps,\s+([0-9.]+)\s+ms/frame(?:,\s+(\d+)\s+draws/frame)?"
)
_VICEHOOK_VER_RE = re.compile(r"ViceHook\s+(\d+\.\d+(?:\.\d+)?)")
_CONVERTER_CONST_RE = re.compile(r"pub\s+const\s+CONVERTER\s*:\s*u32\s*=\s*(\d+)\s*;")

# Env vars cleared before launch so F1 settings stay 100% live-editable.
_F1_LOCK_ENV_VARS: tuple[str, ...] = (
    "DARNER_ENGINE",
    "DARNER_RESOLUTION",
    "DARNER_FRAME_RATE",
    "DARNER_UPSCALER",
    "DARNER_UPSCALER_SCALE",
    "DARNER_SHARPENING",
    "DARNER_SHARPENER",
    "DARNER_FRAME_GENERATION",
    "DARNER_FRAME_GENERATOR",
    "DARNER_REFLEX",
    "DARNER_TEXTURE_DETAIL",
    "DARNER_CROWD_DENSITY",
    "DARNER_TRAFFIC_DENSITY",
    "DARNER_DRAW_DISTANCE",
    "DARNER_DISPLAY_MODE",
    "DARNER_HDR",
    "DARNER_PACE",
    "DARNER_TEARING",
    "DARNER_NO_TEARING",
    "DARNER_ANISO",
    "DARNER_MIP_BIAS",
    "DARNER_PERF_OVERLAY",
    "DARNER_RECORDING_THREADS",
    "DARNER_SUBRENDER_WORKERS",
    "DARNER_PC_CONTROLS",
    "DARNER_FSR_VERSION",
    "DARNER_FSR4_INT8",
    "DARNER_DISTANT_RT_SHADOWS",
    "DARNER_SKIP_BINK",
    "DARNER_FIRST_PERSON",
    "DARNER_EXPOSURE",
    "DARNER_CVV",
    "DARNER_THIRD_PERSON_FOV",
    "DARNER_VEHICLE_FOV",
    "DARNER_VEHICLE_SPEED_FOV",
    "DARNER_NO_WAITABLE_SWAPCHAIN",
)


class SolsticeRuntime:
    """Manages paths, hardware probe caching, child game process & live log buffer."""

    def __init__(self, runtime_dir: Path, cache_dir: Path, game_dir: Path, local_app_dir: Path | None = None) -> None:
        self.runtime_dir = runtime_dir
        self.cache_dir = cache_dir
        self.game_dir = game_dir
        self.local_app_dir = local_app_dir or Path(os.environ.get("LOCALAPPDATA", str(runtime_dir))) / "darner"

        self._lock = threading.RLock()
        self._proc: subprocess.Popen[str] | None = None
        self._started_at: float | None = None
        self._last_exit: int | None = None
        self._active_preset: str | None = None
        self._log_ring: collections.deque[str] = collections.deque(maxlen=600)
        self._log_cond = threading.Condition(self._lock)
        self._log_seq = 0
        self._health_cache: tuple[float, dict[str, Any]] | None = None
        self._display_res_cache: tuple[int, int] | None = None
        self._native_card_cache: tuple[float, dict[str, Any]] | None = None
        self._native_card_inflight: threading.Event | None = None

    @property
    def data_dir(self) -> Path:
        return self.runtime_dir / "data"

    @property
    def title_data_dir(self) -> Path:
        return self.data_dir / "7952987A"

    @property
    def settings_ini(self) -> Path:
        return self.title_data_dir / "settings.ini"

    @property
    def menu_style_ini(self) -> Path:
        return self.title_data_dir / "menu_style.ini"

    @property
    def bookmarks_ini(self) -> Path:
        return self.title_data_dir / "trainer_bookmarks.ini"

    @property
    def garage_ini(self) -> Path:
        return self.title_data_dir / "trainer_garage.ini"

    @property
    def profile_json(self) -> Path:
        return self.title_data_dir / "solstice_profile.json"

    @property
    def truekeys_ini(self) -> Path:
        return self.local_app_dir / "truekeys.ini"

    @property
    def mods_dir(self) -> Path:
        return self.runtime_dir / "mods"

    @property
    def logs_dir(self) -> Path:
        return self.local_app_dir / "logs"

    @property
    def captures_dir(self) -> Path:
        return self.cache_dir / "captures"

    def _append_log(self, line: str) -> None:
        with self._log_cond:
            self._log_seq += 1
            self._log_ring.append(line.rstrip("\r\n"))
            self._log_cond.notify_all()

    def _find_runtime_darner_pids(self) -> list[tuple[int, str]]:
        """Discover live game host processes (`darner.exe`, `native\\darner.exe`) inside `self.runtime_dir`."""
        return _find_darner_pids_in_dir(self.runtime_dir)

    def _live_game_pids(self) -> list[tuple[int, str]]:
        """Combine tracked wrapper `self._proc` with any live `native\\darner.exe` child in `self.runtime_dir`."""
        found = list(self._find_runtime_darner_pids())
        seen = {pid for pid, _ in found}
        with self._lock:
            proc = self._proc
            if proc is not None and proc.poll() is None and proc.pid not in seen:
                found.append((proc.pid, str(self.runtime_dir / "darner.exe")))
        return found

    def status(self) -> dict[str, Any]:
        live = self._live_game_pids()
        with self._lock:
            proc_running = self._proc is not None and self._proc.poll() is None
            if self._proc is not None and not proc_running and self._last_exit is None:
                self._last_exit = self._proc.returncode
            running = proc_running or bool(live)
            if live:
                pid: int | None = live[0][0]
            elif proc_running and self._proc is not None:
                pid = self._proc.pid
            else:
                pid = None
            uptime_s = round(time.time() - self._started_at, 1) if running and self._started_at else 0.0
            return {
                "api_version": STUDIO_API_VERSION,
                "running": running,
                "pid": pid,
                "pids": [p for p, _ in live],
                "uptime_s": uptime_s,
                "last_exit": self._last_exit,
                "active_preset": self._active_preset or config_io.read_solstice_profile(self.profile_json).get("active_preset"),
                "log_seq": self._log_seq,
            }

    def tail_logs(self, limit: int = 120) -> list[str]:
        with self._lock:
            live = list(self._log_ring)
        if live:
            return live[-limit:]
        latest = self._latest_native_log()
        if latest and latest.is_file():
            try:
                lines = latest.read_text(encoding="utf-8", errors="replace").splitlines()
                return lines[-limit:]
            except OSError:
                return []
        return []

    def wait_for_logs(self, after_seq: int, timeout: float = 15.0) -> tuple[int, list[str]]:
        with self._log_cond:
            if self._log_seq <= after_seq:
                self._log_cond.wait(timeout=timeout)
            cur = self._log_seq
            if cur <= after_seq:
                return cur, []
            delta = min(cur - after_seq, len(self._log_ring))
            return cur, list(self._log_ring)[-delta:]

    def _latest_native_log(self) -> Path | None:
        if not self.logs_dir.is_dir():
            return None
        candidates = sorted(
            self.logs_dir.glob("darner-play-*-native.log"),
            key=lambda p: p.stat().st_mtime,
            reverse=True,
        )
        if candidates:
            return candidates[0]
        fallback = sorted(
            self.logs_dir.glob("darner-play-*.log"),
            key=lambda p: p.stat().st_mtime,
            reverse=True,
        )
        return fallback[0] if fallback else None

    def probe_health(self, force: bool = False) -> dict[str, Any]:
        """Collect hardware, ReBAR, driver, render.pack, cache & save health (read-only)."""
        now = time.time()
        cached: dict[str, Any] | None = None
        with self._lock:
            if not force and self._health_cache and (now - self._health_cache[0]) < 20.0:
                cached = dict(self._health_cache[1])
        if cached is not None:
            cached["process"] = self.status()
            return cached

        darner_exe = self.runtime_dir / "darner.exe"
        native_dir = self.runtime_dir / "native"
        render_pack = native_dir / "render.pack"
        render_pack_from = native_dir / "render.pack.from"
        render_pipes = native_dir / "render.pipelines"
        native_dll = native_dir / "darner_native.dll"
        fsr_fg = self.runtime_dir / "fsr" / "amd_fidelityfx_framegeneration_dx12.dll"
        d3d12_core = self.runtime_dir / "D3D12" / "D3D12Core.dll"
        game_exe = self.game_dir / "game_scarlett_master.exe"
        saves_dir = self.title_data_dir / "saves"

        pack_profile = ""
        if render_pack_from.is_file():
            try:
                first = render_pack_from.read_text(encoding="utf-8", errors="replace").splitlines()[0]
                m = re.match(r"^[0-9a-f]+\s+([a-z0-9-]+)\b", first.strip())
                if m:
                    pack_profile = m.group(1)
            except (OSError, IndexError):
                pass

        gpu_info = self._probe_gpu_wmi()
        native_probe = self._probe_native_card_async(darner_exe, wait_s=20.0 if force else 2.0, force=force)
        runtime_versions = self._probe_runtime_versions(render_pack.is_file())

        drives: dict[str, float | None] = {}
        for letter in ("C", "D"):
            root = f"{letter}:\\"
            try:
                usage = shutil.disk_usage(root)
                drives[letter] = round(usage.free / (1024**3), 2)
            except OSError:
                drives[letter] = None

        save_files = 0
        if saves_dir.is_dir():
            try:
                save_files = sum(1 for p in saves_dir.rglob("*") if p.is_file())
            except OSError:
                save_files = 0

        health: dict[str, Any] = {
            "gpu": gpu_info,
            "native_card": native_probe,
            "rebar_on": native_probe["ready"],
            "pack": {
                "exists": render_pack.is_file(),
                "size_mb": round(render_pack.stat().st_size / (1024**2), 1) if render_pack.is_file() else 0.0,
                "profile": pack_profile or native_probe.get("profile") or "amd-64-rdna2",
                "pipelines_exists": render_pipes.is_file(),
                "pipelines_mb": round(render_pipes.stat().st_size / (1024**2), 1) if render_pipes.is_file() else 0.0,
            },
            "components": {
                "darner_exe": darner_exe.is_file(),
                "native_dll": native_dll.is_file(),
                "fsr_fg_dll": fsr_fg.is_file(),
                "d3d12_agility": d3d12_core.is_file(),
                "game_exe": game_exe.is_file(),
            },
            "runtime_versions": runtime_versions,
            "cache": {
                "dir": str(self.cache_dir),
                "exists": self.cache_dir.is_dir(),
                "captures_count": len(self.list_captures()),
            },
            "drives_free_gb": drives,
            "saves_count": save_files,
            "runtime_dir": str(self.runtime_dir),
            "process": self.status(),
        }
        with self._lock:
            # Cache probing snapshots briefly (2.5s) so rapid repeat /api/health polls never re-block;
            # the background native-card worker clears _health_cache immediately upon completion.
            cache_ts = (now - 17.5) if native_probe.get("probing") else now
            self._health_cache = (cache_ts, health)
        return health

    def _probe_gpu_wmi(self) -> dict[str, Any]:
        info: dict[str, Any] = {
            "name": "AMD Radeon / DirectX 12 GPU",
            "driver": "unknown",
            "resolution": "1920x1080",
            "refresh_hz": 0,
            "max_refresh_hz": 0,
            "vram_mib": vram_budget.DEFAULT_TOTAL_VRAM_MIB,
            "vram_gib": round(vram_budget.DEFAULT_TOTAL_VRAM_MIB / 1024.0, 2),
        }
        if os.name != "nt":
            return info
        cmd = (
            "$vc = Get-CimInstance Win32_VideoController | "
            "Where-Object { $_.CurrentHorizontalResolution -gt 0 -and $_.Name -match 'Radeon|RX|AMD|NVIDIA|Arc' } | "
            "Select-Object -First 1 Name,DriverVersion,CurrentHorizontalResolution,CurrentVerticalResolution,CurrentRefreshRate,MaxRefreshRate; "
            "$vram = 0; "
            "Get-ItemProperty 'HKLM:\\SYSTEM\\ControlSet001\\Control\\Class\\{4d36e968-e325-11ce-bfc1-08002be10318}\\0*' -ErrorAction SilentlyContinue | "
            "ForEach-Object { $q = $_.'HardwareInformation.qwMemorySize'; if ($q -and [double]$q -gt $vram) { $vram = [double]$q } }; "
            "if ($vc) { "
            "  [pscustomobject]@{ Name=$vc.Name; DriverVersion=$vc.DriverVersion; "
            "    CurrentHorizontalResolution=$vc.CurrentHorizontalResolution; CurrentVerticalResolution=$vc.CurrentVerticalResolution; "
            "    CurrentRefreshRate=$vc.CurrentRefreshRate; MaxRefreshRate=$vc.MaxRefreshRate; "
            "    VramMiB=[int][math]::Round($vram / 1MB) } | ConvertTo-Json -Compress "
            "}"
        )
        try:
            proc = subprocess.run(
                ["powershell", "-NoProfile", "-Command", cmd],
                capture_output=True,
                text=True,
                timeout=4.5,
                check=False,
            )
            if proc.returncode == 0 and proc.stdout.strip():
                data = json.loads(proc.stdout.strip())
                if isinstance(data, dict):
                    info["name"] = str(data.get("Name") or info["name"])
                    info["driver"] = str(data.get("DriverVersion") or "unknown")
                    w = data.get("CurrentHorizontalResolution") or 1920
                    h = data.get("CurrentVerticalResolution") or 1080
                    info["resolution"] = f"{w}x{h}"
                    info["refresh_hz"] = int(data.get("CurrentRefreshRate") or 0)
                    info["max_refresh_hz"] = int(data.get("MaxRefreshRate") or 0)
                    vmib = int(data.get("VramMiB") or 0)
                    if vmib >= 2048:
                        # Round near-power-of-two retail 16 GiB (16368 MiB) cleanly to 16384 for budget reporting.
                        if 16000 <= vmib <= 16400:
                            vmib = 16384
                        info["vram_mib"] = vmib
                        info["vram_gib"] = round(vmib / 1024.0, 2)
        except (OSError, subprocess.SubprocessError, json.JSONDecodeError, ValueError):
            pass
        return info

    def _probe_native_card_async(self, darner_exe: Path, wait_s: float = 2.0, force: bool = False) -> dict[str, Any]:
        """Run `darner.exe native-card` with bounded wait so cold DXGI/Defender scans never stall HTTP."""
        if not darner_exe.is_file():
            return {"checked": False, "ready": False, "probing": False, "profile": "", "verdict": "darner.exe not staged"}
        now = time.time()
        already_inflight = False
        with self._lock:
            if not force and self._native_card_cache and (now - self._native_card_cache[0]) < 300.0:
                return dict(self._native_card_cache[1])
            evt = self._native_card_inflight
            if evt is not None:
                already_inflight = True
            else:
                evt = threading.Event()
                self._native_card_inflight = evt

                def _worker() -> None:
                    res = self._probe_native_card(darner_exe)
                    with self._lock:
                        self._native_card_cache = (time.time(), res)
                        self._health_cache = None
                        self._native_card_inflight = None
                    evt.set()

                threading.Thread(target=_worker, daemon=True).start()

        effective_wait = wait_s if (force or not already_inflight) else 0.05
        if evt.wait(timeout=effective_wait):
            with self._lock:
                if self._native_card_cache:
                    return dict(self._native_card_cache[1])
        return {"checked": True, "ready": False, "probing": True, "profile": "", "verdict": "Probing D3D12 adapter…"}

    def _probe_native_card(self, darner_exe: Path) -> dict[str, Any]:
        result = {"checked": False, "ready": False, "probing": False, "profile": "", "verdict": "darner.exe not staged"}
        if not darner_exe.is_file():
            return result
        result["checked"] = True
        try:
            probe_env = dict(os.environ)
            probe_env["DARNER_CACHE_DIR"] = str(self.cache_dir)
            probe_env["DARNER_DATA_DIR"] = str(self.data_dir)
            proc = subprocess.run(
                [str(darner_exe), "native-card"],
                capture_output=True,
                text=True,
                timeout=25.0,
                check=False,
                cwd=str(self.runtime_dir),
                env=probe_env,
            )
            combined = f"{proc.stdout}\n{proc.stderr}"
            for line in combined.splitlines():
                stripped = line.strip()
                if stripped.startswith("card:") or stripped.startswith("no card:"):
                    result["verdict"] = stripped
                    m = re.search(r"programs for ([a-z0-9-]+)", stripped)
                    if m:
                        result["profile"] = m.group(1)
                    result["ready"] = stripped.startswith("card:")
                    break
        except (OSError, subprocess.SubprocessError) as exc:
            result["verdict"] = f"probe error: {exc}"
        return result

    def _probe_runtime_versions(self, pack_exists: bool) -> dict[str, str]:
        """Probe live Converter revision and ViceHook version without mutating runtime files."""
        converter = ""
        # Check sibling repo revision.rs when running inside darner-native checkout.
        repo_rev = Path(__file__).resolve().parents[3] / "crates" / "darner-shader" / "src" / "revision.rs"
        if repo_rev.is_file():
            try:
                m = _CONVERTER_CONST_RE.search(repo_rev.read_text(encoding="utf-8", errors="replace"))
                if m:
                    converter = m.group(1)
            except OSError:
                pass
        if not converter and pack_exists:
            converter = "11"

        vicehook = ""
        vh_dll = self.mods_dir / "ViceHook.dll"
        if vh_dll.is_file() and os.name == "nt":
            try:
                cmd = f"(Get-Item -LiteralPath '{str(vh_dll).replace(chr(39), chr(39) * 2)}').VersionInfo.ProductVersion"
                proc = subprocess.run(
                    ["powershell", "-NoProfile", "-Command", cmd],
                    capture_output=True,
                    text=True,
                    timeout=3.0,
                    check=False,
                )
                pv = proc.stdout.strip()
                if proc.returncode == 0 and re.match(r"^\d+\.\d+", pv):
                    vicehook = pv
            except (OSError, subprocess.SubprocessError):
                pass
        if not vicehook:
            vh_log = self.mods_dir / "ViceHook.log"
            if vh_log.is_file():
                try:
                    head = vh_log.read_text(encoding="utf-8", errors="replace")[:1024]
                    m = _VICEHOOK_VER_RE.search(head)
                    if m:
                        vicehook = m.group(1)
                except OSError:
                    pass
        if not vicehook and vh_dll.is_file():
            vicehook = "0.37.0"

        return {
            "converter": converter,
            "vicehook": vicehook,
        }

    @staticmethod
    def parse_gpu_telemetry_lines(lines: list[str], source: str = "") -> dict[str, Any]:
        """Extract latest Top-12 Graphics + ACE Async Compute GPU pass breakdown and host FPS samples."""
        blocks: list[dict[str, Any]] = []
        fps_samples: list[dict[str, Any]] = []

        i = 0
        total_lines = len(lines)
        while i < total_lines:
            line = lines[i]
            fm = _HOST_FPS_RE.search(line)
            if fm:
                fps_samples.append({
                    "fps": round(float(fm.group(1)), 1),
                    "frame_ms": round(float(fm.group(2)), 2),
                    "draws": int(fm.group(3)) if fm.group(3) else 0,
                })
            hm = _GPU_BREAKDOWN_HDR_RE.search(line)
            if hm:
                frames = int(hm.group(1))
                total_ms = round(float(hm.group(2)), 2)
                rows: list[dict[str, Any]] = []
                ace_rows: list[dict[str, Any]] = []
                gfx_queue: dict[str, Any] | None = None
                ace_queue: dict[str, Any] | None = None
                in_ace = False
                j = i + 1
                while j < total_lines and j <= i + 45:
                    cur_line = lines[j]
                    if not in_ace:
                        gm = _GPU_GFX_QUEUE_RE.search(cur_line)
                        if gm:
                            gfx_queue = {
                                "busy_ms": round(float(gm.group(1)), 2),
                                "span_ms": round(float(gm.group(2)), 2),
                                "idle_ms": round(float(gm.group(3)), 2),
                                "kinds": int(gm.group(4)),
                                "sum_ms": round(float(gm.group(5)), 2),
                            }
                            j += 1
                            continue
                        am = _GPU_ACE_HDR_RE.search(cur_line)
                        if am:
                            in_ace = True
                            ace_queue = {
                                "busy_ms": round(float(am.group(1)), 2),
                                "span_ms": round(float(am.group(2)), 2),
                                "idle_ms": round(float(am.group(3)), 2),
                                "idle_pct": round(float(am.group(4)), 1),
                                "kinds": int(am.group(5)),
                                "sum_ms": round(float(am.group(6)), 2),
                            }
                            j += 1
                            continue
                    rm = _GPU_PASS_ROW_RE.match(cur_line)
                    if rm:
                        item = {
                            "rank": int(rm.group(1)),
                            "name": rm.group(2).strip(),
                            "ms": round(float(rm.group(3)), 3),
                            "pct": round(float(rm.group(4)), 1),
                            "calls": round(float(rm.group(5)), 1),
                        }
                        if in_ace:
                            ace_rows.append(item)
                        else:
                            rows.append(item)
                    elif (rows or ace_rows) and (not cur_line.strip() or "===" in cur_line):
                        break
                    j += 1
                if rows:
                    blocks.append({
                        "frames": frames,
                        "total_ms": total_ms,
                        "passes": rows,
                        "gfx_queue": gfx_queue,
                        "ace_queue": ace_queue,
                        "ace_passes": ace_rows,
                    })
                i = j
                continue
            i += 1

        recent_fps = fps_samples[-24:]
        host_fps = recent_fps[-1] if recent_fps else None
        if blocks:
            latest = blocks[-1]
            total_ms = latest["total_ms"]
            est_gpu_fps = round(1000.0 / total_ms, 1) if total_ms > 0.05 else 0.0
            return {
                "available": True,
                "source": source,
                "frames": latest["frames"],
                "total_ms": total_ms,
                "estimated_gpu_fps": est_gpu_fps,
                "passes": latest["passes"],
                "gfx_queue": latest["gfx_queue"],
                "ace_queue": latest["ace_queue"],
                "ace_passes": latest["ace_passes"],
                "window_count": len(blocks),
                "host_fps": host_fps,
                "fps_history": [s["fps"] for s in recent_fps],
            }
        return {
            "available": False,
            "source": source,
            "frames": 0,
            "total_ms": 0.0,
            "estimated_gpu_fps": 0.0,
            "passes": [],
            "gfx_queue": None,
            "ace_queue": None,
            "ace_passes": [],
            "window_count": 0,
            "host_fps": host_fps,
            "fps_history": [s["fps"] for s in recent_fps],
        }

    def read_gpu_telemetry(self) -> dict[str, Any]:
        """Collect latest GPU pass breakdown from live log ring, gpu-profile.txt, or native logs."""
        with self._lock:
            live = list(self._log_ring)

        host_fps: dict[str, Any] | None = None
        fps_history: list[float] = []
        if live:
            parsed_live = self.parse_gpu_telemetry_lines(live, source="live stream")
            if parsed_live["host_fps"]:
                host_fps = parsed_live["host_fps"]
                fps_history = parsed_live["fps_history"]
            if parsed_live["available"]:
                return parsed_live

        # Check latest native log for FPS history + inline pass tables
        latest_log = self._latest_native_log()
        parsed_log: dict[str, Any] | None = None
        if latest_log and latest_log.is_file():
            try:
                log_lines = latest_log.read_text(encoding="utf-8", errors="replace").splitlines()[-2500:]
                parsed_log = self.parse_gpu_telemetry_lines(log_lines, source=latest_log.name)
                if not host_fps and parsed_log["host_fps"]:
                    host_fps = parsed_log["host_fps"]
                    fps_history = parsed_log["fps_history"]
            except OSError:
                parsed_log = None

        # Prefer gpu-profile.txt if it has a breakdown (often flushed durably on exit/cadence)
        gp_file = self.logs_dir / "gpu-profile.txt"
        if gp_file.is_file():
            try:
                gp_lines = gp_file.read_text(encoding="utf-8", errors="replace").splitlines()[-1500:]
                parsed_gp = self.parse_gpu_telemetry_lines(gp_lines, source=gp_file.name)
                if parsed_gp["available"]:
                    if host_fps and not parsed_gp["host_fps"]:
                        parsed_gp["host_fps"] = host_fps
                        parsed_gp["fps_history"] = fps_history
                    return parsed_gp
            except OSError:
                pass

        if parsed_log and parsed_log["available"]:
            return parsed_log

        return {
            "available": False,
            "source": latest_log.name if latest_log else "",
            "frames": 0,
            "total_ms": 0.0,
            "estimated_gpu_fps": 0.0,
            "passes": [],
            "gfx_queue": None,
            "ace_queue": None,
            "ace_passes": [],
            "window_count": 0,
            "host_fps": host_fps,
            "fps_history": fps_history,
        }

    def dry_run_launch(self, preset_id: str | None = None) -> dict[str, Any]:
        """Preview exact launch command and DARNER_* environment without spawning darner.exe."""
        darner_exe = self.runtime_dir / "darner.exe"
        game_exe = self.game_dir / "game_scarlett_master.exe"
        profile = config_io.read_solstice_profile(self.profile_json)
        effective_preset = preset_id or str(profile.get("active_preset") or "high_fps_rt")
        preview_profile = json.loads(json.dumps(profile))
        preset_obj = presets.get_preset(effective_preset)
        if preset_id and preset_obj:
            preview_profile["active_preset"] = effective_preset
            preview_profile.setdefault("engine", {}).update(preset_obj["engine"])
        env = self.build_launch_env(preview_profile, preset_id=effective_preset)
        darner_env = {k: v for k, v in sorted(env.items()) if k.startswith("DARNER_")}
        cmd = [str(darner_exe), "run", str(game_exe), "--execute"]
        warnings: list[str] = []
        if not darner_exe.is_file():
            warnings.append(f"darner.exe missing at {darner_exe}")
        if not game_exe.is_file():
            warnings.append(f"game_scarlett_master.exe missing at {game_exe}")
        return {
            "ok": True,
            "dry_run": True,
            "ready": not warnings,
            "warnings": warnings,
            "preset": effective_preset,
            "preset_name": preset_obj["name"] if preset_obj else effective_preset,
            "command": cmd,
            "env": darner_env,
        }

    @staticmethod
    def _parse_resolution_wh(raw: Any) -> tuple[int, int]:
        text = str(raw or "").strip().lower().replace("×", "x")
        parts = text.split("x")
        if len(parts) == 2:
            try:
                w = int(parts[0].strip())
                h = int(parts[1].strip())
                if w >= 640 and h >= 360:
                    return w, h
            except ValueError:
                pass
        return 1920, 1080

    def _detect_display_resolution(self) -> tuple[int, int]:
        """Return primary monitor `(width, height)` using cached health probe or a quick WMI query."""
        with self._lock:
            if self._health_cache:
                raw = (self._health_cache[1].get("gpu") or {}).get("resolution")
                if raw:
                    wh = self._parse_resolution_wh(raw)
                    self._display_res_cache = wh
                    return wh
            if self._display_res_cache is not None:
                return self._display_res_cache
        gpu = self._probe_gpu_wmi()
        wh = self._parse_resolution_wh(gpu.get("resolution"))
        with self._lock:
            self._display_res_cache = wh
        return wh

    @staticmethod
    def resolve_preset_picture(preset: dict[str, Any], display_wh: tuple[int, int]) -> dict[str, str]:
        """Match Reference Preset resolution & upscaler to the live primary monitor (never exceeding display_wh)."""
        picture = dict(preset["picture"])
        dw, dh = display_wh
        pid = str(preset.get("id") or "")
        if pid in ("solstice_ultra_rt", "ps5_pro", "xbox_series_x"):
            if dw >= 3840 and dh >= 2160 and pid == "solstice_ultra_rt":
                picture["resolution"] = "3840x2160"
                picture["upscaler_mode"] = "85%"
            elif dw >= 2560 and dh >= 1440:
                picture["resolution"] = "2560x1440"
                if pid == "solstice_ultra_rt":
                    picture["upscaler_mode"] = "85%"
            else:
                picture["resolution"] = "1920x1080"
                if pid == "solstice_ultra_rt":
                    picture["upscaler_mode"] = "native"
        pw, ph = SolsticeRuntime._parse_resolution_wh(picture.get("resolution"))
        if dw >= 640 and dh >= 360 and (pw > dw or ph > dh):
            picture["resolution"] = f"{dw}x{dh}"
        return picture

    def heal_settings_ini(self) -> dict[str, Any]:
        """Auto-heal stale `texture_detail` aliases or oversized `resolution` in `settings.ini`."""
        if not self.settings_ini.is_file():
            return {"healed": False, "changes": []}
        allow_ss = os.environ.get("DARNER_ALLOW_SUPERSAMPLE", "").strip() == "1"
        res = config_io.heal_settings_ini_file(
            self.settings_ini,
            display_wh=self._detect_display_resolution(),
            allow_supersample=allow_ss,
        )
        if res.get("healed"):
            self._append_log(f"[Solstice Studio] Auto-healed settings.ini: {', '.join(res['changes'])}")
        return res

    def apply_preset(self, preset_id: str) -> dict[str, Any]:
        preset = presets.get_preset(preset_id)
        if preset is None:
            raise ValueError(f"Unknown preset: {preset_id}")
        display_wh = self._detect_display_resolution()
        picture = self.resolve_preset_picture(preset, display_wh)
        set_res = config_io.write_sectioned_ini(
            self.settings_ini,
            {"picture": picture, "untested": preset["untested"]},
            remove_keys=presets.STRIP_SETTINGS_KEYS,
        )
        menu_res = config_io.write_flat_ini(self.menu_style_ini, preset["menu"])
        profile = config_io.read_solstice_profile(self.profile_json)
        profile["active_preset"] = preset_id
        profile["engine"].update(preset["engine"])
        config_io.write_solstice_profile(self.profile_json, profile)
        with self._lock:
            self._active_preset = preset_id
        self._append_log(
            f"[Solstice Studio] Applied preset '{preset['name']}' @ {picture.get('resolution')} "
            f"({picture.get('upscaler_mode')}) (settings: {set_res}, menu_style: {menu_res})"
        )
        return {
            "preset": preset_id,
            "name": preset["name"],
            "effective_picture": picture,
            "display_resolution": f"{display_wh[0]}x{display_wh[1]}",
            "settings": set_res,
            "menu_style": menu_res,
            "profile": profile,
        }

    def build_launch_env(self, profile: dict[str, Any], preset_id: str | None = None) -> dict[str, str]:
        env = dict(os.environ)
        for key in _F1_LOCK_ENV_VARS:
            env.pop(key, None)

        env["DARNER_CACHE_DIR"] = str(self.cache_dir)
        env["DARNER_DATA_DIR"] = str(self.data_dir)
        env["DARNER_GAME_DIR"] = str(self.game_dir)
        env["DARNER_FSR_PATH"] = str(self.runtime_dir / "fsr")

        fov = profile.get("fov") or {}
        if not fov.get("stock_fov"):
            tp = str(fov.get("third_person_fov") or "").strip()
            veh = str(fov.get("vehicle_fov") or "").strip()
            spd = int(fov.get("vehicle_speed_fov") or 0)
            if tp and tp != "0":
                env["DARNER_THIRD_PERSON_FOV"] = tp
            if veh and veh != "0":
                env["DARNER_VEHICLE_FOV"] = veh
            if spd > 0:
                env["DARNER_VEHICLE_SPEED_FOV"] = str(max(0, min(10, spd)))

        eng = profile.get("engine") or {}
        env["DARNER_ASYNC_COMPUTE"] = "1" if eng.get("async_compute", False) else "0"
        env["DARNER_MESH_MULTIDRAW"] = "1" if eng.get("mesh_multidraw", True) else "0"
        env["DARNER_CHAR_GRAPH"] = "1" if eng.get("char_graph", True) else "0"
        env["DARNER_ANISO_ALL"] = "1" if eng.get("aniso_all", True) else "0"
        env["DARNER_FG_CAR_FIX"] = "1" if eng.get("fg_car_fix", True) else "0"
        env["DARNER_FG_EARLIER_DEPTH"] = "1" if eng.get("fg_earlier_depth", True) else "0"
        env["DARNER_FG_EDGE_FIX"] = "1" if eng.get("fg_edge_fix", True) else "0"
        env["DARNER_FAST_SIMULATION"] = "1" if eng.get("fast_simulation", False) else "0"
        fsr_ver = str(eng.get("fsr_version") or "auto").strip().lower()
        if fsr_ver in ("3.1.6", "4.1.2"):
            env["DARNER_FSR_VERSION"] = fsr_ver
        else:
            env.pop("DARNER_FSR_VERSION", None)
        if eng.get("fsr4_int8", True) is False:
            env["DARNER_FSR4_INT8"] = "0"
        else:
            env.pop("DARNER_FSR4_INT8", None)
        if eng.get("exact_fp"):
            env["DARNER_EXACT_FP"] = "1"
        else:
            env.pop("DARNER_EXACT_FP", None)

        rtao = str(eng.get("fsr_rtao") or "off").strip().lower()
        if rtao in ("half", "full"):
            env["DARNER_FSR_RTAO"] = rtao
        else:
            env.pop("DARNER_FSR_RTAO", None)

        if not eng.get("waitable_swapchain", True):
            env["DARNER_NO_WAITABLE_SWAPCHAIN"] = "1"
        if eng.get("gpu_profile"):
            env["DARNER_GPU_PROFILE"] = "1"

        # Apply validated user Debug Switch overrides (`DARNER_*`) before Safe Bisect lockouts.
        raw_debug = profile.get("debug_env")
        if isinstance(raw_debug, dict) and raw_debug:
            try:
                clean_debug = debug_switches.validate_debug_env(raw_debug)
                env.update(clean_debug)
            except ValueError:
                pass

        active = preset_id or profile.get("active_preset")
        preset = presets.get_preset(str(active)) if active else None
        if preset and preset.get("extra_env"):
            env.update(preset["extra_env"])

        return env

    def read_settings_bundle(self) -> dict[str, Any]:
        return {
            "settings": config_io.read_sectioned_ini(self.settings_ini),
            "menu_style": config_io.read_flat_ini(self.menu_style_ini),
            "profile": config_io.read_solstice_profile(self.profile_json),
        }

    def total_vram_mib(self) -> int:
        with self._lock:
            if self._health_cache:
                vm = (self._health_cache[1].get("gpu") or {}).get("vram_mib")
                if isinstance(vm, int) and vm >= 2048:
                    return vm
        return vram_budget.DEFAULT_TOTAL_VRAM_MIB

    def estimate_vram_budget(self, draft_bundle: dict[str, Any] | None = None) -> dict[str, Any]:
        saved = self.read_settings_bundle()
        return vram_budget.evaluate_vram_budget(
            saved_bundle=saved,
            draft_bundle=draft_bundle,
            total_mib=self.total_vram_mib(),
        )

    def launch_game(self, preset_id: str | None = None) -> dict[str, Any]:
        if self._live_game_pids():
            return {"ok": False, "error": "Solstice VI is already running", "status": self.status()}

        darner_exe = self.runtime_dir / "darner.exe"
        game_exe = self.game_dir / "game_scarlett_master.exe"
        if not darner_exe.is_file():
            return {"ok": False, "error": f"darner.exe not found at {darner_exe}"}
        if not game_exe.is_file():
            return {"ok": False, "error": f"game_scarlett_master.exe not found at {game_exe}"}

        if preset_id:
            self.apply_preset(preset_id)
        else:
            self.heal_settings_ini()

        # Wait briefly for any in-flight background `darner.exe native-card` probe to finish so
        # Studio's probe never contends with `darner.exe run` (and pre-warms card.stamp cleanly).
        with self._lock:
            inflight = self._native_card_inflight
        if inflight is not None:
            inflight.wait(timeout=5.0)

        profile = config_io.read_solstice_profile(self.profile_json)
        env = self.build_launch_env(profile, preset_id=preset_id)
        cmd = [str(darner_exe), "run", str(game_exe), "--execute"]

        self.cache_dir.mkdir(parents=True, exist_ok=True)
        self.title_data_dir.mkdir(parents=True, exist_ok=True)

        self._append_log(f"[Solstice Studio] Launching: {' '.join(cmd)}")
        proc = subprocess.Popen(
            cmd,
            cwd=str(self.runtime_dir),
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            encoding="utf-8",
            errors="replace",
            bufsize=1,
        )
        with self._lock:
            self._proc = proc
            self._started_at = time.time()
            self._last_exit = None
            self._active_preset = preset_id or profile.get("active_preset")

        threading.Thread(target=self._pump_stdout, args=(proc,), daemon=True).start()
        return {"ok": True, "status": self.status(), "command": cmd}

    def _pump_stdout(self, proc: subprocess.Popen[str]) -> None:
        if proc.stdout is not None:
            for line in proc.stdout:
                self._append_log(line)
        code = proc.wait()
        with self._lock:
            if self._proc is proc:
                self._last_exit = code
        self._append_log(f"[Solstice Studio] darner.exe exited with code {code}")

    def stop_game(self) -> dict[str, Any]:
        with self._lock:
            proc = self._proc
        live = self._live_game_pids()
        if not live:
            return {"ok": True, "stopped": False, "stopped_pids": [], "status": self.status()}

        target_pids = {pid for pid, _ in live}
        stopped_pids: list[int] = sorted(target_pids)
        errors: list[str] = []

        # 1. Ask top-level windows to close gracefully first so the title can flush state cleanly.
        try:
            closed_windows = _send_wm_close_to_pids(target_pids)
            if closed_windows:
                self._append_log(f"[Solstice Studio] Sent WM_CLOSE to {closed_windows} window(s) for PIDs {stopped_pids}")
        except OSError as exc:
            errors.append(str(exc))

        if proc is not None and proc.poll() is None:
            try:
                proc.terminate()
                self._append_log(f"[Solstice Studio] Sent terminate signal to wrapper darner.exe (PID {proc.pid})")
            except OSError as exc:
                errors.append(str(exc))

        # 2. Wait up to 1.5 s for graceful shutdown before force-terminating remaining runtime processes.
        deadline = time.monotonic() + 1.5
        remaining = {pid for pid, _ in self._live_game_pids() if pid in target_pids}
        while remaining and time.monotonic() < deadline:
            time.sleep(0.1)
            remaining = {pid for pid, _ in self._live_game_pids() if pid in target_pids}

        # 3. Force-terminate any remaining `darner.exe` / `native\darner.exe` process inside `self.runtime_dir`.
        if remaining:
            for pid in sorted(remaining):
                if proc is not None and proc.pid == pid and proc.poll() is None:
                    try:
                        proc.kill()
                        proc.wait(timeout=2.0)
                        continue
                    except (OSError, subprocess.TimeoutExpired) as exc:
                        errors.append(str(exc))
                if not _terminate_windows_pid(pid, wait_ms=2000):
                    # Re-check in case the process exited right before OpenProcess.
                    still_up = {p for p, _ in self._live_game_pids()}
                    if pid in still_up:
                        errors.append(f"Failed to terminate PID {pid}")
            self._append_log(f"[Solstice Studio] Force-terminated remaining game PIDs {sorted(remaining)}")

        # Brief settle so `status()` reflects the stopped state immediately.
        settle_until = time.monotonic() + 0.8
        still_alive = {pid for pid, _ in self._live_game_pids() if pid in target_pids}
        while still_alive and time.monotonic() < settle_until:
            time.sleep(0.05)
            still_alive = {pid for pid, _ in self._live_game_pids() if pid in target_pids}

        ok = not still_alive
        if ok:
            self._append_log(f"[Solstice Studio] Stopped Solstice VI process(es): {stopped_pids}")
        else:
            errors.append(f"Process(es) still running: {sorted(still_alive)}")
        result: dict[str, Any] = {
            "ok": ok,
            "stopped": ok,
            "stopped_pids": stopped_pids,
            "status": self.status(),
        }
        if errors and not ok:
            result["error"] = "; ".join(errors)
        return result

    def list_captures(self) -> list[dict[str, Any]]:
        """Enumerate F11 visual forensics burst captures in D:/darner-cache/captures."""
        out: list[dict[str, Any]] = []
        if not self.captures_dir.is_dir():
            return out
        for child in sorted(self.captures_dir.iterdir(), key=lambda p: p.name, reverse=True):
            if not child.is_dir() or not _BURST_DIR_RE.match(child.name):
                continue
            burst_json = child / "burst.json"
            meta: dict[str, Any] = {}
            if burst_json.is_file():
                try:
                    loaded = json.loads(burst_json.read_text(encoding="utf-8", errors="replace"))
                    if isinstance(loaded, dict):
                        meta = loaded
                except (OSError, json.JSONDecodeError):
                    meta = {}
            frames = sorted(
                p.name for p in child.iterdir()
                if p.is_file() and re.match(r"^frame_\d{2,3}\.png$", p.name)
            )
            has_heatmap = (child / "jumpiness_heatmap.png").is_file()
            out.append({
                "id": child.name,
                "frame_count": int(meta.get("frame_count", len(frames))),
                "max_pair_jump": meta.get("max_pair_jump", 0.0),
                "max_flash_jump": meta.get("max_flash_jump", 0.0),
                "flagged_frames": meta.get("flagged_frames", []),
                "bisect": meta.get("bisect", {}),
                "frames_meta": meta.get("frames", []),
                "frames": frames,
                "has_heatmap": has_heatmap,
                "mtime": int(child.stat().st_mtime),
            })
        return out

    def resolve_capture_file(self, burst_id: str, filename: str) -> Path | None:
        """Strictly validate and resolve an F11 capture file without allowing path traversal."""
        if not _BURST_DIR_RE.match(burst_id) or not _BURST_FILE_RE.match(filename):
            return None
        base = self.captures_dir.resolve()
        candidate = (base / burst_id / filename).resolve()
        try:
            candidate.relative_to(base)
        except ValueError:
            return None
        return candidate if candidate.is_file() else None
