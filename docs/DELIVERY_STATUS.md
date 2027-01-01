# JitaraVM Dev 0.9.9 — Delivery Status

Dev 0.9.9 connects DiskDepot's Kotlin block-device implementation to the actual default GuestMachine NVMe controller through a JNI `VirtualBlockDevice` adapter. The adapter maps positioned `readAt` / `writeAt` / `flush` calls into Rust's sector interface while retaining a Java global reference. The Android diagnostic now opens the same format-independent DiskDepot block-device interface (the COW overlay cards also expose this probe using the base + JournalOverlay view) and runs a native machine-level probe that enumerates NVMe + VirtIO-Net and verifies that an NVMe READ LBA0 reaches Guest RAM through PRP DMA with bytes identical to the DiskDepot source.

The default hardware profile remains **NVMe system disk + modern VirtIO-Net PCI + GPU disabled/deferred**. VirtIO-Net still uses an offline backend and reports link-down; no NAT, DHCP, DNS or Internet access is implemented.

This is not a Windows-bootable VM. Guest CPU remains a bounded interpreter; the Stage1D Native JIT is not retargeted; no runnable EDK2/UEFI Boot Services, Windows boot hand-off or Windows driver stack is present.

See `docs/VALIDATION_REPORT_V0.9.9.md` for executed checks and known validation limits. Kotlin/JVM storage tests passed 37/37 and the DiskDepot Kotlin stub type-check passed; the 252 Rust test declarations remain unexecuted because Cargo/Rust are not installed, and Android APK/device execution remains unverified.
