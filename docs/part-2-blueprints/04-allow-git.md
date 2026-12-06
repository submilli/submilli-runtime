---
title: "Allow Git"
description: "How to let a program clone a repository, find and change what it needs, and commit: set the identity and its token, grant the Git and file operations, and run it."
slug: blueprints/allow-git
sidebar:
  order: 4
authorship:
  label: ai-assisted
  confirmed: true
  contentHash: "c75c712bd5cf2d248f093944b25a6642a30c038f806da080dd30932404777158"
  confirmedAt: "2026-11-29T16:56:00.000Z"
---

Coding assistants write the code. A Submilli agent more often needs to
read it. An agent on the support line hears about a bug or a feature
request, and the fastest way to triage it is the repository itself. The
agent finds where the feature lives and says how deep the change goes.
Repositories also hold more than code. Notes and memory kept in Git get
history, diffs, and review for free, so some memory frameworks store an
agent's memory that way. In a program, `submilli:git` does the repository
work and `submilli:code` the finding and editing, both inside the
program's filesystem. The Blueprint decides which repository, which
directory, and whether the program may commit at all.

This guide shows you how to let a program clone a repository, search and
edit it, and commit. The example clones GitHub's Hello-World repository
into `/repo`. Substitute your remote and paths.

## Start from an empty Blueprint

```sh
submilli blueprint init coder
```

```text
✓ created blueprint.yaml (name: coder)
```

## Set the identity

`submilli:git` is off until the Blueprint gives it an identity, because
the Blueprint, not the program, authors the commits it makes. The
module speaks HTTPS and not SSH, so the identity also carries the
username a remote will ask for:

```sh
submilli blueprint git set --name "Support Agent" --email agent@pied-piper.example --username agent
```

```text
Configured Git in blueprint.yaml. Configure grants with `submilli blueprint capability add`.
```

```yaml title="blueprint.yaml (fragment)"
git:
  identity:
    name: Support Agent
    email: agent@pied-piper.example
  username: agent
```

When a remote asks for credentials, Submilli sends the secret named
`GIT_TOKEN` with that username, and the program never sees it. Declare it
and put the value in the store. A public repository never asks, and the
token goes unused:

```sh
submilli blueprint secret add GIT_TOKEN --store git_token
submilli secret put git_token
```

```text
✓ declared secret 'GIT_TOKEN' (store: git_token) in blueprint.yaml
Value for 'git_token': [hidden]
Stored secret 'git_token'
```

If you want the session recorded in the author, a value may include a
variable, as in `--name 'Support Agent (${vars.customerId})'`. Single
quotes keep the shell from expanding it. `submilli blueprint git show`
prints the identity and whether `GIT_TOKEN` is declared, without the
value. `git remove` drops the block and leaves the secret and the rules in place.

## What programs can do with it

A program works on a repository through the `Repository` class of
`submilli:git`:

```sh
submilli docs submilli:git
```

```text
submilli:git — Capability-controlled Git repositories in the VFS, with HTTPS remotes.
…
class Repository {
  static clone(url: string, path: string, options?: { branch?: string; depth?: number; full?: boolean; singleBranch?: boolean }): Repository;
  static init(path: string, options?: { branch?: string }): Repository;
  static open(path: string): Repository;
  add(paths: string[]): void;
  commit(message: string, options?: { allowEmpty?: boolean }): string;
  status(): { branch?: string; clean: boolean; entries: { … }[] };
  log(options?: { limit?: number; offset?: number }): { commits: { … }[]; nextOffset?: number };
  diff(options?: { from?: string; mode?: string; to?: string }): { binaryPaths: string[]; patch: string };
  fetch(remote?: string, branch?: string, options?: { depth?: number; full?: boolean }): { branches: string[] };
  pull(remote?: string, branch?: string, options?: { depth?: number; full?: boolean }): { current: string; previous: string };
  push(remote?: string, branch?: string): { branch: string; current: string; previous?: string; upToDate: boolean };
  …
}
```

