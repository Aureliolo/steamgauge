import {
  art,
  el,
  facts,
  go,
  invoke,
  language,
  make,
  page,
  roughly,
  set,
  share,
  verdictPill,
  whole,
} from './common.js';
import { queue } from './work.js';

/* Steam hands out 100 reviews a request, and the core asks a quarter second apart however many
   requests are out at once. */
const REVIEWS_PER_REQUEST = 100;
const PACE_SECONDS = 0.25;
const ALL_DIGITS = /^\d+$/u;
const STORE_APP_LINK = /store\.steampowered\.com\/app\/(?<id>\d+)/iu;
const COMMUNITY_APP_LINK = /steamcommunity\.com\/app\/(?<id>\d+)/iu;

function appIdIn(typed) {
  const text = typed.trim();
  if (ALL_DIGITS.test(text)) {
    return Number(text);
  }
  const linked = text.match(STORE_APP_LINK) ?? text.match(COMMUNITY_APP_LINK);
  return linked ? Number(linked.groups.id) : null;
}

const PAUSE = 300;

function searchAs(input, list, pick) {
  let timer = null;
  let asked = '';

  const show = (listings) => {
    list.replaceChildren(
      ...listings.slice(0, 8).map((listing) => {
        const choice = make(
          'button',
          'result',
          art(listing.app_id),
          make('span', 'result-name', listing.name),
          make('span', 'result-id', `App ${listing.app_id}`),
        );
        choice.type = 'button';
        choice.addEventListener('click', () => {
          list.replaceChildren();
          pick(listing.app_id);
        });
        return make('li', null, choice);
      }),
    );
  };

  const ask = async (words) => {
    asked = words;
    let listings;
    try {
      listings = await invoke('find_games', { words });
    } catch (failure) {
      if (asked === words) {
        list.replaceChildren(make('li', 'quiet', String(failure)));
      }
      return;
    }
    if (asked !== words) {
      return;
    }
    if (listings.length === 0) {
      list.replaceChildren(make('li', 'quiet', `Steam lists no game called “${words}”.`));
    } else {
      show(listings);
    }
  };

  input.addEventListener('input', () => {
    clearTimeout(timer);
    const typed = input.value.trim();
    if (typed.length < 2 || appIdIn(typed) !== null) {
      asked = '';
      list.replaceChildren();
      return;
    }
    timer = setTimeout(() => ask(typed), PAUSE);
  });

  return async () => {
    clearTimeout(timer);
    const typed = input.value.trim();
    const appId = appIdIn(typed);
    if (appId !== null) {
      list.replaceChildren();
      pick(appId);
      return;
    }
    if (typed.length < 2) {
      return;
    }
    const first = list.querySelector('.result');
    if (first && asked === typed) {
      first.click();
      return;
    }
    await ask(typed);
  };
}

let found = null;

function setUpFinder({ openGame }) {
  page('finder', el('finder'));

  const submitFinder = searchAs(el('appid'), el('finder-results'), lookUp);
  el('lookup-form').addEventListener('submit', (event) => {
    event.preventDefault();
    submitFinder();
  });

  const submitWelcome = searchAs(el('welcome-query'), el('welcome-results'), (appId) => {
    openFinder();
    lookUp(appId);
  });
  el('welcome-form').addEventListener('submit', (event) => {
    event.preventDefault();
    submitWelcome();
  });
  for (const example of el('welcome-examples').querySelectorAll('[data-example]')) {
    example.addEventListener('click', () => {
      el('welcome-query').value = example.dataset.example;
      el('welcome-query').dispatchEvent(new Event('input'));
      el('welcome-query').focus();
    });
  }

  el('start').addEventListener('click', () => {
    if (!found) {
      return;
    }
    const appId = found.app_id;
    queue({ app_id: appId, kind: 'download' });
    openGame(appId, found.name || null);
  });
  el('cancel').addEventListener('click', () => {
    el('found').hidden = true;
    el('appid').focus();
  });
}

function openFinder() {
  go('finder');
  el('found').hidden = true;
  el('finder-results').replaceChildren();
  set(el('lookup-note'), '');
  el('lookup-note').classList.remove('bad');
  el('appid').value = '';
  el('appid').focus();
}

async function lookUp(appId) {
  const note = el('lookup-note');
  note.classList.remove('bad');
  el('finder-results').replaceChildren();
  el('found').hidden = true;
  set(note, 'Asking Steam...');
  try {
    found = await invoke('look_up', { appId });
  } catch (failure) {
    note.classList.add('bad');
    set(note, String(failure));
    return;
  }
  set(note, '');
  set(el('found-name'), found.name || `App ${found.app_id}`);
  art(found.app_id, el('found-art'));
  el('found-verdict').replaceChildren(
    ...[verdictPill(found.verdict), make('span', 'quiet small', `App ${found.app_id}`)].filter(
      Boolean,
    ),
  );
  const total = found.positive + found.negative;
  const requests = Math.ceil(found.reviews / REVIEWS_PER_REQUEST);
  facts(el('found-facts'), [
    ['Reviews', whole.format(found.reviews), 'Steam will serve'],
    [
      'Recommending',
      share.format(found.positive / total),
      `${whole.format(found.positive)} of ${whole.format(total)}`,
    ],
  ]);
  let downloadNote = `About ${whole.format(requests)} requests, ${roughly(requests * PACE_SECONDS)}.`;
  if (found.unfinished) {
    downloadNote = 'Its last download is unfinished. Downloading again picks up where it stopped.';
  } else if (found.held) {
    downloadNote =
      'Already in your library. Update on its page fetches only what changed. Downloading again fetches every review, and the game then has to be read again.';
  }
  set(el('found-note'), downloadNote);
  let settings = null;
  try {
    settings = await invoke('settings');
  } catch {
    /* What happens after the download is a courtesy line. The download does not wait on it. */
  }
  set(
    el('found-then'),
    settings?.read_after_download
      ? `Once downloaded, ${
          settings.language ? `its ${language(settings.language)} reviews are` : 'every review is'
        } read. That can be changed in Settings.`
      : 'Once downloaded, the game is ready to read from its page.',
  );
  el('found').hidden = false;
}

export { appIdIn, openFinder, setUpFinder };
