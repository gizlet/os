"""What boot.cmd does on the SoCs whose U-Boot is mainline."""

from pathlib import Path
import subprocess
import tempfile


def check_boot_selection(commands, work, config, root_option, mmc_modes):
    """Runs boot.cmd with stand-ins for U-Boot's commands: which board and slot it picks, and what it falls back to.

    MMC_MODES are the (number of the card's MMC device, devnum as U-Boot sets it) pairs to run it with.
    """
    files, profiles, console = config["boot_files"], config["profiles"], config["console"]
    # Without an argument, gizlet_select and gizlet_boot_reason use mmc 0:1, as in U-Boot.
    shell = """
kernel_addr_r='$kernel_addr_r'
fdt_addr_r='$fdt_addr_r'
setenv() { export "$1=$2"; }
env() { :; }
gizlet_select() {
    [ "${1:-0:1}" = "${ACTIVE_MMC}:1" ] || { echo "wrong gizlet_select arg: $1 (expected ${ACTIVE_MMC}:1)" >&2; exit 1; }
    export gizlet_select_mode="${TEST_SELECT_MODE:-auto}"
    if [ -n "${TEST_SELECT_FILE:-}" ]; then
        export gizlet_select_file="$TEST_SELECT_FILE"
    else
        unset gizlet_select_file
    fi
}
gizlet_boot_reason() {
    [ "${1:-0:1}" = "${ACTIVE_MMC}:1" ] || { echo "wrong gizlet_boot_reason arg: $1 (expected ${ACTIVE_MMC}:1)" >&2; exit 1; }
    export gizlet_boot_reason="${TEST_BOOT_REASON:-button}"
}
save() {
    [ "$1" = "mmc" ] && [ "$2" = "${ACTIVE_MMC}:1" ] && [ -n "$5" ] || exit 1
    printf 'slot=x\n' > "$4"
    echo "save $4"
}
available() { [ "$1" != "$missing" ] && [ -f "$1" ]; }
test() {
    if [ "$1" != -e ]; then [ "$@" ]; return; fi
    [ "$2" = "mmc" ] || exit 1
    [ "$3" = "${ACTIVE_MMC}:1" ] || return 1
    case "$4" in
        force-*) [ "$override" = "$4" ] ;;
        *) available "$4" ;;
    esac
}
fatload() {
    [ "$1" = "mmc" ] && [ "$2" = "${ACTIVE_MMC}:1" ] || exit 1
    available "$4" || return 1
    export filesize=$(wc -c < "$4" | tr -d ' ')
    case "$4" in
        ota_*.flg) ;;
        *) echo "load $3 $4" ;;
    esac
}
booti() { echo "boot $gizlet_selection $bootargs"; exit 0; }
override=$1; missing=$2
"""
    fallback = profiles[0]
    assert "root=" + fallback["root"] == root_option
    suffix = f" {config['extra_bootargs']}" if config.get("extra_bootargs") else ""
    cases = [
        ("auto", "", "", "", fallback["dtb"], fallback["root"], "fallback"),
        ("invalid", "typo.dtb", "", "", fallback["dtb"], fallback["root"], "fallback"),
        ("invalid", "../boot.scr", "", "", fallback["dtb"], fallback["root"], "fallback"),
    ]
    for profile in profiles:
        # Selection via dtbs/selection.txt
        cases.append((
            "manual", profile["dtb_name"], "", "",
            profile["dtb"], profile["root"], "manual-" + profile["dtb_name"],
        ))
        if profile is not fallback:
            cases.append((
                "manual", profile["dtb_name"], "", profile["dtb"],
                fallback["dtb"], fallback["root"], "fallback",
            ))
        # Legacy force-* overrides work both when selection.txt is auto and when it is the default DTB.
        override = "force-" + profile["dtb_name"].removesuffix(".dtb")
        sel = "override" if profile is fallback else "override-" + profile["name"]
        cases.append(("auto", "", override, "", profile["dtb"], profile["root"], sel))
        cases.append(("manual", fallback["dtb_name"], override, "", profile["dtb"], profile["root"], sel))
        if profile is not fallback:
            cases.append(("auto", "", override, profile["dtb"], fallback["dtb"], fallback["root"], "fallback"))
            # Explicit non-default selection.txt wins over a stale legacy force-* flag.
            cases.append((
                "manual", profile["dtb_name"], "force-" + fallback["dtb_name"].removesuffix(".dtb"), "",
                profile["dtb"], profile["root"], "manual-" + profile["dtb_name"],
            ))
    # Custom user-placed DTB inside dtbs/ boots via selection.txt.
    custom_dtb = work / "dtbs" / "custom-board.dtb"
    custom_dtb.write_bytes(b"custom")
    cases.append((
        "manual", "custom-board.dtb", "", "",
        "dtbs/custom-board.dtb", fallback["root"], "manual-custom-board.dtb",
    ))
    for active_mmc, devnum in mmc_modes:
        for sel_mode, sel_file, override, missing, exp_dtb, exp_root, selection in cases:
            env = {"ACTIVE_MMC": active_mmc, "TEST_SELECT_MODE": sel_mode}
            if devnum:
                env["devnum"] = devnum
            if sel_file:
                env["TEST_SELECT_FILE"] = sel_file
            result = subprocess.run(
                ["sh", "-c", shell + commands.decode(), "boot", override, missing],
                cwd=work,
                env=env,
                check=True,
                capture_output=True,
                text=True,
            )
            assert result.stdout.splitlines() == [
                f"load $kernel_addr_r {files['kernel']}",
                f"load $fdt_addr_r {exp_dtb}",
                f"boot {selection} console={console} vt.global_cursor_default=0 root={exp_root} rootfstype=squashfs rootwait ro{suffix} gizlet.boot_reason=button gizlet.os_slot=factory gizlet.os_trial=0 cpufreq.default_governor=powersave",
            ], (active_mmc, devnum, sel_mode, sel_file, override, missing, result.stdout)
    custom_dtb.unlink()

    # Exercise A/B OS slot selection, try-once ota_att.flg write, rollback, charger bypass, and fallbacks.
    ab_dir = Path(tempfile.mkdtemp(prefix="boot-ab-"))
    (ab_dir / "dtbs").mkdir()
    (ab_dir / "dtbs" / "boards.json").write_text("{}\n")
    (ab_dir / "slot_a" / "dtbs").mkdir(parents=True)
    (ab_dir / "slot_b" / "dtbs").mkdir(parents=True)
    (ab_dir / "Image").write_bytes(b"k")
    (ab_dir / "slot_b" / "Image").write_bytes(b"kb")
    (ab_dir / fallback["dtb"]).write_bytes(b"d")
    (ab_dir / "slot_a" / fallback["dtb"]).write_bytes(b"da")
    (ab_dir / "slot_b" / fallback["dtb"]).write_bytes(b"db")

    def run_ab(flags, reason="button", missing_path="", att="0"):
        for f in ("ota_cura.flg", "ota_curb.flg", "ota_trya.flg", "ota_tryb.flg", "ota_att.flg", "gizlet-migrate-v2.req"):
            p = ab_dir / f
            if p.exists():
                p.unlink()
        if att is not None:
            (ab_dir / "ota_att.flg").write_text(att)
        for f in flags:
            (ab_dir / f).write_text("slot=x\n")
        env = {"ACTIVE_MMC": active_mmc, "TEST_SELECT_MODE": "auto", "TEST_BOOT_REASON": reason}
        if devnum:
            env["devnum"] = devnum
        return subprocess.run(
            ["sh", "-c", shell + commands.decode(), "boot", "", missing_path],
            cwd=ab_dir, env=env, check=True, capture_output=True, text=True,
        ).stdout.splitlines()

    def ab_boot(slot, trial, reason="button", mig=False):
        mig_suffix = " gizlet.os_mig=1" if mig else ""
        return (
            f"boot fallback console={console} vt.global_cursor_default=0 "
            f"root={fallback['root']} rootfstype=squashfs rootwait ro{suffix} "
            f"gizlet.boot_reason={reason} gizlet.os_slot={slot} gizlet.os_trial={trial} cpufreq.default_governor=powersave{mig_suffix}"
        )

    for active_mmc, devnum in mmc_modes:
        assert run_ab(["ota_curb.flg"]) == [
            "load $kernel_addr_r slot_b/Image", f"load $fdt_addr_r slot_b/{fallback['dtb']}", ab_boot("b", 0),
        ]
        assert run_ab(["ota_cura.flg"]) == [
            "load $kernel_addr_r Image", f"load $fdt_addr_r slot_a/{fallback['dtb']}", ab_boot("a", 0),
        ]
        assert run_ab(["ota_tryb.flg"]) == [
            "save ota_att.flg", "load $kernel_addr_r slot_b/Image", f"load $fdt_addr_r slot_b/{fallback['dtb']}", ab_boot("b", 1),
        ]
        assert (ab_dir / "ota_att.flg").stat().st_size == 7
        assert run_ab(["ota_tryb.flg"], att="slot=b\n") == [
            "load $kernel_addr_r Image", f"load $fdt_addr_r {fallback['dtb']}", ab_boot("factory", 0),
        ]
        assert run_ab(["ota_tryb.flg"], att=None) == [
            "load $kernel_addr_r Image", f"load $fdt_addr_r {fallback['dtb']}", ab_boot("factory", 0),
        ]
        assert run_ab(["ota_curb.flg", "ota_trya.flg"], att="slot=a\n") == [
            "load $kernel_addr_r slot_b/Image", f"load $fdt_addr_r slot_b/{fallback['dtb']}", ab_boot("b", 0),
        ]
        assert run_ab(["ota_tryb.flg"], reason="charger") == [
            "load $kernel_addr_r Image", f"load $fdt_addr_r {fallback['dtb']}", ab_boot("factory", 0, reason="charger"),
        ]
        assert (ab_dir / "ota_att.flg").read_text() == "0"
        assert run_ab(["ota_curb.flg"], missing_path="slot_b/Image") == [
            "load $kernel_addr_r Image", f"load $fdt_addr_r {fallback['dtb']}", ab_boot("factory", 0),
        ]
        assert run_ab(["ota_curb.flg", "ota_trya.flg"], missing_path="Image") == [
            "save ota_att.flg", "load $kernel_addr_r slot_b/Image", f"load $fdt_addr_r slot_b/{fallback['dtb']}", ab_boot("b", 0),
        ]
        assert run_ab(["ota_curb.flg", "gizlet-migrate-v2.req"]) == [
            "load $kernel_addr_r slot_b/Image", f"load $fdt_addr_r slot_b/{fallback['dtb']}", ab_boot("b", 0, mig=True),
        ]
