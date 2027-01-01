package com.droidwin.arm64

import android.content.Context
import android.net.Uri
import android.os.StatFs
import android.os.CancellationSignal
import java.io.BufferedInputStream
import java.io.BufferedOutputStream
import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.security.MessageDigest
import java.util.UUID
import org.json.JSONObject

/** Local, app-private repository for managed virtual disks. */
object DiskDepotRepository {
    data class ImportResult(
        val diskId: String,
        val file: File,
        val sizeBytes: Long,
        val sha256: String
    )

    data class VerificationResult(
        val valid: Boolean,
        val bytesRead: Long,
        val actualSha256: String,
        val expectedSha256: String,
        val message: String
    )

    data class ExportResult(
        val bytesWritten: Long,
        val sha256: String,
        val fileName: String
    )

    data class OverlayInfo(
        val overlayId: String,
        val overlayPath: String,
        val basePath: String,
        val baseFileName: String,
        val baseFormat: String,
        val capacityBytes: Long,
        val overlayBytes: Long,
        val createdAtEpochMs: Long
    )

    fun root(context: Context): File = File(context.filesDir, "disk_depot")
    fun managedDisks(context: Context): File = File(root(context), "disks")
    private fun staging(context: Context): File = File(root(context), "staging")

    fun usedBytes(context: Context): Long {
        val base = root(context)
        if (!base.exists()) return 0L
        return base.walkTopDown().filter { it.isFile && !it.path.contains("${File.separator}cache${File.separator}") }.sumOf { it.length() }
    }

    fun availableBytes(context: Context): Long = StatFs(context.filesDir.absolutePath).availableBytes

    /** Removes abandoned import transactions left by a process death. Recent transactions are preserved. */
    fun cleanupStaleStaging(context: Context, maxAgeMs: Long = 24L * 60L * 60L * 1000L): Int {
        val root = staging(context)
        if (!root.isDirectory) return 0
        val cutoff = System.currentTimeMillis() - maxAgeMs.coerceAtLeast(60_000L)
        var removed = 0
        root.listFiles().orEmpty().forEach { entry ->
            if (entry.lastModified() < cutoff && entry.deleteRecursively()) removed++
        }
        return removed
    }

    /**
     * Removes only abandoned temporary/orphan overlay transaction files. A committed
     * overlay is retained only when both its .jovl payload and .json manifest exist.
     */
    fun cleanupStaleOverlays(context: Context, maxAgeMs: Long = 24L * 60L * 60L * 1000L): Int {
        val directory = File(root(context), "overlays")
        if (!directory.isDirectory) return 0
        val cutoff = System.currentTimeMillis() - maxAgeMs.coerceAtLeast(60_000L)
        var removed = 0
        directory.listFiles().orEmpty().forEach { file ->
            if (!file.isFile || file.lastModified() >= cutoff) return@forEach
            val name = file.name
            val orphan = when {
                name.endsWith(".tmp") -> true
                name.endsWith(".jovl") -> !File(directory, "${name.removeSuffix(".jovl")}.json").isFile
                name.endsWith(".json") -> !File(directory, "${name.removeSuffix(".json")}.jovl").isFile
                else -> false
            }
            if (orphan && file.delete()) removed++
        }
        return removed
    }

