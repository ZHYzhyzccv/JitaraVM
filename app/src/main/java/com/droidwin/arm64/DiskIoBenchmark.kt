package com.droidwin.arm64

import java.io.File
import java.io.IOException
import java.nio.ByteBuffer
import java.nio.channels.FileChannel
import java.nio.file.StandardOpenOption
import java.util.Random
import kotlin.math.ceil

/** Read-only local-image I/O benchmark. Does not benchmark the Guest NVMe path. */
object DiskIoBenchmark {
    data class Result(
        val format: String,
        val fileSizeBytes: Long,
        val virtualSizeBytes: Long,
        val sequentialBytes: Long,
        val sequentialMiBPerSecond: Double,
        val randomReadCount: Int,
        val randomAverageMicros: Double,
        val randomP50Micros: Double,
        val randomP95Micros: Double,
        val elapsedMillis: Long
    ) {
        fun toReport(): String = buildString {
            appendLine("本地磁盘只读性能测试完成")
            appendLine("格式：$format")
            appendLine("文件大小：${formatBytes(fileSizeBytes)}")
            appendLine("虚拟容量：${formatBytes(virtualSizeBytes)}")
            appendLine("顺序读取：${formatBytes(sequentialBytes)} · ${"%.1f".format(sequentialMiBPerSecond)} MiB/s")
            appendLine("随机读取：$randomReadCount 次 · 平均 ${"%.1f".format(randomAverageMicros)} μs · P50 ${"%.1f".format(randomP50Micros)} μs · P95 ${"%.1f".format(randomP95Micros)} μs")
            appendLine("测试耗时：${elapsedMillis} ms")
            append("说明：这是应用本地文件/容器读取诊断，可能受到 Android 文件缓存影响；不代表 Guest NVMe、Windows 启动速度或物理存储冷读成绩。")
        }
    }

    /** Benchmarks an already-open unified block device, including a COW virtual view. */
    @Throws(IOException::class)
    fun run(
        device: VirtualBlockDevice,
        format: String,
        backingBytes: Long,
        maxSequentialBytes: Long = 16L * 1024L * 1024L,
        randomSamples: Int = 128
    ): Result {
        require(backingBytes >= 0L) { "后端容器大小不能为负数" }
        require(maxSequentialBytes > 0) { "顺序读取测试长度必须大于 0" }
        require(randomSamples in 1..4096) { "随机读取样本数必须在 1..4096 之间" }
        val started = System.nanoTime()
        val result = measure(
            format.uppercase(), backingBytes, device.capacityBytes,
            maxSequentialBytes, randomSamples
        ) { offset, buffer -> device.readAt(offset, buffer) }
        return result.copy(elapsedMillis = ((System.nanoTime() - started) / 1_000_000L).coerceAtLeast(1L))
    }

    @Throws(IOException::class)
    fun run(
        file: File,
        format: String,
        maxSequentialBytes: Long = 16L * 1024L * 1024L,
        randomSamples: Int = 128
    ): Result {
        require(file.isFile && file.canRead()) { "磁盘文件不存在或不可读" }
        require(maxSequentialBytes > 0) { "顺序读取测试长度必须大于 0" }
        require(randomSamples in 1..4096) { "随机读取样本数必须在 1..4096 之间" }
        val started = System.nanoTime()
        val canonicalFormat = format.uppercase()
        val fileSize = file.length()
        if (fileSize <= 0L) throw IOException("磁盘文件为空")

        val result = when (canonicalFormat) {
            "QCOW2" -> Qcow2BlockReader.open(file).use { reader ->
                measure(
                    canonicalFormat, fileSize, reader.info.virtualSizeBytes,
                    maxSequentialBytes, randomSamples
                ) { offset, buffer -> reader.readAt(offset, buffer) }
            }
            "RAW", "IMG", "BIN" -> FileChannel.open(file.toPath(), StandardOpenOption.READ).use { channel ->
                measure(
                    "RAW", fileSize, fileSize, maxSequentialBytes, randomSamples
                ) { offset, buffer -> readFullyAt(channel, offset, buffer) }
            }
            else -> throw IOException("当前只对已实现只读数据路径的 RAW/IMG 和独立 QCOW2 执行测试")
        }
        return result.copy(elapsedMillis = ((System.nanoTime() - started) / 1_000_000L).coerceAtLeast(1L))
    }

    private inline fun measure(
        format: String,
        fileSize: Long,
        virtualSize: Long,
        maxSequentialBytes: Long,
        randomSamples: Int,
        readAt: (Long, ByteArray) -> Int
    ): Result {
        if (virtualSize < 512L) throw IOException("虚拟磁盘小于一个逻辑扇区")
        val sequentialBytes = minOf(maxSequentialBytes, virtualSize).let { it - (it % 512L) }
        if (sequentialBytes <= 0L) throw IOException("可测试容量不足一个 512-byte 扇区")
        val chunkSize = 256 * 1024
        val buffer = ByteArray(minOf(chunkSize.toLong(), sequentialBytes).toInt())
        var cursor = 0L
        val sequentialStart = System.nanoTime()
        while (cursor < sequentialBytes) {
            val count = minOf(buffer.size.toLong(), sequentialBytes - cursor).toInt()
            if (count == buffer.size) {
                readAt(cursor, buffer)
            } else {
                readAt(cursor, ByteArray(count))
            }
            cursor += count.toLong()
        }
        val sequentialElapsed = (System.nanoTime() - sequentialStart).coerceAtLeast(1L)
        val sequentialMiBPerSecond = sequentialBytes.toDouble() / (1024.0 * 1024.0) / (sequentialElapsed / 1_000_000_000.0)

        val sampleBytes = 4096
        val maxRandomOffset = (virtualSize - sampleBytes.toLong()).coerceAtLeast(0L)
        val slots = maxRandomOffset / 512L + 1L
        val random = Random(0x4A6974617261564DL)
        val randomBuffer = ByteArray(sampleBytes)
        val latencies = DoubleArray(randomSamples)
        repeat(randomSamples) { index ->
            val offset = (random.nextLong().ushr(1) % slots) * 512L
            val before = System.nanoTime()
            val count = minOf(sampleBytes.toLong(), virtualSize - offset).toInt()
            readAt(offset, if (count == sampleBytes) randomBuffer else ByteArray(count))
            latencies[index] = (System.nanoTime() - before).coerceAtLeast(1L) / 1_000.0
        }
        latencies.sort()
        val average = latencies.average()
        val p50 = latencies[((latencies.size - 1) * 0.50).toInt()]
        val p95 = latencies[ceil((latencies.size - 1) * 0.95).toInt().coerceIn(0, latencies.size - 1)]
        return Result(
            format, fileSize, virtualSize, sequentialBytes, sequentialMiBPerSecond,
            randomSamples, average, p50, p95, 0L
        )
    }

    private fun readFullyAt(channel: FileChannel, position: Long, target: ByteArray): Int {
        val buffer = ByteBuffer.wrap(target)
        var cursor = position
        while (buffer.hasRemaining()) {
            val count = channel.read(buffer, cursor)
            if (count < 0) throw IOException("RAW 文件读取提前结束")
            if (count == 0) {
                Thread.yield()
                continue
            }
            cursor += count.toLong()
        }
        return target.size
    }

    private fun formatBytes(bytes: Long): String {
        val units = arrayOf("B", "KiB", "MiB", "GiB", "TiB")
        var value = bytes.toDouble()
        var unit = 0
        while (value >= 1024.0 && unit < units.lastIndex) {
            value /= 1024.0
            unit++
        }
        return "%.2f %s".format(value, units[unit])
    }
}
