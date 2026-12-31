//! NVIDIA's low latency mode, "Reflex" (`docs/PC_RENDER.md`, "Reflex").
//!
//! The driver holds the engine's thread at the start of a tick of the game until the card can take the frame that tick makes, so what the player
//! does is read as late as it can be. For that it is called there, and it is told where a frame's simulation, its lists and its present begin and end,
//! each time with the frame's number. The number is given at the tick and goes along with the frame:
//!
//! * the tick's thread turns the frame heaps once the frame is built ([`frame_built`]);
//! * the engine's thread that draws takes it from there as it begins ([`posting`]), and puts it into a queue;
//! * the thread that feeds the card takes the oldest as its frame begins ([`submit_begin`]), and the present after that carries it.
//!
//! A frame no tick built (the loading screen) gets a number of its own. The driver is not loaded before the mode is on, and on a card that is not
//! NVIDIA's nothing happens but one line in the log. From Darner's `reflex.rs` (GPL-3.0-or-later).
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Instant;

use darner_game::hooks::Hooks;
use windows::Win32::Graphics::Direct3D12::ID3D12Device;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIFactory4};
use windows::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
use windows::core::{GUID, HRESULT, Interface, s};

use super::driver_profile::{Driver, NVIDIA};
use super::streamline;

const AMD: u32 = 0x1002;
/// `IID_IAmdExtAntiLagApi` (`44085fbe-e839-40c5-bf38-0ebc5ab4d0a6`, official MIT Anti-Lag 2.0 DX12 SDK).
const IID_AMD_EXT_ANTILAG_API: GUID = GUID::from_u128(0x4408_5fbe_e839_40c5_bf38_0ebc_5ab4_d0a6);
const AL2_VTABLE_RELEASE: usize = 2;
const AL2_VTABLE_UPDATE: usize = 3;
const AL2_MODE_ON: u32 = 1;
const AL2_MODE_OFF: u32 = 2;
const AL2_FLAG_SIGNAL_FG_FRAME_TYPE: u32 = 1 << 2;
const AL2_FLAG_IS_INTERPOLATED_FRAME: u32 = 1 << 3;
const AL2_FLAG_SIGNAL_END_OF_FRAME_IDX: u32 = 1 << 5;
const S_OK: HRESULT = HRESULT(0);

/// `AMD::AntiLag2DX12::APIData_v1` (official MIT `ffx_antilag2_dx12.h`).
#[repr(C)]
struct AntiLag2DataV1 {
    ui_size: u32,
    ui_version: u32,
    e_mode: u32,
    s_control_str: *const i8,
    ui_control_str_length: u32,
    max_fps: u32,
}

/// `AMD::AntiLag2DX12::APIData_v2` (official MIT `ffx_antilag2_dx12.h`).
#[repr(C)]
struct AntiLag2DataV2 {
    ui_size: u32,
    ui_version: u32,
    flags: u32,
    ii_frame_idx: u64,
    uii_reserved: [u64; 19],
}

const _: () = {
    assert!(size_of::<AntiLag2DataV1>() == 32);
    assert!(size_of::<AntiLag2DataV2>() == 176);
    assert!(std::mem::offset_of!(AntiLag2DataV2, ii_frame_idx) == 16);
};

/// Zero-DLL AMD Anti-Lag 2.0 DX12 driver interface (`amdxc64.dll` -> `AmdExtD3DCreateInterface`).
struct AmdApi {
    raw: usize,
    /// Last `(enabled, max_fps)` pushed via `APIData_v1` so we never resend state unchanged every frame.
    pushed: Mutex<(bool, u32)>,
}

impl AmdApi {
    /// Parses `DARNER_AMD_ANTILAG2` (default ON; `"0"`, `"off"`, `"false"`, `"no"` disable).
    fn parse_enabled(raw: Option<&str>) -> bool {
        !matches!(raw.map(str::trim), Some(v) if v == "0" || v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("no"))
    }

