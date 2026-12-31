//! What the library gets for what the engine says: a library of our own keeps it.
use std::sync::Mutex;

use super::super::generate::plain;
use super::super::passes::{Is, texture, turn};
use super::super::testgpu::{Gpu, committed};
use super::generated::old;
use super::*;

/// The kinds of a chain, the version in it, the device, and any override version ID; a picture.
static MADE: Mutex<(Vec<u64>, u32, usize, Option<u64>)> = Mutex::new((Vec::new(), 0, 0, None));
static PICTURE: Mutex<Vec<(usize, u32, u32)>> = Mutex::new(Vec::new());
static DISPATCH_RESETS: Mutex<Vec<u8>> = Mutex::new(Vec::new());
static FAIL_NEXT_DISPATCH: AtomicBool = AtomicBool::new(false);
static GONE: AtomicU64 = AtomicU64::new(0);
static MOCK_LOCK: Mutex<()> = Mutex::new(());

unsafe extern "C" fn create(to: *mut *mut c_void, desc: *mut Header, _: *const c_void) -> u32 {
    let (mut kinds, mut version, mut device, mut override_id, mut next) = (Vec::new(), 0, 0, None, desc);
    while !next.is_null() {
        // SAFETY: the chain under test.
        unsafe {
            kinds.push((*next).kind);
            match (*next).kind {
                VERSION => version = (*next.cast::<Version>()).version,
                BACKEND => device = (*next.cast::<Backend>()).device as usize,
                OVERRIDE_VERSION => override_id = Some((*next.cast::<OverrideVersion>()).version_id),
                _ => assert!((*next.cast::<Create>()).message.is_some()),
            }
            next = (*next).next;
        }
    }
    *MADE.lock().unwrap() = (kinds, version, device, override_id);
    // SAFETY: the place for the answer.
    unsafe { to.write(0x77 as *mut c_void) };
    0
}

unsafe extern "C" fn destroy(context: *mut *mut c_void, _: *const c_void) -> u32 {
    // SAFETY: what was given out above.
    GONE.fetch_add(unsafe { *context } as u64, Relaxed);
    0
}

unsafe extern "C" fn query(ctx: *mut *mut c_void, desc: *mut Header) -> u32 {
    // SAFETY: a question under test.
    unsafe {
        assert!((*desc).next.is_null());
        match (*desc).kind {
            VERSIONS => {
                let ask = &mut *desc.cast::<Versions>();
                if ask.ids.is_null() {
                    *ask.count = 2;
                } else {
                    *ask.count = 2;
                    *ask.ids.add(0) = 0x4001_0002;
                    *ask.ids.add(1) = 0x3001_0006;
                    *ask.names.add(0) = c"4.1.2".as_ptr();
                    *ask.names.add(1) = c"3.1.6".as_ptr();
                }
                0
            }
            0x1_0004 => {
                let ans = if ctx.is_null() {
                    let packed = desc.cast::<u64>().add(2).read();
                    let render = (packed & 0xFFFF_FFFF) as u32;
                    let output = (packed >> 32) as u32;
                    ((8 * u64::from(output).pow(2)) / u64::from(render.max(1)).pow(2)).max(1) as i32
                } else {
                    18
                };
                desc.cast::<u64>().add(3).cast::<*mut i32>().read().write(ans);
                0
            }
            _ => 2,
        }
    }
}

unsafe extern "C" fn dispatch(_: *mut *mut c_void, desc: *const Header) -> u32 {
    // SAFETY: the picture under test.
    let picture = unsafe { &*desc.cast::<Picture>() };
    assert!(picture.header.next.is_null() && !picture.list.is_null());
    assert_eq!((picture.render, picture.output, picture.sharpen, picture.sharpness), ([64, 32], [128, 64], 1, 0.5));
    *PICTURE.lock().unwrap() = picture.textures.iter().map(|t| (t.resource as usize, t.format, t.state)).collect();
    DISPATCH_RESETS.lock().unwrap().push(picture.reset);
    if FAIL_NEXT_DISPATCH.swap(false, Relaxed) { 7 } else { 0 }
}

unsafe extern "C" fn configure(_: *mut *mut c_void, _: *const Header) -> u32 {
    unreachable!("nothing is configured for an upscaler")
}

#[test]
fn the_engine_s_calls_go_on_with_our_device_list_and_textures() {
    let _mock = MOCK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    GONE.store(0, Relaxed);
    let Some(gpu) = Gpu::get() else { return };
    assert!(FSR.set(Library { create, destroy, query, dispatch, configure }).is_ok());
    // (The console's device is of a kind nobody here knows, and there is a version behind it.)
    let mut version = Version { header: alone(VERSION), version: 0x40_1000 };
    let mut console = Backend { header: Header { kind: 0x99, next: &mut version.header }, device: std::ptr::null_mut() };
    let desc = Create { header: Header { kind: CREATE, next: &mut console.header }, flags: 1, most: [64, 32], output: [128, 64], message: None };
    // SAFETY: a description as the engine's.
    let mut context = unsafe { Context::new(&gpu.device, (&raw const desc).cast()) }.unwrap();
    assert_eq!(*MADE.lock().unwrap(), (vec![CREATE, BACKEND, VERSION], 0x40_1000, gpu.device.as_raw() as usize, None));

    let mut count = 0i32;
    let ask = [0x1_0004u64, 0x1234, 64 | 128 << 32, &raw mut count as u64];
    // SAFETY: a question with a place for the answer; the chain in it is nobody's.
    assert_eq!((unsafe { context.query(ask.as_ptr().cast()) }, count), (Some(0), 18));

    let [color, out] = [[64, 32], [128, 64]].map(|size| texture(&gpu.device, size, DXGI_FORMAT_R16G16B16A16_FLOAT).unwrap());
    // SAFETY: a structure of plain numbers.
    let mut picture: Picture = unsafe { std::mem::zeroed() };
    (picture.header.kind, picture.render, picture.output) = (0x1_0001, [64, 32], [128, 64]);
    picture.textures[3].resource = 0x5555 as *mut c_void;
    DISPATCH_RESETS.lock().unwrap().clear();
    gpu.run(|list| {
        // SAFETY: a description as the engine's, an open list (pure CPU mock dispatch).
        unsafe { context.record(list, (&raw const picture).cast(), [Some(&color), None, None, None, None, None, Some(&out)], 0.5) }.unwrap();
        // A failed dispatch sets `missed`, forcing `reset = 1` on the next dispatch, then clearing it.
        FAIL_NEXT_DISPATCH.store(true, Relaxed);
        assert!(unsafe { context.record(list, (&raw const picture).cast(), [Some(&color), None, None, None, None, None, Some(&out)], 0.5) }.is_err());
        unsafe { context.record(list, (&raw const picture).cast(), [Some(&color), None, None, None, None, None, Some(&out)], 0.5) }.unwrap();
        unsafe { context.record(list, (&raw const picture).cast(), [Some(&color), None, None, None, None, None, Some(&out)], 0.5) }.unwrap();
    });
    // Frame 0 of a fresh context always forces `reset = 1`; frame 1 fails with `0`; frame 2 recovers with `1`; frame 3 runs steady with `0`.
    assert_eq!(*DISPATCH_RESETS.lock().unwrap(), vec![1, 0, 1, 0]);
    let mut want = vec![(0, 0, 0); 7];
    (want[0], want[OUT]) = ((color.as_raw() as usize, 4, READ), (out.as_raw() as usize, 4, WRITTEN));
    assert_eq!(*PICTURE.lock().unwrap(), want);
    drop(context);
    assert_eq!(GONE.load(Relaxed), 0x77);
}

#[test]
fn version_override_resolves_names_prefixes_ids_and_chains_override_desc() {
    assert_eq!(requested_version(None), None);
    assert_eq!(requested_version(Some("")), None);
    assert_eq!(requested_version(Some("  auto ")), None);
    assert_eq!(requested_version(Some("DEFAULT")), None);
    assert_eq!(requested_version(Some(" 3.1.6 ")), Some("3.1.6".to_owned()));
    assert_eq!(requested_version(Some("fsr3.1.6")), Some("3.1.6".to_owned()));
    assert_eq!(requested_version(Some("FSR 4")), Some("4".to_owned()));
    assert_eq!(requested_version(Some("fsr-auto")), None);

    let available = vec![(0x4001_0002, "4.1.2".to_owned()), (0x3001_0006, "3.1.6".to_owned()), (0x2003_0004, "2.3.4".to_owned())];
    assert_eq!(resolve_version("3.1.6", &available), Some((0x3001_0006, "3.1.6")));
    assert_eq!(resolve_version("3.1", &available), Some((0x3001_0006, "3.1.6")));
    assert_eq!(resolve_version("4", &available), Some((0x4001_0002, "4.1.2")));
    assert_eq!(resolve_version("0x30010006", &available), Some((0x3001_0006, "3.1.6")));
    assert_eq!(resolve_version("9.9.9", &available), None);

    let _mock = MOCK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(gpu) = Gpu::get() else { return };
    let library: &'static Library = Box::leak(Box::new(Library { create, destroy, query, dispatch, configure }));
    let mut version = Version { header: alone(VERSION), version: 0x40_1000 };
    let desc = Create { header: Header { kind: CREATE, next: &mut version.header }, flags: 1, most: [64, 32], output: [128, 64], message: None };
    // SAFETY: a description as the engine's.
    let context = unsafe { Context::of_version(library, &gpu.device, (&raw const desc).cast(), Some("3.1.6")) }.unwrap();
    assert_eq!(*MADE.lock().unwrap(), (vec![CREATE, BACKEND, VERSION, OVERRIDE_VERSION], 0x40_1000, gpu.device.as_raw() as usize, Some(0x3001_0006)));
    drop(context);
}

#[test]
fn the_player_s_upscaler_takes_the_place_of_amd_s_in_a_copy() {
    let root = std::env::temp_dir().join(format!("hustler-fsr-own-{}", std::process::id()));
    let (home, amd) = (root.join("home"), root.join("fsr"));
    std::fs::create_dir_all(&amd).unwrap();
    std::fs::write(amd.join(LIBRARY), "loader").unwrap();
    std::fs::write(amd.join(UPSCALER), "amd's").unwrap();
    assert!(with_own(&home, &amd).unwrap_err().contains("is not there"));
    std::fs::create_dir_all(home.join("fsr4-int8")).unwrap();
    // (Of the same length: it is the bytes that count.)
    for theirs in ["own 1", "own 2"] {
        std::fs::write(home.join("fsr4-int8").join(UPSCALER), theirs).unwrap();
        let made = with_own(&home, &amd).unwrap();
        assert_eq!([LIBRARY, UPSCALER].map(|n| std::fs::read_to_string(made.join(n)).unwrap()), ["loader", theirs]);
    }
    assert_eq!(std::fs::read_to_string(amd.join(UPSCALER)).unwrap(), "amd's");
    // From another folder of AMD's: nothing of the first one's stays. And from the copy itself, which stays as it is.
    let (other, made) = (root.join("other"), home.join("amd-fidelityfx-int8"));
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join(LIBRARY), "another").unwrap();
    std::fs::write(amd.join("amd_fidelityfx_more_dx12.dll"), "more").unwrap();
    with_own(&home, &amd).unwrap();
    assert!(made.join("amd_fidelityfx_more_dx12.dll").is_file());
    for from in [&other, &made] {
        assert_eq!(with_own(&home, from).unwrap(), made);
        assert_eq!([LIBRARY, UPSCALER].map(|n| std::fs::read_to_string(made.join(n)).unwrap()), ["another", "own 2"]);
        assert!(!made.join("amd_fidelityfx_more_dx12.dll").exists());
    }
    std::fs::remove_dir_all(&root).unwrap();
}

