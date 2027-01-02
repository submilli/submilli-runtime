use std::collections::BTreeSet;

use crate::codegen::arithmetic::{Arithmetic, arithmetic_name};
use crate::codegen::bigint_pool::BigIntPool;
use crate::codegen::closures::{ClosureMeta, ClosureSig};
use crate::codegen::comparison::{Comparison, is_number, relational_name};
use crate::codegen::dependency_usage::DependencyUsage;
use crate::codegen::field_names::{GET_FIELD, GET_REQUIRED_FIELD};
use crate::codegen::function_adapters::AdapterMeta;
use crate::codegen::string_pool::StringPool;
use crate::codegen::{bounds, cast_check, throw};
use crate::{
    AccessorKind, BinOp, ClosureBody, ExprId, Intrinsic, PostfixTarget, Shape, StmtId, Type,
    TypedAst, TypedChainPart, TypedExprKind, TypedObjectFieldSource, TypedStmtKind,
    TypedSwitchValue,
};

pub struct CodegenAnalysis {
    pub string_pool: StringPool,
    pub bigint_pool: BigIntPool,
    pub dependency_usage: DependencyUsage,
    pub closure_metas: Vec<ClosureMeta>,
    pub adapter_metas: Vec<AdapterMeta>,
    /// Closure shapes named by any type the module mentions; see
    /// [`crate::codegen::closures`] for how this fits the other sources.
    pub mentioned_closure_sigs: Vec<ClosureSig>,
    pub extra_field_names: Vec<String>,
    pub(crate) held_values: bounds::HeldValues,
    adapter_seen: BTreeSet<crate::MangledName>,
    static_value_bindings: BTreeSet<crate::MangledName>,
    /// Each class's constructor parameter types, local and imported: a class
    /// read as a value (`ClassValue`) constructs through an adapter of its
    /// constructor, typed by them.
    class_constructors: std::collections::BTreeMap<crate::MangledName, ClassConstructor>,
    /// Source span of the first `FunctionRef` for each adapter, for error
    /// reporting when resolving adapter signatures after the walk.
    adapter_spans: std::collections::BTreeMap<crate::MangledName, crate::Span>,
    /// Whether the statement being walked is in a loop.
    in_loop: bool,
}

/// What a class read as a value constructs with.
#[derive(Clone)]
struct ClassConstructor {
    name: String,
    /// The constructor's parameter types.
    params: Vec<Type>,
    /// Its defaults and rest parameter, which a dynamic call applies
    /// (`call_arguments`).
    argument_metadata: Option<String>,
    extends: Option<crate::ClassExtends>,
    type_parameters: Vec<String>,
}

impl CodegenAnalysis {
    pub fn collect(
        ta: &TypedAst,
        dependencies: &[&crate::PackageDeclaration],
    ) -> Result<Self, crate::compiler_error::CompilerFailure> {
        let mut analysis = Self {
            string_pool: StringPool::default(),
            bigint_pool: BigIntPool::default(),
            dependency_usage: DependencyUsage::empty(),
            closure_metas: Vec::new(),
            adapter_metas: Vec::new(),
            mentioned_closure_sigs: Vec::new(),
            extra_field_names: Vec::new(),
            held_values: bounds::HeldValues::collect(ta)?,
            adapter_seen: BTreeSet::new(),
            static_value_bindings: collect_static_value_bindings(dependencies),
            class_constructors: collect_class_constructors(ta, dependencies)?,
            adapter_spans: std::collections::BTreeMap::new(),
            in_loop: false,
        };

        // Generated serializers also cover dependency shapes discovered later,
        // and a static-dispatch binding used as a value reads as a host object.
        for helper in ["#toJson", "#staticValue"] {
            analysis.dependency_usage.note_member(crate::mangle::extend(
                &crate::mangle::prelude("ObjectConstructor"),
                helper,
            ));
        }

        // A use of a local holding a missing read throws this message.
        for local in ta.maybe_missing_locals.values() {
            analysis.string_pool.intern_text(&local.message);
        }

        for (id, ty) in &ta.runtime_source_types {
            let span = ta
                .try_expr(*id)
                .map_err(crate::codegen::arena_failure)?
                .span;
            analysis
                .visit_type(ty)
                .map_err(|error| error.with_span(span))?;
            analysis.note_shape_member_names(ty);
            analysis
                .string_pool
                .intern_text(&cast_check::error_prefix(ty));
        }
        if !ta.runtime_source_types.is_empty() || !ta.runtime_chain_types.is_empty() {
            for text in cast_check::TYPE_TAG_STRINGS {
                analysis.string_pool.intern_text(text);
            }
            for name in [
                "numeric",
                "inc",
                "dec",
                "to_number",
                "to_index",
                "to_string",
                "member",
                "invoke",
                "property",
            ] {
                analysis
                    .dependency_usage
                    .note_value(crate::mangle::prelude(&format!("__value_{name}")));
            }
        }
        for (id, types) in &ta.runtime_chain_types {
            let span = ta
                .try_expr(*id)
                .map_err(crate::codegen::arena_failure)?
                .span;
            for ty in types {
                let ty = crate::typechecker::infer::narrowing::strip_nullish(ty);
                analysis.visit_type_at(&ty, span)?;
                analysis.note_shape_member_names(&ty);
                analysis
                    .string_pool
                    .intern_text(&cast_check::error_prefix(&ty));
            }
        }

        for shape in &ta.shapes {
            if matches!(shape, Shape::Object { .. }) {
                analysis
                    .dependency_usage
                    .collect_typed_object_stringify_host_value();
            }
            analysis.dependency_usage.note_shape(shape.clone());
        }
        // A local interface's bases may be used only by validator planning;
        // expressions and flattened primitive members don't retain that identity.
        for decl in &ta.types {
            if let crate::TypedTypeDecl::Interface(iface) = decl {
                for base in &iface.extends {
                    analysis.visit_type_at(base, iface.name.span)?;
                }
            }
        }
        for g in &ta.globals {
            analysis.visit_type_at(&g.ty, g.span)?;
        }
        // The entry shim builds the descriptors of a generic `main`'s type
        // arguments. No expression builds or tests a value of a bound's type,
        // so nothing else notes its dependencies or interns its member names
        // for the descriptor's test. The closure signature the descriptors
        // need is noted with every generic function below.
        for ty in &super::runtime_descriptors::main_type_arguments(ta) {
            analysis.visit_type(ty)?;
            analysis.note_shape_member_names(ty);
        }
        for subject in super::init_guard::guard_subjects(ta)? {
            analysis
                .dependency_usage
                .note_type(crate::mangle::prelude(subject.error_class()));
            for message in subject.messages() {
                analysis.string_pool.intern_text(&message);
            }
        }

        if throw::body_end_may_be_reached(ta) {
            analysis
                .string_pool
                .intern_text(throw::MISSING_RETURN_VALUE_MESSAGE);
        }
        for f in &ta.functions {
            for p in &f.params {
                if p.boxed {
                    analysis.note_binding_cell();
                }
                analysis
                    .visit_type(&p.ty)
                    .map_err(|error| error.with_span(p.name.span))?;
            }
            analysis.visit_type_at(&f.return_type, f.span)?;
            analysis.walk_stmt(ta, f.body)?;
        }
        for &stmt_id in &ta.top_level_statements {
            analysis.walk_stmt(ta, stmt_id)?;
        }
        for stmt_id in ta.class_body_roots() {
            analysis.walk_stmt(ta, stmt_id)?;
        }
        for expr_id in ta.class_field_initializers() {
            analysis.walk_expr(ta, expr_id)?;
        }
        analysis.resolve_adapter_signatures(ta, dependencies)?;
        if ta.function_invoke.is_some()
            || !ta.runtime_class_fields.is_empty()
            || ta.types.iter().any(|declaration| {
                matches!(declaration, crate::TypedTypeDecl::Class(class) if !class.generics.is_empty())
            })
            || ta
                .functions
                .iter()
                .any(|function| !function.generics.is_empty())
            || ta
                .runtime_class_contexts
                .values()
                .any(|contexts| !contexts.is_empty())
            || ta
                .runtime_field_guards
                .values()
                .any(|guards| !guards.is_empty())
            // A generic closure reached without type arguments binds poisoned
            // descriptors, which test as `never`.
            || super::generic_binding::binds_type_arguments(ta, dependencies)?
        {
            analysis
                .mentioned_closure_sigs
                .push(super::field_guards::signature());
        }
        if let Some(argument) = &ta.finalizer_argument {
            analysis.note_cast(&argument.target, Some(&argument.check))?;
        }
        if let Some(plan) = &ta.function_invoke {
            analysis.dependency_usage.note_value(crate::mangle::host(
                crate::runtime::JSON_MODULE_NAME,
                "decode",
            ));
            analysis.dependency_usage.collect_json_host_values();
            analysis
                .string_pool
                .intern_text(super::function_emitter::json::FUNCTION_RETURN_NOT_JSON_MESSAGE);
            for argument in &plan.arguments {
                if let crate::FunctionArgumentCheck::Checked(check) = argument {
                    analysis.note_cast(&check.target, Some(&check.check))?;
                }
            }
        }
        for guards in ta.runtime_field_guards.values() {
            for guard in guards {
                analysis.extra_field_names.push(guard.field.clone());
            }
        }
        analysis.note_narrowing_checks(ta)?;
        analysis.note_inherited_conversions(ta, dependencies)?;
        for test in ta.runtime_type_tests.values() {
            analysis.note_narrowing_test(test)?;
        }
        analysis.note_dependency_narrowing_checks(dependencies)?;
        for item in super::local_inherited_mutable_statics(ta) {
            analysis
                .dependency_usage
                .note_inherited_static_link(item.sub_global, item.parent_global);
        }

        // Imported class members can add closure adapters after dependency
        // selection, even when the source mentions no function-valued types.
        for name in [
            "__value_defaults_fit",
            "__value_invoke_defaults",
            "string_concat",
        ] {
            analysis
                .dependency_usage
                .note_value(crate::mangle::prelude(name));
        }
        analysis.dependency_usage.note_member(crate::mangle::extend(
            &crate::mangle::prelude("Number"),
            "toString",
        ));

        Ok(analysis)
    }

    /// A narrowed field's read guard throws a constant message and, when its test
    /// is structural, tests a shape; both need the same interning and imports a
    /// `Cast` gets, and neither is reachable from any expression, so no walk above
    /// finds them.
    fn note_narrowing_checks(
        &mut self,
        ta: &TypedAst,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        for decl in &ta.types {
            let crate::TypedTypeDecl::Class(class) = decl else {
                continue;
            };
            if !class.accessors.is_empty() {
                self.string_pool
                    .intern_text(throw::READ_ONLY_PROPERTY_MESSAGE);
            }
            for method in class.methods.iter().filter(|method| method.abstract_member) {
                self.string_pool
                    .intern_text(&throw::absent_method_message(&method.name.name));
            }
            if class
                .methods
                .iter()
                .any(|method| matches!(method.name.name.as_str(), "toString" | "toJson"))
            {
                self.note_conversion_dispatch()?;
            }
            for check in class
                .fields
                .iter()
                .filter_map(|f| f.narrowing_check.as_ref())
            {
                self.note_narrowing_check(check)?;
            }
        }
        Ok(())
    }

