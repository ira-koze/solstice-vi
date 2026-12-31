//! A car of a few triangles' worth: a depth texture with a stencil, a road that goes by, and what the passes make of it, on the card.
use super::super::generate::{plain, texture};
use super::super::testgpu::{Gpu, committed};
use super::*;

const SIZE: [u32; 2] = [640, 360];
/// The car's body, where the title's camera holds one; a car beside it that goes by; another body at the car's place, far behind it.
const CAR: [u32; 4] = [260, 200, 380, 290];
const OTHER: [u32; 4] = [500, 200, 600, 290];
const FAR: [u32; 4] = [300, 180, 340, 200];

fn within([x0, y0, x1, y1]: [u32; 4], x: u32, y: u32) -> bool {
    (x0..x1).contains(&x) && (y0..y1).contains(&y)
}

/// Fills a plane of a texture at home.
fn fill<const N: usize>(gpu: &Gpu, to: &ID3D12Resource, plane: u32, format: DXGI_FORMAT, value: impl Fn(u32, u32) -> [u8; N]) {
    let row = (SIZE[0] * N as u32).next_multiple_of(256);
    let up = committed(&gpu.device, D3D12_HEAP_TYPE_UPLOAD, u64::from(row * SIZE[1]), D3D12_RESOURCE_FLAG_NONE);
    let mut bytes = vec![0u8; (row * SIZE[1]) as usize];
    for y in 0..SIZE[1] {
        for x in 0..SIZE[0] {
            let at = (y * row) as usize + x as usize * N;
            bytes[at..at + N].copy_from_slice(&value(x, y));
        }
    }
    let mut at = std::ptr::null_mut();
    // SAFETY: a mapped buffer with room for all of it.
    unsafe {
        up.Map(0, None, Some(&mut at)).expect("mapped");
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), at.cast(), bytes.len());
        up.Unmap(0, None);
    }
    let foot = D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: SIZE[0], Height: SIZE[1], Depth: 1, RowPitch: row };
    copy(gpu, (to, plane), (&up, foot), true);
}

fn copy(gpu: &Gpu, (texture, plane): (&ID3D12Resource, u32), (buffer, foot): (&ID3D12Resource, D3D12_SUBRESOURCE_FOOTPRINT), into: bool) {
    let texture_at = D3D12_TEXTURE_COPY_LOCATION {
        pResource: std::mem::ManuallyDrop::new(Some(texture.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: plane },
    };
    let buffer_at = D3D12_TEXTURE_COPY_LOCATION {
        pResource: std::mem::ManuallyDrop::new(Some(buffer.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: 0, Footprint: foot } },
    };
    let (to, from) = if into { (&texture_at, &buffer_at) } else { (&buffer_at, &texture_at) };
    // SAFETY: a texture at home and a buffer with room for it.
    gpu.run(|list| unsafe { list.CopyTextureRegion(to, 0, 0, 0, from, None) });
}

/// The field's two halves at each pixel, in pixels.
fn read(gpu: &Gpu, field: &ID3D12Resource) -> impl Fn(u32, u32) -> [f32; 2] + use<> {
    let row = (SIZE[0] * 4).next_multiple_of(256);
    let back = committed(&gpu.device, D3D12_HEAP_TYPE_READBACK, u64::from(row * SIZE[1]), D3D12_RESOURCE_FLAG_NONE);
    let foot = D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R16G16_FLOAT, Width: SIZE[0], Height: SIZE[1], Depth: 1, RowPitch: row };
    copy(gpu, (field, 0), (&back, foot), false);
    let mut at = std::ptr::null_mut();
    // SAFETY: memory the card is through with.
    let bytes = unsafe {
        back.Map(0, None, Some(&mut at)).expect("mapped");
        std::slice::from_raw_parts(at.cast::<u8>(), (row * SIZE[1]) as usize).to_vec()
    };
    move |x, y| {
        let at = (y * row + x * 4) as usize;
        [0, 2].map(|n| {
            let half = u16::from_le_bytes([bytes[at + n], bytes[at + n + 1]]);
            // (All of them are 0 or normal and positive.)
            let value = if half == 0 { 0.0 } else { f32::from_bits((u32::from(half) << 13) + (112 << 23)) };
            value * SIZE[0] as f32
        })
    }
}

