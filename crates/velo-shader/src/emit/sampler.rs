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

/// Filter, the three address modes, LOD bias (bits), anisotropy, comparison,
/// border, least and greatest LOD (bits).
pub type SamplerWords = [u32; 10];

/// Every static sampler of the title's shaders and of `shaders/replace`.
/// Append only: an entry's index is its place, which blobs are named by.
pub const TITLE_SAMPLERS: [SamplerWords; 27] = [
    [0x15, 0x3, 0x3, 0x3, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x15, 0x1, 0x1, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x0, 0x3, 0x3, 0x3, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x14, 0x3, 0x3, 0x3, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x95, 0x4, 0x4, 0x3, 0x0, 0x1, 0x4, 0x2, 0x0, 0x41400000],
    [0x15, 0x4, 0x4, 0x3, 0x0, 0x1, 0x1, 0x2, 0x0, 0x41400000],
    [0x15, 0x4, 0x4, 0x4, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x0, 0x1, 0x1, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x95, 0x3, 0x3, 0x3, 0x0, 0x1, 0x4, 0x0, 0x0, 0x41400000],
    [0x14, 0x1, 0x1, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x55, 0x1, 0x1, 0x1, 0x0, 0x4, 0x1, 0x0, 0x0, 0x41400000],
    [0x0, 0x4, 0x4, 0x4, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x15, 0x3, 0x1, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x14, 0x1, 0x1, 0x4, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x55, 0x4, 0x4, 0x4, 0x0, 0x4, 0x1, 0x0, 0x0, 0x41400000],
    [0x14, 0x4, 0x4, 0x4, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x55, 0x3, 0x3, 0x3, 0x0, 0x4, 0x1, 0x0, 0x0, 0x41400000],
    [0x55, 0x3, 0x3, 0x3, 0x0, 0x8, 0x1, 0x0, 0x0, 0x41400000],
    [
        0x55, 0x1, 0x1, 0x1, 0xbfc00000, 0x2, 0x1, 0x0, 0x0, 0x41400000,
    ],
    [0x15, 0x4, 0x4, 0x4, 0x0, 0x1, 0x1, 0x2, 0x0, 0x41400000],
    [
        0x15, 0x1, 0x1, 0x1, 0xbf000000, 0x1, 0x1, 0x0, 0x0, 0x41400000,
    ],
    [0x15, 0x3, 0x4, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x15, 0x4, 0x4, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x0, 0x4, 0x4, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x15, 0x3, 0x3, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x15, 0x2, 0x2, 0x2, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x00, 0x3, 0x3, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
];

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
        let bit_pattern = |data_word: u32, location: u32, number: u32| {
            data_word >> location & ((1 << number) - 1)
        };
        // wrap, mirror, clamp, mirror once; the half-border modes have no
        // D3D form and become their nearest.
        let address = |number: u32| [1, 2, 3, 5, 3, 5, 4, 5][number as usize];
        let (mag, minimum, mip_level) = (
            bit_pattern(w[2], 20, 2),
            bit_pattern(w[2], 22, 2),
            bit_pattern(w[2], 26, 2),
        );
        let reduction = match bit_pattern(w[0], 29, 2) {
            1 => 2,
            2 => 3,
            _ => 0,
        };
        let filter = if mag >= 2 || minimum >= 2 {
            0x55 | reduction << 7
        } else {
            (minimum & 1) << 4 | (mag & 1) << 2 | u32::from(mip_level == 2) | reduction << 7
        };
        let lod = |number: u32| number as f32 / 256.0;
        // Without a mip filter the base level is sampled.
        let (minimum_lod, maximum_lod) = if mip_level == 0 {
            (0.0, 0.0)
        } else {
            (
                lod(bit_pattern(w[1], 0, 12)),
                lod(bit_pattern(w[1], 12, 12)),
            )
        };
        StaticSampler {
            filter,
            address: [0, 3, 6].map(|location| address(bit_pattern(w[0], location, 3))),
            mip_lod_bias: ((bit_pattern(w[2], 0, 14) << 18) as i32 >> 18) as f32 / 256.0,
            max_anisotropy: 1 << bit_pattern(w[0], 9, 3).min(4),
            comparison: bit_pattern(w[0], 12, 3) + 1,
            // shortcut: a custom border colour (type 3, a table entry) becomes
            // transparent black; upgrade when a title uses one.
            border: bit_pattern(w[3], 30, 2) % 3,
            min_lod: minimum_lod,
            max_lod: maximum_lod,
        }
    }
}

