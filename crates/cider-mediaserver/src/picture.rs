const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
const JPEG_START: [u8; 2] = [0xff, 0xd8];
const JPEG_MARK: u8 = 0xff;
// Bits a lossless WebP gives each side, stored less one.
const LOSSLESS_SIDE_BITS: u32 = 14;

// Points a grey copy keeps each way, whatever the proportions of its picture.
const GREY_SIDE: u8 = 16;
const COLOURS: usize = 3;
// What red, green and blue each add to how light a pixel looks, in thousandths.
const LIGHTNESS: [u32; COLOURS] = [299, 587, 114];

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

/// A small grey copy of a picture, by which it is compared with another.
#[derive(Debug, Clone, PartialEq)]
pub struct GreyCopy {
    // How much lighter each point is than all of them on average.
    points: Vec<f64>,
}

impl GreyCopy {
    /// The grey copy of `ppm`, a small picture in binary PPM of any proportions,
    /// up to 255 pixels a side; `None` when it is none or is cut off.
    #[must_use]
    pub fn read(ppm: &[u8]) -> Option<Self> {
        let (extent, rest) = line(ppm.strip_prefix(b"P6\n")?)?;
        let (lightest, pixels) = line(rest)?;
        (lightest == "255").then_some(())?;
        let (width, height) = extent.split_once(' ')?;
        let width = usize::from(width.parse::<u8>().ok()?);
        let height = usize::from(height.parse::<u8>().ok()?);
        let pixels = pixels.get(..width * height * COLOURS)?;
        let side = usize::from(GREY_SIDE);
        let greys = (0..side * side)
            .map(|point| {
                let (row, column) = (point / side, point % side);
                let pixel = row * height / side * width + column * width / side;
                let colours: [u8; COLOURS] = array(pixels, pixel * COLOURS)?;
                let weighed = colours.into_iter().zip(LIGHTNESS);
                let grey: u32 = weighed.map(|(colour, part)| u32::from(colour) * part).sum();
                Some(f64::from(grey))
            })
            .collect::<Option<Vec<f64>>>()?;
        let mean = greys.iter().sum::<f64>() / f64::from(u16::from(GREY_SIDE).pow(2));
        Some(Self {
            points: greys.into_iter().map(|grey| grey - mean).collect(),
        })
    }

    /// How alike the two are in where they are light and dark: 1 for one picture,
    /// however light or strong its colours, 0 for two that have nothing in common
    /// and for a picture of one grey, down to -1 for a negative.
    #[must_use]
    pub fn likeness(&self, other: &Self) -> f64 {
        let together = |one: &Self, two: &Self| -> f64 {
            one.points.iter().zip(&two.points).map(|(a, b)| a * b).sum()
        };
        let scale = (together(self, self) * together(other, other)).sqrt();
        if 0.0 < scale {
            together(self, other) / scale
        } else {
            0.0
        }
    }
}

// The text up to the next line break, and what follows it.
fn line(bytes: &[u8]) -> Option<(&str, &[u8])> {
    let end = bytes.iter().position(|&byte| byte == b'\n')?;
    Some((str::from_utf8(&bytes[..end]).ok()?, &bytes[end + 1..]))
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
    use super::{GreyCopy, PictureSize};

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

    // A small picture whose pixel `x` from the left and `y` from the top is `colour(x, y)`.
    fn ppm(width: u8, height: u8, colour: impl Fn(u8, u8) -> [u8; 3]) -> Vec<u8> {
        let mut picture = format!("P6\n{width} {height}\n255\n").into_bytes();
        for y in 0..height {
            for x in 0..width {
                picture.extend(colour(x, y));
            }
        }
        picture
    }

    fn likeness(one: &[u8], other: &[u8]) -> f64 {
        let read = |picture| GreyCopy::read(picture).expect("a small picture");
        read(one).likeness(&read(other))
    }

    #[test]
    fn a_picture_is_as_alike_to_another_as_their_light_and_dark_agree() {
        let slope = ppm(32, 32, |x, _| [x * 4; 3]);
        for (kind, other, expected) in [
            ("itself", slope.clone(), 1.0),
            ("a paler copy", ppm(32, 32, |x, _| [x * 2 + 90; 3]), 1.0),
            ("a copy cut to a strip", ppm(32, 16, |x, _| [x * 4; 3]), 1.0),
            ("its negative", ppm(32, 32, |x, _| [200 - x * 4; 3]), -1.0),
            ("the same turned", ppm(32, 32, |_, y| [y * 4; 3]), 0.0),
            ("one grey", ppm(32, 32, |_, _| [77, 13, 201]), 0.0),
        ] {
            let found = likeness(&slope, &other);
            assert!((expected - found).abs() < 1e-9, "{kind}: {found}");
            assert!((found - likeness(&other, &slope)).abs() < 1e-9, "{kind}");
        }
    }

    #[test]
    fn colours_count_by_how_light_they_look() {
        let half = |lit: [u8; 3]| ppm(16, 16, move |x, _| if x < 8 { lit } else { [90; 3] });
        // Of these greys, 76, 150 and 29, only green's is lighter than 90.
        let lighter = half([200; 3]);
        for (colour, expected) in [([255, 0, 0], -1.0), ([0, 255, 0], 1.0), ([0, 0, 255], -1.0)] {
            let found = likeness(&half(colour), &lighter);
            assert!((expected - found).abs() < 1e-9, "{colour:?}: {found}");
        }
    }

    #[test]
    fn what_is_no_whole_small_picture_has_no_grey_copy() {
        let whole = ppm(3, 2, |x, y| [x, y, 9]);
        assert!(GreyCopy::read(&whole).is_some());
        for end in 0..whole.len() {
            assert_eq!(None, GreyCopy::read(&whole[..end]), "cut at {end}");
        }
        for (kind, bytes) in [
            ("a text ppm", b"P3\n1 1\n255\n9 9 9".as_slice()),
            ("two bytes a colour", b"P6\n1 1\n65535\n\0\0\0\0\0\0"),
            ("no size", b"P6\n1\n255\n\0\0\0"),
            ("a side of none", b"P6\n0 1\n255\n\0\0\0"),
            (
                "a size past every bound",
                b"P6\n99999999999999999999 9\n255\n\0\0\0",
            ),
        ] {
            assert_eq!(None, GreyCopy::read(bytes), "{kind}");
        }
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
