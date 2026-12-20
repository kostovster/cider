//! An NZB read for the files it lists, and trimmed to some of them; and the
//! reply decode error the two Usenet adapters share.

use std::ops::Range;

use bytes::Bytes;
use cider_common::redact;
use quick_xml::errors::Error as XmlError;
use quick_xml::escape;
use quick_xml::events::attributes::Attribute;
use quick_xml::events::{BytesRef, BytesStart, Event};
use quick_xml::name::QName;
use quick_xml::reader::Reader;
use serde_json::Error as JsonError;
use thiserror::Error;

use crate::client::{CopyFault, DownloadError, FileSelection, JobName, ReleaseUrl, WantedFiles};
use crate::soulseek;

/// The extension of the file name a Usenet daemon receives an NZB under.
pub(crate) const EXTENSION: &str = ".nzb";
const NZB_WITHOUT_CONTENT: &str = "a Usenet client needs the NZB file itself, not its address";
const NOT_AN_NZB: &str = "a Usenet client only downloads an NZB";
const MISSING_CHOSEN_FILE: &str = "the NZB lacks a file the grab chose";
const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];
// quick-xml quotes the body's own element names in its errors, so only this much of one is shown.
const MARKUP_DETAIL_CHARS: usize = 160;
// The mark `log_excerpt` puts on a cut of its own.
const CUT_MARK: char = '…';
const INTERNAL_SUBSET_OPEN: u8 = b'[';
const TAG_OPEN: &[u8] = b"<";
const NZB_ROOT: &[u8] = b"nzb";
const FILE_ELEMENT: &[u8] = b"file";
const SUBJECT_ATTRIBUTE: &[u8] = b"subject";
const NAME_QUOTE: char = '"';
const EXTENSION_SEPARATOR: char = '.';
// A trimmed job must carry no repair set or checksum list for the files the trim cut.
const VERIFICATION_EXTENSIONS: [&str; 2] = ["par2", "sfv"];

/// Why a body is not an NZB that reads.
#[derive(Debug, Error)]
pub enum Unreadable {
    /// Its root element is not `<nzb>`, or it has none.
    #[error("the body is not an NZB")]
    NotAnNzb {
        /// The markup error met before any root element, if one was.
        #[source]
        cause: Option<XmlError>,
    },
    /// Its root is `<nzb>`, but the body breaks at byte `at`.
    #[error("the NZB breaks at byte {at}: {cause}")]
    Malformed {
        at: u64,
        #[source]
        cause: Breakage,
    },
}

/// What breaks an NZB rooted at `<nzb>`; its text is bounded, whatever the
/// body holds.
#[derive(Debug, Error)]
pub enum Breakage {
    /// The markup does not read.
    #[error("its markup does not read ({})", markup_detail(.0))]
    Markup(#[source] XmlError),
    /// The document type declares an internal subset.
    #[error("its document type declares entities")]
    InternalSubset,
    /// Element text refers to an entity other than XML's five predefined ones.
    #[error("it refers to an entity XML does not predefine")]
    EntityReference,
    /// The body ends before `</nzb>`.
    #[error("it ends before </nzb>")]
    Unclosed,
    /// A `<file>` sits inside a `<file>`.
    #[error("a <file> sits inside a <file>")]
    NestedFile,
    /// An element named `file` in any letter case is not an unprefixed,
    /// lowercase child of the root.
    #[error("a file element is not a lowercase, unprefixed child of <nzb>")]
    StrayFile,
    /// A `<file>` element is not at the offsets its read gave it.
    #[error("a <file> element is not where its read placed it")]
    Misplaced,
}

/// An NZB document and the files its root lists.
#[derive(Debug)]
pub struct Nzb<'body> {
    body: &'body [u8],
    files: Vec<NzbFile>,
}

impl<'body> Nzb<'body> {
    /// Reads `body`, whose root element is `<nzb>` behind an optional UTF-8
    /// byte-order mark, XML declaration, comments, processing instructions,
    /// a document type declaration without an internal subset and
    /// whitespace, whose element text refers to no entity but XML's five, and
    /// whose every `file` element is a lowercase, unprefixed child of the
    /// root. Nothing after `</nzb>` is read.
    pub fn parse(body: &'body [u8]) -> Result<Self, Unreadable> {
        // quick-xml skips a byte-order mark without counting it in its positions.
        let (unmarked, bom) = body
            .strip_prefix(UTF8_BOM.as_slice())
            .map_or((body, 0), |unmarked| (unmarked, UTF8_BOM.len()));
        let mut reader = Reader::from_reader(unmarked);
        reader.config_mut().allow_dangling_amp = true;
        u64::try_from(bom)
            .map_err(|_unplaceable| Unreadable::Malformed {
                at: 0,
                cause: Breakage::Misplaced,
            })
            .and_then(|bom| {
                root(&mut reader, bom).and_then(|root| match root {
                    Root::Open => children(&mut reader, bom),
                    Root::Closed => Ok(Vec::new()),
                })
            })
            .and_then(|files| placed_in(body, files))
            .map(|files| Self { body, files })
    }

    /// The plain file names the NZB's files quote, in document order, but
    /// every `.par2` and `.sfv`: the names a trim can keep.
    pub fn file_names(&self) -> impl Iterator<Item = &str> {
        self.files
            .iter()
            .filter_map(|file| file.name.as_deref())
            .filter(|name| !is_verification_file(name))
    }

    fn keeping(&self, wanted: &WantedFiles) -> Option<Bytes> {
        wanted
            .as_slice()
            .iter()
            .all(|name| {
                self.files
                    .iter()
                    .any(|file| file.is_kept_for(wanted) && file.is_named(name))
            })
            .then(|| self.without(|file| !file.is_kept_for(wanted)))
    }

