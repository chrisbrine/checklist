//! Gitea issue asset collection from API payloads and inline Markdown/HTML (§4.3).

mod download;

use std::collections::BTreeSet;

use checklist_integration_core as core;

use crate::wire::GiteaAsset;

pub(crate) use download::stream_gitea_attachment;

struct DiscoveredAttachments<'a> {
    manifest: &'a core::IntegrationProviderManifest,
    configured_host: &'a str,
    seen_urls: BTreeSet<String>,
    refs: Vec<core::ExternalAttachmentRef>,
}

impl<'a> DiscoveredAttachments<'a> {
    fn new(manifest: &'a core::IntegrationProviderManifest, configured_host: &'a str) -> Self {
        Self {
            manifest,
            configured_host,
            seen_urls: BTreeSet::new(),
            refs: Vec::new(),
        }
    }

    fn push_api_asset(&mut self, asset: &GiteaAsset) {
        let url = asset.browser_download_url.trim();
        if url.is_empty() || !self.seen_urls.insert(url.to_owned()) {
            return;
        }
        let media_type = asset
            .mime_type
            .clone()
            .filter(|m| !m.trim().is_empty())
            .or_else(|| infer_media_type(&asset.name));
        let requires_auth = self.manifest.url_allowed(url, Some(self.configured_host));
        self.refs.push(core::ExternalAttachmentRef {
            external_attachment_id: Some(asset.id.to_string()),
            filename: asset.name.clone(),
            media_type,
            declared_bytes: asset.size,
            download_url: url.to_owned(),
            requires_provider_auth: requires_auth,
            skip_reason: None,
        });
    }

    fn scan_markdown(&mut self, text: &str) {
        self.extract_markdown_targets(text);
        self.extract_html_targets(text, "src=", true);
        self.extract_html_targets(text, "href=", false);
    }

    fn extract_markdown_targets(&mut self, text: &str) {
        let mut cursor = 0;
        while let Some((candidate, image_link, next_cursor)) = next_markdown_target(text, cursor) {
            self.push_inline_url(candidate, image_link);
            cursor = next_cursor;
        }
    }

    fn extract_html_targets(&mut self, text: &str, attr_prefix: &str, always_keep: bool) {
        let folded = text.to_ascii_lowercase();
        let mut cursor = 0;
        while let Some((url, next_cursor)) = next_html_target(text, &folded, attr_prefix, cursor) {
            self.push_inline_url(url, always_keep);
            cursor = next_cursor;
        }
    }

    fn push_inline_url(&mut self, url: &str, always_keep: bool) {
        let has_scheme = url.starts_with("https://") || url.starts_with("http://");
        if !has_scheme {
            return;
        }
        let is_gitea_asset_link = self.manifest.url_allowed(url, Some(self.configured_host))
            && (url.contains("/attachments/") || url.contains("/assets/"));
        if !always_keep && !is_gitea_asset_link {
            return;
        }
        if !self.seen_urls.insert(url.to_owned()) {
            return;
        }
        let filename = filename_from_url(url);
        let requires_auth = self.manifest.url_allowed(url, Some(self.configured_host));
        self.refs.push(core::ExternalAttachmentRef {
            external_attachment_id: None,
            media_type: infer_media_type(&filename),
            filename,
            declared_bytes: None,
            download_url: url.to_owned(),
            requires_provider_auth: requires_auth,
            skip_reason: None,
        });
    }
}

/// Merge structured Gitea `/assets` items with inline Markdown/HTML attachment URLs.
pub(crate) fn collect_gitea_attachments(
    api_assets: &[GiteaAsset],
    issue_body: &str,
    comments: &[core::ExternalComment],
    manifest: &core::IntegrationProviderManifest,
    configured_host: &str,
) -> Vec<core::ExternalAttachmentRef> {
    let mut collector = DiscoveredAttachments::new(manifest, configured_host);
    for asset in api_assets {
        collector.push_api_asset(asset);
    }
    collector.scan_markdown(issue_body);
    for comment in comments {
        collector.scan_markdown(&comment.body_markdown);
    }
    collector.refs
}

fn next_markdown_target(text: &str, cursor: usize) -> Option<(&str, bool, usize)> {
    let split_at = cursor + text[cursor..].find("](")?;
    let bytes = text.as_bytes();
    let image_link =
        bracket_start(bytes, split_at).is_some_and(|start| start > 0 && bytes[start - 1] == b'!');
    let target_start = split_at + 2;
    let close_rel = text[target_start..].find(')')?;
    let candidate = text[target_start..target_start + close_rel]
        .split_whitespace()
        .next()
        .unwrap_or_default();
    Some((candidate, image_link, target_start + close_rel + 1))
}

fn next_html_target<'a>(
    text: &'a str,
    folded: &str,
    attr_prefix: &str,
    mut cursor: usize,
) -> Option<(&'a str, usize)> {
    while let Some(rel) = folded[cursor..].find(attr_prefix) {
        let quote_pos = cursor + rel + attr_prefix.len();
        let quote_byte = text.as_bytes().get(quote_pos).copied()?;
        if quote_byte != b'"' && quote_byte != b'\'' {
            cursor = quote_pos;
            continue;
        }
        let val_start = quote_pos + 1;
        let end_rel = text[val_start..].find(char::from(quote_byte))?;
        let url = text[val_start..val_start + end_rel].trim();
        return Some((url, val_start + end_rel + 1));
    }
    None
}

fn bracket_start(bytes: &[u8], close_pos: usize) -> Option<usize> {
    let mut idx = close_pos;
    while idx > 0 {
        idx -= 1;
        if bytes[idx] == b'[' {
            return Some(idx);
        }
        if bytes[idx] == b'\n' {
            return None;
        }
    }
    None
}

fn filename_from_url(url: &str) -> String {
    let path_only = url.split(['?', '#']).next().unwrap_or(url);
    path_only
        .rsplit('/')
        .next()
        .filter(|seg| !seg.is_empty())
        .unwrap_or("attachment")
        .to_owned()
}

fn infer_media_type(filename: &str) -> Option<String> {
    const KNOWN_MIMES: &[(&str, &str)] = &[
        ("png", "image/png"),
        ("jpg", "image/jpeg"),
        ("jpeg", "image/jpeg"),
        ("gif", "image/gif"),
        ("webp", "image/webp"),
        ("svg", "image/svg+xml"),
        ("pdf", "application/pdf"),
        ("txt", "text/plain"),
        ("log", "text/plain"),
        ("json", "application/json"),
        ("zip", "application/zip"),
    ];
    let ext = filename.rsplit('.').next()?;
    KNOWN_MIMES
        .iter()
        .find(|(suffix, _)| ext.eq_ignore_ascii_case(suffix))
        .map(|(_, mime)| (*mime).to_owned())
}
