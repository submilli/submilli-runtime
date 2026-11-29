//! Blocking gix transport over the embedder's policy-controlled HTTP client.
use super::{Job, operations, storage::Snapshot};
use crate::stdlib::http::transport::{HttpError, HttpRequest};
use base64::Engine;
use gix::protocol::transport::client::blocking_io::http;
use serde_json::json;
use std::io::{self, BufRead, Cursor, Read, Seek, Write};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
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

/// Which remote branches a fetch requests.
#[derive(Clone, Copy, Debug)]
pub enum FetchScope<'a> {
    /// Fetch only the named branch (`+refs/heads/<branch>:refs/remotes/<remote>/<branch>`).
    Branch(&'a str),
    /// Discover remote `HEAD` during the handshake and fetch only that branch.
    DefaultBranchOnly,
    /// Fetch all remote branches (`+refs/heads/*:refs/remotes/<remote>/*` and `HEAD`).
    AllBranches,
}

#[allow(clippy::result_large_err)] // Gix fixes the credentials callback error type.
pub fn fetch(
    snapshot: &Snapshot,
    job: &Job,
    remote_name: &str,
    branch: &str,
    depth: super::FetchDepth,
) -> Result<FetchResult> {
    let scope = if branch.is_empty() {
        FetchScope::AllBranches
    } else {
        FetchScope::Branch(branch)
    };
    fetch_with_scope(snapshot, job, remote_name, scope, depth)
}

#[allow(clippy::result_large_err)] // Gix fixes the credentials callback error type.
pub fn fetch_with_scope(
    snapshot: &Snapshot,
    job: &Job,
    remote_name: &str,
    scope: FetchScope<'_>,
    depth: super::FetchDepth,
) -> Result<FetchResult> {
    fetch_inner(snapshot, job, remote_name, scope, depth).map_err(classify_fetch_failure)
}

/// A fetch failure as the program sees it: a broken HTTP setup is fatal to the
/// host, a limit of Git's own keeps its type, anything else is as it is.
fn classify_fetch_failure(error: wasmtime::Error) -> wasmtime::Error {
    if let Some(message) = http_setup_failure(&error) {
        return crate::runtime::host::fatal_host_error(message);
    }
    // A limit reached before any pack arrives, while the remote's references
    // are read, says what to raise as it would later.
    own_limit(&error).unwrap_or(error)
}

