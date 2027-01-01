// 循环密集型性能样本：循环 1000 次，结束后 WFE。
.section .text
.global _start
.type _start, %function
_start:
    movz x1, #1000
loop:
    add x0, x0, #1
    subs x1, x1, #1
    b.ne loop
    wfe
.size _start, .-_start
