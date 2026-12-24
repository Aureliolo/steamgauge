import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import process from 'node:process';
import { pathToFileURL } from 'node:url';
import { audit } from '../accessibility.mjs';
import { connect, debuggerUrl, open, sleep } from '../chrome.mjs';

const PROBE = `(function () {
  var wrong = [];
  var check = function (claim, ok) { if (!ok) { wrong.push(claim); } };
  var visible = function (selector) {
    return Array.prototype.filter.call(document.querySelectorAll(selector), function (el) {
      return !el.classList.contains('filtered-out');
    }).length;
  };

  check('the stylesheet is never told scripting works', document.documentElement.classList.contains('js'));

  var panels = document.querySelectorAll('table.categories tbody tr.panel');
  check('there is no evidence to fold', panels.length > 0);
  check('panels do not start folded', Array.prototype.every.call(panels, function (p) { return p.hidden; }));

  var form = document.querySelector('[data-filter]');
  var input = document.querySelector('[data-filter-input]');
  var count = document.querySelector('[data-filter-count]');
  check('the filter is never revealed', form && form.hidden === false);
  if (input && count) {
    var everything = count.textContent;
    var rows = visible('table.categories tbody tr.row');
    var matrix = visible('table.matrix tbody tr');
    var corpora = document.querySelectorAll('table.corpora tbody tr').length;
    check('nothing is on screen to filter', rows > 0);

    input.value = 'price';
    input.dispatchEvent(new Event('input'));
    check('filtering narrows no category table', visible('table.categories tbody tr.row') < rows);
    check('filtering narrows no cross-game matrix',
      matrix === 0 || visible('table.matrix tbody tr') < matrix);
    check('filtering takes games out of the table comparing the corpora',
      visible('table.corpora tbody tr') === corpora);
    check('a filtered row keeps its panel on screen', (function () {
      return Array.prototype.every.call(panels, function (p) {
        var row = p.previousElementSibling;
        return !row || row.classList.contains('filtered-out') === p.classList.contains('filtered-out');
      });
    })());
    var left = Array.prototype.filter.call(
      document.querySelectorAll('table.categories tbody tr.row'),
      function (r) { return !r.classList.contains('filtered-out'); }
    );
    check('a filter keeps rows that do not match it', left.every(function (r) {
      return r.getAttribute('data-name').indexOf('price') !== -1;
    }));

    input.value = 'zzzzzz';
    input.dispatchEvent(new Event('input'));
    check('a filter matching nothing leaves rows on screen', visible('table.categories tbody tr.row') === 0);
    check('a filter matching nothing says nothing', count.textContent.length > 0);

    input.value = '';
    input.dispatchEvent(new Event('input'));
    check('clearing the filter loses rows', visible('table.categories tbody tr.row') === rows);
    check('clearing the filter rewords the count', count.textContent === everything);
  }

  var row = document.querySelector('tr.row[data-expands]');
  var panel = row && document.getElementById(row.getAttribute('data-expands'));
  var button = row && row.querySelector('button.disclose');
  check('no row has a control to open it', Boolean(button));
  if (panel && button) {
    check('a row was given a role that stops it being a row', row.getAttribute('role') === null);
    check('the control does not say what it opens',
      button.getAttribute('aria-controls') === panel.id);
    check('the control does not start shut', button.getAttribute('aria-expanded') === 'false');
    check('the control is empty', button.textContent.trim().length > 0);

    row.click();
    check('opening a row shows nothing', panel.hidden === false);
    check('an opened row does not say so', button.getAttribute('aria-expanded') === 'true');
    check('opening one row opens others', Array.prototype.filter.call(panels, function (p) {
      return !p.hidden;
    }).length === 1);
    var quoted = panel.querySelector('.text p') || panel.querySelector('p');
    if (quoted) {
      check('a quoted review is laid out wider than the screen it is read on',
        Math.round(quoted.getBoundingClientRect().width) <= document.documentElement.clientWidth);
    }

    row.click();
    check('a row cannot be closed again', panel.hidden === true);

    var selection = window.getSelection();
    var range = document.createRange();
    range.selectNodeContents(row);
    selection.removeAllRanges();
    selection.addRange(range);
    row.click();
    check('copying a number out of a row folds it away', panel.hidden === true);
    selection.removeAllRanges();

    button.focus();
    check('the control cannot be reached by keyboard', document.activeElement === button);
    button.click();
    check('activating the control does not open the row', panel.hidden === false);
    button.click();
    check('activating the control twice does not close the row', panel.hidden === true);
  }

  var table = document.querySelector('table.categories');
  var button = table && table.querySelector('thead th.num button.sort');
  if (button) {
    button.click();
    var values = [];
    var paired = true;
    Array.prototype.forEach.call(table.tBodies[0].rows, function (r) {
      if (!r.classList.contains('row')) { return; }
      var id = r.getAttribute('data-expands');
      if (id && (!r.nextElementSibling || r.nextElementSibling.id !== id)) { paired = false; }
      var cell = r.children[1];
      if (cell && cell.getAttribute('data-value') !== null) {
        values.push(parseFloat(cell.getAttribute('data-value')));
      }
    });
    check('sorting separates a row from its own evidence', paired);
    check('sorting a number column does not sort it', values.every(function (v, i) {
      return i === 0 || values[i - 1] >= v;
    }));
    check('a sorted column does not say which way', button.parentNode.getAttribute('aria-sort') === 'descending');

    var byName = table.querySelector('thead th:not(.num) button.sort');
    if (byName) {
      byName.click();
      var names = [];
      Array.prototype.forEach.call(table.tBodies[0].rows, function (r) {
        if (r.classList.contains('row')) { names.push(r.getAttribute('data-name')); }
      });
      check('sorting by category does not sort by category name', names.every(function (n, i) {
        return i === 0 || names[i - 1] <= n;
      }));
    }
  }

  var corpora = document.querySelector('table.corpora');
  var bySize = corpora && corpora.querySelector('thead th.num button.sort');
  if (bySize) {
    bySize.click();
    var sizes = [];
    Array.prototype.forEach.call(corpora.tBodies[0].rows, function (r) {
      var cell = r.children[1];
      if (cell && cell.getAttribute('data-value') !== null) {
        sizes.push(parseFloat(cell.getAttribute('data-value')));
      }
    });
    check('the corpora do not reorder by size', sizes.length > 1 && sizes.every(function (v, i) {
      return i === 0 || sizes[i - 1] >= v;
    }));
  }

  check('the page itself pans sideways',
    document.documentElement.scrollWidth <= document.documentElement.clientWidth);

  var out = document.querySelectorAll('a[target="_blank"]');
  check('nothing on the page links back to where its numbers came from', out.length > 0);
  check('a link opens a window that can reach back into this page', Array.prototype.every.call(
    out,
    function (a) {
      var rel = a.getAttribute('rel') || '';
      return rel.indexOf('noopener') !== -1 && rel.indexOf('noreferrer') !== -1;
    }
  ));

  var levels = Array.prototype.map.call(
    document.querySelectorAll('h1, h2, h3, h4, h5, h6'),
    function (h) { return Number(h.tagName.slice(1)); }
  );
  check('the page has no headings at all', levels.length > 0);
  check('the page does not start at its own title', levels[0] === 1);
  check('a heading level is skipped', levels.every(function (level, index) {
    return index === 0 || level <= levels[index - 1] + 1;
  }));

  var named = function (el) {
    var label = el.getAttribute('aria-label');
    if (label && label.trim().length > 0) { return true; }
    if (el.id) {
      var tag = document.querySelector('label[for="' + el.id + '"]');
      if (tag && tag.textContent.trim().length > 0) { return true; }
    }
    return el.textContent.replace(/\\s+/g, ' ').trim().length > 0;
  };
  var nameless = [];
  Array.prototype.forEach.call(
    document.querySelectorAll('button, a[href], input, summary, svg[role="img"]'),
    function (el) {
      if (!named(el)) { nameless.push(el.tagName.toLowerCase() + '.' + (el.className.baseVal || el.className || '?')); }
    }
  );
  check('something on the page can be used and not named: ' + nameless.join(', '), nameless.length === 0);

  var bars = document.querySelectorAll('figure.timeline rect.bar');
  check('the chart has no months in it', bars.length > 1);
  if (bars.length > 1) {
    var drawn = {};
    var box = null;
    Array.prototype.forEach.call(bars, function (bar) {
      box = bar.getBoundingClientRect();
      drawn[Math.round(box.height)] = true;
    });
    check('every month in the chart is drawn the same height', Object.keys(drawn).length > 1);
    var chart = document.querySelector('figure.timeline svg').getBoundingClientRect();
    check('the tallest month does not reach the top of the chart',
      Math.max.apply(null, Object.keys(drawn).map(Number)) >= chart.height * 0.9);
  }

  var markers = document.querySelectorAll('figure.timeline line.update');
  check('the timeline marks no update', markers.length > 0);
  Array.prototype.forEach.call(markers, function (marker) {
    var svg = marker.ownerSVGElement.getBoundingClientRect();
    var line = marker.getBoundingClientRect();
    check('an update is drawn off its chart',
      line.left >= svg.left - 1 && line.right <= svg.right + 1 && line.height >= svg.height * 0.9);
  });
  var timelines = document.querySelectorAll('figure.timeline');
  Array.prototype.forEach.call(timelines, function (figure) {
    var section = figure.closest('section.game');
    var marked = figure.querySelectorAll('line.update').length;
    var listed = section.querySelectorAll('ol.updates-list li').length;
    check('an update on the chart is not in the list under it', marked <= listed);
  });
  var listedUpdates = document.querySelectorAll('ol.updates-list li');
  check('no update is listed', listedUpdates.length > 0);
  check('an update is listed without its date, its post on Steam and what changed across it',
    Array.prototype.every.call(listedUpdates, function (item) {
      var post = item.querySelector('a[href^="https://store.steampowered.com/news/externalpost/steam_community_announcements/"]');
      return item.querySelector('.when') && post && post.textContent.trim().length > 0 &&
        item.querySelector('.said') && item.querySelector('.said').textContent.trim().length > 0;
    }));
  var findings = document.querySelectorAll('.update-around');
  check('no update is set out before and after', findings.length > 0);
  check('an update set out is not one of those listed', Array.prototype.every.call(findings, function (one) {
    var href = one.querySelector('h4 a').getAttribute('href');
    return Array.prototype.some.call(one.closest('section.game').querySelectorAll('ol.updates-list a'),
      function (a) { return a.getAttribute('href') === href; });
  }));
  check('an update set out does not say how many reviews either side it rests on',
    Array.prototype.every.call(findings, function (one) {
      return /\\d+ reviews in the 28 days before, \\d+ in /.test(one.textContent);
    }));
  var changes = document.querySelectorAll('.update-around li.change');
  check('no change across an update is shown', changes.length > 0);
  check('a change across an update is shown without the share on each side',
    Array.prototype.every.call(changes, function (li) {
      return /from \\d+(\\.\\d)?% to \\d+(\\.\\d)?%/.test(li.textContent);
    }));
  var withoutIntervals = document.body.textContent
    .replace(/\\d+(\\.\\d)?% of the time, somewhere in \\[[^\\]]*%[^\\]]*\\]/g, '')
    .replace(/\\d+(\\.\\d)?% \\([^()]*\\d% to [^()]*\\)/g, '')
    .replace(/\\[[^\\]]*%[^\\]]*\\]/g, '')
    .replace(/\\([^()]*\\d% to [^()]*\\)/g, '');
  check('a share from 10% to 90% is written in whole points outside an interval',
    !/(^|[^\\d.])([1-8]\\d\\.\\d|90\\.0)%/.test(withoutIntervals));
  check('an update that changed nothing does not say so',
    Array.prototype.some.call(findings, function (one) { return /Nothing changed beyond chance/.test(one.textContent); }));

  var more = document.querySelector('[data-expands-text]');
  check('no long review offers the rest of itself', Boolean(more));
  if (more) {
    var text = more.previousElementSibling;
    var said = more.textContent;
    more.click();
    check('showing the rest of a review does not unclip it', text.classList.contains('open'));
    check('the control does not say the review is open',
      more.getAttribute('aria-expanded') === 'true');
    check('the control still offers what it has already done', more.textContent !== said);
    more.click();
    check('a review cannot be clipped again', !text.classList.contains('open'));
  }

  var link = document.querySelector('.headline a[href^="#panel-"]');
  check('the finding leads nowhere', Boolean(link));
  if (link) {
    var target = document.getElementById(link.getAttribute('href').slice(1));
    check('the finding points at nothing', Boolean(target));
    if (target) {
      if (input) {
        input.value = 'zzzzzz';
        input.dispatchEvent(new Event('input'));
        check('the filter did not narrow the target away', target.classList.contains('filtered-out'));
      }
      window.location.hash = link.getAttribute('href');
      window.dispatchEvent(new HashChangeEvent('hashchange'));
      check('a link into the evidence lands on a row the filter is still hiding',
        !target.classList.contains('filtered-out'));
      check('a link into the evidence lands on a closed row', target.hidden === false);
      var opened = target.previousElementSibling.querySelector('button.disclose');
      check('a row opened by a link does not say so',
        opened && opened.getAttribute('aria-expanded') === 'true');
    }
  }

  check('no game says who wrote its reviews', document.querySelectorAll('table.who').length > 0);
  var tooFew = document.querySelectorAll('table.who tr.too-few');
  check('no kind of reviewer is too few to count', tooFew.length > 0);
  check('a kind of reviewer too few to count is given a share',
    Array.prototype.every.call(tooFew, function (row) { return !/%/.test(row.textContent); }));
  var differ = document.querySelectorAll('ul.differ li');
  check('nowhere do the kinds of reviewer differ', differ.length > 0);
  check('a difference does not say what it is set against',
    Array.prototype.every.call(differ, function (item) { return / against [0-9.]+% of /.test(item.textContent); }));
  check('a game read before reviewers were told apart does not say so',
    Array.prototype.every.call(document.querySelectorAll('section.game'), function (game) {
      return game.querySelector('table.who') !== null || /not counted when this game was read/.test(game.textContent);
    }));

  if (input) {
    input.value = 'price';
    input.dispatchEvent(new Event('input'));
  }
  var pile = document.querySelector('details.pile');
  if (pile) {
    pile.open = false;
    window.dispatchEvent(new Event('beforeprint'));
    check('printing leaves a fold shut', pile.open === true);
    check('printing undoes the reader\\'s filter', document.querySelectorAll('.filtered-out').length > 0);
    window.dispatchEvent(new Event('afterprint'));
    check('printing leaves the page unfolded afterwards', pile.open === false);
  }

  var theme = document.querySelector('[data-theme-toggle]');
  if (theme) {
    theme.click();
    var chosen = document.documentElement.getAttribute('data-theme');
    check('the theme control chooses nothing', chosen === 'dark' || chosen === 'light');
    check('the theme control does not say what it chose',
      theme.getAttribute('aria-pressed') === String(chosen === 'dark'));
  }

  return wrong;
})()`;