`clone` defaults to shallow single-branch history (50 commits, `singleBranch: true`), and an initial `fetch` into an empty repository defaults to 50 commits. Later `fetch` and `pull` calls keep the repository's existing shallow or full history unless you pass `{ depth }`, `{ full: false }`, or `{ full: true }` to deepen, re-shallow, or unshallow. On `clone`, `{ full: true }` fetches full history for all branches (unless `branch` or `singleBranch: true` is specified), and `{ singleBranch: false }` fetches all remote branches.

Git has eight capabilities:

```sh
submilli blueprint capability list submilli:git
```

```text
submilli:git
  git.open — Open an existing repository; a denial does not reveal whether it exists
      fields: path: string
      example filter: path == "/repo"
  git.read — Inspect status, history, diffs, files, branches, and remotes
      fields: path: string
      example filter: path == "/repo"
  git.write — Stage paths, create or switch branches, and configure remotes
      fields: path: string
      example filter: path == "/repo"
  git.init — Create a local repository and its VFS directory
      fields: path: string
      example filter: path == "/repo"
  git.clone — Clone an HTTPS repository into a VFS directory
      fields: path: string, remoteName: string, remote: string, branch: string
      example filter: path == "/repo" and remote == "https://github.com/pied-piper/project.git"
  git.fetch — Fetch or pull HTTPS remote branches into an existing repository
      fields: path: string, remoteName: string, remote: string, branch: string
      example filter: path == "/repo" and remote == "https://github.com/pied-piper/project.git"
  git.push — Push a local branch to an HTTPS remote (fast-forward and new branches only)
      fields: path: string, remoteName: string, remote: string, branch: string
      example filter: path == "/repo" and remote == "https://github.com/pied-piper/project.git" and branch == "main"
  git.commit — Commit staged changes with blueprint identity
      fields: path: string, branch: string
      example filter: path == "/repo" and branch == "main"
```

## The workspace tools

`submilli:code` finds and changes code. It has the workspace tools a
coding agent expects, such as numbered reads, search, tree, and anchored
edits that return a diff:

```sh
submilli docs submilli:code
```

```text
submilli:code — Workspace tools: numbered reads, search, glob, tree, anchored edits and unified diffs.
…
function read(path: string, offset?: number, limit?: number): { lines: { line: number; text: string }[]; path: string; truncated: boolean };
function search(pattern: string, options?: { caseSensitive?: boolean; context?: number; exclude?: string[]; include?: string[]; limit?: number; mode?: string; path?: string }): { … };
function tree(path: string, depth?: number): { entries: { depth: number; kind: string; modifiedAt: number; path: string }[]; truncated: boolean };
function edit(path: string, oldString: string, newString: string, replaceAll?: boolean, nearLine?: number): { changed: boolean; diagnostics: { … }[]; diff: string; success: boolean };
…
```

It has no capabilities of its own. Reads use `fs.read`, navigation uses
`fs.list` and `fs.stat`, and edits use `fs.read` and `fs.write`.

## Grant the operations

Let the program clone one repository into `/repo` and commit there, and
read, list, and edit under it:

```sh
submilli blueprint capability add git.clone \
  --filter 'path == "/repo" and remote == "https://github.com/octocat/Hello-World.git"'
submilli blueprint capability add git.write --filter 'path == "/repo"'
submilli blueprint capability add git.commit --filter 'path == "/repo"'
submilli blueprint capability add fs.read --filter 'path == "/repo" or path glob "/repo/*"'
submilli blueprint capability add fs.list --filter 'path == "/repo" or path glob "/repo/*"'
submilli blueprint capability add fs.write --filter 'path glob "/repo/*"'
submilli blueprint capability add fs.stat
```

