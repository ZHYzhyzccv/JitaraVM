package com.droidwin.arm64

import android.os.ParcelFileDescriptor
import java.io.File
import java.io.IOException
import kotlin.math.min

/**
 * Read-only Kotlin adapter over the Rust/JNI RAW positioned-I/O backend.
 * The native registry duplicates the SAF-independent app-private file descriptor,
 * so the temporary ParcelFileDescriptor can close after open(). This is a real
 * native block backend, but it is not yet attached to a Guest NVMe controller.
 */
internal interface NativeBlockApi {
    val isLoaded: Boolean
    fun open(fd: Int, sectorSize: Int): String
    fun read(handle: Long, lba: Long, byteCount: Int): ByteArray?
    fun write(handle: Long, lba: Long, input: ByteArray): Boolean
    fun flush(handle: Long): Boolean
    fun close(handle: Long): Boolean
    fun lastError(): String
}

private object JniNativeBlockApi : NativeBlockApi {
    override val isLoaded: Boolean get() = NativeBridge.isLoaded
    override fun open(fd: Int, sectorSize: Int): String = NativeBridge.nativeOpenRawBlockDevice(fd, sectorSize)
    override fun read(handle: Long, lba: Long, byteCount: Int): ByteArray? = NativeBridge.nativeReadBlockSectors(handle, lba, byteCount)
    override fun write(handle: Long, lba: Long, input: ByteArray): Boolean = NativeBridge.nativeWriteBlockSectors(handle, lba, input)
    override fun flush(handle: Long): Boolean = NativeBridge.nativeFlushBlockDevice(handle)
    override fun close(handle: Long): Boolean = NativeBridge.nativeCloseBlockDevice(handle)
    override fun lastError(): String = NativeBridge.nativeGetLastBlockDeviceError()
}

class NativeRawBlockDevice internal constructor(
    private val handle: Long,
    override val capacityBytes: Long,
    override val logicalSectorSize: Int,
    override val writable: Boolean,
    private val api: NativeBlockApi = JniNativeBlockApi
) : VirtualBlockDevice {
    @Volatile private var closed = false

    override fun readAt(
        offset: Long,
        destination: ByteArray,
        destinationOffset: Int,
        length: Int
    ): Int {
        ensureOpen()
        if (destinationOffset < 0 || length < 0 || destinationOffset > destination.size - length) {
            throw IndexOutOfBoundsException("目标缓冲区范围无效")
        }
        if (offset < 0 || offset > capacityBytes || length.toLong() > capacityBytes - offset) {
            throw IOException("Native RAW 读取超出磁盘容量")
        }
        if (length == 0) return 0

        var guestOffset = offset
        var targetOffset = destinationOffset
        var remaining = length
        while (remaining > 0) {
            val lba = guestOffset / logicalSectorSize.toLong()
            val withinSector = (guestOffset % logicalSectorSize.toLong()).toInt()
            val maxPayload = MAX_TRANSFER_BYTES - logicalSectorSize
            val payloadBytes = min(remaining, maxPayload - withinSector)
            val covered = withinSector + payloadBytes
            val sectorBytes = ((covered + logicalSectorSize - 1) / logicalSectorSize) * logicalSectorSize
            val block = api.read(handle, lba, sectorBytes)
                ?: throw IOException(nativeError("Native RAW 读取失败"))
            if (block.size != sectorBytes) throw IOException("Native RAW 返回长度不匹配")
            block.copyInto(
                destination,
                destinationOffset = targetOffset,
                startIndex = withinSector,
                endIndex = withinSector + payloadBytes
            )
            guestOffset += payloadBytes.toLong()
            targetOffset += payloadBytes
            remaining -= payloadBytes
        }
        return length
    }

    override fun writeAt(offset: Long, input: ByteArray, inputOffset: Int, length: Int) {
        ensureOpen()
        if (inputOffset < 0 || length < 0 || inputOffset > input.size - length) {
            throw IndexOutOfBoundsException("输入缓冲区范围无效")
        }
        throw IOException("Native RAW 基础镜像以只读方式打开；请使用 DiskDepot Overlay")
    }

    override fun flush() {
        ensureOpen()
        if (!api.flush(handle)) {
            throw IOException(nativeError("Native RAW flush 失败"))
        }
    }

    @Synchronized
    override fun close() {
        if (closed) return
        if (!api.close(handle)) {
            throw IOException(nativeError("关闭 Native RAW 设备失败"))
        }
        closed = true
    }

    private fun ensureOpen() {
        if (closed) throw IOException("Native RAW 块设备已经关闭")
    }

    private fun nativeError(fallback: String): String =
        api.lastError().takeIf { it.isNotBlank() } ?: fallback

    companion object {
        private const val LOGICAL_SECTOR_SIZE = 512
        private const val MAX_TRANSFER_BYTES = 1024 * 1024

        @Throws(IOException::class)
        fun openReadOnly(file: File): NativeRawBlockDevice = openReadOnly(file, JniNativeBlockApi)

        internal fun openReadOnly(file: File, api: NativeBlockApi): NativeRawBlockDevice {
            if (!api.isLoaded) throw IOException("Rust JNI 原生库尚未加载")
            if (!file.isFile || !file.canRead() || file.length() <= 0L) {
                throw IOException("磁盘文件不存在、为空或不可读")
            }
            if (file.length() % LOGICAL_SECTOR_SIZE != 0L) {
                throw IOException("RAW 镜像容量不是 512-byte 扇区的整数倍")
            }

            val descriptor = ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_ONLY)
            val status: String
            try {
                status = api.open(descriptor.fd, LOGICAL_SECTOR_SIZE)
            } finally {
                // Rust's RawBlockDevice duplicates fd using F_DUPFD_CLOEXEC.
                descriptor.close()
            }
            if (!status.startsWith("OK|")) {
                val detail = status.substringAfter("ERR|", status)
                throw IOException(detail.ifBlank { "Native RAW 设备打开失败" })
            }
            val fields = status.split('|')
            if (fields.size != 5) throw IOException("Native RAW 打开响应格式无效")
            val handle = fields[1].toLongOrNull() ?: throw IOException("Native RAW 句柄无效")
            val capacity = fields[2].toLongOrNull() ?: run {
                api.close(handle)
                throw IOException("Native RAW 容量无效")
            }
            val sectorSize = fields[3].toIntOrNull() ?: run {
                api.close(handle)
                throw IOException("Native RAW 扇区大小无效")
            }
            val writable = fields[4] == "1"
            if (handle <= 0L || capacity <= 0L || sectorSize != LOGICAL_SECTOR_SIZE || capacity % sectorSize != 0L) {
                api.close(handle)
                throw IOException("Native RAW 几何信息不合法")
            }
            return NativeRawBlockDevice(handle, capacity, sectorSize, writable, api)
        }
    }
}
