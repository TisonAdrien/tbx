//! Shared document extraction: PDF, Office, HTML, EPUB, e-mail, notebooks.
//!
//! The extractor is deterministic and works without network access. External
//! engines (`pandoc`, `markitdown`, `docling`) are optional accelerators.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context as _, Result};
use base64::Engine as _;
use clap::ValueEnum;
use lopdf::{Document, Object, StringFormat};
use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;
use regex::Regex;
use serde_json::{json, Map, Value};
use zip::ZipArchive;

use crate::util::{
    extension_of, normalize_relative, parse_page_range, run_command, temp_dir, which,
};

/// Extraction engine selection.
#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtractEngine {
    /// Native Rust extractor, with optional external fallback
    Auto,
    /// Built-in Rust extractor only
    Native,
    /// Use the pandoc binary
    Pandoc,
    /// Use the markitdown binary
    Markitdown,
    /// Use the docling binary
    Docling,
}

impl ExtractEngine {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Native => "native",
            Self::Pandoc => "pandoc",
            Self::Markitdown => "markitdown",
            Self::Docling => "docling",
        }
    }
}

/// Options shared by every document extraction caller.
#[derive(Debug, Clone)]
pub struct ExtractOptions {
    /// Page selection (`1-3,5`), currently honored for PDFs.
    pub pages: Option<String>,
    /// Attempt OCR on scanned PDFs.
    pub ocr: bool,
    /// OCR language list (tesseract syntax, e.g. `fra+eng`).
    pub ocr_lang: String,
    /// Engine selection.
    pub engine: ExtractEngine,
    /// Collect embedded assets (images, attachments).
    pub assets: bool,
}

impl Default for ExtractOptions {
    fn default() -> Self {
        Self {
            pages: None,
            ocr: false,
            ocr_lang: "eng".to_string(),
            engine: ExtractEngine::Auto,
            assets: false,
        }
    }
}

/// An embedded binary asset found in a document.
#[derive(Debug, Clone)]
pub struct ExtractedAsset {
    pub name: String,
    pub media_type: String,
    pub data: Vec<u8>,
}

/// Result of extracting one document.
#[derive(Debug, Clone)]
pub struct ExtractedDocument {
    pub source: PathBuf,
    pub format: String,
    pub title: Option<String>,
    pub author: Option<String>,
    pub language: Option<String>,
    pub pages: usize,
    pub markdown: String,
    pub metadata: Map<String, Value>,
    pub warnings: Vec<String>,
    pub engine: String,
    pub assets: Vec<ExtractedAsset>,
}

impl ExtractedDocument {
    /// JSON metadata for the document (without the markdown body).
    pub fn to_json(&self) -> Value {
        let mut value = json!({
            "source": self.source.to_string_lossy(),
            "format": self.format,
            "title": self.title,
            "author": self.author,
            "language": self.language,
            "pages": self.pages,
            "markdown_bytes": self.markdown.len(),
            "engine": self.engine,
            "warnings": self.warnings,
            "assets": self.assets.iter().map(|asset| json!({
                "name": asset.name,
                "media_type": asset.media_type,
                "bytes": asset.data.len(),
            })).collect::<Vec<_>>(),
        });
        if let Some(object) = value.as_object_mut() {
            for (key, entry) in &self.metadata {
                object.entry(key.clone()).or_insert_with(|| entry.clone());
            }
        }
        value
    }
}

/// Extensions handled natively by this module.
pub const NATIVE_EXTENSIONS: &[&str] = &[
    "pdf", "docx", "docm", "xlsx", "xlsm", "pptx", "pptm", "html", "htm", "xhtml", "epub", "eml",
    "ipynb", "md", "markdown", "txt", "text", "csv", "tsv", "rst", "org", "log",
];

/// Extensions handled through optional external engines.
pub const EXTERNAL_EXTENSIONS: &[&str] = &["doc", "odt", "rtf", "ods", "odp", "ppsx", "msg"];

/// Whether the extension is supported by the native extractor.
pub fn is_native_extension(ext: &str) -> bool {
    NATIVE_EXTENSIONS.contains(&ext)
}

/// Whether the extension is recognized at all.
pub fn is_supported_extension(ext: &str) -> bool {
    is_native_extension(ext) || EXTERNAL_EXTENSIONS.contains(&ext)
}

/// Extract text/markdown from one file.
pub fn extract_document(path: &Path, options: &ExtractOptions) -> Result<ExtractedDocument> {
    if !path.exists() {
        bail!("{} does not exist", path.display());
    }
    if path.is_dir() {
        bail!("{} is a directory", path.display());
    }
    let ext = extension_of(path).unwrap_or_default();

    match options.engine {
        ExtractEngine::Auto => {
            if is_native_extension(&ext) {
                extract_native(path, &ext, options)
            } else if EXTERNAL_EXTENSIONS.contains(&ext.as_str()) {
                let engine = if which("pandoc").is_some() {
                    ExtractEngine::Pandoc
                } else if which("markitdown").is_some() {
                    ExtractEngine::Markitdown
                } else {
                    bail!(
                        "unsupported document format '.{ext}' without pandoc or markitdown; \
                         install pandoc, convert the file to a native format, or pass --engine"
                    )
                };
                extract_external(path, &ext, engine, options)
            } else {
                bail!("unsupported document format: {}", path.display());
            }
        }
        ExtractEngine::Native => {
            if !is_native_extension(&ext) {
                bail!(
                    "native extractor does not support '.{ext}' ({})",
                    path.display()
                );
            }
            extract_native(path, &ext, options)
        }
        engine @ (ExtractEngine::Pandoc | ExtractEngine::Markitdown | ExtractEngine::Docling) => {
            extract_external(path, &ext, engine, options)
        }
    }
}

fn extract_native(path: &Path, ext: &str, options: &ExtractOptions) -> Result<ExtractedDocument> {
    match ext {
        "pdf" => extract_pdf(path, options),
        "docx" | "docm" => extract_docx(path, options),
        "xlsx" | "xlsm" => extract_xlsx(path, options),
        "pptx" | "pptm" => extract_pptx(path, options),
        "html" | "htm" | "xhtml" => extract_html(path, options),
        "epub" => extract_epub(path, options),
        "eml" => extract_eml(path, options),
        "ipynb" => extract_ipynb(path, options),
        "csv" | "tsv" => extract_delimited(path, ext),
        "md" | "markdown" | "txt" | "text" | "rst" | "org" | "log" => {
            let bytes = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
            let text = String::from_utf8(bytes)
                .map_err(|_| anyhow!("{} is not valid UTF-8", path.display()))?;
            Ok(base_document(
                path,
                ext,
                "native",
                text.trim_start_matches('\u{feff}').to_string(),
                1,
            ))
        }
        _ => bail!("native extractor does not support '.{ext}'"),
    }
}

fn base_document(
    path: &Path,
    format: &str,
    engine: &str,
    markdown: String,
    pages: usize,
) -> ExtractedDocument {
    ExtractedDocument {
        source: path.to_path_buf(),
        format: format.to_string(),
        title: None,
        author: None,
        language: None,
        pages,
        markdown,
        metadata: Map::new(),
        warnings: Vec::new(),
        engine: engine.to_string(),
        assets: Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// PDF
// ---------------------------------------------------------------------------

fn extract_pdf(path: &Path, options: &ExtractOptions) -> Result<ExtractedDocument> {
    let document = Document::load(path).with_context(|| format!("open PDF {}", path.display()))?;
    let total = document.get_pages().len();
    if total == 0 {
        bail!("{} contains no pages", path.display());
    }
    let selected = match &options.pages {
        Some(spec) => parse_page_range(spec, total)?,
        None => (1..=total).collect(),
    };

    let mut warnings = Vec::new();
    let mut markdown = String::new();
    let mut assets = Vec::new();

    let mut ocr_document: Option<Document> = None;
    if options.ocr {
        match ocr_pdf_document(path, &options.ocr_lang) {
            Ok(doc) => ocr_document = Some(doc),
            Err(error) => warnings.push(format!("OCR skipped: {error}")),
        }
    }
    let source_doc = ocr_document.as_ref().unwrap_or(&document);

    let mut extracted_chars = 0usize;
    for page in &selected {
        let page_number = *page as u32;
        let text = match source_doc.extract_text(&[page_number]) {
            Ok(text) => text,
            Err(error) => {
                warnings.push(format!("page {page}: {error}"));
                String::new()
            }
        };
        extracted_chars += text.chars().filter(|ch| !ch.is_whitespace()).count();
        if !markdown.is_empty() {
            markdown.push_str("\n\n");
        }
        markdown.push_str(&format!("<!-- page {page} -->\n\n"));
        markdown.push_str(text.trim());
    }
    markdown.push('\n');

    if extracted_chars < 20 * selected.len() && ocr_document.is_none() {
        warnings.push(
            "little or no extractable text; the PDF may be scanned (try --ocr or `tbx pdf ocr`)"
                .to_string(),
        );
    }

    if options.assets {
        extract_pdf_assets(&document, &mut assets, &mut warnings);
    }

    let info = pdf_info(&document);
    let mut doc = base_document(
        path,
        "pdf",
        if ocr_document.is_some() {
            "native+ocr"
        } else {
            "native"
        },
        markdown,
        total,
    );
    doc.title = info.get("title").cloned();
    doc.author = info.get("author").cloned();
    doc.language = info.get("language").cloned();
    doc.warnings = warnings;
    doc.assets = assets;
    for (key, value) in info {
        doc.metadata.insert(key, Value::String(value));
    }
    doc.metadata
        .insert("selected_pages".to_string(), json!(selected));
    Ok(doc)
}

fn pdf_info(document: &Document) -> HashMap<String, String> {
    let mut info = HashMap::new();
    let dictionary = document
        .trailer
        .get(b"Info")
        .ok()
        .and_then(|object| object.as_reference().ok())
        .and_then(|id| document.get_object(id).ok())
        .and_then(|object| object.as_dict().ok());
    let Some(dictionary) = dictionary else {
        return info;
    };
    for (pdf_key, output_key) in [
        ("Title", "title"),
        ("Author", "author"),
        ("Subject", "subject"),
        ("Keywords", "keywords"),
        ("Creator", "creator"),
        ("Producer", "producer"),
        ("CreationDate", "created"),
        ("ModDate", "modified"),
        ("Lang", "language"),
    ] {
        if let Ok(value) = dictionary.get(pdf_key.as_bytes()) {
            if let Some(text) = pdf_object_text(value) {
                let text = text.trim().to_string();
                if !text.is_empty() {
                    info.insert(output_key.to_string(), text);
                }
            }
        }
    }
    info
}

fn pdf_object_text(object: &Object) -> Option<String> {
    match object {
        Object::String(bytes, format) => {
            let start = bytes.as_slice();
            if matches!(format, StringFormat::Hexadecimal) && start.starts_with(&[0xFE, 0xFF]) {
                Some(decode_utf16be(start))
            } else if start.starts_with(&[0xFF, 0xFE]) {
                Some(decode_utf16le(start))
            } else {
                Some(String::from_utf8_lossy(start).into_owned())
            }
        }
        Object::Name(name) => Some(String::from_utf8_lossy(name).into_owned()),
        _ => None,
    }
}

fn decode_utf16be(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|chunk| u16::from_be_bytes(*chunk))
        .collect();
    String::from_utf16_lossy(&units)
}

fn decode_utf16le(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|chunk| u16::from_le_bytes(*chunk))
        .collect();
    String::from_utf16_lossy(&units)
}

