# Gizlet OS · Manual Install Guide / 手动安装说明

`GIZLETDATA/apps/` on your TF1 exFAT card stores installed apps and games. You can manage apps, ROMs, and local game files directly on Windows, macOS, or Linux.

TF1 卡 `GIZLETDATA/apps/` 分区目录用于存放已安装的应用和游戏。你可以在 Windows、macOS 或 Linux 上直接管理程序、ROM 与本地游戏文件。

> Managed by Gizlet OS (updated automatically on OS updates; all other files in `apps/` are untouched).
> 本说明由质子 OS 自动维护更新，`apps/` 内的其他文件不受影响。

## Folder Layout / 目录结构

| Path / 路径 | Purpose / 用途 |
| --- | --- |
| `apps/` | Installed apps (`<app-id>/`) or dropped `.gzl` (+ `.gzla`) packages. / 已安装程序目录或直接放入的 `.gzl`（+ `.gzla`）包。 |
| `shared/` | Cross-profile writable app data (`shared/<app-id>/`, e.g. `shared/launcher/`). / 应用共享可写目录（如 `shared/launcher/`）。 |
| Any other folder (`roms/`, `ports/`, …) | Your own ROMs & local port game files (keep outside `apps/` and `shared/`). / 你自己的 ROM 与移植游戏原版文件（放在 `apps/`、`shared/` 之外）。 |

## Manual App Install (`.gzl`) / 手动安装程序（`.gzl`）

1. **Copy `.gzl` here / 复制 `.gzl` 到本目录**: Drop compatible app or game `.gzl` files into `apps/`. If split asset packs exist, place sibling `<app-id>-assets-<name>.gzla` files next to the `.gzl`. / 将兼容的应用或游戏 `.gzl` 文件直接放进 `apps/`；若有拆分资源包，将同目录 `<app-id>-assets-<name>.gzla` 一并放入。
2. **Eject & boot / 安全弹出并开机**: Safely eject the TF1 card, insert it into the handheld, and power on. / 在电脑上安全弹出 TF1 卡，插回掌机开机。
3. **Background unpack / 开机自动后台解压**: Gizlet OS unpacks in the background, showing live progress on **Home** and the **top status bar** (same style as Store downloads), then removes the `.gzl` when done. / 系统会在后台自动解压，并在**首页和顶部状态栏**显示图标与进度，完成后自动清理原 `.gzl` 文件。

- **Shared runtimes / 共享运行时**: Missing runtimes (`runtime-rag`, `runtime-ppsspp`, `runtime-godot4`, etc.) download automatically when online. Offline, the `.gzl` stays safely in `apps/` and unpacks once connected. / 缺少共享运行时联网后自动下载；离线时安全保留原 `.gzl`，联网后自动完成解压。
- **Unpacked folders & saves / 已解压目录与存档**: You may also copy unpacked app folders (with `manifest.json`), freely rename folders, or delete a folder to uninstall. Game saves live on the system partition and stay intact. / 也支持直接放入含 `manifest.json` 的已解压目录、自由重命名或删除目录卸载；游戏存档保留在系统分区不受影响。
- **Services & OS updates / 后台服务与系统更新**: Install background services (`kind = "service"`) and OS updates via the Store or Gizlet Desktop, not by dropping into `apps/`. / 后台服务与系统更新请通过掌机商店或桌面工具安装，不支持拖入 `apps/`。

## ROMs & Local Port Files / 放入 ROM 与移植游戏文件

Create any folder outside `apps/` and `shared/` (e.g. `roms/nes/`, `roms/gba/`, `roms/snes/`, `roms/psp/`, `ports/`) and copy your ROMs (`.nes`, `.gb`, `.gbc`, `.gba`, `.sfc`, `.smc`, `.pce`, `.iso`, `.cso`, `.chd`, `.zip`) or port game data there. After booting:
- Open **Settings → Asset Scan → Build / Update Index (Fast)** to auto-bind Store ROM/port shells (or **Deep Scan** for unnamed ZIPs), or
- Open **Emulation Center** and browse `/media/tf1`.

在 `apps/` 和 `shared/` 之外新建目录（如 `roms/gba/`、`roms/psp/`、`ports/`）放入 ROM 或移植游戏原版文件。开机后打开 **设置 → 资源扫描 → 建立 / 更新索引（快速）** 匹配商店里的 ROM/移植游戏壳，或在 **模拟器中心** 直接浏览 `/media/tf1`。

Full guide / 完整图文教程: https://gizlet.io/blog/manual-install-tf1-card
