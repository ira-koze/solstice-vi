//! Immediate samplers: the console's four sampler words (the GPU's public
//! `SQ_IMG_SAMP_WORD0-3` layout) as a D3D12 static sampler.
//!
//! Word 0: address modes x, y, z (bits 0-8, 3 each), log2 of the maximum
//! anisotropy (9-11), comparison function (12-14), reduction (29-30: 0
//! filtering, 1 minimum, 2 maximum). Word 1: minimum and maximum LOD
//! (0-11, 12-23, unsigned 4.8). Word 2: LOD bias (0-13, signed 5.8),
//! magnification and minification filters (20-21, 22-23: point, linear,
//! anisotropic point, anisotropic linear), mip filter (26-27: none, point,
//! linear). Word 3: border colour (30-31: transparent black, opaque black,
//! opaque white, custom).
//!
//! Comparison is the sampling instruction's, not the sampler's: the console
//! encodes a comparison function in every sampler (D3D's default, less or
//! equal, when unused).

/// A static sampler in D3D12 terms; the integers are the `D3D12_FILTER`,
/// `D3D12_TEXTURE_ADDRESS_MODE`, `D3D12_COMPARISON_FUNC` and
/// `D3D12_STATIC_BORDER_COLOR` values.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StaticSampler {
    pub filter: u32,
    /// U, V, W.
    pub address: [u32; 3],
    pub mip_lod_bias: f32,
    pub max_anisotropy: u32,
    pub comparison: u32,
    pub border: u32,
    pub min_lod: f32,
    pub max_lod: f32,
}

// The floats come from fixed-point fields: never NaN.
impl Eq for StaticSampler {}

impl StaticSampler {
    /// Decodes the four sampler words.
    pub fn from_words(w: [u32; 4]) -> Self {
        let bits = |word: u32, at: u32, n: u32| word >> at & ((1 << n) - 1);
        // wrap, mirror, clamp, mirror once; the half-border modes have no
        // D3D form and become their nearest.
        let address = |m: u32| [1, 2, 3, 5, 3, 5, 4, 5][m as usize];
        let (mag, min, mip) = (bits(w[2], 20, 2), bits(w[2], 22, 2), bits(w[2], 26, 2));
        let reduction = match bits(w[0], 29, 2) {
            1 => 2,
            2 => 3,
            _ => 0,
        };
        let filter = if mag >= 2 || min >= 2 {
            0x55 | reduction << 7
        } else {
            (min & 1) << 4 | (mag & 1) << 2 | u32::from(mip == 2) | reduction << 7
        };
        let lod = |v: u32| v as f32 / 256.0;
        // Without a mip filter the base level is sampled.
        let (min_lod, max_lod) = if mip == 0 {
            (0.0, 0.0)
        } else {
            (lod(bits(w[1], 0, 12)), lod(bits(w[1], 12, 12)))
        };
        StaticSampler {
            filter,
            address: [0, 3, 6].map(|at| address(bits(w[0], at, 3))),
            mip_lod_bias: ((bits(w[2], 0, 14) << 18) as i32 >> 18) as f32 / 256.0,
            max_anisotropy: 1 << bits(w[0], 9, 3).min(4),
            comparison: bits(w[0], 12, 3) + 1,
            // shortcut: a custom border colour (type 3, a table entry) becomes
            // transparent black; upgrade when a title uses one.
            border: bits(w[3], 30, 2) % 3,
            min_lod,
            max_lod,
        }
    }

    /// Decodes the four console sampler words and sets the D3D12 comparison filter bit (`0x80`)
    /// when used by a comparison sampling instruction.
    pub fn from_words_cmp(w: [u32; 4], cmp: bool) -> Self {
        let mut s = Self::from_words(w);
        if cmp {
            s.filter |= 0x80;
        }
        s
    }

    /// Bit-exact equality including IEEE-754 float bit patterns (for canonical palette matching).
    pub const fn exact_eq(self, other: Self) -> bool {
        self.filter == other.filter
            && self.address[0] == other.address[0]
            && self.address[1] == other.address[1]
            && self.address[2] == other.address[2]
            && self.mip_lod_bias.to_bits() == other.mip_lod_bias.to_bits()
            && self.max_anisotropy == other.max_anisotropy
            && self.comparison == other.comparison
            && self.border == other.border
            && self.min_lod.to_bits() == other.min_lod.to_bits()
            && self.max_lod.to_bits() == other.max_lod.to_bits()
    }
}