/// AMD's own library, where `DARNER_FSR_PATH` names a folder with it: a light square is as sharp and where it was in the larger picture. With
/// `HUSTLER_D3D_DEBUG=1` Direct3D's debug layer looks on.
#[test]
fn the_library_makes_a_picture_larger() {
    let Some(folder) = std::env::var_os("DARNER_FSR_PATH").map(PathBuf::from).filter(|f| [LIBRARY, UPSCALER].iter().all(|n| f.join(n).is_file())) else { return };
    let Some(gpu) = Gpu::get() else { return };
    let library: &'static Library = Box::leak(Box::new(load(&folder).unwrap().0));
    const SMALL: [u32; 2] = [640, 360];
    const LARGE: [u32; 2] = [1280, 720];
    let format = DXGI_FORMAT_R16G16B16A16_FLOAT;
    let texture = |size, format, flags| generate::texture(&gpu.device, &plain(size, format, flags)).unwrap();
    let buffer = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, u64::from(LARGE[0] * 8 * LARGE[1]), D3D12_RESOURCE_FLAG_NONE);
    let filled = |t: &ID3D12Resource, size: [u32; 2], pitch: u32, format, value: &dyn Fn(u32, u32) -> Vec<u8>| {
        let rows = (0..size[1]).flat_map(|y| {
            let mut row: Vec<u8> = (0..size[0]).flat_map(|x| value(x, y)).collect();
            row.resize(pitch as usize, 0);
            row
        });
        gpu.write_buffer(&buffer, 0, &rows.collect::<Vec<u8>>());
        gpu.copy_rows(t, &buffer, format, size, pitch, true);
        // (That copy leaves it where a copy writes.)
        // SAFETY: an open list, a texture that is there.
        gpu.run(|list| unsafe { old(list, &[t], D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON) });
    };
    let color = texture(SMALL, format, D3D12_RESOURCE_FLAG_NONE);
    let depth = texture(SMALL, DXGI_FORMAT_R32_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
    let vectors = texture(SMALL, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE);
    let exposure = texture([1, 1], DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE);
    let mask = texture(SMALL, DXGI_FORMAT_R8_UNORM, D3D12_RESOURCE_FLAG_NONE);
    let out = texture(LARGE, format, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
    // (1.0 and an eighth, as half floats.)
    let inside = |x: u32, y: u32| (200..280).contains(&x) && (140..220).contains(&y);
    filled(&color, SMALL, SMALL[0] * 8, format, &|x, y| [if inside(x, y) { 0x3C00u16 } else { 0x3000 }; 3].into_iter().chain([0x3C00]).flat_map(u16::to_le_bytes).collect());
    filled(&depth, SMALL, SMALL[0] * 4, DXGI_FORMAT_R32_FLOAT, &|x, y| if inside(x, y) { 0.05f32 } else { 0.001 }.to_le_bytes().to_vec());
    filled(&vectors, SMALL, SMALL[0] * 4, DXGI_FORMAT_R16G16_FLOAT, &|_, _| vec![0; 4]);
    filled(&exposure, [1, 1], 256, DXGI_FORMAT_R32_FLOAT, &|_, _| 1f32.to_le_bytes().to_vec());
    filled(&mask, SMALL, SMALL[0], DXGI_FORMAT_R8_UNORM, &|_, _| vec![0]);

    let mut version = Version { header: alone(VERSION), version: 4 << 22 | 2 };
    // (Bright pictures, and depth that is greatest near by.)
    let desc = Create { header: Header { kind: CREATE, next: &mut version.header }, flags: 1 | 1 << 3, most: SMALL, output: LARGE, message: None };
    // SAFETY: a description as the engine's.
    let mut context = unsafe { Context::of(library, &gpu.device, (&raw const desc).cast()) }.unwrap();
    // SAFETY: a structure of plain numbers.
    let mut picture: Picture = unsafe { std::mem::zeroed() };
    (picture.header.kind, picture.render, picture.output) = (0x1_0001, SMALL, LARGE);
    (picture.vectors, picture.milliseconds, picture.pre_exposure) = ([1.0, 1.0], 20.0, 1.0);
    (picture.planes, picture.fov, picture.meters) = ([f32::MAX, 0.1], 1.0, 1.0);
    for n in 0..8 {
        picture.reset = u8::from(n == 0);
        gpu.run(|list| {
            // (One mask for both.)
            let textures = [Some(&color), Some(&depth), Some(&vectors), Some(&exposure), Some(&mask), Some(&mask), Some(&out)];
            // (As `dlss.rs` does it around the engine's call.)
            let reads = [&color, &depth, &vectors, &exposure, &mask];
            turn(list, &out, Is::Home, Is::Written);
            reads.iter().for_each(|t| turn(list, t, Is::Home, Is::Read));
            // SAFETY: a description as the engine's, an open list; the textures live until it has run.
            unsafe { context.record(list, (&raw const picture).cast(), textures, 0.0) }.unwrap();
            reads.iter().for_each(|t| turn(list, t, Is::Read, Is::Home));
            turn(list, &out, Is::Written, Is::Home);
        });
    }
    gpu.copy_rows(&out, &buffer, format, LARGE, LARGE[0] * 8, false);
    let row = gpu.read_buffer(&buffer, u64::from(LARGE[0] * 8 * 360), u64::from(LARGE[0] * 8));
    let light: Vec<usize> = row.chunks_exact(8).enumerate().filter(|(_, t)| u16::from_le_bytes([t[0], t[1]]) > 0x3800).map(|(x, _)| x).collect();
    let (from, to) = (light[0], light[light.len() - 1]);
    println!("the square lies from {from} to {to}");
    assert!(from.abs_diff(400) <= 3 && to.abs_diff(559) <= 3 && light.len() == to - from + 1, "{from} to {to}, not 400 to 559");
    drop(context);
    if std::env::var("HUSTLER_D3D_DEBUG").is_ok_and(|v| v == "1") {
        assert!(gpu.device.cast::<ID3D12InfoQueue>().is_ok(), "the debug layer is not there to complain");
    }
    let complaints = gpu.complaints();
    assert!(complaints.is_empty(), "{}", complaints.join(" | "));
}

/// Live AMD FidelityFX check with the engine's real `DXGI_FORMAT_R32G8X24_TYPELESS` (`19`) depth format
/// and `DARNER_FSR_VERSION` (`FFX_API_DESC_TYPE_OVERRIDE_VERSION = 0x5`) switching between `3.1.6` and default (`4.1.2`).
#[test]
fn the_library_supports_version_override_and_r32g8x24_typeless_depth() {
    let Some(folder) = std::env::var_os("DARNER_FSR_PATH").map(PathBuf::from).filter(|f| [LIBRARY, UPSCALER].iter().all(|n| f.join(n).is_file())) else { return };
    let Some(gpu) = Gpu::get() else { return };
    let library: &'static Library = Box::leak(Box::new(load(&folder).unwrap().0));
    let avail = versions(library, &gpu.device, CREATE);
    println!("available upscalers: {avail:?}");
    assert!(!avail.is_empty());

    const SMALL: [u32; 2] = [640, 360];
    const LARGE: [u32; 2] = [1280, 720];
    let format = DXGI_FORMAT_R16G16B16A16_FLOAT;
    let make_tex = |size, format, flags| generate::texture(&gpu.device, &plain(size, format, flags)).unwrap();
    let buffer = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, u64::from(LARGE[0] * 8 * LARGE[1]), D3D12_RESOURCE_FLAG_NONE);
    let filled = |t: &ID3D12Resource, size: [u32; 2], pitch: u32, format, value: &dyn Fn(u32, u32) -> Vec<u8>| {
        let rows = (0..size[1]).flat_map(|y| {
            let mut row: Vec<u8> = (0..size[0]).flat_map(|x| value(x, y)).collect();
            row.resize(pitch as usize, 0);
            row
        });
        gpu.write_buffer(&buffer, 0, &rows.collect::<Vec<u8>>());
        gpu.copy_rows(t, &buffer, format, size, pitch, true);
        // SAFETY: an open list, a texture that is there.
        gpu.run(|list| unsafe { old(list, &[t], D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON) });
    };
    let color = make_tex(SMALL, format, D3D12_RESOURCE_FLAG_NONE);
    let depth = make_tex(SMALL, DXGI_FORMAT_R32G8X24_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
    let described_depth = describe(&depth, READ);
    assert_eq!(described_depth.format, 28);
    assert_eq!(described_depth.usage, 1 << 2 | 1 << 5);
    let plain_r32_typeless = make_tex([16, 16], DXGI_FORMAT_R32_TYPELESS, D3D12_RESOURCE_FLAG_NONE);
    assert_eq!(describe(&plain_r32_typeless, READ).usage, 0);
    let ds_r32_typeless = make_tex([16, 16], DXGI_FORMAT_R32_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
    assert_eq!(describe(&ds_r32_typeless, READ).usage, 1 << 2);
    let vectors = make_tex(SMALL, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE);
    let exposure = make_tex([1, 1], DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE);
    let mask = make_tex(SMALL, DXGI_FORMAT_R8_UNORM, D3D12_RESOURCE_FLAG_NONE);
    let out = make_tex(LARGE, format, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);

    let inside = |x: u32, y: u32| (200..280).contains(&x) && (140..220).contains(&y);
    filled(&color, SMALL, SMALL[0] * 8, format, &|x, y| [if inside(x, y) { 0x3C00u16 } else { 0x3000 }; 3].into_iter().chain([0x3C00]).flat_map(u16::to_le_bytes).collect());
    filled(&vectors, SMALL, SMALL[0] * 4, DXGI_FORMAT_R16G16_FLOAT, &|_, _| vec![0; 4]);
    filled(&exposure, [1, 1], 256, DXGI_FORMAT_R32_FLOAT, &|_, _| 1f32.to_le_bytes().to_vec());
    filled(&mask, SMALL, SMALL[0], DXGI_FORMAT_R8_UNORM, &|_, _| vec![0]);

    // Populate plane 0 of `DXGI_FORMAT_R32G8X24_TYPELESS` (`ALLOW_DEPTH_STENCIL`) cleanly without mismatched DSV clear warnings.
    filled(&depth, SMALL, SMALL[0] * 4, DXGI_FORMAT_R32_FLOAT, &|x, y| (if inside(x, y) { 0.05f32 } else { 0.001f32 }).to_le_bytes().to_vec());

    // Test both default (newest, e.g. 4.1.2) and explicit `3.1.6` override if present.
    let mut targets: Vec<Option<&str>> = vec![None];
    if avail.iter().any(|(_, n)| n == "3.1.6") {
        targets.push(Some("3.1.6"));
    }
    for want in targets {
        let mut version = Version { header: alone(VERSION), version: 4 << 22 | 2 };
        let desc = Create { header: Header { kind: CREATE, next: &mut version.header }, flags: 1 | 1 << 3, most: SMALL, output: LARGE, message: None };
        // SAFETY: a description as the engine's.
        let mut context = unsafe { Context::of_version(library, &gpu.device, (&raw const desc).cast(), want) }.unwrap();
        println!("want={want:?} -> provider={}", context.provider);
        if let Some(expected) = want {
            assert_eq!(context.provider, expected);
        }
        // SAFETY: plain zeroed POD struct.
        let mut picture: Picture = unsafe { std::mem::zeroed() };
        (picture.header.kind, picture.render, picture.output) = (0x1_0001, SMALL, LARGE);
        (picture.vectors, picture.milliseconds, picture.pre_exposure) = ([1.0, 1.0], 20.0, 1.0);
        (picture.planes, picture.fov, picture.meters) = ([f32::MAX, 0.1], 1.0, 1.0);
        for n in 0..4 {
            picture.reset = u8::from(n == 0);
            gpu.run(|list| {
                let textures = [Some(&color), Some(&depth), Some(&vectors), Some(&exposure), Some(&mask), Some(&mask), Some(&out)];
                let reads = [&color, &depth, &vectors, &exposure, &mask];
                turn(list, &out, Is::Home, Is::Written);
                reads.iter().for_each(|t| turn(list, t, Is::Home, Is::Read));
                // SAFETY: a description as the engine's, an open list.
                unsafe { context.record(list, (&raw const picture).cast(), textures, 0.2) }.unwrap();
                reads.iter().for_each(|t| turn(list, t, Is::Read, Is::Home));
                turn(list, &out, Is::Written, Is::Home);
            });
        }
        gpu.copy_rows(&out, &buffer, format, LARGE, LARGE[0] * 8, false);
        let row = gpu.read_buffer(&buffer, u64::from(LARGE[0] * 8 * 360), u64::from(LARGE[0] * 8));
        let light: Vec<usize> = row.chunks_exact(8).enumerate().filter(|(_, t)| u16::from_le_bytes([t[0], t[1]]) > 0x3800).map(|(x, _)| x).collect();
        let (from, to) = (light[0], light[light.len() - 1]);
        println!("R32G8X24_TYPELESS want={want:?} ({}) square: {from}..{to}", context.provider);
        assert!(from.abs_diff(400) <= 3 && to.abs_diff(559) <= 3 && light.len() == to - from + 1, "{from} to {to}");
        drop(context);
    }
    let complaints = gpu.complaints();
    assert!(complaints.is_empty(), "D3D12 debug complaints on R32G8X24_TYPELESS: {}", complaints.join(" | "));
}

#[test]
fn clean_color_flag_and_format_rules() {
    assert!(parse_clean_color_flag(None));
    assert!(parse_clean_color_flag(Some("")));
    assert!(parse_clean_color_flag(Some("1")));
    assert!(parse_clean_color_flag(Some("on")));
    assert!(!parse_clean_color_flag(Some("0")));
    assert!(!parse_clean_color_flag(Some(" off ")));
    assert!(!parse_clean_color_flag(Some("FALSE")));

    assert!(is_float_color_format(DXGI_FORMAT_R16G16B16A16_FLOAT));
    assert!(is_float_color_format(DXGI_FORMAT_R16G16B16A16_TYPELESS));
    assert!(is_float_color_format(DXGI_FORMAT_R11G11B10_FLOAT));
    assert!(is_float_color_format(DXGI_FORMAT_R32G32B32A32_FLOAT));
    assert!(!is_float_color_format(DXGI_FORMAT_R8G8B8A8_UNORM));
    assert!(!is_float_color_format(DXGI_FORMAT_R10G10B10A2_UNORM));
}

/// Live RX 6950 XT proof: `fsr::clean_color` scrubs NaN, +Inf, -Inf, and negative HDR channels to exact `0.0`
/// while preserving valid FP16 pixels bit-for-bit, and feeds clean finite output through AMD FSR `4.1.2` and `3.1.6`.
#[test]
fn clean_color_scrubs_nan_inf_and_negative_pixels_before_fsr() {
    let Some(gpu) = Gpu::get() else { return };
    const SMALL: [u32; 2] = [640, 360];
    const LARGE: [u32; 2] = [1280, 720];
    let format = DXGI_FORMAT_R16G16B16A16_FLOAT;
    let make_tex = |size, format, flags| generate::texture(&gpu.device, &plain(size, format, flags)).unwrap();
    let buffer = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, u64::from(LARGE[0] * 8 * LARGE[1]), D3D12_RESOURCE_FLAG_NONE);
    let filled = |t: &ID3D12Resource, size: [u32; 2], pitch: u32, format, value: &dyn Fn(u32, u32) -> Vec<u8>| {
        let rows = (0..size[1]).flat_map(|y| {
            let mut row: Vec<u8> = (0..size[0]).flat_map(|x| value(x, y)).collect();
            row.resize(pitch as usize, 0);
            row
        });
        gpu.write_buffer(&buffer, 0, &rows.collect::<Vec<u8>>());
        gpu.copy_rows(t, &buffer, format, size, pitch, true);
        // SAFETY: an open list, a texture that is there.
        gpu.run(|list| unsafe { old(list, &[t], D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON) });
    };
    let color = make_tex(SMALL, format, D3D12_RESOURCE_FLAG_NONE);
    let inside = |x: u32, y: u32| (200..280).contains(&x) && (140..220).contains(&y);
    // Inject poisoned FP16 pixels along y=180: NaN (0x7E00), +Inf (0x7C00), -Inf (0xFC00), -5.0 (0xC500), 65504.0 (0x7BFF).
    filled(&color, SMALL, SMALL[0] * 8, format, &|x, y| {
        let rgba: [u16; 4] = if y == 180 {
            match x {
                100 => [0x7E00, 0x7E00, 0x7E00, 0x3C00], // NaN
                101 => [0x7C00, 0xFC00, 0xC500, 0x3C00], // +Inf, -Inf, -5.0
                102 => [0xC500, 0xC500, 0xC500, 0xC500], // all -5.0
                103 => [0x7BFF, 0x3C00, 0x3000, 0x3C00], // 65504.0 (clamped <= 65000.0)
                240 => [0x7E00, 0xFC00, 0xC500, 0x3C00], // NaN/-Inf/-5.0 inside bright square
                _ if inside(x, y) => [0x3C00, 0x3C00, 0x3C00, 0x3C00],
                _ => [0x3000, 0x3000, 0x3000, 0x3C00],
            }
        } else if inside(x, y) {
            [0x3C00, 0x3C00, 0x3C00, 0x3C00]
        } else {
            [0x3000, 0x3000, 0x3000, 0x3C00]
        };
        rgba.into_iter().flat_map(u16::to_le_bytes).collect()
    });

    // Disabled flag must return `None` without recording.
    let mut skipped = Some(color.clone());
    gpu.run(|list| {
        skipped = clean_color_with(&gpu.device, list, &color, SMALL, false);
    });
    assert!(skipped.is_none());

    // Enabled sanitizer scrubs every NaN/Inf/negative channel to 0.0 and preserves valid channels bit-for-bit.
    let mut cleaned = None;
    gpu.run(|list| {
        turn(list, &color, Is::Home, Is::Read);
        cleaned = clean_color_with(&gpu.device, list, &color, SMALL, true);
        if let Some(c) = &cleaned {
            turn(list, c, Is::Read, Is::Home);
        }
        turn(list, &color, Is::Read, Is::Home);
    });
    let cleaned = cleaned.expect("clean_color must produce sanitized HDR target");
    gpu.copy_rows(&cleaned, &buffer, format, SMALL, SMALL[0] * 8, false);
    let row = gpu.read_buffer(&buffer, u64::from(SMALL[0] * 8 * 180), u64::from(SMALL[0] * 8));
    let px = |x: usize| -> [u16; 4] {
        let base = x * 8;
        [0, 2, 4, 6].map(|o| u16::from_le_bytes([row[base + o], row[base + o + 1]]))
    };
    assert_eq!(px(100), [0x0000, 0x0000, 0x0000, 0x3C00], "NaN must scrub to 0.0");
    assert_eq!(px(101), [0x0000, 0x0000, 0x0000, 0x3C00], "+Inf/-Inf/-5.0 must scrub to 0.0");
    assert_eq!(px(102), [0x0000, 0x0000, 0x0000, 0x0000], "negative RGBA must scrub to 0.0");
    assert_eq!(px(240), [0x0000, 0x0000, 0x0000, 0x3C00], "in-square poison must scrub to 0.0");
    assert_eq!(px(50), [0x3000, 0x3000, 0x3000, 0x3C00], "clean background preserved bit-for-bit");
    assert_eq!(px(220), [0x3C00, 0x3C00, 0x3C00, 0x3C00], "clean square preserved bit-for-bit");
    // 65504.0 clamped to <= 65000.0 (FP16 65000 rounds to 0x7BF0 = 65024 or 0x7BEF = 64992; must be finite and < 0x7C00).
    let clamped = px(103);
    assert!(clamped[0] < 0x7C00 && clamped[0] >= 0x7BE0, "65504.0 must stay finite & clamped: {:#06x}", clamped[0]);
    assert_eq!(clamped[1..], [0x3C00, 0x3000, 0x3C00]);

    // End-to-end live AMD FSR 4.1.2 + 3.1.6 verification when DARNER_FSR_PATH is present: zero NaN/Inf/neg in output!
    let Some(folder) = std::env::var_os("DARNER_FSR_PATH").map(PathBuf::from).filter(|f| [LIBRARY, UPSCALER].iter().all(|n| f.join(n).is_file())) else { return };
    let library: &'static Library = Box::leak(Box::new(load(&folder).unwrap().0));
    let avail = versions(library, &gpu.device, CREATE);
    let depth = {
        let mut r: Option<ID3D12Resource> = None;
        let d = plain(SMALL, DXGI_FORMAT_R32G8X24_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
        let clear = D3D12_CLEAR_VALUE { Format: DXGI_FORMAT_D32_FLOAT_S8X24_UINT, Anonymous: D3D12_CLEAR_VALUE_0 { DepthStencil: D3D12_DEPTH_STENCIL_VALUE { Depth: 0.05, Stencil: 0 } } };
        let dev10: ID3D12Device10 = gpu.device.cast().unwrap();
        unsafe { dev10.CreateCommittedResource3(&D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &d, D3D12_BARRIER_LAYOUT_COMMON, Some(&clear), None, None, &mut r) }.unwrap();
        r.unwrap()
    };
    let vectors = make_tex(SMALL, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE);
    let exposure = make_tex([1, 1], DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE);
    let out = make_tex(LARGE, format, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
    filled(&vectors, SMALL, SMALL[0] * 4, DXGI_FORMAT_R16G16_FLOAT, &|_, _| vec![0; 4]);
    filled(&exposure, [1, 1], 256, DXGI_FORMAT_R32_FLOAT, &|_, _| 1f32.to_le_bytes().to_vec());
    let dsv_heap: ID3D12DescriptorHeap = unsafe {
        gpu.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_DSV, NumDescriptors: 1, ..Default::default() })
    }
    .unwrap();
    let dsv = unsafe { dsv_heap.GetCPUDescriptorHandleForHeapStart() };
    let dsv_desc = D3D12_DEPTH_STENCIL_VIEW_DESC { Format: DXGI_FORMAT_D32_FLOAT_S8X24_UINT, ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2D, ..Default::default() };
    unsafe { gpu.device.CreateDepthStencilView(&depth, Some(&dsv_desc), dsv) };
    gpu.run(|list| unsafe {
        old(list, &[&depth], D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_DEPTH_WRITE);
        list.ClearDepthStencilView(dsv, D3D12_CLEAR_FLAG_DEPTH, 0.05, 0, None);
        old(list, &[&depth], D3D12_RESOURCE_STATE_DEPTH_WRITE, D3D12_RESOURCE_STATE_COMMON);
    });
    let mut targets: Vec<Option<&str>> = vec![None];
    if avail.iter().any(|(_, n)| n == "3.1.6") {
        targets.push(Some("3.1.6"));
    }
    for want in targets {
        let mut version = Version { header: alone(VERSION), version: 4 << 22 | 2 };
        let desc = Create { header: Header { kind: CREATE, next: &mut version.header }, flags: 1 | 1 << 3, most: SMALL, output: LARGE, message: None };
        let mut context = unsafe { Context::of_version(library, &gpu.device, (&raw const desc).cast(), want) }.unwrap();
        let mut picture: Picture = unsafe { std::mem::zeroed() };
        (picture.header.kind, picture.render, picture.output) = (0x1_0001, SMALL, LARGE);
        (picture.vectors, picture.milliseconds, picture.pre_exposure) = ([1.0, 1.0], 20.0, 1.0);
        (picture.planes, picture.fov, picture.meters) = ([f32::MAX, 0.1], 1.0, 1.0);
        for n in 0..4 {
            picture.reset = u8::from(n == 0);
            gpu.run(|list| {
                let reads = [&color, &depth, &vectors, &exposure];
                turn(list, &out, Is::Home, Is::Written);
                reads.iter().for_each(|t| turn(list, t, Is::Home, Is::Read));
                let c = clean_color_with(&gpu.device, list, &color, SMALL, true).expect("clean target");
                let textures = [Some(&c), Some(&depth), Some(&vectors), Some(&exposure), None, None, Some(&out)];
                unsafe { context.record(list, (&raw const picture).cast(), textures, 0.2) }.unwrap();
                turn(list, &c, Is::Read, Is::Home);
                reads.iter().for_each(|t| turn(list, t, Is::Read, Is::Home));
                turn(list, &out, Is::Written, Is::Home);
            });
        }
        gpu.copy_rows(&out, &buffer, format, LARGE, LARGE[0] * 8, false);
        let out_row = gpu.read_buffer(&buffer, u64::from(LARGE[0] * 8 * 360), u64::from(LARGE[0] * 8));
        // Zero NaN, +/-Inf, or negative values across the entire upscaled row that contained poisoned pixels!
        let bad = out_row
            .chunks_exact(8)
            .enumerate()
            .filter(|(_, px)| {
                [0, 2, 4].iter().any(|&o| {
                    let h = u16::from_le_bytes([px[o], px[o + 1]]);
                    (h & 0x7C00) == 0x7C00 || (h & 0x8000 != 0 && (h & 0x7FFF) != 0)
                })
            })
            .count();
        println!("CLEAN_COLOR FSR ({}) poisoned row bad_pixels={bad}", context.provider);
        assert_eq!(bad, 0, "FSR {} output had {bad} NaN/Inf/negative pixels after clean_color", context.provider);
        drop(context);
    }
    let complaints = gpu.complaints();
    assert!(complaints.is_empty(), "D3D12 debug complaints on clean_color: {}", complaints.join(" | "));
}

#[test]
fn reactive_flags_strength_and_freshness_rules() {
    assert!(parse_water_reactive_flag(None));
    assert!(parse_water_reactive_flag(Some("")));
    assert!(parse_water_reactive_flag(Some("1")));
    assert!(parse_water_reactive_flag(Some("on")));
    assert!(!parse_water_reactive_flag(Some("0")));
    assert!(!parse_water_reactive_flag(Some(" off ")));
    assert!(!parse_water_reactive_flag(Some("FALSE")));
    assert!(!parse_water_reactive_flag(Some("no")));

    assert_eq!(parse_reactive_strength(None), 1.0);
    assert_eq!(parse_reactive_strength(Some("0.5")), 0.5);
    assert_eq!(parse_reactive_strength(Some("2.5")), 1.5);
    assert_eq!(parse_reactive_strength(Some("-1.0")), 0.0);
    assert_eq!(parse_reactive_strength(Some("NaN")), 1.0);
    assert_eq!(parse_reactive_strength(Some("inf")), 1.0);
    assert_eq!(parse_reactive_strength(Some("invalid")), 1.0);

    let Some(gpu) = Gpu::get() else { return };
    let all = super::super::textures::Textures::new(&gpu.device).unwrap();
    let make = |object: usize, size: [u32; 2], format: u32| all.of(object, &[3, 0, 0, 0, size[0], 0, size[1], 1 | 1 << 16, format, 1, 0, 0, 5, 0]).unwrap();
    let size = [64, 32];
    let water_surf = make(0x100, size, 28);
    let water_deep = make(0x200, size, 41);
    let glass_layer = make(0x300, size, 17);
    let wrong_size = make(0x400, [32, 16], 17);
    let wrong_fmt = make(0x500, size, 28);

    let mut told = ReactiveTold {
        water: Some(WaterCapture { frame: 100, surface: Arc::downgrade(&water_surf), depth: Arc::downgrade(&water_deep), rougher: 0.12 }),
        glass: Some(GlassCapture { frame: 100, layer: Arc::downgrade(&glass_layer) }),
    };
    // Current frame and 1-frame recording overlap both validate cleanly.
    let exact = look_reactive_inputs(&told, size, 100);
    assert!(exact.water.is_some() && exact.glass.is_some() && exact.textures().count() == 3);
    let overlap = look_reactive_inputs(&told, size, 101);
    assert!(overlap.water.is_some() && overlap.glass.is_some());
    // Stale frame (> REACTIVE_FRESH = 1) auto-clears so interiors/cutscenes/NoRT never read stale depth.
    let stale = look_reactive_inputs(&told, size, 100 + REACTIVE_FRESH + 1);
    assert!(stale.water.is_none() && stale.glass.is_none());
    // Resolution change or format mismatch safely rejected.
    let resized = look_reactive_inputs(&told, [128, 64], 100);
    assert!(resized.water.is_none() && resized.glass.is_none());
    told.glass = Some(GlassCapture { frame: 100, layer: Arc::downgrade(&wrong_size) });
    assert!(look_reactive_inputs(&told, size, 100).glass.is_none());
    told.glass = Some(GlassCapture { frame: 100, layer: Arc::downgrade(&wrong_fmt) });
    assert!(look_reactive_inputs(&told, size, 100).glass.is_none());
    let complaints = gpu.complaints();
    assert!(complaints.is_empty(), "{}", complaints.join(" | "));
}

/// Live RX 6950 XT silicon proof of Wave 7A Breakthrough E (`fsr_clean_reactive.hlsl`):
/// 1. Opaque surfaces stay exact `0.0` (including finite negative ringing & flat bright sunlit patches).
/// 2. Visible water (`water_depth >= scene_depth * 0.999`) writes roughness-weighted `0.55..0.35`; occluded water stays `0.0`.
/// 3. Visible glass (`glass_depth >= scene_depth * 0.999`) writes roughness-weighted `0.60..0.30`; occluded glass stays `0.0`.
/// 4. Absent glass (`None`) uses 1×1 `R32G32_UINT` zero dummy with `0` D3D12 Debug Layer complaints.
/// 5. Isolated bright specular sparks fire (~`0.75`); NaN/Inf pixels scrub to `0.0` AND fire `>= 0.85`.
/// 6. Live AMD FSR `4.1.2` + `3.1.6` consume `(clean_color, reactive_mask)` cleanly with `0` bad pixels & `0` complaints.
#[test]
fn fused_clean_and_reactive_masks_water_glass_sparks_nans_and_feeds_fsr() {
    let Some(gpu) = Gpu::get() else { return };
    const SMALL: [u32; 2] = [640, 360];
    const LARGE: [u32; 2] = [1280, 720];
    let format = DXGI_FORMAT_R16G16B16A16_FLOAT;
    let make_tex = |size, format, flags| generate::texture(&gpu.device, &plain(size, format, flags)).unwrap();
    let buffer = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, u64::from(LARGE[0] * 8 * LARGE[1]), D3D12_RESOURCE_FLAG_NONE);
    let filled = |t: &ID3D12Resource, size: [u32; 2], pitch: u32, format, value: &dyn Fn(u32, u32) -> Vec<u8>| {
        let rows = (0..size[1]).flat_map(|y| {
            let mut row: Vec<u8> = (0..size[0]).flat_map(|x| value(x, y)).collect();
            row.resize(pitch as usize, 0);
            row
        });
        gpu.write_buffer(&buffer, 0, &rows.collect::<Vec<u8>>());
        gpu.copy_rows(t, &buffer, format, size, pitch, true);
        // SAFETY: an open list, a texture that is there.
        gpu.run(|list| unsafe { old(list, &[t], D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON) });
    };

    let color = make_tex(SMALL, format, D3D12_RESOURCE_FLAG_NONE);
    let depth = {
        let mut r: Option<ID3D12Resource> = None;
        let d = plain(SMALL, DXGI_FORMAT_R32G8X24_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
        let clear = D3D12_CLEAR_VALUE { Format: DXGI_FORMAT_D32_FLOAT_S8X24_UINT, Anonymous: D3D12_CLEAR_VALUE_0 { DepthStencil: D3D12_DEPTH_STENCIL_VALUE { Depth: 0.05, Stencil: 0 } } };
        let dev10: ID3D12Device10 = gpu.device.cast().unwrap();
        unsafe { dev10.CreateCommittedResource3(&D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &d, D3D12_BARRIER_LAYOUT_COMMON, Some(&clear), None, None, &mut r) }.unwrap();
        r.unwrap()
    };
    let water_surface = make_tex(SMALL, DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_NONE);
    let water_depth = make_tex(SMALL, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE);
    let glass_layer = make_tex(SMALL, DXGI_FORMAT_R32G32_UINT, D3D12_RESOURCE_FLAG_NONE);

    let inside = |x: u32, y: u32| (200..280).contains(&x) && (140..220).contains(&y);
    let flat_bright = |x: u32, y: u32| (380..410).contains(&x) && (170..190).contains(&y);
    filled(&color, SMALL, SMALL[0] * 8, format, &|x, y| {
        let rgba: [u16; 4] = if y == 180 {
            match x {
                100 => [0x7E00, 0x7E00, 0x7E00, 0x3C00], // NaN
                101 => [0x7C00, 0x3C00, 0x3C00, 0x3C00], // +Inf
                102 => [0xC500, 0xC500, 0xC500, 0x3C00], // finite -5.0 (scrubbed to 0, reactive stays 0)
                350 => [0x5000, 0x5000, 0x5000, 0x3C00], // isolated 32.0 specular spark among 0.25 neighbors
                _ if flat_bright(x, y) => [0x5000, 0x5000, 0x5000, 0x3C00],
                _ if inside(x, y) => [0x3C00, 0x3C00, 0x3C00, 0x3C00],
                _ => [0x3400, 0x3400, 0x3400, 0x3C00], // 0.25 opaque background
            }
        } else if flat_bright(x, y) {
            [0x5000, 0x5000, 0x5000, 0x3C00]
        } else if inside(x, y) {
            [0x3C00, 0x3C00, 0x3C00, 0x3C00]
        } else {
            [0x3400, 0x3400, 0x3400, 0x3C00]
        };
        rgba.into_iter().flat_map(u16::to_le_bytes).collect()
    });

    // Scene depth = 0.05 (inverted-Z: nearer is larger) in retail R32G8X24_TYPELESS DSV format.
    let dsv_heap: ID3D12DescriptorHeap = unsafe {
        gpu.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_DSV, NumDescriptors: 1, ..Default::default() })
    }
    .unwrap();
    let dsv = unsafe { dsv_heap.GetCPUDescriptorHandleForHeapStart() };
    let dsv_desc = D3D12_DEPTH_STENCIL_VIEW_DESC { Format: DXGI_FORMAT_D32_FLOAT_S8X24_UINT, ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2D, ..Default::default() };
    unsafe { gpu.device.CreateDepthStencilView(&depth, Some(&dsv_desc), dsv) };
    gpu.run(|list| unsafe {
        old(list, &[&depth], D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_DEPTH_WRITE);
        list.ClearDepthStencilView(dsv, D3D12_CLEAR_FLAG_DEPTH, 0.05, 0, None);
        old(list, &[&depth], D3D12_RESOURCE_STATE_DEPTH_WRITE, D3D12_RESOURCE_STATE_COMMON);
    });

    // Water surface + water depth on row y=180: x=20 smooth visible, x=30 rough visible, x=40 occluded behind scene.
    filled(&water_surface, SMALL, SMALL[0] * 4, DXGI_FORMAT_R8G8B8A8_UNORM, &|x, y| {
        let word: u32 = if y == 180 {
            match x {
                20 => (2 << 24) | 0x0080_0800,  // smooth (roughness ~ 2/63)
                30 => (60 << 24) | 0x0080_0800, // rough/foamy (roughness ~ 60/63)
                40 => (2 << 24) | 0x0080_0800,  // occluded by scene depth
                _ => 0,
            }
        } else {
            0
        };
        word.to_le_bytes().to_vec()
    });
    filled(&water_depth, SMALL, SMALL[0] * 4, DXGI_FORMAT_R32_FLOAT, &|x, y| {
        let d: f32 = if y == 180 {
            match x {
                20 | 30 => 0.08, // nearer than scene 0.05
                40 => 0.02,      // behind scene 0.05
                _ => 0.0,
            }
        } else {
            0.0
        };
        d.to_le_bytes().to_vec()
    });

    // Glass layer on row y=180: x=60 smooth visible, x=70 frosted visible, x=80 occluded behind scene.
    filled(&glass_layer, SMALL, SMALL[0] * 8, DXGI_FORMAT_R32G32_UINT, &|x, y| {
        let pair: [u32; 2] = if y == 180 {
            match x {
                60 => [0x0080_0800, 0.09f32.to_bits()],                   // smooth windshield (rough=0)
                70 => [(31 << 24) | 0x0080_0800, 0.09f32.to_bits()],      // frosted glass (rough=1)
                80 => [0x0080_0800, 0.02f32.to_bits()],                   // behind scene 0.05
                _ => [0, 0],
            }
        } else {
            [0, 0]
        };
        pair.into_iter().flat_map(u32::to_le_bytes).collect()
    });

    let read_reactive_row = |tex: &ID3D12Resource| -> Vec<u8> {
        let pitch = SMALL[0].next_multiple_of(256);
        gpu.copy_rows(tex, &buffer, DXGI_FORMAT_R8_UNORM, SMALL, pitch, false);
        gpu.read_buffer(&buffer, u64::from(pitch * 180), u64::from(SMALL[0]))
    };

    // 1. Opt-out (`reactive_on = false`) and real engine mask (`engine_has_mask = true`) stay on 1-UAV `fsr_clean.dxil`.
    let base_params = ReactiveParams {
        depth: Some((&depth, DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS)),
        water_surface: Some(&water_surface),
        water_depth: Some(&water_depth),
        water_rough_bias: 0.0,
        glass_layer: Some(&glass_layer),
        depth_inverted: true,
        engine_has_mask: false,
    };
    let mut off_out = None;
    let mut engine_mask_out = None;
    gpu.run(|list| {
        turn(list, &color, Is::Home, Is::Read);
        off_out = clean_and_reactive_with(&gpu.device, list, &color, SMALL, &base_params, true, false, 1.0);
        if let Some(o) = &off_out {
            turn(list, &o.color, Is::Read, Is::Home);
        }
        let with_engine_mask = ReactiveParams { engine_has_mask: true, ..base_params };
        engine_mask_out = clean_and_reactive_with(&gpu.device, list, &color, SMALL, &with_engine_mask, true, true, 1.0);
        if let Some(o) = &engine_mask_out {
            turn(list, &o.color, Is::Read, Is::Home);
        }
        turn(list, &color, Is::Read, Is::Home);
    });
    assert!(off_out.as_ref().is_some_and(|o| o.reactive.is_none() && o.reactive_tag() == "off"));
    assert!(engine_mask_out.as_ref().is_some_and(|o| o.reactive.is_none() && o.reactive_tag() == "off"));

    // 2. Absent glass (`glass_layer = None`) binds 1×1 R32G32_UINT dummy cleanly with 0 D3D12 complaints.
    let no_glass_params = ReactiveParams { glass_layer: None, ..base_params };
    let mut water_only = None;
    gpu.run(|list| {
        let reads = [&color, &depth, &water_surface, &water_depth];
        reads.iter().for_each(|t| turn(list, t, Is::Home, Is::Read));
        water_only = clean_and_reactive_with(&gpu.device, list, &color, SMALL, &no_glass_params, true, true, 1.0);
        if let Some(o) = &water_only {
            if let Some(r) = &o.reactive {
                turn(list, r, Is::Read, Is::Home);
            }
            turn(list, &o.color, Is::Read, Is::Home);
        }
        reads.iter().for_each(|t| turn(list, t, Is::Read, Is::Home));
    });
    let water_only = water_only.expect("water-only fused output");
    assert_eq!(water_only.reactive_tag(), "water+spark");
    let row_ng = read_reactive_row(water_only.reactive.as_ref().expect("reactive mask"));
    assert!((130..=145).contains(&row_ng[20]), "smooth water reactive={}", row_ng[20]);
    assert_eq!(row_ng[60], 0, "glass absent must leave glass pixel at 0");

    // 3. Full fused water + glass + spark + NaN pass.
    let mut full = None;
    gpu.run(|list| {
        let reads = [&color, &depth, &water_surface, &water_depth, &glass_layer];
        reads.iter().for_each(|t| turn(list, t, Is::Home, Is::Read));
        full = clean_and_reactive_with(&gpu.device, list, &color, SMALL, &base_params, true, true, 1.0);
        if let Some(o) = &full {
            if let Some(r) = &o.reactive {
                turn(list, r, Is::Read, Is::Home);
            }
            turn(list, &o.color, Is::Read, Is::Home);
        }
        reads.iter().for_each(|t| turn(list, t, Is::Read, Is::Home));
    });
    let full = full.expect("full fused output");
    assert_eq!(full.reactive_tag(), "water+glass+spark");
    let row = read_reactive_row(full.reactive.as_ref().expect("reactive mask"));
    println!(
        "FUSED REACTIVE (0..255): opaque={} smooth_water={} rough_water={} occ_water={} smooth_glass={} rough_glass={} occ_glass={} spark={} flat_bright={} nan={} inf={} neg={}",
        row[50], row[20], row[30], row[40], row[60], row[70], row[80], row[350], row[395], row[100], row[101], row[102]
    );
    assert_eq!(row[50], 0, "opaque pixel must stay exact 0");
    assert_eq!(row[220], 0, "opaque bright square must stay exact 0");
    assert_eq!(row[395], 0, "flat sunlit bright patch must stay exact 0");
    assert_eq!(row[102], 0, "finite negative pixel must scrub color without raising reactive");
    assert!((130..=145).contains(&row[20]), "smooth water expected ~138, got {}", row[20]);
    assert!((85..=100).contains(&row[30]), "rough water expected ~92, got {}", row[30]);
    assert!(row[20] > row[30], "smooth water must be more reactive than rough water");
    assert_eq!(row[40], 0, "occluded water behind scene must stay exact 0");
    assert!((148..=158).contains(&row[60]), "smooth glass expected ~153, got {}", row[60]);
    assert!((72..=82).contains(&row[70]), "frosted glass expected ~77, got {}", row[70]);
    assert!(row[60] > row[70], "smooth glass must be more reactive than frosted glass");
    assert_eq!(row[80], 0, "occluded glass behind scene must stay exact 0");
    assert!(row[350] >= 180, "isolated specular spark expected ~191, got {}", row[350]);
    assert!(row[100] >= 216, "NaN scrubbed pixel expected >= 217 (0.85), got {}", row[100]);
    assert!(row[101] >= 216, "+Inf scrubbed pixel expected >= 217 (0.85), got {}", row[101]);

    // 4. End-to-end live AMD FSR 4.1.2 + 3.1.6 consuming BOTH sanitized color (t0) AND fused R8_UNORM reactive mask (t4)!
    if let Some(folder) = std::env::var_os("DARNER_FSR_PATH").map(PathBuf::from).filter(|f| [LIBRARY, UPSCALER].iter().all(|n| f.join(n).is_file())) {
        let library: &'static Library = Box::leak(Box::new(load(&folder).unwrap().0));
        let avail = versions(library, &gpu.device, CREATE);
        let vectors = make_tex(SMALL, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE);
        let exposure = make_tex([1, 1], DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE);
        let out = make_tex(LARGE, format, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        filled(&vectors, SMALL, SMALL[0] * 4, DXGI_FORMAT_R16G16_FLOAT, &|_, _| vec![0; 4]);
        filled(&exposure, [1, 1], 256, DXGI_FORMAT_R32_FLOAT, &|_, _| 1f32.to_le_bytes().to_vec());
        let mut targets: Vec<Option<&str>> = vec![None];
        if avail.iter().any(|(_, n)| n == "3.1.6") {
            targets.push(Some("3.1.6"));
        }
        for want in targets {
            let mut version = Version { header: alone(VERSION), version: 4 << 22 | 2 };
            let desc = Create { header: Header { kind: CREATE, next: &mut version.header }, flags: 1 | 1 << 3, most: SMALL, output: LARGE, message: None };
            let mut context = unsafe { Context::of_version(library, &gpu.device, (&raw const desc).cast(), want) }.unwrap();
            assert!(LIVE_CONTEXTS.load(Relaxed) >= 1, "active FSR context must raise LIVE_CONTEXTS");
            let mut picture: Picture = unsafe { std::mem::zeroed() };
            (picture.header.kind, picture.render, picture.output) = (0x1_0001, SMALL, LARGE);
            (picture.vectors, picture.milliseconds, picture.pre_exposure) = ([1.0, 1.0], 20.0, 1.0);
            (picture.planes, picture.fov, picture.meters) = ([f32::MAX, 0.1], 1.0, 1.0);
            for n in 0..4 {
                picture.reset = u8::from(n == 0);
                gpu.run(|list| {
                    let reads = [&color, &depth, &vectors, &exposure, &water_surface, &water_depth, &glass_layer];
                    turn(list, &out, Is::Home, Is::Written);
                    reads.iter().for_each(|t| turn(list, t, Is::Home, Is::Read));
                    let fused = clean_and_reactive_with(&gpu.device, list, &color, SMALL, &base_params, true, true, 1.0).expect("fused output");
                    let reactive = fused.reactive.as_ref().expect("fused reactive");
                    let textures = [Some(&fused.color), Some(&depth), Some(&vectors), Some(&exposure), Some(reactive), None, Some(&out)];
                    unsafe { context.record(list, (&raw const picture).cast(), textures, 0.2) }.unwrap();
                    turn(list, reactive, Is::Read, Is::Home);
                    turn(list, &fused.color, Is::Read, Is::Home);
                    reads.iter().for_each(|t| turn(list, t, Is::Read, Is::Home));
                    turn(list, &out, Is::Written, Is::Home);
                });
            }
            gpu.copy_rows(&out, &buffer, format, LARGE, LARGE[0] * 8, false);
            let out_row = gpu.read_buffer(&buffer, u64::from(LARGE[0] * 8 * 360), u64::from(LARGE[0] * 8));
            let bad = out_row
                .chunks_exact(8)
                .filter(|px| {
                    [0, 2, 4].iter().any(|&o| {
                        let h = u16::from_le_bytes([px[o], px[o + 1]]);
                        (h & 0x7C00) == 0x7C00 || (h & 0x8000 != 0 && (h & 0x7FFF) != 0)
                    })
                })
                .count();
            println!("FUSED REACTIVE FSR ({}) upscaled row bad_pixels={bad}", context.provider);
            assert_eq!(bad, 0, "FSR {} output had {bad} bad pixels with fused reactive mask", context.provider);
            drop(context);
        }
    }
    let complaints = gpu.complaints();
    assert!(complaints.is_empty(), "D3D12 debug complaints on fused reactive mask: {}", complaints.join(" | "));
}

