const VIDEO_EXTENSIONS: &[&str] = &["mkv", "mp4", "avi", "m4v", "mov", "wmv", "ts", "m2ts"];

/// Whether `extension`, without its dot and in any letter case, names a video
/// file cider imports.
#[must_use]
pub fn is_video_extension(extension: &str) -> bool {
    VIDEO_EXTENSIONS
        .iter()
        .any(|video| video.eq_ignore_ascii_case(extension))
}

#[cfg(test)]
mod test {
    use super::is_video_extension;

    #[test]
    fn the_eight_video_extensions_read_in_any_case() {
        for extension in ["mkv", "MP4", "Avi", "m4v", "MOV", "wmv", "ts", "M2TS"] {
            assert!(is_video_extension(extension), "{extension} is a video file");
        }
        for extension in ["", "nfo", "srt", "flac", "iso", "mkv2", ".mkv", "rar"] {
            assert!(
                !is_video_extension(extension),
                "{extension} is no video file"
            );
        }
    }
}
