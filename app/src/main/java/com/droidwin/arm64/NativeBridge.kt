package com.droidwin.arm64

/** Kotlin ↔ Rust JNI 桥接层。加载失败时由调用方展示错误，不让 App 崩溃。 */
object NativeBridge {
    val isLoaded: Boolean = try {
        System.loadLibrary("droidwin_engine")
        true
    } catch (_: UnsatisfiedLinkError) {
        false
    } catch (_: SecurityException) {
        false
    }

    external fun nativeGetEngineReport(): String
    external fun nativeProbeJit(): String
    external fun nativeRunDbtSelfTest(): String
    external fun nativeRunJitBenchmark(): String
    external fun nativeRunNeonSelfTest(): String
    external fun nativeRunFp16SelfTest(): String
    external fun nativeRunCallChainSelfTest(): String
    external fun nativeRunSmcSelfTest(): String
    external fun nativeValidateImageFd(fd: Int, filename: String): String
    external fun nativeProbeRawDiskFd(fd: Int, sectorSize: Int): String
    external fun nativeProbeNvmeModel(fd: Int, sectorSize: Int): String
    /** Runs the default NVMe + VirtIO-Net machine probe against DiskDepot's Kotlin block backend (RAW/QCOW2/COW). */
    external fun nativeProbeDefaultGuestMachine(disk: VirtualBlockDevice): String
    external fun nativeOpenRawBlockDevice(fd: Int, sectorSize: Int): String
    external fun nativeReadBlockSectors(handle: Long, lba: Long, byteCount: Int): ByteArray?
    external fun nativeWriteBlockSectors(handle: Long, lba: Long, input: ByteArray): Boolean
    external fun nativeFlushBlockDevice(handle: Long): Boolean
    external fun nativeCloseBlockDevice(handle: Long): Boolean
    external fun nativeGetLastBlockDeviceError(): String
    external fun nativeStartVmFd(fd: Int, filename: String, ramMb: Int, cpuCount: Int): String
    external fun nativePowerControl(action: String): String
    external fun nativeSendKey(keyCode: Int): String
    external fun nativeSendPointer(x: Int, y: Int, buttons: Int, wheel: Int): String
}

// Native block-device ABI. A successful open duplicates the supplied descriptor;
// the ParcelFileDescriptor may be closed immediately after this call returns.
// Transfers are bounded to 1 MiB per call and use guest logical-sector units.
