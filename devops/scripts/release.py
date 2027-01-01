#!/usr/bin/env python3
import argparse
import hashlib
import json
import os
import re
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


ROOT = Path(__file__).resolve().parents[2]
NUMBER = r"(?:0|[1-9][0-9]{0,8})"
VERSION = rf"{NUMBER}(?:\.{NUMBER}){{2}}"
# A dev release: vMAJOR.MINOR.PATCH-dev.N, published on every push to main.
DEV_TAG = re.compile(rf"v({NUMBER})\.({NUMBER})\.({NUMBER})-dev\.({NUMBER})")
SOC_IMAGES = (
    ("rockchip", "rk3326", "gizlet-os-rk3326.img.gz"),
    ("rockchip", "rk3566", "gizlet-os-rk3566.img.gz"),
    ("allwinner", "h700", "gizlet-os-h700.img.gz"),
    ("allwinner", "h700-lpddr3", "gizlet-os-h700-lpddr3.img.gz"),
    ("allwinner", "a133", "gizlet-os-a133.img.gz"),
)
OS_BASE_SOCS = (
    ("rockchip", "rk3326"),
    ("rockchip", "rk3566"),
    ("allwinner", "h700"),
    ("allwinner", "a133"),
)
OS_BASE_ID = re.compile(r"b1-[0-9a-f]{8}")
# Retain the newest two complete dev releases in R2 so in-flight ~250 MiB desktop
# card image downloads do not 404 when a newer push finishes publishing.
KEEP_DEV_RELEASES = 2


def artifact(output, path):
    digest = hashlib.sha256()
    with (output / path).open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return {"path": path.as_posix(), "sha256": digest.hexdigest(), "bytes": (output / path).stat().st_size}


def assemble(tag, commit, build, output, signing_key, channel="stable"):
    version = tag[1:]
    images = [(vendor, soc, Path("soc") / vendor / soc / filename) for vendor, soc, filename in SOC_IMAGES]
    runtime = Path("runtime/gizlet-runtime-1.sqfs")
    launcher = Path(f"launcher/gizlet-launcher-{version}.gizlet")
    copied = (*[image for _, _, image in images], runtime)
    for relative_path in (*copied, launcher):
        (output / relative_path).parent.mkdir(parents=True, exist_ok=True)
    for relative_path in copied:
        shutil.copyfile(build / relative_path.name, output / relative_path)

    manifest = {"schema_version": 1, "tag": tag}
    if channel == "dev":
        manifest["channel"] = "dev"
    manifest["commit"] = commit
    boards = {}
    for vendor, soc, image in images:
        checksum = image.with_name("SHA256SUMS")
        packed = artifact(output, image)
        (output / checksum).write_text(f"{packed['sha256']}  {image.name}\n")
        boards.setdefault(vendor, {})[soc] = {
            "image": {
                "path": image.as_posix(),
                "checksum": checksum.as_posix(),
                "sha256": packed["sha256"],
                "bytes": packed["bytes"],
            },
        }
    manifest["boards"] = boards
    manifest["runtime"] = {"arm64": runtime.as_posix()}
    manifest["launcher"] = {"arm64": launcher.as_posix()}
    with tempfile.TemporaryDirectory() as key_dir:
        key = Path(key_dir) / "launcher"
        key.touch(mode=0o600)
        key.write_text(signing_key.rstrip("\n") + "\n")
        public = subprocess.check_output(["ssh-keygen", "-y", "-f", key], text=True).split()[:2]
        trusted = (ROOT / "rootfs/usr/lib/gizlet/launcher/allowed_signers").read_text().split()[-2:]
        if public != trusted:
            raise ValueError("Launcher signing key does not match the public key built into the image")
        subprocess.run(
            [ROOT / "launcher/pack_release.sh", version, key, build / "gizlet-launcher",
             build / "gizlet-cli", output / launcher],
            check=True,
        )
        ota = {
            "protocol": 3,
            "arch": "aarch64",
            "runtime_abi": 1,
            "runtime": artifact(output, runtime),
            "launcher": artifact(output, launcher),
        }
        os_base_socs = {}
        for vendor, soc in OS_BASE_SOCS:
            src_dir = build / "os-base" / f"{vendor}-{soc}"
            if not src_dir.is_dir():
                raise ValueError(f"Missing OS-base OTA build outputs in {src_dir}")
            base_id = (src_dir / "os-base-id").read_text().strip()
            if not OS_BASE_ID.fullmatch(base_id):
                raise ValueError(f"Invalid os-base-id for {vendor}/{soc}: {base_id!r}")
            models_lines = [line.strip() for line in (src_dir / "update-models").read_text().splitlines() if line.strip()]
            if not models_lines or models_lines[0] != "GIZLET-UPDATE-MODELS-1" or len(models_lines) < 2:
                raise ValueError(f"Invalid update-models for {vendor}/{soc}")
            ota_dir = Path("soc") / vendor / soc / "ota"
            (output / ota_dir).mkdir(parents=True, exist_ok=True)
            files = {}
            for field, filename in (
                ("kernel", "Image"),
                ("boot_script", "boot.scr"),
                ("dtbs", "dtbs.tar"),
                ("rootfs", "rootfs.sqfs"),
            ):
                rel = ota_dir / filename
                shutil.copyfile(src_dir / filename, output / rel)
                files[field] = artifact(output, rel)
            os_base_socs[f"{vendor}/{soc}"] = {
                "os_base_id": base_id,
                **files,
                "models": models_lines[1:],
            }
            # H700 LPDDR3 (0x48373033) shares Image and rootfs.sqfs with H700 LPDDR4,
            # supplying only its distinct PARTUUID boot-lpddr3.scr and dtbs-lpddr3.tar.
            if (vendor, soc) == ("allwinner", "h700"):
                lpddr3_files = dict(files)
                for field, filename in (
                    ("boot_script", "boot-lpddr3.scr"),
                    ("dtbs", "dtbs-lpddr3.tar"),
                ):
                    rel = ota_dir / filename
                    shutil.copyfile(src_dir / filename, output / rel)
                    lpddr3_files[field] = artifact(output, rel)
                os_base_socs["allwinner/h700-lpddr3"] = {
                    "os_base_id": base_id,
                    **lpddr3_files,
                    "models": models_lines[1:],
                }
        ota["os_base"] = {"format": 1, "socs": os_base_socs}
        manifest["ota"] = ota
        manifest_path = output / "manifest.json"
        manifest_path.write_text(json.dumps(manifest, indent=2) + "\n")
        subprocess.run(["ssh-keygen", "-Y", "sign", "-f", key, "-n", "gizlet-launcher", manifest_path], check=True)


