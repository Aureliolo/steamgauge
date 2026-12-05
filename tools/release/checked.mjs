// Whether the code a release ships passed every required check, read from the pull request that
// brought it to main. The release commit only raises the version, so the code is its parent's. A parent
// holding no code had its builds skipped, so the walk goes back to the first commit that changed code. Its
// pull request needs every required check green on a head whose tree is the commit's: main requires an up-to-date branch.
//
//   GH_REPO=<owner/repo> GH_TOKEN=<token> node tools/release/checked.mjs <release commit>
import { execFileSync } from 'node:child_process';
import process from 'node:process';

import { answered, askGitHub, fromEnvironment, isMain, pause } from './github.mjs';
import { scopeOf } from './scope.mjs';

// More commits in a row with no code than any run of releases and manifest updates leaves.
const MOST_WITHOUT_CODE = 50;

// `look` answers questions about the history: parent, kind (scope.mjs's verdict on the commit's change),
// merged ({ number, head } of the squashed pull request, or null), tree, checks (Map of check name to
// latest conclusion on a head) and required (the ruleset's names).
// The conclusions GitHub's ruleset counts as passed. A job skipped by its own condition, such as
// fuzzing a change that touches no fuzz target, reports `skipped`.
const PASSING = new Set(['success', 'neutral', 'skipped']);

async function requirePassed(look, pull, commit) {
  if ((await look.tree(pull.head)) !== (await look.tree(commit))) {
    throw new Error(`#${pull.number}'s checked head ${pull.head} is not the code ${commit} holds.`);
  }
  const checks = await look.checks(pull.head);
  const failed = look.required.filter((name) => !PASSING.has(checks.get(name)));
  if (failed.length > 0) {
    const states = failed.map((name) => `${name}: ${checks.get(name) ?? 'never ran'}`);
    throw new Error(
      `#${pull.number} did not pass every required check on ${pull.head}: ${states.join(', ')}.`,
    );
  }
}

async function checkedCode(look, release) {
  if ((await look.kind(release)) !== 'version') {
    throw new Error(`The release commit ${release} changes more than the version.`);
  }
  let commit = await look.parent(release);
  for (let step = 0; step < MOST_WITHOUT_CODE; step += 1) {
    // biome-ignore lint/performance/noAwaitInLoops: the walk goes back one commit at a time, each step depending on the last
    const pull = await look.merged(commit);
    if (pull === null) {
      throw new Error(`${commit} came to main without a pull request, so no check ran on it.`);
    }
    if ((await look.kind(commit)) !== 'code') {
      commit = await look.parent(commit);
      continue;
    }
    await requirePassed(look, pull, commit);
    return { commit, pull: pull.number };
  }
  throw new Error(`No commit changing code in the ${MOST_WITHOUT_CODE} before ${release}.`);
}

function git(...args) {
  return execFileSync('git', args, { encoding: 'utf8', maxBuffer: 64 * 1024 * 1024 }).trim();
}

async function latestConclusions(get, repository, head) {
  const latest = new Map();
  for (let page = 1; ; page += 1) {
    // biome-ignore lint/performance/noAwaitInLoops: whether another page exists is known only from the one before
    const body = await get(
      `/repos/${repository}/commits/${head}/check-runs?per_page=100&page=${page}`,
      `Reading the checks on ${head}`,
    );
    for (const run of body.check_runs) {
      const seen = latest.get(run.name);
      if (seen === undefined || (run.completed_at ?? '') > seen.at) {
        latest.set(run.name, {
          at: run.completed_at ?? '',
          conclusion: run.conclusion ?? run.status,
        });
      }
    }
    if (body.check_runs.length < 100) {
      break;
    }
  }
  return new Map([...latest].map(([name, { conclusion }]) => [name, conclusion]));
}

async function main() {
  const [release] = process.argv.slice(2);
  if (release === undefined) {
    throw new Error('usage: checked.mjs <release commit>');
  }
  const { repository, token } = fromEnvironment();
  const ask = askGitHub(token);
  const get = async (path, doing) => {
    const answer = await answered(() => ask('GET', path), pause, doing);
    if (answer.status !== 200) {
      throw new Error(`${doing}: HTTP ${answer.status}: ${JSON.stringify(answer.body)}`);
    }
    return answer.body;
  };

  const rules = await get(`/repos/${repository}/rules/branches/main`, "Reading main's rules");
  const required = rules
    .filter((rule) => rule.type === 'required_status_checks')
    .flatMap((rule) => rule.parameters.required_status_checks.map((check) => check.context));
  if (required.length === 0) {
    throw new Error('main requires no checks, so there is nothing a release could be held to.');
  }

  const look = {
    checks: (head) => latestConclusions(get, repository, head),
    kind: (rev) => {
      const parent = git('rev-parse', `${rev}^`);
      const changed = git('diff', '--name-only', '--no-renames', parent, rev)
        .split('\n')
        .filter(Boolean);
      const at = (from) => (path) =>
        execFileSync('git', ['show', `${from}:${path}`], {
          encoding: 'utf8',
          maxBuffer: 64 * 1024 * 1024,
        });
      return scopeOf(changed, at(parent), at(rev));
    },
    merged: async (rev) => {
      const pulls = await get(
        `/repos/${repository}/commits/${rev}/pulls`,
        `Finding the pull request of ${rev}`,
      );
      const found = pulls.find((candidate) => candidate.merge_commit_sha === rev);
      return found === undefined ? null : { head: found.head.sha, number: found.number };
    },
    parent: (rev) => git('rev-parse', `${rev}^`),
    required,
    tree: async (rev) =>
      (await get(`/repos/${repository}/git/commits/${rev}`, `Reading ${rev}`)).tree.sha,
  };
  const { commit, pull } = await checkedCode(look, release);
  console.log(
    `The code ${release} ships is ${commit}'s, which passed every required check on #${pull}.`,
  );
}

if (isMain(import.meta.url)) {
  main().catch((error) => {
    console.error(error instanceof Error ? error.message : String(error));
    process.exit(1);
  });
}

export { checkedCode };