fn unsigned_zero(amount: f32) -> f32 {
    if amount == 0.0 { 0.0 } else { amount }
}

impl StaticSampler {
    /// The sampler as one [`TITLE_SAMPLERS`] entry is written, a negative zero as zero.
    pub fn d3d12_words(&self) -> SamplerWords {
        let [u, v, w] = self.address;
        [
            self.filter,
            u,
            v,
            w,
            unsigned_zero(self.mip_lod_bias).to_bits(),
            self.max_anisotropy,
            self.comparison,
            self.border,
            unsigned_zero(self.min_lod).to_bits(),
            unsigned_zero(self.max_lod).to_bits(),
        ]
    }

    /// The sampler one [`TITLE_SAMPLERS`] entry describes.
    pub fn from_d3d12_words(sampler_words: &SamplerWords) -> Self {
        StaticSampler {
            filter: sampler_words[0],
            address: [sampler_words[1], sampler_words[2], sampler_words[3]],
            mip_lod_bias: f32::from_bits(sampler_words[4]),
            max_anisotropy: sampler_words[5],
            comparison: sampler_words[6],
            border: sampler_words[7],
            min_lod: f32::from_bits(sampler_words[8]),
            max_lod: f32::from_bits(sampler_words[9]),
        }
    }

    /// The sampler's place in [`TITLE_SAMPLERS`].
    pub fn title_index(&self) -> Option<u32> {
        let data_words = self.d3d12_words();
        TITLE_SAMPLERS
            .iter()
            .position(|title| *title == data_words)
            .map(|item| item as u32)
    }

    pub fn title() -> impl Iterator<Item = Self> {
        TITLE_SAMPLERS.iter().map(Self::from_d3d12_words)
    }

    pub fn compares(&self) -> bool {
        self.filter & 0x180 == 0x80
    }

    /// Decodes the four sampler words for an instruction that compares or not.
    pub fn from_words_for(data_words: [u32; 4], compares: bool) -> Self {
        let mut sampler = Self::from_words(data_words);
        if compares {
            // Replace the 2-bit reduction type (bits 7..8): a minimum (0x100)
            // sampler must become comparison (0x80), not maximum (0x180).
            sampler.filter = (sampler.filter & !0x180) | 0x80;
        }
        sampler
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filters(mag: u32, minimum: u32, mip_level: u32) -> u32 {
        mag << 20 | minimum << 22 | mip_level << 26
    }

    #[test]
    fn comparison_filter_replaces_reduction_bits_instead_of_setting_maximum() {
        let trilinear = filters(1, 1, 2);
        let aniso = filters(2, 2, 2);

        // Standard (0x00) -> comparison (0x80).
        let std_plain = StaticSampler::from_words_for([0, 0, trilinear, 0], false);
        let std_cmp = StaticSampler::from_words_for([0, 0, trilinear, 0], true);
        assert_eq!(std_plain.filter, 0x15);
        assert!(!std_plain.compares());
        assert_eq!(std_cmp.filter, 0x95);
        assert!(std_cmp.compares());

        // Minimum (0x100) -> comparison (0x80), NOT maximum (0x180).
        let minimum_plain = StaticSampler::from_words_for([1 << 29, 0, trilinear, 0], false);
        let minimum_cmp = StaticSampler::from_words_for([1 << 29, 0, trilinear, 0], true);
        assert_eq!(minimum_plain.filter, 0x115);
        assert!(!minimum_plain.compares());
        assert_eq!(minimum_cmp.filter, 0x95);
        assert!(minimum_cmp.compares());

        // Maximum (0x180) must NOT report compares() == true, and converts to 0x80.
        let maximum_plain = StaticSampler::from_words_for([2 << 29, 0, trilinear, 0], false);
        let maximum_cmp = StaticSampler::from_words_for([2 << 29, 0, trilinear, 0], true);
        assert_eq!(maximum_plain.filter, 0x195);
        assert!(!maximum_plain.compares());
        assert_eq!(maximum_cmp.filter, 0x95);
        assert!(maximum_cmp.compares());

        // Anisotropic minimum (0x155) -> anisotropic comparison (0xd5).
        let aniso_minimum_cmp = StaticSampler::from_words_for([1 << 29, 0, aniso, 0], true);
        assert_eq!(aniso_minimum_cmp.filter, 0xd5);
        assert!(aniso_minimum_cmp.compares());
    }
}
