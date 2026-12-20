# Livre — Context (read this first; open spec.md only for the section you need)

**What:** a native Windows EPUB + PDF reader in **pure Rust**. End goal: Apple Books–level polish (original design). Built in layers: usable MVP first, then polish.

## Locked decisions (don't re-ask)
- UI: **Slint** (only `livre-app` depends on it). GPU: **wgpu** via Slint interop; page textures drawn with vello.
- EPUB: **our own layout engine** (html5ever → CSS-subset cascade → parley lines → paginate). No webview, no Blitz (fallback idea only).
- PDF: **hayro (pure Rust) first, pdfium-render fallback** behind a `PdfBackend` trait.
- Page turns: **slide** and **curl** (default; user asked for it early). Curl is CPU for now (`livre-render::curl`,
  cylinder model, back shows mirrored text at 24%); M6 moves the same geometry to a WGSL shader.
- Reader UI: **immersive**: controls fade in on mouse move/tap and hide after 2 s.
- Library: **both** import (copied to `%LOCALAPPDATA%\Livre\Library`) and watched folders (`notify`). SQLite (`rusqlite` + FTS5).
- AI: **hybrid**. The offline WordNet dictionary always works; Claude API (user key in Credential Manager via `keyring`) adds:
  word meaning in context, explain/simplify passage, spoiler-free "previously on" recap.
  Haiku 5.5 (`claude-haiku-5-5`) for quick tasks, Sonnet 5.5 (`claude-sonnet-5-5`) for recaps. Cache answers in SQLite.
- v1 features: highlights/notes/bookmarks, themes & typography, dictionary & search, TTS (Windows SpeechSynthesis via windows-rs).
- Later: reading stats + goals/streaks (M8). Deferred: collections, touch/pen, Ask-the-book, local LLM, sync.

- Release: **one self-contained `livre.exe`** (static CRT, embedded icon/version), published by `release.yml` on `v*` tags.
  Future deps (PDFium M3, WordNet M5) must be embedded or downloaded on first use, never shipped as loose files.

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
§2 tech table · §3 architecture/threads · §4 library UI · §5 EPUB reader, layout engine, CSS subset, themes · §6 PDF · §7 annotations · §8 dictionary/search/TTS · §9 AI · §10 stats · §11 DB schema · §12 milestones · §13 polish checklist · §15 open questions

## Dev environment (this machine)
- Build via `.\dev.ps1 <cargo args>` (e.g. `.\dev.ps1 run`, `.\dev.ps1 test --workspace`). Plain `cargo` fails here:
  VS Community has link.exe but no CRT libs, so the script loads Build Tools' vcvars64; long paths overflow MAX_PATH, so the target dir is short.
- Rust 1.100 stable (MSRV 1.96 for parley 0.14), Windows SDK 10.0.26100. First full build ~11 min; incremental is fast.
- Don't point `CARGO_TARGET_DIR` at the temp scratchpad: it gets cleaned mid-build. `dev.ps1`'s default
  (`%LOCALAPPDATA%\livre-target`) is the build cache.
- Dev profile optimises all deps + livre-layout/render/epub (opt-level 3): debug builds must still turn pages smoothly.
- `LIVRE_DATA_DIR` overrides the data root (%LOCALAPPDATA%\Livre) for test runs.
- PowerShell eats a bare `--`: write `.\dev.ps1 clippy --workspace --all-targets '--' -D warnings`.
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
- `ui/`: `books.slint` (BookItem, BookCover w/ generated cloth cover + spine, BookCard w/ shared baseline + hover lift,
  BookGrid = absolute-positioned wrapping grid in a Flickable, BookRow), `components.slint` (+ GhostButton, Segmented,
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
- M2 (in progress, branch `m2/epub-reader`, pushed 2026-12-20; 49 tests):
  - `livre-epub::EpubBook` (spine, nav/NCX TOC, `resolve_path`). `livre-layout`: XHTML (quick-xml, html5ever fallback) →
    CSS-subset cascade (UA sheet + book sheets) → parley paragraphs → paginate (orphans/widows 2, keep-with-next).
    Hyphenation: soft hyphens in layout text only (`Block::soft_hyphens`, `chapter_offset`), embedded TeX patterns,
    ≥3 letters per side; renderer hangs a hyphen at soft-hyphen breaks. Locators = `epub:{spine}:{plain-text byte offset}`.
  - `livre-render`: swash glyphs → RGBA page (1:1 device pixels; Slint positions snapped to `1phx`), `render_curl`.
  - App `reader.rs`: worker thread per book (layout/render/curl; background layout pauses 600 ms after turns),
    UI controller (slide/curl animations, drag, ≤2 curl frames in flight), `ReaderState` global in `ui/reader.slint`
    (top bar, scrubber, TOC panel, Aa panel: 7 themes, fonts, size, spacing, margins, justify, page turn).
  - Not yet visually verified by me: curl in-app, Aa panel, TOC panel.
- [ ] M2 EPUB reader ← **now** · M3 PDF · M4 Annotations · M5 Dict/Search/TTS · M6 Curl · M7 AI · M8 Stats · M9 Ship

_Update the Status list and add new locked decisions here as work progresses. Keep this file short._
