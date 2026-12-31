//! Spotify playlist import: the owner-only playlist listing and the
//! populate worker the `spotify:import` job runs.
//!
//! Imported playlists persist through the collections playlist store (see
//! [`super::spotify_store`]).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use rusqlite::params;

use super::error::ImportsError;
use super::models::{SpotifyAuthUrlResponse, SpotifyPlaylistItem, SpotifyPlaylistListResponse};
use super::spotify_albums::{AlbumResolver, ProvenAlbum, SpotifyAlbum};
use super::spotify_client::{
    LIKED_SONGS, LIKED_SONGS_NAME, SpotifyClient, SpotifyError, TokenRefresher, best_image_url,
    playlist_track_count,
};
use super::spotify_oauth::SpotifyConnection;
use super::spotify_store::{CollectionsPlaylistBridge, SqliteSpotifyLinks};
use super::sql;
use crate::settings::{ConfigSpotifySettings, settings_failed};
use droppedneedle_catalog::collections::models::PlaylistTrack;
use droppedneedle_kernel::runtime_config::ConfigError;
use droppedneedle_providers::RequestPriority;
use droppedneedle_providers::spotify::models::{EntryTrack, Image, PlaylistInfo};

/// One imported track row.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ImportedTrack {
    /// Track title.
    pub track_name: String,
    /// Comma-joined artist names.
    pub artist_name: String,
    /// Album title.
    pub album_name: String,
    /// Resolved MusicBrainz release-group id, else empty.
    pub album_id: String,
    /// Chosen source type; empty until auto-link runs.
    pub source_type: String,
    /// Track number, when Spotify reports one.
    pub track_number: Option<i64>,
    /// Disc number, when Spotify reports one.
    pub disc_number: Option<i64>,
    /// Duration in whole seconds, when Spotify reports one.
    pub duration: Option<i64>,
    /// MB cover URL when resolved, else the Spotify image pick.
    pub cover_url: Option<String>,
    /// The recording the track's ISRC names on the proven release group,
    /// lowercase, when there is one: what a per-track request asks for.
    pub recording_mbid: Option<String>,
    /// Fork: the Spotify track id, when Spotify gave a valid one.
    pub spotify_track_id: Option<String>,
    /// Fork: the track's ISRC, normalised, when Spotify gave a valid one.
    pub isrc: Option<String>,
    /// Fork: the Spotify album id, when Spotify gave a well-formed one.
    pub spotify_album_id: Option<String>,
}

/// Fork: one populate's result.
#[derive(Debug, Clone, PartialEq)]
pub struct Populated {
    /// The Spotify snapshot the rows came from, when Spotify sent one.
    pub snapshot_id: Option<String>,
    /// The rows written, in playlist order.
    pub tracks: Vec<ImportedTrack>,
}

/// Fork: one listed playlist as the cache keeps it.
#[derive(Debug, Clone, PartialEq)]
struct ListedRow {
    id: String,
    name: String,
    description: String,
    owner_name: String,
    owned: bool,
    track_count: i64,
    cover_url: Option<String>,
    snapshot_id: Option<String>,
    listed_at: i64,
}

/// Fork: what a Liked Songs sync did.
#[derive(Debug, Clone, PartialEq)]
pub struct LikedSynced {
    /// The rows written and the version they came from.
    pub populated: Populated,
    /// Every page was read.
    pub complete: bool,
}

/// What a Spotify import step fails with.
#[derive(Debug)]
pub enum ImportFailure {
    /// The Spotify app settings do not read: the work waits until they are
    /// saved again.
    Settings(ConfigError),
    /// Spotify, the user's link or the store failed.
    Spotify(SpotifyError),
}

impl From<SpotifyError> for ImportFailure {
    fn from(error: SpotifyError) -> Self {
        Self::Spotify(error)
    }
}

/// Spotify import service: OAuth helpers, playlist listing, and the
/// populate worker the `spotify:import` job runs.
pub struct SpotifyImportService {
    client: SpotifyClient,
    settings: Arc<ConfigSpotifySettings>,
    connections: Arc<SqliteSpotifyLinks>,
    playlists: Arc<CollectionsPlaylistBridge>,
    resolver: Arc<AlbumResolver>,
}

