#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use sysinfo::{Pid, System};
use tauri::{AppHandle, Emitter, Manager, State};

const OSK: &str = "ourhardworkbythesewordsguardedpleasedontsteal(c)AppleComputerInc";
const MAX_LOG_LINES: usize = 2000;

// ───────────────────────────── Kiểu dữ liệu ─────────────────────────────

#[derive(Clone, Serialize, Deserialize, Debug, Default)]
struct VmConfig {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    image: String,
    #[serde(default)]
    image_kind: String, // "iso" | "disk"
    #[serde(default)]
    image_format: String, // raw | qcow2 | vmdk | vdi | vpc | vhdx
    #[serde(default)]
    os_family: String, // windows | linux | macos | android | unknown
    #[serde(default)]
    os_label: String,
    #[serde(default)]
    arch: String, // x86_64 | aarch64 | riscv64
    #[serde(default)]
    cpus: u32,
    #[serde(default)]
    ram_mb: u64,
    #[serde(default)]
    vga: String, // std | virtio | vmware | qxl | cirrus
    #[serde(default)]
    net: String, // e1000 | e1000e | rtl8139 | virtio-net-pci | vmxnet3
    #[serde(default)]
    disk_if: String, // ide | sata | virtio | nvme | usb
    #[serde(default)]
    firmware: String, // bios | uefi | default
    #[serde(default)]
    cpu: String,
    #[serde(default)]
    machine: String,
    #[serde(default)]
    accel: String,
    #[serde(default)]
    boot_order: String,
    #[serde(default)]
    system_disk: Option<String>,
    #[serde(default)]
    disk_size_gb: u32,
    #[serde(default)]
    extra_args: Vec<String>,
}

#[derive(Serialize)]
struct VmView {
    #[serde(flatten)]
    config: VmConfig,
    status: String, // stopped | running | paused
    pid: Option<u32>,
    uptime_s: u64,
}

struct Runtime {
    child: Child,
    qmp_port: u16,
    paused: bool,
    started: Instant,
    run_id: u128,
}

struct AppState {
    configs: Mutex<Vec<VmConfig>>,
    runtime: Arc<Mutex<HashMap<String, Runtime>>>,
    logs: Arc<Mutex<HashMap<String, Vec<String>>>>,
    sys: Mutex<System>,
}

#[derive(Clone, Copy)]
struct Diagnosis {
    code: &'static str,
    title: &'static str,
    detail: &'static str,
    fix: &'static str,
    fix_label: &'static str,
}

#[derive(Serialize)]
struct VmStat {
    id: String,
    cpu: f32,
    ram_mb: u64,
    paused: bool,
}

#[derive(Serialize)]
struct Stats {
    cpu: f32,
    ram_used_mb: u64,
    ram_total_mb: u64,
    vms: Vec<VmStat>,
}

#[derive(Serialize)]
struct QemuInfo {
    arch: String,
    binary: String,
    found: bool,
    version: String,
}

#[derive(Serialize)]
struct HostInfo {
    os: String,
    arch: String,
    cores: usize,
    ram_total_mb: u64,
    accel: String,
    qemu: Vec<QemuInfo>,
}

#[derive(Serialize)]
struct Screenshot {
    path: String,
    data_url: String,
}

// ───────────────────────────── Tiện ích chung ─────────────────────────────

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn data_dir(app: &AppHandle) -> PathBuf {
    let dir = app
        .path()
        .app_data_dir()
        .unwrap_or_else(|_| PathBuf::from("."));
    let _ = fs::create_dir_all(&dir);
    dir
}

fn host_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x86_64",
        "aarch64" => "aarch64",
        "riscv64" => "riscv64",
        _ => "other",
    }
}

fn best_accel(arch: &str) -> String {
    if arch != host_arch() {
        return "tcg".to_string();
    }
    match std::env::consts::OS {
        "linux" => {
            if Path::new("/dev/kvm").exists() {
                "kvm".to_string()
            } else {
                "tcg".to_string()
            }
        }
        "windows" => "whpx,kernel-irqchip=off".to_string(),
        "macos" => "hvf".to_string(),
        _ => "tcg".to_string(),
    }
}

fn default_cpu(arch: &str, accel: &str) -> String {
    match arch {
        "x86_64" => {
            if accel.starts_with("kvm") || accel.starts_with("hvf") {
                "host".to_string()
            } else {
                "max".to_string()
            }
        }
        "aarch64" => {
            if accel.starts_with("kvm") || accel.starts_with("hvf") {
                "host".to_string()
            } else {
                "max".to_string()
            }
        }
        "riscv64" => "rv64".to_string(),
        _ => "max".to_string(),
    }
}

fn push_log(logs: &Arc<Mutex<HashMap<String, Vec<String>>>>, id: &str, line: String) {
    if let Ok(mut map) = logs.lock() {
        let v = map.entry(id.to_string()).or_default();
        v.push(line);
        if v.len() > MAX_LOG_LINES {
            let drop_n = v.len() - MAX_LOG_LINES;
            v.drain(0..drop_n);
        }
    }
}

fn path_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(p) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&p));
    }
    for extra in [
        "/usr/bin",
        "/usr/local/bin",
        "/opt/homebrew/bin",
        "/opt/local/bin",
        "C:\\Program Files\\qemu",
        "C:\\Program Files (x86)\\qemu",
    ] {
        dirs.push(PathBuf::from(extra));
    }
    dirs
}

fn find_binary(name: &str) -> Option<PathBuf> {
    let file = if cfg!(windows) {
        format!("{}.exe", name)
    } else {
        name.to_string()
    };
    for d in path_dirs() {
        let p = d.join(&file);
        if p.exists() {
            return Some(p);
        }
    }
    None
}

fn qemu_binary_name(arch: &str) -> String {
    match arch {
        "aarch64" => "qemu-system-aarch64".to_string(),
        "riscv64" => "qemu-system-riscv64".to_string(),
        _ => "qemu-system-x86_64".to_string(),
    }
}

fn find_qemu(arch: &str) -> PathBuf {
    let name = qemu_binary_name(arch);
    find_binary(&name).unwrap_or_else(|| PathBuf::from(name))
}

