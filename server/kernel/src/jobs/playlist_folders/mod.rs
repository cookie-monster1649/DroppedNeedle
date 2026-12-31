//! Fork: live playlist folders.
//!
//! Every user's playlists kept as folders of hardlinks to the library
//! files, `<root>/<user>/<playlist>/<NN - Artist - Title.ext>`, for a file
//! share (Nextcloud) to show without a copy of anything. The root is the
//! [`PlaylistFolders`] setting or, while that is empty, the
//! [`ROOT_ENV`] environment variable; both empty is off. The root must be
//! on the same mount as the library inside the container (one bind of a
//! common parent, not two binds), or links fail with EXDEV.
//!
//! The loop polls instead of hooking every playlist edit, so no path that
//! changes a playlist can be missed: create, edit, reorder, rename,
//! delete, Spotify sync, an import linking a wanted track and an upgrade
//! replacing a file all change the rows the fingerprint covers. Each
//! [`TICK`] reads every user's fingerprint; a user whose fingerprint moved
//! and then held still for one tick (or has waited [`MAX_WAIT_TICKS`]) is
//! reconciled. Every [`FULL_EVERY_TICKS`] ticks everyone is reconciled,
//! which also repairs anything changed on disk.
//!
//! Before the first link in a root the loop makes a probe link from a
//! library file. A filesystem that refuses (EXDEV, EPERM, ENOTSUP) turns
//! the job off until the setting changes; it never falls back to copies.
//!
//! After every reconcile `<root>/.users.json` lists each user with a
//! folder: id, username, folder, email, SSO subjects and the optional
//! Nextcloud user override from the setting, rewritten only when it
//! changes. The host helper maps users to file-share accounts from it.
//!
//! After a user's folder changes (or is removed), `<root>/.rescan/<folder>`
//! is written for a host helper to ask the file share to rescan that
//! folder. The server never talks to the file share itself.
//!
//! Users the setting's `mp3_users` names get folders of MP3s only: see
//! [`mp3`] for the copies their non-MP3 entries link instead.

pub mod mp3;
pub(crate) mod sql;
pub mod tree;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use self::tree::{ProbeFailure, WantedEntry, WantedPlaylist, WantedUser};
use super::schedule::Schedule;
use super::supervisor::{AlreadyRunning, Next, Supervisor, TickError};
use crate::clock::Clock;
use crate::db::{Db, DbError};
use crate::runtime_config::secret_sections::TypedLibrary;
use crate::runtime_config::sections::{ImportFolder, PlaylistFolders};
use crate::runtime_config::{ConfigStore, Live};

/// How a link is made: `std::fs::hard_link`, or a stand-in in tests.
pub type LinkFn = fn(&Path, &Path) -> io::Result<()>;

/// Name of the loop.
pub const JOB_NAME: &str = "fork-playlist-folders";
/// Poll cadence, and the debounce step.
pub const TICK: Duration = Duration::from_secs(30);
/// A user who keeps changing is reconciled after this many ticks anyway.
pub const MAX_WAIT_TICKS: u32 = 6;
/// Everyone is reconciled every this many ticks (10 minutes).
pub const FULL_EVERY_TICKS: u64 = 20;
/// Environment variable naming the root while the setting is empty.
pub const ROOT_ENV: &str = "PLAYLIST_FOLDERS_PATH";
/// Row code of a failed tick.
pub const FAILED: &str = "PLAYLIST_FOLDERS_FAILED";

/// Where the root stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// No root set.
    Off,
    /// The root works.
    Ready(PathBuf),
    /// The root cannot be used, and why.
    Disabled(PathBuf, String),
}

#[derive(Default)]
struct State {
    /// The root the probe last passed or failed for.
    probed: Option<(PathBuf, Result<(), String>)>,
    ticks: u64,
    /// Fingerprint each user was last reconciled at.
    done: HashMap<String, u64>,
    /// Users waiting: last fingerprint seen and ticks waited.
    pending: HashMap<String, (u64, u32)>,
    /// MP3 copies that failed this run, by cache name.
    mp3_failed: HashSet<String>,
    /// Whether the last fill stopped for want of space (logged once).
    mp3_low_space: bool,
}

/// The loop's backend.
pub struct PlaylistFolderJob {
    db: Db,
    setting: Live<PlaylistFolders>,
    library: Live<TypedLibrary>,
    import: Live<ImportFolder>,
    clock: Arc<dyn Clock>,
    link: LinkFn,
    /// How MP3 copies are made.
    convert: mp3::ConvertFn,
    /// The root used while the setting is empty ([`ROOT_ENV`]).
    fallback: String,
    state: Mutex<State>,
}

