//! Shared path primitives: the folder a file lies in, per-component filename
//! sanitisation and URL path-segment percent-encoding.
//!
//! The last two live here because both are security-sensitive path plumbing
//! shared across adapter crates that cannot depend on each other.

use std::path::Path;

// Most filesystems cap a component at 255 bytes.
const MAX_COMPONENT_BYTES: usize = 255;

const REPLACEMENT_CHAR: char = '-';

// Eight hex digits of an FNV-1a hash is ample for disambiguation.
const TRUNCATION_HASH_HEX_LEN: usize = 8;

// The non-alphanumeric bytes each encoder leaves literal.
const PATH_SEGMENT_MARKS: &[u8] = b"-_~";
const UNRESERVED_MARKS: &[u8] = b"-._~";

/// The folder `path` lies in; `.` for a bare file name.
#[must_use]
pub fn folder_of(path: &Path) -> &Path {
    path.parent()
        .filter(|folder| !folder.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

/// Sanitise one path component for safe use as a directory or file name.
///
/// Applied per component, never to a whole path, so a library root is never
/// re-interpreted. Steps:
///
/// 1. Trailing whitespace is stripped.
/// 2. The Linux path separator `/`, the NUL byte `\0`, and the Windows path
///    separator `\` are replaced with `-`. `\` is neutralised because slskd
///    folder names are Windows-style.
/// 3. A component longer than `MAX_COMPONENT_BYTES` is truncated on a UTF-8
///    boundary and given a short hash suffix so two long components that share a
///    prefix stay distinct.
///
/// An empty or all-whitespace component sanitises to `-` so it never collapses
/// to a path-traversal-significant name (`.`, `..`, or the empty string).
#[must_use]
pub fn sanitise_component(component: &str) -> String {
    let trimmed = component.trim_end();
    let replaced: String = trimmed
        .chars()
        .map(|ch| {
            if ch == '/' || ch == '\0' || ch == '\\' {
                REPLACEMENT_CHAR
            } else {
                ch
            }
        })
        .collect();
    let guarded = guard_special_name(&replaced);
    truncate_with_hash(&guarded, MAX_COMPONENT_BYTES)
}

/// [`sanitise_component`] for a component that must leave `reserved` bytes of
/// the 255-byte component limit free, cut the same way when longer.
#[must_use]
pub fn sanitise_component_reserving(component: &str, reserved: usize) -> String {
    truncate_with_hash(
        &sanitise_component(component),
        MAX_COMPONENT_BYTES.saturating_sub(reserved),
    )
}

fn guard_special_name(component: &str) -> String {
    if component.is_empty() || component == "." || component == ".." {
        REPLACEMENT_CHAR.to_string()
    } else {
        component.to_owned()
    }
}

fn truncate_with_hash(component: &str, max_bytes: usize) -> String {
    if component.len() <= max_bytes {
        return component.to_owned();
    }
    let hash = format!(
        "{:0width$x}",
        fnv1a(component),
        width = TRUNCATION_HASH_HEX_LEN
    );
    // Reserve room for `-<hash>` within the byte budget, then cut the head on a
    // UTF-8 boundary so the result stays valid and within `max_bytes`.
    let budget = max_bytes.saturating_sub(TRUNCATION_HASH_HEX_LEN + 1);
    let head = component.floor_char_boundary(budget);
    format!("{}{REPLACEMENT_CHAR}{hash}", &component[..head])
}

// Used only for component disambiguation, not security.
fn fnv1a(input: &str) -> u32 {
    const OFFSET_BASIS: u32 = 0x811c_9dc5;
    const PRIME: u32 = 0x0100_0193;
    let mut hash = OFFSET_BASIS;
    for byte in input.bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

/// Percent-encode one URL path segment, encoding every byte outside the RFC 3986
/// unreserved set MINUS `.` -- so `.`/`..` become `%2E`/`%2E%2E` and can never be
/// read as a path-traversal segment.
///
/// The output uses UPPERCASE hex.
#[must_use]
pub fn encode_path_segment(segment: &str) -> String {
    encode_outside(segment, PATH_SEGMENT_MARKS)
}

/// Percent-encode one URL path segment, encoding every byte outside the RFC 3986
/// unreserved set: `.` stays literal, so `.`/`..` still read as dot segments.
///
/// The output uses UPPERCASE hex.
#[must_use]
pub fn encode_unreserved(segment: &str) -> String {
    encode_outside(segment, UNRESERVED_MARKS)
}

fn encode_outside(segment: &str, kept_marks: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || kept_marks.contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    out
}

/// Percent-decode a segment produced by [`encode_path_segment`].
///
/// Returns `None` on a truncated or non-hex `%` escape, or invalid UTF-8, so a
/// malformed input fails closed rather than decoding to garbage. Path grain: `+`
/// is a literal, not a space.
#[must_use]
pub fn percent_decode(segment: &str) -> Option<String> {
    let bytes = segment.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = char::from(*bytes.get(i + 1)?).to_digit(16)?;
            let lo = char::from(*bytes.get(i + 2)?).to_digit(16)?;
            out.push(u8::try_from(hi * 16 + lo).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod test {
    use std::path::Path;

    use super::{
        MAX_COMPONENT_BYTES, encode_path_segment, encode_unreserved, folder_of, percent_decode,
        sanitise_component, sanitise_component_reserving,
    };

    // Soulseek folder release ids and blocklist rows hash the unreserved form,
    // and `artists.bio_source_url` stores it: these bytes never change.
    const PINNED_SEGMENTS: [(&str, &str, &str); 5] = [
        (
            "Guns N' Roses (2012).jpg",
            "Guns%20N%27%20Roses%20%282012%29.jpg",
            "Guns%20N%27%20Roses%20%282012%29%2Ejpg",
        ),
        ("a.b", "a.b", "a%2Eb"),
        ("Déjà Vu", "D%C3%A9j%C3%A0%20Vu", "D%C3%A9j%C3%A0%20Vu"),
        (r"Music\..", "Music%5C..", "Music%5C%2E%2E"),
        ("ev/il?x#y", "ev%2Fil%3Fx%23y", "ev%2Fil%3Fx%23y"),
    ];

    #[test]
    fn a_bare_file_name_lies_in_the_working_directory() {
        assert_eq!(
            ["/data", "data", ".", ".", "."].map(Path::new),
            [
                "/data/cider.db",
                "data/cider.db",
                "./cider.db",
                "cider.db",
                "/"
            ]
            .map(|path| folder_of(Path::new(path))),
        );
    }

    #[test]
    fn both_encoders_keep_their_pinned_bytes() {
        let expected: Vec<(&str, String, String)> = PINNED_SEGMENTS
            .iter()
            .map(|&(raw, unreserved, path_segment)| {
                (raw, unreserved.to_owned(), path_segment.to_owned())
            })
            .collect();
        let encoded: Vec<(&str, String, String)> = PINNED_SEGMENTS
            .iter()
            .map(|&(raw, _, _)| (raw, encode_unreserved(raw), encode_path_segment(raw)))
            .collect();
        assert_eq!(expected, encoded);
    }

    #[test]
    fn sanitise_strips_trailing_whitespace() {
        assert_eq!("Movie (2024)", sanitise_component("Movie (2024)   "));
    }

    #[test]
    fn sanitise_replaces_reserved_chars() {
        assert_eq!("a-b", sanitise_component("a/b"));
        assert_eq!("a-b", sanitise_component("a\0b"));
        assert_eq!("a-b", sanitise_component(r"a\b"));
    }

    #[test]
    fn sanitise_guards_traversal_names() {
        assert_eq!("-", sanitise_component(""));
        assert_eq!("-", sanitise_component("."));
        assert_eq!("-", sanitise_component(".."));
        assert_eq!("-", sanitise_component("   "));
    }

    #[test]
    fn sanitise_truncates_overlong_component_with_hash() {
        let long = "Z".repeat(MAX_COMPONENT_BYTES + 50);
        let out = sanitise_component(&long);
        assert!(
            out.len() <= MAX_COMPONENT_BYTES,
            "fits the cap: {}",
            out.len()
        );
        assert!(out.contains('-'), "carries the disambiguating hash suffix");
        // Two distinct long names with a shared prefix stay distinct.
        let other = format!("{}DIFFERENT", "Z".repeat(MAX_COMPONENT_BYTES + 10));
        assert_ne!(sanitise_component(&long), sanitise_component(&other));
    }

    #[test]
    fn a_reserving_sanitise_cuts_a_component_to_leave_the_reserve_free() {
        let name = "交".repeat(80);
        let out = sanitise_component_reserving(&name, 32);
        assert!(
            out.len() <= MAX_COMPONENT_BYTES - 32 && out.contains('-'),
            "{} bytes, cut with its hash: {out}",
            out.len()
        );
        assert_eq!(
            sanitise_component_reserving("Movie (2024)", 32),
            sanitise_component("Movie (2024)"),
            "a component that fits is only sanitised"
        );
    }

    #[test]
    fn a_truncated_component_cuts_back_to_a_char_boundary() {
        // The head's budget, 255 less the `-` and the 8-digit hash, is 246 bytes: inside the
        // 123rd two-byte `é`, so the head keeps 122 of them; `2db322ac` is the component's FNV-1a.
        let component = format!("a{}", "é".repeat(200));
        assert_eq!(
            format!("a{}-2db322ac", "é".repeat(122)),
            sanitise_component(&component),
            "the head steps back to the character boundary below its budget",
        );
    }

    #[test]
    fn sanitise_leaves_short_unicode_untouched() {
        assert_eq!("Amélie (2001)", sanitise_component("Amélie (2001)"));
    }

    #[test]
    fn encode_path_segment_neutralizes_url_metacharacters() {
        assert_eq!("a%2Fb", encode_path_segment("a/b"));
        assert_eq!("a%3Fb", encode_path_segment("a?b"));
        assert_eq!("a%23b", encode_path_segment("a#b"));
        assert_eq!("%2E%2E", encode_path_segment(".."));
        assert_eq!("a%5Cb", encode_path_segment(r"a\b"));
        assert_eq!("plain-User_1~", encode_path_segment("plain-User_1~"));
    }

    #[test]
    fn percent_decode_reverses_encode_path_segment() {
        for raw in ["a/b", "a?b", "..", r"a\b", "plain-User_1~", "naïve 日本"] {
            assert_eq!(
                Some(raw.to_owned()),
                percent_decode(&encode_path_segment(raw))
            );
        }
    }

    #[test]
    fn percent_decode_reads_a_plus_as_a_plus() {
        assert_eq!(Some("a+b".to_owned()), percent_decode("a+b"));
    }

    #[test]
    fn percent_decode_fails_closed_on_malformed_escape() {
        assert_eq!(None, percent_decode("a%2"));
        assert_eq!(None, percent_decode("a%2G"));
        assert_eq!(None, percent_decode("a%zz"));
        assert_eq!(None, percent_decode("%ff"));
    }
}
