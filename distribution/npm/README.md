# submilli

The [Submilli](https://submilli.ai) command-line interface: run agent-written
TypeScript under Blueprint-defined permissions.

```sh
npm install -g submilli
submilli --version

# or without installing
npx submilli --version
```

This package is a small launcher. On first run it downloads the prebuilt
`submilli` executable for your platform from the matching
[GitHub release](https://github.com/submilli/submilli-runtime/releases),
verifies it against the release's `SHA256SUMS`, and caches it. Later runs start
the cached executable directly. Arguments, standard streams, and the exit code
pass through unchanged.

Supported platforms: macOS (Apple Silicon and Intel), Linux x86_64 and arm64
(static musl builds), and Windows x86_64. A platform is available only when the
release publishes its executable; the launcher reports a clear error otherwise.

- Requires Node.js 18 or newer and HTTPS access to `github.com` on first run.
  `HTTPS_PROXY` and `NO_PROXY` are honored (HTTP CONNECT proxies).
- The executable is cached in the package's `vendor/` directory, or in a
  per-user cache (`~/.cache/submilli/npm`, `~/Library/Caches/submilli/npm`, or
  `%LOCALAPPDATA%\submilli\npm`) when the package directory is read-only.
- Set `SUBMILLI_BINARY=/path/to/submilli` to run an existing executable
  instead of downloading one.

Other installation methods, including Homebrew and the install scripts, are
described in the [installation guide](https://github.com/submilli/submilli-runtime/blob/main/docs/part-1-start-here/02-install.md).

Licensed under Apache-2.0.
