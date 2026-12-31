"""Bidirectional, comment-preserving, atomic config I/O for Solstice VI.

Handles:
  - data/7952987A/settings.ini ([picture], [untested])
  - data/7952987A/menu_style.ini (flat key = value)
  - %LOCALAPPDATA%/darner/truekeys.ini ([options], [mouse], [foot], [car], ...)
  - data/7952987A/trainer_bookmarks.ini (name|x|y|z|heading_deg)
  - data/7952987A/trainer_garage.ini (name|model|primary|secondary|plate|notes)
  - data/7952987A/solstice_profile.json (active preset & non-F1-locking Solstice overrides)

Never touches user saves (data/7952987A/saves/*) and preserves all comments and unknown keys.
"""

from __future__ import annotations

import json
import math
import os
import re
from pathlib import Path
from typing import Any

_KV_RE = re.compile(r"^(\s*)([A-Za-z0-9_.\-]+)(\s*=\s*)(.*)$")
_SECTION_RE = re.compile(r"^\s*\[([^\]]+)\]\s*$")

_TEXTURE_DETAIL_ALIASES: dict[str, str] = {
    "max": "full",
    "high": "1 level down",
    "medium": "1 level down",
    "low": "2 levels down",
}


def normalize_texture_detail(raw: str | None) -> str | None:
    """Normalize legacy/alias `texture_detail` values into `darner-game` canonical choices."""
    if raw is None:
        return None
    cleaned = str(raw).strip()
    if not cleaned:
        return None
    return _TEXTURE_DETAIL_ALIASES.get(cleaned.lower(), cleaned)


def heal_settings_ini_file(
    path: Path,
    display_wh: tuple[int, int],
    allow_supersample: bool = False,
) -> dict[str, Any]:
    """Auto-heal invalid `texture_detail` aliases or oversized `resolution` in `settings.ini`."""
    if not path.is_file():
        return {"healed": False, "changes": []}
    sections = read_sectioned_ini(path)
    pic = sections.get("picture") or {}
    unt = sections.get("untested") or {}

    pic_updates: dict[str, str] = {}
    unt_updates: dict[str, str] = {}
    changes: list[str] = []

    raw_td = pic.get("texture_detail")
    if raw_td is not None:
        norm_td = normalize_texture_detail(raw_td)
        if norm_td and norm_td != raw_td:
            pic_updates["texture_detail"] = norm_td
            changes.append(f"texture_detail: {raw_td} -> {norm_td}")

    raw_res = pic.get("resolution")
    if raw_res and not allow_supersample:
        parts = raw_res.strip().lower().replace("×", "x").split("x")
        if len(parts) == 2:
            try:
                rw, rh = int(parts[0].strip()), int(parts[1].strip())
                dw, dh = display_wh
                if dw >= 640 and dh >= 360 and (rw > dw or rh > dh):
                    clamped = f"{dw}x{dh}"
                    pic_updates["resolution"] = clamped
                    changes.append(f"resolution: {raw_res} -> {clamped}")
            except ValueError:
                pass

    if "shadow_cascade_res" in unt:
        raw_sc = unt["shadow_cascade_res"].strip()
        valid_sc = raw_sc if raw_sc in ("2048", "3072", "4096") else "2048"
        if "shadow_cascade_res" not in pic:
            pic_updates["shadow_cascade_res"] = valid_sc
        changes.append(f"untested.shadow_cascade_res ({raw_sc}) -> picture.shadow_cascade_res ({valid_sc})")
    elif pic.get("shadow_cascade_res") and pic["shadow_cascade_res"].strip() not in ("2048", "3072", "4096"):
        raw_sc = pic["shadow_cascade_res"].strip()
        pic_updates["shadow_cascade_res"] = "2048"
        changes.append(f"shadow_cascade_res: {raw_sc} -> 2048")

    if unt.get("rt_local_shadows", "").strip().lower() == "off":
        unt_updates["rt_local_shadows"] = "low"
        changes.append("rt_local_shadows: off -> low")

    if not changes:
        return {"healed": False, "changes": []}

    updates: dict[str, dict[str, str]] = {}
    if pic_updates:
        updates["picture"] = pic_updates
    if unt_updates:
        updates["untested"] = unt_updates
    if updates:
        write_sectioned_ini(path, updates)
    if "shadow_cascade_res" in unt:
        lines = path.read_text(encoding="utf-8-sig", errors="replace").splitlines()
        out_lines: list[str] = []
        cur = ""
        for ln in lines:
            sm = _SECTION_RE.match(ln.strip())
            if sm:
                cur = sm.group(1).strip().lower()
                out_lines.append(ln)
                continue
            km = _KV_RE.match(ln)
            if cur == "untested" and km and km.group(2).strip().lower() == "shadow_cascade_res":
                continue
            out_lines.append(ln)
        atomic_write_text(path, "\n".join(out_lines).rstrip("\n") + "\n")
    return {"healed": True, "changes": changes}


