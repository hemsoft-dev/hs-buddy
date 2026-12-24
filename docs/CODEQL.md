# CodeQL scanning

GitHub CodeQL advanced setup analyzes this repository through
`.github/workflows/codeql.yml` and `scripts/codeql-scope.ts`.

## Configuration

The repository uses:

- advanced setup (`.github/workflows/codeql.yml`), with default setup disabled;
- `github/codeql-action` pinned to commit SHAs, with `security-events: write`
  restricted to the `analyze` job (`scope` is read-only);
- the `security-extended` query suite;
- `build-mode: none` for `actions`, `javascript-typescript`, `python`, and `rust`,
  and `build-mode: autobuild` on `macos-15` for `swift` test helpers; and
- pull-request, `main` push, merge-group, manual dispatch, and weekly Monday
  scheduled triggers (with no workflow-level `paths:` filters so merge
  protection always receives results).

### Language scoping

| Event | Languages scanned |
| --- | --- |
| Regular PR | `actions`, `javascript-typescript`, `python`, plus `rust` when `rust/**` changes (or on empty diff), plus `swift` when `Package.swift` or `*.swift` changes |
| `main` push or merge group | `actions`, `javascript-typescript`, `python`, `rust`, plus `swift` when Swift files change |
| Weekly schedule or manual dispatch | All five languages including `swift` |

The repository's only Swift files are macOS smoke-test helpers under
`scripts/native-smoke/` and `Package.swift`, so scanning Swift on Swift edits
and weekly schedules avoids adding a 15-minute macOS build to unrelated pull
requests. No repository-owned path or query is excluded. CodeQL omits
dependency directories such as `node_modules/` by default. Untracked build,
coverage, Aspire SDK, release, and test-result output is absent from the Git
checkout and therefore absent from analysis.

Do not add a path exclusion merely to remove an alert. Exclude a path only when
the repository does not own it or another tracked source deterministically
generates it. Record that reason here in the same pull request.

## Merge protection

The active default-branch ruleset requires CodeQL results for each proposed
change. Its `code_scanning` rule uses these thresholds:

| Result              | Blocking threshold |
| ------------------- | ------------------ |
| Security alerts     | High or higher     |
| Non-security alerts | None               |

The rule also blocks while the required analysis is missing or still running.
The existing `ci-complete` and `npm audit` required checks remain independent
merge gates.

## Ownership and triage

`HemSoft` owns every code-scanning alert. An authorized maintainer reviews the
repository's **Security > Code scanning** view or the paginated alerts API.
Every high or critical alert must have an assignee and linked tracked work by
the next business day. Critical alerts need a fix or documented mitigation
within 72 hours; high alerts need one within seven calendar days.

Dismiss an alert only after checking its current instance and data flow. Use
GitHub's narrowest applicable reason:

- `false positive` when the reported source, sink, or flow cannot occur;
- `used in tests` only when the entire finding is confined to test or benchmark
  code and cannot ship or process sensitive data; or
- `won't fix` only when a linked issue records the accepted risk, owner, and
  review date.

Every dismissal comment must name the relevant trust boundary or test-only
constraint. Never dismiss an alert because a fix is inconvenient, and never
use a path exclusion or query change as a substitute for triage.

The 15 findings from the first analysis are tracked in
[issue #661](https://github.com/hemsoft-dev/hs-buddy/issues/661). Merge protection
was enabled only after that issue recorded every baseline alert.

## Enforcement proof

Pull request
[#662](https://github.com/hemsoft-dev/hs-buddy/pull/662) tested the rule with a
disposable command-injection fixture on its initial head, `73db8108`. CodeQL
analysis `1728778633` reported critical alert `#16`
(`js/command-line-injection`), the ruleset emitted a failing required `CodeQL`
check, and GitHub reported the pull request as blocked. The fixture was then
removed; it is not part of the final change.

## Verification

Before every GitHub CLI operation, confirm that `HemSoft` is the active account.

```bash
gh auth status
gh api repos/hemsoft-dev/hs-buddy/code-scanning/default-setup

gh auth status
gh api --method GET repos/hemsoft-dev/hs-buddy/code-scanning/analyses \
  --jq '.[0] | {ref,commit_sha,tool,error}'

gh auth status
gh api --paginate --slurp --method GET \
  repos/hemsoft-dev/hs-buddy/code-scanning/alerts -f state=open

gh auth status
gh api repos/hemsoft-dev/hs-buddy/rulesets/15947577 \
  --jq '.rules[] | select(.type == "code_scanning")'
```

Expect default setup in the `not-configured` state (advanced setup active via
`.github/workflows/codeql.yml`), successful current default-branch analyses,
an alert array, and a CodeQL rule whose security alert threshold is
`high_or_higher`.
