const { test } = require('node:test');
const assert = require('node:assert/strict');
const { readdirSync, readFileSync } = require('node:fs');
const { join } = require('node:path');

const ROOT = join(__dirname, '../..');
const workflow = readFileSync(join(ROOT, '.github/workflows/winget-publish.yml'), 'utf8');

test('the submission token reaches wingetcreate by environment, not on its command line', () => {
  assert.match(workflow, /WINGET_CREATE_GITHUB_TOKEN: \$\{\{ secrets\.WINGET_TOKEN \}\}/);
  assert.doesNotMatch(workflow, /--token/);
});

test('every manifest uses the schema winget-pkgs asks for', () => {
  const dir = join(ROOT, 'packaging/winget');
  const manifests = readdirSync(dir).filter((name) => name.endsWith('.yaml'));
  assert.equal(manifests.length, 6);
  for (const name of manifests) {
    assert.match(readFileSync(join(dir, name), 'utf8'), /^ManifestVersion: 1\.28\.0\r?$/m, name);
  }
});
