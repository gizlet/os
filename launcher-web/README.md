# Launcher Store WASM demo

This is a browser build of the Store concept using the same `rayui` shell and immediate-mode components as the Launcher. It keeps the Launcher's platform order and uses the Store query shape from `launcher/src/store.rs`.

The catalog is fetched in the browser from `https://gizlet.io/api/v1/gizlets` for `aarch64-unknown-linux-gnu`, `lite`, `dev`, hosted and split packages. The Rust frame loop receives the JSON through a small Emscripten JavaScript library in `web/store.js`.

## Build

```sh
./build_web.sh
python3 -m http.server 4174 --directory web/dist
```

Open `http://127.0.0.1:4174/` in a browser. The page needs Emscripten's `emcc` and the Rust target `wasm32-unknown-emscripten`.

This is a focused browser demo. The full OS Launcher still has Linux device, filesystem, process and socket dependencies, so it is not compiled unchanged for the browser. The UI loop and Store interaction model here stay in Rust and rayui.
