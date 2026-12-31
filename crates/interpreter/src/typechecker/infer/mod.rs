//! Inference pass — produces the Typed AST.

mod aliased_conditions;
mod assign_expr;
pub(crate) mod assignable;
mod best_common_type;
mod binding_analysis;
mod classes;
mod comparable;
mod comparison_operand;
mod constraint_literals;
mod constraints;
mod diagnostics;
pub(in crate::typechecker) use diagnostics::{message_and_help, with_fact};
mod enums;
mod evolving;
mod exports;
pub mod expr;
mod format_definition;
mod format_signature;
mod forward_globals;
pub mod generic;
mod generic_scopes;
mod globals;
mod iife;
mod import_graph;
mod imports;
pub(in crate::typechecker) use imports::checker_view;
mod inference_sources;
mod instantiated_literals;
mod likely_mistakes;
mod literal_freshness;
mod literal_prebinding;
mod lookup;
mod method_relations;
mod mismatch;
mod missing_reads;
pub(in crate::typechecker) mod module_symbols;
mod namespace_symbol;
mod narrow_scopes;
pub mod narrowing;
mod nested_functions;
mod object_normalization;
mod object_statics;
mod overloads;
mod param_defaults;
mod predicate_envs;
mod records;
pub(in crate::typechecker) use records::prelude_index_is_descriptive;
mod reserved;
mod resolve_type;
mod scopes;
mod shapes;
mod signatures;
pub mod stmt;
mod switch_stmt;
pub(crate) mod type_aliases;
mod type_diff;
pub(in crate::typechecker) mod type_namespace;
mod type_predicate;
pub(in crate::typechecker) mod type_registry;
mod union_call;
pub(crate) mod utility_types;
mod value_operand;
pub(crate) mod variance;
mod virtual_values;

use std::collections::{BTreeMap, BTreeSet};

pub(crate) use exports::static_export_entries;
use module_symbols::{ModuleSymbols, NamespaceMembers, NamespaceSymbolSet};
use scopes::Scopes;
use type_namespace::TypeNamespace;
use type_registry::TypeRegistry;

use crate::compiler_error::{CompileError, CompilerFailure, CompilerStage};
use crate::{Ast, Diagnostic, ModulePath, PackageDeclaration, Span, Type, TypedAst, ValueKind};

pub fn infer<'a>(
    source: &'a str,
    package_name: &'a str,
    ast: &'a Ast,
    packages: &'a [&'a PackageDeclaration],
) -> (TypedAst, Vec<Diagnostic>) {
    infer_with_transitive(source, package_name, ast, packages, &[])
}

pub fn infer_with_transitive<'a>(
    source: &'a str,
    package_name: &'a str,
    ast: &'a Ast,
    packages: &'a [&'a PackageDeclaration],
    transitive: &'a [&'a PackageDeclaration],
) -> (TypedAst, Vec<Diagnostic>) {
    match infer_with_transitive_checked(source, package_name, ast, packages, transitive) {
        Ok(result) => result,
        Err(error) => (
            TypedAst::with_package(package_name),
            error.into_diagnostics(crate::FileId(0)),
        ),
    }
}

pub fn infer_with_transitive_checked<'a>(
    source: &'a str,
    package_name: &'a str,
    ast: &'a Ast,
    packages: &'a [&'a PackageDeclaration],
    transitive: &'a [&'a PackageDeclaration],
) -> Result<(TypedAst, Vec<Diagnostic>), CompileError> {
    infer_with_transitive_for_owner_checked(
        None,
        source,
        package_name,
        ast,
        packages,
        transitive,
        None,
    )
}

/// Infer a script with the import access of its engine-assigned owner. Ordinary
/// scripts and external package consumers cannot import lifecycle entry points.
/// `test_modules` lets a package's test file import its package's non-entry
/// modules by relative path.
pub(crate) fn infer_with_transitive_for_owner_checked<'a>(
    owning_package: Option<&str>,
    source: &'a str,
    package_name: &'a str,
    ast: &'a Ast,
    packages: &'a [&'a PackageDeclaration],
    transitive: &'a [&'a PackageDeclaration],
    test_modules: Option<TestModules<'a>>,
) -> Result<(TypedAst, Vec<Diagnostic>), CompileError> {
    let file = ast
        .source_statements()
        .first()
        .map(|stmt| stmt.span.file)
        .or_else(|| ast.source_expressions().first().map(|expr| expr.span.file))
        .unwrap_or(crate::FileId(0));
    ast.validate_source(source, file)
        .map_err(|error| error.into_compiler_failure(CompilerStage::Infer))?;
    // Callers may supply an AST that did not come from `parse_checked`.
    crate::tree_height::check_syntax(ast)
        .map_err(|failure| failure.with_stage(CompilerStage::Infer))?;
    validate_lowered_patterns(ast)?;
    validate_lowered_local_types(ast)?;
    check_declaration_types(packages.iter().chain(transitive).copied())?;
    let visible: Vec<_> = packages
        .iter()
        .map(|declaration| {
            if owning_package != Some(declaration.package_name.as_str())
                && declaration.values.contains_key("finalizer")
            {
                std::borrow::Cow::Owned((*declaration).clone().without_finalizer())
            } else {
                std::borrow::Cow::Borrowed(*declaration)
            }
        })
        .collect();
    let packages: Vec<_> = visible.iter().map(std::borrow::Cow::as_ref).collect();
    let packages_by_name: BTreeMap<&str, &PackageDeclaration> = packages
        .iter()
        .map(|d| (d.package_name.as_str(), *d))
        .collect();
    let bindings = binding_analysis::analyze(ast)?;
    let mut tc = Inferer {
        source,
        diagnostic_sources: None,
        package_name,
        ast,
        typed_ast: TypedAst::with_package(package_name),
        diagnostics: local_type_diagnostics(ast)
            .chain(bindings.diagnostics)
            .collect(),
        top_symbols: BTreeMap::new(),
        imported_values: std::collections::HashSet::new(),
        types: TypeNamespace::new(),
        type_registry: TypeRegistry::new(),
        scopes: Scopes::default(),
        narrow_scopes: Vec::new(),
        assigned_scopes: Vec::new(),
        clause_write_scopes: Vec::new(),
        tombstone_scopes: Vec::new(),
        last_write_spans: std::collections::BTreeMap::new(),
        suspended_narrow_scopes: Vec::new(),
        pending_post_if_materializations: Vec::new(),
        pattern_sources: BTreeMap::new(),
        literal_freshness: literal_freshness::LiteralFreshness::default(),
        keeps_literal_types: false,
        returns_keep_literals: false,
        next_function_keeps_returned_literals: false,
        prebinding: false,
        returns_into_void_context: false,
        fields_keeping_returned_literals: None,
        aliased_conditions: Default::default(),
        immediately_invoked: None,
        spread_context_for_next_literal: None,
        soft_context_function_spans: None,
        invoked_return_hint: None,
        invoked_parameter_types: None,
        pre_inferred_default_params: None,
        invoked_argument_memo: None,
        type_queries_see_narrowing: false,
        parameters_typed_by_arguments: Default::default(),
        cast_operand: None,
        invoked_body_exit: None,
        prebinding_parameter_types: false,
        captured_mutators: bindings.mutators,
        captured_locals: bindings.captured_locals,
        pending_read: None,
        missable_reads: Default::default(),
        maybe_missing_uses: Default::default(),
        missable_chains: Default::default(),
        function_written_globals: bindings.function_written_globals,
        arithmetic_targets: bindings.arithmetic_targets,
        arithmetic_written_globals: bindings.arithmetic_written_globals,
        last_assignments: bindings.last_assignments,
        evolving_bindings: bindings.evolving_bindings,
        nested_function_creation_points: bindings.nested_function_creation_points,
        nested_functions: Vec::new(),
        nested_function_bodies: Vec::new(),
        reachable: true,
        unreachable_by_exhaustive_switch: false,
        declared_read: None,
        next_narrow_counter: 0,
        current_return: None,
        current_class: None,
        function_this: None,
        object_this_hint: None,
        current_static: None,
        current_super: None,
        in_constructor: false,
        super_seen: false,
        read_before_super: None,
        in_nested_function: false,
        later_globals: BTreeMap::new(),
        switch_frames: Vec::new(),
        uninitialized_members: None,
        super_call_is_statement: false,
        in_super_arguments: false,
        in_super_handler: false,
        local_class_mangles: std::collections::BTreeSet::new(),
        pending_implements: Vec::new(),
        unresolved_parents: std::collections::BTreeSet::new(),
        hidden_parent_constructors: std::collections::BTreeSet::new(),
        rejected_class_names: Default::default(),
        invalid_class_hierarchies: std::collections::BTreeSet::new(),
        current_type_predicate: None,
        inferred_returns: None,
        inference_source_literals: BTreeSet::new(),
        arguments_with_replaceable_hints: BTreeSet::new(),
        function_reads: BTreeSet::new(),
        enum_member_reads: BTreeMap::new(),
        if_condition_ands: BTreeMap::new(),
        literal_hint_interfaces: BTreeMap::new(),
        argument_exprs: std::cell::OnceCell::new(),
        held_arguments: BTreeMap::new(),
        pending_static_receiver: None,
        values_widening_candidates: BTreeSet::new(),
        array_elements_typed_alone: false,
        retried_flat_map_callback: None,
        flat_map_attempts_kept: BTreeMap::new(),
        literal_argument_inference: None,
        generics_in_scope: Vec::new(),
        body_instantiations: Vec::new(),
        generic_constraints: BTreeMap::new(),
        constraint_literal_scopes: Vec::new(),
        pending_constraint_checks: None,
        next_generic_param_id: 0,
        packages_by_name,
        type_only_packages: transitive
            .iter()
            .filter(|decl| {
                !packages
                    .iter()
                    .any(|direct| direct.package_name == decl.package_name)
            })
            .map(|decl| (decl.package_name.as_str(), *decl))
            .collect(),
        module: ModulePath::from(""),
        root_module: ModulePath::from(""),
        package_inference: false,
        test_modules,
        current_module_symbols: ModuleSymbols::default(),
        current_module_exports: Vec::new(),
        current_export_seen: BTreeMap::new(),
        inferred_modules: BTreeMap::new(),
        namespace_bindings: BTreeMap::new(),
        namespace_symbols: BTreeMap::new(),
        loop_depth: 0,
        loop_entry_adjustments: Default::default(),
        loop_direct_evolving_reads: Vec::new(),
        switch_depth: 0,
        pending_joins: Vec::new(),
        pending_aliases: BTreeMap::new(),
        pending_index_checks: None,
        field_narrowing_checks: BTreeMap::new(),
        complete_runtime_type_tests: BTreeSet::new(),
        partial_runtime_type_tests: BTreeMap::new(),
        recorded_generic_validator_keys: BTreeSet::new(),
        alias_resolution_stack: Vec::new(),
        unbound_types: BTreeSet::new(),
        binding_types: Vec::new(),
        resolving_method_signature: false,
        forward_forms: Vec::new(),
        type_resolution_depth: 0,
        type_limits: Default::default(),
        diagnostic_failure: Default::default(),
    };
    tc.typed_ast.unparsed_main = ast.unparsed_main;
    tc.populate_prelude().map_err(|fatal| CompileError {
        diagnostics: tc.diagnostics.clone(),
        fatal: Some(fatal),
    })?;
    tc.populate_type_registry();
    tc.populate_imports().map_err(|fatal| CompileError {
        diagnostics: tc.diagnostics.clone(),
        fatal: Some(fatal),
    })?;
    if !tc.signatures().map_err(|fatal| CompileError {
        diagnostics: tc.diagnostics.clone(),
        fatal: Some(fatal),
    })? {
        crate::tree_height::check_typed(&tc.typed_ast, CompilerStage::Infer)
            .and_then(|()| tc.type_size_checkpoint(None))
            .map_err(|fatal| CompileError {
                diagnostics: tc.diagnostics.clone(),
                fatal: Some(fatal),
            })?;
        return Ok((tc.typed_ast, tc.diagnostics));
    }
    tc.infer_global_variables().map_err(|fatal| CompileError {
        diagnostics: tc.diagnostics.clone(),
        fatal: Some(fatal),
    })?;
    tc.infer_functions().map_err(|fatal| CompileError {
        diagnostics: tc.diagnostics.clone(),
        fatal: Some(fatal),
    })?;
    tc.infer_classes().map_err(|fatal| CompileError {
        diagnostics: tc.diagnostics.clone(),
        fatal: Some(fatal),
    })?;
    tc.collect_exports().map_err(|fatal| CompileError {
        diagnostics: tc.diagnostics.clone(),
        fatal: Some(fatal),
    })?;
    crate::tree_height::check_typed(&tc.typed_ast, CompilerStage::Infer).map_err(|fatal| {
        CompileError {
            diagnostics: tc.diagnostics.clone(),
            fatal: Some(fatal),
        }
    })?;
    // The `&tc` borrow has to end before the `&mut tc.typed_ast` assignment.
    // Shape collection resolves types under the limits too, so the last checkpoint
    // follows it.
    let shapes = shapes::collect(&tc.typed_ast, tc.resolver())
        .map_err(|failure| tc.pending_limit_or(failure))
        .and_then(|shapes| tc.type_size_checkpoint(None).map(|()| shapes))
        .map_err(|fatal| CompileError {
            diagnostics: tc.diagnostics.clone(),
            fatal: Some(fatal),
        })?;
    tc.typed_ast.shapes = shapes;
    Ok((tc.typed_ast, tc.diagnostics))
}

