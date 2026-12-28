const { test } = require('node:test');
const assert = require('node:assert/strict');
const { existsSync, readFileSync } = require('node:fs');
const { join, posix } = require('node:path');

const root = join(__dirname, '../..');
const read = (path) => readFileSync(join(root, path), 'utf8').replace(/\r\n/g, '\n');
const WORKFLOW = '.github/workflows/macos-watchdog.yml';

// The trigger section, without comments.
function triggers() {
  assert.ok(existsSync(join(root, WORKFLOW)), `${WORKFLOW} is missing`);
  const text = read(WORKFLOW).replace(/^\s*#.*\n/gm, '');
  return text.slice(text.indexOf('\non:\n'), text.indexOf('\nconcurrency:'));
}

// The crates `crate` ships with: its own directory and its path dependencies',
// dev-dependencies left out, because the watchdog's tests use none of them.
function crateDirs(crate, seen = new Set()) {
  if (seen.has(crate)) return seen;
  seen.add(crate);
  let section = '';
  for (const line of read(`${crate}/Cargo.toml`).split('\n')) {
    section = line.match(/^\[(.+)\]/)?.[1] ?? section;
    const path = line.match(/^[^#]*\bpath\s*=\s*"([^"]+)"/)?.[1];
    if (path && /(^|\.)(build-)?dependencies(\.|$)/.test(section)) {
      crateDirs(posix.join(crate, path), seen);
    }
  }
  return seen;
}

test('the macOS watchdog job is not in ci.yml, which runs on every pull request', () => {
  assert.ok(!/^  macos-watchdog:/m.test(read('.github/workflows/ci.yml')));
});

test('the macOS watchdog runs on every push to a shared branch', () => {
  assert.match(triggers(), /\n  push:\n    branches: \[dev, main, feat\/ui-next\]\n  pull_request:/);
});

test('the macOS watchdog runs on a pull request that changes the extension host or what it is built from', () => {
  const [, filter] = triggers().split('\n  pull_request:\n');
  assert.match(filter, /^    branches: \[dev, main, feat\/ui-next\]\n    paths:\n/);
  const paths = [...filter.matchAll(/^      - (\S+)$/gm)].map((match) => match[1]);
  const crates = [...crateDirs('crates/plugin-host')].map((dir) => `${dir}/**`);
  assert.deepEqual(
    paths.sort(),
    [...crates, 'Cargo.toml', 'Cargo.lock', 'rust-toolchain.toml', WORKFLOW].sort(),
  );
});
