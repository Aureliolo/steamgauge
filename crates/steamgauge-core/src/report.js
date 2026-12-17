(() => {
  const root = document.documentElement;
  const Stored = 'steamgauge-theme';

  function applyStored() {
    try {
      const choice = localStorage.getItem(Stored);
      if (choice === 'dark' || choice === 'light') {
        root.setAttribute('data-theme', choice);
      }
    } catch {
      // A browser refusing storage is not a reason to render nothing.
    }
  }

  function dark() {
    const chosen = root.getAttribute('data-theme');
    if (chosen) {
      return chosen === 'dark';
    }
    return globalThis.matchMedia('(prefers-color-scheme: dark)').matches;
  }

  function toggleTheme(button) {
    const next = dark() ? 'light' : 'dark';
    root.setAttribute('data-theme', next);
    button.setAttribute('aria-pressed', String(next === 'dark'));
    try {
      localStorage.setItem(Stored, next);
    } catch {
      // The page still switches. It just will not remember.
    }
  }

  function pairs(body) {
    const out = [];
    const rows = body.querySelectorAll('tr.row');
    Array.prototype.forEach.call(rows, (row) => {
      const next = row.nextElementSibling;
      out.push([row, next?.classList.contains('panel') ? next : null]);
    });
    return out;
  }

  function value(row, index) {
    const cell = row.children[index];
    if (!cell) {
      return 0;
    }
    const raw = cell.getAttribute('data-value');
    if (raw !== null) {
      return Number.parseFloat(raw);
    }
    if (index === 0) {
      const name = row.getAttribute('data-name');
      if (name !== null) {
        return name;
      }
    }
    return cell.textContent.trim().toLowerCase();
  }

  function comparing(index, descending) {
    return (left, right) => {
      const a = value(left[0], index);
      const b = value(right[0], index);
      if (a === b) {
        return 0;
      }
      const order = a > b ? 1 : -1;
      return descending ? -order : order;
    };
  }

  function sortable(table) {
    const buttons = table.querySelectorAll('thead [data-sort]');
    Array.prototype.forEach.call(buttons, (button, index) => {
      button.addEventListener('click', () => {
        sortBy(table, button.parentNode, index);
      });
    });
  }

  function sortBy(table, header, index) {
    const [body] = table.tBodies;
    const numeric = header.classList.contains('num');
    const current = header.getAttribute('aria-sort');
    const descending = current === 'none' ? numeric : current === 'ascending';

    const sorted = pairs(body).sort(comparing(index, descending));

    Array.prototype.forEach.call(table.querySelectorAll('thead th'), (th) => {
      th.setAttribute('aria-sort', 'none');
    });
    header.setAttribute('aria-sort', descending ? 'descending' : 'ascending');

    for (const [row, panel] of sorted) {
      body.appendChild(row);
      if (panel) {
        body.appendChild(panel);
      }
    }
  }

  function named() {
    const out = [];
    const tables = document.querySelectorAll('table.categories, table.matrix');
    Array.prototype.forEach.call(tables, (table) => {
      const [body] = table.tBodies;
      if (!body) {
        return;
      }
      Array.prototype.forEach.call(body.rows, (row) => {
        const name = row.getAttribute('data-name');
        if (name === null) {
          return;
        }
        const next = row.nextElementSibling;
        out.push({
          name,
          panel: next?.classList.contains('panel') ? next : null,
          row,
        });
      });
    });
    return out;
  }

  function narrow(form) {
    const input = form.querySelector('[data-filter-input]');
    const count = form.querySelector('[data-filter-count]');
    const rows = named();
    const total = {};
    for (const entry of rows) {
      total[entry.name] = true;
    }
    const all = Object.keys(total).length;

    function filterRows(query) {
      const matched = {};
      for (const entry of rows) {
        const hit = query === '' || entry.name.indexOf(query) !== -1;
        entry.row.classList.toggle('filtered-out', !hit);
        if (entry.panel) {
          entry.panel.classList.toggle('filtered-out', !hit);
        }
        if (hit) {
          matched[entry.name] = true;
        }
      }
      return Object.keys(matched).length;
    }

    function apply() {
      const query = input.value.trim().toLowerCase();
      const shown = filterRows(query);
      if (query === '') {
        count.textContent = count.getAttribute('data-showing-everything') || '';
      } else if (shown === 0) {
        count.textContent = 'no subject matches';
      } else {
        count.textContent = `${shown} of ${all}`;
      }
    }

    input.addEventListener('input', apply);
    // A search input clears itself, and browsers disagree about which event says so.
    input.addEventListener('search', apply);
    form.addEventListener('submit', (event) => {
      event.preventDefault();
    });
    form.hidden = false;
  }

  // A closed <details> is hidden by the browser itself, which no print rule reaches.
  function unfoldToPrint() {
    let reopened = [];
    globalThis.addEventListener('beforeprint', () => {
      reopened = [];
      Array.prototype.forEach.call(document.querySelectorAll('details'), (fold) => {
        if (!fold.open) {
          fold.open = true;
          reopened.push(fold);
        }
      });
    });
    globalThis.addEventListener('afterprint', () => {
      for (const fold of reopened) {
        fold.open = false;
      }
      reopened = [];
    });
  }

  function openWhatTheAddressAsksFor() {
    const id = globalThis.location.hash.replace('#', '');
    if (!id) {
      return;
    }
    const panel = document.querySelector(`#${CSS.escape(id)}`);
    if (!panel?.classList.contains('panel')) {
      return;
    }
    if (panel.classList.contains('filtered-out')) {
      const input = document.querySelector('[data-filter-input]');
      if (input) {
        input.value = '';
        input.dispatchEvent(new Event('input'));
      }
    }

    const row = panel.previousElementSibling;
    const button = row?.querySelector('button.disclose');
    if (button && row.getAttribute('data-expands') === id) {
      button.setAttribute('aria-expanded', 'true');
    }
    panel.hidden = false;
    panel.scrollIntoView();
  }

  function setUp() {
    root.classList.add('js');
    applyStored();

    const toggle = document.querySelector('[data-theme-toggle]');
    if (toggle) {
      toggle.setAttribute('aria-pressed', String(dark()));
      toggle.addEventListener('click', () => {
        toggleTheme(toggle);
      });
    }

    const rows = document.querySelectorAll('[data-expands]');
    Array.prototype.forEach.call(rows, (row) => {
      const id = row.getAttribute('data-expands');
      const panel = document.querySelector(`#${CSS.escape(id)}`);
      const [head] = row.cells;
      if (!(panel && head)) {
        return;
      }
      panel.hidden = true;

      const button = document.createElement('button');
      button.type = 'button';
      button.className = 'disclose';
      button.setAttribute('aria-controls', id);
      button.setAttribute('aria-expanded', 'false');
      while (head.firstChild) {
        button.appendChild(head.firstChild);
      }
      head.appendChild(button);

      row.addEventListener('click', () => {
        const selection = globalThis.getSelection();
        if (selection && String(selection).length > 0) {
          return;
        }
        const open = button.getAttribute('aria-expanded') === 'true';
        button.setAttribute('aria-expanded', String(!open));
        panel.hidden = open;
      });
    });

    Array.prototype.forEach.call(
      document.querySelectorAll('table.categories, table.corpora'),
      sortable,
    );

    const mores = document.querySelectorAll('[data-expands-text]');
    Array.prototype.forEach.call(mores, (button) => {
      const text = button.previousElementSibling;
      if (!text) {
        return;
      }
      button.addEventListener('click', () => {
        const open = text.classList.toggle('open');
        button.setAttribute('aria-expanded', String(open));
        button.textContent = open ? 'Show less' : 'Show the rest';
      });
    });

    const form = document.querySelector('[data-filter]');
    if (form?.querySelector('[data-filter-input]')) {
      narrow(form);
    }

    unfoldToPrint();
    openWhatTheAddressAsksFor();
    globalThis.addEventListener('hashchange', openWhatTheAddressAsksFor);
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', setUp);
  } else {
    setUp();
  }
})();
