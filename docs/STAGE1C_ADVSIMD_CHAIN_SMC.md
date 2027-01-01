# Stage 1C — AdvSIMD Native Lowering / TB Chaining / Page SMC

## 1. 本轮目标与文件清单

在历史 Stage1B 工程内增量修改，不更换工程结构与 ARM64→ARM64 DBT 路线。

| 文件 | 变化 |
|---|---|
| `native/src/translator.rs` | 增加受支持 AdvSIMD 编码族、解释参考语义测试；guest RAM host pointer 与页级 SMC 标记；修复 UZP1 lane 编排；增加 4-register LD1/ST1 测试 |
| `native/src/native_lowering.rs` | V0–V31 映射 host Q0–Q31；直接发射向量运算和 Q/LD1/ST1；checked memory pointer helper；静态分支 LinkCell tail-chain；预算与错误路径修正 |
| `native/src/code_cache.rs` | 使用稳定 `AtomicUsize` LinkCell；编译后 release publish，失效/淘汰时 release unlink，目标入口由生成代码 LDAR acquire 读取 |
| `native/src/elf_runner.rs` | 编译新 TB 后回填已有源边；页失效后清除受影响 TB 和入边；跨页 TB 清理独占页标记；新增 NEON/SMC ELF tests 和 3 路基准 |
| `native/src/lib.rs` | 新增 AdvSIMD、SMC 测试 JNI 和 engine report |
| `app/src/main/java/com/droidwin/arm64/MainActivity.kt` | 新增 AdvSIMD、SMC 自测入口；保留 JIT 性能自测 |
| `app/src/main/java/com/droidwin/arm64/NativeBridge.kt` | 声明两个 JNI 方法 |
| `examples/neon_smoke.S/.elf` | NEON 结果验证样本，2/4 Q LD1、ADD、FADD、UMOV、分支检查 |
| `examples/smc_smoke.S/.elf` | 写入已执行代码页，验证失效重译 |
| `scripts/build_stage1c_samples.sh` | 重建本轮静态 AArch64 ELF |
| `README.md`、`docs/BUILD_ANDROID.md`、`docs/LIMITATIONS.md`、`docs/PORTING_PLAN.md` | 同步本轮能力与未覆盖范围 |

## 2. AdvSIMD native lowering

### Guest/host vector state

Guest V0–V31 直接映射到宿主 Q0–Q31。`CpuState` 使用 16 字节对齐布局，并在 GPR bank 后增加对齐填充，保证 `CpuState.v` 的起始偏移按 16 字节对齐。TB 入口从 `CpuState.v` 加载向量；TB 正常退出或链接前写回向量状态。窄 helper 调用前先保存 Q 状态，helper 返回后重载。

### 直接发射指令

对 kind 0 的向量算术/逻辑/比较/移位/排列，`lower_one()` 将已白名单解码的 guest A64 指令字直接写入 host code cache；这不是 Rust interpreter 包装。native tests 逐项断言 lowered words 包含相同指令编码。

Q load/store 与 LD1/ST1 也不再通过 Rust data-copy helper：`droidwin_native_guest_mem_ptr()` 只检查 guest RAM 地址范围；store 时先标记相应 SMC 页，然后生成代码将基址寄存器替换为 X0，并直接发射 host `LDR Q` / `STR Q` / `LD1` / `ST1`。指针仅在当前 TB 调用期间使用，guest RAM 不会在调用中扩容。

### 白名单

- Integer: `ADD`, `SUB`, `MUL`。
- Compare: `CMEQ`, `CMGT`, `CMGE`。
- Saturating: `SQADD`, `UQADD`, `SQSUB`, `UQSUB`。
- Logical: `AND`, `ORR`, `EOR`, `BIC`。
- Vector FP: `FADD`, `FSUB`, `FMUL`, `FDIV`（当前 decoder 支持的 S/D 向量 arrangements）。
- Immediate shifts: `SHL`, `SSHR`, `USHR`。
- Permute/table: `EXT`, `TRN1`, `ZIP1`, `UZP1`, `TBL`（单 128-bit table）。
- Transfer: 限定形式 `DUP` / `INS`，`UMOV Wd,Vn.S[lane 0..3]`。
- Memory: Q `LDR`/`STR` unsigned immediate；无 post-index 的 `LD1`/`ST1` 两或四个 Q 寄存器形式。

