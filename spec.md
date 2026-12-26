# Livre — Specification

> A native EPUB + PDF reader for **Windows and Linux**, written in pure Rust, aiming for Apple Books–level polish.
> Status: **Planning** · Spec version 0.2 · 2026-12-20 (0.2: Linux joins Windows as a supported platform)

---

## 1. Vision

Reading on Livre should feel like holding a book. The page is the whole UI, and controls appear only when you reach for them. Page turns are physical: the paper curls under your finger or mouse. Typography is set with care: justified text, hyphenation, no widows or orphans. Help is one selection away: select a word and you see what it means *in this sentence*.

**End goal:** the polish of Apple Books (an original design, not a copy).
**Approach:** ship an MVP that is usable early, then polish in layers. Every milestone should leave the app something we'd actually want to read in.

### Non-goals (for now)
- macOS builds (Slint makes them possible later, but we don't target them yet)
- A book store, DRM-protected books (Adobe ADEPT, Kindle formats)
- Cloud sync between devices (could come after v1)
- Collections / custom shelves, touch & pen (deferred; see §12)

---

## 2. Tech decisions

| Area | Choice | Why |
|---|---|---|
| Language | Rust (stable, edition 2024) | User requirement |
| UI toolkit | **Slint** (`.slint` markup + Rust) | Pure Rust native, GPU-accelerated, good animation system |
| GPU | **wgpu**, via Slint's wgpu interop | Page textures, the page-curl shader, smooth 120 Hz turns |
| Page rasterization | **vello** (wgpu) or tiny-skia (CPU fallback) | Draws laid-out glyphs and images into page textures |
| Text layout & shaping | **parley** (+ fontique, swash) | Pure Rust, bidi, shaping, line breaking |
| UI fonts & icons | **Inter** + **Literata** (OFL) embedded; **Lucide** SVG icons (ISC) | Identical look on Windows and Linux; no system-only fonts (§3.4) |
| Hyphenation | `hyphenation` crate (Knuth–Liang) | Book-quality justified text |
| EPUB container | `zip` + `quick-xml` | OPF, NCX, nav.xhtml |
| HTML parsing | `html5ever` / `markup5ever_rcdom` | Robust XHTML/HTML parsing |
| CSS | `cssparser` / `lightningcss` for parsing, our own cascade | We support only the subset of CSS that books use (§5.3) |
| PDF | **hayro** (pure Rust) first, **pdfium-render** fallback | Keep it Rust; never fail to open a file |
| Database | SQLite via `rusqlite` (bundled) + FTS5 | Library, annotations, stats, library-wide search |
| Folder watching | `notify` | Watched-folder library mode |
| TTS | Windows: `SpeechSynthesis` via `windows-rs`; Linux: Speech Dispatcher | Built-in voices, word-boundary events for highlighting (§8.3) |
| AI (cloud) | Claude API over `reqwest` (rustls) | Explanations that use the surrounding text, recaps |
| Offline dictionary | Bundled WordNet (+ optional Wiktionary pack) | Instant, offline meanings |
| Secrets | `keyring`: Windows Credential Manager / Linux Secret Service (GNOME Keyring, KWallet) | The API key is never stored in plain text |
| Async | `tokio` (background work only) | IO, AI calls, indexing; the UI thread is never blocked |
| Logging | `tracing` + `tracing-subscriber` (rolling file) | Debugging in the field |
| Packaging | Windows: one self-contained `livre.exe`; Linux: one binary in a `.tar.gz` with a `.desktop` file, icon and `install.sh` | No installer or runtime needed (§3.3). Flatpak/AppImage and an MSIX installer are options for M9 |

### Why our own EPUB layout engine?
Slint has no HTML engine, and a pure-Rust browser engine (Blitz, Servo) isn't designed for **pagination**: fragmenting content across pages, controlling widows and orphans, keeping page breaks stable when you resize. A focused engine that understands only "book HTML" is smaller, faster, and gives us the typographic control that makes a reader feel premium. **Blitz** stays as a fallback idea for pathological books.

---

## 3. Architecture

### 3.1 Cargo workspace

```
livre/
├─ Cargo.toml                (workspace)
├─ crates/
│  ├─ livre-app/             Slint UI, app state, navigation, wiring  (bin)
│  ├─ livre-core/            domain types, SQLite repo, settings, library import/watch
│  ├─ livre-epub/            EPUB container: OPF, spine, TOC, resources, CFI
│  ├─ livre-layout/          HTML+CSS subset → styled boxes → paginated pages
│  ├─ livre-pdf/             PdfBackend trait; hayro impl + pdfium impl + fallback
│  ├─ livre-render/          wgpu: page rasterization, texture cache, curl/slide shaders
│  ├─ livre-dict/            offline dictionary index + lookup
│  ├─ livre-ai/              AI provider trait, Claude client, prompts, cache
│  └─ livre-tts/             speech synthesis: Windows SpeechSynthesis / Linux Speech Dispatcher
├─ ui/                       .slint files (components, themes, icons)
├─ packaging/linux/          livre.desktop, install.sh
├─ assets/                   fonts, dictionary data, shaders (.wgsl)
├─ docs/                     ADRs (architecture decision records)
├─ spec.md                   this file
└─ CLAUDE.md                 compact context, loaded automatically by Claude Code
```

### 3.2 Layering rules
- `livre-app` is the only crate that depends on Slint.
- Format crates (`epub`, `pdf`, `layout`) have no knowledge of the UI or the database.
- A shared `Document` trait unifies EPUB and PDF for the reader:
  ```rust
  trait Document {
      fn metadata(&self) -> &Metadata;
      fn toc(&self) -> &[TocEntry];
      fn paginate(&mut self, viewport: Viewport, style: &ReadingStyle) -> PageMap;
      fn render_page(&self, idx: PageIndex, target: &mut PageTarget);
      fn locate(&self, loc: &Locator) -> PageIndex;   // stable position ↔ page
      fn text_at(&self, range: &TextRange) -> String;
      fn search(&self, q: &str) -> impl Iterator<Item = SearchHit>;
  }
  ```
- **Locator** is a position that stays valid across font or size changes: EPUB CFI (or spine index + char offset) for EPUB, page + rect for PDF. Positions, highlights and bookmarks are stored as Locators, never as page numbers.

### 3.3 Threads
- **UI thread:** Slint event loop. It only reads ready-made state and textures.
- **Layout worker:** paginates chapters in the background. The current chapter goes first, then the chapters on either side.
- **Render worker:** rasterizes pages to textures (current page ±2 cached).
- **Tokio runtime:** library import, folder watching, AI requests, search indexing.
- Results come back to the UI via `slint::invoke_from_event_loop`.

### 3.4 Platforms

Livre targets **Windows 10/11 (x64)** and **Linux (x64; Wayland and X11)** from one codebase.

- **UI backend:** Slint's winit backend on both OSes, with the Qt backend switched off and the widget style pinned to
  `fluent`, so the app looks and behaves the same everywhere.
- **Fonts & icons are bundled**, never taken from the system: Inter (UI) and Literata (serif) are embedded in the binary,
  and icons are Lucide SVGs tinted at runtime. Windows-only fonts (Segoe UI, Segoe Fluent Icons, Georgia) are not used.
- **Platform code** lives behind `cfg(windows)` / `cfg(target_os = "linux")` in the few places that need it: TTS, keychain,
  Windows resources (icon, version info), and the Linux app id (`livre`, which matches `livre.desktop`). Everything else is shared.
- **Data folder:** `%LOCALAPPDATA%\Livre` on Windows, `$XDG_DATA_HOME/livre` (`~/.local/share/livre`) on Linux; `LIVRE_DATA_DIR` overrides both.
- **Releases:** Windows gets one self-contained `livre.exe` (static CRT). Linux gets one binary that links only glibc: Wayland, X11,
  fontconfig and OpenGL are loaded at runtime. It is built on Ubuntu 22.04 so it runs on older distributions too, and ships
  as a `.tar.gz` with `livre.desktop`, the icon and `install.sh` (per-user install into `~/.local`, no root needed).
- **Downloaded or embedded assets** (PDFium in M3, WordNet in M5) need a build for each platform (`pdfium.dll` / `libpdfium.so`).
- **CI** runs fmt, clippy and tests on both `windows-latest` and `ubuntu-22.04`.

---

## 4. Library

### 4.1 Sources (both modes)
- **Import:** drag and drop, or File → Add, copies the book into `<data>/Library/<author>/<title>.<ext>`, where `<data>` is `%LOCALAPPDATA%\Livre` on Windows and `~/.local/share/livre` on Linux. File names are made Windows-safe on every OS, so a library folder can move between them.
- **Watched folders:** user-chosen folders are indexed in place; `notify` picks up new, moved and deleted files.
- Duplicates are detected by content hash (BLAKE3).

### 4.2 Library screen (Apple Books–inspired)
- **Sidebar** (collapsible): Home · Library · Want to Read (later) · Finished · PDFs · Highlights · Settings.
- **Home:** a large "Continue Reading" hero card with the cover, progress ring and time left. Below it, a "Recent" row.
- **Library grid:** covers with true aspect ratio, a soft drop shadow and a slight 3D tilt on hover. Progress shows as a thin bar or "NEW" badge.
- Sort: Recent · Title · Author. Filter: EPUB / PDF / Unread / Finished.
- Search box: title, author, plus full text (FTS5).
- **Opening a book:** the cover animates (scales and zooms) into the reader view. This is a key polish moment.
- Generated covers for books without one: an elegant typographic cover (title and author in serif on a tinted background).

---

## 5. Reader — EPUB

### 5.1 Immersive reading view
- By default only the page is visible: no title bar content, no toolbars.
- **Mouse move / tap / Esc** fades in the controls (200 ms ease-out). They fade out after 2 s idle (or when the mouse leaves the bar).
  - **Top bar:** ← Library · book title · TOC ☰ · Search 🔍 · Bookmark 🔖 · **Aa** · Read aloud 🔊
  - **Bottom:** a page scrubber slider with chapter ticks; a hover tooltip shows the chapter name and page.
  - A footer that stays visible but faint: "Page 42 of 310 · 12 min left in chapter".
- Window: custom-drawn title bar area, which blends into the page color. Windows 11 snap layouts stay working. On Linux, keep the
  compositor's decorations where it provides them, and behave well when tiled (Wayland compositors place and size windows).

### 5.2 Page turning
- **Slide** (M2): pages slide sideways with spring physics. Drag to scrub; a flick commits the turn.
- **Realistic curl** (M6): a WGSL shader deforms the page as a cylinder. The back of the page shows the mirrored, faded text. The curl follows the drag point: grab a corner for a diagonal curl, or the edge for a straight one. Velocity decides whether the turn completes or springs back. The page behind gets a dynamic shadow.
- Input: ← → / PgUp PgDn / Space; mouse wheel; click in the left or right 25% of the page; drag; touchpad swipe.
- Two-page spread on wide windows (aspect > 1.4), with a center gutter shadow. *Planned for M6 alongside curl.*

### 5.3 Layout engine (livre-layout)
Pipeline: **XHTML → DOM → style cascade → box tree → line layout (parley) → fragmentation into pages → display list**.

Supported CSS subset (v1):
- Font: `font-family`, `font-size`, `font-weight`, `font-style`, `font-variant: small-caps`
- Text: `text-align` (incl. `justify`), `text-indent`, `line-height`, `letter-spacing`, `text-transform`, `hyphens`
- Box: `margin`, `padding`, `border` (simple), `display: block|inline|none|list-item`, `width`/`max-width` for images
- `page-break-before/after/inside`, `break-*`, `orphans`, `widows`
- Images (`<img>`, SVG cover via resvg), tables (basic), lists, `<hr>`, footnotes as pop-ups (`epub:type="noteref"`)
- Unsupported CSS is ignored without errors. Publisher CSS can be overridden by user settings (font, spacing, justification).

Typography rules:
- Justification with hyphenation and a tuned penalty, so there are no rivers of spacing.
- No widow or orphan lines (default 2); headings stay with the next paragraph.
- Optical margins (hanging punctuation) are a stretch goal.
- Drop cap on the first paragraph of a chapter (optional setting).

Performance targets: first page drawn in < 150 ms after opening; a chapter paginated in < 50 ms; repaginating after a font change in < 300 ms for the current chapter (the rest in the background).

### 5.4 Themes & typography (Aa panel)
- **Themes:** Original (white) · Quiet (soft gray) · Paper (warm sepia) · Calm (beige) · Focus (dim gray) · Night (dark) · OLED Black. Each defines background, text, accent and highlight colors.
- Auto theme: follows the system light/dark setting (Windows; on Linux the XDG desktop portal `color-scheme`), or a sunset schedule.
- **Fonts (bundled, OFL):** Literata, Source Serif 4, EB Garamond, Atkinson Hyperlegible, Inter, plus "Publisher default".
- Controls: font size (10 steps), line spacing, character spacing, word spacing, margins, justify on/off, hyphenation on/off, bold text.
- Changes apply live. The panel is a popover with a live preview.

### 5.5 Navigation
- TOC side panel (nested, current chapter highlighted), a Bookmarks tab, a Highlights tab.
- Go back: after jumping via TOC, a link or search, a "← Back to page 42" pill appears.
- The reading position is saved continuously (debounced) and restored exactly on open.

---

## 6. Reader — PDF

- `PdfBackend` trait with two implementations. **hayro** is tried first; on parse/render error or a known-bad feature, the document switches transparently to **PDFium** (the DLL is bundled). Every fallback is logged, and the backend used is shown in Book Info.
- Modes: single page (slide/curl turns, like EPUB) · continuous vertical scroll · two-page spread.
- Zoom: fit width / fit page / custom. Ctrl+wheel, pinch on touchpad. Tiles are rendered at the zoom level for sharpness.
- Theme support: Night mode inverts colors with image areas preserved (smart invert), or tints the paper for sepia.
- Text layer: selection, search and highlights all use the PDF text extraction.
- Outline (bookmarks) → TOC panel. A thumbnails grid view.

---

## 7. Annotations

- Select text → a **selection popover**: highlight colors (yellow, green, blue, pink, purple, plus an underline style) · Note · Copy · Define · ✨ Explain · Search · Speak.
- Highlights are stored as Locator ranges and survive font, size and theme changes.
- Notes: an inline note icon in the margin. Clicking it opens a small card editor.
- Bookmarks: a ribbon in the top-right corner of the page, toggled with Ctrl+D or the 🔖 button.
- Highlights panel: grouped by chapter, filterable by color, click to jump.
- Export: Markdown (per book), and copy all to the clipboard. Global "Highlights" view across all books.

---

## 8. Dictionary, search, TTS

### 8.1 Dictionary (offline, instant)
- Double-click a word, or select it → Define. The popover shows the headword, pronunciation (IPA), part of speech and senses, with the sense that matches the context ranked first (via a heuristic, or AI when available).
- Data: WordNet (bundled, ~30 MB as an SQLite index). An optional Wiktionary language pack is downloaded on demand from Settings.
- Lemmatization ("running" → "run") before lookup.

### 8.2 Search
- In-book: Ctrl+F → side panel with results and snippets, grouped by chapter. Matches are highlighted on the page.
- Library: FTS5 over metadata and extracted text.

### 8.3 Read aloud (TTS)
- Windows: `SpeechSynthesis` voices (including natural voices when installed). Linux: Speech Dispatcher (`speechd`, with
  espeak-ng, Piper or other output modules; word positions via SSML marks). `livre-tts` hides both behind one `Speaker` trait.
  If no speech service is running on Linux, the Read aloud button explains how to install one instead of failing silently.
- Speed and voice are set in the Aa panel.
- The current sentence is highlighted, and the current word is underlined (from word-boundary events).
- Pages turn automatically (with the active turn animation). A mini player appears at the bottom of the window: play/pause, ±sentence, speed, sleep timer.

---

## 9. AI features (hybrid)

Principle: **offline first, AI is extra.** Everything in §8 works without internet. AI appears as a ✨ section in the popover when online and enabled.

### 9.1 Provider
- `AiProvider` trait with two implementations, chosen in Settings: **Claude API** and **Gemini API** (the user's own key for each, stored in the OS keychain: Windows Credential Manager or Linux Secret Service).
- Model routing: fast, cheap model (`claude-haiku-5-5`) for word meaning and explanations; a stronger model (`claude-sonnet-5-5`) for chapter recaps. Gemini: `gemini-helium` and `gemini-3.8-flash`, each stepping in for the other when it is slow, busy or out of requests for the day.
- Streaming responses (SSE) so text appears as it is generated.
- Responses are cached in SQLite, keyed by (book, locator, feature) to save cost.
- Settings: on/off per feature, a monthly usage counter, "Never send book text" master switch.
- Privacy: only the selected text plus a small window of surrounding text (≤ ~500 words) is sent; a recap sends the chapter text up to the current position.

### 9.2 Features
1. **Word meaning in context:** "In this sentence, *sanguine* means optimistic…", plus pronunciation and a short etymology. Shown under the offline dictionary entry.
2. **Explain / simplify passage:** select a paragraph → ✨ Explain → a plain-language explanation; "Simpler" and "More detail" buttons.
3. **"Previously on…" recap:** when you reopen a book after 3+ days (configurable), a dismissible card summarizes the story so far. It is **strictly spoiler-free**: only text before your current position is sent and summarized. Also available on demand per chapter.

### 9.3 Later (not v1)
- Ask the book (Q&A limited to what you've read), local model via `candle`, more providers.

---

## 10. Reading stats & goals (M8)

- Tracks reading sessions (active reading time; it pauses when the window is idle for more than 2 minutes).
- Reading speed per book → "12 min left in chapter · 4 h 20 m left in book".
- Daily goal (default 10 min) with a progress ring on Home, streak counter, and a celebration animation when the goal is met.
- Yearly "Books Read" shelf and a simple stats page (hours per week, pages per session).

---

## 11. Data model (SQLite, sketch)

```
books(id, hash, format, title, author, cover_path, file_path, source[import|watch],
      added_at, last_opened_at, progress, finished_at, pdf_backend)
positions(book_id PK, locator, updated_at)
annotations(id, book_id, kind[highlight|note|bookmark], locator_start, locator_end,
            color, text_snapshot, note, created_at, updated_at)
watched_folders(id, path)
sessions(id, book_id, started_at, ended_at, seconds_active, pages_turned)
ai_cache(key PK, book_id, feature, response, model, created_at)
settings(key PK, value_json)
fts_books (FTS5: title, author, content)
```
Migrations are versioned (`refinery` or a hand-rolled `user_version`).

---

## 12. Milestones

| # | Milestone | Done when |
|---|---|---|
| M0 | **Skeleton** | Workspace builds; Slint window with themed empty library; CI (fmt, clippy, test); logging |
| M1 | **Library** | Import + watched folders, covers, SQLite, grid, sort/filter, opening a book routes to a placeholder reader |
| M2 | **EPUB reading** | Parse + layout engine + pagination, slide turns, Aa panel (themes, fonts, sizes), TOC, position restore |
| M3 | **PDF reading** | hayro + PDFium fallback, single/scroll modes, zoom, outline, thumbnails |
| M4 | **Annotations** | Highlights, notes, bookmarks, panels, Markdown export |
| M5 | **Dictionary, search, TTS** | Offline define popover, in-book + library search, read aloud with highlighting |
| M6 | **Page curl & spread** | WGSL curl shader with physics, two-page spread, cover-to-reader zoom transition |
| M7 | **AI (hybrid)** | Claude provider, word-in-context, explain passage, spoiler-free recap, cache, privacy settings |
| M8 | **Stats & goals** | Sessions, time-left estimates, daily goal + streaks, yearly shelf |
| M9 | **Polish & ship** | Animation pass, accessibility (Narrator / Orca, keyboard-only, high contrast), file associations (Windows registry; Linux `.desktop` MimeType), optional installers (MSIX, Flatpak/AppImage), crash reporting |

Deferred backlog: collections & Want to Read, touch/pen gestures, Ask-the-book, local LLM, sync, Blitz fallback renderer.

---

## 13. Polish checklist (the Apple Books bar)

- [ ] Every state change is animated (no instant snaps): 150–300 ms, ease-out or spring
- [ ] Turning a page at 120 Hz drops no frames; input-to-motion latency < 8 ms
- [ ] Opening a book: the cover zooms into its first page
- [ ] Text never shifts when controls appear or disappear
- [ ] Resizing the window keeps the reading position exact
- [ ] No spinners while reading; preload so you never wait
- [ ] Highlights have a soft, ink-like look (multiply blend), not flat rectangles
- [ ] Sound: an optional, subtle paper sound on page turn
- [ ] Empty states are designed (empty library, no highlights)
- [ ] Dark themes are tuned (no pure white text on pure black except OLED)

---

## 14. Quality & testing

- Unit tests for the parser, cascade, line breaking and pagination (golden files: EPUB → page break positions).
- Visual regression: render a page to PNG and compare against a baseline (with a pixel tolerance).
- Test corpus: Standard Ebooks and Project Gutenberg EPUBs (public domain); a PDF set with scanned, vector-heavy and form PDFs.
- Performance benchmarks (`criterion`) for pagination and page rendering.
- `clippy -D warnings`, `rustfmt`, `cargo deny` for licenses (PDFium BSD, fonts OFL, WordNet license).

---

## 15. Open questions

1. Is two-page spread desired as a default on wide screens, or opt-in?
2. Paper texture / page-edge stack illusion: subtle realism, or keep it flat and clean?
3. Minimum Windows version: Windows 10 22H2+ or Windows 11 only? (Mica needs 11.)
4. Should the paper page-turn sound be on by default?
5. Linux distribution beyond the tarball: Flatpak (Flathub), AppImage, or an AUR package?
