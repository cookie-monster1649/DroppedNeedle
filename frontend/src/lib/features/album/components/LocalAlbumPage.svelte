<script lang="ts">
	import { goto } from '$app/navigation';
	import {
		Check,
		Disc3,
		ExternalLink,
		FileUp,
		FolderCog,
		FolderTree,
		Image as ImageIcon,
		Link,
		Pencil,
		Play,
		Trash2
	} from 'lucide-svelte';
	import { createShareLink } from '$lib/features/profile/queries/shares.svelte';
	import ShareLinkModal from '$lib/features/profile/components/ShareLinkModal.svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import NoFilesBadge from '$lib/features/library/components/NoFilesBadge.svelte';
	import LocalIdentityBadge from '$lib/features/library/components/LocalIdentityBadge.svelte';
	import ManagementHoldSection from '$lib/features/library-management/components/ManagementHoldSection.svelte';
	import RecycledRemovals from '$lib/features/library-management/components/RecycledRemovals.svelte';
	import AlbumHistory from '$lib/features/library/components/AlbumHistory.svelte';
	import AlbumRetagPairs from '$lib/features/library-management/components/AlbumRetagPairs.svelte';
	import EditionPlate from '$lib/features/library/components/edition/EditionPlate.svelte';
	import { editionSheet } from '$lib/features/library/components/edition/editionSheetState.svelte';
	import FoundOnDiscover from '$lib/features/discover/components/FoundOnDiscover.svelte';
	import AlbumGroupingDialog from '$lib/features/library-management/components/AlbumGroupingDialog.svelte';
	import SingleAlbumOrganizeModal from '$lib/features/library-management/components/SingleAlbumOrganizeModal.svelte';
	import LocalAlbumTrackList from '$lib/features/library/components/LocalAlbumTrackList.svelte';
	import TagEditor from '$lib/features/library/components/TagEditor.svelte';
	import LocalFilesIcon from '$lib/media/icons/LocalFilesIcon.svelte';
	import AlbumDownloadButton from './AlbumDownloadButton.svelte';
	import AlbumHero from './AlbumHero.svelte';
	import AlbumHeroSkeleton from './AlbumHeroSkeleton.svelte';
	import AlbumSourceBar from './AlbumSourceBar.svelte';
	import RequestRestButton from './RequestRestButton.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import TagWritePreview from '$lib/features/library/components/edition/TagWritePreview.svelte';
	import { createWantTrackMutation } from '$lib/features/album/queries/AlbumMutations.svelte';
	import type { TrackSlot } from '$lib/features/library/components/LocalAlbumTrackList.svelte';
	import DeleteAlbumModal from './DeleteAlbumModal.svelte';
	import EmptyCopyNote from './EmptyCopyNote.svelte';
	import ForgetAlbumModal from './ForgetAlbumModal.svelte';
	import BackButton from '$lib/ui/BackButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import ContextMenu, { type MenuItem } from '$lib/ui/ContextMenu.svelte';
	import PaperPanel from '$lib/ui/PaperPanel.svelte';
	import LazySection from '$lib/ui/LazySection.svelte';
	import RatingStars from '$lib/ui/RatingStars.svelte';
	import { formatTotalDurationSec } from '$lib/utils/formatting';
	import {
		getRatingsQuery,
		ratingOf,
		createSetRatingMutation
	} from '$lib/features/library/queries/ratings.svelte';
	import FavoriteHeart from '$lib/features/library/components/FavoriteHeart.svelte';
	import AlbumPlaceActions from './AlbumPlaceActions.svelte';
	import PlaceMark from './PlaceMark.svelte';
	import { mayPlay } from '$lib/features/library/state/place';
	import { createSetFavoriteMutation } from '$lib/features/library/queries/FavoriteMutations.svelte';
	import { getDownloadAccessQuery } from '$lib/features/album/queries/DownloadAccessQuery.svelte';
	import { createTrackPopularity } from '../state/trackPopularity.svelte';
	import TrackPopularityLegend from '$lib/media/TrackPopularityLegend.svelte';
	import {
		getAlbumEditionStatusQuery,
		getEditionPlanQuery
	} from '$lib/features/library/queries/EditionQueries.svelte';
	import {
		editionNote as noteOver,
		isIsrcCorrected,
		isTrackIdCorrected,
		notesByFile
	} from './albumEdition';
	import AddToPlaylistModal from '$lib/features/playlists/components/AddToPlaylistModal.svelte';
	import TrackCopiesDialog from './TrackCopiesDialog.svelte';
	import RemoveTrackFileDialog from './RemoveTrackFileDialog.svelte';
	import { createRemoveLibraryTrackMutation } from '$lib/features/library/queries/LibraryMutations.svelte';
	import { isStaleRevision } from '$lib/api/errors';
	import { toastStore } from '$lib/stores/toast';
	import { getTrackContextMenuItems } from './albumPlaybackHandlers';
	import type { QueueItem } from '$lib/features/player/playback/types';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import {
		buildDiscoveryQueueFromLocal,
		withPlayedFrom
	} from '$lib/features/player/playback/queueHelpers';
	import {
		getLibraryAlbumCopiesQuery,
		getLibraryAlbumDetailQuery,
		getLibraryAlbumTracksQuery
	} from '$lib/features/library/queries/LibraryQueries.svelte';
	import type { AlbumBasicInfo, LocalTrackInfo } from '$lib/features/album/queries/types';
	import type { TrackView } from '$lib/features/library/queries/types';
	import { createLibraryContributionMutation } from '$lib/features/library/queries/LibraryContributionMutations.svelte';
	import {
		albumCoverRefreshToast,
		createRefreshAlbumCoverMutation
	} from '$lib/features/library/queries/LibraryMutations.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { artistHref, libraryAlbumHref } from '$lib/utils/entityRoutes';

	interface Props {
		albumId: string;
	}

	let { albumId }: Props = $props();
	const albumQuery = getLibraryAlbumDetailQuery(() => albumId);
	const tracksQuery = getLibraryAlbumTracksQuery(() => albumId);
	const album = $derived(albumQuery.data);
	const tracks = $derived(tracksQuery.data?.items ?? []);
	const popularity = createTrackPopularity(() => tracks.map((track) => track.recording_mbid));
	// The track count is over files in the library: none means nothing to play.
	const hasFiles = $derived((album?.track_count ?? 0) > 0);
	const copiesQuery = getLibraryAlbumCopiesQuery(() =>
		album && !hasFiles && album.release_group_mbid && !album.guess_contradicted ? album.id : ''
	);
	const liveCopies = $derived(
		(copiesQuery.data?.items ?? []).filter((copy) => copy.track_count > 0)
	);
	const canForget = $derived(Boolean(album && !hasFiles && album.can_forget && authStore.isAdmin));
	const playable = $derived(mayPlay(album?.place));
	let placeMenu = $state<{ items: () => MenuItem[] } | null>(null);
	// The download buttons follow the admin's "Library downloads" setting.
	const downloadAccessQuery = getDownloadAccessQuery(() => authStore.user?.id);
	const downloadAllowed = $derived(downloadAccessQuery.data?.allowed === true);
	const contributionMutation = createLibraryContributionMutation();
	const refreshCover = createRefreshAlbumCoverMutation();

	// One ratings read for the album and its tracks, once the tracks are in.
	const ratingsQuery = getRatingsQuery(() =>
		album && tracksQuery.isSuccess
			? { albumIds: [album.id], trackIds: tracks.map((track) => track.id) }
			: null
	);
	const rate = createSetRatingMutation();
	const heart = createSetFavoriteMutation();

	// The edition plan's word on single files, read under the plate's keys.
	// A copy with no files has no edition to read: only its Put back and
	// history stay on its page.
	const userId = () => authStore.user?.id;
	const editionAlbumId = $derived(hasFiles ? albumId : '');
	const editionStatusQuery = getAlbumEditionStatusQuery(userId, () => editionAlbumId);
	const editionPlanQuery = getEditionPlanQuery(
		userId,
		() => editionAlbumId,
		() => null,
		() =>
			editionStatusQuery.data?.album_id === editionAlbumId &&
			editionStatusQuery.data.edition_kind === 'release'
	);
	const editionPlan = $derived(
		editionPlanQuery.data?.album_id === editionAlbumId ? editionPlanQuery.data : undefined
	);
	const fileNotes = $derived(editionPlan ? notesByFile(editionPlan) : undefined);
	const editionNote = $derived(
		noteOver(
			editionPlan?.files.filter(isTrackIdCorrected).length ?? 0,
			editionPlan?.files.filter(isIsrcCorrected).length ?? 0
		)
	);

	// Fork: an album MusicBrainz lacks, matched to a Deezer album, reads
	// like a MusicBrainz one: Deezer's whole track list with the files in
	// it and the tracks the library lacks inline as Missing (Request asks
	// for one by name), Deezer's facts in the hero, and its type above the
	// title. Files Deezer's list doesn't name follow at the end.
	const deezer = $derived(
		album?.provider_match && !album.release_group_mbid ? album.provider_match : null
	);
	const DEEZER_TYPES: Record<string, string> = {
		album: 'Album',
		ep: 'EP',
		single: 'Single',
		compile: 'Compilation'
	};
	const wantTrack = createWantTrackMutation();
	let asking = $state<string | null>(null);
	let wanted = $state<Set<string>>(new Set());
	let retagging = $state(false);
	const RETAG_SENTENCE =
		"Writes Deezer's album, album artist, artist, title, track number, date, ISRC and label into this album's files, and no MusicBrainz ids. The album takes the new names once its folder is scanned, which starts by itself.";

	type DeezerTrack = NonNullable<typeof deezer>['tracks'][number];

	// One missing Deezer track asked for by name, at its place on the
	// album so a file with no number of its own is filed in order.
	async function askFor(track: DeezerTrack): Promise<void> {
		if (!deezer) return;
		await wantTrack.mutateAsync({
			artistName: deezer.artist_name,
			trackTitle: track.title,
			albumTitle: deezer.title,
			durationSeconds: track.duration_seconds ?? null,
			isrc: track.isrc ?? null,
			trackNumber: track.position,
			discNumber: track.disc
		});
		wanted = new Set([...wanted, track.provider_track_id]);
	}

	async function want(track: DeezerTrack): Promise<void> {
		asking = track.provider_track_id;
		try {
			await askFor(track);
			toastStore.show({ message: `Asked for ${track.title}.`, type: 'success' });
		} catch {
			toastStore.show({ message: `Couldn't ask for ${track.title}.`, type: 'error' });
		} finally {
			asking = null;
		}
	}

	// Fork: "Request album" on a Deezer album: every track no file holds
	// and not already asked for, one by one, as each Request would.
	const deezerMissing = $derived(
		deezer
			? deezer.tracks.filter((track) => !track.track_id && !wanted.has(track.provider_track_id))
			: []
	);
	async function requestMissing(): Promise<{ message: string; ok: boolean }> {
		const asks = [...deezerMissing];
		let failed = 0;
		for (const track of asks) {
			asking = track.provider_track_id;
			try {
				await askFor(track);
			} catch {
				failed += 1;
			}
		}
		asking = null;
		const sent = asks.length - failed;
		if (sent === 0) {
			return { message: "The album couldn't be requested", ok: false };
		}
		const noun = sent === 1 ? 'track' : 'tracks';
		return {
			message:
				failed > 0
					? `Requesting ${sent} missing ${noun}; ${failed} couldn't be asked for.`
					: `Requesting ${sent} missing ${noun}.`,
			ok: true
		};
	}

	const deezerHeld = $derived(deezer ? deezer.tracks.filter((track) => track.track_id).length : 0);
	const deezerLength = $derived(
		deezer ? deezer.tracks.reduce((sum, track) => sum + (track.duration_seconds ?? 0), 0) : 0
	);
	const slots = $derived.by((): TrackSlot[] | undefined => {
		if (!deezer) return undefined;
		const multiDisc = deezer.tracks.some((track) => track.disc > 1);
		const byId = new Map(tracks.map((track) => [track.id, track]));
		const list: TrackSlot[] = deezer.tracks.map((entry) => {
			const number = multiDisc ? `${entry.disc}.${entry.position}` : `${entry.position}`;
			const held = entry.track_id ? byId.get(entry.track_id) : undefined;
			if (held) {
				return { key: held.id, number, track: held };
			}
			return {
				key: `deezer-${entry.provider_track_id}`,
				number,
				missing: {
					title: entry.title,
					duration_seconds: entry.duration_seconds ?? null,
					wanted: wanted.has(entry.provider_track_id),
					pending: asking === entry.provider_track_id,
					onwant: authStore.isTrusted ? () => void want(entry) : undefined
				}
			};
		});
		const placed = deezer.tracks.map((entry) => entry.track_id);
		for (const track of tracks) {
			if (!placed.includes(track.id)) {
				list.push({ key: track.id, number: `${track.disc_number}.${track.track_number}`, track });
			}
		}
		return list;
	});
	// The files in play order: Deezer's order on a Deezer-matched album.
	const orderedTracks = $derived(
		slots ? slots.flatMap((slot) => ('track' in slot ? [slot.track] : [])) : tracks
	);
	const deezerFacts = $derived(
		deezer
			? [
					...(deezer.label ? [{ label: 'Label', value: deezer.label }] : []),
					...(deezer.release_date ? [{ label: 'Released', value: deezer.release_date }] : []),
					...(deezer.upc ? [{ label: 'Barcode', value: deezer.upc }] : [])
				]
			: []
	);

	function play(shuffle: boolean): void {
		if (!playable) return;
		const queue = buildDiscoveryQueueFromLocal(orderedTracks);
		if (!queue.length) return;
		playerStore.playQueue(withPlayedFrom(queue, { kind: 'album', id: albumId }), 0, shuffle);
	}

	let playlistModal = $state<{ open: (tracks: QueueItem[]) => void } | null>(null);
	const shareLink = createShareLink();

	let tagEditorTrack = $state<TrackView | null>(null);
	let tagEditorOpen = $state(false);
	// The track whose other copies are shown, '' while none.
	let copiesTrackId = $state('');
	const verifiedTrackIds = $derived(new Set(tracksQuery.data?.verified_track_ids ?? []));

	function openTagEditor(track: TrackView): void {
		tagEditorTrack = track;
		tagEditorOpen = true;
	}

	// The shared builder's menu plus the admin-only tag editor: the native
	// track adapts to the provider shapes (the backend download param is the
	// file id, which is track.id on this path).
	function getLocalTrackMenuItems(track: TrackView): MenuItem[] {
		const albumForMenu: AlbumBasicInfo = {
			title: track.album_title,
			musicbrainz_id: track.release_group_mbid ?? track.album_id,
			artist_name: track.artist_name,
			artist_id: track.artist_id ?? '',
			in_library: true,
			place: album?.place ?? 'on_server'
		};
		const resolvedLocal: LocalTrackInfo = {
			track_file_id: track.id,
			title: track.title,
			track_number: track.track_number,
			disc_number: track.disc_number,
			duration_seconds: track.duration_seconds,
			size_bytes: track.file_size_bytes,
			format: track.format,
			bitrate: track.bit_rate ?? null,
			sample_rate: track.sample_rate ?? null,
			channels: track.channels ?? null
		};
		const items = getTrackContextMenuItems(
			{ position: track.track_number, disc_number: track.disc_number, title: track.title },
			albumForMenu,
			resolvedLocal,
			null,
			null,
			null,
			playlistModal,
			downloadAllowed,
			authStore.isTrusted ? () => openRemoveFile(track) : undefined,
			shareLink.can ? () => void shareLink.share('track', track.id) : undefined,
			verifiedTrackIds.has(track.id) ? () => (copiesTrackId = track.id) : undefined
		);
		if (authStore.isAdmin) {
			items.push({
				label: 'Edit tags',
				icon: Pencil,
				onclick: () => openTagEditor(track)
			});
		}
		return items;
	}

	// Fork: remove a wrong file, or the whole album, as on a MusicBrainz
	// album page. The files go to the recycle bin; a playlist song whose file
	// is removed is marked so syncs never fetch it again (a person may).
	const removeTrack = createRemoveLibraryTrackMutation();
	let removeFileTarget = $state<TrackView | null>(null);
	let removeFileError = $state<string | null>(null);

	function openRemoveFile(track: TrackView): void {
		removeFileError = null;
		removeFileTarget = track;
	}

	function confirmRemoveFile(): void {
		const target = removeFileTarget;
		if (!target || removeTrack.isPending) return;
		removeTrack.mutate(
			{
				fileId: target.id,
				expectedRevision: target.row_revision,
				albumMbid: target.release_group_mbid ?? albumId,
				albumId
			},
			{
				onSuccess: () => {
					removeFileTarget = null;
					void tracksQuery.refetch();
					void albumQuery.refetch();
					toastStore.show({ message: 'File removed', type: 'success' });
				},
				onError: (error) => {
					if (isStaleRevision(error)) {
						removeFileTarget = null;
						void tracksQuery.refetch();
						toastStore.show({ message: error.message, type: 'error' });
						return;
					}
					removeFileError = "Couldn't remove this file";
				}
			}
		);
	}

	const formatLabel = $derived.by(() => {
		const format = album?.format?.toLowerCase();
		if (!format) return null;
		return format === 'mixed' ? 'Mixed formats' : format.toUpperCase();
	});

	let organization = $state<{
		start: (action: 'split' | 'merge' | 'move' | 'reset') => void;
	} | null>(null);
	let organizeFilesOpen = $state(false);
	let organizeFilesAlbumId = $state('');
	let organizeFilesAlbumTitle = $state('');
	let removeDialogOpen = $state(false);
	let forgetDialogOpen = $state(false);

	const keepsOwnTags = $derived(
		editionStatusQuery.data?.album_id === editionAlbumId &&
			editionStatusQuery.data.keeps_own_tags === true
	);
	const canManageFiles = $derived(Boolean(authStore.isAdmin && hasFiles && !keepsOwnTags));

	function openSingleAlbumOrganize(targetAlbumId: string, title?: string): void {
		if (!authStore.isAdmin || !targetAlbumId) return;
		organizeFilesAlbumId = targetAlbumId;
		organizeFilesAlbumTitle = title ?? album?.title ?? '';
		organizeFilesOpen = true;
	}

	async function handleRefreshCover(): Promise<void> {
		if (!album) return;
		try {
			const result = await refreshCover.mutateAsync({
				localAlbumId: album.id,
				bustMbids: [album.release_group_mbid, album.release_mbid]
			});
			toastStore.show(albumCoverRefreshToast(result));
		} catch (e) {
			toastStore.show({
				message: e instanceof Error ? e.message : 'Cover refresh failed.',
				type: 'error'
			});
		}
	}

	// The hero's menu: Album organization's four actions and Remove for an
	// album with files, for admins, and the MusicBrainz contribution for a
	// curator on a local-only album.
	const menuItems = $derived.by(() => {
		const items: MenuItem[] = [];
		if (shareLink.can && album && hasFiles) {
			const shared = album;
			items.push({
				label: 'Share link',
				icon: Link,
				onclick: () => void shareLink.share('album', shared.id)
			});
		}
		if (placeMenu) items.push(...placeMenu.items());
		if (authStore.isAdmin) {
			if (album && Boolean(album.release_mbid || album.release_group_mbid)) {
				items.push({
					label: refreshCover.isPending ? 'Refreshing cover...' : 'Refresh cover',
					icon: ImageIcon,
					disabled: refreshCover.isPending,
					onclick: () => void handleRefreshCover()
				});
			}
			if (canManageFiles && album) {
				items.push({
					label: 'Organize this album...',
					icon: FolderCog,
					onclick: () => openSingleAlbumOrganize(album.id, album.title)
				});
			}
			items.push(
				{ label: 'Split album...', icon: FolderTree, onclick: () => organization?.start('split') },
				{
					label: 'Merge with another local album...',
					icon: FolderTree,
					onclick: () => organization?.start('merge')
				},
				{ label: 'Move tracks...', icon: FolderTree, onclick: () => organization?.start('move') },
				{
					label: 'Reset manual grouping...',
					icon: FolderTree,
					onclick: () => organization?.start('reset')
				}
			);
			if (hasFiles) {
				items.push({
					label: 'Remove from server...',
					icon: Trash2,
					className: 'text-error',
					onclick: () => (removeDialogOpen = true)
				});
			} else if (canForget) {
				items.push({
					label: 'Forget album...',
					icon: Trash2,
					className: 'text-error',
					onclick: () => (forgetDialogOpen = true)
				});
			}
		}
		if (authStore.isTrusted && album && album.identity_state !== 'linked') {
			items.push({
				label: album.contribution_id ? 'Contribution in progress' : 'Contribute to MusicBrainz',
				icon: FileUp,
				disabled: contributionMutation.isPending,
				onclick: openContribution
			});
		}
		// Fork: an album that came from Spotify can be added to MusicBrainz
		// from Spotify's own data (Harmony drafts the release: tracks,
		// ISRCs, barcode, label, links). Once it is in MusicBrainz, the
		// album is matched by its Spotify link.
		const spotifyAlbum = album?.spotify_album_id;
		if (spotifyAlbum && album && album.identity_state !== 'linked') {
			items.push({
				label: 'Add to MusicBrainz from Spotify',
				icon: ExternalLink,
				onclick: () =>
					window.open(
						harmonyUrl(`https://open.spotify.com/album/${spotifyAlbum}`),
						'_blank',
						'noopener'
					)
			});
		}
		// Fork: Harmony drafts a release from Deezer's album as well.
		if (!spotifyAlbum && deezer && album && album.identity_state !== 'linked') {
			items.push({
				label: 'Add to MusicBrainz from Deezer',
				icon: ExternalLink,
				onclick: () => window.open(harmonyUrl(deezer.url), '_blank', 'noopener')
			});
		}
		if (deezer) {
			items.push({
				label: 'Open on Deezer',
				icon: ExternalLink,
				onclick: () => window.open(deezer.url, '_blank', 'noopener')
			});
			if (authStore.isAdmin) {
				items.push({
					label: "Use Deezer's title and artist...",
					icon: FileUp,
					onclick: () => (retagging = true)
				});
			}
		}
		return items;
	});

	/** Harmony's release draft for a Spotify or Deezer album page. */
	function harmonyUrl(albumUrl: string): string {
		const url = new URL('https://harmony.pulsewidth.org.uk/release');
		url.searchParams.set('url', albumUrl);
		url.searchParams.set('category', 'preferred');
		return url.toString();
	}

	function openContribution(): void {
		if (!album) return;
		if (album.contribution_id) {
			void goto(withBasePath(`/library/contributions/${album.contribution_id}`));
			return;
		}
		contributionMutation.mutate(album.id);
	}

	// The mutation's effects refresh the caches; go back to the library.
	async function handleRemoved(): Promise<void> {
		removeDialogOpen = false;
		toastStore.show({ message: 'Removed from Library', type: 'success' });
		await goto(withBasePath('/library'));
	}

	async function handleForgotten(): Promise<void> {
		forgetDialogOpen = false;
		toastStore.show({ message: 'Album forgotten', type: 'success' });
		await goto(liveCopies[0] ? libraryAlbumHref(liveCopies[0]) : withBasePath('/library'));
	}