    /**
     * Copies a SAF URI into app-private storage, hashes while streaming, fsyncs,
     * writes the manifest inside a staging directory, then atomically renames
     * the directory on the same filesystem. The source document is never deleted.
     */
    fun import(
        context: Context,
        uri: Uri,
        originalName: String,
        declaredSize: Long,
        detectedFormat: String = originalName.substringAfterLast('.', "IMG").uppercase(),
        validationState: String = DiskImage.VALIDATION_UNCHECKED,
        inspectionNote: String? = null,
        cancellationSignal: CancellationSignal? = null,
        onProgress: (copied: Long, total: Long) -> Unit = { _, _ -> }
    ): ImportResult {
        cancellationSignal?.throwIfCanceled()
        val id = UUID.randomUUID().toString()
        val stageRoot = staging(context)
        val stageTransaction = File(stageRoot, id)
        val disksRoot = managedDisks(context)
        val committedDir = File(disksRoot, id)
        if (!stageRoot.exists() && !stageRoot.mkdirs()) error("无法创建磁盘仓临时目录")
        if (!disksRoot.exists() && !disksRoot.mkdirs()) error("无法创建磁盘仓目录")
        if (declaredSize > 0L) {
            val available = availableBytes(context)
            if (declaredSize > available - (available / 20L)) {
                error("内部存储空间不足：需要约 ${declaredSize} bytes，可用 ${available} bytes")
            }
        }
        if (!stageTransaction.mkdirs()) error("无法创建本次导入事务目录")

        val safeName = sanitizeFileName(originalName)
        val stagedFile = File(stageTransaction, safeName)
        val finalFile = File(committedDir, safeName)
        val digest = MessageDigest.getInstance("SHA-256")
        var copied = 0L

        try {
            val descriptor = context.contentResolver.openAssetFileDescriptor(uri, "r", cancellationSignal)
                ?: error("无法通过 SAF 打开镜像文件")
            try {
                descriptor.createInputStream().use { source ->
                    BufferedInputStream(source, 1024 * 1024).use { bufferedInput ->
                        FileOutputStream(stagedFile).use { fileOutput ->
                            BufferedOutputStream(fileOutput, 1024 * 1024).use { output ->
                                val buffer = ByteArray(1024 * 1024)
                                while (true) {
                                    cancellationSignal?.throwIfCanceled()
                                    val count = bufferedInput.read(buffer)
                                    if (count < 0) break
                                    output.write(buffer, 0, count)
                                    digest.update(buffer, 0, count)
                                    copied += count
                                    if (declaredSize > 0L && copied > declaredSize) {
                                        error("来源文件实际内容超过 Provider 声明大小，已中止导入")
                                    }
                                    // Keep a reserve even when Provider reports an incorrect or unknown size.
                                    val remainingExpected = if (declaredSize > 0L) (declaredSize - copied).coerceAtLeast(0L) else 0L
                                    val reserve = 32L * 1024L * 1024L
                                    if (availableBytes(context) < remainingExpected + reserve) {
                                        error("磁盘仓剩余空间不足（保留 32 MiB 安全空间），已中止导入")
                                    }
                                    onProgress(copied, declaredSize)
                                }
                                output.flush()
                                fileOutput.fd.sync()
                            }
                        }
                    }
                }
            } finally {
                try { descriptor.close() } catch (_: Exception) { }
            }
            if (copied <= 0L) error("镜像文件为空")
            if (declaredSize > 0L && copied != declaredSize) {
                error("导入大小不一致：预期 $declaredSize bytes，实际 $copied bytes")
            }

            val hash = digest.digest().joinToString("") { byte -> "%02x".format(byte.toInt() and 0xFF) }
            val manifest = JSONObject().apply {
                put("schema_version", 2)
                put("disk_id", id)
                put("file_name", safeName)
                put("format", detectedFormat)
                put("validation", validationState)
                put("inspection_note", inspectionNote ?: "")
                put("size_bytes", copied)
                put("sha256", hash)
                put("storage_mode", DiskImage.STORAGE_MANAGED)
                put("storage_tier", "app_internal")
                put("source_uri", uri.toString())
                put("created_at_epoch_ms", System.currentTimeMillis())
                put("last_verified_epoch_ms", System.currentTimeMillis())
            }
            val manifestFile = File(stageTransaction, "manifest.json")
            FileOutputStream(manifestFile).use { stream ->
                stream.write(manifest.toString(2).toByteArray(Charsets.UTF_8))
                stream.fd.sync()
            }
            if (!stageTransaction.renameTo(committedDir)) {
                error("无法将完整镜像事务安全提交到磁盘仓")
            }
            return ImportResult(id, finalFile, copied, hash)
        } catch (error: Throwable) {
            stageTransaction.deleteRecursively()
            throw error
        }
    }

