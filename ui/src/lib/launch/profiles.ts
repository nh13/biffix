// The Nextflow profiles a launch form offers: which a run may choose, and which params the run's
// profiles set, so a field can say so. Pure, so it is unit-tested apart from rendering.

import type { RunSubmitRequest, SubmittedRun } from '#lib/api/index.js';
import type { FormField, FormSchema } from '#lib/workflows/schema.js';
import { isBlank, NEXTFLOW_OUTDIR } from './fieldValues';

/**
 * A run's effective profiles for the `chosen` ones: the version's defaults, then the chosen in
 * order, repeats dropped (`profiles::effective`).
 */
function effectiveProfiles(schema: FormSchema, chosen: readonly string[]): string[] {
  return [...new Set([...(schema.profiles?.default ?? []), ...chosen])];
}

/**
 * The params `map` (`provides` or `clears`) keys under `profile`: its own entry only, so a name
 * such as `constructor` reads as one with none rather than as an `Object.prototype` member.
 */
function entry(map: Record<string, string[]> | undefined, profile: string): readonly string[] {
  return map && Object.hasOwn(map, profile) ? map[profile] : [];
}

/**
 * The params a run's profiles clear (`clears`) for the `chosen` ones: the run may get them null,
 * even when another sets them again or the field has a default, so a required one needs a value
 * (`FormProfiles::cleared`).
 */
export function clearedBy(schema: FormSchema, chosen: readonly string[]): Set<string> {
  const clears = schema.profiles?.clears;
  return new Set(effectiveProfiles(schema, chosen).flatMap((p) => entry(clears, p)));
}

/**
 * The profiles that set a param: the version's defaults that do (a group: each default's `provides`
 * holds what the defaults set together, so none is named as the one that sets it), then the chosen
 * ones that do, in the order chosen.
 */
export interface ProfileSource {
  defaults: string[];
  chosen: string[];
}

/**
 * Each param the run's profiles set → the profiles that set it (`ProfileSource`). Which one's value
 * the run gets is Nextflow's to decide (its config parser applies them in definition order or
 * `-profile` order), so none is named the winner. Never `outdir`: biffix fills an unset one with
 * the run's own folder, so a profile's never applies. Never a param any of the run's profiles
 * clears (`clears`), even when another sets it again: conservative whatever order Nextflow applies
 * them in, so the form asks for it (`FormProfiles::provided`). (Profiles are Nextflow-only, so a
 * version with them is a Nextflow one.)
 */
export function providedBy(
  schema: FormSchema,
  chosen: readonly string[],
): Map<string, ProfileSource> {
  const provides = schema.profiles?.provides;
  const defaults = new Set(schema.profiles?.default ?? []);
  const cleared = clearedBy(schema, chosen);
  const by = new Map<string, ProfileSource>();
  for (const profile of effectiveProfiles(schema, chosen))
    for (const param of entry(provides, profile)) {
      if (param === NEXTFLOW_OUTDIR || cleared.has(param)) continue;
      const src = by.get(param) ?? { defaults: [], chosen: [] };
      (defaults.has(profile) ? src.defaults : src.chosen).push(profile);
      by.set(param, src);
    }
  return by;
}

/**
 * How a field names the profiles that set it, as phrases each followed by its names: one default
 * reads as a profile like any other (`profile biffix, test`); several are named once as a group
 * (`the default profiles biffix, x` and `profile test`).
 */
export function profileSourceParts(src: ProfileSource): { lead: string; names: string[] }[] {
  const lead = (n: number) => (n === 1 ? 'profile' : 'profiles');
  if (src.defaults.length <= 1) {
    const names = [...src.defaults, ...src.chosen];
    return names.length ? [{ lead: lead(names.length), names }] : [];
  }
  const parts = [{ lead: 'the default profiles', names: src.defaults }];
  if (src.chosen.length) parts.push({ lead: lead(src.chosen.length), names: src.chosen });
  return parts;
}

/** `profileSourceParts` as plain text: `profile biffix, test`. */
export function profileSourceText(src: ProfileSource): string {
  return profileSourceParts(src)
    .map((p) => `${p.lead} ${p.names.join(', ')}`)
    .join(' and ');
}

/**
 * What a field the run's profiles set (`providedBy`, `null` when none do) says about them: `set`
 * while it holds no value (it is not sent, so a profile gives it), `override` once it holds one (it
 * is sent, over the profile's); `null` for a field no profile sets.
 */
export function profileNote(
  value: unknown,
  providedBy: ProfileSource | null,
): 'set' | 'override' | null {
  if (providedBy === null) return null;
  return isBlank(value) ? 'set' : 'override';
}

/**
 * The value a field's control shows: the one entered, else its declared default (text that is only
 * whitespace is not sent, so the default applies). A field a profile sets (`note` `'set'`) shows
 * none instead: the run gets the profile's value, which the form doesn't know. Nor does one a
 * chosen profile clears (`cleared`, `clearedBy`): the run gets it null, not the default.
 */
export function shownValue(
  field: FormField,
  value: unknown,
  note: 'set' | 'override' | null,
  cleared = false,
): unknown {
  if (!isBlank(value)) return value;
  return note === 'set' || cleared ? undefined : field.default;
}

/** Whether two profile lists are the same names in the same order, as a launch sends them. */
export function sameProfiles(a: readonly string[], b: readonly string[]): boolean {
  return a.length === b.length && a.every((n, i) => b[i] === n);
}

/** Whether a version declares Nextflow profiles, so its form offers them. */
export function hasProfiles(schema: FormSchema): boolean {
  const p = schema.profiles;
  return !!p && ((p.default?.length ?? 0) > 0 || (p.allowed?.length ?? 0) > 0);
}

/** The profiles a run may choose beyond the defaults: each allowed one that is not a default. */
export function choosableProfiles(schema: FormSchema): string[] {
  const defaults = new Set(schema.profiles?.default ?? []);
  return (schema.profiles?.allowed ?? []).filter((n) => !defaults.has(n));
}

/**
 * The chosen profiles once `name` is checked (`on`) or unchecked: a newly checked one goes last,
 * an unchecked one is dropped, and the rest keep the order they were chosen in (the order passed
 * to Nextflow). Only a `choosable` name is added.
 */
export function toggleProfile(
  choosable: readonly string[],
  chosen: readonly string[],
  name: string,
  on: boolean,
): string[] {
  const others = chosen.filter((n) => n !== name);
  return on && choosable.includes(name) ? [...others, name] : others;
}

/**
 * Why a launch that sent `request` must not be taken as done, given the server's `answer`: the run
 * was submitted without a profile it requested, as a backend from before per-run profiles does (it
 * ignores `profiles` and answers without `requested_profiles`). `null` when none were sent or the
 * answer echoes exactly what the backend records of them: trimmed, blanks and repeats dropped, in
 * the order sent (`profiles::run_profiles`). As the CLI's `check_requested_echo`, any other echo
 * counts as dropped.
 */
export function droppedProfilesError(
  request: Pick<RunSubmitRequest, 'profiles'>,
  answer: SubmittedRun,
): string | null {
  const sent = [...new Set((request.profiles ?? []).map((n) => n.trim()).filter(Boolean))];
  const echoed = answer.requested_profiles;
  if (sent.length === 0) return null;
  if (echoed && sameProfiles(sent, echoed)) return null;
  return (
    `Run ${answer.run_id} was submitted without the requested profiles ${sent.join(', ')}: the ` +
    "deployment's backend predates per-run profiles. Cancel it and upgrade the backend."
  );
}
