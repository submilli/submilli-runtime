//! Argument metadata for calls whose target is resolved at runtime.
use super::internal_failure;
use super::recursive_validators::ValidatorBodies;
use super::{
    CodegenCtx,
    function_emitter::{FunctionEmitter, emit_inline_string_literal},
};
use crate::compiler_error::{CompilerFailure, CompilerStage};
use crate::type_size::{TypeLimits, TypeTooLarge};
use crate::typechecker::type_param_substitution::TypeParamSubstitution;
use crate::{DefaultValue, GenericParameters, Param, Type, TypedParam};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ops::Range;
use submilli_front_end::compiler_limits::{MAX_TYPE_DEPTH, MAX_TYPE_NODES};
use submilli_front_end::utility_names::{Utility, utility};
use wasm_encoder::{HeapType, Instruction};

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct CallParam {
    #[serde(rename = "d", default, skip_serializing_if = "Option::is_none")]
    pub default: Option<DefaultValue>,
    #[serde(rename = "r", default, skip_serializing_if = "is_false")]
    pub rest: bool,
    /// Trailing parameter whose declared type accepts `undefined` without `?`
    /// or a default (e.g. `n: number | undefined`), so runtime arity checks
    /// allow omitting it while `Function.prototype.length` still counts it.
    #[serde(rename = "u", default, skip_serializing_if = "is_false")]
    pub accepts_undefined: bool,
}

pub(crate) fn metadata(params: impl IntoIterator<Item = CallParam>) -> Option<String> {
    let params: Vec<_> = params.into_iter().collect();
    if !params
        .iter()
        .any(|param| param.default.is_some() || param.rest || param.accepts_undefined)
    {
        return None;
    }
    // DefaultValue is a closed enum of JSON-compatible scalars/strings and unit
    // variants; its numeric serializer encodes non-finite values as strings.
    // No user serializer or map key can introduce a serialization failure.
    Some(serde_json::to_string(&params).expect("call defaults have JSON-compatible shapes"))
}

/// The metadata struct's field that is 1 when the last parameter is a rest
/// parameter, so a cast finds the packed calling convention without the host.
/// The fields before it are the wrapped environment, the metadata's text and
/// the cache ID of its parsed form.
pub(crate) const ENDS_IN_REST_FIELD: u32 = 3;

/// The value of [`ENDS_IN_REST_FIELD`] for `params`.
pub(crate) fn ends_in_rest(params: &[CallParam]) -> i32 {
    i32::from(params.last().is_some_and(|param| param.rest))
}

/// The parameters `metadata` was built from.
pub(crate) fn parse_metadata(metadata: &str) -> Result<Vec<CallParam>, CompilerFailure> {
    serde_json::from_str(metadata)
        .map_err(|error| internal_failure(format!("call argument metadata: {error}")))
}

pub(crate) fn typed_metadata(
    params: &[TypedParam],
    authored_types: Option<&[Type]>,
    validator_bodies: Option<&ValidatorBodies>,
) -> Result<Option<String>, CompilerFailure> {
    Ok(metadata(build_call_params(
        params,
        usize::MAX,
        authored_types,
        validator_bodies,
    )?))
}

pub(crate) fn param_metadata(
    params: &[Param],
    authored_types: Option<&[Type]>,
    validator_bodies: Option<&ValidatorBodies>,
) -> Result<Option<String>, CompilerFailure> {
    Ok(metadata(build_call_params(
        params,
        usize::MAX,
        authored_types,
        validator_bodies,
    )?))
}

pub(crate) fn param_call_params(params: &[Param]) -> Result<Vec<CallParam>, CompilerFailure> {
    build_call_params(params, usize::MAX, None, None)
}

/// Argument metadata for a closure expression whose contextual function
/// `signature` may mark trailing parameters optional even when the closure's
/// own parameter list omitted `?`.
pub(crate) fn closure_metadata(
    params: &[TypedParam],
    signature: &Type,
    authored_types: Option<&[Type]>,
    validator_bodies: Option<&ValidatorBodies>,
) -> Result<Option<String>, CompilerFailure> {
    let optional_start = match signature.lowered() {
        Type::Function {
            params: sig_params,
            has_rest,
            optional,
            ..
        } => {
            let sig_fixed = sig_params.len().saturating_sub(usize::from(*has_rest));
            sig_fixed.saturating_sub(*optional)
        }
        _ => usize::MAX,
    };
    Ok(metadata(build_call_params(
        params,
        optional_start,
        authored_types,
        validator_bodies,
    )?))
}

pub(crate) fn wrap(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    metadata: &str,
) -> Result<(), CompilerFailure> {
    let ty = metadata_type(ctx)?;
    emit_inline_string_literal(emitter, ctx, metadata)?;
    emitter.instruction(Instruction::I64Const(0));
    emitter.instruction(Instruction::I32Const(ends_in_rest(&parse_metadata(
        metadata,
    )?)));
    emitter.instruction(Instruction::StructNew(ty));
    Ok(())
}

pub(crate) fn unwrap(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
) -> Result<(), CompilerFailure> {
    let ty = metadata_type(ctx)?;
    emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(ty)));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: ty,
        field_index: 0,
    });
    Ok(())
}

trait ParamShape {
    fn rest(&self) -> bool;
    fn optional(&self) -> bool;
    fn default(&self) -> Option<&DefaultValue>;
    fn ty(&self) -> &Type;
}

impl ParamShape for TypedParam {
    fn rest(&self) -> bool {
        self.rest
    }
    fn optional(&self) -> bool {
        self.optional
    }
    fn default(&self) -> Option<&DefaultValue> {
        self.default.as_ref()
    }
    fn ty(&self) -> &Type {
        &self.ty
    }
}

