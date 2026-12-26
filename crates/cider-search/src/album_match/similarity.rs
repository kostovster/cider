use cider_core::SlotTitle;

/// The similarity floor a title/filename pair must clear to count as a match.
/// 0.85 is the ecosystem-converged Jaro-Winkler threshold prior art settled on
/// for filename↔title matching; below it, wrong-edition false positives creep in.
pub(super) const JARO_THRESHOLD: f64 = 0.85;

const LEADING_ZERO: char = '0';

/// For each of `titles`, in their order, the index into `filenames` of the file
/// of its own it takes, `None` when a title takes none: by letters at
/// [`JARO_THRESHOLD`] or more with its leading number set aside (the name
/// holding the fewest words winning a tie), then as written, then by the
/// import's title agreement. A name giving a title with another number never
/// takes it. Independent of either slice's input order.
pub(super) fn matching_files<S>(titles: &[String], filenames: &[S]) -> Option<Vec<usize>>
where
    S: AsRef<str>,
{
    let mut wanted: Vec<Wanted> = titles
        .iter()
        .enumerate()
        .map(|(place, title)| Wanted::of(place, title))
        .collect();
    wanted.sort_by(|a, b| {
        a.cut
            .cmp(&b.cut)
            .then_with(|| a.written.cmp(&b.written))
            .then_with(|| a.raw.cmp(&b.raw))
    });
    let mut taking = Taking::of(filenames, titles.len());
    // Every title is read with its number set aside before any is read again,
    // so a folder whose titles all take a file that way takes the same files.
    let left: Vec<&Wanted> = wanted
        .iter()
        .filter(|title| !taking.by_letters(&title.cut, title))
        .collect();
    let left: Vec<&Wanted> = left
        .into_iter()
        .filter(|title| !taking.by_letters(&title.written, title))
        .collect();
    for title in left {
        taking.by_title_rule(title);
    }
    taking.taken.into_iter().collect()
}

struct Wanted {
    // Its place among the titles as given.
    place: usize,
    raw: String,
    // A leading number read as a track number and set aside.
    cut: String,
    written: String,
    slot: SlotTitle,
}

impl Wanted {
    fn of(place: usize, title: &str) -> Self {
        Self {
            place,
            raw: title.to_owned(),
            cut: cider_core::normalize_file_name(title),
            written: cider_core::normalize(title),
            slot: SlotTitle::new(title),
        }
    }
}

struct Name<'name> {
    raw: &'name str,
    folded: String,
    words: usize,
}

#[derive(Clone, Copy)]
struct Fit {
    idx: usize,
    score: f64,
}

struct Taking<'name> {
    names: Vec<Name<'name>>,
    // By folded name, then by the name as given, so a plain title's file is offered before a decorated one that scores alike.
    order: Vec<usize>,
    used: Vec<bool>,
    // The file each title took, by the title's place.
    taken: Vec<Option<usize>>,
}

