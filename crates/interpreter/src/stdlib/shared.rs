//! Helpers shared across stdlib libraries.

use crate::runtime::approvals::{self, ApprovalRequest, Unasked};
use crate::runtime::decision::{
    CallOrigin, CallSite, CallTicket, EntryPath, PackageLine, SourceLine,
};
use crate::runtime::fs::{ContainError, ContentPath, LinkPath, resolve_content, resolve_link};
use crate::runtime::fuel;
use crate::runtime::host::{
    permission_denied, permission_denied_invariant, permission_denied_read_only,
    quota_exceeded_error, write_boxed_number_struct,
};
use crate::runtime::metrics::MetricsSink;
use crate::runtime::security::{AuditDecision, CheckOutcome, SecurityCheck};
use crate::runtime::vfs::{Access, Placement};
use crate::runtime::{QuotaExceeded, StoreData};

/// The package whose code is executing, read off the innermost wasm frame's owning module.
///
/// This answers "whose code is running", which is the question a capability check needs —
/// not "whose export did we last enter", which is what a shadow stack records. The two
/// diverge whenever a package invokes caller-supplied code: a vtable-dispatched `toJson`, a
/// closure passed across a package boundary.
///
/// Fails closed on both ways the principal can come back unknown, and neither may fall back
/// to a permissive default:
///
/// - **No frames.** No wasm is executing, so this is an embedder-driven call with no guest
///   principal to speak of.
/// - **Frames, but the innermost module has no name.** A module this compiler produced always
///   carries one. One that does not is not a principal we can name.
///
/// Attribution visits the innermost module directly, independently of the
/// diagnostic backtrace setting, without capturing or symbolizing outer frames.
pub(crate) fn running_package(
    store: &impl wasmtime::AsContext<Data = StoreData>,
) -> Result<String, PrincipalError> {
    let mut principal = None;
    wasmtime::WasmBacktrace::visit_modules(store, |module| {
        principal = Some(match module.name() {
            Some(name) => {
                owned_principal(crate::functions::principal_for_module_name(name))
                    .map_err(PrincipalError::Internal)
            }
            None => Err(PrincipalError::Unknown(UnknownPrincipal {
                label: "<unnamed module>",
                reason: "the running module declares no package name, so its caller cannot be identified",
            })),
        });
        std::ops::ControlFlow::Break(())
    }).map_err(|error| PrincipalError::Internal(crate::runtime::host::fatal_host_error(error)))?;
    principal.unwrap_or_else(|| {
        Err(PrincipalError::Unknown(UnknownPrincipal {
            label: "<no wasm frame>",
            reason: "no wasm frame is executing, so the call has no caller to attribute it to",
        }))
    })
}

pub(crate) fn owned_principal(name: &str) -> wasmtime::Result<String> {
    let mut result = String::new();
    result
        .try_reserve_exact(name.len())
        .map_err(crate::runtime::host::fatal_host_error)?;
    result.push_str(name);
    Ok(result)
}

pub(crate) enum PrincipalError {
    Unknown(UnknownPrincipal),
    Internal(wasmtime::Error),
}
impl PrincipalError {
    pub fn into_denial(self, capability: &str) -> wasmtime::Error {
        match self {
            Self::Unknown(unknown) => {
                permission_denied_invariant(unknown.label, capability, unknown.reason)
            }
            Self::Internal(error) => error,
        }
    }

    pub fn label_or_error(self) -> wasmtime::Result<String> {
        match self {
            Self::Unknown(unknown) => owned_principal(unknown.label),
            Self::Internal(error) => Err(error),
        }
    }
}

/// An unknown principal label cannot collide with an actual package name.
pub(crate) struct UnknownPrincipal {
    pub label: &'static str,
    pub reason: &'static str,
}

/// Call at the top of each gated host fn body — after argument parsing,
/// before any I/O. Attributes the call to whoever's code is running, via
/// [`running_package`]. A denial surfaces to the guest as a catchable
/// `PermissionDeniedError`.
///
/// A capability the catalog marks `main_denial` is refused to `main` here,
/// ahead of the policy. `submilli:security#check` does not route through this
/// function, so the invariant does not extend to it; that path attributes to
/// the caller and would deny anyway.
pub fn check_security(
    store: impl wasmtime::AsContextMut<Data = StoreData>,
    capability: &str,
    context: serde_json::Value,
) -> wasmtime::Result<()> {
    check_security_call(store, capability, context).map(|_| ())
}

