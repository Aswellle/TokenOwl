#!/usr/bin/env node
// TokenOwl version-policy enforcement.
//
// The rules this script enforces are defined in VERSIONING.md. Pure policy
// functions are exported so scripts/version-policy.test.mjs can exercise them
// without Git or the filesystem; all Git and file IO lives in the CLI section
// at the bottom and is kept deliberately thin.
//
// Commands:
//   node scripts/version-policy.mjs check
//   node scripts/version-policy.mjs next <patch|minor|major>
//   node scripts/version-policy.mjs validate-pr --base <sha> --head <sha> [--labels '["release:patch"]']
//   node scripts/version-policy.mjs validate-release --tag v1.5.1
//
// Exit code 0 means the rule holds; any violation or bad input exits non-zero
// and prints the specific version, tag, file or rule that failed.

import { spawnSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

export const RELEASE_LABELS = ["release:none", "release:patch", "release:minor", "release:major"];
export const BUMP_LABELS = { patch: "release:patch", minor: "release:minor", major: "release:major" };
export const BUMP_TYPES = ["patch", "minor", "major"];

// Stable SemVer: no leading zeros, no prerelease, no build metadata, no "v".
const VERSION_RE = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/;
const STABLE_TAG_RE = /^v(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/;

export const VERSION_FILE_PATHS = {
  packageJson: "apps/desktop/package.json",
  tauriConf: "apps/desktop/src-tauri/tauri.conf.json",
  cargoToml: "apps/desktop/src-tauri/Cargo.toml",
  cargoLock: "apps/desktop/src-tauri/Cargo.lock",
};

export class VersionPolicyError extends Error {}

// ---------------------------------------------------------------------------
// SemVer primitives
// ---------------------------------------------------------------------------

export function isStableVersion(input) {
  return typeof input === "string" && VERSION_RE.test(input);
}

export function parseVersion(input) {
  if (!isStableVersion(input)) {
    throw new VersionPolicyError(
      `invalid stable version "${input}" (expected MAJOR.MINOR.PATCH without a "v" prefix, leading zeros, prerelease or build metadata)`,
    );
  }
  const [, major, minor, patch] = VERSION_RE.exec(input);
  return { major: Number(major), minor: Number(minor), patch: Number(patch) };
}

export function formatVersion({ major, minor, patch }) {
  return `${major}.${minor}.${patch}`;
}

export function compareVersions(a, b) {
  const av = typeof a === "string" ? parseVersion(a) : a;
  const bv = typeof b === "string" ? parseVersion(b) : b;
  for (const key of ["major", "minor", "patch"]) {
    if (av[key] !== bv[key]) return av[key] < bv[key] ? -1 : 1;
  }
  return 0;
}

export function isStableTag(tag) {
  return typeof tag === "string" && STABLE_TAG_RE.test(tag);
}

export function parseStableTag(tag) {
  if (!isStableTag(tag)) {
    throw new VersionPolicyError(`"${tag}" is not a stable release tag (expected vMAJOR.MINOR.PATCH)`);
  }
  const [, major, minor, patch] = STABLE_TAG_RE.exec(tag);
  return {
    raw: tag,
    version: `${major}.${minor}.${patch}`,
    parts: { major: Number(major), minor: Number(minor), patch: Number(patch) },
  };
}

export function sortStableTags(tags) {
  return tags
    .filter(isStableTag)
    .map(parseStableTag)
    .sort((a, b) => compareVersions(a.parts, b.parts));
}

export function latestStableTag(tags, { exclude } = {}) {
  const sorted = sortStableTags(tags).filter((t) => (exclude ? t.version !== exclude : true));
  return sorted.length > 0 ? sorted[sorted.length - 1] : null;
}

export function nextVersion(current, type) {
  const { major, minor, patch } = typeof current === "string" ? parseVersion(current) : current;
  switch (type) {
    case "patch":
      return `${major}.${minor}.${patch + 1}`;
    case "minor":
      return `${major}.${minor + 1}.0`;
    case "major":
      return `${major + 1}.0.0`;
    default:
      throw new VersionPolicyError(`unknown bump type "${type}" (expected patch, minor or major)`);
  }
}

// Returns "patch" | "minor" | "major" for a single legal step, otherwise null
// (covers skips, non-zeroed fields, backports and repeats).
export function classifyBump(from, to) {
  const a = typeof from === "string" ? parseVersion(from) : from;
  const b = typeof to === "string" ? parseVersion(to) : to;
  if (compareVersions(a, b) >= 0) return null;
  if (b.major === a.major && b.minor === a.minor && b.patch === a.patch + 1) return "patch";
  if (b.major === a.major && b.minor === a.minor + 1 && b.patch === 0) return "minor";
  if (b.major === a.major + 1 && b.minor === 0 && b.patch === 0) return "major";
  return null;
}

// ---------------------------------------------------------------------------
// Version-file parsing and mirror validation
// ---------------------------------------------------------------------------

// Parse only the [package] table of Cargo.toml, so dependency versions never
// leak into the application-version check.
export function parseCargoPackage(text) {
  const pkg = {};
  let section = null;
  for (const raw of text.split(/\r?\n/)) {
    const line = raw.trim();
    if (line === "" || line.startsWith("#")) continue;
    const header = /^\[([^\]]+)\]$/.exec(line);
    if (header) {
      section = header[1].trim();
      continue;
    }
    if (section !== "package") continue;
    const kv = /^([A-Za-z0-9_-]+)\s*=\s*"([^"]*)"\s*(?:#.*)?$/.exec(line);
    if (kv) pkg[kv[1]] = kv[2];
  }
  return pkg;
}