    /// A local subclass emits conversion forwarders even when the authored
    /// methods live in a dependency and no expression calls them explicitly.
    fn note_inherited_conversions(
        &mut self,
        ta: &TypedAst,
        dependencies: &[&crate::PackageDeclaration],
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        let mut parents: Vec<_> = ta
            .types
            .iter()
            .filter_map(|decl| match decl {
                crate::TypedTypeDecl::Class(class) => class.parent(),
                _ => None,
            })
            .collect();
        let mut visited = BTreeSet::new();
        while let Some(parent) = parents.pop() {
            if !visited.insert(parent) {
                continue;
            }
            let Some(symbol) = super::find_dependency_type_symbol(dependencies, parent) else {
                continue;
            };
            let crate::TypeKind::Class {
                methods, extends, ..
            } = &symbol.kind
            else {
                continue;
            };
            if methods.contains_key("toString") || methods.contains_key("toJson") {
                self.note_conversion_dispatch()?;
                return Ok(());
            }
            if let Some(extends) = extends {
                parents.push(&extends.parent);
            }
        }
        Ok(())
    }

    fn note_conversion_dispatch(&mut self) -> Result<(), crate::compiler_error::CompilerFailure> {
        self.dependency_usage.note_member(crate::mangle::extend(
            &crate::mangle::prelude("ObjectConstructor"),
            GET_FIELD,
        ));
        self.string_pool.intern_text("Value is not callable");
        self.string_pool
            .intern_text("Unbound function has no this receiver");
        self.string_pool
            .intern_text(&cast_check::error_prefix(&Type::String));
        for tag in cast_check::TYPE_TAG_STRINGS {
            self.string_pool.intern_text(tag);
        }
        self.mentioned_closure_sigs
            .push(ClosureSig::of(0, &Type::String)?);
        Ok(())
    }

    fn note_dependency_narrowing_checks(
        &mut self,
        dependencies: &[&crate::PackageDeclaration],
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        for package in dependencies {
            for symbol in package.runtime_types.values().chain(package.types.values()) {
                let crate::TypeKind::Class {
                    narrowing_checks, ..
                } = &symbol.kind
                else {
                    continue;
                };
                for check in narrowing_checks.values() {
                    self.note_narrowing_check(check)?;
                }
            }
        }
        Ok(())
    }

    fn note_narrowing_check(
        &mut self,
        check: &crate::FieldNarrowingCheck,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        self.string_pool.intern_text(&check.message);
        self.note_narrowing_test(&check.test)?;

        Ok(())
    }

    fn note_narrowing_test(
        &mut self,
        test: &crate::FieldNarrowingTest,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        match test {
            crate::FieldNarrowingTest::Shape(shape) => {
                self.visit_type(shape)?;
                self.note_shape_member_names(shape);
            }
            crate::FieldNarrowingTest::Interface(test) => {
                let shape = Type::Object {
                    more_indexes: test.more_indexes.clone(),
                    index: test.index.clone(),
                    fields: test.members.clone(),
                };
                self.visit_type(&shape)?;
                self.note_shape_member_names(&shape);
                for carrier in &test.non_shape_carriers {
                    match carrier {
                        crate::InterfaceCarrier::Function(ty) => {
                            self.visit_type(ty)?;
                        }
                        // Match-array carrier validation checks the match's own
                        // `groups` record via `emit_index_conformance`, even when
                        // the target interface declares no index signature.
                        crate::InterfaceCarrier::RegExpMatch
                        | crate::InterfaceCarrier::RegExpMatchArray => {
                            self.note_record_helpers();
                        }
                        _ => {}
                    }
                }
                // The test walks a value's class chain to the `Map` and `Set`
                // vtables (`cast_check::has_collection_carrier`), so both
                // classes are imported.
                if cast_check::has_collection_carrier(test) {
                    self.visit_type(&Type::prelude_class(
                        "Map",
                        vec![Type::Unknown, Type::Unknown],
                    ))?;
                    self.visit_type(&Type::prelude_class("Set", vec![Type::Unknown]))?;
                }
                // A class carrier's test walks to the class's vtable.
                for class in test
                    .non_shape_carriers
                    .iter()
                    .filter_map(cast_check::carrier_class)
                {
                    self.visit_type(&class.class_ref())?;
                }
            }
            crate::FieldNarrowingTest::NonNull
            | crate::FieldNarrowingTest::Substituted
            | crate::FieldNarrowingTest::Representation => {}
        };
        Ok(())
    }

    /// What checking a `__value_*` operator's result needs. Plain numbers don't
    /// go through the host.
    fn note_host_operator_result(
        &mut self,
        ta: &TypedAst,
        operands: &[ExprId],
        result_ty: &Type,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        for &operand in operands {
            let operand = ta
                .try_expr(operand)
                .map_err(crate::codegen::arena_failure)?;
            if !is_number(&operand.ty) {
                return self.note_cast(result_ty, None);
            }
        }
        Ok(())
    }

    /// What `value as target_ty` needs: its error text and, for a checked
    /// cast, the shape it tests.
    fn note_cast(
        &mut self,
        target_ty: &Type,
        check: Option<&Type>,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        self.string_pool
            .intern_text(&cast_check::error_prefix(target_ty));
        for tag in cast_check::TYPE_TAG_STRINGS {
            self.string_pool.intern_text(tag);
        }
        self.visit_type(target_ty)?;
        if let Some(check) = check {
            self.visit_type(check)?;
            self.note_shape_member_names(check);
        }
        Ok(())
    }

    /// The per-name `$string` globals the shape's field scan reads: for each
    /// property, its own name and its `get <prop>` accessor name, plus the getter
    /// closure sig the accessor branch casts to. A recorded shape reaches neither
    /// `ta.shapes` nor any expression, so a member named nowhere else in the
    /// module has no global unless this registers it — and the field-scan lookup
    /// panics rather than importing one on demand.
    ///
    /// The accessor half is interned off the *test*, not off any accessor
    /// declaration, for the reason [`Self::note_shaped_property_access`] gives:
    /// whether a value is accessor-backed is a whole-program fact, and the module
    /// running the cast need not see the class that declares the accessor.
    ///
    /// `runtime_type_is_testable` defines the recursively structural `Shape`
    /// cases. Interface descriptors are registered separately by
    /// `note_narrowing_test`, including nested member names. The arms below are
    /// therefore the remaining shape forms that can nest an object; a new
    /// nesting arm in `emit_structural_test` needs one here too.
    fn note_shape_member_names(&mut self, ty: &Type) {
        match ty.peel() {
            Type::Object {
                fields,
                index,
                more_indexes,
            } => {
                for index in crate::stored_index_signatures(index, more_indexes) {
                    self.note_record_helpers();
                    self.note_shape_member_names(&index.value);
                }
                if !fields.is_empty() {
                    self.mentioned_closure_sigs.push(
                        crate::codegen::classes::accessor_closure_sig(AccessorKind::Get),
                    );
                }
                for (name, field) in fields {
                    self.extra_field_names.push(name.clone());
                    self.extra_field_names
                        .push(crate::codegen::classes::accessor_getter_name(name));
                    self.note_shape_member_names(&field.ty);
                }
            }
            Type::Array(elem) => self.note_shape_member_names(elem),
            Type::Tuple(elems) => {
                for e in elems.all_types() {
                    self.note_shape_member_names(e);
                }
            }
            Type::Union(members) | Type::Intersection(members) => {
                for m in members {
                    self.note_shape_member_names(m);
                }
            }
            _ => {}
        }
    }

    /// A class read as a value (`ClassValue`): the module imports the class
    /// and the value helper, and builds an adapter of the class's constructor
    /// through which `new` constructs it.
    fn note_class_value(
        &mut self,
        class: &crate::MangledName,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        self.dependency_usage.note_type(class.clone());
        self.dependency_usage.note_member(crate::mangle::extend(
            &crate::mangle::prelude("ObjectConstructor"),
            "#classValue",
        ));
        let constructor = crate::mangle::extend(class, "constructor");
        if !self.adapter_seen.insert(constructor.clone()) {
            return Ok(());
        }
        let own = self.declared_class(class)?;
        let context_rows = self.class_value_context_rows(class, &own)?;
        // The rows are guard context closures, and each fixed argument is a
        // descriptor, whose test reads the type's names, classes and carriers.
        if !context_rows.is_empty() {
            self.mentioned_closure_sigs
                .push(crate::codegen::field_guards::signature());
        }
        for arg in context_rows.iter().flat_map(|row| &row.args) {
            if let crate::codegen::field_guards::ContextArgument::Fixed(ty) = arg {
                self.note_narrowing_test(&crate::FieldNarrowingTest::Shape(ty.clone()))?;
            }
        }
        let signature = class_value_constructor_type(class, &own);
        crate::codegen::closures::walk_type(&signature, &mut self.mentioned_closure_sigs)?;
        self.adapter_metas.push(AdapterMeta {
            name: own.name,
            mangled: constructor,
            signature,
            constructs: Some(crate::codegen::function_adapters::ClassConstruct {
                class: class.clone(),
                argument_metadata: own.argument_metadata,
                context_rows,
            }),
        });
        Ok(())
    }

    /// The context row each generic declaration of `class`'s chain binds when
    /// `new` constructs it through a value, which carries no type arguments:
    /// each argument its `extends` clauses fix, and a poisoned descriptor for
    /// each the class's own type parameters name (the SUB-2137 rule).
    fn class_value_context_rows(
        &self,
        class: &crate::MangledName,
        own: &ClassConstructor,
    ) -> Result<Vec<crate::codegen::field_guards::ContextRow>, crate::compiler_error::CompilerFailure>
    {
        use crate::codegen::field_guards::{ContextArgument, ContextRow};
        let mut rows = Vec::new();
        let mut declaration = class.clone();
        let mut declared = own.clone();
        // The declaration's type arguments in parameter order: the class's
        // own stay type variables.
        let mut arguments: Vec<Type> = own
            .type_parameters
            .iter()
            .map(|name| Type::TypeVar(name.clone()))
            .collect();
        for _ in 0..=self.class_constructors.len() {
            if !declared.type_parameters.is_empty() {
                let args = arguments
                    .iter()
                    .map(|arg| {
                        if crate::type_size::free_type_vars(arg).is_empty() {
                            ContextArgument::Fixed(arg.clone())
                        } else {
                            ContextArgument::Poisoned
                        }
                    })
                    .collect();
                rows.push(ContextRow {
                    class: declaration.clone(),
                    args,
                });
            }
            let Some(extends) = declared.extends.clone() else {
                return Ok(rows);
            };
            let parent = self.declared_class(&extends.parent)?;
            if extends.args.len() != parent.type_parameters.len() {
                return Err(crate::codegen::internal_failure(format!(
                    "`{declaration}` binds every type parameter of `{}`",
                    extends.parent
                )));
            }
            let bound: std::collections::BTreeMap<&str, &Type> = declared
                .type_parameters
                .iter()
                .map(String::as_str)
                .zip(&arguments)
                .collect();
            arguments = extends
                .args
                .iter()
                .map(|arg| {
                    crate::type_size::substitute_type_vars(arg, &|name| {
                        bound.get(name).map(|ty| (*ty).clone())
                    })
                })
                .collect();
            declaration = extends.parent;
            declared = parent;
        }
        Err(crate::codegen::internal_failure("a class chain is cyclic"))
    }

