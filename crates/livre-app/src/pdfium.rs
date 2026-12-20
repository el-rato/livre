//! PDFium ships inside the livre binary (zlib-compressed by build.rs) and is
//! unpacked next to the user's data on first run, then loaded from there.
//! Without it, or if loading fails, PDFs open with hayro.

use std::path::Path;

pub fn load(root: &Path) {
    #[cfg(livre_pdfium)]
    match unpack(root).and_then(|dll| {
        livre_pdf::pdfium::init(&dll).map_err(|e| anyhow::anyhow!(e))?;
        Ok(dll)
    }) {
        Ok(dll) => tracing::info!(dll = %dll.display(), "PDFium loaded"),
        Err(err) => tracing::warn!(%err, "PDFium unavailable; PDFs will use hayro"),
    }
    #[cfg(not(livre_pdfium))]
    {
        let _ = root;
        tracing::info!("this build has no PDFium; PDFs will use hayro");
    }
}

/// The library's path, writing it first if it's missing or the wrong size.
#[cfg(livre_pdfium)]
fn unpack(root: &Path) -> anyhow::Result<std::path::PathBuf> {
    use std::io::Read;

    static DLL_Z: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/pdfium.z"));
    let len: u64 = env!("LIVRE_PDFIUM_LEN").parse()?;
    let dir = root.join("pdfium");
    let build = env!("LIVRE_PDFIUM_BUILD");
    let name = if cfg!(windows) {
        format!("pdfium-{build}.dll")
    } else {
        format!("libpdfium-{build}.so")
    };
    let dll = dir.join(name);
    if std::fs::metadata(&dll).is_ok_and(|m| m.len() == len) {
        return Ok(dll);
    }
    std::fs::create_dir_all(&dir)?;
    let mut bytes = Vec::with_capacity(len as usize);
    flate2::read::ZlibDecoder::new(DLL_Z).read_to_end(&mut bytes)?;
    anyhow::ensure!(bytes.len() as u64 == len, "embedded PDFium is damaged");
    // Write aside and rename, so a crash never leaves half a library behind.
    let tmp = dll.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&tmp, &bytes)?;
    std::fs::rename(&tmp, &dll)?;
    tracing::info!(bytes = len, "unpacked PDFium");
    Ok(dll)
}
