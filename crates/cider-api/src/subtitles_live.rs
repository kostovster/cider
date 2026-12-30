//! What cider's making of subtitles says of itself: how far the library's
//! videos have them, what is in the making and whether the models answer.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use cider_common::error::CiderError;
use cider_core::SubtitleLanguage;
use cider_storage::{LanguageCount, Storage};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use utoipa::ToSchema;

use crate::library_media::LibraryMediaView;

/// A language cider makes subtitles in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SubtitleLanguageView {
    /// English.
    En,
    /// Spanish.
    Es,
    /// German.
    De,
    /// Bulgarian.
    Bg,
}

impl From<SubtitleLanguage> for SubtitleLanguageView {
    fn from(language: SubtitleLanguage) -> Self {
        match language {
            SubtitleLanguage::English => Self::En,
            SubtitleLanguage::Spanish => Self::Es,
            SubtitleLanguage::German => Self::De,
            SubtitleLanguage::Bulgarian => Self::Bg,
        }
    }
}

impl From<SubtitleLanguageView> for SubtitleLanguage {
    fn from(language: SubtitleLanguageView) -> Self {
        match language {
            SubtitleLanguageView::En => Self::English,
            SubtitleLanguageView::Es => Self::Spanish,
            SubtitleLanguageView::De => Self::German,
            SubtitleLanguageView::Bg => Self::Bulgarian,
        }
    }
}

/// How far the library's videos have subtitles, and what is in the making.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SubtitlesView {
    /// Whether `ffmpeg` or `ffprobe` is not on this machine; nothing is read or
    /// made until both are.
    pub tools_missing: bool,
    /// The movie and episode files of the library.
    pub videos: u32,
    /// Of them, the ones cider looked at, a look that failed included.
    pub looked: u32,
    /// Every language once, whether it is chosen or not.
    pub languages: Vec<SubtitleLanguageCountView>,
    /// The subtitle files cider made that stand beside them.
    pub made: u32,
    /// Whether the models answered when last asked; `null` while nothing is
    /// known of the saved address.
    #[schema(required = true)]
    pub models: Option<SubtitleModelsView>,
    /// What is in the making; `null` while nothing is.
    #[schema(required = true)]
    pub now: Option<SubtitlesNow>,
}

impl SubtitlesView {
    /// The counts in `storage` with what `live` holds.
    ///
    /// # Errors
    /// The [`CiderError`] of a failed read of the counts.
    pub async fn read(storage: &Storage, live: &SubtitlesLive) -> Result<Self, CiderError> {
        let counts = storage.subtitle_work().counts().await?;
        let AtWork {
            tools_missing,
            models,
            now,
        } = live.at_work().clone();
        Ok(Self {
            tools_missing,
            videos: counts.videos,
            looked: counts.looked,
            languages: counts.languages.into_iter().map(Into::into).collect(),
            made: counts.made,
            models,
            now,
        })
    }
}

/// How many of the videos looked at lack one language.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SubtitleLanguageCountView {
    pub language: SubtitleLanguageView,
    pub lacking: u32,
    /// Of them, the ones with an English text to translate.
    pub from_text: u32,
    /// Of them, the ones whose English is in the sound alone.
    pub from_sound: u32,
}

impl From<LanguageCount> for SubtitleLanguageCountView {
    fn from(count: LanguageCount) -> Self {
        Self {
            language: count.language.into(),
            lacking: count.lacking,
            from_text: count.from_text,
            from_sound: count.from_sound,
        }
    }
}

/// Whether the models answered when last asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SubtitleModelsView {
    Answering,
    NotAnswering {
        /// When the first unanswered request was made, Unix seconds.
        since: i64,
        /// Why, as a sentence for the operator.
        reason: String,
    },
}

/// The title whose subtitles are in the making.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SubtitlesNow {
    pub media_type: LibraryMediaView,
    /// A movie's title, or a series' with the episode's number.
    pub title: String,
    pub stage: SubtitleStageView,
}

/// What is done for the title in the making.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "stage", rename_all = "snake_case")]
pub enum SubtitleStageView {
    /// Its English text is taken out and read.
    Reading,
    /// Its English is written down from its sound.
    Listening,
    Translating {
        language: SubtitleLanguageView,
        /// Lines translated so far.
        done: usize,
        /// Lines in all.
        total: usize,
    },
}

/// What the making of subtitles last said of itself, the wish that it goes on at
/// once and the word that its settings were saved. Clones share all three.
#[derive(Debug, Clone, Default)]
pub struct SubtitlesLive {
    at_work: Arc<Mutex<AtWork>>,
    wanted: Arc<Notify>,
    saved: Arc<Notify>,
}

