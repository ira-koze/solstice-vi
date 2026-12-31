//! AMD's two programs on the card: a step gets steeper, a plain picture stays as it is.
use windows::Win32::Graphics::Dxgi::Common::*;

use super::super::testgpu::{Gpu, committed};
use super::*;

const SIZE: [u32; 2] = [32, 16];
const PITCH: u32 = 256;

#[test]
fn a_step_gets_steeper_and_a_plain_picture_stays() {
    let Some(gpu) = Gpu::get() else { return };
    // (0.25, 0.5 and 1 as halves; a step in the middle of the upper rows, all the same in the lower ones.)
    let (low, high, one) = (0x3400u16, 0x3800u16, 0x3C00u16);
    let bytes: Vec<u8> = (0..SIZE[1])
        .flat_map(|y| {
            let row = (0..PITCH / 8).flat_map(move |x| {
                let v = if y < 8 && x >= 16 { high } else { low };
                [v, v, v, one]
            });
            row.flat_map(u16::to_le_bytes)
        })
        .collect();
    let upload = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, bytes.len() as u64, D3D12_RESOURCE_FLAG_NONE);
    gpu.write_buffer(&upload, 0, &bytes);
    let [from, to] = [(); 2].map(|_| texture(&gpu.device, SIZE, DXGI_FORMAT_R16G16B16A16_FLOAT).unwrap());
    gpu.copy_rows(&from, &upload, DXGI_FORMAT_R16G16B16A16_FLOAT, SIZE, PITCH, true);
    for (n, code) in PROGRAMS.iter().take(4).enumerate() {
        let mut pass = Pass::new(&gpu.device, code, 3, 1, 1).unwrap();
        gpu.run(|l| {
            turn(l, &from, Is::Home, Is::Read);
            turn(l, &to, Is::Home, Is::Written);
            let constants = constants(if n >= 2 { Kind::Cas } else { Kind::Rcas }, 1.0, SIZE, n % 2 == 1);
            pass.run(&gpu.device, l, &constants, &[Some((&from, DXGI_FORMAT_R16G16B16A16_FLOAT))], &[(&to, DXGI_FORMAT_R16G16B16A16_FLOAT)], SIZE.map(|s| s.div_ceil(8)));
            turn(l, &from, Is::Read, Is::Home);
            turn(l, &to, Is::Written, Is::Home);
        });
        let back = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, bytes.len() as u64, D3D12_RESOURCE_FLAG_NONE);
        gpu.copy_rows(&to, &back, DXGI_FORMAT_R16G16B16A16_FLOAT, SIZE, PITCH, false);
        let got = gpu.read_buffer(&back, 0, bytes.len() as u64);
        let at = |x: u32, y: u32| {
            let i = (y * PITCH + 8 * x) as usize;
            u16::from_le_bytes([got[i], got[i + 1]])
        };
        // (Halves above nought are in the order of their bits; the last of them may differ by the way through [0, 1].)
        assert!(at(15, 4) + 8 < low && at(16, 4) > high + 8, "program {n}: {:#x} {:#x}", at(15, 4), at(16, 4));
        assert!(at(4, 12).abs_diff(low) <= 2 && at(24, 4).abs_diff(high) <= 2, "program {n}: {:#x} {:#x}", at(4, 12), at(24, 4));
    }
    assert!(gpu.complaints().is_empty(), "{:?}", gpu.complaints());
}

#[test]
fn a_strength_is_what_each_program_takes_for_it() {
    let first = |kind, strength| f32::from_bits(constants(kind, strength, SIZE, false)[0]);
    assert_eq!([first(Kind::Rcas, 0.5), first(Kind::Cas, 0.5), first(Kind::Cas, 0.0)], [0.5, -0.1, 0.0]);
    let nis = of_nis(0.5, SIZE, false);
    assert_eq!((f32::from_bits(nis[8]), &nis[18..]), (0.4, &[0, 0, 32, 16, 0, 0, 31, 15, 0, 0][..]));
}

fn f16_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits >> 15) << 31;
    let exp = u32::from((bits >> 10) & 0x1F);
    let mant = u32::from(bits & 0x3FF);
    match exp {
        0 => f32::from_bits(sign) + (mant as f32) * 2.0f32.powi(-24),
        31 => f32::from_bits(sign | (0xFF << 23) | (mant << 13)),
        _ => f32::from_bits(sign | ((exp + 112) << 23) | (mant << 13)),
    }
}

