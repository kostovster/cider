//! Remote (container) → local (host) download-path translation.
//!
//! [`PathMappings`] is the per-client translation Radarr/Sonarr call a
//! "remote path mapping": a list of `remote` (container) → `local` (host)
//! prefix pairs.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// One remote → local prefix translation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathMapping {
    /// The path prefix the download client reports (container view).
    pub remote: String,
    /// The path prefix cider reads from on the host.
    pub local: String,
}

impl PathMapping {
    #[must_use]
    pub const fn new(remote: String, local: String) -> Self {
        Self { remote, local }
    }
}

/// An ordered set of [`PathMapping`] entries applied to a client's reported
/// paths.
///
/// An empty set — the default for a single-host install — is a pure no-op:
/// every path passes through unchanged.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathMappings(Vec<PathMapping>);

impl PathMappings {
    #[must_use]
    pub const fn new(mappings: Vec<PathMapping>) -> Self {
        Self(mappings)
    }

    /// Build from `(remote, local)` prefix pairs.
    pub fn from_pairs<I>(pairs: I) -> Self
    where
        I: IntoIterator<Item = (String, String)>,
    {
        Self(
            pairs
                .into_iter()
                .map(|(remote, local)| PathMapping::new(remote, local))
                .collect(),
        )
    }

    /// Translate a client-reported `path` into its host equivalent.
    ///
    /// Matching follows Radarr/Sonarr's remote-path-mapping semantics: among
    /// every configured `remote` prefix that `path` starts with (component-wise),
    /// the longest-matching one wins, and its `remote` segment is replaced with
    /// the paired `local` prefix. When no configured `remote` prefix matches —
    /// including the empty-mapping default — the same `path` is returned
    /// unchanged, with no allocation.
    #[must_use]
    pub fn translate<'path>(&self, path: &'path Path) -> Cow<'path, Path> {
        self.translate_within(path)
            .map_or(Cow::Borrowed(path), |mapped| Cow::Owned(mapped.path))
    }

    #[must_use]
    pub(crate) fn translate_within(&self, path: &Path) -> Option<MappedPath<'_>> {
        // `strip_prefix` succeeds exactly when the component-wise prefix matches,
        // so one call does both the match test and the remainder split — the
        // longest matching `remote` wins.
        self.0
            .iter()
            .filter_map(|mapping| {
                path.strip_prefix(&mapping.remote)
                    .ok()
                    .map(|rest| (mapping, rest))
            })
            .max_by_key(|(mapping, _rest)| mapping.remote.len())
            .map(|(mapping, rest)| {
                let local = Path::new(&mapping.local);
                MappedPath {
                    path: local.join(rest),
                    local_root: local,
                }
            })
    }
}

/// A client-reported path translated by one mapping.
#[derive(Debug)]
pub struct MappedPath<'mappings> {
    /// The host path.
    pub path: PathBuf,
    /// The local side of the mapping that translated it.
    pub local_root: &'mappings Path,
}

#[cfg(test)]
mod test {
    use std::borrow::Cow;
    use std::path::Path;

    use super::{PathMapping, PathMappings};

    fn mappings(pairs: &[(&str, &str)]) -> PathMappings {
        PathMappings::new(
            pairs
                .iter()
                .map(|(remote, local)| PathMapping::new((*remote).to_owned(), (*local).to_owned()))
                .collect(),
        )
    }

    #[test]
    fn empty_mapping_passes_paths_through_unchanged() {
        let empty = PathMappings::default();
        let input = Path::new("/downloads/Movie (2020)/movie.mkv");
        let out = empty.translate(input);
        // The no-op path borrows the input rather than allocating a new buffer.
        assert!(matches!(out, Cow::Borrowed(_)));
        assert_eq!(Path::new("/downloads/Movie (2020)/movie.mkv"), out.as_ref());
    }

    #[test]
    fn matching_prefix_is_rebased_onto_local() {
        let map = mappings(&[("/downloads", "/mnt/host/downloads")]);
        assert_eq!(
            Path::new("/mnt/host/downloads/Movie (2020)/movie.mkv"),
            map.translate(Path::new("/downloads/Movie (2020)/movie.mkv"))
                .as_ref(),
        );
    }

    #[test]
    fn non_matching_prefix_passes_through_unchanged() {
        let map = mappings(&[("/downloads", "/mnt/host/downloads")]);
        assert_eq!(
            Path::new("/media/other/file.mkv"),
            map.translate(Path::new("/media/other/file.mkv")).as_ref(),
        );
    }

    #[test]
    fn longest_matching_prefix_wins() {
        // Two overlapping remotes; the more specific one must win regardless of
        // declaration order.
        let map = mappings(&[("/downloads", "/mnt/a"), ("/downloads/tv", "/mnt/tv")]);
        assert_eq!(
            Path::new("/mnt/tv/Show/ep.mkv"),
            map.translate(Path::new("/downloads/tv/Show/ep.mkv"))
                .as_ref(),
        );
        // A path under the broader remote still rebases onto the broader local.
        assert_eq!(
            Path::new("/mnt/a/movies/m.mkv"),
            map.translate(Path::new("/downloads/movies/m.mkv")).as_ref(),
        );
    }

    #[test]
    fn prefix_match_respects_component_boundaries() {
        // `/downloads` must not match `/downloads-old` — `Path::starts_with`
        // is component-wise, so the unrelated sibling directory passes through.
        let map = mappings(&[("/downloads", "/mnt/host/downloads")]);
        assert_eq!(
            Path::new("/downloads-old/x.mkv"),
            map.translate(Path::new("/downloads-old/x.mkv")).as_ref(),
        );
    }
}
