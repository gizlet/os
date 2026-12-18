#!/bin/sh
set -eu
cd "$(dirname "$0")"
work=$PWD/ota
mkdir -p "$work/bin"
base=/usr/lib/gizlet/launcher
printf 'launcher namespaces="gizlet-launcher" %s\n' "$(cat test-key.pub)" > "$work/allowed_signers"
mount --bind "$work/allowed_signers" "$base/allowed_signers"
printf '%s\n' 'cn: mirror.test' > /data/device/settings/mirrors.txt
printf '%s\n' '{"region":"cn"}' > /data/device/settings/site.json
cat > "$work/bin/curl" <<'EOF'
#!/bin/sh
for arg do
    case "$arg" in
        https://myip.ipip.net/json)
            printf '%s\n' '{"ret":"ok","data":{"ip":"192.0.2.1","location":["中国","北京"]}}'
            exit
            ;;
        https://api.myip.la/*)
            exit 22
            ;;
        https://doh.pub/dns-query*)
            printf '%s\n' '{"Status":0,"Answer":[{"type":16,"name":"sites.gizlet.io.","data":"\"cn: mirror.test\""}]}'
            exit
            ;;
    esac
done
exec /usr/bin/curl -q --connect-to mirror.test:443:127.0.0.1:8444 --noproxy '*' "$@"
EOF
chmod 755 "$work/bin/curl"
cd "$work"
openssl req -x509 -newkey ed25519 -nodes -days 1 -subj /CN=mirror.test \
    -addext subjectAltName=DNS:mirror.test -keyout tls.key -out tls.crt
cp ../pack.sh pack.sh
# 2.0.1 fails to start. The dev releases, on the dev channel only, keep 2.0.0's
# runtime, so a device running 2.0.0 stages them without downloading it again.
for version in 2.0.0 2.0.1 2.0.2-dev.5 2.0.2-dev.6; do
    dir=$work/assets/releases/v$version
    mkdir -p "$dir/runtime" "$dir/launcher"
    runtime=$dir/runtime/gizlet-runtime-1.sqfs
    bundle=$dir/launcher/gizlet-launcher-$version.gizlet
    channel=
    case $version in
        *-dev.*)
            ln "$work/assets/releases/v2.0.0/runtime/gizlet-runtime-1.sqfs" "$runtime"
            channel='"channel":"dev",'
            ;;
        *)
            cp /data/device/runtime/1.sqfs "$runtime"
            printf '%s\n' "$version" >> "$runtime"
            ;;
    esac
    # Started with options, as the resident system UI service starts the
    # selected release (launcher-release start --system-ui), a release only
    # idles: neither confirming nor failing a trial the session is running.
    if [ "$version" != 2.0.1 ]; then
        cat > start.sh <<'EOF'
#!/bin/sh
[ $# -eq 0 ] || exec sleep infinity
if [ -L /run/gizlet-ota-trial ]; then
    /usr/lib/gizlet/gizlet-ota-boot confirm || exit
fi
echo ota-confirmed
EOF
    else
        printf '#!/bin/sh\n[ $# -eq 0 ] || exec sleep infinity\necho ota-launch-failed\nexit 1\n' > start.sh
    fi
    sh pack.sh "$version" ../test-key "$base/bin/gizlet-launcher" "$base/bin/cli" "$bundle"
    runtime_sha=$(sha256sum "$runtime")
    bundle_sha=$(sha256sum "$bundle")
    cat > "$dir/manifest.json" <<EOF
{"schema_version":1,"tag":"v$version",$channel"ota":{"protocol":3,"arch":"aarch64","runtime_abi":1,
"runtime":{"path":"runtime/gizlet-runtime-1.sqfs","bytes":$(stat -c %s "$runtime"),"sha256":"${runtime_sha%% *}"},
"launcher":{"path":"launcher/gizlet-launcher-$version.gizlet","bytes":$(stat -c %s "$bundle"),"sha256":"${bundle_sha%% *}"}}}
EOF
    ssh-keygen -Y sign -f ../test-key -n gizlet-launcher "$dir/manifest.json"
done
# A future incompatible protocol (protocol=4) signed manifest used to verify
# NeedsReflash gating without staging any update.
dir=$work/assets/releases/v3.0.0
mkdir -p "$dir"
cat > "$dir/manifest.json" <<'EOF'
{"schema_version":1,"tag":"v3.0.0","ota":{"protocol":4,"arch":"aarch64","runtime_abi":1}}
EOF
ssh-keygen -Y sign -f ../test-key -n gizlet-launcher "$dir/manifest.json"
cat > serve.js <<'EOF'
const server = Bun.serve({
  port: 8444,
  hostname: "127.0.0.1",
  idleTimeout: 0,
  tls: { key: Bun.file("tls.key"), cert: Bun.file("tls.crt") },
  async fetch(request) {
    const path = new URL(request.url).pathname;
    if (path === "/") return new Response("ready");
    if (path === "/api/v1/os/releases/latest") {
      // The dev channel: the highest of the stable and dev releases, as gizlet.io answers.
      const channel = new URL(request.url).searchParams.get("channel");
      const tag = (await Bun.file(channel === "dev" ? "latest-dev" : "latest").text()).trim();
      const manifest_url = `https://gizlet.io/assets/releases/${tag}/manifest.json`;
      return Response.json({ tag, manifest_url, signature_url: `${manifest_url}.sig` });
    }
    const fault = (await Bun.file("fault").text()).trim();
    if (fault === "signature" && path.endsWith("manifest.json.sig")) return new Response("invalid");
    if (fault === "unavailable-once" && path.endsWith(".sqfs")) {
      await Bun.write("fault", "");
      console.log("Refused first Runtime transfer");
      return new Response(null, { status: 503 });
    }
    if (fault === "interrupt" && path.endsWith(".sqfs")) {
      return new Response(new ReadableStream({
        start(controller) {
          controller.enqueue(new Uint8Array(4096));
          setTimeout(() => controller.error(new Error("interrupted")), 50);
        },
      }), { headers: { "content-length": "65536" } });
    }
    if (fault === "checksum" && path.endsWith(".sqfs")) return new Response("corrupt");
    const file = Bun.file(`.${path}`);
    if (!await file.exists()) return new Response(null, { status: 404 });
    if (path.endsWith(".sqfs")) console.log(`Served Runtime ${path}`);
    if (fault === "hold" && path.endsWith(".sqfs")) {
      const reader = file.stream().getReader();
      let first = true;
      let cancelled = false;
      return new Response(new ReadableStream({
        async pull(controller) {
          if (!first) {
            while (!cancelled && (await Bun.file("fault").text()).trim() === "hold") await Bun.sleep(50);
          }
          first = false;
          if (cancelled) return;
          const { done, value } = await reader.read();
          if (cancelled) return;
          if (done) controller.close();
          else controller.enqueue(value);
        },
        cancel() {
          cancelled = true;
          return reader.cancel();
        },
      }), { headers: { "content-length": String(file.size) } });
    }
    return new Response(file.stream(), { headers: { "content-length": String(file.size) } });
  },
});
console.log(server.url.href);
EOF
printf 'v2.0.0\n' > latest
printf 'v2.0.0\n' > latest-dev
: > fault
