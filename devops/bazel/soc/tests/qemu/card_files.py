"""The powered-off card, read and written on the host as a computer does."""

from contextlib import contextmanager
import io
import json
import os
import shutil
import subprocess
import zipfile

import card


def set_fat_dirty(disk, offset, dirty):
    """Sets or clears the dirty flag of the FAT file system at byte OFFSET of DISK."""
    with open(disk, "r+b") as f:
        f.seek(offset)
        sector = f.read(90)
        # The state byte Linux uses: after the FAT32 extended fields, or the FAT12/16 ones.
        at = 0x41 if sector[82:90] == b"FAT32   " else 0x25
        state = sector[at] | 1 if dirty else sector[at] & ~1
        f.seek(offset + at)
        f.write(bytes([state]))


CHUNK = 4 << 20


@contextmanager
def data_partition(private, work):
    """The card's data filesystem in a file of its own, written back where it changed. e2fsck
    1.47.0 replays a journal at an offset in a whole card image (`image?offset=N`) but then
    cannot open it again."""
    _, offset, size = card.partitions(private)[0]["data"]
    path = work / "data.ext4"
    with open(private, "rb") as source, open(path, "wb") as copy:
        source.seek(offset)
        for at in range(0, size, CHUNK):
            block = source.read(min(CHUNK, size - at))
            if block.count(0) == len(block):
                copy.seek(at + len(block))
            else:
                copy.write(block)
        copy.truncate(size)
    yield path
    with open(private, "r+b") as target, open(path, "rb") as changed:
        for at in range(0, size, CHUNK):
            block = changed.read(min(CHUNK, size - at))
            target.seek(offset + at)
            if target.read(len(block)) != block:
                target.seek(offset + at)
                target.write(block)
    path.unlink()


def write_data(fs, work, plan, files, dirs, results, leftovers, interrupt):
    check = subprocess.run(["e2fsck", "-fy", fs], capture_output=True, text=True)
    assert check.returncode <= 1, check.stdout + check.stderr
    host = work / "inbox-files"
    shutil.rmtree(host, ignore_errors=True)
    host.mkdir()
    # `ls -p` lines are /inode/mode/uid/gid/name/size/; the folder exists once it lists "." in it.
    listing = subprocess.run(["debugfs", "-R", "ls -p /device/inbox", fs], capture_output=True, text=True).stdout
    entries = [line.strip("/").split("/")[4] for line in listing.splitlines() if line.count("/") >= 6]
    commands = [f"rm /device/inbox/{name}" for name in entries if name not in (".", "..")]
    if "." not in entries:
        commands += ["mkdir /device/inbox"]
    commands += ["sif /device/inbox mode 040700", "sif /device/inbox uid 0", "sif /device/inbox gid 0"]

    def put(path, data, mode):
        source = host / f"{len(list(host.iterdir()))}.bin"
        source.write_bytes(data)
        commands.extend([f"write {source} {path}", f"sif {path} mode {mode}", f"sif {path} uid 0", f"sif {path} gid 0"])

    for name, data in (files or {}).items():
        put(f"/device/inbox/{name}", data, "0100600")
    for name, members in (dirs or {}).items():
        commands += [f"mkdir /device/inbox/{name}", f"sif /device/inbox/{name} mode 040700", f"sif /device/inbox/{name} uid 0", f"sif /device/inbox/{name} gid 0"]
        for member, data in members.items():
            put(f"/device/inbox/{name}/{member}", data, "0100600")
    for name in leftovers:
        put(f"/device/inbox/{name}", b"cut short", "0100600")
    if results is not None:
        put("/device/inbox/results.json", json.dumps(results).encode(), "0100600")
    if plan is not None:
        put("/device/inbox/plan.json", json.dumps(plan).encode(), "0100600")
    if interrupt:
        commands.append("ssv state 0")
    subprocess.run(["debugfs", "-w", "-f", "-", fs], input="\n".join(commands) + "\n", check=True, capture_output=True, text=True)
    if not interrupt:
        # Every write a computer makes leaves the filesystem clean.
        check = subprocess.run(["e2fsck", "-fn", fs], capture_output=True, text=True)
        assert check.returncode == 0, check.stdout + check.stderr


# The folders of an installed package, as the handheld's installer and card-tool write them: programs without
# root read their package. The folders that hold packages are 0711.
DIR_MODE = 0o755
PACKAGES_MODE = 0o711