/// Live AMD FSR (`4.1.2` + `3.1.6`) + fused `clean_and_reactive` + `DIRECT_QUEUE_COMMON` home bridging
/// + `COMMON` depth twin + 2-Direct-queue `Submission` (`queue[0]` prep/Frame N+1 + `LAST` FSR upscale)
/// verified over 6 consecutive frames on real RX 6950 XT silicon under `HUSTLER_D3D_DEBUG=1`.
#[test]
fn amd_fsr_overlap_on_second_direct_queue_with_direct_home_and_twins() {
    use super::super::layouts;
    use super::super::mapper::Mapper;
    use super::super::overlap;
    use super::super::recorder::Lists;
    use super::super::submit::{Order, Submission, Word};
    let Some(folder) = std::env::var_os("DARNER_FSR_PATH").map(PathBuf::from).filter(|f| [LIBRARY, UPSCALER].iter().all(|n| f.join(n).is_file())) else {
        return;
    };
    let Some(gpu) = Gpu::get() else { return };
    let _overlap = overlap::test_guard();
    let library: &'static Library = Box::leak(Box::new(load(&folder).unwrap().0));
    let avail = versions(library, &gpu.device, CREATE);
    let submission = Arc::new(Submission::new(&gpu.device, gpu.queue.clone(), Mapper::new(&gpu.device).unwrap()).unwrap());
    overlap::is_ready(true);

    const SMALL: [u32; 2] = [640, 360];
    const LARGE: [u32; 2] = [1280, 720];
    let format = DXGI_FORMAT_R16G16B16A16_FLOAT;
    let home = layouts::home_layout();
    let dev10: ID3D12Device10 = gpu.device.cast().unwrap();
    let make_tex = |size: [u32; 2], fmt: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS, layout: D3D12_BARRIER_LAYOUT| {
        let desc = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(size[0]),
            Height: size[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: fmt,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: flags,
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: plain texture creation.
        unsafe { dev10.CreateCommittedResource3(&heap, D3D12_HEAP_FLAG_NONE, &desc, layout, None, None, None, &mut made) }.unwrap();
        made.unwrap()
    };
    let color = make_tex(SMALL, format, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, home);
    let depth = make_tex(SMALL, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE, home);
    let depth_twin = make_tex(SMALL, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE, D3D12_BARRIER_LAYOUT_COMMON);
    let vectors = make_tex(SMALL, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE, home);
    let exposure = make_tex([1, 1], DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE, home);
    let out = make_tex(LARGE, format, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, home);
    let out_serial = make_tex(LARGE, format, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, home);

    let bridge = |list: &ID3D12GraphicsCommandList7, res: &[&ID3D12Resource], before: D3D12_BARRIER_LAYOUT, after: D3D12_BARRIER_LAYOUT| {
        if before == after || res.is_empty() {
            return;
        }
        let bars: Vec<D3D12_TEXTURE_BARRIER> = res
            .iter()
            .map(|r| D3D12_TEXTURE_BARRIER {
                SyncBefore: D3D12_BARRIER_SYNC_ALL,
                SyncAfter: D3D12_BARRIER_SYNC_ALL,
                AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
                AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
                LayoutBefore: before,
                LayoutAfter: after,
                // SAFETY: borrowed COM pointer kept alive by test.
                pResource: unsafe { std::mem::transmute_copy(*r) },
                Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
                Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
            })
            .collect();
        let grp = [D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_TEXTURE, NumBarriers: bars.len() as u32, Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: bars.as_ptr() } }];
        // SAFETY: valid open Direct list and textures.
        unsafe { list.Barrier(&grp) };
    };

    // Populate inputs via staging buffer (bridged `home -> COMMON -> home` for `copy_rows`).
    let staging = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, u64::from(LARGE[0] * LARGE[1] * 8), D3D12_RESOURCE_FLAG_NONE);
    let upload_tex = |tex: &ID3D12Resource, size: [u32; 2], pitch: u32, fmt: DXGI_FORMAT, pixel: &[u8]| {
        let mut bytes = vec![0u8; (pitch * size[1]) as usize];
        for y in 0..size[1] as usize {
            for x in 0..size[0] as usize {
                let o = y * pitch as usize + x * pixel.len();
                bytes[o..o + pixel.len()].copy_from_slice(pixel);
            }
        }
        gpu.write_buffer(&staging, 0, &bytes);
        gpu.run(|list| {
            bridge(list, &[tex], home, D3D12_BARRIER_LAYOUT_COMMON);
            let fp = D3D12_SUBRESOURCE_FOOTPRINT { Format: fmt, Width: size[0], Height: size[1], Depth: 1, RowPitch: pitch };
            let src = D3D12_TEXTURE_COPY_LOCATION {
                pResource: unsafe { std::mem::transmute_copy(&staging) },
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: 0, Footprint: fp } },
            };
            let dst = D3D12_TEXTURE_COPY_LOCATION {
                pResource: unsafe { std::mem::transmute_copy(tex) },
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            // SAFETY: open list and live textures in `COMMON`.
            unsafe { list.CopyTextureRegion(&dst, 0, 0, 0, &src, None) };
            bridge(list, &[tex], D3D12_BARRIER_LAYOUT_COMMON, home);
        });
    };
    let half_mid = [0x3800u16, 0x3A00, 0x3600, 0x3C00].into_iter().flat_map(u16::to_le_bytes).collect::<Vec<_>>();
    upload_tex(&color, SMALL, SMALL[0] * 8, format, &half_mid);
    upload_tex(&depth, SMALL, SMALL[0] * 4, DXGI_FORMAT_R32_FLOAT, &0.5f32.to_le_bytes());
    upload_tex(&vectors, SMALL, SMALL[0] * 4, DXGI_FORMAT_R16G16_FLOAT, &[0u8; 4]);
    upload_tex(&exposure, [1, 1], 256, DXGI_FORMAT_R32_FLOAT, &1.0f32.to_le_bytes());

    let params = ReactiveParams {
        depth: Some((&depth, DXGI_FORMAT_R32_FLOAT)),
        water_surface: None,
        water_depth: None,
        water_rough_bias: 0.0,
        glass_layer: None,
        depth_inverted: true,
        engine_has_mask: false,
    };

    let mut targets: Vec<Option<&str>> = vec![None];
    if avail.iter().any(|(_, n)| n == "3.1.6") {
        targets.push(Some("3.1.6"));
    }
    let done = Arc::new(Word::default());
    let mut seq = 0u64;
    for want in targets {
        let mut version = Version { header: alone(VERSION), version: 4 << 22 | 2 };
        let desc = Create { header: Header { kind: CREATE, next: &mut version.header }, flags: 1 | 1 << 3, most: SMALL, output: LARGE, message: None };
        let mut ctx_overlap = unsafe { Context::of_version(library, &gpu.device, (&raw const desc).cast(), want) }.unwrap();
        let mut ctx_serial = unsafe { Context::of_version(library, &gpu.device, (&raw const desc).cast(), want) }.unwrap();
        let mut picture: Picture = unsafe { std::mem::zeroed() };
        (picture.header.kind, picture.render, picture.output) = (0x1_0001, SMALL, LARGE);
        (picture.vectors, picture.milliseconds, picture.pre_exposure) = ([1.0, 1.0], 16.6, 1.0);
        (picture.planes, picture.fov, picture.meters) = ([f32::MAX, 0.1], 1.0, 1.0);

        for f in 0..6u32 {
            picture.reset = u8::from(f == 0);
            // 1) Overlapped 2-queue path: `queue[0]` runs fused clean+reactive + depth->twin copy (`touch.ours = true`);
            //    `LAST` runs AMD FSR upscale via Direct `Order::Alone` (`home -> COMMON -> FSR -> COMMON -> home`)!
            let mut prep = submission.open(false).unwrap();
            prep.touch = Some(Box::new(overlap::Touch { ours: true, ..Default::default() }));
            bridge(&prep.list, &[&color, &depth], home, D3D12_BARRIER_LAYOUT_COMMON);
            turn(&prep.list, &color, Is::Home, Is::Read);
            turn(&prep.list, &depth, Is::Home, Is::Read);
            let cleaned = clean_and_reactive_with(&gpu.device, &prep.list, &color, SMALL, &params, true, true, 1.0);
            let clean_out = cleaned.as_ref().expect("fused clean output");
            if let Some(r) = &clean_out.reactive {
                turn(&prep.list, r, Is::Read, Is::Home);
            }
            turn(&prep.list, &clean_out.color, Is::Read, Is::Home);
            turn(&prep.list, &depth, Is::Read, Is::Home);
            turn(&prep.list, &color, Is::Read, Is::Home);
            // Copy engine `depth` (in `COMMON`) -> `depth_twin` (in `COMMON`).
            // SAFETY: identical 640x360 R32_FLOAT textures in `COMMON`.
            unsafe { prep.list.CopyResource(&depth_twin, &depth) };
            bridge(&prep.list, &[&color, &depth], D3D12_BARRIER_LAYOUT_COMMON, home);
            // SAFETY: close prep list.
            unsafe { prep.list.Close().unwrap() };

            let mut fsr_list = submission.open(false).unwrap();
            let mut t_fsr = Box::<overlap::Touch>::default();
            t_fsr.reads(10, overlap::By::View(overlap::RAYS));
            t_fsr.writes.push(20);
            fsr_list.touch = Some(t_fsr);
            // Only un-twinned engine textures (`out`, `vectors`, `exposure`) need `home <-> COMMON` bridging!
            bridge(&fsr_list.list, &[&out, &vectors, &exposure], home, D3D12_BARRIER_LAYOUT_COMMON);
            turn(&fsr_list.list, &out, Is::Home, Is::Written);
            let reads_fsr: Vec<&ID3D12Resource> = [Some(&clean_out.color), Some(&depth_twin), Some(&vectors), Some(&exposure), clean_out.reactive.as_ref()]
                .into_iter()
                .flatten()
                .collect();
            reads_fsr.iter().for_each(|r| turn(&fsr_list.list, r, Is::Home, Is::Read));
            // SAFETY: open Direct list on `LAST`, live inputs positioned at `Is::Read`/`Is::Written`.
            unsafe {
                ctx_overlap
                    .record(
                        &fsr_list.list,
                        (&raw const picture).cast(),
                        [Some(&clean_out.color), Some(&depth_twin), Some(&vectors), Some(&exposure), clean_out.reactive.as_ref(), None, Some(&out)],
                        0.2,
                    )
                    .unwrap();
            }
            reads_fsr.iter().for_each(|r| turn(&fsr_list.list, r, Is::Read, Is::Home));
            turn(&fsr_list.list, &out, Is::Written, Is::Home);
            bridge(&fsr_list.list, &[&out, &vectors, &exposure], D3D12_BARRIER_LAYOUT_COMMON, home);
            // SAFETY: close `LAST` FSR list.
            unsafe { fsr_list.list.Close().unwrap() };

            seq += 1;
            submission.go(0, vec![Order::Run(prep), Order::Alone(fsr_list)]);
            assert!(submission.at_the_end(), "FSR Direct Order::Alone must enter LAST overlap state");
            submission.is_over(&[20]);
            submission.goes_on();
            submission.signal(0, &done, seq);
            let began = Instant::now();
            while done.now() < seq {
                assert!(began.elapsed() < Duration::from_secs(10), "FSR overlap frame timed out");
                submission.land();
                std::thread::sleep(Duration::from_micros(200));
            }

            // 2) Single-queue reference path on `out_serial` for bit-exact fidelity check!
            gpu.run(|list| {
                bridge(list, &[&color, &depth, &vectors, &exposure, &out_serial], home, D3D12_BARRIER_LAYOUT_COMMON);
                turn(list, &out_serial, Is::Home, Is::Written);
                for t in [&color, &depth, &vectors, &exposure] {
                    turn(list, t, Is::Home, Is::Read);
                }
                let fused = clean_and_reactive_with(&gpu.device, list, &color, SMALL, &params, true, true, 1.0).expect("serial fused");
                let reactive = fused.reactive.as_ref().expect("serial reactive");
                unsafe {
                    ctx_serial
                        .record(
                            list,
                            (&raw const picture).cast(),
                            [Some(&fused.color), Some(&depth), Some(&vectors), Some(&exposure), Some(reactive), None, Some(&out_serial)],
                            0.2,
                        )
                        .unwrap();
                }
                turn(list, reactive, Is::Read, Is::Home);
                turn(list, &fused.color, Is::Read, Is::Home);
                for t in [&color, &depth, &vectors, &exposure] {
                    turn(list, t, Is::Read, Is::Home);
                }
                turn(list, &out_serial, Is::Written, Is::Home);
                bridge(list, &[&color, &depth, &vectors, &exposure, &out_serial], D3D12_BARRIER_LAYOUT_COMMON, home);
            });
        }

        // Compare row 360 bit-for-bit between 2-queue overlapped FSR on `LAST` vs single-queue serial FSR!
        let read_row = |tex: &ID3D12Resource| -> Vec<u8> {
            gpu.run(|list| {
                bridge(list, &[tex], home, D3D12_BARRIER_LAYOUT_COMMON);
                let fp = D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: LARGE[0], Height: LARGE[1], Depth: 1, RowPitch: LARGE[0] * 8 };
                let src = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: unsafe { std::mem::transmute_copy(tex) },
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                let dst = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: unsafe { std::mem::transmute_copy(&staging) },
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: 0, Footprint: fp } },
                };
                // SAFETY: open list, texture in `COMMON`, staging buffer sized for full image.
                unsafe { list.CopyTextureRegion(&dst, 0, 0, 0, &src, None) };
                bridge(list, &[tex], D3D12_BARRIER_LAYOUT_COMMON, home);
            });
            gpu.read_buffer(&staging, u64::from(LARGE[0] * 8 * 360), u64::from(LARGE[0] * 8))
        };
        let row_overlap = read_row(&out);
        let row_serial = read_row(&out_serial);
        assert_eq!(row_overlap, row_serial, "FSR {} 2-queue overlapped LAST output must match single-queue output BIT-EXACT!", ctx_overlap.provider);
        assert!(row_overlap.iter().any(|&b| b != 0), "FSR {} output must be non-zero", ctx_overlap.provider);
        println!("AMD FSR OVERLAP VERIFIED ({}, direct_home={}): bit-exact match across {} bytes on LAST high-priority Direct queue!", ctx_overlap.provider, layouts::direct_home(), row_overlap.len());
        drop(ctx_overlap);
        drop(ctx_serial);
    }
    overlap::is_ready(false);
    let complaints = gpu.complaints();
    assert!(complaints.is_empty(), "D3D12 debug complaints on FSR 2-queue overlap: {}", complaints.join(" | "));
}