    fn enabled() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| {
            let on = Self::parse_enabled(std::env::var("DARNER_AMD_ANTILAG2").ok().as_deref());
            if !on {
                tracing::info!("Anti-Lag 2: disabled by DARNER_AMD_ANTILAG2=0");
            }
            on
        })
    }

    /// # Safety
    /// `raw` is a live `IAmdExtAntiLagApi*` COM interface pointer.
    unsafe fn call_update(raw: *mut c_void, data: *mut c_void) -> HRESULT {
        // SAFETY: COM object starts with vtable pointer; slot 3 is `UpdateAntiLagState(void*)`.
        unsafe {
            let vtbl = *raw.cast::<*const *const c_void>();
            let update: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT = std::mem::transmute(*vtbl.add(AL2_VTABLE_UPDATE));
            update(raw, data)
        }
    }

    /// # Safety
    /// `raw` is a live `IAmdExtAntiLagApi*` COM interface pointer owned by caller.
    unsafe fn call_release(raw: *mut c_void) -> u32 {
        // SAFETY: COM object starts with vtable pointer; slot 2 is `IUnknown::Release()`.
        unsafe {
            let vtbl = *raw.cast::<*const *const c_void>();
            let release: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(*vtbl.add(AL2_VTABLE_RELEASE));
            release(raw)
        }
    }

    fn load_for(device: &ID3D12Device) -> Result<AmdApi, String> {
        if !Self::enabled() {
            return Err("disabled by DARNER_AMD_ANTILAG2=0".into());
        }
        type CreateInterface = unsafe extern "C" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT;
        // SAFETY: queries already-loaded `amdxc64.dll` in-process without loading any external DLL.
        unsafe {
            let module = GetModuleHandleA(s!("amdxc64.dll")).map_err(|_| "amdxc64.dll is not loaded".to_owned())?;
            let proc = GetProcAddress(module, s!("AmdExtD3DCreateInterface")).ok_or_else(|| "amdxc64.dll lacks AmdExtD3DCreateInterface".to_owned())?;
            let create: CreateInterface = std::mem::transmute(proc);
            let mut iface: *mut c_void = std::ptr::null_mut();
            let hr = create(device.as_raw(), &IID_AMD_EXT_ANTILAG_API, &mut iface);
            if hr != S_OK || iface.is_null() {
                return Err(format!("AmdExtD3DCreateInterface(IAmdExtAntiLagApi) returned {:#x}", hr.0 as u32));
            }
            let mut init = AntiLag2DataV1 {
                ui_size: size_of::<AntiLag2DataV1>() as u32,
                ui_version: 1,
                e_mode: AL2_MODE_OFF,
                s_control_str: std::ptr::null(),
                ui_control_str_length: 0,
                max_fps: 0,
            };
            let hr = Self::call_update(iface, (&raw mut init).cast());
            if hr != S_OK {
                Self::call_release(iface);
                return Err(format!("Anti-Lag 2 initial UpdateAntiLagState returned {:#x}", hr.0 as u32));
            }
            Ok(AmdApi { raw: iface as usize, pushed: Mutex::new((false, 0)) })
        }
    }

    fn set_mode(&self, enabled: bool, max_fps: u32) -> HRESULT {
        let mut pushed = self.pushed.lock().unwrap_or_else(PoisonError::into_inner);
        if *pushed == (enabled, max_fps) {
            return S_OK;
        }
        let mut v1 = AntiLag2DataV1 {
            ui_size: size_of::<AntiLag2DataV1>() as u32,
            ui_version: 1,
            e_mode: if enabled { AL2_MODE_ON } else { AL2_MODE_OFF },
            s_control_str: std::ptr::null(),
            ui_control_str_length: 0,
            max_fps,
        };
        // SAFETY: `self.raw` is a live `IAmdExtAntiLagApi*`; `v1` lives for the call.
        let hr = unsafe { Self::call_update(self.raw as *mut c_void, (&raw mut v1).cast()) };
        if hr == S_OK {
            *pushed = (enabled, max_fps);
        }
        hr
    }

    /// Calls `Update(enabled, max_fps)`: pushes `APIData_v1` only on changes, then calls `UpdateAntiLagState(null)`.
    /// Returns the raw `HRESULT` so callers can distinguish `S_OK` (driver actively slept) from `S_FALSE` (driver idle).
    fn update(&self, enabled: bool, max_fps: u32) -> HRESULT {
        let _ = self.set_mode(enabled, max_fps);
        // SAFETY: `self.raw` is a live `IAmdExtAntiLagApi*`; `null` inserts the driver's latency sleep if active.
        unsafe { Self::call_update(self.raw as *mut c_void, std::ptr::null_mut()) }
    }

    fn mark_end_of_frame(&self) -> HRESULT {
        let mut v2 = AntiLag2DataV2 {
            ui_size: size_of::<AntiLag2DataV2>() as u32,
            ui_version: 2,
            flags: AL2_FLAG_SIGNAL_END_OF_FRAME_IDX,
            ii_frame_idx: 0,
            uii_reserved: [0; 19],
        };
        // SAFETY: `self.raw` is a live `IAmdExtAntiLagApi*`; `v2` lives for the call.
        unsafe { Self::call_update(self.raw as *mut c_void, (&raw mut v2).cast()) }
    }

    fn set_fg_frame_type(&self, interpolated: bool) -> HRESULT {
        let flags = AL2_FLAG_SIGNAL_FG_FRAME_TYPE | if interpolated { AL2_FLAG_IS_INTERPOLATED_FRAME } else { 0 };
        let mut v2 = AntiLag2DataV2 {
            ui_size: size_of::<AntiLag2DataV2>() as u32,
            ui_version: 2,
            flags,
            ii_frame_idx: 0,
            uii_reserved: [0; 19],
        };
        // SAFETY: `self.raw` is a live `IAmdExtAntiLagApi*`; `v2` lives for the call.
        unsafe { Self::call_update(self.raw as *mut c_void, (&raw mut v2).cast()) }
    }
}

