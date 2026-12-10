// Tests for scripts/version-policy.mjs. Run from the repository root:
//   node --test scripts/version-policy.test.mjs
// No npm dependencies and no network access: pure policy tests plus a few
// temporary Git repositories for the CLI commands.

import { test } from "node:test";
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import {
  classifyBump,
  compareVersions,
  evaluatePullRequest,
  evaluateRelease,
  extractVersionFields,
  formatVersion,
  isStableTag,
  isStableVersion,
  latestStableTag,
  nextVersion,
  parseCargoLock,
  parseCargoPackage,
  parseStableTag,
  parseVersion,
  sortStableTags,
  VersionPolicyError,
  VERSION_FILE_PATHS,
} from "./version-policy.mjs";

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const SCRIPT = join(REPO_ROOT, "scripts", "version-policy.mjs");

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

function mirrorFiles({ packageVersion = "1.5.0", cargoTomlVersion, cargoLockVersion, tauriVersion = "../package.json" } = {}) {
  const cargo = cargoTomlVersion ?? packageVersion;
  const lock = cargoLockVersion ?? packageVersion;
  return {
    packageJson: JSON.stringify({ name: "tokenowl", version: packageVersion }, null, 2),
    tauriConf: JSON.stringify({ version: tauriVersion }, null, 2),
    cargoToml: `[package]\nname = "tokenowl"\nversion = "${cargo}"\nedition = "2024"\n\n[dependencies]\nserde = "1"\n`,
    cargoLock: [
      'version = 4',
      "",
      "[[package]]",
      'name = "serde"',
      'version = "1.0.200"',
      "",
      "[[package]]",
      'name = "tokenowl"',
      `version = "${lock}"`,
      "dependencies = [",
      ' "serde",',
      "]",
      "",
    ].join("\n"),
  };
}

function writeTree(root, files) {
  for (const [key, rel] of Object.entries(VERSION_FILE_PATHS)) {
    const full = join(root, rel);
    mkdirSync(dirname(full), { recursive: true });
    writeFileSync(full, files[key]);
  }
}

function git(root, args) {
  return execFileSync("git", args, {
    cwd: root,
    encoding: "utf8",
    env: { ...process.env, GIT_AUTHOR_NAME: "t", GIT_AUTHOR_EMAIL: "t@e", GIT_COMMITTER_NAME: "t", GIT_COMMITTER_EMAIL: "t@e" },
  }).trim();
}

function tempRepo() {
  const root = mkdtempSync(join(tmpdir(), "tokenowl-vp-"));
  git(root, ["init", "-q", "-b", "main"]);
  return root;
}

function commitVersion(root, version, message = `v${version}`) {
  writeTree(root, mirrorFiles({ packageVersion: version }));
  git(root, ["add", "-A"]);
  git(root, ["commit", "-q", "-m", message]);
  return git(root, ["rev-parse", "HEAD"]);
}

function runScript(root, args, env = {}) {
  try {
    const stdout = execFileSync("node", [SCRIPT, ...args], {
      cwd: root,
      encoding: "utf8",
      env: { ...process.env, GITHUB_EVENT_PATH: "", ...env },
    });
    return { status: 0, stdout };
  } catch (err) {
    return { status: err.status ?? 1, stdout: err.stdout ?? "", stderr: err.stderr ?? "" };
  }
}

// ---------------------------------------------------------------------------
// 8.1 SemVer parsing and ordering
// ---------------------------------------------------------------------------

test("accepts stable versions", () => {
  for (const v of ["1.5.0", "1.5.10", "2.0.0", "0.0.1"]) {
    assert.equal(isStableVersion(v), true, v);
    assert.equal(formatVersion(parseVersion(v)), v);
  }
});

test("rejects malformed or non-stable versions", () => {
  for (const v of ["", "v1.5.0", "01.5.0", "1.05.0", "1.5", "1.5.0.1", "1.5.0-alpha.1", "1.6.0+build.1", " 1.5.0", "1.5.-1"]) {
    assert.equal(isStableVersion(v), false, v);
    assert.throws(() => parseVersion(v), VersionPolicyError, v);
  }
});

test("compares numerically, not lexically", () => {
  assert.equal(compareVersions("1.5.10", "1.5.9"), 1);
  assert.equal(compareVersions("1.5.9", "1.5.10"), -1);
  assert.equal(compareVersions("1.5.0", "1.5.0"), 0);
  assert.equal(compareVersions("2.0.0", "1.99.99"), 1);
});