/// What one tick did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TickReport {
    /// Users whose files were reconciled.
    pub reconciled: Vec<String>,
    /// Changes per user id, summed with the root's own.
    pub changes: BTreeMap<String, tree::Changes>,
    /// Rescan requests written, by folder.
    pub rescans: Vec<String>,
    /// The MP3 copies made this tick.
    pub copies: mp3::Filled,
}

impl PlaylistFolderJob {
    /// The job over the database, the settings and the clock.
    pub fn new(db: Db, config: &ConfigStore, clock: Arc<dyn Clock>) -> Self {
        Self {
            db,
            setting: config.live(),
            library: config.live(),
            import: config.live(),
            clock,
            link: |source, target| std::fs::hard_link(source, target),
            convert: mp3::ffmpeg,
            // Fork: the NUC sets this in the container env, read once at wiring.
            #[allow(clippy::disallowed_methods)]
            fallback: std::env::var(ROOT_ENV).unwrap_or_default(),
            state: Mutex::default(),
        }
    }

    /// The same job with `root` used while the setting is empty, in place
    /// of [`ROOT_ENV`].
    #[must_use]
    pub fn with_fallback_root(mut self, root: &str) -> Self {
        root.clone_into(&mut self.fallback);
        self
    }

    /// The same job with the startup link probe made by `link` (tests:
    /// a filesystem that refuses hardlinks).
    #[must_use]
    pub fn with_probe_link(mut self, link: LinkFn) -> Self {
        self.link = link;
        self
    }

    /// The same job with MP3 copies made by `convert` (tests: no ffmpeg).
    #[must_use]
    pub fn with_converter(mut self, convert: mp3::ConvertFn) -> Self {
        self.convert = convert;
        self
    }

    /// The configured root, checked: absolute, a folder, and clear of every
    /// library root, the staging folder and the import folder, so nothing
    /// ever scans or imports it.
    fn root(&self) -> Result<Option<PathBuf>, String> {
        let Some(setting) = self.setting.read() else {
            return Ok(None);
        };
        let configured = match setting.path.trim() {
            "" => self.fallback.trim(),
            set => set,
        };
        if configured.is_empty() {
            return Ok(None);
        }
        if !Path::new(configured).is_absolute() {
            return Err(format!("{configured} is not an absolute path"));
        }
        let real = std::fs::canonicalize(configured)
            .map_err(|error| format!("{configured} is not reachable: {error}"))?;
        if !real.is_dir() {
            return Err(format!("{configured} is not a folder"));
        }
        let library = self
            .library
            .read()
            .ok_or_else(|| "the library settings do not read".to_owned())?;
        let import = self
            .import
            .read()
            .ok_or_else(|| "the import folder setting does not read".to_owned())?;
        let others = library
            .library_roots
            .iter()
            .map(|root| root.path.as_str())
            .chain([library.staging_path.as_str(), import.path.as_str()]);
        for other in others {
            let other = other.trim();
            if other.is_empty() {
                continue;
            }
            let Ok(other) = std::fs::canonicalize(other) else {
                continue;
            };
            if real.starts_with(&other) || other.starts_with(&real) {
                return Err(format!(
                    "{} overlaps {}, which is scanned or imported; pick a folder beside it",
                    real.display(),
                    other.display()
                ));
            }
        }
        Ok(Some(real))
    }

    /// Where the job stands now.
    pub fn status(&self) -> Status {
        match self.root() {
            Ok(None) => Status::Off,
            Err(why) => Status::Disabled(PathBuf::new(), why),
            Ok(Some(root)) => {
                let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                match &state.probed {
                    Some((probed, Err(why))) if *probed == root => {
                        Status::Disabled(root, why.clone())
                    }
                    _ => Status::Ready(root),
                }
            }
        }
    }

    /// One tick, blocking. `force` reconciles everyone.
    pub fn tick(&self, force: bool) -> Result<TickReport, String> {
        self.tick_while(force, &|| true)
    }

