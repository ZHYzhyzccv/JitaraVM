package com.droidwin.arm64

import android.content.Context
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.system.Os
import android.system.OsConstants
import java.io.BufferedInputStream
import java.nio.ByteBuffer
import java.nio.ByteOrder

/**
 * Lightweight, bounded signature inspection for the DiskDepot catalogue.
 * It does NOT implement a virtual block-device parser and never treats an
 * extension match as proof that an image is bootable.
 */
object DiskFormatInspector {
    const val HEADER_VERIFIED = "header_verified"
    const val EXTENSION_ONLY = "extension_only"
    const val HEADER_MISMATCH = "header_mismatch"
    const val UNKNOWN = "unknown"

    data class Result(
        val format: String,
        val state: String,
        val note: String,
        val accepted: Boolean
    )

    private val knownExtensions = setOf(
        "img", "raw", "bin", "qcow", "qcow2", "qed", "vhd", "vpc", "vhdx",
        "vdi", "vmdk", "bochs", "cloop", "dmg", "hdd", "iso"
    )

    fun inspect(context: Context, uri: Uri, fileName: String, sizeBytes: Long): Result {
        val extension = fileName.substringAfterLast('.', "").lowercase()
        val header = try {
            context.contentResolver.openInputStream(uri)?.use { input ->
                BufferedInputStream(input).use { buffered ->
                    val bytes = ByteArray(128)
                    var offset = 0
                    while (offset < bytes.size) {
                        val count = buffered.read(bytes, offset, bytes.size - offset)
                        if (count < 0) break
                        if (count == 0) break
                        offset += count
                    }
                    bytes.copyOf(offset)
                }
            } ?: ByteArray(0)
        } catch (_: Exception) {
            ByteArray(0)
        }

        val detected = detectHeader(header) ?: detectTail(context, uri, sizeBytes)
        val expected = extensionFormat(extension)
        if (detected != null) {
            if (expected != null && expected != "RAW" && !formatsCompatible(expected, detected)) {
                return Result(
                    format = detected,
                    state = HEADER_MISMATCH,
                    note = "文件头识别为 $detected，但扩展名指向 $expected；请核对来源文件。",
                    accepted = true
                )
            }
            return Result(
                format = detected,
                state = HEADER_VERIFIED,
                note = "文件头签名匹配 $detected；这不代表完整磁盘读写后端或 Windows 启动已实现。",
                accepted = true
            )
        }

        if (extension in knownExtensions) {
            val note = when (extension) {
                "img", "raw", "bin" -> if (sizeBytes >= 64L * 1024L * 1024L)
                    "RAW 无固定文件头；仅根据扩展名和容量登记，尚未验证分区或文件系统。"
                else "RAW-like 文件容量较小；仅登记，不推断其为有效 Windows 系统盘。"
                "vhd", "vpc" -> "VHD footer 未匹配；已按扩展名登记，尚未验证 footer 和动态磁盘元数据。"
                "dmg" -> "DMG UDIF trailer 未匹配；已按扩展名登记，尚未验证完整容器结构。"
                "qcow", "qcow2", "vhdx", "vdi", "vmdk", "qed" -> "扩展名已识别，但未发现对应文件头签名；文件可能损坏、被截断或使用了未覆盖的变体。"
                else -> "扩展名已识别；当前仅建立目录条目，未验证完整格式结构。"
            }
            return Result(extensionFormat(extension) ?: extension.uppercase(), EXTENSION_ONLY, note, true)
        }
        return Result("UNKNOWN", UNKNOWN, "扩展名和已支持的轻量文件头均无法识别。", false)
    }

    private fun detectHeader(bytes: ByteArray): String? {
        if (bytes.size >= 8 && bytes.copyOfRange(0, 8).contentEquals("vhdxfile".toByteArray(Charsets.US_ASCII))) return "VHDX"
        if (bytes.size >= 8 && bytes.copyOfRange(0, 4).contentEquals(byteArrayOf(0x51, 0x46, 0x49, 0xFB.toByte()))) {
            val version = ByteBuffer.wrap(bytes, 4, 4).order(ByteOrder.BIG_ENDIAN).int
            return when (version) {
                1 -> "QCOW1"
                2, 3 -> "QCOW2"
                else -> null
            }
        }
        if (bytes.size >= 4 && bytes.copyOfRange(0, 4).contentEquals("KDMV".toByteArray(Charsets.US_ASCII))) return "VMDK"
        if (bytes.size >= 4 && bytes.copyOfRange(0, 4).contentEquals("COWD".toByteArray(Charsets.US_ASCII))) return "VMDK"
        if (bytes.size >= 24 && bytes.copyOfRange(0, 24).toString(Charsets.US_ASCII).startsWith("# Disk DescriptorFile")) return "VMDK"
        if (bytes.size >= 4 && bytes.copyOfRange(0, 4).contentEquals(byteArrayOf('Q'.code.toByte(), 'E'.code.toByte(), 'D'.code.toByte(), 0))) return "QED"
        if (bytes.size >= 72) {
            val signature = ByteBuffer.wrap(bytes, 64, 4).order(ByteOrder.LITTLE_ENDIAN).int
            if (signature == 0xBEDA107F.toInt()) return "VDI"
        }
        return null
    }

    /** Reads only the final 512-byte footer on seekable SAF descriptors. Pipe-backed providers fall back to extension-only. */
    private fun detectTail(context: Context, uri: Uri, sizeBytes: Long): String? {
        if (sizeBytes < 512L) return null
        val descriptor = try { context.contentResolver.openFileDescriptor(uri, "r") } catch (_: Exception) { null } ?: return null
        return try {
            val stream = ParcelFileDescriptor.AutoCloseInputStream(descriptor)
            stream.use {
                Os.lseek(descriptor.fileDescriptor, sizeBytes - 512L, OsConstants.SEEK_SET)
                val tail = ByteArray(512)
                var offset = 0
                while (offset < tail.size) {
                    val count = it.read(tail, offset, tail.size - offset)
                    if (count < 0) break
                    if (count == 0) break
                    offset += count
                }
                if (offset >= 8 && tail.copyOfRange(0, 8).contentEquals("conectix".toByteArray(Charsets.US_ASCII))) {
                    "VHD"
                } else if (offset >= 4 && tail.copyOfRange(0, 4).contentEquals("koly".toByteArray(Charsets.US_ASCII))) {
                    "DMG"
                } else null
            }
        } catch (_: Exception) {
            try { descriptor.close() } catch (_: Exception) { }
            null
        }
    }

    private fun extensionFormat(extension: String): String? = when (extension) {
        "img", "raw", "bin" -> "RAW"
        "qcow" -> "QCOW1"
        "qcow2" -> "QCOW2"
        "qed" -> "QED"
        "vhd", "vpc" -> "VHD"
        "vhdx" -> "VHDX"
        "vdi" -> "VDI"
        "vmdk" -> "VMDK"
        "bochs" -> "BOCHS"
        "cloop" -> "CLOOP"
        "dmg" -> "DMG"
        "hdd" -> "PARALLELS"
        "iso" -> "ISO"
        else -> null
    }

    private fun formatsCompatible(expected: String, detected: String): Boolean =
        expected == detected || (expected == "QCOW1" && detected == "QCOW2")
}
