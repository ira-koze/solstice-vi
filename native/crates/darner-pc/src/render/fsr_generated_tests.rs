//! What the library gets for a frame: one of our own keeps it. And AMD's, where a folder with it is named.
use std::sync::{Arc, Mutex};

use super::super::super::generate::{self, Copies, plain};
use super::super::super::testgpu::{Gpu, committed};
use super::*;

const OF: For = For { size: [128, 64], format: DXGI_FORMAT_R10G10B10A2_UNORM, render: [64, 32] };

/// What was called, in order: the kind, the frame's number, whether it begins anew.
static CALLS: Mutex<Vec<(u64, u64, bool)>> = Mutex::new(Vec::new());
/// The textures of a frame: which, its format and what it is at.
static TEXTURES: Mutex<Vec<(usize, u32, u32)>> = Mutex::new(Vec::new());
static GONE: AtomicU64 = AtomicU64::new(0);

unsafe extern "C" fn create(to: *mut *mut c_void, desc: *mut Header, _: *const c_void) -> u32 {
    // SAFETY: the chain under test, and the place for the answer.
    unsafe {
        let create = &*desc.cast::<Create>();
        assert_eq!((create.header.kind, create.display, create.render, create.format), (0x2_0001, OF.size, OF.render, 17));
        if create.flags & HDR != 0 {
            return 3;
        }
        let version = &*create.header.next.cast::<Version>();
        assert_eq!((version.header.kind, version.version), (0x2_000E, 0x100_0002));
        let backend = &*version.header.next.cast::<Backend>();
        assert!(backend.header.kind == BACKEND && !backend.device.is_null() && backend.header.next.is_null());
        to.write(0x55 as *mut c_void);
    }
    0
}

unsafe extern "C" fn destroy(context: *mut *mut c_void, _: *const c_void) -> u32 {
    // SAFETY: what was given out above.
    GONE.fetch_add(unsafe { *context } as u64, Relaxed);
    0
}

unsafe extern "C" fn query(_: *mut *mut c_void, _: *mut Header) -> u32 {
    2
}

unsafe extern "C" fn configure(context: *mut *mut c_void, desc: *const Header) -> u32 {
    // SAFETY: a description under test.
    let of = unsafe { &*desc.cast::<Configure>() };
    // SAFETY: what was given out above.
    assert_eq!(unsafe { *context } as usize, 0x55);
    assert!(of.enabled && !of.aside && !of.only_generated && of.without_interface == NONE && of.calls.iter().all(|c| c.is_null()));
    assert_eq!((of.swap_chain as usize, of.flags, of.part), (0x99, NO_SWAP_CHAIN, [0, 0, 128, 64]));
    CALLS.lock().unwrap().push((of.header.kind, of.frame, false));
    0
}

unsafe extern "C" fn dispatch(_: *mut *mut c_void, desc: *const Header) -> u32 {
    let named = |t: &Named| (t.resource as usize, t.format, t.state);
    // SAFETY: a description under test, by its kind.
    unsafe {
        match (*desc).kind {
            PREPARE => {
                let of = &*desc.cast::<Prepare>();
                assert_eq!((of.flags, of.render, of.jitter, of.vectors_scale), (NO_SWAP_CHAIN, OF.render, [0.25, -0.5], [1.0, 32.0]));
                assert_eq!((of.planes, of.fov, of.milliseconds, of.at, of.forward), ([900.0, 0.2], 1.0, 20.0, [3.0, 0.0, 0.0], [0.0, 0.0, -1.0]));
                TEXTURES.lock().unwrap().extend([named(&of.depth), named(&of.vectors)]);
                CALLS.lock().unwrap().push((PREPARE, of.frame, of.reset));
            }
            GENERATE => {
                let of = &*desc.cast::<Generate>();
                assert_eq!((of.count, of.colours, of.part), (1, SRGB, [0, 0, 128, 64]));
                assert!(of.into[1..].iter().all(|t| *t == NONE));
                TEXTURES.lock().unwrap().extend([named(&of.picture), named(&of.into[0])]);
                CALLS.lock().unwrap().push((GENERATE, of.frame, of.reset));
                // (The third frame's picture is refused.)
                return if of.frame == 2 { 7 } else { 0 };
            }
            kind => panic!("{kind:#x}"),
        }
    }
    0
}

fn said() -> Said {
    Said { render: OF.render, vectors_size: OF.render, vectors_scale: [0.0, 32.0], jitter: [0.25, -0.5], ..generate::tests::SAID_SMALL }
}

#[test]
fn a_context_is_marked_with_what_its_pictures_are_like() {
    let (sdr, hdr) = (DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT);
    assert_eq!(marks(&said(), sdr, false), DEPTH_INVERTED);
    assert_eq!(marks_with(&said(), true, sdr, false), DEPTH_INVERTED | DEPTH_INFINITE);
    assert_eq!(marks(&Said { vectors_size: OF.size, vectors_jittered: true, inverted: false, ..said() }, sdr, true), VECTORS_AT_OUTPUT | VECTORS_JITTERED | HDR);
    assert_eq!(marks_with(&said(), true, hdr, true), DEPTH_INVERTED | DEPTH_INFINITE | HDR);
    assert_eq!(marks(&said(), hdr, true), DEPTH_INVERTED | HDR);
    // Ten bits are PQ only on a screen in HDR; eight never are.
    assert_eq!(colours(sdr, true), (PQ, [0.0, 10_000.0]));
    assert_eq!(colours(sdr, false), (SRGB, [0.0; 2]));
    assert_eq!(colours(DXGI_FORMAT_R8G8B8A8_UNORM, true), (SRGB, [0.0; 2]));
    assert_eq!(colours(hdr, true), (SCRGB, [0.0, 80.0]));
}

#[test]
fn a_picture_with_bars_is_made_between_them() {
    let of = |said| between(said).map(|edges| rows(edges, [1920, 1080]));
    let whole = Some([0, 0, 1920, 1080]);
    assert_eq!(["", " OFF ", "0", "0,1080", "900,140"].map(of), [whole; 5]);
    assert_eq!(of("140,940"), Some([0, 140, 1920, 800]));
    assert_eq!(of("12.5%, 87.5%"), Some([0, 135, 1920, 810]));
    assert_eq!(["auto", "1,x", "10%,200%"].map(of), [None; 3]);
}

