# Livre

## Download

Grab `Livre-<version>-windows-x64.exe` from the [Releases](../../releases) page and run it: it is a single
self-contained file, with no installer and no runtime to install (Windows 10/11, 64-bit). Windows SmartScreen may warn
about an unsigned app the first time: choose *More info → Run anyway*.

A native Windows EPUB + PDF reader in pure Rust (Slint). See [spec.md](spec.md) for the plan and [CLAUDE.md](CLAUDE.md) for a compact project summary.

## Build & run

Requires Rust (stable, via rustup) and the Visual Studio C++ Build Tools.

```powershell
.\dev.ps1 run            # debug build (wraps cargo with the VS Build Tools env)
.\dev.ps1 run --release  # optimized build
```

Data lives in `%LOCALAPPDATA%\Livre` (settings, logs, imported books). Set `LIVRE_DATA_DIR` to use another folder.

## Checks

```powershell
.\dev.ps1 fmt --all '--' --check
.\dev.ps1 clippy --workspace --all-targets '--' -D warnings
.\dev.ps1 test --workspace
```

## Releasing

Every release is one `livre.exe`: the C runtime is linked statically (`.cargo/config.toml`), and the icon and version
info are embedded by `crates/livre-app/build.rs` (icon drawn by `assets/make_icon.py`).

1. Bump `version` in the root `Cargo.toml`.
2. Tag and push: `git tag v0.1.0` then `git push origin v0.1.0`.
3. `.github/workflows/release.yml` tests, builds `Livre-v0.1.0-windows-x64.exe` plus `SHA256SUMS.txt`, and publishes a
   GitHub Release with generated notes. Tags with a hyphen (`v0.2.0-beta.1`) become pre-releases.
   Running the workflow manually builds the exe as a downloadable artifact without releasing.
