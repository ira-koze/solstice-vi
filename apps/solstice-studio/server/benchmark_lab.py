"""Benchmark & Playtime Session Lab (`GET /api/benchmarks`).

Parses up to the 25 most recent `%LOCALAPPDATA%/darner/logs/darner-play-*.log` session logs,
deduplicating outer `darner.exe` wrapper logs when a paired `-native.log` exists, and caches
parsed session metrics in memory by `(mtime_ns, size)` for sub-millisecond repeat queries.
"""

from __future__ import annotations

import datetime as dt
import math
import re
import threading
from pathlib import Path
from typing import Any

MAX_RECENT_RUNS: int = 25
MAX_SPARKLINE_SAMPLES: int = 48

_PLAY_FILENAME_RE = re.compile(
    r"^darner-play-(\d{8})-(\d{6})-(\d+)(?:-(native|classic))?\.log$",
    re.IGNORECASE,
)
_ISO_TS_RE = re.compile(r"^(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2})(?:\.(\d+))?Z\b")
_RENDER_FRAMES_RE = re.compile(
    r"darner_pc::render::frames:\s*([0-9.]+)\s+fps,\s*([0-9.]+)\s+ms a frame(?:,\s*the longest\s+([0-9.]+)\s+ms)?(?:;\s*(\d+)\s+of\s+\d+\s+MiB on the card)?"
)
_HOST_FPS_RE = re.compile(r"darner_gpu::host:\s*([0-9.]+)\s+fps,\s*([0-9.]+)\s+ms/frame")
_RENDER_SUMMARY_RE = re.compile(r"PC renderer:\s*(\d+)\s+frames,\s*(\d+)\s+s\b")
_FSR_MADE_RE = re.compile(
    r"FSR:\s*made for at most\s*\[(\d+),\s*(\d+)\]\s*to\s*\[(\d+),\s*(\d+)\][^:]*:\s*(FSR\s+[0-9.]+)"
)
_FSR_DISPATCH_RE = re.compile(
    r"FSR:\s*steady-state dispatch\s*\[(\d+),\s*(\d+)\]\s*->\s*\[(\d+),\s*(\d+)\]"
)
_UPSCALER_BEGIN_RE = re.compile(
    r"upscaler:\s*the engine begins with it:\s*at most\s*\[(\d+),\s*(\d+)\],\s*to\s*\[(\d+),\s*(\d+)\]"
)
_BACKBUFFER_OUT_RE = re.compile(r"for the back buffers of an output of\s*(\d+x\d+)")
_FG_ACTIVE_RE = re.compile(r"\bframe[_ ]generation\s*[=:]\s*(2x|3x|4x|off)\b", re.IGNORECASE)
_FG_MADE_RE = re.compile(r"FSR frame generation|fsr_generated|screen_generated.*?\b(2x|3x|4x)\b", re.IGNORECASE)
_CLEAN_END_RE = re.compile(r"the game ends:|exited with code 0\b")
_CRASH_MARKER_RE = re.compile(
    r"host GPU device removed|host GPU failure|unhandled exception|0x887A000[567]|0xC0000005|panicked at",
    re.IGNORECASE,
)


def _parse_iso_epoch(ts_text: str, frac: str | None = None) -> float | None:
    try:
        base = dt.datetime.strptime(ts_text, "%Y-%m-%dT%H:%M:%S").replace(tzinfo=dt.timezone.utc)
        epoch = base.timestamp()
        if frac:
            epoch += float(f"0.{frac[:6]}")
        return epoch
    except ValueError:
        return None


def _percentile(sorted_vals: list[float], q: float) -> float:
    if not sorted_vals:
        return 0.0
    if len(sorted_vals) == 1:
        return sorted_vals[0]
    pos = max(0.0, min(1.0, q)) * (len(sorted_vals) - 1)
    lo = int(math.floor(pos))
    hi = int(math.ceil(pos))
    if lo == hi:
        return sorted_vals[lo]
    weight = pos - lo
    return sorted_vals[lo] * (1.0 - weight) + sorted_vals[hi] * weight


def _downsample(values: list[float], limit: int = MAX_SPARKLINE_SAMPLES) -> list[float]:
    if len(values) <= limit:
        return [round(v, 1) for v in values]
    step = (len(values) - 1) / float(limit - 1)
    return [round(values[int(round(i * step))], 1) for i in range(limit)]


