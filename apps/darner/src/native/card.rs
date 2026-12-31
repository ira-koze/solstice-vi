//! Whether a card of this PC can draw what the native program asks of it, before anything is made for it: the same questions as the program's own
//! (`native/`'s `render/card.rs`), asked in a process of its own (`darner native-card`), so that the classic start has no device of ours in it and a
//! driver that fails here ends nobody else.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;

const CAN: &str = "card: ";
const CANNOT: &str = "no card: ";
pub(super) const IN_PLACE: &str = "Resizable BAR (is it on in the BIOS?)";
const PATIENCE: Duration = Duration::from_secs(60);

/// The card the native program would take, with its driver's version. `Err`: there is none, and what each lacks. `cvv`:
/// the native program will ask NVIDIA's driver for the memory the processor writes, where Windows has none.
pub(super) fn ask(cvv: bool) -> Result<String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut other = Command::new(std::env::current_exe()?);
    other.arg("native-card").env("DARNER_CVV", if cvv { "1" } else { "0" }).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).creation_flags(CREATE_NO_WINDOW);
    let mut other = other.spawn().context("asking the graphics card")?;
    let began = Instant::now();
    let ended = loop {
        if let Some(ended) = other.try_wait()? {
            break ended;
        }
        if began.elapsed() > PATIENCE {
            let _ = other.kill();
            let _ = other.wait();
            bail!("the graphics card did not say what it can do within {} s", PATIENCE.as_secs());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let mut said = String::new();
    other.stdout.take().context("what the card said")?.read_to_string(&mut said)?;
    read(&said).unwrap_or_else(|| bail!("the graphics card could not be asked ({ended})"))
}

/// Runs the out-of-process [`ask`] probe first; if it times out or fails (e.g. cold Defender MAPS
/// stall on a freshly compiled exe) and `allow_in_process` is true (native launch that will not
/// fall back to classic D3D12 in this process), immediately falls back to an in-process probe (<100 ms).
pub(super) fn ask_or_in_process(cvv: bool, allow_in_process: bool) -> Result<String> {
    match ask(cvv) {
        Ok(card) => Ok(card),
        Err(why) if allow_in_process => {
            println!("native         out-of-process card probe failed ({why:#}); probing graphics card in-process");
            let line = look_with_cvv(cvv);
            read(&line).unwrap_or_else(|| Err(why))
        }
        Err(why) => Err(why),
    }
}

/// Resolves the `D3D12Core.dll` path used for `card.stamp` keying: prefers `native/D3D12/D3D12Core.dll`,
/// falling back to `beside/D3D12/D3D12Core.dll` before first extraction so helper pre-warms match.
pub(super) fn resolve_d3d12_core(folder: &Path, beside: &Path) -> PathBuf {
    let in_native = folder.join("D3D12/D3D12Core.dll");
    if in_native.is_file() {
        in_native
    } else {
        beside.join("D3D12/D3D12Core.dll")
    }
}

/// Lightweight DXGI-only hardware & driver fingerprint (NO `D3D12CreateDevice`), keyed with the
/// D3D12Core runtime, executable stamp, and `cvv` flag so warm launches skip spawning the
/// `native-card` subprocess unless hardware, driver, runtime, binary, or `cvv` changed.
fn dxgi_fingerprint() -> Option<String> {
    windows_own_winmm();
    // SAFETY: pure DXGI factory/adapter enumeration; creates no Direct3D 12 device.
    unsafe {
        let factory: IDXGIFactory6 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
        let mut sig = String::new();
        for i in 0.. {
            let Ok(card) = factory.EnumAdapterByGpuPreference::<IDXGIAdapter1>(i, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE) else {
                break;
            };
            let Ok(desc) = card.GetDesc1() else { continue };
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            let driver = card.CheckInterfaceSupport(&IDXGIDevice::IID).unwrap_or(0) as u64;
            sig.push_str(&format!(
                "{:04x}:{:04x}:{:08x}:{:02x}:{:x}:{:x}:{driver:016x};",
                desc.VendorId, desc.DeviceId, desc.SubSysId, desc.Revision, desc.AdapterLuid.HighPart, desc.AdapterLuid.LowPart
            ));
        }
        (!sig.is_empty()).then_some(sig)
    }
}

fn card_cache_key(cvv: bool, dxgi: &str, d3d12_stamp: Option<(u64, u128)>, exe_stamp: Option<(u64, u128)>) -> String {
    let fmt = |s: Option<(u64, u128)>| s.map_or_else(|| "none".to_owned(), |(l, t)| format!("{l}:{t}"));
    format!("v1\t{}\t{dxgi}\t{}\t{}", u8::from(cvv), fmt(d3d12_stamp), fmt(exe_stamp))
}

fn current_cache_key(cvv: bool, d3d12_core: &Path) -> Option<String> {
    let dxgi = dxgi_fingerprint()?;
    let d3d12 = super::parts::file_stamp(d3d12_core);
    let exe = std::env::current_exe().ok().and_then(|p| super::parts::file_stamp(&p));
    Some(card_cache_key(cvv, &dxgi, d3d12, exe))
}

fn read_cached_card(stamp_file: &Path, expected_key: &str) -> Option<String> {
    let text = std::fs::read_to_string(stamp_file).ok()?;
    let (key, value) = text.split_once('\n')?;
    (key == expected_key && !value.trim().is_empty()).then(|| value.trim().to_owned())
}

fn write_cached_card(stamp_dir: &Path, key: &str, card: &str) {
    if std::fs::create_dir_all(stamp_dir).is_ok() {
        let _ = super::put(&stamp_dir.join("card.stamp"), format!("{key}\n{card}\n").as_bytes());
    }
}

/// Pre-warms `card.stamp` from `darner.exe native-card` helper output (used by
/// `Check-Native-Ready.cmd` and `Solstice-Studio`) so the first game launch hits cache in <10 ms.
pub(super) fn warm_cache_from_helper(cvv: bool, d3d12_core: &Path, stamp_dir: &Path, look_line: &str) {
    let cache_on = !std::env::var("DARNER_CARD_CACHE").is_ok_and(|v| matches!(v.trim(), "0" | "off"));
    if !cache_on {
        return;
    }
    if let Some(Ok(card)) = read(look_line)
        && let Some(key) = current_cache_key(cvv, d3d12_core)
    {
        write_cached_card(stamp_dir, &key, &card);
    }
}

/// Cached variant of [`ask`]: returns the cached adapter/driver string in <10 ms when the DXGI
/// adapter/driver signature, `D3D12Core.dll` stamp, executable stamp, and `cvv` all match.
/// Falls back to an in-process probe if `allow_in_process` is true and the child stalls or fails.
/// Set `DARNER_CARD_CACHE=0` to always run the D3D12 probe.
pub(super) fn ask_cached(cvv: bool, d3d12_core: &Path, stamp_dir: &Path, allow_in_process: bool) -> Result<String> {
    let cache_on = !std::env::var("DARNER_CARD_CACHE").is_ok_and(|v| matches!(v.trim(), "0" | "off"));
    let stamp_file = stamp_dir.join("card.stamp");
    let key = cache_on.then(|| current_cache_key(cvv, d3d12_core)).flatten();
    if let Some(key) = &key
        && let Some(hit) = read_cached_card(&stamp_file, key)
    {
        return Ok(hit);
    }
    let card = ask_or_in_process(cvv, allow_in_process)?;
    if let Some(key) = &key {
        write_cached_card(stamp_dir, key, &card);
    }
    Ok(card)
}

/// What the answer ends with: the kind of card its programs are made for (`darner_pack::Card`).
const KIND: &str = ", programs for ";

/// The kind of card in what [`ask`] says.
pub(super) fn kind(card: &str) -> &str {
    card.rsplit_once(KIND).map_or("", |c| c.1)
}

/// The kind of a card, by its maker's number and its own and the most lanes of a wave it runs, as Darner tells its converter.
fn kind_of(maker: u32, number: u32, device: &ID3D12Device) -> darner_pack::Card {
    let mut waves = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
    // SAFETY: a structure of the size the query writes. Where the device does not know it, it stays at nought.
    let known = unsafe { device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS1, (&raw mut waves).cast(), size_of_val(&waves) as u32) }.is_ok();
    let amd = maker == 0x1002;
    darner_pack::Card { nvidia: maker == 0x10de, amd, rdna2: amd && darner_pack::is_rdna2(number), lanes: if known { waves.WaveLaneCountMax } else { 32 } }
}