    /**
     * Exports a managed image to a user-selected SAF destination. The source remains in
     * DiskDepot. The copied bytes are hashed again so an altered source is not reported
     * as a successful backup.
     */
    fun exportManaged(
        context: Context,
        managedPath: String?,
        destination: Uri,
        cancellationSignal: CancellationSignal? = null,
        onProgress: (written: Long, total: Long) -> Unit = { _, _ -> }
    ): ExportResult {
        cancellationSignal?.throwIfCanceled()
        val sourceFile = resolveManagedFile(context, managedPath)
        val manifest = JSONObject(File(sourceFile.parentFile, "manifest.json").readText(Charsets.UTF_8))
        val expectedHash = manifest.optString("sha256", "")
        val expectedSize = manifest.optLong("size_bytes", -1L)
        if (expectedHash.length != 64 || !expectedHash.all { it.isDigit() || it.lowercaseChar() in 'a'..'f' }) {
            error("磁盘仓 Manifest 缺少有效 SHA-256，拒绝导出未验证副本")
        }

        val digest = MessageDigest.getInstance("SHA-256")
        var written = 0L
        val output = context.contentResolver.openOutputStream(destination, "w")
            ?: error("无法打开导出目标")
        try {
            sourceFile.inputStream().buffered(1024 * 1024).use { input ->
                BufferedOutputStream(output, 1024 * 1024).use { bufferedOutput ->
                    val buffer = ByteArray(1024 * 1024)
                    while (true) {
                        cancellationSignal?.throwIfCanceled()
                        val count = input.read(buffer)
                        if (count < 0) break
                        bufferedOutput.write(buffer, 0, count)
                        digest.update(buffer, 0, count)
                        written += count
                        onProgress(written, expectedSize)
                    }
                    bufferedOutput.flush()
                }
            }
        } catch (error: Throwable) {
            try { output.close() } catch (_: Exception) { }
            throw error
        }

        val actualHash = digest.digest().joinToString("") { byte -> "%02x".format(byte.toInt() and 0xFF) }
        if (expectedSize >= 0L && written != expectedSize) error("导出大小不一致：预期 $expectedSize bytes，实际 $written bytes")
        if (!actualHash.equals(expectedHash, ignoreCase = true)) error("导出内容 SHA-256 与磁盘仓 Manifest 不一致")
        return ExportResult(written, actualHash, sourceFile.name)
    }

    /** Rebuilds missing app index entries from committed manifests after a restart. */
    fun scanManagedDisks(context: Context): List<DiskImage> {
        val root = managedDisks(context)
        if (!root.isDirectory) return emptyList()
        return root.listFiles().orEmpty().mapNotNull { folder ->
            try {
                val manifestFile = File(folder, "manifest.json")
                if (!manifestFile.isFile) return@mapNotNull null
                val manifest = JSONObject(manifestFile.readText(Charsets.UTF_8))
                val fileName = manifest.optString("file_name")
                val folderRoot = folder.canonicalFile
                val diskFile = File(folder, fileName).canonicalFile
                if (!diskFile.path.startsWith(folderRoot.path + File.separator)) return@mapNotNull null
                if (!diskFile.isFile || !diskFile.canRead()) return@mapNotNull null
                DiskImage(
                    id = manifest.optString("disk_id", folder.name),
                    uri = manifest.optString("source_uri", ""),
                    fileName = fileName,
                    alias = fileName,
                    sizeBytes = diskFile.length(),
                    format = manifest.optString("format", fileName.substringAfterLast('.', "IMG").uppercase()),
                    storageMode = DiskImage.STORAGE_MANAGED,
                    managedPath = diskFile.absolutePath,
                    sha256 = manifest.optString("sha256", "").takeIf { it.isNotBlank() },
                    validation = manifest.optString("validation", DiskImage.VALIDATION_EXTENSION_ONLY),
                    inspectionNote = manifest.optString("inspection_note", "").takeIf { it.isNotBlank() }
                )
            } catch (_: Exception) {
                null
            }
        }
    }

