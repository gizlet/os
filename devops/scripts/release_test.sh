#!/bin/sh
set -eu

release_py=$1
pack_release=$2
start_sh=$3

python3 - "$release_py" "$pack_release" "$start_sh" <<'PY'
import hashlib
import importlib.util
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

release_py, pack_release, start_sh = map(Path, sys.argv[1:4])
spec = importlib.util.spec_from_file_location("gizlet_release", release_py)
release = importlib.util.module_from_spec(spec)
spec.loader.exec_module(release)

with tempfile.TemporaryDirectory() as tmp:
    work = Path(tmp)
    fake_root = work / "root"
    (fake_root / "rootfs/usr/lib/gizlet/launcher").mkdir(parents=True)
    (fake_root / "launcher").mkdir(parents=True)
    shutil.copy2(pack_release, fake_root / "launcher/pack_release.sh")
    shutil.copy2(start_sh, fake_root / "launcher/start.sh")

    key = work / "test_key"
    subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", str(key)], check=True)
    pub = key.with_suffix(".pub").read_text().split()[:2]
    allowed = fake_root / "rootfs/usr/lib/gizlet/launcher/allowed_signers"
    allowed.write_text(f"launcher {pub[0]} {pub[1]}\n")
    signing_key = key.read_text()

    release.ROOT = fake_root

    build = work / "build"
    build.mkdir()
    soc_fixtures = (
        ("rockchip", "rk3326", "gizlet-os-rk3326.img.gz", b"fake-rk3326-gz-image"),
        ("rockchip", "rk3566", "gizlet-os-rk3566.img.gz", b"fake-rk3566-gz-image"),
        ("allwinner", "h700", "gizlet-os-h700.img.gz", b"fake-h700-gz-image"),
        ("allwinner", "h700-lpddr3", "gizlet-os-h700-lpddr3.img.gz", b"fake-h700-lpddr3-gz-image"),
        ("allwinner", "a133", "gizlet-os-a133.img.gz", b"fake-a133-gz-image"),
    )
    rt_bytes = b"fake-runtime-sqfs"
    for _, _, filename, img_bytes in soc_fixtures:
        (build / filename).write_bytes(img_bytes)
    for idx, (vendor, soc) in enumerate(release.OS_BASE_SOCS):
        sdir = build / "os-base" / f"{vendor}-{soc}"
        sdir.mkdir(parents=True)
        (sdir / "Image").write_bytes(f"fake-kernel-{soc}".encode())
        (sdir / "boot.scr").write_bytes(f"fake-bootscr-{soc}".encode())
        (sdir / "dtbs.tar").write_bytes(f"fake-dtbs-{soc}".encode())
        (sdir / "rootfs.sqfs").write_bytes(f"fake-rootfs-{soc}".encode())
        (sdir / "os-base-id").write_text(f"b1-0000000{idx}\n")
        (sdir / "update-models").write_text(f"GIZLET-UPDATE-MODELS-1\nTest Model {soc}\n")
        if (vendor, soc) == ("allwinner", "h700"):
            (sdir / "boot-lpddr3.scr").write_bytes(b"fake-bootscr-h700-lpddr3")
            (sdir / "dtbs-lpddr3.tar").write_bytes(b"fake-dtbs-h700-lpddr3")
    (build / "gizlet-runtime-1.sqfs").write_bytes(rt_bytes)
    for name in ("gizlet-launcher", "gizlet-cli"):
        p = build / name
        p.write_text("#!/bin/sh\nexit 0\n")
        p.chmod(0o755)

    # Stable release
    stable_out = work / "stable-out"
    stable_out.mkdir()
    commit = "a" * 40
    release.assemble("v0.9.0", commit, build, stable_out, signing_key, channel="stable")

    manifest_path = stable_out / "manifest.json"
    sig_path = stable_out / "manifest.json.sig"
    subprocess.run(
        ["ssh-keygen", "-Y", "verify", "-f", str(allowed), "-I", "launcher", "-n", "gizlet-launcher", "-s", str(sig_path)],
        input=manifest_path.read_bytes(),
        check=True,
    )
    manifest = json.loads(manifest_path.read_text())
    assert manifest["schema_version"] == 1
    assert manifest["tag"] == "v0.9.0"
    assert manifest["commit"] == commit
    assert sorted(manifest["boards"].keys()) == ["allwinner", "rockchip"]
    for vendor, soc, filename, img_bytes in soc_fixtures:
        entry = manifest["boards"][vendor][soc]["image"]
        expected_sha = hashlib.sha256(img_bytes).hexdigest()
        assert entry == {
            "path": f"soc/{vendor}/{soc}/{filename}",
            "checksum": f"soc/{vendor}/{soc}/SHA256SUMS",
            "sha256": expected_sha,
            "bytes": len(img_bytes),
        }, (vendor, soc, entry)
        assert (stable_out / f"soc/{vendor}/{soc}/SHA256SUMS").read_text() == f"{expected_sha}  {filename}\n"
    assert manifest["runtime"] == {"arm64": "runtime/gizlet-runtime-1.sqfs"}
    assert manifest["launcher"] == {"arm64": "launcher/gizlet-launcher-0.9.0.gizlet"}
    assert manifest["ota"]["protocol"] == 3
    os_base = manifest["ota"]["os_base"]
    assert os_base["format"] == 1
    assert sorted(os_base["socs"].keys()) == sorted(
        [*(f"{v}/{s}" for v, s in release.OS_BASE_SOCS), "allwinner/h700-lpddr3"]
    )
    for idx, (vendor, soc) in enumerate(release.OS_BASE_SOCS):
        entry = os_base["socs"][f"{vendor}/{soc}"]
        assert entry["os_base_id"] == f"b1-0000000{idx}"
        assert entry["models"] == [f"Test Model {soc}"]
        for key, filename in (("kernel", "Image"), ("boot_script", "boot.scr"), ("dtbs", "dtbs.tar"), ("rootfs", "rootfs.sqfs")):
            assert entry[key]["path"] == f"soc/{vendor}/{soc}/ota/{filename}"
            assert (stable_out / entry[key]["path"]).is_file()
    lp3 = os_base["socs"]["allwinner/h700-lpddr3"]
    assert lp3["os_base_id"] == os_base["socs"]["allwinner/h700"]["os_base_id"]
    assert lp3["kernel"] == os_base["socs"]["allwinner/h700"]["kernel"]
    assert lp3["rootfs"] == os_base["socs"]["allwinner/h700"]["rootfs"]
    assert lp3["boot_script"]["path"] == "soc/allwinner/h700/ota/boot-lpddr3.scr"
    assert lp3["dtbs"]["path"] == "soc/allwinner/h700/ota/dtbs-lpddr3.tar"
    assert (stable_out / lp3["boot_script"]["path"]).is_file()
    assert (stable_out / lp3["dtbs"]["path"]).is_file()

    # Dev release: includes all per-SoC card images + boards key alongside multi-SoC os_base OTA
    dev_out = work / "dev-out"
    dev_out.mkdir()
    release.assemble("v0.9.1-dev.7", commit, build, dev_out, signing_key, channel="dev")
    dev_manifest_path = dev_out / "manifest.json"
    dev_sig_path = dev_out / "manifest.json.sig"
    subprocess.run(
        ["ssh-keygen", "-Y", "verify", "-f", str(allowed), "-I", "launcher", "-n", "gizlet-launcher", "-s", str(dev_sig_path)],
        input=dev_manifest_path.read_bytes(),
        check=True,
    )
    dev_manifest = json.loads(dev_manifest_path.read_text())
    assert dev_manifest["channel"] == "dev"
    assert sorted(dev_manifest["boards"].keys()) == ["allwinner", "rockchip"]
    for vendor, soc, filename, img_bytes in soc_fixtures:
        entry = dev_manifest["boards"][vendor][soc]["image"]
        expected_sha = hashlib.sha256(img_bytes).hexdigest()
        assert entry == {
            "path": f"soc/{vendor}/{soc}/{filename}",
            "checksum": f"soc/{vendor}/{soc}/SHA256SUMS",
            "sha256": expected_sha,
            "bytes": len(img_bytes),
        }, (vendor, soc, entry)
        assert (dev_out / f"soc/{vendor}/{soc}/{filename}").is_file()
        assert (dev_out / f"soc/{vendor}/{soc}/SHA256SUMS").read_text() == f"{expected_sha}  {filename}\n"
    dev_os_base = dev_manifest["ota"]["os_base"]
    assert dev_os_base["format"] == 1
    assert sorted(dev_os_base["socs"].keys()) == sorted(
        [*(f"{v}/{s}" for v, s in release.OS_BASE_SOCS), "allwinner/h700-lpddr3"]
    )
    for vendor, soc in release.OS_BASE_SOCS:
        for filename in ("Image", "boot.scr", "dtbs.tar", "rootfs.sqfs"):
            assert (dev_out / "soc" / vendor / soc / "ota" / filename).is_file()

    # Dev release pruning retains the newest 2 complete builds and deletes older + incomplete dirs.
    pruned = release.dev_releases_to_prune(
        {
            "v0.9.0-dev.99": ["releases/v0.9.0-dev.99/manifest.json", "releases/v0.9.0-dev.99/a"],
            "v0.9.1-dev.8": ["releases/v0.9.1-dev.8/manifest.json", "releases/v0.9.1-dev.8/a"],
            "v0.9.1-dev.9": ["releases/v0.9.1-dev.9/manifest.json", "releases/v0.9.1-dev.9/a"],
            "v0.9.1-dev.10": ["releases/v0.9.1-dev.10/manifest.json", "releases/v0.9.1-dev.10/a"],
            "v0.9.1-dev.11": ["releases/v0.9.1-dev.11/partial.img.gz"],
        },
        current_tag="v0.9.1-dev.10",
    )
    assert [name for name, _ in pruned] == ["v0.9.0-dev.99", "v0.9.1-dev.8", "v0.9.1-dev.11"], pruned

print("release_test: all assertions passed")
PY
