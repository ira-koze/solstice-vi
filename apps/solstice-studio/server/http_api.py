"""Loopback-only HTTP + SSE API server for Solstice Studio (stdlib http.server)."""

from __future__ import annotations

import base64
import json
import mimetypes
import os
import urllib.parse
from http import HTTPStatus
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

from . import __version__, config_io, controls_io, debug_switches, presets
from .benchmark_lab import BenchmarkLab
from .crash_doctor import CrashDoctor
from .launcher import SolsticeRuntime
from .mod_forge import MAX_UPLOAD_BYTES, ModForge
from .rpf9 import MAX_OVERRIDE_BYTES, Rpf9Manager
from .saves_vault import SavesVault
from .vicerpf import MAX_ADDON_ZIP_BYTES, ViceRpfManager

UPSTREAM_CREDITS: list[dict[str, str]] = [
    {"name": "TrustNo1 / Darner", "role": "Core PC Compatibility Layer, F1/F3 UI, Object/Job Pool Expansion & Mod Loader", "url": "https://git.gtahub.st/trustno1/darner"},
    {"name": "CoinTosser / Hustler", "role": "Direct RAGE-to-PC D3D12 Native Renderer Architecture", "url": "https://git.gtahub.st/trustno1/darner"},
    {"name": "Macko / hustler-amd", "role": "Surgical RDNA 2 Coherence, Precision & Shader Optimizations", "url": "https://github.com"},
    {"name": "recompdev / Tequila (v1.1.0)", "role": "4-Way Lighting Split + Dynamic LPT Scheduler (PopCredit::InheritInitial), Zen 1-4 Masked-Store Fix, TTAS+PAUSE Spin Fixes, 262k Release Lists & Fast Startup", "url": "https://github.com/recompdev/tequila"},
    {"name": "cuddlyblanket / larp-frontier & larp-more-better", "role": "Original Lighting Split, Dynamic LPT & TTAS Critical-Section / MPMC Spin-Fix Architecture", "url": "https://github.com/larp-more-better/larp-more-better"},
    {"name": "EngineHook", "role": "AMD Zen 1-4 vpmaskmovd Batch-List Plain-Store Replacement", "url": "https://github.com"},
    {"name": "InternalEXE / Coroq & Rum", "role": "262,144-Entry GPU/Draw Per-Frame Release Lists Expansion", "url": "https://github.com"},
    {"name": "sh4rron / VCRR (v0.7.6)", "role": "Settled-PSO Fast-Path, Batched Descriptor Gathers & Reflection Grid Guard", "url": "https://github.com/sh4rron/vcrr"},
    {"name": "PengVIn (0.3.3, GPL-3.0-or-later)", "role": "AVX2/FMA/POPCNT Native-Job Accelerators & Fast Simulation Architecture", "url": "https://git.gtahub.st"},
    {"name": "ERROR890 / Mothercore v0.4.3", "role": "Task-Graph join_wake, AVX2+FMA Occlusion Rasterizer, driver_threads Isolation & phaseorder Scheduling", "url": "https://git.gtahub.st/motherforge/mothercore"},
    {"name": "NoX / Sunset", "role": "Unified Bindless Descriptor-Mirror Architecture Intel (ResourceDescriptorHeap / SamplerDescriptorHeap)", "url": "https://git.gtahub.st/NoX/sunset"},
    {"name": "FiveNine / TrueKeys", "role": "Per-State Native RAGE PC Keyboard & Mouse Layer", "url": "https://git.gtahub.st/trustno1/darner"},
    {"name": "skuza / VODKA", "role": "GTA VI PC Runtime Research & Community Tooling", "url": "https://github.com"},
    {"name": "larp-more-better", "role": "KBM, Gameplay UX & Runtime Polish", "url": "https://github.com"},
    {"name": "worldsmithh / WorldSmithTrainerVI", "role": "Native Trainer, Temper/Profile Natives & RE", "url": "https://git.gtahub.st/WorldSmith/WorldSmithTrainerVI"},
    {"name": "ACDevkit / Kerosene", "role": "ViceHook Mod Menu & Fit::SwapRemove Weapon RE", "url": "https://github.com/ACDevkit/Kerosene"},
    {"name": "letilav0 / VISE", "role": "VI Script Extender (C++ ASI & Hot-Reload Luau)", "url": "https://github.com/letilav0/VISE"},
    {"name": "0x000NULL / ViceHook", "role": "Script Hook, ASI Loader & ViceLuau Bridge", "url": "https://github.com/0x000NULL/vicehook"},
    {"name": "0x000NULL / vicerpf", "role": "RPF9 Archive Toolkit, GTA V Add-On Vehicle Converter & vicerpf_mods.dll", "url": "https://github.com/0x000NULL/vicerpf"},
    {"name": "OpenSix (mybugga/OpenSix)", "role": "GTA VI Modding Toolkit, O6LITE1 Zero-Copy Tail Spec & .o6mod Ecosystem", "url": "https://opensix.org/"},
    {"name": "Politohh", "role": "GTA 6 Real Vehicles Pack (157 Cars) & OpenSix Lite Pack Community Pioneer", "url": "https://github.com/Politohh/gta6-real-vehicles-pack"},
    {"name": "jf / jf-pc-native-controls", "role": "RAGE PC Native Control Mapping Research", "url": "https://github.com"},
    {"name": "AMD FidelityFX SDK", "role": "FSR 4.1.2 Upscaling, FSR 3.1.6 FG, RCAS & RTAO", "url": "https://gpuopen.com/fidelityfx-super-resolution/"},
]