/// [`check_security`], returning the recorder's ticket for the call when one is installed,
/// for host functions whose later decisions (redirect hops) belong to the same call.
///
/// It cannot wait, so a call the policy asks about is refused as a policy denial. A gate
/// that can wait for the approver uses [`check_and_approve_call`].
pub(crate) fn check_security_call(
    mut store: impl wasmtime::AsContextMut<Data = StoreData>,
    capability: &str,
    context: serde_json::Value,
) -> wasmtime::Result<Option<CallTicket>> {
    let (caller, ticket) = enter_gate(&mut store, capability, &context)?;
    let data = store.as_context().data();
    authorize_capability(
        &caller,
        data.security_check.as_ref(),
        data.metrics.as_ref(),
        capability,
        &context,
        data.vfs.cwd(),
        CallSite::new(ticket, EntryPath::GatedOp),
    )?;
    Ok(ticket)
}

/// [`check_security_call`] for a gate that can wait: a call the policy asks about waits
/// for its approver's decision, as an effect of its own ahead of the operation's.
pub(crate) async fn check_and_approve_call(
    caller: &mut wasmtime::Caller<'_, StoreData>,
    capability: &str,
    context: serde_json::Value,
) -> wasmtime::Result<Option<CallTicket>> {
    check_and_approve_call_refusing_main(caller, capability, context, None)
        .await
        .map(|(_, ticket)| ticket)
}

/// [`check_and_approve_call`], also refusing `main` ahead of the policy when
/// `main_refusal` gives a reason: for a use of a capability `main` may otherwise be
/// granted (a sensitive `human.ask`). Returns the principal the call was attributed to.
pub(crate) async fn check_and_approve_call_refusing_main(
    caller: &mut wasmtime::Caller<'_, StoreData>,
    capability: &str,
    context: serde_json::Value,
    main_refusal: Option<&'static str>,
) -> wasmtime::Result<(String, Option<CallTicket>)> {
    let (principal, ticket) = enter_gate(&mut *caller, capability, &context)?;
    let site = CallSite::new(ticket, EntryPath::GatedOp);
    let checked = {
        let data = caller.data();
        authorize_or_ask(
            &principal,
            data.security_check.as_ref(),
            capability,
            &context,
            data.vfs.cwd(),
            site,
            main_refusal,
        )?
    };
    if let Checked::Ask(request) = checked {
        approvals::ask(caller, request, site).await?;
    }
    Ok((principal, ticket))
}

/// The check a listing makes for one candidate, the check its use would make,
/// without waiting. A candidate the policy asks about is kept, and not audited, when
/// this run can ask its approver, since using it asks. Otherwise it is refused as a
/// policy denial, as its use would be.
pub(crate) fn check_candidate(
    mut store: impl wasmtime::AsContextMut<Data = StoreData>,
    capability: &str,
    context: serde_json::Value,
) -> wasmtime::Result<()> {
    let (caller, ticket) = enter_gate(&mut store, capability, &context)?;
    let site = CallSite::new(ticket, EntryPath::GatedOp);
    let data = store.as_context().data();
    let security_check = data.security_check.as_ref();
    match authorize_or_ask(
        &caller,
        security_check,
        capability,
        &context,
        data.vfs.cwd(),
        site,
        None,
    )? {
        Checked::Allowed => Ok(()),
        Checked::Ask(_) if data.approval_provider.is_some() => Ok(()),
        // Filtered out, not refused: no call was made, so nothing is reported.
        Checked::Ask(request) => {
            let denial = approvals::deny_unasked(&request, security_check, site);
            Err(permission_denied(
                request.caller,
                request.capability,
                denial,
            ))
        }
    }
}

