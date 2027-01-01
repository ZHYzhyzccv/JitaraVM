// AArch64 LDXR/STXR smoke test：单 vCPU exclusive monitor，成功后输出 'A'。
.section .text
.global _start
.type _start, %function
_start:
    adr x0, value
retry:
    ldxr x1, [x0]
    add x1, x1, #1
    stxr w2, x1, [x0]
    cbnz w2, retry
    movz x3, #0x0900, lsl #16
    movz w4, #65
    strb w4, [x3]
    wfe
    .balign 8
value:
    .xword 0x28
.size _start, .-_start
