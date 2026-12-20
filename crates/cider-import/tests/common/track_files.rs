use std::path::Path;

use cider_core::QualityTier;
use cider_storage::Storage;
use cider_storage::test_util::{at, track_file};

pub async fn record(storage: &Storage, track_id: i64, path: &Path, quality: QualityTier) {
    storage
        .track_files()
        .insert(&track_file(
            track_id,
            path.display().to_string(),
            std::fs::metadata(path).map_or(0, |meta| meta.len()),
            Some(quality),
            None,
            at(100),
        ))
        .await
        .expect("record the held file");
}

pub async fn recorded(storage: &Storage, track_id: i64) -> Vec<String> {
    storage
        .track_files()
        .by_track(track_id)
        .await
        .expect("files")
        .into_iter()
        .map(|file| file.path)
        .collect()
}

pub async fn settled_events(storage: &Storage, album_id: i64) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT reason, detail FROM activity_event
          WHERE kind = 'copy_settled' AND subject_kind = 'album' AND subject_id = ?1 ORDER BY id",
    )
    .bind(album_id)
    .fetch_all(storage.pool().read())
    .await
    .expect("the events read")
}

pub fn detail(pairs: &[(&str, &Path)]) -> String {
    serde_json::Value::Object(
        pairs
            .iter()
            .map(|(key, path)| {
                (
                    (*key).to_owned(),
                    serde_json::json!(path.display().to_string()),
                )
            })
            .collect(),
    )
    .to_string()
}
