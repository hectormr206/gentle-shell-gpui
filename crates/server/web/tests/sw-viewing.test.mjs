// The service worker's rule for a push while a page is open.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import vm from 'node:vm';

const SCOPE = 'https://box.example.test/prefix/';
const source = readFileSync(new URL('../sw.js', import.meta.url), 'utf8');

/// The worker with `pages` open; `push` fires one and returns what it showed.
function worker(pages) {
  const listeners = {};
  const shown = [];
  const self = {
    registration: { scope: SCOPE, showNotification: async (title, options) => shown.push({ title, ...options }) },
    clients: { matchAll: async () => pages },
    location: new URL('sw.js', SCOPE),
    addEventListener: (type, listener) => (listeners[type] = listener),
  };
  // The real worker waits a second for a page that doesn't answer.
  const soon = (then) => setTimeout(then, 200);
  vm.runInNewContext(source, { self, URL, MessageChannel, setTimeout: soon, console });
  return async (data) => {
    let done;
    listeners.push({ data: { json: () => data }, waitUntil: (work) => (done = work) });
    await done;
    return shown;
  };
}

/// A focused page the browser opened at `opened` and that now shows `now`
/// (`null`: it never answers, as one from before this question).
const page = (opened, now, more = {}) => ({
  url: new URL(opened, SCOPE).href,
  focused: true,
  visibilityState: 'visible',
  postMessage(message, [port]) {
    if (message.where && now !== null) port.postMessage(new URL(now, SCOPE).href);
    port.close();
  },
  ...more,
});

const waiting = { title: 'Fix the build', body: 'Needs you · laptop', state: 'waiting', machine: 'm', session: 's' };

test('a session being read needs no notification, wherever the page was opened', async () => {
  assert.equal((await worker([page('#/s/m/s', '#/s/m/s')])(waiting)).length, 0);
  assert.equal((await worker([page('#/', '#/s/m/s')])(waiting)).length, 0);
});

test('a session left for another screen is notified again', async () => {
  // `Client.url` stays at the address the page was opened at.
  for (const now of ['#/', '#/s/m/other', '#/settings']) {
    const shown = await worker([page('#/s/m/s', now)])(waiting);
    assert.deepEqual(shown.map((n) => n.title), ['Fix the build'], now);
  }
});

test('a page out of sight, or one that does not answer, hides nothing', async () => {
  assert.equal((await worker([page('#/s/m/s', '#/s/m/s', { visibilityState: 'hidden' })])(waiting)).length, 1);
  assert.equal((await worker([page('#/s/m/s', '#/s/m/s', { focused: false })])(waiting)).length, 1);
  assert.equal((await worker([page('#/s/m/s', null)])(waiting)).length, 1);
  assert.equal((await worker([])(waiting)).length, 1);
});
