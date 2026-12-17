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

const FUZZ_FOLDERS = /^(?:\.cargo|\.clusterfuzzlite|crates\/steamgauge-core|fuzz)\//u;
const FUZZ_FILES = new Set([
  '.github/workflows/fuzz.yml',
  'Cargo.lock',
  'Cargo.toml',
  'rust-toolchain.toml',
]);

const SAME_ON_MACOS =
  /^(?:docs\/|training\/|reference\/|tools\/(?:app-check|gold-check|report-check|site-check)\/|[^/]+\.md$)/u;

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

function fuzzedBy(changed) {
  return (
    changed.length === 0 || changed.some((path) => FUZZ_FOLDERS.test(path) || FUZZ_FILES.has(path))
  );
}

function macosBy(changed) {
  return changed.length === 0 || changed.some((path) => !SAME_ON_MACOS.test(path));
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
