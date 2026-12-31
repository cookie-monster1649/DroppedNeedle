//! Native `/api/v3` import + health handlers and the router constructor.
//!
//! Handlers are thin: extract the caller, call one service, render the
//! shape. Status mapping lives in [`ImportsError`](super::error::ImportsError)'s
//! one mapping onto `ApiError`; query strings parse through [`ValidQuery`] and
//! bodies through [`ValidJson`] so malformed input stays inside the shared
//! envelope. [`routes`] mounts every handler in the group of its caller
//! extractor, so those routes 401 anonymously, and the Spotify OAuth
//! callback in the public group (bound to the starting browser by an
//! `HttpOnly` state cookie checked before any SQLite read). It exchanges
//! the code with the redirect URI stored next to the state at authorize
//! time.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, Request, State},
    http::{
        HeaderMap, HeaderValue, StatusCode,
        header::{CACHE_CONTROL, ORIGIN, PRAGMA},
    },
    response::{IntoResponse, Redirect, Response},
};
use droppedneedle_auth::routes::native::PeerAddr;
use droppedneedle_auth::session::{
    cookies::{self, SecureMark},
    cors,
    middleware::effective_origin,
    origin::named_origin,
    stated::StatedAddresses,
};
use droppedneedle_auth::{Admin, User};
use droppedneedle_kernel::config::TrustedProxies;
use droppedneedle_kernel::error::ApiError;
use droppedneedle_kernel::extract::{ValidJson, ValidQuery};
use droppedneedle_kernel::jobs::queue::JobError;
use droppedneedle_kernel::mount::{Routes, routes};
use droppedneedle_kernel::runtime_config::origin::Origin;
use serde::Deserialize;
use utoipa::IntoParams;

use super::error::ImportsError;
use super::health::DeemixStatusResponse;
use super::jobs::{ImportState, SpotifyImports};
use super::lidarr::{LIDARR_NOT_CONNECTED, LidarrClient, LidarrImportService, ServiceError};
use super::models::{
    LidarrArtistListResponse, LidarrConnectionSettings, LidarrImportRequest, LidarrImportResponse,
    LidarrTestResponse, SlskdStatusResponse, SpotifyAuthUrlResponse, SpotifyImportRequest,
    SpotifyImportResponse, SpotifyImportStatus, SpotifyPlaylistListQuery,
    SpotifyPlaylistListResponse, SpotifyRedirectUri, SpotifySettings, SpotifySyncState,
    SpotifySyncUpdate, UsenetStatusResponse,
};
use super::models::{
    SpotifyLibraryState, SpotifyLibraryUpdate, SpotifyResolution, SpotifyResolveQuery,
    SpotifySavedAlbumList,
};
use super::spotify::{ImportFailure, SpotifyImportService};
use super::spotify_albums::AlbumResolver;
use super::spotify_client::{SpotifyClient, SpotifyError, now_unix_secs};
use super::spotify_library::{LibraryError, SpotifyLibrary};
use super::spotify_oauth::{
    CookieSlot, PendingAuth, SPOTIFY_CALLBACK_PATH, STATE_TTL_SECS, SpotifyConnection,
    format_binding_cookie, mint_oauth_token, redirect_uri, spotify_state_cookie_path,
    state_storage_key, verify_binding_cookie,
};
use super::spotify_store::{CollectionsPlaylistBridge, SqliteSpotifyLinks, SqliteSpotifyStates};
use super::spotify_sync::{SpotifySyncs, SyncSettingError};
use crate::client_error::ClientError;
use crate::follows::Follows;
use crate::probes::LiveProbes;
use crate::requests::error::RequestsError;
use crate::settings::{ConfigLidarrSettings, ConfigSpotifySettings, settings_failed};

/// Every dependency the imports routes need, injected by constructor.
#[derive(Clone)]
pub struct ImportsDeps {
    /// Read-only Lidarr client (the two sanctioned GETs).
    pub lidarr: LidarrClient,
    /// Lidarr connection settings.
    pub lidarr_settings: Arc<ConfigLidarrSettings>,
    /// The follows the import writes.
    pub follows: Follows,
    /// Spotify API client over injected bases.
    pub spotify: SpotifyClient,
    /// Spotify app settings.
    pub spotify_settings: Arc<ConfigSpotifySettings>,
    /// Single-use OAuth states.
    pub spotify_states: Arc<SqliteSpotifyStates>,
    /// Per-user Spotify links.
    pub spotify_links: Arc<SqliteSpotifyLinks>,
    /// Imported playlists (`spotify:{id}` refs) and their rows.
    pub spotify_playlists: Arc<CollectionsPlaylistBridge>,
    /// Finds each imported album's MusicBrainz release group.
    pub resolver: Arc<AlbumResolver>,
    /// Queues Spotify imports on the jobs table and reads their state.
    pub spotify_imports: SpotifyImports,
    /// Fork: which imported playlists are kept in step with Spotify.
    pub spotify_syncs: SpotifySyncs,
    /// Fork: followed artists and saved albums kept in step, and pasted
    /// Spotify links resolved.
    pub spotify_library: Arc<SpotifyLibrary>,
    /// Fork: the playlist sync, which "Sync all now" runs for one user.
    pub spotify_sync: Arc<super::spotify_sync::SpotifySync>,
    /// Probes behind the download client status reads.
    pub probes: Arc<LiveProbes>,
    /// Deployment base path (between origin and callback, exactly once).
    pub base_path: String,
    /// Reverse proxies whose forwarded headers name this server's address.
    pub trusted_proxies: TrustedProxies,
    /// Admin-stated public addresses, so HTTPS sign-in behind an unlisted proxy
    /// still marks the Spotify binding cookie `Secure`.
    pub stated: StatedAddresses,
}