    /// [`Self::tick`], making MP3 copies only while `going` holds (the
    /// loop stops, or a heartbeat between copies).
    pub fn tick_while(&self, force: bool, going: &dyn Fn() -> bool) -> Result<TickReport, String> {
        let root = match self.root() {
            Ok(Some(root)) => root,
            Ok(None) => {
                *self.state.lock().unwrap_or_else(|e| e.into_inner()) = State::default();
                return Ok(TickReport::default());
            }
            Err(why) => return Err(why),
        };
        if !self.probe(&root)? {
            return Ok(TickReport::default());
        }
        let users = self.read_users().map_err(|error| error.to_string())?;
        let identities = self.read_identities().map_err(|error| error.to_string())?;
        let setting = self.setting.read();
        let full = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.ticks += 1;
            force || state.ticks % FULL_EVERY_TICKS == 1 || state.done.is_empty()
        };
        let mp3_names = setting
            .as_ref()
            .map_or(&[][..], |setting| &setting.mp3_users[..]);
        let (users, copies) =
            self.point_at_mp3_copies(&root, users, &identities, mp3_names, full, going)?;
        let prints: HashMap<String, u64> = users
            .iter()
            .map(|user| (user.user_id.clone(), fingerprint(user)))
            .collect();
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut due: HashSet<String> = HashSet::new();
        let known: HashSet<String> = state.done.keys().cloned().collect();
        let every: BTreeSet<&String> = known.iter().chain(prints.keys()).collect();
        for id in every {
            let now = prints.get(id).copied().unwrap_or(0);
            if state.done.get(id) == Some(&now) {
                state.pending.remove(id);
                continue;
            }
            let ready = match state.pending.get(id) {
                Some((seen, waited)) => *seen == now || *waited + 1 >= MAX_WAIT_TICKS,
                None => false,
            };
            if ready {
                due.insert(id.clone());
            } else {
                let waited = state.pending.get(id).map_or(0, |(_, waited)| waited + 1);
                state.pending.insert(id.clone(), (now, waited));
            }
        }
        if !full && due.is_empty() {
            return Ok(TickReport {
                copies,
                ..TickReport::default()
            });
        }
        let only = (!full).then_some(&due);
        let reconciled = tree::reconcile(&root, &users, only).map_err(|error| error.to_string())?;
        let mut report = TickReport {
            copies,
            ..TickReport::default()
        };
        let stamp = self.clock.now_ms();
        for user in &users {
            let id = &user.user_id;
            if !full && !due.contains(id) {
                continue;
            }
            state.pending.remove(id);
            state.done.insert(id.clone(), prints[id]);
            report.reconciled.push(id.clone());
        }
        for id in known {
            if !prints.contains_key(&id) && (full || due.contains(&id)) {
                state.done.remove(&id);
                state.pending.remove(&id);
            }
        }
        drop(state);
        let overrides = setting
            .map(|setting| setting.nextcloud_users.clone())
            .unwrap_or_default();
        let manifest = manifest(&users, &reconciled, &identities, &overrides);
        if let Err(error) = tree::write_manifest(&root, &manifest) {
            tracing::warn!(%error, "playlist folders: users manifest not written");
        }
        let root_changes = &reconciled.root;
        let mut rescan: BTreeSet<&str> = reconciled.gone.iter().map(String::as_str).collect();
        for (id, (folder, changes)) in &reconciled.users {
            if changes.any() || root_changes.any() {
                rescan.insert(folder);
            }
            if changes.any() || changes.failures > 0 {
                tracing::info!(user = %id, %folder, ?changes, "playlist folders reconciled");
            }
            report.changes.insert(id.clone(), changes.clone());
        }
        for folder in rescan {
            match tree::request_rescan(&root, folder, stamp) {
                Ok(()) => report.rescans.push(folder.to_owned()),
                Err(error) => {
                    tracing::warn!(%error, %folder, "playlist folders: rescan marker not written");
                }
            }
        }
        if root_changes.any() {
            tracing::info!(changes = ?root_changes, gone = ?reconciled.gone, "playlist folders: user folders changed");
            report.changes.insert(String::new(), root_changes.clone());
        }
        Ok(report)
    }

    /// `users` with the non-MP3 entries of the users `mp3_names` names
    /// (by username) pointed at their MP3 copies, made here first within
    /// [`mp3::CONVERT_BUDGET`], and those users' folders given lasting
    /// numbers plus M3U8 lists for the playlist order (DJ software keeps
    /// cues by path, so a reorder must rename nothing). An entry whose copy is not made yet is a gap. On a `full`
    /// tick, copies nobody wants any more are removed.
    fn point_at_mp3_copies(
        &self,
        root: &Path,
        mut users: Vec<WantedUser>,
        identities: &[sql::IdentityRow],
        mp3_names: &[String],
        full: bool,
        going: &dyn Fn() -> bool,
    ) -> Result<(Vec<WantedUser>, mp3::Filled), String> {
        let names: HashSet<&str> = mp3_names.iter().map(|name| name.trim()).collect();
        let ids: HashSet<&str> = identities
            .iter()
            .filter(|row| {
                row.username
                    .as_deref()
                    .is_some_and(|name| names.contains(name))
            })
            .map(|row| row.user_id.as_str())
            .collect();
        if ids.is_empty() && !root.join(mp3::CACHE_DIR).is_dir() {
            return Ok((users, mp3::Filled::default()));
        }
        let mut cache =
            mp3::Cache::open(root).map_err(|error| format!("MP3 copies folder: {error}"))?;
        let mut todo: Vec<(String, PathBuf)> = Vec::new();
        let mut wanted: HashSet<String> = HashSet::new();
        let theirs = |user: &WantedUser| ids.contains(user.user_id.as_str());
        for user in users.iter().filter(|user| theirs(user)) {
            for entry in user
                .playlists
                .iter()
                .flat_map(|p| p.entries.iter().flatten())
            {
                if mp3::needs_copy(&entry.source) {
                    let name = mp3::cache_name(&entry.source, entry.revision);
                    if wanted.insert(name.clone()) {
                        todo.push((name, entry.source.clone()));
                    }
                }
            }
        }
        let mut failed = std::mem::take(
            &mut self
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .mp3_failed,
        );
        let filled = cache.fill(&todo, self.convert, mp3::CONVERT_BUDGET, &mut failed, going);
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.mp3_failed = failed;
            if filled.low_space && !state.mp3_low_space {
                tracing::warn!(
                    floor_bytes = mp3::FREE_FLOOR,
                    "playlist folders: MP3 copies paused, the disk is nearly full"
                );
            }
            state.mp3_low_space = filled.low_space;
        }
        if filled.made + filled.failed > 0 {
            tracing::info!(
                made = filled.made,
                failed = filled.failed,
                left = filled.left,
                "playlist folders: MP3 copies"
            );
        }
        if full {
            let removed = cache.sweep(&wanted);
            if removed > 0 {
                tracing::info!(
                    removed,
                    "playlist folders: MP3 copies no playlist wants removed"
                );
            }
        }
        for user in users.iter_mut().filter(|user| theirs(user)) {
            user.listed = true;
            for entry in user.playlists.iter_mut().flat_map(|p| p.entries.iter_mut()) {
                let copy = entry
                    .as_ref()
                    .filter(|entry| mp3::needs_copy(&entry.source))
                    .map(|entry| cache.path(&mp3::cache_name(&entry.source, entry.revision)));
                match copy {
                    None => {}
                    Some(None) => *entry = None,
                    Some(Some(path)) => {
                        if let Some(entry) = entry.as_mut() {
                            entry.source = path;
                        }
                    }
                }
            }
        }
        Ok((users, filled))
    }

    /// Probe the root once per root. `Ok(false)` while it is disabled.
    fn probe(&self, root: &Path) -> Result<bool, String> {
        {
            let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((probed, outcome)) = &state.probed
                && probed == root
            {
                return Ok(outcome.is_ok());
            }
        }
        let source: Option<String> = self
            .db
            .read_blocking("playlist-folders.probe", |conn| {
                use rusqlite::OptionalExtension;
                conn.prepare_cached(sql::PROBE_FILE.text())?
                    .query_row([], |row| row.get(0))
                    .optional()
                    .map_err(DbError::from)
            })
            .map_err(|error: DbError| error.to_string())?;
        let Some(source) = source else {
            // Nothing indexed yet, so nothing to link; probe again later.
            return Ok(false);
        };
        let outcome = match tree::probe_with(root, Path::new(&source), self.link) {
            Ok(()) => {
                tracing::info!(root = %root.display(), "playlist folders: hardlinks work here; on");
                Ok(())
            }
            Err(ProbeFailure::Unsupported(why)) => {
                tracing::error!(root = %root.display(), %why, "playlist folders: hardlinks refused here; off until the setting changes (never copies)");
                Err(why)
            }
            Err(ProbeFailure::Transient(why)) => return Err(why),
        };
        let ok = outcome.is_ok();
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        *state = State {
            probed: Some((root.to_path_buf(), outcome)),
            ..State::default()
        };
        Ok(ok)
    }

    fn read_identities(&self) -> Result<Vec<sql::IdentityRow>, DbError> {
        self.db
            .read_blocking("playlist-folders.identities", |conn| {
                conn.prepare_cached(sql::USER_IDENTITIES.text())?
                    .query_map([], sql::IdentityRow::read)?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(DbError::from)
            })
    }

    fn read_users(&self) -> Result<Vec<WantedUser>, DbError> {
        let rows = self.db.read_blocking("playlist-folders.entries", |conn| {
            conn.prepare_cached(sql::FOLDER_ENTRIES.text())?
                .query_map([], sql::FolderEntryRow::read)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(DbError::from)
        })?;
        Ok(group(rows))
    }
}