</script>

<svelte:head><title>{album?.title ?? 'Album'} - DroppedNeedle</title></svelte:head>

{#snippet back()}
	<BackButton fallback="/library/albums" />
{/snippet}

<div class="w-full">
	{#if albumQuery.isLoading}
		<AlbumHeroSkeleton tracks />
	{:else if albumQuery.isError || !album}
		<div class="dn-album-page">
			{@render back()}
			<div class="alert alert-error mt-4">
				<span>Couldn't load this album.</span>
				<Button size="sm" onclick={() => albumQuery.refetch()}>Retry</Button>
			</div>
		</div>
	{:else}
		<AlbumHero
			eyebrow={deezer?.record_type
				? (DEEZER_TYPES[deezer.record_type] ?? deezer.record_type)
				: album.is_compilation
					? 'Compilation'
					: 'Album'}
			title={album.title}
			facts={deezerFacts}
			{back}
		>
			{#snippet cover()}
				<AlbumImage
					albumId={album.id}
					mbid={album.release_group_mbid ?? ''}
					available={album.cover_available}
					artMissing={album.art_missing}
					alt={`Album cover for ${album.title} by ${album.artist_name || 'Unknown album artist'}`}
					size="full"
					requestSize={500}
					priority
					rounded="none"
					className="aspect-square w-full"
				/>
			{/snippet}

			{#snippet meta()}
				<a
					href={artistHref(album.artist_mbid ?? album.artist_id)}
					class="font-bold hover:underline"
				>
					{album.artist_name || 'Unknown album artist'}
				</a>
				<span class="opacity-50" aria-hidden="true">•</span>
				<span>{album.year ?? 'Year unknown'}</span>
				<span class="opacity-50" aria-hidden="true">•</span>
				{#if deezer}
					<span>{deezer.tracks.length} {deezer.tracks.length === 1 ? 'track' : 'tracks'}</span>
					{#if deezerLength}
						<span class="opacity-50" aria-hidden="true">•</span>
						<span>{formatTotalDurationSec(deezerLength)}</span>
					{/if}
				{:else}
					<span>{album.track_count} {album.track_count === 1 ? 'track' : 'tracks'}</span>
					{#if album.total_duration_seconds}
						<span class="opacity-50" aria-hidden="true">•</span>
						<span>{formatTotalDurationSec(album.total_duration_seconds)}</span>
					{/if}
				{/if}
				{#if hasFiles && formatLabel}
					<span class="opacity-50" aria-hidden="true">•</span>
					<span>{formatLabel}</span>
				{/if}
				<span class="flex items-center">
					<RatingStars
						size="md"
						value={ratingOf(ratingsQuery.data, 'album', album.id)}
						label={album.title}
						onchange={(rating) => rate.mutate({ kind: 'album', itemId: album.id, rating })}
					/>
					<FavoriteHeart
						size="md"
						favorite={album.favorite ?? false}
						onchange={(favorited) => heart.mutate({ kind: 'album', itemId: album.id, favorited })}
					/>
				</span>
			{/snippet}

			{#snippet details()}
				<div class="flex flex-wrap items-center gap-2">
					{#if !hasFiles}<NoFilesBadge />{/if}
					<LocalIdentityBadge
						state={album.identity_state}
						releaseMbid={album.release_mbid}
						subject="album"
						showDescription
					/>
				</div>
				{#if hasFiles || editionSheet.open}
					<EditionPlate
						copies={hasFiles ? [album] : []}
						onorganizefiles={canManageFiles
							? (targetId) => openSingleAlbumOrganize(targetId, album.title)
							: undefined}
					/>
				{/if}
				{#if deezer?.genres.length}
					<ul class="flex flex-wrap gap-1.5" aria-label="Album genres">
						{#each deezer.genres as genre (genre)}
							<li class="badge badge-ghost badge-sm">{genre}</li>
						{/each}
					</ul>
				{/if}
				<FoundOnDiscover mbid={album.release_group_mbid} />
			{/snippet}

			{#snippet actions()}
				{#if hasFiles}
					{#if playable}
						<Button
							variant="primary"
							icon={Play}
							class="min-w-28 [&_svg]:fill-current"
							disabled={!tracks.length}
							onclick={() => play(false)}
						>
							Play
						</Button>
					{/if}
					{#if deezer && deezerHeld < deezer.tracks.length}
						{#if authStore.isTrusted && deezerMissing.length > 0}
							<RequestRestButton
								kept={deezerHeld}
								total={deezer.tracks.length}
								asks={deezerMissing.length}
								onrequest={requestMissing}
							/>
						{:else}
							<StatusChip tone="warning" size="md" icon={Check}>
								In your library · {deezerHeld}/{deezer.tracks.length}
							</StatusChip>
						{/if}
					{/if}
					<AlbumPlaceActions
						bind:this={placeMenu}
						albumId={album.id}
						title={album.title}
						artist={album.artist_name}
						place={album.place}
					/>
					{#if album.place === 'yours'}
						<PlaceMark place="yours" long size="md" />
						<AlbumDownloadButton
							albumId={album.id}
							mbid={null}
							totalSizeBytes={album.total_size_bytes}
							trackCount={tracks.length}
							{downloadAllowed}
						/>
					{/if}
				{:else if canForget}
					<Button variant="danger-outline" icon={Trash2} onclick={() => (forgetDialogOpen = true)}>
						Forget album
					</Button>
				{/if}
				{#if menuItems.length > 0}
					<ContextMenu items={menuItems} trigger="button" label="More album actions" />
				{/if}
			{/snippet}
		</AlbumHero>

		<div class="dn-album-page space-y-8 pt-0">
			{#if !hasFiles && liveCopies.length > 0}
				<EmptyCopyNote
					copies={liveCopies}
					canForget={album.can_forget}
					onforget={() => (forgetDialogOpen = true)}
				/>
			{/if}

			<section class="space-y-3" aria-labelledby="local-tracks-title">
				<h2 id="local-tracks-title" class="text-2xl text-base-content sm:text-3xl">Tracks</h2>
				{#if deezer && retagging && authStore.isAdmin}
					<div class="rounded-box border border-base-content/10 bg-base-100 p-3">
						<TagWritePreview
							album={{ userId: authStore.user?.id, localId: album.id }}
							edition={{ releaseMbid: `deezer:${deezer.provider_album_id}`, identityRevision: 0 }}
							placing={false}
							placingSentenceId="provider-tags-sentence"
							sentence={RETAG_SENTENCE}
						/>
					</div>
				{/if}
				{#if tracksQuery.isLoading}
					<PaperPanel>
						<ul class="divide-y divide-paper-border" aria-busy="true">
							{#each Array(8) as _, index (index)}
								<li class="flex items-center gap-4 px-4 py-3">
									<div class="skeleton h-4 w-6"></div>
									<div class="skeleton h-4 flex-1"></div>
									<div class="skeleton h-4 w-12"></div>
								</li>
							{/each}
						</ul>
					</PaperPanel>
				{:else if tracksQuery.isError}
					<div class="alert alert-error">Couldn't load tracks.</div>
				{:else if !tracks.length}
					<Card class="text-center text-muted">
						<Disc3 class="mx-auto h-8 w-8 opacity-30" />
						<p>No playable tracks are attached to this album.</p>
					</Card>
				{:else}
					{#if editionNote}
						<p class="text-sm text-info">{editionNote}</p>
					{/if}
					{#if album.place === 'waiting'}
						<p class="text-sm text-muted">Plays once an admin approves it.</p>
					{/if}
					<PaperPanel>
						{#snippet head()}
							{#if playable}
								<AlbumSourceBar
									sourceLabel="Local Files"
									sourceColor="var(--color-accent)"
									trackCount={deezer ? deezerHeld : tracks.length}
									totalTracks={deezer ? deezer.tracks.length : tracks.length}
									extraBadge={formatLabel}
									onPlayAll={() => play(false)}
									onShuffle={() => play(true)}
								>
									{#snippet icon()}
										<LocalFilesIcon class="h-5 w-5" />
									{/snippet}
								</AlbumSourceBar>
							{/if}
							<TrackPopularityLegend tiers={popularity.legend} />
						{/snippet}
						<LocalAlbumTrackList
							tracks={orderedTracks}
							{slots}
							popularRecordings={popularity.tiers}
							framed={false}
							{playable}
							notes={fileNotes}
							getTrackMenuItems={playable ? getLocalTrackMenuItems : undefined}
							trackRatings={ratingsQuery.data?.tracks}
							onRateTrack={(trackId, rating) =>
								rate.mutate({ kind: 'track', itemId: trackId, rating })}
							onFavoriteTrack={(trackId, favorited) =>
								heart.mutate({ kind: 'track', itemId: trackId, favorited })}
						/>
					</PaperPanel>
				{/if}
				{#if deezer?.release_date}
					<p class="text-xs text-muted">
						<span class="font-semibold">Release Date:</span>
						{deezer.release_date}
					</p>
				{/if}
			</section>

			{#if authStore.isAdmin}
				<ManagementHoldSection {album} />
			{/if}

			{#if authStore.isTrusted}
				<LazySection>
					<RecycledRemovals albumId={album.id} releaseGroupMbid={album.release_group_mbid} />
				</LazySection>
			{/if}

			{#if authStore.isAdmin}
				<LazySection>
					<AlbumRetagPairs {albumId} />
				</LazySection>
			{/if}

			<LazySection>
				<AlbumHistory {albumId} />
			</LazySection>
		</div>

		{#if authStore.isAdmin}
			<AlbumGroupingDialog bind:this={organization} {album} {tracks} />
			{#if organizeFilesAlbumId}
				<SingleAlbumOrganizeModal
					bind:open={organizeFilesOpen}
					albumId={organizeFilesAlbumId}
					albumTitle={organizeFilesAlbumTitle}
					hasMusicBrainzLink={Boolean(album?.release_mbid || album?.release_group_mbid)}
					releaseGroupMbid={album?.release_group_mbid ?? null}
				/>
			{/if}
		{/if}
		{#if removeDialogOpen && album}
			<DeleteAlbumModal
				albumTitle={album.title}
				artistName={album.artist_name}
				musicbrainzId={album.id}
				ondeleted={handleRemoved}
				onclose={() => (removeDialogOpen = false)}
			/>
		{/if}
		{#if forgetDialogOpen && album}
			<ForgetAlbumModal
				albumId={album.id}
				albumTitle={album.title}
				artistName={album.artist_name}
				expectedRevision={album.row_revision}
				expectedListingRevision={album.listing_revision}
				hasLiveCopy={liveCopies.length > 0}
				onforgotten={handleForgotten}
				onclose={() => (forgetDialogOpen = false)}
			/>
		{/if}
		<AddToPlaylistModal bind:this={playlistModal} />
		<ShareLinkModal link={shareLink} />
		{#if copiesTrackId}
			<TrackCopiesDialog trackId={copiesTrackId} onclose={() => (copiesTrackId = '')} />
		{/if}
		{#if authStore.isAdmin && tagEditorTrack}
			{#key tagEditorTrack.id}
				<TagEditor track={tagEditorTrack} bind:open={tagEditorOpen} />
			{/key}
		{/if}
	{/if}
</div>

{#if removeFileTarget}
	<RemoveTrackFileDialog
		trackTitle={removeFileTarget.title}
		removing={removeTrack.isPending}
		error={removeFileError}
		onconfirm={confirmRemoveFile}
		onclose={() => {
			if (!removeTrack.isPending) removeFileTarget = null;
		}}
	/>
{/if}

<style>
	.dn-album-page {
		width: 100%;
		max-width: 80rem;
		margin: 0 auto;
		padding: 1rem 1rem 2rem;
	}
	@media (min-width: 768px) {
		.dn-album-page {
			padding-inline: 1.5rem;
		}
	}
	@media (min-width: 1024px) {
		.dn-album-page {
			padding-inline: 2rem;
		}
	}
</style>
