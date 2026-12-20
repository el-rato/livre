use std::io::Write;
use std::path::{Path, PathBuf};

fn main() {
    // The Slint compiler recurses deeply on the reader UI: the default 1 MB
    // main-thread stack on Windows overflows in release builds.
    std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(|| slint_build::compile("../../ui/app.slint").expect("failed to compile Slint UI"))
        .expect("spawn Slint compiler thread")
        .join()
        .expect("Slint compiler thread panicked");
    embed_pdfium();

    // Embed the app icon and version info into livre.exe (shown in Explorer,
    // the taskbar and file Properties). Needs rc.exe from the Windows SDK.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=../../assets/livre.ico");
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/livre.ico")
            .set("ProductName", "Livre")
            .set("FileDescription", "Livre: an EPUB and PDF reader")
            .set("LegalCopyright", "MIT OR Apache-2.0");
        res.compile().expect("failed to embed Windows resources");
    }
}

/// Compress PDFium into OUT_DIR so `pdfium.rs` can embed it, and turn on
/// `cfg(livre_pdfium)`. The DLL comes from `LIVRE_PDFIUM_DLL` or
/// `vendor/pdfium/bin/pdfium.dll` (see vendor/README.md); without one the
/// app still builds and reads PDFs with hayro alone.
fn embed_pdfium() {
    println!("cargo::rustc-check-cfg=cfg(livre_pdfium)");
    println!("cargo::rerun-if-env-changed=LIVRE_PDFIUM_DLL");
    let vendor = Path::new("../../vendor/pdfium");
    let dll = std::env::var_os("LIVRE_PDFIUM_DLL")
        .map(PathBuf::from)
        .unwrap_or_else(|| vendor.join("bin/pdfium.dll"));
    println!("cargo::rerun-if-changed={}", dll.display());
    let Ok(bytes) = std::fs::read(&dll) else {
        println!(
            "cargo::warning=PDFium not found at {}: PDFs will use hayro only",
            dll.display()
        );
        return;
    };
    // pdfium-binaries ships a VERSION file with BUILD=<chromium build>.
    let build = std::fs::read_to_string(vendor.join("VERSION"))
        .ok()
        .and_then(|v| {
            v.lines()
                .find_map(|l| l.strip_prefix("BUILD=").map(str::to_owned))
        })
        .unwrap_or_else(|| "unknown".into());
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("pdfium.dll.z");
    let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    enc.write_all(&bytes).unwrap();
    std::fs::write(&out, enc.finish().unwrap()).expect("writing compressed PDFium");
    println!("cargo::rustc-cfg=livre_pdfium");
    println!("cargo::rustc-env=LIVRE_PDFIUM_BUILD={build}");
    println!("cargo::rustc-env=LIVRE_PDFIUM_LEN={}", bytes.len());
}
