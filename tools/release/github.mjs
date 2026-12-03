// GitHub's REST API for the release workflows. Only a status below 500 is an answer: a 503 read as absent would
// call a taken tag free and retry creating an existing one. Anything else is retried, and named if it keeps failing.
import { realpathSync } from 'node:fs';
import process from 'node:process';
import { pathToFileURL } from 'node:url';

const ATTEMPTS = 5;
const FIRST_PAUSE_MS = 5000;

// Resolves with whatever came back, errors included.
export function askGitHub(token) {
  return async (method, path, body) => {
    const response = await fetch(`https://api.github.com${path}`, {
      headers: {
        accept: 'application/vnd.github+json',
        authorization: `Bearer ${token}`,
        'x-github-api-version': '2022-11-28',
        ...(body === undefined ? {} : { 'content-type': 'application/json' }),
      },
      method,
      ...(body === undefined ? {} : { body: JSON.stringify(body) }),
    });
    const text = await response.text();
    let parsed = text;
    try {
      parsed = JSON.parse(text);
    } catch {
      // Kept as text: an error page from a proxy is still worth printing.
    }
    return { body: parsed, status: response.status };
  };
}

export const pause = (ms) =>
  new Promise((resolve) => {
    setTimeout(resolve, ms);
  });

export async function answered(ask, wait, doing) {
  let last = '';
  for (let attempt = 1; attempt <= ATTEMPTS; attempt += 1) {
    try {
      // biome-ignore lint/performance/noAwaitInLoops: a retry is made only after the previous attempt failed
      const answer = await ask();
      if (answer.status < 500) {
        return answer;
      }
      last = `HTTP ${answer.status}: ${JSON.stringify(answer.body)}`;
    } catch (error) {
      last = error instanceof Error ? error.message : String(error);
    }
    if (attempt < ATTEMPTS) {
      console.error(`${doing}: attempt ${attempt} got ${last}; asking again.`);
      await wait(FIRST_PAUSE_MS * attempt);
    }
  }
  throw new Error(`${doing} failed on all ${ATTEMPTS} attempts; the last got ${last}`);
}

export function fromEnvironment() {
  const repository = process.env.GH_REPO ?? process.env.GITHUB_REPOSITORY;
  const token = process.env.GH_TOKEN ?? process.env.GITHUB_TOKEN;
  if (!(repository && token)) {
    throw new Error('GH_REPO (or GITHUB_REPOSITORY) and GH_TOKEN must both be set.');
  }
  return { repository, token };
}

export function isMain(url) {
  return process.argv[1] !== undefined && url === pathToFileURL(realpathSync(process.argv[1])).href;
}
