#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use super::{IMDB_MAX_DIGITS, IdError, ImdbId, MbId, TmdbId, TvdbId};

#[test]
fn tmdb_id_accepts_positive() {
    let id = TmdbId::try_from(550_i64).expect("550 is a valid tmdb id");
    assert_eq!(550, id.get());
}

#[test]
fn tmdb_id_rejects_zero() {
    assert_eq!(Err(IdError::TmdbOutOfRange(0)), TmdbId::try_from(0_i64));
    assert_eq!(Err(IdError::TmdbOutOfRange(0)), TmdbId::try_from(0_u32));
}

#[test]
fn tmdb_id_rejects_negative() {
    assert_eq!(Err(IdError::TmdbOutOfRange(-7)), TmdbId::try_from(-7_i64));
}

#[test]
fn tmdb_id_rejects_overflow() {
    let too_big = i64::from(u32::MAX) + 1;
    assert_eq!(
        Err(IdError::TmdbOutOfRange(too_big)),
        TmdbId::try_from(too_big)
    );
}

#[test]
fn tvdb_id_accepts_positive() {
    let id = TvdbId::try_from(81189_i64).expect("81189 is a valid tvdb id");
    assert_eq!(81189, id.get());
}

#[test]
fn tvdb_id_rejects_zero() {
    assert_eq!(Err(IdError::TvdbOutOfRange(0)), TvdbId::try_from(0_i64));
    assert_eq!(Err(IdError::TvdbOutOfRange(0)), TvdbId::try_from(0_u32));
}

#[test]
fn tvdb_id_rejects_negative() {
    assert_eq!(Err(IdError::TvdbOutOfRange(-7)), TvdbId::try_from(-7_i64));
}

#[test]
fn tvdb_id_rejects_overflow() {
    let too_big = i64::from(u32::MAX) + 1;
    assert_eq!(
        Err(IdError::TvdbOutOfRange(too_big)),
        TvdbId::try_from(too_big)
    );
}

#[test]
fn tvdb_id_display_is_numeric() {
    let id = TvdbId::try_from(81189_i64).expect("valid tvdb id");
    assert_eq!("81189", id.to_string());
}

#[test]
fn imdb_id_accepts_canonical() {
    let id = ImdbId::try_from("tt0111161").expect("canonical imdb id is valid");
    assert_eq!("tt0111161", id.as_str());
}

#[test]
fn imdb_id_rejects_missing_prefix() {
    assert_eq!(
        Err(IdError::MalformedImdb("0111161".to_owned())),
        ImdbId::try_from("0111161")
    );
}

#[test]
fn imdb_id_rejects_prefix_only() {
    assert_eq!(
        Err(IdError::MalformedImdb("tt".to_owned())),
        ImdbId::try_from("tt")
    );
}

#[test]
fn imdb_id_rejects_non_digit_tail() {
    assert_eq!(
        Err(IdError::MalformedImdb("tt01a161".to_owned())),
        ImdbId::try_from("tt01a161")
    );
}

#[test]
fn imdb_id_rejects_empty() {
    assert_eq!(
        Err(IdError::MalformedImdb(String::new())),
        ImdbId::try_from(String::new())
    );
}

#[test]
fn imdb_id_display_is_canonical_form() {
    let id = ImdbId::try_from("tt9999999").expect("valid imdb id");
    assert_eq!("tt9999999", id.to_string());
}

#[test]
fn an_indexer_id_in_canonical_form_is_read() {
    assert_eq!(
        Some("tt33764258".to_owned()),
        from_indexer("tt33764258"),
        "a canonical id is read as written"
    );
    assert_eq!(
        Some("tt0133093".to_owned()),
        from_indexer(" tt0133093 "),
        "surrounding whitespace is trimmed off the id"
    );
}

#[test]
fn a_digits_only_indexer_id_gains_the_prefix_and_the_padding() {
    // torznab's `imdb` attribute carries the number alone, and Jackett
    // writes it without the zero padding IMDb itself uses.
    assert_eq!(
        Some("tt0133093".to_owned()),
        from_indexer("133093"),
        "a bare number gains the tt prefix and the padding"
    );
}

