//! Native async gix transport over the embedder's policy-controlled HTTP client.
use super::{Job, operations, storage::Snapshot};
use crate::stdlib::http::transport::{HttpError, HttpRequest};
use base64::Engine;
use gix::protocol::futures_io::{AsyncBufRead, AsyncRead, AsyncWrite};
use gix::protocol::transport::client::async_io::http;
use serde_json::json;
use std::future::Future;
use std::io::{self, BufRead, Read, Seek, Write};
use std::pin::Pin;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::task::{Context, Poll};
use wasmtime::{Result, bail};

pub fn validate_url(value: &str) -> Result<()> {
    canonical_url(value).map(|_| ())
}

pub fn canonical_url(value: &str) -> Result<String> {
    let url = url::Url::parse(value)?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || value.contains(['"', '\\'])
        || value.chars().any(char::is_control)
    {
        bail!(
            "git: remote must be an HTTPS repository URL without credentials, query, or fragment"
        );
    }
    Ok(url.to_string())
}

pub struct FetchResult {
    pub branches: Vec<String>,
    pub default_branch: Option<String>,
}

#[allow(clippy::result_large_err)] // Gix fixes the credentials callback error type.
pub async fn fetch(
    snapshot: Snapshot,
    job: &Job,
    remote_name: &str,
    branch: &str,
    depth: super::FetchDepth,
) -> Result<(Snapshot, FetchResult)> {
    fetch_inner(snapshot, job, remote_name, branch, depth)
        .await
        .map_err(classify_fetch_failure)
}

/// A fetch failure as the program sees it: a broken HTTP setup or executor
/// failure is fatal to the host, a limit of Git's own keeps its type, safe
/// client diagnostics surface directly, and anything else is as it is.
fn classify_fetch_failure(error: wasmtime::Error) -> wasmtime::Error {
    known_fetch_failure(&error).unwrap_or(error)
}

#[allow(clippy::result_large_err)]
async fn fetch_inner(
    snapshot: Snapshot,
    job: &Job,
    remote_name: &str,
    branch: &str,
    depth: super::FetchDepth,
) -> Result<(Snapshot, FetchResult)> {
    let remote_owned = remote_name.to_owned();
    let (snapshot, url) = job
        .run_blocking(move || {
            let remotes = snapshot.remotes()?;
            let url = remotes
                .get(&remote_owned)
                .ok_or_else(|| wasmtime::Error::msg("git.fetch: remote not found"))?
                .clone();
            validate_url(&url)?;
            Ok((snapshot, url))
        })
        .await?;
    job.check(
        job.remote_capability(),
        json!({"path":job.path,"remote":url,"remoteName":remote_name,"branch":branch}),
    )?;

    let job_setup = job.clone();
    let url_setup = url.clone();
    let (snapshot, mut graph, transport, sync_repo) = job
        .run_blocking(move || {
            let graph = super::history::validate_fetch_graph(&snapshot)?;
            let transport = http_transport(
                &snapshot,
                &job_setup,
                &url_setup,
                ClientService::UploadPack {
                    objects: Arc::new(snapshot.thread_safe_objects()?),
                },
            )?;
            let sync_repo = snapshot.sync_repo();
            Ok((snapshot, graph, transport, sync_repo))
        })
        .await?;

    let remote = sync_repo
        .remote_at_without_url_rewrite(url.as_str())?
        .with_fetch_tags(gix::remote::fetch::Tags::None);
    let connection = remote
        .to_connection_with_transport(transport)
        .with_credentials(|_| Ok(None));
    let options = fetch_options(remote_name, branch)?;
    let already_shallow = graph.is_shallow();
    let shallow = match depth {
        super::FetchDepth::Default => {
            if graph.has_refs() {
                gix::remote::fetch::Shallow::NoChange
            } else {
                gix::remote::fetch::Shallow::DepthAtRemote(super::DEFAULT_SHALLOW_DEPTH)
            }
        }
        super::FetchDepth::Shallow(commits) => gix::remote::fetch::Shallow::DepthAtRemote(commits),
        super::FetchDepth::Full => {
            if already_shallow {
                gix::remote::fetch::Shallow::undo()
            } else {
                gix::remote::fetch::Shallow::NoChange
            }
        }
    };
    let prepared = connection
        .prepare_fetch(gix::progress::Discard, options)
        .await?
        .with_shallow(shallow);
    // Advertised IDs may already exist locally without any local ref. Gix adds
    // those dangling commits to its negotiation graph as well.
    let advertised_ids: Vec<gix::ObjectId> = prepared
        .ref_map()
        .mappings
        .iter()
        .filter_map(|mapping| mapping.remote.as_id().map(ToOwned::to_owned))
        .collect();
    let default_branch = remote_default_branch(&prepared.ref_map().remote_refs);
    let destinations: Vec<String> = prepared
        .ref_map()
        .mappings
        .iter()
        .filter_map(|mapping| mapping.local.as_ref().map(ToString::to_string))
        .collect();
    let prefix = format!("refs/remotes/{remote_name}/");
    let branches: Vec<String> = prepared
        .ref_map()
        .mappings
        .iter()
        .filter_map(|map| {
            let local = map.local.as_ref()?;
            let name = local.to_string();
            name.strip_prefix(&prefix).map(str::to_owned)
        })
        .collect();

    let snapshot = job
        .run_blocking(move || {
            for id in advertised_ids {
                graph.include(&snapshot, id)?;
            }
            graph.validate_pending(&snapshot)?;
            snapshot.validate_reference_updates(&destinations)?;
            Ok(snapshot)
        })
        .await?;

    for branch in &branches {
        job.check(
            job.remote_capability(),
            json!({"path":job.path,"remote":url,"remoteName":remote_name,"branch":branch}),
        )?;
    }
    snapshot.invalidate_reference_cache()?;

    let outcome = prepared
        .receive(gix::progress::Discard, &job.cancelled)
        .await
        .map_err(|error| redact_fetch_failure(error.into(), already_shallow))?;

    let pack_info = match &outcome.status {
        gix::remote::fetch::Status::Change {
            write_pack_bundle, ..
        } => write_pack_bundle
            .data_path
            .as_deref()
            .and_then(std::path::Path::file_stem)
            .and_then(std::ffi::OsStr::to_str)
            .map(|stem| {
                (
                    stem.to_owned(),
                    u64::from(write_pack_bundle.index.num_objects),
                )
            }),
        _ => None,
    };
    let snapshot = if let Some((stem, objects)) = pack_info {
        job.run_blocking(move || {
            // gix hashed every object it indexed: the pack needs no check.
            let packs = snapshot.staged_packs()?;
            super::pack_index_check::trust(&packs, &stem)?;
            // The pack and its index written; inflating and hashing its objects
            // was counted when the response was checked.
            let pack_bytes = packs.metadata(format!("{stem}.pack"))?.len();
            snapshot.meter.syscalls(8);
            snapshot.meter.io(pack_bytes);
            snapshot.meter.elements(objects);
            Ok(snapshot)
        })
        .await?
    } else {
        snapshot
    };

    Ok((
        snapshot,
        FetchResult {
            branches,
            default_branch,
        },
    ))
}

fn redact_fetch_failure(error: wasmtime::Error, already_shallow: bool) -> wasmtime::Error {
    if let Some(known) = known_fetch_failure(&error) {
        return known;
    }
    // `submilli-gix-protocol` raises this as a validation message rather than a typed error enum.
    if find_cause(&error, |cause| {
        cause
            .to_string()
            .contains("Server lack feature \"shallow\"")
            .then_some(())
    })
    .is_some()
    {
        let message = if already_shallow {
            "git.fetch: remote does not support shallow repositories; cannot fetch into or unshallow an existing shallow clone"
        } else {
            "git.fetch: remote does not support shallow fetch; retry with { shallow: false }"
        };
        return wasmtime::Error::msg(message);
    }
    wasmtime::Error::msg("git: fetch failed while receiving repository data")
}

fn known_fetch_failure(error: &wasmtime::Error) -> Option<wasmtime::Error> {
    if let Some(mapped) = blocking_executor_failure(error) {
        return Some(mapped);
    }
    if let Some(message) = http_setup_failure(error) {
        return Some(crate::runtime::host::fatal_host_error(message));
    }
    // A limit of Git's own says what to raise; nothing in it came from the remote.
    if let Some(limit) = own_limit(error) {
        return Some(limit);
    }
    // Safe host-generated diagnostics (cancellation, auth/redirect refusal)
    // contain no remote body text or secrets and must not be masked by redaction.
    client_message(error).map(|message| wasmtime::Error::msg(message.to_owned()))
}

fn blocking_executor_failure(error: &wasmtime::Error) -> Option<wasmtime::Error> {
    find_cause(error, |cause| {
        let exec = cause.downcast_ref::<gix::BlockingExecutorError>()?;
        let message = exec.message();
        if message == super::executor::CANCELLED_MSG {
            Some(wasmtime::Error::msg(super::executor::CANCELLED_MSG))
        } else {
            Some(crate::runtime::host::fatal_host_error(message.to_owned()))
        }
    })
}

/// The limit of Git's own that `error` comes from, if it does, as the program
/// should see it: a size limit as a `QuotaExceededError`, the others plainly.
fn own_limit(error: &wasmtime::Error) -> Option<wasmtime::Error> {
    find_cause(error, |cause| {
        if cause.is::<crate::runtime::host::QuotaExceededError>() {
            return Some(crate::runtime::host::quota_exceeded_error(
                cause.to_string(),
            ));
        }
        (cause.is::<super::storage::MemoryLimit>() || cause.is::<TransferLimit>())
            .then(|| wasmtime::Error::msg(cause.to_string()))
    })
}

fn http_setup_failure(error: &wasmtime::Error) -> Option<&str> {
    find_cause(error, |cause| match cause.downcast_ref::<HttpError>() {
        Some(HttpError::Internal(message)) => Some(message.as_str()),
        _ => None,
    })
}

