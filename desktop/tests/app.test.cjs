// Exercise the shipped UI in a real DOM, with explicit control over IPC order.
const { test, before, after, beforeEach, afterEach } = require('node:test');
const assert = require('node:assert/strict');
const { pathToFileURL } = require('node:url');
const { resolve } = require('node:path');
const { chromium } = require('playwright-core');

let browser, page;
before(async () => {
  browser = await chromium.launch(process.env.CHROME_PATH
    ? { executablePath: process.env.CHROME_PATH } : { channel: 'chrome' });
});
after(async () => browser?.close());
afterEach(async () => page?.close());

beforeEach(async () => {
  page = await browser.newPage();
  await page.addInitScript(() => {
    const handlers = {};
    let session = 0;
    window.calls = [];
    window.reply = {
      open_archive: () => ({ session: ++session, name: session + '.gga', count: 2, pairing: 'embedded', size: 400 }),
      page: ({ offset, filter }) => ({
        total: 2, previous: 0, offset,
        rows: [{ id: offset, path: filter || 'entry-' + offset, original: 3, stored: 3 }],
      }),
      cancel: () => {},
    };
    window.__TAURI__ = {
      event: { listen: async (name, handler) => { handlers[name] = handler; } },
      core: { invoke: async (command, args) => {
        calls.push({ command, args });
        return reply[command](args);
      } },
    };
    window.startEvent = payload => handlers['operation-start']({ payload });
    window.hold = command => {
      const pending = Promise.withResolvers();
      const sent = Promise.withResolvers();
      reply[command] = args => { sent.resolve(args); return pending.promise; };
      return { ...pending, sent: sent.promise };
    };
    window.typeFilter = value => {
      const input = document.getElementById('filter');
      input.focus();
      input.value = value;
      input.dispatchEvent(new Event('input'));
    };
    window.key = (key, isComposing = false) => document.activeElement.dispatchEvent(
      new KeyboardEvent('keydown', { key, isComposing, bubbles: true, cancelable: true }));
  });
  await page.goto(pathToFileURL(resolve(__dirname, '../ui/index.html')).href);
});

test('a late start during the first page cannot block filter focus', async () => {
  const state = await page.evaluate(async () => {
    const pending = hold('page');
    const opening = openArchive();
    const args = await pending.sent;
    startEvent(calls[0].args.operationId);
    const modal = document.querySelector('dialog').open;
    pending.resolve({ offset: args.offset, previous: 0, total: 0, rows: [] });
    await opening;
    return { modal, focus: document.activeElement.id };
  });
  assert.deepEqual(state, { modal: false, focus: 'filter' });
});

test('only the current operation can show a dialog or receive cancellation', async () => {
  const state = await page.evaluate(async () => {
    await openArchive();
    const pending = hold('extract_entry');
    extractSelected();
    const args = await pending.sent;
    const modal = document.querySelector('dialog');
    startEvent(calls[0].args.operationId);
    const stale = modal.open;
    startEvent(args.operationId);
    const active = modal.open;
    document.getElementById('cancel').click();
    const cancel = calls.at(-1);
    pending.resolve(null);
    return { stale, active, command: cancel.command, same: cancel.args?.operationId === args.operationId };
  });
  assert.deepEqual(state, { stale: false, active: true, command: 'cancel', same: true });
});

test('a stale page cannot steal focus while the user types', async () => {
  const focus = await page.evaluate(async () => {
    await openArchive();
    const pending = hold('page');
    document.getElementById('nextPage').click();
    await pending.sent;
    typeFilter('Фото');
    pending.resolve({ offset: 1, previous: 0, total: 2, rows: [] });
    await new Promise(resolve => setTimeout(resolve, 0));
    return document.activeElement.id;
  });
  assert.equal(focus, 'filter');
});

test('a stale failure after opening another archive stays silent', async () => {
  const state = await page.evaluate(async () => {
    await openArchive();
    const normal = reply.page;
    const pending = hold('page');
    document.getElementById('nextPage').click();
    await pending.sent;
    reply.page = normal;
    await openArchive();
    pending.reject('The open file changed.');
    await new Promise(resolve => setTimeout(resolve, 0));
    return [document.getElementById('notice').hidden, document.getElementById('name').textContent];
  });
  assert.deepEqual(state, [true, '2.gga']);
});

test('errors on the current page still reach the user', async () => {
  const message = await page.evaluate(async () => {
    reply.page = () => { throw new Error('Could not load entries'); };
    await openArchive();
    return document.getElementById('notice').innerText;
  });
  assert.match(message, /Could not load entries/);
});

test('opening cancels pending filtering and restores it if the picker is dismissed', async () => {
  await page.clock.install({ time: new Date('2025-01-01T00:00:00Z') });
  await page.clock.pauseAt(new Date('2025-01-01T00:01:00Z'));
  await page.evaluate(async () => {
    await openArchive();
    typeFilter('new');
    window.picker = hold('open_archive');
    window.opening = openArchive();
    await picker.sent;
  });
  await page.clock.fastForward(200);
  assert.equal(await page.evaluate(() => calls.filter(c => c.command === 'page').length), 1);
  await page.evaluate(async () => { picker.resolve(null); await opening; });
  assert.equal(await page.locator('.row bdi').textContent(), 'new');
});

test('IME confirmation and candidate navigation stay in the input', async () => {
  const state = await page.evaluate(async () => {
    await openArchive();
    return [key('ArrowDown', true), key('Enter', true), document.activeElement.id];
  });
  assert.deepEqual(state, [true, true, 'filter']);
});

for (const navigation of ['ArrowDown', 'Enter']) {
  test(navigation + ' flushes the filter and waits for rows before moving focus', async () => {
    const state = await page.evaluate(async navigation => {
      await openArchive();
      const pending = hold('page');
      typeFilter('東京');
      key(navigation);
      const command = calls.at(-1);
      const before = document.activeElement.id;
      pending.resolve({ offset: 0, previous: 0, total: 1, rows: [
        { id: 1, path: '東京', original: 3, stored: 3 },
      ] });
      await new Promise(resolve => setTimeout(resolve, 0));
      return [command.args.filter, before, document.activeElement.id, document.querySelector('.row bdi')?.textContent];
    }, navigation);
    assert.deepEqual(state, ['東京', 'filter', 'rows', '東京']);
  });
}
