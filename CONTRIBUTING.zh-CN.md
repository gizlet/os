# 参与贡献质子 OS（Gizlet OS）

[English](CONTRIBUTING.md) · [Gizlet 组织贡献政策](https://github.com/gizlet/.github/blob/main/CONTRIBUTING.zh-CN.md) · [README](README.zh-CN.md) · [PR 模板](.github/pull_request_template.md)

感谢你愿意把 **质子 OS（Gizlet OS）** 适配到更多 ARM64 复古掌机上。

---

## 1. 外部贡献的处理方式

与 [`github.com/gizlet`](https://github.com/gizlet/.github/blob/main/CONTRIBUTING.zh-CN.md) 下的所有开源项目一致，**`gizlet/os` 同时接受 Pull Request 和 Issue，并将外部 PR 按类似 Issue 的方式处理，而不是直接合并**：

- **为什么不直接合并外部 PR：** Gizlet 仓库的 Bazel 构建、QEMU 测试与代码审查运行在**本地 / 自建 Runner** 上。出于安全与流程一致性考虑，来自 fork 的外部 PR 不会自动触发 CI，也不会被直接合并。
- **PR 可能会处于 Pending 状态：** 所有外部 PR **都可能会处于 pending 状态**，**不会及时地直接合并**。
- **AI 筛选 → 内部重审修复并重提内部 PR：** 维护者会使用内部 AI 工作流对收到的 PR 和 Issue 进行筛选与重新审查。如果 PR 或 Issue 中包含有用的板级适配、问题修复或改进思路，我们会在内部修复、完善相关实现，并**由我们在仓库内部分支重新发起一个新的内部 PR**，完整走一遍内部审核流程（包括 `Codex Code Review`、自建 Bazel CI 与维护者审查等）。
- **`Co-authored-by` 署名致谢：** 只要你的 **PR 或 Issue** 被采纳，内部 PR 合并时，我们都会在提交信息中加上 **`Co-authored-by`** 将你署名为共同作者（Co-Author），并在关闭原 PR 或 Issue 时附上对应的内部 PR / 合入链接。
- **无用 PR 直接关闭：** 如果 PR 中没有任何有用的内容（例如未经真机验证的猜测性修改、破坏性或低价值改动等），我们会**直接关闭**。

### 为什么我们要采用这种 PR 和 Issue 的处理方式？

很多贡献者可能会有疑问：既然外部 PR 不会被直接合并，为什么还要采用这种同时接受 PR 和 Issue、再由内部重提 PR 的处理方式？

- **PR 能更精确地表达你想做什么，写清楚的 Issue 同样可以：** 提交 PR 时，用具体的代码、设备树和 diff 往往比纯文字更能精确表达你想做什么、想改哪里以及预期效果；当然，通过 Issue 把需求、思路或硬件信息写明白也完全可以。
- **维护者与 AI 都会理解你的 PR 或 Issue，并由内部重新发起 PR：** 收到你的 PR 或 Issue 后，维护者和我们的内部 AI 都会去理解你的 PR 或 Issue 想做什么、要解决什么问题；随后我们会在内部整理、修复并重新发起一个新的内部 PR，让改动安全、完整地走完自建 CI 与审查流程。
- **只要采纳你的 Issue 或 PR，你都会成为 Co-Author：** 无论是你的 **Issue** 还是 **PR**，只要被采纳，在对应的内部 PR 合入时，我们都会在 git 提交记录中通过 **`Co-authored-by`** 把你署名为 **Co-Author（共同作者）**。所以**并不一定你的代码被直接合并了，你才是这个项目的协作者**——无论是用 PR 精确表达实现，还是用清晰的 Issue 提出被采纳的方案或硬件依据，你都会以协作者身份记入提交历史与 GitHub 贡献记录中。

---

## 2. 当前重点接受的贡献范围

目前本仓库对外贡献**重点聚焦在实板适配、单板硬件修复、全新 SoC 家族移植与真机实测验证**。

无关的启动器功能新增、商店/网络/服务重构，或缺乏真机实测的猜测性改动**暂不接受**（除非已在 Issue 中与维护者提前达成一致）。

贡献按影响面严格分为两条通道：

| 通道 | 适用范围 | 是否需先开 Issue 提案 | 是否允许改 `launcher/` |
| --- | --- | --- | --- |
| **通道 1 — 已有 SoC 单板新增 / 修复** *（推荐）* | 在现有 SoC 家族（`rockchip/rk3326`、`rockchip/rk3566`、`allwinner/h700`、`allwinner/a133`）下新增机型或修复单板硬件问题。 | 否（复杂硬件建议先沟通） | **禁止** |
| **通道 2 — 全新 SoC 家族适配** | 移植尚未支持的 ARM64 SoC 家族（例如 NGP45HT 使用的 Rockchip RK3562）。 | **必须** — 须先确认主线 Linux `7.1.2`、主线 U-Boot 与开源 GPU 可行性 | **仅在严格限定条件下允许**（见[第 4.3 节](#43-通道-2-涉及-launcher-的专项要求)） |

---

## 3. AI 协作规范与最低模型门槛

底层板级适配（设备树、MIPI DSI 面板初始化序列、U-Boot/内核补丁、启动器硬件接口）容错率极低：轻微幻觉就会导致黑屏、供电异常，甚至破坏其他已支持机型的启动。

- **允许的最低 AI 模型门槛：** 如在编写、修改或调试本仓库代码的过程中使用 AI 编程助手，**必须**使用以下前沿推理模型或更新版本：
  - **Google Gemini：** **Gemini 4 Neon** 及以上
  - **Anthropic Claude：** **Claude Opus 5.5** 及以上
  - **OpenAI：** **GPT-6.3 Astra** 及以上
- **明确拒收：** 不接受低于上述门槛的小模型、旧代模型或轻量/蒸馏模型来编写内核、U-Boot、设备树、构建规则或系统级启动器代码。
- **强制如实披露：** 每个 PR 必须在描述中如实写明使用的 AI 工具及**精确模型名称**（若完全人工编写，请明确填写 `无 / None`）。
- **人工全权负责，拒收盲提 PR：** AI 仅作辅助，贡献者本人对全部改动负责——必须清楚每一行改动的作用，并完成本地 Bazel 测试与**真机实测**。直接提交未经真机验证、没有实际用处的 AI 盲提 PR 将被直接关闭。

---

## 4. 严格代码范围边界

每个 PR 应严格落在对应通道的文件白名单内，且只针对**单一款目标板子或单个目标 SoC** 做最小必要修改——这有助于我们在内部重审并重新发起内部 PR 时干净地采纳你的改动。

### 4.1 通道 1 — 已有 SoC 下的单板新增 / 修复（白名单与禁区）

**允许修改的文件白名单：**

- **单板独立目录（核心改动全部收敛在此）：** `soc/<vendor>/<soc>/boards/<brand>/<model>/`（没有品牌的 R36 机型放在 `r36/` 下）
  - 板级设备树（`gizlet-<model>.dts`）与面板初始化文件（`<model>-panel*.dtsi`），按需声明 `/gizlet-audio`、`/gizlet-usb-ports`、`/gizlet-freq` 等设备树契约。
  - 板级元信息（RK3326 的 `board.bzl`）、四语展示提示 `hint`（`en`、`zh-CN`、`zh-TW`、`ja`）与机型 `README.md`。
  - 板级磁盘挂载规则（`90-*-disks.rules`）：必须严格匹配本板精确的 `compatible` 字符串，严禁通配影响其他机型。
  - 编译后 DTB 断言脚本（`verify.py`）：校验关键节点、GPIO 与面板 DCS 序列 SHA-256（由 `image_test` 自动执行）。RK3326 各板共有的检查已经写在 [boards/common/board_checks.py](soc/rockchip/rk3326/boards/common/board_checks.py) 里，填上本板的数值调用即可。
  - 仅在万不得已时的板级专用内置驱动（例如 [rg351v/board.bzl](soc/rockchip/rk3326/boards/anbernic/rg351v/board.bzl) 中的 `builtin_sources`）：入口必须检查 `of_machine_is_compatible()`，保证在其他板子上完全不生效。
- **同 SoC 内的最小注册点（仅追加目标板，禁止改动他人条目）：**
  - `soc/<vendor>/<soc>/boards/registry.bzl`（例如 [RK3326 注册表](soc/rockchip/rk3326/boards/registry.bzl)）：追加新板条目，**默认必须设 `detect = None`（仅手动选板）**，绝不改动 `BOARDS[0]` 兜底板或已有板型的自动识别条件。构建期会自动生成 `dtbs/boards.json` 供桌面端选板和启动脚本使用，**无需改动启动器或桌面端**。
  - `soc/<vendor>/<soc>/boot/update-models`：按相同顺序追加新板设备树根节点的 `model` 字符串（供本地 `--update` 校验）。
  - `soc/<vendor>/<soc>/BUILD.bazel`：仅限非 RK3326 SoC（`rk3566`、`h700`、`a133`）新增板型系列时做最小文件导出。
- **可选的上游 DTS 引用（仅追加）：**
  - [third_party/rocknix/repositories.bzl](third_party/rocknix/repositories.bzl)：仅允许在**不改 `_COMMIT`、不动已有条目**的前提下，追加单个 `.dts`/`.dtsi`/`.panel` 及 SHA-256。
- **文档更新：**
  - `soc/<vendor>/<soc>/README.md`、[README.md](README.md) 与 [README.zh-CN.md](README.zh-CN.md)（须通过 [doc_links.py](devops/scripts/doc_links.py) 校验）。

**通道 1 明确禁区：**

- `launcher/`、`rootfs/`、`runtime/`、`services/`、`examples/`
- 同 SoC 共享层：`soc/<vendor>/<soc>/boot/`（U-Boot 补丁、`boot.cmd.in`、defconfig、`sdcard.cfg.in`）、共享 `soc/<vendor>/<soc>/kernel/`（`kernel.config` 与共享补丁）、`soc/<vendor>/<soc>/config/`、`soc/<vendor>/<soc>/storage/`、`soc/<vendor>/<soc>/boards/common/`、`soc/<vendor>/common/`，以及任何其他机型的板级目录
- `devops/`、`.github/`、`.bazelrc`、`MODULE.bazel` 及其他无关 `third_party/` 包

若某块单板确需开启共享内核选项或修改共享补丁，请先开 Issue 讨论并拆分为独立前置 PR，严禁混在单板 PR 里。

### 4.2 通道 2 — 全新 SoC 家族适配（白名单与禁区）

动手写代码前，**必须先开提案 Issue** 明确以下三项可行性：
1. 主线 Linux `7.1.2`（或精简干净的补丁）对 CPU、显示、存储、音频、输入与电源的支持情况。
2. 主线 U-Boot 支持情况以及可合法分发的 DDR TPL / BL31 / TF-A 引导产物。
3. Mesa 支持的开源 GPU 驱动路径（如 Panfrost / PanVK / 主线 `drm/imagination` + PowerVR/Zink）。

**允许新建的独立目录：**

- `soc/<vendor>/<soc>/`：自包含的 SoC 目录（`BUILD.bazel`、`card.bzl`、`image_templates.bzl`、`sdcard.cfg.in`、`boot/`、`kernel/`、`config/`、`storage/`、`boards/`、`rootfs_checks.py`、`README.md`）。
- `targets/sd_image/soc/<vendor>/<soc>/BUILD.bazel`：接入 [targets/sd_image/soc/defs.bzl](targets/sd_image/soc/defs.bzl) 的 `gizlet_soc_image`。

**允许的最小共享接线文件：**

- [`.bazelrc`](.bazelrc)：仅追加 `build:<soc>` 平台配置段。
- `third_party/` 钉死文件（如 [third_party/rkbin/repositories.bzl](third_party/rkbin/repositories.bzl)、[third_party/rocknix/repositories.bzl](third_party/rocknix/repositories.bzl)、[third_party/README.md](third_party/README.md)）：仅追加新 SoC 的 SHA-256 固件/DTS 与许可证声明，不动已有 SoC 条目。
- `devops/bazel/soc/tests/`：仅在确需新引导格式时新增一个卡片测试。新 SoC 根文件系统的特有内容写在它自己的 `rootfs_checks.py` 里（参照 [RK3566 的](soc/rockchip/rk3566/rootfs_checks.py)），不写进共用的 [rootfs_test.py](devops/bazel/soc/tests/rootfs_test.py)。
- [README.md](README.md) 与 [README.zh-CN.md](README.zh-CN.md)。
- 符合[第 4.3 节](#43-通道-2-涉及-launcher-的专项要求)严格要求的 `launcher/` 最小硬件适配改动。

**外部 PR 明确禁区（由维护者在内部 PR 中统一接入）：**

- `.github/workflows/` 与 `.github/ci/`（CI、分流与发布工作流）
- [devops/scripts/release.py](devops/scripts/release.py)、[devops/scripts/release_test.sh](devops/scripts/release_test.sh) 与 `devops/secrets/`
- `rootfs/` 核心安全/存储/OTA 脚本、`runtime/` ABI，以及提案 Issue 未批准的 `services/` 改动

### 4.3 通道 2 涉及 Launcher 的专项要求

仅**通道 2（新 SoC 适配）**在确有真实硬件差异且**无法在内核或设备树层吸收**时，才允许触及 `launcher/`。

**允许触及的硬件相关模块：**

- **TF2 扩展卡识别：** 在板级 udev 规则中设置 `ENV{GIZLET_DISK_ROLE}="tf2"` 即可（由 [rootfs/usr/lib/udev/rules.d/91-gizlet-disks.rules](rootfs/usr/lib/udev/rules.d/91-gizlet-disks.rules) 统一分发 `gizlet-disk@%k.service`），无需改动 [launcher/src/system/tf2.rs](launcher/src/system/tf2.rs) 或 [launcher/crates/session/src/host_broker/removable.rs](launcher/crates/session/src/host_broker/removable.rs)。
- **音频通路与扬声器调音：** [launcher/crates/device/src/audio_volume.rs](launcher/crates/device/src/audio_volume.rs)、[launcher/crates/device/src/audio_tuning.rs](launcher/crates/device/src/audio_tuning.rs)、[launcher/crates/device/src/mixer.rs](launcher/crates/device/src/mixer.rs)（仅当 `/gizlet-audio` 设备树节点无法覆盖该声卡拓扑时）。
- **内置手柄归一化：** [launcher/crates/controllers/src/inputd](launcher/crates/controllers/src/inputd)、[launcher/crates/device/src/input_resolve.rs](launcher/crates/device/src/input_resolve.rs) 或 [launcher/src/input.rs](launcher/src/input.rs)（优先在内核输入驱动里对齐标准 Linux `EV_KEY`/`EV_ABS` 手柄事件码，确有遗留差异时才在用户态处理）。
- **专用硬件外设与诊断探针：** [launcher/crates/device/src/rgb_leds.rs](launcher/crates/device/src/rgb_leds.rs)（摇杆 RGB sysfs 灯效控制）、[launcher/crates/device/src/osd.rs](launcher/crates/device/src/osd.rs)（`/dev/gizlet-osd`）、[launcher/crates/device/src/backlight.rs](launcher/crates/device/src/backlight.rs)、[launcher/crates/diagnostics/src](launcher/crates/diagnostics/src)。
- **非常规分辨率/屏幕比例排版修复：** [launcher/src/ui](launcher/src/ui)（仅当现有响应式布局在目标屏幕上出现裁切或错位时）。

**改动 `launcher/` 必须全部满足以下硬要求：**

1. **能力探测优先，严禁按板名硬编码：** 必须通过 Device Tree 契约节点（`/gizlet-audio`、`/gizlet-freq`、`/gizlet-usb-ports`）、标准 sysfs（`/sys/class/backlight/*`、`/sys/class/power_supply/*`）或设备能力探测开关功能；硬件不存在时必须静默隐藏。**禁止**写 `if model == "NGP45HT"` 这类按市售机型名判断的分支。
2. **严禁触碰无关业务与安全红线：** 不得修改商店按 ID 替换安装及多档案存档保留规则（见 [AGENTS.md](AGENTS.md)）、OTA、账号与沙箱权限、Host Broker 安全策略、Wi-Fi 访问、虚拟局域网、AirPlay 或其他无关 UI 流程。
3. **独立提交 + 明确说明原因：** `launcher/` 改动必须放在与 `soc/` 分离的独立 commit 中，并在 PR 正文说明“为什么不能在内核或设备树层解决”。
4. **补充单元测试与全尺寸零回归：** 必须补充覆盖新硬件路径的 Rust 单元测试，并跑通 `bazel test --config=rk3326 //launcher:cargo_test`、既有屏幕尺寸（640×480、720×720、720×480、1024×768）的 UI 测试以及 RK3326 QEMU `boot_test`。

---

## 5. 底层技术硬红线

所有硬件适配提交都必须遵守以下不可妥协的红线：

1. **仅限主线内核与开源 GPU 栈：** 必须基于仓库当前钉死的主线 Linux `7.1.2`、主线 U-Boot（RK3326 沿用现有 Hardkernel U-Boot 链）以及 Mesa 开源图形驱动。不接受厂商闭源 BSP/老内核（`4.4`、`4.19`、`5.10` 等）或闭源用户态图形库。
2. **绝不写入机身内部 eMMC：** 质子 OS 仅从外置 TF1 卡启动，绝不对机身 eMMC 做分区、格式化或写入操作；如需访问内部 eMMC，仅允许以 `ro,noload` 只读挂载到 `/media/emmc/`。
3. **可切换 USB OTG 开机默认安全 0 V：** 禁止在可切换 OTG VBUS 电源上保留 `regulator-boot-on` / `regulator-always-on`；必须通过 `/gizlet-usb-ports` 明确声明物理接口且可切换端口 `default-mode = "disabled"`。
4. **干净的原厂屏幕时序：** 面板 `*.dtsi` 仅允许保留可整分频的干净原厂时序（严禁合成非整分频模式）、在 `panel-generic-dsi` 中使用十六进制 `wait=` 延时、按需声明 `gizlet,full-panel-init;`，并在 `verify.py` 中校验完整 DCS 序列的 SHA-256。
5. **新板默认手动选板（`detect = None`）：** 已有 SoC 下的新增板型默认通过 `GIZLETBOOT/dtbs/selection.txt` 手动选板，在获得明确且不与已有板型冲突的冷启动硬件指纹前，不得介入自动选板。
6. **Bazel 确定性构建与零警告：** 所有外部下载必须钉死 SHA-256，构建阶段严禁联网；每个 DTB 必须以零 `dtc` 警告编出，并配有可通过的 `verify.py`。
7. **守护用户数据与安装契约：** 遵循 [AGENTS.md](AGENTS.md)，不得破坏 `--update` 保留数据分区或各档案存档保留逻辑。

---

## 6. 从零到提交的标准流程

### 第 1 步：只读采集硬件信息

- 务必完整保留原装 TF1 卡作备份，**绝不对原装卡执行写操作**。
- 以只读方式提取原厂 DTB、面板初始化序列、GPIO/ADC 接线、PMIC/声卡/Wi-Fi 芯片型号和启动日志。
- RK3326 机型可将现有质子 OS 刷到备用卡后冷启一次，再通过 Gizlet 桌面端的「启动日志…」只读查看 `uboot.log`、`gizlet.log` 与自动提取的板载 eMMC DTB。详见 [RK3326 新板模板](soc/rockchip/rk3326/boards/template/README.md) 及各 SoC 文档（[RK3326](soc/rockchip/rk3326/README.md) · [RK3566](soc/rockchip/rk3566/README.md) · [H700](soc/allwinner/h700/README.md) · [A133](soc/allwinner/a133/README.md)）。

### 第 2 步：在白名单范围内实现适配

- 参照对应模板或最接近的同类板型在 `soc/<vendor>/<soc>/boards/` 下编写设备树、磁盘规则与 `verify.py`。
- 在 `boards/registry.bzl` 补全 `en`、`zh-CN`、`zh-TW`、`ja` 四语 `hint` 说明。
- 严格对照[第 4 节](#4-严格代码范围边界)自查 diff，确保没有越界文件。

### 第 3 步：本地 Bazel 构建与全套自动化测试

可在 Apple Silicon Mac（安装 Bazel 9.3.3 即可，Bazel 会在可复现的 `libkrun` 微型虚拟机中完成构建与测试，见 [Build VM](devops/bazel/krun/README.md)）或 ARM64 Linux 主机上运行：

```sh
# 1. 文档链接检查（必跑）
python3 -I devops/scripts/doc_links.py devops/scripts/doc_links.py

# 2. 目标 SoC 的镜像构建与测试（按实际改动的 SoC 选择）

# RK3326
bazel build --config=rk3326 //targets/sd_image/soc/rockchip/rk3326:gizlet-os-rk3326
bazel test --config=rk3326 --test_output=errors --local_test_jobs=1 \
  //devops/bazel/soc:runner_test \
  //soc/rockchip/rk3326:adc_keys_test \
  //soc/rockchip/rk3326:diag_parser_test \
  //soc/rockchip/rk3326:storage_test \
  //targets/sd_image/soc/rockchip/rk3326:image_test \
  //targets/sd_image/soc/rockchip/rk3326:rootfs_test \
  //targets/sd_image/soc/rockchip/rk3326:boot_test

# RK3566
bazel build --config=rk3566 //targets/sd_image/soc/rockchip/rk3566:gizlet-os-rk3566
bazel test --config=rk3566 --test_output=errors --local_test_jobs=1 \
  //targets/sd_image/soc/rockchip/rk3566:image_test \
  //targets/sd_image/soc/rockchip/rk3566:rootfs_test \
  //targets/sd_image/soc/rockchip/rk3566:boot_test

# H700
bazel build --config=h700 //targets/sd_image/soc/allwinner/h700:gizlet-os-h700 \
                          //targets/sd_image/soc/allwinner/h700:gizlet-os-h700-lpddr3
bazel test --config=h700 --test_output=errors --local_test_jobs=1 \
  //targets/sd_image/soc/allwinner/h700:image_test \
  //targets/sd_image/soc/allwinner/h700:image_lpddr3_test \
  //targets/sd_image/soc/allwinner/h700:rootfs_test \
  //targets/sd_image/soc/allwinner/h700:boot_test

# A133
bazel build --config=a133 //targets/sd_image/soc/allwinner/a133:gizlet-os-a133
bazel test --config=a133 --test_output=errors --local_test_jobs=1 \
  //targets/sd_image/soc/allwinner/a133:image_test \
  //targets/sd_image/soc/allwinner/a133:rootfs_test \
  //targets/sd_image/soc/allwinner/a133:boot_test

# 3. 若通道 2 改到了 launcher/，须额外通过启动器单元测试与 RK3326 release_tests
bazel test --config=rk3326 --test_output=errors --local_test_jobs=1 \
  //launcher:cargo_test \
  //targets/sd_image/soc/rockchip/rk3326:release_tests
```

### 第 4 步：刷写备用卡与真机全量实测

**真机实测是硬件适配改动被内部 PR 采纳的硬门槛**。使用一张**备用** microSD 卡刷入你刚编出的镜像：

```sh
# macOS / Linux（全新写卡用 --erase，已有质子 OS 卡保留数据升级用 --update）
devops/scripts/flash.sh --image bazel-bin/targets/sd_image/soc/<vendor>/<soc>/gizlet-os-<soc>.img \
  --disk /dev/diskN --erase
```

Windows 管理员 PowerShell 下使用 [devops/scripts/flash.ps1](devops/scripts/flash.ps1)。若为手动选板机型，插卡开机前先在 `GIZLETBOOT/dtbs/selection.txt` 写入 `<board>.dtb`。

在真机上必须完成以下两项验证：

1. **运行内置真机兼容性套件（`gizlet test all`）：**
   - 在掌机 **设置 → 系统 → 硬件诊断** 中启动，或经 SSH 运行 `gizlet test all`（覆盖 [launcher/src/compat_test.rs](launcher/src/compat_test.rs) 中的 19 项自动测试 + 4 项手动测试），自动在卡上保存脱敏报告。
2. **逐项完成真机硬件验收清单：**
   - **开机与显示：** 冷启动正常进开机动画与启动器、分辨率与方向正确、无撕裂/竖条纹、背光调节平滑且不会全黑；记录探测到的 MIPI DSI 屏 ID（若适用）。
   - **按键、摇杆与震动：** 在按键测试页逐一验证方向键、A/B/X/Y、L1/L2/R1/R2、Start/Select、FN（或长按 Select）、L3/R3、摇杆方向与死区、音量键、电源键及震动马达（如有）。
   - **音频与耳机切换：** 扬声器出声干净、3.5 mm 耳机出声正常、插拔耳机自动切换通道无误。
   - **电池与充电：** 电压/电量百分比准确、插电状态与充放电电流方向正确、正常关机与重启。
   - **休眠与唤醒：** 深度休眠 / s2idle 正常进入并唤醒，唤醒后屏幕、手柄、音频与 Wi-Fi 恢复正常，不误触唤醒按键事件。
   - **无线连接：** 板载或 USB Wi-Fi 正常扫描/联网；蓝牙正常扫描/配对（如硬件支持）。
   - **USB OTG：** 可切换接口开机默认 0 V（`disabled`），`host` 模式与 `device`（USB 连接电脑）模式均按硬件能力正常工作。
   - **存储：** TF1 四分区正常（`GIZLETDATA` exFAT 挂载在 `/media/tf1`）、TF2 正常挂载与安全弹出（`/media/tf2`，如有）、内部 eMMC 严格只读（`/media/emmc/`，如有）。
   - **系统健康：** `systemctl --failed` 输出为 **`0 loaded units listed`**。
   - **跨板回归（涉及共享 SoC 代码或 `launcher/` 时）：** 在至少一台既有支持机型上确认无回归（或如实说明验证范围）。

### 第 5 步：提交 PR（或 Issue）及后续处理流程

- 基于 `main` 提交 Pull Request 并完整填写 [`.github/pull_request_template.md`](.github/pull_request_template.md)（或直接提 Issue 附上硬件信息、DTB 与实测日志）。
- **外部 PR 会处于 Pending 状态、不会直接合并：** 由于本仓库使用本地 / 自建 Runner 运行 Bazel CI 与审查，来自 fork 的外部 PR 不会自动触发 `/codex-review` 或 `/ci`，且可能长期处于 pending 状态等待筛选排期。
- **内部 AI 筛选、修复并重新发起内部 PR：** 维护者会使用内部 AI 工作流理解、筛选并重新审查你的 PR 或 Issue。若包含有用的适配、修复或方案，我们会在内部修复并完善实现，并**由我们在仓库内部分支重新发起一个新的内部 PR**，走完 `Codex Code Review`、自建 Bazel CI（[`.github/ci/build_scope.py`](.github/ci/build_scope.py)）与维护者审查等完整内部流程。
- **`Co-authored-by` 署名致谢：** 只要你的 PR 或 Issue 被采纳，内部 PR 合并时都会通过 `Co-authored-by` 将你署名为共同作者（Co-Author），并在关闭原 PR 或 Issue 时附上对应的内部 PR 链接。
- **无用 PR 直接关闭：** 若 PR 没有任何有用内容（如未经验证的猜测性修改或缺少真机证据），将被直接关闭。

---

## 7. PR 格式与证据要求

为了让我们的 AI 筛选与内部重审能准确采纳你的贡献，所有 PR 应遵守以下格式规范：

### 7.1 PR 标题格式

采用 Conventional Commits 风格并明确写出 SoC / 板型范围：

- 通道 1（新增单板）：`feat(<soc>): add <board> board profile`（例：`feat(rk3326): add foo-handheld board profile`）
- 通道 1（单板修复）：`fix(<soc>,<board>): <简明描述>`（例：`fix(rk3326,rgb20s): correct ST7703 reset timing`）
- 通道 2（全新 SoC）：`feat(<soc>): add <SoC> support for <board>`（例：`feat(rk3562): add RK3562 support for NGP45HT`）

### 7.2 Commit 规范

- 提交保持原子、清晰，只包含目标单板或目标 SoC 的必要改动。
- 通道 2 如涉及 `launcher/` 改动，必须拆成与 `soc/` 独立的 commit。
- 禁止夹带无关格式改动、临时脚本或构建产物。

### 7.3 PR 正文必填项

必须完整填写 [`.github/pull_request_template.md`](.github/pull_request_template.md) 中的全部栏目，**不得删减必填项**：

1. **贡献通道与目标硬件** — 通道 1 / 通道 2、SoC 型号、具体机型、PCB/屏幕版本；通道 2 须附前置提案 Issue 链接。
2. **改动摘要与代码范围声明** — 简述改动、列出修改路径；如通道 2 修改了 `launcher/`，须说明为何无法在内核或设备树层解决。
3. **AI 协作声明** — 是否使用 AI、工具名称以及精确模型名称（须满足 Gemini 4 Neon+ / Claude Opus 5.5+ / GPT-6.3 Astra+，或明确填 `无 / None`）。
4. **本地构建与自动化测试** — 贴出实际执行的 Bazel 与 `doc_links.py` 命令及结果。
5. **真机硬件验收清单** — 逐项勾选并补充实测记录；硬件不存在的项目须注明 `N/A` 及原因。
6. **实机日志与证据** — 附上 `gizlet test all` 报告/摘要、`gizlet.log`、`uboot.log`（如适用）以及观察到的屏幕 ID / 实机说明。

> **执行原则：** 外部 PR 可能会处于 pending 状态且不会被直接合并。如果提交没有任何有用内容——包括缺少真机实测证据、未经说明越界修改白名单外文件、或直接提交未经验证的 AI 生成代码——将会被直接关闭。
