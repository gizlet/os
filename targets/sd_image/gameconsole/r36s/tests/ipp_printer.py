"""A network printer for the QEMU test: just enough IPP to stand in for an
IPP Everywhere or AirPrint printer that reads only raster, and to report the
states a real one reports.

The guest reaches it through QEMU's user network at 10.0.2.2. Each job's
document is kept for the test to inspect, and the test sets the state
reasons (`media-empty-error`, ...) and how long a job takes to print.
"""

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import struct
import threading
import time

OK = 0x0000
NOT_FOUND = 0x0406
NOT_POSSIBLE = 0x0404
BAD_REQUEST = 0x0400

INTEGER, BOOLEAN, ENUM = 0x21, 0x22, 0x23
RESOLUTION, RANGE = 0x32, 0x33
TEXT, NAME, KEYWORD, URI, CHARSET, LANGUAGE, MIME = 0x41, 0x42, 0x44, 0x45, 0x47, 0x48, 0x49


def decode(data):
    """Returns the version, the operation, the request ID, the attributes by name and the document after them."""
    version = (data[0], data[1])
    operation = struct.unpack_from(">H", data, 2)[0]
    request_id = struct.unpack_from(">I", data, 4)[0]
    at, attributes, name = 8, {}, None
    while True:
        tag = data[at]
        at += 1
        if tag == 0x03:
            break
        if tag < 0x10:
            continue
        length = struct.unpack_from(">H", data, at)[0]
        at += 2
        if length:
            name = data[at:at + length].decode()
        at += length
        length = struct.unpack_from(">H", data, at)[0]
        at += 2
        raw = data[at:at + length]
        at += length
        value = struct.unpack(">i", raw)[0] if tag in (INTEGER, ENUM) and length == 4 else raw.decode(errors="replace")
        attributes.setdefault(name, []).append(value)
    return version, operation, request_id, attributes, data[at:]


def encode(status, request_id, groups):
    """groups: [(group tag, [(value tag, name, [values])])]."""
    out = bytearray(struct.pack(">BBHI", 2, 0, status, request_id))
    for group, attributes in groups:
        out.append(group)
        for tag, name, values in attributes:
            for index, value in enumerate(values):
                out.append(tag)
                label = name.encode() if index == 0 else b""
                out += struct.pack(">H", len(label)) + label
                if tag in (INTEGER, ENUM):
                    raw = struct.pack(">i", value)
                elif tag == BOOLEAN:
                    raw = bytes([1 if value else 0])
                elif tag == RESOLUTION:
                    raw = struct.pack(">iiB", value, value, 3)
                elif tag == RANGE:
                    raw = struct.pack(">ii", *value)
                else:
                    raw = str(value).encode()
                out += struct.pack(">H", len(raw)) + raw
    out.append(0x03)
    return bytes(out)


