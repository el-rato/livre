use std::io::Write;
use std::path::{Path, PathBuf};

fn main() {
    // The Slint compiler recurses deeply on the reader UI: the default 1 MB
    // main-thread stack on Windows overflows in release builds.
    std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(|| {
            // Pin the widget style so Windows and Linux render the same UI (the default
            // style depends on the build machine, e.g. "qt" when Qt is installed).
            let config = slint_build::CompilerConfiguration::new().with_style("fluent".into());
            slint_build::compile_with_config("../../ui/app.slint", config)
                .expect("failed to compile Slint UI")
        })
        .expect("spawn Slint compiler thread")
        .join()
        .expect("Slint compiler thread panicked");
    embed_pdfium();
    embed_vcruntime();

    // The generated main window code needs over 8 MB of stack in debug builds;
    // Windows gives 1 MB by default. (Linux: `raise_stack_limit` in main.rs.)
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/STACK:67108864");
    }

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
/// `cfg(livre_pdfium)`. The library is picked for the *target* OS, so a Linux
/// machine can cross-build the Windows exe: `vendor/pdfium/win-x64/bin/pdfium.dll`
/// or `vendor/pdfium/linux-x64/lib/libpdfium.so` (see vendor/README.md), or
/// `LIVRE_PDFIUM_LIB` (`LIVRE_PDFIUM_DLL` also works). Without one the app
/// still builds and reads PDFs with hayro alone.
fn embed_pdfium() {
    println!("cargo::rustc-check-cfg=cfg(livre_pdfium)");
    println!("cargo::rerun-if-env-changed=LIVRE_PDFIUM_LIB");
    println!("cargo::rerun-if-env-changed=LIVRE_PDFIUM_DLL");
    let vendor = Path::new("../../vendor/pdfium");
    let windows = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    let candidates = if windows {
        // The flat layout is what vendor/README.md described before Linux support.
        vec![vendor.join("win-x64"), vendor.to_path_buf()]
    } else {
        vec![vendor.join("linux-x64")]
    };
    let rel = if windows {
        "bin/pdfium.dll"
    } else {
        "lib/libpdfium.so"
    };
    let (lib, dir) = match std::env::var_os("LIVRE_PDFIUM_LIB")
        .or_else(|| std::env::var_os("LIVRE_PDFIUM_DLL"))
    {
        Some(path) => (PathBuf::from(path), candidates[0].clone()),
        None => {
            let dir = candidates
                .iter()
                .find(|d| d.join(rel).exists())
                .unwrap_or(&candidates[0])
                .clone();
            (dir.join(rel), dir)
        }
    };
    println!("cargo::rerun-if-changed={}", lib.display());
    let Ok(bytes) = std::fs::read(&lib) else {
        println!(
            "cargo::warning=PDFium not found at {}: PDFs will use hayro only",
            lib.display()
        );
        return;
    };
    // pdfium-binaries ships a VERSION file with BUILD=<chromium build>.
    let build = std::fs::read_to_string(dir.join("VERSION"))
        .ok()
        .and_then(|v| {
            v.lines()
                .find_map(|l| l.strip_prefix("BUILD=").map(str::to_owned))
        })
        .unwrap_or_else(|| "unknown".into());
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("pdfium.z");
    let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    enc.write_all(&bytes).unwrap();
    std::fs::write(&out, enc.finish().unwrap()).expect("writing compressed PDFium");
    println!("cargo::rustc-cfg=livre_pdfium");
    println!("cargo::rustc-env=LIVRE_PDFIUM_BUILD={build}");
    println!("cargo::rustc-env=LIVRE_PDFIUM_LEN={}", bytes.len());
}

/// Compress Microsoft's C++ runtime into OUT_DIR for `voices.rs`, and turn on
/// `cfg(livre_vcruntime)`: the voice engine can't start without it, and not
/// every Windows has it. From `vendor/vcruntime` (see vendor/README.md).
fn embed_vcruntime() {
    println!("cargo::rustc-check-cfg=cfg(livre_vcruntime)");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let vendor = Path::new("../../vendor/vcruntime");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let mut all = true;
    for name in ["msvcp140", "vcruntime140", "vcruntime140_1"] {
        let dll = vendor.join(format!("{name}.dll"));
        println!("cargo::rerun-if-changed={}", dll.display());
        let Ok(bytes) = std::fs::read(&dll) else {
            all = false;
            continue;
        };
        let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
        enc.write_all(&bytes).unwrap();
        std::fs::write(out.join(format!("{name}.z")), enc.finish().unwrap())
            .expect("writing the compressed C++ runtime");
    }
    if all {
        println!("cargo::rustc-cfg=livre_vcruntime");
    } else {
        println!(
            "cargo::warning=no C++ runtime in vendor/vcruntime: natural voices will need the one in Windows"
        );
    }
}
