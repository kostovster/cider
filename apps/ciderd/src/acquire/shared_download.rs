//! One finished download that several grabs wait on, for each loop's property
//! test: whatever ends them, and in whatever order, nothing is left waiting.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use async_trait::async_trait;
use cider_core::GrabStatus;
use cider_download::{DownloadClient as _, DownloadHandle};
use cider_storage::{GrabRecord, Storage};
use cider_test_support::FakeDownloadClient;
use jiff::Timestamp;
use proptest::prelude::*;

pub const HANDLE: &str = "hash-shared";

// Enough for every grab to be served one after another, a zero-progress count
// included.
const LAST_TICKS: usize = 12;

/// The titles a library holds and one finished download that brings a copy of
/// each, seen by the loop that imports them.
#[async_trait]
pub trait World: Send + Sync {
    /// What can be grabbed from the download, by index.
    const TITLES: usize;
    /// Whether the loop removes a download it refuses, or leaves it to the
    /// reconciler.
    const REFUSAL_REMOVES: bool = false;

    fn storage(&self) -> &Storage;
    fn client(&self) -> &FakeDownloadClient;
    /// Opens a grab of `title` on the download.
    async fn grab(&self, title: usize) -> i64;
    async fn import_tick(&mut self);
    /// What the operator's delete of `title` does.
    async fn delete(&self, title: usize);
    async fn holds_its_file(&self, title: usize) -> bool;
}

/// What happens to the grabs besides the loop's own ticks.
#[derive(Debug, Clone, Copy)]
pub enum Step {
    ImportTick,
    /// Its request is taken back: that grab ends, and the removal is asked for.
    TakeBack(usize),
    /// The title of that grab is deleted.
    Delete(usize),
    /// An import loop refuses the download for that grab alone.
    Refuse(usize),
}

pub fn grabbed(titles: usize) -> impl Strategy<Value = Vec<usize>> {
    prop::collection::vec(0..titles, 2..=3)
}

pub fn steps() -> impl Strategy<Value = Vec<Step>> {
    let grab = 0..3_usize;
    prop::collection::vec(
        prop_oneof![
            Just(Step::ImportTick),
            grab.clone().prop_map(Step::TakeBack),
            grab.clone().prop_map(Step::Delete),
            grab.prop_map(Step::Refuse),
        ],
        0..5,
    )
}

/// What a grab came to.
#[derive(Debug)]
pub struct Ended {
    pub title: usize,
    pub grab: GrabRecord,
    /// It was still open when a step ended it.
    pub by_a_step: bool,
    pub title_deleted: bool,
    pub holds_its_file: bool,
}

/// Plays `steps` over the grabs of `titles`, then lets the loops run. Every
/// grab has ended then and the download has left its client, whatever the steps
/// were; the caller judges what each grab came to.
pub async fn play<W>(world: &mut W, titles: &[usize], steps: &[Step]) -> Vec<Ended>
where
    W: World,
{
    let mut grabs = Vec::new();
    for title in titles {
        grabs.push(world.grab(*title).await);
    }
    let mut ended_by_step = vec![false; titles.len()];
    let mut deleted = vec![false; W::TITLES];
    for step in steps {
        match *step {
            Step::ImportTick => tick(world).await,
            Step::TakeBack(grab) | Step::Refuse(grab) if grab < grabs.len() => {
                ended_by_step[grab] |= is_open(world.storage(), grabs[grab]).await;
                world
                    .storage()
                    .grab_history()
                    .fail_by_id(
                        grabs[grab],
                        "ended by the step",
                        Timestamp::now().as_second(),
                    )
                    .await
                    .expect("the grab ends");
                if W::REFUSAL_REMOVES || matches!(step, Step::TakeBack(_)) {
                    remove(world).await;
                }
            }
            Step::Delete(grab) if grab < grabs.len() && !deleted[titles[grab]] => {
                let title = titles[grab];
                for (index, id) in grabs.iter().enumerate() {
                    ended_by_step[index] |=
                        titles[index] == title && is_open(world.storage(), *id).await;
                }
                world.delete(title).await;
                deleted[title] = true;
            }
            Step::TakeBack(_) | Step::Refuse(_) | Step::Delete(_) => {}
        }
    }
    for _tick in 0..LAST_TICKS {
        tick(world).await;
    }
    let left = world.client().queue().await.expect("the queue").len();
    let mut came_to = Vec::new();
    for (index, id) in grabs.into_iter().enumerate() {
        let grab = world
            .storage()
            .grab_history()
            .by_id(id)
            .await
            .expect("the grab reads")
            .expect("the grab is kept");
        came_to.push(Ended {
            title: titles[index],
            grab,
            by_a_step: ended_by_step[index],
            title_deleted: deleted[titles[index]],
            holds_its_file: world.holds_its_file(titles[index]).await,
        });
    }
    assert!(
        left == 0
            && came_to
                .iter()
                .all(|ended| ended.grab.status != GrabStatus::Grabbed),
        "no grab waits and no download is left behind: {left} left, {came_to:?}",
    );
    came_to
}

async fn tick<W>(world: &mut W)
where
    W: World,
{
    world.import_tick().await;
    crate::reconcile::test::sweep_fake(world.storage(), world.client()).await;
}

async fn is_open(storage: &Storage, grab: i64) -> bool {
    storage
        .grab_history()
        .by_id(grab)
        .await
        .expect("the grab reads")
        .is_some_and(|grab| !grab.is_terminal())
}

// Kept while another grab waits on it, as the callers find.
async fn remove<W>(world: &W)
where
    W: World,
{
    let handle = DownloadHandle {
        client_id: world.client().id(),
        external_id: HANDLE.to_owned(),
    };
    match cider_search::remove_from_client(world.storage(), world.client(), &handle, true).await {
        Ok(()) | Err(cider_search::SearchServiceError::StillGrabbed) => {}
        Err(err) => panic!("the removal: {err}"),
    }
}

/// Runs `case` on a runtime of its own.
pub fn on_a_runtime<Case>(case: Case)
where
    Case: Future<Output = ()>,
{
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("a runtime")
        .block_on(case);
}