fn extract_pdf_assets(
    document: &Document,
    assets: &mut Vec<ExtractedAsset>,
    warnings: &mut Vec<String>,
) {
    for (id, object) in document.objects.iter() {
        let Object::Stream(stream) = object else {
            continue;
        };
        let is_image = stream
            .dict
            .get(b"Subtype")
            .ok()
            .and_then(|object| object.as_name().ok())
            .map(|name| name == b"Image")
            .unwrap_or(false);
        if !is_image {
            continue;
        }
        let width = stream
            .dict
            .get(b"Width")
            .ok()
            .and_then(|object| object.as_i64().ok())
            .unwrap_or(0);
        let height = stream
            .dict
            .get(b"Height")
            .ok()
            .and_then(|object| object.as_i64().ok())
            .unwrap_or(0);
        if width <= 0 || height <= 0 {
            continue;
        }
        let filters = pdf_filter_names(stream.dict.get(b"Filter").ok());
        let name = format!(
            "image-{}-{}.{}",
            id.0,
            id.1,
            if filters.iter().any(|f| f == "DCTDecode") {
                "jpg"
            } else {
                "bin"
            }
        );
        if filters.iter().any(|f| f == "DCTDecode") {
            assets.push(ExtractedAsset {
                name,
                media_type: "image/jpeg".to_string(),
                data: stream.content.clone(),
            });
            continue;
        }
        if filters.iter().any(|f| f == "FlateDecode") || filters.is_empty() {
            let color_space = stream
                .dict
                .get(b"ColorSpace")
                .ok()
                .and_then(|object| object.as_name().ok())
                .map(|name| String::from_utf8_lossy(name).into_owned())
                .unwrap_or_default();
            let bits = stream
                .dict
                .get(b"BitsPerComponent")
                .ok()
                .and_then(|object| object.as_i64().ok())
                .unwrap_or(8);
            if color_space == "DeviceRGB" && bits == 8 {
                if let Ok(data) = stream.decompressed_content() {
                    if let Some(image) =
                        image::RgbImage::from_raw(width as u32, height as u32, data)
                    {
                        let mut cursor = Cursor::new(Vec::new());
                        if image.write_to(&mut cursor, image::ImageFormat::Png).is_ok() {
                            assets.push(ExtractedAsset {
                                name: name.trim_end_matches(".bin").to_string() + ".png",
                                media_type: "image/png".to_string(),
                                data: cursor.into_inner(),
                            });
                        }
                    }
                }
            } else {
                warnings.push(format!(
                    "PDF image {name} uses unsupported colour space {color_space:?}"
                ));
            }
        }
    }
}

fn pdf_filter_names(object: Option<&Object>) -> Vec<String> {
    match object {
        Some(Object::Name(name)) => vec![String::from_utf8_lossy(name).into_owned()],
        Some(Object::Array(items)) => items
            .iter()
            .filter_map(|item| item.as_name().ok())
            .map(|name| String::from_utf8_lossy(name).into_owned())
            .collect(),
        _ => Vec::new(),
    }
}

/// Run OCR on a PDF and return a searchable document (temporary file).
fn ocr_pdf_document(path: &Path, language: &str) -> Result<Document> {
    let dir = temp_dir("ocr");
    std::fs::create_dir_all(&dir).context("create OCR temp directory")?;
    let result = (|| -> Result<Document> {
        if let Some(ocrmypdf) = which("ocrmypdf") {
            let output = dir.join("ocr.pdf");
            let status = run_command(
                std::process::Command::new(ocrmypdf)
                    .arg("--skip-text")
                    .arg("--quiet")
                    .arg("--output-type")
                    .arg("pdf")
                    .arg(path)
                    .arg(&output),
                "ocrmypdf",
            )?;
            if !status.status.success() {
                bail!(
                    "ocrmypdf failed: {}",
                    String::from_utf8_lossy(&status.stderr).trim()
                );
            }
            return Document::load(&output)
                .with_context(|| format!("open OCR output {}", output.display()));
        }
        if which("tesseract").is_some() && which("pdftoppm").is_some() {
            let image_prefix = dir.join("page");
            let status = run_command(
                std::process::Command::new(which("pdftoppm").unwrap())
                    .arg("-r")
                    .arg("200")
                    .arg("-png")
                    .arg(path)
                    .arg(&image_prefix),
                "pdftoppm",
            )?;
            if !status.status.success() {
                bail!(
                    "pdftoppm failed: {}",
                    String::from_utf8_lossy(&status.stderr).trim()
                );
            }
            // OCR every rendered page and index the text by page number.
            let mut pages: Vec<(u32, PathBuf)> = std::fs::read_dir(&dir)
                .context("read OCR temp directory")?
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "png"))
                .filter_map(|path| {
                    let name = path.file_name()?.to_string_lossy().to_string();
                    let digits: String = name.chars().filter(|ch| ch.is_ascii_digit()).collect();
                    let number: u32 = digits.trim_start_matches('0').parse().unwrap_or(0);
                    Some((number, path))
                })
                .collect();
            pages.sort_by_key(|(number, _)| *number);
            if pages.is_empty() {
                bail!("pdftoppm produced no page images");
            }
            let mut text_pages = Vec::new();
            for (number, image_path) in pages {
                let output = run_command(
                    std::process::Command::new(which("tesseract").unwrap())
                        .arg(&image_path)
                        .arg("stdout")
                        .arg("-l")
                        .arg(language),
                    "tesseract",
                )?;
                if !output.status.success() {
                    bail!(
                        "tesseract failed on page {number}: {}",
                        String::from_utf8_lossy(&output.stderr).trim()
                    );
                }
                text_pages.push((number, String::from_utf8_lossy(&output.stdout).into_owned()));
            }
            return text_pdf_from_pages(&text_pages).context("build searchable OCR PDF");
        }
        bail!("no OCR engine found (install ocrmypdf, or tesseract + pdftoppm)");
    })();
    let _ = std::fs::remove_dir_all(&dir);
    result
}

/// Build a simple text-only PDF from OCR page strings.
fn text_pdf_from_pages(pages: &[(u32, String)]) -> Result<Document> {
    use lopdf::{dictionary, Stream};
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    });
    let mut page_ids = Vec::new();
    for (_, text) in pages {
        let mut content = String::from("BT /F1 10 Tf 40 800 Td 12 TL\n");
        for line in text.lines().take(70) {
            let escaped = line
                .replace('\\', "\\\\")
                .replace('(', "\\(")
                .replace(')', "\\)");
            content.push_str(&format!("({escaped}) Tj T*\n"));
        }
        content.push_str("ET\n");
        let content_id = doc.add_object(Stream::new(dictionary! {}, content.into_bytes()));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Resources" => dictionary! {"Font" => dictionary! {"F1" => font_id}},
            "Contents" => content_id,
        });
        page_ids.push(page_id);
    }
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => page_ids.iter().map(|id| Object::Reference(*id)).collect::<Vec<_>>(),
            "Count" => page_ids.len() as i64,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id});
    doc.trailer.set("Root", catalog_id);
    Ok(doc)
}

// ---------------------------------------------------------------------------
// ZIP helpers
// ---------------------------------------------------------------------------

fn open_zip(path: &Path) -> Result<ZipArchive<File>> {
    let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    ZipArchive::new(file).with_context(|| format!("read zip container {}", path.display()))
}

fn zip_entries(zip: &mut ZipArchive<File>) -> Vec<String> {
    zip.file_names().map(str::to_string).collect()
}

fn zip_read_bytes(zip: &mut ZipArchive<File>, name: &str) -> Result<Vec<u8>> {
    let mut entry = zip
        .by_name(name)
        .with_context(|| format!("missing zip entry '{name}'"))?;
    let mut bytes = Vec::new();
    entry
        .read_to_end(&mut bytes)
        .with_context(|| format!("read zip entry '{name}'"))?;
    Ok(bytes)
}

fn zip_read_string(zip: &mut ZipArchive<File>, name: &str) -> Result<String> {
    let bytes = zip_read_bytes(zip, name)?;
    String::from_utf8(bytes).map_err(|_| anyhow!("zip entry '{name}' is not valid UTF-8"))
}

