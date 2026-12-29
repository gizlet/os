<!--
Please read the Contribution Guide before opening a PR:
- Gizlet Org Policy: https://github.com/gizlet/.github/blob/main/CONTRIBUTING.md (中文: https://github.com/gizlet/.github/blob/main/CONTRIBUTING.zh-CN.md)
- Gizlet OS Guide (English): https://github.com/gizlet/os/blob/main/CONTRIBUTING.md
- Gizlet OS 贡献指南 (简体中文): https://github.com/gizlet/os/blob/main/CONTRIBUTING.zh-CN.md

IMPORTANT / 重要说明:
- Because Gizlet uses local / self-hosted CI runners, external PRs may stay pending and are NOT merged directly.
- We screen and re-review incoming PRs with our internal AI workflow: useful changes are fixed and re-opened as an internal PR through our full CI & code review pipeline with `Co-authored-by` credit to you. PRs that contain nothing useful (or lack verifiable hardware evidence) will be closed directly.
- 由于 Gizlet 使用本地 / 自建 Runner 运行 CI 与审查，外部 PR 可能会处于 pending 状态且不会被直接合并。我们会用内部 AI 筛选并重审收到的 PR：有用的改动会在内部修复后以内部 PR 走完完整 CI 与代码审查流程，并保留你的 `Co-authored-by` 署名；没有任何有用内容（或缺少真机证据）的 PR 将直接关闭。
-->

## 1. Contribution Track & Target Hardware / 贡献通道与目标硬件

- **Track / 贡献通道** *(check one / 单选)*:
  - [ ] **Track 1** — Existing SoC board profile addition or hardware fix / 已有 SoC 单板新增或硬件修复
  - [ ] **Track 2** — New SoC family bring-up (requires an approved proposal Issue) / 全新 SoC 家族适配（须关联前置提案 Issue）
  - [ ] **Other** — Pre-approved by maintainers in an Issue / 已在 Issue 中获维护者提前批准的其他改动
- **SoC family / SoC 家族:** *(e.g. `rockchip/rk3326`, `rockchip/rk3566`, `allwinner/h700`, `allwinner/a133`, or new SoC)*
- **Board model & revision / 机型与硬件版本:** *(e.g. PCB silkscreen, RAM size, panel revision)*
- **Related Issue / 关联 Issue:** *(`#<number>` — required for Track 2 and Other)*

---

## 2. Summary & Code Scope / 改动摘要与代码范围

<!-- Concisely describe what changed and confirm every modified path stays within your track's allowlist. -->

- **What changed / 改动内容:**
  -
- **Touched paths / 涉及路径:**
  -
- **Launcher changes / 是否涉及 `launcher/` 改动** *(Track 1 must be No / 通道 1 必须为否)*:
  - [ ] No `launcher/` files modified / 未修改 `launcher/`
  - [ ] Yes (Track 2 only) — separated into dedicated commit(s), uses DT/sysfs/capability probing only (zero board-name hardcoding), and adds Rust unit tests. **Why kernel/DT cannot solve this / 为何无法在内核或设备树层解决:**

---

## 3. AI Assistance Disclosure / AI 协作声明 *(Required / 必填)*

<!--
Frontier model minimum for AI-assisted PRs:
- Google Gemini: Gemini 4 Neon or newer
- Anthropic Claude: Claude Opus 5.5 or newer
- OpenAI: GPT-6.3 Astra or newer
-->

- [ ] No AI coding tools were used / 未使用 AI 辅助编写
- [ ] AI coding tools were used / 使用了 AI 辅助编写
  - **Tool(s) / 工具:** *(e.g. Claude Code, Codex, Antigravity)*
  - **Exact model(s) / 精确模型名称:** *(e.g. `Gemini 4 Neon`, `Claude Opus 5.5`, `GPT-6.3 Astra`)*
  - [ ] I confirm the model(s) above meet the minimum requirement (`Gemini 4 Neon+` / `Claude Opus 5.5+` / `GPT-6.3 Astra+`) and I have personally reviewed and verified every change on real hardware. / 确认所用模型符合最低门槛，且本人已逐行审阅并完成真机验证。