fn read(said: &str) -> Option<Result<String>> {
    said.lines().find_map(|line| {
        let can = line.strip_prefix(CAN).map(|card| Ok(card.trim().to_owned()));
        can.or_else(|| line.strip_prefix(CANNOT).map(|why| Err(anyhow::anyhow!("{}", why.trim()))))
    })
}

/// Takes Windows' own `winmm.dll` before anybody asks for one by its name. A driver does while it is asked here, and lets go of it again: another
/// program's beside `darner.exe` (an unlocker of frame generation) would be taken for it, and go while a thread of its own still runs in it. This
/// process has no use for that one; the game's gets it as before.
fn windows_own_winmm() {
    use windows_sys::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    let name: Vec<u16> = "winmm.dll".encode_utf16().chain([0]).collect();
    // SAFETY: a name that ends in nought; one of Windows' own libraries, which stays until the process ends.
    unsafe { LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
}

/// The answer, as the line [`ask`] reads.
pub(super) fn look() -> String {
    let asked = std::env::var("DARNER_CVV").is_ok_and(|v| v == "1");
    look_with_cvv(asked)
}

fn look_with_cvv(asked: bool) -> String {
    windows_own_winmm();
    match find_with_cvv(asked) {
        Ok(card) => format!("{CAN}{card}"),
        Err(why) => format!("{CANNOT}{why}"),
    }
}

#[derive(Clone, Copy, Default)]
struct Can {
    model: i32,
    binding: i32,
    tiles: i32,
    mesh: i32,
    rays: i32,
    barriers: bool,
    in_place: bool,
}

impl Can {
    fn of(device: &ID3D12Device) -> Can {
        /// Noughts where the device does not know the group.
        ///
        /// # Safety
        /// `T` is the structure for `group`.
        unsafe fn asked<T: Default>(device: &ID3D12Device, group: D3D12_FEATURE, mut said: T) -> T {
            // SAFETY: the caller's: a structure of the size the query writes.
            let known = unsafe { device.CheckFeatureSupport(group, (&raw mut said).cast(), size_of::<T>() as u32) }.is_ok();
            if known { said } else { T::default() }
        }
        // SAFETY: plain queries, each with the structure it is for.
        unsafe {
            let model = D3D12_FEATURE_DATA_SHADER_MODEL { HighestShaderModel: D3D_SHADER_MODEL_6_6 };
            let plain = asked(device, D3D12_FEATURE_D3D12_OPTIONS, D3D12_FEATURE_DATA_D3D12_OPTIONS::default());
            Can {
                model: asked(device, D3D12_FEATURE_SHADER_MODEL, model).HighestShaderModel.0,
                binding: plain.ResourceBindingTier.0,
                tiles: plain.TiledResourcesTier.0,
                mesh: asked(device, D3D12_FEATURE_D3D12_OPTIONS7, D3D12_FEATURE_DATA_D3D12_OPTIONS7::default()).MeshShaderTier.0,
                rays: asked(device, D3D12_FEATURE_D3D12_OPTIONS5, D3D12_FEATURE_DATA_D3D12_OPTIONS5::default()).RaytracingTier.0,
                barriers: asked(device, D3D12_FEATURE_D3D12_OPTIONS12, D3D12_FEATURE_DATA_D3D12_OPTIONS12::default()).EnhancedBarriersSupported.as_bool(),
                in_place: asked(device, D3D12_FEATURE_D3D12_OPTIONS16, D3D12_FEATURE_DATA_D3D12_OPTIONS16::default()).GPUUploadHeapSupported.as_bool()
                    || darner_gpu::nvapi::gives(device),
            }
        }
    }

    fn lacks(self) -> Vec<&'static str> {
        [
            (self.model >= D3D_SHADER_MODEL_6_6.0, "shader model 6.6"),
            (self.binding >= D3D12_RESOURCE_BINDING_TIER_3.0, "resource binding tier 3"),
            (self.tiles >= D3D12_TILED_RESOURCES_TIER_2.0, "tiled resources tier 2"),
            (self.mesh >= D3D12_MESH_SHADER_TIER_1.0, "mesh shaders"),
            (self.rays >= D3D12_RAYTRACING_TIER_1_1.0, "ray tracing 1.1"),
            (self.barriers, "enhanced barriers"),
            (self.in_place, IN_PLACE),
        ]
        .into_iter()
        .filter_map(|(can, what)| (!can).then_some(what))
        .collect()
    }
}

