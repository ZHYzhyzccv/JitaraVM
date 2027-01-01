# Stage 1D — AdvSIMD 扩展与 BL/BLR/RET 调用链

## 本轮增量文件

- `native/src/translator.rs`：扩展 AdvSIMD 解码白名单，加入实际汇编 ELF opcode 的 decoder 单测。
- `native/src/native_lowering.rs`：对支持的 AdvSIMD 指令直接发射宿主 A64 指令；LD1/2/3/4 与 ST1/2/3/4 先检查 guest 地址范围，再直接发射宿主结构化 SIMD 访存；新增 LDN/STn 与 FP16 直接发射测试。
- `native/src/elf_runner.rs`：NEON、FP16、调用链 ELF 检查，修正重复调用链测试；区分静态 LinkCell 命中和 BLR/RET dispatch 命中计数。
- `native/src/lib.rs`、`app/.../MainActivity.kt`、`NativeBridge.kt`：保留并连接 AdvSIMD、FP16、BL/BLR/RET、软件 SMC 测试入口。
- `examples/neon_extended_smoke.S/.elf`：排列、归约、widening multiply、LD1 1/2/3/4-register、LD2/3/4、ST1/2/3/4 结果校验。
- `examples/fp16_smoke.S/.elf`：FP16 FADD/FSUB/FMUL/FDIV lane 结果校验。
- `examples/call_chain.S/.elf`：BL、BLR、RET 语义与 warm dispatch 测试。
- `scripts/build_stage1d_samples.sh`：重建三个 Stage1D 样本。

## NEON lowering 的真实覆盖

### 直接发射到宿主 Q 寄存器指令

| 家族 | 当前覆盖 |
|---|---|
| DUP/INS | GPR→向量白名单、向量元素 DUP；部分 lane/element size |
| 排列 | EXT、REV16/32/64、TRN1/2、ZIP1/2、UZP1/2 |
| 归约 | ADDV、SMAXV、SMINV、UMAXV、UMINV 当前编码族 |
| widening multiply | SMULL/UMULL 当前解码 mask 覆盖的形式 |
| 访存 | Q=1、无 post-index 的 LD1 1/2/3/4-register、LD2、LD3、LD4、ST1/2/3/4 |
| FP16 | `.8H` FADD/FSUB/FMUL/FDIV |

Kind 0 运算直接把经白名单确认的 guest instruction word 写入 native code cache。Kind 1/2 仅把 GPR 操作数/结果映射到 scratch GPR，向量 opcode 本身仍由宿主执行。结构化访存由 helper 计算并检查 guest RAM host pointer，实际 LDn/STn 由 host SIMD 指令完成。ARM64 上 AdvSIMD lowering 失败会终止该 ELF，不允许解释器回退。

### FP16 主机约束

FP16 ELF 使用 `.8h` FADD/FSUB/FMUL/FDIV。运行前读取 `AT_HWCAP` 的 `HWCAP_ASIMDHP` 位；没有该位则返回明确错误，不试执行可能触发 SIGILL 的指令。此能力标志不能替代 Android 真机上的正确性测试。

## BL/BLR/RET 语义

- BL 将 guest `PC+4` 写入 X30，并使用静态 LinkCell。目标 TB 未编译时返回 runner；目标编译后 Release store 发布宿主入口，源 TB 通过 `LDAR` 取入口并 `BR`。
- BLR 将 `PC+4` 写入 X30，再把 guest 目标 PC 通过 `NativeDispatchTable` 查找。表项命中时从生成机器码 `BR`；miss 时更新 guest PC，返回 runner 编译目标并发布表项。
- RET 从 guest X30 取得返回地址，走相同 dispatch table。warm return hit 直接 BR 到已编译的返回 TB。
- dispatch table 是 4096 项 direct-mapped 表；冲突或尚未编译目标会 miss。没有多级 BTB、预测器或间接目标 polymorphic cache。
- LinkCell/dispatch table 只支持单线程、单 guest vCPU 生命周期。并发代码执行和安全 epoch reclamation 未实现。

