// lumen_glow_sky_row_neon: see the Rust wrapper that declares it for the contract (what it reads and writes).
// Rules for every file here (checked by a test): a leaf function, no stack, only registers a caller
// expects to lose (x0-x17, v0-v7, v16-v31). The Rust reference beside the wrapper is the meaning;
// a test compares the two on random and broken input, run as arm64 (D129, D134).
//
// In: x0 = the arguments, 8 bytes each: consts, table, srgb, dst, n, x, sr, sg, sb, alpha; s0 -> v16, s1 -> v17, s2 -> v18.
    .text
    .p2align 4
    .global lumen_glow_sky_row_neon
    .global _lumen_glow_sky_row_neon
lumen_glow_sky_row_neon:
_lumen_glow_sky_row_neon:
    ldr x1, [x0, #0]
    ldr x2, [x0, #8]
    ldr x3, [x0, #16]
    ldr x4, [x0, #24]
    ldr x5, [x0, #32]
    ldr x6, [x0, #40]
    ldr x7, [x0, #48]
    ldr x8, [x0, #56]
    ldr x9, [x0, #64]
    ldr x10, [x0, #72]
    fmov s16, s0
    fmov s17, s1
    fmov s18, s2
    ld1 {v20.4s, v21.4s}, [x1]  // the light's colour, the row's sky
    fmul s17, s17, s17  // dy * dy
    fmov v22.4s, #1.0
    movi v23.4s, #0
    mov w11, #0xf000  // 4095.0 = 0x457ff000
    movk w11, #0x457f, lsl #16
    dup v24.4s, w11
2:
    ucvtf s0, x6
    add x6, x6, #1
    fsub s0, s0, s16  // dx
    fmul s0, s0, s0
    fadd s0, s0, s17
    fmul s0, s0, s18  // the table step
    fcvtzu w12, s0
    frintz s1, s0
    fsub s1, s0, s1  // the share of the next step
    add x12, x2, x12, lsl #2
    ldp s2, s3, [x12]
    fsub s3, s3, s2
    fmul s3, s3, s1
    fadd s2, s2, s3  // the halo here
    dup v2.4s, v2.s[0]
    fmul v2.4s, v20.4s, v2.4s
    fadd v2.4s, v21.4s, v2.4s  // sky + light * halo
    fminnm v2.4s, v2.4s, v22.4s
    fmaxnm v2.4s, v2.4s, v23.4s
    fmul v2.4s, v2.4s, v24.4s
    fcvtzu v2.4s, v2.4s  // 0..=4095
    umov w13, v2.s[0]
    ldrb w13, [x3, x13]
    lsl w14, w13, w7
    umov w13, v2.s[1]
    ldrb w13, [x3, x13]
    lsl w13, w13, w8
    orr w14, w14, w13
    umov w13, v2.s[2]
    ldrb w13, [x3, x13]
    lsl w13, w13, w9
    orr w14, w14, w13
    orr w14, w14, w10
    str w14, [x4], #4
    subs x5, x5, #1
    b.ne 2b
    ret
