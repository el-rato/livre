# Livre — Context (read this first; open spec.md only for the section you need)

**What:** a native EPUB + PDF reader for **Windows and Linux** in **pure Rust**. End goal: Apple Books–level polish (original design). Built in layers: usable MVP first, then polish.

## Locked decisions (don't re-ask)
- Platforms: **Windows 10/11 x64 + Linux x64 (Wayland & X11)**, one codebase (spec §3.4). Slint **winit backend only** (Qt
  backend off) + style pinned to `fluent` in build.rs, so both look the same. OS-specific code only behind `cfg(...)`.
- Look: fonts **Inter** (UI) + **Literata** (serif), static 400/600/700 TTFs embedded via `import` in `theme.slint`.
  Icons: **Lucide SVGs** in `assets/icons/` (ISC), listed in the `Icons` global, drawn with the `Icon` component
  (`source`, `size`, `tint`). Never use system-only fonts (Segoe, Georgia) or icon-font code points.
- UI: **Slint** (only `livre-app` depends on it). GPU: **wgpu** via Slint interop; page textures drawn with vello.
- EPUB: **our own layout engine** (html5ever → CSS-subset cascade → parley lines → paginate). No webview, no Blitz (fallback idea only).
- PDF: **hayro (pure Rust) first, pdfium-render fallback** behind a `PdfBackend` trait.
- Page turns: **slide** (M2) and **realistic curl** via a WGSL shader (M6).
- Reader UI: **immersive**: controls fade in on mouse move/tap and hide after 2 s.
- Library: **both** import (copied to `<data>/Library`; data = `%LOCALAPPDATA%\Livre` / `~/.local/share/livre`) and watched folders (`notify`). SQLite (`rusqlite` + FTS5).
- AI: **hybrid**. The offline WordNet dictionary always works; Claude API (user key in the OS keychain via `keyring`: Credential Manager / Secret Service) adds:
  word meaning in context, explain/simplify passage, spoiler-free "previously on" recap.
  Haiku 5.5 (`claude-haiku-5-5`) for quick tasks, Sonnet 5.5 (`claude-sonnet-5-5`) for recaps. Cache answers in SQLite.
- v1 features: highlights/notes/bookmarks, themes & typography, dictionary & search, TTS (`Speaker` trait: Windows SpeechSynthesis via windows-rs, Linux Speech Dispatcher).
- Later: reading stats + goals/streaks (M8). Deferred: collections, touch/pen, Ask-the-book, local LLM, sync.

- Release (`release.yml` on `v*` tags): Windows **one self-contained `livre.exe`** (static CRT, embedded icon/version);
  Linux **`Livre-<v>-linux-x64.tar.gz`** = one binary (links only glibc; built on ubuntu-22.04) + `packaging/linux/`
  `livre.desktop` + `install.sh` (per-user, ~/.local). Linux app id `livre` (Wayland app_id / X11 WM_CLASS, set in main.rs).
  Future deps (PDFium M3, WordNet M5) must be embedded or downloaded on first use (per platform), never shipped as loose files.

## Architecture rules
- Workspace crates: `livre-app` (bin, Slint) · `livre-core` (types, DB, library) · `livre-epub` · `livre-layout` · `livre-pdf` · `livre-render` (wgpu, shaders) · `livre-dict` · `livre-ai` · `livre-tts`.
- Format crates know nothing about the UI or the DB. EPUB and PDF share a `Document` trait (spec §3.2).
- Positions, highlights and bookmarks are stored as **Locators** (CFI / spine+offset; PDF page+rect), **never page numbers**.
- The UI thread never blocks: layout/render workers + tokio; results come back via `slint::invoke_from_event_loop`.

## Conventions
- Rust edition 2024, stable toolchain. `cargo fmt`, `clippy -D warnings`, tests per crate.
- Errors: `thiserror` in libraries, `anyhow` in the app. Logging: `tracing`.
- Animations 150–300 ms, ease-out or spring; no instant UI snaps (polish checklist, spec §13).

## Spec map (spec.md)
§2 tech table · §3 architecture/threads/platforms (§3.4) · §4 library UI · §5 EPUB reader, layout engine, CSS subset, themes · §6 PDF · §7 annotations · §8 dictionary/search/TTS · §9 AI · §10 stats · §11 DB schema · §12 milestones · §13 polish checklist · §15 open questions

## Dev environment (two machines)
- **Linux** (CachyOS, Hyprland/Wayland): plain `cargo run` / `cargo test --workspace` / `cargo clippy --workspace --all-targets -- -D warnings`.
  rustup lives in `~/.cargo/bin`. No -dev packages needed. Windows exe from here: `cargo xwin build --release -p livre-app
  --target x86_64-pc-windows-msvc` (cargo-xwin installed; uses system clang-cl/lld-link/llvm-rc). First full build ~4 min.
  Check a window's app id with `hyprctl clients`. Test the Ubuntu 22.04 CI build locally with docker (`ubuntu:22.04`).
