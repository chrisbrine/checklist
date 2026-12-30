use anyhow::{Context, Result, ensure};
use checklist_domain::identity::Digest;
use serde::Deserialize;
use std::{borrow::Cow, collections::HashMap, fs, io::Read, path::Path};
use wry::http::{Method, Request, Response};

pub const SCHEME: &str = "checklist-app";
#[cfg(windows)]
pub const DOCUMENT: &str = "https://checklist-app.localhost/index.html";
#[cfg(not(windows))]
pub const DOCUMENT: &str = "checklist-app://localhost/index.html";
const MANIFEST: &str = "asset-manifest.json";
const LIMIT: u64 = 32 * 1024 * 1024;
const CSP: &str = "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; img-src 'self' blob: data:; media-src blob:; connect-src 'self'; worker-src 'none'; manifest-src 'self'; frame-src 'none'; base-uri 'none'; object-src 'none'; form-action 'none'; frame-ancestors 'none'";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_version: u8,
    files: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    path: String,
    media_type: String,
    bytes: u64,
    sha256: String,
}

pub struct Assets {
    files: HashMap<String, (String, Vec<u8>)>,
    pub digest: String,
}

fn mime(name: &str) -> Option<&'static str> {
    if name.len() > 128
        || name.contains("..")
        || !name.as_bytes().first()?.is_ascii_alphanumeric()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return None;
    }
    extension(name)
}

fn extension(name: &str) -> Option<&'static str> {
    match name {
        "index.html" => Some("text/html; charset=utf-8"),
        "manifest.webmanifest" => Some("application/manifest+json; charset=utf-8"),
        _ if name.ends_with(".css") => Some("text/css; charset=utf-8"),
        _ if name.ends_with(".js") => Some("text/javascript; charset=utf-8"),
        _ if name.ends_with(".wasm") => Some("application/wasm"),
        _ => None,
    }
}

fn ordinary(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 == 0
    }
    #[cfg(unix)]
    {
        !meta.is_symlink()
    }
}

fn read_file(path: &Path) -> Result<Vec<u8>> {
    let meta = path.symlink_metadata()?;
    ensure!(
        ordinary(&meta) && meta.is_file() && meta.len() <= LIMIT,
        "unsafe bundle file"
    );
    let mut opts = fs::File::options();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(0x00200000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = opts.read(true).open(path)?;
    let meta = file.metadata()?;
    ensure!(ordinary(&meta) && meta.is_file(), "unsafe file handle");
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == meta.len() && meta.len() <= LIMIT,
        "bundle changed"
    );
    Ok(bytes)
}

impl Assets {
    pub fn load(root: &Path, pin: Option<&str>) -> Result<Self> {
        let meta = root.symlink_metadata()?;
        ensure!(ordinary(&meta) && meta.is_dir(), "unsafe bundle directory");
        let raw = read_file(&root.join(MANIFEST))?;
        let digest = Digest::hash(&raw).to_string();
        ensure!(pin.is_none_or(|p| p == digest), "incorrect manifest digest");
        let manifest: Manifest = serde_json::from_slice(&raw)?;
        ensure!(
            manifest.schema_version == 1 && manifest.files.len() <= 256,
            "invalid manifest"
        );
        let mut files = HashMap::new();
        let mut total = 0;
        for entry in manifest.files {
            ensure!(
                mime(&entry.path) == Some(&entry.media_type),
                "unexpected asset name or MIME"
            );
            let bytes = read_file(&root.join(&entry.path)).context("missing bundle asset")?;
            total += bytes.len();
            ensure!(total <= 128 * 1024 * 1024, "oversize bundle");
            ensure!(
                entry.bytes == bytes.len() as u64
                    && Digest::hash(&bytes).to_string() == entry.sha256,
                "asset verification failed"
            );
            ensure!(
                files
                    .insert(entry.path, (entry.media_type, bytes))
                    .is_none(),
                "duplicate asset"
            );
        }
        inventory(root, &files)?;
        Ok(Self { files, digest })
    }

    fn lookup(&self, request: &Request<Vec<u8>>) -> Option<&(String, Vec<u8>)> {
        let uri = request.uri();
        // Wry restores the custom scheme before dispatching WebView2 resource requests.
        if request.method() != Method::GET
            || uri.query().is_some()
            || uri.scheme_str()? != SCHEME
            || uri.authority()?.as_str() != "localhost"
        {
            return None;
        }
        self.files.get(uri.path().strip_prefix('/')?)
    }

    pub fn serve(&self, request: &Request<Vec<u8>>) -> Response<Cow<'static, [u8]>> {
        let builder = Response::builder()
            .header("Content-Security-Policy", CSP)
            .header("X-Content-Type-Options", "nosniff")
            .header("Cache-Control", "no-store");
        match self.lookup(request) {
            Some((mime, bytes)) => builder
                .header("Content-Type", mime)
                .body(Cow::Owned(bytes.clone())),
            None => builder.status(404).body(Cow::Borrowed(&[][..])),
        }
        .expect("validated response headers")
    }
}

fn inventory(root: &Path, files: &HashMap<String, (String, Vec<u8>)>) -> Result<()> {
    let mut count = 0;
    for item in fs::read_dir(root)? {
        let name = item?
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("invalid asset"))?;
        ensure!(name == MANIFEST || files.contains_key(&name), "extra asset");
        count += 1;
    }
    ensure!(count == files.len() + 1, "inconsistent inventory");
    for name in [
        "index.html",
        "style.css",
        "main.js",
        "desktop-adapter.js",
        "host.js",
        "manifest.webmanifest",
        "checklist_web_core.js",
        "checklist_web_core_bg.wasm",
    ] {
        ensure!(files.contains_key(name), "missing {name}");
    }
    Ok(())
}
