"""Searchable Solstice VI `DARNER_*` Runtime & Debug Switch catalog and validator.

Inspired by Tequila v0.8.2's searchable Debug Tab, exposing verified Solstice VI runtime
switches (`DIRECT_QUEUE_COMMON`, `DARNER_REBAR_DIRECT_MODES`, `DARNER_RAY_BIN_OPT`,
`DARNER_ANISO`, `DARNER_FAST_STARTUP`, VRR Ceiling, etc.) with safe defaults, strict
validation, and 1-click reset.
"""

from __future__ import annotations

import re
from typing import Any

_ENV_NAME_RE = re.compile(r"^DARNER_[A-Z0-9_]{2,64}$")
_ENV_VAL_RE = re.compile(r"^[A-Za-z0-9_.,:/+\- ]{1,96}$")
MAX_DEBUG_OVERRIDES: int = 64

DEBUG_SWITCHES: tuple[dict[str, Any], ...] = (
    # ---- RDNA 2 & Coherence ----
    {
        "name": "DARNER_DIRECT_HOME",
        "category": "RDNA 2 & Coherence",
        "kind": "bool",
        "default": "1",
        "options": ["1", "0"],
        "risk": "safe",
        "summary": "Keep RT & depth targets resting in DIRECT_QUEUE_COMMON (avoids AMD DCC/HTILE decompress stalls).",
    },
    {
        "name": "DARNER_RAY_BIN_OPT",
        "category": "Ray Tracing",
        "kind": "bool",
        "default": "1",
        "options": ["1", "0"],
        "risk": "safe",
        "summary": "Enable Wave 26 RDNA 2 ray-binning & procedural-skip (0x200) RT shader optimizations.",
    },
    {
        "name": "DARNER_UNIFIED_BINDLESS",
        "category": "RDNA 2 & Coherence",
        "kind": "bool",
        "default": "1",
        "options": ["1", "0"],
        "risk": "tuning",
        "summary": "Use SM 6.6 Hybrid Bindless 3-RS collapse (99.9% unified pipelines, zero space2 tables).",
    },
    {
        "name": "DARNER_MESH_MULTIDRAW",
        "category": "RDNA 2 & Coherence",
        "kind": "bool",
        "default": "1",
        "options": ["1", "0"],
        "risk": "safe",
        "summary": "Coalesce direct and indirect RDNA 2 mesh-shader multidraw batches.",
    },
    {
        "name": "DARNER_NARROW_BARRIERS",
        "category": "RDNA 2 & Coherence",
        "kind": "bool",
        "default": "1",
        "options": ["1", "0"],
        "risk": "safe",
        "summary": "Use narrow Enhanced Barriers on RDNA 2 UAV/graphics transitions.",
    },
    {
        "name": "DARNER_DCC_CASTS",
        "category": "RDNA 2 & Coherence",
        "kind": "enum",
        "default": "auto",
        "options": ["auto", "on", "off"],
        "risk": "tuning",
        "summary": "Control AMD DCC castable-format tracking on render targets.",
    },
    {
        "name": "DARNER_ANISO",
        "category": "RDNA 2 & Coherence",
        "kind": "enum",
        "default": "16",
        "options": ["16", "8", "4", "1"],
        "risk": "safe",
        "summary": "Global anisotropic filtering level across dynamic and embedded static samplers.",
    },
    {
        "name": "DARNER_ANISO_ALL",
        "category": "RDNA 2 & Coherence",
        "kind": "bool",
        "default": "1",
        "options": ["1", "0"],
        "risk": "safe",
        "summary": "Promote all eligible samplers (including oblique road/ground embedded samplers) to 16x AF.",
    },
    # ---- ReBAR & Memory ----
    {
        "name": "DARNER_REBAR_DIRECT_MODES",
        "category": "ReBAR & Memory",
        "kind": "enum",
        "default": "0x24",
        "options": ["0x24", "0x20", "0x00"],
        "risk": "tuning",
        "summary": "Fence-gated direct ReBAR GPU_UPLOAD bitmask (0x24 = Ring+Write, 0x20 = Ring only, 0x00 = Off).",
    },
    {
        "name": "DARNER_REBAR_DIRECT_LOCK",
        "category": "ReBAR & Memory",
        "kind": "bool",
        "default": "1",
        "options": ["1", "0"],
        "risk": "safe",
        "summary": "Write mapped dynamic buffers straight to PCIe Resizable BAR upload heap.",
    },
    {
        "name": "DARNER_PC_LARGE_HEAP",
        "category": "ReBAR & Memory",
        "kind": "bool",
        "default": "1",
        "options": ["1", "0"],
        "risk": "safe",
        "summary": "Allocate 16 MiB large-VRAM heaps to reduce WDDM fragmentation.",
    },
    {
        "name": "DARNER_CARD_BUDGET_MB",
        "category": "ReBAR & Memory",
        "kind": "text",
        "default": "auto",
        "options": [],
        "risk": "tuning",
        "summary": "Override reported GPU VRAM budget in MiB (leave 'auto' for live DXGI 16 GiB query).",
    },
    {
        "name": "DARNER_STREAM_BUDGET_MB",
        "category": "ReBAR & Memory",
        "kind": "text",
        "default": "auto",
        "options": [],
        "risk": "tuning",
        "summary": "Override RAGE texture streaming pool cap in MiB.",
    },
    # ---- Ray Tracing ----
    {
        "name": "DARNER_RT_PREFER_DYNAMIC_TRACE",
        "category": "Ray Tracing",
        "kind": "bool",
        "default": "1",
        "options": ["1", "0"],
        "risk": "safe",
        "summary": "Upgrade fresh dynamic BLAS builds on ACE to PREFER_FAST_TRACE for faster RTGI/reflections.",
    },
    {
        "name": "DARNER_RT_DYNAMIC_FAST_BUILD",
        "category": "Ray Tracing",
        "kind": "bool",
        "default": "0",
        "options": ["0", "1"],
        "risk": "tuning",
        "summary": "Force PREFER_FAST_BUILD on dynamic BLAS (opt-in diagnostic fallback; slower ray trace).",
    },
    {
        "name": "DARNER_BATCH_BVH_UNPACK",
        "category": "Ray Tracing",
        "kind": "bool",
        "default": "1",
        "options": ["1", "0"],
        "risk": "safe",
        "summary": "44.2x batched BVH vertex unpack (coalesces 120 binds / 60 UAV barriers to 2 / 1).",
    },
    {
        "name": "DARNER_ASYNC_BVH",
        "category": "Ray Tracing",
        "kind": "bool",
        "default": "1",
        "options": ["1", "0"],
        "risk": "safe",
        "summary": "Offload BLAS/TLAS builds onto the concurrent ACE Async Compute queue.",
    },
    {
        "name": "DARNER_FSR_RTAO",
        "category": "Ray Tracing",
        "kind": "enum",
        "default": "off",
        "options": ["off", "half", "full"],
        "risk": "tuning",
        "summary": "Standalone FidelityFX ray-traced ambient occlusion pass resolution.",
    },
    {
        "name": "DARNER_SHADOW_CASCADE_RES",
        "category": "Ray Tracing",
        "kind": "enum",
        "default": "2048",
        "options": ["2048", "3072", "4096"],
        "risk": "tuning",
        "summary": "Directional shadow cascade atlas width (2048 Stock / 3072 High / 4096 Ultra).",
    },
    # ---- Pacing & VRR ----
    {
        "name": "DARNER_VRR_CEILING",
        "category": "Pacing & VRR",
        "kind": "enum",
        "default": "auto",
        "options": ["auto", "162", "141", "117", "off"],
        "risk": "safe",
        "summary": "Enforce FreeSync/G-Sync VRR refresh-minus-3 Hz floor (162 Hz @ 165 Hz) inside FG & frame pacer.",
    },
    {
        "name": "DARNER_TEARING",
        "category": "Pacing & VRR",
        "kind": "bool",
        "default": "1",
        "options": ["1", "0"],
        "risk": "safe",
        "summary": "Keep DXGI_PRESENT_ALLOW_TEARING ON for MPO Independent Flip across FreeSync VRR + FG.",
    },
    {
        "name": "DARNER_NO_WAITABLE_SWAPCHAIN",
        "category": "Pacing & VRR",
        "kind": "bool",
        "default": "0",
        "options": ["0", "1"],
        "risk": "diagnostic",
        "summary": "Disable 1-frame waitable swapchain latency cap (set 1 only for A/B latency bisect).",
    },
    {
        "name": "DARNER_AMD_ANTILAG2",
        "category": "Pacing & VRR",
        "kind": "bool",
        "default": "1",
        "options": ["1", "0"],
        "risk": "safe",
        "summary": "Enable AMD Anti-Lag 2 low-latency input pacing on RDNA 2.",
    },
    {
        "name": "DARNER_POSTFX_SHARPEN",
        "category": "Pacing & VRR",
        "kind": "enum",
        "default": "1.0",
        "options": ["0.0", "0.5", "1.0"],
        "risk": "tuning",
        "summary": "Scale RAGE stock post-FX sharpening pass (set 0.0 to avoid double-sharpening with RCAS).",
    },
    # ---- Startup & CPU ----
    {
        "name": "DARNER_FAST_STARTUP",
        "category": "Startup & CPU",
        "kind": "bool",
        "default": "1",
        "options": ["1", "0"],
        "risk": "safe",
        "summary": "Accelerate boot-to-world initialization with in-memory shaders.rpf & fast load polling.",
    },
    {
        "name": "DARNER_JOB_SHARE",
        "category": "Startup & CPU",
        "kind": "bool",
        "default": "1",
        "options": ["1", "0"],
        "risk": "safe",
        "summary": "Grant full 16-thread worker share on 7800X3D instead of console 5/16 job serialization.",
    },
    {
        "name": "DARNER_TREE_FADE",
        "category": "Startup & CPU",
        "kind": "enum",
        "default": "2.0",
        "options": ["1.0", "2.0"],
        "risk": "safe",
        "summary": "Tree imposter-to-3D crossfade distance multiplier (2.0 = 10 m eliminates driving pop-in).",
    },
    {
        "name": "DARNER_HAIR_SHADOW",
        "category": "Startup & CPU",
        "kind": "bool",
        "default": "1",
        "options": ["1", "0"],
        "risk": "safe",
        "summary": "Enable backlit hair sun-glow artifact correction.",
    },
    {
        "name": "DARNER_FAST_SIMULATION",
        "category": "Startup & CPU",
        "kind": "bool",
        "default": "0",
        "options": ["0", "1"],
        "risk": "tuning",
        "summary": "PengVIn 11-site distance simulation throttling (OFF by default on all 4 Reference Presets).",
    },
    {
        "name": "DARNER_OCCLUSION_AVX",
        "category": "Startup & CPU",
        "kind": "bool",
        "default": "1",
        "options": ["1", "0"],
        "risk": "safe",
        "summary": "Mothercore bit-exact AVX2+FMA software occlusion rasterizer.",
    },
    # ---- Diagnostics & Telemetry ----
    {
        "name": "DARNER_GPU_PROFILE",
        "category": "Diagnostics",
        "kind": "bool",
        "default": "0",
        "options": ["0", "1"],
        "risk": "diagnostic",
        "summary": "Log Top-12 Graphics + ACE Async Compute pass timings to gpu-profile.txt every 300 frames.",
    },
    {
        "name": "DARNER_D3D12_DRED",
        "category": "Diagnostics",
        "kind": "enum",
        "default": "off",
        "options": ["off", "faults", "full"],
        "risk": "diagnostic",
        "summary": "Enable D3D12 Device Removed Extended Data breadcrumbs on GPU hang.",
    },
)