#[test]
fn an_empty_malformed_or_placeholder_indexer_id_is_unset() {
    // An indexer that has no id writes an empty string or a zero; neither
    // names a title, so neither may be compared against one.
    for value in [
        "",
        "  ",
        "tt",
        "tt12a4",
        "abc",
        "-1",
        "0",
        "0000000",
        "tt0000000",
    ] {
        assert_eq!(None, from_indexer(value), "{value:?}");
    }
}

#[test]
fn the_same_title_is_one_id_whatever_its_zero_padding() {
    let padded = ImdbId::try_from("tt0133093").expect("valid imdb id");
    for written in ["tt133093", "tt00133093"] {
        let id = ImdbId::try_from(written).expect("valid imdb id");
        assert_eq!(padded, id, "{written} is stored as IMDb's seven digits");
    }
    let long = ImdbId::try_from("tt33764258").expect("valid imdb id");
    assert_eq!(
        "tt33764258",
        long.as_str(),
        "an eight-digit number needs no padding"
    );
}

#[test]
fn an_overlong_number_is_refused() {
    let longest = format!("tt{}", "1".repeat(IMDB_MAX_DIGITS));
    assert!(
        ImdbId::try_from(longest.as_str()).is_ok(),
        "a number at the cap is an id"
    );
    let overlong = format!("tt{}", "1".repeat(IMDB_MAX_DIGITS + 1));
    assert_eq!(
        Err(IdError::MalformedImdb(overlong.clone())),
        ImdbId::try_from(overlong.as_str()),
        "a number past the cap is malformed"
    );
    assert_eq!(
        None,
        from_indexer(&"1".repeat(1 << 20)),
        "an untrusted megabyte of digits names no title"
    );
}

#[test]
fn different_titles_are_told_apart() {
    let movie = ImdbId::try_from("tt33764258").expect("valid imdb id");
    let namesake = ImdbId::try_from("tt40188305").expect("valid imdb id");
    assert_ne!(movie, namesake, "two numbers are two titles");
    // Padding is stripped, not every zero: tt1330930 is another title.
    let bare = ImdbId::try_from("tt133093").expect("valid imdb id");
    let shifted = ImdbId::try_from("tt1330930").expect("valid imdb id");
    assert_ne!(
        bare, shifted,
        "a trailing zero is part of the number, not padding"
    );
}

// A canonical RFC-4122 MusicBrainz id: 8-4-4-4-12 lowercase hex with
// the four hyphens at the fixed positions. MusicBrainz MBIDs are exactly
// this shape, so the newtype pins it.
const VALID_MBID: &str = "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d";

#[test]
fn mb_id_accepts_canonical_uuid() {
    let id = MbId::try_from(VALID_MBID).expect("canonical mbid is valid");
    assert_eq!(VALID_MBID, id.as_str());
}

#[test]
fn mb_id_accepts_canonical_uuid_from_string() {
    let id = MbId::try_from(VALID_MBID.to_owned()).expect("canonical mbid is valid");
    assert_eq!(VALID_MBID, id.as_str());
}

#[test]
fn mb_id_rejects_too_short() {
    let short = "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600";
    assert_eq!(
        Err(IdError::MalformedMb(short.to_owned())),
        MbId::try_from(short),
    );
}

#[test]
fn mb_id_rejects_too_long() {
    let long = "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600dd";
    assert_eq!(
        Err(IdError::MalformedMb(long.to_owned())),
        MbId::try_from(long),
    );
}

#[test]
fn mb_id_rejects_non_hex_digit() {
    // `z` is not a hex digit; everything else is canonical.
    let non_hex = "z10bbbfc-cf9e-42e0-be17-e2c3e1d2600d";
    assert_eq!(
        Err(IdError::MalformedMb(non_hex.to_owned())),
        MbId::try_from(non_hex),
    );
}

#[test]
fn mb_id_rejects_uppercase_hex() {
    // Canonical form is lowercase; the uppercase `B` must be rejected.
    let upper = "B10BBBFC-CF9E-42E0-BE17-E2C3E1D2600D";
    assert_eq!(
        Err(IdError::MalformedMb(upper.to_owned())),
        MbId::try_from(upper),
    );
}

