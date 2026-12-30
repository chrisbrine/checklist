use super::{
    Error,
    db::Grant,
    transport::{Client, Socket},
};
use crate::backend::{CHECKSUM_HEADER, GRANT_HEADER, checksum};
use std::fmt::Write;
use tokio::io::AsyncReadExt;
use uuid::Uuid;

const HEAD_BYTES: usize = 4096;
const HEAD_FIELDS: usize = 32;

pub(super) trait Receive {
    const HEAD_ERROR: Error;
    async fn receive(&mut self, buf: &mut [u8]) -> Result<usize, Error>;
}
impl Receive for Client {
    const HEAD_ERROR: Error = Error::BadRequest;
    async fn receive(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
        self.receive(buf).await
    }
}
impl Receive for Socket {
    const HEAD_ERROR: Error = Error::Backend;
    async fn receive(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
        self.read(buf).await.map_err(|_| Error::Backend)
    }
}

pub(super) struct Head {
    buf: [u8; HEAD_BYTES],
    end: usize,
    used: usize,
}

impl Head {
    pub(super) async fn read<R: Receive>(reader: &mut R) -> Result<Self, Error> {
        read_head(reader).await
    }
    pub(super) fn fields(&self) -> &[u8] {
        &self.buf[..self.end]
    }
    pub(super) fn tail(&self) -> &[u8] {
        &self.buf[self.end..self.used]
    }
}

async fn read_head<R: Receive>(reader: &mut R) -> Result<Head, Error> {
    let mut buf = [0; HEAD_BYTES];
    let mut used = 0;
    loop {
        let count = reader.receive(&mut buf[used..]).await?;
        if count == 0 {
            return Err(R::HEAD_ERROR);
        }
        let search_from = used.saturating_sub(3);
        used += count;
        if let Some(at) = buf[search_from..used]
            .windows(4)
            .position(|win| win == b"\r\n\r\n")
        {
            return Ok(Head {
                buf,
                end: search_from + at + 4,
                used,
            });
        }
        if used == HEAD_BYTES {
            return Err(R::HEAD_ERROR);
        }
    }
}

pub(super) struct Request {
    pub(super) id: Uuid,
    pub(super) put: bool,
    pub(super) target: String,
    pub(super) range: Option<String>,
    pub(super) length: Option<u64>,
    pub(super) checksum: Option<String>,
}

impl Request {
    pub(super) fn parse(input: &[u8], host: &str) -> Result<Self, Error> {
        let mut fields = [httparse::EMPTY_HEADER; HEAD_FIELDS];
        let mut req = httparse::Request::new(&mut fields);
        if !req
            .parse(input)
            .map_err(|_| Error::BadRequest)?
            .is_complete()
            || req.version != Some(1)
        {
            return Err(Error::BadRequest);
        }
        let put = match req.method {
            Some("PUT") => true,
            Some("GET") => false,
            _ => return Err(Error::Method),
        };
        let target = req.path.ok_or(Error::BadRequest)?;
        if !target.starts_with('/')
            || target.starts_with("//")
            || !target.contains('?')
            || target.contains('#')
            || !target.bytes().all(|b| b.is_ascii_graphic())
            || single(req.headers, "host")? != Some(host)
        {
            return Err(Error::BadRequest);
        }
        validate_request_fields(req.headers)?;
        let id = single(req.headers, GRANT_HEADER)?.ok_or(Error::Forbidden)?;
        let guid = Uuid::parse_str(id).map_err(|_| Error::Forbidden)?;
        if guid.to_string() != id {
            return Err(Error::Forbidden);
        }
        let length = single(req.headers, "content-length")?
            .map(decimal)
            .transpose()?;
        let range = single(req.headers, "range")?.map(str::to_owned);
        let checksum = single(req.headers, CHECKSUM_HEADER)?.map(str::to_owned);
        if (put && (range.is_some() || length.is_none() || checksum.is_none()))
            || (!put && (length.is_some() || checksum.is_some()))
        {
            return Err(Error::BadRequest);
        }
        Ok(Self {
            id: guid,
            put,
            target: target.to_owned(),
            range,
            length,
            checksum,
        })
    }

