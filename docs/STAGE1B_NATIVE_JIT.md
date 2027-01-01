# Stage 1B：受限 A64 Native Lowering

## 1. 本轮修改文件

| 文件 | 变化 |
|---|---|
| `native/src/native_lowering.rs` | A64 代码发射器；逐条 IR 降低为真实宿主 A64 指令；窄 helper 调用与条件错误分支；新增 9 种 LSE RMW 机器码发射测试与 atomic PC 前移 |
| `native/src/code_cache.rs` | 替换旧整块 dispatcher trampoline；RW mmap → 指令缓存维护 → RX mprotect → 直接调用 CompiledBlock |
| `native/src/translator.rs` | CpuState ABI 布局、标量 S/D FP、exclusive、LSE CAS/RMW 解码与语义 helper，系统寄存器白名单、SMC block cut；新增 9 种 LSE 指令解码/语义测试 |
| `native/src/elf_runner.rs` | ARM64 默认 native compile/execute，失败时 interpreter fallback；TB LRU；FP/exclusive/LSE/loop ELF 测试；循环跑分函数 |
| `native/src/lib.rs` | 更新引擎报告；新增 `nativeRunJitBenchmark` JNI；自测报告 native/interpreter TB 数量 |
| `NativeBridge.kt` / `MainActivity.kt` | JIT 跑分 JNI 声明、App 按钮与后台跑分展示 |
| `DiskImage.kt` / `GuestDisplayView.kt` | 恢复历史工程缺失的 UI 数据模型与画布类，使现有 Activity 引用有源码定义 |
| `native/Cargo.toml` / `guest_mmu.rs` / `image.rs` / `jit_probe.rs` | 恢复 Rust crate 必需清单与旧 lib.rs 声明依赖 |
| Gradle / Manifest / build scripts | 补齐上一轮目录缺失的 Android Studio 工程元数据和 Rust 构建入口 |
| `examples/*.S`, `examples/*.elf` | 标量 FP、exclusive、LSE 原子和循环样本 |


## 1.1 本轮增量收尾修改（相对前一个 Stage1B 快照）

| 文件 | 本轮增量 |
|---|---|
| `native/src/lib.rs` | 显式声明 `native_lowering` 模块；修正引擎报告中 LSE 覆盖状态 |
| `native/src/native_lowering.rs` | 修正 LSE RMW/CAS TB 结束前 guest PC 未推进的缺陷；新增九种 LSE RMW 的机器码发射检查 |
| `native/src/translator.rs` | 新增九种 LSE RMW 编码与读改写结果测试，覆盖有符号/无符号 min/max 边界值 |
| `app/build.gradle.kts` | 按 Windows / Linux / macOS 选择原生构建脚本 |
| `scripts/build_native.bat` | 新增 Windows 原生库构建脚本 |
| `.cargo/config.toml` | 为 Android AArch64 so 增加 16 KiB 最大 ELF load segment 对齐参数 |
| `docs/BUILD_ANDROID.md` | 重写为与当前目录/脚本一致的构建说明，清理过期构建指引 |
| `README.md` / `docs/LIMITATIONS.md` | 更新限制和真实构建边界 |

核心函数：`decode_a64()` / `translate_block()`（解码与 TB）、`lower_block()` / `Emitter::lower_one()`（逐指令 native lowering）、`CompiledBlock::compile()` / `execute()`（RW→RX 代码缓存与直接调用）、`droidwin_native_mem_access()` / `droidwin_native_exclusive_access()` / `droidwin_native_atomic_access()` / `droidwin_native_sysreg_access()`（窄语义 helper）、`run_jit_benchmark()` 与 `nativeRunJitBenchmark()`（App 跑分入口）。

## 2. Native JIT 执行路径

ARM64 Android 的核心路径：

