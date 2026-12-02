<script lang="ts">
  // The Nextflow profiles a run applies (`-profile`): the version's defaults, always applied, shown
  // checked and fixed, and a checkbox for each other profile its biffix.yaml allows. Shown only for
  // a version that declares profiles. A profile may set params, so the fields say which ones do.
  import FormCard from './FormCard.svelte';
  import { launchForm } from './launchForm.svelte';

  let { level = 2 }: { level?: 2 | 3 } = $props();
  const form = launchForm();
  const defaults = $derived(form.schema.profiles?.default ?? []);
</script>

{#if form.profiled}
  <FormCard id="sec-profiles" title="Profiles" {level}>
    <p class="hint">
      Nextflow configuration profiles this {form.wizard ? 'analysis' : 'run'} applies. A profile may set
      fields, replacing the defaults the form shows.
    </p>
    <fieldset>
      <legend class="sr-only">Profiles</legend>
      {#each defaults as name (name)}
        <label class="profile">
          <input type="checkbox" checked disabled />
          <code>{name}</code> <span class="hint inline">always applied</span>
        </label>
      {/each}
      {#each form.choosable as name (name)}
        <label class="profile">
          <input
            type="checkbox"
            checked={form.profiles.includes(name)}
            onchange={(e) => form.setProfile(name, e.currentTarget.checked)}
          />
          <code>{name}</code>
        </label>
      {/each}
    </fieldset>
  </FormCard>
{/if}

<style>
  fieldset {
    border: none;
    margin: 0.5rem 0 0;
    padding: 0;
    display: flex;
    flex-wrap: wrap;
    gap: 0.4rem 1.2rem;
  }
  .profile {
    display: inline-flex;
    align-items: center;
    gap: 0.35rem;
    font-size: 0.85rem;
    cursor: pointer;
  }
  .profile:has(input:disabled) {
    cursor: default;
  }
  .hint {
    margin: 0.25rem 0 0;
  }
  .hint.inline {
    display: inline;
    margin: 0;
  }
  code {
    font-family: var(--mono);
    font-size: 0.8rem;
  }
</style>
