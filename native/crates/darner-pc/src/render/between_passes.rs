//! Two of the passes of AMD's frame generation in a version of ours (`between_car.hlsl` / `Macko/hustler-amd 2705618c`).
//!
//! AMD's generator takes a car that stays where it is on the screen, while the road goes by below it, for something the road has to be filled in
//! from: the picture between two frames has the car's shadow twice, and a second bumper and exhaust pipe on the road. And while the camera turns,
//! what comes in at the screen's edges is smeared. Both are put right in the source AMD gives out of the two passes. Its library keeps AMD's signature:
//! the file is not touched, and neither is the library in memory. The library asks the device for its pipelines while a generation is made, and for
//! that long ([`making`]) the device's `CreateComputePipelineState` is ours: it knows the two passes by the checksums AMD's compiler gave them, and
//! has the driver make ours. Another version of the library has other checksums, and stays as it is.
//!
//! `DARNER_FG_CAR_FIX=0` leaves the car as AMD's has it, `DARNER_FG_EDGE_FIX=0` the edges. At speed one of the two frames has nothing to give along
//! the edges, and where that begins the picture had a frame, with a second shadow of the car in it: there the engine's next picture is laid over the
//! one between. While the camera only turns that would show whatever stands near an edge twice, so then it is not done (`LarpDriveShare`, checked
//! only near the edges per `Macko/hustler-amd 186c294` + `c48d1d2`).
//!
//! (Ported from `Macko/hustler-amd` `2705618c` + `186c294` + `c48d1d2`, after LarpCity's `fgcar/swap.rs`, GPL-3.0-or-later, by c0ldpiston and P2xe1.)
use std::cell::Cell;
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::System::Memory::{PAGE_PROTECTION_FLAGS, PAGE_READWRITE, VirtualProtect};
use windows::core::{GUID, HRESULT, Interface};

use super::submit::lock;

/// The checksums of the pass that says what one of the two frames hid, in all its versions. (Of the library's file 4.0.2.4555, of the SDK v2.4.0 / FSR FG 3.1.6.)
const DISOCCLUSION: [u128; 8] = [
    0x65ea28952e20124c42d0b201d611f697,
    0x69066bbea278225532180a1ba949bc87,
    0x5083f9e65fa2b31cbfd747e42eac194a,
    0x965cde2b6e2c1a2c8ed242273a8d0c3e,
    0x6c946cbe30564cf4b25f560b8d1b24ff,
    0xaacc252bfd9144d0c612990c36bc794b,
    0xb6f7960897972fe0b433c3bade10d412,
    0x40500befd1463504f09f589f7c3f93de,
];

/// Those of the pass that mixes the picture.
const INTERPOLATION: [u128; 4] = [
    0x42087d2125b40d15faf70440a3b81524,
    0xb95690a05f2a575a6b8dc591b5f24ee4,
    0x857e089c7bff8ca919a3ef6d20f5458c,
    0x28d8b64d8cde6d69353fda45537b1c44,
];

static HIDDEN: &[u8] = include_bytes!("../../shaders/between_disocclusion.dxil");
static HIDDEN_INVERTED: &[u8] = include_bytes!("../../shaders/between_disocclusion_inverted.dxil");
static MIXED: &[u8] = include_bytes!("../../shaders/between_interpolation.dxil");
static MIXED_PLAIN: &[u8] = include_bytes!("../../shaders/between_interpolation_no_edge.dxil");

/// What is to be put right.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Wanted {
    pub(super) car: bool,
    pub(super) edge: bool,
}

/// The player's word (`DARNER_FG_CAR_FIX=0` disables car/foot fix; `DARNER_FG_EDGE_FIX=0` disables edge fix; both default ON).
pub(super) fn wanted() -> Wanted {
    static ASKED: OnceLock<Wanted> = OnceLock::new();
    let as_it_comes = |primary: &str, legacy: &str| {
        if std::env::var_os(primary).is_some() {
            darner_core::switch::on(primary)
        } else if std::env::var_os(legacy).is_some() {
            darner_core::switch::on(legacy)
        } else {
            true
        }
    };
    *ASKED.get_or_init(|| Wanted { car: as_it_comes("DARNER_FG_CAR_FIX", "LARP_FG_CAR_FIX"), edge: as_it_comes("DARNER_FG_EDGE_FIX", "LARP_FG_EDGE_FIX") })
}

/// Which of the two passes are ours.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Ours {
    pub(super) hidden: bool,
    pub(super) mixed: bool,
}

