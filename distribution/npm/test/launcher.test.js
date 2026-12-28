'use strict';

// Offline checks for the launcher's platform mapping and checksum parsing.
const assert = require('node:assert/strict');
const path = require('node:path');
const test = require('node:test');

const launcher = require('../bin/submilli.js');

test('maps supported platforms to release targets', () => {
  assert.equal(launcher.resolveTarget('darwin', 'arm64'), 'aarch64-apple-darwin');
  assert.equal(launcher.resolveTarget('darwin', 'x64'), 'x86_64-apple-darwin');
  assert.equal(launcher.resolveTarget('linux', 'x64'), 'x86_64-unknown-linux-musl');
  assert.equal(launcher.resolveTarget('linux', 'arm64'), 'aarch64-unknown-linux-musl');
  assert.equal(launcher.resolveTarget('win32', 'x64'), 'x86_64-pc-windows-msvc');
});

test('rejects unsupported platforms with the supported list', () => {
  assert.throws(() => launcher.resolveTarget('win32', 'arm64'), /No prebuilt submilli CLI exists for win32-arm64.*linux-x64/);
  assert.throws(() => launcher.resolveTarget('freebsd', 'x64'), /freebsd-x64/);
});

test('names assets and URLs like the release workflow', () => {
  assert.equal(launcher.assetName('x86_64-pc-windows-msvc'), 'submilli-x86_64-pc-windows-msvc.exe');
  assert.equal(launcher.assetName('aarch64-apple-darwin'), 'submilli-aarch64-apple-darwin');
  assert.equal(
    launcher.downloadUrl('0.6.7', 'SHA256SUMS'),
    'https://github.com/submilli/submilli-runtime/releases/download/v0.6.7/SHA256SUMS',
  );
});

test('reads the matching checksum and nothing else', () => {
  const a = 'A'.repeat(64);
  const b = 'b'.repeat(64);
  const sums = `${a}  submilli-x86_64-apple-darwin\r\n${b} *submilli-server-x86_64-apple-darwin\n`;
  assert.equal(launcher.checksumFor(sums, 'submilli-x86_64-apple-darwin'), 'a'.repeat(64));
  assert.throws(() => launcher.checksumFor(sums, 'submilli-aarch64-unknown-linux-musl'), /does not publish/);
  assert.throws(() => launcher.checksumFor(`${a}  x\n${b}  x\n`, 'x'), /more than once/);
});

test('prefers the package directory, then a per-user cache', () => {
  const linux = launcher.cacheDirs('1.2.3', { XDG_CACHE_HOME: '/xdg' }, 'linux', '/pkg');
  assert.deepEqual(linux, [path.join('/pkg', 'vendor', '1.2.3'), path.join('/xdg', 'submilli', 'npm', '1.2.3')]);
  const windows = launcher.cacheDirs('1.2.3', { LOCALAPPDATA: 'C:\\L' }, 'win32', '/pkg');
  assert.equal(windows[1], path.join('C:\\L', 'submilli', 'npm', '1.2.3'));
});

test('honors HTTPS_PROXY and NO_PROXY', () => {
  const url = new URL('https://github.com/x');
  assert.equal(launcher.proxyFor(url, {}), null);
  assert.equal(launcher.proxyFor(url, { HTTPS_PROXY: 'proxy:3128' }).host, 'proxy:3128');
  assert.equal(launcher.proxyFor(url, { https_proxy: 'http://p:1', NO_PROXY: 'example.com,.github.com' }), null);
  assert.equal(launcher.proxyFor(url, { HTTPS_PROXY: 'http://p:1', NO_PROXY: 'notgithub.com' }).hostname, 'p');
});
