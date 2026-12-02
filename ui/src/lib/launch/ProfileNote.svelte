<script lang="ts">
  // What a field the run's profiles set says about them: "set by profile …" while it holds no value
  // (it is not sent, so a profile gives it), "overrides profile …" once it holds one. `id` is on the
  // part a control's aria-describedby names: the whole note, or (`idOnText`) only its text, so a
  // trailing button is not read as the control's description. `children` follows the text.
  import type { Snippet } from 'svelte';
  import { profileSourceParts, type ProfileSource } from './profiles';

  interface Props {
    id: string;
    note: 'set' | 'override';
    providedBy: ProfileSource;
    idOnText?: boolean;
    children?: Snippet;
  }
  let { id, note, providedBy, idOnText = false, children }: Props = $props();
</script>

<p class="profile-note" id={idOnText ? undefined : id}>
  <span id={idOnText ? id : undefined}
    >{note === 'set' ? 'set by' : 'overrides'}
    {#each profileSourceParts(providedBy) as part, j (part.lead)}{j > 0 ? ' and ' : ''}{part.lead}
      {#each part.names as p, i (p)}{i > 0 ? ', ' : ''}<code>{p}</code>{/each}{/each}</span
  >{#if children}{' '}{@render children()}{/if}
</p>

<style>
  .profile-note {
    margin: 0.15rem 0 0;
    font-size: 0.8rem;
    color: var(--text-muted);
  }
  .profile-note code {
    font-family: var(--mono);
    font-size: 0.78rem;
  }
</style>