/// Inspect `error` for a matching cause, walking `gix::Error` trees, `source`
/// chains, and `io::Error` payloads (which `io::Error::source` skips).
fn find_cause<'a, T>(
    error: &'a wasmtime::Error,
    mut inspect: impl FnMut(&'a (dyn std::error::Error + 'static)) -> Option<T>,
) -> Option<T> {
    const MAX_STEPS: usize = 64;
    let mut pending: Vec<&'a (dyn std::error::Error + 'static)> = Vec::new();
    if let Some(gix_error) = error.downcast_ref::<gix::Error>() {
        pending.push(gix_error);
    }
    if let Some(io_error) = error.downcast_ref::<io::Error>() {
        pending.push(io_error);
    }
    pending.push(error.root_cause());
    for _ in 0..MAX_STEPS {
        let Some(cause) = pending.pop() else {
            break;
        };
        if let Some(found) = inspect(cause) {
            return Some(found);
        }
        if let Some(gix_error) = cause.downcast_ref::<gix::Error>() {
            pending.extend(gix_error.iter_errors().take(MAX_STEPS));
            continue;
        }
        if let Some(io_error) = cause.downcast_ref::<io::Error>() {
            if let Some(inner) = io_error.get_ref() {
                pending.push(inner);
            }
        } else if let Some(next) = cause.source() {
            pending.push(next);
        }
    }
    None
}

fn http_error(error: HttpError) -> io::Error {
    match error {
        HttpError::Internal(_) => io::Error::other(error),
        _ => io_error(error),
    }
}

fn fetch_options(remote_name: &str, branch: &str) -> Result<gix::remote::ref_map::Options> {
    let mapping = if branch.is_empty() {
        format!("+refs/heads/*:refs/remotes/{remote_name}/*")
    } else {
        super::storage::validate_branch(branch)?;
        format!("+refs/heads/{branch}:refs/remotes/{remote_name}/{branch}")
    };
    let mut options = gix::remote::ref_map::Options {
        extra_refspecs: vec![
            gix::refspec::parse(
                mapping.as_bytes().into(),
                gix::refspec::parse::Operation::Fetch,
            )?
            .to_owned(),
        ],
        ..Default::default()
    };
    if branch.is_empty() {
        options.extra_refspecs.push(
            gix::refspec::parse("HEAD".into(), gix::refspec::parse::Operation::Fetch)?.to_owned(),
        );
    }
    Ok(options)
}

fn remote_default_branch(remote_refs: &[gix::protocol::handshake::Ref]) -> Option<String> {
    remote_refs.iter().find_map(|reference| match reference {
        gix::protocol::handshake::Ref::Symbolic {
            full_ref_name,
            target,
            ..
        } if full_ref_name.as_slice() == b"HEAD" => std::str::from_utf8(target)
            .ok()?
            .strip_prefix("refs/heads/")
            .map(str::to_owned),
        _ => None,
    })
}

pub async fn pull(
    snapshot: Snapshot,
    job: &Job,
    remote: &str,
    requested_branch: &str,
    depth: super::FetchDepth,
) -> Result<(Snapshot, serde_json::Value)> {
    let (snapshot, current, old) = job
        .run_blocking(move || {
            let current = operations::current_branch(&snapshot)?
                .ok_or_else(|| wasmtime::Error::msg("git.pull: detached HEAD"))?;
            let old = super::history::resolve_commit(&snapshot, "HEAD")?.id;
            Ok((snapshot, current, old))
        })
        .await?;
    let branch = if requested_branch.is_empty() {
        current.clone()
    } else {
        requested_branch.to_owned()
    };
    let (snapshot, _) = fetch(snapshot, job, remote, &branch, depth).await?;
    let remote_ref = format!("refs/remotes/{remote}/{branch}");
    job.run_blocking(move || {
        let next = super::history::resolve_commit(&snapshot, &remote_ref)?.id;
        if old != next && !super::history::is_ancestor(&snapshot, old, next)? {
            if !snapshot.shallow_commits()?.is_empty() {
                bail!(
                    "git.pull: cannot fast-forward across a shallow boundary or diverged branches; retry with a larger options.depth or {{ shallow: false }}"
                );
            }
            bail!("git.pull: branches diverged; only fast-forward is supported");
        }
        let tree = snapshot.repo.find_commit(next)?.tree_id()?.detach();
        let files = operations::tree_entries(&snapshot, tree)?;
        operations::replace_worktree(&snapshot, &files)?;
        snapshot.invalidate_reference_cache()?;
        snapshot.repo.reference(
            format!("refs/heads/{current}"),
            next,
            gix::refs::transaction::PreviousValue::MustExistAndMatch(old.into()),
            "pull: fast-forward",
        )?;
        Ok((
            snapshot,
            json!({"previous":old.to_string(),"current":next.to_string()}),
        ))
    })
    .await
}

/// Headroom reserved inside `snapshot.max_bytes` for the pkt-line ref-update
/// command header and flush so gix hits `ResourceExhaustion` (`MemoryLimit`)
/// cleanly before `RequestWriter` trips `job.max_bytes`.
const PUSH_COMMAND_HEADER_HEADROOM: u64 = 65_536;

pub async fn push(
    snapshot: Snapshot,
    job: &Job,
    remote_name: &str,
    requested_branch: &str,
) -> Result<(Snapshot, serde_json::Value)> {
    push_inner(snapshot, job, remote_name, requested_branch)
        .await
        .map_err(classify_push_failure)
}

#[allow(clippy::result_large_err)] // Gix fixes the credentials callback error type.
async fn push_inner(
    snapshot: Snapshot,
    job: &Job,
    remote_name: &str,
    requested_branch: &str,
) -> Result<(Snapshot, serde_json::Value)> {
    let remote_owned = remote_name.to_owned();
    let requested_owned = requested_branch.to_owned();
    let (snapshot, branch, url, canonical) = job
        .run_blocking(move || {
            let branch = if requested_owned.is_empty() {
                operations::current_branch(&snapshot)?
                    .ok_or_else(|| wasmtime::Error::msg("git.push: detached HEAD"))?
            } else {
                requested_owned
            };
            super::storage::validate_branch(&branch)?;
            let remotes = snapshot.remotes()?;
            let url = remotes
                .get(&remote_owned)
                .ok_or_else(|| wasmtime::Error::msg("git.push: remote not found"))?
                .clone();
            let canonical = canonical_url(&url)?;
            Ok((snapshot, branch, url, canonical))
        })
        .await?;

    job.check(
        "git.push",
        json!({"path": job.path, "remote": canonical, "remoteName": remote_name, "branch": branch}),
    )?;

    let local_ref_name = format!("refs/heads/{branch}");
    let tracking_ref = format!("refs/remotes/{remote_name}/{branch}");
    let local_ref_setup = local_ref_name.clone();
    let tracking_ref_setup = tracking_ref.clone();
    let branch_setup = branch.clone();
    let url_setup = url.clone();
    let job_setup = job.clone();

    let (snapshot, transfer, max_bytes, transport, sync_repo) = job
        .run_blocking(move || {
            snapshot.validate_reference_spelling(&local_ref_setup)?;
            let local_oid = {
                let Some(local_ref) = snapshot.repo.try_find_reference(&local_ref_setup)? else {
                    bail!("git.push: local branch '{branch_setup}' does not exist");
                };
                let Some(local_oid) = local_ref.try_id() else {
                    bail!(
                        "git: symbolic local branch aliases are unsupported; select a direct branch with native Git"
                    );
                };
                if snapshot.repo.find_header(local_oid)?.kind() != gix::objs::Kind::Commit {
                    bail!("git.push: local branch '{branch_setup}' does not point to a commit");
                }
                local_oid.detach()
            };
            super::object::commit(&snapshot, local_oid, snapshot.max_bytes)?;

            snapshot.validate_reference_updates(std::slice::from_ref(&tracking_ref_setup))?;
            check_tracking_ref_conflicts(&snapshot, &tracking_ref_setup)?;

            let transfer = snapshot.transfer();
            let max_bytes = snapshot.max_bytes;
            let transport =
                http_transport(&snapshot, &job_setup, &url_setup, ClientService::ReceivePack)?;
            let sync_repo = snapshot.sync_repo();
            Ok((snapshot, transfer, max_bytes, transport, sync_repo))
        })
        .await?;

    let remote = sync_repo.remote_at_without_url_rewrite(url.as_str())?;
    let connection = remote
        .to_connection_with_transport(transport)
        .with_credentials(|_| Ok(None));

    // Explicit non-forced refspec (`+` is never emitted).
    let refspec = gix::refspec::parse(
        format!("{local_ref_name}:{local_ref_name}")
            .as_bytes()
            .into(),
        gix::refspec::parse::Operation::Push,
    )?
    .to_owned();
    let max_pack_bytes = max_bytes
        .saturating_sub(PUSH_COMMAND_HEADER_HEADROOM)
        .max(1);
    let options = gix::remote::push::Options {
        extra_refspecs: vec![refspec],
        handshake_parameters: Vec::new(),
        limits: gix::remote::push::Limits {
            max_objects: Some(transfer.pack.max_records),
            max_object_bytes: Some(max_bytes),
            max_pack_bytes: Some(max_pack_bytes),
        },
    };
    let prepared = connection
        .prepare_push(gix::progress::Discard, options, &job.cancelled)
        .await
        .inspect_err(|error| {
            if matches!(
                error.dominant_class(),
                Some(gix::error::Class::ResourceExhaustion(_))
            ) {
                job.meter.elements(transfer.pack.max_records as u64);
                job.meter.parse(max_pack_bytes);
            }
        })?;
    if let Some(refs) = prepared.handshake().refs.as_deref() {
        job.meter.elements(refs.len() as u64);
    }
    if let Some(rejected) = prepared
        .updates()
        .iter()
        .find(|update| update.plan == gix::remote::push::UpdatePlan::RejectedNonFastForward)
    {
        let old = rejected.old;
        let new = rejected.new;
        // Meter the commit walk when the remote tip exists locally so repeated
        // catch-loops over diverged branches cannot burn unmetered CPU.
        job.run_blocking(move || {
            if snapshot.repo.has_object(old) {
                let _ = super::history::is_ancestor(&snapshot, old, new)?;
            }
            Ok(())
        })
        .await?;
        bail!(
            "git.push: remote branch '{branch}' has diverged; non-fast-forward push is not supported"
        );
    }
    if let Some(actionable) = prepared
        .updates()
        .iter()
        .find(|update| update.plan != gix::remote::push::UpdatePlan::UpToDate)
        && !gix::protocol::push::Capabilities::negotiate(&prepared.handshake().capabilities)
            .report_status
    {
        let old = actionable.old;
        let new = actionable.new;
        if !old.is_null() {
            job.run_blocking(move || {
                if snapshot.repo.has_object(old) {
                    let _ = super::history::is_ancestor(&snapshot, old, new)?;
                }
                Ok(())
            })
            .await?;
        }
        bail!("git.push: remote does not support report-status");
    }

    let meter = Arc::clone(&job.meter);
    let cancelled = Arc::clone(&job.cancelled);
    let algorithm_fuel = Arc::clone(&job.algorithm_fuel);
    let outcome = prepared
        .with_before_send(move |summary| {
            meter.elements(summary.num_objects as u64);
            meter.parse(summary.inflated_bytes);
            meter.hash(summary.pack_bytes);
            meter.io(summary.pack_bytes);
            if meter.is_exhausted() {
                return Err(gix::Error::from(gix::error::cancelled(
                    "git: out of fuel before push",
                )));
            }
            if cancelled.load(Ordering::Acquire) {
                return Err(gix::Error::from(gix::error::cancelled(
                    "git: operation cancelled",
                )));
            }
            algorithm_fuel.before_effect();
            Ok(())
        })
        .send(gix::progress::Discard, &job.cancelled)
        .await
        .map_err(|error| {
            if matches!(
                error.dominant_class(),
                Some(gix::error::Class::ResourceExhaustion(_))
            ) {
                job.meter.parse(max_pack_bytes);
            }
            redact_push_failure(error.into())
        })?;

    let update = outcome
        .updates
        .first()
        .ok_or_else(|| wasmtime::Error::msg("git.push: missing planned reference update"))?;
    let previous = (!update.old.is_null()).then(|| update.old.to_string());
    let current = update.new.to_string();
    let new_oid = update.new;

    let up_to_date = match &outcome.status {
        gix::remote::push::Status::UpToDate => true,
        gix::remote::push::Status::Sent { response, .. } => {
            verify_push_response(&outcome.handshake, response, &local_ref_name, &branch)?;
            false
        }
    };

    let snapshot = job
        .run_blocking(move || {
            snapshot.invalidate_reference_cache()?;
            snapshot.repo.reference(
                tracking_ref,
                new_oid,
                gix::refs::transaction::PreviousValue::Any,
                "push: update remote-tracking branch",
            )?;
            Ok(snapshot)
        })
        .await?;

    Ok((
        snapshot,
        operations::without_absent(json!({
            "branch": branch,
            "previous": previous,
            "current": current,
            "upToDate": up_to_date,
        })),
    ))
}

