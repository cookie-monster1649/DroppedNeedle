//! Edition routes: one album's edition and the person's say over it.
//!
//! - `GET /library/albums/{id}/edition`: where the edition stands and why.
//! - `PUT /library/albums/{id}/edition`: choose any release as the edition.
//! - `DELETE /library/albums/{id}/edition`: "Let DroppedNeedle choose".
//! - `POST /library/albums/{id}/edition/confirm`: "That's right".
//! - `POST /library/albums/{id}/edition/undo`: take back the last change.
//! - `POST /library/albums/{id}/edition/custom`: keep the files as they are
//!   as a custom edition of a release's group (admins).
//! - `POST /library/albums/{id}/edition/leave-unmanaged`: drop the exact
//!   edition and keep Library Management away from the album (admins).
//! - `GET /library/albums/{id}/edition/plan`: what taking an edition would
//!   do to the files (kept, duplicate, other version, extra) and which
//!   tracks are missing. Planning another release than the album's own is
//!   for curators.
//! - `POST /library/albums/{id}/edition/extras/remove`: move picked
//!   extras to the recycle bin (Put back is on the album's removals).
//! - `PUT /library/albums/{id}/edition/files/{track_id}`: match one file
//!   to a track of the album's edition by hand.
//! - `DELETE /library/albums/{id}/edition/files/{track_id}`: undo that
//!   match.
//! - `POST /library/albums/{id}/edition/tags`: preview the edition's tags
//!   in the album's files, as the folder's profile writes them; then
//!   `GET .../tags/{job_id}` to read it, `POST .../tags/{job_id}/apply` to
//!   write it, and `POST .../tags/{job_id}/undo` to plan putting it back.
//! - `GET /library/unconfirmed`: albums whose match waits for a look, or
//!   that someone marked "Looks wrong".
//! - `GET /library/artist-suggestions`: artists with no MusicBrainz link,
//!   each with an artist to merge into or a MusicBrainz artist to link
//!   (fork); `DELETE /library/artists/{id}/suggestion` turns one down;
//!   `GET`/`POST /library/artist-suggestions/exact-name` count and accept
//!   every exact-name best guess that is the only artist of its name
//!   (admins).
//! - `PUT /library/albums/{id}/looks-wrong`: mark the album's match as
//!   looking wrong, or take your own mark back (any signed-in user).
//! - `DELETE /library/albums/{id}/looks-wrong`: a curator finds nothing
//!   wrong, and every mark on the album goes.
//!
//! Changing an edition is for curators (admins and trusted users), as
//! pinning was; reading is open to every signed-in user. Every change sends
//! the `identity_revision` the page read, and one read before the edition
//! moved is refused with `STALE_REVISION`.

mod tags;
mod views;

pub use tags::*;
pub use views::*;

use axum::{
    Json,
    extract::{Path, State},
};
use droppedneedle_auth::{Admin, Curator, User};
use droppedneedle_kernel::error::ApiError;
use droppedneedle_kernel::extract::{ValidJson, ValidQuery};
use droppedneedle_kernel::mount::{Routes, routes};
use droppedneedle_kernel::page::{Page, PageRequest};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::blocking;
use crate::edition::models::EditionChoice;
use crate::edition::status::{EditionState, Waiting};
use crate::jobs::models::OperationError;
use crate::jobs::service::Operations;
use crate::management::models::ManagementError;
use crate::management::service::Management;
use crate::reasons;
use crate::removal::{Doomed, ExtrasError, Mutations};
use crate::wiring::LibraryServices;

/// Largest page of the unconfirmed list.
const PAGE_MAX: usize = 200;

/// Edition routes.
pub fn routes() -> Routes<LibraryServices> {
    Routes::new()
        .user(routes!(get_edition))
        .curator(routes!(choose_edition, hand_back_edition))
        .curator(routes!(confirm_edition))
        .curator(routes!(undo_edition))
        .admin(routes!(seal_custom_edition))
        .admin(routes!(leave_unmanaged))
        .user(routes!(plan_edition))
        .curator(routes!(remove_extras))
        .curator(routes!(match_edition_file, unmatch_edition_file))
        .curator(routes!(create_edition_tags))
        .curator(routes!(get_edition_tags))
        .curator(routes!(apply_edition_tags))
        .curator(routes!(undo_edition_tags))
        .user(routes!(list_unconfirmed))
        .curator(routes!(decide_provider_match))
        .curator(routes!(tidy_duplicates_plan))
        .curator(routes!(list_artist_suggestions))
        .curator(routes!(decline_artist_suggestion))
        .admin(routes!(count_exact_guesses, accept_exact_guesses))
        .user(routes!(mark_looks_wrong))
        .curator(routes!(clear_looks_wrong))
}