#[test]
fn dispatch_parameter_sanitization_guards_frame_ms_and_pre_exposure() {
    assert_eq!(sanitize_frame_ms(16.67), 16.67);
    assert_eq!(sanitize_frame_ms(0.25), 1.0);
    assert_eq!(sanitize_frame_ms(707.17), 250.0);
    assert_eq!(sanitize_frame_ms(0.0), 16.67);
    assert_eq!(sanitize_frame_ms(-10.0), 16.67);
    assert_eq!(sanitize_frame_ms(f32::NAN), 16.67);
    assert_eq!(sanitize_frame_ms(f32::INFINITY), 16.67);

    assert_eq!(sanitize_pre_exposure(1.0), 1.0);
    assert_eq!(sanitize_pre_exposure(2.25), 2.25);
    assert_eq!(sanitize_pre_exposure(0.0), 1.0);
    assert_eq!(sanitize_pre_exposure(-1.0), 1.0);
    assert_eq!(sanitize_pre_exposure(f32::NAN), 1.0);
    assert_eq!(sanitize_pre_exposure(f32::INFINITY), 1.0);

    static SEEN_PARAMS: Mutex<Vec<(f32, f32)>> = Mutex::new(Vec::new());
    unsafe extern "C" fn capture_dispatch(_: *mut *mut c_void, desc: *const Header) -> u32 {
        // SAFETY: test dispatch struct.
        let p = unsafe { &*desc.cast::<Picture>() };
        SEEN_PARAMS.lock().unwrap().push((p.milliseconds, p.pre_exposure));
        0
    }
    let _mock = MOCK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(gpu) = Gpu::get() else { return };
    let library: &'static Library = Box::leak(Box::new(Library { create, destroy, query, dispatch: capture_dispatch, configure }));
    let desc = Create { header: alone(CREATE), flags: 1, most: [64, 32], output: [128, 64], message: None };
    // SAFETY: test description.
    let mut ctx = unsafe { Context::of(library, &gpu.device, (&raw const desc).cast()) }.unwrap();
    let [color, out] = [[64, 32], [128, 64]].map(|size| texture(&gpu.device, size, DXGI_FORMAT_R16G16B16A16_FLOAT).unwrap());
    // SAFETY: zeroed POD struct.
    let mut picture: Picture = unsafe { std::mem::zeroed() };
    (picture.header.kind, picture.render, picture.output) = (0x1_0001, [64, 32], [128, 64]);
    (picture.milliseconds, picture.pre_exposure) = (707.17, 0.0);
    SEEN_PARAMS.lock().unwrap().clear();
    gpu.run(|list| {
        // SAFETY: test dispatch with poisoned frame_ms and zero pre_exposure (pure CPU mock).
        unsafe { ctx.record(list, (&raw const picture).cast(), [Some(&color), None, None, None, None, None, Some(&out)], 0.0) }.unwrap();
    });
    assert_eq!(*SEEN_PARAMS.lock().unwrap(), vec![(250.0, 1.0)]);
}

