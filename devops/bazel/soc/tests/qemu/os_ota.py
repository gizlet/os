"""The OS OTA suite: whole-system A/B updates."""

import hashlib
import io
from pathlib import Path
import shutil
import struct
import subprocess
import tarfile

import card

from .guest import (
    CARD_EXPANSION_TIMEOUT_SECONDS,
    OTA_INSTALL_SECONDS,
    PROMPT,
    boot,
    expect_lines,
    mount_test_tools,
    send,
)
from .card_files import check_4part_host_fs, edit_data


def build_os_ota_fixture_image(image, kernel_name, work):
    """Builds a read-only SquashFS disk image holding OS-base OTA artifacts for QEMU tests:
    Image, boot.scr, dtbs.tar, and three distinct rootfs.sqfs builds (slot b, slot a, failing trial)."""
    parts, _ = card.partitions(image)
    boot_ref = f"{image}@@{parts['boot'][1]}"
    assets = work / "os-ota-assets-tree"
    shutil.rmtree(assets, ignore_errors=True)
    assets.mkdir(parents=True)

    subprocess.run(["mcopy", "-i", boot_ref, "::" + kernel_name, assets / "Image"], check=True)
    subprocess.run(["mcopy", "-i", boot_ref, "::boot.scr", assets / "boot.scr"], check=True)
    dtbs_stage = work / "os-ota-dtbs-stage"
    shutil.rmtree(dtbs_stage, ignore_errors=True)
    (dtbs_stage / "dtbs").mkdir(parents=True)
    subprocess.run(["mcopy", "-i", boot_ref, "::features", dtbs_stage / "features"], check=True)
    subprocess.run(["mcopy", "-i", boot_ref, "::dtbs/boards.json", dtbs_stage / "dtbs/boards.json"], check=True)
    dtb_entries = subprocess.run(
        ["mdir", "-b", "-i", boot_ref, "::dtbs"],
        check=True, capture_output=True, text=True,
    ).stdout.splitlines()
    for entry in dtb_entries:
        name = Path(entry.strip().removeprefix("::/").removeprefix("::")).name
        if name.endswith(".dtb"):
            subprocess.run(["mcopy", "-i", boot_ref, f"::dtbs/{name}", dtbs_stage / "dtbs" / name], check=True)
    with tarfile.open(assets / "dtbs.tar", "w", format=tarfile.USTAR_FORMAT) as tf:
        for rel in sorted(p.relative_to(dtbs_stage) for p in dtbs_stage.rglob("*") if p.is_file()):
            info = tarfile.TarInfo(rel.as_posix())
            data = (dtbs_stage / rel).read_bytes()
            info.size = len(data)
            info.mode = 0o644
            info.uid = 0
            info.gid = 0
            info.mtime = 1704067200
            tf.addfile(info, io.BytesIO(data))
    shutil.rmtree(dtbs_stage)

    # Extract factory rootfs.sqfs (trimmed to exact SquashFS bytes_used) and build 3 variants.
    _, root_off, root_sz = parts["root"]
    orig_sqfs = work / "factory-rootfs.sqfs"
    with open(image, "rb") as src:
        src.seek(root_off)
        header = src.read(96)
        assert header[:4] == b"hsqs", "expected SquashFS root partition"
        bytes_used = struct.unpack_from("<Q", header, 40)[0]
        assert 0 < bytes_used <= root_sz
        src.seek(root_off)
        with open(orig_sqfs, "wb") as dst:
            remaining = bytes_used
            while remaining > 0:
                chunk = src.read(min(1 << 22, remaining))
                if not chunk:
                    break
                dst.write(chunk)
                remaining -= len(chunk)

    tree = work / "os-ota-rootfs-tree"
    shutil.rmtree(tree, ignore_errors=True)
    subprocess.run(["unsquashfs", "-no-progress", "-d", tree, orig_sqfs], check=True, stdout=subprocess.DEVNULL)
    orig_sqfs.unlink()
    for out_name, base_id, marker in (
        ("rootfs-b.sqfs", "b1-22222222", "slot-b-v2.1.0"),
        ("rootfs-a.sqfs", "b1-33333333", "slot-a-v2.2.0"),
        ("rootfs-fail.sqfs", "b1-44444444", "slot-b-v2.3.0-fail"),
    ):
        (tree / "usr/lib/gizlet/os-base-id").write_text(base_id + "\n")
        (tree / "usr/lib/gizlet/os-ota-marker").write_text(marker + "\n")
        subprocess.run(
            ["mksquashfs", tree, assets / out_name, "-noappend", "-comp", "zstd",
             "-Xcompression-level", "1", "-no-progress", "-quiet"],
            check=True,
        )
    shutil.rmtree(tree)

    bundle_img = work / "os-ota-assets.sqfs"
    subprocess.run(
        ["mksquashfs", assets, bundle_img, "-noappend", "-all-root", "-noI", "-noD", "-noF", "-noX", "-no-progress", "-quiet"],
        check=True,
    )
    shutil.rmtree(assets)
    return bundle_img