pub fn infer_package<'a>(
    package_name: &'a str,
    root_module: ModulePath,
    modules: Vec<(ModulePath, crate::FileId, &'a Ast)>,
    sources: &'a crate::Sources,
    external_packages: BTreeMap<String, PackageDeclaration>,
    transitive_packages: BTreeMap<String, PackageDeclaration>,
) -> (TypedAst, PackageDeclaration, Vec<Diagnostic>) {
    match infer_package_checked(
        package_name,
        root_module,
        modules,
        sources,
        external_packages,
        transitive_packages,
    ) {
        Ok(result) => result,
        Err(error) => (
            TypedAst::with_package(package_name),
            PackageDeclaration::with_package(package_name),
            error.into_diagnostics(crate::FileId(0)),
        ),
    }
}

/// The rule pass package inference ends with: the tree, the package and the
/// declarations it was inferred against.
type PackageRules = fn(
    &TypedAst,
    &PackageDeclaration,
    &[&PackageDeclaration],
) -> Result<Vec<Diagnostic>, CompileError>;

/// Infers a package and runs every rule, TypeScript's and Submilli's.
pub fn infer_package_checked<'a>(
    package_name: &'a str,
    root_module: ModulePath,
    modules: Vec<(ModulePath, crate::FileId, &'a Ast)>,
    sources: &'a crate::Sources,
    external_packages: BTreeMap<String, PackageDeclaration>,
    transitive_packages: BTreeMap<String, PackageDeclaration>,
) -> Result<(TypedAst, PackageDeclaration, Vec<Diagnostic>), CompileError> {
    infer_package_with_rules(
        package_name,
        root_module,
        modules,
        sources,
        external_packages,
        transitive_packages,
        crate::typechecker::rules::check_package,
    )
    .map(|(typed_ast, declaration, diagnostics, _)| (typed_ast, declaration, diagnostics))
}

/// Infers a package and runs only TypeScript's rules: the engine front end's
/// share. The engine runs Submilli's rules on the result.
pub(crate) fn infer_package_typescript<'a>(
    package_name: &'a str,
    root_module: ModulePath,
    modules: Vec<(ModulePath, crate::FileId, &'a Ast)>,
    sources: &'a crate::Sources,
    external_packages: BTreeMap<String, PackageDeclaration>,
    transitive_packages: BTreeMap<String, PackageDeclaration>,
) -> Result<(TypedAst, PackageDeclaration, Vec<Diagnostic>, Inferred), CompileError> {
    infer_package_with_rules(
        package_name,
        root_module,
        modules,
        sources,
        external_packages,
        transitive_packages,
        crate::typechecker::rules::check_package_typescript,
    )
}

/// How far package inference got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Inferred {
    /// Every module was inferred and the rule pass ran.
    Complete,
    /// Inference stopped at an error before building the whole tree (a
    /// missing root module, a failed import graph, an interface inheritance
    /// error), and no rule ran. The tree is not fit for any later pass.
    Stopped,
}