impl Drop for AmdApi {
    fn drop(&mut self) {
        if self.raw != 0 {
            // SAFETY: interface acquired once in `load_for`, released once here.
            unsafe { Self::call_release(self.raw as *mut c_void) };
            self.raw = 0;
        }
    }
}

const SET_SLEEP_MODE: u32 = 0xac1c_a9e0;
const SLEEP: u32 = 0x852c_d1d2;
const SET_LATENCY_MARKER: u32 = 0xd998_4c05;

/// `NV_SET_SLEEP_MODE_PARAMS_V1`.
#[repr(C)]
struct SleepMode {
    version: u32,
    low_latency: u8,
    boost: u8,
    /// The shortest frame it allows; 0: no limit.
    least_us: u32,
    markers: u8,
    least_queue_time: u8,
    rest: [u8; 30],
}

/// `NV_LATENCY_MARKER_PARAMS_V1`.
#[repr(C)]
struct Marker {
    version: u32,
    frame: u64,
    kind: u32,
    rest: [u64; 8],
}

const _: () = assert!(size_of::<SleepMode>() == 44 && size_of::<Marker>() == 88);

const fn version<T>() -> u32 {
    size_of::<T>() as u32 | 1 << 16
}

/// `NV_LATENCY_MARKER_TYPE`.
#[derive(Clone, Copy)]
#[repr(u32)]
enum Kind {
    SimulationStart = 0,
    SimulationEnd = 1,
    SubmitStart = 2,
    SubmitEnd = 3,
    PresentStart = 4,
    PresentEnd = 5,
}

struct Api {
    /// (It lives as long as the process.)
    device: usize,
    set_sleep_mode: unsafe extern "C" fn(*mut c_void, *mut SleepMode) -> i32,
    sleep: unsafe extern "C" fn(*mut c_void) -> i32,
    marker: unsafe extern "C" fn(*mut c_void, *mut Marker) -> i32,
}

const OFF: u8 = 0;
const ON: u8 = 1;
const BOOST: u8 = 2;
/// The driver has not been told anything yet.
const NOTHING: u8 = u8::MAX;

/// Loaded vendor low-latency backend.
enum Loaded {
    Nvidia(Api),
    Amd(AmdApi),
}