fn find_firmware(arch: &str) -> Option<PathBuf> {
    let list: &[&str] = match arch {
        "x86_64" => &[
            "/usr/share/OVMF/OVMF_CODE.fd",
            "/usr/share/OVMF/OVMF_CODE_4M.fd",
            "/usr/share/edk2/ovmf/OVMF_CODE.fd",
            "/usr/share/edk2/x64/OVMF_CODE.fd",
            "/usr/share/edk2-ovmf/x64/OVMF_CODE.fd",
            "/usr/share/qemu/OVMF.fd",
            "/usr/share/ovmf/OVMF.fd",
            "/opt/homebrew/share/qemu/edk2-x86_64-code.fd",
            "/usr/local/share/qemu/edk2-x86_64-code.fd",
            "C:\\Program Files\\qemu\\share\\edk2-x86_64-code.fd",
        ],
        "aarch64" => &[
            "/usr/share/AAVMF/AAVMF_CODE.fd",
            "/usr/share/qemu-efi-aarch64/QEMU_EFI.fd",
            "/usr/share/edk2/aarch64/QEMU_EFI.fd",
            "/opt/homebrew/share/qemu/edk2-aarch64-code.fd",
            "/usr/local/share/qemu/edk2-aarch64-code.fd",
            "C:\\Program Files\\qemu\\share\\edk2-aarch64-code.fd",
        ],
        _ => &[],
    };
    list.iter().map(PathBuf::from).find(|p| p.exists())
}

fn free_port() -> Result<u16, String> {
    let l = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let port = l.local_addr().map_err(|e| e.to_string())?.port();
    Ok(port)
}

// ───────────────────────────── Auto-Preset ─────────────────────────────

fn probe_format(path: &str, ext: &str) -> String {
    if let Ok(mut f) = fs::File::open(path) {
        let mut head = [0u8; 8];
        if f.read(&mut head).unwrap_or(0) >= 4 {
            if &head[0..4] == b"QFI\xfb" {
                return "qcow2".into();
            }
            if &head[0..4] == b"KDMV" {
                return "vmdk".into();
            }
            if &head[0..4] == b"<<< " {
                return "vdi".into();
            }
            if &head[0..8] == b"conectix" {
                return "vpc".into();
            }
            if &head[0..8] == b"vhdxfile" {
                return "vhdx".into();
            }
        }
    }
    match ext {
        "qcow2" | "qcow" => "qcow2",
        "vmdk" => "vmdk",
        "vdi" => "vdi",
        "vhd" => "vpc",
        "vhdx" => "vhdx",
        _ => "raw",
    }
    .to_string()
}

fn tokens(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(|t| t.to_string())
        .collect()
}

fn build_preset(path: &str) -> VmConfig {
    let p = Path::new(path);
    let file = p
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("vm")
        .to_string();
    let stem = p
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("vm")
        .to_string();
    let lower = file.to_lowercase();
    let ext = p
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_lowercase();
    let toks = tokens(&lower);
    let has_tok = |t: &str| toks.iter().any(|x| x == t);
    let has_any = |keys: &[&str]| keys.iter().any(|k| lower.contains(k));

    let kind = if ext == "iso" { "iso" } else { "disk" };
    let fmt = if kind == "iso" {
        "raw".to_string()
    } else {
        probe_format(path, &ext)
    };

    // Kiến trúc
    let arch = if has_any(&["aarch64", "arm64", "armv8", "-arm", "_arm", "raspberry", "rpi"]) {
        "aarch64"
    } else if has_any(&["riscv"]) {
        "riscv64"
    } else {
        "x86_64"
    };

    // Họ hệ điều hành
    let family;
    let mut label = String::from("Hệ điều hành tuỳ chỉnh");
    if has_any(&[
        "macos", "osx", "mac_os", "sonoma", "ventura", "monterey", "bigsur", "big-sur",
        "sequoia", "opencore", "catalina", "mojave", "tahoe",
    ]) {
        family = "macos";
        label = "macOS (OpenCore/KVM)".into();
    } else if has_any(&["android", "bliss", "primeos", "lineage"]) {
        family = "android";
        label = if arch == "aarch64" {
            "Android (ARM)".into()
        } else {
            "Android-x86".into()
        };
    } else if toks
        .iter()
        .any(|t| t.starts_with("win") || t == "xp" || t == "w10" || t == "w11")
        || has_any(&["windows"])
    {
        family = "windows";
        label = if has_tok("xp") || has_any(&["winxp", "win_xp", "windowsxp"]) {
            "Windows XP"
        } else if has_any(&["vista"]) {
            "Windows Vista"
        } else if has_any(&["server"]) {
            "Windows Server"
        } else if has_tok("11") || has_any(&["win11", "w11", "windows11", "windows_11"]) {
            "Windows 11"
        } else if has_tok("10") || has_any(&["win10", "w10", "windows10", "windows_10"]) {
            "Windows 10"
        } else if has_any(&["8.1", "win8", "windows8", "windows_8"]) || has_tok("8") {
            "Windows 8/8.1"
        } else if has_tok("7") || has_any(&["win7", "windows7", "windows_7"]) {
            "Windows 7"
        } else {
            "Windows"
        }
        .to_string();
    } else if has_any(&[
        "ubuntu", "kali", "debian", "arch", "fedora", "mint", "manjaro", "opensuse",
        "centos", "alpine", "rocky", "pop-os", "popos", "parrot", "gentoo", "nixos",
        "tails", "linux", "zorin", "elementary", "puppy", "slackware", "void",
    ]) {
        family = "linux";
        label = if has_any(&["kali"]) {
            "Kali Linux"
        } else if has_any(&["ubuntu"]) {
            "Ubuntu"
        } else if has_any(&["debian"]) {
            "Debian"
        } else if has_any(&["manjaro"]) {
            "Manjaro"
        } else if has_any(&["arch"]) {
            "Arch Linux"
        } else if has_any(&["fedora"]) {
            "Fedora"
        } else if has_any(&["alpine"]) {
            "Alpine Linux"
        } else if has_any(&["mint"]) {
            "Linux Mint"
        } else if has_any(&["parrot"]) {
            "Parrot OS"
        } else {
            "Linux"
        }
        .to_string();
    } else {
        family = "unknown";
    }

    // Bảng thông số theo hệ điều hành
    // (cpus, ram, vga, net, disk_if, firmware, cpu_override, machine)
    let mut cpus: u32 = 2;
    let mut ram: u64 = 2048;
    let mut vga = "std";
    let mut net = "e1000";
    let mut disk_if = "sata";
    let mut fw = "bios";
    let mut cpu_override: Option<&str> = None;
    let mut machine = "q35";
    let mut extra: Vec<String> = Vec::new();

    match (family, label.as_str()) {
        ("windows", "Windows XP") => {
            cpus = 1;
            ram = 1024;
            net = "rtl8139";
            disk_if = "ide";
            cpu_override = Some("qemu64");
            machine = "pc";
        }
        ("windows", "Windows Vista") | ("windows", "Windows 7") => {
            cpus = 2;
            ram = 3072;
            disk_if = "ide";
            machine = "pc";
        }
        ("windows", "Windows 8/8.1") => {
            cpus = 2;
            ram = 4096;
        }
        ("windows", "Windows 10") => {
            cpus = 4;
            ram = 4096;
            net = "e1000e";
            fw = "uefi";
        }
        ("windows", "Windows 11") => {
            cpus = 4;
            ram = 6144;
            net = "e1000e";
            fw = "uefi";
        }
        ("windows", _) => {
            cpus = 4;
            ram = 4096;
            net = "e1000e";
        }
        ("macos", _) => {
            cpus = 4;
            ram = 8192;
            vga = "vmware";
            net = "vmxnet3";
            fw = "uefi";
            cpu_override = Some("Penryn");
            extra = vec![
                "-device".into(),
                format!("isa-applesmc,osk={}", OSK),
                "-smbios".into(),
                "type=2".into(),
                "-device".into(),
                "usb-kbd".into(),
                "-device".into(),
                "usb-mouse".into(),
            ];
        }
        ("android", _) => {
            cpus = 2;
            ram = 3072;
            vga = "virtio";
            net = "virtio-net-pci";
            disk_if = "virtio";
        }
        ("linux", l) => {
            cpus = 4;
            ram = match l {
                "Alpine Linux" => 1024,
                "Debian" => 2048,
                _ => 4096,
            };
            if l == "Alpine Linux" {
                cpus = 2;
            }
            vga = "virtio";
            net = "virtio-net-pci";
            disk_if = "virtio";
            fw = "uefi";
        }
        _ => {}
    }

    // Điều chỉnh theo kiến trúc khách
    let mut machine_s = machine.to_string();
    if arch == "aarch64" {
        machine_s = "virt".into();
        vga = "virtio";
        net = "virtio-net-pci";
        disk_if = "virtio";
        fw = "uefi";
        cpu_override = None;
        if ram < 2048 {
            ram = 2048;
        }
        extra.clear();
    } else if arch == "riscv64" {
        machine_s = "virt".into();
        vga = "virtio";
        net = "virtio-net-pci";
        disk_if = "virtio";
        fw = "default";
        cpu_override = None;
        extra.clear();
    }

    // Giới hạn theo phần cứng máy chủ
    let host_cores = std::thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(2);
    if cpus > host_cores {
        cpus = host_cores.max(1);
    }
    let mut sys = System::new();
    sys.refresh_memory();
    let total_mb = sys.total_memory() / 1024 / 1024;
    if total_mb > 0 {
        let cap = (total_mb / 2).max(512);
        if ram > cap {
            ram = (cap / 256) * 256;
        }
    }

    let accel = best_accel(arch);
    let cpu = match cpu_override {
        Some(c) => c.to_string(),
        None => default_cpu(arch, &accel),
    };

    VmConfig {
        id: String::new(),
        name: stem,
        image: path.to_string(),
        image_kind: kind.to_string(),
        image_format: fmt,
        os_family: family.to_string(),
        os_label: label,
        arch: arch.to_string(),
        cpus,
        ram_mb: ram,
        vga: vga.to_string(),
        net: net.to_string(),
        disk_if: disk_if.to_string(),
        firmware: fw.to_string(),
        cpu,
        machine: machine_s,
        accel,
        boot_order: if kind == "iso" { "dc".into() } else { "c".into() },
        system_disk: None,
        disk_size_gb: 40,
        extra_args: extra,
    }
}

