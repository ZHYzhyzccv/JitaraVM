# Android Studio 编译与自测说明（Stage 1D）

## 1. 当前工程状态

这是原 DroidWinARM64 Stage1C 工程上的增量版本，ABI 为 `arm64-v8a`。本轮扩展了 AdvSIMD native lowering 白名单、BL/BLR/RET 动态调用/返回链和 ELF 样本。4 KiB 软件 SMC 自测保留，但宿主 `mprotect + SIGSEGV` 硬件写保护尚未实现。

**当前仍不是 Windows 模拟器成品。** 尚未实现完整 guest 软件 MMU、EL1/异常/中断、UEFI/ACPI、NVMe/xHCI/显示等 Windows 启动必需子系统，不能引导 Windows 10/11 ARM64 镜像。

## 2. 工具链

- Android Studio；AGP 8.13.2、Kotlin Android Plugin 2.2.20。
- JDK 17。
- Android SDK Platform 36 / Build Tools 36。
- Android NDK side-by-side。
- Rust stable 1.77 或更新版本。
- cargo-ndk：`cargo install cargo-ndk`。
- Gradle 8.13。
- Clang/LLD（只在需要重建随包 AArch64 ELF 样本时）。

工程只构建 `arm64-v8a`。x86_64 主机可以运行 Rust 参考语义、decoder 与机器码生成单测，但生成的 AArch64 机器码只能在 AArch64 Android 宿主实际执行。

## 3. 环境变量

Linux/macOS：

```bash
export ANDROID_SDK_ROOT="$HOME/Android/Sdk"
export ANDROID_NDK_HOME="$ANDROID_SDK_ROOT/ndk/<实际安装版本>"
export PATH="$HOME/.cargo/bin:$PATH"
```

Windows PowerShell：

```powershell
$env:ANDROID_SDK_ROOT="$env:LOCALAPPDATA\Android\Sdk"
$env:ANDROID_NDK_HOME="$env:ANDROID_SDK_ROOT\ndk\<实际安装版本>"
$env:Path += ";$env:USERPROFILE\.cargo\bin"
```

检查 `java -version`、`rustc --version`、`cargo --version`、`cargo ndk --version`、`gradle --version`。

## 4. 重建 Stage1D ELF 样本

Linux/macOS 或 Windows WSL：

```bash
./scripts/build_stage1d_samples.sh
```

生成：

- `examples/neon_extended_smoke.elf`：DUP/INS/EXT/REV/TRN/ZIP/UZP、ADDV/MAXV/MINV、SMULL/UMULL、LD1 1/2/3/4-register、LD2/LD3/LD4、ST1/ST2/ST3/ST4；所有结果检查通过输出 `E`。
- `examples/fp16_smoke.elf`：FP16 `.8H` FADD/FSUB/FMUL/FDIV；结果通过输出 `H`，需要 host `HWCAP_ASIMDHP`。
- `examples/call_chain.elf`：静态 BL、间接 BLR、RET，12 次循环结果应为 24；最后对一个冷目标连续执行 BLR，第一次 miss、第二次 warm hit；通过输出 `C`。

其他历史样本随包保留：`hello_uart.elf`、`fp_smoke.elf`、`exclusive_smoke.elf`、`atomic_smoke.elf`、`loop_bench.elf`、`smc_smoke.elf`。

Windows 不要求重建样本；直接使用随包 ELF，或用 WSL/自配 AArch64 Clang 运行 `.sh`。

## 5. Kotlin 磁盘存储独立测试

在安装 Kotlin CLI 的开发环境中，可运行纯 JVM 存储测试（不需要 Android SDK）：

```bash
./tools/qcow2-tests/run.sh
```

当前测试覆盖 QCOW2 受限只读映射、RAW/QCOW2 读取基准、COW 写入与恢复、校验和、独占锁、边界及扇区对齐。

另一个脚本使用最小 Android API stubs 做 DiskDepot/QCOW2/Overlay 的 Kotlin 类型检查：

```bash
./tools/android-stubs/compile_diskdepot.sh
```

这两个脚本不是 Android Gradle 构建，也不能替代 Android 设备测试。

## 6. Rust 单元测试

```bash
cd native
cargo test -- --nocapture
cd ..
```

新增/扩展测试覆盖：