#[test]
fn frame_time_delta_is_sanitized_for_optical_flow() {
    assert_eq!(sanitize_milliseconds(20.0), 20.0);
    assert_eq!(sanitize_milliseconds(16.5), 16.5);
    assert_eq!(sanitize_milliseconds(0.0), FALLBACK_FRAME_MS);
    assert_eq!(sanitize_milliseconds(-3.0), FALLBACK_FRAME_MS);
    assert_eq!(sanitize_milliseconds(f32::NAN), FALLBACK_FRAME_MS);
    assert_eq!(sanitize_milliseconds(f32::INFINITY), FALLBACK_FRAME_MS);
    assert_eq!(sanitize_milliseconds(0.25), MIN_FRAME_MS);
    assert_eq!(sanitize_milliseconds(5000.0), MAX_FRAME_MS);
    // Prefer engine simulation delta whenever valid; fall back to wall-clock only when engine reports <=0/non-finite.
    assert_eq!(resolve_milliseconds(16.67, 42.0), 16.67);
    assert_eq!(resolve_milliseconds(0.5, 20.0), MIN_FRAME_MS);
    assert_eq!(resolve_milliseconds(900.0, 20.0), MAX_FRAME_MS);
    assert_eq!(resolve_milliseconds(0.0, 22.5), 22.5);
    assert_eq!(resolve_milliseconds(-1.0, 22.5), 22.5);
    assert_eq!(resolve_milliseconds(f32::NAN, 22.5), 22.5);
    assert_eq!(resolve_milliseconds(0.0, 0.0), FALLBACK_FRAME_MS);
}

#[test]
fn a_frame_is_three_calls_of_one_number_and_a_refusal_says_which() {
    let Some(gpu) = Gpu::get() else { return };
    let library: &'static Library = Box::leak(Box::new(Library { create, destroy, query, dispatch, configure }));
    let why = Generation::of(library, &gpu.device, OF, HDR).err().unwrap();
    assert!(why.starts_with("FSR refuses") && why.ends_with("(3)"), "{why}");
    let made = Generation::of(library, &gpu.device, OF, marks(&said(), OF.format, false)).unwrap();
    let texture = |size, format, flags| generate::texture(&gpu.device, &plain(size, format, flags)).unwrap();
    let copies = Arc::new(Copies::for_tests(
        texture(OF.render, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE),
        texture(OF.render, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE),
    ));
    let picture = texture(OF.size, OF.format, D3D12_RESOURCE_FLAG_NONE);
    let into = [texture(OF.size, OF.format, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)];
    let view = generate::tests::view_at(3.0);
    let inputs = Inputs { copies: copies.clone(), said: said(), view: Some(view), consumed: Default::default() };
    let mut answers = Vec::new();
    for reset in [true, false, false] {
        let work = Work { swap_chain: 0x99 as *mut c_void, picture: &picture, into: &into, inputs: &inputs, view: &view, earlier: None, milliseconds: 20.0, reset, bright: false, car: None };
        // SAFETY: an open list; the library of ours records nothing.
        gpu.run(|list| answers.push(unsafe { made.record(list, &work) }));
    }
    assert_eq!(answers, [Ok(()), Ok(()), Err("FSR refuses a picture (7)".to_owned())]);
    let want: Vec<_> = [true, false, false].into_iter().zip(0..).flat_map(|(reset, n)| [(CONFIGURE, n, false), (PREPARE, n, reset), (GENERATE, n, reset)]).collect();
    assert_eq!(*CALLS.lock().unwrap(), want);
    let at = |t: &ID3D12Resource| t.as_raw() as usize;
    let one = [(at(&copies.depth), 28, READ), (at(&copies.vectors), 18, READ), (at(&picture), 17, READ), (at(&into[0]), 17, WRITTEN)];
    assert_eq!(*TEXTURES.lock().unwrap(), [one, one, one].concat());
    drop(made);
    assert_eq!(GONE.load(Relaxed), 0x55);
}

/// AMD's own library puts what moved in the middle of its way. Only where `DARNER_FSR_PATH` names a folder that has it.
#[test]
fn the_library_makes_the_picture_between_two() {
    let Some(folder) = std::env::var_os("DARNER_FSR_PATH").map(PathBuf::from).filter(|f| f.join(PART).is_file()) else { return };
    let Some(gpu) = Gpu::get() else { return };
    let library: &'static Library = Box::leak(Box::new(load(&folder).unwrap().0));
    println!("{:?}", versions(library, &gpu.device, CREATE));
    const SIZE: [u32; 2] = [1280, 720];
    const PITCH: u32 = SIZE[0] * 4;
    const BYTES: u64 = PITCH as u64 * SIZE[1] as u64;
    let format = DXGI_FORMAT_R10G10B10A2_UNORM;
    let texture = |format, flags| generate::texture(&gpu.device, &plain(SIZE, format, flags)).unwrap();
    let buffer = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, BYTES, D3D12_RESOURCE_FLAG_NONE);
    let filled = |t: &ID3D12Resource, format, value: &dyn Fn(u32, u32) -> u32| {
        let rows: Vec<u8> = (0..SIZE[1]).flat_map(|y| (0..SIZE[0]).map(move |x| (x, y))).flat_map(|(x, y)| value(x, y).to_le_bytes()).collect();
        gpu.write_buffer(&buffer, 0, &rows);
        gpu.copy_rows(t, &buffer, format, SIZE, PITCH, true);
        // (That copy leaves it where a copy writes.)
        // SAFETY: an open list, a texture that is there.
        gpu.run(|list| unsafe { old(list, &[t], D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON) });
    };
    let copies = Arc::new(Copies::for_tests(texture(DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE), texture(DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE)));
    let picture = texture(format, D3D12_RESOURCE_FLAG_NONE);
    let into = [texture(format, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)];
    // A light square of 160 before something dark, nearer than that; it goes 32 to the right with every frame.
    const STEP: u32 = 32;
    let inside = |x: u32, y: u32, left: u32| (left..left + 160).contains(&x) && (280..440).contains(&y);
    let view = generate::tests::view_at(0.0);
    let said = Said { render: SIZE, vectors_size: SIZE, ..generate::tests::SAID_LARGE };
    let made = Generation::of(library, &gpu.device, For { size: SIZE, format, render: SIZE }, marks(&said, format, false)).unwrap();
    let mut left = 400;
    for n in 0..6 {
        left += STEP;
        filled(&copies.depth, DXGI_FORMAT_R32_FLOAT, &|x, y| if inside(x, y, left) { 0.05f32 } else { 0.001 }.to_bits());
        // (To where it was: -32 as half a float.)
        filled(&copies.vectors, DXGI_FORMAT_R16G16_FLOAT, &|x, y| if inside(x, y, left) { 0xD000 } else { 0 });
        filled(&picture, format, &|x, y| if inside(x, y, left) { 900 | 900 << 10 | 900 << 20 | 3 << 30 } else { 100 | 100 << 10 | 100 << 20 | 3 << 30 });
        let inputs = Inputs { copies: copies.clone(), said, view: Some(view), consumed: Default::default() };
        let work = Work { swap_chain: std::ptr::null_mut(), picture: &picture, into: &into, inputs: &inputs, view: &view, earlier: None, milliseconds: 20.0, reset: n == 0, bright: false, car: None };
        let mut done = Ok(());
        // SAFETY: an open list; everything lives until it has run.
        gpu.run(|list| done = unsafe { made.record(list, &work) });
        done.unwrap();
    }
    gpu.copy_rows(&into[0], &buffer, format, SIZE, PITCH, false);
    let row = gpu.read_buffer(&buffer, u64::from(PITCH) * 360, PITCH.into());
    let light: Vec<usize> = row.chunks_exact(4).enumerate().filter(|(_, t)| u32::from_le_bytes([t[0], t[1], t[2], t[3]]) & 1023 > 500).map(|(x, _)| x).collect();
    let (from, to) = (light[0], light[light.len() - 1]);
    println!("the square was at {}, is at {left}, and lies from {from} to {to} between", left - STEP);
    let middle = (left - STEP / 2) as usize;
    assert!(from.abs_diff(middle) <= 4 && to.abs_diff(middle + 159) <= 4, "{from} to {to}, not {middle} to {}", middle + 159);
    drop(made);
    let complaints = gpu.complaints();
    assert!(complaints.is_empty(), "{}", complaints.join(" | "));
}