    fn declared_class(
        &self,
        class: &crate::MangledName,
    ) -> Result<ClassConstructor, crate::compiler_error::CompilerFailure> {
        self.class_constructors.get(class).cloned().ok_or_else(|| {
            crate::codegen::internal_failure(format!(
                "the class `{class}` read as a value is declared"
            ))
        })
    }

    /// Every type the module mentions funnels through here. `dependency_usage`
    /// needs it to import the symbols the type names; closure codegen needs the
    /// function-typed positions inside it. These are post-substitution types, so
    /// a generic instantiated with `void` contributes the sig it lowers to
    /// rather than the one its declaration spells.
    ///
    /// Call this rather than `dependency_usage.collect_type` directly —
    /// bypassing it drops the closure half silently, and the failure surfaces as
    /// an internal compiler failure far from the omission.
    fn visit_type_at(
        &mut self,
        ty: &Type,
        span: crate::Span,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        self.visit_type(ty).map_err(|error| error.with_span(span))
    }

    fn visit_type(&mut self, ty: &Type) -> Result<(), crate::compiler_error::CompilerFailure> {
        if let Type::Object {
            index,
            more_indexes,
            ..
        } = ty.peel()
        {
            for index in crate::stored_index_signatures(index, more_indexes) {
                self.note_record_helpers();
                self.visit_type(&index.value)?;
            }
        }
        self.dependency_usage.collect_type(ty);
        crate::codegen::closures::walk_type(ty, &mut self.mentioned_closure_sigs)?;

        Ok(())
    }

    fn note_record_helpers(&mut self) {
        for helper in crate::codegen::dependency_usage::RECORD_HELPERS {
            self.dependency_usage.note_member(crate::mangle::extend(
                &crate::mangle::prelude("ObjectConstructor"),
                helper,
            ));
        }
    }

    /// A read through a record's index signature throws, naming the key and
    /// `receiver`, when the key is missing and the read is typed without room
    /// for `undefined`. An index read notes it whatever its receiver, as it
    /// notes `index_error`: only a record read uses it, and an unused import
    /// costs nothing.
    fn note_missing_key(&mut self, receiver: &str) {
        self.dependency_usage
            .note_value(crate::mangle::prelude("missing_key_error"));
        // A read at a type parameter probes the key with `hasField`.
        self.dependency_usage.note_member(crate::mangle::extend(
            &crate::mangle::prelude("ObjectConstructor"),
            "#hasField",
        ));
        self.string_pool.intern_text("");
        self.string_pool.intern_text(receiver);
    }

    fn walk_stmt(
        &mut self,
        ta: &TypedAst,
        id: StmtId,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        self.note_stmt_pre(ta, id)?;
        match &ta.try_stmt(id).map_err(crate::codegen::arena_failure)?.kind {
            TypedStmtKind::Let { value, .. } | TypedStmtKind::Const { value, .. } => {
                self.walk_expr(ta, *value)?;
            }
            TypedStmtKind::If {
                condition,
                then_block,
                else_block,
            } => {
                self.walk_expr(ta, *condition)?;
                self.walk_stmt(ta, *then_block)?;
                if let Some(else_block) = else_block {
                    self.walk_stmt(ta, *else_block)?;
                }
            }
            TypedStmtKind::While { condition, body } => {
                // The desugar pass has made every loop a `while`.
                let outer = std::mem::replace(&mut self.in_loop, true);
                self.walk_expr(ta, *condition)?;
                self.walk_stmt(ta, *body)?;
                self.in_loop = outer;
            }
            TypedStmtKind::For {
                init,
                condition,
                update,
                body,
            } => {
                for init in init {
                    self.walk_stmt(ta, *init)?;
                }
                if let Some(condition) = condition {
                    self.walk_expr(ta, *condition)?;
                }
                if let Some(update) = update {
                    self.walk_stmt(ta, *update)?;
                }
                self.walk_stmt(ta, *body)?;
            }
            TypedStmtKind::ForOf { iter, body, .. } => {
                self.walk_expr(ta, *iter)?;
                self.walk_stmt(ta, *body)?;
            }
            TypedStmtKind::DoWhile { body, condition } => {
                self.walk_stmt(ta, *body)?;
                self.walk_expr(ta, *condition)?;
            }
            TypedStmtKind::Switch {
                discriminant,
                cases,
                default,
                ..
            } => {
                self.walk_expr(ta, *discriminant)?;
                for comparison in cases
                    .iter()
                    .flat_map(crate::TypedSwitchCase::label_comparisons)
                {
                    self.walk_expr(ta, comparison)?;
                }
                for case in cases {
                    self.walk_stmt(ta, case.body)?;
                }
                if let Some(default) = default {
                    self.walk_stmt(ta, *default)?;
                }
            }
            TypedStmtKind::Break | TypedStmtKind::Continue | TypedStmtKind::ReboxLocal { .. } => {}
            TypedStmtKind::Return(value) => {
                if let Some(value) = value {
                    self.walk_expr(ta, *value)?;
                }
            }
            TypedStmtKind::Expr(expr) => self.walk_expr(ta, *expr)?,
            TypedStmtKind::Block(stmts) => {
                for &stmt in stmts {
                    self.walk_stmt(ta, stmt)?;
                }
            }
            TypedStmtKind::AssignLocal { value, .. }
            | TypedStmtKind::AssignGlobal { value, .. } => self.walk_expr(ta, *value)?,
            TypedStmtKind::AssignField {
                receiver, value, ..
            } => {
                self.walk_expr(ta, *receiver)?;
                self.walk_expr(ta, *value)?;
            }
            TypedStmtKind::SuperSet { value, .. } => {
                self.walk_expr(ta, *value)?;
            }
            TypedStmtKind::AssignIndex {
                receiver,
                index,
                value,
                ..
            } => {
                self.walk_expr(ta, *receiver)?;
                self.walk_expr(ta, *index)?;
                self.walk_expr(ta, *value)?;
            }
            TypedStmtKind::NarrowRegion { source, body, .. } => {
                self.walk_expr(ta, *source)?;
                self.walk_stmt(ta, *body)?;
            }
            TypedStmtKind::Throw { value } => self.walk_expr(ta, *value)?,
            TypedStmtKind::Try {
                body,
                catches,
                finally,
            } => {
                self.walk_stmt(ta, *body)?;
                for clause in catches {
                    self.walk_stmt(ta, clause.body)?;
                }
                if let Some(finally) = finally {
                    self.walk_stmt(ta, *finally)?;
                }
            }
        }
        self.note_stmt_post(ta, id)?;
        Ok(())
    }