    /** Re-hashes a managed image and compares it with its committed manifest. */
    fun verifyManaged(context: Context, managedPath: String?): VerificationResult {
        if (managedPath.isNullOrBlank()) error("缺少磁盘路径")
        val file = resolveManagedFile(context, managedPath)
        val folder = file.parentFile?.canonicalFile ?: error("磁盘目录无效")
        val manifestFile = File(folder, "manifest.json")
        if (!manifestFile.isFile) error("缺少磁盘 Manifest")
        val manifest = JSONObject(manifestFile.readText(Charsets.UTF_8))
        if (manifest.optString("file_name") != file.name) error("Manifest 文件名与实际文件不一致")
        val expectedSize = manifest.optLong("size_bytes", -1L)
        val expectedHash = manifest.optString("sha256", "")
        if (expectedHash.length != 64 || !expectedHash.all { it.isDigit() || it.lowercaseChar() in 'a'..'f' }) {
            error("Manifest 中没有有效 SHA-256")
        }
        val digest = MessageDigest.getInstance("SHA-256")
        var read = 0L
        file.inputStream().buffered(1024 * 1024).use { input ->
            val buffer = ByteArray(1024 * 1024)
            while (true) {
                val count = input.read(buffer)
                if (count < 0) break
                digest.update(buffer, 0, count)
                read += count
            }
        }
        val actualHash = digest.digest().joinToString("") { byte -> "%02x".format(byte.toInt() and 0xFF) }
        val sizeMatches = expectedSize < 0L || expectedSize == read
        val hashMatches = actualHash.equals(expectedHash, ignoreCase = true)
        val valid = sizeMatches && hashMatches
        return VerificationResult(
            valid = valid,
            bytesRead = read,
            actualSha256 = actualHash,
            expectedSha256 = expectedHash,
            message = when {
                !sizeMatches -> "文件长度与 Manifest 不一致"
                !hashMatches -> "SHA-256 不匹配，文件可能已被修改或损坏"
                else -> "文件长度与 SHA-256 均匹配"
            }
        )
    }

    /**
     * Creates a Jitara append-only COW sidecar for a managed RAW or standalone QCOW2 base.
     * The base is re-hashed before creation; the sidecar header is bound to the exact SHA-256.
     * Dev 0.9.9 exposes this VirtualBlockDevice through JNI as a writable Rust BlockDevice for Guest NVMe attachment.
     */
    fun createOverlay(context: Context, managedPath: String?): OverlayInfo {
        val baseFile = resolveManagedFile(context, managedPath)
        val baseFolder = baseFile.parentFile ?: error("基础镜像目录无效")
        val baseManifest = JSONObject(File(baseFolder, "manifest.json").readText(Charsets.UTF_8))
        val format = baseManifest.optString("format", baseFile.extension).uppercase()
        if (format !in setOf("RAW", "IMG", "BIN", "QCOW2")) {
            error("当前写入层仅支持 RAW/IMG/BIN 和受支持子集的 QCOW2")
        }
        val verification = verifyManaged(context, baseFile.absolutePath)
        if (!verification.valid) error("基础镜像 SHA-256 校验失败：${verification.message}")
        val fingerprint = hexToBytes(verification.actualSha256)
        val base = openReadableBase(baseFile, format)
        val overlayRoot = File(root(context), "overlays")
        if (!overlayRoot.exists() && !overlayRoot.mkdirs()) {
            base.close()
            error("无法创建写入层目录")
        }
        val id = UUID.randomUUID().toString()
        val stagingDisk = File(overlayRoot, "$id.jovl.tmp")
        val finalDisk = File(overlayRoot, "$id.jovl")
        val stagingManifest = File(overlayRoot, "$id.json.tmp")
        val finalManifest = File(overlayRoot, "$id.json")
        val createdAt = System.currentTimeMillis()
        try {
            JournalOverlay.create(base, stagingDisk, fingerprint).use { it.flush() }
            if (!stagingDisk.renameTo(finalDisk)) error("无法提交写入层文件")
            val manifest = JSONObject().apply {
                put("schema_version", 1)
                put("overlay_id", id)
                put("overlay_format", "JITARA_JOURNAL_COW_V1")
                put("overlay_file", finalDisk.name)
                put("base_managed_path", baseFile.canonicalPath)
                put("base_file_name", baseFile.name)
                put("base_format", format)
                put("base_sha256", verification.actualSha256)
                put("base_file_size_bytes", baseFile.length())
                put("base_file_modified_at_ms", baseFile.lastModified())
                put("virtual_size_bytes", baseFileCapacity(baseFile, format))
                put("created_at_epoch_ms", createdAt)
            }
            FileOutputStream(stagingManifest).use { output ->
                output.write(manifest.toString(2).toByteArray(Charsets.UTF_8))
                output.fd.sync()
            }
            if (!stagingManifest.renameTo(finalManifest)) error("无法提交写入层清单")
            return OverlayInfo(id, finalDisk.absolutePath, baseFile.canonicalPath, baseFile.name, format,
                manifest.optLong("virtual_size_bytes"), finalDisk.length(), createdAt)
        } catch (error: Throwable) {
            stagingDisk.delete()
            finalDisk.delete()
            stagingManifest.delete()
            finalManifest.delete()
            if (error is IOException) throw error
            throw IOException(error.localizedMessage ?: "创建写入层失败", error)
        }
    }