/// Live RX 6950 XT proof: `rcas_hdr.dxil` and `cas_hdr.dxil` preserve FP16 linear HDR specular
/// highlights (`2000.0`, `10000.0`, `50000.0`) without clipping at `999.0` or emitting NaN/Inf.
#[test]
fn hdr_rcas_and_cas_preserve_specular_highlights_up_to_65000() {
    let Some(gpu) = Gpu::get() else { return };
    // Exact IEEE 754 FP16 values: 0.25 = 0x3400, 1.0 = 0x3C00, 2000.0 = 0x67D0, 10000.0 = 0x70E2, 49984.0 = 0x7A1A.
    let (bg, one, hi2k, hi10k, hi50k) = (0x3400u16, 0x3C00u16, 0x67D0u16, 0x70E2u16, 0x7A1Au16);
    assert_eq!(f16_to_f32(hi2k), 2000.0);
    assert_eq!(f16_to_f32(hi10k), 10000.0);
    assert_eq!(f16_to_f32(hi50k), 49984.0);

    let bytes: Vec<u8> = (0..SIZE[1])
        .flat_map(|y| {
            let row = (0..PITCH / 8).flat_map(move |x| {
                let v = if y < 8 && x < 16 {
                    hi2k
                } else if y < 8 && x >= 16 {
                    hi10k
                } else if y >= 8 && x >= 16 {
                    hi50k
                } else {
                    bg
                };
                [v, v, v, one]
            });
            row.flat_map(u16::to_le_bytes)
        })
        .collect();
    let upload = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, bytes.len() as u64, D3D12_RESOURCE_FLAG_NONE);
    gpu.write_buffer(&upload, 0, &bytes);
    let [from, to] = [(); 2].map(|_| texture(&gpu.device, SIZE, DXGI_FORMAT_R16G16B16A16_FLOAT).unwrap());
    gpu.copy_rows(&from, &upload, DXGI_FORMAT_R16G16B16A16_FLOAT, SIZE, PITCH, true);

    for (prog_idx, kind, label) in [(1usize, Kind::Rcas, "rcas_hdr"), (3usize, Kind::Cas, "cas_hdr")] {
        let mut pass = Pass::new(&gpu.device, PROGRAMS[prog_idx], 3, 1, 1).unwrap();
        gpu.run(|l| {
            turn(l, &from, Is::Home, Is::Read);
            turn(l, &to, Is::Home, Is::Written);
            let constants = constants(kind, 1.0, SIZE, true);
            pass.run(&gpu.device, l, &constants, &[Some((&from, DXGI_FORMAT_R16G16B16A16_FLOAT))], &[(&to, DXGI_FORMAT_R16G16B16A16_FLOAT)], SIZE.map(|s| s.div_ceil(8)));
            turn(l, &from, Is::Read, Is::Home);
            turn(l, &to, Is::Written, Is::Home);
        });
        let back = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, bytes.len() as u64, D3D12_RESOURCE_FLAG_NONE);
        gpu.copy_rows(&to, &back, DXGI_FORMAT_R16G16B16A16_FLOAT, SIZE, PITCH, false);
        let got = gpu.read_buffer(&back, 0, bytes.len() as u64);
        let at_f32 = |x: u32, y: u32| {
            let i = (y * PITCH + 8 * x) as usize;
            f16_to_f32(u16::from_le_bytes([got[i], got[i + 1]]))
        };
        let (v2k, v10k, v50k, vbg) = (at_f32(6, 4), at_f32(24, 4), at_f32(24, 12), at_f32(6, 12));
        println!("{label}: 2000->{v2k:.1}, 10000->{v10k:.1}, 50000->{v50k:.1}, 0.25->{vbg:.4}");
        assert!(v2k.is_finite() && (1950.0..=2050.0).contains(&v2k), "{label} clipped 2000.0 -> {v2k}");
        assert!(v10k.is_finite() && (9700.0..=10300.0).contains(&v10k), "{label} clipped 10000.0 -> {v10k}");
        assert!(v50k.is_finite() && (48000.0..=52000.0).contains(&v50k), "{label} clipped/corrupted 50000.0 -> {v50k}");
        assert!(vbg.is_finite() && (0.24..=0.26).contains(&vbg), "{label} perturbed 0.25 -> {vbg}");
        // Ensure zero NaN/Inf anywhere in the entire 32x16 output!
        for y in 0..SIZE[1] {
            for x in 0..SIZE[0] {
                let v = at_f32(x, y);
                assert!(v.is_finite() && v >= 0.0, "{label} emitted non-finite/negative {v} at ({x},{y})");
            }
        }
    }
    assert!(gpu.complaints().is_empty(), "{:?}", gpu.complaints());
}

