# JitaraVM DiskDepot（磁盘仓）

DiskDepot 是 JitaraVM 内部的本地虚拟磁盘托管功能，不是独立软件名称。

## Dev 0.8.0 累计实现

- 旧 Stage1D 磁盘记录继续按 `external` 模式读取，兼容原有 SharedPreferences 数据。
- 外部模式保存 SAF URI，不复制源文件。
- DiskDepot 模式将文档流式复制到应用私有 `filesDir/disk_depot`。
- 导入使用 `openAssetFileDescriptor(..., CancellationSignal)`，支持取消信号；每个块边界检查取消状态。
- 复制过程中计算 SHA-256；已知文件大小与实际复制量不一致时中止导入。
- 对未知大小的 SAF Provider，允许流式导入，但持续保留 32 MiB 空间余量，空间不足时安全中止。
- 先写入 `staging/`，同步文件描述符后通过同卷 rename 提交至 `disks/<id>/`。
- Manifest 增加 schema version、storage tier 和时间戳字段。
- 启动时清理超过 24 小时的遗留 staging transaction（近期任务不会被清理）。
- 重启后可由 Manifest 恢复已提交的磁盘条目。
- SHA-256 相同的托管镜像会在 UI 层进行重复检测，避免重复保留副本。
- 托管磁盘卡片提供完整性校验操作，会重新计算整个文件 SHA-256 并与导入 Manifest 比对。
- 新增“导出备份”：由 Android 文档选择器选取目标，导出时重新计算 SHA-256；导出结果与 Manifest 不匹配时不会报告成功。导出失败或取消时，目标 Provider 可能留下部分文件，用户应检查并删除该部分文件。
- 删除托管磁盘时会验证规范化路径必须位于 DiskDepot `disks/` 子目录内；外部源文件不会删除。
- 显示磁盘仓占用量、可用内部存储空间、托管数量和外部引用数量。
- 为托管 RAW/IMG/BIN/QCOW2 创建实验性 Jitara JournalOverlay；写入层绑定基础镜像 SHA-256 和容量，具备校验和、尾部恢复与独占文件锁；存在活动会话锁时拒绝删除写入层。
- 提供 `openManagedReadableDisk` / `openManagedBlockDevice`，可通过 DiskDepot 实际打开 RAW/QCOW2 基础镜像或带 COW 的虚拟视图；UI 提供 LBA 0 读取检查。Dev 0.9.9 通过 `JniVirtualBlockDevice` 将统一 Kotlin 接口接入 GuestMachine 的 NVMe `BlockDevice`。
- 仓库附带 `examples/disk_reader_demo.qcow2`，用于验证导入、QCOW2 解析和 LBA0 读取；它是非启动型测试盘，不包含 Windows。
- 启动时清理超过保留期限的未提交/孤立 Overlay 文件。

## 存储性能模型

- 外部引用模式运行时可能经过 SAF / Document Provider；远程 Provider、虚拟文件或不支持高效随机读取的来源可能带来额外开销。
- DiskDepot 模式复制到 App 私有内部存储，运行时可以直接打开本地文件，不需要每个 I/O 请求都经过原始 Provider。
- 这不保证相对于同一 UFS 上已经使用高效 native file descriptor 的本地文件有固定性能提升。
- 当前没有完整虚拟块设备后端，因此以上描述是存储访问架构与导入/导出能力，不代表 Windows 已能通过这些磁盘格式启动。

## 重要限制

- Dev 0.9.9 已将 RAW/QCOW2/JournalOverlay 的 Kotlin `VirtualBlockDevice` 通过 JNI 接入 Rust Guest NVMe，并提供 Admin/I/O Queue + PRP DMA LBA0 自测。该 NVMe 仍是有限软件模型，不是 Windows 驱动兼容的完整 PCIe/NVMe 平台，也不表示 Windows 可启动。
- DiskDepot 使用 Android App 私有内部存储。应用卸载或清除数据会删除内部文件，因此应先导出重要镜像。
- 外部扩展容量仓尚未实现。
- 轻量文件头检查不等于完整格式验证，更不代表其中已安装 Windows。
- QCOW2 仅支持独立、未加密、未压缩的 v2/v3 标准 L1/L2 只读子集；不支持 backing chain、外部数据文件、Extended L2 和 snapshot selection。
- 其他 VHD/VHDX/VDI/VMDK 等格式仍未实现解析和读写后端。JournalOverlay 不是 QCOW2 writer，也尚无合并/压缩索引机制。

## 下一步

1. 将 SharedPreferences 磁盘索引迁移到带事务的 SQLite 数据库。
2. 增加依赖文件组管理和可靠的导入/导出断点恢复。
3. 已通过 JNI 将 Kotlin RAW/QCOW2/JournalOverlay `VirtualBlockDevice` 桥接到 Rust `BlockDevice`；下一步完善写入/Flush/FUA 端到端测试与故障恢复。
4. 将当前 Native RAW / Guest ECAM / NVMe / 共享 GuestRam 软件诊断接入运行中的 Guest CPU 与完整 ARM64 Guest MMU，并补齐真实 Guest 写入、Flush、屏障和中断语义。
5. 完善 QCOW2 完整特性支持及标准写入器，再逐步扩展其他格式。
6. 实现异步 I/O、元数据缓存、受控预读、写入合并和 Overlay compaction。
7. 为磁盘延迟、吞吐量、启动时间和缓存命中率建立真机基准。