class DataEdit:
    """debugfs commands that write the data filesystem as gizlet-card writes it: root's, with the modes given."""

    def __init__(self, host):
        self.host = host
        self.commands = []

    def own(self, path, mode):
        self.commands += [f"sif {path} mode 0{mode:o}", f"sif {path} uid 0", f"sif {path} gid 0"]

    def mkdir(self, path, mode=DIR_MODE):
        self.commands.append(f"mkdir {path}")
        self.own(path, 0o040000 | mode)

    def put(self, path, data, mode=0o600):
        source = self.host / f"{len(list(self.host.iterdir()))}.bin"
        source.write_bytes(data)
        self.commands.append(f"write {source} {path}")
        self.own(path, 0o100000 | mode)

    def rename(self, path, to):
        """Within one folder: a second name for the inode, then the first one gone, counts unchanged."""
        self.commands += [f"ln {path} {to}", f"unlink {path}"]

    def unpack(self, package, dest):
        """Unpacks PACKAGE into the new folder DEST as the handheld's installer does: folders DIR_MODE,
        files 0755 when their Unix mode has an execute bit, else 0644, the entry 0755."""
        with zipfile.ZipFile(io.BytesIO(package)) as z:
            entry = json.loads(z.read("manifest.json"))["entry"]
            self.mkdir(dest)
            made = set()
            for info in z.infolist():
                parts = info.filename.rstrip("/").split("/")
                for depth in range(1, len(parts) if not info.is_dir() else len(parts) + 1):
                    folder = "/".join(parts[:depth])
                    if folder not in made:
                        made.add(folder)
                        self.mkdir(f"{dest}/{folder}")
                if info.is_dir():
                    continue
                unix = info.external_attr >> 16 if info.create_system == 3 else 0
                mode = 0o755 if unix & 0o111 or info.filename == entry else 0o644
                self.put(f"{dest}/{info.filename}", z.read(info), mode)


def edit_data(private, work, edit, interrupt=False):
    """Changes the powered-off card's data filesystem with debugfs, as gizlet-card does on a computer:
    the journal replayed first, then EDIT's commands. INTERRUPT leaves the superblock's valid bit
    cleared, as a card pulled out mid-write has it; otherwise e2fsck must find it clean."""
    with data_partition(private, work) as fs:
        check = subprocess.run(["e2fsck", "-fy", fs], capture_output=True, text=True)
        assert check.returncode <= 1, check.stdout + check.stderr
        host = work / "data-files"
        shutil.rmtree(host, ignore_errors=True)
        host.mkdir()
        changes = DataEdit(host)
        edit(changes)
        if interrupt:
            changes.commands.append("ssv state 0")
        done = subprocess.run(["debugfs", "-w", "-f", "-", fs], input="\n".join(changes.commands) + "\n",
                              check=True, capture_output=True, text=True)
        problems = [line for line in done.stderr.splitlines() if line.strip() and not line.startswith("debugfs ")]
        assert not problems, problems
        if not interrupt:
            check = subprocess.run(["e2fsck", "-fn", fs], capture_output=True, text=True)
            assert check.returncode == 0, check.stdout + check.stderr


def extract_sparse_partition(disk_path, offset, size, out_path):
    """Extracts a potentially multi-GiB sparse partition into OUT_PATH preserving holes."""
    with open(disk_path, "rb") as source, open(out_path, "wb") as target:
        target.truncate(size)
        position = offset
        while position < offset + size:
            try:
                begin = os.lseek(source.fileno(), position, os.SEEK_DATA)
            except OSError:
                break
            if begin >= offset + size:
                break
            end = min(os.lseek(source.fileno(), begin, os.SEEK_HOLE), offset + size)
            source.seek(begin)
            target.seek(begin - offset)
            while begin < end:
                chunk = source.read(min(1 << 22, end - begin))
                target.write(chunk)
                begin += len(chunk)
            position = end


def check_4part_host_fs(card_path, work, expected_p3_mib):
    """Verifies on the host that a powered-off 4-partition card has valid p3 ext4 (GIZLETVAR)
    and valid p4 exFAT (GIZLETDATA) via e2fsck -fn and fsck.exfat -n."""
    parts, _ = card.partitions(card_path)
    assert "tf1" in parts, f"expected 4-partition card with tf1 p4, got {sorted(parts)}"
    _, p3_off, p3_sz = parts["data"]
    _, p4_off, p4_sz = parts["tf1"]
    assert p3_sz == expected_p3_mib << 20, f"expected p3={expected_p3_mib} MiB, got {p3_sz >> 20} MiB"
    assert p4_off == p3_off + p3_sz, f"p4 offset {p4_off} != p3 end {p3_off + p3_sz}"
    assert p4_sz >= (512 << 20), f"p4 too small: {p4_sz}"

    p3_img = work / "check-p3.ext4"
    p4_img = work / "check-p4.exfat"
    try:
        extract_sparse_partition(card_path, p3_off, p3_sz, p3_img)
        chk3 = subprocess.run(["e2fsck", "-fn", p3_img], capture_output=True, text=True)
        assert chk3.returncode == 0, f"e2fsck -fn failed on p3:\n{chk3.stdout}\n{chk3.stderr}"
        lbl3 = subprocess.run(["blkid", "-p", "-s", "LABEL", "-o", "value", p3_img],
                              check=True, capture_output=True, text=True).stdout.strip()
        assert lbl3 == "GIZLETVAR", f"expected p3 label GIZLETVAR, got {lbl3!r}"
        extract_sparse_partition(card_path, p4_off, p4_sz, p4_img)
        chk4 = subprocess.run(["fsck.exfat", "-n", p4_img], capture_output=True, text=True)
        assert chk4.returncode == 0, f"fsck.exfat -n failed on p4:\n{chk4.stdout}\n{chk4.stderr}"
        lbl4 = subprocess.run(["blkid", "-p", "-s", "LABEL", "-o", "value", p4_img],
                              check=True, capture_output=True, text=True).stdout.strip()
        assert lbl4 == "GIZLETDATA", f"expected p4 label GIZLETDATA, got {lbl4!r}"
    finally:
        p3_img.unlink(missing_ok=True)
        p4_img.unlink(missing_ok=True)
    return parts
