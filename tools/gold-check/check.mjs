import { resolve } from 'node:path';
import process from 'node:process';
import { pathToFileURL } from 'node:url';
import { debuggerUrl, open, sleep } from '../chrome.mjs';
import { connect } from './chrome.mjs';

const PROBE = `(function () {
  var wrong = [];
  var check = function (claim, ok) { if (!ok) { wrong.push(claim); } };
  var press = function (key) {
    document.dispatchEvent(new KeyboardEvent('keydown', { key: key, bubbles: true }));
  };
  var at = function () {
    return Number(/^(\\d+) of/.exec(document.querySelector('header.bar .count').textContent)[1]);
  };
  var answeredCount = function () {
    return Number(/(\\d+) answered/.exec(document.querySelector('header.bar .count').textContent)[1]);
  };

  var data = JSON.parse(document.getElementById('data').textContent);
  check('the page carries no questions', data.questions && data.questions.length > 0);
  check('the page carries no category sheet', data.categories && data.categories.length > 20);

  check('nothing is rendered', document.querySelectorAll('button.pick').length > 0);

  var shortcuts = Array.prototype.map.call(
    document.querySelectorAll('button.pick kbd'), function (k) { return k.textContent; }
  );
  check('a category has no keyboard shortcut', shortcuts.every(function (k) { return k.length === 1; }));
  check('two categories share a keyboard shortcut',
    new Set(shortcuts).size === shortcuts.length);
  check('there are fewer shortcuts than categories', shortcuts.length === data.categories.length);

  var buttons = document.querySelectorAll('button.pick');
  var wanted = buttons[buttons.length - 1];
  var wantedId = wanted.getAttribute('data-subject');
  press(wanted.querySelector('kbd').textContent);
  var chosen = document.querySelector('button.pick.chosen');
  check('a shortcut picks a different category from the one it is printed on',
    chosen && chosen.getAttribute('data-subject') === wantedId);
  check('the sheet is not on the page to consult',
    document.querySelectorAll('details.sheet dt').length === data.categories.length);

  var mark = document.querySelector('.review mark');
  check('the claim is not marked inside its review', !!mark);
  if (mark) {
    check('the mark is not the claim itself',
      mark.textContent.trim() === data.questions[0].claim.trim());
  }


  if (!data.questions[0].shown) {
    check('a blind question shows an answer', document.querySelectorAll('.shown').length === 0);
  }

  var first = at();
  document.querySelector('button.pick').click();
  check('picking a subject alone advances the page', at() === first);
  check('picking a subject does not mark it chosen',
    document.querySelectorAll('button.pick.chosen').length === 1);

  document.querySelector('button.tone[data-tone="praise"]').click();
  check('a complete answer does not advance the page', at() === first + 1);

  var second = at();
  var letter = document.querySelector('button.pick kbd').textContent;
  press(letter);
  press('1');
  check('the keyboard does not answer a claim', at() === second + 1);

  press('ArrowLeft');
  check('the left arrow does not go back', at() === second);

  check('an answered claim does not show its answer again',
    document.querySelectorAll('button.pick.chosen').length === 1 &&
    document.querySelectorAll('button.tone.chosen').length >= 1);

  press('ArrowRight');
  press('ArrowRight');
  var third = at();
  press('0');
  check('flagging a claim moved the page', at() === third);
  var picked = document.querySelector('button.pick kbd').textContent;
  press(picked);
  press('1');
  check('answering a flagged claim left the page where it was', at() === third + 1);

  press('ArrowLeft');
  check('the flagged claim does not come back', at() === third);
  check('a flagged claim does not show it is flagged',
    document.querySelectorAll('button.tone.chosen').length >= 2);
  press('0');
  check('flagging an answered claim carried the page away from it', at() === third);

  press('ArrowLeft');
  var hole = at();
  var overlooked = document.querySelector('button.pick kbd').textContent;
  press(overlooked);
  press('1');
  check('answering walked onto a claim that had already been answered', at() === hole + 2);

  var half = at();
  var counted = answeredCount();
  press(document.querySelector('button.pick kbd').textContent);
  check('a subject without a polarity was counted as an answer', answeredCount() === counted);
  press('ArrowRight');
  check('the right arrow does not move on from a half answer', at() === half + 1);
  press('ArrowRight');
  press(document.querySelector('button.pick kbd').textContent);
  press('1');
  check('the page did not come back to the half-answered claim', at() === half);
  check('finishing another claim counted the half-answered one', answeredCount() === counted + 1);

  var kept = Object.keys(localStorage).filter(function (k) { return k.indexOf('steamgauge-gold') === 0; });
  check('nothing is kept for the next sitting', kept.length === 1);
  var held = JSON.parse(localStorage.getItem(kept[0]) || '{}');
  check('fewer answers were kept than were given', Object.keys(held).length >= 2);
  var one = held[Object.keys(held)[0]];
  ['app_id', 'review_id', 'index', 'subject', 'polarity'].forEach(function (field) {
    check('a kept answer has no ' + field, one[field] !== undefined);
  });

  var data = JSON.parse(document.getElementById('data').textContent);
  var out = window.__exportForCheck ? window.__exportForCheck() : null;
  check('the page will not hand its answers over for checking', out !== null);
  check('nothing was exported, so the stamp went unchecked', out !== null && out.length > 0);
  if (out && out.length) {
    check('an exported answer does not say which sheet it answered', out[0].sheet === data.taxonomy);
    check('an exported answer does not say who gave it', out[0].by === data.for && !!data.for);
    var asked = {};
    data.questions.forEach(function (question) {
      asked[question.app_id + '#' + question.review_id + '#' + question.index] = true;
    });
    check('an exported answer names a claim the page never asked about',
      out.every(function (answer) {
        return asked[answer.app_id + '#' + answer.review_id + '#' + answer.index] === true;
      }));
  }

  check('the progress bar never moves',
    parseFloat(document.querySelector('.progress i').style.width) > 0);

  var sheet = document.querySelector('details.sheet');
  sheet.open = true;
  sheet.dispatchEvent(new Event('toggle'));
  document.querySelector('button.pick').click();
  document.querySelector('button.tone[data-tone="neutral"]').click();
  check('the category sheet shuts itself when a claim is answered',
    document.querySelector('details.sheet').open === true);

  return wrong;
})()`;

