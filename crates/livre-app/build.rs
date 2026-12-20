fn main() {
    // Pin the widget style so Windows and Linux render the same UI (the default
    // style depends on the build machine, e.g. "qt" when Qt is installed).
    let config = slint_build::CompilerConfiguration::new().with_style("fluent".into());
    slint_build::compile_with_config("../../ui/app.slint", config)
        .expect("failed to compile Slint UI");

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