// Parse Cargo.lock into [[package]] tables. Only name/version (and whatever
// else appears as `key = "value"`) are captured; dependency arrays are ignored.
export function parseCargoLock(text) {
  const packages = [];
  let current = null;
  for (const raw of text.split(/\r?\n/)) {
    const line = raw.trim();
    if (line === "[[package]]") {
      current = {};
      packages.push(current);
      continue;
    }
    if (/^\[\[?[^\]]+\]\]?$/.test(line)) {
      current = null;
      continue;
    }
    if (current === null) continue;
    const kv = /^([A-Za-z0-9_-]+)\s*=\s*"([^"]*)"\s*(?:#.*)?$/.exec(line);
    if (kv) current[kv[1]] = kv[2];
  }
  return packages;
}

// Validate the four version mirrors. `files` holds raw file contents keyed by
// VERSION_FILE_PATHS keys. Returns { ok, version, fields, errors }.
export function extractVersionFields(files) {
  const errors = [];
  const fields = { packageVersion: null, tauriRef: null, cargoTomlVersion: null, cargoLockVersion: null };

  try {
    const pkg = JSON.parse(files.packageJson);
    if (typeof pkg.version !== "string") throw new Error('missing string "version"');
    parseVersion(pkg.version);
    fields.packageVersion = pkg.version;
  } catch (err) {
    errors.push(`${VERSION_FILE_PATHS.packageJson}: ${err.message}`);
  }

  try {
    const conf = JSON.parse(files.tauriConf);
    fields.tauriRef = conf.version ?? null;
    if (conf.version !== "../package.json") {
      errors.push(
        `${VERSION_FILE_PATHS.tauriConf}: "version" must be exactly "../package.json" (found ${JSON.stringify(conf.version)})`,
      );
    }
  } catch (err) {
    errors.push(`${VERSION_FILE_PATHS.tauriConf}: ${err.message}`);
  }

  try {
    const pkg = parseCargoPackage(files.cargoToml);
    if (pkg.name !== "tokenowl") {
      errors.push(`${VERSION_FILE_PATHS.cargoToml}: [package].name must be "tokenowl" (found ${JSON.stringify(pkg.name)})`);
    }
    fields.cargoTomlVersion = pkg.version ?? null;
    if (typeof pkg.version !== "string") {
      errors.push(`${VERSION_FILE_PATHS.cargoToml}: [package].version is missing`);
    } else {
      parseVersion(pkg.version);
    }
  } catch (err) {
    errors.push(`${VERSION_FILE_PATHS.cargoToml}: ${err.message}`);
  }

  try {
    const blocks = parseCargoLock(files.cargoLock).filter((p) => p.name === "tokenowl");
    if (blocks.length === 0) {
      errors.push(`${VERSION_FILE_PATHS.cargoLock}: no [[package]] entry named "tokenowl"`);
    } else if (blocks.length > 1) {
      errors.push(`${VERSION_FILE_PATHS.cargoLock}: ${blocks.length} [[package]] entries named "tokenowl" (ambiguous)`);
    } else {
      fields.cargoLockVersion = blocks[0].version ?? null;
      if (typeof blocks[0].version !== "string") {
        errors.push(`${VERSION_FILE_PATHS.cargoLock}: tokenowl package has no version`);
      } else {
        parseVersion(blocks[0].version);
      }
    }
  } catch (err) {
    errors.push(`${VERSION_FILE_PATHS.cargoLock}: ${err.message}`);
  }

  const version = fields.packageVersion;
  if (version) {
    if (fields.cargoTomlVersion !== null && fields.cargoTomlVersion !== version) {
      errors.push(`${VERSION_FILE_PATHS.cargoToml}: [package].version ${fields.cargoTomlVersion} != ${version} (package.json)`);
    }
    if (fields.cargoLockVersion !== null && fields.cargoLockVersion !== version) {
      errors.push(`${VERSION_FILE_PATHS.cargoLock}: tokenowl version ${fields.cargoLockVersion} != ${version} (package.json)`);
    }
  }

  return { ok: errors.length === 0, version, fields, errors };
}