    fn walk_expr(
        &mut self,
        ta: &TypedAst,
        id: ExprId,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        let expr = ta.try_expr(id).map_err(crate::codegen::arena_failure)?;
        self.note_expr_pre(ta, id)
            .map_err(|error| error.with_span(expr.span))?;
        let _: () = match &expr.kind {
            TypedExprKind::Call { args, .. }
            | TypedExprKind::VirtualCall { args, .. }
            | TypedExprKind::SuperCtorCall { args, .. }
            | TypedExprKind::SuperMethodCall { args, .. }
            | TypedExprKind::IntrinsicCall { args, .. } => {
                if args.is_empty() {
                    self.walk_authored_call_arguments(ta, expr.span)?;
                } else {
                    for &arg in args {
                        self.walk_expr(ta, arg)?;
                    }
                }
            }
            TypedExprKind::CallClosure {
                receiver,
                type_args: _,
                callee,
                args,
            } => {
                self.walk_expr(ta, *callee)?;
                if let Some(receiver) = receiver {
                    self.walk_expr(ta, *receiver)?;
                }
                if args.is_empty() {
                    self.walk_authored_call_arguments(ta, expr.span)?;
                } else {
                    for &arg in args {
                        self.walk_expr(ta, arg)?;
                    }
                }
            }
            TypedExprKind::GenericCall {
                args, type_args, ..
            } => {
                self.mentioned_closure_sigs
                    .push(super::field_guards::signature());
                for ty in type_args {
                    self.visit_type(ty)?;
                }
                if args.is_empty() {
                    self.walk_authored_call_arguments(ta, expr.span)?;
                } else {
                    for arg in args {
                        self.walk_expr(ta, arg.expr)?;
                    }
                }
            }
            TypedExprKind::Closure { body, .. } => match *body {
                ClosureBody::Expr(expr) => self.walk_expr(ta, expr)?,
                ClosureBody::Block(stmt) => self.walk_stmt(ta, stmt)?,
            },
            TypedExprKind::Binary { lhs, rhs, .. } => {
                self.walk_expr(ta, *lhs)?;
                self.walk_expr(ta, *rhs)?;
            }
            TypedExprKind::EffectThen { effect, result } => {
                self.walk_expr(ta, *effect)?;
                self.walk_expr(ta, *result)?;
            }
            TypedExprKind::Sequence { stmts, result } => {
                for &stmt in stmts {
                    self.walk_stmt(ta, stmt)?;
                }
                self.walk_expr(ta, *result)?;
            }
            TypedExprKind::Unary { operand, .. }
            | TypedExprKind::TypeofTag { value: operand, .. }
            | TypedExprKind::InstanceOf { value: operand, .. }
            | TypedExprKind::NonNullAssert { value: operand }
            | TypedExprKind::InstantiateFunction { value: operand, .. } => {
                self.walk_expr(ta, *operand)?;
            }
            TypedExprKind::MethodCall {
                receiver,
                iface,
                member,
                args,
                ..
            } => {
                self.walk_expr(ta, *receiver)?;
                if (args.is_empty()
                    || self.runs_signature_live(ta, *receiver, iface, member)?
                    || method_dispatches_live(ta, *receiver, iface)?)
                    && let Some(authored) = ta.authored_call_arguments(expr.span)
                {
                    for element in authored {
                        self.walk_expr(ta, element.expr_id())?;
                    }
                } else {
                    for &arg in args {
                        self.walk_expr(ta, arg)?;
                    }
                }
            }
            TypedExprKind::GenericMethodCall {
                receiver,
                iface,
                member,
                args,
                ..
            } => {
                self.walk_expr(ta, *receiver)?;
                if (args.is_empty()
                    || self.runs_signature_live(ta, *receiver, iface, member)?
                    || method_dispatches_live(ta, *receiver, iface)?)
                    && let Some(authored) = ta.authored_call_arguments(expr.span)
                {
                    for element in authored {
                        self.walk_expr(ta, element.expr_id())?;
                    }
                } else {
                    for arg in args {
                        self.walk_expr(ta, arg.expr)?;
                    }
                }
            }
            TypedExprKind::ObjectLiteral { members, .. } => {
                for member in members {
                    for expression in member.expressions() {
                        self.walk_expr(ta, expression)?;
                    }
                }
            }
            TypedExprKind::ArrayLiteral { elements, .. } => {
                for elem in elements {
                    self.walk_expr(ta, elem.expr_id())?;
                }
            }
            TypedExprKind::TupleLiteral { elements, .. } => {
                for &elem in elements {
                    self.walk_expr(ta, elem)?;
                }
            }
            TypedExprKind::FieldAccess { receiver, .. }
            | TypedExprKind::DeleteField { receiver, .. }
            | TypedExprKind::InterfacePropertyAccess { receiver, .. } => {
                self.walk_expr(ta, *receiver)?;
            }
            TypedExprKind::IndexAccess { receiver, index } => {
                self.walk_expr(ta, *receiver)?;
                self.walk_expr(ta, *index)?;
            }
            TypedExprKind::Narrowed { source, inner, .. } => {
                self.walk_expr(ta, *source)?;
                self.walk_expr(ta, *inner)?;
            }
            TypedExprKind::Ternary { cond, then_, else_ } => {
                self.walk_expr(ta, *cond)?;
                self.walk_expr(ta, *then_)?;
                self.walk_expr(ta, *else_)?;
            }
            TypedExprKind::NullishCoalesce { lhs, rhs } => {
                self.walk_expr(ta, *lhs)?;
                self.walk_expr(ta, *rhs)?;
            }
            TypedExprKind::OptionalChain { base, parts } => {
                self.walk_expr(ta, *base)?;
                let mut actual_receiver_ty = &ta
                    .try_expr(*base)
                    .map_err(crate::codegen::arena_failure)?
                    .ty;
                for part in parts {
                    match part {
                        TypedChainPart::Index { idx, .. } => self.walk_expr(ta, *idx)?,
                        TypedChainPart::Call { args, span, .. } => {
                            if args.is_empty() {
                                self.walk_authored_call_arguments(ta, *span)?;
                            } else {
                                for &arg in args {
                                    self.walk_expr(ta, arg)?;
                                }
                            }
                        }
                        TypedChainPart::MethodCall {
                            iface,
                            member,
                            args,
                            span,
                            ..
                        } => {
                            let walk_authored = args.is_empty()
                                || !crate::codegen::is_host_package(iface.as_str())
                                || (actual_receiver_ty == &Type::Unknown
                                    && crate::codegen::runtime_values::dynamic_member_interface(
                                        iface,
                                    ))
                                || member.is_call_signature();
                            if walk_authored
                                && let Some(authored) = ta.authored_call_arguments(*span)
                            {
                                for element in authored {
                                    self.walk_expr(ta, element.expr_id())?;
                                }
                            } else {
                                for &arg in args {
                                    self.walk_expr(ta, arg)?;
                                }
                            }
                        }
                        TypedChainPart::Field { .. }
                        | TypedChainPart::InterfaceProperty { .. }
                        | TypedChainPart::NonNull { .. }
                        | TypedChainPart::Constraint { .. } => {}
                    }
                    actual_receiver_ty = part.result_ty();
                }
            }
            TypedExprKind::PostfixUnary { target, .. } => match target {
                PostfixTarget::Field { receiver, .. } => self.walk_expr(ta, *receiver)?,
                PostfixTarget::Index {
                    receiver, index, ..
                } => {
                    self.walk_expr(ta, *receiver)?;
                    self.walk_expr(ta, *index)?;
                }
                PostfixTarget::Local { .. } | PostfixTarget::Global { .. } => {}
            },
            TypedExprKind::Cast { value, .. } => self.walk_expr(ta, *value)?,
            TypedExprKind::Number(_)
            | TypedExprKind::BigInt(_)
            | TypedExprKind::String(_)
            | TypedExprKind::Boolean(_)
            | TypedExprKind::Null
            | TypedExprKind::Undefined
            | TypedExprKind::This
            | TypedExprKind::Regex { .. }
            | TypedExprKind::TemplateObject { .. }
            | TypedExprKind::LocalRef { .. }
            | TypedExprKind::LocalNarrowRef { .. }
            | TypedExprKind::GlobalRef { .. }
            | TypedExprKind::FunctionRef { .. }
            | TypedExprKind::ClassValue { .. }
            | TypedExprKind::PrivateStaticDefined { .. }
            | TypedExprKind::SuperGet { .. }
            | TypedExprKind::NumberEnumMember { .. }
            | TypedExprKind::StringEnumMember { .. } => {}
        };
        Ok(())
    }

    fn note_stmt_pre(
        &mut self,
        ta: &TypedAst,
        id: StmtId,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        let stmt = ta.try_stmt(id).map_err(crate::codegen::arena_failure)?;
        if matches!(
            stmt.kind,
            TypedStmtKind::Let { boxed: true, .. }
                | TypedStmtKind::AssignLocal { boxed: true, .. }
                | TypedStmtKind::ReboxLocal { .. }
        ) {
            self.note_binding_cell();
        }
        let _: () = match &stmt.kind {
            TypedStmtKind::Let { ty, .. } | TypedStmtKind::Const { ty, .. } => {
                self.visit_type_at(ty, stmt.span)?;
            }
            TypedStmtKind::ForOf { element_ty, .. } => {
                self.visit_type_at(element_ty, stmt.span)?;
            }
            TypedStmtKind::Switch {
                discriminant_ty,
                cases,
                ..
            } => {
                self.visit_type_at(discriminant_ty, stmt.span)?;
                for case in cases {
                    for value in &case.values {
                        if let TypedSwitchValue::Enum { enum_name, .. } = value {
                            self.dependency_usage.note_type(enum_name.clone());
                        }
                    }
                }
            }
            TypedStmtKind::AssignLocal { target_ty, .. } => {
                self.visit_type_at(target_ty, stmt.span)?;
            }
            TypedStmtKind::AssignGlobal {
                mangled, target_ty, ..
            } => {
                self.dependency_usage.note_value(mangled.clone());
                self.visit_type_at(target_ty, stmt.span)?;
            }
            TypedStmtKind::AssignField { receiver, name, .. } => {
                let receiver_ty = ta
                    .source_type(*receiver)
                    .map_err(crate::codegen::arena_failure)?;
                // A prelude interface's host setter, if it declares one; an
                // unused name imports nothing.
                if let Some(iface) = crate::codegen::host_property_iface(receiver_ty) {
                    self.dependency_usage.note_member(crate::mangle::extend(
                        &iface,
                        &crate::mangle::property_setter(&name.name),
                    ));
                }
                if crate::codegen::may_hold_builtin_value(receiver_ty)
                    || crate::codegen::field_write_needs_dynamic_receiver(receiver_ty)
                {
                    self.note_record_helpers();
                }
                self.extra_field_names.push(name.name.clone());
                self.note_shaped_property_access(receiver_ty, &name.name, AccessorKind::Set);
            }
            TypedStmtKind::SuperSet { owner, .. } => {
                self.dependency_usage.note_type(owner.clone());
            }
            TypedStmtKind::AssignIndex {
                receiver, elem_ty, ..
            } => {
                let receiver_ty = ta
                    .source_type(*receiver)
                    .map_err(crate::codegen::arena_failure)?;
                if receiver_ty.indexes_by_name() {
                    self.note_record_helpers();
                } else if !matches!(receiver_ty.lowered(), Type::Uint8Array) {
                    self.dependency_usage.note_member(crate::mangle::extend(
                        &crate::mangle::prelude("Array"),
                        "append",
                    ));
                    self.string_pool
                        .intern_text(crate::runtime::array_storage::FROZEN_ARRAY_WRITE);
                }
                self.visit_type_at(elem_ty, stmt.span)?;
                self.note_index_check(ta, Some(*receiver))?;
            }
            TypedStmtKind::NarrowRegion { cast_info, .. } => {
                self.visit_type_at(&cast_info.from_ty, stmt.span)?;
                self.visit_type_at(&cast_info.to_ty, stmt.span)?;
            }
            TypedStmtKind::Try { catches, .. } => {
                // A cross-package subclass used only in a catch annotation
                // still needs its class reconstructed.
                for clause in catches {
                    self.visit_type_at(&clause.ty, stmt.span)?;
                }
            }
            TypedStmtKind::If { .. }
            | TypedStmtKind::While { .. }
            | TypedStmtKind::For { .. }
            | TypedStmtKind::DoWhile { .. }
            | TypedStmtKind::Break
            | TypedStmtKind::Continue
            | TypedStmtKind::ReboxLocal { .. }
            | TypedStmtKind::Return(_)
            | TypedStmtKind::Expr(_)
            | TypedStmtKind::Block(_)
            | TypedStmtKind::Throw { .. } => {}
        };
        Ok(())
    }

    fn note_stmt_post(
        &mut self,
        ta: &TypedAst,
        id: StmtId,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        let _: () = if let TypedStmtKind::Switch { cases, .. } =
            &ta.try_stmt(id).map_err(crate::codegen::arena_failure)?.kind
        {
            for case in cases {
                for value in &case.values {
                    match value {
                        TypedSwitchValue::String { value, .. } => {
                            self.string_pool.intern_text(value);
                        }
                        TypedSwitchValue::Enum {
                            value: crate::EnumVariantPayload::String(text),
                            ..
                        } => {
                            self.string_pool.intern_text(text);
                        }
                        _ => {}
                    }
                }
            }
        };
        Ok(())
    }