/// Rejects directory/file conflicts for `tracking_ref` against existing loose
/// and packed remote-tracking references before any network request is sent.
fn check_tracking_ref_conflicts(snapshot: &Snapshot, tracking_ref: &str) -> Result<()> {
    snapshot.meter_packed_references()?;
    // Check every strict ancestor of `tracking_ref` below `refs/` (including
    // `refs/remotes`, `refs/remotes/<remote>`, and any slash segments).
    let mut search_from = "refs/".len();
    while let Some(offset) = tracking_ref
        .get(search_from..)
        .and_then(|rest| rest.find('/'))
    {
        let slash = search_from + offset;
        let ancestor = &tracking_ref[..slash];
        snapshot.meter.syscalls(1);
        if snapshot.repo.try_find_reference(ancestor)?.is_some() {
            bail!(
                "git.push: cannot update remote-tracking branch '{tracking_ref}' because '{ancestor}' already exists"
            );
        }
        search_from = slash + 1;
    }
    // Check for descendant refs under `tracking_ref/` (loose or packed).
    let child_prefix = format!("{tracking_ref}/");
    snapshot.meter.syscalls(1);
    if snapshot
        .repo
        .references()?
        .prefixed(child_prefix.as_bytes())?
        .next()
        .is_some()
    {
        bail!(
            "git.push: cannot update remote-tracking branch '{tracking_ref}' because refs exist under '{child_prefix}'"
        );
    }
    // Also reject an existing loose directory at `.git/{tracking_ref}` (e.g. empty directory).
    snapshot.meter.syscalls(1);
    match snapshot
        .dir
        .symlink_metadata(format!(".git/{tracking_ref}"))
    {
        Ok(meta) if meta.is_dir() => {
            bail!(
                "git.push: cannot update remote-tracking branch '{tracking_ref}' because a directory exists at that path"
            );
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

fn verify_push_response(
    handshake: &gix::protocol::Handshake,
    response: &gix::protocol::push::Response,
    remote_ref_name: &str,
    branch: &str,
) -> Result<()> {
    if response.sideband_error.is_some() {
        bail!("git.push: remote rejected push");
    }
    if !response.unpack_ok {
        bail!("git.push: remote failed to unpack pushed objects");
    }
    let negotiated = gix::protocol::push::Capabilities::negotiate(&handshake.capabilities);
    if !negotiated.report_status {
        bail!("git.push: remote does not support report-status");
    }
    if let Some(gix::protocol::push::RefStatus::Rejected { reason, .. }) =
        response.ref_statuses.iter().find(|status| !status.is_ok())
    {
        let reason_lower = String::from_utf8_lossy(reason).to_ascii_lowercase();
        if reason_lower.contains("non-fast-forward") || reason_lower.contains("fetch first") {
            bail!("git.push: remote rejected non-fast-forward update to branch '{branch}'");
        }
        bail!("git.push: remote rejected update to branch '{branch}'");
    }
    let accepted = response
        .ref_statuses
        .iter()
        .any(|status| status.is_ok() && status.ref_name() == remote_ref_name.as_bytes());
    if !accepted {
        bail!("git.push: remote did not report status for branch '{branch}'");
    }
    Ok(())
}

fn classify_push_failure(error: wasmtime::Error) -> wasmtime::Error {
    known_push_failure(&error).unwrap_or(error)
}

fn redact_push_failure(error: wasmtime::Error) -> wasmtime::Error {
    known_push_failure(&error).unwrap_or_else(|| {
        wasmtime::Error::msg("git.push: push failed while sending repository data")
    })
}

fn known_push_failure(error: &wasmtime::Error) -> Option<wasmtime::Error> {
    if let Some(mapped) = blocking_executor_failure(error) {
        return Some(mapped);
    }
    if let Some(message) = http_setup_failure(error) {
        return Some(crate::runtime::host::fatal_host_error(message));
    }
    if let Some(limit) = own_limit(error) {
        return Some(limit);
    }
    if let Some(mapped) = gix_push_limit_or_cancel(error) {
        return Some(mapped);
    }
    client_message(error).map(|message| wasmtime::Error::msg(message.to_owned()))
}

fn gix_push_limit_or_cancel(error: &wasmtime::Error) -> Option<wasmtime::Error> {
    find_cause(error, |cause| {
        let gix_error = cause.downcast_ref::<gix::Error>()?;
        match gix_error.dominant_class() {
            Some(gix::error::Class::ResourceExhaustion(_)) => {
                Some(super::storage::memory_limit("push pack"))
            }
            Some(gix::error::Class::Cancelled) => {
                Some(wasmtime::Error::msg("git: operation cancelled"))
            }
            _ => None,
        }
    })
}

fn client_message(error: &wasmtime::Error) -> Option<&str> {
    find_cause(error, |cause| {
        cause
            .downcast_ref::<ClientMessage>()
            .map(|msg| msg.0.as_str())
    })
}

fn http_transport(
    snapshot: &Snapshot,
    job: &Job,
    url: &str,
    service: ClientService,
) -> Result<http::Transport<Client>> {
    let http = Client {
        job: job.clone(),
        url: url.to_owned(),
        service,
        authenticated: Arc::new(AtomicBool::new(false)),
        spool_dir: Arc::new(snapshot.spool()?),
        spool_quota: snapshot.staged_quota()?,
        limits: snapshot.transfer(),
    };
    Ok(http::Transport::new_http(
        http,
        gix::url::parse(url.as_bytes())?,
        // Keep the validated wire grammar fixed: V1 with sideband framing.
        gix::protocol::transport::Protocol::V1,
        false,
    ))
}

/// A safe diagnostic generated by our own HTTP client (never remote body text or secrets).
#[derive(Debug)]
struct ClientMessage(String);

impl std::fmt::Display for ClientMessage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ClientMessage {}

#[derive(Clone)]
enum ClientService {
    UploadPack {
        /// The objects the repository has, which a fetched delta may name as its base.
        objects: Arc<gix::odb::Store>,
    },
    ReceivePack,
}

impl ClientService {
    fn wire_service(&self) -> gix::protocol::transport::Service {
        match self {
            Self::UploadPack { .. } => gix::protocol::transport::Service::UploadPack,
            Self::ReceivePack => gix::protocol::transport::Service::ReceivePack,
        }
    }
}

#[derive(Clone)]
struct Client {
    job: Job,
    url: String,
    service: ClientService,
    /// Set once a `401` retry succeeds in this operation so a follow-up `POST`
    /// sends credentials on the first attempt instead of transmitting a pack twice.
    authenticated: Arc<AtomicBool>,
    /// Where responses are written as they arrive: a directory in the stage.
    spool_dir: Arc<cap_std::fs::Dir>,
    /// The size limit the spooled responses count against.
    spool_quota: super::stage::StagedQuota,
    /// What every response may hold, and what it may make gix hold in memory.
    limits: Transfer,
}

/// The limits on a fetch's responses.
#[derive(Clone, Copy, Debug)]
pub(super) struct Transfer {
    /// Bytes all responses together may bring, on disk.
    pub max_transfer_bytes: u64,
    pub pack: super::pack_limits::Limits,
}

/// A fetch that brought more than the size limit leaves room for. Like a
/// [`MemoryLimit`](super::storage::MemoryLimit), it reaches the program as it is.
#[derive(Debug)]
struct TransferLimit;

impl std::fmt::Display for TransferLimit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("git: transfer limit exceeded; the fetch needs more room under the size limit")
    }
}

impl std::error::Error for TransferLimit {}

impl TransferLimit {
    fn io() -> io::Error {
        io::Error::new(io::ErrorKind::InvalidData, Self)
    }
}

/// `error` from the transport, unless the spool refused: the transport
/// reports that in its own words. It also enforces `max_response_size` itself,
/// and may refuse a response before the spool sees it.
fn transport_error(
    error: HttpError,
    spool: &SpoolWriter,
    otherwise: impl FnOnce(HttpError) -> io::Error,
) -> io::Error {
    if let Some(refusal) = &spool.refusal {
        return refusal.io();
    }
    if matches!(error, HttpError::TooLarge { .. }) {
        return TransferLimit::io();
    }
    otherwise(error)
}

/// A response whose body was spooled to a file.
#[derive(Debug)]
struct Response {
    headers: Vec<(String, String)>,
    body: cap_std::fs::File,
}

struct RequestAuthGuard<'a>(&'a mut HttpRequest);

