//! How a MusicBrainz release-group search is worded, in Lucene's query syntax.

use std::collections::HashSet;

use cider_core::MbId;

const FIELD_RGID: &str = "rgid";
const FIELD_REID: &str = "reid";
const ID_SEPARATOR: &str = " OR ";
const SPACED_INITIAL: &str = ". ";
const INITIAL: &str = ".";
const FIELD_RELEASE_GROUP: &str = "releasegroup";
const FIELD_ARTIST_NAME: &str = "artistname";
// Lifts the folder artist's release groups above same-titled ones by others,
// so they make the result page; the unscoped clause keeps those others.
const ARTIST_SCOPE_BOOST: u8 = 4;
const LUCENE_SPECIAL: &str = r#"+-&|!(){}[]^"~*?:\/"#;
const LUCENE_ESCAPE: char = '\\';
const WORD_SEPARATOR: &str = " ";

/// What a release-group search asks for: titles, artist names and ids.
#[derive(Debug, Clone, Copy)]
pub struct ReleaseGroupTerms<'terms> {
    pub albums: &'terms [&'terms str],
    pub artists: &'terms [&'terms str],
    pub release_groups: &'terms [MbId],
    pub releases: &'terms [MbId],
}

/// The release-group search query for `terms`; `None` when they ask for nothing.
///
/// It finds the release groups titled like an album, those crediting an artist
/// (or a spelling of one with its dotted initials joined) ranked first, and the
/// tagged release groups and releases' groups whatever their title. Lucene
/// special characters in the words are escaped.
#[must_use]
pub fn release_group_query(terms: &ReleaseGroupTerms<'_>) -> Option<String> {
    let title = lucene_words(terms.albums.iter().copied());
    let named = (!title.is_empty()).then(|| {
        let artist_words = lucene_words(terms.artists.iter().flat_map(|artist| spellings(artist)));
        if artist_words.is_empty() {
            format!("{FIELD_RELEASE_GROUP}:({title})")
        } else {
            format!(
                "({FIELD_RELEASE_GROUP}:({title}) AND {FIELD_ARTIST_NAME}:({artist_words}))^{ARTIST_SCOPE_BOOST} \
                 OR {FIELD_RELEASE_GROUP}:({title})"
            )
        }
    });
    let ids = release_group_id_query(terms.release_groups, terms.releases);
    match (ids, named) {
        (Some(ids), Some(named)) => Some(format!("{ids} OR {named}")),
        (ids, named) => ids.or(named),
    }
}

/// The query for the release groups `release_groups` and those holding
/// `releases`; `None` when both are empty.
#[must_use]
pub fn release_group_id_query(release_groups: &[MbId], releases: &[MbId]) -> Option<String> {
    let clauses: Vec<String> = [(FIELD_RGID, release_groups), (FIELD_REID, releases)]
        .into_iter()
        .filter_map(|(field, ids)| id_clause(field, ids))
        .collect();
    (!clauses.is_empty()).then(|| clauses.join(ID_SEPARATOR))
}

/// Whether the artist `name` is also searched under another spelling.
#[must_use]
pub fn is_spelled_otherwise(name: &str) -> bool {
    name.contains(SPACED_INITIAL)
}

fn id_clause(field: &str, ids: &[MbId]) -> Option<String> {
    match ids {
        [] => None,
        [only] => Some(format!("{field}:{}", only.as_str())),
        many => Some(format!(
            "{field}:({})",
            many.iter()
                .map(MbId::as_str)
                .collect::<Vec<_>>()
                .join(ID_SEPARATOR)
        )),
    }
}

// `J. Phlip` is indexed as `J.Phlip`, which the spaced words do not find.
fn spellings(name: &str) -> Vec<String> {
    let written = name.to_owned();
    if !is_spelled_otherwise(name) {
        return vec![written];
    }
    let joined = name.replace(SPACED_INITIAL, INITIAL);
    let squeezed: String = name.chars().filter(|ch| ch.is_alphanumeric()).collect();
    vec![written, joined, squeezed]
}

