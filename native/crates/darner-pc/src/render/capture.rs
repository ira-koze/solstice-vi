//! `F11` 12-Frame Visual Forensics Burst Capture + Temporal Jumpiness Heatmap (`capture.rs`).
//!
//! Hooks directly into the renderer's existing `Shots` readback in [`super::screen`] with zero idle overhead
//! (one relaxed atomic load per present). When triggered via `F11`, F1 Diagnostics, or the F4 Native Trainer,
//! captures 12 consecutive presented frames off-thread into `<cache>/captures/burst_<YYYYMMDD_HHMMSS>\`:
//! - `frame_00.png .. frame_11.png`: lossless RGB PNGs via [`super::pictures::png`].
//! - `jumpiness_heatmap.png`: per-pixel temporal variance + 32x36 BT.709 luma/chroma 3-frame flash detector
//!   (adapted from LMB `burst_diff.rs`, GPL-3.0-or-later), lighting 1-frame/oscillating jumpiness in bright red/magenta.
//! - `burst.json`: per-frame timing, resolution, render scale, draw/dispatch/ring counters, jump stats & live bisect flags.
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use windows_sys::Win32::System::SystemInformation::GetLocalTime;

use super::{bisect, frames, pictures, upscaler};
use crate::panels;

/// Consecutive presented frames captured in one `F11` forensics burst.
pub const BURST_FRAMES: usize = 12;

/// Coarse flash-detection grid matching LMB `burst_diff.rs` (`32 x 36 = 1,152` blocks).
pub(crate) const FLASH_COLUMNS: usize = 32;
pub(crate) const FLASH_ROWS: usize = 36;
pub(crate) const BLOCK_COUNT: usize = FLASH_COLUMNS * FLASH_ROWS;
/// Minimum 1-frame excursion from both neighbors to flag a flash block (BT.709 luma or chroma).
pub(crate) const FLASH_JUMP: f32 = 0.06;
/// Maximum delta between frame `k-1` and `k+1` for them to count as agreeing around a 1-frame spike.
pub(crate) const FLASH_AGREE: f32 = 0.02;

/// Number of frames still owed to the active burst (`0` when idle — checked once per present).
static REMAINING: AtomicU32 = AtomicU32::new(0);
/// Whether a background analysis/write worker is currently finishing the burst.
static FINISHING: AtomicBool = AtomicBool::new(false);

/// Latest per-frame renderer telemetry sampled once per captured frame (lock-free atomics).
static LAST_DRAWS: AtomicU64 = AtomicU64::new(0);
static LAST_DISPATCHES: AtomicU64 = AtomicU64::new(0);
static LAST_RING_MOST: AtomicU64 = AtomicU64::new(0);
static LAST_TABLE_RING_MOST: AtomicU64 = AtomicU64::new(0);
static LAST_FG_ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Debug)]
struct CapturedFrame {
    index: usize,
    frame_no: u64,
    elapsed_us: u64,
    size: [u32; 2],
    rgb: Vec<u8>,
    draws: u64,
    dispatches: u64,
    ring_most: u64,
    table_ring_most: u64,
    render_scale: f32,
    fg_active: bool,
    is_generated: bool,
}

struct ActiveBurst {
    dir: PathBuf,
    started: Instant,
    frames: Vec<CapturedFrame>,
    bisect_snapshot: Vec<bisect::BisectEntry>,
}

static ACTIVE: Mutex<Option<ActiveBurst>> = Mutex::new(None);
static LAST_SUMMARY: Mutex<String> = Mutex::new(String::new());

/// Updates lightweight telemetry counters sampled by `burst.json` (called once per frame from renderer).
pub(crate) fn note_telemetry(draws: u64, dispatches: u64, ring_most: u64, table_ring_most: u64, fg_active: bool) {
    LAST_DRAWS.store(draws, Relaxed);
    LAST_DISPATCHES.store(dispatches, Relaxed);
    LAST_RING_MOST.store(ring_most, Relaxed);
    LAST_TABLE_RING_MOST.store(table_ring_most, Relaxed);
    LAST_FG_ACTIVE.store(fg_active, Relaxed);
}

