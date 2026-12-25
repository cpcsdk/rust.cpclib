import { test } from 'node:test';
import * as assert from 'node:assert';
import { bundledFolder } from '../lsp/bundled';

test('each system and processor has its own cpclib-lsp', () => {
    assert.strictEqual(bundledFolder('linux', 'x64'), 'linux');
    assert.strictEqual(bundledFolder('linux', 'arm64'), 'linux-arm64');
    assert.strictEqual(bundledFolder('win32', 'x64'), 'windows');
    assert.strictEqual(bundledFolder('win32', 'arm64'), 'windows-arm64');
    assert.strictEqual(bundledFolder('darwin', 'x64'), 'macos');
    assert.strictEqual(bundledFolder('darwin', 'arm64'), 'macos');
});
