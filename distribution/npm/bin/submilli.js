#!/usr/bin/env node
'use strict';

// npm launcher for the prebuilt Submilli CLI.
//
// The executable is downloaded lazily on first run instead of from a
// postinstall script. Lifecycle scripts are skipped by `npm i --ignore-scripts`,
// blocked by default in pnpm and Bun, and often disabled in CI or corporate
// policies; a lazy download works the same way under all of them and under
// `npx`. The download is pinned to this package's version, verified against the
// release's SHA256SUMS, and cached so later runs start the binary directly.
//
// Only Node built-ins are used, so the package has no dependencies.

const crypto = require('crypto');
const fs = require('fs');
const http = require('http');
const https = require('https');
const os = require('os');
const path = require('path');
const tls = require('tls');
const { spawn } = require('child_process');

const RELEASES_URL = 'https://github.com/submilli/submilli-runtime/releases';
const MAX_REDIRECTS = 10;
const IDLE_TIMEOUT_MS = 60_000;

// Node's process.platform-process.arch -> Rust target of the release asset.
// Linux uses the static musl builds, which run on any distribution.
const TARGETS = {
  'darwin-arm64': 'aarch64-apple-darwin',
  'darwin-x64': 'x86_64-apple-darwin',
  'linux-arm64': 'aarch64-unknown-linux-musl',
  'linux-x64': 'x86_64-unknown-linux-musl',
  'win32-x64': 'x86_64-pc-windows-msvc',
};

function resolveTarget(platform = process.platform, arch = process.arch) {
  const target = TARGETS[`${platform}-${arch}`];
  if (!target) {
    const supported = Object.keys(TARGETS).join(', ');
    throw new Error(
      `No prebuilt submilli CLI exists for ${platform}-${arch} (supported: ${supported}). ` +
        `See ${RELEASES_URL} or build from source.`,
    );
  }
  return target;
}

function assetName(target) {
  return `submilli-${target}${target.includes('windows') ? '.exe' : ''}`;
}

function downloadUrl(version, file) {
  return `${RELEASES_URL}/download/v${version}/${file}`;
}

// Returns the lowercase SHA-256 listed for `name` in a sha256sum-format file.
function checksumFor(sums, name) {
  const found = [];
  for (const line of sums.split(/\r?\n/)) {
    const match = /^([0-9a-fA-F]{64}) [ *](.+)$/.exec(line.trimEnd());
    if (match && match[2] === name) found.push(match[1].toLowerCase());
  }
  if (found.length === 0) {
    throw new Error(`The release does not publish ${name} (no entry in SHA256SUMS); this platform is not available for this version.`);
  }
  if (found.length > 1) throw new Error(`SHA256SUMS lists ${name} more than once`);
  return found[0];
}

// Candidate cache directories, most preferred first. The package directory
// keeps the binary next to the launcher; a global install owned by another user
// may be read-only, so a per-user cache is the fallback.
function cacheDirs(version, env = process.env, platform = process.platform, pkgRoot = path.join(__dirname, '..')) {
  let userCache;
  if (platform === 'win32') {
    userCache = env.LOCALAPPDATA || path.join(os.homedir(), 'AppData', 'Local');
  } else if (platform === 'darwin') {
    userCache = path.join(os.homedir(), 'Library', 'Caches');
  } else {
    userCache = env.XDG_CACHE_HOME || path.join(os.homedir(), '.cache');
  }
  return [path.join(pkgRoot, 'vendor', version), path.join(userCache, 'submilli', 'npm', version)];
}

function proxyFor(url, env = process.env) {
  const proxy = env.HTTPS_PROXY || env.https_proxy;
  if (!proxy) return null;
  const host = url.hostname.toLowerCase();
  const bypass = (env.NO_PROXY || env.no_proxy || '')
    .split(',')
    .map((entry) => entry.trim().toLowerCase().replace(/^\*?\./, ''))
    .filter(Boolean)
    .some((entry) => entry === '*' || host === entry || host.endsWith(`.${entry}`));
  return bypass ? null : new URL(proxy.includes('://') ? proxy : `http://${proxy}`);
}

// Opens a TLS socket to url's host through the configured HTTP CONNECT proxy.
// Resolves to null when no proxy applies, so https.get connects directly.
function connectThroughProxy(url) {
  const proxy = proxyFor(url);
  if (!proxy) return Promise.resolve(null);
  const port = Number(url.port) || 443;
  if (proxy.protocol !== 'http:') {
    return Promise.reject(new Error(`Unsupported HTTPS_PROXY scheme ${proxy.protocol} (use an http:// proxy)`));
  }
  return new Promise((resolve, reject) => {
    const headers = { Host: `${url.hostname}:${port}` };
    if (proxy.username) {
      const auth = `${decodeURIComponent(proxy.username)}:${decodeURIComponent(proxy.password)}`;
      headers['Proxy-Authorization'] = `Basic ${Buffer.from(auth).toString('base64')}`;
    }
    const req = http.request({
      host: proxy.hostname,
      port: Number(proxy.port) || 80,
      method: 'CONNECT',
      path: `${url.hostname}:${port}`,
      headers,
    });
    req.once('connect', (res, socket) => {
      if (res.statusCode !== 200) {
        socket.destroy();
        reject(new Error(`Proxy refused CONNECT to ${url.hostname}: HTTP ${res.statusCode}`));
        return;
      }
      resolve(tls.connect({ socket, servername: url.hostname }));
    });
    req.once('error', reject);
    req.end();
  });
}

