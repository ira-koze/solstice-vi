//! Keep AMD Radeon's own private driver scratch allocations resident in local VRAM.
//!
//! Shaders with more live values than VGPRs spill into per-queue driver scratch allocations
//! (`NtGdiDdDDICreateAllocation` with `CreateResource == 0`). Because D3D12 assigns these
//! private driver allocations the lowest WDDM residency priority, Windows evicts them to PCIe
//! system RAM first when VRAM fills — slowing affected RT/GI shaders 20x–40x for minutes.
//!
//! Hooking `D3D12Core.dll`'s import of `NtGdiDdDDICreateAllocation` on native Windows AMD GPUs
//! immediately assigns `D3DDDI_ALLOCATIONPRIORITY_MAXIMUM` (`0xC800_0000`) via
//! `D3DKMTSetAllocationPriority` to private driver allocations only (never touching app
//! resources).
//!
//! Ported from `ka1qux/clancy-larp` v3.1.15 (`923634fc`, `drivers_own.rs`) and `Mandy`
//! (`c5c3da8f7e`), GPL-3.0-or-later. Opt-out: `DARNER_PC_DRIVERS_OWN=0` or `SOLSTICE_DRIVERS_OWN=0`.
use std::ffi::c_void;
use std::sync::Once;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::Relaxed};

use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_PROTECTION_FLAGS, PAGE_READONLY, PAGE_READWRITE,
    VirtualProtect, VirtualQuery,
};
use windows::core::{s, w};

/// `D3DKMT_CREATEALLOCATION`.
#[repr(C)]
struct Asked {
    device: u32,
    resource: u32,
    share: u32,
    runtimes: *const c_void,
    runtimes_size: u32,
    drivers: *const c_void,
    drivers_size: u32,
    count: u32,
    each: *const Each,
    flags: u32,
    handle: *const c_void,
}

/// `D3DDDI_ALLOCATIONINFO2`.
#[repr(C)]
struct Each {
    allocation: u32,
    section: *const c_void,
    drivers: *const c_void,
    drivers_size: u32,
    screen: u32,
    flags: u32,
    address: u64,
    priority: usize,
    reserved: [usize; 5],
}

/// `D3DKMT_SETALLOCATIONPRIORITY`.
#[repr(C)]
struct Counts {
    device: u32,
    resource: u32,
    allocations: *const u32,
    count: u32,
    priorities: *const u32,
}

type Ask = unsafe extern "system" fn(*mut Asked) -> i32;
type Say = unsafe extern "system" fn(*const Counts) -> i32;

/// `D3DDDI_ALLOCATIONPRIORITY_MAXIMUM`.
const HIGHEST: u32 = 0xc800_0000;
/// `CreateResource` flag bit: set on app D3D12 resources, clear on private driver allocations.
const RESOURCE: u32 = 1;
/// Upper bound on allocations in one private driver allocation call.
const MOST: usize = 16;

static ASK: AtomicUsize = AtomicUsize::new(0);
static SAY: AtomicUsize = AtomicUsize::new(0);
static GIVEN: AtomicU32 = AtomicU32::new(0);
static REFUSED: AtomicU32 = AtomicU32::new(0);

/// Summary line for periodic renderer telemetry (only emitted if the hook fired).
pub(super) fn line() -> Option<String> {
    let given = GIVEN.load(Relaxed);
    let refused = REFUSED.load(Relaxed);
    (given + refused > 0).then(|| {
        format!("AMD driver scratch residency: {given} private driver allocations pinned at MAXIMUM priority ({refused} refused)")
    })
}

fn disabled_by_env(darner: Option<&str>, solstice: Option<&str>) -> bool {
    [darner, solstice]
        .into_iter()
        .flatten()
        .any(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

/// Extracts handles of private driver allocations from a succeeded `NtGdiDdDDICreateAllocation`.
fn own(asked: &Asked) -> Vec<u32> {
    let count = asked.count as usize;
    if asked.flags & RESOURCE != 0 || asked.resource != 0 || asked.each.is_null() || count == 0 || count > MOST {
        return Vec::new();
    }
    // SAFETY: `NtGdiDdDDICreateAllocation` succeeded with `count` valid entries.
    let each = unsafe { std::slice::from_raw_parts(asked.each, count) };
    each.iter().map(|e| e.allocation).filter(|&a| a != 0).collect()
}

unsafe extern "system" fn asked(what: *mut Asked) -> i32 {
    // SAFETY: original `NtGdiDdDDICreateAllocation` saved before IAT replacement.
    let answer = unsafe { std::mem::transmute::<usize, Ask>(ASK.load(Relaxed))(what) };
    if answer >= 0 && !what.is_null() {
        // SAFETY: succeeded call populated `what`.
        let what = unsafe { &*what };
        let own = own(what);
        if !own.is_empty() {
            let highest = [HIGHEST; MOST];
            let counts = Counts {
                device: what.device,
                resource: 0,
                allocations: own.as_ptr(),
                count: own.len() as u32,
                priorities: highest.as_ptr(),
            };
            // SAFETY: original `D3DKMTSetAllocationPriority`; both arrays live for the call.
            let said = unsafe { std::mem::transmute::<usize, Say>(SAY.load(Relaxed))(&counts) };
            (if said >= 0 { &GIVEN } else { &REFUSED }).fetch_add(own.len() as u32, Relaxed);
        }
    }
    answer
}

/// Installs the private driver allocation priority hook on native Windows AMD GPUs right after
/// `D3D12CreateDevice` and before command queues (and per-queue driver scratch buffers) are created.
pub(super) fn stays() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        if disabled_by_env(
            std::env::var("DARNER_PC_DRIVERS_OWN").ok().as_deref(),
            std::env::var("SOLSTICE_DRIVERS_OWN").ok().as_deref(),
        ) || crate::panels::on_wine()
        {
            return;
        }
        let places = lead_through();
        tracing::info!(
            "PC renderer: AMD private driver scratch pinned at MAXIMUM VRAM priority ({places} D3D12Core.dll IAT slot(s); DARNER_PC_DRIVERS_OWN=0 to disable)"
        );
    });
}

