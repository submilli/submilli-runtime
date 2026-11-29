//! Async repository preparation and lock acquisition; blocking filesystem and
//! `gix` work offloads through the job's injectable `BlockingPool` while lock
//! and network waits remain natively asynchronous.
use super::{Job, location::Location, lock::RepositoryLock, operations, storage, transport};

use crate::runtime::fs::{ContainError, check_repository_clear_of_mounts};
use crate::runtime::host::permission_denied_read_only;
use crate::runtime::vfs::Access;
use cap_std::fs::Dir;
use serde_json::{Value, json};
use std::sync::Arc;
use wasmtime::{Result, bail};

pub(super) async fn open_repository(
    vfs: &crate::runtime::Vfs,
    job: &Job,
) -> Result<storage::Snapshot> {
    let vfs_clone = vfs.clone();
    let job_locate = job.clone();
    let (location, placement) = job
        .run_blocking(move || {
            let (root, relative, placement) = locate_repository(&vfs_clone, &job_locate)?;
            reject_symlink_components(&root, &relative)?;
            let location = open_directory(&root, &relative, &placement)?;
            Ok((location, placement))
        })
        .await?;
    let lock =
        RepositoryLock::acquire(location.identity, &job.cancelled, &job.cancel_notify).await?;
    let job_open = job.clone();
    let snapshot = job
        .run_blocking(move || {
            let mut snapshot =
                storage::Snapshot::open(&location, lock, opening(&job_open, &placement), false)?;
            snapshot.algorithm_fuel = Arc::clone(&job_open.algorithm_fuel);
            snapshot.history_cache = job_open.history_cache.clone();
            Ok(snapshot)
        })
        .await?;
    job.attach_hold(snapshot.hold_weak());
    Ok(snapshot)
}

pub(super) async fn open_repository_for_write(
    vfs: &crate::runtime::Vfs,
    job: &Job,
) -> Result<storage::Snapshot> {
    let vfs_clone = vfs.clone();
    let job_locate = job.clone();
    let (location, placement) = job
        .run_blocking(move || {
            let (root, relative, placement) = locate_repository(&vfs_clone, &job_locate)?;
            refuse_read_only_repository(&job_locate, &job_locate.op, &placement)?;
            reject_symlink_components(&root, &relative)?;
            let location = open_directory(&root, &relative, &placement)?;
            storage::reject_in_progress(&location.dir)?;
            Ok((location, placement))
        })
        .await?;
    let lock =
        RepositoryLock::acquire(location.identity, &job.cancelled, &job.cancel_notify).await?;
    let job_open = job.clone();
    let snapshot = job
        .run_blocking(move || {
            let mut snapshot =
                storage::Snapshot::open(&location, lock, opening(&job_open, &placement), true)?;
            snapshot.algorithm_fuel = Arc::clone(&job_open.algorithm_fuel);
            snapshot.history_cache = job_open.history_cache.clone();
            Ok(snapshot)
        })
        .await?;
    job.attach_hold(snapshot.hold_weak());
    Ok(snapshot)
}

pub(super) async fn create_repository(
    vfs: &crate::runtime::Vfs,
    job: &Job,
    branch: &str,
) -> Result<storage::Snapshot> {
    let vfs_clone = vfs.clone();
    let job_locate = job.clone();
    let (location, placement) = job
        .run_blocking(move || {
            let (root, relative, placement) = locate_repository(&vfs_clone, &job_locate)?;
            refuse_read_only_repository(&job_locate, &job_locate.op, &placement)?;
            job_locate.algorithm_fuel.before_effect();
            reject_symlink_components(&root, &relative)?;
            root.create_dir_all(&relative)?;
            let location = open_directory(&root, &relative, &placement)?;
            Ok((location, placement))
        })
        .await?;
    initialize_repository(location, placement, job, branch).await
}

pub(super) async fn create_clone_repository(
    vfs: &crate::runtime::Vfs,
    job: &Job,
    branch: &str,
) -> Result<storage::Snapshot> {
    let vfs_clone = vfs.clone();
    let job_locate = job.clone();
    let (location, placement) = job
        .run_blocking(move || {
            let (root, relative, placement) = locate_repository(&vfs_clone, &job_locate)?;
            refuse_read_only_repository(&job_locate, &job_locate.op, &placement)?;
            job_locate.algorithm_fuel.before_effect();
            reject_symlink_components(&root, &relative)?;
            root.create_dir_all(&relative)?;
            let location = open_directory(&root, &relative, &placement)?;
            if location.dir.entries()?.next().is_some() {
                bail!("git.clone: destination must be empty");
            }
            Ok((location, placement))
        })
        .await?;
    initialize_repository(location, placement, job, branch).await
}