struct Street {
    depth: ID3D12Resource,
    motion: ID3D12Resource,
}

impl Street {
    fn new(gpu: &Gpu) -> Street {
        let depth = texture(&gpu.device, &plain(SIZE, DXGI_FORMAT_R32G8X24_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)).expect("a depth");
        let motion = texture(&gpu.device, &plain(SIZE, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE)).expect("motion");
        // (Near is 1: the car is at a distance of 5, the one far behind at 50.)
        fill(gpu, &depth, 0, DXGI_FORMAT_R32_TYPELESS, |x, y| (if within(CAR, x, y) || within(OTHER, x, y) { 0.02f32 } else { 0.002 }).to_le_bytes());
        fill(gpu, &depth, 1, DXGI_FORMAT_R8_TYPELESS, |x, y| [if [CAR, OTHER, FAR].iter().any(|&c| within(c, x, y)) { 0x42 } else { 0 }]);
        // The road and the other car go by, 16 pixels a frame (0x4d00 is 20, 0x4c00 is 16).
        fill(gpu, &motion, 0, DXGI_FORMAT_R16G16_TYPELESS, |x, y| {
            let [low, high] = (if within(CAR, x, y) || within(FAR, x, y) { 0u16 } else { 0x4c00 }).to_le_bytes();
            [0, 0, low, high]
        });
        Street { depth, motion }
    }

    fn of(&self, reset: bool) -> Of<'_> {
        Of { depth: &self.depth, motion: &self.motion, render: SIZE, motion_scale: [1.0; 2], flags: INVERTED, angle: 0.9, reset }
    }
}