fn read_status(
    ops: &Operations,
    management: &Management,
    album_id: &str,
    user_id: &str,
    is_admin: bool,
) -> Result<EditionStatusView, OperationError> {
    let status = ops
        .edition_status(album_id)?
        .ok_or(OperationError::NotFound(reasons::ALBUM_NOT_FOUND))?;
    let managed = |error| match error {
        ManagementError::Busy(cause) => OperationError::Busy(cause),
        other => OperationError::Store(other.to_string()),
    };
    let writes = management.writes_by_itself(album_id).map_err(managed)?;
    let keeps_own_tags = management.keeps_own_tags(album_id).map_err(managed)?;
    let looks_wrong = ops.looks_wrong_of(album_id, user_id)?;
    Ok(EditionStatusView::of(
        status,
        writes,
        keeps_own_tags,
        looks_wrong,
        is_admin,
    ))
}

/// The album's edition as `user_id` reads it: their own "Looks wrong" mark
/// is theirs, and `automatic_undo` is included for admins only.
async fn status_of(
    services: &LibraryServices,
    album_id: &str,
    user_id: &str,
    is_admin: bool,
) -> Result<EditionStatusView, ApiError> {
    let ops = services.operations.clone();
    let management = services.management.clone();
    let (album_id, user_id) = (album_id.to_owned(), user_id.to_owned());
    blocking(move || read_status(&ops, &management, &album_id, &user_id, is_admin)).await
}

/// Where the album's edition stands, and why.
#[utoipa::path(
    get,
    tag = "library management",
    path = "/api/v3/library/albums/{album_id}/edition",
    params(("album_id" = String, Path, description = "Local album id")),
    responses(
        (status = 200, description = "The album's edition", body = EditionStatusView),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Unknown album"),
    )
)]
pub async fn get_edition(
    State(services): State<LibraryServices>,
    User(caller): User,
    Path(album_id): Path<String>,
) -> Result<Json<EditionStatusView>, ApiError> {
    Ok(Json(
        status_of(&services, &album_id, caller.user_id(), caller.is_admin()).await?,
    ))
}

/// Choose the album's edition: any release, from this album's release
/// group or another. Files the edition has no track for keep their
/// recording; nothing automatic changes the choice afterwards. With
/// `use_anyway`, a release that fits none of the files is taken placing
/// none: the files lose any track they had, and the album waits for its
/// files to be matched by hand.
#[utoipa::path(
    put,
    tag = "library management",
    path = "/api/v3/library/albums/{album_id}/edition",
    params(("album_id" = String, Path, description = "Local album id")),
    request_body = ChooseEditionBody,
    responses(
        (status = 200, description = "The choice and what it did", body = EditionChoiceView),
        (status = 400, description = "Not a release id, or the release fits none of the files and `use_anyway` is not set"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Curator role required"),
        (status = 404, description = "Unknown album, or MusicBrainz does not know the release"),
        (status = 409, description = "The album's edition changed since it was read (STALE_REVISION)"),
        (status = 503, description = "MusicBrainz is not answering"),
    )
)]
pub async fn choose_edition(
    State(services): State<LibraryServices>,
    caller: Curator,
    Path(album_id): Path<String>,
    ValidJson(body): ValidJson<ChooseEditionBody>,
) -> Result<Json<EditionChoiceView>, ApiError> {
    let ops = services.operations.clone();
    let choice: EditionChoice = ops
        .choose_edition(
            &album_id,
            &body.release_mbid,
            body.expected_identity_revision,
            Some(caller.user_id()),
            body.use_anyway,
        )
        .await?;
    let status = status_of(
        &services,
        &choice.local_album_id,
        caller.user_id(),
        caller.principal().is_admin(),
    )
    .await?;
    Ok(Json(EditionChoiceView {
        album_id: choice.local_album_id,
        release_group_mbid: choice.release_group_mbid,
        release_mbid: choice.release_mbid,
        retag_files: choice
            .placed
            .into_iter()
            .map(|file| RetagFileView {
                track_id: file.local_track_id,
                root_id: file.root_id,
                rel_path: file.relative_path,
            })
            .collect(),
        extra_track_ids: choice.extra_track_ids,
        missing_titles: choice.missing_titles,
        status,
        joined_into_album_id: choice.joined_into_album_id,
        joined_copy_count: choice.joined_copy_count,
        copy_join_blocked: choice.copy_join_blocked,
    }))
}