    /** Lists committed overlay sidecars; invalid or orphaned records are omitted. */
    fun listOverlays(context: Context): List<OverlayInfo> {
        val overlayRoot = File(root(context), "overlays")
        if (!overlayRoot.isDirectory) return emptyList()
        return overlayRoot.listFiles { file -> file.isFile && file.name.endsWith(".json") }.orEmpty()
            .mapNotNull { manifestFile ->
                try {
                    val manifest = JSONObject(manifestFile.readText(Charsets.UTF_8))
                    val overlayName = manifest.optString("overlay_file")
                    val overlayFile = File(overlayRoot, overlayName).canonicalFile
                    if (overlayFile.parentFile != overlayRoot.canonicalFile || !overlayFile.isFile) return@mapNotNull null
                    OverlayInfo(
                        overlayId = manifest.optString("overlay_id", manifestFile.nameWithoutExtension),
                        overlayPath = overlayFile.absolutePath,
                        basePath = manifest.optString("base_managed_path"),
                        baseFileName = manifest.optString("base_file_name", "基础镜像"),
                        baseFormat = manifest.optString("base_format", "UNKNOWN"),
                        capacityBytes = manifest.optLong("virtual_size_bytes", 0L),
                        overlayBytes = overlayFile.length(),
                        createdAtEpochMs = manifest.optLong("created_at_epoch_ms", 0L)
                    )
                } catch (_: Exception) { null }
            }.sortedByDescending { it.createdAtEpochMs }
    }

    /** Reopens the base and scans every journal record/checksum without changing either file. */
    fun verifyOverlay(context: Context, overlayPath: String): String {
        val (overlayFile, manifest) = resolveOverlay(context, overlayPath)
        val basePath = manifest.optString("base_managed_path")
        val baseFile = resolveManagedFile(context, basePath)
        val expectedHash = manifest.optString("base_sha256")
        val verification = verifyManaged(context, baseFile.absolutePath)
        if (!verification.valid || !verification.actualSha256.equals(expectedHash, true)) {
            error("基础镜像与写入层绑定的 SHA-256 不匹配")
        }
        val fingerprint = hexToBytes(expectedHash)
        val format = manifest.optString("base_format")
        val base = openReadableBase(baseFile, format)
        JournalOverlay.open(base, overlayFile, fingerprint).use { overlay ->
            val first = ByteArray(minOf(512L, overlay.capacityBytes).toInt())
            overlay.readAt(0L, first)
            return "写入层日志及所有完整记录校验通过\n基础镜像：${baseFile.name}\n格式：$format\n虚拟容量：${manifest.optLong("virtual_size_bytes")} bytes\n写入层大小：${overlayFile.length()} bytes\n基础镜像 SHA-256 已匹配\n注意：本项只验证 COW 日志完整性；请在写入层卡片运行 Guest NVMe 自测验证 PRP DMA 读取路径。"
        }
    }

