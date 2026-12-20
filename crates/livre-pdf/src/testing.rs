//! Test helpers: hand-built PDFs (feature `testing`).

/// A small PDF built by hand: `pages` Letter pages, each with a black bar
/// whose height grows with the page number, an Info title in UTF-16, and an
/// outline of "Start" (explicit destination, page 1), "Middle" with child
/// "Detail" (named destination, last page).
pub fn sample_pdf(pages: usize) -> Vec<u8> {
    let mut objects: Vec<String> = Vec::new();
    // 1 catalog, 2 pages tree, 3 info, 4 outlines, 5..7 outline items,
    // 8 names tree; then per page: page object and its content stream.
    let first_page = 9;
    let page_id = |i: usize| first_page + 2 * i;
    let kids: Vec<String> = (0..pages).map(|i| format!("{} 0 R", page_id(i))).collect();
    let last = page_id(pages - 1);

    objects.push("<< /Type /Catalog /Pages 2 0 R /Outlines 4 0 R /Names 8 0 R >>".into());
    objects.push(format!(
        "<< /Type /Pages /Kids [{}] /Count {pages} >>",
        kids.join(" ")
    ));
    // "Café Notes" in UTF-16BE with a byte-order mark.
    let title: String = "Café Notes"
        .encode_utf16()
        .flat_map(|u| u.to_be_bytes())
        .map(|b| format!("{b:02X}"))
        .collect();
    objects.push(format!(
        "<< /Title <FEFF{title}> /Author (Ada Writer; Ben Writer) >>"
    ));
    objects.push("<< /Type /Outlines /First 5 0 R /Last 6 0 R /Count 3 >>".into());
    objects.push(format!(
        "<< /Title (Start) /Parent 4 0 R /Next 6 0 R /Dest [{} 0 R /Fit] >>",
        page_id(0)
    ));
    objects.push(
        "<< /Title (Middle) /Parent 4 0 R /Prev 5 0 R /First 7 0 R /Last 7 0 R /Count 1 >>".into(),
    );
    objects.push("<< /Title (Detail) /Parent 6 0 R /A << /S /GoTo /D (end) >> >>".into());
    objects.push(format!(
        "<< /Dests << /Names [(end) [{last} 0 R /XYZ 0 792 0]] >> >>"
    ));
    for i in 0..pages {
        let content = format!("0 0 0 rg 72 72 72 {} re f", 72 * (i + 1));
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {} 0 R >>",
            page_id(i) + 1
        ));
        objects.push(format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ));
    }

    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R /Info 3 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}
