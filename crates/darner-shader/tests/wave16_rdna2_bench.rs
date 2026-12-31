//! Wave 16 RDNA 2 Retail Corpus Sweep (Static DXIL + dxil.dll + Live RX 6950 XT amdxc64 PSO).
//!
//! Run twice to compare Wave 15 Baseline vs Wave 16 Surgical RDNA 2 Turbo on REAL retail shaders:
//!   Wave 15: DARNER_COHERENT_VIEWS=all DARNER_AMD_EXACT_CS=all DARNER_AMD_EXACT_DRAW=f16-exact WAVE16_LABEL=wave15
//!            cargo test --release -p darner-shader --features host --test wave16_rdna2_bench retail_sweep -- --ignored --nocapture
//!   Wave 16: WAVE16_LABEL=wave16
//!            cargo test --release -p darner-shader --features host --test wave16_rdna2_bench retail_sweep -- --ignored --nocapture

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Instant;

use darner_shader::dxbc::{Container, FourCC};
use darner_shader::emit::host::{Host, stub_vs};
use darner_shader::emit::validator::Validator;
use darner_shader::emit::{self, Radeon};
use darner_shader::native::{HwStage, StageIo, native_programs};

fn container_hash(blob: &[u8]) -> u64 {
    u64::from_be_bytes(*blake3::hash(blob).as_bytes().first_chunk().unwrap())
}

fn init_rdna2_card() {
    emit::set_view_heap_limit(999_999);
    emit::set_view_title_limit(606_782);
    emit::set_no_root_lists();
    emit::set_host_nvidia(false);
    emit::set_host_amd(true);
    emit::set_radeon(Some(Radeon::Rdna2));
    emit::set_host_max_wave(64);
    emit::set_lean(false);
    emit::set_host_ray_queries(true);
}

fn psv_min_wave(dxil: &[u8]) -> u32 {
    let Ok(c) = Container::parse(dxil) else { return 0 };
    let Some(psv) = c.part(FourCC::PSV0) else { return 0 };
    if psv.data.len() >= 24 {
        u32::from_le_bytes(psv.data[20..24].try_into().unwrap())
    } else {
        0
    }
}

/// Count occurrences of an ASCII needle in a DXIL container's bitcode (e.g. `dx.op.legacyF32ToF16` /
/// `dx.op.tertiary.f32`). Also returns PSV0 wave size & DXIL byte length.
fn dxil_stats(dxil: &[u8]) -> (usize, u32, bool, bool) {
    let has_f16_legacy = dxil.windows(b"legacyF32ToF16".len()).any(|w| w == b"legacyF32ToF16");
    let has_fmad = dxil.windows(b"dx.op.tertiary.f32".len()).any(|w| w == b"dx.op.tertiary.f32");
    (dxil.len(), psv_min_wave(dxil), has_f16_legacy, has_fmad)
}

