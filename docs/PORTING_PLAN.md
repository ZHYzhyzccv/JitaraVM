# JitaraVM 移植路线与阶段验收门禁

## 当前阶段门禁

**阶段 1：A64 DBT — 仍为部分实现，未通过最终验收。** Stage1D 增加了受限 AdvSIMD native lowering、BL/BLR/RET warm dispatch chaining 和 ELF 样本。软件 SMC 仍保留；宿主 `mprotect + SIGSEGV` 硬件 SMC 尚未完成。完整 ARM64 Windows 内核启动所需 decoder、EL1、异常和内存语义仍不完整，不得进入阶段 2。

## Stage1D 本轮增量

- AdvSIMD：DUP/INS 部分形式、EXT、REV16/32/64、TRN1/2、ZIP1/2、UZP1/2、ADDV、signed/unsigned MAXV/MINV、SMULL/UMULL、FP16 `.8H` FADD/FSUB/FMUL/FDIV。
- 结构化访存：Q=1、无 post-index 的 LD1 1/2/3/4-register、LD2/3/4 与 ST1/2/3/4；地址界限/SMC 由窄 helper 检查，真实访存由 host SIMD opcode 执行。
- 调用链：BL 写 X30 并静态 LinkCell 链化；BLR 写 X30 后 dispatch lookup；RET 使用 X30 查表；warm hit 直接 BR，miss 返回 runner 编译目标。
- 测试：`neon_extended_smoke.elf`、`fp16_smoke.elf`、`call_chain.elf`；App 增加 AdvSIMD、FP16、BL/BLR/RET 自测入口，沿用软件 SMC 自测。

## 阶段 1 剩余门禁

1. 补足 Windows 实际需要的整数、访存、AdvSIMD/FP、系统寄存器/异常等指令语义；当前 AdvSIMD 是受限白名单，不是完整 NEON。
2. 扩展完整 A64 间接链缓存/间接预测；当前 direct-mapped dispatch 冲突会 miss，动态 miss 回 runner；多线程 TB 执行和安全并发回收未实现。
3. 完成硬件 SMC：独立 guest RAM mmap、宿主页粒度适配、mprotect 代码页只读、SIGSEGV handler 的异步信号安全失效队列、Android/ART 原处理器链式协作、fault store 重试和重新保护；当前只有软件页检查。
4. 扩展差分覆盖：官方指令样本、所有 vector lane/arrangements、FP rounding/exception、LDn/STn post-index/replicate/lane、跨页 SMC、dispatch 冲突/淘汰。
5. 必须完成 Rust/Cargo build、Android Gradle build、arm64-v8a 真机执行与跑分。以上完成之前阶段 1 不验收。

## 六阶段路线

| 阶段 | 内容 | 状态 |
|---|---|---|
| 1 | A64 decoder/IR/native DBT/AdvSIMD subset/call chain/SMC | **部分实现，未验收** |
| 2 | guest 软件 MMU、4K/16K/64K 页表、TTBR/TLB/ASID/权限 fault | 未开始；现有 guest_mmu.rs 不是 Windows guest MMU |
| 3 | EL0/EL1、异常向量、ERET、GICv3、虚拟定时器 | 未开始 |
| 4 | UEFI、PE/COFF、Boot Services、GOP、ACPI/AML/SMBIOS | 未开始 |
| 5 | PCIe、NVMe/QCOW2、xHCI/HID、显示、网络、音频、RTC、PSCI | 未开始 |
| 6 | Windows ARM64 ID/MSR、HVC/WFI/CNTVCT、启动兼容 | 未开始 |

## 性能评估门禁

App 基准对相同循环结果测量 IR interpreter、native 每次返回 runner、native chain warm loop。只报告设备实测毫秒和倍率，不预设性能数字。阶段 1 最终还要在 Android ARM64 设备上测试整数、load/store、SIMD、branch、SMC workloads，记录编译耗时、热 TB 时间、链命中、helper 比率与 code cache 占用。

## 当前可见结果

App 可导入文件、运行部分 ELF/JIT 自测与诊断；测试通过不表示 Windows 引导可用。当前不会出现 Windows Boot Manager、Windows 登录页或桌面。
