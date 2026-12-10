# TokenOwl Versioning Policy

This is the single authoritative document for TokenOwl's release versioning.
`AGENTS.md` and `CONTRIBUTING.md` carry only a short summary and link here; the
machine-checked rules live in `scripts/version-policy.mjs` and its test suite.
When a rule changes, update this document, the script, and the tests together.

TokenOwl is in the `1.x` stable line and follows **strict Semantic Versioning
2.0.0**. Stable releases use `MAJOR.MINOR.PATCH`; the release tag adds a `v`
prefix (`v1.5.1`) while the application version field does not (`1.5.1`).

## 1. Single source of truth

| File | Role | Rule |
| --- | --- | --- |
| `apps/desktop/package.json` | The only application version | Edit this by hand, and only in a release-prep PR |
| `apps/desktop/src-tauri/tauri.conf.json` | Tauri config | `version` must stay exactly `"../package.json"` |
| `apps/desktop/src-tauri/Cargo.toml` | Rust crate | `[package].version` must equal `package.json` |
| `apps/desktop/src-tauri/Cargo.lock` | Rust lockfile | The `tokenowl` `[[package]]` version must equal `package.json` |
| `CHANGELOG.md` | Keep a Changelog | Keep `[Unreleased]`; archive it per real release |

`node scripts/version-policy.mjs check` verifies all four mirrors and the Tauri
reference. Cargo.lock is generated: after changing `Cargo.toml`, prefer a Cargo
tool to refresh it rather than a hand edit.

## 2. What each bump means

### PATCH — backward-compatible fixes and maintenance

- Bug, crash, wrong-state or existing-behavior fixes
- Security fixes
- Performance, memory, CPU, startup or resource-use improvements
- Interaction, accessibility and reliability polish that adds no new capability
- Backward-compatible dependency updates, internal refactors, test/build upkeep
- Fixes to existing provider adapters, quota parsing, history or notifications

`1.5.0 -> 1.5.1`, `1.5.9 -> 1.5.10`. A large or many-layered fix is still a
PATCH.

### MINOR — backward-compatible new capability

- A new AI provider or provider variant
- A new usage data source or collection capability
- New notification conditions/actions or account-management capability
- New optional settings, analytics dimensions, charts or exports
- Backward-compatible extensions to community provider manifests
- New optional workflows or user-visible entry points
- A substantial extension that lets users do something they could not before

`1.5.0 -> 1.6.0`. Any genuine, backward-compatible new user capability is a
MINOR — never squeeze a new feature into a PATCH to keep the number small.

### MAJOR — breaking a supported external contract

- Community provider manifest format changes that cannot read old manifests
- Import/export format changes that cannot read old files
- External integrations, CLI, plugins or public interfaces that force callers to change
- Supported data formats that cannot migrate automatically and reliably, or broken settings/workflows
- Removing or changing a promised capability so existing workflows break

`1.9.0 -> 2.0.0`. A MAJOR PR must describe the affected contract, the migration
plan, the backup strategy and the user impact, and needs explicit maintainer
approval.

**Not automatically MAJOR:** SQLite schema changes that migrate automatically,
reliably and losslessly; internal IPC/Rust module changes that ship with the app
and are not a separately promised external API; refactors, major dependency
upgrades, or large diffs.

### Quick decision table

| Release content | Level |
| --- | --- |
| Bug, security, stability, performance fix | PATCH |
| Compatibility polish to existing behavior | PATCH |
| Compatible dependency upgrade, internal refactor | PATCH |
| New AI provider / data source | MINOR |
| New user feature or optional capability | MINOR |
| New backward-compatible community-manifest capability | MINOR |
| Breaking a supported external format or interface | MAJOR |
| Data/user-config change that cannot migrate automatically | MAJOR (needs migration review) |

Mixed content takes the highest level: `MAJOR > MINOR > PATCH > NONE`.

## 3. Computing the next version

Versions advance relative to the **latest stable tag**. A stable tag matches
`vMAJOR.MINOR.PATCH` exactly; prerelease tags, malformed tags and non-stable
tags do not participate. Ordering is by numeric tuple, never by string sort,
timestamp or Releases API order.

With the latest stable version `A.B.C`, the only legal next version is:

| Type | Next version |
| --- | --- |
| PATCH | `A.B.(C+1)` |
| MINOR | `A.(B+1).0` |
| MAJOR | `(A+1).0.0` |

```text
1.5.0 -> 1.5.1     legal PATCH
1.5.0 -> 1.6.0     legal MINOR
1.5.0 -> 2.0.0     legal MAJOR (needs approval)
1.5.0 -> 1.7.0     rejected: skips 1.6.0
1.5.0 -> 1.6.1     rejected: MINOR must reset PATCH to 0
1.5.0 -> 1.5.2     rejected: skips 1.5.1
1.5.9 -> 1.5.10    legal PATCH
```

