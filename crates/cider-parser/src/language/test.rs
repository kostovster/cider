use cider_core::{Language, ReleaseLanguages};

use crate::parse;

const UGLY_AMERICANS: &str = "Ugly Americans / S1E1-14 (14) 1-17 (17) (Devin Clark, Aaron Augenblick) [2010-2012, WEB-DL 720p] Dub [Paramount Comedy] + MVO [2x2, Nice-Media] + Sub (Rus, Eng)";
const RICK_AND_MORTY: &str =
    "Rick and Morty / S3E1-10 of 10 [2017, BDRip 1080p] VO + Original + Sub (Rus, Eng)";
const DER_UNTERGANG: &str = "Der.Untergang.2004.German.DL.1080p.BluRay.x264-GRP";

#[test]
fn the_production_italian_release_reads_italian_only() {
    assert_reads(&[(
        "Bastille Day - Il colpo del secolo (2016) WEBRip 1080p x264 EAC3 ITA-Lullozzo",
        Some(audio(&[Language::Italian])),
    )]);
}

#[test]
fn title_words_are_never_tags() {
    assert_reads(&[
        ("The.Italian.Job.1969.1080p.BluRay.x264-GRP", None),
        ("Russian.Doll.S01E01.1080p.WEB.H264-GRP", None),
        ("The.French.Connection.1971.1080p.BluRay.x264-GRP", None),
        (
            "The.French.Dispatch.2021.1080p.WEB-DL.DDP5.1.H.264-GRP",
            None,
        ),
        ("The.Spanish.Prisoner.1997.720p.BluRay.x264-GRP", None),
        ("German.Doctor.2013.1080p.BluRay.x264-GRP", None),
        ("Chinese.Zodiac.2012.1080p.BluRay.x264-GRP", None),
        ("The.Korean.War.Story.2010.720p.HDTV.x264-GRP", None),
    ]);
}

#[test]
fn a_name_without_a_title_boundary_reads_untagged() {
    assert_reads(&[
        ("Dread a Dub", None),
        ("Little Feat - Chinese Work Songs [2000] [FLAC]", None),
    ]);
}

#[test]
fn hyphen_glued_tags_are_split() {
    assert_reads(&[
        (
            "Silo.S02.REPACK.1080p.ITA-ENG.MULTI.WEBRip.x265.AAC-V3SP4EV3R",
            Some(ReleaseLanguages {
                multi: true,
                ..audio(&[Language::Italian, Language::English])
            }),
        ),
        (
            "The.Ministry.of.Ungentlemanly.Warfare.2024.1080p.ITA-ENG.BluRay.x265.AAC-V3SP4EV3R.mkv",
            Some(audio(&[Language::Italian, Language::English])),
        ),
        (
            "X-Men.97.S02E03.1080p.DSNP.WEB-DL.DDP5.1.ENG.Atmos.ITA.H264-TheBlackKing",
            Some(audio(&[Language::English, Language::Italian])),
        ),
    ]);
}

#[test]
fn bracketed_tags_are_read() {
    assert_reads(&[
        (
            "Formula 51 [The 51st State][2001]DVDRIP.XVID.[Eng]-DUQA",
            Some(audio(&[Language::English])),
        ),
        (
            "Movie (2016) 1080p WEBRip (ITA-ENG)",
            Some(audio(&[Language::Italian, Language::English])),
        ),
        (
            "Movie 2016 1080p WEBRip [ITA]",
            Some(audio(&[Language::Italian])),
        ),
    ]);
}

#[test]
fn multi_markers_set_multi() {
    assert_reads(&[
        (
            "The 51st State 2001 1080p BluRay AV1 DDP 5 1 Multi3-dAV1nci",
            Some(multi(&[])),
        ),
        (
            "Civil.War.2024.MULTi.VFF.1080p.BluRay.x264-Ulysse",
            Some(multi(&[Language::French])),
        ),
        (
            "[Anime] Spirited Away (2001) [BluRay 1080p HEVC OPUS Multi Audio] [Erai-raws]",
            Some(multi(&[])),
        ),
        (
            "Demon Slayer Kimetsu no Yaiba The Movie Mugen Train (2020) [BluRay 1080p HEVC 10bit] [Dual Audio] [Erai-raws]",
            Some(multi(&[])),
        ),
        (DER_UNTERGANG, Some(multi(&[Language::German]))),
    ]);
}