impl Ours {
    /// Whether they may be told where the car is. The first writes more than a yes or no for the second then, which AMD's own would take for something else.
    pub(super) fn car(self) -> bool {
        self.hidden && self.mixed
    }
}

/// What a generation is made with.
#[derive(Clone, Copy)]
struct Making {
    /// Near is 1 in its depth.
    inverted: bool,
    wanted: Wanted,
    ours: Ours,
}

thread_local! {
    static MAKING: Cell<Option<Making>> = const { Cell::new(None) };
}

type Create = unsafe extern "system" fn(*mut c_void, *const D3D12_COMPUTE_PIPELINE_STATE_DESC, *const GUID, *mut *mut c_void) -> HRESULT;
/// The device's own. (0: it was never replaced.)
static THEIRS: AtomicUsize = AtomicUsize::new(0);

/// A DXBC container's checksum: its bytes 4 to 20.
fn checksum(code: &[u8]) -> Option<u128> {
    let sum: [u8; 16] = code.get(4..20)?.try_into().ok()?;
    code.starts_with(b"DXBC").then(|| u128::from_be_bytes(sum))
}

/// Ours in the place of this one of AMD's, and which it is.
fn ours_for(sum: u128, inverted: bool, wanted: Wanted) -> Option<(&'static [u8], Ours)> {
    if wanted.car && DISOCCLUSION.contains(&sum) {
        Some((if inverted { HIDDEN_INVERTED } else { HIDDEN }, Ours { hidden: true, mixed: false }))
    } else if (wanted.car || wanted.edge) && INTERPOLATION.contains(&sum) {
        Some((if wanted.edge { MIXED } else { MIXED_PLAIN }, Ours { hidden: false, mixed: true }))
    } else {
        None
    }
}

/// The word in the device's table of methods that says where its `CreateComputePipelineState` is.
struct Method(*mut usize);

impl Method {
    fn of(device: &ID3D12Device) -> Method {
        // SAFETY: an interface begins with the address of its table; the field is only named, not read.
        unsafe { Method((&raw mut (*(*(device.as_raw() as *const *mut ID3D12Device_Vtbl))).CreateComputePipelineState).cast()) }
    }

    fn now(&self) -> usize {
        // SAFETY: a word of a table that is there as long as the device, on its own boundary.
        unsafe { AtomicUsize::from_ptr(self.0) }.load(SeqCst)
    }

    /// (Another thread that makes a pipeline meanwhile gets the one or the other, whole: both do what it asks for.)
    fn set(&self, to: usize) -> Result<(), String> {
        let mut was = PAGE_PROTECTION_FLAGS::default();
        // SAFETY: as above; the page stays readable all the time and gets back what it had.
        unsafe {
            VirtualProtect(self.0.cast(), size_of::<usize>(), PAGE_READWRITE, &mut was).map_err(|e| format!("the device's methods: {e}"))?;
            AtomicUsize::from_ptr(self.0).store(to, SeqCst);
            let _ = VirtualProtect(self.0.cast(), size_of::<usize>(), was, &mut was);
        }
        Ok(())
    }
}

/// Runs `make`, which makes a frame generation on `device`, with ours of the two passes where they are wanted: what it gave, and which it got.
pub(super) fn making<T>(device: &ID3D12Device, inverted: bool, wanted: Wanted, make: impl FnOnce() -> T) -> (T, Ours) {
    /// Whatever comes: the device has its method back, and this thread makes nothing any more.
    struct Back(Method, usize);
    impl Drop for Back {
        fn drop(&mut self) {
            MAKING.with(|m| m.set(None));
            if let Err(why) = self.0.set(self.1) {
                tracing::warn!("frame generation: {why}");
            }
        }
    }
    if wanted == Wanted::default() {
        return (make(), Ours::default());
    }
    static ONE: Mutex<()> = Mutex::new(());
    let _one = lock(&ONE);
    let method = Method::of(device);
    let theirs = method.now();
    THEIRS.store(theirs, SeqCst);
    let hook: Create = create;
    if let Err(why) = method.set(hook as usize) {
        tracing::warn!("frame generation: AMD's passes stay as they are: {why}");
        return (make(), Ours::default());
    }
    let back = Back(method, theirs);
    MAKING.with(|m| m.set(Some(Making { inverted, wanted, ours: Ours::default() })));
    let made = make();
    let ours = MAKING.with(Cell::get).map_or(Ours::default(), |m| m.ours);
    drop(back);
    (made, ours)
}