impl<'name> Taking<'name> {
    fn of<S>(filenames: &'name [S], titles: usize) -> Self
    where
        S: AsRef<str>,
    {
        let names: Vec<Name<'name>> = filenames
            .iter()
            .map(|filename| {
                let folded = cider_core::normalize_file_name(filename.as_ref());
                Name {
                    raw: filename.as_ref(),
                    words: folded.split_whitespace().count(),
                    folded,
                }
            })
            .collect();
        let mut order: Vec<usize> = (0..names.len()).collect();
        order.sort_by(|a, b| {
            names[*a]
                .folded
                .cmp(&names[*b].folded)
                .then_with(|| names[*a].raw.cmp(names[*b].raw))
        });
        Self {
            used: vec![false; names.len()],
            names,
            order,
            taken: vec![None; titles],
        }
    }

    fn by_letters(&mut self, reading: &str, title: &Wanted) -> bool {
        let best = self
            .free_for(title)
            .map(|idx| Fit {
                idx,
                score: best_window_score(reading, &self.names[idx].folded),
            })
            .fold(None, |best, fit| Some(self.closer(best, fit)));
        best.filter(|fit| JARO_THRESHOLD <= fit.score)
            .map(|fit| self.take(title, fit.idx))
            .is_some()
    }

    // On a tie the name with fewer words besides the title takes it, so `Away From Home` never takes `Home` from `Home`.
    fn closer(&self, best: Option<Fit>, fit: Fit) -> Fit {
        match best {
            Some(held)
                if fit
                    .score
                    .total_cmp(&held.score)
                    .then_with(|| self.names[held.idx].words.cmp(&self.names[fit.idx].words))
                    .is_le() =>
            {
                held
            }
            _ => fit,
        }
    }

    fn by_title_rule(&mut self, title: &Wanted) {
        let agreed = self
            .free_for(title)
            .find(|idx| title.slot.named_by_file_name(self.names[*idx].raw));
        if let Some(idx) = agreed {
            self.take(title, idx);
        }
    }

    fn free_for<'taking>(
        &'taking self,
        title: &'taking Wanted,
    ) -> impl Iterator<Item = usize> + use<'taking, 'name> {
        self.order.iter().copied().filter(|idx| {
            !self.used[*idx] && !names_another_number(&title.written, &self.names[*idx].folded)
        })
    }

    fn take(&mut self, title: &Wanted, idx: usize) {
        self.used[idx] = true;
        self.taken[title.place] = Some(idx);
    }
}

// The name holds the title's words with another number in a number's place, and nowhere holds them with its numbers. A number missing from the name is no other number: the windows are the title's width, so `99 Problems.mp3`, cut to `problems`, has none.
fn names_another_number(written_title: &str, folded_name: &str) -> bool {
    let title: Vec<&str> = written_title.split_whitespace().collect();
    let name: Vec<&str> = folded_name.split_whitespace().collect();
    let windows = || name.windows(title.len());
    title.iter().any(|word| is_number(word))
        && !windows().any(|window| same_words(&title, window, same_word))
        && windows().any(|window| same_words(&title, window, same_or_numbers))
}

fn same_words(title: &[&str], window: &[&str], same: fn(&str, &str) -> bool) -> bool {
    title.iter().zip(window).all(|(a, b)| same(a, b))
}

// Numbers compare as text with their leading zeros set aside, so no number is too long to read.
fn same_word(a: &str, b: &str) -> bool {
    a == b
        || (is_number(a)
            && is_number(b)
            && a.trim_start_matches(LEADING_ZERO) == b.trim_start_matches(LEADING_ZERO))
}

fn same_or_numbers(a: &str, b: &str) -> bool {
    same_word(a, b) || (is_number(a) && is_number(b))
}

fn is_number(word: &str) -> bool {
    !word.is_empty() && word.bytes().all(|byte| byte.is_ascii_digit())
}

