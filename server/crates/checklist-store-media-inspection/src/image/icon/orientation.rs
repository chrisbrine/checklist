use super::Size;
use crate::read;

#[derive(Clone, Copy)]
pub(super) struct Orientation(u16);

impl Orientation {
    pub(super) fn read(metadata: Option<&[u8]>) -> Self {
        Self(metadata.and_then(tiff_orientation).unwrap_or(1))
    }

    pub(super) fn size(self, size: Size) -> Size {
        if self.0 >= 5 {
            Size(size.1, size.0)
        } else {
            size
        }
    }

    pub(super) fn source(self, Size(width, height): Size, x: u32, y: u32) -> (u32, u32) {
        match self.0 {
            2 => (width - 1 - x, y),
            3 => (width - 1 - x, height - 1 - y),
            4 => (x, height - 1 - y),
            5 => (y, x),
            6 => (y, height - 1 - x),
            7 => (width - 1 - y, height - 1 - x),
            8 => (width - 1 - y, x),
            _ => (x, y),
        }
    }
}

fn tiff_orientation(data: &[u8]) -> Option<u16> {
    let tiff = data.strip_prefix(b"Exif\0\0").unwrap_or(data);
    let little = match tiff.get(..4)? {
        b"II*\0" => true,
        b"MM\0*" => false,
        _ => return None,
    };
    let word = if little {
        u16::from_le_bytes
    } else {
        u16::from_be_bytes
    };
    let long = if little {
        u32::from_le_bytes
    } else {
        u32::from_be_bytes
    };
    let directory = tiff.get(long(read(tiff, 4)?) as usize..)?;
    let entries = usize::from(word(read(directory, 0)?));
    for entry in directory.get(2..)?.chunks_exact(12).take(entries) {
        if word(read(entry, 0)?) == 0x0112
            && word(read(entry, 2)?) == 3
            && long(read(entry, 4)?) == 1
        {
            let orientation = word(read(entry, 8)?);
            return (1..=8).contains(&orientation).then_some(orientation);
        }
    }
    None
}
