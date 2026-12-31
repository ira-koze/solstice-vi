#!/usr/bin/env python3
"""Solstice Studio — Flagship local desktop launcher, Settings Studio & 34-Mod Forge for Solstice VI.

Zero external Python dependencies (Python 3.10+ stdlib only). Binds strictly to 127.0.0.1.
Launches a chromeless desktop window via Edge/Chrome --app mode with clean browser fallback.
"""

from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys
import threading
import urllib.request
import webbrowser
from pathlib import Path

STUDIO_ROOT = Path(__file__).resolve().parent
if str(STUDIO_ROOT) not in sys.path:
    sys.path.insert(0, str(STUDIO_ROOT))

from server.benchmark_lab import BenchmarkLab
from server.crash_doctor import CrashDoctor
from server.http_api import SolsticeAppContext, SolsticeHTTPServer
from server.launcher import SolsticeRuntime
from server.mod_forge import ModForge
from server.rpf9 import Rpf9Manager
from server.saves_vault import SavesVault
from server.vicerpf import ViceRpfManager


def _read_local_paths_file(runtime_dir: Path) -> dict[str, str]:
    """Optional untracked `<runtime>/solstice_paths.json` for local game/cache overrides."""
    cfg = runtime_dir / "solstice_paths.json"
    if not cfg.is_file():
        return {}
    try:
        import json as _json
        data = _json.loads(cfg.read_text(encoding="utf-8"))
        if isinstance(data, dict):
            return {str(k): str(v) for k, v in data.items() if isinstance(v, str) and v.strip()}
    except Exception:
        pass
    return {}


def detect_cache_dir(explicit: str | None, runtime_dir: Path) -> Path:
    if explicit:
        return Path(explicit).resolve()
    env_dir = os.environ.get("SOLSTICE_CACHE_DIR") or os.environ.get("DARNER_CACHE_DIR")
    if env_dir:
        return Path(env_dir).resolve()
    saved = _read_local_paths_file(runtime_dir).get("cache_dir")
    if saved:
        return Path(saved).resolve()
    local_appdata = os.environ.get("LOCALAPPDATA")
    if local_appdata:
        return (Path(local_appdata) / "darner" / "cache").resolve()
    return (runtime_dir / "cache").resolve()


def detect_game_dir(explicit: str | None, runtime_dir: Path) -> Path:
    if explicit:
        return Path(explicit).resolve()
    env_dir = os.environ.get("SOLSTICE_GAME_DIR") or os.environ.get("DARNER_GAME_DIR")
    if env_dir:
        return Path(env_dir).resolve()
    saved = _read_local_paths_file(runtime_dir).get("game_dir")
    if saved:
        return Path(saved).resolve()
    return runtime_dir.resolve()


def detect_runtime_dir(explicit: str | None) -> Path:
    if explicit:
        return Path(explicit).resolve()
    env_dir = os.environ.get("SOLSTICE_RUNTIME_DIR") or os.environ.get("DARNER_RUN_DIR")
    if env_dir:
        return Path(env_dir).resolve()
    # When staged inside darner-run/Solstice-Studio/, parent is darner-run/.
    if (STUDIO_ROOT.parent / "darner.exe").is_file() or (STUDIO_ROOT.parent / "data" / "7952987A").is_dir():
        return STUDIO_ROOT.parent.resolve()
    # When running from source tree darner-native/apps/solstice-studio/, check sibling ../darner-run.
    sibling = STUDIO_ROOT.parent.parent.parent / "darner-run"
    if sibling.is_dir():
        return sibling.resolve()
    return STUDIO_ROOT.parent.resolve()


def find_app_browser() -> str | None:
    """Locate Edge, Chrome, or Brave for crisp chromeless --app desktop window mode."""
    candidates: list[Path] = []
    for env_var in ("PROGRAMFILES(X86)", "PROGRAMFILES", "LOCALAPPDATA"):
        base = os.environ.get(env_var)
        if not base:
            continue
        b = Path(base)
        candidates.extend([
            b / "Microsoft" / "Edge" / "Application" / "msedge.exe",
            b / "Google" / "Chrome" / "Application" / "chrome.exe",
            b / "BraveSoftware" / "Brave-Browser" / "Application" / "brave.exe",
        ])
    for exe in candidates:
        if exe.is_file():
            return str(exe)
    for name in ("msedge", "chrome", "brave"):
        found = shutil.which(name)
        if found:
            return found
    return None


