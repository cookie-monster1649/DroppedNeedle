import { SpotifyQueryKeyFactory } from '$lib/queries/featureKeys';

import { v3 } from '$lib/api/v3/endpoint';
import { api } from '$lib/api/client';
import { authStore } from '$lib/stores/authStore.svelte';
import { createQuery } from '@tanstack/svelte-query';
import type { Getter } from 'runed';
import { createAppMutation, playlistsChanged, spotifyPlaylistsChanged } from '$lib/queries/effects';

export const getSpotifyPlaylistsQuery = () =>
	createQuery(() => ({
		gcTime: 10 * 60_000,
		refetchOnWindowFocus: false,
		queryKey: SpotifyQueryKeyFactory.playlists(authStore.user?.id),
		queryFn: ({ signal }: { signal: AbortSignal }) =>
			api.v3.GET(v3('/api/v3/acquire/spotify/playlists'), { signal }),
		retry: false
	}));

/**
 * Fork: the page shows the list as last read; this reads it at Spotify again
 * (one `/me/playlists` read) and refreshes the page from it.
 */
export const createRefreshSpotifyPlaylistsMutation = () =>
	createAppMutation(() => ({
		mutationFn: () =>
			api.v3.GET(v3('/api/v3/acquire/spotify/playlists', { query: { refresh: true } })),
		effects: () => [spotifyPlaylistsChanged(authStore.user?.id)]
	}));

/**
 * Fork: "Sync all now": the server checks every synced playlist and Liked
 * Songs in the background (each imported only when its snapshot changed).
 * A 409 carries the sentence to show.
 */
export const createSyncAllSpotifyMutation = () =>
	createAppMutation(() => ({
		mutationFn: () => api.v3.POST(v3('/api/v3/acquire/spotify/sync')),
		effects: () => [spotifyPlaylistsChanged(authStore.user?.id)]
	}));

interface ImportSpotifyPlaylistInput {
	id: string;
	name: string;
}

export const createImportSpotifyPlaylistMutation = () =>
	createAppMutation(() => ({
		// The name seeds the internal playlist record the import fills.
		mutationFn: (input: ImportSpotifyPlaylistInput) =>
			api.v3.POST(v3('/api/v3/acquire/spotify/playlists/{id}/import', { path: { id: input.id } }), {
				name: input.name
			}),
		effects: () => [
			playlistsChanged(authStore.user?.id),
			spotifyPlaylistsChanged(authStore.user?.id)
		]
	}));

/** The address Spotify sends the browser back to, for the saved redirect origin. */
export const getSpotifyRedirectUriQuery = (getOrigin: Getter<string | undefined>) =>
	createQuery(() => {
		const origin = getOrigin();
		return {
			enabled: origin !== undefined,
			queryKey: SpotifyQueryKeyFactory.redirectUri(authStore.user?.id, origin ?? null),
			queryFn: ({ signal }: { signal: AbortSignal }) =>
				api.v3.GET(v3('/api/v3/acquire/spotify/redirect-uri'), { signal })
		};
	});

/** Fork: how often a running import is checked while its page waits. */
export const IMPORT_POLL_MS = 2000;

/**
 * Fork: where the newest Spotify import into `playlistId` stands (`running`,
 * `done`, `failed` with a message, or `none`), checked every 2 s while it
 * runs so the page can show the tracklist the moment it is in.
 */
export const getSpotifyImportStatusQuery = (getPlaylistId: Getter<string | null>) =>
	createQuery(() => {
		const playlistId = getPlaylistId();
		return {
			enabled: playlistId !== null && Boolean(authStore.user?.id),
			refetchOnWindowFocus: false,
			queryKey: SpotifyQueryKeyFactory.importStatus(authStore.user?.id, playlistId),
			queryFn: ({ signal }: { signal: AbortSignal }) =>
				api.v3.GET(
					v3('/api/v3/acquire/spotify/imports/{playlist_id}', {
						path: { playlist_id: playlistId ?? '' }
					}),
					{ signal }
				),
			refetchInterval: (query: { state: { data?: { state: string } } }) =>
				query.state.data?.state === 'running' ? IMPORT_POLL_MS : false,
			retry: false
		};
	});