/// Looked for when the mode is first to be on.
static API: OnceLock<Result<Loaded, String>> = OnceLock::new();
/// Who holds the threads and is told of the frames: NVIDIA driver, Streamline, or AMD Anti-Lag 2.
#[derive(Clone, Copy)]
enum Way {
    Driver(&'static Api),
    Streamline,
    AmdAntiLag2(&'static AmdApi),
}

/// The mode was given by way of Streamline.
static BY_STREAMLINE: AtomicBool = AtomicBool::new(false);
/// True when the active backend is AMD Anti-Lag 2.0 DX12 (`amdxc64.dll`).
static BY_AMD_AL2: AtomicBool = AtomicBool::new(false);
/// True ONLY when AMD Anti-Lag 2's `UpdateAntiLagState(null)` actually returned `S_OK` (driver actively sleeping).
/// When `S_FALSE` is returned (no Adrenalin AL2 profile), Sim-Origin DXGI waitable pacing owns latency!
static AL2_SLEEPING: AtomicBool = AtomicBool::new(false);
static WANTED: AtomicU8 = AtomicU8::new(ON);
static GIVEN: AtomicU8 = AtomicU8::new(NOTHING);
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// What the setting says: 0 off, 1 on, 2 on with the card at its highest clock; none: on. Any thread, any time: the engine's next thread that comes by
/// tells the driver.
pub(crate) fn set(value: Option<f64>) {
    WANTED.store(mode(value), Relaxed);
}

/// The mode the driver is in, by the same numbers.
pub(super) fn now() -> u8 {
    if ACTIVE.load(Relaxed) { GIVEN.load(Relaxed) } else { OFF }
}

/// Whether a GPU driver (NVIDIA Reflex or actively-sleeping AMD Anti-Lag 2) is currently pacing frames.
///
/// Crucially returns `false` on AMD when `UpdateAntiLagState(null)` returns `S_FALSE` so DXGI waitable
/// latency pacing is NEVER dropped unless the AMD driver is genuinely sleeping!
pub(super) fn driver_pacing_active() -> bool {
    if !ACTIVE.load(Relaxed) {
        return false;
    }
    if BY_AMD_AL2.load(Relaxed) { AL2_SLEEPING.load(Acquire) } else { true }
}

fn mode(value: Option<f64>) -> u8 {
    match value {
        None => ON,
        Some(v) if v >= 1.5 => BOOST,
        Some(v) if v >= 0.5 => ON,
        Some(_) => OFF,
    }
}

/// Streamline is left alone: the driver is told the mode by us from here on.
pub(super) fn anew() {
    GIVEN.store(NOTHING, Release);
}

/// What Streamline generates needs the mode on, whatever the setting says; the setting counts again once nothing is wanted of it.
fn meant(wanted: u8, needed: bool) -> u8 {
    if needed { wanted.max(ON) } else { wanted }
}

fn api() -> Option<Way> {
    let wanted = meant(WANTED.load(Relaxed), streamline::needs_reflex());
    if GIVEN.load(Acquire) != wanted {
        give(wanted);
    }
    if !ACTIVE.load(Relaxed) {
        return None;
    }
    if BY_STREAMLINE.load(Relaxed) {
        return Some(Way::Streamline);
    }
    match API.get()?.as_ref().ok()? {
        Loaded::Nvidia(api) => Some(Way::Driver(api)),
        Loaded::Amd(amd) => Some(Way::AmdAntiLag2(amd)),
    }
}

#[cold]
fn give(wanted: u8) {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
    if GIVEN.load(Relaxed) == wanted {
        return;
    }
    let on = wanted != OFF;
    let through = streamline::has_reflex();
    let api = match through {
        true => None,
        false if on => Some(API.get_or_init(load)),
        false => API.get(),
    };
    let mut is_amd_al2 = false;
    let active = match api {
        None if through => {
            let answer = streamline::reflex_set(wanted.into());
            let raised = if wanted > WANTED.load(Relaxed) { " (its generated pictures need it, so it is on although the setting says off)" } else { "" };
            tracing::info!("Reflex by Streamline: low latency mode {}{raised}, answer {answer}", ["off", "on", "on, with boost"][usize::from(wanted.min(BOOST))]);
            on && answer == 0
        }
        None => false,
        Some(Err(why)) => {
            if on {
                tracing::info!("Reflex / Anti-Lag 2: not there: {why}");
            }
            false
        }
        Some(Ok(Loaded::Nvidia(api))) => {
            let boost = wanted == BOOST;
            let mut mode = SleepMode {
                version: version::<SleepMode>(),
                low_latency: on.into(),
                boost: boost.into(),
                least_us: 0,
                markers: 1,
                least_queue_time: 0,
                rest: [0; 30],
            };
            // SAFETY: the renderer's device, and a structure of the version it names.
            let answer = unsafe { (api.set_sleep_mode)(api.device as *mut c_void, &mut mode) };
            if answer != 0 {
                tracing::warn!("Reflex: the driver refuses the low latency mode: {answer}");
            } else {
                tracing::info!("Reflex: low latency mode {}", if boost { "on, with boost" } else if on { "on" } else { "off" });
            }
            on && answer == 0
        }
        Some(Ok(Loaded::Amd(amd))) => {
            is_amd_al2 = true;
            let max_fps = amd_target_fps(super::frames::most(), super::generate::wanted().is_ok_and(|n| n > 0));
            let hr = amd.set_mode(on, max_fps);
            if hr != S_OK {
                tracing::warn!("Anti-Lag 2: driver refused mode change ({:#x})", hr.0 as u32);
            } else {
                tracing::info!("Anti-Lag 2: DX12 SDK {} (zero-DLL amdxc64.dll; DARNER_AMD_ANTILAG2=0 disables)", if on { "ready" } else { "off" });
            }
            if !on {
                AL2_SLEEPING.store(false, Release);
            }
            on && hr == S_OK
        }
    };
    if !active {
        // (Numbers of before are not to come up when it is on again.)
        BUILT.store(0, Relaxed);
        FRAME.store(0, Relaxed);
        AL2_SLEEPING.store(false, Release);
        *submitting() = Submitting::new();
    }
    BY_STREAMLINE.store(through, Relaxed);
    BY_AMD_AL2.store(active && is_amd_al2, Relaxed);
    ACTIVE.store(active, Relaxed);
    GIVEN.store(wanted, Release);
}

fn load() -> Result<Loaded, String> {
    let device = &super::card::get().ok_or("there is no device")?.device;
    // SAFETY: plain queries about the card the device is of.
    let vendor = unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).map_err(|e| format!("which card it is: {e}"))?;
        let card: IDXGIAdapter1 = factory.EnumAdapterByLuid(device.GetAdapterLuid()).map_err(|e| format!("which card it is: {e}"))?;
        card.GetDesc1().map_err(|e| format!("which card it is: {e}"))?.VendorId
    };
    if vendor == AMD {
        return AmdApi::load_for(device).map(Loaded::Amd);
    }
    if vendor != NVIDIA {
        return Err("the card is neither NVIDIA's nor AMD's".into());
    }
    let driver = Driver::load().map_err(|why| why.0)?;
    // SAFETY: the driver's functions of these numbers, with their signatures from `nvapi.h`.
    unsafe {
        Ok(Loaded::Nvidia(Api {
            device: device.as_raw() as usize,
            set_sleep_mode: driver.get(SET_SLEEP_MODE).map_err(|why| why.0)?,
            sleep: driver.get(SLEEP).map_err(|why| why.0)?,
            marker: driver.get(SET_LATENCY_MARKER).map_err(|why| why.0)?,
        }))
    }
}