impl ParamShape for Param {
    fn rest(&self) -> bool {
        self.rest
    }
    fn optional(&self) -> bool {
        self.optional
    }
    fn default(&self) -> Option<&DefaultValue> {
        self.default.as_ref()
    }
    fn ty(&self) -> &Type {
        &self.ty
    }
}

fn build_call_params(
    params: &[impl ParamShape],
    optional_start: usize,
    authored_types: Option<&[Type]>,
    validator_bodies: Option<&ValidatorBodies>,
) -> Result<Vec<CallParam>, CompilerFailure> {
    let undefined_start =
        trailing_undefined_start(params, optional_start, authored_types, validator_bodies)?;
    Ok(params
        .iter()
        .enumerate()
        .map(|(index, param)| {
            let is_optional = param.optional() || (!param.rest() && index >= optional_start);
            let default = param
                .default()
                .cloned()
                .or_else(|| is_optional.then_some(DefaultValue::Undefined));
            CallParam {
                accepts_undefined: !param.rest() && default.is_none() && index >= undefined_start,
                default,
                rest: param.rest(),
            }
        })
        .collect())
}

fn trailing_undefined_start(
    params: &[impl ParamShape],
    optional_start: usize,
    authored_types: Option<&[Type]>,
    validator_bodies: Option<&ValidatorBodies>,
) -> Result<usize, CompilerFailure> {
    let fixed = params
        .len()
        .saturating_sub(usize::from(params.last().is_some_and(ParamShape::rest)));
    let mut start = fixed;
    for (index, param) in params[..fixed].iter().enumerate().rev() {
        let ty = authored_types
            .and_then(|types| types.get(index))
            .unwrap_or_else(|| param.ty());
        if param.optional()
            || param.default().is_some()
            || index >= optional_start
            || type_accepts_undefined(ty, validator_bodies)?
        {
            start = index;
        } else {
            break;
        }
    }
    Ok(start)
}

/// Whether a parameter of type `ty` can validly receive `undefined` when
/// omitted at runtime. Uses `strip_aliases` rather than `lowered()` because
/// `lowered()` erases `object` and `{}` to `Type::Unknown`, neither of which
/// accepts `undefined`, and `peel()` collapses `Type::Refined` onto its
/// narrowed runtime type. Recursive aliases (`Type::AliasRef`) are solved via a
/// bounded least fixed point over `validator_bodies`. Type parameters
/// (`TypeVar` / `GenericParam`) and deferred type operators may instantiate to
/// `T | undefined`, so omitting them passes `undefined` to the body's runtime
/// type check.
fn type_accepts_undefined(
    ty: &Type,
    validator_bodies: Option<&ValidatorBodies>,
) -> Result<bool, CompilerFailure> {
    let mut query = UndefinedAcceptQuery {
        validator_bodies,
        limits: TypeLimits::default(),
        nodes: Vec::new(),
        alias_indices: BTreeMap::new(),
        aliases: Vec::new(),
        pending_aliases: Vec::new(),
    };
    Ok(query.evaluate(ty)?.accepts())
}

/// Three-value monotone lattice (`No < DefiniteUnknown < Yes`) for whether a
/// type accepts `undefined`. Keeping `DefiniteUnknown` separate from `Yes` lets
/// homomorphic mapped utilities (`Partial`/`Required`/`Readonly`) turn `unknown`
/// into `{}` (`No`) while preserving `undefined`, `void`, type parameters, and
/// `Refined` / intersections like `T & unknown` (`Yes`).
///
/// For unions, `No < DefiniteUnknown < Yes`: `Type::union` already collapses
/// bare `unknown | undefined` to `Type::Unknown` upstream, whereas deferred
/// unions (`Exclude<unknown, T> | undefined`, `Wrap<unknown> | undefined`)
/// distribute under `Partial`/`Required`/`Readonly`, so `homomorphic`
/// distributes over `or` (`homomorphic(a.or(b)) == homomorphic(a).or(homomorphic(b))`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UndefinedAccept {
    No,
    DefiniteUnknown,
    Yes,
}

impl UndefinedAccept {
    fn accepts(self) -> bool {
        !matches!(self, Self::No)
    }

    fn or(self, other: Self) -> Self {
        match (self, other) {
            (Self::Yes, _) | (_, Self::Yes) => Self::Yes,
            (Self::DefiniteUnknown, _) | (_, Self::DefiniteUnknown) => Self::DefiniteUnknown,
            (Self::No, Self::No) => Self::No,
        }
    }

    fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::No, _) | (_, Self::No) => Self::No,
            (Self::Yes, _) | (_, Self::Yes) => Self::Yes,
            (Self::DefiniteUnknown, Self::DefiniteUnknown) => Self::DefiniteUnknown,
        }
    }

    fn homomorphic(self) -> Self {
        match self {
            Self::DefiniteUnknown | Self::No => Self::No,
            Self::Yes => Self::Yes,
        }
    }
}

/// Post-order IR node for a lowered type body. Every child index lies strictly
/// before its parent within the same body's slice, while cross-alias cycles go
/// exclusively through `Node::Alias`.
enum Node {
    Const(UndefinedAccept),
    Alias(usize),
    Homomorphic(usize),
    Or(Vec<usize>),
    And(Vec<usize>),
}

enum LowerTask {
    Type(Type, u32),
    BuildOr(usize),
    BuildAnd(usize),
    BuildHomomorphic,
}

struct AliasEntry {
    body: Range<usize>,
    dependents: BTreeSet<usize>,
}