const ON_A_DESK = `(function () {
  return Array.prototype.every.call(document.querySelectorAll('table.categories'),
    function (table) { return table.scrollWidth <= table.parentElement.clientWidth; })
    ? [] : ['the subjects table is wider than its box on a desktop, which hides its last column'];
})()`;

const ON_A_PHONE = `(function () {
  var wrong = [];
  var check = function (claim, ok) { if (!ok) { wrong.push(claim); } };
  var page = document.documentElement;

  check('the page itself pans sideways on a phone', page.scrollWidth <= page.clientWidth);

  var panel = document.querySelector('tr.panel');
  if (panel) {
    panel.hidden = false;
    var quoted = panel.querySelector('.text p') || panel.querySelector('p');
    if (quoted) {
      check('a quoted review is laid out wider than the phone it is read on',
        Math.round(quoted.getBoundingClientRect().width) <= page.clientWidth);
    }
    panel.hidden = true;
  }
  return wrong;
})()`;

const CONTRAST = `(function () {
  var wrong = [];
  var root = document.documentElement;
  var chose = root.getAttribute('data-theme');

  var input = document.querySelector('[data-filter-input]');
  if (input) {
    input.value = '';
    input.dispatchEvent(new Event('input'));
  }
  Array.prototype.forEach.call(document.querySelectorAll('tr.panel'), function (p) { p.hidden = false; });
  Array.prototype.forEach.call(document.querySelectorAll('details'), function (d) { d.open = true; });

  var rgba = function (value) {
    var parts = String(value).match(/[\\d.]+/g);
    if (!parts || parts.length < 3) { return null; }
    return [+parts[0], +parts[1], +parts[2], parts.length > 3 ? +parts[3] : 1];
  };
  var over = function (top, under) {
    var a = top[3];
    return [
      top[0] * a + under[0] * (1 - a),
      top[1] * a + under[1] * (1 - a),
      top[2] * a + under[2] * (1 - a),
      1
    ];
  };
  var backdrop = function (el) {
    var stack = [];
    for (var node = el; node; node = node.parentElement) {
      var colour = rgba(getComputedStyle(node).backgroundColor);
      if (colour && colour[3] > 0) {
        stack.push(colour);
        if (colour[3] === 1) { break; }
      }
    }
    var base = [255, 255, 255, 1];
    for (var i = stack.length - 1; i >= 0; i -= 1) { base = over(stack[i], base); }
    return base;
  };
  var lum = function (c) {
    var f = function (v) {
      v = v / 255;
      return v <= 0.03928 ? v / 12.92 : Math.pow((v + 0.055) / 1.055, 2.4);
    };
    return 0.2126 * f(c[0]) + 0.7152 * f(c[1]) + 0.0722 * f(c[2]);
  };
  var ratio = function (a, b) {
    var one = lum(a);
    var two = lum(b);
    return (Math.max(one, two) + 0.05) / (Math.min(one, two) + 0.05);
  };

  var writes = function (el) {
    for (var i = 0; i < el.childNodes.length; i += 1) {
      var node = el.childNodes[i];
      if (node.nodeType === 3 && node.textContent.trim().length > 0) { return true; }
    }
    return false;
  };

  [null, 'light', 'dark'].forEach(function (theme) {
    if (theme === null) { root.removeAttribute('data-theme'); } else { root.setAttribute('data-theme', theme); }
    var worst = null;
    Array.prototype.forEach.call(document.querySelectorAll('body *'), function (el) {
      if (!writes(el)) { return; }
      var box = el.getBoundingClientRect();
      if (box.width < 4 || box.height < 4) { return; }
      var style = getComputedStyle(el);
      var ink = rgba(style.color);
      if (!ink || ink[3] === 0) { return; }
      var size = parseFloat(style.fontSize);
      var large = size >= 24 || (size >= 18.66 && parseInt(style.fontWeight, 10) >= 700);
      var found = ratio(over(ink, backdrop(el)), backdrop(el));
      if (found < (large ? 3 : 4.5) && (worst === null || found < worst.found)) {
        worst = { found: found, what: el.tagName.toLowerCase() + '.' + (el.className || ''), size: size };
      }
    });
    if (worst !== null) {
      wrong.push('text is too faint to read against what is behind it (' +
        worst.what + ', ' + worst.size + 'px, ' + worst.found.toFixed(2) + ':1, theme ' +
        (theme === null ? 'as the machine prefers' : theme) + ')');
    }
  });

  if (chose === null) { root.removeAttribute('data-theme'); } else { root.setAttribute('data-theme', chose); }
  return wrong;
})()`;

