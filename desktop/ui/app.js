'use strict';

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const el = id => document.getElementById(id);
const filter = el('filter');
const rows = el('rows');
const busy = el('busy');
const extract = el('extract');
const number = value => value.toLocaleString();
const text = (id, value) => { el(id).textContent = value; };

let archive;
let selected;
let entries = [];
let request = 0;
let offset = 0;
let previous = 0;
let nextOperation = 0;
let activeOperation = null;
let pendingPage = null;
let debounce;
let noticeTimer;

function bytes(value) {
  const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB', 'EiB'];
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit++;
  }
  return value.toLocaleString(undefined, { maximumFractionDigits: 1 }) + ' ' + units[unit];
}

function notify(message) {
  clearTimeout(noticeTimer);
  el('notice').hidden = false;
  el('notice').querySelector('span').textContent = message;
  noticeTimer = setTimeout(() => { el('notice').hidden = true; }, 7500);
}

async function perform(task, command, args) {
  const operationId = ++nextOperation;
  activeOperation = operationId;
  el('notice').hidden = true;
  text('task', task);
  el('cancel').disabled = false;
  try {
    return await invoke(command, { ...args, operationId });
  } catch (error) {
    notify(String(error));
    return null;
  } finally {
    activeOperation = null;
    busy.close();
  }
}

async function openArchive(dropped = false) {
  if (activeOperation !== null) return;
  const refresh = debounce || pendingPage;
  invalidatePages();
  const result = await perform('Reading index…', 'open_archive', { dropped });
  if (!result) {
    if (refresh && archive) await load(0);
    return;
  }
  archive = result;
  filter.value = '';
  el('start').hidden = true;
  el('viewer').hidden = false;
  text('name', archive.name);
  el('name').title = archive.name;
  const state = { embedded: 'Embedded index', matched: 'Matched index', detached: 'Index only' };
  text('summary', state[archive.pairing] + ' · ' + bytes(archive.size) + ' archive');
  if (await load(0)) filter.focus();
}

function select(index) {
  selected = entries[index];
  el('details').hidden = !selected;
  rows.removeAttribute('aria-activedescendant');
  if (!selected) return;
  const row = rows.children[index];
  rows.querySelector('[aria-selected=true]')?.setAttribute('aria-selected', 'false');
  row.setAttribute('aria-selected', 'true');
  rows.setAttribute('aria-activedescendant', row.id);
  row.scrollIntoView({ block: 'nearest' });
  const { path, directory, original, stored, compressed } = selected;
  const split = path.lastIndexOf('/');
  text('filename', path.slice(split + 1));
  text('parent', split === -1 ? 'Archive root' : path.slice(0, split + 1));
  el('kind').setAttribute('href', directory ? '#folder' : '#doc');
  el('metadata').hidden = directory;
  text('original', bytes(original));
  text('stored', bytes(stored));
  text('codec', compressed ? 'Zstandard' : 'None');
  const detached = archive.pairing === 'detached';
  extract.hidden = detached;
  extract.querySelector('span').textContent = directory ? 'Extract folder…' : 'Extract file…';
  text('advice', detached ? 'Open the matching .gga archive to extract files.'
    : directory ? 'Extracts this folder and everything inside it. Existing files are kept.'
    : 'Keeps the original folder path. Existing files are kept.');
}

function rowFor(item, index) {
  const row = document.createElement('div');
  row.className = 'row';
  row.id = 'entry-' + item.id;
  row.setAttribute('role', 'option');
  row.setAttribute('aria-selected', 'false');
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  const use = document.createElementNS(svg.namespaceURI, 'use');
  use.setAttribute('href', item.directory ? '#folder' : '#doc');
  svg.append(use);
  const path = document.createElement('bdi');
  path.textContent = item.path;
  const size = document.createElement('span');
  size.className = 'size';
  size.textContent = item.directory ? 'Folder' : bytes(item.original);
  row.append(svg, path, size);
  row.onclick = () => { rows.focus(); select(index); };
  return row;
}

function clearRows() {
  entries = [];
  select(-1);
  rows.replaceChildren();
  el('prev').disabled = el('nextPage').disabled = true;
}