/// Two-pass iterative Kleene least-fixed-point evaluator over `UndefinedAccept`:
/// 1. DFS-discover every reachable `Type::AliasRef` (bounded by `MAX_TYPE_DEPTH`,
///    `MAX_TYPE_NODES`, and `TypeLimits`) and lower each body once by value into
///    post-order `Node` slices.
/// 2. Iterate a reverse-dependency worklist from `UndefinedAccept::No` until
///    quiescence. Because every operator is monotone and the lattice has height
///    2, each alias rises at most twice (`No -> DefiniteUnknown -> Yes`), giving
///    the exact order-independent least fixed point in linear time on
///    bounded-fan-in graphs such as cyclic diamond/Fibonacci DAGs, and bounded
///    overall by `TypeLimits`.
struct UndefinedAcceptQuery<'a> {
    validator_bodies: Option<&'a ValidatorBodies>,
    limits: TypeLimits,
    nodes: Vec<Node>,
    alias_indices: BTreeMap<Type, usize>,
    aliases: Vec<AliasEntry>,
    pending_aliases: Vec<(usize, Type, u32)>,
}

impl UndefinedAcceptQuery<'_> {
    fn evaluate(&mut self, root: &Type) -> Result<UndefinedAccept, CompilerFailure> {
        let root_body = self.lower_body(root.clone(), 0, None)?;
        while let Some((id, alias, depth)) = self.pending_aliases.pop() {
            let range = if let Some(bodies) = self.validator_bodies {
                let expanded = bodies
                    .expand_one(&alias)
                    .map_err(|limit| limit.into_failure(CompilerStage::Codegen, None))?;
                if expanded == alias {
                    let idx = self.push_node(Node::Const(UndefinedAccept::No))?;
                    idx..(idx + 1)
                } else {
                    self.lower_body(expanded, depth.saturating_add(1), Some(id))?
                }
            } else {
                let idx = self.push_node(Node::Const(UndefinedAccept::No))?;
                idx..(idx + 1)
            };
            let entry = self
                .aliases
                .get_mut(id)
                .ok_or_else(|| internal_failure("alias index out of bounds"))?;
            entry.body = range;
        }

        let alias_count = self.aliases.len();
        let mut alias_values = vec![UndefinedAccept::No; alias_count];
        let mut node_values = vec![UndefinedAccept::No; self.nodes.len()];
        let mut worklist: VecDeque<usize> = (0..alias_count).rev().collect();
        let mut in_worklist = vec![true; alias_count];

        while let Some(id) = worklist.pop_front() {
            let flag = in_worklist
                .get_mut(id)
                .ok_or_else(|| internal_failure("worklist index out of bounds"))?;
            *flag = false;
            let entry = self
                .aliases
                .get(id)
                .ok_or_else(|| internal_failure("alias index out of bounds"))?;
            let next = self.eval_body(entry.body.clone(), &alias_values, &mut node_values)?;
            let current = alias_values
                .get_mut(id)
                .ok_or_else(|| internal_failure("alias value index out of bounds"))?;
            if *current == next {
                continue;
            }
            *current = next;
            for &dep in &entry.dependents {
                let dep_flag = in_worklist
                    .get_mut(dep)
                    .ok_or_else(|| internal_failure("dependent alias index out of bounds"))?;
                if !*dep_flag {
                    *dep_flag = true;
                    worklist.push_back(dep);
                }
            }
        }

        self.eval_body(root_body, &alias_values, &mut node_values)
    }

    fn lower_body(
        &mut self,
        root: Type,
        base_depth: u32,
        owner: Option<usize>,
    ) -> Result<Range<usize>, CompilerFailure> {
        let start = self.nodes.len();
        let mut tasks = vec![LowerTask::Type(root, base_depth)];
        let mut results: Vec<usize> = Vec::new();

        while let Some(task) = tasks.pop() {
            match task {
                LowerTask::Type(ty, depth) => {
                    self.enter(depth)?;
                    let next_depth = depth.saturating_add(1);
                    match strip_aliases(ty) {
                        Type::Unknown => {
                            results.push(
                                self.push_node(Node::Const(UndefinedAccept::DefiniteUnknown))?,
                            );
                        }
                        Type::Undefined
                        | Type::Void
                        | Type::TypeVar(_)
                        | Type::GenericParam { .. }
                        | Type::IndexedAccess { .. }
                        | Type::Conditional { .. }
                        | Type::Mapped { .. } => {
                            results.push(self.push_node(Node::Const(UndefinedAccept::Yes))?);
                        }
                        Type::Readonly(inner) => {
                            tasks.push(LowerTask::Type(*inner, next_depth));
                        }
                        Type::Refined { original, ty } => {
                            tasks.push(LowerTask::BuildAnd(2));
                            tasks.push(LowerTask::Type(*ty, next_depth));
                            tasks.push(LowerTask::Type(*original, next_depth));
                        }
                        Type::Union(members) => {
                            if members.is_empty() {
                                results.push(self.push_node(Node::Const(UndefinedAccept::No))?);
                            } else {
                                if members.len() > 1 {
                                    tasks.push(LowerTask::BuildOr(members.len()));
                                }
                                for member in members.into_iter().rev() {
                                    tasks.push(LowerTask::Type(member, next_depth));
                                }
                            }
                        }
                        Type::Intersection(members) => {
                            if members.is_empty() {
                                results.push(
                                    self.push_node(Node::Const(UndefinedAccept::DefiniteUnknown))?,
                                );
                            } else {
                                if members.len() > 1 {
                                    tasks.push(LowerTask::BuildAnd(members.len()));
                                }
                                for member in members.into_iter().rev() {
                                    tasks.push(LowerTask::Type(member, next_depth));
                                }
                            }
                        }
                        Type::AliasRef {
                            package,
                            mangled,
                            name,
                            args,
                        } => {
                            if let Some(util) = utility(&mangled) {
                                self.lower_utility(
                                    util,
                                    args,
                                    next_depth,
                                    &mut tasks,
                                    &mut results,
                                )?;
                                continue;
                            }
                            let alias = Type::AliasRef {
                                package,
                                mangled,
                                name,
                                args,
                            };
                            let id = self.register_alias(alias, depth);
                            if let Some(owner_id) = owner {
                                let entry = self
                                    .aliases
                                    .get_mut(id)
                                    .ok_or_else(|| internal_failure("alias index out of bounds"))?;
                                entry.dependents.insert(owner_id);
                            }
                            results.push(self.push_node(Node::Alias(id))?);
                        }
                        _ => {
                            results.push(self.push_node(Node::Const(UndefinedAccept::No))?);
                        }
                    }
                }
                LowerTask::BuildOr(count) => {
                    let children = pop_children(&mut results, count)?;
                    results.push(self.push_node(Node::Or(children))?);
                }
                LowerTask::BuildAnd(count) => {
                    let children = pop_children(&mut results, count)?;
                    results.push(self.push_node(Node::And(children))?);
                }
                LowerTask::BuildHomomorphic => {
                    let child = results.pop().ok_or_else(|| {
                        internal_failure("homomorphic lowering missing operand node")
                    })?;
                    results.push(self.push_node(Node::Homomorphic(child))?);
                }
            }
        }

        let end = self.nodes.len();
        if end == start {
            return Err(internal_failure("lowered type body produced no nodes"));
        }
        Ok(start..end)
    }

    fn lower_utility(
        &mut self,
        util: Utility,
        args: Vec<Type>,
        next_depth: u32,
        tasks: &mut Vec<LowerTask>,
        results: &mut Vec<usize>,
    ) -> Result<(), CompilerFailure> {
        let mut args = args.into_iter();
        match util {
            Utility::NonNullable
            | Utility::Pick
            | Utility::Omit
            | Utility::Parameters
            | Utility::Uppercase
            | Utility::Lowercase
            | Utility::Capitalize
            | Utility::Uncapitalize => {
                results.push(self.push_node(Node::Const(UndefinedAccept::No))?);
            }
            Utility::NoInfer => match args.next() {
                Some(inner) => tasks.push(LowerTask::Type(inner, next_depth)),
                None => results.push(self.push_node(Node::Const(UndefinedAccept::Yes))?),
            },
            Utility::Partial | Utility::Required | Utility::Readonly => match args.next() {
                Some(inner) => {
                    tasks.push(LowerTask::BuildHomomorphic);
                    tasks.push(LowerTask::Type(inner, next_depth));
                }
                None => results.push(self.push_node(Node::Const(UndefinedAccept::Yes))?),
            },
            Utility::ReturnType => match args.next().map(strip_aliases) {
                Some(Type::Function { generics, ret, .. }) => {
                    let instantiated = if generics.is_empty() {
                        *ret
                    } else {
                        self.instantiate_own_function_return(&generics, &ret)?
                    };
                    tasks.push(LowerTask::Type(instantiated, next_depth));
                }
                _ => results.push(self.push_node(Node::Const(UndefinedAccept::Yes))?),
            },
            Utility::Extract => match (args.next(), args.next()) {
                (Some(lhs), Some(rhs)) => {
                    tasks.push(LowerTask::BuildAnd(2));
                    tasks.push(LowerTask::Type(rhs, next_depth));
                    tasks.push(LowerTask::Type(lhs, next_depth));
                }
                _ => results.push(self.push_node(Node::Const(UndefinedAccept::Yes))?),
            },
            Utility::Exclude => match (args.next(), args.next().map(strip_aliases)) {
                (_, Some(Type::Unknown)) => {
                    results.push(self.push_node(Node::Const(UndefinedAccept::No))?);
                }
                (Some(lhs), _) => tasks.push(LowerTask::Type(lhs, next_depth)),
                _ => results.push(self.push_node(Node::Const(UndefinedAccept::Yes))?),
            },
            Utility::FlatArray => {
                results.push(self.push_node(Node::Const(UndefinedAccept::Yes))?);
            }
        }
        Ok(())
    }

    fn register_alias(&mut self, alias: Type, depth: u32) -> usize {
        if let Some(&id) = self.alias_indices.get(&alias) {
            return id;
        }
        let id = self.aliases.len();
        self.alias_indices.insert(alias.clone(), id);
        self.aliases.push(AliasEntry {
            body: 0..0,
            dependents: BTreeSet::new(),
        });
        self.pending_aliases.push((id, alias, depth));
        id
    }

    fn push_node(&mut self, node: Node) -> Result<usize, CompilerFailure> {
        if self.nodes.len() as u64 >= MAX_TYPE_NODES {
            return Err(TypeTooLarge::Nodes.into_failure(CompilerStage::Codegen, None));
        }
        let id = self.nodes.len();
        self.nodes.push(node);
        Ok(id)
    }

    fn eval_body(
        &self,
        range: Range<usize>,
        alias_values: &[UndefinedAccept],
        node_values: &mut [UndefinedAccept],
    ) -> Result<UndefinedAccept, CompilerFailure> {
        let mut last = UndefinedAccept::No;
        for idx in range {
            if !self.limits.spend_work(1) {
                return Err(TypeTooLarge::Work.into_failure(CompilerStage::Codegen, None));
            }
            let node = self
                .nodes
                .get(idx)
                .ok_or_else(|| internal_failure("node index out of bounds"))?;
            let value = match node {
                Node::Const(value) => *value,
                Node::Alias(id) => *alias_values
                    .get(*id)
                    .ok_or_else(|| internal_failure("alias value index out of bounds"))?,
                Node::Homomorphic(child) => node_values
                    .get(*child)
                    .ok_or_else(|| internal_failure("child node index out of bounds"))?
                    .homomorphic(),
                Node::Or(children) => {
                    let mut acc = UndefinedAccept::No;
                    for &child in children {
                        let child_val = *node_values
                            .get(child)
                            .ok_or_else(|| internal_failure("child node index out of bounds"))?;
                        acc = acc.or(child_val);
                        if acc == UndefinedAccept::Yes {
                            break;
                        }
                    }
                    acc
                }
                Node::And(children) => {
                    let mut acc = UndefinedAccept::DefiniteUnknown;
                    for &child in children {
                        let child_val = *node_values
                            .get(child)
                            .ok_or_else(|| internal_failure("child node index out of bounds"))?;
                        acc = acc.and(child_val);
                        if acc == UndefinedAccept::No {
                            break;
                        }
                    }
                    acc
                }
            };
            let slot = node_values
                .get_mut(idx)
                .ok_or_else(|| internal_failure("node value index out of bounds"))?;
            *slot = value;
            last = value;
        }
        Ok(last)
    }

    /// Replaces a generic function's own type parameters in `ret` with their
    /// bounds (with every own parameter in a bound replaced by `unknown`), or
    /// `unknown`, using the query's bounded `TypeLimits` budget.
    fn instantiate_own_function_return(
        &self,
        generics: &GenericParameters,
        ret: &Type,
    ) -> Result<Type, CompilerFailure> {
        let unknowns = vec![Type::Unknown; generics.names.len()];
        let clear_own = TypeParamSubstitution::instantiation(&generics.names, &unknowns);
        let mut args = Vec::with_capacity(generics.names.len());
        for name in &generics.names {
            let arg = match generics.constraints.get(name) {
                Some(bound) => clear_own
                    .apply(bound, &self.limits)
                    .map_err(|exceeded| exceeded.into_failure(CompilerStage::Codegen, None))?,
                None => Type::Unknown,
            };
            args.push(arg);
        }
        TypeParamSubstitution::instantiation(&generics.names, &args)
            .apply(ret, &self.limits)
            .map_err(|exceeded| exceeded.into_failure(CompilerStage::Codegen, None))
    }

    fn enter(&self, depth: u32) -> Result<(), CompilerFailure> {
        if depth > MAX_TYPE_DEPTH {
            return Err(TypeTooLarge::Depth.into_failure(CompilerStage::Codegen, None));
        }
        if !self.limits.spend_work(1) {
            return Err(TypeTooLarge::Work.into_failure(CompilerStage::Codegen, None));
        }
        Ok(())
    }
}

