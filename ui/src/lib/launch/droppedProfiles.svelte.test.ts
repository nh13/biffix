import { afterEach, describe, expect, it } from 'vitest';
import {
  droppedProfilesRun,
  recordDroppedProfiles,
  resetDroppedProfiles,
} from './droppedProfiles.svelte';

describe('a run the backend accepted without its profiles', () => {
  afterEach(resetDroppedProfiles);
  it('is remembered, the latest one', () => {
    expect(droppedProfilesRun()).toBeNull();
    recordDroppedProfiles({ runId: 'run_a', message: 'dropped a' });
    recordDroppedProfiles({ runId: 'run_b', message: 'dropped b' });
    expect(droppedProfilesRun()).toEqual({ runId: 'run_b', message: 'dropped b' });
  });
});
