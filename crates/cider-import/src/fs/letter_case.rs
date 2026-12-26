//! Whether a folder's disk tells upper from lower case.

use std::collections::BTreeSet;
use std::path::Path;

use super::{self as fs, FileOpError};

/// Whether `folder` tells names apart that differ in case alone, found out
/// without writing: by one of its entries whose name in the other case is not
/// listed. A folder with no such entry counts as telling them apart.
///
/// # Errors
/// [`FileOpError::PermissionDenied`] or [`FileOpError::Io`] when the folder
/// cannot be read, [`FileOpError::Task`] when the blocking task did not
/// complete.
pub async fn tells_case_apart(folder: &Path) -> Result<bool, FileOpError> {
    let target = folder.to_path_buf();
    fs::blocking(folder, move || {
        let unread = |err| FileOpError::from_io(&target, err);
        let mut names = BTreeSet::new();
        for entry in std::fs::read_dir(&target).map_err(unread)? {
            names.insert(
                entry
                    .map_err(unread)?
                    .file_name()
                    .to_string_lossy()
                    .into_owned(),
            );
        }
        Ok(told_apart(&names, |name, other| {
            fs::is_same_file_blocking(&target.join(name), &target.join(other))
        }))
    })
    .await
}

fn told_apart<F>(names: &BTreeSet<String>, one_file: F) -> bool
where
    F: FnOnce(&str, &str) -> bool,
{
    names
        .iter()
        .map(|name| (name, in_the_other_case(name)))
        .find(|(name, other)| *name != other && !names.contains(other))
        .is_none_or(|(name, other)| !one_file(name, &other))
}

fn in_the_other_case(name: &str) -> String {
    name.chars()
        .map(|letter| {
            if letter.is_ascii_lowercase() {
                letter.to_ascii_uppercase()
            } else {
                letter.to_ascii_lowercase()
            }
        })
        .collect()
}

#[cfg(test)]
mod test {
    use std::collections::BTreeSet;

    use tempfile::TempDir;

    use super::{tells_case_apart, told_apart};

    fn names(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|&name| name.to_owned()).collect()
    }

    #[test]
    fn a_disk_answering_the_other_case_with_the_same_file_does_not_tell_them_apart() {
        let blind = |name: &str, other: &str| name.eq_ignore_ascii_case(other);

        assert_eq!(
            (false, true, true),
            (
                told_apart(&names(&["1984", "Caribou"]), blind),
                told_apart(&names(&["1984", "Caribou"]), |_, _| false),
                told_apart(&names(&["1984", "2046"]), blind),
            ),
            "a listing with no letter in it settles nothing and counts as telling them apart",
        );
    }

    #[test]
    fn a_name_listed_in_both_cases_is_no_evidence() {
        let linked = |_: &str, _: &str| true;

        assert!(
            told_apart(&names(&["caribou", "CARIBOU"]), linked),
            "two names of one file, both listed, are two names",
        );
    }

    #[tokio::test]
    async fn this_disk_tells_them_apart_and_a_folder_that_is_gone_is_an_error() {
        let folder = TempDir::new().expect("folder");
        std::fs::create_dir(folder.path().join("Caribou")).expect("mkdir");

        assert!(tells_case_apart(folder.path()).await.expect("reads"));
        assert!(
            tells_case_apart(&folder.path().join("gone")).await.is_err(),
            "a folder that does not read says nothing",
        );
    }
}
