"""Solstice Mod Forge — 34-mod catalog, safe GitHub release fetcher & drag-and-drop auto-router.

Auto-routing rules (verified against apps/darner/src/mods.rs & darner-pc/src/mods.rs):
  - Core loaders (ViceHook.dll, ViceLuau.asi, ViceMenu.asi, VISE.dll, VISF.asi/dll)
    & standalone .asi/.dll -> mods/
  - Luau scripts (*.luau) -> mods/scripts/ (and lib/*.luau -> mods/scripts/lib/)
  - VISE plugins inside plugins/ -> mods/plugins/
  - VISF / RPF9 packs (.rpf, pack.json, dlcpacks/*) -> mods/visf/ (or mods/packs/)
  - Disabled mods -> cleanly moved to mods/_disabled/<mod_id>/ for non-destructive toggle.
"""

from __future__ import annotations

import fnmatch
import hashlib
import io
import ipaddress
import json
import os
import re
import shutil
import socket
import time
import urllib.error
import urllib.parse
import urllib.request
import zipfile
from pathlib import Path
from typing import Any

from . import config_io

ALLOWED_GITHUB_HOSTS: frozenset[str] = frozenset({
    "api.github.com",
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "raw.githubusercontent.com",
    "codeload.github.com",
})

ALLOWED_UPLOAD_EXTS: frozenset[str] = frozenset({
    ".zip", ".asi", ".dll", ".luau", ".lua", ".rpf", ".o6tail", ".o6meta",
    ".json", ".ini", ".toml", ".txt", ".cfg", ".xml", ".meta",
    ".png", ".jpg", ".jpeg", ".webp", ".svg", ".dds",
    ".wav", ".ogg", ".mp3", ".tsv", ".csv", ".vian", ".bin", ".dat",
    ".ttf", ".otf", ".hlsl", ".fx",
})

_PRESERVED_ROOT_DIRS: frozenset[str] = frozenset({
    "scripts", "plugins", "visf", "packs", "dlcpacks", "lib",
})

MAX_UPLOAD_BYTES: int = 128 * 1024 * 1024  # 128 MiB cap
_MOD_ID_RE = re.compile(r"^[a-z0-9][a-z0-9_\-]{0,63}$")
_GITHUB_REPO_RE = re.compile(r"^[A-Za-z0-9_.\-]+/[A-Za-z0-9_.\-]+$")


def _validate_https_github_url(url: str) -> str:
    """Reject non-HTTPS, non-allowlisted hosts, and private/loopback IP destinations."""
    parsed = urllib.parse.urlsplit(url)
    if parsed.scheme != "https":
        raise ValueError(f"Blocked non-HTTPS URL: {parsed.scheme}")
    host = (parsed.hostname or "").lower()
    if host not in ALLOWED_GITHUB_HOSTS:
        raise ValueError(f"Host '{host}' is not in the allowed GitHub release host list")
    try:
        infos = socket.getaddrinfo(host, 443, type=socket.SOCK_STREAM)
    except OSError as exc:
        raise ValueError(f"DNS lookup failed for {host}: {exc}") from exc
    for info in infos:
        ip = ipaddress.ip_address(info[4][0])
        if ip.is_private or ip.is_loopback or ip.is_link_local or ip.is_reserved or ip.is_multicast:
            raise ValueError(f"Blocked private/loopback IP resolution for {host}: {ip}")
    return url


class _SafeGitHubRedirectHandler(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req: urllib.request.Request, fp: Any, code: int, msg: str, headers: Any, newurl: str) -> urllib.request.Request | None:
        _validate_https_github_url(newurl)
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def _github_opener() -> urllib.request.OpenerDirector:
    return urllib.request.build_opener(_SafeGitHubRedirectHandler())


def _safe_mod_id(raw: str) -> str:
    slug = re.sub(r"[^a-z0-9_\-]+", "-", raw.lower()).strip("-")
    if not slug:
        slug = f"mod-{int(time.time())}"
    return slug[:64]