test("stable tags require the v prefix and no leading zeros", () => {
  assert.equal(isStableTag("v1.5.0"), true);
  assert.equal(isStableTag("1.5.0"), false);
  assert.equal(isStableTag("v01.5.0"), false);
  assert.equal(isStableTag("v1.5.0-alpha.1"), false);
  assert.equal(parseStableTag("v1.5.10").version, "1.5.10");
});

test("sorts and filters stable tags", () => {
  const tags = ["v1.5.10", "v1.5.9", "v1.5.0-alpha.1", "nightly", "v1.4.0", "v2.0.0", "v1.6.0-rc.1"];
  const sorted = sortStableTags(tags).map((t) => t.raw);
  assert.deepEqual(sorted, ["v1.4.0", "v1.5.9", "v1.5.10", "v2.0.0"]);
  assert.equal(latestStableTag(tags).raw, "v2.0.0");
  assert.equal(latestStableTag([]), null);
});

// ---------------------------------------------------------------------------
// 8.2 next-version computation
// ---------------------------------------------------------------------------

test("computes the unique next version", () => {
  const cases = [
    ["1.5.0", "patch", "1.5.1"],
    ["1.5.9", "patch", "1.5.10"],
    ["1.5.10", "patch", "1.5.11"],
    ["1.5.0", "minor", "1.6.0"],
    ["1.5.10", "minor", "1.6.0"],
    ["1.9.9", "major", "2.0.0"],
  ];
  for (const [from, type, expected] of cases) {
    assert.equal(nextVersion(from, type), expected, `${from} ${type}`);
  }
});

test("next rejects unknown types and bad inputs", () => {
  assert.throws(() => nextVersion("1.5.0", "PATCH"), VersionPolicyError);
  assert.throws(() => nextVersion("1.5.0", "release"), VersionPolicyError);
  assert.throws(() => nextVersion("v1.5.0", "patch"), VersionPolicyError);
});

// ---------------------------------------------------------------------------
// 8.3 legal-increment verification
// ---------------------------------------------------------------------------

test("classifies legal one-step bumps", () => {
  assert.equal(classifyBump("1.5.0", "1.5.1"), "patch");
  assert.equal(classifyBump("1.5.9", "1.5.10"), "patch");
  assert.equal(classifyBump("1.5.0", "1.6.0"), "minor");
  assert.equal(classifyBump("1.9.9", "2.0.0"), "major");
});

test("rejects skips, non-zeroed fields, backports and repeats", () => {
  assert.equal(classifyBump("1.5.0", "1.5.2"), null);
  assert.equal(classifyBump("1.5.0", "1.7.0"), null);
  assert.equal(classifyBump("1.5.0", "1.6.1"), null);
  assert.equal(classifyBump("1.5.0", "2.1.0"), null);
  assert.equal(classifyBump("1.5.1", "1.5.0"), null);
  assert.equal(classifyBump("1.5.0", "1.5.0"), null);
});

// ---------------------------------------------------------------------------
// 8.6 Version mirrors
// ---------------------------------------------------------------------------

test("mirrors agree", () => {
  const result = extractVersionFields(mirrorFiles({ packageVersion: "1.5.0" }));
  assert.equal(result.ok, true, result.errors.join("\n"));
  assert.equal(result.version, "1.5.0");
});

test("Cargo.toml mismatch fails", () => {
  const result = extractVersionFields(mirrorFiles({ packageVersion: "1.5.0", cargoTomlVersion: "1.4.0" }));
  assert.equal(result.ok, false);
  assert.match(result.errors.join("\n"), /Cargo\.toml.*1\.4\.0/);
});

test("Cargo.lock tokenowl mismatch fails but other deps do not", () => {
  const bad = extractVersionFields(mirrorFiles({ packageVersion: "1.5.0", cargoLockVersion: "1.4.0" }));
  assert.equal(bad.ok, false);
  assert.match(bad.errors.join("\n"), /Cargo\.lock.*1\.4\.0/);

  const files = mirrorFiles({ packageVersion: "1.5.0" });
  files.cargoLock = files.cargoLock.replace('name = "serde"\nversion = "1.0.200"', 'name = "serde"\nversion = "9.9.9"');
  assert.equal(extractVersionFields(files).ok, true);
});