/// "Let DroppedNeedle choose": drop the person's choice and pick the best
/// fit for the files again.
#[utoipa::path(
    delete,
    tag = "library management",
    path = "/api/v3/library/albums/{album_id}/edition",
    params(("album_id" = String, Path, description = "Local album id"), EditionRevisionQuery),
    responses(
        (status = 200, description = "The album's edition, identification queued", body = EditionStatusView),
        (status = 400, description = "No revision given"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Curator role required"),
        (status = 404, description = "Unknown album"),
        (status = 409, description = "The album's edition changed since it was read (STALE_REVISION)"),
    )
)]
pub async fn hand_back_edition(
    State(services): State<LibraryServices>,
    caller: Curator,
    Path(album_id): Path<String>,
    ValidQuery(query): ValidQuery<EditionRevisionQuery>,
) -> Result<Json<EditionStatusView>, ApiError> {
    let ops = services.operations.clone();
    let (album, user) = (album_id.clone(), caller.user_id().to_owned());
    let expected = query.expected_identity_revision;
    blocking(move || ops.hand_back_edition(&album, expected, &user)).await?;
    Ok(Json(
        status_of(
            &services,
            &album_id,
            caller.user_id(),
            caller.principal().is_admin(),
        )
        .await?,
    ))
}

/// "That's right": confirm the album's unconfirmed best guess.
#[utoipa::path(
    post,
    tag = "library management",
    path = "/api/v3/library/albums/{album_id}/edition/confirm",
    params(("album_id" = String, Path, description = "Local album id")),
    request_body = EditionRevisionBody,
    responses(
        (status = 200, description = "The album's edition", body = EditionStatusView),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Curator role required"),
        (status = 404, description = "Unknown album"),
        (status = 409, description = "Nothing waits for confirmation, or the edition changed since it was read (STALE_REVISION)"),
    )
)]
pub async fn confirm_edition(
    State(services): State<LibraryServices>,
    caller: Curator,
    Path(album_id): Path<String>,
    ValidJson(body): ValidJson<EditionRevisionBody>,
) -> Result<Json<EditionStatusView>, ApiError> {
    let ops = services.operations.clone();
    let (album, user) = (album_id.clone(), caller.user_id().to_owned());
    let expected = body.expected_identity_revision;
    let survivor = blocking(move || ops.confirm_match(&album, expected, &user)).await?;
    Ok(Json(
        status_of(
            &services,
            &survivor,
            caller.user_id(),
            caller.principal().is_admin(),
        )
        .await?,
    ))
}

/// Take back the album's last edition change.
#[utoipa::path(
    post,
    tag = "library management",
    path = "/api/v3/library/albums/{album_id}/edition/undo",
    params(("album_id" = String, Path, description = "Local album id")),
    request_body = EditionRevisionBody,
    responses(
        (status = 200, description = "The album's edition", body = EditionStatusView),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Curator role required, or admin role to undo \"Leave this album unmanaged\" (FORBIDDEN)"),
        (status = 404, description = "No change to take back"),
        (status = 409, description = "The edition changed since it was read, or again since the change (STALE_REVISION)"),
    )
)]
pub async fn undo_edition(
    State(services): State<LibraryServices>,
    caller: Curator,
    Path(album_id): Path<String>,
    ValidJson(body): ValidJson<EditionRevisionBody>,
) -> Result<Json<EditionStatusView>, ApiError> {
    let ops = services.operations.clone();
    let (album, user) = (album_id.clone(), caller.user_id().to_owned());
    let expected = body.expected_identity_revision;
    let admin = Admin::try_from(caller.principal().clone()).ok();
    let is_admin = admin.is_some();
    blocking(move || ops.undo_edition_choice(&album, expected, &user, admin.as_ref())).await?;
    Ok(Json(
        status_of(&services, &album_id, caller.user_id(), is_admin).await?,
    ))
}

