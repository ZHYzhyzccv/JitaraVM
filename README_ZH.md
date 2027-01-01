# JitaraVM（中文项目说明）

JitaraVM 是一个面向普通 Android ARM64 设备的全系统软件虚拟机研究项目。长期目标是在不要求 Root、不使用 KVM、Android Hypervisor 或 QEMU TCG 的前提下，在手机本地运行 Windows 10 ARM64 和 Windows 11 ARM64。

项目计划采用自研 ARM64→ARM64 原生机器码动态二进制翻译（DBT/JIT）、软件管理的 Guest 特权状态与内存、UEFI/ACPI 固件以及虚拟设备模型。这里的“原生 JIT”指受支持的 Guest AArch64 指令会被翻译为 Host AArch64 机器码；Guest EL1、页表和虚拟设备仍然需要在 Android App 进程中由软件实现。

> **当前状态：Pre-alpha。当前源码尚不能启动 Windows 10/11 ARM64。** 现有代码是从 Stage1D 增量演进的指令子集和 Android 管理界面，不是可用的完整 Windows 虚拟机。

## 官方 Logo

芯片与环形轨道图案为项目正式 Logo，使用用户提供的原始设计裁切制成。Android 启动器图标、应用首页品牌区和 `assets/brand/` 群头像均使用同一图案。后续只允许等比例缩放，不应重新绘制或改变配色。

## 当前源码中已有的内容

