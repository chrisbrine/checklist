//! Writes down what the suites read, for the check of the apps in use before a deploy (CL-1028). `page-suite.sh`
//! names the file. The stores of the suites hold no real data.

use super::decoders::{self, Asked, Read};
use serde_json::{Value, json};
use std::{
    env,
    fs::File,
    io::Write,
    sync::{LazyLock, Mutex},
};

static ANSWERS: LazyLock<Option<Mutex<File>>> = LazyLock::new(|| {
    let path = env::var_os("CHECKLIST_PAGE_ANSWERS")?;
    Some(Mutex::new(File::create(path).unwrap()))
});

/// One line for each answer, with the decoder and the scope that a page takes for it.
pub(super) fn write(reads: &[Read], asked: Asked, address: &str, answer: &Value) {
    let Some(file) = ANSWERS.as_ref() else {
        return;
    };
    let Some(decoder) = decoders::name(reads, asked) else {
        return;
    };
    let scope = decoders::scope(asked, &answer["data"]);
    let line = json!({"address": address, "decoder": decoder, "scope": scope, "answer": answer})
        .to_string();
    writeln!(file.lock().unwrap(), "{line}").unwrap();
}
