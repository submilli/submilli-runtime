//! Context for otherwise indistinguishable type names in mismatch diagnostics.

use super::Inferer;
use crate::lower_local_types::display_type_name;
use crate::rendering::RenderError;
use crate::typescript_messages as ts;
use crate::{ExprId, MangledName, Package, Span, Type};

/// What a value was being used for when it didn't fit. TypeScript words the
/// two differently.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum MismatchSite {
    /// An initializer, a write, a returned value, a field or an element.
    Assignment,
    /// The argument of a call or of `new`.
    Argument,
}

impl Inferer<'_> {
    /// TypeScript's sentence for a value that doesn't fit where it is used.
    pub(super) fn mismatch_message(
        &self,
        site: MismatchSite,
        expected: &Type,
        got: &Type,
    ) -> String {
        match site {
            MismatchSite::Argument => ts::argument_not_assignable(got, expected),
            MismatchSite::Assignment => self
                .mismatch_reason(expected, got)
                .unwrap_or_else(|| assignment_message(expected, got)),
        }
    }

    /// The sentence TypeScript uses for one particular reason a value doesn't
    /// fit: it is readonly, it shares no property with an all-optional type, or
    /// it misses required properties.
    fn mismatch_reason(&self, expected: &Type, got: &Type) -> Option<String> {
        if drops_readonly_array(expected, got) {
            return Some(ts::readonly_assigned_to_mutable(got, expected));
        }
        if super::type_diff::shares_no_field_with_weak_type(expected, got, self.resolver()) {
            return Some(ts::no_properties_in_common(got, expected));
        }
        let missing = super::type_diff::missing_required_fields(expected, got, self.resolver());
        properties_missing_message(&missing, got, expected)
    }

    /// The expression is an argument of a call or of `new`. Asked only once an
    /// error is being reported, so the arguments are collected on first use.
    pub(super) fn mismatch_site(&self, expr: ExprId) -> MismatchSite {
        let arguments = self
            .argument_exprs
            .get_or_init(|| self.ast.argument_expressions());
        if arguments.contains(&expr) {
            MismatchSite::Argument
        } else {
            MismatchSite::Assignment
        }
    }

    /// Whether `diagnostic` is the mismatch of `expected` and `got`.
    pub(super) fn reports_mismatch(
        &self,
        diagnostic: &crate::Diagnostic,
        expected: &Type,
        got: &Type,
    ) -> bool {
        [MismatchSite::Assignment, MismatchSite::Argument]
            .into_iter()
            .any(|site| diagnostic.message == self.mismatch_message(site, expected, got))
    }

    pub(super) fn error_type_mismatch(
        &mut self,
        span: Span,
        expected: &Type,
        got: &Type,
        help: Vec<String>,
    ) {
        self.report_mismatch(MismatchSite::Assignment, span, expected, got, help);
    }

    /// The type of an argument that doesn't fit its parameter.
    pub(super) fn error_argument_mismatch(
        &mut self,
        span: Span,
        parameter: &Type,
        argument: &Type,
        help: Vec<String>,
    ) {
        self.report_mismatch(MismatchSite::Argument, span, parameter, argument, help);
    }

    pub(super) fn report_mismatch(
        &mut self,
        site: MismatchSite,
        span: Span,
        expected: &Type,
        got: &Type,
        mut help: Vec<String>,
    ) {
        // Why a value holding a generic function doesn't fit (SUB-2137): a
        // generic function passed where the call is still inferring (G5), or
        // one nested where it can't be instantiated (G1, G2).
        let holds_generic = got.is_generic_function()
            || holds_function(got, self.resolver(), HELP_DEPTH, &|generics| {
                !generics.is_empty()
            });
        if holds_generic && holds_function(expected, self.resolver(), HELP_DEPTH, &|_| true) {
            help.push(
                if super::generic::has_free_type_vars(expected) {
                    GENERIC_INFERENCE_HELP
                } else {
                    GENERIC_CONVERSION_HELP
                }
                .to_string(),
            );
        }
        if let Some((expected_name, got_name)) = self.same_name_collision(expected, got) {
            let expected_text = expected.to_string();
            let got_text = got.to_string();
            help.push(format!(
                "expected `{expected_text}`{}, got `{got_text}`{}",
                self.mismatch_origin(&expected_text, expected_name),
                self.mismatch_origin(&got_text, got_name),
            ));
            let expected_shape = self.mismatch_shape(expected_name);
            let got_shape = self.mismatch_shape(got_name);
            let diff = if expected_shape == got_shape {
                None
            } else {
                self.render_optional_help(super::type_diff::format_type_diff(
                    &expected_shape,
                    &got_shape,
                ))
            };
            if let Some(diff) = diff {
                if expected.to_string() == expected_name.to_string() {
                    help.push(diff);
                } else {
                    help.push(format!("difference in `{expected_name}`:\n{diff}"));
                }
            } else if expected_shape.to_string() != got_shape.to_string() {
                help.push(format!(
                    "underlying types: expected `{expected_shape}`, got `{got_shape}`"
                ));
            } else {
                help.push(format!(
                    "expected declaration:\n{}\nactual declaration:\n{}",
                    self.format_definition(expected_name),
                    self.format_definition(got_name)
                ));
            }
        }
        // The help for a dropped `readonly` already says so.
        let says_readonly = drops_readonly_array(expected, got)
            && help
                .iter()
                .any(|line| line.contains(super::type_diff::READONLY_FACT));
        if site == MismatchSite::Argument
            && !says_readonly
            && let Some(reason) = self.mismatch_reason(expected, got)
        {
            help.insert(0, reason);
        }
        self.error_with_help(span, self.mismatch_message(site, expected, got), help);
    }

    /// The two types of one name that `expected` and `got` name, when the two
    /// print alike and only their declarations tell them apart.
    fn same_name_collision<'t>(
        &self,
        expected: &'t Type,
        got: &'t Type,
    ) -> Option<(&'t Type, &'t Type)> {
        if expected.to_string() != got.to_string() {
            return None;
        }
        match colliding_names(expected, got) {
            Ok(pair) => pair,
            Err(error) => {
                self.render_help(Err(error));
                None
            }
        }
    }

    fn mismatch_origin(&self, whole: &str, named: &Type) -> String {
        let origin = self.type_origin(named);
        if whole == named.to_string() {
            origin
        } else {
            format!(" (`{named}`{origin})")
        }
    }

    fn type_origin(&self, ty: &Type) -> String {
        let Some((name, mangled, package)) = named_type(ty) else {
            return String::new();
        };
        if package.0 != self.package_name {
            return format!(" from `{}`", package.0);
        }
        let Some(symbol) = self
            .type_registry
            .lookup(mangled)
            .or_else(|| self.types.lookup_by_mangled(mangled))
        else {
            return format!(" from `{}`", package.0);
        };
        let span = symbol.declaration_span;
        let file = self
            .diagnostic_sources
            .and_then(|sources| sources.get(span.file));
        let source = file.map_or(self.source, crate::source::SourceFile::text);
        let Some(prefix) = source.get(..span.start as usize) else {
            return format!(
                " (`{}` declared at byte {})",
                display_type_name(name),
                span.start
            );
        };
        let line = prefix.bytes().filter(|byte| *byte == b'\n').count() + 1;
        match file {
            Some(file) => format!(" declared in `{}` at line {line}", file.path),
            None => format!(" declared at line {line}"),
        }
    }

    fn mismatch_shape(&self, ty: &Type) -> Type {
        match ty.peel() {
            Type::InterfaceRef {
                mangled,
                name,
                args,
                ..
            }
            | Type::ClassRef {
                mangled,
                name,
                args,
                ..
            } => self.structural_form(mangled, name, args).map_or_else(
                || ty.clone(),
                |fields| {
                    let (index, more_indexes) =
                        crate::split_index_signatures(self.resolver().index_signatures(ty.peel()));
                    Type::Object {
                        more_indexes,
                        fields,
                        index,
                    }
                },
            ),
            shape => shape.clone(),
        }
    }
}

