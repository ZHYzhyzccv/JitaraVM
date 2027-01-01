# 当前限制与风险（Stage 1D）

## 1. 实际运行范围

当前是本地 ARM64 DBT 的指令子集和静态裸 AArch64 ELF 测试器，不是 Windows 模拟器。ARM64 Android 主机才可以执行生成的 host A64 机器码；x86_64 开发主机只能执行参考语义、decoder 与 machine-code generation 测试。IMG/QCOW2 不会因此变成可引导 Windows 的系统盘。

## 2. AdvSIMD native lowering 覆盖

Guest V0–V31 映射到 host Q0–Q31。以下编码族由 native lowering 直接发射到宿主 A64 SIMD；不是解释器包装：

- `DUP`：部分 GPR→vector 和 vector lane DUP 形式；`INS`：部分 GPR lane 和 vector lane 插入形式；`UMOV`：部分 Wd/Xd lane 提取形式。
- `EXT`；`REV16/REV32/REV64`；`TRN1/TRN2`、`ZIP1/ZIP2`、`UZP1/UZP2`。
- `ADDV`、`SMAXV`、`SMINV`、`UMAXV`、`UMINV` 当前 decoder mask 覆盖形式。
- `SMULL/UMULL` 当前 decoder mask 覆盖的 widening arrangement。
- 无 post-index、Q=1 的结构访存：`LD1` 1/2/3/4-register、`LD2`、`LD3`、`LD4`、`ST1`、`ST2`、`ST3`、`ST4`。
- FP16 `.8H` `FADD/FSUB/FMUL/FDIV`。执行前检查 `HWCAP_ASIMDHP`，不支持时拒绝执行。

向量 arithmetic/permutation/reduction/multiply 的已支持指令直接写入 host code cache。结构访存前有窄 helper 做 guest RAM 范围和软件 SMC 检查，之后直接发射宿主结构化 SIMD load/store。

**不等于完整 NEON。** 未覆盖全部 lane/element-size/Q=0 arrangements、LDn/STn post-index/replicate/lane 变体、全部 DUP/INS 形式、`ADDP` 与更广 reduction、可变向量移位、ABS/NEG/MIN/MAX 完整家族、饱和窄化/扩展、浮点转换/舍入/比较、FMLA/FMLS/FMAX/FMIN/FRINT、FPCR/FPSR 异常副作用、TBL 多表及 AES/SHA/PMULL 等 crypto。未知 SIMD encoding 会明确拒绝；ARM64 不会把未降低 AdvSIMD 静默 fallback 给解释器。

## 3. BL/BLR/RET 调用链

- `BL` 写入 guest X30=`PC+4`，使用静态 LinkCell。目标未编译返回 runner；目标编译后 Release publish，生成代码通过 `LDAR` 和 `BR` 直接链接。
- `BLR` 写 X30，再用 guest-PC direct-mapped dispatch table 查目标；命中从 native code 直接 `BR`，miss 回 runner 翻译并发布。
- `RET` 使用 guest X30 走同一 dispatch table；warm return hit 可以直接 BR 到返回 TB。
- 表容量为 4096，direct-mapped 冲突会 miss；没有多级 BTB、预测器和 polymorphic inline cache。
- 单线程、单 guest vCPU。并发 TB 执行、并发目标映射回收和多 vCPU 一致性未实现。

## 4. SMC 状态

当前仅有 4 KiB guest 页粒度的软件 SMC：统一 GuestMemory store/checked vector pointer 路径识别受保护页，结束当前 TB，runner 清除该页覆盖的 TB 和 LinkCell，再重译。

**未实现宿主硬件页写保护。** 没有对 guest RAM 使用 `mprotect(PROT_READ)`，没有 SIGSEGV fault handler，也没有 Android/ART signal-handler chaining。当前 `GuestMemory` 是 `Vec<u8>`；直接 mprotect 一个 Vec 子页可能保护分配器同页内其它对象，不能安全用于硬件 SMC。

安全硬件方案还需独立 mmap guest RAM、页对齐生命周期、宿主页大小映射、异步信号安全预分配失效队列、fault page 临时放行与指令重试、原处理器链式处理、线程/进程生命周期管理以及真机压力测试。因此当前 SMC 自测只能说明软件去链化和重译。