ARCHITECTURE_HIGHLIGHTS: list[dict[str, str]] = [
    {"title": "Wave 33 CPU & Stability Leap: 4-Way Lighting Split, Zero Spin-Poll & Zen 4 AVX2", "detail": "Splits the 12.9 ms single-threaded lighting recording phase across up to 4 threads with PopCredit::InheritInitial priority inheritance (no back-of-queue stalling), eliminates 7.19 ms/f SMT spin-polling (JOB_LOOK=0 + TTAS/PAUSE critical-section & MPMC fixes), replaces microcoded Zen 1-4 vpmaskmovd loops with 2-cycle plain AVX2 stores, and expands GPU/draw release lists (40k -> 262k) + object/job pools (4x)."},
    {"title": "CONVERTER = 11 Surgical RDNA 2 Turbo & Opt-In SM 6.6 Bindless", "detail": "Per-UAV L0/L1 coherence, surgical FP precision, 1-op hardware f16, barrier-separated Wave32 LDS (-52.7% GPU time, -75% DXIL), zero-copy indirect Mesh Multidraw, plus opt-in DARNER_UNIFIED_BINDLESS=1 SM 6.6 Hybrid Bindless compiler (311/311 live RX 6950 XT 2-RS silicon proven, 0 space2 tables)."},
    {"title": "Wave 18 Native Engine: Narrow Barriers, ReBAR Direct-Lock, PSO Dedup & 44.2x BVH Unpack", "detail": "Narrow RDNA 2 Home & Compute-UAV enhanced barriers, direct ReBAR upload-lock path, canonical PSO key dedup, 16 MiB large-VRAM heaps, and 44.2x faster batched BVH vertex unpack (120 -> 2 PSO binds, 60 -> 1 coalesced UAV barrier)."},
    {"title": "7800X3D CPU Accelerators (Mothercore v0.4.3 + PengVIn 0.3.3)", "detail": "Mothercore v0.4.3 task-graph join_wake, bit-exact AVX2+FMA software occlusion rasterizer, driver_threads core isolation, longest-first phaseorder scheduling, plus 4 PengVIn AVX2 native-job accelerators and live-toggleable 11-site Fast Simulation."},
    {"title": "FSR 4.1.2 ML (0.77 ms) / FSR 3.1.6 Fast (0.30 ms) & Zero-Bunching FG", "detail": "Hardware-benchmarked on RX 6950 XT (0.77 ms FSR 4.1.2 ML with reactive auto-bypass vs 0.30 ms FSR 3.1.6 Fast), Studio DARNER_FSR_VERSION selector, plus FSR 3.1.6 FG with Earlier-Depth anti-ghosting and 0/100 half-step pacing."},
    {"title": "Top-12 Live GPU Pass Timestamp Profiler", "detail": "Zero-stall 3-frame-in-flight D3D12 timestamp ring logging Top-12 per-pass GPU timings (GBuffer, BVH, RTGI, Reflections, Shadows, Volumetrics, Water, FSR) every 300 frames plus automatic shutdown/drop flush via DARNER_GPU_PROFILE=1."},
    {"title": "TrueKeys Native PC Controls", "detail": "Per-state RAGE native input mapping (foot, aim, car, bike, aircraft, map, phone) with zero-conflict hotkeys and live-editable truekeys.ini."},
    {"title": "OpenSix O6LITE1 Zero-Copy Virtual Tail VFS", "detail": "Clean-room native O6LITE1 (.o6meta/.o6tail) virtual tail stitching in system/opensix_vfs.rs serving base reads from read-only retail RPF9 and tail reads from mods/ (zero 77 GB archive copies, fail-closed validation)."},
    {"title": "Solstice Kinetic & RPF9 Virtual Override", "detail": "Native scrThread-safe F4 Kinetic showcase (12-car Orbital Vortex, Mach-1 Yeet, 360° Shockwave, Zero-G, Mark-85 Flight & Slam, Spider-Man Pendulum Web, Ultra Nitro & Benny's) plus zero-touch mods/override/ RPF9 VFS."},
    {"title": "Solstice VI F4 Native Trainer", "detail": "Zero-external-DLL built-in trainer with Solstice Kinetic, Persistent Garage, Custom Bookmarks, Criminal Profile lock, Rewind Time, Cop Blips, and self-healing weapon delivery."},
    {"title": "F11 Visual Forensics Pipeline", "detail": "12-frame synchronized swapchain burst capture with per-frame luma/chroma jumpiness heatmaps and active bisect feature flags."},
    {"title": "True Add-On Vehicles (vicerpf v0.17.0)", "detail": "Convert GTA V Legacy cars into native GTA VI add-ons with live 23-slot CVehicleModelInfo metering (327 vanilla stock cars preserved untouched) and live-game archive protection."},
    {"title": "34-Mod Forge & Safe Auto-Router", "detail": "HTTPS-allowlisted SHA-256 GitHub release fetcher + zip-slip-hardened drag-and-drop router across mods/, mods/scripts/, mods/plugins/, and mods/packs/."},
]


