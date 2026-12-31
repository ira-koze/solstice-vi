//! What Windows has moved out of the card's memory (`docs/PC_RENDER.md`, "What Windows moved out comes back").
//!
//! For a moment the programs of a PC want more of the card than it has: Windows puts some of it into ordinary memory, where the card reads it over the
//! bus, and leaves it there when there is room again. Its answer to a program that asks how much it has (DXGI's) counts that as if it still lay on the card.
//! The counters Task Manager reads know better: the PC's memory that this process has in use for the card grows by it.
//!
//! Ported from `TrustNo1/Darner` (`dadeba3`, GPL-3.0-or-later).
use std::sync::{Mutex, Once};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Direct3D12::{D3D12_RESIDENCY_PRIORITY, D3D12_RESIDENCY_PRIORITY_HIGH, ID3D12Device, ID3D12Device1, ID3D12Pageable};
use windows::core::Interface;
use windows_sys::Win32::System::Performance::*;

use super::card;

/// How often the counters are read.
const EVERY: Duration = Duration::from_secs(3);

/// Minimum spilled process VRAM (`bytes()`) and free DXGI local budget headroom before proactive non-file residency reclamation runs.
pub(super) const RECLAIM_OUTSIDE: u64 = 128 << 20;
pub(super) const RECLAIM_ROOM: u64 = 384 << 20;
const RECLAIM_COOLDOWN: Duration = Duration::from_secs(60);
const RECLAIM_CHUNK: usize = 16;

static BYTES: AtomicU64 = AtomicU64::new(0);
static RECLAIM_WANTED: AtomicBool = AtomicBool::new(false);
static LAST_RECLAIM: Mutex<Option<Instant>> = Mutex::new(None);

/// Bytes of ours that count as the card's and lie outside, when that was looked at last.
pub(super) fn bytes() -> u64 {
    BYTES.load(Relaxed)
}

/// Requests a one-shot non-file render-target residency reclamation pass on the next frame boundary
/// when streaming file-heap rotation (`Card::fetch_back`) finished and memory still remains spilled outside VRAM.
pub(super) fn ask_reclaim() {
    RECLAIM_WANTED.store(true, Relaxed);
}

/// Consumes a pending reclamation request if the cooldown since the previous pass has elapsed.
pub(super) fn take_reclaim() -> bool {
    if !RECLAIM_WANTED.swap(false, Relaxed) {
        return false;
    }
    let mut last = LAST_RECLAIM.lock().unwrap_or_else(|e| e.into_inner());
    if last.is_some_and(|at| at.elapsed() < RECLAIM_COOLDOWN) {
        return false;
    }
    *last = Some(Instant::now());
    true
}

/// Elevates residency priority to `HIGH` and asks WDDM (`ID3D12Device::MakeResident`) to page live committed
/// render targets / UAVs back into local VRAM in bounded chunks, without calling `Evict` on in-flight resources
/// (safe live-GPU adaptation of `clancy-larp` `147079f`). Returns `(reclaimed_count, reclaimed_bytes)`.
pub(super) fn reclaim_pageables(device: &ID3D12Device, items: &[(ID3D12Pageable, u64)]) -> (usize, u64) {
    if items.is_empty() {
        return (0, 0);
    }
    let dev1 = device.cast::<ID3D12Device1>().ok();
    let (mut count, mut total_bytes) = (0usize, 0u64);
    let mut chunk_objs: Vec<Option<ID3D12Pageable>> = Vec::with_capacity(RECLAIM_CHUNK);
    let mut chunk_prios: Vec<D3D12_RESIDENCY_PRIORITY> = Vec::with_capacity(RECLAIM_CHUNK);
    for chunk in items.chunks(RECLAIM_CHUNK) {
        chunk_objs.clear();
        chunk_prios.clear();
        let mut chunk_bytes = 0u64;
        for (p, b) in chunk {
            chunk_objs.push(Some(p.clone()));
            chunk_prios.push(D3D12_RESIDENCY_PRIORITY_HIGH);
            chunk_bytes = chunk_bytes.saturating_add(*b);
        }
        if let Some(d1) = &dev1 {
            // SAFETY: `chunk_objs` and `chunk_prios` have identical length `chunk.len()` and hold live pageables.
            let _ = unsafe { d1.SetResidencyPriority(chunk_objs.len() as u32, chunk_objs.as_ptr(), chunk_prios.as_ptr()) };
        }
        // SAFETY: `chunk_objs` holds live D3D12 pageables of `device`; safe on in-flight resources.
        if unsafe { device.MakeResident(&chunk_objs) }.is_ok() {
            count += chunk.len();
            total_bytes = total_bytes.saturating_add(chunk_bytes);
        }
    }
    (count, total_bytes)
}

/// Looks at it from now on, on a thread of its own: Windows takes its time with its counters. (Wine has none of them.)
pub(super) fn begin(card: LUID) {
    static BEGUN: Once = Once::new();
    BEGUN.call_once(|| {
        if !crate::panels::on_wine() {
            let _ = std::thread::Builder::new().name("pc-strayed".into()).spawn(move || watch(card));
        }
    });
}

