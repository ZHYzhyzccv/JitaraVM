import com.droidwin.arm64.Qcow2BlockReader
import com.droidwin.arm64.DiskIoBenchmark
import com.droidwin.arm64.JournalOverlay
import com.droidwin.arm64.RawFileDiskReader
import com.droidwin.arm64.NativeRawBlockDevice
import com.droidwin.arm64.NativeBlockApi
import java.io.File
import java.io.RandomAccessFile
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.security.MessageDigest
import java.util.Random

private fun putIntBe(file: RandomAccessFile, offset: Long, value: Int) {
    file.seek(offset); file.write(ByteBuffer.allocate(4).order(ByteOrder.BIG_ENDIAN).putInt(value).array())
}
private fun putLongBe(file: RandomAccessFile, offset: Long, value: Long) {
    file.seek(offset); file.write(ByteBuffer.allocate(8).order(ByteOrder.BIG_ENDIAN).putLong(value).array())
}

private fun fileSha256(file: File): ByteArray = MessageDigest.getInstance("SHA-256").digest(file.readBytes())

private fun fixture(
    virtualSize: Long = 65536L,
    backingPath: Boolean = false,
    compressedData: Boolean = false,
    corruptL1: Boolean = false,
    version: Int = 2,
    incompatibleFeatures: Long = 0L,
    v3ZeroCluster: Boolean = false,
    outOfFileDataOffset: Boolean = false,
    unalignedDataOffset: Boolean = false
): File {
    val file = File.createTempFile("jitaravm-qcow2-", ".qcow2")
    RandomAccessFile(file, "rw").use { raf ->
        raf.setLength(3072L)
        raf.seek(0)
        raf.write(byteArrayOf(0x51, 0x46, 0x49, 0xFB.toByte()))
        putIntBe(raf, 4, version)           // version
        putLongBe(raf, 8, if (backingPath) 80 else 0) // backing_file_offset
        putIntBe(raf, 16, if (backingPath) 8 else 0)
        putIntBe(raf, 20, 9)               // 512-byte cluster
        putLongBe(raf, 24, virtualSize)
        putIntBe(raf, 32, 0)               // no encryption
        putIntBe(raf, 36, 2)               // two L1 entries
        putLongBe(raf, 40, 512)
        putLongBe(raf, 48, 0)
        putIntBe(raf, 56, 0)
        putIntBe(raf, 60, 0)
        putLongBe(raf, 64, 0)
        if (version == 3) {
            putLongBe(raf, 72, incompatibleFeatures)
            putIntBe(raf, 96, 4)            // refcount_order
            putIntBe(raf, 100, 104)         // header_length
        }

        putLongBe(raf, 512, if (corruptL1) 3 else 1024)
        putLongBe(raf, 520, 1536)
        val dataOffset = if (unalignedDataOffset) 2049L else 2048L
        putLongBe(raf, 1024, if (compressedData) (1L shl 62) or dataOffset else dataOffset)
        putLongBe(raf, 1032, if (v3ZeroCluster) 1L else 0L) // unallocated / v3 zero cluster
        putLongBe(raf, 1536, if (outOfFileDataOffset) 4096 else 2560)

        raf.seek(2048); raf.write(ByteArray(512) { 0x5A.toByte() })
        raf.seek(2560); raf.write(ByteArray(512) { 0xA5.toByte() })
    }
    return file
}

private class MemoryNativeBlockApi(private val bytes: ByteArray) : NativeBlockApi {
    override val isLoaded: Boolean = true
    var closed = false
    var closeCalls = 0
    var maxReadBytes = 0
    var readCalls = 0
    var failNextRead = false
    private var error = ""

    override fun open(fd: Int, sectorSize: Int): String = "OK|1|${bytes.size}|$sectorSize|0"

