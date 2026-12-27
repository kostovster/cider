const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
const JPEG_START: [u8; 2] = [0xff, 0xd8];
const JPEG_MARK: u8 = 0xff;
// Bits a lossless WebP gives each side, stored less one.
const LOSSLESS_SIDE_BITS: u32 = 14;

/// The size of a picture in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PictureSize {
    pub width: u32,
    pub height: u32,
}

impl PictureSize {
    /// The size `picture` states in its head; `None` when it is no JPEG, PNG or
    /// WebP, or is cut off before it says so.
    #[must_use]
    pub fn read(picture: &[u8]) -> Option<Self> {
        png(picture)
            .or_else(|| jpeg(picture))
            .or_else(|| webp(picture))
            .filter(|size| 0 < size.width && 0 < size.height)
    }
}

fn array<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    bytes.get(at..)?.first_chunk().copied()
}

fn png(picture: &[u8]) -> Option<PictureSize> {
    picture.starts_with(PNG_SIGNATURE).then_some(())?;
    Some(PictureSize {
        width: u32::from_be_bytes(array(picture, 16)?),
        height: u32::from_be_bytes(array(picture, 20)?),
    })
}

fn jpeg(picture: &[u8]) -> Option<PictureSize> {
    let mut rest = picture.strip_prefix(&JPEG_START)?;
    loop {
        rest = rest.strip_prefix(&[JPEG_MARK])?;
        match *rest.first()? {
            // A mark may be drawn out by any number of the same byte.
            JPEG_MARK => {}
            // Marks that stand alone.
            0x01 | 0xd0..=0xd8 => rest = rest.get(1..)?,
            mark => {
                let length = usize::from(u16::from_be_bytes(array(rest, 1)?));
                if states_size(mark) {
                    return Some(PictureSize {
                        width: u16::from_be_bytes(array(rest, 6)?).into(),
                        height: u16::from_be_bytes(array(rest, 4)?).into(),
                    });
                }
                rest = rest.get(1 + length..)?;
            }
        }
    }
}

// The frame headers; the four codes between them are tables of other kinds.
const fn states_size(mark: u8) -> bool {
    matches!(mark, 0xc0..=0xcf) && !matches!(mark, 0xc4 | 0xc8 | 0xcc)
}

fn webp(picture: &[u8]) -> Option<PictureSize> {
    let is_webp = picture.starts_with(b"RIFF") && array(picture, 8) == Some(*b"WEBP");
    is_webp.then_some(())?;
    match &array::<4>(picture, 12)? {
        b"VP8X" => {
            let [w0, w1, w2, h0, h1, h2] = array(picture, 24)?;
            Some(PictureSize {
                width: u32::from_le_bytes([w0, w1, w2, 0]) + 1,
                height: u32::from_le_bytes([h0, h1, h2, 0]) + 1,
            })
        }
        b"VP8 " => {
            let side =
                |at| array(picture, at).map(|raw| u32::from(u16::from_le_bytes(raw) & 0x3fff));
            Some(PictureSize {
                width: side(26)?,
                height: side(28)?,
            })
        }
        b"VP8L" => {
            let sides = u32::from_le_bytes(array(picture, 21)?);
            let side = |shift: u32| ((sides >> shift) & ((1 << LOSSLESS_SIDE_BITS) - 1)) + 1;
            Some(PictureSize {
                width: side(0),
                height: side(LOSSLESS_SIDE_BITS),
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod test {
    use super::PictureSize;

    const SIZE: PictureSize = PictureSize {
        width: 1_200,
        height: 1_184,
    };

    fn png() -> Vec<u8> {
        [
            b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".as_slice(),
            &SIZE.width.to_be_bytes(),
            &SIZE.height.to_be_bytes(),
            &[8, 2, 0, 0, 0],
        ]
        .concat()
    }

    fn jpeg(frame: u8) -> Vec<u8> {
        [
            [0xff, 0xd8, 0xff, 0xe0, 0, 6].as_slice(),
            b"JFIF",
            // A table no size stands in, behind a drawn-out mark.
            &[0xff, 0xff, 0xff, 0xc4, 0, 4, 9, 9],
            &[0xff, frame, 0, 11, 8, 0x04, 0xa0, 0x04, 0xb0, 1, 1, 0x11, 0],
        ]
        .concat()
    }

    fn webp(chunk: &[u8]) -> Vec<u8> {
        [b"RIFF\0\0\0\0WEBP".as_slice(), chunk].concat()
    }

    #[test]
    fn a_picture_states_its_size_in_its_head() {
        let lossy = [
            b"VP8 \0\0\0\0\0\0\0\x9d\x01\x2a".as_slice(),
            &[0xb0, 0x44, 0xa0, 0x04],
        ]
        .concat();
        let lossless = [
            b"VP8L\0\0\0\0\x2f".as_slice(),
            &(1_199_u32 + (1_183 << 14)).to_le_bytes(),
        ]
        .concat();
        let extended = [
            b"VP8X\x0a\0\0\0\0\0\0\0".as_slice(),
            &[0xaf, 0x04, 0, 0x9f, 0x04, 0],
        ]
        .concat();
        for (kind, picture) in [
            ("png", png()),
            ("baseline jpeg", jpeg(0xc0)),
            ("progressive jpeg", jpeg(0xc2)),
            ("lossy webp", webp(&lossy)),
            ("lossless webp", webp(&lossless)),
            ("extended webp", webp(&extended)),
        ] {
            assert_eq!(Some(SIZE), PictureSize::read(&picture), "{kind}");
        }
    }

    #[test]
    fn what_is_no_whole_head_of_a_picture_states_no_size() {
        for (kind, bytes) in [
            ("nothing", vec![]),
            ("a page", b"<html>not found</html>".to_vec()),
            ("a gif", b"GIF89a\x10\0\x10\0".to_vec()),
            ("a jpeg's start", vec![0xff, 0xd8, 0xff]),
            (
                "a jpeg part running past the end",
                vec![0xff, 0xd8, 0xff, 0xe0, 0xff, 0xff, 1],
            ),
            (
                "a jpeg part of no length",
                vec![0xff, 0xd8, 0xff, 0xe0, 0, 0, 0xff],
            ),
            ("a webp of another kind", webp(b"ALPH\0\0\0\0")),
        ] {
            assert_eq!(None, PictureSize::read(&bytes), "{kind}");
        }
        for picture in [png(), jpeg(0xc0)] {
            for end in 0..picture.len() {
                // Only whether it returns at all counts: a cut may still leave the size.
                let _ = PictureSize::read(&picture[..end]);
            }
        }
    }
}