// ---------------------------------------------------------------------------
// PR intent evaluation (pure)
// ---------------------------------------------------------------------------

// `baseMirror` and `headMirror` are extractVersionFields() results for the PR
// base and head trees. `labels` is the PR's full label-name list.
export function evaluatePullRequest({ labels, baseMirror, headMirror }) {
  const errors = [];
  const warnings = [];

  const releaseLabels = labels.filter((l) => l.startsWith("release:"));
  if (releaseLabels.length === 0) {
    errors.push(`pull request is missing a release:* label (exactly one of ${RELEASE_LABELS.join(", ")})`);
  } else if (releaseLabels.length > 1) {
    errors.push(`pull request has ${releaseLabels.length} release:* labels (${releaseLabels.join(", ")}); exactly one is required`);
  } else if (!RELEASE_LABELS.includes(releaseLabels[0])) {
    errors.push(`unknown release label "${releaseLabels[0]}" (allowed: ${RELEASE_LABELS.join(", ")})`);
  }
  const label = releaseLabels.length === 1 ? releaseLabels[0] : null;

  if (!headMirror.ok) errors.push(...headMirror.errors);
  if (!baseMirror.fields.packageVersion) {
    errors.push(`${VERSION_FILE_PATHS.packageJson} at the PR base: could not read a valid version`);
  }

  const baseVersion = baseMirror.fields.packageVersion;
  const headVersion = headMirror.version;
  if (!baseVersion || !headVersion) return { ok: false, errors, warnings };

  if (headVersion === baseVersion) {
    // Normal PR: version untouched. The numeric mirrors must not drift on
    // their own; the Tauri reference is enforced to be "../package.json" on
    // the head tree by the mirror check above, so it needs no drift check.
    for (const [field, path] of [
      ["cargoTomlVersion", VERSION_FILE_PATHS.cargoToml],
      ["cargoLockVersion", VERSION_FILE_PATHS.cargoLock],
    ]) {
      const before = baseMirror.fields[field];
      const after = headMirror.fields[field];
      if (before !== null && after !== null && before !== after) {
        errors.push(`${path}: changed ${before} -> ${after} without changing the application version`);
      }
    }
  } else {
    // Version-prep PR: exactly one legal step, and the label must match.
    if (label === "release:none") {
      errors.push(`release:none pull requests must not change the application version (${baseVersion} -> ${headVersion})`);
    }
    const bump = classifyBump(baseVersion, headVersion);
    if (!bump) {
      errors.push(
        `illegal version change ${baseVersion} -> ${headVersion}; the only legal next versions are ` +
          `${nextVersion(baseVersion, "patch")} (patch), ${nextVersion(baseVersion, "minor")} (minor), ` +
          `${nextVersion(baseVersion, "major")} (major)`,
      );
    } else if (label !== null && label !== BUMP_LABELS[bump]) {
      errors.push(
        `version change ${baseVersion} -> ${headVersion} is a ${bump.toUpperCase()} bump but the PR is labeled ${label} ` +
          `(expected ${BUMP_LABELS[bump]})`,
      );
    } else if (bump === "major") {
      warnings.push(
        `release:major (${baseVersion} -> ${headVersion}) requires a maintainer to confirm the breaking-change description, ` +
          `migration notes and explicit approval before release`,
      );
    }
  }

  return { ok: errors.length === 0, errors, warnings };
}