// ---- The frames' numbers ------------------------------------------------------------------------------------------------------------------

/// The last number given; the first is 1.
static LAST: AtomicU64 = AtomicU64::new(0);

fn number() -> u64 {
    LAST.fetch_add(1, Relaxed) + 1
}

/// The tick that runs, the last one that turned the heaps, and the frame that is built and that nobody draws yet (0: none).
static TICK: AtomicU64 = AtomicU64::new(0);
static TURNED: AtomicU64 = AtomicU64::new(0);
static BUILT: AtomicU64 = AtomicU64::new(0);
/// See [`frame`].
static FRAME: AtomicU64 = AtomicU64::new(0);

/// The number of the frame the card is being fed with now, which is the one in the markers of its present; it stays until the next frame begins.
/// 0: the mode is off, or not there.
#[allow(dead_code)]
pub(crate) fn frame() -> u64 {
    if ACTIVE.load(Relaxed) { FRAME.load(Relaxed) } else { 0 }
}

/// So many frames wait at the most; more are of items that never came.
const POSTED: usize = 4;

/// Numbers, and whether a tick gave them.
struct Submitting {
    posted: VecDeque<(u64, bool)>,
    current: Option<(u64, bool)>,
}

impl Submitting {
    const fn new() -> Submitting {
        Submitting { posted: VecDeque::new(), current: None }
    }

    /// The frame with number `built` is drawn from here on (0: nobody built it).
    fn post(&mut self, built: u64) {
        self.posted.push_back(if built != 0 { (built, true) } else { (number(), false) });
        while self.posted.len() > POSTED {
            self.posted.pop_front();
        }
    }

    fn begin(&mut self) -> u64 {
        let next = self.posted.pop_front().unwrap_or_else(|| (number(), false));
        self.current = Some(next);
        next.0
    }

    fn present(&mut self) -> (u64, bool) {
        self.current.take().unwrap_or_else(|| (number(), false))
    }
}

static SUBMITTING: Mutex<Submitting> = Mutex::new(Submitting::new());

fn submitting() -> MutexGuard<'static, Submitting> {
    SUBMITTING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Since the last line: sleeps, their microseconds, the longest; presents with a tick's number, and with one of their own; calls refused.
static COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

fn mark(way: Way, frame: u64, kind: Kind) {
    let answer = match way {
        Way::Streamline => streamline::mark(frame, kind as u32),
        Way::Driver(api) => {
            let mut marker = Marker { version: version::<Marker>(), frame, kind: kind as u32, rest: [0; 8] };
            // SAFETY: the renderer's device, and a structure of the version it names.
            unsafe { (api.marker)(api.device as *mut c_void, &mut marker) }
        }
        Way::AmdAntiLag2(_) => return,
    };
    COUNTS[5].fetch_add((answer != 0).into(), Relaxed);
}

fn record_sleep(began: Instant, refused: bool) {
    let slept = began.elapsed().as_micros() as u64;
    COUNTS[0].fetch_add(1, Relaxed);
    COUNTS[1].fetch_add(slept, Relaxed);
    COUNTS[2].fetch_max(slept, Relaxed);
    COUNTS[5].fetch_add(u64::from(refused), Relaxed);
}