/// Live AMD FSR Frame Generation check with the engine's real `DXGI_FORMAT_R32G8X24_TYPELESS` (`19`) depth copy format.
#[test]
fn the_library_generates_cleanly_with_r32g8x24_typeless_depth() {
    let Some(folder) = std::env::var_os("DARNER_FSR_PATH").map(PathBuf::from).filter(|f| f.join(PART).is_file()) else { return };
    let Some(gpu) = Gpu::get() else { return };
    let library: &'static Library = Box::leak(Box::new(load(&folder).unwrap().0));
    const SIZE: [u32; 2] = [1280, 720];
    const PITCH: u32 = SIZE[0] * 4;
    const BYTES: u64 = PITCH as u64 * SIZE[1] as u64;
    let format = DXGI_FORMAT_R10G10B10A2_UNORM;
    let make_tex = |format, flags| generate::texture(&gpu.device, &plain(SIZE, format, flags)).unwrap();
    let buffer = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, BYTES, D3D12_RESOURCE_FLAG_NONE);
    let filled = |t: &ID3D12Resource, format, value: &dyn Fn(u32, u32) -> u32| {
        let rows: Vec<u8> = (0..SIZE[1]).flat_map(|y| (0..SIZE[0]).map(move |x| (x, y))).flat_map(|(x, y)| value(x, y).to_le_bytes()).collect();
        gpu.write_buffer(&buffer, 0, &rows);
        gpu.copy_rows(t, &buffer, format, SIZE, PITCH, true);
        // SAFETY: an open list, a texture that is there.
        gpu.run(|list| unsafe { old(list, &[t], D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON) });
    };
    let copies = Arc::new(Copies::for_tests(
        make_tex(DXGI_FORMAT_R32G8X24_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL),
        make_tex(DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE),
    ));

    let picture = make_tex(format, D3D12_RESOURCE_FLAG_NONE);
    let into = [make_tex(format, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)];
    const STEP: u32 = 32;
    let inside = |x: u32, y: u32, left: u32| (left..left + 160).contains(&x) && (280..440).contains(&y);
    let view = generate::tests::view_at(0.0);
    let said = Said { render: SIZE, vectors_size: SIZE, ..generate::tests::SAID_LARGE };
    let made = Generation::of(library, &gpu.device, For { size: SIZE, format, render: SIZE }, marks(&said, format, false)).unwrap();
    let mut left = 400;
    for n in 0..6 {
        left += STEP;
        filled(&copies.depth, DXGI_FORMAT_R32_FLOAT, &|x, y| (if inside(x, y, left) { 0.05f32 } else { 0.001f32 }).to_bits());
        filled(&copies.vectors, DXGI_FORMAT_R16G16_FLOAT, &|x, y| if inside(x, y, left) { 0xD000 } else { 0 });
        filled(&picture, format, &|x, y| if inside(x, y, left) { 900 | 900 << 10 | 900 << 20 | 3 << 30 } else { 100 | 100 << 10 | 100 << 20 | 3 << 30 });
        let inputs = Inputs { copies: copies.clone(), said, view: Some(view), consumed: Default::default() };
        let work = Work { swap_chain: std::ptr::null_mut(), picture: &picture, into: &into, inputs: &inputs, view: &view, earlier: None, milliseconds: 20.0, reset: n == 0, bright: false, car: None };
        let mut done = Ok(());
        // SAFETY: an open list; everything lives until it has run.
        gpu.run(|list| done = unsafe { made.record(list, &work) });
        done.unwrap();
    }
    gpu.copy_rows(&into[0], &buffer, format, SIZE, PITCH, false);
    let row = gpu.read_buffer(&buffer, u64::from(PITCH) * 360, PITCH.into());
    let light: Vec<usize> = row.chunks_exact(4).enumerate().filter(|(_, t)| u32::from_le_bytes([t[0], t[1], t[2], t[3]]) & 1023 > 500).map(|(x, _)| x).collect();
    let (from, to) = (light[0], light[light.len() - 1]);
    println!("FG R32G8X24_TYPELESS square: was {}, is {left}, between {from}..{to}", left - STEP);
    let middle = (left - STEP / 2) as usize;
    assert!(from.abs_diff(middle) <= 4 && to.abs_diff(middle + 159) <= 4, "{from} to {to}, not {middle} to {}", middle + 159);
    drop(made);

    // Hardware depth-read proof: stationary near dark pillar (x=580..620, depth=0.5, MV=0) in front of
    // a far moving bright square (depth=0.001, MV=-32). Compare R32_FLOAT vs R32G8X24_TYPELESS vs flat depth!
    let run_occlusion = |mode: &str| -> Vec<u32> {
        let depth_tex = match mode {
            "r32_typeless" => make_tex(DXGI_FORMAT_R32G8X24_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL),
            _ => make_tex(DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE),
        };
        let copies = Arc::new(Copies::for_tests(depth_tex, make_tex(DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE)));
        let fg = Generation::of(library, &gpu.device, For { size: SIZE, format, render: SIZE }, marks(&said, format, false)).unwrap();
        let pillar = |x: u32, y: u32| (580..620).contains(&x) && (240..480).contains(&y);
        let mut left = 400;
        for n in 0..6 {
            left += STEP;
            let pillar_depth = if mode == "flat" { 0.001f32 } else { 0.5f32 };
            filled(&copies.depth, DXGI_FORMAT_R32_FLOAT, &|x, y| (if pillar(x, y) { pillar_depth } else { 0.001 }).to_bits());
            filled(&copies.vectors, DXGI_FORMAT_R16G16_FLOAT, &|x, y| if pillar(x, y) { 0 } else if inside(x, y, left) { 0xD000 } else { 0 });
            filled(&picture, format, &|x, y| {
                if pillar(x, y) {
                    100 | 100 << 10 | 100 << 20 | 3 << 30
                } else if inside(x, y, left) {
                    900 | 900 << 10 | 900 << 20 | 3 << 30
                } else {
                    200 | 200 << 10 | 200 << 20 | 3 << 30
                }
            });
            let inputs = Inputs { copies: copies.clone(), said, view: Some(view), consumed: Default::default() };
            let work = Work { swap_chain: std::ptr::null_mut(), picture: &picture, into: &into, inputs: &inputs, view: &view, earlier: None, milliseconds: 20.0, reset: n == 0, bright: false, car: None };
            let mut done = Ok(());
            gpu.run(|list| done = unsafe { fg.record(list, &work) });
            done.unwrap();
        }
        gpu.copy_rows(&into[0], &buffer, format, SIZE, PITCH, false);
        let row = gpu.read_buffer(&buffer, u64::from(PITCH) * 360, PITCH.into());
        row.chunks_exact(4).map(|t| u32::from_le_bytes([t[0], t[1], t[2], t[3]]) & 1023).collect()
    };
    let r32 = run_occlusion("r32_float");
    let typeless = run_occlusion("r32_typeless");
    let flat = run_occlusion("flat");
    let diff = |a: &[u32], b: &[u32]| a[550..760].iter().zip(&b[550..760]).map(|(x, y)| x.abs_diff(*y)).sum::<u32>();
    let pillar_avg = |a: &[u32]| a[582..618].iter().sum::<u32>() / 36;
    println!(
        "OCCLUSION PROOF: pillar_avg(r32={}, typeless={}, flat={}) | diff(r32,typeless)={} | diff(r32,flat)={} | diff(typeless,flat)={}",
        pillar_avg(&r32),
        pillar_avg(&typeless),
        pillar_avg(&flat),
        diff(&r32, &typeless),
        diff(&r32, &flat),
        diff(&typeless, &flat),
    );
    assert_eq!(diff(&r32, &typeless), 0, "R32G8X24_TYPELESS depth must match R32_FLOAT bit-for-bit in FSR FG");
    assert!(diff(&typeless, &flat) > 1000, "FSR FG must actually read depth (typeless vs flat diff={})", diff(&typeless, &flat));
    let complaints = gpu.complaints();
    assert!(complaints.is_empty(), "D3D12 debug complaints on FG R32G8X24_TYPELESS: {}", complaints.join(" | "));
}