- **Windows:** build via `.\dev.ps1 <cargo args>` (e.g. `.\dev.ps1 run`, `.\dev.ps1 test --workspace`). Plain `cargo` fails there:
  VS Community has link.exe but no CRT libs, so the script loads Build Tools' vcvars64; long paths overflow MAX_PATH, so the target dir is short.
  PowerShell eats a bare `--`: write `.\dev.ps1 clippy --workspace --all-targets '--' -D warnings`. Windows SDK 10.0.26100.
- Rust 1.100 stable on both. `LIVRE_DATA_DIR` overrides the data root for test runs.
- Slint widgets aren't in the accessibility tree and ignore background clicks: for UI checks, launch with a prepared
  data dir (settings.json, or book paths as CLI args to import them) and screenshot; clicking needs full-screen control.
- Sample books: `scratchpad/scripts/make_samples.py <outdir>` (EPUBs with/without PNG covers + a stub PDF).

## What exists (M0–M1)
- `livre-epub`: `read_metadata` → title, authors, language, cover bytes (EPUB 2 + 3 cover rules, href resolution). 5 tests.
- `livre-core` (18 tests):
  - `db`: SQLite (WAL), migrations via `user_version` (append-only `MIGRATIONS`); tables `books`, `watched_folders`.
  - `library::Library`: `import` (copies to Library/<Author>/<Title>.ext, numbered on clash), `index_in_place` (watched;
    fast path on unchanged path+size+mtime, follows moved files by hash), BLAKE3 dedupe, cover → 480×720 JPEG in `covers/<hash>.jpg`,
    `list(Query{search,sort,format})` (LIKE, escaped), `recently_added`, `continue_reading`, `mark_opened`, `prune_missing`,
    watched folder add/remove (removing forgets its books, never deletes files). `scan_folder`. PDFs: filename title, no cover yet (M3).
  - `watch::FolderWatcher`: notify debouncer (800 ms), reports book paths + extensionless paths (folders).
  - `Settings` still JSON (theme only).
- `livre-app` (4 tests): `library_ui.rs` owns the UI-thread `Library` + cover `Image` cache; workers open their own
  `Library` and call `refresh-requested` / `show-toast` via `invoke_from_event_loop`. Drag-and-drop via
  `slint::winit_030` window events (batched 150 ms). CLI args are imported. Window is centered/fitted to the monitor on launch.
- `ui/`: `theme.slint` (Theme tokens, embedded fonts, `Icons` = Lucide SVGs), `books.slint` (BookItem, BookCover w/ generated cloth cover + spine, BookCard w/ shared baseline + hover lift,
  BookGrid = absolute-positioned wrapping grid in a Flickable, BookRow), `components.slint` (`Icon`, SidebarItem, PrimaryButton, EmptyState, GhostButton, Segmented,
  SearchField), `pages.slint` (Home rows, Library w/ search/filter/sort, PdfPage, Settings w/ watched folders,
  ReaderPlaceholder), `app.slint` (overlays: reader, drop target, toast; Esc closes reader).

## Status
- [x] Planning: spec v0.1 written (2026-12-19)
- [x] M0 Skeleton (2026-12-20)
- [x] M1 Library (2026-12-20): clippy/fmt clean, 27 tests. Click-tested: grid, live search, "No matches", clear ✕,
      EPUB/PDF filter, Title sort, PDFs page, Esc closes reader, folder picker opens, watched folder startup sync + live
      add/delete. Fixed: card meta layout stretching, Settings/Home stretching (`alignment: start` on layouts in Flickables),
      window placement (fit after `winit_window().await` + 250 ms). **Not visually verified**: Settings after the fix,
      folder row + Remove, drag-drop, Add Books file dialog (tool can't type in file dialogs).
- Native dialogs: always `rfd::AsyncFileDialog` + `set_parent(window_handle())` via `slint::spawn_local`; a sync
  dialog inside a Slint callback stalls the event loop (Explorer stuck on "Working on it…").
- Gotchas: layouts inside a Flickable or a plain Rectangle stretch to fill → set `alignment: start`/explicit height.
  Screen-control screenshots mask other apps; use `app_screenshot` for unmasked Livre views. Polish idea: sort ignoring "The/A".
- [x] Cross-platform (2026-12-20): Linux support added (winit-only Slint, fluent style, app id + .desktop, XDG data dir,
      CI + release matrix windows/ubuntu-22.04). Linux build runs on Hyprland; Windows exe cross-built from Linux.
- [ ] M2 EPUB reader ← **next** · M3 PDF · M4 Annotations · M5 Dict/Search/TTS · M6 Curl · M7 AI · M8 Stats · M9 Ship

_Update the Status list and add new locked decisions here as work progresses. Keep this file short._
