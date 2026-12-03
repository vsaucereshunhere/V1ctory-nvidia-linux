# victory-linux-nvidia

A runtime that runs the executable of an Xbox Series X|S title, using game files
you supply, on Linux with NVIDIA RTX graphics cards, through Wine and
vkd3d-proton. It is experimental.

This repository contains no game files and no game assets. You need a copy of a
title you own, dumped from your own console.

## Background

This is a fork of dfmbrollins' victory-linux-nvidia, which builds on the VIctory
runtime and on cool_fox. The changes here are aimed at 8 GB cards, at the Linux
and Wine setup, and at the frame-time work on the submitting thread. Credit for
the earlier work belongs to its authors; the history is kept.

## What is here

- `crates/` and `apps/`: the Rust runtime (`victory-*` crates), cross-built for
  Windows (`victory.exe`) on Linux.
- `linux/`: the launch scripts (`start.sh`, `play.sh`), the patched Wine server
  build (`build-wineserver.sh`, `wine/`), developer tools (`tools/`), and
  `TESTER-README.txt`, the instructions for running a build.
- `xtask/`: the asset-policy check (`cargo xtask policy`).

## Build

You need Rust (the toolchain is pinned in `rust-toolchain.toml`), `cargo-xwin`,
clang and lld. Build the Windows executable with the paths remapped, so that no
home folder is inside it:

    CARGO_ENCODED_RUSTFLAGS="$(printf '%s\x1f%s' \
      "--remap-path-prefix=$PWD=/src/victory-linux-nvidia" \
      "--remap-path-prefix=$HOME=/build")" \
      cargo xwin build --release --locked -p victory --target x86_64-pc-windows-msvc

The vkd3d-proton DLLs are not built here. Use the upstream vkd3d-proton build, or
see `linux/TESTER-README.txt`.

## Run

See `linux/TESTER-README.txt` for requirements, the first-run steps, and the
settings. Running it needs Wine 10 or newer, winetricks, an NVIDIA RTX card with
a recent driver, DXVK's `dxgi.dll` (64-bit), and your own dump of the title.

## Licence

GPL-3.0-or-later (see `LICENSE`). Other components keep their own licences;
vkd3d-proton is LGPL-2.1.