def atomic_write_text(path: Path, text: str) -> None:
    """Write UTF-8 text atomically via sibling .tmp + os.replace."""
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(f".{path.name}.solstice.tmp")
    with open(tmp, "w", encoding="utf-8", newline="\n") as fh:
        fh.write(text)
        fh.flush()
        os.fsync(fh.fileno())
    os.replace(tmp, path)


def read_sectioned_ini(path: Path) -> dict[str, dict[str, str]]:
    """Read a sectioned INI file into {section_lower: {key: value}}."""
    result: dict[str, dict[str, str]] = {}
    if not path.is_file():
        return result
    current = ""
    for raw in path.read_text(encoding="utf-8-sig", errors="replace").splitlines():
        stripped = raw.strip()
        if not stripped or stripped.startswith(";") or stripped.startswith("#"):
            continue
        sm = _SECTION_RE.match(stripped)
        if sm:
            current = sm.group(1).strip().lower()
            result.setdefault(current, {})
            continue
        km = _KV_RE.match(raw)
        if km:
            key = km.group(2).strip()
            val = km.group(4).strip()
            result.setdefault(current, {})[key] = val
    return result


def write_sectioned_ini(
    path: Path,
    updates: dict[str, dict[str, str]],
    remove_keys: tuple[str, ...] = (),
    default_header: str = "; Solstice VI Native settings (100% live-editable in F1)",
) -> dict[str, int]:
    """Update a sectioned INI file in-place while preserving comments, order & unknown keys."""
    if path.is_file():
        lines = path.read_text(encoding="utf-8-sig", errors="replace").splitlines()
    else:
        lines = [default_header, ""]

    remove_set = {k.strip().lower() for k in remove_keys}
    norm_updates: dict[str, dict[str, str]] = {}
    for sec, kv in updates.items():
        s_key = sec.strip().lower()
        norm_updates[s_key] = {k.strip(): str(v).strip() for k, v in kv.items()}

    # Build key -> section lookup so keys moved across updates are handled cleanly.
    updated = 0
    inserted = 0
    removed = 0
    seen: dict[str, set[str]] = {sec: set() for sec in norm_updates}

    # Pass 1: remove explicitly stripped keys and update existing keys in their sections.
    new_lines: list[str] = []
    current_sec = ""
    for line in lines:
        stripped = line.strip()
        sm = _SECTION_RE.match(stripped)
        if sm:
            current_sec = sm.group(1).strip().lower()
            new_lines.append(line)
            continue
        if stripped and not stripped.startswith(";") and not stripped.startswith("#"):
            km = _KV_RE.match(line)
            if km:
                key = km.group(2).strip()
                key_lo = key.lower()
                if key_lo in remove_set:
                    removed += 1
                    continue
                sec_map = norm_updates.get(current_sec)
                if sec_map is not None:
                    matched_key = next((k for k in sec_map if k.lower() == key_lo), None)
                    if matched_key is not None:
                        new_lines.append(f"{km.group(1)}{matched_key} = {sec_map[matched_key]}")
                        seen[current_sec].add(matched_key.lower())
                        updated += 1
                        continue
        new_lines.append(line)

    # Pass 2: insert missing keys at the end of each section (or create new section).
    for sec, kv in norm_updates.items():
        missing = [(k, kv[k]) for k in sorted(kv) if k.lower() not in seen.get(sec, set())]
        if not missing:
            continue
        sec_start = -1
        for i, line in enumerate(new_lines):
            sm = _SECTION_RE.match(line.strip())
            if sm and sm.group(1).strip().lower() == sec:
                sec_start = i
                break
        if sec_start >= 0:
            sec_end = len(new_lines)
            for i in range(sec_start + 1, len(new_lines)):
                if _SECTION_RE.match(new_lines[i].strip()):
                    sec_end = i
                    break
            insert_at = sec_start + 1
            for i in range(sec_end - 1, sec_start, -1):
                st = new_lines[i].strip()
                if st and not st.startswith(";") and not st.startswith("#") and _KV_RE.match(new_lines[i]):
                    insert_at = i + 1
                    break
            for k, v in missing:
                new_lines.insert(insert_at, f"{k} = {v}")
                insert_at += 1
                inserted += 1
        else:
            if new_lines and new_lines[-1].strip():
                new_lines.append("")
            new_lines.append(f"[{sec}]")
            for k, v in missing:
                new_lines.append(f"{k} = {v}")
                inserted += 1

    text = "\n".join(new_lines).rstrip("\n") + "\n"
    atomic_write_text(path, text)
    return {"updated": updated, "inserted": inserted, "removed": removed}