// ───────────────────────────── Tạo dòng lệnh QEMU ─────────────────────────────

fn push_disk_args(args: &mut Vec<String>, arch: &str, disk_if: &str, path: &str, fmt: &str) {
    if arch == "x86_64" && disk_if == "ide" {
        args.push("-drive".into());
        args.push(format!("file={},format={},if=ide", path, fmt));
        return;
    }
    args.push("-drive".into());
    args.push(format!("file={},format={},if=none,id=hd0", path, fmt));
    match (arch, disk_if) {
        ("x86_64", "sata") => {
            args.extend(["-device".into(), "ich9-ahci,id=ahci".into()]);
            args.extend(["-device".into(), "ide-hd,drive=hd0,bus=ahci.0".into()]);
        }
        (_, "nvme") => {
            args.extend(["-device".into(), "nvme,drive=hd0,serial=allos0".into()]);
        }
        (_, "usb") => {
            args.extend(["-device".into(), "qemu-xhci,id=xhci0".into()]);
            args.extend(["-device".into(), "usb-storage,drive=hd0".into()]);
        }
        _ => {
            args.extend(["-device".into(), "virtio-blk-pci,drive=hd0".into()]);
        }
    }
}

fn build_args(cfg: &VmConfig, qmp_port: u16, fw: Option<&PathBuf>) -> Vec<String> {
    let mut a: Vec<String> = Vec::new();
    a.extend(["-name".into(), cfg.name.clone()]);
    a.extend([
        "-machine".into(),
        format!("{},accel={}", cfg.machine, cfg.accel),
    ]);
    a.extend(["-cpu".into(), cfg.cpu.clone()]);
    a.extend(["-smp".into(), cfg.cpus.to_string()]);
    a.extend(["-m".into(), cfg.ram_mb.to_string()]);

    // Đồ họa
    if cfg.arch == "x86_64" {
        match cfg.vga.as_str() {
            "virtio" => a.extend(["-device".into(), "virtio-vga".into()]),
            "vmware" => a.extend(["-vga".into(), "vmware".into()]),
            "qxl" => a.extend(["-vga".into(), "qxl".into()]),
            "cirrus" => a.extend(["-vga".into(), "cirrus".into()]),
            _ => a.extend(["-vga".into(), "std".into()]),
        }
    } else {
        a.extend(["-device".into(), "virtio-gpu-pci".into()]);
    }

    // Mạng
    a.extend(["-netdev".into(), "user,id=n0".into()]);
    a.extend(["-device".into(), format!("{},netdev=n0", cfg.net)]);

    // Thiết bị nhập
    if cfg.arch == "x86_64" && cfg.os_family != "macos" {
        a.push("-usb".into());
        a.extend(["-device".into(), "usb-tablet".into()]);
    } else if cfg.arch != "x86_64" {
        a.extend(["-device".into(), "qemu-xhci".into()]);
        a.extend(["-device".into(), "usb-kbd".into()]);
        a.extend(["-device".into(), "usb-tablet".into()]);
    }

    // Ổ đĩa
    if cfg.image_kind == "iso" {
        if cfg.arch == "x86_64" {
            a.extend(["-cdrom".into(), cfg.image.clone()]);
            a.extend(["-boot".into(), format!("order={}", cfg.boot_order)]);
        } else {
            a.extend([
                "-drive".into(),
                format!("file={},media=cdrom,if=none,id=cd0,readonly=on", cfg.image),
            ]);
            a.extend(["-device".into(), "usb-storage,drive=cd0,bootindex=0".into()]);
        }
        if let Some(sd) = &cfg.system_disk {
            if Path::new(sd).exists() {
                push_disk_args(&mut a, &cfg.arch, &cfg.disk_if, sd, "qcow2");
            }
        }
    } else {
        push_disk_args(
            &mut a,
            &cfg.arch,
            &cfg.disk_if,
            &cfg.image,
            &cfg.image_format,
        );
        if cfg.arch == "x86_64" {
            a.extend(["-boot".into(), format!("order={}", cfg.boot_order)]);
        }
    }

    // Firmware
    if cfg.firmware == "uefi" {
        if let Some(f) = fw {
            a.extend(["-bios".into(), f.to_string_lossy().to_string()]);
        }
    } else if cfg.firmware == "default" && cfg.arch == "riscv64" {
        a.extend(["-bios".into(), "default".into()]);
    }

    // QMP để điều khiển (pause/resume/reset/screendump)
    a.extend([
        "-qmp".into(),
        format!("tcp:127.0.0.1:{},server,nowait", qmp_port),
    ]);
    a.extend(cfg.extra_args.iter().cloned());
    a
}

