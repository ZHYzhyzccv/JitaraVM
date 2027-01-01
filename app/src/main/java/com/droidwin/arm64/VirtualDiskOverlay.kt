package com.droidwin.arm64

import java.io.Closeable
import java.io.File
import java.io.IOException
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.nio.channels.FileChannel
import java.nio.channels.FileLock
import java.nio.file.StandardOpenOption
import java.util.TreeMap

/** Common read-only guest-byte source used by format readers and the COW layer. */
interface ReadableVirtualDisk : Closeable {
    val capacityBytes: Long
    fun readAt(offset: Long, destination: ByteArray, destinationOffset: Int = 0, length: Int = destination.size): Int
}

/**
 * Unified guest-visible block-device contract used by the DiskDepot format adapters.
 * Read-only base formats and writable overlays share one interface; writes are
 * explicitly rejected by immutable base adapters.
 */
interface VirtualBlockDevice : ReadableVirtualDisk {
    val logicalSectorSize: Int
    val writable: Boolean
    val sectorCount: Long get() = capacityBytes / logicalSectorSize.toLong()

    @Throws(IOException::class)
    fun writeAt(offset: Long, input: ByteArray, inputOffset: Int = 0, length: Int = input.size)

    @Throws(IOException::class)
    fun flush()

    @Throws(IOException::class)
    fun readSectors(lba: Long, output: ByteArray): Int {
        if (lba < 0 || output.isEmpty() || output.size % logicalSectorSize != 0) {
            throw IOException("扇区读取参数无效")
        }
        val offset = lba.checkedSectorOffset(logicalSectorSize)
        return readAt(offset, output)
    }

    @Throws(IOException::class)
    fun writeSectors(lba: Long, input: ByteArray) {
        if (lba < 0 || input.isEmpty() || input.size % logicalSectorSize != 0) {
            throw IOException("扇区写入参数无效")
        }
        val offset = lba.checkedSectorOffset(logicalSectorSize)
        writeAt(offset, input)
    }
}

private fun Long.checkedSectorOffset(sectorSize: Int): Long {
    if (this > Long.MAX_VALUE / sectorSize.toLong()) throw IOException("LBA 偏移溢出")
    return this * sectorSize.toLong()
}

private data class JournalExtent(
    val startSector: Long,
    val sectorCount: Long,
    val payloadOffset: Long
) {
    val endSector: Long get() = startSector + sectorCount
    val endPayloadOffset: Long get() = payloadOffset + sectorCount * 512L
}

/** Read-only RAW/IMG implementation using positional FileChannel I/O. */
class RawFileDiskReader private constructor(
    private val channel: FileChannel,
    override val capacityBytes: Long
) : VirtualBlockDevice {
    override val logicalSectorSize: Int = 512
    override val writable: Boolean = false
    @Synchronized
    override fun readAt(offset: Long, destination: ByteArray, destinationOffset: Int, length: Int): Int {
        if (destinationOffset < 0 || length < 0 || destinationOffset > destination.size - length) {
            throw IndexOutOfBoundsException("目标缓冲区范围无效")
        }
        if (offset < 0 || offset > capacityBytes || length.toLong() > capacityBytes - offset) {
            throw IOException("RAW 读取超出虚拟磁盘容量")
        }
        val buffer = ByteBuffer.wrap(destination, destinationOffset, length)
        var cursor = offset
        var idle = 0
        while (buffer.hasRemaining()) {
            val count = channel.read(buffer, cursor)
            if (count < 0) throw IOException("RAW 文件提前结束")
            if (count == 0) {
                if (++idle > 16) throw IOException("RAW 文件读取持续无进展")
                Thread.yield()
            } else {
                cursor += count.toLong()
                idle = 0
            }
        }
        return length
    }

    override fun writeAt(offset: Long, input: ByteArray, inputOffset: Int, length: Int) {
        throw IOException("RAW 基础镜像以只读方式打开；请创建 DiskDepot COW 写入层")
    }

    override fun flush() = Unit

    override fun close() = channel.close()

    companion object {
        fun open(file: File): RawFileDiskReader {
            if (!file.isFile || !file.canRead() || file.length() <= 0L) throw IOException("RAW 镜像不存在、为空或不可读")
            if (file.length() % 512L != 0L) throw IOException("RAW 镜像容量不是 512-byte 扇区的整数倍")
            return RawFileDiskReader(FileChannel.open(file.toPath(), StandardOpenOption.READ), file.length())
        }
    }
}