#[test]
fn original_markers_set_original() {
    assert_reads(&[
        (
            "He-Man and the Masters of the Universe 1983: Skeletor's Revenge [1984, BDRip] DVO (2x2) + Original",
            Some(dubbed_with_original(&[])),
        ),
        (
            "Любовь, смерть и роботы / Love, Death & Robots / S3E1-9 of 9 (Эмили Дин) [2022, США, фантастика, фэнтези, комедия, боевик, криминал, ужасы, WEB-DL 1080p] + Original (Eng) + )",
            Some(original(&[Language::English])),
        ),
        (
            "Ненависть / La Haine [1995, Франция, драма, BDRemux 1080p] [The Criterion Collection] + AVO + Original Fra",
            Some(dubbed_with_original(&[Language::French])),
        ),
        ("Movie.2019.VOSTFR.1080p.WEB.x264-GRP", Some(original(&[]))),
        ("Movie.2019.VOST.1080p.WEB.x264-GRP", Some(original(&[]))),
        ("Movie.2019.1080p.WEB.Orig.x264-GRP", Some(original(&[]))),
    ]);
}

#[test]
fn dub_markers_set_dubbed() {
    let names = ["DUB", "DUBBED", "MVO", "AVO", "DVO", "VO"]
        .map(|marker| format!("Movie.2016.{marker}.1080p.WEB.x264-GRP"));
    assert_reads(&names.each_ref().map(|name| (name.as_str(), Some(dubbed()))));
}

#[test]
fn rutracker_subtitle_groups_are_ignored() {
    assert_reads(&[
        (
            "Deadpool &amp; Wolverine [2024, WEB-DL 1080p] Dub (MovieDalen, Flarrow Films, Red Head Sound, TVShows) + MVO (LostFilm, Jaskier) + VO + Dub (Ukr) + Original (Eng) + Sub (Rus, Eng, Rom, Ukr, Multi)",
            Some(dubbed_with_original(&[
                Language::English,
                Language::Ukrainian,
            ])),
        ),
        (
            "Enola Holmes 3 [2026, WEB-DL 720p] Dub (WinMedia) + MVO (HDRezka Studio) + Original Eng + Sub Rus, Eng",
            Some(dubbed_with_original(&[Language::English])),
        ),
        (UGLY_AMERICANS, Some(dubbed())),
        (RICK_AND_MORTY, Some(dubbed_with_original(&[]))),
        (
            "X-Men '97 / S1E1-10 of 10 (Jake Castorena) [2024, WEB-DL 1080p] 4x MVO (HDRezka Studio, LostFilm, Jaskier, NewComers) + Dub (Flarrow Films) + Original + Sub (Rus, Eng)",
            Some(dubbed_with_original(&[])),
        ),
    ]);
}

#[test]
fn scene_subtitle_tags_are_ignored() {
    assert_reads(&[
        (
            "Spider-Man Homecoming (2017) WEBRip 1080p x264 EAC3 ITA ENG SUB ITA ENG-Lulloz",
            Some(audio(&[Language::Italian, Language::English])),
        ),
        ("Movie.2019.FRENCH.SUBBED.720p.BluRay.x264-GRP", None),
        (
            "Parasite 2019 Korean 1080p BluRay x264 BG-SUBS",
            Some(audio(&[Language::Korean])),
        ),
    ]);
}

#[test]
fn nordic_is_not_a_language() {
    assert_reads(&[("Movie.2019.NORDIC.1080p.WEB-DL.H.264-GRP", None)]);
}

#[test]
fn french_and_spanish_variants_map_to_their_language() {
    let names = [
        "TRUEFRENCH",
        "VFF",
        "VFQ",
        "VFI",
        "VF2",
        "LATINO",
        "CASTELLANO",
    ]
    .map(|variant| format!("Movie.2019.{variant}.1080p.WEB.x264-GRP"));
    let languages = [[Language::French; 5].as_slice(), &[Language::Spanish; 2]].concat();
    let expected: Vec<(&str, Option<ReleaseLanguages>)> = names
        .iter()
        .zip(languages)
        .map(|(name, language)| (name.as_str(), Some(audio(&[language]))))
        .collect();
    assert_reads(&expected);
}

#[test]
fn english_is_a_language() {
    assert_reads(&[
        (
            "Movie.2019.SPANISH.ENGLISH.1080p.WEB-DL-GRP",
            Some(audio(&[Language::Spanish, Language::English])),
        ),
        (
            "The.Gentlemen.S01.1080p.NF.WEB-DL.ENG.HINDI.DDP5.1.Atmos.H264-BEN.THE.MEN",
            Some(audio(&[Language::English, Language::Hindi])),
        ),
    ]);
}