fn infer_package_with_rules<'a>(
    package_name: &'a str,
    root_module: ModulePath,
    modules: Vec<(ModulePath, crate::FileId, &'a Ast)>,
    sources: &'a crate::Sources,
    external_packages: BTreeMap<String, PackageDeclaration>,
    transitive_packages: BTreeMap<String, PackageDeclaration>,
    rules: PackageRules,
) -> Result<(TypedAst, PackageDeclaration, Vec<Diagnostic>, Inferred), CompileError> {
    check_declaration_types(
        external_packages
            .values()
            .chain(transitive_packages.values()),
    )?;
    let external_packages: BTreeMap<_, _> = external_packages
        .into_iter()
        .map(|(name, declaration)| (name, declaration.without_finalizer()))
        .collect();
    let mut diagnostics = Vec::new();
    let module_map: BTreeMap<ModulePath, (crate::FileId, &'a Ast)> = modules
        .into_iter()
        .map(|(path, file, ast)| (path, (file, ast)))
        .collect();
    if !module_map.contains_key(&root_module) {
        diagnostics.push(Diagnostic {
            severity: crate::Severity::Error,
            span: Span::at(crate::FileId(0)),
            message: format!("no such root module `{}`", root_module.as_str()),
            help: import_graph::available_modules_help_from_paths(module_map.keys()),
            notes: Vec::new(),
        });
        return Ok((
            TypedAst::with_package(package_name),
            PackageDeclaration::with_package(package_name),
            diagnostics,
            Inferred::Stopped,
        ));
    }

    // Graph diagnostics also consume import/export spans. Validate available
    // modules before graph traversal; missing sources still fail in inference
    // order so earlier module diagnostics remain available.
    for (file, ast) in module_map.values() {
        if let Some(source) = sources.get(*file) {
            ast.validate_source(source.text(), *file)
                .map_err(|error| error.into_compiler_failure(CompilerStage::Infer))?;
        }
    }
    let Some(order) =
        import_graph::topo_order(&module_map, &mut diagnostics).map_err(|fatal| CompileError {
            diagnostics: diagnostics.clone(),
            fatal: Some(fatal),
        })?
    else {
        if module_map
            .values()
            .any(|(file, _)| sources.get(*file).is_none())
        {
            return Err(
                CompileError::from(inference_failure("module source is missing"))
                    .with_prior_diagnostics(&diagnostics),
            );
        }
        return Ok((
            TypedAst::with_package(package_name),
            PackageDeclaration::with_package(package_name),
            diagnostics,
            Inferred::Stopped,
        ));
    };

    let mut inferred_modules: BTreeMap<ModulePath, ModuleSymbols> = BTreeMap::new();
    let mut root_public_exports = Vec::new();
    let mut package_declaration = PackageDeclaration::with_package(package_name);
    let first_module = order.first().ok_or_else(|| {
        CompileError::from(inference_failure("root module absent from inference order"))
            .with_prior_diagnostics(&diagnostics)
    })?;
    let (first_file, first_ast) = module_map.get(first_module).copied().ok_or_else(|| {
        CompileError::from(inference_failure("module absent from inference map"))
            .with_prior_diagnostics(&diagnostics)
    })?;
    let first_source = sources
        .get(first_file)
        .map(crate::source::SourceFile::text)
        .ok_or_else(|| {
            CompileError::from(inference_failure("module source is missing"))
                .with_prior_diagnostics(&diagnostics)
        })?;
    let packages_by_name: BTreeMap<&str, &PackageDeclaration> = external_packages
        .values()
        .map(|d| (d.package_name.as_str(), d))
        .collect();
    // Declared by a dependency, not by this package: its types have to resolve
    // (a direct dependency's public surface can name them), but importing from
    // it stays an error — `packages_by_name` is what `populate_imports` reads.
    let type_only_packages: BTreeMap<&str, &PackageDeclaration> = transitive_packages
        .values()
        .map(|d| (d.package_name.as_str(), d))
        .filter(|(name, _)| !packages_by_name.contains_key(name))
        .collect();
    let mut tc = Inferer {
        source: first_source,
        diagnostic_sources: Some(sources),
        package_name,
        ast: first_ast,
        typed_ast: TypedAst::with_package(package_name),
        diagnostics: Vec::new(),
        top_symbols: BTreeMap::new(),
        imported_values: std::collections::HashSet::new(),
        types: TypeNamespace::new(),
        type_registry: TypeRegistry::new(),
        scopes: Scopes::default(),
        narrow_scopes: Vec::new(),
        assigned_scopes: Vec::new(),
        clause_write_scopes: Vec::new(),
        tombstone_scopes: Vec::new(),
        last_write_spans: std::collections::BTreeMap::new(),
        suspended_narrow_scopes: Vec::new(),
        pending_post_if_materializations: Vec::new(),
        pattern_sources: BTreeMap::new(),
        literal_freshness: literal_freshness::LiteralFreshness::default(),
        keeps_literal_types: false,
        returns_keep_literals: false,
        next_function_keeps_returned_literals: false,
        prebinding: false,
        returns_into_void_context: false,
        fields_keeping_returned_literals: None,
        aliased_conditions: Default::default(),
        immediately_invoked: None,
        spread_context_for_next_literal: None,
        soft_context_function_spans: None,
        invoked_return_hint: None,
        invoked_parameter_types: None,
        pre_inferred_default_params: None,
        invoked_argument_memo: None,
        type_queries_see_narrowing: false,
        parameters_typed_by_arguments: Default::default(),
        cast_operand: None,
        invoked_body_exit: None,
        prebinding_parameter_types: false,
        captured_mutators: Default::default(),
        captured_locals: Default::default(),
        pending_read: None,
        missable_reads: Default::default(),
        maybe_missing_uses: Default::default(),
        missable_chains: Default::default(),
        function_written_globals: Default::default(),
        arithmetic_targets: Default::default(),
        arithmetic_written_globals: Default::default(),
        last_assignments: Default::default(),
        evolving_bindings: Default::default(),
        nested_function_creation_points: Default::default(),
        nested_functions: Vec::new(),
        nested_function_bodies: Vec::new(),
        reachable: true,
        unreachable_by_exhaustive_switch: false,
        declared_read: None,
        next_narrow_counter: 0,
        current_return: None,
        current_class: None,
        function_this: None,
        object_this_hint: None,
        current_static: None,
        current_super: None,
        in_constructor: false,
        super_seen: false,
        read_before_super: None,
        in_nested_function: false,
        later_globals: BTreeMap::new(),
        switch_frames: Vec::new(),
        uninitialized_members: None,
        super_call_is_statement: false,
        in_super_arguments: false,
        in_super_handler: false,
        local_class_mangles: BTreeSet::new(),
        pending_implements: Vec::new(),
        unresolved_parents: BTreeSet::new(),
        hidden_parent_constructors: BTreeSet::new(),
        rejected_class_names: Default::default(),
        invalid_class_hierarchies: BTreeSet::new(),
        current_type_predicate: None,
        inferred_returns: None,
        inference_source_literals: BTreeSet::new(),
        arguments_with_replaceable_hints: BTreeSet::new(),
        function_reads: BTreeSet::new(),
        enum_member_reads: BTreeMap::new(),
        if_condition_ands: BTreeMap::new(),
        literal_hint_interfaces: BTreeMap::new(),
        argument_exprs: std::cell::OnceCell::new(),
        held_arguments: BTreeMap::new(),
        pending_static_receiver: None,
        values_widening_candidates: BTreeSet::new(),
        array_elements_typed_alone: false,
        retried_flat_map_callback: None,
        flat_map_attempts_kept: BTreeMap::new(),
        literal_argument_inference: None,
        generics_in_scope: Vec::new(),
        body_instantiations: Vec::new(),
        generic_constraints: BTreeMap::new(),
        constraint_literal_scopes: Vec::new(),
        pending_constraint_checks: None,
        next_generic_param_id: 0,
        packages_by_name,
        type_only_packages,
        module: first_module.clone(),
        root_module: root_module.clone(),
        package_inference: true,
        test_modules: None,
        current_module_symbols: ModuleSymbols::default(),
        current_module_exports: Vec::new(),
        current_export_seen: BTreeMap::new(),
        inferred_modules: BTreeMap::new(),
        namespace_bindings: BTreeMap::new(),
        namespace_symbols: BTreeMap::new(),
        loop_depth: 0,
        loop_entry_adjustments: Default::default(),
        loop_direct_evolving_reads: Vec::new(),
        switch_depth: 0,
        pending_joins: Vec::new(),
        pending_aliases: BTreeMap::new(),
        pending_index_checks: None,
        field_narrowing_checks: BTreeMap::new(),
        complete_runtime_type_tests: BTreeSet::new(),
        partial_runtime_type_tests: BTreeMap::new(),
        recorded_generic_validator_keys: BTreeSet::new(),
        alias_resolution_stack: Vec::new(),
        unbound_types: BTreeSet::new(),
        binding_types: Vec::new(),
        resolving_method_signature: false,
        forward_forms: Vec::new(),
        type_resolution_depth: 0,
        type_limits: Default::default(),
        diagnostic_failure: Default::default(),
    };

    tc.typed_ast.package_root_module = Some(root_module.clone());
    for module in order {
        let (file, ast) = module_map.get(&module).copied().ok_or_else(|| {
            CompileError::from(inference_failure("module absent from inference map"))
                .with_prior_diagnostics(&tc.diagnostics)
                .with_prior_diagnostics(&diagnostics)
        })?;
        let source = sources
            .get(file)
            .map(crate::source::SourceFile::text)
            .ok_or_else(|| {
                CompileError::from(inference_failure("module source is missing"))
                    .with_prior_diagnostics(&tc.diagnostics)
                    .with_prior_diagnostics(&diagnostics)
            })?;
        ast.validate_source(source, file).map_err(|error| {
            CompileError::from(error.into_compiler_failure(CompilerStage::Infer))
                .with_prior_diagnostics(&tc.diagnostics)
                .with_prior_diagnostics(&diagnostics)
        })?;
        tc.reset_for_package_module(source, ast, module.clone(), &inferred_modules)
            .map_err(|error| {
                error
                    .with_prior_diagnostics(&tc.diagnostics)
                    .with_prior_diagnostics(&diagnostics)
            })?;
        tc.populate_prelude().map_err(|fatal| {
            CompileError::from(fatal)
                .with_prior_diagnostics(&tc.diagnostics)
                .with_prior_diagnostics(&diagnostics)
        })?;
        tc.populate_type_registry();
        tc.populate_module_type_registry();
        tc.populate_imports().map_err(|fatal| {
            CompileError {
                diagnostics: tc.diagnostics.clone(),
                fatal: Some(fatal),
            }
            .with_prior_diagnostics(&diagnostics)
        })?;
        if !tc.signatures().map_err(|fatal| {
            CompileError {
                diagnostics: tc.diagnostics.clone(),
                fatal: Some(fatal),
            }
            .with_prior_diagnostics(&diagnostics)
        })? {
            tc.type_size_checkpoint(None).map_err(|fatal| {
                CompileError {
                    diagnostics: tc.diagnostics.clone(),
                    fatal: Some(fatal),
                }
                .with_prior_diagnostics(&diagnostics)
            })?;
            diagnostics.extend(tc.diagnostics);
            return Ok((
                tc.typed_ast,
                package_declaration,
                diagnostics,
                Inferred::Stopped,
            ));
        }
        tc.infer_global_variables().map_err(|fatal| {
            CompileError {
                diagnostics: tc.diagnostics.clone(),
                fatal: Some(fatal),
            }
            .with_prior_diagnostics(&diagnostics)
        })?;
        tc.infer_functions().map_err(|fatal| {
            CompileError {
                diagnostics: tc.diagnostics.clone(),
                fatal: Some(fatal),
            }
            .with_prior_diagnostics(&diagnostics)
        })?;
        tc.infer_classes().map_err(|fatal| {
            CompileError {
                diagnostics: tc.diagnostics.clone(),
                fatal: Some(fatal),
            }
            .with_prior_diagnostics(&diagnostics)
        })?;
        for f in &tc.typed_ast.functions {
            if !f.generics.is_empty() {
                package_declaration
                    .runtime_generics
                    .insert(f.mangled_name.clone());
            }
        }
        // A limit recorded in this module must not be reported against the next.
        tc.resolve_package_export_statements()
            .and_then(|()| tc.type_size_checkpoint(None))
            .map_err(|fatal| {
                CompileError {
                    diagnostics: tc.diagnostics.clone(),
                    fatal: Some(fatal),
                }
                .with_prior_diagnostics(&diagnostics)
            })?;
        let module_symbols = std::mem::take(&mut tc.current_module_symbols);
        for symbol in module_symbols.all_types() {
            let mut symbol = symbol.clone();
            if let crate::TypeKind::Class {
                statics,
                static_fields,
                ..
            } = &mut symbol.kind
            {
                // Static entry points are source API, not instance layout metadata.
                statics.clear();
                static_fields.clear();
            }
            package_declaration
                .runtime_types
                .insert(symbol.mangled_name.to_string(), symbol);
        }
        let exports = std::mem::take(&mut tc.current_module_exports);
        if module == root_module {
            package_declaration.values = module_symbols.exported_value_map();
            package_declaration.types = module_symbols.exported_type_map();
            root_public_exports = exports.clone();
            tc.record_finalizer_argument(&package_declaration)
                .map_err(|fatal| {
                    CompileError {
                        diagnostics: tc.diagnostics.clone(),
                        fatal: Some(fatal),
                    }
                    .with_prior_diagnostics(&diagnostics)
                })?;
            tc.record_function_invoke(&package_declaration)
                .map_err(|fatal| {
                    CompileError {
                        diagnostics: tc.diagnostics.clone(),
                        fatal: Some(fatal),
                    }
                    .with_prior_diagnostics(&diagnostics)
                })?;
        } else {
            tc.typed_ast
                .internal_modules
                .insert(module.clone(), module_symbols.internal_exports());
        }
        inferred_modules.insert(module, module_symbols);
    }

    crate::tree_height::check_typed(&tc.typed_ast, CompilerStage::Infer).map_err(|fatal| {
        CompileError {
            diagnostics: tc.diagnostics.clone(),
            fatal: Some(fatal),
        }
        .with_prior_diagnostics(&diagnostics)
    })?;
    // The `&tc` borrow has to end before the `&mut tc.typed_ast` assignment.
    // Shape collection resolves types under the limits too, so the last checkpoint
    // follows it.
    let shapes = shapes::collect(&tc.typed_ast, tc.resolver())
        .map_err(|failure| tc.pending_limit_or(failure))
        .and_then(|shapes| tc.type_size_checkpoint(None).map(|()| shapes))
        .map_err(|fatal| {
            CompileError {
                diagnostics: tc.diagnostics.clone(),
                fatal: Some(fatal),
            }
            .with_prior_diagnostics(&diagnostics)
        })?;
    tc.typed_ast.shapes = shapes;
    for entry in &root_public_exports {
        if package_declaration.runtime_generics.contains(&entry.target)
            || tc
                .packages_by_name
                .values()
                .any(|defs| defs.runtime_generics.contains(&entry.target))
        {
            package_declaration
                .runtime_generics
                .insert(entry.public_name.clone());
        }
    }
    tc.typed_ast.exports = root_public_exports;
    package_declaration.refresh_shapes();
    let dependencies: Vec<&PackageDeclaration> = tc
        .packages_by_name
        .values()
        .chain(tc.type_only_packages.values())
        .copied()
        .collect();
    let rule_diagnostics =
        rules(&tc.typed_ast, &package_declaration, &dependencies).map_err(|error| {
            error
                .with_prior_diagnostics(&tc.diagnostics)
                .with_prior_diagnostics(&diagnostics)
        })?;
    tc.diagnostics.extend(rule_diagnostics);
    diagnostics.extend(tc.diagnostics);
    Ok((
        tc.typed_ast,
        package_declaration,
        diagnostics,
        Inferred::Complete,
    ))
}

/// The non-entry modules of the package a test file belongs to, which the test
/// may import by relative path (`../src/paths`).
#[derive(Clone, Copy)]
pub(crate) struct TestModules<'a> {
    /// The test file's path in its package directory, without its extension
    /// (`tests/paths.test`). Relative imports resolve against it.
    pub(crate) importer: &'a ModulePath,
    pub(crate) owner: &'a str,
    /// Keyed by path under `src/`, without the entry module.
    pub(crate) modules: &'a BTreeMap<ModulePath, TestModule>,
}