    pub(super) fn path(&self) -> &str {
        self.target
            .split_once('?')
            .expect("request carries a query")
            .0
    }

    pub(super) fn to_garage(&self, host: &str) -> String {
        let method = if self.put { "PUT" } else { "GET" };
        let mut head = format!(
            "{method} {} HTTP/1.1\r\nHost: {host}\r\n{GRANT_HEADER}: {}\r\nConnection: close\r\nCache-Control: no-store\r\n",
            self.target, self.id,
        );
        if let Some(length) = self.length {
            write!(head, "Content-Length: {length}\r\n").expect("write to string");
        }
        if let Some(checksum) = &self.checksum {
            write!(head, "{CHECKSUM_HEADER}: {checksum}\r\n").expect("write to string");
        }
        if let Some(range) = &self.range {
            write!(head, "Range: {range}\r\n").expect("write to string");
        }
        head.push_str("\r\n");
        head
    }
}

fn validate_request_fields(headers: &[httparse::Header<'_>]) -> Result<(), Error> {
    for field in headers.iter() {
        let name = field.name;
        if ![
            "host",
            GRANT_HEADER,
            CHECKSUM_HEADER,
            "range",
            "content-length",
            "connection",
            "cache-control",
            "accept",
            "accept-language",
            "accept-encoding",
            "user-agent",
        ]
        .iter()
        .any(|allowed| allowed.eq_ignore_ascii_case(name))
        {
            return Err(Error::BadRequest);
        }
    }
    // A single HTTP/1.1 request per connection. Reject upgrade and any declared extension.
    if single(headers, "connection")?.is_some_and(|value| {
        !value.eq_ignore_ascii_case("close") && !value.eq_ignore_ascii_case("keep-alive")
    }) || single(headers, "cache-control")?.is_some_and(|value| value != "no-store")
        || single(headers, "accept-encoding")?.is_some_and(|value| value != "identity")
    {
        return Err(Error::BadRequest);
    }
    Ok(())
}

fn single<'a>(headers: &[httparse::Header<'a>], key: &str) -> Result<Option<&'a str>, Error> {
    let mut values = headers
        .iter()
        .filter(|field| field.name.eq_ignore_ascii_case(key));
    let value = values
        .next()
        .map(|field| std::str::from_utf8(field.value))
        .transpose()
        .map_err(|_| Error::BadRequest)?;
    if values.next().is_some() {
        return Err(Error::BadRequest);
    }
    Ok(value)
}
fn decimal(text: &str) -> Result<u64, Error> {
    let value: u64 = text.parse().map_err(|_| Error::BadRequest)?;
    if value.to_string() != text {
        return Err(Error::BadRequest);
    }
    Ok(value)
}

pub(super) fn check_response(input: &[u8], grant: &Grant) -> Result<String, Error> {
    checked(input, grant).map_err(|_| Error::Backend)
}

fn checked(input: &[u8], grant: &Grant) -> Result<String, Error> {
    let mut fields = [httparse::EMPTY_HEADER; HEAD_FIELDS];
    let mut resp = httparse::Response::new(&mut fields);
    if !resp.parse(input).map_err(|_| Error::Backend)?.is_complete() || resp.version != Some(1) {
        return Err(Error::Backend);
    }
    validate_response_fields(resp.headers, grant)?;
    let bytes = if grant.put { 0 } else { grant.bytes };
    let length = single(resp.headers, "content-length")?
        .map(decimal)
        .transpose()?;
    let code = if grant.range.is_some() { 206 } else { 200 };
    if resp.code != Some(code) || length != Some(bytes) {
        return Err(Error::Backend);
    }
    let range = grant
        .range
        .map(|range| range.content_range(grant.object_bytes));
    if single(resp.headers, "content-range")? != range.as_deref() {
        return Err(Error::Backend);
    }
    Ok(response_head(code, bytes, range, grant.put))
}

