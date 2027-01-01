# Stage1D 变更文件目录

本包是从现有 Stage1C 工作树继续修改的完整工程快照。没有新建替代架构。

## 本轮有实质修改的文件

- `native/src/translator.rs` — AdvSIMD decode whitelist 与实际 ELF 机器码单元测试；包含 LD1 1/2/3/4-register 和 LD2/3/4、ST1/2/3/4。
- `native/src/native_lowering.rs` — 上述向量指令的原生机器码发射测试；结构化访存走边界/SMC checked pointer 后直接发 host SIMD 操作；FP16 指令直接发射；动态 branch dispatch tail。
- `native/src/elf_runner.rs` — NEON、FP16、BL/BLR/RET 样本静态/运行测试与输出报告计数；修复重复调用链测试、补齐真实编码。
- `native/src/lib.rs` — Kotlin JNI 对应入口及测试报告。
- `app/src/main/java/com/droidwin/arm64/MainActivity.kt` — AdvSIMD、FP16、BL/BLR/RET、SMC 和 JIT benchmark 入口。
- `app/src/main/java/com/droidwin/arm64/NativeBridge.kt` — 对应 JNI 声明。
- `examples/neon_extended_smoke.S/.elf` — 扩展 AdvSIMD + LD1 3/4-register 数据检查；修正 Q=1 数据长度与 SMULL/UMULL 期望 lane。
- `examples/fp16_smoke.S/.elf` — FP16 `.8H` 基础四则运算。
- `examples/call_chain.S/.elf` — BL/BLR/RET 循环调用链，并附带未预热目标的 BLR cold-miss / warm-hit pair；静态测试检查至少三处 BLR。
- `scripts/build_stage1d_samples.sh` — 构建上述 AArch64 静态 ELF。
- `scripts/verify_stage1d_samples.sh` — 静态检查 ELF64/AArch64、NEON/FP16 opcode、STn 编码和 BLR cold/warm 样本数量。
- `README.md`、`docs/BUILD_ANDROID.md`、`docs/LIMITATIONS.md`、`docs/PORTING_PLAN.md`、`docs/STAGE1D_CALLS_SIMD.md` — 更新功能和边界。

## 保留但本轮未实现的要求

宿主 mprotect+SIGSEGV 硬件 SMC 本轮未实现。现有 `GuestMemory` 基于 `Vec<u8>`，不能安全地对任意子页进行宿主 mprotect；本轮保留原 4 KiB 软件 SMC，并在 `docs/STAGE1D_CALLS_SIMD.md` 描述安全实现所需的内存重构与信号处理条件。

## JitaraVM / DiskDepot incremental product pass

- Kept the Stage1D Kotlin/Rust project and existing JNI package namespace; updated the app display name and Gradle root project name to JitaraVM.
- Refreshed the main screen with a dark restrained palette, rounded cards, and pill-shaped controls.
- Replaced the generic image-library wording with the internal feature name **DiskDepot**.
- Added external-reference and managed-local import modes.
- Added `DiskDepotRepository`: app-private staging import, streamed copy, SHA-256, file-size verification, fsync, manifest, and same-filesystem directory commit.
- Added startup recovery from committed manifests and path-constrained deletion of managed copies.
- Extended image metadata with storage mode, managed path, SHA-256 and validation state; old Stage1D records default to external mode.
- Expanded recognized image extensions for cataloguing. Only RAW-like IMG/RAW/BIN and QCOW2 currently have native header checks; other formats are not yet mountable.
- Windows boot remains unavailable because the full software MMU, guest EL1/interrupts, UEFI/ACPI, and device platform are not implemented.
