# Benchmark qualification gate

CI calls `.github/workflows/benchmarks.yml` on `main` pushes, merge groups,
scheduled runs, manual dispatches, and pull requests carrying the `full-qual`
label (applied on PR creation, next push, workflow re-run, or manual
`gh workflow run ci.yml --ref <branch>`). Regular pull requests defer
`benchmarks` through `scripts/ci-scope-policy.ts`, and `ci-complete` accepts
`skipped` only when `scope` explicitly deferred it. On `main` pushes and
scheduled runs, `.github/workflows/benchmarks.yml` resolves the most recent
successful `main` push CI run SHA (`BENCH_BASELINE_SHA`) so skipped
intermediate commits are included in the compared diff, except when a harness
or toolchain change in that diff forces advisory mode.

## Scope and advisory decisions

When `benchmarks.yml` runs, `scripts/bench-policy.ts` classifies the diff
before dependency installation or measurements:

- Runtime changes under `src`, `electron`, `convex`, `shared`, or `perf`, lockfile
  changes, dependency changes, and CI wiring changes run a blocking comparison.
- Documentation and ordinary test-only changes succeed with an explicit skip
  reason. A package version bump does not change dependency or harness policy.
- Benchmark definitions, benchmark scripts/configuration, setup fixtures, and
  toolchain changes run an advisory comparison. The summary and `bench-policy.json`
  list the exact paths or package fields responsible. Changing an ordinary
  production dependency remains blocking.

An advisory comparison records measured regressions without failing the job.
An unavailable baseline dependency installation is also explicitly reported
for advisory changes. Other execution failures and incomplete measurement files
fail qualification, so missing evidence cannot silently pass.
Reported relative margins of error at or above 100% are unusable and fail
qualification. Advisory runs with no matching benchmark identities retain both
measured revisions and explicitly report that comparison is unavailable.
An initial revision without a parent records advisory trend measurements.

## Measurements and decision

The workflow separates policy classification, parallel round sampling, and
final qualification into three jobs:

1. `policy` resolves the baseline SHA and runs `scripts/bench-policy.ts` before
   any dependency installation.
2. `benchmark-samples` fans out rounds `1`, `2`, and `3` in parallel on
   GitHub-hosted Ubuntu runners with Node 24.12.0 and Bun 1.4.2. Within each
   round, base and candidate run back-to-back on the exact same runner, each
   installing its own frozen dependencies. Results cached from another runner
   are never used as a round's baseline.
3. `benchmarks` downloads `bench-policy.json` and all three round artifacts,
   runs `scripts/bench-qualify.ts`, and uploads the combined `bench-results`
   artifact.

The three parallel rounds preserve the alternating revision order:

1. Round 1: base, candidate.
2. Round 2: candidate, base.
3. Round 3: base, candidate.

`bench-qualify.ts` requires three compatible, nonempty samples per revision,
retains per-benchmark medians in `bench-baseline.json` and `bench-results.json`
via `bench-median.ts`, and qualifies each benchmark using the **median of the
three same-runner paired ratios** (`candidate_i / baseline_i`) so runner-to-runner
CPU speed variance across the three parallel runners cancels out. The established
CI threshold remains a throughput drop **greater than 20%**. Qualification
additionally requires nonoverlapping reported uncertainty bounds in the majority
of paired rounds: duration-relative RME is converted to reciprocal throughput
bounds before comparison. Some benchmarks settle at different speeds in different
processes; for example, `JSON.stringify (cache write) > 1000 entries` has measured
about 540 or about 720 ops/s per process on identical code. A three-run median
reports whichever speed two runs hit. A drop that crosses the threshold is
therefore treated as that noise only when all three of these hold:

1. The baseline itself produced the candidate's median speed: the candidate
   median's upper bound reaches the slowest baseline sample's lower bound.
2. Every sample of both revisions stays within a **1.5x** spread. A wider spread
   indicates an outlier, so one extreme sample on either revision can neither
   fail the gate nor hide a slowdown.