def read_flat_ini(path: Path) -> dict[str, str]:
    """Read a flat key = value INI file (menu_style.ini)."""
    out: dict[str, str] = {}
    if not path.is_file():
        return out
    for raw in path.read_text(encoding="utf-8-sig", errors="replace").splitlines():
        st = raw.strip()
        if not st or st.startswith(";") or st.startswith("#") or st.startswith("["):
            continue
        km = _KV_RE.match(raw)
        if km:
            out[km.group(2).strip()] = km.group(4).strip()
    return out


def write_flat_ini(path: Path, updates: dict[str, str]) -> dict[str, int]:
    """Update a flat key = value INI file preserving comments and unknown keys."""
    lines = (
        path.read_text(encoding="utf-8-sig", errors="replace").splitlines()
        if path.is_file()
        else []
    )
    norm = {k.strip(): str(v).strip() for k, v in updates.items()}
    seen: set[str] = set()
    updated = 0
    inserted = 0
    for i, line in enumerate(lines):
        st = line.strip()
        if not st or st.startswith(";") or st.startswith("#") or st.startswith("["):
            continue
        km = _KV_RE.match(line)
        if km:
            key = km.group(2).strip()
            matched = next((k for k in norm if k.lower() == key.lower()), None)
            if matched is not None:
                lines[i] = f"{km.group(1)}{matched} = {norm[matched]}"
                seen.add(matched.lower())
                updated += 1
    for k in sorted(norm):
        if k.lower() not in seen:
            lines.append(f"{k} = {norm[k]}")
            inserted += 1
    text = "\n".join(lines).rstrip("\n") + "\n"
    atomic_write_text(path, text)
    return {"updated": updated, "inserted": inserted}


def read_truekeys_ini(path: Path) -> dict[str, Any]:
    """Read %LOCALAPPDATA%/darner/truekeys.ini preserving section structure."""
    if not path.is_file():
        return {"exists": False, "path": str(path), "sections": {}}
    sections = read_sectioned_ini(path)
    return {"exists": True, "path": str(path), "sections": sections}


def write_truekeys_ini(path: Path, section_updates: dict[str, dict[str, str]]) -> dict[str, int]:
    """Update specific sections/keys in truekeys.ini without disturbing comments or other sections."""
    return write_sectioned_ini(
        path,
        section_updates,
        default_header="# truekeys.ini — Solstice VI / TrueKeys PC KBM configuration",
    )


def _sanitize_pipe_field(raw: Any, fallback: str = "", max_len: int = 48) -> str:
    text = str(raw if raw is not None else "").replace("|", " ").replace("\r", " ").replace("\n", " ").strip()
    if not text:
        return fallback
    return text[:max_len]


def _finite_float(raw: Any, default: float = 0.0) -> float:
    try:
        val = float(raw)
        return val if math.isfinite(val) else default
    except (TypeError, ValueError):
        return default


def read_bookmarks(path: Path) -> list[dict[str, Any]]:
    """Read trainer_bookmarks.ini (format: name|x|y|z|heading_deg)."""
    items: list[dict[str, Any]] = []
    if not path.is_file():
        return items
    for raw in path.read_text(encoding="utf-8-sig", errors="replace").splitlines():
        line = raw.strip()
        if not line:
            continue
        parts = [p.strip() for p in line.split("|")]
        if len(parts) < 4:
            continue
        try:
            x, y, z = float(parts[1]), float(parts[2]), float(parts[3])
        except ValueError:
            continue
        if not (math.isfinite(x) and math.isfinite(y) and math.isfinite(z)):
            continue
        heading = _finite_float(parts[4], 0.0) if len(parts) >= 5 else 0.0
        name = _sanitize_pipe_field(parts[0], fallback=f"Spot {len(items) + 1}")
        items.append({"name": name, "x": round(x, 3), "y": round(y, 3), "z": round(z, 3), "heading_deg": round(heading, 1)})
    return items