#[test]
fn resource_requirements_auto_bypasses_reactive_pass_when_unused() {
    static REQ_PAIR: Mutex<(u64, u64)> = Mutex::new((0, 0));
    unsafe extern "C" fn req_query(_: *mut *mut c_void, desc: *mut Header) -> u32 {
        // SAFETY: test query header.
        unsafe {
            match (*desc).kind {
                RESOURCE_REQUIREMENTS => {
                    let out = &mut *desc.cast::<ResourceRequirements>();
                    let (req, opt) = *REQ_PAIR.lock().unwrap();
                    out.required = req;
                    out.optional = opt;
                    0
                }
                PROVIDER => {
                    let out = &mut *desc.cast::<Provider>();
                    out.name = c"mock".as_ptr();
                    0
                }
                _ => 2,
            }
        }
    }
    let _mock = MOCK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(gpu) = Gpu::get() else { return };
    let library: &'static Library = Box::leak(Box::new(Library { create, destroy, query: req_query, dispatch, configure }));
    let desc = Create { header: alone(CREATE), flags: 1, most: [64, 32], output: [128, 64], message: None };

    // FSR 4.1.2 bitmask: required=0x07 (COLOR|DEPTH|MV), optional=0x00 -> reactive unused!
    *REQ_PAIR.lock().unwrap() = (0x07, 0x00);
    let before = REACTIVE_CONTEXTS.load(Relaxed);
    // SAFETY: test create desc.
    let ctx_v4 = unsafe { Context::of(library, &gpu.device, (&raw const desc).cast()) }.unwrap();
    assert!(!ctx_v4.consumes_reactive());
    assert!(!ctx_v4.consumes_transparency);
    assert_eq!(REACTIVE_CONTEXTS.load(Relaxed), before, "FSR 4.1.2 context must NOT increment REACTIVE_CONTEXTS");
    drop(ctx_v4);
    assert_eq!(REACTIVE_CONTEXTS.load(Relaxed), before);

    // FSR 3.1.6 bitmask: required=0x0f, optional=0x30 (REACTIVEMASK | TRANSPARENCY) -> reactive consumed!
    *REQ_PAIR.lock().unwrap() = (0x0f, 0x30);
    // SAFETY: test create desc.
    let ctx_v3 = unsafe { Context::of(library, &gpu.device, (&raw const desc).cast()) }.unwrap();
    assert!(ctx_v3.consumes_reactive());
    assert!(ctx_v3.consumes_transparency);
    assert_eq!(REACTIVE_CONTEXTS.load(Relaxed), before + 1);
    drop(ctx_v3);
    assert_eq!(REACTIVE_CONTEXTS.load(Relaxed), before);
}

