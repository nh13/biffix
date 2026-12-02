import type { Page } from '@playwright/test';
import { onApi, test, expect } from '../fixtures';

// Nextflow profiles on the launch form: the mock's umi-consensus version always applies `biffix`
// and allows `umi_test`, which provides the required `reads`.

const UMI_RUN_TAB = '/workflows/112233445566%3Av2/run';

/** The launch form's field for param `name`. */
const fieldOf = (page: Page, name: string) =>
  page.locator('.field').filter({ has: page.locator(`#field-${name}-label`) });

/** Open the umi-consensus form with `umi_test` chosen. */
async function chooseUmiTest(page: Page) {
  await page.goto(UMI_RUN_TAB);
  await page.getByRole('checkbox', { name: 'umi_test' }).check();
}

test('choosing a profile gives its params, and the launch sends it', async ({ page }) => {
  await page.goto(UMI_RUN_TAB);
  const profiles = page.getByRole('region', { name: 'Profiles' });
  await expect(
    profiles.getByText('A profile may set fields, replacing the defaults the form shows.'),
  ).toBeVisible();
  // The default is applied anyway: shown checked, not a choice.
  const always = profiles.getByRole('checkbox', { name: /biffix/ });
  await expect(always).toBeChecked();
  await expect(always).toBeDisabled();

  // Without the profile, the required reads block the launch.
  const footer = page.locator('footer.launch-bar');
  await expect(footer).not.toContainText('Ready to launch');
  const reads = fieldOf(page, 'reads');
  await expect(reads.locator('.req')).toBeVisible();
  await profiles.getByRole('checkbox', { name: 'umi_test' }).check();
  await expect(reads.getByText('set by profile umi_test')).toBeVisible();
  // Not missing: no required mark while the profile sets it, and the control says who does.
  await expect(reads.locator('.req')).toHaveCount(0);
  await expect(page.getByRole('textbox', { name: /^Reads/ })).toHaveAccessibleDescription(
    'set by profile umi_test',
  );
  await expect(footer).toContainText('Ready to launch');

  const launched = page.waitForResponse(
    (r) => r.url().endsWith('/runs') && r.request().method() === 'POST',
  );
  await page.getByRole('button', { name: 'Launch run →' }).click();
  const response = await launched;
  // Exactly: the reads the profile gives are not sent at all.
  const body = response.request().postDataJSON();
  expect(body.profiles).toEqual(['umi_test']);
  expect(body.params).toEqual({});
  // The mock accepts it (it refuses a profile the version does not allow).
  expect(response.ok()).toBe(true);
  await expect(page).toHaveURL(/\/runs\/[^/]+/);
});

test('a launch an older backend runs without its profiles stays on the form, naming the run', async ({
  page,
}) => {
  // As a backend from before per-run profiles answers: no `requested_profiles` echoed.
  await onApi(page, 'POST', '/runs', async (route) => {
    const response = await route.fetch();
    const { requested_profiles: _, ...older } = await response.json();
    await route.fulfill({ response, json: older });
  });
  await chooseUmiTest(page);
  const launched = page.waitForResponse(
    (r) => r.url().endsWith('/runs') && r.request().method() === 'POST',
  );
  await page.getByRole('button', { name: 'Launch run →' }).click();
  const { run_id } = await (await launched).json();
  await expect(page.getByRole('alert')).toContainText(
    `Run ${run_id} was submitted without the requested profiles umi_test: the deployment's ` +
      'backend predates per-run profiles. Cancel it and upgrade the backend.',
  );
  // Still on the form, the draft kept.
  await expect(page).toHaveURL(/\/workflows\/[^/]+\/run/);
  await expect(page.getByRole('checkbox', { name: 'umi_test' })).toBeChecked();
  const keys = await page.evaluate(() => Object.keys(sessionStorage));
  expect(keys.some((k) => k.startsWith('biffix:launch-draft:'))).toBe(true);
  // The run was created: the form links it, and launches nothing more with profiles (the backend
  // drops them), with these or any others.
  await expect(page.getByRole('link', { name: `Open run ${run_id}` })).toHaveAttribute(
    'href',
    new RegExp(`/runs/${run_id}$`),
  );
  const launch = page.getByRole('button', { name: 'Launch run →' });
  await expect(launch).toBeDisabled();
  await page.getByRole('checkbox', { name: 'umi_test' }).uncheck();
  await expect(launch).toBeEnabled();
  await expect(page.getByRole('link', { name: `Open run ${run_id}` })).toHaveCount(0);
  await page.getByRole('checkbox', { name: 'umi_test' }).check();
  await expect(launch).toBeDisabled();
  await expect(page.getByRole('link', { name: `Open run ${run_id}` })).toBeVisible();
});