function invalidatePages() {
  request++;
  clearTimeout(debounce);
  debounce = null;
  pendingPage = null;
}

function load(start) {
  invalidatePages();
  const version = request;
  clearRows();
  pendingPage = invoke('page', { session: archive.session, filter: filter.value, offset: start })
    .then(page => {
      if (version !== request) return false;
      renderPage(page);
      return true;
    })
    .catch(error => {
      if (version === request) notify(String(error));
      return false;
    })
    .finally(() => {
      if (version === request) pendingPage = null;
    });
  return pendingPage;
}

function renderPage(page) {
  offset = page.offset;
  previous = page.previous;
  entries = page.rows;
  const end = offset + entries.length;
  rows.replaceChildren(...entries.map(rowFor));
  rows.scrollTop = 0;
  if (entries.length) {
    select(0);
  } else {
    const empty = document.createElement('p');
    empty.textContent = archive.count ? 'No paths match this filter.' : 'This archive is empty.';
    rows.append(empty);
  }
  el('prev').disabled = !offset;
  el('nextPage').disabled = end >= page.total;
  el('prev').hidden = el('nextPage').hidden = !offset && end >= page.total;
  const range = offset || end < page.total ? number(offset + 1) + '–' + number(end) + ' of ' : '';
  text('count', range + number(page.total) + (page.total === 1 ? ' entry' : ' entries'));
}

async function extractSelected() {
  if (activeOperation !== null || !selected || archive.pairing === 'detached') return;
  const { id, directory } = selected;
  const count = await perform('Extracting…', 'extract_entry', { session: archive.session, id });
  if (count !== null) notify(directory ? 'Folder extracted.' : 'File extracted and verified.');
}

async function turnPage(direction) {
  if (activeOperation !== null) return;
  const next = direction > 0 ? offset + entries.length : previous;
  if (await load(next) && document.activeElement !== filter) rows.focus();
}

function cancel() {
  const operationId = activeOperation;
  if (operationId === null) return;
  el('cancel').disabled = true;
  invoke('cancel', { operationId }).catch(error => {
    if (operationId === activeOperation) notify(String(error));
  });
}

document.querySelectorAll('.open').forEach(button => { button.onclick = () => openArchive(); });
el('notice').querySelector('button').onclick = () => { el('notice').hidden = true; };
el('prev').onclick = () => turnPage(-1);
el('nextPage').onclick = () => turnPage(1);
extract.onclick = extractSelected;
el('cancel').onclick = cancel;
busy.oncancel = event => { event.preventDefault(); cancel(); };
filter.oninput = () => {
  invalidatePages();
  clearRows();
  debounce = setTimeout(() => load(0), 120);
};
filter.onkeydown = async event => {
  if (event.isComposing || event.keyCode === 229) return;
  if (event.key === 'ArrowDown' || event.key === 'Enter') {
    event.preventDefault();
    const pending = debounce ? load(0) : pendingPage;
    if (pending && !(await pending)) return;
    if (entries.length && document.activeElement === filter) rows.focus();
  }
};
rows.onkeydown = event => {
  if (event.isComposing || event.keyCode === 229 || !entries.length) return;
  const current = entries.indexOf(selected);
  const positions = { ArrowUp: current - 1, ArrowDown: current + 1, Home: 0, End: entries.length - 1 };
  if (Object.hasOwn(positions, event.key)) {
    event.preventDefault();
    select(Math.max(0, Math.min(entries.length - 1, positions[event.key])));
  }
  if (event.key === 'Enter') extractSelected();
};
document.addEventListener('keydown', event => {
  if (activeOperation !== null || event.isComposing || !(event.metaKey || event.ctrlKey)) return;
  const key = event.key.toLowerCase();
  if (key === 'o') { event.preventDefault(); openArchive(); }
  if (key === 'f' && archive) { event.preventDefault(); filter.focus(); filter.select(); }
});
if (!navigator.platform.includes('Mac')) text('shortcut', 'Ctrl+O');
listen('archive-drop', () => openArchive(true)).catch(notify);
listen('operation-start', ({ payload }) => {
  if (activeOperation !== null && payload === activeOperation && !busy.open) busy.showModal();
}).catch(notify);