- 灰白简洁 Android 界面、椭圆按钮、圆角卡片和用户提供的正式 JitaraVM 芯片环形 Logo。
- Stage1D Kotlin/Rust JNI 结构和 AArch64 JIT 内存权限探测入口。
- 有限的 A64 指令解码/Native lowering、部分 AdvSIMD/FP 指令、BL/BLR/RET 调用链测试与 ELF 样本运行器。
- 软件 SMC 页失效测试；尚未实现基于 Host 页保护和 SIGSEGV 的完整处理。
- **DiskDepot**：外部 SAF 镜像引用、复制到 App 私有目录、SHA-256、Manifest 恢复、重复检测、完整性校验、可取消导入和备份导出。
- 对 QCOW1/QCOW2、VHDX、VMDK、QED、VDI 的部分文件头签名探测，以及 VHD footer、DMG UDIF trailer 的有限尾部探测。
- 4 KiB、16 KiB、64 KiB 软件页映射测试辅助结构；这不是完整 ARMv8 页表遍历器。
- RAW 普通文件的原生定位 I/O 块后端：复制文件描述符、512/4096 字节扇区几何、范围与对齐检查、`pread`/`pwrite`、显式 `fdatasync`；通过 JNI 句柄接口向 Kotlin DiskDepot 提供只读 RAW 访问。
- Dev 0.9.3 新增传输无关的软件 NVMe 控制器模型，连接 Rust `BlockDevice`；支持 Admin SQ/CQ、一个 I/O 队列对、Identify、队列创建/删除、PRP DMA、READ/WRITE/FLUSH、FUA、关机状态与 vector-zero interrupt sink hook，并提供隔离 Guest RAM 上的 RAW LBA 0 端到端只读诊断。
- Dev 0.9.4 新增软件 PCI Type-0 配置函数与 64-bit BAR0 包装层。
- Dev 0.9.5 新增固定 GuestRam、单总线 ECAM 路由和 GuestSystemBus：PCI 配置访问通过 ECAM，BAR0 MMIO 通过 Guest 物理地址路由，NVMe PRP DMA 与 GuestSystemBus 共用同一 GuestRam；诊断路径为 ECAM → PCI 配置 → BAR0 → NVMe 队列 → PRP → 共享 Guest RAM → Native RAW。
- **默认虚拟硬件配置：NVMe 系统盘 + 现代 VirtIO-Net PCI 网络设备 + GPU 暂缓。** VirtIO-Net 暴露在 PCI 00:02.0（1AF4:1041），具备现代 PCI Vendor Capability、VERSION_1 特性协商、RX/TX split virtqueue 和 Guest DMA 范围检查。默认网络后端目前为 Offline（链路关闭），尚无 Android NAT/Internet 转发，也未集成 Windows Guest VirtIO 驱动安装。
- PRP DMA 拒绝数据片段重叠/别名，且只能访问 Guest RAM，不能访问 ECAM 或 BAR MMIO 空洞。
- Kotlin `Qcow2BlockReader`：可读取限定子集的 QCOW2 v2/v3 标准 L1/L2 映射、未分配簇和支持的 Zero Cluster；不支持加密、压缩簇、Backing File、外部数据文件、Extended L2 或快照选择。
- `DiskIoBenchmark`：对本地 RAW/IMG/BIN 和支持子集的 QCOW2 执行顺序/随机读取诊断；结果可能受到系统缓存影响，不代表 Guest NVMe 或 Windows 性能。
- `examples/disk_reader_demo.qcow2`：64 KiB 虚拟容量的非启动型 QCOW2 诊断样本，可导入 DiskDepot 并执行“QCOW2 结构 / 数据读取检查”，它不是 Windows 系统盘。
- 实验性 `JournalOverlay`：基于基础镜像 SHA-256 的应用层追加式 COW 日志，支持校验、尾部事务恢复和独占文件锁；不是 QCOW2 格式。Dev 0.9.9 已通过 JNI `VirtualBlockDevice` 适配器将其作为可写 Rust `BlockDevice` 挂到 Guest NVMe；应用界面的 COW 卡片也提供 Guest NVMe 自测入口。
- 统一 Kotlin `VirtualBlockDevice` 接口：RAW、QCOW2 只读基础镜像和 JournalOverlay 写入视图提供统一的容量、逻辑扇区、读写能力及 Flush 语义。
- JournalOverlay 使用 Extent 索引，支持覆盖写入的左右区间拆分和恢复，并将连续覆盖数据合并读取，减少逐扇区索引与 I/O 开销。
- QCOW2 元数据缓存改为 L1 小表缓存 + 16 MiB 字节预算的 L2 LRU。
- DiskDepot 增加统一块设备接口检查（首尾扇区）和 COW 虚拟视图读性能诊断。性能结果只代表 Kotlin 本地适配器路径。
- Dev 0.9.2 新增 Rust `DeviceRegistry` 和 JNI RAW 块设备句柄 ABI：复制文件描述符、句柄生命周期管理、每设备 I/O 串行化、1 MiB 有界传输、读写/flush/close 与线程局部错误信息。
- 新增 Kotlin `NativeRawBlockDevice`，通过 JNI 调用 Rust `pread` 后端；DiskDepot 管理的 RAW/IMG/BIN 基础镜像以只读方式打开，支持任意字节区间读取和 1 MiB 分块。
- MainActivity 提供“Native RAW / JNI 后端检查”和默认硬件全链路自测。Dev 0.9.9 的全链路自测使用实际 GuestMachine，枚举 NVMe + VirtIO-Net，创建 NVMe 队列并通过 PRP DMA 读取 DiskDepot LBA 0；COW 卡片也能使用基础镜像 + JournalOverlay 虚拟视图运行同一自测。

## Dev 0.9.9：DiskDepot → JNI → Guest NVMe + 默认 VirtIO-Net

- 新增 `JniVirtualBlockDevice`，将 Kotlin `VirtualBlockDevice` 的容量、扇区几何、只读/可写状态、`readAt`、`writeAt` 与 `flush` 映射到 Rust `BlockDevice`。
- RAW/IMG/BIN、限定子集 QCOW2 和 `JournalOverlay` 统一走 `GuestMachine` 的默认 NVMe 控制器；JournalOverlay 必须通过对应的 overlay path 打开。
- 新增默认硬件全链路自测：枚举 PCI NVMe 00:01.0 和 VirtIO-Net 00:02.0，建立 NVMe Admin/I/O Queue，执行 READ LBA 0，通过 PRP DMA 写入同一 Guest RAM 并与 DiskDepot 后端逐字节比对，再检查 GIC completion。
- COW 写入层卡片增加 Guest NVMe 自测入口，使用基础镜像 + JournalOverlay 虚拟视图，而不直接修改基础镜像。
- 默认 VirtIO-Net 仍使用 Offline 后端，链路默认关闭；尚无 Android NAT/DHCP/DNS/Internet 转发，也未包含 Windows VirtIO 驱动。GPU 继续 Disabled。
- 此路径是实际设备模型/存储数据路径自测，不代表 Guest Windows 引导、Windows 驱动加载或桌面可用。

