# Print Worksheet

Print Worksheet is a test app for Gizlet OS printing. It draws an A4 vocabulary worksheet for six words, each with a picture, tracing text and handwriting lines. The app prints it through `gizlet print` to the current profile's default printer and shows the job's progress on the text console. It exits when the job ends, with status 0 if the page printed.

It uses only what Gizlet OS provides: Bun at `/usr/bin/bun` runs [worksheet.js](worksheet.js), which writes the PDF itself, with Helvetica text and the pictures as compressed RGB images. A printer that reads only raster receives pages that runtime 1's PDFium has drawn.

## Build and install

```sh
python3 -I examples/print-worksheet/package.py dist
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
| [manifest.json](manifest.json) | The package manifest: schema 2 app `io.gizlet.print-worksheet` |
| [worksheet.js](worksheet.js) | The pictures, the PDF writer, and the printing and progress display |
| [package.py](package.py) | Packs the `.gzl` with its `CHECKSUMS` |