const WITHOUT_SCRIPTING = `(function () {
  var wrong = [];
  var check = function (claim, ok) { if (!ok) { wrong.push(claim); } };
  var page = document.documentElement;

  check('the stylesheet is told scripting works when it does not', !page.classList.contains('js'));
  check('a control that only scripting can build is on the page',
    document.querySelector('button.disclose') === null);

  var form = document.querySelector('[data-filter]');
  check('a reader without scripting is offered a filter that cannot filter',
    !form || form.hidden === true);

  var pointing = document.querySelectorAll('.chevron, .arrow');
  check('a mark that says something opens is drawn where nothing opens',
    Array.prototype.every.call(pointing, function (mark) {
      return getComputedStyle(mark).display === 'none';
    }));

  var panels = document.querySelectorAll('tr.panel');
  check('there is no evidence on the page at all', panels.length > 0);
  check('evidence is folded away with nothing to unfold it',
    Array.prototype.every.call(panels, function (p) { return p.hidden === false; }));

  var clipped = document.querySelector('.text.long p');
  if (clipped) {
    check('a long review is clipped with no way to see the rest of it',
      clipped.scrollHeight <= clipped.clientHeight + 2);
  }

  check('the page itself pans sideways', page.scrollWidth <= page.clientWidth);
  return wrong;
})()`;