test("Cargo.lock without tokenowl or with duplicates fails", () => {
  const missing = mirrorFiles();
  missing.cargoLock = missing.cargoLock.replace('name = "tokenowl"', 'name = "other"');
  assert.equal(extractVersionFields(missing).ok, false);

  const dup = mirrorFiles();
  dup.cargoLock += '\n[[package]]\nname = "tokenowl"\nversion = "1.5.0"\n';
  const result = extractVersionFields(dup);
  assert.equal(result.ok, false);
  assert.match(result.errors.join("\n"), /ambiguous/);
});

test("Tauri config must reference ../package.json", () => {
  const good = extractVersionFields(mirrorFiles());
  assert.equal(good.ok, true);
  const bad = extractVersionFields(mirrorFiles({ tauriVersion: "1.5.0" }));
  assert.equal(bad.ok, false);
  assert.match(bad.errors.join("\n"), /\.\.\/package\.json/);
});

test("Cargo package parsing ignores dependency versions", () => {
  const toml = '[package]\nname = "tokenowl"\nversion = "1.5.0"\n\n[dependencies]\nserde = "1.0.200"\n';
  const pkg = parseCargoPackage(toml);
  assert.equal(pkg.version, "1.5.0");
  assert.equal(pkg.serde, undefined);
});

test("Cargo lock parsing keeps dependency arrays out of fields", () => {
  const blocks = parseCargoLock(mirrorFiles().cargoLock);
  const tokenowl = blocks.find((p) => p.name === "tokenowl");
  assert.equal(tokenowl.version, "1.5.0");
});

// ---------------------------------------------------------------------------
// 8.5 PR label rules
// ---------------------------------------------------------------------------

function pr({ labels, base = "1.5.0", head = "1.5.0", headFiles } = {}) {
  const baseMirror = extractVersionFields(mirrorFiles({ packageVersion: base }));
  const headMirror = extractVersionFields(headFiles ?? mirrorFiles({ packageVersion: head }));
  return evaluatePullRequest({ labels, baseMirror, headMirror });
}

test("missing, multiple and unknown release labels fail", () => {
  assert.equal(pr({ labels: [] }).ok, false);
  assert.equal(pr({ labels: ["release:patch", "release:minor"] }).ok, false);
  assert.equal(pr({ labels: ["release:urgent"] }).ok, false);
  assert.equal(pr({ labels: ["bug"] }).ok, false);
});

test("a single allowed label on an unchanged version passes", () => {
  for (const label of ["release:none", "release:patch", "release:minor", "release:major"]) {
    assert.equal(pr({ labels: [label] }).ok, true, label);
  }
});

test("release:none with a version change fails", () => {
  const result = pr({ labels: ["release:none"], head: "1.5.1" });
  assert.equal(result.ok, false);
  assert.match(result.errors.join("\n"), /release:none.*must not change/);
});

test("version change must match the label", () => {
  assert.equal(pr({ labels: ["release:patch"], head: "1.5.1" }).ok, true);
  assert.equal(pr({ labels: ["release:minor"], head: "1.6.0" }).ok, true);
  assert.equal(pr({ labels: ["release:major"], head: "2.0.0" }).ok, true);

  assert.equal(pr({ labels: ["release:minor"], head: "1.5.1" }).ok, false);
  assert.equal(pr({ labels: ["release:patch"], head: "1.6.0" }).ok, false);
  assert.equal(pr({ labels: ["release:patch"], head: "2.0.0" }).ok, false);
});

test("illegal version changes fail even with a matching-looking label", () => {
  assert.equal(pr({ labels: ["release:patch"], head: "1.5.2" }).ok, false);
  assert.equal(pr({ labels: ["release:minor"], head: "1.7.0" }).ok, false);
  assert.equal(pr({ labels: ["release:minor"], head: "1.6.1" }).ok, false);
});

test("a normal PR that leaves the version alone passes", () => {
  assert.equal(pr({ labels: ["release:patch"] }).ok, true);
});

test("changing only Cargo.toml or Cargo.lock fails", () => {
  const cargoOnly = mirrorFiles({ packageVersion: "1.5.0", cargoTomlVersion: "1.5.1" });
  const r1 = pr({ labels: ["release:patch"], headFiles: cargoOnly });
  assert.equal(r1.ok, false);

  const lockOnly = mirrorFiles({ packageVersion: "1.5.0", cargoLockVersion: "1.5.1" });
  const r2 = pr({ labels: ["release:patch"], headFiles: lockOnly });
  assert.equal(r2.ok, false);
});