/// A non-entry module as a test sees it: a declaration named after the owning
/// package that holds the module's exports.
pub(crate) struct TestModule {
    pub(crate) declaration: PackageDeclaration,
    pub(crate) unexported: BTreeSet<String>,
}

pub(super) struct ValueEntry {
    pub(super) declaration_span: Span,
    pub(super) kind: ValueKind,
    pub(super) mangled_name: crate::MangledName,
    /// Origin package of the symbol (e.g. `@mcp/linear`), for identifying the
    /// package without parsing `mangled_name`.
    pub(super) package_name: String,
    /// The symbol's own name in its package, *before* any `import { x as y }`
    /// alias — i.e. the real export name (the `tool` for an `@mcp` call).
    pub(super) symbol_name: String,
}

#[allow(dead_code)] // `package` consumed in Phase 6 (namespace member dispatch).
pub(super) struct NamespaceBinding<'a> {
    pub(super) members: NamespaceMembers<'a>,
    pub(super) declaration_span: Span,
}

/// Where a constructor reads `this` or a `super` member before `super(...)`,
/// from the one TypeScript accepts to the one it refuses.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum EarlyRead {
    InNestedFunction,
    Direct,
}

pub(super) struct Inferer<'a> {
    /// Source expressions before synthetic destructuring annotations widen them.
    pattern_sources: BTreeMap<String, crate::ExprId>,
    literal_freshness: literal_freshness::LiteralFreshness,
    /// The next expression `infer_expr` infers keeps the literal type of a
    /// literal it is, or passes its value through from, without a hint asking
    /// for one: an unannotated `const`'s initializer. Read and cleared on
    /// entry, so it reaches only the operands that carry the value; set it
    /// through [`Inferer::infer_expr_keeping_literals`].
    keeps_literal_types: bool,
    /// Whether the unannotated function literal being inferred keeps the
    /// literal types of the values it returns (see
    /// `next_function_keeps_returned_literals`).
    returns_keep_literals: bool,
    /// The next expression `infer_expr` infers, when it is a function literal,
    /// keeps the literal types of the values it returns: it is the sole
    /// argument for a type parameter that is the call's result, as in tsc
    /// (`id(() => 42)` is `() => 42`). Read and cleared on entry like
    /// `keeps_literal_types`, so it doesn't reach a conditional's branches,
    /// whose function types couldn't form one callable union.
    next_function_keeps_returned_literals: bool,
    /// A generic call's literal argument is being prebound
    /// ([`Inferer::prebind_from_literal_argument`]), so the calls inferred
    /// within it don't prebind their own.
    prebinding: bool,
    /// The unannotated function literal being inferred is in a `void`
    /// context, so a bare `return` in it yields `null` (see `infer_return`).
    returns_into_void_context: bool,
    /// An object literal argument of a generic call, and the type parameters
    /// the call infers that type only one of its fields: a function literal
    /// in that field keeps its returned literals (see
    /// [`Inferer::field_keeps_returned_literals`]).
    fields_keeping_returned_literals: Option<(crate::ExprId, Vec<String>)>,
    aliased_conditions: aliased_conditions::AliasedConditions,
    /// The span of the arrow an immediately-invoked call is about to infer;
    /// see [`iife::immediately_invoked_arrow`].
    immediately_invoked: Option<Span>,
    /// Set while inferring a spread source that has spreads of its own (see
    /// `Inferer::infer_spread_source`). That object literal passes it on to
    /// its own spreads instead of taking it as its expected type.
    spread_context_for_next_literal: Option<Type>,
    /// The spans of the function literals inferred while a soft context is
    /// being tried (see `Inferer::infer_with_soft_context`); `None` outside
    /// one.
    soft_context_function_spans: Option<Vec<Span>>,
    /// The type the immediately-invoked call's result is expected to have,
    /// which the arrow it runs takes as its return type's context, as in tsc.
    invoked_return_hint: Option<Type>,
    /// The span of the function literal a call is about to invoke in place
    /// with arguments, and the type each argument gives its unannotated
    /// parameter there (see `Inferer::invoked_argument_types`).
    invoked_parameter_types: Option<(Span, Vec<Option<Type>>)>,
    /// Unannotated defaulted parameter types already inferred by
    /// `function_expression_signature` for a named function expression so
    /// `infer_arrow` uses the exact same parameter types as the `self` binding.
    pre_inferred_default_params: Option<expr::PreInferredDefaultParams>,
    /// The type each argument gave its parameter that way, while the
    /// outermost such call is inferred (see
    /// `Inferer::infer_call_typing_invoked_parameters`).
    invoked_argument_memo: Option<std::collections::HashMap<crate::ExprId, Option<Type>>>,
    /// Whether a type query takes the narrowing in effect where it is
    /// written: in an annotation resolved where it runs (see
    /// `Inferer::resolve_type_in_flow`), not in a signature, whose function
    /// may run elsewhere.
    type_queries_see_narrowing: bool,
    /// The name spans of the parameters typed from their arguments that way,
    /// whose defaults are typed against them.
    parameters_typed_by_arguments: std::collections::HashSet<Span>,
    /// The span of the function literal an `as` cast is about to infer, and
    /// the cast's target. The target only types the literal's unannotated
    /// parameters and lets an `unknown` return take any value; the cast
    /// itself relates the rest.
    cast_operand: Option<(Span, Type)>,
    /// What the immediately-invoked body just inferred leaves for the code
    /// after its call.
    invoked_body_exit: Option<iife::InvokedBodyExit>,
    /// A preliminary initializer pass does not recursively start more trials.
    prebinding_parameter_types: bool,
    pub(super) source: &'a str,
    diagnostic_sources: Option<&'a crate::Sources>,
    pub(super) package_name: &'a str,
    pub(super) ast: &'a Ast,
    pub(super) typed_ast: TypedAst,
    pub(super) diagnostics: Vec<Diagnostic>,
    pub(super) top_symbols: BTreeMap<String, ValueEntry>,
    /// The `top_symbols` an import binds. An import is a read-only view of the
    /// exporter's binding, so nothing here may assign to one.
    pub(super) imported_values: std::collections::HashSet<String>,
    pub(super) types: TypeNamespace<'a>,
    /// Import-independent FQN registry for *structural* resolution of already-typed
    /// values. See [`TypeRegistry`].
    pub(super) type_registry: TypeRegistry<'a>,
    pub(super) scopes: Scopes,
    pub(super) narrow_scopes: Vec<narrowing::NarrowEnv>,
    /// Bindings reassigned inside closures; narrowings on these paths are dropped (a closure could invalidate the narrowing between check and use).
    pub(super) captured_mutators: std::collections::HashSet<(String, Span)>,
    /// Declarations, by name span, of the locals a nested function reads or
    /// writes; see [`binding_analysis::Analysis::captured_locals`].
    pub(super) captured_locals: std::collections::HashSet<Span>,
    /// What the expression being inferred reads, for `infer_expr` to record
    /// against the node it pushes; see [`missing_reads`].
    pub(super) pending_read: Option<missing_reads::PendingRead>,
    /// Index reads, and reads through an index signature, that may find no
    /// value; see [`missing_reads`].
    pub(super) missable_reads: std::collections::BTreeSet<crate::ExprId>,
    /// Reads of a local that may hold a missing read; see [`missing_reads`].
    pub(super) maybe_missing_uses: std::collections::BTreeSet<crate::ExprId>,
    /// Optional chains among `missable_reads`, and where each may find no
    /// value; see [`missing_reads::MissableChain`].
    pub(super) missable_chains:
        std::collections::BTreeMap<crate::ExprId, missing_reads::MissableChain>,
    /// Module-level names some function body writes; top-level code may call
    /// that function between a guard on the name and its use.
    pub(super) function_written_globals: std::collections::HashSet<String>,
    /// From the binding analysis: the variables arithmetic is written back
    /// to. See `storage_ty`.
    pub(super) arithmetic_targets: std::collections::HashSet<(String, Span)>,
    pub(super) arithmetic_written_globals: std::collections::HashSet<String>,
    pub(super) last_assignments: std::collections::HashMap<Span, u32>,
    pub(super) evolving_bindings: std::collections::HashSet<Span>,
    /// From the binding analysis: nested functions that capture a local of
    /// their block, by name span, with the last declared of those locals. See
    /// [`nested_functions`].
    pub(super) nested_function_creation_points: std::collections::HashMap<Span, crate::Ident>,
    pub(super) nested_functions: Vec<nested_functions::NestedFunction>,
    /// The nested functions whose bodies are being inferred, outermost first.
    pub(super) nested_function_bodies: Vec<usize>,
    pub(super) reachable: bool,
    /// Whether the code is unreachable only because a `switch` without a
    /// `default` covered every value. TypeScript's flow analysis still reaches
    /// such code and narrows there, while code after a `return`, `throw`,
    /// `break`, `continue` or endless loop reads declared types.
    pub(super) unreachable_by_exhaustive_switch: bool,
    /// A path read at its declared type despite a narrowing: the operand of
    /// a `!` narrowed to `null`, which TypeScript types by its declaration.
    pub(super) declared_read: Option<narrowing::ReferencePath>,
    /// All clause writes, including terminating branches, for exceptional entry.
    pub(super) clause_write_scopes: Vec<narrowing::ClauseWrites>,
    /// Writes carried by normal flow and used when joining branch exits.
    pub(super) assigned_scopes: Vec<std::collections::BTreeSet<narrowing::ReferencePath>>,
    pub(super) tombstone_scopes:
        Vec<std::collections::BTreeMap<narrowing::ReferencePath, narrowing::InvalidationReason>>,
    /// Where each path was last written, so a tombstone raised at a *join* can
    /// still point at the assignment rather than at the `if`/loop it escaped.
    /// Not scoped: only the most recent write to a path is ever wanted, and a
    /// tombstone that outlives it has nothing better to name.
    pub(super) last_write_spans: std::collections::BTreeMap<narrowing::ReferencePath, Span>,
    /// Enclosing narrowing state parked while inferring a closure body; see
    /// [`Inferer::enter_closure_narrow_boundary`].
    pub(super) suspended_narrow_scopes: Vec<narrow_scopes::SuspendedNarrowing>,
    /// Always drained by the enclosing block.
    pub(super) pending_post_if_materializations: Vec<narrowing::PendingPostIfMaterialization>,
    pub(super) next_narrow_counter: u32,
    /// `None` = no enclosing function OR unannotated arrow (disambiguated by `inferred_returns`).
    pub(super) current_return: Option<Type>,
    /// The enclosing class's `Type::ClassRef`, set only while checking a class
    /// method or constructor body. `this` resolves to it; `None` everywhere else
    /// (bare `this` is rejected).
    pub(super) current_class: Option<Type>,
    pub(super) function_this: Option<Type>,
    pub(super) object_this_hint: Option<Type>,
    /// `(class name, member name)` while checking a static method body or a
    /// static field initializer — there is no instance, so `this` gets a
    /// tailored diagnostic instead of the generic rejection.
    pub(super) current_static: Option<(String, String)>,
    /// The enclosing class's resolved `extends` clause (parent + type args),
    /// for `super(...)` and `super.method()`. `None` when the class has no
    /// parent.
    pub(super) current_super: Option<crate::ClassExtends>,
    /// True only inside a constructor body — gates `readonly` field writes and
    /// legalizes `super(...)`.
    pub(super) in_constructor: bool,
    /// Set when a subclass constructor body has called `super(...)`. Used to
    /// require exactly one call and reject a second.
    pub(super) super_seen: bool,
    /// Set when `this` or a `super` member is read inside a subclass
    /// constructor *before* `super(...)` — flagged at the next `super(...)`
    /// call (and harmless once `super_seen`, since before the call is the only
    /// window that matters).
    ///
    /// The [`EarlyRead::Direct`] read wins when there are both.
    pub(super) read_before_super: Option<EarlyRead>,
    /// True inside an arrow or function expression or declaration, and reset
    /// by `check_constructor`: with `in_constructor`, it means the code is a
    /// function nested in the constructor rather than the constructor's own
    /// body. A `super(...)` there can run late or never.
    pub(super) in_nested_function: bool,
    /// Module-level `let`/`const` declarations step 2 has yet to reach, by
    /// name. See [`forward_globals`].
    pub(super) later_globals: BTreeMap<String, forward_globals::LaterGlobal>,
    /// The `let`/`const` declared directly in the clauses of each enclosing
    /// `switch`, innermost last.
    pub(super) switch_frames: Vec<switch_stmt::SwitchFrame>,
    /// While a field initializer is inferred: the instance members it would
    /// read before they are set — parameter properties, which the constructor
    /// assigns afterwards, and fields declared at or after it (TS2729).
    pub(super) uninitialized_members: Option<std::collections::BTreeSet<String>>,
    /// Set by an expression statement that is a bare `super(...)` call, for
    /// `infer_super_call` to take. A call inside an expression can be skipped
    /// (`c ? super(1) : f()`), which the super-call rule can't see.
    pub(super) super_call_is_statement: bool,
    /// True while a `super(...)` call's arguments are inferred, when the
    /// instance they would read through `this` isn't built yet.
    pub(super) in_super_arguments: bool,
    /// True in the `catch` and `finally` of a `try` whose body calls
    /// `super(...)`: they also run when that call throws, before the instance
    /// is built.
    pub(super) in_super_handler: bool,
    /// Mangled names of classes declared in the *current* module. A `private`
    /// member is visible only when its class is in this set (module-scoped
    /// privacy); imported classes are absent, so their privates are hidden.
    pub(super) local_class_mangles: std::collections::BTreeSet<crate::MangledName>,
    /// `implements` clauses awaiting [`Inferer::check_pending_implements`],
    /// which drains them at the end of the same module's signature pass — the
    /// spans inside carry that module's `FileId`, so an entry must never
    /// outlive it.
    pub(super) pending_implements: Vec<classes::PendingImplements>,
    /// Classes whose `extends` clause named something whose members we cannot
    /// know — an unresolved type name, an interface, a non-class. The clause
    /// itself is already diagnosed; the entry keeps every *dependent*
    /// diagnostic inside such a class (and its subclasses) silent, since the
    /// missing parent could have declared the member that appears to be
    /// missing. Never cleared between modules: an importer of a broken class
    /// must stay silent too.
    pub(super) unresolved_parents: std::collections::BTreeSet<crate::MangledName>,
    /// Classes whose `extends` names a class with a constructor private to
    /// another module. The clause is diagnosed and the parent link kept, so
    /// members and subtyping still check; only the hidden constructor is left
    /// out: `super(...)` and an implicit constructor take any arguments. Never
    /// cleared between modules, like `unresolved_parents`.
    pub(super) hidden_parent_constructors: std::collections::BTreeSet<crate::MangledName>,
    /// Names whose signatures were skipped after source errors in this module.
    pub(super) rejected_class_names: BTreeSet<String>,
    /// Source-declared cycles already diagnosed during signature validation.
    pub(super) invalid_class_hierarchies: std::collections::BTreeSet<crate::MangledName>,
    /// The enclosing type guard's predicate and its parameter's declaring
    /// ident, whose span identifies that binding at each `return`.
    pub(super) current_type_predicate: Option<(crate::TypePredicate, crate::Ident)>,
    pub(super) inferred_returns: Option<Vec<ReturnedValue>>,
    /// Object literals inferred for their own type rather than checked against
    /// a declared one; see [`inference_sources`].
    pub(super) inference_source_literals: BTreeSet<crate::ExprId>,
    /// Call arguments whose expected type comes partly from a binding an
    /// argument may replace (the call's own expected result), so it guides
    /// their inference without being a requirement:
    /// an argument that doesn't fit it decides the type parameter instead.
    pub(super) arguments_with_replaceable_hints: BTreeSet<crate::ExprId>,
    /// Reads, by expression, whose type is a function; see [`likely_mistakes`].
    pub(super) function_reads: BTreeSet<crate::ExprId>,
    /// Reads, by expression, of one enum member, with whether it is truthy.
    pub(super) enum_member_reads: BTreeMap<crate::ExprId, bool>,
    /// The `&&` operators an `if` condition tests through parentheses, `&&` and
    /// `||`, with the span of the `if`'s body, which may use their left operand.
    pub(super) if_condition_ands: BTreeMap<crate::ExprId, crate::Span>,
    /// Object literal arguments hinted by a generic interface expanded to its
    /// fields, with that interface's name, so a missing field can still name
    /// it.
    pub(super) literal_hint_interfaces: BTreeMap<crate::ExprId, String>,
    /// The arguments of the file's calls, collected when the first mismatch
    /// asks which sentence it takes (see [`Self::mismatch_site`]).
    pub(super) argument_exprs: std::cell::OnceCell<BTreeSet<crate::ExprId>>,
    /// Arguments a call already evaluated into temporaries, by source
    /// expression: inferring one reads its temporary again. A method on a
    /// union of strings with arrays checks each argument against both
    /// signatures this way.
    pub(super) held_arguments: BTreeMap<crate::ExprId, crate::ExprId>,
    /// The class a static member just inferred was named through, when it
    /// inherits the member: `Sub` in `Sub.hello()`. The expression the
    /// member's inference returns records it (see
    /// [`crate::TypedAst::inherited_static_receivers`]). It is set only after
    /// the member's arguments are inferred, and each `infer_expr` takes it
    /// before pushing its node, so a nested expression never takes the
    /// note meant for its parent.
    pub(super) pending_static_receiver: Option<crate::MangledName>,
    /// Values of literal argument slots typed as a type parameter an earlier
    /// value bound to a candidate: one the candidate fits widens it rather
    /// than mismatching it (`{ v: new Dog(), w: new Animal() }`).
    pub(super) values_widening_candidates: BTreeSet<crate::ExprId>,
    /// Whether array literal elements are inferred without the type of the
    /// elements before them as a hint, as tsc infers them: set while an element
    /// whose inference with that type reported an error is inferred again
    /// alone (see `Inferer::infer_with_sibling_hint`), so the literals inside it
    /// are inferred once each.
    pub(super) array_elements_typed_alone: bool,
    /// The callback of the `flatMap` call being inferred again with its
    /// declared signature (see `Inferer::infer_flat_map_call`), set for
    /// everything inside the callback too. The callback's result may be a
    /// read-only array only then, so any other call is inferred as if
    /// `flatMap` took nothing but writable arrays.
    retried_flat_map_callback: Option<crate::ExprId>,
    /// For each `flatMap` call that needed a second attempt, the one kept.
    flat_map_attempts_kept: BTreeMap<Span, generic::FlatMapAttempt>,
    /// The object or tuple literal argument whose slots a generic call is
    /// inferring one at a time; see [`generic::LiteralArgumentInference`].
    pub(super) literal_argument_inference: Option<generic::LiteralArgumentInference>,
    pub(super) generics_in_scope: Vec<crate::GenericParameters>,
    pub(super) generic_constraints: BTreeMap<u32, Type>,
    constraint_literal_scopes: Vec<constraint_literals::ConstraintLiteralScope>,
    pub(super) pending_constraint_checks: Option<Vec<constraints::PendingConstraintCheck>>,
    /// Empty during the signature pass; populated with fresh `GenericParam` ids at body entry.
    pub(super) body_instantiations: Vec<BTreeMap<String, Type>>,
    pub(super) packages_by_name: BTreeMap<&'a str, &'a PackageDeclaration>,
    /// Dependencies of this package's dependencies. Their types register in the
    /// FQN registry so a direct dependency's public surface resolves, but they
    /// are absent from `packages_by_name`, so `import`ing one is still the
    /// "unknown package" error it should be.
    pub(super) type_only_packages: BTreeMap<&'a str, &'a PackageDeclaration>,
    pub(super) namespace_bindings: BTreeMap<String, NamespaceBinding<'a>>,
    pub(super) namespace_symbols: BTreeMap<String, NamespaceSymbolSet<'a>>,
    pub(super) loop_depth: u32,
    loop_entry_adjustments: BTreeMap<crate::StmtId, Vec<stmt::LoopEntryAdjustment>>,
    loop_direct_evolving_reads: Vec<BTreeSet<narrowing::ReferencePath>>,
    /// `break` accepted when `loop_depth + switch_depth > 0`; `continue` still requires `loop_depth > 0` (switch is transparent to continue).
    pub(super) switch_depth: u32,
    pub(super) pending_joins: Vec<narrowing::PendingJoinFrame>,
    /// Fresh id per `<T>` per body open; recursive calls reuse the body's ids (no re-allocation).
    pub(super) next_generic_param_id: u32,
    pub(super) module: ModulePath,
    pub(super) root_module: ModulePath,
    pub(super) package_inference: bool,
    pub(super) test_modules: Option<TestModules<'a>>,
    pub(super) current_module_symbols: ModuleSymbols,
    pub(super) current_module_exports: Vec<crate::ExportEntry>,
    pub(super) current_export_seen:
        BTreeMap<(exports::ExportNamespace, String), exports::ExportedName>,
    pub(super) inferred_modules: BTreeMap<ModulePath, ModuleSymbols>,
    /// Type aliases whose name is forward-declared (placeholder in
    /// `types`) but whose body hasn't been resolved yet. Resolved on
    /// demand the first time a reference is encountered (driving
    /// forward + mutual references), then removed. Any still pending
    /// after the signatures walk are drained so declared-but-unused
    /// aliases still validate.
    pub(super) pending_aliases: BTreeMap<String, PendingAlias>,
    /// Index compatibility waits until all nominal signature placeholders are filled.
    pending_index_checks: Option<Vec<records::PendingIndexCheck>>,
    /// Produced by `check_field_redeclaration` in the signature pass, consumed
    /// when `infer_classes` builds the typed field. See
    /// [`crate::FieldNarrowingCheck`].
    pub(super) field_narrowing_checks:
        BTreeMap<(crate::MangledName, String), crate::FieldNarrowingCheck>,
    /// Keys in `typed_ast.runtime_type_tests` whose transitive dependency walk
    /// finished without hitting an enclosing declaration in `active`.
    pub(super) complete_runtime_type_tests: BTreeSet<Type>,
    /// Bounded per-type subsumption cache for runtime-test walks whose subtrees
    /// stopped at one or more enclosing declarations in `active`.
    pub(super) partial_runtime_type_tests: BTreeMap<Type, Vec<classes::PartialRuntimeTestOutcome>>,
    /// Canonical `TypeVar`-parameterized validator keys whose standalone root
    /// runtime-test walk has already started or completed.
    pub(super) recorded_generic_validator_keys: BTreeSet<Type>,
    /// Names of aliases currently mid-resolution. A reference to a name
    /// already on this stack is a recursion **back-edge** — it resolves
    /// to a lazy [`Type::AliasRef`] instead of inlining the (not-yet-
    /// finished, and for a true cycle infinite) body.
    pub(super) alias_resolution_stack: Vec<String>,
    /// Interfaces and classes of this module whose members the signature
    /// pass has not bound yet. A utility, `keyof` or `T[K]` over one stays
    /// lazy until it is used.
    pub(super) unbound_types: BTreeSet<String>,
    /// The interfaces and classes the signature pass is binding now. A
    /// utility, `keyof` or `T[K]` over one is a cycle (SUB-2154).
    pub(super) binding_types: Vec<String>,
    /// Set while a method's or constructor's signature resolves. A reference
    /// to the type being bound there (`patch(changes: Partial<User>)`) is no
    /// cycle: run-time checks never expand method types, so it stays lazy.
    pub(super) resolving_method_signature: bool,
    /// Forms kept lazy over a declaration bound later, with where each was
    /// written: checked once every declaration is bound, so a missing member
    /// or a cycle through them is reported there.
    pub(super) forward_forms: Vec<(Type, Span)>,
    /// Nested annotation and alias-body resolutions in progress. Alias chains
    /// resolve recursively, so their length is bounded before the stack is.
    pub(super) type_resolution_depth: u32,
    /// Oversized types met where the code could not return an error; see
    /// [`Inferer::type_size_checkpoint`].
    pub(super) type_limits: crate::type_size::TypeLimits,
    /// A rendering failure invalidates the compilation at the next phase checkpoint.
    pub(super) diagnostic_failure: std::cell::Cell<Option<crate::rendering::RenderError>>,
}

