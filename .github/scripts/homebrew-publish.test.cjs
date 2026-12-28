const { test } = require('node:test');
const assert = require('node:assert/strict');
const { readdirSync, readFileSync } = require('node:fs');
const { join } = require('node:path');

const ROOT = join(__dirname, '../..');
// A Windows checkout can carry CRLF; the assertions below are about LF text.
const read = (path) => readFileSync(join(ROOT, path), 'utf8').replaceAll('\r', '');

const workflow = read('.github/workflows/homebrew-publish.yml');
const ci = read('.github/workflows/ci.yml');
const cask = read('packaging/homebrew/srelens.rb');
const tauri = JSON.parse(read('apps/desktop/src-tauri/tauri.conf.json'));

test('the cask takes its checksums from the release, as the formula does', () => {
  assert.match(workflow, /node packaging\/homebrew\/render-cask\.mjs "\$VERSION" --out _tap\/Casks\/srelens\.rb/);
  assert.doesNotMatch(workflow, /gh release download|sha256sum/);
  assert.doesNotMatch(cask, /:no_check/);
});

test('the cask installs the desktop product name declared by Tauri', () => {
  assert.match(cask, new RegExp(`app "${tauri.productName}\\.app"`));
});

test('one tap commit publishes the formula and the cask', () => {
  assert.match(workflow, /node packaging\/homebrew\/render\.mjs "\$VERSION" --out _tap\/Formula\/srectl\.rb/);
  assert.match(workflow, /git add Formula\/srectl\.rb Casks\/srelens\.rb\n/);
  assert.doesNotMatch(workflow, /badges\//);
  assert.equal(workflow.match(/git commit -m/g)?.length, 1);
  assert.equal(workflow.match(/git push(?:\s|$)/g)?.length, 1);
});

test('every README offers the cask and a badge that reads its version from the tap', () => {
  const files = ['README.md', ...readdirSync(join(ROOT, 'docs/i18n')).map((name) => `docs/i18n/${name}`)];
  for (const file of files) {
    const text = read(file);
    assert.ok(text.includes('brew install --cask srelens/tap/srelens\n'), `${file} has no cask command`);
    const src = text.match(/src="(https:\/\/img\.shields\.io\/badge\/dynamic\/regex\?[^"]+)"/)?.[1];
    assert.ok(src, `${file} has no Homebrew badge`);
    const query = new URL(src).searchParams;
    assert.equal(query.get('url'), 'https://raw.githubusercontent.com/srelens/homebrew-tap/main/Casks/srelens.rb');
    // The template's version line is the one the published cask carries.
    assert.equal(cask.match(new RegExp(query.get('search')))?.[1], '0.0.0');
  }
});

test('CI runs the offline Homebrew renderer regression suite', () => {
  assert.match(ci, /node --test packaging\/homebrew\/\*\.test\.mjs/);
});
