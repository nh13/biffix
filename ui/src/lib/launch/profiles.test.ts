import { describe, expect, it } from 'vitest';
import type { FormField, FormSchema } from '#lib/workflows/schema.js';
import {
  clearedBy,
  droppedProfilesError,
  profileNote,
  profileSourceText,
  providedBy,
  sameProfiles,
  shownValue,
  toggleProfile,
} from './profiles';

const field = (name: string, extra: Partial<FormField> = {}): FormField => ({
  name,
  widget: 'text',
  required: false,
  is_output: false,
  is_secret: false,
  is_path_input: false,
  ...extra,
});

describe('Nextflow profiles', () => {
  const schema: FormSchema = { warnings: [], fields: [field('mode')] };
  const profiled: FormSchema = {
    warnings: [],
    fields: [
      field('input', { widget: 's3_file', required: true, is_path_input: true }),
      field('genome', { required: true }),
      field('mode'),
    ],
    profiles: {
      default: ['biffix'],
      allowed: ['test', 'fast'],
      provides: { biffix: ['mode'], test: ['input', 'genome'], fast: ['genome'] },
    },
  };
  const src = (defaults: string[], chosen: string[]) => ({ defaults, chosen });

  it('providedBy names every effective profile that provides a param, defaults first', () => {
    expect(providedBy(profiled, [])).toEqual(new Map([['mode', src(['biffix'], [])]]));
    expect(providedBy(profiled, ['test', 'fast'])).toEqual(
      new Map([
        ['mode', src(['biffix'], [])],
        ['input', src([], ['test'])],
        ['genome', src([], ['test', 'fast'])],
      ]),
    );
    // In the order chosen.
    expect(providedBy(profiled, ['fast', 'test']).get('genome')).toEqual(src([], ['fast', 'test']));
    // A version without profiles provides nothing; a name without `provides` adds nothing.
    expect(providedBy(schema, ['test'])).toEqual(new Map());
    expect(providedBy({ ...profiled, profiles: { default: ['x'] } }, [])).toEqual(new Map());
  });

  it('providedBy drops a param any chosen profile clears, in any order', () => {
    const clearing: FormSchema = {
      ...profiled,
      profiles: {
        default: ['biffix'],
        allowed: ['clear', 'again'],
        provides: { biffix: ['genome', 'mode'], again: ['genome'] },
        clears: { clear: ['genome'] },
      },
    };
    expect([...providedBy(clearing, []).keys()]).toEqual(['genome', 'mode']);
    expect([...providedBy(clearing, ['again']).keys()]).toEqual(['genome', 'mode']);
    // Conservative: a later (or earlier) profile that sets it again does not bring it back.
    for (const chosen of [['clear'], ['clear', 'again'], ['again', 'clear']])
      expect(providedBy(clearing, chosen)).toEqual(new Map([['mode', src(['biffix'], [])]]));
  });

  it('clearedBy names what any effective profile clears, whoever sets it again', () => {
    const clearing: FormSchema = {
      ...profiled,
      profiles: {
        default: ['biffix'],
        allowed: ['clear', 'again'],
        provides: { again: ['genome'] },
        clears: { clear: ['genome', 'mode'] },
      },
    };
    expect(clearedBy(clearing, [])).toEqual(new Set());
    expect(clearedBy(clearing, ['again'])).toEqual(new Set());
    expect(clearedBy(clearing, ['again', 'clear'])).toEqual(new Set(['genome', 'mode']));
    expect(clearedBy(schema, ['clear'])).toEqual(new Set());
  });

  it('an allowed name that is an Object.prototype member reads as one with no entries', () => {
    const inherited: FormSchema = {
      ...profiled,
      profiles: {
        default: ['biffix'],
        allowed: ['constructor', 'toString'],
        provides: { biffix: ['mode'] },
        clears: {},
      },
    };
    const chosen = ['constructor', 'toString'];
    expect(providedBy(inherited, chosen)).toEqual(new Map([['mode', src(['biffix'], [])]]));
    expect(clearedBy(inherited, chosen)).toEqual(new Set());
  });

  it('names several defaults once, as a group', () => {
    // Each default's `provides` holds what the defaults set together.
    const twoDefaults: FormSchema = {
      ...profiled,
      profiles: {
        default: ['biffix', 'x'],
        allowed: ['test'],
        provides: { biffix: ['mode'], x: ['mode'], test: ['mode', 'input'] },
      },
    };
    const by = providedBy(twoDefaults, ['test']);
    expect(by.get('mode')).toEqual(src(['biffix', 'x'], ['test']));
    expect(profileSourceText(by.get('mode')!)).toBe(
      'the default profiles biffix, x and profile test',
    );
    expect(profileSourceText(by.get('input')!)).toBe('profile test');
    // One default reads as a profile like any other.
    expect(profileSourceText(src(['biffix'], ['test', 'fast']))).toBe(
      'profiles biffix, test, fast',
    );
    expect(profileSourceText(src(['biffix'], []))).toBe('profile biffix');
  });

  it('droppedProfilesError names a run whose answer does not echo exactly what was sent', () => {
    const sent = { profiles: ['test', 'fast'] };
    const answer = (requested_profiles?: string[] | null) => ({
      run_id: 'run-x',
      state: 'submitted',
      ...(requested_profiles === undefined ? {} : { requested_profiles }),
    });
    const want =
      "Run run-x was submitted without the requested profiles test, fast: the deployment's " +
      'backend predates per-run profiles. Cancel it and upgrade the backend.';
    // None sent: nothing to check, whatever the answer.
    expect(droppedProfilesError({}, answer())).toBeNull();
    expect(droppedProfilesError({ profiles: [] }, answer())).toBeNull();
    expect(droppedProfilesError({ profiles: [' '] }, answer())).toBeNull();
    // Echoed as the backend records it (trimmed, blanks and repeats dropped, in order): applied.
    expect(droppedProfilesError(sent, answer(['test', 'fast']))).toBeNull();
    expect(
      droppedProfilesError({ profiles: [' test', '', 'fast', 'test '] }, answer(['test', 'fast'])),
    ).toBeNull();
    // Absent (an older backend), null, missing one, reordered or with extras: not what was sent,
    // as the CLI's `check_requested_echo` holds it.
    for (const echoed of [undefined, null, [], ['test'], ['fast', 'test'], ['test', 'fast', 'x']])
      expect(droppedProfilesError(sent, answer(echoed))).toBe(want);
  });

  it('toggleProfile appends a checked name and keeps the order chosen', () => {
    const choosable = ['test', 'fast', 'gpu'];
    expect(toggleProfile(choosable, [], 'fast', true)).toEqual(['fast']);
    expect(toggleProfile(choosable, ['fast'], 'test', true)).toEqual(['fast', 'test']);
    expect(toggleProfile(choosable, ['fast', 'test'], 'fast', false)).toEqual(['test']);
    expect(toggleProfile(choosable, ['test'], 'fast', true)).toEqual(['test', 'fast']);
    // Checking one already chosen moves nothing but it (it goes last); a name not offered is
    // never added.
    expect(toggleProfile(choosable, ['fast', 'test'], 'fast', true)).toEqual(['test', 'fast']);
    expect(toggleProfile(choosable, ['fast', 'test'], 'nope', true)).toEqual(['fast', 'test']);
  });

  it('profileNote: set by a profile while unset, overriding it once given', () => {
    expect(profileNote(undefined, src([], ['a', 'b']))).toBe('set');
    expect(profileNote('  ', src(['a'], []))).toBe('set');
    expect(profileNote(false, src([], ['a']))).toBe('override');
    expect(profileNote('x', src([], ['a']))).toBe('override');
    expect(profileNote('x', null)).toBeNull();
  });

  it("shownValue: a field a profile sets shows no declared default, since the run gets the profile's", () => {
    const duplex = field('duplex', { widget: 'enum', default: false });
    expect(shownValue(duplex, undefined, null)).toBe(false);
    expect(shownValue(duplex, '  ', null)).toBe(false);
    expect(shownValue(duplex, undefined, 'set')).toBeUndefined();
    expect(shownValue(duplex, '  ', 'set')).toBeUndefined();
    // A value the user gave is shown, overriding the profile's or not.
    expect(shownValue(duplex, true, 'override')).toBe(true);
    expect(shownValue(duplex, true, null)).toBe(true);
  });

  it('shownValue: a field a chosen profile clears shows no declared default, since the run gets null', () => {
    const genome = field('genome', { required: true, default: 'GRCh38' });
    expect(shownValue(genome, undefined, null, true)).toBeUndefined();
    expect(shownValue(genome, ' ', null, true)).toBeUndefined();
    expect(shownValue(genome, 'hg19', null, true)).toBe('hg19');
    expect(shownValue(genome, undefined, null, false)).toBe('GRCh38');
  });

  it('sameProfiles: the same names in the same order, as the launch would send them', () => {
    expect(sameProfiles(['a', 'b'], ['a', 'b'])).toBe(true);
    expect(sameProfiles(['a', 'b'], ['b', 'a'])).toBe(false);
    expect(sameProfiles(['a'], ['a', 'b'])).toBe(false);
    expect(sameProfiles([], [])).toBe(true);
  });
});