/// The enclosing flow's reachability while a nested body is inferred.
#[derive(Clone, Copy)]
pub(super) struct SavedReachability {
    reachable: bool,
    unreachable_by_exhaustive_switch: bool,
}

impl<'a> Inferer<'a> {
    /// Start a nested function body, whose flow is its own, and give the
    /// enclosing flow's reachability to restore after it.
    pub(super) fn enter_body_reachability(&mut self) -> SavedReachability {
        SavedReachability {
            reachable: std::mem::replace(&mut self.reachable, true),
            unreachable_by_exhaustive_switch: std::mem::take(
                &mut self.unreachable_by_exhaustive_switch,
            ),
        }
    }

    pub(super) fn restore_reachability(&mut self, saved: SavedReachability) {
        self.reachable = saved.reachable;
        self.unreachable_by_exhaustive_switch = saved.unreachable_by_exhaustive_switch;
    }

    /// Fails with a type limit recorded since the last checkpoint, reported at
    /// `span`: the source being inferred when an oversized type was met where
    /// no error could be returned.
    pub(super) fn type_size_checkpoint(&self, span: Option<Span>) -> Result<(), CompilerFailure> {
        if let Some(error) = self.diagnostic_failure.take() {
            return Err(CompilerFailure::from(error)
                .with_span(span.unwrap_or(Span::at(crate::FileId::COMPILER))));
        }
        self.type_limits
            .take()
            .map_err(|exceeded| exceeded.into_failure(CompilerStage::Infer, span))
    }

