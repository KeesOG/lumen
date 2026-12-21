// lumen_text_coverage_neon: see the Rust wrapper that declares it for the contract (what it reads and writes).
// Rules for every file here (checked by a test): a leaf function, no stack, only registers a caller
// expects to lose (x0-x17, v0-v7, v16-v31). The Rust reference beside the wrapper is the meaning;
// a test compares the two on random and broken input, run as arm64 (D129, D134).
//
// In: x0 = acc, x1 = out, x2 = n.
    .text
    .p2align 4
    .global lumen_text_coverage_neon
    .global _lumen_text_coverage_neon
lumen_text_coverage_neon:
_lumen_text_coverage_neon:
    movi v3.4s, #0  // zero, shifted in
    movi v4.4s, #0  // the running sum, in every lane
    fmov v5.4s, #1.0
    mov w9, #0x437f0000  // 255.0
    dup v6.4s, w9
    fmov v7.4s, #0.5
2:
    ld1 {v0.4s}, [x0], #16
    ext v1.16b, v3.16b, v0.16b, #12  // [0, a0, a1, a2]
    fadd v0.4s, v0.4s, v1.4s
    ext v1.16b, v3.16b, v0.16b, #8  // [0, 0, b0, b1]
    fadd v0.4s, v0.4s, v1.4s  // the sums inside the group
    fadd v0.4s, v0.4s, v4.4s  // and the sum before it
    dup v4.4s, v0.s[3]
    fabs v1.4s, v0.4s
    fminnm v1.4s, v1.4s, v5.4s  // as Rust's `min`: a NaN gives the other side
    fmul v1.4s, v1.4s, v6.4s
    fadd v1.4s, v1.4s, v7.4s
    fcvtzu v1.4s, v1.4s
    xtn v1.4h, v1.4s
    xtn v1.8b, v1.8h
    st1 {v1.s}[0], [x1], #4
    subs x2, x2, #4
    b.ne 2b
    ret