def p1_root_files(disk, boot_offset):
    out = subprocess.run(
        ["mdir", "-b", "-i", f"{disk}@@{boot_offset}", "::"],
        check=True, capture_output=True, text=True,
    ).stdout
    return {Path(line.strip().removeprefix("::/").removeprefix("::")).name.lower() for line in out.splitlines() if line.strip()}


def p1_att_bytes(disk, boot_offset):
    """Returns raw bytes of ::ota_att.flg on p1, or None if absent."""
    res = subprocess.run(["mtype", "-i", f"{disk}@@{boot_offset}", "::ota_att.flg"], capture_output=True)
    return res.stdout if res.returncode == 0 else None


def sim_uboot_boot_ab(disk, boot_offset, work, tag):
    """Mirrors boot.cmd.in A/B selection on p1 (overwriting pre-allocated 1-byte
    ota_att.flg in place before entering a trial) and extracts the chosen kernel Image for QEMU."""
    files = p1_root_files(disk, boot_offset)
    boot_ref = f"{disk}@@{boot_offset}"
    slot = "b" if "ota_curb.flg" in files else ("a" if "ota_cura.flg" in files else "factory")
    trial = 0
    att_bytes = p1_att_bytes(disk, boot_offset)
    if "ota_tryb.flg" in files:
        if att_bytes == b"0":
            att = work / "ota_att.flg"
            att.write_text("slot=b\n")
            subprocess.run(["mcopy", "-o", "-i", boot_ref, att, "::ota_att.flg"], check=True)
            slot = "b"
            trial = 1
    elif "ota_trya.flg" in files:
        if att_bytes == b"0":
            att = work / "ota_att.flg"
            att.write_text("slot=a\n")
            subprocess.run(["mcopy", "-o", "-i", boot_ref, att, "::ota_att.flg"], check=True)
            slot = "a"
            trial = 1

    img_path = "::slot_b/Image" if slot == "b" else "::Image"
    boot_kernel = work / f"boot-kernel-{tag}"
    subprocess.run(["mcopy", "-o", "-i", boot_ref, img_path, boot_kernel], check=True)
    cmdline = f"gizlet.os_slot={slot} gizlet.os_trial={trial}"
    if "gizlet-migrate-v2.req" in files:
        cmdline += " gizlet.os_mig=1"
    return boot_kernel, slot, trial, cmdline


def check_p1_fat_clean(disk, boot_offset, boot_size, work):
    """Extracts the FAT16 boot partition slice and verifies fsck.fat -n reports zero errors."""
    vfat = work / "check-boot.vfat"
    with open(disk, "rb") as src:
        src.seek(boot_offset)
        vfat.write_bytes(src.read(boot_size))
    subprocess.run(["fsck.fat", "-n", vfat], check=True)
    vfat.unlink()


def check_p3_ext4_clean(disk):
    """Asserts partition 3 ext4 superblock has EXT2_VALID_FS (cleanly unmounted) and no EXT2_ERROR_FS."""
    parts, _ = card.partitions(disk)
    _, p3_off, _ = parts["data"]
    with open(disk, "rb") as f:
        f.seek(p3_off + 1024)
        sb = f.read(128)
    magic, state = struct.unpack_from("<HH", sb, 56)
    assert magic == 0xEF53, f"unexpected ext4 magic {magic:#x}"
    assert (state & 3) == 1, f"p3 ext4 was not cleanly unmounted (s_state={state:#x})"


