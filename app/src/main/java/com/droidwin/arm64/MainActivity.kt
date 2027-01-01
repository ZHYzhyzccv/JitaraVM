package com.droidwin.arm64

import android.app.Activity
import android.app.AlertDialog
import android.app.ProgressDialog
import android.content.Intent
import android.content.ClipboardManager
import android.content.ClipData
import android.database.Cursor
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.net.Uri
import android.os.Bundle
import android.os.CancellationSignal
import android.os.OperationCanceledException
import android.os.ParcelFileDescriptor
import android.provider.OpenableColumns
import android.view.Gravity
import android.view.View
import android.widget.*
import java.io.File
import java.text.DecimalFormat
import java.util.concurrent.Executors

/**
 * JitaraVM Android workbench. This is an incremental Stage1D evolution:
 * the existing Native JIT diagnostics are preserved and DiskDepot adds
 * app-private managed virtual-disk imports. Windows boot is not implemented yet.
 */
class MainActivity : Activity() {
    companion object {
        private const val PICK_IMAGE_REQUEST = 7101
        private const val EXPORT_DISK_REQUEST = 7102
        // Keep the Stage1D preference namespace so existing image entries migrate in place.
        private const val PREFS = "droidwin_preferences"
        private const val PREF_IMAGES = "disk_images"
        private const val PREF_SELECTED = "selected_image"
        private const val GITHUB_REPOSITORY_DESCRIPTION = "Experimental Android ARM64 full-system software VM exploring ARM64-to-ARM64 native JIT, software MMU, virtual UEFI/devices, and local Windows 10/11 ARM64 support—without root, KVM, or QEMU TCG. Early-stage: Windows boot is not implemented yet."
        private val SUPPORTED_DISK_EXTENSIONS = setOf(
            "img", "raw", "bin", "qcow", "qcow2", "qed", "vhd", "vhdx",
            "vdi", "vmdk", "bochs", "cloop", "dmg", "hdd", "vpc", "iso"
        )
    }

    private val ioExecutor = Executors.newSingleThreadExecutor()
    private val images = mutableListOf<DiskImage>()
    private var selectedImageId: String? = null
    private var pendingImportToDepot = false
    private var pendingExportDiskId: String? = null
    @Volatile private var activeCancellationSignal: CancellationSignal? = null
    private var memoryMb = 2048
    private var cpuCount = 4
    private var displayResolution = "1280 × 720"
    private var performanceMode = "平衡"

