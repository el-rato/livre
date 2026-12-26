# vendor/

Third-party binaries that get **embedded** into the Livre binary at build time.
They are not committed (see `.gitignore`); fetch them before building.

## pdfium

PDFium from [bblanchon/pdfium-binaries](https://github.com/bblanchon/pdfium-binaries)
(BSD-3-Clause / Apache-2.0, see `pdfium/<platform>/LICENSE`), one folder per platform:

| Platform | Library | Unpacked on first run to |
|---|---|---|
| `win-x64` | `pdfium/win-x64/bin/pdfium.dll` | `%LOCALAPPDATA%\Livre\pdfium\pdfium-<build>.dll` |
| `linux-x64` | `pdfium/linux-x64/lib/libpdfium.so` | `~/.local/share/livre/pdfium/libpdfium-<build>.so` |

`crates/livre-app/build.rs` zlib-compresses the library for the **target** OS into the binary, so a Linux machine
that cross-builds the Windows exe needs `win-x64` as well. Fetch them like this (bash, or PowerShell with the same
commands):

```sh
for p in win-x64 linux-x64; do
  gh release download chromium/8206 --repo bblanchon/pdfium-binaries --pattern pdfium-$p.tgz --dir vendor/pdfium/$p
  tar -xzf vendor/pdfium/$p/pdfium-$p.tgz -C vendor/pdfium/$p && rm vendor/pdfium/$p/pdfium-$p.tgz
done
```

Without it the app still builds (with a warning) and reads PDFs with hayro. `LIVRE_PDFIUM_LIB` (or the older
`LIVRE_PDFIUM_DLL`) points the build at a library somewhere else. The older flat layout (`vendor/pdfium/bin/pdfium.dll`)
still works for Windows builds.

## vcruntime

Microsoft's C++ runtime (`msvcp140.dll`, `vcruntime140.dll`, `vcruntime140_1.dll`, x64), for Windows builds only. The
natural voices' engine can't start without it and not every Windows has it, so Livre puts it beside the engine. Copy the
three from Visual Studio's `VC\Redist\MSVC\<version>\x64\Microsoft.VC<n>.CRT` into `vendor/vcruntime/` (release.yml does).
Without them the app still builds (with a warning), and the voices use the runtime installed in Windows, if any.