/// The gate's entry: its flat charge, the caller's attribution, and the recorder's call.
fn enter_gate(
    mut store: impl wasmtime::AsContextMut<Data = StoreData>,
    capability: &str,
    context: &serde_json::Value,
) -> wasmtime::Result<(String, Option<CallTicket>)> {
    // Direct caller attribution and the policy check have one flat gate charge.
    fuel::charge_host_fuel(&mut store, fuel::GATE)?;
    let caller = running_package(&store).map_err(|error| {
        if let PrincipalError::Unknown(ref unknown) = error {
            audit_entry_denial(
                &store,
                unknown.label,
                capability,
                context,
                "invariant",
                unknown.reason,
            );
        }
        error.into_denial(capability)
    })?;
    // Uncharged on purpose; see `DecisionLogConfig::max_line_capture_frames`.
    let ticket = begin_recorded_call(&store, &caller, capability);
    Ok((caller, ticket))
}

/// Begins the recorder's call for a host function at its entry, with where in the
/// submitted program, and in a package, it came from. `None` when no recorder is installed.
pub(crate) fn begin_recorded_call(
    store: &impl wasmtime::AsContext<Data = StoreData>,
    caller: &str,
    capability: &str,
) -> Option<CallTicket> {
    let recorder = store.as_context().data().security_check.recorder()?;
    Some(recorder.begin_call(caller, capability, call_origin(store)))
}

/// Begins the recorder's call for a host operation whose policy gates, if any, run
/// separately. `Ok(None)` when no recorder is installed, so unrecorded runs do no
/// attribution or backtrace work; fatal principal-attribution errors terminate execution.
pub(crate) fn begin_operation_call(
    store: &impl wasmtime::AsContext<Data = StoreData>,
    capability: &str,
) -> wasmtime::Result<Option<CallTicket>> {
    let Some(recorder) = store.as_context().data().security_check.recorder() else {
        return Ok(None);
    };
    let caller = running_package(store).or_else(PrincipalError::label_or_error)?;
    let origin = if recorder.wants_operation_line() {
        capture_origin(store, recorder)
    } else {
        CallOrigin::default()
    };
    Ok(Some(recorder.begin_operation(&caller, capability, origin)))
}

/// Where the running call came from: the line in the submitted program, and the line
/// inside a package when the program reached the call through one. Each is `None` when
/// its lookup fails.
///
/// Walks a full backtrace, which costs more than [`running_package`]'s module visit, so
/// it runs only while a recorder is installed and still wants lines, uncharged to guest
/// fuel (see `DecisionLogConfig::max_line_capture_frames`). The program's line is its own
/// call into the package; the package's line is the innermost frame of package code.
pub(crate) fn call_origin(store: &impl wasmtime::AsContext<Data = StoreData>) -> CallOrigin {
    let Some(recorder) = store.as_context().data().security_check.recorder() else {
        return CallOrigin::default();
    };
    if !recorder.wants_line() {
        return CallOrigin::default();
    }
    capture_origin(store, recorder)
}

pub(crate) fn capture_origin(
    store: &impl wasmtime::AsContext<Data = StoreData>,
    recorder: &dyn crate::runtime::decision::DecisionRecorder,
) -> CallOrigin {
    let backtrace = wasmtime::WasmBacktrace::force_capture(store);
    recorder.note_line_capture(backtrace.frames().len());
    let frames = backtrace.frames();
    let program = frames
        .iter()
        .position(|frame| frame.module().name() == Some(crate::mangle::USER_PACKAGE))
        .or_else(|| {
            frames.iter().position(|frame| {
                frame
                    .module()
                    .name()
                    .is_some_and(crate::functions::is_functions_module_name)
            })
        });
    let line = program.and_then(|at| {
        let symbol = frames[at].symbols().first()?;
        Some(SourceLine {
            line: symbol.line()?,
            column: symbol.column(),
        })
    });
    // Frames inside the program's call: a package's frames carry its name on their path.
    let package = frames[..program.unwrap_or(frames.len())]
        .iter()
        .find_map(package_line);
    CallOrigin { line, package }
}

/// The package line a frame is at, when it is package code with a known line.
fn package_line(frame: &wasmtime::FrameInfo) -> Option<PackageLine> {
    let package = frame.module().name()?;
    if crate::functions::is_functions_module_name(package) {
        return None;
    }
    let symbol = frame.symbols().first()?;
    let module = symbol.file()?.strip_prefix(package)?.strip_prefix('/')?;
    Some(PackageLine {
        package: package.to_owned(),
        module: module.to_owned(),
        function: symbol.name().map(ToString::to_string),
        line: symbol.line()?,
        column: symbol.column(),
    })
}