#[test]
fn mb_id_rejects_misplaced_hyphens() {
    // Right length, hyphens in the wrong group boundaries (4-4-4-4-12).
    let misplaced = "b10b-bbfc-cf9e-42e0be17-e2c3e1d2600d";
    assert_eq!(
        Err(IdError::MalformedMb(misplaced.to_owned())),
        MbId::try_from(misplaced),
    );
}

#[test]
fn mb_id_rejects_empty() {
    assert_eq!(
        Err(IdError::MalformedMb(String::new())),
        MbId::try_from(String::new()),
    );
}

#[test]
fn mb_id_display_round_trips() {
    let id = MbId::try_from(VALID_MBID).expect("valid mbid");
    assert_eq!(VALID_MBID, id.to_string());
}

#[cfg(feature = "serde")]
#[test]
fn mb_id_serde_round_trips_as_the_bare_string() {
    let id = MbId::try_from(VALID_MBID).expect("valid mbid");
    let json = serde_json::to_string(&id).expect("serialize mbid");
    // A `String` newtype serialises transparently as the inner string.
    assert_eq!(format!("\"{VALID_MBID}\""), json);
    let back: MbId = serde_json::from_str(&json).expect("deserialize mbid");
    assert_eq!(id, back);
}

#[cfg(feature = "serde")]
#[test]
fn an_imdb_id_read_from_json_is_checked_and_padded() {
    let read: ImdbId = serde_json::from_str("\"tt133093\"").expect("deserialize imdb id");
    assert_eq!(
        ImdbId::try_from("tt0133093").expect("valid imdb id"),
        read,
        "an id read from json is padded like any other"
    );
    assert!(
        serde_json::from_str::<ImdbId>("\"tt12a4\"").is_err(),
        "a malformed id read from json is refused"
    );
}

#[cfg(feature = "serde")]
#[test]
fn tmdb_id_serde_round_trips_as_the_bare_number() {
    let id = TmdbId::try_from(550_u32).expect("valid tmdb id");
    let json = serde_json::to_string(&id).expect("serialize tmdb id");
    assert_eq!("550", json);
    let back: TmdbId = serde_json::from_str(&json).expect("deserialize tmdb id");
    assert_eq!(id, back);
}

#[cfg(feature = "serde")]
#[test]
fn a_zero_tmdb_id_read_from_json_is_refused() {
    let refused = serde_json::from_str::<TmdbId>("0").expect_err("a zero tmdb id is refused");
    assert!(
        refused
            .to_string()
            .contains("TMDB id must be a positive integer"),
        "a zero tmdb id is refused as a non-positive TMDB id, got: {refused}"
    );
}

#[cfg(feature = "serde")]
#[test]
fn tvdb_id_serde_round_trips_as_the_bare_number() {
    let id = TvdbId::try_from(81189_u32).expect("valid tvdb id");
    let json = serde_json::to_string(&id).expect("serialize tvdb id");
    assert_eq!("81189", json);
    let back: TvdbId = serde_json::from_str(&json).expect("deserialize tvdb id");
    assert_eq!(id, back);
}

#[cfg(feature = "serde")]
#[test]
fn a_zero_tvdb_id_read_from_json_is_refused() {
    let refused = serde_json::from_str::<TvdbId>("0").expect_err("a zero tvdb id is refused");
    assert!(
        refused
            .to_string()
            .contains("TVDB id must be a positive integer"),
        "a zero tvdb id is refused as a non-positive TVDB id, got: {refused}"
    );
}

#[cfg(feature = "serde")]
#[test]
fn an_uppercase_mb_id_read_from_json_is_refused() {
    let upper = format!("\"{}\"", VALID_MBID.to_uppercase());
    let refused = serde_json::from_str::<MbId>(&upper).expect_err("an uppercase mbid is refused");
    assert!(
        refused
            .to_string()
            .contains("MusicBrainz id must be a canonical lowercase UUID"),
        "an uppercase mbid is refused as a non-canonical MusicBrainz id, got: {refused}"
    );
}

fn from_indexer(value: &str) -> Option<String> {
    ImdbId::from_indexer(value).map(|id| id.as_str().to_owned())
}
