#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use std::collections::BTreeSet;

use cider_core::{IndexerCategory, ReleaseProtocol};
use jiff::Timestamp;
use url::Url;

use super::releases;
use crate::error::ParseErrorKind;
use crate::release::Release;

const TORZNAB_TWO_ITEMS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
    <item>
      <title>Some.Movie.2021.1080p.BluRay.x264-GROUP</title>
      <link>https://tracker.example/details/1</link>
      <pubDate>Wed, 12 May 2021 10:00:00 +0000</pubDate>
      <enclosure url="https://tracker.example/dl/1.torrent" length="1500000000" type="application/x-bittorrent"/>
      <torznab:attr name="seeders" value="42"/>
      <torznab:attr name="leechers" value="3"/>
      <torznab:attr name="size" value="1500000000"/>
      <torznab:attr name="category" value="2050"/>
    </item>
    <item>
      <title>Some.Show.S01E02.720p.WEB-DL</title>
      <enclosure url="magnet:?xt=urn:btih:abc123" length="700000000"/>
      <pubDate>Thu, 13 May 2021 11:30:00 +0000</pubDate>
      <torznab:attr name="peers" value="20"/>
      <torznab:attr name="seeders" value="15"/>
      <torznab:attr name="category" value="5040"/>
    </item>
  </channel>
</rss>"#;

const TORZNAB_TWO_ITEMS_PAIRED: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
    <item>
      <title>Some.Movie.2021.1080p.BluRay.x264-GROUP</title>
      <link>https://tracker.example/details/1</link>
      <pubDate>Wed, 12 May 2021 10:00:00 +0000</pubDate>
      <enclosure url="https://tracker.example/dl/1.torrent" length="1500000000" type="application/x-bittorrent"></enclosure>
      <torznab:attr name="seeders" value="42"></torznab:attr>
      <torznab:attr name="leechers" value="3"></torznab:attr>
      <torznab:attr name="size" value="1500000000"></torznab:attr>
      <torznab:attr name="category" value="2050"></torznab:attr>
    </item>
    <item>
      <title>Some.Show.S01E02.720p.WEB-DL</title>
      <enclosure url="magnet:?xt=urn:btih:abc123" length="700000000"></enclosure>
      <pubDate>Thu, 13 May 2021 11:30:00 +0000</pubDate>
      <torznab:attr name="peers" value="20"></torznab:attr>
      <torznab:attr name="seeders" value="15"></torznab:attr>
      <torznab:attr name="category" value="5040"></torznab:attr>
    </item>
  </channel>
</rss>"#;

fn instant(text: &str) -> Timestamp {
    text.parse().expect("the instant parses")
}

fn published(pub_date: &str) -> Option<Timestamp> {
    let feed = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel><item>
<title>Some.Movie.2021.1080p.BluRay.x264-GROUP</title>
<pubDate>{pub_date}</pubDate>
<enclosure url="https://tracker.example/dl/1.torrent" length="1500000000"/>
</item></channel></rss>"#
    );
    releases(&feed, ReleaseProtocol::Torrent)
        .expect("well-formed body parses")
        .first()
        .map(|release| release.published_at)
}

#[test]
fn a_pub_date_reads_as_the_instant_it_names_or_drops_its_item() {
    assert_eq!(
        [
            Some("2021-05-12T10:00:00Z"),
            Some("2021-05-12T10:00:00Z"),
            Some("2021-05-12T10:00:00Z"),
            Some("2021-05-12T15:00:00Z"),
            Some("2021-05-12T14:00:00Z"),
            Some("2021-05-12T04:30:00Z"),
            Some("2021-05-12T10:00:00Z"),
            Some("2021-05-12T10:00:00Z"),
            Some("2021-05-02T10:00:00Z"),
            Some("2021-05-12T10:00:00Z"),
            Some("2021-05-12T10:00:00Z"),
            Some("2021-05-12T10:00:00Z"),
            Some("2021-05-12T10:00:00Z"),
            Some("2021-05-12T10:00:00Z"),
            Some("2021-05-12T10:00:00Z"),
            None,
            None,
            Some("2021-05-12T10:00:00Z"),
            Some("2021-05-12T10:00:00Z"),
            Some("2021-05-11T10:00:00Z"),
        ]
        .map(|expected| expected.map(instant)),
        [
            "Wed, 12 May 2021 10:00:00 +0000",
            "Wed, 12 May 2021 10:00:00 GMT",
            "Wed, 12 May 2021 10:00:00 UT",
            "Wed, 12 May 2021 10:00:00 EST",
            "Wed, 12 May 2021 10:00:00 -0400",
            "Wed, 12 May 2021 10:00:00 +0530",
            "Wed, 12 May 2021 10:00:00 -0000",
            "12 May 2021 10:00:00 +0000",
            "Sun, 2 May 2021 10:00:00 +0000",
            "Wed, 12 May 21 10:00:00 +0000",
            "Wed, 12 May 121 10:00:00 +0000",
            "Wed, 12 May 2021 10:00 +0000",
            "Wed, 12 May 2021 10:00:00 +0000 (UTC)",
            "wed, 12 may 2021 10:00:00 +0000",
            "WED, 12 MAY 2021 10:00:00 GMT",
            "Thu, 12 May 2021 10:00:00 +0000",
            "Wed, 12 May 2021 10:00:00",
            "Wed, 12 May 2021 10:00:00 UTC",
            "Wed, 12 May 2021 10:00:00 CEST",
            "Wed, 12 May 2021 10:00:00 +2400",
        ]
        .map(published),
    );
}

