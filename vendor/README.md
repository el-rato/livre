# vendor/

Third-party binaries that get **embedded** into `livre.exe` at build time.
They are not committed (see `.gitignore`); fetch them before building.

## pdfium

PDFium from [bblanchon/pdfium-binaries](https://github.com/bblanchon/pdfium-binaries)
(BSD-3-Clause / Apache-2.0, see `pdfium/LICENSE`). `crates/livre-app/build.rs`
zlib-compresses `pdfium/bin/pdfium.dll` into the exe; on first run the app
unpacks it to `%LOCALAPPDATA%\Livre\pdfium\pdfium-<build>.dll`.

```powershell
gh release download chromium/8206 --repo bblanchon/pdfium-binaries --pattern pdfium-win-x64.tgz --dir vendor/pdfium
tar -xzf vendor/pdfium/pdfium-win-x64.tgz -C vendor/pdfium
Remove-Item vendor/pdfium/pdfium-win-x64.tgz
```

Without it the app still builds (with a warning) and reads PDFs with hayro.
`LIVRE_PDFIUM_DLL` points the build at a DLL somewhere else.
