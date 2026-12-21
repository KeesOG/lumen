// lumen_icon_pack_neon: see the Rust wrapper that declares it for the contract (what it reads and writes).
// Rules for every file here (checked by a test): a leaf function, no stack, only registers a caller
// expects to lose (x0-x17, v0-v7, v16-v31). The Rust reference beside the wrapper is the meaning;
// a test compares the two on random and broken input, run as arm64 (D129, D134).
//
// In: x0 = acc, x1 = mask, x2 = out, x3 = n.
    .text
    .p2align 4
    .global lumen_icon_pack_neon
    .global _lumen_icon_pack_neon
lumen_icon_pack_neon:
_lumen_icon_pack_neon:
    movi v17.4s, #0
    fmov v18.4s, #0.5
    mov w9, #0x437f0000  // 255.0
    dup v19.4s, w9
2:
    ldr w9, [x1], #4
    fmov s0, w9
    uxtl v0.8h, v0.8b
    uxtl v0.4s, v0.4h
    ucvtf v0.4s, v0.4s
    fdiv v0.4s, v0.4s, v19.4s  // m of the four pixels
    ld1 {v4.4s, v5.4s, v6.4s, v7.4s}, [x0], #64
    dup v1.4s, v0.s[0]
    dup v2.4s, v0.s[1]
    dup v3.4s, v0.s[2]
    dup v0.4s, v0.s[3]
    fmul v4.4s, v4.4s, v1.4s  // v * m
    fmul v5.4s, v5.4s, v2.4s
    fmul v6.4s, v6.4s, v3.4s
    fmul v7.4s, v7.4s, v0.4s
    fmul v4.4s, v4.4s, v19.4s  // * 255
    fmul v5.4s, v5.4s, v19.4s
    fmul v6.4s, v6.4s, v19.4s
    fmul v7.4s, v7.4s, v19.4s
    fadd v4.4s, v4.4s, v18.4s  // + 0.5
    fadd v5.4s, v5.4s, v18.4s
    fadd v6.4s, v6.4s, v18.4s
    fadd v7.4s, v7.4s, v18.4s
    fmax v4.4s, v4.4s, v17.4s  // clamped as Rust's `clamp`: a NaN stays one, and becomes 0 below
    fmax v5.4s, v5.4s, v17.4s
    fmax v6.4s, v6.4s, v17.4s
    fmax v7.4s, v7.4s, v17.4s
    fmin v4.4s, v4.4s, v19.4s
    fmin v5.4s, v5.4s, v19.4s
    fmin v6.4s, v6.4s, v19.4s
    fmin v7.4s, v7.4s, v19.4s
    fcvtzu v4.4s, v4.4s
    fcvtzu v5.4s, v5.4s
    fcvtzu v6.4s, v6.4s
    fcvtzu v7.4s, v7.4s
    xtn v4.4h, v4.4s
    xtn2 v4.8h, v5.4s
    xtn v6.4h, v6.4s
    xtn2 v6.8h, v7.4s
    xtn v4.8b, v4.8h
    xtn2 v4.16b, v6.8h
    st1 {v4.16b}, [x2], #16
    subs x3, x3, #4
    b.ne 2b
    ret