/// Live RX 6950 XT proof: FSR `4.1.2` reports `consumes_reactive == false` (auto-bypassing reactive pass),
/// FSR `3.1.6` reports `consumes_reactive == true`, and BOTH succeed with `pre_exposure = 0.0` + `frame_ms = 707.17`
/// (which previously hard-failed FSR `4.1.2` with `rc = 6`).
#[test]
fn the_library_queries_resource_requirements_and_survives_zero_pre_exposure_and_stall_ms() {
    let Some(folder) = std::env::var_os("DARNER_FSR_PATH").map(PathBuf::from).filter(|f| [LIBRARY, UPSCALER].iter().all(|n| f.join(n).is_file())) else { return };
    let Some(gpu) = Gpu::get() else { return };
    let library: &'static Library = Box::leak(Box::new(load(&folder).unwrap().0));
    let avail = versions(library, &gpu.device, CREATE);
    assert!(!avail.is_empty());

    const SMALL: [u32; 2] = [640, 360];
    const LARGE: [u32; 2] = [1280, 720];
    let make_tex = |size, format, flags| generate::texture(&gpu.device, &plain(size, format, flags)).unwrap();
    let color = make_tex(SMALL, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_NONE);
    let depth = make_tex(SMALL, DXGI_FORMAT_R32_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
    let vectors = make_tex(SMALL, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE);
    let exposure = make_tex([1, 1], DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE);
    let out = make_tex(LARGE, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);

    let mut targets: Vec<Option<&str>> = vec![None];
    if avail.iter().any(|(_, n)| n == "3.1.6") {
        targets.push(Some("3.1.6"));
    }
    for want in targets {
        let mut version = Version { header: alone(VERSION), version: 4 << 22 | 2 };
        let desc = Create { header: Header { kind: CREATE, next: &mut version.header }, flags: 1 | 1 << 3, most: SMALL, output: LARGE, message: None };
        // SAFETY: real FidelityFX loader context creation.
        let mut ctx = unsafe { Context::of_version(library, &gpu.device, (&raw const desc).cast(), want) }.unwrap();
        println!("live resource requirements: provider={} consumes_reactive={} consumes_transparency={}", ctx.provider, ctx.consumes_reactive(), ctx.consumes_transparency);
        if ctx.provider.starts_with("4.") {
            assert!(!ctx.consumes_reactive(), "FSR 4.x must report consumes_reactive == false");
        } else if ctx.provider.starts_with("3.") {
            assert!(ctx.consumes_reactive(), "FSR 3.x must report consumes_reactive == true");
        }
        // SAFETY: zeroed POD struct with deliberately poisoned `pre_exposure = 0.0` and `milliseconds = 707.17`!
        let mut picture: Picture = unsafe { std::mem::zeroed() };
        (picture.header.kind, picture.render, picture.output) = (0x1_0001, SMALL, LARGE);
        (picture.vectors, picture.milliseconds, picture.pre_exposure) = ([1.0, 1.0], 707.17, 0.0);
        (picture.planes, picture.fov, picture.meters) = ([f32::MAX, 0.1], 1.0, 1.0);
        picture.reset = 1;
        gpu.run(|list| {
            let reads = [&color, &depth, &vectors, &exposure];
            turn(list, &out, Is::Home, Is::Written);
            reads.iter().for_each(|t| turn(list, t, Is::Home, Is::Read));
            // SAFETY: open list, live textures, sanitized inside `Context::record`.
            unsafe {
                ctx.record(
                    list,
                    (&raw const picture).cast(),
                    [Some(&color), Some(&depth), Some(&vectors), Some(&exposure), None, None, Some(&out)],
                    0.0,
                )
            }
            .expect("FSR dispatch must succeed even when engine passes pre_exposure=0.0 and frame_ms=707.17");
            reads.iter().for_each(|t| turn(list, t, Is::Read, Is::Home));
            turn(list, &out, Is::Written, Is::Home);
        });
        drop(ctx);
    }
    let complaints = gpu.complaints();
    assert!(complaints.is_empty(), "D3D12 debug complaints on sanitized FSR dispatch: {}", complaints.join(" | "));
}

#[test]
fn dispatch_sanitizes_mv_scale_and_fov_and_resets_on_abrupt_fov_jump() {
    assert_eq!(sanitize_mv_scale([1.0, 1.0]), [1.0, 1.0]);
    assert_eq!(sanitize_mv_scale([0.0, 0.0]), [1.0, 1.0]);
    assert_eq!(sanitize_mv_scale([-1280.0, 0.0]), [-1280.0, 1.0]);
    assert_eq!(sanitize_mv_scale([f32::NAN, f32::INFINITY]), [1.0, 1.0]);

    assert_eq!(sanitize_fov(0.0), DEFAULT_FOV_RAD);
    assert_eq!(sanitize_fov(-0.5), DEFAULT_FOV_RAD);
    assert_eq!(sanitize_fov(f32::NAN), DEFAULT_FOV_RAD);
    assert_eq!(sanitize_fov(4.0), DEFAULT_FOV_RAD);
    assert_eq!(sanitize_fov(0.95), 0.95);

    // Smooth 255 ms ADS zoom (54 deg -> 33 deg across 15 frames at 60 FPS) must NOT trigger a temporal reset.
    let mut prev = None;
    for step in 0..=15 {
        let deg = 54.0 - (21.0 * step as f32 / 15.0);
        let rad = deg.to_radians();
        assert!(!should_reset_for_fov_jump(prev, rad), "smooth ADS zoom step {step} must not reset");
        prev = Some(rad);
    }
    // Abrupt 1-frame camera cut / sniper scope snap (54 deg -> 88 deg, |dfov| = 0.593 > 0.15) MUST reset!
    assert!(should_reset_for_fov_jump(Some(54.0f32.to_radians()), 88.0f32.to_radians()));
    assert!(!should_reset_for_fov_jump(None, 88.0f32.to_radians()));

    static SEEN_MV_FOV_RESET: Mutex<Vec<([f32; 2], f32, u8)>> = Mutex::new(Vec::new());
    unsafe extern "C" fn capture_mv_fov(_: *mut *mut c_void, desc: *const Header) -> u32 {
        // SAFETY: mock dispatch struct.
        let p = unsafe { &*desc.cast::<Picture>() };
        SEEN_MV_FOV_RESET.lock().unwrap().push((p.vectors, p.fov, p.reset));
        0
    }
    let _mock = MOCK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(gpu) = Gpu::get() else { return };
    let library: &'static Library = Box::leak(Box::new(Library { create, destroy, query, dispatch: capture_mv_fov, configure }));
    let desc = Create { header: alone(CREATE), flags: 1, most: [64, 32], output: [128, 64], message: None };
    // SAFETY: mock create desc.
    let mut ctx = unsafe { Context::of(library, &gpu.device, (&raw const desc).cast()) }.unwrap();
    let [color, out] = [[64, 32], [128, 64]].map(|size| texture(&gpu.device, size, DXGI_FORMAT_R16G16B16A16_FLOAT).unwrap());
    // SAFETY: zeroed POD struct.
    let mut picture: Picture = unsafe { std::mem::zeroed() };
    (picture.header.kind, picture.render, picture.output) = (0x1_0001, [64, 32], [128, 64]);
    (picture.milliseconds, picture.pre_exposure) = (16.67, 1.0);
    SEEN_MV_FOV_RESET.lock().unwrap().clear();

    let frames = [
        ([0.0, 0.0], 54.0f32.to_radians()),     // zero MV scale sanitized to [1, 1]; first frame no jump
        ([1.0, 1.0], 52.5f32.to_radians()),     // smooth zoom -> no reset
        ([1.0, 1.0], 88.0f32.to_radians()),     // abrupt FOV jump -> reset = 1!
        ([1.0, 1.0], 88.0f32.to_radians()),     // steady at new FOV -> reset = 0
        ([0.0, -720.0], 0.0),                   // bad FOV sanitized to DEFAULT_FOV_RAD without spurious jump
    ];
    gpu.run(|list| {
        for (mv_scale, fov) in frames {
            picture.vectors = mv_scale;
            picture.fov = fov;
            picture.reset = 0;
            // SAFETY: open list, live textures (pure CPU mock).
            unsafe { ctx.record(list, (&raw const picture).cast(), [Some(&color), None, None, None, None, None, Some(&out)], 0.0) }.unwrap();
        }
    });
    let seen = SEEN_MV_FOV_RESET.lock().unwrap().clone();
    assert_eq!(seen.len(), 5);
    assert_eq!(seen[0], ([1.0, 1.0], 54.0f32.to_radians(), 1));
    assert_eq!(seen[1], ([1.0, 1.0], 52.5f32.to_radians(), 0));
    assert_eq!(seen[2], ([1.0, 1.0], 88.0f32.to_radians(), 1));
    assert_eq!(seen[3], ([1.0, 1.0], 88.0f32.to_radians(), 0));
    assert_eq!(seen[4], ([1.0, -720.0], DEFAULT_FOV_RAD, 0));
}

/// Live RX 6950 XT proof:
/// 1) Context-free `ffxQuery(NULL, 0x1_0004)` against AMD's real library matches our exact floor phase formula.
/// 2) `sanitize_mv_scale([0.0, 0.0] -> [1.0, 1.0])` preserves sharp moving-bar contrast on live AMD FSR `4.1.2`
///    and `3.1.6` instead of collapsing temporal reprojection by `-87%`.
#[test]
fn live_fsr_mv_scale_zero_guard_and_null_context_jitter_query() {
    let Some(folder) = std::env::var_os("DARNER_FSR_PATH").map(PathBuf::from).filter(|f| [LIBRARY, UPSCALER].iter().all(|n| f.join(n).is_file())) else { return };
    let Some(gpu) = Gpu::get() else { return };
    let library: &'static Library = Box::leak(Box::new(load(&folder).unwrap().0));

    // 1. Live `ffxQuery(NULL, 0x1_0004)` jitter phase count matches exact floor formula on AMD FidelityFX!
    for (render, output, want) in [(2560u32, 2560u32, 8i32), (1280, 2560, 32), (1707, 2560, 17), (1704, 2560, 18), (1128, 1920, 23)] {
        let mut count = 0i32;
        let mut q = [0x1_0004u64, 0, u64::from(render) | (u64::from(output) << 32), &raw mut count as u64];
        // SAFETY: `ffx_upscale.h` `FFX_API_QUERY_DESC_TYPE_UPSCALE_GETJITTERPHASECOUNT` with `context == NULL`.
        let rc = unsafe { (library.query)(std::ptr::null_mut(), q.as_mut_ptr().cast()) };
        assert_eq!((rc, count), (0, want), "live ffxQuery(NULL, 0x1_0004) mismatch for {render}->{output}");
    }

    // 2. Moving bright vertical bar with deliberately zeroed `picture.vectors = [0.0, 0.0]`:
    //    `Context::record` sanitizes `[0, 0] -> [1, 1]`, preserving sharp bar contrast (> 0.20 vs 0.033 broken!).
    const SMALL: [u32; 2] = [640, 360];
    const LARGE: [u32; 2] = [1280, 720];
    let format = DXGI_FORMAT_R16G16B16A16_FLOAT;
    let make_tex = |size, format, flags| generate::texture(&gpu.device, &plain(size, format, flags)).unwrap();
    let buffer = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, u64::from(LARGE[0] * 8 * LARGE[1]), D3D12_RESOURCE_FLAG_NONE);
    let filled = |t: &ID3D12Resource, size: [u32; 2], pitch: u32, format, value: &dyn Fn(u32, u32) -> Vec<u8>| {
        let rows = (0..size[1]).flat_map(|y| {
            let mut row: Vec<u8> = (0..size[0]).flat_map(|x| value(x, y)).collect();
            row.resize(pitch as usize, 0);
            row
        });
        gpu.write_buffer(&buffer, 0, &rows.collect::<Vec<u8>>());
        gpu.copy_rows(t, &buffer, format, size, pitch, true);
        // SAFETY: open list, live texture.
        gpu.run(|list| unsafe { old(list, &[t], D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON) });
    };

    let color = make_tex(SMALL, format, D3D12_RESOURCE_FLAG_NONE);
    let depth = make_tex(SMALL, DXGI_FORMAT_R32_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
    let vectors = make_tex(SMALL, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE);
    let exposure = make_tex([1, 1], DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE);
    let out = make_tex(LARGE, format, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
    filled(&depth, SMALL, SMALL[0] * 4, DXGI_FORMAT_R32_FLOAT, &|_, _| 0.05f32.to_le_bytes().to_vec());
    // Constant +2 px/frame horizontal motion (`-2.0` -> FP16 `0xC000`, `0.0` -> `0x0000`).
    filled(&vectors, SMALL, SMALL[0] * 4, DXGI_FORMAT_R16G16_FLOAT, &|_, _| [0xC000u16, 0x0000].into_iter().flat_map(u16::to_le_bytes).collect());
    filled(&exposure, [1, 1], 256, DXGI_FORMAT_R32_FLOAT, &|_, _| 1f32.to_le_bytes().to_vec());

    let f16_to_f32 = |bits: u16| -> f32 {
        let sign = u32::from(bits >> 15) << 31;
        let exp = u32::from((bits >> 10) & 0x1F);
        let mant = u32::from(bits & 0x3FF);
        match exp {
            0 => f32::from_bits(sign) + (mant as f32) * 2.0f32.powi(-24),
            31 => f32::from_bits(sign | (0xFF << 23) | (mant << 13)),
            _ => f32::from_bits(sign | ((exp + 112) << 23) | (mant << 13)),
        }
    };

    let mut version = Version { header: alone(VERSION), version: 4 << 22 | 2 };
    let desc = Create { header: Header { kind: CREATE, next: &mut version.header }, flags: 1 | 1 << 3, most: SMALL, output: LARGE, message: None };
    // SAFETY: real FidelityFX loader context creation.
    let mut ctx = unsafe { Context::of_version(library, &gpu.device, (&raw const desc).cast(), None) }.unwrap();
    // SAFETY: zeroed POD struct.
    let mut picture: Picture = unsafe { std::mem::zeroed() };
    (picture.header.kind, picture.render, picture.output) = (0x1_0001, SMALL, LARGE);
    (picture.vectors, picture.milliseconds, picture.pre_exposure) = ([0.0, 0.0], 16.67, 1.0);
    (picture.planes, picture.fov, picture.meters) = ([f32::MAX, 0.1], 0.0, 1.0);
    for frame in 0..8u32 {
        let bar_x = 200 + frame * 2;
        // 0.375 bright bar (`0x3600`) over 0.125 background (`0x3000`): exact 0.25 contrast step!
        filled(&color, SMALL, SMALL[0] * 8, format, &|x, y| {
            let v: u16 = if (bar_x..bar_x + 4).contains(&x) && (120..240).contains(&y) { 0x3600 } else { 0x3000 };
            [v, v, v, 0x3C00].into_iter().flat_map(u16::to_le_bytes).collect()
        });
        picture.reset = u8::from(frame == 0);
        // Also exercise abrupt FOV jump on frame 5 cleanly without error.
        picture.fov = if frame < 5 { 54.0f32.to_radians() } else { 88.0f32.to_radians() };
        gpu.run(|list| {
            let reads = [&color, &depth, &vectors, &exposure];
            turn(list, &out, Is::Home, Is::Written);
            reads.iter().for_each(|t| turn(list, t, Is::Home, Is::Read));
            // SAFETY: open list, live textures; `picture.vectors == [0.0, 0.0]` sanitized inside `record`.
            unsafe {
                ctx.record(
                    list,
                    (&raw const picture).cast(),
                    [Some(&color), Some(&depth), Some(&vectors), Some(&exposure), None, None, Some(&out)],
                    0.0,
                )
            }
            .unwrap();
            reads.iter().for_each(|t| turn(list, t, Is::Read, Is::Home));
            turn(list, &out, Is::Written, Is::Home);
        });
    }
    gpu.copy_rows(&out, &buffer, format, LARGE, LARGE[0] * 8, false);
    let row = gpu.read_buffer(&buffer, u64::from(LARGE[0] * 8 * 360), u64::from(LARGE[0] * 8));
    let samples: Vec<f32> = row.chunks_exact(8).map(|px| f16_to_f32(u16::from_le_bytes([px[0], px[1]]))).collect();
    let bg = samples[40];
    let peak = samples[420..445].iter().copied().fold(0.0f32, f32::max);
    let contrast = peak - bg;
    println!("FSR ({}) mv_scale=[0,0] guard: bg={bg:.4}, peak={peak:.4}, contrast={contrast:.4}", ctx.provider);
    assert!(contrast > 0.20, "moving bar contrast collapsed ({contrast:.4}); mv_scale=[0,0] guard failed");
    drop(ctx);
    let complaints = gpu.complaints();
    assert!(complaints.is_empty(), "D3D12 debug complaints on mv_scale guard: {}", complaints.join(" | "));
}

/// Live RX 6950 XT proof: AMD FidelityFX Frame Generation interpolates HDR10 PQ (`R10G10B10A2_UNORM`,
/// `FFX_FRAMEGENERATION_ENABLE_HIGH_DYNAMIC_RANGE | DEPTH_INVERTED | DEPTH_INFINITE`, `PQ [0, 10000]`)
/// end-to-end with crisp interpolated PQ luminance and zero D3D12 Debug Layer complaints.
#[test]
fn live_hdr10_pq_fsr_frame_generation_interpolates_cleanly() {
    use super::super::dlssg::For;
    use super::super::generate::{Copies, Inputs, tests as gen_tests};
    use super::generated::{Generation, Work, marks_with};

    let Some(folder) = std::env::var_os("DARNER_FSR_PATH")
        .map(PathBuf::from)
        .filter(|f| [LIBRARY, generated::PART].iter().all(|n| f.join(n).is_file()))
    else {
        return;
    };
    let Some(gpu) = Gpu::get() else { return };
    let library: &'static Library = Box::leak(Box::new(load(&folder).unwrap().0));
    if versions(library, &gpu.device, generated::CREATE).is_empty() {
        return;
    }

    const SMALL: [u32; 2] = [640, 360];
    const LARGE: [u32; 2] = [1280, 720];
    let pq_fmt = DXGI_FORMAT_R10G10B10A2_UNORM;
    let make_tex = |size, format, flags| generate::texture(&gpu.device, &plain(size, format, flags)).unwrap();
    let staging = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, u64::from(LARGE[0] * 4 * LARGE[1]), D3D12_RESOURCE_FLAG_NONE);
    let filled = |t: &ID3D12Resource, size: [u32; 2], pitch: u32, format, value: &dyn Fn(u32, u32) -> Vec<u8>| {
        let rows = (0..size[1]).flat_map(|y| {
            let mut row: Vec<u8> = (0..size[0]).flat_map(|x| value(x, y)).collect();
            row.resize(pitch as usize, 0);
            row
        });
        gpu.write_buffer(&staging, 0, &rows.collect::<Vec<u8>>());
        gpu.copy_rows(t, &staging, format, size, pitch, true);
        // SAFETY: open list, live texture.
        gpu.run(|list| unsafe { old(list, &[t], D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON) });
    };

    let picture = make_tex(LARGE, pq_fmt, D3D12_RESOURCE_FLAG_NONE);
    let out = make_tex(LARGE, pq_fmt, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
    let depth = make_tex(SMALL, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE);
    let vectors = make_tex(SMALL, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE);

    filled(&depth, SMALL, SMALL[0] * 4, DXGI_FORMAT_R32_FLOAT, &|_, _| 0.05f32.to_le_bytes().to_vec());
    filled(&vectors, SMALL, SMALL[0] * 4, DXGI_FORMAT_R16G16_FLOAT, &|_, _| [0u8; 4].to_vec());

    let mut said = gen_tests::SAID_SMALL;
    said.planes = [f32::MAX, 0.2];
    said.inverted = true;
    let marks = marks_with(&said, true, pq_fmt, true);
    assert_ne!(marks & (1 << 5), 0, "HDR10 PQ FG marks must set FFX_FRAMEGENERATION_ENABLE_HIGH_DYNAMIC_RANGE");
    assert_ne!(marks & (1 << 4), 0, "HDR10 PQ FG marks must set FFX_FRAMEGENERATION_ENABLE_DEPTH_INFINITE");

    let fg = Generation::of(library, &gpu.device, For { size: LARGE, format: pq_fmt, render: SMALL }, marks).expect("HDR10 PQ FSR FG context");
    let copies = Arc::new(Copies::for_tests(depth, vectors));
    let pack10 = |v: u32| (3u32 << 30) | (v << 20) | (v << 10) | v;
    let bg_px = pack10(256);  // ~5 nits PQ10
    let sq_px = pack10(682);  // ~450 nits PQ10

    for frame in 0..4u32 {
        let sx = 400 + frame * 8;
        filled(&picture, LARGE, LARGE[0] * 4, pq_fmt, &|x, y| {
            let p = if (sx..sx + 160).contains(&x) && (260..460).contains(&y) { sq_px } else { bg_px };
            p.to_le_bytes().to_vec()
        });
        let view = gen_tests::view_at(frame as f32 * 0.1);
        let inputs = Inputs { copies: Arc::clone(&copies), said, view: Some(view), consumed: Default::default() };
        let into = [out.clone()];
        let work = Work {
            swap_chain: std::ptr::null_mut(),
            picture: &picture,
            into: &into,
            inputs: &inputs,
            view: &view,
            earlier: None,
            milliseconds: 16.67,
            reset: frame == 0,
            bright: true,
            car: None,
        };
        gpu.run(|list| {
            // SAFETY: open list, all textures positioned in `COMMON`, live until command list completes.
            unsafe { fg.record(list, &work) }.expect("HDR10 PQ FSR FG record must succeed");
        });
    }

    gpu.copy_rows(&out, &staging, pq_fmt, LARGE, LARGE[0] * 4, false);
    let row = gpu.read_buffer(&staging, u64::from(LARGE[0] * 4 * 360), u64::from(LARGE[0] * 4));
    let chan = |x: usize| {
        let w = u32::from_le_bytes(row[4 * x..4 * x + 4].try_into().unwrap());
        w & 0x3FF
    };
    let bg_out = chan(50);
    let sq_out = chan(480);
    println!("LIVE HDR10 PQ FSR FG: bg_PQ10={bg_out} (want ~256), sq_PQ10={sq_out} (want ~682)");
    assert!((240..=272).contains(&bg_out), "HDR10 PQ FG background PQ10 out of range: {bg_out}");
    assert!((660..=704).contains(&sq_out), "HDR10 PQ FG bright square PQ10 out of range: {sq_out}");
    drop(fg);
    let complaints = gpu.complaints();
    assert!(complaints.is_empty(), "D3D12 debug complaints on HDR10 PQ FSR FG: {}", complaints.join(" | "));
}

#[test]
fn fsr4_int8_dropin_discovery_priority_staging_and_opt_out() {
    assert_eq!(parse_fsr4_int8_env(None), None);
    assert_eq!(parse_fsr4_int8_env(Some("")), None);
    assert_eq!(parse_fsr4_int8_env(Some("auto")), None);
    assert_eq!(parse_fsr4_int8_env(Some("0")), Some(false));
    assert_eq!(parse_fsr4_int8_env(Some("off")), Some(false));
    assert_eq!(parse_fsr4_int8_env(Some("FALSE")), Some(false));
    assert_eq!(parse_fsr4_int8_env(Some("1")), Some(true));
    assert_eq!(parse_fsr4_int8_env(Some("on")), Some(true));

    let root = std::env::temp_dir().join(format!("solstice-fsr4-dropin-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (home, amd, explicit) = (root.join("home"), root.join("fsr"), root.join("custom_fsr4.dll"));
    std::fs::create_dir_all(&amd).unwrap();
    std::fs::write(amd.join(LIBRARY), b"loader").unwrap();
    std::fs::write(amd.join(UPSCALER), b"stock-fsr316").unwrap();

    // Nothing present -> None.
    assert_eq!(find_fsr4_dropin(None, Some(&home), &amd), None);

    // 4th priority: home\fsr4-int8\amd_fidelityfx_upscaler_dx12.dll.
    std::fs::create_dir_all(home.join("fsr4-int8")).unwrap();
    let p_home = home.join("fsr4-int8").join(UPSCALER);
    std::fs::write(&p_home, b"home-int8").unwrap();
    assert_eq!(find_fsr4_dropin(None, Some(&home), &amd), Some(p_home.clone()));

    // 3rd priority: amd\fsr4-int8\amd_fidelityfx_upscaler_dx12.dll overrides home.
    std::fs::create_dir_all(amd.join("fsr4-int8")).unwrap();
    let p_portable = amd.join("fsr4-int8").join(UPSCALER);
    std::fs::write(&p_portable, b"portable-int8").unwrap();
    assert_eq!(find_fsr4_dropin(None, Some(&home), &amd), Some(p_portable.clone()));

    // 2nd priority: amd\amd_fidelityfx_fsr4_dx12.dll beside loader overrides subdirs.
    let p_sidecar = amd.join("amd_fidelityfx_fsr4_dx12.dll");
    std::fs::write(&p_sidecar, b"sidecar-fsr4").unwrap();
    assert_eq!(find_fsr4_dropin(None, Some(&home), &amd), Some(p_sidecar.clone()));

    // 1st priority: explicit DARNER_FSR4_DLL overrides all.
    std::fs::write(&explicit, b"explicit-fsr4").unwrap();
    assert_eq!(find_fsr4_dropin(Some(&explicit), Some(&home), &amd), Some(explicit.clone()));

    // Staging aliases drop-in as amd_fidelityfx_upscaler_dx12.dll without overwriting stock FSR 3.1.6.
    let stage = home.join("amd-fidelityfx-int8");
    let staged = stage_dropin(&stage, &amd, &p_sidecar).unwrap();
    assert_eq!(std::fs::read(staged.join(LIBRARY)).unwrap(), b"loader");
    assert_eq!(std::fs::read(staged.join(UPSCALER)).unwrap(), b"sidecar-fsr4");
    assert!(!staged.join("amd_fidelityfx_fsr4_dx12.dll").exists(), "drop-in alias must not duplicate raw filename");
    assert_eq!(std::fs::read(amd.join(UPSCALER)).unwrap(), b"stock-fsr316", "stock FSR 3.1.6 stays untouched");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn fsr4_provider_classification_optimal_mip_bias_and_param_sanitizers() {
    assert_eq!(classify_provider("4.0.2", true), (ProviderKind::Fsr4Int8, "FSR 4.0.2 INT8".into()));
    assert_eq!(classify_provider("4.0.2-INT8", false), (ProviderKind::Fsr4Int8, "FSR 4.0.2-INT8".into()));
    assert_eq!(classify_provider("4.1.2", false), (ProviderKind::Fsr4, "FSR 4.1.2".into()));
    assert_eq!(classify_provider("3.1.6", false), (ProviderKind::Fsr3, "FSR 3.1.6".into()));
    assert_eq!(classify_provider("2.3.4", false), (ProviderKind::Other, "FSR 2.3.4".into()));

    // Auto-promotion picks 4.x when listed behind 3.1.6, and leaves default untouched when 4.x is already first.
    let v3_first = vec![(0x3001_0006, "3.1.6".to_owned()), (0x4000_0002, "4.0.2".to_owned())];
    assert_eq!(non_default_fsr4(&v3_first), Some((0x4000_0002, "4.0.2")));
    let v4_first = vec![(0x4001_0002, "4.1.2".to_owned()), (0x3001_0006, "3.1.6".to_owned())];
    assert_eq!(non_default_fsr4(&v4_first), None);

    // Optimal AMD FidelityFX mip-bias: -log2(output_w / render_w) - 0.5.
    let near = |a: f32, b: f32| assert!((a - b).abs() < 1e-3, "{a} != {b}");
    assert_eq!(optimal_mip_bias([1920, 1080], [1920, 1080]), 0.0);
    near(optimal_mip_bias([1280, 720], [1920, 1080]), -1.084_962_5); // Quality 1.5x
    near(optimal_mip_bias([1129, 635], [1920, 1080]), -1.266_0);     // Balanced 1.7x
    near(optimal_mip_bias([960, 540], [1920, 1080]), -1.5);          // Performance 2.0x

    assert_eq!(sanitize_sharpness(-0.5), 0.0);
    assert_eq!(sanitize_sharpness(0.65), 0.65);
    assert_eq!(sanitize_sharpness(2.0), 1.0);
    assert_eq!(sanitize_sharpness(f32::NAN), 0.0);

    assert_eq!(sanitize_meters(0.0), 1.0);
    assert_eq!(sanitize_meters(-1.0), 1.0);
    assert_eq!(sanitize_meters(f32::INFINITY), 1.0);
    assert_eq!(sanitize_meters(1.0), 1.0);
}

#[test]
fn fsr4_context_refusal_automatically_falls_back_to_fsr3() {
    static FALLBACK_ATTEMPTS: Mutex<Vec<Option<u64>>> = Mutex::new(Vec::new());

    unsafe extern "C" fn create_fail_v4(to: *mut *mut c_void, desc: *mut Header, _: *const c_void) -> u32 {
        let mut override_id = None;
        let mut next = desc;
        while !next.is_null() {
            // SAFETY: chain under test.
            unsafe {
                if (*next).kind == OVERRIDE_VERSION {
                    override_id = Some((*next.cast::<OverrideVersion>()).version_id);
                }
                next = (*next).next;
            }
        }
        FALLBACK_ATTEMPTS.lock().unwrap().push(override_id);
        // Simulate FSR 4 default creation refusal (rc=1) while FSR 3.1.6 (`0x3001_0006`) succeeds!
        if override_id == Some(0x3001_0006) {
            // SAFETY: out pointer under test.
            unsafe { to.write(0x88 as *mut c_void) };
            0
        } else {
            1
        }
    }

    unsafe extern "C" fn noop_destroy(_: *mut *mut c_void, _: *const c_void) -> u32 {
        0
    }

    let _mock = MOCK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(gpu) = Gpu::get() else { return };
    FALLBACK_ATTEMPTS.lock().unwrap().clear();
    let library: &'static Library = Box::leak(Box::new(Library {
        create: create_fail_v4,
        destroy: noop_destroy,
        query,
        dispatch,
        configure,
    }));
    let mut version = Version { header: alone(VERSION), version: 4 << 22 | 2 };
    let desc = Create { header: Header { kind: CREATE, next: &mut version.header }, flags: 1, most: [1128, 632], output: [1920, 1080], message: None };
    // SAFETY: mock description under test.
    let ctx = unsafe { Context::of_version(library, &gpu.device, (&raw const desc).cast(), None) }.expect("must auto-fallback from FSR 4 refusal to FSR 3.1.6");
    assert_eq!(*FALLBACK_ATTEMPTS.lock().unwrap(), vec![None, Some(0x3001_0006)]);
    assert_eq!(ctx.provider, "3.1.6");
    assert_eq!(active_provider().as_deref(), Some("FSR 3.1.6"));
    drop(ctx);
}

#[test]
fn live_gpu_fsr_probe_reports_active_provider_and_optimal_mip_bias() {
    let Some(folder) = std::env::var_os("DARNER_FSR_PATH").map(PathBuf::from).filter(|f| [LIBRARY, UPSCALER].iter().all(|n| f.join(n).is_file())) else {
        return;
    };
    let Some(gpu) = Gpu::get() else { return };
    let library: &'static Library = Box::leak(Box::new(load(&folder).unwrap().0));
    let avail = versions(library, &gpu.device, CREATE);
    assert!(!avail.is_empty(), "loaded FSR DLL must expose at least one upscaler on RX 6950 XT");
    let mut version = Version { header: alone(VERSION), version: 4 << 22 | 2 };
    let desc = Create { header: Header { kind: CREATE, next: &mut version.header }, flags: 1 | 1 << 3, most: [1280, 720], output: [1920, 1080], message: None };
    // SAFETY: live FfxApi context creation on RX 6950 XT.
    let ctx = unsafe { Context::of_version(library, &gpu.device, (&raw const desc).cast(), None) }.expect("live FSR context");
    let (kind, label) = classify_provider(&ctx.provider, false);
    let bias = optimal_mip_bias([1280, 720], [1920, 1080]);
    println!("LIVE RX 6950 XT FSR probe: available={avail:?}, active={label} ({kind:?}), optimal_mip_bias={bias:.3}, reactive={}", ctx.consumes_reactive());
    assert!(matches!(kind, ProviderKind::Fsr3 | ProviderKind::Fsr4 | ProviderKind::Fsr4Int8), "unexpected provider kind: {kind:?}");
    assert!((bias - (-1.085)).abs() < 0.01, "unexpected Quality mip bias: {bias}");
    drop(ctx);
    let complaints = gpu.complaints();
    assert!(complaints.is_empty(), "D3D12 debug complaints on FSR probe: {}", complaints.join(" | "));
}

/// Clock-locked live RX 6950 XT GPU timestamp benchmark comparing `FSR 4.1.2` vs `FSR 3.1.6`
/// across Ultra Quality (`1480x832`), Quality (`1280x720`), and Balanced (`1129x635`) -> `1920x1080`.
/// Run with `HUSTLER_FSR_BENCH=1` + `DARNER_FSR_PATH=... --nocapture --test-threads=1`.
#[test]
fn live_rx6950xt_benchmark_fsr412_vs_fsr316() {
    if std::env::var("HUSTLER_FSR_BENCH").as_deref() != Ok("1") {
        return;
    }
    let Some(folder) = std::env::var_os("DARNER_FSR_PATH")
        .map(PathBuf::from)
        .filter(|f| [LIBRARY, UPSCALER].iter().all(|n| f.join(n).is_file()))
    else {
        panic!("DARNER_FSR_PATH must point to a folder with {LIBRARY} and {UPSCALER}");
    };
    let gpu = Gpu::get().expect("live D3D12 GPU");
    let library: &'static Library = Box::leak(Box::new(load(&folder).unwrap().0));
    let avail = versions(library, &gpu.device, CREATE);
    let freq = unsafe { gpu.queue.GetTimestampFrequency() }.expect("GPU timestamp frequency");
    let ticks_per_ms = freq as f64 / 1000.0;
    println!("=== RX 6950 XT LIVE FSR BENCHMARK (timestamp_freq={freq} Hz, available={avail:?}) ===");

    const CASES: [(&str, [u32; 2], [u32; 2]); 4] = [
        ("1080p UltraQ 1.3x", [1480, 832], [1920, 1080]),
        ("1080p Quality 1.5x", [1280, 720], [1920, 1080]),
        ("1080p Bal 1.7x", [1129, 635], [1920, 1080]),
        ("1440p Quality 1.5x", [1704, 960], [2560, 1440]),
    ];
    const WARMUP: usize = 8;
    const ITERS: usize = 32;

    let mut query_heap: Option<ID3D12QueryHeap> = None;
    unsafe {
        gpu.device
            .CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 2, NodeMask: 0 },
                &mut query_heap,
            )
            .unwrap();
    }
    let query_heap = query_heap.unwrap();
    let readback = committed(&gpu.device, D3D12_HEAP_TYPE_READBACK, 16, D3D12_RESOURCE_FLAG_NONE);
    let mut mapped_ptr = std::ptr::null_mut();
    unsafe { readback.Map(0, None, Some(&mut mapped_ptr)) }.unwrap();
    let ts_ptr = mapped_ptr.cast::<u64>();

    let make_tex = |size, format, flags| generate::texture(&gpu.device, &plain(size, format, flags)).unwrap();
    let exposure = make_tex([1, 1], DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE);
    // Clear exposure to 1.0 via staging buffer.
    let exp_stage = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 256, D3D12_RESOURCE_FLAG_NONE);
    gpu.write_buffer(&exp_stage, 0, &1.0f32.to_le_bytes());
    gpu.copy_rows(&exposure, &exp_stage, DXGI_FORMAT_R32_FLOAT, [1, 1], 256, true);
    gpu.run(|list| unsafe { old(list, &[&exposure], D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON) });

    // Pre-heat GPU clocks (~150 ms of compute/copy work).
    let heat_src = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 64 << 20, D3D12_RESOURCE_FLAG_NONE);
    let heat_dst = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 64 << 20, D3D12_RESOURCE_FLAG_NONE);
    for _ in 0..3 {
        gpu.run(|list| unsafe {
            for _ in 0..64 {
                list.CopyBufferRegion(&heat_dst, 0, &heat_src, 0, 64 << 20);
            }
        });
    }

    for (label, render, out_size) in CASES {
        let out = make_tex(out_size, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let color = make_tex(render, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_NONE);
        let depth = {
            let mut r: Option<ID3D12Resource> = None;
            let d = plain(render, DXGI_FORMAT_R32G8X24_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
            let clear = D3D12_CLEAR_VALUE { Format: DXGI_FORMAT_D32_FLOAT_S8X24_UINT, Anonymous: D3D12_CLEAR_VALUE_0 { DepthStencil: D3D12_DEPTH_STENCIL_VALUE { Depth: 0.05, Stencil: 0 } } };
            let dev10: ID3D12Device10 = gpu.device.cast().unwrap();
            unsafe { dev10.CreateCommittedResource3(&D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &d, D3D12_BARRIER_LAYOUT_COMMON, Some(&clear), None, None, &mut r) }.unwrap();
            r.unwrap()
        };
        let vectors = make_tex(render, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE);
        let mask = make_tex(render, DXGI_FORMAT_R8_UNORM, D3D12_RESOURCE_FLAG_NONE);

        // Initialize depth cleanly via DSV clear.
        let dsv_heap: ID3D12DescriptorHeap = unsafe {
            gpu.device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_DSV, NumDescriptors: 1, ..Default::default() })
                .unwrap()
        };
        let dsv = unsafe { dsv_heap.GetCPUDescriptorHandleForHeapStart() };
        let dsv_desc = D3D12_DEPTH_STENCIL_VIEW_DESC { Format: DXGI_FORMAT_D32_FLOAT_S8X24_UINT, ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2D, ..Default::default() };
        unsafe { gpu.device.CreateDepthStencilView(&depth, Some(&dsv_desc), dsv) };
        gpu.run(|list| unsafe {
            old(list, &[&depth], D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_DEPTH_WRITE);
            list.ClearDepthStencilView(dsv, D3D12_CLEAR_FLAG_DEPTH, 0.05, 0, None);
            old(list, &[&depth], D3D12_RESOURCE_STATE_DEPTH_WRITE, D3D12_RESOURCE_STATE_COMMON);
        });

        for want in ["4.1.2", "3.1.6"] {
            if resolve_version(want, &avail).is_none() {
                println!("  {label} ({render:?} -> {out_size:?}) FSR {want}: NOT AVAILABLE");
                continue;
            }
            let mut version = Version { header: alone(VERSION), version: 4 << 22 | 2 };
            let desc = Create { header: Header { kind: CREATE, next: &mut version.header }, flags: 1 | (1 << 3) | (1 << 5), most: render, output: out_size, message: None };
            // SAFETY: live FfxApi context creation for benchmark.
            let mut ctx = unsafe { Context::of_version(library, &gpu.device, (&raw const desc).cast(), Some(want)) }.unwrap();
            let mut picture: Picture = unsafe { std::mem::zeroed() };
            (picture.header.kind, picture.render, picture.output) = (0x1_0001, render, out_size);
            (picture.vectors, picture.milliseconds, picture.pre_exposure) = ([1.0, 1.0], 16.67, 1.0);
            (picture.planes, picture.fov, picture.meters) = ([f32::MAX, 0.05], 1.0, 1.0);

            let mut samples_ms = Vec::with_capacity(ITERS);
            for i in 0..(WARMUP + ITERS) {
                picture.reset = u8::from(i == 0);
                // Halton jitter cycle.
                let jx = ((i % 16) as f32 / 16.0) - 0.5;
                let jy = (((i * 3) % 16) as f32 / 16.0) - 0.5;
                picture.jitter = [jx, jy];
                gpu.run(|list| {
                    let reads = [&color, &depth, &vectors, &exposure, &mask];
                    turn(list, &out, Is::Home, Is::Written);
                    reads.iter().for_each(|t| turn(list, t, Is::Home, Is::Read));
                    let reactive = if ctx.consumes_reactive() { Some(&mask) } else { None };
                    let textures = [Some(&color), Some(&depth), Some(&vectors), Some(&exposure), reactive, None, Some(&out)];
                    unsafe { list.EndQuery(&query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 0) };
                    unsafe { ctx.record(list, (&raw const picture).cast(), textures, 0.2) }.unwrap();
                    unsafe {
                        list.EndQuery(&query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                        list.ResolveQueryData(&query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &readback, 0);
                    }
                    reads.iter().for_each(|t| turn(list, t, Is::Read, Is::Home));
                    turn(list, &out, Is::Written, Is::Home);
                });
                if i >= WARMUP {
                    let (t0, t1) = unsafe { (ts_ptr.add(0).read_volatile(), ts_ptr.add(1).read_volatile()) };
                    samples_ms.push(t1.saturating_sub(t0) as f64 / ticks_per_ms);
                }
            }
            samples_ms.sort_by(f64::total_cmp);
            let min = samples_ms[0];
            let p50 = samples_ms[samples_ms.len() / 2];
            let p90 = samples_ms[(samples_ms.len() * 9) / 10];
            let mean = samples_ms.iter().sum::<f64>() / samples_ms.len() as f64;
            println!(
                "  {label:<18} ({}x{} -> {}x{}) FSR {:<5} [reactive={}]: min={min:.3} ms | p50={p50:.3} ms | mean={mean:.3} ms | p90={p90:.3} ms",
                render[0],
                render[1],
                out_size[0],
                out_size[1],
                ctx.provider,
                ctx.consumes_reactive(),
            );
            drop(ctx);
        }
    }
}