- AdvSIMD 实际 ELF 编码 decode：DUP/INS、EXT、REV16/32/64、TRN1/2、ZIP1/2、UZP1/2、ADDV、signed/unsigned MAXV/MINV、SMULL/UMULL、LD1 1/2/3/4-register、LD2/3/4、ST1/2/3/4。
- Native lowering：直接 host opcode 保留、Q bank 处理、LDn/STn helper 地址检查和 native data instruction；FP16 各算术编码直接发射。
- BL/BLR/RET：静态 LinkCell、动态 dispatch-table guest-PC/entry acquire load、miss 回 runner、native BR 机器码；ELF 检查实际含 BL/BLR/RET，且包含至少三条 BLR 以覆盖循环调用和 cold/warm pair。
- FP16 ELF 静态编码验证；真机执行测试只在 `target_arch=aarch64`，运行前检查 HWCAP_ASIMDHP。
- 软件 SMC 页失效/去链化/重译；该测试不验证 SIGSEGV。
- NVMe 控制器模型测试：寄存器、队列、Identify、PRP DMA 预检、READ/WRITE/FLUSH、FUA、队列顺序、shutdown 和 interrupt-sink hook；当前源码包含 44 个 Rust 测试。必须在装有 Rust stable 的环境运行 `cargo test -- --nocapture`，本项目打包环境没有执行这些 Rust 测试。

## 7. 构建 Android Rust/JNI 库

Linux/macOS：

```bash
./scripts/build_native.sh
```

Windows CMD/PowerShell：

```bat
scripts\build_native.bat
```

也可单独执行：

```bash
cd native
cargo ndk -t arm64-v8a -o ../app/src/main/jniLibs build --release
cd ..
```

`.cargo/config.toml` 为 Android AArch64 native ELF 添加 16 KiB max-page-size 链接参数。JIT code cache 按 `sysconf(_SC_PAGESIZE)` 获取的宿主页大小分配；这不表示所有 OEM 4/16 KiB 设备已经验证。

## 8. Gradle APK

1. Android Studio 选择 Open，打开工程根目录。
2. 确认 JDK 17、Android SDK 36 与 NDK 安装。
3. 先执行 Rust native 构建，再执行 Gradle sync。
4. 运行 `./gradlew assembleDebug` 或 Android Studio Build APK。
5. 预期 APK：`app/build/outputs/apk/debug/app-debug.apk`。

随包 `gradlew` / `gradlew.bat` 是委托脚本，不含官方 Gradle wrapper JAR；PATH 中必须安装 Gradle 8.13。

## 9. App 自测步骤

在 ARM64 Android 真机上安装后：

1. 点“AdvSIMD 自测”，预期 PL011 `E`；检查日志含向量排列、归约、widening、LDn/STn 指令与 native TB 数。
2. 点“FP16 AdvSIMD 自测”，有 `HWCAP_ASIMDHP` 时预期 `H`；没有时应明确显示 host capability 不足，不应执行 FP16 opcode。
3. 点“BL/BLR/RET 调用链”，预期 PL011 `C`、x0=24、native indirect dispatch hits > 0。
4. 点“SMC 重译自测”，预期 `S` 与失效页/TB 计数；这只覆盖 software SMC。
5. 点“JIT 性能自测”，对比解释器、native 未链化和 native chained loop。记录本机耗时，不预设倍率。
6. 将只读 RAW/IMG/BIN 测试镜像导入 DiskDepot，点击“PCI / RAM / NVMe 全链路自测”。预期日志包含 Guest ECAM 枚举、PCI 配置/BAR0 初始化、Identify、I/O 队列创建和 NVMe READ LBA 0 → PRP → 与 GuestSystemBus 共用的 GuestRam 的逐字节比对结果。该测试不会修改原镜像；它仍不表示 Guest CPU、完整 ARM64 Stage-1 MMU、IOMMU、PCIe 传输、GIC/MSI-X 或 Windows 驱动已经接通。

## 10. 排错与限制

- `HWCAP_ASIMDHP` 缺失：FP16 自测应拒绝运行；其他 AdvSIMD 测试不依赖 FP16。
- `mmap`/`mprotect(RW→RX)` 失败：检查 Android ROM、SELinux、OEM JIT policy。
- `DC CVAU`/`IC IVAU` 限制：检查系统内核/设备 cache-maintenance EL0 兼容策略。
- AdvSIMD decode/lowering error：当前白名单之外的指令会明确拒绝，不要删除错误检查强制执行。
- BLR/RET hit 为 0：检查 native dispatch table 插入、目标 TB 是否翻译以及 direct-mapped slot 冲突。
- SMC 样本失败：检查所有 guest write 是否经过 GuestMemory/checked helper；目前没有宿主 SIGSEGV 保护。
- 目前没有真实 Windows 启动画面：这是预期限制，不是镜像文件格式问题；软件 MMU、EL1/异常/GIC、UEFI/ACPI 和 Windows 设备尚未完成。

## 11. 本轮验证声明

当前工作容器实际运行了 `scripts/build_stage1d_samples.sh`，并使用 `file`、`readelf -h`、`llvm-objdump -d` 对 ELF64/AArch64 头和机器指令进行静态检查。容器没有 Rust/Cargo、Gradle、Android SDK/NDK 和 Android ARM64 真机，因此这里不能声称 `cargo test`、`assembleDebug` 或真机自测通过。