/// Cover outcome the populate degrades on, never fails on.
#[derive(Debug, Clone, PartialEq)]
pub enum CoverOutcome {
    /// Stored the fetched bytes.
    Stored,
    /// A cover already existed; kept it.
    KeptExisting,
    /// Unusable or failed; the import is untouched.
    Skipped(String),
}

impl SpotifyImportService {
    /// Wall time in milliseconds, for a job's next try.
    pub fn now_ms(&self) -> i64 {
        self.connections.clock().now_ms()
    }

    /// Wire the service from its parts.
    pub fn new(
        client: SpotifyClient,
        settings: Arc<ConfigSpotifySettings>,
        connections: Arc<SqliteSpotifyLinks>,
        playlists: Arc<CollectionsPlaylistBridge>,
        resolver: Arc<AlbumResolver>,
    ) -> Self {
        Self {
            client,
            settings,
            connections,
            playlists,
            resolver,
        }
    }

    /// Build the authorize URL for one user and state. Requires the admin
    /// app to be enabled and complete; else a 400.
    pub fn auth_url(
        &self,
        redirect_uri: &str,
        state: &str,
    ) -> Result<SpotifyAuthUrlResponse, ImportsError> {
        let raw = self.settings.get_raw().map_err(settings_failed)?;
        if !raw.enabled || raw.client_id.is_empty() || raw.client_secret.expose().is_empty() {
            return Err(ImportsError::InvalidInput {
                message: "Spotify is not configured by the administrator".to_owned(),
            });
        }
        let auth_url = self
            .client
            .authorize_url(&raw.client_id, redirect_uri, state)
            .ok_or_else(|| ImportsError::internal(&"the spotify accounts address is unusable"))?;
        Ok(SpotifyAuthUrlResponse { auth_url })
    }

    /// Wakes after each saved change to the Spotify app settings.
    pub fn settings_changes(&self) -> tokio::sync::watch::Receiver<i64> {
        self.settings.subscribe()
    }

    /// One user's stored link, or `NotLinked`.
    async fn link(&self, user_id: &str) -> Result<SpotifyConnection, SpotifyError> {
        self.connections
            .get(user_id)
            .await?
            .ok_or(SpotifyError::NotLinked)
    }