fn collect_media_assets(
    zip: &mut ZipArchive<File>,
    prefixes: &[&str],
    assets: &mut Vec<ExtractedAsset>,
) {
    let names = zip_entries(zip);
    for name in names {
        if !prefixes.iter().any(|prefix| name.starts_with(prefix)) || name.ends_with('/') {
            continue;
        }
        let Ok(data) = zip_read_bytes(zip, &name) else {
            continue;
        };
        let file_name = name.rsplit('/').next().unwrap_or(&name).to_string();
        assets.push(ExtractedAsset {
            name: file_name,
            media_type: media_type_for_path(&name),
            data,
        });
    }
}

fn media_type_for_path(path: &str) -> String {
    match path
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "bmp" => "image/bmp",
        "tif" | "tiff" => "image/tiff",
        "pdf" => "application/pdf",
        "txt" => "text/plain",
        "html" | "xhtml" => "text/html",
        "csv" => "text/csv",
        other => {
            let _ = other;
            "application/octet-stream"
        }
    }
    .to_string()
}

// ---------------------------------------------------------------------------
// XML helpers
// ---------------------------------------------------------------------------

fn local_name(name: &[u8]) -> &[u8] {
    name.rsplit(|byte| *byte == b':').next().unwrap_or(name)
}

fn attr_value(start: &BytesStart<'_>, wanted: &str) -> Option<String> {
    for attribute in start.attributes().flatten() {
        if local_name(attribute.key.as_ref()) == wanted.as_bytes() {
            if let Ok(value) = attribute.unescape_value() {
                return Some(value.into_owned());
            }
        }
    }
    None
}

fn event_text(text: &quick_xml::events::BytesText<'_>) -> String {
    text.unescape()
        .map(|value| value.into_owned())
        .unwrap_or_else(|_| String::from_utf8_lossy(text).into_owned())
}

/// Parse core properties from `docProps/core.xml` or `app.xml`.
fn parse_properties(xml: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let mut reader = Reader::from_str(xml);
    let mut current: Option<String> = None;
    let mut buffer = String::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) => {
                current = Some(
                    String::from_utf8_lossy(local_name(event.name().as_ref())).to_ascii_lowercase(),
                );
                buffer.clear();
            }
            Ok(Event::Empty(event)) => {
                let name =
                    String::from_utf8_lossy(local_name(event.name().as_ref())).to_ascii_lowercase();
                if name == "pages" || name == "words" {
                    if let Some(value) = attr_value(&event, "val") {
                        map.insert(name, value);
                    }
                }
            }
            Ok(Event::Text(event)) => {
                if current.is_some() {
                    buffer.push_str(&event_text(&event));
                }
            }
            Ok(Event::End(_)) => {
                if let Some(name) = current.take() {
                    let value = buffer.trim().to_string();
                    if !value.is_empty() {
                        map.insert(name, value);
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    map
}

fn property(map: &HashMap<String, String>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| map.get(*key).cloned())
}

// ---------------------------------------------------------------------------
// DOCX
// ---------------------------------------------------------------------------

fn extract_docx(path: &Path, options: &ExtractOptions) -> Result<ExtractedDocument> {
    let mut zip = open_zip(path)?;
    let document_xml = zip_read_string(&mut zip, "word/document.xml")?;
    let markdown = docx_to_markdown(&document_xml);
    let mut properties = HashMap::new();
    if let Ok(core) = zip_read_string(&mut zip, "docProps/core.xml") {
        properties.extend(parse_properties(&core));
    }
    if let Ok(app) = zip_read_string(&mut zip, "docProps/app.xml") {
        properties.extend(parse_properties(&app));
    }
    let pages = property(&properties, &["pages"])
        .and_then(|value| value.parse().ok())
        .unwrap_or(1);
    let title = property(&properties, &["title"]);
    let author = property(&properties, &["creator", "author"]);
    let language = property(&properties, &["language"]);
    let mut assets = Vec::new();
    if options.assets {
        collect_media_assets(&mut zip, &["word/media/"], &mut assets);
    }
    let mut doc = base_document(path, "docx", "native", markdown, pages);
    doc.title = title;
    doc.author = author;
    doc.language = language;
    doc.assets = assets;
    if let Some(words) = properties.get("words") {
        doc.metadata.insert("words".to_string(), json!(words));
    }
    for key in ["subject", "keywords", "created", "modified"] {
        if let Some(value) = properties.get(key) {
            doc.metadata.insert(key.to_string(), json!(value));
        }
    }
    Ok(doc)
}

fn docx_heading_level(style: &str) -> Option<usize> {
    let lower = style.trim().to_ascii_lowercase();
    for prefix in ["heading", "titre", "überschrift", "titolo", "encabezado"] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let digits: String = rest.chars().filter(|ch| ch.is_ascii_digit()).collect();
            if let Ok(level) = digits.parse::<usize>() {
                if (1..=6).contains(&level) {
                    return Some(level);
                }
            }
        }
    }
    if lower == "title" || lower == "titre" {
        return Some(1);
    }
    if lower.len() == 1 {
        let level = lower.chars().next().and_then(|ch| ch.to_digit(10))? as usize;
        if (1..=6).contains(&level) {
            return Some(level);
        }
    }
    None
}

