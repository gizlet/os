# 质子 OS（Gizlet OS）

[English](README.md) · [安装质子 OS](https://gizlet.io/install) · [浏览应用商店](https://gizlet.io/explore) · [开始创作](https://gizlet.io/create) · [参与贡献](CONTRIBUTING.zh-CN.md)

**TL;DR** — 质子 OS 把主流百元级 ARM64 复古掌机（**Rockchip RK3326 / RK3566**、**Allwinner H700 / A133P** —— R36S 系列、安伯尼克 RG351 / RG353 / RGXX、霸王小子 RGB20S / RGB10X、TRIMUI Brick Pro）变成一台真正好用的口袋 Linux 电脑：自带 60 FPS 手柄原生启动器、免抽成开放商店、内置多卡 **我的 ROM** 管理器、统一虚拟 Xbox 360 手柄总线、电脑即插即用的 exFAT TF1 存储分区、签名**整机 A/B OTA 更新**，并采用清晰的 **`rootfs` → `runtime` → `game / app` & `service`** 三层架构。

---

## 界面截图

<p align="center">
  <img src="docs/screenshots/launcher-home.png" width="48%" alt="我的口袋 3D 封面轮播与顶部 L/R 导航、L2/R2 子视图栏">&nbsp;
  <img src="docs/screenshots/launcher-store.png" width="48%" alt="应用商店 16:9 精选 3D 轮播与分类导航">
  <br><sub>我的口袋 3D 轮播与商店 16:9 精选轮播</sub>
</p>

<p align="center">
  <img src="docs/screenshots/launcher-roms.png" width="48%" alt="我的 ROM 分栏多卡管理器、L2/R2 平台筛选与已就绪游戏网格">&nbsp;
  <img src="docs/screenshots/launcher-fn-drawer.png" width="48%" alt="Fn 毛玻璃快捷抽屉：4x4 快捷面板与亮度音量滑块">
  <br><sub>内置「我的 ROM」管理器与 Fn 毛玻璃快捷抽屉</sub>
</p>

<p align="center">
  <img src="docs/screenshots/rustcraft.png" width="48%" alt="Rustcraft 3D 方块生存游戏">&nbsp;
  <img src="docs/screenshots/elements.png" width="48%" alt="社区开源 3D 流体灵体冒险游戏《元素》">
  <br><sub>Rust + raylib 原生 3D 游戏：<a href="https://github.com/gizlet/rustcraft">Rustcraft</a> 与 <a href="https://github.com/sid9017/element">元素（Elements）</a>（社区开源）</sub>
</p>

<p align="center">
  <img src="docs/screenshots/fishon.png" width="48%" alt="社区开源像素双摇杆钓鱼游戏 Fishon">&nbsp;
  <img src="docs/screenshots/libretv.png" width="48%" alt="社区开源掌机视频中心《影盒》，支持本地、网盘与 AirPlay 投屏">
  <br><sub>社区开源游戏与应用：<a href="https://github.com/sid9017/fishon">Fishon 钓鱼</a> 与 <a href="https://github.com/kidd365/gizlet-libretv">影盒（LibreTV）</a></sub>
</p>

<details>
<summary>更多截图：深色主题、首次开机语言向导、离线多语言搜索、正在播放、性能与超频调校、声音与隔空播放音频、统一手柄控制、运行时管理、后台服务、显示投屏、USB / 远程连接、Wi-Fi、硬件诊断及社区开源应用</summary>

<p align="center">
  <img src="docs/screenshots/launcher-home-dark.png" width="48%" alt="深色主题我的口袋 3D 轮播">&nbsp;
  <img src="docs/screenshots/launcher-welcome.png" width="48%" alt="首次开机 3D 封面轮播语言选择与引导向导">
  <br><sub>深色主题我的口袋与首次开机 3D 语言向导</sub>
</p>

<p align="center">
  <img src="docs/screenshots/launcher-list-search.png" width="48%" alt="零图标高密度列表与右侧离线多语言实时搜索抽屉">&nbsp;
  <img src="docs/screenshots/launcher-now-playing.png" width="48%" alt="后台音频正在播放页面、多音源切换与播放队列">
  <br><sub>零图标高密度列表 + 离线多语言搜索、后台播放（正在播放）</sub>
</p>

<p align="center">
  <img src="docs/screenshots/launcher-performance.png" width="48%" alt="性能设置：CPU/GPU/内存频率调节、ZRAM、图形驱动与扬声器调校">&nbsp;
  <img src="docs/screenshots/launcher-settings.png" width="48%" alt="声音设置：蓝牙 aptX LL 编码、单行音量滑块与隔空播放音频">
  <br><sub>性能设置（频率 / ZRAM / G31 驱动 / 扬声器调校）与声音 / 隔空播放音频</sub>
</p>

<p align="center">
  <img src="docs/screenshots/launcher-controls.png" width="48%" alt="控制设置：A/B 键位互换、手柄震动与统一虚拟 Xbox 360 控制器列表">&nbsp;
  <img src="docs/screenshots/launcher-runtimes.png" width="48%" alt="设置中的共享运行时管理页">
  <br><sub>统一虚拟手柄控制（inputd）与共享运行时管理</sub>
</p>

<p align="center">
  <img src="docs/screenshots/launcher-services.png" width="48%" alt="设置中的后台服务与系统服务管理">&nbsp;
  <img src="docs/screenshots/launcher-display.png" width="48%" alt="显示设置：亮度、深浅色主题与无线投屏">
  <br><sub>后台 / 系统服务与显示 / 无线投屏</sub>
</p>

<p align="center">
  <img src="docs/screenshots/launcher-remote.png" width="48%" alt="远程连接：USB 连接电脑与账号鉴权 Wi-Fi 访问">&nbsp;
  <img src="docs/screenshots/launcher-wifi.png" width="48%" alt="Wi-Fi 网络设置：单网静态 IP 与省电开关">
  <br><sub>USB 连接电脑 / 远程连接与 Wi-Fi 设置</sub>
</p>

<p align="center">
  <img src="docs/screenshots/launcher-diagnostics.png" width="48%" alt="统一硬件与休眠诊断总览、自动与手动兼容性测试">&nbsp;
  <img src="docs/screenshots/launcher-button-test.png" width="48%" alt="手柄按键、摇杆、震动与 RGB 灯效测试">
  <br><sub>统一硬件与休眠诊断、按键 / 震动 / RGB 灯效测试</sub>
</p>

<p align="center">
  <img src="docs/screenshots/cloudmusic.png" width="48%" alt="社区开源音乐应用《云音》，支持离线播放、歌词同步与后台播放">&nbsp;
  <img src="docs/screenshots/catcalendar.png" width="48%" alt="社区开源手绘水彩风公农历黄历应用《喵历》">
  <br><sub>社区开源应用：<a href="https://github.com/kidd365/gizlet-cloudmusic">云音（CloudWave）</a> 与 <a href="https://github.com/sid9017/catcalendar">喵历（Cat Calendar）</a></sub>
</p>

<p align="center">
  <img src="docs/screenshots/forge-night-shift.png" width="48%" alt="社区开源像素生存射击游戏《熔炉夜班》">&nbsp;
  <img src="docs/screenshots/pomodoro-pocket.png" width="48%" alt="社区开源掌机番茄钟专注计时器《口袋番茄》">
  <br><sub>社区开源作品：<a href="https://github.com/1056767249-sys/forge-night-shift">熔炉夜班（Forge Night Shift）</a> 与 <a href="https://github.com/fboo/pomodoro-pocket">口袋番茄（Pocket Tomato）</a></sub>
</p>

<p align="center">
  <img src="docs/screenshots/bud-office.png" width="48%" alt="牛马办公室监控 Codex 与 Claude Code 会话">&nbsp;
  <img src="docs/screenshots/gizlet-live.png" width="48%" alt="Flutter 编写的 Gizlet Live 电视与电台应用">
  <br><sub>原生应用：<a href="https://github.com/gizlet/bud-office">牛马办公室</a>（Rust + raylib）与 <a href="https://github.com/gizlet/live">Gizlet Live</a>（Flutter + GStreamer）</sub>
</p>

<p align="center">
  <img src="docs/screenshots/little-prince.png" width="48%" alt="小王子 3D 冒险游戏">&nbsp;
  <img src="docs/screenshots/audiofilus.png" width="48%" alt="Audiofilus 像素磁带音乐播放器与原生后台播放">
  <br><sub><a href="https://github.com/li3g/little-prince">小王子</a> 与 <a href="https://github.com/gizlet/audiofilus">Audiofilus</a></sub>
</p>

<sub>启动器截图采用 4:3（640×480 HiDPI，1280×960）画面比例、质子字体与模拟设备状态采集。</sub>
</details>

---

## 核心思路：三层架构与 4 分区存储

质子 OS 把整个系统拆成 **彼此解耦的三层**——底层更新不破坏上层应用，大型引擎/语言运行时不用在每个包里重复打包，用户存档和配置永远独立保留：

```text
第 3 层 │ 游戏 / 应用 / 后台服务
        │ ├── 游戏与应用  (kind="app")      exFAT /media/tf1/apps/ (.gzl + .gzla) · ext4 多档案独立存档与私有 HOME
        │ └── 后台服务    (kind="service")  按档案托管的 systemd 守护进程 · 故障自动回滚 · 必须自带手柄设置页
        ▼
第 2 层 │ 共享运行时层                      (/var/lib/gizlet/ 只读 SquashFS)
        │ ├── 扩展运行时  (kind="runtime"，Schema 3)
        │ │   runtime-rag · runtime-ppsspp · runtime-flycast · runtime-gizbox · runtime-godot4 · runtime-love · runtime-bunjs · runtime-box64 · ...
        │ └── 基础运行时 Runtime 1  (/var/lib/gizlet/runtime/1.sqfs，内容寻址 r1-<8hex>)
        │     Debian forky arm64 · glibc · Mesa 26.3.2 (Panfrost/PanVK/PowerVR+Zink) + 可选 G31 · SDL2 & SDL3 · raylib 6.0/6.2 · GStreamer · OpenAL · gptokeyb2 · 质子字体
        ▼
第 1 层 │ 只读基础系统 rootfs 与 A/B 引导   (TF1 四分区：GIZLETBOOT · 只读 SquashFS rootfs · GIZLETVAR ext4 · GIZLETDATA exFAT)
        │ 各 SoC 独立 U-Boot · Linux 7.1.2 + 内嵌 initramfs (整机 A/B OTA b1-<8hex>) · Wi-Fi/蓝牙/USB 网卡驱动 · gizlet-inputd · Debian trixie + systemd + PipeWire/WirePlumber
```

1. **第 1 层 · `rootfs`、TF1 四分区布局与整机 A/B 底包**
   四大 SoC 家族（RK3326、RK3566、H700、A133）共用同一套只读 Debian `trixie` arm64 基础系统，搭载 **Linux 7.1.2**、`systemd`、系统级 PipeWire + WirePlumber、锁死版本的 Wi-Fi / 蓝牙 / USB 有线网卡驱动、**`gizlet-inputd`** 统一虚拟 Xbox 360 手柄守护进程、开机动画、早期低电保护与关机充电、电源守护进程与硬件 OSD 叠加层。TF1 卡把系统状态与用户可见文件清晰隔离：
   - **`GIZLETBOOT`（p1，FAT16）：** U-Boot、A/B 双槽内核与设备树（`Image` + `slot_a/dtbs` 与 `slot_b/`）、`dtbs/selection.txt`，以及可选 `setup.ini` / `authorized_keys` / `freq.txt`。
   - **`rootfs`（p2，只读 SquashFS）：** 不可变出厂系统底包，始终保留作干净兜底（电脑端更新系统卡时直接替换）。
   - **`GIZLETVAR`（p3，ext4 挂载于 `/var/lib/gizlet`，`/data` 软链指向此处）：** 各本地档案的存档与独立应用 `HOME`（`/var/lib/gizlet/profiles/<id>/`）、共享运行时、后台服务、商店与我的 ROM 元数据、整机 A/B `rootfs.sqfs` 与 OTA 槽位。
   - **`GIZLETDATA`（p4，exFAT 挂载于 `/media/tf1`）：** Windows、macOS、Linux 插卡直接读写——包含 `apps/`（已安装应用，或直接拖入 `.gzl` / `.gzla` 包开机自动后台解压）、`shared/`（跨档案共享可写数据与 `shared/launcher/` 启动器自定义音乐/音效），以及你自由新建的 ROM / 移植游戏资源目录。对应用全局只读挂载，每个应用仅对自己的 `/media/tf1/shared/<id>/` 拥有可写挂载。旧 3 分区卡可在 **设置 → 存储** 中无损原地升级到 4 分区。
2. **第 2 层 · `runtime`（共享只读 SquashFS 运行时层）**
   - **基础运行时 `Runtime 1`（`1.sqfs`）：** 跨板卡统一的 arm64 应用 ABI，包含完全自包含的 Debian `forky` `glibc`、Mesa 26.3.2（Panfrost / 硬件 GPU 自动启用 PanVK 与 PowerVR Vulkan 且不回退 CPU Lavapipe / Zink / llvmpipe）、独立隔离于 `drivers/g31/` 的可选 **`gizlet/g31`** Rust Mali-G31 驱动（RK3326/H700 可按次启动切换并自带开机失败自动回退 Mesa 保护）、精简 **SDL2 2.32.10** 与 **SDL3 3.4.22**（均含不透明 KMSDRM 扫描输出补丁）、raylib 6.0 与 6.2、GStreamer（含 Hantro VPU 硬解）、OpenSSL 3、OpenGL、OpenAL Soft、PipeWire ALSA 客户端插件、`gptokeyb2`、PDFium、JPEG 62 & 8 / PNG / FreeType、`C.UTF-8` locale 与 Gizlet Sans 字体。通过 `gizlet-run` 加载，内容寻址 `runtime-id`（`r1-<8hex>`）让未改动的 Runtime 在 OTA 升级时自动跳过下载。[Runtime 详解](runtime/README.md)
   - **扩展运行时（`kind = "runtime"`，Schema 3）：** 在 Runtime 1 之上叠加的可复用 SquashFS 运行时层（如含 15 个原生复古 2D 核心的 [`runtime-rag`](https://github.com/gizlet/runtime-rag)、[`runtime-ppsspp`](https://github.com/gizlet/runtime-ppsspp)、[`runtime-flycast`](https://github.com/gizlet/runtime-flycast)、[`runtime-gizbox`](https://github.com/gizlet/runtime-gizbox)、[`runtime-godot4`](https://github.com/gizlet/runtime-godot4)、[`runtime-love`](https://github.com/gizlet/runtime-love)、GMLoader、Bun、Box64、Java、Python、Mono、Weston 等），直接复用 Runtime 1 的 `libc6` / Mesa / ALSA / SDL2 / SDL3，避免每个游戏各自塞进上百 MB 重复依赖。
3. **第 3 层 · `game / app` 与 `service`（`.gzl` 软件包与 `.gzla` 拆分资源包）**
   所有安装程序均以各自独立的非 root UID 隔离运行，拥有私有 `HOME=$GIZLET_SAVE_DIR/.home`（`0700`）且 `/home` 以只读不可执行挂载；更新与卸载时完整保留每个本地档案的存档、权限配置与服务状态。

---

## 开发者指南：四类 Gizlet 怎么开发

无论开发游戏、移植作品、应用、自定义启动器、后台服务还是共享运行时，仓库根目录都只需要一个 [`gizlet.toml`](https://github.com/gizlet/gizlet/blob/main/docs/gizlet-toml.md)，构建产出 `.gzl` 包（含 `manifest.json`、`CHECKSUMS` 和程序文件，可选配 `.gzla` 拆分资源包）。

- **最快上手（配合 AI 编程助手）：** 直接把 [`gizlet/skill`](https://github.com/gizlet/skill) 交给你的 AI Agent，它会自动初始化工程、按掌机规范构建测试并发布。
- **两种发布路线：** 在 [`gizlet.io/create`](https://gizlet.io/create) 注册 Gizlet 账号即可从本机直接上传托管发布（无需 GitHub）；也可以用 GitHub Releases 接入 [`gizlet/.github`](https://github.com/gizlet/.github#releasing-to-gizlet-store) 自动发版。

### 1. 开发一个游戏或移植作品（`kind = "app"`，`category = "game"`）

- **推荐原生技术栈：** **Rust + raylib（6.2 或 6.0）** + [`gizlet/device-input`](https://github.com/gizlet/device-input)（直接链接 Runtime 1 的 DRM/GLES3 `libraylib.so`，轻松跑 60 FPS 2D/3D）；或者 **C/C++ + SDL3 / SDL2 / OpenGL ES 3.0 / Vulkan**。
- **开箱即用的标准 Xbox 360 手柄输入：** `gizlet-inputd` 将机身按键与外接蓝牙 / USB 手柄统一为标准 Linux `xpad` Xbox 360 虚拟手柄（`gizlet-vpad/slot0..3`，支持震动转发），SDL2、SDL3、模拟器与移植游戏无需自定义 `SDL_GAMECONTROLLERCONFIG` 即可直接工作；需要键鼠映射的移植作品可调用 Runtime 1 内置的 `gptokeyb2` 与 `GIZLET_UINPUT_SOCK`。
- **移植游戏、拆分资源包与本地数据（Schema 4 & 5）：** 可设置 `platform = "port"`（或商店同步的 36 个复古平台之一，如 `nes`、`snes`、`gb`、`gba`、`md`、`psp`、`dc`、`psx`、`pico8` 等）并通过 [`[[assets]]`](https://github.com/gizlet/gizlet/blob/main/docs/gizlet-toml.md#shared-asset-packs) 声明最多 8 个资源槽——既支持托管 `.gzla` 跨端共享资源包与可选 DLC（单包上限 2 GiB），也支持用户自备本地游戏数据 / ROM 槽（`download = false` 配合声明式 `[[assets.detect]]` 规则，或通过 `generic = true` 描述符在 **我的 ROM** 实现按平台自动发现）。自包含移植与自制游戏展示在 **商店** 与 **我的口袋**，依赖本地资源的包自动归入 **我的 ROM**。
- **一次打包多端可玩：** 在同一个 `gizlet.toml` 里除了掌机包 `aarch64-unknown-linux-gnu`（`lite`），还可以同时加上网页包 `wasm32-unknown-emscripten`（玩家在 `gizlet.io` 点开即玩）和 macOS / Windows 桌面包。
- **运行时环境变量：** 启动器自动注入 `GIZLET_APP_DIR`（只读程序目录）、`GIZLET_SAVE_DIR`（当前档案 ext4 存档目录）、私有 `HOME=$GIZLET_SAVE_DIR/.home`、[`GIZLET_SHARED_DIR`](launcher/README.md#background-downloads)（跨档案共享可写的 exFAT `/media/tf1/shared/<id>/`）、`GIZLET_LANG`（`zh-CN` / `en`）、`GIZLET_SWAP_AB` 以及 `GIZLET_FONT_DIR`（系统共享中英文字体 + Phosphor 图标）。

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

参考案例：[Rustcraft](https://github.com/gizlet/rustcraft) · [元素（Elements）](https://github.com/sid9017/element) · [Fishon 钓鱼](https://github.com/sid9017/fishon) · [小王子](https://github.com/li3g/little-prince) · [熔炉夜班](https://github.com/1056767249-sys/forge-night-shift) · [霓虹裂隙 V2](https://github.com/1056767249-sys/neon-rift-v2) · [弹跳信使（Hop Relay）](https://github.com/gizlet/hop-relay) · [SuperTux](https://github.com/gizlet/supertux)

### 2. 开发一个应用或自定义启动器（`kind = "app"`，`category = "app"`）

- **Rust + [`gizlet/rayui`](https://github.com/gizlet/rayui)：** 轻量化、手柄优先的原生 UI 组件库，采用批处理解析 SDF 渲染，与启动器统一设计语言，直接复用 Runtime 1 的 `libraylib.so`、离线多语言输入法与系统字体。
- **Flutter + [`gizlet/flutter_gizlet`](https://github.com/gizlet/flutter_gizlet)：** 直接用标准 Flutter 开发，经 [`flutter-pi`](https://github.com/gizlet/flutter-pi) 跑在 DRM/KMS 上，内置 GStreamer 硬解视频播放与手柄焦点导航。
- **开箱即用的系统能力：**
  - **后台播放：** 声明 `background = ["audio"]` 并接入媒体会话 API（`rayui::media`、`gizlet_app.h` 或 `GizletMediaSession`），用户按 **FN → 回主页，继续播放** 即可在后台听音乐/电台。[后台播放文档](launcher/README.md#background-audio)
  - **自定义主屏启动器与宿主机代理：** 声明 [`permissions`](https://github.com/gizlet/gizlet/blob/main/docs/gizlet-toml.md#permissions)（`apps.read`、`apps.launch`、`status.read`、`system.open`、`device.control`、`fs.external`、`saves.manage`、`packages.manage`、`assets.scan`、`store.install`），经档案逐项授权后通过 `GIZLET_HOST_SOCK`（或 `gizlet host`）安全调用系统能力；声明 `apps.read` 或 `apps.launch` 的应用即可设为档案的主屏启动器（开机按住 **SELECT** 可随时回到系统主屏）。[自定义启动器文档](launcher/README.md#custom-launchers)
  - **内置 AI 网关：** 直接把任意 OpenAI SDK 指向 `http://127.0.0.1:8766/v1` 即可调用对话、语音合成和转写，应用内无需管理 API Key。[AI 网关文档](launcher/README.md#ai-for-apps)
  - **后台下载、免驱打印与电源租约：** 通过 `gizlet download submit` 提交退出后仍继续的校验下载；用 `gizlet print submit` 直接打印 PDF 到局域网 IPP/AirPrint 打印机；通过 `/run/gizlet/power.sock` 申请常亮或息屏不断电。

参考案例：[影盒（LibreTV）](https://github.com/kidd365/gizlet-libretv) · [云音（CloudWave）](https://github.com/kidd365/gizlet-cloudmusic) · [喵历（Cat Calendar）](https://github.com/sid9017/catcalendar) · [口袋番茄](https://github.com/fboo/pomodoro-pocket) · [牛马办公室](https://github.com/gizlet/bud-office) · [Audiofilus](https://github.com/gizlet/audiofilus) · [Gizlet Live](https://github.com/gizlet/live) · [模型展馆](https://github.com/gizlet/models-viewer) · [浏览器](https://github.com/gizlet/browser) · [口袋博物馆（Pocket Museum）](https://github.com/gizlet/pocket-museum-launcher) · [Shelf 启动器](https://github.com/gizlet/shelf-launcher) · [Banana Linux 风格启动器](https://github.com/gizlet/banana-linux-style-launcher) · [rayui 组件库](https://github.com/gizlet/rayui-gallery)

### 3. 开发一个后台服务（`kind = "service"`）

后台服务由 `systemd` 按本地档案托管，切去玩游戏或重启启动器都不会中断。

- 入口程序保持前台运行，标准输出自动写入 journal（`gizlet service logs <id>`）。
- 配置与持久化状态放进 `GIZLET_STATE_DIR`（更新和卸载都会保留），socket/PID 放进 `GIZLET_RUNTIME_DIR`。
- **必须提供设置界面（`settings`）：** 质子 OS 没有命令行之外的通用配置入口，每个服务都必须自带一个全屏手柄设置程序（通常用 `rayui` 写，例如扫码登录、开关选项），从 **设置 → 服务**（或 **我的口袋 → 服务**）直接打开。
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

参考案例：[Tailscale](https://github.com/gizlet/tailscale) · [Gizlet MQTT](https://github.com/reasno/gizlet-mqtt) · [服务开发规范](launcher/README.md#services)

### 4. 开发一个共享运行时（`kind = "runtime"`，Schema 3）

如果你想用 **Java**、Python、Godot、LÖVE 2D 或其他语言/引擎来写程序，不需要把上百 MB 的运行时塞进每个应用包里——只需在 **runtime 层**发布一次共享 SquashFS 镜像。

以 **`runtime-java`** 为例：

1. **基于 Runtime 1 构建精简的 `runtime.sqfs`：** 把 arm64 JRE 和启动器入口（如 `bin/java-run`）打包成只读 SquashFS。与 Runtime 1 的 Debian `forky` arm64 ABI 对齐，**不要重复打包** `libc6`、Mesa、ALSA、SDL2 或 SDL3，直接复用 `GIZLET_RUNTIME_1`（`/var/lib/gizlet/runtime/1`）。
2. **以 `kind = "runtime"`（Schema 3）发布到商店：** 运行时包自动隐藏在商店浏览列表之外，在应用安装和更新时作为传递依赖自动解析拉取，用户也可在 **设置 → 运行时** 中手动预下载、升级或清理。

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

> **运行机制：** 质子 OS 将共享运行时统一安装在 `/var/lib/gizlet/packages/runtimes/`，启动应用时把 `runner`、依赖的 `runtimes` 与可选 `payload` 只读 loop 挂载到 `/run/gizlet/mnt/`，以该应用的非 root 独立用户调用 `<runner.entry> run --dir=... --entry=... --save=... [-- <args...>]`（并注入 `GIZLET_RUNTIME_1`、`GIZLET_RUNNER_ROOT`、`GIZLET_PAYLOAD_ROOT`、`GIZLET_RUNTIMES_JSON`）；未被引用的运行时会保留至用户在 **设置 → 运行时 → 清理未使用** 手动释放。官方示例：[`runtime-rag`](https://github.com/gizlet/runtime-rag)、[`runtime-ppsspp`](https://github.com/gizlet/runtime-ppsspp)、[`runtime-flycast`](https://github.com/gizlet/runtime-flycast)、[`runtime-gizbox`](https://github.com/gizlet/runtime-gizbox)、[`runtime-godot4`](https://github.com/gizlet/runtime-godot4)、[`runtime-love`](https://github.com/gizlet/runtime-love)、[`runtime-bunjs`](https://github.com/gizlet/runtime-bunjs)、[`runtime-box64`](https://github.com/gizlet/runtime-box64)、[`runtime-java`](https://github.com/gizlet/runtime-java)、[`runtime-python`](https://github.com/gizlet/runtime-python) · [`gizlet.toml` Schema 3 规范](https://github.com/gizlet/gizlet/blob/main/docs/gizlet-toml.md#kinds)。

---

## 系统特性一览

- **全新 60 FPS 手柄优先启动器（`rayui` 解析 SDF 渲染）：** 顶部带 `L`/`R` 肩键提示的页面导航串联 **我的口袋**（`L2`/`R2` 切换 `最近` 3D 封面轮播、`游戏`、`应用`、`服务`、`启动器`、`更新`）、**商店**（16:9 精选 3D 封面轮播 + 分类视图 + `X` 23 类标签筛选抽屉）、**我的 ROM**、动态 **正在播放** 与 **设置**（内置 **服务** 管理）。在我的口袋、商店或我的 ROM 按 **`Select`** 随时唤出零图标高密度列表与右侧不模糊实时搜索抽屉；在启动器内按 **`Fn`** 呼出毛玻璃 4×4 快捷面板与电源操作。自带 **首次开机 3D 语言轮播与设置向导**、深浅色主题、中英双语、可在 `GIZLETDATA/shared/launcher/` 自定义背景音乐与全部 11 种界面音效（[自定义音频文档](launcher/README.md#custom-launcher-music-and-sounds)），并支持安装第三方 **自定义主屏启动器**（[自定义启动器](launcher/README.md#custom-launchers)）。
- **内置「我的 ROM」与通用 ROM 自动发现：** 取代旧版模拟器中心的分栏多卡 ROM / 移植管理器：按文件系统 UUID 索引 TF1、TF2 与 OTG U 盘（离线记住拔出的存储卡），按平台分片增量同步 36 个数据库平台的匹配规则，支持精确规则与通用规则（`generic = true`）自动发现（含单 ROM `.zip` 透视），并在已安装对应共享运行时（`runtime-rag`、`runtime-ppsspp`、`runtime-flycast` 等）时自动生成离线直启壳（`0.0.0-direct`）。
- **[离线多语言键盘](launcher/README.md#multilingual-keyboard)：** 在档案名称、本地资源路径和我的口袋 / 我的 ROM / 商店搜索中切换英文、中文拼音和日文罗马字（全屏键盘按 `Select`，搜索侧栏点左下角 `ABC / 拼音 / かな` 键）。用 `L/R` 选词、`Y` 上屏、`B` 退格、`X` 取消当前拼写。
- **FN 系统叠加层、启动小游戏与后台播放：** 任意应用画面按 **FN** 呼出内核硬件叠加层（RK3326 VOP 与 H700 DE33 `/dev/gizlet-osd`），随时继续、把音频应用转后台播放、退出、切歌、查看下载、调亮度/音量，或直接在任意应用内触发 **休眠 · 重启 · 关机**（含 OTA 写入与下载警告）。应用初始化 DRM 期间，`/dev/gizlet-osd` 显示带流光边框的应用图标与可玩的弹跳 **`g_` 质子小游戏**（按 `A`/`上` 跳跃），直到新应用画出首帧后无缝切入。[系统菜单](launcher/README.md#system-menu)
- **统一虚拟 Xbox 360 手柄总线（`gizlet-inputd`）与 USB 电脑手柄模式：** 机身按键与外接蓝牙 / USB 手柄统一映射为标准 Linux `xpad` 虚拟 Xbox 360 手柄（`gizlet-vpad/slot0..3`），支持震动转发与 **设置 → 控制** 单手柄管理（含 H700 摇杆 RGB 灯效）。**设置 → USB** 按物理口显式切换 `停用` / `主机` / `设备`（带 5V 防倒灌互锁），切至 **设备模式（USB 连接电脑）** 通过复合 **CDC-NCM（`WINNCM`）+ USB HID 手柄** 直连桌面端，同时享受零配置反向 USB 共享上网与 **电脑手柄模式**（把掌机当有线手柄给电脑用，长按 `SELECT + START` 退出）。
- **开放商店、TF1 拖放安装、Wi-Fi 远程访问与虚拟局域网：** 免账号逛 16:9 精选轮播、`游戏` / `应用` / `服务` / `启动器` 分类与实时搜索（支持仓库与短链直达、安装前本地资源检查、Stable/Dev 通道、单包最大 2 GiB 原生包与可选 DLC）。把 TF1 卡插回 Mac/Windows 即可直接往 `GIZLETDATA/apps/` 拖入 `.gzl` / `.gzla` 包（开机自动后台解压并显示进度）。在 **设置 → Gizlet 账号** 扫码登录后即可开启 **Wi-Fi 访问**（HTTPS 桌面端 / HTTP 浏览器）与内置 **虚拟局域网**（`gizlet-lan`），同时支持单网静态 IPv4 / 自定义 DNS、带投屏与组网仲裁的 **Wi-Fi 省电开关**、离线手动日期时间 + STUN/RIR 自动时区与 SSH。[远程连接](launcher/README.md#remote-connection)
- **PipeWire 音频与外设：** 系统级 PipeWire + WirePlumber 统一混音与无感热切换，覆盖机身扬声器 / 3.5mm、USB 声卡 / 耳机、蓝牙耳机与音箱（FastStream / aptX LL / aptX / SBC-XQ / SBC / LC3）/ 手柄 / BLE 遥控器、USB 有线网卡、**AirPlay 2 / DLNA 无线投屏**、纯音频 **隔空播放音频（RAOP）** 音箱串流及局域网 IPP / AirPrint 免驱打印。
- **性能调校、可选 Mali-G31 驱动与统一硬件诊断：** **设置 → 性能** 在底部吸顶保存栏中统一提供 RK3326 CPU / GPU（最高 600 MHz）/ 可选内存 DMC（最高 768 MHz）频率范围调节（附红色超频风险提示与重启前黑屏恢复弹窗）、**Mali-G31 图形驱动**切换（默认 `Mesa` 与实验性 **`gizlet/g31`** Rust 驱动，开机异常自动回退 Mesa）、默认关闭的 **ZRAM** 内存压缩开关，以及 **扬声器调校**（最高 `+12 dB` 软拐点峰值限幅数字增益与硬件余量 / `Line Out` 微调）。**设置 → 系统 → 硬件诊断** 汇总可续跑的自动与手动兼容性测试（`gizlet test`）、按键 / 震动 / RGB 灯效测试、多 SoC 音频与扬声器诊断、原生像素屏幕测试、USB 路由与外设检查、指示灯测试、四页签硬件 / 引导 / 休眠报告导出（`gizlet diag`），以及 [`gizlet diag video`](launcher/README.md#video-diagnostics)（离屏 1080p H.264 硬解检查，支持 `--json`）。[硬件诊断](launcher/README.md#hardware-diagnostics)
- **多本地档案、儿童模式与早期低电保护：** 一机多人各自保留存档、自定义启动器与后台服务；可为儿童档案开启家长 PIN 与应用白名单；统一早期低电拦截与关机充电画面。
- **签名整机 A/B OTA 与故障回滚：** 后台下载并验签整机系统更新——通过双引导槽与内嵌 initramfs 升级内核（`Image`）、设备树、`boot.scr` 与基础 `rootfs.sqfs`（`b1-<8hex>`），同步更新内容寻址 Runtime 1（`r1-<8hex>`）及启动器 + CLI；未改动的底包或运行时自动跳过下载，**稳定 / 开发**双通道统一按 A/B 双槽滚动，新系统或启动器起不来时由 U-Boot / 会话自动回退。

---

## 通过 OTG 使用 U 盘

需要包含 USB 存储驱动的系统卡（最新系统卡镜像及整机 A/B OTA 更新均已包含）。先断开电脑线，在 **设置 → USB** 将可切换的端口设为 **主机模式**，再通过 OTG 转接头接入 U 盘、移动硬盘或读卡器。R36S V30 和 R36MAX2 的外接口与板载 Wi-Fi 共用控制器。多盘或供电需求较高的硬盘建议接带独立供电的 USB 集线器。

系统会只读挂载支持的 FAT32、exFAT、ext4 和 NTFS 分区。需要索引游戏时，打开 **我的 ROM** 即可与 TF1、TF2 一起扫描。重新接入可复用已有索引。在电脑上增删文件后，在 **我的 ROM** 中重新扫描对应分区即可。拔盘或切换 USB 模式前，在 **设置 → 存储** 中选择 **安全弹出**，看到成功提示后再拔盘。此操作会卸载所选磁盘的所有分区，并保留系统卡上的索引。

## 支持机型与安装

质子 OS 按 SoC 家族提供独立 microSD 卡镜像，共享同一套只读 `rootfs`、基础运行时 Runtime 1（`1.sqfs`）、启动器与商店：

- **Rockchip RK3326**（`gizlet-os-rk3326.img.gz`）：
  - *开机自动探测：* **R36S**（原版双内存含 R36S-V12 Panel 0 ST7703 与 V30 NV3051D）、**R36MAX2**（1024×768）、**R36S V12 Clone**（8 GB eMMC）、**G80C / G80CA**、**R36S V20**。
  - *手动选板（`dtbs/selection.txt`）：* **Kinhank K36**、**Anbernic RG351V**（Panel 1 NV3051D 与 Panel 2 ST7703 自动探测）、**Anbernic RG351MP**、**Powkiddy RGB20S**（NV3051D 与 ST7703 自动探测）、**Powkiddy RGB10X**（NV3051D 与 ST7703 自动探测）。[RK3326 指南](soc/rockchip/rk3326/README.md)
  - *实验性手动选板：* [XiFan DC35V](soc/rockchip/rk3326/boards/xifan/dc35v/README.md)（RK915 SDIO Wi-Fi，已完成部分真机验证）。
- **Rockchip RK3566**（`gizlet-os-rk3566.img.gz`，Mali-G52 MP2 / Panfrost，实验性支持 / 手动选板）：**Anbernic RG353V / RG353VS / RG353M / RG353P / RG353PS**（自动探测 MIPI DSI v1/v2 屏幕；仅从外置 TF1 卡启动，不改动机身 eMMC）。[RK3566 指南](soc/rockchip/rk3566/README.md)
- **Allwinner H700**（LPDDR4 用 `gizlet-os-h700.img.gz`，2025/2026 LPDDR3 版本用 `gizlet-os-h700-lpddr3.img.gz`，Mali-G31 MP2 / Panfrost，手动选板）：**Anbernic RG35XX Plus / 2024 / H / SP / Pro**、**RG40XX H / V**、**RG34XX / SP**、**RG28XX**、**RG CubeXX**（支持 DE33 `/dev/gizlet-osd` 硬件叠加层，RG40XX H/V 与 RG CubeXX 支持摇杆 RGB 灯效）。[H700 指南](soc/allwinner/h700/README.md)
- **Allwinner A133 / A133P**（`gizlet-os-a133.img.gz`，主线 `drm/imagination` + Mesa PowerVR Vulkan / Zink）：**TRIMUI Brick Pro**（`TG4040`，6 款 DSI 屏幕自动探测、板载 XR829 Wi-Fi 与蓝牙、霍尔摇杆；仅从外置 TF 卡启动，不改动机身 eMMC）。[A133 指南](soc/allwinner/a133/README.md)

下载 **[Gizlet 桌面版](https://gizlet.io/install)**（macOS / Windows）即可一键写卡（全新 4 分区布局），或选择「更新系统」在保留全部用户数据的前提下升级现有 3 分区或 4 分区卡。请务必保留原装 TF1 卡作备份。板型选择、TF2/eMMC 挂载与本地刷写脚本（`flash.sh` / `flash.ps1`）见 [RK3326 指南](soc/rockchip/rk3326/README.md) 及各 SoC 指南。

---

## 仓库目录

新文件该放哪，见 [AGENTS.md](AGENTS.md#where-new-code-goes)。

| 路径 | 职责 |
| --- | --- |
| `soc/` | 各 SoC 家族 U-Boot、Linux 7.1.2 内核、单板设备树目录（`boards/<brand>/<model>/`）、屏幕探测与分区布局（[RK3326](soc/rockchip/rk3326/README.md) · [RK3566](soc/rockchip/rk3566/README.md) · [H700](soc/allwinner/h700/README.md) · [A133](soc/allwinner/a133/README.md)） |
| `rootfs/` | 锁定版本的 Debian `trixie` arm64 基础系统、PipeWire/WirePlumber、`gizlet-usb-mode`、A/B OTA 引导与存储 v2 脚本及系统配置 |
| [`runtime/`](runtime/README.md) | 基础运行时 Runtime 1（`1.sqfs`，按组件分目录）：Debian `forky` 库、Mesa 26.3.2、可选 `g31` 驱动、raylib 6.0 & 6.2、SDL2 & SDL3、GStreamer、PipeWire ALSA 插件、`gptokeyb2`、PDFium、JPEG 62 & 8、PNG、FreeType、OpenGL、OpenAL Soft、`C.UTF-8` locale、质子字体 |
| [`launcher/`](launcher/README.md) | 15 个分层 crate 组成的 Rust + `rayui` 掌机启动器、`gizlet` CLI、商店、我的 ROM 与分片资源扫描、`gizlet-inputd` 虚拟手柄总线、宿主机代理、AI 网关、Wi-Fi 访问、虚拟局域网 UI、性能调校、硬件诊断与系统菜单 |
| `services/` | 不依赖启动器的程序：内嵌 A/B `initramfs`、开机动画（`splash`）、电源守护（`power`）、耳机检测（`audio-jack`）、扬声器增强（`audio-boost`）与会话（`session`） |
| `examples/` | 示例软件包（如打印测试 `print-worksheet`） |
| `targets/` | 各 SoC SD 卡镜像装配与 QEMU / 镜像 / A/B OTA / 存储 v2 / 打印 / 收件箱测试套件 |
| [`third_party/`](third_party/README.md) | 钉死的上游源码与集中预打补丁归档（Linux 7.1.2、U-Boot、TF-A、rkbin、Mesa、`g31`、SDL2、SDL3、raylib、固件、`gizlet/rocknix`、`rk915`、`gptokeyb2`、`gizlet-lan`）及许可证声明 |
| [`devops/`](devops/bazel/krun/README.md) | Bazel 构建规则、`libkrun` 微型构建虚拟机、模块化 QEMU 测试、写卡、文档链接校验与发布脚本 |

---

## 从源码构建

在 Apple Silicon Mac 上安装 **Bazel 9.3.3** 即可构建（无需额外交叉编译环境，Bazel 会在可复现的 `libkrun` 微型虚拟机中完成全部原生构建和镜像测试，详见 [Build VM](devops/bazel/krun/README.md)），也支持在 ARM64 Linux 主机上直接构建。

```sh
# 构建 RK3326 / RK3566 / H700（LPDDR4 & LPDDR3）/ A133 系统卡镜像
bazel build --config=rk3326 //targets/sd_image/soc/rockchip/rk3326:gizlet-os-rk3326
bazel build --config=rk3566 //targets/sd_image/soc/rockchip/rk3566:gizlet-os-rk3566
bazel build --config=h700   //targets/sd_image/soc/allwinner/h700:gizlet-os-h700 \
                            //targets/sd_image/soc/allwinner/h700:gizlet-os-h700-lpddr3
bazel build --config=a133   //targets/sd_image/soc/allwinner/a133:gizlet-os-a133

# 运行 CI 与发布运行的全部测试：镜像、rootfs、QEMU 启动、A/B OTA、存储 v2 迁移、
# 打印与收件箱，以及启动器单元测试、Runtime 1、开机动画、电源服务与脚本。
# 在 Mac 上，--config=rk3326 下会跳过在本机运行的 C 测试；不加该配置即可运行它们。
bazel test --config=rk3326 --test_output=errors --local_test_jobs=1 \
  //targets/sd_image/soc/rockchip/rk3326:release_tests
```

验证硬件功能时，可以在 `main` 上手动运行 [Dev card images](.github/workflows/dev-cards.yml)，填入当前已发布的开发版本号 `vX.Y.Z-dev.N`。工作流验证 OTA 清单签名后，按清单中的提交构建测试镜像。14 天内可从该次 Actions 运行下载镜像、提交号和 SHA-256 校验值。测试镜像独立于签名 OTA 和稳定版刷卡目录，建议写入备用卡验证。

## 参与贡献

Gizlet 所有开源仓库均欢迎提交 Pull Request 和 Issue（见 [Gizlet 组织贡献政策](https://github.com/gizlet/.github/blob/main/CONTRIBUTING.zh-CN.md)）。由于构建与审查运行在本地 / 自建 Runner 上，**外部 PR 可能会处于 pending 状态且不会被直接合并**——维护者会用内部 AI 筛选并重审收到的 PR，对有用的贡献在内部修复后以内部 PR 走完完整 CI 与代码审查流程，并在合并时以 **`Co-authored-by`** 保留原作者署名；没有任何有用内容的 PR 将直接关闭。

对于 `gizlet/os`，外部贡献重点聚焦于**实板适配、单板硬件修复、全新 SoC 家族移植与真机实测验证**。提交前请阅读 [贡献指南](CONTRIBUTING.zh-CN.md)（[English](CONTRIBUTING.md)），其中明确了单板与新 SoC 的代码修改白名单、新 SoC 涉及 `launcher/` 的专项要求、AI 协作最低模型门槛（**Gemini 4 Neon+** / **Claude Opus 5.5+** / **GPT-6.3 Astra+**）、本地 Bazel 与真机验收标准（`gizlet test all`）以及 [PR 模板](.github/pull_request_template.md)。

## CI、发布与许可证

- **CI 与审查** — 内部 PR 通过 [Gizlet 共享工作流](https://github.com/gizlet/.github) 执行 `Bazel build and test (R36S)` 和 `Codex Code Review`。Triage 先触发 `/codex-review`，审查通过后自动发 `/ci`（写入者随时可手动评论 `/ci` 或 `/ci full`）。`/ci` 按 `main` 上的[分流规则](.github/ci/build_scope.py)选择检查：文档改动只查链接；单一 SoC（或 Allwinner 公共目录）改动跑对应平台的完整检查；共享用户态改动在 RK3326 上跑完整 `release_tests`，在其余平台构建镜像并执行 `image_test`/`rootfs_test`（若同时改到某平台 SoC 目录则追加该平台的 QEMU `boot_test`）；工作流、构建脚本、`third_party/`、未知路径改动及推送 `main` 仍跑全部四个平台的完整 QEMU。写入者可用 `/ci full` 或 **Build** 的 `full` 选项强制全量检查。
- **版本发布：** 在 `main` 推送 `vMAJOR.MINOR.PATCH` tag 发布全部五款完整卡镜像、整机 A/B OS 更新（`Image`、DTB、`rootfs.sqfs`）、Runtime 1 与启动器签名 OTA（稳定通道），并将签名清单附到 GitHub Release；每次合并到 `main` 自动发布开发版整机 A/B OS + Runtime + 启动器 OTA（`?channel=dev`）。
- **许可证：** 本仓库原创代码采用 [Apache License 2.0](LICENSE) 许可，镜像内第三方组件遵循各自上游许可证，详见 [third_party/README.md](third_party/README.md)。