def open_desktop_window(url: str) -> None:
    browser = find_app_browser()
    if browser:
        profile_dir = Path(os.environ.get("LOCALAPPDATA", str(STUDIO_ROOT))) / "SolsticeStudio" / "web-shell"
        profile_dir.mkdir(parents=True, exist_ok=True)
        try:
            subprocess.Popen(
                [
                    browser,
                    f"--app={url}",
                    "--window-size=1440,920",
                    f"--user-data-dir={profile_dir}",
                    "--no-first-run",
                    "--no-default-browser-check",
                ],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            return
        except OSError:
            pass
    webbrowser.open(url)


def create_server(
    runtime_dir: Path,
    cache_dir: Path,
    game_dir: Path,
    port: int = 0,
    local_app_dir: Path | None = None,
) -> SolsticeHTTPServer:
    runtime = SolsticeRuntime(runtime_dir=runtime_dir, cache_dir=cache_dir, game_dir=game_dir, local_app_dir=local_app_dir)
    forge = ModForge(
        mods_dir=runtime.mods_dir,
        bundled_catalog_path=STUDIO_ROOT / "catalog" / "mods.json",
        external_catalog_path=cache_dir / "ext-intel" / "solstice_mods_catalog.json",
    )
    rpf9 = Rpf9Manager(game_dir=runtime.game_dir, mods_dir=runtime.mods_dir)
    is_running = lambda: bool(runtime.status().get("running"))
    vicerpf = ViceRpfManager(
        runtime_dir=runtime.runtime_dir,
        game_dir=runtime.game_dir,
        mods_dir=runtime.mods_dir,
        is_runtime_running=is_running,
    )
    saves = SavesVault(
        runtime_dir=runtime.runtime_dir,
        saves_dir=runtime.title_data_dir / "saves",
        cache_dir=runtime.cache_dir,
        is_runtime_running=is_running,
    )
    benchmarks = BenchmarkLab(logs_dir=runtime.logs_dir)
    crash_doctor = CrashDoctor(runtime=runtime)
    ctx = SolsticeAppContext(
        runtime=runtime,
        forge=forge,
        web_dir=STUDIO_ROOT / "web",
        rpf9=rpf9,
        vicerpf=vicerpf,
        saves=saves,
        benchmarks=benchmarks,
        crash_doctor=crash_doctor,
    )
    return SolsticeHTTPServer(("127.0.0.1", port), ctx)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Solstice Studio — Solstice VI Local Desktop App")
    parser.add_argument("--port", type=int, default=17660, help="Loopback port (0 = ephemeral, default 17660)")
    parser.add_argument("--runtime-dir", default=None, help="Path to Solstice VI runtime directory")
    parser.add_argument("--cache-dir", default=None, help="Shader/pipeline cache directory (default: SOLSTICE_CACHE_DIR / DARNER_CACHE_DIR / %LOCALAPPDATA%\\darner\\cache)")
    parser.add_argument("--game-dir", default=None, help="Path to your supplied Xbox Series title directory (default: SOLSTICE_GAME_DIR / DARNER_GAME_DIR / runtime dir)")
    parser.add_argument("--no-browser", action="store_true", help="Run server without opening a window")
    parser.add_argument("--self-test", action="store_true", help="Boot on ephemeral port, verify /api/health & /api/mods, then exit")
    args = parser.parse_args(argv)

    runtime_dir = detect_runtime_dir(args.runtime_dir)
    cache_dir = detect_cache_dir(args.cache_dir, runtime_dir)
    game_dir = detect_game_dir(args.game_dir, runtime_dir)

    port = 0 if args.self_test else args.port
    if not args.self_test and port != 0:
        existing_url = f"http://127.0.0.1:{port}/"
        try:
            with urllib.request.urlopen(f"{existing_url}api/status", timeout=1.5) as resp:
                if resp.status == 200:
                    print(f"Solstice Studio already running on {existing_url}")
                    if not args.no_browser:
                        open_desktop_window(existing_url)
                    return 0
        except OSError:
            pass
    try:
        server = create_server(runtime_dir, cache_dir, game_dir, port=port)
    except OSError:
        server = create_server(runtime_dir, cache_dir, game_dir, port=0)

    bound_port = server.server_address[1]
    url = f"http://127.0.0.1:{bound_port}/"

    if args.self_test:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            with urllib.request.urlopen(f"{url}api/health", timeout=8.0) as resp:
                assert resp.status == 200
            with urllib.request.urlopen(f"{url}api/health", timeout=3.0) as resp:
                assert resp.status == 200
            with urllib.request.urlopen(f"{url}api/status", timeout=3.0) as resp:
                assert resp.status == 200
            with urllib.request.urlopen(f"{url}api/mods", timeout=5.0) as resp:
                assert resp.status == 200
            with urllib.request.urlopen(f"{url}api/vicerpf", timeout=5.0) as resp:
                assert resp.status == 200
            with urllib.request.urlopen(f"{url}api/telemetry", timeout=5.0) as resp:
                assert resp.status == 200
            with urllib.request.urlopen(f"{url}api/vram", timeout=5.0) as resp:
                assert resp.status == 200
            with urllib.request.urlopen(f"{url}api/debug-switches", timeout=5.0) as resp:
                assert resp.status == 200
            with urllib.request.urlopen(f"{url}api/presets", timeout=5.0) as resp:
                assert resp.status == 200
            with urllib.request.urlopen(f"{url}api/saves", timeout=5.0) as resp:
                assert resp.status == 200
            with urllib.request.urlopen(f"{url}api/controls", timeout=5.0) as resp:
                assert resp.status == 200
            with urllib.request.urlopen(f"{url}api/benchmarks", timeout=5.0) as resp:
                assert resp.status == 200
            with urllib.request.urlopen(f"{url}api/crash-doctor", timeout=5.0) as resp:
                assert resp.status == 200
            with urllib.request.urlopen(url, timeout=5.0) as resp:
                assert resp.status == 200
            print(f"[Solstice Studio] self-test OK on {url} (runtime={runtime_dir})")
            return 0
        finally:
            server.shutdown()
            server.server_close()

    print(f"Solstice Studio running on {url}")
    print(f"  Runtime : {runtime_dir}")
    print(f"  Cache   : {cache_dir}")
    print("  Press Ctrl+C to close Solstice Studio.")
    if not args.no_browser:
        threading.Timer(0.35, open_desktop_window, args=(url,)).start()
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        print("\nSolstice Studio stopped.")
    finally:
        server.server_close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