fn validate_response_fields(headers: &[httparse::Header<'_>], grant: &Grant) -> Result<(), Error> {
    for name in [
        "transfer-encoding",
        "content-encoding",
        "location",
        "trailer",
    ] {
        if single(headers, name)?.is_some() {
            return Err(Error::Backend);
        }
    }
    if single(headers, "content-type")?.is_some_and(|value| {
        value
            .to_ascii_lowercase()
            .starts_with("multipart/byteranges")
    }) {
        return Err(Error::Backend);
    }
    // Garage emits an internal 32-byte write identity on PUT. It cannot
    // select that identity on GET. Strip it and reject unexpected usage.
    if single(headers, "x-amz-version-id")?.is_some_and(|version| {
        !grant.put
            || version.len() != 64
            || !version
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    }) {
        return Err(Error::Backend);
    }
    if grant.put
        && (single(headers, CHECKSUM_HEADER)? != Some(checksum(&grant.sha256).as_str())
            || single(headers, "x-amz-checksum-type")? != Some("FULL_OBJECT"))
    {
        return Err(Error::Backend);
    }
    Ok(())
}

fn response_head(code: u16, bytes: u64, range: Option<String>, put: bool) -> String {
    let status = if code == 206 {
        "206 Partial Content"
    } else {
        "200 OK"
    };
    let mut head = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {bytes}\r\nCache-Control: no-store\r\nConnection: close\r\n"
    );
    if !put {
        head.push_str(
            "Content-Type: application/octet-stream\r\nX-Content-Type-Options: nosniff\r\n",
        );
    }
    if let Some(range) = range {
        write!(head, "Content-Range: {range}\r\n").expect("write to string");
    }
    head.push_str("\r\n");
    head
}