// An empty normalised title or filename is never a match — two empties score jaro_winkler 1.0, the exact wrong-edition false positive the gate exists to prevent.
fn best_window_score(title: &str, filename: &str) -> f64 {
    if title.is_empty() || filename.is_empty() {
        return 0.0;
    }
    let title_tokens: Vec<&str> = title.split(' ').filter(|t| !t.is_empty()).collect();
    let file_tokens: Vec<&str> = filename.split(' ').filter(|t| !t.is_empty()).collect();
    if title_tokens.is_empty() || file_tokens.is_empty() {
        return 0.0;
    }
    let width = title_tokens.len();
    if width > file_tokens.len() {
        return cider_core::jaro_winkler(title, filename);
    }
    let mut best = 0.0_f64;
    for window in file_tokens.windows(width) {
        let score = cider_core::jaro_winkler(title, &window.join(" "));
        if score > best {
            best = score;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::matching_files;

    fn owned(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn every_title_matches_a_distinct_file_of_a_full_bag() {
        assert!(
            matching_files(
                &owned(&["First Song", "Second Song"]),
                &owned(&["02 Second Song.flac", "01 First Song.flac"]),
            )
            .is_some()
        );
    }

    #[test]
    fn a_single_unmatched_title_rejects_the_whole_bag() {
        assert!(
            matching_files(
                &owned(&["Hello World", "Goodbye Blue Sky"]),
                &owned(&["01 Hello World.flac", "02 Totally Unrelated Name.flac"]),
            )
            .is_none()
        );
    }

    #[test]
    fn numeric_title_matches_its_real_file() {
        assert!(matching_files(&owned(&["1979"]), &owned(&["05 - 1979.flac"])).is_some());
    }

    #[test]
    fn numeric_title_does_not_match_a_track_number_junk_file() {
        assert!(matching_files(&owned(&["1979"]), &owned(&["12.flac"])).is_none());
    }

    #[test]
    fn a_title_leading_with_a_number_matches_its_file_with_or_without_a_track_number() {
        for filenames in [
            ["21 Guns.mp3", "99 Problems.mp3"],
            ["01 - 21 Guns.mp3", "02 - 99 Problems.mp3"],
        ] {
            assert!(
                matching_files(&owned(&["21 Guns", "99 Problems"]), &owned(&filenames)).is_some(),
                "the numbered titles match {filenames:?}",
            );
        }
    }

    #[test]
    fn an_oversized_filename_is_bounded_and_never_spuriously_matches() {
        // A multi-KB name must be length-capped so the
        // O(n*m) jaro_winkler cannot pin a core, and must not match a real title.
        let huge = format!("{}.flac", "a".repeat(20_000));
        assert!(matching_files(&owned(&["Real Title"]), &owned(&[&huge])).is_none());
    }

    #[test]
    fn matches_artist_album_track_title_prefix_layout() {
        // An `Artist - Album - NN - Title.mp3`
        // folder must match on the title alone — the artist/album text prefix
        // used to drag the whole-string score below threshold and reject the
        // whole 15-file folder.
        assert!(
            matching_files(
                &owned(&["Sunrise", "Moonlit Drive"]),
                &owned(&[
                    "Brock Berrigan - Simple Pleasures - 01 - Sunrise.mp3",
                    "Brock Berrigan - Simple Pleasures - 02 - Moonlit Drive.mp3",
                ]),
            )
            .is_some()
        );
    }

    #[test]
    fn matches_artist_track_title_prefix_layout() {
        // The `Artist - NN - Title` layout (no album segment) must also
        // match on the title tail.
        assert!(
            matching_files(
                &owned(&["Sunrise", "Moonlit Drive"]),
                &owned(&[
                    "Brock Berrigan - 01 - Sunrise.mp3",
                    "Brock Berrigan - 02 - Moonlit Drive.mp3",
                ]),
            )
            .is_some()
        );
    }

    #[test]
    fn prefix_layout_still_rejects_a_wrong_title_whole() {
        // Must not weaken the atomicity gate: a folder missing one expected
        // title is still rejected whole, prefix layout notwithstanding.
        assert!(
            matching_files(
                &owned(&["Sunrise", "Moonlit Drive"]),
                &owned(&[
                    "Brock Berrigan - Simple Pleasures - 01 - Sunrise.mp3",
                    "Brock Berrigan - Simple Pleasures - 02 - Totally Unrelated.mp3",
                ]),
            )
            .is_none()
        );
    }

    #[test]
    fn a_title_with_an_apostrophe_matches_its_scene_file_name() {
        // A scene rip writes `dont` for `Don't`; spacing the apostrophe made the
        // title five words against the file's `dont stop me now`, and no window
        // scored past the threshold.
        assert!(
            matching_files(
                &owned(&["Don't Stop Me Now", "Dreamer's Ball"]),
                &owned(&[
                    "12-queen-dont_stop_me_now.flac",
                    "09-queen-dreamers_ball.flac",
                ]),
            )
            .is_some(),
            "the apostrophe titles match their scene file names",
        );
    }

    #[test]
    fn each_filename_is_used_at_most_once() {
        // Two identical titles must consume two distinct filenames; with only
        // one matching filename the second title fails.
        assert!(
            matching_files(
                &owned(&["Song", "Song"]),
                &owned(&["01 Song.flac", "02 Totally Different.flac"]),
            )
            .is_none()
        );
    }

    #[test]
    fn a_title_takes_the_file_that_is_it_over_an_extra_that_holds_it() {
        let files = owned(&["Away From Home.flac", "Home.flac", "Sunrise.flac"]);
        let mut taken = matching_files(&owned(&["Home", "Sunrise"]), &files).unwrap();
        taken.sort_unstable();
        assert_eq!(
            vec![1, 2],
            taken,
            "both files hold Home whole; the one with nothing else in its name takes it",
        );
    }

    #[test]
    fn each_title_is_answered_with_the_file_it_took_whatever_reading_gave_it() {
        assert_eq!(
            Some(vec![3, 2, 0, 1]),
            matching_files(
                &owned(&["Sunrise", "4U", "N\u{e6}rmest", "Home"]),
                &owned(&[
                    "01 - Naermest.flac",
                    "02 - Home.flac",
                    "12 - 4U.flac",
                    "04 - Sunrise.flac",
                ]),
            ),
            "the titles' own order, though `4U` and `N\u{e6}rmest` took theirs after the others",
        );
    }

    #[test]
    fn a_title_opening_with_a_number_takes_its_file_behind_a_track_number() {
        assert!(
            matching_files(
                &owned(&["Secretly", "4U", "555Hz"]),
                &owned(&["02 - Secretly.flac", "12 - 4U.flac", "02 - 555Hz.flac"]),
            )
            .is_some(),
            "`4U` and `555Hz` read as written take the files that keep their numbers",
        );
    }

    #[test]
    fn a_file_naming_the_title_with_another_number_takes_no_title() {
        let volume_8 = owned(&["The EXP Tapes 86\u{2013}97: Volume 8"]);
        assert_eq!(
            [None, None, None],
            [
                matching_files(
                    &volume_8,
                    &owned(&["01 - The EXP Tapes 86\u{2013}97 Volume 7.mp3"])
                ),
                matching_files(
                    &volume_8,
                    &owned(&[
                        "The EXP Tapes 86\u{2013}97 Volume 7-001-Nightmares on Wax-The EXP Tapes \
                         86\u{2013}97 Volume 7.mp3"
                    ]),
                ),
                matching_files(&owned(&["1999"]), &owned(&["05 - 1998.flac"])),
            ],
            "a name that is the title but for one of its numbers is another record",
        );
    }

    #[test]
    fn a_number_only_missing_from_a_name_is_no_other_number() {
        assert_eq!(
            [true, true],
            [
                matching_files(
                    &owned(&["21 Guns", "99 Problems"]),
                    &owned(&["21 Guns.mp3", "99 Problems.mp3"]),
                )
                .is_some(),
                matching_files(&owned(&["Vol. 3"]), &owned(&["03 - Vol. 03.flac"])).is_some(),
            ],
            "a number read as a track number is missing, not another; `03` is `3`",
        );
    }

    #[test]
    fn a_title_left_without_a_file_takes_one_the_title_rule_agrees_with() {
        assert_eq!(
            [true, true],
            [
                matching_files(
                    &owned(&["N\u{e6}rmest", "Sale"]),
                    &owned(&["01 - Naermest.flac", "02 - Sale.flac"]),
                )
                .is_some(),
                matching_files(
                    &owned(&["Intro", "Outro (Let Them Eat Steak)"]),
                    &owned(&["01 - Intro.flac", "15 - Outro.flac"]),
                )
                .is_some(),
            ],
            "the import's title agreement reads `ae` for `\u{e6}` and sets a subtitle aside",
        );
    }

    #[test]
    fn the_left_over_passes_take_only_files_no_title_took_by_its_letters() {
        assert_eq!(
            None,
            matching_files(&owned(&["Home", "H\u{f3}me"]), &owned(&["Home.flac"])),
            "the file `Home` took by its letters is never taken again by another title",
        );
    }
}
