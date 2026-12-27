# The branch `unitex`

This fork is the source of the LaTeX engine that [unitex](https://github.com/ZTL-UwU/unitex) runs in browsers. The branch `unitex` holds upstream's code and the changes below. `main` is upstream's and has none of them. For everything else, use [realtime-tex](https://github.com/HenryXiaoYang/realtime-tex) itself.

## What it changes

- **WebAssembly.** The core also builds for `wasm32-wasip1`, where there are no threads, processes and pipes. Natively it works as before.
- **Memory.** Pages stay packed, and equal tables of a capture are kept once. This applies everywhere, because a long document in a browser tab has little memory.
- **Two bugs.** A macro parameter such as `#1` in `\newtheorem{#1}{#2}` is no longer taken for the name of an environment. A saved box, such as an image with `trim, clip`, is reported as something that the display list cannot show, instead of being sent as a black rectangle.
- **More edits stay live.** The comparison with the full run leaves out what does not change a paragraph: how the preamble was expanded, counters of LaTeX's own maths families, and the form in which `\markboth` was given. A split that is undone gives the paragraph back its place.
- **Missing files.** A file that an edit starts to input and that does not exist is TeX's error to report, and not an empty file. Once it is there, the live engine starts again if it brings definitions.

## How the core runs as WebAssembly

`crates/rtex-core/src/proc.rs` replaces `std::process`. As WebAssembly it calls the module `rtex` of its host, which has to provide `host_spawn`, `host_write`, `host_status`, `host_kill`, `host_limit`, `host_frame`, `host_len`, `host_take` and `host_idle`. That file describes each of them.

- The host runs the engines. One that waits for requests returns to the host at the next `\relax` instead of blocking on a read. This needs `RTEX_HOST` in its environment and a LuaTeX with `tex.host_wait`, which unitex adds.
- The loop of the live engine takes one step per `rtex_session_poll`, and a full run is a future that the same call continues.
- `rtex_alloc` and `rtex_dealloc` give the host room for strings. `rtex_memory` tells how much memory is in use.

Build it with:

    rustup target add wasm32-wasip1
    cargo build --release --package rtex-core --lib --target wasm32-wasip1

unitex builds both the core and LuaTeX with [tooling/rtex](https://github.com/ZTL-UwU/unitex/tree/main/tooling/rtex). The host's side is not finished yet.

## Taking over a new version of upstream

Update `main` from upstream, rebase `unitex` onto it, and tag what a release of unitex uses, so that its commit stays available. Then run upstream's checks: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --release -- -D warnings` and `cargo test --workspace`, with TeX Live and Biber.