#[test]
fn parses_torznab_items_into_releases() {
    let parsed =
        releases(TORZNAB_TWO_ITEMS, ReleaseProtocol::Torrent).expect("well-formed body parses");
    assert_eq!(2, parsed.len());

    let first = &parsed[0];
    assert_eq!("Some.Movie.2021.1080p.BluRay.x264-GROUP", first.title);
    assert_eq!(
        "https://tracker.example/dl/1.torrent",
        first.download_url.as_str()
    );
    assert_eq!(1_500_000_000, first.size_bytes);
    assert_eq!(Some(42), first.seeders);
    assert_eq!(Some(3), first.leechers);
    assert!(first.categories.contains(&IndexerCategory::MoviesBluray));
}

#[test]
fn a_usenet_feed_tags_its_links_usenet_and_its_magnets_torrent() {
    let parsed =
        releases(TORZNAB_TWO_ITEMS, ReleaseProtocol::Usenet).expect("well-formed body parses");
    assert_eq!(
        vec![ReleaseProtocol::Usenet, ReleaseProtocol::Torrent],
        parsed
            .iter()
            .map(|release| release.protocol)
            .collect::<Vec<_>>(),
        "the http link is the feed's protocol, the magnet a torrent",
    );
}

#[test]
fn derives_leechers_from_peers_minus_seeders() {
    let parsed =
        releases(TORZNAB_TWO_ITEMS, ReleaseProtocol::Torrent).expect("well-formed body parses");
    let second = &parsed[1];
    assert_eq!(Some(15), second.seeders);
    // peers 20 - seeders 15 = 5 leechers.
    assert_eq!(Some(5), second.leechers);
    assert_eq!("magnet:?xt=urn:btih:abc123", second.download_url.as_str());
    assert!(second.categories.contains(&IndexerCategory::TVHD));
}

#[test]
fn start_end_pair_enclosures_and_torznab_attrs_parse_as_self_closing_ones() {
    let self_closing =
        releases(TORZNAB_TWO_ITEMS, ReleaseProtocol::Torrent).expect("well-formed body parses");
    assert_eq!(2, self_closing.len(), "both self-closing items parse");
    assert_eq!(
        self_closing,
        releases(TORZNAB_TWO_ITEMS_PAIRED, ReleaseProtocol::Torrent)
            .expect("well-formed body parses"),
        "a paired enclosure or torznab attr reads as its self-closing form, so the second \
             item keeps the magnet only its enclosure carries"
    );
}

#[test]
fn start_end_pair_newznab_attrs_parse_as_self_closing_ones() {
    let self_closing = item_with_attrs(
        r#"<newznab:attr name="size" value="1500000000"/>
            <newznab:attr name="category" value="2050"/>
            <newznab:attr name="imdb" value="0133093"/>"#,
    );
    let paired = item_with_attrs(
        r#"<newznab:attr name="size" value="1500000000"></newznab:attr>
            <newznab:attr name="category" value="2050"></newznab:attr>
            <newznab:attr name="imdb" value="0133093"></newznab:attr>"#,
    );
    assert_eq!(
        releases(&self_closing, ReleaseProtocol::Torrent).expect("well-formed body parses"),
        releases(&paired, ReleaseProtocol::Torrent).expect("well-formed body parses"),
        "a paired newznab size, category or imdb attr reads as its self-closing form"
    );
}