```text
Guest A64 word
    ↓ decode_a64
Typed Operation / TranslationBlock
    ↓ native_lowering::lower_block
Vec<u32>：宿主 AArch64 机器码
    ↓ mmap(PROT_READ | PROT_WRITE)
复制机器码
    ↓ CTR_EL0 + DC CVAU + IC IVAU + DSB + ISB
mprotect(PROT_READ | PROT_EXEC)
    ↓ CompiledBlock::execute()
直接进入生成的 A64 函数
```

这不是 trampoline 跳回整块 Rust IR dispatcher。算术、逻辑、常量、标量 FP、分支、屏障和提示指令都由宿主机器码直接执行。访存、系统寄存器、exclusive、LSE 操作通过专门的 C ABI helper 完成单条语义；它们不是整块 IR 分发器。若某个已解码 Operation 不能 native lowering，runner 将整块放入 `native_fallback` 集合并使用 `execute_tb`。

当前 guest GPR 仍存放在 `CpuState` 内存中。每条机器码指令读取/回写对应槽位，没有长期 host register allocation；这保证实现简单，但会增加访存和 helper 成本。

## 3. 已覆盖指令/语义

### 3.1 Native 机器码直接执行

- `MOVN/MOVZ/MOVK` 与内部 `LoadImm` 常量 materialization。
- `ADD/SUB` immediate 与 shifted-register，含基础 NZCV 更新。
- `AND/ORR/EOR/ANDS` shifted-register 与逻辑立即数掩码。
- `ADR/ADRP`。
- `B/BL`、`B.cond`、`CBZ/CBNZ`、`TBZ/TBNZ`、`BR/BLR/RET`。
- 标量 `FADD/FSUB/FMUL/FDIV` 的 S/D 变体。
- `DMB/DSB/ISB`、`NOP/SEV/SEVL`；`WFE/WFI` 在此 ELF 测试执行器中作为 guest 停机事件。

### 3.2 通过单条窄语义 helper 执行

- unsigned immediate GPR `LDR/STR`：8/16/32/64-bit；普通非对齐读写按软件 RAM 字节访问处理。
- unscaled immediate `LDUR/STUR` 及 pre-index / post-index 形式；暂不含 register-offset / signed / pair / literal load。
- `LDXR/LDAXR/STXR/STLXR`：byte/half/word/dword 访问，单 guest vCPU exclusive monitor；对齐检查，任意 guest RAM 写会递增全局 generation 并使 monitor 失效。
- LSE `CAS/CASA/CASL/CASAL`；`LDADD/LDCLR/LDEOR/LDSET/LDSMAX/LDSMIN/LDUMAX/LDUMIN/SWP` 及 acquire/release 变体。当前模型串行单 vCPU，不提供跨 vCPU 原子性。LSE RMW/CAS 作为 TB 终止指令执行 helper 后将 guest PC 更新为 PC+4。
- `MRS/MSR` 受限 key：`CurrentEL`、`MIDR_EL1`、`MPIDR_EL1`、若干 `ID_AA64*`、`SCTLR_EL1`、`CPACR_EL1`、`TTBR0_EL1`、`TTBR1_EL1`、`TCR_EL1`、`SPSR_EL1`、`ELR_EL1`、`MAIR_EL1`、`VBAR_EL1`。

ID 寄存器返回保守常量（多数为 0）；控制寄存器只保存/回读，不触发地址转换、缓存/TLB、异常入口或系统控制副作用。

## 4. 代码缓存、LRU、SMC 和分支

- 每个 TB 各自 mmap；写入期间 RW，执行期间 RX，不同时授予 W+X。
- `CTR_EL0` 决定 D/I cache line size；随后发出 `DC CVAU`、`IC IVAU`、`DSB ISH`、`ISB`。Android EL0 对 cache maintenance 的策略与 OEM ROM 需要设备验证。
- runner 维护最多 128 个 TB 的 LRU；淘汰时 drop 对应 `CompiledBlock`，munmap 释放 RX 区域。
- 普通 guest RAM store 与 atomic/exclusive 成功写入后递增 `GuestMemory.generation`。Store 被当作 TB 尾边界；运行器检测 generation 变化后清空全部 guest TB / native TB。它能避免执行缓存中的旧翻译，但不是页级 write-protect，也会因数据页写入而全局误失效。
- `direct_link_target` 和 `direct_link_hits` 目前是软件运行器侧的后继地址/命中统计；native TB 仍写回 guest PC、恢复寄存器并返回 Rust 循环。**尚未完成代码缓存中 TB→TB branch slot patching / direct native chain。**