#[test]
fn the_players_car_is_found_and_no_other() {
    let Some(gpu) = Gpu::get() else { return };
    let street = Street::new(&gpu);
    let mut car = Car::new(&gpu.device).expect("the programs");
    let mut last = None;
    // (More frames than there are views for.)
    for frame in 0..FRAMES + 3 {
        // SAFETY: textures that are there until the list has run.
        gpu.run(|list| last = Some(unsafe { car.find(&gpu.device, list, &street.of(frame == 0)) }.expect("found").clone()));
    }
    let at = read(&gpu, &last.expect("a field"));
    let near = |[a, b]: [f32; 2], want: f32| (a - want).abs() < 0.005 && (b - want).abs() < 0.005;
    for (x, y) in [(262, 202), (320, 245), (377, 287)] {
        assert!(near(at(x, y), 0.49), "the car at {x} {y}: {:?}", at(x, y));
    }
    // The other one goes by, the far one is behind a jump of the depth, the road is far off.
    for (x, y) in [(550, 245), (320, 185), (20, 340), (320, 20)] {
        assert_eq!(at(x, y)[1], 0.0, "{x} {y}");
        assert!(at(x, y)[0] < 0.4, "{x} {y}: {:?}", at(x, y));
    }
    // Just below the car is a strip of it, and further down its shadow's zone.
    let ([strip, _], [zone, before]) = (at(320, 294), at(320, 330));
    assert!((0.435..0.47).contains(&strip), "{strip}");
    assert!((0.25..0.39).contains(&zone) && before == 0.0, "{zone} {before}");
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// A kerb, a hard turn or a low rate: the car goes 10 pixels from one frame to the next, and the road and the others 16.
#[test]
fn a_car_that_was_found_is_not_lost_when_it_jumps() {
    let Some(gpu) = Gpu::get() else { return };
    let street = Street::new(&gpu);
    let jumps = |pixels: u16| {
        fill(&gpu, &street.motion, 0, DXGI_FORMAT_R16G16_TYPELESS, |x, y| {
            let [low, high] = (if within(CAR, x, y) { pixels } else { 0x4c00 }).to_le_bytes();
            [0, 0, low, high]
        });
    };
    let mut car = Car::new(&gpu.device).expect("the programs");
    let mut find = |reset| {
        let mut last = None;
        // SAFETY: textures that are there until the list has run.
        gpu.run(|list| last = Some(unsafe { car.find(&gpu.device, list, &street.of(reset)) }.expect("a field").clone()));
        let at = read(&gpu, &last.expect("a field"));
        ([at(320, 245)[0], at(377, 287)[0]].iter().all(|v| (v - 0.49).abs() < 0.005), at(550, 245)[1] == 0.0)
    };
    // (0x4900 is 10, 0x4e00 is 24, 0x5000 is 32.)
    jumps(0x4900);
    assert_eq!(find(true), (false, true), "nobody knows whose car that is");
    jumps(0);
    assert_eq!(find(false), (true, true));
    jumps(0x4900);
    assert_eq!([find(false), find(false)], [(true, true); 2]);
    jumps(0x5000);
    assert_eq!(find(false), (false, true), "too far for the same car");
}

/// The first frame after a break, at speed (`Macko/hustler-amd 8090614`): there is no mark to go by,
/// and the car goes a few pixels while the road goes many.
#[test]
fn a_car_at_speed_is_found_without_a_frame_before() {
    let Some(gpu) = Gpu::get() else { return };
    let street = Street::new(&gpu);
    let mut car = Car::new(&gpu.device).expect("the programs");
    let mut find = |pixels: u16, road: u16| {
        fill(&gpu, &street.motion, 0, DXGI_FORMAT_R16G16_TYPELESS, |x, y| {
            let [low, high] = (if within(CAR, x, y) { pixels } else { road }).to_le_bytes();
            [0, 0, low, high]
        });
        let mut last = None;
        // SAFETY: textures that are there until the list has run.
        gpu.run(|list| last = Some(unsafe { car.find(&gpu.device, list, &street.of(true)) }.expect("a field").clone()));
        let at = read(&gpu, &last.expect("a field"));
        ([at(320, 245)[0], at(377, 287)[0]].iter().all(|v| (v - 0.49).abs() < 0.005), at(550, 245)[1] == 0.0)
    };
    // (0x4900 is 10, 0x4d00 is 20, 0x5400 is 64, 0x5000 is 32, 0x5c00 is 256.)
    assert_eq!(find(0x4900, 0x5400), (true, true), "a sixth of the road's motion");
    assert_eq!(find(0x4d00, 0x5400), (false, true), "a third of it: a car that drives by");
    assert_eq!(find(0x5400, 0x5400), (false, true), "one that stands at the road's side");
    assert_eq!(find(0x5000, 0x5c00), (false, true), "too far for the same car, however fast the road is");
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

#[test]
fn a_street_without_the_car_has_no_mark() {
    let Some(gpu) = Gpu::get() else { return };
    let street = Street::new(&gpu);
    fill(&gpu, &street.depth, 1, DXGI_FORMAT_R8_TYPELESS, |x, y| [if within(CAR, x, y) { 0x41 } else { 0 }]);
    let mut car = Car::new(&gpu.device).expect("the programs");
    let mut last = None;
    // SAFETY: textures that are there until the list has run.
    gpu.run(|list| last = Some(unsafe { car.find(&gpu.device, list, &street.of(true)) }.expect("a field").clone()));
    let at = read(&gpu, &last.expect("a field"));
    // (The first row says how much the camera zooms.)
    assert!((1..SIZE[1]).all(|y| (0..SIZE[0]).all(|x| at(x, y) == [0.0; 2])));
}

#[test]
fn a_depth_without_a_stencil_is_refused_and_another_size_is_not() {
    let Some(gpu) = Gpu::get() else { return };
    let street = Street::new(&gpu);
    let mut car = Car::new(&gpu.device).expect("the programs");
    gpu.run(|list| {
        // SAFETY: textures that are there until the list has run.
        unsafe {
            assert!(car.find(&gpu.device, list, &Of { depth: &street.motion, ..street.of(true) }).is_err());
            assert!(car.find(&gpu.device, list, &Of { render: [SIZE[0] + 8, SIZE[1]], ..street.of(true) }).is_err());
            car.find(&gpu.device, list, &street.of(true)).expect("a field");
            car.find(&gpu.device, list, &Of { render: [320, 180], ..street.of(false) }).expect("a smaller field");
        }
    });
    assert_eq!(car.gone.len(), 1);
}

/// The player on foot, whose shadow the ground goes by under (`Macko/hustler-amd 5a53209`). `road`: the ground's motion as a half.
fn on_foot_case(gpu: &Gpu, road: u16, person: f32, stencil: u8) -> impl Fn(u32, u32) -> [f32; 2] + use<> {
    let street = Street::new(gpu);
    fill(gpu, &street.depth, 0, DXGI_FORMAT_R32_TYPELESS, |x, y| (if within(PERSON, x, y) { person } else { 0.002 * (y.max(100) - 80) as f32 / 180.0 }).to_le_bytes());
    fill(gpu, &street.depth, 1, DXGI_FORMAT_R8_TYPELESS, |x, y| [if within(PERSON, x, y) { stencil } else { 0 }]);
    fill(gpu, &street.motion, 0, DXGI_FORMAT_R16G16_TYPELESS, |x, y| {
        let [low, high] = (if within(PERSON, x, y) { 0 } else { road }).to_le_bytes();
        [0, 0, low, high]
    });
    let mut car = Car::new(&gpu.device).expect("the programs");
    let mut last = None;
    for frame in 0..3 {
        // SAFETY: textures that are there until the list has run.
        gpu.run(|list| last = Some(unsafe { car.find(&gpu.device, list, &street.of(frame == 0)) }.expect("found").clone()));
    }
    read(gpu, &last.expect("a field"))
}

const PERSON: [u32; 4] = [300, 140, 340, 280];

#[test]
fn on_foot_the_ground_about_the_player_is_the_shadows_zone_and_nobody_is_held() {
    let Some(gpu) = Gpu::get() else { return };
    // (0x5000 is 32. The character is as near as the ground at its feet.)
    for stencil in [0x41, 0x45] {
        let at = on_foot_case(&gpu, 0x5000, 0.0022, stencil);
        for (x, y) in [(320, 295), (360, 275), (280, 275), (400, 285)] {
            let [zone, before] = at(x, y);
            assert!((0.33..0.39).contains(&zone) && before == 0.0, "the ground at {x} {y}: {zone} {before}");
        }
        // Not the character, not what is far off, and no car anywhere.
        for (x, y) in [(320, 200), (302, 270), (5, 300), (320, 60)] {
            assert_eq!(at(x, y), [0.0; 2], "{x} {y}");
        }
        assert!((1..SIZE[1]).all(|y| (0..SIZE[0]).all(|x| at(x, y)[0] < 0.4 && at(x, y)[1] == 0.0)));
    }
    let none = |road, person, stencil| {
        let at = on_foot_case(&gpu, road, person, stencil);
        (1..SIZE[1]).all(|y| (0..SIZE[0]).all(|x| at(x, y) == [0.0; 2]))
    };
    assert!(none(0x3c00, 0.0022, 0x41), "the ground goes a pixel: standing about");
    assert!(none(0x5000, 0.02, 0x41), "nearer than the ground: a first person's hands");
    assert!(none(0x5000, 0.0002, 0x41), "far off");
    assert!(none(0x5000, 0.0022, 0x40), "a vehicle's part");
    assert!(none(0x5000, 0.0022, 3), "a thing");
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

#[test]
fn a_mark_moves_nothing() {
    for size in [[640, 360], [1712, 960], [1920, 1080], [2560, 1440], [3840, 2160], [4096, 4096]] {
        // (As a half has it: ten bits behind the point.)
        let stored = f32::from_bits((unit(size).to_bits() + 0x1000) & !0x1fff);
        assert!(size.iter().all(|&s| (stored * s as f32) < 0.5), "{size:?}");
        assert!(stored * size[0].max(size[1]) as f32 > 0.47, "{size:?} is read as no mark");
    }
}

#[test]
fn the_zoom_is_that_of_the_angle() {
    assert_eq!((zoom(None, 0.9), zoom(Some(0.9), 0.9), zoom(Some(0.9), 0.0)), (1.0, 1.0, 1.0));
    assert!(zoom(Some(0.9), 0.88) > 1.0 && zoom(Some(0.88), 0.9) < 1.0);
    assert_eq!(zoom(Some(1.5), 0.5), 1.1);
}

/// Wave 28: at `1920x1080` Native AA with wide vehicle FOV (`+18..+24 deg` speed FOV), a low sports car sits
/// above `y = 0.60` (outside the legacy `Anchor = 0.75 +/- 0.15` reach) and shifts `> 24 px` over bumps at low FPS.
/// Verifies our `Anchor = 0.66 / Reach = 0.24` + `ResScale()` finds the car, holds a `30 px` bump, and ignores traffic.
#[test]
fn wide_fov_1080p_car_higher_in_frame_is_found_and_held() {
    let Some(gpu) = Gpu::get() else { return };
    const HD: [u32; 2] = [1920, 1080];
    // Car strictly above y = 0.60 (`y = 518..637`, center `y = 577 = 0.534`), outside legacy `y >= 648` reach.
    const WIDE_CAR: [u32; 4] = [820, 518, 1100, 637];
    const TRAFFIC: [u32; 4] = [1480, 518, 1740, 637];

    let fill_hd = |to: &ID3D12Resource, plane: u32, format: DXGI_FORMAT, value: &dyn Fn(u32, u32) -> Vec<u8>, bpp: u32| {
        let row = (HD[0] * bpp).next_multiple_of(256);
        let up = committed(&gpu.device, D3D12_HEAP_TYPE_UPLOAD, u64::from(row * HD[1]), D3D12_RESOURCE_FLAG_NONE);
        let mut bytes = vec![0u8; (row * HD[1]) as usize];
        for y in 0..HD[1] {
            for x in 0..HD[0] {
                let at = (y * row + x * bpp) as usize;
                let v = value(x, y);
                bytes[at..at + bpp as usize].copy_from_slice(&v);
            }
        }
        let mut at = std::ptr::null_mut();
        // SAFETY: mapped upload buffer with exact capacity.
        unsafe {
            up.Map(0, None, Some(&mut at)).expect("mapped");
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), at.cast(), bytes.len());
            up.Unmap(0, None);
        }
        let foot = D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: HD[0], Height: HD[1], Depth: 1, RowPitch: row };
        copy(&gpu, (to, plane), (&up, foot), true);
    };

    let depth = texture(&gpu.device, &plain(HD, DXGI_FORMAT_R32G8X24_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)).expect("depth");
    let motion = texture(&gpu.device, &plain(HD, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE)).expect("motion");
    fill_hd(&depth, 0, DXGI_FORMAT_R32_TYPELESS, &|x, y| (if within(WIDE_CAR, x, y) || within(TRAFFIC, x, y) { 0.02f32 } else { 0.002 }).to_le_bytes().to_vec(), 4);
    fill_hd(&depth, 1, DXGI_FORMAT_R8_TYPELESS, &|x, y| vec![if within(WIDE_CAR, x, y) || within(TRAFFIC, x, y) { 0x42 } else { 0 }], 1);
    let set_motion = |car_half: u16| {
        fill_hd(
            &motion,
            0,
            DXGI_FORMAT_R16G16_TYPELESS,
            &|x, y| {
                let [lo, hi] = (if within(WIDE_CAR, x, y) { car_half } else { 0x5200u16 }).to_le_bytes();
                vec![0, 0, lo, hi]
            },
            4,
        );
    };

    let read_hd = |field: &ID3D12Resource, px: u32, py: u32| -> [f32; 2] {
        let row = (HD[0] * 4).next_multiple_of(256);
        let back = committed(&gpu.device, D3D12_HEAP_TYPE_READBACK, u64::from(row * HD[1]), D3D12_RESOURCE_FLAG_NONE);
        let foot = D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R16G16_FLOAT, Width: HD[0], Height: HD[1], Depth: 1, RowPitch: row };
        copy(&gpu, (field, 0), (&back, foot), false);
        let mut at = std::ptr::null_mut();
        // SAFETY: completed readback buffer.
        let bytes = unsafe {
            back.Map(0, None, Some(&mut at)).expect("mapped");
            let slice = std::slice::from_raw_parts(at.cast::<u8>(), (row * HD[1]) as usize).to_vec();
            back.Unmap(0, None);
            slice
        };
        let off = (py * row + px * 4) as usize;
        [0, 2].map(|n| {
            let half = u16::from_le_bytes([bytes[off + n], bytes[off + n + 1]]);
            let val = if half == 0 { 0.0 } else { f32::from_bits((u32::from(half) << 13) + (112 << 23)) };
            val * HD[0] as f32
        })
    };

    let mut car = Car::new(&gpu.device).expect("car programs");
    let of = |reset| Of { depth: &depth, motion: &motion, render: HD, motion_scale: [1.0; 2], flags: INVERTED, angle: 1.15, reset };

    // Frame 0: car moving 5 px (`0x4500`, > old 4 px StillPx, <= 6 px at 1080p) at y=0.534 is locked immediately.
    set_motion(0x4500);
    let mut f0 = None;
    // SAFETY: live textures for this command list.
    gpu.run(|list| f0 = Some(unsafe { car.find(&gpu.device, list, &of(true)) }.expect("f0").clone()));
    let f0 = f0.unwrap();
    assert!((read_hd(&f0, 960, 577)[0] - 0.49).abs() < 0.005, "wide-FOV 1080p car must lock on frame 0: {:?}", read_hd(&f0, 960, 577));
    assert_eq!(read_hd(&f0, 1600, 577)[1], 0.0, "traffic must remain unmarked");

    // Frame 1: 30 px (`0x4f80`, > old 24 px HeldPx, <= 36 px at 1080p) bump stays held!
    set_motion(0x4f80);
    let mut f1 = None;
    // SAFETY: live textures for this command list.
    gpu.run(|list| f1 = Some(unsafe { car.find(&gpu.device, list, &of(false)) }.expect("f1").clone()));
    let f1 = f1.unwrap();
    assert!((read_hd(&f1, 960, 577)[0] - 0.49).abs() < 0.005, "30 px bump at 1080p must stay held: {:?}", read_hd(&f1, 960, 577));
    assert_eq!(read_hd(&f1, 1600, 577)[1], 0.0, "traffic must stay unmarked");

    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// Wave 29: verifies the three live-FG ghosting fixes on the RX 6950 XT:
/// 1. Background road 2-3 px outside the outer rear wheel arch is NOT marked `body` (`< 0.47`, zero frozen road halo).
/// 2. Sunlit road 16 px beside the rear tires is NOT in the hard disocclusion strip (`< 0.435`, zero box seam).
/// 3. Recessed rear diffuser fins (`6%` deeper than bumper on `Vehicle` stencil) ARE locked as `body` (`0.49`).
#[test]
fn wheel_arch_background_has_no_wide_halo_and_recessed_diffuser_locks() {
    let Some(gpu) = Gpu::get() else { return };
    const HD: [u32; 2] = [1920, 1080];
    const BODY_RECT: [u32; 4] = [820, 560, 1100, 720];
    // Recessed diffuser strip directly below the rear bumper, 6% deeper (`0.02 / 1.06 = 0.01887`, vehicle stencil 0x40).
    const DIFFUSER: [u32; 4] = [880, 720, 1040, 738];

    let fill_hd = |to: &ID3D12Resource, plane: u32, format: DXGI_FORMAT, value: &dyn Fn(u32, u32) -> Vec<u8>, bpp: u32| {
        let row = (HD[0] * bpp).next_multiple_of(256);
        let up = committed(&gpu.device, D3D12_HEAP_TYPE_UPLOAD, u64::from(row * HD[1]), D3D12_RESOURCE_FLAG_NONE);
        let mut bytes = vec![0u8; (row * HD[1]) as usize];
        for y in 0..HD[1] {
            for x in 0..HD[0] {
                let at = (y * row + x * bpp) as usize;
                let v = value(x, y);
                bytes[at..at + bpp as usize].copy_from_slice(&v);
            }
        }
        let mut at = std::ptr::null_mut();
        // SAFETY: mapped upload buffer with exact capacity.
        unsafe {
            up.Map(0, None, Some(&mut at)).expect("mapped");
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), at.cast(), bytes.len());
            up.Unmap(0, None);
        }
        let foot = D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: HD[0], Height: HD[1], Depth: 1, RowPitch: row };
        copy(&gpu, (to, plane), (&up, foot), true);
    };

    let depth = texture(&gpu.device, &plain(HD, DXGI_FORMAT_R32G8X24_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)).expect("depth");
    let motion = texture(&gpu.device, &plain(HD, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE)).expect("motion");
    fill_hd(
        &depth,
        0,
        DXGI_FORMAT_R32_TYPELESS,
        &|x, y| {
            let z = if within(BODY_RECT, x, y) {
                0.02f32
            } else if within(DIFFUSER, x, y) {
                0.01887f32 // 1.06x farther than bumper — exceeded old JumpRatio=1.04!
            } else {
                0.002f32
            };
            z.to_le_bytes().to_vec()
        },
        4,
    );
    fill_hd(
        &depth,
        1,
        DXGI_FORMAT_R8_TYPELESS,
        &|x, y| {
            let s = if within(BODY_RECT, x, y) {
                0x42u8
            } else if within(DIFFUSER, x, y) {
                0x40u8 // non-body vehicle part stencil (diffuser/trim)
            } else {
                0u8
            };
            vec![s]
        },
        1,
    );
    fill_hd(
        &motion,
        0,
        DXGI_FORMAT_R16G16_TYPELESS,
        &|x, y| {
            let [lo, hi] = (if within(BODY_RECT, x, y) || within(DIFFUSER, x, y) { 0u16 } else { 0x5200u16 }).to_le_bytes();
            vec![0, 0, lo, hi]
        },
        4,
    );

    let mut car = Car::new(&gpu.device).expect("car programs");
    let of = |reset| Of { depth: &depth, motion: &motion, render: HD, motion_scale: [1.0; 2], flags: INVERTED, angle: 1.0, reset };
    let mut last = None;
    for i in 0..2 {
        // SAFETY: live textures for this command list.
        gpu.run(|list| last = Some(unsafe { car.find(&gpu.device, list, &of(i == 0)) }.expect("field").clone()));
    }
    let field = last.unwrap();

    let row = (HD[0] * 4).next_multiple_of(256);
    let back = committed(&gpu.device, D3D12_HEAP_TYPE_READBACK, u64::from(row * HD[1]), D3D12_RESOURCE_FLAG_NONE);
    let foot = D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R16G16_FLOAT, Width: HD[0], Height: HD[1], Depth: 1, RowPitch: row };
    copy(&gpu, (&field, 0), (&back, foot), false);
    let mut at = std::ptr::null_mut();
    // SAFETY: completed readback buffer.
    let bytes = unsafe {
        back.Map(0, None, Some(&mut at)).expect("mapped");
        let slice = std::slice::from_raw_parts(at.cast::<u8>(), (row * HD[1]) as usize).to_vec();
        back.Unmap(0, None);
        slice
    };
    let read_px = |px: u32, py: u32| -> [f32; 2] {
        let off = (py * row + px * 4) as usize;
        [0, 2].map(|n| {
            let half = u16::from_le_bytes([bytes[off + n], bytes[off + n + 1]]);
            let val = if half == 0 { 0.0 } else { f32::from_bits((u32::from(half) << 13) + (112 << 23)) };
            val * HD[0] as f32
        })
    };

    // 1. Recessed rear diffuser fin pixel MUST be locked into body (0.49), not left in strip/background!
    let diff_px = read_px(960, 730);
    assert!((diff_px[0] - 0.49).abs() < 0.005 && (diff_px[1] - 0.49).abs() < 0.005, "recessed diffuser must lock as body: {diff_px:?}");

    // 2. Background road 2 px outside left/right outer rear wheel arch MUST NOT be body (0.49)!
    let left_halo = read_px(817, 680);
    let right_halo = read_px(1102, 680);
    assert!(left_halo[0] < 0.47, "2 px outside left wheel arch must not freeze road halo: {left_halo:?}");
    assert!(right_halo[0] < 0.47, "2 px outside right wheel arch must not freeze road halo: {right_halo:?}");

    // 3. Sunlit road 16 px beside the rear tire MUST NOT fall into the hard disocclusion strip (0.435..0.47)!
    let side_road = read_px(803, 728);
    assert!(side_road[0] < 0.435, "16 px beside rear tire must not trigger hard strip box: {side_road:?}");

    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}