def _sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _safe_zip_member_parts(member_name: str) -> list[str]:
    """Normalize a zip member path and reject traversal, drive letters, or empty segments."""
    norm = member_name.replace("\\", "/")
    if norm.startswith("/") or re.match(r"^[A-Za-z]:", norm):
        raise ValueError(f"Unsafe absolute zip path rejected: {member_name}")
    parts = [p for p in norm.split("/") if p and p != "."]
    if any(p == ".." for p in parts):
        raise ValueError(f"Zip-slip path traversal rejected: {member_name}")
    return parts


def _common_wrapper_dir(all_parts: list[list[str]]) -> str | None:
    """Detect a single outer release wrapper folder shared by every zip entry (excluding mods/scripts/etc.)."""
    if not all_parts:
        return None
    if any(len(parts) < 2 for parts in all_parts):
        return None
    firsts = {parts[0] for parts in all_parts}
    if len(firsts) != 1:
        return None
    wrapper = next(iter(firsts))
    if wrapper.lower() in _PRESERVED_ROOT_DIRS:
        return None
    return wrapper


def route_relative_target(parts: list[str], archive_hint: str = "", strip_wrapper: bool = False) -> Path | None:
    """Compute relative destination path under <runtime_dir>/mods/ for a mod or data asset file."""
    if not parts:
        return None
    filename = parts[-1]
    ext = Path(filename).suffix.lower()
    if ext not in ALLOWED_UPLOAD_EXTS:
        return None
    lower_parts = [p.lower() for p in parts]
    if lower_parts[0] in ("__macosx", ".git", ".github"):
        return None
    if filename.lower() in ("readme.md", "license", "license.txt", "license.md", ".gitignore", "cmakelists.txt"):
        return None

    trimmed = list(parts)
    if strip_wrapper and len(trimmed) >= 2 and lower_parts[0] not in _PRESERVED_ROOT_DIRS:
        trimmed = trimmed[1:]
        lower_parts = [p.lower() for p in trimmed]
    if lower_parts and lower_parts[0] == "mods" and len(trimmed) >= 2:
        trimmed = trimmed[1:]
        lower_parts = [p.lower() for p in trimmed]

    # Anything already rooted under scripts/ -> preserve exact subtree (Luau + companion configs/media)
    if lower_parts[0] == "scripts":
        return Path(*trimmed)

    # Anything rooted under plugins/ -> preserve exact subtree (VISE plugins + companion assets)
    if lower_parts[0] == "plugins":
        return Path(*trimmed)

    # VISF / RPF9 packs -> mods/visf/ or mods/packs/
    if ext in (".rpf", ".o6tail", ".o6meta") or "dlcpacks" in lower_parts or lower_parts[0] in ("visf", "packs"):
        if lower_parts[0] in ("visf", "packs"):
            return Path(*trimmed)
        if "dlcpacks" in lower_parts:
            idx = lower_parts.index("dlcpacks")
            return Path("visf", *trimmed[idx:])
        pack_folder = _safe_mod_id(archive_hint or Path(filename).stem)
        return Path("visf", pack_folder, *trimmed)

    if filename.lower() == "pack.json":
        if len(trimmed) >= 2:
            return Path("visf", *trimmed)
        pack_folder = _safe_mod_id(archive_hint or "visf-pack")
        return Path("visf", pack_folder, filename)

    # Loose Luau scripts -> mods/scripts/ (preserving lib/*.luau)
    if ext in (".luau", ".lua"):
        if "lib" in lower_parts:
            lib_idx = lower_parts.index("lib")
            return Path("scripts", *trimmed[lib_idx:])
        return Path("scripts", *trimmed) if len(trimmed) >= 2 else Path("scripts", filename)

    # Core loaders & standalone .asi/.dll -> mods/ (preserving nested folder only if not root)
    if ext in (".asi", ".dll"):
        return Path(filename)

    # Companion configs & mod data assets (.png, .jpg, .wav, .ogg, .tsv, .vian, .bin, .ttf, .json, .ini, ...)
    # Preserve relative subdirectories (e.g., BriansMarina/audio.wav, Homestead/props.tsv, Kerosene/en.json)!
    if len(trimmed) >= 2:
        return Path(*trimmed)
    return Path(filename)


