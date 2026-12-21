// lumen_glow_lit_row_neon: see the Rust wrapper that declares it for the contract (what it reads and writes).
// Rules for every file here (checked by a test): a leaf function, no stack, only registers a caller
// expects to lose (x0-x17, v0-v7, v16-v31). The Rust reference beside the wrapper is the meaning;
// a test compares the two on random and broken input, run as arm64 (D129, D134).
//
// In: x0 = the arguments, 8 bytes each: light, table, lin, srgb, src, dst, n, sr, sg, sb, alpha; s0 -> v16, s1 -> v17, s2 -> v18.
    .text
    .p2align 4
    .global lumen_glow_lit_row_neon
    .global _lumen_glow_lit_row_neon
lumen_glow_lit_row_neon:
_lumen_glow_lit_row_neon:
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
    ldr x11, [x0, #80]
    fmov s16, s0
    fmov s17, s1
    fmov s18, s2
    ld1 {v20.4s}, [x1]  // the light's colour per channel lane
    fmul s17, s17, s17  // dy * dy
    fmov v21.4s, #1.0
    movi v22.4s, #0
    mov w12, #0xf000  // 4095.0 = 0x457ff000
    movk w12, #0x457f, lsl #16
    dup v23.4s, w12
2:
    fmul s0, s16, s16
    fadd s0, s0, s17
    fsqrt s0, s0  // r
    fadd s16, s16, s18  // dx += scale
    fcvtzu w13, s0  // the table step
    frintz s1, s0
    fsub s1, s0, s1  // the share of the next step
    add x13, x2, x13, lsl #3
    ldr q2, [x13]  // [c0, w0, c1, w1]
    ext v3.16b, v2.16b, v2.16b, #8
    fsub v3.4s, v3.4s, v2.4s
    dup v1.4s, v1.s[0]
    fmul v3.4s, v3.4s, v1.4s
    fadd v2.4s, v2.4s, v3.4s  // [c, w, ..]
    ldr w15, [x5], #4
    lsr w14, w15, w8
    and x14, x14, #0xff
    ldr s4, [x3, x14, lsl #2]  // red, linear (the other lanes zero)
    lsr w14, w15, w9
    and x14, x14, #0xff
    add x14, x3, x14, lsl #2
    ld1 {v4.s}[1], [x14]
    lsr w14, w15, w10
    and x14, x14, #0xff
    add x14, x3, x14, lsl #2
    ld1 {v4.s}[2], [x14]
    dup v5.4s, v2.s[0]
    fmul v5.4s, v5.4s, v20.4s  // l * c
    fadd v4.4s, v4.4s, v5.4s
    dup v6.4s, v2.s[1]
    fadd v4.4s, v4.4s, v6.4s  // + w
    fminnm v4.4s, v4.4s, v21.4s
    fmaxnm v4.4s, v4.4s, v22.4s
    fmul v4.4s, v4.4s, v23.4s
    fcvtzu v4.4s, v4.4s  // 0..=4095
    umov w14, v4.s[0]
    ldrb w14, [x4, x14]
    lsl w15, w14, w8
    umov w14, v4.s[1]
    ldrb w14, [x4, x14]
    lsl w14, w14, w9
    orr w15, w15, w14
    umov w14, v4.s[2]
    ldrb w14, [x4, x14]
    lsl w14, w14, w10
    orr w15, w15, w14
    orr w15, w15, w11
    str w15, [x6], #4
    subs x7, x7, #1
    b.ne 2b
    ret