## 尚未实现

- 尚无完整 Windows 可用的 NVMe/PCIe 平台：Dev 0.9.6 起，受限 GuestMachine CPU 的取指与访存已通过 Stage-1 MMU 和 GuestSystemBus；Dev 0.9.7 起默认 PCI 还枚举现代 VirtIO-Net；Dev 0.9.9 起 RAW/IMG/BIN、受限只读 QCOW2 和 JournalOverlay 虚拟视图可通过 JNI `VirtualBlockDevice` 接入默认 Guest NVMe 诊断路径。但当前只验证 LBA0 READ/PRP DMA 的端到端探测，不代表完整 Windows 驱动兼容或 Windows 启动；CPU 仍是有限指令集解释执行子集，Stage1D Native JIT 还未接入 GuestMachine。

- 完整 A64 指令覆盖和生产级优化/Tiered JIT。
- 完整 ARMv8 Guest EL1、系统寄存器副作用、同步异常、IRQ/FIQ 和多核一致性。
- 完整 Stage-1 Software MMU、Guest TLB、ASID 和跨核 TLB shootdown。
- Host 页保护 + SIGSEGV 的完整 SMC。
- 可运行的 EDK2/EFI Boot Services、Windows 启动交接、完整 PCIe 传输与 DMA、xHCI、GOP/显示和音频设备。当前已有 ACPI/ECAM/Guest RAM/NVMe 与有限 VirtIO-Net 设备模型；VirtIO-Net 默认后端仍离线，没有 Android NAT/网络连接。
- QCOW2/VHD/VHDX/VDI/VMDK/QED 等完整磁盘解析器与读写块后端。RAW 定位 I/O 和 Kotlin RAW/QCOW2/JournalOverlay 适配器已通过 JNI 接入 Guest NVMe 的块设备后端；VHD/VHDX/VDI/VMDK/QED 仍无解析器。
- Windows Boot Manager、Windows 内核启动和可用 Windows 桌面。

## DiskDepot（内部功能）

DiskDepot 是 JitaraVM 内部的本地虚拟磁盘托管功能，不是独立软件名称。它可以将 SAF 选中的镜像复制到应用私有目录，在复制时计算 SHA-256、写入 Manifest，并支持校验、恢复索引及导出备份。外部引用模式保留 SAF URI，不复制原文件。

将远程 Provider 或低效文档提供器中的文件复制到本地，可能减少运行时访问开销；但对已经通过高效原生文件描述符访问的同一块本地 UFS 文件，不保证存在固定速度提升。App 卸载或清除数据会移除私有目录中的镜像，重要文件应先导出。

## 磁盘格式兼容目标

当前实际 Guest-byte 读取仅限上文所述 QCOW2 受限子集和 RAW 普通文件；VHD/VHDX/VDI/VMDK/QED 等仍是目录/签名识别，没有实际解析器。


长期目标是广泛兼容 QEMU 文档中列出的虚拟磁盘格式和块设备特性，但 JitaraVM 不把 QEMU 当作运行时依赖。Dev 0.9.2 增加 RAW/JNI 原生后端；Dev 0.9.3 将该后端连接到隔离内存上的软件 NVMe 模型诊断。RAW/QCOW2 适配器和 Jitara JournalOverlay 仍有各自限制；其余大多数格式仍只有目录/签名识别，**不等于拥有完整解析器或可写后端**。当前 QCOW2 不支持 Backing File 链、外部数据文件、压缩簇、加密、Extended L2 或快照选择。

实验性 `JournalOverlay` 是 Jitara 私有追加式 COW 日志，不是标准 QCOW2 写入器；Dev 0.9.9 已支持将其 `VirtualBlockDevice` 视图经 JNI 附加到 Guest NVMe，实际读写仍受当前单队列 NVMe 子集约束。具体能力边界见 [`docs/DISK_FORMAT_MATRIX.md`](docs/DISK_FORMAT_MATRIX.md)、[`docs/QCOW2_READ_ONLY.md`](docs/QCOW2_READ_ONLY.md) 和 [`docs/JOURNAL_OVERLAY.md`](docs/JOURNAL_OVERLAY.md)。

