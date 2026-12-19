# Gizlet Launcher Custom Audio / 质子 OS 启动器自定义音乐与音效

Place your own audio files in this folder (`GIZLETDATA/shared/launcher/`) to customize the Gizlet OS Launcher's background music (BGM) and UI sound effects (SFX).

把自己的音频文件放到这个目录（`GIZLETDATA/shared/launcher/`）即可自定义质子 OS 启动器的背景音乐（BGM）与界面音效（SFX）。

> This `README.md` is created and updated automatically by Gizlet OS. Your other files in this folder are never modified or removed.
> 本 `README.md` 会在刷机或系统更新后自动创建并更新，目录中你的其他文件不会被修改或删除。

## Directory Layout / 目录结构

```text
shared/launcher/
  README.md          (managed by Gizlet OS / 系统自动维护)
  bgm.mp3            (optional single BGM: .mp3, .ogg, or .wav / 单曲背景音乐)
  bgm/               (optional playlist folder; plays in alphabetical order / 多曲循环目录)
    01-shop.mp3
    02-plaza.ogg
  sfx/               (optional UI sound overrides: .wav, .ogg, or .mp3 / 界面音效目录)
    move.wav
    confirm.wav
    back.wav
    open.wav
    close.wav
    on.wav
    off.wav
    edge.wav
    tab.wav
    volume.wav
    launch.wav
```

## Background Music (BGM) / 背景音乐

- **Single track / 单曲循环**: Put `bgm.mp3`, `bgm.ogg`, or `bgm.wav` directly in `shared/launcher/` (priority: `.mp3` > `.ogg` > `.wav`).
- **Playlist / 多曲轮播**: Put `.mp3`, `.ogg`, or `.wav` files in `shared/launcher/bgm/` (used when no root `bgm.*` file is present; played in alphabetical order, up to 64 tracks).
- **Limit / 限制**: Max 24 MB per file. Unreadable files are skipped; if none can play, the built-in BGM plays instead.

## UI Sound Effects (SFX) / 界面音效

Place matching files in `shared/launcher/sfx/` (or directly in `shared/launcher/`). Priority per cue: `.wav` > `.ogg` > `.mp3`.

| File / 文件名 | Trigger / 触发场景 |
| --- | --- |
| `move` | Move focus / 移动焦点 |
| `confirm` | Confirm (`A`) / 确认（A 键） |
| `back` | Go back (`B`) / 返回（B 键） |
| `open` | Open drawer or menu / 打开抽屉或菜单 |
| `close` | Close drawer or menu / 关闭抽屉或菜单 |
| `on` | Toggle on / 开关打开 |
| `off` | Toggle off / 开关关闭 |
| `edge` | Hit list edge / 到达列表边缘 |
| `tab` | Switch tab (`L1` / `R1`) / 切换标签页（L1 / R1） |
| `volume` | Volume feedback / 音量调节反馈 |
| `launch` | Launch app or game / 启动游戏或应用 |

- **Limits / 限制**: Max 1 MB and 3 seconds per file. `.wav` gives the lowest latency.
- **Formats / 支持格式**: `.wav`, `.ogg`, `.mp3` (case-insensitive; `.flac` and `.m4a` are not supported).
- **Reset / 恢复默认**: Delete any custom file and restart the launcher (or open and close an app) to restore the built-in sound.

Full guide / 完整教程: https://gizlet.io/blog/custom-launcher-audio