/// Seal a custom edition.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CustomEditionBody {
    /// A MusicBrainz release of the group the files are kept under.
    pub release_mbid: String,
    /// The `identity_revision` the edition status showed.
    pub expected_identity_revision: i64,
}

/// Leave the album unmanaged.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct LeaveUnmanagedBody {
    /// The `identity_revision` the edition status showed.
    pub expected_identity_revision: i64,
}

/// Keep the album's files as they are, as a custom edition of the
/// release's group: the tags, positions and file list are frozen as they
/// are now, and the release group becomes the album's chosen match.
/// Undo with `.../edition/undo`.
#[utoipa::path(
    post,
    tag = "library management",
    path = "/api/v3/library/albums/{album_id}/edition/custom",
    params(("album_id" = String, Path, description = "Local album id")),
    request_body = CustomEditionBody,
    responses(
        (status = 200, description = "The album's edition", body = EditionStatusView),
        (status = 400, description = "Not a release id, or the files cannot be sealed under that release group (CUSTOM_EDITION_NOT_SEALABLE)"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Unknown album, or MusicBrainz does not know the release"),
        (status = 409, description = "The album changed since it was read (STALE_REVISION)"),
        (status = 503, description = "MusicBrainz is not answering"),
    )
)]
pub async fn seal_custom_edition(
    State(services): State<LibraryServices>,
    caller: Admin,
    Path(album_id): Path<String>,
    ValidJson(body): ValidJson<CustomEditionBody>,
) -> Result<Json<EditionStatusView>, ApiError> {
    services
        .operations
        .seal_custom_edition(
            &album_id,
            &body.release_mbid,
            body.expected_identity_revision,
            caller.user_id(),
        )
        .await?;
    Ok(Json(
        status_of(&services, &album_id, caller.user_id(), true).await?,
    ))
}

/// Leave the album unmanaged: its exact edition goes (the release group
/// stays as the person's choice) and Library Management leaves its files
/// alone until "Manage it again". Undo with `.../edition/undo`.
#[utoipa::path(
    post,
    tag = "library management",
    path = "/api/v3/library/albums/{album_id}/edition/leave-unmanaged",
    params(("album_id" = String, Path, description = "Local album id")),
    request_body = LeaveUnmanagedBody,
    responses(
        (status = 200, description = "The album's edition", body = EditionStatusView),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Unknown album"),
        (status = 409, description = "The album's edition changed since it was read (STALE_REVISION)"),
    )
)]
pub async fn leave_unmanaged(
    State(services): State<LibraryServices>,
    caller: Admin,
    Path(album_id): Path<String>,
    ValidJson(body): ValidJson<LeaveUnmanagedBody>,
) -> Result<Json<EditionStatusView>, ApiError> {
    let ops = services.operations.clone();
    let (album, user) = (album_id.clone(), caller.user_id().to_owned());
    blocking(move || ops.leave_unmanaged(&album, body.expected_identity_revision, &user)).await?;
    Ok(Json(
        status_of(&services, &album_id, caller.user_id(), true).await?,
    ))
}

/// What taking an edition would do: which files keep their place, which
/// are second copies, other versions or extras, and which edition tracks
/// are missing. Asks MusicBrainz for the release; changes nothing. The
/// album's own edition is open to every signed-in user; planning another
/// release is for curators, who can choose it.
#[utoipa::path(
    get,
    tag = "library management",
    path = "/api/v3/library/albums/{album_id}/edition/plan",
    params(("album_id" = String, Path, description = "Local album id"), EditionPlanQuery),
    responses(
        (status = 200, description = "The plan", body = EditionPlanView),
        (status = 400, description = "Bad release id, or the album has no edition to plan"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Curator role required to plan another release"),
        (status = 404, description = "Unknown album, or MusicBrainz does not know the release"),
        (status = 503, description = "MusicBrainz is not answering"),
    )
)]
pub async fn plan_edition(
    State(ops): State<Operations>,
    User(caller): User,
    Path(album_id): Path<String>,
    ValidQuery(query): ValidQuery<EditionPlanQuery>,
) -> Result<Json<EditionPlanView>, ApiError> {
    if query.release_mbid.is_some() {
        Curator::try_from(caller)?;
    }
    let plan = ops
        .read_edition_plan(&album_id, query.release_mbid.as_deref())
        .await?;
    Ok(Json(plan.into()))
}