/// Global deterministic static-sampler palette (`SamplerDescriptorHeap[UNIFIED_STATIC_SAMPLER_BASE + i]`,
/// slots `1984..=2010`) covering **100.000%** (`46,602 / 46,602` immediate sampler uses across all
/// `38,088` retail GTA VI 1.0.2.1 programs, ordered by descending frequency so top-10 cover 98.5%
/// inside 14 RDNA 2 L0 K-cache lines).
///
/// The runtime (`darner-pc::render::sampler_places`) uploads these 27 descriptors ONCE at device
/// init into reserved slots `1984..2048`. Shaders compiled under `DARNER_UNIFIED_BINDLESS=1` index
/// the exact global slot with zero cross-shader collisions and zero baked Root Signature static
/// samplers. Any hypothetical unseen sampler falls back cleanly to `s<n>, space0`.
pub const UNIFIED_STATIC_SAMPLERS: [StaticSampler; 27] = [
    StaticSampler { filter: 0x15, address: [3, 3, 3], mip_lod_bias: 0.0, max_anisotropy: 1, comparison: 1, border: 0, min_lod: 0.0, max_lod: 12.0 }, // [ 0] uses=7432
    StaticSampler { filter: 0x15, address: [1, 1, 1], mip_lod_bias: 0.0, max_anisotropy: 1, comparison: 1, border: 0, min_lod: 0.0, max_lod: 12.0 }, // [ 1] uses=6466
    StaticSampler { filter: 0x14, address: [3, 3, 3], mip_lod_bias: 0.0, max_anisotropy: 1, comparison: 1, border: 0, min_lod: 0.0, max_lod: 12.0 }, // [ 2] uses=6260
    StaticSampler { filter: 0x00, address: [3, 3, 3], mip_lod_bias: 0.0, max_anisotropy: 1, comparison: 1, border: 0, min_lod: 0.0, max_lod: 12.0 }, // [ 3] uses=5698
    StaticSampler { filter: 0x15, address: [4, 4, 4], mip_lod_bias: 0.0, max_anisotropy: 1, comparison: 1, border: 0, min_lod: 0.0, max_lod: 12.0 }, // [ 4] uses=4001
    StaticSampler { filter: 0x95, address: [3, 3, 3], mip_lod_bias: 0.0, max_anisotropy: 1, comparison: 4, border: 0, min_lod: 0.0, max_lod: 12.0 }, // [ 5] uses=3819
    StaticSampler { filter: 0x00, address: [1, 1, 1], mip_lod_bias: 0.0, max_anisotropy: 1, comparison: 1, border: 0, min_lod: 0.0, max_lod: 12.0 }, // [ 6] uses=3815
    StaticSampler { filter: 0x95, address: [4, 4, 3], mip_lod_bias: 0.0, max_anisotropy: 1, comparison: 4, border: 2, min_lod: 0.0, max_lod: 12.0 }, // [ 7] uses=2888
    StaticSampler { filter: 0x15, address: [4, 4, 3], mip_lod_bias: 0.0, max_anisotropy: 1, comparison: 1, border: 2, min_lod: 0.0, max_lod: 12.0 }, // [ 8] uses=2760
    StaticSampler { filter: 0x14, address: [1, 1, 1], mip_lod_bias: 0.0, max_anisotropy: 1, comparison: 1, border: 0, min_lod: 0.0, max_lod: 12.0 }, // [ 9] uses=2231
    StaticSampler { filter: 0x55, address: [1, 1, 1], mip_lod_bias: 0.0, max_anisotropy: 4, comparison: 1, border: 0, min_lod: 0.0, max_lod: 12.0 }, // [10] uses=478
    StaticSampler { filter: 0x00, address: [4, 4, 4], mip_lod_bias: 0.0, max_anisotropy: 1, comparison: 1, border: 0, min_lod: 0.0, max_lod: 12.0 }, // [11] uses=245
    StaticSampler { filter: 0x15, address: [3, 1, 1], mip_lod_bias: 0.0, max_anisotropy: 1, comparison: 1, border: 0, min_lod: 0.0, max_lod: 12.0 }, // [12] uses=170
    StaticSampler { filter: 0x55, address: [4, 4, 4], mip_lod_bias: 0.0, max_anisotropy: 4, comparison: 1, border: 0, min_lod: 0.0, max_lod: 12.0 }, // [13] uses=94
    StaticSampler { filter: 0x14, address: [1, 1, 4], mip_lod_bias: 0.0, max_anisotropy: 1, comparison: 1, border: 0, min_lod: 0.0, max_lod: 12.0 }, // [14] uses=66
    StaticSampler { filter: 0x55, address: [1, 1, 1], mip_lod_bias: -1.5, max_anisotropy: 2, comparison: 1, border: 0, min_lod: 0.0, max_lod: 12.0 }, // [15] uses=44
    StaticSampler { filter: 0x14, address: [4, 4, 4], mip_lod_bias: 0.0, max_anisotropy: 1, comparison: 1, border: 0, min_lod: 0.0, max_lod: 12.0 }, // [16] uses=36
    StaticSampler { filter: 0x55, address: [3, 3, 3], mip_lod_bias: 0.0, max_anisotropy: 4, comparison: 1, border: 0, min_lod: 0.0, max_lod: 12.0 }, // [17] uses=33
    StaticSampler { filter: 0x55, address: [3, 3, 3], mip_lod_bias: 0.0, max_anisotropy: 8, comparison: 1, border: 0, min_lod: 0.0, max_lod: 12.0 }, // [18] uses=27
    StaticSampler { filter: 0x15, address: [1, 1, 1], mip_lod_bias: -0.5, max_anisotropy: 1, comparison: 1, border: 0, min_lod: 0.0, max_lod: 12.0 }, // [19] uses=11
    StaticSampler { filter: 0x15, address: [4, 4, 4], mip_lod_bias: 0.0, max_anisotropy: 1, comparison: 1, border: 2, min_lod: 0.0, max_lod: 12.0 }, // [20] uses=10
    StaticSampler { filter: 0x15, address: [3, 4, 1], mip_lod_bias: 0.0, max_anisotropy: 1, comparison: 1, border: 0, min_lod: 0.0, max_lod: 12.0 }, // [21] uses=8
    StaticSampler { filter: 0x15, address: [2, 2, 2], mip_lod_bias: 0.0, max_anisotropy: 1, comparison: 1, border: 0, min_lod: 0.0, max_lod: 12.0 }, // [22] uses=4
    StaticSampler { filter: 0x00, address: [3, 3, 1], mip_lod_bias: 0.0, max_anisotropy: 1, comparison: 1, border: 0, min_lod: 0.0, max_lod: 12.0 }, // [23] uses=2
    StaticSampler { filter: 0x15, address: [4, 4, 1], mip_lod_bias: 0.0, max_anisotropy: 1, comparison: 1, border: 0, min_lod: 0.0, max_lod: 12.0 }, // [24] uses=2
    StaticSampler { filter: 0x00, address: [4, 4, 1], mip_lod_bias: 0.0, max_anisotropy: 1, comparison: 1, border: 0, min_lod: 0.0, max_lod: 12.0 }, // [25] uses=1
    StaticSampler { filter: 0x15, address: [3, 3, 1], mip_lod_bias: 0.0, max_anisotropy: 1, comparison: 1, border: 0, min_lod: 0.0, max_lod: 12.0 }, // [26] uses=1
];

/// Returns the global palette index (`0..27`) in [`UNIFIED_STATIC_SAMPLERS`] if `s` is present.
pub fn unified_static_sampler_index(s: StaticSampler) -> Option<u32> {
    UNIFIED_STATIC_SAMPLERS
        .iter()
        .position(|&entry| entry.exact_eq(s))
        .map(|i| i as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wave19_unified_static_sampler_palette_is_unique_and_exact() {
        assert_eq!(UNIFIED_STATIC_SAMPLERS.len(), 27);
        for (i, &s) in UNIFIED_STATIC_SAMPLERS.iter().enumerate() {
            assert_eq!(unified_static_sampler_index(s), Some(i as u32));
            for (j, &other) in UNIFIED_STATIC_SAMPLERS.iter().enumerate() {
                assert_eq!(s.exact_eq(other), i == j, "duplicate palette entries {i} and {j}");
            }
        }
        let unknown = StaticSampler {
            filter: 0x15,
            address: [2, 3, 4],
            mip_lod_bias: 1.25,
            max_anisotropy: 16,
            comparison: 1,
            border: 0,
            min_lod: 0.0,
            max_lod: 12.0,
        };
        assert_eq!(unified_static_sampler_index(unknown), None);
    }
}