fn timestamp() -> String {
    // SAFETY: plain POD struct filled by Win32 `GetLocalTime`.
    let t = unsafe {
        let mut t = std::mem::zeroed();
        GetLocalTime(&mut t);
        t
    };
    format!("{:04}{:02}{:02}_{:02}{:02}{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

fn captures_root() -> PathBuf {
    if let Ok(override_dir) = std::env::var("DARNER_CAPTURE_DIR")
        && !override_dir.trim().is_empty()
    {
        return PathBuf::from(override_dir.trim());
    }
    if let Ok(cache_dir) = std::env::var("SOLSTICE_CACHE_DIR").or_else(|_| std::env::var("DARNER_CACHE_DIR"))
        && !cache_dir.trim().is_empty()
    {
        return PathBuf::from(cache_dir.trim()).join("captures");
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA")
        && !local.trim().is_empty()
    {
        return PathBuf::from(local).join("darner").join("captures");
    }
    std::env::temp_dir().join("darner-captures")
}

fn unique_burst_dir(root: &Path, stamp: &str) -> PathBuf {
    for n in 0..1000u32 {
        let candidate = if n == 0 {
            root.join(format!("burst_{stamp}"))
        } else {
            root.join(format!("burst_{stamp}_{n}"))
        };
        if !candidate.exists() {
            return candidate;
        }
    }
    root.join(format!("burst_{stamp}_overflow"))
}

/// Starts a 12-frame visual forensics burst capture if idle; returns `true` if started.
pub fn trigger_burst() -> bool {
    if FINISHING.load(Relaxed) || REMAINING.compare_exchange(0, BURST_FRAMES as u32, Relaxed, Relaxed).is_err() {
        return false;
    }
    let root = captures_root();
    let dir = unique_burst_dir(&root, &timestamp());
    let burst = ActiveBurst {
        dir: dir.clone(),
        started: Instant::now(),
        frames: Vec::with_capacity(BURST_FRAMES),
        bisect_snapshot: bisect::entries(),
    };
    *ACTIVE.lock().unwrap_or_else(PoisonError::into_inner) = Some(burst);
    tracing::info!(dir = %dir.display(), frames = BURST_FRAMES, "capture: F11 12-frame burst started");
    panels::notice("Burst Capture", format!("Recording {BURST_FRAMES} frames..."));
    true
}

/// Whether a 12-frame burst is currently recording or writing its heatmap/JSON.
pub fn burst_active() -> bool {
    REMAINING.load(Relaxed) > 0 || FINISHING.load(Relaxed)
}

/// Human-readable summary of the most recent completed burst (output directory + jump metrics + flagged status).
pub fn last_burst_summary() -> String {
    let s = LAST_SUMMARY.lock().unwrap_or_else(PoisonError::into_inner).clone();
    if s.is_empty() {
        if burst_active() { "capturing 12 frames...".into() } else { "none yet (press F11)".into() }
    } else {
        s
    }
}

/// Zero-overhead present check: true only while a burst still needs frames.
#[inline]
pub(super) fn wanted(_frame: u64) -> bool {
    REMAINING.load(Relaxed) > 0
}

/// Receives a presented non-FG frame's RGB texels from `screen.rs::Asked::take`.
pub(super) fn give(frame: u64, picture: Result<([u32; 2], Vec<u8>), String>) {
    give_with_kind(frame, false, picture);
}

/// Receives a presented frame's RGB texels (real or FG-interpolated) from `screen.rs` or `screen_generated.rs`.
pub(super) fn give_with_kind(frame: u64, is_generated: bool, picture: Result<([u32; 2], Vec<u8>), String>) {
    if REMAINING.load(Relaxed) == 0 {
        return;
    }
    let done = {
        let mut guard = ACTIVE.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(burst) = guard.as_mut() else {
            REMAINING.store(0, Relaxed);
            return;
        };
        match picture {
            Ok((size, rgb)) => {
                let index = burst.frames.len();
                burst.frames.push(CapturedFrame {
                    index,
                    frame_no: if frame != 0 { frame } else { frames::so_far() },
                    elapsed_us: burst.started.elapsed().as_micros() as u64,
                    size,
                    rgb,
                    draws: LAST_DRAWS.load(Relaxed),
                    dispatches: LAST_DISPATCHES.load(Relaxed),
                    ring_most: LAST_RING_MOST.load(Relaxed),
                    table_ring_most: LAST_TABLE_RING_MOST.load(Relaxed),
                    render_scale: upscaler::part().unwrap_or(1.0),
                    fg_active: LAST_FG_ACTIVE.load(Relaxed) || is_generated,
                    is_generated,
                });
                let left = BURST_FRAMES.saturating_sub(burst.frames.len()) as u32;
                REMAINING.store(left, Relaxed);
                if left == 0 { guard.take() } else { None }
            }
            Err(why) => {
                tracing::warn!(%why, "capture: F11 burst aborted on readback error");
                REMAINING.store(0, Relaxed);
                let _ = guard.take();
                panels::notice("Burst Capture", format!("failed: {why}"));
                return;
            }
        }
    };

    if let Some(burst) = done {
        FINISHING.store(true, Relaxed);
        let worker = move || {
            let outcome = write_burst(burst);
            FINISHING.store(false, Relaxed);
            match outcome {
                Ok(summary) => {
                    tracing::info!(%summary, "capture: F11 12-frame burst saved");
                    *LAST_SUMMARY.lock().unwrap_or_else(PoisonError::into_inner) = summary.clone();
                    panels::notice("Burst Capture", summary);
                }
                Err(why) => {
                    tracing::warn!(%why, "capture: F11 burst write failed");
                    *LAST_SUMMARY.lock().unwrap_or_else(PoisonError::into_inner) = format!("error: {why}");
                    panels::notice("Burst Capture", format!("write failed: {why}"));
                }
            }
        };
        if let Err(e) = std::thread::Builder::new().name("pc-capture".into()).spawn(worker) {
            FINISHING.store(false, Relaxed);
            tracing::warn!(%e, "capture: could not spawn pc-capture worker");
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct BlockGrid {
    luma: [f32; BLOCK_COUNT],
    cb: [f32; BLOCK_COUNT],
    cr: [f32; BLOCK_COUNT],
}

impl BlockGrid {
    pub(crate) fn from_rgb(w: u32, h: u32, rgb: &[u8]) -> Self {
        let mut luma = [0.0f32; BLOCK_COUNT];
        let mut cb = [0.0f32; BLOCK_COUNT];
        let mut cr = [0.0f32; BLOCK_COUNT];
        let (w, h) = (w as usize, h as usize);
        if w == 0 || h == 0 || rgb.len() < w * h * 3 {
            return Self { luma, cb, cr };
        }
        let mut sum_y = [0.0f64; BLOCK_COUNT];
        let mut sum_cb = [0.0f64; BLOCK_COUNT];
        let mut sum_cr = [0.0f64; BLOCK_COUNT];
        let mut counts = [0u32; BLOCK_COUNT];
        let step_x = (w / (FLASH_COLUMNS * 8)).max(1);
        let step_y = (h / (FLASH_ROWS * 8)).max(1);
        for y in (0..h).step_by(step_y) {
            let by = (y * FLASH_ROWS / h).min(FLASH_ROWS - 1);
            let row = y * w * 3;
            for x in (0..w).step_by(step_x) {
                let bx = (x * FLASH_COLUMNS / w).min(FLASH_COLUMNS - 1);
                let idx = by * FLASH_COLUMNS + bx;
                let p = row + x * 3;
                let (r, g, b) = (f64::from(rgb[p]) / 255.0, f64::from(rgb[p + 1]) / 255.0, f64::from(rgb[p + 2]) / 255.0);
                let yy = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                sum_y[idx] += yy;
                sum_cb[idx] += (b - yy) * 0.5389;
                sum_cr[idx] += (r - yy) * 0.6350;
                counts[idx] += 1;
            }
        }
        for i in 0..BLOCK_COUNT {
            if counts[i] > 0 {
                let inv = 1.0 / f64::from(counts[i]);
                luma[i] = (sum_y[i] * inv) as f32;
                cb[i] = (sum_cb[i] * inv) as f32;
                cr[i] = (sum_cr[i] * inv) as f32;
            }
        }
        Self { luma, cb, cr }
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct FrameJumpMetrics {
    pub(crate) max_pair_luma_jump: f32,
    pub(crate) max_pair_chroma_jump: f32,
    pub(crate) flash_blocks: u32,
    pub(crate) max_flash_jump: f32,
    pub(crate) flagged: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct BurstAnalysis {
    pub(crate) max_pair_jump: f32,
    pub(crate) max_flash_jump: f32,
    pub(crate) flagged_frames: Vec<usize>,
    pub(crate) per_frame: Vec<FrameJumpMetrics>,
    pub(crate) block_flashed: [bool; BLOCK_COUNT],
}

/// Analyzes consecutive RGB frames using both pairwise consecutive diffs and the 3-frame flash detector.
pub(crate) fn analyze_frames(frames: &[([u32; 2], &[u8])]) -> BurstAnalysis {
    let grids: Vec<BlockGrid> = frames.iter().map(|&(size, rgb)| BlockGrid::from_rgb(size[0], size[1], rgb)).collect();
    let mut per_frame = vec![FrameJumpMetrics::default(); frames.len()];
    let mut max_pair_jump = 0.0f32;
    let mut max_flash_jump = 0.0f32;
    let mut block_flashed = [false; BLOCK_COUNT];
    let mut flagged_frames = Vec::new();

    for k in 1..grids.len() {
        let mut pair_y = 0.0f32;
        let mut pair_c = 0.0f32;
        for b in 0..BLOCK_COUNT {
            let dy = (grids[k].luma[b] - grids[k - 1].luma[b]).abs();
            let dc = (grids[k].cb[b] - grids[k - 1].cb[b]).abs().max((grids[k].cr[b] - grids[k - 1].cr[b]).abs());
            pair_y = pair_y.max(dy);
            pair_c = pair_c.max(dc);
            max_pair_jump = max_pair_jump.max(dy.max(dc));
        }
        per_frame[k].max_pair_luma_jump = pair_y;
        per_frame[k].max_pair_chroma_jump = pair_c;
    }

    for k in 1..grids.len().saturating_sub(1) {
        let (prev, curr, next) = (&grids[k - 1], &grids[k], &grids[k + 1]);
        let mut flash_blocks = 0u32;
        let mut frame_max_flash = 0.0f32;
        for b in 0..BLOCK_COUNT {
            let luma_flash = if (prev.luma[b] - next.luma[b]).abs() <= FLASH_AGREE {
                let j = (curr.luma[b] - prev.luma[b]).abs().min((curr.luma[b] - next.luma[b]).abs());
                if j >= FLASH_JUMP { j } else { 0.0 }
            } else {
                0.0
            };
            let cb_flash = if (prev.cb[b] - next.cb[b]).abs() <= FLASH_AGREE {
                let j = (curr.cb[b] - prev.cb[b]).abs().min((curr.cb[b] - next.cb[b]).abs());
                if j >= FLASH_JUMP { j } else { 0.0 }
            } else {
                0.0
            };
            let cr_flash = if (prev.cr[b] - next.cr[b]).abs() <= FLASH_AGREE {
                let j = (curr.cr[b] - prev.cr[b]).abs().min((curr.cr[b] - next.cr[b]).abs());
                if j >= FLASH_JUMP { j } else { 0.0 }
            } else {
                0.0
            };
            let flash = luma_flash.max(cb_flash).max(cr_flash);
            if flash > 0.0 {
                flash_blocks += 1;
                block_flashed[b] = true;
                frame_max_flash = frame_max_flash.max(flash);
            }
        }
        per_frame[k].flash_blocks = flash_blocks;
        per_frame[k].max_flash_jump = frame_max_flash;
        per_frame[k].flagged = flash_blocks >= 1;
        if per_frame[k].flagged {
            flagged_frames.push(k);
        }
        max_flash_jump = max_flash_jump.max(frame_max_flash);
    }

    BurstAnalysis { max_pair_jump, max_flash_jump, flagged_frames, per_frame, block_flashed }
}

/// Renders a full-resolution `jumpiness_heatmap.png` RGB image over the first frame's dimmed grayscale:
/// - Steady pixels stay dim grayscale (`0.22 * luma`).
/// - Smooth motion / pairwise diffs glow cyan-green-amber.
/// - Per-pixel 3-frame spikes (`|f[k-1]-f[k+1]| <= 0.04` while `curr` jumps) glow bright red/magenta,
///   with flagged 32x36 block borders highlighted in crisp magenta!
pub(crate) fn render_heatmap(size: [u32; 2], frames: &[&[u8]], block_flashed: &[bool; BLOCK_COUNT]) -> Vec<u8> {
    let (w, h) = (size[0] as usize, size[1] as usize);
    let pixels = w * h;
    let mut out = vec![0u8; pixels * 3];
    if pixels == 0 || frames.is_empty() || frames.iter().any(|f| f.len() < pixels * 3) {
        return out;
    }
    let mut max_pair = vec![0u8; pixels];
    let mut max_osc = vec![0u8; pixels];

    let pixel_diff = |a: &[u8], b: &[u8], o: usize| -> u8 {
        let dr = a[o].abs_diff(b[o]);
        let dg = a[o + 1].abs_diff(b[o + 1]);
        let db = a[o + 2].abs_diff(b[o + 2]);
        dr.max(dg).max(db)
    };

    for k in 1..frames.len() {
        let (prev, curr) = (frames[k - 1], frames[k]);
        for i in 0..pixels {
            let d = pixel_diff(prev, curr, i * 3);
            if d > max_pair[i] {
                max_pair[i] = d;
            }
        }
    }
    for k in 1..frames.len().saturating_sub(1) {
        let (prev, curr, next) = (frames[k - 1], frames[k], frames[k + 1]);
        for i in 0..pixels {
            let o = i * 3;
            let pn = pixel_diff(prev, next, o);
            if pn <= 12 {
                let spike = pixel_diff(curr, prev, o).min(pixel_diff(curr, next, o));
                if spike > max_osc[i] {
                    max_osc[i] = spike;
                }
            }
        }
    }

    let base = frames[0];
    for y in 0..h {
        let by = (y * FLASH_ROWS / h).min(FLASH_ROWS - 1);
        let by_top = (by * h) / FLASH_ROWS;
        let by_bot = (((by + 1) * h) / FLASH_ROWS).saturating_sub(1);
        for x in 0..w {
            let i = y * w + x;
            let o = i * 3;
            let luma = ((u16::from(base[o]) * 54 + u16::from(base[o + 1]) * 183 + u16::from(base[o + 2]) * 19) >> 8) as f32;
            let bg = luma * 0.22;
            let pair = f32::from(max_pair[i]) / 255.0;
            let osc = f32::from(max_osc[i]) / 255.0;
            let (mut r, mut g, mut b) = (bg, bg, bg);
            if osc >= 0.04 {
                // Oscillating / 1-frame jumpiness: vivid red -> magenta.
                let t = ((osc - 0.04) / 0.20).clamp(0.0, 1.0);
                r = 255.0;
                g = (40.0 * (1.0 - t)).max(0.0);
                b = 40.0 + 215.0 * t;
            } else if pair >= 0.03 {
                // Smooth motion / non-oscillating delta: teal -> amber.
                let t = ((pair - 0.03) / 0.25).clamp(0.0, 1.0);
                r = bg + (235.0 - bg) * t;
                g = bg + (210.0 - bg) * (0.4 + 0.6 * (1.0 - (t - 0.5).abs() * 2.0).max(0.0));
                b = bg + (190.0 - bg) * (1.0 - t);
            }
            let bx = (x * FLASH_COLUMNS / w).min(FLASH_COLUMNS - 1);
            if block_flashed[by * FLASH_COLUMNS + bx] {
                let bx_left = (bx * w) / FLASH_COLUMNS;
                let bx_right = (((bx + 1) * w) / FLASH_COLUMNS).saturating_sub(1);
                if x == bx_left || x == bx_right || y == by_top || y == by_bot {
                    (r, g, b) = (255.0, 48.0, 255.0);
                }
            }
            out[o] = r.clamp(0.0, 255.0) as u8;
            out[o + 1] = g.clamp(0.0, 255.0) as u8;
            out[o + 2] = b.clamp(0.0, 255.0) as u8;
        }
    }
    out
}

fn write_burst(burst: ActiveBurst) -> Result<String, String> {
    std::fs::create_dir_all(&burst.dir).map_err(|e| format!("{}: {e}", burst.dir.display()))?;
    for f in &burst.frames {
        let png = pictures::png(f.size, &f.rgb);
        let path = burst.dir.join(format!("frame_{:02}.png", f.index));
        std::fs::write(&path, png).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    let refs: Vec<([u32; 2], &[u8])> = burst.frames.iter().map(|f| (f.size, f.rgb.as_slice())).collect();
    let analysis = analyze_frames(&refs);

    if let Some(first) = burst.frames.first() {
        let same_size: Vec<&[u8]> = burst.frames.iter().filter(|f| f.size == first.size).map(|f| f.rgb.as_slice()).collect();
        let heatmap_rgb = render_heatmap(first.size, &same_size, &analysis.block_flashed);
        let heatmap_png = pictures::png(first.size, &heatmap_rgb);
        let hm_path = burst.dir.join("jumpiness_heatmap.png");
        std::fs::write(&hm_path, heatmap_png).map_err(|e| format!("{}: {e}", hm_path.display()))?;
    }

    let json = format_burst_json(&burst, &analysis);
    let json_path = burst.dir.join("burst.json");
    std::fs::write(&json_path, json).map_err(|e| format!("{}: {e}", json_path.display()))?;

    let dir_name = burst.dir.file_name().unwrap_or_default().to_string_lossy();
    let gen_count = burst.frames.iter().filter(|f| f.is_generated).count();
    Ok(format!(
        "{dir_name} | fg_gen={gen_count}/{} pair={:.3} flash={:.3} flagged={:?}",
        burst.frames.len(), analysis.max_pair_jump, analysis.max_flash_jump, analysis.flagged_frames
    ))
}

fn format_burst_json(burst: &ActiveBurst, analysis: &BurstAnalysis) -> String {
    let mut s = String::with_capacity(4096);
    let dir_esc = burst.dir.display().to_string().replace('\\', "\\\\");
    let _ = writeln!(s, "{{");
    let _ = writeln!(s, "  \"dir\": \"{dir_esc}\",");
    let _ = writeln!(s, "  \"frame_count\": {},", burst.frames.len());
    let _ = writeln!(s, "  \"max_pair_jump\": {:.5},", analysis.max_pair_jump);
    let _ = writeln!(s, "  \"max_flash_jump\": {:.5},", analysis.max_flash_jump);
    let _ = writeln!(s, "  \"flagged_frames\": {:?},", analysis.flagged_frames);
    let _ = writeln!(s, "  \"bisect\": {{");
    for (i, b) in burst.bisect_snapshot.iter().enumerate() {
        let comma = if i + 1 < burst.bisect_snapshot.len() { "," } else { "" };
        let _ = writeln!(s, "    \"{}\": {}{comma}", b.id, b.enabled);
    }
    let _ = writeln!(s, "  }},");
    let _ = writeln!(s, "  \"frames\": [");
    for (i, (f, m)) in burst.frames.iter().zip(&analysis.per_frame).enumerate() {
        let dt_ms = if i == 0 {
            0.0
        } else {
            f.elapsed_us.saturating_sub(burst.frames[i - 1].elapsed_us) as f64 / 1000.0
        };
        let comma = if i + 1 < burst.frames.len() { "," } else { "" };
        let _ = writeln!(
            s,
            "    {{\"index\": {}, \"frame_no\": {}, \"elapsed_us\": {}, \"dt_ms\": {:.3}, \"width\": {}, \"height\": {}, \"render_scale\": {:.4}, \"fg_active\": {}, \"is_generated\": {}, \"draws\": {}, \"dispatches\": {}, \"ring_most\": {}, \"table_ring_most\": {}, \"max_pair_luma_jump\": {:.5}, \"max_pair_chroma_jump\": {:.5}, \"flash_blocks\": {}, \"max_flash_jump\": {:.5}, \"flagged\": {}}}{comma}",
            f.index,
            f.frame_no,
            f.elapsed_us,
            dt_ms,
            f.size[0],
            f.size[1],
            f.render_scale,
            f.fg_active,
            f.is_generated,
            f.draws,
            f.dispatches,
            f.ring_most,
            f.table_ring_most,
            m.max_pair_luma_jump,
            m.max_pair_chroma_jump,
            m.flash_blocks,
            m.max_flash_jump,
            m.flagged,
        );
    }
    let _ = writeln!(s, "  ]");
    let _ = writeln!(s, "}}");
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wave13_burst_detector_catches_one_frame_flash_and_renders_heatmap() {
        let size = [64u32, 72u32];
        let pixels = (size[0] * size[1]) as usize;
        let steady = vec![80u8; pixels * 3];
        let mut flashed = steady.clone();
        // Paint a bright 1-frame flash patch in the upper-left quadrant on frame 2.
        for y in 4..18 {
            for x in 4..18 {
                let o = (y * size[0] as usize + x) * 3;
                flashed[o] = 245;
                flashed[o + 1] = 245;
                flashed[o + 2] = 245;
            }
        }
        let seq: Vec<([u32; 2], &[u8])> = vec![(size, &steady), (size, &steady), (size, &flashed), (size, &steady), (size, &steady)];
        let report = analyze_frames(&seq);
        assert_eq!(report.flagged_frames, vec![2]);
        assert!(report.max_flash_jump >= 0.30, "expected strong flash jump, got {}", report.max_flash_jump);
        assert!(report.per_frame[2].flagged);
        assert!(!report.per_frame[1].flagged && !report.per_frame[3].flagged);

        let raw_slices: Vec<&[u8]> = seq.iter().map(|(_, s)| *s).collect();
        let heatmap = render_heatmap(size, &raw_slices, &report.block_flashed);
        assert_eq!(heatmap.len(), pixels * 3);
        // Inside the flashed patch (x=10, y=10), red channel must saturate to 255!
        let hot = (10 * size[0] as usize + 10) * 3;
        assert_eq!(heatmap[hot], 255, "flashed pixel should light up bright red/magenta");
        // Outside the patch (x=50, y=50), steady pixel stays dim grayscale (< 30).
        let cold = (50 * size[0] as usize + 50) * 3;
        assert!(heatmap[cold] < 30 && heatmap[cold] == heatmap[cold + 1] && heatmap[cold] == heatmap[cold + 2]);
    }

    #[test]
    fn wave13_burst_write_outputs_frames_heatmap_and_valid_json() {
        let dir = std::env::temp_dir().join(format!("darner-wave13-burst-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let size = [32u32, 36u32];
        let rgb = vec![64u8; (size[0] * size[1] * 3) as usize];
        let frames = (0..3)
            .map(|i| CapturedFrame {
                index: i,
                frame_no: 100 + i as u64,
                elapsed_us: i as u64 * 16_667,
                size,
                rgb: rgb.clone(),
                draws: 4000,
                dispatches: 1200,
                ring_most: 60,
                table_ring_most: 400,
                render_scale: 1.0,
                fg_active: true,
                is_generated: i % 2 == 1,
            })
            .collect();
        let burst = ActiveBurst { dir: dir.clone(), started: Instant::now(), frames, bisect_snapshot: bisect::entries() };
        let summary = write_burst(burst).expect("write_burst");
        assert!(summary.contains("flagged=[]") && summary.contains("fg_gen=1/3"), "{summary}");
        assert!(dir.join("frame_00.png").exists());
        assert!(dir.join("frame_02.png").exists());
        assert!(dir.join("jumpiness_heatmap.png").exists());
        let json = std::fs::read_to_string(dir.join("burst.json")).expect("burst.json");
        assert!(
            json.contains("\"frame_count\": 3")
                && json.contains("\"amd_gather_barriers\":")
                && json.contains("\"is_generated\": true")
                && json.contains("\"is_generated\": false")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
