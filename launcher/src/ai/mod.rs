//! The AI gateway built into Gizlet OS: apps reach chat, speech, voices and
//! transcription through one OpenAI-compatible API at
//! `http://127.0.0.1:8766/v1`, with no key of their own.
//!
//! The gateway forwards each request to the official Gizlet site
//! (`gizlet network site`) with the handheld's Gizlet session, and the site
//! completes it with the OpenRouter account that Gizlet account connected.
//! One account and one switch serve the whole handheld: every profile uses
//! them, and Settings → Gizlet Account changes them. Apps choose their own
//! models from `GET /v1/models`, whose `types` say what each one serves.
//!
//! The gateway is `gizlet ai serve`, run as the transient unit
//! `gizlet-ai.service`, which `gizlet service boot` and the Launcher start
//! with `systemd-run` when it is not running, so it updates with the
//! Launcher release. It reads the switch and the session on
//! every request, so signing in or turning AI on takes effect at once.
//!
//! | Path | Holds |
//! | --- | --- |
//! | `<prefix>/device/settings/ai.json` | Whether apps may use AI (`{"enabled": true}`), off by default |
//! | `<prefix>/device/store/session` | The Gizlet session it sends ([`crate::store`]) |

pub mod check;
pub mod gateway;

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The gateway's address, which is also the only `Host` it answers.
pub const HOST: &str = "127.0.0.1:8766";
/// What apps set as the OpenAI SDK's base URL.
pub const BASE_URL: &str = "http://127.0.0.1:8766/v1";
/// gizlet.io's test model: fixed answers on every endpoint, free, for any signed-in account.
pub const TEST_MODEL: &str = "gizlet/test";
/// The gateway's unit, which `gizlet service boot` writes and starts.
pub const UNIT: &str = "gizlet-ai.service";

/// Whether apps may use AI: one switch for the whole handheld.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiSettings {
    #[serde(default)]
    pub enabled: bool,
}

impl AiSettings {
    pub fn path(prefix: &Path) -> PathBuf {
        prefix.join("device/settings/ai.json")
    }