    private lateinit var imageListContainer: LinearLayout
    private lateinit var overlayListContainer: LinearLayout
    private lateinit var logView: TextView
    private lateinit var engineStatusView: TextView
    private lateinit var selectedSummaryView: TextView
    private lateinit var diskDepotSummaryView: TextView
    private lateinit var keyboardContainer: LinearLayout
    private lateinit var guestDisplay: GuestDisplayView
    private lateinit var imageSection: LinearLayout
    private lateinit var rootContent: LinearLayout

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.statusBarColor = 0xFFF6F7F8.toInt()
        window.navigationBarColor = 0xFFF6F7F8.toInt()
        @Suppress("DEPRECATION")
        window.decorView.systemUiVisibility = View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR or View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR
        DiskDepotRepository.cleanupStaleStaging(this)
        DiskDepotRepository.cleanupStaleOverlays(this)
        loadPreferences()
        buildScreen()
        refreshImages()
        refreshNativeStatus()
        appendLog("JitaraVM 已启动。Stage1D Native JIT 测试能力已保留；完整 Windows 启动链仍在研发中。")
    }

    override fun onDestroy() {
        activeCancellationSignal?.cancel()
        super.onDestroy()
        ioExecutor.shutdown()
    }

    private fun loadPreferences() {
        val prefs = getSharedPreferences(PREFS, MODE_PRIVATE)
        images.clear()
        images.addAll(DiskImage.decode(prefs.getString(PREF_IMAGES, "[]") ?: "[]"))
        var recovered = false
        DiskDepotRepository.scanManagedDisks(this).forEach { disk ->
            if (images.none { it.isManaged && it.managedPath == disk.managedPath }) {
                images.add(disk)
                recovered = true
            }
        }
        selectedImageId = prefs.getString(PREF_SELECTED, null)
        if (selectedImageId == null && images.isNotEmpty()) selectedImageId = images.first().id
        memoryMb = prefs.getInt("memory_mb", 2048)
        cpuCount = prefs.getInt("cpu_count", 4)
        displayResolution = prefs.getString("resolution", "1280 × 720") ?: "1280 × 720"
        performanceMode = prefs.getString("performance", "平衡") ?: "平衡"
        if (recovered || prefs.getString(PREF_IMAGES, null) == null) savePreferences()
    }

    private fun savePreferences() {
        getSharedPreferences(PREFS, MODE_PRIVATE).edit()
            .putString(PREF_IMAGES, DiskImage.encode(images))
            .putString(PREF_SELECTED, selectedImageId)
            .putInt("memory_mb", memoryMb)
            .putInt("cpu_count", cpuCount)
            .putString("resolution", displayResolution)
            .putString("performance", performanceMode)
            .apply()
    }

    private fun buildScreen() {
        val outer = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(0xFFF4F5F7.toInt())
        }
        val scroll = ScrollView(this).apply {
            isFillViewport = true
            clipToPadding = false
            setPadding(dp(16), dp(10), dp(16), dp(26))
        }
        rootContent = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        scroll.addView(rootContent)
        outer.addView(scroll, LinearLayout.LayoutParams(-1, 0, 1f))
        setContentView(outer)

        val header = horizontal().apply {
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(2), dp(10), dp(2), dp(16))
        }
        val logo = ImageView(this).apply {
            setImageResource(R.drawable.jitaravm_logo)
            contentDescription = "JitaraVM 官方芯片与动态指令轨道标志"
            scaleType = ImageView.ScaleType.FIT_CENTER
        }
        header.addView(logo, LinearLayout.LayoutParams(dp(58), dp(58)))
        val brandText = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(11), 0, 0, 0)
        }
        brandText.addView(label("JitaraVM", 27f, 0xFF242A31.toInt(), true))
        brandText.addView(label("NATIVE ARM64  ·  DYNAMIC BINARY TRANSLATION", 9f, 0xFF707983.toInt(), true).apply {
            letterSpacing = 0.08f
            setPadding(0, dp(3), 0, 0)
        })
        header.addView(brandText, LinearLayout.LayoutParams(0, -2, 1f))
        rootContent.addView(header)

        val statusCard = card()
        statusCard.addView(label("ENGINE STATUS", 10f, 0xFF707983.toInt(), true))
        engineStatusView = label("正在检测原生引擎…", 14f, 0xFF242A31.toInt(), true).apply {
            setPadding(0, dp(8), 0, dp(5))
        }
        statusCard.addView(engineStatusView)
        statusCard.addView(label("Android ARM64 · 无 Root · 不使用 KVM / Hypervisor / QEMU TCG", 11f, 0xFF707983.toInt()))
        statusCard.addView(label("默认虚拟硬件：NVMe 系统盘 · VirtIO-Net 网络 · GPU 暂缓至核心引擎完成后", 10f, 0xFF707983.toInt()).apply {
            setPadding(0, dp(6), 0, 0)
        })
        statusCard.addView(label("VirtIO-Net 设备模型已接入；当前网络后端离线，尚无 NAT / Internet 连接。", 10f, 0xFF8A929B.toInt()).apply {
            setPadding(0, dp(3), 0, 0)
        })
        rootContent.addView(statusCard, marginParams(bottom = 12))

        val settingsRow = horizontal()
        settingsRow.addView(actionButton("资源与显示设置", false) { showSettingsDialog() }, weightedParams())
        settingsRow.addView(actionButton("性能测试", false) { runJitBenchmark() }, weightedParams().apply { leftMargin = dp(8) })
        rootContent.addView(settingsRow, marginParams(bottom = 14))

        val diagnostics = card()
        diagnostics.addView(label("Native JIT 诊断", 15f, 0xFF242A31.toInt(), true))
        diagnostics.addView(label("保留 Stage1D 的机器码执行、AdvSIMD、调用链和软件 SMC 测试入口。", 11f, 0xFF707983.toInt()).apply {
            setPadding(0, dp(4), 0, dp(9))
        })
        val jitRow1 = horizontal()
        jitRow1.addView(actionButton("RW→RX 探测", false) { runJitProbe() }, weightedParams())
        jitRow1.addView(actionButton("AdvSIMD 自测", false) { runNeonSelfTest() }, weightedParams().apply { leftMargin = dp(7) })
        diagnostics.addView(jitRow1, marginParams(bottom = 7))
        val jitRow2 = horizontal()
        jitRow2.addView(actionButton("FP16 自测", false) { runFp16SelfTest() }, weightedParams())
        jitRow2.addView(actionButton("BL / BLR / RET", false) { runCallChainSelfTest() }, weightedParams().apply { leftMargin = dp(7) })
        diagnostics.addView(jitRow2, marginParams(bottom = 7))
        val jitRow3 = horizontal()
        jitRow3.addView(actionButton("SMC 重译自测", false) { runSmcSelfTest() }, weightedParams())
        jitRow3.addView(actionButton("AArch64 ELF 自测", true) { runDbtSelfTest() }, weightedParams().apply { leftMargin = dp(7) })
        diagnostics.addView(jitRow3)
        diagnostics.addView(actionButton("RAW 块层只读探测", false) { runRawBlockProbe() }, marginParams(top = 8))
        diagnostics.addView(actionButton("默认硬件全链路自测（NVMe + VirtIO）", true) { runDefaultGuestHardwareProbe() }, marginParams(top = 7))
        rootContent.addView(diagnostics, marginParams(bottom = 16))

        imageSection = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        val depotHeader = horizontal().apply {
            gravity = Gravity.CENTER_VERTICAL
            addView(label("DiskDepot", 21f, 0xFF242A31.toInt(), true), LinearLayout.LayoutParams(0, -2, 1f))
            addView(label("磁盘仓", 11f, 0xFF68727D.toInt(), true))
        }
        imageSection.addView(depotHeader)
        diskDepotSummaryView = label("正在统计本地磁盘…", 11f, 0xFF7B838D.toInt()).apply {
            setPadding(0, dp(4), 0, dp(9))
        }
        imageSection.addView(diskDepotSummaryView)
        val depotActions = horizontal()
        depotActions.addView(actionButton("添加外部硬盘", false) { openImagePicker(toDepot = false) }, weightedParams())
        depotActions.addView(actionButton("导入本地磁盘仓", true) { openImagePicker(toDepot = true) }, weightedParams().apply { leftMargin = dp(7) })
        imageSection.addView(depotActions, marginParams(bottom = 9))
        selectedSummaryView = label("尚未选择启动镜像", 11f, 0xFF6F7781.toInt()).apply {
            setPadding(dp(2), dp(2), dp(2), dp(7))
        }
        imageSection.addView(selectedSummaryView)
        imageListContainer = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        imageSection.addView(imageListContainer)
        imageSection.addView(label("实验性写入层（COW）", 16f, 0xFF242A31.toInt(), true).apply {
            setPadding(dp(2), dp(12), 0, dp(4))
        })
        imageSection.addView(label("为 RAW / 独立 QCOW2 基础镜像创建可恢复的写入日志；可通过下方 Guest NVMe 自测验证 COW 视图的数据路径。", 10f, 0xFF737C86.toInt()).apply {
            setPadding(dp(2), 0, 0, dp(6))
        })
        overlayListContainer = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        imageSection.addView(overlayListContainer)
        rootContent.addView(imageSection, marginParams(bottom = 18))

        rootContent.addView(label("虚拟显示 / 触控输入", 18f, 0xFF242A31.toInt(), true), marginParams(bottom = 8))
        guestDisplay = GuestDisplayView(this) { description, x, y, buttons -> onGuestGesture(description, x, y, buttons) }
        rootContent.addView(guestDisplay, LinearLayout.LayoutParams(-1, dp(210)))
        rootContent.addView(label("单指点击：左键  ·  滑动：移动光标  ·  双指缩放  ·  双指轻点：右键", 10f, 0xFF737C86.toInt()).apply {
            setPadding(dp(3), dp(8), dp(3), dp(10))
        })

        val controlCard = card()
        controlCard.addView(label("快捷控制", 14f, 0xFF242A31.toInt(), true))
        val controlRow = horizontal()
        controlRow.addView(actionButton("键盘", false) { toggleKeyboard() }, weightedParams())
        controlRow.addView(actionButton("关机", false) { powerControl("shutdown") }, weightedParams().apply { leftMargin = dp(6) })
        controlRow.addView(actionButton("重启", false) { powerControl("reset") }, weightedParams().apply { leftMargin = dp(6) })
        controlCard.addView(controlRow, marginParams(top = 9))
        rootContent.addView(controlCard, marginParams(top = 10))

        keyboardContainer = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            visibility = View.GONE
        }
        buildVirtualKeyboard()
        rootContent.addView(keyboardContainer, marginParams(top = 10))

        val bootCard = card()
        bootCard.addView(label("虚拟机启动状态", 15f, 0xFF242A31.toInt(), true))
        bootCard.addView(label("当前版本保留 AArch64 静态 ELF 测试入口。完整 Windows 启动所需的 Guest EL1 / SoftMMU、UEFI / ACPI、GIC、NVMe 和显示设备尚未完成。", 11f, 0xFF707983.toInt()).apply {
            setPadding(0, dp(5), 0, dp(9))
        })
        bootCard.addView(actionButton("检查所选 Windows 镜像", false) { startSelectedImage() })
        rootContent.addView(bootCard, marginParams(top = 12))

        val logCard = card()
        logCard.addView(label("运行日志", 14f, 0xFF242A31.toInt(), true))
        logView = label("等待事件…", 10f, 0xFF59636E.toInt()).apply {
            typeface = Typeface.MONOSPACE
            setPadding(0, dp(8), 0, 0)
        }
        logCard.addView(logView)
        rootContent.addView(logCard, marginParams(top = 12, bottom = 16))

        val openSourceCard = card()
        val openSourceHeader = horizontal().apply { gravity = Gravity.CENTER_VERTICAL }
        openSourceHeader.addView(label("开源项目信息", 14f, 0xFF242A31.toInt(), true), LinearLayout.LayoutParams(0, -2, 1f))
        openSourceHeader.addView(pillLabel("PRE-ALPHA", false))
        openSourceCard.addView(openSourceHeader)
        openSourceCard.addView(label(
            "面向 Android ARM64 的实验性全系统软件虚拟机，探索 ARM64→ARM64 原生 JIT、Software MMU 与本地 Windows ARM64 运行。当前尚未实现完整 Windows 启动。",
            11f, 0xFF707983.toInt()
        ).apply { setPadding(0, dp(6), 0, dp(10)) })
        val repoActions = horizontal()
        repoActions.addView(actionButton("复制 GitHub 简介", true) { copyGitHubRepositoryDescription() }, weightedParams())
        repoActions.addView(actionButton("项目说明", false) { showProjectInformation() }, weightedParams().apply { leftMargin = dp(8) })
        openSourceCard.addView(repoActions)
        rootContent.addView(openSourceCard, marginParams(top = 8, bottom = 12))

        rootContent.addView(label("Dev 0.9.9 · DiskDepot → NVMe · VirtIO-Net 默认设备 · GPU 暂缓", 9f, 0xFF858D96.toInt()).apply {
            setPadding(dp(3), dp(3), dp(3), dp(12))
        })
    }


    private fun copyGitHubRepositoryDescription() {
        val clipboard = getSystemService(CLIPBOARD_SERVICE) as ClipboardManager
        clipboard.setPrimaryClip(ClipData.newPlainText("JitaraVM GitHub description", GITHUB_REPOSITORY_DESCRIPTION))
        toast("GitHub 仓库简介已复制")
        appendLog("已复制 GitHub 仓库简介（英文，适合 Repository description 字段）。")
    }

    private fun showProjectInformation() {
        val message = """JitaraVM 是面向 Android ARM64 的实验性全系统软件虚拟机项目。

技术方向：ARM64→ARM64 Native JIT、Software MMU、虚拟 Guest EL1、UEFI/ACPI 和虚拟设备。

默认虚拟硬件：NVMe 系统盘 + 现代 VirtIO-Net PCI 网络设备；GPU 暂缓至核心虚拟机完成后再实现。

网络边界：VirtIO-Net PCI 设备模型已加入，但默认后端仍为 Offline（link-down），Android NAT/真实网络连接与 Windows Guest 驱动安装尚未实现。

运行约束：不要求 Root，不使用 KVM、Android Hypervisor、QEMU TCG 或云端执行。

当前状态：保留 Stage1D 的有限指令集 JIT、部分 AdvSIMD、调用链和软件 SMC 测试。完整 Windows 10/11 ARM64 启动链尚未实现；目前不能启动 Windows 镜像。

仓库建议名称：JitaraVM。发布前请补充经过确认的开源许可证，并逐项审查第三方代码许可证。"""
        AlertDialog.Builder(this)
            .setTitle("关于 JitaraVM")
            .setMessage(message)
            .setPositiveButton("复制 GitHub 简介") { _, _ -> copyGitHubRepositoryDescription() }
            .setNegativeButton("关闭", null)
            .show()
    }

    private fun openImagePicker(toDepot: Boolean) {
        pendingImportToDepot = toDepot
        val intent = Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
            addCategory(Intent.CATEGORY_OPENABLE)
            type = "*/*"
            putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true)
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION)
        }
        try {
            startActivityForResult(intent, PICK_IMAGE_REQUEST)
        } catch (error: Exception) {
            toast("无法打开系统文件选择器：${error.localizedMessage}")
        }
    }

    @Deprecated("系统文档选择器回调，兼容不引入 AndroidX 的原生工程")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (requestCode == EXPORT_DISK_REQUEST) {
            val destination = if (resultCode == Activity.RESULT_OK) data?.data else null
            val diskId = pendingExportDiskId
            pendingExportDiskId = null
            if (destination != null && diskId != null) {
                images.firstOrNull { it.id == diskId }?.let { exportManagedToUri(it, destination) }
            }
            return
        }
        if (requestCode != PICK_IMAGE_REQUEST || resultCode != Activity.RESULT_OK || data == null) return
        val selectedUris = mutableListOf<Uri>()
        data.clipData?.let { clip ->
            for (index in 0 until clip.itemCount) clip.getItemAt(index).uri?.let(selectedUris::add)
        }
        data.data?.let { if (!selectedUris.contains(it)) selectedUris.add(it) }
        if (selectedUris.isEmpty()) return

        val grantedFlags = data.flags and (Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION)
        selectedUris.forEach { uri ->
            try {
                contentResolver.takePersistableUriPermission(uri, grantedFlags or Intent.FLAG_GRANT_READ_URI_PERMISSION)
            } catch (_: Exception) {
                // Provider may not grant persistence; managed imports remain available after copying.
            }
        }
        importSelectedUris(selectedUris, pendingImportToDepot)
    }

    private fun importSelectedUris(uris: List<Uri>, toDepot: Boolean) {
        val cancellationSignal = CancellationSignal()
        activeCancellationSignal = cancellationSignal
        val progress = ProgressDialog(this).apply {
            setTitle(if (toDepot) "导入 DiskDepot" else "登记外部镜像")
            setMessage("正在准备…")
            setProgressStyle(ProgressDialog.STYLE_HORIZONTAL)
            setCancelable(true)
            setOnCancelListener {
                cancellationSignal.cancel()
                appendLog("已请求取消当前导入任务；正在安全清理临时文件。")
            }
            max = 1000
            setProgress(0)
            isIndeterminate = !toDepot
            show()
        }
        ioExecutor.execute {
            var completed = 0
            uris.forEach { uri ->
                if (cancellationSignal.isCanceled) return@forEach
                try {
                    cancellationSignal.throwIfCanceled()
                    val (name, declaredSize) = queryFileInfo(uri)
                    val extension = name.substringAfterLast('.', "").lowercase()
                    val inspection = DiskFormatInspector.inspect(this, uri, name, declaredSize)
                    if (!inspection.accepted || (extension !in SUPPORTED_DISK_EXTENSIONS && inspection.format == "UNKNOWN")) {
                        runOnUiThread { appendLog("无法识别磁盘格式：$name · ${inspection.note}") }
                        return@forEach
                    }
                    if (declaredSize == 0L) {
                        runOnUiThread { appendLog("文件大小暂不可知：$name，将尝试通过文件描述符或复制流确认实际大小。") }
                    }

                    val isNativeFormat = inspection.format in DiskImage.NATIVE_FORMATS
                    val nativeValidation = if (isNativeFormat && NativeBridge.isLoaded) {
                        contentResolver.openFileDescriptor(uri, "r")?.use { pfd ->
                            NativeBridge.nativeValidateImageFd(pfd.fd, name)
                        } ?: "INVALID：无法打开文件描述符"
                    } else if (isNativeFormat) {
                        "UNVERIFIED：原生校验库未加载"
                    } else {
                        "CATALOGUED：${inspection.note}"
                    }
                    val validationMessage = if (isNativeFormat) nativeValidation else inspection.note
                    val isKnownNativeRejected = isNativeFormat && nativeValidation.startsWith("INVALID")
                    if (isKnownNativeRejected) {
                        runOnUiThread { appendLog("镜像校验失败：$name — $validationMessage") }
                        return@forEach
                    }

                    val validationState = when {
                        inspection.state == DiskFormatInspector.HEADER_MISMATCH -> DiskImage.VALIDATION_HEADER_MISMATCH
                        isNativeFormat && nativeValidation.startsWith("VALID") -> DiskImage.VALIDATION_VERIFIED
                        isNativeFormat && nativeValidation.startsWith("PLAUSIBLE") -> DiskImage.VALIDATION_EXTENSION_ONLY
                        inspection.state == DiskFormatInspector.HEADER_VERIFIED -> DiskImage.VALIDATION_HEADER_VERIFIED
                        else -> DiskImage.VALIDATION_EXTENSION_ONLY
                    }
                    val record = if (toDepot) {
                        val imported = DiskDepotRepository.import(
                            this, uri, name, declaredSize,
                            detectedFormat = inspection.format,
                            validationState = validationState,
                            inspectionNote = inspection.note,
                            cancellationSignal = cancellationSignal
                        ) { copied, total ->
                            runOnUiThread {
                                progress.setMessage("正在复制：$name\n${formatBytes(copied)} / ${if (total > 0) formatBytes(total) else "未知大小"}")
                                progress.isIndeterminate = total <= 0L
                                if (total > 0L) progress.progress = ((copied * 1000L) / total).toInt().coerceIn(0, 1000)
                            }
                        }
                        DiskImage(
                            uri = uri.toString(),
                            fileName = name,
                            alias = name,
                            sizeBytes = imported.sizeBytes,
                            format = inspection.format,
                            storageMode = DiskImage.STORAGE_MANAGED,
                            managedPath = imported.file.absolutePath,
                            sha256 = imported.sha256,
                            validation = validationState,
                            inspectionNote = inspection.note
                        )
                    } else {
                        DiskImage(
                            uri = uri.toString(),
                            fileName = name,
                            alias = name,
                            sizeBytes = declaredSize,
                            format = inspection.format,
                            storageMode = DiskImage.STORAGE_EXTERNAL,
                            validation = validationState,
                            inspectionNote = inspection.note
                        )
                    }

                    synchronized(images) {
                        val duplicate = if (record.isManaged && !record.sha256.isNullOrBlank()) {
                            images.firstOrNull { it.isManaged && it.sha256 == record.sha256 }
                        } else null
                        if (duplicate != null) {
                            DiskDepotRepository.deleteManaged(this, record.managedPath)
                            selectedImageId = duplicate.id
                        } else if (images.none { existing ->
                                (record.isManaged && existing.managedPath == record.managedPath) ||
                                    (!record.isManaged && existing.uri == record.uri)
                            }) {
                            images.add(record)
                            selectedImageId = record.id
                        } else if (record.isManaged) {
                            DiskDepotRepository.deleteManaged(this, record.managedPath)
                        }
                        savePreferences()
                    }
                    completed++
                    runOnUiThread {
                        refreshImages()
                        appendLog("${if (toDepot) "已导入 DiskDepot" else "已登记外部镜像"}：$name · ${inspection.format} · $validationMessage")
                    }
                } catch (_: OperationCanceledException) {
                    runOnUiThread { appendLog("导入已取消；未提交的临时文件已清理。") }
                } catch (error: Exception) {
                    runOnUiThread { appendLog("导入失败：${error.localizedMessage}") }
                }
            }
            runOnUiThread {
                if (!isFinishing && progress.isShowing) progress.dismiss()
                refreshImages()
                activeCancellationSignal = null
                toast(if (cancellationSignal.isCanceled) "导入已取消（已完成 $completed 项）" else if (completed > 0) "完成 $completed 个镜像条目" else "没有镜像成功导入")
            }
        }
    }

    private fun queryFileInfo(uri: Uri): Pair<String, Long> {
        var name = uri.lastPathSegment?.substringAfterLast('/') ?: "unknown.img"
        var size = 0L
        var cursor: Cursor? = null
        try {
            cursor = contentResolver.query(uri, null, null, null, null)
            cursor?.use {
                if (it.moveToFirst()) {
                    val nameIndex = it.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                    val sizeIndex = it.getColumnIndex(OpenableColumns.SIZE)
                    if (nameIndex >= 0) name = it.getString(nameIndex) ?: name
                    if (sizeIndex >= 0 && !it.isNull(sizeIndex)) size = it.getLong(sizeIndex)
                }
            }
        } finally {
            cursor?.close()
        }
        if (size <= 0L) {
            contentResolver.openFileDescriptor(uri, "r")?.use { size = it.statSize }
        }
        return name to size
    }

    private fun refreshImages() {
        if (!::imageListContainer.isInitialized) return
        imageListContainer.removeAllViews()
        val managed = images.filter { it.isManaged }
        val used = try { DiskDepotRepository.usedBytes(this) } catch (_: Exception) { 0L }
        val available = try { DiskDepotRepository.availableBytes(this) } catch (_: Exception) { 0L }
        if (::diskDepotSummaryView.isInitialized) {
            diskDepotSummaryView.text = "本地托管 ${managed.size} 个 · 已用 ${formatBytes(used)} · 可用 ${formatBytes(available)} · 外部引用 ${images.size - managed.size} 个"
        }
        if (images.isEmpty()) {
            val empty = card().apply {
                addView(label("磁盘仓还是空的", 14f, 0xFF242A31.toInt(), true))
                addView(label("导入到 DiskDepot 后由应用本地托管，减少 SAF / 云端 Provider 运行时开销。也可直接引用外部文件。", 11f, 0xFF707983.toInt()).apply {
                    setPadding(0, dp(5), 0, 0)
                })
            }
            imageListContainer.addView(empty)
        }
        images.forEach { image ->
            val selected = image.id == selectedImageId
            val item = LinearLayout(this).apply {
                orientation = LinearLayout.VERTICAL
                setPadding(dp(14), dp(13), dp(14), dp(12))
                background = rounded(if (selected) 0xFFE8EBEF.toInt() else 0xFFFFFFFF.toInt(), 22)
                    .apply { setStroke(dp(1), if (selected) 0xFFD4D9DF.toInt() else 0xFFE6E9ED.toInt()) }
                elevation = dp(1).toFloat()
            }
            val titleRow = horizontal().apply { gravity = Gravity.CENTER_VERTICAL }
            titleRow.addView(label(image.alias, 14f, 0xFF242A31.toInt(), true), LinearLayout.LayoutParams(0, -2, 1f))
            val locationText = if (image.isManaged) "DISKDEPOT" else "EXTERNAL"
            titleRow.addView(pillLabel(locationText, image.isManaged))
            item.addView(titleRow)
            item.addView(label("${image.format}  ·  ${formatBytes(image.sizeBytes)}", 10f, 0xFF68727D.toInt()).apply {
                setPadding(0, dp(5), 0, dp(3))
            })
            val stateText = when (image.validation) {
                DiskImage.VALIDATION_VERIFIED, DiskImage.VALIDATION_HEADER_VERIFIED -> "文件头已匹配 · 尚不代表具备虚拟磁盘运行后端"
                DiskImage.VALIDATION_HEADER_MISMATCH -> "警告：扩展名与文件头不一致"
                DiskImage.VALIDATION_EXTENSION_ONLY -> "仅按扩展名/容量登记 · 未完成结构验证"
                else -> "已收录 · 等待格式解析器接入"
            }
            item.addView(label(stateText, 10f, if (image.validation == DiskImage.VALIDATION_HEADER_MISMATCH) 0xFF9B5B36.toInt() else 0xFF737C86.toInt()).apply { setPadding(0, 0, 0, dp(4)) })
            image.inspectionNote?.takeIf { it.isNotBlank() }?.let { note ->
                item.addView(label(note, 9f, 0xFF858D96.toInt()).apply { setPadding(0, 0, 0, dp(8)) })
            }
            val selectionRow = horizontal()
            selectionRow.addView(actionButton(if (selected) "已选择" else "选择", selected) {
                selectedImageId = image.id
                savePreferences()
                refreshImages()
            }, weightedParams())
            if (!image.isManaged) {
                selectionRow.addView(actionButton("复制到磁盘仓", true) { copyExternalToDepot(image) }, weightedParams().apply { leftMargin = dp(6) })
            }
            item.addView(selectionRow, marginParams(bottom = 6))
            if (image.isManaged) {
                val integrityRow = horizontal()
                integrityRow.addView(actionButton("完整性校验", false) { verifyManagedImage(image) }, weightedParams())
                integrityRow.addView(actionButton("导出备份", false) { requestManagedExport(image) }, weightedParams().apply { leftMargin = dp(6) })
                item.addView(integrityRow, marginParams(bottom = 6))
                if (image.format.uppercase() in setOf("RAW", "IMG", "BIN", "QCOW2")) {
                    item.addView(actionButton("创建实验性 COW 写入层", false) { createOverlayForImage(image) }, marginParams(bottom = 6))
                }
                if (image.format.equals("QCOW2", ignoreCase = true)) {
                    val structureRow = horizontal()
                    structureRow.addView(actionButton("QCOW2 结构 / 数据读取检查", false) { inspectManagedQcow2(image) }, weightedParams())
                    item.addView(structureRow, marginParams(bottom = 6))
                }
                if (image.format.uppercase() in setOf("RAW", "IMG", "BIN", "QCOW2")) {
                    item.addView(actionButton("统一块设备接口检查", false) { inspectManagedBlockDevice(image) }, marginParams(bottom = 6))
                }
                if (image.format.uppercase() in setOf("RAW", "IMG", "BIN")) {
                    item.addView(actionButton("Native RAW / JNI 后端检查", false) { inspectManagedNativeRawBackend(image) }, marginParams(bottom = 6))
                }
                if (image.format.uppercase() in setOf("RAW", "IMG", "BIN", "QCOW2")) {
                    val benchmarkRow = horizontal()
                    benchmarkRow.addView(actionButton("磁盘读取性能测试", false) { benchmarkManagedDisk(image) }, weightedParams())
                    item.addView(benchmarkRow, marginParams(bottom = 6))
                }
            }
            val managementRow = horizontal()
            managementRow.addView(actionButton("重命名", false) { renameImage(image) }, weightedParams())
            managementRow.addView(actionButton(if (image.isManaged) "删除副本" else "移除引用", false) { removeImage(image) }, weightedParams().apply { leftMargin = dp(6) })
            item.addView(managementRow)
            imageListContainer.addView(item, marginParams(bottom = 9))
        }
        refreshOverlays()
        val selected = images.firstOrNull { it.id == selectedImageId }
        selectedSummaryView.text = selected?.let {
            "当前选择：${it.alias} · ${if (it.isManaged) "本地磁盘仓" else "外部文件"}"
        } ?: "尚未选择启动镜像"
    }

    private fun refreshOverlays() {
        if (!::overlayListContainer.isInitialized) return
        overlayListContainer.removeAllViews()
        val overlays = try { DiskDepotRepository.listOverlays(this) } catch (_: Exception) { emptyList() }
        if (overlays.isEmpty()) {
            overlayListContainer.addView(label("暂无写入层。创建后会保留基础镜像不变，并将修改写入独立日志文件。", 10f, 0xFF858D96.toInt()).apply {
                setPadding(dp(2), dp(5), 0, dp(8))
            })
            return
        }
        overlays.forEach { overlay ->
            val cardView = card()
            val titleRow = horizontal().apply { gravity = Gravity.CENTER_VERTICAL }
            titleRow.addView(label(overlay.baseFileName, 13f, 0xFF242A31.toInt(), true), LinearLayout.LayoutParams(0, -2, 1f))
            titleRow.addView(pillLabel("COW", true))
            cardView.addView(titleRow)
            cardView.addView(label("${overlay.baseFormat} · 虚拟容量 ${formatBytes(overlay.capacityBytes)} · 写入层 ${formatBytes(overlay.overlayBytes)}", 10f, 0xFF737C86.toInt()).apply {
                setPadding(0, dp(4), 0, dp(8))
            })
            cardView.addView(label("独立日志式写入层 · 基础镜像 SHA-256 绑定 · 可通过默认 Guest NVMe 自测", 9f, 0xFF858D96.toInt()).apply {
                setPadding(0, 0, 0, dp(7))
            })
            val actions = horizontal()
            actions.addView(actionButton("验证写入层", false) { verifyOverlayRecord(overlay) }, weightedParams())
            actions.addView(actionButton("读取虚拟视图", false) { probeOverlayReadPath(overlay) }, weightedParams().apply { leftMargin = dp(6) })
            actions.addView(actionButton("Guest NVMe 自测", true) { runDefaultGuestHardwareProbe(overlay) }, weightedParams().apply { leftMargin = dp(6) })
            cardView.addView(actions, marginParams(bottom = 6))
            cardView.addView(actionButton("COW 读取性能测试", false) { benchmarkOverlayView(overlay) }, marginParams(bottom = 6))
            cardView.addView(actionButton("删除写入层", false) { deleteOverlayRecord(overlay) }, marginParams())
            overlayListContainer.addView(cardView, marginParams(bottom = 8))
        }
    }

    private fun createOverlayForImage(image: DiskImage) {
        if (!image.isManaged) return
        val progress = ProgressDialog(this).apply {
            setTitle("创建 COW 写入层")
            setMessage("正在重新校验基础镜像 SHA-256 并建立独立日志…")
            setCancelable(false)
            isIndeterminate = true
            show()
        }
        ioExecutor.execute {
            val result = try { DiskDepotRepository.createOverlay(this, image.managedPath) to null }
            catch (error: Exception) { null to (error.localizedMessage ?: "创建失败") }
            runOnUiThread {
                if (!isFinishing) progress.dismiss()
                val overlay = result.first
                if (overlay != null) {
                    refreshImages()
                    appendLog("COW 写入层创建成功：${overlay.baseFileName} · ${formatBytes(overlay.capacityBytes)} · ${overlay.overlayPath}")
                    toast("写入层已创建")
                } else {
                    appendLog("创建 COW 写入层失败：${result.second}")
                    toast("创建失败：${result.second}")
                }
            }
        }
    }

    private fun probeOverlayReadPath(overlay: DiskDepotRepository.OverlayInfo) {
        val progress = ProgressDialog(this).apply {
            setTitle("读取 COW 虚拟磁盘视图")
            setMessage("正在打开基础镜像与写入层，并读取 Guest LBA 0…")
            setCancelable(false)
            isIndeterminate = true
            show()
        }
        ioExecutor.execute {
            val result = try {
                DiskDepotRepository.openManagedBlockDevice(this, overlay.basePath, overlay.overlayPath).use { disk ->
                    if (disk.capacityBytes < disk.logicalSectorSize) error("虚拟磁盘容量不足一个逻辑扇区")
                    val sector = ByteArray(disk.logicalSectorSize)
                    disk.readSectors(0L, sector)
                    val mbr = sector[510] == 0x55.toByte() && sector[511] == 0xAA.toByte()
                    val gpt = sector.copyOfRange(0, 8).toString(Charsets.US_ASCII) == "EFI PART"
                    val extentStats = if (disk is JournalOverlay) "\nCOW 映射范围：${disk.mappedExtentCount()} · 覆盖读取段：${disk.overlayReadSegments()}" else ""
                    "统一块设备接口读取成功\n基础镜像：${overlay.baseFileName}\n虚拟容量：${formatBytes(disk.capacityBytes)}\n后端：${disk.javaClass.simpleName}\n逻辑扇区：${disk.logicalSectorSize} bytes · 扇区数：${disk.sectorCount}\n可写：${disk.writable}\nGuest LBA 0：${sector.size} bytes 已读取\nMBR 签名：${if (mbr) "0x55AA" else "未检测到"}\nGPT Header：${if (gpt) "EFI PART" else "未检测到（GPT Header 通常位于 LBA 1）"}$extentStats\n该测试验证 Kotlin 统一块设备接口，不代表已接入 Guest NVMe 或可以启动 Windows。"
                }
            } catch (error: Exception) {
                "COW 虚拟视图读取失败：${error.localizedMessage}"
            }
            runOnUiThread {
                if (!isFinishing) progress.dismiss()
                appendLog(result)
                AlertDialog.Builder(this).setTitle("COW 虚拟视图测试").setMessage(result).setPositiveButton("确定", null).show()
            }
        }
    }

    private fun benchmarkOverlayView(overlay: DiskDepotRepository.OverlayInfo) {
        val progress = ProgressDialog(this).apply {
            setTitle("COW 虚拟磁盘读取测试")
            setMessage("正在测量统一块设备接口的顺序读取和随机读取…")
            setCancelable(false)
            isIndeterminate = true
            show()
        }
        ioExecutor.execute {
            val result = try {
                DiskDepotRepository.openManagedBlockDevice(this, overlay.basePath, overlay.overlayPath).use { device ->
                    val baseBytes = File(overlay.basePath).length()
                    DiskIoBenchmark.run(device, "${overlay.baseFormat}+JOVL", baseBytes + overlay.overlayBytes)
                }.toReport()
            } catch (error: Exception) {
                "COW 读取性能测试失败：${error.localizedMessage ?: error.javaClass.simpleName}"
            }
            runOnUiThread {
                if (!isFinishing) progress.dismiss()
                appendLog(result)
                AlertDialog.Builder(this).setTitle("COW 读取性能结果").setMessage(result).setPositiveButton("确定", null).show()
            }
        }
    }

    private fun verifyOverlayRecord(overlay: DiskDepotRepository.OverlayInfo) {
        val progress = ProgressDialog(this).apply {
            setTitle("验证 COW 写入层")
            setMessage("正在校验基础镜像并扫描写入日志…")
            setCancelable(false)
            isIndeterminate = true
            show()
        }
        ioExecutor.execute {
            val result = try { DiskDepotRepository.verifyOverlay(this, overlay.overlayPath) }
            catch (error: Exception) { "写入层验证失败：${error.localizedMessage}" }
            runOnUiThread {
                if (!isFinishing) progress.dismiss()
                appendLog(result)
                AlertDialog.Builder(this).setTitle("COW 写入层验证").setMessage(result).setPositiveButton("确定", null).show()
            }
        }
    }

    private fun deleteOverlayRecord(overlay: DiskDepotRepository.OverlayInfo) {
        AlertDialog.Builder(this)
            .setTitle("删除实验性写入层？")
            .setMessage("只会删除这份 COW 日志，不会删除基础镜像。已经写入该层的数据会丢失。")
            .setNegativeButton("取消", null)
            .setPositiveButton("删除") { _, _ ->
                if (DiskDepotRepository.deleteOverlay(this, overlay.overlayPath)) {
                    refreshImages()
                    appendLog("已删除 COW 写入层：${overlay.overlayId}")
                } else toast("写入层删除失败")
            }.show()
    }

    private fun pillLabel(text: String, managed: Boolean): TextView = TextView(this).apply {
        this.text = text
        textSize = 8f
        letterSpacing = 0.08f
        gravity = Gravity.CENTER
        setTextColor(if (managed) 0xFF37684B.toInt() else 0xFF5F6873.toInt())
        setPadding(dp(10), dp(5), dp(10), dp(5))
        background = rounded(if (managed) 0xFFE7F0EA.toInt() else 0xFFE9EDF1.toInt(), 999)
    }

    /** Copies an existing external library entry into DiskDepot without deleting its source. */
    private fun copyExternalToDepot(image: DiskImage) {
        if (image.isManaged || image.uri.isBlank()) return
        val cancellationSignal = CancellationSignal()
        activeCancellationSignal = cancellationSignal
        val progress = ProgressDialog(this).apply {
            setTitle("复制到 DiskDepot")
            setMessage("正在准备：${image.alias}")
            setProgressStyle(ProgressDialog.STYLE_HORIZONTAL)
            setCancelable(true)
            setOnCancelListener { cancellationSignal.cancel() }
            max = 1000
            setProgress(0)
            isIndeterminate = image.sizeBytes <= 0L
            show()
        }
        ioExecutor.execute {
            try {
                val imported = DiskDepotRepository.import(
                    this,
                    Uri.parse(image.uri),
                    image.fileName,
                    image.sizeBytes,
                    detectedFormat = image.format,
                    validationState = image.validation,
                    inspectionNote = image.inspectionNote,
                    cancellationSignal = cancellationSignal
                ) { copied, total ->
                    runOnUiThread {
                        if (!isFinishing && progress.isShowing) {
                            progress.setMessage("正在复制：${image.alias}\n${formatBytes(copied)} / ${if (total > 0) formatBytes(total) else "未知大小"}")
                            progress.isIndeterminate = total <= 0L
                            if (total > 0L) progress.progress = ((copied * 1000L) / total).toInt().coerceIn(0, 1000)
                        }
                    }
                }
                val managed = image.copy(
                    id = imported.diskId,
                    storageMode = DiskImage.STORAGE_MANAGED,
                    managedPath = imported.file.absolutePath,
                    sizeBytes = imported.sizeBytes,
                    sha256 = imported.sha256,
                    validation = image.validation,
                    inspectionNote = image.inspectionNote
                )
                runOnUiThread {
                    val existing = images.firstOrNull { it.isManaged && it.sha256 == imported.sha256 }
                    if (existing != null) {
                        DiskDepotRepository.deleteManaged(this, imported.file.absolutePath)
                        selectedImageId = existing.id
                        toast("相同镜像已存在于 DiskDepot")
                    } else {
                        images.add(managed)
                        selectedImageId = managed.id
                        toast("已复制到 DiskDepot")
                    }
                    savePreferences()
                    refreshImages()
                    appendLog("外部镜像已复制到本地磁盘仓：${image.alias} · SHA-256 ${imported.sha256.take(16)}…")
                    if (!isFinishing && progress.isShowing) progress.dismiss()
                    activeCancellationSignal = null
                }
            } catch (_: OperationCanceledException) {
                runOnUiThread {
                    if (!isFinishing && progress.isShowing) progress.dismiss()
                    appendLog("复制到 DiskDepot 已取消；原始外部文件保持不变。")
                    toast("复制已取消")
                    activeCancellationSignal = null
                }
            } catch (error: Exception) {
                runOnUiThread {
                    if (!isFinishing && progress.isShowing) progress.dismiss()
                    appendLog("复制到 DiskDepot 失败：${error.localizedMessage}")
                    toast("复制失败：${error.localizedMessage}")
                    activeCancellationSignal = null
                }
            }
        }
    }

    private fun requestManagedExport(image: DiskImage) {
        if (!image.isManaged) return
        pendingExportDiskId = image.id
        val intent = Intent(Intent.ACTION_CREATE_DOCUMENT).apply {
            addCategory(Intent.CATEGORY_OPENABLE)
            type = "application/octet-stream"
            putExtra(Intent.EXTRA_TITLE, image.fileName)
            addFlags(Intent.FLAG_GRANT_WRITE_URI_PERMISSION or Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }
        try {
            startActivityForResult(intent, EXPORT_DISK_REQUEST)
        } catch (error: Exception) {
            pendingExportDiskId = null
            toast("无法打开导出位置：${error.localizedMessage}")
        }
    }

    private fun exportManagedToUri(image: DiskImage, destination: Uri) {
        val cancellationSignal = CancellationSignal()
        activeCancellationSignal = cancellationSignal
        val progress = ProgressDialog(this).apply {
            setTitle("导出磁盘仓备份")
            setMessage("正在验证并导出：${image.alias}")
            setCancelable(true)
            setOnCancelListener { cancellationSignal.cancel() }
            isIndeterminate = true
            show()
        }
        ioExecutor.execute {
            try {
                val result = DiskDepotRepository.exportManaged(
                    this,
                    image.managedPath,
                    destination,
                    cancellationSignal
                ) { written, total ->
                    runOnUiThread {
                        if (!isFinishing && progress.isShowing) {
                            progress.isIndeterminate = total <= 0L
                            progress.setMessage("正在导出：${image.alias}\n${formatBytes(written)} / ${if (total > 0L) formatBytes(total) else "未知大小"}")
                        }
                    }
                }
                runOnUiThread {
                    if (!isFinishing && progress.isShowing) progress.dismiss()
                    appendLog("DiskDepot 备份导出完成：${result.fileName} · ${formatBytes(result.bytesWritten)} · SHA-256 ${result.sha256.take(16)}…")
                    toast("磁盘备份导出完成")
                    activeCancellationSignal = null
                }
            } catch (_: OperationCanceledException) {
                runOnUiThread {
                    if (!isFinishing && progress.isShowing) progress.dismiss()
                    appendLog("磁盘备份导出已取消。目标位置可能留下不完整文件，请检查后删除。")
                    toast("导出已取消")
                    activeCancellationSignal = null
                }
            } catch (error: Exception) {
                runOnUiThread {
                    if (!isFinishing && progress.isShowing) progress.dismiss()
                    appendLog("磁盘备份导出失败：${error.localizedMessage}")
                    toast("导出失败：${error.localizedMessage}")
                    activeCancellationSignal = null
                }
            }
        }
    }

    private fun verifyManagedImage(image: DiskImage) {
        if (!image.isManaged) return
        val progress = ProgressDialog(this).apply {
            setTitle("磁盘完整性校验")
            setMessage("正在重新计算 SHA-256：${image.alias}")
            setCancelable(false)
            isIndeterminate = true
            show()
        }
        ioExecutor.execute {
            var verification: DiskDepotRepository.VerificationResult? = null
            var failure: String? = null
            try {
                verification = DiskDepotRepository.verifyManaged(this, image.managedPath)
            } catch (error: Exception) {
                failure = error.localizedMessage ?: "校验失败"
            }
            runOnUiThread {
                if (!isFinishing) progress.dismiss()
                val result = verification
                if (result == null) {
                    appendLog("DiskDepot 校验失败：${image.alias} · ${failure ?: "未知错误"}")
                    toast("完整性校验失败")
                } else {
                    appendLog("DiskDepot 校验${if (result.valid) "通过" else "失败"}：${image.alias} · ${result.message} · ${formatBytes(result.bytesRead)}")
                    toast(if (result.valid) "镜像完整性正常" else "镜像完整性异常")
                }
            }
        }
    }

    /** Performs a bounded, read-only QCOW2 virtual-sector inspection; this is not a VM boot test. */
    /** Local read-only benchmark for managed RAW/QCOW2 images; never modifies the disk. */
    private fun benchmarkManagedDisk(image: DiskImage) {
        if (!image.isManaged || image.format.uppercase() !in setOf("RAW", "IMG", "BIN", "QCOW2")) return
        val progress = ProgressDialog(this).apply {
            setTitle("本地磁盘读取测试")
            setMessage("正在测量顺序读取和随机读取延迟…")
            setCancelable(false)
            isIndeterminate = true
            show()
        }
        ioExecutor.execute {
            val result = try {
                val file = File(image.managedPath ?: error("缺少磁盘仓路径"))
                DiskIoBenchmark.run(file, image.format).toReport()
            } catch (error: Exception) {
                "磁盘性能测试失败：${error.localizedMessage ?: error.javaClass.simpleName}"
            }
            runOnUiThread {
                if (!isFinishing) progress.dismiss()
                appendLog(result)
                AlertDialog.Builder(this)
                    .setTitle("本地磁盘读取性能")
                    .setMessage(result)
                    .setPositiveButton("确定", null)
                    .show()
            }
        }
    }

    private fun inspectManagedBlockDevice(image: DiskImage) {
        if (!image.isManaged || image.format.uppercase() !in setOf("RAW", "IMG", "BIN", "QCOW2")) return
        val progress = ProgressDialog(this).apply {
            setTitle("统一块设备接口检查")
            setMessage("正在打开磁盘格式适配器并读取首尾逻辑扇区…")
            setCancelable(false)
            isIndeterminate = true
            show()
        }
        ioExecutor.execute {
            val result = try {
                DiskDepotRepository.openManagedBlockDevice(this, image.managedPath).use { device ->
                    if (device.sectorCount < 1L) error("磁盘没有完整逻辑扇区")
                    val first = ByteArray(device.logicalSectorSize)
                    val last = ByteArray(device.logicalSectorSize)
                    device.readSectors(0L, first)
                    device.readSectors(device.sectorCount - 1L, last)
                    "统一块设备接口检查通过\n格式：${image.format}\n后端：${device.javaClass.simpleName}\n容量：${formatBytes(device.capacityBytes)}\n逻辑扇区：${device.logicalSectorSize} bytes\n扇区数：${device.sectorCount}\n首扇区读取：通过\n末扇区读取：通过\n基础镜像可写：${device.writable}\n说明：此项单独检查 Kotlin/DiskDepot 适配器；完整 Guest NVMe 挂接请运行默认硬件全链路自测。"
                }
            } catch (error: Exception) {
                "统一块设备接口检查失败：${error.localizedMessage ?: error.javaClass.simpleName}"
            }
            runOnUiThread {
                if (!isFinishing) progress.dismiss()
                appendLog(result)
                AlertDialog.Builder(this).setTitle("块设备接口检查").setMessage(result).setPositiveButton("确定", null).show()
            }
        }
    }

    /** Exercises the Rust registry + JNI RAW block ABI against a managed, read-only image. */
    private fun inspectManagedNativeRawBackend(image: DiskImage) {
        if (!image.isManaged || image.format.uppercase() !in setOf("RAW", "IMG", "BIN")) return
        if (!NativeBridge.isLoaded) {
            toast("原生库未加载，无法执行 JNI 块设备检查")
            return
        }
        val progress = ProgressDialog(this).apply {
            setTitle("Native RAW / JNI 检查")
            setMessage("正在通过 Rust 句柄注册表打开磁盘并读取首尾扇区…")
            setCancelable(false)
            isIndeterminate = true
            show()
        }
        ioExecutor.execute {
            val result = try {
                DiskDepotRepository.openManagedNativeRawBlockDevice(this, image.managedPath).use { device ->
                    if (device.sectorCount < 1L) error("磁盘没有完整逻辑扇区")
                    val first = ByteArray(device.logicalSectorSize)
                    val last = ByteArray(device.logicalSectorSize)
                    device.readSectors(0L, first)
                    device.readSectors(device.sectorCount - 1L, last)
                    "Native RAW JNI 检查通过\n句柄：已由 Rust 注册表托管\n容量：${formatBytes(device.capacityBytes)}\n逻辑扇区：${device.logicalSectorSize} bytes\n扇区数：${device.sectorCount}\n首扇区：通过\n末扇区：通过\n基础镜像可写：${device.writable}\n说明：此项只检查 Native RAW 句柄 ABI；Guest NVMe 实际附加路径由默认硬件全链路自测覆盖。"
                }
            } catch (error: Exception) {
                "Native RAW JNI 检查失败：${error.localizedMessage ?: error.javaClass.simpleName}"
            }
            runOnUiThread {
                if (!isFinishing) progress.dismiss()
                appendLog(result)
                AlertDialog.Builder(this).setTitle("Native RAW 后端检查").setMessage(result).setPositiveButton("确定", null).show()
            }
        }
    }

    private fun inspectManagedQcow2(image: DiskImage) {
        if (!image.isManaged || !image.format.equals("QCOW2", ignoreCase = true)) return
        val progress = ProgressDialog(this).apply {
            setTitle("QCOW2 结构检查")
            setMessage("正在解析 QCOW2 L1/L2 映射并读取 Guest 首扇区…")
            setCancelable(false)
            isIndeterminate = true
            show()
        }
        ioExecutor.execute {
            val result = try {
                val disk = File(image.managedPath ?: error("缺少磁盘仓路径"))
                Qcow2BlockReader.open(disk).use { reader ->
                    val mbr = ByteArray(512)
                    reader.readSectors(0, mbr)
                    val mbrSignature = mbr[510] == 0x55.toByte() && mbr[511] == 0xAA.toByte()
                    val gpt = ByteArray(8)
                    val hasGpt = if (reader.info.virtualSizeBytes >= 1024L) {
                        reader.readAt(512L, gpt)
                        gpt.contentEquals("EFI PART".toByteArray(Charsets.US_ASCII))
                    } else false
                    "QCOW2 只读块读取通过\n版本：${reader.info.formatVersion}\n虚拟容量：${formatBytes(reader.info.virtualSizeBytes)}\n簇大小：${reader.info.clusterSizeBytes} bytes\nL1 entries：${reader.info.l1Entries}\n快照数量：${reader.info.snapshotCount}\nGuest LBA 0：成功读取\nMBR 签名：${if (mbrSignature) "0x55AA" else "未检测到"}\nGPT Header：${if (hasGpt) "EFI PART" else "未检测到"}\n限制：当前仅支持无 backing file、无加密、无压缩簇的 QCOW2 v2/v3 只读读取；此项是独立格式检查，Guest NVMe 附加由默认硬件全链路自测覆盖，也不能据此判断 Windows 可启动。"
                }
            } catch (error: Exception) {
                "QCOW2 检查失败：${error.localizedMessage ?: error.javaClass.simpleName}"
            }
            runOnUiThread {
                if (!isFinishing) progress.dismiss()
                appendLog(result)
                AlertDialog.Builder(this)
                    .setTitle("QCOW2 只读检查")
                    .setMessage(result)
                    .setPositiveButton("确定", null)
                    .show()
            }
        }
    }

    private fun renameImage(image: DiskImage) {
        val input = EditText(this).apply {
            setText(image.alias)
            setSelection(text.length)
            hint = "输入镜像显示名称"
        }
        AlertDialog.Builder(this)
            .setTitle("重命名镜像条目")
            .setMessage("仅修改 App 内显示名称，不会改动原始镜像文件。")
            .setView(input)
            .setNegativeButton("取消", null)
            .setPositiveButton("保存") { _, _ ->
                val alias = input.text.toString().trim()
                if (alias.isNotEmpty()) {
                    val index = images.indexOfFirst { it.id == image.id }
                    if (index >= 0) images[index] = image.copy(alias = alias)
                    savePreferences(); refreshImages()
                }
            }.show()
    }

    private fun removeImage(image: DiskImage) {
        val message = if (image.isManaged) {
            "将从 DiskDepot 删除这份应用内副本。原始来源文件不会被删除。请确认没有虚拟机正在使用它。"
        } else {
            "只移除 JitaraVM 中的外部文件登记，不会删除手机或云端的原始文件。"
        }
        AlertDialog.Builder(this)
            .setTitle(if (image.isManaged) "删除磁盘仓副本？" else "移除外部引用？")
            .setMessage(message)
            .setNegativeButton("取消", null)
            .setPositiveButton(if (image.isManaged) "删除副本" else "移除记录") { _, _ ->
                if (image.isManaged && DiskDepotRepository.hasOverlaysForBase(this, image.managedPath)) {
                    toast("请先删除关联的 COW 写入层")
                    return@setPositiveButton
                }
                if (image.isManaged && !DiskDepotRepository.deleteManaged(this, image.managedPath)) {
                    toast("磁盘仓文件删除失败，记录已保留")
                    return@setPositiveButton
                }
                images.removeAll { it.id == image.id }
                if (selectedImageId == image.id) selectedImageId = images.firstOrNull()?.id
                savePreferences()
                refreshImages()
                appendLog("已移除磁盘条目：${image.alias}")
            }.show()
    }

    private fun showSettingsDialog() {
        val panel = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(20), dp(8), dp(20), dp(4))
        }
        val memoryLabel = label("内存分配：${memoryMb} MiB", 14f, 0xFF242A31.toInt(), true)
        panel.addView(memoryLabel)
        val memorySeek = SeekBar(this).apply {
            max = 14
            progress = ((memoryMb - 1024) / 512).coerceIn(0, 14)
        }
        memorySeek.setOnSeekBarChangeListener(object : SeekBar.OnSeekBarChangeListener {
            override fun onProgressChanged(seekBar: SeekBar?, progress: Int, fromUser: Boolean) {
                memoryLabel.text = "内存分配：${1024 + progress * 512} MiB（配置值，不代表系统能分配成功）"
            }
            override fun onStartTrackingTouch(seekBar: SeekBar?) {}
            override fun onStopTrackingTouch(seekBar: SeekBar?) {}
        })
        panel.addView(memorySeek)

        val cpuLabel = label("虚拟 CPU 数：$cpuCount", 14f, 0xFF242A31.toInt(), true).apply { setPadding(0, dp(12), 0, 0) }
        panel.addView(cpuLabel)
        val cpuSeek = SeekBar(this).apply { max = 7; progress = (cpuCount - 1).coerceIn(0, 7) }
        cpuSeek.setOnSeekBarChangeListener(object : SeekBar.OnSeekBarChangeListener {
            override fun onProgressChanged(seekBar: SeekBar?, progress: Int, fromUser: Boolean) {
                cpuLabel.text = "虚拟 CPU 数：${progress + 1}（配置值，尚未创建 vCPU）"
            }
            override fun onStartTrackingTouch(seekBar: SeekBar?) {}
            override fun onStopTrackingTouch(seekBar: SeekBar?) {}
        })
        panel.addView(cpuSeek)

        panel.addView(label("分辨率", 14f, 0xFF242A31.toInt(), true).apply { setPadding(0, dp(12), 0, dp(4)) })
        val resolutions = listOf("960 × 540", "1280 × 720", "1600 × 900", "1920 × 1080")
        val resolutionSpinner = Spinner(this).apply {
            adapter = ArrayAdapter(this@MainActivity, android.R.layout.simple_spinner_dropdown_item, resolutions)
            setSelection(resolutions.indexOf(displayResolution).coerceAtLeast(0))
        }
        panel.addView(resolutionSpinner)

        panel.addView(label("性能档位", 14f, 0xFF242A31.toInt(), true).apply { setPadding(0, dp(12), 0, dp(4)) })
        val modes = listOf("省电", "平衡", "性能")
        val modeSpinner = Spinner(this).apply {
            adapter = ArrayAdapter(this@MainActivity, android.R.layout.simple_spinner_dropdown_item, modes)
            setSelection(modes.indexOf(performanceMode).coerceAtLeast(0))
        }
        panel.addView(modeSpinner)
        panel.addView(label("以上均为待接入 VM 后端的目标配置；本版本不会按这些数值真实分配 Guest RAM 或 vCPU。", 11f, 0xFF77808A.toInt()).apply {
            setPadding(0, dp(12), 0, 0)
        })

        AlertDialog.Builder(this)
            .setTitle("资源与显示设置")
            .setView(panel)
            .setNegativeButton("取消", null)
            .setPositiveButton("保存") { _, _ ->
                memoryMb = 1024 + memorySeek.progress * 512
                cpuCount = cpuSeek.progress + 1
                displayResolution = resolutionSpinner.selectedItem.toString()
                performanceMode = modeSpinner.selectedItem.toString()
                savePreferences()
                appendLog("配置已保存：RAM ${memoryMb} MiB / ${cpuCount} vCPU / $displayResolution / $performanceMode（尚未作用于 VM）")
            }.show()
    }

    private fun refreshNativeStatus() {
        val report = if (NativeBridge.isLoaded) {
            try { NativeBridge.nativeGetEngineReport() } catch (error: Throwable) { "原生库调用失败：${error.message}" }
        } else {
            "Rust JNI 动态库未加载。请在构建前安装 Rust、cargo-ndk 和 Android NDK。"
        }
        engineStatusView.text = if (NativeBridge.isLoaded) "原生库已加载 · 阶段 1 A64 DBT 前端已接入\n$report" else report
    }

    private fun runJitProbe() {
        if (!NativeBridge.isLoaded) {
            appendLog("JIT 自检无法运行：Rust JNI 库未加载。")
            toast("原生库未加载")
            return
        }
        ioExecutor.execute {
            val result = try { NativeBridge.nativeProbeJit() } catch (error: Throwable) { "JIT 探针异常：${error.message}" }
            runOnUiThread { appendLog(result); toast("JIT 内存权限探测已完成") }
        }
    }

    /** 在后台线程执行同一循环 TB 的解释器/native 机器码对照跑分。 */
    private fun runJitBenchmark() {
        if (!NativeBridge.isLoaded) {
            appendLog("JIT 性能自测无法运行：Rust JNI 库未加载。")
            toast("原生库未加载")
            return
        }
        ioExecutor.execute {
            val result = try { NativeBridge.nativeRunJitBenchmark() }
            catch (error: Throwable) { "JIT 性能自测异常：${error.message}" }
            runOnUiThread {
                appendLog(result)
                toast(if (result.startsWith("JIT 性能自测 PASS")) "JIT 自测完成" else "JIT 自测失败或仅运行解释器")
            }
        }
    }

    private fun runDbtSelfTest() {
        if (!NativeBridge.isLoaded) {
            appendLog("A64 ELF 自测无法运行：Rust JNI 动态库未加载。")
            toast("原生库未加载")
            return
        }
        ioExecutor.execute {
            val result = try { NativeBridge.nativeRunDbtSelfTest() } catch (error: Throwable) { "A64 ELF 自测异常：${error.message}" }
            runOnUiThread { appendLog(result); toast(if (result.startsWith("PASS")) "A64 ELF 自测通过" else "A64 ELF 自测失败") }
        }
    }

    /** 在后台执行 NEON/AdvSIMD 裸 ELF，自测向量整数和浮点结果。 */
    private fun runNeonSelfTest() {
        if (!NativeBridge.isLoaded) {
            appendLog("AdvSIMD 自测无法运行：Rust JNI 动态库未加载。")
            toast("原生库未加载")
            return
        }
        ioExecutor.execute {
            val result = try { NativeBridge.nativeRunNeonSelfTest() } catch (error: Throwable) { "AdvSIMD 自测异常：${error.message}" }
            runOnUiThread { appendLog(result); toast(if (result.startsWith("PASS")) "AdvSIMD 自测通过" else "AdvSIMD 自测失败") }
        }
    }

    /** 在后台执行 FP16 原生 AdvSIMD ELF；宿主缺少 ASIMDHP 时由原生层拒绝运行。 */
    private fun runFp16SelfTest() {
        if (!NativeBridge.isLoaded) {
            appendLog("FP16 自测无法运行：Rust JNI 动态库未加载。")
            toast("原生库未加载")
            return
        }
        ioExecutor.execute {
            val result = try { NativeBridge.nativeRunFp16SelfTest() } catch (error: Throwable) { "FP16 自测异常：${error.message}" }
            runOnUiThread { appendLog(result); toast(if (result.startsWith("PASS")) "FP16 自测通过" else "FP16 自测未通过") }
        }
    }

    /** 验证 BL 静态 LinkCell、BLR 动态查表与 RET 返回地址直链。 */
    private fun runCallChainSelfTest() {
        if (!NativeBridge.isLoaded) {
            appendLog("调用链自测无法运行：Rust JNI 动态库未加载。")
            toast("原生库未加载")
            return
        }
        ioExecutor.execute {
            val result = try { NativeBridge.nativeRunCallChainSelfTest() } catch (error: Throwable) { "调用链自测异常：${error.message}" }
            runOnUiThread { appendLog(result); toast(if (result.startsWith("PASS")) "调用链自测通过" else "调用链自测失败") }
        }
    }

    /** Probe the real RAW pread backend for the selected IMG/RAW disk. Read-only; not a VM attach operation. */
    private fun runRawBlockProbe() {
        val image = images.firstOrNull { it.id == selectedImageId }
        if (image == null) {
            toast("请先选择 RAW / IMG 磁盘")
            return
        }
        if (image.format.uppercase() !in setOf("RAW", "IMG", "BIN")) {
            appendLog("RAW 块层探测仅适用于 RAW/IMG/BIN；当前选择为 ${image.format}。")
            toast("请选择 RAW / IMG 镜像")
            return
        }
        if (!NativeBridge.isLoaded) {
            appendLog("RAW 块层探测无法运行：Rust JNI 动态库未加载。")
            toast("原生库未加载")
            return
        }
        ioExecutor.execute {
            val result = try {
                openImageDescriptor(image)?.use { descriptor ->
                    NativeBridge.nativeProbeRawDiskFd(descriptor.fd, 512)
                } ?: "无法打开所选磁盘文件描述符。"
            } catch (error: Throwable) {
                "RAW 块层探测异常：${error.message}"
            }
            runOnUiThread {
                appendLog(result)
                toast(if (result.startsWith("PASS")) "RAW 块层探测通过" else "RAW 块层探测未通过")
            }
        }
    }

    /**
     * Exercises the real default GuestMachine profile using DiskDepot's common
     * VirtualBlockDevice interface. RAW/IMG/BIN and QCOW2 readers are accepted;
     * the native side attaches the Kotlin device to the Guest NVMe BlockDevice
     * and verifies LBA0 through PCI/queues/PRP DMA. VirtIO-Net is enumerated at
     * the same time and deliberately remains link-down until a host backend is
     * implemented. This is not a Windows boot test.
     */
    private fun runDefaultGuestHardwareProbe(overlay: DiskDepotRepository.OverlayInfo? = null) {
        val image = if (overlay == null) images.firstOrNull { it.id == selectedImageId } else null
        if (overlay == null && image == null) {
            toast("请先选择 DiskDepot 磁盘")
            return
        }
        if (overlay == null && image?.isManaged != true) {
            appendLog("默认 GuestMachine 全链路自测要求磁盘已导入 DiskDepot。")
            toast("请先导入 DiskDepot")
            return
        }
        val managedPath = overlay?.basePath ?: image?.managedPath
        val format = (overlay?.baseFormat ?: image?.format).orEmpty().uppercase()
        if (managedPath.isNullOrBlank() || format !in setOf("RAW", "IMG", "BIN", "QCOW2")) {
            appendLog("当前格式 $format 尚无可用的 DiskDepot VirtualBlockDevice 读取器。")
            toast("该磁盘格式暂不支持")
            return
        }
        if (!NativeBridge.isLoaded) {
            appendLog("默认 GuestMachine 自测无法运行：Rust JNI 原生库未加载。")
            toast("原生库未加载")
            return
        }
        val progress = ProgressDialog(this).apply {
            setTitle(if (overlay == null) "默认 GuestMachine 全链路自测" else "COW + Guest NVMe 全链路自测")
            setMessage(if (overlay == null) {
                "正在挂接 DiskDepot → NVMe，并检查 VirtIO-Net PCI、PRP DMA 与 GIC…"
            } else {
                "正在校验基础镜像指纹并挂接 JournalOverlay → NVMe，同时检查 VirtIO-Net PCI 与 PRP DMA…"
            })
            setCancelable(false)
            isIndeterminate = true
            show()
        }
        ioExecutor.execute {
            val result = try {
                DiskDepotRepository.openManagedBlockDevice(this, managedPath, overlay?.overlayPath).use { disk ->
                    NativeBridge.nativeProbeDefaultGuestMachine(disk)
                }
            } catch (error: Throwable) {
                "默认 GuestMachine 全链路自测异常：${error.localizedMessage ?: error.javaClass.simpleName}"
            }
            runOnUiThread {
                if (!isFinishing) progress.dismiss()
                appendLog(if (overlay == null) result else "JournalOverlay · ${overlay.baseFileName}\n$result")
                toast(if (result.startsWith("PASS")) "默认 NVMe + VirtIO 设备路径通过" else "默认硬件全链路自测未通过")
                AlertDialog.Builder(this)
                    .setTitle(if (overlay == null) "默认硬件全链路自测" else "COW + Guest NVMe 自测")
                    .setMessage(result)
                    .setPositiveButton("确定", null)
                    .show()
            }
        }
    }

    /** 在后台执行自修改代码 ELF，验证 4 KiB 页缓存失效与重译。 */
    private fun runSmcSelfTest() {
        if (!NativeBridge.isLoaded) {
            appendLog("SMC 自测无法运行：Rust JNI 动态库未加载。")
            toast("原生库未加载")
            return
        }
        ioExecutor.execute {
            val result = try { NativeBridge.nativeRunSmcSelfTest() } catch (error: Throwable) { "SMC 自测异常：${error.message}" }
            runOnUiThread { appendLog(result); toast(if (result.startsWith("PASS")) "SMC 重译自测通过" else "SMC 重译自测失败") }
        }
    }

    private fun startSelectedImage() {
        val image = images.firstOrNull { it.id == selectedImageId }
        if (image == null) {
            toast("请先导入并选择镜像")
            return
        }
        if (!image.isHeaderCheckSupported) {
            appendLog("暂不能进入启动检查：${image.format} 已收录，但对应原生磁盘格式解析器尚未接入。")
            toast("该磁盘格式的运行后端尚未接入")
            return
        }
        if (!NativeBridge.isLoaded) {
            appendLog("不能启动：Rust JNI 原生库未加载。")
            return
        }
        ioExecutor.execute {
            val result = try {
                openImageDescriptor(image)?.use { pfd ->
                    NativeBridge.nativeStartVmFd(pfd.fd, image.fileName, memoryMb, cpuCount)
                } ?: "无法打开镜像文件描述符。"
            } catch (error: Throwable) {
                "启动请求失败：${error.message}"
            }
            runOnUiThread { appendLog("启动检查结果：$result") }
        }
    }

    private fun openImageDescriptor(image: DiskImage): ParcelFileDescriptor? {
        return if (image.isManaged) {
            val file = File(image.managedPath ?: return null)
            if (!file.isFile || !file.canRead()) null
            else ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_ONLY)
        } else {
            if (image.uri.isBlank()) null else contentResolver.openFileDescriptor(Uri.parse(image.uri), "r")
        }
    }

    private fun powerControl(action: String) {
        if (!NativeBridge.isLoaded) {
            appendLog("$action：原生引擎未加载。")
            return
        }
        ioExecutor.execute {
            val result = try { NativeBridge.nativePowerControl(action) } catch (error: Throwable) { "控制请求失败：${error.message}" }
            runOnUiThread { appendLog(result) }
        }
    }

    private fun onGuestGesture(description: String, x: Int, y: Int, button: Int) {
        if (button != 0 && NativeBridge.isLoaded) {
            ioExecutor.execute {
                val result = try { NativeBridge.nativeSendPointer(x, y, button, 0) } catch (error: Throwable) { "触控桥接异常：${error.message}" }
                runOnUiThread { appendLog("$description · $result") }
            }
        }
    }

    private fun toggleKeyboard() {
        keyboardContainer.visibility = if (keyboardContainer.visibility == View.VISIBLE) View.GONE else View.VISIBLE
    }

    private fun buildVirtualKeyboard() {
        keyboardContainer.removeAllViews()
        val keyCard = card()
        keyCard.addView(label("虚拟键盘 · USB HID 键码映射预留", 12f, 0xFF59636E.toInt(), true))
        val rows = listOf(
            listOf("1", "2", "3", "4", "5", "6", "7", "8", "9", "0"),
            listOf("Q", "W", "E", "R", "T", "Y", "U", "I", "O", "P"),
            listOf("A", "S", "D", "F", "G", "H", "J", "K", "L"),
            listOf("Z", "X", "C", "V", "B", "N", "M", "⌫", "↵"),
            listOf("ESC", "TAB", "CTRL", "ALT", "WIN", "SPACE")
        )
        val hid = mapOf(
            "1" to 30, "2" to 31, "3" to 32, "4" to 33, "5" to 34, "6" to 35, "7" to 36, "8" to 37, "9" to 38, "0" to 39,
            "A" to 4, "B" to 5, "C" to 6, "D" to 7, "E" to 8, "F" to 9, "G" to 10, "H" to 11, "I" to 12, "J" to 13,
            "K" to 14, "L" to 15, "M" to 16, "N" to 17, "O" to 18, "P" to 19, "Q" to 20, "R" to 21, "S" to 22,
            "T" to 23, "U" to 24, "V" to 25, "W" to 26, "X" to 27, "Y" to 28, "Z" to 29,
            "⌫" to 42, "↵" to 40, "ESC" to 41, "TAB" to 43, "CTRL" to 224, "ALT" to 226, "WIN" to 227, "SPACE" to 44
        )
        rows.forEach { row ->
            val line = horizontal().apply { gravity = Gravity.CENTER }
            row.forEach { key ->
                val button = TextView(this).apply {
                    text = key
                    gravity = Gravity.CENTER
                    textSize = if (key.length > 1) 10f else 13f
                    setTextColor(0xFF242A31.toInt())
                    background = rounded(0xFFE9EDF1.toInt(), 999)
                    setPadding(dp(2), dp(10), dp(2), dp(10))
                    setOnClickListener { sendVirtualKey(hid[key] ?: 0, key) }
                }
                val weight = if (key == "SPACE") 3f else 1f
                line.addView(button, LinearLayout.LayoutParams(0, dp(40), weight).apply {
                    setMargins(dp(2), dp(3), dp(2), dp(3))
                })
            }
            keyCard.addView(line)
        }
        keyCard.addView(label("键盘界面已搭建；Guest HID 设备和 Windows 输入通道尚未实现。", 10f, 0xFF77808A.toInt()).apply {
            setPadding(0, dp(7), 0, 0)
        })
        keyboardContainer.addView(keyCard)
    }

    private fun sendVirtualKey(code: Int, key: String) {
        if (!NativeBridge.isLoaded) {
            appendLog("按键 $key：原生库未加载。")
            return
        }
        ioExecutor.execute {
            val result = try { NativeBridge.nativeSendKey(code) } catch (error: Throwable) { "按键桥接异常：${error.message}" }
            runOnUiThread { appendLog("按键 $key：$result") }
        }
    }

    private fun scrollToImages() {
        imageSection.requestFocus()
        imageSection.post { imageSection.requestRectangleOnScreen(android.graphics.Rect(0, 0, imageSection.width, imageSection.height), true) }
    }

    private fun appendLog(message: String) {
        if (!::logView.isInitialized) return
        val timestamp = java.text.SimpleDateFormat("HH:mm:ss", java.util.Locale.getDefault()).format(java.util.Date())
        val old = logView.text.toString().lines().takeLast(24)
        logView.text = (old + "[$timestamp] $message").joinToString("\n")
    }

    private fun toast(message: String) = Toast.makeText(this, message, Toast.LENGTH_SHORT).show()

    private fun formatBytes(bytes: Long): String {
        if (bytes <= 0) return "大小未知"
        val value = bytes.toDouble()
        return when {
            value >= 1024.0 * 1024.0 * 1024.0 -> "${DecimalFormat("0.00").format(value / (1024.0 * 1024.0 * 1024.0))} GiB"
            value >= 1024.0 * 1024.0 -> "${DecimalFormat("0.0").format(value / (1024.0 * 1024.0))} MiB"
            else -> "${DecimalFormat("0").format(value / 1024.0)} KiB"
        }
    }

    private fun card(): LinearLayout = LinearLayout(this).apply {
        orientation = LinearLayout.VERTICAL
        setPadding(dp(14), dp(13), dp(14), dp(13))
        background = rounded(0xFFFFFFFF.toInt(), 24).apply { setStroke(dp(1), 0xFFE6E9ED.toInt()) }
        elevation = dp(1).toFloat()
    }

    private fun horizontal(): LinearLayout = LinearLayout(this).apply {
        orientation = LinearLayout.HORIZONTAL
    }

    private fun label(text: String, size: Float, color: Int, bold: Boolean = false): TextView = TextView(this).apply {
        this.text = text
        textSize = size
        setTextColor(color)
        if (bold) setTypeface(typeface, Typeface.BOLD)
        includeFontPadding = true
    }

    private fun actionButton(text: String, primary: Boolean, action: () -> Unit): TextView = TextView(this).apply {
        this.text = text
        textSize = 12f
        gravity = Gravity.CENTER
        minWidth = dp(72)
        setTextColor(if (primary) 0xFFFFFFFF.toInt() else 0xFF303842.toInt())
        typeface = Typeface.DEFAULT_BOLD
        setPadding(dp(12), dp(12), dp(12), dp(12))
        background = rounded(if (primary) 0xFF303943.toInt() else 0xFFE9EDF1.toInt(), 999)
        elevation = if (primary) dp(1).toFloat() else 0f
        minHeight = dp(42)
        setOnClickListener { action() }
    }

    private fun rounded(color: Int, radiusDp: Int): GradientDrawable = GradientDrawable().apply {
        setColor(color)
        cornerRadius = dp(radiusDp).toFloat()
    }

    private fun weightedParams(): LinearLayout.LayoutParams = LinearLayout.LayoutParams(0, -2, 1f)

    private fun marginParams(top: Int = 0, bottom: Int = 0): LinearLayout.LayoutParams =
        LinearLayout.LayoutParams(-1, -2).apply {
            topMargin = dp(top)
            bottomMargin = dp(bottom)
        }

    private fun dp(value: Int): Int = (value * resources.displayMetrics.density).toInt()
}
