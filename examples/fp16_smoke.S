// ARMv8.2-A FP16 向量运算自测。运行前由 HWCAP_ASIMDHP 检查主机能力。
.arch armv8.2-a+fp16
.text
.global _start
.type _start, %function
_start:
    adr     x1, fp16_data
    ld1     {v0.8h, v1.8h}, [x1]

    fadd    v2.8h, v0.8h, v1.8h
    umov    w3, v2.h[0]
    mov     w4, #0x4200       // 1.0 + 2.0 = 3.0
    cmp     w3, w4
    b.ne    fail

    fsub    v2.8h, v1.8h, v0.8h
    umov    w3, v2.h[0]
    mov     w4, #0x3c00       // 2.0 - 1.0 = 1.0
    cmp     w3, w4
    b.ne    fail

    fmul    v2.8h, v0.8h, v1.8h
    umov    w3, v2.h[0]
    mov     w4, #0x4000       // 1.0 * 2.0 = 2.0
    cmp     w3, w4
    b.ne    fail

    fdiv    v2.8h, v1.8h, v0.8h
    umov    w3, v2.h[0]
    mov     w4, #0x4000       // 2.0 / 1.0 = 2.0
    cmp     w3, w4
    b.ne    fail

    movz    x0, #0x0900, lsl #16
    mov     w2, #'H'
    strb    w2, [x0]
    wfe
fail:
    movz    x0, #0x0900, lsl #16
    mov     w2, #'F'
    strb    w2, [x0]
    wfe

.balign 16
fp16_data:
    .hword 0x3c00,0x3c00,0x3c00,0x3c00,0x3c00,0x3c00,0x3c00,0x3c00
    .hword 0x4000,0x4000,0x4000,0x4000,0x4000,0x4000,0x4000,0x4000
