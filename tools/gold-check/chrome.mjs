import { connect as attach, sleep } from '../chrome.mjs';

export async function connect(url) {
  const driven = await attach(url);
  return {
    ...driven,
    async ready() {
      for (let attempt = 0; attempt < 80; attempt += 1) {
        // biome-ignore lint/performance/noAwaitInLoops: each poll must finish before the next is sent, since the loop waits for the page to change.
        const there = await driven.evaluate(
          "document.readyState === 'complete' && " +
            "!!document.querySelector('button.pick, button[data-acceptable]')",
        );
        if (there.result?.result?.value === true) {
          return true;
        }
        await sleep(250);
      }
      return false;
    },
  };
}