def parse_play_log(path: Path) -> dict[str, Any]:
    """Parse a single `darner-play-*.log` file into a normalized benchmark session record."""
    m_name = _PLAY_FILENAME_RE.match(path.name)
    started_iso = ""
    engine = "native" if path.name.lower().endswith("-native.log") else "classic"
    run_id = path.stem

    if m_name:
        ymd, hms, pid, kind = m_name.groups()
        run_id = f"{ymd}-{hms}-{pid}"
        if kind:
            engine = "native" if kind.lower() == "native" else "classic"
        try:
            started_dt = dt.datetime.strptime(f"{ymd}{hms}", "%Y%m%d%H%M%S").replace(tzinfo=dt.timezone.utc)
            started_iso = started_dt.strftime("%Y-%m-%dT%H:%M:%SZ")
        except ValueError:
            started_iso = ""

    first_ts: float | None = None
    last_ts: float | None = None
    first_iso = ""

    render_fps: list[float] = []
    render_ms: list[float] = []
    longest_ms: list[float] = []
    host_fps: list[float] = []
    host_ms: list[float] = []
    vram_peaks: list[int] = []

    summary_frames = 0
    summary_seconds = 0
    resolution = ""
    render_resolution = ""
    upscaler = ""
    frame_gen = "off"
    saw_clean_end = False
    saw_crash = False
    saw_native_marker = engine == "native"

    try:
        text = path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        text = ""

    for line in text.splitlines():
        tm = _ISO_TS_RE.match(line)
        if tm:
            ep = _parse_iso_epoch(tm.group(1), tm.group(2))
            if ep is not None:
                if first_ts is None:
                    first_ts = ep
                    first_iso = f"{tm.group(1)}Z"
                last_ts = ep

        if "darner_pc::" in line:
            saw_native_marker = True

        rf = _RENDER_FRAMES_RE.search(line)
        if rf:
            fps_v = float(rf.group(1))
            ms_v = float(rf.group(2))
            if fps_v > 0.0:
                render_fps.append(fps_v)
            if ms_v > 0.0:
                render_ms.append(ms_v)
            if rf.group(3):
                longest_ms.append(float(rf.group(3)))
            if rf.group(4):
                vram_peaks.append(int(rf.group(4)))
            continue

        hf = _HOST_FPS_RE.search(line)
        if hf:
            fps_v = float(hf.group(1))
            ms_v = float(hf.group(2))
            if fps_v > 0.0:
                host_fps.append(fps_v)
            if ms_v > 0.0:
                host_ms.append(ms_v)

        sm = _RENDER_SUMMARY_RE.search(line)
        if sm:
            summary_frames = max(summary_frames, int(sm.group(1)))
            summary_seconds = max(summary_seconds, int(sm.group(2)))

        fm = _FSR_MADE_RE.search(line)
        if fm:
            render_resolution = f"{fm.group(1)}x{fm.group(2)}"
            resolution = f"{fm.group(3)}x{fm.group(4)}"
            upscaler = fm.group(5).strip()
        else:
            fd = _FSR_DISPATCH_RE.search(line)
            if fd:
                render_resolution = f"{fd.group(1)}x{fd.group(2)}"
                resolution = f"{fd.group(3)}x{fd.group(4)}"
                if not upscaler:
                    upscaler = "FSR"
            else:
                ub = _UPSCALER_BEGIN_RE.search(line)
                if ub:
                    render_resolution = render_resolution or f"{ub.group(1)}x{ub.group(2)}"
                    resolution = resolution or f"{ub.group(3)}x{ub.group(4)}"

        if not resolution:
            bm = _BACKBUFFER_OUT_RE.search(line)
            if bm:
                resolution = bm.group(1)

        fgm = _FG_ACTIVE_RE.search(line)
        if fgm:
            frame_gen = fgm.group(1).lower()
        elif frame_gen == "off":
            fg2 = _FG_MADE_RE.search(line)
            if fg2:
                frame_gen = (fg2.group(1) or "2x").lower()

        if _CLEAN_END_RE.search(line):
            saw_clean_end = True
        if _CRASH_MARKER_RE.search(line):
            saw_crash = True

    if saw_native_marker:
        engine = "native"

    if first_iso:
        started_iso = first_iso
    elif not started_iso:
        try:
            started_iso = dt.datetime.fromtimestamp(path.stat().st_mtime, tz=dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
        except OSError:
            started_iso = "1970-01-01T00:00:00Z"

    duration_seconds = summary_seconds
    if duration_seconds <= 0 and first_ts is not None and last_ts is not None and last_ts >= first_ts:
        duration_seconds = int(round(last_ts - first_ts))

    fps_series = render_fps if render_fps else host_fps
    ms_series = render_ms if render_ms else host_ms

    frames = summary_frames
    if frames <= 0 and fps_series and duration_seconds > 0:
        frames = int(round((sum(fps_series) / len(fps_series)) * duration_seconds))

    if fps_series:
        avg_fps = round(sum(fps_series) / len(fps_series), 1)
        sorted_fps = sorted(fps_series)
        p1_low_fps: float | None = round(_percentile(sorted_fps, 0.01), 1)
    elif frames > 0 and duration_seconds > 0:
        avg_fps = round(frames / float(duration_seconds), 1)
        p1_low_fps = None
    else:
        avg_fps = 0.0
        p1_low_fps = None

    if ms_series:
        sorted_ms = sorted(ms_series)
        median_ms: float | None = round(_percentile(sorted_ms, 0.50), 2)
        spike_pool = sorted(longest_ms) if longest_ms else sorted_ms
        p99_ms: float | None = round(_percentile(spike_pool, 0.99), 2)
    else:
        median_ms = None
        p99_ms = None

    if not resolution:
        resolution = "1920x1080"
    if not render_resolution:
        render_resolution = resolution
    if not upscaler:
        upscaler = "FSR Native" if render_resolution == resolution else "FSR"

    vram_peak_mib: int | None = max(vram_peaks) if vram_peaks else None
    clean_exit = not saw_crash and (saw_clean_end or frames > 0)

    return {
        "id": run_id,
        "started_iso": started_iso,
        "engine": engine,
        "duration_seconds": max(0, duration_seconds),
        "frames": max(0, frames),
        "resolution": resolution,
        "render_resolution": render_resolution,
        "upscaler": upscaler,
        "frame_gen": frame_gen,
        "avg_fps": avg_fps,
        "p1_low_fps": p1_low_fps,
        "median_ms": median_ms,
        "p99_ms": p99_ms,
        "vram_peak_mib": vram_peak_mib,
        "clean_exit": clean_exit,
        "fps_samples": _downsample(fps_series),
    }


class BenchmarkLab:
    """In-memory `(mtime_ns, size)`-cached session log analyzer for `GET /api/benchmarks`."""

    def __init__(self, logs_dir: Path) -> None:
        self.logs_dir = logs_dir
        self._lock = threading.Lock()
        self._cache: dict[str, tuple[int, int, dict[str, Any]]] = {}

    def _select_session_files(self) -> list[tuple[Path, int, int]]:
        if not self.logs_dir.is_dir():
            return []
        try:
            all_logs = list(self.logs_dir.glob("darner-play-*.log"))
        except OSError:
            return []

        native_keys: set[str] = set()
        entries: list[tuple[Path, int, int, str | None, bool]] = []
        for p in all_logs:
            try:
                if not p.is_file():
                    continue
                st = p.stat()
            except OSError:
                continue
            m = _PLAY_FILENAME_RE.match(p.name)
            session_key: str | None = None
            is_native_file = p.name.lower().endswith("-native.log")
            if m:
                session_key = f"{m.group(1)}-{m.group(2)}-{m.group(3)}"
                if is_native_file:
                    native_keys.add(session_key)
            entries.append((p, st.st_mtime_ns, st.st_size, session_key, is_native_file))

        filtered: list[tuple[Path, int, int]] = []
        for p, mtime_ns, size, session_key, is_native_file in entries:
            # Skip tiny outer darner.exe wrapper logs when the paired `-native.log` exists.
            if session_key and not is_native_file and session_key in native_keys:
                continue
            filtered.append((p, mtime_ns, size))

        filtered.sort(key=lambda item: (item[1], item[0].name), reverse=True)
        return filtered[:MAX_RECENT_RUNS]

    def summary(self) -> dict[str, Any]:
        selected = self._select_session_files()
        runs: list[dict[str, Any]] = []
        live_keys: set[str] = set()

        for path, mtime_ns, size in selected:
            key = str(path)
            live_keys.add(key)
            cached_run: dict[str, Any] | None = None
            with self._lock:
                hit = self._cache.get(key)
                if hit and hit[0] == mtime_ns and hit[1] == size:
                    cached_run = hit[2]
            if cached_run is None:
                cached_run = parse_play_log(path)
                with self._lock:
                    self._cache[key] = (mtime_ns, size, cached_run)
            runs.append(cached_run)

        with self._lock:
            stale = [k for k in self._cache if k not in live_keys]
            for k in stale:
                self._cache.pop(k, None)

        total_playtime_seconds = sum(int(r["duration_seconds"]) for r in runs)
        best_avg_fps = round(max((float(r["avg_fps"]) for r in runs), default=0.0), 1)
        last_played_iso = runs[0]["started_iso"] if runs else None

        return {
            "ok": True,
            "total_playtime_seconds": total_playtime_seconds,
            "total_sessions": len(runs),
            "best_avg_fps": best_avg_fps,
            "last_played_iso": last_played_iso,
            "runs": runs,
        }