#[test]
fn distortion_car_field_is_chained_only_when_both_passes_are_ours() {
    let Some(gpu) = Gpu::get() else { return };
    static SEEN_DISTORTION: Mutex<Vec<Option<(usize, u32, u32)>>> = Mutex::new(Vec::new());
    unsafe extern "C" fn capture_configure(_: *mut *mut c_void, desc: *const Header) -> u32 {
        // SAFETY: `Configure` description with optional chained `DistortedBetween`.
        let next = unsafe { (*desc.cast::<Configure>()).header.next };
        let seen = if next.is_null() {
            None
        } else {
            // SAFETY: chained `DistortedBetween` lives for the call.
            let dist = unsafe { &*next.cast::<DistortedBetween>() };
            assert_eq!(dist.header.kind, DISTORTED_BETWEEN);
            assert!(dist.header.next.is_null());
            Some((dist.field.resource as usize, dist.field.format, dist.field.state))
        };
        SEEN_DISTORTION.lock().unwrap().push(seen);
        0
    }
    unsafe extern "C" fn noop_dispatch(_: *mut *mut c_void, _: *const Header) -> u32 {
        0
    }
    unsafe extern "C" fn noop_destroy(_: *mut *mut c_void, _: *const c_void) -> u32 {
        0
    }
    let library: &'static Library = Box::leak(Box::new(Library { create, destroy: noop_destroy, query, dispatch: noop_dispatch, configure: capture_configure }));
    let texture = |size, format, flags| generate::texture(&gpu.device, &plain(size, format, flags)).unwrap();
    let copies = Arc::new(Copies::for_tests(
        texture(OF.render, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE),
        texture(OF.render, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE),
    ));
    let picture = texture(OF.size, OF.format, D3D12_RESOURCE_FLAG_NONE);
    let into = [texture(OF.size, OF.format, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)];
    let car_tex = texture(OF.render, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
    let view = generate::tests::view_at(3.0);
    let inputs = Inputs { copies, said: said(), view: Some(view), consumed: Default::default() };

    SEEN_DISTORTION.lock().unwrap().clear();
    let mut made = Generation::of(library, &gpu.device, OF, marks(&said(), OF.format, false)).unwrap();
    assert!(!made.ours().car(), "mock create never emits AMD shader checksums");
    let work_with_car = Work { swap_chain: std::ptr::null_mut(), picture: &picture, into: &into, inputs: &inputs, view: &view, earlier: None, milliseconds: 16.0, reset: true, bright: false, car: Some(&car_tex) };
    gpu.run(|list| unsafe { made.record(list, &work_with_car) }.unwrap());
    // Now simulate both patched passes active: `Some(car)` registers the field, `None` explicitly clears it.
    made.ours = between_passes::Ours { hidden: true, mixed: true };
    gpu.run(|list| unsafe { made.record(list, &work_with_car) }.unwrap());
    let work_without_car = Work { car: None, ..work_with_car };
    gpu.run(|list| unsafe { made.record(list, &work_without_car) }.unwrap());

    let recorded = SEEN_DISTORTION.lock().unwrap().clone();
    assert_eq!(recorded, vec![None, Some((car_tex.as_raw() as usize, 18, READ)), Some((0, 0, 0))]);
}

/// Synthetic driving road + stationary car back (`Darner 3e078e3`) for testing `earlier_depth.hlsl` on live GPU.
struct Road {
    at: [f32; 2],
}

const HIGH: f32 = 1.6;
const PLANES: [f32; 2] = [10_000.0, 0.05];
const DEGREES: f32 = 50.0;
const ASPECT: f32 = 16.0 / 9.0;

impl Road {
    fn frame(n: u32) -> Road {
        Road { at: [n as f32 * 2.0, (n as f32 - 1.0) * 2.0] }
    }

    fn sees(&self, x: f32, y: f32) -> (f32, f32, bool) {
        let tan = (DEGREES.to_radians() / 2.0).tan();
        let (right, up) = ((x * 2.0 - 1.0) * tan * ASPECT, (1.0 - y * 2.0) * tan);
        if (right * 5.0).abs() < 1.0 && (0.4..1.2).contains(&(HIGH + up * 5.0)) {
            return (0.9, 5.0, false);
        }
        let far = -HIGH / up;
        if up > -0.01 { (0.3, PLANES[0], false) } else { (0.2 + 0.05 * ((far + self.at[0]) * 3.0).sin(), far, true) }
    }

    fn view(&self, which: usize) -> View {
        generate::tests::view_with([0.0, HIGH, -self.at[which]], PLANES[1], PLANES[0], DEGREES, ASPECT)
    }

    fn gives(&self, [wide, high]: [u32; 2]) -> [Vec<u32>; 3] {
        let depth = |far: f32| ((PLANES[1] * PLANES[0] / far - PLANES[1]) / (PLANES[0] - PLANES[1])).to_bits();
        let mut all = [Vec::new(), Vec::new(), Vec::new()];
        for (y, x) in (0..high).flat_map(|y| (0..wide).map(move |x| (y, x))) {
            let (x, y) = ((x as f32 + 0.5) / wide as f32, (y as f32 + 0.5) / high as f32);
            let (_, far, road) = self.sees(x, y);
            let was = if road { far + self.at[0] - self.at[1] } else { far };
            let moved = [(x - 0.5) * (far / was - 1.0) * wide as f32, (y - 0.5) * (far / was - 1.0) * high as f32];
            all.iter_mut().zip([depth(far), half(moved[0]) | half(moved[1]) << 16, depth(was)]).for_each(|(all, v)| all.push(v));
        }
        all
    }
}

fn half(v: f32) -> u32 {
    let bits = v.to_bits();
    let power = (bits >> 23 & 0xFF) as i32 - 112;
    (bits >> 16 & 0x8000) | if power > 0 { (power as u32) << 10 | bits >> 13 & 0x3FF } else { 0 }
}

fn fill_u32(gpu: &Gpu, texture: &ID3D12Resource, format: DXGI_FORMAT, size: [u32; 2], all: &[u32]) {
    let bytes: Vec<u8> = all.iter().flat_map(|v| v.to_le_bytes()).collect();
    let buffer = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, bytes.len() as u64, D3D12_RESOURCE_FLAG_NONE);
    gpu.write_buffer(&buffer, 0, &bytes);
    gpu.copy_rows(texture, &buffer, format, size, size[0] * 4, true);
    // SAFETY: an open list, a texture that is there.
    gpu.run(|list| unsafe { old(list, &[texture], D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON) });
}

