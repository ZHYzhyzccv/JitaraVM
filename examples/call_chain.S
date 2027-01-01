// 验证 BL 静态目标链化、BLR 动态查表和 RET 动态返回链。
// 首次目标未翻译时回 runner；后续调用/返回命中 direct-mapped dispatch table。
.text
.global _start
.type _start, %function
_start:
    adr     x4, increment
    mov     x1, #12
call_loop:
    bl      increment          // 静态目标：目标 TB 编译后回填 LinkCell
    blr     x4                 // 动态目标：后续从机器码 dispatch table 直接 BR
    subs    x1, x1, #1
    b.ne    call_loop

    // no_prior_call 尚未进入过 dispatch table：第一次 BLR 必须 miss 并交给 runner 编译。
    adr     x5, no_prior_call
    blr     x5
    // 同一目标第二次 BLR 应命中新发布的 dispatch slot 并直接 BR。
    blr     x5
    cmp     x0, #24             // 12 轮 direct BL + BLR 各自递增一次；两个 no-op 不改 x0
    b.ne    fail
    movz    x2, #0x0900, lsl #16
    mov     w3, #'C'
    strb    w3, [x2]
    wfe
fail:
    movz    x2, #0x0900, lsl #16
    mov     w3, #'F'
    strb    w3, [x2]
    wfe

.type increment, %function
increment:
    add     x0, x0, #1
    ret

.type no_prior_call, %function
no_prior_call:
    ret