test("changing the Tauri reference to a literal fails", () => {
  const literal = mirrorFiles({ packageVersion: "1.5.0", tauriVersion: "1.5.0" });
  const result = pr({ labels: ["release:patch"], headFiles: literal });
  assert.equal(result.ok, false);
});

test("major bumps produce a maintainer-approval warning", () => {
  const result = pr({ labels: ["release:major"], head: "2.0.0" });
  assert.equal(result.ok, true);
  assert.ok(result.warnings.some((w) => /maintainer/.test(w)));
});

// ---------------------------------------------------------------------------
// 8.4 Tag history / release evaluation
// ---------------------------------------------------------------------------

test("release accepts the single legal next version", () => {
  const tags = ["v1.4.0", "v1.5.0"];
  for (const [tag, bump] of [
    ["v1.5.1", "patch"],
    ["v1.6.0", "minor"],
    ["v2.0.0", "major"],
  ]) {
    const mirror = extractVersionFields(mirrorFiles({ packageVersion: tag.slice(1) }));
    const result = evaluateRelease({ tag, tags: [...tags, tag], packageVersion: tag.slice(1), mirror });
    assert.equal(result.ok, true, `${tag}: ${result.errors.join("; ")}`);
    assert.equal(result.bump, bump);
    assert.equal(result.previous.raw, "v1.5.0");
  }
});

test("release rejects skips, replays and repeats", () => {
  const tags = ["v1.4.0", "v1.5.0"];
  for (const tag of ["v1.5.2", "v1.7.0", "v1.6.1", "v2.1.0"]) {
    const mirror = extractVersionFields(mirrorFiles({ packageVersion: tag.slice(1) }));
    const result = evaluateRelease({ tag, tags: [...tags, tag], packageVersion: tag.slice(1), mirror });
    assert.equal(result.ok, false, tag);
  }

  // Replaying an existing version (a backport tag) is rejected.
  const backport = extractVersionFields(mirrorFiles({ packageVersion: "1.4.1" }));
  const replay = evaluateRelease({ tag: "v1.4.1", tags: ["v1.4.0", "v1.5.0", "v1.4.1"], packageVersion: "1.4.1", mirror: backport });
  assert.equal(replay.ok, false);
});

test("release rejects prerelease tags and mirror mismatches", () => {
  const mirror = extractVersionFields(mirrorFiles({ packageVersion: "1.5.0" }));
  assert.equal(evaluateRelease({ tag: "v1.5.1-alpha.1", tags: ["v1.5.0"], packageVersion: "1.5.0", mirror }).ok, false);

  const mismatched = evaluateRelease({ tag: "v1.5.1", tags: ["v1.5.0", "v1.5.1"], packageVersion: "1.5.0", mirror });
  assert.equal(mismatched.ok, false);
});

test("non-stable tags sharing a version are ignored, not counted as duplicates", () => {
  const mirror = extractVersionFields(mirrorFiles({ packageVersion: "1.5.1" }));
  const result = evaluateRelease({
    tag: "v1.5.1",
    tags: ["v1.5.0", "v1.5.1", "v1.5.1-rebuild"],
    packageVersion: "1.5.1",
    mirror,
  });
  assert.equal(result.ok, true, result.errors.join("; "));
});

test("two stable tags claiming the same version fail closed", () => {
  const mirror = extractVersionFields(mirrorFiles({ packageVersion: "1.5.1" }));
  const result = evaluateRelease({
    tag: "v1.5.1",
    tags: ["v1.5.0", "v1.5.1", "v1.5.1"],
    packageVersion: "1.5.1",
    mirror,
  });
  assert.equal(result.ok, false);
  assert.match(result.errors.join("\n"), /claimed by multiple tags/);
});

test("release with no prior stable tag fails closed", () => {
  const mirror = extractVersionFields(mirrorFiles({ packageVersion: "1.5.0" }));
  const result = evaluateRelease({ tag: "v1.5.0", tags: ["v1.5.0"], packageVersion: "1.5.0", mirror });
  assert.equal(result.ok, false);
  assert.match(result.errors.join("\n"), /no previous stable tag/);
});

// ---------------------------------------------------------------------------
// CLI integration (temporary Git repositories)
// ---------------------------------------------------------------------------

test("check passes on the real repository", () => {
  const result = runScript(REPO_ROOT, ["check"]);
  assert.equal(result.status, 0, result.stderr);
});

