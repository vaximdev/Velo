&[
    0x488b12f581b37bfc,
    0xdf5831eb7400953d,
    0x53f242cb822600f4,
    0xefb3e6d88a347c60,
    0xca51795af843817e,
    0x3e55d5ea47dbcfb1,
    0xc256ba4a5ae07ebe,
    0x58eaf4a171102e0a,
    0x773e5dd5d74eba77,
    0xe57ca0144ecd8f70,
    0xb8b848e6fed7f700,
    0xd101b70715dbf2ce,
    0xdce085c07b9414b6,
    0x2d16a9b30ad8b6bb,
    0xb92705a8d54e0bdc,
    0x349b369241a4a2c0,
    0x6fad2980c2774c90,
    0xff6fdf23ce0b9048,
    0x63381c3250b287fa,
    0x6547aeeef562cc81,
    0x34992f2b65a789a5,
    0x71883e40620a567a,
    0x9a33a94e28209a2f,
    0x81c535cf85fd9fd5,
    0x4031c6c05fa7ec48,
    0x1069ceb574bc92ca,
    0x441c0b3940ddfa2d,
    0x5964b734c70b91eb,
    0xac0a990d1e4100f9,
    0x16a299aaa23d8bfb,
    0x2f0101814913d7df,
    0x03546d9c50d82518,
    0x559fb027c6d5b1db,
    0x2c3592e9bbad543f,
    0x5053352ac4370ca1,
    0x2fc5d11ece80c884,
    0x8cb27ccf2d50c606,
    0x51b2cf55e244b3f5,
    0x24da8a76ee9d2bda,
    0xa1f08b8b7d514a39,
    0xaa234683ca380edb,
    // Additional bloom, spatial-filter and screen-probe passes with
    // loaded zero factors and potentially infinite HDR operands.
    0x93cbd0fbe56c13e3,
    0x78f54f95839e3adf,
    0x84cab312955c0693,
    0x0b922bb75dab88ed,
    0x17e736204a05a105,
    0x2da4beb386509b77,
    // Shadow-mask generation, shadow-mask denoising, and RT spatial/temporal
    // filter passes whose legacy zero products must stay guarded under FLM3.
    0x0a5ecfee6b79e13b, // CS_GenerateShadowMasks_HairOnly
    0x0ea6fac38d096770, // CS_DenoiseShadowMaskLDSPacked
    0x27eda70a9b51b1b7, // CS_Primary_SpatialFilter
    0x34fb51b8a0312e82, // CS_ScreenProbes_TemporalResolve_ReflectiveCaustics
    0x5cf00dc39042edaf, // CS_GenerateShadowMasks_Checkerboard_NoHair
    0xc89f7bd38af4f529, // CS_SceneColorTemporalResolveDualOutputDOFAware
    // Global illumination final gather passes.
    0x2dc364df5d3278b8, // FinalGather_0_1_1_0
    0x940c2635dc1312f4, // FinalGather_1_1_1_0
    // Decal classification and evaluation passes whose legacy multiplies must stay finite.
    0xb96880482a17f632,
    0xc4183d3cbee28e8e,
]
