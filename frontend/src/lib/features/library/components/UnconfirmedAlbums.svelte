<!--
	One Check albums list: albums whose edition is a best guess, that
	nothing fits, or that someone marked "Looks wrong". Each row shows the
	files and, for a guess, what "That's right" confirms. An album nothing
	fits shows its guesses (fork): MusicBrainz's closest candidate with "Use
	this", and Deezer's closest album with "Use this" and "Not it". With both,
	the stronger leads; their scores share one 0-to-1 scale. The Best guess
	list also holds albums nothing fits whose guess is strong, whichever
	catalogue it comes from. Compare opens the album's edition sheet, and
	Done there comes back here at the next album.
-->
<script lang="ts" module>
	export type WaitingView = 'unconfirmed' | 'unmatched' | 'looks_wrong';
</script>

<script lang="ts">
	import { tick } from 'svelte';
	import { CircleAlert, CircleHelp, Flag } from 'lucide-svelte';
	import { ApiError } from '$lib/api/errors';
	import { coverPath } from '$lib/api/covers';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import { withBasePath } from '$lib/utils/basePath';
	import { count } from '$lib/utils/formatting';
	import {
		createChooseAlbumEditionMutation,
		createClearLooksWrongMutation,
		createConfirmAlbumEditionMutation,
		createDecideProviderMatchMutation,
		createUndoAlbumEditionMutation,
		getWaitingAlbumsQuery,
		type WaitingAlbum
	} from '$lib/features/library/queries/EditionQueries.svelte';
	import { MATCH_FILES, NEEDS_MATCHING, failureSentence, fitLine } from './edition/editionCopy';

	interface Props {
		view: WaitingView;
		/** The album to bring into view first: the next one after an album compared. */
		focus?: string | null;
	}

	let { view, focus = null }: Props = $props();

	const PAGE = 50;
	const userId = () => authStore.user?.id;
	const query = getWaitingAlbumsQuery(userId, () => view, PAGE);
	const confirm = createConfirmAlbumEditionMutation();
	const undo = createUndoAlbumEditionMutation();
	const choose = createChooseAlbumEditionMutation();
	const clearMarks = createClearLooksWrongMutation();
	const decide = createDecideProviderMatchMutation();
	const items = $derived(query.data?.pages.flatMap((page) => page.items) ?? []);
	const total = $derived(query.data?.pages[0]?.total ?? 0);
	const busy = $derived(
		confirm.isPending || clearMarks.isPending || choose.isPending || decide.isPending
	);

	const EMPTY: Record<WaitingView, string> = {
		unconfirmed: 'No best guesses. Every matched album is confirmed.',
		unmatched: 'Every album matches something on MusicBrainz.',
		looks_wrong: 'Nobody has marked an album as looking wrong.'
	};

	let list = $state<HTMLUListElement | null>(null);

	function rowOf(albumId: string): HTMLElement | null {
		return list?.querySelector<HTMLElement>(`[data-album="${CSS.escape(albumId)}"]`) ?? null;
	}

	// The row after this one, to move to once this one is handled.
	function after(albumId: string): string | null {
		const at = items.findIndex((item) => item.album_id === albumId);
		return items[at + 1]?.album_id ?? null;
	}

	async function moveTo(albumId: string | null): Promise<void> {
		await tick();
		const row = albumId ? rowOf(albumId) : null;
		row?.querySelector<HTMLElement>('[data-row-focus]')?.focus();
	}

	// Brought back from an album's edition sheet: show the album after it.
	let focused = false;
	$effect(() => {
		if (focused || !focus || !items.length) return;
		focused = true;
		const row = rowOf(focus);
		if (!row) return;
		row.scrollIntoView({ block: 'center' });
		row.querySelector<HTMLElement>('[data-row-focus]')?.focus({ preventScroll: true });
	});

	function compareHref(item: WaitingAlbum): string {
		const next = after(item.album_id) ?? item.album_id;
		const params = new URLSearchParams({ edition: 'choose', from: view, next });
		return withBasePath(`/album/${encodeURIComponent(item.album_id)}?${params}`);
	}

	function failed(error: unknown, fallback: string): void {
		toastStore.show({ message: failureSentence(error, fallback), type: 'error' });
		// A stale row is read again, so the list shows the album as it is now.
		if (error instanceof ApiError && error.status === 409) void query.refetch();
	}

	async function thatsRight(item: WaitingAlbum): Promise<void> {
		const next = after(item.album_id);
		try {
			const status = await confirm.mutateAsync({
				userId: userId(),
				localId: item.album_id,
				identityRevision: item.identity_revision
			});
			const joined = status.album_id !== item.album_id;
			toastStore.show({
				message: joined
					? `Confirmed ${item.title} and joined with your other copy.`
					: `Confirmed ${item.title}.`,
				type: 'success',
				duration: 8000,
				...(status.undo_available
					? {
							action: {
								label: 'Undo',
								run: () =>
									undo
										.mutateAsync({
											userId: userId(),
											localId: status.album_id,
											identityRevision: status.identity_revision
										})
										.catch((error: unknown) =>
											failed(error, "The confirmation couldn't be undone.")
										)
							}
						}
					: {})
			});
			void moveTo(next);
		} catch (error) {
			failed(error, "This album couldn't be confirmed.");
		}
	}

	// A suggestion for an album nothing fits: take its closest candidate.
	const suggested = (item: WaitingAlbum) =>
		item.state === 'unmatched' && !needsMatching(item) && !!item.guess?.release_mbid;

	async function useThis(item: WaitingAlbum): Promise<void> {
		const release = item.guess?.release_mbid;
		if (!release) return;
		const next = after(item.album_id);
		try {
			await choose.mutateAsync({
				userId: userId(),
				localId: item.album_id,
				releaseMbid: release,
				identityRevision: item.identity_revision
			});
			toastStore.show({
				message: `${item.title} is now ${item.guess?.title ?? 'that edition'}.`,
				type: 'success'
			});
			void moveTo(next);
		} catch (error) {
			failed(error, "This edition couldn't be used. Compare to pick another.");
		}
	}

	// Fork: Deezer's closest album, for an album nothing on MusicBrainz fits.
	const fromDeezer = (item: WaitingAlbum) =>
		item.state === 'unmatched' && !needsMatching(item) ? (item.provider_guess ?? null) : null;

	type GuessSource = 'musicbrainz' | 'deezer';

	// Fork: an album nothing fits, its guesses, the stronger first. Both
	// scores run 0 to 1 (MusicBrainz's is 1 - distance, Deezer's its fit),
	// and a tie leads with MusicBrainz.
	function guessOrder(item: WaitingAlbum): GuessSource[] {
		const sources: { source: GuessSource; score: number }[] = [];
		if (suggested(item)) sources.push({ source: 'musicbrainz', score: item.guess?.score ?? 0 });
		const deezer = fromDeezer(item);
		if (deezer) sources.push({ source: 'deezer', score: deezer.score });
		return sources.sort((a, b) => b.score - a.score).map((entry) => entry.source);
	}

	function guessLabel(order: GuessSource[], index: number): string {
		const from = order[index] === 'deezer' ? 'Deezer' : 'MusicBrainz';
		if (index > 0) return `Also possible · from ${from}`;
		if (order.length === 1)
			return order[0] === 'deezer' ? 'Best guess · from Deezer' : 'Best guess';
		return `Best guess · from ${from}`;
	}

	async function decideGuess(item: WaitingAlbum, accept: boolean): Promise<void> {
		const found = item.provider_guess;
		if (!found) return;
		const next = after(item.album_id);
		try {
			await decide.mutateAsync({ userId: userId(), localId: item.album_id, accept });
			toastStore.show({
				message: accept
					? `${item.title} now uses ${found.title} from Deezer.`
					: `Deezer's guess for ${item.title} is set aside.`,
				type: 'success'
			});
			void moveTo(next);
		} catch (error) {
			failed(error, "This guess couldn't be saved.");
		}
	}

	function providerLine(item: WaitingAlbum): string {
		const found = item.provider_guess;
		if (!found) return '';
		return [
			found.artist_name,
			found.year ? String(found.year) : '',
			`${found.matched_files} of ${count(item.file_count, 'file', 'files')} on its ${count(found.track_count, 'track', 'tracks')}`
		]
			.filter(Boolean)
			.join(' · ');
	}

	async function looksFine(item: WaitingAlbum): Promise<void> {
		const next = after(item.album_id);
		try {
			await clearMarks.mutateAsync({ userId: userId(), localId: item.album_id });
			toastStore.show({ message: `Marks cleared on ${item.title}.`, type: 'success' });
			void moveTo(next);
		} catch (error) {
			failed(error, "The marks couldn't be cleared.");
		}
	}

	// An edition a curator took though no file fits it: its files wait to be
	// matched by hand, not to be found.
	const needsMatching = (item: WaitingAlbum) =>
		item.state === 'unmatched' && item.reason.code === 'CHOSEN_EDITION_FITS_NO_FILE';

	function stateLabel(item: WaitingAlbum): string {
		if (needsMatching(item)) return NEEDS_MATCHING;
		if (item.state === 'unmatched') return 'Not found';
		if (item.state === 'unconfirmed') return 'Best guess';
		if (item.state === 'chosen') return 'Chosen by a person';
		if (item.state === 'confirmed') return 'Picked by DroppedNeedle';
		return 'Not matched yet';
	}