/// In the place of the device's own.
unsafe extern "system" fn create(this: *mut c_void, desc: *const D3D12_COMPUTE_PIPELINE_STATE_DESC, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    // SAFETY: what [`making`] found there, before this could be called.
    let theirs = unsafe { std::mem::transmute::<usize, Create>(THEIRS.load(SeqCst)) };
    // SAFETY: the caller's call, to the method it was made for; the description is the caller's and there for the call, and so is its program.
    unsafe {
        let making = MAKING.with(Cell::get);
        let found = making.zip(desc.as_ref()).and_then(|(m, desc)| {
            let (at, bytes) = (desc.CS.pShaderBytecode.cast::<u8>(), desc.CS.BytecodeLength);
            (!at.is_null() && bytes >= 20).then(|| std::slice::from_raw_parts(at, 20)).and_then(checksum).and_then(|sum| ours_for(sum, m.inverted, m.wanted))
        });
        let (Some(making), Some((code, which))) = (making, found) else { return theirs(this, desc, iid, out) };
        // (The root signature stays AMD's, and is only lent.)
        let mut with_ours = ManuallyDrop::new(desc.read());
        with_ours.CS = D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() };
        let answer = theirs(this, &*with_ours, iid, out);
        if answer.is_err() {
            tracing::warn!("frame generation: the driver refuses a pass of ours ({which:?}, {answer:?}); AMD's is used");
            return theirs(this, desc, iid, out);
        }
        let ours = Ours { hidden: making.ours.hidden || which.hidden, mixed: making.ours.mixed || which.mixed };
        MAKING.with(|m| m.set(Some(Making { ours, ..making })));
        answer
    }
}

#[cfg(test)]
mod tests {
    use super::super::testgpu::Gpu;
    use super::*;

    const CAR: Wanted = Wanted { car: true, edge: false };
    const EDGE: Wanted = Wanted { car: false, edge: true };
    const BOTH: Wanted = Wanted { car: true, edge: true };

    #[test]
    fn ours_are_signed_programs() {
        for code in [HIDDEN, HIDDEN_INVERTED, MIXED, MIXED_PLAIN] {
            assert_eq!(u32::from_le_bytes(code[24..28].try_into().unwrap()) as usize, code.len());
            assert!(checksum(code).is_some_and(|sum| sum != 0));
        }
        assert_eq!(checksum(b"DXBC"), None);
        assert_eq!(checksum(&[7; 32]), None);
    }

    #[test]
    fn a_pass_is_ours_only_where_it_is_wanted() {
        let ours = |sum, inverted, wanted| ours_for(sum, inverted, wanted).map(|(code, which)| (code.as_ptr(), which.hidden));
        let (hidden, mixed) = (DISOCCLUSION[3], INTERPOLATION[2]);
        assert_eq!(ours(hidden, true, CAR), Some((HIDDEN_INVERTED.as_ptr(), true)));
        assert_eq!(ours(hidden, false, BOTH), Some((HIDDEN.as_ptr(), true)));
        assert_eq!(ours(hidden, false, EDGE), None);
        assert_eq!(ours(mixed, true, CAR), Some((MIXED_PLAIN.as_ptr(), false)));
        assert_eq!(ours(mixed, true, EDGE), Some((MIXED.as_ptr(), false)));
        assert_eq!(ours(mixed, false, BOTH), Some((MIXED.as_ptr(), false)));
        assert_eq!(ours(mixed, false, Wanted::default()), None);
        assert_eq!(ours(0x1234, false, BOTH), None);
    }

    #[test]
    fn as_it_comes_the_car_and_the_edges_are_put_right() {
        assert_eq!(wanted(), BOTH);
    }

    #[test]
    fn the_car_needs_both_passes() {
        let ours = |hidden, mixed| Ours { hidden, mixed }.car();
        assert_eq!([ours(true, true), ours(true, false), ours(false, true), ours(false, false)], [true, false, false, false]);
    }

    #[test]
    fn the_device_has_its_own_method_back_afterwards() {
        let Some(gpu) = Gpu::get() else { return };
        let before = Method::of(&gpu.device).now();
        let (during, ours) = making(&gpu.device, true, BOTH, || Method::of(&gpu.device).now());
        assert_ne!(during, before);
        assert_eq!((Method::of(&gpu.device).now(), ours), (before, Ours::default()));
        let fell = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| making(&gpu.device, true, BOTH, || panic!("on purpose"))));
        assert!(fell.is_err() && Method::of(&gpu.device).now() == before && MAKING.with(Cell::get).is_none());
        // Without anything wanted the device is left alone.
        assert_eq!(making(&gpu.device, true, Wanted::default(), || Method::of(&gpu.device).now()).0, before);
    }
}