// ---------------------------------------------------------------------------
// Release evaluation (pure; Git ancestry is checked separately in the CLI)
// ---------------------------------------------------------------------------

export function evaluateRelease({ tag, tags, packageVersion, mirror }) {
  const errors = [];
  const warnings = [];

  let candidate;
  try {
    candidate = parseStableTag(tag);
  } catch (err) {
    return { ok: false, errors: [err.message], warnings, candidate: null, previous: null, bump: null };
  }

  const stable = sortStableTags(tags);

  // Same version must never be claimed by two stable tags.
  const byVersion = new Map();
  for (const t of stable) {
    if (!byVersion.has(t.version)) byVersion.set(t.version, []);
    byVersion.get(t.version).push(t.raw);
  }
  for (const [version, names] of byVersion) {
    if (names.length > 1) {
      errors.push(`stable version ${version} is claimed by multiple tags: ${names.join(", ")}`);
    }
  }

  if (!byVersion.has(candidate.version)) {
    errors.push(`tag ${tag} does not exist in the repository`);
  }

  const highest = stable.length > 0 ? stable[stable.length - 1] : null;
  if (highest && compareVersions(highest.parts, candidate.parts) !== 0) {
    errors.push(
      `tag ${tag} is not the newest stable version; newer tag ${highest.raw} exists ` +
        `(backport and replay releases are rejected)`,
    );
  }

  if (mirror.version && mirror.version !== candidate.version) {
    errors.push(`tag ${tag} does not match the application version ${mirror.version}`);
  }
  if (!mirror.ok) errors.push(...mirror.errors);
  if (packageVersion && packageVersion !== candidate.version) {
    errors.push(`tag ${tag} does not match the application version ${packageVersion}`);
  }

  const previous = latestStableTag(tags, { exclude: candidate.version });
  let bump = null;
  if (!previous) {
    errors.push(`no previous stable tag exists to compare against; cannot verify ${tag} advances exactly one step`);
  } else {
    bump = classifyBump(previous.version, candidate.version);
    if (!bump) {
      errors.push(
        `tag ${tag} must be exactly the next PATCH/MINOR/MAJOR after ${previous.raw}; legal next versions are ` +
          `${nextVersion(previous.version, "patch")} (patch), ${nextVersion(previous.version, "minor")} (minor), ` +
          `${nextVersion(previous.version, "major")} (major)`,
      );
    }
  }

  return { ok: errors.length === 0, errors, warnings, candidate, previous, bump };
}

// ---------------------------------------------------------------------------
// Git / filesystem helpers
// ---------------------------------------------------------------------------

function git(root, args, { allowFailure = false } = {}) {
  const result = spawnSync("git", args, { cwd: root, encoding: "utf8" });
  if (result.status !== 0 && !allowFailure) {
    throw new VersionPolicyError(`git ${args.join(" ")} failed: ${(result.stderr || "").trim()}`);
  }
  return result;
}

