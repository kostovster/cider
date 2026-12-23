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
mod test;