## 5. 其他架构缺口

- A64 访存寻址模式并不完整；register-offset、literal、pair、所有 signed/unprivileged 与 SIMD lane/replicate/post-index 形式不全。
- exclusive/LSE helper 是单 guest vCPU 串行 monitor；没有多核共享内存一致性和 host 并发测试。
- 系统寄存器仅部分白名单；SCTLR/TCR/TTBR/MAIR/SPSR/ELR/VBAR 等尚未完整实现真实硬件副作用。
- guest FPCR/FPSR 与同步异常/IRQ 语义未完整建模。
- 只有静态 ELF64 loader；没有 EFI/Windows loader。软件 MMU、EL1/GIC、UEFI/ACPI、PCIe/NVMe/xHCI/GOP/network/audio、Windows 专属适配均未完成。

## 6. 性能预期

未取得 ARM64 Android 真机基准，不能给出固定提速百分比。短循环中静态 LinkCell 与动态 dispatch warm hit 可以减少 runner 往返；宿主 SIMD 直接发射可减少解释/逐 lane 运算开销。但 dispatch table miss/collision、helper、每 TB 保存/恢复 Q 状态、代码编译和宿主 cache maintenance 都有成本。App 输出当前手机实测毫秒与倍率；不得外推到 Windows 桌面性能。

## 7. Android JIT 权限/内存

- JIT code cache 使用匿名 mmap RW → I/D cache maintenance → mprotect RX，不同时开启 W+X。
- Android ROM/SELinux/OEM policy 可能限制 RW→RX 或 EL0 cache maintenance；需真机检测。
- FP16 机器码只有在 `HWCAP_ASIMDHP` 存在时执行。
- native mapping 长度按 `sysconf(_SC_PAGESIZE)`；工程 ELF linker 16 KiB alignment 配置不代表所有 Android 设备均已验证。
- guest memory host pointer 只在一次 native TB 调用期间使用；当前单线程 runner 满足不扩容约束。

## 8. 验收

本轮 ELF 由 Clang/LLD 生成并静态反汇编检查。执行环境没有 Cargo/Rust、Gradle、Android SDK/NDK 和 ARM64 Android 真机；未完成 `cargo test`、APK build、真机 NEON/FP16/call-chain/SMC 执行。阶段 1 未最终验收，不能启动 Windows。

## 9. JitaraVM UI and DiskDepot incremental update

The Android app display label is JitaraVM while the package namespace remains `com.droidwin.arm64` to preserve JNI exports. The current UI direction is a restrained gray-and-white layout with white cards, pill-shaped controls and the user-supplied official chip-and-orbit logo.

DiskDepot is an internal app feature, not a product rename. It copies SAF document streams into app-private `filesDir/disk_depot`, computes SHA-256, writes a per-disk manifest, and commits the staged directory by rename. Legacy Stage1D image records still decode as external references. A startup scan can re-register managed disks from manifests. Removing a managed entry deletes only its app-private DiskDepot directory after canonical-path validation; removing an external entry only removes its record.

Current format recognition is cataloguing only for QCOW/QCOW2, VHD/VHDX, VDI, VMDK, QED, CLOOP, DMG and HDD. The native validator remains limited to QCOW2 and RAW-like IMG/RAW/BIN header/size checks. No writable backends for the other formats are implemented. The current native VM start method still reports that Windows boot infrastructure is not ready.

DiskDepot currently uses app-private internal storage and SharedPreferences for the first index implementation. The app does not yet include a full export/backup UI, SQLite transactional index, cancellation/recovery UI, deduplication, overlay/snapshot manager, external capacity vault, full block layer or asynchronous storage cache. App uninstall removes app-private files; users must export important images before uninstalling once export UI is available.

## 10. Dev 0.7.0 RAW block backend

A regular-file RAW positioned-I/O backend has been added in `native/src/block_device.rs`. It duplicates a borrowed FD, accepts 512/4096-byte logical sectors, validates aligned capacity/ranges, uses `pread`/`pwrite`, rejects writes on read-only descriptors, and exposes explicit `fdatasync`. The app adds a read-only probe for selected RAW/IMG/BIN images.

