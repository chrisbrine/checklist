mod decode;
mod orientation;
mod webp;

use orientation::Orientation;
use std::fmt;

const MAX_BYTES: usize = 5 * 1024 * 1024;
const MAX_EDGE: u32 = 2048;
const THUMBNAIL_EDGE: u32 = 256;
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IconError {
    TooLarge,
    Dimensions,
    Animated,
    Unsupported,
    Malformed,
}

impl fmt::Display for IconError {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::TooLarge => "Choose a smaller image that fits the upload and decoding limits.",
            Self::Dimensions => "Choose an image with 1 to 2,048 pixels per edge.",
            Self::Animated => "Choose a still image.",
            Self::Unsupported => "Choose a PNG, JPEG or WebP image.",
            Self::Malformed => "The image is incomplete or cannot be decoded.",
        };
        output.write_str(message)
    }
}

impl std::error::Error for IconError {}

/// Validate the container and charge the decoder's simultaneous image buffers.
pub fn project_icon_decoded_bytes(bytes: &[u8]) -> Result<usize, IconError> {
    decode::working_bytes(bytes)
}

/// Decode one size-bounded still image into a PNG with no source metadata.
pub fn normalize_project_icon(bytes: &[u8]) -> Result<Vec<u8>, IconError> {
    project_icon_decoded_bytes(bytes)?;
    normalize(bytes)
}

/// An icon checked against decoder limits, paired with the input that was measured.
pub struct PreparedProjectIcon {
    bytes: Vec<u8>,
    decoded_bytes: usize,
}

impl PreparedProjectIcon {
    pub fn prepare(bytes: Vec<u8>) -> Result<Self, IconError> {
        let decoded_bytes = project_icon_decoded_bytes(&bytes)?;
        Ok(Self {
            bytes,
            decoded_bytes,
        })
    }

    pub fn decoded_bytes(&self) -> usize {
        self.decoded_bytes
    }

    pub fn normalize(self) -> Result<Vec<u8>, IconError> {
        normalize(&self.bytes)
    }
}

fn normalize(bytes: &[u8]) -> Result<Vec<u8>, IconError> {
    let image = if let Some(chunks) = bytes.strip_prefix(PNG) {
        decode::png(bytes, chunks)?
    } else if bytes.starts_with(b"\xff\xd8") {
        decode::jpeg(bytes)?
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        decode::webp(bytes)?
    } else {
        return Err(IconError::Unsupported);
    };
    image.thumbnail()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Size(u32, u32);

impl Size {
    fn checked(self) -> Result<Self, IconError> {
        if (1..=MAX_EDGE).contains(&self.0) && (1..=MAX_EDGE).contains(&self.1) {
            Ok(self)
        } else {
            Err(IconError::Dimensions)
        }
    }

    fn pixels(self) -> usize {
        (self.0 * self.1) as usize
    }

    fn fit(self) -> Self {
        let edge = self.0.max(self.1);
        if edge <= THUMBNAIL_EDGE {
            return self;
        }
        let scale = |side: u32| ((side * THUMBNAIL_EDGE + edge / 2) / edge).max(1);
        Self(scale(self.0), scale(self.1))
    }
}

#[derive(Clone, Copy)]
enum Samples {
    Gray,
    GrayAlpha,
    Rgb,
    Rgba,
}

impl Samples {
    fn channels(self) -> usize {
        match self {
            Self::Gray => 1,
            Self::GrayAlpha => 2,
            Self::Rgb => 3,
            Self::Rgba => 4,
        }
    }

    fn rgba(self, bytes: &[u8], index: usize) -> [u8; 4] {
        let index = index * self.channels();
        let red = bytes[index];
        match self {
            Self::Gray => [red, red, red, 255],
            Self::GrayAlpha => [red, red, red, bytes[index + 1]],
            Self::Rgb => [red, bytes[index + 1], bytes[index + 2], 255],
            Self::Rgba => [red, bytes[index + 1], bytes[index + 2], bytes[index + 3]],
        }
    }
}

struct Raster {
    size: Size,
    samples: Samples,
    pixels: Vec<u8>,
    orientation: Orientation,
}

impl Raster {
    fn thumbnail(self) -> Result<Vec<u8>, IconError> {
        let original = self.orientation.size(self.size);
        let target = original.fit();
        let mut pixels = Vec::with_capacity(target.pixels() * 4);
        for y in 0..target.1 {
            let rows = y * original.1 / target.1..(y + 1) * original.1 / target.1;
            for x in 0..target.0 {
                let columns = x * original.0 / target.0..(x + 1) * original.0 / target.0;
                pixels.extend_from_slice(&self.average(rows.clone(), columns));
            }
        }
        drop(self);
        let mut png = Vec::new();
        let mut output = png::Encoder::new(&mut png, target.0, target.1);
        output.set_color(png::ColorType::Rgba);
        let mut writer = output.write_header().map_err(|_| IconError::Malformed)?;
        writer
            .write_image_data(&pixels)
            .map_err(|_| IconError::Malformed)?;
        writer.finish().map_err(|_| IconError::Malformed)?;
        Ok(png)
    }

    fn average(&self, rows: std::ops::Range<u32>, columns: std::ops::Range<u32>) -> [u8; 4] {
        let mut sum = [0_u64; 4];
        let count = (rows.len() * columns.len()) as u64;
        for y in rows {
            for x in columns.clone() {
                let (x, y) = self.orientation.source(self.size, x, y);
                let [r, g, b, a] = self
                    .samples
                    .rgba(&self.pixels, (y * self.size.0 + x) as usize)
                    .map(u64::from);
                sum[0] += r * a;
                sum[1] += g * a;
                sum[2] += b * a;
                sum[3] += a;
            }
        }
        let alpha = rounded(sum[3], count);
        if alpha == 0 {
            return [0; 4];
        }
        [
            rounded(sum[0], sum[3]),
            rounded(sum[1], sum[3]),
            rounded(sum[2], sum[3]),
            alpha,
        ]
    }
}

fn rounded(sum: u64, count: u64) -> u8 {
    ((sum + count / 2) / count) as u8
}

#[cfg(test)]
mod tests;