// ───────────────────────────── QMP ─────────────────────────────

fn send_json(stream: &mut TcpStream, v: &Value) -> Result<(), String> {
    let mut s = v.to_string();
    s.push('\n');
    stream.write_all(s.as_bytes()).map_err(|e| e.to_string())
}

fn read_until_return(reader: &mut BufReader<TcpStream>) -> Result<Value, String> {
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("QMP đã đóng kết nối".into());
        }
        if let Ok(v) = serde_json::from_str::<Value>(line.trim()) {
            if v.get("return").is_some() {
                return Ok(v);
            }
            if let Some(err) = v.get("error") {
                return Err(err.to_string());
            }
        }
    }
}

fn qmp_command(port: u16, cmd: Value) -> Result<Value, String> {
    let addr = format!("127.0.0.1:{}", port)
        .parse()
        .map_err(|_| "địa chỉ QMP không hợp lệ".to_string())?;
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2))
        .map_err(|e| format!("Không kết nối được QMP: {}", e))?;
    stream
        .set_read_timeout(Some(Duration::from_secs(8)))
        .map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
    let mut greeting = String::new();
    reader.read_line(&mut greeting).map_err(|e| e.to_string())?;
    send_json(&mut stream, &json!({"execute": "qmp_capabilities"}))?;
    read_until_return(&mut reader)?;
    send_json(&mut stream, &cmd)?;
    read_until_return(&mut reader)
}

// ───────────────────────────── AI Auto-Debugger ─────────────────────────────

fn analyze_line(line: &str) -> Option<Diagnosis> {
    let l = line.to_lowercase();
    let has = |keys: &[&str]| keys.iter().any(|k| l.contains(k));

    if has(&[
        "could not access kvm kernel module",
        "failed to initialize kvm",
        "kvm is not supported",
        "kvm: permission denied",
        "whpx: no accelerator found",
        "failed to setup whpx",
        "failed to initialize whpx",
        "whpx: failed",
        "hvf: error",
        "invalid accelerator",
        "accelerator does not exist",
        "no accelerator found",
        "ioctl(kvm_create_vm)",
    ]) {
        return Some(Diagnosis {
            code: "no_accel",
            title: "Thiếu KVM / WHPX / HVF",
            detail: "Máy chưa bật ảo hoá phần cứng hoặc thiếu quyền truy cập. Có thể chuyển sang chế độ mô phỏng TCG (chậm hơn nhưng luôn chạy được).",
            fix: "use_tcg",
            fix_label: "Sửa lỗi 1 chạm: chuyển sang TCG",
        });
    }
    if has(&[
        "cannot allocate memory",
        "cannot set up guest memory",
        "memory allocation failed",
        "out of memory",
        "failed to allocate",
        "os_mem_prealloc",
        "insufficient memory",
    ]) {
        return Some(Diagnosis {
            code: "ram_overflow",
            title: "Tràn RAM",
            detail: "RAM cấp cho máy ảo vượt quá RAM trống của máy thật. Sẽ giảm RAM xuống một nửa.",
            fix: "reduce_ram",
            fix_label: "Sửa lỗi 1 chạm: giảm RAM",
        });
    }
    if has(&[
        "unable to find cpu model",
        "host cpu model requires kvm",
        "unsupported machine type",
        "unknown machine type",
        "is not a valid machine",
        "invalid cpu model",
        "cpu model",
        "does not support",
        "unknown cpu",
        "machine type",
        "not supported by this accelerator",
        "unsupported cpu",
    ]) {
        return Some(Diagnosis {
            code: "cpu_arch",
            title: "Sai kiến trúc / mẫu CPU",
            detail: "Mẫu CPU hoặc kiểu máy không hợp với kiến trúc khách. Sẽ đặt lại CPU/máy về giá trị an toàn của kiến trúc.",
            fix: "fix_arch",
            fix_label: "Sửa lỗi 1 chạm: đặt lại CPU & máy",
        });
    }
    if has(&[
        "no bootable device",
        "no bootable option",
        "boot failed",
        "could not read from boot",
        "could not read the boot disk",
        "no operating system found",
        "unable to boot",
        "invalid boot",
        "bdrv_open",
        "could not open",
        "failed to open",
        "no such file or directory",
        "not a bootable",
    ]) {
        return Some(Diagnosis {
            code: "no_boot_disk",
            title: "Không tìm thấy ổ đĩa khởi động",
            detail: "Ảnh đĩa không mở được hoặc không có bộ nạp khởi động hợp lệ. Sẽ đổi chuẩn BIOS/UEFI và ưu tiên thứ tự boot rồi thử lại.",
            fix: "fix_boot",
            fix_label: "Sửa lỗi 1 chạm: đổi BIOS/UEFI & boot",
        });
    }
    if has(&[
        "kernel panic",
        "blue screen",
        "bsod",
        "vfs: unable to mount root",
        "not syncing",
        "double fault",
        "triple fault",
        "guest crashed",
        "stop code",
        "guest has not initialized the display",
    ]) {
        return Some(Diagnosis {
            code: "guest_crash",
            title: "Màn hình xanh / Kernel Panic",
            detail: "Hệ điều hành khách bị sập. Sẽ chuyển sang hồ sơ an toàn: card đồ hoạ VGA chuẩn, ổ đĩa IDE, card mạng e1000, CPU tương thích.",
            fix: "safe_profile",
            fix_label: "Sửa lỗi 1 chạm: hồ sơ an toàn",
        });
    }
    None
}