    fn note_expr_pre(
        &mut self,
        ta: &TypedAst,
        id: ExprId,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        let expr = ta.try_expr(id).map_err(crate::codegen::arena_failure)?;
        let has_binding_cell = match &expr.kind {
            TypedExprKind::LocalRef { boxed: true, .. }
            | TypedExprKind::PostfixUnary {
                target: PostfixTarget::Local { boxed: true, .. },
                ..
            } => true,
            TypedExprKind::Closure {
                params, captured, ..
            } => {
                params.iter().any(|param| param.boxed)
                    || captured.iter().any(|capture| capture.boxed)
            }
            _ => false,
        };
        if has_binding_cell {
            self.note_binding_cell();
        }
        if matches!(
            expr.kind,
            TypedExprKind::IndexAccess { .. }
                | TypedExprKind::Binary {
                    op: crate::BinOp::In,
                    ..
                }
        ) {
            self.note_record_helpers();
        }
        if matches!(expr.kind, TypedExprKind::PostfixUnary { .. }) {
            self.note_record_helpers();
        }
        self.visit_type(&expr.ty)
            .map_err(|error| error.with_span(expr.span))?;
        let _: () = match &expr.kind {
            TypedExprKind::String(text) => {
                self.string_pool.record_expr(id, text);
            }
            TypedExprKind::StringEnumMember {
                enum_mangled,
                value,
                ..
            } => {
                self.string_pool.record_expr(id, value);
                self.dependency_usage.note_type(enum_mangled.clone());
            }
            TypedExprKind::BigInt(digits) => {
                self.bigint_pool.intern_digits(digits)?;
                self.dependency_usage
                    .collect_bigint_host_value("fromNumber");
            }
            TypedExprKind::GlobalRef { mangled, .. } => {
                self.dependency_usage.note_value(mangled.clone());
            }
            TypedExprKind::FunctionRef { name, mangled } => {
                self.dependency_usage.note_value(mangled.clone());
                if self.adapter_seen.insert(mangled.clone()) {
                    self.adapter_spans.insert(mangled.clone(), expr.span);
                    self.adapter_metas.push(AdapterMeta {
                        name: name.name.clone(),
                        mangled: mangled.clone(),
                        signature: expr.ty.clone(),
                        constructs: None,
                    });
                }
            }
            TypedExprKind::ClassValue { class } => self.note_class_value(class)?,
            TypedExprKind::NumberEnumMember { enum_mangled, .. } => {
                self.dependency_usage.note_type(enum_mangled.clone());
            }
            TypedExprKind::Binary { op, lhs, rhs } => {
                if let Some(name) = arithmetic_name(*op) {
                    let lhs = ta.try_expr(*lhs).map_err(crate::codegen::arena_failure)?;
                    let rhs = ta.try_expr(*rhs).map_err(crate::codegen::arena_failure)?;
                    if matches!(
                        Arithmetic::of(&expr.ty, &lhs.ty, &rhs.ty),
                        Some(Arithmetic::Values)
                    ) {
                        self.dependency_usage
                            .note_value(crate::mangle::prelude(&format!("__value_{name}")));
                        self.note_cast(&expr.ty, None)?;
                    }
                }
                if let Some(name) = relational_name(*op) {
                    let lhs = ta.try_expr(*lhs).map_err(crate::codegen::arena_failure)?;
                    let rhs = ta.try_expr(*rhs).map_err(crate::codegen::arena_failure)?;
                    if matches!(Comparison::of(&lhs.ty, &rhs.ty), Comparison::Values) {
                        self.dependency_usage
                            .note_value(crate::mangle::prelude(&format!("__value_{name}")));
                    }
                }
                if let Some(name) = op.bitwise_name() {
                    self.dependency_usage
                        .note_value(crate::mangle::prelude(&format!("__value_{name}")));
                    self.note_host_operator_result(ta, &[*lhs, *rhs], &expr.ty)?;
                    // The inline ToInt32 falls back to `x | 0` for huge values.
                    self.dependency_usage
                        .note_value(crate::mangle::prelude("__value_bitor"));
                }
                if matches!(op, BinOp::Pow) && is_number(&expr.ty) {
                    self.dependency_usage
                        .note_value(crate::runtime::prelude::math::math_key("pow"));
                }
                if expr.ty.is_bigint() {
                    match op {
                        BinOp::Add => self.dependency_usage.collect_bigint_host_value("add"),
                        BinOp::Sub => self.dependency_usage.collect_bigint_host_value("sub"),
                        BinOp::Mul => self.dependency_usage.collect_bigint_host_value("mul"),
                        BinOp::Div => self.dependency_usage.collect_bigint_host_value("div"),
                        BinOp::Rem => self.dependency_usage.collect_bigint_host_value("mod"),
                        BinOp::Pow => self.dependency_usage.collect_bigint_host_value("pow"),
                        BinOp::Eq
                        | BinOp::BitAnd
                        | BinOp::BitOr
                        | BinOp::BitXor
                        | BinOp::Shl
                        | BinOp::Shr
                        | BinOp::UnsignedShr
                        | BinOp::NotEq
                        | BinOp::Lt
                        | BinOp::Gt
                        | BinOp::Le
                        | BinOp::Ge
                        | BinOp::And
                        | BinOp::Or
                        | BinOp::In
                        | BinOp::NullishCoalesce => {}
                    }
                }
                if may_be_bigint(&ta.try_expr(*lhs).map_err(crate::codegen::arena_failure)?.ty)
                    && matches!(
                        op,
                        BinOp::Eq | BinOp::NotEq | BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge
                    )
                {
                    self.dependency_usage.collect_bigint_host_value("cmp");
                }
                let lhs = ta.try_expr(*lhs).map_err(crate::codegen::arena_failure)?;
                let presence_key = match (&lhs.kind, lhs.ty.peel()) {
                    (TypedExprKind::String(name), _) | (_, Type::StringLiteral(name)) => Some(name),
                    _ => None,
                };
                if matches!(op, BinOp::In)
                    && let Some(name) = presence_key
                {
                    self.extra_field_names.push(name.clone());
                    self.extra_field_names
                        .push(crate::codegen::classes::accessor_getter_name(name));
                    self.extra_field_names
                        .push(crate::codegen::classes::accessor_setter_name(name));
                    for kind in [AccessorKind::Get, AccessorKind::Set] {
                        self.mentioned_closure_sigs
                            .push(crate::codegen::classes::accessor_closure_sig(kind));
                    }
                }
            }
            TypedExprKind::Unary { op, operand } => {
                if !matches!(op, crate::UnOp::Not) {
                    self.note_host_operator_result(ta, &[*operand], &expr.ty)?;
                }
                if matches!(op, crate::UnOp::BitNot) {
                    self.dependency_usage
                        .note_value(crate::mangle::prelude("__value_bitnot"));
                    self.dependency_usage
                        .note_value(crate::mangle::prelude("__value_bitor"));
                }
                let operand_ty = ta
                    .try_expr(*operand)
                    .map_err(crate::codegen::arena_failure)?
                    .ty
                    .peel();
                if matches!(op, crate::UnOp::Neg) && may_be_bigint(operand_ty) {
                    self.dependency_usage.collect_bigint_host_value("neg");
                }
                if let Some(name) = match op {
                    crate::UnOp::Pos => Some("pos"),
                    crate::UnOp::Neg => Some("neg"),
                    _ => None,
                } {
                    self.dependency_usage
                        .note_value(crate::mangle::prelude(&format!("__value_{name}")));
                }
            }
            TypedExprKind::Call { mangled, .. } | TypedExprKind::GenericCall { mangled, .. } => {
                self.dependency_usage.note_value(mangled.clone());
            }
            TypedExprKind::VirtualCall { target, tool, .. } => {
                self.dependency_usage
                    .note_value(crate::mangle::host(&target.package_name(), tool));
                self.dependency_usage
                    .note_value(crate::mangle::host(target.host_module(), "call"));
                if !matches!(expr.ty.peel(), Type::String) {
                    self.dependency_usage.collect_json_host_values();
                }
            }
            TypedExprKind::IntrinsicCall { kind, args } => match kind {
                Intrinsic::JsonParse => {
                    self.dependency_usage.collect_json_host_values();
                }
                Intrinsic::JsonStringify => {
                    self.dependency_usage.collect_json_host_values();
                    for message in super::function_emitter::json::NO_JSON_TEXT_MESSAGES {
                        self.string_pool.intern_text(message);
                    }
                }
                Intrinsic::BigIntFromString => {
                    self.dependency_usage
                        .collect_bigint_host_value("fromString");
                    if let Some(&arg) = args.first()
                        && matches!(
                            ta.try_expr(arg).map_err(crate::codegen::arena_failure)?.ty,
                            Type::Unknown
                        )
                    {
                        self.dependency_usage
                            .note_value(crate::mangle::prelude("__value_to_string"));
                    }
                }
                Intrinsic::ToString => {
                    self.dependency_usage
                        .note_value(crate::mangle::prelude("__value_to_string"));
                }
                Intrinsic::ToObject => {
                    self.dependency_usage.note_member(crate::mangle::extend(
                        &crate::mangle::prelude("ObjectConstructor"),
                        "#toObject",
                    ));
                }
                Intrinsic::Assert => {}
            },
            TypedExprKind::MethodCall {
                receiver,
                iface,
                member,
                args,
                ..
            } => {
                self.note_method_call(ta, id, *receiver, iface, member, args.len())?;
            }
            TypedExprKind::GenericMethodCall {
                receiver,
                iface,
                member,
                type_args,
                args,
                ..
            } => {
                self.note_call_type_args(type_args, expr.span)?;
                self.note_method_call(ta, id, *receiver, iface, member, args.len())?;
            }
            TypedExprKind::InterfacePropertyAccess {
                receiver,
                iface,
                name,
            } => {
                self.dependency_usage
                    .note_member(crate::mangle::extend(iface, &name.name));
                let receiver_ty = ta
                    .source_type(*receiver)
                    .map_err(crate::codegen::arena_failure)?;
                if crate::codegen::runtime_values::is_wrapper_interface_receiver(receiver_ty, iface)
                {
                    self.string_pool.intern_text(iface.as_str());
                    self.string_pool.intern_text(&name.name);
                    self.extra_field_names.push(name.name.clone());
                    self.note_live_property_access();
                }
            }
            TypedExprKind::ObjectLiteral { fields, members } => {
                if members
                    .iter()
                    .any(|m| matches!(m, crate::TypedObjectMember::Computed { .. }))
                {
                    self.note_record_helpers();
                }
                if members.iter().any(|member| {
                    matches!(
                        member,
                        crate::TypedObjectMember::Spread { .. }
                            | crate::TypedObjectMember::Computed { .. }
                    )
                }) {
                    self.dependency_usage.note_member(crate::mangle::extend(
                        &crate::mangle::prelude("ObjectConstructor"),
                        "#spread",
                    ));
                }
                for member in members {
                    if let crate::TypedObjectMember::Spread { source, .. } = member
                        && let Some(omitted) = ta.spread_omitted_fields.get(source)
                    {
                        self.extra_field_names.extend(omitted.iter().cloned());
                    }
                }
                for field in fields {
                    let mut source = Some(&field.source);
                    while let Some(TypedObjectFieldSource::Spread {
                        source_ty,
                        field_name,
                        fallback,
                        ..
                    }) = source
                    {
                        self.visit_type(source_ty)?;
                        // A spread read by name looks its field up by name and
                        // also needs member names from the source shape.
                        self.extra_field_names.push(field_name.clone());
                        self.note_shape_member_names(source_ty);
                        source = fallback.as_deref();
                    }
                }
            }
            TypedExprKind::ArrayLiteral { element_ty, .. } => {
                self.visit_type(element_ty)?;
            }
            TypedExprKind::TupleLiteral { element_types, .. } => {
                for ty in element_types {
                    self.visit_type(ty)?;
                }
            }
            TypedExprKind::DeleteField { name, .. } => {
                self.extra_field_names.push(name.name.clone());
                self.dependency_usage.note_member(crate::mangle::extend(
                    &crate::mangle::prelude("ObjectConstructor"),
                    "#deleteField",
                ));
            }
            TypedExprKind::FieldAccess {
                receiver,
                name,
                private_name: _,
            } => {
                self.extra_field_names.push(name.name.clone());
                let receiver_ty = ta
                    .source_type(*receiver)
                    .map_err(crate::codegen::arena_failure)?;
                if ta.has_string_index(receiver_ty) {
                    self.note_missing_key(&bounds::receiver_name(
                        ta,
                        &self.held_values,
                        *receiver,
                    )?);
                }
                self.note_shaped_property_access(receiver_ty, &name.name, AccessorKind::Get);
                if !expr.ty.is_void() && !matches!(expr.ty.lowered(), Type::Unknown) {
                    self.note_cast(&expr.ty, Some(&expr.ty))?;
                }
            }
            TypedExprKind::IndexAccess { receiver, .. } => {
                self.note_index_check(ta, Some(*receiver))?;
                self.note_missing_key(&bounds::receiver_name(ta, &self.held_values, *receiver)?);
                self.note_string_index(
                    ta.source_type(*receiver)
                        .map_err(crate::codegen::arena_failure)?,
                    bounds::receiver_name(ta, &self.held_values, *receiver)?,
                );
            }
            TypedExprKind::Closure {
                generics,
                runtime_generics,
                params,
                captured,
                body,
                return_type,
            } => {
                self.closure_metas.push(ClosureMeta {
                    this_type: ta.closure_this.get(&id).cloned(),
                    generics: generics.clone(),
                    self_name: ta.closure_names.get(&id).cloned(),
                    runtime_generics: runtime_generics.clone(),
                    expr_id: id,
                    signature: expr.ty.clone(),
                    captured: captured.clone(),
                    params: params.clone(),
                    body: body.clone(),
                    return_type: return_type.clone(),
                });
                for p in params {
                    self.visit_type(&p.ty)?;
                }
                self.visit_type(return_type)?;
            }
            TypedExprKind::Narrowed { cast_info, .. } => {
                self.visit_type(&cast_info.from_ty)?;
                self.visit_type(&cast_info.to_ty)?;
            }
            TypedExprKind::OptionalChain { base, parts } => {
                self.note_chain_parts(ta, id, *base, parts)?;
            }
            TypedExprKind::PostfixUnary { target, .. } => match target {
                PostfixTarget::Local { .. } => {
                    self.note_postfix_target(&expr.ty)?;
                }
                PostfixTarget::Global { mangled, .. } => {
                    self.dependency_usage.note_value(mangled.clone());
                    self.note_postfix_target(&expr.ty)?;
                }
                PostfixTarget::Field {
                    receiver,
                    name,
                    target_ty,
                    private_name: _,
                } => {
                    self.note_postfix_target(&expr.ty)?;
                    if !target_ty.is_void() && !matches!(target_ty.lowered(), Type::Unknown) {
                        self.note_cast(target_ty, Some(target_ty))?;
                    }
                    self.note_missing_key(&bounds::receiver_name(
                        ta,
                        &self.held_values,
                        *receiver,
                    )?);
                    self.string_pool.intern_text(&name.name);
                    self.extra_field_names.push(name.name.clone());
                    let receiver_ty = ta
                        .source_type(*receiver)
                        .map_err(crate::codegen::arena_failure)?;
                    self.note_shaped_property_access(receiver_ty, &name.name, AccessorKind::Get);
                    self.note_shaped_property_access(receiver_ty, &name.name, AccessorKind::Set);
                    if crate::codegen::may_hold_builtin_value(receiver_ty) {
                        self.note_record_helpers();
                    }
                    if let Some(iface) = crate::codegen::host_property_iface(receiver_ty) {
                        self.dependency_usage
                            .note_member(crate::mangle::extend(&iface, &name.name));
                        self.dependency_usage.note_member(crate::mangle::extend(
                            &iface,
                            &crate::mangle::property_setter(&name.name),
                        ));
                    }
                }
                PostfixTarget::Index {
                    receiver, elem_ty, ..
                } => {
                    self.note_postfix_target(elem_ty)?;
                    self.string_pool
                        .intern_text(crate::runtime::array_storage::FROZEN_ARRAY_WRITE);
                    self.note_index_check(ta, Some(*receiver))?;
                    self.note_missing_key(&bounds::receiver_name(
                        ta,
                        &self.held_values,
                        *receiver,
                    )?);
                }
            },
            TypedExprKind::NonNullAssert { .. } => {
                self.string_pool.intern_text(throw::NON_NULL_ASSERT_MESSAGE);
            }
            TypedExprKind::InstantiateFunction { type_args, .. } => {
                self.note_call_type_args(type_args, expr.span)?;
            }
            TypedExprKind::Cast {
                target_ty, check, ..
            } => self.note_cast(target_ty, check.as_deref())?,
            TypedExprKind::Regex { source, flags } => {
                self.string_pool.intern_text(source);
                self.string_pool.intern_text(flags);
            }
            TypedExprKind::TemplateObject { cooked, raw } => {
                for text in cooked.iter().flatten().chain(raw) {
                    self.string_pool.intern_text(text);
                }
            }
            TypedExprKind::This => {
                self.string_pool
                    .intern_text("Unbound function has no this receiver");
                self.string_pool
                    .intern_text(&cast_check::error_prefix(&expr.ty));
                for tag in cast_check::TYPE_TAG_STRINGS {
                    self.string_pool.intern_text(tag);
                }
            }
            TypedExprKind::CallClosure {
                callee, type_args, ..
            } => {
                self.note_call_type_args(type_args, expr.span)?;
                self.dependency_usage
                    .note_value(crate::mangle::prelude("__value_invoke_defaults"));
                self.string_pool.intern_text(&cast_check::error_prefix(
                    ta.source_type(*callee)
                        .map_err(crate::codegen::arena_failure)?,
                ));
                for tag in cast_check::TYPE_TAG_STRINGS {
                    self.string_pool.intern_text(tag);
                }
            }
            TypedExprKind::InstanceOf { class, .. } => {
                // `ref.test (ref $Foo)` needs the class's type (and its rec group, for an
                // imported class) pulled into the dependency set; `expr.ty` is just `boolean`.
                self.visit_type(class)?;
            }
            TypedExprKind::SuperMethodCall { owner, .. }
            | TypedExprKind::SuperGet { owner, .. } => {
                self.dependency_usage.note_type(owner.clone());
                if !expr.ty.is_void() && !matches!(expr.ty.lowered(), Type::Unknown) {
                    self.note_cast(&expr.ty, Some(&expr.ty))?;
                }
            }
            TypedExprKind::Number(_)
            | TypedExprKind::Boolean(_)
            | TypedExprKind::Null
            | TypedExprKind::Undefined
            | TypedExprKind::EffectThen { .. }
            | TypedExprKind::Sequence { .. }
            | TypedExprKind::LocalRef { .. }
            | TypedExprKind::LocalNarrowRef { .. }
            | TypedExprKind::PrivateStaticDefined { .. }
            | TypedExprKind::TypeofTag { .. }
            | TypedExprKind::Ternary { .. }
            | TypedExprKind::NullishCoalesce { .. } => {}
            TypedExprKind::SuperCtorCall { .. } => {
                if self.in_loop {
                    self.dependency_usage
                        .note_type(crate::mangle::prelude("ReferenceError"));
                    self.string_pool
                        .intern_text(throw::SUPER_CALLED_AGAIN_MESSAGE);
                }
            }
        };
        Ok(())
    }

