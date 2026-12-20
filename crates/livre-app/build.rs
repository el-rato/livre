fn main() {
    slint_build::compile("../../ui/app.slint").expect("failed to compile Slint UI");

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