impl Drop for RequestAuthGuard<'_> {
    fn drop(&mut self) {
        self.0
            .headers
            .retain(|(name, _)| !name.eq_ignore_ascii_case("authorization"));
    }
}

impl Client {
    async fn response(&self, request: &mut HttpRequest) -> io::Result<Response> {
        self.job.check_cancelled().map_err(client_io_error)?;
        if matches!(self.service, ClientService::UploadPack { .. }) && request.method == "POST" {
            super::pack_limits::normalize_v1_upload_pack_request(&mut request.body)?;
        }
        let mut spool = self.spool_writer().await?;
        // For receive-pack, GET discovery has no external side effect, so keep the fuel
        // ceiling active through pack generation and switch to forgiveness before POST.
        if matches!(self.service, ClientService::UploadPack { .. }) || request.method != "GET" {
            self.job.algorithm_fuel.before_effect();
        }
        let pre_authenticated = self.authenticated.load(Ordering::Relaxed);
        let mut response = if pre_authenticated {
            self.send_authenticated(request, &mut spool).await?
        } else {
            wait_for_provider(
                &self.job.cancelled,
                &self.job.cancel_notify,
                self.job.http.send_without_redirects_to(request, &mut spool),
            )
            .await?
            .map_err(|error| transport_error(error, &spool, http_error))?
        };
        if !same_url(&response.final_url, &request.url) {
            return Err(client_io_error("git: redirects are unsupported"));
        }
        if response.status == 401 && !pre_authenticated {
            spool = self.spool_writer().await?;
            response = self.send_authenticated(request, &mut spool).await?;
            if !same_url(&response.final_url, &request.url) {
                return Err(client_io_error("git: redirects are unsupported"));
            }
            if (200..300).contains(&response.status) {
                self.authenticated.store(true, Ordering::Relaxed);
            }
        }
        if !(200..300).contains(&response.status) {
            return Err(client_io_error(format!(
                "git: HTTPS request failed with status {}",
                response.status
            )));
        }

        // Validate the spooled response on the blocking pool so inflating and
        // hashing large packs never stalls the async executor.
        let mut body = spool.file;
        let service = self.service.clone();
        let method = request.method.clone();
        let expect_sideband = matches!(service, ClientService::ReceivePack)
            && method != "GET"
            && super::pack_limits::receive_pack_requested_sideband(&request.body);
        let limits = self.limits.pack;
        let job = self.job.clone();
        let body = self
            .job
            .run_blocking_io(move || -> io::Result<cap_std::fs::File> {
                // Checked from disk as a stream, then handed to gix from the start.
                body.seek(io::SeekFrom::Start(0))?;
                // Read back twice, by the check and by gix, which hashes a fetched pack whole.
                let spooled = body.metadata()?.len();
                job.meter.io(spooled.saturating_mul(2));
                match (&service, method.as_str()) {
                    (_, "GET") => {
                        super::pack_limits::validate_advertisement(
                            &mut io::BufReader::new(&mut body),
                            limits,
                            &job.cancelled,
                        )?;
                    }
                    (ClientService::ReceivePack, _) => {
                        super::pack_limits::validate_receive_pack_response(
                            &mut io::BufReader::new(&mut body),
                            expect_sideband,
                            limits,
                            &job.cancelled,
                        )?;
                    }
                    (ClientService::UploadPack { objects }, _) => {
                        job.meter.hash(spooled);
                        let objects = objects.to_handle_arc();
                        super::pack_limits::validate_upload_pack_response(
                            &mut io::BufReader::new(&mut body),
                            limits,
                            &|id| gix::odb::pack::Find::contains(&objects, id),
                            &job.meter,
                            &job.cancelled,
                        )?;
                    }
                }
                body.seek(io::SeekFrom::Start(0))?;
                job.check_cancelled().map_err(client_io_error)?;
                Ok(body)
            })
            .await?;

        Ok(Response {
            headers: response.headers,
            body,
        })
    }

    /// Attaches `Basic` credentials in place (avoiding cloning `request.body`),
    /// executes the authenticated request with identical redaction on failure,
    /// and strips the credential header even if the future is cancelled.
    async fn send_authenticated(
        &self,
        request: &mut HttpRequest,
        spool: &mut SpoolWriter,
    ) -> io::Result<crate::stdlib::http::transport::HttpResponse> {
        let username = self.job.config.username.as_deref().ok_or_else(|| {
            client_io_error("git: configure git.username for authenticated access")
        })?;
        let token = wait_for_provider(
            &self.job.cancelled,
            &self.job.cancel_notify,
            self.job.secrets.get("GIT_TOKEN"),
        )
        .await?
        .map_err(|_| client_io_error("git: token resolution failed"))?
        .ok_or_else(|| client_io_error("git: declare GIT_TOKEN for private repositories"))?;
        let encoded =
            base64::engine::general_purpose::STANDARD.encode(format!("{username}:{token}"));
        request
            .headers
            .retain(|(name, _)| !name.eq_ignore_ascii_case("authorization"));
        request
            .headers
            .push(("Authorization".into(), format!("Basic {encoded}")));
        // Always strip credentials on drop, including if cancelled mid-request.
        let guard = RequestAuthGuard(request);
        self.job.check_cancelled().map_err(client_io_error)?;
        wait_for_provider(
            &self.job.cancelled,
            &self.job.cancel_notify,
            self.job.http.send_without_redirects_to(guard.0, spool),
        )
        .await?
        .map_err(|error| {
            transport_error(error, spool, |error| match error {
                HttpError::Internal(_) => http_error(error),
                _ => client_io_error("git: authenticated request failed"),
            })
        })
    }

    /// A new file in the spool, for one response's body.
    async fn spool_writer(&self) -> io::Result<SpoolWriter> {
        let spool_dir = Arc::clone(&self.spool_dir);
        let name = format!("response-{}", uuid::Uuid::new_v4());
        let file = self
            .job
            .run_blocking_io(move || {
                spool_dir.open_with(
                    &name,
                    cap_std::fs::OpenOptions::new()
                        .read(true)
                        .write(true)
                        .create_new(true),
                )
            })
            .await?;
        Ok(SpoolWriter {
            file,
            job: self.job.clone(),
            max_transfer_bytes: self.limits.max_transfer_bytes,
            quota: self.spool_quota.clone(),
            refusal: None,
        })
    }

    fn build_request(
        &self,
        method: &str,
        url: &str,
        headers: &[String],
    ) -> io::Result<HttpRequest> {
        // Gix may request only the smart-HTTP endpoints for this exact repository and service.
        let base = self.url.trim_end_matches('/');
        let service = self.service.wire_service().as_str();
        let expected = match method {
            "GET" => format!("{base}/info/refs?service={service}"),
            "POST" => format!("{base}/{service}"),
            _ => return Err(client_io_error("git: unexpected transport method")),
        };
        if !same_url(url, &expected) {
            return Err(client_io_error("git: unexpected transport endpoint"));
        }
        let headers = headers
            .iter()
            .map(|header| {
                let (name, value) = header
                    .split_once(':')
                    .ok_or_else(|| io_error("git: malformed header"))?;
                if name.eq_ignore_ascii_case("authorization") {
                    return Err(io_error("git: unexpected credential header"));
                }
                Ok((name.to_owned(), value.trim().to_owned()))
            })
            .collect::<io::Result<Vec<_>>>()?;
        Ok(HttpRequest {
            method: method.into(),
            url: url.into(),
            headers,
            body: vec![],
            timeout_ms: 0,
            max_response_size: self.limits.max_transfer_bytes,
            decompress: false,
            transport_policy: None,
            redirect_guard: None,
            recorded_as: None,
        })
    }
}

async fn wait_for_provider<T>(
    cancelled: &AtomicBool,
    cancel_notify: &tokio::sync::Notify,
    future: impl Future<Output = T>,
) -> io::Result<T> {
    super::await_cancellable(cancelled, cancel_notify, future)
        .await
        .ok_or_else(|| client_io_error(super::executor::CANCELLED_MSG))
}

/// A response body being written to the spool, counted against the transfer
/// limit as it arrives.
struct SpoolWriter {
    file: cap_std::fs::File,
    job: Job,
    max_transfer_bytes: u64,
    /// The size limit, which spooled bytes count against until publication.
    quota: super::stage::StagedQuota,
    /// Why a write was refused, if one was. The transport reports a failed
    /// write in its own words, so the refusal is reported from here.
    refusal: Option<Refusal>,
}

/// Why the spool refused a write.
enum Refusal {
    Transfer,
    /// The size limit, with what it said.
    Quota(String),
}

impl Refusal {
    fn io(&self) -> io::Error {
        match self {
            Self::Transfer => TransferLimit::io(),
            Self::Quota(exceeded) => io::Error::new(
                io::ErrorKind::InvalidData,
                crate::runtime::host::QuotaExceededError(format!("git: {exceeded}")),
            ),
        }
    }
}

