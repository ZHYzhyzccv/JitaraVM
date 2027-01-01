// SMC 自测：旧 MOVZ W2,#0 使 CBZ 跳转到 patcher；patcher 将指令改写为
// MOVZ W2,#1。只有失效并重译后，CBZ 才会落到 success 并输出 S。
.text
.global _start
.type _start, %function
_start:
    b       patch_site

patcher:
    adr     x0, patch_site
    movz    w1, #0x22
    movk    w1, #0x5280, lsl #16        // W1 = 0x52800022 (MOVZ W2,#1)
    str     w1, [x0]                   // 写入当前受保护的 guest code page
    b       patch_site

patch_site:
    .word   0x52800002                 // 旧代码：MOVZ W2,#0
    cbz     w2, patcher                // 旧值 0 -> patch；新值 1 -> success

success:
    movz    x0, #0x900, lsl #16
    mov     w2, #'S'
    strb    w2, [x0]
    wfe

failure:
    movz    x0, #0x900, lsl #16
    mov     w2, #'F'
    strb    w2, [x0]
    wfe
