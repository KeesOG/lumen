// lumen_icon_blend_neon: see the Rust wrapper that declares it for the contract (what it reads and writes).
// Rules for every file here (checked by a test): a leaf function, no stack, only registers a caller
// expects to lose (x0-x17, v0-v7, v16-v31). The Rust reference beside the wrapper is the meaning;
// a test compares the two on random and broken input, run as arm64 (D129, D134).
//
// In: x0 = src, x1 = dst, x2 = cov, x3 = n.
    .text
    .p2align 4
    .global lumen_icon_blend_neon
    .global _lumen_icon_blend_neon
lumen_icon_blend_neon:
_lumen_icon_blend_neon:
    ld1 {v16.4s}, [x0]  // the colour
    dup v17.4s, v16.s[3]  // its alpha
    fmov v18.4s, #1.0
    mov w9, #0x437f0000  // 255.0
    dup v19.4s, w9
2:
    ldr w9, [x2], #4
    cbz w9, 3f
    fmov s0, w9
    uxtl v0.8h, v0.8b
    uxtl v0.4s, v0.4h
    ucvtf v0.4s, v0.4s
    fdiv v0.4s, v0.4s, v19.4s  // k of the four pixels
    fmul v1.4s, v17.4s, v0.4s  // a = alpha * k
    fsub v1.4s, v18.4s, v1.4s  // 1 - a
    ld1 {v4.4s, v5.4s, v6.4s, v7.4s}, [x1]
    fcmeq v20.4s, v0.4s, #0.0  // the pixels of no coverage: they keep their value
    dup v2.4s, v0.s[0]
    dup v3.4s, v1.s[0]
    dup v21.4s, v20.s[0]
    fmul v2.4s, v16.4s, v2.4s  // src * k
    fmul v3.4s, v4.4s, v3.4s  // dst * (1 - a)
    fadd v2.4s, v2.4s, v3.4s
    bif v4.16b, v2.16b, v21.16b  // unless the pixel has no coverage
    dup v2.4s, v0.s[1]
    dup v3.4s, v1.s[1]
    dup v21.4s, v20.s[1]
    fmul v2.4s, v16.4s, v2.4s
    fmul v3.4s, v5.4s, v3.4s
    fadd v2.4s, v2.4s, v3.4s
    bif v5.16b, v2.16b, v21.16b
    dup v2.4s, v0.s[2]
    dup v3.4s, v1.s[2]
    dup v21.4s, v20.s[2]
    fmul v2.4s, v16.4s, v2.4s
    fmul v3.4s, v6.4s, v3.4s
    fadd v2.4s, v2.4s, v3.4s
    bif v6.16b, v2.16b, v21.16b
    dup v2.4s, v0.s[3]
    dup v3.4s, v1.s[3]
    dup v21.4s, v20.s[3]
    fmul v2.4s, v16.4s, v2.4s
    fmul v3.4s, v7.4s, v3.4s
    fadd v2.4s, v2.4s, v3.4s
    bif v7.16b, v2.16b, v21.16b
    st1 {v4.4s, v5.4s, v6.4s, v7.4s}, [x1]
3:
    add x1, x1, #64
    subs x3, x3, #4
    b.ne 2b
    ret