test("next reads the latest stable tag", (t) => {
  const root = tempRepo();
  t.after(() => rmSync(root, { recursive: true, force: true }));
  commitVersion(root, "1.4.0");
  git(root, ["tag", "v1.4.0"]);
  commitVersion(root, "1.5.0");
  git(root, ["tag", "v1.5.0"]);
  git(root, ["tag", "v1.6.0-alpha.1"]);

  assert.equal(runScript(root, ["next", "patch"]).stdout.trim(), "1.5.1");
  assert.equal(runScript(root, ["next", "minor"]).stdout.trim(), "1.6.0");
  assert.equal(runScript(root, ["next", "major"]).stdout.trim(), "2.0.0");
  assert.notEqual(runScript(root, ["next", "bogus"]).status, 0);
});

test("next fails with no stable tags", (t) => {
  const root = tempRepo();
  t.after(() => rmSync(root, { recursive: true, force: true }));
  commitVersion(root, "1.5.0");
  const result = runScript(root, ["next", "patch"]);
  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /no stable release tag/);
});

test("validate-pr reads labels from a GitHub event payload", (t) => {
  const root = tempRepo();
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const base = commitVersion(root, "1.5.0");
  const head = commitVersion(root, "1.5.1");

  const eventPath = join(root, "event.json");
  writeFileSync(eventPath, JSON.stringify({ pull_request: { labels: [{ name: "release:patch" }] } }));

  const ok = runScript(root, ["validate-pr", "--base", base, "--head", head], { GITHUB_EVENT_PATH: eventPath });
  assert.equal(ok.status, 0, ok.stderr);

  writeFileSync(eventPath, JSON.stringify({ pull_request: { labels: [{ name: "release:minor" }] } }));
  const bad = runScript(root, ["validate-pr", "--base", base, "--head", head], { GITHUB_EVENT_PATH: eventPath });
  assert.notEqual(bad.status, 0);
  assert.match(bad.stderr, /expected release:patch/);
});

test("validate-pr accepts an explicit --labels flag", (t) => {
  const root = tempRepo();
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const base = commitVersion(root, "1.5.0");
  const head = commitVersion(root, "1.6.0");
  const ok = runScript(root, ["validate-pr", "--base", base, "--head", head, "--labels", '["release:minor"]']);
  assert.equal(ok.status, 0, ok.stderr);
  const missing = runScript(root, ["validate-pr", "--base", base, "--head", head, "--labels", "[]"]);
  assert.notEqual(missing.status, 0);
});

test("validate-release enforces tag history, ancestry and continuity", (t) => {
  const root = tempRepo();
  t.after(() => rmSync(root, { recursive: true, force: true }));
  commitVersion(root, "1.4.0");
  git(root, ["tag", "v1.4.0"]);
  commitVersion(root, "1.5.0");
  git(root, ["tag", "v1.5.0"]);
  const v151 = commitVersion(root, "1.5.1");
  git(root, ["tag", "v1.5.1"]);
  // Simulate origin/main at the candidate commit.
  git(root, ["update-ref", "refs/remotes/origin/main", v151]);

  const ok = runScript(root, ["validate-release", "--tag", "v1.5.1"]);
  assert.equal(ok.status, 0, ok.stderr);
});

test("validate-release rejects a skipped version even when the tag and mirror agree", (t) => {
  const root = tempRepo();
  t.after(() => rmSync(root, { recursive: true, force: true }));
  commitVersion(root, "1.4.0");
  git(root, ["tag", "v1.4.0"]);
  commitVersion(root, "1.5.0");
  git(root, ["tag", "v1.5.0"]);
  const v152 = commitVersion(root, "1.5.2");
  git(root, ["tag", "v1.5.2"]);
  git(root, ["update-ref", "refs/remotes/origin/main", v152]);

  const skip = runScript(root, ["validate-release", "--tag", "v1.5.2"]);
  assert.notEqual(skip.status, 0);
  assert.match(skip.stderr, /legal next versions/);
});

test("validate-release rejects a tag commit outside main", (t) => {
  const root = tempRepo();
  t.after(() => rmSync(root, { recursive: true, force: true }));
  commitVersion(root, "1.4.0");
  git(root, ["tag", "v1.4.0"]);
  const mainHead = commitVersion(root, "1.5.0");
  git(root, ["tag", "v1.5.0"]);
  git(root, ["update-ref", "refs/remotes/origin/main", mainHead]);

  git(root, ["checkout", "-q", "-b", "side", mainHead]);
  commitVersion(root, "1.5.1");
  git(root, ["tag", "v1.5.1"]);

  const result = runScript(root, ["validate-release", "--tag", "v1.5.1"]);
  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /not contained in/);
});