/// Compare names across the two sides, preserving their expected/got order.
/// Walk borrowed nodes with the same bounds used by diagnostic type rendering.
fn colliding_names<'t>(
    expected: &'t Type,
    got: &'t Type,
) -> Result<Option<(&'t Type, &'t Type)>, RenderError> {
    let expected_names = named_types(expected)?;
    let got_names = named_types(got)?;
    for (expected, got) in expected_names.into_iter().zip(got_names) {
        let expected_identity = super::type_diff::named_identity(expected);
        let got_identity = super::type_diff::named_identity(got);
        if let (Some((expected_name, expected_id)), Some((got_name, got_id))) =
            (expected_identity, got_identity)
            && display_type_name(expected_name) == display_type_name(got_name)
            && expected_id != got_id
        {
            return Ok(Some((expected, got)));
        }
    }
    Ok(None)
}

fn named_types(ty: &Type) -> Result<Vec<&Type>, RenderError> {
    crate::type_rendering::check_for_copy(ty)?;
    let mut names = Vec::new();
    let mut pending = vec![ty];
    while let Some(ty) = pending.pop() {
        if named_type(ty).is_some() {
            names.try_reserve(1).map_err(|_| RenderError::Allocation)?;
            names.push(ty);
        }
        pending
            .try_reserve(crate::type_size::child_count(ty))
            .map_err(|_| RenderError::Allocation)?;
        match ty {
            Type::Alias { args, .. }
            | Type::AliasRef { args, .. }
            | Type::InterfaceRef { args, .. }
            | Type::ClassRef { args, .. } => {
                pending.extend(args);
            }
            _ => crate::type_size::for_each_child(ty, |child| pending.push(child)),
        }
    }
    Ok(names)
}