impl ImportsDeps {
    /// Lidarr import service over the wired stores.
    fn lidarr_service(&self) -> LidarrImportService {
        LidarrImportService::new(
            self.lidarr.clone(),
            self.lidarr_settings.clone(),
            self.follows.clone(),
        )
    }

    /// Spotify import service over the wired stores.
    fn spotify_service(&self) -> SpotifyImportService {
        SpotifyImportService::new(
            self.spotify.clone(),
            self.spotify_settings.clone(),
            self.spotify_links.clone(),
            self.spotify_playlists.clone(),
            self.resolver.clone(),
        )
    }
}

/// The imports, health and Spotify routes, in the group of each handler's
/// caller extractor. The Spotify OAuth callback is public: it is
/// state-token identified.
pub fn routes() -> Routes<ImportsDeps> {
    Routes::new()
        .admin(routes!(get_lidarr_config, put_lidarr_config))
        .admin(routes!(test_lidarr))
        .admin(routes!(list_lidarr_artists))
        .admin(routes!(import_lidarr))
        .admin(routes!(get_spotify_settings, put_spotify_settings))
        .admin(routes!(get_spotify_redirect_uri))
        .user(routes!(get_spotify_auth_url))
        .public(routes!(spotify_callback))
        .user(routes!(list_spotify_playlists))
        .user(routes!(import_spotify_playlist))
        .user(routes!(get_spotify_import_status))
        .user(routes!(get_spotify_sync, put_spotify_sync))
        .user(routes!(get_playlist_rows))
        .user(routes!(disconnect_spotify))
        // Fork: the Spotify library and pasted links.
        .user(routes!(get_spotify_library, put_spotify_library))
        .user(routes!(sync_spotify_artists))
        .user(routes!(sync_all_spotify))
        .user(routes!(list_spotify_saved_albums))
        .user(routes!(scan_spotify_saved_albums))
        .user(routes!(review_spotify_saved_albums))
        .user(routes!(resolve_spotify_link))
        .user(routes!(get_slskd_status))
        .admin(routes!(get_sabnzbd_status))
        .admin(routes!(get_nzbget_status))
        .admin(routes!(get_deemix_status))
}

/// Map a Lidarr service failure to the wire. Upstream detail reaches the
/// log only.
fn lidarr_failed(error: ServiceError) -> ImportsError {
    match error {
        ServiceError::Settings(error) => settings_failed(error),
        ServiceError::NotConnected => ImportsError::NotConfigured {
            message: LIDARR_NOT_CONNECTED.to_owned(),
        },
        ServiceError::Lidarr(
            error @ (ClientError::Auth { .. }
            | ClientError::NotFound { .. }
            | ClientError::BadRequest { .. }
            | ClientError::Redirected { .. }),
        ) => {
            tracing::warn!(%error, "lidarr import refused");
            ImportsError::LidarrMisconfigured {
                message: lidarr_message(&error),
            }
        }
        ServiceError::Lidarr(error) => ImportsError::Unavailable {
            cause: format!("lidarr import failed: {error}"),
        },
        ServiceError::Follows(RequestsError::Busy { operation }) => ImportsError::Busy {
            cause: format!("lidarr import follows: {operation}"),
        },
        ServiceError::Follows(cause) => ImportsError::internal(&format_args!(
            "lidarr import follow write failed: {cause:?}"
        )),
    }
}

/// What a person reads when a Lidarr call failed: one fixed sentence per
/// kind of failure, never the URL, the key or Lidarr's own words.
fn lidarr_message(error: &ClientError) -> String {
    match error {
        ClientError::Auth { .. } => "Lidarr rejected the API key. Check Settings -> General -> Security -> API Key in Lidarr.".to_owned(),
        ClientError::NotFound { .. } => {
            "Lidarr's API isn't at that address. Check the URL and any URL Base.".to_owned()
        }
        ClientError::BadRequest { .. } => {
            "Lidarr refused the request. Check that the URL points at Lidarr.".to_owned()
        }
        ClientError::Redirected { .. } => error.to_string(),
        ClientError::RateLimited { .. } => {
            "Lidarr is limiting requests. Try again in a minute.".to_owned()
        }
        ClientError::Decode { .. } => {
            "That address didn't answer as Lidarr does. Check the URL and any URL Base.".to_owned()
        }
        ClientError::Unavailable { .. } | ClientError::PeerOffline { .. } => {
            "Couldn't reach Lidarr. Check the URL and that Lidarr is running.".to_owned()
        }
    }
}

/// Masked Lidarr connection settings.
#[utoipa::path(get, tag = "imports", path = "/api/v3/acquire/lidarr-import/config",
    responses((status = 200, description = "Masked Lidarr settings", body = LidarrConnectionSettings)))]
pub async fn get_lidarr_config(
    State(deps): State<ImportsDeps>,
    _admin: Admin,
) -> Result<Json<LidarrConnectionSettings>, ApiError> {
    let settings = deps.lidarr_settings.get().map_err(settings_failed)?;
    Ok(Json(settings))
}

/// Save the Lidarr connection. A masked key preserves the stored one.
#[utoipa::path(put, tag = "imports", path = "/api/v3/acquire/lidarr-import/config",
    request_body = LidarrConnectionSettings,
    responses((status = 200, description = "Saved Lidarr settings", body = LidarrConnectionSettings)))]
pub async fn put_lidarr_config(
    State(deps): State<ImportsDeps>,
    _admin: Admin,
    ValidJson(body): ValidJson<LidarrConnectionSettings>,
) -> Result<Json<LidarrConnectionSettings>, ApiError> {
    deps.lidarr_settings.save(&body).await?;
    let settings = deps.lidarr_settings.get().map_err(settings_failed)?;
    Ok(Json(settings))
}

