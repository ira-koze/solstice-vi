"""Read-only RPF9 archive inspector & zero-touch `mods/override/` virtual override manager.

Never writes to your supplied Xbox Series `game_dir`. All
installed overrides live strictly inside `<runtime>/mods/override/` (or `_override_disabled/`
when toggled off) and are picked up automatically by `darner-pc/src/system/files.rs`.
"""

from __future__ import annotations

import os
import shutil
import struct
import subprocess
from pathlib import Path
from typing import Any

RPF9_MAGIC = b"9FPR"
O6LITE1_MAGIC = b"O6LITE1\x00"
O6LITE1_META_SIZE = 168
OPENSIX_URL = "https://opensix.org/"
MAX_OVERRIDE_BYTES = 128 * 1024 * 1024


def _safe_rel_path(raw: str) -> str:
    """Validate and normalize a relative override path (POSIX forward slashes)."""
    cleaned = str(raw or "").replace("\\", "/").strip().lstrip("/")
    if not cleaned or "\x00" in cleaned or ":" in cleaned:
        raise ValueError("Invalid override relative path")
    parts = [p for p in cleaned.split("/") if p]
    if not parts or any(p in (".", "..") for p in parts):
        raise ValueError(f"Unsafe override path traversal rejected: {raw!r}")
    return "/".join(parts)


def inspect_rpf9(path: Path) -> dict[str, Any]:
    """Read-only 32-byte RPF9 (`9FPR`) header inspection."""
    st = path.stat()
    header = b""
    with open(path, "rb") as fh:
        header = fh.read(32)
    valid = len(header) >= 32 and header[:4] == RPF9_MAGIC
    toc_size = entry_area = names_size = flags = version = 0
    sig_hex = ""
    if valid:
        toc_size, entry_area, names_size = struct.unpack_from("<III", header, 4)
        sig_hex = header[16:24].hex()
        flags, version = struct.unpack_from("<II", header, 24)
    return {
        "name": path.name,
        "magic": header[:4].decode("ascii", errors="replace") if len(header) >= 4 else "",
        "valid_rpf9": valid,
        "size_bytes": st.st_size,
        "size_mib": round(st.st_size / (1024 * 1024), 2),
        "toc_size": toc_size,
        "entry_area": entry_area,
        "names_size": names_size,
        "flags": f"0x{flags:08x}",
        "version": f"0x{version:04x}",
        "sig": sig_hex,
    }


def inspect_o6meta(meta_path: Path, game_dir: Path) -> dict[str, Any]:
    """Read-only 168-byte OpenSix `O6LITE1` `.o6meta` + `.o6tail` validation against retail RPF9."""
    raw = meta_path.read_bytes()
    stem = meta_path.stem
    rpf_name = f"{stem}.rpf"
    tail_path = meta_path.with_suffix(".o6tail")
    has_tail = tail_path.is_file()
    tail_disk_bytes = tail_path.stat().st_size if has_tail else 0
    valid_magic = len(raw) == O6LITE1_META_SIZE and raw[:8] == O6LITE1_MAGIC
    base_size = base_ft = tail_start = tail_size = 0
    rpf9_fp_ok = False
    if valid_magic:
        base_size, base_ft, tail_start, tail_size = struct.unpack_from("<QQQQ", raw, 8)
        rpf9_fp_ok = raw[104:108] == RPF9_MAGIC
    retail_path = game_dir / rpf_name
    retail_exists = retail_path.is_file()
    retail_size = retail_path.stat().st_size if retail_exists else 0
    retail_match = valid_magic and retail_exists and retail_size == base_size
    if retail_match and rpf9_fp_ok:
        try:
            with open(retail_path, "rb") as fh:
                retail_match = fh.read(64) == raw[104:168]
        except OSError:
            retail_match = False
    tail_ok = valid_magic and has_tail and tail_disk_bytes >= tail_size and tail_size > 0
    ready = valid_magic and retail_match and tail_ok
    virtual_size = max(base_size, tail_start + tail_size) if valid_magic else 0
    saved_gib = round(base_size / (1024 ** 3), 2) if (valid_magic and base_size > 0) else 0.0
    if not valid_magic:
        status = "Invalid O6LITE1 header"
    elif not has_tail:
        status = f"Missing {stem}.o6tail (fail-closed)"
    elif not tail_ok:
        status = "Truncated .o6tail (fail-closed)"
    elif not retail_exists:
        status = f"{rpf_name} not found in game dir"
    elif not retail_match:
        status = "Retail size/header mismatch (fail-closed)"
    else:
        status = "Zero-copy active"
    return {
        "stem": stem,
        "rpf_name": rpf_name,
        "meta_file": meta_path.name,
        "has_tail": has_tail,
        "valid_magic": valid_magic,
        "retail_match": retail_match,
        "ready": ready,
        "status": status,
        "base_bytes": base_size,
        "base_gib": round(base_size / (1024 ** 3), 2),
        "tail_start_offset": tail_start,
        "tail_bytes": tail_size,
        "tail_mib": round(tail_size / (1024 ** 2), 2),
        "virtual_bytes": virtual_size,
        "virtual_gib": round(virtual_size / (1024 ** 3), 2),
        "saved_gib": saved_gib,
    }