## Dev 0.9.5 Guest PCI / RAM / NVMe DMA

- `native/src/guest_memory.rs` 增加固定尺寸 `GuestRam`，实现 NVMe `GuestPhysicalMemory` 接口，并检查 Guest Physical Address 溢出和完整范围。
- `native/src/guest_bus.rs` 增加单 PCI bus 的 ECAM 地址路由、BDF 解码、缺席设备 all-ones 返回，以及统一 GuestSystemBus RAM/ECAM/BAR0 路由。
- GuestSystemBus 与 NVMe Controller 共用同一个 `Arc<GuestRam>`；NVMe PRP 只能映射到 RAM，不能映射 ECAM/BAR MMIO 空洞。
- App 端到端诊断现通过 ECAM 枚举 NVMe、配置 BAR0、启用 MSE/BME，再经 BAR0 编程队列，读取 RAW LBA 0 到共享 GuestRam 并逐字节比较。
- 本机映射固定为 2 MiB Guest RAM、1 MiB ECAM（bus 0）、8 KiB 固定 BAR0。没有通用 PCI resource allocator、桥接层、PCIe transport、IOMMU、Guest CPU/完整 ARM64 MMU 接入或 MSI/MSI-X/GIC。
- Rust 子系统源码包含 66 项 NVMe/PCI/GuestRAM/GuestBus 测试（47+5+4+10）；当前环境无 Rust/Cargo，因此没有执行这些 Rust 测试。详见 [`docs/GUEST_PCI_MEMORY.md`](docs/GUEST_PCI_MEMORY.md)。

## Dev 0.9.3 软件 NVMe 控制器模型

- `native/src/nvme.rs` 新增传输无关的 NVMe 控制器核心，直接使用 Rust `BlockDevice` trait。
- 当前支持 MMIO 寄存器模型、Admin SQ/CQ、一个 I/O SQ/CQ 队列对、Identify Controller/Namespace/Active Namespace List、有限 Get Log Page、有限 Set/Get Features、I/O 队列创建/删除、READ/WRITE/FLUSH、Completion Phase、CQ 满时背压、正常/突然关机状态。
- 支持 PRP1、PRP2 和单个 PRP List 页面；传输前校验全部 DMA 区段；拒绝 SGL、Fused Command 和未实现字段；单次数据传输上限 1 MiB。
- READ/WRITE 的已实现字段子集接受 LR/FUA；READ 的 DSM hints 被接受但不执行；FUA 在完成前触发后端 Flush。Identify Controller 报告 VWC=0，因此 Volatile Write Cache 的 Set/Get Feature 均拒绝。
- 当前没有 NVMe transport binding，因此 Create I/O CQ 的 IV 必须为 0；只有注册了 vector-zero sink 才允许启用 I/O CQ 中断，App 自测使用轮询模式。
- Number of Queues 必须在创建 I/O 队列前设置；队列创建后再次设置返回 Command Sequence Error。当前只分配一个 I/O SQ/CQ 队列对。
- MainActivity 的“PCI / RAM / NVMe 全链路自测”会以只读方式打开 DiskDepot 管理的 RAW/IMG/BIN 镜像，通过 Guest ECAM 配置单个 NVMe Function、启用 BAR0/MSE/BME，并经 BAR0 建立队列；NVMe PRP DMA 与 GuestSystemBus 使用同一 2 MiB `GuestRam`，READ LBA 0 后通过总线读回并与 RAW 后端逐字节比对。不会修改原镜像。
- Dev 0.9.5 已有单 PCI bus 的 ECAM 和 GuestSystemBus 软件地址路由，但仍不是完整 PCIe transport，也没有 Guest CPU 将访存/异常路由到该总线、完整 ARM64 Stage-1 页表/IOMMU、GIC/MSI-X 或 Windows 驱动枚举。NVMe 仍为有限子集：单 endpoint、单 namespace、单 I/O queue pair、PRP 单列表页，不支持 SGL 或完整 NVMe 规范。
- NVMe/PCI/GuestRam/GuestBus 子系统源码包含 66 个 Rust 单元测试（47+5+4+10），整个 native crate 共 152 个 `#[test]`；当前环境缺少 Rust/Cargo，均未执行。详见 [`docs/NVME_CONTROLLER_MODEL.md`](docs/NVME_CONTROLLER_MODEL.md) 和 [`docs/GUEST_PCI_MEMORY.md`](docs/GUEST_PCI_MEMORY.md)。