class SolsticeAppContext:
    """Shared app state attached to the loopback ThreadingHTTPServer."""

    def __init__(
        self,
        runtime: SolsticeRuntime,
        forge: ModForge,
        web_dir: Path,
        rpf9: Rpf9Manager | None = None,
        vicerpf: ViceRpfManager | None = None,
        saves: SavesVault | None = None,
        benchmarks: BenchmarkLab | None = None,
        crash_doctor: CrashDoctor | None = None,
    ) -> None:
        self.runtime = runtime
        self.forge = forge
        self.rpf9 = rpf9 or Rpf9Manager(game_dir=runtime.game_dir, mods_dir=runtime.mods_dir)
        is_running = lambda: bool(runtime.status().get("running"))
        self.vicerpf = vicerpf or ViceRpfManager(
            runtime_dir=runtime.runtime_dir,
            game_dir=runtime.game_dir,
            mods_dir=runtime.mods_dir,
            is_runtime_running=is_running,
        )
        self.saves = saves or SavesVault(
            runtime_dir=runtime.runtime_dir,
            saves_dir=runtime.title_data_dir / "saves",
            cache_dir=runtime.cache_dir,
            is_runtime_running=is_running,
        )
        self.benchmarks = benchmarks or BenchmarkLab(logs_dir=runtime.logs_dir)
        self.crash_doctor = crash_doctor or CrashDoctor(runtime=runtime)
        self.web_dir = web_dir.resolve()


class SolsticeHTTPServer(ThreadingHTTPServer):
    daemon_threads = True
    # On Windows, SO_REUSEADDR lets a second instance bind the same port silently.
    allow_reuse_address = os.name != "nt"

    def __init__(self, server_address: tuple[str, int], ctx: SolsticeAppContext) -> None:
        self.ctx = ctx
        super().__init__(server_address, SolsticeHandler)


class SolsticeHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt: str, *args: Any) -> None:  # keep console clean
        return

    @property
    def ctx(self) -> SolsticeAppContext:
        return self.server.ctx  # type: ignore[attr-defined]

    def _send_json(self, payload: Any, status: int = HTTPStatus.OK) -> None:
        body = json.dumps(payload, ensure_ascii=False).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("X-Content-Type-Options", "nosniff")
        self.end_headers()
        self.wfile.write(body)

    def _send_file(self, path: Path, content_type: str | None = None) -> None:
        data = path.read_bytes()
        ctype = content_type or mimetypes.guess_type(path.name)[0] or "application/octet-stream"
        if ctype.startswith("text/") or ctype == "application/javascript":
            ctype = f"{ctype}; charset=utf-8"
        self.send_response(HTTPStatus.OK)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("X-Content-Type-Options", "nosniff")
        self.end_headers()
        self.wfile.write(data)

    def _read_json_body(self, max_bytes: int = 8 * 1024 * 1024) -> dict[str, Any]:
        length = int(self.headers.get("Content-Length") or "0")
        if length <= 0:
            return {}
        if length > max_bytes:
            raise ValueError(f"Request body exceeds {max_bytes} byte limit")
        raw = self.rfile.read(length)
        data = json.loads(raw.decode("utf-8"))
        if not isinstance(data, dict):
            raise ValueError("Expected JSON object")
        return data

    def do_GET(self) -> None:
        parsed = urllib.parse.urlsplit(self.path)
        route = parsed.path
        qs = urllib.parse.parse_qs(parsed.query)

        try:
            if route == "/api/health":
                force = qs.get("force", ["0"])[0] in ("1", "true", "yes")
                self._send_json(self.ctx.runtime.probe_health(force=force))
                return

            if route == "/api/status":
                self._send_json(self.ctx.runtime.status())
                return

            if route == "/api/presets":
                profile = config_io.read_solstice_profile(self.ctx.runtime.profile_json)
                self._send_json({
                    "active_preset": profile.get("active_preset"),
                    "reference_ids": [p["id"] for p in presets.REFERENCE_PRESETS],
                    "presets": presets.PRESETS,
                })
                return

            if route == "/api/settings":
                rt = self.ctx.runtime
                # The launcher must be able to inspect saved values and build a
                # draft without changing the user's files. Keep the legacy API
                # and the normal launch-time repair path intact.
                inspect_only = qs.get("inspect", ["0"])[0] == "1"
                if not inspect_only:
                    rt.heal_settings_ini()
                bundle = rt.read_settings_bundle()
                self._send_json({
                    **bundle,
                    "allow_supersample": os.environ.get("DARNER_ALLOW_SUPERSAMPLE", "").strip() == "1",
                    "vram": rt.estimate_vram_budget(),
                    "paths": {
                        "settings_ini": str(rt.settings_ini),
                        "menu_style_ini": str(rt.menu_style_ini),
                        "profile_json": str(rt.profile_json),
                    },
                })
                return

            if route == "/api/vram":
                self._send_json(self.ctx.runtime.estimate_vram_budget())
                return

            if route == "/api/debug-switches":
                profile = config_io.read_solstice_profile(self.ctx.runtime.profile_json)
                overrides = profile.get("debug_env") if isinstance(profile.get("debug_env"), dict) else {}
                self._send_json(debug_switches.catalog_with_state(overrides))
                return

            if route == "/api/truekeys":
                self._send_json(config_io.read_truekeys_ini(self.ctx.runtime.truekeys_ini))
                return

            if route == "/api/controls":
                rt = self.ctx.runtime
                self._send_json(
                    controls_io.read_controls_bundle(
                        controls_ini=rt.title_data_dir / "controls.ini",
                        menu_style_ini=rt.menu_style_ini,
                        profile_json=rt.profile_json,
                    )
                )
                return

            if route == "/api/saves":
                self._send_json(self.ctx.saves.status())
                return

            if route == "/api/benchmarks":
                self._send_json(self.ctx.benchmarks.summary())
                return

            if route == "/api/crash-doctor":
                self._send_json(self.ctx.crash_doctor.status())
                return

            if route == "/api/logs/tail":
                limit = max(10, min(500, int(qs.get("limit", ["120"])[0])))
                self._send_json({"lines": self.ctx.runtime.tail_logs(limit=limit), "status": self.ctx.runtime.status()})
                return

            if route == "/api/logs/stream":
                self._handle_sse_logs()
                return

            if route == "/api/telemetry":
                self._send_json(self.ctx.runtime.read_gpu_telemetry())
                return

            if route == "/api/captures":
                self._send_json({"captures": self.ctx.runtime.list_captures(), "dir": str(self.ctx.runtime.captures_dir)})
                return

            if route.startswith("/api/captures/"):
                parts = [p for p in route[len("/api/captures/"):].split("/") if p]
                if len(parts) == 2:
                    file_path = self.ctx.runtime.resolve_capture_file(parts[0], parts[1])
                    if file_path is not None:
                        self._send_file(file_path)
                        return
                self._send_json({"error": "Capture file not found"}, HTTPStatus.NOT_FOUND)
                return

            if route == "/api/mods":
                self._send_json(self.ctx.forge.load_catalog())
                return

            if route == "/api/rpf9":
                self._send_json(self.ctx.rpf9.scan())
                return

            if route == "/api/vicerpf":
                self._send_json(self.ctx.vicerpf.status())
                return

            if route == "/api/garage":
                rt = self.ctx.runtime
                self._send_json({"items": config_io.read_garage(rt.garage_ini), "path": str(rt.garage_ini)})
                return

            if route == "/api/bookmarks":
                rt = self.ctx.runtime
                self._send_json({"items": config_io.read_bookmarks(rt.bookmarks_ini), "path": str(rt.bookmarks_ini)})
                return

            if route == "/api/credits":
                cat = self.ctx.forge.load_catalog()
                self._send_json({
                    "version": __version__,
                    "upstream": UPSTREAM_CREDITS,
                    "architecture": ARCHITECTURE_HIGHLIGHTS,
                    "community_mods": [
                        {
                            "index": m.get("index"),
                            "name": m.get("name"),
                            "author": m.get("author"),
                            "category": m.get("category"),
                            "loader": m.get("loader"),
                            "url": m.get("url"),
                        }
                        for m in cat["mods"]
                        if m.get("index") is not None
                    ],
                })
                return

            # Static web files (100% offline, strict containment inside web_dir).
            rel = "index.html" if route in ("", "/") else route.lstrip("/")
            candidate = (self.ctx.web_dir / rel).resolve()
            try:
                candidate.relative_to(self.ctx.web_dir)
            except ValueError:
                self._send_json({"error": "Forbidden"}, HTTPStatus.FORBIDDEN)
                return
            if candidate.is_file():
                self._send_file(candidate)
                return
            self._send_json({"error": "Not found"}, HTTPStatus.NOT_FOUND)
        except Exception as exc:  # noqa: BLE001
            self._send_json({"error": str(exc)}, HTTPStatus.INTERNAL_SERVER_ERROR)

    def do_POST(self) -> None:
        parsed = urllib.parse.urlsplit(self.path)
        route = parsed.path

        try:
            if route == "/api/presets/apply":
                body = self._read_json_body()
                preset_id = str(body.get("preset_id") or "")
                res = self.ctx.runtime.apply_preset(preset_id)
                self._send_json({"ok": True, **res})
                return

            if route == "/api/launch":
                body = self._read_json_body()
                preset_id = body.get("preset_id")
                if bool(body.get("dry_run")):
                    res = self.ctx.runtime.dry_run_launch(preset_id=str(preset_id) if preset_id else None)
                    self._send_json(res, HTTPStatus.OK)
                    return
                res = self.ctx.runtime.launch_game(preset_id=str(preset_id) if preset_id else None)
                self._send_json(res, HTTPStatus.OK if res.get("ok") else HTTPStatus.BAD_REQUEST)
                return

            if route == "/api/stop":
                self._send_json(self.ctx.runtime.stop_game())
                return

            if route == "/api/settings":
                body = self._read_json_body()
                rt = self.ctx.runtime
                result: dict[str, Any] = {"ok": True}
                if isinstance(body.get("settings"), dict):
                    cleaned_sec = json.loads(json.dumps(body["settings"]))
                    pic_in = cleaned_sec.get("picture")
                    if isinstance(pic_in, dict) and "texture_detail" in pic_in:
                        norm_td = config_io.normalize_texture_detail(pic_in.get("texture_detail"))
                        if norm_td:
                            pic_in["texture_detail"] = norm_td
                    result["settings"] = config_io.write_sectioned_ini(rt.settings_ini, cleaned_sec)
                if isinstance(body.get("menu_style"), dict):
                    result["menu_style"] = config_io.write_flat_ini(rt.menu_style_ini, body["menu_style"])
                if isinstance(body.get("profile"), dict):
                    # Preserve existing debug_env overrides unless explicitly provided in payload.
                    existing_prof = config_io.read_solstice_profile(rt.profile_json)
                    prof_payload = dict(body["profile"])
                    if "debug_env" not in prof_payload:
                        prof_payload["debug_env"] = existing_prof.get("debug_env", {})
                    else:
                        prof_payload["debug_env"] = debug_switches.validate_debug_env(prof_payload["debug_env"])
                    saved_profile = config_io.write_solstice_profile(rt.profile_json, prof_payload)
                    result["profile"] = saved_profile
                    # Sync Async Compute (ACE), Fast Simulation, and FSR 4 INT8 toggles cleanly into INI files.
                    eng = saved_profile.get("engine") or {}
                    if "async_compute" in eng:
                        ace_val = "on" if eng.get("async_compute") else "off"
                        config_io.write_sectioned_ini(rt.settings_ini, {"untested": {"async_compute_enabled": ace_val}})
                    menu_sync: dict[str, str] = {}
                    if "fast_simulation" in eng:
                        menu_sync["fast_simulation"] = "1" if eng.get("fast_simulation") else "0"
                    if "fsr4_int8" in eng:
                        menu_sync["fsr4_int8"] = "1" if eng.get("fsr4_int8", True) else "0"
                    if menu_sync:
                        config_io.write_flat_ini(rt.menu_style_ini, menu_sync)
                result["vram"] = rt.estimate_vram_budget()
                self._send_json(result)
                return

            if route == "/api/vram/estimate":
                body = self._read_json_body()
                self._send_json(self.ctx.runtime.estimate_vram_budget(draft_bundle=body))
                return

            if route == "/api/debug-switches":
                body = self._read_json_body()
                rt = self.ctx.runtime
                profile = config_io.read_solstice_profile(rt.profile_json)
                if bool(body.get("reset_all")):
                    profile["debug_env"] = {}
                else:
                    raw_overrides = body.get("overrides")
                    if raw_overrides is None:
                        raise ValueError("Expected 'overrides' object or 'reset_all: true'")
                    profile["debug_env"] = debug_switches.validate_debug_env(raw_overrides)
                config_io.write_solstice_profile(rt.profile_json, profile)
                self._send_json(debug_switches.catalog_with_state(profile["debug_env"]))
                return

            if route == "/api/truekeys":
                body = self._read_json_body()
                sections = body.get("sections")
                if not isinstance(sections, dict):
                    raise ValueError("Expected 'sections' object")
                res = config_io.write_truekeys_ini(self.ctx.runtime.truekeys_ini, sections)
                self._send_json({"ok": True, **res})
                return

            if route == "/api/controls":
                body = self._read_json_body()
                raw_ctrl = body.get("controls")
                raw_cam = body.get("camera")
                if raw_ctrl is not None and not isinstance(raw_ctrl, dict):
                    raise ValueError("Expected 'controls' object")
                if raw_cam is not None and not isinstance(raw_cam, dict):
                    raise ValueError("Expected 'camera' object")
                rt = self.ctx.runtime
                self._send_json(
                    controls_io.write_controls_bundle(
                        controls_ini=rt.title_data_dir / "controls.ini",
                        menu_style_ini=rt.menu_style_ini,
                        controls_updates=raw_ctrl,
                        camera_updates=raw_cam,
                        profile_json=rt.profile_json,
                    )
                )
                return

            if route == "/api/saves/backup":
                body = self._read_json_body()
                label = str(body.get("label") or "")
                self._send_json(self.ctx.saves.create_backup(label=label))
                return

            if route == "/api/saves/restore":
                body = self._read_json_body()
                backup_id = str(body.get("backup_id") or "")
                self._send_json(self.ctx.saves.restore_backup(backup_id=backup_id))
                return

            if route == "/api/saves/import":
                body = self._read_json_body()
                source_id = str(body.get("source_id") or "")
                self._send_json(self.ctx.saves.import_external(source_id=source_id))
                return

            if route == "/api/crash-doctor/heal":
                body = self._read_json_body()
                action = str(body.get("action") or "heal")
                self._send_json(self.ctx.crash_doctor.heal_or_dismiss(action=action))
                return

            if route == "/api/optimize":
                self._send_json(self.ctx.crash_doctor.optimize_for_hardware())
                return

            if route == "/api/mods/install-github":
                body = self._read_json_body()
                mod_id = str(body.get("mod_id") or "")
                res = self.ctx.forge.install_github_release(mod_id)
                self._send_json(res)
                return

            if route == "/api/mods/upload":
                # Accept either raw binary upload with X-Filename header or JSON {filename, data_b64, mod_id, name}.
                ctype = (self.headers.get("Content-Type") or "").lower()
                if "application/json" in ctype:
                    body = self._read_json_body(max_bytes=int(MAX_UPLOAD_BYTES * 1.4))
                    filename = str(body.get("filename") or "")
                    b64 = str(body.get("data_b64") or "")
                    payload = base64.b64decode(b64, validate=True)
                    mod_id = body.get("mod_id")
                    name = body.get("name")
                else:
                    filename = urllib.parse.unquote(self.headers.get("X-Filename") or "upload.zip")
                    mod_id = self.headers.get("X-Mod-Id") or None
                    name = self.headers.get("X-Mod-Name") or None
                    length = int(self.headers.get("Content-Length") or "0")
                    if length <= 0 or length > MAX_UPLOAD_BYTES:
                        raise ValueError("Upload size out of allowed bounds")
                    payload = self.rfile.read(length)
                res = self.ctx.forge.install_bytes(
                    filename=filename,
                    payload=payload,
                    mod_id=str(mod_id) if mod_id else None,
                    name=str(name) if name else None,
                )
                self._send_json(res)
                return

            if route == "/api/mods/toggle":
                body = self._read_json_body()
                mod_id = str(body.get("mod_id") or "")
                enable = bool(body.get("enabled", True))
                self._send_json(self.ctx.forge.toggle_mod(mod_id, enable))
                return

            if route == "/api/mods/uninstall":
                body = self._read_json_body()
                mod_id = str(body.get("mod_id") or "")
                self._send_json(self.ctx.forge.uninstall_mod(mod_id))
                return

            if route == "/api/rpf9/upload":
                ctype = (self.headers.get("Content-Type") or "").lower()
                if "application/json" in ctype:
                    body = self._read_json_body(max_bytes=int(MAX_OVERRIDE_BYTES * 1.4))
                    rel_path = str(body.get("rel_path") or body.get("filename") or "")
                    payload = base64.b64decode(str(body.get("data_b64") or ""), validate=True)
                else:
                    rel_path = urllib.parse.unquote(self.headers.get("X-Rel-Path") or self.headers.get("X-Filename") or "")
                    length = int(self.headers.get("Content-Length") or "0")
                    if length <= 0 or length > MAX_OVERRIDE_BYTES:
                        raise ValueError("Override upload size out of allowed bounds")
                    payload = self.rfile.read(length)
                self._send_json(self.ctx.rpf9.install_override(rel_path, payload))
                return

            if route == "/api/rpf9/toggle":
                body = self._read_json_body()
                self._send_json(self.ctx.rpf9.toggle_override(str(body.get("rel_path") or ""), bool(body.get("enabled", True))))
                return

            if route == "/api/rpf9/remove":
                body = self._read_json_body()
                self._send_json(self.ctx.rpf9.remove_override(str(body.get("rel_path") or "")))
                return

            if route == "/api/opensix/launch":
                res = self.ctx.rpf9.launch_opensix()
                self._send_json(res, HTTPStatus.OK if res.get("ok") else HTTPStatus.BAD_REQUEST)
                return

            if route == "/api/vicerpf/install-addon":
                body = self._read_json_body()
                res = self.ctx.vicerpf.install_gta5_addon(
                    source_dir=str(body.get("source_dir") or ""),
                    donor=str(body.get("donor") or "banshee"),
                    name=str(body.get("name") or ""),
                    shown=str(body.get("shown") or ""),
                    colour=str(body.get("colour") or ""),
                    car=str(body.get("car") or ""),
                )
                self._send_json(res)
                return

            if route == "/api/vicerpf/uninstall":
                body = self._read_json_body()
                res = self.ctx.vicerpf.uninstall_mod(str(body.get("mod_name") or ""))
                self._send_json(res)
                return

            if route == "/api/vicerpf/launch-gui":
                res = self.ctx.vicerpf.launch_gui()
                self._send_json(res, HTTPStatus.OK if res.get("ok") else HTTPStatus.BAD_REQUEST)
                return

            if route == "/api/vicerpf/pick-folder":
                res = self.ctx.vicerpf.pick_source_folder()
                self._send_json(res, HTTPStatus.OK)
                return

            if route == "/api/vicerpf/upload-addon":
                ctype = (self.headers.get("Content-Type") or "").lower()
                if "application/json" in ctype:
                    body = self._read_json_body(max_bytes=int(MAX_ADDON_ZIP_BYTES * 1.4))
                    filename = str(body.get("filename") or "car.zip")
                    payload = base64.b64decode(str(body.get("data_b64") or ""), validate=True)
                    donor = str(body.get("donor") or "banshee")
                    name = str(body.get("name") or "")
                    shown = str(body.get("shown") or "")
                    colour = str(body.get("colour") or "")
                    car = str(body.get("car") or "")
                else:
                    filename = urllib.parse.unquote(self.headers.get("X-Filename") or "car.zip")
                    donor = urllib.parse.unquote(self.headers.get("X-Donor") or "banshee")
                    name = urllib.parse.unquote(self.headers.get("X-Addon-Name") or "")
                    shown = urllib.parse.unquote(self.headers.get("X-Addon-Shown") or "")
                    colour = urllib.parse.unquote(self.headers.get("X-Addon-Colour") or "")
                    car = urllib.parse.unquote(self.headers.get("X-Addon-Car") or "")
                    length = int(self.headers.get("Content-Length") or "0")
                    if length <= 0 or length > MAX_ADDON_ZIP_BYTES:
                        raise ValueError("Add-on archive upload size out of allowed bounds")
                    payload = self.rfile.read(length)
                res = self.ctx.vicerpf.install_gta5_addon_zip(
                    filename=filename,
                    payload=payload,
                    donor=donor,
                    name=name,
                    shown=shown,
                    colour=colour,
                    car=car,
                )
                self._send_json(res)
                return

            if route == "/api/garage":
                body = self._read_json_body()
                items = body.get("items")
                if not isinstance(items, list):
                    raise ValueError("Expected 'items' array")
                saved = config_io.write_garage(self.ctx.runtime.garage_ini, items)
                self._send_json({"ok": True, "items": saved})
                return

            if route == "/api/bookmarks":
                body = self._read_json_body()
                items = body.get("items")
                if not isinstance(items, list):
                    raise ValueError("Expected 'items' array")
                saved = config_io.write_bookmarks(self.ctx.runtime.bookmarks_ini, items)
                self._send_json({"ok": True, "items": saved})
                return

            self._send_json({"error": "Not found"}, HTTPStatus.NOT_FOUND)
        except ValueError as exc:
            self._send_json({"ok": False, "error": str(exc)}, HTTPStatus.BAD_REQUEST)
        except Exception as exc:  # noqa: BLE001
            self._send_json({"ok": False, "error": str(exc)}, HTTPStatus.INTERNAL_SERVER_ERROR)

    def _handle_sse_logs(self) -> None:
        self.send_response(HTTPStatus.OK)
        self.send_header("Content-Type", "text/event-stream; charset=utf-8")
        self.send_header("Cache-Control", "no-cache")
        self.send_header("Connection", "keep-alive")
        self.end_headers()

        seq = self.ctx.runtime.status()["log_seq"]
        try:
            init_payload = json.dumps({"lines": self.ctx.runtime.tail_logs(80), "status": self.ctx.runtime.status()})
            self.wfile.write(f"event: init\ndata: {init_payload}\n\n".encode("utf-8"))
            self.wfile.flush()
            for _ in range(120):
                seq, new_lines = self.ctx.runtime.wait_for_logs(seq, timeout=10.0)
                if new_lines:
                    payload = json.dumps({"lines": new_lines, "status": self.ctx.runtime.status()})
                    self.wfile.write(f"event: log\ndata: {payload}\n\n".encode("utf-8"))
                else:
                    payload = json.dumps({"status": self.ctx.runtime.status()})
                    self.wfile.write(f"event: ping\ndata: {payload}\n\n".encode("utf-8"))
                self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError, OSError):
            return