/// `got` is a readonly array or tuple and `expected` a mutable one.
fn drops_readonly_array(expected: &Type, got: &Type) -> bool {
    matches!(expected.peel(), Type::Array(_) | Type::Tuple(_))
        && super::assignable::drops_readonly(got, expected)
}

fn named_type(ty: &Type) -> Option<(&str, &MangledName, &Package)> {
    match ty {
        Type::Alias {
            name,
            mangled,
            package,
            ..
        }
        | Type::AliasRef {
            name,
            mangled,
            package,
            ..
        }
        | Type::InterfaceRef {
            name,
            mangled,
            package,
            ..
        }
        | Type::ClassRef {
            name,
            mangled,
            package,
            ..
        }
        | Type::NumberEnum {
            name,
            mangled,
            package,
            ..
        }
        | Type::StringEnum {
            name,
            mangled,
            package,
            ..
        } => Some((name, mangled, package)),
        _ => None,
    }
}

/// Types that print alike are two declarations of one name.
fn assignment_message(expected: &Type, got: &Type) -> String {
    let (expected, got) = (expected.to_string(), got.to_string());
    if expected == got {
        ts::unrelated_types_with_one_name(got, expected)
    } else {
        ts::type_not_assignable(got, expected)
    }
}

/// How many missing properties TypeScript lists before it shortens the list,
/// and how many it keeps then.
const LISTED_PROPERTIES: usize = 5;
const SHORTENED_PROPERTIES: usize = 4;

/// TypeScript's sentence for the required properties a value misses, `None`
/// when it misses none.
pub(super) fn properties_missing_message(
    missing: &[String],
    got: &impl std::fmt::Display,
    expected: &impl std::fmt::Display,
) -> Option<String> {
    Some(match missing {
        [] => return None,
        [property] => ts::property_missing(property, got, expected),
        _ if missing.len() <= LISTED_PROPERTIES => {
            ts::properties_missing(got, expected, missing.join(", "))
        }
        _ => {
            let listed = missing.get(..SHORTENED_PROPERTIES).unwrap_or(missing);
            ts::properties_missing_and_more(
                got,
                expected,
                listed.join(", "),
                missing.len().saturating_sub(listed.len()),
            )
        }
    })
}

/// Why a value holding a generic function or method fails a conversion
/// tsc would accept (SUB-2137).
const GENERIC_CONVERSION_HELP: &str = "a generic function or method takes its type arguments \
     by position, so it becomes a function type without the same type parameters only where \
     it is assigned, passed, returned or cast directly, which fixes its type arguments; inside \
     an object, an array or a class it keeps its own type parameters";

/// How deep [`holds_function`] looks: fields of fields of elements, enough
/// for the nested shapes the generic conversion rules reject.
const HELP_DEPTH: u8 = 4;

/// Why a value holding a generic function fails where the target still has
/// type parameters of the call being inferred (SUB-2137).
const GENERIC_INFERENCE_HELP: &str = "a generic function passed where the call is still \
     inferring its own type parameters can't be instantiated yet: pass the call's type \
     arguments explicitly (`f<number>(…)`)";

