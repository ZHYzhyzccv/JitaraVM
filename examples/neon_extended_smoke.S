// AdvSIMD 扩展自测：排列、跨元素归约/乘法、LD1/LD2/LD3/LD4、ST2/ST3/ST4。
// 通过全部 lane 结果检查后 PL011 输出 E。
.text
.global _start
.type _start, %function
_start:
    // GPR 与 lane 间 DUP/INS，以及向量排列。
    mov     w5, #0x55
    dup     v0.16b, w5
    umov    w6, v0.b[15]
    cmp     w6, w5
    b.ne    fail
    mov     w5, #0x9a
    ins     v0.b[3], w5
    umov    w6, v0.b[3]
    cmp     w6, w5
    b.ne    fail

    adr     x1, permute_data
    ld1     {v1.16b, v2.16b}, [x1]
    dup     v3.4s, v1.s[2]
    umov    w6, v3.s[3]
    movz    w7, #0x0908
    movk    w7, #0x0b0a, lsl #16
    cmp     w6, w7
    b.ne    fail
    ext     v3.16b, v1.16b, v2.16b, #8
    umov    w6, v3.b[0]
    mov     w7, #8
    cmp     w6, w7
    b.ne    fail
    // INS 向量 lane -> 向量 lane（区别于上面的 GPR→lane 形式）。
    ins     v0.b[4], v1.b[8]
    umov    w6, v0.b[4]
    umov    w7, v1.b[8]
    cmp     w6, w7
    b.ne    fail
    rev16   v3.16b, v1.16b
    umov    w6, v3.h[0]
    mov     w7, #1
    cmp     w6, w7
    b.ne    fail
    rev32   v3.16b, v1.16b
    umov    w6, v3.s[0]
    movz    w7, #0x0203
    movk    w7, #0x0001, lsl #16
    cmp     w6, w7
    b.ne    fail
    rev64   v3.16b, v1.16b
    umov    w6, v3.s[0]
    movz    w7, #0x0607
    movk    w7, #0x0405, lsl #16
    cmp     w6, w7
    b.ne    fail

    trn1    v3.4s, v1.4s, v2.4s
    umov    w6, v3.s[0]
    umov    w7, v1.s[0]
    cmp     w6, w7
    b.ne    fail
    trn2    v3.4s, v1.4s, v2.4s
    umov    w6, v3.s[0]
    umov    w7, v1.s[1]
    cmp     w6, w7
    b.ne    fail
    zip1    v3.4s, v1.4s, v2.4s
    umov    w6, v3.s[1]
    umov    w7, v2.s[0]
    cmp     w6, w7
    b.ne    fail
    zip2    v3.4s, v1.4s, v2.4s
    umov    w6, v3.s[1]
    umov    w7, v2.s[2]
    cmp     w6, w7
    b.ne    fail
    uzp1    v3.4s, v1.4s, v2.4s
    umov    w6, v3.s[1]
    umov    w7, v1.s[2]
    cmp     w6, w7
    b.ne    fail
    uzp2    v3.4s, v1.4s, v2.4s
    umov    w6, v3.s[1]
    umov    w7, v1.s[3]
    cmp     w6, w7
    b.ne    fail

    // 跨元素归约 ADDV / MAXV / MINV。
    adr     x1, reduce_data
    ld1     {v4.16b}, [x1]
    addv    b5, v4.16b
    umov    w6, v5.b[0]
    mov     w7, #136
    cmp     w6, w7
    b.ne    fail
    smaxv   b5, v4.16b
    umov    w6, v5.b[0]
    mov     w7, #16
    cmp     w6, w7
    b.ne    fail
    sminv   b5, v4.16b
    umov    w6, v5.b[0]
    mov     w7, #1
    cmp     w6, w7
    b.ne    fail
    umaxv   b5, v4.16b
    umov    w6, v5.b[0]
    mov     w7, #16
    cmp     w6, w7
    b.ne    fail
    uminv   b5, v4.16b
    umov    w6, v5.b[0]
    mov     w7, #1
    cmp     w6, w7
    b.ne    fail

    // SMULL / UMULL：低半部 8B 扩宽成 8H。
    adr     x1, mul_data
    ld1     {v6.16b, v7.16b}, [x1]
    smull   v8.8h, v6.8b, v7.8b
    umov    w6, v8.h[7]
    mov     w7, #16
    cmp     w6, w7
    b.ne    fail
    umull   v8.8h, v6.8b, v7.8b
    umov    w6, v8.h[7]
    cmp     w6, w7
    b.ne    fail

    // LD1/LD2/LD3/LD4 与对应 STn，检查结构解交织和写回数据。
    adr     x1, ld1_data
    ld1     {v9.16b}, [x1]
    umov    w6, v9.b[0]
    mov     w7, #1
    cmp     w6, w7
    b.ne    fail
    adr     x2, st1_data
    st1     {v9.16b}, [x2]
    ld1     {v28.16b}, [x2]
    umov    w6, v28.b[0]
    cmp     w6, w7
    b.ne    fail
    adr     x1, ld2_data
    ld2     {v10.16b,v11.16b}, [x1]
    umov    w6, v10.b[0]
    cmp     w6, w7
    b.ne    fail
    umov    w6, v11.b[0]
    mov     w7, #101
    cmp     w6, w7
    b.ne    fail
    adr     x2, st2_data
    st2     {v10.16b,v11.16b}, [x2]
    ld2     {v12.16b,v13.16b}, [x2]
    umov    w6, v13.b[0]
    cmp     w6, w7
    b.ne    fail

    adr     x1, ld3_data
    ld3     {v14.16b,v15.16b,v16.16b}, [x1]
    umov    w6, v16.b[0]
    mov     w7, #101
    cmp     w6, w7
    b.ne    fail
    adr     x2, st3_data
    st3     {v14.16b,v15.16b,v16.16b}, [x2]
    ld3     {v17.16b,v18.16b,v19.16b}, [x2]
    umov    w6, v19.b[0]
    cmp     w6, w7
    b.ne    fail

    adr     x1, ld4_data
    ld4     {v20.16b,v21.16b,v22.16b,v23.16b}, [x1]
    umov    w6, v23.b[0]
    mov     w7, #151
    cmp     w6, w7
    b.ne    fail
    adr     x2, st4_data
    st4     {v20.16b,v21.16b,v22.16b,v23.16b}, [x2]
    ld4     {v24.16b,v25.16b,v26.16b,v27.16b}, [x2]
    umov    w6, v27.b[0]
    cmp     w6, w7
    b.ne    fail

    // LD1 三寄存器与四寄存器排列形式也必须解码并原生执行。
    adr     x1, ld1_three_data
    ld1     {v28.16b,v29.16b,v30.16b}, [x1]
    umov    w6, v30.b[0]
    mov     w7, #101
    cmp     w6, w7
    b.ne    fail
    adr     x1, ld1_four_data
    ld1     {v28.16b,v29.16b,v30.16b,v31.16b}, [x1]
    umov    w6, v31.b[0]
    mov     w7, #151
    cmp     w6, w7
    b.ne    fail

    // ST1 2/3/4-register list 也要直接 lowering，并通过 LD1 回读校验。
    adr     x2, st1_two_data
    st1     {v20.16b,v21.16b}, [x2]
    ld1     {v28.16b,v29.16b}, [x2]
    umov    w6, v29.b[0]
    mov     w7, #51
    cmp     w6, w7
    b.ne    fail
    adr     x2, st1_three_data
    st1     {v20.16b,v21.16b,v22.16b}, [x2]
    ld1     {v28.16b,v29.16b,v30.16b}, [x2]
    umov    w6, v30.b[0]
    mov     w7, #101
    cmp     w6, w7
    b.ne    fail
    adr     x2, st1_four_data
    st1     {v20.16b,v21.16b,v22.16b,v23.16b}, [x2]
    ld1     {v28.16b,v29.16b,v30.16b,v31.16b}, [x2]
    umov    w6, v31.b[0]
    mov     w7, #151
    cmp     w6, w7
    b.ne    fail

    movz    x0, #0x0900, lsl #16
    mov     w2, #'E'
    strb    w2, [x0]
    wfe
fail:
    movz    x0, #0x0900, lsl #16
    mov     w2, #'F'
    strb    w2, [x0]
    wfe

.balign 16
permute_data:
    .byte 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15
    .byte 16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
reduce_data:
    .byte 1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16
mul_data:
    // v6.16b：低 8 lane 为 1..8；v7.16b：低 8 lane 全为 2。
    // SMULL/UMULL 的 lane[7] 因而应为 8*2=16。
    .byte 1,2,3,4,5,6,7,8,0,0,0,0,0,0,0,0
    .byte 2,2,2,2,2,2,2,2,0,0,0,0,0,0,0,0
ld1_data:
    .byte 1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16
ld2_data:
    .rept 16
      .byte 1,101
    .endr
ld3_data:
    .rept 16
      .byte 1,51,101
    .endr
ld4_data:
    .rept 16
      .byte 1,51,101,151
    .endr
st1_data: .space 16
st1_two_data: .space 32
st1_three_data: .space 48
st1_four_data: .space 64
st2_data: .space 32
st3_data: .space 48
st4_data: .space 64
ld1_three_data:
    .rept 16
      .byte 1,51,101
    .endr
ld1_four_data:
    .rept 16
      .byte 1,51,101,151
    .endr