fn emit_diag(app: &AppHandle, id: &str, d: &Diagnosis) {
    let _ = app.emit(
        "vm-diagnosis",
        json!({
            "id": id,
            "code": d.code,
            "title": d.title,
            "detail": d.detail,
            "fix": d.fix,
            "fix_label": d.fix_label
        }),
    );
}

fn apply_fix_to_config(cfg: &mut VmConfig, fix: &str) -> String {
    match fix {
        "use_tcg" => {
            cfg.accel = "tcg".into();
            if cfg.cpu == "host" {
                cfg.cpu = default_cpu(&cfg.arch, "tcg");
            }
            "Đã chuyển sang TCG".into()
        }
        "reduce_ram" => {
            cfg.ram_mb = (cfg.ram_mb / 2).max(256);
            format!("Đã giảm RAM còn {} MB", cfg.ram_mb)
        }
        "fix_arch" => {
            if cfg.os_family == "macos" && cfg.arch == "x86_64" {
                cfg.cpu = "Penryn".into();
            } else if cfg.arch == "x86_64" {
                cfg.cpu = "max".into();
            } else if cfg.arch == "aarch64" {
                cfg.cpu = "max".into();
            } else {
                cfg.cpu = "rv64".into();
            }
            cfg.machine = if cfg.arch == "x86_64" {
                "q35".into()
            } else {
                "virt".into()
            };
            if cfg.arch != host_arch() {
                cfg.accel = "tcg".into();
            }
            "Đã đặt lại CPU và kiểu máy".into()
        }
        "fix_boot" => {
            if cfg.arch == "x86_64" || cfg.arch == "aarch64" {
                cfg.firmware = if cfg.firmware == "uefi" {
                    if cfg.arch == "x86_64" {
                        "bios".into()
                    } else {
                        "uefi".into()
                    }
                } else {
                    "uefi".into()
                };
            }
            cfg.boot_order = if cfg.image_kind == "iso" {
                "dc".into()
            } else {
                "c".into()
            };
            format!("Đã đổi chuẩn khởi động sang {}", cfg.firmware.to_uppercase())
        }
        "safe_profile" => {
            if cfg.arch == "x86_64" {
                cfg.vga = "std".into();
                cfg.disk_if = "ide".into();
                cfg.net = "e1000".into();
                cfg.machine = "pc".into();
                cfg.cpu = if cfg.os_family == "macos" {
                    "Penryn".into()
                } else {
                    "qemu64".into()
                };
            }
            cfg.cpus = cfg.cpus.min(2).max(1);
            if cfg.ram_mb < 1536 {
                cfg.ram_mb = 1536;
            }
            cfg.accel = "tcg".into();
            "Đã áp dụng hồ sơ an toàn".into()
        }
        _ => "Không có thay đổi".into(),
    }
}

// ───────────────────────────── Quản lý tiến trình ─────────────────────────────

fn spawn_pump<R: Read + Send + 'static>(
    reader: R,
    id: String,
    app: AppHandle,
    logs: Arc<Mutex<HashMap<String, Vec<String>>>>,
    seen: Arc<Mutex<HashSet<String>>>,
    tag: &'static str,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut br = BufReader::new(reader);
        let mut buf: Vec<u8> = Vec::new();
        loop {
            buf.clear();
            match br.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let line = String::from_utf8_lossy(&buf).trim_end().to_string();
                    if line.is_empty() {
                        continue;
                    }
                    push_log(&logs, &id, format!("[{}] {}", tag, line));
                    let _ = app.emit("vm-log", json!({"id": id, "tag": tag, "line": line}));
                    if let Some(d) = analyze_line(&line) {
                        let fresh = seen
                            .lock()
                            .map(|mut s| s.insert(d.code.to_string()))
                            .unwrap_or(false);
                        if fresh {
                            emit_diag(&app, &id, &d);
                        }
                    }
                }
            }
        }
    })
}

