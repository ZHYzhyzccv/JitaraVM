# GitHub repository setup text

## Repository name

`JitaraVM`

## Short description (GitHub repository description field)

Experimental Android ARM64 software VM research: ARM64-to-ARM64 native JIT/DBT, software-managed guest state, NVMe storage, a modern VirtIO-Net device model, and local virtual-disk management. No root, KVM, Android Hypervisor, or QEMU TCG. Pre-alpha; VirtIO-Net backend is link-down/offline and Windows 10/11 ARM64 boot is not implemented yet.

## Chinese short description (optional)

面向 Android ARM64 的全系统软件虚拟机研究：ARM64→ARM64 原生 JIT/DBT、软件管理的 Guest 状态、NVMe 磁盘、现代 VirtIO-Net 设备模型和本地虚拟磁盘管理。无需 Root、KVM、Android Hypervisor 或 QEMU TCG。当前为 Pre-alpha；VirtIO 网络后端仍离线，尚不能启动 Windows 10/11 ARM64。

## Suggested topics

`android` `arm64` `aarch64` `virtual-machine` `dynamic-binary-translation` `jit` `rust` `kotlin` `software-mmu` `windows-arm64`

## Initial repository settings

- Visibility: Public (as requested for an open-source repository).
- Add README: No, this repository already contains a project README.
- Add `.gitignore`: this repository includes one for Android / Gradle / Rust build outputs.
- License: do not select one until a project-wide license has been reviewed and added.

## Accuracy note

Use the description above as written. Do not describe the current snapshot as a working Windows emulator: full Windows boot and the complete guest platform are not implemented.
