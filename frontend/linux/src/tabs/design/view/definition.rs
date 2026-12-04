use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use gtk::gio;
use sqarvo_sql_analysis::{MAX_BYTES, Profile, format_range, try_job};

use crate::proto::services::v1::ReadSnapshotResponse;

/// Prepare the formatted SELECT display before the snapshot becomes the editor's clean baseline.
pub(in crate::tabs::design) async fn format_snapshot_query(
    snapshot: &mut ReadSnapshotResponse,
    driver: Option<&str>,
) {
    let Some(query) = snapshot
        .view_query
        .as_deref()
        .filter(|query| !query.is_empty() && query.len() <= MAX_BYTES)
    else {
        return;
    };
    let profile = Profile::from_driver(driver);
    let query = query.to_owned();
    let deadline = Instant::now() + Duration::from_millis(250);
    let job = gio::spawn_blocking(move || {
        try_job(|| format_range(&query, 0..query.len(), profile, &AtomicBool::new(false)))
            .and_then(Result::ok)
    });
    if let Ok(Some(formatted)) = job.await
        && Instant::now() <= deadline
    {
        snapshot.view_query = Some(formatted);
    }
}
