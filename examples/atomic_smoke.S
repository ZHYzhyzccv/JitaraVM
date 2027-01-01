.section .text
.global _start
.type _start, %function
.arch armv8.1-a
_start:
    adr     x8, value
    mov     x6, #5
    ldadd   x6, x7, [x8]       // value: 40 -> 45, x7 receives 40
    mov     x9, #40
    cmp     x7, x9
    b.ne    fail

    mov     x0, #45
    mov     x1, #77
    cas     x0, x1, [x8]       // CAS success: value 45 -> 77, x0 receives 45
    mov     x9, #45
    cmp     x0, x9
    b.ne    fail

    mov     x12, #99
    swp     x12, x13, [x8]     // value 77 -> 99, x13 receives 77
    mov     x9, #77
    cmp     x13, x9
    b.ne    fail

    movz    x3, #0x0900, lsl #16
    mov     w4, #'L'
    strb    w4, [x3]
    wfe

fail:
    movz    x3, #0x0900, lsl #16
    mov     w4, #'E'
    strb    w4, [x3]
    wfe

.section .data
.align 3
value:
    .quad 40