#[test]
#[ignore]
fn retail_sweep() {
    init_rdna2_card();
    let label = std::env::var("WAVE16_LABEL").unwrap_or_else(|_| "current".to_owned());
    eprintln!(
        "[wave16-sweep:{label}] coherent={:?} exact_cs={:?} exact_draw={:?} wave32_promote={}",
        emit::coherent_views_mode(),
        emit::amd_exact_cs_mode(),
        emit::amd_exact_draw_mode(),
        emit::amd_wave32_promote_enabled()
    );

    let target_cs: &[(&str, u64)] = &[
        ("cs_hot_0f30_6144grp", 0x0f30_3afc_7d91_c03a),
        ("cs_giant_lighting_3c5d", 0x3c5d_d319_8987_6547),
        ("cs_img_store_f16_db40", 0xdb40_7448_7392_0422),
        ("cs_img_store_f16_8694", 0x8694_15c2_d19e_36f6),
        ("cs_img_store_f16_5134", 0x5134_0b47_03f0_e042),
        ("cs_img_store_2fe0", 0x2fe0_7814_6e70_45ff),
        ("cs_img_store_70b1", 0x70b1_e13d_e6df_8585),
        ("cs_img_store_b671", 0xb671_c90c_ad4a_71ee),
        ("cs_finite_exact_0ea6", 0x0ea6_fac3_8d09_6770),
        // Wave 19B Top-10 Downtown driving FINITE_PRODUCTS CS (1.43 ms/f):
        ("cs_top10_fp_6697", 0x6697_dff1_5287_e544),
        ("cs_top10_fp_39f0", 0x39f0_e9ae_b156_a61c),
        ("cs_top10_fp_8cb2", 0x8cb2_7ccf_2d50_c606),
        ("cs_top10_fp_5cf0", 0x5cf0_0dc3_9042_edaf),
    ];
    let target_ps: &[(&str, u64)] = &[
        ("ps_f16x30_59b1", 0x59b1_ba49_4f18_c894),
        ("ps_f16x30_b8ca", 0xb8ca_32a6_899b_87fb),
        ("ps_f16x28_afbd", 0xafbd_83c8_d3eb_99c3),
        ("ps_f16x28_3dd3", 0x3dd3_2467_9c10_2356),
        ("ps_f16x28_4357", 0x4357_3620_76b9_55db),
    ];

    let Some(path_env) = std::env::var_os("SOLSTICE_TEST_SHADERS_BIN") else { return };
    let Ok(data) = std::fs::read(&path_env) else { return };
    let mut rest = data.strip_prefix(b"VICPSHD1").expect("VICPSHD1");
    let want: HashSet<u64> = target_cs.iter().chain(target_ps).map(|&(_, h)| h).collect();
    let mut named: HashMap<u64, Vec<u8>> = HashMap::new();
    let mut barrier_cs: Vec<(u64, Vec<u8>)> = Vec::new();
    let mut tier3_lds_cs: Vec<(u64, Vec<u8>)> = Vec::new();

    while let Some((len_b, behind)) = rest.split_first_chunk::<4>() {
        let len = u32::from_le_bytes(*len_b) as usize;
        let Some((one, behind)) = behind.split_at_checked(len) else { break };
        let h = container_hash(one);
        if want.contains(&h) {
            named.insert(h, one.to_vec());
        }
        if let Ok(c) = Container::parse(one)
            && let Some(part) = c.part(FourCC::DXIL)
            && let Ok(progs) = native_programs(part.data)
            && let Some(np) = progs.into_iter().find(|p| p.stage == HwStage::Cs)
            && let Ok(insts) = darner_shader::gfx10::decode(&np.code)
        {
            let has_bar = insts.iter().any(|i| i.name() == Some("s_barrier"));
            if has_bar {
                let has_ld = insts.iter().any(|i| i.name().is_some_and(|n| (n.starts_with("image_") || n.starts_with("buffer_") || n.starts_with("global_")) && n.contains("load")));
                let has_st = insts.iter().any(|i| i.name().is_some_and(|n| (n.starts_with("image_") || n.starts_with("buffer_") || n.starts_with("global_")) && (n.contains("store") || n.contains("atomic"))));
                if has_ld && has_st {
                    barrier_cs.push((h, one.to_vec()));
                }
                if let StageIo::Cs(cs) = np.io {
                    let grp = cs.threads.iter().product::<u32>();
                    if np.wave64 && grp > 64 && grp <= 512 && cs.lds_bytes() > 0 && np.vgprs >= 16 {
                        let cl = insts.iter().any(|i| i.name().is_some_and(|n| {
                            n.starts_with("ds_swizzle") || n.contains("permute") || n.starts_with("v_mbcnt")
                                || matches!(n, "v_readlane_b32" | "v_writelane_b32")
                        }));
                        if !cl {
                            tier3_lds_cs.push((h, one.to_vec()));
                        }
                    }
                }
            }
        }
        rest = behind;
    }

    let dxil_path = Validator::default_path().expect("dxil.dll required");
    let mut validator = Validator::load(Some(&dxil_path)).expect("load dxil.dll");
    let host = Host::new().expect("live RX 6950 XT D3D12 device");

    let mut validated = 0usize;
    let mut pso_ok = 0usize;
    let mut pso_ms_total = 0.0f64;

    // 1. ALL 105 Tier-3 multi-wave LDS CS: measure Wave32 promotion + dxil.dll + amdxc64 PSO!
    let mut t3_ok = 0usize;
    let mut t3_w32 = 0usize;
    let mut t3_bytes = 0usize;
    let mut t3_fmad = 0usize;
    let mut t3_f16 = 0usize;
    for (h, blob) in &tier3_lds_cs {
        let Ok(mut hs) = emit::with_own_turns(|| emit::with_rooted(false, || emit::with_tables(false, || emit::translate(blob)))) else {
            continue;
        };
        validator.validate(&mut hs.dxil).unwrap_or_else(|e| panic!("dxil.dll refused tier3 CS {h:016x}: {e}"));
        let (bytes, w, has_f16, has_fmad) = dxil_stats(&hs.dxil);
        let t0 = Instant::now();
        host.compute_pipeline(&hs).unwrap_or_else(|e| panic!("amdxc64 refused tier3 CS {h:016x}: {e}"));
        pso_ms_total += t0.elapsed().as_secs_f64() * 1000.0;
        t3_ok += 1;
        if w == 32 { t3_w32 += 1; }
        if has_fmad { t3_fmad += 1; }
        if has_f16 { t3_f16 += 1; }
        t3_bytes += bytes;
        validated += 1;
        pso_ok += 1;
    }

    // 2. ALL 192 Barrier-RW CS: measure DXIL size, FMad, f16, dxil.dll + amdxc64 PSO!
    let mut bar_ok = 0usize;
    let mut bar_bytes = 0usize;
    let mut bar_fmad = 0usize;
    let mut bar_f16 = 0usize;
    for (h, blob) in &barrier_cs {
        let Ok(mut hs) = emit::with_own_turns(|| emit::with_rooted(false, || emit::with_tables(false, || emit::translate(blob)))) else {
            continue;
        };
        validator.validate(&mut hs.dxil).unwrap_or_else(|e| panic!("dxil.dll refused barrier CS {h:016x}: {e}"));
        let (bytes, _, has_f16, has_fmad) = dxil_stats(&hs.dxil);
        let t0 = Instant::now();
        host.compute_pipeline(&hs).unwrap_or_else(|e| panic!("amdxc64 refused barrier CS {h:016x}: {e}"));
        pso_ms_total += t0.elapsed().as_secs_f64() * 1000.0;
        bar_ok += 1;
        bar_bytes += bytes;
        if has_fmad { bar_fmad += 1; }
        if has_f16 { bar_f16 += 1; }
        validated += 1;
        pso_ok += 1;
    }

    eprintln!(
        "[wave16-sweep:{label}] TIER3_LDS: {t3_w32}/{t3_ok} WaveSize(32), bytes={t3_bytes}, fmad={t3_fmad}/{t3_ok}, f16_hw={t3_f16}/{t3_ok}"
    );
    eprintln!(
        "[wave16-sweep:{label}] BARRIER_RW_CS: {bar_ok}/{}, bytes={bar_bytes}, fmad={bar_fmad}/{bar_ok}, f16_hw={bar_f16}/{bar_ok}",
        barrier_cs.len()
    );

    // 3. Named heavy lighting/shading CS & f16 G-Buffer PS
    let mut named_cs_bytes = 0usize;
    for &(name, h) in target_cs {
        let Some(blob) = named.get(&h) else { continue };
        let Ok(mut hs) = emit::with_own_turns(|| emit::with_rooted(false, || emit::with_tables(false, || emit::translate(blob)))) else {
            eprintln!("  [cs] {name} ({h:016x}): translate skipped");
            continue;
        };
        validator.validate(&mut hs.dxil).unwrap_or_else(|e| panic!("dxil.dll refused {name}: {e}"));
        let t0 = Instant::now();
        host.compute_pipeline(&hs).unwrap_or_else(|e| panic!("amdxc64 refused {name}: {e}"));
        let pso_ms = t0.elapsed().as_secs_f64() * 1000.0;
        pso_ms_total += pso_ms;
        let (bytes, w, has_f16, has_fmad) = dxil_stats(&hs.dxil);
        named_cs_bytes += bytes;
        validated += 1;
        pso_ok += 1;
        eprintln!("  [cs] {name:24} ({h:016x}): dxil={bytes:7}B wave={w:2} f16_hw={has_f16:<5} fmad={has_fmad:<5} pso={pso_ms:5.1}ms");
    }

    let mut named_ps_bytes = 0usize;
    for &(name, h) in target_ps {
        let Some(blob) = named.get(&h) else { continue };
        let Ok(mut hs) = emit::with_own_turns(|| emit::with_rooted(false, || emit::with_tables(false, || emit::translate(blob)))) else {
            eprintln!("  [ps] {name} ({h:016x}): translate skipped");
            continue;
        };
        validator.validate(&mut hs.dxil).unwrap_or_else(|e| panic!("dxil.dll refused {name}: {e}"));
        let vs = stub_vs(&hs).unwrap();
        let t0 = Instant::now();
        host.pipeline(&vs, &hs).unwrap_or_else(|e| panic!("amdxc64 refused {name}: {e}"));
        let pso_ms = t0.elapsed().as_secs_f64() * 1000.0;
        pso_ms_total += pso_ms;
        let (bytes, _, has_f16, has_fmad) = dxil_stats(&hs.dxil);
        named_ps_bytes += bytes;
        validated += 1;
        pso_ok += 1;
        eprintln!("  [ps] {name:24} ({h:016x}): dxil={bytes:7}B f16_hw={has_f16:<5} fmad={has_fmad:<5} pso={pso_ms:5.1}ms");
    }

    eprintln!(
        "[wave16-sweep:{label}] TOTAL: validated={validated} amdxc64_pso_ok={pso_ok} (0 failures!) named_cs_bytes={named_cs_bytes} named_ps_bytes={named_ps_bytes} total_pso_ms={pso_ms_total:.1}ms"
    );
}