const ON_PAPER = `(function () {
  var wrong = [];
  var lit = function (colour) {
    var parts = String(colour).match(/[\\d.]+/g);
    if (!parts || parts.length < 3) { return 0; }
    if (parts.length > 3 && Number(parts[3]) === 0) { return 255; }
    return (Number(parts[0]) + Number(parts[1]) + Number(parts[2])) / 3;
  };
  var paper = function (selector) {
    var el = document.querySelector(selector);
    return el ? lit(getComputedStyle(el).backgroundColor) : 255;
  };
  var root = document.documentElement;
  var chose = root.getAttribute('data-theme');
  [null, 'dark'].forEach(function (theme) {
    if (theme === null) { root.removeAttribute('data-theme'); } else { root.setAttribute('data-theme', theme); }
    var who = theme === null ? 'the machine prefers one' : 'the reader asked for one';
    if (lit(getComputedStyle(document.body).color) > 128) {
      wrong.push('the printed page is written in light ink where ' + who);
    }
    if (paper('.headline') < 200) {
      wrong.push('a finding prints as a dark block where ' + who);
    }
    if (paper('nav.contents, section.game') < 200) {
      wrong.push('a section prints as a dark block where ' + who);
    }
  });
  if (chose === null) { root.removeAttribute('data-theme'); } else { root.setAttribute('data-theme', chose); }
  return wrong;
})()`;

