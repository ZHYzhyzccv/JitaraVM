// 阶段 1 裸 AArch64 guest 示例：把字符串写入 PL011，然后 WFE 停机。
// 目标串口地址与常见 ARM virt 平台一致：0x09000000。
.global _start
.text
_start:
    movz x0, #0x900, lsl #16
    adr  x1, message
loop:
    ldrb w2, [x1], #1
    cbz  w2, done
    strb w2, [x0]
    b    loop
done:
    wfe
message:
    .asciz "hello from guest\n"