    fn without<F>(&self, dropped: F) -> Bytes
    where
        F: Fn(&NzbFile) -> bool,
    {
        let (mut kept, tail) = self.files.iter().filter(|file| dropped(file)).fold(
            (Vec::with_capacity(self.body.len()), 0),
            |(mut kept, from), file| {
                kept.extend_from_slice(&self.body[from..file.span.start]);
                (kept, file.span.end)
            },
        );
        kept.extend_from_slice(&self.body[tail..]);
        Bytes::from(kept)
    }
}

/// What a Usenet client uploads for a release: its NZB, trimmed to the
/// chosen files.
pub(crate) struct NzbUpload {
    pub(crate) job: JobName,
    pub(crate) nzb: Bytes,
}

impl NzbUpload {
    /// `release_url`'s fetched NZB titled `title`, whole or trimmed to the
    /// chosen files with no `.par2` or `.sfv`, and its job's name.
    ///
    /// # Errors
    /// [`DownloadError::Rejected`] for a link without its bytes or no NZB;
    /// [`DownloadError::CopyRefused`] when the NZB to trim does not read or
    /// lacks a chosen file.
    pub(crate) fn of(
        release_url: ReleaseUrl,
        title: &str,
        files: &FileSelection,
    ) -> Result<Self, DownloadError> {
        match release_url {
            ReleaseUrl::NzbFile {
                url,
                content: Some(nzb),
            } => trimmed(nzb, files).map(|nzb| Self {
                job: JobName::for_upload(title, &url, files),
                nzb,
            }),
            ReleaseUrl::NzbFile { content: None, .. } => Err(DownloadError::Rejected {
                reason: NZB_WITHOUT_CONTENT.to_owned(),
            }),
            ReleaseUrl::Magnet(_)
            | ReleaseUrl::TorrentFile { .. }
            | ReleaseUrl::PeerFolder { .. } => Err(DownloadError::Rejected {
                reason: NOT_AN_NZB.to_owned(),
            }),
        }
    }
}

/// A Usenet daemon's reply that does not decode as expected.
pub(crate) fn decode_error(err: JsonError) -> DownloadError {
    DownloadError::Other {
        source: Box::new(err),
    }
}

#[derive(Debug)]
struct NzbFile {
    span: Range<usize>,
    name: Option<String>,
}

impl NzbFile {
    fn is_named(&self, name: &str) -> bool {
        self.name.as_deref() == Some(name)
    }

    fn is_kept_for(&self, wanted: &WantedFiles) -> bool {
        self.name.as_deref().is_some_and(|name| {
            !is_verification_file(name) && wanted.as_slice().iter().any(|chosen| chosen == name)
        })
    }
}

enum Root {
    Open,
    Closed,
}

struct OpenFile {
    start: u64,
    name: Option<String>,
}

struct ReadFile {
    span: Range<u64>,
    name: Option<String>,
}

#[derive(Default)]
struct Children {
    files: Vec<ReadFile>,
    open_below_root: usize,
    file: Option<OpenFile>,
}

impl Children {
    fn read(&mut self, event: Event<'_>, span: Range<u64>) -> Next {
        match event {
            Event::Start(element) => self.open(&element, span.start),
            Event::Empty(element) => self.add(&element, span),
            Event::End(_) => self.close(span.end),
            Event::Eof => Next::Broken {
                at: span.start,
                cause: Breakage::Unclosed,
            },
            // A daemon expands an entity it can resolve, which may hold a `<file>` the trim never sees.
            Event::GeneralRef(reference) if !is_predefined(&reference) => Next::Broken {
                at: span.start,
                cause: Breakage::EntityReference,
            },
            _ => Next::Read,
        }
    }

    fn open(&mut self, element: &BytesStart<'_>, start: u64) -> Next {
        match self.is_root_file(element) {
            Err(cause) => Next::Broken { at: start, cause },
            Ok(root_file) => {
                if root_file {
                    self.file = Some(OpenFile {
                        start,
                        name: name(element),
                    });
                }
                self.open_below_root += 1;
                Next::Read
            }
        }
    }

    fn add(&mut self, element: &BytesStart<'_>, span: Range<u64>) -> Next {
        match self.is_root_file(element) {
            Err(cause) => Next::Broken {
                at: span.start,
                cause,
            },
            Ok(root_file) => {
                if root_file {
                    self.files.push(ReadFile {
                        span,
                        name: name(element),
                    });
                }
                Next::Read
            }
        }
    }

    fn close(&mut self, end: u64) -> Next {
        match self.open_below_root.checked_sub(1) {
            None => Next::Closed,
            Some(open) => {
                self.open_below_root = open;
                if open == 0
                    && let Some(OpenFile { start, name }) = self.file.take()
                {
                    self.files.push(ReadFile {
                        span: start..end,
                        name,
                    });
                }
                Next::Read
            }
        }
    }

    // A daemon takes an element named `file` in any letter case anywhere as a file, while a trim cuts only the root's own `<file>`s.
    fn is_root_file(&self, element: &BytesStart<'_>) -> Result<bool, Breakage> {
        let name = element.name();
        let local = name.local_name();
        match (
            local.as_ref().eq_ignore_ascii_case(FILE_ELEMENT),
            self.file.is_some(),
        ) {
            (false, _) => Ok(false),
            (true, true) => Err(Breakage::NestedFile),
            (true, false) => (self.open_below_root == 0
                && name.prefix().is_none()
                && local.as_ref() == FILE_ELEMENT)
                .then_some(true)
                .ok_or(Breakage::StrayFile),
        }
    }
}

enum Next {
    Read,
    Closed,
    Broken { at: u64, cause: Breakage },
}

fn trimmed(nzb: Bytes, files: &FileSelection) -> Result<Bytes, DownloadError> {
    match files {
        FileSelection::Whole => Ok(nzb),
        FileSelection::Only(wanted) => Nzb::parse(&nzb)
            .map_err(|unreadable| refused(&unreadable.to_string()))
            .and_then(|read| {
                read.keeping(wanted)
                    .ok_or_else(|| refused(MISSING_CHOSEN_FILE))
            }),
    }
}