class ModForge:
    """Manages the 34-mod catalog, installed state manifest, GitHub fetch & drag-drop installer."""

    def __init__(self, mods_dir: Path, bundled_catalog_path: Path, external_catalog_path: Path) -> None:
        self.mods_dir = mods_dir
        self.bundled_catalog_path = bundled_catalog_path
        self.external_catalog_path = external_catalog_path
        self.state_path = mods_dir / "solstice_mods_state.json"

    def load_catalog(self) -> dict[str, Any]:
        """Load 34-mod catalog (preferring external intel drop when present, merging bundled defaults)."""
        bundled = self._read_catalog_file(self.bundled_catalog_path)
        external = self._read_catalog_file(self.external_catalog_path)
        source = "bundled"
        mods_by_id: dict[str, dict[str, Any]] = {m["id"]: dict(m) for m in bundled if isinstance(m, dict) and m.get("id")}
        if external:
            source = "external+bundled"
            for entry in external:
                if not isinstance(entry, dict):
                    continue
                mid = _safe_mod_id(str(entry.get("id") or entry.get("name") or ""))
                if mid in mods_by_id:
                    mods_by_id[mid].update({k: v for k, v in entry.items() if v is not None})
                else:
                    merged = dict(entry)
                    merged["id"] = mid
                    mods_by_id[mid] = merged

        state = self.load_state()
        installed_map = state.get("mods", {})
        enriched: list[dict[str, Any]] = []
        for mid, item in mods_by_id.items():
            rec = installed_map.get(mid)
            item_out = dict(item)
            # Normalize field aliases from solstice_mods_catalog.json schema v1
            repo_slug = str(item_out.get("repo_slug") or item_out.get("github_repo") or "").strip()
            repo_host = str(item_out.get("repo_host") or ("github" if repo_slug else "")).strip().lower()
            item_out["github_repo"] = repo_slug if repo_host == "github" else ""
            item_out["one_click_github"] = bool(item_out.get("one_click_github", bool(item_out["github_repo"])))
            item_out["url"] = str(item_out.get("official_url") or item_out.get("url") or "")
            item_out["summary"] = str(item_out.get("description") or item_out.get("summary") or "")
            item_out["built_in_f4"] = bool(item_out.get("built_in_solstice") or item_out.get("built_in_f4"))
            item_out["solstice_equivalent"] = item_out.get("solstice_equivalent")
            item_out["loader_deps"] = list(item_out.get("loader_deps") or [])
            item_out["is_core_loader"] = str(item_out.get("loader") or "").lower() == "core" or item_out["id"] in (
                "vise", "vicehook", "visf-framework", "vi-copblips", "rewind-vi", "kerosene-mod-menu",
                "gta6-real-vehicles-pack", "vicehustling", "leonida-patrol", "homestead", "modmee-character-editor",
            )
            item_out["installed"] = rec is not None
            item_out["enabled"] = bool(rec.get("enabled", False)) if rec else False
            item_out["installed_files"] = list(rec.get("files", [])) if rec else []
            item_out["sha256"] = rec.get("sha256", "") if rec else ""
            item_out["install_source"] = rec.get("source", "") if rec else ""
            item_out["installed_version"] = rec.get("version", "") if rec else ""
            enriched.append(item_out)

        # Also include any custom drag-and-drop mods not in the 34-mod catalog.
        for mid, rec in installed_map.items():
            if mid in mods_by_id:
                continue
            enriched.append({
                "id": mid,
                "name": rec.get("name", mid),
                "author": rec.get("author", "Local Drop"),
                "category": rec.get("category", "Custom Local"),
                "loader": rec.get("loader", "Auto-Routed"),
                "summary": "Installed via Solstice Mod Forge drag-and-drop.",
                "url": "",
                "github_repo": "",
                "built_in_f4": False,
                "is_core_loader": False,
                "installed": True,
                "enabled": bool(rec.get("enabled", True)),
                "installed_files": list(rec.get("files", [])),
                "sha256": rec.get("sha256", ""),
                "install_source": rec.get("source", "drag_drop"),
                "installed_version": rec.get("version", "local"),
            })

        return {
            "source": source,
            "mods_dir": str(self.mods_dir),
            "count": len(enriched),
            "installed_count": sum(1 for m in enriched if m["installed"]),
            "enabled_count": sum(1 for m in enriched if m["enabled"]),
            "mods": enriched,
        }

    def _read_catalog_file(self, path: Path) -> list[dict[str, Any]]:
        if not path.is_file():
            return []
        try:
            raw = json.loads(path.read_text(encoding="utf-8"))
            if isinstance(raw, list):
                return raw
            if isinstance(raw, dict) and isinstance(raw.get("mods"), list):
                return raw["mods"]
        except (OSError, json.JSONDecodeError):
            pass
        return []

    def load_state(self) -> dict[str, Any]:
        if not self.state_path.is_file():
            return {"version": 1, "mods": {}}
        try:
            data = json.loads(self.state_path.read_text(encoding="utf-8"))
            if isinstance(data, dict) and isinstance(data.get("mods"), dict):
                return data
        except (OSError, json.JSONDecodeError):
            pass
        return {"version": 1, "mods": {}}

    def save_state(self, state: dict[str, Any]) -> None:
        self.mods_dir.mkdir(parents=True, exist_ok=True)
        config_io.atomic_write_text(self.state_path, json.dumps(state, indent=2) + "\n")

    def install_bytes(
        self,
        filename: str,
        payload: bytes,
        mod_id: str | None = None,
        name: str | None = None,
        source: str = "drag_drop",
        version: str = "local",
    ) -> dict[str, Any]:
        """Auto-route a single uploaded/downloaded file or .zip archive into mods/."""
        if not payload:
            raise ValueError("Empty upload payload")
        if len(payload) > MAX_UPLOAD_BYTES:
            raise ValueError(f"Payload exceeds {MAX_UPLOAD_BYTES // (1024 * 1024)} MiB safety limit")

        clean_name = Path(filename).name
        ext = Path(clean_name).suffix.lower()
        if ext not in ALLOWED_UPLOAD_EXTS:
            raise ValueError(f"Unsupported file extension '{ext}'")

        digest = _sha256_bytes(payload)
        resolved_id = _safe_mod_id(mod_id or Path(clean_name).stem)
        self.mods_dir.mkdir(parents=True, exist_ok=True)
        mods_root = self.mods_dir.resolve()
        installed_rel_files: list[str] = []

        if ext == ".zip":
            try:
                zf = zipfile.ZipFile(io.BytesIO(payload))
            except zipfile.BadZipFile as exc:
                raise ValueError(f"Invalid zip archive: {exc}") from exc
            with zf:
                valid_entries: list[tuple[zipfile.ZipInfo, list[str]]] = []
                for info in zf.infolist():
                    if info.is_dir():
                        continue
                    # Reject Unix symlinks in zip external_attr.
                    if ((info.external_attr >> 16) & 0o170000) == 0o120000:
                        raise ValueError(f"Symlink entry rejected in archive: {info.filename}")
                    parts = _safe_zip_member_parts(info.filename)
                    if not parts or parts[0].lower() in ("__macosx", ".git", ".github"):
                        continue
                    valid_entries.append((info, parts))

                has_wrapper = _common_wrapper_dir([p for _, p in valid_entries]) is not None
                for info, parts in valid_entries:
                    rel = route_relative_target(parts, archive_hint=resolved_id, strip_wrapper=has_wrapper)
                    if rel is None:
                        continue
                    dest = (mods_root / rel).resolve()
                    dest.relative_to(mods_root)  # raises ValueError on traversal
                    dest.parent.mkdir(parents=True, exist_ok=True)
                    dest.write_bytes(zf.read(info))
                    installed_rel_files.append(rel.as_posix())
        else:
            rel = route_relative_target([clean_name], archive_hint=resolved_id)
            if rel is None:
                raise ValueError(f"File '{clean_name}' could not be routed into mods/")
            dest = (mods_root / rel).resolve()
            dest.relative_to(mods_root)
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_bytes(payload)
            installed_rel_files.append(rel.as_posix())

        if not installed_rel_files:
            raise ValueError("Archive contained no installable mod files (.asi, .dll, .luau, .rpf, configs)")

        state = self.load_state()
        state["mods"][resolved_id] = {
            "name": name or Path(clean_name).stem,
            "enabled": True,
            "files": sorted(set(installed_rel_files)),
            "sha256": digest,
            "source": source,
            "version": version,
            "installed_at": int(time.time()),
        }
        self.save_state(state)
        return {
            "ok": True,
            "id": resolved_id,
            "sha256": digest,
            "version": version,
            "files": sorted(set(installed_rel_files)),
        }

    def install_github_release(self, mod_id: str) -> dict[str, Any]:
        """Fetch latest official GitHub Release asset for an allowlisted open-source mod, verify SHA-256 & install."""
        if not _MOD_ID_RE.match(mod_id):
            raise ValueError("Invalid mod_id")
        catalog = self.load_catalog()
        entry = next((m for m in catalog["mods"] if m["id"] == mod_id), None)
        if entry is None:
            raise ValueError(f"Unknown mod_id: {mod_id}")
        repo = str(entry.get("github_repo") or "").strip()
        if not entry.get("one_click_github") or not repo or not _GITHUB_REPO_RE.match(repo):
            raise ValueError(f"Mod '{mod_id}' does not expose a direct GitHub release repo; download from its official page and drag-and-drop here.")

        api_url = _validate_https_github_url(f"https://api.github.com/repos/{repo}/releases/latest")
        opener = _github_opener()
        req = urllib.request.Request(
            api_url,
            headers={
                "Accept": "application/vnd.github+json",
                "User-Agent": "Solstice-Studio/1.0 (+https://github.com)",
            },
        )
        try:
            with opener.open(req, timeout=15.0) as resp:
                release = json.loads(resp.read().decode("utf-8", errors="replace"))
        except urllib.error.HTTPError as exc:
            if exc.code == 404:
                raise ValueError(f"GitHub repo '{repo}' has no published Release assets yet — use its official link and drag-and-drop.") from exc
            raise ValueError(f"GitHub API HTTP {exc.code} for {repo}") from exc
        except (OSError, json.JSONDecodeError) as exc:
            raise ValueError(f"GitHub release fetch failed for {repo}: {exc}") from exc

        tag = str(release.get("tag_name") or "latest")
        assets = release.get("assets") or []
        preferred = self._pick_release_asset(assets, recommended_asset=entry.get("recommended_asset"))
        if preferred is None:
            raise ValueError(f"Release '{tag}' for '{repo}' has no .zip/.asi/.dll/.luau release asset — download manually and drag-and-drop.")

        dl_url = _validate_https_github_url(str(preferred["browser_download_url"]))
        asset_name = str(preferred["name"])
        expected_digest = ""
        raw_digest = str(preferred.get("digest") or "")
        if raw_digest.startswith("sha256:"):
            expected_digest = raw_digest.split(":", 1)[1].strip().lower()

        dl_req = urllib.request.Request(dl_url, headers={"User-Agent": "Solstice-Studio/1.0"})
        with opener.open(dl_req, timeout=30.0) as resp:
            data = resp.read(MAX_UPLOAD_BYTES + 1)
        if len(data) > MAX_UPLOAD_BYTES:
            raise ValueError("Release asset exceeded 128 MiB limit")

        actual_digest = _sha256_bytes(data)
        if expected_digest and actual_digest != expected_digest:
            raise ValueError(f"SHA-256 mismatch for {asset_name}: expected {expected_digest}, got {actual_digest}")

        res = self.install_bytes(
            filename=asset_name,
            payload=data,
            mod_id=mod_id,
            name=str(entry.get("name") or mod_id),
            source="github_release",
            version=tag,
        )
        res["sha256_verified"] = bool(expected_digest)
        return res

    @staticmethod
    def _pick_release_asset(assets: list[dict[str, Any]], recommended_asset: str | None = None) -> dict[str, Any] | None:
        if not isinstance(assets, list):
            return None
        valid_assets = [
            a for a in assets
            if isinstance(a, dict) and a.get("name") and a.get("browser_download_url")
        ]
        # 1. Honor explicit catalog recommended_asset pin (exact case-insensitive match, then glob pattern).
        pin = str(recommended_asset or "").strip()
        if pin:
            pin_lo = pin.lower()
            for asset in valid_assets:
                if str(asset["name"]).lower() == pin_lo:
                    return asset
            for asset in valid_assets:
                if fnmatch.fnmatch(str(asset["name"]).lower(), pin_lo):
                    return asset

        # 2. Fallback heuristic scoring (skipping source, debug, pdb, linux, and developer SDK archives).
        scored: list[tuple[int, dict[str, Any]]] = []
        for asset in valid_assets:
            name = str(asset["name"])
            ext = Path(name).suffix.lower()
            if ext not in (".zip", ".asi", ".dll", ".luau"):
                continue
            lo = name.lower()
            if any(bad in lo for bad in ("source", "pdb", "debug", "linux", "-sdk", "_sdk", "developer-sdk")):
                continue
            priority = {".zip": 0, ".asi": 1, ".dll": 2, ".luau": 3}[ext]
            scored.append((priority, asset))
        if not scored:
            return None
        scored.sort(key=lambda pair: pair[0])
        return scored[0][1]

    def toggle_mod(self, mod_id: str, enable: bool) -> dict[str, Any]:
        """Enable or disable an installed mod non-destructively via mods/_disabled/<mod_id>/."""
        if not _MOD_ID_RE.match(mod_id):
            raise ValueError("Invalid mod_id")
        state = self.load_state()
        rec = state["mods"].get(mod_id)
        if rec is None:
            raise ValueError(f"Mod '{mod_id}' is not installed")
        mods_root = self.mods_dir.resolve()
        disabled_root = (mods_root / "_disabled" / mod_id).resolve()
        disabled_root.relative_to(mods_root)

        moved: list[str] = []
        for rel_str in rec.get("files", []):
            rel = Path(rel_str)
            active_path = (mods_root / rel).resolve()
            parked_path = (disabled_root / rel).resolve()
            active_path.relative_to(mods_root)
            parked_path.relative_to(mods_root)
            if enable:
                if parked_path.is_file():
                    active_path.parent.mkdir(parents=True, exist_ok=True)
                    shutil.move(str(parked_path), str(active_path))
                    moved.append(rel_str)
            else:
                if active_path.is_file():
                    parked_path.parent.mkdir(parents=True, exist_ok=True)
                    shutil.move(str(active_path), str(parked_path))
                    moved.append(rel_str)

        rec["enabled"] = bool(enable)
        self.save_state(state)
        return {"ok": True, "id": mod_id, "enabled": rec["enabled"], "moved": moved}

    def uninstall_mod(self, mod_id: str) -> dict[str, Any]:
        """Cleanly remove tracked files for mod_id from active mods/ and mods/_disabled/<mod_id>/."""
        if not _MOD_ID_RE.match(mod_id):
            raise ValueError("Invalid mod_id")
        state = self.load_state()
        rec = state["mods"].pop(mod_id, None)
        if rec is None:
            raise ValueError(f"Mod '{mod_id}' is not installed")
        mods_root = self.mods_dir.resolve()
        disabled_root = (mods_root / "_disabled" / mod_id).resolve()
        removed: list[str] = []
        for rel_str in rec.get("files", []):
            rel = Path(rel_str)
            for candidate in ((mods_root / rel).resolve(), (disabled_root / rel).resolve()):
                try:
                    candidate.relative_to(mods_root)
                except ValueError:
                    continue
                if candidate.is_file():
                    candidate.unlink()
                    removed.append(rel_str)
        if disabled_root.is_dir():
            shutil.rmtree(disabled_root, ignore_errors=True)
        self.save_state(state)
        return {"ok": True, "id": mod_id, "removed": removed}