</script>

<div class="space-y-3">
	<QueryBoundary {query} what="the list" isEmpty={() => items.length === 0}>
		{#snippet loading()}
			<div class="space-y-2">
				{#each Array(6) as _, index (index)}<div class="skeleton h-24 w-full"></div>{/each}
			</div>
		{/snippet}
		{#snippet empty()}
			<Card class="text-center text-muted">{EMPTY[view]}</Card>
		{/snippet}
		{#snippet children(loaded)}
			<p class="text-sm text-muted">
				{count(loaded.pages[0]?.total ?? 0, 'album', 'albums')}
			</p>
			<ul class="space-y-2" bind:this={list}>
				{#each items as item (item.album_id)}
					{@const guess = item.guess}
					{@const deezer = fromDeezer(item)}
					{@const order = guessOrder(item)}
					<li
						data-album={item.album_id}
						class="grid gap-3 rounded-box border border-base-content/10 bg-base-100 p-3 lg:grid-cols-[minmax(0,1fr)_minmax(0,1fr)_auto] lg:items-center"
					>
						<div class="flex min-w-0 items-start gap-3">
							<AlbumImage
								albumId={item.album_id}
								alt=""
								size="sm"
								rounded="md"
								className="h-14 w-14 shrink-0 border border-base-content/10"
							/>
							<div class="min-w-0">
								<p class="text-xs font-semibold tracking-wide text-muted uppercase">Your files</p>
								<a
									data-row-focus
									class="block truncate font-medium hover:underline"
									href={withBasePath(`/album/${encodeURIComponent(item.album_id)}`)}
								>
									{item.title}
								</a>
								<p class="truncate text-xs text-muted">
									{[item.artist_name, count(item.file_count, 'file', 'files')]
										.filter(Boolean)
										.join(' · ')}
								</p>
							</div>
						</div>

						{#if order.length}
							<div class="min-w-0 space-y-3">
								{#each order as source, index (source)}
									<div class="flex min-w-0 items-start gap-3" data-guess={source}>
										{#if source === 'musicbrainz' && guess}
											<AlbumImage
												customUrl={guess.release_mbid
													? coverPath('release', guess.release_mbid, 250)
													: undefined}
												mbid={guess.release_group_mbid}
												alt=""
												size="sm"
												rounded="md"
												className="h-14 w-14 shrink-0 border border-base-content/10"
												retryOnError={false}
											/>
										{:else if deezer}
											<AlbumImage
												customUrl={deezer.cover_url ?? undefined}
												alt=""
												size="sm"
												rounded="md"
												className="h-14 w-14 shrink-0 border border-base-content/10"
												retryOnError={false}
											/>
										{/if}
										<div class="min-w-0">
											<p
												class="flex items-center gap-1.5 text-xs font-semibold tracking-wide uppercase {index ===
												0
													? 'text-warning'
													: 'text-muted'}"
											>
												<CircleHelp class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
												{guessLabel(order, index)}
											</p>
											{#if source === 'musicbrainz' && guess}
												<p class="truncate font-medium">{guess.title}</p>
												<p class="truncate text-xs text-muted">
													{[guess.artist_name, fitLine(guess.matched_files, item.file_count)]
														.filter(Boolean)
														.join(' · ')}
												</p>
												{#if order.length === 1}
													<p class="mt-1 text-sm text-muted">{item.reason.message}</p>
												{/if}
												{#if authStore.isTrusted}
													<div class="mt-2 flex flex-wrap gap-2">
														<Button
															variant={index === 0 ? 'primary' : 'ghost'}
															size="sm"
															disabled={busy}
															aria-label={`Use this: ${item.title} is ${guess.title}`}
															onclick={() => void useThis(item)}
														>
															Use this
														</Button>
													</div>
												{/if}
											{:else if deezer}
												<a
													class="block truncate font-medium hover:underline"
													href={deezer.url}
													target="_blank"
													rel="noopener noreferrer"
												>
													{deezer.title}
												</a>
												<p class="truncate text-xs text-muted">{providerLine(item)}</p>
												{#if authStore.isTrusted}
													<div class="mt-2 flex flex-wrap gap-2">
														<Button
															variant={index === 0 ? 'primary' : 'ghost'}
															size="sm"
															disabled={busy}
															aria-label={`Use this: ${item.title} is ${deezer.title} on Deezer`}
															onclick={() => void decideGuess(item, true)}
														>
															Use this
														</Button>
														<Button
															variant="ghost"
															size="sm"
															disabled={busy}
															aria-label={`Not it: ${item.title} is not ${deezer.title}`}
															onclick={() => void decideGuess(item, false)}
														>
															Not it
														</Button>
													</div>
												{/if}
											{/if}
										</div>
									</div>
								{/each}
								{#if item.looks_wrong_count > 0}
									<p class="flex items-center gap-1 text-xs text-muted">
										<Flag class="h-3 w-3 shrink-0" aria-hidden="true" />
										{item.looks_wrong_count === 1
											? '1 person says it looks wrong'
											: `${item.looks_wrong_count} people say it looks wrong`}
									</p>
								{/if}
							</div>
						{:else}
							<div class="flex min-w-0 items-start gap-3">
								{#if guess}
									<AlbumImage
										customUrl={guess.release_mbid
											? coverPath('release', guess.release_mbid, 250)
											: undefined}
										mbid={guess.release_group_mbid}
										alt=""
										size="sm"
										rounded="md"
										className="h-14 w-14 shrink-0 border border-base-content/10"
										retryOnError={false}
									/>
								{/if}
								<div class="min-w-0">
									<p
										class="flex items-center gap-1.5 text-xs font-semibold tracking-wide uppercase {item.state ===
											'unmatched' && !needsMatching(item)
											? 'text-error'
											: 'text-warning'}"
									>
										{#if item.state === 'unmatched' && !needsMatching(item)}
											<CircleAlert class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
										{:else}
											<CircleHelp class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
										{/if}
										{stateLabel(item)}
									</p>
									{#if guess}
										<p class="truncate font-medium">{guess.title}</p>
										<p class="truncate text-xs text-muted">
											{[guess.artist_name, fitLine(guess.matched_files, item.file_count)]
												.filter(Boolean)
												.join(' · ')}
										</p>
									{/if}
									<p class="mt-1 text-sm text-muted">{item.reason.message}</p>
									{#if item.looks_wrong_count > 0}
										<p class="mt-1 flex items-center gap-1 text-xs text-muted">
											<Flag class="h-3 w-3 shrink-0" aria-hidden="true" />
											{item.looks_wrong_count === 1
												? '1 person says it looks wrong'
												: `${item.looks_wrong_count} people say it looks wrong`}
										</p>
									{/if}
								</div>
							</div>
						{/if}

						<div class="flex flex-wrap gap-2 lg:justify-end">
							{#if authStore.isTrusted && item.state === 'unconfirmed'}
								<Button
									variant="primary"
									size="sm"
									disabled={busy}
									aria-label={`That's right: ${item.title} is ${guess?.title ?? 'this edition'}`}
									onclick={() => void thatsRight(item)}
								>
									That's right
								</Button>
							{/if}
							{#if authStore.isTrusted && view === 'looks_wrong'}
								<Button
									variant="ghost"
									size="sm"
									disabled={busy}
									onclick={() => void looksFine(item)}
								>
									Looks fine
								</Button>
							{/if}
							{#if authStore.isTrusted}
								<Button variant="ghost" size="sm" href={compareHref(item)}>
									{needsMatching(item)
										? MATCH_FILES
										: item.state === 'unmatched' && !suggested(item)
											? 'Pick an edition'
											: 'Compare'}
								</Button>
							{/if}
						</div>
					</li>
				{/each}
			</ul>
			{#if query.hasNextPage}
				<div class="flex items-center justify-between text-sm">
					<span class="text-muted">{items.length} of {total}</span>
					<Button
						size="sm"
						loading={query.isFetchingNextPage}
						onclick={() => void query.fetchNextPage()}
					>
						Load more
					</Button>
				</div>
			{/if}
		{/snippet}
	</QueryBoundary>
</div>