#[test]
fn a_digits_only_imdb_attribute_is_read_in_the_tt_form() {
    assert_eq!(
        Some("tt0133093".to_owned()),
        imdb_of(&item_with_attrs(
            r#"<torznab:attr name="imdb" value="133093"/>"#
        )),
        "a bare torznab imdb number is read in the padded tt form"
    );
    assert_eq!(
        Some("tt0133093".to_owned()),
        imdb_of(&item_with_attrs(
            r#"<newznab:attr name="imdb" value="0133093"/>"#
        )),
        "a padded newznab imdb number is read in the tt form"
    );
}

#[test]
fn an_imdbid_attribute_is_read() {
    assert_eq!(
        Some("tt0133093".to_owned()),
        imdb_of(&item_with_attrs(
            r#"<torznab:attr name="imdbid" value="tt0133093"/>"#
        )),
        "an imdbid attribute is read in the tt form"
    );
}

#[test]
fn a_placeholder_or_malformed_imdb_attribute_does_not_clobber_a_valid_one() {
    assert_eq!(
        Some("tt0133093".to_owned()),
        imdb_of(&item_with_attrs(
            r#"<torznab:attr name="imdbid" value="tt0133093"/>
                <torznab:attr name="imdb" value="0"/>"#
        )),
        "a placeholder after a valid id leaves the valid id in place"
    );
    assert_eq!(
        None,
        imdb_of(&item_with_attrs(
            r#"<torznab:attr name="imdb" value="0000000"/>
                <torznab:attr name="imdbid" value="tt"/>"#
        )),
        "a placeholder and a malformed id leave the release without one"
    );
}

#[test]
fn the_first_valid_imdb_attribute_of_an_item_stays() {
    assert_eq!(
        Some("tt0133093".to_owned()),
        imdb_of(&item_with_attrs(
            r#"<torznab:attr name="imdbid" value="tt0133093"/>
                <torznab:attr name="imdb" value="234215"/>"#
        )),
        "a second valid id in the same item does not replace the first"
    );
    assert_eq!(
        Some("tt0234215".to_owned()),
        imdb_of(&item_with_attrs(
            r#"<torznab:attr name="imdb" value="0"/>
                <torznab:attr name="imdb" value="234215"/>"#
        )),
        "a valid id after a placeholder is read"
    );
}

#[test]
fn an_attr_value_is_read_across_character_references() {
    assert_eq!(
        Some("tt0133093".to_owned()),
        imdb_of(&item_with_attrs(
            r#"<torznab:attr name="imdbid" value="&#116;t0133093"/>"#
        )),
        "a decimal reference in a torznab attr value is decoded"
    );
    assert_eq!(
        Some("tt0133093".to_owned()),
        imdb_of(&item_with_attrs(
            r#"<newznab:attr name="imdb" value="&#x30;133093"/>"#
        )),
        "a hex reference in a newznab attr value is decoded"
    );
}

#[test]
fn a_title_is_read_whole_across_entity_and_character_references() {
    assert_eq!(
        "Deadpool & Wolverine (2024) WEBRip 1080p",
        title_of("Deadpool &amp; Wolverine (2024) WEBRip 1080p"),
        "a predefined entity is decoded in place"
    );
    assert_eq!(
        "Bob's Burgers S01E01 720p WEB-DL",
        title_of("Bob&#39;s Burgers S01E01 720p WEB-DL"),
        "a decimal character reference is decoded in place"
    );
    assert_eq!(
        r#"Tom & Jerry's <"Cut">"#,
        title_of("Tom &#x26; Jerry&apos;s &lt;&quot;Cut&quot;&gt;"),
        "hex references and every predefined entity are decoded"
    );
    assert_eq!(
        "Some.Movie.2021",
        title_of("  Some.Movie.2021  "),
        "surrounding whitespace is trimmed"
    );
}

#[test]
fn an_unknown_entity_is_kept_as_written_in_a_title() {
    assert_eq!(
        "Foo &bogus; Bar",
        title_of("Foo &bogus; Bar"),
        "an entity that does not resolve is kept, not dropped"
    );
}

#[test]
fn an_html_named_reference_in_a_title_is_decoded() {
    assert_eq!(
        "Ikonika \u{2013} Aerotropolis 2013 FLAC",
        title_of("Ikonika &ndash; Aerotropolis 2013 FLAC"),
        "an HTML5 named reference is decoded in place"
    );
}

