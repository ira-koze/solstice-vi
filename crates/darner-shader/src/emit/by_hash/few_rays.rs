// The entries of `by_hash::FEW_RAYS` (off with `DARNER_RT_REFLECTION_HISTORY=title`): data only,
// read by the code there; not part of the translator's identity (`crate::sources`): the program's
// cache key takes what applies to it (`crate::emit::rules_for`), and only with the switch on.
//
// The temporal resolve of the opaque ray-traced reflections (`71883e40620a567a`) keeps a pixel's
// history as far as it is within the spread of the frame's own rays in the 3x3 pixels around it.
// Most of those pixels have no ray: where one alone has, the spread is 0, any history is outside
// it, and three quarters of the pixel become that one ray (`docs/notes/rt-reflection-denoiser.md`
// of Tempo).
//
// The entry adds to the variance of the brightness what a mean of few rays does not know: the
// mean's square over the rays' count (their weights' sum). It takes the room of the `abs` the
// square root had, which the sum does not need. (Tempo's: sethwololo, 0.6.2, GPL-3.0-or-later.)
{
&[
    Code { len: 8512, fnv: 0x425f_4f8e_ab8c_7578, from: 0x0cd4, to: 0x0cdc, every_host: true, words: &[
        0x5644_4927, // v_fmac_f32 v34, v39, v36 (added: v39 is 1 over the weights' sum, v36 the mean squared)
        0xD5B3_0111, // v_sqrt_f32_e64 v17, |v34| (restores original abs so tiny negative variance never yields NaN)
        0x0000_0122,
    ] },
]
}