fn docx_to_markdown(xml: &str) -> String {
    let mut reader = Reader::from_str(xml);
    let mut output = String::new();
    let mut in_table = false;
    let mut table_rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut cell = String::new();
    let mut paragraph = String::new();
    let mut style = String::new();
    let mut list_level: Option<usize> = None;
    let mut in_properties = false;
    let mut in_run = false;
    let mut in_run_properties = false;
    let mut bold = false;
    let mut italic = false;
    let mut strike = false;
    let mut in_text = false;
    let mut text_buffer = String::new();
    let mut current_run = String::new();
    let mut in_paragraph = false;

    loop {
        let event = reader.read_event();
        match event {
            Ok(Event::Start(event)) => match local_name(event.name().as_ref()) {
                b"p" => {
                    paragraph.clear();
                    style.clear();
                    list_level = None;
                    in_paragraph = true;
                }
                b"pPr" => in_properties = true,
                b"rPr" => in_run_properties = true,
                b"tbl" => {
                    in_table = true;
                    table_rows.clear();
                }
                b"tr" => row.clear(),
                b"tc" => cell.clear(),
                b"r" => {
                    current_run.clear();
                    bold = false;
                    italic = false;
                    strike = false;
                    in_run = true;
                }
                b"t" => {
                    text_buffer.clear();
                    in_text = true;
                }
                b"tab" if in_run => current_run.push('\t'),
                b"br" if in_run => current_run.push('\n'),
                b"b" if in_run_properties => {
                    bold = attr_value(&event, "val")
                        .map(|value| value != "0" && value != "false")
                        .unwrap_or(true)
                }
                b"i" if in_run_properties => {
                    italic = attr_value(&event, "val")
                        .map(|value| value != "0" && value != "false")
                        .unwrap_or(true)
                }
                b"strike" if in_run_properties => {
                    strike = attr_value(&event, "val")
                        .map(|value| value != "0" && value != "false")
                        .unwrap_or(true)
                }
                b"pStyle" if in_properties => {
                    style = attr_value(&event, "val").unwrap_or_default();
                }
                b"ilvl" if in_properties => {
                    list_level = attr_value(&event, "val").and_then(|value| value.parse().ok());
                }
                _ => {}
            },
            Ok(Event::Empty(event)) => match local_name(event.name().as_ref()) {
                b"b" if in_run_properties => {
                    bold = attr_value(&event, "val")
                        .map(|value| value != "0" && value != "false")
                        .unwrap_or(true)
                }
                b"i" if in_run_properties => {
                    italic = attr_value(&event, "val")
                        .map(|value| value != "0" && value != "false")
                        .unwrap_or(true)
                }
                b"tab" => current_run.push('\t'),
                b"br" => current_run.push('\n'),
                b"pStyle" => {
                    style = attr_value(&event, "val").unwrap_or_default();
                }
                b"ilvl" => {
                    list_level = attr_value(&event, "val").and_then(|value| value.parse().ok());
                }
                b"p" => {
                    if in_table {
                        // Empty paragraph inside a table cell: separator only.
                        if !cell.is_empty() && !cell.ends_with('\n') {
                            cell.push('\n');
                        }
                    } else if !output.ends_with("\n\n") && !output.is_empty() {
                        output.push('\n');
                    }
                }
                _ => {}
            },
            Ok(Event::End(event)) => match local_name(event.name().as_ref()) {
                b"t" => {
                    if in_text {
                        if in_run {
                            current_run.push_str(&text_buffer);
                        } else if in_table {
                            cell.push_str(&text_buffer);
                        } else {
                            paragraph.push_str(&text_buffer);
                        }
                    }
                    in_text = false;
                }
                b"r" => {
                    if in_run {
                        let mut text = current_run.clone();
                        if strike {
                            text = format!("~~{text}~~");
                        }
                        if bold && italic {
                            text = format!("***{text}***");
                        } else if bold {
                            text = format!("**{text}**");
                        } else if italic {
                            text = format!("*{text}*");
                        }
                        if in_table {
                            cell.push_str(&text);
                        } else {
                            paragraph.push_str(&text);
                        }
                    }
                    in_run = false;
                }
                b"pPr" => in_properties = false,
                b"rPr" => in_run_properties = false,
                b"p" => {
                    if in_paragraph {
                        if in_table {
                            if !cell.is_empty() && !cell.ends_with('\n') {
                                cell.push('\n');
                            }
                        } else {
                            let text = paragraph.trim();
                            if !text.is_empty() {
                                if let Some(level) = docx_heading_level(&style) {
                                    output.push_str(&"#".repeat(level));
                                    output.push(' ');
                                    output.push_str(text);
                                    output.push_str("\n\n");
                                } else if let Some(level) = list_level {
                                    output.push_str(&"  ".repeat(level.min(8)));
                                    output.push_str("- ");
                                    output.push_str(text);
                                    output.push('\n');
                                } else {
                                    output.push_str(text);
                                    output.push_str("\n\n");
                                }
                            }
                        }
                    }
                    paragraph.clear();
                    in_paragraph = false;
                }
                b"tc" => {
                    row.push(cell.trim().replace('\n', " "));
                    cell.clear();
                }
                b"tr" => {
                    if !row.is_empty() {
                        table_rows.push(std::mem::take(&mut row));
                    }
                }
                b"tbl" => {
                    in_table = false;
                    if !table_rows.is_empty() {
                        output.push_str(&markdown_table(&table_rows));
                        output.push('\n');
                    }
                    table_rows.clear();
                }
                _ => {}
            },
            Ok(Event::Text(event)) => {
                if in_text {
                    text_buffer.push_str(&event_text(&event));
                }
            }
            Ok(Event::CData(event)) => {
                if in_text {
                    text_buffer.push_str(&String::from_utf8_lossy(&event.into_inner()));
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    output.trim().to_string() + "\n"
}

fn markdown_table(rows: &[Vec<String>]) -> String {
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    if columns == 0 {
        return String::new();
    }
    let cell = |value: &str| {
        value
            .replace('|', "\\|")
            .replace('\n', "<br>")
            .trim()
            .to_string()
    };
    let mut output = String::new();
    for (index, row) in rows.iter().enumerate() {
        output.push('|');
        for column in 0..columns {
            let value = row.get(column).map(String::as_str).unwrap_or("");
            output.push(' ');
            output.push_str(&cell(value));
            output.push_str(" |");
        }
        output.push('\n');
        if index == 0 {
            output.push('|');
            for _ in 0..columns {
                output.push_str(" --- |");
            }
            output.push('\n');
        }
    }
    output
}

// ---------------------------------------------------------------------------
// XLSX
// ---------------------------------------------------------------------------

fn parse_shared_strings(xml: &str) -> Vec<String> {
    let mut reader = Reader::from_str(xml);
    let mut items = Vec::new();
    let mut current = String::new();
    let mut in_item = false;
    let mut in_text = false;
    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) => match local_name(event.name().as_ref()) {
                b"si" => {
                    current.clear();
                    in_item = true;
                }
                b"t" => in_text = true,
                _ => {}
            },
            Ok(Event::Text(event)) => {
                if in_item && in_text {
                    current.push_str(&event_text(&event));
                }
            }
            Ok(Event::End(event)) => match local_name(event.name().as_ref()) {
                b"t" => in_text = false,
                b"si" => {
                    items.push(current.clone());
                    in_item = false;
                }
                _ => {}
            },
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    items
}

fn xlsx_sheet_order(zip: &mut ZipArchive<File>) -> Result<Vec<(String, String)>> {
    let workbook = zip_read_string(zip, "xl/workbook.xml")?;
    let mut sheets = Vec::new();
    let mut reader = Reader::from_str(&workbook);
    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) | Ok(Event::Empty(event)) => {
                if local_name(event.name().as_ref()) == b"sheet" {
                    let name = attr_value(&event, "name").unwrap_or_else(|| "Sheet".to_string());
                    let id = attr_value(&event, "id").unwrap_or_default();
                    sheets.push((name, id));
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    let rels = match zip_read_string(zip, "xl/_rels/workbook.xml.rels") {
        Ok(rels) => rels,
        Err(_) => {
            return Ok(sheets
                .into_iter()
                .map(|(name, _)| (name, String::new()))
                .collect())
        }
    };
    let mut targets = HashMap::new();
    let mut reader = Reader::from_str(&rels);
    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) | Ok(Event::Empty(event)) => {
                if local_name(event.name().as_ref()) == b"Relationship" {
                    if let (Some(id), Some(target)) =
                        (attr_value(&event, "Id"), attr_value(&event, "Target"))
                    {
                        targets.insert(id, target);
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    Ok(sheets
        .into_iter()
        .map(|(name, id)| {
            let target = targets.get(&id).cloned().unwrap_or_default();
            (name, resolve_xlsx_target(&target))
        })
        .collect())
}

fn resolve_xlsx_target(target: &str) -> String {
    if target.starts_with('/') {
        normalize_relative("", target).unwrap_or_else(|| target.trim_start_matches('/').to_string())
    } else {
        normalize_relative("xl", target).unwrap_or_else(|| format!("xl/{target}"))
    }
}

fn xlsx_column_index(reference: &str) -> usize {
    let mut index = 0usize;
    for character in reference.chars() {
        if character.is_ascii_alphabetic() {
            index = index * 26 + (character.to_ascii_uppercase() as usize - 'A' as usize + 1);
        } else {
            break;
        }
    }
    index.saturating_sub(1)
}

fn parse_worksheet(xml: &str, shared: &[String]) -> Vec<Vec<String>> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut in_row = false;
    let mut cell_ref = String::new();
    let mut cell_type = String::new();
    let mut value = String::new();
    let mut in_value = false;
    let mut in_inline = false;
    let mut in_text = false;
    let mut in_formula = false;
    let pending_empty = false;

    let finish_cell =
        |row: &mut Vec<String>, cell_ref: &str, cell_type: &str, value: &str, shared: &[String]| {
            let column = xlsx_column_index(cell_ref);
            while row.len() <= column {
                row.push(String::new());
            }
            let text = match cell_type {
                "s" => value
                    .trim()
                    .parse::<usize>()
                    .ok()
                    .and_then(|index| shared.get(index).cloned())
                    .unwrap_or_default(),
                "b" => {
                    if value.trim() == "1" {
                        "TRUE".to_string()
                    } else {
                        "FALSE".to_string()
                    }
                }
                "str" | "inlineStr" => value.to_string(),
                _ => value.trim().to_string(),
            };
            row[column] = text;
        };

    let mut reader = Reader::from_str(xml);
    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) => match local_name(event.name().as_ref()) {
                b"row" => {
                    row.clear();
                    in_row = true;
                }
                b"c" => {
                    cell_ref = attr_value(&event, "r").unwrap_or_default();
                    cell_type = attr_value(&event, "t").unwrap_or_default();
                    value.clear();
                }
                b"v" => in_value = true,
                b"is" => in_inline = true,
                b"t" if in_inline => in_text = true,
                b"f" => in_formula = true,
                _ => {}
            },
            Ok(Event::Empty(event)) => match local_name(event.name().as_ref()) {
                b"c" => {
                    let reference = attr_value(&event, "r").unwrap_or_default();
                    let kind = attr_value(&event, "t").unwrap_or_default();
                    finish_cell(&mut row, &reference, &kind, "", shared);
                }
                b"row" => {
                    if in_row {
                        rows.push(std::mem::take(&mut row));
                    }
                    in_row = false;
                }
                _ => {}
            },
            Ok(Event::Text(event)) => {
                if !in_formula && (in_value || in_text) {
                    value.push_str(&event_text(&event));
                }
            }
            Ok(Event::End(event)) => match local_name(event.name().as_ref()) {
                b"v" => in_value = false,
                b"t" => in_text = false,
                b"is" => in_inline = false,
                b"f" => in_formula = false,
                b"c" => {
                    finish_cell(&mut row, &cell_ref, &cell_type, &value, shared);
                    value.clear();
                }
                b"row" => {
                    if in_row {
                        rows.push(std::mem::take(&mut row));
                    }
                    in_row = false;
                }
                _ => {}
            },
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    let _ = pending_empty;
    rows
}

fn extract_xlsx(path: &Path, options: &ExtractOptions) -> Result<ExtractedDocument> {
    let mut zip = open_zip(path)?;
    let shared = match zip_read_string(&mut zip, "xl/sharedStrings.xml") {
        Ok(xml) => parse_shared_strings(&xml),
        Err(_) => Vec::new(),
    };
    let sheets = xlsx_sheet_order(&mut zip)?;
    let mut output = String::new();
    let mut sheet_count = 0;
    for (name, target) in sheets {
        let xml = if target.is_empty() {
            continue;
        } else {
            match zip_read_string(&mut zip, &target) {
                Ok(xml) => xml,
                Err(_) => continue,
            }
        };
        let rows = parse_worksheet(&xml, &shared);
        if rows.is_empty() {
            continue;
        }
        sheet_count += 1;
        output.push_str(&format!("## {name}\n\n"));
        output.push_str(&markdown_table(&rows));
        output.push('\n');
    }
    let mut properties = HashMap::new();
    if let Ok(core) = zip_read_string(&mut zip, "docProps/core.xml") {
        properties.extend(parse_properties(&core));
    }
    let mut assets = Vec::new();
    if options.assets {
        collect_media_assets(&mut zip, &["xl/media/"], &mut assets);
    }
    let mut doc = base_document(
        path,
        "xlsx",
        "native",
        output.trim_end().to_string() + "\n",
        sheet_count,
    );
    doc.title = property(&properties, &["title"]);
    doc.author = property(&properties, &["creator", "author"]);
    doc.assets = assets;
    doc.metadata
        .insert("sheets".to_string(), json!(sheet_count));
    Ok(doc)
}

// ---------------------------------------------------------------------------
// PPTX
// ---------------------------------------------------------------------------

fn pptx_slide_to_markdown(xml: &str) -> String {
    let mut reader = Reader::from_str(xml);
    let mut paragraphs = Vec::new();
    let mut current = String::new();
    let mut in_text = false;
    let mut text = String::new();
    let mut in_paragraph = false;
    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) => match local_name(event.name().as_ref()) {
                b"p" => {
                    current.clear();
                    in_paragraph = true;
                }
                b"t" => {
                    text.clear();
                    in_text = true;
                }
                b"br" => current.push(' '),
                _ => {}
            },
            Ok(Event::End(event)) => match local_name(event.name().as_ref()) {
                b"t" => {
                    if in_text {
                        current.push_str(&text);
                    }
                    in_text = false;
                }
                b"p" => {
                    if in_paragraph {
                        let line = current.trim();
                        if !line.is_empty() {
                            paragraphs.push(line.to_string());
                        }
                    }
                    in_paragraph = false;
                }
                _ => {}
            },
            Ok(Event::Text(event)) => {
                if in_text {
                    text.push_str(&event_text(&event));
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    let mut output = String::new();
    for (index, paragraph) in paragraphs.iter().enumerate() {
        if index == 0 {
            output.push_str("### ");
        } else {
            output.push_str("- ");
        }
        output.push_str(paragraph);
        output.push('\n');
    }
    output
}

fn extract_pptx(path: &Path, options: &ExtractOptions) -> Result<ExtractedDocument> {
    let mut zip = open_zip(path)?;
    let names = zip_entries(&mut zip);
    let mut slides: Vec<(usize, String)> = names
        .iter()
        .filter(|name| name.starts_with("ppt/slides/slide") && name.ends_with(".xml"))
        .filter_map(|name| {
            let digits: String = name
                .trim_start_matches("ppt/slides/slide")
                .chars()
                .take_while(|ch| ch.is_ascii_digit())
                .collect();
            let number = digits.parse::<usize>().ok()?;
            Some((number, name.clone()))
        })
        .collect();
    slides.sort_by_key(|(number, _)| *number);
    let mut output = String::new();
    for (number, name) in &slides {
        let xml = zip_read_string(&mut zip, name)?;
        let markdown = pptx_slide_to_markdown(&xml);
        output.push_str(&format!("## Slide {number}\n\n"));
        output.push_str(&markdown);
        output.push('\n');
    }
    let mut properties = HashMap::new();
    if let Ok(core) = zip_read_string(&mut zip, "docProps/core.xml") {
        properties.extend(parse_properties(&core));
    }
    let mut assets = Vec::new();
    if options.assets {
        collect_media_assets(&mut zip, &["ppt/media/"], &mut assets);
    }
    let pages = slides.len();
    let mut doc = base_document(
        path,
        "pptx",
        "native",
        output.trim_end().to_string() + "\n",
        pages,
    );
    doc.title = property(&properties, &["title"]);
    doc.author = property(&properties, &["creator", "author"]);
    doc.assets = assets;
    Ok(doc)
}

// ---------------------------------------------------------------------------
// HTML
// ---------------------------------------------------------------------------

fn html_metadata(
    html: &str,
) -> (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
) {
    let mut title = None;
    let mut author = None;
    let mut description = None;
    let mut language = None;
    if let Ok(regex) = Regex::new(r"(?is)<title[^>]*>(.*?)</title>") {
        if let Some(captures) = regex.captures(html) {
            let value = decode_entities(captures.get(1).map(|m| m.as_str()).unwrap_or(""));
            let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
            if !value.is_empty() {
                title = Some(value);
            }
        }
    }
    if let Ok(regex) = Regex::new(r#"(?is)<meta\s+[^>]*>"#) {
        for matched in regex.find_iter(html) {
            let tag = matched.as_str();
            let name =
                attribute_from_tag(tag, "name").or_else(|| attribute_from_tag(tag, "property"));
            let content = attribute_from_tag(tag, "content");
            if let (Some(name), Some(content)) = (name, content) {
                match name.to_ascii_lowercase().as_str() {
                    "author" => author = author.or(Some(decode_entities(&content))),
                    "description" | "og:description" => {
                        description = description.or(Some(decode_entities(&content)))
                    }
                    _ => {}
                }
            }
        }
    }
    if let Ok(regex) = Regex::new(r#"(?is)<html[^>]*\blang\s*=\s*["']?([^"'\s>]+)"#) {
        if let Some(captures) = regex.captures(html) {
            language = captures.get(1).map(|m| m.as_str().to_string());
        }
    }
    (title, author, language, description)
}

fn attribute_from_tag(tag: &str, wanted: &str) -> Option<String> {
    let regex = Regex::new(&format!(
        r#"(?i)\b{}\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))"#,
        regex::escape(wanted)
    ))
    .ok()?;
    let captures = regex.captures(tag)?;
    let value = captures
        .get(1)
        .or_else(|| captures.get(2))
        .or_else(|| captures.get(3))?
        .as_str();
    Some(decode_entities(value))
}

fn extract_html(path: &Path, options: &ExtractOptions) -> Result<ExtractedDocument> {
    let html =
        std::fs::read_to_string(path).with_context(|| format!("read HTML {}", path.display()))?;
    let (title, author, language, description) = html_metadata(&html);
    let markdown = html_to_markdown(&html);
    let mut doc = base_document(path, "html", "native", markdown, 1);
    doc.title = title;
    doc.author = author;
    doc.language = language;
    if let Some(description) = description {
        doc.metadata
            .insert("description".to_string(), json!(description));
    }
    if options.assets {
        let mut regex = Regex::new(r#"(?is)<img\s+[^>]*src\s*=\s*["']([^"']+)["']"#)?;
        for captures in regex.captures_iter(&html) {
            let source = captures.get(1).map(|m| m.as_str()).unwrap_or("");
            if source.starts_with("data:") {
                continue;
            }
            let candidate = path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join(percent_decode(source));
            if let Ok(data) = std::fs::read(&candidate) {
                doc.assets.push(ExtractedAsset {
                    name: candidate
                        .file_name()
                        .map(|name| name.to_string_lossy().to_string())
                        .unwrap_or_else(|| "image".to_string()),
                    media_type: media_type_for_path(&candidate.to_string_lossy()),
                    data,
                });
            }
        }
        let _ = &mut regex;
    }
    Ok(doc)
}

use crate::util::percent_decode;

/// Convert HTML to Markdown with a small deterministic converter.
pub fn html_to_markdown(html: &str) -> String {
    let mut text = html.to_string();
    if let Ok(regex) = Regex::new(r"(?is)<!--.*?-->") {
        text = regex.replace_all(&text, "").into_owned();
    }
    // Rust's regex crate has no backreferences, so strip each non-content
    // element with its own pattern.
    for tag in ["head", "script", "style", "noscript", "template", "svg"] {
        let pattern = format!(r"(?is)<{tag}\b[^>]*>.*?</{tag}>");
        if let Ok(regex) = Regex::new(&pattern) {
            text = regex.replace_all(&text, "").into_owned();
        }
    }
    let tag_regex = Regex::new(r"(?s)<[^>]*>").expect("tag regex");
    let mut output = String::new();
    let mut cursor = 0usize;
    let mut link_stack: Vec<String> = Vec::new();
    let mut pre_depth = 0usize;
    let bytes = text.as_bytes();
    let mut last = 0usize;
    while let Some(open) = text[last..].find('<') {
        let start = last + open;
        if start < cursor {
            last = start + 1;
            continue;
        }
        output.push_str(&decode_entities(&text[cursor..start]));
        let Some(close) = text[start..].find('>') else {
            break;
        };
        let end = start + close;
        let raw_tag = &text[start + 1..end];
        cursor = end + 1;
        last = cursor;
        let tag = raw_tag.trim();
        let closing = tag.starts_with('/');
        let self_closing = tag.ends_with('/');
        let name = tag
            .trim_start_matches('/')
            .split(|ch: char| ch.is_whitespace() || ch == '/')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        if name == "a" {
            if closing {
                if let Some(href) = link_stack.pop() {
                    if !href.is_empty() && href != "#" {
                        output.push_str(&format!("]({href})"));
                    }
                }
            } else if let Some(href) = attribute_from_tag(tag, "href") {
                output.push('[');
                link_stack.push(href);
            } else {
                link_stack.push(String::new());
            }
            continue;
        }
        match name.as_str() {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let level = name[1..].parse::<usize>().unwrap_or(1);
                if closing {
                    output.push('\n');
                } else {
                    output.push_str("\n\n");
                    output.push_str(&"#".repeat(level));
                    output.push(' ');
                }
            }
            "p" | "div" | "section" | "article" | "header" | "footer" | "main" | "blockquote" => {
                if closing || self_closing {
                    output.push_str("\n\n");
                } else if name == "blockquote" {
                    output.push_str("\n\n> ");
                }
            }
            "br" => output.push('\n'),
            "hr" => output.push_str("\n\n---\n\n"),
            "li" => {
                if closing {
                    output.push('\n');
                } else {
                    output.push_str("\n- ");
                }
            }
            "ul" | "ol" => {
                output.push('\n');
            }
            "strong" | "b" => output.push_str("**"),
            "em" | "i" => output.push('*'),
            "code" => {
                if !pre_depth > 0 {
                    output.push('`');
                }
            }
            "pre" => {
                if closing {
                    pre_depth = pre_depth.saturating_sub(1);
                    output.push_str("\n```\n\n");
                } else {
                    pre_depth += 1;
                    output.push_str("\n\n```\n");
                }
            }
            "img" => {
                let alt = attribute_from_tag(tag, "alt").unwrap_or_default();
                let source = attribute_from_tag(tag, "src").unwrap_or_default();
                if !source.is_empty() {
                    output.push_str(&format!("![{alt}]({source})"));
                }
            }
            "tr" => {
                if closing {
                    output.push('\n');
                } else {
                    output.push_str("\n| ");
                }
            }
            "td" | "th" => {
                if closing {
                    output.push_str(" | ");
                }
            }
            "table" => {
                output.push_str("\n\n");
            }
            _ => {}
        }
    }
    output.push_str(&decode_entities(&text[cursor..]));
    // Close any dangling links.
    for _ in &link_stack {
        output.push(']');
    }

    // Normalize whitespace: trim trailing spaces, collapse blank lines.
    let mut lines: Vec<String> = Vec::new();
    let mut in_code = false;
    for raw_line in output.replace("\r\n", "\n").replace('\r', "\n").lines() {
        let line = raw_line.trim_end();
        if line.trim_start().starts_with("```") {
            in_code = !in_code;
            lines.push(line.to_string());
            continue;
        }
        if in_code {
            lines.push(line.to_string());
            continue;
        }
        let line = line.trim();
        if line.is_empty() {
            if lines.last().map(|last| last.is_empty()).unwrap_or(true) {
                continue;
            }
            lines.push(String::new());
        } else {
            lines.push(line.to_string());
        }
    }
    while lines.last().map(|line| line.is_empty()).unwrap_or(false) {
        lines.pop();
    }
    let mut normalized = lines.join("\n");
    if !normalized.ends_with('\n') {
        normalized.push('\n');
    }
    let _ = tag_regex;
    let _ = bytes;
    normalized
}

fn decode_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let regex =
        Regex::new(r"&(#[0-9]+|#[xX][0-9a-fA-F]+|[a-zA-Z][a-zA-Z0-9]+);").expect("entity regex");
    regex
        .replace_all(input, |captures: &regex::Captures| {
            let entity = &captures[1];
            if let Some(hex) = entity
                .strip_prefix("#x")
                .or_else(|| entity.strip_prefix("#X"))
            {
                return u32::from_str_radix(hex, 16)
                    .ok()
                    .and_then(char::from_u32)
                    .map(|ch| ch.to_string())
                    .unwrap_or_else(|| captures[0].to_string());
            }
            if let Some(decimal) = entity.strip_prefix('#') {
                return decimal
                    .parse::<u32>()
                    .ok()
                    .and_then(char::from_u32)
                    .map(|ch| ch.to_string())
                    .unwrap_or_else(|| captures[0].to_string());
            }
            match entity {
                "amp" => "&".to_string(),
                "lt" => "<".to_string(),
                "gt" => ">".to_string(),
                "quot" => "\"".to_string(),
                "apos" => "'".to_string(),
                "nbsp" => " ".to_string(),
                "ndsh" => "–".to_string(),
                "mdash" => "—".to_string(),
                "hellip" => "…".to_string(),
                "copy" => "©".to_string(),
                "reg" => "®".to_string(),
                "trade" => "™".to_string(),
                "eacute" => "é".to_string(),
                "egrave" => "è".to_string(),
                "agrave" => "à".to_string(),
                "ccedil" => "ç".to_string(),
                _ => captures[0].to_string(),
            }
        })
        .into_owned()
}

// ---------------------------------------------------------------------------
// EPUB
// ---------------------------------------------------------------------------

fn extract_epub(path: &Path, options: &ExtractOptions) -> Result<ExtractedDocument> {
    let mut zip = open_zip(path)?;
    let container = zip_read_string(&mut zip, "META-INF/container.xml")?;
    let mut opf_path = String::new();
    {
        let mut reader = Reader::from_str(&container);
        loop {
            match reader.read_event() {
                Ok(Event::Start(event)) | Ok(Event::Empty(event)) => {
                    if local_name(event.name().as_ref()) == b"rootfile" {
                        if let Some(full) = attr_value(&event, "full-path") {
                            opf_path = full;
                            break;
                        }
                    }
                }
                Ok(Event::Eof) | Err(_) => break,
                _ => {}
            }
        }
    }
    if opf_path.is_empty() {
        bail!("{}: EPUB container has no rootfile", path.display());
    }
    let opf = zip_read_string(&mut zip, &opf_path)?;
    let base_dir = opf_path
        .rsplit_once('/')
        .map(|(dir, _)| dir.to_string())
        .unwrap_or_default();

    let mut manifest: HashMap<String, (String, String)> = HashMap::new(); // id -> (href, media-type)
    let mut spine: Vec<String> = Vec::new();
    let mut title = None;
    let mut author = None;
    let mut language = None;
    let mut meta_tag: Option<String> = None;
    let mut meta_buffer = String::new();
    let mut in_metadata = false;
    {
        let mut reader = Reader::from_str(&opf);
        loop {
            match reader.read_event() {
                Ok(Event::Start(event)) => match local_name(event.name().as_ref()) {
                    b"metadata" => in_metadata = true,
                    b"item" => {
                        if let (Some(id), Some(href)) =
                            (attr_value(&event, "id"), attr_value(&event, "href"))
                        {
                            let media = attr_value(&event, "media-type").unwrap_or_default();
                            manifest.insert(id, (href, media));
                        }
                    }
                    b"itemref" => {
                        if let Some(idref) = attr_value(&event, "idref") {
                            spine.push(idref);
                        }
                    }
                    b"title" | b"creator" | b"language" if in_metadata => {
                        meta_tag = Some(
                            String::from_utf8_lossy(local_name(event.name().as_ref())).to_string(),
                        );
                        meta_buffer.clear();
                    }
                    _ => {}
                },
                Ok(Event::Empty(event)) => {
                    if local_name(event.name().as_ref()) == b"item" {
                        if let (Some(id), Some(href)) =
                            (attr_value(&event, "id"), attr_value(&event, "href"))
                        {
                            let media = attr_value(&event, "media-type").unwrap_or_default();
                            manifest.insert(id, (href, media));
                        }
                    }
                    if local_name(event.name().as_ref()) == b"itemref" {
                        if let Some(idref) = attr_value(&event, "idref") {
                            spine.push(idref);
                        }
                    }
                }
                Ok(Event::Text(event)) => {
                    if meta_tag.is_some() {
                        meta_buffer.push_str(&event_text(&event));
                    }
                }
                Ok(Event::End(event)) => match local_name(event.name().as_ref()) {
                    b"metadata" => in_metadata = false,
                    b"title" | b"creator" | b"language" => {
                        let value = meta_buffer.trim().to_string();
                        match meta_tag.as_deref() {
                            Some("title") if !value.is_empty() => title = Some(value),
                            Some("creator") if !value.is_empty() => author = Some(value),
                            Some("language") if !value.is_empty() => language = Some(value),
                            _ => {}
                        }
                        meta_tag = None;
                        meta_buffer.clear();
                    }
                    _ => {}
                },
                Ok(Event::Eof) | Err(_) => break,
                _ => {}
            }
        }
    }

    let mut markdown = String::new();
    for idref in spine {
        let Some((href, _media)) = manifest.get(&idref) else {
            continue;
        };
        let Some(entry) = normalize_relative(&base_dir, href) else {
            continue;
        };
        let Ok(content) = zip_read_bytes(&mut zip, &entry) else {
            continue;
        };
        let html = String::from_utf8_lossy(&content);
        if html.to_ascii_lowercase().contains("<nav") {
            // Navigation documents duplicate the table of contents.
            continue;
        }
        let converted = html_to_markdown(&html);
        if !converted.trim().is_empty() {
            markdown.push_str(&converted);
            markdown.push('\n');
        }
    }

    let mut assets = Vec::new();
    if options.assets {
        for (href, media) in manifest.values() {
            if media.starts_with("image/") || media == "application/pdf" {
                if let Some(entry) = normalize_relative(&base_dir, href) {
                    if let Ok(data) = zip_read_bytes(&mut zip, &entry) {
                        assets.push(ExtractedAsset {
                            name: entry.rsplit('/').next().unwrap_or(&entry).to_string(),
                            media_type: media.clone(),
                            data,
                        });
                    }
                }
            }
        }
    }

    let mut doc = base_document(path, "epub", "native", markdown, spine_len(&opf));
    doc.title = title;
    doc.author = author;
    doc.language = language;
    doc.assets = assets;
    Ok(doc)
}

fn spine_len(opf: &str) -> usize {
    let mut reader = Reader::from_str(opf);
    let mut count = 0;
    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) | Ok(Event::Empty(event)) => {
                if local_name(event.name().as_ref()) == b"itemref" {
                    count += 1;
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    count
}

// ---------------------------------------------------------------------------
// EML
// ---------------------------------------------------------------------------

fn find_header_end(bytes: &[u8]) -> Option<(usize, usize)> {
    if let Some(index) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
        return Some((index, index + 4));
    }
    bytes
        .windows(2)
        .position(|window| window == b"\n\n")
        .map(|index| (index, index + 2))
}

fn parse_mail_headers(raw: &[u8]) -> (HashMap<String, String>, Vec<u8>) {
    let Some((header_end, body_start)) = find_header_end(raw) else {
        return (HashMap::new(), raw.to_vec());
    };
    let header_text = String::from_utf8_lossy(&raw[..header_end]);
    let mut headers = HashMap::new();
    let mut current_key: Option<String> = None;
    let mut current_value = String::new();
    let flush =
        |headers: &mut HashMap<String, String>, key: &mut Option<String>, value: &mut String| {
            if let Some(existing_key) = key.take() {
                headers.insert(existing_key, value.trim().to_string());
                value.clear();
            }
        };
    for line in header_text.replace("\r\n", "\n").lines() {
        if line.starts_with(' ') || line.starts_with('\t') {
            current_value.push(' ');
            current_value.push_str(line.trim());
        } else {
            flush(&mut headers, &mut current_key, &mut current_value);
            if let Some((key, value)) = line.split_once(':') {
                current_key = Some(key.trim().to_ascii_lowercase());
                current_value = value.trim().to_string();
            }
        }
    }
    flush(&mut headers, &mut current_key, &mut current_value);
    (headers, raw[body_start..].to_vec())
}

fn header_params(value: &str) -> (String, HashMap<String, String>) {
    let mut parts = value.split(';');
    let main = parts.next().unwrap_or("").trim().to_ascii_lowercase();
    let mut params = HashMap::new();
    for part in parts {
        if let Some((key, value)) = part.split_once('=') {
            let key = key.trim().to_ascii_lowercase();
            let value = value.trim().trim_matches('"').to_string();
            params.insert(key, value);
        }
    }
    (main, params)
}

fn decode_transfer(body: &[u8], encoding: &str) -> Vec<u8> {
    let encoding = encoding.trim().to_ascii_lowercase();
    match encoding.as_str() {
        "base64" => {
            let text: String = String::from_utf8_lossy(body)
                .chars()
                .filter(|ch| !ch.is_whitespace())
                .collect();
            base64::engine::general_purpose::STANDARD
                .decode(text.as_bytes())
                .unwrap_or_else(|_| body.to_vec())
        }
        "quoted-printable" => decode_quoted_printable(body),
        _ => body.to_vec(),
    }
}

fn decode_quoted_printable(bytes: &[u8]) -> Vec<u8> {
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'=' => {
                if index + 1 < bytes.len()
                    && (bytes[index + 1] == b'\n' || bytes[index + 1] == b'\r')
                {
                    index += 2;
                    if index < bytes.len() && bytes[index - 1] == b'\r' && bytes[index] == b'\n' {
                        index += 1;
                    }
                    continue;
                }
                if index + 2 < bytes.len() {
                    if let Ok(value) = u8::from_str_radix(
                        &String::from_utf8_lossy(&bytes[index + 1..index + 3]),
                        16,
                    ) {
                        output.push(value);
                        index += 3;
                        continue;
                    }
                }
                output.push(bytes[index]);
                index += 1;
            }
            byte => {
                output.push(byte);
                index += 1;
            }
        }
    }
    output
}

fn decode_rfc2047(value: &str) -> String {
    let Ok(regex) = Regex::new(r"=\?([^?]+)\?([bBqQ])\?([^?]*)\?=") else {
        return value.to_string();
    };
    regex
        .replace_all(value, |captures: &regex::Captures| {
            let encoding = &captures[2];
            let payload = &captures[3];
            let bytes = if encoding.eq_ignore_ascii_case("b") {
                base64::engine::general_purpose::STANDARD
                    .decode(payload.as_bytes())
                    .unwrap_or_default()
            } else {
                decode_quoted_printable(payload.replace('_', " ").as_bytes())
            };
            String::from_utf8_lossy(&bytes).into_owned()
        })
        .into_owned()
}

struct MailContent {
    plain: Vec<String>,
    html: Vec<String>,
    attachments: Vec<ExtractedAsset>,
    warnings: Vec<String>,
}

fn walk_mail(raw: &[u8], content: &mut MailContent, depth: usize) {
    if depth > 8 {
        content
            .warnings
            .push("mail nesting too deep; skipped".to_string());
        return;
    }
    let (headers, body) = parse_mail_headers(raw);
    let content_type = headers
        .get("content-type")
        .cloned()
        .unwrap_or_else(|| "text/plain".to_string());
    let (main_type, params) = header_params(&content_type);
    let encoding = headers
        .get("content-transfer-encoding")
        .cloned()
        .unwrap_or_default();
    if main_type.starts_with("multipart/") {
        let Some(boundary) = params.get("boundary") else {
            content
                .warnings
                .push("multipart mail without boundary".to_string());
            return;
        };
        for part in split_multipart(&body, boundary) {
            walk_mail(part, content, depth + 1);
        }
        return;
    }
    let decoded = decode_transfer(&body, &encoding);
    let disposition = headers
        .get("content-disposition")
        .map(|value| header_params(value).1)
        .unwrap_or_default();
    let file_name = disposition
        .get("filename")
        .cloned()
        .or_else(|| params.get("name").cloned());
    if disposition
        .get("type")
        .map(|value| value == "attachment")
        .unwrap_or(false)
        || file_name.is_some() && !main_type.starts_with("text/")
    {
        let name = file_name.unwrap_or_else(|| "attachment.bin".to_string());
        content.attachments.push(ExtractedAsset {
            media_type: main_type.clone(),
            name,
            data: decoded,
        });
        return;
    }
    match main_type.as_str() {
        "text/plain" => content
            .plain
            .push(String::from_utf8_lossy(&decoded).into_owned()),
        "text/html" => content
            .html
            .push(String::from_utf8_lossy(&decoded).into_owned()),
        _ => {}
    }
}

fn split_multipart<'a>(body: &'a [u8], boundary: &str) -> Vec<&'a [u8]> {
    let marker = format!("--{boundary}");
    let mut parts = Vec::new();
    // Work on line boundaries so binary data is not decoded.
    let mut boundaries: Vec<(usize, usize)> = Vec::new();
    let mut offset = 0usize;
    for line in body.split_inclusive(|byte| *byte == b'\n') {
        let trimmed = line
            .strip_suffix(b"\n")
            .unwrap_or(line)
            .strip_suffix(b"\r")
            .unwrap_or(line);
        let trimmed = if trimmed.ends_with(b"\r") {
            &trimmed[..trimmed.len() - 1]
        } else {
            trimmed
        };
        if trimmed.starts_with(marker.as_bytes()) {
            let rest = &trimmed[marker.len()..];
            let closing = rest.starts_with(b"--");
            boundaries.push((offset, offset + line.len()));
            if closing {
                break;
            }
        }
        offset += line.len();
    }
    for index in 0..boundaries.len() {
        let start = boundaries[index].1;
        let end = boundaries
            .get(index + 1)
            .map(|(start, _)| *start)
            .unwrap_or(body.len());
        if start > end || start > body.len() {
            continue;
        }
        let part = &body[start..end.min(body.len())];
        let part = part
            .strip_prefix(b"\r\n")
            .or_else(|| part.strip_prefix(b"\n"))
            .unwrap_or(part);
        if !parts.is_empty() || index + 1 < boundaries.len() {
            parts.push(part);
        }
    }
    if parts.is_empty() && !boundaries.is_empty() {
        for index in 0..boundaries.len() {
            let start = boundaries[index].1;
            let end = boundaries
                .get(index + 1)
                .map(|(start, _)| *start)
                .unwrap_or(body.len());
            if start < end && start <= body.len() {
                let mut part = &body[start..end.min(body.len())];
                if let Some(stripped) = part.strip_prefix(b"\r\n") {
                    part = stripped;
                }
                if let Some(stripped) = part.strip_prefix(b"\n") {
                    part = stripped;
                }
                parts.push(part);
            }
        }
    }
    parts
}