fn strip_aliases(mut ty: Type) -> Type {
    while let Type::Alias { ty: inner, .. } = ty {
        ty = *inner;
    }
    ty
}

fn pop_children(results: &mut Vec<usize>, count: usize) -> Result<Vec<usize>, CompilerFailure> {
    let start = results
        .len()
        .checked_sub(count)
        .ok_or_else(|| internal_failure("lowering stack underflow"))?;
    Ok(results.split_off(start))
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn metadata_type(ctx: &CodegenCtx) -> Result<u32, CompilerFailure> {
    ctx.symbols
        .call_metadata_type
        .ok_or_else(|| internal_failure("the call metadata type is not declared"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Ident, Span};

    fn typed_param(name: &str, ty: Type, optional: bool) -> TypedParam {
        TypedParam {
            name: Ident {
                name: name.to_string(),
                span: Span::at(crate::FileId(0)),
            },
            ty,
            boxed: false,
            optional,
            default: None,
            rest: false,
        }
    }

    #[test]
    fn closure_metadata_uses_signature_arity_for_optional_start() {
        let params = vec![typed_param("a", Type::Number, false)];
        let sig = Type::Function {
            generics: Default::default(),
            params: vec![
                Type::Number,
                Type::Union(vec![Type::Number, Type::Undefined]),
            ],
            ret: Box::new(Type::String),
            predicate: None,
            has_rest: false,
            optional: 1,
        };
        assert_eq!(closure_metadata(&params, &sig, None, None).unwrap(), None);
    }

    #[test]
    fn typed_metadata_marks_only_trailing_undefined_accepting_params() {
        let params = vec![
            typed_param("a", Type::Number, false),
            typed_param("b", Type::Union(vec![Type::Number, Type::Undefined]), false),
        ];
        let encoded = typed_metadata(&params, None, None)
            .unwrap()
            .expect("trailing undefined union emits metadata");
        let parsed: Vec<CallParam> = serde_json::from_str(&encoded).unwrap();
        assert_eq!(parsed.len(), 2);
        assert!(!parsed[0].accepts_undefined && parsed[0].default.is_none());
        assert!(parsed[1].accepts_undefined && parsed[1].default.is_none());

        let leading_only = vec![
            typed_param("a", Type::Unknown, false),
            typed_param("b", Type::Number, false),
        ];
        assert_eq!(typed_metadata(&leading_only, None, None).unwrap(), None);

        // `object` (`NonPrimitive`) and `{}` (empty `Object`) do NOT accept
        // `undefined`, even though `Type::lowered()` maps both to `Unknown`.
        let non_primitive = vec![
            typed_param("a", Type::Number, false),
            typed_param("b", Type::NonPrimitive, false),
        ];
        assert_eq!(typed_metadata(&non_primitive, None, None).unwrap(), None);

        let empty_object = vec![
            typed_param("a", Type::Number, false),
            typed_param(
                "b",
                Type::Object {
                    fields: Default::default(),
                    index: None,
                    more_indexes: Vec::new(),
                },
                false,
            ),
        ];
        assert_eq!(typed_metadata(&empty_object, None, None).unwrap(), None);

        // `void` and unconstrained type parameters accept `undefined`.
        let void_trailing = vec![
            typed_param("a", Type::Number, false),
            typed_param("b", Type::Void, false),
        ];
        let parsed_void: Vec<CallParam> =
            serde_json::from_str(&typed_metadata(&void_trailing, None, None).unwrap().unwrap())
                .unwrap();
        assert!(parsed_void[1].accepts_undefined);

        let typevar_trailing = vec![
            typed_param("a", Type::Number, false),
            typed_param("b", Type::TypeVar("T".to_string()), false),
        ];
        let parsed_tv: Vec<CallParam> = serde_json::from_str(
            &typed_metadata(&typevar_trailing, None, None)
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert!(parsed_tv[1].accepts_undefined);

        // Positional `authored_types` keeps distinct widened parameters apart
        // even when both share the same synthetic span.
        let widened_shared_span = vec![
            typed_param("a", Type::Unknown, false),
            typed_param("b", Type::Unknown, false),
        ];
        let authored_obj_then_unknown = vec![Type::NonPrimitive, Type::Unknown];
        let parsed_shared: Vec<CallParam> = serde_json::from_str(
            &typed_metadata(&widened_shared_span, Some(&authored_obj_then_unknown), None)
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert!(!parsed_shared[0].accepts_undefined);
        assert!(parsed_shared[1].accepts_undefined);

        let authored_unknown_then_obj = vec![Type::Unknown, Type::NonPrimitive];
        assert_eq!(
            typed_metadata(&widened_shared_span, Some(&authored_unknown_then_obj), None).unwrap(),
            None
        );
    }

    #[test]
    fn type_accepts_undefined_handles_recursive_generic_mutual_dag_and_limits() {
        use crate::{
            GenericParameters, Package, PackageDeclaration, TypeKind, TypeSymbol, TypedAst,
            TypedTypeAliasDecl, TypedTypeDecl,
        };

        let alias_ref = |name: &str, args: Vec<Type>| Type::AliasRef {
            package: Package("main".into()),
            mangled: crate::mangle::package_symbol("main", name),
            name: name.to_string(),
            args,
        };
        let alias_decl = |name: &str, generics: Vec<String>, ty: Type| {
            TypedTypeDecl::Alias(TypedTypeAliasDecl {
                name: Ident {
                    name: name.to_string(),
                    span: Span::at(crate::FileId(0)),
                },
                generics: GenericParameters::unconstrained(generics),
                ty,
                doc: None,
            })
        };

        let mut ta = TypedAst::default();
        // Nested generic recursive alias: `type Wrap<T> = Wrap<T> | T;`
        ta.types.push(alias_decl(
            "Wrap",
            vec!["T".to_string()],
            Type::Union(vec![
                alias_ref("Wrap", vec![Type::TypeVar("T".to_string())]),
                Type::TypeVar("T".to_string()),
            ]),
        ));
        // Mutually recursive aliases: `type MutA = MutB | undefined; type MutB = MutA;`
        ta.types.push(alias_decl(
            "MutA",
            vec![],
            Type::Union(vec![alias_ref("MutB", vec![]), Type::Undefined]),
        ));
        ta.types
            .push(alias_decl("MutB", vec![], alias_ref("MutA", vec![])));
        // Mutually recursive aliases with `DefiniteUnknown` + `And`:
        // `type CycleA = CycleB | Wrap<unknown>; type CycleB = CycleA & undefined;`
        ta.types.push(alias_decl(
            "CycleA",
            vec![],
            Type::Union(vec![
                alias_ref("CycleB", vec![]),
                alias_ref("Wrap", vec![Type::Unknown]),
            ]),
        ));
        ta.types.push(alias_decl(
            "CycleB",
            vec![],
            Type::Intersection(vec![alias_ref("CycleA", vec![]), Type::Undefined]),
        ));
        // Self-recursive height-2 fixed point: `SelfRec = (SelfRec & undefined) | Wrap<unknown>`
        ta.types.push(alias_decl(
            "SelfRec",
            vec![],
            Type::Union(vec![
                Type::Intersection(vec![alias_ref("SelfRec", vec![]), Type::Undefined]),
                alias_ref("Wrap", vec![Type::Unknown]),
            ]),
        ));
        // Mixed Partial + intersection cycle: `MixB = Partial<MixC>; MixC = MixB | MixD | Wrap<unknown>; MixD = MixC & undefined;`
        let prelude_util = |name: &str, args: Vec<Type>| Type::AliasRef {
            package: Package(crate::mangle::PRELUDE_PACKAGE.into()),
            mangled: crate::mangle::prelude(name),
            name: name.to_string(),
            args,
        };
        ta.types.push(alias_decl(
            "MixB",
            vec![],
            prelude_util("Partial", vec![alias_ref("MixC", vec![])]),
        ));
        ta.types.push(alias_decl(
            "MixC",
            vec![],
            Type::Union(vec![
                alias_ref("MixB", vec![]),
                alias_ref("MixD", vec![]),
                alias_ref("Wrap", vec![Type::Unknown]),
            ]),
        ));
        ta.types.push(alias_decl(
            "MixD",
            vec![],
            Type::Intersection(vec![alias_ref("MixC", vec![]), Type::Undefined]),
        ));
        // Cyclic Fibonacci DAG of 41 aliases (`FibOuter = Fib0 | undefined`, `Fib_i = Fib_{i+1} | Fib_{i+2}`, `Fib39 = FibOuter`).
        ta.types.push(alias_decl(
            "FibOuter",
            vec![],
            Type::Union(vec![alias_ref("Fib0", vec![]), Type::Undefined]),
        ));
        for i in 0..40 {
            let body = if i == 39 {
                alias_ref("FibOuter", vec![])
            } else if i == 38 {
                Type::Union(vec![
                    alias_ref("Fib39", vec![]),
                    alias_ref("FibOuter", vec![]),
                ])
            } else {
                Type::Union(vec![
                    alias_ref(&format!("Fib{}", i + 1), vec![]),
                    alias_ref(&format!("Fib{}", i + 2), vec![]),
                ])
            };
            ta.types.push(alias_decl(&format!("Fib{i}"), vec![], body));
        }
        // Diamond DAG of 40 aliases ending in `number` (2^40 paths without memoization).
        for i in 0..40 {
            let body = if i == 39 {
                Type::Number
            } else {
                let next = alias_ref(&format!("Dag{}", i + 1), vec![]);
                Type::Union(vec![next.clone(), next])
            };
            ta.types.push(alias_decl(&format!("Dag{i}"), vec![], body));
        }
        // Diverging polymorphic recursion: `type Inf<T> = Inf<T[]>;`
        ta.types.push(alias_decl(
            "Inf",
            vec!["T".to_string()],
            alias_ref(
                "Inf",
                vec![Type::Array(Box::new(Type::TypeVar("T".to_string())))],
            ),
        ));
        // Branching diverging polymorphic recursion: `type InfTree<T> = InfTree<T[]> | InfTree<readonly T[]>;`
        ta.types.push(alias_decl(
            "InfTree",
            vec!["T".to_string()],
            Type::Union(vec![
                alias_ref(
                    "InfTree",
                    vec![Type::Array(Box::new(Type::TypeVar("T".to_string())))],
                ),
                alias_ref(
                    "InfTree",
                    vec![Type::Readonly(Box::new(Type::Array(Box::new(
                        Type::TypeVar("T".to_string()),
                    ))))],
                ),
            ]),
        ));

        let mut dep = PackageDeclaration::with_package("@test/dep");
        let imported_mangled = crate::mangle::package_symbol("@test/dep", "ImportedOpt");
        dep.types.insert(
            "ImportedOpt".into(),
            TypeSymbol {
                name: "ImportedOpt".into(),
                mangled_name: imported_mangled.clone(),
                declaration_span: Span::at(crate::FileId(0)),
                kind: TypeKind::Alias {
                    generics: GenericParameters::default(),
                    ty: Type::Union(vec![Type::String, Type::Undefined]),
                    doc: None,
                },
                type_only: false,
            },
        );

        let mut bodies = ValidatorBodies::collect(&ta, std::iter::empty()).unwrap();
        bodies.register_imported_aliases(&[&dep]);

        // Imported alias registered via `register_imported_aliases` expands even
        // when `dependency_types` did not observe it (e.g. widened parameter).
        let imported_ref = Type::AliasRef {
            package: Package("@test/dep".into()),
            mangled: imported_mangled,
            name: "ImportedOpt".into(),
            args: vec![],
        };
        assert!(type_accepts_undefined(&imported_ref, Some(&bodies)).unwrap());

        // Nested generic instantiation `Wrap<Wrap<number | undefined>>` must
        // expand the inner `Wrap` even while the outer `Wrap` is active.
        let nested_ok = alias_ref(
            "Wrap",
            vec![alias_ref(
                "Wrap",
                vec![Type::Union(vec![Type::Number, Type::Undefined])],
            )],
        );
        assert!(type_accepts_undefined(&nested_ok, Some(&bodies)).unwrap());

        let nested_no = alias_ref("Wrap", vec![alias_ref("Wrap", vec![Type::Number])]);
        assert!(!type_accepts_undefined(&nested_no, Some(&bodies)).unwrap());

        // Mutual recursion and intersection of mutually recursive aliases.
        assert!(type_accepts_undefined(&alias_ref("MutB", vec![]), Some(&bodies)).unwrap());
        let inter = Type::Intersection(vec![alias_ref("MutA", vec![]), alias_ref("MutB", vec![])]);
        assert!(type_accepts_undefined(&inter, Some(&bodies)).unwrap());

        // Diamond DAG finishes in linear time and returns false.
        assert!(!type_accepts_undefined(&alias_ref("Dag0", vec![]), Some(&bodies)).unwrap());

        // Diverging polymorphic recursion (linear and branching) propagates
        // `TypeTooLarge` promptly instead of silently returning `false`.
        let inf = alias_ref("Inf", vec![Type::Number]);
        assert!(type_accepts_undefined(&inf, Some(&bodies)).is_err());
        let inf_tree = alias_ref("InfTree", vec![Type::Number]);
        assert!(type_accepts_undefined(&inf_tree, Some(&bodies)).is_err());

        // Prelude utility types and deferred type operators.
        assert!(
            type_accepts_undefined(
                &prelude_util("NoInfer", vec![Type::TypeVar("T".into())]),
                Some(&bodies)
            )
            .unwrap()
        );
        assert!(
            !type_accepts_undefined(&prelude_util("NoInfer", vec![Type::Number]), Some(&bodies))
                .unwrap()
        );
        assert!(
            type_accepts_undefined(
                &prelude_util("Partial", vec![Type::TypeVar("T".into())]),
                Some(&bodies)
            )
            .unwrap()
        );
        assert!(
            !type_accepts_undefined(&prelude_util("Partial", vec![Type::Unknown]), Some(&bodies))
                .unwrap()
        );
        assert!(
            !type_accepts_undefined(
                &prelude_util("NonNullable", vec![Type::TypeVar("T".into())]),
                Some(&bodies)
            )
            .unwrap()
        );
        assert!(
            type_accepts_undefined(
                &Type::IndexedAccess {
                    object: Box::new(Type::TypeVar("T".into())),
                    index: Box::new(Type::TypeVar("K".into())),
                },
                Some(&bodies)
            )
            .unwrap()
        );
        assert!(
            !type_accepts_undefined(
                &Type::KeyOf(Box::new(Type::TypeVar("T".into()))),
                Some(&bodies)
            )
            .unwrap()
        );

        // Composed homomorphic utilities around `unknown` vs `Refined<GenericParam, Unknown>`.
        assert!(
            !type_accepts_undefined(
                &prelude_util(
                    "Partial",
                    vec![prelude_util("NoInfer", vec![Type::Unknown])]
                ),
                Some(&bodies)
            )
            .unwrap()
        );
        assert!(
            !type_accepts_undefined(
                &prelude_util("Partial", vec![alias_ref("Wrap", vec![Type::Unknown])]),
                Some(&bodies)
            )
            .unwrap()
        );
        assert!(
            !type_accepts_undefined(
                &prelude_util(
                    "Partial",
                    vec![Type::Union(vec![Type::Unknown, Type::Number])]
                ),
                Some(&bodies)
            )
            .unwrap()
        );
        assert!(
            type_accepts_undefined(
                &Type::Union(vec![
                    prelude_util("Partial", vec![alias_ref("Wrap", vec![Type::Unknown])]),
                    alias_ref("Wrap", vec![Type::Unknown]),
                ]),
                Some(&bodies)
            )
            .unwrap()
        );
        assert!(
            type_accepts_undefined(
                &prelude_util(
                    "Partial",
                    vec![Type::Refined {
                        original: Box::new(Type::GenericParam {
                            id: 0,
                            name: "T".into(),
                        }),
                        ty: Box::new(Type::Unknown),
                    }]
                ),
                Some(&bodies)
            )
            .unwrap()
        );
        assert!(
            !type_accepts_undefined(
                &prelude_util("Extract", vec![Type::TypeVar("T".into()), Type::Number]),
                Some(&bodies)
            )
            .unwrap()
        );
        assert!(
            !type_accepts_undefined(
                &prelude_util("Exclude", vec![Type::TypeVar("T".into()), Type::Unknown]),
                Some(&bodies)
            )
            .unwrap()
        );
        assert!(
            !type_accepts_undefined(
                &prelude_util(
                    "ReturnType",
                    vec![Type::Function {
                        generics: Default::default(),
                        params: vec![],
                        ret: Box::new(Type::Number),
                        predicate: None,
                        has_rest: false,
                        optional: 0,
                    }]
                ),
                Some(&bodies)
            )
            .unwrap()
        );
        // Generic `ReturnType`: instantiate own generics to their constraints or `unknown`.
        let mut constrained = GenericParameters::unconstrained(vec!["U".into()]);
        constrained.constraints.insert("U".into(), Type::Number);
        assert!(
            !type_accepts_undefined(
                &prelude_util(
                    "ReturnType",
                    vec![Type::Function {
                        generics: constrained,
                        params: vec![],
                        ret: Box::new(Type::TypeVar("U".into())),
                        predicate: None,
                        has_rest: false,
                        optional: 0,
                    }]
                ),
                Some(&bodies)
            )
            .unwrap()
        );
        assert!(
            !type_accepts_undefined(
                &prelude_util(
                    "Partial",
                    vec![prelude_util(
                        "ReturnType",
                        vec![Type::Function {
                            generics: GenericParameters::unconstrained(vec!["U".into()]),
                            params: vec![],
                            ret: Box::new(Type::TypeVar("U".into())),
                            predicate: None,
                            has_rest: false,
                            optional: 0,
                        }]
                    )]
                ),
                Some(&bodies)
            )
            .unwrap()
        );
        // `Partial` distributes over deferred unions with `Exclude` or recursive `AliasRef`.
        assert!(
            type_accepts_undefined(
                &prelude_util(
                    "Partial",
                    vec![Type::Union(vec![
                        prelude_util("Exclude", vec![Type::Unknown, Type::TypeVar("T".into())]),
                        Type::Undefined,
                    ])]
                ),
                Some(&bodies)
            )
            .unwrap()
        );
        assert!(
            type_accepts_undefined(
                &prelude_util(
                    "Partial",
                    vec![Type::Union(vec![
                        Type::Undefined,
                        alias_ref("Wrap", vec![Type::Unknown]),
                    ])]
                ),
                Some(&bodies)
            )
            .unwrap()
        );
        assert!(
            type_accepts_undefined(
                &prelude_util(
                    "Partial",
                    vec![Type::Union(vec![
                        alias_ref("Wrap", vec![Type::Unknown]),
                        Type::Undefined,
                    ])]
                ),
                Some(&bodies)
            )
            .unwrap()
        );
        // Mutually recursive `CycleA` (`DefiniteUnknown`) and `CycleB` (`CycleA & undefined`)
        // must agree in both union orders without cycle-poisoning.
        assert!(
            type_accepts_undefined(
                &prelude_util(
                    "Partial",
                    vec![Type::Union(vec![
                        alias_ref("CycleA", vec![]),
                        alias_ref("CycleB", vec![]),
                    ])]
                ),
                Some(&bodies)
            )
            .unwrap()
        );
        assert!(
            type_accepts_undefined(
                &prelude_util(
                    "Partial",
                    vec![Type::Union(vec![
                        alias_ref("CycleB", vec![]),
                        alias_ref("CycleA", vec![]),
                    ])]
                ),
                Some(&bodies)
            )
            .unwrap()
        );
        // Height-2 least fixed points, intersection commutativity, mixed Partial
        // cycles, and cyclic Fibonacci DAGs.
        assert!(
            type_accepts_undefined(
                &prelude_util("Partial", vec![alias_ref("CycleA", vec![])]),
                Some(&bodies)
            )
            .unwrap()
        );
        assert!(
            type_accepts_undefined(
                &Type::Intersection(vec![
                    prelude_util("Partial", vec![alias_ref("CycleA", vec![])]),
                    alias_ref("CycleB", vec![]),
                ]),
                Some(&bodies)
            )
            .unwrap()
        );
        assert!(
            type_accepts_undefined(
                &Type::Intersection(vec![
                    alias_ref("CycleB", vec![]),
                    prelude_util("Partial", vec![alias_ref("CycleA", vec![])]),
                ]),
                Some(&bodies)
            )
            .unwrap()
        );
        assert!(
            type_accepts_undefined(
                &prelude_util("Partial", vec![alias_ref("SelfRec", vec![])]),
                Some(&bodies)
            )
            .unwrap()
        );
        assert!(type_accepts_undefined(&alias_ref("MixB", vec![]), Some(&bodies)).unwrap());
        assert!(type_accepts_undefined(&alias_ref("FibOuter", vec![]), Some(&bodies)).unwrap());
        assert!(type_accepts_undefined(&Type::Intersection(vec![]), Some(&bodies)).unwrap());
    }
}