/// Test submitted Lidarr credentials against `system/status`: the
/// submitted url/key are probed so Test works before the first
/// save, a masked key resolves to the stored one, and reachable/bad-key
/// verdicts travel in the body, never as a leaked 5xx, never echoing the
/// URL or host.
#[utoipa::path(post, tag = "imports", path = "/api/v3/acquire/lidarr-import/test",
    request_body = LidarrConnectionSettings,
    responses((status = 200, description = "Lidarr probe verdict", body = LidarrTestResponse)))]
pub async fn test_lidarr(
    State(deps): State<ImportsDeps>,
    _admin: Admin,
    ValidJson(body): ValidJson<
        droppedneedle_kernel::runtime_config::Masked<LidarrConnectionSettings>,
    >,
) -> Result<Json<LidarrTestResponse>, ApiError> {
    let resolved = deps.lidarr_settings.unmask(body)?;
    let verdict = match deps
        .lidarr
        .system_status(&resolved.url, resolved.api_key.expose())
        .await
    {
        Err(error) => {
            tracing::warn!(%error, "lidarr test probe failed");
            Json(LidarrTestResponse {
                valid: false,
                version: None,
                message: lidarr_message(&error),
            })
        }
        Ok(status) => Json(LidarrTestResponse {
            valid: true,
            version: if status.version.is_empty() {
                None
            } else {
                Some(status.version.clone())
            },
            message: if status.version.is_empty() {
                "Connected".to_owned()
            } else {
                format!("Connected - Lidarr v{}", status.version)
            },
        }),
    };
    Ok(verdict)
}

/// Monitored Lidarr artists annotated for the caller.
#[utoipa::path(get, tag = "imports", path = "/api/v3/acquire/lidarr-import/artists",
    responses(
        (status = 200, description = "Import candidates", body = LidarrArtistListResponse),
        (status = 409, description = "Lidarr refused the key or the request, or is not at that address (LIDARR_MISCONFIGURED)"),
    ))]
pub async fn list_lidarr_artists(
    State(deps): State<ImportsDeps>,
    admin: Admin,
) -> Result<Json<LidarrArtistListResponse>, ApiError> {
    let artists = deps
        .lidarr_service()
        .list_candidates(admin.user_id())
        .await
        .map_err(lidarr_failed)?;
    Ok(Json(artists))
}

/// Import selected Lidarr artists into the caller's follows.
#[utoipa::path(post, tag = "imports", path = "/api/v3/acquire/lidarr-import/import",
    request_body = LidarrImportRequest,
    responses(
        (status = 200, description = "Import summary", body = LidarrImportResponse),
        (status = 409, description = "Lidarr refused the key or the request, or is not at that address (LIDARR_MISCONFIGURED)"),
    ))]
pub async fn import_lidarr(
    State(deps): State<ImportsDeps>,
    admin: Admin,
    ValidJson(body): ValidJson<LidarrImportRequest>,
) -> Result<Json<LidarrImportResponse>, ApiError> {
    let summary = deps
        .lidarr_service()
        .import_artists(admin.user_id(), &body.selected_mbids)
        .await
        .map_err(lidarr_failed)?;
    Ok(Json(summary))
}

/// Masked Spotify app settings.
#[utoipa::path(get, tag = "imports", path = "/api/v3/acquire/spotify/settings",
    responses((status = 200, description = "Masked Spotify settings", body = SpotifySettings)))]
pub async fn get_spotify_settings(
    State(deps): State<ImportsDeps>,
    _admin: Admin,
) -> Result<Json<SpotifySettings>, ApiError> {
    let settings = deps.spotify_settings.get().map_err(settings_failed)?;
    Ok(Json(settings))
}

/// Save the Spotify app settings. A masked secret preserves the stored
/// one; a non-absolute redirect origin is a 400.
#[utoipa::path(put, tag = "imports", path = "/api/v3/acquire/spotify/settings",
    request_body = SpotifySettings,
    responses((status = 200, description = "Saved Spotify settings", body = SpotifySettings)))]
pub async fn put_spotify_settings(
    State(deps): State<ImportsDeps>,
    _admin: Admin,
    ValidJson(body): ValidJson<SpotifySettings>,
) -> Result<Json<SpotifySettings>, ApiError> {
    deps.spotify_settings.save(&body).await?;
    let settings = deps.spotify_settings.get().map_err(settings_failed)?;
    Ok(Json(settings))
}

/// The computed OAuth redirect URI, for the admin to register.
#[utoipa::path(get, tag = "imports", path = "/api/v3/acquire/spotify/redirect-uri",
    responses(
        (status = 200, description = "OAuth redirect URI", body = SpotifyRedirectUri),
        (status = 400, description = "No Redirect Origin is set and the request names no address to build one from"),
    ))]
pub async fn get_spotify_redirect_uri(
    State(deps): State<ImportsDeps>,
    _admin: Admin,
    request: Request,
) -> Result<Json<SpotifyRedirectUri>, ApiError> {
    Ok(Json(SpotifyRedirectUri {
        redirect_uri: callback_uri(&deps, &request)?,
    }))
}

/// What a caller reads when the callback address cannot be built.
const NO_CALLBACK_ADDRESS: &str = "DroppedNeedle could not work out its own address for the \
     Spotify link. An admin needs to fill in Redirect address under Settings > Services, Spotify.";

/// The redirect URI this server sends Spotify. Without a configured origin
/// it is built on the address the session origin check works out for this
/// request, so forwarded headers count only from a trusted proxy. A request
/// that names no address is refused instead of guessed at.
fn callback_uri(deps: &ImportsDeps, request: &Request) -> Result<String, ImportsError> {
    let configured = deps
        .spotify_settings
        .get_raw()
        .map_err(settings_failed)?
        .spotify_redirect_origin;
    let base = if configured.trim().is_empty() {
        effective_origin(request, &deps.trusted_proxies)
            .map(|origin| origin.serialized())
            .ok_or_else(|| ImportsError::InvalidInput {
                message: NO_CALLBACK_ADDRESS.to_owned(),
            })?
    } else {
        String::new()
    };
    Ok(redirect_uri(
        SPOTIFY_CALLBACK_PATH,
        &configured,
        &base,
        &deps.base_path,
    ))
}

