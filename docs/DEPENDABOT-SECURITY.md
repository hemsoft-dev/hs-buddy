# Dependabot security response

GitHub Dependabot alerts and security updates are enabled for this repository.
The weekly version-update jobs remain configured in `.github/dependabot.yml`,
and the required `Security Scanning / npm audit` check blocks high-severity
dependency vulnerabilities on pull requests and `main`.

## Ownership and intake

The `HemSoft` repository owner is responsible for every Dependabot alert. An
authorized maintainer reviews alerts in **Security > Dependabot alerts** or with
the repository alert API:

```bash
gh auth status # Confirm that HemSoft is the active account before continuing.
gh api --paginate --slurp --method GET \
  repos/hemsoft-dev/hs-buddy/dependabot/alerts -f state=open
```

On first review, assign the alert to `HemSoft`. Every high or critical alert
must also have a linked GitHub issue labeled `dependencies` and `risk:high` or
`risk:critical`. The issue records the alert number, GHSA identifier, affected
dependency path, owner, response deadline, and either the remediation plan or a
documented reason for dismissal. Do not copy private exploit details or secrets
into a public issue.

An alert cannot remain silently unowned. If GitHub cannot assign it, the linked
issue must name `HemSoft` as the owner and explain the assignment limitation.

## Response expectations

| Severity | Assign and open tracked work | Fix or documented mitigation |
| -------- | ---------------------------- | ---------------------------- |
| Critical | Same business day            | Within 72 hours              |
| High     | By the next business day     | Within 7 calendar days       |

If no patched version exists, the issue must document the temporary mitigation,
the residual risk, and the next review date within the same deadline. Medium and
low alerts are reviewed during the weekly dependency-maintenance pass.

## Remediation path

1. Confirm the advisory, affected manifest or lockfile path, severity, and
   reachable dependency path.
2. Use the Dependabot security-update pull request when it is correct. Otherwise,
   create a focused branch and pull request linked to the tracking issue.
3. Run `bun install --frozen-lockfile`, `bun audit --audit-level=high`, and the
   repository's required checks without weakening the audit policy.
4. Merge through the protected pull-request path after review and required
   checks pass.
5. Confirm GitHub closes the alert. Dismiss an alert only with a specific reason
   and a linked issue that records the evidence.

## Electron downloader compatibility patch

[Issue #746](https://github.com/hemsoft-dev/hs-buddy/issues/746) tracks the vulnerable
Electron download chain. The `@electron/get` override removes Got and its
vulnerable cache dependency. Its Fetch API requires Node.js 22.12+.

`patches/app-builder-lib@26.15.3.patch` adapts electron-builder's download call
without disabling audit checks. It initializes Fetch proxy support for uppercase
and lowercase `HTTP_PROXY` and `HTTPS_PROXY`, respects `NO_PROXY`, and converts
Got's request timeout to an abort signal. The default deadline remains ten
minutes per attempt and starts after acquiring the artifact lock. A supplied
Fetch signal combines with that deadline. Fetch server errors and transient
network errors retain the builder's retry policy.

Custom download configuration must use Fetch options. The patch rejects legacy
Got `agent` and `https` options instead of silently ignoring them. Use a Fetch
`dispatcher` for custom proxy or TLS configuration. This also applies to the
legacy `electronDownload.strictSSL: false` setting, which produces Got TLS
options. Standard downloads do not disable certificate verification.

`scripts/electron-downloader.test.ts` exercises the installed electron-builder
module against local HTTP and HTTPS origins through a CONNECT proxy. It checks
returned bytes, request headers, proxy bypass, in-flight caller cancellation,
lock contention, and server-error retries in isolated Node processes. The public
test-only certificate and key authenticate `buddy.invalid`; the child process
trusts that certificate without changing system trust or disabling TLS checks. Remove the override and patch together when electron-builder declares
and supports a secure Fetch-based downloader upstream, then rerun these probes
and the package-smoke matrix.

## Native Bun lockfile updates

`.github/dependabot.yml` configures `package-ecosystem: bun`, so Dependabot
updates the text-based `bun.lock` directly alongside `package.json` on each
pull request and CI verifies the result with `bun install --frozen-lockfile`.

The legacy `Dependabot Lockfile Fix` workflow (`dependabot-lockfile.yml`) was
retired after GitHub Actions began blocking `pull_request_target` by default on
public repositories on December 2, 2026, which caused every pull request to
record a zero-job `startup_failure` run. Do not reintroduce
`pull_request_target` workflows in this repository.

## Safe tabletop verification

The high-severity `fast-uri` advisory
[GHSA-5jgf-p345-68v8](https://github.com/advisories/GHSA-5jgf-p345-68v8)
is the repository's no-risk tabletop case. [Issue #633](https://github.com/hemsoft-dev/hs-buddy/issues/633)
recorded the advisory, affected dependency range, owner-visible risk, and
verification plan. [Pull request #638](https://github.com/hemsoft-dev/hs-buddy/pull/638)
updated the dependency graph and passed the security gate before merge.

Dependabot alerts were disabled when that advisory was published, so this is a
tabletop of the newly documented intake path rather than a historical Dependabot
notification. It exercises advisory intake, tracked ownership, remediation,
review, and closure without adding a vulnerable dependency to `main`.

## Setting verification

```bash
# Expect HTTP 204.
gh auth status # Confirm that HemSoft is the active account before continuing.
gh api -i --method GET repos/hemsoft-dev/hs-buddy/vulnerability-alerts

# Expect {"enabled":true,"paused":false}.
gh auth status # Confirm that HemSoft is the active account before continuing.
gh api --method GET repos/hemsoft-dev/hs-buddy/automated-security-fixes

# Expect one array containing every page, including an empty page when no
# alerts are open.
gh auth status # Confirm that HemSoft is the active account before continuing.
gh api --paginate --slurp --method GET \
  repos/hemsoft-dev/hs-buddy/dependabot/alerts -f state=open

# Expect no high-severity advisories and exit code 0.
bun audit --audit-level=high
```