/// One user in `.users.json`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ManifestUser {
    /// DroppedNeedle user id.
    pub user_id: String,
    /// DroppedNeedle username, when set.
    pub username: Option<String>,
    /// Display name the folder is named from.
    pub display_name: String,
    /// The user's folder under the root.
    pub folder: String,
    /// Email, when known.
    pub email: Option<String>,
    /// SSO identities (provider and subject).
    pub sso: Vec<ManifestIdentity>,
    /// The Nextcloud user set for this username in the setting, if any.
    pub nextcloud_user: Option<String>,
}

/// One SSO identity in `.users.json`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ManifestIdentity {
    /// Provider name (`oidc`, ...).
    pub provider: String,
    /// The provider's subject for the user.
    pub subject: String,
}

/// The manifest of every user with a folder, by user id.
fn manifest(
    users: &[WantedUser],
    reconciled: &tree::Reconciled,
    identities: &[sql::IdentityRow],
    overrides: &BTreeMap<String, String>,
) -> Vec<ManifestUser> {
    reconciled
        .users
        .iter()
        .map(|(id, (folder, _))| {
            let mine: Vec<&sql::IdentityRow> =
                identities.iter().filter(|row| &row.user_id == id).collect();
            let username = mine.iter().find_map(|row| row.username.clone());
            ManifestUser {
                user_id: id.clone(),
                display_name: users
                    .iter()
                    .find(|user| &user.user_id == id)
                    .map(|user| user.name.clone())
                    .unwrap_or_default(),
                folder: folder.clone(),
                email: mine.iter().find_map(|row| row.email.clone()),
                sso: mine
                    .iter()
                    .filter_map(|row| {
                        Some(ManifestIdentity {
                            provider: row.provider.clone()?,
                            subject: row.subject.clone()?,
                        })
                    })
                    .collect(),
                nextcloud_user: username
                    .as_ref()
                    .and_then(|name| overrides.get(name))
                    .map(|to| to.trim().to_owned()),
                username,
            }
        })
        .collect()
}