fn read_u32(gpu: &Gpu, texture: &ID3D12Resource, format: DXGI_FORMAT, size: [u32; 2]) -> Vec<u32> {
    let buffer = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, u64::from(size[0] * size[1] * 4), D3D12_RESOURCE_FLAG_NONE);
    gpu.copy_rows(texture, &buffer, format, size, size[0] * 4, false);
    gpu.read_buffer(&buffer, 0, u64::from(size[0] * size[1] * 4)).chunks_exact(4).map(|t| u32::from_le_bytes([t[0], t[1], t[2], t[3]])).collect()
}

fn road_copies(gpu: &Gpu, size: [u32; 2]) -> Arc<Copies> {
    let texture = |format| generate::texture(&gpu.device, &plain(size, format, D3D12_RESOURCE_FLAG_NONE)).unwrap();
    Arc::new(Copies::for_tests(texture(DXGI_FORMAT_R32_FLOAT), texture(DXGI_FORMAT_R16G16_FLOAT)))
}

#[test]
fn a_depth_is_what_the_camera_before_saw_of_what_stands_still() {
    let Some(gpu) = Gpu::get() else { return };
    const SIZE: [u32; 2] = [320, 180];
    let copies = road_copies(&gpu, SIZE);
    let road = Road::frame(3);
    let [now, moved, was] = road.gives(SIZE);
    fill_u32(&gpu, &copies.depth, DXGI_FORMAT_R32_FLOAT, SIZE, &now);
    fill_u32(&gpu, &copies.vectors, DXGI_FORMAT_R16G16_FLOAT, SIZE, &moved);
    let said = Said { render: SIZE, vectors_size: SIZE, ..generate::tests::SAID_LARGE };
    let mut distances = Distances::default();
    let words_of = |to: &View| distance_words(&said, &road.view(0), to).unwrap();
    let mut made = Err(String::new());
    gpu.run(|list| made = distances.record(list, &copies, &words_of(&road.view(1)), SIZE));
    let first_tex = made.unwrap();
    let got = read_u32(&gpu, &first_tex, DXGI_FORMAT_R32_FLOAT, SIZE);
    let off = |got: &[u32], want: &[u32]| got.iter().zip(want).filter(|(g, w)| (f32::from_bits(**g) - f32::from_bits(**w)).abs() > 2e-3 * f32::from_bits(**w).max(1e-4)).count();
    assert!(off(&now, &was) > 10_000, "the two are the same");
    let few = off(&got, &was);
    assert!(few < 400, "{few} are others");
    // Same camera twice: nothing changes; ring advances to a distinct texture slot.
    let still = vec![0; now.len()];
    fill_u32(&gpu, &copies.vectors, DXGI_FORMAT_R16G16_FLOAT, SIZE, &still);
    let mut made2 = Err(String::new());
    gpu.run(|list| made2 = distances.record(list, &copies, &words_of(&road.view(0)), SIZE));
    let second_tex = made2.unwrap();
    assert_ne!(first_tex.as_raw(), second_tex.as_raw(), "ring must rotate across distinct textures for in-flight safety");
    assert_eq!(off(&read_u32(&gpu, &second_tex, DXGI_FORMAT_R32_FLOAT, SIZE), &now), 0);
    // The engine's real R32G8X24_TYPELESS depth+stencil copy works cleanly with 0 debug complaints.
    let flags = D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
    let engines = Arc::new(Copies::for_tests(generate::texture(&gpu.device, &plain(SIZE, DXGI_FORMAT_R32G8X24_TYPELESS, flags)).unwrap(), copies.vectors.clone()));
    let bytes: Vec<u8> = now.iter().flat_map(|v| v.to_le_bytes()).collect();
    let buffer = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, bytes.len() as u64, D3D12_RESOURCE_FLAG_NONE);
    gpu.write_buffer(&buffer, 0, &bytes);
    gpu.run(|list| unsafe {
        generate::turn(list, &[&engines.depth], generate::Lie::Home, generate::Lie::CopiedInto);
        let dst = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::ManuallyDrop::new(Some(engines.depth.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        let src = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::ManuallyDrop::new(Some(buffer.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R32_TYPELESS, Width: SIZE[0], Height: SIZE[1], Depth: 1, RowPitch: SIZE[0] * 4 },
                },
            },
        };
        list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
        generate::turn(list, &[&engines.depth], generate::Lie::CopiedInto, generate::Lie::Home);
    });
    fill_u32(&gpu, &copies.vectors, DXGI_FORMAT_R16G16_FLOAT, SIZE, &moved);
    let mut made3 = Err(String::new());
    gpu.run(|list| made3 = distances.record(list, &engines, &words_of(&road.view(1)), SIZE));
    assert_eq!(off(&read_u32(&gpu, &made3.unwrap(), DXGI_FORMAT_R32_FLOAT, SIZE), &was), few);
    // Verify ring caps at EARLIER_DEPTH_RING (4) distinct slots for one size.
    for _ in 0..EARLIER_DEPTH_RING {
        gpu.run(|list| {
            distances.record(list, &engines, &words_of(&road.view(1)), SIZE).unwrap();
        });
    }
    assert_eq!(distances.depths.len(), 1);
    assert_eq!(distances.depths[0].1.len(), EARLIER_DEPTH_RING);
    let complaints = gpu.complaints();
    assert!(complaints.is_empty(), "{}", complaints.join(" | "));
}