test("validate-release rejects when the previous tag is not an ancestor", (t) => {
  const root = tempRepo();
  t.after(() => rmSync(root, { recursive: true, force: true }));
  // v1.5.0 is tagged on a side branch off v1.4.0; main advances straight from
  // v1.4.0 to v1.5.1 without ever containing the v1.5.0 commit.
  const base = commitVersion(root, "1.4.0");
  git(root, ["tag", "v1.4.0"]);

  git(root, ["checkout", "-q", "-b", "side", base]);
  commitVersion(root, "1.5.0");
  git(root, ["tag", "v1.5.0"]);

  git(root, ["checkout", "-q", "main"]);
  const head = commitVersion(root, "1.5.1");
  git(root, ["tag", "v1.5.1"]);
  git(root, ["update-ref", "refs/remotes/origin/main", head]);

  const result = runScript(root, ["validate-release", "--tag", "v1.5.1"]);
  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /is not an ancestor/);
});

// ---------------------------------------------------------------------------
// 8.7 Workflow contract tests
// ---------------------------------------------------------------------------

function readWorkflow(name) {
  return readFileSync(join(REPO_ROOT, ".github", "workflows", name), "utf8");
}

test("ci-version runs on pull_request and main pushes", () => {
  const yml = readWorkflow("ci-version.yml");
  assert.match(yml, /pull_request:/);
  assert.match(yml, /push:\s*\n\s*branches:\s*\[main\]/);
});

test("ci-version reacts to label changes and keeps the job identity", () => {
  const yml = readWorkflow("ci-version.yml");
  for (const type of ["opened", "reopened", "synchronize", "ready_for_review", "labeled", "unlabeled"]) {
    assert.match(yml, new RegExp(`-\\s*${type}\\b`), type);
  }
  assert.match(yml, /version-check:/);
  assert.match(yml, /name:\s*Verify version consistency/);
});

test("ci-version keeps read-only permissions and adds pull-requests: read", () => {
  const yml = readWorkflow("ci-version.yml");
  assert.match(yml, /contents:\s*read/);
  assert.match(yml, /pull-requests:\s*read/);
  assert.doesNotMatch(yml, /contents:\s*write/);
  assert.doesNotMatch(yml, /pull-requests:\s*write/);
  assert.doesNotMatch(yml, /pull_request_target/);
});

test("ci-version runs the policy script and its tests without bypasses", () => {
  const yml = readWorkflow("ci-version.yml");
  assert.match(yml, /version-policy\.mjs check/);
  assert.match(yml, /version-policy\.mjs validate-pr/);
  assert.match(yml, /node --test scripts\/version-policy\.test\.mjs/);
  assert.doesNotMatch(yml, /continue-on-error/);
});

test("release has an independent preflight the matrix depends on", () => {
  const yml = readWorkflow("release.yml");
  assert.match(yml, /^\s{2}preflight:/m);
  assert.match(yml, /needs:\s*preflight/);
  assert.match(yml, /version-policy\.mjs validate-release/);
  assert.match(yml, /fetch-depth:\s*0/);
  assert.match(yml, /fetch-tags:\s*true/);
});

test("release keeps the three-platform matrix", () => {
  const yml = readWorkflow("release.yml");
  for (const target of ["windows-x86_64", "darwin-aarch64", "darwin-x86_64"]) {
    assert.match(yml, new RegExp(target));
  }
  assert.match(yml, /max-parallel:\s*1/);
});

test("release keeps signing, updater manifest and native smoke", () => {
  const yml = readWorkflow("release.yml");
  assert.match(yml, /TAURI_SIGNING_PRIVATE_KEY/);
  assert.match(yml, /uploadUpdaterJson:\s*true/);
  assert.match(yml, /updaterJsonPreferNsis:\s*true/);
  assert.match(yml, /prerelease:\s*false/);
  assert.match(yml, /Smoke the built binary/);
});

test("every third-party action is pinned to a full commit SHA", () => {
  for (const name of ["ci-version.yml", "release.yml"]) {
    const yml = readWorkflow(name);
    const usesLines = yml.split(/\r?\n/).filter((line) => /^\s*uses:/.test(line));
    assert.ok(usesLines.length > 0, name);
    for (const line of usesLines) {
      assert.match(line, /uses:\s*[\w./-]+@[0-9a-f]{40}(\s|$)/, `${name}: ${line.trim()}`);
    }
  }
});