const MARKS = `(function () {
  var data = JSON.parse(document.getElementById('data').textContent);
  var wrong = [];
  // An HTML parser turns every carriage return in a text node into a newline, so both sides are
  // put in that shape.
  var same = function (text) { return String(text).replace(/\\r\\n?/g, '\\n'); };
  for (var i = 0; i < data.questions.length; i += 1) {
    var shown = document.querySelector('.review mark');
    if (!shown) { wrong.push(i + ' has no mark at all'); break; }
    if (same(shown.textContent) !== same(data.questions[i].claim)) {
      wrong.push(i + ' marks ' + JSON.stringify(shown.textContent.slice(0, 30)) +
                 ' where the claim is ' + JSON.stringify(data.questions[i].claim.slice(0, 30)));
    }
    var was = data.questions[i].was;
    var rules = document.querySelectorAll('.rules p');
    if (was) {
      var named = [was.subject]
        .concat((data.questions[i].shown || []).map(function (s) { return s.subject; }))
        .concat(data.questions[i].offered ? [data.questions[i].offered] : []);
      var distinct = named.filter(function (id, at) { return named.indexOf(id) === at; });
      if (document.body.textContent.indexOf('You said:') === -1) wrong.push(i + ' hides the first answer');
      if (rules.length !== distinct.length) {
        wrong.push(i + ' shows ' + rules.length + ' rules for ' + distinct.length + ' categories named');
      }
      var boundaryOf = {};
      data.categories.forEach(function (c) { boundaryOf[c.id] = c.boundary || ''; });
      distinct.forEach(function (id) {
        if (boundaryOf[id] && document.body.textContent.indexOf(boundaryOf[id].slice(0, 40)) === -1) {
          wrong.push(i + ' does not show the rule for ' + id);
        }
      });
    } else if (rules.length) {
      wrong.push(i + ' shows rules on a question that is not a re-judgement');
    }
    if (i + 1 < data.questions.length) {
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
    }
  }
  return wrong;
})()`;

