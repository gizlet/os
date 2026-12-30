"""The print suite."""

import json
from pathlib import Path
import subprocess

import card

from .guest import PROMPT, boot, expect_lines, free_port, guest_json, job_until, mount_test_tools, send
from .packages import gzl, test_bun_runtime_gzl


def check_printing(private, kernel, root, work):
    """Prints over QEMU's user network to two printers this test runs: an IPP
    Everywhere printer that reads only PWG raster and an AirPrint printer that
    reads only Apple raster. Adds both by address, prints the test page and,
    from the installed Print Worksheet app, its worksheet. Then the printer runs
    out of paper and gets it back, a job is canceled while the printer prints
    it, and a job waits for a printer that is off, through a restart, until it is back."""
    import ipp_printer  # Only the print suite declares it and the worksheet.

    everywhere = ipp_printer.Printer(free_port(), "Everywhere", "image/pwg-raster").start()
    airprint = ipp_printer.Printer(free_port(), "AirPrint", "image/urf").start()
    example = Path(__file__).resolve().parents[5] / "examples" / "print-worksheet"
    manifest = json.loads((example / "manifest.json").read_text())
    worksheet = gzl({"manifest.json": ((example / "manifest.json").read_bytes(), 0o644),
                     manifest["entry"]: ((example / "worksheet.js").read_bytes(), 0o755)})
    bun_runtime = test_bun_runtime_gzl(work)
    a4 = [(2480, 3508, 24, 300)]
    with boot(private, kernel, root, ssh_port=free_port()) as console:
        console.expect(PROMPT)
        expect_lines(console, "test ! -e /usr/bin/bun && echo no-rootfs-bun", b"no-rootfs-bun")
        mount_test_tools(console)
        console.command("ip addr add 10.0.2.15/24 dev eth0 && ip link set eth0 up")
        console.enter("test -f /data/device/runtime/1/lib/libpdfium.so && echo pdfium-ok")
        console.expect(b"\r\npdfium-ok\r\n")
        console.expect(PROMPT)
        console.enter(f"gizlet print add ipp://10.0.2.2:{everywhere.port}/ipp/print")
        console.expect(f"\r\nadded Everywhere at ipp://10.0.2.2:{everywhere.port}/ipp/print\r\n".encode())
        console.expect(PROMPT)
        console.enter(f"gizlet print add ipp://10.0.2.2:{airprint.port}/ipp/print --name AirPrint")
        console.expect(b"\r\nadded AirPrint at ")
        console.expect(PROMPT)
        # The first printer added is the profile's default.
        console.enter("gizlet print default; gizlet print printers")
        console.expect(b"\r\nEverywhere\r\n")
        console.expect(b"Everywhere\tready\t")
        console.expect(PROMPT)
        # The test page, drawn by PDFium as PWG raster.
        status, report = guest_json(console, "gizlet print test-page --wait --json")
        assert status == 0 and report["state"] == "completed", report
        assert ipp_printer.raster_pages(everywhere.jobs[1]["document"]) == a4
        assert everywhere.jobs[1]["attributes"]["media"] == ["iso_a4_210x297mm"]
        print(f"test page: sent after {report['sent_after']:.1f} s, printed after {report['done_after']:.1f} s, "
              f"worker peak {report['worker_peak_kib']} KiB")
        # An app prints the worksheet with pictures through the same interface, using Schema 3 runner `gizlet/runtime-bunjs`.
        send(console, bun_runtime, "/tmp/runtime-bunjs.gzl")
        console.command("gizlet install /tmp/runtime-bunjs.gzl && "
                        "printf '{\"repo\":\"github.com/gizlet/runtime-bunjs\"}\\n' > "
                        "/data/device/packages/runtimes/io.gizlet.runtime-bunjs/origin.json")
        send(console, worksheet, "/tmp/worksheet.gzl")
        console.command("gizlet install /tmp/worksheet.gzl")
        console.enter("gizlet run io.gizlet.print-worksheet --printer AirPrint; echo status-$?")
        # It exits with status 0 once its job has printed.
        console.expect(b"\r\nstatus-0\r\n", 600)
        console.expect(PROMPT)
        assert ipp_printer.raster_pages(airprint.jobs[1]["document"]) == a4
        assert airprint.jobs[1]["attributes"]["job-name"] == ["My First Words worksheet"]
        _, report = guest_json(console, "gizlet print status 2 --json")
        assert report["app"] == "io.gizlet.print-worksheet", report
        print(f"worksheet: sent after {report['sent_after']:.1f} s, printed after {report['done_after']:.1f} s, "
              f"worker peak {report['worker_peak_kib']} KiB")
        # Out of paper: the job waits and says why, and prints once there is paper.
        everywhere.reasons = ["media-empty-error"]
        status, report = guest_json(console, "gizlet print test-page --json")
        job = report["id"]
        job_until(console, job, lambda r: r["status"] == "out-of-paper", "reported the empty tray")
        console.enter("gizlet print printers")
        console.expect(b"Everywhere\tout-of-paper\t")
        console.expect(PROMPT)
        everywhere.reasons = []
        job_until(console, job, lambda r: r["state"] == "completed", "printed after the paper came back")
        # Canceled while the printer prints it: the printer cancels it too.
        everywhere.print_seconds = 300
        _, report = guest_json(console, "gizlet print test-page --json")
        job = report["id"]
        report = job_until(console, job, lambda r: r["printer_job"] is not None, "reached the printer")
        console.enter(f"gizlet print cancel {job}")
        console.expect(f"\r\ncanceled print job {job}\r\n".encode())
        console.expect(PROMPT)
        assert everywhere.canceled == [report["printer_job"]], everywhere.canceled
        # The answer to Print-Job is lost after the printer took the whole job: the
        # printer is asked for its jobs, and prints it once.
        everywhere.print_seconds = 1
        everywhere.drop_answers = 1
        _, report = guest_json(console, "gizlet print test-page --json")
        job = report["id"]
        job_until(console, job, lambda r: r["state"] == "completed", "printed after its answer was lost")
        copies = [j for j in everywhere.jobs.values() if j["user"].startswith(f"gizlet-{job}-")]
        assert len(copies) == 1, copies
        # The same with a printer that keeps no job history: the job may have
        # printed, so it is not sent again but ends asking to check the printer.
        everywhere.drop_answers = 1
        everywhere.history = False
        _, report = guest_json(console, "gizlet print test-page --json")
        job = report["id"]
        report = job_until(console, job, lambda r: r["state"] == "aborted", "ended unresolved")
        assert "check it" in report["message"], report
        copies = [j for j in everywhere.jobs.values() if j["user"].startswith(f"gizlet-{job}-")]
        assert len(copies) == 1, copies
        everywhere.history = True
        # The printer forgets the job whose answer was lost but lists others:
        # not finding it is no proof it did not print, so it is not sent again.
        everywhere.drop_answers = 1
        everywhere.forget_dropped = True
        _, report = guest_json(console, "gizlet print test-page --json")
        job = report["id"]
        report = job_until(console, job, lambda r: r["state"] == "aborted", "ended unresolved")
        assert "check it" in report["message"], report
        copies = [j for j in everywhere.jobs.values() if j["user"].startswith(f"gizlet-{job}-")]
        assert len(copies) == 1, copies
        everywhere.forget_dropped = False
        # Canceled while the printer has the whole job but has not answered yet:
        # the worker finds the job on the printer and cancels it there.
        everywhere.print_seconds = 300
        everywhere.answer_delay = 15
        _, report = guest_json(console, "gizlet print test-page --json")
        job = report["id"]
        received = len(everywhere.jobs)
        job_until(console, job, lambda r: r["uncertain"] and len(everywhere.jobs) > received, "reached the printer")
        remote = max(everywhere.jobs)
        console.enter(f"gizlet print cancel {job}")
        console.expect(f"\r\ncanceled print job {job}\r\n".encode(), 60)
        console.expect(PROMPT)
        assert remote in everywhere.canceled, everywhere.canceled
        # The worker stops after the printer took a job but before it answered:
        # the next worker finds the job there and does not send it again.
        everywhere.print_seconds = 1
        _, report = guest_json(console, "gizlet print test-page --json")
        job = report["id"]
        received = len(everywhere.jobs)
        job_until(console, job, lambda r: r["uncertain"] and len(everywhere.jobs) > received, "reached the printer")
        console.command("pkill -9 -f 'cli print worker'")
        everywhere.answer_delay = 0
        guest_json(console, "gizlet print test-page --wait --json")
        job_until(console, job, lambda r: r["state"] == "completed", "printed after its worker stopped")
        copies = [j for j in everywhere.jobs.values() if j["user"].startswith(f"gizlet-{job}-")]
        assert len(copies) == 1, copies
        # An IPP/1.1 printer is added and printed to in IPP/1.1.
        old = ipp_printer.Printer(free_port(), "Old", "image/urf", ipp1=True).start()
        console.enter(f"gizlet print add ipp://10.0.2.2:{old.port}/ipp/print")
        console.expect(b"\r\nadded Old at ")
        console.expect(PROMPT)
        status, report = guest_json(console, "gizlet print test-page Old --wait --json")
        assert status == 0 and report["state"] == "completed", report
        assert old.versions == {(1, 1)} and ipp_printer.raster_pages(old.jobs[1]["document"]) == a4, old.versions
        old.stop()
        # A printer that is off: the job waits as offline, through a restart,
        # and prints once the printer is back.
        airprint.stop()
        _, report = guest_json(console, "gizlet print test-page AirPrint --json")
        job = report["id"]
        report = job_until(console, job, lambda r: r["status"] == "offline", "reported the printer offline")
        assert report["state"] == "pending", report
        console.stop()
    with boot(private, kernel, root, ssh_port=free_port()) as console:
        console.expect(PROMPT)
        console.command("ip addr add 10.0.2.15/24 dev eth0 && ip link set eth0 up")
        # Without a clock of its own the device starts each boot from the same
        # time, so a retry set late in the last boot lies ahead. Set it back
        # further: the job is tried at once, not when the clock gets there.
        console.command("date -s @$(($(date +%s) - 600)) >/dev/null")
        airprint.start()
        job_until(console, job, lambda r: r["state"] == "completed", "printed once the printer was back after a restart")
        console.enter("gizlet print jobs --all")
        console.expect(f"\r\n{job}\tAirPrint\tcompleted\tGizlet OS test page\r\n".encode())
        console.expect(PROMPT)
        # The printer received it once.
        assert len(airprint.jobs) == 2, airprint.jobs.keys()
        console.stop()
    everywhere.stop()
    airprint.stop()
    print("prints to IPP Everywhere and AirPrint raster printers, reports and recovers from faults, cancels and retries")


def print_scenarios(image, kernel_name, flash, flash_card, work):
    """Prints on a card written as flash.sh writes it, apart from the other
    scenarios so each test stays within its time on a slow runner."""
    parts, signature = card.partitions(image)
    root = f"PARTUUID={signature:08x}-{parts['root'][0]:02x}"
    kernel = work / "kernel"
    subprocess.run(["mcopy", "-i", f"{image}@@{parts['boot'][1]}", "::" + kernel_name, kernel], check=True)
    private = work / "private.img"
    subprocess.run(["bash", flash_card, flash, image, private, str(4 << 30)], check=True)
    check_printing(private, kernel, root, work)