    /**
     * Opens a managed disk through the real Kotlin block-reader path. When an overlay
     * is supplied, its base path and SHA-256 identity are checked before the journal is
     * mounted. The returned reader owns its underlying file channels and must be closed.
     * Dev 0.9.9 passes this interface through JniVirtualBlockDevice to the native Guest NVMe BlockDevice.
     */
    fun openManagedReadableDisk(
        context: Context,
        managedPath: String?,
        overlayPath: String? = null
    ): VirtualBlockDevice {
        val baseFile = resolveManagedFile(context, managedPath)
        val baseManifest = JSONObject(File(baseFile.parentFile, "manifest.json").readText(Charsets.UTF_8))
        val format = baseManifest.optString("format", baseFile.extension).uppercase()
        if (overlayPath.isNullOrBlank()) return openReadableBase(baseFile, format)

        val (overlayFile, overlayManifest) = resolveOverlay(context, overlayPath)
        val canonicalBase = baseFile.canonicalPath
        if (overlayManifest.optString("base_managed_path") != canonicalBase) {
            throw IOException("该写入层不属于当前基础镜像")
        }
        val expectedBaseHash = baseManifest.optString("sha256")
        val overlayBaseHash = overlayManifest.optString("base_sha256")
        if (expectedBaseHash.isBlank() || !expectedBaseHash.equals(overlayBaseHash, ignoreCase = true)) {
            throw IOException("磁盘仓 Manifest 与写入层基础镜像指纹不一致")
        }

        // Avoid re-hashing a multi-GB image on every open when its private managed file
        // size and mtime still match the values recorded after a full SHA-256 check.
        val recordedSize = overlayManifest.optLong("base_file_size_bytes", -1L)
        val recordedModified = overlayManifest.optLong("base_file_modified_at_ms", -1L)
        val metadataUnchanged = recordedSize == baseFile.length() && recordedModified == baseFile.lastModified()
        val actualFingerprint = if (metadataUnchanged) {
            hexToBytes(expectedBaseHash)
        } else {
            val verification = verifyManaged(context, canonicalBase)
            if (!verification.valid || !verification.actualSha256.equals(overlayBaseHash, ignoreCase = true)) {
                throw IOException("基础镜像已变化，且 SHA-256 与写入层不匹配")
            }
            hexToBytes(verification.actualSha256)
        }
        val base = openReadableBase(baseFile, format)
        return try {
            JournalOverlay.open(base, overlayFile, actualFingerprint)
        } catch (error: Throwable) {
            // JournalOverlay.open takes ownership and closes base on failure.
            throw error
        }
    }

    fun hasOverlaysForBase(context: Context, managedPath: String?): Boolean {
        if (managedPath.isNullOrBlank()) return false
        val canonical = try { File(managedPath).canonicalPath } catch (_: Exception) { return false }
        return listOverlays(context).any { it.basePath == canonical }
    }

    fun deleteOverlay(context: Context, overlayPath: String?): Boolean {
        if (overlayPath.isNullOrBlank()) return false
        val pair = try { resolveOverlay(context, overlayPath) } catch (_: Exception) { return false }
        val manifestFile = File(pair.first.parentFile, "${pair.second.optString("overlay_id")}.json")
        // Do not unlink a COW journal while a VM/diagnostic session owns its exclusive lock.
        val channel = try {
            java.nio.channels.FileChannel.open(pair.first.toPath(), java.nio.file.StandardOpenOption.WRITE)
        } catch (_: Exception) { return false }
        val lock = try {
            channel.tryLock()
        } catch (_: java.nio.channels.OverlappingFileLockException) {
            null
        } catch (_: Exception) {
            null
        }
        if (lock == null) {
            try { channel.close() } catch (_: Exception) { }
            return false
        }
        return try {
            val diskDeleted = pair.first.delete()
            if (!diskDeleted) false else if (manifestFile.exists()) manifestFile.delete() else true
        } finally {
            try { lock.release() } catch (_: Exception) { }
            try { channel.close() } catch (_: Exception) { }
        }
    }