/// Authorize URL for the caller's Spotify link flow. Requires the admin
/// app to be enabled and complete, and binds the state to this browser with
/// an `HttpOnly` cookie.
#[utoipa::path(post, tag = "imports", path = "/api/v3/acquire/spotify/auth/url",
    responses(
        (status = 200, description = "Authorize URL", body = SpotifyAuthUrlResponse),
        (status = 400, description = "Spotify is not set up, no Redirect Origin is set and the request names no address to build one from, or the browser address does not match the configured Redirect Origin"),
    ))]
pub async fn get_spotify_auth_url(
    State(deps): State<ImportsDeps>,
    User(principal): User,
    peer: PeerAddr,
    request: Request,
) -> Result<Response, ApiError> {
    let uri = callback_uri(&deps, &request)?;
    let scheme = request.uri().scheme_str().unwrap_or("http");
    let secure = cookies::secure_for_sign_in(
        scheme,
        request.headers(),
        deps.trusted_proxies.is_trusted(peer.0),
        &deps.stated,
    );
    check_cookie_jar_preflight(&deps, &request, &uri, secure)?;
    let state = mint_oauth_token().map_err(|cause| ImportsError::internal(&cause))?;
    let nonce = mint_oauth_token().map_err(|cause| ImportsError::internal(&cause))?;
    let body = deps.spotify_service().auth_url(&uri, &state)?;
    let slot = CookieSlot::from_secure(secure.is_secure());
    let binding_key = state_storage_key(slot, &state, &nonce);
    let pending = PendingAuth {
        user_id: principal.user_id().to_owned(),
        redirect_uri: uri,
    };
    deps.spotify_states
        .store_state(&binding_key, &pending)
        .await
        .map_err(|cause| ImportsError::internal(&cause))?;
    let mut response = Json(body).into_response();
    let cookie_value = format_binding_cookie(&state, &nonce);
    let cookie_path = spotify_state_cookie_path(&deps.base_path);
    for value in
        cookies::SPOTIFY_STATE_COOKIE.set(&cookie_value, &cookie_path, STATE_TTL_SECS, secure)
    {
        cookies::push_set_cookie(response.headers_mut(), &value);
    }
    insert_no_store(response.headers_mut());
    Ok(response)
}

/// Verify that the browser's cookie jar for this `POST /auth/url` request will
/// carry `SPOTIFY_STATE_COOKIE` back to `callback_uri`. Runs only when a
/// browser `Origin` or `Referer` header is present so headless Bearer callers
/// stay unaffected.
fn check_cookie_jar_preflight(
    deps: &ImportsDeps,
    request: &Request,
    callback_uri: &str,
    secure: SecureMark,
) -> Result<(), ImportsError> {
    let raw_origin = request
        .headers()
        .get(ORIGIN)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let cookie_jar_origin =
        if cfg!(debug_assertions) && raw_origin.is_some_and(cors::is_debug_origin) {
            effective_origin(request, &deps.trusted_proxies)
        } else {
            named_origin(request.headers())
        };
    let Some(jar) = cookie_jar_origin else {
        return Ok(());
    };
    let Some(cb) = Origin::from_url(callback_uri) else {
        return Err(ImportsError::InvalidInput {
            message: NO_CALLBACK_ADDRESS.to_owned(),
        });
    };
    if !jar.same_host(&cb) {
        return Err(ImportsError::InvalidInput {
            message:
                "Open DroppedNeedle at the configured Spotify redirect address to connect Spotify."
                    .to_owned(),
        });
    }
    if secure.is_secure() && !cb.is_https() {
        return Err(ImportsError::InvalidInput {
            message: "The configured Spotify redirect address uses http:// while you are connected over https://. Update Redirect address under Settings > Services, Spotify."
                .to_owned(),
        });
    }
    Ok(())
}

/// Stamp `Cache-Control: no-store` and `Pragma: no-cache` on OAuth start and
/// redirect responses.
fn insert_no_store(headers: &mut HeaderMap) {
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(PRAGMA, HeaderValue::from_static("no-cache"));
}

/// Single exit point for every Spotify callback redirect: normalizes
/// `base_path`, preserves `307 Temporary Redirect`, adds `no-store` /
/// `no-cache`, and clears both cookie names only when requested.
fn spotify_redirect(base_path: &str, suffix: &str, clear_cookie: bool) -> Response {
    let location = format!("{}{suffix}", base_path.trim_end_matches('/'));
    let mut response = Redirect::temporary(&location).into_response();
    insert_no_store(response.headers_mut());
    if clear_cookie {
        let path = spotify_state_cookie_path(base_path);
        for value in cookies::SPOTIFY_STATE_COOKIE.clear(&path) {
            cookies::push_set_cookie(response.headers_mut(), &value);
        }
    }
    response
}

/// OAuth callback query (`code`, `state`, `error`, all optional).
#[derive(Debug, Clone, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SpotifyCallbackQuery {
    /// Authorization code from Spotify.
    pub code: Option<String>,
    /// Round-tripped state token.
    pub state: Option<String>,
    /// Provider-side error, when the user declined.
    pub error: Option<String>,
}

/// Spotify OAuth callback. Browser-bound via `SPOTIFY_STATE_COOKIE`, so it
/// sits outside the session gate and every outcome redirects to the profile
/// page with `spotify=connected` or `spotify=error` and an optional `reason`.
#[utoipa::path(get, tag = "imports", path = "/api/v3/acquire/spotify/auth/callback",
    params(SpotifyCallbackQuery),
    responses((status = 307, description = "Redirect to the profile page")))]