def publish(tag, output, credentials, channel="stable"):
    endpoint = credentials["R2_ENDPOINT"]
    bucket = credentials["R2_BUCKET"]
    if not re.fullmatch(r"https://[a-f0-9]{32}(?:\.(?:eu|fedramp))?\.r2\.cloudflarestorage\.com", endpoint):
        raise ValueError("Expected a Cloudflare R2 S3 endpoint")
    if not re.fullmatch(r"[a-z0-9][a-z0-9-]{1,61}[a-z0-9]", bucket):
        raise ValueError("Invalid R2 bucket name")
    environment = dict(
        os.environ,
        AWS_ACCESS_KEY_ID=credentials["R2_ACCESS_KEY_ID"],
        AWS_SECRET_ACCESS_KEY=credentials["R2_SECRET_ACCESS_KEY"],
        AWS_DEFAULT_REGION="auto",
        AWS_EC2_METADATA_DISABLED="true",
        AWS_REQUEST_CHECKSUM_CALCULATION="when_required",
    )
    for name in ("AWS_SESSION_TOKEN", "AWS_PROFILE", "SOPS_AGE_KEY"):
        environment.pop(name, None)
    prefix = f"releases/{tag}/"
    command = ["aws", "--endpoint-url", endpoint, "--no-cli-pager", "s3api"]
    manifest_key = prefix + "manifest.json"
    manifest = subprocess.run(
        [*command, "head-object", "--bucket", bucket, "--key", manifest_key],
        env=environment, capture_output=True, text=True,
    )
    if manifest.returncode == 0:
        raise ValueError(f"{manifest_key} already exists")
    if "(404)" not in manifest.stderr and "(NotFound)" not in manifest.stderr:
        raise RuntimeError("Could not check for an existing release in R2")
    if channel == "dev":
        # A re-run of an older dev build must not replace a newer one.
        newer = [other for other, keys in dev_releases(command, environment, bucket).items()
                 if dev_order(other) > dev_order(tag) and f"releases/{other}/manifest.json" in keys]
        if newer:
            raise ValueError(f"A newer dev release is already published: {', '.join(newer)}")

    assets = sorted(path for path in output.rglob("*") if path.is_file() and path.name != "manifest.json")
    for path in [*assets, output / "manifest.json"]:
        key = prefix + path.relative_to(output).as_posix()
        if path.name == "manifest.json":
            content_type = "application/json"
        elif path.name == "SHA256SUMS":
            content_type = "text/plain; charset=utf-8"
        else:
            content_type = "application/octet-stream"
        args = [*command, "put-object", "--bucket", bucket, "--key", key, "--body", str(path),
                "--content-type", content_type, "--cache-control", "public, max-age=31536000, immutable"]
        if key == manifest_key:
            args.extend(["--if-none-match", "*"])
        subprocess.run(args, env=environment, stdout=subprocess.DEVNULL, check=True)
        print(f"Uploaded {key}", flush=True)

    if channel == "dev":
        # Retain the newest KEEP_DEV_RELEASES complete dev releases and remove
        # older ones as well as incomplete directories cancelled runs left behind.
        for other, keys in dev_releases_to_prune(dev_releases(command, environment, bucket), tag):
            # The manifest goes first, so a directory being removed never looks complete.
            for key in sorted(keys, key=lambda key: not key.endswith("/manifest.json")):
                subprocess.run([*command, "delete-object", "--bucket", bucket, "--key", key],
                               env=environment, stdout=subprocess.DEVNULL, check=True)
            print(f"Deleted releases/{other}/", flush=True)


