//! How evenly the pictures of frame generation come: each one's time is when it was handed to Windows, or when the card was through with it if that was
//! later (its own clock at the end of the picture's list, laid beside the processor's). The log says it now and then, as the frames'
//! figures count the engine's alone, and a picture that comes right behind the one before is worth nothing to the eye.
use std::collections::VecDeque;
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

/// Pictures on their way at the most whose times are asked for; more than the window ever has.
const PLACES: usize = 32;
/// How often it is said.
const EVERY: Duration = Duration::from_secs(10);
/// Longer than this apart, something else happened (a load, a menu): not counted.
const APART: f64 = 200.0;

/// Current processor performance-counter timestamp, for stamping unlocked `Present` handoffs before re-acquiring `Mutex<State>`.
#[inline]
pub(super) fn qpc_now() -> i64 {
    let mut now = 0;
    // SAFETY: a plain query that never fails on supported Windows versions.
    unsafe { QueryPerformanceCounter(&mut now) };
    now
}

/// Converts a GPU timestamp and a processor QPC timestamp to milliseconds relative to calibrated origin `both`.
#[inline]
fn to_ms(through: u64, given: i64, both: [u64; 2], ticks: [f64; 2]) -> (f64, f64) {
    let gpu_ms = (through.wrapping_sub(both[0]) as i64) as f64 / ticks[0];
    let cpu_ms = given.wrapping_sub(both[1] as i64) as f64 / ticks[1];
    (gpu_ms, cpu_ms)
}

/// A picture whose list is on its way.
struct Shown {
    /// The place of the card's time, and the signal behind the list that writes it.
    place: usize,
    until: u64,
    /// When it was handed to Windows, by the processor's clock. (One that was drawn and then left out never is.)
    given: Option<i64>,
}

pub(super) struct Even {
    heap: ID3D12QueryHeap,
    back: ID3D12Resource,
    at: *const u64,
    queue: ID3D12CommandQueue,
    /// Ticks a millisecond, the card's and the processor's, and a moment as both of them have it.
    ticks: [f64; 2],
    both: [u64; 2],
    next: usize,
    waiting: VecDeque<Shown>,
    last: Option<f64>,
    /// Milliseconds from one picture to the next.
    gaps: Vec<f64>,
    /// How many of them the card was not through with when they were handed over.
    late: usize,
    said: Instant,
}

// SAFETY: the memory is the buffer's, mapped for as long as it lives, and only read behind the window's lock.
unsafe impl Send for Even {}