fn watch(luid: LUID) {
    let (mut counter, mut usual) = (None, None);
    loop {
        std::thread::sleep(EVERY);
        // (There is no counter until the card has given this process something.)
        if counter.is_none() {
            counter = Counter::of(luid);
        }
        let Some((shared, [_, _, beside])) = counter.as_ref().and_then(Counter::read).zip(card::memory()) else { continue };
        BYTES.store(outside(shared, beside, &mut usual), Relaxed);
    }
}

/// The counter has `shared`, DXGI `beside`. A little more is always there, for what is none of ours to place: the least there ever was.
fn outside(shared: u64, beside: u64, usual: &mut Option<u64>) -> u64 {
    let more = shared.saturating_sub(beside);
    let least = usual.map_or(more, |u| u.min(more));
    *usual = Some(least);
    more - least
}

/// `\GPU Process Memory(..)\Shared Usage` of this process. Its query is closed with it.
struct Counter {
    query: PDH_HQUERY,
    counter: PDH_HCOUNTER,
}

impl Counter {
    fn of(card: LUID) -> Option<Counter> {
        let path = format!(
            "\\GPU Process Memory(pid_{}_luid_0x{:08X}_0x{:08X}_phys_0)\\Shared Usage\0",
            std::process::id(),
            card.HighPart,
            card.LowPart
        );
        let path: Vec<u16> = path.encode_utf16().collect();
        let mut it = Counter { query: std::ptr::null_mut(), counter: std::ptr::null_mut() };
        // SAFETY: room for both handles, and a text with an end.
        unsafe {
            if PdhOpenQueryW(std::ptr::null(), 0, &mut it.query) != 0 {
                return None;
            }
            (PdhAddEnglishCounterW(it.query, path.as_ptr(), 0, &mut it.counter) == 0).then_some(())?;
        }
        it.read().map(|_| it)
    }

    fn read(&self) -> Option<u64> {
        let mut value = PDH_FMT_COUNTERVALUE::default();
        // SAFETY: the query's own counter, and room for the value, asked for as a large integer.
        unsafe {
            let good = PdhCollectQueryData(self.query) == 0
                && PdhGetFormattedCounterValue(self.counter, PDH_FMT_LARGE, std::ptr::null_mut(), &mut value) == 0
                && value.CStatus <= 1;
            good.then(|| value.Anonymous.largeValue.max(0) as u64)
        }
    }
}

impl Drop for Counter {
    fn drop(&mut self) {
        if !self.query.is_null() {
            // SAFETY: opened above, and nobody has it any more.
            unsafe { PdhCloseQuery(self.query) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testgpu::Gpu;
    use super::*;

    #[test]
    fn what_is_always_there_does_not_count() {
        let mut usual = None;
        let seen = [(1748, 1720), (1717, 1689), (2607, 1745), (1773, 1745)].map(|(shared, beside)| outside(shared, beside, &mut usual));
        assert_eq!(seen, [0, 0, 834, 0]);
    }

    #[test]
    fn windows_knows_what_this_process_has() {
        let Some(gpu) = Gpu::get() else { return };
        // SAFETY: a plain question.
        let luid = unsafe { gpu.device.GetAdapterLuid() };
        let counter = Counter::of(luid).expect("the counter of this process");
        println!("{} MiB of the PC's memory for the card", counter.read().expect("its value") >> 20);
    }

    #[test]
    fn reclaim_pageables_promotes_residency_without_complaints() {
        let Some(gpu) = Gpu::get() else { return };
        let _ = gpu.complaints();
        let desc = windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC {
            Dimension: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 65536,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: windows::Win32::Graphics::Direct3D12::D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let props = windows::Win32::Graphics::Direct3D12::D3D12_HEAP_PROPERTIES {
            Type: windows::Win32::Graphics::Direct3D12::D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let mut res: Option<windows::Win32::Graphics::Direct3D12::ID3D12Resource> = None;
        // SAFETY: plain committed buffer creation on test device.
        unsafe {
            gpu.device
                .CreateCommittedResource(&props, windows::Win32::Graphics::Direct3D12::D3D12_HEAP_FLAG_NONE, &desc, windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATE_COMMON, None, &mut res)
                .expect("committed buffer");
        }
        let res = res.unwrap();
        // SAFETY: plain GPU VA query.
        let va_before = unsafe { res.GetGPUVirtualAddress() };
        let pageable: ID3D12Pageable = res.cast().expect("pageable");
        let (n, bytes) = reclaim_pageables(&gpu.device, &[(pageable, 65536)]);
        // SAFETY: plain GPU VA query.
        let va_after = unsafe { res.GetGPUVirtualAddress() };
        assert_eq!((n, bytes, va_after), (1, 65536, va_before));
        let said = gpu.complaints();
        assert!(said.is_empty(), "{said:?}");
    }
}