async fn initialize_repository(
    location: Location,
    placement: crate::runtime::vfs::Placement,
    job: &Job,
    branch: &str,
) -> Result<storage::Snapshot> {
    let lock =
        RepositoryLock::acquire(location.identity, &job.cancelled, &job.cancel_notify).await?;
    let job_init = job.clone();
    let branch = if branch.is_empty() {
        "main".to_owned()
    } else {
        branch.to_owned()
    };
    let snapshot = job
        .run_blocking(move || {
            let mut snapshot =
                storage::Snapshot::init(&location, lock, &branch, opening(&job_init, &placement))?;
            snapshot.algorithm_fuel = Arc::clone(&job_init.algorithm_fuel);
            snapshot.history_cache = job_init.history_cache.clone();
            Ok(snapshot)
        })
        .await?;
    job.attach_hold(snapshot.hold_weak());
    Ok(snapshot)
}

fn opening(job: &Job, placement: &crate::runtime::vfs::Placement) -> storage::Opening {
    storage::Opening {
        cancelled: job.cancelled.clone(),
        max_bytes: job.max_bytes,
        quota: placement.quota().cloned(),
        meter: Arc::clone(&job.meter),
        blocking_executor: job.blocking_executor(),
    }
}

/// The volume holding the repository at `job.path`, the repository's path within
/// it, and the volume's placement. A repository that overlaps a mount point — one
/// below it, or reaching into it through an alias — is refused; see
/// [`check_repository_clear_of_mounts`].
fn locate_repository(
    vfs: &crate::runtime::Vfs,
    job: &Job,
) -> Result<(Arc<Dir>, std::path::PathBuf, crate::runtime::vfs::Placement)> {
    let relative = std::path::Path::new(job.path.trim_start_matches('/'));
    let relative = if relative.as_os_str().is_empty() {
        std::path::Path::new(".")
    } else {
        relative
    };
    let (root, relative, placement) = vfs
        .locate(relative)
        .ok_or_else(|| wasmtime::Error::msg("git: VFS is disabled"))?;
    match check_repository_clear_of_mounts(&root, &relative, &placement) {
        Ok(()) => {}
        Err(ContainError::MountPoint(mount)) => bail!(
            "git: repository {} overlaps the mount point {mount}; use a directory that \
             holds no mount point, and spell a path inside the mount exactly as {mount}/…",
            job.path
        ),
        Err(err) => bail!("git: repository {}: {err}", job.path),
    }
    Ok((root, relative, placement))
}

/// Refuse a change to a repository in a volume mounted read-only.
fn refuse_read_only_repository(
    job: &Job,
    op: &str,
    placement: &crate::runtime::vfs::Placement,
) -> Result<()> {
    if placement.access() == Access::ReadWrite {
        return Ok(());
    }
    Err(permission_denied_read_only(
        &job.caller,
        format!("git.{op}"),
        format!(
            "repository {} is in the volume mounted read-only at {}",
            job.path,
            placement.mount_point()
        ),
    ))
}

pub(super) fn requested_branch<'a>(options: &'a Value, default: &'a str) -> Result<&'a str> {
    validate_branch_options(options)?;
    Ok(options
        .get("branch")
        .and_then(Value::as_str)
        .unwrap_or(default))
}

pub(super) fn validate_branch_options(options: &Value) -> Result<()> {
    if let Some(branch) = options.get("branch").and_then(Value::as_str) {
        storage::validate_branch(branch)?;
    }
    Ok(())
}

