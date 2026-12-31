import { v3 } from '$lib/api/v3/endpoint';
import { api } from '$lib/api/client';
import type { QueueItem } from '$lib/features/player/playback/types';
import type { components } from '$lib/api/v3/openapi';
import { toPageDetail } from '$lib/features/playlists/queries/playlistV3Adapter';
import { downloadBlob } from '$lib/utils/blobDownload';

type Schemas = components['schemas'];

// The contract's rows with dates as ISO strings and every optional field
// filled, but the library place, which only a playlist's detail carries.
export type PlaylistTrack = Required<
	Omit<Schemas['PlaylistTrack'], 'created_at' | 'local_album_id' | 'place'>
> &
	Pick<Schemas['PlaylistTrack'], 'local_album_id' | 'place'> & {
		created_at: string;
	};

export type PlaylistSummary = Required<
	Omit<Schemas['PlaylistSummary'], 'created_at' | 'updated_at' | 'is_redacted' | 'sync_attention'>
> &
	Pick<Schemas['PlaylistSummary'], 'sync_attention'> & {
		created_at: string;
		updated_at: string;
		is_redacted: false;
	};

export type PlaylistDetail = PlaylistSummary & { tracks: PlaylistTrack[] };

/** A private playlist the caller may not read: count + owner only. */
export type RedactedPlaylist = Required<Omit<Schemas['RedactedPlaylist'], 'is_redacted'>> & {
	is_redacted: true;
};

export type PlaylistListItem = PlaylistSummary | RedactedPlaylist;
export type PlaylistDetailItem = PlaylistDetail | RedactedPlaylist;

export function isRedactedPlaylist(
	item: PlaylistListItem | PlaylistDetailItem
): item is RedactedPlaylist {
	return item.is_redacted === true;
}

export type TrackData = Schemas['TrackInput'] & { source_type: string };

export function queueItemToTrackData(item: QueueItem): TrackData {
	return {
		track_name: item.trackName,
		artist_name: item.artistName,
		album_name: item.albumName,
		album_id: item.albumId || null,
		artist_id: item.artistId || null,
		track_source_id: item.trackSourceId || null,
		cover_url: item.coverUrl,
		source_type: item.sourceType,
		available_sources: item.availableSources ?? null,
		format: item.format ?? null,
		track_number: item.trackNumber ?? null,
		disc_number: item.discNumber ?? null,
		duration: item.duration ?? null,
		plex_rating_key: item.plexRatingKey ?? null,
		recording_mbid: item.recordingIds?.[item.sourceType] ?? null
	};
}

// Thin helpers over the v3 contract: every call below hits /api/v3 and adapts
// the wire shape (epoch dates, optional provenance) to the page shapes above.

export async function fetchPlaylist(
	id: string,
	options?: { signal?: AbortSignal }
): Promise<PlaylistDetailItem> {
	const data = await api.v3.GET(
		v3('/api/v3/playlists/{playlist_id}', { path: { playlist_id: id } }),
		{ signal: options?.signal }
	);
	return toPageDetail(data);
}

/** A playlist export file format. */
export type PlaylistExportFormat = 'm3u8' | 'csv';

/**
 * Download one playlist as M3U8 or CSV. `prefix` goes before each path, for
 * a player that stores music under a folder. The server names the file and
 * leaves out entries with no local file; returns how many it left out.
 */
export async function downloadPlaylistExport(
	id: string,
	format: PlaylistExportFormat,
	prefix?: string
): Promise<number> {
	const trimmed = prefix?.trim() ?? '';
	const response = await downloadBlob(
		v3('/api/v3/playlists/{playlist_id}/export', {
			path: { playlist_id: id },
			query: { format, ...(trimmed ? { prefix: trimmed } : {}) }
		})
	);
	const skipped = Number.parseInt(response.headers.get('x-droppedneedle-skipped-tracks') ?? '', 10);
	return Number.isNaN(skipped) ? 0 : skipped;
}

export interface BatchRequestResult {
	success: boolean;
	message: string;
	requested: number;
	skipped: number;
}

type TrackIntakeBody = Schemas['TrackIntake'];
type WantIntakeBody = Schemas['WantIntake'];

/** What "request missing" would send: one request per missing track. */
export interface MissingPlan {
	tracks: TrackIntakeBody[];
	wants: WantIntakeBody[];
}

