//! JitaraVM 原生层（保留 Stage1D JNI ABI）：阶段 1 A64 指令子集、静态 ELF/PL011 自测与 Android code cache。

mod arm64_mmu;
mod block_device;
mod block_registry;
mod code_cache;
mod elf_runner;
mod firmware;
mod gicv3;
mod guest_bus;
mod guest_cpu;
mod guest_exception;
mod guest_memory;
mod guest_mmu;
mod guest_timer;
mod image;
mod jit_probe;
mod jni_block_device;
mod machine;
mod native_lowering;
mod nvme;
mod pci_nvme;
mod psci;
mod translator;
mod virtio_net;

use jni::objects::{JByteArray, JObject, JString};
use jni::sys::{jboolean, jbyteArray, jint, jlong, jstring};
use jni::JNIEnv;
use std::cell::RefCell;
use std::os::fd::RawFd;

fn jstring_out(env: &mut JNIEnv, value: String) -> jstring {
    env.new_string(value)
        .map(|s| s.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

const MAX_JNI_BLOCK_TRANSFER: usize = 1024 * 1024;

thread_local! {
    static LAST_BLOCK_ERROR: RefCell<String> = RefCell::new(String::new());
}

fn set_block_error(message: impl Into<String>) {
    LAST_BLOCK_ERROR.with(|slot| *slot.borrow_mut() = message.into());
}

fn clear_block_error() {
    set_block_error(String::new());
}

#[no_mangle]
pub extern "system" fn Java_com_droidwin_arm64_NativeBridge_nativeOpenRawBlockDevice(
    mut env: JNIEnv,
    _this: JObject,
    fd: jint,
    sector_size: jint,
) -> jstring {
    let result = if sector_size < 0 {
        Err(block_device::BlockError::InvalidSectorSize)
    } else {
        block_registry::global_registry().open_raw_fd(fd as RawFd, sector_size as u32)
    };
    let message = match result {
        Ok((handle, geometry)) => {
            clear_block_error();
            format!(
                "OK|{handle}|{}|{}|{}",
                geometry.capacity_bytes, geometry.sector_size, geometry.writable as u8
            )
        }
        Err(error) => {
            set_block_error(error.to_string());
            format!("ERR|{error}")
        }
    };
    jstring_out(&mut env, message)
}

#[no_mangle]
pub extern "system" fn Java_com_droidwin_arm64_NativeBridge_nativeReadBlockSectors(
    mut env: JNIEnv,
    _this: JObject,
    handle: jlong,
    lba: jlong,
    byte_count: jint,
) -> jbyteArray {
    if handle <= 0 || lba < 0 || byte_count <= 0 || byte_count as usize > MAX_JNI_BLOCK_TRANSFER {
        set_block_error("读取参数无效或超过 1 MiB 单次传输上限");
        return std::ptr::null_mut();
    }
    let mut buffer = vec![0u8; byte_count as usize];
    match block_registry::global_registry().read(handle as u64, lba as u64, &mut buffer) {
        Ok(()) => {
            clear_block_error();
            match env.byte_array_from_slice(&buffer) {
                Ok(array) => array.into_raw(),
                Err(error) => {
                    set_block_error(format!("创建 Java 读取缓冲区失败：{error}"));
                    std::ptr::null_mut()
                }
            }
        }
        Err(error) => {
            set_block_error(error.to_string());
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_com_droidwin_arm64_NativeBridge_nativeWriteBlockSectors(
    mut env: JNIEnv,
    _this: JObject,
    handle: jlong,
    lba: jlong,
    input: JByteArray,
) -> jboolean {
    if handle <= 0 || lba < 0 {
        set_block_error("写入句柄或 LBA 无效");
        return 0;
    }
    // Check Java array length before copying it into a Rust Vec. This prevents
    // an oversized JNI call from forcing an unbounded allocation before the
    // 1 MiB transfer limit is applied.
    let input_len = match env.get_array_length(&input) {
        Ok(length) => length as usize,
        Err(error) => {
            set_block_error(format!("读取 Java 写入缓冲区长度失败：{error}"));
            return 0;
        }
    };
    if input_len == 0 || input_len > MAX_JNI_BLOCK_TRANSFER {
        set_block_error("写入缓冲区为空或超过 1 MiB 单次传输上限");
        return 0;
    }
    let bytes = match env.convert_byte_array(&input) {
        Ok(bytes) => bytes,
        Err(error) => {
            set_block_error(format!("读取 Java 写入缓冲区失败：{error}"));
            return 0;
        }
    };
    match block_registry::global_registry().write(handle as u64, lba as u64, &bytes) {
        Ok(()) => { clear_block_error(); 1 }
        Err(error) => { set_block_error(error.to_string()); 0 }
    }
}

#[no_mangle]
pub extern "system" fn Java_com_droidwin_arm64_NativeBridge_nativeFlushBlockDevice(
    _env: JNIEnv,
    _this: JObject,
    handle: jlong,
) -> jboolean {
    if handle <= 0 {
        set_block_error("块设备句柄无效");
        return 0;
    }
    match block_registry::global_registry().flush(handle as u64) {
        Ok(()) => { clear_block_error(); 1 }
        Err(error) => { set_block_error(error.to_string()); 0 }
    }
}

#[no_mangle]
pub extern "system" fn Java_com_droidwin_arm64_NativeBridge_nativeCloseBlockDevice(
    _env: JNIEnv,
    _this: JObject,
    handle: jlong,
) -> jboolean {
    if handle <= 0 {
        set_block_error("块设备句柄无效");
        return 0;
    }
    match block_registry::global_registry().close(handle as u64) {
        Ok(()) => { clear_block_error(); 1 }
        Err(error) => { set_block_error(error.to_string()); 0 }
    }
}

#[no_mangle]
pub extern "system" fn Java_com_droidwin_arm64_NativeBridge_nativeGetLastBlockDeviceError(
    mut env: JNIEnv,
    _this: JObject,
) -> jstring {
    let message = LAST_BLOCK_ERROR.with(|slot| slot.borrow().clone());
    jstring_out(&mut env, message)
}

#[no_mangle]
pub extern "system" fn Java_com_droidwin_arm64_NativeBridge_nativeGetEngineReport(
    mut env: JNIEnv,
    _this: JObject,
) -> jstring {
    let probe = jit_probe::probe_wx_transition();
    let arch = std::env::consts::ARCH;
    let report = format!(
        "宿主架构：{arch}\n系统页大小：{} bytes\nRW→RX mmap 探测：{}\n\n阶段 1 当前实现：ARM64 主机将受支持的 A64 TB 降低为宿主机器码；标量 FP、受支持的 AdvSIMD 向量运算直接使用 Q0-Q31，访存/系统寄存器/exclusive/LSE 通过窄 helper。静态 B/BL/条件分支使用 release/acquire LinkCell；BR/BLR/RET 命中 4096 项 direct-mapped native dispatch table 后直接 BR，未命中回 runner；BL 使用静态 LinkCell，RET 使用 X30 中的 guest 返回地址查表。4 KiB guest 代码页仍使用软件写检测并在写入后失效/重译（不是 SIGSEGV 硬件写保护）。\nAdvSIMD 覆盖：直接发射的受限指令白名单包含 DUP/INS/EXT/REV16/REV32/REV64、TRN/ZIP/UZP、ADDV/MAXV/MINV、SMULL/UMULL、LD1/LD2/LD3/LD4 与 ST1/ST2/ST3/ST4（Q=1、无 post-index）、向量 FP32/FP64 和基础 FP16 FADD/FSUB/FMUL/FDIV。FP16 执行前检查 HWCAP_ASIMDHP。未覆盖完整 AdvSIMD：缺少复杂转换/舍入、crypto、全部 lane/复制形式以及带 post-index 的结构化访存。硬件 SIGSEGV 写保护尚未实现，SMC 仍是软件写检查。\n已增加 RAW regular-file positioned-I/O 块后端（pread/pwrite/fdatasync）及只读 JNI 探测；默认机器配置为 NVMe 系统盘 + 现代 VirtIO-Net PCI 网络设备，GPU 显示设备暂不启用。VirtIO-Net 已提供 PCI vendor capabilities、feature negotiation、RX/TX split virtqueue、Guest DMA 范围校验和 INTx/GIC SPI 模型；默认 Offline backend 报告 link-down，Android NAT/真实网络上行仍未连接。NVMe 使用 ECAM/PCI BAR0、队列和 PRP DMA 访问 GuestRam。Guest CPU 仍是受限指令集解释执行路径，原生 JIT 尚未接入新 GuestMachine。当前不能启动 Windows 镜像。",
        probe.page_size,
        if probe.rw_to_rx_allowed { "允许（仅权限切换探测）" } else { "失败/被系统策略阻止" }
    );
    jstring_out(&mut env, report)
}

#[no_mangle]
pub extern "system" fn Java_com_droidwin_arm64_NativeBridge_nativeProbeJit(
    mut env: JNIEnv,
    _this: JObject,
) -> jstring {
    let probe = jit_probe::probe_wx_transition();
    let status = if probe.rw_to_rx_allowed {
        format!("PASS：系统允许匿名页 RW→RX 切换（页大小 {} bytes）。未执行机器码，尚不能证明 JIT 运行可行。", probe.page_size)
    } else {
        format!("BLOCKED：RW→RX 切换失败，errno={:?}。后续需检查 Android 版本、ROM/SELinux 与内存映射策略。", probe.error_code)
    };
    jstring_out(&mut env, status)
}

#[no_mangle]
pub extern "system" fn Java_com_droidwin_arm64_NativeBridge_nativeProbeRawDiskFd(
    mut env: JNIEnv,
    _this: JObject,
    fd: jint,
    sector_size: jint,
) -> jstring {
    let result = if sector_size < 0 {
        Err(block_device::BlockError::InvalidSectorSize)
    } else {
        block_device::RawBlockDevice::from_fd(fd as RawFd, sector_size as u32).and_then(|device| {
            let (geometry, non_zero) = block_device::probe_first_sector(&device)?;
            Ok(format!(
                "PASS：RAW positioned-I/O 块后端只读探测通过\n容量：{} bytes（{:.2} GiB）\n逻辑扇区：{} bytes · 扇区数：{}\n首扇区：可读取 · 非零字节：{}\n访问方式：pread / 独立文件偏移\n注意：这是 RAW 块层自检，不代表已经连接 Windows NVMe 或可以启动 Windows。",
                geometry.capacity_bytes,
                geometry.capacity_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
                geometry.sector_size,
                geometry.sector_count,
                non_zero
            ))
        })
    };
    let message = result.unwrap_or_else(|error| format!("RAW 块层探测失败：{error}"));
    jstring_out(&mut env, message)
}

#[no_mangle]
pub extern "system" fn Java_com_droidwin_arm64_NativeBridge_nativeProbeNvmeModel(
    mut env: JNIEnv,
    _this: JObject,
    fd: jint,
    sector_size: jint,
) -> jstring {
    if sector_size < 0 {
        return jstring_out(&mut env, "NVMe 模型探测失败：扇区大小无效".to_string());
    }
    let registry = block_registry::global_registry();
    let opened = registry.open_raw_fd(fd as RawFd, sector_size as u32);
    let message = match opened {
        Ok((handle, geometry)) => {
            let backend = registry.acquire(handle);
            let probe_result = match backend {
                Ok(device) => {
                    let report = nvme::probe_block_device_through_nvme(device.clone());
                    drop(device);
                    report.map_err(|error| format!("NVMe 模型内部错误：{error:?}"))
                }
                Err(error) => Err(format!("获取原生块设备租约失败：{error}")),
            };
            let close_result = registry.close(handle);
            match (probe_result, close_result) {
                (Ok(report), Ok(())) => format!("{report}\n后端：RAW pread 块设备 · 容量：{} bytes", geometry.capacity_bytes),
                (Err(error), Ok(())) => error,
                (Ok(report), Err(error)) => format!("{report}\n临时设备句柄关闭失败：{error}"),
                (Err(probe), Err(close)) => format!("{probe}\n临时设备句柄关闭失败：{close}"),
            }
        }
        Err(error) => format!("NVMe 模型探测无法打开 RAW 后端：{error}"),
    };
    jstring_out(&mut env, message)
}

#[no_mangle]
pub extern "system" fn Java_com_droidwin_arm64_NativeBridge_nativeValidateImageFd(
    mut env: JNIEnv,
    _this: JObject,
    fd: jint,
    filename: JString,
) -> jstring {
    let name: String = env.get_string(&filename).map(|s| s.into()).unwrap_or_default();
    let result = image::validate_fd(fd as RawFd, &name);
    let message = match result {
        Ok(image::ImageCheck::Qcow2 { version, virtual_size }) => format!(
            "VALID：QCOW2 v{version}，虚拟容量 {:.2} GiB。仅验证文件头，不代表其中已安装 Windows。",
            virtual_size as f64 / (1024.0 * 1024.0 * 1024.0)
        ),
        Ok(image::ImageCheck::Raw { bytes }) => format!(
            "PLAUSIBLE：RAW IMG，文件大小 {:.2} GiB。IMG 无统一签名；这里只检查文件尺寸，无法确认 Windows 安装完整性。",
            bytes as f64 / (1024.0 * 1024.0 * 1024.0)
        ),
        Err(error) => format!("INVALID：{}", image::error_text(error)),
    };
    jstring_out(&mut env, message)
}

#[no_mangle]
pub extern "system" fn Java_com_droidwin_arm64_NativeBridge_nativeRunDbtSelfTest(
    mut env: JNIEnv,
    _this: JObject,
) -> jstring {
    let elf = elf_runner::hello_guest_elf();
    let result = match elf_runner::run_aarch64_elf(&elf, 10_000) {
        Ok(report) => {
            let output = String::from_utf8_lossy(&report.serial_output);
            if output == "hello from guest\n" && report.stopped_by_guest {
                format!(
                    "PASS：AArch64 ELF64 → decode → TB/IR → native lowering / fallback → PL011\n串口输出：{output}执行指令：{}\nNative TB：{}；Interpreter TB：{}；TB 缓存命中：{}\nSMC 页级失效 TB：{}\n后端：{}",
                    report.instruction_count, report.native_blocks_executed, report.interpreter_blocks_executed,
                    report.block_cache_hits, report.smc_invalidations, report.backend
                )
            } else {
                format!("FAIL：自测输出不符或 guest 未按 WFE 停机。输出={output:?}，执行指令={}，停机={}", report.instruction_count, report.stopped_by_guest)
            }
        }
        Err(error) => format!("FAIL：AArch64 ELF 自测失败：{error}"),
    };
    jstring_out(&mut env, result)
}

#[no_mangle]
pub extern "system" fn Java_com_droidwin_arm64_NativeBridge_nativeRunJitBenchmark(
    mut env: JNIEnv,
    _this: JObject,
) -> jstring {
    // 固定同一循环 TB，分别测解释器与 ARM64 native code cache。
    let result = elf_runner::run_jit_benchmark(250_000)
        .unwrap_or_else(|error| format!("JIT 性能自测 FAIL：{error}"));
    jstring_out(&mut env, result)
}

#[no_mangle]
pub extern "system" fn Java_com_droidwin_arm64_NativeBridge_nativeRunNeonSelfTest(
    mut env: JNIEnv,
    _this: JObject,
) -> jstring {
    let result = match elf_runner::run_neon_self_test() {
        Ok(report) if report.serial_output.as_slice() == b"E" && report.stopped_by_guest && (!cfg!(target_arch = "aarch64") || (report.native_blocks_executed > 0 && report.interpreter_blocks_executed == 0)) => format!(
            "PASS：扩展 AdvSIMD ELF 结果校验通过\nPL011：E\n指令数：{}；翻译块：{}；native TB：{}；解释 TB：{}\n覆盖：DUP/INS/EXT、REV16/32/64、TRN/ZIP/UZP、ADDV/MAXV/MINV、SMULL/UMULL、LD1/LD2/LD3/LD4、ST1/ST2/ST3/ST4、向量整数/FP32/FP64；FP16 单独测试。ARM64 上全部走 native lowering，不接受 AdvSIMD 解释回退。",
            report.instruction_count, report.translated_blocks, report.native_blocks_executed, report.interpreter_blocks_executed
        ),
        Ok(report) => format!("FAIL：AdvSIMD 结果不匹配，PL011={:?}，停机={}，指令数={}", report.serial_output, report.stopped_by_guest, report.instruction_count),
        Err(error) => format!("FAIL：AdvSIMD ELF 自测失败：{error}"),
    };
    jstring_out(&mut env, result)
}

#[no_mangle]
pub extern "system" fn Java_com_droidwin_arm64_NativeBridge_nativeRunFp16SelfTest(
    mut env: JNIEnv,
    _this: JObject,
) -> jstring {
    let result = match elf_runner::run_fp16_self_test() {
        Ok(report) if report.serial_output.as_slice() == b"H" && report.stopped_by_guest && report.native_blocks_executed > 0 && report.interpreter_blocks_executed == 0 => format!(
            "PASS：FP16 AdvSIMD ELF 结果校验通过\nPL011：H；native TB：{}；执行指令：{}\n覆盖：向量 FADD/FSUB/FMUL/FDIV .8H；宿主已声明 HWCAP_ASIMDHP。",
            report.native_blocks_executed, report.instruction_count
        ),
        Ok(report) => format!("FAIL：FP16 结果不匹配，PL011={:?}，停机={}，native TB={}", report.serial_output, report.stopped_by_guest, report.native_blocks_executed),
        Err(error) => format!("FP16 未运行或失败：{error}"),
    };
    jstring_out(&mut env, result)
}

#[no_mangle]
pub extern "system" fn Java_com_droidwin_arm64_NativeBridge_nativeRunCallChainSelfTest(
    mut env: JNIEnv,
    _this: JObject,
) -> jstring {
    let result = match elf_runner::run_call_chain_self_test() {
        Ok(report) if report.serial_output.as_slice() == b"C" && report.stopped_by_guest &&
            (!cfg!(target_arch = "aarch64") || (report.native_blocks_executed > 0 && report.interpreter_blocks_executed == 0 && report.indirect_link_hits > 0)) => format!(
                "PASS：BLR/RET native 动态调用链验证通过\nPL011：C；native TB：{}；总直链：{}；BLR/RET 查表命中：{}\n说明：首次目标 miss 返回 runner 完成编译，后续调用和返回通过 dispatch table 直接 BR。",
                report.native_blocks_executed, report.direct_link_hits, report.indirect_link_hits
            ),
        Ok(report) => format!("FAIL：调用链验证失败，PL011={:?}，总直链={}，动态命中={}，解释 TB={}",
            report.serial_output, report.direct_link_hits, report.indirect_link_hits, report.interpreter_blocks_executed),
        Err(error) => format!("FAIL：BLR/RET ELF 自测失败：{error}"),
    };
    jstring_out(&mut env, result)
}

#[no_mangle]
pub extern "system" fn Java_com_droidwin_arm64_NativeBridge_nativeRunSmcSelfTest(
    mut env: JNIEnv,
    _this: JObject,
) -> jstring {
    let result = match elf_runner::run_smc_self_test() {
        Ok(report) if report.serial_output.as_slice() == b"S" && report.stopped_by_guest && report.smc_pages_invalidated >= 1 && report.smc_invalidations >= 2 && (!cfg!(target_arch = "aarch64") || (report.native_blocks_executed > 0 && report.interpreter_blocks_executed == 0)) => format!(
            "PASS：自修改代码页失效与重译验证通过\nPL011：S\n指令数：{}；累计翻译块：{}；失效 TB：{}；失效代码页：{}；native 直链：{}\n机制：旧 MOVZ W2,#0 必须被改写成 MOVZ W2,#1；只有按 4 KiB 页失效并重译后才能通过比较。",
            report.instruction_count, report.translated_blocks, report.smc_invalidations, report.smc_pages_invalidated, report.direct_link_hits
        ),
        Ok(report) => format!("FAIL：SMC 验证不完整，PL011={:?}，失效 TB={}，翻译块={}，停机={}", report.serial_output, report.smc_invalidations, report.translated_blocks, report.stopped_by_guest),
        Err(error) => format!("FAIL：SMC ELF 自测失败：{error}"),
    };
    jstring_out(&mut env, result)
}

/// End-to-end probe using the exact Kotlin DiskDepot VirtualBlockDevice
/// (RAW, QCOW2 or JournalOverlay) as the default GuestMachine NVMe backend.
/// This exercises NVMe through the same GuestSystemBus that also enumerates
/// the default VirtIO-Net endpoint; it does not start Windows or a guest OS.
#[no_mangle]
pub extern "system" fn Java_com_droidwin_arm64_NativeBridge_nativeProbeDefaultGuestMachine(
    mut env: JNIEnv,
    _this: JObject,
    disk: JObject,
) -> jstring {
    let result = match jni_block_device::JniVirtualBlockDevice::from_java(&mut env, disk) {
        Ok(device) => {
            let backend: std::sync::Arc<dyn block_device::BlockDevice> = std::sync::Arc::new(device);
            machine::probe_default_hardware_profile(backend)
        }
        Err(error) => Err(error),
    };
    jstring_out(&mut env, result.unwrap_or_else(|error| format!("GuestMachine 默认硬件探测失败：{error}")))
}

#[no_mangle]
pub extern "system" fn Java_com_droidwin_arm64_NativeBridge_nativeStartVmFd(
    mut env: JNIEnv,
    _this: JObject,
    fd: jint,
    filename: JString,
    _ram_mb: jint,
    _cpu_count: jint,
) -> jstring {
    let name: String = env.get_string(&filename).map(|s| s.into()).unwrap_or_default();
    let result = match image::validate_fd(fd as RawFd, &name) {
        Ok(image::ImageCheck::Qcow2 { version, virtual_size }) => format!(
            "镜像已通过 QCOW2 v{version} 文件头检查（{:.2} GiB）。当前阶段 1 的真实运行入口是 AArch64 静态 ELF + PL011 自测；尚无 Windows UEFI、ACPI、NVMe 和 EL1/MMU 平台，故不会把此磁盘镜像误当作可执行 ELF 或显示伪造的 Windows 启动画面。",
            virtual_size as f64 / (1024.0 * 1024.0 * 1024.0)
        ),
        Ok(image::ImageCheck::Raw { bytes }) => format!(
            "RAW IMG 文件尺寸检查通过（{:.2} GiB）。当前阶段 1 仅能运行 AArch64 静态 ELF 自测；Windows 镜像启动仍需完成阶段 2-6。",
            bytes as f64 / (1024.0 * 1024.0 * 1024.0)
        ),
        Err(error) => format!("镜像校验失败：{}", image::error_text(error)),
    };
    jstring_out(&mut env, result)
}

#[no_mangle]
pub extern "system" fn Java_com_droidwin_arm64_NativeBridge_nativePowerControl(
    mut env: JNIEnv,
    _this: JObject,
    action: JString,
) -> jstring {
    let action: String = env.get_string(&action).map(|s| s.into()).unwrap_or_default();
    jstring_out(&mut env, format!("没有运行中的 guest，因此当前不能执行 {action}。阶段 1 自测 guest 已在 WFE 停机后释放；系统电源控制将在平台/PSCI 阶段接入。"))
}

#[no_mangle]
pub extern "system" fn Java_com_droidwin_arm64_NativeBridge_nativeSendKey(
    mut env: JNIEnv,
    _this: JObject,
    key_code: jint,
) -> jstring {
    jstring_out(&mut env, format!("当前没有运行中的 guest，键码 {key_code} 未发送。HID/xHCI 输入路径属于设备模型阶段。"))
}

#[no_mangle]
pub extern "system" fn Java_com_droidwin_arm64_NativeBridge_nativeSendPointer(
    mut env: JNIEnv,
    _this: JObject,
    x: jint,
    y: jint,
    buttons: jint,
    wheel: jint,
) -> jstring {
    jstring_out(&mut env, format!("当前没有运行中的 guest，触控事件未发送（x={x}, y={y}, buttons={buttons}, wheel={wheel}）。HID/xHCI 输入路径属于设备模型阶段。"))
}

#[cfg(test)]
mod tests {
    use super::guest_mmu::*;

    #[test]
    fn software_mmu_smoke_test() {
        let mut mmu = SoftwarePageMap::default();
        let perms = PagePerms { read: true, write: false, execute: true };
        assert_eq!(mmu.map_page(0x4000, 0x8000, perms), Ok(()));
        assert_eq!(mmu.translate(0x4123, AccessType::Execute), Ok(0x8123));
        assert_eq!(mmu.translate(0x4123, AccessType::Write), Err(MmuError::PermissionDenied));
    }
}
