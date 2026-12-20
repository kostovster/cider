const TAGS: &[&str] = &[
    "x264", "H264", "AVC", "x265", "H265", "HEVC", "AV1", "VP9", "XviD", "DivX", "VC1", "VC-1",
    "MPEG2", "MPEG-2",
];

pub fn is_tag(token: &str) -> bool {
    TAGS.iter().any(|tag| token.eq_ignore_ascii_case(tag))
}

#[cfg(test)]
mod test {
    use super::is_tag;

    #[test]
    fn matches_x264_h264_avc() {
        assert!(is_tag("x264"), "x264 is a video-codec tag");
        assert!(is_tag("H264"), "H264 is a video-codec tag");
        assert!(is_tag("AVC"), "AVC is a video-codec tag");
    }

    #[test]
    fn matches_x265_h265_hevc() {
        assert!(is_tag("x265"), "x265 is a video-codec tag");
        assert!(is_tag("H265"), "H265 is a video-codec tag");
        assert!(is_tag("HEVC"), "HEVC is a video-codec tag");
    }

    #[test]
    fn matches_av1_vp9_xvid_divx() {
        assert!(is_tag("AV1"), "AV1 is a video-codec tag");
        assert!(is_tag("VP9"), "VP9 is a video-codec tag");
        assert!(is_tag("XviD"), "XviD is a video-codec tag");
        assert!(is_tag("DivX"), "DivX is a video-codec tag");
    }

    #[test]
    fn matches_vc1_and_mpeg2() {
        assert!(is_tag("VC-1"), "VC-1 is a video-codec tag");
        assert!(is_tag("VC1"), "VC1 is a video-codec tag");
        assert!(is_tag("MPEG2"), "MPEG2 is a video-codec tag");
        assert!(is_tag("MPEG-2"), "MPEG-2 is a video-codec tag");
    }

    #[test]
    fn a_lone_h_or_mpeg_is_no_tag() {
        assert!(!is_tag("H"), "H is not a video-codec tag");
        assert!(!is_tag("MPEG"), "MPEG is not a video-codec tag");
    }

    #[test]
    fn case_insensitive() {
        assert!(is_tag("X264"), "X264 is a video-codec tag");
        assert!(is_tag("hevc"), "hevc is a video-codec tag");
    }

    #[test]
    fn a_title_word_is_no_tag() {
        assert!(!is_tag("title"), "title is not a video-codec tag");
    }
}
