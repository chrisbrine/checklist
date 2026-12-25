use super::Original;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Kind {
    Image,
    Video,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Failure {
    Transfer,
    Interrupted,
    Decode,
    Unsupported,
    Autoplay,
}

const UNSUPPORTED: &str =
    "This browser does not show files of this format. Download it, or look at it in the Mac app.";

/// A MOV can still be the comparison video even when this browser must
/// display a refusal in its place. Only an adapter can confirm host support.
pub(super) fn classify(file: &Original) -> (Option<Kind>, Option<&'static str>) {
    let extension = file
        .filename
        .rsplit_once('.')
        .map_or(String::new(), |(_, ext)| ext.to_ascii_lowercase());
    let (kind, reason) = match extension.as_str() {
        "mp4" | "webm" => (Some(Kind::Video), None),
        "png" | "jpg" | "jpeg" | "webp" => (Some(Kind::Image), None),
        "mov" | "m4v" | "avi" | "mkv" | "mpg" | "mpeg" => (Some(Kind::Video), Some(UNSUPPORTED)),
        "gif" | "heic" | "heif" | "tif" | "tiff" | "bmp" | "avif" => {
            (Some(Kind::Image), Some(UNSUPPORTED))
        }
        "mp3" | "ogg" | "oga" | "wav" => (
            None,
            Some("A sound has no picture. Open the details to listen to it."),
        ),
        _ => (None, Some(UNSUPPORTED)),
    };
    let reason = match &file.failure {
        Some(failure) => Some(failure.message(kind)),
        None if file.host_supported && kind.is_some() => None,
        None => reason,
    };
    (kind, reason)
}

impl Failure {
    fn message(&self, kind: Option<Kind>) -> &'static str {
        match self {
            Self::Transfer if kind == Some(Kind::Image) => "The server did not send this picture.",
            Self::Transfer => "The server did not send this take.",
            Self::Interrupted => "The connection broke off while this take loaded.",
            Self::Decode if kind == Some(Kind::Image) => {
                "This picture is damaged, or this browser does not know its format."
            }
            Self::Decode => "This browser cannot decode the file. It may be damaged.",
            Self::Unsupported => "This browser cannot play the format of this file.",
            Self::Autoplay => "This browser does not start videos by itself. Press Play.",
        }
    }
}
