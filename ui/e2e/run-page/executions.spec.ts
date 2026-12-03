import type { Page } from '@playwright/test';
import type { Task, TaskAttempt } from '../../src/lib/api/runs';
import { test, expect, API, CORS, onApi, useView } from '../fixtures';

// A run whose first alignment's spot host was reclaimed after 11 min (mock fixtures/lab.mjs):
// AWS Batch ran that one attempt again, so the attempt has two runs on a host.

const RUN = '/runs/run_01HGWDdone';
const KEY = 'STAR_ALIGN (Normal_1) #2';
const pane = (page: Page) => page.getByRole('complementary', { name: `Job ${KEY}` });

test.beforeEach(async ({ page }) => {
  await useView(page, 'expert');
});

test("the run's header and cost say what was lost with a host", async ({ page }) => {
  await page.goto(RUN);
  await expect(page.getByText('1 execution lost (1 spot reclaim), 11 min lost')).toBeVisible();
  await page.goto(`${RUN}/cost`);
  const cost = page.locator('section.cost');
  await expect(cost.getByText('Lost with a host')).toBeVisible();
  await expect(cost).toContainText('$0.06');
});

test("a job's pane lists the attempt's runs and reads one run's own log", async ({ page }) => {
  const reads: unknown[] = [];
  page.on('request', (r) => {
    if (r.url().startsWith(`${API}/runs/`) && r.url().endsWith('/task-logs/query'))
      reads.push(r.postDataJSON());
  });
  await page.goto(`${RUN}/jobs#job=${encodeURIComponent(KEY)}`);
  const job = pane(page);
  await expect(job).toContainText(
    '2 runs, 1 lost with its host · 11 min lost, 2 min waiting for a host',
  );
  const runs = job.getByRole('group', { name: 'Runs on a host' });
  await expect(runs.getByRole('button')).toHaveCount(2);
  await expect(runs.getByRole('button', { name: /^run 1 · spot reclaim/ })).toBeVisible();
  // The attempt's own log (its last run's) is shown first.
  await expect(runs.getByRole('button', { pressed: true })).toContainText('run 2');
  await runs.getByRole('button', { name: /^run 1 / }).click();
  await expect(runs.getByRole('button', { pressed: true })).toContainText('run 1');
  await expect
    .poll(() => reads.some((b) => (b as { execution?: string }).execution?.endsWith('/0a1b2c3d')))
    .toBe(true);
});

test('the attempts picker refreshes a late spot warning without a task-row change', async ({
  page,
}) => {
  await page.clock.install();
  let warned = false;
  let reads = 0;
  await onApi(page, 'POST', `${RUN}/attempts/query`, async (route) => {
    const response = await route.fetch();
    const body = (await response.json()) as { attempts: TaskAttempt[] };
    const lost = body.attempts[0].executions![0];
    if (!warned) {
      lost.interruption = 'host_lost';
      lost.termination_category = 'host_lost';
      lost.spot_warned_at = null;
    }
    reads++;
    await route.fulfill({ response, json: body });
  });
  await page.goto(`${RUN}/jobs#job=${encodeURIComponent(KEY)}`);
  const job = pane(page);
  const runs = job.getByRole('group', { name: 'Runs on a host' });
  await expect(runs.getByRole('button', { name: /^run 1 · host lost/ })).toBeVisible();
  await expect(runs.getByRole('button', { pressed: true })).toContainText('run 2');
  const facts = await job.locator('header').innerText();
  await expect(job.locator('.badge')).toHaveText('succeeded');
  const loaded = reads;

  // The completed task and its counts stay fixed: only the attempts response gains EC2's warning.
  warned = true;
  await page.clock.runFor(5_000);
  await expect(runs.getByRole('button', { name: /^run 1 · spot reclaim/ })).toBeVisible();
  expect(reads).toBeGreaterThan(loaded);
  await expect(runs.getByRole('button')).toHaveCount(2);
  await expect(runs.getByRole('button', { pressed: true })).toContainText('run 2');
  expect(await job.locator('header').innerText()).toBe(facts);
});

