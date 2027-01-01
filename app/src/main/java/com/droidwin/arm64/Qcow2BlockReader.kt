package com.droidwin.arm64

import java.io.Closeable
import java.io.File
import java.io.IOException
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.nio.channels.FileChannel
import java.nio.file.StandardOpenOption
import java.util.LinkedHashMap

/**
 * Read-only QCOW2 v2/v3 virtual-disk reader.
 *
 * Supported subset: standalone images, unencrypted, uncompressed clusters,
 * standard L1/L2 tables, no external data file, no extended L2 entries and no
 * backing file. The active L1 table is used; internal snapshot selection is
 * deliberately not implemented. This is a real guest-byte reader, but is not
 * yet connected to the native Guest NVMe controller.
 */
class Qcow2BlockReader private constructor(
    private val channel: FileChannel,
    val info: Info,
    private val l1TableOffset: Long,
    private val l1EntryCount: Long,
    private val l1TableCache: ByteArray?
) : VirtualBlockDevice {

    data class Info(
        val fileName: String,
        val formatVersion: Int,
        val virtualSizeBytes: Long,
        val clusterSizeBytes: Int,
        val l1Entries: Long,
        val snapshotCount: Long,
        val fileSizeBytes: Long
    )

    class Qcow2Exception(message: String) : IOException(message)

    override val logicalSectorSize: Int = 512
    override val writable: Boolean = false
    private val clusterSize = info.clusterSizeBytes
    private val l2EntriesPerTable = clusterSize / 8
    private var l2CachedBytes = 0L
    private var l2CacheHits = 0L
    private var l2CacheMisses = 0L
    private val l2TableCache = LinkedHashMap<Long, ByteArray>(16, 0.75f, true)

    data class CacheStats(
        val l1TableCachedBytes: Int,
        val l2TableCachedBytes: Long,
        val l2TableCacheEntries: Int,
        val l2CacheHits: Long,
        val l2CacheMisses: Long
    )

    fun hasL1TableCache(): Boolean = l1TableCache != null

    @Synchronized
    fun cacheStats(): CacheStats = CacheStats(
        l1TableCache?.size ?: 0,
        l2CachedBytes,
        l2TableCache.size,
        l2CacheHits,
        l2CacheMisses
    )

    /** Read arbitrary guest byte ranges. Returns the number of bytes read. */
    override val capacityBytes: Long get() = info.virtualSizeBytes

    @Synchronized
    @Throws(IOException::class)
    override fun readAt(offset: Long, destination: ByteArray, destinationOffset: Int, length: Int): Int {
        if (destinationOffset < 0 || length < 0 || destinationOffset > destination.size - length) {
            throw IndexOutOfBoundsException("目标缓冲区范围无效")
        }
        if (offset < 0 || offset > info.virtualSizeBytes || length.toLong() > info.virtualSizeBytes - offset) {
            throw Qcow2Exception("读取范围超出 QCOW2 虚拟容量")
        }
        if (length == 0) return 0

        var guestPosition = offset
        var outputPosition = destinationOffset
        var remaining = length
        while (remaining > 0) {
            val guestCluster = guestPosition / clusterSize.toLong()
            val l1Index = guestCluster / l2EntriesPerTable.toLong()
            val l2Index = (guestCluster % l2EntriesPerTable.toLong()).toInt()
            val inCluster = (guestPosition % clusterSize.toLong()).toInt()
            val count = minOf(remaining, clusterSize - inCluster)

            val l2TableOffset = lookupL2Table(l1Index)
            if (l2TableOffset == 0L) {
                destination.fill(0, outputPosition, outputPosition + count)
            } else {
                val l2 = loadL2Table(l2TableOffset)
                val entry = readBigEndianLong(l2, l2Index * 8)
                validateL2Entry(entry)
                val hostClusterOffset = entry and OFFSET_MASK
                val isZero = (entry and ZERO_FLAG) != 0L
                if (hostClusterOffset == 0L || isZero) {
                    destination.fill(0, outputPosition, outputPosition + count)
                } else {
                    if (hostClusterOffset % clusterSize.toLong() != 0L) {
                        throw Qcow2Exception("L2 数据簇地址未按 cluster size 对齐")
                    }
                    validateFileRange(hostClusterOffset, clusterSize.toLong(), "数据簇")
                    readFullyAt(channel, hostClusterOffset + inCluster.toLong(), destination, outputPosition, count)
                }
            }
            guestPosition += count.toLong()
            outputPosition += count
            remaining -= count
        }
        return length
    }

    /** Read 512-byte logical sectors from the virtual guest disk. */
    @Throws(IOException::class)
    override fun readSectors(lba: Long, output: ByteArray): Int {
        if (output.isEmpty() || output.size % LOGICAL_SECTOR_SIZE != 0) {
            throw Qcow2Exception("扇区缓冲区必须是 512 字节的正整数倍")
        }
        if (lba < 0 || lba > Long.MAX_VALUE / LOGICAL_SECTOR_SIZE) {
            throw Qcow2Exception("LBA 超出范围")
        }
        return readAt(lba * LOGICAL_SECTOR_SIZE, output)
    }

    private fun lookupL2Table(l1Index: Long): Long {
        if (l1Index >= l1EntryCount) return 0L
        val entry = if (l1TableCache != null) {
            readBigEndianLong(l1TableCache, (l1Index * 8L).toInt())
        } else {
            val entryOffset = l1TableOffset + l1Index * 8L
            val raw = ByteArray(8)
            readFullyAt(channel, entryOffset, raw, 0, 8)
            readBigEndianLong(raw, 0)
        }
        if ((entry and L1_ALLOWED_MASK.inv()) != 0L) {
            throw Qcow2Exception("L1 表包含不支持的保留标志")
        }
        val offset = entry and OFFSET_MASK
        if (offset == 0L) return 0L
        if (offset % clusterSize.toLong() != 0L) throw Qcow2Exception("L1 指向的 L2 表未按簇对齐")
        validateFileRange(offset, clusterSize.toLong(), "L2 表")
        return offset
    }

    private fun loadL2Table(offset: Long): ByteArray {
        l2TableCache[offset]?.let {
            l2CacheHits++
            return it
        }
        l2CacheMisses++
        val table = ByteArray(clusterSize)
        readFullyAt(channel, offset, table, 0, table.size)
        l2TableCache[offset] = table
        l2CachedBytes += table.size.toLong()
        trimL2Cache()
        return table
    }

    /** Keep metadata cache memory bounded by bytes rather than entry count. */
    private fun trimL2Cache() {
        val iterator = l2TableCache.entries.iterator()
        while (l2CachedBytes > MAX_CACHED_L2_BYTES && l2TableCache.size > 1 && iterator.hasNext()) {
            val eldest = iterator.next()
            l2CachedBytes -= eldest.value.size.toLong()
            iterator.remove()
        }
    }

    private fun validateL2Entry(entry: Long) {
        if ((entry and L2_ALLOWED_MASK.inv()) != 0L) {
            throw Qcow2Exception("L2 表包含不支持的保留标志")
        }
        if ((entry and COMPRESSED_FLAG) != 0L) {
            throw Qcow2Exception("当前 QCOW2 读取器尚不支持压缩簇")
        }
        if (info.formatVersion == 2 && (entry and ZERO_FLAG) != 0L) {
            throw Qcow2Exception("QCOW2 v2 不允许使用 v3 Zero Cluster 标志")
        }
    }

    private fun validateFileRange(offset: Long, length: Long, label: String) {
        if (offset < 0 || length < 0 || offset > info.fileSizeBytes || length > info.fileSizeBytes - offset) {
            throw Qcow2Exception("$label 超出镜像文件范围")
        }
    }

    override fun writeAt(offset: Long, input: ByteArray, inputOffset: Int, length: Int) {
        throw IOException("QCOW2 基础镜像当前为只读；请使用 DiskDepot 写入层")
    }

    override fun flush() = Unit

    override fun close() {
        channel.close()
    }

    companion object {
        private const val LOGICAL_SECTOR_SIZE = 512
        private const val MAX_CACHED_L1_BYTES = 8L * 1024L * 1024L
        private const val MAX_CACHED_L2_BYTES = 16L * 1024L * 1024L
        private const val MIN_CLUSTER_BITS = 9
        private const val MAX_CLUSTER_BITS = 21
        private const val QCOW_MAGIC = 0x514649FB
        private const val OFFSET_MASK = 0x00FF_FFFF_FFFF_FE00L
        private const val COPIED_FLAG = Long.MIN_VALUE
        private const val COMPRESSED_FLAG = 1L shl 62
        private const val ZERO_FLAG = 1L
        private const val L1_ALLOWED_MASK = COPIED_FLAG or OFFSET_MASK
        private const val L2_ALLOWED_MASK = COPIED_FLAG or COMPRESSED_FLAG or OFFSET_MASK or ZERO_FLAG

        @JvmStatic
        @Throws(IOException::class)
        fun open(file: File): Qcow2BlockReader {
            if (!file.isFile || !file.canRead()) throw Qcow2Exception("QCOW2 文件不存在或不可读")
            val channel = FileChannel.open(file.toPath(), StandardOpenOption.READ)
            try {
                val size = channel.size()
                if (size < 72L) throw Qcow2Exception("QCOW2 文件头被截断")
                val first = ByteArray(104)
                val firstLength = minOf(first.size.toLong(), size).toInt()
                readFullyAt(channel, 0L, first, 0, firstLength)
                val header = ByteBuffer.wrap(first).order(ByteOrder.BIG_ENDIAN)
                if (header.int != QCOW_MAGIC) throw Qcow2Exception("QCOW2 魔数不匹配")
                val version = header.int
                if (version != 2 && version != 3) throw Qcow2Exception("不支持 QCOW2 版本 $version")

                val backingOffset = header.long
                val backingSize = header.int.toLong() and 0xFFFF_FFFFL
                val clusterBits = header.int
                val virtualSize = header.long
                val cryptMethod = header.int
                val l1Size = header.int.toLong() and 0xFFFF_FFFFL
                val l1Offset = header.long
                header.long // refcount table offset
                header.int // refcount table clusters
                val snapshotCount = header.int.toLong() and 0xFFFF_FFFFL
                header.long // snapshots offset

                if (clusterBits !in MIN_CLUSTER_BITS..MAX_CLUSTER_BITS) throw Qcow2Exception("QCOW2 cluster_bits 超出支持范围")
                val clusterSize = 1 shl clusterBits
                if (virtualSize <= 0L) throw Qcow2Exception("QCOW2 虚拟容量无效")
                if (virtualSize % 512L != 0L) throw Qcow2Exception("QCOW2 虚拟容量不是 512-byte 逻辑扇区的整数倍")
                if (cryptMethod != 0) throw Qcow2Exception("当前读取器不支持旧式 QCOW 加密")
                if (backingOffset != 0L || backingSize != 0L) throw Qcow2Exception("该镜像依赖 Backing File；请先导入完整镜像链")
                if (l1Size == 0L || l1Offset <= 0L || l1Offset % clusterSize.toLong() != 0L) {
                    throw Qcow2Exception("QCOW2 L1 表参数无效或未按簇对齐")
                }
                if (version == 3) {
                    if (firstLength < 104) throw Qcow2Exception("QCOW2 v3 扩展头被截断")
                    val incompatibleFeatures = header.getLong(72)
                    val headerLength = header.getInt(100).toLong() and 0xFFFF_FFFFL
                    if (incompatibleFeatures != 0L) throw Qcow2Exception("QCOW2 含有尚未支持的不兼容特性：0x${incompatibleFeatures.toString(16)}")
                    if (headerLength < 104L || headerLength > clusterSize.toLong()) throw Qcow2Exception("QCOW2 v3 header_length 无效")
                }

                val l2Entries = clusterSize.toLong() / 8L
                val l1Coverage = clusterSize.toLong() * l2Entries
                val requiredL1 = ((virtualSize - 1L) / l1Coverage) + 1L
                if (l1Size < requiredL1) throw Qcow2Exception("QCOW2 L1 表不足以覆盖虚拟磁盘容量")
                if (l1Size > Long.MAX_VALUE / 8L) throw Qcow2Exception("QCOW2 L1 表大小溢出")
                val l1Bytes = l1Size * 8L
                if (l1Offset > size || l1Bytes > size - l1Offset) throw Qcow2Exception("QCOW2 L1 表超出镜像文件")

                val l1Cache = if (l1Bytes <= MAX_CACHED_L1_BYTES) {
                    ByteArray(l1Bytes.toInt()).also { readFullyAt(channel, l1Offset, it, 0, it.size) }
                } else null

                val info = Info(
                    fileName = file.name,
                    formatVersion = version,
                    virtualSizeBytes = virtualSize,
                    clusterSizeBytes = clusterSize,
                    l1Entries = l1Size,
                    snapshotCount = snapshotCount,
                    fileSizeBytes = size
                )
                return Qcow2BlockReader(channel, info, l1Offset, l1Size, l1Cache)
            } catch (error: Throwable) {
                try { channel.close() } catch (_: Exception) { }
                throw error
            }
        }

        private fun readFullyAt(channel: FileChannel, position: Long, target: ByteArray, offset: Int, length: Int) {
            if (position < 0 || offset < 0 || length < 0 || offset > target.size - length) {
                throw Qcow2Exception("读取参数无效")
            }
            val buffer = ByteBuffer.wrap(target, offset, length)
            var cursor = position
            var idleReads = 0
            while (buffer.hasRemaining()) {
                val count = channel.read(buffer, cursor)
                if (count < 0) throw Qcow2Exception("QCOW2 表或数据簇意外结束")
                if (count == 0) {
                    idleReads++
                    if (idleReads > 16) throw Qcow2Exception("QCOW2 文件读取持续无进展")
                    Thread.yield()
                } else {
                    cursor += count.toLong()
                    idleReads = 0
                }
            }
        }

        private fun readBigEndianLong(bytes: ByteArray, offset: Int): Long {
            if (offset < 0 || offset > bytes.size - 8) throw Qcow2Exception("QCOW2 表项偏移无效")
            return ((bytes[offset].toLong() and 0xFFL) shl 56) or
                ((bytes[offset + 1].toLong() and 0xFFL) shl 48) or
                ((bytes[offset + 2].toLong() and 0xFFL) shl 40) or
                ((bytes[offset + 3].toLong() and 0xFFL) shl 32) or
                ((bytes[offset + 4].toLong() and 0xFFL) shl 24) or
                ((bytes[offset + 5].toLong() and 0xFFL) shl 16) or
                ((bytes[offset + 6].toLong() and 0xFFL) shl 8) or
                (bytes[offset + 7].toLong() and 0xFFL)
        }
    }
}