其它 AdvSIMD/FP 编码明确返回 decode error；ARM64 运行器对已识别 AdvSIMD TB 的 lowering failure 不会静默 fallback 成 interpreter。

## 3. TB chaining

### LinkCell 结构

每条静态 taken/fallthrough 边在 code cache 分配稳定 `Box<AtomicUsize>`。生成代码从 literal pool 取 cell 地址，再执行 `LDAR X16,[X16]`：

- cell=0：跳到 TB 共享 epilogue，回到 runner；runner 翻译目标 TB。
- 目标 TB 编译成功：runner 对已有源 TB 的 LinkCell 执行 `store(target_entry, Release)`。
- cell!=0：源 TB 保存 guest CpuState/vector state（仅 vector-live TB 才落盘 Q bank），恢复调用者 host frame，直接 `BR X16` 到目标 TB，不回到 Rust TB 调度层。
- 每条 guest 指令前的 budget compare 使用 `SUBS`，未触发退出时立即从 `CpuState.nzcv` 恢复 host NZCV，保证不会污染后续 guest `B.cond`。
- 目标 TB 因 LRU/SMC 淘汰：先对所有来源 `store(0, Release)`，再删除目标 executable mapping。宿主执行 `LDAR` 与 Release publish/unlink 配对。

支持静态直接分支 `B` 和条件边 `B.cond`、`CBZ/CBNZ`、`TBZ/TBNZ`。`BR/BLR/RET` 是运行时寄存器目标，当前结束 TB 并回到 runner，不做间接分支缓存。

当前 runner 是单线程、单 guest vCPU。多线程同时执行 TB 时，原子 LinkCell 本身不足以保护“读到目标指针后目标映射被并发卸载”的竞态；多 vCPU/并发 code-cache 回收未实现。

## 4. 页级 SMC

`GuestMemory` 维护 `protected_code_pages` 和 `invalidated_code_pages`，guest 页粒度固定为 4 KiB：

- 新翻译的 TB 覆盖到的 guest code page 加入保护集合。
- 标量 store helper、向量 checked host pointer store、`store_u128()`/`store()`/`load_bytes_mut()` 会检查写区间跨过的所有页，并只标记已保护页。
- Native 标量 store 和 exclusive store 执行后立即结束当前 TB；Q/LD1/ST1 向量访存也在单条访存后结束 TB。即使普通数据写入也保守地结束 TB；解释执行路径在检测到本条指令新增 SMC 页后立即退出。这样 runner 能先处理写入失效，再执行后续分支，避免链到同页旧 TB。
- 提供 `invalidate_code_page(address)`、`invalidate_code_range(start,len)`、`invalidate_all_code_pages()` API。
- runner 收集失效页，只删除覆盖这些页的 TB，逐条解除指向被删除入口的 LinkCell，然后清理不再被任何 TB 使用的保护页。
- 下次 guest PC 进入失效 TB 时重新 fetch、decode、lower 和 compile。

**重要：这是软件写路径检查，不是宿主页 `mprotect(PROT_READ)` 写保护，也没有 SIGSEGV/page-fault 捕获。** 任何以后新加的 guest RAM 直写必须先走统一的 checked pointer 或显式调用 page invalidation API，否则可能遗漏 SMC。

## 5. 新增自测

### AdvSIMD ELF

`examples/neon_smoke.S/.elf`：

1. `LD1 {v0.4s,v1.4s}` 读取两 Q；检查 128-bit ADD/SUB/MUL、CMGT/CMGE。
2. `LD1 {v3.4s,v4.4s}` 后逐项检查向量 FADD/FSUB/FMUL/FDIV 的 IEEE-754 bit pattern。
3. `LD1 {v6.16b-v9.16b}` 四 Q 结构读取，检查 V9 lane 0。
4. 检查 signed/unsigned 饱和加减、AND/ORR/EOR/BIC、CMEQ、SHL/SSHR/USHR。
5. 检查 ZIP1/TRN1/UZP1/EXT 排列，以及 DUP/INS→UMOV lane 搬移。
6. 每一项结果都由 guest GPR 与预期常量比较；全部通过输出 `N`，失败输出 `F`，然后 `WFE`。
7. Android ARM64 测试入口额外要求该 ELF 的 `interpreter_blocks_executed == 0`，确保 AdvSIMD 指令没有回退到 IR 解释器。