/// Live AMD FSR 3.1.6 FG proof (`Darner 3e078e3`): road revealed behind a moving foreground object has no ghosted pixels when `earlier_depth` is active.
#[test]
fn the_library_draws_no_second_car_on_the_road() {
    let Some(folder) = std::env::var_os("DARNER_FSR_PATH").map(PathBuf::from).filter(|f| f.join(PART).is_file()) else { return };
    let Some(gpu) = Gpu::get() else { return };
    let library: &'static Library = Box::leak(Box::new(load(&folder).unwrap().0));
    const SIZE: [u32; 2] = [1280, 720];
    let format = DXGI_FORMAT_R10G10B10A2_UNORM;
    let texture = |flags| generate::texture(&gpu.device, &plain(SIZE, format, flags)).unwrap();
    let (copies, picture, into) = (road_copies(&gpu, SIZE), texture(D3D12_RESOURCE_FLAG_NONE), [texture(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)]);
    let said = Said { render: SIZE, vectors_size: SIZE, planes: PLANES, fov: DEGREES.to_radians(), ..generate::tests::SAID_LARGE };
    let bright = |with: bool| {
        let made = Generation::of(library, &gpu.device, For { size: SIZE, format, render: SIZE }, marks(&said, format, false)).unwrap();
        for n in 0..5 {
            let road = Road::frame(n);
            let [depth, moved, _] = road.gives(SIZE);
            fill_u32(&gpu, &copies.depth, DXGI_FORMAT_R32_FLOAT, SIZE, &depth);
            fill_u32(&gpu, &copies.vectors, DXGI_FORMAT_R16G16_FLOAT, SIZE, &moved);
            let grey = |i: u32| ((road.sees(((i % SIZE[0]) as f32 + 0.5) / SIZE[0] as f32, ((i / SIZE[0]) as f32 + 0.5) / SIZE[1] as f32).0 * 1023.0) as u32) * 0x10_0401 | 3 << 30;
            fill_u32(&gpu, &picture, format, SIZE, &(0..SIZE[0] * SIZE[1]).map(grey).collect::<Vec<_>>());
            let (view, last) = (road.view(0), road.view(1));
            let inputs = Inputs { copies: copies.clone(), said, view: Some(view), consumed: Default::default() };
            let earlier = Some(&last).filter(|_| with);
            let work = Work { swap_chain: std::ptr::null_mut(), picture: &picture, into: &into, inputs: &inputs, view: &view, earlier, milliseconds: 25.0, reset: n == 0, bright: false, car: None };
            let mut done = Ok(());
            // SAFETY: an open list; everything lives until it has run.
            gpu.run(|list| done = unsafe { made.record(list, &work) });
            done.unwrap();
        }
        read_u32(&gpu, &into[0], format, SIZE)[(560 * SIZE[0]) as usize..].iter().filter(|v| **v & 1023 > 400).count()
    };
    let (without, with) = (bright(false), bright(true));
    println!("bright below the car: {without}, and {with} with earlier_depth");
    assert!(without > 5000, "the library needs no such depth any more: {without}");
    assert!(with < 100, "{with}");
    let complaints = gpu.complaints();
    assert!(complaints.is_empty(), "{}", complaints.join(" | "));
}

#[test]
fn prepare_sanitizes_jitter_planes_mv_scale_fov_and_forces_first_frame_reset() {
    let Some(gpu) = Gpu::get() else { return };
    static SEEN_PREP: Mutex<Vec<([f32; 2], [f32; 2], [f32; 2], f32, bool)>> = Mutex::new(Vec::new());
    unsafe extern "C" fn capture_prep(_: *mut *mut c_void, desc: *const Header) -> u32 {
        // SAFETY: test dispatch struct.
        let kind = unsafe { (*desc).kind };
        if kind == PREPARE {
            // SAFETY: `Prepare` by header kind.
            let p = unsafe { &*desc.cast::<Prepare>() };
            SEEN_PREP.lock().unwrap().push((p.jitter, p.vectors_scale, p.planes, p.fov, p.reset));
        }
        0
    }
    unsafe extern "C" fn noop_cfg(_: *mut *mut c_void, _: *const Header) -> u32 { 0 }
    unsafe extern "C" fn noop_destroy(_: *mut *mut c_void, _: *const c_void) -> u32 { 0 }
    let library: &'static Library = Box::leak(Box::new(Library { create, destroy: noop_destroy, query, dispatch: capture_prep, configure: noop_cfg }));
    let texture = |size, format, flags| generate::texture(&gpu.device, &plain(size, format, flags)).unwrap();
    let copies = Arc::new(Copies::for_tests(
        texture(OF.render, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE),
        texture(OF.render, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE),
    ));
    let picture = texture(OF.size, OF.format, D3D12_RESOURCE_FLAG_NONE);
    let into = [texture(OF.size, OF.format, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)];
    let view = generate::tests::view_at(3.0);

    // Finite FG context (`DEPTH_INFINITE` not set).
    SEEN_PREP.lock().unwrap().clear();
    let made = Generation::of(library, &gpu.device, OF, marks_with(&said(), false, OF.format, false)).unwrap();
    let bad_said = Said {
        jitter: [f32::NAN, 3.0],
        vectors_scale: [f32::INFINITY, 0.0],
        planes: [f32::MAX, 0.15],
        fov: 0.0,
        ..said()
    };
    let inputs = Inputs { copies: copies.clone(), said: bad_said, view: Some(view), consumed: Default::default() };
    // Even with `work.reset == false`, frame 0 of a fresh `Generation` MUST force `reset = true`!
    let work0 = Work { swap_chain: std::ptr::null_mut(), picture: &picture, into: &into, inputs: &inputs, view: &view, earlier: Some(&view), milliseconds: 16.67, reset: false, bright: false, car: None };
    let work1 = Work { reset: false, ..work0 };
    gpu.run(|list| unsafe {
        made.record(list, &work0).unwrap();
        made.record(list, &work1).unwrap();
    });
    let seen = SEEN_PREP.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0], ([0.0, 1.0], [1.0, 1.0], [0.15 / f32::EPSILON, 0.15], DEFAULT_FOV_RAD, true));
    assert_eq!(seen[1], ([0.0, 1.0], [1.0, 1.0], [0.15 / f32::EPSILON, 0.15], DEFAULT_FOV_RAD, false));
}