function isMissing(track: PlaylistTrack): boolean {
	// library_file_id means owned locally; a streaming source counts as available.
	return (
		!track.library_file_id && (!track.available_sources || track.available_sources.length === 0)
	);
}

/**
 * Fork (#204, brief §9.3): a missing row whose recording is known (the Spotify
 * import proves it by ISRC) becomes a track request, so only that track is
 * wanted. Rows with no recording are asked for by name (brief §6.1, Slice A):
 * the download searches by artist and title and its files wait in review,
 * so a playlist row never pulls in its whole album.
 */
export function planMissingRequests(tracks: PlaylistTrack[]): MissingPlan {
	const seenRecordings = new Set<string>();
	const seenNames = new Set<string>();
	const plan: MissingPlan = { tracks: [], wants: [] };
	for (const track of tracks) {
		if (!isMissing(track)) continue;
		const duration_seconds = track.duration ? Math.round(track.duration) : null;
		const recording = track.recording_mbid;
		if (recording) {
			if (seenRecordings.has(recording)) continue;
			seenRecordings.add(recording);
			plan.tracks.push({
				recording_mbid: recording,
				artist_name: track.artist_name || 'Unknown',
				track_title: track.track_name || 'Unknown',
				album_title: track.album_name || null,
				duration_seconds,
				release_group_mbid: track.album_id || null,
				artist_mbid: null,
				release_mbid: null
			});
			continue;
		}
		const artist = track.artist_name?.trim();
		const title = track.track_name?.trim();
		if (!artist || !title) continue;
		const name = `${artist.toLowerCase()}\u0000${title.toLowerCase()}`;
		if (seenNames.has(name)) continue;
		seenNames.add(name);
		plan.wants.push({
			artist_name: artist,
			track_title: title,
			album_title: track.album_name || null,
			duration_seconds,
			// The provider's ids ride with the want onto the placed track
			// (local_entity_source_links), which links it back to this row.
			isrc: track.isrc || null,
			spotify_track_id: track.spotify_track_id || null
		});
	}
	return plan;
}

export async function requestMissingTracks(tracks: PlaylistTrack[]): Promise<BatchRequestResult> {
	const plan = planMissingRequests(tracks);
	const total = plan.tracks.length + plan.wants.length;
	if (total === 0) {
		return {
			success: true,
			message: 'Nothing missing: every track is in your library or has a source',
			requested: 0,
			skipped: 0
		};
	}
	let requested = 0;
	let skipped = 0;
	const tally = async (asked: Promise<unknown>) => {
		try {
			await asked;
			requested += 1;
		} catch {
			skipped += 1;
		}
	};
	for (const body of plan.tracks) await tally(api.v3.POST(v3('/api/v3/requests/tracks'), body));
	for (const body of plan.wants) await tally(api.v3.POST(v3('/api/v3/requests/wants'), body));
	return {
		success: skipped === 0,
		message:
			`Requested ${total} ${total === 1 ? 'track' : 'tracks'}` +
			(skipped ? ` (${skipped} skipped)` : ''),
		requested,
		skipped
	};
}

/** Fork: a Spotify playlist's sync with Spotify. */
export type SpotifySyncState = components['schemas']['SpotifySyncState'];

/** Fork: whether one of the caller's Spotify playlists follows Spotify. */
export async function fetchSpotifySync(playlistId: string): Promise<SpotifySyncState> {
	return api.v3.GET(
		v3('/api/v3/acquire/spotify/synced/{playlist_id}', { path: { playlist_id: playlistId } })
	);
}

/** Fork: turn sync with Spotify (and requesting new songs) on or off. */
export async function setSpotifySync(
	playlistId: string,
	enabled: boolean,
	autoRequest: boolean
): Promise<SpotifySyncState> {
	return api.v3.PUT(
		v3('/api/v3/acquire/spotify/synced/{playlist_id}', { path: { playlist_id: playlistId } }),
		{ enabled, auto_request: autoRequest }
	);
}

/** Fork: where a playlist song stands for its owner (in the library, missing, fetching, held...). */
export type PlaylistRowState = components['schemas']['PlaylistRowState'];

/** Fork: each entry's state, keyed by playlist track id. */
export async function fetchPlaylistRows(
	playlistId: string
): Promise<Map<string, PlaylistRowState>> {
	const response = await api.v3.GET(
		v3('/api/v3/acquire/playlists/{playlist_id}/rows', { path: { playlist_id: playlistId } })
	);
	return new Map(response.rows.map((row) => [row.track_id, row.state]));
}