#[allow(clippy::result_large_err)]
fn fetch_inner(
    snapshot: &Snapshot,
    job: &Job,
    remote_name: &str,
    scope: FetchScope<'_>,
    depth: super::FetchDepth,
) -> Result<FetchResult> {
    let remotes = snapshot.remotes()?;
    let url = remotes
        .get(remote_name)
        .ok_or_else(|| wasmtime::Error::msg("git.fetch: remote not found"))?;
    validate_url(url)?;
    let requested_branch = match scope {
        FetchScope::Branch(branch) => branch,
        FetchScope::DefaultBranchOnly | FetchScope::AllBranches => "",
    };
    job.check(
        job.remote_capability(),
        json!({"path":job.path,"remote":url,"remoteName":remote_name,"branch":requested_branch}),
    )?;
    let mut graph = super::history::validate_fetch_graph(snapshot)?;
    let remote = snapshot
        .repo
        .remote_at_without_url_rewrite(url.as_str())?
        .with_fetch_tags(gix::remote::fetch::Tags::None);
    let cache_get = matches!(scope, FetchScope::DefaultBranchOnly);
    let client = http_client(
        snapshot,
        job,
        url,
        ClientService::UploadPack {
            objects: Arc::new(snapshot.thread_safe_objects()?),
        },
        cache_get,
    )?;
    let options = match scope {
        FetchScope::Branch(branch) => fetch_options(remote_name, branch)?,
        FetchScope::AllBranches => fetch_options(remote_name, "")?,
        FetchScope::DefaultBranchOnly => {
            let probe = remote
                .to_connection_with_transport(http_transport_from_client(client.clone(), url)?)
                .with_credentials(|_| Ok(None))
                .prepare_fetch(gix::progress::Discard, head_only_options()?)?;
            let target = remote_default_branch(&probe.ref_map().remote_refs).ok_or_else(|| {
                wasmtime::Error::msg(
                    "git.clone: remote HEAD does not identify a branch; specify options.branch",
                )
            })?;
            drop(probe);
            fetch_options(remote_name, &target)?
        }
    };
    let connection = remote
        .to_connection_with_transport(http_transport_from_client(client, url)?)
        .with_credentials(|_| Ok(None));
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
        .prepare_fetch(gix::progress::Discard, options)?
        .with_shallow(shallow);
    // Advertised IDs may already exist locally without any local ref. Gix adds
    // those dangling commits to its negotiation graph as well.
    for mapping in &prepared.ref_map().mappings {
        if let Some(id) = mapping.remote.as_id() {
            graph.include(id.to_owned())?;
        }
    }
    graph.validate_pending()?;
    let default_branch = remote_default_branch(&prepared.ref_map().remote_refs);
    let destinations: Vec<_> = prepared
        .ref_map()
        .mappings
        .iter()
        .filter_map(|mapping| mapping.local.as_ref().map(ToString::to_string))
        .collect();
    snapshot.validate_reference_updates(&destinations)?;
    let mut branches = Vec::new();
    for map in &prepared.ref_map().mappings {
        if let Some(local) = &map.local {
            let name = local.to_string();
            let prefix = format!("refs/remotes/{remote_name}/");
            if let Some(branch) = name.strip_prefix(&prefix) {
                job.check(
                    job.remote_capability(),
                    json!({"path":job.path,"remote":url,"remoteName":remote_name,"branch":branch}),
                )?;
                branches.push(branch.to_owned());
            }
        }
    }
    snapshot.invalidate_reference_cache()?;
    let outcome = prepared
        .receive(gix::progress::Discard, &job.cancelled)
        .map_err(|error| redact_fetch_failure(error.into(), already_shallow))?;
    if let gix::remote::fetch::Status::Change {
        write_pack_bundle, ..
    } = &outcome.status
        && let Some(stem) = write_pack_bundle
            .data_path
            .as_deref()
            .and_then(std::path::Path::file_stem)
            .and_then(std::ffi::OsStr::to_str)
    {
        // gix hashed every object it indexed: the pack needs no check.
        let packs = snapshot.staged_packs()?;
        super::pack_index_check::trust(&packs, stem)?;
        // The pack and its index written; inflating and hashing its objects
        // was counted when the response was checked.
        let pack_bytes = packs.metadata(format!("{stem}.pack"))?.len();
        let objects = u64::from(write_pack_bundle.index.num_objects);
        snapshot.meter.syscalls(8);
        snapshot.meter.io(pack_bytes);
        snapshot.meter.elements(objects);
    }
    Ok(FetchResult {
        branches,
        default_branch,
    })
}

fn redact_fetch_failure(error: wasmtime::Error, already_shallow: bool) -> wasmtime::Error {
    if let Some(message) = http_setup_failure(&error) {
        return crate::runtime::host::fatal_host_error(message);
    }
    // A limit of Git's own says what to raise; nothing in it came from the remote.
    if let Some(limit) = own_limit(&error) {
        return limit;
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

fn head_only_options() -> Result<gix::remote::ref_map::Options> {
    Ok(gix::remote::ref_map::Options {
        extra_refspecs: vec![
            gix::refspec::parse("HEAD".into(), gix::refspec::parse::Operation::Fetch)?.to_owned(),
        ],
        ..Default::default()
    })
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
            .filter(|branch| !branch.is_empty())
            .map(str::to_owned),
        _ => None,
    })
}

