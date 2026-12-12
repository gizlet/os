#!/usr/bin/env bun
// Print Worksheet: prints an A4 vocabulary worksheet with a picture for each
// word, through Gizlet OS's printing interface (`gizlet print`). It shows its
// progress on the screen's text console and ends when the job does.
//
//   worksheet.js                 print to the profile's default printer
//   worksheet.js --printer NAME  print to another printer
//   worksheet.js --out FILE      write the PDF only
import { deflateSync } from "node:zlib";
import { openSync, writeSync, writeFileSync, mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const A4 = [595.28, 841.89];
const WORDS = ["apple", "fish", "sun", "tree", "house", "cat"];
const zh = process.env.GIZLET_LANG === "zh-CN";

// --- Pictures: 120×120 RGB, drawn shape by shape. -------------------------

const SIZE = 120;
function canvas(bg) {
  const px = new Uint8Array(SIZE * SIZE * 3);
  for (let i = 0; i < SIZE * SIZE; i++) px.set(bg, i * 3);
  const fill = (inside, rgb) => {
    for (let y = 0; y < SIZE; y++)
      for (let x = 0; x < SIZE; x++)
        if (inside(x + 0.5, y + 0.5)) px.set(rgb, (y * SIZE + x) * 3);
  };
  return {
    px,
    ellipse: (cx, cy, rx, ry, rgb) => fill((x, y) => ((x - cx) / rx) ** 2 + ((y - cy) / ry) ** 2 <= 1, rgb),
    rect: (x0, y0, w, h, rgb) => fill((x, y) => x >= x0 && x < x0 + w && y >= y0 && y < y0 + h, rgb),
    // A convex polygon, its points in either winding.
    polygon: (points, rgb) =>
      fill((x, y) => {
        let sign = 0;
        for (let i = 0; i < points.length; i++) {
          const [ax, ay] = points[i], [bx, by] = points[(i + 1) % points.length];
          const side = Math.sign((bx - ax) * (y - ay) - (by - ay) * (x - ax));
          if (side !== 0 && sign !== 0 && side !== sign) return false;
          if (side !== 0) sign = side;
        }
        return true;
      }, rgb),
  };
}

const SKY = [232, 244, 252], GRASS = [120, 190, 90], WHITE = [255, 255, 255], INK = [40, 40, 46];
const PICTURES = {
  apple(c) {
    c.ellipse(48, 68, 30, 32, [214, 48, 49]);
    c.ellipse(72, 68, 30, 32, [214, 48, 49]);
    c.rect(58, 22, 5, 22, [110, 70, 40]);
    c.ellipse(76, 28, 14, 7, [70, 160, 70]);
    c.ellipse(46, 56, 7, 10, [240, 130, 130]);
  },
  fish(c) {
    c.ellipse(56, 60, 36, 22, [255, 150, 40]);
    c.polygon([[86, 60], [112, 38], [112, 82]], [255, 120, 20]);
    c.ellipse(36, 54, 5, 5, WHITE);
    c.ellipse(36, 54, 2.5, 2.5, INK);
    c.polygon([[52, 40], [70, 26], [72, 42]], [255, 120, 20]);
  },
  sun(c) {
    for (let i = 0; i < 12; i++) {
      const a = (i / 12) * 2 * Math.PI, b = a + 0.16, d = a - 0.16;
      c.polygon([[60 + 30 * Math.cos(d), 60 + 30 * Math.sin(d)], [60 + 54 * Math.cos(a), 60 + 54 * Math.sin(a)], [60 + 30 * Math.cos(b), 60 + 30 * Math.sin(b)]], [255, 180, 0]);
    }
    c.ellipse(60, 60, 32, 32, [255, 210, 40]);
    c.ellipse(49, 54, 4, 4, INK);
    c.ellipse(71, 54, 4, 4, INK);
    c.ellipse(60, 70, 12, 6, [230, 90, 40]);
    c.ellipse(60, 67, 12, 5, [255, 210, 40]);
  },
  tree(c) {
    c.rect(0, 96, SIZE, 24, GRASS);
    c.rect(52, 62, 16, 40, [130, 85, 50]);
    c.ellipse(60, 46, 34, 32, [60, 150, 70]);
    c.ellipse(40, 58, 20, 18, [70, 165, 80]);
    c.ellipse(80, 58, 20, 18, [70, 165, 80]);
    c.ellipse(48, 40, 5, 5, [214, 48, 49]);
    c.ellipse(74, 50, 5, 5, [214, 48, 49]);
  },
  house(c) {
    c.rect(0, 100, SIZE, 20, GRASS);
    c.rect(26, 56, 68, 46, [240, 220, 170]);
    c.polygon([[18, 60], [60, 22], [102, 60]], [190, 60, 50]);
    c.rect(52, 74, 16, 28, [130, 85, 50]);
    c.rect(32, 66, 14, 14, [120, 180, 230]);
    c.rect(74, 66, 14, 14, [120, 180, 230]);
  },
  cat(c) {
    c.polygon([[28, 46], [34, 14], [54, 34]], [150, 150, 160]);
    c.polygon([[92, 46], [86, 14], [66, 34]], [150, 150, 160]);
    c.ellipse(60, 64, 38, 34, [170, 170, 180]);
    c.ellipse(46, 58, 6, 7, [120, 200, 120]);
    c.ellipse(74, 58, 6, 7, [120, 200, 120]);
    c.ellipse(46, 58, 2, 6, INK);
    c.ellipse(74, 58, 2, 6, INK);
    c.polygon([[55, 72], [65, 72], [60, 78]], [240, 140, 160]);
    for (const dy of [-3, 3]) {
      c.rect(16, 78 + dy, 26, 1.5, INK);
      c.rect(78, 78 + dy, 26, 1.5, INK);
    }
  },
};

function picture(word) {
  const c = canvas(SKY);
  PICTURES[word](c);
  return c.px;
}

// --- A small PDF writer: Helvetica text, lines and RGB images. --------------

const n = (v) => (Math.round(v * 1000) / 1000).toString();
const esc = (s) => s.replace(/[\\()]/g, (m) => "\\" + m).replace(/[^\x20-\x7e]/g, "?");
const WIDTHS = [278,278,355,556,556,889,667,191,333,333,389,584,278,333,278,278,556,556,556,556,556,556,556,556,556,556,278,278,584,584,584,556,1015,667,667,722,722,667,611,778,722,278,500,667,556,833,722,778,667,778,722,667,611,722,667,944,667,667,611,278,278,278,469,556,333,556,556,500,556,556,278,556,556,222,222,500,222,833,556,556,556,556,333,500,278,556,500,722,500,500,500,334,260,334,584];
const width = (s, size, bold) => [...s].reduce((w, ch) => w + (WIDTHS[ch.charCodeAt(0) - 32] ?? 556), 0) * size / 1000 * (bold ? 1.06 : 1);

function pdf(pages, images, title) {
  const objects = [];
  const add = (body) => (objects.push(body), objects.length);
  const stream = (dict, data) => Buffer.concat([Buffer.from(`<< ${dict} /Length ${data.length} >>\nstream\n`), data, Buffer.from("\nendstream")]);
  add(null);
  add(null);
  const f1 = add(Buffer.from("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"));
  const f2 = add(Buffer.from("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>"));
  const imageIds = images.map((rgb) =>
    add(stream(`/Type /XObject /Subtype /Image /Width ${SIZE} /Height ${SIZE} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode`, deflateSync(rgb))));
  const xobjects = imageIds.map((id, i) => `/Im${i} ${id} 0 R`).join(" ");
  const kids = pages.map((ops) => {
    const content = add(stream("/Filter /FlateDecode", deflateSync(Buffer.from(ops))));
    return add(Buffer.from(`<< /Type /Page /Parent 2 0 R /MediaBox [0 0 ${n(A4[0])} ${n(A4[1])}] /Contents ${content} 0 R /Resources << /Font << /F1 ${f1} 0 R /F2 ${f2} 0 R >> /XObject << ${xobjects} >> >> >>`));
  });
  objects[0] = Buffer.from("<< /Type /Catalog /Pages 2 0 R >>");
  objects[1] = Buffer.from(`<< /Type /Pages /Kids [${kids.map((k) => `${k} 0 R`).join(" ")}] /Count ${kids.length} >>`);
  const info = add(Buffer.from(`<< /Title (${esc(title)}) /Producer (Gizlet OS Print Worksheet) >>`));
  const parts = [Buffer.from("%PDF-1.4\n%\xe2\xe3\xcf\xd3\n", "latin1")];
  let offset = parts[0].length;
  const offsets = objects.map((body, i) => {
    const chunk = Buffer.concat([Buffer.from(`${i + 1} 0 obj\n`), body, Buffer.from("\nendobj\n")]);
    parts.push(chunk);
    const at = offset;
    offset += chunk.length;
    return at;
  });
  const xref = [`xref\n0 ${objects.length + 1}\n0000000000 65535 f \n`, ...offsets.map((o) => `${String(o).padStart(10, "0")} 00000 n \n`)].join("");
  parts.push(Buffer.from(`${xref}trailer\n<< /Size ${objects.length + 1} /Root 1 0 R /Info ${info} 0 R >>\nstartxref\n${offset}\n%%EOF\n`));
  return Buffer.concat(parts);
}

function worksheet() {
  const [W, H] = A4;
  const ops = [];
  const op = (s) => ops.push(s);
  const text = (x, y, size, bold, s, gray = 0.13) => op(`${gray} g BT /${bold ? "F2" : "F1"} ${n(size)} Tf ${n(x)} ${n(y)} Td (${esc(s)}) Tj ET`);
  const line = (x1, y1, x2, y2, w, gray, dash) => op(`q ${gray} G ${n(w)} w ${dash ? "[4 3] 0 d " : ""}${n(x1)} ${n(y1)} m ${n(x2)} ${n(y2)} l S Q`);
  const margin = 42;
  text(margin, H - 70, 26, true, "My First Words");
  text(margin, H - 92, 11, false, "Look at each picture. Say the word, trace it, then write it twice.", 0.35);
  text(margin, H - 124, 12, false, "Name");
  line(margin + 38, H - 126, margin + 250, H - 126, 0.8, 0.3, false);
  text(margin + 280, H - 124, 12, false, "Date");
  line(margin + 312, H - 126, W - margin, H - 126, 0.8, 0.3, false);
  const cols = 2, rows = 3;
  const top = H - 150, cardW = (W - 2 * margin - 18) / cols, cardH = (top - 70) / rows;
  WORDS.forEach((word, i) => {
    const col = i % cols, row = Math.floor(i / cols);
    const x = margin + col * (cardW + 18), y = top - (row + 1) * cardH + 10;
    op(`q 0.75 G 1 w ${n(x)} ${n(y)} ${n(cardW)} ${n(cardH - 14)} re S Q`);
    op(`q 96 0 0 96 ${n(x + 12)} ${n(y + cardH - 122)} cm /Im${i} Do Q`);
    const label = word[0].toUpperCase() + word.slice(1);
    text(x + 122, y + cardH - 56, 26, true, label);
    text(x + 122, y + cardH - 86, 22, false, word, 0.78);
    // Two handwriting rows: a baseline, a dashed midline and a top line.
    for (let k = 0; k < 2; k++) {
      const base = y + 14 + k * 36;
      line(x + 12, base + 26, x + cardW - 12, base + 26, 0.5, 0.7, false);
      line(x + 12, base + 13, x + cardW - 12, base + 13, 0.5, 0.6, true);
      line(x + 12, base, x + cardW - 12, base, 0.9, 0.35, false);
    }
  });
  const footer = "Printed from Gizlet OS";
  text((W - width(footer, 9, false)) / 2, 30, 9, false, footer, 0.5);
  return pdf([ops.join("\n")], WORDS.map(picture), "My First Words worksheet");
}

// --- Printing. --------------------------------------------------------------

const screen = (() => {
  try {
    return openSync("/dev/tty0", "w");
  } catch {
    return null;
  }
})();
function say(line) {
  console.log(line);
  if (screen !== null) {
    try {
      writeSync(screen, line + "\n");
    } catch {}
  }
}

const gizlet = process.env.GIZLET_CLI || "gizlet";
function cli(...args) {
  const result = Bun.spawnSync([gizlet, "print", ...args], { stdout: "pipe", stderr: "pipe" });
  return { ok: result.exitCode === 0, out: result.stdout.toString(), err: result.stderr.toString().trim() };
}

const args = process.argv.slice(2);
const option = (name) => {
  const at = args.indexOf(name);
  return at >= 0 ? args[at + 1] : undefined;
};
const data = worksheet();
const out = option("--out");
if (out) {
  writeFileSync(out, data);
  say(`wrote ${out}: ${data.length} bytes`);
  process.exit(0);
}

const STATES = {
  pending: zh ? "等待打印机" : "Waiting for the printer",
  processing: zh ? "正在打印" : "Printing",
  completed: zh ? "打印完成" : "Printed",
  canceled: zh ? "已取消" : "Canceled",
  aborted: zh ? "打印失败" : "Failed",
};
if (screen !== null) writeSync(screen, "\x1b[2J\x1b[H");
say(zh ? "单词练习纸" : "Print Worksheet");
const file = join(mkdtempSync(join(tmpdir(), "worksheet-")), "worksheet.pdf");
writeFileSync(file, data);
const submit = ["submit", file, "--title", "My First Words worksheet", "--media", "iso_a4_210x297mm", "--json"];
const printer = option("--printer");
if (printer) submit.push("--printer", printer);
const sent = cli(...submit);
if (!sent.ok) {
  say((zh ? "无法打印：" : "Cannot print: ") + sent.err.replace(/^gizlet: /, ""));
  await Bun.sleep(5000);
  process.exit(1);
}
let job = JSON.parse(sent.out);
say(`${zh ? "打印机" : "Printer"}: ${job.printer}  ${zh ? "任务" : "job"} ${job.id}`);
let last = "";
for (;;) {
  const status = cli("status", String(job.id), "--json");
  if (status.ok) job = JSON.parse(status.out);
  let line = STATES[job.state] ?? job.state;
  if (job.status && !["ready", "printing"].includes(job.status)) line += ` (${job.status})`;
  if (job.state === "processing" && job.pages?.[1]) line += ` ${job.pages[0]}/${job.pages[1]}`;
  if (line !== last) {
    say(line);
    last = line;
  }
  if (["completed", "canceled", "aborted"].includes(job.state)) break;
  await Bun.sleep(1000);
}
if (job.state === "completed") say(`${zh ? "用时" : "Took"} ${job.done_after?.toFixed(1)} s`);
else if (job.message) say(job.message);
await Bun.sleep(3000);
process.exit(job.state === "completed" ? 0 : 1);