This code is not yet connected to a Guest NVMe controller. It does not provide QCOW2 or other container format parsing, async queues, write ordering across concurrent queues, TRIM/discard, write-zeroes, cache, or snapshots. The Rust unit tests are added but were not executed here because Cargo/Rust is unavailable.


## Dev 0.8.0 QCOW2 reader and COW layer

- QCOW2 Kotlin reader is read-only and supports only standalone unencrypted/uncompressed standard L1/L2 images. Backing chains, external data files, extended L2, snapshots and compressed clusters are rejected or unimplemented.
- JournalOverlay is a private append-only application layer, not a standard QCOW2 writer. Dev 0.9.9 passes its `VirtualBlockDevice` view into the Guest NVMe diagnostic through JNI; this does not add journal merge/compaction or prove long-running guest write/flush recovery.
- Overlay full journal scanning can make reopen/verification time grow with overlay size. A checkpoint/index compaction mechanism is future work.
- Storage benchmark reads may be served from OS cache and do not predict Guest NVMe or Windows boot performance.
- No complete Windows ARM64 boot, APK build, or Android device test is claimed.


## 11. Dev 0.9.2 Native RAW/JNI block bridge

- Rust `DeviceRegistry` manages duplicated RAW regular-file descriptors through positive `jlong` handles. Each entry serializes reads, writes, flush and close; failed flush prevents handle invalidation.
- JNI transfers are bounded to 1 MiB. Kotlin `NativeRawBlockDevice` performs aligned 512-byte sector requests and exposes arbitrary byte reads by bounded read-modify-copy slicing. Managed DiskDepot base files are opened read-only.
- The older `NativeRawBlockDevice` API remains regular-file RAW/IMG/BIN-specific. Separately, Dev 0.9.9 adds `JniVirtualBlockDevice` over Kotlin `VirtualBlockDevice`, which can pass QCOW2 and JournalOverlay readers into the Guest NVMe diagnostic.

## 12. Dev 0.9.3 NVMe software-controller model

- A bounded, transport-neutral controller model now implements controller register state, Admin queues, one I/O queue pair, Identify, selected features/log pages, queue creation/deletion, PRP1/PRP2/one PRP list page, READ/WRITE/FLUSH, FUA, queue-full back-pressure and shutdown states.
- The model connects to the Rust `BlockDevice` trait and is exercised by a read-only app diagnostic using isolated 2 MiB `LinearGuestMemory`; it reads RAW LBA 0 through NVMe PRP DMA and compares the test RAM buffer against a direct RAW backend read.
- This is **not** a Guest-attached NVMe device. There is no PCI configuration space or BAR mapping, PCIe transport binding, Guest CPU command submission, real Guest RAM/MMU DMA translation, page pinning, GICv3/MSI-X routing, or Windows storage-driver test.
- Limitations include one namespace, one I/O SQ/CQ pair, contiguous queues, 4 KiB Guest controller page, single PRP list page, 1 MiB transfer cap, no SGL, no metadata/protection/directives, limited log/features, and a vector-zero-only interrupt sink hook. The app self-test uses polling mode.
- The source contains 44 Rust NVMe unit tests, but Cargo/Rust was unavailable and they were not run for this snapshot. No Rust crate compile, APK build, or Android device execution is claimed.


## 13. Dev 0.9.4 PCI NVMe software wrapper

Dev 0.9.4 adds a software Type-0 PCI configuration header and a 64-bit BAR0 adapter around the bounded NVMe controller. It models the NVMe mass-storage class code, BAR sizing, Memory Space Enable and Bus Master Enable. The app diagnostic routes through this wrapper before reaching the NVMe queue model and isolated test RAM.

This is not a Guest PCIe root complex: there is no ECAM or configuration-mechanism address routing, Guest-visible bus enumeration, real BAR resource assignment, PCIe link/reset, MSI/MSI-X, Guest RAM/MMU DMA or GIC delivery. The experimental vendor/device ID is only a development placeholder. PRP validation rejects duplicate/overlapping data segments before transfer. The controller and PCI wrapper source contain 51 Rust unit tests, but Cargo/Rust was unavailable and they were not run.


## 14. Dev 0.9.5 Guest physical bus / ECAM / shared DMA RAM prototype