fn refused(reason: &str) -> DownloadError {
    DownloadError::CopyRefused {
        reason: reason.to_owned(),
        fault: CopyFault::Release,
    }
}

fn root(reader: &mut Reader<&[u8]>, bom: u64) -> Result<Root, Unreadable> {
    let mut internal_subset_at = None;
    loop {
        let at = reader.buffer_position() + bom;
        match reader.read_event() {
            Ok(Event::Start(element)) => {
                break rooted(&element, Root::Open, internal_subset_at);
            }
            Ok(Event::Empty(element)) => {
                break rooted(&element, Root::Closed, internal_subset_at);
            }
            Ok(Event::DocType(declaration)) => {
                if declaration.contains(&INTERNAL_SUBSET_OPEN) {
                    internal_subset_at = Some(at);
                }
            }
            Ok(Event::Decl(_) | Event::PI(_) | Event::Comment(_)) => {}
            Ok(Event::Text(text)) if text.iter().all(u8::is_ascii_whitespace) => {}
            Ok(_) => break Err(Unreadable::NotAnNzb { cause: None }),
            Err(error) => break Err(Unreadable::NotAnNzb { cause: Some(error) }),
        }
    }
}

fn rooted(
    element: &BytesStart<'_>,
    root: Root,
    internal_subset_at: Option<u64>,
) -> Result<Root, Unreadable> {
    match (element.name() == QName(NZB_ROOT), internal_subset_at) {
        (false, _) => Err(Unreadable::NotAnNzb { cause: None }),
        (true, Some(at)) => Err(Unreadable::Malformed {
            at,
            cause: Breakage::InternalSubset,
        }),
        (true, None) => Ok(root),
    }
}

fn markup_detail(error: &XmlError) -> String {
    let text = error.to_string();
    let shown: String = text.chars().take(MARKUP_DETAIL_CHARS).collect();
    let cut = (shown.len() < text.len()).then_some(CUT_MARK);
    redact::log_excerpt(&shown.chars().chain(cut).collect::<String>())
}

fn is_predefined(reference: &BytesRef<'_>) -> bool {
    reference.is_char_ref()
        || str::from_utf8(reference).is_ok_and(|name| escape::resolve_xml_entity(name).is_some())
}

// Spans are offsets into the whole body, the `bom` bytes the reader never saw included.
fn children(reader: &mut Reader<&[u8]>, bom: u64) -> Result<Vec<ReadFile>, Unreadable> {
    let mut children = Children::default();
    loop {
        let start = reader.buffer_position() + bom;
        let next = match reader.read_event() {
            Ok(event) => children.read(event, start..reader.buffer_position() + bom),
            Err(error) => Next::Broken {
                at: reader.error_position() + bom,
                cause: Breakage::Markup(error),
            },
        };
        match next {
            Next::Read => {}
            Next::Closed => break Ok(children.files),
            Next::Broken { at, cause } => break Err(Unreadable::Malformed { at, cause }),
        }
    }
}

// quick-xml also skips a second leading byte-order mark uncounted, so each span is checked against the body before a trim may cut by it.
fn placed_in(body: &[u8], files: Vec<ReadFile>) -> Result<Vec<NzbFile>, Unreadable> {
    files
        .into_iter()
        .try_fold(Vec::new(), |mut placed: Vec<NzbFile>, file| {
            let after = placed.last().map_or(0, |last| last.span.end);
            usize::try_from(file.span.start)
                .ok()
                .zip(usize::try_from(file.span.end).ok())
                .map(|(start, end)| start..end)
                .filter(|span| after <= span.start && starts_a_file(body, span))
                .map(|span| {
                    placed.push(NzbFile {
                        span,
                        name: file.name,
                    });
                    placed
                })
                .ok_or(Unreadable::Malformed {
                    at: file.span.start,
                    cause: Breakage::Misplaced,
                })
        })
}

fn starts_a_file(body: &[u8], span: &Range<usize>) -> bool {
    body.get(span.clone())
        .and_then(|element| element.strip_prefix(TAG_OPEN))
        .is_some_and(|element| element.starts_with(FILE_ELEMENT))
}

fn name(file: &BytesStart<'_>) -> Option<String> {
    file.attributes()
        .collect::<Result<Vec<Attribute<'_>>, _>>()
        .ok()
        .and_then(|attributes| {
            attributes
                .into_iter()
                .find(|attribute| attribute.key == QName(SUBJECT_ATTRIBUTE))
        })
        .and_then(|subject| {
            str::from_utf8(&subject.value)
                .ok()
                .and_then(|raw| escape::unescape_with(raw, escape::resolve_xml_entity).ok())
                .and_then(|resolved| quoted_name(&resolved))
        })
}

fn quoted_name(subject: &str) -> Option<String> {
    subject
        .split_once(NAME_QUOTE)
        .and_then(|(_subject_head, rest)| rest.split_once(NAME_QUOTE))
        .map(|(name, _subject_tail)| name)
        .filter(|name| soulseek::is_bare_name(name) && !name.contains(char::is_control))
        .map(str::to_owned)
}

fn is_verification_file(name: &str) -> bool {
    name.rsplit_once(EXTENSION_SEPARATOR)
        .is_some_and(|(_stem, extension)| {
            VERIFICATION_EXTENSIONS
                .iter()
                .any(|verification| extension.eq_ignore_ascii_case(verification))
        })
}

#[cfg(test)]
mod test {
    use std::ops::Range;

    use bytes::Bytes;
    use url::Url;

    use crate::client::{CopyFault, DownloadError, FileSelection, ReleaseUrl, WantedFiles};