pub async fn spotify_callback(
    State(deps): State<ImportsDeps>,
    headers: HeaderMap,
    ValidQuery(query): ValidQuery<SpotifyCallbackQuery>,
) -> Response {
    finish_spotify_link(&deps, &headers, query).await
}

/// Verify the browser-binding cookie before touching SQLite, consume the
/// slot-bound state, exchange the code with the redirect URI stored at
/// authorize time (Spotify rejects any other), read the Spotify profile,
/// and store the link.
async fn finish_spotify_link(
    deps: &ImportsDeps,
    headers: &HeaderMap,
    query: SpotifyCallbackQuery,
) -> Response {
    let raw_cookie = cookies::SPOTIFY_STATE_COOKIE.read_marked(headers);
    if query.error.is_some() {
        let Some((cookie, is_secure)) = raw_cookie else {
            return spotify_redirect(&deps.base_path, "/profile?spotify=error", false);
        };
        let Some(state) = query.state.as_deref() else {
            return spotify_redirect(&deps.base_path, "/profile?spotify=error", true);
        };
        let Some(nonce) = verify_binding_cookie(&cookie, state) else {
            return spotify_redirect(&deps.base_path, "/profile?spotify=error", false);
        };
        let binding_key = state_storage_key(CookieSlot::from_secure(is_secure), state, nonce);
        if let Err(cause) = deps.spotify_states.consume_state(&binding_key).await {
            tracing::warn!(%cause, "spotify state cleanup after provider error failed");
        }
        return spotify_redirect(&deps.base_path, "/profile?spotify=error", true);
    }
    let (Some(code), Some(state)) = (query.code.as_deref(), query.state.as_deref()) else {
        return spotify_redirect(&deps.base_path, "/profile?spotify=error", false);
    };
    let Some((cookie, is_secure)) = raw_cookie else {
        return spotify_redirect(
            &deps.base_path,
            "/profile?spotify=error&reason=state",
            false,
        );
    };
    let Some(nonce) = verify_binding_cookie(&cookie, state) else {
        return spotify_redirect(
            &deps.base_path,
            "/profile?spotify=error&reason=state",
            false,
        );
    };
    let binding_key = state_storage_key(CookieSlot::from_secure(is_secure), state, nonce);
    let pending = match deps.spotify_states.consume_state(&binding_key).await {
        Ok(Some(pending)) => pending,
        Ok(None) => {
            return spotify_redirect(&deps.base_path, "/profile?spotify=error&reason=state", true);
        }
        Err(cause) => {
            tracing::error!(%cause, "spotify state lookup failed");
            return spotify_redirect(&deps.base_path, "/profile?spotify=error", true);
        }
    };
    // The settings read logs a section that does not read.
    let Ok(raw) = deps.spotify_settings.get_raw() else {
        return spotify_redirect(&deps.base_path, "/profile?spotify=error", true);
    };
    let grant = match deps
        .spotify
        .exchange_code(
            &raw.client_id,
            raw.client_secret.expose(),
            code,
            &pending.redirect_uri,
        )
        .await
    {
        Ok(grant) => grant,
        Err(cause) => {
            tracing::warn!(?cause, "spotify token exchange failed");
            return spotify_redirect(&deps.base_path, "/profile?spotify=error&reason=token", true);
        }
    };
    let me = match deps.spotify.profile(&grant.access_token).await {
        Ok(me) => me,
        Err(cause) => {
            tracing::warn!(?cause, "spotify callback /me failed");
            return spotify_redirect(
                &deps.base_path,
                "/profile?spotify=error&reason=network",
                true,
            );
        }
    };
    let (username, spotify_user_id) = match me {
        Some(me) => (me.display_name.unwrap_or_else(|| me.id.clone()), me.id),
        None => ("Spotify".to_owned(), String::new()),
    };
    // Spotify gives every scope asked for or none, so a code grant that
    // names none was granted the list asked for.
    let link = SpotifyConnection {
        access_token: grant.access_token,
        refresh_token: grant.refresh_token.unwrap_or_default(),
        expires_at_unix: now_unix_secs(deps.spotify_links.clock().as_ref()) + grant.expires_in_secs,
        username,
        spotify_user_id,
        scope: grant.scope.unwrap_or_default(),
    };
    if let Err(cause) = deps.spotify_links.upsert(&pending.user_id, &link).await {
        tracing::error!(%cause, "spotify link write failed");
        return spotify_redirect(&deps.base_path, "/profile?spotify=error", true);
    }
    spotify_redirect(&deps.base_path, "/profile?spotify=connected", true)
}

/// Unlink the caller's Spotify account.
/// Idempotent: no link reads as done too.
#[utoipa::path(delete, tag = "imports", path = "/api/v3/me/connections/spotify",
    responses(
        (status = 204, description = "Unlinked"),
        (status = 401, description = "Not authenticated"),
    ))]
pub async fn disconnect_spotify(
    State(deps): State<ImportsDeps>,
    User(principal): User,
) -> Result<StatusCode, ApiError> {
    let removed = deps
        .spotify_links
        .remove(principal.user_id())
        .await
        .map_err(|cause| ImportsError::internal(&cause))?;
    if removed {
        tracing::info!(user_id = %principal.user_id(), "spotify link removed");
    }
    Ok(StatusCode::NO_CONTENT)
}

/// The caller's owned Spotify playlists. Unlinked reads as a 400,
/// upstream permission/missing refusals as 403/404, and other upstream
/// failures as a 502. Fork: served from the last listing; Spotify
/// is read only with `refresh=true` (or when nothing was listed yet).
#[utoipa::path(get, tag = "imports", path = "/api/v3/acquire/spotify/playlists",
    params(SpotifyPlaylistListQuery),
    responses(
        (status = 200, description = "Owned playlists", body = SpotifyPlaylistListResponse),
        (status = 403, description = "Spotify refused access"),
        (status = 404, description = "Spotify resource not found"),
        (status = 503, description = "Spotify is rate limiting this server")
    ))]