def start_os_ota_server(console, pack_release, latest_tag):
    """Mounts the read-only OS-base fixture disk on /dev/vdb and serves signed OS-base releases
    v2.1.0 (slot b), v2.1.1 (Launcher-only same os-base-id), v2.2.0 (slot a), and v2.3.0 (failing)."""
    mount_test_tools(console)
    console.command(
        "if ! mountpoint -q /tmp/os-ota-assets; then "
        "dev=''; for d in /sys/block/vd*; do "
        "[ \"$(cat \"$d/serial\" 2>/dev/null)\" = os-ota-assets ] && dev=/dev/${d##*/} && break; "
        "done; test -b \"$dev\" && mkdir -p /tmp/os-ota-assets && mount -t squashfs -o ro \"$dev\" /tmp/os-ota-assets; fi"
    )
    srv = "/tmp/os-ota-srv"
    console.command(f"rm -rf {srv} && mkdir -p {srv}/bin && cd {srv} && ssh-keygen -qt ed25519 -N '' -f test-key")
    send(console, pack_release.read_bytes(), f"{srv}/pack.sh")
    setup_script = """#!/bin/sh
set -eu
srv=/tmp/os-ota-srv
assets=/tmp/os-ota-assets
base=/usr/lib/gizlet/launcher
cd "$srv"
printf 'launcher namespaces="gizlet-launcher" %s\\n' "$(cat test-key.pub)" > allowed_signers
mountpoint -q "$base/allowed_signers" 2>/dev/null && umount "$base/allowed_signers" || :
mount --bind "$srv/allowed_signers" "$base/allowed_signers"
printf '%s\\n' 'cn: mirror.test' > /data/device/settings/mirrors.txt
printf '%s\\n' '{"region":"cn"}' > /data/device/settings/site.json
cat > "$srv/bin/curl" <<'CURL'
#!/bin/sh
for arg do
    case "$arg" in
        https://223.5.5.5/resolve*|https://1.1.1.1/dns-query*)
            printf '%s\\n' '{"Status":0,"Answer":[{"type":16,"name":"sites.gizlet.io.","data":"\\"cn: mirror.test\\""}]}'
            exit
            ;;
    esac
done
exec /usr/bin/curl -q --connect-to mirror.test:443:127.0.0.1:8444 --noproxy '*' "$@"
CURL
chmod 755 "$srv/bin/curl"
openssl req -x509 -newkey ed25519 -nodes -days 1 -subj /CN=mirror.test \
    -addext subjectAltName=DNS:mirror.test -keyout tls.key -out tls.crt 2>/dev/null

img_sha=$(sha256sum "$assets/Image" | cut -d' ' -f1)
img_sz=$(stat -c %s "$assets/Image")
scr_sha=$(sha256sum "$assets/boot.scr" | cut -d' ' -f1)
scr_sz=$(stat -c %s "$assets/boot.scr")
dtb_sha=$(sha256sum "$assets/dtbs.tar" | cut -d' ' -f1)
dtb_sz=$(stat -c %s "$assets/dtbs.tar")
rt_src=/data/device/runtime/1.sqfs
rt_sha=$(sha256sum "$rt_src" | cut -d' ' -f1)
rt_sz=$(stat -c %s "$rt_src")

pack_ver() {
    ver=$1 base_id=$2 rootfs_file=$3 fail=$4
    dir="$srv/assets/releases/v$ver"
    mkdir -p "$dir/runtime" "$dir/launcher" "$dir/soc/rockchip/rk3326/ota"
    ln -sf "$rt_src" "$dir/runtime/gizlet-runtime-1.sqfs"
    ln -sf "$assets/Image" "$dir/soc/rockchip/rk3326/ota/Image"
    ln -sf "$assets/boot.scr" "$dir/soc/rockchip/rk3326/ota/boot.scr"
    ln -sf "$assets/dtbs.tar" "$dir/soc/rockchip/rk3326/ota/dtbs.tar"
    ln -sf "$assets/$rootfs_file" "$dir/soc/rockchip/rk3326/ota/rootfs.sqfs"
    if [ "$fail" = yes ]; then
        printf '#!/bin/sh\\n[ $# -eq 0 ] || exec sleep infinity\\necho ota-launch-failed\\nexit 1\\n' > start.sh
    else
        cat > start.sh <<'START'
#!/bin/sh
[ $# -eq 0 ] || exec sleep infinity
if [ -L /run/gizlet-ota-trial ]; then
    /usr/lib/gizlet/gizlet-ota-boot confirm || exit
fi
echo ota-confirmed
START
    fi
    bundle="$dir/launcher/gizlet-launcher-$ver.gizlet"
    sh pack.sh "$ver" test-key "$base/bin/gizlet-launcher" "$base/bin/cli" "$bundle"
    b_sha=$(sha256sum "$bundle" | cut -d' ' -f1)
    b_sz=$(stat -c %s "$bundle")
    r_sha=$(sha256sum "$assets/$rootfs_file" | cut -d' ' -f1)
    r_sz=$(stat -c %s "$assets/$rootfs_file")
    cat > "$dir/manifest.json" <<MANIFEST
{"schema_version":1,"tag":"v$ver","ota":{"protocol":3,"arch":"aarch64","runtime_abi":1,
"runtime":{"path":"runtime/gizlet-runtime-1.sqfs","bytes":$rt_sz,"sha256":"$rt_sha"},
"launcher":{"path":"launcher/gizlet-launcher-$ver.gizlet","bytes":$b_sz,"sha256":"$b_sha"},
"os_base":{"format":1,"socs":{"rockchip/rk3326":{
  "os_base_id":"$base_id",
  "kernel":{"path":"soc/rockchip/rk3326/ota/Image","bytes":$img_sz,"sha256":"$img_sha"},
  "boot_script":{"path":"soc/rockchip/rk3326/ota/boot.scr","bytes":$scr_sz,"sha256":"$scr_sha"},
  "dtbs":{"path":"soc/rockchip/rk3326/ota/dtbs.tar","bytes":$dtb_sz,"sha256":"$dtb_sha"},
  "rootfs":{"path":"soc/rockchip/rk3326/ota/rootfs.sqfs","bytes":$r_sz,"sha256":"$r_sha"},
  "models":["linux,dummy-virt"]
}}}}}
MANIFEST
    ssh-keygen -Y sign -f test-key -n gizlet-launcher "$dir/manifest.json"
}

case "${1:-}" in
    v2.1.0) pack_ver 2.1.0 b1-22222222 rootfs-b.sqfs no ;;
    v2.1.1) pack_ver 2.1.1 b1-22222222 rootfs-b.sqfs no ;;
    v2.2.0) pack_ver 2.2.0 b1-33333333 rootfs-a.sqfs no ;;
    v2.3.0) pack_ver 2.3.0 b1-44444444 rootfs-fail.sqfs yes ;;
    *) printf 'unexpected os-ota tag: %s\\n' "${1:-}" >&2; exit 1 ;;
esac

cat > serve.js <<'JS'
const server = Bun.serve({
  port: 8444,
  hostname: "127.0.0.1",
  idleTimeout: 0,
  tls: { key: Bun.file("tls.key"), cert: Bun.file("tls.crt") },
  async fetch(request) {
    const path = new URL(request.url).pathname;
    if (path === "/api/v1/os/releases/latest") {
      const tag = (await Bun.file("latest").text()).trim();
      const manifest_url = `https://gizlet.io/assets/releases/${tag}/manifest.json`;
      return Response.json({ tag, manifest_url, signature_url: `${manifest_url}.sig` });
    }
    const file = Bun.file(`.${path}`);
    if (!await file.exists()) return new Response(null, { status: 404 });
    return new Response(file.stream(), { headers: { "content-length": String(file.size) } });
  },
});
console.log(server.url.href);
JS
"""
    send(console, setup_script.encode(), f"{srv}/setup.sh")
    console.enter(f"sh {srv}/setup.sh {latest_tag} && echo os-ota-srv-ready")
    console.expect(b"\r\nos-ota-srv-ready\r\n", timeout=OTA_INSTALL_SECONDS)
    console.expect(PROMPT)
    console.command(f"cd {srv} && echo {latest_tag} > latest && (bun serve.js </dev/null >/tmp/os-ota-srv.log 2>&1 &)")
    console.command("export CURL_CA_BUNDLE=$PWD/tls.crt PATH=$PWD/bin:$PATH")
    console.enter("timeout 300 sh -c 'until curl -qfsS --max-time 5 -o /dev/null "
                  "https://mirror.test/api/v1/os/releases/latest; do sleep 1; done' "
                  "&& echo os-ota-https-ready || cat /tmp/os-ota-srv.log")
    out = console.expect(PROMPT, timeout=330)
    assert b"\r\nos-ota-https-ready\r\n" in out, out.decode(errors="replace")


