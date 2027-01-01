// AArch64 标量 FP smoke test：覆盖 S/D FADD、FSUB、FMUL、FDIV。
// FP 寄存器由测试运行器预置输入；程序完成算术后写 'F' 到 PL011。
.section .text
.global _start
.type _start, %function
_start:
    fadd s0, s1, s2
    fsub d3, d4, d5
    fmul s6, s7, s8
    fdiv d9, d10, d11
    movz x0, #0x0900, lsl #16
    movz w1, #70
    strb w1, [x0]
    wfe
.size _start, .-_start