fn do_start(app: &AppHandle, st: &AppState, id: &str) -> Result<(), String> {
    let cfg = st
        .configs
        .lock()
        .map_err(|e| e.to_string())?
        .iter()
        .find(|c| c.id == id)
        .cloned()
        .ok_or_else(|| "Không tìm thấy máy ảo".to_string())?;
    if st
        .runtime
        .lock()
        .map_err(|e| e.to_string())?
        .contains_key(id)
    {
        return Err("Máy ảo đang chạy".into());
    }
    if !Path::new(&cfg.image).exists() {
        let d = Diagnosis {
            code: "no_boot_disk",
            title: "Không tìm thấy file ảnh đĩa",
            detail: "Đường dẫn ảnh đĩa không còn tồn tại. Hãy chọn lại file .iso/.img/.qcow2/.vmdk/.vdi.",
            fix: "none",
            fix_label: "",
        };
        emit_diag(app, id, &d);
        return Err(format!("Không tìm thấy file: {}", cfg.image));
    }

    let port = free_port()?;
    let mut fw = None;
    if cfg.firmware == "uefi" {
        fw = find_firmware(&cfg.arch);
        if fw.is_none() {
            push_log(
                &st.logs,
                id,
                "[cảnh báo] Không tìm thấy firmware UEFI (OVMF/AAVMF/edk2), dùng firmware mặc định của QEMU.".into(),
            );
        }
    }
    let args = build_args(&cfg, port, fw.as_ref());
    let bin = find_qemu(&cfg.arch);
    if let Ok(mut m) = st.logs.lock() {
        m.insert(
            id.to_string(),
            vec![format!("$ {} {}", bin.display(), args.join(" "))],
        );
    }

    let mut cmd = Command::new(&bin);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let d = Diagnosis {
                code: "qemu_missing",
                title: "Chưa cài QEMU",
                detail: "Không tìm thấy trình QEMU trong PATH. Hãy cài QEMU (qemu-system-x86_64, qemu-system-aarch64, qemu-system-riscv64) rồi thử lại.",
                fix: "none",
                fix_label: "",
            };
            emit_diag(app, id, &d);
            return Err(format!("Không chạy được {}: {}", bin.display(), e));
        }
    };

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let run_id = now_ms();
    st.runtime.lock().map_err(|e| e.to_string())?.insert(
        id.to_string(),
        Runtime {
            child,
            qmp_port: port,
            paused: false,
            started: Instant::now(),
            run_id,
        },
    );
    let _ = app.emit("vm-state", json!({"id": id, "status": "running"}));

    let seen: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));
    let mut handles = Vec::new();
    if let Some(o) = stdout {
        handles.push(spawn_pump(
            o,
            id.to_string(),
            app.clone(),
            st.logs.clone(),
            seen.clone(),
            "stdout",
        ));
    }
    if let Some(e) = stderr {
        handles.push(spawn_pump(
            e,
            id.to_string(),
            app.clone(),
            st.logs.clone(),
            seen.clone(),
            "stderr",
        ));
    }

    let app2 = app.clone();
    let runtime = st.runtime.clone();
    let logs = st.logs.clone();
    let id2 = id.to_string();
    std::thread::spawn(move || {
        for h in handles {
            let _ = h.join();
        }
        let rt = {
            let mut map = match runtime.lock() {
                Ok(m) => m,
                Err(_) => return,
            };
            if map.get(&id2).map(|r| r.run_id) == Some(run_id) {
                map.remove(&id2)
            } else {
                None
            }
        };
        if let Some(mut rt) = rt {
            let code = rt.child.wait().ok().and_then(|s| s.code());
            push_log(&logs, &id2, format!("[hệ thống] QEMU đã thoát, mã: {:?}", code));
            let none_seen = seen.lock().map(|s| s.is_empty()).unwrap_or(true);
            if code.map(|c| c != 0).unwrap_or(false) && none_seen {
                let d = Diagnosis {
                    code: "exit_error",
                    title: "QEMU thoát bất thường",
                    detail: "QEMU kết thúc với mã lỗi nhưng không ghi rõ nguyên nhân. Thử hồ sơ an toàn (VGA chuẩn, IDE, e1000, TCG).",
                    fix: "safe_profile",
                    fix_label: "Sửa lỗi 1 chạm: hồ sơ an toàn",
                };
                emit_diag(&app2, &id2, &d);
            }
            let _ = app2.emit("vm-state", json!({"id": id2, "status": "stopped"}));
        }
    });
    Ok(())
}

fn do_kill(app: &AppHandle, st: &AppState, id: &str) -> bool {
    let rt = st.runtime.lock().ok().and_then(|mut m| m.remove(id));
    match rt {
        Some(mut r) => {
            let _ = r.child.kill();
            let _ = r.child.wait();
            let _ = app.emit("vm-state", json!({"id": id, "status": "stopped"}));
            true
        }
        None => false,
    }
}

fn view_of(st: &AppState, cfg: &VmConfig) -> VmView {
    let rt = st.runtime.lock().unwrap();
    match rt.get(&cfg.id) {
        Some(r) => VmView {
            config: cfg.clone(),
            status: if r.paused { "paused".into() } else { "running".into() },
            pid: Some(r.child.id()),
            uptime_s: r.started.elapsed().as_secs(),
        },
        None => VmView {
            config: cfg.clone(),
            status: "stopped".into(),
            pid: None,
            uptime_s: 0,
        },
    }
}

fn save_configs(app: &AppHandle, v: &[VmConfig]) {
    let path = data_dir(app).join("vms.json");
    if let Ok(s) = serde_json::to_string_pretty(v) {
        let _ = fs::write(path, s);
    }
}

