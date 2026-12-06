// Browser fixture suite for the Teams recap extractor. Not part of the
// default `bun test` unit run (no ".test." in the name); run it explicitly with
// `pnpm run test:browser`. It needs the Playwright module on NODE_PATH and Google Chrome.
// Missing prerequisites fail loudly: this suite must never silently pass.
const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const { join } = require('node:path');
let chromium;
try {
  ({ chromium } = require('playwright'));
} catch (error) {
  throw new Error(
    'The Teams recap DOM suite needs the Playwright module, which is not a project dependency. ' +
    'Point NODE_PATH at an existing Playwright install, for example NODE_PATH=/path/to/node_modules pnpm run test:browser. Google Chrome must be installed too. ' + error.message
  );
}
const script = readFileSync(join(__dirname, '../../src-tauri/src/audio/teams_recap.js'), 'utf8');
let browser;
before(async () => {
  try {
    browser = await chromium.launch({ channel: 'chrome', headless: true });
  } catch (error) {
    throw new Error(
      'The Teams recap DOM suite needs Google Chrome installed (Playwright channel "chrome"). ' + error.message
    );
  }
});
after(async () => { await browser?.close(); });

async function pageWith(body) {
  const page = await browser.newPage();
  // Synthetic local fixture. No authenticated Teams page or personal data.
  await page.route('https://teams.cloud.microsoft/**', route => route.fulfill({ contentType: 'text/html', body }));
  await page.goto('https://teams.cloud.microsoft/fixture');
  return page;
}
async function pageFor(content) {
  return pageWith(`<button role="tab" aria-selected="true">AI summary</button><div role="tabpanel">${content}</div>`);
}
async function ready(page) {
  let result;
  for (let i = 0; i < 6; i++) {
    result = await page.evaluate(script);
    if (result.status === 'ready') return result;
  }
  assert.fail(`Expected complete recap, got ${result.status}`);
}
const notes = '<h3>Meeting notes</h3><div role="row"><strong>Planning:</strong> Keep the release small.</div><div role="row" aria-level="2">. Scope: Confirm the estimate.</div>';

// A sync tells a recap Teams opened without an AI summary (not ready) from one
// Teams never opened (failed) by whether any poll said `recap_open` or later.
test('says the recap is open from its Share button until its notes can be read', async () => {
  const share = '<button data-tid="recap-share-button">Share</button>';
  for (const [body, status] of [
    ['<div>Loading</div>', 'waiting'],
    ['<button data-tid="recap-share-button" style="display:none">Share</button>', 'waiting'],
    [share + '<div role="tablist"><button role="tab" aria-selected="true">Recap</button></div>', 'recap_open'],
    ['<button role="tab" aria-selected="false">AI summary</button>', 'recap_open'],
    ['<button role="tab" aria-selected="true">AI summary</button><div role="tabpanel">Generating notes</div>', 'recap_open'],
    // A chat Teams restored after sign-in is never taken for the recap.
    [share + '<button role="tab">Chat</button><button role="tab" aria-selected="false">Recap</button>', 'signed_in_chat'],
  ]) {
    const page = await pageWith(body);
    try { assert.equal((await page.evaluate(script)).status, status, body); }
    finally { await page.close(); }
  }
});

// A read that waits says where, for the log: host and path only, ids masked,
// with the page's visibility and how many frames it has drawn.
test('says where it waits, without the query, and whether the page draws', async () => {
  const page = await browser.newPage();
  try {
    await page.route('https://login.microsoftonline.com/**', route =>
      route.fulfill({ contentType: 'text/html', body: '<div>Pick an account</div>' }));
    await page.goto('https://login.microsoftonline.com/0f1e2d3c-1111-2222-3333-444455556666/oauth2/v2.0/authorize?client_id=abc&login_hint=someone');
    const first = await page.evaluate(script);
    assert.equal(first.status, 'waiting');
    assert.equal(first.page, 'login.microsoftonline.com/{id}/oauth2/v2.0/authorize');
    assert.equal(first.visibility, 'visible');
    assert.equal(typeof first.focused, 'boolean');
    await page.waitForTimeout(250);
    const later = await page.evaluate(script);
    assert.ok(later.frames > first.frames, `frames ${first.frames} then ${later.frames}`);
  } finally { await page.close(); }

  const teams = await pageWith('<div>Loading</div>');
  try {
    const result = await teams.evaluate(script);
    assert.equal(result.status, 'waiting');
    assert.equal(result.page, 'teams.cloud.microsoft/fixture');
  } finally { await teams.close(); }
});

