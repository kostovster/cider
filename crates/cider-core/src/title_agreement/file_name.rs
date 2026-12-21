use std::borrow::Cow;

use super::{FileTitle, QUALIFIER_DASHES, SlotTitle};

// A name is peer- or tracker-authored and may hold any number of dashes, so the work one name costs is bounded here.
const MAX_TITLE_CANDIDATES: usize = 16;

const EXTENSION_SEPARATOR: char = '.';

const WORD_SEPARATOR: char = ' ';

// A name with no space writes its spaces as `_` (`no_pressure_(original_mix)`).
const SCENE_WORD_SEPARATOR: char = '_';

const SCENE_SEGMENT_SEPARATOR: char = '-';

// A scene name ends `-title-group`, so its title is one of its last two segments.
const SCENE_TITLE_SEGMENTS: usize = 2;

const DISC_TRACK_SEPARATORS: [char; 2] = ['-', '.'];

const NUMBER_SEPARATORS: [char; 5] = [' ', '.', '-', ')', '_'];

impl SlotTitle {
    /// Whether a title the file name `file_name` gives, its extension set
    /// aside, agrees with this title once decorations that name no version
    /// are set aside. At most 16 titles are read from one name.
    #[must_use]
    pub fn named_by_file_name(&self, file_name: &str) -> bool {
        let stem = file_name
            .rsplit_once(EXTENSION_SEPARATOR)
            .map_or(file_name, |(stem, _)| stem);
        let scene = !stem.contains(WORD_SEPARATOR);
        let text = if scene {
            Cow::Owned(respaced(stem))
        } else {
            Cow::Borrowed(stem)
        };
        title_candidates(&text, scene)
            .filter_map(|candidate| FileTitle::new(candidate, None))
            .any(|title| title.decorations_to_agree(self).is_some())
    }
}

fn respaced(scene_stem: &str) -> String {
    scene_stem
        .chars()
        .map(|ch| match ch {
            SCENE_WORD_SEPARATOR => WORD_SEPARATOR,
            _ => ch,
        })
        .collect()
}

// Within each dash kind (` - `, then en dash, then em dash) the text after its last dash comes first, so the cap keeps the title a name ends with after its own kind of dash.
fn title_candidates(text: &str, scene: bool) -> impl Iterator<Item = &str> + use<'_> {
    let scene_segments = (scene && !QUALIFIER_DASHES.iter().any(|dash| text.contains(dash)))
        .then(|| {
            text.rsplit(SCENE_SEGMENT_SEPARATOR)
                .map(str::trim)
                .filter(|segment| !segment.is_empty())
                .take(SCENE_TITLE_SEGMENTS)
        })
        .into_iter()
        .flatten();
    let dashed = QUALIFIER_DASHES.iter().flat_map(move |dash| {
        text.rmatch_indices(dash)
            .map(move |(at, _)| &text[at + dash.len()..])
    });
    std::iter::once(text)
        .chain(scene_segments)
        .chain(dashed)
        .flat_map(|segment| std::iter::once(segment).chain(without_track_number(segment)))
        .take(MAX_TITLE_CANDIDATES)
}

// Adapted from cider-import's `parse::name_title`, which reads the title after the leading number naming a known slot; this one sets aside any leading number, a disc and track pair (`1-08`) counting as one, and keeps a number running into letters (`7Seconds`) or holding the whole text (`1979`).
fn without_track_number(text: &str) -> Option<&str> {
    let text = text.trim_start();
    let after_digits = text.trim_start_matches(|ch: char| ch.is_ascii_digit());
    Some(after_digits)
        .filter(|rest| rest.len() < text.len())
        .map(|rest| {
            rest.strip_prefix(DISC_TRACK_SEPARATORS)
                .filter(|pair| pair.starts_with(|ch: char| ch.is_ascii_digit()))
                .map_or(rest, |pair| {
                    pair.trim_start_matches(|ch: char| ch.is_ascii_digit())
                })
        })
        .and_then(|after_number| {
            let title = after_number.trim_start_matches(NUMBER_SEPARATORS);
            (title.len() < after_number.len() && !title.is_empty()).then_some(title)
        })
}

#[cfg(test)]
mod tests {
    use super::{MAX_TITLE_CANDIDATES, SlotTitle, title_candidates};

    #[test]
    fn a_name_of_many_spaced_dashes_reads_a_bounded_number_of_titles() {
        let name = format!("{}x", "x - ".repeat(2_000));
        let read = title_candidates(&name, false).count();
        assert!(
            read <= MAX_TITLE_CANDIDATES,
            "{read} titles read from one name"
        );
    }

    #[test]
    fn a_scene_file_name_names_its_remix_track() {
        assert!(
            SlotTitle::new("Hold Us Down (Faze Action Reggae remix)")
                .named_by_file_name("10-r_and_c--hold_us_down_(faze_action_reggae_remix)-sb.mp3"),
            "the scene name's title segment is the track's title",
        );
    }
}
