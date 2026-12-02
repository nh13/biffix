// A run the backend accepted without the Nextflow profiles it was sent (`droppedProfilesError`), as
// one from before per-run profiles does. It ignores them on every launch, so once one is dropped no
// launch that sends profiles goes ahead, from the launch form or any *Try again*: it would only
// start another run without them. Shared by the whole page; a reload forgets it.

export interface DroppedProfilesRun {
  /** The run the backend accepted. */
  runId: string;
  /** Why it is not the run asked for (`droppedProfilesError`). */
  message: string;
}

let dropped = $state<DroppedProfilesRun | null>(null);

/** The run whose profiles the backend dropped, if a launch here found one. */
export function droppedProfilesRun(): DroppedProfilesRun | null {
  return dropped;
}

/** Record that the backend accepted `run` without the profiles it was sent. */
export function recordDroppedProfiles(run: DroppedProfilesRun): void {
  dropped = run;
}

/** Forget it (tests). */
export function resetDroppedProfiles(): void {
  dropped = null;
}
