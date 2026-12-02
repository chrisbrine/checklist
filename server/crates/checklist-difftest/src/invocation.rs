use std::{net::SocketAddrV4, path::PathBuf};

#[derive(Debug)]
pub struct Comparison {
    pub suite: String,
    pub case: Option<String>,
    pub rust_listener: SocketAddrV4,
    pub evidence: PathBuf,
}

impl Comparison {
    pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Self, &'static str> {
        let mut args = args.into_iter();
        if args.next().as_deref() != Some("compare") {
            return Err("expected compare");
        }
        let (mut suite, mut case, mut rust_url, mut evidence) = (None, None, None, None);
        while let Some(flag) = args.next() {
            let destination = match flag.as_str() {
                "--suite" => &mut suite,
                "--case" => &mut case,
                "--rust-url" => &mut rust_url,
                "--evidence" => &mut evidence,
                _ => return Err("unknown comparison argument"),
            };
            if destination.is_some() {
                return Err("duplicate comparison argument");
            }
            let value = args.next().ok_or("missing comparison value")?;
            if value.is_empty() || value.starts_with("--") {
                return Err("missing comparison value");
            }
            *destination = Some(value);
        }
        let suite = suite.ok_or("missing --suite")?;
        if !valid_name(&suite) || case.as_deref().is_some_and(|name| !valid_name(name)) {
            return Err("invalid suite or case name");
        }
        let rust_listener: SocketAddrV4 = rust_url
            .as_deref()
            .and_then(|url| url.strip_prefix("http://"))
            .and_then(|authority| authority.parse().ok())
            .filter(|address: &SocketAddrV4| address.ip().octets() == [127, 0, 0, 1])
            .ok_or("expected a disposable Rust listener at http://127.0.0.1:PORT")?;
        Ok(Self {
            suite,
            case,
            rust_listener,
            evidence: PathBuf::from(evidence.ok_or("missing --evidence")?),
        })
    }
}

pub fn valid_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 80
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}
