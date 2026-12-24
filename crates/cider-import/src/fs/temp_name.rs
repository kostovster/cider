//! The names of staged files: how one is made and told from every other name.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// The most bytes staging adds to a library file name.
pub const STAGING_SUFFIX_MAX_BYTES: usize =
    TMP_MARKER.len() + PID_MAX_DIGITS + TMP_SEPARATOR.len() + TMP_RAND_HEX_DIGITS;

const TMP_MARKER: &str = ".tmp.";

// The digits of the largest `u32`, the widest pid a staging suffix carries.
const PID_MAX_DIGITS: usize = 10;

const TMP_SEPARATOR: &str = ".";

const TMP_RAND_HEX_DIGITS: usize = 16;

// Mixed into temp suffixes so two staged files created in the same nanosecond by the same process still differ.
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Build the temporary staging path for a final destination: the same path with
/// a `.tmp.<pid>.<rand>` suffix appended to the file name.
#[must_use]
pub(super) fn temp_path_for(dst_final: &Path) -> PathBuf {
    let mut name = dst_final
        .file_name()
        .map(std::ffi::OsString::from)
        .unwrap_or_default();
    name.push(format!("{TMP_MARKER}{}", unique_suffix()));
    dst_final.with_file_name(name)
}

/// `<pid>.<16 hex digits>`; the process id, a counter and the clock keep two
/// apart, in one process and across a restart.
pub(super) fn unique_suffix() -> String {
    let pid = std::process::id();
    let counter = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::from(d.subsec_nanos()));
    let rand = counter
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(nanos);
    format!("{pid}{TMP_SEPARATOR}{rand:0TMP_RAND_HEX_DIGITS$x}")
}

// A real library file like `Film.2024.tmp.1080p.mkv` merely *contains* `.tmp.` and must never be deleted — and release-derived committed names can contain `.tmp.`, so a substring match would delete cider's own imports.
pub(super) fn is_mint_temp_name(name: &str) -> bool {
    let Some((rest, hex)) = name.rsplit_once('.') else {
        return false;
    };
    let hex_ok = hex.len() == 16
        && hex
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    if !hex_ok {
        return false;
    }
    let Some((original, pid)) = rest.rsplit_once('.') else {
        return false;
    };
    if pid.is_empty() || !pid.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    // The mint is a suffix appended to a non-empty original file name, so the
    // part before the pid must itself end in `.tmp` with a real name before it
    // (`.tmp` is [`TMP_MARKER`] without its trailing separator dot).
    original
        .strip_suffix(".tmp")
        .is_some_and(|stem| !stem.is_empty())
}

#[cfg(test)]
mod test;