/// Match a file by hand.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct MatchFileBody {
    /// A track of the album's current edition that no file holds.
    pub release_track_mbid: String,
    /// The `identity_revision` the edition plan showed.
    pub expected_identity_revision: i64,
}

/// Match one file to a track of the album's edition by hand.
///
/// A file the edition did not place goes on a track no file holds, and
/// then counts as that track. On an edition the app picked, the edition
/// becomes the person's, as "Looks right" makes it. No file is read or
/// written.
#[utoipa::path(
    put,
    tag = "library management",
    path = "/api/v3/library/albums/{album_id}/edition/files/{track_id}",
    params(
        ("album_id" = String, Path, description = "Local album id"),
        ("track_id" = String, Path, description = "Local track id of the file"),
    ),
    request_body = MatchFileBody,
    responses(
        (status = 200, description = "The album's edition", body = EditionStatusView),
        (status = 400, description = "The album has no edition, or the track is not on it"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Curator role required"),
        (status = 404, description = "Unknown album, or the file is not one of its files"),
        (status = 409, description = "The edition changed (STALE_REVISION), the file is already on a track, another file holds the track, or the album is a custom edition"),
        (status = 503, description = "MusicBrainz is not answering"),
    )
)]
pub async fn match_edition_file(
    State(services): State<LibraryServices>,
    caller: Curator,
    Path((album_id, track_id)): Path<(String, String)>,
    ValidJson(body): ValidJson<MatchFileBody>,
) -> Result<Json<EditionStatusView>, ApiError> {
    services
        .operations
        .match_file(
            &album_id,
            &track_id,
            &body.release_track_mbid,
            body.expected_identity_revision,
            caller.user_id(),
        )
        .await?;
    Ok(Json(
        status_of(
            &services,
            &album_id,
            caller.user_id(),
            caller.principal().is_admin(),
        )
        .await?,
    ))
}

/// Undo a file's match by hand.
///
/// The file's identity goes back to what it was before the match. Plays
/// and favorites that moved to it stay.
#[utoipa::path(
    delete,
    tag = "library management",
    path = "/api/v3/library/albums/{album_id}/edition/files/{track_id}",
    params(
        ("album_id" = String, Path, description = "Local album id"),
        ("track_id" = String, Path, description = "Local track id of the file"),
        EditionRevisionQuery,
    ),
    responses(
        (status = 200, description = "The album's edition", body = EditionStatusView),
        (status = 400, description = "No revision given"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Curator role required"),
        (status = 404, description = "Unknown album, not one of its files, or no match to undo"),
        (status = 409, description = "The edition or the match changed since (STALE_REVISION), or the app has written the file since"),
    )
)]
pub async fn unmatch_edition_file(
    State(services): State<LibraryServices>,
    caller: Curator,
    Path((album_id, track_id)): Path<(String, String)>,
    ValidQuery(query): ValidQuery<EditionRevisionQuery>,
) -> Result<Json<EditionStatusView>, ApiError> {
    let ops = services.operations.clone();
    let (album, track, user) = (album_id.clone(), track_id, caller.user_id().to_owned());
    let expected = query.expected_identity_revision;
    blocking(move || ops.unmatch_file(&album, &track, expected, &user)).await?;
    Ok(Json(
        status_of(
            &services,
            &album_id,
            caller.user_id(),
            caller.principal().is_admin(),
        )
        .await?,
    ))
}