### SMC ELF

`examples/smc_smoke.S/.elf` 先执行旧 `MOVZ W2,#0` 并缓存 TB；随后通过 guest `STR W1,[X0]` 将其替换成 `MOVZ W2,#1`。后继 `CBZ W2,patcher` 会因旧值 0 再次进入 patcher，因新值 1 才能落入 success 并输出 `S`。因此若未失效并重译、仍执行旧指令，程序会回到 patcher 而不会误报成功。写入标记 4 KiB 代码页、runner 失效该页 TB 和所有入边；重译后 guest 输出 `S`。

### 性能基准

App “JIT 性能自测”使用固定循环 TB、相同迭代次数，对比：

1. IR interpreter。
2. Native TB，每次退出到 Rust runner 再调用。
3. Native TB 自链接，循环内部通过 link cell `BR` 自己，不回到 runner。

三者核对 x0 结果；linked path 还核对 native chain counter。基准仅反映短整数循环，不外推 Windows 工作负载。非 AArch64 桌面主机只返回解释器耗时，不会显示虚假的 JIT 倍数。

## 6. 构建与验证

```bash
./scripts/build_stage1c_samples.sh
cd native
cargo test -- --nocapture
cd ..
./scripts/build_native.sh
./gradlew assembleDebug
```

Windows PowerShell/CMD：

```bat
scripts\build_stage1c_samples.sh
scripts\build_native.bat
cd native && cargo test -- --nocapture && cd ..
gradlew.bat assembleDebug
```

预期 App 测试输出：

- AdvSIMD：`PASS`，PL011 `N`，含 ADD/FADD/SQADD/CMEQ/SHL/UMOV 和 2/4 Q LD1 结果检查。
- SMC：`PASS`，PL011 `S`，`smc_pages_invalidated >= 1`，`smc_invalidations >= 2`，`translated_blocks` 应显示失效前后重译的累计值。程序只有执行重译后的 `MOVZ W2,#1` 才能输出 `S`。
- ARM64 JIT benchmark：x0 三路结果均等于迭代数；linked loop 的 `native_chain_count = iterations - 1`。耗时与倍率按当前设备报告，不预设目标数值。

当前构建容器有 Clang/LLD，但没有 Rust/Cargo、Gradle、Android SDK/NDK。因此本轮已重建 ELF 并用 `file`、`readelf`、`llvm-objdump` 检查；尚未运行 Rust 单元测试、APK 构建或 Android 真机 JIT。不可将静态产物检查写成通过完整构建。

## 7. 性能预期与数据边界

TB chaining 减少静态分支目标已编译后的 runner 往返；对于短小、循环密集、分支目标可静态确定的 guest 代码，预期链化 native TB 会快于每块返回 runner 的未链化路径。AdvSIMD 算术/比较/移位/排列直接复用宿主 Q 指令，预期比逐 lane Rust 解释快，但实际结果受手机 SoC、热节流、Android ROM、TB 大小、helper 访存次数影响。当前环境没有可执行 ARM64 机器码的真机，因此**没有测得可引用的倍数或毫秒数据**；App benchmark 会在用户设备上给出解释器/未链化/链化实际毫秒和比率，不预设或伪造提速目标。

即使这三项在真机通过，阶段 1 仍未达到完整 Windows 内核指令覆盖：未完成的 AdvSIMD/FP、BR/BLR/RET 间接链化、真正 host page write-protect/SIGSEGV SMC、并发多 vCPU、完整系统寄存器副作用、MMU、异常/中断均在 `LIMITATIONS.md` 列明。

---

> **历史阶段说明：** 本文保留 Stage1C 当时的覆盖记录。后续 Stage1D 已扩展 DUP/INS/EXT/REV/TRN/ZIP/UZP、ADDV/MAXV/MINV、SMULL/UMULL、LD1 1/2/3/4-register、LD2/LD3/LD4、ST1/ST2/ST3/ST4、FP16 `.8H` 算术，并加入 BLR/RET 动态 dispatch table。请以 [`STAGE1D_CALLS_SIMD.md`](STAGE1D_CALLS_SIMD.md)、`LIMITATIONS.md` 和当前 README 为本包当前状态。Stage1D 仍未实现宿主 mprotect+SIGSEGV 硬件 SMC。