/// Marks the latest recorded decision as a denial this host function swallowed to filter a
/// listing. A no-op without a recorder.
pub(crate) fn mark_filtered(store: &impl wasmtime::AsContext<Data = StoreData>) {
    if let Some(recorder) = store.as_context().data().security_check.recorder() {
        recorder.mark_last_filtered();
    }
}

/// [`check_security`] for a caller resolved earlier, such as the principal of a
/// request whose redirect hops are checked after the host fn has suspended. A call
/// the policy asks about is refused, and reported to `metrics`: this check cannot wait.
pub(crate) fn authorize_capability(
    caller: &str,
    security_check: &dyn SecurityCheck,
    metrics: &dyn MetricsSink,
    capability: &str,
    context: &serde_json::Value,
    cwd: &str,
    site: CallSite,
) -> wasmtime::Result<()> {
    match authorize_or_ask(caller, security_check, capability, context, cwd, site, None)? {
        Checked::Allowed => Ok(()),
        Checked::Ask(request) => Err(approvals::refuse(
            request,
            Unasked::CannotWait,
            security_check,
            metrics,
            site,
        )),
    }
}

/// [`authorize_capability`], handing back a call the policy asks about instead of
/// refusing it. `main_refusal` refuses `main` for this use even where the capability's
/// own catalog entry would not (a sensitive `human.ask`).
fn authorize_or_ask(
    caller: &str,
    security_check: &dyn SecurityCheck,
    capability: &str,
    context: &serde_json::Value,
    cwd: &str,
    site: CallSite,
    main_refusal: Option<&'static str>,
) -> wasmtime::Result<Checked> {
    // The ordering is the invariant. This must precede both the delegation
    // below and any work the host fn does after we return — a reorder that
    // consults the policy first makes the refusal conditional on a policy
    // existing, and the default check allows everything.
    if caller == crate::mangle::USER_PACKAGE
        && let Some(reason) = main_refusal.or_else(|| {
            crate::stdlib::capabilities::find_any(capability).and_then(|entry| entry.main_denial)
        })
    {
        audit_denial_at(
            security_check,
            caller,
            capability,
            context,
            "invariant",
            reason,
            site,
        );
        return Err(permission_denied_invariant(caller, capability, reason));
    }
    check_or_ask(security_check, caller, capability, context, cwd, site)
        .map_err(|reason| permission_denied(caller, capability, reason))
}

/// A policy check's answer short of a denial.
pub(crate) enum Checked {
    Allowed,
    /// The policy asks an approver; nothing is audited until they decide.
    Ask(ApprovalRequest),
}

/// Asks the policy whether `caller` may use `capability`, and audits its answer with the
/// recorder's explanation. A denial returns the policy's reason. It cannot wait, so a
/// call the policy asks about is refused, and reported to `metrics`.
pub(crate) fn check_and_audit(
    security_check: &dyn SecurityCheck,
    metrics: &dyn MetricsSink,
    caller: &str,
    capability: &str,
    context: &serde_json::Value,
    cwd: &str,
    site: CallSite,
) -> Result<(), String> {
    match check_or_ask(security_check, caller, capability, context, cwd, site)? {
        Checked::Allowed => Ok(()),
        Checked::Ask(request) => {
            request.report_unasked(Unasked::CannotWait, None, metrics);
            Err(approvals::deny_unasked(&request, security_check, site))
        }
    }
}

