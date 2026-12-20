//! The names that number one part of a set: a multi-disc rip's per-disc
//! folders and a split file's parts.

const DISC_KEYWORDS: [&str; 3] = ["disc", "disk", "cd"];
const NON_DISC_MEDIA: [&str; 5] = ["digital media", "vinyl", "cassette", "sacd", "unknown"];
const PART_KEYWORDS: [&str; 2] = ["part", "pt"];
const SEPARATORS: [char; 2] = ['.', '_'];
// A record's size in inches, which may open a medium folder's name (`12" Vinyl 1`).
const SIZE_MAX_DIGITS: usize = 2;
const INCH_MARK: char = '"';

/// The disc a folder named for one holds, or `None` for any other name.
///
/// Outer whitespace aside, the name is `disc`, `disk` or `cd` in any case, any
/// run of whitespace, `.` or `_`, a number of ASCII digits up to 65535, then
/// its end or whitespace, `.` or `_` and anything: `CD1`, `cd 02`, `Disc.1`,
/// `Disc_2_Bonus`, `Disc 2 - The Second`.
#[must_use]
pub fn disc_folder_number(name: &str) -> Option<u16> {
    numbered(name, &DISC_KEYWORDS)
}

/// The medium a folder named for one holds, or `None` for any other name.
///
/// The name reads as a disc folder's does, with `digital media`, `vinyl`,
/// `cassette`, `sacd` or `unknown` also taken for the disc word, which may
/// follow a size of one or two digits, an optional `"` and whitespace:
/// `Vinyl1`, `12" Vinyl 01`, `Digital Media 02 - Bonus`, `Unknown 01`.
#[must_use]
pub fn medium_folder_number(name: &str) -> Option<u16> {
    let medium = without_size(name.trim());
    numbered(medium, &DISC_KEYWORDS).or_else(|| numbered(medium, &NON_DISC_MEDIA))
}

/// The part a name opening with one holds, or `None` for any other name.
///
/// The name reads as a disc folder's does, with `part` or `pt` for the disc
/// word: `Part 2`, `pt.1`, `PART_3`, `pt2 - The End`.
#[must_use]
pub fn part_number(name: &str) -> Option<u16> {
    numbered(name, &PART_KEYWORDS)
}

fn numbered(name: &str, keywords: &[&str]) -> Option<u16> {
    let name = name.trim();
    keywords
        .iter()
        .find_map(|keyword| strip_prefix_ignore_case(name, keyword))
        .and_then(|rest| {
            let rest = rest.trim_start_matches(is_separator);
            let digits_end = rest
                .find(|ch: char| !ch.is_ascii_digit())
                .unwrap_or(rest.len());
            let (digits, tail) = rest.split_at(digits_end);
            (tail.is_empty() || tail.starts_with(is_separator))
                .then(|| digits.parse().ok())
                .flatten()
        })
}

fn without_size(name: &str) -> &str {
    let size_end = name
        .find(|ch: char| !ch.is_ascii_digit())
        .unwrap_or(name.len());
    let (size, rest) = name.split_at(size_end);
    let rest = rest.strip_prefix(INCH_MARK).unwrap_or(rest);
    let medium = rest.trim_start();
    if (1..=SIZE_MAX_DIGITS).contains(&size.len()) && medium.len() < rest.len() {
        medium
    } else {
        name
    }
}

fn is_separator(ch: char) -> bool {
    ch.is_whitespace() || SEPARATORS.contains(&ch)
}

fn strip_prefix_ignore_case<'name>(name: &'name str, prefix: &str) -> Option<&'name str> {
    name.get(..prefix.len())
        .filter(|head| head.eq_ignore_ascii_case(prefix))
        .and_then(|_head| name.get(prefix.len()..))
}

#[cfg(test)]
mod tests {
    use super::{disc_folder_number, medium_folder_number, part_number};