Dev 0.9.5 adds `GuestRam`, a fixed-size bounded Guest Physical RAM allocation; `GuestPciRootComplex`, a one-bus ECAM router; and `GuestSystemBus`, which routes physical accesses to RAM, ECAM and the fixed NVMe BAR0 aperture. The NVMe controller receives the same `Arc<GuestRam>` used by the physical bus, so its PRP DMA is no longer backed by an unrelated `LinearGuestMemory` buffer. The in-app diagnostic enumerates/configures the endpoint through ECAM, enables MSE/BME, programs BAR0 and performs a read-only NVMe READ LBA 0 through PRP into this shared RAM before comparing it to the RAW backend.

The model is still deliberately bounded: bus 0 only, one endpoint at 00:01.0, fixed 1 MiB ECAM at `0xE000_0000`, fixed 8 KiB BAR0 at `0xF000_0000`, and a 2 MiB RAM allocation in the app diagnostic. There is no general PCI resource allocator/bridge tree, PCIe link/transport, guest CPU routing through `GuestSystemBus`, ARM64 stage-1 page-table walker, IOMMU/DMA remapping, GIC/MSI-X, or Windows driver integration. DMA is Guest-physical-address to the fixed RAM window only. This is a substantial software bus integration step, not a Windows-visible PCIe device.

`guest_memory.rs` adds four Rust tests and `guest_bus.rs` adds ten; along with 47 NVMe and 5 PCI-function tests, 66 tests cover this subsystem in source. They remain unexecuted unless run with Cargo on a machine with the Rust toolchain. See `docs/GUEST_PCI_MEMORY.md` and `docs/VALIDATION_REPORT_V0.9.5.md`.


## 15. Dev 0.9.6 Guest platform integration boundaries

- `GuestMachine` now constructs one fixed GuestRam shared by GuestSystemBus and NVMe PRP DMA, one software PCI root/ECAM/BAR router, a bounded Stage-1 MMU, the interpreter-based Guest CPU path, single-CPU GICv3, Generic Timer, PSCI and generated ACPI tables. The Guest CPU path actually translates fetch/data addresses and routes physical accesses through GuestSystemBus.
- The existing Stage1D Native JIT/ELF runner still uses its legacy execution context; it is not yet retargeted to `GuestMachine`, GuestSystemBus or the ARM64 Stage-1 MMU. The integrated machine CPU is a finite instruction interpreter subset and cannot execute Windows kernel code.
- MMU scope: 4 KiB granule, bounded VA/PA widths, L1/L2 blocks and L3 pages, ASID/TLB, AF/AP/PXN/UXN/table restrictions, PAN/WXN, EPD translation faults, MAIR Device execute-never. TBI, HA/HD, LPA2, big-endian EL0/EL1, 16 KiB/64 KiB Guest granules, hardware dirty/access updates, full shareability/cache-maintenance behavior and the complete ARMv8-A feature matrix are not implemented.
- Exception scope: AArch64 EL0/EL1 only, banked SP_EL0/SP_EL1, ELR/SPSR/ESR/FAR, synchronous aborts, SVC/HVC/SMC/BRK, IRQ/FIQ/SError vector classes and ERET. EL2/EL3, AArch32, debug exceptions, complete SError syndrome, virtual security state and full architectural exception routing remain absent.
- Interrupt scope: single-PE reduced GICv3 distributor/redistributor and ICC Group-1 register subset, PPI/SPI pending/ack/EOI, plus physical/virtual Generic Timer PPIs. No ITS, LPI, MSI/MSI-X PCI transport, multi-redistributor topology, multi-vCPU routing, full priority drop/deactivation semantics or complete GIC conformance. NVMe currently signals an internal SPI sink, not a guest-programmed MSI-X message.
- Firmware scope: RSDP/XSDT/FADT/DSDT/MADT/GTDT/MCFG/PPTT, a DSDT PCIe root bridge description matching the modeled ECAM/BAR0, an ACPI 2.0 configuration-table entry descriptor and EFI_MEMORY_DESCRIPTOR data. This is not an EDK2 firmware binary or a live EFI_SYSTEM_TABLE; EFI Boot/Runtime Services, PEI/DXE, device protocols (GOP/Block I/O/PCI Root Bridge), Secure Boot and Windows Boot Manager hand-off are missing.
- Therefore Dev 0.9.6 is a software bring-up integration milestone, not a Windows 10/11 ARM64 bootable VM. Android APK, Rust tests and ARM64 device execution remain subject to the toolchain/device validation recorded in the current validation report.