/// Extra files to move to the recycle bin.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct RemoveExtrasBody {
    /// Local track ids the album's edition plan marks anything but `keep`.
    pub track_ids: Vec<String>,
    /// The `identity_revision` the edition plan showed.
    pub expected_identity_revision: i64,
    /// Remove it even when someone else has it in their library. An admin's
    /// word only: ignored for anyone else, who is refused (OTHERS_HAVE_IT).
    #[serde(default)]
    pub for_everyone: bool,
}

/// What removing extras did.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct RemoveExtrasView {
    pub removed_track_ids: Vec<String>,
}

/// Move files the album's edition has no place for (second copies, other
/// versions and files not on it) to the recycle bin: every fate but
/// `keep`. Only files the current plan marks that way are accepted;
/// nothing runs on its own. The album's removals list it for Put back.
#[utoipa::path(
    post,
    tag = "library management",
    path = "/api/v3/library/albums/{album_id}/edition/extras/remove",
    params(("album_id" = String, Path, description = "Local album id")),
    request_body = RemoveExtrasBody,
    responses(
        (status = 200, description = "Files recycled", body = RemoveExtrasView),
        (status = 400, description = "A picked file keeps its place on the edition, or nothing was picked"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Curator role required"),
        (status = 404, description = "Unknown album or track"),
        (status = 409, description = "Someone else has a picked file in their library (OTHERS_HAVE_IT), the edition changed since the plan was read (STALE_REVISION), the library is busy or off, or a file is outside the library folders"),
        (status = 422, description = "A file could not be recycled; nothing changed"),
        (status = 503, description = "MusicBrainz is not answering"),
    )
)]
pub async fn remove_extras(
    State(mutations): State<Mutations>,
    caller: Curator,
    Path(album_id): Path<String>,
    ValidJson(body): ValidJson<RemoveExtrasBody>,
) -> Result<Json<RemoveExtrasView>, ApiError> {
    let for_everyone = body.for_everyone && caller.is_admin();
    let (check, songs) = (mutations.clone(), body.track_ids.clone());
    let actor = caller.user_id().to_owned();
    blocking(move || check.check_others(Doomed::Tracks(&songs), &actor, for_everyone)).await?;
    let removed = mutations
        .remove_extras(
            &album_id,
            body.track_ids,
            body.expected_identity_revision,
            caller.user_id(),
            for_everyone,
        )
        .await
        .map_err(|error| match error {
            ExtrasError::Plan(error) => ApiError::from(error),
            ExtrasError::Remove(error) => ApiError::from(error),
        })?;
    Ok(Json(RemoveExtrasView {
        removed_track_ids: removed.track_ids,
    }))
}

/// Albums whose match is a best guess waiting for a look (or, with
/// `state=unmatched`, albums nothing fits). Newest first. Fork: an album
/// nothing on MusicBrainz fits whose best guess is strong (0.85 or more on
/// the common 0-to-1 scale, from MusicBrainz or Deezer) is on the best
/// guess list, with its own state still `unmatched`.
#[utoipa::path(
    get,
    tag = "library management",
    path = "/api/v3/library/unconfirmed",
    params(UnconfirmedQuery),
    responses(
        (status = 200, description = "One page of albums", body = Page<WaitingAlbumView>),
        (status = 400, description = "Unknown state or bad cursor"),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn list_unconfirmed(
    State(ops): State<Operations>,
    State(matches): State<crate::provider_match::ProviderMatches>,
    _caller: User,
    ValidQuery(query): ValidQuery<UnconfirmedQuery>,
) -> Result<Json<Page<WaitingAlbumView>>, ApiError> {
    let which = match query.state.unwrap_or(WaitingState::Unconfirmed) {
        WaitingState::Unconfirmed => Waiting::Unconfirmed,
        WaitingState::Unmatched => Waiting::Unmatched,
        WaitingState::LooksWrong => Waiting::LooksWrong,
    };
    let paging = PageRequest::<u32>::read(query.limit, query.cursor.as_deref(), 50, PAGE_MAX)?;
    let (limit, offset) = (paging.limit as u32, paging.after.unwrap_or(0));
    let (items, total) = blocking(move || ops.waiting_albums(which, limit, offset)).await?;
    let mut items: Vec<WaitingAlbumView> = items.into_iter().map(Into::into).collect();
    // Fork: every album nothing on MusicBrainz fits carries its Deezer
    // guess, on either list (Best guess holds the strong ones).
    if !matches!(which, Waiting::LooksWrong) {
        let ids = items
            .iter()
            .filter(|item| matches!(item.state, EditionState::Unmatched))
            .map(|item| item.album_id.clone())
            .collect();
        let found = blocking(move || matches.suggestions_for(ids)).await?;
        for item in &mut items {
            if let Some((found, matched)) = found.get(&item.album_id) {
                item.provider_guess = Some(ProviderGuessView::of(found, *matched));
            }
        }
    }
    Ok(Json(Page::at_offset(
        items,
        offset.into(),
        limit.into(),
        total,
    )))
}

/// Fork: whether merging adds songs the kept album lacks.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TidyKindView {
    /// The others hold songs the kept album lacks: one album split in two.
    SameAlbum,
    /// Every song is in the kept album already: the same songs kept twice.
    SameSongs,
}

