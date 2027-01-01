// AdvSIMD 运行时自测：每类指令都把结果搬到 GPR，与常量比较。
// PL011 输出 N 表示全部结果检查通过，F 表示至少一项不匹配。
.text
.global _start
.type _start, %function
_start:
    // 2-register LD1 + 128-bit ADD/SUB/MUL/compare。
    adr     x1, int_data
    ld1     {v0.4s, v1.4s}, [x1]       // V0=[1,2,3,4], V1=[10,20,30,40]
    add     v2.4s, v0.4s, v1.4s
    umov    w3, v2.s[0]
    mov     w4, #11
    cmp     w3, w4
    b.ne    fail
    umov    w3, v2.s[1]
    mov     w4, #22
    cmp     w3, w4
    b.ne    fail

    sub     v15.4s, v1.4s, v0.4s
    umov    w3, v15.s[0]
    mov     w4, #9
    cmp     w3, w4
    b.ne    fail
    mul     v15.4s, v0.4s, v1.4s
    umov    w3, v15.s[1]
    mov     w4, #40
    cmp     w3, w4
    b.ne    fail
    cmgt    v15.4s, v1.4s, v0.4s
    umov    w3, v15.s[0]
    cmn     w3, #1                    // 比较真结果必须是全 1
    b.ne    fail
    cmge    v15.4s, v1.4s, v0.4s
    umov    w3, v15.s[1]
    cmn     w3, #1
    b.ne    fail

    // 向量 FADD/FSUB/FMUL/FDIV，均核对 IEEE-754 单精度 bit pattern。
    adr     x1, fp_data
    ld1     {v3.4s, v4.4s}, [x1]
    fadd    v5.4s, v3.4s, v4.4s
    umov    w3, v5.s[0]
    movz    w4, #0x4000, lsl #16       // 2.0f
    cmp     w3, w4
    b.ne    fail
    fsub    v5.4s, v3.4s, v4.4s
    umov    w3, v5.s[0]
    movz    w4, #0x3f80, lsl #16       // 1.0f
    cmp     w3, w4
    b.ne    fail
    fmul    v5.4s, v3.4s, v4.4s
    umov    w3, v5.s[0]
    movz    w4, #0x3f40, lsl #16       // 0.75f
    cmp     w3, w4
    b.ne    fail
    fdiv    v5.4s, v3.4s, v4.4s
    umov    w3, v5.s[0]
    movz    w4, #0x4040, lsl #16       // 3.0f
    cmp     w3, w4
    b.ne    fail

    // 4-register LD1 + Q-lane extraction。
    adr     x1, lanes4
    ld1     {v6.16b-v9.16b}, [x1]
    umov    w3, v9.s[0]
    movz    w4, #0x4444
    movk    w4, #0x4444, lsl #16
    cmp     w3, w4
    b.ne    fail

    // 饱和加减：signed / unsigned byte lanes。
    adr     x1, sat_data
    ld1     {v10.16b, v11.16b}, [x1]
    sqadd   v12.16b, v10.16b, v11.16b // 120+20 -> signed 127
    umov    w3, v12.s[0]
    movz    w4, #0x7f7f
    movk    w4, #0x7f7f, lsl #16
    cmp     w3, w4
    b.ne    fail
    uqadd   v12.16b, v10.16b, v11.16b // unsigned 0x78+0x14 -> 0x8c
    umov    w3, v12.s[0]
    movz    w4, #0x8c8c
    movk    w4, #0x8c8c, lsl #16
    cmp     w3, w4
    b.ne    fail
    sqsub   v12.16b, v10.16b, v11.16b
    umov    w3, v12.s[0]
    movz    w4, #0x6464
    movk    w4, #0x6464, lsl #16
    cmp     w3, w4
    b.ne    fail
    uqsub   v12.16b, v10.16b, v11.16b
    umov    w3, v12.s[0]
    cmp     w3, w4
    b.ne    fail

    // AND/ORR/EOR/BIC 的 128 位结果。
    and     v12.16b, v10.16b, v11.16b
    umov    w3, v12.s[0]
    movz    w4, #0x1010
    movk    w4, #0x1010, lsl #16
    cmp     w3, w4
    b.ne    fail
    orr     v12.16b, v10.16b, v11.16b
    umov    w3, v12.s[0]
    movz    w4, #0x7c7c
    movk    w4, #0x7c7c, lsl #16
    cmp     w3, w4
    b.ne    fail
    eor     v12.16b, v10.16b, v11.16b
    umov    w3, v12.s[0]
    movz    w4, #0x6c6c
    movk    w4, #0x6c6c, lsl #16
    cmp     w3, w4
    b.ne    fail
    bic     v12.16b, v10.16b, v11.16b
    umov    w3, v12.s[0]
    movz    w4, #0x6868
    movk    w4, #0x6868, lsl #16
    cmp     w3, w4
    b.ne    fail

    // CMEQ 和左/右移立即数。
    cmeq    v13.4s, v2.4s, v2.4s
    umov    w3, v13.s[0]
    cmn     w3, #1
    b.ne    fail
    shl     v14.4s, v2.4s, #1
    umov    w3, v14.s[0]
    mov     w4, #22
    cmp     w3, w4
    b.ne    fail
    sshr    v14.4s, v2.4s, #1
    umov    w3, v14.s[0]
    mov     w4, #5
    cmp     w3, w4
    b.ne    fail
    ushr    v14.4s, v2.4s, #1
    umov    w3, v14.s[0]
    cmp     w3, w4
    b.ne    fail

    // ZIP1/TRN1/UZP1/EXT 排列，检查提取后的 lane。
    zip1    v15.4s, v0.4s, v1.4s
    umov    w3, v15.s[1]
    mov     w4, #10
    cmp     w3, w4
    b.ne    fail
    trn1    v15.4s, v0.4s, v1.4s
    umov    w3, v15.s[2]
    mov     w4, #3
    cmp     w3, w4
    b.ne    fail
    uzp1    v15.4s, v0.4s, v1.4s
    umov    w3, v15.s[1]
    cmp     w3, w4
    b.ne    fail
    ext     v15.16b, v0.16b, v1.16b, #8
    umov    w3, v15.s[0]
    cmp     w3, w4
    b.ne    fail

    // 有限白名单内的数据搬移：DUP W→4S，再 UMOV 最高 lane。
    mov     w4, #37
    dup     v15.4s, w4
    umov    w3, v15.s[3]
    cmp     w3, w4
    b.ne    fail
    mov     w4, #73
    ins     v15.s[0], w4
    umov    w3, v15.s[0]
    cmp     w3, w4
    b.ne    fail

    movz    x0, #0x900, lsl #16
    mov     w2, #'N'
    strb    w2, [x0]
    wfe
fail:
    movz    x0, #0x900, lsl #16
    mov     w2, #'F'
    strb    w2, [x0]
    wfe

.balign 16
int_data:
    .word 1, 2, 3, 4
    .word 10, 20, 30, 40
fp_data:
    .float 1.5, 2.5, 3.5, 4.5
    .float 0.5, 1.5, 2.5, 3.5
sat_data:
    .byte 0x78, 0x78, 0x78, 0x78, 0x78, 0x78, 0x78, 0x78
    .byte 0x78, 0x78, 0x78, 0x78, 0x78, 0x78, 0x78, 0x78
    .byte 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14
    .byte 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14
lanes4:
    .word 0x11111111, 0x11111111, 0x11111111, 0x11111111
    .word 0x22222222, 0x22222222, 0x22222222, 0x22222222
    .word 0x33333333, 0x33333333, 0x33333333, 0x33333333
    .word 0x44444444, 0x44444444, 0x44444444, 0x44444444