#[derive(Debug, Clone, Default)]
struct AtWork {
    tools_missing: bool,
    models: Option<SubtitleModelsView>,
    now: Option<SubtitlesNow>,
}

impl SubtitlesLive {
    /// Ask for the work to go on at once. Wishes made before anyone waits for
    /// one collapse into one.
    pub fn wake(&self) {
        self.wanted.notify_one();
    }

    /// Wait until the work is asked to go on.
    pub async fn woken(&self) {
        self.wanted.notified().await;
    }

    /// Say that the settings were saved, so what is done by the ones before them
    /// ends. Words given before anyone waits for one collapse into one.
    pub fn settings_saved(&self) {
        self.saved.notify_one();
    }

    /// Wait until the settings are saved.
    pub async fn saved(&self) {
        self.saved.notified().await;
    }

    /// Record whether `ffmpeg` or `ffprobe` is not on this machine.
    pub fn set_tools_missing(&self, missing: bool) {
        self.at_work().tools_missing = missing;
    }

    /// Record what is in the making, or `None` once nothing is.
    pub fn set_now(&self, now: Option<SubtitlesNow>) {
        self.at_work().now = now;
    }

    /// Record that the models answered at `now`, or why they did not, as a
    /// sentence for the operator. A silence counts from its first moment.
    pub fn note_models(&self, answer: Result<(), String>, now: Timestamp) {
        let mut at_work = self.at_work();
        let models = match answer {
            Ok(()) => SubtitleModelsView::Answering,
            Err(reason) => SubtitleModelsView::NotAnswering {
                since: match at_work.models {
                    Some(SubtitleModelsView::NotAnswering { since, .. }) => since,
                    Some(SubtitleModelsView::Answering) | None => now.as_second(),
                },
                reason,
            },
        };
        at_work.models = Some(models);
    }

    /// Forget whether the models answered: nothing is known of a new address.
    pub fn forget_models(&self) {
        self.at_work().models = None;
    }

    /// Whether the models answered when last asked; `None` while nothing is
    /// known of the saved address.
    #[must_use]
    pub fn models(&self) -> Option<SubtitleModelsView> {
        self.at_work().models.clone()
    }

    fn at_work(&self) -> MutexGuard<'_, AtWork> {
        self.at_work.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod test {
    use cider_core::SubtitleLanguage;
    use futures_util::FutureExt as _;
    use jiff::Timestamp;
    use serde_json::Value;

    use super::{SubtitleLanguageView, SubtitleModelsView, SubtitlesLive};

    #[test]
    fn every_language_is_served_as_its_code_and_comes_back_as_itself() {
        assert_eq!(
            SubtitleLanguage::ALL.map(|language| (language, Value::from(language.code()))),
            SubtitleLanguage::ALL.map(|language| {
                let view = SubtitleLanguageView::from(language);
                (
                    SubtitleLanguage::from(view),
                    serde_json::to_value(view).expect("a language serialises"),
                )
            }),
        );
    }

    #[test]
    fn a_silence_counts_from_its_first_moment_with_its_latest_reason() {
        let live = SubtitlesLive::default();
        let clone = live.clone();
        live.note_models(Err("busy".to_owned()), at(100));
        clone.note_models(Err("gone".to_owned()), at(160));
        let silent = live.models();
        live.note_models(Ok(()), at(200));
        let answering = live.models();
        live.note_models(Err("busy".to_owned()), at(300));
        let silent_again = live.models();
        live.forget_models();

        assert_eq!(
            [
                Some(not_answering(100, "gone")),
                Some(SubtitleModelsView::Answering),
                Some(not_answering(300, "busy")),
                None,
            ],
            [silent, answering, silent_again, live.models()],
        );
    }

    #[test]
    fn a_wake_before_the_wait_still_wakes_it_once() {
        let live = SubtitlesLive::default();
        let clone = live.clone();
        live.wake();
        clone.wake();

        assert_eq!(
            (Some(()), None),
            (live.woken().now_or_never(), live.woken().now_or_never()),
        );
    }

    #[test]
    fn a_save_and_a_visit_are_told_apart() {
        let live = SubtitlesLive::default();
        let clone = live.clone();
        live.wake();
        let after_a_visit = clone.saved().now_or_never();
        live.settings_saved();

        assert_eq!(
            (None, Some(()), None, Some(())),
            (
                after_a_visit,
                clone.saved().now_or_never(),
                clone.saved().now_or_never(),
                clone.woken().now_or_never(),
            ),
        );
    }

    fn at(second: i64) -> Timestamp {
        Timestamp::from_second(second).expect("a second of the epoch")
    }

    fn not_answering(since: i64, reason: &str) -> SubtitleModelsView {
        SubtitleModelsView::NotAnswering {
            since,
            reason: reason.to_owned(),
        }
    }
}