    private fun resolveOverlay(context: Context, overlayPath: String): Pair<File, JSONObject> {
        val overlayRoot = File(root(context), "overlays").canonicalFile
        val file = File(overlayPath).canonicalFile
        if (file.parentFile != overlayRoot || !file.name.endsWith(".jovl") || !file.isFile) {
            error("写入层文件不在 DiskDepot 管理目录内")
        }
        val manifestFile = File(overlayRoot, "${file.nameWithoutExtension}.json")
        if (!manifestFile.isFile) error("缺少写入层 Manifest")
        val manifest = JSONObject(manifestFile.readText(Charsets.UTF_8))
        if (manifest.optString("overlay_file") != file.name || manifest.optString("overlay_id") != file.nameWithoutExtension) {
            error("写入层 Manifest 与实际文件不匹配")
        }
        return file to manifest
    }

    /** Opens the unified guest-visible block-device contract consumed by JNI Guest NVMe attachment. */
    fun openManagedBlockDevice(
        context: Context,
        managedPath: String?,
        overlayPath: String? = null
    ): VirtualBlockDevice = openManagedReadableDisk(context, managedPath, overlayPath)

    /** Opens a DiskDepot-managed RAW/IMG/BIN through the Rust/JNI positioned-I/O backend.
     * The backend duplicates the descriptor and keeps the base image read-only.
     * This validates the native block ABI; it is not a Guest NVMe attachment.
     */
    fun openManagedNativeRawBlockDevice(context: Context, managedPath: String?): NativeRawBlockDevice {
        val file = resolveManagedFile(context, managedPath)
        val manifest = JSONObject(File(file.parentFile, "manifest.json").readText(Charsets.UTF_8))
        val format = manifest.optString("format", file.extension).uppercase()
        if (format !in setOf("RAW", "IMG", "BIN")) {
            throw IOException("Native RAW 后端仅支持 RAW/IMG/BIN；当前格式为 $format")
        }
        return NativeRawBlockDevice.openReadOnly(file)
    }

    private fun openReadableBase(file: File, format: String): VirtualBlockDevice = when (format.uppercase()) {
        "RAW", "IMG", "BIN" -> RawFileDiskReader.open(file)
        "QCOW2" -> Qcow2BlockReader.open(file)
        else -> error("尚无 $format 的虚拟磁盘读取后端")
    }

    private fun baseFileCapacity(file: File, format: String): Long = openReadableBase(file, format).use { it.capacityBytes }

    private fun hexToBytes(hex: String): ByteArray {
        if (hex.length != 64 || !hex.all { it.isDigit() || it.lowercaseChar() in 'a'..'f' }) error("基础镜像 SHA-256 无效")
        return ByteArray(32) { index -> hex.substring(index * 2, index * 2 + 2).toInt(16).toByte() }
    }

    /** Only delete files whose canonical path is inside this app's DiskDepot. */
    fun deleteManaged(context: Context, managedPath: String?): Boolean {
        if (managedPath.isNullOrBlank()) return false
        if (hasOverlaysForBase(context, managedPath)) return false
        val file = try { resolveManagedFile(context, managedPath) } catch (_: Exception) { return false }
        val diskFolder = file.parentFile?.canonicalFile ?: return false
        if (!File(diskFolder, "manifest.json").isFile) return false
        return diskFolder.deleteRecursively()
    }

    private fun resolveManagedFile(context: Context, managedPath: String?): File {
        if (managedPath.isNullOrBlank()) error("缺少磁盘路径")
        val depot = managedDisks(context).canonicalFile
        val file = File(managedPath).canonicalFile
        if (!file.path.startsWith(depot.path + File.separator)) error("磁盘文件不在 DiskDepot 管理目录内")
        val folder = file.parentFile?.canonicalFile ?: error("磁盘目录无效")
        if (folder.parentFile?.canonicalFile != depot) error("磁盘目录层级无效")
        if (!File(folder, "manifest.json").isFile) error("缺少磁盘 Manifest")
        if (!file.isFile || !file.canRead()) error("磁盘文件不存在或不可读")
        return file
    }

    private fun sanitizeFileName(name: String): String {
        val clean = name.substringAfterLast('/').substringAfterLast('\\')
            .replace(Regex("[^A-Za-z0-9._ -]"), "_")
            .trim().trim('.')
        return clean.ifBlank { "disk.img" }.take(120)
    }
}
