//! The making of subtitles for the library's videos, one title at a time.

use std::error::Error;
use std::iter;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use cider_api::{EventHub, SubtitlesLive, SubtitlesView};
use cider_common::redact;
use cider_common::settings_validation::EgressPolicy;
use cider_core::MediaType;
use cider_import::AdoptionLock;
use cider_import::subtitles::MediaTools;
use cider_mediaserver::{DEFAULT_REFRESH_TIMEOUT, LibraryNotifier};
use cider_metadata::tmdb::TmdbProvider;
use cider_storage::{Storage, StorageError, SubtitleSettings, WorkOrder};
use jiff::Timestamp;
use tokio::sync::Mutex;
use tokio::time::Instant;

use crate::model_turn::ModelTurn;
use crate::stopping::StopSignal;

use self::address::Addresses;
use self::looking::LookBefore;

mod address;
mod looking;
mod title;

// A new import is found this soon.
const IDLE: Duration = Duration::from_mins(1);
// As often as the orphan sweep walks the library.
const FULL_LOOK_EVERY: Duration = Duration::from_hours(1);
// Takes about two seconds, so a stop and the card wait no longer.
const LOOKS_PER_ROUND: u32 = 20;
const REFRESH_SITE: &str = "subtitles";

/// What the subtitles are made with.
pub struct SubtitleMaker {
    pub storage: Storage,
    pub hub: EventHub,
    pub live: SubtitlesLive,
    pub turn: ModelTurn,
    pub egress: EgressPolicy,
    pub adoptions: AdoptionLock,
    pub notifiers: Vec<Arc<dyn LibraryNotifier>>,
    pub tmdb: Option<Arc<TmdbProvider>>,
    pub stop: StopSignal,
    /// Where `ffprobe` and `ffmpeg` may lie, the first folder first.
    pub program_folders: Vec<PathBuf>,
}

/// Make subtitles until cider stops: while the switch is on, for as long as a
/// video lacks a chosen language. While it is off nothing is made, and the
/// library is looked at only when somebody asks how far the subtitles are.
pub async fn run(maker: SubtitleMaker) {
    let stop = maker.stop.clone();
    let live = maker.live.clone();
    let mut work = Work::new(maker);
    let placing = Arc::clone(&work.placing);
    let mut is_asked = false;
    loop {
        // A round saves at its end what it did, so dropping it costs its up to four answers and nothing before them.
        let then = tokio::select! {
            biased;
            () = stop.given() => return,
            () = saved_between_files(&live, &placing) => {
                is_asked = true;
                Then::GoOn
            }
            then = work.round(is_asked) => then,
        };
        if let Then::Rest(pause) = then {
            is_asked = tokio::select! {
                biased;
                () = stop.given() => return,
                () = live.saved() => true,
                () = live.woken() => true,
                () = rest(pause) => false,
            };
        }
    }
}

enum Then {
    GoOn,
    // For so long at most, or until somebody asks.
    Rest(Option<Duration>),
}

// What is remembered from one round to the next; a restart may forget all of it.
struct Work {
    maker: SubtitleMaker,
    tools: Option<MediaTools>,
    settings: Option<SubtitleSettings>,
    last_full_look: Option<Instant>,
    addresses: Addresses,
    said_who_needs_a_listener: bool,
    said_that_tmdb_refuses: bool,
    begun: Option<Begun>,
    // Held while a subtitle is put beside its video.
    placing: Arc<Mutex<()>>,
}

// Since when the next language of a title is in the making.
struct Begun {
    id: i64,
    at: Instant,
}

impl Work {
    fn new(maker: SubtitleMaker) -> Self {
        Self {
            maker,
            tools: None,
            settings: None,
            last_full_look: None,
            addresses: Addresses::default(),
            said_who_needs_a_listener: false,
            said_that_tmdb_refuses: false,
            begun: None,
            placing: Arc::default(),
        }
    }

    async fn round(&mut self, is_asked: bool) -> Then {
        let then = self.step(is_asked).await.unwrap_or_else(|err| {
            tracing::warn!(error = %err, "the work on the subtitles could not be read or saved; it goes on in a minute");
            Then::Rest(Some(IDLE))
        });
        if matches!(then, Then::Rest(_)) {
            self.maker.live.set_now(None);
        }
        self.maker.publish().await;
        then
    }

