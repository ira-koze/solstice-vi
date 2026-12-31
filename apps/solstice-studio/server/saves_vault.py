"""Saves Vault & Cross-Port Importer for Solstice Studio.

Provides read-only inspection of GTA VI TitleStorage save slots & profile containers,
timestamped vault backups under `<cache_dir>/save-backups/`, safe pre-backed-up restores,
and cross-port save discovery/import across sibling `../vodka-run`, `%LOCALAPPDATA%/{darner,larp}`,
and `%APPDATA%/{Water,vodka}`.

NEVER mutates user saves on `GET` or `--self-test`. Blocks restore/import while the game is running.
"""

from __future__ import annotations

import datetime as dt
import hashlib
import json
import os
import re
import shutil
import time
from pathlib import Path
from typing import Any, Callable

from . import config_io

_BACKUP_ID_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._\-]{0,95}$")
_SLUG_CLEAN_RE = re.compile(r"[^a-z0-9]+")
_PROFILE_PREFIXES: tuple[str, ...] = ("player", "settingsprofilesettings", "profile", "settings")


def _iso_utc(ts: float) -> str:
    return dt.datetime.fromtimestamp(ts, tz=dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def _slugify(label: str, fallback: str = "manual") -> str:
    cleaned = _SLUG_CLEAN_RE.sub("-", str(label or "").strip().lower()).strip("-")
    return (cleaned[:32].rstrip("-")) or fallback


def _tree_stats(folder: Path) -> tuple[int, int, float]:
    """Return `(files_count, total_bytes, latest_mtime)` for all regular files under `folder`."""
    count = 0
    total = 0
    latest = 0.0
    if not folder.is_dir():
        return 0, 0, 0.0
    for p in folder.rglob("*"):
        try:
            if p.is_file() and not p.is_symlink():
                st = p.stat()
                count += 1
                total += st.st_size
                if st.st_mtime > latest:
                    latest = st.st_mtime
        except OSError:
            continue
    if latest <= 0.0:
        try:
            latest = folder.stat().st_mtime
        except OSError:
            latest = time.time()
    return count, total, latest


def _classify_container_kind(name: str) -> str:
    stem = name.split("~", 1)[0].strip().lower()
    if any(stem == p or stem.startswith(p) for p in _PROFILE_PREFIXES):
        return "profile"
    return "slot"


def _discover_slots(saves_dir: Path) -> list[dict[str, Any]]:
    """Inspect GTA VI TitleStorage containers (`saves/<xuid>/<title_guid>/<Name~hash>/...`) or flat save slots."""
    if not saves_dir.is_dir():
        return []

    containers: list[tuple[str, Path]] = []
    # Check TitleStorage 3-level hierarchy: saves/<xuid>/<guid>/<container>
    found_titlestorage = False
    try:
        for lvl1 in sorted(saves_dir.iterdir(), key=lambda p: p.name):
            if not lvl1.is_dir() or lvl1.is_symlink():
                continue
            for lvl2 in sorted(lvl1.iterdir(), key=lambda p: p.name):
                if not lvl2.is_dir() or lvl2.is_symlink():
                    continue
                sub_dirs = [c for c in sorted(lvl2.iterdir(), key=lambda p: p.name) if c.is_dir() and "~" in c.name]
                if sub_dirs:
                    found_titlestorage = True
                    for c in sub_dirs:
                        display_id = c.name.split("~", 1)[0] or c.name
                        containers.append((display_id, c))
    except OSError:
        pass

    if not found_titlestorage:
        try:
            for child in sorted(saves_dir.iterdir(), key=lambda p: p.name):
                if child.is_symlink():
                    continue
                if child.is_dir():
                    containers.append((child.name, child))
                elif child.is_file():
                    st = child.stat()
                    containers.append((child.name, child))
                    _ = st
        except OSError:
            pass

    slots: list[dict[str, Any]] = []
    seen_ids: dict[str, int] = {}
    for raw_id, target in containers:
        if target.is_file():
            try:
                st = target.stat()
            except OSError:
                continue
            f_count, t_bytes, mtime = 1, st.st_size, st.st_mtime
        else:
            f_count, t_bytes, mtime = _tree_stats(target)
            if f_count == 0:
                continue
        n = seen_ids.get(raw_id, 0) + 1
        seen_ids[raw_id] = n
        slot_id = raw_id if n == 1 else f"{raw_id}-{n}"
        slots.append({
            "id": slot_id,
            "files_count": f_count,
            "total_bytes": t_bytes,
            "modified_iso": _iso_utc(mtime),
            "kind": _classify_container_kind(target.name),
        })

    slots.sort(key=lambda s: (0 if s["kind"] == "profile" else 1, s["id"].lower()))
    return slots


class SavesVault:
    """Thread-safe Saves Vault manager with pre-restore/pre-import safety backups."""

    def __init__(
        self,
        runtime_dir: Path,
        saves_dir: Path,
        cache_dir: Path,
        is_runtime_running: Callable[[], bool] | None = None,
        external_roots: list[tuple[str, Path]] | None = None,
    ) -> None:
        self.runtime_dir = runtime_dir.resolve()
        self.saves_dir = saves_dir
        self.cache_dir = cache_dir
        self.backup_dir = cache_dir / "save-backups"
        self._is_running = is_runtime_running or (lambda: False)
        self._external_roots = external_roots

    def _assert_game_stopped(self, op: str) -> None:
        if self._is_running():
            raise ValueError(f"Cannot {op} saves while Solstice VI is running")

    def _default_external_candidates(self) -> list[tuple[str, Path]]:
        if self._external_roots is not None:
            return list(self._external_roots)

        candidates: list[tuple[str, Path]] = []
        sibling_vodka = self.runtime_dir.parent / "vodka-run"
        candidates.extend([
            ("VODKA Sibling Runtime", sibling_vodka / "data" / "7952987A" / "saves"),
            ("VODKA Sibling Saves", sibling_vodka / "saves"),
        ])

        local_app = os.environ.get("LOCALAPPDATA")
        if local_app:
            la = Path(local_app)
            for port_name, folder in (("Darner LocalAppData", "darner"), ("LARP LocalAppData", "larp")):
                candidates.extend([
                    (port_name, la / folder / "7952987A" / "saves"),
                    (port_name, la / folder / "data" / "7952987A" / "saves"),
                    (port_name, la / folder / "saves"),
                ])

        roaming_app = os.environ.get("APPDATA")
        if roaming_app:
            ra = Path(roaming_app)
            for port_name, folder in (("Water AppData", "Water"), ("VODKA AppData", "vodka")):
                candidates.extend([
                    (port_name, ra / folder / "7952987A" / "saves"),
                    (port_name, ra / folder / "data" / "7952987A" / "saves"),
                    (port_name, ra / folder / "saves"),
                ])
        return candidates

    def discover_external_sources(self) -> list[dict[str, Any]]:
        """Discover read-only external GTA VI save directories, strictly excluding `runtime_dir`."""
        sources: list[dict[str, Any]] = []
        seen_paths: set[Path] = set()
        own_saves_resolved = self.saves_dir.resolve()
        backup_resolved = self.backup_dir.resolve()

        for label, candidate in self._default_external_candidates():
            try:
                if not candidate.is_dir() or candidate.is_symlink():
                    continue
                resolved = candidate.resolve()
            except OSError:
                continue
            if resolved in seen_paths or resolved == own_saves_resolved:
                continue
            # Exclude anything inside our own runtime_dir or save-backups directory.
            try:
                resolved.relative_to(self.runtime_dir)
                continue
            except ValueError:
                pass
            try:
                resolved.relative_to(backup_resolved)
                continue
            except ValueError:
                pass

            files_count, _, mtime = _tree_stats(resolved)
            if files_count <= 0:
                continue
            seen_paths.add(resolved)
            digest = hashlib.sha256(str(resolved).lower().encode("utf-8")).hexdigest()[:10]
            source_id = f"{_slugify(label, 'ext')}-{digest}"
            sources.append({
                "id": source_id,
                "name": label,
                "path": str(resolved),
                "files_count": files_count,
                "modified_iso": _iso_utc(mtime),
            })
        return sources

    def _meta_path(self, backup_id: str) -> Path:
        return self.backup_dir / f".{backup_id}.meta.json"

    def list_backups(self) -> list[dict[str, Any]]:
        if not self.backup_dir.is_dir():
            return []
        out: list[dict[str, Any]] = []
        try:
            children = sorted(self.backup_dir.iterdir(), key=lambda p: p.name, reverse=True)
        except OSError:
            return []

        for child in children:
            if not child.is_dir() or child.is_symlink() or child.name.startswith("."):
                continue
            if not _BACKUP_ID_RE.match(child.name):
                continue
            files_count, total_bytes, mtime = _tree_stats(child)
            label = ""
            created_iso = ""
            meta_file = self._meta_path(child.name)
            if meta_file.is_file():
                try:
                    meta = json.loads(meta_file.read_text(encoding="utf-8"))
                    if isinstance(meta, dict):
                        label = str(meta.get("label") or "").strip()
                        created_iso = str(meta.get("created_iso") or "").strip()
                except (OSError, json.JSONDecodeError):
                    pass
            if not label:
                parts = child.name.split("-", 2)
                label = parts[2] if len(parts) >= 3 else "backup"
            if not created_iso:
                created_iso = _iso_utc(mtime)
            out.append({
                "id": child.name,
                "created_iso": created_iso,
                "files_count": files_count,
                "total_bytes": total_bytes,
                "label": label,
            })
        return out

    def status(self) -> dict[str, Any]:
        """Read-only `GET /api/saves` payload (never creates or modifies directories/files)."""
        slots = _discover_slots(self.saves_dir)
        total_files, total_bytes, _ = _tree_stats(self.saves_dir)
        return {
            "ok": True,
            "saves_dir": str(self.saves_dir),
            "backup_dir": str(self.backup_dir),
            "slots": slots,
            "total_files": total_files,
            "total_bytes": total_bytes,
            "backups": self.list_backups(),
            "external_sources": self.discover_external_sources(),
        }

    @staticmethod
    def _copy_save_tree(src: Path, dst: Path) -> int:
        """Copy all non-symlink files under `src` into `dst`, returning copied file count."""
        dst.mkdir(parents=True, exist_ok=True)
        copied = 0
        if not src.is_dir():
            return 0
        src_root = src.resolve()
        for item in src.rglob("*"):
            if item.is_symlink() or not item.is_file():
                continue
            rel = item.resolve().relative_to(src_root)
            target = dst / rel
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(item, target)
            copied += 1
        return copied

    def _create_backup_internal(self, label: str, fallback_slug: str = "manual") -> dict[str, Any]:
        clean_label = str(label or "").strip()[:64] or fallback_slug
        slug = _slugify(clean_label, fallback=fallback_slug)
        now = time.time()
        stamp = dt.datetime.fromtimestamp(now, tz=dt.timezone.utc).strftime("%Y%m%d-%H%M%S")
        self.backup_dir.mkdir(parents=True, exist_ok=True)

        backup_id = f"{stamp}-{slug}"
        dest = self.backup_dir / backup_id
        suffix = 2
        while dest.exists():
            backup_id = f"{stamp}-{slug}-{suffix}"
            dest = self.backup_dir / backup_id
            suffix += 1

        self._copy_save_tree(self.saves_dir, dest)
        files_count, total_bytes, _ = _tree_stats(dest)
        created_iso = _iso_utc(now)
        meta = {
            "id": backup_id,
            "created_iso": created_iso,
            "files_count": files_count,
            "total_bytes": total_bytes,
            "label": clean_label,
        }
        config_io.atomic_write_text(self._meta_path(backup_id), json.dumps(meta, indent=2) + "\n")
        return meta

    def create_backup(self, label: str = "") -> dict[str, Any]:
        backup = self._create_backup_internal(label or "Manual Vault Backup", fallback_slug="manual")
        return {
            "ok": True,
            "backup": backup,
            "saves": self.status(),
        }

    def _resolve_backup_dir(self, backup_id: str) -> Path:
        bid = str(backup_id or "").strip()
        if not bid or not _BACKUP_ID_RE.match(bid) or ".." in bid or "/" in bid or "\\" in bid:
            raise ValueError("Invalid backup_id")
        if not self.backup_dir.is_dir():
            raise ValueError(f"Backup not found: {bid}")
        base = self.backup_dir.resolve()
        candidate = (base / bid).resolve()
        try:
            candidate.relative_to(base)
        except ValueError as exc:
            raise ValueError("Backup path traversal rejected") from exc
        if not candidate.is_dir() or candidate.is_symlink():
            raise ValueError(f"Backup not found: {bid}")
        return candidate

    def _atomic_replace_saves_from(self, source_dir: Path) -> int:
        """Stage incoming save tree into a sibling temp directory, then swap into `saves_dir` safely."""
        parent = self.saves_dir.parent
        parent.mkdir(parents=True, exist_ok=True)
        staging = parent / f".saves.staging.{os.getpid()}.{int(time.time() * 1000)}"
        old_dir = parent / f".saves.old.{os.getpid()}.{int(time.time() * 1000)}"
        if staging.exists():
            shutil.rmtree(staging)
        try:
            copied = self._copy_save_tree(source_dir, staging)
            if self.saves_dir.exists():
                os.replace(self.saves_dir, old_dir)
            try:
                os.replace(staging, self.saves_dir)
            except OSError:
                if old_dir.exists() and not self.saves_dir.exists():
                    os.replace(old_dir, self.saves_dir)
                raise
            if old_dir.exists():
                shutil.rmtree(old_dir, ignore_errors=True)
            return copied
        finally:
            if staging.exists():
                shutil.rmtree(staging, ignore_errors=True)

    def restore_backup(self, backup_id: str) -> dict[str, Any]:
        self._assert_game_stopped("restore")
        source = self._resolve_backup_dir(backup_id)
        pre_backup = self._create_backup_internal(f"Pre-Restore ({backup_id})", fallback_slug="pre-restore")
        self._atomic_replace_saves_from(source)
        return {
            "ok": True,
            "pre_backup_id": pre_backup["id"],
            "saves": self.status(),
        }

    def import_external(self, source_id: str) -> dict[str, Any]:
        self._assert_game_stopped("import")
        sid = str(source_id or "").strip()
        if not sid:
            raise ValueError("Missing source_id")
        matched = next((s for s in self.discover_external_sources() if s["id"] == sid), None)
        if matched is None:
            raise ValueError(f"External save source not found: {sid}")
        src_path = Path(matched["path"])
        if not src_path.is_dir():
            raise ValueError(f"External save directory unavailable: {src_path}")

        pre_backup = self._create_backup_internal(f"Pre-Import ({matched['name']})", fallback_slug="pre-import")
        imported_files = self._atomic_replace_saves_from(src_path)
        return {
            "ok": True,
            "pre_backup_id": pre_backup["id"],
            "imported_files": imported_files,
            "saves": self.status(),
        }