    override fun read(handle: Long, lba: Long, byteCount: Int): ByteArray? {
        if (closed) { error = "closed handle"; return null }
        if (failNextRead) { failNextRead = false; error = "injected read fault"; return null }
        if (handle != 1L || lba < 0 || byteCount <= 0 || byteCount % 512 != 0) {
            error = "invalid test request"; return null
        }
        val start = lba * 512L
        if (start > bytes.size || byteCount.toLong() > bytes.size - start) {
            error = "out of range"; return null
        }
        maxReadBytes = maxOf(maxReadBytes, byteCount)
        readCalls++
        return bytes.copyOfRange(start.toInt(), start.toInt() + byteCount)
    }

    override fun write(handle: Long, lba: Long, input: ByteArray): Boolean {
        error = "read-only"; return false
    }
    override fun flush(handle: Long): Boolean = !closed
    override fun close(handle: Long): Boolean {
        if (closed) { error = "already closed"; return false }
        closed = true; closeCalls++; return true
    }
    override fun lastError(): String = error
}

fun main() {
    var passed = 0
    fun check(name: String, block: () -> Unit) {
        block()
        println("PASS $name")
        passed++
    }

    check("opens bundled non-bootable DiskDepot reader demo image") {
        val file = File("examples/disk_reader_demo.qcow2")
        check(file.isFile) { "bundled QCOW2 reader demo file is missing" }
        Qcow2BlockReader.open(file).use { reader ->
            val mbr = ByteArray(512)
            reader.readAt(0, mbr)
            check(mbr[510] == 0x55.toByte() && mbr[511] == 0xAA.toByte()) { "demo MBR signature missing" }
            check(String(mbr, 0x180, 39, Charsets.US_ASCII).startsWith("JITARAVM DISK READ DEMO")) {
                "demo signature text missing"
            }
            check(reader.capacityBytes == 65536L) { "demo virtual size mismatch" }
        }
    }

    check("reads mapped guest cluster") {
        val file = fixture()
        Qcow2BlockReader.open(file).use { reader ->
            val bytes = ByteArray(512)
            reader.readAt(0, bytes)
            check(bytes.all { it == 0x5A.toByte() }) { "mapped cluster content mismatch" }
            check(reader.hasL1TableCache()) { "small L1 table should be cached" }
            reader.readAt(0, bytes)
            check(reader.cacheStats().l2CacheHits > 0) { "second read should hit the L2 metadata cache" }
        }
        file.delete()
    }

    check("unallocated guest cluster reads as zero") {
        val file = fixture()
        Qcow2BlockReader.open(file).use { reader ->
            val bytes = ByteArray(512) { 0x7F }
            reader.readAt(512, bytes)
            check(bytes.all { it == 0.toByte() }) { "unallocated cluster is not zero-filled" }
        }
        file.delete()
    }

    check("crosses cluster boundary") {
        val file = fixture()
        Qcow2BlockReader.open(file).use { reader ->
            val bytes = ByteArray(8)
            reader.readAt(508, bytes)
            check(bytes.take(4).all { it == 0x5A.toByte() } && bytes.drop(4).all { it == 0.toByte() }) {
                "cross-cluster range mismatch"
            }
        }
        file.delete()
    }

    check("reads second L1 table") {
        val file = fixture()
        Qcow2BlockReader.open(file).use { reader ->
            val bytes = ByteArray(512)
            reader.readAt(32768, bytes)
            check(bytes.all { it == 0xA5.toByte() }) { "second L1 mapping mismatch" }
        }
        file.delete()
    }

    check("rejects virtual capacity overrun") {
        val file = fixture()
        Qcow2BlockReader.open(file).use { reader ->
            try {
                reader.readAt(65535, ByteArray(2))
                error("out-of-range read was accepted")
            } catch (_: Qcow2BlockReader.Qcow2Exception) { }
        }
        file.delete()
    }

    check("rejects backing-file dependency") {
        val file = fixture(backingPath = true)
        try {
            Qcow2BlockReader.open(file).close()
            error("backing image was accepted")
        } catch (_: Qcow2BlockReader.Qcow2Exception) { }
        file.delete()
    }

    check("rejects compressed cluster") {
        val file = fixture(compressedData = true)
        try {
            Qcow2BlockReader.open(file).use { it.readAt(0, ByteArray(512)) }
            error("compressed cluster was accepted")
        } catch (_: Qcow2BlockReader.Qcow2Exception) { }
        file.delete()
    }

    check("rejects malformed L1 offset flags") {
        val file = fixture(corruptL1 = true)
        try {
            Qcow2BlockReader.open(file).use { it.readAt(0, ByteArray(512)) }
            error("malformed L1 entry was accepted")
        } catch (_: Qcow2BlockReader.Qcow2Exception) { }
        file.delete()
    }

    check("rejects unaligned QCOW2 data cluster offset") {
        val file = fixture(unalignedDataOffset = true)
        try {
            Qcow2BlockReader.open(file).use { it.readAt(0, ByteArray(512)) }
            error("unaligned data cluster offset was accepted")
        } catch (_: Qcow2BlockReader.Qcow2Exception) { }
        file.delete()
    }

    check("accepts standard QCOW2 v3 header") {
        val file = fixture(version = 3)
        Qcow2BlockReader.open(file).use { reader ->
            check(reader.info.formatVersion == 3) { "version 3 not reported" }
            val bytes = ByteArray(512)
            reader.readAt(0, bytes)
            check(bytes.all { it == 0x5A.toByte() }) { "v3 mapped data mismatch" }
        }
        file.delete()
    }

    check("reads v3 zero-cluster marker") {
        val file = fixture(version = 3, v3ZeroCluster = true)
        Qcow2BlockReader.open(file).use { reader ->
            val bytes = ByteArray(512) { 0x7F }
            reader.readAt(512, bytes)
            check(bytes.all { it == 0.toByte() }) { "v3 zero cluster not zero-filled" }
        }
        file.delete()
    }

    check("rejects unknown incompatible v3 features") {
        val file = fixture(version = 3, incompatibleFeatures = 1L shl 40)
        try {
            Qcow2BlockReader.open(file).close()
            error("unknown incompatible feature was accepted")
        } catch (_: Qcow2BlockReader.Qcow2Exception) { }
        file.delete()
    }

    check("rejects data-cluster offsets outside the container") {
        val file = fixture(outOfFileDataOffset = true)
        try {
            Qcow2BlockReader.open(file).use { it.readAt(32768, ByteArray(512)) }
            error("out-of-container data cluster was accepted")
        } catch (_: Qcow2BlockReader.Qcow2Exception) { }
        file.delete()
    }

    check("runs local QCOW2 read benchmark") {
        val file = fixture()
        val result = DiskIoBenchmark.run(file, "QCOW2", maxSequentialBytes = 32768L, randomSamples = 16)
        check(result.sequentialBytes == 32768L && result.randomReadCount == 16 && result.randomP95Micros > 0.0) {
            "QCOW2 benchmark returned invalid metrics"
        }
        file.delete()
    }

    check("runs local RAW read benchmark") {
        val file = File.createTempFile("jitaravm-raw-bench-", ".img")
        file.writeBytes(ByteArray(1024 * 1024) { (it and 0xFF).toByte() })
        val result = DiskIoBenchmark.run(file, "RAW", maxSequentialBytes = 512 * 1024L, randomSamples = 16)
        check(result.sequentialBytes == 512 * 1024L && result.randomReadCount == 16 && result.sequentialMiBPerSecond > 0.0) {
            "RAW benchmark returned invalid metrics"
        }
        file.delete()
    }

    check("journal overlay writes without modifying QCOW2 base") {
        val file = fixture()
        val overlayFile = File.createTempFile("jitaravm-overlay-", ".jovl").apply { delete() }
        val overlay = JournalOverlay.create(Qcow2BlockReader.open(file), overlayFile, fileSha256(file))
        val changed = ByteArray(512) { 0x33.toByte() }
        overlay.writeAt(0, changed)
        overlay.flush()
        val overlayRead = ByteArray(512)
        overlay.readAt(0, overlayRead)
        check(overlayRead.contentEquals(changed)) { "overlay did not return written bytes" }
        overlay.close()
        Qcow2BlockReader.open(file).use { base ->
            val original = ByteArray(512)
            base.readAt(0, original)
            check(original.all { it == 0x5A.toByte() }) { "base QCOW2 image was modified" }
        }
        overlayFile.delete(); file.delete()
    }

    check("journal overlay recovers persisted sectors after reopen") {
        val file = fixture()
        val overlayFile = File.createTempFile("jitaravm-overlay-reopen-", ".jovl").apply { delete() }
        JournalOverlay.create(Qcow2BlockReader.open(file), overlayFile, fileSha256(file)).use { overlay ->
            val changed = ByteArray(512) { 0x44.toByte() }
            overlay.writeAt(1024, changed)
            overlay.flush()
        }
        JournalOverlay.open(Qcow2BlockReader.open(file), overlayFile, fileSha256(file)).use { overlay ->
            val recovered = ByteArray(512)
            overlay.readAt(1024, recovered)
            check(recovered.all { it == 0x44.toByte() }) { "persisted overlay sector was not recovered" }
        }
        overlayFile.delete(); file.delete()
    }

    check("journal overlay discards incomplete trailing record") {
        val file = fixture()
        val overlayFile = File.createTempFile("jitaravm-overlay-tail-", ".jovl").apply { delete() }
        JournalOverlay.create(Qcow2BlockReader.open(file), overlayFile, fileSha256(file)).use { overlay ->
            overlay.writeAt(0, ByteArray(512) { 0x66.toByte() })
            overlay.flush()
        }
        val validSize = overlayFile.length()
        overlayFile.appendBytes(byteArrayOf(1, 2, 3, 4, 5))
        JournalOverlay.open(Qcow2BlockReader.open(file), overlayFile, fileSha256(file)).use { overlay ->
            check(overlayFile.length() == validSize) { "partial trailing record was not truncated" }
            overlay.writeAt(512, ByteArray(512) { 0x77.toByte() })
            overlay.flush()
        }
        JournalOverlay.open(Qcow2BlockReader.open(file), overlayFile, fileSha256(file)).use { overlay ->
            val first = ByteArray(512); val second = ByteArray(512)
            overlay.readAt(0, first); overlay.readAt(512, second)
            check(first.all { it == 0x66.toByte() } && second.all { it == 0x77.toByte() }) { "journal recovery after tail truncation failed" }
        }
        overlayFile.delete(); file.delete()
    }

    check("later journal records override earlier sectors") {
        val file = fixture()
        val overlayFile = File.createTempFile("jitaravm-overlay-update-", ".jovl").apply { delete() }
        JournalOverlay.create(Qcow2BlockReader.open(file), overlayFile, fileSha256(file)).use { overlay ->
            overlay.writeAt(0, ByteArray(512) { 0x11.toByte() })
            overlay.writeAt(0, ByteArray(512) { 0x22.toByte() })
            overlay.flush()
            val result = ByteArray(512)
            overlay.readAt(0, result)
            check(result.all { it == 0x22.toByte() }) { "latest record did not override prior sector" }
        }
        overlayFile.delete(); file.delete()
    }

    check("rejects overlay checksum corruption") {
        val file = fixture()
        val overlayFile = File.createTempFile("jitaravm-overlay-corrupt-", ".jovl").apply { delete() }
        JournalOverlay.create(Qcow2BlockReader.open(file), overlayFile, fileSha256(file)).use { overlay ->
            overlay.writeAt(0, ByteArray(512) { 0x31.toByte() })
            overlay.flush()
        }
        RandomAccessFile(overlayFile, "rw").use { raf ->
            raf.seek(64)
            raf.write(0x7F)
        }
        try {
            JournalOverlay.open(Qcow2BlockReader.open(file), overlayFile, fileSha256(file)).close()
            error("corrupt overlay checksum was accepted")
        } catch (_: java.io.IOException) { }
        overlayFile.delete(); file.delete()
    }

    check("rejects overlay attached to a different same-size base fingerprint") {
        val file = fixture()
        val overlayFile = File.createTempFile("jitaravm-overlay-baseid-", ".jovl").apply { delete() }
        val correctFingerprint = fileSha256(file)
        JournalOverlay.create(Qcow2BlockReader.open(file), overlayFile, correctFingerprint).use { overlay ->
            overlay.writeAt(0, ByteArray(512) { 0x5C.toByte() })
            overlay.flush()
        }
        val wrongFingerprint = correctFingerprint.copyOf().also { it[0] = (it[0].toInt() xor 0x01).toByte() }
        try {
            JournalOverlay.open(Qcow2BlockReader.open(file), overlayFile, wrongFingerprint).close()
            error("mismatched base fingerprint was accepted")
        } catch (_: java.io.IOException) { }
        overlayFile.delete(); file.delete()
    }

    check("overlay reads base bytes for untouched sectors and partial byte ranges") {
        val file = fixture()
        val overlayFile = File.createTempFile("jitaravm-overlay-partial-", ".jovl").apply { delete() }
        JournalOverlay.create(Qcow2BlockReader.open(file), overlayFile, fileSha256(file)).use { overlay ->
            overlay.writeAt(512, ByteArray(512) { 0x2A.toByte() })
            val untouched = ByteArray(32)
            overlay.readAt(0, untouched)
            check(untouched.all { it == 0x5A.toByte() }) { "untouched sectors no longer read from base" }
            val partial = ByteArray(17)
            overlay.readAt(520, partial)
            check(partial.all { it == 0x2A.toByte() }) { "partial overlay read returned incorrect bytes" }
        }
        overlayFile.delete(); file.delete()
    }

    check("overlay rejects unaligned and out-of-range writes") {
        val file = fixture()
        val overlayFile = File.createTempFile("jitaravm-overlay-range-", ".jovl").apply { delete() }
        JournalOverlay.create(Qcow2BlockReader.open(file), overlayFile, fileSha256(file)).use { overlay ->
            try {
                overlay.writeAt(1, ByteArray(512))
                error("unaligned write was accepted")
            } catch (_: java.io.IOException) { }
            try {
                overlay.writeAt(65536, ByteArray(512))
                error("out-of-range write was accepted")
            } catch (_: java.io.IOException) { }
        }
        overlayFile.delete(); file.delete()
    }

    check("overlay exclusive lock prevents concurrent writable sessions") {
        val file = fixture()
        val overlayFile = File.createTempFile("jitaravm-overlay-lock-", ".jovl").apply { delete() }
        JournalOverlay.create(Qcow2BlockReader.open(file), overlayFile, fileSha256(file)).use { first ->
            try {
                JournalOverlay.open(Qcow2BlockReader.open(file), overlayFile, fileSha256(file)).close()
                error("second writable session acquired the same overlay")
            } catch (_: java.io.IOException) { }
            first.writeAt(0, ByteArray(512) { 0x39.toByte() })
            first.flush()
        }
        JournalOverlay.open(Qcow2BlockReader.open(file), overlayFile, fileSha256(file)).use { recovered ->
            val data = ByteArray(512)
            recovered.readAt(0, data)
            check(data.all { it == 0x39.toByte() }) { "overlay did not recover after exclusive lock release" }
        }
        overlayFile.delete(); file.delete()
    }

    check("overlay zero-length read at virtual end is safe") {
        val file = fixture()
        val overlayFile = File.createTempFile("jitaravm-overlay-zero-", ".jovl").apply { delete() }
        JournalOverlay.create(Qcow2BlockReader.open(file), overlayFile, fileSha256(file)).use { overlay ->
            check(overlay.readAt(overlay.capacityBytes, ByteArray(0)) == 0) { "zero-length read did not return zero" }
        }
        overlayFile.delete(); file.delete()
    }

    check("overlay splits large writes into bounded records and recovers them") {
        val file = File.createTempFile("jitaravm-overlay-large-base-", ".img")
        file.writeBytes(ByteArray(2 * 1024 * 1024) { (it and 0xFF).toByte() })
        val overlayFile = File.createTempFile("jitaravm-overlay-large-", ".jovl").apply { delete() }
        val largeWrite = ByteArray(1024 * 1024 + 4096) { 0x6B.toByte() }
        JournalOverlay.create(RawFileDiskReader.open(file), overlayFile, fileSha256(file)).use { overlay ->
            overlay.writeAt(0, largeWrite)
            overlay.flush()
        }
        JournalOverlay.open(RawFileDiskReader.open(file), overlayFile, fileSha256(file)).use { overlay ->
            val readBack = ByteArray(largeWrite.size)
            overlay.readAt(0, readBack)
            check(readBack.contentEquals(largeWrite)) { "large multi-record write did not recover" }
        }
        overlayFile.delete(); file.delete()
    }

    check("overlay rejects a base capacity that is not sector aligned") {
        val file = File.createTempFile("jitaravm-overlay-unaligned-base-", ".img")
        file.writeBytes(ByteArray(513))
        val overlayFile = File.createTempFile("jitaravm-overlay-unaligned-", ".jovl").apply { delete() }
        try {
            JournalOverlay.create(RawFileDiskReader.open(file), overlayFile, fileSha256(file)).close()
            error("non-sector-aligned base capacity was accepted")
        } catch (_: java.io.IOException) { }
        overlayFile.delete(); file.delete()
    }

    check("RAW and QCOW2 adapters implement the unified virtual block-device contract") {
        val rawFile = File.createTempFile("jitaravm-block-interface-", ".img")
        rawFile.writeBytes(ByteArray(1024))
        RawFileDiskReader.open(rawFile).use { raw ->
            val device: com.droidwin.arm64.VirtualBlockDevice = raw
            check(device.logicalSectorSize == 512 && device.sectorCount == 2L && !device.writable) {
                "RAW adapter geometry or read-only state mismatch"
            }
            try {
                device.writeSectors(0, ByteArray(512))
                error("read-only RAW adapter accepted a write")
            } catch (_: java.io.IOException) { }
        }
        rawFile.delete()
        val qcow = fixture()
        Qcow2BlockReader.open(qcow).use { qcowReader ->
            val device: com.droidwin.arm64.VirtualBlockDevice = qcowReader
            check(device.logicalSectorSize == 512 && device.sectorCount == 128L && !device.writable) {
                "QCOW2 adapter geometry or read-only state mismatch"
            }
        }
        qcow.delete()
    }

    check("journal overlay implements writable unified block-device sector I/O") {
        val file = fixture()
        val overlayFile = File.createTempFile("jitaravm-block-device-", ".jovl").apply { delete() }
        JournalOverlay.create(Qcow2BlockReader.open(file), overlayFile, fileSha256(file)).use { overlay ->
            val device: com.droidwin.arm64.VirtualBlockDevice = overlay
            check(device.writable && device.logicalSectorSize == 512 && device.sectorCount == 128L) {
                "overlay block-device capabilities mismatch"
            }
            val written = ByteArray(2048) { (it * 7).toByte() }
            device.writeSectors(4, written)
            device.flush()
            val readback = ByteArray(2048)
            device.readSectors(4, readback)
            check(readback.contentEquals(written)) { "unified sector readback differs" }
            check(overlay.mappedExtentCount() == 1) { "contiguous write should map to one extent" }
            check(overlay.overlayReadSegments() == 1L) { "contiguous overlay data should use one coalesced read segment" }
        }
        overlayFile.delete(); file.delete()
    }

    check("extent index preserves left and right sides after an overlapping rewrite") {
        val file = fixture()
        val overlayFile = File.createTempFile("jitaravm-extent-split-", ".jovl").apply { delete() }
        JournalOverlay.create(Qcow2BlockReader.open(file), overlayFile, fileSha256(file)).use { overlay ->
            val original = ByteArray(2048) { 0x11.toByte() }
            overlay.writeAt(0, original)
            val middle = ByteArray(512) { 0x77.toByte() }
            overlay.writeAt(512, middle)
            val result = ByteArray(2048)
            overlay.readAt(0, result)
            check(result.copyOfRange(0, 512).all { it == 0x11.toByte() }) { "left extent was lost" }
            check(result.copyOfRange(512, 1024).all { it == 0x77.toByte() }) { "replacement extent was not applied" }
            check(result.copyOfRange(1024, 2048).all { it == 0x11.toByte() }) { "right extent was lost" }
            check(overlay.mappedExtentCount() == 3) { "overlapping rewrite should split into three extents" }
        }
        JournalOverlay.open(Qcow2BlockReader.open(file), overlayFile, fileSha256(file)).use { recovered ->
            val result = ByteArray(2048)
            recovered.readAt(0, result)
            check(result[0] == 0x11.toByte() && result[512] == 0x77.toByte() && result[1024] == 0x11.toByte()) {
                "split extents were not reconstructed after reopen"
            }
            check(recovered.mappedExtentCount() == 3) { "recovered extent count mismatch" }
        }
        overlayFile.delete(); file.delete()
    }

    check("RAW reader rejects non-sector-aligned capacity") {
        val file = File.createTempFile("jitaravm-raw-unaligned-", ".img")
        file.writeBytes(ByteArray(513))
        try {
            RawFileDiskReader.open(file).close()
            error("unaligned RAW capacity was accepted")
        } catch (_: java.io.IOException) { }
        file.delete()
    }

    check("benchmarks unified COW virtual block-device view") {
        val file = fixture()
        val overlayFile = File.createTempFile("jitaravm-cow-bench-", ".jovl").apply { delete() }
        JournalOverlay.create(Qcow2BlockReader.open(file), overlayFile, fileSha256(file)).use { overlay ->
            overlay.writeAt(0, ByteArray(4096) { (it and 0x7F).toByte() })
            overlay.flush()
            val result = DiskIoBenchmark.run(overlay, "QCOW2+JOVL", file.length() + overlay.overlayBytes(), 16_384L, 8)
            check(result.sequentialBytes == 16_384L && result.randomReadCount == 8 && result.sequentialMiBPerSecond > 0.0) {
                "unified COW benchmark returned invalid metrics"
            }
        }
        overlayFile.delete(); file.delete()
    }

    check("journal overlay close is idempotent and rejects subsequent access") {
        val file = File.createTempFile("jitaravm-overlay-close-", ".img")
        file.writeBytes(ByteArray(4096) { (it and 0xFF).toByte() })
        val overlayFile = File.createTempFile("jitaravm-overlay-close-", ".jovl").apply { delete() }
        val overlay = JournalOverlay.create(RawFileDiskReader.open(file), overlayFile, fileSha256(file))
        overlay.writeAt(0, ByteArray(512) { 0x5D.toByte() })
        overlay.close()
        overlay.close()
        try {
            overlay.readAt(0, ByteArray(512))
            error("closed overlay accepted a read")
        } catch (_: java.io.IOException) { }
        overlayFile.delete(); file.delete()
    }

    check("randomized overlapping writes preserve last-writer-wins bytes across recovery") {
        val sectorSize = 512
        val sectors = 128
        val baseFile = File.createTempFile("jitaravm-overlay-model-base-", ".img")
        val baseBytes = ByteArray(sectors * sectorSize) { ((it * 31 + 17) and 0xFF).toByte() }
        baseFile.writeBytes(baseBytes)
        val overlayFile = File.createTempFile("jitaravm-overlay-model-", ".jovl").apply { delete() }
        val expected = baseBytes.copyOf()
        val random = Random(0x4A495441L)
        var overlay = JournalOverlay.create(RawFileDiskReader.open(baseFile), overlayFile, fileSha256(baseFile))

        repeat(240) { operation ->
            val lba = random.nextInt(sectors)
            val sectorCount = 1 + random.nextInt(minOf(8, sectors - lba))
            val payload = ByteArray(sectorCount * sectorSize).also { random.nextBytes(it) }
            overlay.writeSectors(lba.toLong(), payload)
            payload.copyInto(expected, lba * sectorSize)

            if (operation % 17 == 0) {
                val probeLba = random.nextInt(sectors)
                val probeCount = minOf(3, sectors - probeLba)
                val probe = ByteArray(probeCount * sectorSize)
                overlay.readSectors(probeLba.toLong(), probe)
                val expectedProbe = expected.copyOfRange(probeLba * sectorSize, (probeLba + probeCount) * sectorSize)
                check(probe.contentEquals(expectedProbe)) { "random operation $operation produced an incorrect readback" }
            }

            if (operation > 0 && operation % 60 == 0) {
                overlay.flush()
                overlay.close()
                overlay = JournalOverlay.open(RawFileDiskReader.open(baseFile), overlayFile, fileSha256(baseFile))
            }
        }
        overlay.flush()
        overlay.close()
        JournalOverlay.open(RawFileDiskReader.open(baseFile), overlayFile, fileSha256(baseFile)).use { recovered ->
            val entireDisk = ByteArray(sectors * sectorSize)
            recovered.readSectors(0, entireDisk)
            check(entireDisk.contentEquals(expected)) { "final recovered image differs from the reference model" }
        }
        overlayFile.delete(); baseFile.delete()
    }

    check("Native RAW JNI adapter handles unaligned byte reads using bounded sector requests") {
        val source = ByteArray(3 * 1024 * 1024) { ((it * 13 + 5) and 0xFF).toByte() }
        val api = MemoryNativeBlockApi(source)
        val device = NativeRawBlockDevice(1L, source.size.toLong(), 512, false, api)
        val output = ByteArray(2 * 1024 * 1024 + 731)
        val bytesRead = device.readAt(37L, output, 0, output.size)
        check(bytesRead == output.size) { "native adapter returned the wrong read length" }
        check(output.contentEquals(source.copyOfRange(37, 37 + output.size))) { "unaligned / multi-call read content mismatch" }
        check(api.maxReadBytes <= 1024 * 1024 && api.readCalls >= 3) { "native reads were not split into bounded transfers" }
        device.close()
    }

    check("Native RAW JNI adapter enforces capacity, reports native errors, and closes once") {
        val source = ByteArray(4096) { (it and 0xFF).toByte() }
        val api = MemoryNativeBlockApi(source)
        val device = NativeRawBlockDevice(1L, source.size.toLong(), 512, false, api)
        try {
            device.readAt(4095L, ByteArray(2))
            error("out-of-range native read was accepted")
        } catch (_: java.io.IOException) { }
        api.failNextRead = true
        try {
            device.readAt(0L, ByteArray(512))
            error("injected native failure was ignored")
        } catch (error: java.io.IOException) {
            check(error.message?.contains("injected read fault") == true) { "native error detail was lost" }
        }
        device.close()
        device.close()
        check(api.closeCalls == 1) { "native handle was closed more than once" }
        try {
            device.readAt(0L, ByteArray(512))
            error("closed native device accepted a read")
        } catch (_: java.io.IOException) { }
    }

    println("Storage reader/benchmark/overlay tests: $passed passed")
}
