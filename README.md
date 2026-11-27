# AllOS Emulator

Phần mềm giả lập đa hệ điều hành dựa trên **QEMU**, viết bằng **Tauri v2** (Rust + HTML/CSS/JS thuần), giao diện kiểu iOS 27 Liquid Glass.

## Tính năng
- Chạy Windows (XP/7/8/10/11), Linux (Ubuntu, Kali, Debian, Arch…), macOS (OpenCore/KVM), Android (x86/ARM) và các ảnh `.iso`, `.img`, `.qcow2`, `.vmdk`, `.vdi` (nhận diện định dạng bằng magic bytes).
- Lõi `qemu-system-x86_64`, `qemu-system-aarch64`, `qemu-system-riscv64`.
- **Auto-Preset**: phân tích tên + định dạng file để đặt CPU, RAM, card đồ hoạ, card mạng, giao tiếp ổ đĩa, BIOS/UEFI, KVM/WHPX/HVF/TCG.
- Quản lý tiến trình: bật, tạm dừng/tiếp tục (QMP `stop`/`cont`), khởi động lại (`system_reset`), tắt êm ACPI, tắt nóng, giải phóng RAM, chụp màn hình (`screendump` → PNG).
- **Dynamic Island** hiển thị CPU/RAM thời gian thực + nút thao tác nhanh, chuyển nhanh giữa các máy ảo, hiệu ứng lò xo.
- **AI Auto-Debugger**: đọc stderr/stdout của QEMU, nhận diện thiếu KVM/WHPX, tràn RAM, sai kiến trúc CPU, không có ổ boot, Kernel Panic/BSOD và hiện nút “Sửa lỗi 1 chạm”.
- Sáng/Tối/Tự động, nhiều máy ảo cùng lúc.

## Yêu cầu
Cài QEMU và đưa vào `PATH`:
- Windows: https://www.qemu.org/download/#windows
- macOS: `brew install qemu`
- Ubuntu/Debian: `sudo apt install qemu-system-x86 qemu-system-arm qemu-system-misc qemu-utils ovmf`

## Chạy / build
```bash
npm install
npm run tauri dev      # chạy thử
npm run tauri build    # đóng gói bộ cài
```
Rust 1.77+ và các thư viện nền tảng của Tauri v2 là bắt buộc (xem https://v2.tauri.app/start/prerequisites/).

## Phát hành tự động
Đẩy code lên GitHub (`git push` lên `main`/`master` hoặc tag `v*`). Workflow `.github/workflows/build.yml` biên dịch trên Windows, macOS (Intel + Apple Silicon), Ubuntu và đưa `.exe`, `.msi`, `.dmg`, `.AppImage`, `.deb` lên mục **Releases**.

## Ghi chú
- macOS khách cần ảnh OpenCore/OSX-KVM đã chuẩn bị; ARM macOS không được QEMU hỗ trợ.
- Windows 11 cần bỏ qua kiểm tra TPM/Secure Boot khi cài (registry `BypassTPMCheck`).
- Dữ liệu cấu hình lưu tại thư mục dữ liệu ứng dụng (`vms.json`, `disks/`, `shots/`).
