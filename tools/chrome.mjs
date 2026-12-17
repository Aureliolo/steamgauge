// Chrome picks the debugging port: a fixed one collides with a Chrome that outlived its script.
import { spawn } from 'node:child_process';
import { existsSync } from 'node:fs';
import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import process from 'node:process';

const CANDIDATES = [
  process.env.CHROME_PATH,
  'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe',
  'C:\\Program Files (x86)\\Google\\Chrome\\Application\\chrome.exe',
  process.env.LOCALAPPDATA &&
    join(process.env.LOCALAPPDATA, 'Google', 'Chrome', 'Application', 'chrome.exe'),
  '/usr/bin/google-chrome',
  '/usr/bin/google-chrome-stable',
  '/usr/bin/chromium',
  '/usr/bin/chromium-browser',
  '/snap/bin/chromium',
  '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
];

function browser() {
  const found = CANDIDATES.filter(Boolean).find((path) => existsSync(path));
  if (!found) {
    throw new Error(
      `no Chrome found. Set CHROME_PATH, or install one of:\n  ${CANDIDATES.filter(Boolean).join('\n  ')}`,
    );
  }
  return found;
}

const sleep = (ms) =>
  new Promise((resolve) => {
    setTimeout(resolve, ms);
  });

const START_LIMIT_MS = 90_000;

const HIDDEN = 'steamgaugeCheckWentHidden';
const LEFT = 'steamgaugeCheckLeftForReload';

async function open(url, { prefix = 'steamgauge-check-' } = {}) {
  const profile = await mkdtemp(join(tmpdir(), prefix));
  const chrome = spawn(
    browser(),
    [
      '--headless=new',
      '--remote-debugging-port=0',
      `--user-data-dir=${profile}`,
      '--no-first-run',
      '--no-default-browser-check',
      '--disable-gpu',
      // A runner's /dev/shm is too small for Chrome's renderer, which then falls over silently.
      '--disable-dev-shm-usage',
      // Name resolution off also keeps out an extension a machine's policy force-installs, whose
      // sign-in page would sit in front of the page under test.
      '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1',
      url,
    ],
    { stdio: ['ignore', 'ignore', 'pipe'] },
  );
  let said = '';
  chrome.stderr.on('data', (chunk) => {
    said = `${said}${chunk}`.slice(-4000);
  });
  let stopped = null;
  chrome.once('exit', (code, signal) => {
    stopped = signal ? `killed by ${signal}` : `exited with ${code}`;
  });

  // A CI runner can need over twenty seconds to start Chrome with nothing wrong.
  const active = join(profile, 'DevToolsActivePort');
  const started = Date.now();
  while (Date.now() - started < START_LIMIT_MS) {
    // biome-ignore lint/performance/noAwaitInLoops: each poll reads the file as it is now
    const [port] = (await readText(active)).split('\n');
    if (port) {
      const took = (Date.now() - started) / 1000;
      if (took > 5) {
        console.error(`headless Chrome took ${took.toFixed(1)}s to open its debugging port`);
      }
      return { chrome, close: () => close(chrome, profile), port: Number(port) };
    }
    if (stopped) {
      await removeQuietly(profile);
      throw new Error(`headless Chrome ${stopped} before it opened a debugging port\n${said}`);
    }
    await sleep(100);
  }
  await close(chrome, profile);
  throw new Error(
    `headless Chrome never opened a debugging port in ${START_LIMIT_MS / 1000}s\n${said}`,
  );
}

async function close(chrome, profile) {
  chrome.kill();
  // Chrome holds its profile open for a moment after the signal, and Windows refuses to unlink
  // a file still open.
  const gone = new Promise((resolve) => {
    chrome.once('exit', resolve);
  });
  const forced = setTimeout(() => chrome.kill('SIGKILL'), 5000);
  await gone;
  clearTimeout(forced);
  await removeQuietly(profile);
}

async function readText(path) {
  try {
    return await readFile(path, 'utf8');
  } catch {
    return '';
  }
}