    use super::{NOT_AN_NZB, NZB_WITHOUT_CONTENT, Nzb, NzbUpload, Unreadable};

    const TITLE: &str = "Example.Show.S01.1080p.WEB-DL.H264-GRP";
    const NAMED_FLAC_ALBUM: &[u8] = include_bytes!("../tests/fixtures/nzb/named-flac-album.nzb");
    const RAR_SET: &[u8] = include_bytes!("../tests/fixtures/nzb/rar-set.nzb");
    const OBFUSCATED: &[u8] = include_bytes!("../tests/fixtures/nzb/obfuscated.nzb");
    const TV_PACK: &[u8] = include_bytes!("../tests/fixtures/nzb/tv-pack.nzb");
    const CAPTURED_NZBS: [&[u8]; 4] = [
        include_bytes!("../tests/fixtures/nzb/Cider.Good.Movie.2024.1080p.WEB-DL.x264-GRP.nzb"),
        include_bytes!("../tests/fixtures/nzb/Cider.Missing.Movie.2024.1080p.WEB-DL.x264-GRP.nzb"),
        include_bytes!("../tests/fixtures/nzb/Cider.Pack.Show.S01.1080p.WEB-DL.x264-GRP.nzb"),
        include_bytes!("../tests/fixtures/nzb/Cider.Slow.Show.S01E01.1080p.WEB-DL.x264-GRP.nzb"),
    ];
    const FLAC_FILES: [&str; 18] = [
        "01 - Example Artist - Morning Tide.flac",
        "02 - Example Artist - Glass Harbour.flac",
        "03 - Example Artist - Paper Lanterns.flac",
        "04 - Example Artist - Salt & Iron.flac",
        "05 - Example Artist - Low Orbit.flac",
        "06 - Example Artist - The Long Field.flac",
        "07 - Example Artist - Copper Sky.flac",
        "08 - Example Artist - Night Ferry.flac",
        "09 - Example Artist - Stillwater.flac",
        "10 - Example Artist - Wire and Wind.flac",
        "11 - Example Artist - Lighthouse Keeper.flac",
        "12 - Example Artist - Ashfall.flac",
        "13 - Example Artist - Northbound.flac",
        "14 - Example Artist - Home Again.flac",
        "Example Artist - Example Album.nfo",
        "Example Artist - Example Album.sfv",
        "Example Artist - Example Album.par2",
        "Example Artist - Example Album.vol00+01.par2",
    ];
    const TV_FILES: [&str; 13] = [
        "Example.Show.S01E01.1080p.WEB-DL.H264-GRP.mkv",
        "Example.Show.S01E02.1080p.WEB-DL.H264-GRP.mkv",
        "Example.Show.S01E03.1080p.WEB-DL.H264-GRP.mkv",
        "Example.Show.S01E04.1080p.WEB-DL.H264-GRP.mkv",
        "Example.Show.S01E05.1080p.WEB-DL.H264-GRP.mkv",
        "Example.Show.S01E06.1080p.WEB-DL.H264-GRP.mkv",
        "Example.Show.S01E07.1080p.WEB-DL.H264-GRP.mkv",
        "Example.Show.S01E08.1080p.WEB-DL.H264-GRP.mkv",
        "Example.Show.S01E09.1080p.WEB-DL.H264-GRP.mkv",
        "Example.Show.S01E10.1080p.WEB-DL.H264-GRP.mkv",
        "Example.Show.S01.1080p.WEB-DL.H264-GRP.par2",
        "Example.Show.S01.1080p.WEB-DL.H264-GRP.vol00+01.PAR2",
        "Example.Show.S01.1080p.WEB-DL.H264-GRP.vol01+02.par2",
    ];

    #[test]
    fn keeping_two_tracks_of_a_named_flac_post_keeps_their_files_and_no_par2() {
        let kept = [FLAC_FILES[1], FLAC_FILES[3]];
        let trimmed = trimmed(NAMED_FLAC_ALBUM, &kept);

        assert_eq!(
            (
                without(NAMED_FLAC_ALBUM, &others(&FLAC_FILES, &kept)),
                Some(false)
            ),
            (
                trimmed.as_deref().map(<[u8]>::to_vec),
                trimmed.map(|nzb| find(&nzb, b".par2", 0).is_some()),
            ),
            "the two tracks' files stay byte for byte, every other file and every par2 goes",
        );
    }

    #[test]
    fn keeping_a_file_of_a_rar_set_is_refused() {
        assert_eq!(
            (true, None),
            (
                Nzb::parse(RAR_SET).is_ok(),
                trimmed(RAR_SET, &["example.show.s02e03.1080p.mkv"]),
            ),
            "a RAR set lists no file the archive holds",
        );
    }

    #[test]
    fn keeping_a_file_of_an_obfuscated_post_is_refused() {
        assert_eq!(
            (true, None),
            (
                Nzb::parse(OBFUSCATED).is_ok(),
                trimmed(
                    OBFUSCATED,
                    &["Example.Show.S01E01.1080p.WEB-DL.H264-GRP.mkv"]
                ),
            ),
            "an obfuscated post lists no file by its real name",
        );
    }

    #[test]
    fn keeping_two_episodes_of_a_tv_pack_drops_the_others_and_every_par2() {
        let kept = [TV_FILES[1], TV_FILES[4]];

        assert_eq!(
            (without(TV_PACK, &others(&TV_FILES, &kept)), None),
            (
                trimmed(TV_PACK, &kept).map(|nzb| nzb.to_vec()),
                trimmed(TV_PACK, &[TV_FILES[1], TV_FILES[10]]),
            ),
            "two episodes keep their files alone; a wanted par2 refuses the trim",
        );
    }