/// Live RX 6950 XT proof:
/// 1) Runs `between_car::Car::find` (with explicit Enhanced Barriers) + `earlier_depth` + `FSR 3.1.6 FG`
///    TOGETHER on real `R32G8X24_TYPELESS` depth+stencil with ZERO D3D12 Debug Layer complaints!
/// 2) Measures ghost pixels across dropped-frame reset (`reset=false` vs `true`) and fast horizontal
///    camera pans (`10 deg`, `20 deg`, `35 deg`, `50 deg` / frame) past a bright parked car.
#[test]
fn live_fsr_fg_between_car_plus_earlier_depth_and_pan_ghost_audit() {
    use crate::render::between_car::{self, Car};
    let Some(folder) = std::env::var_os("DARNER_FSR_PATH").map(PathBuf::from).filter(|f| f.join(PART).is_file()) else { return };
    let Some(gpu) = Gpu::get() else { return };
    let library: &'static Library = Box::leak(Box::new(load(&folder).unwrap().0));
    const SIZE: [u32; 2] = [640, 360];
    let format = DXGI_FORMAT_R8G8B8A8_UNORM;
    let texture = |fmt, flags| generate::texture(&gpu.device, &plain(SIZE, fmt, flags)).unwrap();
    let depth = texture(DXGI_FORMAT_R32G8X24_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
    let vectors = texture(DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE);
    let picture = texture(format, D3D12_RESOURCE_FLAG_NONE);
    let into = [texture(format, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)];
    let copies = Arc::new(Copies::for_tests(depth.clone(), vectors.clone()));
    let said = Said { render: SIZE, vectors_size: SIZE, planes: PLANES, fov: DEGREES.to_radians(), ..generate::tests::SAID_LARGE };

    // Helper to upload plane 0 (R32 depth) or plane 1 (R8 stencil) into R32G8X24_TYPELESS.
    let upload_plane = |tex: &ID3D12Resource, plane: u32, fmt: DXGI_FORMAT, bpp: u32, data: &[u8]| {
        let row = (SIZE[0] * bpp).next_multiple_of(256);
        let mut padded = vec![0u8; (row * SIZE[1]) as usize];
        for y in 0..SIZE[1] as usize {
            let src = &data[y * (SIZE[0] * bpp) as usize..(y + 1) * (SIZE[0] * bpp) as usize];
            padded[y * row as usize..y * row as usize + src.len()].copy_from_slice(src);
        }
        let up = committed(&gpu.device, D3D12_HEAP_TYPE_UPLOAD, padded.len() as u64, D3D12_RESOURCE_FLAG_NONE);
        let mut p = std::ptr::null_mut();
        unsafe {
            up.Map(0, None, Some(&mut p)).unwrap();
            std::ptr::copy_nonoverlapping(padded.as_ptr(), p.cast(), padded.len());
            up.Unmap(0, None);
        }
        let dst = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::ManuallyDrop::new(Some(tex.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: plane },
        };
        let src = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::ManuallyDrop::new(Some(up.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: fmt, Width: SIZE[0], Height: SIZE[1], Depth: 1, RowPitch: row },
                },
            },
        };
        gpu.run(|list| unsafe {
            generate::turn(list, &[tex], generate::Lie::Home, generate::Lie::CopiedInto);
            list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
            generate::turn(list, &[tex], generate::Lie::CopiedInto, generate::Lie::Home);
        });
    };

    // 1. Combined `between_car` + `earlier_depth` + `FSR 3.1.6 FG` on `R32G8X24_TYPELESS` in one list under Debug Layer!
    let made = Generation::of(library, &gpu.device, For { size: SIZE, format, render: SIZE }, marks(&said, format, false)).unwrap();
    let mut car_finder = Car::new(&gpu.device).unwrap();
    let stencil_bytes: Vec<u8> = (0..SIZE[1])
        .flat_map(|y| (0..SIZE[0]).map(move |x| if (240..400).contains(&x) && (220..300).contains(&y) { 0x42u8 } else { 0u8 }))
        .collect();
    upload_plane(&depth, 1, DXGI_FORMAT_R8_TYPELESS, 1, &stencil_bytes);
    for n in 0..4u32 {
        let road = Road::frame(n);
        let [d_words, mv_words, _] = road.gives(SIZE);
        let d_bytes: Vec<u8> = d_words.iter().flat_map(|w| w.to_le_bytes()).collect();
        upload_plane(&depth, 0, DXGI_FORMAT_R32_TYPELESS, 4, &d_bytes);
        fill_u32(&gpu, &vectors, DXGI_FORMAT_R16G16_FLOAT, SIZE, &mv_words);
        let rgba: Vec<u32> = (0..SIZE[0] * SIZE[1])
            .map(|i| {
                let g = (road.sees(((i % SIZE[0]) as f32 + 0.5) / SIZE[0] as f32, ((i / SIZE[0]) as f32 + 0.5) / SIZE[1] as f32).0 * 255.0) as u32;
                0xFF00_0000 | g | (g << 8) | (g << 16)
            })
            .collect();
        fill_u32(&gpu, &picture, format, SIZE, &rgba);
        let (view, last) = (road.view(0), road.view(1));
        let inputs = Inputs { copies: copies.clone(), said, view: Some(view), consumed: Default::default() };
        let reset = n == 0;
        let mut done = Ok(());
        gpu.run(|list| unsafe {
            let car_reads = [&copies.depth, &copies.vectors];
            generate::turn(list, &car_reads, generate::Lie::Home, generate::Lie::Read);
            let car_of = between_car::Of {
                depth: &copies.depth,
                motion: &copies.vectors,
                render: SIZE,
                motion_scale: [1.0, 1.0],
                flags: between_car::INVERTED,
                angle: said.fov,
                reset,
            };
            let car_tex = car_finder.find(&gpu.device, list, &car_of).ok().cloned();
            generate::turn(list, &car_reads, generate::Lie::Read, generate::Lie::Home);
            let work = Work {
                swap_chain: std::ptr::null_mut(),
                picture: &picture,
                into: &into,
                inputs: &inputs,
                view: &view,
                earlier: Some(&last),
                milliseconds: 20.0,
                reset,
                bright: false,
                car: car_tex.as_ref(),
            };
            done = made.record(list, &work);
        });
        done.unwrap();
    }
    let out_px = read_u32(&gpu, &into[0], format, SIZE);
    let below_ghosts = out_px[(285 * SIZE[0]) as usize..].iter().filter(|v| (**v & 0xFF) > 150).count();
    println!("COMBINED between_car + earlier_depth + FSR 3.1.6 FG (R32G8X24_TYPELESS): below_car_ghosts={below_ghosts}, ours={:?}", made.ours());
    assert!(below_ghosts < 80, "combined car+earlier_depth produced {below_ghosts} ghost pixels below car");

    // 2. Measure dropped-frame half-MV mismatch (the `Way::ran` bug) AND fast horizontal pans (10, 20, 35, 50 deg/frame)
    //    with BOTH consecutive frames keeping the parked car completely on screen and centered around `mid_x = 280`!
    let depth_r32 = texture(DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE);
    let pan_copies = Arc::new(Copies::for_tests(depth_r32.clone(), vectors.clone()));
    let pan_fg = Generation::of(library, &gpu.device, For { size: SIZE, format, render: SIZE }, marks(&said, format, false)).unwrap();
    let run_fg_frame = |cx: i32, mv_dx: f32, reset: bool| {
        let car_w = 80i32;
        let d_vals: Vec<u32> = (0..SIZE[1])
            .flat_map(|y| {
                (0..SIZE[0]).map(move |x| {
                    let on_car = (cx..cx + car_w).contains(&(x as i32)) && (140..220).contains(&y);
                    (if on_car { 0.02f32 } else { 0.002f32 }).to_bits()
                })
            })
            .collect();
        let mv_word = half(mv_dx);
        let mv_vals = vec![mv_word; (SIZE[0] * SIZE[1]) as usize];
        let rgba: Vec<u32> = (0..SIZE[1])
            .flat_map(|y| {
                (0..SIZE[0]).map(move |x| {
                    let on_car = (cx..cx + car_w).contains(&(x as i32)) && (140..220).contains(&y);
                    if on_car { 0xFFEB_EBEB } else { 0xFF28_2828 }
                })
            })
            .collect();
        fill_u32(&gpu, &depth_r32, DXGI_FORMAT_R32_FLOAT, SIZE, &d_vals);
        fill_u32(&gpu, &vectors, DXGI_FORMAT_R16G16_FLOAT, SIZE, &mv_vals);
        fill_u32(&gpu, &picture, format, SIZE, &rgba);
        let view = generate::tests::view_with([0.0, HIGH, 0.0], PLANES[1], PLANES[0], DEGREES, ASPECT);
        let inputs = Inputs { copies: pan_copies.clone(), said, view: Some(view), consumed: Default::default() };
        let work = Work {
            swap_chain: std::ptr::null_mut(),
            picture: &picture,
            into: &into,
            inputs: &inputs,
            view: &view,
            earlier: None,
            milliseconds: 16.67,
            reset,
            bright: false,
            car: None,
        };
        gpu.run(|list| unsafe { pan_fg.record(list, &work) }.unwrap());
    };
    let count_bright_spans = |row: &[u32]| -> (usize, usize) {
        let mut bright_px = 0usize;
        let mut spans = 0usize;
        let mut inside = false;
        for &px in row {
            let hi = (px & 0xFF) > 100;
            if hi {
                bright_px += 1;
                if !inside {
                    spans += 1;
                    inside = true;
                }
            } else {
                inside = false;
            }
        }
        (bright_px, spans)
    };

    // 2a. Dropped-frame half-MV mismatch: Frame N-1 at x=400, Frame N dropped (x=340), Frame N+1 at x=280 with 1-frame MV=+60.
    run_fg_frame(400, 60.0, true);
    run_fg_frame(280, 60.0, false);
    let drop_bug_row = read_u32(&gpu, &into[0], format, SIZE);
    let drop_bug_mid = &drop_bug_row[(180 * SIZE[0]) as usize..(181 * SIZE[0]) as usize];
    let (drop_bug_px, drop_bug_spans) = count_bright_spans(drop_bug_mid);
    run_fg_frame(400, 60.0, true);
    run_fg_frame(280, 60.0, true);
    let drop_fix_row = read_u32(&gpu, &into[0], format, SIZE);
    let drop_fix_mid = &drop_fix_row[(180 * SIZE[0]) as usize..(181 * SIZE[0]) as usize];
    let (drop_fix_px, drop_fix_spans) = count_bright_spans(drop_fix_mid);
    println!("FSR 3.1.6 FG DROPPED-FRAME AUDIT: bug(reset=false)->bright_px={drop_bug_px},spans={drop_bug_spans}; fix(reset=true)->bright_px={drop_fix_px},spans={drop_fix_spans}");
    assert!(drop_bug_px > drop_fix_px + 20, "dropped-frame half-MV bug did not smear as expected: bug={drop_bug_px} fix={drop_fix_px}");
    assert!((76..=84).contains(&drop_fix_px), "reset=true on dropped frame should restore exact 80px car width, got {drop_fix_px}");

    // 2b. Fast horizontal camera pans with BOTH consecutive frames keeping the car completely on screen (`mid_x = 280`).
    let hfov_deg = 2.0 * ((DEGREES.to_radians() / 2.0).tan() * ASPECT).atan().to_degrees();
    for deg in [10.0f32, 20.0, 35.0, 50.0] {
        let dx_px = (deg / hfov_deg * SIZE[0] as f32).round() as i32;
        let car_w = 80i32;
        let mid_x = 280i32;
        let prev_x = mid_x + dx_px / 2;
        let curr_x = prev_x - dx_px;
        run_fg_frame(prev_x, dx_px as f32, true);
        run_fg_frame(curr_x, dx_px as f32, false);
        let out_pan = read_u32(&gpu, &into[0], format, SIZE);
        let row = &out_pan[(180 * SIZE[0]) as usize..(181 * SIZE[0]) as usize];
        let (bright_px, spans) = count_bright_spans(row);
        let bright_outside = row
            .iter()
            .enumerate()
            .filter(|&(x, px)| !((mid_x - 6)..(mid_x + car_w + 6)).contains(&(x as i32)) && (*px & 0xFF) > 100)
            .count();
        println!(
            "FSR 3.1.6 FG PAN AUDIT: deg={deg:.0}/frame (dx={dx_px} px, prev={prev_x}, curr={curr_x}, mid={mid_x}): bright_px={bright_px}, spans={spans}, ghost_px_outside_mid={bright_outside}"
        );
    }

    let complaints = gpu.complaints();
    assert!(complaints.is_empty(), "D3D12 debug complaints on combined FG car+earlier_depth+pan audit: {}", complaints.join(" | "));
}
