//! Byte-only classification of uploaded attachments into MIME `content_type`
//! and review `evidence_class` (`"image"` or `"text_record"`).

pub const SNIFF_BYTES: usize = 512;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct MediaClassification {
    pub content_type: Option<&'static str>,
    pub evidence_class: Option<&'static str>,
}

/// Classify an attachment from its verified leading bytes first, falling back to
/// filename extension for text and SVG formats. Raster images require verified
/// magic/header bytes so renamed non-image files cannot spoof `"image"`.
pub fn classify(name: &str, head: &[u8]) -> MediaClassification {
    if let Some(found) = sniff_magic(head) {
        return found;
    }
    classify_extension(name, head)
}

fn sniff_magic(head: &[u8]) -> Option<MediaClassification> {
    let found = if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        ("image/png", Some("image"))
    } else if head.starts_with(b"\xff\xd8\xff") {
        ("image/jpeg", Some("image"))
    } else if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        ("image/gif", Some("image"))
    } else if is_webp(head) {
        ("image/webp", Some("image"))
    } else if is_bmp(head) {
        ("image/bmp", Some("image"))
    } else if head.starts_with(b"%PDF-") {
        ("application/pdf", None)
    } else if head.starts_with(b"\x1f\x8b") {
        ("application/gzip", None)
    } else if head.starts_with(b"PK\x03\x04") || head.starts_with(b"PK\x05\x06") {
        ("application/zip", None)
    } else {
        return None;
    };
    Some(MediaClassification {
        content_type: Some(found.0),
        evidence_class: found.1,
    })
}

fn is_webp(head: &[u8]) -> bool {
    head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WEBP"
}

fn is_bmp(head: &[u8]) -> bool {
    if head.len() < 18 || !head.starts_with(b"BM") || &head[6..10] != b"\0\0\0\0" {
        return false;
    }
    let offset = u32::from_le_bytes([head[10], head[11], head[12], head[13]]);
    let dib = u32::from_le_bytes([head[14], head[15], head[16], head[17]]);
    offset >= 14 && matches!(dib, 12 | 40 | 52 | 56 | 108 | 124)
}

fn utf8_prefix(head: &[u8]) -> Option<&str> {
    match std::str::from_utf8(head) {
        Ok(text) => Some(text),
        Err(err) if err.error_len().is_none() => std::str::from_utf8(&head[..err.valid_up_to()]).ok(),
        Err(_) => None,
    }
}

fn looks_like_svg(head: &[u8]) -> bool {
    let Some(raw) = utf8_prefix(head) else {
        return false;
    };
    let text = raw.strip_prefix('\u{feff}').unwrap_or(raw).trim_start();
    if !(text.starts_with("<svg") || text.starts_with("<?xml")) {
        return false;
    }
    text.match_indices("<svg").any(|(idx, _)| {
        let rest = &text.as_bytes()[idx + 4..];
        rest.first()
            .is_some_and(|b| b.is_ascii_whitespace() || matches!(*b, b'>' | b'/'))
    })
}

fn text_mime(ext: &str) -> Option<&'static str> {
    match ext {
        "txt" | "log" | "diff" | "patch" => Some("text/plain"),
        "md" | "markdown" => Some("text/markdown"),
        "json" | "jsonl" => Some("application/json"),
        "csv" => Some("text/csv"),
        "tsv" => Some("text/tab-separated-values"),
        "yaml" | "yml" => Some("application/yaml"),
        "toml" => Some("application/toml"),
        "xml" => Some("application/xml"),
        "html" | "htm" => Some("text/html"),
        _ => None,
    }
}

fn classify_extension(name: &str, head: &[u8]) -> MediaClassification {
    if head.contains(&0) {
        return MediaClassification::default();
    }
    let Some(ext) = name.rsplit_once('.').map(|(_, ext)| ext.to_ascii_lowercase()) else {
        return MediaClassification::default();
    };
    if ext == "svg" {
        return if looks_like_svg(head) {
            MediaClassification { content_type: Some("image/svg+xml"), evidence_class: Some("image") }
        } else {
            MediaClassification::default()
        };
    }
    let Some(mime) = text_mime(&ext) else {
        return MediaClassification::default();
    };
    MediaClassification { content_type: Some(mime), evidence_class: Some("text_record") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raster_images_classify_from_verified_magic_bytes() {
        let png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";
        assert_eq!(
            classify("screenshot.png", png),
            MediaClassification {
                content_type: Some("image/png"),
                evidence_class: Some("image"),
            }
        );
        assert_eq!(classify("opaque.bin", png).evidence_class, Some("image"));
        assert_eq!(
            classify("photo.jpg", b"\xff\xd8\xff\xe0\x00\x10JFIF").content_type,
            Some("image/jpeg")
        );
        assert_eq!(classify("anim.gif", b"GIF89a\x01\x00").evidence_class, Some("image"));
        assert_eq!(
            classify("shot.webp", b"RIFF\x10\x00\x00\x00WEBPVP8 ").content_type,
            Some("image/webp")
        );
        let bmp = [
            b'B', b'M', 54, 0, 0, 0, 0, 0, 0, 0, 54, 0, 0, 0, 40, 0, 0, 0,
        ];
        assert_eq!(classify("raw.bmp", &bmp).content_type, Some("image/bmp"));
    }

    #[test]
    fn spoofed_extensions_and_bm_text_are_not_classified_as_images() {
        assert_eq!(
            classify("fake.png", b"plain text pretending to be png"),
            MediaClassification::default()
        );
        assert_eq!(
            classify("notes.txt", b"BM25 search score exceeded threshold in benchmark"),
            MediaClassification {
                content_type: Some("text/plain"),
                evidence_class: Some("text_record"),
            }
        );
        assert_eq!(
            classify("fake.bmp", b"BM25 search score exceeded threshold"),
            MediaClassification::default()
        );
        assert_eq!(
            classify("fake.svg", b"<?xml version=\"1.0\"?><root><item/></root>"),
            MediaClassification::default()
        );
    }

    #[test]
    fn svg_handles_bom_and_truncated_utf8_boundary() {
        let mut svg = b"\xef\xbb\xbf<?xml version=\"1.0\"?><svg xmlns=\"http://www.w3.org/2000/svg\"><!-- ".to_vec();
        svg.extend_from_slice(&[0xe2, 0x80]); // truncated 3-byte UTF-8 sequence at sniff boundary
        assert_eq!(
            classify("diagram.svg", &svg),
            MediaClassification {
                content_type: Some("image/svg+xml"),
                evidence_class: Some("image"),
            }
        );
        assert_eq!(
            classify("report.md", b"# Summary\nAll good.\n"),
            MediaClassification {
                content_type: Some("text/markdown"),
                evidence_class: Some("text_record"),
            }
        );
        assert_eq!(classify("binary.txt", b"not\x00text"), MediaClassification::default());
        assert_eq!(classify("doc.pdf", b"%PDF-1.7\n").content_type, Some("application/pdf"));
    }
}
