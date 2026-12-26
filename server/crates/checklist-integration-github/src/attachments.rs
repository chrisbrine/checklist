//! Attachment URL extraction from GitHub Markdown/HTML and bounded streaming download (§4.3, §8.2).

mod download;

use std::collections::BTreeSet;

use checklist_integration_core::{
    ExternalAttachmentRef, ExternalComment, IntegrationProviderManifest,
};

use crate::http::extract_https_host;

pub(crate) use download::download_attachment;

struct AttachmentCollector<'a> {
    manifest: &'a IntegrationProviderManifest,
    seen: BTreeSet<String>,
    out: Vec<ExternalAttachmentRef>,
}

impl<'a> AttachmentCollector<'a> {
    fn new(manifest: &'a IntegrationProviderManifest) -> Self {
        Self {
            manifest,
            seen: BTreeSet::new(),
            out: Vec::new(),
        }
    }

    fn collect(&mut self, text: &str) {
        scan_markdown_links(self, text);
        scan_html_attr(self, text, "src=", true);
        scan_html_attr(self, text, "href=", false);
    }

    fn maybe_push(&mut self, url: &str, is_image: bool) {
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return;
        }
        if !is_image && !is_github_attachment_url(url) {
            return;
        }
        if !self.seen.insert(url.to_owned()) {
            return;
        }
        let filename = derive_filename(url);
        let media_type = guess_media_type(&filename);
        let requires_auth = self.manifest.url_allowed(url, None) && needs_github_auth(url);
        self.out.push(ExternalAttachmentRef {
            external_attachment_id: None,
            filename,
            media_type,
            declared_bytes: None,
            download_url: url.to_owned(),
            requires_provider_auth: requires_auth,
            skip_reason: None,
        });
    }
}

fn scan_markdown_links(collector: &mut AttachmentCollector<'_>, text: &str) {
    let mut idx = 0;
    while let Some((url, is_image, next_idx)) = next_markdown_link(text, idx) {
        collector.maybe_push(url, is_image);
        idx = next_idx;
    }
}

fn next_markdown_link(text: &str, start: usize) -> Option<(&str, bool, usize)> {
    let bytes = text.as_bytes();
    let mid = start + text[start..].find("](")?;
    let is_image = find_open_bracket(bytes, mid).is_some_and(|b| b > 0 && bytes[b - 1] == b'!');
    let url_start = mid + 2;
    let url_end = url_start + text[url_start..].find(')')?;
    let raw = text[url_start..url_end].trim();
    let url = raw.split_whitespace().next().unwrap_or_default();
    Some((url, is_image, url_end + 1))
}

fn scan_html_attr(collector: &mut AttachmentCollector<'_>, text: &str, attr: &str, is_image: bool) {
    let lower = text.to_ascii_lowercase();
    let mut offset = 0;
    while let Some((maybe_url, next_offset)) = next_html_attr(&lower, text, attr, offset) {
        if let Some(url) = maybe_url {
            collector.maybe_push(url, is_image);
        }
        offset = next_offset;
    }
}

fn next_html_attr<'a>(
    lower: &str,
    text: &'a str,
    attr: &str,
    offset: usize,
) -> Option<(Option<&'a str>, usize)> {
    let val_start = offset + lower[offset..].find(attr)? + attr.len();
    let quote = *text.as_bytes().get(val_start)?;
    if quote != b'"' && quote != b'\'' {
        return Some((None, val_start));
    }
    let inner_start = val_start + 1;
    let end_rel = text[inner_start..].find(char::from(quote))?;
    let url = text[inner_start..inner_start + end_rel].trim();
    Some((Some(url), inner_start + end_rel + 1))
}

/// Extract image and file attachment references from issue body and comments.
pub(crate) fn extract_attachments(
    body: &str,
    comments: &[ExternalComment],
    manifest: &IntegrationProviderManifest,
) -> Vec<ExternalAttachmentRef> {
    let mut collector = AttachmentCollector::new(manifest);
    collector.collect(body);
    for comment in comments {
        collector.collect(&comment.body_markdown);
    }
    collector.out
}

fn find_open_bracket(bytes: &[u8], close_idx: usize) -> Option<usize> {
    let mut pos = close_idx;
    while pos > 0 {
        pos -= 1;
        if bytes[pos] == b'[' {
            return Some(pos);
        }
        if bytes[pos] == b'\n' {
            return None;
        }
    }
    None
}

fn is_github_attachment_url(url: &str) -> bool {
    let Some(host) = extract_https_host(url) else {
        return false;
    };
    if matches!(
        host.as_str(),
        "objects.githubusercontent.com"
            | "user-images.githubusercontent.com"
            | "private-user-images.githubusercontent.com"
    ) {
        return true;
    }
    host == "github.com"
        && (url.contains("/user-attachments/")
            || url.contains("/files/")
            || url.contains("/assets/"))
}

fn needs_github_auth(url: &str) -> bool {
    let Some(host) = extract_https_host(url) else {
        return false;
    };
    host == "github.com" || host == "private-user-images.githubusercontent.com"
}

fn derive_filename(url: &str) -> String {
    let without_query = url.split(['?', '#']).next().unwrap_or(url);
    let candidate = without_query
        .rsplit('/')
        .next()
        .filter(|segment| !segment.is_empty())
        .unwrap_or("attachment");
    candidate.to_owned()
}

fn guess_media_type(filename: &str) -> Option<String> {
    let ext = filename.rsplit('.').next()?.to_ascii_lowercase();
    let mime = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "txt" | "log" => "text/plain",
        "json" => "application/json",
        "zip" => "application/zip",
        _ => return None,
    };
    Some(mime.to_owned())
}