    #[test]
    fn file_names_are_the_quoted_names_a_trim_can_keep() {
        let names: Vec<String> = Nzb::parse(NAMED_FLAC_ALBUM)
            .map(|nzb| nzb.file_names().map(str::to_owned).collect())
            .unwrap_or_default();

        assert_eq!(
            FLAC_FILES[..15].to_vec(),
            names,
            "the fourteen tracks and the .nfo, never a .par2, a volume or the .sfv",
        );
    }

    #[test]
    fn a_trim_drops_every_sfv_too() {
        let sfv = FLAC_FILES[15];

        assert_eq!(
            (None, Some(false)),
            (
                trimmed(NAMED_FLAC_ALBUM, &[FLAC_FILES[0], sfv]),
                trimmed(NAMED_FLAC_ALBUM, &[FLAC_FILES[0]])
                    .map(|nzb| find(&nzb, b".sfv", 0).is_some()),
            ),
            "a wanted .sfv refuses the trim as a wanted .par2 does, and no trim keeps one",
        );
    }

    #[test]
    fn a_trimmed_nzb_keeps_its_head_and_kept_files_byte_for_byte() {
        let kept = [FLAC_FILES[0], FLAC_FILES[6], FLAC_FILES[13]];
        let trimmed = trimmed(NAMED_FLAC_ALBUM, &kept).unwrap_or_default();
        let head = find(NAMED_FLAC_ALBUM, b"<file", 0).map(|start| &NAMED_FLAC_ALBUM[..start]);

        assert_eq!(
            (
                FLAC_FILES.map(|name| kept.contains(&name)).to_vec(),
                Some(true),
            ),
            (
                named(&trimmed, &FLAC_FILES),
                head.map(|head| trimmed.starts_with(head)),
            ),
            "the trimmed NZB reads back naming exactly the kept files behind the same head",
        );
    }

    #[test]
    fn a_wanted_name_the_nzb_lacks_refuses_the_trim() {
        assert_eq!(
            None,
            trimmed(
                NAMED_FLAC_ALBUM,
                &[FLAC_FILES[0], "15 - Example Artist - Hidden Track.flac"],
            ),
            "one chosen file the NZB lacks refuses the trim, though another is listed",
        );
    }

    #[test]
    fn a_subject_with_a_character_reference_names_its_file() {
        let body = nzb_of(&[
            "subject=\"[1/3] - &quot;a.mkv&quot; yEnc (1/1)\"",
            "subject=\"[2/3] - &#34;b.mkv&#34; yEnc (1/1)\"",
            "subject=\"[3/3] - &#x22;c&#x2E;mkv&#x22; yEnc (1/1)\"",
        ]);

        assert_eq!(
            vec![true; 3],
            named(&body, &["a.mkv", "b.mkv", "c.mkv"]),
            "&quot;, &#34; and &#x22; each quote the name",
        );
    }

    #[test]
    fn a_subject_with_an_unknown_entity_names_no_file() {
        let body = nzb_of(&[
            "subject=\"[1/3] - &quot;caf&eacute;.flac&quot; yEnc (1/1)\"",
            "subject=\"[2/3] - &quot;&foo;.flac&quot; yEnc (1/1)\"",
            "subject=\"[3/3] - &quot;ok.flac&quot; yEnc (1/1)\"",
        ]);

        assert_eq!(
            vec![false, false, false, false, true],
            named(
                &body,
                &[
                    "café.flac",
                    "caf&eacute;.flac",
                    "&foo;.flac",
                    ".flac",
                    "ok.flac"
                ],
            ),
            "an entity outside XML's five names no file, and the NZB still reads",
        );
    }

    #[test]
    fn a_doctype_entity_is_never_expanded() {
        let body = br#"<?xml version="1.0"?>
<!DOCTYPE nzb [
 <!ENTITY lol "lol">
 <!ENTITY lol1 "&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;">
 <!ENTITY lol2 "&lol1;&lol1;&lol1;&lol1;&lol1;&lol1;&lol1;&lol1;&lol1;&lol1;">
 <!ENTITY lol3 "&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;">
 <!ENTITY lol4 "&lol3;&lol3;&lol3;&lol3;&lol3;&lol3;&lol3;&lol3;&lol3;&lol3;">
 <!ENTITY lol5 "&lol4;&lol4;&lol4;&lol4;&lol4;&lol4;&lol4;&lol4;&lol4;&lol4;">
 <!ENTITY lol6 "&lol5;&lol5;&lol5;&lol5;&lol5;&lol5;&lol5;&lol5;&lol5;&lol5;">
 <!ENTITY lol7 "&lol6;&lol6;&lol6;&lol6;&lol6;&lol6;&lol6;&lol6;&lol6;&lol6;">
 <!ENTITY lol8 "&lol7;&lol7;&lol7;&lol7;&lol7;&lol7;&lol7;&lol7;&lol7;&lol7;">
 <!ENTITY lol9 "&lol8;&lol8;&lol8;&lol8;&lol8;&lol8;&lol8;&lol8;&lol8;&lol8;">
]>
<nzb><file subject="&quot;&lol9;.mkv&quot;"><segments/></file><file subject="&quot;ok.mkv&quot;"><segments/></file></nzb>"#;

        assert_eq!(
            ("malformed", vec![false, false]),
            (verdict(body), named(body, &["&lol9;.mkv", "ok.mkv"])),
            "a document type declaring entities is refused before any is read, let alone expanded",
        );
    }