## 16. Dev 0.9.7 default hardware profile and VirtIO-Net

- `MachineConfig::default()` selects NVMe for the system disk, modern VirtIO-Net PCI for networking and `GraphicsControllerModel::Disabled` while GPU work is deferred.
- The VirtIO-Net software PCI endpoint is at 00:02.0 (`1AF4:1041`), with a fixed 16 KiB BAR0 at `0xF1000000`, modern vendor capabilities, VERSION_1/MAC/STATUS negotiation, two split queues (RX 0/TX 1), descriptor/ring checks and bounded Guest DMA.
- ACPI DSDT `_CRS` advertises the VirtIO BAR. `_PRT` maps the fixed NVMe and VirtIO INTA pins to the modeled GSI values. VirtIO's GIC SPI is level-held until the guest reads ISR; NVMe retains its current bounded interrupt-sink behavior.
- **Network is not yet connected:** the default `OfflineVirtioNetBackend` reports link-down, drops TX frames and has no RX packets. Android user-mode NAT, DHCP/DNS, host socket forwarding and Windows VirtIO driver installation are future work. Do not describe this as a working Internet connection.
- **GPU remains disabled** by design until the VM core is complete. There is no virtual GPU or Windows GPU driver in this build.
- GuestMachine remains a bounded single-vCPU interpreter bring-up path. The Stage1D Native JIT is not retargeted to the new GuestMachine; no complete EFI firmware/Boot Services or Windows boot flow exists.


## 17. Dev 0.9.8 default virtual hardware profile

- Default system disk controller is the bounded NVMe PCI model. Dev 0.9.9 connects the supported RAW/IMG/BIN, restricted QCOW2 and JournalOverlay views to its diagnostic through JNI, but this does not imply full disk-driver compatibility or Windows bootability.
- Default network device is the bounded modern VirtIO-Net PCI model at 00:02.0 (`1AF4:1041`). Its default `OfflineVirtioNetBackend` reports link-down, drops outbound frames and returns no receive packets. No Android NAT, DHCP, DNS forwarding, host socket bridge, Internet connection or packaged Windows ARM64 VirtIO driver exists.
- GPU is intentionally disabled (`GraphicsControllerModel::Disabled`) and deferred until the core VM implementation is complete.
- `GuestMachine` has a bounded interpreter subset connected to Stage-1 MMU and GuestSystemBus. The Stage1D Native JIT runner has not been retargeted to this machine execution context.
- The virtual hardware profile is a software device-model target, not proof of Windows 10/11 ARM64 compatibility or bootability.


## 18. Dev 0.9.9 DiskDepot-to-Guest-NVMe bridge boundary

- `JniVirtualBlockDevice` now wraps a Kotlin `VirtualBlockDevice` with a JNI global reference and maps `readAt`, `writeAt`, and `flush` into the native sector-based `BlockDevice` interface. Kotlin owns the object lifetime and closes it after a native probe/session is finished.
- The Android default-hardware probe opens the DiskDepot-managed RAW/IMG/BIN/QCOW2 reader (or a base + JournalOverlay view from a COW card) and passes it into `GuestMachine::new`. The native probe enumerates PCI NVMe and VirtIO-Net, creates NVMe Admin and I/O queues, performs an NVMe READ of LBA0 via PRP DMA, and compares the Guest RAM result to the source DiskDepot backend.
- This is currently a bounded diagnostic call. It does not create a persistent running VM session, does not install EDK2, does not load a Windows bootloader and does not imply that Windows can boot from the selected image. A JournalOverlay can be passed through the shared Kotlin interface, and the current MainActivity exposes a Guest NVMe self-test action on each COW overlay card in addition to the base-disk probe.
- The network default remains the VirtIO-Net PCI device with `OfflineVirtioNetBackend`; its link remains down. Android NAT/host socket bridge, DHCP, DNS, TCP/IP forwarding and Windows ARM64 VirtIO driver distribution remain future work.
- GPU remains intentionally disabled/deferred.