## ELF 测试

### `neon_extended_smoke.elf`

检查 GPR DUP、INS、lane DUP、EXT、REV16/32/64、TRN1/2、ZIP1/2、UZP1/2、ADDV、signed/unsigned MAXV/MINV、SMULL/UMULL、LD1 1/2/3/4-register、LD2/3/4、ST1/2/3/4。所有结果比较通过后 PL011 输出 `E`，失败输出 `F`。SMULL/UMULL 数据被设计为 lane[7] 期望 16。

### `fp16_smoke.elf`

对半精度 1.0 与 2.0 做 1+2、2−1、1×2、2÷1，检查结果半精度编码后输出 `H`。仅在宿主 HWCAP_ASIMDHP 存在时执行。

### `call_chain.elf`

循环内执行直接 BL increment，再 BLR x4 调用同一函数；被调函数用 RET 返回。12 轮后 x0 应为 24。循环之后再对 `no_prior_call` 发出两条 BLR：第一次目标没有进入 dispatch table，必须 miss 并由 runner 翻译；第二次调用同一 guest PC，要求 dispatch table warm hit。通过输出 `C`。静态 ELF 测试要求至少三处 BLR 编码（循环中的 BLR，以及 cold/warm pair）；ARM64 运行测试要求 native TB 被执行、解释器 TB 为 0，且间接链与静态链计数均大于 0。

## SMC 状态（本轮未完成硬件模式）

现有 4 KiB 软件 SMC 保持不变。写入通过 GuestMemory/checked helper 路径识别代码页并让 native TB 退出，runner 去链化并重译。

本轮没有实现宿主 `mprotect(PROT_READ)` + `SIGSEGV`。这是有意不伪造：现有 GuestMemory 底层为 `Vec<u8>`，不是独立页对齐 mmap；对 Vec 的任意页调用 mprotect 可能影响同一分配器宿主页上的其它对象。安全实现需要：

1. 把 guest RAM 迁移为独立匿名 mmap，完善 Clone/Drop/范围和 4/16/64 KiB 宿主页适配；
2. 为代码页建立宿主保护粒度映射（宿主页大于 4 KiB 时必须按覆盖页组失效）；
3. SIGSEGV handler 使用预分配、无锁/无分配队列记录 fault page，并对非 guest fault 链接回 Android/ART 原处理器；
4. fault page 临时解保护、允许 faulting store 重试，native TB 在 store 后必须退出，然后 runner 去链化、失效、再按策略恢复只读保护；
5. 处理线程安装/卸载、信号 handler 并发、异常返回和进程生命周期；
6. 使用实际 Android API/ABI 设备做信号冲突、跨页写与重译压力测试。

以上实现未包含在当前代码中，当前自测只证明软件 SMC，不得标注为硬件写保护通过。

## 当前不覆盖

完整 NEON/AdvSIMD 仍未完成：FMLA/FMLS、FMAX/FMIN、FRINT、浮点转换/舍入/FPCR/FPSR 副作用、AES/SHA/PMULL、ADDP、更多 reduction、可变移位、饱和窄化、全部 lane transfer、TBL 多表、LDn/STn lane/replicate/post-index 形式、Q=0 arrangements 等均不在此轮白名单中。A64 的完整访存和异常/系统寄存器语义同样未完成。

## 编译与验收

```bash
./scripts/build_stage1d_samples.sh
cd native && cargo test -- --nocapture && cd ..
./scripts/build_native.sh
./gradlew assembleDebug
```

本轮静态检查：Clang/LLD 已生成 ELF；`file`/`readelf`/`llvm-objdump` 确认 ELF64 AArch64 及指令编码。当前执行环境无 Cargo/Rust、Gradle、Android SDK/NDK 和 ARM64 真机，未运行 Rust 单测、APK 构建或设备执行。