## 主机侧验证

请从项目根目录分别执行以下检查：

```bash
./tools/qcow2-tests/run.sh
./tools/android-stubs/compile_diskdepot.sh
./scripts/verify_stage1d_samples.sh
python3 ./tools/verify_native_block_abi.py
python3 ./tools/verify_nvme_software_wiring.py
python3 ./tools/verify_guest_platform_wiring.py
python3 ./tools/verify_virtio_net.py
python3 ./tools/verify_default_hardware_profile.py
```

这些检查分别覆盖 JVM 存储测试、最小 Android API stubs 下的 Kotlin 类型检查、JNI/PCI-NVMe/VirtIO-Net/默认虚拟硬件配置的源码连线静态检查，以及随包 AArch64 ELF 静态检查。它们不会构建 APK、编译 Rust、执行 AArch64 机器码、模拟真实 PCIe 总线或启动 Windows。

## NVMe 规范参考

NVM Express 官方规范页面列出的当前版本包括 Base Specification 2.4、NVM Command Set 1.3 和 NVMe over PCIe Transport 1.4。JitaraVM 只实现有明确范围的子集，不宣称完整符合规范。参见：[Base Specification](https://nvmexpress.org/specification/nvm-express-base-specification/)、[NVM Command Set](https://nvmexpress.org/specification/nvm-command-set-specification/)、[NVMe over PCIe Transport](https://nvmexpress.org/specification/nvme-over-pcie-transport-specification/)。

## 构建

请先阅读 [`docs/BUILD_ANDROID.md`](docs/BUILD_ANDROID.md)。构建需要 JDK 17、Android SDK/NDK、Gradle 8.13、Rust stable 和 `cargo-ndk`。工程目前仅配置 `arm64-v8a`。生成 AArch64 机器码的执行测试必须在 ARM64 Android 真机上完成。

```bash
./scripts/build_native.sh
./gradlew assembleDebug
```

仓库内的 `gradlew` 是委托脚本，没有包含官方 Gradle Wrapper JAR，因此需要本机安装 Gradle 8.13。

## Guest PCI / 内存接入文档

- [`docs/GUEST_PCI_MEMORY.md`](docs/GUEST_PCI_MEMORY.md)：ECAM、GuestRam、GuestSystemBus 和 NVMe PRP DMA 的共享内存路径。
- [`docs/VALIDATION_REPORT_V0.9.7.md`](docs/VALIDATION_REPORT_V0.9.7.md)：Dev 0.9.7 本轮实际执行检查、测试结果和未执行项目。
- [`docs/VIRTIO_NET.md`](docs/VIRTIO_NET.md)：默认 VirtIO-Net 设备、队列模型、ACPI 中断路由和离线网络后端限制。

## 开源与贡献

在选择项目许可证之前，请先审阅所有实际包含的源文件和第三方依赖。本仓库当前不附带项目级 `LICENSE`，因此暂时不要把它描述为已经授予公众特定开源使用权。未来如复用 Henge、WindowsiOS 或其他项目的源码，必须逐文件核对许可证、版权声明及对应源码义务。

欢迎提交可复现的 AArch64 指令测试、Android 设备兼容性报告、磁盘格式测试样本和性能数据。请勿把文件头签名探测描述为完整磁盘解析器，也不要把 JIT 权限探针或 ELF 测试描述为 Windows 启动成功。

## Dev 0.9.2 Native RAW/JNI 连接

- Rust 侧新增 `DeviceRegistry`，用正数句柄管理复制后的 RAW 文件描述符，并为每个设备串行化 I/O 和关闭。
- JNI 新增 open/read/write/flush/close/error 六项方法；单次传输限制为 1 MiB，写入时先检查 Java 数组长度，再复制到 Rust 内存，避免超大请求导致无界临时分配。
- Kotlin 新增 `NativeRawBlockDevice`，把任意字节读取拆分为 512-byte 扇区请求；DiskDepot 管理的 RAW/IMG/BIN 基础镜像以只读方式打开。
- MainActivity 提供“Native RAW / JNI 后端检查”和默认硬件全链路自测。Dev 0.9.9 的全链路自测使用实际 GuestMachine，枚举 NVMe + VirtIO-Net，创建 NVMe 队列并通过 PRP DMA 读取 DiskDepot LBA 0；COW 卡片也能使用基础镜像 + JournalOverlay 虚拟视图运行同一自测。
- Dev 0.9.2 的 37 项 JVM 存储/适配器测试通过；Dev 0.9.3 重新运行 37 项 JVM 测试、DiskDepot Kotlin stub 类型检查、Native ABI 静态一致性检查和三项 AArch64 ELF 静态检查均通过。Rust/Cargo、Android APK 与真机运行未验证。

## 本轮 RAW 块后端

`native/src/block_device.rs` 提供普通 RAW 文件的定位读写基础。构造时复制调用方文件描述符，不改变共享文件偏移；只接受普通文件和 512/4096 字节逻辑扇区；读写按扇区对齐并进行容量边界检查；写入与持久化同步分开。App 的“RAW 块层只读探测”只读取首扇区与几何信息，不会修改镜像，也不表示 Windows 已经能够启动。

## Dev 0.9.5 验证报告

请阅读 [`docs/VALIDATION_REPORT_V0.9.5.md`](docs/VALIDATION_REPORT_V0.9.5.md)。本轮实际执行：Guest PCI/RAM/NVMe 源码连线静态检查 18/18、Native ABI 静态一致性 7 项、AArch64 ELF 静态检查 3/3、Android XML 解析 4/4、应用版本/Logo 资源一致性 5/5 通过。QCOW2 JVM 测试脚本在 120 秒与 300 秒执行窗口均超时；DiskDepot Kotlin stub 类型检查在 180 秒执行窗口超时，因此本轮不将它们计为通过。Rust 全 crate 有 152 个测试、PCI/RAM/NVMe 子系统有 66 个测试，但当前环境缺少 Rust/Cargo，全部尚未执行；APK 构建与 Android 真机测试也未执行。


## Dev 0.9.6：Guest CPU / Stage-1 MMU / Exception / GIC Timer / ACPI 平台集成

Dev 0.9.6 在 Dev 0.9.5 基线上增加一个单 vCPU 的软件机器执行路径：

- Guest CPU 取指先经 `Arm64Stage1Mmu` 做 Stage-1 地址转换，再由 `GuestSystemBus` 读取物理指令；数据读写同样经 MMU 分段翻译和物理总线路由。跨 4 KiB 页的标量访问分别翻译每一页；跨页写入会先完成全部地址翻译，再提交数据。
- Stage-1 MMU 支持 4 KiB 页表遍历、L1/L2 block 与 L3 page 描述符、ASID/TLB、AP/AF/PXN/UXN/PAN/WXN、EPD 翻译故障；MAIR Device 映射不可执行，并拒绝当前未实现的大端/TBI/HA/HD/LPA2 配置。
- 异常引擎区分 EL0/EL1、SP_EL0/SP_EL1、同步异常/IRQ/FIQ/SError，保存 ELR/SPSR/ESR/FAR 并支持 ERET。
- 单核 GICv3 PPI/SPI 与 Generic Timer PPI 接入 Guest CPU；中断处理程序通过 ICC_IAR1_EL1 和 ICC_EOIR1_EL1 确认/结束中断。NVMe 目前通过内部 SPI sink 接入此单核模型，并非 PCI MSI-X/ITS。
- PSCI 单 PE 子集由机器运行时处理，FADT 根据实际配置声明 SMC 或 HVC conduit。
- DSDT 增加 `PNP0A08` PCIe Root Bridge、`_CBA` ECAM 基址和 `_CRS` Bus/MMIO 资源，资源范围匹配软件 GuestSystemBus；同时生成 EFI_MEMORY_DESCRIPTOR 数据和 ACPI 2.0 Configuration Table 项。

**严格边界：** 这不是完整 Windows 启动平台。CPU 路径是有限指令集解释器 bring-up，原 Stage1D Native JIT runner 尚未接入该 GuestMachine；MMU 只支持受限 4 KiB Stage-1 配置；GIC 是单核子集；ACPI 已生成但没有 EDK2 固件、EFI_SYSTEM_TABLE、Boot Services、GOP/Block I/O 协议和 Windows Boot Manager hand-off。当前仍不能启动完整 Windows 10/11 ARM64。

验证详情见 [`docs/GUEST_PLATFORM_INTEGRATION.md`](docs/GUEST_PLATFORM_INTEGRATION.md) 和 [`docs/VALIDATION_REPORT_V0.9.6.md`](docs/VALIDATION_REPORT_V0.9.6.md)。


## Dev 0.9.7：默认 NVMe + VirtIO-Net 虚拟硬件配置

- `MachineConfig::default()` 正式固定为 NVMe 系统盘、现代 VirtIO-Net PCI 网络设备、GPU 禁用（待核心虚拟机完成后再开发 GPU）。
- 新增有限现代 VirtIO-Net PCI Function：设备位于 bus 0 / device 2 / function 0，PCI ID 为 `1AF4:1041`，提供 common/notify/ISR/device capability、`VIRTIO_F_VERSION_1`、MAC/STATUS、RX 队列 0 和 TX 队列 1、split virtqueue、描述符链与 Guest DMA 范围校验。
- VirtIO PCI INTx 使用 GIC level-sensitive SPI，读取 ISR 后撤销中断线；ACPI DSDT `_CRS` 增加 VirtIO BAR0，`_PRT` 把 NVMe/ VirtIO 的 INTA 路由到对应 GSI。
- **重要限制：** 默认 VirtIO-Net 后端仍是 `OfflineVirtioNetBackend`，报告 link-down；还没有 Android user-mode NAT、DHCP/DNS、socket bridge、真实联网或 Windows Guest VirtIO 驱动安装。当前实现的是虚拟网卡设备模型，不是已经可用的网络连接。
- GPU 暂不实现，默认 `GraphicsControllerModel::Disabled`。
- 本轮已执行：QCOW2/DiskDepot/COW/Native RAW Kotlin/JVM 测试 37/37；DiskDepot Kotlin stub 类型检查；Rust 词法括号检查 23/23；Guest 平台连线静态检查 17/17；Guest PCI/RAM/NVMe 连线静态检查 18/18；Native JNI ABI 静态检查 7/7；VirtIO-Net 连线静态检查 16/16；AArch64 ELF 静态检查 3/3。Rust/Cargo 编译和单元测试、Android Gradle APK 构建、Android 真机及 Windows 驱动测试未执行。
- 当前仍不能启动完整 Windows 10/11 ARM64；GuestMachine CPU 仍是有限解释执行子集，原 Stage1D Native JIT 尚未接入该机器上下文。


## Dev 0.9.8：默认虚拟硬件配置确认

- **系统盘控制器默认 NVMe**：GuestMachine 默认建立有限的 PCI NVMe endpoint；这定义设备模型选择，不代表当前已能从任意 DiskDepot 格式启动 Windows。
- **网络控制器默认现代 VirtIO-Net PCI**：固定 PCI 00:02.0，设备 ID `1AF4:1041`，含 bounded split RX/TX virtqueues、Guest DMA 检查和 level-held INTx 模型。
- **GPU 明确暂缓**：`GraphicsControllerModel::Disabled`；核心 CPU/MMU/固件/设备路径完成后再开发 GPU。
- **网络真实状态**：默认 `OfflineVirtioNetBackend` 为 link-down，不提供 Android NAT、DHCP、DNS、socket bridge 或 Internet；Windows ARM64 Guest 驱动包也未集成。VirtIO-Net 是默认设备模型，不代表已经能联网。
- 修复 `GuestMachine` 构造器漏掉 VirtIO 类型导入的问题，并扩展静态检查以防回归。
- 本版本测试及未执行项见 [`docs/VALIDATION_REPORT_V0.9.8.md`](docs/VALIDATION_REPORT_V0.9.8.md)。