const TAKE = `(function () {
  var wrong = [];
  var data = JSON.parse(document.getElementById('data').textContent);
  var press = function (key) {
    document.dispatchEvent(new KeyboardEvent('keydown', { key: key, bubbles: true }));
  };
  var at = function () {
    return Number(/^(\\d+) of/.exec(document.querySelector('header.bar .count').textContent)[1]);
  };
  var answeredCount = function () {
    return Number(/(\\d+) answered/.exec(document.querySelector('header.bar .count').textContent)[1]);
  };
  var target = -1;
  for (var i = 0; i < data.questions.length; i += 1) {
    if (data.questions[i].was) { target = i; break; }
  }
  if (target === -1) { return ['the fixture has no re-judgement to drive']; }
  while (at() < target + 1) press('ArrowRight');
  var takes = document.querySelectorAll('button.take');
  if (takes.length !== (data.questions[target].shown || []).length + 1) {
    wrong.push('a re-judgement offers ' + takes.length + ' answers to take');
  }
  var before = answeredCount();
  var chosen = takes[takes.length - 1];
  var subject = chosen.getAttribute('data-subject');
  chosen.click();
  if (answeredCount() !== before + 1) wrong.push('taking a shown answer did not answer the claim');
  if (at() !== target + 2) wrong.push('taking a shown answer did not move the page on');
  var kept = JSON.parse(localStorage.getItem(Object.keys(localStorage).filter(function (k) { return k.indexOf('steamgauge-gold') === 0; })[0]) || '{}');
  var row = kept[Object.keys(kept)[0]] || {};
  if (row.subject !== subject || !row.polarity) wrong.push('the taken answer was kept without both halves');
  if (!row.rejudged) wrong.push('an answer given with the rule in view is not marked as one');
  press('ArrowLeft');
  press('ArrowLeft');
  press('ArrowLeft');
  press('ArrowLeft');
  if (document.querySelectorAll('button.take').length) wrong.push('a split question offers its answers as buttons');
  localStorage.clear();
  return wrong;
})()`;

const RELOADED = `(function () {
  var wrong = [];
  var kept = Object.keys(localStorage).filter(function (k) { return k.indexOf('steamgauge-gold') === 0; });
  if (kept.length !== 1) {
    return ['answers did not survive a reload, with the browser holding ' +
      (Object.keys(localStorage).join(', ') || 'nothing')];
  }
  var held = JSON.parse(localStorage.getItem(kept[0]) || '{}');
  if (Object.keys(held).length < 2) { wrong.push('answers were lost across a reload'); }
  var shown = document.querySelector('header.bar .count');
  if (!shown || shown.textContent.indexOf('answered') === -1) {
    wrong.push('the page does not say how much is answered');
  }
  if (shown && /^1 of /.test(shown.textContent)) {
    wrong.push('a reload starts again at the first claim rather than the first unanswered one');
  }
  return wrong;
})()`;

const EMPTIED = `(function () {
  var kept = Object.keys(localStorage).filter(function (k) { return k.indexOf('steamgauge-gold') === 0; });
  if (kept.length !== 1) return null;
  var name = kept[0];
  var held = JSON.parse(localStorage.getItem(name) || '{}');
  var rows = Object.keys(held).map(function (k) { return held[k]; })
    .filter(function (row) { return row && row.subject; });
  localStorage.removeItem(name);
  return { name: name, rows: rows };
})()`;

