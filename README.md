# Livre

A native EPUB + PDF reader for **Windows and Linux**, in pure Rust (Slint). See [spec.md](spec.md) for the plan and
[CLAUDE.md](CLAUDE.md) for a compact project summary.

## Download

Get the latest build from the [Releases](../../releases) page.

**Windows 10/11 (64-bit):** download `Livre.exe` and run it. It is a single self-contained file:
no installer, no runtime to install. The first time, Windows SmartScreen may warn about an unsigned app: choose
*More info → Run anyway*.

**Linux (x86-64, Wayland or X11):** download `Livre-<version>-linux-x64.tar.gz`, then:

```sh
tar xzf Livre-*-linux-x64.tar.gz
cd Livre-*-linux-x64
./install.sh            # installs for your user only (~/.local), no root needed
```

Livre then appears in your app launcher and opens EPUB and PDF files. Remove it with `./install.sh --uninstall`. You can
also skip installing and run `./livre` directly.

## Updating

From version 0.3.0 on, Livre updates itself: **Settings → Updates**. It looks for a new version when it starts (you can
turn that off) and downloads it only when you click *Update*. Older versions need one last manual download from the
Releases page.

## Voices

Read Aloud can use natural voices that run on your computer. Livre downloads them when you choose one: the
[Piper](https://github.com/rhasspy/piper) engine (MIT, with espeak-ng, GPL-3.0) and voices from
[piper-voices](https://huggingface.co/rhasspy/piper-voices): Kristin, Norman and
Cori (public domain, LibriVox).

## Free books and covers

Free Books are from [Project Gutenberg](https://www.gutenberg.org): in the public domain in the US; elsewhere, check your
country's rules. Covers for books that come without one are from [Open Library](https://openlibrary.org), which Livre asks
by title and author. Settings → Covers turns that off.
Textbooks are from [OpenStax](https://openstax.org), and a few programming books from their authors on GitHub, under
Creative Commons licences (mostly for non-commercial use).

## Build & run

You need Rust (stable, via [rustup](https://rustup.rs)). The version is pinned by `rust-toolchain.toml`.

**Linux:** just a C compiler (`gcc`/`clang`, for the bundled SQLite). No `-dev` packages are needed: Wayland, X11 and
fontconfig are loaded at runtime.

```sh
cargo run                      # debug build
cargo run --release            # optimized build
./packaging/linux/install.sh   # after `cargo build --release`: install it into your app launcher
```

**Windows:** you also need the Visual Studio C++ Build Tools. `dev.ps1` runs cargo inside the Build Tools environment:

```powershell
.\dev.ps1 run            # debug build
.\dev.ps1 run --release  # optimized build
```

**The Windows exe, built from Linux** (cross-compiling with [cargo-xwin](https://github.com/rust-cross/cargo-xwin);
needs `clang`, `lld` and `llvm`):

```sh
rustup target add x86_64-pc-windows-msvc
cargo install --locked cargo-xwin
cargo xwin build --release -p livre-app --target x86_64-pc-windows-msvc
# → target/x86_64-pc-windows-msvc/release/livre.exe
```

Data (settings, logs, imported books) lives in `%LOCALAPPDATA%\Livre` on Windows and `~/.local/share/livre` on Linux.
Set `LIVRE_DATA_DIR` to use another folder.

## Checks

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

On Windows, use `.\dev.ps1` in place of `cargo`, and quote the separator: `.\dev.ps1 clippy --workspace --all-targets '--' -D warnings`.
CI runs all three on both Windows and Ubuntu.

## Releasing

1. Bump `version` in the root `Cargo.toml`.
2. Tag and push: `git tag v0.1.0` then `git push origin v0.1.0`.
3. `.github/workflows/release.yml` tests and builds on both OSes, then publishes one GitHub Release with
   `Livre.exe`, `Livre-v0.1.0-linux-x64.tar.gz` and `SHA256SUMS.txt`, plus generated notes. Tags with a
   hyphen (`v0.2.0-beta.1`) become pre-releases. Running the workflow by hand builds the packages as downloadable
   artifacts without releasing.

The Windows exe links the C runtime statically (`.cargo/config.toml`), and `crates/livre-app/build.rs` embeds its icon and
version info (the icon is drawn by `assets/make_icon.py`). The Linux binary links only glibc. It is built on Ubuntu 22.04
so it also runs on older distributions.
