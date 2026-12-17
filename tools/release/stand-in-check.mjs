// The program is run rather than searched: on Linux short names are built from immediate stores.
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { createServer } from 'node:net';
import process from 'node:process';
import { isMain } from './github.mjs';

const NOWHERE = 'http://127.0.0.1:9';

const LIMIT_MS = 60_000;

const PROXIES = [
  'HTTP_PROXY',
  'HTTPS_PROXY',
  'ALL_PROXY',
  'http_proxy',
  'https_proxy',
  'all_proxy',
];

function listener() {
  return new Promise((resolve) => {
    let heard = 0;
    const server = createServer((socket) => {
      heard += 1;
      socket.destroy();
    });
    server.listen(0, '127.0.0.1', () => {
      resolve({
        origin: `http://127.0.0.1:${server.address().port}`,
        heard: () => heard,
        close: () => once(server.close(), 'close'),
      });
    });
  });
}

function ran(command, changes) {
  const environment = { ...process.env };
  for (const name of [...PROXIES, 'NO_PROXY', 'no_proxy', 'STEAMGAUGE_STAND_IN']) {
    delete environment[name];
  }
  Object.assign(environment, changes);
  const [program, ...args] = command;
  return new Promise((resolve, reject) => {
    const child = spawn(program, [...args, 'update'], {
      env: environment,
      stdio: 'ignore',
      timeout: LIMIT_MS,
      windowsHide: true,
    });
    child.on('error', reject);
    child.on('exit', () => resolve());
  });
}

function behind(origin) {
  return Object.fromEntries(PROXIES.map((name) => [name, origin]));
}

async function heardFrom(command) {
  const proxy = await listener();
  await ran(command, behind(proxy.origin));
  await proxy.close();

  const standIn = await listener();
  await ran(command, {
    ...behind(NOWHERE),
    NO_PROXY: '127.0.0.1',
    no_proxy: '127.0.0.1',
    STEAMGAUGE_STAND_IN: standIn.origin,
  });
  await standIn.close();
  return { seen: proxy.heard(), standIn: standIn.heard() };
}

if (isMain(import.meta.url)) {
  const [program, ...rest] = process.argv.slice(2);
  if (program === undefined || rest.length > 0) {
    console.error('usage: stand-in-check.mjs <program>');
    process.exitCode = 2;
  } else {
    const { seen, standIn } = await heardFrom([program]);
    if (seen === 0) {
      console.error(
        `${program} sent no request through the proxy, so this cannot tell what it reads.`,
      );
      process.exitCode = 2;
    } else if (standIn > 0) {
      console.error(
        `${program} asked the origin STEAMGAUGE_STAND_IN names, which only a debug build may.`,
      );
      process.exitCode = 1;
    } else {
      console.log(`${program} ignores STEAMGAUGE_STAND_IN.`);
    }
  }
}

export { heardFrom };
