use crate::versions::Error;
use checklist_store_media_inspection::IconError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rejection {
    SourceChanged,
    TargetChanged,
    Expired,
    InvalidIcon(IconError),
}

impl Rejection {
    pub fn error(self) -> Error {
        match self {
            Self::SourceChanged => Error::SourceChanged,
            Self::TargetChanged => Error::Conflict,
            Self::Expired => Error::Unavailable,
            Self::InvalidIcon(error) => Error::Rule(Self::icon_code(error)),
        }
    }

    pub(super) fn from_code(code: &str) -> Option<Self> {
        const ICON_ERRORS: [IconError; 5] = [
            IconError::TooLarge,
            IconError::Dimensions,
            IconError::Animated,
            IconError::Unsupported,
            IconError::Malformed,
        ];
        match code {
            "SOURCE_CHANGED" => Some(Self::SourceChanged),
            "REVISION_CONFLICT" => Some(Self::TargetChanged),
            "OBJECT_UNAVAILABLE" => Some(Self::Expired),
            code => ICON_ERRORS
                .into_iter()
                .find(|&error| Self::icon_code(error) == code)
                .map(Self::InvalidIcon),
        }
    }

    fn icon_code(error: IconError) -> &'static str {
        match error {
            IconError::TooLarge => "FILE_TOO_LARGE",
            IconError::Dimensions => "ICON_DIMENSIONS",
            IconError::Animated => "ICON_ANIMATED",
            IconError::Unsupported => "ICON_FORMAT_UNSUPPORTED",
            IconError::Malformed => "ICON_INVALID_IMAGE",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_rejections_recover_the_same_terminal_code() {
        for (reason, code) in [
            (IconError::TooLarge, "FILE_TOO_LARGE"),
            (IconError::Dimensions, "ICON_DIMENSIONS"),
            (IconError::Animated, "ICON_ANIMATED"),
            (IconError::Unsupported, "ICON_FORMAT_UNSUPPORTED"),
            (IconError::Malformed, "ICON_INVALID_IMAGE"),
        ] {
            let rejection = Rejection::InvalidIcon(reason);
            assert_eq!(rejection.error().code(), code);
            assert_eq!(Rejection::from_code(code), Some(rejection));
        }
    }
}
