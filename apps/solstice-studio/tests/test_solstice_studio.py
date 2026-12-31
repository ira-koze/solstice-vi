"""Comprehensive test suite for Solstice Studio backend, security guards & live loopback HTTP API."""

from __future__ import annotations

import io
import json
import sys
import tempfile
import threading
import unittest
import urllib.error
import urllib.request
import zipfile
from pathlib import Path

STUDIO_ROOT = Path(__file__).resolve().parent.parent
if str(STUDIO_ROOT) not in sys.path:
    sys.path.insert(0, str(STUDIO_ROOT))

import solstice_studio
from server import benchmark_lab, config_io, controls_io, crash_doctor, debug_switches, mod_forge, presets, saves_vault, vicerpf, vram_budget
from server.benchmark_lab import BenchmarkLab
from server.crash_doctor import CrashDoctor
from server.launcher import SolsticeRuntime
from server.mod_forge import ModForge
from server.saves_vault import SavesVault
from server.vicerpf import ViceRpfManager


def _make_zip(entries: dict[str, bytes]) -> bytes:
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", compression=zipfile.ZIP_DEFLATED) as zf:
        for name, data in entries.items():
            zf.writestr(name, data)
    return buf.getvalue()


class ConfigIoTests(unittest.TestCase):
    def test_sectioned_ini_preserves_comments_unknown_keys_and_strips_stale(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            p = Path(td) / "settings.ini"
            p.write_text(
                "; User custom note\n"
                "[picture]\n"
                "custom_keep = 42\n"
                "resolution = 1280x720\n"
                "water_quality = high\n"
                "\n"
                "[untested]\n"
                "async_compute_enabled = on\n"
                "user_experimental = true\n",
                encoding="utf-8",
            )
            res = config_io.write_sectioned_ini(
                p,
                {
                    "picture": {"resolution": "1920x1080", "upscaler": "fsr"},
                    "untested": {"async_compute_enabled": "off"},
                },
                remove_keys=("water_quality", "volumetrics_quality"),
            )
            self.assertEqual(res["removed"], 1)
            text = p.read_text(encoding="utf-8")
            self.assertIn("; User custom note", text)
            self.assertIn("custom_keep = 42", text)
            self.assertIn("user_experimental = true", text)
            self.assertNotIn("water_quality", text)
            parsed = config_io.read_sectioned_ini(p)
            self.assertEqual(parsed["picture"]["resolution"], "1920x1080")
            self.assertEqual(parsed["picture"]["upscaler"], "fsr")
            self.assertEqual(parsed["untested"]["async_compute_enabled"], "off")

    def test_bookmarks_roundtrip_matches_trainer_schema(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            p = Path(td) / "trainer_bookmarks.ini"
            saved = config_io.write_bookmarks(
                p,
                [
                    {"name": "Ocean|Beach\nPier", "x": 123.4567, "y": -45.5, "z": 12.0, "heading_deg": 90.25},
                    {"name": "#Starfish", "x": 1.0, "y": 2.0, "z": 3.0, "heading_deg": 0.0},
                ],
            )
            self.assertEqual(saved[0]["name"], "Ocean Beach Pier")
            loaded = config_io.read_bookmarks(p)
            self.assertEqual(len(loaded), 2)
            self.assertEqual(loaded[0]["name"], "Ocean Beach Pier")
            self.assertAlmostEqual(loaded[0]["x"], 123.457, places=3)
            self.assertEqual(loaded[1]["name"], "#Starfish")

    def test_garage_roundtrip_matches_13_field_f4_schema_and_16_cap(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            p = Path(td) / "trainer_garage.ini"
            cars = [
                {
                    "name": f"Ride {i}",
                    "model_key": f"00000000B1D95DA{i:X}",
                    "primary_paint": "0000001A",
                    "secondary_paint": "0000002B",
                    "tint": "00000003",
                    "armor": "00000005",
                    "tyres": "00000001",
                    "glass": "00000000",
                    "boost": "00000001",
                    "x": 10.5 * i,
                    "y": -20.0,
                    "z": 14.25,
                    "heading_deg": 180.0,
                }
                for i in range(1, 20)
            ]
            saved = config_io.write_garage(p, cars)
            self.assertEqual(len(saved), 16)
            lines = [ln for ln in p.read_text(encoding="utf-8").splitlines() if not ln.startswith("#")]
            self.assertEqual(len(lines), 16)
            self.assertEqual(len(lines[0].split("|")), 13)
            loaded = config_io.read_garage(p)
            self.assertEqual(len(loaded), 16)
            self.assertEqual(loaded[0]["model_key"], "00000000B1D95DA1")
            self.assertEqual(loaded[0]["primary_paint"], "0000001A")


class PresetsAndLauncherTests(unittest.TestCase):
    def test_all_seven_presets_respect_wave16_rt_fast_sim_async_compute_and_fg_contract(self) -> None:
        self.assertEqual(len(presets.REFERENCE_PRESETS), 4)
        self.assertEqual(len(presets.PRESETS), 11)
        with tempfile.TemporaryDirectory() as td:
            rt = SolsticeRuntime(Path(td) / "run", Path(td) / "cache", Path(td) / "game", Path(td) / "local")
            for p in presets.PRESETS:
                rt.apply_preset(p["id"])
                ini = config_io.read_sectioned_ini(rt.settings_ini)
                self.assertEqual(ini["untested"]["async_compute_enabled"], "off", p["id"])
                prof = config_io.read_solstice_profile(rt.profile_json)
                env = rt.build_launch_env(prof, preset_id=p["id"])
                self.assertEqual(env["DARNER_ASYNC_COMPUTE"], "0", p["id"])
                if p.get("tier") == "reference":
                    self.assertEqual(env["DARNER_FAST_SIMULATION"], "0", p["id"])
                    self.assertFalse(prof["engine"]["fast_simulation"], p["id"])
                if p["id"] in ("high_fps_rt", "high_fps_rt_balanced"):
                    self.assertEqual(ini["picture"]["frame_generation"], "off", p["id"])
                    self.assertEqual(ini["picture"]["ray_tracing"], "hardware", p["id"])
                    self.assertEqual(ini["picture"]["distant_rt_shadows"], "off", p["id"])
                    self.assertEqual(ini["picture"]["car_detail_distance"], "1.0x", p["id"])
                    self.assertEqual(ini["picture"]["tree_lod_scale"], "1.0x", p["id"])
                    self.assertEqual(ini["untested"]["bvh_quality"], "medium", p["id"])
                    self.assertEqual(ini["untested"]["global_illumination_quality"], "high", p["id"])
                    self.assertEqual(ini["untested"]["reflection_quality"], "high", p["id"])
                    self.assertEqual(ini["untested"]["pom_quality"], "high", p["id"])
                    self.assertEqual(ini["untested"]["subsurface_scatter_quality"], "high", p["id"])
                    self.assertEqual(ini["untested"]["deepsurface_quality"], "high", p["id"])
                    self.assertEqual(env["DARNER_FAST_SIMULATION"], "1", p["id"])
                    self.assertNotIn("DARNER_FSR_VERSION", env, p["id"])
                    self.assertNotIn("DARNER_FSR4_INT8", env, p["id"])
                if p["id"] != "safe_bisect":
                    self.assertEqual(env["DARNER_MESH_MULTIDRAW"], "1", p["id"])
                    self.assertEqual(env["DARNER_FG_EARLIER_DEPTH"], "1", p["id"])
                    self.assertEqual(env["DARNER_FG_CAR_FIX"], "1", p["id"])
                    self.assertEqual(env["DARNER_FG_EDGE_FIX"], "1", p["id"])
                else:
                    self.assertEqual(env["DARNER_MESH_MULTIDRAW"], "0")
                    self.assertEqual(env["DARNER_FG_EARLIER_DEPTH"], "0")
                    self.assertEqual(env["DARNER_FG_CAR_FIX"], "0")
                    self.assertEqual(env["DARNER_FG_EDGE_FIX"], "0")
                    self.assertEqual(env["DARNER_FAST_SIMULATION"], "0")
                    self.assertEqual(env["DARNER_FSR4_INT8"], "0")
                    self.assertEqual(env["DARNER_PC_RENDER_RAYS"], "0")
                    self.assertEqual(env["DARNER_D3D12_DRED"], "faults")

            # Even if profile had features ON, launching explicitly under safe_bisect forces pure baseline A/B opt-outs.
            rt.apply_preset("high_fps_rt")
            rt_prof = config_io.read_solstice_profile(rt.profile_json)
            bisect_env = rt.build_launch_env(rt_prof, preset_id="safe_bisect")
            self.assertEqual(bisect_env["DARNER_MESH_MULTIDRAW"], "0")
            self.assertEqual(bisect_env["DARNER_FG_EARLIER_DEPTH"], "0")
            self.assertEqual(bisect_env["DARNER_FG_CAR_FIX"], "0")
            self.assertEqual(bisect_env["DARNER_ASYNC_COMPUTE"], "0")
            self.assertEqual(bisect_env["DARNER_FAST_SIMULATION"], "0")
            self.assertEqual(bisect_env["DARNER_FSR4_INT8"], "0")
            # Switching back from safe_bisect to a regular preset cleanly restores FSR 4 / INT8 auto-detect.
            rt.apply_preset("safe_bisect")
            rt.apply_preset("solstice_ultra_60")
            ultra_env = rt.build_launch_env(config_io.read_solstice_profile(rt.profile_json), preset_id="solstice_ultra_60")
            self.assertNotIn("DARNER_FSR4_INT8", ultra_env)
            self.assertNotIn("DARNER_FSR_VERSION", ultra_env)

            # FSR Engine selector pins DARNER_FSR_VERSION cleanly for 3.1.6 Fast and 4.1.2 ML.
            pin_prof = config_io.read_solstice_profile(rt.profile_json)
            pin_prof["engine"]["fsr_version"] = "3.1.6"
            self.assertEqual(rt.build_launch_env(pin_prof, preset_id="high_fps_rt")["DARNER_FSR_VERSION"], "3.1.6")
            pin_prof["engine"]["fsr_version"] = "4.1.2"
            self.assertEqual(rt.build_launch_env(pin_prof, preset_id="high_fps_rt")["DARNER_FSR_VERSION"], "4.1.2")
            pin_prof["engine"]["fsr_version"] = "auto"
            self.assertNotIn("DARNER_FSR_VERSION", rt.build_launch_env(pin_prof, preset_id="high_fps_rt"))

    def test_f11_captures_listing_and_traversal_rejection(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            cache = Path(td) / "cache"
            burst = cache / "captures" / "burst_20261226_141310"
            burst.mkdir(parents=True)
            (burst / "burst.json").write_text(json.dumps({"frame_count": 2, "max_pair_jump": 0.01}), encoding="utf-8")
            (burst / "jumpiness_heatmap.png").write_bytes(b"\x89PNG\r\n\x1a\n")
            (burst / "frame_00.png").write_bytes(b"\x89PNG\r\n\x1a\n")
            (burst / "secret.txt").write_text("nope", encoding="utf-8")

            rt = SolsticeRuntime(Path(td) / "run", cache, Path(td) / "game", Path(td) / "local")
            caps = rt.list_captures()
            self.assertEqual(len(caps), 1)
            self.assertEqual(caps[0]["id"], "burst_20261226_141310")
            self.assertTrue(caps[0]["has_heatmap"])
            self.assertEqual(caps[0]["frames"], ["frame_00.png"])
            self.assertIsNotNone(rt.resolve_capture_file("burst_20261226_141310", "frame_00.png"))
            self.assertIsNone(rt.resolve_capture_file("burst_20261226_141310", "secret.txt"))
            self.assertIsNone(rt.resolve_capture_file("../etc", "frame_00.png"))
            self.assertIsNone(rt.resolve_capture_file("burst_20261226_141310", "../burst.json"))


class ModForgeTests(unittest.TestCase):
    def test_bundled_catalog_has_all_34_mods_and_expected_metadata(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            forge = ModForge(
                mods_dir=Path(td) / "mods",
                bundled_catalog_path=STUDIO_ROOT / "catalog" / "mods.json",
                external_catalog_path=Path(td) / "missing.json",
            )
            cat = forge.load_catalog()
            self.assertEqual(cat["count"], 34)
            ids = {m["id"] for m in cat["mods"]}
            self.assertEqual(len(ids), 34)
            self.assertGreaterEqual(sum(1 for m in cat["mods"] if m["one_click_github"]), 21)
            self.assertGreaterEqual(sum(1 for m in cat["mods"] if m["built_in_f4"]), 8)

    def test_pick_release_asset_honors_recommended_asset_exact_and_glob_and_skips_sdk(self) -> None:
        vicehook_assets = [
            {"name": "garage-1.2.0.zip", "browser_download_url": "https://github.com/a/b/releases/download/v1/garage-1.2.0.zip"},
            {"name": "ViceHook-0.35.0-windows-x64.zip", "browser_download_url": "https://github.com/a/b/releases/download/v1/ViceHook-0.35.0-windows-x64.zip"},
        ]
        picked_exact = ModForge._pick_release_asset(vicehook_assets, recommended_asset="ViceHook-0.35.0-windows-x64.zip")
        self.assertIsNotNone(picked_exact)
        self.assertEqual(picked_exact["name"], "ViceHook-0.35.0-windows-x64.zip")

        picked_glob = ModForge._pick_release_asset(vicehook_assets, recommended_asset="ViceHook-*-windows-x64.zip")
        self.assertIsNotNone(picked_glob)
        self.assertEqual(picked_glob["name"], "ViceHook-0.35.0-windows-x64.zip")

        vise_assets = [
            {"name": "VISE-Developer-SDK-1.0.1.zip", "browser_download_url": "https://github.com/a/b/releases/download/v1/VISE-Developer-SDK-1.0.1.zip"},
            {"name": "VISE-Runner-Bundle-1.0.1-windows-x64.zip", "browser_download_url": "https://github.com/a/b/releases/download/v1/VISE-Runner-Bundle-1.0.1-windows-x64.zip"},
        ]
        picked_fallback = ModForge._pick_release_asset(vise_assets, recommended_asset=None)
        self.assertIsNotNone(picked_fallback)
        self.assertEqual(picked_fallback["name"], "VISE-Runner-Bundle-1.0.1-windows-x64.zip")

    def test_auto_router_preserves_mod_data_asset_subdirectories(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            mods_dir = Path(td) / "mods"
            forge = ModForge(mods_dir, STUDIO_ROOT / "catalog" / "mods.json", Path(td) / "missing.json")
            # Flat mod archive (no single outer wrapper): sibling DLL + rich asset subfolder
            payload = _make_zip({
                "BriansMarina.dll": b"MZ-bm",
                "BriansMarina/textures/banner.png": b"\x89PNG",
                "BriansMarina/textures/dock.jpg": b"\xff\xd8\xff",
                "BriansMarina/audio/horn.wav": b"RIFF",
                "BriansMarina/audio/waves.ogg": b"OggS",
                "BriansMarina/data/boats.tsv": b"name\thash\n",
                "BriansMarina/anims/dock.vian": b"VIAN",
                "BriansMarina/ui/font.ttf": b"TTF",
                "BriansMarina/ui/alt.otf": b"OTF",
                "BriansMarina/data/blob.bin": b"\x00\x01",
                "BriansMarina/config.ini": b"[marina]\n",
                "BriansMarina/meta.xml": b"<m/>",
                "BriansMarina/tuning.cfg": b"a=1",
                "BriansMarina/notes.txt": b"ok",
                "BriansMarina/manifest.json": b"{}",
                "BriansMarina/props.meta": b"<p/>",
                "README.md": b"# ignored doc",
            })
            res = forge.install_bytes("BriansMarina.zip", payload, mod_id="brians-marina", name="Brian's Marina")
            self.assertTrue(res["ok"])
            expected = [
                "BriansMarina.dll",
                "BriansMarina/textures/banner.png",
                "BriansMarina/textures/dock.jpg",
                "BriansMarina/audio/horn.wav",
                "BriansMarina/audio/waves.ogg",
                "BriansMarina/data/boats.tsv",
                "BriansMarina/anims/dock.vian",
                "BriansMarina/ui/font.ttf",
                "BriansMarina/ui/alt.otf",
                "BriansMarina/data/blob.bin",
                "BriansMarina/config.ini",
                "BriansMarina/meta.xml",
                "BriansMarina/tuning.cfg",
                "BriansMarina/notes.txt",
                "BriansMarina/manifest.json",
                "BriansMarina/props.meta",
            ]
            for rel in expected:
                self.assertIn(rel, res["files"], f"missing routed asset: {rel}")
                self.assertTrue((mods_dir / rel).is_file(), f"missing file on disk: {rel}")
            self.assertNotIn("README.md", res["files"])

    def test_auto_router_toggle_and_uninstall(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            mods_dir = Path(td) / "mods"
            forge = ModForge(mods_dir, STUDIO_ROOT / "catalog" / "mods.json", Path(td) / "missing.json")
            payload = _make_zip({
                "MyPack-v1/ViceHook.dll": b"MZ-vh",
                "MyPack-v1/scripts/rewind.luau": b"return true",
                "MyPack-v1/scripts/lib/natives.luau": b"return {}",
                "MyPack-v1/plugins/custom.dll": b"MZ-plug",
                "MyPack-v1/vehicles.rpf": b"RPF9",
            })
            res = forge.install_bytes("MyPack-v1.zip", payload, mod_id="mypack", name="My Pack")
            self.assertTrue(res["ok"])
            self.assertIn("ViceHook.dll", res["files"])
            self.assertIn("scripts/rewind.luau", res["files"])
            self.assertIn("scripts/lib/natives.luau", res["files"])
            self.assertIn("plugins/custom.dll", res["files"])
            self.assertTrue(any(f.endswith("vehicles.rpf") and f.startswith("visf/") for f in res["files"]))
            self.assertTrue((mods_dir / "ViceHook.dll").is_file())
            self.assertTrue((mods_dir / "scripts" / "rewind.luau").is_file())

            # Disable moves non-destructively into mods/_disabled/mypack/
            t_off = forge.toggle_mod("mypack", False)
            self.assertFalse(t_off["enabled"])
            self.assertFalse((mods_dir / "ViceHook.dll").is_file())
            self.assertTrue((mods_dir / "_disabled" / "mypack" / "ViceHook.dll").is_file())

            # Re-enable moves everything back cleanly
            t_on = forge.toggle_mod("mypack", True)
            self.assertTrue(t_on["enabled"])
            self.assertTrue((mods_dir / "ViceHook.dll").is_file())

            # Uninstall removes tracked files cleanly
            un = forge.uninstall_mod("mypack")
            self.assertTrue(un["ok"])
            self.assertFalse((mods_dir / "ViceHook.dll").is_file())
            self.assertFalse((mods_dir / "scripts" / "rewind.luau").is_file())

    def test_zip_slip_and_ssrf_url_validation_reject_attacks(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            forge = ModForge(Path(td) / "mods", STUDIO_ROOT / "catalog" / "mods.json", Path(td) / "missing.json")
            evil_zip = _make_zip({"../../evil.dll": b"MZ"})
            with self.assertRaises(ValueError):
                forge.install_bytes("evil.zip", evil_zip)
            with self.assertRaises(ValueError):
                mod_forge._validate_https_github_url("http://github.com/org/repo")
            with self.assertRaises(ValueError):
                mod_forge._validate_https_github_url("https://127.0.0.1/secret")
            with self.assertRaises(ValueError):
                mod_forge._validate_https_github_url("https://example.com/evil.zip")


class LiveHttpApiTests(unittest.TestCase):
    def setUp(self) -> None:
        self._td = tempfile.TemporaryDirectory()
        base = Path(self._td.name)
        self.server = solstice_studio.create_server(
            runtime_dir=base / "run",
            cache_dir=base / "cache",
            game_dir=base / "game",
            port=0,
            local_app_dir=base / "local",
        )
        self.port = self.server.server_address[1]
        self.base_url = f"http://127.0.0.1:{self.port}"
        self._thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self._thread.start()

    def tearDown(self) -> None:
        self.server.shutdown()
        self.server.server_close()
        self._td.cleanup()

    def _get_json(self, path: str) -> dict:
        with urllib.request.urlopen(f"{self.base_url}{path}", timeout=5.0) as resp:
            self.assertEqual(resp.status, 200)
            return json.loads(resp.read().decode("utf-8"))

    def _post_json(self, path: str, body: dict) -> dict:
        req = urllib.request.Request(
            f"{self.base_url}{path}",
            data=json.dumps(body).encode("utf-8"),
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        with urllib.request.urlopen(req, timeout=5.0) as resp:
            self.assertEqual(resp.status, 200)
            return json.loads(resp.read().decode("utf-8"))

    def test_launcher_can_inspect_settings_without_repairing_files(self) -> None:
        rt = self.server.ctx.runtime
        rt._health_cache = (9e12, {"gpu": {"resolution": "1920x1080"}})
        rt.settings_ini.parent.mkdir(parents=True, exist_ok=True)
        original = b"[picture]\r\nresolution = 2560x1440\r\ntexture_detail = max\r\n"
        rt.settings_ini.write_bytes(original)

        snapshot = self._get_json("/api/settings?inspect=1")
        self.assertEqual(snapshot["settings"]["picture"]["resolution"], "2560x1440")
        self.assertIn("vram", snapshot)
        self.assertEqual(rt.settings_ini.read_bytes(), original)
        self.assertFalse(rt.profile_json.exists())

        # Existing clients that request normalization retain their old behavior.
        normalized = self._get_json("/api/settings")
        self.assertEqual(normalized["settings"]["picture"]["texture_detail"], "full")

    def test_end_to_end_http_endpoints(self) -> None:
        # Static UI assets served cleanly (2027 Solstice Obsidian Pro contract)
        assets: dict[str, str] = {}
        for asset in ("/", "/styles.css", "/app.js"):
            with urllib.request.urlopen(f"{self.base_url}{asset}", timeout=5.0) as resp:
                self.assertEqual(resp.status, 200)
                body_text = resp.read().decode("utf-8")
                self.assertGreater(len(body_text), 500)
                assets[asset] = body_text
        self.assertIn("solstice", assets["/"].lower())
        self.assertIn("85%", assets["/app.js"])
        self.assertIn("#07080a", assets["/styles.css"].lower())
        self.assertIn("tabular-nums", assets["/styles.css"])
        self.assertNotIn("transition: all", assets["/styles.css"].lower())

        # Presets (4 Authentic Reference + 7 specialty/diagnostic) + apply
        p = self._get_json("/api/presets")
        self.assertEqual(len(p["presets"]), 11)
        self.assertEqual(p["reference_ids"], ["xbox_series_s", "xbox_series_x", "ps5_pro", "solstice_ultra_rt"])
        applied = self._post_json("/api/presets/apply", {"preset_id": "high_fps_rt_balanced"})
        self.assertTrue(applied["ok"])

        # VRAM Budget GET & POST draft estimate (with 85% upscaler + 1440p + 2x FG deltas)
        v0 = self._get_json("/api/vram")
        self.assertEqual(v0["total_gib"], 16.0)
        self.assertIn(v0["tier"], ("safe", "caution", "spillover"))
        v_est = self._post_json(
            "/api/vram/estimate",
            {
                "settings": {
                    "picture": {"resolution": "2560x1440", "upscaler": "fsr", "upscaler_mode": "85%", "frame_generation": "2x"},
                    "untested": {"shadow_cascade_res": "4096"},
                },
                "menu_style": {"console_profile": "series_x", "hdr": "1"},
                "profile": {"engine": {"fsr4_int8": True, "fsr_rtao": "off"}},
            },
        )
        self.assertGreater(v_est["delta_mib"], 0)
        self.assertIn("pic.resolution", v_est["setting_deltas"])
        self.assertIn("pic.frame_generation", v_est["setting_deltas"])

        # Searchable Debug Switch Inspector GET / POST / validation / dry-run / reset_all
        ds0 = self._get_json("/api/debug-switches")
        self.assertTrue(ds0["ok"])
        self.assertGreaterEqual(ds0["count"], 30)
        sw_names = {s["name"] for s in ds0["switches"]}
        for req_sw in ("DARNER_DIRECT_HOME", "DARNER_REBAR_DIRECT_MODES", "DARNER_RAY_BIN_OPT", "DARNER_ANISO", "DARNER_FAST_STARTUP", "DARNER_VRR_CEILING"):
            self.assertIn(req_sw, sw_names)
        ds1 = self._post_json("/api/debug-switches", {"overrides": {"DARNER_REBAR_DIRECT_MODES": "0x20", "DARNER_FAST_STARTUP": "0"}})
        self.assertEqual(ds1["modified_count"], 2)
        dry_sw = self._post_json("/api/launch", {"preset_id": "solstice_ultra_rt", "dry_run": True})
        self.assertEqual(dry_sw["env"]["DARNER_REBAR_DIRECT_MODES"], "0x20")
        self.assertEqual(dry_sw["env"]["DARNER_FAST_STARTUP"], "0")
        bad_sw = urllib.request.Request(
            f"{self.base_url}/api/debug-switches",
            data=json.dumps({"overrides": {"NOT_DARNER": "1"}}).encode("utf-8"),
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        with self.assertRaises(urllib.error.HTTPError) as sw_err:
            urllib.request.urlopen(bad_sw, timeout=5.0)
        self.assertEqual(sw_err.exception.code, 400)
        ds_reset = self._post_json("/api/debug-switches", {"reset_all": True})
        self.assertEqual(ds_reset["modified_count"], 0)

        # Settings save + ACE / Fast Simulation / FSR 4 sync to INI files
        self._post_json(
            "/api/settings",
            {
                "settings": {"picture": {"resolution": "1920x1080"}},
                "menu_style": {"hdr": "1"},
                "profile": {
                    "active_preset": "high_fps_rt_balanced",
                    "engine": {"async_compute": True, "fast_simulation": True, "fsr_version": "3.1.6", "fsr4_int8": False, "fg_earlier_depth": True},
                },
            },
        )
        s = self._get_json("/api/settings")
        self.assertEqual(s["settings"]["untested"]["async_compute_enabled"], "on")
        self.assertEqual(s["menu_style"]["hdr"], "1")
        self.assertEqual(s["menu_style"]["fast_simulation"], "1")
        self.assertEqual(s["menu_style"]["fsr4_int8"], "0")
        self.assertEqual(s["profile"]["engine"]["fsr_version"], "3.1.6")
        self.assertTrue(s["profile"]["engine"]["async_compute"])

        # TrueKeys save + reload
        self._post_json("/api/truekeys", {"sections": {"options": {"aim_key": "Mouse2", "tap_ms": "110"}}})
        tk = self._get_json("/api/truekeys")
        self.assertEqual(tk["sections"]["options"]["tap_ms"], "110")

        # Garage & Bookmarks CRUD
        self._post_json(
            "/api/garage",
            {"items": [{"name": "Cheetah", "model_key": "00000000B1D95DA0", "x": 1.0, "y": 2.0, "z": 3.0, "heading_deg": 45.0}]},
        )
        g = self._get_json("/api/garage")
        self.assertEqual(len(g["items"]), 1)
        self.assertEqual(g["items"][0]["name"], "Cheetah")

        self._post_json(
            "/api/bookmarks",
            {"items": [{"name": "Vice Beach", "x": 100.0, "y": -50.0, "z": 10.0, "heading_deg": 90.0}]},
        )
        bm = self._get_json("/api/bookmarks")
        self.assertEqual(len(bm["items"]), 1)

        # Mods catalog + binary upload + toggle + uninstall
        mods = self._get_json("/api/mods")
        self.assertEqual(mods["count"], 34)
        up_req = urllib.request.Request(
            f"{self.base_url}/api/mods/upload",
            data=b"return { ok = true }",
            headers={"Content-Type": "application/octet-stream", "X-Filename": "sample_script.luau"},
            method="POST",
        )
        with urllib.request.urlopen(up_req, timeout=5.0) as resp:
            up = json.loads(resp.read().decode("utf-8"))
        self.assertTrue(up["ok"])
        self.assertEqual(up["files"], ["scripts/sample_script.luau"])
        self._post_json("/api/mods/toggle", {"mod_id": up["id"], "enabled": False})
        self._post_json("/api/mods/uninstall", {"mod_id": up["id"]})

        # Credits
        cred = self._get_json("/api/credits")
        self.assertGreaterEqual(len(cred["upstream"]), 15)
        self.assertTrue(any("PengVIn" in u["name"] for u in cred["upstream"]))
        self.assertTrue(any("Mothercore" in u["name"] for u in cred["upstream"]))
        self.assertTrue(any("Sunset" in u["name"] for u in cred["upstream"]))
        self.assertTrue(any("OpenSix" in u["name"] for u in cred["upstream"]))
        self.assertTrue(any("Politohh" in u["name"] for u in cred["upstream"]))
        self.assertTrue(any("44.2x BVH Unpack" in a["title"] for a in cred["architecture"]))
        self.assertTrue(any("SM 6.6 Bindless" in a["title"] for a in cred["architecture"]))
        self.assertEqual(len(cred["community_mods"]), 34)

        # RPF9 read-only explorer + OpenSix O6LITE1 zero-copy bridge + virtual override upload/toggle/remove
        game_dir = Path(self._td.name) / "game"
        mods_dir = Path(self._td.name) / "run" / "mods"
        game_dir.mkdir(parents=True, exist_ok=True)
        mods_dir.mkdir(parents=True, exist_ok=True)
        rpf_hdr = b"9FPR" + (0x360).to_bytes(4, "little") + (0x340).to_bytes(4, "little") + (0x40).to_bytes(4, "little") + b"\xAA" * 8 + (0x00047A00).to_bytes(4, "little") + (0x0150).to_bytes(4, "little")
        rpf_hdr64 = rpf_hdr + b"\x00" * 32
        common_bytes = rpf_hdr64 + b"\x00" * 64
        (game_dir / "common.rpf").write_bytes(common_bytes)
        (game_dir / "corrupt.rpf").write_bytes(b"NOPE" + b"\x00" * 32)
        # Valid O6LITE1 pack (.o6meta + .o6tail + opensix-lite.txt + .o6mod)
        meta168 = (
            b"O6LITE1\x00"
            + len(common_bytes).to_bytes(8, "little")
            + (134396069460000000).to_bytes(8, "little")
            + (64).to_bytes(8, "little")
            + (128).to_bytes(8, "little")
            + b"\x11" * 64
            + rpf_hdr64
        )
        (mods_dir / "common.o6meta").write_bytes(meta168)
        (mods_dir / "common.o6tail").write_bytes(b"\x55" * 128)
        (mods_dir / "opensix-lite.txt").write_text("redirect 1 0 0 0 0 0\n", encoding="utf-8")
        (mods_dir / "demo.o6mod").write_bytes(b"O6M")
        r0 = self._get_json("/api/rpf9")
        self.assertEqual(r0["archive_count"], 2)
        self.assertEqual(r0["valid_rpf9_count"], 1)
        self.assertEqual(r0["active_count"], 0)
        self.assertEqual(r0["opensix"]["pack_count"], 1)
        self.assertEqual(r0["opensix"]["ready_count"], 1)
        self.assertEqual(r0["opensix"]["o6mod_count"], 1)
        self.assertTrue(r0["opensix"]["has_opensix_lite_txt"])
        self.assertTrue(next(a for a in r0["archives"] if a["name"] == "common.rpf")["o6lite_active"])
        # Upload override for common.rpf -> marks retail archive overridden without touching game_dir
        ovr_req = urllib.request.Request(
            f"{self.base_url}/api/rpf9/upload",
            data=rpf_hdr + b"\xFF" * 32,
            headers={"Content-Type": "application/octet-stream", "X-Filename": "common.rpf"},
            method="POST",
        )
        with urllib.request.urlopen(ovr_req, timeout=5.0) as resp:
            ovr_res = json.loads(resp.read().decode("utf-8"))
        self.assertTrue(ovr_res["ok"])
        self.assertTrue(ovr_res["valid_rpf9"])
        r1 = self._get_json("/api/rpf9")
        self.assertEqual(r1["active_count"], 1)
        common_entry = next(a for a in r1["archives"] if a["name"] == "common.rpf")
        self.assertTrue(common_entry["overridden"])
        self.assertEqual((game_dir / "common.rpf").read_bytes(), common_bytes)
        # Toggle off -> on -> remove
        self._post_json("/api/rpf9/toggle", {"rel_path": "common.rpf", "enabled": False})
        self.assertEqual(self._get_json("/api/rpf9")["active_count"], 0)
        self._post_json("/api/rpf9/toggle", {"rel_path": "common.rpf", "enabled": True})
        self.assertEqual(self._get_json("/api/rpf9")["active_count"], 1)
        self._post_json("/api/rpf9/remove", {"rel_path": "common.rpf"})
        self.assertEqual(self._get_json("/api/rpf9")["override_count"], 0)
        # Traversal attack rejected with HTTP 400
        bad_req = urllib.request.Request(
            f"{self.base_url}/api/rpf9/upload",
            data=b"evil",
            headers={"Content-Type": "application/octet-stream", "X-Filename": "../../evil.rpf"},
            method="POST",
        )
        with self.assertRaises(urllib.error.HTTPError) as ctx_err:
            urllib.request.urlopen(bad_req, timeout=5.0)
        self.assertEqual(ctx_err.exception.code, 400)

        # True Add-On Vehicles (vicerpf) HTTP API: GET /api/vicerpf + replacer detection + validation error paths
        (mods_dir / "vicerpf_mods.dll").write_bytes(b"MZ")
        (mods_dir / "ViceHook.dll").write_bytes(b"MZ")
        parked = mods_dir / "_disabled" / "real-vehicles-replacer"
        parked.mkdir(parents=True, exist_ok=True)
        (parked / "addon_vehicles.txt").write_text("banshee | Stock\n", encoding="utf-8")
        (mods_dir / "vicerpf").mkdir(parents=True, exist_ok=True)
        (mods_dir / "vicerpf" / "mods.json").write_text(
            json.dumps({
                "mods": [
                    {"name": "gt3rs_pack", "version": "1.0", "cars": [{"name": "gt3rs", "shown": "Porsche 911 GT3 RS"}]},
                ]
            }),
            encoding="utf-8",
        )
        # While opensix-lite.txt from the OpenSix test above is present, stock_vanilla is False.
        vr_active = self._get_json("/api/vicerpf")
        self.assertFalse(vr_active["replacer"]["stock_vanilla"])
        self.assertIn("opensix-lite.txt", vr_active["replacer"]["active_markers"])
        # Removing the active replacer marker leaves only the safely-parked replacer -> 327 stock cars vanilla.
        (mods_dir / "opensix-lite.txt").unlink()
        vr = self._get_json("/api/vicerpf")
        self.assertTrue(vr["ok"])
        self.assertEqual(vr["slot_count"], 1)
        self.assertEqual(vr["slot_limit"], 23)
        self.assertEqual(vr["pool_used"], 328)
        self.assertEqual(vr["pool_limit"], 350)
        self.assertTrue(vr["loader_dll_present"])
        self.assertTrue(vr["vicehook_dll_present"])
        self.assertTrue(vr["replacer"]["parked_off"])
        self.assertTrue(vr["replacer"]["stock_vanilla"])
        self.assertEqual(vr["cars"][0]["name"], "gt3rs")

        # GPU Pass Telemetry API (empty -> populated from gpu-profile.txt + native host FPS log)
        t0 = self._get_json("/api/telemetry")
        self.assertFalse(t0["available"])
        logs_dir = Path(self._td.name) / "local" / "logs"
        logs_dir.mkdir(parents=True, exist_ok=True)
        (logs_dir / "gpu-profile.txt").write_text(
            "=== SOLSTICE GPU PASS BREAKDOWN (Top-12 over 300 frames, total 14.12 ms/frame) ===\n"
            "rank | pass group           |  ms/frame | % GPU  | calls/f\n"
            "-----+----------------------+-----------+--------+--------\n"
            "   1 | Other / Unclassified |     5.483 |  38.8% |     8.5\n"
            "   2 | RTGI                 |     2.686 |  19.0% |     3.0\n"
            "   3 | GBuffer & Geometry   |     2.184 |  15.5% |   250.9\n"
            "   4 | BVH / RT Structures  |     1.484 |  10.5% |     4.1\n",
            encoding="utf-8",
        )
        (logs_dir / "darner-play-20261228-221826-1000-native.log").write_text(
            "2026-12-28T22:26:21Z INFO darner_gpu::host: 31.5 fps, 31.8 ms/frame, 11153 draws/frame\n"
            "2026-12-28T22:26:26Z INFO darner_gpu::host: 36.4 fps, 27.4 ms/frame, 7567 draws/frame\n",
            encoding="utf-8",
        )
        t1 = self._get_json("/api/telemetry")
        self.assertTrue(t1["available"])
        self.assertEqual(t1["frames"], 300)
        self.assertAlmostEqual(t1["total_ms"], 14.12, places=2)
        self.assertAlmostEqual(t1["estimated_gpu_fps"], 70.8, places=1)
        self.assertEqual(len(t1["passes"]), 4)
        self.assertEqual(t1["passes"][1]["name"], "RTGI")
        self.assertEqual(t1["host_fps"]["fps"], 36.4)
        self.assertEqual(t1["fps_history"], [31.5, 36.4])

        # Dry-run launch preview returns exact command & DARNER_* env without spawning darner.exe
        dry = self._post_json("/api/launch", {"preset_id": "high_fps_rt", "dry_run": True})
        self.assertTrue(dry["ok"])
        self.assertTrue(dry["dry_run"])
        self.assertEqual(dry["preset"], "high_fps_rt")
        self.assertIn("DARNER_CACHE_DIR", dry["env"])
        self.assertIn("DARNER_FAST_SIMULATION", dry["env"])
        self.assertFalse(self._get_json("/api/status")["running"])

        # Invalid donor / traversal path rejected with HTTP 400
        bad_addon = urllib.request.Request(
            f"{self.base_url}/api/vicerpf/install-addon",
            data=json.dumps({"source_dir": "../escape", "donor": "banshee"}).encode("utf-8"),
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        with self.assertRaises(urllib.error.HTTPError) as addon_err:
            urllib.request.urlopen(bad_addon, timeout=5.0)
        self.assertEqual(addon_err.exception.code, 400)

        bad_gui = urllib.request.Request(
            f"{self.base_url}/api/vicerpf/launch-gui",
            data=b"{}",
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        with self.assertRaises(urllib.error.HTTPError) as gui_err:
            urllib.request.urlopen(bad_gui, timeout=5.0)
        self.assertEqual(gui_err.exception.code, 400)


class ViceRpfManagerTests(unittest.TestCase):
    def _setup_env(self, td: str) -> tuple[Path, Path, Path, Path]:
        base = Path(td)
        runtime_dir = base / "run"
        game_dir = base / "game"
        mods_dir = runtime_dir / "mods"
        src_dir = base / "gta5_car"
        (runtime_dir / "tools" / "vicerpf").mkdir(parents=True)
        (runtime_dir / "tools" / "vicerpf" / "vicerpf.exe").write_bytes(b"MZ")
        game_dir.mkdir(parents=True)
        (game_dir / "game_scarlett_master.exe").write_bytes(b"MZ")
        mods_dir.mkdir(parents=True)
        src_dir.mkdir(parents=True)
        (src_dir / "gt3rs.yft").write_bytes(b"RSC7")
        (src_dir / "vehicles.meta").write_text("<CVehicleModelInfo__InitDataList/>", encoding="utf-8")
        return runtime_dir, game_dir, mods_dir, src_dir

    def test_mods_json_load_order_dedup_slot_meter_and_malformed_safety(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            p = Path(td) / "mods.json"
            self.assertEqual(vicerpf.parse_vicerpf_mods_json(p), ([], []))
            p.write_text("{not valid json", encoding="utf-8")
            self.assertEqual(vicerpf.parse_vicerpf_mods_json(p), ([], []))

            p.write_text(
                json.dumps({
                    "mods": [
                        {
                            "name": "pack_a",
                            "version": "1.0",
                            "files": ["a", "b"],
                            "cars": [
                                {"name": "gt3rs", "shown": "Old GT3"},
                                {"name": "r34gtr", "shown": "Nissan Skyline R34"},
                            ],
                        },
                        {
                            "name": "pack_b",
                            "version": "1.1",
                            "cars": [
                                {"name": "GT3RS", "shown": "Porsche 911 GT3 RS"},
                            ],
                        },
                    ]
                }),
                encoding="utf-8",
            )
            mods, cars = vicerpf.parse_vicerpf_mods_json(p)
            self.assertEqual(len(mods), 2)
            self.assertEqual(len(cars), 2)
            self.assertEqual(cars[0], {"name": "gt3rs", "shown": "Porsche 911 GT3 RS", "mod_name": "pack_b"})
            self.assertEqual(cars[1]["name"], "r34gtr")

    def test_replacer_status_distinguishes_parked_off_from_active(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            runtime_dir, game_dir, mods_dir, _ = self._setup_env(td)
            parked = mods_dir / "_disabled" / "real-vehicles-replacer"
            parked.mkdir(parents=True)
            (parked / "levels.o6meta").write_bytes(b"O6")
            (parked / "addon_vehicles.txt").write_text("x\n", encoding="utf-8")

            mgr = ViceRpfManager(
                runtime_dir,
                game_dir,
                mods_dir,
                process_probe=lambda: [],
                runner=lambda *a, **kw: type("P", (), {"returncode": 0, "stdout": "vicerpf 0.17.0\n", "stderr": ""})(),
            )
            st0 = mgr.status()
            self.assertTrue(st0["replacer"]["stock_vanilla"])
            self.assertTrue(st0["replacer"]["parked_off"])
            self.assertEqual(len(st0["replacer"]["parked_files"]), 2)
            self.assertEqual(st0["version"], "vicerpf 0.17.0")

            # Placing an active replacer marker in mods/ flips stock_vanilla -> False.
            (mods_dir / "addon_vehicles.txt").write_text("x\n", encoding="utf-8")
            st1 = mgr.status()
            self.assertFalse(st1["replacer"]["stock_vanilla"])
            self.assertIn("addon_vehicles.txt", st1["replacer"]["active_markers"])

    def test_validation_live_game_guard_and_23_slot_cap(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            runtime_dir, game_dir, mods_dir, src_dir = self._setup_env(td)
            calls: list[list[str]] = []

            def fake_run(cmd: list[str], **kw: object) -> object:
                calls.append(list(cmd))
                return type("P", (), {"returncode": 0, "stdout": '{"ok":true}\n', "stderr": ""})()

            # Live-game guard blocks install & uninstall while game process is active.
            blocked_mgr = ViceRpfManager(
                runtime_dir,
                game_dir,
                mods_dir,
                process_probe=lambda: ["game_scarlett_master"],
                runner=fake_run,
            )
            with self.assertRaisesRegex(ValueError, "Game process is currently running"):
                blocked_mgr.install_gta5_addon(str(src_dir), donor="banshee", name="gt3rs")
            self.assertEqual(calls, [])

            mgr = ViceRpfManager(runtime_dir, game_dir, mods_dir, process_probe=lambda: [], runner=fake_run)
            with self.assertRaises(ValueError):
                mgr.install_gta5_addon(str(src_dir), donor="invalid_donor")
            with self.assertRaises(ValueError):
                mgr.install_gta5_addon(str(src_dir), donor="banshee", name="bad-name!")
            with self.assertRaises(ValueError):
                mgr.install_gta5_addon(str(src_dir), donor="banshee", name="a" * 16)
            with self.assertRaises(ValueError):
                mgr.install_gta5_addon(str(src_dir), donor="banshee", colour="GGGGGG")
            with self.assertRaises(ValueError):
                mgr.install_gta5_addon(str(game_dir), donor="banshee")
            with self.assertRaises(ValueError):
                mgr.install_gta5_addon(str(mods_dir), donor="banshee")
            empty_dir = Path(td) / "empty_car"
            empty_dir.mkdir()
            with self.assertRaises(ValueError):
                mgr.install_gta5_addon(str(empty_dir), donor="banshee")

            # Filling all 23 slots blocks further installs before invoking vicerpf.exe.
            (mods_dir / "vicerpf").mkdir(parents=True, exist_ok=True)
            (mods_dir / "vicerpf" / "mods.json").write_text(
                json.dumps({"mods": [{"name": "full_pack", "cars": [{"name": f"car_{i}"} for i in range(23)]}]}),
                encoding="utf-8",
            )
            with self.assertRaisesRegex(ValueError, "23 / 23"):
                mgr.install_gta5_addon(str(src_dir), donor="banshee", name="extra_car")
            self.assertEqual(calls, [])

    def test_two_step_install_uninstall_and_launch_gui_commands(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            runtime_dir, game_dir, mods_dir, src_dir = self._setup_env(td)
            run_cmds: list[list[str]] = []
            popen_cmds: list[list[str]] = []

            def fake_run(cmd: list[str], **kw: object) -> object:
                run_cmds.append(list(cmd))
                if cmd[1] == "--version":
                    return type("P", (), {"returncode": 0, "stdout": "vicerpf 0.17.0\n", "stderr": ""})()
                if cmd[1:3] == ["mod", "install"]:
                    (mods_dir / "vicerpf").mkdir(parents=True, exist_ok=True)
                    (mods_dir / "vicerpf" / "mods.json").write_text(
                        json.dumps({"mods": [{"name": "gt3rs", "cars": [{"name": "gt3rs", "shown": "Porsche 911 GT3 RS"}]}]}),
                        encoding="utf-8",
                    )
                if cmd[1:3] == ["mod", "uninstall"]:
                    (mods_dir / "vicerpf" / "mods.json").write_text(json.dumps({"mods": []}), encoding="utf-8")
                return type("P", (), {"returncode": 0, "stdout": '{"ok":true}\n', "stderr": ""})()

            def fake_popen(cmd: list[str], **kw: object) -> object:
                popen_cmds.append(list(cmd))
                return object()

            mgr = ViceRpfManager(
                runtime_dir,
                game_dir,
                mods_dir,
                process_probe=lambda: [],
                runner=fake_run,
                popen=fake_popen,
            )
            res = mgr.install_gta5_addon(
                source_dir=str(src_dir),
                donor="feroci",
                name="gt3rs",
                shown="Porsche 911 GT3 RS",
                colour="#e11d48",
            )
            self.assertTrue(res["ok"])
            self.assertEqual(res["status"]["slot_count"], 1)
            self.assertEqual(res["status"]["slots_remaining"], 22)
            # Verify exact 2-step CLI invocations and staging cleanup.
            self.assertEqual(run_cmds[0][1:3], ["gta5", "addon"])
            self.assertIn("--to", run_cmds[0])
            self.assertEqual(run_cmds[0][run_cmds[0].index("--to") + 1], "feroci")
            self.assertEqual(run_cmds[0][run_cmds[0].index("--name") + 1], "gt3rs")
            self.assertEqual(run_cmds[0][run_cmds[0].index("--shown") + 1], "Porsche 911 GT3 RS")
            self.assertEqual(run_cmds[0][run_cmds[0].index("--colour") + 1], "E11D48")
            self.assertEqual(run_cmds[1][1:3], ["mod", "install"])
            self.assertFalse((mods_dir / ".vicerpf_staging").exists())

            # Uninstall invokes `vicerpf mod uninstall <game> <mod_name> --mods <mods> --json`.
            un = mgr.uninstall_mod("gt3rs")
            self.assertTrue(un["ok"])
            self.assertEqual(un["status"]["slot_count"], 0)
            uninstall_cmd = next(c for c in run_cmds if c[1:3] == ["mod", "uninstall"])
            self.assertEqual(uninstall_cmd[3:5], [str(game_dir), "gt3rs"])

            # Launch GUI passes `<game_dir> --mods <mods_dir>`.
            gui = mgr.launch_gui()
            self.assertTrue(gui["ok"])
            self.assertEqual(popen_cmds[0][1:3], ["gui", str(game_dir)])
            self.assertIn("--mods", popen_cmds[0])

    def test_zip_upload_extracts_converts_cleans_up_and_rejects_zip_slip(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            runtime_dir, game_dir, mods_dir, _ = self._setup_env(td)
            run_cmds: list[list[str]] = []

            def fake_run(cmd: list[str], **kw: object) -> object:
                run_cmds.append(list(cmd))
                if cmd[1] == "--version":
                    return type("P", (), {"returncode": 0, "stdout": "vicerpf 0.17.0\n", "stderr": ""})()
                return type("P", (), {"returncode": 0, "stdout": '{"ok":true}\n', "stderr": ""})()

            mgr = ViceRpfManager(runtime_dir, game_dir, mods_dir, process_probe=lambda: [], runner=fake_run)

            # Reject zip-slip traversal inside uploaded car archive
            evil_zip = _make_zip({"../escape.yft": b"RSC7"})
            with self.assertRaisesRegex(ValueError, "Unsafe zip path"):
                mgr.install_gta5_addon_zip("evil.zip", evil_zip, donor="banshee")
            self.assertEqual(run_cmds, [])

            # Reject non-zip extension
            with self.assertRaises(ValueError):
                mgr.install_gta5_addon_zip("car.exe", b"MZ", donor="banshee")

            # Valid GTA V Legacy car .zip extracts, runs 2-step convert+install, and cleans up staging
            car_zip = _make_zip({
                "gt3rs/gt3rs.yft": b"RSC7",
                "gt3rs/vehicles.meta": b"<CVehicleModelInfo__InitDataList/>",
            })
            res = mgr.install_gta5_addon_zip("porsche_gt3rs.zip", car_zip, donor="banshee", name="gt3rs", shown="911 GT3 RS")
            self.assertTrue(res["ok"])
            self.assertEqual(run_cmds[0][1:3], ["gta5", "addon"])
            self.assertEqual(run_cmds[1][1:3], ["mod", "install"])
            self.assertFalse((runtime_dir / ".vicerpf_uploads").exists())
            self.assertFalse((mods_dir / ".vicerpf_staging").exists())


class TelemetryAndDryRunTests(unittest.TestCase):
    def test_gpu_telemetry_picks_latest_window_and_live_ring_priority(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            base = Path(td)
            rt = SolsticeRuntime(base / "run", base / "cache", base / "game", local_app_dir=base / "local")
            logs = base / "local" / "logs"
            logs.mkdir(parents=True)
            (logs / "gpu-profile.txt").write_text(
                "=== SOLSTICE GPU PASS BREAKDOWN (Top-12 over 300 frames, total 18.50 ms/frame) ===\n"
                "   1 | RTGI                 |     9.000 |  48.6% |     3.0\n"
                "\n"
                "=== SOLSTICE GPU PASS BREAKDOWN (Top-12 over 300 frames, total 12.00 ms/frame) ===\n"
                "graphics queue: busy 11.40 ms / span 16.00 ms (idle 4.60 ms) | 100% of 32 gfx kinds = 12.00 ms (list overlap +0.60 ms)\n"
                "rank | pass group           |  ms/frame | % GPU  | calls/f\n"
                "-----+----------------------+-----------+--------+--------\n"
                "   1 | RTGI                 |     4.000 |  33.3% |     3.0\n"
                "   2 | GBuffer & Geometry   |     3.000 |  25.0% |   210.0\n"
                "--- ACE Async Compute Queue (concurrent, NOT in graphics total): busy 1.50 ms / span 16.00 ms | idle 14.50 ms (90.6%) | 2 kinds (1.50 ms) ---\n"
                "   1 | BVH / RT Structures  |     1.500 | 100.0% |     4.0\n",
                encoding="utf-8",
            )
            t_file = rt.read_gpu_telemetry()
            self.assertTrue(t_file["available"])
            self.assertEqual(t_file["window_count"], 2)
            self.assertAlmostEqual(t_file["total_ms"], 12.0, places=2)
            self.assertEqual(len(t_file["passes"]), 2)
            self.assertEqual(t_file["gfx_queue"]["busy_ms"], 11.4)
            self.assertEqual(t_file["ace_queue"]["idle_pct"], 90.6)
            self.assertEqual(len(t_file["ace_passes"]), 1)
            self.assertEqual(t_file["ace_passes"][0]["name"], "BVH / RT Structures")

            # Live in-memory stream takes priority over older disk gpu-profile.txt
            rt._append_log("=== SOLSTICE GPU PASS BREAKDOWN (Top-12 over 300 frames, total 9.50 ms/frame) ===")
            rt._append_log("   1 | Post / FSR Upscale   |     0.770 |   8.1% |     1.0")
            t_live = rt.read_gpu_telemetry()
            self.assertEqual(t_live["source"], "live stream")
            self.assertAlmostEqual(t_live["total_ms"], 9.5, places=2)
            self.assertEqual(t_live["passes"][0]["name"], "Post / FSR Upscale")


class VramBudgetAndDebugSwitchesTests(unittest.TestCase):
    def test_four_reference_presets_hit_target_vram_envelopes_and_fast_sim_off(self) -> None:
        envelopes = {
            "xbox_series_s": (6.4, 7.2),
            "xbox_series_x": (9.5, 10.5),
            "ps5_pro": (10.4, 11.8),
            "solstice_ultra_rt": (11.0, 12.6),
        }
        for p in presets.REFERENCE_PRESETS:
            self.assertIn(p["id"], envelopes)
            self.assertEqual(p["picture"]["resolution"], "1920x1080", p["id"])
            self.assertIn(p["picture"]["texture_detail"], ("full", "1 level down", "2 levels down"), p["id"])
            self.assertFalse(p["engine"]["fast_simulation"], p["id"])
            self.assertEqual(p["menu"]["fast_simulation"], "0", p["id"])
            bundle = {
                "settings": {"picture": p["picture"], "untested": p["untested"]},
                "menu_style": p["menu"],
                "profile": {"engine": p["engine"]},
            }
            ev = vram_budget.evaluate_vram_budget(bundle, bundle, total_mib=16384)
            lo, hi = envelopes[p["id"]]
            self.assertGreaterEqual(ev["predicted_gib"], lo, p["id"])
            self.assertLessEqual(ev["predicted_gib"], hi, p["id"])
            self.assertEqual(ev["tier"], "safe", p["id"])

    def test_vram_thresholds_amber_red_wddm_and_85pct_upscaler_delta(self) -> None:
        base = {
            "settings": {
                "picture": {"resolution": "1920x1080", "upscaler": "fsr", "upscaler_mode": "quality", "frame_generation": "off", "ray_tracing": "hardware", "texture_detail": "full", "draw_distance": "100%", "crowd_density": "85%", "traffic_density": "85%"},
                "untested": {"global_illumination_quality": "high", "reflection_quality": "high", "bvh_quality": "medium", "rt_directional_shadows": "low", "rt_local_shadows": "low", "shadow_cascade_res": "2048", "texture_streaming_quality": "ultra"},
            },
            "menu_style": {"console_profile": "series_x", "hdr": "0"},
            "profile": {"engine": {"fsr_rtao": "off", "fsr4_int8": True}},
        }
        draft_85 = json.loads(json.dumps(base))
        draft_85["settings"]["picture"]["upscaler_mode"] = "85%"
        ev85 = vram_budget.evaluate_vram_budget(base, draft_85, total_mib=16384)
        self.assertGreater(ev85["delta_mib"], 0)
        self.assertGreater(ev85["setting_deltas"]["pic.upscaler_mode"], 0)

        # Amber caution tier (82..93%)
        amber = json.loads(json.dumps(base))
        amber["settings"]["picture"].update({"resolution": "3840x2160", "upscaler_mode": "85%", "frame_generation": "2x", "texture_detail": "full", "shadow_cascade_res": "4096"})
        amber["menu_style"]["hdr"] = "1"
        ev_amber = vram_budget.evaluate_vram_budget(base, amber, total_mib=16384)
        self.assertEqual(ev_amber["tier"], "caution")
        self.assertTrue(ev_amber["wddm_warning"])

        # Red WDDM spillover tier (>93%)
        red = json.loads(json.dumps(amber))
        red["settings"]["picture"].update({"upscaler_mode": "native", "frame_generation": "4x", "distant_rt_shadows": "on"})
        ev_red = vram_budget.evaluate_vram_budget(base, red, total_mib=16384)
        self.assertEqual(ev_red["tier"], "spillover")
        self.assertIn("WDDM", ev_red["wddm_warning"])

    def test_debug_switch_validation_prunes_defaults_and_rejects_bad_keys(self) -> None:
        cleaned = debug_switches.validate_debug_env({
            "DARNER_DIRECT_HOME": "1",  # equals default -> pruned
            "DARNER_REBAR_DIRECT_MODES": "0x20",  # non-default -> kept
            "DARNER_CUSTOM_FLAG": "42",
        })
        self.assertNotIn("DARNER_DIRECT_HOME", cleaned)
        self.assertEqual(cleaned["DARNER_REBAR_DIRECT_MODES"], "0x20")
        self.assertEqual(cleaned["DARNER_CUSTOM_FLAG"], "42")
        with self.assertRaises(ValueError):
            debug_switches.validate_debug_env({"PATH": "C:\\evil"})
        with self.assertRaises(ValueError):
            debug_switches.validate_debug_env({"DARNER_DIRECT_HOME": "1\nEVIL=1"})

    def test_apply_preset_matches_1080p_and_1440p_display_resolution(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            rt_1080 = SolsticeRuntime(Path(td) / "r1", Path(td) / "c1", Path(td) / "g1", Path(td) / "l1")
            rt_1080._health_cache = (9e12, {"gpu": {"resolution": "1920x1080", "vram_mib": 16384}})
            res_u = rt_1080.apply_preset("solstice_ultra_rt")
            ini_u = config_io.read_sectioned_ini(rt_1080.settings_ini)
            menu_u = config_io.read_flat_ini(rt_1080.menu_style_ini)
            self.assertEqual(ini_u["picture"]["resolution"], "1920x1080")
            self.assertEqual(ini_u["picture"]["upscaler_mode"], "native")
            self.assertEqual(ini_u["picture"]["frame_rate"], "162")
            self.assertEqual(menu_u["engine"], "native")
            self.assertEqual(res_u["display_resolution"], "1920x1080")

            rt_1080.apply_preset("ps5_pro")
            ini_p = config_io.read_sectioned_ini(rt_1080.settings_ini)
            self.assertEqual(ini_p["picture"]["resolution"], "1920x1080")
            self.assertEqual(ini_p["picture"]["upscaler_mode"], "ultra quality")

            rt_1440 = SolsticeRuntime(Path(td) / "r2", Path(td) / "c2", Path(td) / "g2", Path(td) / "l2")
            rt_1440._health_cache = (9e12, {"gpu": {"resolution": "2560x1440", "vram_mib": 16384}})
            rt_1440.apply_preset("solstice_ultra_rt")
            ini_u2 = config_io.read_sectioned_ini(rt_1440.settings_ini)
            self.assertEqual(ini_u2["picture"]["resolution"], "2560x1440")
            self.assertEqual(ini_u2["picture"]["upscaler_mode"], "85%")

            rt_4k = SolsticeRuntime(Path(td) / "r3", Path(td) / "c3", Path(td) / "g3", Path(td) / "l3")
            rt_4k._health_cache = (9e12, {"gpu": {"resolution": "3840x2160", "vram_mib": 16384}})
            rt_4k.apply_preset("solstice_ultra_rt")
            ini_u3 = config_io.read_sectioned_ini(rt_4k.settings_ini)
            self.assertEqual(ini_u3["picture"]["resolution"], "3840x2160")
            self.assertEqual(ini_u3["picture"]["upscaler_mode"], "85%")

            # Global preset definition defaults to safe 1080p and remains untouched.
            self.assertEqual(presets.get_preset("solstice_ultra_rt")["picture"]["resolution"], "1920x1080")

    def test_all_presets_use_only_canonical_darner_game_choices(self) -> None:
        valid_td = {"default", "full", "1 level down", "2 levels down"}
        valid_casc = {"2048", "3072", "4096"}
        valid_qual = {"low", "medium", "high", "ultra"}
        valid_density = {"0%", "10%", "25%", "40%", "50%", "65%", "75%", "85%", "100%", "125%", "150%"}
        valid_draw = {"50%", "60%", "70%", "75%", "80%", "90%", "100%", "110%", "120%", "125%", "130%", "140%", "150%", "200%", "250%"}
        valid_lod = {"1.0x", "1.25x", "1.5x", "1.75x", "2.0x"}
        for p in presets.PRESETS:
            pic = p["picture"]
            unt = p["untested"]
            self.assertIn(pic.get("texture_detail", "full"), valid_td, p["id"])
            self.assertNotIn("shadow_cascade_res", unt, p["id"])
            if "shadow_cascade_res" in pic:
                self.assertIn(pic["shadow_cascade_res"], valid_casc, p["id"])
            if "draw_distance" in pic:
                self.assertIn(pic["draw_distance"], valid_draw, p["id"])
            if "crowd_density" in pic:
                self.assertIn(pic["crowd_density"], valid_density, p["id"])
            if "traffic_density" in pic:
                self.assertIn(pic["traffic_density"], valid_density, p["id"])
            if "tree_lod_scale" in pic:
                self.assertIn(pic["tree_lod_scale"], valid_lod, p["id"])
            for qk in ("global_illumination_quality", "reflection_quality", "bvh_quality", "rt_directional_shadows", "rt_local_shadows"):
                if qk in unt:
                    self.assertIn(unt[qk], valid_qual, f"{p['id']}.{qk}")

    def test_auto_heal_repairs_texture_detail_aliases_and_oversized_resolution(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            rt = SolsticeRuntime(Path(td) / "run", Path(td) / "cache", Path(td) / "game", Path(td) / "local")
            rt._health_cache = (9e12, {"gpu": {"resolution": "1920x1080", "vram_mib": 16384}})
            rt.settings_ini.parent.mkdir(parents=True, exist_ok=True)
            rt.settings_ini.write_text(
                "; preserve me\n"
                "[picture]\n"
                "resolution = 2560x1440\n"
                "texture_detail = max\n"
                "\n"
                "[untested]\n"
                "shadow_cascade_res = 1024\n"
                "rt_local_shadows = off\n",
                encoding="utf-8",
            )
            res = rt.heal_settings_ini()
            self.assertTrue(res["healed"])
            ini = config_io.read_sectioned_ini(rt.settings_ini)
            self.assertEqual(ini["picture"]["resolution"], "1920x1080")
            self.assertEqual(ini["picture"]["texture_detail"], "full")
            self.assertEqual(ini["picture"]["shadow_cascade_res"], "2048")
            self.assertNotIn("shadow_cascade_res", ini["untested"])
            self.assertEqual(ini["untested"]["rt_local_shadows"], "low")
            self.assertIn("; preserve me", rt.settings_ini.read_text(encoding="utf-8"))
            self.assertFalse(rt.heal_settings_ini()["healed"])

    def test_launch_game_waits_for_inflight_native_card_probe(self) -> None:
        import time
        from unittest import mock

        with tempfile.TemporaryDirectory() as td:
            base = Path(td)
            run_dir = base / "run"
            game_dir = base / "game"
            run_dir.mkdir()
            game_dir.mkdir()
            (run_dir / "darner.exe").write_bytes(b"MZ")
            (game_dir / "game_scarlett_master.exe").write_bytes(b"MZ")

            rt = SolsticeRuntime(run_dir, base / "cache", game_dir, base / "local")
            rt._health_cache = (9e12, {"gpu": {"resolution": "1920x1080", "vram_mib": 16384}})
            rt.settings_ini.parent.mkdir(parents=True, exist_ok=True)
            rt.settings_ini.write_text("[picture]\nresolution = 2560x1440\ntexture_detail = max\n", encoding="utf-8")
            inflight = threading.Event()
            rt._native_card_inflight = inflight

            def _finish_probe() -> None:
                time.sleep(0.08)
                inflight.set()

            t = threading.Thread(target=_finish_probe, daemon=True)
            t.start()

            seen_probe_done: list[bool] = []
            seen_env: list[dict[str, str]] = []

            class _DummyProc:
                pid = 4242
                stdout = None
                returncode = 0

                def poll(self) -> int | None:
                    return 0

                def wait(self) -> int:
                    return 0

            def _fake_popen(cmd: list[str], **kw: object) -> _DummyProc:
                seen_probe_done.append(inflight.is_set())
                seen_env.append(dict(kw.get("env") or {}))  # type: ignore[arg-type]
                return _DummyProc()

            with mock.patch("server.launcher.subprocess.Popen", side_effect=_fake_popen):
                res = rt.launch_game()
            t.join(timeout=2.0)
            self.assertTrue(res["ok"])
            self.assertEqual(seen_probe_done, [True])
            self.assertNotIn("DARNER_ENGINE", seen_env[0])
            healed_ini = config_io.read_sectioned_ini(rt.settings_ini)
            self.assertEqual(healed_ini["picture"]["resolution"], "1920x1080")
            self.assertEqual(healed_ini["picture"]["texture_detail"], "full")


class Wave27BackendFeaturesTests(unittest.TestCase):
    def test_saves_vault_slots_backup_restore_external_import_and_guards(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            base = Path(td)
            run_dir = base / "run"
            saves_dir = run_dir / "data" / "7952987A" / "saves"
            cache_dir = base / "cache"
            ext_dir = base / "vodka-run" / "data" / "7952987A" / "saves"

            # Populate Xbox TitleStorage save hierarchy (1 profile + 1 save slot).
            prof_v = saves_dir / "0009000000000001" / "00000000-0000-0000-0000-00007952987a" / "Player~333dc56d" / "v31"
            slot_v = saves_dir / "0009000000000001" / "00000000-0000-0000-0000-00007952987a" / "SARC0000~f3a9b4e1" / "v1"
            prof_v.mkdir(parents=True)
            slot_v.mkdir(parents=True)
            (prof_v / "0").write_bytes(b"PLAYER_PROFILE_V1")
            (prof_v / "manifest").write_bytes(b"M1")
            (slot_v / "0").write_bytes(b"SAVE_SLOT_ORIGINAL" * 10)

            # Populate external port save directory (outside runtime_dir).
            ext_slot = ext_dir / "0009000000000001" / "00000000-0000-0000-0000-00007952987a" / "SARC0007~deadbeef" / "v2"
            ext_slot.mkdir(parents=True)
            (ext_slot / "0").write_bytes(b"EXTERNAL_VODKA_SAVE" * 8)
            (ext_slot / "manifest").write_bytes(b"EXT_M")

            running = False
            vault = SavesVault(
                runtime_dir=run_dir,
                saves_dir=saves_dir,
                cache_dir=cache_dir,
                is_runtime_running=lambda: running,
                external_roots=[
                    ("VODKA Sibling Runtime", ext_dir),
                    ("Self Runtime Should Be Excluded", saves_dir),
                ],
            )

            # 1. Read-only GET status discovers slots & external source without creating backup_dir.
            st0 = vault.status()
            self.assertTrue(st0["ok"])
            self.assertFalse(cache_dir.exists())
            self.assertEqual(st0["total_files"], 3)
            self.assertEqual(len(st0["slots"]), 2)
            kinds = {s["id"]: s["kind"] for s in st0["slots"]}
            self.assertEqual(kinds["Player"], "profile")
            self.assertEqual(kinds["SARC0000"], "slot")
            self.assertEqual(len(st0["external_sources"]), 1)
            ext_source_id = st0["external_sources"][0]["id"]
            self.assertEqual(st0["external_sources"][0]["files_count"], 2)

            # 2. Manual backup copies exact save tree cleanly.
            b_res = vault.create_backup(label="Before Mission 5")
            self.assertTrue(b_res["ok"])
            b1_id = b_res["backup"]["id"]
            self.assertIn("before-mission-5", b1_id)
            self.assertEqual(b_res["backup"]["files_count"], 3)
            self.assertEqual(len(b_res["saves"]["backups"]), 1)

            # 3. Mutate live saves, then restore backup -> creates automatic pre-restore backup first.
            (slot_v / "0").write_bytes(b"CORRUPTED")
            running = True
            with self.assertRaisesRegex(ValueError, "running"):
                vault.restore_backup(b1_id)
            with self.assertRaisesRegex(ValueError, "running"):
                vault.import_external(ext_source_id)
            running = False

            with self.assertRaises(ValueError):
                vault.restore_backup("../evil")

            r_res = vault.restore_backup(b1_id)
            self.assertTrue(r_res["ok"])
            self.assertIn("pre-restore", r_res["pre_backup_id"])
            self.assertEqual((slot_v / "0").read_bytes(), b"SAVE_SLOT_ORIGINAL" * 10)
            self.assertEqual(len(r_res["saves"]["backups"]), 2)

            # 4. External import creates automatic pre-import backup and imports external saves cleanly.
            imp = vault.import_external(ext_source_id)
            self.assertTrue(imp["ok"])
            self.assertIn("pre-import", imp["pre_backup_id"])
            self.assertEqual(imp["imported_files"], 2)
            self.assertEqual(imp["saves"]["total_files"], 2)
            self.assertEqual(imp["saves"]["slots"][0]["id"], "SARC0007")

    def test_controls_io_reads_defaults_preserves_comments_and_validates(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            base = Path(td)
            ctrl_ini = base / "controls.ini"
            menu_ini = base / "menu_style.ini"
            prof_json = base / "solstice_profile.json"

            # Defaults when files don't exist yet.
            b0 = controls_io.read_controls_bundle(ctrl_ini, menu_ini, prof_json)
            self.assertTrue(b0["ok"])
            self.assertEqual(set(b0["controls"].keys()), set(controls_io.DEFAULT_CONTROLS.keys()))
            self.assertEqual(set(b0["camera"].keys()), set(controls_io.DEFAULT_CAMERA.keys()))
            self.assertGreaterEqual(len(b0["shortcuts"]), 10)

            ctrl_ini.write_text("# user binding\njump = Space\nsensitivity = 1.25\n", encoding="utf-8")
            menu_ini.write_text("; menu comment\nengine = native\nprompts = xbox\n", encoding="utf-8")

            updated = controls_io.write_controls_bundle(
                ctrl_ini,
                menu_ini,
                controls_updates={
                    "sensitivity": 1.5,
                    "aim_sensitivity": "0.65",
                    "mouse_linear_look": True,
                    "tk_steer_ramp_ms": 160,
                    "lt_strength": 85,
                    "lmb_melee": "x",
                },
                camera_updates={
                    "pc_controls": "truekeys",
                    "prompts": "keys",
                    "third_person_fov": "+15",
                    "vehicle_fov": "+20",
                    "first_person_vehicle_fov": "95",
                    "vehicle_speed_fov": 8,
                },
                profile_json=prof_json,
            )
            self.assertEqual(updated["controls"]["sensitivity"], "1.5")
            self.assertEqual(updated["controls"]["aim_sensitivity"], "0.65")
            self.assertEqual(updated["controls"]["tk_steer_ramp_ms"], "160")
            self.assertEqual(updated["controls"]["lt_strength"], "85")
            self.assertEqual(updated["controls"]["lmb_melee"], "x")
            self.assertEqual(updated["camera"]["prompts"], "keys")
            self.assertEqual(updated["camera"]["third_person_fov"], "+15")
            self.assertEqual(updated["camera"]["vehicle_fov"], "+20")
            self.assertEqual(updated["camera"]["first_person_vehicle_fov"], "95")
            self.assertEqual(updated["camera"]["vehicle_speed_fov"], "8")

            # Comments and unrelated keys preserved in both files.
            self.assertIn("# user binding", ctrl_ini.read_text(encoding="utf-8"))
            self.assertIn("jump = Space", ctrl_ini.read_text(encoding="utf-8"))
            self.assertIn("; menu comment", menu_ini.read_text(encoding="utf-8"))
            self.assertIn("engine = native", menu_ini.read_text(encoding="utf-8"))

            # Profile FOV synced cleanly.
            prof = config_io.read_solstice_profile(prof_json)
            self.assertEqual(prof["fov"]["third_person_fov"], "+15")
            self.assertEqual(prof["fov"]["vehicle_fov"], "+20")
            self.assertEqual(prof["fov"]["vehicle_speed_fov"], 8)

            with self.assertRaises(ValueError):
                controls_io.write_controls_bundle(ctrl_ini, menu_ini, controls_updates={"lt_strength": 999})
            with self.assertRaises(ValueError):
                controls_io.write_controls_bundle(ctrl_ini, menu_ini, camera_updates={"prompts": "nintendo"})

    def test_benchmark_lab_parses_native_logs_dedups_wrappers_and_caches(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            logs = Path(td) / "logs"
            logs.mkdir()
            # Wrapper log + paired native log for session 1 (wrapper must be skipped!).
            (logs / "darner-play-20261228-221826-30264.log").write_text("wrapper boot\n", encoding="utf-8")
            (logs / "darner-play-20261228-221826-30264-native.log").write_text(
                "2026-12-28T22:18:38.000000Z INFO darner_pc::start: the game's PC version\n"
                "2026-12-28T22:18:43.000000Z INFO darner_pc::render::fsr: FSR: made for at most [1280, 720] to [1920, 1080], marks 0x29: FSR 4.1.2 (optimal_mip_bias=-1.08)\n"
                "2026-12-28T22:19:00.000000Z INFO darner_pc::render::frames: 60.0 fps, 16.7 ms a frame, the longest 17.4 ms; 9840 of 15569 MiB on the card\n"
                "2026-12-28T22:19:05.000000Z INFO darner_pc::render::frames: 72.0 fps, 13.9 ms a frame, the longest 15.2 ms; 10420 of 15569 MiB on the card\n"
                "2026-12-28T22:26:29.000000Z INFO darner_pc::render::hooks: PC renderer: 18000 frames, 471 s; 9 contexts, 0 panics\n"
                "2026-12-28T22:26:29.500000Z INFO darner_pc::system::ending: the game ends: the window was closed\n",
                encoding="utf-8",
            )
            # Session 2 with device-removed crash marker.
            (logs / "darner-play-20261229-202836-1608-native.log").write_text(
                "2026-12-29T20:28:36.000000Z INFO darner_pc::start: the game's PC version\n"
                "2026-12-29T20:29:10.000000Z INFO darner_pc::render::frames: 58.0 fps, 17.2 ms a frame, the longest 24.0 ms; 11200 of 15569 MiB on the card\n"
                "2026-12-29T20:29:36.000000Z ERROR darner_pc::system::ending: host GPU device removed (0x887A0006)\n",
                encoding="utf-8",
            )

            lab = BenchmarkLab(logs)
            s1 = lab.summary()
            self.assertTrue(s1["ok"])
            self.assertEqual(s1["total_sessions"], 2)
            self.assertEqual(s1["total_playtime_seconds"], 471 + 60)
            self.assertAlmostEqual(s1["best_avg_fps"], 66.0, places=1)
            by_id = {r["id"]: r for r in s1["runs"]}
            r_clean = by_id["20261228-221826-30264"]
            self.assertEqual(r_clean["engine"], "native")
            self.assertEqual(r_clean["frames"], 18000)
            self.assertEqual(r_clean["duration_seconds"], 471)
            self.assertEqual(r_clean["resolution"], "1920x1080")
            self.assertEqual(r_clean["render_resolution"], "1280x720")
            self.assertEqual(r_clean["upscaler"], "FSR 4.1.2")
            self.assertEqual(r_clean["vram_peak_mib"], 10420)
            self.assertTrue(r_clean["clean_exit"])
            self.assertEqual(r_clean["fps_samples"], [60.0, 72.0])
            self.assertFalse(by_id["20261229-202836-1608"]["clean_exit"])

            # Second call hits `(mtime_ns, size)` cache cleanly.
            s2 = lab.summary()
            self.assertEqual(s2["total_sessions"], 2)

    def test_crash_doctor_and_1click_optimizer_and_http_routes(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            base = Path(td)
            rt = SolsticeRuntime(base / "run", base / "cache", base / "game", base / "local")
            rt._health_cache = (9e12, {"gpu": {"resolution": "1920x1080", "refresh_hz": 165, "vram_mib": 16384}})
            rt.title_data_dir.mkdir(parents=True, exist_ok=True)
            rt.settings_ini.write_text("[picture]\nresolution = 2560x1440\ntexture_detail = max\n", encoding="utf-8")
            (rt.title_data_dir / "crashes.log").write_text(
                "unix time 1798313700, process 49056\n"
                "larp: host GPU failure: a present (0x887A0005); the card's device is gone (0x887A0006); it could not read 0x84dd4d000\n",
                encoding="utf-8",
            )

            doc = CrashDoctor(rt, refresh_probe=lambda: 165)
            st = doc.status()
            self.assertTrue(st["ok"])
            self.assertTrue(st["has_recent_crash"])
            self.assertEqual(st["latest"]["kind"], "gpu_device_removed")
            self.assertEqual(st["latest"]["code"], "0x887A0006")
            self.assertFalse(st["latest"]["dismissed"])

            healed = doc.heal_or_dismiss("heal")
            self.assertTrue(healed["ok"])
            self.assertTrue(healed["healed"]["healed"])
            self.assertFalse(healed["crash_doctor"]["has_recent_crash"])
            self.assertTrue(healed["crash_doctor"]["latest"]["dismissed"])

            opt = doc.optimize_for_hardware()
            self.assertTrue(opt["ok"])
            self.assertEqual(opt["applied_preset"], "solstice_ultra_rt")
            self.assertEqual(opt["display"], "1920x1080")
            self.assertEqual(opt["refresh_hz"], 165)
            self.assertEqual(opt["target_fps_cap"], "162")
            self.assertLess(opt["predicted_vram_gib"], 13.5)
            ini_after = config_io.read_sectioned_ini(rt.settings_ini)
            menu_after = config_io.read_flat_ini(rt.menu_style_ini)
            self.assertEqual(ini_after["picture"]["resolution"], "1920x1080")
            self.assertEqual(ini_after["picture"]["upscaler_mode"], "85%")
            self.assertEqual(ini_after["picture"]["frame_rate"], "162")
            self.assertEqual(ini_after["picture"]["texture_detail"], "full")
            self.assertEqual(menu_after["tearing"], "1")
            self.assertEqual(menu_after["fast_simulation"], "0")

            # Live HTTP server check for all new Wave 27 endpoints.
            srv = solstice_studio.create_server(base / "run", base / "cache", base / "game", port=0, local_app_dir=base / "local")
            srv.ctx.crash_doctor = CrashDoctor(srv.ctx.runtime, refresh_probe=lambda: 165)
            srv.ctx.runtime._health_cache = (9e12, {"gpu": {"resolution": "1920x1080", "refresh_hz": 165, "vram_mib": 16384}})
            t = threading.Thread(target=srv.serve_forever, daemon=True)
            t.start()
            try:
                url = f"http://127.0.0.1:{srv.server_address[1]}"
                for ep in ("/api/saves", "/api/controls", "/api/benchmarks", "/api/crash-doctor"):
                    with urllib.request.urlopen(f"{url}{ep}", timeout=5.0) as resp:
                        self.assertEqual(resp.status, 200)
                        data = json.loads(resp.read().decode("utf-8"))
                        self.assertTrue(data["ok"], ep)

                for ep, body in (
                    ("/api/controls", {"controls": {"sensitivity": "1.25"}, "camera": {"third_person_fov": "+12"}}),
                    ("/api/saves/backup", {"label": "HTTP Test"}),
                    ("/api/crash-doctor/heal", {"action": "dismiss"}),
                    ("/api/optimize", {}),
                ):
                    req = urllib.request.Request(
                        f"{url}{ep}",
                        data=json.dumps(body).encode("utf-8"),
                        headers={"Content-Type": "application/json"},
                        method="POST",
                    )
                    with urllib.request.urlopen(req, timeout=5.0) as resp:
                        self.assertEqual(resp.status, 200)
                        data = json.loads(resp.read().decode("utf-8"))
                        self.assertTrue(data["ok"], ep)
            finally:
                srv.shutdown()
                srv.server_close()

    def test_stop_game_tracks_and_stops_detached_native_darner_child(self) -> None:
        from unittest import mock
        from server import launcher as launcher_mod

        with tempfile.TemporaryDirectory() as td:
            base = Path(td)
            rt = SolsticeRuntime(base / "run", base / "cache", base / "game", base / "local")
            native_exe = str(rt.runtime_dir / "native" / "darner.exe")
            live_pids: list[tuple[int, str]] = [(42424, native_exe)]
            wm_closed: list[set[int]] = []
            terminated: list[int] = []

            def fake_find(_dir: Path) -> list[tuple[int, str]]:
                return list(live_pids)

            def fake_wm_close(pids: set[int]) -> int:
                wm_closed.append(set(pids))
                return 1

            def fake_term(pid: int, wait_ms: int = 2000) -> bool:
                terminated.append(pid)
                live_pids[:] = [(p, path) for p, path in live_pids if p != pid]
                return True

            with (
                mock.patch.object(launcher_mod, "_find_darner_pids_in_dir", side_effect=fake_find),
                mock.patch.object(launcher_mod, "_send_wm_close_to_pids", side_effect=fake_wm_close),
                mock.patch.object(launcher_mod, "_terminate_windows_pid", side_effect=fake_term),
            ):
                # Outer wrapper exited (`self._proc` is None), yet inner `native\darner.exe` is alive.
                st = rt.status()
                self.assertTrue(st["running"])
                self.assertEqual(st["pid"], 42424)
                self.assertEqual(st["pids"], [42424])

                # Duplicate launch must be rejected while child process is running.
                dup = rt.launch_game()
                self.assertFalse(dup["ok"])
                self.assertIn("already running", dup["error"].lower())

                # Stop Game sends WM_CLOSE, falls back to TerminateProcess, and reports running=False.
                res = rt.stop_game()
                self.assertTrue(res["ok"])
                self.assertTrue(res["stopped"])
                self.assertEqual(res["stopped_pids"], [42424])
                self.assertEqual(wm_closed, [{42424}])
                self.assertEqual(terminated, [42424])
                self.assertFalse(res["status"]["running"])
                self.assertIsNone(res["status"]["pid"])
                self.assertEqual(res["status"]["pids"], [])

                # Subsequent stop_game when nothing is running returns stopped=False cleanly.
                again = rt.stop_game()
                self.assertTrue(again["ok"])
                self.assertFalse(again["stopped"])
                self.assertEqual(again["stopped_pids"], [])


if __name__ == "__main__":
    unittest.main()
