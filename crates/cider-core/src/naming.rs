//! Shared naming helpers for the TV scope.
//!
//! The `S{NN}E{MM}` season/episode tag is the one string the file-naming
//! layer, the error/log tags, and the CloudEvents `subject` must all
//! render identically — a divergence between any two would mean a file named
//! one way and an event keyed another.

/// The Sonarr-standard `S{NN}E{MM}` tag for a file's episodes.
///
/// A single `S{NN}E{MM}` for one episode, with a `-E{MM}` segment appended per
/// additional episode a multi-episode file backs (the `SxxEyy-Eyy`
/// convention). Both the season and each episode number are zero-padded to two
/// digits.
///
/// An empty `episodes` slice degrades to a bare `S{NN}` (a season-level tag).
#[must_use]
pub fn format_season_episode_tag(season: u16, episodes: &[u16]) -> String {
    if episodes.is_empty() {
        return format!("S{season:02}");
    }
    let parts: Vec<String> = episodes
        .iter()
        .map(|episode| format!("E{episode:02}"))
        .collect();
    format!("S{season:02}{}", parts.join("-"))
}

#[cfg(test)]
mod test {
    use super::format_season_episode_tag;

    #[test]
    fn single_episode_is_sxxeyy() {
        assert_eq!("S03E07", format_season_episode_tag(3, &[7]));
        assert_eq!("S00E01", format_season_episode_tag(0, &[1]));
        assert_eq!("S10E12", format_season_episode_tag(10, &[12]));
    }

    #[test]
    fn multi_episode_appends_each_episode() {
        assert_eq!("S03E07-E08", format_season_episode_tag(3, &[7, 8]));
        assert_eq!("S03E07-E08-E09", format_season_episode_tag(3, &[7, 8, 9]));
    }

    #[test]
    fn empty_episode_slice_degrades_to_a_bare_season_tag() {
        assert_eq!("S05", format_season_episode_tag(5, &[]));
    }
}