/// Computes `maxFPS` for AMD Anti-Lag 2 (`SetAntiLagMode` / `UpdateAntiLagState`):
/// forwards the player's FPS cap when Frame Generation is off so Anti-Lag 2 paces directly to
/// the cap in one driver sleep without stacking behind `Pace`, and passes `0` (uncapped) while
/// FG is active so the driver never caps generated frames at the base-frame rate.
fn amd_target_fps(cap: Option<u32>, fg_active: bool) -> u32 {
    if fg_active { 0 } else { cap.unwrap_or(0) }
}

fn tick_begins() {
    let Some(api) = api() else {
        // Neither Reflex nor Anti-Lag 2 is active: run Sim-Origin DXGI waitable latency pacing
        // right before input polling and game simulation (`DARNER_SIM_LATENCY_WAIT=0` disables).
        let _ = super::screen::sim_wait_before_tick();
        return;
    };
    let began = Instant::now();
    match api {
        // (Its sleep is told which frame it is for.)
        Way::Streamline => {
            let frame = number();
            let answer = streamline::reflex_sleep(frame);
            record_sleep(began, answer != 0);
            TICK.store(frame, Relaxed);
            mark(api, frame, Kind::SimulationStart);
        }
        // SAFETY: the renderer's device.
        Way::Driver(drv) => {
            let answer = unsafe { (drv.sleep)(drv.device as *mut c_void) };
            let frame = number();
            record_sleep(began, answer != 0);
            TICK.store(frame, Relaxed);
            mark(api, frame, Kind::SimulationStart);
        }
        Way::AmdAntiLag2(amd) => {
            let max_fps = amd_target_fps(super::frames::most(), super::generate::wanted().is_ok_and(|n| n > 0));
            let hr = amd.update(true, max_fps);
            let slept = hr == S_OK;
            let prev = AL2_SLEEPING.swap(slept, Release);
            if slept != prev {
                tracing::info!(
                    "Anti-Lag 2: driver pacing {}",
                    if slept { "active (S_OK)" } else { "idle (S_FALSE); using Sim-Origin DXGI waitable pacing" }
                );
            }
            if slept {
                record_sleep(began, false);
            } else {
                if hr.0 < 0 {
                    COUNTS[5].fetch_add(1, Relaxed);
                }
                // Driver returned `S_FALSE` (no active Adrenalin AL2 sleep): use Sim-Origin waitable pacing!
                let _ = super::screen::sim_wait_before_tick();
            }
        }
    }
}

fn tick_ends() {
    let frame = TICK.swap(0, Relaxed);
    if let Some(api) = api().filter(|_| frame != 0) {
        mark(api, frame, Kind::SimulationEnd);
    }
}

/// The frame heaps turn: the tick has built its frame. (Outside of a tick, and at its second turn, nothing.)
pub(super) fn frame_built() {
    let frame = TICK.load(Relaxed);
    if frame != 0 && TURNED.swap(frame, Relaxed) != frame {
        BUILT.store(frame, Relaxed);
    }
}

/// The thread that feeds the card begins a frame.
pub(super) fn submit_begin() {
    let Some(api) = api() else { return };
    if matches!(api, Way::AmdAntiLag2(_)) {
        return;
    }
    let frame = submitting().begin();
    FRAME.store(frame, Relaxed);
    mark(api, frame, Kind::SubmitStart);
}

/// Right before the window's present: the frame's number for [`present_end`] (0: the mode is off).
pub(super) fn present_begin() -> u64 {
    let Some(api) = api() else { return 0 };
    if let Way::AmdAntiLag2(amd) = api {
        let hr = amd.mark_end_of_frame();
        if hr.0 < 0 {
            COUNTS[5].fetch_add(1, Relaxed);
        }
        return 0;
    }
    let (frame, ticked) = submitting().present();
    FRAME.store(frame, Relaxed);
    COUNTS[if ticked { 3 } else { 4 }].fetch_add(1, Relaxed);
    mark(api, frame, Kind::SubmitEnd);
    mark(api, frame, Kind::PresentStart);
    frame
}

pub(super) fn present_end(frame: u64) {
    if let Some(api) = api().filter(|_| frame != 0) {
        mark(api, frame, Kind::PresentEnd);
    }
}

/// Notifies AMD Anti-Lag 2 on the presentation thread right before `Present()` whether the frame is interpolated (`true`) or real (`false`).
pub(super) fn set_fg_frame_type(interpolated: bool) {
    if let Some(Way::AmdAntiLag2(amd)) = api() {
        let hr = amd.set_fg_frame_type(interpolated);
        if hr.0 < 0 {
            COUNTS[5].fetch_add(1, Relaxed);
        }
    }
}