    /// The saved switch; off when there is none or it cannot be read.
    pub fn load(prefix: &Path) -> AiSettings {
        std::fs::read(Self::path(prefix)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
    }

    pub fn save(&self, prefix: &Path) -> std::io::Result<()> {
        crate::write_atomic(&Self::path(prefix), &serde_json::to_vec(self)?)
    }
}

/// `systemd-run`'s arguments that start the gateway as the transient unit
/// [`UNIT`], for the CLI at `cli` and the data root `prefix`. A transient
/// unit needs no `daemon-reload`, which would hold up the rest of the boot.
pub fn run_args(cli: &str, prefix: &str) -> Vec<String> {
    let mut args: Vec<String> = [
        "--quiet",
        "--collect",
        "--service-type=exec",
        "--description=Gizlet AI gateway",
        "--property=Restart=on-failure",
        "--property=RestartSec=2",
        "--property=TimeoutStopSec=15",
        "--property=SyslogIdentifier=gizlet-ai",
        "--expand-environment=no",
    ]
    .map(String::from)
    .to_vec();
    if cfg!(feature = "gizlet-os") {
        args.push("--property=After=gizlet-data.service".into());
        args.push("--property=Requires=gizlet-data.service".into());
    }
    args.push(format!("--unit={UNIT}"));
    args.push(format!("--setenv=GIZLET_PREFIX={prefix}"));
    if let Some(mirror) = crate::sites::env_override() {
        args.push(format!("--setenv={}={mirror}", crate::sites::MIRROR_ENV));
    }
    args.extend([cli.to_string(), "ai".into(), "serve".into()]);
    args
}

/// Starts the gateway unless it runs already: at boot from `gizlet service
/// boot`, and when the Launcher starts, so a Launcher an update just selected
/// starts the gateway it brings even if boot ran an older CLI.
pub fn ensure_running(prefix: &Path) -> Result<(), String> {
    use std::process::{Command, Stdio};
    if !Path::new("/run/systemd/system").is_dir() {
        return Err("the AI gateway runs under systemd, as on Gizlet OS".into());
    }
    let mut active_cmd = Command::new("systemctl");
    active_cmd.args(["is-active", "--quiet", UNIT]);
    let active = crate::process::isolate_child(&mut active_cmd).status().is_ok_and(|s| s.success());
    if active {
        return Ok(());
    }
    // A unit that failed for good is replaced.
    let mut reset_cmd = Command::new("systemctl");
    reset_cmd.args(["reset-failed", UNIT]).stderr(Stdio::null());
    let _ = crate::process::isolate_child(&mut reset_cmd).status();
    let cli = crate::services::cli_path()?;
    let cli = crate::services::unit_safe(&cli).ok_or_else(|| format!("{} cannot be passed to systemd", cli.display()))?;
    let prefix = crate::services::unit_safe(prefix).ok_or_else(|| format!("{} cannot be passed to systemd", prefix.display()))?;
    let mut run_cmd = Command::new("systemd-run");
    run_cmd.args(run_args(cli, prefix));
    let out = crate::process::isolate_child(&mut run_cmd).output().map_err(|e| format!("cannot run systemd-run: {e}"))?;
    let mut running_cmd = Command::new("systemctl");
    running_cmd.args(["is-active", "--quiet", UNIT]);
    let running = crate::process::isolate_child(&mut running_cmd).status().is_ok_and(|s| s.success());
    if out.status.success() || running {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// The language of the gateway's messages: the profile's language, falling back
/// to the device default language written by first-boot welcome when set to `Auto`.
pub fn message_language_in(prefix: &Path, profile: &Path) -> crate::settings::Language {
    let default = crate::settings::load_default_language(prefix);
    crate::settings::Settings::load(&crate::settings::settings_path(profile))
        .language
        .resolve_with_default(default)
}

/// The language of the gateway's messages under the active data prefix.
pub fn message_language(profile: &Path) -> crate::settings::Language {
    message_language_in(&crate::apps::prefix(), profile)
}

/// What an error the gateway returns says, in `lang`. `site` is the official
/// site's origin, `status` the site's answer where there was one.
pub fn message(code: &str, lang: crate::settings::Language, site: &str, status: u16) -> String {
    let zh = lang == crate::settings::Language::ZhCn;
    match code {
        "ai_disabled" if zh => "这台掌机没有允许 app 使用 AI。请在 设置 → Gizlet 账号 里打开“允许 app 使用 AI”。".into(),
        "ai_disabled" => "AI is off on this handheld. Turn on Allow Apps to Use AI in Settings → Gizlet Account.".into(),
        "account_required" if zh => "这台掌机没有登录 Gizlet 账号。请在 设置 → Gizlet 账号 里登录。".into(),
        "account_required" => "This handheld is not signed in to Gizlet. Sign in from Settings → Gizlet Account.".into(),
        "account_expired" if zh => "这台掌机的 Gizlet 登录已失效。请在 设置 → Gizlet 账号 里重新登录。".into(),
        "account_expired" => "This handheld's Gizlet sign-in has ended. Sign in again from Settings → Gizlet Account.".into(),
        "openrouter_unlinked" if zh => format!("在手机或电脑上打开 {site}/account，登录同一个账号，连接 OpenRouter。"),
        "openrouter_unlinked" => format!("On a phone or computer, open {site}/account, sign in to the same account and connect OpenRouter."),
        "insufficient_credits" if zh => "这个 Gizlet 账号连接的 OpenRouter 余额不足。".into(),
        "insufficient_credits" => "The OpenRouter account connected to this Gizlet account is out of credits.".into(),
        "rate_limited" if zh => "触发了 OpenRouter 的频率限制，请稍后再试。".into(),
        "rate_limited" => "OpenRouter's rate limit was reached. Try again in a moment.".into(),
        "offline" if zh => "连不上 Gizlet，请检查掌机的网络。".into(),
        "offline" => "Gizlet can't be reached. Check the handheld's network.".into(),
        "upstream_error" if zh => format!("Gizlet 没能完成这个请求（{status}）。"),
        "upstream_error" => format!("Gizlet could not complete the request ({status})."),
        "request_too_large" if zh => "请求太大：最大 1 MiB，转写的录音最大 26 MiB。".into(),
        "request_too_large" => "The request is too large: at most 1 MiB, or 26 MiB for a transcription's recording.".into(),
        "gateway_down" if zh => "AI 网关没有运行。重启掌机后再试。".into(),
        "gateway_down" => "The AI gateway isn't running. Restart the handheld and try again.".into(),
        "test_timeout" if zh => "测试超时了，请检查网络后再试。".into(),
        "test_timeout" => "The test timed out. Check the network and try again.".into(),
        "test_incomplete" if zh => "测试没有收到完整的对话或语音。".into(),
        "test_incomplete" => "The test did not get a whole reply or speech.".into(),
        "forbidden_host" => format!("The AI gateway answers only requests to {HOST}."),
        "forbidden_origin" => "The AI gateway answers apps on the handheld, not web pages.".into(),
        "method_not_allowed" => "This endpoint does not take that method.".into(),
        _ => "The AI gateway serves GET /v1/models, POST /v1/chat/completions, GET /v1/audio/voices, POST /v1/audio/speech and POST /v1/audio/transcriptions.".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_is_off_until_saved_on() {
        let dir = std::env::temp_dir().join(format!("gizlet-ai-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!AiSettings::load(&dir).enabled);
        AiSettings { enabled: true }.save(&dir).unwrap();
        assert!(AiSettings::load(&dir).enabled);
        std::fs::write(AiSettings::path(&dir), b"not json").unwrap();
        assert!(!AiSettings::load(&dir).enabled);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_unit_runs_the_cli_with_the_prefix() {
        let args = run_args("/usr/bin/gizlet", "/data");
        assert_eq!(args[args.len() - 3..], ["/usr/bin/gizlet", "ai", "serve"]);
        assert!(args.contains(&"--unit=gizlet-ai.service".to_string()));
        assert!(args.contains(&"--setenv=GIZLET_PREFIX=/data".to_string()));
        assert!(args.contains(&"--property=TimeoutStopSec=15".to_string()));
    }

    #[test]
    fn the_unlinked_hint_names_the_current_site() {
        use crate::settings::Language;
        assert_eq!(
            message("openrouter_unlinked", Language::ZhCn, "https://gizlet.cc", 403),
            "在手机或电脑上打开 https://gizlet.cc/account，登录同一个账号，连接 OpenRouter。"
        );
        assert!(message("openrouter_unlinked", Language::En, "https://gizlet.io", 403).contains("https://gizlet.io/account"));
        assert!(message("upstream_error", Language::En, "", 500).contains("(500)"));
    }

    #[test]
    fn message_language_inherits_device_default_for_new_profiles() {
        use crate::settings::{save_default_language, settings_path, Language, Settings};
        let prefix = std::env::temp_dir().join(format!("gizlet-ai-lang-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&prefix);
        let profile = prefix.join("profiles/new-profile");
        std::fs::create_dir_all(&profile).unwrap();

        save_default_language(&prefix, Language::ZhCn).unwrap();
        assert_eq!(message_language_in(&prefix, &profile), Language::ZhCn);

        // An explicit profile language overrides the device default.
        Settings { language: Language::En, ..Settings::default() }
            .save(&settings_path(&profile))
            .unwrap();
        assert_eq!(message_language_in(&prefix, &profile), Language::En);

        let _ = std::fs::remove_dir_all(&prefix);
    }
}
