# User guide

This guide is for two kinds of people: **workflow authors**, who package a Snakemake or Nextflow
workflow for biffix and register it, and **lab users**, who launch runs and read the results. The
first half covers authoring, the second launching and monitoring. The web UI also has a **Learn**
panel on each page with short, page-specific help.

The UI has two views of the same data, switched at the top of the page. The **Lab** view speaks
the bench's language (pipelines, analyses, results) and shows what a lab user needs: a pipeline
catalog, a step-by-step launch, per-sample progress and results. The **Expert** view adds the
engine-level detail: every Batch job and its log, the task graph, the coordinator's log, cost,
parameters, workflow versions and images. This guide uses the Expert words (workflow, run) except
where it describes a Lab page.

## Concepts

- **Workflow version.** A frozen, immutable snapshot of a workflow: its source at an exact git
  commit (or a staged source tarball), its engine and exact engine release, its container images
  pinned by digest, and the launch form derived from its parameter schema. Every run records the
  version it ran, so running the same version again runs the same analysis.
- **Project.** An isolation boundary set by whoever deploys biffix: its own S3 bucket, encryption
  key and AWS roles. A workflow version is registered into a project, and its runs read and write
  that project's data.
- **Run.** One execution of a version with a set of parameters. It is one coordinator AWS Batch
  job that runs the engine, which submits the tasks as their own Batch jobs.
- **Released and developer versions.** A newly registered version is a *developer* version. A
  Developer or Admin *releases* it, and the Lab view offers and launches each pipeline's newest
  released version.
- **Roles.** Viewer (read), Operator (launch runs, manage experiments), Developer (register and
  release workflows), Admin (reference bundles, site settings). Your deployment's administrator
  assigns them.

## Installing the CLI and signing in

The `biffix` CLI is on crates.io; install it with Rust:

```sh
cargo install --locked biffix
```

Install the release your deployment runs (`--version <x.y.z>`), or build it from that release's
checkout with `cargo install --locked --path crates/biffix-cli`.

Sign in once per deployment. The URL is your deployment's address followed by `/api`:

```sh
biffix login --url https://biffix.example.org/api
biffix whoami
```

`login` opens a browser for the deployment's sign-in page (use `--no-browser` on a machine
without one, and paste the redirect URL back). Credentials are cached per **profile** in
`~/.config/biffix/`, on macOS too (`$XDG_CONFIG_HOME/biffix/` when that is set;
`BIFFIX_CONFIG_DIR` overrides both). To use several deployments, name a profile
with `--profile <name>` or `BIFFIX_PROFILE`; the first profile you log in to becomes the default.

Every command takes `--output human|json` (by default, human on a terminal and JSON when piped).
Human output and diagnostics strip terminal control characters, keeping line breaks and tabs.
JSON escapes control characters without changing the decoded keys or values.
`biffix engines` lists the engine releases the deployment supports.

## Authoring a workflow

### What biffix needs from a workflow

A workflow is a git repository with a Snakemake or Nextflow entry point. biffix needs:

- **An engine release.** Set `engine_version` in `biffix.yaml` to one exact release in the range
  `biffix engines` prints. Snakemake runs any 9.x release; Nextflow runs only the releases biffix
  pins (25.10.4, 26.04.9 and 26.10.5 today), which `biffix engines` lists. A pipeline that uses
  Nextflow 26 language features (record types, typed processes and workflows) or declares
  `manifest.nextflowVersion = '>=26.04.0'` pins a 26 release.
- **Container images for the tasks.** Either a default image for every task, or each rule and
  process naming its own: Nextflow's `container` directive, or Snakemake's
  `aws_batch_container_image` resource (the AWS Batch executor does not read Snakemake's
  `container:` directive). Images must be declared in `biffix.yaml`; see below.
- **A parameter schema** for the launch form: an nf-schema `nextflow_schema.json` for Nextflow
  (found by default), or a JSON Schema for the Snakemake config, named by `schema:` in
  `biffix.yaml`. Without one the version registers with no form.

Tasks run on AWS Batch with S3 as storage. Write workflows so their inputs and outputs are paths
the engine resolves against its default storage; biffix sets that to the run's output prefix in
the project bucket.

Each task runs on an AWS Batch job definition biffix registers for its image, not one the
workflow chooses. Its container is not privileged and sees nothing of the host but what the engine
needs, so a few engine settings that would change the job definition are refused rather than
silently dropped:

- Snakemake: a rule's `aws_batch_job_definition` or `aws_batch_privileged` resource fails that
  job. `/dev/shm` is 256 GiB for every task (what a task writes there counts against its own
  memory), so a rule's `shared_memory_size_mb` resource is accepted up to that. Tools that need a
  privileged container, such as Apptainer inside the task container, do not run.