/**
 * Persistent append-only copy-on-write overlay. The base image is never modified.
 * Writes are 512-byte aligned and stored as journal records; an incomplete final
 * record is discarded during recovery. This is a local overlay format, not QCOW2.
 */
class JournalOverlay private constructor(
    private val base: ReadableVirtualDisk,
    private val channel: FileChannel,
    private val fileLock: FileLock,
    private val overlayFile: File,
    private val extents: TreeMap<Long, JournalExtent>,
    private var appendPosition: Long
) : VirtualBlockDevice {
    @Volatile private var poisoned = false
    @Volatile private var closed = false
    override val capacityBytes: Long get() = base.capacityBytes
    override val logicalSectorSize: Int = SECTOR_SIZE.toInt()
    override val writable: Boolean = true
    private var overlayReadSegments: Long = 0L

    @Synchronized
    override fun readAt(offset: Long, destination: ByteArray, destinationOffset: Int, length: Int): Int {
        if (destinationOffset < 0 || length < 0 || destinationOffset > destination.size - length) {
            throw IndexOutOfBoundsException("目标缓冲区范围无效")
        }
        if (offset < 0 || offset > capacityBytes || length.toLong() > capacityBytes - offset) {
            throw IOException("Overlay 读取超出虚拟磁盘容量")
        }
        if (length == 0) return 0
        ensureUsable()
        base.readAt(offset, destination, destinationOffset, length)

        val requestEnd = offset + length.toLong() // safe after the capacity subtraction check above
        val firstSector = offset / SECTOR_SIZE
        val endSector = (requestEnd - 1L) / SECTOR_SIZE + 1L
        var sector = firstSector
        while (sector < endSector) {
            val containing = extents.floorEntry(sector)?.value
            if (containing != null && sector < containing.endSector) {
                val runEnd = minOf(endSector, containing.endSector)
                val sectorByteStart = sector * SECTOR_SIZE
                val runByteEnd = runEnd * SECTOR_SIZE
                val copyStart = maxOf(offset, sectorByteStart)
                val copyEnd = minOf(requestEnd, runByteEnd)
                val sourcePosition = containing.payloadOffset + (sector - containing.startSector) * SECTOR_SIZE + (copyStart - sectorByteStart)
                val targetOffset = destinationOffset + (copyStart - offset).toInt()
                val bytes = (copyEnd - copyStart).toInt()
                readFullyAt(channel, sourcePosition, destination, targetOffset, bytes)
                overlayReadSegments++
                sector = runEnd
            } else {
                val next = extents.ceilingKey(sector)
                sector = if (next == null || next >= endSector) endSector else next
            }
        }
        return length
    }

    @Synchronized
    @Throws(IOException::class)
    override fun writeAt(offset: Long, input: ByteArray, inputOffset: Int, length: Int) {
        ensureUsable()
        if (inputOffset < 0 || length <= 0 || inputOffset > input.size - length) {
            throw IndexOutOfBoundsException("输入缓冲区范围无效")
        }
        if (offset < 0 || offset % SECTOR_SIZE != 0L || length.toLong() % SECTOR_SIZE != 0L) {
            throw IOException("Overlay 写入必须按 512-byte 逻辑扇区对齐")
        }
        if (offset > capacityBytes || length.toLong() > capacityBytes - offset) {
            throw IOException("Overlay 写入超出虚拟磁盘容量")
        }

        var remaining = length
        var sourceOffset = inputOffset
        var guestOffset = offset
        while (remaining > 0) {
            val maxChunkLength = MAX_RECORD_BYTES - (MAX_RECORD_BYTES % SECTOR_SIZE.toInt())
            val chunkLength = minOf(remaining, maxChunkLength)
            val chunk = input.copyOfRange(sourceOffset, sourceOffset + chunkLength)
            appendRecord(guestOffset, chunk)
            sourceOffset += chunkLength
            guestOffset += chunkLength.toLong()
            remaining -= chunkLength
        }
    }

    @Synchronized
    @Throws(IOException::class)
    override fun flush() {
        ensureUsable()
        try {
            channel.force(true)
        } catch (error: IOException) {
            poisoned = true
            throw IOException("Overlay 持久化失败，已禁止继续写入", error)
        }
    }

    @Synchronized
    fun overlayBytes(): Long = appendPosition

    /** Number of coalesced journal payload reads performed by readAt. */
    @Synchronized
    fun overlayReadSegments(): Long = overlayReadSegments

    /** Number of in-memory mapped extents, useful for diagnostics and regression tests. */
    @Synchronized
    fun mappedExtentCount(): Int = extents.size

    @Synchronized
    override fun close() {
        if (closed) return
        closed = true
        var failure: IOException? = null
        try { channel.force(true) } catch (error: IOException) { failure = error }
        try { fileLock.release() } catch (error: IOException) { if (failure == null) failure = error }
        try { channel.close() } catch (error: IOException) { if (failure == null) failure = error }
        try { base.close() } catch (error: IOException) { if (failure == null) failure = error }
        failure?.let { throw it }
    }

    private fun ensureUsable() {
        if (closed) throw IOException("Overlay 已关闭")
        if (poisoned) throw IOException("Overlay 写入状态不确定，已停止后续修改；请关闭并重新打开以执行恢复")
    }

    private fun appendRecord(guestOffset: Long, payload: ByteArray) {
        val sectorCount = payload.size / SECTOR_SIZE.toInt()
        val checksum = fnv1a64(payload)
        val header = ByteBuffer.allocate(RECORD_HEADER_SIZE).order(ByteOrder.BIG_ENDIAN)
            .put(RECORD_MAGIC)
            .putLong(guestOffset)
            .putInt(payload.size)
            .putInt(SECTOR_SIZE.toInt())
            .putLong(checksum)
            .array()
        val recordStart = appendPosition
        try {
            writeFullyAt(channel, recordStart, header, 0, header.size)
            writeFullyAt(channel, recordStart + RECORD_HEADER_SIZE, payload, 0, payload.size)
        } catch (error: Exception) {
            try {
                channel.truncate(recordStart)
                channel.force(true)
                appendPosition = recordStart
            } catch (_: Exception) {
                poisoned = true
            }
            throw error
        }
        val payloadOffset = recordStart + RECORD_HEADER_SIZE
        val firstSector = guestOffset / SECTOR_SIZE
        applyExtent(
            JournalExtent(
                startSector = firstSector,
                sectorCount = sectorCount.toLong(),
                payloadOffset = payloadOffset
            )
        )
        appendPosition += RECORD_HEADER_SIZE + payload.size
    }

    /** Apply last-writer-wins interval replacement without keeping one boxed map entry per sector. */
    private fun applyExtent(replacement: JournalExtent) {
        val start = replacement.startSector
        val end = replacement.endSector
        val overlapping = ArrayList<JournalExtent>()
        extents.floorEntry(start)?.value?.let { if (it.endSector > start) overlapping.add(it) }
        // floorEntry(start) already includes an extent keyed exactly at start.
        // Starting strictly after it avoids a duplicate scan of the overlap list.
        for ((key, extent) in extents.tailMap(start, false)) {
            if (key >= end) break
            overlapping.add(extent)
        }

        for (old in overlapping) {
            extents.remove(old.startSector)
            if (old.startSector < start) {
                val leftCount = start - old.startSector
                extents[old.startSector] = old.copy(sectorCount = leftCount)
            }
            if (old.endSector > end) {
                val rightStart = end
                val skipped = rightStart - old.startSector
                extents[rightStart] = JournalExtent(
                    startSector = rightStart,
                    sectorCount = old.endSector - rightStart,
                    payloadOffset = old.payloadOffset + skipped * SECTOR_SIZE
                )
            }
        }
        extents[start] = replacement
        coalesceAround(start)
    }

    private fun coalesceAround(startSector: Long) {
        var current = extents[startSector] ?: return
        val previous = extents.lowerEntry(current.startSector)?.value
        if (previous != null && previous.endSector == current.startSector && previous.endPayloadOffset == current.payloadOffset) {
            extents.remove(previous.startSector)
            extents.remove(current.startSector)
            current = JournalExtent(previous.startSector, previous.sectorCount + current.sectorCount, previous.payloadOffset)
            extents[current.startSector] = current
        }
        val next = extents.higherEntry(current.startSector)?.value
        if (next != null && current.endSector == next.startSector && current.endPayloadOffset == next.payloadOffset) {
            extents.remove(current.startSector)
            extents.remove(next.startSector)
            current = JournalExtent(current.startSector, current.sectorCount + next.sectorCount, current.payloadOffset)
            extents[current.startSector] = current
        }
    }

    companion object {
        private const val SECTOR_SIZE = 512L
        private const val HEADER_SIZE = 56
        private const val RECORD_HEADER_SIZE = 32
        private const val MAX_RECORD_BYTES = 1024 * 1024
        private val FILE_MAGIC = "JITOVL1\u0000".toByteArray(Charsets.US_ASCII)
        private val RECORD_MAGIC = "JOVLREC1".toByteArray(Charsets.US_ASCII)

        fun create(base: ReadableVirtualDisk, overlayFile: File, baseSha256: ByteArray): JournalOverlay {
            var channel: FileChannel? = null
            var lock: FileLock? = null
            try {
                require(baseSha256.size == 32) { "基础镜像 SHA-256 必须为 32 bytes" }
                if (base.capacityBytes <= 0L || base.capacityBytes % SECTOR_SIZE != 0L) {
                    throw IOException("基础镜像容量必须是 512-byte 逻辑扇区的整数倍")
                }
                if (overlayFile.exists() && overlayFile.length() != 0L) throw IOException("Overlay 文件已存在且非空")
                overlayFile.parentFile?.let { if (!it.exists() && !it.mkdirs()) throw IOException("无法创建 Overlay 目录") }
                channel = FileChannel.open(
                    overlayFile.toPath(), StandardOpenOption.CREATE, StandardOpenOption.READ,
                    StandardOpenOption.WRITE, StandardOpenOption.TRUNCATE_EXISTING
                )
                lock = acquireExclusiveLock(channel)
                val header = ByteBuffer.allocate(HEADER_SIZE).order(ByteOrder.BIG_ENDIAN)
                    .put(FILE_MAGIC).putInt(1).putInt(SECTOR_SIZE.toInt()).putLong(base.capacityBytes).put(baseSha256).array()
                writeFullyAt(channel, 0L, header, 0, header.size)
                channel.force(true)
                return JournalOverlay(base, channel, lock, overlayFile, TreeMap(), HEADER_SIZE.toLong())
            } catch (error: Throwable) {
                try { lock?.release() } catch (_: Exception) { }
                try { channel?.close() } catch (_: Exception) { }
                try { base.close() } catch (_: Exception) { }
                throw error
            }
        }

        fun open(base: ReadableVirtualDisk, overlayFile: File, baseSha256: ByteArray): JournalOverlay {
            var channel: FileChannel? = null
            var lock: FileLock? = null
            try {
                require(baseSha256.size == 32) { "基础镜像 SHA-256 必须为 32 bytes" }
                if (base.capacityBytes <= 0L || base.capacityBytes % SECTOR_SIZE != 0L) {
                    throw IOException("基础镜像容量必须是 512-byte 逻辑扇区的整数倍")
                }
                if (!overlayFile.isFile || overlayFile.length() < HEADER_SIZE) throw IOException("Overlay 文件头缺失或被截断")
                channel = FileChannel.open(overlayFile.toPath(), StandardOpenOption.READ, StandardOpenOption.WRITE)
                lock = acquireExclusiveLock(channel)
                val activeChannel = channel
                val activeLock = lock
                val header = ByteArray(HEADER_SIZE)
                readFullyAt(activeChannel, 0L, header, 0, header.size)
                val parsed = ByteBuffer.wrap(header).order(ByteOrder.BIG_ENDIAN)
                val magic = ByteArray(8).also { parsed.get(it) }
                val version = parsed.int
                val sectorSize = parsed.int
                val capacity = parsed.long
                val storedFingerprint = ByteArray(32).also { parsed.get(it) }
                if (!magic.contentEquals(FILE_MAGIC) || version != 1 || sectorSize != SECTOR_SIZE.toInt()) {
                    throw IOException("Overlay 文件格式或版本不受支持")
                }
                if (capacity != base.capacityBytes) throw IOException("Overlay 对应的基础镜像容量不匹配")
                if (!storedFingerprint.contentEquals(baseSha256)) throw IOException("Overlay 基础镜像 SHA-256 不匹配，拒绝挂载")

                val recoveredExtents = TreeMap<Long, JournalExtent>()
                val fileSize = activeChannel.size()
                var cursor = HEADER_SIZE.toLong()
                while (cursor < fileSize) {
                    if (fileSize - cursor < RECORD_HEADER_SIZE) break
                    val recordHeader = ByteArray(RECORD_HEADER_SIZE)
                    readFullyAt(activeChannel, cursor, recordHeader, 0, recordHeader.size)
                    val record = ByteBuffer.wrap(recordHeader).order(ByteOrder.BIG_ENDIAN)
                    val recordMagic = ByteArray(8).also { record.get(it) }
                    if (!recordMagic.contentEquals(RECORD_MAGIC)) throw IOException("Overlay 日志记录签名损坏")
                    val guestOffset = record.long
                    val length = record.int
                    val recordSectorSize = record.int
                    val expectedHash = record.long
                    if (length <= 0 || length > MAX_RECORD_BYTES || length % SECTOR_SIZE.toInt() != 0 || recordSectorSize != SECTOR_SIZE.toInt()) {
                        throw IOException("Overlay 日志记录长度或扇区大小无效")
                    }
                    if (guestOffset < 0 || guestOffset % SECTOR_SIZE != 0L || guestOffset > capacity || length.toLong() > capacity - guestOffset) {
                        throw IOException("Overlay 日志记录地址超出基础镜像范围")
                    }
                    val payloadOffset = cursor + RECORD_HEADER_SIZE
                    if (fileSize - payloadOffset < length.toLong()) break // interrupted final write; recover by truncating tail
                    val payload = ByteArray(length)
                    readFullyAt(activeChannel, payloadOffset, payload, 0, payload.size)
                    if (fnv1a64(payload) != expectedHash) throw IOException("Overlay 日志校验和不匹配，拒绝继续使用")
                    val firstSector = guestOffset / SECTOR_SIZE
                    applyRecoveredExtent(
                        recoveredExtents,
                        JournalExtent(firstSector, (length / SECTOR_SIZE.toInt()).toLong(), payloadOffset)
                    )
                    cursor = payloadOffset + length.toLong()
                }
                if (cursor < fileSize) {
                    activeChannel.truncate(cursor)
                    activeChannel.force(true)
                }
                activeChannel.position(cursor)
                return JournalOverlay(base, activeChannel, activeLock, overlayFile, recoveredExtents, cursor)
            } catch (error: Throwable) {
                try { lock?.release() } catch (_: Exception) { }
                try { channel?.close() } catch (_: Exception) { }
                try { base.close() } catch (_: Exception) { }
                throw error
            }
        }

        private fun applyRecoveredExtent(target: TreeMap<Long, JournalExtent>, replacement: JournalExtent) {
            val start = replacement.startSector
            val end = replacement.endSector
            val overlapping = ArrayList<JournalExtent>()
            target.floorEntry(start)?.value?.let { if (it.endSector > start) overlapping.add(it) }
            for ((key, extent) in target.tailMap(start, false)) {
                if (key >= end) break
                overlapping.add(extent)
            }
            for (old in overlapping) {
                target.remove(old.startSector)
                if (old.startSector < start) {
                    target[old.startSector] = old.copy(sectorCount = start - old.startSector)
                }
                if (old.endSector > end) {
                    val skipped = end - old.startSector
                    target[end] = JournalExtent(end, old.endSector - end, old.payloadOffset + skipped * SECTOR_SIZE)
                }
            }
            target[start] = replacement
            var current = target[start] ?: return
            val previous = target.lowerEntry(current.startSector)?.value
            if (previous != null && previous.endSector == current.startSector && previous.endPayloadOffset == current.payloadOffset) {
                target.remove(previous.startSector)
                target.remove(current.startSector)
                current = JournalExtent(previous.startSector, previous.sectorCount + current.sectorCount, previous.payloadOffset)
                target[current.startSector] = current
            }
            val next = target.higherEntry(current.startSector)?.value
            if (next != null && current.endSector == next.startSector && current.endPayloadOffset == next.payloadOffset) {
                target.remove(current.startSector)
                target.remove(next.startSector)
                current = JournalExtent(current.startSector, current.sectorCount + next.sectorCount, current.payloadOffset)
                target[current.startSector] = current
            }
        }

        private fun acquireExclusiveLock(channel: FileChannel): FileLock {
            return try {
                channel.tryLock() ?: throw IOException("Overlay 正在被另一个进程使用")
            } catch (error: java.nio.channels.OverlappingFileLockException) {
                throw IOException("Overlay 已在当前进程的另一个会话中打开", error)
            }
        }

        private fun fnv1a64(bytes: ByteArray): Long {
            var hash = 0xCBF29CE484222325UL.toLong()
            for (byte in bytes) {
                hash = hash xor (byte.toLong() and 0xFFL)
                hash *= 0x100000001B3L
            }
            return hash
        }

        private fun readFullyAt(channel: FileChannel, position: Long, target: ByteArray, offset: Int, length: Int) {
            val buffer = ByteBuffer.wrap(target, offset, length)
            var cursor = position
            var idle = 0
            while (buffer.hasRemaining()) {
                val count = channel.read(buffer, cursor)
                if (count < 0) throw IOException("Overlay 文件意外结束")
                if (count == 0) {
                    if (++idle > 16) throw IOException("Overlay 文件读取持续无进展")
                    Thread.yield()
                } else {
                    cursor += count.toLong()
                    idle = 0
                }
            }
        }

        private fun writeFullyAt(channel: FileChannel, position: Long, source: ByteArray, offset: Int, length: Int) {
            val buffer = ByteBuffer.wrap(source, offset, length)
            var cursor = position
            var idle = 0
            while (buffer.hasRemaining()) {
                val count = channel.write(buffer, cursor)
                if (count < 0) throw IOException("Overlay 文件写入失败")
                if (count == 0) {
                    if (++idle > 16) throw IOException("Overlay 文件写入持续无进展")
                    Thread.yield()
                } else {
                    cursor += count.toLong()
                    idle = 0
                }
            }
        }
    }
}

/** QCOW2 reader now implements the shared virtual-disk byte-source interface. */