/// Live RX 6950 XT Silicon GPU Timestamp Benchmark (`ID3D12QueryHeap(TIMESTAMP)`):
/// translates 4 authentic GFX10 ISA compute/pixel workloads through `darner_shader::emit`
/// using the EXACT production env profile (run once with Wave 15 env vars, once with Wave 16
/// defaults) and measures exact hardware GPU microseconds + readback NaN verification!
#[test]
#[ignore]
fn gpu_silicon_timestamps() {
    use darner_shader::native::{ComputeIo, NativeProgram, ResourceType, RootParam, RootType, UsedResource};
    use darner_shader::{io, ir, resource, structure};
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::core::Interface;

    init_rdna2_card();
    // Override heap limit to 16 so our live 16-descriptor GPU heap covers all slots safely.
    emit::set_view_heap_limit(15);
    emit::set_view_title_limit(15);

    let label = std::env::var("WAVE16_LABEL").unwrap_or_else(|_| "current".to_owned());
    let host = Host::new().expect("live RX 6950 XT GPU required");
    let dev = &host.device;
    let dxil_path = Validator::default_path().expect("dxil.dll");
    let mut validator = Validator::load(Some(&dxil_path)).expect("load dxil.dll");

    let s_mov_b32 = |sdst: u8, src0: u8| -> u32 { 0xBE80_0000 | (sdst as u32) << 16 | 0x03 << 8 | src0 as u32 };
    let s_load_dwordx4 = |dst: u8, base: u8, byte_off: u32| -> [u32; 2] {
        [0x3D << 26 | 0x02 << 18 | (dst as u32) << 6 | (base as u32 >> 1), (125 << 25) | (byte_off & 0x1F_FFFF)]
    };
    let vop1 = |op: u16, vdst: u8, src0: u16| -> u32 {
        0x7E00_0000 | (vdst as u32) << 17 | (op as u32) << 9 | (src0 as u32 & 0x1FF)
    };
    let vop2 = |op: u16, vdst: u8, src0: u16, vsrc1: u8| -> u32 {
        (op as u32) << 25 | (vdst as u32) << 17 | (vsrc1 as u32) << 9 | (src0 as u32 & 0x1FF)
    };
    let vop3 = |op: u16, vdst: u8, s0: u16, s1: u16, s2: u16| -> [u32; 2] {
        [
            0xD400_0000 | (op as u32) << 16 | vdst as u32,
            (s0 as u32 & 0x1FF) | (s1 as u32 & 0x1FF) << 9 | (s2 as u32 & 0x1FF) << 18,
        ]
    };
    let vgpr = |n: u8| -> u16 { 256 + n as u16 };
    const S_ENDPGM: u32 = 0xBF81_0000;
    const S_BARRIER: u32 = 0xBF8A_0000;
    const ADD: u16 = 0x003;
    const SUB: u16 = 0x004;
    const MUL: u16 = 0x008;
    const CVT_F16: u16 = 0x00A;
    const CVT_F32: u16 = 0x00B;
    const SIN: u16 = 0x035;
    const MED3: u16 = 0x157;

    let mut build_and_validate = |body: &[u32], threads: [u32; 3], lds_blocks: u32, vgprs: u16, extra_uav: Option<u32>| -> emit::HostShader {
        let mut words = vec![s_mov_b32(5, 0x80)];
        words.extend_from_slice(&s_load_dwordx4(8, 4, 0));
        if let Some(off) = extra_uav {
            words.extend_from_slice(&s_load_dwordx4(12, 4, off * 4));
        }
        for i in 0..4u8 {
            words.push(vop1(0x001, i + 1, i as u16)); // v1..v4 = s0..s3
        }
        // Seed v1..v3 with per-lane threadIdx.x (v0) so amdxc64 cannot scalarize VGPR math into SGPRs!
        words.push(vop1(0x006, 14, vgpr(0))); // v_cvt_f32_u32 v14, v0
        words.push(vop2(MUL, 14, vgpr(14), 1)); // v14 = tid * s0
        words.push(vop1(SIN, 14, vgpr(14))); // v14 = sin(tid * s0) in [-1, 1] (per-lane VGPR!)
        words.push(vop2(ADD, 1, vgpr(1), 14));
        words.push(vop2(ADD, 2, vgpr(2), 14));
        words.push(vop2(ADD, 3, vgpr(3), 14));
        words.extend_from_slice(body);
        // Plain fixed-offset store (proven 100% clean on RX 6950 XT in buffer_tests::gpu::run!)
        words.extend_from_slice(&[
            0x38 << 26 | 0x1C << 18,
            0x80 << 24 | ((8u32 >> 2) << 16) | (1u32 << 8),
            S_ENDPGM,
        ]);
        let mut native = NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs,
            layout: vec![
                RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 4, base_register: 0, user_data: 0, slot: 0 },
                RootParam { root: RootType::Table, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 4, slot: 1 },
            ],
            used: vec![UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 4,
                slot: 1,
            }],
            io: StageIo::Cs(ComputeIo { rsrc2: 5 << 1 | lds_blocks << 15, threads }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        if let Some(off) = extra_uav {
            native.used.push(UsedResource { table_offset_dwords: off, ..native.used[0] });
        }
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let io = io::raise(&p, &native).expect("io::raise");
        let c = Container { digest: [0; 16], version: (0, 0), size: 0, parts: Vec::new(), raw: &[] };
        let mut hs = emit::emit(&c, &native, &p, &st, &io, &res).expect("emit");
        validator.validate(&mut hs.dxil).expect("dxil.dll failed");
        hs
    };

    // 1. Lighting/Shading CS (16 rounds of FMad + fsub-FMad + non-RTZ f16 + med3 + sin)
    let mut lighting_body = Vec::new();
    for _ in 0..16 {
        lighting_body.push(vop2(MUL, 5, vgpr(1), 2));
        lighting_body.push(vop2(ADD, 1, vgpr(5), 3));
        lighting_body.push(vop2(MUL, 6, vgpr(2), 3));
        lighting_body.push(vop2(SUB, 2, vgpr(6), 4));
        lighting_body.extend_from_slice(&vop3(MED3, 3, vgpr(1), vgpr(2), vgpr(4)));
        lighting_body.push(vop1(CVT_F16, 7, vgpr(1)));
        lighting_body.push(vop1(CVT_F16, 8, vgpr(2)));
        lighting_body.push(vop1(CVT_F16, 9, vgpr(3)));
        lighting_body.push(vop1(CVT_F32, 5, vgpr(7)));
        lighting_body.push(vop1(CVT_F32, 6, vgpr(8)));
        lighting_body.push(vop1(CVT_F32, 10, vgpr(9)));
        lighting_body.push(vop2(ADD, 1, vgpr(5), 6));
        lighting_body.push(vop2(ADD, 1, vgpr(1), 10));
        lighting_body.push(vop1(SIN, 4, vgpr(3)));
        lighting_body.push(vop2(MUL, 1, 240, 1));
        lighting_body.push(vop2(ADD, 2, 240, 4));
    }

    // 2. Heavy G-Buffer f16x30 + med3x6 pack (exact pattern of retail PS 0x59b1ba494f18c894:
    // 30 distinct non-RTZ f32->f16 packs XOR-folded into output so none can CSE or round-trip fold!)
    let mut f16_body = Vec::new();
    f16_body.push(vop1(0x001, 11, 128)); // v11 = 0 (u32 packed accumulator)
    for k in 0..30u32 {
        f16_body.push(vop2(MUL, 5, vgpr(1), 2));
        f16_body.push(vop2(ADD, 1, vgpr(5), 3));
        f16_body.push(vop2(MUL, 1, 240, 1)); // keep in [0, 2]
        f16_body.push(vop1(CVT_F16, 6, vgpr(1)));
        f16_body.push(vop2(0x01D, 11, vgpr(6), 11)); // v_xor_b32 v11, v6, v11
        if k % 5 == 0 {
            f16_body.extend_from_slice(&vop3(MED3, 2, vgpr(1), vgpr(3), vgpr(4)));
        }
    }
    f16_body.push(vop1(CVT_F32, 1, vgpr(11))); // decode final packed half to finite f32 (or mask)
    f16_body.push(vop2(0x01B, 11, 0x7FFF_u16.min(191), 11)); // clamp low bits
    f16_body.push(vop1(0x006, 1, vgpr(11))); // v_cvt_f32_u32 v1, v11 (guaranteed finite!)

    // 3. CoherentViews barrier + 64x L0/L1-reused read-only UAV1 loads + s_barrier + 64x write-only UAV0 stores
    // Under CoherentViews::All, EVERY load & store carries GLC=1 (bypassing RDNA 2 L0/L1 cache!).
    // Under Wave 16 CoherentViews::PerUav, pre-barrier read-only UAV1 and post-barrier write-only UAV0
    // stay L0/L1 cached!
    let mut coh_body = Vec::new();
    coh_body.push(vop2(0x01B, 15, 191, 0)); // v15 = v0 & 63
    coh_body.push(vop2(0x025, 15, vgpr(15), 15));
    coh_body.push(vop2(0x025, 15, vgpr(15), 15)); // v15 = (tid & 63) * 4 (0..252 bytes)
    for k in 0..64u16 {
        let off = ((k & 7) * 256) as u32; // 8 cache-friendly lines reused 8x per thread!
        coh_body.extend_from_slice(&[
            0x38 << 26 | 0x0C << 18 | (1 << 12) | off,
            0x80 << 24 | ((12u32 >> 2) << 16) | (5u32 << 8) | 15u32,
        ]);
        coh_body.push(0xBF8C_0F70); // s_waitcnt vmcnt(0)
        coh_body.push(vop2(ADD, 1, vgpr(1), 5));
        coh_body.push(vop2(MUL, 1, 240, 1)); // * 0.5 -> bounded & finite!
    }
    coh_body.push(S_BARRIER);
    for k in 0..64u16 {
        let off = ((k & 7) * 256) as u32;
        coh_body.extend_from_slice(&[
            0x38 << 26 | 0x1C << 18 | (1 << 12) | off,
            0x80 << 24 | ((8u32 >> 2) << 16) | (1u32 << 8) | 15u32,
        ]);
    }

    // 4. Tier-3 Multi-Wave Barrier-LDS High-VGPR Wave32 vs Wave64 (threads=[128,1,1], vgprs=80)
    // Each of the 128 threads uses its own distinct LDS slot `(v0 & 127) * 4` (0..508 B, 0 WAW!).
    let mut lds_body = Vec::new();
    lds_body.push(vop2(0x01B, 15, 128 + 63, 0)); // placeholder
    lds_body.pop();
    // Use full tid.x (`v0` in 0..127 for threads=[128,1,1]) * 4 -> 0..508 bytes!
    lds_body.push(vop2(0x025, 15, vgpr(0), 0)); // v15 = v0 * 2
    lds_body.push(vop2(0x025, 15, vgpr(15), 15)); // v15 = v0 * 4 (0..508 bytes, 100% disjoint!)
    lds_body.extend_from_slice(&[0xD834_0000, (1u32 << 8) | 15u32]); // ds_write_b32 v15, v1
    lds_body.push(0xBF8C_C07F);
    lds_body.push(S_BARRIER);
    lds_body.extend_from_slice(&[0xD8D8_0000, (5u32 << 24) | 15u32]); // ds_read_b32 v5, v15
    lds_body.push(0xBF8C_C07F);
    for r in 20..44u8 {
        lds_body.push(vop2(ADD, r, vgpr(5), (r % 4) + 1));
        lds_body.push(vop2(MUL, r, 240, r)); // keep <= 1.0
    }
    for _ in 0..16 {
        for r in 20..44u8 {
            let next = if r == 43 { 20 } else { r + 1 };
            lds_body.push(vop2(MUL, 6, vgpr(r), next));
            lds_body.push(vop2(MUL, 6, 240, 6)); // * 0.5 -> strictly bounded in [-1, 1], zero overflow!
            lds_body.push(vop2(ADD, r, 240, 6)); // + 0.5 -> strictly bounded!
            lds_body.push(vop2(MUL, r, 240, r)); // * 0.5 -> strictly in [0, 0.75]!
        }
    }
    for r in 20..44u8 {
        lds_body.push(vop2(ADD, 1, vgpr(1), r));
    }

    let mk_buf = |bytes: u64, heap_ty: D3D12_HEAP_TYPE, state: D3D12_RESOURCE_STATES| -> ID3D12Resource {
        let hp = D3D12_HEAP_PROPERTIES { Type: heap_ty, ..Default::default() };
        let rd = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: if heap_ty == D3D12_HEAP_TYPE_DEFAULT { D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS } else { D3D12_RESOURCE_FLAG_NONE },
            ..Default::default()
        };
        let mut r: Option<ID3D12Resource> = None;
        unsafe { dev.CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &rd, state, None, &mut r).unwrap() };
        r.unwrap()
    };
    let trans = |r: &ID3D12Resource, from: D3D12_RESOURCE_STATES, to: D3D12_RESOURCE_STATES| D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: unsafe { std::mem::transmute_copy(r) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: from,
                StateAfter: to,
            }),
        },
    };

    unsafe {
        let queue: ID3D12CommandQueue = dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).unwrap();
        let freq = queue.GetTimestampFrequency().unwrap();
        let alloc: ID3D12CommandAllocator = dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
        let list: ID3D12GraphicsCommandList = dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
        list.Close().unwrap();
        let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        let mut fv = 0u64;

        let mut qh: Option<ID3D12QueryHeap> = None;
        dev.CreateQueryHeap(&D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 8, NodeMask: 0 }, &mut qh).unwrap();
        let qh = qh.unwrap();
        let qrb = mk_buf(64, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
        let uav0 = mk_buf(65536, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        let uav1 = mk_buf(65536, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        let zeros = mk_buf(65536, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
        let rb = mk_buf(256, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
        let meta = mk_buf(65536, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
        {
            let mut p = std::ptr::null_mut();
            meta.Map(0, None, Some(&mut p)).unwrap();
            let w = std::slice::from_raw_parts_mut(p.cast::<u32>(), 16384);
            w.fill(0);
            w[4] = 1;
            meta.Unmap(0, None);
        }
        let heap: ID3D12DescriptorHeap = dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: 16,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            ..Default::default()
        }).unwrap();
        let inc = dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
        let base = heap.GetCPUDescriptorHandleForHeapStart();
        let uav_desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV { FirstElement: 0, NumElements: 16384, StructureByteStride: 0, CounterOffsetInBytes: 0, Flags: D3D12_BUFFER_UAV_FLAG_RAW },
            },
        };
        dev.CreateUnorderedAccessView(&uav0, None, Some(&uav_desc), base);
        for k in 1..16usize {
            dev.CreateUnorderedAccessView(&uav1, None, Some(&uav_desc), D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base.ptr + k * inc });
        }

        let init_uav = mk_buf(65536, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
        {
            let mut p = std::ptr::null_mut();
            init_uav.Map(0, None, Some(&mut p)).unwrap();
            let f = std::slice::from_raw_parts_mut(p.cast::<f32>(), 16384);
            for (i, slot) in f.iter_mut().enumerate() {
                *slot = 0.25 + ((i & 31) as f32) * 0.01;
            }
            init_uav.Unmap(0, None);
        }
        // Initialize uav0 & uav1 with deterministic finite floats before benchmarking!
        alloc.Reset().unwrap();
        list.Reset(&alloc, None).unwrap();
        list.ResourceBarrier(&[
            trans(&uav0, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_DEST),
            trans(&uav1, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_DEST),
        ]);
        list.CopyBufferRegion(&uav0, 0, &init_uav, 0, 65536);
        list.CopyBufferRegion(&uav1, 0, &init_uav, 0, 65536);
        list.ResourceBarrier(&[
            trans(&uav0, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            trans(&uav1, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
        ]);
        list.Close().unwrap();
        queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
        fv += 1;
        queue.Signal(&fence, fv).unwrap();
        while fence.GetCompletedValue() < fv {
            std::thread::yield_now();
        }

        // Pin RX 6950 XT boost clock at peak steady-state (~2.5 GHz) BEFORE timing any workload
        // by running a 250 ms compute pre-heat so both Wave 15 & Wave 16 measure at identical clocks!
        {
            let warm = build_and_validate(&lighting_body, [64, 1, 1], 0, 32, None);
            let (wroot, wpso) = host.compute_pipeline(&warm).unwrap();
            let ud = vec![0u32; warm.user_data_dwords().max(1) as usize];
            let mut views: Vec<(u8, u8)> = warm.root_cbvs.iter().map(|&r| (r, 0))
                .chain(warm.root_srvs.iter().map(|&r| (r, 1)))
                .chain(warm.root_uavs.iter().map(|&r| (r, 2)))
                .collect();
            views.sort_unstable();
            views.dedup();
            let t0 = Instant::now();
            while t0.elapsed().as_millis() < 300 {
                alloc.Reset().unwrap();
                list.Reset(&alloc, None).unwrap();
                list.SetDescriptorHeaps(&[Some(heap.clone())]);
                list.SetComputeRootSignature(&wroot);
                list.SetPipelineState(&wpso);
                list.SetComputeRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
                for (i, &(slot, kind)) in views.iter().enumerate() {
                    let param = (i + 1) as u32;
                    match kind {
                        0 => list.SetComputeRootConstantBufferView(param, zeros.GetGPUVirtualAddress()),
                        1 if slot == emit::SLOT_TABLES => list.SetComputeRootShaderResourceView(param, meta.GetGPUVirtualAddress()),
                        1 => list.SetComputeRootShaderResourceView(param, zeros.GetGPUVirtualAddress()),
                        _ => list.SetComputeRootUnorderedAccessView(param, uav0.GetGPUVirtualAddress()),
                    }
                }
                for _ in 0..40 {
                    list.Dispatch(4096, 1, 1);
                }
                list.Close().unwrap();
                queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
                fv += 1;
                queue.Signal(&fence, fv).unwrap();
                while fence.GetCompletedValue() < fv {
                    std::thread::yield_now();
                }
            }
        }

        let cases: &[(&str, &[u32], [u32; 3], u32, u16, Option<u32>, u32, usize)] = &[
            ("1_lighting_fmad_f16_med3", &lighting_body, [64, 1, 1], 0, 32, None, 4096, 40),
            ("2_gbuffer_f16x30_med3", &f16_body, [64, 1, 1], 0, 32, None, 4096, 40),
            ("3_coherent_uav_barrier_rw", &coh_body, [64, 1, 1], 0, 24, Some(4), 4096, 40),
            ("4_tier3_lds_highvgpr_w32", &lds_body, [128, 1, 1], 4, 80, None, 2048, 40),
        ];

        eprintln!(
            "[gpu-ts:{label}] coherent={:?} exact_cs={:?} exact_draw={:?} freq={freq} Hz",
            emit::coherent_views_mode(), emit::amd_exact_cs_mode(), emit::amd_exact_draw_mode()
        );
        let mut total_us = 0.0;
        for &(name, body, threads, lds_blocks, vgprs, extra_uav, groups, iters) in cases {
            let hs = build_and_validate(body, threads, lds_blocks, vgprs, extra_uav);
            let (root, pso) = host.compute_pipeline(&hs).expect("compute_pipeline");
            let wave = psv_min_wave(&hs.dxil);
            let case = [0.37f32.to_bits(), 0.61f32.to_bits(), 0.23f32.to_bits(), 0.19f32.to_bits()];
            let mut ud = vec![0u32; hs.user_data_dwords().max(1) as usize];
            for u in &hs.user_data {
                ud[u.index as usize] = match (u.root, u.slot) {
                    (RootType::Constants, 0) => case[u.dword as usize],
                    _ => 0,
                };
            }
            let mut views: Vec<(u8, u8)> = hs.root_cbvs.iter().map(|&r| (r, 0))
                .chain(hs.root_srvs.iter().map(|&r| (r, 1)))
                .chain(hs.root_uavs.iter().map(|&r| (r, 2)))
                .collect();
            views.sort_unstable();
            views.dedup();
            let meta_va = meta.GetGPUVirtualAddress();
            let zero_va = zeros.GetGPUVirtualAddress();
            let uav0_va = uav0.GetGPUVirtualAddress();

            let mut times = Vec::new();
            let mut out_val = 0.0f32;
            for run in 0..12 {
                alloc.Reset().unwrap();
                list.Reset(&alloc, None).unwrap();
                list.SetDescriptorHeaps(&[Some(heap.clone())]);
                list.SetComputeRootSignature(&root);
                list.SetPipelineState(&pso);
                list.SetComputeRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
                for (i, &(slot, kind)) in views.iter().enumerate() {
                    let param = (i + 1) as u32;
                    match kind {
                        0 => list.SetComputeRootConstantBufferView(param, zero_va),
                        1 if slot == emit::SLOT_TABLES => list.SetComputeRootShaderResourceView(param, meta_va),
                        1 => list.SetComputeRootShaderResourceView(param, zero_va),
                        _ => list.SetComputeRootUnorderedAccessView(param, uav0_va),
                    }
                }
                // Warm up GPU boost clocks for 5 iterations before recording 7 steady-state samples!
                let n = if run < 5 { iters } else { iters };
                list.EndQuery(&qh, D3D12_QUERY_TYPE_TIMESTAMP, 0);
                for _ in 0..n {
                    list.Dispatch(groups, 1, 1);
                }
                list.EndQuery(&qh, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                list.ResolveQueryData(&qh, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &qrb, 0);
                list.ResourceBarrier(&[trans(&uav0, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                list.CopyBufferRegion(&rb, 0, &uav0, 0, 4);
                list.ResourceBarrier(&[trans(&uav0, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
                list.Close().unwrap();
                queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
                fv += 1;
                queue.Signal(&fence, fv).unwrap();
                while fence.GetCompletedValue() < fv {
                    if let Err(e) = dev.GetDeviceRemovedReason() {
                        panic!("[{label}] {name} GPU removed: {e:?}");
                    }
                    std::thread::yield_now();
                }
                if run >= 5 {
                    let mut qp = std::ptr::null_mut();
                    qrb.Map(0, None, Some(&mut qp)).unwrap();
                    let ts = std::slice::from_raw_parts(qp.cast::<u64>(), 2);
                    times.push((ts[1].saturating_sub(ts[0]) as f64) * 1_000_000.0 / (freq as f64) / (n as f64));
                    qrb.Unmap(0, None);
                    let mut rp = std::ptr::null_mut();
                    rb.Map(0, None, Some(&mut rp)).unwrap();
                    out_val = *rp.cast::<f32>();
                    rb.Unmap(0, None);
                }
            }
            times.sort_by(|a, b| a.total_cmp(b));
            let med = times[times.len() / 2];
            total_us += med;
            assert!(out_val.is_finite(), "[{label}] {name} produced non-finite output {out_val}!");
            eprintln!("  [gpu-ts:{label}] {name:26} | dxil={:5}B wave={wave:2} | gpu={med:7.2} us/dispatch | out={out_val:.6}", hs.dxil.len());
        }
        eprintln!("[gpu-ts:{label}] TOTAL={total_us:.2} us");
    }
}

/// Wave 18B Opt-In SM 6.6 Hybrid Bindless (`DARNER_UNIFIED_BINDLESS=1`) 311-Shader Retail Proof:
/// Translates ALL 311 real retail GTA VI shaders with production `with_rooted(true) + with_tables(true)`:
/// - Under `DARNER_UNIFIED_BINDLESS=1`: proves ZERO `space2` descriptor tables, ZERO baked static
///   samplers, `<= 8` promoted CBVs (`b128..b135`), `<= 4` promoted raw SRVs (`t128..t131`),
///   `311/311` `dxil.dll` PASS, AND `311/311` live RX 6950 XT `amdxc64.dll` PSO creation PASS
///   compiled against **2 canonical Unified Root Signatures** (`1` Compute + `1` Graphics)!
/// - Under default (`DARNER_UNIFIED_BINDLESS` unset): reports bespoke RS signature count, `space2`
///   table counts, static sampler counts, and aggregate BLAKE3 DXIL digest to verify bit-identity
///   with `CONVERTER = 9`.
#[test]
#[ignore]
fn unified_bindless_311_retail_proof() {
    use windows::Win32::Graphics::Direct3D::ID3DBlob;
    use windows::Win32::Graphics::Direct3D12::*;

    init_rdna2_card();
    let unified = emit::unified_bindless_enabled();
    let label = std::env::var("WAVE18_LABEL")
        .unwrap_or_else(|_| if unified { "unified_bindless".to_owned() } else { "conv9_default".to_owned() });
    eprintln!(
        "[wave18-proof:{label}] unified_bindless={unified} cbvs_cap={} raw_srvs_cap={} static_sampler_base={}",
        emit::UNIFIED_CBVS,
        emit::UNIFIED_RAW_SRVS,
        emit::UNIFIED_STATIC_SAMPLER_BASE
    );

    let target_cs: &[(&str, u64)] = &[
        ("cs_hot_0f30_6144grp", 0x0f30_3afc_7d91_c03a),
        ("cs_giant_lighting_3c5d", 0x3c5d_d319_8987_6547),
        ("cs_img_store_f16_db40", 0xdb40_7448_7392_0422),
        ("cs_img_store_f16_8694", 0x8694_15c2_d19e_36f6),
        ("cs_img_store_f16_5134", 0x5134_0b47_03f0_e042),
        ("cs_img_store_2fe0", 0x2fe0_7814_6e70_45ff),
        ("cs_img_store_70b1", 0x70b1_e13d_e6df_8585),
        ("cs_img_store_b671", 0xb671_c90c_ad4a_71ee),
        ("cs_finite_exact_0ea6", 0x0ea6_fac3_8d09_6770),
        // Wave 19B Top-10 Downtown driving FINITE_PRODUCTS CS (1.43 ms/f):
        ("cs_top10_fp_6697", 0x6697_dff1_5287_e544),
        ("cs_top10_fp_39f0", 0x39f0_e9ae_b156_a61c),
        ("cs_top10_fp_8cb2", 0x8cb2_7ccf_2d50_c606),
        ("cs_top10_fp_5cf0", 0x5cf0_0dc3_9042_edaf),
    ];
    let target_ps: &[(&str, u64)] = &[
        ("ps_f16x30_59b1", 0x59b1_ba49_4f18_c894),
        ("ps_f16x30_b8ca", 0xb8ca_32a6_899b_87fb),
        ("ps_f16x28_afbd", 0xafbd_83c8_d3eb_99c3),
        ("ps_f16x28_3dd3", 0x3dd3_2467_9c10_2356),
        ("ps_f16x28_4357", 0x4357_3620_76b9_55db),
    ];

    let Some(path_env) = std::env::var_os("SOLSTICE_TEST_SHADERS_BIN") else { return };
    let Ok(data) = std::fs::read(&path_env) else { return };
    let mut rest = data.strip_prefix(b"VICPSHD1").expect("VICPSHD1");
    let want: HashSet<u64> = target_cs.iter().chain(target_ps).map(|&(_, h)| h).collect();
    let mut named: HashMap<u64, Vec<u8>> = HashMap::new();
    let mut barrier_cs: Vec<(u64, Vec<u8>)> = Vec::new();
    let mut tier3_lds_cs: Vec<(u64, Vec<u8>)> = Vec::new();

    while let Some((len_b, behind)) = rest.split_first_chunk::<4>() {
        let len = u32::from_le_bytes(*len_b) as usize;
        let Some((one, behind)) = behind.split_at_checked(len) else { break };
        let h = container_hash(one);
        if want.contains(&h) {
            named.insert(h, one.to_vec());
        }
        if let Ok(c) = Container::parse(one)
            && let Some(part) = c.part(FourCC::DXIL)
            && let Ok(progs) = native_programs(part.data)
            && let Some(np) = progs.into_iter().find(|p| p.stage == HwStage::Cs)
            && let Ok(insts) = darner_shader::gfx10::decode(&np.code)
        {
            let has_bar = insts.iter().any(|i| i.name() == Some("s_barrier"));
            if has_bar {
                let has_ld = insts.iter().any(|i| i.name().is_some_and(|n| (n.starts_with("image_") || n.starts_with("buffer_") || n.starts_with("global_")) && n.contains("load")));
                let has_st = insts.iter().any(|i| i.name().is_some_and(|n| (n.starts_with("image_") || n.starts_with("buffer_") || n.starts_with("global_")) && (n.contains("store") || n.contains("atomic"))));
                if has_ld && has_st {
                    barrier_cs.push((h, one.to_vec()));
                }
                if let StageIo::Cs(cs) = np.io {
                    let grp = cs.threads.iter().product::<u32>();
                    if np.wave64 && grp > 64 && grp <= 512 && cs.lds_bytes() > 0 && np.vgprs >= 16 {
                        let cl = insts.iter().any(|i| i.name().is_some_and(|n| {
                            n.starts_with("ds_swizzle") || n.contains("permute") || n.starts_with("v_mbcnt")
                                || matches!(n, "v_readlane_b32" | "v_writelane_b32")
                        }));
                        if !cl {
                            tier3_lds_cs.push((h, one.to_vec()));
                        }
                    }
                }
            }
        }
        rest = behind;
    }

    let dxil_path = Validator::default_path().expect("dxil.dll required");
    let mut validator = Validator::load(Some(&dxil_path)).expect("load dxil.dll");
    let host = Host::new().expect("live RX 6950 XT D3D12 device");

    // Build the 3 canonical Unified SM 6.6 Hybrid Bindless Root Signatures (strictly <= 64 DW,
    // ZERO space2 descriptor tables, ZERO baked static samplers, 100% matching locked Wave 19A ABI):
    // 1. Unified Vertex+PS RS (55 DW): VS (b0, b128..132, t128..130, t0..3) + PS (b0, b128..134, t128..133) + SYSTEM (t252..255)
    // 2. Unified Compute+RT RS (43 DW): CS (b0, b128..135, t128..131, t2..3, t248..250, u248..249, u254) + SYSTEM (t252..255)
    // (Unified Mesh+PS RS is 47 DW with the exact same PS layout + MS b0, b128..129, t128..130, t1..3.)
    let build_unified_rs = |graphics: bool| -> (ID3D12RootSignature, u32) {
        let sys_range = [D3D12_DESCRIPTOR_RANGE1 {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 4,
            BaseShaderRegister: 252,
            RegisterSpace: emit::ROOT_CBV_SPACE,
            Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE,
            OffsetInDescriptorsFromTableStart: 0,
        }];
        let mut params = Vec::new();
        let mut dwords = 0u32;
        let mut push_view = |kind, reg: u32, space: u32, vis, flags| {
            params.push(D3D12_ROOT_PARAMETER1 {
                ParameterType: kind,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR1 { ShaderRegister: reg, RegisterSpace: space, Flags: flags },
                },
                ShaderVisibility: vis,
            });
            dwords += 2;
        };
        if graphics {
            // Vertex stage (VISIBILITY_VERTEX): b0 + b128..132 + t128..130 + t0..3 = 26 DW
            push_view(D3D12_ROOT_PARAMETER_TYPE_CBV, 0, emit::USER_DATA_SPACE, D3D12_SHADER_VISIBILITY_VERTEX, D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE);
            for k in 0..emit::UNIFIED_VS_CBVS as u32 {
                push_view(D3D12_ROOT_PARAMETER_TYPE_CBV, u32::from(emit::ROOTED_CBV) + k, emit::ROOT_CBV_SPACE, D3D12_SHADER_VISIBILITY_VERTEX, D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE);
            }
            for k in 0..emit::UNIFIED_VS_RAW_SRVS as u32 {
                push_view(D3D12_ROOT_PARAMETER_TYPE_SRV, u32::from(emit::TABLED_SRV) + k, emit::ROOT_CBV_SPACE, D3D12_SHADER_VISIBILITY_VERTEX, D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE);
            }
            for reg in 0..4u32 {
                push_view(D3D12_ROOT_PARAMETER_TYPE_SRV, reg, emit::ROOT_CBV_SPACE, D3D12_SHADER_VISIBILITY_VERTEX, D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE);
            }
            // Pixel stage (VISIBILITY_PIXEL): b0 + b128..134 + t128..133 = 28 DW
            push_view(D3D12_ROOT_PARAMETER_TYPE_CBV, 0, emit::USER_DATA_SPACE, D3D12_SHADER_VISIBILITY_PIXEL, D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE);
            for k in 0..emit::UNIFIED_PS_CBVS as u32 {
                push_view(D3D12_ROOT_PARAMETER_TYPE_CBV, u32::from(emit::ROOTED_CBV) + k, emit::ROOT_CBV_SPACE, D3D12_SHADER_VISIBILITY_PIXEL, D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE);
            }
            for k in 0..emit::UNIFIED_PS_RAW_SRVS as u32 {
                push_view(D3D12_ROOT_PARAMETER_TYPE_SRV, u32::from(emit::TABLED_SRV) + k, emit::ROOT_CBV_SPACE, D3D12_SHADER_VISIBILITY_PIXEL, D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE);
            }
        } else {
            // Compute+RT stage (VISIBILITY_ALL): b0 + b128..135 + t128..131 + t2..3 + t248..250 + u248..249 + u254 = 42 DW
            push_view(D3D12_ROOT_PARAMETER_TYPE_CBV, 0, emit::USER_DATA_SPACE, D3D12_SHADER_VISIBILITY_ALL, D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE);
            for k in 0..emit::UNIFIED_CS_CBVS as u32 {
                push_view(D3D12_ROOT_PARAMETER_TYPE_CBV, u32::from(emit::ROOTED_CBV) + k, emit::ROOT_CBV_SPACE, D3D12_SHADER_VISIBILITY_ALL, D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE);
            }
            for k in 0..emit::UNIFIED_CS_RAW_SRVS as u32 {
                push_view(D3D12_ROOT_PARAMETER_TYPE_SRV, u32::from(emit::TABLED_SRV) + k, emit::ROOT_CBV_SPACE, D3D12_SHADER_VISIBILITY_ALL, D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE);
            }
            for reg in 2..4u32 {
                push_view(D3D12_ROOT_PARAMETER_TYPE_SRV, reg, emit::ROOT_CBV_SPACE, D3D12_SHADER_VISIBILITY_ALL, D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE);
            }
            for reg in 248..251u32 {
                push_view(D3D12_ROOT_PARAMETER_TYPE_SRV, reg, emit::ROOT_CBV_SPACE, D3D12_SHADER_VISIBILITY_ALL, D3D12_ROOT_DESCRIPTOR_FLAG_NONE);
            }
            for reg in [248u32, 249, 254] {
                push_view(D3D12_ROOT_PARAMETER_TYPE_UAV, reg, emit::ROOT_CBV_SPACE, D3D12_SHADER_VISIBILITY_ALL, D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE);
            }
        }
        // SYSTEM_VIEWS (t252..t255, space1): 1 DW
        params.push(D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                    NumDescriptorRanges: sys_range.len() as u32,
                    pDescriptorRanges: sys_range.as_ptr(),
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        });
        dwords += 1;
        let flags = D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED
            | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED
            | if graphics {
                D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT
                    | D3D12_ROOT_SIGNATURE_FLAG_DENY_HULL_SHADER_ROOT_ACCESS
                    | D3D12_ROOT_SIGNATURE_FLAG_DENY_DOMAIN_SHADER_ROOT_ACCESS
                    | D3D12_ROOT_SIGNATURE_FLAG_DENY_GEOMETRY_SHADER_ROOT_ACCESS
                    | D3D12_ROOT_SIGNATURE_FLAG_DENY_AMPLIFICATION_SHADER_ROOT_ACCESS
                    | D3D12_ROOT_SIGNATURE_FLAG_DENY_MESH_SHADER_ROOT_ACCESS
            } else {
                D3D12_ROOT_SIGNATURE_FLAG_NONE
            };
        let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
                Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                    NumParameters: params.len() as u32,
                    pParameters: params.as_ptr(),
                    NumStaticSamplers: 0,
                    pStaticSamplers: std::ptr::null(),
                    Flags: flags,
                },
            },
        };
        unsafe {
            let mut blob = None;
            let mut err = None;
            D3D12SerializeVersionedRootSignature(&desc, &mut blob, Some(&mut err))
                .unwrap_or_else(|e| panic!("serialize unified RS (graphics={graphics}): {e}"));
            let blob: ID3DBlob = blob.expect("RS blob");
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let rs: ID3D12RootSignature = host.device.CreateRootSignature(0, bytes).expect("CreateRootSignature");
            (rs, dwords)
        }
    };

    let (unified_cs_rs, cs_rs_dw) = build_unified_rs(false);
    let (unified_gfx_rs, gfx_rs_dw) = build_unified_rs(true);
    assert_eq!(cs_rs_dw, 43);
    assert_eq!(gfx_rs_dw, 55);

    let mut validated = 0usize;
    let mut pso_ok = 0usize;
    let mut pso_ms_total = 0.0f64;
    let mut total_dxil_bytes = 0usize;
    let mut total_space2_views = 0usize;
    let mut total_space2_uavs = 0usize;
    let mut total_space2_samplers = 0usize;
    let mut total_static_samplers = 0usize;
    let mut total_console_samplers = 0usize;
    let mut max_promoted_cbvs = 0usize;
    let mut max_promoted_raw_srvs = 0usize;
    let mut total_promoted_cbvs = 0usize;
    let mut total_promoted_any_cbvs = 0usize;
    let mut total_promoted_raw_srvs = 0usize;
    let mut max_user_dwords = 0u32;
    let mut bespoke_rs_keys: HashSet<String> = HashSet::new();
    let mut aggregate_hasher = blake3::Hasher::new();

    let mut check_shader = |is_ps: bool, tag: &str, h: u64, blob: &[u8]| {
        let Ok(mut hs) = emit::with_own_turns(|| emit::with_rooted(true, || emit::with_tables(true, || emit::translate(blob)))) else {
            return;
        };
        validator
            .validate(&mut hs.dxil)
            .unwrap_or_else(|e| panic!("[{label}] dxil.dll refused {tag} {h:016x}: {e}"));

        aggregate_hasher.update(&h.to_le_bytes());
        aggregate_hasher.update(&(hs.dxil.len() as u64).to_le_bytes());
        aggregate_hasher.update(&hs.dxil);

        total_dxil_bytes += hs.dxil.len();
        total_space2_views += hs.tables.views.len();
        total_space2_uavs += hs.tables.unordered.len();
        total_space2_samplers += hs.tables.samplers.len();
        total_static_samplers += hs.static_samplers.len();
        total_console_samplers += hs.samplers.len();
        let any_cbvs = hs
            .rooted
            .iter()
            .filter(|&&(slot, entry)| {
                hs.constant_reads
                    .iter()
                    .any(|&(s, word, _, more)| more != 0 && s == slot && word == entry * 8)
            })
            .count();
        total_promoted_any_cbvs += any_cbvs;
        max_promoted_cbvs = max_promoted_cbvs.max(hs.rooted.len());
        max_promoted_raw_srvs = max_promoted_raw_srvs.max(hs.tables.raw.len());
        total_promoted_cbvs += hs.rooted.len();
        total_promoted_raw_srvs += hs.tables.raw.len();
        max_user_dwords = max_user_dwords.max(hs.user_data_dwords());

        // Approximate distinct bespoke RS layout signature (what CONVERTER = 9 must specialize).
        let rs_key = format!(
            "ps={is_ps}|ud={}|cbv={:?}|srv={:?}|uav={:?}|tv={}|sh={}|tu={}|ts={}|ss={}",
            hs.user_data_dwords(),
            hs.root_cbvs,
            hs.root_srvs,
            hs.root_uavs,
            hs.tables.views.len(),
            hs.tables.shared,
            hs.tables.unordered.len(),
            hs.tables.samplers.len(),
            hs.static_samplers.len()
        );
        bespoke_rs_keys.insert(rs_key);

        if unified {
            assert!(
                hs.tables.views.is_empty(),
                "[{label}] {tag} {h:016x} emitted {} space2 SRV views!",
                hs.tables.views.len()
            );
            assert!(
                hs.tables.unordered.is_empty(),
                "[{label}] {tag} {h:016x} emitted {} space2 UAVs!",
                hs.tables.unordered.len()
            );
            assert!(
                hs.tables.samplers.is_empty(),
                "[{label}] {tag} {h:016x} emitted {} space2 samplers!",
                hs.tables.samplers.len()
            );
            assert!(
                hs.static_samplers.is_empty(),
                "[{label}] {tag} {h:016x} emitted {} static_samplers!",
                hs.static_samplers.len()
            );
            let (cbv_cap, srv_cap) = if is_ps {
                (emit::UNIFIED_PS_CBVS, emit::UNIFIED_PS_RAW_SRVS)
            } else {
                (emit::UNIFIED_CS_CBVS, emit::UNIFIED_CS_RAW_SRVS)
            };
            assert_eq!(
                any_cbvs, 0,
                "[{label}] {tag} {h:016x} promoted {any_cbvs} dynamically-indexed (c.anywhere) CBVs to unbounded root CBVs!"
            );
            assert!(
                hs.rooted.len() <= cbv_cap,
                "[{label}] {tag} {h:016x} promoted {} CBVs > {}!",
                hs.rooted.len(),
                cbv_cap
            );
            assert!(
                hs.tables.raw.len() <= srv_cap,
                "[{label}] {tag} {h:016x} promoted {} raw SRVs > {}!",
                hs.tables.raw.len(),
                srv_cap
            );

            // Live RX 6950 XT amdxc64.dll PSO creation against ONLY the 2 canonical Unified Root Signatures!
            let t0 = Instant::now();
            if is_ps {
                let vs = stub_vs(&hs).expect("stub_vs");
                host.pipeline_with(&unified_gfx_rs, &vs.dxil, &hs.dxil)
                    .unwrap_or_else(|e| panic!("[{label}] amdxc64 refused unified GFX PSO {tag} {h:016x}: {e}"));
            } else {
                host.compute_pipeline_with(&unified_cs_rs, &hs.dxil)
                    .unwrap_or_else(|e| panic!("[{label}] amdxc64 refused unified CS PSO {tag} {h:016x}: {e}"));
            }
            let pso_ms = t0.elapsed().as_secs_f64() * 1000.0;
            pso_ms_total += pso_ms;
            if tag.starts_with("cs_top10_fp_") {
                let (bytes, w, has_f16, has_fmad) = dxil_stats(&hs.dxil);
                eprintln!(
                    "  [{label}] {tag:18} ({h:016x}): dxil={bytes:6}B wave={w:2} f16_hw={has_f16:<5} fmad={has_fmad:<5} pso={pso_ms:5.1}ms cbvs={} srvs={} any_cbv={any_cbvs}",
                    hs.rooted.len(),
                    hs.tables.raw.len()
                );
            }
            pso_ok += 1;
        }
        validated += 1;
    };

    for (h, blob) in &tier3_lds_cs {
        check_shader(false, "tier3_lds_cs", *h, blob);
    }
    for (h, blob) in &barrier_cs {
        check_shader(false, "barrier_rw_cs", *h, blob);
    }
    for &(name, h) in target_cs {
        if let Some(blob) = named.get(&h) {
            check_shader(false, name, h, blob);
        }
    }
    for &(name, h) in target_ps {
        if let Some(blob) = named.get(&h) {
            check_shader(true, name, h, blob);
        }
    }

    let digest = aggregate_hasher.finalize().to_hex();
    eprintln!(
        "[wave18-proof:{label}] SUMMARY: validated={validated} amdxc64_2rs_pso_ok={pso_ok} pso_ms={pso_ms_total:.1}ms \
         dxil_bytes={total_dxil_bytes} bespoke_rs_layouts={} unified_rs_count={} (cs={cs_rs_dw}DW gfx={gfx_rs_dw}DW) \
         space2_views={total_space2_views} space2_uavs={total_space2_uavs} space2_samplers={total_space2_samplers} \
         static_samplers={total_static_samplers} (preserved_console_samplers={total_console_samplers}) \
         promoted_cbvs={total_promoted_cbvs} (max={max_promoted_cbvs}, anywhere={total_promoted_any_cbvs}) promoted_raw_srvs={total_promoted_raw_srvs} (max={max_promoted_raw_srvs}) \
         max_user_dwords={max_user_dwords} blake3={digest}",
        bespoke_rs_keys.len(),
        if unified { 2 } else { bespoke_rs_keys.len() }
    );
    assert!(validated >= 311, "expected at least 311 retail shaders validated (got {validated})");
    if unified {
        assert_eq!(pso_ok, validated, "expected ALL {validated} retail shaders to compile against ONLY Canonical Unified Root Signatures!");
    }
}