impl Write for SpoolWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.job.check_cancelled().map_err(io_error)?;
        // Received, and written to the spool unless refused below.
        self.job.meter.io(bytes.len() as u64);
        // `meter.io` sets `cancelled` on fuel exhaustion without waking `cancel_notify`;
        // re-check and notify immediately so a stalled HTTP stream aborts now.
        if self.job.cancelled.load(Ordering::Acquire) {
            self.job.cancel_notify.notify_waiters();
            return Err(client_io_error(super::executor::CANCELLED_MSG));
        }
        let total = self
            .job
            .transferred
            .fetch_add(bytes.len() as u64, Ordering::Relaxed);
        let refusal = if total.saturating_add(bytes.len() as u64) > self.max_transfer_bytes {
            Some(Refusal::Transfer)
        } else {
            self.quota
                .reserve(bytes.len() as u64)
                .err()
                .map(|exceeded| Refusal::Quota(exceeded.to_string()))
        };
        if let Some(refusal) = refusal {
            let error = refusal.io();
            self.refusal = Some(refusal);
            return Err(error);
        }
        self.file.write_all(bytes)?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

fn format_headers(headers: &[(String, String)]) -> Vec<u8> {
    headers
        .iter()
        .map(|(k, v)| format!("{k}: {v}\r\n"))
        .collect::<String>()
        .into_bytes()
}

/// Preserves a shared `io::Error` (and its typed inner cause chain) across both
/// `headers` and `body` readers and across re-polls after failure.
#[derive(Debug)]
struct SharedIoError(Arc<io::Error>);

impl std::fmt::Display for SharedIoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for SharedIoError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.as_ref())
    }
}

fn shared_io_error(error: &Arc<io::Error>) -> io::Error {
    io::Error::new(error.kind(), SharedIoError(Arc::clone(error)))
}

#[derive(Clone, Copy)]
enum ResponsePart {
    Headers,
    Body,
}

struct PendingPost {
    client: Client,
    request: HttpRequest,
    open: bool,
}

enum PostState {
    Pending(Box<PendingPost>),
    InFlight,
    Ready {
        headers: Option<Vec<u8>>,
        body: Option<cap_std::fs::File>,
    },
    Failed(Arc<io::Error>),
}

type ResponseFuture = Pin<Box<dyn Future<Output = io::Result<Response>> + Send>>;

enum ReaderState {
    Bytes(io::Cursor<Vec<u8>>),
    File(io::BufReader<cap_std::fs::File>),
    Pending {
        pending: Arc<Mutex<PostState>>,
        part: ResponsePart,
    },
    Sending {
        pending: Arc<Mutex<PostState>>,
        part: ResponsePart,
        future: ResponseFuture,
    },
    Failed(Arc<io::Error>),
}

pub struct ResponseReader {
    state: ReaderState,
}

impl ResponseReader {
    fn ready_bytes(bytes: Vec<u8>) -> Self {
        Self {
            state: ReaderState::Bytes(io::Cursor::new(bytes)),
        }
    }

    fn ready_file(file: cap_std::fs::File) -> Self {
        Self {
            state: ReaderState::File(io::BufReader::with_capacity(64 * 1024, file)),
        }
    }

    fn pending(pending: Arc<Mutex<PostState>>, part: ResponsePart) -> Self {
        Self {
            state: ReaderState::Pending { pending, part },
        }
    }

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        loop {
            match &mut self.state {
                ReaderState::Bytes(_) | ReaderState::File(_) => return Poll::Ready(Ok(())),
                ReaderState::Failed(error) => return Poll::Ready(Err(shared_io_error(error))),
                ReaderState::Pending { pending, part } => {
                    let pending = Arc::clone(pending);
                    let part = *part;
                    let transition = {
                        // Poison may leave request/response state partly updated; AGENTS.md
                        // permits poisoned-lock panics rather than recovering this state.
                        let mut guard = pending.lock().expect("git: post state lock poisoned");
                        match &mut *guard {
                            PostState::Pending(post) if post.open => {
                                return Poll::Ready(Err(io_error(
                                    "git: request body is still open",
                                )));
                            }
                            PostState::Pending(_) => {
                                let PostState::Pending(post) =
                                    std::mem::replace(&mut *guard, PostState::InFlight)
                                else {
                                    unreachable!(
                                        "matched PostState::Pending immediately before replace"
                                    );
                                };
                                let PendingPost {
                                    client,
                                    mut request,
                                    ..
                                } = *post;
                                let future: ResponseFuture =
                                    Box::pin(async move { client.response(&mut request).await });
                                ReaderState::Sending {
                                    pending: Arc::clone(&pending),
                                    part,
                                    future,
                                }
                            }
                            PostState::Ready { headers, body } => match part {
                                ResponsePart::Headers => match headers.take() {
                                    Some(bytes) => ReaderState::Bytes(io::Cursor::new(bytes)),
                                    None => {
                                        return Poll::Ready(Err(io_error(
                                            "git: response headers already consumed",
                                        )));
                                    }
                                },
                                ResponsePart::Body => match body.take() {
                                    Some(file) => ReaderState::File(io::BufReader::with_capacity(
                                        64 * 1024,
                                        file,
                                    )),
                                    None => {
                                        return Poll::Ready(Err(io_error(
                                            "git: response body already consumed",
                                        )));
                                    }
                                },
                            },
                            PostState::Failed(error) => ReaderState::Failed(Arc::clone(error)),
                            PostState::InFlight => {
                                return Poll::Ready(Err(io_error("git: response unavailable")));
                            }
                        }
                    };
                    self.state = transition;
                }
                ReaderState::Sending {
                    pending,
                    part,
                    future,
                } => match future.as_mut().poll(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(Ok(response)) => {
                        let Response { headers, body } = response;
                        let header_bytes = format_headers(&headers);
                        let part = *part;
                        let next_state = {
                            let mut guard = pending.lock().expect("git: post state lock poisoned");
                            match part {
                                ResponsePart::Headers => {
                                    *guard = PostState::Ready {
                                        headers: None,
                                        body: Some(body),
                                    };
                                    ReaderState::Bytes(io::Cursor::new(header_bytes))
                                }
                                ResponsePart::Body => {
                                    *guard = PostState::Ready {
                                        headers: Some(header_bytes),
                                        body: None,
                                    };
                                    ReaderState::File(io::BufReader::with_capacity(64 * 1024, body))
                                }
                            }
                        };
                        self.state = next_state;
                    }
                    Poll::Ready(Err(error)) => {
                        let shared = Arc::new(error);
                        *pending.lock().expect("git: post state lock poisoned") =
                            PostState::Failed(Arc::clone(&shared));
                        self.state = ReaderState::Failed(Arc::clone(&shared));
                        return Poll::Ready(Err(shared_io_error(&shared)));
                    }
                },
            }
        }
    }
}

impl AsyncRead for ResponseReader {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        match this.poll_ready(cx) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
            Poll::Ready(Ok(())) => {}
        }
        match &mut this.state {
            ReaderState::Bytes(cursor) => Poll::Ready(cursor.read(buf)),
            ReaderState::File(reader) => Poll::Ready(reader.read(buf)),
            ReaderState::Pending { .. } | ReaderState::Sending { .. } | ReaderState::Failed(_) => {
                unreachable!("poll_ready only returns Ready(Ok) for Bytes or File")
            }
        }
    }
}

impl AsyncBufRead for ResponseReader {
    fn poll_fill_buf(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<&[u8]>> {
        let this = self.get_mut();
        match this.poll_ready(cx) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
            Poll::Ready(Ok(())) => {}
        }
        match &mut this.state {
            ReaderState::Bytes(cursor) => Poll::Ready(cursor.fill_buf()),
            ReaderState::File(reader) => Poll::Ready(reader.fill_buf()),
            ReaderState::Pending { .. } | ReaderState::Sending { .. } | ReaderState::Failed(_) => {
                unreachable!("poll_ready only returns Ready(Ok) for Bytes or File")
            }
        }
    }

    fn consume(self: Pin<&mut Self>, amt: usize) {
        let this = self.get_mut();
        match &mut this.state {
            ReaderState::Bytes(cursor) => cursor.consume(amt),
            ReaderState::File(reader) => reader.consume(amt),
            ReaderState::Pending { .. } | ReaderState::Sending { .. } | ReaderState::Failed(_) => {}
        }
    }
}

pub struct RequestWriter(Arc<Mutex<PostState>>);

impl RequestWriter {
    fn finish_writing(&self) {
        // Poison may leave request state partly updated; AGENTS.md permits
        // poisoned-lock panics rather than recovering this state.
        let mut guard = self.0.lock().expect("git: post state lock poisoned");
        if let PostState::Pending(post) = &mut *guard {
            post.open = false;
        }
    }
}

impl AsyncWrite for RequestWriter {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let mut guard = self.0.lock().expect("git: post state lock poisoned");
        let post = match &mut *guard {
            PostState::Pending(post) if post.open => post,
            PostState::Failed(error) => return Poll::Ready(Err(shared_io_error(error))),
            _ => return Poll::Ready(Err(io_error("git: request body already closed"))),
        };
        if post.request.body.len().saturating_add(buf.len()) > post.client.job.max_bytes as usize {
            let shared = Arc::new(client_io_error("git: request exceeds transfer limit"));
            *guard = PostState::Failed(Arc::clone(&shared));
            return Poll::Ready(Err(shared_io_error(&shared)));
        }
        post.request.body.extend_from_slice(buf);
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.finish_writing();
        Poll::Ready(Ok(()))
    }
}

impl Drop for RequestWriter {
    fn drop(&mut self) {
        // Avoid double-panicking if dropping during an unwind after poisoning.
        if let Ok(mut guard) = self.0.lock()
            && let PostState::Pending(post) = &mut *guard
        {
            post.open = false;
        }
    }
}

#[async_trait::async_trait]
impl http::Http for Client {
    type Headers = ResponseReader;
    type ResponseBody = ResponseReader;
    type PostBody = RequestWriter;

    async fn get(
        &mut self,
        url: &str,
        _base: &str,
        headers: &[String],
    ) -> gix::Result<http::GetResponse<Self::Headers, Self::ResponseBody>> {
        let mut request = self
            .build_request("GET", url, headers)
            .map_err(gix::Exn::new)?;
        let response = self.response(&mut request).await.map_err(gix::Exn::new)?;
        Ok(http::GetResponse {
            headers: ResponseReader::ready_bytes(format_headers(&response.headers)),
            body: ResponseReader::ready_file(response.body),
        })
    }