    #[test]
    fn reads_each_way_a_split_file_names_its_part() {
        for (name, part) in [
            ("Part 2", 2),
            ("part1", 1),
            ("PART_3", 3),
            ("pt.1", 1),
            ("Pt. 2", 2),
            ("pt2 - The End", 2),
        ] {
            assert_eq!(Some(part), part_number(name), "{name} names part {part}");
        }
    }

    #[test]
    fn refuses_names_that_only_start_like_a_part() {
        for name in [
            "Part",
            "Party 2",
            "Partial 1",
            "Pta 2",
            "Part one",
            "CD 2",
            "",
        ] {
            assert_eq!(None, part_number(name), "{name} names no part");
        }
    }

    #[test]
    fn reads_each_way_a_rip_names_its_disc_folders() {
        for (name, disc) in [
            ("CD1", 1),
            ("cd 2", 2),
            ("CD03", 3),
            ("Disc 1", 1),
            ("DISC2", 2),
            ("Disk3", 3),
            ("disk 4", 4),
            ("disc.1", 1),
            ("Disc_5", 5),
            ("Disc 2 - The Second", 2),
            ("CD 1 (Remastered)", 1),
            (" CD 2 ", 2),
            ("CD  2", 2),
            ("Disc . 2", 2),
            ("CD__2", 2),
            ("Disc\t3", 3),
            ("Disc 2\tBonus", 2),
            ("Disc_2_Bonus", 2),
            ("CD.2.Live", 2),
            ("Disc 2.5", 2),
            ("CD 65535", 65535),
        ] {
            assert_eq!(
                Some(disc),
                disc_folder_number(name),
                "{name} names disc {disc}"
            );
        }
    }

    #[test]
    fn refuses_names_that_only_start_like_a_disc_folder() {
        for name in [
            "CD",
            "Disc",
            "CDs",
            "Discography",
            "Disco Inferno",
            "CD1A",
            "CD2-Bonus",
            "Disc one",
            "Scans",
            "Album CD1",
            "CD99999",
            "CD 65536",
            "CD-2",
            "Disc 2-Bonus",
            "",
        ] {
            assert_eq!(None, disc_folder_number(name), "{name} names no disc");
        }
    }

    #[test]
    fn reads_each_medium_a_folder_names_with_its_size_and_tail() {
        for (name, medium) in [
            ("CD1", 1),
            ("Disc 2 - The Second", 2),
            ("disk_3", 3),
            ("Digital Media 01", 1),
            ("digital media.2", 2),
            ("Vinyl1", 1),
            ("VINYL 2", 2),
            ("12 Vinyl 01", 1),
            ("12\" Vinyl 1", 1),
            ("7\"  Vinyl_2", 2),
            ("Cassette 1", 1),
            ("Cassette_2", 2),
            ("SACD 2", 2),
            ("Unknown 01", 1),
            ("unknown02", 2),
            ("Vinyl 1 - Bonus", 1),
            ("10 CD 3", 3),
            (" Vinyl 4 ", 4),
            ("CD 2023", 2023),
            ("Cassette 65535", 65535),
        ] {
            assert_eq!(
                Some(medium),
                medium_folder_number(name),
                "{name} names medium {medium}"
            );
        }
    }

    #[test]
    fn refuses_names_that_only_end_or_start_like_a_medium_folder() {
        for name in [
            "Sounds of the Vinyl 2",
            "Best of CD 2",
            "Unknown Pleasures",
            "discography 2",
            "Vinyl",
            "Vinyls 2",
            "Cassette-2",
            "Vinyl 1-Bonus",
            "123 Vinyl 1",
            "7\"Vinyl 1",
            "12Vinyl 1",
            "Digital 1",
            "Digital  Media 1",
            "Vinyl 65536",
            "12",
            "",
        ] {
            assert_eq!(None, medium_folder_number(name), "{name} names no medium");
        }
    }

    #[test]
    fn a_disc_folder_names_no_other_medium() {
        for name in ["Digital Media 01", "12 Vinyl 1", "Vinyl 1", "Unknown 01"] {
            assert_eq!(None, disc_folder_number(name), "{name} names no disc");
        }
    }
}