/// Rows (ordered by user, playlist, position) into users.
fn group(rows: Vec<sql::FolderEntryRow>) -> Vec<WantedUser> {
    let mut users: Vec<WantedUser> = Vec::new();
    for row in rows {
        if users.last().is_none_or(|user| user.user_id != row.user_id) {
            users.push(WantedUser {
                user_id: row.user_id.clone(),
                name: row.display_name.clone(),
                playlists: Vec::new(),
                listed: false,
            });
        }
        let Some(user) = users.last_mut() else {
            continue;
        };
        if user
            .playlists
            .last()
            .is_none_or(|playlist| playlist.playlist_id != row.playlist_id)
        {
            user.playlists.push(WantedPlaylist {
                playlist_id: row.playlist_id.clone(),
                name: row.playlist_name.clone(),
                entries: Vec::new(),
                labels: Vec::new(),
            });
        }
        let Some(playlist) = user.playlists.last_mut() else {
            continue;
        };
        if row.position.is_none() {
            continue;
        }
        let artist = row.artist_name.unwrap_or_default();
        let title = row.track_name.unwrap_or_default();
        playlist.labels.push(format!("{artist} - {title}"));
        playlist.entries.push(row.file_path.map(|path| WantedEntry {
            artist,
            title,
            source: PathBuf::from(path),
            revision: (
                row.file_size_bytes.unwrap_or(0),
                row.file_mtime_ns.unwrap_or(0),
            ),
        }));
    }
    users
}

/// A user's fingerprint: everything their folder is built from, the
/// library file's size and mtime included so an upgrade shows.
fn fingerprint(user: &WantedUser) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    user.hash(&mut hasher);
    hasher.finish()
}

/// Every 30 seconds, after one tick's delay.
pub fn default_schedule() -> Schedule {
    Schedule::new(TICK)
        .with_initial_delay(TICK)
        .with_backoff(Duration::from_secs(30), Duration::from_secs(600))
}

/// Start the loop on `supervisor`.
pub fn spawn_on(
    supervisor: &Supervisor,
    job: Arc<PlaylistFolderJob>,
    schedule: Schedule,
) -> Result<(), AlreadyRunning> {
    supervisor.periodic_blocking(JOB_NAME, schedule, move |ctx| {
        let going = || {
            ctx.heartbeat();
            !ctx.token().is_cancelled()
        };
        job.tick_while(false, &going)
            .map(|_| Next::Continue)
            .map_err(|why| TickError::new(FAILED, why))
    })
}