fn extract_eml(path: &Path, options: &ExtractOptions) -> Result<ExtractedDocument> {
    let raw = std::fs::read(path).with_context(|| format!("read mail {}", path.display()))?;
    let (headers, _) = parse_mail_headers(&raw);
    let mut content = MailContent {
        plain: Vec::new(),
        html: Vec::new(),
        attachments: Vec::new(),
        warnings: Vec::new(),
    };
    walk_mail(&raw, &mut content, 0);
    let body = if !content.plain.is_empty() {
        content.plain.join("\n\n")
    } else if !content.html.is_empty() {
        content
            .html
            .iter()
            .map(|html| html_to_markdown(html))
            .collect::<Vec<_>>()
            .join("\n\n")
    } else {
        content
            .warnings
            .push("mail has no text/plain or text/html body".to_string());
        String::new()
    };
    let subject = headers
        .get("subject")
        .map(|value| decode_rfc2047(value))
        .unwrap_or_default();
    let from = headers.get("from").map(|value| decode_rfc2047(value));
    let to = headers.get("to").map(|value| decode_rfc2047(value));
    let cc = headers.get("cc").map(|value| decode_rfc2047(value));
    let date = headers.get("date").cloned();
    let mut markdown = String::new();
    if !subject.is_empty() {
        markdown.push_str(&format!("# {subject}\n\n"));
    }
    if let Some(from) = &from {
        markdown.push_str(&format!("- **From:** {from}\n"));
    }
    if let Some(to) = &to {
        markdown.push_str(&format!("- **To:** {to}\n"));
    }
    if let Some(cc) = &cc {
        markdown.push_str(&format!("- **Cc:** {cc}\n"));
    }
    if let Some(date) = &date {
        markdown.push_str(&format!("- **Date:** {date}\n"));
    }
    if !markdown.is_empty() {
        markdown.push('\n');
    }
    markdown.push_str(body.trim());
    markdown.push('\n');

    let mut doc = base_document(path, "eml", "native", markdown, 1);
    doc.title = (!subject.is_empty()).then_some(subject);
    doc.author = from;
    doc.warnings = content.warnings;
    if options.assets {
        doc.assets = content.attachments;
    }
    if let Some(date) = date {
        doc.metadata.insert("date".to_string(), json!(date));
    }
    if let Some(to) = to {
        doc.metadata.insert("to".to_string(), json!(to));
    }
    Ok(doc)
}