for (const selection of ['attempt and execution', 'execution only'] as const) {
  test(`client-side run navigation clears the old ${selection} selection and log`, async ({
    page,
  }) => {
    const other = '/runs/run_execution_navigation';
    const paths = new RegExp(`^(${RUN}|${other})(/.*)?$`);
    const logReads: { run: string; job?: string; execution?: string }[] = [];
    await onApi(page, 'GET', paths, async (route) => {
      const url = new URL(route.request().url());
      if (url.pathname !== RUN && url.pathname !== other) return route.fallback();
      const response = await route.fetch({ url: `${API}${RUN}${url.search}` });
      await route.fulfill({
        response,
        json: { ...(await response.json()), run_id: url.pathname.split('/')[2] },
      });
    });
    await onApi(page, 'POST', paths, async (route) => {
      const path = new URL(route.request().url()).pathname;
      const run = path.startsWith(`${other}/`) ? other : RUN;
      const suffix = path.slice(run.length);
      if (suffix === '/task-logs/query') {
        const body = route.request().postDataJSON();
        logReads.push({ run, ...body });
        const valid =
          (!body.job || body.job.startsWith(`${run}-job-`)) &&
          (!body.execution || body.execution.startsWith(`${run}-execution-`));
        return route.fulfill({
          status: valid ? 200 : 404,
          headers: CORS,
          json: valid
            ? {
                log_stream: `${run}/log`,
                events: [{ ts_ms: 1_700_000_000_000, message: `${run}: selected log` }],
                ended: true,
                next_forward_token: null,
                next_backward_token: null,
              }
            : { error: 'Selection belongs to another run' },
        });
      }
      if (suffix !== '/tasks/query' && suffix !== '/attempts/query') return route.fallback();
      const response = await route.fetch({ url: `${API}${RUN}${suffix}` });
      const body = await response.json();
      if (suffix === '/tasks/query') {
        body.tasks = body.tasks.map((task: Task) =>
          task.task_key === KEY ? { ...task, attempts: 2, batch_job_id: `${run}-job-2` } : task,
        );
      } else {
        const display = body.attempts[0] as TaskAttempt;
        body.attempts = [1, 2].map((attempt) => ({
          ...display,
          attempt,
          batch_job_id: `${run}-job-${attempt}`,
          display: attempt === 2,
          state: attempt === 2 ? 'succeeded' : 'failed',
          exit_code: attempt === 2 ? 0 : 1,
          executions: display.executions!.map((execution) => ({
            ...execution,
            execution_id: `${run}-execution-${attempt}-${execution.ordinal}`,
            ...(execution.final_execution ? { exit_code: attempt === 2 ? 0 : 1 } : {}),
          })),
        }));
      }
      await route.fulfill({ response, json: body });
    });

    await page.goto(`${RUN}/jobs#job=${encodeURIComponent(KEY)}`);
    const job = pane(page);
    const attempts = job.getByRole('group', { name: 'Attempts' });
    const runs = job.getByRole('group', { name: 'Runs on a host' });
    await expect(attempts.getByRole('button')).toHaveCount(2);
    if (selection === 'attempt and execution') {
      await attempts.getByRole('button').first().click();
      await expect(attempts.getByRole('button', { pressed: true })).toContainText('attempt 1');
    }
    await runs.getByRole('button', { name: /^run 1 / }).click();
    await expect(runs.getByRole('button', { pressed: true })).toContainText('run 1');
    await expect
      .poll(() => logReads.at(-1)?.execution)
      .toBe(`${RUN}-execution-${selection === 'attempt and execution' ? 1 : 2}-1`);
    await expect(job.getByText(`${RUN}: selected log`)).toBeVisible();

    // A normal same-origin link exercises SvelteKit's client router, not a fresh document.
    const target = `${other}/jobs#job=${encodeURIComponent(KEY)}`;
    await page.evaluate((href) => {
      const link = document.createElement('a');
      link.href = href;
      link.textContent = 'Open other execution test run';
      document.body.append(link);
    }, target);
    await page.getByRole('link', { name: 'Open other execution test run' }).click();
    await expect(page).toHaveURL(target);
    await expect(page.getByRole('link', { name: 'Open other execution test run' })).toBeAttached();
    await expect(job.getByText(`${other}: selected log`)).toBeVisible();
    await expect(job.getByText(`${RUN}: selected log`)).toHaveCount(0);
    await expect(attempts.getByRole('button', { pressed: true })).toContainText('attempt 2');
    await expect(runs.getByRole('button', { pressed: true })).toContainText('run 2');
    const destinationReads = logReads.filter((read) => read.run === other);
    expect(destinationReads.length).toBeGreaterThan(0);
    expect(destinationReads.every((read) => read.job === `${other}-job-2` && !read.execution)).toBe(
      true,
    );
  });
}

test("a job's pane says why its attempts did not load, and a retry loads them", async ({
  page,
}) => {
  let failed = 0;
  await page.route(`${API}/runs/*/attempts/query`, async (route) => {
    if (failed++ === 0) return route.fulfill({ status: 503, json: { error: 'unavailable' } });
    return route.fallback();
  });
  await page.goto(`${RUN}/jobs#job=${encodeURIComponent(KEY)}`);
  const job = pane(page);
  await expect(job.getByText(/Couldn't load attempts/)).toBeVisible();
  await job.getByRole('button', { name: 'Retry' }).click();
  await expect(job.getByRole('group', { name: 'Runs on a host' }).getByRole('button')).toHaveCount(
    2,
  );
  await expect(job.getByText(/Couldn't load attempts/)).toHaveCount(0);
});
