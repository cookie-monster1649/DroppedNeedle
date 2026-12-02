<script lang="ts">
	import { RotateCcw } from 'lucide-svelte';
	import { createRecheckAllHeldMutation } from '$lib/features/downloads/queries/HeldQueries.svelte';
	import type { HeldEntry } from '$lib/features/downloads/queries/types';
	import Button from '$lib/ui/Button.svelte';

	import HeldEntryCard from './HeldEntryCard.svelte';
	import HeldGroup from './HeldGroup.svelte';
	import { groupHeld } from './heldGroups';
	import QueueSectionHead from './QueueSectionHead.svelte';

	interface Props {
		/** Files waiting for a decision, one entry per download or upload. */
		entries: HeldEntry[];
		/** The download an entry can hunt again from, when it grabbed the wrong edition. */
		retryTaskOf?: (entry: HeldEntry) => string | null;
	}

	let { entries, retryTaskOf = () => null }: Props = $props();

	// Fork: an album's held entries show as one group.
	const heldGroups = $derived(groupHeld(entries));
	const recheckAll = createRecheckAllHeldMutation();
	const recheckEntryIds = $derived(
		entries
			.filter((entry) => entry.files.some((file) => file.actions.includes('recheck')))
			.map((entry) => entry.id)
	);
</script>

<section>
	<QueueSectionHead title="To decide" aside="files kept" count={entries.length}>
		{#snippet actions()}
			{#if recheckEntryIds.length > 0}
				<Button
					variant="outline"
					size="sm"
					icon={RotateCcw}
					loading={recheckAll.isPending}
					onclick={() => recheckAll.mutate(recheckEntryIds)}
					title="Ask AcoustID again. Files it now confirms are imported"
				>
					{recheckAll.isPending ? 'Checking...' : 'Re-check all'}
				</Button>
			{/if}
		{/snippet}
	</QueueSectionHead>
	<div class="space-y-3">
		{#each heldGroups as group (group.key)}
			{#if group.entries.length > 1}
				<HeldGroup {group} {retryTaskOf} />
			{:else}
				<HeldEntryCard entry={group.entries[0]} retryTaskId={retryTaskOf(group.entries[0])} />
			{/if}
		{/each}
	</div>
</section>
