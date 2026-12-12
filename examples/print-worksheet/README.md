# Print Worksheet

Print Worksheet is a test app for Gizlet OS printing. It draws an A4 vocabulary worksheet for six words, each with a picture, tracing text and handwriting lines. The app prints it through `gizlet print` to the current profile's default printer and shows the job's progress on the text console. It exits when the job ends, with status 0 if the page printed.

It declares [`gizlet/runtime-bunjs`](https://github.com/gizlet/runtime-bunjs) (`io.gizlet.runtime-bunjs`) as its Schema 3 runner (`"runner": "github.com/gizlet/runtime-bunjs"`), which executes [worksheet.js](worksheet.js) to write the PDF itself with Helvetica text and compressed RGB pictures. A printer that reads only raster receives pages that runtime 1's PDFium has drawn.

## Build and install

```sh
python3 -I examples/print-worksheet/package.py dist
ssh root@gizlet.local gizlet store install github.com/gizlet/runtime-bunjs
scp dist/io.gizlet.print-worksheet-0.1.0-aarch64-unknown-linux-gnu-lite.gzl root@gizlet.local:/home/
ssh root@gizlet.local gizlet install /home/io.gizlet.print-worksheet-0.1.0-aarch64-unknown-linux-gnu-lite.gzl
```

Open **Print Worksheet** from Apps, or run it over SSH:

| Command | Does |
| --- | --- |
| `gizlet run io.gizlet.print-worksheet` | Prints to the profile's default printer and follows the job |
| `gizlet run io.gizlet.print-worksheet --printer NAME` | Prints to another printer added in Settings |
| `gizlet run io.gizlet.print-worksheet --out /home/worksheet.pdf` | Writes the PDF without printing |

On a computer, run `bun worksheet.js --out worksheet.pdf` to see the page. Set `GIZLET_CLI` to the launcher's `gizlet-cli` to print through a computer's queue.

| File | Holds |
| --- | --- |
| [manifest.json](manifest.json) | The package manifest: schema 3 app `io.gizlet.print-worksheet` using `github.com/gizlet/runtime-bunjs` |
| [worksheet.js](worksheet.js) | The pictures, the PDF writer, and the printing and progress display |
| [package.py](package.py) | Packs the `.gzl` with its `CHECKSUMS` |