SWITCHES_BY_NAME: dict[str, dict[str, Any]] = {s["name"]: s for s in DEBUG_SWITCHES}


def validate_debug_env(raw: dict[str, Any]) -> dict[str, str]:
    """Strictly validate a mapping of `DARNER_*` runtime switch overrides."""
    if not isinstance(raw, dict):
        raise ValueError("Expected 'overrides' object mapping DARNER_* names to values")
    if len(raw) > MAX_DEBUG_OVERRIDES:
        raise ValueError(f"At most {MAX_DEBUG_OVERRIDES} debug switch overrides are allowed")
    cleaned: dict[str, str] = {}
    for raw_k, raw_v in raw.items():
        key = str(raw_k or "").strip().upper()
        if not _ENV_NAME_RE.match(key):
            raise ValueError(f"Invalid switch name '{raw_k}' — must match DARNER_[A-Z0-9_]+")
        val = str(raw_v if raw_v is not None else "").strip()
        if not val:
            continue  # Blank value removes override (reverts to safe default)
        if not _ENV_VAL_RE.match(val):
            raise ValueError(f"Invalid value for {key}: disallowed characters")
        spec = SWITCHES_BY_NAME.get(key)
        if spec and val == spec["default"]:
            continue  # Equal to safe default -> no redundant override needed
        cleaned[key] = val
    return cleaned


