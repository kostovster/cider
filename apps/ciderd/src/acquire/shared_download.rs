//! One finished download that several grabs wait on, for each loop's property
//! test: whatever ends them, and in whatever order, nothing is left waiting.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use async_trait::async_trait;
use cider_core::{GrabStatus, GrabTargetKind};
use cider_download::{DownloadClient as _, DownloadHandle};
use cider_storage::test_util::{new_grab, seed_title};
use cider_storage::{GrabRecord, GrabTarget, NewGrab, Storage};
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
/// grab has ended then, whatever the steps were, and the download has left its
/// client unless a title was deleted and none still in the library imported
/// from it; the caller judges what each grab came to.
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
        came_to
            .iter()
            .all(|ended| ended.grab.status != GrabStatus::Grabbed),
        "no grab waits: {came_to:?}",
    );
    // A deleted title's download stays for the operator's Remove, unless a title
    // still in the library was imported from it.
    let is_a_deleted_titles = came_to
        .iter()
        .any(|ended| ended.grab.media_target.is_none())
        && came_to.iter().all(|ended| {
            ended.grab.status != GrabStatus::Imported || ended.grab.media_target.is_none()
        });
    assert!(
        left == 0 || is_a_deleted_titles,
        "no download is left behind: {left} left, {came_to:?}",
    );
    came_to
}

/// Whether the download is still on its client once `title` was imported from
/// it whole while a grab of another loop's title waited, and again once that
/// grab ended: by failing, or with its title.
pub async fn held_up_by_another_loop<W>(
    world: &mut W,
    title: usize,
    (waiting, is_deleted): (GrabTarget, bool),
) -> [bool; 2]
where
    W: World,
{
    seed_title(world.storage(), waiting).await;
    let grab = world
        .storage()
        .grab_history()
        .insert(&NewGrab {
            external_id: Some(HANDLE.to_owned()),
            media_target: Some(waiting),
            ..new_grab("rid-waiting", "Another loop's title", 50)
        })
        .await
        .expect("the waiting grab");
    world.grab(title).await;
    let mut on_client = [false; 2];
    world.import_tick().await;
    assert!(world.holds_its_file(title).await, "the title is imported");
    on_client[0] = is_on_client(world).await;
    let storage = world.storage();
    if is_deleted {
        match waiting.kind {
            GrabTargetKind::Movie => storage.movies().delete(waiting.id).await.map(|_gone| ()),
            GrabTargetKind::Series => storage.series().delete(waiting.id).await.map(|_gone| ()),
            GrabTargetKind::Album => storage.albums().delete(waiting.id).await.map(|_gone| ()),
        }
        .expect("the delete");
    } else {
        storage
            .grab_history()
            .fail_by_id(grab.id, "refused", Timestamp::now().as_second())
            .await
            .expect("the grab ends");
    }
    world.import_tick().await;
    on_client[1] = is_on_client(world).await;
    on_client
}

async fn is_on_client<W>(world: &W) -> bool
where
    W: World,
{
    !world.client().queue().await.expect("the queue").is_empty()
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