def detect_opensix_exe(runtime_dir: Path | None = None) -> str:
    """Auto-detect local OpenSix (`opensix.exe`) installation without executing anything."""
    candidates: list[Path] = []
    env_exe = os.environ.get("DARNER_OPENSIX_EXE") or os.environ.get("OPENSIX_EXE")
    if env_exe:
        candidates.append(Path(env_exe))
    if runtime_dir is not None:
        candidates.extend([
            runtime_dir / "OpenSix" / "opensix.exe",
            runtime_dir / "opensix.exe",
            runtime_dir.parent / "OpenSix" / "opensix.exe",
            runtime_dir.parent / "opensix" / "opensix.exe",
        ])
    local_app = os.environ.get("LOCALAPPDATA")
    if local_app:
        la = Path(local_app)
        candidates.extend([
            la / "OpenSix" / "opensix.exe",
            la / "Programs" / "OpenSix" / "opensix.exe",
        ])
    for cand in candidates:
        try:
            if cand.is_file() and cand.name.lower() == "opensix.exe":
                return str(cand.resolve())
        except OSError:
            continue
    which = shutil.which("opensix") or shutil.which("opensix.exe")
    return str(Path(which).resolve()) if which else ""


class Rpf9Manager:
    """Scans retail RPF9 archives read-only and manages `<mods_dir>/override/` files."""

    def __init__(self, game_dir: Path, mods_dir: Path) -> None:
        self.game_dir = game_dir
        self.mods_dir = mods_dir

    @property
    def override_dir(self) -> Path:
        return self.mods_dir / "override"

    @property
    def disabled_dir(self) -> Path:
        return self.mods_dir / "_override_disabled"

    def _contained(self, base: Path, rel: str) -> Path:
        base_res = base.resolve()
        target = (base_res / rel).resolve()
        try:
            target.relative_to(base_res)
        except ValueError as exc:
            raise ValueError(f"Override path escapes root: {rel}") from exc
        return target

    def _list_tree(self, root: Path, enabled: bool) -> list[dict[str, Any]]:
        if not root.is_dir():
            return []
        items: list[dict[str, Any]] = []
        for path in sorted(root.rglob("*")):
            if not path.is_file():
                continue
            rel = path.relative_to(root).as_posix()
            st = path.stat()
            is_rpf = path.suffix.lower() == ".rpf"
            rpf_ok = False
            if is_rpf:
                try:
                    with open(path, "rb") as fh:
                        rpf_ok = fh.read(4) == RPF9_MAGIC
                except OSError:
                    rpf_ok = False
            items.append({
                "rel_path": rel,
                "name": path.name,
                "enabled": enabled,
                "size_bytes": st.st_size,
                "size_mib": round(st.st_size / (1024 * 1024), 2),
                "is_rpf": is_rpf,
                "valid_rpf9": rpf_ok if is_rpf else None,
            })
        return items

    def scan_opensix(self) -> dict[str, Any]:
        """Scan `<mods>` & `<mods>/opensix` for OpenSix `O6LITE1` packs, `.o6mod`, and `opensix-lite.txt`."""
        search_dirs = [self.mods_dir, self.mods_dir / "opensix"]
        packs: list[dict[str, Any]] = []
        seen_stems: set[str] = set()
        o6mods: list[dict[str, Any]] = []
        lite_txt_path = ""
        lite_txt_lines = 0
        for d in search_dirs:
            if not d.is_dir():
                continue
            for meta in sorted(d.glob("*.o6meta"), key=lambda p: p.name.lower()):
                stem_lo = meta.stem.lower()
                if stem_lo in seen_stems:
                    continue
                seen_stems.add(stem_lo)
                try:
                    packs.append(inspect_o6meta(meta, self.game_dir))
                except OSError as exc:
                    packs.append({"stem": meta.stem, "rpf_name": f"{meta.stem}.rpf", "ready": False, "status": str(exc), "saved_gib": 0.0})
            for o6m in sorted(d.glob("*.o6mod"), key=lambda p: p.name.lower()):
                if o6m.is_file():
                    o6mods.append({
                        "name": o6m.name,
                        "size_mib": round(o6m.stat().st_size / (1024 ** 2), 2),
                    })
            if not lite_txt_path:
                cand_txt = d / "opensix-lite.txt"
                if cand_txt.is_file():
                    lite_txt_path = str(cand_txt)
                    try:
                        lite_txt_lines = sum(1 for ln in cand_txt.read_text(encoding="utf-8", errors="replace").splitlines() if ln.strip() and not ln.lstrip().startswith("#"))
                    except OSError:
                        lite_txt_lines = 0

        exe_path = detect_opensix_exe(self.mods_dir.parent)
        ready_packs = [p for p in packs if p.get("ready")]
        total_saved_gib = round(sum(float(p.get("saved_gib") or 0.0) for p in ready_packs), 2)
        return {
            "detected": bool(exe_path),
            "exe_path": exe_path,
            "url": OPENSIX_URL,
            "pack_count": len(packs),
            "ready_count": len(ready_packs),
            "total_saved_gib": total_saved_gib,
            "o6lite_packs": packs,
            "o6mod_count": len(o6mods),
            "o6mods": o6mods,
            "has_opensix_lite_txt": bool(lite_txt_path),
            "opensix_lite_entries": lite_txt_lines,
        }

    def launch_opensix(self) -> dict[str, Any]:
        exe = detect_opensix_exe(self.mods_dir.parent)
        if not exe:
            return {"ok": False, "error": "opensix.exe not found locally — download from https://opensix.org/", "url": OPENSIX_URL}
        exe_path = Path(exe)
        if not exe_path.is_file() or exe_path.name.lower() != "opensix.exe":
            return {"ok": False, "error": "Invalid opensix.exe path", "url": OPENSIX_URL}
        subprocess.Popen([str(exe_path)], cwd=str(exe_path.parent))
        return {"ok": True, "exe_path": str(exe_path)}

    def scan(self) -> dict[str, Any]:
        active = self._list_tree(self.override_dir, enabled=True)
        disabled = self._list_tree(self.disabled_dir, enabled=False)
        overrides = sorted(active + disabled, key=lambda o: (not o["enabled"], o["rel_path"].lower()))
        active_lower = {o["rel_path"].lower() for o in active}
        opensix = self.scan_opensix()
        o6_ready_rpfs = {str(p.get("rpf_name", "")).lower() for p in opensix["o6lite_packs"] if p.get("ready")}

        archives: list[dict[str, Any]] = []
        if self.game_dir.is_dir():
            for rpf in sorted(self.game_dir.glob("*.rpf"), key=lambda p: p.name.lower()):
                if not rpf.is_file():
                    continue
                try:
                    info = inspect_rpf9(rpf)
                except OSError as exc:
                    info = {
                        "name": rpf.name,
                        "magic": "",
                        "valid_rpf9": False,
                        "size_bytes": 0,
                        "size_mib": 0.0,
                        "error": str(exc),
                    }
                info["overridden"] = rpf.name.lower() in active_lower
                info["o6lite_active"] = rpf.name.lower() in o6_ready_rpfs
                archives.append(info)

        return {
            "ok": True,
            "game_dir": str(self.game_dir),
            "override_dir": str(self.override_dir),
            "archive_count": len(archives),
            "valid_rpf9_count": sum(1 for a in archives if a.get("valid_rpf9")),
            "active_count": len(active),
            "override_count": len(overrides),
            "archives": archives,
            "overrides": overrides,
            "opensix": opensix,
        }

    def install_override(self, rel_path: str, payload: bytes) -> dict[str, Any]:
        if len(payload) > MAX_OVERRIDE_BYTES:
            raise ValueError(f"Override exceeds {MAX_OVERRIDE_BYTES} byte limit")
        rel = _safe_rel_path(rel_path)
        self.override_dir.mkdir(parents=True, exist_ok=True)
        dst = self._contained(self.override_dir, rel)
        dst.parent.mkdir(parents=True, exist_ok=True)
        tmp = dst.with_name(f".{dst.name}.solstice.tmp")
        with open(tmp, "wb") as fh:
            fh.write(payload)
            fh.flush()
            os.fsync(fh.fileno())
        os.replace(tmp, dst)
        # Remove any stale disabled copy of the same path.
        stale = self._contained(self.disabled_dir, rel)
        if stale.is_file():
            stale.unlink()
        return {
            "ok": True,
            "rel_path": rel,
            "size_bytes": len(payload),
            "enabled": True,
            "valid_rpf9": payload[:4] == RPF9_MAGIC if rel.lower().endswith(".rpf") else None,
        }

    def toggle_override(self, rel_path: str, enabled: bool) -> dict[str, Any]:
        rel = _safe_rel_path(rel_path)
        src_root = self.disabled_dir if enabled else self.override_dir
        dst_root = self.override_dir if enabled else self.disabled_dir
        src = self._contained(src_root, rel)
        dst = self._contained(dst_root, rel)
        if src.is_file():
            dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.move(str(src), str(dst))
        elif not dst.is_file():
            raise ValueError(f"Override not found: {rel}")
        return {"ok": True, "rel_path": rel, "enabled": enabled}

    def remove_override(self, rel_path: str) -> dict[str, Any]:
        rel = _safe_rel_path(rel_path)
        removed = False
        for root in (self.override_dir, self.disabled_dir):
            p = self._contained(root, rel)
            if p.is_file():
                p.unlink()
                removed = True
        if not removed:
            raise ValueError(f"Override not found: {rel}")
        return {"ok": True, "rel_path": rel, "removed": True}