#[test]
fn sanitizers_guard_jitter_planes_stall_reset_force_reset_and_exposure_overrides() {
    assert_eq!(sanitize_jitter([0.25, -0.375]), [0.25, -0.375]);
    assert_eq!(sanitize_jitter([f32::NAN, f32::INFINITY]), [0.0, 0.0]);
    assert_eq!(sanitize_jitter([-3.5, 4.2]), [-1.0, 1.0]);

    // Finite context replaces +inf / f32::MAX with near/EPSILON so AMD never divides by zero on sky depth.
    assert_eq!(sanitize_camera_planes([10_000.0, 0.15], FarPlane::Finite), [10_000.0, 0.15]);
    assert_eq!(sanitize_camera_planes([f32::MAX, 0.15], FarPlane::Finite), [0.15 / f32::EPSILON, 0.15]);
    assert_eq!(sanitize_camera_planes([f32::INFINITY, 0.15], FarPlane::Finite), [0.15 / f32::EPSILON, 0.15]);
    assert_eq!(sanitize_camera_planes([f32::INFINITY, 0.15], FarPlane::Infinite), [f32::MAX, 0.15]);
    assert_eq!(sanitize_camera_planes([0.5, 0.5], FarPlane::Finite), [0.5, DEFAULT_NEAR_PLANE]);
    assert_eq!(sanitize_camera_planes([-1.0, f32::NAN], FarPlane::Finite), [DEFAULT_NEAR_PLANE, DEFAULT_NEAR_PLANE / f32::EPSILON]);

    assert!(!parse_without_auto_exposure(None));
    assert!(!parse_without_auto_exposure(Some("1")));
    assert!(parse_without_auto_exposure(Some("0")));
    assert!(parse_without_auto_exposure(Some(" off ")));
    assert_eq!(parse_pre_exposure_override(None), None);
    assert_eq!(parse_pre_exposure_override(Some("0.5")), Some(0.5));
    assert_eq!(parse_pre_exposure_override(Some("0")), None);
    assert_eq!(parse_pre_exposure_override(Some("-1.0")), None);

    // Mock dispatch verifies: frame 0 resets, stall > 250 ms resets, force_reset resets, jitter & finite planes sanitized.
    static SEEN_FULL: Mutex<Vec<([f32; 2], [f32; 2], f32, u8)>> = Mutex::new(Vec::new());
    unsafe extern "C" fn capture_full(_: *mut *mut c_void, desc: *const Header) -> u32 {
        // SAFETY: mock dispatch struct.
        let p = unsafe { &*desc.cast::<Picture>() };
        SEEN_FULL.lock().unwrap().push((p.jitter, p.planes, p.milliseconds, p.reset));
        0
    }
    let _mock = MOCK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(gpu) = Gpu::get() else { return };
    let library: &'static Library = Box::leak(Box::new(Library { create, destroy, query, dispatch: capture_full, configure }));
    // Finite context (`DEPTH_INFINITE` not set).
    let desc = Create { header: alone(CREATE), flags: 1 | (1 << 3) | (1 << 5), most: [64, 32], output: [128, 64], message: None };
    // SAFETY: mock create desc.
    let mut ctx = unsafe { Context::of(library, &gpu.device, (&raw const desc).cast()) }.unwrap();
    let [color, out] = [[64, 32], [128, 64]].map(|size| texture(&gpu.device, size, DXGI_FORMAT_R16G16B16A16_FLOAT).unwrap());
    // SAFETY: zeroed POD struct.
    let mut picture: Picture = unsafe { std::mem::zeroed() };
    (picture.header.kind, picture.render, picture.output) = (0x1_0001, [64, 32], [128, 64]);
    (picture.vectors, picture.pre_exposure, picture.fov, picture.meters) = ([1.0, 1.0], 1.0, 1.0, 1.0);
    SEEN_FULL.lock().unwrap().clear();
    gpu.run(|list| {
        // Frame 0: fresh context -> reset=1; infinite far plane sanitized for finite context; NaN jitter -> 0.
        picture.jitter = [f32::NAN, 0.25];
        picture.planes = [f32::MAX, 0.15];
        picture.milliseconds = 16.67;
        picture.reset = 0;
        unsafe { ctx.record_with_reset(list, (&raw const picture).cast(), [Some(&color), None, None, None, None, None, Some(&out)], 0.0, false) }.unwrap();
        // Frame 1: steady normal frame -> reset=0.
        picture.jitter = [0.125, -0.25];
        picture.planes = [10_000.0, 0.15];
        unsafe { ctx.record_with_reset(list, (&raw const picture).cast(), [Some(&color), None, None, None, None, None, Some(&out)], 0.0, false) }.unwrap();
        // Frame 2: pause/Alt+Tab stall (`500 ms > 250 ms`) -> clamped to 250 ms AND forces reset=1!
        picture.milliseconds = 500.0;
        unsafe { ctx.record_with_reset(list, (&raw const picture).cast(), [Some(&color), None, None, None, None, None, Some(&out)], 0.0, false) }.unwrap();
        // Frame 3: external camera cut (`force_reset = true`) at steady frame_ms -> reset=1!
        picture.milliseconds = 16.67;
        unsafe { ctx.record_with_reset(list, (&raw const picture).cast(), [Some(&color), None, None, None, None, None, Some(&out)], 0.0, true) }.unwrap();
        // Frame 4: steady again -> reset=0.
        unsafe { ctx.record_with_reset(list, (&raw const picture).cast(), [Some(&color), None, None, None, None, None, Some(&out)], 0.0, false) }.unwrap();
    });
    let seen = SEEN_FULL.lock().unwrap().clone();
    assert_eq!(seen.len(), 5);
    assert_eq!(seen[0], ([0.0, 0.25], [0.15 / f32::EPSILON, 0.15], 16.67, 1));
    assert_eq!(seen[1], ([0.125, -0.25], [10_000.0, 0.15], 16.67, 0));
    assert_eq!(seen[2], ([0.125, -0.25], [10_000.0, 0.15], 250.0, 1));
    assert_eq!(seen[3], ([0.125, -0.25], [10_000.0, 0.15], 16.67, 1));
    assert_eq!(seen[4], ([0.125, -0.25], [10_000.0, 0.15], 16.67, 0));
}