    /// A recorded type limit in place of `internal`: once a limit is recorded,
    /// a walk that stopped early or a phase that failed may have met the
    /// `Type::Error` stand-in rather than a real inconsistency.
    pub(super) fn pending_limit_or(&self, internal: CompilerFailure) -> CompilerFailure {
        match self.type_size_checkpoint(None) {
            Err(limit) => limit,
            Ok(()) => internal,
        }
    }

    pub(super) fn reset_for_package_module(
        &mut self,
        source: &'a str,
        ast: &'a Ast,
        module: ModulePath,
        inferred_modules: &BTreeMap<ModulePath, ModuleSymbols>,
    ) -> Result<(), CompileError> {
        // Callers may supply ASTs that did not come from `parse_checked`.
        crate::tree_height::check_syntax(ast)
            .map_err(|failure| failure.with_stage(CompilerStage::Infer))?;
        validate_lowered_patterns(ast)?;
        validate_lowered_local_types(ast)?;
        self.source = source;
        self.ast = ast;
        self.module = module;
        self.current_module_symbols = ModuleSymbols::default();
        self.current_module_exports.clear();
        self.current_export_seen.clear();
        self.parameters_typed_by_arguments.clear();
        self.inferred_modules = inferred_modules.clone();
        self.top_symbols.clear();
        self.imported_values.clear();
        self.types = TypeNamespace::new();
        self.type_registry = TypeRegistry::new();
        self.scopes = Scopes::default();
        self.narrow_scopes.clear();
        self.loop_entry_adjustments.clear();
        self.loop_direct_evolving_reads.clear();
        self.assigned_scopes.clear();
        self.clause_write_scopes.clear();
        self.tombstone_scopes.clear();
        self.last_write_spans.clear();
        self.aliased_conditions = Default::default();
        self.suspended_narrow_scopes.clear();
        self.pending_post_if_materializations.clear();
        if !self.pending_implements.is_empty() {
            return Err(inference_failure("signature pass left pending implements checks").into());
        }
        let bindings = binding_analysis::analyze(ast)?;
        self.captured_mutators = bindings.mutators;
        self.captured_locals = bindings.captured_locals;
        self.function_written_globals = bindings.function_written_globals;
        self.arithmetic_targets = bindings.arithmetic_targets;
        self.arithmetic_written_globals = bindings.arithmetic_written_globals;
        self.last_assignments = bindings.last_assignments;
        self.evolving_bindings = bindings.evolving_bindings;
        self.nested_function_creation_points = bindings.nested_function_creation_points;
        self.nested_functions.clear();
        self.diagnostics.extend(local_type_diagnostics(ast));
        self.diagnostics.extend(bindings.diagnostics);
        self.reachable = true;
        self.unreachable_by_exhaustive_switch = false;
        self.next_narrow_counter = 0;
        self.current_return = None;
        self.current_class = None;
        self.current_super = None;
        self.in_constructor = false;
        self.local_class_mangles.clear();
        self.current_type_predicate = None;
        self.inferred_returns = None;
        self.generics_in_scope.clear();
        self.body_instantiations.clear();
        self.generic_constraints.clear();
        self.pending_constraint_checks = None;
        self.next_generic_param_id = 0;
        self.namespace_bindings.clear();
        self.namespace_symbols.clear();
        self.loop_depth = 0;
        self.switch_depth = 0;
        self.pending_joins.clear();
        self.pending_aliases.clear();
        self.alias_resolution_stack.clear();
        Ok(())
    }

    pub(super) fn populate_module_type_registry(&mut self) {
        for module in self.inferred_modules.values() {
            imports::register_module_types(&mut self.type_registry, module);
        }
    }

    pub(super) fn mangle_top_symbol(
        &self,
        name: &str,
    ) -> Result<crate::MangledName, crate::compiler_error::CompilerFailure> {
        if !self.package_inference {
            return Ok(crate::mangle::package_symbol(self.package_name, name));
        }
        Ok(
            if self.module == self.root_module && self.is_exported_top_symbol(name)? {
                crate::mangle::package_symbol(self.package_name, name)
            } else {
                crate::mangle::package_module_symbol(self.package_name, self.module.as_str(), name)
            },
        )
    }