3. The geometric means of the three samples differ by no more than the
   threshold. They average speed noise out, while every sample of a real
   slowdown shifts.

These bounds do not account for every source of runner variance; interleaving,
same-runner pairing within each round, and medians reduce order effects and
single-sample noise. The local performance skill's five-run,
5% baseline checks remain a separate, stricter investigation procedure.

Each sampling round has a **20-minute timeout**, including setup, both revision
installs, two benchmark invocations (baseline and candidate), and round upload;
`policy` and `benchmarks` each have a 10-minute timeout. Benchmark CLI calls
use `--run` to disable watch mode. Timeouts fail the required gate. The Vitest 5
migration retains Tinybench 6's full 1,000 ms measurement window. Representative
sequential qualification run
[37280369901](https://github.com/hemsoft-dev/hs-buddy/actions/runs/37280369901)
completed six sequential invocations in 29m09s (~9 minutes per two-invocation
round). The 20-minute per-round budget covers one paired round plus setup and
upload while preserving all three pairs, the measurement window, regression
threshold, and uncertainty qualification.

Benchmark qualification is separate from fast lint, typecheck, and review
feedback. Migration CI run
[34451422759](https://github.com/hemsoft-dev/hs-buddy/actions/runs/34451422759)
proved that the former 15-minute limit expired during the fifth sample.
Record the hosted job duration when changing
sample count or benchmark definitions; do not silently increase the budget.

## Evidence and reproduction

For completed comparison runs, the `bench-results` artifact retains policy, all
six samples, both median files, and `bench-summary.md` for 30 days. The same
comparison is printed in the job log and Actions step summary, including the
advisory reason when applicable. Skip-mode runs retain the policy file only;
advisory baseline-install failures retain policy and an unavailable summary.
Intermediate `bench-policy` and `bench-samples-round-*` artifacts expire after
1 day; to collect fresh samples after a qualification failure, re-run all jobs
(or the sampling matrix) rather than only failed jobs, because re-running only
`benchmarks` re-evaluates the stored round artifacts.

- Run `bun run test -- scripts/bench-policy.test.ts scripts/bench-qualify.test.ts
scripts/benchmarks-workflow.test.ts scripts/ci-memory-workflow.test.ts` to check
  path classification, version-only skips, sample cardinality, thresholds,
  uncertainty handling, and aggregate failure handling.
- Run `bun scripts/bench-json.ts --directory <revision> --output <sample.json>`
  from the candidate checkout to collect either Vitest 4 or Vitest 5 output.
  Name samples `bench-baseline-run-1.json` through `-3.json` and
  `bench-results-run-1.json` through `-3.json` in the comparison directory.
- Save `bench-policy.json` with `mode` (`enforce` or `advisory`) and nonempty
  `reasons`, then run the absolute path to `scripts/bench-qualify.ts` with Bun
  from that directory. A measured regression in enforce mode exits 1.
- For a hosted failure proof, temporarily slow a benchmarked production
  function and verify the benchmark job and `ci-complete` fail. Remove the
  slowdown and require passing CI before merge. If the same PR changes the
  harness, explicitly record any temporary enforce-mode override used for this
  proof and remove it before final review.

## Initial hosted failure proof

[PR #669](https://github.com/hemsoft-dev/hs-buddy/pull/669), implementing
[issue #655](https://github.com/hemsoft-dev/hs-buddy/issues/655), measured the controlled
slowdown in [CI run 34000524452](https://github.com/hemsoft-dev/hs-buddy/actions/runs/34000524452).
Its benchmark job completed in 14m 4s, within the 15-minute budget. All four
projection benchmarks regressed by 99.9%; no other benchmark failed. The
199,119-byte artifact retained all six samples, policy, medians, and summary.
`ci-complete` failed with benchmarks as its only failed dependency. The temporary
slowdown and enforce override were removed after this proof. The pull request
records final no-regression CI evidence before merge.
