---
title: "Deploy Submilli Agents in your cloud"
description: "Architecture, storage, vault secret, uploads, OIDC sign-in, container setup, and limits for deploying Submilli Agents in your own cloud account."
slug: agents/deploy-byoc
docType: how-to
product: agents
sidebar:
  label: "Deploy in your cloud"
  order: 8
---

Submilli Agents Enterprise runs in Submilli's cloud by default. You can also bring your own cloud (BYOC) and run it in your own account. Both are metered by WebAssembly fuel, which counts the compute your agents' programs use. Enterprise has a $5,000/month minimum, with no setup fee. See [pricing](https://submilli.ai/pricing/) for Enterprise terms, and [talk to us](https://submilli.ai/contact/) about container image access before you start.

## Choose where it runs

| Topic | Submilli's cloud (default) | Your cloud account (BYOC) |
| --- | --- | --- |
| Plans | Pay as you go (free to try) and Enterprise | Enterprise |
| Who runs the server | Submilli | Your team, with our help |
| Where rules, sealed credentials and transcripts live | Submilli's AWS account | Your cloud account |
| What your model provider receives | Messages, tool results and supported attachments | The same |
| Price | Pay as you go, free to try with 100 trillion CPU operations. Enterprise has a $5,000/month minimum ([see pricing](https://submilli.ai/pricing/)) | Enterprise, $5,000/month minimum ([see pricing](https://submilli.ai/pricing/)) |

## What you need for BYOC

To run it in your own cloud account, you need four components, plus S3 if you enable uploads.

- A Linux container host (Docker, AWS ECS Fargate, or single-replica Kubernetes) with access to pull `ghcr.io/submilli/submilli-agents` (`linux/amd64` or `linux/arm64`).
- Persistent disk mounted at `/data` for volumes, compiled Packages, Skills, and durable objects, plus either SQLite on `/data` or a PostgreSQL 17 server.
- One random 32-byte node secret stored in AWS Secrets Manager (or another secret store) and passed in as an environment variable or read-only file.
- An OIDC identity provider (such as Google Workspace or Okta) with `{public_url}/v1/auth/callback` added as a redirect URI.
- **If you enable `[uploads]`**, an S3 bucket with the settings listed under [Write `node.toml`](#write-nodetoml).

## Deployment architecture

A single-workspace installation runs one `submilli-agents-server` process, also called a node. That binary serves the REST API (`/v1/*`), inbound OAuth 2.1 server (`/oauth/*`), Workspace MCP (`/mcp`), embedded Submilli Runtime WebAssembly engine, and the bundled web Console SPA (`/usr/share/submilli-agents/console`).

```text
HTTPS load balancer / TLS termination
  |
  v
submilli-agents-server (single replica, non-root UID 10001)
  |-- SQLite or PostgreSQL 17
  |     catalog revisions, sessions, transcripts, approvals
  |-- /data storage_dir (or EFS)
  |     volumes, Memory Git repos, Package cache, durable objects
  |-- 32-byte node secret
  |     XChaCha20-Poly1305 vault + HKDF OAuth and history keys
  |-- Optional S3 + GuardDuty
  |     presigned browser uploads and malware scan tag polling
  |-- stdout / stderr logs
        structured tracing logs to CloudWatch or your collector
```

## What leaves your cloud

Your database, sealed credentials, Volumes, and optional S3 uploads stay in infrastructure you operate. Plan for these network connections.

- The container host pulls the server image from GitHub Container Registry (`ghcr.io`).
- The configured model endpoint receives conversation messages, tool results, inline images, and eligible PDFs. AWS PrivateLink can keep Amazon Bedrock traffic off the public internet. The provider still runs inference.
- Agents can send data to external APIs and MCP servers as your permissions allow.
- If you configure server usage analytics under `[analytics]`, the server writes inventory and usage records to its log or sends them to the configured PostHog host. Without that section, the server does not send these analytics. Confirm how your Enterprise deployment reports fuel usage with Submilli before setting outbound network rules.

## Write `node.toml`

Create a configuration file (`node.toml`) for your workspace. `submilli-agents-server` rejects unknown keys at startup (`deny_unknown_fields`), so keep only supported sections.

```toml
listen = "0.0.0.0:8080"
public_url = "https://agents.pied-piper.example"
storage_dir = "/data"
console_dir = "/usr/share/submilli-agents/console"
operator = "/etc/submilli/operator"

# 32-byte base64 key read from environment or a mounted file.
secret = { env = "SUBMILLI_SECRET" }

# Optional GitHub token for private Package repositories and higher API limits.
# Leave commented out unless you also pass GITHUB_TOKEN in the container environment.
# github_token = { env = "GITHUB_TOKEN" }

# Default wait timeout for approvals and human questions (seconds).
approval_timeout = 86400
max_suspended_runs = 256

[database]
mode = "postgres"

[database.connection]
host = "pied-piper-pg.internal"
port = 5432
database = "submilli_pied_piper"
username = "submilli_app"
password = { env = "POSTGRES_PASSWORD" }
ssl_mode = "verify-full"
ssl_root_cert = "/etc/submilli/rds-ca.pem"

[[oidc]]
name = "google"
issuer = "https://accounts.google.com"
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

- For SQLite, set `mode = "sqlite"` and `path = "/data/submilli.db"` under `[database]`. Omitting `[database]` writes to `$SUBMILLI_HOME/agents/db/submilli.db` (`/var/data` inside the container image), which is lost on container replacement unless mounted. To migrate an existing SQLite installation into an empty PostgreSQL 17 database, start once with `mode = "migrate_to_postgres"`, `source = "/data/submilli.db"`, and the target PostgreSQL fields under `[database.destination]`, let the transactional copy finish, then switch to `mode = "postgres"` with `[database.connection]`.
- Vault encryption (`SingleKeyVault`, `XChaCha20-Poly1305`) uses `secret`. That same 32-byte value derives the Ed25519 signing key for inbound OAuth 2.1 (`HKDF-SHA256`) and the durable execution history key, so keep it unchanged across restarts.
- Browser uploads go straight to S3 through single-use presigned `PUT` URLs (`If-None-Match: *`). The bucket needs these settings, which match `deploy/aws/uploads.tf`.
  - Default `SSE-S3` (`AES256`) encryption. KMS-encrypted buckets are not supported.
  - A CORS rule that allows `PUT` from your public origin, such as `https://agents.pied-piper.example`, with `AllowedHeaders` set to `Content-Type` and `If-None-Match`.
  - An IAM role or policy that grants `s3:GetObject`, `s3:PutObject`, `s3:DeleteObject` and `s3:GetObjectTagging` on `<bucket>/<prefix>*`, plus `s3:ListBucket` restricted by `s3:prefix`.
  - With `malware_scan = true`, an AWS GuardDuty Malware Protection plan for S3 with object tagging enabled before objects arrive. The server polls the `GuardDutyMalwareScanStatus` tag and accepts an upload only when GuardDuty writes `NO_THREATS_FOUND`.
- Agent sandboxes block loopback, link-local, RFC 1918, and plain HTTP traffic by default (`private_network = false`, `insecure_http = false`).

## Prepare bootstrap operator configuration and run as a single replica

Generate a 32-byte base64 node secret once and store it in your secret manager:

```sh
openssl rand -base64 32
```

Because `submilli-agents-server` reads and applies operator YAML documents during startup, create `/srv/pied-piper/data` (writable by UID/GID `10001:10001`) and write your initial administrator YAML under `/srv/pied-piper/operator` **before** starting the container:

```yaml title="/srv/pied-piper/operator/admins.yaml"
apiVersion: agents.submilli.ai/v1
kind: User
metadata:
  name: richard
spec:
  email: richard@pied-piper.example
  display_name: Richard Hendricks
---
apiVersion: agents.submilli.ai/v1
kind: ClusterRoleBinding
metadata:
  name: richard-workspace-admin
spec:
  user: richard
  role: admin
```

You can also place global `ModelProvider`, `Model`, `OAuthProvider`, `Package`, and `Space` grant documents in `/srv/pied-piper/operator` (referenced by `operator = "/etc/submilli/operator"` in `node.toml`).

Now run `ghcr.io/submilli/submilli-agents` as a single replica (`desired_count = 1` on ECS with `maximum_percent = 100` and `minimum_healthy_percent = 0`, or `strategy.type: Recreate` on Kubernetes). The container runs as non-root UID/GID `10001:10001`, reads `/etc/submilli/node.toml` as its default `SUBMILLI_CONFIG`, and listens on the address set by `listen` (`0.0.0.0:8080`):

```sh
docker run -d \
  --name submilli-pied-piper \
  --restart unless-stopped \
  -p 8080:8080 \
  -e RUST_LOG=info \
  -e SUBMILLI_SECRET="$SUBMILLI_SECRET" \
  -e POSTGRES_PASSWORD="$POSTGRES_PASSWORD" \
  -e OIDC_CLIENT_SECRET="$OIDC_CLIENT_SECRET" \
  -v /srv/pied-piper/data:/data \
  -v /srv/pied-piper/node.toml:/etc/submilli/node.toml:ro \
  -v /srv/pied-piper/rds-ca.pem:/etc/submilli/rds-ca.pem:ro \
  -v /srv/pied-piper/operator:/etc/submilli/operator:ro \
  ghcr.io/submilli/submilli-agents:v0.1.54
```

**Private GitHub Package repositories:** If your workspace installs private Packages or needs higher GitHub API limits, uncomment `github_token = { env = "GITHUB_TOKEN" }` in `node.toml` and pass `-e GITHUB_TOKEN="$GITHUB_TOKEN"` to `docker run`. Whenever `github_token` is configured in `node.toml`, the server reads and validates the token during startup and refuses to boot if the variable is missing or empty.

**Revoking operator-declared users or groups:** Operator-declared resources cannot be altered by users in the Console or API. On restart, the server removes undeclared operator-managed resources, **except** that it retains any `User` still referenced by surviving role bindings or explicit `Group` memberships (and retains any `Group` still referenced by surviving role bindings), logging a `kept User ...` or `kept Group ...` warning. To revoke an operator-declared administrator safely:

1. Remove every dependent `ClusterRoleBinding`, `SpaceRoleBinding`, and explicit `Group` membership that names the user (both operator-declared YAML files and any Console-created bindings), together with the user's operator YAML document.
2. Restart the container so startup reconciliation runs.
3. Check startup logs for any `kept User` or `kept Group` retention warnings and clear any remaining references if one appears.
4. Verify effective access by confirming the revoked account no longer appears with admin bindings and receives `403` on protected endpoints.

## Logs, backups, and single-node limits

Catalog revisions, session transcripts, approval decisions, trigger ticks, and webhook deliveries are stored in your PostgreSQL or SQLite database. The server prints structured `tracing` logs (including approval commits and Workspace MCP tool calls) to stdout and stderr at the level set in `RUST_LOG`, which you can ship to CloudWatch Logs or another log collector. `submilli-agents-server` does not ship standalone [Submilli Runtime](/docs/runtime/reference/audit-trail/)'s `[logging]` block or `submilli.audit/1` logfmt file sink.

`submilli-agents-server` requires **one active replica per database and storage directory** with coordinated storage ownership. Even when configured with PostgreSQL, the server acquires local OS filesystem locks (`<database_path>.lock` plus `.submilli-storage.lock` files under `storage_dir`, waiting up to `lock_wait_seconds`, default `300`). Local filesystem locks do not fence two independent hosts pointing at the same remote PostgreSQL database, so your orchestrator must guarantee that only one replica runs at a time (`desired_count = 1` with `maximum_percent = 100` and `minimum_healthy_percent = 0` on ECS, or `Recreate` on Kubernetes). Rolling blue/green deploys are not supported: stop the old container briefly, start the new one, and open durable sessions replay from SQL and `/data/durable-objects/`. Back up PostgreSQL and `/data` together so catalog state, transcripts, Memory Git repos, and volumes stay in sync.

## What ships for BYOC and what is open

| Area | Shipped | Open or planned |
| --- | --- | --- |
| Container and AWS reference stack | Multi-arch `ghcr.io/submilli/submilli-agents` image with bundled Console SPA, plus multi-tenant AWS ECS Fargate + Cloud Map + nginx gateway + RDS Postgres 17 + EFS + S3/GuardDuty Terraform reference in `deploy/aws/` | Turnkey single-customer BYOC Terraform module, Helm chart, and Kubernetes manifests |
| Database and storage | SQLite (WAL) and PostgreSQL 17 (`REPEATABLE READ`, `ssl_mode = "verify-full"`, `migrate_to_postgres`), encrypted EFS Access Points | PostgreSQL IAM auth token refresh, PostgreSQL advisory-lock fencing, Multi-AZ RDS, and coordinated RDS + EFS DR automation |
| Networking | HTTPS ALB termination, default SSRF/private-network blocking for agent code | Private-subnet NAT egress topology in `deploy/aws/` and corporate outbound HTTP proxy support (MCP and OAuth clients set `.no_proxy()`) |
| Vault and uploads | `XChaCha20-Poly1305` vault keyed from a single 32-byte node secret, S3 uploads with `SSE-S3` (`AES256`) and GuardDuty Malware Protection | AWS KMS vault integration, multi-key rotation, and KMS-encrypted upload bucket support |
| Availability and audit | Single-node durable crash recovery, SQL operational history, `tracing` stdout/stderr logs, optional privacy-preserving `[analytics]` counts | Multi-node clustering, cross-host takeover, OIDC group-to-role claims, and a dedicated SIEM audit-log sink |

## Verify the deployment

After the container starts behind your HTTPS load balancer, check health, OIDC login, and MCP metadata:

1. Request the unauthenticated health and readiness endpoints:

```sh
curl -fsS https://agents.pied-piper.example/healthz
curl -fsS https://agents.pied-piper.example/readyz
```

Both should return HTTP `200` and `ok`. Separate startup failures from readiness failures when troubleshooting:

- **Startup failures** (container exits or never opens port `8080`): check container stdout for invalid `node.toml` keys, missing environment secrets (such as `GITHUB_TOKEN` when `github_token` is enabled), local storage lock timeouts, or initial PostgreSQL connection and TLS CA errors.
- **`/readyz` returning `503 not ready`** on a running server: `/readyz` runs a live database connectivity check with a 2-second timeout, so inspect PostgreSQL reachability, credentials, TLS settings, or database load.

2. Open `https://agents.pied-piper.example/` in your browser, sign in as a **Workspace admin**, and check that **Workspace settings** loads.
3. If `[mcp] enabled = true`, check that protected-resource discovery returns JSON:

```sh
curl -fsS https://agents.pied-piper.example/.well-known/oauth-protected-resource/mcp
```

4. If `[uploads]` is enabled, attach a benign test file in a Console chat session and verify that the browser `PUT` completes without a CORS error, GuardDuty tags the object `NO_THREATS_FOUND` (when `malware_scan = true`), and the file appears under `/attachments` inside the session.

Once those checks pass, review [Security architecture](/docs/agents/security/) for recovery limits or connect your coding agent over [Workspace MCP](/docs/agents/workspace-mcp/). [Talk to us](https://submilli.ai/contact/) about Enterprise BYOC.