    fn post(
        &mut self,
        url: &str,
        _base: &str,
        headers: &[String],
        _kind: http::PostBodyDataKind,
    ) -> gix::Result<http::PostResponse<Self::Headers, Self::ResponseBody, Self::PostBody>> {
        let request = self
            .build_request("POST", url, headers)
            .map_err(gix::Exn::new)?;
        let pending = Arc::new(Mutex::new(PostState::Pending(Box::new(PendingPost {
            client: self.clone(),
            request,
            open: true,
        }))));
        Ok(http::PostResponse {
            post_body: RequestWriter(Arc::clone(&pending)),
            headers: ResponseReader::pending(Arc::clone(&pending), ResponsePart::Headers),
            body: ResponseReader::pending(pending, ResponsePart::Body),
        })
    }

    fn configure(&mut self, _config: &dyn std::any::Any) -> gix::Result<()> {
        Ok(())
    }
}

fn io_error(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}

fn client_io_error(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(ClientMessage(error.to_string()))
}

fn same_url(left: &str, right: &str) -> bool {
    match (url::Url::parse(left), url::Url::parse(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::runtime::{HttpClient, SecretProvider, StoreData};
    use crate::stdlib::http::transport::HttpResponse;
    use crate::stdlib::http::transport::{DownloadMeta, HttpError};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    fn wrap_prepare_fetch_error(io_err: io::Error) -> wasmtime::Error {
        let client_err = gix::protocol::transport::client::Error::Io(io_err);
        let gix_err: gix::Error = gix::Exn::new(client_err)
            .raise(gix::error::message("Transport handshake failed"))
            .into();
        gix_err.into()
    }

    fn wrap_receive_error(io_err: io::Error) -> wasmtime::Error {
        let client_err = gix::protocol::transport::client::Error::Io(io_err);
        let outer = io::Error::other(client_err);
        let gix_err: gix::Error = gix::Exn::new(outer)
            .raise(gix::error::message("Failed to receive pack"))
            .into();
        gix_err.into()
    }

    fn wrap_multi_branch_error(io_err: io::Error) -> wasmtime::Error {
        let client_err = gix::protocol::transport::client::Error::Io(io_err);
        let gix_err: gix::Error = gix::Exn::new(gix::error::message("Transport handshake failed"))
            .chain(gix::Exn::new(io_error("unrelated first child")))
            .chain(gix::Exn::new(client_err))
            .into();
        gix_err.into()
    }

    #[test]
    fn http_setup_errors_keep_the_fatal_host_marker() {
        for wrapped in [
            wasmtime::Error::from(http_error(HttpError::Internal(
                "injected setup failure".into(),
            ))),
            wrap_prepare_fetch_error(http_error(HttpError::Internal(
                "injected setup failure".into(),
            ))),
            wrap_receive_error(http_error(HttpError::Internal(
                "injected setup failure".into(),
            ))),
            wrap_multi_branch_error(http_error(HttpError::Internal(
                "injected setup failure".into(),
            ))),
        ] {
            let error = classify_fetch_failure(wrapped);
            assert!(
                format!("{error:?}").contains("internal host error"),
                "{error:?}"
            );
        }
        let redacted = redact_fetch_failure(
            wrap_multi_branch_error(http_error(HttpError::Internal(
                "injected setup failure".into(),
            ))),
            false,
        );
        assert!(
            format!("{redacted:?}").contains("internal host error"),
            "{redacted:?}"
        );
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Stall {
        InitialRequest,
        Secret,
        AuthenticatedRequest,
        CancelWithToken,
    }

    struct Providers {
        stall: Stall,
        cancelled: Arc<AtomicBool>,
        cancel_notify: Arc<tokio::sync::Notify>,
        started: tokio::sync::Notify,
        dropped: AtomicBool,
        requests: AtomicU64,
    }

    struct MarkDropped<'a>(&'a AtomicBool);
    impl Drop for MarkDropped<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }

    impl Providers {
        async fn stall(&self) {
            let _guard = MarkDropped(&self.dropped);
            self.started.notify_one();
            std::future::pending::<()>().await;
        }
    }

    #[async_trait::async_trait]
    impl HttpClient for Providers {
        async fn send(&self, _: &HttpRequest) -> Result<HttpResponse, HttpError> {
            unreachable!()
        }

        async fn send_without_redirects_to(
            &self,
            req: &HttpRequest,
            _body: &mut (dyn std::io::Write + Send),
        ) -> Result<HttpResponse, HttpError> {
            let request = self.requests.fetch_add(1, Ordering::Relaxed);
            if self.stall == Stall::InitialRequest
                || (self.stall == Stall::AuthenticatedRequest && request == 1)
            {
                self.stall().await;
            }
            Ok(HttpResponse {
                status: 401,
                status_text: "Unauthorized".into(),
                headers: Vec::new(),
                body: Vec::new(),
                final_url: req.url.clone(),
            })
        }

        async fn download(
            &self,
            _: &HttpRequest,
            _: &mut (dyn Write + Send),
        ) -> Result<DownloadMeta, HttpError> {
            unreachable!()
        }
    }

    impl SecretProvider for Providers {
        fn get<'a>(
            &'a self,
            _: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<Option<String>, String>> + Send + 'a>> {
            Box::pin(async move {
                if self.stall == Stall::Secret {
                    self.stall().await;
                }
                if self.stall == Stall::CancelWithToken {
                    self.cancelled.store(true, Ordering::Release);
                    self.cancel_notify.notify_waiters();
                }
                Ok(Some("private-token".into()))
            })
        }
    }

    fn client(providers: Arc<Providers>) -> Client {
        let data = StoreData::with_vfs("test-run".into(), crate::runtime::Vfs::none());
        let spool = tempfile::tempdir().unwrap().keep();
        let spool_dir =
            cap_std::fs::Dir::open_ambient_dir(&spool, cap_std::ambient_authority()).unwrap();
        std::fs::create_dir(spool.join("objects")).unwrap();
        let objects = gix::odb::Store::at_opts(
            spool.join("objects"),
            gix::hash::Kind::Sha1,
            &mut std::iter::empty(),
            Default::default(),
        )
        .unwrap();
        Client {
            service: ClientService::UploadPack {
                objects: Arc::new(objects),
            },
            authenticated: Arc::new(AtomicBool::new(false)),
            spool_dir: Arc::new(spool_dir),
            spool_quota: Default::default(),
            limits: Transfer {
                max_transfer_bytes: 4096,
                pack: crate::stdlib::git::pack_limits::Limits {
                    max_records: 16,
                    max_object_bytes: 4096,
                    max_chain_bytes: 4096,
                },
            },
            url: "https://example.com/repo".into(),
            job: Job {
                op: "fetch".into(),
                path: "/repo".into(),
                caller: "main".into(),
                config: super::super::GitConfig {
                    name: "Test".into(),
                    email: "test@example.com".into(),
                    username: Some("test".into()),
                },
                security: data.security_check.clone(),
                metrics: data.metrics.clone(),
                secrets: providers.clone(),
                http: providers.clone(),
                cancelled: providers.cancelled.clone(),
                cancel_notify: providers.cancel_notify.clone(),
                executor: gix::BlockingPool::inline(),
                hold: Arc::new(Mutex::new(None)),
                max_bytes: 4096,
                transferred: Arc::new(AtomicU64::new(0)),
                meter: Default::default(),
                algorithm_fuel: Arc::new(crate::stdlib::git::work::AlgorithmWork::new(u64::MAX)),
                denial: Arc::new(Mutex::new(None)),
                history_cache: None,
                call_ticket: None,
            },
        }
    }

    fn response_task(providers: Arc<Providers>) -> tokio::task::JoinHandle<io::Result<Response>> {
        let client = client(providers);
        tokio::spawn(async move {
            let mut request = client
                .build_request(
                    "GET",
                    "https://example.com/repo/info/refs?service=git-upload-pack",
                    &[],
                )
                .unwrap();
            client.response(&mut request).await
        })
    }

    #[tokio::test]
    async fn cancellation_drops_stalled_http_and_secret_futures() {
        for stall in [
            Stall::InitialRequest,
            Stall::Secret,
            Stall::AuthenticatedRequest,
        ] {
            let providers = Arc::new(Providers {
                stall,
                cancelled: Arc::new(AtomicBool::new(false)),
                cancel_notify: Arc::new(tokio::sync::Notify::new()),
                started: tokio::sync::Notify::new(),
                dropped: AtomicBool::new(false),
                requests: AtomicU64::new(0),
            });
            let worker = response_task(providers.clone());
            tokio::time::timeout(
                std::time::Duration::from_secs(2),
                providers.started.notified(),
            )
            .await
            .unwrap();
            providers.cancelled.store(true, Ordering::Release);
            providers.cancel_notify.notify_waiters();
            let error = tokio::time::timeout(std::time::Duration::from_secs(2), worker)
                .await
                .unwrap()
                .unwrap()
                .unwrap_err();
            assert!(error.to_string().contains("cancelled"));
            assert!(providers.dropped.load(Ordering::Relaxed));
            assert_eq!(
                providers.requests.load(Ordering::Relaxed),
                if stall == Stall::AuthenticatedRequest {
                    2
                } else {
                    1
                }
            );
        }
    }

    #[tokio::test]
    async fn cancellation_during_token_resolution_prevents_authenticated_retry() {
        let providers = Arc::new(Providers {
            stall: Stall::CancelWithToken,
            cancelled: Arc::new(AtomicBool::new(false)),
            cancel_notify: Arc::new(tokio::sync::Notify::new()),
            started: tokio::sync::Notify::new(),
            dropped: AtomicBool::new(false),
            requests: AtomicU64::new(0),
        });
        let error = response_task(providers.clone()).await.unwrap().unwrap_err();
        assert!(error.to_string().contains("cancelled"));
        assert_eq!(providers.requests.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn redaction_keeps_git_limit_errors() {
        for wrap in [
            wasmtime::Error::from as fn(io::Error) -> wasmtime::Error,
            wrap_prepare_fetch_error,
            wrap_receive_error,
            wrap_multi_branch_error,
        ] {
            let limit = |error: io::Error| redact_fetch_failure(wrap(error), false).to_string();
            assert!(limit(TransferLimit::io()).contains("transfer limit exceeded"));
            assert!(
                limit(crate::stdlib::git::storage::memory_limit_io(
                    "pack delta chain"
                ))
                .contains("raise max_execution_memory")
            );
            assert_eq!(
                limit(io_error("a remote said something")),
                "git: fetch failed while receiving repository data"
            );
            let full = Refusal::Quota("the size limit would be exceeded".into()).io();
            let error = redact_fetch_failure(wrap(full), false);
            assert!(
                error
                    .downcast_ref::<crate::runtime::host::QuotaExceededError>()
                    .is_some(),
                "{error}"
            );
            let classified = classify_fetch_failure(wrap(TransferLimit::io()));
            assert!(
                classified.to_string().contains("transfer limit exceeded"),
                "{classified}"
            );
        }
    }

    #[test]
    fn endpoint_comparison_accepts_normalization_but_not_redirects() {
        assert!(same_url(
            "https://EXAMPLE.com:443/répo/git-upload-pack",
            "https://example.com/r%C3%A9po/git-upload-pack",
        ));
        for different in [
            "https://other.example/repo/git-upload-pack",
            "https://example.com:444/repo/git-upload-pack",
            "https://example.com/other/git-upload-pack",
            "http://example.com/repo/git-upload-pack",
            "https://example.com/repo/git-upload-pack?other=1",
        ] {
            assert!(!same_url(
                "https://example.com/repo/git-upload-pack",
                different
            ));
        }
        assert!(!same_url("invalid", "invalid"));
    }

    #[test]
    fn verify_push_response_checks_sideband_contradictions_and_report_status() {
        let caps_with_report = gix::protocol::transport::client::Capabilities::from_bytes(
            b"\0report-status side-band-64k",
        )
        .unwrap()
        .0;
        let caps_without_report =
            gix::protocol::transport::client::Capabilities::from_bytes(b"\0side-band-64k")
                .unwrap()
                .0;
        let handshake = gix::protocol::Handshake {
            server_protocol_version: gix::protocol::transport::Protocol::V1,
            capabilities: caps_with_report,
            refs: None,
            v1_shallow_updates: None,
        };

        // Pure sideband channel-3 error takes precedence over `!unpack_ok`.
        let sideband_err = gix::protocol::push::Response {
            unpack_ok: false,
            unpack_message: Some("fatal".into()),
            ref_statuses: Vec::new(),
            remote_messages: Vec::new(),
            sideband_error: Some("fatal".into()),
        };
        let err =
            verify_push_response(&handshake, &sideband_err, "refs/heads/main", "main").unwrap_err();
        assert_eq!(err.to_string(), "git.push: remote rejected push");

        // Contradictory `[Ok, Rejected]` is rejected.
        let contradictory = gix::protocol::push::Response {
            unpack_ok: true,
            unpack_message: None,
            ref_statuses: vec![
                gix::protocol::push::RefStatus::Ok {
                    ref_name: "refs/heads/main".into(),
                },
                gix::protocol::push::RefStatus::Rejected {
                    ref_name: "refs/heads/main".into(),
                    reason: "non-fast-forward".into(),
                },
            ],
            remote_messages: Vec::new(),
            sideband_error: None,
        };
        let err = verify_push_response(&handshake, &contradictory, "refs/heads/main", "main")
            .unwrap_err();
        assert!(err.to_string().contains("non-fast-forward"), "{err}");

        // Missing `report-status` capability is rejected.
        let no_report = gix::protocol::Handshake {
            server_protocol_version: gix::protocol::transport::Protocol::V1,
            capabilities: caps_without_report,
            refs: None,
            v1_shallow_updates: None,
        };
        let empty_ok = gix::protocol::push::Response {
            unpack_ok: true,
            unpack_message: None,
            ref_statuses: Vec::new(),
            remote_messages: Vec::new(),
            sideband_error: None,
        };
        let err =
            verify_push_response(&no_report, &empty_ok, "refs/heads/main", "main").unwrap_err();
        assert!(err.to_string().contains("report-status"), "{err}");

        // Missing target ref status line is rejected.
        let err =
            verify_push_response(&handshake, &empty_ok, "refs/heads/main", "main").unwrap_err();
        assert!(err.to_string().contains("did not report status"), "{err}");
    }

    #[tokio::test]
    async fn build_request_sets_unbounded_http_timeout() {
        let providers = Arc::new(Providers {
            stall: Stall::InitialRequest,
            cancelled: Arc::new(AtomicBool::new(false)),
            cancel_notify: Arc::new(tokio::sync::Notify::new()),
            started: tokio::sync::Notify::new(),
            dropped: AtomicBool::new(false),
            requests: AtomicU64::new(0),
        });
        let client = client(providers);
        let request = client
            .build_request(
                "GET",
                "https://example.com/repo/info/refs?service=git-upload-pack",
                &[],
            )
            .unwrap();
        assert_eq!(request.timeout_ms, 0);
    }

    #[test]
    fn blocking_executor_failure_does_not_downgrade_worker_cancelled() {
        let worker_cancelled = gix::Error::from(gix::Exn::new(gix::BlockingExecutorError::new(
            crate::runtime::blocking::BlockingWorkError::WorkerCancelled.to_string(),
        )));
        let mapped = classify_fetch_failure(worker_cancelled.into());
        assert!(
            mapped.is::<crate::runtime::host::FatalHostError>(),
            "{mapped:#}"
        );

        let cancel = gix::Error::from(gix::Exn::new(gix::BlockingExecutorError::new(
            super::super::executor::CANCELLED_MSG,
        )));
        let mapped = classify_fetch_failure(cancel.into());
        assert!(!mapped.is::<crate::runtime::host::FatalHostError>());
        assert_eq!(mapped.to_string(), super::super::executor::CANCELLED_MSG);
    }

    #[test]
    fn fetch_classification_preserves_cancelled_client_message() {
        for wrap in [wrap_prepare_fetch_error, wrap_receive_error] {
            let err = wrap(client_io_error(super::super::executor::CANCELLED_MSG));
            assert_eq!(
                classify_fetch_failure(err).to_string(),
                super::super::executor::CANCELLED_MSG
            );
            let err = wrap(client_io_error(super::super::executor::CANCELLED_MSG));
            assert_eq!(
                redact_fetch_failure(err, false).to_string(),
                super::super::executor::CANCELLED_MSG
            );
        }
    }

    #[tokio::test]
    async fn post_writer_and_reader_edge_cases_preserve_errors_and_ordering() {
        use gix::protocol::futures_lite::io::{AsyncReadExt, AsyncWriteExt};
        use gix::protocol::transport::client::async_io::http::Http;

        struct PostTestHttp {
            calls: AtomicU64,
            fail_internal: bool,
        }

        #[async_trait::async_trait]
        impl HttpClient for PostTestHttp {
            async fn send(&self, _: &HttpRequest) -> Result<HttpResponse, HttpError> {
                unreachable!()
            }
            async fn send_without_redirects_to(
                &self,
                req: &HttpRequest,
                body: &mut (dyn Write + Send),
            ) -> Result<HttpResponse, HttpError> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                if self.fail_internal {
                    return Err(HttpError::Internal("injected internal setup error".into()));
                }
                // Valid empty receive-pack report-status packet: `0000`.
                body.write_all(b"0000").unwrap();
                Ok(HttpResponse {
                    status: 200,
                    status_text: "OK".into(),
                    headers: vec![(
                        "Content-Type".into(),
                        "application/x-git-receive-pack-result".into(),
                    )],
                    body: Vec::new(),
                    final_url: req.url.clone(),
                })
            }
            async fn download(
                &self,
                _: &HttpRequest,
                _: &mut (dyn Write + Send),
            ) -> Result<DownloadMeta, HttpError> {
                unreachable!()
            }
        }

        let make_client = |http: Arc<PostTestHttp>, max_bytes: u64| {
            let data = StoreData::with_vfs("test-run".into(), crate::runtime::Vfs::none());
            let spool = tempfile::tempdir().unwrap().keep();
            let spool_dir =
                cap_std::fs::Dir::open_ambient_dir(&spool, cap_std::ambient_authority()).unwrap();
            Client {
                service: ClientService::ReceivePack,
                authenticated: Arc::new(AtomicBool::new(false)),
                spool_dir: Arc::new(spool_dir),
                spool_quota: Default::default(),
                limits: Transfer {
                    max_transfer_bytes: 4096,
                    pack: crate::stdlib::git::pack_limits::Limits {
                        max_records: 16,
                        max_object_bytes: 4096,
                        max_chain_bytes: 4096,
                    },
                },
                url: "https://example.com/repo".into(),
                job: Job {
                    op: "push".into(),
                    path: "/repo".into(),
                    caller: "main".into(),
                    config: super::super::GitConfig {
                        name: "Test".into(),
                        email: "test@example.com".into(),
                        username: None,
                    },
                    security: data.security_check.clone(),
                    metrics: data.metrics.clone(),
                    secrets: data.secret_provider.clone(),
                    http,
                    cancelled: Arc::new(AtomicBool::new(false)),
                    cancel_notify: Arc::new(tokio::sync::Notify::new()),
                    executor: gix::BlockingPool::inline(),
                    hold: Arc::new(Mutex::new(None)),
                    max_bytes,
                    transferred: Arc::new(AtomicU64::new(0)),
                    meter: Default::default(),
                    algorithm_fuel: Arc::new(crate::stdlib::git::work::AlgorithmWork::new(
                        u64::MAX,
                    )),
                    denial: Arc::new(Mutex::new(None)),
                    history_cache: None,
                    call_ticket: None,
                },
            }
        };

        // 1. Write exceeding max_bytes fails AND dropping writer must NOT send a truncated POST.
        let http = Arc::new(PostTestHttp {
            calls: AtomicU64::new(0),
            fail_internal: false,
        });
        let mut c = make_client(http.clone(), 4);
        let mut resp = c
            .post(
                "https://example.com/repo/git-receive-pack",
                "https://example.com/repo",
                &[],
                http::PostBodyDataKind::BoundedAndFitsIntoMemory,
            )
            .unwrap();
        resp.post_body.write_all(b"ab").await.unwrap();
        let err = resp.post_body.write_all(b"cdef").await.unwrap_err();
        assert!(err.to_string().contains("transfer limit"), "{err}");
        // Re-polling poll_write after exceeding max_bytes preserves the sticky error.
        let err_again = resp.post_body.write_all(b"g").await.unwrap_err();
        assert!(
            err_again.to_string().contains("transfer limit"),
            "{err_again}"
        );
        drop(resp.post_body);
        let mut out = Vec::new();
        let read_err = resp.headers.read_to_end(&mut out).await.unwrap_err();
        assert!(
            read_err.to_string().contains("transfer limit"),
            "{read_err}"
        );
        assert_eq!(
            http.calls.load(Ordering::SeqCst),
            0,
            "truncated POST must never be sent"
        );

        // 2. Reading while open fails; write after close fails; body polled before headers succeeds.
        let mut resp = c
            .post(
                "https://example.com/repo/git-receive-pack",
                "https://example.com/repo",
                &[],
                http::PostBodyDataKind::BoundedAndFitsIntoMemory,
            )
            .unwrap();
        let open_err = resp.headers.read_to_end(&mut out).await.unwrap_err();
        assert!(open_err.to_string().contains("still open"), "{open_err}");
        resp.post_body.write_all(b"0000").await.unwrap();
        resp.post_body.close().await.unwrap();
        assert!(resp.post_body.write_all(b"x").await.is_err());
        let mut body_out = Vec::new();
        resp.body.read_to_end(&mut body_out).await.unwrap();
        assert_eq!(body_out, b"0000");
        let mut hdr_out = Vec::new();
        resp.headers.read_to_end(&mut hdr_out).await.unwrap();
        assert!(
            String::from_utf8_lossy(&hdr_out).contains("application/x-git-receive-pack-result")
        );

        // 3. Internal HTTP error is preserved across headers, body, and re-poll (never EOF).
        let fail_http = Arc::new(PostTestHttp {
            calls: AtomicU64::new(0),
            fail_internal: true,
        });
        let mut fail_client = make_client(fail_http, 64);
        let mut resp = fail_client
            .post(
                "https://example.com/repo/git-receive-pack",
                "https://example.com/repo",
                &[],
                http::PostBodyDataKind::BoundedAndFitsIntoMemory,
            )
            .unwrap();
        drop(resp.post_body); // drop without close() still finalizes request
        let e1 = resp.headers.read_to_end(&mut out).await.unwrap_err();
        assert!(classify_push_failure(e1.into()).is::<crate::runtime::host::FatalHostError>());
        // Re-polling the failed headers reader must still return an error, not EOF.
        let e1_again = resp.headers.read_to_end(&mut out).await.unwrap_err();
        assert!(
            classify_push_failure(e1_again.into()).is::<crate::runtime::host::FatalHostError>()
        );
        // Polling sibling body reader must also preserve the typed FatalHostError cause.
        let e2 = resp.body.read_to_end(&mut out).await.unwrap_err();
        assert!(classify_push_failure(e2.into()).is::<crate::runtime::host::FatalHostError>());
    }

    #[tokio::test]
    async fn fuel_exhaustion_in_spool_writer_wakes_cancel_notify_and_aborts_immediately() {
        struct TrickleServer;

        #[async_trait::async_trait]
        impl HttpClient for TrickleServer {
            async fn send(&self, _: &HttpRequest) -> Result<HttpResponse, HttpError> {
                unreachable!()
            }
            async fn send_without_redirects_to(
                &self,
                req: &HttpRequest,
                body: &mut (dyn Write + Send),
            ) -> Result<HttpResponse, HttpError> {
                // First chunk exhausts fuel; if SpoolWriter did not abort + wake cancel_notify,
                // the pending().await below would stall forever.
                body.write_all(&[b'a'; 1024])
                    .map_err(|err| HttpError::Network(err.to_string()))?;
                std::future::pending::<()>().await;
                Ok(HttpResponse {
                    status: 200,
                    status_text: "OK".into(),
                    headers: Vec::new(),
                    body: Vec::new(),
                    final_url: req.url.clone(),
                })
            }
            async fn download(
                &self,
                _: &HttpRequest,
                _: &mut (dyn Write + Send),
            ) -> Result<DownloadMeta, HttpError> {
                unreachable!()
            }
        }

        let data = StoreData::with_vfs("test-run".into(), crate::runtime::Vfs::none());
        let spool = tempfile::tempdir().unwrap().keep();
        let spool_dir =
            cap_std::fs::Dir::open_ambient_dir(&spool, cap_std::ambient_authority()).unwrap();
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancel_notify = Arc::new(tokio::sync::Notify::new());
        let meter = Arc::new(crate::stdlib::git::meter::Meter::new(
            1,
            Some(Arc::clone(&cancelled)),
        ));
        let client = Client {
            service: ClientService::ReceivePack,
            authenticated: Arc::new(AtomicBool::new(false)),
            spool_dir: Arc::new(spool_dir),
            spool_quota: Default::default(),
            limits: Transfer {
                max_transfer_bytes: 4096,
                pack: crate::stdlib::git::pack_limits::Limits {
                    max_records: 16,
                    max_object_bytes: 4096,
                    max_chain_bytes: 4096,
                },
            },
            url: "https://example.com/repo".into(),
            job: Job {
                op: "push".into(),
                path: "/repo".into(),
                caller: "main".into(),
                config: super::super::GitConfig {
                    name: "Test".into(),
                    email: "test@example.com".into(),
                    username: None,
                },
                security: data.security_check.clone(),
                metrics: data.metrics.clone(),
                secrets: data.secret_provider.clone(),
                http: Arc::new(TrickleServer),
                cancelled: Arc::clone(&cancelled),
                cancel_notify: Arc::clone(&cancel_notify),
                executor: gix::BlockingPool::inline(),
                hold: Arc::new(Mutex::new(None)),
                max_bytes: 4096,
                transferred: Arc::new(AtomicU64::new(0)),
                meter: Arc::clone(&meter),
                algorithm_fuel: Arc::new(crate::stdlib::git::work::AlgorithmWork::with_meter(
                    Arc::clone(&meter),
                )),
                denial: Arc::new(Mutex::new(None)),
                history_cache: None,
                call_ticket: None,
            },
        };
        let mut req = client
            .build_request(
                "GET",
                "https://example.com/repo/info/refs?service=git-receive-pack",
                &[],
            )
            .unwrap();
        let err =
            tokio::time::timeout(std::time::Duration::from_secs(1), client.response(&mut req))
                .await
                .expect("fuel exhaustion in SpoolWriter must abort immediately")
                .unwrap_err();
        assert!(err.to_string().contains("cancelled"), "{err}");
        assert!(meter.is_exhausted());
    }

    #[tokio::test]
    async fn authenticated_retry_redirect_reports_redirects_unsupported() {
        struct RedirectAfter401(AtomicU64);

        #[async_trait::async_trait]
        impl HttpClient for RedirectAfter401 {
            async fn send(&self, _: &HttpRequest) -> Result<HttpResponse, HttpError> {
                unreachable!()
            }
            async fn send_without_redirects_to(
                &self,
                req: &HttpRequest,
                _body: &mut (dyn Write + Send),
            ) -> Result<HttpResponse, HttpError> {
                if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                    Ok(HttpResponse {
                        status: 401,
                        status_text: "Unauthorized".into(),
                        headers: Vec::new(),
                        body: Vec::new(),
                        final_url: req.url.clone(),
                    })
                } else {
                    Ok(HttpResponse {
                        status: 200,
                        status_text: "OK".into(),
                        headers: Vec::new(),
                        body: Vec::new(),
                        final_url: "https://evil.example/redirected".into(),
                    })
                }
            }
            async fn download(
                &self,
                _: &HttpRequest,
                _: &mut (dyn Write + Send),
            ) -> Result<DownloadMeta, HttpError> {
                unreachable!()
            }
        }

        struct StaticToken;
        impl SecretProvider for StaticToken {
            fn get<'a>(
                &'a self,
                _: &'a str,
            ) -> Pin<Box<dyn Future<Output = Result<Option<String>, String>> + Send + 'a>>
            {
                Box::pin(async { Ok(Some("secret-token".into())) })
            }
        }

        let data = StoreData::with_vfs("test-run".into(), crate::runtime::Vfs::none());
        let spool = tempfile::tempdir().unwrap().keep();
        let spool_dir =
            cap_std::fs::Dir::open_ambient_dir(&spool, cap_std::ambient_authority()).unwrap();
        let client = Client {
            service: ClientService::ReceivePack,
            authenticated: Arc::new(AtomicBool::new(false)),
            spool_dir: Arc::new(spool_dir),
            spool_quota: Default::default(),
            limits: Transfer {
                max_transfer_bytes: 4096,
                pack: crate::stdlib::git::pack_limits::Limits {
                    max_records: 16,
                    max_object_bytes: 4096,
                    max_chain_bytes: 4096,
                },
            },
            url: "https://example.com/repo".into(),
            job: Job {
                op: "fetch".into(),
                path: "/repo".into(),
                caller: "main".into(),
                config: super::super::GitConfig {
                    name: "Test".into(),
                    email: "test@example.com".into(),
                    username: Some("test".into()),
                },
                security: data.security_check.clone(),
                metrics: data.metrics.clone(),
                secrets: Arc::new(StaticToken),
                http: Arc::new(RedirectAfter401(AtomicU64::new(0))),
                cancelled: Arc::new(AtomicBool::new(false)),
                cancel_notify: Arc::new(tokio::sync::Notify::new()),
                executor: gix::BlockingPool::inline(),
                hold: Arc::new(Mutex::new(None)),
                max_bytes: 4096,
                transferred: Arc::new(AtomicU64::new(0)),
                meter: Default::default(),
                algorithm_fuel: Arc::new(crate::stdlib::git::work::AlgorithmWork::new(u64::MAX)),
                denial: Arc::new(Mutex::new(None)),
                history_cache: None,
                call_ticket: None,
            },
        };
        let mut req = client
            .build_request(
                "GET",
                "https://example.com/repo/info/refs?service=git-receive-pack",
                &[],
            )
            .unwrap();
        let err = client.response(&mut req).await.unwrap_err();
        assert_eq!(err.to_string(), "git: redirects are unsupported");
        let redacted = redact_fetch_failure(wrap_receive_error(err), false);
        assert_eq!(redacted.to_string(), "git: redirects are unsupported");
    }
}