def catalog_with_state(active_overrides: dict[str, str]) -> dict[str, Any]:
    """Combine static switch catalog with active profile overrides + custom overrides."""
    items: list[dict[str, Any]] = []
    seen: set[str] = set()
    for spec in DEBUG_SWITCHES:
        name = spec["name"]
        seen.add(name)
        override_val = active_overrides.get(name)
        items.append({
            **spec,
            "override": override_val if override_val is not None else "",
            "effective": override_val if override_val is not None else spec["default"],
            "modified": override_val is not None and override_val != spec["default"],
        })
    custom: list[dict[str, Any]] = []
    for k, v in sorted(active_overrides.items()):
        if k not in seen:
            custom.append({
                "name": k,
                "category": "Custom Override",
                "kind": "text",
                "default": "",
                "options": [],
                "risk": "diagnostic",
                "summary": "Custom user-specified DARNER_* runtime override.",
                "override": v,
                "effective": v,
                "modified": True,
            })
    all_items = items + custom
    categories = ["All", "Modified"] + list(dict.fromkeys(s["category"] for s in all_items))
    return {
        "ok": True,
        "count": len(all_items),
        "modified_count": sum(1 for s in all_items if s["modified"]),
        "categories": categories,
        "overrides": dict(active_overrides),
        "switches": all_items,
    }