## 5. 样本 ELF 和自动化测试

| 样本 | 内容 | 预期 UART / 结果 |
|---|---|---|
| `hello_uart.elf` | ADR、LDRB post-index、CBZ、STRB、B、WFE | `hello from guest` |
| `fp_smoke.elf` | FADD S、FSUB D、FMUL S、FDIV D | `F` |
| `exclusive_smoke.elf` | LDXR、ADD、STXR retry | `A` |
| `atomic_smoke.elf` | LDADD、CAS、SWP，并验证返回旧值 | `L` |
| `loop_bench.elf` | 1000 次 ADD/SUBS/B.NE 循环 | WFE 停机，3002 条 guest 指令 |

重新生成样本：

```bash
./scripts/build_stage1b_samples.sh
```

Rust tests（新增九种 LSE RMW 的 decode + 内存语义用例）：

```bash
cd native
cargo test -- --nocapture
```

App 内点击 **JIT 性能自测**：在 AArch64 Android 上对相同循环 TB 测量 interpreter 和 native `CompiledBlock` 的执行耗时；编译耗时不计入循环时间，结果包含 TB 函数调用开销。x86_64 等主机只执行解释器，明确显示无法执行 A64 机器码，不给出虚假倍率。

## 6. 本轮未覆盖指令

- NEON/AdvSIMD vector 整数/浮点、向量比较/移位、Q 寄存器向量访存均未实现；标量 S/D 四种 arithmetic 不等同于 NEON。
- 浮点比较/转换/舍入、FMA、估算、FPCR/FPSR exception flags 未实现。
- `LDR/STR` register-offset、signed loads、literal loads、pair LDP/STP、SIMD/结构化 loads/stores 未实现。
- LSE RMW 支持上表列举的 9 个基础操作和 CAS；不含 LSE pair、128-bit CASP、LSE2、RCpc 等扩展。
- Pair exclusive、跨 vCPU reservation invalidation、多个 guest CPU 的同步未实现。
- 更多系统寄存器（尤其计数器、缓存维护、TLBI、PMU、调试、FP/SIMD 控制）尚未建模。
- `HVC/SMC/SVC/BRK/HLT` 有 decode 分类；native lowerer 将 Exception Operation 交由 interpreter，而 interpreter 会明确返回 GuestException，不代表异常向量模型已完成。

未知编码在 decoder 直接报错；lowerer 不支持的已知 Operation 进入 interpreter fallback；如果 fallback 也无语义则停止运行。当前并无 Windows guest，因此不能给出对应 Windows STOP code。

## 7. 验收状态

| 检查 | 当前结果 |
|---|---|
| Clang 生成全部 AArch64 ELF | 已执行 |
| `file` / `readelf` ELF64 AArch64 核验 | 已执行 |
| `llvm-objdump` 检查 FP / exclusive / LSE / loop 编码 | 已执行 |
| Rust crate / 单测（含九种 LSE RMW decode/语义与 native lowering 发射测试） | 当前环境无 Rust/Cargo，未执行 |
| Android Gradle / APK | 当前环境无 Gradle / SDK / NDK，未执行 |
| Android ARM64 native JIT 真机 | 未执行 |
| 完整阶段 1 指令全集/直链/页级 SMC | 未完成 |

所以本轮是可检查的增量源码，不是已通过编译和设备验收的二进制交付。阶段 1 尚未完成，不应开始阶段 2。