fn lead_through() -> usize {
    // SAFETY: `D3D12Core.dll`, `win32u.dll`, and `gdi32.dll` stay loaded for process lifetime;
    // IAT slots in committed RO/RW regions are patched with restored page protection.
    unsafe {
        let Ok(core) = GetModuleHandleW(w!("D3D12Core.dll")) else { return 0 };
        let of = |module, name| GetModuleHandleW(module).ok().and_then(|m| GetProcAddress(m, name)).map(|f| f as usize);
        let (Some(ask), Some(say)) = (
            of(w!("win32u.dll"), s!("NtGdiDdDDICreateAllocation")),
            of(w!("gdi32.dll"), s!("D3DKMTSetAllocationPriority")),
        ) else {
            return 0;
        };
        ASK.store(ask, Relaxed);
        SAY.store(say, Relaxed);
        let (mut at, mut places) = (core.0 as usize, 0);
        loop {
            let mut part = MEMORY_BASIC_INFORMATION::default();
            if VirtualQuery(Some(at as *const c_void), &mut part, size_of_val(&part)) == 0 || part.AllocationBase != core.0 {
                return places;
            }
            at = part.BaseAddress as usize + part.RegionSize;
            if part.State != MEM_COMMIT || (part.Protect != PAGE_READONLY && part.Protect != PAGE_READWRITE) {
                continue;
            }
            for place in (part.BaseAddress as usize..at).step_by(size_of::<usize>()) {
                let place = place as *mut usize;
                let mut before = PAGE_PROTECTION_FLAGS::default();
                if place.read_volatile() == ask
                    && VirtualProtect(place.cast(), size_of::<usize>(), PAGE_READWRITE, &mut before).is_ok()
                {
                    place.write_volatile(asked as *const () as usize);
                    let _ = VirtualProtect(place.cast(), size_of::<usize>(), before, &mut before);
                    places += 1;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn each(allocation: u32) -> Each {
        Each {
            allocation,
            section: std::ptr::null(),
            drivers: std::ptr::null(),
            drivers_size: 0,
            screen: 0,
            flags: 0,
            address: 0,
            priority: 0,
            reserved: [0; 5],
        }
    }

    #[test]
    fn only_private_driver_allocations_are_selected() {
        assert_eq!((size_of::<Asked>(), size_of::<Each>(), size_of::<Counts>()), (72, 96, 32));
        assert_eq!(
            (std::mem::offset_of!(Asked, each), std::mem::offset_of!(Asked, flags), std::mem::offset_of!(Counts, priorities)),
            (48, 56, 24)
        );
        let pieces = [each(0x4000_0040), each(0x4000_0080), each(0)];
        let call = |flags, resource, count| {
            own(&Asked {
                device: 1,
                resource,
                share: 0,
                runtimes: std::ptr::null(),
                runtimes_size: 0,
                drivers: std::ptr::null(),
                drivers_size: 0,
                count,
                each: pieces.as_ptr(),
                flags,
                handle: std::ptr::null(),
            })
        };
        assert_eq!(call(0, 0, 3), [0x4000_0040, 0x4000_0080]);
        assert_eq!(call(0x4000, 0, 1), [0x4000_0040]);
        assert!(call(0x4001, 0, 3).is_empty(), "app D3D12 resource must be skipped");
        assert!(call(0, 7, 3).is_empty(), "sub-allocation of resource must be skipped");
        assert!(call(0, 0, 0).is_empty());
    }

    #[test]
    fn env_opt_out_parses_cleanly() {
        assert!(!disabled_by_env(None, None));
        assert!(!disabled_by_env(Some("1"), None));
        assert!(disabled_by_env(Some("0"), None));
        assert!(disabled_by_env(None, Some("off")));
    }
}
