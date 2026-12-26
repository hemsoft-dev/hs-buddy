# CI feedback and tiered qualification

CI exposes two aggregate checks, `ci-feedback` and `ci-complete`, backed by a
fail-closed `scope` classifier (`scripts/ci-scope-policy.ts`).

- **Regular pull requests** run fast qualification: lint, typecheck, unit tests
  with coverage, mutation, Electron, IPC, Convex, browser E2E, Electron E2E,
  build, CRAP, Lighthouse, and React Doctor, plus Linux and Windows
  `package-smoke` when Electron packaging or runtime inputs change, and the
  reusable `rust-check` workflow (Ubuntu + Windows Rust format, clippy,
  workspace tests, `cargo-deny`, and/or standalone Python/Node/PowerShell smoke
  guards) whenever Rust, Cargo build inputs (`scripts/ralph-loops/**`,
  `perf/matching-fixture.json`, `public/icon.ico`, `package.json` version), or
  native-smoke/perf Python inputs change. Rust PRs run both `rust-source` and
  `smoke-guards` in parallel; smoke-only PRs run `smoke-guards` without
  compiling Rust (OCR/`ffmpeg` replay guards that depend on installed
  `tesseract`/`ffmpeg` binaries defer to the post-merge OS qualification
  workflows). Heavy Electron benchmarks,
  three-sample Windows Electron memory collection, and macOS `package-smoke`
  defer to `main`, nightly scheduled runs, manual `ci.yml` dispatches, merge
  groups, or PRs carrying the `full-qual` label. Full per-OS native packaging,
  sharded installed UI qualification, upgrade/rollback lifecycle, and
  cross-runtime probes (`terminal-transport`, `electron-rollback`,
  `credential-interop`) run independently on path-matched pushes to `main` in
  `native-windows.yml`, `native-linux.yml`, and `native-macos-arm.yml` (via
  `native-os-qualify.yml`). Intel macOS sharded qualification and four-OS
  paired performance run nightly and on manual dispatch in
  `.github/workflows/native-nightly.yml`. `.github/workflows/main-health.yml`
  tracks failed `push` and `schedule` runs on `main` across `CI`, `Native
  Windows`, `Native Linux`, `Native macOS ARM`, and `Native Nightly` by opening
  or updating one `main-red` issue per workflow and closing it automatically on
  recovery.
- **Triggering `full-qual` on an open PR:** `ci.yml` intentionally omits the
  `labeled` PR event so unrelated labels such as `model:*` never cancel or
  restart in-progress checks. Adding `full-qual` to an already-open PR takes
  effect on the next push, a workflow re-run (because `scope` fetches live PR
  labels), or `gh workflow run ci.yml --ref <branch>`.
- **Strict final gate:** `ci-complete` verifies that `scope` succeeded and
  accepts a `skipped` result only for jobs that `scope` explicitly marked
  `skip` (`benchmarks`, `test-electron-memory`, `package-smoke`,
  `package-smoke-macos`, and `rust-check`). On `main` pushes, zero skips are
  permitted across the Electron qualification jobs while `rust-check` skips
  because the per-OS native workflows (`native-windows.yml`,
  `native-linux.yml`, `native-macos-arm.yml`) own push-to-`main` native
  qualification. On nightly
  scheduled runs, manual `ci.yml` dispatches, `merge_group`, and `full-qual`
  PRs, zero skips are permitted across all jobs including `rust-check`.
- **Draft PRs with `full-qual`:** When memory qualification runs on a draft PR,
  `ci-memory-policy.ts` still defers sampling until ready for review; mark the
  PR ready to complete memory qualification before merge.

## Change selection

Only regular pull requests can defer heavy jobs or skip `package-smoke` and
memory qualification. Both classifiers compare the complete PR diff from its
merge base with `--no-renames` so moving a runtime file into a skipped folder
still includes the original path, and both fail closed to `run` on unknown
paths or empty diffs. Non-Electron paths such as `docs/`, `e2e/`, `rust/`,
`scripts/native-smoke/`, `Package.swift`, `playwright.config.ts`, root
Markdown docs, and version-only `package.json` bumps skip Electron packaging
and memory runs on regular PRs.

## Parallel memory samples

Three isolated Windows runners each package the same revision and collect one
fresh-profile sample. Each sample retains the five-minute warmup, five-second
settling delay, three navigation cycles, and all existing lifecycle scenarios.
Packaging happens once per runner, increasing setup cost in exchange for shorter
wall-clock time. Dependency and Electron download caches remain enabled.

Individual budget failures do not fail collection. Runtime errors still do.
The aggregate requires all three distinct samples from the current workflow SHA,
matching app and Electron versions and Windows image versions. It reuses the
existing median evaluator, preserving each profile's baseline-to-cleanup ratios.
Budgets remain 605 MiB total, 230 MiB renderer, and ten percent cleanup growth.
A noisy individual sample cannot replace or override the combined decision.

The result artifacts contain each sample and the combined median. Compare job and
step timings and sample variance with prior serial runs before claiming a measured
speedup. Shortening the warmup or changing budgets requires separate measurement
and baseline justification.

## Full coverage and releases

Pushes to `main`, manual dispatches, and merge groups always run full qualification.
A daily run at 07:23 UTC provides an additional backstop. GitHub can delay scheduled
runs, so a nightly success does not validate a different release candidate.

The release workflow listens only for a completed, successful `CI` run caused by a
`main` push. Before publishing, it verifies that the triggering run contains one
successful `ci-complete` job and its head SHA is still the live `main` SHA. A
package-version change is eligible; if its run was superseded, the next successful
same-version commit carries it forward until that version is published. Commits
no longer bump the version: a pull request runs `bun run bump` when its merge
should be released, and the release notes are generated from the titles of the
pull requests merged since the previous tag. The
workflow creates an owned annotated tag at the exact qualified SHA, creates a
CI-run-marked draft, and rechecks the exact tag object, draft ID, and live `main`
at the publication decision point. If the candidate is superseded before
publication, it removes only workflow-owned unpublished artifacts. Published or
unrelated tags and drafts are never moved, published, or deleted. Failed,
canceled, non-push, duplicate, and already superseded runs cannot publish a
release.

Releases [`v0.1.1159`](https://github.com/hemsoft-dev/hs-buddy/releases/tag/v0.1.1159)
and [`v0.1.1191`](https://github.com/hemsoft-dev/hs-buddy/releases/tag/v0.1.1191)
predate this gate and remain available as historical unqualified releases. Their
release notes warn that exact-SHA CI failed or was canceled. Do not use either as
evidence of a qualified build. HemSoft owns investigation of failed default-branch
or scheduled qualification before the next release.

Run the complete workflow manually with `gh workflow run ci.yml --ref <ref>` after
verifying the active GitHub identity. Merge queue triggers are supported here;
enabling a queue also requires checking every other required workflow's triggers.

## Local verification

```sh
bun x vitest run scripts/ci-memory-policy.test.ts scripts/ci-memory-workflow.test.ts perf/electron-memory-aggregate.test.ts perf/electron-memory.test.ts perf/electron-memory-model.test.ts
bun run perf:memory:electron --runs 3 --output electron-memory-result.json
```

The local command retains serial execution and enforces the same budgets. CI's
`--collect-only` option is for sample collection followed by mandatory aggregation;
it is not a successful memory qualification on its own.