/// Live RX 6950 XT ghost-trail audit across `FSR 4.1.2` (`AVffxProvider_FSR4_Int8_Navi2`) and `FSR 3.1.6`:
/// 1) Verifies `ffxQuery(ctx, 0x1_0005)` jitter offsets are valid non-zero Halton phases.
/// 2) Proves camera-cut (`force_reset = true`) and stall (`frame_ms = 500 ms`) resets eliminate temporal
///    bleed when jumping from bright Scene A to dark Scene B at identical FOV (`engine_reset = 0`).
/// 3) Measures trailing-edge residual on a moving shadow edge over a static road (`mv = 0`) and rotating
///    wheel spokes for direct `4.1.2` vs `3.1.6` comparison under `HUSTLER_D3D_DEBUG=1`.
#[test]
fn live_fsr_upscaler_ghost_trail_audit_cuts_stalls_shadows_and_jitter_query() {
    let Some(folder) = std::env::var_os("DARNER_FSR_PATH")
        .map(PathBuf::from)
        .filter(|f| [LIBRARY, UPSCALER].iter().all(|n| f.join(n).is_file()))
    else {
        return;
    };
    let Some(gpu) = Gpu::get() else { return };
    let library: &'static Library = Box::leak(Box::new(load(&folder).unwrap().0));
    let avail = versions(library, &gpu.device, CREATE);

    const SMALL: [u32; 2] = [640, 360];
    const LARGE: [u32; 2] = [1280, 720];
    let format = DXGI_FORMAT_R16G16B16A16_FLOAT;
    let make_tex = |size, fmt, flags| generate::texture(&gpu.device, &plain(size, fmt, flags)).unwrap();
    let buffer = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, u64::from(LARGE[0] * 8 * LARGE[1]), D3D12_RESOURCE_FLAG_NONE);
    let filled = |t: &ID3D12Resource, size: [u32; 2], pitch: u32, fmt, value: &dyn Fn(u32, u32) -> Vec<u8>| {
        let rows = (0..size[1]).flat_map(|y| {
            let mut row: Vec<u8> = (0..size[0]).flat_map(|x| value(x, y)).collect();
            row.resize(pitch as usize, 0);
            row
        });
        gpu.write_buffer(&buffer, 0, &rows.collect::<Vec<u8>>());
        gpu.copy_rows(t, &buffer, fmt, size, pitch, true);
        // SAFETY: open list, live texture.
        gpu.run(|list| unsafe { old(list, &[t], D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON) });
    };
    let f16_to_f32 = |bits: u16| -> f32 {
        let sign = u32::from(bits >> 15) << 31;
        let exp = u32::from((bits >> 10) & 0x1F);
        let mant = u32::from(bits & 0x3FF);
        match exp {
            0 => f32::from_bits(sign) + (mant as f32) * 2.0f32.powi(-24),
            31 => f32::from_bits(sign | (0xFF << 23) | (mant << 13)),
            _ => f32::from_bits(sign | ((exp + 112) << 23) | (mant << 13)),
        }
    };
    let f32_to_f16 = |v: f32| -> u16 {
        let b = v.to_bits();
        let sign = ((b >> 16) & 0x8000) as u16;
        let exp = ((b >> 23) & 0xFF) as i32 - 112;
        if exp <= 0 { sign } else { sign | ((exp as u16) << 10) | ((b >> 13) & 0x3FF) as u16 }
    };

    let color = make_tex(SMALL, format, D3D12_RESOURCE_FLAG_NONE);
    let depth = make_tex(SMALL, DXGI_FORMAT_R32_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
    let vectors = make_tex(SMALL, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE);
    let out = make_tex(LARGE, format, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
    filled(&depth, SMALL, SMALL[0] * 4, DXGI_FORMAT_R32_FLOAT, &|_, _| 0.05f32.to_le_bytes().to_vec());
    filled(&vectors, SMALL, SMALL[0] * 4, DXGI_FORMAT_R16G16_FLOAT, &|_, _| vec![0u8; 4]);

    let mut targets: Vec<&str> = vec!["4.1.2"];
    if avail.iter().any(|(_, n)| n == "3.1.6") {
        targets.push("3.1.6");
    }
    for want in targets {
        if resolve_version(want, &avail).is_none() {
            continue;
        }
        let mut version = Version { header: alone(VERSION), version: 4 << 22 | 2 };
        let desc = Create { header: Header { kind: CREATE, next: &mut version.header }, flags: 1 | (1 << 3) | (1 << 5), most: SMALL, output: LARGE, message: None };
        let mut ctx = unsafe { Context::of_version(library, &gpu.device, (&raw const desc).cast(), Some(want)) }.unwrap();

        // 1. Verify live `ffxQuery(ctx, 0x1_0005)` jitter offsets across 8 phases.
        let mut phases = 0i32;
        let mut q_phases = [0x1_0004u64, 0, u64::from(SMALL[0]) | (u64::from(LARGE[0]) << 32), &raw mut phases as u64];
        assert_eq!(unsafe { ctx.query(q_phases.as_mut_ptr().cast()) }, Some(0));
        let mut jitters = Vec::new();
        for idx in 0..8i32 {
            let (mut jx, mut jy) = (0.0f32, 0.0f32);
            let mut q_off = [0x1_0005u64, 0, u64::from(idx as u32) | (u64::from(phases as u32) << 32), &raw mut jx as u64, &raw mut jy as u64];
            assert_eq!(unsafe { ctx.query(q_off.as_mut_ptr().cast()) }, Some(0));
            assert!(jx.is_finite() && jy.is_finite() && jx.abs() <= 0.5 && jy.abs() <= 0.5);
            jitters.push((jx, jy));
        }
        assert!(jitters.iter().any(|&(x, y)| x.abs() > 0.05 || y.abs() > 0.05), "FSR {want} jitter offsets must be non-zero: {jitters:?}");

        let read_mid_row = || -> Vec<f32> {
            gpu.copy_rows(&out, &buffer, format, LARGE, LARGE[0] * 8, false);
            let row = gpu.read_buffer(&buffer, u64::from(LARGE[0] * 8 * 360), u64::from(LARGE[0] * 8));
            row.chunks_exact(8).map(|px| f16_to_f32(u16::from_le_bytes([px[0], px[1]]))).collect()
        };

        let mut picture: Picture = unsafe { std::mem::zeroed() };
        (picture.header.kind, picture.render, picture.output) = (0x1_0001, SMALL, LARGE);
        (picture.vectors, picture.milliseconds, picture.pre_exposure) = ([1.0, 1.0], 16.67, 1.0);
        (picture.planes, picture.fov, picture.meters) = ([10_000.0, 0.15], 54.0f32.to_radians(), 1.0);

        let mut run_cut_case = |ctx: &mut Context, use_force_reset: bool, stall_ms: f32| -> f32 {
            // Prime 6 frames with bright bar (`0.80`) at x=160..220 over `0.15` background.
            let bright = f32_to_f16(0.80);
            let bg = f32_to_f16(0.15);
            let dark = f32_to_f16(0.10);
            filled(&color, SMALL, SMALL[0] * 8, format, &|x, y| {
                let v = if (160..220).contains(&x) && (100..260).contains(&y) { bright } else { bg };
                [v, v, v, 0x3C00].into_iter().flat_map(u16::to_le_bytes).collect()
            });
            for f in 0..6usize {
                picture.jitter = [jitters[f % 8].0, jitters[f % 8].1];
                picture.milliseconds = 16.67;
                picture.reset = u8::from(f == 0);
                gpu.run(|list| {
                    let reads = [&color, &depth, &vectors];
                    turn(list, &out, Is::Home, Is::Written);
                    reads.iter().for_each(|t| turn(list, t, Is::Home, Is::Read));
                    unsafe { ctx.record_with_reset(list, (&raw const picture).cast(), [Some(&color), Some(&depth), Some(&vectors), None, None, None, Some(&out)], 0.0, false) }.unwrap();
                    reads.iter().for_each(|t| turn(list, t, Is::Read, Is::Home));
                    turn(list, &out, Is::Written, Is::Home);
                });
            }
            // Frame 6: abrupt camera cut / post-stall scene to textured high-contrast vertical stripes (`0.10` / `0.80`),
            // so the 3x3 neighborhood clamp box spans `[0.10, 0.80]` — matching real buildings/foliage where un-reset
            // history bleeds right through the spatial clamp!
            filled(&color, SMALL, SMALL[0] * 8, format, &|x, _| {
                let v = if (x / 2) % 2 == 0 { dark } else { bright };
                [v, v, v, 0x3C00].into_iter().flat_map(u16::to_le_bytes).collect()
            });
            picture.jitter = [jitters[6].0, jitters[6].1];
            picture.milliseconds = stall_ms;
            picture.reset = 0;
            gpu.run(|list| {
                let reads = [&color, &depth, &vectors];
                turn(list, &out, Is::Home, Is::Written);
                reads.iter().for_each(|t| turn(list, t, Is::Home, Is::Read));
                unsafe { ctx.record_with_reset(list, (&raw const picture).cast(), [Some(&color), Some(&depth), Some(&vectors), None, None, None, Some(&out)], 0.0, use_force_reset) }.unwrap();
                reads.iter().for_each(|t| turn(list, t, Is::Read, Is::Home));
                turn(list, &out, Is::Written, Is::Home);
            });
            let row = read_mid_row();
            // Compare dark-stripe pixels INSIDE the old bright bar (`x=340..420`) against identical dark-stripe pixels
            // OUTSIDE the old bright bar (`x=100..180`) so any spatial upscaling ringing cancels out completely!
            let mean_dark_in = |start: usize, end: usize| -> f32 {
                let mut sum = 0.0f32;
                let mut n = 0usize;
                for x in start..end {
                    if ((x / 2) / 2) % 2 == 0 && (x % 4 == 1 || x % 4 == 2) {
                        sum += row[x];
                        n += 1;
                    }
                }
                sum / n.max(1) as f32
            };
            (mean_dark_in(340, 420) - mean_dark_in(100, 180)).abs()
        };

        let bleed_no_reset = run_cut_case(&mut ctx, false, 16.67);
        let bleed_force_reset = run_cut_case(&mut ctx, true, 16.67);
        let bleed_stall_auto_reset = run_cut_case(&mut ctx, false, 500.0);

        // 3. Moving shadow edge on static road (`mv = 0`, dark shadow 0.05 shifting +4 render px/frame over 0.35 sunlit road).
        let road = f32_to_f16(0.35);
        let shadow = f32_to_f16(0.05);
        for f in 0..8usize {
            let sx = 180 + (f as u32) * 4;
            filled(&color, SMALL, SMALL[0] * 8, format, &|x, y| {
                let v = if (sx..sx + 30).contains(&x) && (120..240).contains(&y) { shadow } else { road };
                [v, v, v, 0x3C00].into_iter().flat_map(u16::to_le_bytes).collect()
            });
            picture.jitter = [jitters[f % 8].0, jitters[f % 8].1];
            picture.milliseconds = 16.67;
            picture.reset = u8::from(f == 0);
            gpu.run(|list| {
                let reads = [&color, &depth, &vectors];
                turn(list, &out, Is::Home, Is::Written);
                reads.iter().for_each(|t| turn(list, t, Is::Home, Is::Read));
                unsafe { ctx.record_with_reset(list, (&raw const picture).cast(), [Some(&color), Some(&depth), Some(&vectors), None, None, None, Some(&out)], 0.0, false) }.unwrap();
                reads.iter().for_each(|t| turn(list, t, Is::Read, Is::Home));
                turn(list, &out, Is::Written, Is::Home);
            });
        }
        let shadow_row = read_mid_row();
        // Frame 7 shadow sits at render x=208..238 -> display x=416..476; trailing revealed road is at x=396..414!
        let trail_min = shadow_row[396..412].iter().copied().fold(1.0f32, f32::min);
        let shadow_trail_drop = (0.35 - trail_min).max(0.0);

        println!(
            "FSR ({}) GHOST AUDIT: phases={phases}, cut_bleed(no_reset={bleed_no_reset:.4}, force_reset={bleed_force_reset:.4}, stall_500ms_auto={bleed_stall_auto_reset:.4}), moving_shadow_trail_drop={shadow_trail_drop:.4}",
            ctx.provider,
        );
        assert!(bleed_force_reset < 0.02, "FSR {} camera-cut force_reset must eliminate ghost bleed ({bleed_force_reset:.4})", ctx.provider);
        assert!(bleed_stall_auto_reset < 0.02, "FSR {} stall >250ms auto-reset must eliminate ghost bleed ({bleed_stall_auto_reset:.4})", ctx.provider);
        drop(ctx);
    }

    // Check whether RX 6950 XT supports UAV on R9G9B9E5_SHAREDEXP (f67) and log result cleanly.
    let mut fs_data = D3D12_FEATURE_DATA_FORMAT_SUPPORT { Format: DXGI_FORMAT_R9G9B9E5_SHAREDEXP, ..Default::default() };
    let ok = unsafe { gpu.device.CheckFeatureSupport(D3D12_FEATURE_FORMAT_SUPPORT, (&raw mut fs_data).cast(), size_of::<D3D12_FEATURE_DATA_FORMAT_SUPPORT>() as u32) }.is_ok();
    println!("R9G9B9E5_SHAREDEXP format support: ok={ok}, Support1={:#x}, Support2={:#x}", fs_data.Support1.0, fs_data.Support2.0);

    let complaints = gpu.complaints();
    assert!(complaints.is_empty(), "D3D12 debug complaints on FSR ghost audit: {}", complaints.join(" | "));
}

/// Live RX 6950 XT sharpness pixel-delta audit across `FSR 4.1.2` (`AVffxProvider_FSR4_Int8_Navi2`) and `FSR 3.1.6`:
/// Compares steady-state output edge contrast at `sharpness = 0.0` vs `sharpness = 0.8` on a sub-maximal step
/// (`0.25 -> 0.50`, matching `sharpen_tests.rs`) so internal FfxApi RCAS activation is empirically quantified.
#[test]
fn live_fsr_sharpness_pixel_delta_audit_412_and_316() {
    let Some(folder) = std::env::var_os("DARNER_FSR_PATH")
        .map(PathBuf::from)
        .filter(|f| [LIBRARY, UPSCALER].iter().all(|n| f.join(n).is_file()))
    else {
        return;
    };
    let Some(gpu) = Gpu::get() else { return };
    let library: &'static Library = Box::leak(Box::new(load(&folder).unwrap().0));
    let avail = versions(library, &gpu.device, CREATE);

    const SMALL: [u32; 2] = [320, 180];
    const LARGE: [u32; 2] = [640, 360];
    let format = DXGI_FORMAT_R16G16B16A16_FLOAT;
    let make_tex = |size, fmt, flags| generate::texture(&gpu.device, &plain(size, fmt, flags)).unwrap();
    let buffer = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, u64::from(LARGE[0] * 8 * LARGE[1]), D3D12_RESOURCE_FLAG_NONE);
    let f16_to_f32 = |bits: u16| -> f32 {
        let sign = u32::from(bits >> 15) << 31;
        let exp = u32::from((bits >> 10) & 0x1F);
        let mant = u32::from(bits & 0x3FF);
        match exp {
            0 => f32::from_bits(sign) + (mant as f32) * 2.0f32.powi(-24),
            31 => f32::from_bits(sign | (0xFF << 23) | (mant << 13)),
            _ => f32::from_bits(sign | ((exp + 112) << 23) | (mant << 13)),
        }
    };

    let color = make_tex(SMALL, format, D3D12_RESOURCE_FLAG_NONE);
    let depth = make_tex(SMALL, DXGI_FORMAT_R32_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
    let vectors = make_tex(SMALL, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE);
    let out = make_tex(LARGE, format, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);

    let fill = |t: &ID3D12Resource, size: [u32; 2], pitch: u32, fmt, value: &dyn Fn(u32, u32) -> Vec<u8>| {
        let rows: Vec<u8> = (0..size[1])
            .flat_map(|y| {
                let mut row: Vec<u8> = (0..size[0]).flat_map(|x| value(x, y)).collect();
                row.resize(pitch as usize, 0);
                row
            })
            .collect();
        gpu.write_buffer(&buffer, 0, &rows);
        gpu.copy_rows(t, &buffer, fmt, size, pitch, true);
        gpu.run(|list| unsafe { old(list, &[t], D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON) });
    };

    // Sub-maximal HDR step (0.25 left, 0.50 right, plus fine 2px vertical bars at x=220..260) so RCAS has full headroom.
    let (low, high, one) = (0x3400u16, 0x3800u16, 0x3C00u16);
    fill(&color, SMALL, SMALL[0] * 8, format, &|x, _| {
        let v = if (220..260).contains(&x) {
            if (x / 2) % 2 == 0 { low } else { high }
        } else if x >= 160 {
            high
        } else {
            low
        };
        [v, v, v, one].into_iter().flat_map(u16::to_le_bytes).collect()
    });
    fill(&depth, SMALL, SMALL[0] * 4, DXGI_FORMAT_R32_FLOAT, &|_, _| 0.05f32.to_le_bytes().to_vec());
    fill(&vectors, SMALL, SMALL[0] * 4, DXGI_FORMAT_R16G16_FLOAT, &|_, _| vec![0u8; 4]);

    let read_mid_row = || -> Vec<f32> {
        gpu.copy_rows(&out, &buffer, format, LARGE, LARGE[0] * 8, false);
        let row = gpu.read_buffer(&buffer, u64::from(LARGE[0] * 8 * (LARGE[1] / 2)), u64::from(LARGE[0] * 8));
        row.chunks_exact(8).map(|px| f16_to_f32(u16::from_le_bytes([px[0], px[1]]))).collect()
    };

    for want in ["4.1.2", "3.1.6"] {
        if resolve_version(want, &avail).is_none() {
            continue;
        }
        let run_sharp = |sharp: f32| -> (String, Vec<f32>) {
            let mut version = Version { header: alone(VERSION), version: 4 << 22 | 2 };
            let desc = Create { header: Header { kind: CREATE, next: &mut version.header }, flags: 1 | (1 << 3) | (1 << 5), most: SMALL, output: LARGE, message: None };
            let mut ctx = unsafe { Context::of_version(library, &gpu.device, (&raw const desc).cast(), Some(want)) }.unwrap();
            let mut picture: Picture = unsafe { std::mem::zeroed() };
            (picture.header.kind, picture.render, picture.output) = (0x1_0001, SMALL, LARGE);
            (picture.vectors, picture.milliseconds, picture.pre_exposure) = ([1.0, 1.0], 16.67, 1.0);
            (picture.planes, picture.fov, picture.meters) = ([10_000.0, 0.15], 54.0f32.to_radians(), 1.0);

            let halton_1d = |mut index: i32, base: i32| -> f32 {
                let (mut part, mut sum) = (1.0f32, 0.0f32);
                while index > 0 {
                    part /= base as f32;
                    sum += part * (index % base) as f32;
                    index /= base;
                }
                sum
            };
            for f in 0..8usize {
                let jx = (halton_1d((f as i32) + 1, 2) - 0.5) * 0.5;
                let jy = (halton_1d((f as i32) + 1, 3) - 0.5) * 0.5;
                picture.jitter = [jx, jy];
                picture.reset = u8::from(f == 0);
                gpu.run(|list| {
                    let reads = [&color, &depth, &vectors];
                    turn(list, &out, Is::Home, Is::Written);
                    reads.iter().for_each(|t| turn(list, t, Is::Home, Is::Read));
                    unsafe { ctx.record_with_reset(list, (&raw const picture).cast(), [Some(&color), Some(&depth), Some(&vectors), None, None, None, Some(&out)], sharp, false) }.unwrap();
                    reads.iter().for_each(|t| turn(list, t, Is::Read, Is::Home));
                    turn(list, &out, Is::Written, Is::Home);
                });
            }
            (ctx.provider.clone(), read_mid_row())
        };

        let (prov, row_off) = run_sharp(0.0);
        let (_, row_on) = run_sharp(0.8);
        let max_delta = row_off.iter().zip(&row_on).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        let edge_span_off = row_off[316..=324].iter().copied().fold(0.0f32, f32::max)
            - row_off[316..=324].iter().copied().fold(f32::MAX, f32::min);
        let edge_span_on = row_on[316..=324].iter().copied().fold(0.0f32, f32::max)
            - row_on[316..=324].iter().copied().fold(f32::MAX, f32::min);
        println!(
            "FSR ({prov}) SHARPNESS AUDIT (0.0 vs 0.8): max_pixel_delta={max_delta:.6}, edge_span(0.0={edge_span_off:.5}, 0.8={edge_span_on:.5})"
        );
        // Both FSR 4.1.2 INT8 (`AVffxProvider_FSR4_Int8_Navi2`) and FSR 3.1.6 execute internal RCAS when `picture.sharpen == 1`.
        assert!(
            max_delta > 0.01 && edge_span_on > edge_span_off + 0.005,
            "FSR {prov} expected active internal RCAS sharpening on 0.0 -> 0.8 (max_delta={max_delta}, span {edge_span_off} -> {edge_span_on})"
        );
    }

    let complaints = gpu.complaints();
    assert!(complaints.is_empty(), "D3D12 debug complaints on FSR sharpness audit: {}", complaints.join(" | "));
}
