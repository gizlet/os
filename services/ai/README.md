# Gizlet AI

Gizlet AI is a profile-scoped OpenAI gateway for R36S apps. Install the
`io.gizlet.ai` service package with `gizlet install PACKAGE.gzl` and run
`gizlet service start io.gizlet.ai`. Use `gizlet service enable io.gizlet.ai`
to start it at boot for the current profile.

## Settings on the handheld

On Gizlet OS 0.4.30 or newer, open **Services → Gizlet AI → Open settings**.
The package's settings program (`bin/gizlet-ai-settings`) takes the screen:

| Row | Does |
| --- | --- |
| **Pair a phone** | Opens the setup form below on the handheld's Wi-Fi address and shows its link as a QR code. The session ends when the form is saved, after five minutes, with **Stop pairing**, or when you leave the settings |
| **API key**, **Chat model**, **Speech model** | Shows the models and whether a key is set, and changes each on the on-screen keyboard |
| Status, Gateway | Whether the configuration is complete, and the address apps use |

The program is the same Rust and raylib program as Tailscale's settings
(`settings/`), with this service's title. It runs `gizlet-ai settings show`,
`set ID VALUE` and `press ID`, which read and write `openai.json` in the
profile's state folder ([settings.go](settings.go)). Gizlet OS 0.4.30 and newer
install only services that provide such a program; Gizlet AI 0.1.0 does not.

## Pair a phone over SSH

Run the following over SSH, replacing `DEVICE_IPV4` with the Wi-Fi address shown
in Settings on the handheld. The gateway listens on loopback. The pairing
command temporarily opens a separate LAN port for the setup form.

```sh
AI=/data/device/packages/services/io.gizlet.ai/bin/gizlet-ai
"$AI" pair DEVICE_IPV4
```

Scan the terminal QR with a phone on the same trusted Wi-Fi. The link opens a
temporary HTTPS form protected by a one-time secret. The handheld generates a
self-signed certificate for the session. Verify its fingerprint against the
SSH terminal if your browser shows certificate details. Some phone browsers
require confirming the certificate exception on the trusted Wi-Fi or using a
different browser that permits access to the form.

Enter the OpenAI API key and the chat and speech model IDs available to that
account. For example, use `gpt-4o-mini` and `gpt-4o-mini-tts`. The temporary
listener closes after a successful save or five minutes. The service reads the
new settings immediately. The profile keeps `openai.json` with mode `0600`.

## Call the gateway

Read the app-facing token using `"$AI" token` over SSH. Supply it as the API
key in the app's OpenAI SDK configuration. The SDK base URL is
`http://127.0.0.1:8766/v1`. Use only apps you trust with this token. The current
Gizlet OS app runner shares system privileges with apps, so the token
authenticates HTTP requests and doesn't isolate a malicious local app.

| Endpoint | Model | Response |
| --- | --- | --- |
| `GET /v1/models` | | Configured aliases |
| `POST /v1/chat/completions` | `gizlet/chat` | JSON or SSE |
| `POST /v1/audio/speech` | `gizlet/speech` | Audio bytes in the requested format |

The calling app supplies the conversation history on each request and chooses an
OpenAI voice for speech. The gateway forwards requests to `api.openai.com` and
keeps configuration and the local token in the current profile.

## Build and validate

From `services/ai`, build with Go 1.25 or later, Python 3.10 or later, Rust
with the `aarch64-unknown-linux-gnu` target (`rustup target add
aarch64-unknown-linux-gnu`) and zig, which links the settings program against
glibc 2.36 ([settings/zig-cc](settings/zig-cc)).

```sh
go test -race ./...
(cd settings && cargo test --locked)
python3 package.py dist
```

The package contains a static ARM64 Linux gateway, the settings program, which
loads Gizlet runtime 1's raylib when it starts, the fonts it draws with (the
Launcher's, from the rayui release its Cargo.lock names), and the licenses of
everything it links. It can be installed without
reflashing a card. To try the settings program on a desktop, see
[gizlet/tailscale's README](https://github.com/gizlet/tailscale#the-settings-page):
the same `GIZLET_RAYLIB` and `TAILSCALE_SETTINGS_SCRIPT` apply. Use `sdk-smoke.mjs` with the official JavaScript `openai`
SDK to verify the model list, chat streaming and WAV output. Run it on the
handheld with Bun, or on a computer with Node over an SSH loopback port forward.
Install the SDK alongside the script and set `GIZLET_AI_TOKEN` to the local
token before running it.

```sh
bun sdk-smoke.mjs /tmp/gizlet-ai.wav
aplay /tmp/gizlet-ai.wav
```

Play the WAV on the R36S and listen for the spoken message. Reboot the handheld
with the service enabled and repeat the SDK check with the same token and
configuration.