    #[test]
    fn a_file_element_the_trim_does_not_see_refuses_the_trim() {
        let only = FileSelection::Only(WantedFiles::one("a.mkv".to_owned()));
        let bodies: [&'static [u8]; 2] = [
            b"<nzb><file subject=\"&quot;a.mkv&quot;\"><segments><segment bytes=\"1\" number=\"1\">a@x</segment></segments></file>\
<FILE subject=\"&quot;b.mkv&quot;\"><segments><segment bytes=\"1\" number=\"1\">b@x</segment></segments></FILE></nzb>",
            b"<!DOCTYPE nzb [<!ENTITY b \"<file subject='b.mkv'><segments><segment bytes='1' number='1'>b@x</segment></segments></file>\">]>\
<nzb><file subject=\"&quot;a.mkv&quot;\"><segments><segment bytes=\"1\" number=\"1\">a@x</segment></segments></file>&b;</nzb>",
        ];

        assert_eq!(
            vec![true; bodies.len()],
            bodies
                .iter()
                .map(|body| matches!(
                    nzb_link(Some(body)).map(|release| NzbUpload::of(release, TITLE, &only)),
                    Some(Err(DownloadError::CopyRefused { .. }))
                ))
                .collect::<Vec<_>>(),
            "a trim to a.mkv is refused when a daemon would also find b.mkv",
        );
    }

    #[test]
    fn an_entity_reference_other_than_xml_s_five_in_the_body_is_malformed() {
        let bodies: [&[u8]; 3] = [
            b"<nzb><head><meta type=\"title\">Caf&eacute;</meta></head></nzb>",
            b"<nzb><head><meta type=\"title\">Salt &amp; Iron &#38; &#x26;</meta></head></nzb>",
            b"<nzb><head><meta type=\"title\">x</meta></head></nzb>",
        ];

        assert_eq!(
            vec!["malformed", "an NZB", "an NZB"],
            bodies.iter().map(|body| verdict(body)).collect::<Vec<_>>(),
            "only XML's five entities and character references may appear in the body",
        );
    }

    #[test]
    fn a_file_inside_a_file_is_not_an_nzb() {
        assert_eq!(
            "malformed",
            verdict(
                b"<nzb><file subject=\"&quot;a.mkv&quot;\"><file subject=\"&quot;b.mkv&quot;\"></file></file></nzb>"
            ),
            "a file nested in a file breaks the NZB",
        );
    }

    #[test]
    fn a_file_element_off_the_root_prefixed_or_in_capitals_is_malformed() {
        let bodies: [&[u8]; 5] = [
            b"<nzb><head><file subject=\"&quot;a.mkv&quot;\"/></head></nzb>",
            b"<nzb><group><file subject=\"&quot;a.mkv&quot;\"><segments/></file></group></nzb>",
            b"<nzb xmlns:n=\"urn:x\"><n:file subject=\"&quot;a.mkv&quot;\"><segments/></n:file></nzb>",
            b"<nzb><FILE subject=\"&quot;a.mkv&quot;\"><segments/></FILE></nzb>",
            b"<nzb><File subject=\"&quot;a.mkv&quot;\"/></nzb>",
        ];

        assert_eq!(
            vec!["malformed"; bodies.len()],
            bodies.iter().map(|body| verdict(body)).collect::<Vec<_>>(),
            "a file element a trim would not see is refused, so none survives a trim",
        );
    }

    #[test]
    fn a_quoted_name_with_a_separator_names_no_file() {
        let names = [
            "../x.flac",
            "a/b.flac",
            "a\\b.flac",
            "..",
            "a\u{9}b.flac",
            "",
        ];
        let body = nzb_of(&[
            "subject=\"&quot;../x.flac&quot;\"",
            "subject=\"&quot;a/b.flac&quot;\"",
            "subject=\"&quot;a\\b.flac&quot;\"",
            "subject=\"&quot;..&quot;\"",
            "subject=\"&quot;a&#9;b.flac&quot;\"",
            "subject=\"&quot;&quot;\"",
        ]);

        assert_eq!(
            vec![false; names.len()],
            named(&body, &names),
            "a separator, a dot path, a control character or nothing quoted names no file",
        );
    }

    #[test]
    fn a_byte_order_marked_crlf_nzb_trims_to_one_file() {
        let body = b"\xEF\xBB\xBF<?xml version=\"1.0\" encoding=\"utf-8\"?>\r\n\
<!DOCTYPE nzb PUBLIC \"-//newzBin//DTD NZB 1.1//EN\" \"http://www.newzbin.com/DTD/nzb/nzb-1.1.dtd\">\r\n\
<nzb xmlns=\"http://www.newzbin.com/DTD/2003/nzb\">\r\n\
<head><meta type=\"title\">Example</meta></head>\r\n\
<file poster=\"p@example.invalid\" subject=\"[1/2] - &quot;a.mkv&quot; yEnc (1/1)\">\r\n\
<groups><group>alt.binaries.test</group></groups>\r\n\
<segments><segment bytes=\"1\" number=\"1\">a@news.example.invalid</segment></segments>\r\n\
</file>\r\n\
<file poster=\"p@example.invalid\" subject=\"[2/2] - &quot;b.mkv&quot; yEnc (1/1)\">\r\n\
<groups><group>alt.binaries.test</group></groups>\r\n\
<segments><segment bytes=\"1\" number=\"1\">b@news.example.invalid</segment></segments>\r\n\
</file>\r\n\
</nzb>\r\n";

        assert_eq!(
            (without(body, &["b.mkv"]), without(body, &["a.mkv"])),
            (
                trimmed(body, &["a.mkv"]).map(|nzb| nzb.to_vec()),
                trimmed(body, &["b.mkv"]).map(|nzb| nzb.to_vec()),
            ),
            "each trim removes exactly the other file's element, past the byte-order mark",
        );
    }

    #[test]
    fn a_body_behind_two_byte_order_marks_is_malformed() {
        let body = b"\xEF\xBB\xBF\xEF\xBB\xBF<nzb>\n<file subject=\"&quot;a.mkv&quot;\"><segments/></file>\n\
<file subject=\"&quot;b.mkv&quot;\"><segments/></file>\n</nzb>\n";

        assert_eq!(
            ("malformed", None),
            (verdict(body), trimmed(body, &["a.mkv"])),
            "a second byte-order mark would shift every span, so the body is refused, never cut",
        );
    }

