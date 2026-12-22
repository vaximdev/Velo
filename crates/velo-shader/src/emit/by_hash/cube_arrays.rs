// The entries of `by_hash::CUBE_ARRAYS`: data only, read by the code there (which says what an
// entry means); not part of the translator's identity (`crate::sources`): each program's cache
// key takes what applies to it (`crate::emit::rules_for`).
//
// The title's far lamps: past about 80 m a lamp is drawn as a light volume by these. Each has
// one `image_sample_lz` of the lamps' light profiles, a cube array of 26 cubes (32x32, BC7),
// at the face plus 8 times the lamp's profile number. Read as a 2D array it was black, and the
// light of every far lamp with a profile with it: the ground and the mist under street lamps
// went dark as the near light handed over to the far one. No other program of the title's
// 19,073 works out such a layer (searched in their code).
&[
    // PSPointLight, PSCapsuleLight: on surfaces
    0x55e5_2a40_b5d7_9b20,
    0xa885_ba5d_98ce_46bf,
    // PSPointLightAtmosphericVolumetric, PSCapsuleLightAtmosphericVolumetric: in mist
    0x5d43_8990_2b7a_1230,
    0x84d6_9062_8d0f_4d29,
    // PSPointLightUnderwaterVolumetric, PSCapsuleLightUnderwaterVolumetric
    0x3418_d12b_aef0_2f3c,
    0x9ef4_880c_6edb_2123,
]