#[test]
fn bulgarian_and_glued_count_residual() {
    assert_reads(&[
        (
            "Dune Part Two 2024 1080p BluRay x264 BG-AUDIO",
            Some(audio(&[Language::Bulgarian])),
        ),
        (
            "La.Haine.CC.1995.BDRemux.1080p.4xRus.Fre",
            Some(audio(&[Language::French])),
        ),
    ]);
}

#[test]
fn year_bearing_tv_names_never_read_episode_titles() {
    assert_reads(&[
        (
            "The.White.Lotus.2021.S02E02.Italian.Dream.1080p.WEB.h264-GRP",
            None,
        ),
        ("Family.Guy.1999.S11E07.German.Guy.1080p.WEB.h264-GRP", None),
        (
            "South.Park.1997.S03E11.Japanese.Toilet.1080p.WEB.h264-GRP",
            None,
        ),
        ("Fallout 2024 S02E08 1080p WEB h264-ETHEL", None),
        ("Silo S01E05 MULTI 1080p WEB H264-HiggsBoson", None),
        (RICK_AND_MORTY, Some(dubbed_with_original(&[]))),
        (UGLY_AMERICANS, Some(dubbed())),
    ]);
}

#[test]
fn dl_after_web_is_the_source() {
    assert_reads(&[
        (
            "Movie.2016.ITALIAN.1080p.WEB-DL-GRP",
            Some(audio(&[Language::Italian])),
        ),
        (
            "Movie 2016 ITALIAN 1080p WEB DL x264-GRP",
            Some(audio(&[Language::Italian])),
        ),
        (DER_UNTERGANG, Some(multi(&[Language::German]))),
    ]);
}

#[test]
fn a_trailing_sub_makes_its_segment_subtitles() {
    assert_reads(&[
        (
            "Star Wars: Visions / S1E1-E9 of 9 ( - / Choi Eun-yeong) [2021, WEB-DL 2160p HDR] 4 MVO (HDRezka Studio, Iron Sound, Anilibria, RG.Paravozik) + VO (VHS) + Original + Rus, Eng Sub",
            Some(dubbed_with_original(&[])),
        ),
        (
            "Movie [2020, WEB-DL 1080p] Dub + Rus, Eng Sub",
            Some(dubbed()),
        ),
    ]);
}

#[test]
fn a_range_year_ends_the_title_at_the_quality_tag() {
    assert_reads(&[(UGLY_AMERICANS, Some(dubbed()))]);
}

#[test]
fn accepted_residuals_are_pinned() {
    assert_reads(&[
        ("Bastille Day ITA 1080p WEBRip x264-GRP", None),
        ("[ITA] Bastille Day (2016) 1080p WEBRip x264", None),
        ("Movie.2016.DUBBED.1080p.WEB-DL-GRP", Some(dubbed())),
    ]);
}

#[test]
fn music_names_with_language_words() {
    assert_reads(&[
        (
            "Enter Shikari - The Mindsweep (2015) [Japanese Edition]",
            Some(audio(&[Language::Japanese])),
        ),
        (
            "Orchestral Manoeuvres in the Dark - 1981 - Architecture and Morality {Virgin – CDID12} (1983 German Reissue) [FLAC]",
            Some(audio(&[Language::German])),
        ),
        (
            "Blu - Album - 2021 - The Original Color Blue Demos",
            Some(original(&[])),
        ),
    ]);
}

fn assert_reads(expected: &[(&str, Option<ReleaseLanguages>)]) {
    let read: Vec<(&str, Option<ReleaseLanguages>)> = expected
        .iter()
        .map(|(name, _)| (*name, parse(name).language))
        .collect();
    assert_eq!(
        expected.to_vec(),
        read,
        "each name reads the expected language facts"
    );
}

fn audio(languages: &[Language]) -> ReleaseLanguages {
    ReleaseLanguages {
        audio: languages.iter().copied().collect(),
        ..ReleaseLanguages::default()
    }
}

fn multi(languages: &[Language]) -> ReleaseLanguages {
    ReleaseLanguages {
        multi: true,
        ..audio(languages)
    }
}

fn original(languages: &[Language]) -> ReleaseLanguages {
    ReleaseLanguages {
        original: true,
        ..audio(languages)
    }
}

fn dubbed() -> ReleaseLanguages {
    ReleaseLanguages {
        dubbed: true,
        ..ReleaseLanguages::default()
    }
}

fn dubbed_with_original(languages: &[Language]) -> ReleaseLanguages {
    ReleaseLanguages {
        dubbed: true,
        ..original(languages)
    }
}