    #[test]
    fn two_files_of_one_name_are_both_kept() {
        let body = nzb_of(&[
            "subject=\"&quot;a.mkv&quot;\"",
            "subject=\"&quot;b.mkv&quot;\"",
            "subject=\"&quot;a.mkv&quot; again\"",
        ]);

        assert_eq!(
            Some(2),
            trimmed(&body, &["a.mkv"]).map(|nzb| count(&nzb, b"<file")),
            "both files quoting a.mkv stay",
        );
    }

    #[test]
    fn an_attribute_error_on_one_file_names_no_file_and_keeps_the_parse() {
        let body = nzb_of(&[
            "subject=\"&quot;a.mkv&quot;\" subject=\"&quot;a.mkv&quot;\"",
            "subject=&quot;b.mkv&quot;",
            "subject=\"&quot;ok.mkv&quot;\"",
        ]);

        assert_eq!(
            vec![false, false, true],
            named(&body, &["a.mkv", "b.mkv", "ok.mkv"]),
            "a duplicated or unquoted attribute names no file; the next file still reads",
        );
    }

    #[test]
    fn an_nzb_with_no_files_parses() {
        let bodies: [&[u8]; 3] = [
            b"<nzb/>",
            b"<?xml version=\"1.0\"?><nzb></nzb>",
            b"<nzb></nzb>unread <trailing",
        ];

        assert_eq!(
            vec![(true, None); 3],
            bodies
                .iter()
                .map(|body| (Nzb::parse(body).is_ok(), trimmed(body, &["a.mkv"])))
                .collect::<Vec<_>>(),
            "an NZB of no files reads, and no trim of it succeeds",
        );
    }

    #[test]
    fn a_dangling_ampersand_never_fails_the_parse() {
        let body = b"<nzb><head><meta type=\"title\">Salt & Iron</meta></head>\
<file subject=\"&quot;Salt & Iron.flac&quot;\"><segments><segment>s&1@news.example.invalid</segment></segments></file>\
<file subject=\"&quot;ok.flac&quot;\"><segments/></file></nzb>";

        assert_eq!(
            vec![false, true],
            named(body, &["Salt & Iron.flac", "ok.flac"]),
            "a subject with a lone ampersand names no file; the NZB still reads",
        );
    }

    #[test]
    fn markup_broken_after_the_root_is_malformed_and_a_body_with_another_root_is_not_an_nzb() {
        let bodies: [&[u8]; 5] = [
            b"<nzb><file subject=\"x\">",
            b"<nzb></nzbx>",
            b"<nzb><file></nzb>",
            b"<html><nzb></nzb></html>",
            b"",
        ];

        assert_eq!(
            vec![
                "malformed",
                "malformed",
                "malformed",
                "not an NZB",
                "not an NZB"
            ],
            bodies.iter().map(|body| verdict(body)).collect::<Vec<_>>(),
            "only a body rooted at <nzb> is malformed",
        );
    }

    #[test]
    fn a_malformed_nzb_names_what_breaks_and_where() {
        let bodies: [&[u8]; 3] = [
            b"<nzb><file subject=\"x\">",
            b"<nzb></nzbx>",
            b"<nzb><head><file/></head></nzb>",
        ];

        assert_eq!(
            vec![
                "the NZB breaks at byte 23: it ends before </nzb>",
                "the NZB breaks at byte 5: its markup does not read (ill-formed document: \
                 expected `</nzb>`, but `</nzbx>` was found)",
                "the NZB breaks at byte 11: a file element is not a lowercase, unprefixed child \
                 of <nzb>",
            ],
            bodies
                .iter()
                .map(|body| Nzb::parse(body)
                    .map_or_else(|unreadable| unreadable.to_string(), |_nzb| String::new()))
                .collect::<Vec<_>>(),
            "each refusal names what breaks and its byte offset",
        );
    }

    #[test]
    fn a_malformed_nzb_s_refusal_reason_stays_bounded() {
        let name = "a".repeat(1 << 20);
        let bodies = [format!("<nzb><{name}></nzb>"), format!("<nzb></{name}>")];

        let reasons: Vec<(usize, bool)> = bodies
            .iter()
            .map(|body| match Nzb::parse(body.as_bytes()) {
                Err(malformed @ Unreadable::Malformed { .. }) => {
                    let reason = malformed.to_string();
                    (reason.chars().count(), reason.contains('…'))
                }
                Err(Unreadable::NotAnNzb { .. }) | Ok(_) => (usize::MAX, false),
            })
            .collect();

        assert!(
            reasons
                .iter()
                .all(|(length, marked)| *length <= 512 && *marked),
            "a 1 MiB element name in an indexer's NZB gives refusal reasons of (characters, cut \
             marked) {reasons:?}, not at most 512 characters with the cut marked",
        );
    }

    #[test]
    fn parse_accepts_the_captured_nzbs() {
        let bom_prefixed = [b"\xEF\xBB\xBF".as_slice(), CAPTURED_NZBS[0]].concat();
        let bodies = [
            CAPTURED_NZBS[0],
            CAPTURED_NZBS[1],
            CAPTURED_NZBS[2],
            CAPTURED_NZBS[3],
            bom_prefixed.as_slice(),
        ];

        assert_eq!(
            vec![true; bodies.len()],
            bodies
                .iter()
                .map(|body| Nzb::parse(body).is_ok())
                .collect::<Vec<_>>(),
            "each captured NZB reads, behind a UTF-8 byte-order mark too",
        );
    }