- Nextflow: a task fails when its `containerOptions` set anything nf-amazon would put in the job
  definition (`--privileged`, `-e`/`--env`, `-u`/`--user`, `--read-only`, `--ulimit`,
  `--shm-size`, `--tmpfs`, `--memory-swap`, `--memory-swappiness`, `--init`), when the config sets
  `aws.batch.volumes` or `aws.batch.executionRole`, with Fusion or Fargate, or with the
  `awsbatch/consumableResources` hint (the
  [nf-biffix README](../plugins/nf-biffix/README.md#what-it-does) keeps the list). A
  `container 'job-definition://…'` is refused too.

Because the job definition is shared, each Snakemake job's command and environment travel in its
`SubmitJob` container overrides rather than in a definition of its own, and AWS limits the size of
those overrides (8,192 characters of overrides in all). A very large group job, whose command names
many rules and files, can be refused at submit; split the group (a smaller `group-components`, or
fewer rules per group) if one is.

### The `biffix.yaml` manifest

`biffix.yaml` at the workflow's root describes what the engine's own files cannot. Every key is
optional. A small example:

```yaml
engine: nextflow             # snakemake | nextflow | auto (detect from the files; the default)
engine_version: "25.10.4"
entrypoint: main.nf          # default: main.nf, or Snakemake's own search order
about: docs/ABOUT.md         # a Markdown page shown on the workflow's About tab

images:                      # every image the tasks name; `biffix inspect --write` fills it in
  default: {ref: ghcr.io/acme/rnaseq-tools:1.4.0}
plugins: [nf-schema@2.7.2]   # Nextflow only: the pipeline's own plugins, exact versions

catalog:                     # how the pipeline appears in the Lab's catalog
  description: Bulk RNA-seq from FASTQ to gene counts and a QC report.
  tags: [rna-seq, human, mouse]
  verified: true             # the author vouches for it (not checked by biffix)
  contact: {name: Genomics core, email: core@example.org}

form:                        # curate the generated launch form
  title: Bulk RNA-seq
  sections:
    - {id: reads, title: Reads}
    - {id: tuning, title: Tuning, advanced: true}
  params:
    input: {section: reads, format: samplesheet}
    min_mapq: {section: tuning, label: Minimum mapping quality, min: 0, max: 60}
  references:                # one reference-bundle dropdown that fills several params
    kind: assembly
    fill: {fasta: fasta, gtf: gtf}

reports:                     # outputs the run page should show, relative to the output prefix
  - {name: MultiQC, path: multiqc/multiqc_report.html}
  - {name: Counts, path: counts/{sample}.tsv, kind: table, per_sample: true}

samples:                     # how tasks map to samples, when the defaults do not fit
  tag: '^(?<sample>[^_]+)_'

single_job:                  # runs may execute as one Batch job on one host
  instance: c6id.8xlarge     # the default size (or cpus: and memory_gib:)
```

What each key does:

| Key | Purpose |
|---|---|
| `engine`, `engine_version`, `entrypoint`, `target` | Which engine, which exact release, which file to run, and an optional default target (a Snakemake target rule or file, or a Nextflow `-entry` workflow; Nextflow 26 has no `-entry`, so a version pinned to it takes no target and selects the workflow with a param instead). |
| `schema` | The parameter schema file. Nextflow defaults to `nextflow_schema.json`; Snakemake has no default. |
| `params` | Per-parameter hints the schema cannot express: `format` (`s3-file`, `s3-dir`, `reference-bundle`, `samplesheet`), `suffix` (accepted file endings), `multiple`, `output` (a path the workflow writes, never checked for existence), `secret` (never stored or shown in clear), `help`, `unit`. |
| `form` | The form's `title` and `description`, `sections` (order, titles, `advanced`), per-parameter overrides under `params` (label, help, section, hidden, default, min/max/step, `presets`, `show_if`, validation `rules`, `samplesheet` columns), named `examples` that fill the whole form, a `run_name` template, and `references`. |
| `about` | A Markdown file shown as the workflow's About page. A README is not picked up by default. |
| `catalog` | The Lab catalog card: `description`, `tags`, `verified`, and a `contact` that failed runs offer to ask. |
| `reports` | Reports a run writes: `name`, `path` (a glob relative to the output prefix), optional `description`, `kind` (`html`, `table`, `image`, `pdf`, `alignment`, `reads`, `fastqc`, `file`) and `per_sample`. |
| `samples` | A hint for per-sample progress: the Snakemake `wildcard` that names the sample, a Nextflow `tag` regex with a `sample` group, `steps` forced to `study` or `sample` scope, and display `labels` for steps. |
| `image`, `images` | The container images, by name. `image:` is shorthand for `images: {default: …}`. See below. |
| `profiles` | Nextflow only: the profiles every run uses (`default`) and the others the version allows (`allowed`). See [Nextflow profiles](#nextflow-profiles). |
| `plugins` | Nextflow only: the pipeline's own plugins as `id@version`. Runs are offline, so a plugin Nextflow would load implicitly (`nf-tower`/`nf-wave` for a `tower`, `wave` or `fusion` scope; from 26.10 `nf-agent`/`nf-agent-pi` for an `agent` scope) must be declared, in the pipeline's `plugins {}` and here. |
| `cache` | Snakemake only: reuse results of `cache: True` rules across runs (kept per project). |
| `queues` | Which worker queue-class each task runs on: a `default`, and tasks picked `by_label` (Nextflow) or `by_name`. See [Choosing queues](#choosing-queues). |
| `single_job` | Runs of the version may execute as one Batch job on one host ([single-job runs](#single-job-runs)). Optional `queue_class` (one of the deployment's single-job queue-classes) and a default size: `instance` (an instance type used for sizing) or `cpus` with `memory_gib`. `single_job: {}` allows it at the queue-class's smallest instance type. |

Unknown keys are warned about, not silently ignored, except inside an `images:` entry or
`queues:`, where an unknown key is refused. The full field-by-field reference is the
doc comments in
[`crates/biffix-workflow/src/manifest.rs`](../crates/biffix-workflow/src/manifest.rs); the
form it produces follows [`schemas/formschema.schema.json`](../schemas/formschema.schema.json).

#### Nextflow profiles

A Nextflow pipeline's `nextflow.config` can define `profiles {}`. `profiles:` in the manifest
names the ones biffix uses:

```yaml
profiles:
  # every run gets `-profile biffix`, passed to Nextflow in this order; see below for which one wins
  default: [biffix]
  allowed: [ultra-speed, standard, balanced, ultra-accuracy, test]
```

Every run of the version gets the `default` profiles. `allowed` lists the other profiles the
version accepts; registration checks each name and evaluates it (see
[Container images](#container-images)). A run may add allowed profiles after the defaults: the
launch form's **Profiles** card has a checkbox for each allowed profile (the defaults are shown
checked, and cannot be cleared), and the CLI takes `runs submit --engine-profile a,b` (see
[From the CLI](#from-the-cli)). The chosen profiles are passed to Nextflow in the order you chose
them (on the form, the order you checked them), and a name given twice counts once. On 26.x that
order decides between two profiles that set the same thing (see below).

A resume or re-run from the form chooses again the non-default profiles the earlier run requested,
in the same order (the defaults apply anyway). A profile the earlier run used that this version no
longer offers is dropped, and the form says so; when the earlier run's profiles can't be read, it
chooses none and says so. In either case **Try again** on the Lab analysis page opens the form
rather than launching, so you can choose. A CLI resume refuses when the earlier run's profiles
can't be read: pass `--engine-profile` (empty for none).

A Snakemake manifest that declares profiles is refused (an empty `profiles: {}` is ignored). A
version that declares profiles needs a coordinator image recent enough to pass them (coordinator
contract 3).

How profiles combine with the rest of a run's configuration:

- **biffix's own configuration wins for the keys it sets.** The coordinator generates a config
  file and passes it with `-c`, and that file outranks a profile setting the same key (checked on
  Nextflow 25.10.4, 26.04.9 and 26.10.5), so a profile cannot change a setting biffix makes there,
  such as the AWS region or `process.queue`. Two exceptions: biffix writes its deliberately
  low-priority defaults (the retry policy, and a single-job run's resource limits) to
  `$NXF_HOME/config`, below the pipeline's config and its profiles, so either overrides them; and
  a profile's `withName`/`withLabel` selectors outrank plain `process.*` settings in the `-c`
  file, as any selector does.
- **The run's parameters win.** Params from the run's form (`-params-file`) outrank params a
  profile sets, so a profile's params act as defaults. biffix always sets `outdir` when the form
  declares it (an unset `outdir` is filled with the run's output prefix), so a profile's
  `params.outdir` never applies.
- **Between profiles, the order depends on the config parser.** The v1 parser (the default on
  25.10) applies the selected profiles in the order `nextflow.config` defines them, whatever the
  `-profile` order; the v2 parser (the default on 26.x) applies them in `-profile` order. Define
  the default profiles (for example `biffix`) first in `nextflow.config` so they apply first on
  both. When two chosen profiles set the same param, the form names both and does not say which
  value wins.

What the launch form knows about profiles:

- **It knows which params a profile sets, not their values.** Registration records, for each
  default and allowed profile, the names of the form's params it sets (`provides`), never the
  values (they may hold the registering machine's paths). A field a chosen profile sets says
  *set by profile `a`*; left unset, it is not sent, so the profile's value applies, and a required
  one need not be filled in, so it shows no required mark. The results folder (`outdir`) is the
  exception: biffix always fills it, so its field never says *set by profile*. A value you set is
  sent and outranks the profile; the field then says *overrides profile `a`*, with **Use the
  profile's value** to clear it again. In the form, a field cleared to blank gives way to the
  profile. In a `--params` or params file a blank string does not: it counts as given, so a
  required field set to `""` is refused. With several default profiles, the form names them once
  as a group (*set by the default profiles `a`, `b`*), since registration records what they set
  together.
- **`show_if` reads a param's declared default, not a profile's value.** A field whose `show_if`
  depends on a param a profile sets is shown or hidden from that param's default (or the value
  you type), since biffix does not know the profile's value. `register` and `inspect` warn of
  each such field.
- **A profile may set fields, replacing the defaults the form shows.** The defaults the form shows
  are the ones the pipeline declares. A field a chosen profile sets says so above its control and
  shows no default while you leave it unset: the run gets the profile's value, which biffix does
  not know.
- **A form default for a mode param belongs in a profile.** Registration refuses a
  `form.params.<name>.default` (a prefill) for a param a profile sets, since the form would send
  the prefill over the profile's value. Set the value in a default profile (for example `biffix`)
  instead; when a default profile already sets it, just drop the prefill.
- **Profiles that interact.** `provides` is evaluated for the defaults and for each allowed
  profile on its own. When two allowed profiles together set something neither sets alone (for
  example one reads a param the other sets), `biffix inspect . -- -profile biffix,a,b` checks the
  images and plugins that set reaches. It does not record the params the pair sets, so such a
  param still shows as required on the form: give it a value there, or set it in one of the
  profiles.
- **A profile counts as setting a param only when it changes it.** An allowed profile's
  `provides` lists the params whose value differs from what the default profiles give, so a
  profile that sets a param to the value it already has records nothing (the param keeps that
  value either way). An allowed profile that sets a param back to null, where the default
  profiles give it a value, is recorded as clearing it (`clears`). A param any chosen profile
  clears no longer counts as set by a profile, even when another chosen profile sets it again:
  biffix does not know which one Nextflow applies last, so the form asks for it (a required one
  shows its required mark) rather than let the run get it as null. A required param with a
  default also needs a value while a chosen profile clears it: the run would get null, not the
  default.

### Container images

biffix runs tasks only on images it holds. At registration, every image the version declares is
pinned to a digest and copied into the deployment's own ECR repository. At run time the engine
gets a map from each declared reference to that copy, and a task naming an image outside the map
fails instead of pulling from a public registry.

An image entry under `images:` is one of:

- **A reference** to an existing image: `{ref: quay.io/biocontainers/samtools:1.21--h50ea8bc_0}`.
- **A Dockerfile** in the repository: `{dockerfile: docker/align/Dockerfile}` (with optional
  `context:` and `archs: [amd64]` when the base image has one architecture). biffix builds it in
  the deployment. Two more keys are optional:
  - `target:` builds one stage of a multi-stage Dockerfile (`docker buildx build --target`), so
    one Dockerfile can yield several images. Stage names are case-insensitive, as in Docker:
    `Builder` and `builder` are the same build;
  - `build_args:` is a map of `--build-arg` values. Each key must be a valid `ARG` name (a letter
    or `_`, then letters, digits or `_`) and must not start with `BUILDKIT_` (those configure
    BuildKit itself). A value may not contain a newline, carriage return or NUL. An image takes at most 64 build args,
    at most 16 KiB in all (counted as `KEY=VALUE` lines).

  Like the context's files, the target and build args are part of what identifies the build:
  changing either builds a new image, and the version is a new build, never a reuse of the old
  image.

  **Build args are not secret.** They are stored on the version, shown on its Provenance tab and
  in the API, passed to the build as plain CodeBuild environment variables, and kept in the built
  image's configuration and history. Never put a token, password or key in one; `register` warns
  about keys that look like one (`TOKEN`, `SECRET`, `PASSWORD`, `PASSWD`, `APIKEY`, `CREDENTIAL`, `_KEY`). To build an image that
  needs a credential, build it in your own CI with a Docker build secret (`--secret`), push it,
  and declare it with `ref:`. If tasks need the credential at run time, they fetch it then rather
  than having it built in.
- **A pixi environment**: `{pixi: env}`, a directory holding `pixi.toml` and `pixi.lock`.

A task names an image by its reference, or a built image by its name in `images:`
(`aws_batch_container_image="align"` in Snakemake, `container 'align'` in Nextflow).

For example, a multi-stage Dockerfile yielding a worker image and a separate build-tools image:

```yaml
images:
  default: {dockerfile: docker/Dockerfile}            # the last stage
  builder:
    dockerfile: docker/Dockerfile
    target: builder
    build_args: {TOOL_VERSION: "1.2.0"}
```

To find the images a workflow uses, run:

```sh
biffix inspect . --write
```

For Nextflow it runs `nextflow inspect` (Nextflow must be on your `PATH`) on the entrypoint
`biffix workflows register` would record, so it reads the configs a run reads, and also sets
`plugins:`. With `profiles:` declared, it runs once with the default profiles and once with the
defaults plus each allowed profile, and both `biffix inspect` and `biffix workflows register` fail
when `nextflow` is missing or one of those `nextflow config` runs fails. With default profiles
declared, registration also runs `nextflow config` once with no profile, to learn which params the
defaults set; `inspect` does so only when a field has a `show_if` or a prefill. That run uses a
placeholder profile that sets nothing, so Nextflow does not apply the pipeline's implicit
`standard` profile. Its failure only warns: the default profiles are then recorded as setting no
params, so the form asks for them. Other arguments go after `--`; with a
`-profile` there, it also runs once with exactly that `-profile` (no run is added when it equals a
declared set; without `profiles:` it is the only run). For Snakemake it reads the workflow's files
for `aws_batch_container_image`, and lists values that are not plain strings for you to declare by
hand. Review the result and commit it.

For Snakemake, biffix adds its pinned Snakemake runtime to each image (tasks run
`python -m snakemake` inside the image), so images must be glibc-based. An image that already
carries exactly the pinned Snakemake and `snakemake-storage-plugin-s3` can opt out with
`runtime: own`. While biffix pins a commit build of the storage plugin (a version such as
`0.3.6+g8129cca56f7c`, which no PyPI release or published image carries), such an image must
install the plugin from that commit with its version set to the pinned one; a refusal names the
repository, the commit and the version.
Without `runtime: own`, biffix adds the pinned plugin for you.

### Choosing queues

A deployment offers a menu of worker queue-classes (spot and on-demand, small and large hosts;
see [deploying.md](deploying.md)). By default every task of a run goes to one of them. To send
heavy steps to large hosts and the rest to small ones, name queue-classes in `queues:`, never
the deployment's Batch queue names, so the workflow runs unchanged on any deployment that offers
those queue-classes:

```yaml
queues:
  default: small-spot          # every task no selector below picks
  by_label:                    # Nextflow only: process labels, e.g. nf-core's
    process_high: large-spot
    process_long: large-spot
  by_name:                     # a process (Nextflow) or rule (Snakemake) by name
    MULTIQC: small-ondemand
```

Register with `--queue-class` for every queue-class the block names (here `--queue-class
small-spot --queue-class large-spot --queue-class small-ondemand`): a version lists the
queue-classes it uses, and registration refuses a `queues:` entry outside that list, or a
queue-class the deployment does not offer. Labels and names are exact (no patterns): a label as
Nextflow's `label` directive accepts it, a process name, alias or fully qualified name
(`NFCORE_RNASEQ:RNASEQ:MULTIQC`), or a Snakemake rule name as Snakemake gives it (a `name:`
directive's string included). Without `default`, tasks no selector
picks run on the first `--queue-class`, else the deployment's first. The order of `--queue-class`
is part of a version only in that case (several queue-classes and no `default`): registering again
with another first is a new build. (Versions registered with several queue-classes and no `default`
before that rule existed register again once as a new build after the upgrade, even with
unchanged inputs.) Prefer `default` to choose it.

How each engine applies it:

- **Nextflow.** biffix adds `process.queue` for the default and a `withLabel` or `withName`
  selector setting `queue` for each entry to the config it passes with `-c`. Nextflow ranks a
  generic setting below the process definition, a `withLabel` selector above that, and a
  `withName` selector above all, so a `by_name` entry wins over a `by_label` one, and both win
  over a `queue` directive in the process itself. The file is read after the pipeline's own
  config, so for the same selector biffix's queue wins; a more specific selector in the
  pipeline's config (a `withName` setting `queue` for a process biffix picks by label) still
  wins. Leave `queue` out of the pipeline's config and let biffix set it. A process carrying two
  labels that `by_label` sends to different queue-classes gets one of them, depending on config
  order: give each process at most one such label, or pick it `by_name`.
- **Snakemake.** The default is the AWS Batch executor's queue, which a rule's own `batch_queue`
  resource still overrides; the `by_name` entries go to the executor's rule queue map
  (`--aws-batch-rule-queues`), which overrides a rule's own `batch_queue` and leaves every other
  resource, including the workflow profile's `set-resources`, as it is. Rules have no labels, so
  `by_label` is refused. A rule name that is not in the workflow is ignored. Rules that share a
  `group:` run as one AWS Batch job, on one queue, so they must share a queue-class: give every
  rule of a group the same one, or none of them.

A selector that matches nothing assigns nothing, and those tasks run on the default. For a
Snakemake workflow, `biffix workflows register` warns about a `by_name` entry naming a rule the
Snakefile does not define (when it can see every rule name: not through a dynamic `include:` or a
module, and not with an unnamed rule or a `name:` directive). A Nextflow workflow's process names and labels are not known until it runs, so nothing
checks them at registration: check where tasks ran instead. The Batch queue each task ran on is in
the API's task view (`host.queue`) and in the run's provenance crate (`jobQueue`).

### Previewing the form

```sh
biffix workflows form .               # an outline: sections, fields, defaults, warnings
biffix workflows form . --open        # the form itself in the UI; nothing is registered
biffix workflows form . --output json # the FormSchema exactly as `register` would send it
```

`--manifest <path>` previews with a different `biffix.yaml`. The path is resolved exactly as
`register --manifest` resolves it (relative to the checkout's root, and inside it), except that
an uncommitted file is read too.

### Registering

Registration needs the Developer role. From a clean checkout:

```sh
biffix workflows register . --project rnaseq
```

This freezes a version from the current commit, uploads its form, pins and imports its images,
and waits (up to `--wait-minutes`, 30 by default) until the engine runtime and images are ready
and the version can run. `--no-wait` returns at once. A version still not ready when the wait
ends stays registered, and the command exits 7 (as when the service is unavailable) naming it.
The form is derived only from committed files: a `biffix.yaml`, schema or About page that git
does not track is refused (`biffix workflows form` previews the working tree as it is).

Options worth knowing:

- `--source-mode s3` stages a tarball of the git-tracked files (including populated submodules)
  to the project bucket. It is required for private repositories, since the default
  (`--source-mode git`) records the origin for an anonymous clone at run time. No GitHub
  credential ever reaches the run. `--allow-dirty` registers uncommitted changes, with
  `--source-mode s3` only.
- `--project` chooses the project. On a deployment with several projects, a new workflow needs it.
- `--name`, `--engine-version`, `--entrypoint` override the directory name and `biffix.yaml`.
- `--manifest <path>` reads another manifest instead of the root's `biffix.yaml`, for example one
  per deployment of the same repository. The path is relative to the repository root, must stay
  inside it (symlinks included) and must name an existing, committed file, like `biffix.yaml`. Paths inside it (`schema`, `about`, image Dockerfiles)
  stay relative to the root. The version records the path (shown on its Provenance tab), and
  `reregister` keeps it.
- `--image` sets a default task image from the command line.
- `--queue-class` names the worker queue-classes the version uses (repeatable). The first is
  where its tasks run unless `queues:` says otherwise; see [Choosing queues](#choosing-queues).

Registering the same source with the same inputs again is refused (exit code 6) and names the
existing version.

To run a version from the Lab, release it:

```sh
biffix workflows list                  # version ids, each marked released or developer
biffix workflows release <version-id>
biffix workflows unrelease <version-id>
biffix workflows show <version-id>     # one version and its parameters
```

`biffix workflows reregister` registers versions again from what they recorded, on the current
engine runtime and with their images pinned again; use it after a biffix upgrade
(`reregister --all --dry-run` first). To change the form or About page, register the checkout.

A version's engine runtime and image builds are retried automatically, at most three builds each.
If they still fail (for example during an upstream outage), a Developer starts them again with
`biffix workflows rebuild <version-id>`: the runtime and every image, or only what `--runtime` and
`--image <name>` name. Anything ready or still building is left as it is, and one rebuild that
fails does not stop the others (the command then names what was and was not started). Like
`register`, it then waits until the version can run (`--no-wait`, `--wait-minutes`), so a failed
build it did not rebuild ends the wait at once.

## Launching runs

### From the Lab view

**Start an analysis** (or **Start** on a pipeline card) walks through four steps:

1. **Pick a pipeline.** Pipelines are cards with their description, tags and a *Verified* badge
   (the author's claim). Star one to pin it to My work. Pipelines with no released version are
   hidden unless **Developer** is on.
2. **Add samples.** Choose the sequencing files from a data folder; biffix pairs reads by sample
   and builds the samplesheet. An existing samplesheet can be imported instead.
3. **Reference & options.** Pick a reference bundle (such as GRCh38) or use your own files, and
   set the pipeline's options.
4. **Review & launch.** Check the summary, and an estimated cost once the pipeline has enough
   past runs. Nothing runs until **Launch analysis**.

An analysis can be launched into an **experiment** (see below).

### From the Expert view

**New run** lists each workflow once, at its newest released version; with **Developer** on it also
lists workflows that have no released version yet (at their newest).
A workflow's **Run** tab is its launch form; pick another version in the **Version** menu above
the tabs. The workflow page's other tabs show its About page, its parameters, its versions, and
its provenance (source commit and each image, with why a version cannot run yet).

### From the CLI

```sh
biffix runs submit <version-id> --params params.yaml --name "batch 12" --follow
```

Options:

- `--params <file>` (YAML or JSON) and `--param key=value` (repeatable, overrides the file).
- `--reference <bundle>` fills the form's reference parameters from a reference bundle.
- `--name` gives the run a name; without one the UI shows a name derived from the pipeline, date
  and sample count.
- `--target` overrides the version's target for this run.
- `--output-prefix` writes outputs to a stable prefix in the project bucket instead of a fresh
  per-run one, so a later run can build on them.
- `--retries <n>` sets the default number of retries for a failed task (the workflow's own retry
  settings still win); `--no-keep-going` stops at the first failed task.
- `--retention default|delete-on-success|keep` (Nextflow) decides what happens to the run's
  intermediate files.
- `--image <ref>` (repeatable) adds or overrides an image tasks may name; the run waits until it is
  imported.
- `--experiment <id>` or `--no-experiment`.
- `--engine-profile <a,b>` (Nextflow) adds profiles the version allows after its default ones
  (see [Nextflow profiles](#nextflow-profiles)); a required parameter one of them sets need not be
  given. They are passed in the order given, a repeat counted once. A resume without it requests
  the profiles the resumed run requested, and refuses when those can't be read or this version no
  longer allows one; pass `--engine-profile ''` for none. Choosing profiles, here or on the launch
  form, needs a backend with per-run profiles: an older one ignores the choice and launches with
  only the defaults. The CLI detects that (the answer does not echo the profiles it sent) and
  exits with an error naming the run, so you can cancel it and upgrade the backend. The launch
  form and **Try again** check the same way: they stay where they are, the form keeping its draft,
  and say which run to cancel.
- `--single-job` runs the whole workflow as one Batch job on one host, for a version that allows
  it; `--instance <type>`, or `--cpus <n> --memory-gib <m>`, and `--single-job-queue-class <name>`
  override the version's default size and queue-class. See [single-job runs](#single-job-runs).
- `--follow` waits for the run to finish: exit code 0 on success, 8 on failure, 9 when cancelled
  (and 1 when it ends in a state this `biffix` is too old to know).

Then:

```sh
biffix runs list --state active
biffix runs show <run-id>          # per-task state
biffix runs follow <run-id>
biffix runs logs <run-id>          # coordinator log, from the beginning
biffix runs logs <run-id> --follow # live output until this log's source ends
biffix runs logs <run-id> --task 'align:sample=A'   # task's display-attempt log
biffix runs cancel <run-id>
biffix runs rename <run-id> "new name"     # or --clear
biffix runs experiment <run-id> <experiment-id>   # or --none
```

`runs logs` reads through biffix with your normal login; it does not need AWS credentials for the
deployment account. It reads every forward page to the current end. With `--task`, it reads that
task's display attempt, not earlier attempts. An empty log produces no stdout records. A missing
run or task, or a log no longer in CloudWatch, exits 5; this command does not read archived S3 logs.
With `--output json` (also the default when piped), it emits one compact JSON object per log event,
one per line, with `ts_ms` and `message`. For plain text in a pipe, use `--output human`.

`runs logs --follow` drains existing pages and polls every three seconds at the current end. It
exits 0 after two consecutive idle reads both report that the log's coordinator or task has ended,
regardless of whether the run succeeded or failed. The extra read allows for late CloudWatch
delivery; if lines arrive after it stops, run the command again. This differs from `runs follow`,
which reports the workflow outcome. A failed task's follow can stop before the engine starts its
next attempt; follow it again to read the new display attempt. If a stream changes while you are
reading it, the command restarts from the new stream's beginning. Transient follow failures are
retried within a budget; a 404 is always final. Against an older backend that cannot report when
a source has ended, following continues until interrupted with Ctrl-C, and following a starting
run can still exit 5 until CloudWatch creates its stream. A newer backend keeps the coordinator
open through infrastructure retries, even after the engine reports success. Without a clean
coordinator exit or final Batch-stop facts, it conservatively keeps following; use Ctrl-C to stop
when those facts are missing from a legacy run. Workflow completion alone does not prove the
coordinator finished its uploads and cleanup. Empty finished logs are noted on stderr.

For a failed run, `runs show` and `runs follow` (and `runs submit --follow`) also print why it
failed: each of the first failed steps (or the workflow engine, when it failed before any step) with
its cause, what to try, and the end of its log; the follow's error line names the first of them.
With `--output json` the run's detail carries this as `failure_summary`. Right after a run fails,
the engine's last output can take a moment to arrive: `runs follow` waits for it, up to two
minutes; `runs show` does not wait, so it may show less and says so. Run it again shortly.

Cancelling a run stops its coordinator and its running jobs. The tasks it ended read `cancelled`:
those still queued or running, and those that failed only after the cancel was requested. A task
that had already finished keeps its outcome, so one that failed on its own still reads `failed`.

### Single-job runs

By default each task of a run is a separate Batch job, which the engine's AWS Batch executor
submits, and every intermediate file goes through S3. For a workflow whose run fits on
one large host and finishes in hours (one sample of a germline pipeline, say), a **single-job**
run is often much faster and cheaper: the whole run is one Batch job on one host with local NVMe
disks, the engine runs every task on that host, and inputs are read from S3 once. A
Nextflow run's intermediate files stay on the host's disk; a Snakemake run still publishes every
rule's output to the run's output prefix, as in a run of one job per task, and only its inputs and
local copies of its outputs stay on the host.

The engine still drives the DAG and every task still runs in the image its Batch job would run,
nested in the job's container with [Apptainer](https://apptainer.org/): a Nextflow process's
`container`, a Snakemake job's `aws_batch_container_image` (through the run's image map), else the
version's default image. As on AWS Batch, a Snakemake rule's own `container:` is ignored, a local
rule runs in the job itself, and the jobs of a group that depend on each other run as one group
job, in the one image they name. At the start of the run biffix converts every image in the
run's image map to Apptainer's format on the host, in parallel, so a missing or broken image fails
the run in minutes rather than hours in. An image the map does not name fails a Snakemake run
before any task starts, and a Nextflow run when the process that names it is dispatched, so
earlier processes may already have run and published outputs. Either way no image is pulled while
the run runs. Each task's image is recorded, as in a run of one job per task (a task that runs
without one records none).

Task images must support the host's architecture. biffix rejects a run at submit when a runnable
image's recorded architectures exclude that host. An incompatible image discovered while the run
waits in `preparing_images` fails the run before launch. Older image records without architecture
metadata still reach conversion, where biffix checks each SIF before starting the engine. It also
refuses Apptainer's native-architecture fallback when the image contains no recognizable binary.
Choose a compatible image and re-register or resubmit; biffix does not emulate another architecture.

To allow it, add `single_job:` to the version's `biffix.yaml` (and register a new version). A run
then opts in with `--single-job` (`single_job` in `POST /runs`) and gets a whole host of one of the
deployment's single-job queue-classes:

```sh
biffix runs submit <version-id> --params params.yaml --single-job                   # the version's size
biffix runs submit <version-id> --params params.yaml --single-job --instance c6id.8xlarge
biffix runs submit <version-id> --params params.yaml --single-job --cpus 32 --memory-gib 48
```

A version's `queues:` assignment does not apply to a single-job run: every task runs on its one
host.

`--instance` must be one of the types the deployment lists for the queue-class; it sizes the
whole-host resource request, not a constraint on the actual host type. With `--cpus`/`--memory-gib`,
the smallest instance type of the queue-class with that many vCPUs and that much memory left for
tasks (the job's memory less what the engine keeps for itself) sizes the request. Batch may place
the run on another same-size type in that queue-class. The job requests every vCPU and the memory
of the sizing type less a small reserve for the operating system and ECS. The run's details
(`GET /runs/{id}`, `single_job`) and its provenance record the queue-class, sizing type and resource
request; the launch form and the run page do not show single-job settings yet.

Things to know:

- **A non-local Snakemake rule's image must be a plain string.** A rule whose
  `aws_batch_container_image` is set by a function, or set to `""` (which AWS Batch refuses too),
  fails a single-job run before any task starts (biffix checks every rule's image before the run,
  from its resource). Ungrouped local rules run without a task image, so their image resource is
  ignored.
- **A Snakemake job runs as on AWS Batch: its own Snakemake, inside its image.** So a Python `run:`
  block runs in the job's image (on the Snakemake runtime biffix adds to it), `script:` and
  `shell:` behave as in a run of one job per task, and a job gets the same variables: the
  workflow's `envvars:` and the job's AWS credentials (the project's run role), in an otherwise
  clean environment.
- **Each Snakemake job pays to start its own Snakemake.** Measured on an Apple M2 Max (12 cores,
  64 GiB, Snakemake 9.27.1, `--cores 8`) with workflows of 50, 200 and 500 jobs that each only
  `touch` their output, this adds about 0.26 s of wall time per job over Snakemake's local executor
  with `--sdm apptainer`, which ran each job's shell from the engine's own process: 500 jobs took
  142 s against 11 s (medians of three runs). That is about 2 s to start each job's Snakemake,
  eight at a time. Jobs grouped ten to a group job cost about 0.19 s each. The runs replaced
  Apptainer with a stand-in that runs the job's command directly, the same on both paths, so the
  figure leaves out Apptainer's own start-up, and the host was shared with other work. Next to jobs
  that run for minutes it is small; a workflow of many jobs of a second or less runs faster with
  them grouped (`group:`).
- **A Snakemake group job runs in one image.** As on AWS Batch, Snakemake merges a group job's
  resources when it forms it and refuses one whose jobs name different images, or where one of two
  jobs that could run side by side names an image and the other names none. That stops the run
  when the group job is formed, which can be after other jobs have run. Jobs of one group that do
  not depend on each other are separate group jobs, and may name different images. A group job's
  own Snakemake gets the run's `--cores`, as on AWS Batch, so `workflow.cores` reads the same in
  it; it may then run more of its jobs at once than the width Snakemake reserved for the group
  job, which on AWS Batch its container's vCPUs would bound, and on a single-job host nothing does.
  Its memory is bounded, though: it schedules its jobs within the `mem_mb` Snakemake reserved for
  the group job.
- **Task images must contain `bash`.** Both engines run each task's script with it, so an
  Alpine-only image (BusyBox `sh`) fails.
- **No per-task CPU or memory limit.** Only the job's own limit applies. The engine is given the
  host's size less what it needs itself (Nextflow's `executor.cpus`/`memory` and
  `process.resourceLimits`, as defaults the pipeline's own settings override, except that the
  local executor's memory never exceeds the host's less the engine's own reserve; a pipeline that
  sets `executor.cpus` above the host's vCPUs keeps it, so running tasks may request more CPUs in
  total than the host has and share its cores, which the run's log notes, though a positive
  Nextflow `executor.queueSize` (by default the host's vCPUs; 0 sets no limit) still caps how many
  run at once; a version whose recorded runtime has nf-biffix 0.8.1 or earlier still caps the CPUs
  at the host's vCPUs, until it is re-registered; Snakemake's `--cores` and `mem_mb`, which bound
  the threads and the memory of the jobs running at once, a group job counting as the width
  Snakemake reserves for it; what Snakemake keeps includes about 160 MiB a vCPU for the Snakemake
  each job runs, though a group job's Snakemake starts another for each `run:` or `shadow:` job in
  it, which that does not cover), and tasks that run in an image
  run at a higher OOM score than the engine, so when memory runs out the kernel prefers to stop
  such a task, which the engine can retry. That is a preference, not a guarantee (it weighs each
  process's memory use too): it can still pick the engine, which ends the run. A task with no
  image (a Snakemake local rule or a rule with no image, a Nextflow `exec:` process) runs in the
  engine's own environment, at the engine's score.
- **x86_64 or Graviton hosts.** A single-job queue-class is all x86_64 or all Graviton (arm64),
  and a run gets its queue-class's architecture: the one `--single-job-queue-class` names, else
  the version's `single_job.queue_class`, else the deployment's first single-job queue-class.
  Every task image must be available for that architecture (see "Task images must support the
  host's architecture" above for when that is checked); tasks run natively, never emulated.
- Tasks' `/tmp` is on the host's local disk, like the work directory.
- **Each Snakemake output is uploaded twice.** A job's own Snakemake publishes its outputs to
  the run's output prefix, as on AWS Batch, and the engine, which shares the job's local copies,
  publishes them again when the job ends. The second upload replaces the first with the same
  bytes; it costs time for large outputs.
- **A Snakemake run's log holds every job's own Snakemake output**, start-up lines included, with
  the task's output: there is no per-task log stream as on AWS Batch.
- **No single-job resume.** The work directory lives on the host's disk and is gone when the run
  ends, so a resume always runs one Batch job per task, never as a single-job run. A Nextflow
  single-job run cannot be resumed at all. A Snakemake single-job run can be (its outputs and run
  metadata are in its output prefix), and its resume runs one Batch job per task. Snakemake runs,
  in either mode, do not re-run a job only because its software environment changed
  (`--rerun-triggers mtime params input code`): Snakemake does not know a job's image as one, so
  either mode's metadata is usable by the other, and a run does not re-run a finished job only
  because its image changed. A "Try again" or "Re-run" of a single-job run in the web app is
  a single-job run again, on the same queue-class with the same sizing type, not necessarily the
  same actual host type. If the host is lost, Batch runs the job again: a Nextflow run starts
  over, and a Snakemake run picks up after the jobs the lost host finished (their outputs are
  already in S3).
- **Spot or on-demand, as the queue-class is.** A deployment may offer spot single-job
  queue-classes, which cost much less per hour. A spot host can be reclaimed: Batch then runs the
  job again (once, as for any lost host), so a Nextflow run starts over and a reclaim costs the
  time already spent. Pick an on-demand queue-class for a run too long to repeat (ask the
  deployment's admin which are which, unless their names say so, such as `single-8xl-spot`).
- **One host per run.** A workflow too big for one host runs one sample per run (an experiment
  groups them), or one Batch job per task.

## Monitoring a run

### The Lab view

An analysis has one page: a grid of samples by steps showing how far each sample got ("9 of 12
samples done"), the key results as cards when it finishes, the QC summary, what it cost, and, if
something failed, **What went wrong**. **All files** lists everything the run wrote.

### The Expert view

A run's page has tabs:

- **Overview**: state, timing, failure summary, latest outputs and reports.
- **Graph**: the task graph, from the engine's own DAG.
- **Jobs**: every AWS Batch job and attempt, with exit code, status reason, instance and log. When
  an attempt loses its host (a spot reclaim, or a host lost otherwise), AWS Batch may run it again
  on another: the job's pane lists the attempt's runs on a host, each with its host, time, why it
  ended and cost, and shows any run's own log, and says when Batch is waiting for a new host. The
  attempt's time includes any lost run and any wait for a new host. The run's header counts what
  it lost that way (`1 execution lost (1 spot reclaim), 11 min lost`).
- **Outputs**: the files the run wrote, with viewers for tables, text, images, PDFs, HTML reports,
  FastQC results, and BAM/CRAM files in a genome browser.
- **Reports**: the reports the workflow declared, plus the run's MultiQC report and per-sample
  FastQC results when present. MultiQC's general statistics are also drawn as a sortable table
  with MultiQC's pass, warn and fail marks.
- **Coordinator**: the coordinator job's own log (the engine's output).
- **Cost**: estimated cost per job and in total, and how much of it was lost with a host.
- **Parameters**: the parameters the run was launched with (secrets redacted).

The **Provenance** button downloads the run as a Workflow Run RO-Crate; see
[provenance.md](provenance.md).

### When a run fails

Whatever the mode, the coordinator copies the engine's log and the generated engine configuration
to the run's `logs/` folder (`biffix/runs/<run-id>/logs/` in the project bucket) every few minutes
while the run goes and once more at the end, with a `failure.txt` holding the end of the engine's
error output when it failed. For a single-job Nextflow run, each scan also selects `.command.*`
files from up to the 20 most recent failed local tasks found before the scan deadline; Snakemake
task files are not collected this way. Uploads are best-effort and deadline-limited, retaining at
most each file's last 8 MiB periodically or 64 MiB at exit, so some files may be missing or truncated.

The failure summary explains a failed run in plain words: the first failed steps, the sample each
belongs to, a cause (out of memory, a spot reclaim, a missing or damaged input, a full disk, a
step's own error, and so on), the relevant log lines, and advice. **Try again** does what the cause
calls for: resume from where the run stopped, run it again unchanged, or open the launch form to
fix the samples or options first. **Copy report for support** copies the details to send to
whoever runs biffix for your lab; when the pipeline's `catalog.contact` (or the site's support
contact) is set, **Ask** writes to that person directly. For a run that failed before any step
did (a parameter the engine refused, an input it could not find), the summary shows the end of the
engine's own output from the run's `failure.txt` (or of the coordinator's log when there is none),
open without a click.

Every run also keeps its logs in the project's bucket, under the run's own prefix:
`s3://<bucket>/<run prefix>logs/`. They are uploaded while the engine runs and once more when it
ends, and hold:

- the engine's log (Nextflow's `.nextflow.log`, Snakemake's newest `.snakemake/log/` file);
- the trace file, for a pipeline that turns on Nextflow's trace without naming a file for it;
- the engine configuration biffix generated (Nextflow's `-c` and default configs, Snakemake's
  command line and wrapper Snakefile);
- for a single-job Nextflow run, the `.command.*` files of its failed tasks. Each upload sends
  those of the 20 most recently failed tasks at the time, and nothing is removed from S3, so a run
  that keeps failing tasks can leave more than 20 tasks' files there: those of earlier uploads stay
  alongside the latest 20;
- for a failed run, `failure.txt`: the end of the engine's output or, for a single-job run that
  fails converting its task images or (Snakemake) writing the Snakefile that sets each rule's
  image, that step's error output. A run stopped by a signal (a cancel, or the job's timeout) has
  none, even when its uploads succeed: its absence then does not mean an upload failed. Nor does a
  run whose coordinator Batch retried (its host went away) and whose retry then succeeded or was
  cancelled: the retry's first upload removes the earlier attempt's.

This archive is best-effort. Catchable failures before the engine starts also attempt to archive
coordinator output when the project bucket and run prefix are known. They do not produce an
engine `failure.txt` unless a setup step supplied an explicit failure label. Missing destination
settings, unavailable capture, failed uploads and exhausted deadlines can leave files out without
changing the run's exit status. When files are missing, read the Expert view's **Coordinator** tab.

Named engine/configuration files and failed-task files have a size limit: 8 MiB for periodic
uploads, 64 MiB for the last one. A larger file is uploaded as its last 8 or 64 MiB, so its S3 copy
may not be the whole log. Coordinator output segments use the separate contract below.

A dry run writes nothing to S3, so it leaves no logs there.

#### Coordinator output archive

Both successful and failed runs capture stdout and stderr as one combined stream, including setup,
staging, image conversion, engine output, metadata synchronization and events archival. The engine's
output is combined as it is in the live job log; it is not duplicated into separate stream files.
The first line identifies the run, Batch job and attempt. Each Batch retry keeps its own objects:

```text
s3://<project-bucket>/<run-prefix>logs/coordinator/attempt-<N>/<NNNNNN>.log
```

`N` is the AWS Batch attempt number (1 outside Batch). Segments start at `000001`, contain at most
4 MiB and seal at that size, 60 seconds after their first byte, or at EOF. Concatenate by numeric
segment number within one attempt, not by modification time; upload completion order is not log
order. Sealed objects are created conditionally, and uncertain retries verify the existing content
instead of overwriting it or creating another version.

The periodic uploader runs every 120 seconds by default (`BIFFIX_LOGS_SYNC_SECS`), so typical lag
can include 60 seconds to seal plus an upload interval and upload time. Final archival uses the
existing `BIFFIX_LOGS_FINAL_SECS` budget (8 seconds by default, reduced after a stopping signal).
Failure reports, named engine logs and failed-task files go first; coordinator segments go last,
newest-first at exit so a backlog's end has priority. Final snapshots are bounded at the capture
boundary; final-upload and background-helper diagnostics, later event replay and scratch cleanup
remain in CloudWatch only.

There is no total S3 size cap: storage grows with the successfully archived output. Local buffering
is bounded to 64 sealed segments (256 MiB), plus an active segment and bounded final-snapshot
staging. When that queue fills, the oldest unsent segment is dropped, leaving a numbered gap, and
the job log reports the drop. Bursts can fill the queue even with healthy S3. Capture is lossless
only while the copier stays healthy and uploads keep the backlog within the limit; copier death
can lose an in-flight chunk. A missing or repeatedly failing copier falls back to live forwarding.
A wrapper killed outright, host loss, container OOM or SIGKILL can leave only previously uploaded
segments. Missing trailing bytes need not leave a visible numbered gap, so an archive is not a
completeness guarantee.

Capture stops before the final upload. A descendant keeping a pipe open cannot delay capture drain
for more than one second; forwarding is left alive and final archival snapshots the open segment.
Scratch is cleared only after archival and events replay, and is left for the next run to clear
when a signal was seen. Existing bucket retention/lifecycle settings apply; this feature adds no
new expiry policy, and imported buckets remain owner-managed.

The Expert coordinator view still reads CloudWatch; automatic archive fallback through the API or
CLI is separate work. To retrieve segments directly, use an AWS identity authorized to read this
project's run prefix. For example, download one attempt, concatenate to a file, then inspect it:

```sh
aws s3 cp s3://PROJECT-BUCKET/biffix/runs/RUN-ID/logs/coordinator/attempt-1/ coordinator-attempt-1/ --recursive --exclude '*' --include '*.log'
python3 - <<'PY' > coordinator.log
from pathlib import Path
import sys

for segment in sorted(Path('coordinator-attempt-1').glob('*.log'), key=lambda p: int(p.stem)):
    sys.stdout.buffer.write(segment.read_bytes())
PY
less coordinator.log
```

Keep each attempt in a separate local directory. Inspect raw logs with a viewer that escapes
terminal controls rather than printing untrusted engine output directly to your terminal.

### Notifications and Needs attention

When a run you started ends, the bell at the top right gets a notification. Failed runs you have
not dismissed appear under **Needs attention** on My work. Notifications are in-app only.

## Resuming and re-running

- **Re-run** opens the launch form with the run's version and parameters filled in.
- **Resume** starts a new run that reuses the earlier run's finished work, so only what is missing
  or changed runs again. Nextflow resumes from its cache (`-resume`); Snakemake reruns only what is
  missing, stale or incomplete, using the run metadata biffix keeps for it. From the CLI:
  `biffix runs submit <version-id> --resume-from <run-id>`. The new run inherits the earlier run's
  parameters (except secrets, which must be given again), images and experiment.

A Nextflow run's intermediate files (its work directory) are deleted after the deployment's
retention period, or as soon as it succeeds if launched with `delete-on-success`. Results are
never deleted. A run whose work directory is gone can no longer be resumed, and its page says so.

## Experiments

An experiment is a named group of runs in one project, such as one study. Its page shows the runs'
results side by side (as a table, per result, or per run, optionally filtered to one sample), the
samples across its runs, and the total estimated cost. A run is in at most one experiment at a
time; moving it copies or deletes nothing. Creating experiments and moving runs needs the Operator
role; everyone who can see the project can read them.

## Data and uploads

The **Data** page browses the project's bucket and the data sources the deployment connects
(read-only locations such as a sequencing core's deliveries). Files open in the same viewers as
run outputs. The launch form's file picker browses the same places.

Files not yet in S3 can be uploaded from the file picker into the project bucket's `uploads/`
folder. Uploads go from the browser straight to S3 in parts, can be paused and resumed, and the
launch form waits for any file it names that is still uploading. Uploading is meant for a few
files; bulk data should arrive in S3 by other means.

## Reference bundles

A reference bundle is a named set of reference files (a genome FASTA, its index, its annotation)
registered by an Admin under Settings, References. A workflow's `form.references` in
`biffix.yaml` maps bundle keys to its parameters, so the launch form offers one dropdown instead
of a dozen paths. The run records the bundle and the exact files it used; editing a bundle later
does not change runs already launched.

## Costs

biffix estimates cost from each job's instance time at its instance type's on-demand or spot price,
plus its EBS volume, and adds the coordinator job. When AWS Batch restarts a job after losing its
host (a spot reclaim), the time on the lost host is priced too, at that host's price, and the run's
cost estimate (in the API, `cost.lost_usd`) says how much of it was lost that way. A job that ran on
hosts priced from different sources shows its price source as `mixed`. A run's cost grows while it
runs and settles when every job has ended; a job priced in part counts as both priced and pending
until all of it is priced. When biffix learns of a job's execution only from its end (AWS reported
no start for it, as for a job first described after it finished), the execution has no run time to
price, and the estimate leaves its time out. `biffix runs show` says how many executions that is
once a job of the run is priced or pending, and the run's cost panel once a job is priced (in the
API, `cost.start_unknown_executions`, on the run's cost); a run with neither says nothing of them.
The count leaves out an execution whose container never started (it had no run time), one that
already has a cost line, and one of a job priced as one line over its whole span, while that job
has its line or is pending (the line covers it). If AWS reports the start later, the execution stops being
counted and can be priced on a later reconcile tick. The **Usage** page (Expert view) sums estimated
cost over a period, grouped by month, workflow, submitter, instance type or project, and exports
CSV. These are estimates; your AWS bill is the authority.
