//! Acquisition-source extractor.
//!
//! Recognises the standard scene-naming source tags. `BluRay Remux` is
//! detected as two adjacent tokens (`BluRay` followed by `Remux` or
//! `REMUX`) — common scene form is `BDRemux`, also handled.

use cider_core::Source;

const T_WEB_DL: &str = "WEB-DL";
const T_WEBDL: &str = "WEBDL";
const T_WEBRIP: &str = "WEBRip";
const T_WEB: &str = "WEB";
const T_BLURAY: &str = "BluRay";
const T_BD: &str = "BD";
const T_BDREMUX: &str = "BDRemux";
const T_BLU_RAY: &str = "Blu-Ray";
const T_REMUX: &str = "REMUX";
const T_BRRIP: &str = "BRRip";
const T_BDRIP: &str = "BDRip";
const T_HDTV: &str = "HDTV";
const T_PDTV: &str = "PDTV";
const T_SDTV: &str = "SDTV";
const T_DVDRIP: &str = "DVDRip";
const T_DVDSCR: &str = "DVDScr";
const T_DVD: &str = "DVD";
const T_CAM: &str = "CAM";
const T_TS: &str = "TS";
const T_TELESYNC: &str = "TELESYNC";
const T_TC: &str = "TC";
const T_TELECINE: &str = "TELECINE";
const T_WP: &str = "WP";
const T_WORKPRINT: &str = "WORKPRINT";

/// Walk tokens and return the first source match; the first hit is returned and
/// scanning stops — release names carry exactly one source tag in
/// practice.
#[must_use]
pub fn extract(tokens: &[String]) -> Option<Source> {
    let mut idx: usize = 0;
    while idx < tokens.len() {
        let current = tokens[idx].as_str();
        let next = tokens.get(idx + 1).map(String::as_str);
        if let Some(src) = match_at(current, next) {
            return Some(src);
        }
        idx += 1;
    }
    None
}

pub fn match_at(token: &str, next: Option<&str>) -> Option<Source> {
    let token = crate::normalise::trim_bracket_edges(token);
    let next = next.map(crate::normalise::trim_bracket_edges);
    if eq_ci(token, T_BDREMUX) || (is_bluray(token) && next.is_some_and(is_remux)) {
        Some(Source::BluRayRemux)
    } else if eq_ci(token, T_WEB_DL) || eq_ci(token, T_WEBDL) {
        Some(Source::WebDl)
    } else if eq_ci(token, T_WEBRIP) {
        Some(Source::WebRip)
    } else if eq_ci(token, T_WEB) {
        // Bare WEB (no DL/Rip suffix). Treat as WebDl — scene convention
        // for streaming pulls without an explicit form, matches Sonarr.
        Some(Source::WebDl)
    } else if is_bluray(token) {
        Some(Source::BluRay)
    } else if eq_ci(token, T_BRRIP) {
        Some(Source::BrRip)
    } else if eq_ci(token, T_BDRIP) {
        Some(Source::BdRip)
    } else if eq_ci(token, T_HDTV) {
        Some(Source::Hdtv)
    } else if eq_ci(token, T_PDTV) {
        Some(Source::Pdtv)
    } else if eq_ci(token, T_SDTV) {
        Some(Source::Sdtv)
    } else if eq_ci(token, T_DVDRIP) {
        Some(Source::DvdRip)
    } else if eq_ci(token, T_DVDSCR) {
        Some(Source::DvdScr)
    } else if eq_ci(token, T_DVD) {
        Some(Source::Dvd)
    } else if eq_ci(token, T_CAM) {
        Some(Source::Cam)
    } else if eq_ci(token, T_TS) || eq_ci(token, T_TELESYNC) {
        Some(Source::Telesync)
    } else if eq_ci(token, T_TC) || eq_ci(token, T_TELECINE) {
        Some(Source::Telecine)
    } else if eq_ci(token, T_WP) || eq_ci(token, T_WORKPRINT) {
        Some(Source::Workprint)
    } else if eq_ci(token, T_BD) {
        // Bare BD (without Remux/Rip). Treat as BluRay.
        Some(Source::BluRay)
    } else {
        None
    }
}

fn is_bluray(t: &str) -> bool {
    eq_ci(t, T_BLURAY) || eq_ci(t, T_BLU_RAY)
}

fn is_remux(t: &str) -> bool {
    eq_ci(t, T_REMUX)
}

fn eq_ci(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

#[cfg(test)]
mod test {
    use super::extract;
    use cider_core::Source;

    fn toks(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn matches_web_dl() {
        assert_eq!(
            Some(Source::WebDl),
            extract(&toks(&["foo", "WEB-DL", "bar"]))
        );
        assert_eq!(Some(Source::WebDl), extract(&toks(&["WEBDL"])));
        assert_eq!(Some(Source::WebDl), extract(&toks(&["WEB"])));
    }

    #[test]
    fn matches_webrip() {
        assert_eq!(Some(Source::WebRip), extract(&toks(&["WEBRip"])));
    }

    #[test]
    fn bluray_remux_two_token_wins_over_bluray() {
        assert_eq!(
            Some(Source::BluRayRemux),
            extract(&toks(&["BluRay", "REMUX"]))
        );
    }

    #[test]
    fn bdremux_single_token() {
        assert_eq!(Some(Source::BluRayRemux), extract(&toks(&["BDRemux"])));
    }

    #[test]
    fn matches_bluray_single_token() {
        assert_eq!(Some(Source::BluRay), extract(&toks(&["BluRay"])));
        assert_eq!(Some(Source::BluRay), extract(&toks(&["Blu-Ray"])));
        assert_eq!(Some(Source::BluRay), extract(&toks(&["BD"])));
    }

    #[test]
    fn matches_hdtv_pdtv_sdtv() {
        assert_eq!(Some(Source::Hdtv), extract(&toks(&["HDTV"])));
        assert_eq!(Some(Source::Pdtv), extract(&toks(&["PDTV"])));
        assert_eq!(Some(Source::Sdtv), extract(&toks(&["SDTV"])));
    }

    #[test]
    fn matches_dvd_variants() {
        assert_eq!(Some(Source::DvdRip), extract(&toks(&["DVDRip"])));
        assert_eq!(Some(Source::DvdScr), extract(&toks(&["DVDScr"])));
        assert_eq!(Some(Source::Dvd), extract(&toks(&["DVD"])));
    }

    #[test]
    fn matches_cam_ts_tc() {
        assert_eq!(Some(Source::Cam), extract(&toks(&["CAM"])));
        assert_eq!(Some(Source::Telesync), extract(&toks(&["TELESYNC"])));
        assert_eq!(Some(Source::Telecine), extract(&toks(&["TELECINE"])));
        assert_eq!(Some(Source::Workprint), extract(&toks(&["WP"])));
    }

    #[test]
    fn returns_none_when_nothing_matches() {
        assert_eq!(None, extract(&toks(&["just", "a", "title"])));
    }

    #[test]
    fn case_insensitive() {
        assert_eq!(Some(Source::WebDl), extract(&toks(&["web-dl"])));
        assert_eq!(Some(Source::BluRay), extract(&toks(&["BLURAY"])));
    }
}