fn reject_symlink_components(root: &Dir, relative: &std::path::Path) -> Result<()> {
    let mut prefix = std::path::PathBuf::new();
    for component in relative.components() {
        prefix.push(component);
        match root.symlink_metadata(&prefix) {
            Ok(meta) if meta.file_type().is_symlink() => {
                bail!("git: repository path contains a symlink")
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn open_directory(
    root: &Dir,
    relative: &std::path::Path,
    placement: &crate::runtime::vfs::Placement,
) -> Result<Location> {
    let canonical = root.canonicalize(relative)?;
    if canonical != relative
        && !(relative == std::path::Path::new(".") && canonical.as_os_str().is_empty())
    {
        bail!("git: repository paths must not contain symlinks; use the canonical VFS path");
    }
    let dir = Arc::new(root.open_dir(relative)?);
    Location::new(dir, placement, relative)
}

pub(super) async fn clone_repository(
    mut snapshot: storage::Snapshot,
    job: &Job,
    url: &str,
    branch: &str,
    depth: super::FetchDepth,
) -> Result<storage::Snapshot> {
    operations::add_remote(&mut snapshot, "origin", url)?;
    let depth = match depth {
        super::FetchDepth::Default => super::FetchDepth::Shallow(super::DEFAULT_SHALLOW_DEPTH),
        explicit => explicit,
    };
    let (snapshot, fetched) = transport::fetch(snapshot, job, "origin", branch, depth).await?;
    let branch = if branch.is_empty() {
        fetched.default_branch.ok_or_else(|| {
            wasmtime::Error::msg(
                "git.clone: remote HEAD does not identify a branch; specify options.branch",
            )
        })?
    } else {
        branch.to_owned()
    };
    job.check(
        "git.clone",
        json!({"path":job.path,"remote":transport::canonical_url(url)?,"remoteName":"origin","branch":branch}),
    )?;
    job.run_blocking(move || {
        let next = operations::resolve_tree(&snapshot, &format!("refs/remotes/origin/{branch}"))?;
        operations::replace_worktree(&snapshot, &next)?;
        operations::create_branch(&snapshot, &branch, &format!("refs/remotes/origin/{branch}"))?;
        snapshot.write_head(&branch)?;
        Ok(snapshot)
    })
    .await
}

#[cfg(test)]
pub(super) async fn run(
    vfs: &crate::runtime::Vfs,
    job: &Job,
    op: &str,
    args: &[Value],
) -> Result<()> {
    let text = |index| operations::text_arg(args, index).map(str::to_owned);
    let vfs = vfs.clone();
    let job = job.clone();
    match op {
        "open" => super::open(vfs, job, ()).await,
        "init" => super::init(vfs, job, args.last().cloned().unwrap_or(Value::Null)).await,
        "clone" => {
            super::clone_repository(
                vfs,
                job,
                super::CloneArguments {
                    url: text(0)?,
                    options: args.last().cloned().unwrap_or(Value::Null),
                },
            )
            .await
        }
        "status" => super::status(vfs, job, ()).await.map(|_| ()),
        "branches" => super::branches(vfs, job, ()).await.map(|_| ()),
        "remotes" => super::remotes(vfs, job, ()).await.map(|_| ()),
        "log" => super::log(vfs, job, args.first().cloned().unwrap_or(Value::Null))
            .await
            .map(|_| ()),
        "diff" => super::diff(vfs, job, args.first().cloned().unwrap_or(Value::Null))
            .await
            .map(|_| ()),
        "ls" => super::ls(
            vfs,
            job,
            super::ListArguments {
                revision: text(0)?,
                path: args.get(1).and_then(Value::as_str).unwrap_or("").to_owned(),
            },
        )
        .await
        .map(|_| ()),
        "show" => super::show(
            vfs,
            job,
            super::ShowArguments {
                revision: text(0)?,
                path: text(1)?,
            },
        )
        .await
        .map(|_| ()),
        "add" => {
            let paths = args.first().ok_or_else(|| {
                crate::runtime::host::fatal_host_error("git.add worker is missing decoded paths")
            })?;
            super::add(vfs, job, serde_json::from_value(paths.clone())?).await
        }
        "commit" => super::commit(
            vfs,
            job,
            super::CommitArguments {
                message: text(0)?,
                allow_empty: super::allow_empty(args.get(1).unwrap_or(&Value::Null))?,
            },
        )
        .await
        .map(|_| ()),
        "createBranch" => {
            super::create_branch(
                vfs,
                job,
                super::BranchArguments {
                    name: text(0)?,
                    start: text(1)?,
                },
            )
            .await
        }
        "switchBranch" => super::switch_branch(vfs, job, text(0)?).await,
        "addRemote" => {
            super::add_remote(
                vfs,
                job,
                super::RemoteArguments {
                    name: text(0)?,
                    url: text(1)?,
                },
            )
            .await
        }
        "setRemoteUrl" => {
            super::set_remote_url(
                vfs,
                job,
                super::RemoteArguments {
                    name: text(0)?,
                    url: text(1)?,
                },
            )
            .await
        }
        "fetch" => super::fetch(
            vfs,
            job,
            super::FetchArguments {
                remote: text(0)?,
                branch: text(1)?,
                depth: super::fetch_depth("fetch", args.get(2).unwrap_or(&Value::Null))?,
            },
        )
        .await
        .map(|_| ()),
        "pull" => super::pull(
            vfs,
            job,
            super::FetchArguments {
                remote: text(0)?,
                branch: text(1)?,
                depth: super::fetch_depth("pull", args.get(2).unwrap_or(&Value::Null))?,
            },
        )
        .await
        .map(|_| ()),
        "push" => super::push(
            vfs,
            job,
            super::PushArguments {
                remote: text(0)?,
                branch: text(1)?,
            },
        )
        .await
        .map(|_| ()),
        _ => panic!("unknown test operation {op}"),
    }
}