/// [`check_and_audit`], handing back a call the policy asks about. Its request carries
/// the context as the policy tested it.
pub(crate) fn check_or_ask(
    security_check: &dyn SecurityCheck,
    caller: &str,
    capability: &str,
    context: &serde_json::Value,
    cwd: &str,
    site: CallSite,
) -> Result<Checked, String> {
    let audit_context = security_check.audit_context(capability, context, cwd);
    let (allowed, rule, reason) =
        match security_check.check_with_cwd(caller, capability, context, cwd) {
            CheckOutcome::Allow { rule } => (true, rule, None),
            CheckOutcome::Deny { reason, rule } => (false, rule, Some(reason)),
            CheckOutcome::Ask { approver, rule } => {
                return Ok(Checked::Ask(ApprovalRequest {
                    approver,
                    caller: caller.to_owned(),
                    capability: capability.to_owned(),
                    context: audit_context.into_owned(),
                    rule,
                }));
            }
        };
    // The explanation is for the recorder alone; enforcement never reads it.
    let explanation = security_check
        .recorder()
        .and_then(|_| security_check.explain(caller, capability, context, cwd));
    security_check.audit(
        AuditDecision::new(
            caller,
            capability,
            audit_context.as_ref(),
            allowed,
            "policy",
            rule,
            reason.as_deref(),
        )
        .with_explanation(explanation.as_ref())
        .with_site(site),
    );
    match reason {
        None => Ok(Checked::Allowed),
        Some(reason) => Err(reason),
    }
}

pub(crate) fn audit_denial_at(
    security: &dyn SecurityCheck,
    caller: &str,
    capability: &str,
    context: &serde_json::Value,
    source: &str,
    reason: &str,
    site: CallSite,
) {
    security.audit(
        AuditDecision::new(
            caller,
            capability,
            context,
            false,
            source,
            None,
            Some(reason),
        )
        .with_site(site),
    );
}

/// Audits a refusal at the entry of a host call as a call of its own, with the program
/// line that led to it. For a refusal after the call's gate, see [`audit_denial_in`].
pub(crate) fn audit_entry_denial(
    store: &impl wasmtime::AsContext<Data = StoreData>,
    caller: &str,
    capability: &str,
    context: &serde_json::Value,
    source: &str,
    reason: &str,
) {
    let security = store.as_context().data().security_check.as_ref();
    let ticket = security
        .recorder()
        .map(|recorder| recorder.begin_call(caller, capability, call_origin(store)));
    audit_denial_at(
        security,
        caller,
        capability,
        context,
        source,
        reason,
        CallSite::new(ticket, EntryPath::GatedOp),
    );
}

/// Audits a further refusal inside the host call `ticket` names, such as a read-only or
/// quota refusal after the policy allowed it. Without a ticket the refusal is its own call.
pub(crate) fn audit_denial_in(
    store: &impl wasmtime::AsContext<Data = StoreData>,
    ticket: Option<CallTicket>,
    caller: &str,
    capability: &str,
    context: &serde_json::Value,
    source: &str,
    reason: &str,
) {
    audit_denial_at(
        store.as_context().data().security_check.as_ref(),
        caller,
        capability,
        context,
        source,
        reason,
        CallSite::new(ticket, EntryPath::GatedOp),
    );
}

/// Resolve a guest path for an operation that reaches its contents — every component,
/// including the last, traversed under containment.
pub fn resolve_content_or_trap(
    data: &StoreData,
    guest_path: &str,
    op: &str,
) -> wasmtime::Result<ContentPath> {
    resolve_content(&data.vfs, data.vfs.cwd(), guest_path)
        .map_err(|err| contain_trap(op, guest_path, &err))
}

/// Resolve a guest path for an operation that acts on the link itself — the final
/// component is never followed.
pub fn resolve_link_or_trap(
    data: &StoreData,
    guest_path: &str,
    op: &str,
) -> wasmtime::Result<LinkPath> {
    resolve_link(&data.vfs, data.vfs.cwd(), guest_path)
        .map_err(|err| contain_trap(op, guest_path, &err))
}

/// Refuse a write into a volume mounted read-only, attributed to the running
/// package. Call after the capability check and resolution, before any other
/// work, so the policy sees every attempt and a refused call changes nothing.
/// `ticket` is the host call's gate, which the refusal continues.
pub(crate) fn require_writable(
    store: impl wasmtime::AsContext<Data = StoreData>,
    ticket: Option<CallTicket>,
    placement: &Placement,
    capability: &str,
    guest_path: &str,
) -> wasmtime::Result<()> {
    if placement.access() == Access::ReadWrite {
        return Ok(());
    }
    let caller = running_package(&store).map_err(|error| {
        if let PrincipalError::Unknown(ref unknown) = error {
            audit_denial_in(
                &store,
                ticket,
                unknown.label,
                capability,
                &serde_json::json!({ "path": guest_path }),
                "invariant",
                unknown.reason,
            );
        }
        error.into_denial(capability)
    })?;
    audit_denial_in(
        &store,
        ticket,
        &caller,
        capability,
        &serde_json::json!({ "path": guest_path }),
        "read_only",
        "the destination volume is read-only",
    );
    Err(read_only_denial(
        &caller,
        capability,
        guest_path,
        placement.mount_point(),
    ))
}

