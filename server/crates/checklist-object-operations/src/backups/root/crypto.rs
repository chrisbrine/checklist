use super::{Error, FileProof, Res, StdFile, finish, unproved};
use age::{Decryptor, Encryptor, stream::StreamWriter, x25519};
use checklist_store_media_inspection::s3_key::BoundedPrefixReader;
use ring::digest;
use std::io::{BufReader, BufWriter, Read, Write};
use std::iter::once;
use std::sync::atomic::Ordering;
use tokio::sync::mpsc;
mod stream;
pub(super) use stream::{
    blocking_decrypt_reader as async_decrypt_reader,
    blocking_encrypt_writer as async_encrypt_writer,
};
const AGE_HEADER_LIMIT: usize = 4096;
pub(super) const IO_BUFFER_BYTES: usize = 64 * 1024;
pub(super) fn open_decryptor<'a>(
    id: &x25519::Identity,
    file: &'a StdFile,
    cap: usize,
) -> Res<impl Read + 'a> {
    let (bounded, done) = BoundedPrefixReader::new(file, AGE_HEADER_LIMIT);
    let dec = Decryptor::new_buffered(BufReader::with_capacity(cap, bounded)).map_err(unproved)?;
    done.store(true, Ordering::Relaxed);
    dec.decrypt(once(id as &dyn age::Identity))
        .map_err(unproved)
}
pub(super) fn verify_age_header(
    id: &x25519::Identity,
    file: &StdFile,
    plaintext_bytes: u64,
) -> Res<()> {
    if file.metadata().map_err(unproved)?.len() < plaintext_bytes.saturating_add(32) {
        return Err(Error::Unproved);
    }
    open_decryptor(id, file, AGE_HEADER_LIMIT).map(|_| ())
}
pub(super) fn verify_age_file(id: &x25519::Identity, file: &StdFile, exp: FileProof) -> Res<()> {
    let mut s = open_decryptor(id, file, IO_BUFFER_BYTES)?;
    let mut hash = digest::Context::new(&digest::SHA256);
    let (mut rem, mut buf) = (exp.bytes, vec![0u8; IO_BUFFER_BYTES]);
    while rem > 0 {
        let cap = rem.min(IO_BUFFER_BYTES as u64) as usize;
        let n = s.read(&mut buf[..cap]).map_err(unproved)?;
        if n == 0 {
            return Err(Error::Unproved);
        }
        rem -= n as u64;
        hash.update(&buf[..n]);
    }
    if s.read(&mut [0]).map_err(unproved)? != 0 || finish(hash.finish()) != exp.sha256 {
        return Err(Error::Unproved);
    }
    Ok(())
}
pub(super) fn encrypt_bytes(rec: &dyn age::Recipient, file: &StdFile, data: &[u8]) -> Res<()> {
    encrypt_with(rec, file, |w| w.write_all(data).map_err(unproved))
}
pub(super) fn encrypt_stream(
    rec: &dyn age::Recipient,
    file: &StdFile,
    mut rx: mpsc::Receiver<(Vec<u8>, usize)>,
    recycle: mpsc::Sender<Vec<u8>>,
    mut rem: u64,
) -> Res<()> {
    encrypt_with(rec, file, |w| drain_stream(w, &mut rx, &recycle, &mut rem))
}
fn drain_stream(
    w: &mut StreamWriter<BufWriter<&StdFile>>,
    rx: &mut mpsc::Receiver<(Vec<u8>, usize)>,
    recycle: &mpsc::Sender<Vec<u8>>,
    rem: &mut u64,
) -> Res<()> {
    loop {
        let (buf, len) = rx.blocking_recv().ok_or(Error::Unproved)?;
        if len == 0 {
            return (*rem == 0).then_some(()).ok_or(Error::Unproved);
        }
        *rem = rem.checked_sub(len as u64).ok_or(Error::Unproved)?;
        w.write_all(&buf[..len]).map_err(unproved)?;
        let _ = recycle.try_send(buf);
    }
}
fn encrypt_with(
    rec: &dyn age::Recipient,
    file: &StdFile,
    write: impl FnOnce(&mut StreamWriter<BufWriter<&StdFile>>) -> Res<()>,
) -> Res<()> {
    let enc = Encryptor::with_recipients(once(rec)).map_err(unproved)?;
    let mut w = enc
        .wrap_output(BufWriter::with_capacity(IO_BUFFER_BYTES, file))
        .map_err(unproved)?;
    write(&mut w)?;
    w.finish().map_err(unproved)?.flush().map_err(unproved)
}