    #[test]
    fn parse_refuses_other_bodies() {
        let refused: [&[u8]; 6] = [
            include_bytes!("../tests/fixtures/nzb/bad.nzb"),
            b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<error code=\"100\" description=\"Incorrect user credentials\"/>",
            b"<!doctype html><html><body><nzb></nzb></body></html>",
            b"d8:announce3:foo4:infod6:lengthi1e4:name1:xee",
            b"",
            b"<?xml version=\"1.0\"?><nzbfoo></nzbfoo>",
        ];

        assert_eq!(
            vec!["not an NZB"; refused.len()],
            refused.iter().map(|body| verdict(body)).collect::<Vec<_>>(),
            "plain text, a newznab error, an HTML page, a torrent, an empty body and a root \
             merely starting with nzb are not NZBs",
        );
    }

    #[test]
    fn a_whole_upload_is_the_fetched_nzb_unread() {
        let broken = b"<nzb><file subject=\"&quot;a.mkv&quot;\">";

        assert!(
            matches!(
                nzb_link(Some(broken))
                    .map(|release| NzbUpload::of(release, TITLE, &FileSelection::Whole)),
                Some(Ok(upload)) if upload.nzb.as_ref() == broken
            ),
            "a whole upload is the fetched bytes, even an NZB that does not read",
        );
    }

    #[test]
    fn an_upload_of_an_nzb_link_without_its_bytes_or_of_another_release_is_rejected() {
        let releases = [
            (nzb_link(None), NZB_WITHOUT_CONTENT),
            (
                Some(ReleaseUrl::Magnet("magnet:?xt=urn:btih:x".to_owned())),
                NOT_AN_NZB,
            ),
            (
                Some(ReleaseUrl::PeerFolder {
                    peer: "peer".to_owned(),
                    remote_dir: "Album".to_owned(),
                }),
                NOT_AN_NZB,
            ),
        ];

        for (release, expected) in releases {
            assert!(
                matches!(
                    release.map(|release| NzbUpload::of(release, TITLE, &FileSelection::Whole)),
                    Some(Err(DownloadError::Rejected { reason })) if reason == expected
                ),
                "rejected as {expected:?}",
            );
        }
    }

    #[test]
    fn an_only_upload_of_an_nzb_that_does_not_read_or_lacks_the_file_refuses_the_copy() {
        let only = FileSelection::Only(WantedFiles::one("a.mkv".to_owned()));
        let bodies: [&'static [u8]; 2] = [b"<nzb><file subject=\"&quot;a.mkv&quot;\">", b"<nzb/>"];

        for body in bodies {
            assert!(
                matches!(
                    nzb_link(Some(body)).map(|release| NzbUpload::of(release, TITLE, &only)),
                    Some(Err(DownloadError::CopyRefused {
                        fault: CopyFault::Release,
                        ..
                    }))
                ),
                "the copy is refused as the release's fault",
            );
        }
    }

    fn nzb_link(content: Option<&'static [u8]>) -> Option<ReleaseUrl> {
        Url::parse("https://indexer.example.invalid/getnzb/1.nzb")
            .ok()
            .map(|url| ReleaseUrl::NzbFile {
                url,
                content: content.map(Bytes::from_static),
            })
    }

    fn verdict(body: &[u8]) -> &'static str {
        match Nzb::parse(body) {
            Ok(_nzb) => "an NZB",
            Err(Unreadable::NotAnNzb { .. }) => "not an NZB",
            Err(Unreadable::Malformed { .. }) => "malformed",
        }
    }

    fn trimmed(body: &[u8], names: &[&str]) -> Option<Bytes> {
        WantedFiles::new(names.iter().map(|name| (*name).to_owned()).collect())
            .and_then(|wanted| Nzb::parse(body).ok().and_then(|nzb| nzb.keeping(&wanted)))
    }

    fn named(body: &[u8], names: &[&str]) -> Vec<bool> {
        names
            .iter()
            .map(|name| trimmed(body, &[name]).is_some())
            .collect()
    }

    fn others<'name>(all: &[&'name str], kept: &[&str]) -> Vec<&'name str> {
        all.iter()
            .copied()
            .filter(|name| !kept.contains(name))
            .collect()
    }

    fn without(body: &[u8], names: &[&str]) -> Option<Vec<u8>> {
        names
            .iter()
            .map(|name| file_span(body, name))
            .collect::<Option<Vec<_>>>()
            .map(|mut spans| {
                spans.sort_by_key(|span| span.start);
                let (mut kept, tail) =
                    spans
                        .iter()
                        .fold((Vec::new(), 0), |(mut kept, from), span| {
                            kept.extend_from_slice(&body[from..span.start]);
                            (kept, span.end)
                        });
                kept.extend_from_slice(&body[tail..]);
                kept
            })
    }

    fn file_span(body: &[u8], name: &str) -> Option<Range<usize>> {
        let quoted = format!("&quot;{}&quot;", name.replace('&', "&amp;"));
        find(body, quoted.as_bytes(), 0).and_then(|at| {
            body[..at]
                .windows(b"<file".len())
                .rposition(|window| window == b"<file")
                .zip(find(body, b"</file>", at))
                .map(|(start, end)| start..end + b"</file>".len())
        })
    }

    fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
        haystack
            .get(from..)
            .and_then(|rest| {
                rest.windows(needle.len())
                    .position(|window| window == needle)
            })
            .map(|at| from + at)
    }

    fn count(haystack: &[u8], needle: &[u8]) -> usize {
        haystack
            .windows(needle.len())
            .filter(|window| *window == needle)
            .count()
    }

    fn nzb_of(attributes: &[&str]) -> Vec<u8> {
        let files = attributes
            .iter()
            .map(|attributes| {
                format!(
                    "<file poster=\"p@example.invalid\" {attributes}><segments>\
                     <segment bytes=\"1\" number=\"1\">s@news.example.invalid</segment>\
                     </segments></file>"
                )
            })
            .collect::<Vec<_>>()
            .concat();
        format!("<?xml version=\"1.0\"?><nzb>{files}</nzb>").into_bytes()
    }
}