/// What else could be tried for a card that lacks only what NVIDIA's driver may have.
/// `asked`: that driver was asked already and has none, which it also says with Resizable BAR on (on PCs with Windows 10).
fn advice(lacks: &[&str], vendor: u32, asked: bool) -> &'static str {
    const NVIDIA: u32 = 0x10de;
    match (lacks == [IN_PLACE] && vendor == NVIDIA, asked) {
        (false, _) => "",
        (_, false) => "; if it is on, F1 > Memory > NVAPI CPU-Visible VRAM gets it from NVIDIA's driver",
        (_, true) => "; NVIDIA's driver gives none of it here either: if it is on, only Windows 11 24H2 or later has it for this PC",
    }
}

/// The first card that can do all of it, in the order the native program looks at them.
fn find_with_cvv(asked: bool) -> Result<String, String> {
    let mut refused = Vec::new();
    // SAFETY: plain creations and queries.
    unsafe {
        let factory: IDXGIFactory6 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).map_err(|e| format!("Windows lists no graphics cards: {e}"))?;
        let all = (0..).map_while(|i| factory.EnumAdapterByGpuPreference::<IDXGIAdapter1>(i, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE).ok());
        for card in all {
            let Ok(said) = card.GetDesc1() else { continue };
            if said.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            let name = String::from_utf16_lossy(&said.Description).trim_end_matches('\0').trim().to_owned();
            let mut device: Option<ID3D12Device> = None;
            let made = D3D12CreateDevice(&card, D3D_FEATURE_LEVEL_12_0, &mut device);
            let Some(device) = made.ok().and(device) else {
                refused.push(format!("{name} makes no Direct3D 12 device"));
                continue;
            };
            let lacks = Can::of(&device).lacks();
            if lacks.is_empty() {
                let driver = card.CheckInterfaceSupport(&IDXGIDevice::IID).unwrap_or(0) as u64;
                let version: Vec<_> = (0..4).rev().map(|i| (driver >> (16 * i) & 0xffff).to_string()).collect();
                return Ok(format!("{name}, driver {}{KIND}{}", version.join("."), kind_of(said.VendorId, said.DeviceId, &device)));
            }
            refused.push(format!("{name} lacks {}{}", lacks.join(", "), advice(&lacks, said.VendorId, asked)));
        }
    }
    Err(if refused.is_empty() { "this PC has no graphics card".into() } else { refused.join("; ") })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_is_told_all_it_lacks() {
        assert_eq!(Can::default().lacks().len(), 7);
        let enough = Can { model: 0x66, binding: 3, tiles: 2, mesh: 10, rays: 11, barriers: true, in_place: true };
        assert!(enough.lacks().is_empty());
        assert_eq!(Can { rays: 10, ..enough }.lacks(), ["ray tracing 1.1"]);
        assert_eq!(Can { model: 0x65, in_place: false, ..enough }.lacks().len(), 2);
    }

    #[test]
    fn only_a_card_of_nvidias_that_lacks_nothing_else_is_told_of_its_driver() {
        assert!(advice(&[IN_PLACE], 0x10de, false).contains("F1 > Memory"));
        assert!(advice(&[IN_PLACE], 0x10de, true).contains("Windows 11 24H2"));
        for asked in [false, true] {
            let said = |lacks: &[&str], vendor| advice(lacks, vendor, asked);
            assert_eq!([said(&[IN_PLACE], 0x1002), said(&["mesh shaders", IN_PLACE], 0x10de), said(&["mesh shaders"], 0x10de)], [""; 3]);
        }
    }

    #[test]
    fn the_answer_comes_through_among_other_lines() {
        assert_eq!(read("D3D12 runtime: x\ncard: Card 1, driver 32.0\r\n").unwrap().unwrap(), "Card 1, driver 32.0");
        assert_eq!(read("no card: Card 1 lacks mesh shaders\n").unwrap().unwrap_err().to_string(), "Card 1 lacks mesh shaders");
        assert!(read("").is_none());
        assert_eq!((kind("Card 1, driver 32.0, programs for amd-64-rdna2"), kind("Card 1")), ("amd-64-rdna2", ""));
        // (Whatever this PC has: an answer, not a crash.)
        assert!(read(&look()).is_some());
    }

    #[test]
    fn card_cache_hits_on_matching_key_and_invalidates_on_driver_or_runtime_change() {
        let at = super::super::tests::Scratch::new("card-cache");
        let stamp = at.0.join("card.stamp");
        let k1 = card_cache_key(false, "1002:73a5:0:c0:0:1:00200000523588ba;", Some((3_000_000, 42)), Some((50_000_000, 99)));
        let k_driver = card_cache_key(false, "1002:73a5:0:c0:0:1:00200000523588bb;", Some((3_000_000, 42)), Some((50_000_000, 99)));
        let k_cvv = card_cache_key(true, "1002:73a5:0:c0:0:1:00200000523588ba;", Some((3_000_000, 42)), Some((50_000_000, 99)));
        let k_d3d = card_cache_key(false, "1002:73a5:0:c0:0:1:00200000523588ba;", Some((3_000_001, 42)), Some((50_000_000, 99)));
        std::fs::write(&stamp, format!("{k1}\nAMD Radeon RX 6950 XT, driver 32.0, programs for amd-64-rdna2\n")).unwrap();
        assert_eq!(read_cached_card(&stamp, &k1).as_deref(), Some("AMD Radeon RX 6950 XT, driver 32.0, programs for amd-64-rdna2"));
        assert_eq!(read_cached_card(&stamp, &k_driver), None);
        assert_eq!(read_cached_card(&stamp, &k_cvv), None);
        assert_eq!(read_cached_card(&stamp, &k_d3d), None);
    }

    #[test]
    fn warm_cache_from_helper_caches_valid_card_and_skips_errors_and_resolves_d3d12() {
        let at = super::super::tests::Scratch::new("card-helper-warm");
        let (folder, beside, stamps) = (at.0.join("native"), at.0.join("beside"), at.0.join("stamps"));
        std::fs::create_dir_all(beside.join("D3D12")).unwrap();
        let beside_dll = beside.join("D3D12/D3D12Core.dll");
        std::fs::write(&beside_dll, b"beside").unwrap();
        assert_eq!(resolve_d3d12_core(&folder, &beside), beside_dll);
        std::fs::create_dir_all(folder.join("D3D12")).unwrap();
        let native_dll = folder.join("D3D12/D3D12Core.dll");
        std::fs::write(&native_dll, b"native").unwrap();
        assert_eq!(resolve_d3d12_core(&folder, &beside), native_dll);

        // Error answer never pollutes card.stamp.
        warm_cache_from_helper(false, &native_dll, &stamps, "no card: lacks ReBAR\n");
        assert!(!stamps.join("card.stamp").exists());

        // Valid answer writes card.stamp matching current_cache_key.
        warm_cache_from_helper(false, &native_dll, &stamps, "card: Test GPU, driver 1.0, programs for amd-64-rdna2\n");
        if let Some(key) = current_cache_key(false, &native_dll) {
            assert_eq!(read_cached_card(&stamps.join("card.stamp"), &key).as_deref(), Some("Test GPU, driver 1.0, programs for amd-64-rdna2"));
        }
    }
}
