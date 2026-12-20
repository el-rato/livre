//! Title, authors, language and cover image from an EPUB's package document (OPF).

use std::fs::File;
use std::io::{BufReader, Read, Seek};
use std::path::Path;

use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use zip::ZipArchive;

#[derive(Debug, thiserror::Error)]
pub enum EpubError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("not a valid EPUB archive: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("malformed XML in {file}: {message}")]
    Xml { file: String, message: String },
    #[error("META-INF/container.xml does not name a package document")]
    NoRootfile,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct EpubMeta {
    pub title: Option<String>,
    pub authors: Vec<String>,
    pub language: Option<String>,
    pub cover: Option<Cover>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Cover {
    pub media_type: String,
    pub data: Vec<u8>,
}

/// Read metadata from an EPUB file on disk.
pub fn read_metadata(path: &Path) -> Result<EpubMeta, EpubError> {
    read_metadata_from(BufReader::new(File::open(path)?))
}

/// Read metadata from any seekable EPUB byte source.
pub fn read_metadata_from<R: Read + Seek>(reader: R) -> Result<EpubMeta, EpubError> {
    let mut zip = ZipArchive::new(reader)?;

    let container = read_entry_string(&mut zip, "META-INF/container.xml")?;
    let opf_path = rootfile_path(&container)?;
    let opf = read_entry_string(&mut zip, &opf_path)?;
    let package = parse_opf(&opf, &opf_path)?;

    let cover = package
        .cover_href()
        .map(|href| resolve_href(&opf_path, href))
        .and_then(|(path, media_type)| {
            let mut data = Vec::new();
            zip.by_name(&path).ok()?.read_to_end(&mut data).ok()?;
            Some(Cover {
                media_type: media_type.unwrap_or_else(|| guess_media_type(&path).into()),
                data,
            })
        });

    Ok(EpubMeta {
        title: package.title,
        authors: package.authors,
        language: package.language,
        cover,
    })
}

pub(crate) fn read_entry_string<R: Read + Seek>(
    zip: &mut ZipArchive<R>,
    name: &str,
) -> Result<String, EpubError> {
    let mut entry = zip.by_name(name)?;
    let mut bytes = Vec::new();
    entry.read_to_end(&mut bytes)?;
    // Strip a UTF-8 BOM if present; tolerate invalid bytes rather than failing.
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    Ok(String::from_utf8_lossy(bytes).into_owned())
}

pub(crate) fn xml_err(file: &str, err: impl std::fmt::Display) -> EpubError {
    EpubError::Xml {
        file: file.to_string(),
        message: err.to_string(),
    }
}

pub(crate) fn attr(e: &BytesStart<'_>, name: &[u8]) -> Option<String> {
    e.attributes().flatten().find_map(|a| {
        (a.key.local_name().as_ref() == name)
            .then(|| a.unescape_value().ok().map(|v| v.into_owned()))
            .flatten()
    })
}

pub(crate) fn rootfile_path(container: &str) -> Result<String, EpubError> {
    let mut reader = Reader::from_str(container);
    loop {
        match reader.read_event() {
            Ok(Event::Start(e) | Event::Empty(e)) if e.local_name().as_ref() == b"rootfile" => {
                if let Some(path) = attr(&e, b"full-path") {
                    return Ok(path);
                }
            }
            Ok(Event::Eof) => return Err(EpubError::NoRootfile),
            Err(err) => return Err(xml_err("META-INF/container.xml", err)),
            _ => {}
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct ManifestItem {
    pub id: String,
    pub href: String,
    pub media_type: String,
    pub properties: String,
}

#[derive(Debug, Default)]
pub(crate) struct Package {
    pub title: Option<String>,
    pub authors: Vec<String>,
    pub language: Option<String>,
    pub cover_id: Option<String>,
    pub manifest: Vec<ManifestItem>,
    /// Spine `itemref`s in reading order: (idref, linear).
    pub spine: Vec<(String, bool)>,
    /// The spine's `toc` attribute (EPUB 2 NCX manifest id).
    pub ncx_id: Option<String>,
}

impl Package {
    /// EPUB 3 `cover-image` property, then EPUB 2 `<meta name="cover">`,
    /// then any image whose id or file name mentions "cover".
    fn cover_href(&self) -> Option<(&str, &str)> {
        let is_image = |i: &&ManifestItem| i.media_type.starts_with("image/");
        self.manifest
            .iter()
            .find(|i| i.properties.split_whitespace().any(|p| p == "cover-image"))
            .or_else(|| {
                let id = self.cover_id.as_deref()?;
                self.manifest.iter().find(|i| i.id == id).filter(is_image)
            })
            .or_else(|| {
                self.manifest.iter().filter(is_image).find(|i| {
                    i.id.to_ascii_lowercase().contains("cover")
                        || i.href.to_ascii_lowercase().contains("cover")
                })
            })
            .map(|i| (i.href.as_str(), i.media_type.as_str()))
    }
}

pub(crate) fn parse_opf(opf: &str, file: &str) -> Result<Package, EpubError> {
    #[derive(PartialEq)]
    enum Field {
        None,
        Title,
        Creator,
        Language,
    }

    let mut reader = Reader::from_str(opf);
    let mut pkg = Package::default();
    let mut field = Field::None;
    let mut text = String::new();

    loop {
        let event = reader.read_event().map_err(|e| xml_err(file, e))?;
        match event {
            Event::Start(ref e) | Event::Empty(ref e) => {
                let is_empty = matches!(event, Event::Empty(_));
                match e.local_name().as_ref() {
                    b"title" if !is_empty => field = Field::Title,
                    b"creator" if !is_empty => field = Field::Creator,
                    b"language" if !is_empty => field = Field::Language,
                    b"meta" => {
                        if attr(e, b"name").as_deref() == Some("cover") {
                            pkg.cover_id = attr(e, b"content");
                        }
                    }
                    b"spine" => pkg.ncx_id = attr(e, b"toc"),
                    b"itemref" => pkg.spine.push((
                        attr(e, b"idref").unwrap_or_default(),
                        attr(e, b"linear").as_deref() != Some("no"),
                    )),
                    b"item" => pkg.manifest.push(ManifestItem {
                        id: attr(e, b"id").unwrap_or_default(),
                        href: attr(e, b"href").unwrap_or_default(),
                        media_type: attr(e, b"media-type").unwrap_or_default(),
                        properties: attr(e, b"properties").unwrap_or_default(),
                    }),
                    _ => {}
                }
                text.clear();
            }
            Event::Text(t) if field != Field::None => {
                text.push_str(&t.unescape().map_err(|e| xml_err(file, e))?);
            }
            Event::CData(t) if field != Field::None => {
                text.push_str(&String::from_utf8_lossy(&t));
            }
            Event::End(_) if field != Field::None => {
                let value = text.split_whitespace().collect::<Vec<_>>().join(" ");
                if !value.is_empty() {
                    match field {
                        Field::Title if pkg.title.is_none() => pkg.title = Some(value),
                        Field::Creator => pkg.authors.push(value),
                        Field::Language if pkg.language.is_none() => pkg.language = Some(value),
                        _ => {}
                    }
                }
                field = Field::None;
                text.clear();
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(pkg)
}

/// Resolve a manifest href (relative to the OPF, percent-encoded) to a zip entry name.
fn resolve_href(opf_path: &str, (href, media_type): (&str, &str)) -> (String, Option<String>) {
    let media_type = (!media_type.is_empty()).then(|| media_type.to_string());
    (resolve_path(opf_path, href), media_type)
}

/// Resolve `href` (percent-encoded, maybe with a `#fragment`) relative to the
/// zip entry `base_file`, giving a normalized zip entry name.
pub fn resolve_path(base_file: &str, href: &str) -> String {
    let href = href.split('#').next().unwrap_or(href);
    let decoded = percent_encoding::percent_decode_str(href)
        .decode_utf8_lossy()
        .into_owned();
    let base = base_file.rsplit_once('/').map(|(dir, _)| dir).unwrap_or("");
    let mut parts: Vec<&str> = if decoded.starts_with('/') {
        Vec::new()
    } else {
        base.split('/').filter(|p| !p.is_empty()).collect()
    };
    for part in decoded.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    parts.join("/")
}

pub(crate) fn guess_media_type(path: &str) -> &'static str {
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".gif") {
        "image/gif"
    } else if lower.ends_with(".webp") {
        "image/webp"
    } else if lower.ends_with(".svg") {
        "image/svg+xml"
    } else {
        "image/jpeg"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};
    use zip::write::SimpleFileOptions;

    fn epub(files: &[(&str, &[u8])]) -> Cursor<Vec<u8>> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        for (name, data) in files {
            zip.start_file(*name, opts).unwrap();
            zip.write_all(data).unwrap();
        }
        let mut cursor = zip.finish().unwrap();
        cursor.set_position(0);
        cursor
    }

    const CONTAINER: &[u8] = br#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles>
</container>"#;

    #[test]
    fn epub3_metadata_and_cover_image_property() {
        let opf = br#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>Pride &amp; Prejudice</dc:title>
    <dc:creator>Jane   Austen</dc:creator>
    <dc:language>en</dc:language>
  </metadata>
  <manifest>
    <item id="img1" href="images/My%20Cover.jpg" media-type="image/jpeg" properties="cover-image"/>
    <item id="ch1" href="text/ch1.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
</package>"#;
        let file = epub(&[
            ("META-INF/container.xml", CONTAINER),
            ("OEBPS/content.opf", opf),
            ("OEBPS/images/My Cover.jpg", b"JPEGDATA"),
        ]);
        let meta = read_metadata_from(file).unwrap();
        assert_eq!(meta.title.as_deref(), Some("Pride & Prejudice"));
        assert_eq!(meta.authors, vec!["Jane Austen"]);
        assert_eq!(meta.language.as_deref(), Some("en"));
        let cover = meta.cover.unwrap();
        assert_eq!(cover.media_type, "image/jpeg");
        assert_eq!(cover.data, b"JPEGDATA");
    }

    #[test]
    fn epub2_meta_cover_with_parent_relative_href() {
        let opf = br#"<package xmlns="http://www.idpf.org/2007/opf" version="2.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>Moby Dick</dc:title><dc:creator>Herman Melville</dc:creator><dc:creator>Editor</dc:creator>
    <meta name="cover" content="cov"/>
  </metadata>
  <manifest><item id="cov" href="../art/c.png" media-type="image/png"/></manifest>
</package>"#;
        let file = epub(&[
            ("META-INF/container.xml", CONTAINER),
            ("OEBPS/content.opf", opf),
            ("art/c.png", b"PNG"),
        ]);
        let meta = read_metadata_from(file).unwrap();
        assert_eq!(meta.authors, vec!["Herman Melville", "Editor"]);
        assert_eq!(meta.cover.unwrap().data, b"PNG");
    }

    #[test]
    fn missing_cover_and_title_is_not_an_error() {
        let opf = br#"<package><metadata/><manifest/></package>"#;
        let file = epub(&[
            ("META-INF/container.xml", CONTAINER),
            ("OEBPS/content.opf", opf),
        ]);
        assert_eq!(read_metadata_from(file).unwrap(), EpubMeta::default());
    }

    #[test]
    fn not_a_zip_is_an_error() {
        assert!(read_metadata_from(Cursor::new(b"hello".to_vec())).is_err());
    }

    #[test]
    fn resolves_hrefs() {
        assert_eq!(
            resolve_href("OPS/pkg.opf", ("./img/a%20b.jpg#x", "")).0,
            "OPS/img/a b.jpg"
        );
        assert_eq!(resolve_href("pkg.opf", ("cover.jpg", "")).0, "cover.jpg");
    }
}