impl Even {
    pub(super) fn new(device: &ID3D12Device, queue: &ID3D12CommandQueue) -> windows::core::Result<Even> {
        let bytes = PLACES as u64 * 8;
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let (mut heap, mut back, mut at) = (None, None, std::ptr::null_mut());
        // SAFETY: plain creations; the descriptions live for the calls, and a buffer for reading back may stay mapped.
        unsafe {
            device.CreateQueryHeap(&D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: PLACES as u32, NodeMask: 0 }, &mut heap)?;
            let place = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
            device.CreateCommittedResource(&place, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut back)?;
            let gone = || windows::core::Error::from(windows::Win32::Foundation::E_FAIL);
            let (heap, back): (ID3D12QueryHeap, ID3D12Resource) = (heap.ok_or_else(gone)?, back.ok_or_else(gone)?);
            back.Map(0, None, Some(&mut at))?;
            // (Neither of these fails on any Windows there is.)
            let mut second = 0;
            QueryPerformanceFrequency(&mut second);
            let gpu_freq = queue.GetTimestampFrequency()?;
            if second <= 0 || gpu_freq == 0 {
                return Err(gone());
            }
            let ticks = [gpu_freq as f64 / 1000.0, second as f64 / 1000.0];
            let mut even = Even {
                heap,
                back,
                at: at.cast(),
                queue: queue.clone(),
                ticks,
                both: [0; 2],
                next: 0,
                waiting: VecDeque::new(),
                last: None,
                gaps: Vec::new(),
                late: 0,
                said: Instant::now(),
            };
            even.compares()?;
            Ok(even)
        }
    }

    /// Asks for the moment both clocks have.
    fn compares(&mut self) -> windows::core::Result<()> {
        let [mut card, mut own] = [0; 2];
        // SAFETY: a plain question.
        unsafe { self.queue.GetClockCalibration(&mut card, &mut own)? };
        self.both = [card, own];
        Ok(())
    }

    /// Behind what draws a picture in `list`, which is open and whose signal will be `until`; `done`: the card's last one.
    pub(super) fn mark(&mut self, list: &ID3D12GraphicsCommandList7, until: u64, done: u64) {
        self.read(done);
        if self.waiting.len() >= PLACES {
            return;
        }
        let i = self.next;
        self.next = (i + 1) % PLACES;
        // SAFETY: an open list; the place is one no list on its way writes, and both live as long as the window, whose end waits for the card.
        unsafe {
            list.EndQuery(&self.heap, D3D12_QUERY_TYPE_TIMESTAMP, i as u32);
            list.ResolveQueryData(&self.heap, D3D12_QUERY_TYPE_TIMESTAMP, i as u32, 1, &self.back, i as u64 * 8);
        }
        self.waiting.push_back(Shown { place: i, until, given: None });
    }

    /// The picture whose list has the signal `until` was handed to Windows at processor timestamp `now` ([`qpc_now`]).
    pub(super) fn given_at(&mut self, until: u64, now: i64) {
        if let Some(shown) = self.waiting.iter_mut().rfind(|shown| shown.until == until) {
            shown.given = Some(now);
        }
    }

    fn read(&mut self, done: u64) {
        while let Some(shown) = self.waiting.front().filter(|shown| shown.until <= done) {
            let (place, given) = (shown.place, shown.given);
            // (The last one is through, and waits for its time.)
            if given.is_none() && self.waiting.len() == 1 {
                break;
            }
            self.waiting.pop_front();
            let Some(given) = given else { continue };
            // SAFETY: within the mapped buffer; the list that wrote it has run.
            let through = unsafe { self.at.add(place).read_volatile() };
            let (through, given) = to_ms(through, given, self.both, self.ticks);
            self.record_sample(through, given);
        }
        if self.said.elapsed() >= EVERY {
            self.said = Instant::now();
            if let Some(line) = said(&mut self.gaps) {
                tracing::info!("frame generation: {line}; the card was not through with {} when their time came", self.late);
            }
            self.gaps.clear();
            self.late = 0;
            // (The clocks drift. If this fails the old moment stays.)
            if self.compares().is_ok() {
                self.last = None;
            }
        }
    }

    fn record_sample(&mut self, through: f64, given: f64) {
        self.late += usize::from(through > given);
        let at = through.max(given);
        if let Some(last) = self.last.replace(at) {
            let gap = (at - last).max(0.0);
            if gap < APART {
                self.gaps.push(gap);
            }
        }
    }

    #[cfg(test)]
    pub(super) fn flush(&mut self, done: u64) {
        self.read(done);
    }

    /// How far apart they came, in milliseconds.
    #[cfg(test)]
    pub(super) fn gaps(&self) -> &[f64] {
        &self.gaps
    }

    /// How many shown pictures finished on the GPU after their `Present` handoff.
    #[cfg(test)]
    pub(super) fn late(&self) -> usize {
        self.late
    }

    /// The next picture does not follow the last one (none were made in between).
    pub(super) fn anew(&mut self) {
        self.waiting.clear();
        self.last = None;
    }
}