test('preserves bold topics, child indentation and follow-up list items', async () => {
  const page = await pageFor(notes + '<h3>Follow-up tasks</h3><ul><li><strong>Send estimate:</strong> Alex to send it tomorrow.</li></ul>');
  try {
    const result = await ready(page);
    assert.deepEqual(result.notes, ['- **Planning:** Keep the release small.', '  - **Scope:** Confirm the estimate.']);
    assert.deepEqual(result.tasks, ['- [ ] **Send estimate:** Alex to send it tomorrow.']);
  } finally { await page.close(); }
});
test('does not return partial notes before delayed tasks mount', async () => {
  const page = await pageFor(notes);
  try {
    assert.equal((await page.evaluate(script)).status, 'waiting_tasks');
    await page.locator('[role="tabpanel"]').evaluate(el => el.insertAdjacentHTML('beforeend', '<h2>Follow-up tasks</h2><div role="row">Review scope: Alex</div>'));
    assert.deepEqual((await ready(page)).tasks, ['- [ ] **Review scope:** Alex']);
  } finally { await page.close(); }
});
test('accepts an explicit empty task section without fabricating tasks', async () => {
  const page = await pageFor(notes + '<h3>Follow-up tasks</h3><p>No follow-up tasks identified.</p>');
  try { assert.deepEqual((await ready(page)).tasks, []); }
  finally { await page.close(); }
});
test('keeps paragraphs together without duplicate nested row content', async () => {
  const page = await pageFor('<h2>Meeting notes</h2><div role="row"><p><b>Topic:</b> First paragraph.</p><p>Second paragraph.</p></div><h2>Follow-up tasks</h2><p>Send notes: Alex</p>');
  try {
    const result = await ready(page);
    assert.deepEqual(result.notes, ['- **Topic:** First paragraph.\n  Second paragraph.']);
    assert.equal(result.tasks.length, 1);
  } finally { await page.close(); }
});
test('reads div task cards and stops before the next section', async () => {
  const page = await pageFor(notes + '<h3>Follow-up tasks</h3><div>Send update: Alex</div><h3>Transcript</h3><p>Do not import this conversation.</p>');
  try { assert.deepEqual((await ready(page)).tasks, ['- [ ] **Send update:** Alex']); }
  finally { await page.close(); }
});
test('does not include unrelated content outside the recap panel', async () => {
  const page = await pageFor(notes + '<h3>Follow-up tasks</h3><li>Follow up: Alex</li>');
  try {
    await page.evaluate(() => document.body.insertAdjacentHTML('beforeend', '<p>Unrelated chat message</p>'));
    assert.deepEqual((await ready(page)).tasks, ['- [ ] **Follow up:** Alex']);
  } finally { await page.close(); }
});

test('drops playback timestamps, reference controls and task feedback artifacts', async () => {
  const page = await pageFor('<h3>Meeting notes</h3><div role="row"><b>Planning:</b> Keep the release small.<div>00:11</div></div><div role="row" aria-level="2"><button>1</button><button>2</button></div><h3>Follow-up tasks</h3><p>.</p><li><strong>Send estimate:</strong>Alex to send it tomorrow.</li><p>Are these tasks useful?</p>');
  try {
    const result = await ready(page);
    assert.deepEqual(result.notes, ['- **Planning:** Keep the release small.']);
    assert.deepEqual(result.tasks, ['- [ ] **Send estimate:** Alex to send it tomorrow.']);
  } finally { await page.close(); }
});

test('retains substantive times and quantities within sentences', async () => {
  const page = await pageFor('<h3>Meeting notes</h3><div role="row"><strong>Schedule:</strong> Meet at 10:30 with 200 units.<button>01:20</button></div><h3>Follow-up tasks</h3><li>Deliver at 14:00: Alex</li>');
  try {
    const result = await ready(page);
    assert.match(result.notes[0], /Meet at 10:30 with 200 units\./);
    assert.ok(!result.notes[0].includes('01:20'));
    assert.match(result.tasks[0], /14:00/);
  } finally { await page.close(); }
});