test('a required field whose default a chosen profile clears shows no default and asks for a value', async ({
  page,
}) => {
  await onApi(page, 'GET', /\/workflows\/112233445566(%3A|:)v2$/, async (route) => {
    const response = await route.fetch();
    const version = await response.json();
    const fields = version.form_schema.fields;
    const duplex = fields.find((f: { name: string }) => f.name === 'duplex');
    Object.assign(duplex, { required: true, default: true });
    const p = version.form_schema.profiles;
    p.provides.umi_test = p.provides.umi_test.filter((n: string) => n !== 'duplex');
    p.clears = { umi_test: ['duplex'] };
    await route.fulfill({ response, json: version });
  });
  await page.goto(UMI_RUN_TAB);
  const duplex = fieldOf(page, 'duplex');
  await expect(duplex.locator('.switch-text')).toHaveText('On');
  await page.getByRole('checkbox', { name: 'umi_test' }).check();
  // The run would get it null, not the default: none is shown, and it is required.
  await expect(duplex.locator('.switch-text')).toHaveText('Off');
  await expect(page.getByRole('switch', { name: 'Duplex' })).toHaveAccessibleDescription(
    /a chosen profile clears its default/,
  );
  const launch = page.getByRole('button', { name: 'Launch run →' });
  await page.getByRole('textbox', { name: /^Reads/ }).fill('s3://bucket/mine.fq.gz');
  await launch.click();
  await expect(duplex).toContainText('required');
  // One click gives it a value (on), as shown.
  await page.getByRole('switch', { name: 'Duplex' }).click();
  await expect(duplex.locator('.switch-text')).toHaveText('On');
  const launched = page.waitForRequest((r) => r.url().endsWith('/runs') && r.method() === 'POST');
  await launch.click();
  expect((await launched).postDataJSON().params).toMatchObject({ duplex: true });
});

test('a value typed over a profile-provided param is sent, and says so', async ({ page }) => {
  await page.goto(UMI_RUN_TAB);
  await page.getByRole('checkbox', { name: 'umi_test' }).check();
  const reads = page.getByRole('textbox', { name: /^Reads/ });
  await reads.fill('s3://bucket/mine.fq.gz');
  await expect(page.getByText('overrides profile umi_test')).toBeVisible();
  await expect(reads).toHaveAccessibleDescription('overrides profile umi_test');
  const launched = page.waitForRequest((r) => r.url().endsWith('/runs') && r.method() === 'POST');
  await page.getByRole('button', { name: 'Launch run →' }).click();
  expect((await launched).postDataJSON()).toMatchObject({
    profiles: ['umi_test'],
    params: { reads: 's3://bucket/mine.fq.gz' },
  });
});

// A switch, a chip and a preset always hold a value once touched: each offers the profile's back.
for (const [kind, name, label, touch] of [
  ['switch', 'duplex', 'Duplex', (p: Page) => p.getByRole('switch', { name: 'Duplex' }).click()],
  [
    'chip',
    'umi_mode',
    'Umi mode',
    (p: Page) => p.getByRole('radio', { name: 'consensus' }).click(),
  ],
  [
    'preset',
    'min_reads',
    'Min reads',
    (p: Page) => p.getByRole('radio', { name: 'Strict' }).click(),
  ],
] as const) {
  test(`a ${kind} a profile sets can give way to the profile again`, async ({ page }) => {
    await chooseUmiTest(page);
    const field = fieldOf(page, name);
    await expect(field.getByText('set by profile umi_test')).toBeVisible();
    await touch(page);
    await expect(field.getByText('overrides profile umi_test')).toBeVisible();
    await field.getByRole('button', { name: `Use the profile's value for ${label}` }).click();
    await expect(field.getByText('set by profile umi_test')).toBeVisible();
    const launched = page.waitForRequest((r) => r.url().endsWith('/runs') && r.method() === 'POST');
    await page.getByRole('button', { name: 'Launch run →' }).click();
    expect((await launched).postDataJSON().params).toEqual({});
  });
}