fn read_only_denial(
    caller: &str,
    capability: &str,
    guest_path: &str,
    mount: &str,
) -> wasmtime::Error {
    permission_denied_read_only(
        caller,
        capability,
        format!("{guest_path} is in the volume mounted read-only at {mount}"),
    )
}

/// The single translation from a containment failure to a guest-visible trap. Every
/// escape reaches the guest as the same diagnostic regardless of which operation hit it,
/// so an LLM reading one recognises the rest.
///
/// A read-only refusal that got past [`require_writable`] still surfaces as a
/// `PermissionDeniedError`, attributed to `<vfs>` since the caller is not at hand.
pub fn contain_trap(op: &str, guest_path: &str, err: &ContainError) -> wasmtime::Error {
    if let ContainError::ReadOnly(mount) = err {
        return read_only_denial("<vfs>", op, guest_path, mount);
    }
    wasmtime::Error::msg(format!("{op} {guest_path}: {err}"))
}

/// Distinguish a missing parent from an escaping one at the point a write first touches
/// the filesystem.
///
/// Both surface as a failure to create, and keeping them apart is what an LLM needs: one
/// is fixable with `mkdir`, the other can never succeed. The `parent.is_dir()` pre-check
/// this replaced conflated them the other way — it reported every escape as a missing
/// parent, costing a turn on a `mkdir` that could never work.
pub fn write_target_trap(op: &str, guest_path: &str, err: &ContainError) -> wasmtime::Error {
    match err {
        ContainError::Io(e) if e.kind() == std::io::ErrorKind::NotFound => {
            wasmtime::Error::msg(format!(
                "{op} {guest_path}: parent directory does not exist \
                 (create it with mkdir(path, {{ recursive: true }}))"
            ))
        }
        _ => contain_trap(op, guest_path, err),
    }
}

/// A write refused because it would pass the VFS's size limit, as a `QuotaExceededError`
/// the program can catch.
pub(crate) fn quota_refusal(
    op: &str,
    guest_path: &str,
    exceeded: QuotaExceeded,
) -> wasmtime::Error {
    quota_exceeded_error(format!("{op} {guest_path}: {exceeded}"))
}

// --- shared by the model-listing libraries (`submilli:llm`, `submilli:embedding`) ---

/// Characters a `Model.description` may carry into a guest model's
/// model-selection reasoning.
///
/// The bound is not the whole defense — [`sanitize_description`] strips control
/// characters and collapses the text to one line first, because a length bound
/// alone does not stop an injection short enough to fit. The bound is what stops
/// a long one, and what keeps a listing's size independent of how much prose an
/// operator wrote.
pub const MAX_DESCRIPTION_CHARS: usize = 280;

/// Whether a per-candidate check's answer removes the candidate (`Ok(false)`),
/// keeps it (`Ok(true)`), or must propagate (`Err`).
///
/// Only the policy's own answer filters. An invariant denial means the check
/// could not be made at all — the caller could not be named, or a runtime rule
/// refused ahead of the policy — and swallowing it would turn a runtime refusal
/// into a silently short listing that reads as "the operator configured fewer
/// models."
pub(crate) fn filters_candidate(checked: wasmtime::Result<()>) -> wasmtime::Result<bool> {
    let Err(err) = checked else {
        return Ok(true);
    };
    match err.downcast_ref::<crate::runtime::host::PermissionDenied>() {
        Some(denial) if denial.is_policy() => Ok(false),
        _ => Err(err),
    }
}

