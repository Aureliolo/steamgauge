// What a change between two commits touches, so a pull request that changes no code does not wait for builds main has
// passed on the same code. Package-manager manifest rewrites and version moves change none, and a version move is proved
// byte for byte, since Cargo.toml and Cargo.lock also move for a dependency. A classifier older than a third-argument
// question ignores it and answers the first, which is how the scope action tells that the base cannot answer.
//
//   node tools/release/scope.mjs <base> <head>          prints code, version or packaging
//   node tools/release/scope.mjs <base> <head> fuzzed   prints true or false
//   node tools/release/scope.mjs <base> <head> macos    prints true or false
import { execFileSync } from 'node:child_process';
import process from 'node:process';

import { isMain } from './github.mjs';
import {
  compareVersions,
  memberPackage,
  withLockVersions,
  withWorkspaceVersion,
  workspaceMembers,
  workspaceVersion,
} from './version.mjs';

const PACKAGING = /^(?:Casks|bucket)\//u;
const VERSIONED = new Set(['Cargo.toml', 'Cargo.lock']);

// Everything fuzz/Cargo.toml and .clusterfuzzlite/build.sh build the targets from: the harness and its image, the core
// crate, the workspace manifest it inherits from, the lock file, the toolchain, cargo's configuration and the workflow.
const FUZZ_FOLDERS = /^(?:\.cargo|\.clusterfuzzlite|crates\/steamgauge-core|fuzz)\//u;
const FUZZ_FILES = new Set([
  '.github/workflows/fuzz.yml',
  'Cargo.lock',
  'Cargo.toml',
  'rust-toolchain.toml',
]);

// What no build, package or test reads differently on macOS: prose, the training scripts, the
// labelled data, and the browser checks, which run on Linux alone. A change to these alone is
// checked on Linux and Windows, where it would fail the same way.
const SAME_ON_MACOS =
  /^(?:docs\/|training\/|reference\/|tools\/(?:app-check|gold-check|report-check|site-check)\/|[^/]+\.md$)/u;

// `before` and `after` read a file's text at each commit, or throw where it is absent.
function scopeOf(changed, before, after) {
  if (changed.length === 0) {
    return 'code';
  }
  if (changed.every((path) => PACKAGING.test(path))) {
    return 'packaging';
  }
  if (changed.every((path) => VERSIONED.has(path)) && onlyTheVersion(before, after)) {
    return 'version';
  }
  return 'code';
}

// A change that lists no path is not known to leave the targets alone.
function fuzzedBy(changed) {
  return (
    changed.length === 0 || changed.some((path) => FUZZ_FOLDERS.test(path) || FUZZ_FILES.has(path))
  );
}

// A change that lists no path is not known to leave macOS alone.
function macosBy(changed) {
  return changed.length === 0 || !changed.every((path) => SAME_ON_MACOS.test(path));
}

function onlyTheVersion(before, after) {
  try {
    const manifest = after('Cargo.toml');
    const from = workspaceVersion(before('Cargo.toml'));
    const to = workspaceVersion(manifest);
    if (from === null || to === null || compareVersions(to, from) <= 0) {
      return false;
    }
    const names = workspaceMembers(manifest).map(
      (member) => memberPackage(after(`${member}/Cargo.toml`)).name,
    );
    return (
      withWorkspaceVersion(before('Cargo.toml'), to) === manifest &&
      withLockVersions(before('Cargo.lock'), names, to) === after('Cargo.lock')
    );
  } catch {
    return false;
  }
}

function git(...args) {
  return execFileSync('git', args, { encoding: 'utf8', maxBuffer: 64 * 1024 * 1024 });
}

if (isMain(import.meta.url)) {
  const [base, head, question] = process.argv.slice(2);
  if (base === undefined || head === undefined) {
    console.error('usage: scope.mjs <base> <head>');
    process.exit(2);
  }
  const changed = git('diff', '--name-only', '--no-renames', base, head)
    .split('\n')
    .filter(Boolean);
  const at = (commit) => (path) => git('show', `${commit}:${path}`);
  const answers = { fuzzed: fuzzedBy, macos: macosBy };
  console.log(
    Object.hasOwn(answers, question)
      ? answers[question](changed)
      : scopeOf(changed, at(base), at(head)),
  );
}

export { fuzzedBy, macosBy, scopeOf };