/// What was counted since the last line; none while the mode is off.
pub(super) fn line() -> Option<String> {
    let [sleeps, slept, longest, ticked, own, refused] = COUNTS.each_ref().map(|c| c.swap(0, Relaxed));
    if !ACTIVE.load(Relaxed) {
        return super::screen::sim_latency_line();
    }
    let each = slept as f64 / 1000.0 / sleeps.max(1) as f64;
    if BY_AMD_AL2.load(Relaxed) {
        let sim = super::screen::sim_latency_line().map_or(String::new(), |s| format!("; {s}"));
        return Some(format!(
            "Anti-Lag 2: {} ({sleeps} driver sleeps, {each:.1} ms avg, {:.1} ms max; {refused} errors){sim}",
            if AL2_SLEEPING.load(Acquire) { "driver pacing" } else { "standby" },
            longest as f64 / 1000.0
        ));
    }
    Some(format!(
        "Reflex: {sleeps} sleeps before a tick, {each:.1} ms each, the longest {:.1} ms; {ticked} presents with a tick's number, {own} with one of their own; {refused} calls refused",
        longest as f64 / 1000.0
    ))
}

// ---- What the engine calls ----------------------------------------------------------------------------------------------------------------

static TICKING: AtomicUsize = AtomicUsize::new(0);
static POSTING: AtomicUsize = AtomicUsize::new(0);

/// In place of the engine's tick of the game in play, which reads the pads, moves the world and builds the frame.
extern "system" fn ticking(state: usize) -> usize {
    // SAFETY: what the detour left there: the engine's function, with this signature.
    let original: extern "system" fn(usize) -> usize = unsafe { std::mem::transmute(TICKING.load(Acquire)) };
    tick_begins();
    let done = original(state);
    tick_ends();
    done
}

/// In place of the engine's function by which the thread that draws begins a frame. `token`: 0 for a new one; one that is shown again has its own, and no
/// beginning on the thread that feeds the card. (The upscaler asks for its resets here: a function's place can be taken once.)
extern "system" fn posting(token: u64) -> u64 {
    // SAFETY: as above.
    let original: extern "system" fn(u64) -> u64 = unsafe { std::mem::transmute(POSTING.load(Acquire)) };
    super::upscaler::frame_begins();
    let built = BUILT.swap(0, Relaxed);
    if token == 0 && ACTIVE.load(Relaxed) {
        submitting().post(built);
    }
    original(token)
}