    /// Refreshing API access over one user's link for work at `priority`,
    /// or the error the app settings do not read with.
    fn refresher(
        &self,
        user_id: &str,
        connection: SpotifyConnection,
        priority: RequestPriority,
    ) -> Result<TokenRefresher<'_>, ImportFailure> {
        let raw = self.settings.get_raw().map_err(ImportFailure::Settings)?;
        Ok(TokenRefresher::new(
            &self.client,
            self.connections.as_ref(),
            user_id,
            (&raw.client_id, raw.client_secret.expose()),
            connection,
            priority,
        ))
    }

    /// Fork: the Spotify client the library sync reads through.
    pub fn client(&self) -> &SpotifyClient {
        &self.client
    }

    /// Fork: refreshing API access over one user's link at `priority`,
    /// with whether the link carries the library scopes.
    pub async fn access(
        &self,
        user_id: &str,
        priority: RequestPriority,
    ) -> Result<(TokenRefresher<'_>, bool), ImportFailure> {
        let link = self.link(user_id).await?;
        let library = link.has_library_scopes();
        Ok((self.refresher(user_id, link, priority)?, library))
    }

    /// Owned playlists annotated with the imported mapping. Only playlists
    /// whose owner id matches the caller's Spotify id are listed; the id is
    /// fetched from `/me` when the link row does not carry it yet.
    ///
    /// Fork: the list is served from what was last listed (by this page or
    /// the sync), so a page view never calls Spotify. Spotify is read only
    /// with `refresh`, or when nothing was listed yet.
    pub async fn list_playlists(
        &self,
        user_id: &str,
        refresh: bool,
    ) -> Result<SpotifyPlaylistListResponse, ImportFailure> {
        let stored = self.link(user_id).await?;
        let library = stored.has_library_scopes();
        if !refresh && let Some(listing) = self.cached_listing(user_id, library).await? {
            return Ok(listing);
        }
        let mut spotify_user_id = stored.spotify_user_id.clone();
        // The listing answers a person waiting on the page.
        let refresher = self.refresher(user_id, stored, RequestPriority::UserInitiated)?;
        if spotify_user_id.is_empty() {
            spotify_user_id = self.client.current_user(&refresher).await?.id;
        }
        self.refresh_listing(user_id, &refresher, Some(&spotify_user_id))
            .await?;
        // Fork: Liked Songs, listed first by the page.
        if library {
            match self.client.liked_songs_count(&refresher).await {
                Ok(count) => self.keep_liked_count(user_id, count).await,
                Err(error) => tracing::info!(?error, "spotify liked songs unreadable"),
            }
        }
        Ok(self
            .cached_listing(user_id, library)
            .await?
            .unwrap_or(SpotifyPlaylistListResponse {
                playlists: Vec::new(),
                liked_songs: None,
                needs_reconnect: !library,
                listed_at: None,
            }))
    }

    /// Fork: read the caller's playlists at Spotify (`/me/playlists`, paged)
    /// and keep them for the page, answering each one's version and cover
    /// by Spotify id. With no `spotify_user_id` nothing is kept (ownership
    /// is unknown) but the versions still come back.
    pub async fn refresh_listing(
        &self,
        user_id: &str,
        refresher: &TokenRefresher<'_>,
        spotify_user_id: Option<&str>,
    ) -> Result<HashMap<String, PlaylistInfo>, SpotifyError> {
        let listed = self.client.user_playlists(refresher).await?;
        let now = self.now_ms();
        let mut infos = HashMap::new();
        let mut rows = Vec::new();
        for playlist in listed {
            let snapshot_id = playlist.snapshot_id.clone().filter(|id| !id.is_empty());
            rows.push(ListedRow {
                track_count: playlist_track_count(&playlist),
                cover_url: best_image_url(playlist.images.as_deref(), 250),
                owned: spotify_user_id.is_some_and(|me| playlist.owner.id.as_deref() == Some(me)),
                owner_name: playlist.owner.display_name.clone().unwrap_or_default(),
                description: playlist.description.clone().unwrap_or_default(),
                name: playlist.name.clone(),
                id: playlist.id.clone(),
                snapshot_id: snapshot_id.clone(),
                listed_at: now,
            });
            infos.insert(
                playlist.id.clone(),
                PlaylistInfo {
                    id: playlist.id,
                    images: playlist.images,
                    snapshot_id,
                },
            );
        }
        if spotify_user_id.is_some_and(|me| !me.is_empty()) {
            let user = user_id.to_owned();
            self.connections
                .db()
                .write("spotify.listed.keep", move |tx| {
                    tx.execute(sql::FORGET_LISTED.text(), params![user])?;
                    for (position, row) in rows.iter().enumerate() {
                        tx.execute(
                            sql::KEEP_LISTED.text(),
                            params![
                                user,
                                row.id,
                                i64::try_from(position).unwrap_or(i64::MAX),
                                row.name,
                                row.description,
                                row.owner_name,
                                i64::from(row.owned),
                                row.track_count,
                                row.cover_url,
                                row.snapshot_id,
                                row.listed_at
                            ],
                        )?;
                    }
                    Ok(())
                })
                .await
                .map_err(|error| SpotifyError::Store(format!("keep listed playlists: {error}")))?;
        }
        Ok(infos)
    }

    /// Fork: keep the Liked Songs count for the page.
    pub async fn keep_liked_count(&self, user_id: &str, count: i64) {
        let (user, now) = (user_id.to_owned(), self.now_ms());
        let done = self
            .connections
            .db()
            .write("spotify.listed.liked", move |tx| {
                tx.execute(
                    sql::KEEP_LISTED.text(),
                    params![
                        user,
                        LIKED_SONGS,
                        -1_i64,
                        LIKED_SONGS_NAME,
                        "",
                        "",
                        0_i64,
                        count,
                        Option::<String>::None,
                        Option::<String>::None,
                        now
                    ],
                )?;
                Ok(())
            })
            .await;
        if let Err(error) = done {
            tracing::warn!(%error, "spotify liked songs count not kept");
        }
    }

    async fn listed_rows(&self, user_id: &str) -> Result<Vec<ListedRow>, SpotifyError> {
        let user = user_id.to_owned();
        self.connections
            .db()
            .db()
            .read("spotify.listed.rows", move |conn| {
                let mut statement = conn.prepare_cached(sql::LISTED_PLAYLISTS.text())?;
                let rows = statement
                    .query_map(params![user], |row| {
                        Ok(ListedRow {
                            id: row.get(0)?,
                            name: row.get(1)?,
                            description: row.get(2)?,
                            owner_name: row.get(3)?,
                            owned: row.get::<_, i64>(4)? == 1,
                            track_count: row.get(5)?,
                            cover_url: row.get(6)?,
                            snapshot_id: row.get(7)?,
                            listed_at: row.get(8)?,
                        })
                    })?
                    .collect::<rusqlite::Result<Vec<ListedRow>>>()?;
                Ok::<_, droppedneedle_kernel::db::DbError>(rows)
            })
            .await
            .map_err(|error| SpotifyError::Store(format!("listed playlists: {error}")))
    }

    /// Fork: the page's list from what was last listed; `None` when nothing
    /// was (or Liked Songs was never counted for a link that may read it).
    async fn cached_listing(
        &self,
        user_id: &str,
        library: bool,
    ) -> Result<Option<SpotifyPlaylistListResponse>, SpotifyError> {
        let rows = self.listed_rows(user_id).await?;
        let liked = rows.iter().find(|row| row.id == LIKED_SONGS);
        let listed_at = rows
            .iter()
            .filter(|row| row.id != LIKED_SONGS)
            .map(|row| row.listed_at)
            .max();
        if listed_at.is_none() && rows.is_empty() {
            return Ok(None);
        }
        if library && liked.is_none() {
            return Ok(None);
        }
        let mut imported: HashMap<String, String> = HashMap::new();
        let refs = self
            .playlists
            .source_refs_for(user_id)
            .await
            .map_err(SpotifyError::Store)?;
        for (source_ref, id) in refs {
            if let Some(pid) = source_ref.strip_prefix("spotify:") {
                imported.insert(pid.to_owned(), id);
            }
        }
        let liked_songs = liked.filter(|_| library).map(|row| SpotifyPlaylistItem {
            id: LIKED_SONGS.to_owned(),
            name: LIKED_SONGS_NAME.to_owned(),
            description: String::new(),
            track_count: row.track_count,
            cover_url: None,
            owner: String::new(),
            imported_playlist_id: imported.get(LIKED_SONGS).cloned(),
        });
        let playlists = rows
            .into_iter()
            .filter(|row| row.id != LIKED_SONGS && row.owned)
            .map(|row| SpotifyPlaylistItem {
                imported_playlist_id: imported.get(&row.id).cloned(),
                track_count: row.track_count,
                cover_url: row.cover_url,
                owner: row.owner_name,
                description: row.description,
                name: row.name,
                id: row.id,
            })
            .collect();
        Ok(Some(SpotifyPlaylistListResponse {
            playlists,
            liked_songs,
            needs_reconnect: !library,
            listed_at,
        }))
    }

    /// Fork: a playlist's version and cover as last listed, `None` when it
    /// was not (or carried no version).
    async fn listed_info(&self, user_id: &str, spotify_playlist_id: &str) -> Option<PlaylistInfo> {
        let rows = self.listed_rows(user_id).await.ok()?;
        let row = rows
            .into_iter()
            .find(|row| row.id == spotify_playlist_id && row.snapshot_id.is_some())?;
        Some(PlaylistInfo {
            id: row.id,
            images: row.cover_url.map(|url| vec![Image { url, width: None }]),
            snapshot_id: row.snapshot_id,
        })
    }

    /// Ensure the internal record for one Spotify playlist: the
    /// existing id wins, else a record named
    /// `name` or `Spotify Playlist` under `spotify:{id}`.
    pub async fn ensure_playlist_record(
        &self,
        user_id: &str,
        spotify_playlist_id: &str,
        name: &str,
    ) -> Result<String, SpotifyError> {
        let source_ref = format!("spotify:{spotify_playlist_id}");
        if let Some(existing) = self
            .playlists
            .get_by_source_ref(&source_ref, user_id)
            .await
            .map_err(SpotifyError::Store)?
        {
            return Ok(existing);
        }
        let name = if name.is_empty() {
            "Spotify Playlist"
        } else {
            name
        };
        self.playlists
            .create(user_id, name, &source_ref)
            .await
            .map_err(SpotifyError::Store)
    }

    /// Populate one playlist: fetch metadata + tracks, resolve MBIDs,
    /// replace the track rows wholesale, then persist the cover
    /// best-effort. Returns the tracks written.
    pub async fn populate_playlist(
        &self,
        user_id: &str,
        spotify_playlist_id: &str,
        playlist_id: &str,
    ) -> Result<usize, ImportFailure> {
        self.populate(user_id, spotify_playlist_id, playlist_id)
            .await
            .map(|populated| populated.tracks.len())
    }

    /// [`Self::populate_playlist`], answering the rows written and the
    /// snapshot they came from (fork: what the playlist sync diffs).
    pub async fn populate(
        &self,
        user_id: &str,
        spotify_playlist_id: &str,
        playlist_id: &str,
    ) -> Result<Populated, ImportFailure> {
        // The import runs as a queued job after the route has answered, so
        // it waits its turn on the rate row instead of failing when Spotify
        // asks for a pause.
        let refresher = self.refresher(
            user_id,
            self.link(user_id).await?,
            RequestPriority::BackgroundSync,
        )?;
        // Fork: the cover and the version come from the listing the page
        // was built from, when it has them: only the items are read.
        let info = match self.listed_info(user_id, spotify_playlist_id).await {
            Some(info) if spotify_playlist_id != LIKED_SONGS => info,
            _ => {
                self.client
                    .playlist(&refresher, spotify_playlist_id)
                    .await?
            }
        };
        let tracks = self
            .client
            .playlist_tracks(&refresher, spotify_playlist_id)
            .await?;
        self.write_rows(
            user_id,
            spotify_playlist_id,
            playlist_id,
            &info,
            &tracks,
            Vec::new(),
        )
        .await
    }

    /// Fork: populate a synced playlist whose version the listing gave
    /// (`info`): only its items are read.
    pub async fn populate_listed(
        &self,
        user_id: &str,
        spotify_playlist_id: &str,
        playlist_id: &str,
        info: &PlaylistInfo,
    ) -> Result<Populated, ImportFailure> {
        let refresher = self.refresher(
            user_id,
            self.link(user_id).await?,
            RequestPriority::BackgroundSync,
        )?;
        let tracks = self
            .client
            .playlist_tracks(&refresher, spotify_playlist_id)
            .await?;
        self.write_rows(
            user_id,
            spotify_playlist_id,
            playlist_id,
            info,
            &tracks,
            Vec::new(),
        )
        .await
    }

    /// Fork: sync a Liked Songs playlist. The newest page is read first;
    /// when its version is `snapshot` nothing else is read and `None` comes
    /// back. Else, unless `full`, the read stops at the first page whose
    /// songs are all on the playlist already, and the older rows are kept
    /// as they are; with `full` (once a day) every page is read, so songs
    /// unliked further down go too.
    pub async fn sync_liked(
        &self,
        user_id: &str,
        playlist_id: &str,
        snapshot: Option<&str>,
        full: bool,
    ) -> Result<Option<LikedSynced>, ImportFailure> {
        let refresher = self.refresher(
            user_id,
            self.link(user_id).await?,
            RequestPriority::BackgroundSync,
        )?;
        let stored = self.playlists.entries(user_id, playlist_id).await?;
        let full = full || stored.is_empty();
        let known: HashSet<String> = stored
            .iter()
            .filter_map(|entry| entry.spotify_track_id.clone())
            .collect();
        let Some(read) = self
            .client
            .liked_changes(&refresher, snapshot, (!full).then_some(&known))
            .await?
        else {
            return Ok(None);
        };
        self.keep_liked_count(user_id, read.total).await;
        // The rows older than the last song read stay as they are.
        let tail = if read.complete {
            Vec::new()
        } else {
            let boundary = read
                .tracks
                .last()
                .and_then(|track| track.id.as_deref())
                .and_then(|id| {
                    stored
                        .iter()
                        .position(|entry| entry.spotify_track_id.as_deref() == Some(id))
                });
            match boundary {
                Some(at) => {
                    let albums = self.playlists.entry_spotify_albums(playlist_id).await?;
                    let read_ids: HashSet<&str> = read
                        .tracks
                        .iter()
                        .filter_map(|track| track.id.as_deref())
                        .collect();
                    stored[at + 1..]
                        .iter()
                        .filter(|entry| {
                            entry
                                .spotify_track_id
                                .as_deref()
                                .is_none_or(|id| !read_ids.contains(id))
                        })
                        .map(|entry| imported_from_entry(entry, albums.get(&entry.id)))
                        .collect()
                }
                None => Vec::new(),
            }
        };
        let info = PlaylistInfo {
            id: LIKED_SONGS.to_owned(),
            images: None,
            snapshot_id: Some(read.snapshot.clone()),
        };
        let populated = self
            .write_rows(user_id, LIKED_SONGS, playlist_id, &info, &read.tracks, tail)
            .await?;
        Ok(Some(LikedSynced {
            populated,
            complete: read.complete,
        }))
    }

    /// Resolve `tracks`, write them (then `tail`, kept as they were) as the
    /// playlist's rows, and keep the cover best-effort.
    async fn write_rows(
        &self,
        user_id: &str,
        spotify_playlist_id: &str,
        playlist_id: &str,
        info: &PlaylistInfo,
        tracks: &[EntryTrack],
        tail: Vec<ImportedTrack>,
    ) -> Result<Populated, ImportFailure> {
        let album_mbid = self.resolve_albums(tracks).await;
        let songs = self.resolve_tracks(tracks, &album_mbid).await;

        let rows: Vec<ImportedTrack> = tracks
            .iter()
            .map(|track| {
                let album = track.album.as_ref();
                let proven = album
                    .and_then(|album| album.id.as_deref())
                    .and_then(|id| album_mbid.get(id));
                // Fork: a song the album proof left unresolved, placed by
                // itself on its recording and the album it comes from.
                let alone = track.id.as_deref().and_then(|id| songs.get(id));
                let mut mbid = proven.map(|proven| proven.group.clone());
                let recording_mbid = proven.and_then(|proven| {
                    let isrc = track
                        .external_ids
                        .as_ref()
                        .and_then(|ids| ids.isrc.as_deref())?
                        .trim()
                        .to_ascii_uppercase();
                    proven.recordings.get(&isrc).map(|id| id.to_lowercase())
                });
                let recording_mbid = match (recording_mbid, alone) {
                    (Some(found), _) => Some(found),
                    (None, Some(alone)) => {
                        mbid = Some(alone.group.clone());
                        Some(alone.recording.clone())
                    }
                    (None, None) => None,
                };
                let cover_url = match &mbid {
                    Some(mbid) => Some(format!("/api/v3/covers/release-group/{mbid}?size=250")),
                    None => best_image_url(album.and_then(|album| album.images.as_deref()), 250),
                };
                ImportedTrack {
                    track_name: track.name.clone(),
                    artist_name: joined_artists(track),
                    album_name: album
                        .and_then(|album| album.name.clone())
                        .unwrap_or_default(),
                    album_id: mbid.unwrap_or_default(),
                    source_type: String::new(),
                    track_number: track.track_number,
                    disc_number: track.disc_number,
                    duration: track.duration_ms.map(|ms| ms / 1000),
                    cover_url,
                    recording_mbid,
                    spotify_track_id: track
                        .id
                        .as_deref()
                        .and_then(crate::requests::identities::normalize_spotify_track),
                    isrc: track
                        .external_ids
                        .as_ref()
                        .and_then(|ids| ids.isrc.as_deref())
                        .and_then(crate::requests::identities::normalize_isrc),
                    spotify_album_id: album
                        .and_then(|album| album.id.as_deref())
                        .filter(|id| {
                            id.len() == 22 && id.chars().all(|c| c.is_ascii_alphanumeric())
                        })
                        .map(str::to_owned),
                }
            })
            .collect();
        let mut rows = rows;
        rows.extend(tail);
        self.playlists
            .replace_tracks(user_id, playlist_id, &rows)
            .await?;
        if let CoverOutcome::Skipped(reason) = self
            .persist_cover(user_id, spotify_playlist_id, playlist_id, info)
            .await
        {
            tracing::debug!(%reason, "spotify playlist imported without a cover");
        }
        Ok(Populated {
            snapshot_id: info.snapshot_id.clone().filter(|id| !id.is_empty()),
            tracks: rows,
        })
    }

    /// The release group of each Spotify album on the playlist, keyed by
    /// Spotify album id; an album nothing proves is left out. Every
    /// ISRC the playlist has for an album counts toward its proof. A
    /// MusicBrainz failure stops the lookups for this import: the albums
    /// left are imported unresolved rather than waiting on a service that
    /// is down.
    async fn resolve_albums(&self, tracks: &[EntryTrack]) -> HashMap<String, ProvenAlbum> {
        let mut albums: Vec<(String, SpotifyAlbum)> = Vec::new();
        for track in tracks {
            let Some(album) = &track.album else { continue };
            let Some(album_id) = album.id.as_deref().filter(|id| !id.is_empty()) else {
                continue;
            };
            let at = match albums.iter().position(|(id, _)| id == album_id) {
                Some(at) => at,
                None => {
                    albums.push((
                        album_id.to_owned(),
                        SpotifyAlbum {
                            title: album.name.clone().unwrap_or_default(),
                            artist: first_artist(track),
                            isrcs: BTreeSet::new(),
                            spotify_id: album_id.to_owned(),
                        },
                    ));
                    albums.len() - 1
                }
            };
            if let Some(isrc) = track
                .external_ids
                .as_ref()
                .and_then(|ids| ids.isrc.as_deref())
            {
                albums[at].1.add_isrc(isrc);
            }
        }
        let mut resolved = HashMap::new();
        for (index, (album_id, album)) in albums.iter().enumerate() {
            match self.resolver.resolve(album).await {
                Ok(Some(group)) => {
                    resolved.insert(album_id.clone(), group);
                }
                Ok(None) => {
                    // Fork: last, the album's barcode, when the saved-album
                    // scan kept it from its bulk pages. Spotify is never
                    // asked for one album: it costs a call per album.
                    let code = self.resolver.kept_barcode(album_id).await.flatten();
                    if let Some(code) = code {
                        match self.resolver.resolve_barcode(album, &code).await {
                            Ok(Some(group)) => {
                                resolved.insert(album_id.clone(), group);
                            }
                            Ok(None) => {}
                            Err(error) => {
                                tracing::warn!(%error, "musicbrainz failed on a barcode lookup");
                                break;
                            }
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        %error,
                        unresolved = albums.len() - index,
                        "musicbrainz failed; spotify albums imported without a release group"
                    );
                    break;
                }
            }
        }
        resolved
    }

    /// Fork: the album and song resolver, for the want upgrade.
    pub fn resolver(&self) -> &AlbumResolver {
        &self.resolver
    }

    /// Fork: songs the album proof left without a recording, looked up
    /// one by one (`AlbumResolver::resolve_track`), by Spotify track id.
    async fn resolve_tracks(
        &self,
        tracks: &[EntryTrack],
        albums: &HashMap<String, ProvenAlbum>,
    ) -> HashMap<String, super::spotify_tracks::ProvenTrack> {
        let mut found = HashMap::new();
        for track in tracks {
            let Some(id) = track.id.as_deref().filter(|id| !id.is_empty()) else {
                continue;
            };
            let album = track.album.as_ref();
            let proven = album
                .and_then(|album| album.id.as_deref())
                .and_then(|id| albums.get(id));
            let isrc = track
                .external_ids
                .as_ref()
                .and_then(|ids| ids.isrc.as_deref())
                .map(|isrc| isrc.trim().to_ascii_uppercase());
            if proven.is_some_and(|proven| {
                isrc.as_ref()
                    .is_some_and(|isrc| proven.recordings.contains_key(isrc))
            }) {
                continue;
            }
            let song = super::spotify_tracks::SpotifySong {
                title: track.name.clone(),
                artists: track
                    .artists
                    .iter()
                    .filter_map(|artist| artist.name.clone())
                    .filter(|name| !name.is_empty())
                    .collect(),
                album: album
                    .and_then(|album| album.name.clone())
                    .unwrap_or_default(),
                seconds: track
                    .duration_ms
                    .and_then(|ms| u64::try_from(ms / 1000).ok()),
            };
            match self.resolver.resolve_track(&song).await {
                Ok(Some(placed)) => {
                    found.insert(id.to_owned(), placed);
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(%error, "musicbrainz failed; remaining songs imported without a recording");
                    break;
                }
            }
        }
        if !found.is_empty() {
            tracing::info!(
                songs = found.len(),
                "spotify songs placed on musicbrainz by title, artist and length"
            );
        }
        found
    }

    /// Store the picked provider image as the local cover. Any failure
    /// degrades and leaves the import untouched: artwork must never fail a
    /// playlist import, and no cover is normal.
    pub async fn persist_cover(
        &self,
        user_id: &str,
        spotify_playlist_id: &str,
        playlist_id: &str,
        info: &PlaylistInfo,
    ) -> CoverOutcome {
        let Some(cover_url) = best_image_url(info.images.as_deref(), 250) else {
            return CoverOutcome::Skipped("no cover offered".to_owned());
        };
        let fetched = match self
            .client
            .fetch_cover(&cover_url, RequestPriority::BackgroundSync)
            .await
        {
            Ok(fetched) => fetched,
            Err(cause) => {
                return CoverOutcome::Skipped(format!(
                    "cover fetch failed for {spotify_playlist_id}: {cause:?}"
                ));
            }
        };
        let Some((data, content_type)) = fetched else {
            return CoverOutcome::Skipped(format!(
                "cover rejected for {spotify_playlist_id} ({cover_url})"
            ));
        };
        match self
            .playlists
            .set_imported_cover(user_id, playlist_id, &data, &content_type)
            .await
        {
            Ok(true) => CoverOutcome::Stored,
            Ok(false) => CoverOutcome::KeptExisting,
            Err(cause) => CoverOutcome::Skipped(format!("cover write failed: {cause}")),
        }
    }
}