pub async fn list_spotify_playlists(
    State(deps): State<ImportsDeps>,
    User(principal): User,
    ValidQuery(query): ValidQuery<SpotifyPlaylistListQuery>,
) -> Result<Json<SpotifyPlaylistListResponse>, ApiError> {
    let playlists = deps
        .spotify_service()
        .list_playlists(principal.user_id(), query.refresh)
        .await
        .map_err(|error| match error {
            ImportFailure::Settings(error) => settings_failed(error),
            ImportFailure::Spotify(error) => spotify_failed(error),
        })?;
    Ok(Json(playlists))
}

/// Map a Spotify service failure to the wire (400 not-linked, 502
/// upstream); store failures are server
/// faults.
fn spotify_failed(error: SpotifyError) -> ImportsError {
    match error {
        SpotifyError::NotLinked => ImportsError::NotConfigured {
            message: "Spotify account not linked".to_owned(),
        },
        SpotifyError::Unavailable(detail) => ImportsError::Unavailable {
            cause: format!("spotify playlist list failed: {detail}"),
        },
        SpotifyError::RateLimited { retry_after, .. } => ImportsError::SpotifyPaced { retry_after },
        SpotifyError::Store(cause) => ImportsError::internal(&cause),
        SpotifyError::Busy => ImportsError::Busy {
            cause: "spotify store busy".to_owned(),
        },
    }
}

/// Map a jobs table failure to the wire, keeping busy a 503.
fn job_failed(error: JobError) -> ImportsError {
    if error.is_busy() {
        ImportsError::Busy {
            cause: error.to_string(),
        }
    } else {
        ImportsError::internal(&error)
    }
}

/// Longest Spotify playlist id an import accepts. Spotify's are 22
/// characters; the bound keeps the job key within what the jobs table
/// holds.
const MAX_SPOTIFY_ID: usize = 64;

/// Start a Spotify playlist import: ensure the internal record, queue the
/// import job unless one for this playlist is already queued or running,
/// and answer the id at once.
#[utoipa::path(post, tag = "imports", path = "/api/v3/acquire/spotify/playlists/{id}/import",
    params(("id" = String, Path, description = "Spotify playlist id")),
    request_body = SpotifyImportRequest,
    responses((status = 200, description = "Import acknowledgement", body = SpotifyImportResponse)))]
pub async fn import_spotify_playlist(
    State(deps): State<ImportsDeps>,
    User(principal): User,
    Path(id): Path<String>,
    ValidJson(body): ValidJson<SpotifyImportRequest>,
) -> Result<Json<SpotifyImportResponse>, ApiError> {
    if id.trim().is_empty() || id.chars().count() > MAX_SPOTIFY_ID {
        return Err(ImportsError::InvalidInput {
            message: "Spotify playlist id is not valid".to_owned(),
        }
        .into());
    }
    // The import needs the Spotify app settings: while they do not read it
    // is refused here rather than queued.
    deps.spotify_settings.get_raw().map_err(settings_failed)?;
    let playlist_id = deps
        .spotify_service()
        .ensure_playlist_record(principal.user_id(), &id, &body.name)
        .await
        .map_err(spotify_failed)?;
    deps.spotify_imports
        .start(principal.user_id(), &id, &playlist_id)
        .await
        .map_err(job_failed)?;
    Ok(Json(SpotifyImportResponse { playlist_id }))
}

/// Fork: where the newest Spotify import into one of the caller's
/// playlists stands: the playlist page shows a loading state while it runs
/// and the error, with a retry, when it failed.
#[utoipa::path(get, tag = "imports", path = "/api/v3/acquire/spotify/imports/{playlist_id}",
    params(("playlist_id" = String, Path, description = "Internal playlist id")),
    responses(
        (status = 200, description = "Import status", body = SpotifyImportStatus),
        (status = 404, description = "Not the caller's playlist"),
    ))]
pub async fn get_spotify_import_status(
    State(deps): State<ImportsDeps>,
    User(principal): User,
    Path(playlist_id): Path<String>,
) -> Result<Json<SpotifyImportStatus>, ApiError> {
    let Some(spotify_id) = deps
        .spotify_syncs
        .spotify_id(principal.user_id(), &playlist_id)
        .await
        .map_err(sync_failed)?
    else {
        return Ok(Json(SpotifyImportStatus {
            state: "none".to_owned(),
            message: None,
        }));
    };
    let state = deps
        .spotify_imports
        .state(principal.user_id(), &spotify_id)
        .await
        .map_err(|error| sync_failed(SyncSettingError::Store(error)))?;
    let (state, message) = match state {
        None => ("none", None),
        Some(ImportState::Running) => ("running", None),
        Some(ImportState::Done) => ("done", None),
        Some(ImportState::Error { message }) => ("failed", Some(message)),
    };
    Ok(Json(SpotifyImportStatus {
        state: state.to_owned(),
        message,
    }))
}

/// Map a sync setting failure to the wire.
fn sync_failed(error: SyncSettingError) -> ImportsError {
    match error {
        SyncSettingError::NotFound => ImportsError::NotFound,
        SyncSettingError::NotSpotify => ImportsError::Conflict {
            message: "Only playlists imported from Spotify can sync with it".to_owned(),
        },
        SyncSettingError::Store(
            error @ (droppedneedle_kernel::db::DbError::Busy { .. }
            | droppedneedle_kernel::db::DbError::LaneClosed),
        ) => ImportsError::Busy {
            cause: error.to_string(),
        },
        SyncSettingError::Store(error) => ImportsError::internal(&error),
    }
}

/// Fork: whether one of the caller's playlists imported from Spotify is
/// kept in step with Spotify.
#[utoipa::path(get, tag = "imports", path = "/api/v3/acquire/spotify/synced/{playlist_id}",
    params(("playlist_id" = String, Path, description = "Internal playlist id")),
    responses(
        (status = 200, description = "Sync setting", body = SpotifySyncState),
        (status = 404, description = "Not the caller's playlist"),
    ))]