---

## 4. Local Build & Automated Verification / 本地构建与自动化测试

<!-- List the exact commands you ran locally and their outcomes. -->

- [ ] `python3 -I devops/scripts/doc_links.py devops/scripts/doc_links.py` passed
- [ ] Target SoC image build (`bazel build --config=<soc> ...`) passed with zero `dtc` warnings
- [ ] Target SoC tests (`image_test` incl. board `verify.py`, `rootfs_test`, `boot_test`) passed
- [ ] If `launcher/` was touched: `bazel test --config=rk3326 //launcher:cargo_test` and `//targets/sd_image/soc/rockchip/rk3326:release_tests` passed

```text
Paste exact commands run and pass summary here / 在此贴出实际执行的命令与结果摘要
```

---

## 5. Real-Hardware Verification Checklist / 真机实测验收清单

<!-- Tested on physical hardware using a spare microSD card. Note "N/A" with reason if hardware is absent. -->

- [ ] **Boot & Display / 开机与显示:** Cold boot to splash + Launcher, correct resolution/orientation, no striping/tearing, backlight works *(observed panel ID: `...`)*
- [ ] **Controls & Rumble / 按键、摇杆与震动:** All buttons, D-pad, sticks, FN (or hold-Select), volume keys, power key, rumble verified in Button Test
- [ ] **Audio / 音频:** Clean speaker output, clean 3.5 mm headphone output, automatic jack plug/unplug switching
- [ ] **Battery & Charging / 电池与充电:** Accurate percentage/voltage, charging state & current direction, clean power-off and reboot
- [ ] **Sleep & Wake / 休眠与唤醒:** Deep sleep / s2idle enters and resumes cleanly (display, controls, audio, Wi-Fi intact; no spurious wake key)
- [ ] **Wi-Fi & Bluetooth / 无线与蓝牙:** Onboard or USB Wi-Fi connects cleanly; Bluetooth works *(or `N/A`)*
- [ ] **USB OTG / USB 接口:** Switchable port boots safely at 0 V (`disabled`); `host` and `device` (USB Computer) modes verified
- [ ] **Storage / 存储:** TF1 4-partition layout (`/media/tf1`), TF2 mount & safe eject (`/media/tf2`), internal eMMC strictly read-only (`/media/emmc/`, or `N/A`)
- [ ] **System Health / 系统健康:** `systemctl --failed` reports `0 loaded units listed`
- [ ] **On-Device Compatibility Suite / 内置兼容性测试:** `gizlet test all` completed on hardware
- [ ] **Regression (if shared SoC or `launcher/` touched) / 回归测试:** Tested on existing supported board(s) *(list models or `N/A`)*

---

## 6. Attached Logs & Evidence / 实机日志与证据

<!-- Attach or paste redacted excerpts of `gizlet test all` output, `gizlet.log`, and `uboot.log` (when applicable). -->

<details>
<summary><code>gizlet test all</code> summary / 兼容性测试报告摘要</summary>

```text
Paste redacted gizlet test all summary here
```

</details>

<details>
<summary><code>gizlet.log</code> / <code>uboot.log</code> excerpts / 启动日志摘录</summary>

```text
Paste key boot log lines (Machine model, panel ID, storage/USB/Wi-Fi bring-up, uboot.log v2) here
```

</details>

---

## 7. Pre-Submission Checklist / 提交前硬性核对

- [ ] PR title follows Conventional Commits with SoC/board scope (e.g. `feat(rk3326): add <board> board profile`)
- [ ] Diff is strictly limited to the target board/SoC allowlist in `CONTRIBUTING.md` (no `.github/`, `release.py`, or unrelated edits)
- [ ] Built on mainline Linux `7.1.2` + open-source GPU stack (no vendor BSP kernels or proprietary blobs)
- [ ] Internal eMMC is never modified (`ro,noload` only); switchable OTG VBUS defaults to 0 V at boot
- [ ] New board on an existing SoC defaults to `detect = None` (manual selection) and does not alter existing boards' detection