export function gitTags(root) {
  return git(root, ["tag", "-l"]).stdout
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean);
}

function gitRevParse(root, ref) {
  const result = git(root, ["rev-parse", "--verify", "--quiet", ref], { allowFailure: true });
  return result.status === 0 ? result.stdout.trim() : null;
}

export function isAncestor(root, ancestor, descendant) {
  const result = git(root, ["merge-base", "--is-ancestor", ancestor, descendant], { allowFailure: true });
  if (result.status === 0) return true;
  if (result.status === 1) return false;
  throw new VersionPolicyError(`git merge-base --is-ancestor failed: ${(result.stderr || "").trim()}`);
}

function resolveMainRef(root) {
  for (const ref of ["origin/main", "main"]) {
    if (gitRevParse(root, ref)) return ref;
  }
  throw new VersionPolicyError('cannot resolve "origin/main" or "main"; fetch the main branch before validating a release');
}

function readWorkingTreeFiles(root) {
  const files = {};
  for (const [key, rel] of Object.entries(VERSION_FILE_PATHS)) {
    const full = resolve(root, rel);
    if (!existsSync(full)) throw new VersionPolicyError(`${rel} is missing`);
    files[key] = readFileSync(full, "utf8");
  }
  return files;
}

function readFilesAt(root, sha) {
  const files = {};
  for (const [key, rel] of Object.entries(VERSION_FILE_PATHS)) {
    const result = git(root, ["show", `${sha}:${rel}`], { allowFailure: true });
    if (result.status !== 0) {
      throw new VersionPolicyError(`cannot read ${rel} at ${sha} (is the commit fetched?)`);
    }
    files[key] = result.stdout;
  }
  return files;
}

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

function parseArgs(argv) {
  const flags = {};
  const positional = [];
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg.startsWith("--")) {
      const key = arg.slice(2);
      const next = argv[i + 1];
      if (next !== undefined && !next.startsWith("--")) {
        flags[key] = next;
        i += 1;
      } else {
        flags[key] = true;
      }
    } else {
      positional.push(arg);
    }
  }
  return { flags, positional };
}

function requireFlag(flags, name) {
  const value = flags[name];
  if (typeof value !== "string" || value === "") {
    throw new VersionPolicyError(`missing required --${name} argument`);
  }
  return value;
}

function printErrors(errors) {
  for (const message of errors) console.error(`version-policy: ${message}`);
}

function printWarnings(warnings) {
  for (const message of warnings) console.warn(`version-policy: warning: ${message}`);
}

async function resolveLabels(flags) {
  if (typeof flags.labels === "string") {
    const parsed = JSON.parse(flags.labels);
    if (!Array.isArray(parsed)) throw new VersionPolicyError("--labels must be a JSON array");
    return parsed.map((entry) => (typeof entry === "string" ? entry : entry?.name)).filter(Boolean);
  }

  const eventPath = process.env.GITHUB_EVENT_PATH;
  if (eventPath && existsSync(eventPath)) {
    const event = JSON.parse(readFileSync(eventPath, "utf8"));
    const pr = event.pull_request;
    if (pr && Array.isArray(pr.labels)) return pr.labels.map((label) => label.name);
  }

  // Fallback for callers that pass only SHAs: read labels from the API. This
  // path needs `pull-requests: read` and a token; the event payload above is
  // the normal source.
  const token = process.env.GITHUB_TOKEN || process.env.GH_TOKEN;
  const repo = process.env.GITHUB_REPOSITORY;
  const number = process.env.PR_NUMBER;
  if (token && repo && number) {
    const response = await fetch(`https://api.github.com/repos/${repo}/pulls/${number}`, {
      headers: { Authorization: `Bearer ${token}`, Accept: "application/vnd.github+json" },
    });
    if (!response.ok) {
      throw new VersionPolicyError(`failed to read PR labels from the GitHub API (HTTP ${response.status})`);
    }
    const data = await response.json();
    return (data.labels ?? []).map((label) => label.name);
  }

  return [];
}

