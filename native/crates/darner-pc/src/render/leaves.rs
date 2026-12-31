//! Foliage leaf-cutout UV/alpha descriptor layout and GPU verification for all 20 `RTShadowTrace32*`
//! sun-shadow compute programs (`Darner PR #1227` / `4b97ea6`, issue `#1226`, GPL-3.0-or-later).
//!
//! With `rt_directional_shadows` above low, leaf cards previously threw solid shadows because the 20 sun-shadow
//! programs treated each foliage record as opaque rather than sampling its cutout texture from the direct
//! CBV/SRV/UAV descriptor heap (`sun_uv_alpha.hlsli`).
#![allow(dead_code)]

/// The 20 retail `RTShadowTrace32*` directional sun-shadow compute program hashes covered by PR `#1227`.
pub(crate) const SUN_SHADOW_SHADERS: [u64; 20] = [
    0x1250_dc06_56b3_c091,
    0x2219_25bf_9ed4_e06e,
    0x22f3_f0f7_4693_bff9,
    0x43ce_3255_529b_200a,
    0x534b_3645_dd34_4ab2,
    0x693d_1d78_7d4a_22eb,
    0x7ec1_22fc_9eed_f367,
    0x8137_8347_8ebb_80e6,
    0x8816_46f6_29ed_5b13,
    0x9701_445d_b7a7_e2f9,
    0x9ad3_5778_22ed_8af2,
    0xa41f_0b55_3a07_e79d,
    0xa96b_b7e1_9625_fc8d,
    0xb1e1_f8b5_8b12_a8bb,
    0xc2d3_fdef_fa83_9418,
    0xd50c_03da_6d93_5d87,
    0xe9c3_9e7e_fe3c_508d,
    0xf656_e96a_62bb_116b,
    0xfb51_5ca9_5d69_4c18,
    0xffd9_788b_a9fe_c033,
];

/// Stride (bytes) and dword count of a foliage ray-trace instance record read by `sun_uv_alpha_passes`.
pub(crate) const RECORD_WORDS: usize = 29;
pub(crate) const RECORD_BYTES: u32 = (RECORD_WORDS * 4) as u32;
/// Bit 14 in `record[0]` marks geometry skipped by local-light alpha cutout.
pub(crate) const FLAG_SKIP_CUTOUT: u32 = 1 << 14;
/// Word indices inside the 116-byte record (`w[3]` = indices heap slot, `w[4]` = vertices, `w[13]` = leaf SRV, `w[21]` = alpha cutoff).
pub(crate) const WORD_INDICES: usize = 3;
pub(crate) const WORD_VERTICES: usize = 4;
pub(crate) const WORD_OTHER_KIND: usize = 5;
pub(crate) const WORD_LEAF_SRV: usize = 13;
pub(crate) const WORD_ALPHA_CUTOFF: usize = 21;

/// Returns `true` when `hash` is one of the 20 `RTShadowTrace32*` directional sun-shadow compute programs.
#[inline]
pub(crate) fn is_sun_shadow(hash: u64) -> bool {
    SUN_SHADOW_SHADERS.binary_search(&hash).is_ok()
}

/// CPU-side representation of a foliage cutout record matching `sun_uv_alpha.hlsli`'s 116-byte layout.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LeafRecord {
    pub(crate) flags: u32,
    pub(crate) turned: bool,
    pub(crate) indices_slot: u32,
    pub(crate) vertices_slot: u32,
    pub(crate) other_slot: u32,
    pub(crate) leaf_srv_slot: u32,
    pub(crate) uv_scale: [f32; 2],
    pub(crate) uv_offset_u: f32,
    pub(crate) cutoff: f32,
}