const HEAD = /<head\b[^>]*>/iu;

// A content security policy stops the scripts: switching scripting off in the browser would leave
// the debugger unable to ask the page anything.
async function withoutScripts(path) {
  const markup = await readFile(path, 'utf8');
  if (!HEAD.test(markup)) {
    throw new Error(`${path} has no <head> to hold the policy that turns its script off`);
  }
  return markup.replace(
    HEAD,
    (opened) => `${opened}<meta http-equiv="Content-Security-Policy" content="script-src 'none'">`,
  );
}

const file = resolve(process.argv[2] ?? 'sample-report.html');
const page = pathToFileURL(file).href;
const scratch = await mkdtemp(join(tmpdir(), 'steamgauge-report-page-'));

const mute = join(scratch, 'without-scripting.html');
await writeFile(mute, await withoutScripts(file));
const chrome = await open(page, { prefix: 'steamgauge-report-check-' });

let failed = true;
try {
  const { socket, send, asked, evaluate, reload } = await connect(await debuggerUrl(chrome.port));
  await send('Network.enable', {});
  await reload();
  for (let attempt = 0; attempt < 80; attempt += 1) {
    // biome-ignore lint/performance/noAwaitInLoops: a poll waits for the page to change, so each must finish before the next.
    const ready = await evaluate(
      "document.readyState === 'complete' && document.documentElement.classList.contains('js')",
    );
    if (ready.result?.result?.value === true) {
      break;
    }
    await sleep(250);
  }

  const fetched = asked.filter((url) => url !== page);
  const answer = await evaluate(PROBE);
  const unreachable = await audit(evaluate, 'light');
  await send('Emulation.setDeviceMetricsOverride', {
    deviceScaleFactor: 1,
    height: 900,
    mobile: false,
    width: 1280,
  });
  const desk = await evaluate(ON_A_DESK);
  await send('Emulation.setDeviceMetricsOverride', {
    deviceScaleFactor: 1,
    height: 900,
    mobile: false,
    width: 420,
  });
  const phone = await evaluate(ON_A_PHONE);
  unreachable.push(...(await audit(evaluate, 'on a phone')));
  await send('Emulation.clearDeviceMetricsOverride', {});
  await send('Emulation.setEmulatedMedia', {
    features: [{ name: 'prefers-color-scheme', value: 'dark' }],
    media: 'screen',
  });
  unreachable.push(...(await audit(evaluate, 'dark')));
  await send('Emulation.setEmulatedMedia', { media: 'screen' });
  const ink = await evaluate(CONTRAST);
  await send('Emulation.setEmulatedMedia', {
    features: [{ name: 'prefers-color-scheme', value: 'dark' }],
    media: 'print',
  });
  const paper = await evaluate(ON_PAPER);

  await send('Emulation.setEmulatedMedia', { media: 'screen' });
  await send('Page.navigate', { url: pathToFileURL(mute).href });
  for (let attempt = 0; attempt < 80; attempt += 1) {
    // biome-ignore lint/performance/noAwaitInLoops: a poll waits for the page to change, so each must finish before the next.
    const ready = await evaluate(
      "document.readyState === 'complete' && document.querySelectorAll('tr.panel').length > 0",
    );
    if (ready.result?.result?.value === true) {
      break;
    }
    await sleep(250);
  }
  const quiet = await evaluate(WITHOUT_SCRIPTING);

  socket.close();
  const threw = [answer, desk, phone, ink, paper, quiet].find((r) => r.result?.exceptionDetails);
  if (threw) {
    console.error('the page threw while being checked:');
    console.error(
      threw.result.exceptionDetails.exception?.description ?? threw.result.exceptionDetails.text,
    );
  } else {
    const wrong = (
      fetched.length === 0
        ? []
        : [`the page fetched ${fetched.length} thing(s): ${fetched.slice(0, 5).join(', ')}`]
    )
      .concat(answer.result.result.value)
      .concat(desk.result.result.value)
      .concat(phone.result.result.value)
      .concat(ink.result.result.value)
      .concat(paper.result.result.value)
      .concat(quiet.result.result.value.map((claim) => `${claim}, with scripting off`))
      .concat(unreachable);
    if (wrong.length === 0) {
      console.log(`the report behaves as it says it does: ${page}`);
      failed = false;
    } else {
      console.error(`${wrong.length} promise(s) the page does not keep:`);
      for (const claim of wrong) {
        console.error(`  - ${claim}`);
      }
    }
  }
} finally {
  await chrome.close();
  await rm(scratch, { force: true, recursive: true }).catch(() => {
    // A scratch folder Windows still holds open is cleared with the temp folder later.
  });
}
process.exit(failed ? 1 : 0);