pub(super) fn client_response(error: Error) -> &'static [u8] {
    match error {
        Error::BadRequest => b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        Error::Method => b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        Error::Capacity => b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        Error::Integrity => b"HTTP/1.1 422 Unprocessable Content\r\nContent-Length: 0\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        Error::Backend => b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        Error::Unavailable => b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        _ => b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: &str = "objects.test";
    const APP_FIELDS: &str = "Cache-Control: no-store\r\nAccept-Encoding: identity\r\nAccept: */*\r\nAccept-Language: en-CA,en;q=0.9\r\nUser-Agent: ChecklistApp/fixture\r\nConnection: keep-alive\r\n";
    const GRANT: &str = "X-Checklist-Grant: 01234567-89ab-4cde-8f01-23456789abcd\r\n";

    #[test]
    fn app_metadata_is_consumed_and_the_signed_fields_stay_closed() {
        for (method, signed) in [
            ("GET", "Range: bytes=2-4\r\n"),
            (
                "PUT",
                "Content-Length: 3\r\nx-amz-checksum-sha256: fixture\r\n",
            ),
        ] {
            let head = format!(
                "{method} /exact?query=literal HTTP/1.1\r\nHost: {HOST}\r\n{GRANT}{signed}"
            );
            let parse = |text: &str| Request::parse(text.as_bytes(), HOST);
            let accepted = format!("{head}{APP_FIELDS}\r\n");
            let request = parse(&accepted).expect("app-shaped transfer request");
            let upstream = request.to_garage(HOST);
            assert!(upstream.starts_with(&format!("{method} /exact?query=literal HTTP/1.1\r\n")));
            assert!(upstream.contains(signed));
            assert_eq!(upstream.matches("Cache-Control: no-store\r\n").count(), 1);
            assert_stripped_and_invalid(&upstream, &head, &accepted, parse);
        }
    }

    fn assert_stripped_and_invalid(
        upstream: &str,
        head: &str,
        accepted: &str,
        parse: impl Fn(&str) -> Result<Request, Error>,
    ) {
        for stripped in [
            "Accept-Encoding",
            "Accept-Language",
            "Accept",
            "User-Agent",
            "keep-alive",
        ] {
            assert!(!upstream.contains(stripped));
        }
        for invalid in [
            format!("{head}{APP_FIELDS}Cache-Control: no-store\r\n\r\n"),
            format!("{head}{APP_FIELDS}Authorization: unknown\r\n\r\n"),
            accepted.replace("no-store", "max-age=600"),
            accepted.replace("identity", "gzip"),
            accepted.replace(GRANT, &GRANT.repeat(2)),
            accepted.replace(&format!("Host: {HOST}"), "Host: changed.test"),
            accepted.replace(GRANT, ""),
        ] {
            assert!(parse(&invalid).is_err());
        }
    }

    struct MockReader {
        chunks: std::collections::VecDeque<Result<Vec<u8>, Error>>,
    }

    struct ClientMock(MockReader);
    impl Receive for ClientMock {
        const HEAD_ERROR: Error = Error::BadRequest;
        async fn receive(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
            self.0.next_chunk(buf)
        }
    }

    struct GarageMock(MockReader);
    impl Receive for GarageMock {
        const HEAD_ERROR: Error = Error::Backend;
        async fn receive(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
            self.0.next_chunk(buf)
        }
    }

    fn copy_chunk(bytes: &[u8], buf: &mut [u8]) -> Result<usize, Error> {
        let count = bytes.len().min(buf.len());
        buf[..count].copy_from_slice(&bytes[..count]);
        Ok(count)
    }

    impl MockReader {
        fn next_chunk(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
            match self.chunks.pop_front() {
                None => Ok(0),
                Some(Err(err)) => Err(err),
                Some(Ok(bytes)) => copy_chunk(&bytes, buf),
            }
        }
    }

    #[tokio::test]
    async fn garage_eof_and_oversized_response_head_map_to_backend_502() {
        let mut eof_garage = GarageMock(MockReader {
            chunks: std::collections::VecDeque::from([Ok(b"HTTP/1.1 200".to_vec())]),
        });
        assert!(matches!(Head::read(&mut eof_garage).await, Err(Error::Backend)));
        assert!(client_response(Error::Backend).starts_with(b"HTTP/1.1 502 Bad Gateway"));

        let mut oversized_garage = GarageMock(MockReader {
            chunks: std::collections::VecDeque::from([Ok(vec![b'x'; HEAD_BYTES])]),
        });
        assert!(matches!(
            Head::read(&mut oversized_garage).await,
            Err(Error::Backend)
        ));

        let mut eof_client = ClientMock(MockReader {
            chunks: std::collections::VecDeque::new(),
        });
        assert!(matches!(
            Head::read(&mut eof_client).await,
            Err(Error::BadRequest)
        ));

        let mut oversized_client = ClientMock(MockReader {
            chunks: std::collections::VecDeque::from([Ok(vec![b'x'; HEAD_BYTES])]),
        });
        assert!(matches!(
            Head::read(&mut oversized_client).await,
            Err(Error::BadRequest)
        ));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn real_garage_socket_eof_and_oversized_head_return_backend_error() {
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let (client_stream, server_eof) = tokio::join!(
            tokio::net::TcpStream::connect(addr),
            listener.accept()
        );
        drop(server_eof.unwrap().0);
        let mut socket = Socket::garage(client_stream.unwrap(), false).unwrap();
        assert!(matches!(Head::read(&mut socket).await, Err(Error::Backend)));

        let (client_stream, server_big) = tokio::join!(
            tokio::net::TcpStream::connect(addr),
            listener.accept()
        );
        let (writer, _) = server_big.unwrap();
        let writer_task = tokio::spawn(write_oversized_head(writer));
        let mut socket = Socket::garage(client_stream.unwrap(), false).unwrap();
        assert!(matches!(Head::read(&mut socket).await, Err(Error::Backend)));
        let _ = writer_task.await;
    }

    #[cfg(target_os = "linux")]
    async fn write_oversized_head(mut writer: tokio::net::TcpStream) {
        use tokio::io::AsyncWriteExt;
        let _ = writer.write_all(&vec![b'A'; HEAD_BYTES]).await;
    }
}