// GETs an https URL, following redirects, and resolves with the 200 response.
async function get(href, redirects = 0) {
  const url = new URL(href);
  if (url.protocol !== 'https:') throw new Error(`Refusing non-HTTPS download URL ${href}`);
  const socket = await connectThroughProxy(url);
  const res = await new Promise((resolve, reject) => {
    const options = { headers: { 'User-Agent': 'submilli-npm-launcher' } };
    if (socket) {
      options.agent = false;
      options.createConnection = () => socket;
    }
    const req = https.get(url, options, resolve);
    req.setTimeout(IDLE_TIMEOUT_MS, () => req.destroy(new Error(`Timed out downloading ${href}`)));
    req.once('error', reject);
  });
  const { statusCode, headers } = res;
  if (statusCode >= 300 && statusCode < 400 && headers.location) {
    res.resume();
    if (redirects >= MAX_REDIRECTS) throw new Error(`Too many redirects downloading ${href}`);
    return get(new URL(headers.location, url).href, redirects + 1);
  }
  if (statusCode !== 200) {
    res.resume();
    throw new Error(`Downloading ${href} failed: HTTP ${statusCode}`);
  }
  return res;
}

async function fetchText(href) {
  const res = await get(href);
  const chunks = [];
  for await (const chunk of res) chunks.push(chunk);
  return Buffer.concat(chunks).toString('utf8');
}

// Streams href into file and resolves with the hex SHA-256 of what was written.
async function fetchToFile(href, file) {
  const res = await get(href);
  const hash = crypto.createHash('sha256');
  const out = fs.createWriteStream(file, { mode: 0o755 });
  await new Promise((resolve, reject) => {
    res.on('data', (chunk) => hash.update(chunk));
    res.once('error', reject);
    out.once('error', reject);
    // 'close' (not 'finish') guarantees the descriptor is closed; spawning a
    // file that is still open for writing fails with ETXTBSY on Linux.
    out.once('close', resolve);
    res.pipe(out);
  });
  return hash.digest('hex');
}

function cachedBinary(dirs, name) {
  for (const dir of dirs) {
    const file = path.join(dir, name);
    if (fs.existsSync(file)) return file;
  }
  return null;
}

async function ensureBinary() {
  const { version } = require('../package.json');
  const name = assetName(resolveTarget());
  const dirs = cacheDirs(version);
  const cached = cachedBinary(dirs, name);
  if (cached) return cached;

  process.stderr.write(`submilli: downloading ${name} v${version} (first run only)\n`);
  const expected = checksumFor(await fetchText(downloadUrl(version, 'SHA256SUMS')), name);
  let lastError;
  for (const dir of dirs) {
    const dest = path.join(dir, name);
    const temp = path.join(dir, `.${name}.${process.pid}.tmp`);
    try {
      fs.mkdirSync(dir, { recursive: true });
      const actual = await fetchToFile(downloadUrl(version, name), temp);
      if (actual !== expected) {
        throw Object.assign(new Error(`Checksum mismatch for ${name}: expected ${expected}, got ${actual}`), { fatal: true });
      }
      fs.chmodSync(temp, 0o755);
      try {
        // Rename is atomic, so concurrent first runs never see a partial file.
        fs.renameSync(temp, dest);
      } catch (error) {
        // Windows cannot replace an executable another first run already started.
        if (!fs.existsSync(dest)) throw error;
        fs.rmSync(temp, { force: true });
      }
      return dest;
    } catch (error) {
      fs.rmSync(temp, { force: true });
      if (error.fatal || !['EACCES', 'EPERM', 'EROFS'].includes(error.code)) throw error;
      lastError = error;
    }
  }
  throw lastError;
}

// Signals whose default action terminates Node without a core dump; re-raising
// a core-dumping signal would overwrite the child's core file with Node's.
const RERAISED_SIGNALS = new Set(['SIGINT', 'SIGTERM', 'SIGHUP', 'SIGKILL']);

function run(binary, args) {
  // argv0 keeps usage text naming `submilli`, not the cached asset file name.
  const child = spawn(binary, args, { stdio: 'inherit', argv0: 'submilli' });
  // Terminal signals (Ctrl-C, Ctrl-\) already reach the child through the
  // process group, so the launcher only ignores them; signals aimed at this
  // process alone are forwarded.
  const ignore = () => {};
  const forward = (signal) => child.kill(signal);
  const handlers = { SIGINT: ignore, SIGQUIT: ignore, SIGTERM: forward, SIGHUP: forward };
  for (const [signal, handler] of Object.entries(handlers)) process.on(signal, handler);
  child.once('error', (error) => {
    process.stderr.write(`submilli: failed to start ${binary}: ${error.message}\n`);
    process.exit(1);
  });
  child.once('exit', (code, signal) => {
    for (const [name, handler] of Object.entries(handlers)) process.removeListener(name, handler);
    if (signal && RERAISED_SIGNALS.has(signal)) {
      // Re-raise so the caller sees the same signal; the handlers are gone, so
      // the default action terminates this process.
      process.kill(process.pid, signal);
    } else if (signal) {
      // Node gives other signals a meaning (SIGUSR1 starts the inspector),
      // ignores them (SIGPIPE) or would dump core, so exit as a shell reports
      // a signal death.
      process.exit(128 + (os.constants.signals[signal] ?? 0));
    } else {
      process.exit(code ?? 1);
    }
  });
}

async function main() {
  // SUBMILLI_BINARY runs an existing executable, e.g. offline or air-gapped.
  const binary = process.env.SUBMILLI_BINARY || (await ensureBinary());
  run(binary, process.argv.slice(2));
}

if (require.main === module) {
  main().catch((error) => {
    process.stderr.write(`submilli: ${error.message}\n`);
    process.exit(1);
  });
}

module.exports = { TARGETS, resolveTarget, assetName, downloadUrl, checksumFor, cacheDirs, proxyFor };
