//! Fork: journeys of the sources outside MusicBrainz (Deezer stand-ins,
//! suggestions, the evidence ladder).

use super::helpers::*;
use super::scan_and_identify::{tag_artist, undo_written};

/// Fork: a catalogue album's track list is read from Deezer the first time
/// one of its ids is looked up, then kept; Deezer is not asked again.
#[tokio::test]
async fn a_catalogue_album_reads_its_track_list_once() {
    use droppedneedle_library::sources::{LibrarySources, catalogue};
    use droppedneedle_providers::Providers;
    use droppedneedle_providers::preview::DeezerArtistAlbum;
    use droppedneedle_providers::test_support::ScriptedWire;
    use droppedneedle_providers::virtual_ids::{self, VirtualSource as _};

    let rig = Rig::start("lib-deezer-catalogue-fill").await;
    let app = &rig.app;
    let db = droppedneedle_kernel::db::Db::open_for_tests(&app.config.library_db_path)
        .expect("database opens");
    let albums = vec![DeezerArtistAlbum {
        id: 601,
        title: "Listed".into(),
        release_date: Some("2024-02-03".into()),
        record_type: Some("ep".into()),
        cover_url: None,
    }];
    db.write_blocking(
        droppedneedle_kernel::db::Lane::Foreground,
        "test.keep_listing",
        move |tx| {
            catalogue::keep_listing(tx, "39", "Some Singer", &albums, 1)
                .map_err(droppedneedle_kernel::db::DbError::from)
        },
    )
    .expect("listing kept");

    let wire = Arc::new(ScriptedWire::new());
    let json_type = [("content-type", "application/json")];
    wire.answer(
        "http://127.0.0.1:9/deezer/artist/39/albums",
        200,
        &json_type,
        json!({"data": [{"id": 601, "title": "Listed", "record_type": "ep",
            "release_date": "2024-02-03", "cover_xl": "https://x/601.jpg"}],
            "next": "http://127.0.0.1:9/deezer/artist/39/albums?index=1"})
        .to_string(),
    );
    wire.answer(
        "http://127.0.0.1:9/deezer/artist/39/albums",
        200,
        &json_type,
        json!({"data": [{"id": 602, "title": "Older", "record_type": "single",
            "release_date": "0000-00-00"}]})
        .to_string(),
    );
    wire.answer(
        "http://127.0.0.1:9/deezer/album/601",
        200,
        &json_type,
        json!({
            "id": 601, "title": "Listed", "release_date": "2024-02-03", "record_type": "ep",
            "artist": {"id": 39, "name": "Some Singer"},
            "tracks": {"data": [
                {"id": 6011, "title": "Only Song", "duration": 222, "isrc": "GBAAA0006011"}
            ]}
        })
        .to_string(),
    );
    let previews = Providers::unpaced(wire.clone()).previews.clone();
    let listing = previews
        .deezer_artist_albums(39, droppedneedle_providers::RequestPriority::UserInitiated)
        .await
        .expect("listing reads");
    assert_eq!(
        listing.iter().map(|album| album.id).collect::<Vec<_>>(),
        vec![601, 602]
    );
    assert_eq!(listing[0].cover_url.as_deref(), Some("https://x/601.jpg"));
    assert_eq!(listing[1].release_date, None);

    let sources = LibrarySources::new(
        db.clone(),
        previews,
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    let release = virtual_ids::mint("deezer", virtual_ids::Kind::Release, "601");
    let document = sources
        .lookup("release", &release)
        .await
        .expect("the release reads");
    let wired: droppedneedle_providers::musicbrainz::MbRelease =
        serde_json::from_value(document).expect("a MusicBrainz-shaped release");
    assert_eq!(wired.media[0].tracks.len(), 1);
    assert_eq!(wired.media[0].tracks[0].title.as_deref(), Some("Only Song"));
    let group = virtual_ids::mint("deezer", virtual_ids::Kind::ReleaseGroup, "601");
    let group_doc = sources
        .lookup("release-group", &group)
        .await
        .expect("group");
    assert_eq!(group_doc["primary-type"], json!("EP"));
    assert_eq!(group_doc["releases"][0]["id"], json!(release));
    let album_reads = || {
        wire.sent()
            .iter()
            .filter(|sent| sent.url.path().ends_with("/album/601"))
            .count()
    };
    assert_eq!(album_reads(), 1, "the kept track list is not read again");

    // Search: Deezer's free-text album and artist hits read with their
    // artist and picture.
    wire.answer(
        "http://127.0.0.1:9/deezer/search/album",
        200,
        &json_type,
        json!({"data": [{"id": 701, "title": "Found", "record_type": "album",
            "cover_xl": "https://x/701.jpg", "artist": {"id": 39, "name": "Some Singer"}}]})
        .to_string(),
    );
    wire.answer(
        "http://127.0.0.1:9/deezer/search/artist",
        200,
        &json_type,
        json!({"data": [{"id": 39, "name": "Some Singer", "picture_xl": "https://x/39.jpg"}]})
            .to_string(),
    );
    let previews = Providers::unpaced(wire.clone()).previews.clone();
    let priority = droppedneedle_providers::RequestPriority::UserInitiated;
    let albums = previews
        .deezer_search_text("album", "found", 15, priority)
        .await
        .expect("album search");
    assert_eq!(albums[0].id, 701);
    assert_eq!(albums[0].image_url.as_deref(), Some("https://x/701.jpg"));
    assert_eq!(albums[0].artist.as_ref().and_then(|a| a.id), Some(39));
    let artists = previews
        .deezer_search_text("artist", "some singer", 15, priority)
        .await
        .expect("artist search");
    assert_eq!(artists[0].title, "Some Singer");
    assert_eq!(artists[0].image_url.as_deref(), Some("https://x/39.jpg"));

    // A searched artist with no album match still has a name on its page.
    let artist = db
        .write_blocking(
            droppedneedle_kernel::db::Lane::Foreground,
            "test.keep_artist",
            |tx| {
                catalogue::keep_artist(tx, "40", "Searched Singer", Some("https://x/40.jpg"), 1)
                    .map_err(droppedneedle_kernel::db::DbError::from)
            },
        )
        .expect("artist kept");
    let doc = sources
        .lookup("artist", &artist)
        .await
        .expect("artist reads");
    assert_eq!(doc["name"], json!("Searched Singer"));
}

/// Fork (stage b): a Deezer album on its stand-in identity is requested
/// like any album: one download for the stand-in release, asking only for
/// the Deezer tracks the library lacks, with the Deezer tracklist as the
/// plan; a second request while it runs is already in progress.
#[tokio::test]
async fn a_deezer_album_on_stand_in_ids_is_requested_as_one_download() {
    use droppedneedle_providers::virtual_ids;

    let rig = Rig::start("lib-deezer-request").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    plant(&music, "album-r/01.flac", "flac_full_01.flac");
    rig.pause_identification().await;
    app.add_library_folder("music", &music).await;
    let track = rig
        .scan_store
        .track_at("music", "album-r/01.flac")
        .unwrap()
        .expect("track indexed");
    let album = track_album(app, &headers, &track).await;
    let (status, tracks) = app
        .call(
            "GET",
            &format!("/api/v3/library/albums/{album}/tracks"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{tracks}");
    let held = &tracks["items"][0];
    let tracks_json = json!([
        {"provider_track_id": "2001", "title": held["title"],
         "duration_seconds": held["duration_seconds"], "disc": 1, "position": 1, "isrc": null},
        {"provider_track_id": "2002", "title": "Second Song", "duration_seconds": 201.0,
         "disc": 1, "position": 2, "isrc": "GBAAA0000002"},
        {"provider_track_id": "2003", "title": "Third Song", "duration_seconds": 187.0,
         "disc": 1, "position": 3, "isrc": null}
    ]);
    app.seed_with(
        "INSERT INTO library_album_provider_matches (local_album_id, provider, \
         provider_album_id, title, artist_name, provider_artist_id, release_date, label, \
         record_type, tracks_json, score, match_state, created_at, updated_at) \
         VALUES (?1, 'deezer', '88', 'Deezer Album', 'Deezer Artist', '19', '2021-03-04', \
         'A Label', 'album', ?2, 1.0, 'confirmed', 1, 1)",
        rusqlite::params![album, tracks_json.to_string()],
    )
    .await;
    let db = droppedneedle_kernel::db::Db::open_for_tests(&app.config.library_db_path)
        .expect("database opens");
    assert_eq!(
        droppedneedle_library::sources::adopt::backfill_some(&db, 10, 1_800_000_000_000)
            .expect("backfill"),
        1
    );
    let group = virtual_ids::mint("deezer", virtual_ids::Kind::ReleaseGroup, "88");
    let release = virtual_ids::mint("deezer", virtual_ids::Kind::Release, "88");

    // The rig's identification is scripted; production reads the stand-in
    // release through the MusicBrainz client's library sources, which this
    // reproduces from the same stored document.
    let sources = droppedneedle_library::sources::LibrarySources::new(
        db.clone(),
        droppedneedle_providers::Providers::closed()
            .previews
            .clone(),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    let document = db
        .read_blocking("test.stand_in_release", |conn| {
            droppedneedle_library::sources::LibrarySources::document_in(
                sources.sources(),
                conn,
                "release",
                &release,
            )
            .map_err(droppedneedle_library::identify::stores::StoreError::from)
        })
        .expect("document reads")
        .expect("the stand-in release has a document");
    let wire: droppedneedle_providers::musicbrainz::MbRelease =
        serde_json::from_value(document).expect("a MusicBrainz-shaped release");
    let synthesized = droppedneedle_library::identify::sources::release_from_wire(wire, Vec::new())
        .expect("the release reads");
    rig.identify.recall_from(move |_| RecallResult {
        releases: vec![synthesized.clone()],
        ..RecallResult::default()
    });
    let acquire = format!("/api/v3/albums/{group}/edition/acquire?album_id={album}");
    let (status, body) = app.call("POST", &acquire, &headers, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], json!("started"), "{body}");
    assert_eq!(body["requested"], json!(2), "{body}");
    assert_eq!(body["release_mbid"], json!(release), "{body}");

    let (count, task_group, plan): (i64, String, String) = app
        .db()
        .query_row(
            "SELECT COUNT(*), MAX(release_group_mbid), MAX(plan_json) FROM download_tasks",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("the download task");
    assert_eq!(count, 1, "one download for the album");
    assert_eq!(task_group, group);
    let plan: serde_json::Value = serde_json::from_str(&plan).expect("plan json");
    let text = plan.to_string();
    assert!(
        text.contains(&release),
        "the plan names the stand-in release: {plan}"
    );
    assert_eq!(
        plan["album_wanted"],
        json!([{"disc": 1, "track": 2}, {"disc": 1, "track": 3}]),
        "only the missing positions are asked for: {plan}"
    );

    let (status, again) = app.call("POST", &acquire, &headers, None).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["status"], json!("already_in_progress"), "{again}");

    // The download settles partial and nothing retries it: once the grace
    // has passed, each position still missing is asked for by name.
    app.seed("UPDATE download_tasks SET status = 'partial', updated_at = 1000")
        .await;
    let now = 1000 + droppedneedle_acquire::requests::source_leftovers::SETTLE_GRACE_SECS;
    let requests = &app.state().acquire.requests;
    assert_eq!(
        droppedneedle_acquire::requests::source_leftovers::sweep_once(requests, now - 1).await,
        0,
        "inside the grace an automatic retry may still come"
    );
    assert_eq!(
        droppedneedle_acquire::requests::source_leftovers::sweep_once(requests, now).await,
        2
    );
    let asked: Vec<String> = app
        .db()
        .prepare("SELECT musicbrainz_id_lower FROM request_history WHERE request_kind = 'track' ORDER BY 1")
        .expect("prepare")
        .query_map([], |row| row.get(0))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows");
    assert_eq!(asked.len(), 2, "{asked:?}");
    assert_eq!(
        droppedneedle_acquire::requests::source_leftovers::sweep_once(requests, now).await,
        0,
        "a track already asked for is not asked again"
    );
}

/// Stage c: the artist page of a Deezer artist on a stand-in id shows the
/// library's albums by it and the Deezer picture, and never sends the
/// stand-in id out.
#[tokio::test]
async fn a_deezer_artist_on_a_stand_in_id_has_a_page() {
    use droppedneedle_providers::virtual_ids;

    let rig = Rig::start("lib-deezer-artist").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    plant(&music, "album-s/01.flac", "flac_full_01.flac");
    rig.pause_identification().await;
    app.add_library_folder("music", &music).await;
    let track = rig
        .scan_store
        .track_at("music", "album-s/01.flac")
        .unwrap()
        .expect("track indexed");
    let album = track_album(app, &headers, &track).await;
    let (status, tracks) = app
        .call(
            "GET",
            &format!("/api/v3/library/albums/{album}/tracks"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{tracks}");
    let held = &tracks["items"][0];
    let tracks_json = json!([
        {"provider_track_id": "3001", "title": held["title"],
         "duration_seconds": held["duration_seconds"], "disc": 1, "position": 1, "isrc": null}
    ]);
    let picture = "https://cdn-images.dzcdn.net/images/artist/abc/1000x1000-000000-80-0-0.jpg";
    app.seed_with(
        "INSERT INTO library_album_provider_matches (local_album_id, provider, \
         provider_album_id, title, artist_name, provider_artist_id, artist_picture_url, \
         release_date, record_type, cover_url, tracks_json, score, match_state, \
         created_at, updated_at) \
         VALUES (?1, 'deezer', '77', 'Deezer Record', 'Deezer Singer', '29', ?2, \
         '2020-01-02', 'album', \
         'https://cdn-images.dzcdn.net/images/cover/def/1000x1000-000000-80-0-0.jpg', \
         ?3, 1.0, 'confirmed', 1, 1)",
        rusqlite::params![album, picture, tracks_json.to_string()],
    )
    .await;
    let db = droppedneedle_kernel::db::Db::open_for_tests(&app.config.library_db_path)
        .expect("database opens");
    assert_eq!(
        droppedneedle_library::sources::adopt::backfill_some(&db, 10, 1_800_000_000_000)
            .expect("backfill"),
        1
    );
    let artist = virtual_ids::mint("deezer", virtual_ids::Kind::Artist, "29");
    let group = virtual_ids::mint("deezer", virtual_ids::Kind::ReleaseGroup, "77");

    let (status, page) = app
        .call("GET", &format!("/api/v3/artists/{artist}"), &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["name"], json!("Deezer Singer"), "{page}");
    assert_eq!(page["images"]["thumb_url"], json!(picture), "{page}");
    let listed: Vec<&str> = page["albums"]
        .as_array()
        .expect("albums")
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert_eq!(listed, vec![group.as_str()], "{page}");

    let (status, releases) = app
        .call(
            "GET",
            &format!("/api/v3/artists/{artist}/releases"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{releases}");
    assert_eq!(releases["albums"][0]["id"], json!(group), "{releases}");

    let (status, owned) = app
        .call(
            "GET",
            &format!("/api/v3/artists/{artist}/owned-releases"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{owned}");
    assert_eq!(owned["items"][0]["id"], json!(group), "{owned}");
    assert_eq!(owned["complete"], json!(true), "{owned}");

    let (status, _) = app
        .call(
            "GET",
            &format!("/api/v3/artists/{artist}/lastfm?artist_name=Deezer%20Singer"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    // An album on stand-in ids with no art of its own takes the Deezer
    // cover from its match; the archive is never asked for a stand-in id.
    use droppedneedle_catalog::artwork::remote::{ImageFetch, RemoteCovers, RemoteImages};
    use droppedneedle_providers::coverart::{ArtworkBytes, DownloadSize, EntityKind};
    use droppedneedle_providers::{ProviderError, RequestPriority};
    struct NoArchive;
    impl RemoteCovers for NoArchive {
        fn front<'a>(
            &'a self,
            _: EntityKind,
            mbid: &'a str,
            _: DownloadSize,
            _: RequestPriority,
        ) -> futures_util::future::BoxFuture<'a, Result<Option<ArtworkBytes>, ProviderError>>
        {
            Box::pin(async move { panic!("the archive was asked for {mbid}") })
        }
    }
    struct Fetched(std::sync::Mutex<Vec<String>>);
    impl RemoteImages for Fetched {
        fn fetch<'a>(
            &'a self,
            url: &'a str,
            _: RequestPriority,
        ) -> futures_util::future::BoxFuture<'a, ImageFetch> {
            self.0.lock().unwrap().push(url.to_owned());
            Box::pin(async {
                ImageFetch::Found(ArtworkBytes {
                    bytes: vec![1, 2, 3],
                    content_type: "image/jpeg".to_owned(),
                })
            })
        }
    }
    let images = std::sync::Arc::new(Fetched(std::sync::Mutex::new(Vec::new())));
    let covers = droppedneedle_catalog::artwork::source_covers::SourceCovers::new(
        std::sync::Arc::new(NoArchive),
        images.clone(),
        db.clone(),
    );
    let cover = covers
        .front(
            EntityKind::ReleaseGroup,
            &group,
            DownloadSize::Size500,
            RequestPriority::UserInitiated,
        )
        .await
        .expect("the cover answers")
        .expect("a cover");
    assert_eq!(cover.bytes, vec![1, 2, 3]);
    assert_eq!(
        *images.0.lock().unwrap(),
        vec!["https://cdn-images.dzcdn.net/images/cover/def/1000x1000-000000-80-0-0.jpg"]
    );
    let unknown = virtual_ids::mint("deezer", virtual_ids::Kind::ReleaseGroup, "999");
    assert!(
        covers
            .front(
                EntityKind::ReleaseGroup,
                &unknown,
                DownloadSize::Size500,
                RequestPriority::UserInitiated,
            )
            .await
            .expect("answers")
            .is_none(),
        "a stand-in id with no match has no cover"
    );
}

/// Fork: the artist page of a Deezer artist on a stand-in id lists the
/// artist's whole Deezer discography, held or not; an album not held opens
/// on its own stand-in ids with its Deezer track list, and can be asked
/// for like any album.
#[tokio::test]
async fn a_deezer_artist_page_lists_the_whole_deezer_catalogue() {
    use droppedneedle_library::sources::catalogue;
    use droppedneedle_providers::preview::{DeezerAlbum, DeezerAlbumTrack, DeezerArtistAlbum};
    use droppedneedle_providers::virtual_ids;

    let rig = Rig::start("lib-deezer-catalogue").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    plant(&music, "album-c/01.flac", "flac_full_01.flac");
    rig.pause_identification().await;
    app.add_library_folder("music", &music).await;
    let track = rig
        .scan_store
        .track_at("music", "album-c/01.flac")
        .unwrap()
        .expect("track indexed");
    let album = track_album(app, &headers, &track).await;
    let (status, tracks) = app
        .call(
            "GET",
            &format!("/api/v3/library/albums/{album}/tracks"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{tracks}");
    let held = &tracks["items"][0];
    let tracks_json = json!([
        {"provider_track_id": "3001", "title": held["title"],
         "duration_seconds": held["duration_seconds"], "disc": 1, "position": 1, "isrc": null}
    ]);
    app.seed_with(
        "INSERT INTO library_album_provider_matches (local_album_id, provider, \
         provider_album_id, title, artist_name, provider_artist_id, release_date, \
         record_type, tracks_json, score, match_state, created_at, updated_at) \
         VALUES (?1, 'deezer', '77', 'Held Record', 'Deezer Singer', '29', '2020-01-02', \
         'album', ?2, 1.0, 'confirmed', 1, 1)",
        rusqlite::params![album, tracks_json.to_string()],
    )
    .await;
    let db = droppedneedle_kernel::db::Db::open_for_tests(&app.config.library_db_path)
        .expect("database opens");
    assert_eq!(
        droppedneedle_library::sources::adopt::backfill_some(&db, 10, 1_800_000_000_000)
            .expect("backfill"),
        1
    );
    let artist = virtual_ids::mint("deezer", virtual_ids::Kind::Artist, "29");
    let held_group = virtual_ids::mint("deezer", virtual_ids::Kind::ReleaseGroup, "77");
    let group = |id: &str| virtual_ids::mint("deezer", virtual_ids::Kind::ReleaseGroup, id);

    // Deezer's listing of the artist (the rig's Deezer is closed, so the
    // page shows what an earlier listing kept).
    let listed = |id: i64, title: &str, date: &str, kind: &str| DeezerArtistAlbum {
        id,
        title: title.to_owned(),
        release_date: Some(date.to_owned()),
        record_type: Some(kind.to_owned()),
        cover_url: Some(format!(
            "https://cdn-images.dzcdn.net/images/cover/{id}/1000x1000.jpg"
        )),
    };
    let albums = vec![
        listed(77, "Held Record", "2020-01-02", "album"),
        listed(501, "New Record", "2023-05-06", "album"),
        listed(502, "A Single", "2022-01-01", "single"),
        listed(503, "An EP", "2021-01-01", "ep"),
    ];
    db.write_blocking(
        droppedneedle_kernel::db::Lane::Foreground,
        "test.keep_listing",
        move |tx| {
            catalogue::keep_listing(tx, "29", "", &albums, 1_800_000_000_000)
                .map_err(droppedneedle_kernel::db::DbError::from)
        },
    )
    .expect("listing kept");

    let (status, page) = app
        .call("GET", &format!("/api/v3/artists/{artist}"), &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let section = |name: &str| -> Vec<(String, bool)> {
        page[name]
            .as_array()
            .unwrap_or(&Vec::new())
            .iter()
            .map(|item| {
                (
                    item["id"].as_str().unwrap_or_default().to_owned(),
                    item["in_library"].as_bool().unwrap_or(false),
                )
            })
            .collect()
    };
    assert_eq!(
        section("albums"),
        vec![(group("501"), false), (held_group.clone(), true)],
        "{page}"
    );
    assert_eq!(section("singles"), vec![(group("502"), false)], "{page}");
    assert_eq!(section("eps"), vec![(group("503"), false)], "{page}");

    let (status, owned) = app
        .call(
            "GET",
            &format!("/api/v3/artists/{artist}/owned-releases"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{owned}");
    assert_eq!(owned["items"].as_array().map(Vec::len), Some(1), "{owned}");
    assert_eq!(owned["items"][0]["id"], json!(held_group), "{owned}");

    // The album not held, once its Deezer track list is read, opens on
    // its own group with the track list.
    let detail = DeezerAlbum {
        id: 501,
        title: "New Record".into(),
        artist_name: "Deezer Singer".into(),
        artist_id: Some(29),
        artist_picture: None,
        upc: Some("0501".into()),
        label: Some("A Label".into()),
        release_date: Some("2023-05-06".into()),
        record_type: Some("album".into()),
        cover_url: None,
        link: None,
        genres: vec!["Pop".into()],
        tracks: vec![
            DeezerAlbumTrack {
                id: 5011,
                title: "First New Song".into(),
                duration: Some(200),
                isrc: Some("GBAAA0005011".into()),
                position: 1,
                disc: 1,
            },
            DeezerAlbumTrack {
                id: 5012,
                title: "Second New Song".into(),
                duration: Some(180),
                isrc: None,
                position: 2,
                disc: 1,
            },
        ],
    };
    db.write_blocking(
        droppedneedle_kernel::db::Lane::Foreground,
        "test.keep_album",
        move |tx| {
            catalogue::keep_album(tx, &detail, 1_800_000_000_000)
                .map_err(droppedneedle_kernel::db::DbError::from)
        },
    )
    .expect("album kept");
    let new_group = group("501");
    let (status, basic) = app
        .call(
            "GET",
            &format!("/api/v3/albums/{new_group}/basic"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{basic}");
    assert!(basic.to_string().contains("New Record"), "{basic}");
    let (status, listing) = app
        .call(
            "GET",
            &format!("/api/v3/albums/{new_group}/tracks"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{listing}");
    let text = listing.to_string();
    assert!(
        text.contains("First New Song") && text.contains("Second New Song"),
        "{listing}"
    );

    // Its cover is the listed Deezer cover; the album held is unchanged.
    let cover: Option<String> = app
        .db()
        .query_row(
            "SELECT c.cover_url FROM source_identities s JOIN source_catalogue c \
             ON c.provider_album_id = s.provider_album_id WHERE s.uuid = ?1",
            [&new_group],
            |row| row.get(0),
        )
        .expect("cover row");
    assert_eq!(
        cover.as_deref(),
        Some("https://cdn-images.dzcdn.net/images/cover/501/1000x1000.jpg")
    );

    // And it is asked for like any album: one request on its stand-in group.
    let (status, body) = app
        .call(
            "POST",
            "/api/v3/requests/albums",
            &headers,
            Some(json!({
                "musicbrainz_id": new_group,
                "artist": "Deezer Singer",
                "album": "New Record",
            })),
        )
        .await;
    assert!(status.is_success(), "{status} {body}");
    assert_eq!(body["success"], json!(true), "{body}");
}

/// Stage d: a Deezer edition of an album on stand-in ids is listed beside
/// the matched one, and its release reads with its own track list.
#[tokio::test]
async fn a_deezer_edition_is_listed_beside_the_matched_album() {
    use droppedneedle_providers::preview::{DeezerAlbum, DeezerAlbumTrack};
    use droppedneedle_providers::virtual_ids;

    let rig = Rig::start("lib-deezer-editions").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    plant(&music, "album-e/01.flac", "flac_full_01.flac");
    rig.pause_identification().await;
    app.add_library_folder("music", &music).await;
    let track = rig
        .scan_store
        .track_at("music", "album-e/01.flac")
        .unwrap()
        .expect("track indexed");
    let album = track_album(app, &headers, &track).await;
    let (status, tracks) = app
        .call(
            "GET",
            &format!("/api/v3/library/albums/{album}/tracks"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{tracks}");
    let held = &tracks["items"][0];
    let tracks_json = json!([
        {"provider_track_id": "4001", "title": held["title"],
         "duration_seconds": held["duration_seconds"], "disc": 1, "position": 1, "isrc": null}
    ]);
    app.seed_with(
        "INSERT INTO library_album_provider_matches (local_album_id, provider, \
         provider_album_id, title, artist_name, provider_artist_id, release_date, \
         record_type, tracks_json, score, match_state, created_at, updated_at) \
         VALUES (?1, 'deezer', '66', 'Edition Record', 'Edition Artist', '39', \
         '2019-05-06', 'album', ?2, 1.0, 'confirmed', 1, 1)",
        rusqlite::params![album, tracks_json.to_string()],
    )
    .await;
    let db = droppedneedle_kernel::db::Db::open_for_tests(&app.config.library_db_path)
        .expect("database opens");
    assert_eq!(
        droppedneedle_library::sources::adopt::backfill_some(&db, 10, 1_800_000_000_000)
            .expect("backfill"),
        1
    );
    let group = virtual_ids::mint("deezer", virtual_ids::Kind::ReleaseGroup, "66");
    let release = virtual_ids::mint("deezer", virtual_ids::Kind::Release, "66");
    let deluxe = virtual_ids::mint("deezer", virtual_ids::Kind::Release, "67");

    let edition = DeezerAlbum {
        id: 67,
        title: "Edition Record (Deluxe)".to_owned(),
        artist_name: "Edition Artist".to_owned(),
        artist_id: Some(39),
        artist_picture: None,
        upc: Some("0123456789012".to_owned()),
        label: None,
        release_date: Some("2020-01-01".to_owned()),
        record_type: Some("album".to_owned()),
        cover_url: None,
        link: None,
        genres: Vec::new(),
        tracks: vec![
            DeezerAlbumTrack {
                id: 5001,
                title: "Deluxe One".to_owned(),
                duration: Some(200),
                isrc: None,
                position: 1,
                disc: 1,
            },
            DeezerAlbumTrack {
                id: 5002,
                title: "Deluxe Bonus".to_owned(),
                duration: Some(180),
                isrc: None,
                position: 2,
                disc: 1,
            },
        ],
    };
    let matched = db
        .read_blocking("test.match", |conn| {
            droppedneedle_library::provider_match::match_of(conn, &album)
                .map_err(droppedneedle_library::identify::stores::StoreError::from)
        })
        .expect("match reads")
        .expect("the match");
    assert!(droppedneedle_library::sources::editions::is_edition_of(
        &matched,
        67,
        &edition.title,
        Some(39)
    ));
    assert!(!droppedneedle_library::sources::editions::is_edition_of(
        &matched,
        68,
        "Another Record",
        Some(39)
    ));
    db.write_blocking(
        droppedneedle_kernel::db::Lane::Foreground,
        "test.keep_editions",
        |tx| {
            droppedneedle_library::sources::editions::keep_in(tx, &matched, &[edition], 1)
                .map_err(droppedneedle_library::identify::stores::StoreError::from)
        },
    )
    .expect("editions kept");

    let (status, editions) = app
        .call(
            "GET",
            &format!("/api/v3/albums/{group}/editions"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{editions}");
    let listed: Vec<&str> = editions["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter_map(|item| item["release_mbid"].as_str())
        .collect();
    assert_eq!(
        listed,
        vec![release.as_str(), deluxe.as_str()],
        "{editions}"
    );
    assert_eq!(editions["owned_release_mbid"], json!(release), "{editions}");

    let sources = droppedneedle_library::sources::LibrarySources::new(
        db.clone(),
        droppedneedle_providers::Providers::closed()
            .previews
            .clone(),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    let document = db
        .read_blocking("test.edition_release", |conn| {
            droppedneedle_library::sources::LibrarySources::document_in(
                sources.sources(),
                conn,
                "release",
                &deluxe,
            )
            .map_err(droppedneedle_library::identify::stores::StoreError::from)
        })
        .expect("document reads")
        .expect("the edition's release has a document");
    assert_eq!(document["release-group"]["id"], json!(group), "{document}");
    assert_eq!(document["media"][0]["track-count"], json!(2), "{document}");
    assert_eq!(
        document["media"][0]["tracks"][1]["title"],
        json!("Deluxe Bonus"),
        "{document}"
    );
}

/// Fork: an artist MusicBrainz has no artist of, whose one Deezer artist
/// of the name lists one of its albums, is linked to that Deezer artist's
/// stand-in (and opens an artist page); one with two Deezer artists of the
/// name stays open. Once MusicBrainz knows the artist (its ISRC credits
/// it), the next check moves the link to MusicBrainz.
#[tokio::test]
async fn a_deezer_only_artist_takes_its_stand_in_and_hands_over_to_musicbrainz() {
    use droppedneedle_library::artist_match::ArtistSuggestions;
    use droppedneedle_library::artist_match::ladder::LadderTurn;
    use droppedneedle_providers::Providers;
    use droppedneedle_providers::RequestPriority;
    use droppedneedle_providers::musicbrainz::MbSource;
    use droppedneedle_providers::test_support::ScriptedWire;
    const LATER: &str = "aaaaaaaa-0000-4000-8000-0000000000f1";

    let rig = Rig::start("lib-artist-deezer-only").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let _paused = rig.pause_identification().await;
    let music = app.config.root_app_dir.join("music");
    for (folder, album, name) in [("a", "Night Drive", "Teste"), ("b", "Album B", "Twice")] {
        let file = plant(&music, &format!("{folder}/01.flac"), "management_full.flac");
        tag_artist(&file, album, name, None, None);
    }
    app.add_library_folder("music", &music).await;
    let db = app.db();
    let artist_of = |album: &str| -> String {
        db.query_row(
            "SELECT album_artist_id FROM local_albums WHERE title = ?1",
            [album],
            |row| row.get(0),
        )
        .expect("album indexed")
    };
    let (teste, twice) = (artist_of("Night Drive"), artist_of("Album B"));
    let keep = |lookup: &str, answer: Value| {
        format!(
            "INSERT INTO library_artist_evidence_cache (lookup, answer, fetched_at) \
             VALUES ('{lookup}', '{answer}', 9000000000000) ON CONFLICT (lookup) DO UPDATE \
             SET answer = excluded.answer"
        )
    };
    for (lookup, answer) in [
        ("mbsearch:teste", json!([])),
        ("mbsearch:twice", json!([])),
        (
            "dzsearch:teste",
            json!([{"id": "77", "name": "Teste", "picture": null},
                   {"id": "78", "name": "Teste Band", "picture": null}]),
        ),
        ("dzalbums:77", json!([["770", "Night Drive (Deluxe)"]])),
        (
            "dzsearch:twice",
            json!([{"id": "81", "name": "Twice", "picture": null},
                   {"id": "82", "name": "TWICE", "picture": null}]),
        ),
    ] {
        app.seed(keep(lookup, answer)).await;
    }
    app.seed(format!(
        "INSERT INTO library_artist_suggestions (local_artist_id, musicbrainz_artist_id, \
         suggestion_state, checked_at, updated_at, merge_artist_id) \
         VALUES ('{twice}', NULL, 'open', 1, 1, NULL)"
    ))
    .await;
    let wire = Arc::new(ScriptedWire::new());
    let providers = Providers::unpaced(wire.clone());
    let suggestions = ArtistSuggestions::new(
        droppedneedle_kernel::db::Db::open_for_tests(&app.config.library_db_path)
            .expect("database opens"),
        providers.previews.clone(),
        providers.musicbrainz.fixed(
            MbSource::Official {
                base_url: "http://127.0.0.1:9/musicbrainz/ws/2".to_owned(),
            },
            RequestPriority::BackgroundSync,
        ),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    assert_eq!(
        suggestions.ladder_some(10).await,
        Ok(LadderTurn {
            checked: 2,
            linked: 0,
            merges: 0,
            deezer_only: 1
        })
    );
    assert!(wire.sent().is_empty(), "everything was kept");
    let link = |artist: &str| -> Option<String> {
        db.query_row(
            "SELECT provider_artist_id FROM local_artist_external_identities \
             WHERE local_artist_id = ?1",
            [artist],
            |row| row.get(0),
        )
        .ok()
    };
    let stand_in = link(&teste).expect("linked to the stand-in");
    assert!(stand_in.starts_with("d0ab1e00-50c3-8"), "{stand_in}");
    let named: String = db
        .query_row(
            "SELECT name FROM source_artists WHERE provider = 'deezer' AND provider_artist_id = '77'",
            [],
            |row| row.get(0),
        )
        .expect("deezer artist kept");
    assert_eq!(named, "Teste");
    assert_eq!(
        link(&twice),
        None,
        "two Deezer artists of the name decide nothing"
    );
    let reason: String = db
        .query_row(
            "SELECT open_reason FROM library_artist_suggestions WHERE local_artist_id = ?1",
            [&twice],
            |row| row.get(0),
        )
        .expect("reason kept");
    assert_eq!(
        reason,
        "No MusicBrainz artist named Twice; 2 Deezer artists share the name"
    );
    let (status, page) = app
        .call(
            "GET",
            &format!("/api/v3/library/artists/{teste}"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");

    // MusicBrainz learns the artist: a new ISRC credits it.
    let track: String = db
        .query_row(
            "SELECT id FROM local_tracks WHERE title = 'Night Drive 1'",
            [],
            |row| row.get(0),
        )
        .expect("track");
    app.seed(format!(
        "INSERT INTO local_entity_source_links (id, local_track_id, provider, \
         external_entity_type, external_id, canonical_url, decision_source, verified_at, \
         created_at, updated_at) VALUES ('i1', '{track}', 'isrc', 'recording', 'USBBB0000001', \
         'isrc:USBBB0000001', 'automatic', 1, 1, 1)"
    ))
    .await;
    app.seed(keep(
        "isrc:USBBB0000001",
        json!([[LATER, "Teste", "Teste"]]),
    ))
    .await;
    let turn = suggestions.ladder_some(10).await.expect("second turn");
    assert_eq!(turn.linked, 1, "{turn:?}");
    assert_eq!(
        link(&teste).as_deref(),
        Some(LATER),
        "handed over to MusicBrainz"
    );
    let moved: String = db
        .query_row(
            "SELECT reason_code FROM library_catalog_actions WHERE local_artist_id = ?1 \
             ORDER BY created_at DESC LIMIT 1",
            [&teste],
            |row| row.get(0),
        )
        .expect("audited");
    assert_eq!(moved, "ARTIST_LINK_FROM_ISRC");
}

/// Fork: a Deezer guess with the album's own title and artist that
/// accounts for every file accepts itself, recorded as DroppedNeedle's
/// decision with no user; the sweep accepts one already waiting.
#[tokio::test]
async fn a_sure_deezer_guess_accepts_itself() {
    use droppedneedle_library::provider_match::ProviderMatches;
    use droppedneedle_providers::Providers;
    use droppedneedle_providers::test_support::ScriptedWire;

    let rig = Rig::start("lib-sure-deezer").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    plant(&music, "album-s/01.flac", "flac_full_01.flac");
    rig.pause_identification().await;
    app.add_library_folder("music", &music).await;
    let track = rig
        .scan_store
        .track_at("music", "album-s/01.flac")
        .unwrap()
        .expect("track indexed");
    let album = track_album(app, &headers, &track).await;
    app.seed_with(
        "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
         candidates_json, updated_at) VALUES (?1, 'unmatched', 'NO_CANDIDATE', '[]', 1)",
        rusqlite::params![album],
    )
    .await;
    let (status, detail) = app
        .call(
            "GET",
            &format!("/api/v3/library/albums/{album}"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    let (status, tracks) = app
        .call(
            "GET",
            &format!("/api/v3/library/albums/{album}/tracks"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{tracks}");
    let held = &tracks["items"][0];
    let seconds = held["duration_seconds"].as_f64().unwrap_or(200.0).round() as i64;

    let wire = Arc::new(ScriptedWire::new());
    let json_type = [("content-type", "application/json")];
    wire.answer(
        "http://127.0.0.1:9/deezer/search/album",
        200,
        &json_type,
        json!({"data": [{"id": 42, "title": detail["title"], "nb_tracks": 2,
            "artist": {"id": 7, "name": detail["artist_name"]}}]})
        .to_string(),
    );
    wire.answer(
        "http://127.0.0.1:9/deezer/album/42",
        200,
        &json_type,
        json!({
            "id": 42, "title": detail["title"], "label": "Own Label",
            "release_date": "2019-05-03", "record_type": "album",
            "link": "https://www.deezer.com/album/42",
            "artist": {"id": 7, "name": detail["artist_name"]},
            "tracks": {"data": [
                {"id": 1001, "title": held["title"], "duration": seconds},
                {"id": 1002, "title": "A Song Not Held", "duration": 100}
            ]}
        })
        .to_string(),
    );
    let matches = ProviderMatches::new(
        droppedneedle_kernel::db::Db::open_for_tests(&app.config.library_db_path)
            .expect("database opens"),
        Providers::unpaced(wire.clone()).previews.clone(),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    assert_eq!(matches.suggest_some(10).await, Ok(1));

    let decided = || -> (String, Option<String>, String) {
        app.db()
            .query_row(
                "SELECT m.match_state, m.decided_by_user_id, l.decision_source \
                 FROM library_album_provider_matches m \
                 JOIN local_entity_source_links l ON l.local_album_id = m.local_album_id \
                 AND l.provider = 'deezer' AND l.external_entity_type = 'album' \
                 WHERE m.local_album_id = ?1",
                [&album],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("decided")
    };
    assert_eq!(
        decided(),
        ("confirmed".to_owned(), None, "automatic".to_owned())
    );
    let (status, stats) = app
        .call("GET", "/api/v3/library/stats", &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{stats}");
    assert_eq!(stats["guess_count"], json!(0), "{stats}");
    let (status, detail) = app
        .call(
            "GET",
            &format!("/api/v3/library/albums/{album}"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["identity_state"], json!("deezer"), "{detail}");

    // A sure guess left waiting (found before this rule) is swept up.
    app.seed_with(
        "UPDATE library_album_provider_matches SET match_state = 'suggested', \
         decided_by_user_id = NULL WHERE local_album_id = ?1",
        rusqlite::params![album],
    )
    .await;
    assert_eq!(matches.confirm_sure().await, Ok(1));
    assert_eq!(decided().0, "confirmed");
    assert_eq!(matches.confirm_sure().await, Ok(0));
}

/// Fork: "Use Deezer's title and artist" writes an accepted Deezer match's
/// names into the album's files through the edition tag write, with no
/// MusicBrainz id, and the scan that reads them back keeps the album's id,
/// so its match stays. Its undo puts the file's own names back.
#[tokio::test]
async fn an_accepted_deezer_match_writes_its_names_into_the_files() {
    use droppedneedle_library::provider_match::ProviderMatches;
    use droppedneedle_library::tags::{TagField, read_fields};
    use droppedneedle_providers::Providers;
    use droppedneedle_providers::test_support::ScriptedWire;

    let rig = Rig::start("lib-deezer-tags").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    plant(&music, "album-d/01.flac", "flac_full_01.flac");
    rig.pause_identification().await;
    app.add_library_folder("music", &music).await;
    let file = music.join("album-d/01.flac");
    let track = rig
        .scan_store
        .track_at("music", "album-d/01.flac")
        .unwrap()
        .expect("track indexed");
    let album = track_album(app, &headers, &track).await;
    app.seed_with(
        "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
         candidates_json, updated_at) VALUES (?1, 'unmatched', 'NO_CANDIDATE', '[]', 1)",
        rusqlite::params![album],
    )
    .await;
    let (status, detail) = app
        .call(
            "GET",
            &format!("/api/v3/library/albums/{album}"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    let (status, tracks) = app
        .call(
            "GET",
            &format!("/api/v3/library/albums/{album}/tracks"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{tracks}");
    let held = &tracks["items"][0];
    let seconds = held["duration_seconds"].as_f64().unwrap_or(200.0).round() as i64;

    // Fork: another edition's title, so the guess is not sure and waits.
    let deluxe = format!("{} (Deluxe)", detail["title"].as_str().unwrap_or(""));
    let wire = Arc::new(ScriptedWire::new());
    let json_type = [("content-type", "application/json")];
    wire.answer(
        "http://127.0.0.1:9/deezer/search/album",
        200,
        &json_type,
        json!({"data": [{"id": 42, "title": deluxe, "nb_tracks": 1,
            "artist": {"id": 7, "name": detail["artist_name"]}}]})
        .to_string(),
    );
    wire.answer(
        "http://127.0.0.1:9/deezer/album/42",
        200,
        &json_type,
        json!({
            "id": 42, "title": deluxe, "label": "Own Label",
            "release_date": "2019-05-03", "record_type": "album",
            "artist": {"id": 7, "name": detail["artist_name"]},
            "tracks": {"data": [
                {"id": 1001, "title": held["title"], "duration": seconds}
            ]}
        })
        .to_string(),
    );
    let matches = ProviderMatches::new(
        droppedneedle_kernel::db::Db::open_for_tests(&app.config.library_db_path)
            .expect("database opens"),
        Providers::unpaced(wire.clone()).previews.clone(),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    assert_eq!(matches.suggest_some(10).await, Ok(1));
    // Deezer names the album and its track otherwise than the tags do.
    app.seed_with(
        "UPDATE library_album_provider_matches SET title = 'Deezer Title', \
         artist_name = 'Deezer Artist', \
         tracks_json = json_set(tracks_json, '$[0].title', ?2) WHERE local_album_id = ?1",
        rusqlite::params![
            album,
            format!("{} (Deezer)", held["title"].as_str().unwrap_or(""))
        ],
    )
    .await;
    let (status, body) = app
        .call(
            "PUT",
            &format!("/api/v3/library/albums/{album}/provider-match"),
            &headers,
            Some(json!({"accept": true})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // The folder writes tags by hand with the Picard profile.
    let page = "/api/v3/settings/library-management";
    let (code, saved) = app.call("GET", page, &headers, None).await;
    assert_eq!(code, StatusCode::OK, "{saved}");
    let mut settings = saved.clone();
    settings
        .as_object_mut()
        .expect("settings")
        .remove("settings_revision");
    settings["root_assignments"] = json!([{
        "root_id": "music",
        "profile_id": droppedneedle_library::management::settings::PICARD_ORGANIZER_PROFILE_ID,
        "enabled": false,
        "overrides": {"metadata_enabled": true},
    }]);
    let (code, body) = app
        .call(
            "PUT",
            page,
            &headers,
            Some(json!({
                "settings": settings,
                "expected_settings_revision": saved["settings_revision"],
            })),
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{body}");

    let tags = format!("/api/v3/library/albums/{album}/edition/tags");
    // Fork: accepting gave the album its Deezer stand-in identity, so the
    // write names that identity's revision.
    let revision: i64 = app
        .db()
        .query_row(
            "SELECT row_revision FROM local_album_external_identities WHERE local_album_id = ?1",
            [&album],
            |row| row.get(0),
        )
        .expect("the album took its Deezer identity");
    // Fork: the edition is the Deezer album's stand-in release now; the
    // old `deezer:` write is for albums without an identity only.
    let release = droppedneedle_providers::virtual_ids::mint(
        "deezer",
        droppedneedle_providers::virtual_ids::Kind::Release,
        "42",
    );
    // Only the match the album holds now, at its revision.
    let (code, body) = app
        .call(
            "POST",
            &tags,
            &headers,
            Some(json!({"release_mbid": "deezer:41", "expected_identity_revision": revision})),
        )
        .await;
    assert_eq!(code, StatusCode::CONFLICT, "{body}");
    let (code, queued) = app
        .call(
            "POST",
            &tags,
            &headers,
            Some(json!({"release_mbid": release, "expected_identity_revision": revision})),
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{queued}");
    let job = queued["job_id"].as_str().expect("job id").to_owned();
    let uri = format!("{tags}/{job}");
    let planned = settled_tag_write(app, &headers, &uri).await;
    let files = planned["files"].as_array().expect("files");
    assert_eq!(files.len(), 1, "{planned}");
    assert!(files[0]["blocked"].is_null(), "{planned}");
    let before = read_fields(track_file(&file)).expect("fields read");
    write_planned(app, &headers, &uri, &queued["preview_token"]).await;

    let written = read_fields(track_file(&file)).expect("fields read");
    let one = |field: TagField| {
        written
            .get(&field)
            .and_then(|values| values.first())
            .cloned()
    };
    assert_eq!(one(TagField::Album).as_deref(), Some("Deezer Title"));
    assert_eq!(one(TagField::AlbumArtist).as_deref(), Some("Deezer Artist"));
    assert_eq!(
        one(TagField::Title),
        Some(format!("{} (Deezer)", held["title"].as_str().unwrap_or("")))
    );
    assert_eq!(one(TagField::Date).as_deref(), Some("2019-05-03"));
    assert_eq!(one(TagField::Label).as_deref(), Some("Own Label"));
    for field in [
        TagField::MusicBrainzReleaseId,
        TagField::MusicBrainzReleaseGroupId,
        TagField::MusicBrainzRecordingId,
        TagField::MusicBrainzReleaseTrackId,
    ] {
        assert_eq!(
            written.get(&field),
            before.get(&field),
            "{field:?} is left as it was"
        );
    }

    // Fork: the Deezer ids go into DEEZER_* tags.
    assert_eq!(one(TagField::DeezerAlbumId).as_deref(), Some("42"));
    assert_eq!(one(TagField::DeezerTrackId).as_deref(), Some("1001"));
    assert_eq!(one(TagField::DeezerArtistId).as_deref(), Some("7"));

    // Fork: an edition write on the album's stand-in identity keeps the
    // album, its identity and its match.
    let album_uri = format!("/api/v3/library/albums/{album}");
    let (status, detail) = app.call("GET", &album_uri, &headers, None).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    let after = track_album(app, &headers, &track).await;
    assert_eq!(after, album, "the album keeps its id");
    assert_eq!(detail["identity_state"], json!("deezer"), "{detail}");
    assert_eq!(
        detail["provider_match"]["provider_album_id"],
        json!("42"),
        "the match stays: {detail}"
    );

    // Its undo puts the file's own names back.
    undo_written(app, &headers, &tags, &job).await;
    let undone = read_fields(track_file(&file)).expect("fields read");
    assert_eq!(undone.get(&TagField::Album), before.get(&TagField::Album));
    assert_eq!(undone.get(&TagField::Title), before.get(&TagField::Title));
}

/// Fork: an unlinked artist whose accepted Deezer match names a Deezer
/// artist MusicBrainz links to one artist is linked to it; one whose
/// MusicBrainz artist another record already holds is offered as a merge
/// into that record instead; a Deezer artist MusicBrainz has nothing for,
/// or several artists for, changes nothing. Each is asked once.
#[tokio::test]
async fn an_artist_is_linked_by_its_deezer_artists_musicbrainz_link() {
    use droppedneedle_library::artist_match::{ArtistSuggestions, DeezerLinkTurn};
    use droppedneedle_providers::Providers;
    use droppedneedle_providers::RequestPriority;
    use droppedneedle_providers::musicbrainz::MbSource;
    use droppedneedle_providers::test_support::ScriptedWire;
    const LINKED: &str = "aaaaaaaa-0000-4000-8000-0000000000d1";
    const HELD: &str = "aaaaaaaa-0000-4000-8000-0000000000d2";
    const OTHER: &str = "aaaaaaaa-0000-4000-8000-0000000000d3";

    let rig = Rig::start("lib-deezer-links").await;
    let app = &rig.app;
    let _paused = rig.pause_identification().await;
    let music = app.config.root_app_dir.join("music");
    for (folder, album, name) in [
        ("a", "Album A", "Solo One"),
        ("b", "Album B", "Twin"),
        ("c", "Album C", "Twin Held"),
        ("d", "Album D", "Nobody"),
        ("e", "Album E", "Many"),
    ] {
        let file = plant(&music, &format!("{folder}/01.flac"), "management_full.flac");
        tag_artist(&file, album, name, None, None);
    }
    app.add_library_folder("music", &music).await;
    let db = app.db();
    let artist_of = |album: &str| -> String {
        db.query_row(
            "SELECT album_artist_id FROM local_albums WHERE title = ?1",
            [album],
            |row| row.get(0),
        )
        .expect("album indexed")
    };
    let album_of = |album: &str| -> String {
        db.query_row(
            "SELECT id FROM local_albums WHERE title = ?1",
            [album],
            |row| row.get(0),
        )
        .expect("album indexed")
    };
    let (a, b, c, d, e) = (
        artist_of("Album A"),
        artist_of("Album B"),
        artist_of("Album C"),
        artist_of("Album D"),
        artist_of("Album E"),
    );
    app.seed(format!(
        "INSERT INTO local_artist_external_identities (local_artist_id, provider, \
         provider_artist_id, decision_source, selected_at) \
         VALUES ('{c}', 'musicbrainz', '{HELD}', 'manual', 1)"
    ))
    .await;
    for (album, deezer) in [
        ("Album A", 101),
        ("Album B", 102),
        ("Album D", 104),
        ("Album E", 105),
    ] {
        app.seed(format!(
            "INSERT INTO library_album_provider_matches (local_album_id, provider, \
             provider_album_id, title, artist_name, provider_artist_id, score, match_state, \
             created_at, updated_at) VALUES ('{}', 'deezer', '{deezer}0', '{album}', 'x', \
             '{deezer}', 1.0, 'confirmed', 1, 1)",
            album_of(album)
        ))
        .await;
    }

    // MusicBrainz's answer for each Deezer artist, asked in artist id order.
    let relation = |mbid: &str| {
        json!({"type": "streaming", "type-id": "63cc5d1f-f096-4c94-a43f-ecb32ea94161",
            "target-type": "artist", "direction": "backward",
            "artist": {"id": mbid, "name": "someone"}})
    };
    let answers: HashMap<&str, (u16, Value)> = HashMap::from([
        (
            a.as_str(),
            (
                200,
                json!({"resource": "x", "relations": [relation(LINKED)]}),
            ),
        ),
        (
            b.as_str(),
            (200, json!({"resource": "x", "relations": [relation(HELD)]})),
        ),
        (d.as_str(), (404, json!({"error": "Not Found"}))),
        (
            e.as_str(),
            (
                200,
                json!({"resource": "x", "relations": [relation(LINKED), relation(OTHER)]}),
            ),
        ),
    ]);
    let mut order: Vec<&str> = answers.keys().copied().collect();
    order.sort_unstable();
    let wire = Arc::new(ScriptedWire::new());
    let json_type = [("content-type", "application/json")];
    for artist in &order {
        let (status, body) = &answers[artist];
        wire.answer(
            "http://127.0.0.1:9/musicbrainz/ws/2/url",
            *status,
            &json_type,
            body.to_string(),
        );
    }
    let providers = Providers::unpaced(wire.clone());
    let suggestions = ArtistSuggestions::new(
        droppedneedle_kernel::db::Db::open_for_tests(&app.config.library_db_path)
            .expect("database opens"),
        providers.previews.clone(),
        providers.musicbrainz.fixed(
            MbSource::Official {
                base_url: "http://127.0.0.1:9/musicbrainz/ws/2".to_owned(),
            },
            RequestPriority::BackgroundSync,
        ),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    assert_eq!(
        suggestions.link_some(10).await,
        Ok(DeezerLinkTurn {
            asked: 4,
            linked: 1,
            merges: 1
        })
    );
    let asked: Vec<String> = wire
        .sent()
        .iter()
        .filter_map(|sent| sent.query("resource"))
        .collect();
    assert_eq!(asked.len(), 4, "{asked:?}");
    assert!(
        asked
            .iter()
            .all(|url| url.starts_with("https://www.deezer.com/artist/10")),
        "{asked:?}"
    );

    let link = |artist: &str| -> Option<String> {
        db.query_row(
            "SELECT provider_artist_id FROM local_artist_external_identities \
             WHERE local_artist_id = ?1 AND provider = 'musicbrainz'",
            [artist],
            |row| row.get(0),
        )
        .ok()
    };
    assert_eq!(link(&a).as_deref(), Some(LINKED), "the one artist links");
    assert_eq!(link(&b), None, "another record holds that artist");
    assert_eq!(link(&d), None, "nothing found changes nothing");
    assert_eq!(link(&e), None, "two artists found change nothing");
    let (left, right) = if b < c { (&b, &c) } else { (&c, &b) };
    let offered: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM local_artist_merge_candidates WHERE left_artist_id = ?1 \
             AND right_artist_id = ?2 AND reason_code = 'SHARED_PROVIDER_IDENTITY' \
             AND state = 'open'",
            [left, right],
            |row| row.get(0),
        )
        .expect("merge read");
    assert_eq!(offered, 1, "the pair is offered as one artist");
    let merge: Option<String> = db
        .query_row(
            "SELECT merge_artist_id FROM library_artist_suggestions WHERE local_artist_id = ?1",
            [&b],
            |row| row.get(0),
        )
        .expect("suggestion kept");
    assert_eq!(
        merge.as_deref(),
        Some(c.as_str()),
        "the Artists tab shows the merge"
    );

    // Asked once: the next turn asks nobody.
    assert_eq!(
        suggestions.link_some(10).await,
        Ok(DeezerLinkTurn::default())
    );
    assert_eq!(wire.sent().len(), 4);
}

/// Fork: an album nothing on MusicBrainz fits whose closest candidate is
/// strong (0.85 or more, no file contradicting it) is listed under Best
/// guess, still unmatched, with that candidate to use; a candidate a file
/// contradicts stays under Not found however close it scores. The tab
/// counts agree with the lists.
#[tokio::test]
async fn check_albums_lists_a_strong_candidate_under_best_guess() {
    let rig = Rig::start("lib-check-strong").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    plant(&music, "album-s/01.flac", "flac_full_01.flac");
    plant(&music, "album-c/01.flac", "flac_full_02.flac");
    rig.pause_identification().await;
    app.add_library_folder("music", &music).await;
    let track = |path: &str| {
        rig.scan_store
            .track_at("music", path)
            .unwrap()
            .expect("track indexed")
    };
    let (strong_track, contradicted_track) = (track("album-s/01.flac"), track("album-c/01.flac"));
    let strong = track_album(app, &headers, &strong_track).await;
    let contradicted = track_album(app, &headers, &contradicted_track).await;
    let candidate = |track: &str, class: &str| {
        json!([{
            "candidate_key": "rg-1:rel-1",
            "release_group_mbid": "rg-1",
            "release_mbid": "rel-1",
            "album_title": "Close",
            "album_artist_name": "Someone",
            "track_evidence": [{
                "local_track_id": track,
                "classification": class,
                "evidence_kinds": ["title_and_length"],
                "recording_mbid": null,
                "release_track_mbid": null
            }],
            "score": 0.92,
            "reason_code": "CLOSE_MATCH"
        }])
        .to_string()
    };
    for (album, json) in [
        (&strong, candidate(&strong_track, "supported")),
        (
            &contradicted,
            candidate(&contradicted_track, "contradictory"),
        ),
    ] {
        app.seed_with(
            "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
             candidates_json, updated_at) VALUES (?1, 'unmatched', 'INSUFFICIENT_EVIDENCE', ?2, 1)",
            rusqlite::params![album, json],
        )
        .await;
    }

    let list = |state: &'static str| async move {
        let (status, body) = app
            .call(
                "GET",
                &format!("/api/v3/library/unconfirmed?state={state}"),
                &headers,
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    };
    let ids = |body: &Value| -> Vec<String> {
        body["items"]
            .as_array()
            .expect("items")
            .iter()
            .map(|row| row["album_id"].as_str().unwrap_or_default().to_owned())
            .collect()
    };
    let guesses = list("unconfirmed").await;
    assert_eq!(ids(&guesses), vec![strong.clone()], "{guesses}");
    assert_eq!(guesses["total"], json!(1), "{guesses}");
    let row = &guesses["items"][0];
    assert_eq!(row["state"], json!("unmatched"), "{guesses}");
    assert_eq!(row["guess"]["release_mbid"], json!("rel-1"), "{guesses}");
    assert_eq!(row["guess"]["score"], json!(0.92), "{guesses}");
    let not_found = list("unmatched").await;
    assert_eq!(ids(&not_found), vec![contradicted.clone()], "{not_found}");
    assert_eq!(not_found["total"], json!(1), "{not_found}");

    let (status, stats) = app
        .call("GET", "/api/v3/library/stats", &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{stats}");
    assert_eq!(stats["guess_count"], json!(1), "{stats}");
    assert_eq!(stats["not_found_count"], json!(1), "{stats}");
}

/// Fork: an album MusicBrainz has nothing for gets a Deezer best guess in
/// Check albums. "Use this" gives its page the match's label, genres and
/// track list (with the tracks it lacks marked) and links its file to
/// Deezer; "Not it" on an album with nothing to decide is a 404.
#[tokio::test]
async fn check_albums_suggests_a_deezer_album_for_an_album_musicbrainz_lacks() {
    use droppedneedle_library::provider_match::ProviderMatches;
    use droppedneedle_providers::Providers;
    use droppedneedle_providers::test_support::ScriptedWire;

    let rig = Rig::start("lib-check-deezer").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    plant(&music, "album-d/01.flac", "flac_full_01.flac");
    rig.pause_identification().await;
    app.add_library_folder("music", &music).await;
    let track = rig
        .scan_store
        .track_at("music", "album-d/01.flac")
        .unwrap()
        .expect("track indexed");
    let album = track_album(app, &headers, &track).await;
    app.seed_with(
        "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
         candidates_json, updated_at) VALUES (?1, 'unmatched', 'NO_CANDIDATE', '[]', 1)",
        rusqlite::params![album],
    )
    .await;
    let (status, detail) = app
        .call(
            "GET",
            &format!("/api/v3/library/albums/{album}"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["provider_match"], Value::Null, "{detail}");
    let (status, tracks) = app
        .call(
            "GET",
            &format!("/api/v3/library/albums/{album}/tracks"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{tracks}");
    let held = &tracks["items"][0];
    let seconds = held["duration_seconds"].as_f64().unwrap_or(200.0).round() as i64;

    // Fork: another edition's title, so the guess is not sure and waits.
    let deluxe = format!("{} (Deluxe)", detail["title"].as_str().unwrap_or(""));
    let wire = Arc::new(ScriptedWire::new());
    let json_type = [("content-type", "application/json")];
    wire.answer(
        "http://127.0.0.1:9/deezer/search/album",
        200,
        &json_type,
        json!({"data": [{"id": 42, "title": deluxe, "nb_tracks": 2,
            "artist": {"id": 7, "name": detail["artist_name"]}}]})
        .to_string(),
    );
    wire.answer(
        "http://127.0.0.1:9/deezer/album/42",
        200,
        &json_type,
        json!({
            "id": 42, "title": deluxe, "upc": "0123", "label": "Own Label",
            "release_date": "2019-05-03", "record_type": "album",
            "cover_xl": "http://127.0.0.1:9/cover.jpg", "link": "https://www.deezer.com/album/42",
            "genres": {"data": [{"name": "Jazz"}]},
            "artist": {"id": 7, "name": detail["artist_name"]},
            "tracks": {"data": [
                {"id": 1001, "title": held["title"], "duration": seconds},
                {"id": 1002, "title": "A Song Not Held", "duration": 100}
            ]}
        })
        .to_string(),
    );
    let matches = ProviderMatches::new(
        droppedneedle_kernel::db::Db::open_for_tests(&app.config.library_db_path)
            .expect("database opens"),
        Providers::unpaced(wire.clone()).previews.clone(),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    assert_eq!(matches.suggest_some(10).await, Ok(1));

    // The guess names the album, its artist and its one file: strong, so
    // the album leaves Not found for Best guess, still unmatched, and the
    // tab counts move with it.
    let (status, body) = app
        .call(
            "GET",
            "/api/v3/library/unconfirmed?state=unmatched",
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], json!(0), "{body}");
    let (status, stats) = app
        .call("GET", "/api/v3/library/stats", &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{stats}");
    assert_eq!(stats["guess_count"], json!(1), "{stats}");
    assert_eq!(stats["not_found_count"], json!(0), "{stats}");
    let (status, body) = app
        .call("GET", "/api/v3/library/unconfirmed", &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], json!(1), "{body}");
    let row = body["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|row| row["album_id"] == json!(album))
        .cloned()
        .expect("album listed");
    assert_eq!(row["state"], json!("unmatched"), "{body}");
    let guess = row["provider_guess"].clone();
    assert!(guess["score"].as_f64().unwrap_or(0.0) >= 0.85, "{body}");
    assert_eq!(guess["provider"], json!("deezer"), "{body}");
    assert_eq!(guess["provider_album_id"], json!("42"), "{body}");
    assert_eq!(guess["year"], json!(2019), "{body}");
    assert_eq!(guess["track_count"], json!(2), "{body}");
    assert_eq!(guess["matched_files"], json!(1), "{body}");

    let path = format!("/api/v3/library/albums/{album}/provider-match");
    let (status, body) = app
        .call("PUT", &path, &headers, Some(json!({"accept": true})))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], json!("confirmed"), "{body}");

    // An accepted match counts as matched: the album leaves Check albums.
    let (status, stats) = app
        .call("GET", "/api/v3/library/stats", &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{stats}");
    assert_eq!(stats["guess_count"], json!(0), "{stats}");
    assert_eq!(stats["not_found_count"], json!(0), "{stats}");
    assert_eq!(stats["local_only_count"], json!(0), "{stats}");
    for state in ["unconfirmed", "unmatched"] {
        let (status, body) = app
            .call(
                "GET",
                &format!("/api/v3/library/unconfirmed?state={state}"),
                &headers,
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["total"], json!(0), "{state}: {body}");
    }

    let (status, detail) = app
        .call(
            "GET",
            &format!("/api/v3/library/albums/{album}"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    let found = &detail["provider_match"];
    assert_eq!(detail["identity_state"], json!("deezer"), "{detail}");
    assert_eq!(found["label"], json!("Own Label"), "{detail}");
    assert_eq!(found["upc"], json!("0123"), "{detail}");
    assert_eq!(found["genres"], json!(["Jazz"]), "{detail}");
    assert_eq!(found["tracks"][0]["track_id"], json!(track), "{detail}");
    assert_eq!(found["tracks"][1]["track_id"], Value::Null, "{detail}");
    let links: i64 = app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM local_entity_source_links WHERE local_track_id = ?1 \
             AND provider = 'deezer' AND external_id = '1001'",
            [&track],
            |row| row.get(0),
        )
        .expect("links");
    assert_eq!(links, 1, "the file is linked to its Deezer track");

    // Fork: the album took Deezer stand-in ids as its identity, and the
    // album page (the catalogue's MusicBrainz endpoints) reads them from
    // the match, with nothing asked of MusicBrainz.
    let group = detail["release_group_mbid"]
        .as_str()
        .expect("an identity")
        .to_owned();
    assert!(
        droppedneedle_providers::virtual_ids::is_virtual(&group),
        "{detail}"
    );
    assert!(
        droppedneedle_providers::virtual_ids::is_virtual(
            detail["release_mbid"].as_str().unwrap_or("")
        ),
        "{detail}"
    );
    let (status, basic) = app
        .call(
            "GET",
            &format!("/api/v3/albums/{group}/basic"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{basic}");
    assert_eq!(basic["title"], json!(deluxe), "{basic}");
    let (status, listed) = app
        .call(
            "GET",
            &format!("/api/v3/albums/{group}/tracks"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let titles = listed.to_string();
    assert!(titles.contains("A Song Not Held"), "{listed}");
    let kept: i64 = app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM source_identities WHERE provider = 'deezer' \
             AND provider_album_id = '42'",
            [],
            |row| row.get(0),
        )
        .expect("source identities");
    assert!(
        kept >= 4,
        "group, release, artist, label and tracks are kept: {kept}"
    );

    let (status, body) = app
        .call(
            "PUT",
            "/api/v3/library/albums/no-such-album/provider-match",
            &headers,
            Some(json!({"accept": false})),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

/// Fork: an artist with no MusicBrainz link gets the MusicBrainz artist of
/// the same name as a suggestion in Check albums, and Deezer's artist of
/// that name as its picture and page; "Not it" turns the suggestion down
/// for good.
#[tokio::test]
async fn check_albums_suggests_a_musicbrainz_artist_for_an_unlinked_artist() {
    use droppedneedle_library::artist_match::ArtistSuggestions;
    use droppedneedle_providers::Providers;
    use droppedneedle_providers::RequestPriority;
    use droppedneedle_providers::musicbrainz::MbSource;
    use droppedneedle_providers::test_support::ScriptedWire;

    let rig = Rig::start("lib-check-artists").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    plant(&music, "album-a/01.flac", "flac_full_01.flac");
    rig.pause_identification().await;
    app.add_library_folder("music", &music).await;
    let track = rig
        .scan_store
        .track_at("music", "album-a/01.flac")
        .unwrap()
        .expect("track indexed");
    let album = track_album(app, &headers, &track).await;
    let (status, detail) = app
        .call(
            "GET",
            &format!("/api/v3/library/albums/{album}"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    let artist = detail["artist_id"].as_str().expect("artist id").to_owned();
    let name = detail["artist_name"].clone();
    let mbid = "5b11f4ce-a62d-471e-81fc-a69a8278c7da";

    let wire = Arc::new(ScriptedWire::new());
    let json_type = [("content-type", "application/json")];
    wire.answer(
        "http://127.0.0.1:9/musicbrainz/ws/2/artist",
        200,
        &json_type,
        json!({"count": 1, "offset": 0, "artists": [
            {"id": mbid, "score": 100, "name": name, "disambiguation": "test band"}
        ]})
        .to_string(),
    );
    wire.answer(
        "http://127.0.0.1:9/deezer/search/artist",
        200,
        &json_type,
        json!({"data": [{"id": 55, "name": name, "picture_xl": "http://127.0.0.1:9/pic.jpg",
            "link": "https://www.deezer.com/artist/55", "nb_fan": 1234}]})
        .to_string(),
    );
    let providers = Providers::unpaced(wire.clone());
    let suggestions = ArtistSuggestions::new(
        droppedneedle_kernel::db::Db::open_for_tests(&app.config.library_db_path)
            .expect("database opens"),
        providers.previews.clone(),
        providers.musicbrainz.fixed(
            MbSource::Official {
                base_url: "http://127.0.0.1:9/musicbrainz/ws/2".to_owned(),
            },
            RequestPriority::BackgroundSync,
        ),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    assert_eq!(suggestions.suggest_some(10).await, Ok(1));

    let (status, body) = app
        .call("GET", "/api/v3/library/artist-suggestions", &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let item = body["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|item| item["artist_id"] == json!(artist))
        .cloned()
        .expect("artist suggested");
    assert_eq!(
        item["musicbrainz"]["musicbrainz_artist_id"],
        json!(mbid),
        "{body}"
    );
    assert_eq!(
        item["musicbrainz"]["disambiguation"],
        json!("test band"),
        "{body}"
    );
    assert_eq!(item["merge"], Value::Null, "{body}");
    assert_eq!(item["fans"], json!(1234), "{body}");

    let (status, page) = app
        .call(
            "GET",
            &format!("/api/v3/library/artists/{artist}"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(
        page["provider"]["provider_artist_id"],
        json!("55"),
        "{page}"
    );
    assert_eq!(page["art_missing"], json!(false), "{page}");

    let path = format!("/api/v3/library/artists/{artist}/suggestion");
    let (status, body) = app.call("DELETE", &path, &headers, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) = app
        .call("GET", "/api/v3/library/artist-suggestions", &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body["items"]
            .as_array()
            .expect("items")
            .iter()
            .all(|item| item["artist_id"] != json!(artist)),
        "{body}"
    );
    let (status, body) = app.call("DELETE", &path, &headers, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

/// Fork: an album nothing fits still shows its closest MusicBrainz
/// candidate in Check albums, as a suggestion to take or pass on; one with
/// no candidate shows none.
#[tokio::test]
async fn check_albums_suggests_the_closest_candidate_for_an_unmatched_album() {
    let rig = Rig::start("lib-check-suggest").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    plant(&music, "album-s/01.flac", "flac_full_01.flac");
    plant(&music, "album-n/01.flac", "flac_full_02.flac");
    rig.pause_identification().await;
    app.add_library_folder("music", &music).await;
    let track = |path: &str| {
        rig.scan_store
            .track_at("music", path)
            .unwrap()
            .expect("track indexed")
    };
    let (suggested_track, bare_track) = (track("album-s/01.flac"), track("album-n/01.flac"));
    let suggested = track_album(app, &headers, &suggested_track).await;
    let bare = track_album(app, &headers, &bare_track).await;
    let candidates = json!([
        {
            "candidate_key": "rg-1:rel-1",
            "release_group_mbid": "rg-1",
            "release_mbid": "rel-1",
            "album_title": "Closest",
            "album_artist_name": "Someone",
            "track_evidence": [{
                "local_track_id": suggested_track,
                "classification": "supported",
                "evidence_kinds": ["title_and_length"],
                "recording_mbid": null,
                "release_track_mbid": null
            }],
            "score": 0.6,
            "reason_code": "CLOSE_MATCH"
        },
        {
            "candidate_key": "rg-2:rel-2",
            "release_group_mbid": "rg-2",
            "release_mbid": "rel-2",
            "album_title": "Further",
            "album_artist_name": "Someone",
            "track_evidence": [],
            "score": 0.3,
            "reason_code": "CLOSE_MATCH"
        }
    ]);
    for (album, code, json) in [
        (&suggested, "INSUFFICIENT_EVIDENCE", candidates.to_string()),
        (&bare, "NO_CANDIDATE", "[]".to_owned()),
    ] {
        app.seed_with(
            "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
             candidates_json, updated_at) VALUES (?1, 'unmatched', ?2, ?3, 1)",
            rusqlite::params![album, code, json],
        )
        .await;
    }

    let (status, body) = app
        .call(
            "GET",
            "/api/v3/library/unconfirmed?state=unmatched",
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let row = |album: &str| {
        body["items"]
            .as_array()
            .expect("items")
            .iter()
            .find(|row| row["album_id"] == json!(album))
            .cloned()
            .unwrap_or_else(|| panic!("{album} listed: {body}"))
    };
    let guess = &row(&suggested)["guess"];
    assert_eq!(guess["title"], json!("Closest"), "{body}");
    assert_eq!(guess["release_mbid"], json!("rel-1"), "{body}");
    assert_eq!(guess["matched_files"], json!(1), "{body}");
    assert_eq!(guess["score"], json!(0.6), "{body}");
    assert_eq!(row(&bare)["guess"], Value::Null, "{body}");
}

/// Fork: albums confirmed from Deezer before stand-in ids existed take
/// them from the backfill, once: a second pass changes nothing, the file
/// sits on its Deezer track, and the album page reads the stand-in group.
#[tokio::test]
async fn confirmed_deezer_albums_take_their_stand_in_identity_once() {
    use droppedneedle_providers::virtual_ids;

    let rig = Rig::start("lib-deezer-backfill").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    plant(&music, "album-d/01.flac", "flac_full_01.flac");
    rig.pause_identification().await;
    app.add_library_folder("music", &music).await;
    let track = rig
        .scan_store
        .track_at("music", "album-d/01.flac")
        .unwrap()
        .expect("track indexed");
    let album = track_album(app, &headers, &track).await;
    let (status, tracks) = app
        .call(
            "GET",
            &format!("/api/v3/library/albums/{album}/tracks"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{tracks}");
    let held = &tracks["items"][0];
    let tracks_json = json!([
        {"provider_track_id": "1001", "title": held["title"],
         "duration_seconds": held["duration_seconds"], "disc": 1, "position": 1, "isrc": null},
        {"provider_track_id": "1002", "title": "Not Held", "duration_seconds": 90.0,
         "disc": 1, "position": 2, "isrc": null}
    ]);
    app.seed_with(
        "INSERT INTO library_album_provider_matches (local_album_id, provider, \
         provider_album_id, title, artist_name, provider_artist_id, release_date, label, \
         record_type, tracks_json, score, match_state, created_at, updated_at) \
         VALUES (?1, 'deezer', '77', 'From Deezer', 'Deezer Artist', '9', '2020-01-02', \
         'A Label', 'ep', ?2, 1.0, 'confirmed', 1, 1)",
        rusqlite::params![album, tracks_json.to_string()],
    )
    .await;

    let db = droppedneedle_kernel::db::Db::open_for_tests(&app.config.library_db_path)
        .expect("database opens");
    let now = 1_800_000_000_000;
    assert_eq!(
        droppedneedle_library::sources::adopt::backfill_some(&db, 10, now).expect("backfill"),
        1
    );
    assert_eq!(
        droppedneedle_library::sources::adopt::backfill_some(&db, 10, now).expect("backfill"),
        0,
        "a second pass changes nothing"
    );
    let group = virtual_ids::mint("deezer", virtual_ids::Kind::ReleaseGroup, "77");
    let (status, detail) = app
        .call(
            "GET",
            &format!("/api/v3/library/albums/{album}"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["release_group_mbid"], json!(group), "{detail}");
    assert_eq!(detail["identity_state"], json!("deezer"), "{detail}");
    let (status, basic) = app
        .call(
            "GET",
            &format!("/api/v3/albums/{group}/basic"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{basic}");
    assert_eq!(basic["title"], json!("From Deezer"), "{basic}");
    let recording: String = app
        .db()
        .query_row(
            "SELECT recording_mbid FROM local_track_external_identities WHERE local_track_id = ?1",
            [&track],
            |row| row.get(0),
        )
        .expect("the file is on its Deezer track");
    assert_eq!(
        recording,
        virtual_ids::mint("deezer", virtual_ids::Kind::Recording, "1001")
    );
}

/// Fork: a joined credit ("A/B") is split into its artists and retired
/// into the first, once; the bulk accept takes only an exact-name best
/// guess that is the only MusicBrainz artist of its name; album evidence
/// links an artist its matched release credits under its name, but never
/// one whose suggestion a person turned down.
#[tokio::test]
async fn joined_credits_split_and_unlinked_artists_settle() {
    use droppedneedle_library::artist_match::ArtistSuggestions;
    use droppedneedle_providers::Providers;
    use droppedneedle_providers::RequestPriority;
    use droppedneedle_providers::musicbrainz::MbSource;
    use droppedneedle_providers::test_support::ScriptedWire;

    let rig = Rig::start("lib-artist-splits").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    plant(&music, "album-a/01.flac", "flac_full_01.flac");
    rig.pause_identification().await;
    app.add_library_folder("music", &music).await;
    let track = rig
        .scan_store
        .track_at("music", "album-a/01.flac")
        .unwrap()
        .expect("track indexed");
    let album = track_album(app, &headers, &track).await;
    let joined: String = app
        .db()
        .query_row(
            "SELECT album_artist_id FROM local_albums WHERE id = ?1",
            [&album],
            |row| row.get(0),
        )
        .expect("album artist");
    let writer = droppedneedle_kernel::db::Db::open_for_tests(&app.config.library_db_path)
        .expect("database opens");
    writer
        .run_sql(&format!(
            "UPDATE local_artists SET display_name = 'Jamie xx/Robyn', \
             folded_name = 'jamie xx/robyn' WHERE id = '{joined}'"
        ))
        .expect("artist renamed");

    let wire = Arc::new(ScriptedWire::new());
    let providers = Providers::unpaced(wire.clone());
    let suggestions = ArtistSuggestions::new(
        droppedneedle_kernel::db::Db::open_for_tests(&app.config.library_db_path)
            .expect("database opens"),
        providers.previews.clone(),
        providers.musicbrainz.fixed(
            MbSource::Official {
                base_url: "http://127.0.0.1:9/musicbrainz/ws/2".to_owned(),
            },
            RequestPriority::BackgroundSync,
        ),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );

    // The joined row is split: its credits name both artists, Jamie xx
    // leads, and the joined row is retired into Jamie xx.
    let turn = suggestions.backfill_turn().expect("backfill turn");
    assert_eq!(turn.split, 1, "{turn:?}");
    let credited = |sql: &str, subject: &str| -> Vec<String> {
        let db = app.db();
        let mut stmt = db.prepare(sql).expect("prepare");
        stmt.query_map([subject], |row| row.get::<_, String>(0))
            .expect("query")
            .collect::<Result<Vec<_>, _>>()
            .expect("rows")
    };
    let track_names = credited(
        "SELECT r.display_name FROM local_track_artists t JOIN local_artists r \
         ON r.id = t.local_artist_id WHERE t.local_track_id = ?1 ORDER BY t.position",
        &track,
    );
    assert_eq!(track_names, ["Jamie xx", "Robyn"]);
    let lead: (String, String) = app
        .db()
        .query_row(
            "SELECT r.id, r.display_name FROM local_albums a JOIN local_artists r \
             ON r.id = a.album_artist_id WHERE a.id = ?1",
            [&album],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("lead");
    assert_eq!(lead.1, "Jamie xx");
    let retired: Option<String> = app
        .db()
        .query_row(
            "SELECT retired_into_artist_id FROM local_artists WHERE id = ?1",
            [&joined],
            |row| row.get(0),
        )
        .expect("joined row");
    assert_eq!(retired.as_deref(), Some(lead.0.as_str()));
    let robyn: String = app
        .db()
        .query_row(
            "SELECT t.local_artist_id FROM local_track_artists t WHERE t.local_track_id = ?1 \
             AND t.position = 1",
            [&track],
            |row| row.get(0),
        )
        .expect("robyn");

    // Again: nothing more to split, the credits stay as they are.
    let turn = suggestions.backfill_turn().expect("second turn");
    assert_eq!(turn.split, 0, "{turn:?}");
    assert_eq!(
        credited(
            "SELECT r.display_name FROM local_track_artists t JOIN local_artists r \
             ON r.id = t.local_artist_id WHERE t.local_track_id = ?1 ORDER BY t.position",
            &track,
        ),
        ["Jamie xx", "Robyn"]
    );

    // Bulk accept: Jamie xx's guess is the only artist of the name;
    // Robyn's name is shared by three, so it is skipped.
    let jamie_mbid = "11111111-1111-4111-8111-111111111111";
    let shared_mbid = "22222222-2222-4222-8222-222222222222";
    for (artist, mbid, name, count) in [
        (lead.0.as_str(), jamie_mbid, "Jamie xx", 1),
        (robyn.as_str(), shared_mbid, "Robyn", 3),
    ] {
        writer
            .run_sql(&format!(
                "INSERT INTO library_artist_suggestions (local_artist_id, musicbrainz_artist_id, \
                 musicbrainz_name, suggestion_state, checked_at, updated_at, \
                 musicbrainz_exact_count) VALUES ('{artist}', '{mbid}', '{name}', 'open', 1, 1, \
                 {count}) ON CONFLICT (local_artist_id) DO UPDATE SET \
                 musicbrainz_artist_id = excluded.musicbrainz_artist_id, \
                 musicbrainz_name = excluded.musicbrainz_name, \
                 musicbrainz_exact_count = excluded.musicbrainz_exact_count"
            ))
            .expect("suggestion planted");
    }
    let path = "/api/v3/library/artist-suggestions/exact-name";
    let (status, body) = app.call("GET", path, &headers, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], json!(1), "{body}");
    let (status, body) = app.call("POST", path, &headers, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], json!(1), "{body}");
    let link = |artist: &str| -> Option<String> {
        app.db()
            .query_row(
                "SELECT provider_artist_id FROM local_artist_external_identities \
                 WHERE local_artist_id = ?1",
                [artist],
                |row| row.get(0),
            )
            .ok()
    };
    assert_eq!(link(&lead.0).as_deref(), Some(jamie_mbid));
    assert_eq!(link(&robyn), None);

    // Album evidence: the album's release credits Robyn under her name.
    let robyn_mbid = "33333333-3333-4333-8333-333333333333";
    let release_mbid = "44444444-4444-4444-8444-444444444444";
    let release = Release {
        id: release_mbid.to_owned(),
        release_group_id: "55555555-5555-4555-8555-555555555555".to_owned(),
        title: "Album".to_owned(),
        artists: vec![
            CreditedArtist {
                id: jamie_mbid.to_owned(),
                name: "Jamie xx".to_owned(),
                sort_name: None,
                join: " & ".to_owned(),
                disambiguation: None,
            },
            CreditedArtist {
                id: robyn_mbid.to_owned(),
                name: "Robyn".to_owned(),
                sort_name: None,
                join: String::new(),
                disambiguation: None,
            },
        ],
        ..Release::default()
    };
    writer
        .run_sql(&format!(
            "INSERT INTO local_album_external_identities (local_album_id, release_group_mbid, \
             release_mbid, decision_source, selected_at) VALUES ('{album}', \
             '55555555-5555-4555-8555-555555555555', '{release_mbid}', 'manual', 1) \
             ON CONFLICT (local_album_id, provider) DO UPDATE SET release_mbid = excluded.release_mbid; \
             INSERT INTO library_management_metadata_snapshots (id, provider, entity_kind, \
             entity_id, input_hash, canonical_payload_json, payload_sha256, fetched_at) VALUES \
             ('test-release', 'musicbrainz', 'release', '{release_mbid}', '{hash}', '{json}', \
             lower(hex(randomblob(32))), 1); \
             UPDATE library_artist_suggestions SET suggestion_state = 'declined', \
             album_evidence_checked_at = NULL WHERE local_artist_id = '{robyn}';",
            hash = droppedneedle_library::test_support::release_input_hash(),
            json = serde_json::to_string(&release).expect("release").replace('\'', "''"),
        ))
        .expect("album matched");
    // Declined: untouched.
    suggestions.backfill_turn().expect("declined turn");
    assert_eq!(link(&robyn), None);
    // Open again: the release credit links her.
    writer
        .run_sql(&format!(
            "UPDATE library_artist_suggestions SET suggestion_state = 'open', \
             album_evidence_checked_at = NULL WHERE local_artist_id = '{robyn}'"
        ))
        .expect("reopened");
    let turn = suggestions.backfill_turn().expect("evidence turn");
    assert_eq!(turn.linked, 1, "{turn:?}");
    assert_eq!(link(&robyn).as_deref(), Some(robyn_mbid));
    // A link a person (or the bulk accept) set is never moved.
    assert_eq!(link(&lead.0).as_deref(), Some(jamie_mbid));
}

/// Fork: the evidence ladder links an unlinked artist whose ISRCs credit
/// one MusicBrainz artist under its name (asking MusicBrainz once, then
/// from its own kept answers), leaves one whose ISRCs disagree open with a
/// reason the Artists tab shows, and never touches an artist a person
/// turned down or linked.
#[tokio::test]
async fn the_evidence_ladder_links_by_isrc_and_leaves_people_alone() {
    use droppedneedle_library::artist_match::ArtistSuggestions;
    use droppedneedle_library::artist_match::ladder::LadderTurn;
    use droppedneedle_providers::Providers;
    use droppedneedle_providers::RequestPriority;
    use droppedneedle_providers::musicbrainz::MbSource;
    use droppedneedle_providers::test_support::ScriptedWire;
    const WILLO: &str = "aaaaaaaa-0000-4000-8000-0000000000e1";
    const OTHER: &str = "aaaaaaaa-0000-4000-8000-0000000000e2";
    const FETCHED: &str = "aaaaaaaa-0000-4000-8000-0000000000e3";
    const PERSONS: &str = "aaaaaaaa-0000-4000-8000-0000000000e4";

    let rig = Rig::start("lib-artist-ladder").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let _paused = rig.pause_identification().await;
    let music = app.config.root_app_dir.join("music");
    for (folder, album, name) in [
        ("a", "Album A", "Willo"),
        ("b", "Album B", "Split Mind"),
        ("c", "Album C", "Turned Down"),
        ("d", "Album D", "Hand Set"),
        ("e", "Album E", "Fetch Me"),
    ] {
        let file = plant(&music, &format!("{folder}/01.flac"), "management_full.flac");
        tag_artist(&file, album, name, None, None);
    }
    app.add_library_folder("music", &music).await;
    let db = app.db();
    let artist_of = |album: &str| -> String {
        db.query_row(
            "SELECT album_artist_id FROM local_albums WHERE title = ?1",
            [album],
            |row| row.get(0),
        )
        .expect("album indexed")
    };
    let track_of = |album: &str| -> String {
        db.query_row(
            "SELECT t.id FROM local_tracks t JOIN local_albums a ON a.id = t.local_album_id \
             WHERE a.title = ?1",
            [album],
            |row| row.get(0),
        )
        .expect("track indexed")
    };
    let (willo, split, declined, person, fetch) = (
        artist_of("Album A"),
        artist_of("Album B"),
        artist_of("Album C"),
        artist_of("Album D"),
        artist_of("Album E"),
    );
    let user: String = db
        .query_row("SELECT id FROM auth_users LIMIT 1", [], |row| row.get(0))
        .expect("admin");
    let isrc = |album: &str, isrc: &str| {
        format!(
            "INSERT INTO local_entity_source_links (id, local_track_id, provider, \
             external_entity_type, external_id, canonical_url, decision_source, verified_at, \
             created_at, updated_at) VALUES ('{isrc}', '{}', 'isrc', 'recording', '{isrc}', \
             'isrc:{isrc}', 'automatic', 1, 1, 1)",
            track_of(album)
        )
    };
    // Two ISRCs credit Willo; two credit different artists named Split
    // Mind; the declined and person-linked artists' ISRCs credit someone.
    let credits = |mbid: &str, name: &str| json!([[mbid, name, name]]).to_string();
    for (album, code, answer) in [
        ("Album A", "USAAA0000001", credits(WILLO, "Willo")),
        ("Album A", "USAAA0000002", credits(WILLO, "WILLO")),
        ("Album B", "USAAA0000003", credits(WILLO, "Split Mind")),
        ("Album B", "USAAA0000004", credits(OTHER, "Split Mind")),
        ("Album C", "USAAA0000005", credits(OTHER, "Turned Down")),
        ("Album D", "USAAA0000006", credits(OTHER, "Hand Set")),
    ] {
        app.seed(isrc(album, code)).await;
        app.seed(format!(
            "INSERT INTO library_artist_evidence_cache (lookup, answer, fetched_at) \
             VALUES ('isrc:{code}', '{answer}', 9000000000000)"
        ))
        .await;
    }
    app.seed(isrc("Album E", "USAAA0000007")).await;
    app.seed(format!(
        "INSERT INTO library_artist_suggestions (local_artist_id, musicbrainz_artist_id, \
         musicbrainz_name, suggestion_state, decided_by_user_id, checked_at, updated_at) \
         VALUES ('{declined}', '{OTHER}', 'Turned Down', 'declined', '{user}', 1, 1)"
    ))
    .await;
    app.seed(format!(
        "INSERT INTO local_artist_external_identities (local_artist_id, provider, \
         provider_artist_id, decision_source, selected_by_user_id, selected_at) \
         VALUES ('{person}', 'musicbrainz', '{PERSONS}', 'manual', '{user}', 1)"
    ))
    .await;
    // Willo also has a best guess, so the Artists tab lists it until linked;
    // Split Mind's guess keeps it listed with its reason.
    app.seed(format!(
        "INSERT INTO library_artist_suggestions (local_artist_id, musicbrainz_artist_id, \
         musicbrainz_name, suggestion_state, checked_at, updated_at) \
         VALUES ('{split}', '{OTHER}', 'Split Mind', 'open', 1, 1)"
    ))
    .await;

    // The one ISRC not kept is asked of MusicBrainz.
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        "http://127.0.0.1:9/musicbrainz/ws/2/recording",
        200,
        &[("content-type", "application/json")],
        json!({"count": 1, "offset": 0, "recordings": [{"id": "bbbbbbbb-0000-4000-8000-000000000001",
            "title": "Album E 1", "artist-credit": [{"name": "Fetch Me", "joinphrase": "",
            "artist": {"id": FETCHED, "name": "Fetch Me"}}]}]})
        .to_string(),
    );
    let providers = Providers::unpaced(wire.clone());
    let suggestions = ArtistSuggestions::new(
        droppedneedle_kernel::db::Db::open_for_tests(&app.config.library_db_path)
            .expect("database opens"),
        providers.previews.clone(),
        providers.musicbrainz.fixed(
            MbSource::Official {
                base_url: "http://127.0.0.1:9/musicbrainz/ws/2".to_owned(),
            },
            RequestPriority::BackgroundSync,
        ),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    let turn = suggestions.ladder_some(10).await.expect("ladder turn");
    assert_eq!(
        turn,
        LadderTurn {
            checked: 3,
            linked: 2,
            merges: 0,
            deezer_only: 0
        }
    );
    let asked: Vec<String> = wire
        .sent()
        .iter()
        .filter_map(|sent| sent.query("query"))
        .collect();
    assert_eq!(asked, vec!["isrc:USAAA0000007".to_owned()]);

    let link = |artist: &str| -> Option<(String, String)> {
        db.query_row(
            "SELECT provider_artist_id, decision_source FROM local_artist_external_identities \
             WHERE local_artist_id = ?1",
            [artist],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .ok()
    };
    assert_eq!(link(&willo), Some((WILLO.to_owned(), "manual".to_owned())));
    assert_eq!(
        link(&fetch),
        Some((FETCHED.to_owned(), "manual".to_owned()))
    );
    assert_eq!(link(&split), None, "disagreeing ISRCs link nothing");
    assert_eq!(link(&declined), None, "a turned-down artist is untouched");
    assert_eq!(
        link(&person),
        Some((PERSONS.to_owned(), "manual".to_owned())),
        "a person's link is untouched"
    );
    let reason: String = db
        .query_row(
            "SELECT reason_code FROM library_catalog_actions WHERE local_artist_id = ?1",
            [&willo],
            |row| row.get(0),
        )
        .expect("audited");
    assert_eq!(reason, "ARTIST_LINK_FROM_ISRC");
    let kept: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM library_artist_evidence_cache WHERE lookup = 'isrc:USAAA0000007'",
            [],
            |row| row.get(0),
        )
        .expect("cache read");
    assert_eq!(kept, 1, "the answer is kept");

    let (status, body) = app
        .call("GET", "/api/v3/library/artist-suggestions", &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let item = body["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|item| item["artist_id"] == json!(split))
        .cloned()
        .expect("split mind listed");
    assert_eq!(
        item["open_reason"],
        json!("Its ISRCs credit 2 different MusicBrainz artists named Split Mind"),
        "{body}"
    );

    // Checked: the next turn checks nobody and asks nothing.
    assert_eq!(suggestions.ladder_some(10).await, Ok(LadderTurn::default()));
    assert_eq!(wire.sent().len(), 1);
}

/// Fork: Tidy up on a Duplicates group of the same album in two folders
/// keeps one album and names the second copy of each song as surplus.
#[tokio::test]
async fn tidy_up_plans_an_album_held_twice() {
    let rig = Rig::start("lib-tidy-dupes").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    plant(&music, "copy-a/01.flac", "flac_full_01.flac");
    plant(&music, "copy-b/01.flac", "flac_full_01.flac");
    rig.pause_identification().await;
    app.add_library_folder("music", &music).await;
    let first = rig
        .scan_store
        .track_at("music", "copy-a/01.flac")
        .unwrap()
        .expect("track indexed");
    let second = rig
        .scan_store
        .track_at("music", "copy-b/01.flac")
        .unwrap()
        .expect("track indexed");
    let first_album = track_album(app, &headers, &first).await;
    let second_album = track_album(app, &headers, &second).await;
    assert_ne!(first_album, second_album, "two folders make two albums");

    let (status, body) = app
        .call(
            "POST",
            "/api/v3/library/duplicates/tidy-plan",
            &headers,
            Some(json!({ "album_ids": [first_album, second_album] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let group = &body["plan"];
    assert_eq!(group["kind"], json!("same_songs"), "{body}");
    assert_eq!(group["albums"].as_array().map(Vec::len), Some(2), "{body}");
    let kept = group["keep_album_id"].as_str().expect("kept album");
    let surplus = if kept == first_album { &second } else { &first };
    assert_eq!(group["surplus_track_ids"], json!([surplus]), "{body}");
}
