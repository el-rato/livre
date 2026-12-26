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
- PDF: **PDFium preferred** (user, 2026-12-20: hayro text looked weak), **hayro fallback** when PDFium is missing or
  refuses a file, behind a `PdfBackend` trait.
- Page turns: **slide** and **curl** (default; user asked for it early). Curl is CPU for now (`livre-render::curl`,
  cylinder model, back shows mirrored text at 24%); M6 moves the same geometry to a WGSL shader.
- Reader UI: **immersive**: controls fade in on mouse move/tap and hide after 2 s.
- Library: **both** import (copied to `<data>/Library`; data = `%LOCALAPPDATA%\Livre` / `~/.local/share/livre`) and watched folders (`notify`). SQLite (`rusqlite` + FTS5).
- AI: **hybrid**. The offline WordNet dictionary always works; **Claude or Gemini** (user choice in Settings, Gemini added on request 2026-12-23; one key per provider in the OS keychain via `keyring-core` stores: Credential Manager / Secret Service (zbus); Claude through the official `anthropic` Rust SDK, Gemini through `streamGenerateContent` over reqwest) adds:
  word meaning in context, explain/simplify passage, spoiler-free "previously on" recap.
  Haiku 5.5 (`claude-haiku-5-5`) for quick tasks, Sonnet 5.5 (`claude-sonnet-5-5`) for recaps;
  Gemini (user, 2026-12-26; 20 requests/day each): `gemini-helium` for quick questions, `gemini-3.8-flash` for recaps, each stepping in for the other. Cache answers in SQLite.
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
- Rust 1.100 stable on both (MSRV 1.96 for parley 0.14). Windows first full build ~11 min; incremental is fast.
- Don't point `CARGO_TARGET_DIR` at the temp scratchpad: it gets cleaned mid-build. `dev.ps1`'s default
  (`%LOCALAPPDATA%\livre-target`) is the build cache on Windows.
- Dev profile optimises all deps + livre-layout/render/epub (opt-level 3): debug builds must still turn pages smoothly.
- `LIVRE_DATA_DIR` overrides the data root for test runs.
- Slint widgets aren't in the accessibility tree and ignore background clicks: for UI checks, launch with a prepared
  data dir (settings.json, or book paths as CLI args to import them) and screenshot; clicking needs full-screen control.