pub async fn get_spotify_sync(
    State(deps): State<ImportsDeps>,
    User(principal): User,
    Path(playlist_id): Path<String>,
) -> Result<Json<SpotifySyncState>, ApiError> {
    let setting = deps
        .spotify_syncs
        .get(principal.user_id(), &playlist_id)
        .await
        .map_err(sync_failed)?;
    Ok(Json(sync_state(setting)))
}

/// Fork: turn sync with Spotify on or off for one of the caller's
/// playlists imported from Spotify.
#[utoipa::path(put, tag = "imports", path = "/api/v3/acquire/spotify/synced/{playlist_id}",
    params(("playlist_id" = String, Path, description = "Internal playlist id")),
    request_body = SpotifySyncUpdate,
    responses(
        (status = 200, description = "Sync setting", body = SpotifySyncState),
        (status = 404, description = "Not the caller's playlist"),
        (status = 409, description = "Sync asked for on a playlist not from Spotify"),
    ))]
pub async fn put_spotify_sync(
    State(deps): State<ImportsDeps>,
    User(principal): User,
    Path(playlist_id): Path<String>,
    ValidJson(body): ValidJson<SpotifySyncUpdate>,
) -> Result<Json<SpotifySyncState>, ApiError> {
    deps.spotify_syncs
        .set(
            principal.user_id(),
            &playlist_id,
            body.enabled,
            body.auto_request,
        )
        .await
        .map_err(sync_failed)?;
    let setting = deps
        .spotify_syncs
        .get(principal.user_id(), &playlist_id)
        .await
        .map_err(sync_failed)?;
    Ok(Json(sync_state(setting)))
}

fn sync_state(setting: Option<super::spotify_sync::SyncSetting>) -> SpotifySyncState {
    match setting {
        Some(setting) => SpotifySyncState {
            enabled: true,
            auto_request: setting.auto_request,
            checked_at: setting.checked_at,
            last_error: setting.last_error,
        },
        None => SpotifySyncState {
            enabled: false,
            auto_request: false,
            checked_at: None,
            last_error: None,
        },
    }
}

/// Live slskd client status (any signed-in user may read it).
#[utoipa::path(get, tag = "imports", path = "/api/v3/acquire/slskd/status",
    responses((status = 200, description = "slskd status", body = SlskdStatusResponse)))]
pub async fn get_slskd_status(
    State(deps): State<ImportsDeps>,
    _user: User,
) -> Json<SlskdStatusResponse> {
    Json(super::health::slskd_status(deps.probes.as_ref()))
}

/// Live SABnzbd status against the saved config (admin only).
#[utoipa::path(get, tag = "imports", path = "/api/v3/acquire/sabnzbd/status",
    responses((status = 200, description = "SABnzbd status", body = UsenetStatusResponse)))]
pub async fn get_sabnzbd_status(
    State(deps): State<ImportsDeps>,
    _admin: Admin,
) -> Json<UsenetStatusResponse> {
    Json(super::health::usenet_status(deps.probes.sabnzbd()))
}

/// Live NZBGet status against the saved config (admin only).
#[utoipa::path(get, tag = "imports", path = "/api/v3/acquire/nzbget/status",
    responses((status = 200, description = "NZBGet status", body = UsenetStatusResponse)))]
pub async fn get_nzbget_status(
    State(deps): State<ImportsDeps>,
    _admin: Admin,
) -> Json<UsenetStatusResponse> {
    Json(super::health::usenet_status(deps.probes.nzbget()))
}

/// Deemix's status from the last check of the saved config (admin only).
#[utoipa::path(get, tag = "imports", path = "/api/v3/acquire/deemix/status",
    responses((status = 200, description = "Deemix status", body = DeemixStatusResponse)))]
pub async fn get_deemix_status(
    State(deps): State<ImportsDeps>,
    _admin: Admin,
) -> Json<DeemixStatusResponse> {
    Json(deps.probes.deemix_status())
}

/// Fork: where each entry of one of the caller's playlists stands (in the
/// library, missing, requested, fetching, held, failed), for the playlist
/// page's per-row status.
#[utoipa::path(get, tag = "imports", path = "/api/v3/acquire/playlists/{playlist_id}/rows",
    params(("playlist_id" = String, Path, description = "Internal playlist id")),
    responses(
        (status = 200, description = "Entry states", body = super::playlist_rows::PlaylistRowsResponse),
        (status = 404, description = "Not the caller's playlist"),
    ))]
pub async fn get_playlist_rows(
    State(deps): State<ImportsDeps>,
    User(principal): User,
    Path(playlist_id): Path<String>,
) -> Result<Json<super::playlist_rows::PlaylistRowsResponse>, ApiError> {
    let rows = super::playlist_rows::playlist_rows(
        deps.spotify_syncs.db(),
        principal.user_id(),
        &playlist_id,
    )
    .await
    .map_err(|error| match error {
        error @ (droppedneedle_kernel::db::DbError::Busy { .. }
        | droppedneedle_kernel::db::DbError::LaneClosed) => ImportsError::Busy {
            cause: error.to_string(),
        },
        error => ImportsError::internal(&error),
    })?
    .ok_or(ImportsError::NotFound)?;
    Ok(Json(super::playlist_rows::PlaylistRowsResponse { rows }))
}

/// Fork: map a library failure to the wire.
fn library_failed(error: LibraryError) -> ImportsError {
    match error {
        LibraryError::Import(ImportFailure::Settings(error)) => settings_failed(error),
        LibraryError::Import(ImportFailure::Spotify(error)) => spotify_failed(error),
        LibraryError::NeedsReconnect => ImportsError::Conflict {
            message: LibraryError::NeedsReconnect.message(),
        },
        LibraryError::Resolve(error) => ImportsError::Unavailable {
            cause: format!("spotify link resolution failed: {error}"),
        },
        LibraryError::Store(cause) => ImportsError::internal(&cause),
    }
}