def os_base_ota_scenarios(image, kernel_name, flash, flash_card, pack_release, work):
    """End-to-end A/B whole-system OTA including legacy 3-partition -> 4-partition migration:
    1. Legacy 3-partition card: factory (p2) -> slot b (p3) full OS-base + Launcher OTA
    2. Launcher-only release skips OS-base + schedule 3->4 migration while on A/B slot b
    3. Pending gizlet-migrate-v2.req boots slot b via ramroot (gizlet.os_mig=1), shrinks p3,
       creates p4 GIZLETDATA exFAT, finishes Stage 5, and stages slot a on the 4-partition card
    4. slot b -> slot a second full OS-base OTA round-trip + inactive slot pruning
    5. Failing OS-base trial -> automatic reboot & U-Boot rollback back to slot a + failed tag
    6. PC flash.sh --update cleanly resets card back to factory (p2) while keeping p3+p4."""
    assets_img = build_os_ota_fixture_image(image, kernel_name, work)
    ab_card = work / "os-ota-ab.img"
    # Start from a realistic 4 GiB legacy 3-partition card (p3 fills disk) updated with storage-v2
    # p1+p2, so we exercise BOTH legacy 3-part A/B OTA and offline 3->4 migration while on slot b.
    legacy_img = work / "os-ota-legacy-src.img"
    shutil.copyfile(image, legacy_img)
    legacy_feat = work / "os-ota-legacy-features"
    legacy_feat.write_text("card-inbox\ncard-install\n")
    src_boot_off = card.partitions(image)[0]["boot"][1]
    subprocess.run(["mcopy", "-o", "-i", f"{legacy_img}@@{src_boot_off}", legacy_feat, "::features"], check=True)
    subprocess.run(["bash", flash_card, flash, legacy_img, ab_card, str(4 << 30)], check=True)
    legacy_img.unlink()
    subprocess.run(["bash", flash_card, "--update", flash, image, ab_card], check=True)
    parts, signature = card.partitions(ab_card)
    assert "tf1" not in parts, f"expected legacy 3-part starting card, got {parts}"
    _, boot_off, boot_sz = parts["boot"]
    root = f"PARTUUID={signature:08x}-{parts['root'][0]:02x}"
    factory_kernel = work / "os-ab-factory-kernel"
    subprocess.run(["mcopy", "-i", f"{ab_card}@@{boot_off}", "::" + kernel_name, factory_kernel], check=True)
    factory_image_sha = hashlib.sha256(factory_kernel.read_bytes()).hexdigest()

    # Boot 1: factory (p2) on 3-partition legacy card -> stage v2.1.0 into slot b.
    assets_drive = (assets_img, "os-ota-assets")
    with boot(ab_card, factory_kernel, root, other=assets_drive, extra_cmdline="gizlet.os_slot=factory gizlet.os_trial=0") as console:
        console.expect(PROMPT, timeout=CARD_EXPANSION_TIMEOUT_SECONDS)
        expect_lines(
            console,
            "cat /run/gizlet-os-slot; test ! -e /run/gizlet-tf1.ready && echo legacy-3part; "
            "echo persistent-ab-user > /home/check && cat /home/check",
            b"factory", b"legacy-3part", b"persistent-ab-user",
        )
        start_os_ota_server(console, pack_release, "v2.1.0")
        console.enter("gizlet system ota check")
        chk = console.expect(PROMPT)
        assert b"Available: v2.1.0 (" in chk and b"System: true" in chk, chk.decode(errors="replace")
        console.enter("gizlet system ota install v2.1.0 || cat /tmp/os-ota-srv.log")
        out = console.expect(PROMPT, timeout=OTA_INSTALL_SECONDS)
        assert b"\r\nRestart to finish installing v2.1.0\r\n" in out, out.decode(errors="replace")
        console.command("umount /usr/lib/gizlet/launcher/allowed_signers")
        console.stop(clean=True)

    # Verify p1 bank A Image is untouched, ota_tryb.flg is set, and FAT16 is clean.
    check_p1_fat_clean(ab_card, boot_off, boot_sz, work)
    check_a = work / "check-bank-a"
    subprocess.run(["mcopy", "-o", "-i", f"{ab_card}@@{boot_off}", "::Image", check_a], check=True)
    assert hashlib.sha256(check_a.read_bytes()).hexdigest() == factory_image_sha, "staging slot b modified bank A Image"
    files_after_stage_b = p1_root_files(ab_card, boot_off)
    assert "ota_tryb.flg" in files_after_stage_b and p1_att_bytes(ab_card, boot_off) == b"0", files_after_stage_b

    # Boot 2: simulated U-Boot writes ota_att.flg and boots slot_b/Image with gizlet.os_slot=b gizlet.os_trial=1.
    boot_k, slot, trial, cmdline = sim_uboot_boot_ab(ab_card, boot_off, work, "boot2")
    assert (slot, trial) == ("b", 1), (slot, trial)
    with boot(ab_card, boot_k, root, other=assets_drive, extra_cmdline=cmdline) as console:
        console.expect(b"\r\nota-confirmed\r\n")
        console.expect(PROMPT)
        expect_lines(
            console,
            "cat /usr/lib/gizlet/os-ota-marker; cat /run/gizlet-os-slot; "
            "test ! -e /run/gizlet-os-trial && echo trial-cleared; "
            "bdev=$(/usr/lib/gizlet/gizlet-boot-device) && test -b \"$bdev\" && test \"$bdev\" = \"$(cat /run/gizlet-boot-disk)1\" && echo boot-dev-ok; "
            "mountpoint -q /run/gizlet-os-backing && ! mountpoint -q /run/gizlet-os-ramroot && echo backing-ok; "
            "cat /home/check",
            b"slot-b-v2.1.0", b"b", b"trial-cleared", b"boot-dev-ok", b"backing-ok", b"persistent-ab-user",
        )
        console.enter("gizlet system ota status")
        st = console.expect(PROMPT)
        assert b"Launcher: v2.1.0" in st and b"OS base: b1-22222222 (slot: b)" in st, st.decode(errors="replace")
        # Launcher-only release (v2.1.1 with same os_base_id) must NOT trigger System download!
        start_os_ota_server(console, pack_release, "v2.1.1")
        console.enter("gizlet system ota check")
        chk_minor = console.expect(PROMPT)
        assert b"Available: v2.1.1 (Runtime: false, Launcher: true," in chk_minor and b"System: true" not in chk_minor, chk_minor.decode(errors="replace")
        console.command("umount /usr/lib/gizlet/launcher/allowed_signers")
        console.stop(clean=True)

    # Verify clean ext4 unmount on p3 (despite loop0 backing /) and p1 flags!
    check_p3_ext4_clean(ab_card)
    check_p1_fat_clean(ab_card, boot_off, boot_sz, work)

    # Boot 2b: Schedule 3->4 storage-v2 migration while running A/B slot b -> U-Boot appends
    # gizlet.os_mig=1, initramfs copies slot_b/rootfs.sqfs into ramroot and unmounts p3 so
    # gizlet-mount-data runs offline e2fsck/resize2fs + mkfs.exfat + Stage 5 on slot b!
    mig_req = work / "os-ota-mig.req"
    mig_req.write_text("version=1\ntarget_p3_mib=2048\nuuid=cef58f4f-a7a3-40ac-9cb3-bd8d89aab65f\n")
    subprocess.run(["mcopy", "-o", "-i", f"{ab_card}@@{boot_off}", mig_req, "::gizlet-migrate-v2.req"], check=True)
    boot_k, slot, trial, cmdline = sim_uboot_boot_ab(ab_card, boot_off, work, "boot2b-mig")
    assert (slot, trial) == ("b", 0) and "gizlet.os_mig=1" in cmdline, (slot, trial, cmdline)
    with boot(ab_card, boot_k, root, other=assets_drive, extra_cmdline=cmdline) as console:
        console.expect(b"\r\nota-confirmed\r\n", timeout=300)
        console.expect(PROMPT, timeout=300)
        expect_lines(
            console,
            "cat /usr/lib/gizlet/os-ota-marker; cat /run/gizlet-os-slot; "
            "mountpoint -q /run/gizlet-os-ramroot && ! mountpoint -q /run/gizlet-os-backing && echo ramroot-ok; "
            "test -f /run/gizlet-tf1.ready && test ! -e /run/gizlet-migrate-v2.stage5 && echo mig-done; "
            "mountpoint -q /media/tf1 && echo tf1-mounted; "
            "cat /home/check",
            b"slot-b-v2.1.0", b"b", b"ramroot-ok", b"mig-done", b"tf1-mounted", b"persistent-ab-user",
        )
        # Now stage v2.2.0 (new os_base_id b1-33333333) into slot a on the migrated 4-partition card!
        start_os_ota_server(console, pack_release, "v2.2.0")
        console.enter("gizlet system ota install v2.2.0 || cat /tmp/os-ota-srv.log")
        out = console.expect(PROMPT, timeout=OTA_INSTALL_SECONDS)
        assert b"\r\nRestart to finish installing v2.2.0\r\n" in out, out.decode(errors="replace")
        console.command("umount /usr/lib/gizlet/launcher/allowed_signers")
        console.stop(clean=True)

    check_4part_host_fs(ab_card, work, 2048)
    check_p3_ext4_clean(ab_card)
    check_p1_fat_clean(ab_card, boot_off, boot_sz, work)
    files_after_stage_a = p1_root_files(ab_card, boot_off)
    assert "gizlet-migrate-v2.req" not in files_after_stage_a, files_after_stage_a
    mig_log = subprocess.run(["mtype", "-i", f"{ab_card}@@{boot_off}", "::gizlet-migrate-v2.log"],
                             check=True, capture_output=True, text=True).stdout
    assert "status=ok" in mig_log, mig_log
    assert {"ota_curb.flg", "ota_trya.flg"} <= files_after_stage_a and p1_att_bytes(ab_card, boot_off) == b"0", files_after_stage_a

    # Boot 3: simulated U-Boot boots slot a trial (back to normal p3 loop mount, no ramroot) -> commits ota_cura.flg and prunes slot_b.
    boot_k, slot, trial, cmdline = sim_uboot_boot_ab(ab_card, boot_off, work, "boot3")
    assert (slot, trial) == ("a", 1) and "gizlet.os_mig=1" not in cmdline, (slot, trial, cmdline)
    with boot(ab_card, boot_k, root, other=assets_drive, extra_cmdline=cmdline) as console:
        console.expect(b"\r\nota-confirmed\r\n")
        console.expect(PROMPT)
        expect_lines(
            console,
            "cat /usr/lib/gizlet/os-ota-marker; cat /run/gizlet-os-slot; "
            "mountpoint -q /run/gizlet-os-backing && ! mountpoint -q /run/gizlet-os-ramroot && echo normal-loop-ok; "
            "mountpoint -q /media/tf1 && echo tf1-mounted; "
            "test ! -e /data/device/os/slot_b && echo slot-b-pruned; cat /home/check",
            b"slot-a-v2.2.0", b"a", b"normal-loop-ok", b"tf1-mounted", b"slot-b-pruned", b"persistent-ab-user",
        )
        console.enter("gizlet system ota status")
        st = console.expect(PROMPT)
        assert b"Launcher: v2.2.0" in st and b"OS base: b1-33333333 (slot: a)" in st, st.decode(errors="replace")
        # Stage failing v2.3.0 into slot b to test automatic OS-base rollback!
        start_os_ota_server(console, pack_release, "v2.3.0")
        console.enter("gizlet system ota install v2.3.0 || cat /tmp/os-ota-srv.log")
        out = console.expect(PROMPT, timeout=OTA_INSTALL_SECONDS)
        assert b"\r\nRestart to finish installing v2.3.0\r\n" in out, out.decode(errors="replace")
        console.command("umount /usr/lib/gizlet/launcher/allowed_signers")
        console.stop(clean=True)

    check_p3_ext4_clean(ab_card)
    files_before_fail = p1_root_files(ab_card, boot_off)
    assert {"ota_cura.flg", "ota_tryb.flg"} <= files_before_fail and "ota_curb.flg" not in files_before_fail, files_before_fail

    # Boot 4: failing slot b trial -> Launcher fails -> gizlet-ota-boot triggers reboot for rollback!
    boot_k, slot, trial, cmdline = sim_uboot_boot_ab(ab_card, boot_off, work, "boot4-fail")
    assert (slot, trial) == ("b", 1), (slot, trial)
    with boot(ab_card, boot_k, root, other=assets_drive, extra_cmdline=cmdline) as console:
        console.expect(b"ota-launch-failed")
        console.expect(b"OS update trial failed; rebooting to roll back")
        assert console.guest.wait(timeout=180) == 0, "failing OS trial did not reboot cleanly"

    # Boot 5: U-Boot sees ota_tryb.flg + ota_att.flg -> rolls back to confirmed slot a (v2.2.0)!
    boot_k, slot, trial, cmdline = sim_uboot_boot_ab(ab_card, boot_off, work, "boot5-rb")
    assert (slot, trial) == ("a", 0), (slot, trial)
    with boot(ab_card, boot_k, root, extra_cmdline=cmdline) as console:
        console.expect(b"\r\nota-confirmed\r\n")
        console.expect(PROMPT)
        expect_lines(
            console,
            "cat /usr/lib/gizlet/os-ota-marker; cat /run/gizlet-os-slot; "
            "test ! -e /data/device/os/slot_b && echo failed-slot-cleaned; cat /home/check",
            b"slot-a-v2.2.0", b"a", b"failed-slot-cleaned", b"persistent-ab-user",
        )
        console.enter("gizlet system ota status")
        st = console.expect(PROMPT)
        assert b"Launcher: v2.2.0" in st and b"OS base: b1-33333333 (slot: a)" in st and b"Rolled back: v2.3.0" in st, st.decode(errors="replace")
        console.stop(clean=True)

    check_p3_ext4_clean(ab_card)
    files_after_rb = p1_root_files(ab_card, boot_off)
    assert "ota_cura.flg" in files_after_rb and not ({"ota_tryb.flg", "ota_trya.flg"} & files_after_rb) and p1_att_bytes(ab_card, boot_off) == b"0", files_after_rb

    # Boot 5b: interrupted desktop write clears EXT2_VALID_FS (s_state=0) on p3 without
    # setting EXT2_ERROR_FS -> initramfs must stage slot_a via ro,noload ramroot and leave
    # p3 unmounted so gizlet-mount-data runs full offline e2fsck -p before mounting rw.
    edit_data(ab_card, work, lambda _: None, interrupt=True)
    boot_k, slot, trial, cmdline = sim_uboot_boot_ab(ab_card, boot_off, work, "boot5b-fsck")
    assert (slot, trial) == ("a", 0) and "gizlet.os_mig=1" not in cmdline, (slot, trial, cmdline)
    with boot(ab_card, boot_k, root, extra_cmdline=cmdline) as console:
        console.expect(b"\r\nota-confirmed\r\n")
        console.expect(PROMPT)
        expect_lines(
            console,
            "cat /usr/lib/gizlet/os-ota-marker; cat /run/gizlet-os-slot; "
            "mountpoint -q /run/gizlet-os-ramroot && ! mountpoint -q /run/gizlet-os-backing && echo fsck-ramroot-ok; "
            "test -f /run/gizlet-e2fsck.log && echo e2fsck-ran; "
            "cat /home/check",
            b"slot-a-v2.2.0", b"a", b"fsck-ramroot-ok", b"e2fsck-ran", b"persistent-ab-user",
        )
        console.stop(clean=True)
    check_p3_ext4_clean(ab_card)

    # Boot 6: PC flash.sh --update replaces p1+p2, clearing ota_cura.flg -> cleanly returns to factory p2 and prunes stale p3 slots!
    subprocess.run(["bash", flash_card, "--update", flash, image, ab_card], check=True)
    boot_k, slot, trial, cmdline = sim_uboot_boot_ab(ab_card, boot_off, work, "boot6-flash")
    assert (slot, trial) == ("factory", 0), (slot, trial)
    with boot(ab_card, boot_k, root, extra_cmdline=cmdline) as console:
        console.expect(b"\r\nota-confirmed\r\n")
        console.expect(PROMPT)
        expect_lines(
            console,
            "cat /run/gizlet-os-slot; test ! -e /usr/lib/gizlet/os-ota-marker && echo factory-rootfs; "
            "test ! -e /data/device/os/slot_a && test ! -e /data/device/os/slot_b && echo stale-slots-pruned; "
            "cat /home/check",
            b"factory", b"factory-rootfs", b"stale-slots-pruned", b"persistent-ab-user",
        )
        console.stop(clean=True)

    ab_card.unlink()
    assets_img.unlink()
    print("A/B whole-system OTA verified end-to-end: factory->B->A, Launcher-only skip, rollback, clean ext4 unmount, and flash.sh --update")