- Sample books: `python tools/make_samples.py <outdir>` (EPUBs with/without PNG covers + a stub PDF).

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
- M3 (in progress, branch `m3/pdf-reader`, uncommitted):
  - `livre-pdf`: `PdfBackend` trait + `HayroBackend` (hayro 0.10; a `RenderCache` per render because it borrows
    the page), `PdfDocument` (sizes, `render_to_fit`), outline incl. named dests (`outline.rs`), PDF text strings,
    `read_metadata` (title/authors, first-page PNG cover, blank pages skipped). Feature `testing`: `sample_pdf(n)`.
  - Core: `Locator::Pdf{page, y}` (`pdf:12:250`), PDF metadata on import, junk-title filter,
    `backfill_pdfs` (migration v3 `meta_version`) for PDFs imported before M3.
  - App: worker is format-neutral via `PageSource` (`reader/epub.rs`, `reader/pdf.rs`). PDF pages are fitted onto a
    canvas of the most common page size, recoloured per theme (luma → paper..ink, chroma kept). Aa hides text
    options for PDFs. One book path on the command line imports *and opens* it.
  - Fixed on M2: crash when preloading an unlaid chapter; panic hook logs worker panics; reader closes on panic.
  - PDFium (pdfium-render 0.9, DLL chromium/8206 in gitignored `vendor/pdfium`, see vendor/README.md): one
    "pdfium" service thread owns the library and all documents (they aren't Send); `PdfiumBackend` is a channel
    handle. livre-app build.rs zlib-embeds the DLL (`cfg(livre_pdfium)`), `pdfium.rs` unpacks it to
    `<data>/pdfium/pdfium-<build>.dll` on first run. ~5 ms/page vs hayro ~45 ms. release.yml fetches it.
  - **PDFs read as text by default** (user, 2026-12-20: "like the epub, not pngs"): `livre_pdf::reflow` rebuilds
    lines → paragraphs (gap/indent/"next word would have fit"; spaced-paragraph books ignore short lines),
    drops page numbers/running heads, dehyphenates, headings by type size, chapters along the outline; each page
    leaves a `pdf-p<n>` anchor. `livre_epub::write::build_epub` packs it; cached in `<data>/reflow/<hash>-v<N>.epub`
    (bump `REFLOW_VERSION` when output changes). App `reader/reflow.rs` wraps `EpubSource`, locators stay
    `pdf:<page>:<y>` (y = thousandths into that page's text) so they hold across views. Needs PDFium glyphs;
    scans (little text) fall back to the page view. Aa → "PDF view: Text | Original pages".
  - Page view (`reader/pdf.rs`): doc-wide margin trim (ink box over sampled pages, pages with ink outside it shown
    whole), reader margins, two-page spreads with spine shade on wide windows (cover alone), zoom (Ctrl+wheel,
    Ctrl +/−/0; past fit a page splits into overlapping screens; capped at fit width), ink gamma 0.8.
    In text views Ctrl+wheel/± change the type size.
  - Reflow extras (`livre_pdf::figures`, REFLOW_VERSION 9): figures = ink bands left after blanking glyphs, cropped
    at 3× as PNGs into the EPUB (`NewBook.resources`), placed before the first line below them; tables (≥2 rows of
    ≥3 cells) are cut out as images; two-column pages (≥4 two-cell rows, ≥30%) read left column then right.
  - Page view: dark themes spare photos (figures with ≥30% mid-tone/colour pixels, inset 3.5 pt); Pages panel
    (panel 3, PDFs only) = thumbnail grid rendered on a "thumbs" thread nearest-first; continuous scroll
    (`pdf_scroll`, Aa "Turn pages | Scroll"): Flickable of page placeholders, pages drawn within ±½ screen,
    dropped beyond ±4; position = page under 30% of the window, saved exactly (`scroll_spot`, not spread-snapped).
  - Reflow rules (from DDIA, an O'Reilly PDF): lines sorted top→bottom by row; "N | Title" heads dropped
    (repeat threshold clamped 3–6); U+2010 hyphens rejoin; text inside figures dropped (boxes of long lines
    stay text); bullets/captions ("Figure 2-1.") start blocks; an indented line continues an indented block if
    the last line ran to its edge; monospace runs (`Glyph.mono`) → `<pre>` with indents (never justified);
    contents rows ("Title . . . 12") are `entry` lines: one each, leaders stripped. Fully blank chapters fold
    into the next; full-page pictures on text-less pages (covers) are kept. Re-importing a book whose library
    copy vanished restores it (position kept); a missing file says so instead of "os error 2".
  - Not verified on screen (Slint ignores background input): Pages panel, scrolling itself, zoom in scroll mode.
  - Left for later: OCR for scans.
- Test PDF: `python tools/make_pdf.py <out.pdf>` (9 pages, outline, figures; stdlib only).
- M4 (in progress, uncommitted on `m3/pdf-reader`):
  - `livre-layout::select`: `Chapter::offset_at` (point → text offset), `range_rects` (full lines reach the last
    glyph: parley's box ignores justification), `word_at`, `sentence_at`, `page_range`, `slice`.
  - `livre-render`: `render_marked` with `Mark{rects,color,style: Fill|Underline|Dot}`.
  - Core: migration v4 `annotations` (kind highlight|bookmark, locator_start/end, color, text_snapshot, note,
    chapter); `Library::add_annotation/annotations/set_annotation_*/delete_annotation/export_markdown`.
  - App `reader/annotate.rs`: highlights are found again by their text near the stored locator (`find_text`,
    ±6000 bytes), so reflowed-PDF locators (coarse) and re-built books still work. Selection = Slint overlay
    rects; highlights/notes (margin dot) rendered into the page. Drag in the middle 72% selects (I-beam),
    double-click selects a word, middle click toggles controls after 260 ms (double-click wait). Popover:
    6 colours (last = underline) · Note · Copy (arboard) · Delete. Note editor card. Bookmarks: ribbon,
    top-bar button, Ctrl+D. Contents panel tabs: Contents | Highlights (colour filter, Copy all, Export… .md)
    | Bookmarks.
  - Worker keeps the exact locator asked for (`exact`) across relayouts: books no longer reopen a page early.
  - Verified on screen: highlight colours, underline, note dot, ribbon. Not yet: drag-select, popover, note
    editor, panels (need full-screen input). Left: global Highlights view in the library.
- M5 (in v0.1.0): `livre-dict` = Open English WordNet 2026 (WNDB zip downloaded on first Define to `<data>/dict/`,
  indexed to SQLite, morphy + exceptions); in-book search (Ctrl+F, F3, panel 4, matches tinted); read aloud
  (`livre-tts`: WinRT SpeechSynthesizer + MediaPlayer, word cues; `reader/speech.rs`: sentence tint + word underline,
  auto page turns, mini player: ±sentence, speed, sleep timer; Ctrl+Shift+U, Space pauses). Verified on screen:
  drag-select, popover, Define card, search jump (F3), read aloud + pause. Mouse clicks via screen control stopped
  arriving mid-test (keys still worked): result-row click and player buttons not click-verified.
  Left: library FTS5 search.
- v0.1.0 released from `m3/pdf-reader` (2026-12-20) via `release.yml` tag build.
- [x] Cross-platform (2026-12-20, merged to main as PR #1): Linux support (winit-only Slint, fluent style, bundled
      Inter/Literata + Lucide SVG icons, app id + .desktop, XDG data dir, CI + release matrix windows/ubuntu-22.04).
      Merged into this branch the same day; the reader, PDFium and TTS were then ported to Linux (see Platforms).
      Port of M2–M5 to Linux (2026-12-20): PDFium per target in `vendor/pdfium/{win-x64,linux-x64}` (old flat
      layout still works), unpacked as `pdfium-<b>.dll` / `libpdfium-<b>.so`; release.yml fetches per platform.
      Reader fonts bundled in `livre_layout::fonts` (Literata default, Source Serif 4, EB Garamond, Atkinson
      Hyperlegible, Inter; unknown saved fonts such as v0.1.0's Georgia → Literata). TTS on Linux = `livre-tts/spd.rs`,
      a pure-Rust SSIP client (auto-spawns `speech-dispatcher`, SSML `<mark/>` per word, words trimmed of punctuation);
      tested live against speechd+espeak-ng in Docker. Keys no longer reveal the reader's bars (only the mouse does).
      Linux UI testing: `hyprctl dispatch 'hl.dsp.send_shortcut({mods="", key="Right", window="pid:N"})'` (Lua syntax)
      sends keys; synthetic Ctrl combos didn't register, so Ctrl+F/D/= are unverified on Linux.
- M6: user called curl done (2026-12-22) and moved on to M7; spread/cover-zoom transition not started.
- M7 AI (in progress, branch `m7/ai`, uncommitted): `livre-ai` = official `anthropic` SDK 0.4 (rustls + ring, no
  aws-lc; current-thread tokio inside a blocking `Claude::ask` with a streaming callback), prompts per feature
  (plain prose, no Markdown), `Prompt::cache_key` (blake3), `key` = keychain via `keyring-core` + windows-native /
  zbus Secret Service stores (pure Rust; falls back to `ANTHROPIC_API_KEY`). Haiku 5.5 effort low/medium for word +
  explain, Sonnet 5.5 effort medium + server-side fallback beta for recaps. Core: migration v5 `ai_cache`, `ai_usage`
  (per month); `Settings.ai` (`AiPrefs`: enabled off by default, per-feature toggles, recap_after_days 3).
  App `ai.rs`: "ai" thread (cache → key → stream → store + usage), `AiState` global (`ui/ai.slint`, also the Settings
  section + `Toggle`), per-slot tokens cancel stale streams. `reader/assist.rs`: Define adds "In context" (selection
  + ≤500 words around it, from `SelectionInfo.context`), popover Explain card (Simpler / More detail), ✦ top-bar recap
  + automatic recap after N days away (waits for the first keychain check); recap text = everything before the
  current page, newest 200k chars. Verified on screen (headless output): Settings section, auto recap card + API
  error (real 401 with a fake key), Esc closes it. Not verified: a real answer streaming (needs a key), Define/Explain
  (need mouse selection).
- Linux UI checks without disturbing the screen: `hyprctl output create headless NAME` (1920×1080), move the window
  there with `hyprctl dispatch 'hl.dsp.window.move({workspace="2", window="pid:N", follow=false})'`, `grim -o NAME`;
  `hyprctl output remove NAME` after. Debug builds: `LIVRE_PAGE=<n>` opens on sidebar page n (4 = Settings).
- Keyboard navigation in the library window (2026-12-23, uncommitted on `m7/ai`): `KeyNav` global + `FocusRing` (Tab stop + ring;
  put one in every new control) + `PageScroll` in `components.slint`. `shell` FocusScope in `app.slint` holds focus otherwise and has
  the shortcuts: Ctrl+1–6 pages (order of the top bar), Ctrl+, settings, Ctrl+F search, Ctrl+O add; arrows enter the books. BookGrid/BookRow = one Tab
  stop, `current` follows the book id. Slint gotchas: a focused item that is hidden/destroyed/scrolled away kills all key input
  (call `KeyNav.reset()` first), and Tab skips off-screen items. Reader panels (Contents, Aa) aren't keyboard-navigable yet.
- UI polish (2026-12-23, uncommitted on `m7/ai`): Home `HeroCard` (first of `reading-books`, washed with the cover's average colour;
  the rest = `more-books` row), progress bar on covers, cover zoom into the reader (`CoverZoom` global armed by `BookCover.arm-zoom()`,
  played in `app.slint`). Slint gotcha: an animated property bound to something that changes every frame (`animation-tick()`) restarts
  its animation each frame; switch it with a Timer. Next polish: reverse zoom on close, reader-panel keyboard use, ink-like highlights.
- M8 (2026-12-23, uncommitted on `m7/ai`): core `stats.rs` + migration v6 (`sessions`, `goal_days`; days = local day numbers;
  sessions outlive their book); `Settings.stats.goal_minutes` (10). App `stats.rs`: `Tracker` (2 min idle cap; only 1–2 page forward
  turns after ≥3 s count as read), `time_left`, `show` fills `StatsState`. `reader/reading.rs` saves every 15 s, checks the goal,
  marks a book finished when its last page is *read* to (not scrubbed). `PageSource::labels().place` = page/total/chapter_left.
  Also saved on quit (`reader::save_on_exit`); `stats::install` returns the midnight timer. `StatsState.celebrate(title, detail)`
  = the card for goal met / book finished. UI `ui/stats.slint`: GoalChip (Home), StatsPage (page 5, Ctrl+5), GoalCelebration overlay.
  `db::open` is serialised in-process (fixed "database is locked" on first start). Slint: `Path` insets its viewbox by half the
  stroke; an `animate` duration conditional on the property that triggers it reads as 0.
- Gemini + polish round 2 (2026-12-23, uncommitted on `m7/ai`): `livre_ai::Provider` (models, key names, `client()`), `gemini.rs` (SSE),
  `AiPrefs.provider` (`AiVendor`), `AiError::describe(provider)`; `cargo test -p livre-ai -- --ignored` checks the bad-key path live.
  No real answer seen yet from either provider (needs a key). UI: Highlights page (`highlights_by_book`, opens the book at the spot),
  closing zoom (`CoverZoom.closing`/`landing`), sliding `Segmented`/`Choice`, `SettingsGroup`/`SettingsRow`/`RowLine`, `ScrollBar`,
  `IconButton.tip` tooltips, ink highlights (`fill_ink`: multiply on light pages). Slint: don't read `absolute-position` in `init`
  (recursion panic); `row` is a reserved property name. zsh: write `${m}:x`, `$m:s` is a substitution.
- Isolated UI input tests on Linux: rootful `Xwayland :9 -geometry 1240x800 -ac -noreset` moved to a headless output, run Livre with
  `DISPLAY=:9` and no `WAYLAND_DISPLAY`, send keys/clicks with XTest (libXtst via ctypes) after `XSetInputFocus`; Ctrl combos work.
- Define in context (2026-12-23, uncommitted): `Dictionary::define(selection, before, after)` (`livre-dict/src/context.rs`, offline): finds the
  phrase a word belongs to ("gave up" → give up), ranks senses by neighbours' part of speech + shared words (Lesk), and lists a longer
  selection word by word. `NotesUi.around` = the text on both sides (selections and highlights). AI prompts mark the selection `[[so]]`
  in the passage; over `PHRASE_WORDS` (5) Define asks Explain. `LIVRE_OEWN_DB=<dict db> cargo test -p livre-dict -- --nocapture` scores real sentences.
- Text selection (2026-12-23): `ReaderState.text-box` (from `Chapter::text_box`) says where a press selects; elsewhere it turns the page.
  Drag, double-click (word, drag on), triple-click (paragraph), shift+click; `SelectHandle`s drag either end (`SelectPhase::Grab*`). Clicks on text
  act after 260 ms (`click-wait`). Cards (Define, Explain) close with the selection: `close_cards`. One page only: it can't cross a page turn yet.
- Define reads the sentence (2026-12-23): `Dictionary::read` → `Reading{found, sentence, others}`; the card shows the one meaning that fits, "N other
  meanings" behind a chip, then the sentence's other words. With AI, `Feature::Word`/`Sentence` answer in lines (`term :: meaning`, `= whole sentence`),
  parsed by `livre_ai::glosses`. Offline sense choice levels off at ~38/45 on the test sentences: WordNet relations and gloss kinship were tried and
  didn't help. Debug builds: `LIVRE_AI_ANSWER=<file>` answers from a file, sending nothing.
- M9 (started 2026-12-23): problem reports (`crash.rs`, panics → `<data>/crashes`, never sent), Settings → Files (`file_types.rs`: xdg-mime / Windows
  registry + Settings page), Contrast theme (app and reader), accessible roles/labels on every control (`ReaderState.page-text` = the page for screen
  readers), reader panels by keyboard (Ctrl+T contents: arrows + Enter; Ctrl+, text options: Tab + arrows). `keys` in `ReaderView` is the parent of
  the whole reader; root properties/functions must stay outside it. Left: installers, animation pass, selecting text by keyboard.
- AMD (radeonsi): icons came out half drawn when recoloured; `main.rs` sets `AMD_DEBUG=nodcc` before anything starts (0 of 5 runs broken vs 3 of 5).
- Book open/close = one growing `sheet` in `app.slint` (cover → page, `zoom-length`, `spring`); `LIVRE_SLOW=8` plays it slowly (debug).
  Fast optimised build: `CARGO_PROFILE_DEV_OPT_LEVEL=2 CARGO_PROFILE_DEV_DEBUG=0 cargo build -p livre-app --target-dir target/fast`
  (`--release` takes >30 min on the Linux laptop).
- In-app updates (2026-12-24, 0.3.0): `update.rs` reads the latest release's `SHA256SUMS.txt` (not the API: 60 requests/hour per address), checks the download against it, swaps the running
  binary by rename (Windows: old one → `.old`, deleted at next start) and restarts. `Settings.updates.check` (on). Asset names in
  release.yml must keep ending in `-linux-x64.tar.gz` (binary named `livre`) ; Windows is plain `Livre.exe` (user, 2026-12-26; version = first line of SHA256SUMS.txt, `# Livre <v>`; a
  `-windows-x64.exe` copy stays while anyone runs ≤ 0.3.2, whose updater needs it). Debug builds never check on their
  own; `LIVRE_UPDATE_FROM=http://127.0.0.1:<port>` (serves `/latest/download/SHA256SUMS.txt` and `/download/v<version>/<file>`) tests the whole path.
- Release profile (2026-12-24): `livre-app` at opt-level 1, 16 codegen units, no LTO (v0.3.0 took 77 min in CI). Keep hot pixel code out of
  `livre-app`: it belongs in `livre-render`.
- Covers on cards are shrunk on the CPU to their exact size (`CoverArt.sized` → `livre_render::shrink_to_fill`; the GPU skips pixels), and card
  geometry snaps to `1phx`. Card tint = `livre_render::main_colour` (strongest hue, not the average).
- Quote images (user, 2026-12-24): editorial look — flat paper colours or three-colour blends, film grain, regular-weight large type, hairline +
  small credit at the bottom edge. **No book cover on the card**, no heavy bold, no pale gradients. `LIVRE_QUOTES=<dir>` saves samples.
- Locked in (user, 2026-12-24): F11 or the top bar's button; full screen, no bars, footer or mouse reveal, text still selectable; Esc leaves.
  `ReaderState.locked-in`, `lock_in` in `reader.rs`. New reader chrome must follow `root.bars` / `panel-top`.
- Removing books (2026-12-26): `Library::remove` only sets `removed_at` (migration v7); every list filters it. Undo in the toast (`show-undo`), Settings →
  Recently removed, or adding the file again bring it back whole; `purge_removed` deletes after 30 days. Watched files are never deleted and stay hidden.
- Library look (user, 2026-12-26: "still looks basic"): Literata for page titles and `ShelfTitle`s, quiet neutral `Theme.selection` (accent only on icons), blurred
  cover behind the big card (`CoverArt.backdrop`), no book twice on Home, no NEW badges. Book actions live in `BookMenu` (right click, dots, Menu key; Delete
  removes). Reader controls are floating `Island`s, not full-width bars. Test library: Project Gutenberg EPUBs with real covers show flaws the samples hide.
- Natural voices (user, 2026-12-26: "basic ass voice"): Piper (separate program, MIT, 2023.11.14-2) + 3 freely licensed English voices, downloaded on
  request to `<data>/voices` (`voices.rs`, checksums pinned); offline. `livre-tts/natural.rs` = engine thread (JSON lines → WAV) + playing thread, next piece
  made ahead (`Speaker::prepare`; the app must later `speak` exactly that text); word times are estimated. Linux plays through pw-play/paplay/aplay (no sound
  library linked). Picker: only in the reader (`VoiceSheet` over the player). `Voices::choose` runs borrowed: `set_voice` must not call back in.
  Silent test: put a fake `pw-play` that sleeps first in PATH; `LIVRE_VOICES=<dir> LIVRE_VOICE=<x.onnx> cargo test -p livre-tts real_voice`.
- Piper on Windows needs msvcp140/vcruntime140(_1).dll, which not every PC has: embedded from `vendor/vcruntime` and put beside the engine (`add_runtime`).
- Voices are pinned to piper-voices **v1.0.0**: many on `main` were retrained for Piper 1.5 and the engine quits on their settings (Windows: error c0000409).
  Before changing a voice or the engine, run every voice through the engine, on Windows too.
- Voices: also check what a voice was *made from*: Arthur (0.3.4–0.3.6) was built on "lessac" (research only) and is gone.
- Free Books (user, 2026-12-26; page 6, Ctrl+3): Project Gutenberg, and OpenStax since 2026-12-27. `free_books.rs`: `PICKS` = hand-picked shelf (`SHELVES`: how Home
  groups it, always shown), their CSV list → `<data>/free-books/list.db` (`livre_core::catalogue`, FTS5, refreshed monthly, only once the page is visited), EPUBs and
  small covers straight from gutenberg.org. Their drawn neon covers are recognised (`covers::is_stand_in`) and dropped for ours. `BookItem.free`/`note`.
- Textbooks (user, 2026-12-27): OpenStax (84 PDFs, CC licences, mostly non-commercial). `livre_core::textbooks` parses/searches their list, app `textbooks.rs` fetches
  it monthly (+ a HEAD per book for sizes) → `<data>/free-books/textbooks.json` and draws the SVG covers (resvg, Slint's version). Ids = `FIRST_TEXTBOOK` + theirs,
  in the same `books.gutenberg` column. They open as original pages (`books.as_pages`, migration v9: a book's own view, over `pdf_original`): as text they lost
  tables/boxes and took ~30 s to open. A second click on a download stops it. Standard Ebooks (catalogue for patrons only), DOAB (403), Open Textbook Library (links only): no.
- GitHub books (user, 2026-12-27): `code_books.rs` = six chosen by hand (licence and a finished file checked, each opened in Livre), shelf "Code and Computers";
  newest release each time, a known one if its name changed. Three small covers in `assets/covers/`. Not all of GitHub: many copied books. MathML isn't drawn: use the PDF.
- Covers (user, 2026-12-26): `covers.rs` asks Open Library for books without one (title *and* author must match, one a second, asked once per book:
  `cover_asked`); a cover from the file is never replaced on its own. "Change Cover" in `BookMenu` → `CoverSheet`. Settings → Covers.
- Clicking through the app unseen: rootful Xwayland :9 on a headless output, XTest from Python, `ffmpeg -f x11grab -i :9` for pictures.
- New look (user, 2026-12-26, branch `new-look`): "a mix of Apple Books, Kindle and Spotify"; the old one felt "dashboardesque", "everything is there but not
  there". No sidebar, cards, greeting or goal widget: `TopTab`s, the current book's colour behind the window (app.slint), `HeroBook`, big covers, Inter for
  headings. Movement: `Motion.lift` (overshoots), press sinks, pages rise. Judged bad: Home, Library, motion; the reading page was not named. Rejected
  sketches: spines on a shelf, giant type, cover strips ("hard to navigate"), one centred cover. Show the real app at 1366×768 (their screen), not mock-ups.
- PDF pages have text too (2026-12-27): `livre_pdf::words` (glyphs → lines with places), app `reader/text.rs`: `PagedText` = what selecting, highlights and
  search use, by laid-out `Chapter`s and `PrintedText` (1–2 printed pages; a section = its first page). `pdf:<page>:<y>` = share of the page's text in *both*
  views; `find_loose` finds a highlight again across them. Size: `ReaderPrefs::auto_zoom` → `pdf::AUTO` shows print under 12 px larger (whole screens, no
  spread); ±, "Two pages" turn that off, Ctrl+0 on. Scrolling shows highlights/matches and follows jumps (`scroll_to`), but can't select. No read aloud there.
- Reader, top right (user, 2026-12-27): one "…" button; search, text, bookmark, read aloud, recap, full screen are `ToolRow`s in its menu (panel 5). Don't put
  buttons beside it.
- **No Frankenstein** (user, 2026-12-26): few choices, one place for each thing, no catalogues; tidy what exists before adding features.
- Main-thread stack: `raise_stack_limit` (Linux, 64 MB) + `/STACK` in build.rs (Windows): `AppWindow::init` needs >8 MB in debug builds.
- The Linux laptop has 5.7 GB RAM and `/tmp` is RAM: no Livre binaries in `/tmp`; build with `-j 2` in a capped `systemd-run --user --scope`.
- [ ] M2 EPUB reader (pushed, not merged) · M3 PDF · M4 Annotations · M5 Dict/Search/TTS · M6 Curl · M7 AI (built, needs a real key test) · M8 Stats (built) · M9 Ship (started) ← **next**

_Update the Status list and add new locked decisions here as work progresses. Keep this file short._