There is no cap on PATCH digits: `1.5.10`, `1.5.25`, `1.5.100` are all legal.

## 4. PR release-intent labels

Every PR must carry **exactly one** `release:*` label. Create these four labels
in the repository settings:

| Label | Meaning | When |
| --- | --- | --- |
| `release:none` | No user-visible behavior or contract change | Docs, pure tests, CI, dev tooling, no-behavior upkeep |
| `release:patch` | Backward-compatible fix and maintenance | Bug, security, performance, existing-behavior polish |
| `release:minor` | Backward-compatible new capability | Provider, feature, data source, optional capability |
| `release:major` | Breaking a supported external contract | Manifest / import-export / external interface break |

The label name is the script interface. A missing label, two or more labels, or
an unknown `release:*` label fails CI.

### Matching labels to version changes

| Base -> PR head | Required |
| --- | --- |
| Version unchanged | Any one label, chosen by content |
| `1.5.0 -> 1.5.1` | `release:patch` |
| `1.5.0 -> 1.6.0` | `release:minor` |
| `1.5.0 -> 2.0.0` | `release:major` |
| `1.5.0 -> 1.7.0` | rejected: skip |
| `1.5.0 -> 1.6.1` | rejected: MINOR without PATCH reset |
| Any version change + `release:none` | rejected |
| Version delta mismatched with label | rejected |

Normal feature/fix/docs PRs do **not** bump the version; the label lets a
maintainer aggregate intent since the last release. A dedicated release-prep PR
is the only PR that changes the version, and its label must match the exact
numeric delta.

## 5. Release procedure

1. Collect the `release:*` labels of every merged PR since the last stable tag.
2. Take the highest level (`MAJOR > MINOR > PATCH > NONE`).
3. A maintainer confirms the level and opens a release-prep PR that changes
   `package.json`, `Cargo.toml`, `Cargo.lock` and archives `CHANGELOG.md`.
4. The release-prep PR's label must match the numeric change.
5. Tag the merged commit `vX.Y.Z`; the Release workflow re-verifies the tag is
   the legal next step before building.

Compute the next version without editing anything:

```bash
node scripts/version-policy.mjs next patch   # prints e.g. 1.5.1
node scripts/version-policy.mjs next minor
node scripts/version-policy.mjs next major
```

Only `release:patch` / `release:none` content → PATCH; `release:minor` with no
`release:major` → MINOR; `release:major` → MAJOR with maintainer approval; only
`release:none` usually needs no release at all.

## 6. Release CI preflight

`release.yml` runs an independent `preflight` job before the build matrix. It
reads the full tag history and verifies, using `node scripts/version-policy.mjs
validate-release --tag <tag>`:

1. The tag is a stable `vX.Y.Z`.
2. The tag equals the application version.
3. All version mirrors agree and Tauri still references `../package.json`.
4. The tag exists and points at the workflow commit.
5. `origin/main` contains the tag commit.
6. The previous stable tag commit is an ancestor of the tag commit.
7. The tag is exactly one PATCH, MINOR or MAJOR step after the previous stable tag.
8. Skips, replays, backports and wrong field resets are rejected.
9. Prerelease tags never enter the stable release workflow.

PR-stage checks validate the release-prep PR's label and delta; release-stage
checks validate tag history and continuity. They are complementary, not
substitutes.

## 7. Pre-releases

This policy has **no** alpha/beta/rc channel. The stable `release.yml` accepts
only `vX.Y.Z`. If prereleases are ever added, they need a separate workflow, a
separate QA download channel, and an explicit GitHub Pre-release that never
overwrites the Latest Stable release or the stable updater feed.

## 8. Common CI rejections

- Missing, duplicate, or unknown `release:*` label.
- Version-prep PR whose label does not match the numeric bump.
- Skipped or non-zeroed version step (`1.5.0 -> 1.5.2`, `1.5.0 -> 1.6.1`).
- A normal PR that bumps only `Cargo.toml` / `Cargo.lock` or changes the Tauri
  reference to a literal version.
- A release tag that is not the newest stable version, is not on `main`, or is
  not a single legal step after the previous stable tag.
- A prerelease tag reaching the stable release workflow.

## 9. Maintenance

Rules are enforced by `scripts/version-policy.mjs`; its tests run with:

```bash
node --test scripts/version-policy.test.mjs
```

`ci-version.yml` runs `check`, the policy tests, and (on PRs) `validate-pr`.
Change a rule only by updating this document, the script, and the tests in the
same PR.