/// None: too few to say.
fn said(gaps: &mut [f64]) -> Option<String> {
    if gaps.len() < 20 {
        return None;
    }
    let mean = gaps.iter().sum::<f64>() / gaps.len() as f64;
    let close = gaps.iter().filter(|&&gap| gap < mean / 2.0).count() * 100 / gaps.len();
    gaps.sort_by(f64::total_cmp);
    let at = |part: usize| gaps[(gaps.len() - 1) * part / 100];
    Some(format!(
        "{} pictures shown, {mean:.1} ms apart on the average; one in ten after less than {:.1} ms, one in ten after more than {:.1}; {close} of 100 came less than half a step behind the one before",
        gaps.len(),
        at(10),
        at(90)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairs_are_told_from_even_steps() {
        let line = |gaps: &[f64]| said(&mut gaps.repeat(20)).unwrap();
        assert!(line(&[13.0, 13.4]).ends_with("0 of 100 came less than half a step behind the one before"));
        let pairs = line(&[2.0, 24.4]);
        assert!(pairs.contains("13.2 ms apart") && pairs.contains("less than 2.0 ms") && pairs.contains("; 50 of 100"), "{pairs}");
        assert_eq!(said(&mut [5.0; 19]), None);
    }

    #[test]
    fn calibrated_timestamps_measure_present_handoff_for_look_ahead_and_flag_late_gpu() {
        // GPU clock at 100 MHz (100_000 ticks/ms), CPU QPC at 10 MHz (10_000 ticks/ms).
        let both = [1_000_000_000u64, 500_000_000u64];
        let ticks = [100_000.0, 10_000.0];
        // Look-ahead draw finished on GPU 0.8 ms after the previous picture (t = 1.0 ms),
        // but was handed to Windows right on schedule at t = 16.5 ms (`through < given` -> not late!).
        let (gpu_ms, cpu_ms) = to_ms(both[0] + 100_000, both[1] as i64 + 165_000, both, ticks);
        assert!((gpu_ms - 1.0).abs() < 1e-6);
        assert!((cpu_ms - 16.5).abs() < 1e-6);
        assert!(gpu_ms < cpu_ms);
        assert!((gpu_ms.max(cpu_ms) - 16.5).abs() < 1e-6);

        // Late GPU completion: handed over at 16.5 ms, card finished at 21.0 ms (`through > given` -> late!).
        let (late_gpu_ms, late_cpu_ms) = to_ms(both[0] + 2_100_000, both[1] as i64 + 165_000, both, ticks);
        assert!(late_gpu_ms > late_cpu_ms);
        assert!((late_gpu_ms.max(late_cpu_ms) - 21.0).abs() < 1e-6);

        // Wrapping GPU 64-bit timestamp delta across origin stays exact.
        let wrap_both = [u64::MAX - 50_000, 100_000];
        let (wrapped_gpu_ms, _) = to_ms(50_000, 100_000, wrap_both, ticks);
        assert!((wrapped_gpu_ms - 1.00001).abs() < 1e-3, "{wrapped_gpu_ms}");
    }

    #[test]
    fn live_gpu_look_ahead_draws_report_even_present_steps_and_skip_discarded_draws() {
        let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
        let mut even = Even::new(&gpu.device, &gpu.queue).expect("Even::new + GetClockCalibration on live GPU");
        let mut fence_val = 0u64;

        // Simulate 2x FG look-ahead: two GPU composites complete back-to-back (<1 ms apart on GPU),
        // while the pacer hands them over 14 ms apart (`given_at`), plus a discarded look-ahead draw in the middle.
        let mut base_qpc = qpc_now();
        let qpc_step = (even.ticks[1] * 14.0).round() as i64;
        // Advance baseline 5 ms ahead of current wall time so look-ahead GPU timestamps stay strictly `< given`.
        base_qpc += (even.ticks[1] * 5.0).round() as i64;

        for pair in 0..12usize {
            // Generated(0) composite: drawn immediately, presented at `2*pair * 14 ms`.
            fence_val += 1;
            let u_gen = fence_val;
            gpu.run(|list| even.mark(list, u_gen, fence_val - 1));
            even.given_at(u_gen, base_qpc + (pair as i64 * 2) * qpc_step);

            // Optional discarded look-ahead draw (never presented, must NOT distort gaps!).
            if pair == 4 {
                fence_val += 1;
                let u_skipped = fence_val;
                gpu.run(|list| even.mark(list, u_skipped, fence_val - 1));
                // Notice: no `given_at` for `u_skipped`!
            }

            // Real composite: drawn immediately right after Generated(0) (<1 ms GPU gap!),
            // but presented 14 ms later at `(2*pair + 1) * 14 ms`.
            fence_val += 1;
            let u_real = fence_val;
            gpu.run(|list| even.mark(list, u_real, fence_val - 1));
            even.given_at(u_real, base_qpc + (pair as i64 * 2 + 1) * qpc_step);
        }
        even.flush(fence_val);

        let mut gaps = even.gaps().to_vec();
        assert_eq!(gaps.len(), 23, "24 presented pictures (excluding 1 discarded look-ahead) yield 23 gaps: {gaps:?}");
        assert_eq!(even.late(), 0, "look-ahead draws finished before Present must report 0 late");
        let line = said(&mut gaps).expect("23 gaps >= 20");
        assert!(line.ends_with("0 of 100 came less than half a step behind the one before"), "{line}");
        assert!(gaps.iter().all(|&g| (g - 14.0).abs() < 0.25), "all gaps should be ~14.0 ms: {gaps:?}");

        // Now verify a genuinely late GPU completion (`given` stamped 5 ms BEFORE GPU finishes) IS caught!
        let before_late = even.late();
        let early_qpc = qpc_now() - (even.ticks[1] * 5.0).round() as i64;
        fence_val += 1;
        let u_late = fence_val;
        gpu.run(|list| even.mark(list, u_late, fence_val - 1));
        even.given_at(u_late, early_qpc);
        even.flush(fence_val);
        assert_eq!(even.late(), before_late + 1, "late GPU completion must increment late counter");

        let said_dbg = gpu.complaints();
        assert!(said_dbg.is_empty(), "{}", said_dbg.join(" | "));
    }
}