class Printer:
    """A printer at http://127.0.0.1:PORT/ipp/print reading `fmt`: `image/pwg-raster` or `image/urf`."""

    def __init__(self, port, name, fmt, print_seconds=1.0, ipp1=False):
        self.port, self.name, self.fmt = port, name, fmt
        self.print_seconds = print_seconds
        # An IPP/1.1 printer refuses requests of version 2.0.
        self.ipp1 = ipp1
        # Print-Job requests to accept without answering, as when Wi-Fi drops the answer.
        self.drop_answers = 0
        # Seconds to keep the answer to a Print-Job after accepting the job.
        self.answer_delay = 0
        # Whether Get-Jobs lists the jobs; some printers forget them once printed.
        self.history = True
        # Whether a job whose answer was dropped is forgotten, while others stay listed.
        self.forget_dropped = False
        self.forgotten = set()
        self.reasons = []
        self.jobs = {}
        self.canceled = []
        self.versions = set()
        self.lock = threading.Lock()
        self.server = None

    def start(self):
        printer = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *args):
                pass

            def do_POST(self):
                if self.headers.get("Transfer-Encoding", "").lower() == "chunked":
                    body = bytearray()
                    while True:
                        size = int(self.rfile.readline().split(b";")[0], 16)
                        if size == 0:
                            self.rfile.readline()
                            break
                        body += self.rfile.read(size)
                        self.rfile.readline()
                else:
                    body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
                answer = printer.handle(bytes(body))
                if answer is None:
                    # Hang up without an answer.
                    self.close_connection = True
                    return
                self.send_response(200)
                self.send_header("Content-Type", "application/ipp")
                self.send_header("Content-Length", str(len(answer)))
                self.end_headers()
                self.wfile.write(answer)

        self.server = ThreadingHTTPServer(("127.0.0.1", self.port), Handler)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        return self

    def stop(self):
        self.server.shutdown()
        self.server.server_close()
        self.server = None

    def state(self):
        if any(r.endswith("-error") for r in self.reasons):
            return 5
        with self.lock:
            busy = any(j["state"] == 5 for j in self.jobs.values())
        return 4 if busy else 3

    def advance(self):
        """Finishes the jobs whose time has come, unless an error stops the printer."""
        stopped = self.state() == 5
        with self.lock:
            for job in self.jobs.values():
                if job["state"] == 5 and not stopped and time.monotonic() >= job["done_at"]:
                    job["state"] = 9
                elif job["state"] == 5 and stopped:
                    job["done_at"] = max(job["done_at"], time.monotonic() + self.print_seconds)

    def attributes(self):
        urf = ["V1.4", "CP1", "W8", "SRGB24", "RS300", "DM1", "IS1", "MT1"]
        return [
            (TEXT, "printer-info", [self.name]),
            (TEXT, "printer-make-and-model", [f"Gizlet Test {self.name}"]),
            (URI, "printer-uuid", [f"urn:uuid:00000000-0000-0000-0000-{self.port:012d}"]),
            (ENUM, "printer-state", [self.state()]),
            (KEYWORD, "printer-state-reasons", self.reasons or ["none"]),
            (TEXT, "printer-state-message", ["Out of paper" if "media-empty-error" in self.reasons else ""]),
            (MIME, "document-format-supported", ["application/octet-stream", "image/jpeg", self.fmt]),
            (KEYWORD, "media-supported", ["iso_a4_210x297mm", "na_letter_8.5x11in"]),
            (KEYWORD, "media-default", ["iso_a4_210x297mm"]),
            (KEYWORD, "print-color-mode-supported", ["monochrome", "color"]),
            (KEYWORD, "sides-supported", ["one-sided", "two-sided-long-edge", "two-sided-short-edge"]),
            (KEYWORD, "urf-supported", urf if self.fmt == "image/urf" else ["none"]),
            (RESOLUTION, "pwg-raster-document-resolution-supported", [300]),
            (KEYWORD, "pwg-raster-document-type-supported", ["sgray_8", "srgb_8"]),
            (KEYWORD, "pwg-raster-document-sheet-back", ["rotated"]),
            (RANGE, "copies-supported", [(1, 99)]),
        ]

    def job_attributes(self, job_id):
        job = self.jobs[job_id]
        reasons = {5: ["job-printing"], 7: ["job-canceled-by-user"], 9: ["job-completed-successfully"]}[job["state"]]
        if job["state"] == 5 and self.state() == 5:
            reasons = ["printer-stopped"]
        return [(INTEGER, "job-id", [job_id]), (URI, "job-uri", [f"ipp://10.0.2.2:{self.port}/jobs/{job_id}"]),
                (ENUM, "job-state", [job["state"]]), (KEYWORD, "job-state-reasons", reasons)]

    def handle(self, body):
        self.advance()
        version, operation, request_id, attributes, document = decode(body)
        operation_group = (0x01, [(CHARSET, "attributes-charset", ["utf-8"]), (LANGUAGE, "attributes-natural-language", ["en"])])
        if self.ipp1 and version[0] != 1:
            return encode(0x0503, request_id, [operation_group])
        self.versions.add(version)
        if operation == 0x000B:
            return encode(OK, request_id, [operation_group, (0x04, self.attributes())])
        if operation == 0x0002:
            fmt = attributes.get("document-format", [""])[0]
            if fmt != self.fmt:
                return encode(0x040A, request_id, [operation_group])
            with self.lock:
                job_id = len(self.jobs) + 1
                self.jobs[job_id] = {"state": 5, "document": document, "format": fmt, "attributes": attributes,
                                     "user": attributes.get("requesting-user-name", [""])[0],
                                     "done_at": time.monotonic() + self.print_seconds}
                if self.drop_answers > 0:
                    self.drop_answers -= 1
                    if self.forget_dropped:
                        self.forgotten.add(job_id)
                    return None
            time.sleep(self.answer_delay)
            return encode(OK, request_id, [operation_group, (0x02, self.job_attributes(job_id))])
        if operation == 0x000A:
            with self.lock:
                groups = [(0x02, [(INTEGER, "job-id", [job_id]), (NAME, "job-originating-user-name", [job["user"]])])
                          for job_id, job in self.jobs.items() if self.history and job_id not in self.forgotten]
            return encode(OK, request_id, [operation_group, *groups])
        job_id = attributes.get("job-id", [0])[0]
        if job_id not in self.jobs:
            return encode(NOT_FOUND, request_id, [operation_group])
        # Like many printers, it keeps a job to the user who sent it.
        if attributes.get("requesting-user-name", [""])[0] != self.jobs[job_id]["user"]:
            return encode(0x0401, request_id, [operation_group])
        if operation == 0x0009:
            return encode(OK, request_id, [operation_group, (0x02, self.job_attributes(job_id))])
        if operation == 0x0008:
            with self.lock:
                if self.jobs[job_id]["state"] != 5:
                    return encode(NOT_POSSIBLE, request_id, [operation_group])
                self.jobs[job_id]["state"] = 7
                self.canceled.append(job_id)
            return encode(OK, request_id, [operation_group])
        return encode(BAD_REQUEST, request_id, [operation_group])


def raster_pages(data):
    """The pages of a PWG or Apple raster stream: (width, height, bits a pixel, dpi) for each."""
    pages = []
    if data.startswith(b"UNIRAST\0"):
        at = 12
        while at < len(data):
            bits = data[at]
            width, height, dpi = struct.unpack_from(">III", data, at + 12)
            at = skip_lines(data, at + 32, width, height, bits // 8)
            pages.append((width, height, bits, dpi))
    elif data.startswith(b"RaS2"):
        at = 4
        while at < len(data):
            header = data[at:at + 1796]
            assert header.startswith(b"PwgRaster\0"), "bad PWG page header"
            dpi = struct.unpack_from(">I", header, 276)[0]
            width, height = struct.unpack_from(">II", header, 372)
            bits = struct.unpack_from(">I", header, 388)[0]
            at = skip_lines(data, at + 1796, width, height, bits // 8)
            pages.append((width, height, bits, dpi))
    else:
        raise AssertionError(f"not a raster stream: {data[:8]!r}")
    return pages


def skip_lines(data, at, width, height, pixel):
    """Reads past a page's compressed lines and checks every one is whole."""
    rows = 0
    while rows < height:
        rows += data[at] + 1
        at += 1
        filled = 0
        while filled < width:
            n = data[at]
            at += 1
            if n < 128:
                filled += n + 1
                at += pixel
            else:
                filled += 257 - n
                at += (257 - n) * pixel
        assert filled == width, "a run crosses the end of a line"
    assert rows == height, "repeated lines cross the end of the page"
    return at