def dev_order(tag):
    return tuple(int(number) for number in DEV_TAG.fullmatch(tag).groups())


def dev_releases_to_prune(releases, current_tag, keep=KEEP_DEV_RELEASES):
    """Returns `(tag, keys)` pairs to delete from R2, retaining `current_tag` and
    up to `keep` newest complete dev releases while removing incomplete directories."""
    complete = sorted(
        (name for name, keys in releases.items() if name == current_tag or f"releases/{name}/manifest.json" in keys),
        key=dev_order,
        reverse=True,
    )
    kept = set(complete[:keep])
    kept.add(current_tag)
    return [(name, keys) for name, keys in sorted(releases.items(), key=lambda item: dev_order(item[0])) if name not in kept]


def dev_releases(command, environment, bucket):
    """Maps each dev release directory in R2, complete or not, to its object keys."""
    def list_objects(*args):
        listing = subprocess.run(
            [*command, "list-objects-v2", "--bucket", bucket, *args, "--output", "json"],
            env=environment, stdout=subprocess.PIPE, text=True, check=True,
        ).stdout
        return json.loads(listing) if listing.strip() else {}

    releases = {}
    for common in list_objects("--prefix", "releases/v", "--delimiter", "/").get("CommonPrefixes") or []:
        name = common["Prefix"].removeprefix("releases/").removesuffix("/")
        if DEV_TAG.fullmatch(name):
            contents = list_objects("--prefix", f"releases/{name}/").get("Contents") or []
            releases[name] = [entry["Key"] for entry in contents]
    return releases


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("tag")
    parser.add_argument("commit")
    parser.add_argument("build", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--assemble-only", action="store_true")
    parser.add_argument("--channel", choices=("stable", "dev"), default="stable",
                        help="dev: a vMAJOR.MINOR.PATCH-dev.N development release with card images and OTA")
    args = parser.parse_args()
    if args.channel == "dev":
        if not DEV_TAG.fullmatch(args.tag) or not re.fullmatch(r"[0-9a-f]{40}", args.commit):
            parser.error("expected vMAJOR.MINOR.PATCH-dev.N and a full commit SHA")
    elif not re.fullmatch(f"v{VERSION}", args.tag) or not re.fullmatch(r"[0-9a-f]{40}", args.commit):
        parser.error("expected vMAJOR.MINOR.PATCH and a full commit SHA")
    credentials = json.load(sys.stdin)
    args.output.mkdir(parents=True, exist_ok=False)
    assemble(args.tag, args.commit, args.build, args.output, credentials["LAUNCHER_SIGNING_KEY"], args.channel)
    if not args.assemble_only:
        publish(args.tag, args.output, credentials, args.channel)


if __name__ == "__main__":
    main()