    async fn step(&mut self, is_asked: bool) -> Result<Then, StorageError> {
        let settings = self.maker.storage.subtitle_settings().get().await?;
        self.take_up(&settings);
        let choices = settings.choices;
        let pause = choices.make_subtitles.then_some(IDLE);
        let Some(tools) = self.tools().await else {
            return Ok(Then::Rest(pause));
        };
        if (choices.make_subtitles || is_asked) && self.look(&tools).await? {
            return Ok(Then::GoOn);
        }
        let order = match choices.work_order() {
            Ok(order) if choices.make_subtitles => order,
            Ok(_) | Err(_) => {
                self.maker.tell(None).await?;
                return Ok(Then::Rest(pause));
            }
        };
        if let Some(left) = self.addresses.wait_left(Instant::now()) {
            self.maker.tell(None).await?;
            return Ok(Then::Rest(Some(left.min(IDLE))));
        }
        let next = self
            .maker
            .storage
            .subtitle_work()
            .next(
                Timestamp::now(),
                &order.languages,
                order.listening_model.is_some(),
            )
            .await?;
        self.maker.tell(next.as_ref().map(|task| task.id)).await?;
        if let Some(task) = next {
            self.go_on_with(&order, &tools, &task).await?;
            Ok(Then::GoOn)
        } else {
            self.say_who_needs_a_listener(&order).await?;
            Ok(Then::Rest(pause))
        }
    }

    // What is known of the addresses was learned of the ones saved before, and whoever saves wants them tried at once.
    fn take_up(&mut self, settings: &SubtitleSettings) {
        if self.settings.as_ref() != Some(settings) {
            self.settings = Some(settings.clone());
            self.addresses = Addresses::default();
            self.said_who_needs_a_listener = false;
            self.maker.live.forget_models();
        }
    }

    async fn tools(&mut self) -> Option<MediaTools> {
        if self.tools.is_none() {
            self.tools = MediaTools::find(&self.maker.program_folders).await;
            self.maker.live.set_tools_missing(self.tools.is_none());
        }
        self.tools.clone()
    }

    // Whether there was a video nobody had looked at.
    async fn look(&mut self, tools: &MediaTools) -> Result<bool, StorageError> {
        let work = self.maker.storage.subtitle_work();
        let new = work.unlooked(LOOKS_PER_ROUND).await?;
        for video in &new {
            self.maker.look_at(tools, video, LookBefore::None).await?;
        }
        let is_due = self
            .last_full_look
            .is_none_or(|last| FULL_LOOK_EVERY <= last.elapsed());
        if new.is_empty() && is_due {
            for looked in work.looked().await? {
                self.maker.look_again(tools, &looked).await?;
            }
            self.last_full_look = Some(Instant::now());
        }
        Ok(!new.is_empty())
    }

    async fn say_who_needs_a_listener(&mut self, order: &WorkOrder) -> Result<(), StorageError> {
        if order.listening_model.is_some() || self.said_who_needs_a_listener {
            return Ok(());
        }
        let counts = self.maker.storage.subtitle_work().counts().await?;
        self.said_who_needs_a_listener = true;
        let lacking: Vec<String> = counts
            .languages
            .iter()
            .filter(|count| order.languages.contains(&count.language) && 0 < count.from_sound)
            .map(|count| format!("{} {}", count.language.name(), count.from_sound))
            .collect();
        if !lacking.is_empty() {
            tracing::info!(
                lacking = lacking.join(", "),
                "videos with English in their sound alone get no subtitles until a listening model is named",
            );
        }
        Ok(())
    }
}

impl SubtitleMaker {
    async fn publish(&self) {
        match SubtitlesView::read(&self.storage, &self.live).await {
            Ok(view) => self.hub.publish_subtitles(view),
            Err(err) => {
                tracing::warn!(error = %err, "how far the subtitles are could not be read, so open pages are not told");
            }
        }
    }

    // `but` is still in the making: a title is told of once, not after each language.
    async fn tell(&self, but: Option<i64>) -> Result<(), StorageError> {
        let work = self.storage.subtitle_work();
        let untold = work.untold(but).await?;
        for media in [MediaType::Movies, MediaType::Tv] {
            let ids: Vec<i64> = untold
                .iter()
                .filter(|(_id, of)| *of == media)
                .map(|(id, _of)| *id)
                .collect();
            if ids.is_empty() {
                continue;
            }
            cider_mediaserver::refresh_all(
                &self.notifiers,
                media,
                DEFAULT_REFRESH_TIMEOUT,
                REFRESH_SITE,
            )
            .await;
            for id in ids {
                work.told(id).await?;
            }
        }
        Ok(())
    }
}

// Dropped in the middle, a write would go on with no turn of the adoption lock, beside whatever an import puts there.
async fn saved_between_files(live: &SubtitlesLive, placing: &Mutex<()>) {
    live.saved().await;
    drop(placing.lock().await);
}

async fn rest(pause: Option<Duration>) {
    match pause {
        Some(pause) => tokio::time::sleep(pause).await,
        None => std::future::pending().await,
    }
}

// With its causes, each said once. One can quote what a server answered.
fn excerpt(error: &(dyn Error + 'static)) -> String {
    let said = iter::successors(Some(error), |&error| error.source())
        .map(ToString::to_string)
        .reduce(|said, cause| {
            if said.contains(&cause) {
                said
            } else {
                format!("{said}: {cause}")
            }
        })
        .unwrap_or_default();
    redact::log_excerpt(&said)
}

#[cfg(test)]
mod test;