const restoring = (saved) => `(function () {
  var name = ${JSON.stringify(saved?.name ?? '')};
  var rows = ${JSON.stringify(saved?.rows ?? [])};
  if (!rows.length) { return Promise.resolve(['no answered claim to restore']); }
  var input = document.getElementById('restore');
  if (!input) { return Promise.resolve(['the page offers no way to load answers back']); }

  var stranger = { app_id: 999999, review_id: 'not-in-this-draw', index: 0, subject: 'price',
                   polarity: 'praise', ambiguous: false, split_wrong: false, unsure: false };
  var first = rows[0];
  var firstKey = first.app_id + '#' + first.review_id + '#' + first.index;
  var other = Object.assign({}, first, { by: 'someone-else',
                                         subject: first.subject === 'price' ? 'story' : 'price' });
  var transfer = new DataTransfer();
  transfer.items.add(new File([JSON.stringify(rows.concat([stranger, other]))], 'gold-answers.json',
                              { type: 'application/json' }));
  input.files = transfer.files;
  input.dispatchEvent(new Event('change', { bubbles: true }));

  return new Promise(function (done) {
    setTimeout(function () {
      var wrong = [];
      var back = JSON.parse(localStorage.getItem(name) || '{}');
      if (Object.keys(back).length !== rows.length) {
        wrong.push('loading an exported file back restored ' + Object.keys(back).length +
                   ' of ' + rows.length + ' answers');
      }
      if (back['999999#not-in-this-draw#0']) {
        wrong.push('an answer from another draw was taken into this one');
      }
      if (back[firstKey] && back[firstKey].subject !== first.subject) {
        wrong.push("somebody else's answer replaced the page's own");
      }
      var said = document.querySelector('.note.loaded');
      if (!said) {
        wrong.push('the page does not say what it loaded');
      } else if (said.textContent.indexOf('ignored') === -1) {
        wrong.push('the page does not say it ignored an answer from another draw');
      }
      done(wrong);
    }, 400);
  });
})()`;

const NARROW = `(function () {
  var wrong = [];
  if (document.documentElement.scrollWidth > window.innerWidth + 1) {
    wrong.push('the page scrolls sideways on a phone');
  }
  var claim = document.querySelector('.claim');
  if (claim && claim.getBoundingClientRect().right > window.innerWidth + 1) {
    wrong.push('the claim runs off the side of a phone');
  }
  return wrong;
})()`;

const file = resolve(process.argv[2] ?? 'sample-gold.html');
const page = pathToFileURL(file).href;

const chrome = await open(page, { prefix: 'steamgauge-gold-check-' });

let failed = true;
try {
  const { socket, send, asked, evaluate, ready, reload } = await connect(
    await debuggerUrl(chrome.port),
  );
  await send('Network.enable', {});
  await reload();
  await ready();

  const fetched = asked.filter((url) => url !== page);

  const taken = (await evaluate(TAKE)).result?.result?.value ?? [
    'taking an answer could not be driven',
  ];
  await reload();
  await ready();
  const marks = (await evaluate(MARKS)).result?.result?.value ?? ['the marks could not be read'];
  await reload();
  await ready();

  const answer = await evaluate(PROBE);
  const wrong = [
    ...marks,
    ...(answer.result?.result?.value ?? ['the page could not be driven at all']),
  ];

  await reload();
  await ready();
  const again = (await evaluate(RELOADED)).result?.result?.value ?? [];

  const saved = (await evaluate(EMPTIED)).result?.result?.value ?? null;
  await reload();
  await ready();
  const restored = saved
    ? ((await evaluate(restoring(saved))).result?.result?.value ?? [
        'loading answers back could not be driven',
      ])
    : ['nothing was stored to restore from'];

  await send('Emulation.setDeviceMetricsOverride', {
    deviceScaleFactor: 1,
    height: 900,
    mobile: true,
    width: 420,
  });
  await sleep(250);
  const narrow = (await evaluate(NARROW)).result?.result?.value ?? [];

  const all = [...taken, ...wrong, ...again, ...restored, ...narrow];
  if (fetched.length > 0) {
    all.push(`the page fetched ${fetched.length}: ${fetched.join(', ')}`);
  }

  if (all.length > 0) {
    console.error(`${file}\n  ${all.join('\n  ')}`);
  } else {
    console.log(`${file}: adjudication page keeps every promise it makes`);
    failed = false;
  }
  socket.close();
} finally {
  await chrome.close();
}

process.exit(failed ? 1 : 0);