/// Fork: one file of an album to tidy.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct TidyTrackView {
    pub track_id: String,
    pub title: String,
    pub file_format: Option<String>,
    /// Bits per second.
    pub bit_rate: Option<i64>,
    pub bit_depth: Option<i64>,
    pub duration_seconds: Option<f64>,
    /// Echoed by the removal route.
    pub row_revision: i64,
}

/// Fork: one album to tidy.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct TidyAlbumView {
    pub album_id: String,
    pub title: String,
    pub artist_name: String,
    /// Echoed by the merge routes.
    pub row_revision: i64,
    /// The album's MusicBrainz release group, when it is matched.
    pub release_group_mbid: Option<String>,
    pub tracks: Vec<TidyTrackView>,
}

/// Fork: what tidying one Duplicates group does.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct TidyGroupView {
    pub kind: TidyKindView,
    /// The album the others merge into: a MusicBrainz match first, then
    /// the most files, then the better files.
    pub keep_album_id: String,
    /// The kept album first.
    pub albums: Vec<TidyAlbumView>,
    /// Every copy of a song held more than once but its best one, to send
    /// to the recycle bin.
    pub surplus_track_ids: Vec<String>,
}

/// Fork: the albums of one Duplicates group.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct TidyPlanBody {
    pub album_ids: Vec<String>,
}

/// Fork: the plan, or none when fewer than two of the albums hold files.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct TidyPlanView {
    pub plan: Option<TidyGroupView>,
}

impl From<crate::edition::tidy::DuplicateGroup> for TidyGroupView {
    fn from(group: crate::edition::tidy::DuplicateGroup) -> Self {
        use crate::edition::tidy::DuplicateKind;
        Self {
            kind: match group.kind {
                DuplicateKind::SameAlbum => TidyKindView::SameAlbum,
                DuplicateKind::SameSongs => TidyKindView::SameSongs,
            },
            keep_album_id: group.keep_album_id,
            albums: group
                .albums
                .into_iter()
                .map(|album| TidyAlbumView {
                    album_id: album.album_id,
                    title: album.title,
                    artist_name: album.artist_name,
                    row_revision: album.row_revision,
                    release_group_mbid: album.release_group_mbid,
                    tracks: album
                        .tracks
                        .into_iter()
                        .map(|track| TidyTrackView {
                            track_id: track.track_id,
                            title: track.title,
                            file_format: track.file_format,
                            bit_rate: track.bit_rate,
                            bit_depth: track.bit_depth,
                            duration_seconds: track.duration_seconds,
                            row_revision: track.row_revision,
                        })
                        .collect(),
                })
                .collect(),
            surplus_track_ids: group.surplus_track_ids,
        }
    }
}

/// Fork: what "Tidy up" does to one group of the Duplicates page: the
/// album to keep and the surplus copies. Changes nothing; the page merges
/// and recycles through the usual routes.
#[utoipa::path(
    post,
    tag = "library management",
    path = "/api/v3/library/duplicates/tidy-plan",
    request_body = TidyPlanBody,
    responses(
        (status = 200, description = "The plan, if any", body = TidyPlanView),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Curator role required"),
    )
)]
pub async fn tidy_duplicates_plan(
    State(ops): State<Operations>,
    _caller: Curator,
    ValidJson(body): ValidJson<TidyPlanBody>,
) -> Result<Json<TidyPlanView>, ApiError> {
    let mut ids = body.album_ids;
    ids.truncate(50);
    let plan = blocking(move || ops.tidy_plan(ids)).await?;
    Ok(Json(TidyPlanView {
        plan: plan.map(Into::into),
    }))
}