function cmdCheck(root) {
  const mirror = extractVersionFields(readWorkingTreeFiles(root));
  if (!mirror.ok) {
    printErrors(mirror.errors);
    process.exit(1);
  }
  console.log(`version-policy: version mirrors agree on ${mirror.version}`);
}

function cmdNext(root, type) {
  if (!BUMP_TYPES.includes(type)) {
    throw new VersionPolicyError(`next requires one of ${BUMP_TYPES.join(", ")} (received ${JSON.stringify(type)})`);
  }
  const latest = latestStableTag(gitTags(root));
  if (!latest) {
    throw new VersionPolicyError(
      "no stable release tag (vMAJOR.MINOR.PATCH) found; a maintainer must establish a baseline tag before computing the next version",
    );
  }
  console.log(nextVersion(latest.version, type));
}

async function cmdValidatePr(root, flags) {
  const base = requireFlag(flags, "base");
  const head = requireFlag(flags, "head");
  const labels = await resolveLabels(flags);

  const baseMirror = extractVersionFields(readFilesAt(root, base));
  const headMirror = extractVersionFields(readFilesAt(root, head));
  const result = evaluatePullRequest({ labels, baseMirror, headMirror });

  printWarnings(result.warnings);
  if (!result.ok) {
    printErrors(result.errors);
    process.exit(1);
  }
  console.log(`version-policy: PR version intent valid (${labels.filter((l) => l.startsWith("release:")).join(", ")})`);
}

function cmdValidateRelease(root, flags) {
  const tag = requireFlag(flags, "tag");

  const mirror = extractVersionFields(readWorkingTreeFiles(root));
  const result = evaluateRelease({ tag, tags: gitTags(root), packageVersion: mirror.version, mirror });
  printWarnings(result.warnings);
  if (!result.ok) {
    printErrors(result.errors);
    process.exit(1);
  }

  const candidateSha = gitRevParse(root, `${tag}^{commit}`);
  if (!candidateSha) throw new VersionPolicyError(`tag ${tag} does not resolve to a commit`);

  const headSha = gitRevParse(root, "HEAD");
  if (candidateSha !== headSha) {
    throw new VersionPolicyError(`tag ${tag} points to ${candidateSha} but the workflow is running at ${headSha}`);
  }

  const mainRef = resolveMainRef(root);
  if (!isAncestor(root, candidateSha, mainRef)) {
    throw new VersionPolicyError(`tag ${tag} commit ${candidateSha} is not contained in ${mainRef}`);
  }

  if (result.previous) {
    const previousSha = gitRevParse(root, `${result.previous.raw}^{commit}`);
    if (!previousSha || !isAncestor(root, previousSha, candidateSha)) {
      throw new VersionPolicyError(
        `previous stable tag ${result.previous.raw} is not an ancestor of ${tag}; release history is out of order`,
      );
    }
  }

  console.log(`version-policy: release ${tag} is a valid ${result.bump} release after ${result.previous.raw}`);
}

async function main() {
  const { flags, positional } = parseArgs(process.argv.slice(2));
  const [command] = positional;
  const root = process.cwd();

  switch (command) {
    case "check":
      return cmdCheck(root);
    case "next":
      return cmdNext(root, positional[1]);
    case "validate-pr":
      return cmdValidatePr(root, flags);
    case "validate-release":
      return cmdValidateRelease(root, flags);
    default:
      throw new VersionPolicyError(
        `unknown command ${JSON.stringify(command ?? "")}; expected check, next, validate-pr or validate-release`,
      );
  }
}

const isMain = process.argv[1] !== undefined && import.meta.url === pathToFileURL(resolve(process.argv[1])).href;
if (isMain) {
  try {
    await main();
  } catch (err) {
    if (err instanceof VersionPolicyError) {
      console.error(`version-policy: ${err.message}`);
      process.exit(1);
    }
    throw err;
  }
}
