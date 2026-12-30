//! Fixed, local machine-host endpoints. Never derive an endpoint, workspace
//! path, executable or trust anchor from a page or from an HTTP response.
#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as native;
#[cfg(windows)]
mod windows;
use anyhow::{Result, ensure};
use std::io::{Read, Write};
#[cfg(windows)]
use windows as native;

#[derive(Clone, Copy)]
pub enum Channel {
    Files,
    Pairing,
}

impl Channel {
    fn name(self) -> &'static str {
        match self {
            Self::Files => "file-proof",
            Self::Pairing => "pairing",
        }
    }
    pub fn available(self) -> bool {
        native::connect(self).is_ok()
    }
}

pub fn prove(frame: &[u8]) -> Result<Vec<u8>> {
    ensure!(
        !frame.contains(&b'\n') && frame.len() <= 65536,
        "invalid proof request"
    );
    let mut stream = native::connect(Channel::Files)?;
    stream.write_all(frame)?;
    stream.write_all(b"\n")?;
    let reply = read_frame(&stream, std::time::Duration::from_secs(15))?;
    native::verify(&stream, Channel::Files)?;
    Ok(reply)
}

fn read_frame(reader: impl Read, timeout: std::time::Duration) -> Result<Vec<u8>> {
    use std::io::{BufRead, BufReader};
    let mut reply = vec![];
    let mut reader = BufReader::new(reader.take(65537));
    let start = std::time::Instant::now();
    loop {
        match reader.read_until(b'\n', &mut reply) {
            Ok(_) => break,
            Err(error)
                if cfg!(windows)
                    && error.raw_os_error() == Some(232)
                    && start.elapsed() < timeout =>
            {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(error) => return Err(error.into()),
        }
    }
    ensure!(
        reply.pop() == Some(b'\n') && !reply.is_empty() && reader.buffer().is_empty(),
        "invalid host frame"
    );
    Ok(reply)
}

pub fn proposal() -> Result<Vec<u8>> {
    let stream = native::connect(Channel::Pairing)?;
    let result = native::proposal(&stream)?;
    native::verify(&stream, Channel::Pairing)?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn one_bounded_host_reply_only() {
        assert_eq!(read_frame(&b"{}\n"[..], Default::default()).unwrap(), b"{}");
        for bad in [
            b"{}\n{}\n".to_vec(),
            vec![b'x'; 65537],
            b"{}".to_vec(),
            b"\n".to_vec(),
        ] {
            assert!(read_frame(&bad[..], Default::default()).is_err());
        }
    }
}
