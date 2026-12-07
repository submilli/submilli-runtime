---
title: "Deploy Submilli Agents in your cloud"
description: "Architecture, storage, vault secret, uploads, OIDC sign-in, container setup, and v0.1.54 limits for deploying Submilli Agents in your own cloud account."
slug: agents/deploy-byoc
docType: how-to
product: agents
sidebar:
  label: "Deploy in your cloud"
  order: 8
authorship:
  label: ai-generated
  confirmed: true
  contentHash: "9744365a6a54be45c089730563c90f1e3103a61c1c6fb445e916e7a7bfa7fad5"
  confirmedAt: "2026-12-07T22:37:04.923Z"
---

Submilli Agents Enterprise supports bring-your-own-cloud (BYOC) deployment so credentials, session transcripts, and volumes stay inside infrastructure you operate. Enterprise usage is metered by WebAssembly fuel with a \$5,000/month minimum.

You need four things before starting the server container:

- A Linux container host (Docker, AWS ECS Fargate, or single-replica Kubernetes) with access to pull `ghcr.io/submilli/submilli-agents` (`linux/amd64` or `linux/arm64`).
- Persistent disk mounted at `/data` for volumes, compiled Packages, Skills, and durable objects, plus either SQLite on `/data` or a PostgreSQL 17 server.
- One random 32-byte node secret stored in AWS Secrets Manager (or another secret store) and passed in as an environment variable or read-only file.
- An OIDC identity provider (such as Google Workspace or Okta) with `{public_url}/v1/auth/callback` added as a redirect URI.

## Deployment architecture

A single-workspace installation runs one `submilli-agents-server` process. That binary serves the REST API (`/v1/*`), inbound OAuth 2.1 server (`/oauth/*`), Workspace MCP (`/mcp`), embedded Submilli Runtime WebAssembly engine, and the bundled web Console SPA (`/usr/share/submilli-agents/console`).

```text
HTTPS load balancer / TLS termination
  |
  v
submilli-agents-server (single replica, non-root UID 10001)
  |-- SQLite or PostgreSQL 17  (catalog revisions, sessions, transcripts, approvals, durable metadata)
  |-- /data storage_dir / EFS  (volumes, Memory Git repos, Package cache, Skills, durable objects)
  |-- 32-byte node secret      (XChaCha20-Poly1305 vault + HKDF OAuth & durable history keys)
  |-- Optional S3 + GuardDuty  (browser uploads, presigned PUT/GET, GuardDuty malware tag polling)
  |-- stdout / stderr logs     (tracing logs -> CloudWatch or your log collector)
```