/// Fork: a stored playlist row as an import row again, for the Liked
/// Songs rows a sync keeps without reading them.
fn imported_from_entry(entry: &PlaylistTrack, spotify_album_id: Option<&String>) -> ImportedTrack {
    ImportedTrack {
        track_name: entry.track_name.clone(),
        artist_name: entry.artist_name.clone(),
        album_name: entry.album_name.clone(),
        album_id: entry.album_id.clone().unwrap_or_default(),
        source_type: entry.source_type.clone(),
        track_number: entry.track_number.map(i64::from),
        disc_number: entry.disc_number.map(i64::from),
        duration: entry.duration.map(|secs| secs.round() as i64),
        cover_url: entry.cover_url.clone(),
        recording_mbid: entry.recording_mbid.clone(),
        spotify_track_id: entry.spotify_track_id.clone(),
        isrc: entry.isrc.clone(),
        spotify_album_id: spotify_album_id.cloned(),
    }
}

/// The track's first credited artist, the one MusicBrainz credits first.
fn first_artist(track: &EntryTrack) -> String {
    track
        .artists
        .iter()
        .filter_map(|artist| artist.name.as_deref())
        .find(|name| !name.is_empty())
        .unwrap_or_default()
        .to_owned()
}

/// Comma-joined track artist names.
fn joined_artists(track: &EntryTrack) -> String {
    track
        .artists
        .iter()
        .filter_map(|artist| artist.name.as_deref())
        .filter(|name| !name.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}