pub fn pull(
    snapshot: &Snapshot,
    job: &Job,
    remote: &str,
    requested_branch: &str,
    depth: super::FetchDepth,
) -> Result<serde_json::Value> {
    let current = operations::current_branch(snapshot)?
        .ok_or_else(|| wasmtime::Error::msg("git.pull: detached HEAD"))?;
    let branch = if requested_branch.is_empty() {
        current.as_str()
    } else {
        requested_branch
    };
    let old = super::history::resolve_commit(snapshot, "HEAD")?.id;
    fetch(snapshot, job, remote, branch, depth)?;
    let next =
        super::history::resolve_commit(snapshot, &format!("refs/remotes/{remote}/{branch}"))?.id;
    if old != next && !super::history::is_ancestor(snapshot, old, next)? {
        if !snapshot.shallow_commits()?.is_empty() {
            bail!(
                "git.pull: cannot fast-forward across a shallow boundary or diverged branches; retry with a larger options.depth or {{ shallow: false }}"
            );
        }
        bail!("git.pull: branches diverged; only fast-forward is supported");
    }
    let tree = snapshot.repo.find_commit(next)?.tree_id()?.detach();
    let files = operations::tree_entries(snapshot, tree)?;
    operations::replace_worktree(snapshot, &files)?;
    snapshot.invalidate_reference_cache()?;
    snapshot.repo.reference(
        format!("refs/heads/{current}"),
        next,
        gix::refs::transaction::PreviousValue::MustExistAndMatch(old.into()),
        "pull: fast-forward",
    )?;
    Ok(json!({"previous":old.to_string(),"current":next.to_string()}))
}

/// Headroom reserved inside `snapshot.max_bytes` for the pkt-line ref-update
/// command header and flush so gix hits `ResourceExhaustion` (`MemoryLimit`)
/// cleanly before `RequestWriter::write` trips `job.max_bytes`.
const PUSH_COMMAND_HEADER_HEADROOM: u64 = 65_536;

pub fn push(
    snapshot: &Snapshot,
    job: &Job,
    remote_name: &str,
    requested_branch: &str,
) -> Result<serde_json::Value> {
    push_inner(snapshot, job, remote_name, requested_branch).map_err(classify_push_failure)
}