fn load_configs(app: &AppHandle) -> Vec<VmConfig> {
    let path = data_dir(app).join("vms.json");
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn qmp_port_of(st: &AppState, id: &str) -> Result<u16, String> {
    st.runtime
        .lock()
        .map_err(|e| e.to_string())?
        .get(id)
        .map(|r| r.qmp_port)
        .ok_or_else(|| "Máy ảo chưa chạy".to_string())
}

fn set_paused(st: &AppState, id: &str, v: bool) {
    if let Ok(mut m) = st.runtime.lock() {
        if let Some(r) = m.get_mut(id) {
            r.paused = v;
        }
    }
}

fn create_system_disk(app: &AppHandle, id: &str, gb: u32) -> Option<String> {
    let dir = data_dir(app).join("disks");
    let _ = fs::create_dir_all(&dir);
    let path = dir.join(format!("{}.qcow2", id));
    let img = find_binary("qemu-img")?;
    let ok = Command::new(img)
        .args([
            "create",
            "-f",
            "qcow2",
            path.to_string_lossy().as_ref(),
            &format!("{}G", gb.max(1)),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ok {
        Some(path.to_string_lossy().to_string())
    } else {
        None
    }
}

// ───────────────────────────── PPM → PNG ─────────────────────────────

fn parse_ppm(data: &[u8]) -> Result<(usize, usize, &[u8]), String> {
    let mut pos = 0usize;
    let mut toks: Vec<String> = Vec::new();
    while toks.len() < 4 {
        while pos < data.len() && data[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= data.len() {
            return Err("PPM không hợp lệ".into());
        }
        if data[pos] == b'#' {
            while pos < data.len() && data[pos] != b'\n' {
                pos += 1;
            }
            continue;
        }
        let s = pos;
        while pos < data.len() && !data[pos].is_ascii_whitespace() {
            pos += 1;
        }
        toks.push(String::from_utf8_lossy(&data[s..pos]).to_string());
    }
    pos += 1;
    if toks[0] != "P6" {
        return Err("Chỉ hỗ trợ PPM P6".into());
    }
    let w: usize = toks[1].parse().map_err(|_| "Rộng không hợp lệ".to_string())?;
    let h: usize = toks[2].parse().map_err(|_| "Cao không hợp lệ".to_string())?;
    if pos > data.len() {
        return Err("PPM bị cụt".into());
    }
    Ok((w, h, &data[pos..]))
}

fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for n in 0..256usize {
        let mut c = n as u32;
        for _ in 0..8 {
            c = if c & 1 == 1 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
        table[n] = c;
    }
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc = table[((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &x in data {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    let mut tmp = Vec::with_capacity(4 + body.len());
    tmp.extend_from_slice(kind);
    tmp.extend_from_slice(body);
    out.extend_from_slice(&tmp);
    out.extend_from_slice(&crc32(&tmp).to_be_bytes());
}

fn encode_png(w: usize, h: usize, rgb: &[u8]) -> Result<Vec<u8>, String> {
    if rgb.len() < w * h * 3 {
        return Err("Dữ liệu ảnh thiếu".into());
    }
    let step = ((w + 1023) / 1024).max(1);
    let (ow, oh) = (w / step, h / step);
    let mut raw: Vec<u8> = Vec::with_capacity((ow * 3 + 1) * oh);
    for y in 0..oh {
        raw.push(0);
        for x in 0..ow {
            let s = ((y * step) * w + x * step) * 3;
            raw.extend_from_slice(&rgb[s..s + 3]);
        }
    }
    let mut z: Vec<u8> = vec![0x78, 0x01];
    let chunks: Vec<&[u8]> = raw.chunks(65535).collect();
    for (i, c) in chunks.iter().enumerate() {
        z.push(if i + 1 == chunks.len() { 1 } else { 0 });
        z.extend_from_slice(&(c.len() as u16).to_le_bytes());
        z.extend_from_slice(&(!(c.len() as u16)).to_le_bytes());
        z.extend_from_slice(c);
    }
    z.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut out: Vec<u8> = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(ow as u32).to_be_bytes());
    ihdr.extend_from_slice(&(oh as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    png_chunk(&mut out, b"IHDR", &ihdr);
    png_chunk(&mut out, b"IDAT", &z);
    png_chunk(&mut out, b"IEND", &[]);
    Ok(out)
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(data.len() / 3 * 4 + 4);
    for c in data.chunks(3) {
        let b = [c[0], *c.get(1).unwrap_or(&0), *c.get(2).unwrap_or(&0)];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        s.push(T[((n >> 18) & 63) as usize] as char);
        s.push(T[((n >> 12) & 63) as usize] as char);
        s.push(if c.len() > 1 { T[((n >> 6) & 63) as usize] as char } else { '=' });
        s.push(if c.len() > 2 { T[(n & 63) as usize] as char } else { '=' });
    }
    s
}

// ───────────────────────────── Lệnh Tauri ─────────────────────────────

#[tauri::command]
async fn detect_preset(path: String) -> Result<VmConfig, String> {
    if !Path::new(&path).exists() {
        return Err("File không tồn tại".into());
    }
    Ok(build_preset(&path))
}

#[tauri::command]
async fn host_info() -> Result<HostInfo, String> {
    let mut sys = System::new();
    sys.refresh_memory();
    let qemu = ["x86_64", "aarch64", "riscv64"]
        .iter()
        .map(|a| {
            let name = qemu_binary_name(a);
            match find_binary(&name) {
                Some(p) => {
                    let v = Command::new(&p)
                        .arg("--version")
                        .output()
                        .ok()
                        .map(|o| {
                            String::from_utf8_lossy(&o.stdout)
                                .lines()
                                .next()
                                .unwrap_or("")
                                .to_string()
                        })
                        .unwrap_or_default();
                    QemuInfo {
                        arch: a.to_string(),
                        binary: p.to_string_lossy().to_string(),
                        found: true,
                        version: v,
                    }
                }
                None => QemuInfo {
                    arch: a.to_string(),
                    binary: name,
                    found: false,
                    version: String::new(),
                },
            }
        })
        .collect();
    Ok(HostInfo {
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        cores: std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1),
        ram_total_mb: sys.total_memory() / 1024 / 1024,
        accel: best_accel(host_arch()),
        qemu,
    })
}

#[tauri::command]
async fn list_vms(st: State<'_, AppState>) -> Result<Vec<VmView>, String> {
    let st = st.inner();
    let cfgs = st.configs.lock().map_err(|e| e.to_string())?.clone();
    Ok(cfgs.iter().map(|c| view_of(st, c)).collect())
}

#[tauri::command]
async fn create_vm(
    app: AppHandle,
    st: State<'_, AppState>,
    config: VmConfig,
) -> Result<VmView, String> {
    let st = st.inner();
    let mut cfg = config;
    if cfg.id.is_empty() {
        cfg.id = format!("vm{}", now_ms());
    }
    if cfg.name.trim().is_empty() {
        cfg.name = "Máy ảo mới".into();
    }
    if cfg.image_kind == "iso" && cfg.system_disk.is_none() {
        cfg.system_disk = create_system_disk(&app, &cfg.id, cfg.disk_size_gb);
    }
    {
        let mut v = st.configs.lock().map_err(|e| e.to_string())?;
        v.push(cfg.clone());
        save_configs(&app, &v);
    }
    Ok(view_of(st, &cfg))
}

#[tauri::command]
async fn update_vm(
    app: AppHandle,
    st: State<'_, AppState>,
    config: VmConfig,
) -> Result<VmView, String> {
    let st = st.inner();
    {
        let mut v = st.configs.lock().map_err(|e| e.to_string())?;
        let slot = v
            .iter_mut()
            .find(|c| c.id == config.id)
            .ok_or_else(|| "Không tìm thấy máy ảo".to_string())?;
        *slot = config.clone();
        save_configs(&app, &v);
    }
    Ok(view_of(st, &config))
}

#[tauri::command]
async fn delete_vm(app: AppHandle, st: State<'_, AppState>, id: String) -> Result<(), String> {
    let st = st.inner();
    do_kill(&app, st, &id);
    let mut v = st.configs.lock().map_err(|e| e.to_string())?;
    v.retain(|c| c.id != id);
    save_configs(&app, &v);
    if let Ok(mut l) = st.logs.lock() {
        l.remove(&id);
    }
    Ok(())
}

#[tauri::command]
async fn start_vm(app: AppHandle, st: State<'_, AppState>, id: String) -> Result<(), String> {
    do_start(&app, st.inner(), &id)
}

#[tauri::command]
async fn pause_vm(app: AppHandle, st: State<'_, AppState>, id: String) -> Result<(), String> {
    let st = st.inner();
    let port = qmp_port_of(st, &id)?;
    qmp_command(port, json!({"execute": "stop"}))?;
    set_paused(st, &id, true);
    let _ = app.emit("vm-state", json!({"id": id, "status": "paused"}));
    Ok(())
}

#[tauri::command]
async fn resume_vm(app: AppHandle, st: State<'_, AppState>, id: String) -> Result<(), String> {
    let st = st.inner();
    let port = qmp_port_of(st, &id)?;
    qmp_command(port, json!({"execute": "cont"}))?;
    set_paused(st, &id, false);
    let _ = app.emit("vm-state", json!({"id": id, "status": "running"}));
    Ok(())
}

#[tauri::command]
async fn restart_vm(app: AppHandle, st: State<'_, AppState>, id: String) -> Result<(), String> {
    let st = st.inner();
    match qmp_port_of(st, &id) {
        Ok(port) => {
            if qmp_command(port, json!({"execute": "system_reset"})).is_err() {
                do_kill(&app, st, &id);
                std::thread::sleep(Duration::from_millis(300));
                return do_start(&app, st, &id);
            }
            qmp_command(port, json!({"execute": "cont"})).ok();
            set_paused(st, &id, false);
            let _ = app.emit("vm-state", json!({"id": id, "status": "running"}));
            Ok(())
        }
        Err(_) => do_start(&app, st, &id),
    }
}

#[tauri::command]
async fn stop_vm(
    app: AppHandle,
    st: State<'_, AppState>,
    id: String,
    force: bool,
) -> Result<(), String> {
    let st = st.inner();
    if force {
        do_kill(&app, st, &id);
        return Ok(());
    }
    let port = qmp_port_of(st, &id)?;
    let was_paused = st
        .runtime
        .lock()
        .map(|m| m.get(&id).map(|r| r.paused).unwrap_or(false))
        .unwrap_or(false);
    if was_paused {
        qmp_command(port, json!({"execute": "cont"})).ok();
        set_paused(st, &id, false);
    }
    qmp_command(port, json!({"execute": "system_powerdown"}))?;
    Ok(())
}

#[tauri::command]
async fn free_ram(app: AppHandle, st: State<'_, AppState>, id: String) -> Result<(), String> {
    let st = st.inner();
    do_kill(&app, st, &id);
    if let Ok(mut l) = st.logs.lock() {
        if let Some(v) = l.get_mut(&id) {
            v.clear();
            v.shrink_to_fit();
        }
    }
    Ok(())
}

#[tauri::command]
async fn take_screenshot(
    app: AppHandle,
    st: State<'_, AppState>,
    id: String,
) -> Result<Screenshot, String> {
    let st = st.inner();
    let port = qmp_port_of(st, &id)?;
    let dir = data_dir(&app).join("shots");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let stamp = now_ms();
    let ppm = dir.join(format!("{}-{}.ppm", id, stamp));
    let png = dir.join(format!("{}-{}.png", id, stamp));
    qmp_command(
        port,
        json!({"execute": "screendump", "arguments": {"filename": ppm.to_string_lossy()}}),
    )?;
    let data = fs::read(&ppm).map_err(|e| format!("Không đọc được ảnh chụp: {}", e))?;
    let _ = fs::remove_file(&ppm);
    let (w, h, pixels) = parse_ppm(&data)?;
    let bytes = encode_png(w, h, pixels)?;
    fs::write(&png, &bytes).map_err(|e| e.to_string())?;
    Ok(Screenshot {
        path: png.to_string_lossy().to_string(),
        data_url: format!("data:image/png;base64,{}", base64(&bytes)),
    })
}

#[tauri::command]
async fn get_stats(st: State<'_, AppState>) -> Result<Stats, String> {
    let st = st.inner();
    let mut sys = st.sys.lock().map_err(|e| e.to_string())?;
    sys.refresh_cpu();
    sys.refresh_memory();
    let mut vms = Vec::new();
    {
        let rt = st.runtime.lock().map_err(|e| e.to_string())?;
        for (id, r) in rt.iter() {
            let pid = Pid::from_u32(r.child.id());
            sys.refresh_process(pid);
            let (cpu, mem) = sys
                .process(pid)
                .map(|p| (p.cpu_usage(), p.memory() / 1024 / 1024))
                .unwrap_or((0.0, 0));
            vms.push(VmStat {
                id: id.clone(),
                cpu,
                ram_mb: mem,
                paused: r.paused,
            });
        }
    }
    Ok(Stats {
        cpu: sys.global_cpu_info().cpu_usage(),
        ram_used_mb: sys.used_memory() / 1024 / 1024,
        ram_total_mb: sys.total_memory() / 1024 / 1024,
        vms,
    })
}

#[tauri::command]
async fn get_logs(st: State<'_, AppState>, id: String) -> Result<Vec<String>, String> {
    let st = st.inner();
    let l = st.logs.lock().map_err(|e| e.to_string())?;
    Ok(l.get(&id).cloned().unwrap_or_default())
}

#[tauri::command]
async fn apply_fix(
    app: AppHandle,
    st: State<'_, AppState>,
    id: String,
    fix: String,
) -> Result<String, String> {
    let st = st.inner();
    let message;
    {
        let mut v = st.configs.lock().map_err(|e| e.to_string())?;
        let cfg = v
            .iter_mut()
            .find(|c| c.id == id)
            .ok_or_else(|| "Không tìm thấy máy ảo".to_string())?;
        message = apply_fix_to_config(cfg, &fix);
        save_configs(&app, &v);
    }
    push_log(&st.logs, &id, format!("[auto-fix] {}", message));
    do_kill(&app, st, &id);
    std::thread::sleep(Duration::from_millis(400));
    do_start(&app, st, &id)?;
    Ok(message)
}

// ───────────────────────────── Điểm vào ─────────────────────────────

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let handle = app.handle().clone();
            let cfgs = load_configs(&handle);
            app.manage(AppState {
                configs: Mutex::new(cfgs),
                runtime: Arc::new(Mutex::new(HashMap::new())),
                logs: Arc::new(Mutex::new(HashMap::new())),
                sys: Mutex::new(System::new()),
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { .. } = event {
                let st = window.state::<AppState>();
                let ids: Vec<String> = st
                    .runtime
                    .lock()
                    .map(|m| m.keys().cloned().collect())
                    .unwrap_or_default();
                for id in ids {
                    do_kill(window.app_handle(), st.inner(), &id);
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            detect_preset,
            host_info,
            list_vms,
            create_vm,
            update_vm,
            delete_vm,
            start_vm,
            pause_vm,
            resume_vm,
            restart_vm,
            stop_vm,
            free_ram,
            take_screenshot,
            get_stats,
            get_logs,
            apply_fix
        ])
        .run(tauri::generate_context!())
        .expect("không thể chạy ứng dụng AllOS Emulator");
}