fn lucene_words<I, S>(texts: I) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut seen = HashSet::new();
    texts
        .into_iter()
        .flat_map(|text| {
            text.as_ref()
                .split_whitespace()
                .map(lucene_escaped)
                .collect::<Vec<_>>()
        })
        .filter(|word| seen.insert(word.to_lowercase()))
        .collect::<Vec<_>>()
        .join(WORD_SEPARATOR)
}

fn lucene_escaped(word: &str) -> String {
    word.chars()
        .fold(String::with_capacity(word.len()), |mut escaped, c| {
            if LUCENE_SPECIAL.contains(c) {
                escaped.push(LUCENE_ESCAPE);
            }
            escaped.push(c);
            escaped
        })
}

#[cfg(test)]
mod test {
    use cider_core::MbId;

    use super::{ReleaseGroupTerms, release_group_query};
    use crate::musicbrainz::test::{RELEASE_MBID, RG_MBID, RG_MBID_B, mbid};

    #[test]
    fn release_group_query_escapes_every_lucene_special_character() {
        assert_eq!(
            r#"(releasegroup:(\+\-\&\|\!\(\)\{\}\[\]\^\"\~\*\?\:\\\/ Mix) AND artistname:(AC\/DC))^4 OR releasegroup:(\+\-\&\|\!\(\)\{\}\[\]\^\"\~\*\?\:\\\/ Mix)"#,
            release_group_query(&named(
                &["AC/DC"],
                &[r#"+-&|!(){}[]^"~*?:\/  Mix"#],
                &[],
                &[]
            ))
            .as_deref()
            .unwrap_or_default(),
            "every Lucene special character is escaped and the words are kept",
        );
    }

    #[test]
    fn release_group_query_adds_the_tagged_release_group() {
        assert_eq!(
            Some(format!(
                "rgid:{RG_MBID} OR (releasegroup:(OK Computer) AND artistname:(Radiohead))^4 OR releasegroup:(OK Computer)"
            )),
            release_group_query(&named(
                &["Radiohead"],
                &["OK Computer"],
                &[mbid(RG_MBID)],
                &[]
            )),
            "the tagged release group is asked for beside the title search",
        );
    }

    #[test]
    fn release_group_query_folds_every_name_and_id_into_one_query() {
        assert_eq!(
            Some(format!(
                "rgid:({RG_MBID} OR {RG_MBID_B}) OR reid:{RELEASE_MBID} OR \
                 (releasegroup:(The Barbary Coast EP) AND artistname:(J. Phlip J.Phlip JPhlip))^4 \
                 OR releasegroup:(The Barbary Coast EP)"
            )),
            release_group_query(&named(
                &["J. Phlip", "j. phlip"],
                &["The Barbary Coast EP", "the barbary coast ep"],
                &[mbid(RG_MBID), mbid(RG_MBID_B)],
                &[mbid(RELEASE_MBID)],
            )),
            "the ids, the dotted initials joined and squeezed, and each word once",
        );
    }

    #[test]
    fn release_group_query_without_an_album_asks_for_the_ids_alone() {
        assert_eq!(
            (Some(format!("rgid:{RG_MBID}")), None),
            (
                release_group_query(&named(&["Radiohead"], &[], &[mbid(RG_MBID)], &[])),
                release_group_query(&named(&["Radiohead"], &[], &[], &[])),
            ),
            "with no album to search a unit asks for its ids, and with none nothing",
        );
    }

    fn named<'terms>(
        artists: &'terms [&'terms str],
        albums: &'terms [&'terms str],
        release_groups: &'terms [MbId],
        releases: &'terms [MbId],
    ) -> ReleaseGroupTerms<'terms> {
        ReleaseGroupTerms {
            albums,
            artists,
            release_groups,
            releases,
        }
    }
}