    /// A method call notes its member for imports and, when it dispatches
    /// through an object shape, the sig that dispatch builds.
    fn note_method_call(
        &mut self,
        ta: &TypedAst,
        call_id: ExprId,
        receiver: ExprId,
        iface: &crate::MangledName,
        member: &crate::Member,
        arity: usize,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        let ret = &ta
            .try_expr(call_id)
            .map_err(crate::codegen::arena_failure)?
            .ty;
        let authored_ret = ta
            .source_type(call_id)
            .map_err(crate::codegen::arena_failure)?;
        let receiver_ty = ta
            .source_type(receiver)
            .map_err(crate::codegen::arena_failure)?;
        self.string_pool.intern_text(iface.as_str());
        self.dependency_usage.note_member(member.symbol(iface));
        self.string_pool.intern_text("Value is not callable");
        self.string_pool
            .intern_text("Unbound function has no this receiver");
        if let Some(name) = member.as_named() {
            self.string_pool.intern_text(&name.name);
            self.extra_field_names.push(name.name.clone());
        }
        // A signature of anything but a prelude binding goes through the live
        // value; a call or an error constructor casts the callee and its
        // result.
        if member.as_named().is_none() && !self.is_static_value_binding(ta, receiver)? {
            self.note_live_member_call(crate::codegen::function_emitter::expr::live_member_helper(
                member.key(),
            ));
            if self.runs_signature_live(ta, receiver, iface, member)? {
                self.note_cast(receiver_ty, Some(receiver_ty))?;
                if !ret.is_void() && !matches!(ret.lowered(), Type::Unknown) {
                    self.note_cast(ret, Some(ret))?;
                }
            }
        }
        if let Some(checked) = crate::codegen::function_emitter::expr::predicate_return_check_shape(
            iface,
            member.key(),
            receiver_ty,
            authored_ret,
        ) {
            self.note_cast(authored_ret, Some(&checked))?;
        }
        if crate::codegen::runtime_values::method_dispatches_live(receiver_ty, iface) {
            self.note_live_member_call("__value_member");
        }
        self.note_shape_dispatch(receiver_ty, arity, ret)?;

        Ok(())
    }

    /// The prelude helpers a call through `emit_live_member_call` calls:
    /// the member `lookup` (see `live_member_helper`), then the
    /// invocation.
    fn note_live_member_call(&mut self, lookup: &'static str) {
        for helper in [lookup, "__value_invoke"] {
            self.dependency_usage
                .note_value(crate::mangle::prelude(helper));
        }
    }

    /// The prelude helper a property read through `emit_live_property`
    /// calls.
    fn note_live_property_access(&mut self) {
        self.dependency_usage
            .note_value(crate::mangle::prelude("__value_property"));
    }