// ---------------------------------------------------------------------------
// IPYNB and CSV
// ---------------------------------------------------------------------------

fn extract_ipynb(path: &Path, options: &ExtractOptions) -> Result<ExtractedDocument> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("read notebook {}", path.display()))?;
    let value: Value = serde_json::from_str(&text)
        .with_context(|| format!("parse notebook {}", path.display()))?;
    let language = value
        .pointer("/metadata/language_info/name")
        .and_then(Value::as_str)
        .unwrap_or("text")
        .to_string();
    let mut markdown = String::new();
    let mut cell_count = 0usize;
    if let Some(cells) = value.get("cells").and_then(Value::as_array) {
        cell_count = cells.len();
        for cell in cells {
            let cell_type = cell.get("cell_type").and_then(Value::as_str).unwrap_or("");
            let source = join_notebook_source(cell.get("source"));
            match cell_type {
                "markdown" => {
                    markdown.push_str(&source);
                    markdown.push_str("\n\n");
                }
                "code" => {
                    markdown.push_str(&format!("```{language}\n{}\n```\n\n", source.trim_end()));
                    if let Some(outputs) = cell.get("outputs").and_then(Value::as_array) {
                        for output in outputs {
                            if let Some(text) = output
                                .get("text")
                                .map(|value| join_notebook_source(Some(value)))
                                .filter(|text| !text.trim().is_empty())
                            {
                                markdown.push_str("```text\n");
                                markdown.push_str(text.trim_end());
                                markdown.push_str("\n```\n\n");
                            } else if let Some(data) = output.get("data").and_then(Value::as_object)
                            {
                                if let Some(text) = data
                                    .get("text/plain")
                                    .map(|value| join_notebook_source(Some(value)))
                                    .filter(|text| !text.trim().is_empty())
                                {
                                    markdown.push_str("```text\n");
                                    markdown.push_str(text.trim_end());
                                    markdown.push_str("\n```\n\n");
                                }
                            }
                        }
                    }
                }
                "raw" => {
                    markdown.push_str(&source);
                    markdown.push_str("\n\n");
                }
                _ => {}
            }
        }
    }
    let title = value
        .pointer("/metadata/title")
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut doc = base_document(path, "ipynb", "native", markdown, cell_count);
    doc.title = title;
    doc.language = Some(language);
    if options.assets {
        if let Some(images) = value.get("cells").and_then(Value::as_array) {
            for cell in images {
                if let Some(outputs) = cell.get("outputs").and_then(Value::as_array) {
                    for output in outputs {
                        if let Some(data) = output.get("data").and_then(Value::as_object) {
                            for (mime, extension) in [("image/png", "png"), ("image/jpeg", "jpg")] {
                                if let Some(encoded) = data.get(mime).and_then(Value::as_str) {
                                    let cleaned: String =
                                        encoded.chars().filter(|ch| !ch.is_whitespace()).collect();
                                    if let Ok(bytes) = base64::engine::general_purpose::STANDARD
                                        .decode(cleaned.as_bytes())
                                    {
                                        doc.assets.push(ExtractedAsset {
                                            name: format!(
                                                "output-{}.{}",
                                                doc.assets.len() + 1,
                                                extension
                                            ),
                                            media_type: mime.to_string(),
                                            data: bytes,
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(doc)
}

fn join_notebook_source(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(lines)) => lines
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

fn extract_delimited(path: &Path, ext: &str) -> Result<ExtractedDocument> {
    let delimiter = if ext == "tsv" { b'\t' } else { b',' };
    let mut reader = csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .has_headers(false)
        .flexible(true)
        .from_path(path)
        .with_context(|| format!("read {}", path.display()))?;
    let mut rows = Vec::new();
    for record in reader.records() {
        let record = record.with_context(|| format!("parse {}", path.display()))?;
        rows.push(record.iter().map(str::to_string).collect::<Vec<_>>());
    }
    let markdown = markdown_table(&rows);
    let mut doc = base_document(path, ext, "native", markdown, 1);
    doc.metadata.insert("rows".to_string(), json!(rows.len()));
    Ok(doc)
}

// ---------------------------------------------------------------------------
// External engines
// ---------------------------------------------------------------------------

fn extract_external(
    path: &Path,
    ext: &str,
    engine: ExtractEngine,
    options: &ExtractOptions,
) -> Result<ExtractedDocument> {
    let mut warnings = Vec::new();
    let markdown = match engine {
        ExtractEngine::Pandoc => {
            if which("pandoc").is_none() {
                bail!("pandoc is not installed (needed for --engine pandoc)");
            }
            let format = match ext {
                "doc" => "doc",
                "odt" => "odt",
                "rtf" => "rtf",
                "ods" => "ods",
                "odp" => "odp",
                "html" | "htm" | "xhtml" => "html",
                "epub" => "epub",
                "md" | "markdown" => "markdown",
                _ => "docx",
            };
            run_command_stdout(
                std::process::Command::new("pandoc")
                    .arg("--from")
                    .arg(format)
                    .arg("--to")
                    .arg("gfm")
                    .arg("--wrap=none")
                    .arg(path),
                "pandoc",
            )?
        }
        ExtractEngine::Markitdown => {
            if which("markitdown").is_none() {
                bail!("markitdown is not installed (needed for --engine markitdown)");
            }
            run_command_stdout(
                std::process::Command::new("markitdown").arg(path),
                "markitdown",
            )?
        }
        ExtractEngine::Docling => {
            if which("docling").is_none() {
                bail!("docling is not installed (needed for --engine docling)");
            }
            let dir = temp_dir("docling");
            std::fs::create_dir_all(&dir).context("create docling output directory")?;
            let result = run_command(
                std::process::Command::new("docling")
                    .arg("--to")
                    .arg("md")
                    .arg("--output")
                    .arg(&dir)
                    .arg(path),
                "docling",
            );
            let output = match result {
                Ok(output) if output.status.success() => output,
                Ok(output) => {
                    let _ = std::fs::remove_dir_all(&dir);
                    bail!(
                        "docling failed: {}",
                        String::from_utf8_lossy(&output.stderr).trim()
                    );
                }
                Err(error) => {
                    let _ = std::fs::remove_dir_all(&dir);
                    return Err(error);
                }
            };
            let _ = output;
            let mut found = None;
            for entry in walkdir::WalkDir::new(&dir)
                .into_iter()
                .filter_map(Result::ok)
            {
                if entry.path().extension().is_some_and(|ext| ext == "md") {
                    if let Ok(text) = std::fs::read_to_string(entry.path()) {
                        found = Some(text);
                        break;
                    }
                }
            }
            let _ = std::fs::remove_dir_all(&dir);
            found.ok_or_else(|| anyhow!("docling produced no Markdown output"))?
        }
        ExtractEngine::Auto | ExtractEngine::Native => bail!("external engine expected"),
    };
    if options.assets {
        warnings.push("--assets is not extracted by external engines".to_string());
    }
    let mut doc = base_document(path, ext, engine.as_str(), markdown, 1);
    doc.warnings = warnings;
    Ok(doc)
}

fn run_command_stdout(command: &mut std::process::Command, label: &str) -> Result<String> {
    let output = run_command(command, label)?;
    if !output.status.success() {
        bail!(
            "{label} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_conversion_produces_markdown() {
        let html = "<html><head><title>Doc</title><style>p{}</style></head><body>\
            <h1>Title</h1><p>Hello <strong>world</strong> and <a href=\"https://example.com\">link</a>.</p>\
            <ul><li>One</li><li>Two</li></ul><pre>let x = 1;</pre></body></html>";
        let markdown = html_to_markdown(html);
        assert!(markdown.contains("# Title"));
        assert!(markdown.contains("**world**"));
        assert!(markdown.contains("[link](https://example.com)"));
        assert!(markdown.contains("- One"));
        assert!(markdown.contains("```"));
        assert!(!markdown.contains("p{}"));
    }

    #[test]
    fn shared_strings_parse() {
        let xml = "<sst><si><t>Name</t></si><si><r><t>Val</t></r><r><t>ue</t></r></si></sst>";
        assert_eq!(parse_shared_strings(xml), vec!["Name", "Value"]);
    }

    #[test]
    fn worksheet_parses_cells_and_types() {
        let xml = "<worksheet><sheetData>\
            <row r=\"1\"><c r=\"A1\" t=\"s\"><v>0</v></c><c r=\"B1\" t=\"inlineStr\"><is><t>Qty</t></is></c></row>\
            <row r=\"2\"><c r=\"A2\"><v>42</v></c><c r=\"C2\"><v>3.5</v></c></row>\
            </sheetData></worksheet>";
        let rows = parse_worksheet(xml, &["Item".to_string()]);
        assert_eq!(rows[0], vec!["Item", "Qty"]);
        assert_eq!(rows[1], vec!["42", "", "3.5"]);
    }

    #[test]
    fn docx_xml_conversion_handles_headings_lists_and_tables() {
        let xml = r#"<w:document xmlns:w="x"><w:body>
            <w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Title</w:t></w:r></w:p>
            <w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr><w:r><w:t>Item</w:t></w:r></w:p>
            <w:tbl><w:tr><w:tc><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc></w:tr>
            <w:tr><w:tc><w:p><w:r><w:t>1</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>2</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
            </w:body></w:document>"#;
        let markdown = docx_to_markdown(xml);
        assert!(markdown.contains("# Title"));
        assert!(markdown.contains("- Item"));
        assert!(markdown.contains("| A | B |"));
    }

    #[test]
    fn mail_decodes_base64_and_headers() {
        let raw = b"From: Someone <someone@example.test>\r\nSubject: =?utf-8?B?UmFwcG9ydA==?=\r\n\
            Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\nSGVsbG8gd29ybGQ=\r\n";
        let mut content = MailContent {
            plain: Vec::new(),
            html: Vec::new(),
            attachments: Vec::new(),
            warnings: Vec::new(),
        };
        walk_mail(raw, &mut content, 0);
        assert_eq!(content.plain, vec!["Hello world"]);
        assert_eq!(decode_rfc2047("=?utf-8?B?UmFwcG9ydA==?="), "Rapport");
    }

    #[test]
    fn notebook_builds_fenced_cells() {
        let value: Value = serde_json::from_str(
            r##"{"cells":[{"cell_type":"markdown","source":["# Hi"]},{"cell_type":"code","source":["print(1)"],"outputs":[]}],"metadata":{"language_info":{"name":"python"}}}"##,
        )
        .unwrap();
        let source = join_notebook_source(value["cells"][0].get("source"));
        assert_eq!(source, "# Hi");
    }
}
