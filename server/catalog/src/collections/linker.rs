//! Fork: the playlist linker loop.
//!
//! An entry shows as playable once it points at a library track. v3 links
//! an entry only when a person adds a library track by hand, so a download
//! that lands never reaches the playlists that asked for it. The loop
//! links every entry the library can now play
//! ([`super::store::PlaylistStore::link_library`]),
//! polling rather than hooking each import, so no path into the library
//! can be missed (the same reasoning as the Navidrome playlist export).
//!
//! A pass rewrites every linked entry and name-matches every unlinked one,
//! so the loop skips a poll while the library's catalog revision and the
//! playlists' latest change ([`super::store::PlaylistStore::link_mark`])
//! both stand where the last pass saw them. A pass still runs at least
//! every [`FULL_PASS_INTERVAL`], for changes the mark doesn't follow (a
//! new source link, a declined song).

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use droppedneedle_kernel::jobs::{AlreadyRunning, FnTick, Next, Schedule, Supervisor, TickError};

use super::state::CollectionsState;

/// Name of the linker loop.
pub const JOB_NAME: &str = "playlist-library-link";

/// How often entries are linked: soon enough that a landed download shows
/// on its playlist within a couple of minutes, cheap enough to run always
/// (one read of the link mark when nothing landed).
pub const LINK_INTERVAL: Duration = Duration::from_secs(120);

/// Longest gap between two passes while the link mark stands still.
pub const FULL_PASS_INTERVAL: Duration = Duration::from_secs(30 * 60);

/// The link mark the last finished pass saw, and when it finished.
type LastPass = Arc<Mutex<Option<((i64, i64), Instant)>>>;

/// Whether a poll that sees `mark` at `now` can skip its pass.
fn can_skip(last: Option<((i64, i64), Instant)>, mark: (i64, i64), now: Instant) -> bool {
    matches!(last, Some((seen, at)) if seen == mark
        && now.saturating_duration_since(at) < FULL_PASS_INTERVAL)
}

/// Start the linker on `supervisor`. The first pass runs shortly after
/// boot, so entries a download filled before an upgrade link at once.
pub fn spawn_playlist_linker(
    supervisor: &Supervisor,
    collections: &CollectionsState,
) -> Result<(), AlreadyRunning> {
    let playlists = collections.stores.playlists.clone();
    let last: LastPass = Arc::new(Mutex::new(None));
    supervisor.periodic(
        JOB_NAME,
        Schedule::new(LINK_INTERVAL)
            .with_initial_delay(Duration::from_secs(30))
            .with_jitter(Duration::from_secs(15)),
        FnTick(move |_| {
            let playlists = playlists.clone();
            let last = last.clone();
            async move {
                let mark = playlists
                    .link_mark()
                    .await
                    .map_err(|error| TickError::new("PLAYLIST_LINK_FAILED", error.to_string()))?;
                let previous = *last.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                if can_skip(previous, mark, Instant::now()) {
                    return Ok(Next::Continue);
                }
                match playlists.link_library().await {
                    Ok(0) => {}
                    Ok(linked) => tracing::info!(linked, "playlist entries linked to the library"),
                    Err(error) => {
                        return Err(TickError::new("PLAYLIST_LINK_FAILED", error.to_string()));
                    }
                }
                // The mark read before the pass: a change that lands during
                // it moves the mark, so the next poll passes again.
                *last.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) =
                    Some((mark, Instant::now()));
                Ok(Next::Continue)
            }
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_only_while_the_mark_stands_and_the_last_pass_is_recent() {
        let now = Instant::now();
        let mark = (18420, 1_795_730_282_278);
        assert!(!can_skip(None, mark, now), "the first poll passes");
        assert!(can_skip(Some((mark, now)), mark, now + LINK_INTERVAL));
        assert!(
            !can_skip(Some(((18421, mark.1), now)), mark, now),
            "catalog moved"
        );
        assert!(
            !can_skip(Some(((mark.0, 1), now)), mark, now),
            "a playlist changed"
        );
        assert!(
            !can_skip(Some((mark, now)), mark, now + FULL_PASS_INTERVAL),
            "a full pass is due"
        );
    }
}