```text
✓ added allow git.clone (filter: path == "/repo" and remote == "https://github.com/octocat/Hello-World.git") to caller 'main' in blueprint.yaml
  Clone an HTTPS repository into a VFS directory
  filter fields: path: string, remoteName: string, remote: string, branch: string
✓ added allow git.write (filter: path == "/repo") to caller 'main' in blueprint.yaml
  Stage paths, create or switch branches, and configure remotes
  filter fields: path: string
✓ added allow git.commit (filter: path == "/repo") to caller 'main' in blueprint.yaml
  Commit staged changes with blueprint identity
  filter fields: path: string, branch: string
✓ added allow fs.read (filter: path == "/repo" or path glob "/repo/*") to caller 'main' in blueprint.yaml
  Read files and code workspace content (including search and ignore rules)
  filter fields: path: string, length: number, chunkSize: number, recursive: boolean
✓ added allow fs.list (filter: path == "/repo" or path glob "/repo/*") to caller 'main' in blueprint.yaml
  List directory entries (including code search, glob and tree)
  filter fields: path: string, recursive: boolean
✓ added allow fs.write (filter: path glob "/repo/*") to caller 'main' in blueprint.yaml
  Create, write, append, or apply code edits to files
  filter fields: path: string, length: number, max_bytes: number, diff: string
✓ added allow fs.stat to caller 'main' in blueprint.yaml
  Inspect metadata (including code workspace discovery)
  filter fields: path: string, recursive: boolean
```

Each operation needs its own rule and no other. `git.clone` creates and
fills `/repo` with no `fs` rule and no `git.open` rule. The example stages
with `add`, so it also needs `git.write` for `/repo`. Opening an existing
repository needs `git.open`, and inspection needs `git.read`. Neither comes
with `git.clone` or `git.commit`. A repository value does not carry the
grant: the caller whose code runs the method is checked again. `fs.stat` is
left unfiltered because the workspace tools look for ignore files up to
the root before a search, and `stat` reveals only metadata. `remote` is
the full HTTPS URL. Refer to [permissions](/docs/reference/permissions)
for how paths are normalized, for filtering on `branch`, and for the rules
an existing Blueprint needs when it starts opening, reading, or changing a
repository locally.

If the program should fetch or pull later, grant `git.fetch` for the same
path:

```sh
submilli blueprint capability add git.fetch --filter 'path == "/repo"'
```

```text
✓ added allow git.fetch (filter: path == "/repo") to caller 'main' in blueprint.yaml
  Fetch or pull HTTPS remote branches into an existing repository
  filter fields: path: string, remoteName: string, remote: string, branch: string
```

## Run a program

Create `review.ts`. It clones the repository, searches it for the text a
customer mentioned, and records what it found in a commit:

```typescript title="review.ts"
import { Repository } from "submilli:git";
import * as code from "submilli:code";

function main(): string {
    const repo = Repository.clone("https://github.com/octocat/Hello-World.git", "/repo", { branch: "master" });
    const hits = code.search("Hello", { path: "/repo" }).matches.length;
    const edit = code.edit("/repo/README", "Hello World!", "Hello World! Reviewed by the support agent.");
    repo.add(["."]);
    const commit = repo.commit("Note the review");
    return `${hits} match, committed ${commit.slice(0, 7)}\n${edit.diff}`;
}
```

```sh
submilli run --blueprint blueprint.yaml review.ts
```

```text
1 match, committed 3324dc2
--- a
+++ b
@@ -1,1 +1,1 @@
-Hello World!
+Hello World! Reviewed by the support agent.
```

The repository lives in the program's filesystem, so the `vfs` mode
decides how long the commit lasts. Refer to [Keep files and
state](/docs/blueprints/keep-files-and-state).

## The result

```yaml title="blueprint.yaml"
kind: blueprint
name: coder
secrets:
  GIT_TOKEN:
    store: git_token
git:
  identity:
    name: Support Agent
    email: agent@pied-piper.example
  username: agent
default: deny
permissions:
  main:
  - capability: git.clone
    filter: path == "/repo" and remote == "https://github.com/octocat/Hello-World.git"
    action: allow
  - capability: git.write
    filter: path == "/repo"
    action: allow
  - capability: git.commit
    filter: path == "/repo"
    action: allow
  - capability: fs.read
    filter: path == "/repo" or path glob "/repo/*"
    action: allow
  - capability: fs.list
    filter: path == "/repo" or path glob "/repo/*"
    action: allow
  - capability: fs.write
    filter: path glob "/repo/*"
    action: allow
  - capability: fs.stat
    action: allow
```