/// Fork: the caller's Spotify library sync: toggles, Spotify's counts,
/// and whether the link needs reconnecting for library access.
#[utoipa::path(get, tag = "imports", path = "/api/v3/acquire/spotify/library",
    responses(
        (status = 200, description = "Library sync state", body = SpotifyLibraryState),
        (status = 400, description = "Spotify not linked"),
    ))]
pub async fn get_spotify_library(
    State(deps): State<ImportsDeps>,
    User(principal): User,
) -> Result<Json<SpotifyLibraryState>, ApiError> {
    let state = deps
        .spotify_library
        .state(principal.user_id())
        .await
        .map_err(library_failed)?;
    Ok(Json(state))
}

/// Fork: turn the followed-artist and saved-album syncs on or off.
#[utoipa::path(put, tag = "imports", path = "/api/v3/acquire/spotify/library",
    request_body = SpotifyLibraryUpdate,
    responses(
        (status = 200, description = "Library sync state", body = SpotifyLibraryState),
        (status = 400, description = "Spotify not linked"),
    ))]
pub async fn put_spotify_library(
    State(deps): State<ImportsDeps>,
    User(principal): User,
    ValidJson(body): ValidJson<SpotifyLibraryUpdate>,
) -> Result<Json<SpotifyLibraryState>, ApiError> {
    deps.spotify_library
        .set(principal.user_id(), body.follow_sync, body.album_sync)
        .await
        .map_err(library_failed)?;
    let state = deps
        .spotify_library
        .state(principal.user_id())
        .await
        .map_err(library_failed)?;
    Ok(Json(state))
}

/// Fork: follow the artists followed at Spotify now, in the background.
/// Follows only: auto-download stays off and nothing is downloaded.
#[utoipa::path(post, tag = "imports", path = "/api/v3/acquire/spotify/library/artists/sync",
    responses(
        (status = 202, description = "Started (or already running)"),
    ))]
pub async fn sync_spotify_artists(
    State(deps): State<ImportsDeps>,
    User(principal): User,
) -> StatusCode {
    deps.spotify_library.spawn(principal.user_id(), false);
    StatusCode::ACCEPTED
}

/// Fork: "Sync all now": check the user's synced playlists and Liked Songs
/// now, in the background. At most once per five minutes, and never while
/// Spotify's wait runs; the 409 carries the sentence to show.
#[utoipa::path(post, tag = "imports", path = "/api/v3/acquire/spotify/sync",
    responses(
        (status = 202, description = "Started"),
        (status = 409, description = "Refused: too soon, or Spotify asked to wait"),
    ))]
pub async fn sync_all_spotify(
    State(deps): State<ImportsDeps>,
    User(principal): User,
) -> Result<StatusCode, ApiError> {
    deps.spotify_sync
        .sync_now(principal.user_id())
        .map_err(ApiError::conflict)?;
    Ok(StatusCode::ACCEPTED)
}

/// Fork: the albums saved at Spotify, matched here, for the review.
#[utoipa::path(get, tag = "imports", path = "/api/v3/acquire/spotify/library/albums",
    responses(
        (status = 200, description = "Saved albums", body = SpotifySavedAlbumList),
    ))]
pub async fn list_spotify_saved_albums(
    State(deps): State<ImportsDeps>,
    User(principal): User,
) -> Result<Json<SpotifySavedAlbumList>, ApiError> {
    let albums = deps
        .spotify_library
        .albums(principal.user_id())
        .await
        .map_err(library_failed)?;
    Ok(Json(albums))
}

/// Fork: read the saved albums again now, in the background. Nothing is
/// requested.
#[utoipa::path(post, tag = "imports", path = "/api/v3/acquire/spotify/library/albums/scan",
    responses(
        (status = 202, description = "Started (or already running)"),
    ))]
pub async fn scan_spotify_saved_albums(
    State(deps): State<ImportsDeps>,
    User(principal): User,
) -> StatusCode {
    deps.spotify_library.spawn(principal.user_id(), true);
    StatusCode::ACCEPTED
}

/// Fork: confirm the saved-album review: no album shows as new any more.
#[utoipa::path(post, tag = "imports", path = "/api/v3/acquire/spotify/library/albums/reviewed",
    responses(
        (status = 204, description = "Reviewed"),
    ))]
pub async fn review_spotify_saved_albums(
    State(deps): State<ImportsDeps>,
    User(principal): User,
) -> Result<StatusCode, ApiError> {
    deps.spotify_library
        .mark_reviewed(principal.user_id())
        .await
        .map_err(library_failed)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Fork: the album, song or artist here a pasted Spotify link names.
/// Never a guess: no confident match answers `found: false` with the
/// Spotify name.
#[utoipa::path(get, tag = "imports", path = "/api/v3/resolve/spotify",
    params(SpotifyResolveQuery),
    responses(
        (status = 200, description = "Resolution", body = SpotifyResolution),
        (status = 400, description = "Not a Spotify track, album or artist link"),
        (status = 502, description = "Spotify, MusicBrainz or Deezer failed"),
    ))]
pub async fn resolve_spotify_link(
    State(deps): State<ImportsDeps>,
    User(principal): User,
    ValidQuery(query): ValidQuery<SpotifyResolveQuery>,
) -> Result<Json<SpotifyResolution>, ApiError> {
    let resolved = deps
        .spotify_library
        .resolve_link(principal.user_id(), &query.url)
        .await
        .map_err(library_failed)?;
    resolved.map(Json).ok_or_else(|| {
        ImportsError::InvalidInput {
            message: "Not a Spotify track, album or artist link".to_owned(),
        }
        .into()
    })
}
