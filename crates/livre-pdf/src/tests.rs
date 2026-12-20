use super::*;
use crate::testing::sample_pdf;

/// Tests pin the backend: another test may have loaded PDFium meanwhile.
fn hayro(data: Vec<u8>) -> Result<PdfDocument> {
    PdfDocument::with_backend(Box::new(HayroBackend::new(data)?))
}

/// This OS's PDFium library from `vendor/pdfium` (see its README), if fetched.
fn pdfium_dll() -> Option<std::path::PathBuf> {
    let vendor = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor/pdfium");
    let candidates = if cfg!(windows) {
        vec![
            vendor.join("win-x64/bin/pdfium.dll"),
            vendor.join("bin/pdfium.dll"),
        ]
    } else {
        vec![vendor.join("linux-x64/lib/libpdfium.so")]
    };
    candidates.into_iter().find(|p| p.exists())
}

#[test]
fn pdfium_reads_what_hayro_reads() {
    let Some(dll) = pdfium_dll() else {
        eprintln!("vendor/pdfium not fetched; skipping");
        return;
    };
    pdfium::init(&dll).unwrap();
    let doc =
        PdfDocument::with_backend(Box::new(PdfiumBackend::new(sample_pdf(4)).unwrap())).unwrap();
    let reference = hayro(sample_pdf(4)).unwrap();
    assert_eq!(doc.backend_name(), "pdfium");
    assert_eq!(doc.page_count(), 4);
    assert_eq!(doc.page_size(0), Some((612.0, 792.0)));
    assert_eq!(doc.info(), reference.info());
    assert_eq!(doc.outline(), reference.outline());
    let page = doc.render(1, 0.5).unwrap();
    assert_eq!((page.width, page.height), (306, 396));
    assert_eq!(page.rgba.len(), 306 * 396 * 4);
    assert!(!is_blank(&page), "the black bars should show");
    // Once loaded, PDFium is the default, and junk still fails cleanly.
    assert_eq!(
        PdfDocument::from_bytes(sample_pdf(1))
            .unwrap()
            .backend_name(),
        "pdfium"
    );
    assert!(PdfDocument::from_bytes(b"not a pdf".to_vec()).is_err());
}

#[test]
fn opens_and_reads_info() {
    let doc = hayro(sample_pdf(3)).unwrap();
    assert_eq!(doc.backend_name(), "hayro");
    assert_eq!(doc.page_count(), 3);
    assert_eq!(doc.page_size(0), Some((612.0, 792.0)));
    let info = doc.info();
    assert_eq!(info.title.as_deref(), Some("Café Notes"));
    assert_eq!(
        split_authors(info.author.unwrap()),
        ["Ada Writer", "Ben Writer"]
    );
}

#[test]
fn reads_the_outline_with_named_destinations() {
    let doc = hayro(sample_pdf(4)).unwrap();
    let outline = doc.outline();
    let flat: Vec<(&str, usize, Option<usize>)> = outline
        .iter()
        .map(|e| (e.title.as_str(), e.depth, e.page))
        .collect();
    assert_eq!(
        flat,
        [
            ("Start", 0, Some(0)),
            ("Middle", 0, None),
            ("Detail", 1, Some(3))
        ]
    );
}

#[test]
fn renders_pages_at_whole_pixel_sizes() {
    let doc = hayro(sample_pdf(2)).unwrap();
    let page = doc.render(1, 0.5).unwrap();
    assert_eq!((page.width, page.height), (306, 396));
    assert_eq!(page.rgba.len(), 306 * 396 * 4);
    let px = |x: u32, y: u32| {
        let i = ((y * page.width + x) * 4) as usize;
        [
            page.rgba[i],
            page.rgba[i + 1],
            page.rgba[i + 2],
            page.rgba[i + 3],
        ]
    };
    // Paper is white; the bar (x 36..72, from y 396-36 up 72 px) is black.
    assert_eq!(px(5, 5), [255, 255, 255, 255]);
    assert_eq!(px(50, 396 - 60), [0, 0, 0, 255]);

    let fit = doc.render_to_fit(0, 200, 200).unwrap();
    assert_eq!(fit.height, 200);
    assert!(fit.width <= 200 && fit.width >= 150, "{}", fit.width);
}

#[test]
fn metadata_has_a_png_cover() {
    let dir = std::env::temp_dir().join(format!("livre-pdf-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("notes.pdf");
    std::fs::write(&path, sample_pdf(2)).unwrap();
    let meta = read_metadata(&path).unwrap();
    assert_eq!(meta.title.as_deref(), Some("Café Notes"));
    assert_eq!(meta.page_count, 2);
    let png = meta.cover_png.unwrap();
    assert_eq!(&png[1..4], b"PNG");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn rejects_files_that_are_not_pdfs() {
    assert!(matches!(
        PdfDocument::from_bytes(b"%PDF-1.4 fake".to_vec()),
        Err(PdfError::Invalid | PdfError::NoPages)
    ));
    assert!(PdfDocument::from_bytes(b"hello".to_vec()).is_err());
}

#[test]
fn decodes_pdf_text_strings() {
    assert_eq!(text::decode(b"Caf\xE9 \x84 done"), "Café — done");
    assert_eq!(text::decode(&[0xFE, 0xFF, 0x00, 0x41, 0x26, 0x3A]), "A☺");
    assert_eq!(text::decode_clean(b"  \n "), None);
    assert_eq!(
        text::decode_clean(b" A\r\n  title ").as_deref(),
        Some("A title")
    );
}

#[test]
fn blank_pages_are_spotted() {
    let blank = PageImage {
        width: 4,
        height: 4,
        rgba: vec![255; 64],
    };
    assert!(is_blank(&blank));
    let doc = hayro(sample_pdf(1)).unwrap();
    assert!(!is_blank(&doc.render(0, 0.5).unwrap()));
}