def write_bookmarks(path: Path, items: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """Write trainer_bookmarks.ini in exact Darner/Solstice Native Trainer pipe format."""
    cleaned: list[dict[str, Any]] = []
    lines = ["# Solstice VI Native Trainer bookmarks: name|x|y|z|heading_deg"]
    for idx, item in enumerate(items, start=1):
        name = _sanitize_pipe_field(item.get("name"), fallback=f"Spot {idx}")
        x = _finite_float(item.get("x"), 0.0)
        y = _finite_float(item.get("y"), 0.0)
        z = _finite_float(item.get("z"), 0.0)
        heading = _finite_float(item.get("heading_deg"), 0.0)
        entry = {"name": name, "x": round(x, 3), "y": round(y, 3), "z": round(z, 3), "heading_deg": round(heading, 1)}
        cleaned.append(entry)
        lines.append(f"{name}|{x:.3f}|{y:.3f}|{z:.3f}|{heading:.1f}")
    atomic_write_text(path, "\n".join(lines) + "\n")
    return cleaned


MAX_GARAGE_SLOTS: int = 16


def _parse_hex_int(raw: Any, default: int = 0, bits: int = 32) -> int:
    if isinstance(raw, int):
        val = raw
    else:
        s = str(raw if raw is not None else "").strip()
        if not s:
            return default
        try:
            if s.lower().startswith("0x"):
                val = int(s, 16)
            elif all(c in "0123456789abcdefABCDEF" for c in s):
                val = int(s, 16)
            else:
                val = int(s, 10)
        except ValueError:
            return default
    mask = (1 << bits) - 1
    return val & mask


def read_garage(path: Path) -> list[dict[str, Any]]:
    """Read trainer_garage.ini matching Solstice VI F4 native trainer 13-field pipe schema.

    Schema: name|model_hex|paint1|paint2|tint|armor|tyres|glass|boost|x|y|z|heading
    """
    items: list[dict[str, Any]] = []
    if not path.is_file():
        return items
    for raw in path.read_text(encoding="utf-8-sig", errors="replace").splitlines():
        line = raw.strip()
        if not line or line.startswith("# Solstice") or line.startswith("; "):
            continue
        parts = [p.strip() for p in line.split("|")]
        if len(parts) < 13:
            continue
        model_key = _parse_hex_int(parts[1], 0, 64)
        if model_key == 0:
            continue
        try:
            x, y, z = float(parts[9]), float(parts[10]), float(parts[11])
        except ValueError:
            continue
        if not (math.isfinite(x) and math.isfinite(y) and math.isfinite(z)):
            continue
        heading = _finite_float(parts[12], 0.0)
        items.append({
            "name": _sanitize_pipe_field(parts[0], fallback=f"Garage Slot {len(items) + 1}"),
            "model_key": f"{model_key:016X}",
            "primary_paint": f"{_parse_hex_int(parts[2], 0, 32):08X}",
            "secondary_paint": f"{_parse_hex_int(parts[3], 0, 32):08X}",
            "tint": f"{_parse_hex_int(parts[4], 0, 32):08X}",
            "armor": f"{_parse_hex_int(parts[5], 0, 32):08X}",
            "tyres": f"{_parse_hex_int(parts[6], 0, 32):08X}",
            "glass": f"{_parse_hex_int(parts[7], 0, 32):08X}",
            "boost": f"{_parse_hex_int(parts[8], 0, 32):08X}",
            "x": round(x, 3),
            "y": round(y, 3),
            "z": round(z, 3),
            "heading_deg": round(heading, 1),
        })
        if len(items) >= MAX_GARAGE_SLOTS:
            break
    return items


def write_garage(path: Path, items: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """Write trainer_garage.ini atomically in exact Solstice VI F4 13-field pipe format (<=16 slots)."""
    cleaned: list[dict[str, Any]] = []
    lines = ["# Solstice VI Personal Garage: name|model|paint1|paint2|tint|armor|tyres|glass|boost|x|y|z|heading"]
    for idx, item in enumerate(items[:MAX_GARAGE_SLOTS], start=1):
        model_key = _parse_hex_int(item.get("model_key", item.get("model", 0)), 0, 64)
        if model_key == 0:
            continue
        name = _sanitize_pipe_field(item.get("name"), fallback=f"Garage Slot {idx}")
        p1 = _parse_hex_int(item.get("primary_paint", item.get("primary", 0)), 0, 32)
        p2 = _parse_hex_int(item.get("secondary_paint", item.get("secondary", 0)), 0, 32)
        tint = _parse_hex_int(item.get("tint", 0), 0, 32)
        armor = _parse_hex_int(item.get("armor", 0), 0, 32)
        tyres = _parse_hex_int(item.get("tyres", 0), 0, 32)
        glass = _parse_hex_int(item.get("glass", 0), 0, 32)
        boost = _parse_hex_int(item.get("boost", 0), 0, 32)
        x = _finite_float(item.get("x"), 0.0)
        y = _finite_float(item.get("y"), 0.0)
        z = _finite_float(item.get("z"), 0.0)
        heading = _finite_float(item.get("heading_deg"), 0.0)
        entry = {
            "name": name,
            "model_key": f"{model_key:016X}",
            "primary_paint": f"{p1:08X}",
            "secondary_paint": f"{p2:08X}",
            "tint": f"{tint:08X}",
            "armor": f"{armor:08X}",
            "tyres": f"{tyres:08X}",
            "glass": f"{glass:08X}",
            "boost": f"{boost:08X}",
            "x": round(x, 3),
            "y": round(y, 3),
            "z": round(z, 3),
            "heading_deg": round(heading, 1),
        }
        cleaned.append(entry)
        lines.append(
            f"{name}|{model_key:016X}|{p1:08X}|{p2:08X}|{tint:08X}|{armor:08X}|"
            f"{tyres:08X}|{glass:08X}|{boost:08X}|{x:.3f}|{y:.3f}|{z:.3f}|{heading:.1f}"
        )
    atomic_write_text(path, "\n".join(lines) + "\n")
    return cleaned


DEFAULT_SOLSTICE_PROFILE: dict[str, Any] = {
    "active_preset": "high_fps_rt",
    "fov": {
        "stock_fov": False,
        "third_person_fov": "+10",
        "vehicle_fov": "+18",
        "vehicle_speed_fov": 6,
    },
    "engine": {
        "async_compute": False,
        "mesh_multidraw": True,
        "char_graph": True,
        "fsr_rtao": "off",
        "exact_fp": False,
        "aniso_all": True,
        "fg_car_fix": True,
        "fg_earlier_depth": True,
        "fg_edge_fix": True,
        "waitable_swapchain": True,
        "fast_simulation": True,
        "fsr_version": "auto",
        "fsr4_int8": True,
        "gpu_profile": False,
    },
    "audio": {
        "spatial_mode": "auto",
        "hdr10_peak_nits": 1000,
    },
    "debug_env": {},
}


def read_solstice_profile(path: Path) -> dict[str, Any]:
    """Read solstice_profile.json merged over safe defaults."""
    merged = json.loads(json.dumps(DEFAULT_SOLSTICE_PROFILE))
    if not path.is_file():
        return merged
    try:
        loaded = json.loads(path.read_text(encoding="utf-8"))
        if isinstance(loaded, dict):
            if isinstance(loaded.get("active_preset"), str):
                merged["active_preset"] = loaded["active_preset"]
            for group in ("fov", "engine", "audio"):
                if isinstance(loaded.get(group), dict):
                    merged[group].update(loaded[group])
            if isinstance(loaded.get("debug_env"), dict):
                merged["debug_env"] = {
                    str(k): str(v) for k, v in loaded["debug_env"].items() if str(k).strip() and str(v).strip()
                }
    except (OSError, json.JSONDecodeError):
        pass
    return merged


def write_solstice_profile(path: Path, profile: dict[str, Any]) -> dict[str, Any]:
    """Persist solstice_profile.json atomically."""
    merged = json.loads(json.dumps(DEFAULT_SOLSTICE_PROFILE))
    if isinstance(profile.get("active_preset"), str):
        merged["active_preset"] = profile["active_preset"]
    for group in ("fov", "engine", "audio"):
        if isinstance(profile.get(group), dict):
            merged[group].update(profile[group])
    if isinstance(profile.get("debug_env"), dict):
        merged["debug_env"] = {
            str(k): str(v) for k, v in profile["debug_env"].items() if str(k).strip() and str(v).strip()
        }
    atomic_write_text(path, json.dumps(merged, indent=2) + "\n")
    return merged
