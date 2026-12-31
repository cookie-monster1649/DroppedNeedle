import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { apiError, fakeApi } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';
import type { UnmatchedFile } from './albumEdition';

const h = vi.hoisted(() => ({ matchMut: vi.fn() }));

vi.mock('$lib/features/library/queries/EditionQueries.svelte', () => ({
	getEditionPlanQuery: () => ({
		data: {
			identity_revision: 4,
			edition: { disc_count: 1 },
			tracks: [
				{
					disc_number: 1,
					position: 1,
					title: 'Opening',
					length_ms: 60000,
					local_track_id: 'held',
					release_track_mbid: 'rt-1'
				},
				{
					disc_number: 1,
					position: 2,
					title: 'Arrival in Ashford',
					length_ms: 137000,
					local_track_id: null,
					release_track_mbid: 'rt-2'
				},
				{
					disc_number: 1,
					position: 3,
					title: 'Leaving',
					length_ms: 90000,
					local_track_id: null,
					release_track_mbid: 'rt-3'
				}
			]
		}
	}),
	createMatchEditionFileMutation: () => ({ mutateAsync: h.matchMut, isPending: false })
}));

import UnmatchedFilesSection from './UnmatchedFilesSection.svelte';

function orphan(overrides: Partial<UnmatchedFile> = {}): UnmatchedFile {
	return {
		id: 'f-wrong',
		rowRevision: 6,
		title: 'Arrival in Ashford',
		artistName: 'Dan Romer',
		format: 'flac',
		lengthMs: 137240,
		label: 'Another version of track 2',
		note: null,
		...overrides
	};
}

beforeEach(() => {
	signInAs('admin');
	h.matchMut.mockReset();
});

describe('UnmatchedFilesSection', () => {
	it('matches a file to the open edition track with its title', async () => {
		h.matchMut.mockResolvedValue({ identity_revision: 5 });
		fakeApi({});
		await renderWithQuery(UnmatchedFilesSection, {
			files: [orphan()],
			albumMbid: 'rg-1',
			albumId: 'local-1',
			canRemove: true
		});
		await page.getByRole('button', { name: /Match to track/ }).click();
		const select = page.getByRole('combobox', { name: /Edition track/ });
		await expect.element(select).toHaveValue('rt-2');
		await page.getByRole('button', { name: /^Match$/ }).click();
		expect(h.matchMut).toHaveBeenCalledWith({
			localId: 'local-1',
			trackId: 'f-wrong',
			releaseTrackMbid: 'rt-2',
			identityRevision: 4
		});
	});

	it('removes a file only after a second, confirming click, and backing out keeps it', async () => {
		const api = fakeApi({
			'DELETE /api/v3/library/tracks/{id}': ({ params }) => ({
				id: params.id,
				removed_track_ids: [params.id]
			})
		});
		await renderWithQuery(UnmatchedFilesSection, {
			files: [orphan()],
			albumMbid: 'rg-1',
			albumId: 'local-1',
			canRemove: true
		});

		await page.getByRole('button', { name: /^Remove$/ }).click();
		await page.getByRole('button', { name: /Keep this file/ }).click();
		await expect.element(page.getByRole('button', { name: /^Remove$/ })).toBeVisible();
		expect(api.calls('DELETE /api/v3/library/tracks/{id}')).toHaveLength(0);

		await page.getByRole('button', { name: /^Remove$/ }).click();
		await expect.element(page.getByRole('button', { name: /Remove file/ })).toBeVisible();
		expect(api.calls('DELETE /api/v3/library/tracks/{id}')).toHaveLength(0);

		await page.getByRole('button', { name: /Remove file/ }).click();
		await expect.poll(() => api.calls('DELETE /api/v3/library/tracks/{id}').length).toBe(1);
		const [call] = api.calls('DELETE /api/v3/library/tracks/{id}');
		expect(call?.params).toEqual({ id: 'f-wrong' });
		expect(call?.query.get('expected_revision')).toBe('6');
	});

	it('asks an admin before removing a file someone else has too', async () => {
		const api = fakeApi({
			'DELETE /api/v3/library/tracks/{id}': ({ params, query }) =>
				query.get('for_everyone') === 'true'
					? { id: params.id, removed_track_ids: [params.id] }
					: apiError(409, 'OTHERS_HAVE_IT', 'Someone else has this music.')
		});
		await renderWithQuery(UnmatchedFilesSection, {
			files: [orphan()],
			albumMbid: 'rg-1',
			albumId: 'local-1',
			canRemove: true
		});
		await page.getByRole('button', { name: /^Remove$/ }).click();
		await page.getByRole('button', { name: /Remove file/ }).click();

		await expect.element(page.getByRole('heading', { name: 'Remove for everyone?' })).toBeVisible();
		await expect.element(page.getByText(/takes them out of everyone's library/i)).toBeVisible();
		await page.getByRole('button', { name: 'Remove for everyone' }).click();
		await expect
			.poll(() =>
				api
					.calls('DELETE /api/v3/library/tracks/{id}')
					.map((call) => call.query.get('for_everyone'))
			)
			.toEqual(['false', 'true']);
	});

	it('offers no removal for a file the status does not list', async () => {
		fakeApi({});
		await renderWithQuery(UnmatchedFilesSection, {
			files: [orphan({ rowRevision: null })],
			albumMbid: 'rg-1',
			albumId: 'local-1',
			canRemove: true
		});
		await expect.element(page.getByText(/Arrival in Ashford/)).toBeVisible();
		expect(page.getByRole('button', { name: /^Remove$/ }).elements()).toHaveLength(0);
	});
});
