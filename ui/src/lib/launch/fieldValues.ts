// Small facts about the launch form's values that the form and its profile helpers share.

/** The Nextflow param biffix defaults into the run's own results folder when it is left unset. */
export const NEXTFLOW_OUTDIR = 'outdir';

/** Whether a form value is unset: absent, null, or text that is only whitespace. */
export function isBlank(v: unknown): boolean {
  return v === undefined || v === null || (typeof v === 'string' && v.trim() === '');
}
