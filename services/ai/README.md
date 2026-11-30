# Gizlet AI

Gizlet AI is a profile-scoped OpenAI gateway for R36S apps. Install the
`io.gizlet.ai` service package with `gizlet install PACKAGE.gzl` and run
`gizlet service start io.gizlet.ai`. Use `gizlet service enable io.gizlet.ai`
to start it at boot for the current profile.

## Pair a phone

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

From `services/ai`, build with Go 1.25 or later and Python 3.10 or later.

```sh
go test -race ./...
python3 package.py dist
```

The package contains a static ARM64 Linux binary and can be installed without
reflashing a card. Use `sdk-smoke.mjs` with the official JavaScript `openai`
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