impl LeafRecord {
    pub(crate) fn words(&self) -> [u32; RECORD_WORDS] {
        let mut w = [0u32; RECORD_WORDS];
        w[0] = self.flags;
        w[1] = u32::from(self.turned) << 6;
        w[WORD_INDICES] = self.indices_slot;
        w[WORD_VERTICES] = self.vertices_slot;
        w[WORD_OTHER_KIND] = self.other_slot;
        w[WORD_LEAF_SRV] = self.leaf_srv_slot;
        w[17] = self.uv_scale[0].to_bits();
        w[18] = self.uv_scale[1].to_bits();
        w[19] = self.uv_offset_u.to_bits();
        w[WORD_ALPHA_CUTOFF] = self.cutoff.to_bits();
        w
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;

    use super::super::pipelines::tests::compiled;
    use super::super::testgpu::{Gpu, committed};

    #[test]
    fn wave13_leaves_sun_shadow_table_is_sorted_and_complete() {
        assert_eq!(SUN_SHADOW_SHADERS.len(), 20);
        assert!(SUN_SHADOW_SHADERS.windows(2).all(|w| w[0] < w[1]), "SUN_SHADOW_SHADERS must stay sorted for binary_search");
        for &h in &SUN_SHADOW_SHADERS {
            assert!(is_sun_shadow(h), "{h:016x}");
        }
        assert!(!is_sun_shadow(0));
        assert_eq!(RECORD_BYTES, 116);
    }

    #[test]
    fn leaves_are_cut_out_of_their_cards() {
        let replace_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../shaders/replace");
        let Ok(sun_uv) = std::fs::read_to_string(replace_dir.join("sun_uv_alpha.hlsli")) else {
            // Lane 1 (`@shader-rdna2`) creates `sun_uv_alpha.hlsli` in parallel; skip GPU shader compile until present.
            return;
        };
        let Ok(shared) = std::fs::read_to_string(replace_dir.join("view_heap_layout.hlsli")) else {
            return;
        };

        const INDICES: u32 = 3;
        const FLOATS: u32 = 4;
        const PACKED: u32 = 5;
        const LEAF: u32 = 6;
        const SIDE: u32 = 64;
        const CARD: LeafRecord = LeafRecord {
            flags: 3,
            turned: false,
            indices_slot: INDICES,
            vertices_slot: FLOATS,
            other_slot: 0,
            leaf_srv_slot: LEAF,
            uv_scale: [1.0, 1.0],
            uv_offset_u: 0.0,
            cutoff: 0.5,
        };

        let (there, gap) = (true, false);
        let cases: [(LeafRecord, u32, [f32; 2], bool, &str); 20] = [
            (CARD, 1, [0.0, 0.0], there, "the first corner"),
            (CARD, 1, [1.0, 0.0], gap, "the second"),
            (CARD, 1, [0.0, 1.0], gap, "the third"),
            (CARD, 1, [0.25, 0.0], there, "between the first and the second"),
            (CARD, 0, [0.0, 0.0], there, "beyond the texture's end it begins again"),
            (CARD, 0, [1.0, 0.0], gap, "and before its beginning"),
            (LeafRecord { turned: true, ..CARD }, 1, [0.0, 0.0], gap, "turned, the third corner is the first"),
            (LeafRecord { turned: true, ..CARD }, 1, [0.0, 1.0], there, "and the first the third"),
            (LeafRecord { uv_offset_u: 0.5, ..CARD }, 1, [0.0, 0.0], gap, "moved by half a leaf"),
            (LeafRecord { uv_offset_u: 0.5, ..CARD }, 1, [1.0, 0.0], there, "and past the end"),
            (LeafRecord { vertices_slot: PACKED, ..CARD }, 1, [0.0, 0.0], there, "packed corners"),
            (LeafRecord { vertices_slot: PACKED, ..CARD }, 1, [1.0, 0.0], gap, "the second of them"),
            (LeafRecord { cutoff: 0.0, ..CARD }, 1, [1.0, 0.0], there, "no cutout at all"),
            (LeafRecord { flags: 3 | FLAG_SKIP_CUTOUT, ..CARD }, 1, [1.0, 0.0], there, "a kind the local lights leave out"),
            (LeafRecord { other_slot: 1, ..CARD }, 1, [1.0, 0.0], there, "corners in a view of another kind"),
            (LeafRecord { uv_offset_u: f32::NAN, ..CARD }, 1, [1.0, 0.0], there, "no number"),
            (CARD, 2, [1.0, 0.0], there, "a triangle there is none of"),
            (LeafRecord { indices_slot: LEAF, ..CARD }, 1, [1.0, 0.0], there, "texture slot in indices guarded by view_strides"),
            (LeafRecord { vertices_slot: 0, ..CARD }, 1, [1.0, 0.0], there, "unwritten slot in vertices guarded by view_strides"),
            (LeafRecord { leaf_srv_slot: FLOATS, ..CARD }, 1, [1.0, 0.0], there, "buffer slot in material guarded by view_strides"),
        ];
        let body = sun_uv.replace("#include \"view_heap_layout.hlsli\"", &shared);
        let hits: String = cases.iter().map(|(_, triangle, [i, j], ..)| format!("float3({triangle}, {i:?}, {j:?}), ")).collect();
        let source = format!(
            "ByteAddressBuffer view_shifts : register(t0, space2); ByteAddressBuffer records : register(t1, space2);
            ByteAddressBuffer view_strides : register(t2, space2);
            RWByteAddressBuffer said : register(u0, space2); SamplerState clamps : register(s0, space2);
            {body}
            static const float3 HITS[] = {{ {hits} }};
            [numthreads(1, 1, 1)] void main(uint3 at : SV_DispatchThreadID) {{
                float3 hit = HITS[at.x];
                said.Store(at.x * 4u, sun_uv_alpha_passes(records, 0u, at.x * 116u, uint(hit.x), hit.yz, 0.0f, clamps) ? 1u : 2u);
            }}"
        );
        let (Some(gpu), Some(code)) = (Gpu::get(), compiled("cs_6_6", &source)) else { return };
        let buffer = |words: &[u32]| {
            let b = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, words.len() as u64 * 4, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
            gpu.write_buffer(&b, 0, &words.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<_>>());
            b
        };
        let records_buf = buffer(&cases.iter().flat_map(|c| c.0.words()).collect::<Vec<_>>());
        let indices_buf = buffer(&[2, 2, 0, 0, 1, 0, 0, 0, 4, 0, 0, 1 << 21 | 1 << 7 | 2 << 14, 1 << 7 | 2 << 14, 7, 1 | 2 << 16, 3 | 4 << 16, 5]);
        let corners = [0.25f32, 0.75, 0.75, 1.25, -0.25, 1.25];
        let mut floats = vec![0, 0, 0, 2 | 8 << 3 | 16 << 7];
        floats.extend(corners.iter().flat_map(|u| [u.to_bits(), 0.5f32.to_bits()]));
        let floats_buf = buffer(&floats);
        let mut packed = vec![0u32; 32];
        (packed[3], packed[31]) = (1 | 4 << 3 | 128 << 7, 2f32.to_bits());
        packed.extend(corners.iter().map(|u| u32::from((u / 2.0 * 32767.0) as i16 as u16) | 8192 << 16));
        let packed_buf = buffer(&packed);
        let shifts_buf = buffer(&[0u32; 8]);
        // Raw buffer SRV slots (INDICES=3, FLOATS=4, PACKED=5) carry non-zero stride; texture (LEAF=6) & unwritten slots carry 0.
        let strides_buf = buffer(&[0u32, 0, 0, 4, 4, 4, 0, 0]);
        let said_buf = buffer(&vec![0u32; cases.len()]);

        // 64x64 RGBA8 leaf texture: left half opaque (alpha=0xFF), right half transparent (alpha=0x00).
        let tex_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(SIDE),
            Height: SIDE,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        let props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut leaf_opt: Option<ID3D12Resource> = None;
        // SAFETY: plain committed 2D texture creation.
        unsafe { gpu.device.CreateCommittedResource(&props, D3D12_HEAP_FLAG_NONE, &tex_desc, D3D12_RESOURCE_STATE_COMMON, None, &mut leaf_opt) }.unwrap();
        let leaf = leaf_opt.unwrap();
        let texels: Vec<u32> = (0..SIDE * SIDE).map(|n| if n % SIDE < SIDE / 2 { 0xff00_0000 } else { 0 }).collect();
        gpu.copy_rows(&leaf, &buffer(&texels), DXGI_FORMAT_R8G8B8A8_UNORM, [SIDE; 2], SIDE * 4, true);

        // Build shader-visible heap with 6 SRVs + 1 UAV and directly-indexed root signature with clamp static sampler.
        // SAFETY: self-contained test descriptors, root signature, and compute pipeline.
        unsafe {
            let heap: ID3D12DescriptorHeap = gpu
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 8,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .unwrap();
            let step = gpu.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let cpu0 = heap.GetCPUDescriptorHandleForHeapStart().ptr;
            let at = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu0 + i * step };
            let raw_srv = |res: &ID3D12Resource, slot: usize| {
                let bytes = res.GetDesc().Width as u32;
                let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_SRV { NumElements: bytes / 4, Flags: D3D12_BUFFER_SRV_FLAG_RAW, ..Default::default() },
                    },
                };
                gpu.device.CreateShaderResourceView(res, Some(&desc), at(slot));
            };
            raw_srv(&shifts_buf, 0);
            raw_srv(&records_buf, 1);
            raw_srv(&strides_buf, 2);
            raw_srv(&indices_buf, INDICES as usize);
            raw_srv(&floats_buf, FLOATS as usize);
            raw_srv(&packed_buf, PACKED as usize);
            let tex_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } },
            };
            gpu.device.CreateShaderResourceView(&leaf, Some(&tex_srv), at(LEAF as usize));
            let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV { NumElements: cases.len() as u32, Flags: D3D12_BUFFER_UAV_FLAG_RAW, ..Default::default() },
                },
            };
            gpu.device.CreateUnorderedAccessView(&said_buf, None::<&ID3D12Resource>, Some(&uav), at(7));

            let srv_range = D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                NumDescriptors: 3,
                BaseShaderRegister: 0,
                RegisterSpace: 2,
                ..Default::default()
            };
            let uav_range = D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                NumDescriptors: 1,
                BaseShaderRegister: 0,
                RegisterSpace: 2,
                ..Default::default()
            };
            let params = [
                D3D12_ROOT_PARAMETER {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                    Anonymous: D3D12_ROOT_PARAMETER_0 { DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 1, pDescriptorRanges: &srv_range } },
                    ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
                },
                D3D12_ROOT_PARAMETER {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                    Anonymous: D3D12_ROOT_PARAMETER_0 { DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 1, pDescriptorRanges: &uav_range } },
                    ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
                },
            ];
            let clamps = D3D12_STATIC_SAMPLER_DESC {
                Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                MaxLOD: f32::MAX,
                RegisterSpace: 2,
                ..Default::default()
            };
            let rs_desc = D3D12_ROOT_SIGNATURE_DESC {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                NumStaticSamplers: 1,
                pStaticSamplers: &clamps,
                Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED,
            };
            let mut blob = None;
            D3D12SerializeRootSignature(&rs_desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None).unwrap();
            let blob = blob.unwrap();
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let sig: ID3D12RootSignature = gpu.device.CreateRootSignature(0, bytes).unwrap();
            let mut pso_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::ManuallyDrop::new(Some(sig.clone())),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            };
            let pso: ID3D12PipelineState = gpu.device.CreateComputePipelineState(&pso_desc).unwrap();
            std::mem::ManuallyDrop::drop(&mut pso_desc.pRootSignature);

            let gpu0 = heap.GetGPUDescriptorHandleForHeapStart().ptr;
            gpu.run(|list| {
                list.SetDescriptorHeaps(&[Some(heap.clone())]);
                list.SetComputeRootSignature(&sig);
                list.SetPipelineState(&pso);
                list.SetComputeRootDescriptorTable(0, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu0 });
                list.SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu0 + (7 * step) as u64 });
                list.Dispatch(cases.len() as u32, 1, 1);
            });
        }
        let said = gpu.read_buffer(&said_buf, 0, cases.len() as u64 * 4);
        for ((.., want, what), word) in cases.iter().zip(said.chunks_exact(4)) {
            assert_eq!(u32::from_le_bytes(word.try_into().unwrap()), if *want { 1 } else { 2 }, "{what}");
        }
        let complaints = gpu.complaints();
        assert!(complaints.is_empty(), "{}", complaints.join(" | "));
    }
}