    fn is_exported_top_symbol(
        &self,
        name: &str,
    ) -> Result<bool, crate::compiler_error::CompilerFailure> {
        for ed in &self.ast.exported_decls {
            let stmt = self.ast.try_stmt(ed.stmt).map_err(arena_failure)?;
            if exports::exported_decl_name(&stmt.kind).is_some_and(|exported| exported.name == name)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(super) fn add_typed_global(
        &mut self,
        global: crate::TypedGlobal,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        if self.package_inference {
            let symbol = crate::ValueSymbol {
                name: global.name.name.clone(),
                mangled_name: global.mangled_name.clone(),
                declaration_span: global.name.span,
                kind: match global.kind {
                    crate::GlobalKind::Let => ValueKind::Let {
                        ty: global.ty.clone(),
                        doc: global.doc.clone(),
                    },
                    crate::GlobalKind::Const => ValueKind::Const {
                        ty: global.ty.clone(),
                        doc: global.doc.clone(),
                    },
                },
                type_only: false,
            };
            self.current_module_symbols
                .values
                .entry(symbol.name.clone())
                .or_insert((false, symbol));
            self.mark_direct_package_export(&global.name.name, exports::ExportNamespace::Value)?;
        }
        self.typed_ast.globals.push(global);

        Ok(())
    }

    pub(super) fn add_typed_function(
        &mut self,
        function: crate::TypedFunction,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        if self.package_inference {
            let symbol = crate::ValueSymbol {
                name: function.name.name.clone(),
                mangled_name: function.mangled_name.clone(),
                declaration_span: function.name.span,
                kind: ValueKind::Function {
                    overloads: Vec::new(),
                    generics: function.generics.clone(),
                    params: function
                        .params
                        .iter()
                        .map(crate::package_declaration::param_from_typed)
                        .collect(),
                    ret: function.return_type.clone(),
                    type_predicate: function.type_predicate.clone(),
                    doc: function.doc.clone(),
                },
                type_only: false,
            };
            self.current_module_symbols
                .values
                .entry(symbol.name.clone())
                .or_insert((false, symbol));
            self.mark_direct_package_export(&function.name.name, exports::ExportNamespace::Value)?;
        }
        // The entry call passes a generic `main` these type arguments, as a
        // generic call passes its own: their runtime tests are recorded alike.
        // A package's `main` is no entry point (and is an error of its own).
        if function.name.name == "main" && !self.package_inference {
            for ty in crate::codegen::entry_type_arguments(&function) {
                self.record_runtime_type_test(&ty)?;
            }
        }
        self.typed_ast.functions.push(function);

        Ok(())
    }

    pub(super) fn add_typed_type_decl(
        &mut self,
        decl: crate::TypedTypeDecl,
        symbol: crate::TypeSymbol,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        if self.package_inference {
            let name = symbol.name.clone();
            self.current_module_symbols
                .types
                .entry(name.clone())
                .or_insert((false, symbol));
            self.mark_direct_package_export(&name, exports::ExportNamespace::Type)?;
        }
        self.typed_ast.types.push(decl);

        Ok(())
    }
}

/// A type alias whose name is registered but whose body resolution is
/// deferred until first reference. Holds everything
/// [`Inferer::resolve_alias_body`] needs to resolve it in isolation.
pub(super) struct PendingAlias {
    pub(super) name: crate::Ident,
    pub(super) generics: Vec<crate::TypeParameterAnnotation>,
    pub(super) annotation: crate::TypeAnnotation,
    pub(super) doc: Option<crate::DocComment>,
}

// Without this, `super::assignable` names the module, not the function.
pub(in crate::typechecker::infer) use assignable::assignable;

fn inference_failure(message: &str) -> CompilerFailure {
    CompilerFailure::Internal {
        stage: CompilerStage::Infer,
        span: None,
        message: message.into(),
    }
}

/// Inference registers named types from the module's top level only, so a
/// type declared in a block must have been lifted there first.
fn validate_lowered_local_types(ast: &Ast) -> Result<(), CompileError> {
    // Once lowered, a type declaration left outside the top level is one no
    // statement reaches, such as a nested `export` the parser reported and
    // dropped.
    if ast.lowered_local_types.is_some() {
        return Ok(());
    }
    match crate::lower_local_types::first_unlifted_type_decl(ast)? {
        None => Ok(()),
        Some(span) => Err(CompilerFailure::Internal {
            stage: CompilerStage::Infer,
            span: Some(span),
            message: "a type declared in a block was not lifted to module scope".into(),
        }
        .into()),
    }
}

/// The diagnostics lifting the module's local types reported.
fn local_type_diagnostics(ast: &Ast) -> impl Iterator<Item = Diagnostic> + '_ {
    ast.lowered_local_types
        .iter()
        .flat_map(|lowered| lowered.diagnostics.iter().cloned())
}

fn validate_lowered_patterns(ast: &Ast) -> Result<(), CompileError> {
    use crate::{ExprKind, StmtKind};
    for stmt in ast.source_statements() {
        let unlowered = match &stmt.kind {
            StmtKind::LetPattern { .. }
            | StmtKind::ConstPattern { .. }
            | StmtKind::ForOfPattern { .. } => true,
            StmtKind::Function { params, .. } => params.iter().any(|param| param.pattern.is_some()),
            _ => false,
        };
        if unlowered {
            return Err(CompilerFailure::Internal {
                stage: CompilerStage::Infer,
                span: Some(stmt.span),
                message: "pattern lowering left an unlowered statement or parameter".into(),
            }
            .into());
        }
    }
    for expr in ast.source_expressions() {
        if let ExprKind::Arrow { params, .. } = &expr.kind
            && params.iter().any(|param| param.pattern.is_some())
        {
            return Err(CompilerFailure::Internal {
                stage: CompilerStage::Infer,
                span: Some(expr.span),
                message: "pattern lowering left an unlowered closure parameter".into(),
            }
            .into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use crate::{Asi, Sources, Token, TokenKind, lower_patterns, parse};

    use super::*;

    fn finalizer_dependency() -> PackageDeclaration {
        crate::compile_package(
            "@test/resource",
            ModulePath::from("lib"),
            &[crate::PackageSourceModule {
                path: ModulePath::from("lib"),
                source: "export function finalizer(key: string, value: number): void {}",
            }],
            &[],
        )
        .unwrap()
        .declaration
    }

    #[test]
    fn external_finalizers_are_visible_only_to_their_engine_assigned_owner() {
        let dependency = finalizer_dependency();
        let mut packages = runtime_external_packages();
        packages.insert(dependency.package_name.clone(), dependency);
        let declarations: Vec<_> = packages.values().collect();
        for source in [
            r#"import { finalizer as finish } from "@test/resource"; function main(): void { finish("k", 1); }"#,
            r#"import * as resource from "@test/resource"; function main(): void { resource.finalizer("k", 1); }"#,
        ] {
            let mut sources = Sources::new();
            let (_, _, ast) = parse_module(&mut sources, "main", source);
            let (_, diagnostics) =
                infer_with_transitive_checked(source, "main", &ast, &declarations, &[]).unwrap();
            assert!(
                diagnostics
                    .iter()
                    .any(|d| d.severity == crate::Severity::Error),
                "{diagnostics:?}"
            );
            for owner in ["@test/resource", "@test/other"] {
                let (_, diagnostics) = infer_with_transitive_for_owner_checked(
                    Some(owner),
                    source,
                    "main",
                    &ast,
                    &declarations,
                    &[],
                    None,
                )
                .unwrap();
                assert_eq!(
                    diagnostics
                        .iter()
                        .any(|d| d.severity == crate::Severity::Error),
                    owner != "@test/resource",
                    "{owner}: {diagnostics:?}"
                );
            }
        }
        assert!(packages["@test/resource"].values.contains_key("finalizer"));
    }

    #[test]
    fn packages_cannot_import_a_dependency_finalizer() {
        let mut sources = Sources::new();
        let (module, file, ast) = parse_module(
            &mut sources,
            "lib",
            r#"
            import { finalizer as finish } from "@test/resource";
            export function misuse(): void { finish("k", 1); }
        "#,
        );
        let mut dependencies = runtime_external_packages();
        let dependency = finalizer_dependency();
        dependencies.insert(dependency.package_name.clone(), dependency);
        let (_, _, diagnostics) = infer_package_checked(
            "@test/consumer",
            ModulePath::from("lib"),
            vec![(module, file, &ast)],
            &sources,
            dependencies,
            BTreeMap::new(),
        )
        .unwrap();
        assert!(
            diagnostics.iter().any(|d| d
                .message
                .contains("Module '\"@test/resource\"' has no exported member 'finalizer'.")),
            "{diagnostics:?}"
        );
    }

    #[test]
    fn finalizer_rule_propagates_type_budget_exhaustion() {
        let mut sources = Sources::new();
        let (module, file, ast) = parse_module(
            &mut sources,
            "lib",
            r#"
            import * as session from "submilli:session";
            export function open(): void { session.registerFinalizer("k", 1); }
            export function finalizer(key: string, value: number): void {}
        "#,
        );
        let mut dependencies = runtime_external_packages();
        let session = crate::stdlib::session::package_declaration();
        dependencies.insert(session.package_name.clone(), session);
        let (typed_ast, package, diagnostics) = infer_package_checked(
            "@test/resource",
            ModulePath::from("lib"),
            vec![(module, file, &ast)],
            &sources,
            dependencies,
            BTreeMap::new(),
        )
        .unwrap();
        assert!(
            !diagnostics
                .iter()
                .any(|diagnostic| diagnostic.severity == crate::Severity::Error),
            "{diagnostics:?}"
        );
        let limits = crate::type_size::TypeLimits::with_work_allowance(0);
        let error =
            crate::typechecker::rules::check_package_rules(&typed_ast, &package, &[], &limits)
                .unwrap_err();
        assert!(
            matches!(
                error.fatal,
                Some(CompilerFailure::Limit {
                    stage: CompilerStage::Infer,
                    ..
                })
            ),
            "{error:?}"
        );
        assert!(
            !error
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.message.contains("does not match")),
            "{error:?}"
        );
    }

    #[test]
    fn dependency_measurement_failure_is_internal_and_keeps_package_context() {
        let mut declaration = PackageDeclaration::with_package("dep");
        declaration.runtime_globals.insert(
            crate::mangle::prelude("value"),
            Type::Array(Box::new(Type::Number)),
        );
        let (result, _) = submilli_front_end::type_walk::test_support::observe(Some(0), || {
            check_declaration_types([&declaration])
        });
        let failure = result.unwrap_err();
        assert!(matches!(
            failure,
            CompilerFailure::Internal {
                stage: CompilerStage::Infer,
                ..
            }
        ));
        assert!(failure.to_string().contains("package `dep`"));
        assert_eq!(check_declaration_types([&declaration]), Ok(()));
    }

    #[test]
    fn missing_prelude_is_a_typed_inference_failure() {
        let ast = Ast::new();
        let error = infer_with_transitive_checked("", "main", &ast, &[], &[])
            .expect_err("prelude metadata is required");
        assert!(matches!(
            error.fatal,
            Some(CompilerFailure::Internal {
                stage: CompilerStage::Infer,
                ..
            })
        ));
        assert!(error.to_string().contains("prelude package declaration"));
    }

    #[test]
    fn later_module_failure_keeps_earlier_diagnostics() {
        let mut sources = Sources::new();
        let (path, file, ast) = parse_module(
            &mut sources,
            "a",
            "export function bad(): number { return false; }",
        );
        let (_, _, expected) = infer_package_checked(
            "test",
            path.clone(),
            vec![(path.clone(), file, &ast)],
            &sources,
            runtime_external_packages(),
            BTreeMap::new(),
        )
        .expect("ordinary diagnostics");
        assert!(
            expected
                .iter()
                .any(|diagnostic| diagnostic.severity == crate::Severity::Error)
        );
        assert!(
            expected
                .iter()
                .any(|diagnostic| diagnostic.severity == crate::Severity::Warning)
        );

        let missing = Ast::new();
        let error = infer_package_checked(
            "test",
            path.clone(),
            vec![
                (path, file, &ast),
                (ModulePath::from("b"), crate::FileId(999), &missing),
            ],
            &sources,
            runtime_external_packages(),
            BTreeMap::new(),
        )
        .expect_err("later module has no source");
        // Export-documentation warnings are generated only after all modules
        // finish. The first module's already-emitted type error must survive.
        let expected: Vec<_> = expected
            .into_iter()
            .filter(|diagnostic| diagnostic.severity == crate::Severity::Error)
            .collect();
        assert_eq!(error.diagnostics, expected);
        assert!(error.to_string().contains("module source is missing"));
    }

    fn runtime_external_packages() -> BTreeMap<String, PackageDeclaration> {
        let (prelude_defs, host_defs, _) =
            crate::runtime::prelude::cached_runtime_package_declarations();
        let mut packages = BTreeMap::new();
        for defs in prelude_defs {
            packages.insert(defs.package_name.clone(), defs.clone());
        }
        for defs in host_defs {
            packages.insert(defs.package_name.clone(), defs.clone());
        }
        packages
    }

    #[test]
    fn package_declaration_is_root_lib_surface_only() {
        let mut sources = Sources::new();
        let modules = [
            parse_module(
                &mut sources,
                "a",
                r#"export function shared(): string { return "wrong"; }"#,
            ),
            parse_module(
                &mut sources,
                "lib",
                r#"export { shared as api } from "./util";"#,
            ),
            parse_module(
                &mut sources,
                "util",
                "/** Shared utility.\n * @returns One. */\nexport function shared(): number { return 1; }",
            ),
        ];
        let module_refs: Vec<_> = modules
            .iter()
            .map(|(module, file, ast)| (module.clone(), *file, ast))
            .collect();

        let (typed_ast, package, diagnostics) = infer_package(
            "main",
            ModulePath::from("lib"),
            module_refs,
            &sources,
            runtime_external_packages(),
            BTreeMap::new(),
        );

        assert!(diagnostics.is_empty(), "unexpected diags: {diagnostics:?}");
        assert_eq!(
            typed_ast.exports,
            vec![crate::ExportEntry {
                public_name: crate::mangle::package_symbol("main", "api"),
                target: crate::mangle::package_module_symbol("main", "util", "shared"),
                kind: crate::ExportKind::Function,
                span: typed_ast.exports[0].span,
            }],
        );
        assert_eq!(
            package.values.keys().collect::<Vec<_>>(),
            vec![&"api".to_string()],
        );
        let api = package.values.get("api").expect("api exported");
        let ValueKind::Function { ret, .. } = &api.kind else {
            panic!("api should be a function");
        };
        assert_eq!(ret, &Type::Number);
    }

    #[test]
    fn package_reexport_chain_targets_original_module_symbol() {
        let mut sources = Sources::new();
        let modules = [
            parse_module(
                &mut sources,
                "internal",
                "/** Shared utility.\n * @returns One. */\nexport function shared(): number { return 1; }",
            ),
            parse_module(&mut sources, "lib", r#"export { shared } from "./util";"#),
            parse_module(
                &mut sources,
                "util",
                r#"export { shared } from "./internal";"#,
            ),
        ];
        let module_refs: Vec<_> = modules
            .iter()
            .map(|(module, file, ast)| (module.clone(), *file, ast))
            .collect();

        let (typed_ast, _package, diagnostics) = infer_package(
            "main",
            ModulePath::from("lib"),
            module_refs,
            &sources,
            runtime_external_packages(),
            BTreeMap::new(),
        );

        assert!(diagnostics.is_empty(), "unexpected diags: {diagnostics:?}");
        assert_eq!(
            typed_ast.exports,
            vec![crate::ExportEntry {
                public_name: crate::mangle::package_symbol("main", "shared"),
                target: crate::mangle::package_module_symbol("main", "internal", "shared"),
                kind: crate::ExportKind::Function,
                span: typed_ast.exports[0].span,
            }],
        );
    }

    #[test]
    fn package_declaration_shapes_are_export_surface_only() {
        let mut sources = Sources::new();
        let modules = [
            parse_module(
                &mut sources,
                "lib",
                r#"
                /**
                 * Public API.
                 * @returns The public shape.
                 */
                export function api(): { public: number } {
                    return { public: 1 };
                }
                let privateLocal: { private: string } = { private: "x" };
                "#,
            ),
            parse_module(
                &mut sources,
                "util",
                r#"
                export function internal(): { hidden: boolean } {
                    return { hidden: true };
                }
                "#,
            ),
        ];
        let module_refs: Vec<_> = modules
            .iter()
            .map(|(module, file, ast)| (module.clone(), *file, ast))
            .collect();

        let (_typed_ast, package, diagnostics) = infer_package(
            "main",
            ModulePath::from("lib"),
            module_refs,
            &sources,
            runtime_external_packages(),
            BTreeMap::new(),
        );

        assert!(diagnostics.is_empty(), "unexpected diags: {diagnostics:?}");
        let object_shapes: Vec<_> = package
            .shapes
            .iter()
            .filter_map(|shape| match shape {
                crate::Shape::Object { fields, .. } => Some(fields),
                _ => None,
            })
            .collect();
        assert_eq!(object_shapes.len(), 1);
        assert!(object_shapes[0].contains_key("public"));
        assert!(!object_shapes[0].contains_key("private"));
        assert!(!object_shapes[0].contains_key("hidden"));
    }

    fn parse_module(
        sources: &mut Sources,
        module: &str,
        source: &str,
    ) -> (ModulePath, crate::FileId, Ast) {
        let file = sources.add(module.to_string(), source).unwrap();
        let mut asi = Asi::new(source, file);
        let mut tokens: Vec<Token> = Vec::new();
        loop {
            let tok = asi.next_token();
            let is_eof = matches!(tok.kind, TokenKind::Eof);
            tokens.push(tok);
            if is_eof {
                break;
            }
        }
        let lex_diags = asi.into_diagnostics();
        assert!(
            lex_diags.is_empty(),
            "unexpected lexer diags: {lex_diags:?}"
        );
        let (mut ast, parse_diags) = parse(source, tokens, file);
        assert!(
            parse_diags.is_empty(),
            "unexpected parser diags: {parse_diags:?}",
        );
        ast = lower_patterns(ast).unwrap();
        (ModulePath::from(module), file, ast)
    }
}

#[cfg(test)]
mod test_support;

fn arena_failure(error: crate::arena::ArenaError) -> CompilerFailure {
    error.into_compiler_failure(CompilerStage::Infer)
}

/// Rejects a dependency declaration holding a type beyond the type limits
/// before any recursive pass reads it.
pub(crate) fn check_declaration_types<'d>(
    declarations: impl IntoIterator<Item = &'d PackageDeclaration>,
) -> Result<(), CompilerFailure> {
    for declaration in declarations {
        declaration.check_type_limits().map_err(|exceeded| {
            if exceeded == crate::type_size::TypeTooLarge::Allocation {
                return CompilerFailure::Internal {
                    stage: CompilerStage::Infer,
                    span: None,
                    message: format!(
                        "could not validate package `{}`: {exceeded}",
                        declaration.package_name
                    ),
                };
            }
            CompilerFailure::Limit {
                stage: CompilerStage::Infer,
                span: None,
                message: format!(
                    "package `{}` declares a type beyond a compiler limit: {exceeded}",
                    declaration.package_name
                ),
                help: vec![
                    "rebuild the package with a compiler that enforces the same limits".into(),
                ],
            }
        })?;
    }
    Ok(())
}

/// Converts a type limit met where no source position is at hand; an enclosing
/// caller adds one with `with_span`, such as `infer_expr` or the interface
/// validation around member comparisons.
pub(super) fn type_limit_unlocated(exceeded: crate::type_size::TypeTooLarge) -> CompilerFailure {
    exceeded.into_failure(CompilerStage::Infer, None)
}

/// Converts a type limit met while inferring the source at `span`.
pub(super) fn type_limit_at(
    span: Span,
) -> impl FnOnce(crate::type_size::TypeTooLarge) -> CompilerFailure {
    move |exceeded| exceeded.into_failure(CompilerStage::Infer, Some(span))
}

/// A value an unannotated function literal's `return` gives.
pub(super) struct ReturnedValue {
    /// Original expression, used to distinguish fresh object literals from typed values.
    pub(super) source: Option<crate::ExprId>,
    /// The value's type as inferred, its literal types kept.
    pub(super) ty: Type,
    /// The value's type when it is the function's only return, a fresh
    /// literal widened (see `Inferer::widen_returned_literals`).
    pub(super) widened: Type,
    /// The literal types in `ty` known to be fresh.
    pub(super) fresh: BTreeSet<Type>,
    pub(super) span: Span,
}

impl ReturnedValue {
    /// The `undefined` a bare `return` gives.
    pub(super) fn undefined(span: Span) -> Self {
        Self {
            source: None,
            ty: Type::Undefined,
            widened: Type::Undefined,
            fresh: BTreeSet::new(),
            span,
        }
    }
}

/// A returned value as inferred: its typed node, its type with literal types
/// kept, and its type when it is the function's only return.
pub(super) struct InferredReturnValue {
    pub(super) typed: crate::ExprId,
    pub(super) ty: Type,
    pub(super) widened: Type,
}