#[test]
fn a_bare_ampersand_in_a_title_is_kept_as_written() {
    assert_eq!(
        "Tom & Jerry & Friends 1080p",
        title_of("Tom & Jerry & Friends 1080p"),
        "a bare ampersand is kept, not a parse error"
    );
}

#[test]
fn cdata_text_is_read_as_written() {
    let body = r"<rss><channel><item>
            <title><![CDATA[Tom & Jerry &amp; Friends <Cut>]]></title>
            <link><![CDATA[https://tracker.example/dl?id=1&passkey=abc]]></link>
            <pubDate><![CDATA[Wed, 12 May 2021 10:00:00 +0000]]></pubDate>
            <category><![CDATA[2050]]></category>
            <torznab:attr name='size' value='700000000'/>
        </item></channel></rss>";
    assert_eq!(
        vec![Release {
            title: "Tom & Jerry &amp; Friends <Cut>".to_owned(),
            download_url: Url::parse("https://tracker.example/dl?id=1&passkey=abc")
                .expect("valid url"),
            protocol: ReleaseProtocol::Torrent,
            size_bytes: 700_000_000,
            seeders: None,
            leechers: None,
            published_at: "2021-05-12T10:00:00Z"
                .parse::<Timestamp>()
                .expect("valid RFC 3339 instant"),
            categories: BTreeSet::from([IndexerCategory::MoviesBluray]),
            source_signals: None,
            audio: None,
            imdb_id: None,
        }],
        releases(body, ReleaseProtocol::Torrent).expect("well-formed body parses"),
        "CDATA text in the title, link, date and category is read as written: its markup \
             characters stay and its references are not decoded"
    );
}

#[test]
fn a_cdata_section_joins_the_text_around_it() {
    assert_eq!(
        "Tom & Jerry &amp; Co",
        title_of("Tom &amp; <![CDATA[Jerry &amp; Co]]>"),
        "the text around the section resolves its references, the section stays as written"
    );
    assert_eq!(
        "The Matrix 1999",
        title_of("  The <![CDATA[Matrix]]> 1999  "),
        "the spaces beside the section are kept and the joined value is trimmed once"
    );
}

#[test]
fn cdata_in_an_unread_element_leaves_the_release_unchanged() {
    let feed = |channel_extra: &str, item_extra: &str| {
        format!(
            r#"<rss><channel>{channel_extra}<item>
            <title>Some.Movie.2021.1080p</title>
            {item_extra}
            <enclosure url="magnet:?xt=urn:btih:abc123" length="700000000"/>
            <pubDate>Thu, 13 May 2021 11:30:00 +0000</pubDate>
        </item></channel></rss>"#
        )
    };
    let plain = releases(&feed("", ""), ReleaseProtocol::Torrent).expect("well-formed body parses");
    assert_eq!(1, plain.len(), "the item without a description parses");
    assert_eq!(
        plain,
        releases(
            &feed(
                "<description><![CDATA[A feed & its <b>news</b>]]></description>",
                "<description><![CDATA[Tom & Jerry <b>x</b> &amp; more]]></description>",
            ),
            ReleaseProtocol::Torrent,
        )
        .expect("well-formed body parses"),
        "a CDATA description, of the channel or of the item, changes nothing the release \
             carries"
    );
}

#[test]
fn a_link_is_read_whole_across_an_entity() {
    let body = r"<rss><channel><item>
            <title>Some.Movie.2021.1080p</title>
            <link>https://tracker.example/dl?id=1&amp;passkey=abc</link>
            <pubDate>Wed, 12 May 2021 10:00:00 +0000</pubDate>
            <torznab:attr name='size' value='700000000'/>
        </item></channel></rss>";
    let parsed = releases(body, ReleaseProtocol::Torrent).expect("well-formed body parses");
    assert_eq!(1, parsed.len());
    assert_eq!(
        "https://tracker.example/dl?id=1&passkey=abc",
        parsed[0].download_url.as_str()
    );
}

#[test]
fn an_enclosure_url_is_read_whole_across_entity_and_character_references() {
    let prowlarr = download_url_of(
        "http://prowlarr.example:9696/30/download?apikey=k&amp;link=QllR&#38;file=Some.Movie",
    );
    assert_eq!(
        "http://prowlarr.example:9696/30/download?apikey=k&link=QllR&file=Some.Movie", prowlarr,
        "a predefined entity and a character reference are decoded in place"
    );
    let magnet = download_url_of(
        "magnet:?xt=urn:btih:abc&amp;dn=Some.Show&amp;tr=udp%3A%2F%2Ftracker.example%3A80",
    );
    assert_eq!(
        "magnet:?xt=urn:btih:abc&dn=Some.Show&tr=udp%3A%2F%2Ftracker.example%3A80", magnet,
        "an escaped magnet keeps its name and tracker parameters"
    );
}

#[test]
fn a_malformed_enclosure_url_is_never_replaced_by_the_link() {
    for raw in [
        "https://tracker.example/dl?id=1&passkey=abc",
        "magnet:?xt=urn:btih:abc&dn=Some.Show&tr=udp%3A%2F%2Ftracker.example%3A80",
        "https://tracker.example/dl?id=1&bogus;passkey=abc",
    ] {
        assert_eq!(
            raw,
            download_url_of(raw),
            "{raw} is read as written, not replaced by the link"
        );
    }
}

#[test]
fn malformed_xml_is_an_error() {
    // Mismatched end tag — `check_end_names` rejects it.
    let err = releases("<rss><item></wrong></rss>", ReleaseProtocol::Torrent)
        .expect_err("mismatched end tag must error");
    assert_eq!(ParseErrorKind::MalformedXml, err.kind);
}

#[test]
fn item_missing_mandatory_field_is_skipped() {
    let body = r"<rss><channel><item>
            <title>No Download Here</title>
            <pubDate>Wed, 12 May 2021 10:00:00 +0000</pubDate>
        </item></channel></rss>";
    let parsed = releases(body, ReleaseProtocol::Torrent).expect("parses");
    assert!(parsed.is_empty());
}

#[test]
fn an_item_with_a_self_closing_title_is_skipped() {
    let body = r#"<rss><channel><item>
            <title/>
            <enclosure url="magnet:?xt=urn:btih:abc123" length="700000000"/>
            <pubDate>Thu, 13 May 2021 11:30:00 +0000</pubDate>
        </item></channel></rss>"#;
    let parsed = releases(body, ReleaseProtocol::Torrent).expect("parses");
    assert!(
        parsed.is_empty(),
        "a self-closing title is no title, so the item is skipped"
    );
}

#[test]
fn empty_channel_yields_no_releases() {
    let body = r"<rss><channel></channel></rss>";
    let parsed = releases(body, ReleaseProtocol::Torrent).expect("parses");
    assert!(parsed.is_empty());
}

fn item_with_attrs(attrs: &str) -> String {
    format!(
        r#"<rss xmlns:torznab="http://torznab.com/schemas/2015/feed"><channel><item>
            <title>The.Matrix.1999.1080p.BluRay.x264-GROUP</title>
            <enclosure url="magnet:?xt=urn:btih:abc123" length="700000000"/>
            <pubDate>Thu, 13 May 2021 11:30:00 +0000</pubDate>
            {attrs}
        </item></channel></rss>"#
    )
}

fn title_of(raw: &str) -> String {
    let body = format!(
        r#"<rss><channel><item>
            <title>{raw}</title>
            <enclosure url="magnet:?xt=urn:btih:abc123" length="700000000"/>
            <pubDate>Thu, 13 May 2021 11:30:00 +0000</pubDate>
        </item></channel></rss>"#
    );
    let parsed = releases(&body, ReleaseProtocol::Torrent).expect("well-formed body parses");
    assert_eq!(1, parsed.len());
    parsed[0].title.clone()
}

fn download_url_of(raw: &str) -> String {
    let body = format!(
        r#"<rss><channel><item>
            <title>Some.Movie.2021.1080p</title>
            <link>https://tracker.example/details/1</link>
            <enclosure url="{raw}" length="700000000"/>
            <pubDate>Thu, 13 May 2021 11:30:00 +0000</pubDate>
        </item></channel></rss>"#
    );
    let parsed = releases(&body, ReleaseProtocol::Torrent).expect("well-formed body parses");
    assert_eq!(1, parsed.len(), "the one item parses into a release");
    parsed[0].download_url.as_str().to_owned()
}

fn imdb_of(body: &str) -> Option<String> {
    let parsed = releases(body, ReleaseProtocol::Torrent).expect("well-formed body parses");
    assert_eq!(
        1,
        parsed.len(),
        "the item itself is kept whatever its imdb attribute"
    );
    parsed[0].imdb_id.as_ref().map(|id| id.as_str().to_owned())
}