#[allow(clippy::result_large_err)] // Gix fixes the credentials callback error type.
fn push_inner(
    snapshot: &Snapshot,
    job: &Job,
    remote_name: &str,
    requested_branch: &str,
) -> Result<serde_json::Value> {
    let branch = if requested_branch.is_empty() {
        operations::current_branch(snapshot)?
            .ok_or_else(|| wasmtime::Error::msg("git.push: detached HEAD"))?
    } else {
        requested_branch.to_owned()
    };
    super::storage::validate_branch(&branch)?;
    let remotes = snapshot.remotes()?;
    let url = remotes
        .get(remote_name)
        .ok_or_else(|| wasmtime::Error::msg("git.push: remote not found"))?;
    let canonical = canonical_url(url)?;
    job.check(
        "git.push",
        json!({"path": job.path, "remote": canonical, "remoteName": remote_name, "branch": branch}),
    )?;

    let local_ref_name = format!("refs/heads/{branch}");
    snapshot.validate_reference_spelling(&local_ref_name)?;
    let Some(local_ref) = snapshot.repo.try_find_reference(&local_ref_name)? else {
        bail!("git.push: local branch '{branch}' does not exist");
    };
    let Some(local_oid) = local_ref.try_id() else {
        bail!(
            "git: symbolic local branch aliases are unsupported; select a direct branch with native Git"
        );
    };
    if snapshot.repo.find_header(local_oid)?.kind() != gix::objs::Kind::Commit {
        bail!("git.push: local branch '{branch}' does not point to a commit");
    }
    super::object::commit(snapshot, local_oid.detach(), snapshot.max_bytes)?;

    let tracking_ref = format!("refs/remotes/{remote_name}/{branch}");
    snapshot.validate_reference_updates(std::slice::from_ref(&tracking_ref))?;
    check_tracking_ref_conflicts(snapshot, &tracking_ref)?;

    let remote = snapshot.repo.remote_at_without_url_rewrite(url.as_str())?;
    let transfer = snapshot.transfer();
    let transport = http_transport(snapshot, job, url, ClientService::ReceivePack)?;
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
    let max_pack_bytes = snapshot
        .max_bytes
        .saturating_sub(PUSH_COMMAND_HEADER_HEADROOM)
        .max(1);
    let options = gix::remote::push::Options {
        extra_refspecs: vec![refspec],
        handshake_parameters: Vec::new(),
        limits: gix::remote::push::Limits {
            max_objects: Some(transfer.pack.max_records),
            max_object_bytes: Some(snapshot.max_bytes),
            max_pack_bytes: Some(max_pack_bytes),
        },
    };
    let prepared = connection
        .prepare_push(gix::progress::Discard, options, &job.cancelled)
        .inspect_err(|error| {
            if matches!(
                error.dominant_class(),
                Some(gix::error::Class::ResourceExhaustion(_))
            ) {
                snapshot.meter.elements(transfer.pack.max_records as u64);
                snapshot.meter.parse(max_pack_bytes);
            }
        })?;
    if let Some(refs) = prepared.handshake().refs.as_deref() {
        snapshot.meter.elements(refs.len() as u64);
    }
    if let Some(rejected) = prepared
        .updates()
        .iter()
        .find(|update| update.plan == gix::remote::push::UpdatePlan::RejectedNonFastForward)
    {
        // Meter the commit walk when the remote tip exists locally so repeated
        // catch-loops over diverged branches cannot burn unmetered CPU.
        if snapshot.repo.has_object(rejected.old) {
            let _ = super::history::is_ancestor(snapshot, rejected.old, rejected.new)?;
        }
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
        if !actionable.old.is_null() && snapshot.repo.has_object(actionable.old) {
            let _ = super::history::is_ancestor(snapshot, actionable.old, actionable.new)?;
        }
        bail!("git.push: remote does not support report-status");
    }

    let outcome = prepared
        .with_before_send(|summary| {
            snapshot.meter.elements(summary.num_objects as u64);
            snapshot.meter.parse(summary.inflated_bytes);
            snapshot.meter.hash(summary.pack_bytes);
            snapshot.meter.io(summary.pack_bytes);
            if snapshot.meter.is_exhausted() {
                return Err(gix::Error::from(gix::error::cancelled(
                    "git: out of fuel before push",
                )));
            }
            if job.cancelled.load(Ordering::Relaxed) {
                return Err(gix::Error::from(gix::error::cancelled(
                    "git: operation cancelled",
                )));
            }
            job.algorithm_fuel.before_effect();
            Ok(())
        })
        .send(gix::progress::Discard, &job.cancelled)
        .map_err(|error| {
            if matches!(
                error.dominant_class(),
                Some(gix::error::Class::ResourceExhaustion(_))
            ) {
                snapshot.meter.parse(max_pack_bytes);
            }
            redact_push_failure(error.into())
        })?;

    let update = outcome
        .updates
        .first()
        .ok_or_else(|| wasmtime::Error::msg("git.push: missing planned reference update"))?;
    let previous = (!update.old.is_null()).then(|| update.old.to_string());
    let current = update.new.to_string();

    let up_to_date = match &outcome.status {
        gix::remote::push::Status::UpToDate => true,
        gix::remote::push::Status::Sent { response, .. } => {
            verify_push_response(&outcome.handshake, response, &local_ref_name, &branch)?;
            false
        }
    };

    snapshot.invalidate_reference_cache()?;
    snapshot.repo.reference(
        tracking_ref,
        update.new,
        gix::refs::transaction::PreviousValue::Any,
        "push: update remote-tracking branch",
    )?;

    Ok(operations::without_absent(json!({
        "branch": branch,
        "previous": previous,
        "current": current,
        "upToDate": up_to_date,
    })))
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

/// Buffer size for reading spooled Git HTTP responses.
const SPOOL_READ_BUFFER_BYTES: usize = 64 * 1024;

fn http_transport(
    snapshot: &Snapshot,
    job: &Job,
    url: &str,
    service: ClientService,
) -> Result<http::Transport<Client>> {
    let client = http_client(snapshot, job, url, service, false)?;
    http_transport_from_client(client, url)
}

fn http_client(
    snapshot: &Snapshot,
    job: &Job,
    url: &str,
    service: ClientService,
    cache_get: bool,
) -> Result<Client> {
    Ok(Client {
        job: job.clone(),
        url: url.to_owned(),
        service,
        authenticated: Arc::new(AtomicBool::new(false)),
        stage_dir: Arc::new(snapshot.stage_dir()?),
        spool_quota: snapshot.staged_quota()?,
        limits: snapshot.transfer(),
        cached_get: cache_get.then(|| Arc::new(Mutex::new(None))),
    })
}

fn http_transport_from_client(client: Client, url: &str) -> Result<http::Transport<Client>> {
    Ok(http::Transport::new_http(
        client,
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

type CachedGet = Arc<Mutex<Option<(String, Response)>>>;

#[derive(Clone)]
struct Client {
    job: Job,
    url: String,
    service: ClientService,
    /// Set once a `401` retry succeeds in this operation so a follow-up `POST`
    /// sends credentials on the first attempt instead of transmitting a pack twice.
    authenticated: Arc<AtomicBool>,
    /// Stage directory used only as a fallback spool if OS temp storage is unavailable.
    stage_dir: Arc<cap_std::fs::Dir>,
    /// The size limit the spooled responses count against.
    spool_quota: super::stage::StagedQuota,
    /// What every response may hold, and what it may make gix hold in memory.
    limits: Transfer,
    /// Present only when caching the validated `GET /info/refs` response once so a
    /// follow-up single-branch `prepare_fetch` reuses it without a second HTTP GET.
    cached_get: Option<CachedGet>,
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
    body: std::fs::File,
}

impl Client {
    fn response(&self, request: &mut HttpRequest) -> io::Result<Response> {
        self.job.check_cancelled().map_err(client_io_error)?;
        if request.method == "GET"
            && let Some(slot) = &self.cached_get
        {
            let mut cached = slot
                .lock()
                .map_err(|_| io_error("git: poisoned cached response"))?;
            if let Some((url, mut response)) = cached.take() {
                if same_url(&url, &request.url) {
                    response.body.seek(io::SeekFrom::Start(0))?;
                    self.job.meter.io(response.body.metadata()?.len());
                    return Ok(response);
                }
                *cached = Some((url, response));
            }
        }
        if matches!(self.service, ClientService::UploadPack { .. }) && request.method == "POST" {
            super::pack_limits::normalize_v1_upload_pack_request(&mut request.body)?;
        }
        let mut spool = self.spool_writer()?;
        // For receive-pack, GET discovery has no external side effect, so keep the fuel
        // ceiling active through pack generation and switch to forgiveness before POST.
        if matches!(self.service, ClientService::UploadPack { .. }) || request.method != "GET" {
            self.job.algorithm_fuel.before_effect();
        }
        let pre_authenticated = self.authenticated.load(Ordering::Relaxed);
        let mut response = if pre_authenticated {
            self.send_authenticated(request, &mut spool)?
        } else {
            self.wait(self.job.http.send_without_redirects_to(request, &mut spool))?
                .map_err(|error| transport_error(error, &spool, http_error))?
        };
        if !same_url(&response.final_url, &request.url) {
            return Err(client_io_error("git: redirects are unsupported"));
        }
        if response.status == 401 && !pre_authenticated {
            spool = self.spool_writer()?;
            response = self.send_authenticated(request, &mut spool)?;
            if same_url(&response.final_url, &request.url) && (200..300).contains(&response.status)
            {
                self.authenticated.store(true, Ordering::Relaxed);
            }
        }
        if !same_url(&response.final_url, &request.url) || !(200..300).contains(&response.status) {
            return Err(client_io_error(format!(
                "git: HTTPS request failed with status {}",
                response.status
            )));
        }
        let mut body = spool.file;
        // Checked from disk as a stream, then handed to gix from the start.
        body.seek(io::SeekFrom::Start(0))?;
        // Read back twice, by the check and by gix, which hashes a fetched pack whole.
        let spooled = body.metadata()?.len();
        self.job.meter.io(spooled.saturating_mul(2));
        match (&self.service, request.method.as_str()) {
            (_, "GET") => {
                super::pack_limits::validate_advertisement(
                    &mut io::BufReader::with_capacity(SPOOL_READ_BUFFER_BYTES, &mut body),
                    self.limits.pack,
                    &self.job.cancelled,
                )?;
            }
            (ClientService::ReceivePack, _) => {
                let expect_sideband =
                    super::pack_limits::receive_pack_requested_sideband(&request.body);
                super::pack_limits::validate_receive_pack_response(
                    &mut io::BufReader::with_capacity(SPOOL_READ_BUFFER_BYTES, &mut body),
                    expect_sideband,
                    self.limits.pack,
                    &self.job.cancelled,
                )?;
            }
            (ClientService::UploadPack { objects }, _) => {
                self.job.meter.hash(spooled);
                let objects = objects.to_handle_arc();
                super::pack_limits::validate_upload_pack_response(
                    &mut io::BufReader::with_capacity(SPOOL_READ_BUFFER_BYTES, &mut body),
                    self.limits.pack,
                    &|id| gix::odb::pack::Find::contains(&objects, id),
                    &self.job.meter,
                    &self.job.cancelled,
                )?;
            }
        }
        body.seek(io::SeekFrom::Start(0))?;
        self.job.check_cancelled().map_err(client_io_error)?;
        if request.method == "GET"
            && let Some(slot) = &self.cached_get
        {
            let mut cached = slot
                .lock()
                .map_err(|_| io_error("git: poisoned cached response"))?;
            *cached = Some((
                request.url.clone(),
                Response {
                    headers: response.headers.clone(),
                    body: body.try_clone()?,
                },
            ));
        }
        Ok(Response {
            headers: response.headers,
            body,
        })
    }

    /// Attaches `Basic` credentials in place (avoiding cloning `request.body`),
    /// executes the authenticated request with identical redaction on failure,
    /// and strips the credential header before returning.
    fn send_authenticated(
        &self,
        request: &mut HttpRequest,
        spool: &mut SpoolWriter,
    ) -> io::Result<crate::stdlib::http::transport::HttpResponse> {
        let username = self.job.config.username.as_deref().ok_or_else(|| {
            client_io_error("git: configure git.username for authenticated access")
        })?;
        let token = self
            .wait(self.job.secrets.get("GIT_TOKEN"))?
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
        let result = (|| {
            self.job.check_cancelled().map_err(client_io_error)?;
            self.wait(self.job.http.send_without_redirects_to(request, spool))?
                .map_err(|error| {
                    transport_error(error, spool, |error| match error {
                        HttpError::Internal(_) => http_error(error),
                        _ => client_io_error("git: authenticated request failed"),
                    })
                })
        })();
        request
            .headers
            .retain(|(name, _)| !name.eq_ignore_ascii_case("authorization"));
        result
    }

    /// A new file in the spool, for one response's body. Prefers local OS
    /// temp storage (avoiding network-mount amplification on hosted volumes)
    /// and falls back to the stage directory if OS temp storage is unavailable.
    fn spool_writer(&self) -> io::Result<SpoolWriter> {
        let file = if let Ok(file) = tempfile::tempfile() {
            file
        } else {
            match self.stage_dir.create_dir("spool") {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
            let spool_dir = self.stage_dir.open_dir("spool")?;
            let name = format!("response-{}", uuid::Uuid::new_v4());
            spool_dir
                .open_with(
                    &name,
                    cap_std::fs::OpenOptions::new()
                        .read(true)
                        .write(true)
                        .create_new(true),
                )?
                .into_std()
        };
        Ok(SpoolWriter {
            file,
            job: self.job.clone(),
            max_transfer_bytes: self.limits.max_transfer_bytes,
            quota: self.spool_quota.clone(),
            refusal: None,
        })
    }

    fn wait<T>(&self, future: impl std::future::Future<Output = T>) -> io::Result<T> {
        self.job
            .runtime
            .block_on(wait_for_provider(&self.job.cancelled, future))
    }

    fn pending(
        &self,
        method: &str,
        url: &str,
        headers: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> io::Result<Arc<Mutex<Pending>>> {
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
            .into_iter()
            .map(|header| {
                let (name, value) = header
                    .as_ref()
                    .split_once(':')
                    .ok_or_else(|| io_error("git: malformed header"))?;
                if name.eq_ignore_ascii_case("authorization") {
                    return Err(io_error("git: unexpected credential header"));
                }
                Ok((name.to_owned(), value.trim().to_owned()))
            })
            .collect::<io::Result<Vec<_>>>()?;
        Ok(Arc::new(Mutex::new(Pending {
            client: self.clone(),
            request: HttpRequest {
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
            },
            response: None,
            body_closed: method == "GET",
        })))
    }
}

async fn wait_for_provider<T>(
    cancelled: &std::sync::atomic::AtomicBool,
    future: impl std::future::Future<Output = T>,
) -> io::Result<T> {
    tokio::pin!(future);
    loop {
        check_wait(cancelled)?;
        // Caller cancellation drops only its JoinHandle. Poll the shared flag
        // so stalled providers release the worker's VFS and reservation.
        tokio::select! {
            output = &mut future => {
                check_wait(cancelled)?;
                return Ok(output);
            }
            _ = tokio::time::sleep(std::time::Duration::from_millis(10)) => {}
        }
    }
}

fn check_wait(cancelled: &std::sync::atomic::AtomicBool) -> io::Result<()> {
    if cancelled.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(client_io_error("git: operation cancelled"));
    }
    Ok(())
}

/// A response body being written to the spool, counted against the transfer
/// limit as it arrives.
struct SpoolWriter {
    file: std::fs::File,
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
        let total = self
            .job
            .transferred
            .fetch_add(bytes.len() as u64, std::sync::atomic::Ordering::Relaxed);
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

struct Pending {
    client: Client,
    request: HttpRequest,
    response: Option<Response>,
    body_closed: bool,
}

pub struct ResponseReader {
    pending: Arc<Mutex<Pending>>,
    reader: Option<Box<dyn BufRead + Send>>,
    headers: bool,
}
impl ResponseReader {
    fn reader(&mut self) -> io::Result<&mut Box<dyn BufRead + Send>> {
        if self.reader.is_none() {
            let mut pending = self
                .pending
                .lock()
                .map_err(|_| io_error("git: poisoned response"))?;
            if !pending.body_closed {
                return Err(io_error("git: request body is still open"));
            }
            if pending.response.is_none() {
                let client = pending.client.clone();
                pending.response = Some(client.response(&mut pending.request)?);
            }
            let response = pending
                .response
                .as_mut()
                .ok_or_else(|| io_error("git: missing response"))?;
            let reader: Box<dyn BufRead + Send> = if self.headers {
                Box::new(Cursor::new(
                    response
                        .headers
                        .iter()
                        .map(|(k, v)| format!("{k}: {v}\r\n"))
                        .collect::<String>()
                        .into_bytes(),
                ))
            } else {
                Box::new(io::BufReader::with_capacity(
                    SPOOL_READ_BUFFER_BYTES,
                    response.body.try_clone()?,
                ))
            };
            self.reader = Some(reader);
        }
        self.reader
            .as_mut()
            .ok_or_else(|| io_error("git: response unavailable"))
    }
}
impl Read for ResponseReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        self.reader()?.read(out)
    }
}
impl BufRead for ResponseReader {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        self.reader()?.fill_buf()
    }
    fn consume(&mut self, amount: usize) {
        if let Some(reader) = &mut self.reader {
            reader.consume(amount);
        }
    }
}

pub struct RequestWriter(Arc<Mutex<Pending>>);
impl Write for RequestWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut pending = self
            .0
            .lock()
            .map_err(|_| io_error("git: poisoned request"))?;
        if pending.request.body.len().saturating_add(bytes.len())
            > pending.client.job.max_bytes as usize
        {
            return Err(client_io_error("git: request exceeds transfer limit"));
        }
        pending.request.body.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl Drop for RequestWriter {
    fn drop(&mut self) {
        if let Ok(mut pending) = self.0.lock() {
            pending.body_closed = true;
        }
    }
}

impl http::Http for Client {
    type Headers = ResponseReader;
    type ResponseBody = ResponseReader;
    type PostBody = RequestWriter;
    fn get(
        &mut self,
        url: &str,
        _base: &str,
        headers: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> gix::Result<http::GetResponse<Self::Headers, Self::ResponseBody>> {
        let pending = self.pending("GET", url, headers).map_err(gix::Exn::new)?;
        Ok(http::GetResponse {
            headers: ResponseReader {
                pending: pending.clone(),
                reader: None,
                headers: true,
            },
            body: ResponseReader {
                pending,
                reader: None,
                headers: false,
            },
        })
    }
    fn post(
        &mut self,
        url: &str,
        _base: &str,
        headers: impl IntoIterator<Item = impl AsRef<str>>,
        _kind: http::PostBodyDataKind,
    ) -> gix::Result<http::PostResponse<Self::Headers, Self::ResponseBody, Self::PostBody>> {
        let pending = self.pending("POST", url, headers).map_err(gix::Exn::new)?;
        Ok(http::PostResponse {
            post_body: RequestWriter(pending.clone()),
            headers: ResponseReader {
                pending: pending.clone(),
                reader: None,
                headers: true,
            },
            body: ResponseReader {
                pending,
                reader: None,
                headers: false,
            },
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
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<Option<String>, String>> + Send + 'a>,
        > {
            Box::pin(async move {
                if self.stall == Stall::Secret {
                    self.stall().await;
                }
                if self.stall == Stall::CancelWithToken {
                    self.cancelled.store(true, Ordering::Relaxed);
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
            stage_dir: Arc::new(spool_dir),
            spool_quota: Default::default(),
            limits: Transfer {
                max_transfer_bytes: 4096,
                pack: crate::stdlib::git::pack_limits::Limits {
                    max_records: 16,
                    max_object_bytes: 4096,
                    max_chain_bytes: 4096,
                },
            },
            cached_get: None,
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
                runtime: tokio::runtime::Handle::current(),
                cancelled: providers.cancelled.clone(),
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

    fn response_worker(providers: Arc<Providers>) -> tokio::task::JoinHandle<io::Result<Response>> {
        let client = client(providers);
        tokio::task::spawn_blocking(move || {
            let pending = client
                .pending(
                    "GET",
                    "https://example.com/repo/info/refs?service=git-upload-pack",
                    Vec::<String>::new(),
                )
                .unwrap();
            let mut request = pending.lock().unwrap().request.clone();
            client.response(&mut request)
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
                started: tokio::sync::Notify::new(),
                dropped: AtomicBool::new(false),
                requests: AtomicU64::new(0),
            });
            let worker = response_worker(providers.clone());
            tokio::time::timeout(
                std::time::Duration::from_secs(2),
                providers.started.notified(),
            )
            .await
            .unwrap();
            providers.cancelled.store(true, Ordering::Relaxed);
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
            started: tokio::sync::Notify::new(),
            dropped: AtomicBool::new(false),
            requests: AtomicU64::new(0),
        });
        let error = response_worker(providers.clone())
            .await
            .unwrap()
            .unwrap_err();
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
    async fn pending_request_sets_unbounded_http_timeout() {
        let providers = Arc::new(Providers {
            stall: Stall::InitialRequest,
            cancelled: Arc::new(AtomicBool::new(false)),
            started: tokio::sync::Notify::new(),
            dropped: AtomicBool::new(false),
            requests: AtomicU64::new(0),
        });
        let client = client(providers);
        let pending = client
            .pending(
                "GET",
                "https://example.com/repo/info/refs?service=git-upload-pack",
                Vec::<String>::new(),
            )
            .unwrap();
        assert_eq!(pending.lock().unwrap().request.timeout_ms, 0);
    }
}