async function removeQuietly(path) {
  try {
    await rm(path, { force: true, recursive: true });
  } catch {
    // A profile that will not go is left for the temporary folder's own clean-up.
  }
}

async function debuggerUrl(port) {
  for (let attempt = 0; attempt < 80; attempt += 1) {
    try {
      // biome-ignore lint/performance/noAwaitInLoops: a retry starts only after the previous attempt failed
      const list = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
      const page = list.find((t) => t.type === 'page' && t.webSocketDebuggerUrl);
      if (page) {
        return page.webSocketDebuggerUrl;
      }
    } catch {
      // The port is open before the page target is listed, which is the usual first second.
    }
    await sleep(250);
  }
  throw new Error(`headless Chrome opened port ${port} but listed no page`);
}

async function connect(url) {
  const socket = new WebSocket(url);
  await new Promise((resolve, reject) => {
    socket.addEventListener('open', resolve, { once: true });
    socket.addEventListener('error', reject, { once: true });
  });
  let id = 0;
  const waiting = new Map();
  const asked = [];
  // A hidden page fires its timers once a minute, so a check on one crawls and then fails elsewhere.
  let hidden = false;
  socket.addEventListener('message', (event) => {
    const message = JSON.parse(event.data);
    if (message.method === 'Network.requestWillBeSent') {
      asked.push(message.params.request.url);
    }
    if (message.method === 'Runtime.bindingCalled' && message.params.name === HIDDEN) {
      hidden = true;
    }
    if (!Number.isInteger(message.id)) {
      return;
    }
    const settle = waiting.get(message.id);
    if (typeof settle === 'function') {
      waiting.delete(message.id);
      settle(message);
    }
  });
  const send = (method, params) =>
    new Promise((resolve) => {
      id += 1;
      waiting.set(id, resolve);
      socket.send(JSON.stringify({ id, method, params }));
    });
  const evaluate = async (expression) => {
    if (hidden) {
      let pages = [];
      try {
        const reply = await fetch(`${new URL(url).origin.replace('ws:', 'http:')}/json/list`);
        pages = (await reply.json()).filter((t) => t.type === 'page').map((t) => t.url);
      } catch {
        // The list is only for the message, so a failure to fetch it leaves it empty.
      }
      throw new Error(
        `the page under test went hidden; the browser's pages:\n  ${pages.join('\n  ')}`,
      );
    }
    return send('Runtime.evaluate', { awaitPromise: true, expression, returnByValue: true });
  };
  // A page being left goes hidden on its way out, and by then its binding may be gone too.
  const watch = `{
    let leaving = false;
    addEventListener("pagehide", () => { leaving = true; });
    const tell = () => {
      if (!leaving && document.visibilityState === "hidden" && typeof ${HIDDEN} === "function") {
        ${HIDDEN}("");
      }
    };
    document.addEventListener("visibilitychange", tell);
    tell();
  }`;
  await send('Runtime.addBinding', { name: HIDDEN });
  await send('Runtime.enable', {});
  await send('Page.addScriptToEvaluateOnNewDocument', { source: watch });
  await send('Runtime.evaluate', { expression: watch });
  // Page.reload answers while a command can still reach the page being left, so a mark on the
  // old page tells the two apart.
  const reload = async () => {
    await evaluate(`window.${LEFT} = true`);
    await send('Page.reload', { ignoreCache: true });
    for (let attempt = 0; attempt < 400; attempt += 1) {
      // biome-ignore lint/performance/noAwaitInLoops: each poll must finish before the next is sent, since the loop waits for the page to change.
      const there = await evaluate(`window.${LEFT} !== true && document.readyState !== 'loading'`);
      if (there.result?.result?.value === true) {
        return;
      }
      await sleep(25);
    }
    throw new Error('the page was never replaced by its reload');
  };
  return { asked, evaluate, reload, send, socket };
}

export { browser, connect, debuggerUrl, open, sleep };
