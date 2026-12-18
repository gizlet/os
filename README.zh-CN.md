# 质子 OS（Gizlet OS）

[English](README.md) · [安装质子 OS](https://gizlet.io/install) · [浏览应用商店](https://gizlet.io/explore) · [开始创作](https://gizlet.io/create)

**TL;DR** — 质子 OS 把百元级 RK3326 复古掌机（R36S、R36MAX2、G80C、R36S V20）变成一台真正好用的口袋 Linux 电脑：自带 60 FPS 手柄原生启动器、免抽成开放商店、签名 OTA 更新，并采用清晰的 **`rootfs` → `runtime` → `game / app` & `service`** 三层架构。

---

## 界面截图

<p align="center">
  <img src="docs/screenshots/launcher-home.png" width="48%" alt="质子 OS 主页 3D 轮播与底部功能栏">&nbsp;
  <img src="docs/screenshots/launcher-games.png" width="48%" alt="游戏库 3D 卡带轮播">
  <br><sub>主页 3D 轮播与游戏库</sub>
</p>

<p align="center">
  <img src="docs/screenshots/launcher-apps.png" width="48%" alt="应用库 3D 轮播">&nbsp;
  <img src="docs/screenshots/launcher-now-playing.png" width="48%" alt="后台音频正在播放页面">
  <br><sub>应用库与后台播放（正在播放）</sub>
</p>

<p align="center">
  <img src="docs/screenshots/rustcraft.png" width="48%" alt="Rustcraft 3D 方块生存游戏">&nbsp;
  <img src="docs/screenshots/overeaten.png" width="48%" alt="吃吃吃 3D 自助餐游戏">
  <br><sub>Rust + raylib 原生 3D 游戏：<a href="https://github.com/gizlet/rustcraft">Rustcraft</a> 与 <a href="https://github.com/gizlet/overeaten">吃吃吃（Overeaten）</a></sub>
</p>

<p align="center">
  <img src="docs/screenshots/bud-office.png" width="48%" alt="牛马办公室监控 Codex 与 Claude Code 会话">&nbsp;
  <img src="docs/screenshots/gizlet-live.png" width="48%" alt="Flutter 编写的 Gizlet Live 电视与电台应用">
  <br><sub>原生应用：<a href="https://github.com/gizlet/bud-office">牛马办公室</a>（Rust + raylib）与 <a href="https://github.com/gizlet/live">Gizlet Live</a>（Flutter + GStreamer）</sub>
</p>

<details>
<summary>更多截图：后台服务、设置、Wi-Fi 与手柄键盘、远程连接、显示与投屏、电源、按键测试及其他应用</summary>

<p align="center">
  <img src="docs/screenshots/launcher-services.png" width="48%" alt="后台服务页面显示正在运行的 Tailscale">&nbsp;
  <img src="docs/screenshots/launcher-settings.png" width="48%" alt="分组设置列表">
  <br><sub>后台服务与系统设置</sub>
</p>

<p align="center">
  <img src="docs/screenshots/launcher-wifi.png" width="48%" alt="Wi-Fi 网络列表">&nbsp;
  <img src="docs/screenshots/launcher-wifi-join.png" width="48%" alt="手柄屏幕键盘输入 Wi-Fi 密码">
  <br><sub>Wi-Fi 连接与手柄屏幕键盘</sub>
</p>

<p align="center">
  <img src="docs/screenshots/launcher-remote.png" width="48%" alt="远程连接：账号鉴权 Wi-Fi 访问与 SSH">&nbsp;
  <img src="docs/screenshots/launcher-display.png" width="48%" alt="显示设置：亮度、深浅色主题与无线投屏">
  <br><sub>远程连接（Wi-Fi 访问 / SSH）与显示 / 投屏</sub>
</p>

<p align="center">
  <img src="docs/screenshots/launcher-battery.png" width="48%" alt="电池电量、功耗与休眠计时设置">&nbsp;
  <img src="docs/screenshots/launcher-power.png" width="48%" alt="电源菜单：休眠、重启、关机">
  <br><sub>电池信息与电源菜单</sub>
</p>

<p align="center">
  <img src="docs/screenshots/launcher-button-test.png" width="48%" alt="手柄按键与摇杆测试">&nbsp;
  <img src="docs/screenshots/little-prince.png" width="48%" alt="小王子 3D 冒险游戏">
  <br><sub>按键测试与 <a href="https://github.com/li3g/little-prince">小王子</a></sub>
</p>

<p align="center">
  <img src="docs/screenshots/emulation-center.png" width="48%" alt="模拟器中心界面">
  <br><sub><a href="https://github.com/gizlet/emulation-center">模拟器中心</a></sub>
</p>

<sub>启动器截图采用 R36S 的 4:3 画面比例与模拟设备状态采集。</sub>
</details>

---

## 核心思路：三层架构

质子 OS 把整个系统拆成 **彼此解耦的三层**——底层更新不破坏上层应用，大型引擎/语言运行时不用在每个包里重复打包，用户存档和配置永远独立保留：

```text
第 3 层 │ 游戏 / 应用 / 后台服务         (/data/device/packages/ 下的 .gzl)
        │ ├── 游戏与应用  (kind="app")      全屏独占 · 多档案独立存档 · 可选后台音频
        │ └── 后台服务    (kind="service")  systemd 托管 · 故障自动回滚 · 必须自带手柄设置页
        ▼
第 2 层 │ 共享运行时层                   (/data/device/runtime/ 只读 SquashFS)
        │ ├── 扩展运行时  (kind="runtime"，Schema 3)
        │ │   runtime-bunjs · runtime-pm · runtime-frt · runtime-retroarch · runtime-ppsspp · runtime-flycast · ...
        │ └── 基础运行时 Runtime 1  (/data/device/runtime/1.sqfs)
        │     Debian forky arm64 · glibc · Mesa (Panfrost/PanVK) · SDL2 · raylib 6.0/6.2 · GStreamer · 质子字体
        ▼
第 1 层 │ 只读基础系统 rootfs 与引导      (TF1 FAT16 + 只读 SquashFS)
        │ U-Boot 多机型屏幕自动探测 · Linux 内核与 Wi-Fi/蓝牙/USB 网卡驱动 · Debian trixie + systemd
```

1. **第 1 层 · `rootfs`（只读基础系统）**
   一张 TF1 镜像覆盖整个 R36 系列机型：U-Boot 开机自动探测主板与屏幕并加载对应设备树，进入只读 Debian `trixie` arm64 + `systemd`，内置锁死版本的 Wi-Fi/蓝牙/USB 有线网卡驱动、开机动画、电源与音频守护进程。所有可变数据都在独立的 `/data` 分区：软件共享在 `/data/device/`，各本地档案的存档、主目录和配置隔离在 `/data/profiles/<id>/`。
2. **第 2 层 · `runtime`（共享只读 SquashFS 运行时层）**
   - **基础运行时 `Runtime 1`（`1.sqfs`）**：跨板卡统一的 arm64 应用 ABI，包含完全自包含的 Debian `forky` `glibc`、Mesa（Panfrost / PanVK Vulkan / Lavapipe）、SDL2、raylib 6.0 与 6.2、GStreamer（含 Hantro VPU 硬解）、OpenSSL 3、PipeWire ALSA 客户端插件、PDFium 与 Gizlet Sans 字体。通过 `gizlet-run` 加载，可独立于 `rootfs` 签名 OTA 升级与回滚。[Runtime 详解](runtime/README.md)
   - **扩展运行时（`kind = "runtime"`，Schema 3）**：在 Runtime 1 之上叠加的可复用 SquashFS 运行时层（例如 Bun JS/TS、PortMaster、Godot、RetroArch、Java、Python），直接复用 Runtime 1 的 `libc6`/Mesa/ALSA/SDL2，避免每个游戏各自塞进上百 MB 重复依赖。
3. **第 3 层 · `game / app` 与 `service`（`.gzl` 软件包）**
   用户从商店或本地安装的一切程序都落在 `/data/device/packages/`，并以各自独立的非 root 用户隔离运行；更新与卸载时完整保留每个本地档案的存档与服务状态。

---

## 开发者指南：四类 Gizlet 怎么开发

无论开发游戏、应用、后台服务还是共享运行时，仓库根目录都只需要一个 [`gizlet.toml`](https://github.com/gizlet/gizlet/blob/main/docs/gizlet-toml.md)，构建产出 `.gzl` 包（含 `manifest.json`、`CHECKSUMS` 和程序文件）。

- **最快上手（配合 AI 编程助手）：** 直接把 [`gizlet/skill`](https://github.com/gizlet/skill) 交给你的 AI Agent，它会自动初始化工程、按掌机规范构建测试并发布。
- **两种发布路线：** 在 [`gizlet.io/create`](https://gizlet.io/create) 注册 Gizlet 账号即可从本机直接上传托管发布（无需 GitHub）；也可以用 GitHub Releases 接入 [`gizlet/.github`](https://github.com/gizlet/.github#releasing-to-gizlet-store) 自动发版。

### 1. 开发一个游戏（`kind = "app"`，`category = "game"`）

- **推荐技术栈：** **Rust + raylib（6.2 或 6.0）** + [`gizlet/device-input`](https://github.com/gizlet/device-input)（直接链接 Runtime 1 的 DRM/GLES3 `libraylib.so`，在 Mali-G31 上轻松跑 60 FPS 2D/3D）；或者 **C/C++ + SDL2 / OpenGL ES 3.0 / Vulkan**。
- **一次打包多端可玩：** 在同一个 `gizlet.toml` 里除了掌机包 `aarch64-unknown-linux-gnu`（`lite`），还可以同时加上网页包 `wasm32-unknown-emscripten`（玩家在 `gizlet.io` 点开即玩）和 macOS / Windows 桌面包。
- **运行时环境变量：** 启动器会自动注入 `GIZLET_SAVE_DIR`（当前档案存档目录）、`GIZLET_LANG`（`zh-CN` / `en`）、`GIZLET_SWAP_AB` 以及 `GIZLET_FONT_DIR`（系统共享中英文字体 + Phosphor 图标）。

```toml
id = "io.example.rocket-snail"
name = "Rocket Snail"
version = "0.1.0"
category = "game"
runtime = 1
icon = "store/icon.png"

[names]
zh-CN = "火箭蜗牛"

[[packages]]
target = "aarch64-unknown-linux-gnu"
tier = "lite"
entry = "bin/rocket-snail"
```

参考案例：[吃吃吃（Overeaten）](https://github.com/gizlet/overeaten) · [Rustcraft](https://github.com/gizlet/rustcraft) · [小王子](https://github.com/li3g/little-prince) · [SuperTux](https://github.com/gizlet/supertux)

### 2. 开发一个应用（`kind = "app"`，`category = "app"`）

- **Rust + [`gizlet/rayui`](https://github.com/gizlet/rayui)：** 轻量化、手柄优先的原生 UI 组件库，与启动器统一设计语言，直接复用 Runtime 1 的 `libraylib.so` 和系统字体。
- **Flutter + [`gizlet/flutter_gizlet`](https://github.com/gizlet/flutter_gizlet)：** 直接用标准 Flutter 开发，经 [`flutter-pi`](https://github.com/gizlet/flutter-pi) 跑在 DRM/KMS 上，内置 GStreamer 硬解视频播放与手柄焦点导航。
- **开箱即用的系统能力：**
  - **后台播放：** 声明 `background = ["audio"]` 并接入媒体会话 API（`rayui::media`、`gizlet_app.h` 或 `GizletMediaSession`），用户按 **FN → 回主页，继续播放** 即可在后台听音乐/电台。[后台播放文档](launcher/README.md#background-audio)
  - **内置 AI 网关：** 直接把任意 OpenAI SDK 指向 `http://127.0.0.1:8766/v1` 即可调用对话、语音合成和转写，应用内无需管理 API Key。[AI 网关文档](launcher/README.md#ai-for-apps)
  - **免驱打印与电源租约：** 用 `gizlet print submit` 直接打印 PDF 到局域网 IPP/AirPrint 打印机；通过 `/run/gizlet/power.sock` 申请常亮或息屏不断电。

参考案例：[牛马办公室](https://github.com/gizlet/bud-office) · [模型展馆](https://github.com/gizlet/models-viewer) · [Gizlet Live](https://github.com/gizlet/live) · [浏览器](https://github.com/gizlet/browser) · [rayui 组件库](https://github.com/gizlet/rayui-gallery)

### 3. 开发一个后台服务（`kind = "service"`）

后台服务由 `systemd` 按本地档案托管，切去玩游戏或重启启动器都不会中断。

- 入口程序保持前台运行，标准输出自动写入 journal（`gizlet service logs <id>`）。
- 配置与持久化状态放进 `GIZLET_STATE_DIR`（更新和卸载都会保留），socket/PID 放进 `GIZLET_RUNTIME_DIR`。
- **必须提供设置界面（`settings`）：** 质子 OS 没有命令行之外的通用配置入口，每个服务都必须自带一个全屏手柄设置程序（通常用 `rayui` 写，例如扫码登录、开关选项），从启动器的「服务」页直接打开。
- **升级失败自动回滚：** 更新后若新版本 3 秒内退出或崩溃，系统自动恢复并拉起旧版本。
- **最小内核权限：** 按需声明 `capabilities`，仅允许 `CAP_NET_ADMIN`、`CAP_NET_BIND_SERVICE`、`CAP_NET_RAW`。

```toml
id = "io.example.my-daemon"
name = "My Daemon"
version = "0.1.0"
kind = "service"
runtime = 1

[[packages]]
target = "aarch64-unknown-linux-gnu"
tier = "lite"
entry = "bin/my-daemon"
settings = "bin/my-daemon-settings"
capabilities = ["CAP_NET_ADMIN"]
```

参考案例：[Tailscale](https://github.com/gizlet/tailscale) · [服务开发规范](launcher/README.md#services)

### 4. 开发一个共享运行时（`kind = "runtime"`，Schema 3）

如果你想用 **Java**、Python、Godot、LÖVE2D 或其他语言/引擎来写程序，不需要把上百 MB 的运行时塞进每个应用包里——只需在 **runtime 层**发布一次共享 SquashFS 镜像。

以 **`runtime-java`** 为例：

1. **基于 Runtime 1 构建精简的 `runtime.sqfs`：** 把 arm64 JRE 和启动器入口（如 `bin/java-run`）打包成只读 SquashFS。与 Runtime 1 的 Debian `forky` arm64 ABI 对齐，**不要重复打包** `libc6`、Mesa、ALSA 或 SDL2，直接复用 `GIZLET_RUNTIME_1`（`/data/device/runtime/1`）。
2. **以 `kind = "runtime"`（Schema 3）发布到商店：** 运行时包会自动隐藏在商店浏览列表之外，在应用安装和更新时作为传递依赖自动解析和拉取。

```toml
# github.com/you/runtime-java — gizlet.toml
id = "io.example.runtime-java"
name = "Java Runtime"
version = "0.1.0"
kind = "runtime"
runtime = 1

[[packages]]
target = "aarch64-unknown-linux-gnu"
tier = "lite"
entry = "bin/java-run"
rootfs = "runtime.sqfs"
```

3. **上层 Java 应用极度轻巧：** 业务包只需要包含自己的 `.jar` 和资源文件，在 `gizlet.toml` 中通过 `runner` 引用 `runtime-java`（也可在 `runtimes` 声明额外引擎依赖，并用 `args` 传参或用 `payload` 挂载资源 SquashFS）：

```toml
# github.com/you/my-java-app — gizlet.toml
id = "io.example.my-java-app"
name = "My Java App"
version = "0.1.0"
category = "app"
runtime = 1

[[packages]]
target = "aarch64-unknown-linux-gnu"
tier = "lite"
runner = "github.com/you/runtime-java"
entry = "app.jar"
args = ["-Xmx256m"]
```

> **运行机制：** 质子 OS 将共享运行时统一安装在 `/data/device/packages/runtimes/`，启动应用时把 `runner`、依赖的 `runtimes` 与可选 `payload` 只读 loop 挂载到 `/run/gizlet/mnt/`，以该应用的非 root 独立用户调用 `<runner.entry> run --dir=... --entry=... --save=... [-- <args...>]`（并注入 `GIZLET_RUNTIME_1`、`GIZLET_RUNNER_ROOT`、`GIZLET_PAYLOAD_ROOT`、`GIZLET_RUNTIMES_JSON`），卸载最后一个依赖它的应用后自动按引用计数回收未使用的运行时。官方示例：[`runtime-bunjs`](https://github.com/gizlet/runtime-bunjs)、[`runtime-pm`](https://github.com/gizlet/runtime-pm)、[`runtime-frt`](https://github.com/gizlet/runtime-frt)、[`runtime-retroarch`](https://github.com/gizlet/runtime-retroarch)、[`runtime-ppsspp`](https://github.com/gizlet/runtime-ppsspp) · [`gizlet.toml` Schema 3 规范](https://github.com/gizlet/gizlet/blob/main/docs/gizlet-toml.md#kinds)。

---

## 系统特性一览

- **60 FPS 手柄优先启动器：** 主页、游戏、应用、服务全部 3D 卡带轮播，支持深浅色主题、中英双语与 A/B 键位互换。
- **FN 系统菜单与后台播放：** 任意画面按 **FN** 呼出内核叠加层系统菜单，随时调亮度/音量、切歌、把音频应用转后台播放或安全退出。[系统菜单](launcher/README.md#system-menu)
- **开放商店与电脑插卡管理：** 掌机免账号逛 [gizlet.io](https://gizlet.io) 下载更新（支持 Stable / Dev 通道）；插卡到 Mac/Windows 可在 [Gizlet 桌面版](https://gizlet.io/install) 里直接离线装卸应用。
- **Wi-Fi 远程访问与 SSH：** 登录 Gizlet 账号后，同账号的桌面启动器（HTTPS）或浏览器可直接局域网管理文件、应用、日志和系统更新，并保留 SSH。[远程连接](launcher/README.md#remote-connection)
- **外设、投屏与打印：** Wi-Fi 手柄键盘、蓝牙耳机与音箱（PipeWire + WirePlumber，支持 FastStream / aptX LL / aptX / SBC-XQ / SBC / LC3）/ 手柄 / BLE 遥控器、USB 声卡与有线网卡、AirPlay 2 / DLNA 投屏、局域网 IPP / AirPrint 免驱打印。
- **多本地档案与儿童模式：** 一机多人各自保留存档、收藏和主目录；可为儿童档案开启家长 PIN 与应用白名单。
- **签名 OTA 与故障回滚：** 后台下载 Runtime 与启动器更新，验签后重启生效；新启动器起不来时自动回退到上一组。

---

## 支持机型与安装

质子 OS 按 SoC 家族提供独立 microSD 卡镜像，共享同一套只读 rootfs、Runtime 1（`1.sqfs`）、启动器与商店：

- **Rockchip RK3326**（`gizlet-os-rk3326.img.gz`，开机自动探测主板与屏幕）：**R36S**（原版双内存含 R36S-V12 Panel 0 与 V30 NV3051D）、**R36MAX2**（1024×768）、**R36S V12 Clone**（8 GB eMMC）、**G80C / G80CA**、**R36S V20**。[RK3326 指南](soc/rockchip/rk3326/README.md)
- **Rockchip RK3566**（`gizlet-os-rk3566.img.gz`，Mali-G52 MP2 / Panfrost，手动选板）：**Anbernic RG353V / RG353VS / RG353M / RG353P / RG353PS**（仅从外置 TF1 卡启动，不改动机身 eMMC）。[RK3566 指南](soc/rockchip/rk3566/README.md)
- **Allwinner H700**（`gizlet-os-h700.img.gz`，Mali-G31 MP2 / Panfrost）：**Anbernic RG35XX Plus / 2024 / H / SP / Pro**、**RG40XX H / V**、**RG34XX / SP**、**RG28XX**、**RG CubeXX**。[H700 指南](soc/allwinner/h700/README.md)
- **Allwinner A133 / A133P**（`gizlet-os-a133.img.gz`，主线 `drm/imagination` + Mesa PowerVR Vulkan / Zink）：**TRIMUI Brick Pro**（仅从外置 TF 卡启动，不改动机身 eMMC）。[A133 指南](soc/allwinner/a133/README.md)

下载 **[Gizlet 桌面版](https://gizlet.io/install)**（macOS / Windows）即可一键写卡，或选择「更新系统」在保留 `/data` 数据的前提下升级底包。请务必保留原装 TF1 卡作备份。主板识别、TF2/eMMC 挂载和本地刷写脚本（`flash.sh` / `flash.ps1`）见 [RK3326 SoC 硬件指南](soc/rockchip/rk3326/README.md)。

---

## 仓库目录

| 路径 | 职责 |
| --- | --- |
| [`soc/`](soc/rockchip/rk3326/README.md) | 各 SoC 家族 U-Boot、内核、板级设备树、屏幕探测与分区布局 |
| `rootfs/` | 锁定版本的 Debian `trixie` arm64 基础系统与系统配置 |
| [`runtime/`](runtime/README.md) | 基础运行时 Runtime 1（`1.sqfs`）：Debian `forky` 库、Mesa、raylib、SDL2、GStreamer、JPEG 62 和 8、PNG、FreeType、OpenGL、OpenAL Soft、质子字体 |
| [`launcher/`](launcher/README.md) | Rust + `rayui` 掌机启动器、`gizlet` CLI、商店、AI 网关、Wi-Fi 访问与系统菜单 |
| `services/` | 开机动画（`splash`）、电源守护（`power`）、耳机检测、会话与系统 UI 单元 |
| `examples/` | 示例软件包（如打印测试 `print-worksheet`） |
| `targets/` | SD 卡镜像装配与 QEMU / 镜像 / OTA / 收件箱测试套件 |
| [`third_party/`](third_party/README.md) | 钉死的上游源码（Linux、U-Boot、rkbin、固件、`gizlet/rocknix`）与许可证声明 |
| [`devops/`](devops/bazel/krun/README.md) | Bazel 构建规则、`libkrun` 微型构建虚拟机、写卡与发布脚本 |

---

## 从源码构建

在 Apple Silicon Mac 上安装 **Bazel 9.3.3** 即可构建（无需额外交叉编译环境，Bazel 会在可复现的 `libkrun` 微型虚拟机中完成全部原生构建和镜像测试，详见 [Build VM](devops/bazel/krun/README.md)）。

```sh
# 构建 RK3326 / H700 / A133 系统卡镜像
bazel build --config=rk3326 //targets/sd_image/soc/rockchip/rk3326:gizlet-os-rk3326
bazel build --config=h700   //targets/sd_image/soc/allwinner/h700:gizlet-os-h700
bazel build --config=a133   //targets/sd_image/soc/allwinner/a133:gizlet-os-a133

# 运行 CI 与发布运行的全部测试：镜像、rootfs、QEMU 启动、OTA、打印与收件箱，
# 启动器单元测试、Runtime 1、开机动画、电源服务与脚本。
# 在 Mac 上，--config=rk3326 下会跳过在本机运行的 C 测试；不加该配置即可运行它们。
bazel test --config=rk3326 --test_output=errors --local_test_jobs=1 \
  //targets/sd_image/soc/rockchip/rk3326:release_tests
```

## CI、发布与许可证

- **CI 与审查：** PR 通过 [Gizlet 共享工作流](https://github.com/gizlet/.github) 触发命令门控的 `Bazel build and test (R36S)` 与 `Codex Code Review`。
- **版本发布：** 在 `main` 推送 `vMAJOR.MINOR.PATCH` tag 发布完整卡镜像与签名 OTA（稳定通道）；每次合并到 `main` 自动发布开发版 Runtime + 启动器（`?channel=dev`）。
- **许可证：** 本仓库原创代码采用 [Apache License 2.0](LICENSE) 许可，镜像内第三方组件遵循各自上游许可证，详见 [third_party/README.md](third_party/README.md)。
