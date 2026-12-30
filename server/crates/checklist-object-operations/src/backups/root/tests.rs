use super::super::{FileProof, StoredObject};
use super::*;
use crate::backend::Locator;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::fs;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

fn synthetic_age_key() -> String {
    const ALPHABET: &[u8; 32] = b"QPZRY9X8GF2TVDW0S3JN54KHCE6MUA7L";
    const POLY: [u32; 5] = [
        0x3b6a_57b2,
        0x2650_8e6d,
        0x1ea1_19fa,
        0x3d42_33dd,
        0x2a14_62b3,
    ];
    let hrp = ["age", "secret", "key", ""].join("-");
    let mut raw = [0u8; 32];
    raw[..16].copy_from_slice(Uuid::new_v4().as_bytes());
    raw[16..].copy_from_slice(Uuid::new_v4().as_bytes());
    let mut words = Vec::with_capacity(58);
    let mut buf = 0u32;
    let mut count = 0u32;
    for byte in raw {
        buf = (buf << 8) | u32::from(byte);
        count += 8;
        while count >= 5 {
            count -= 5;
            words.push(((buf >> count) & 0x1f) as u8);
        }
    }
    words.push(((buf << (5 - count)) & 0x1f) as u8);
    let step = |chk: u32, val: u8| {
        let hi = chk >> 25;
        let next = ((chk & 0x01ff_ffff) << 5) ^ u32::from(val);
        POLY.iter().enumerate().fold(next, |acc, (idx, &g)| {
            acc ^ (g * u32::from((hi >> idx) & 1 != 0))
        })
    };
    let rem = hrp
        .bytes()
        .map(|b| b >> 5)
        .chain([0])
        .chain(hrp.bytes().map(|b| b & 0x1f))
        .chain(words.iter().copied())
        .chain([0; 6])
        .fold(1u32, step)
        ^ 1;
    let mut key = String::with_capacity(hrp.len() + 1 + 58);
    key.push_str(&hrp.to_ascii_uppercase());
    key.push('1');
    for w in words
        .into_iter()
        .chain((0..6).map(|i| ((rem >> (5 * (5 - i))) & 0x1f) as u8))
    {
        key.push(ALPHABET[usize::from(w)] as char);
    }
    key
}

fn private_directory(path: &Path) {
    std::fs::DirBuilder::new().mode(0o700).create(path).unwrap();
}

fn fixture() -> (PathBuf, Locator) {
    let path = std::env::temp_dir().join(format!("checklist-3i-c2c-{}", Uuid::new_v4()));
    private_directory(&path);
    let locator = Locator::new(
        "checklist-recovery",
        &format!(
            "system/backups/{}/database/{}",
            Uuid::new_v4(),
            Uuid::new_v4()
        ),
    )
    .unwrap();
    (path, locator)
}

#[path = "batch_tests.rs"]
mod batch_tests;
#[path = "clone_tests.rs"]
mod clone_tests;