    /// A method reached through an `$ObjectShape` receiver dispatches as a
    /// closure field, and codegen builds that closure's sig from the *call
    /// site* — arity plus return type — rather than from any type in scope
    /// (`emit_interface_method_via_shape_with_receiver_on_stack`). Nothing else
    /// records it: `walk_type` on an `InterfaceRef` visits type arguments only,
    /// and a `void` return contributes no type at all.
    ///
    /// Classes and interfaces carry mutable method payloads. A method on
    /// an anonymous object type is a function-typed field, so it lowers to a
    /// property read followed by a closure call, never to method dispatch.
    fn note_shape_dispatch(
        &mut self,
        receiver_ty: &Type,
        arity: usize,
        ret: &Type,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        // A structural method can live on a constructor closure as well as
        // an object shape. Its property lookup uses the live carrier.
        self.dependency_usage.note_member(crate::mangle::extend(
            &crate::mangle::prelude("ObjectConstructor"),
            GET_FIELD,
        ));
        if crate::typechecker::infer::narrowing::strip_nullish(receiver_ty)
            .primitive_union_members()
            .is_some()
        {
            self.note_live_member_call("__value_member");
        }
        self.string_pool.intern_text("Value is not callable");
        self.string_pool
            .intern_text("Unbound function has no this receiver");
        // An optional chain dispatches on the non-null half of its receiver.
        let receiver_ty = crate::typechecker::infer::narrowing::strip_nullish(receiver_ty);
        if !may_dispatch_shape_method(&receiver_ty) {
            return Ok(());
        }
        self.mentioned_closure_sigs
            .push(ClosureSig::of(arity, ret)?);
        if !ret.is_void() && !matches!(ret.lowered(), Type::Unknown) {
            self.note_cast(ret, Some(ret))?;
        }

        Ok(())
    }

    fn note_binding_cell(&mut self) {
        self.string_pool
            .intern_text(super::function_emitter::binding_cells::UNINITIALIZED_BINDING_MESSAGE);
    }

    /// Each step's receiver is the previous step's result, so a chain has to be
    /// read in order to know what any one step dispatches on.
    fn note_chain_parts(
        &mut self,
        ta: &TypedAst,
        id: ExprId,
        base: ExprId,
        parts: &[TypedChainPart],
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        let source_types = ta.runtime_chain_types.get(&id);
        let mut receiver_ty = ta
            .source_type(base)
            .map_err(crate::codegen::arena_failure)?;
        let mut actual_receiver_ty = &ta.try_expr(base).map_err(crate::codegen::arena_failure)?.ty;
        for (index, part) in parts.iter().enumerate() {
            if let TypedChainPart::MethodCall { iface, member, .. } = part {
                self.string_pool.intern_text(iface.as_str());
                if let Some(name) = member.as_named() {
                    self.string_pool.intern_text(&name.name);
                }
            }
            if let TypedChainPart::InterfaceProperty { iface, name, .. } = part {
                self.string_pool.intern_text(iface.as_str());
                self.string_pool.intern_text(&name.name);
            }
            match part {
                TypedChainPart::Field {
                    name, result_ty, ..
                } => {
                    self.extra_field_names.push(name.name.clone());
                    self.visit_type(result_ty)?;
                    if ta.has_string_index(receiver_ty) {
                        self.note_missing_key(&bounds::chain_receiver_name(
                            ta,
                            &self.held_values,
                            base,
                            &parts[..index],
                        )?);
                    }
                    self.note_shaped_property_access(receiver_ty, &name.name, AccessorKind::Get);
                    if !result_ty.is_void() && !matches!(result_ty.lowered(), Type::Unknown) {
                        self.note_cast(result_ty, Some(result_ty))?;
                    }
                }
                TypedChainPart::InterfaceProperty {
                    iface,
                    name,
                    result_ty,
                    ..
                } => {
                    if (actual_receiver_ty == &Type::Unknown
                        && crate::codegen::runtime_values::dynamic_member_interface(iface))
                        || crate::codegen::runtime_values::is_wrapper_interface_receiver(
                            receiver_ty,
                            iface,
                        )
                        || crate::codegen::runtime_values::deletable_match_metadata(
                            iface, &name.name,
                        )
                    {
                        self.string_pool.intern_text(iface.as_str());
                        self.string_pool.intern_text(&name.name);
                        self.note_live_property_access();
                    }
                    self.extra_field_names.push(name.name.clone());
                    self.dependency_usage
                        .note_member(crate::mangle::extend(iface, &name.name));
                    self.visit_type(result_ty)?;
                }
                TypedChainPart::Index { result_ty, .. } => {
                    self.note_record_helpers();
                    self.visit_type(result_ty)?;
                    // A chain index is bounds-checked like any other, so it
                    // needs the same message in the pool.
                    self.note_index_check(ta, None)?;
                    let name =
                        bounds::chain_receiver_name(ta, &self.held_values, base, &parts[..index])?;
                    self.string_pool.intern_text(&name);
                    self.note_missing_key(&name);
                    self.note_string_index(receiver_ty, name);
                }
                TypedChainPart::Call {
                    result_ty,
                    union_signature,
                    ..
                } => {
                    self.dependency_usage
                        .note_value(crate::mangle::prelude("__value_invoke_defaults"));
                    self.visit_type(result_ty)?;
                    if let Some(signature) = union_signature {
                        self.visit_type(signature)?;
                    }
                }
                TypedChainPart::Constraint { result_ty, .. } => self.visit_type(result_ty)?,
                TypedChainPart::NonNull { result_ty, .. } => {
                    self.visit_type(result_ty)?;
                    self.string_pool.intern_text(throw::NON_NULL_ASSERT_MESSAGE);
                }
                TypedChainPart::MethodCall {
                    iface,
                    member,
                    args,
                    type_args,
                    result_ty,
                    span,
                    ..
                } => {
                    self.note_call_type_args(type_args, *span)?;
                    if (ta.authored_call_arguments(*span).is_some()
                        && !crate::codegen::is_host_package(iface.as_str()))
                        || (actual_receiver_ty == &Type::Unknown
                            && crate::codegen::runtime_values::dynamic_member_interface(iface))
                        || member.is_call_signature()
                    {
                        self.note_live_member_call(
                            crate::codegen::function_emitter::expr::live_member_helper(
                                member.key(),
                            ),
                        );
                        if !result_ty.is_void() && !matches!(result_ty.lowered(), Type::Unknown) {
                            self.note_cast(result_ty, Some(result_ty))?;
                        }
                    }
                    if let Some(name) = member.as_named() {
                        self.extra_field_names.push(name.name.clone());
                    }
                    self.dependency_usage.note_member(member.symbol(iface));
                    self.visit_type(result_ty)?;
                    let authored_ret = source_types
                        .and_then(|types| types.get(index + 1))
                        .unwrap_or(result_ty);
                    if let Some(checked) =
                        crate::codegen::function_emitter::expr::predicate_return_check_shape(
                            iface,
                            member.key(),
                            receiver_ty,
                            authored_ret,
                        )
                    {
                        self.note_cast(authored_ret, Some(&checked))?;
                    }
                    if crate::codegen::runtime_values::method_dispatches_live(receiver_ty, iface) {
                        self.string_pool.intern_text(iface.as_str());
                        if let Some(name) = member.as_named() {
                            self.string_pool.intern_text(&name.name);
                        }
                        self.note_live_member_call(
                            crate::codegen::function_emitter::expr::live_member_helper(
                                member.key(),
                            ),
                        );
                    }
                    self.note_shape_dispatch(receiver_ty, args.len(), result_ty)?;
                }
            }
            receiver_ty = source_types.map_or_else(|| part.result_ty(), |types| &types[index + 1]);
            actual_receiver_ty = part.result_ty();
        }
        Ok(())
    }

    /// A property access on an `$ObjectShape` receiver emits every branch it
    /// might take: the payload-slot read (or write), a dispatch to the synthetic
    /// `get <prop>` / `set <prop>` method for the accessor case, and — for a
    /// write — the read-only-property message the getter-backed branch throws.
    /// The accessor branch needs its closure sig even when the program declares
    /// no accessor at all, since the branch is emitted on the field-name scan
    /// alone.
    ///
    /// The `get <prop>` / `set <prop>` `$string` globals are interned off the
    /// *access*, not off a declaration: whether a value is accessor-backed is a
    /// whole-program fact, and a library that declares an interface and reads it
    /// never sees the consumer's accessor implementation.
    fn note_shaped_property_access(&mut self, receiver_ty: &Type, prop: &str, kind: AccessorKind) {
        if matches!(kind, AccessorKind::Get) {
            for getter in [GET_FIELD, GET_REQUIRED_FIELD] {
                self.dependency_usage.note_member(crate::mangle::extend(
                    &crate::mangle::prelude("ObjectConstructor"),
                    getter,
                ));
            }
        }
        // An interface's optional length can be read from a plain closure.
        if prop == "length" && matches!(kind, AccessorKind::Get) {
            self.dependency_usage.note_member(crate::mangle::extend(
                &crate::mangle::prelude("Function"),
                "length",
            ));
        }
        if matches!(kind, AccessorKind::Set) {
            self.dependency_usage.note_member(crate::mangle::extend(
                &crate::mangle::prelude("ObjectConstructor"),
                "#insertField",
            ));
        }
        self.mentioned_closure_sigs
            .push(super::field_guards::signature());
        if !is_shaped_receiver(receiver_ty) {
            return;
        }
        self.string_pool.intern_text("Value is not callable");
        self.string_pool
            .intern_text("Unbound function has no this receiver");
        // Both directions need the getter's name and sig: a write scans the
        // `get <prop>` slot to tell a read-only property from an absent one.
        self.extra_field_names
            .push(crate::codegen::classes::accessor_getter_name(prop));
        self.mentioned_closure_sigs
            .push(crate::codegen::classes::accessor_closure_sig(
                AccessorKind::Get,
            ));
        if matches!(kind, AccessorKind::Set) {
            self.extra_field_names
                .push(crate::codegen::classes::accessor_setter_name(prop));
            self.mentioned_closure_sigs
                .push(crate::codegen::classes::accessor_closure_sig(
                    AccessorKind::Set,
                ));
            // A write also emits the read-only-property throw, for the case
            // where the receiver turns out to be getter-backed.
            self.string_pool
                .intern_text(throw::READ_ONLY_PROPERTY_MESSAGE);
        }
    }

    /// `s[i]` reads through the prelude's string index helper. A chain step's
    /// receiver may still be typed nullable: `s?.[i]` reads the non-null part.
    fn note_string_index(&mut self, receiver_ty: &Type, name: String) {
        if crate::typechecker::infer::narrowing::strip_nullish(receiver_ty).is_string_shaped() {
            self.dependency_usage
                .note_value(crate::mangle::prelude("string_index"));
            // These immutable string globals also hold diagnostic labels, so
            // successful string reads need neither allocation nor label copies.
            self.extra_field_names.push(name);
        }
    }