/// Without the first there is no sleep, without the second frames have numbers of their own: the game runs either way.
///
/// # Safety
/// `base` is where the program of `hooks` is mapped; nothing of it runs yet.
pub unsafe fn install(base: usize, hooks: &'static Hooks) {
    for (f, ours, original, what) in [
        (&hooks.ingame_tick, ticking as *const () as usize, &TICKING, "the tick of the game"),
        (&hooks.post_frame_token, posting as *const () as usize, &POSTING, "the beginning of a frame that is drawn"),
    ] {
        let Some(f) = f else {
            tracing::warn!("Reflex: {what} is not in the table for this build");
            continue;
        };
        // SAFETY: by contract; the bytes are compared.
        if let Err(e) = unsafe { darner_loader::detour(base + f.rva, f.entry, f.rip_relative, ours, original) } {
            tracing::warn!("Reflex: {what} at +{:#x}: {e}", f.rva);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_setting_has_three_values_and_is_on_by_itself() {
        assert_eq!([None, Some(0.0), Some(1.0), Some(2.0)].map(mode), [ON, OFF, ON, BOOST]);
    }

    #[test]
    fn generated_pictures_of_streamlines_need_the_mode_and_leave_boost() {
        assert_eq!([OFF, ON, BOOST].map(|m| meant(m, true)), [ON, ON, BOOST]);
        assert_eq!([OFF, ON, BOOST].map(|m| meant(m, false)), [OFF, ON, BOOST]);
    }

    #[test]
    fn structures_say_their_size_and_lie_as_the_driver_has_them() {
        assert_eq!((version::<SleepMode>(), version::<Marker>()), (0x1_002c, 0x1_0058));
        assert_eq!((std::mem::offset_of!(SleepMode, least_us), std::mem::offset_of!(SleepMode, markers)), (8, 12));
        assert_eq!((std::mem::offset_of!(Marker, frame), std::mem::offset_of!(Marker, kind)), (8, 16));
    }

    #[test]
    fn a_ticks_number_arrives_at_its_present() {
        let mut s = Submitting::new();
        // Two frames on their way: the older one is first.
        s.post(1001);
        s.post(1002);
        assert_eq!((s.begin(), s.present()), (1001, (1001, true)));
        assert_eq!((s.begin(), s.present()), (1002, (1002, true)));
        // Nobody built it, or it never began: a number of its own, each time another.
        s.post(0);
        let own = s.begin();
        assert_eq!(s.present(), (own, false));
        assert!(s.present().0 > own);
        // Items that never came are dropped, the oldest first.
        (1..=6).for_each(|n| s.post(2000 + n));
        assert_eq!((s.posted.len(), s.begin()), (POSTED, 2003));
    }

    #[test]
    fn heaps_that_turn_outside_of_a_tick_build_nothing() {
        frame_built();
        assert_eq!(BUILT.load(Relaxed), 0);
        TICK.store(7, Relaxed);
        frame_built();
        assert_eq!(BUILT.swap(0, Relaxed), 7);
        frame_built();
        assert_eq!(BUILT.load(Relaxed), 0, "its second turn");
        TICK.store(0, Relaxed);
        assert_eq!(frame(), 0, "the mode is off");
    }

    #[test]
    fn amd_antilag2_abi_guid_flags_and_env_opt_out_match_official_sdk() {
        assert_eq!(IID_AMD_EXT_ANTILAG_API.data1, 0x4408_5fbe);
        assert_eq!(IID_AMD_EXT_ANTILAG_API.data2, 0xe839);
        assert_eq!(IID_AMD_EXT_ANTILAG_API.data3, 0x40c5);
        assert_eq!(IID_AMD_EXT_ANTILAG_API.data4, [0xbf, 0x38, 0x0e, 0xbc, 0x5a, 0xb4, 0xd0, 0xa6]);
        assert_eq!(size_of::<AntiLag2DataV1>(), 32);
        assert_eq!(size_of::<AntiLag2DataV2>(), 176);
        assert_eq!(std::mem::offset_of!(AntiLag2DataV1, s_control_str), 16);
        assert_eq!(std::mem::offset_of!(AntiLag2DataV1, max_fps), 28);
        assert_eq!(std::mem::offset_of!(AntiLag2DataV2, flags), 8);
        assert_eq!(std::mem::offset_of!(AntiLag2DataV2, ii_frame_idx), 16);
        assert!(AmdApi::parse_enabled(None));
        assert!(AmdApi::parse_enabled(Some("1")));
        assert!(!AmdApi::parse_enabled(Some("0")));
        assert!(!AmdApi::parse_enabled(Some("off")));
        assert!(!AmdApi::parse_enabled(Some("FALSE")));
    }

    #[test]
    fn amd_antilag2_loads_live_on_amd_gpu_and_handles_v1_v2_and_s_false_cleanly() {
        let Some(gpu) = super::super::testgpu::Gpu::get() else { return };
        // SAFETY: plain DXGI adapter vendor query.
        let vendor = unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
            let card: IDXGIAdapter1 = factory.EnumAdapterByLuid(gpu.device.GetAdapterLuid()).unwrap();
            card.GetDesc1().unwrap().VendorId
        };
        if vendor != AMD {
            return;
        }
        let amd = AmdApi::load_for(&gpu.device).expect("AMD Anti-Lag 2 DX12 interface should load from amdxc64.dll");
        assert_eq!(amd_target_fps(None, false), 0);
        assert_eq!(amd_target_fps(Some(160), false), 160);
        assert_eq!(amd_target_fps(Some(80), true), 0);
        assert_eq!(amd.set_mode(true, 160), S_OK);
        let hr = amd.update(true, 160);
        assert!(hr == S_OK || hr == HRESULT(1), "UpdateAntiLagState(160) returned unexpected {:#x}", hr.0 as u32);
        let hr0 = amd.update(true, 0);
        assert!(hr0 == S_OK || hr0 == HRESULT(1), "UpdateAntiLagState(0) returned unexpected {:#x}", hr0.0 as u32);
        assert_eq!(amd.mark_end_of_frame(), S_OK);
        assert_eq!(amd.set_fg_frame_type(true), S_OK);
        assert_eq!(amd.set_fg_frame_type(false), S_OK);
        assert_eq!(amd.set_mode(false, 0), S_OK);
        println!("Anti-Lag 2 live RX 6950 XT check: UpdateAntiLagState(160)={:#x}, (0)={:#x} (0=S_OK active, 1=S_FALSE standby)", hr.0 as u32, hr0.0 as u32);
        drop(amd);
    }
}