/// Whether `ty` is, or holds within `depth` levels (fields, methods,
/// elements, union members), a function type whose own type parameters
/// `accepts`.
fn holds_function(
    ty: &Type,
    resolver: super::assignable::TypeResolver<'_>,
    depth: u8,
    accepts: &dyn Fn(&crate::GenericParameters) -> bool,
) -> bool {
    let Some(depth) = depth.checked_sub(1) else {
        return false;
    };
    let nested = |ty: &Type| holds_function(ty, resolver, depth, accepts);
    match ty.peel() {
        Type::Function { generics, .. } => accepts(generics),
        Type::Object { fields, .. } => fields.values().any(|field| nested(&field.ty)),
        Type::Array(element) => nested(element),
        Type::Tuple(tuple) => tuple.all_types().any(nested),
        Type::Union(members) => members.iter().any(nested),
        Type::InterfaceRef {
            mangled,
            name,
            args,
            ..
        } => resolver
            .interface_full_form(mangled, name, args)
            .is_some_and(|fields| fields.values().any(|field| nested(&field.ty))),
        Type::ClassRef { mangled, args, .. } => resolver
            .class_full_form(mangled, args)
            .is_some_and(|fields| fields.values().any(|field| nested(&field.ty))),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    fn diagnostics(source: &'static str) -> Vec<crate::Diagnostic> {
        crate::compiler_thread::on_test_stack(move || {
            crate::compile::compile_script_checked(source, "names.ts", crate::FileId(0), &[], &[])
                .unwrap_err()
                .diagnostics
        })
    }

    #[test]
    fn same_name_diagnostic_names_declarations_and_field_difference() {
        let diagnostics = diagnostics(
            "interface T { value: number }\nfunction main(): void {\ninterface T { value: string }\nconst local: T = { value: \"x\" }; take(local);\n}\nfunction take(value: T): void {}",
        );
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert_eq!(
            diagnostics[0].message,
            "Argument of type 'T' is not assignable to parameter of type 'T'."
        );
        assert!(
            diagnostics[0]
                .help
                .iter()
                .any(|help| help.contains("`value`: expected `number`, got `string`")),
            "{diagnostics:?}"
        );
    }

    #[test]
    fn already_distinct_names_keep_their_message() {
        let diagnostics = diagnostics(
            "interface Expected { x: number }\ninterface Actual { y: string }\nfunction main(): void { const actual: Actual = { y: \"x\" }; take(actual); }\nfunction take(value: Expected): void {}",
        );
        assert_eq!(
            diagnostics[0].message,
            "Argument of type 'Actual' is not assignable to parameter of type 'Expected'."
        );
    }

    #[test]
    fn repeated_names_in_a_tuple_keep_each_position() {
        let outer = crate::Type::interface_ref(
            crate::Package("main".into()),
            "T",
            crate::mangle::package_symbol("main", "T"),
            vec![],
        );
        let inner = crate::Type::interface_ref(
            crate::Package("main".into()),
            "T%1%0",
            crate::mangle::package_symbol("main", "T%1%0"),
            vec![],
        );
        let expected = crate::Type::Tuple(crate::types::TupleType {
            elements: vec![outer.clone(), outer.clone()],
            optional: 0,
            variadic: None,
        });
        let got = crate::Type::Tuple(crate::types::TupleType {
            elements: vec![inner.clone(), outer],
            optional: 0,
            variadic: None,
        });
        let (expected_name, got_name) = super::colliding_names(&expected, &got).unwrap().unwrap();
        assert_eq!(got_name, &inner);
        assert_ne!(expected_name, got_name);
    }

    #[test]
    fn same_named_aliases_explain_their_underlying_types() {
        let diagnostics = diagnostics(
            "type T = number;\nfunction take(value: T): void {}\nfunction main(): void {\ntype T = string;\nconst local: T = \"x\"; take(local);\n}",
        );
        assert_eq!(
            diagnostics[0].message,
            "Argument of type 'T' is not assignable to parameter of type 'T'."
        );
        assert!(
            diagnostics[0]
                .help
                .iter()
                .any(|help| help.contains("underlying types: expected `number`, got `string`")),
            "{diagnostics:?}"
        );
    }

    #[test]
    fn module_origins_use_the_declaring_files() {
        crate::compiler_thread::on_test_stack(|| {
            let errors = crate::compile::compile_package("cards", "lib".into(), &[
                crate::PackageSourceModule { path: "lib".into(), source: "import { card } from \"./other\";\ninterface T { id: string }\nconst local: T = card();\n" },
                crate::PackageSourceModule { path: "other".into(), source: "/** A card from the other module. */\nexport interface T {\n/** Its value. */\nvalue: number;\n}\n/** Make a card.\n * @returns A card.\n */\nexport function card(): T { return { value: 1 }; }\n" },
            ], &[]).unwrap_err();
            let error = errors
                .iter()
                .find(|diagnostic| diagnostic.severity == crate::Severity::Error)
                .unwrap();
            assert_eq!(
                error.message,
                "Property 'id' is missing in type 'T' but required in type 'T'."
            );
            assert!(
                error
                    .help
                    .iter()
                    .any(|help| help.contains("missing field(s): `id`")),
                "{error:?}"
            );
        });
    }

    #[test]
    fn index_signature_difference_is_retained() {
        let diagnostics = diagnostics(
            "interface T { [key: string]: string }\nfunction take(value: T): void {}\nfunction main(): void {\ninterface T { [key: string]: number }\nconst local: T = { value: 1 }; take(local);\n}",
        );
        assert_eq!(
            diagnostics[0].message,
            "Argument of type 'T' is not assignable to parameter of type 'T'."
        );
        let help = diagnostics[0].help.join("\n");
        assert!(
            help.contains("expected `{ [key: string]: string }`, got `{ [key: string]: number }`"),
            "{help}"
        );
        assert!(!help.contains("no structural difference"), "{help}");
    }

    #[test]
    fn two_block_scoped_types_name_their_lines() {
        let diagnostics = diagnostics(
            "function main(): void {\ninterface T { id: string }\nfunction take(value: T): void {}\n{\ninterface T { value: number }\nconst local: T = { value: 1 }; take(local);\n}\n}",
        );
        assert_eq!(
            diagnostics[0].message,
            "Argument of type 'T' is not assignable to parameter of type 'T'."
        );
    }

    #[test]
    fn nested_type_origins_do_not_misidentify_the_wrapper() {
        let diagnostics = diagnostics(
            "interface Wrapper<U> { value: U }\ninterface T { x: number }\nfunction take(value: Wrapper<T>): void {}\nfunction main(): void {\ninterface T { y: string }\nconst local: Wrapper<T> = { value: { y: \"x\" } }; take(local);\n}",
        );
        assert_eq!(
            diagnostics[0].message,
            "Argument of type 'Wrapper<T>' is not assignable to parameter of type 'Wrapper<T>'."
        );
        assert!(
            diagnostics[0]
                .help
                .iter()
                .any(|help| help.contains("difference in `T`:")
                    && help.contains("missing field(s): `x`")),
            "{diagnostics:?}"
        );
    }

    #[test]
    fn package_mismatch_explains_missing_field() {
        crate::compiler_thread::on_test_stack(|| {
            let venmo = crate::compile::compile_package(
                "@appworld/venmo",
                "lib".into(),
                &[crate::PackageSourceModule {
                    path: "lib".into(),
                    source: include_str!(
                        "../../../tests/fixtures/same_name_package_origins/venmo/lib.ts"
                    ),
                }],
                &[],
            )
            .unwrap();
            let supervisor = crate::compile::compile_package(
                "@appworld/supervisor",
                "lib".into(),
                &[crate::PackageSourceModule {
                    path: "lib".into(),
                    source: include_str!(
                        "../../../tests/fixtures/same_name_package_origins/supervisor/lib.ts"
                    ),
                }],
                &[],
            )
            .unwrap();
            let error = crate::compile::compile_script_checked(
                include_str!("../../../tests/fixtures/same_name_package_origins/app/main.ts"),
                "main.ts",
                crate::FileId(0),
                &[&venmo.declaration, &supervisor.declaration],
                &[],
            )
            .unwrap_err();
            assert_eq!(error.diagnostics.len(), 1, "{error:?}");
            assert_eq!(
                error.diagnostics[0].message,
                "Argument of type 'PaymentCard' is not assignable to parameter of type 'PaymentCard'."
            );
            assert!(
                error.diagnostics[0]
                    .help
                    .iter()
                    .any(|help| help.contains("missing field(s): `card_id`")),
                "{error:?}"
            );
        });
    }
}