For multi-tenant installations (matching Submilli's own AWS ECS Fargate reference stack in `deploy/aws/`), a stateless `nginx` workspace gateway sits behind an HTTPS load balancer and proxies `/w/<workspace>/*`, OAuth `.well-known` discovery paths, and `/v1/auth/callback` or `/v1/oauth/callback` to each workspace's dedicated task over private DNS (`<workspace>.workspaces.internal:8080`). Each workspace task gets its own isolated database, EFS Access Point (`/workspaces/<workspace>`), S3 prefix (`ws/<workspace>/*`), and HKDF-derived node secret.

## Write `node.toml`

Create a configuration file (`node.toml`) for your workspace. `submilli-agents-server` rejects unknown keys at startup (`deny_unknown_fields`), so keep only supported sections.

```toml
public_url = "https://agents.pied-piper.example"
storage_dir = "/data"
console_dir = "/usr/share/submilli-agents/console"

# 32-byte base64 key read from environment or a mounted file.
secret = { env = "SUBMILLI_SECRET" }

# Optional GitHub token for private Package repositories and higher API limits.
github_token = { env = "GITHUB_TOKEN" }

# Default wait timeout for approvals and human questions (seconds).
approval_timeout = 86400
max_suspended_runs = 256

[database]
mode = "postgres"
host = "pied-piper-pg.internal"
port = 5432
database = "submilli_pied_piper"
user = "submilli_app"
password = { env = "POSTGRES_PASSWORD" }
ssl_mode = "verify-full"
ssl_root_cert = "/etc/submilli/rds-ca.pem"

[[oidc]]
name = "google"
issuer = "https://accounts.google.com"
client_id = "your-oidc-client-id"
principals = "users"
user_match = "email"

[oauth]
provider = "google"
client_id = "your-oidc-client-id"
client_secret = { env = "OIDC_CLIENT_SECRET" }

[mcp]
enabled = true

[uploads]
bucket = "pied-piper-agent-uploads"
region = "us-east-1"
prefix = "ws/pied-piper/"
malware_scan = true

[runtime]
private_network = false
insecure_http = false
```

A few configuration points matter most in production:

- Omit `[database]` (or set `mode = "sqlite"`) to run on SQLite. To migrate an existing SQLite installation into an empty PostgreSQL 17 database, start once with `mode = "migrate_to_postgres"`, let the transactional copy finish, then switch to `mode = "postgres"`.
- Vault encryption (`SingleKeyVault`, `XChaCha20-Poly1305`) uses `secret`. That same 32-byte value derives the Ed25519 signing key for inbound OAuth 2.1 (`HKDF-SHA256`) and the durable execution history key, so keep it unchanged across restarts.
- Browser uploads go straight to S3 through single-use presigned `PUT` URLs (`If-None-Match: *`) encrypted with `SSE-S3` (`AES256`). With `malware_scan = true`, the server polls S3 for the `GuardDutyMalwareScanStatus` tag and accepts an upload only when GuardDuty writes `NO_THREATS_FOUND`.
- Agent sandboxes block loopback, link-local, RFC 1918, and plain HTTP traffic by default (`private_network = false`, `insecure_http = false`).

## Run the container as a single replica

Generate a 32-byte base64 node secret once and store it in your secret manager:

```sh
openssl rand -base64 32
```

Run `ghcr.io/submilli/submilli-agents` as a single replica (`desired_count = 1` on ECS with `maximum_percent = 100` and `minimum_healthy_percent = 0`, or `strategy.type: Recreate` on Kubernetes). The container runs as non-root UID/GID `10001:10001` and listens on `PORT` (default `8080`):

```sh
docker run -d \
  --name submilli-pied-piper \
  --restart unless-stopped \
  -p 8080:8080 \
  -e PORT=8080 \
  -e RUST_LOG=info \
  -e SUBMILLI_SECRET="$SUBMILLI_SECRET" \
  -e POSTGRES_PASSWORD="$POSTGRES_PASSWORD" \
  -e OIDC_CLIENT_SECRET="$OIDC_CLIENT_SECRET" \
  -v /srv/pied-piper/data:/data \
  -v /srv/pied-piper/node.toml:/etc/submilli/node.toml:ro \
  -v /srv/pied-piper/operator:/etc/submilli/operator:ro \
  ghcr.io/submilli/submilli-agents:v0.1.54
```

Mount an operator YAML folder (for example `/etc/submilli/operator`) and reference it in `node.toml` to declare initial workspace admins (`User`, `ClusterRoleBinding`), global `ModelProvider` and `Model` definitions, `OAuthProvider` presets, `Package` resources, and `Space` grants on startup. Operator-declared resources cannot be altered by users in the Console or API.

## Logs, backups, and single-node limits

Operational audit records (immutable catalog revisions, session transcripts, approval decisions, trigger ticks, and webhook deliveries) live inside your PostgreSQL or SQLite database. The server writes structured `tracing` logs (including approval commits and Workspace MCP tool calls) to stdout/stderr controlled by `RUST_LOG`. Collect stdout/stderr with CloudWatch Logs or your platform log shipper. Unlike standalone [Submilli Runtime](/docs/runtime/reference/audit-trail/), `submilli-agents-server` does not have a `[logging]` block or `submilli.audit/1` logfmt file sink in `v0.1.54`.

Because `submilli-agents-server` enforces singleton ownership with OS file locks on `<database_path>.lock` and `.submilli-storage` markers under `storage_dir` (waiting up to `lock_wait_seconds`, default `300` seconds), rolling blue/green updates cannot run two replicas against the same data. Deployments briefly stop the old process, start the new one, and replay open durable sessions from SQL and `/data/durable-objects/`. Back up your PostgreSQL database and `/data` volume together so catalog state, transcripts, Memory Git repos, and volumes stay consistent.

## What ships for BYOC in v0.1.54 and what is open

| Area | Shipped in v0.1.54 | Open or planned |
| --- | --- | --- |
| Container and AWS reference stack | Multi-arch `ghcr.io/submilli/submilli-agents` image with bundled Console SPA, plus multi-tenant AWS ECS Fargate + Cloud Map + nginx gateway + RDS Postgres 17 + EFS + S3/GuardDuty Terraform reference in `deploy/aws/` | Turnkey single-customer BYOC Terraform module, Helm chart, and Kubernetes manifests |
| Database and storage | SQLite (WAL) and PostgreSQL 17 (`REPEATABLE READ`, `ssl_mode = "verify-full"`, `migrate_to_postgres`), encrypted EFS Access Points | PostgreSQL IAM auth token refresh, PostgreSQL advisory-lock fencing, Multi-AZ RDS, and coordinated RDS + EFS DR automation |
| Networking | HTTPS ALB termination, default SSRF/private-network blocking for agent code | Private-subnet NAT egress topology in `deploy/aws/` and corporate outbound HTTP proxy support (MCP and OAuth clients currently set `.no_proxy()`) |
| Vault and uploads | `XChaCha20-Poly1305` vault keyed from a single 32-byte node secret, S3 uploads with `SSE-S3` (`AES256`) and GuardDuty Malware Protection | AWS KMS vault integration, multi-key rotation, and KMS-encrypted upload bucket support |
| Availability and audit | Single-node durable crash recovery, SQL operational history, `tracing` stdout/stderr logs, optional privacy-preserving `[analytics]` counts | Multi-node HA clustering, cross-host takeover, OIDC group-to-role claims, and a dedicated SIEM audit-log sink |

## Verify the deployment

After the container starts behind your HTTPS load balancer, check health, OIDC login, and MCP metadata:

1. Request the unauthenticated health and readiness endpoints:

```sh
curl -fsS https://agents.pied-piper.example/healthz
curl -fsS https://agents.pied-piper.example/readyz
```

Both should return HTTP `200` and `ok`. If `/readyz` returns `503 not ready`, check container stdout for PostgreSQL connection, TLS CA, or storage lock errors.

2. Open `https://agents.pied-piper.example/` in your browser, sign in as a `Workspace admin`, and check that **Workspace settings** loads.
3. If `[mcp] enabled = true`, check that protected-resource discovery returns JSON:

```sh
curl -fsS https://agents.pied-piper.example/.well-known/oauth-protected-resource/mcp
```

## Next steps

- Review the full trust model and single-node crash recovery limits in [Security architecture](/docs/agents/security/).
- Connect Codex, Claude Code, or Cursor to your deployed workspace in [Workspace MCP](/docs/agents/workspace-mcp/).
- Talk to the Submilli team about Enterprise BYOC deployment through [Contact us](https://submilli.ai/contact/).