    fn note_index_check(
        &mut self,
        ta: &TypedAst,
        receiver: Option<ExprId>,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        let name = receiver
            .map(|id| bounds::receiver_name(ta, &self.held_values, id))
            .transpose()?
            .unwrap_or_default();
        self.string_pool.intern_text(&name);
        self.dependency_usage
            .note_value(crate::mangle::prelude("index_error"));
        for ty in [Type::Array(Box::new(Type::Unknown)), Type::Uint8Array] {
            self.string_pool.intern_text(&cast_check::error_prefix(&ty));
        }
        for tag in cast_check::TYPE_TAG_STRINGS {
            self.string_pool.intern_text(tag);
        }
        Ok(())
    }

    /// Whether codegen runs this signature through the value the receiver
    /// holds, rather than the host function of a prelude binding.
    fn runs_signature_live(
        &self,
        ta: &TypedAst,
        receiver: ExprId,
        iface: &crate::MangledName,
        member: &crate::Member,
    ) -> Result<bool, crate::compiler_error::CompilerFailure> {
        Ok((member.is_call_signature()
            || crate::codegen::runtime_values::constructs_live(iface, member.key()))
            && !self.is_static_value_binding(ta, receiver)?)
    }

    fn is_static_value_binding(
        &self,
        ta: &TypedAst,
        id: ExprId,
    ) -> Result<bool, crate::compiler_error::CompilerFailure> {
        let expr = ta.try_expr(id).map_err(crate::codegen::arena_failure)?;
        Ok(matches!(
            &expr.kind,
            TypedExprKind::GlobalRef { mangled, .. }
                if self.static_value_bindings.contains(mangled)
        ))
    }

    fn note_postfix_target(
        &mut self,
        ty: &Type,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        self.dependency_usage.collect_postfix_bigint_ops(ty);
        self.visit_type(ty)?;

        Ok(())
    }

    /// Records descriptor closure signatures, visited types, and object-shape
    /// field names for non-empty call or instantiation `type_args`.
    fn note_call_type_args(
        &mut self,
        type_args: &[Type],
        span: crate::Span,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        if type_args.is_empty() {
            return Ok(());
        }
        self.mentioned_closure_sigs
            .push(super::field_guards::signature());
        for ty in type_args {
            self.visit_type_at(ty, span)?;
            self.note_shape_member_names(ty);
        }
        Ok(())
    }

    /// Replaces each local or dependency `FunctionRef` adapter's signature with
    /// the target's physical Wasm ABI signature so overloaded (and narrowed)
    /// functions match their compiled or imported Wasm signature.
    fn resolve_adapter_signatures(
        &mut self,
        ta: &TypedAst,
        dependencies: &[&crate::PackageDeclaration],
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        let mut signatures_to_visit: Vec<(Type, Option<crate::Span>)> = Vec::new();
        for meta in &mut self.adapter_metas {
            if meta.constructs.is_some() {
                continue;
            }
            let signature = match local_function_signature(ta, &meta.mangled) {
                Some(signature) => Some(signature),
                None => find_dependency_function_signature(dependencies, &meta.mangled)?,
            };
            if let Some(signature) = signature {
                meta.signature = signature.clone();
                signatures_to_visit
                    .push((signature, self.adapter_spans.get(&meta.mangled).copied()));
            }
        }
        for (signature, span) in signatures_to_visit {
            if let Some(span) = span {
                self.visit_type_at(&signature, span)?;
            } else {
                self.visit_type(&signature)?;
            }
            if let Type::Function { params, .. } = signature.peel() {
                for param in params {
                    self.note_shape_member_names(param);
                }
            }
        }
        Ok(())
    }

    fn walk_authored_call_arguments(
        &mut self,
        ta: &TypedAst,
        span: crate::Span,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        let Some(authored) = ta.authored_call_arguments(span) else {
            return Ok(());
        };
        for element in authored {
            self.walk_expr(ta, element.expr_id())?;
        }
        Ok(())
    }
}

fn collect_static_value_bindings(
    dependencies: &[&crate::PackageDeclaration],
) -> BTreeSet<crate::MangledName> {
    let mut bindings = BTreeSet::new();
    for defs in dependencies {
        defs.collect_static_value_bindings(&mut bindings);
    }
    bindings
}

fn local_function_signature(ta: &TypedAst, mangled: &crate::MangledName) -> Option<Type> {
    let function = ta.functions.iter().find(|f| &f.mangled_name == mangled)?;
    let has_rest = function.params.last().is_some_and(|param| param.rest);
    let optional = function
        .params
        .iter()
        .rev()
        .skip(usize::from(has_rest))
        .take_while(|param| param.optional || param.default.is_some())
        .count();
    Some(Type::Function {
        generics: function.generics.clone(),
        params: function
            .params
            .iter()
            .map(|param| param.ty.clone())
            .collect(),
        optional,
        ret: Box::new(function.return_type.clone()),
        predicate: None,
        has_rest,
    })
}

fn find_dependency_function_signature(
    dependencies: &[&crate::PackageDeclaration],
    mangled: &crate::MangledName,
) -> Result<Option<Type>, crate::compiler_error::CompilerFailure> {
    fn search(
        values: &std::collections::BTreeMap<String, crate::ValueSymbol>,
        namespaces: &std::collections::BTreeMap<String, crate::NamespaceSymbol>,
        mangled: &crate::MangledName,
        min_generic_count: usize,
    ) -> Result<Option<Type>, crate::compiler_error::CompilerFailure> {
        for value in values.values() {
            if &value.mangled_name == mangled
                && let crate::ValueKind::Function {
                    overloads,
                    generics,
                    params,
                    ret,
                    ..
                } = &value.kind
            {
                return Ok(Some(crate::codegen::adapter_function_type(
                    params,
                    ret,
                    generics,
                    overloads,
                    min_generic_count,
                )?));
            }
        }
        for namespace in namespaces.values() {
            if let Some(signature) = search(
                &namespace.values,
                &namespace.namespaces,
                mangled,
                min_generic_count,
            )? {
                return Ok(Some(signature));
            }
        }
        Ok(None)
    }
    for owning_pass in [true, false] {
        for defs in dependencies {
            if super::is_owning_declaration(defs, mangled) != owning_pass {
                continue;
            }
            let min_generic_count = defs
                .runtime_functions
                .get(mangled)
                .map_or(0, |runtime| runtime.generic_count);
            if let Some(signature) =
                search(&defs.values, &defs.namespaces, mangled, min_generic_count)?
            {
                return Ok(Some(signature));
            }
        }
    }
    Ok(None)
}

/// Whether codegen emits this method call through the live member helpers,
/// which take the authored arguments rather than the typed ones.
fn method_dispatches_live(
    ta: &TypedAst,
    receiver: ExprId,
    iface: &crate::MangledName,
) -> Result<bool, crate::compiler_error::CompilerFailure> {
    let receiver_ty = ta
        .source_type(receiver)
        .map_err(crate::codegen::arena_failure)?;
    Ok(crate::codegen::runtime_values::method_dispatches_live(
        receiver_ty,
        iface,
    ))
}

/// Whether a property access on this receiver lowers to the `$ObjectShape`
/// field-name scan, which is what carries the accessor branch. Shares the
/// shape-capable check with method dispatch so bounded generics, aliases, and
/// nested unions/intersections intern accessor helpers consistently.
fn is_shaped_receiver(ty: &Type) -> bool {
    let ty = crate::typechecker::infer::narrowing::strip_nullish(ty);
    may_dispatch_shape_method(&ty)
}

/// Whether a property or method access on `ty` may dispatch through an
/// `$ObjectShape` closure, accessor, or class own-property check (including
/// bounded type parameters, deferred generic types, intersections, aliases,
/// and unions containing class/interface members).
fn may_dispatch_shape_method(ty: &Type) -> bool {
    match ty.peel() {
        Type::InterfaceRef { .. }
        | Type::ClassRef { .. }
        | Type::Object { .. }
        | Type::GenericParam { .. }
        | Type::TypeVar(_)
        | Type::AliasRef { .. }
        | Type::IndexedAccess { .. }
        | Type::Mapped { .. }
        | Type::Conditional { .. }
        | Type::Unknown
        | Type::NonPrimitive => true,
        Type::Union(members) | Type::Intersection(members) => {
            members.iter().any(may_dispatch_shape_method)
        }
        _ => false,
    }
}

/// Whether an operand may be a bigint, so its operator needs the bigint host
/// operations. A value kept as a bare alias reference may name a bigint alias;
/// its body is resolved only at emission, so it counts here.
fn may_be_bigint(ty: &Type) -> bool {
    ty.is_bigint() || matches!(ty.peel(), Type::AliasRef { .. })
}

/// What each class, the module's own and its dependencies', constructs with.
fn collect_class_constructors(
    ta: &TypedAst,
    dependencies: &[&crate::PackageDeclaration],
) -> Result<
    std::collections::BTreeMap<crate::MangledName, ClassConstructor>,
    crate::compiler_error::CompilerFailure,
> {
    let mut out = std::collections::BTreeMap::new();
    for decl in &ta.types {
        if let crate::TypedTypeDecl::Class(class) = decl {
            let params = class.effective_ctor_params();
            out.insert(
                class.mangled_name.clone(),
                ClassConstructor {
                    name: class.name.name.clone(),
                    params: params.iter().map(|param| param.ty.clone()).collect(),
                    argument_metadata: crate::codegen::call_arguments::typed_metadata(
                        params, None, None,
                    )?,
                    extends: class.extends.clone(),
                    type_parameters: class.generics.names.clone(),
                },
            );
        }
    }
    // A package's classes include those it doesn't export, which an exported
    // class may extend.
    for (mangled, selected) in super::select_dependency_type_symbols(dependencies) {
        let symbol = selected.symbol;
        let crate::TypeKind::Class {
            constructor,
            extends,
            generics,
            ..
        } = &symbol.kind
        else {
            continue;
        };
        if out.contains_key(mangled) {
            continue;
        }
        out.insert(
            mangled.clone(),
            ClassConstructor {
                name: symbol.name.clone(),
                params: constructor.iter().map(|param| param.ty.clone()).collect(),
                argument_metadata: crate::codegen::call_arguments::param_metadata(
                    constructor,
                    None,
                    None,
                )?,
                extends: extends.clone(),
                type_parameters: generics.names.clone(),
            },
        );
    }
    Ok(out)
}

/// The function type of the adapter through which a class read as a value
/// constructs: its constructor's parameters, returning the class.
fn class_value_constructor_type(
    class: &crate::MangledName,
    constructor: &ClassConstructor,
) -> Type {
    let package = crate::mangle::package_of(class)
        .map(std::borrow::Cow::into_owned)
        .unwrap_or_default();
    Type::Function {
        generics: Default::default(),
        params: constructor.params.clone(),
        optional: 0,
        ret: Box::new(Type::class_ref(
            crate::Package(package),
            &constructor.name,
            class.clone(),
            Vec::new(),
        )),
        predicate: None,
        has_rest: false,
    }
}