/// Fork: a person's answer to an album's best guess from another catalogue.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ProviderMatchDecisionBody {
    /// True for "Use this", false for "Not it".
    pub accept: bool,
}

/// Fork: an album's match from another catalogue, once decided.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ProviderMatchDecisionView {
    pub album_id: String,
    /// `confirmed` or `declined`.
    pub state: String,
    pub guess: ProviderGuessView,
}

/// Fork: accept an album's best guess from another catalogue ("Use this"),
/// or turn it down ("Not it"). Accepting gives the album the guess's
/// cover, year, label, genres and track list, and links the album and the
/// files the track list accounts for to it.
#[utoipa::path(
    put,
    tag = "library management",
    path = "/api/v3/library/albums/{album_id}/provider-match",
    params(("album_id" = String, Path, description = "Local album id")),
    request_body = ProviderMatchDecisionBody,
    responses(
        (status = 200, description = "The decided match", body = ProviderMatchDecisionView),
        (status = 400, description = "No `accept` given"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Curator role required"),
        (status = 404, description = "The album has no suggestion (NO_PROVIDER_MATCH)"),
    )
)]
pub async fn decide_provider_match(
    State(matches): State<crate::provider_match::ProviderMatches>,
    caller: Curator,
    Path(album_id): Path<String>,
    ValidJson(body): ValidJson<ProviderMatchDecisionBody>,
) -> Result<Json<ProviderMatchDecisionView>, ApiError> {
    let user = caller.user_id().to_owned();
    let found = blocking(move || matches.decide(&album_id, body.accept, &user)).await?;
    Ok(Json(ProviderMatchDecisionView {
        album_id: found.album_id.clone(),
        state: found.state.as_str().to_owned(),
        guess: ProviderGuessView::of(&found, 0),
    }))
}

/// Mark an album's match as looking wrong, or take the mark back.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct LooksWrongBody {
    pub looks_wrong: bool,
}

/// The caller's own "Looks wrong" mark.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct LooksWrongView {
    pub looks_wrong: bool,
}

/// "Looks wrong": mark the album's match as looking wrong, so curators
/// check it, or take your own mark back. Each person's mark is their own.
#[utoipa::path(
    put,
    tag = "library management",
    path = "/api/v3/library/albums/{album_id}/looks-wrong",
    params(("album_id" = String, Path, description = "Local album id")),
    request_body = LooksWrongBody,
    responses(
        (status = 200, description = "The caller's mark", body = LooksWrongView),
        (status = 400, description = "No `looks_wrong` given"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Unknown album"),
    )
)]
pub async fn mark_looks_wrong(
    State(ops): State<Operations>,
    User(caller): User,
    Path(album_id): Path<String>,
    ValidJson(body): ValidJson<LooksWrongBody>,
) -> Result<Json<LooksWrongView>, ApiError> {
    let user = caller.user_id().to_owned();
    let looks_wrong = body.looks_wrong;
    blocking(move || ops.mark_looks_wrong(&album_id, &user, looks_wrong)).await?;
    Ok(Json(LooksWrongView { looks_wrong }))
}

/// A curator finds nothing wrong with the album's match: every "Looks
/// wrong" mark on it goes. Choosing, confirming or handing back its
/// edition clears them too.
#[utoipa::path(
    delete,
    tag = "library management",
    path = "/api/v3/library/albums/{album_id}/looks-wrong",
    params(("album_id" = String, Path, description = "Local album id")),
    responses(
        (status = 204, description = "No mark is left"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Curator role required"),
        (status = 404, description = "Unknown album"),
    )
)]
pub async fn clear_looks_wrong(
    State(ops): State<Operations>,
    _caller: Curator,
    Path(album_id): Path<String>,
) -> Result<axum::http::StatusCode, ApiError> {
    blocking(move || ops.clear_looks_wrong(&album_id)).await?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}