test("a field a profile sets shows the profile's value, not its declared default", async ({
  page,
}) => {
  await page.goto(UMI_RUN_TAB);
  const duplex = fieldOf(page, 'duplex');
  // Without the profile, the switch shows the declared default (off).
  await expect(duplex.locator('.switch-text')).toHaveText('Off');
  await page.getByRole('checkbox', { name: 'umi_test' }).check();
  await expect(duplex.locator('.switch-text')).toHaveText("The profile's value");
  await expect(page.getByRole('switch', { name: 'Duplex' })).toHaveAttribute(
    'aria-checked',
    'false',
  );
  // No preset reads as chosen.
  const minReads = fieldOf(page, 'min_reads');
  await expect(minReads.getByRole('radio', { checked: true })).toHaveCount(0);
});

test('the selected chip of a choice a profile sets toggles off', async ({ page }) => {
  await chooseUmiTest(page);
  const chip = page.getByRole('radio', { name: 'simplex' });
  await chip.click();
  await expect(chip).toHaveAttribute('aria-checked', 'true');
  await chip.click();
  await expect(chip).toHaveAttribute('aria-checked', 'false');
});

const SHEET_RUN_TAB = '/workflows/ffaa00112233%3Av1/run';

/** Open the sheet-profiles version (`demo` provides its required samplesheet), `demo` chosen. */
async function chooseDemo(page: Page) {
  await page.goto(SHEET_RUN_TAB);
  await page.getByRole('checkbox', { name: 'demo' }).check();
}

/** Add one row to the samplesheet builder. */
async function addRow(page: Page) {
  await page.getByRole('button', { name: 'Add samples ▾' }).click();
  await page.getByRole('menuitem', { name: 'Add an empty row' }).click();
  await page.getByRole('textbox', { name: 'Row 1 sample' }).fill('S1');
  await page.getByRole('textbox', { name: 'Row 1 fastq_1' }).fill('s3://bucket/s1.fastq.gz');
}

/** Launch, and the body of the `POST /runs` sent. */
async function launchBody(page: Page) {
  const launched = page.waitForRequest((r) => r.url().endsWith('/runs') && r.method() === 'POST');
  await page.getByRole('button', { name: 'Launch run →' }).click();
  return (await launched).postDataJSON();
}

test('a samplesheet a profile sets is left to it while it has no rows', async ({ page }) => {
  await page.goto(SHEET_RUN_TAB);
  const sheet = page.locator('.sheet-field');
  await expect(sheet.locator('.req')).toBeVisible();
  await page.getByRole('checkbox', { name: 'demo' }).check();
  await expect(sheet.getByText('set by profile demo')).toBeVisible();
  await expect(sheet.getByText('add rows to use your own samples instead')).toBeVisible();
  await expect(sheet.locator('.req')).toHaveCount(0);

  await addRow(page);
  await expect(sheet.getByText('overrides profile demo')).toBeVisible();
  await expect(sheet.getByText("remove the rows to use the profile's")).toBeVisible();
  // Its rows removed, the profile gives the sheet again, and no table is sent.
  await page.getByRole('button', { name: 'Remove row 1' }).click();
  await expect(sheet.getByText('set by profile demo')).toBeVisible();
  await expect(sheet.locator('.req')).toHaveCount(0);
  const body = await launchBody(page);
  expect(body.profiles).toEqual(['demo']);
  expect(body.params).toEqual({});
  expect(body).not.toHaveProperty('tables');
});

test("rows added over a profile's samplesheet are sent as its table", async ({ page }) => {
  await chooseDemo(page);
  await addRow(page);
  const body = await launchBody(page);
  expect(body.profiles).toEqual(['demo']);
  expect(body.params).toEqual({});
  expect(body.tables).toEqual({ input: [{ sample: 'S1', fastq_1: 's3://bucket/s1.fastq.gz' }] });
});

test.describe('in the Lab view', () => {
  test.use({ view: 'lab' });

  test('the wizard offers the profiles with the samples, and the Review names them', async ({
    page,
  }) => {
    await page.goto(UMI_RUN_TAB);
    // On the samples step, since a profile may provide them: here it gives the required reads.
    await page.getByRole('checkbox', { name: 'umi_test' }).check();
    await expect(page.getByText('set by profile umi_test')).toBeVisible();
    await page.getByRole('button', { name: /^Next: Reference & options/ }).click();
    await page.getByRole('button', { name: /^Next: Review & launch/ }).click();
    const review = page.getByRole('region', { name: 'Profiles' });
    await expect(review.getByText('umi_test', { exact: true })).toBeVisible();
    await expect(review.getByText('Always applied: biffix')).toBeVisible();
    // The reads the profile gives read as set by it, not as missing.
    const samples = page.getByRole('region', { name: 'Samples' });
    await expect(samples).toContainText('set by profile umi_test');
    await expect(samples).not.toContainText('not set');
  });
});
