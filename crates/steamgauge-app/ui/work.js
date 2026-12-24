import { button, invoke, language, left, listen, make, size, whole } from './common.js';

let board = [];
const drawers = new Set();

const jobs = () => board;

const active = (job) => job.state === 'queued' || job.state === 'running';

const jobsFor = (appId) => board.filter((job) => job.task.app_id === appId).reverse();

function onWork(draw) {
  drawers.add(draw);
  draw(board);
}

function drawAll() {
  for (const draw of drawers) {
    draw(board);
  }
}

async function startWork() {
  await listen('work', ({ payload }) => {
    board = payload;
    drawAll();
  });
  board = await invoke('work');
  drawAll();
}

function settle(list, items) {
  items.forEach((item, at) => {
    const there = list.children[at];
    if (!there) {
      list.append(item);
    } else if (there.outerHTML !== item.outerHTML) {
      there.replaceWith(item);
    }
  });
  while (list.children.length > items.length) {
    list.lastElementChild.remove();
  }
}

const queue = (...tasks) => invoke('queue', { tasks });
const stop = (id) => invoke('stop_job', { id });

function taskName(task) {
  switch (task.kind) {
    case 'download':
      return 'Download every review';
    case 'update':
      return 'Bring up to date';
    case 'read':
      return task.language ? `Read the ${language(task.language)} reviews` : 'Read every review';
    case 'recount':
      return 'Count again';
    case 'prepare':
      return 'Prepare for search by meaning';
    case 'write':
      return 'Write what stands out';
    case 'check':
      return 'Check against Steam';
    case 'export':
      return 'Save a report';
    case 'export_data':
      return 'Export the data';
    case 'fetch_model':
      return 'Download a model';
    default:
      return task.kind;
  }
}

function amount(job) {
  const count = (value) => {
    switch (job.unit) {
      case 'bytes':
        return size(value);
      case 'pages':
        return `${whole.format(Math.round(value))} pages`;
      case 'games':
        return `${whole.format(Math.round(value))} games`;
      case 'points':
        return `${whole.format(Math.round(value))} claims`;
      default:
        return `${whole.format(Math.round(value))} reviews`;
    }
  };
  if (job.total === null) {
    return job.done > 0 ? count(job.done) : '';
  }
  if (job.unit === 'bytes') {
    return `${size(job.done)} of ${size(job.total)}`;
  }
  return `${whole.format(Math.round(job.done))} of ${count(job.total)}`;
}

function speed(job) {
  if (job.rate === null || job.rate <= 0) {
    return '';
  }
  switch (job.unit) {
    case 'bytes':
      return `${size(job.rate)}/s`;
    case 'pages':
      return `${job.rate.toFixed(1)} pages/s`;
    case 'games':
      return '';
    default:
      return `${whole.format(Math.round(job.rate))}/s`;
  }
}

const REPEATED = new Set([
  'download',
  'update',
  'read',
  'recount',
  'prepare',
  'write',
  'check',
  'fetch_model',
]);

const underWay = (task) =>
  board.some((job) => active(job) && JSON.stringify(job.task) === JSON.stringify(task));

function jobAction(job) {
  if (job.state === 'running') {
    return button('Stop', 'quiet-button small', () => stop(job.id));
  }
  if (job.state === 'queued') {
    return button('Take off the list', 'ghost small', () => stop(job.id));
  }
  if (job.state === 'done' && job.task.kind === 'export') {
    return button('Open', 'quiet-button small', () => invoke('open_report', { id: job.id }));
  }
  if (job.state === 'done' && job.task.kind === 'export_data') {
    return button('Open the folder', 'quiet-button small', () =>
      invoke('open_report', { id: job.id }),
    );
  }
  if (
    (job.state === 'failed' || job.state === 'stopped') &&
    REPEATED.has(job.task.kind) &&
    !underWay(job.task)
  ) {
    return button('Try again', 'quiet-button small', () => queue(job.task));
  }
  return null;
}

function progressFill(job) {
  const fill = make('span', 'fill');
  if (job.total === null || job.total <= 0) {
    fill.classList.add('working');
    fill.style.width = '100%';
  } else {
    fill.style.width = `${Math.min(100, (100 * job.done) / job.total).toFixed(1)}%`;
  }
  return fill;
}

function jobItem(job, { named = true } = {}) {
  const item = make('li', `job ${job.state}`);
  item.dataset.job = job.id;
  const ended = {
    done: ['Done', 'good'],
    failed: ['Failed', 'bad'],
    stopped: ['Stopped', ''],
  }[job.state];
  const kind = make('span', 'job-kind', taskName(job.task));
  if (job.state === 'queued') {
    kind.append(make('span', 'job-wait', ' · waiting its turn'));
  } else if (job.background) {
    kind.append(make('span', 'job-wait', ' · started by the app'));
  }
  const actions = make(
    'span',
    'job-actions',
    ended ? make('span', `pill ${ended[1]}`, ended[0]) : null,
  );
  const action = jobAction(job);
  if (action) {
    actions.append(action);
  }
  item.append(
    make(
      'div',
      'job-head',
      make('div', 'job-title', named && job.name ? make('span', 'job-name', job.name) : null, kind),
      actions,
    ),
  );

  if (job.state === 'running') {
    const figures = [amount(job), speed(job), job.left === null ? '' : left(job.left)].filter(
      Boolean,
    );
    const fill = progressFill(job);
    item.append(
      make('div', 'track', fill),
      make('p', 'work-line', [job.step, ...figures].join(' · ')),
    );
  }
  if (job.note) {
    item.append(make('p', job.state === 'failed' ? 'job-note bad' : 'job-note', job.note));
  }
  return item;
}

function drawBrief(holder) {
  onWork((all) => {
    const running = all.filter((job) => job.state === 'running');
    const waiting = all.filter((job) => job.state === 'queued').length;
    holder.hidden = running.length === 0 && waiting === 0;
    const items = running.map((job) => {
      const fill = progressFill(job);
      const figures = job.left === null ? job.step : `${job.step}, ${left(job.left)}`;
      return make(
        'div',
        'brief',
        make('span', 'brief-name', job.name || taskName(job.task)),
        make('span', 'brief-step', figures),
        make('div', 'track', fill),
      );
    });
    if (waiting > 0) {
      items.push(make('p', 'brief-waiting', `${whole.format(waiting)} waiting`));
    }
    settle(holder, items);
  });
}

export {
  active,
  drawBrief,
  jobItem,
  jobs,
  jobsFor,
  onWork,
  queue,
  settle,
  startWork,
  stop,
  taskName,
};