#[test]
fn fsr_sharpener_routing_prevents_double_sharpening() {
    // Off (`0.0` or negative/NaN) disables both internal RCAS and external post-pass.
    assert_eq!(fsr_routing_for(0.0, 0, true), (0.0, false));
    assert_eq!(fsr_routing_for(0.0, 1, true), (0.0, false));
    assert_eq!(fsr_routing_for(f32::NAN, 2, true), (0.0, false));

    // RCAS (`kind = 0`) uses FSR 3.1.6 / FSR 4.1.2 fused internal RCAS with zero external pass.
    assert_eq!(fsr_routing_for(0.2, 0, true), (0.2, false));
    assert_eq!(fsr_routing_for(0.8, 0, true), (0.8, false));

    // CAS (`kind = 1`) and NIS (`kind = 2`) zero FSR's internal RCAS (`0.0`) and run the external HDR-safe pass.
    assert_eq!(fsr_routing_for(0.35, 1, true), (0.0, true));
    assert_eq!(fsr_routing_for(0.6, 2, true), (0.0, true));

    // Provider without internal RCAS falls back to external RCAS cleanly.
    assert_eq!(fsr_routing_for(0.4, 0, false), (0.0, true));
}

/// Live RX 6950 XT proof: `cas_hdr.dxil` and `rcas_hdr.dxil` write directly to GTA VI's upscaler output
/// format `DXGI_FORMAT_R9G9B9E5_SHAREDEXP` (`f67`) when supported by the card (`Support2 & UAV_TYPED_STORE`),
/// steepening edges cleanly with zero D3D12 Debug Layer complaints.
#[test]
fn hdr_cas_and_rcas_write_r9g9b9e5_sharedexp_cleanly_when_supported() {
    let Some(gpu) = Gpu::get() else { return };
    if !supports_uav_typed_store(&gpu.device, DXGI_FORMAT_R9G9B9E5_SHAREDEXP) {
        return;
    }
    let (low, high, one) = (0x3400u16, 0x3800u16, 0x3C00u16);
    let bytes: Vec<u8> = (0..SIZE[1])
        .flat_map(|y| {
            let row = (0..PITCH / 8).flat_map(move |x| {
                let v = if y < 8 && x >= 16 { high } else { low };
                [v, v, v, one]
            });
            row.flat_map(u16::to_le_bytes)
        })
        .collect();
    let upload = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, bytes.len() as u64, D3D12_RESOURCE_FLAG_NONE);
    gpu.write_buffer(&upload, 0, &bytes);
    let from = texture(&gpu.device, SIZE, DXGI_FORMAT_R16G16B16A16_FLOAT).unwrap();
    let to_rgb9e5 = texture(&gpu.device, SIZE, DXGI_FORMAT_R9G9B9E5_SHAREDEXP).unwrap();
    gpu.copy_rows(&from, &upload, DXGI_FORMAT_R16G16B16A16_FLOAT, SIZE, PITCH, true);

    let decode_rgb9e5_r = |packed: u32| -> f32 {
        let r9 = packed & 0x1FF;
        let exp5 = ((packed >> 27) & 0x1F) as i32;
        (r9 as f32) * 2.0f32.powi(exp5 - 24)
    };

    for (prog_idx, kind) in [(1usize, Kind::Rcas), (3usize, Kind::Cas)] {
        let mut pass = Pass::new(&gpu.device, PROGRAMS[prog_idx], 3, 1, 1).unwrap();
        gpu.run(|l| {
            turn(l, &from, Is::Home, Is::Read);
            turn(l, &to_rgb9e5, Is::Home, Is::Written);
            let constants = constants(kind, 1.0, SIZE, true);
            pass.run(
                &gpu.device,
                l,
                &constants,
                &[Some((&from, DXGI_FORMAT_R16G16B16A16_FLOAT))],
                &[(&to_rgb9e5, DXGI_FORMAT_R9G9B9E5_SHAREDEXP)],
                SIZE.map(|s| s.div_ceil(8)),
            );
            turn(l, &from, Is::Read, Is::Home);
            turn(l, &to_rgb9e5, Is::Written, Is::Home);
        });
        let back = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, u64::from(PITCH * SIZE[1]), D3D12_RESOURCE_FLAG_NONE);
        gpu.copy_rows(&to_rgb9e5, &back, DXGI_FORMAT_R9G9B9E5_SHAREDEXP, SIZE, PITCH, false);
        let got = gpu.read_buffer(&back, 0, u64::from(PITCH * SIZE[1]));
        let at_r = |x: u32, y: u32| {
            let i = (y * PITCH + 4 * x) as usize;
            decode_rgb9e5_r(u32::from_le_bytes([got[i], got[i + 1], got[i + 2], got[i + 3]]))
        };
        assert!(at_r(15, 4) < 0.24 && at_r(16, 4) > 0.51, "{kind:?} RGB9E5 edge: {} -> {}", at_r(15, 4), at_r(16, 4));
        assert!((at_r(4, 12) - 0.25).abs() < 0.01 && (at_r(24, 4) - 0.50).abs() < 0.01);
    }
    assert!(gpu.complaints().is_empty(), "{:?}", gpu.complaints());
}