/// The candidates of a listing the caller may use. `gate` runs the capability
/// check one candidate's use would; a policy denial leaves the candidate out and
/// marks the recorded decision filtered, and any other refusal propagates, the
/// [`filters_candidate`] rule.
pub(crate) fn permitted_candidates<T>(
    caller: &mut wasmtime::Caller<'_, StoreData>,
    candidates: Vec<T>,
    name_of: impl Fn(&T) -> &str,
    mut gate: impl FnMut(&mut wasmtime::Caller<'_, StoreData>, &str) -> wasmtime::Result<()>,
) -> wasmtime::Result<Vec<T>> {
    let mut permitted = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        if filters_candidate(gate(caller, name_of(&candidate)))? {
            permitted.push(candidate);
        } else {
            mark_filtered(&*caller);
        }
    }
    Ok(permitted)
}

/// At most the first 200 bytes of a program-supplied value, for an error that
/// echoes it: a refused value may be refused for its size.
pub(crate) fn truncated(value: &str) -> std::borrow::Cow<'_, str> {
    const MAX_ECHO_BYTES: usize = 200;
    if value.len() <= MAX_ECHO_BYTES {
        return std::borrow::Cow::Borrowed(value);
    }
    let end = value.floor_char_boundary(MAX_ECHO_BYTES);
    std::borrow::Cow::Owned(format!("{}…", value.get(..end).unwrap_or_default()))
}

/// Reduce an operator-authored `description` to inert single-line data.
///
/// This is sanitization, not merely a bound. The text flows verbatim into a
/// guest model's model-selection reasoning, so an injection that redirects which
/// model a program calls fits comfortably inside any length limit — a bound
/// alone stops only the long ones. Control characters and line breaks are what
/// let injected text present itself as a new instruction block, so they are
/// removed first; the bound then stops the rest.
pub(crate) fn sanitize_description(description: &str) -> Option<String> {
    let flattened: String = description
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let collapsed = flattened.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    Some(collapsed.chars().take(MAX_DESCRIPTION_CHARS).collect())
}

/// Charge for the check and establish caller attribution even for an empty
/// catalog, without asking policy about a model that does not exist.
/// `count_field` names the filter context's count (`prompt_count`, `input_count`).
pub(crate) fn preflight_models(
    caller: &mut wasmtime::Caller<'_, StoreData>,
    capability: &str,
    count_field: &str,
) -> wasmtime::Result<()> {
    preflight_listing(
        caller,
        capability,
        &serde_json::json!({ "model": "", count_field: 0 }),
    )
}

/// [`preflight_models`] for any listing filtered per candidate: `context` is what
/// an invariant denial is audited with, the context of an empty candidate.
pub(crate) fn preflight_listing(
    caller: &mut wasmtime::Caller<'_, StoreData>,
    capability: &str,
    context: &serde_json::Value,
) -> wasmtime::Result<()> {
    fuel::charge_host_fuel(&mut *caller, fuel::GATE)?;
    running_package(caller).map(|_| ()).map_err(|error| {
        if let PrincipalError::Unknown(ref unknown) = error {
            audit_entry_denial(
                &*caller,
                unknown.label,
                capability,
                context,
                "invariant",
                unknown.reason,
            );
        }
        error.into_denial(capability)
    })
}

/// Audit a token-budget refusal against the running package, inside the host call
/// `ticket` names. `Err` is the denial to throw instead when the package cannot
/// be named.
pub(crate) fn audit_quota_denial(
    caller: &wasmtime::Caller<'_, StoreData>,
    ticket: Option<CallTicket>,
    capability: &str,
    model: &str,
    reason: &str,
) -> Result<(), wasmtime::Error> {
    let who = running_package(caller).or_else(PrincipalError::label_or_error)?;
    audit_denial_in(
        caller,
        ticket,
        &who,
        capability,
        &serde_json::json!({ "model": model }),
        "quota",
        reason,
    );
    Ok(())
}

/// A boxed number, or `undefined` when absent.
pub(crate) fn optional_number(
    caller: &mut wasmtime::Caller<'_, StoreData>,
    number: Option<f64>,
) -> wasmtime::Result<wasmtime::Val> {
    match number {
        Some(number) => Ok(wasmtime::Val::AnyRef(Some(
            write_boxed_number_struct(caller, number)?.to_anyref(),
        ))),
        None => crate::runtime::prelude::undefined::value(caller),
    }
}
