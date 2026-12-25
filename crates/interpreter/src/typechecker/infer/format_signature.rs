use crate::lower_local_types::display_type_name;
use crate::rendering::{RenderError, RenderLimits, Writer};
use crate::type_rendering::write_type;

use crate::type_rendering::CopyBudget;
use crate::typechecker::type_param_substitution::TypeParamSubstitution;
use crate::{DefaultValue, Intrinsic, MethodSig, Param, Type};

#[derive(Clone, Copy)]
pub(super) enum SignatureKind<'a> {
    Constructor {
        name: &'a str,
        params: &'a [Param],
    },
    Function {
        name: &'a str,
        generics: &'a crate::GenericParameters,
        params: &'a [Param],
        ret: &'a Type,
        doc: Option<&'a crate::DocComment>,
        predicate: Option<&'a crate::TypePredicate>,
    },
    Method {
        receiver_ty: &'a Type,
        member: crate::MemberKey<'a>,
        sig: &'a MethodSig,
    },
    Anon {
        params: &'a [Type],
        ret: &'a Type,
        /// The last `params` entry is the rest array.
        has_rest: bool,
        /// How many fixed parameters before the rest slot a caller may omit.
        optional: usize,
    },
    Intrinsic {
        kind: Intrinsic,
    },
}

pub(super) fn format_signature(
    kind: SignatureKind<'_>,
    substitution: &TypeParamSubstitution,
) -> Result<String, RenderError> {
    let limits = CopyBudget::default();
    Writer::render(RenderLimits::default(), |out| match kind {
        SignatureKind::Constructor { name, params } => {
            out.format(format_args!("new {name}("))?;
            write_params(out, params, &TypeParamSubstitution::new(), &limits)?;
            out.push(")")
        }
        SignatureKind::Function {
            name,
            generics,
            params,
            ret,
            doc,
            predicate,
        } => {
            validate_predicate(params, predicate)?;
            if let Some(doc) = doc {
                super::format_definition::write_doc_block(out, "", doc)?;
            }
            out.format(format_args!("function {name}"))?;
            write_generic_list(out, generics)?;
            out.push("(")?;
            write_params(out, params, &TypeParamSubstitution::new(), &limits)?;
            out.push("): ")?;
            write_return(
                out,
                params,
                ret,
                predicate,
                &TypeParamSubstitution::new(),
                &limits,
            )
        }
        SignatureKind::Method {
            receiver_ty,
            member,
            sig,
        } => {
            use crate::MemberKey;
            validate_predicate(&sig.params, sig.predicate.as_ref())?;
            if let Some(doc) = &sig.doc {
                super::format_definition::write_doc_block(out, "", doc)?;
            }
            if member == MemberKey::Construct {
                out.push("new ")?;
            }
            // A union receiver reads as one type only in parentheses.
            if matches!(receiver_ty, Type::Union(_)) {
                out.push("(")?;
                write_type(out, receiver_ty)?;
                out.push(")")?;
            } else {
                write_type(out, receiver_ty)?;
            }
            if let MemberKey::Named(name) = member {
                out.format(format_args!(".{name}"))?;
            }
            if sig.optional {
                out.push("?")?;
            }
            write_generic_list(out, &sig.generics)?;
            out.push("(")?;
            write_params(out, &sig.params, substitution, &limits)?;
            out.push("): ")?;
            write_return(
                out,
                &sig.params,
                &sig.ret,
                sig.predicate.as_ref(),
                substitution,
                &limits,
            )
        }
        SignatureKind::Anon {
            params,
            ret,
            has_rest,
            optional,
        } => {
            write_synthetic_params(out, params, has_rest, optional)?;
            out.push(" => ")?;
            write_type(out, ret)
        }
        SignatureKind::Intrinsic { kind } => write_intrinsic(out, kind),
    })
    .map(|rendered| rendered.text)
}

pub(super) fn validate_predicate(
    params: &[Param],
    predicate: Option<&crate::TypePredicate>,
) -> Result<(), RenderError> {
    if predicate.is_some_and(|predicate| {
        predicate.subject.is_parameter()
            && usize::try_from(predicate.parameter_index)
                .ok()
                .and_then(|index| params.get(index))
                .is_none()
    }) {
        return Err(RenderError::InvalidMetadata(
            "predicate parameter is absent",
        ));
    }
    Ok(())
}

pub(super) fn substituted(
    ty: &Type,
    sub: &TypeParamSubstitution,
    limits: &CopyBudget,
) -> Result<Type, RenderError> {
    // Validate before substitution can clone a malformed, over-deep input.
    limits.check_substitution(ty, |name| sub.get(name))?;
    sub.apply(ty, &limits.types)
        .map_err(|_| RenderError::Truncated)
}

pub(super) fn write_params(
    out: &mut Writer,
    params: &[Param],
    sub: &TypeParamSubstitution,
    limits: &CopyBudget,
) -> Result<(), RenderError> {
    for (i, param) in params.iter().enumerate() {
        out.step()?;
        if i != 0 {
            out.push(", ")?;
        }
        let ty = substituted(&param.ty, sub, limits)?;
        write_named_param(
            out,
            &param.name,
            &ty,
            param.default.as_ref(),
            param.rest,
            shows_optional(params, i),
        )?;
    }
    Ok(())
}

/// Whether the `index`th parameter prints as `name?: T`. A parameter a
/// required one follows can't be written that way (TypeScript rejects
/// `f(a?: number, b: number)`), so a defaulted one there prints its type with
/// `undefined`, as `tsc` shows it.
pub(super) fn shows_optional(params: &[crate::Param], index: usize) -> bool {
    params.get(index).is_some_and(crate::Param::is_omittable)
        && params
            .iter()
            .skip(index.saturating_add(1))
            .all(|later| later.is_omittable() || later.rest)
}

pub(super) fn write_named_param(
    out: &mut Writer,
    name: &str,
    ty: &Type,
    default: Option<&DefaultValue>,
    rest: bool,
    optional: bool,
) -> Result<(), RenderError> {
    if rest {
        out.push("...")?;
    }
    // An omitted argument arrives as `undefined`; the callee applies any
    // source default, so the caller sees an optional parameter.
    let default = default.filter(|d| !matches!(d, DefaultValue::Undefined));
    let marked = !name.is_empty() && optional && default.is_none() && !rest;
    if marked {
        // `x?: T` already admits `undefined`; printing it again is noise.
        out.format(format_args!("{name}?: "))?;
        write_type(out, &crate::types::shown_beside_optional_marker(ty))?;
    } else {
        if !name.is_empty() {
            out.format(format_args!("{name}: "))?;
        }
        write_type(out, ty)?;
    }
    if let Some(default) = default {
        out.push(" = ")?;
        write_default_value(out, default)?;
    }
    Ok(())
}

pub(super) fn write_default_value(
    out: &mut Writer,
    default: &DefaultValue,
) -> Result<(), RenderError> {
    match default {
        DefaultValue::Number(n) | DefaultValue::OmittedNumber { omitted: n, .. } => {
            out.push(&crate::runtime::number::format_number_js(*n))
        }
        DefaultValue::String(s) | DefaultValue::OmittedString(s) => {
            out.format(format_args!("{s:?}"))
        }
        DefaultValue::Boolean(b) => out.format(format_args!("{b}")),
        DefaultValue::Undefined => out.push("undefined"),
        DefaultValue::Null => out.push("null"),
        DefaultValue::EmptyArray => out.push("[]"),
        DefaultValue::EmptyObject => out.push("{}"),
        DefaultValue::GlobalConst(m) => out.push(short_symbol(m.as_str())),
        DefaultValue::EnumVariant {
            enum_mangled,
            variant,
            ..
        } => out.format(format_args!(
            "{}.{variant}",
            display_type_name(short_symbol(enum_mangled.as_str()))
        )),
    }
}

fn short_symbol(mangled: &str) -> &str {
    mangled.rsplit('#').next().unwrap_or(mangled)
}

fn write_return(
    out: &mut Writer,
    params: &[Param],
    ret: &Type,
    predicate: Option<&crate::TypePredicate>,
    sub: &TypeParamSubstitution,
    limits: &CopyBudget,
) -> Result<(), RenderError> {
    if let Some(predicate) = predicate {
        let subject = match predicate.subject {
            crate::PredicateSubject::Parameter => params
                .get(predicate.parameter_index as usize)
                .ok_or(RenderError::InvalidMetadata(
                    "predicate parameter is absent",
                ))?
                .name
                .as_str(),
            crate::PredicateSubject::This => "this",
        };
        let asserted = match predicate.kind {
            crate::PredicateKind::Guard => {
                out.format(format_args!("{subject} is "))?;
                &predicate.asserted_type
            }
            crate::PredicateKind::Asserts => {
                out.format(format_args!("asserts {subject} is "))?;
                &predicate.asserted_type
            }
            crate::PredicateKind::AssertsTruthy => {
                return out.format(format_args!("asserts {subject}"));
            }
        };
        return write_type(out, &substituted(asserted, sub, limits)?);
    }
    write_type(out, &substituted(ret, sub, limits)?)
}

/// `optional` counts the fixed parameters before the rest slot that print as
/// `arg{i}?: T`.
pub(super) fn write_synthetic_params(
    out: &mut Writer,
    params: &[Type],
    rest: bool,
    optional: usize,
) -> Result<(), RenderError> {
    if rest && params.is_empty() {
        return Err(RenderError::InvalidMetadata(
            "rest signature has no parameter",
        ));
    }
    let fixed = params.len().saturating_sub(usize::from(rest));
    let required = fixed.saturating_sub(optional);
    out.push("(")?;
    for (i, param) in params.iter().enumerate() {
        if i != 0 {
            out.push(", ")?;
        }
        if i >= fixed {
            out.push("...")?;
        }
        if i >= required && i < fixed {
            // `arg?: T` already admits `undefined`; printing it again is noise.
            out.format(format_args!("arg{i}?: "))?;
            write_type(out, &crate::types::shown_beside_optional_marker(param))?;
        } else {
            out.format(format_args!("arg{i}: "))?;
            write_type(out, param)?;
        }
    }
    out.push(")")
}

fn write_intrinsic(out: &mut Writer, kind: Intrinsic) -> Result<(), RenderError> {
    if matches!(kind, Intrinsic::JsonStringify) {
        return out.push(
            "JSON.stringify<T>(value: T, replacer?: null, space?: number | string | null): string",
        );
    }
    if matches!(kind, Intrinsic::JsonParse) {
        return out.push("JSON.parse(text: string): unknown");
    }
    out.push(kind.name())?;
    out.push("(")?;
    write_params(
        out,
        &kind.params(),
        &TypeParamSubstitution::new(),
        &CopyBudget::default(),
    )?;
    out.push("): ")?;
    write_type(out, &kind.ret())
}

pub(super) fn write_generic_list(
    out: &mut Writer,
    generics: &crate::GenericParameters,
) -> Result<(), RenderError> {
    if generics.is_empty() {
        return Ok(());
    }
    out.push("<")?;
    for (i, generic) in generics.iter().enumerate() {
        if i != 0 {
            out.push(", ")?;
        }
        out.push(generic)?;
        if let Some(constraint) = generics.constraints.get(generic) {
            out.push(" extends ")?;
            write_type(out, constraint)?;
        }
        if let Some(default) = generics.defaults.get(generic) {
            out.push(" = ")?;
            write_type(out, default)?;
        }
    }
    out.push(">")
}
#[cfg(test)]
mod tests {
    use super::*;

    fn format_signature(kind: SignatureKind<'_>, substitution: &TypeParamSubstitution) -> String {
        super::format_signature(kind, substitution).unwrap()
    }

    #[test]
    fn oversized_signature_does_not_hide_invalid_predicate() {
        let predicate = crate::TypePredicate {
            parameter_index: 9,
            asserted_type: Type::String,
            kind: crate::PredicateKind::Guard,
            subject: crate::PredicateSubject::Parameter,
        };
        let name = "f".repeat(100_000);
        let result = super::format_signature(
            SignatureKind::Function {
                name: &name,
                generics: &Default::default(),
                params: &[],
                ret: &Type::Boolean,
                doc: None,
                predicate: Some(&predicate),
            },
            &TypeParamSubstitution::new(),
        );
        assert!(matches!(result, Err(RenderError::InvalidMetadata(_))));
    }

    #[test]
    fn function_no_generics_no_params() {
        let out = format_signature(
            SignatureKind::Function {
                name: "main",
                generics: &Default::default(),
                params: &[],
                ret: &Type::Void,
                doc: None,
                predicate: None,
            },
            &TypeParamSubstitution::new(),
        );
        assert_eq!(out, "function main(): void");
    }

    #[test]
    fn formats_this_predicate_signatures_with_no_params() {
        let guard = crate::TypePredicate {
            parameter_index: 0,
            asserted_type: Type::String,
            kind: crate::PredicateKind::Guard,
            subject: crate::PredicateSubject::This,
        };
        let asserts = crate::TypePredicate {
            parameter_index: 4,
            asserted_type: Type::String,
            kind: crate::PredicateKind::Asserts,
            subject: crate::PredicateSubject::This,
        };
        let truthy = crate::TypePredicate {
            parameter_index: 0,
            asserted_type: Type::Unknown,
            kind: crate::PredicateKind::AssertsTruthy,
            subject: crate::PredicateSubject::This,
        };
        let render = |name: &str, ret: &Type, predicate: &crate::TypePredicate| {
            format_signature(
                SignatureKind::Function {
                    name,
                    generics: &Default::default(),
                    params: &[],
                    ret,
                    doc: None,
                    predicate: Some(predicate),
                },
                &TypeParamSubstitution::new(),
            )
        };
        assert_eq!(
            render("isText", &Type::Boolean, &guard),
            "function isText(): this is string"
        );
        assert_eq!(
            render("assertText", &Type::Void, &asserts),
            "function assertText(): asserts this is string"
        );
        assert_eq!(
            render("assertTruthy", &Type::Void, &truthy),
            "function assertTruthy(): asserts this"
        );

        let generic_guard = crate::TypePredicate {
            parameter_index: 0,
            asserted_type: Type::ClassRef {
                mangled: crate::mangle::package_symbol("main", "Leaf"),
                package: crate::Package("main".into()),
                name: "Leaf".into(),
                args: vec![Type::TypeVar("T".into())],
            },
            kind: crate::PredicateKind::Guard,
            subject: crate::PredicateSubject::This,
        };
        let sig = crate::MethodSig {
            overloads: Vec::new(),
            optional: false,
            generics: Default::default(),
            params: Vec::new(),
            ret: Type::Boolean,
            predicate: Some(generic_guard),
            private_name: false,
            abstract_member: false,
            inherited_from: None,
            reads_this: false,
            doc: None,
        };
        let receiver = Type::ClassRef {
            mangled: crate::mangle::package_symbol("main", "Node"),
            package: crate::Package("main".into()),
            name: "Node".into(),
            args: vec![Type::Number],
        };
        let sub = TypeParamSubstitution::from_pairs(&["T".to_string()], &[Type::Number]);
        assert_eq!(
            format_signature(
                SignatureKind::Method {
                    receiver_ty: &receiver,
                    member: crate::MemberKey::Named("isLeaf"),
                    sig: &sig,
                },
                &sub,
            ),
            "Node<number>.isLeaf(): this is Leaf<number>"
        );
    }

    #[test]
    fn function_with_named_params() {
        let out = format_signature(
            SignatureKind::Function {
                name: "id",
                generics: &crate::GenericParameters::unconstrained(vec!["T".to_string()]),
                params: &[Param::new("x", Type::TypeVar("T".to_string()))],
                ret: &Type::TypeVar("T".to_string()),
                doc: None,
                predicate: None,
            },
            &TypeParamSubstitution::new(),
        );
        assert_eq!(out, "function id<T>(x: T): T");
    }

    #[test]
    fn function_multi_param_and_generic_named() {
        let out = format_signature(
            SignatureKind::Function {
                name: "pair",
                generics: &crate::GenericParameters::unconstrained(vec![
                    "T".to_string(),
                    "U".to_string(),
                ]),
                params: &[
                    Param::new("a", Type::TypeVar("T".to_string())),
                    Param::new("b", Type::TypeVar("U".to_string())),
                ],
                ret: &Type::TypeVar("T".to_string()),
                doc: None,
                predicate: None,
            },
            &TypeParamSubstitution::new(),
        );
        assert_eq!(out, "function pair<T, U>(a: T, b: U): T");
    }

    #[test]
    fn generic_signature_renders_constraints_and_defaults() {
        let generics = crate::GenericParameters {
            names: vec!["T".to_string(), "U".to_string()],
            constraints: Box::new(std::collections::BTreeMap::from([(
                "T".to_string(),
                Type::String,
            )])),
            defaults: Box::new(std::collections::BTreeMap::from([
                ("T".to_string(), Type::StringLiteral("a".to_string())),
                ("U".to_string(), Type::TypeVar("T".to_string())),
            ])),
        };
        let rendered = format_signature(
            SignatureKind::Function {
                name: "f",
                generics: &generics,
                params: &[Param::new("x", Type::TypeVar("T".to_string()))],
                ret: &Type::TypeVar("U".to_string()),
                doc: None,
                predicate: None,
            },
            &TypeParamSubstitution::new(),
        );
        assert_eq!(
            rendered,
            "function f<T extends string = \"a\", U = T>(x: T): U"
        );
    }

    #[test]
    fn function_falls_back_to_positional_when_names_empty() {
        let out = format_signature(
            SignatureKind::Function {
                name: "string_concat",
                generics: &Default::default(),
                params: &[Param::anon(Type::String), Param::anon(Type::String)],
                ret: &Type::String,
                doc: None,
                predicate: None,
            },
            &TypeParamSubstitution::new(),
        );
        assert_eq!(out, "function string_concat(string, string): string");
    }

    #[test]
    fn anon_function() {
        let out = format_signature(
            SignatureKind::Anon {
                params: &[Type::Number, Type::String],
                ret: &Type::Boolean,
                has_rest: false,
                optional: 0,
            },
            &TypeParamSubstitution::new(),
        );
        assert_eq!(out, "(arg0: number, arg1: string) => boolean");
    }

    /// A dropped `has_rest` renders a *different type* than the one the message
    /// is about — the arity message says `1+` while the lift shows a fixed arity.
    #[test]
    fn anon_function_with_rest() {
        let out = format_signature(
            SignatureKind::Anon {
                params: &[Type::Number, Type::Array(Box::new(Type::Number))],
                ret: &Type::Number,
                has_rest: true,
                optional: 0,
            },
            &TypeParamSubstitution::new(),
        );
        assert_eq!(out, "(arg0: number, ...arg1: number[]) => number");
    }

    #[test]
    fn method_no_generics() {
        let sig = MethodSig {
            overloads: Vec::new(),
            optional: false,
            generics: Default::default(),
            params: vec![],
            ret: Type::String,
            predicate: None,
            doc: None,
            private_name: false,
            abstract_member: false,
            inherited_from: None,
            reads_this: false,
        };
        let sub = TypeParamSubstitution::new();
        let out = format_signature(
            SignatureKind::Method {
                receiver_ty: &Type::Number,
                member: crate::MemberKey::Named("toString"),
                sig: &sig,
            },
            &sub,
        );
        assert_eq!(out, "number.toString(): string");
    }

    #[test]
    fn method_on_union_receiver_parenthesizes_it() {
        let sig = MethodSig {
            overloads: Vec::new(),
            optional: false,
            generics: Default::default(),
            params: vec![],
            ret: Type::String,
            predicate: None,
            doc: None,
            private_name: false,
            abstract_member: false,
            inherited_from: None,
            reads_this: false,
        };
        let receiver = Type::Union(vec![
            Type::Array(Box::new(Type::Number)),
            Type::Array(Box::new(Type::String)),
        ]);
        let sub = TypeParamSubstitution::new();
        let out = format_signature(
            SignatureKind::Method {
                receiver_ty: &receiver,
                member: crate::MemberKey::Named("join"),
                sig: &sig,
            },
            &sub,
        );
        assert_eq!(out, "(number[] | string[]).join(): string");
    }

    #[test]
    fn method_substitutes_interface_generic_with_named_param() {
        let sig = MethodSig {
            overloads: Vec::new(),
            optional: false,
            generics: crate::GenericParameters::unconstrained(vec!["U".to_string()]),
            params: vec![Param::new(
                "fn",
                Type::Function {
                    generics: Default::default(),
                    params: vec![Type::TypeVar("T".to_string())],
                    ret: Box::new(Type::TypeVar("U".to_string())),
                    predicate: None,
                    has_rest: false,
                    optional: 0,
                },
            )],
            ret: Type::Array(Box::new(Type::TypeVar("U".to_string()))),
            predicate: None,
            doc: None,
            private_name: false,
            abstract_member: false,
            inherited_from: None,
            reads_this: false,
        };
        let sub = TypeParamSubstitution::from_pairs(&["T".to_string()], &[Type::Number]);
        let out = format_signature(
            SignatureKind::Method {
                receiver_ty: &Type::Array(Box::new(Type::Number)),
                member: crate::MemberKey::Named("map"),
                sig: &sig,
            },
            &sub,
        );
        assert_eq!(out, "number[].map<U>(fn: (arg0: number) => U): U[]");
    }

    #[test]
    fn method_on_interface_ref_multi_arg_with_named_param() {
        let sig = MethodSig {
            overloads: Vec::new(),
            optional: false,
            generics: Default::default(),
            params: vec![Param::new("key", Type::TypeVar("K".to_string()))],
            ret: Type::TypeVar("V".to_string()),
            predicate: None,
            doc: None,
            private_name: false,
            abstract_member: false,
            inherited_from: None,
            reads_this: false,
        };
        let receiver = Type::InterfaceRef {
            mangled: crate::mangle::prelude("Map"),
            package: crate::Package::prelude(),
            name: "Map".to_string(),
            args: vec![Type::String, Type::Number],
        };
        let sub = TypeParamSubstitution::from_pairs(
            &["K".to_string(), "V".to_string()],
            &[Type::String, Type::Number],
        );
        let out = format_signature(
            SignatureKind::Method {
                receiver_ty: &receiver,
                member: crate::MemberKey::Named("get"),
                sig: &sig,
            },
            &sub,
        );
        assert_eq!(out, "Map<string, number>.get(key: string): number");
    }

    #[test]
    fn method_falls_back_to_positional_when_names_empty() {
        let sig = MethodSig {
            overloads: Vec::new(),
            optional: false,
            generics: Default::default(),
            params: vec![Param::anon(Type::TypeVar("K".to_string()))],
            ret: Type::TypeVar("V".to_string()),
            predicate: None,
            doc: None,
            private_name: false,
            abstract_member: false,
            inherited_from: None,
            reads_this: false,
        };
        let receiver = Type::InterfaceRef {
            mangled: crate::mangle::prelude("Map"),
            package: crate::Package::prelude(),
            name: "Map".to_string(),
            args: vec![Type::String, Type::Number],
        };
        let sub = TypeParamSubstitution::from_pairs(
            &["K".to_string(), "V".to_string()],
            &[Type::String, Type::Number],
        );
        let out = format_signature(
            SignatureKind::Method {
                receiver_ty: &receiver,
                member: crate::MemberKey::Named("get"),
                sig: &sig,
            },
            &sub,
        );
        assert_eq!(out, "Map<string, number>.get(string): number");
    }

    #[test]
    fn intrinsic_assert() {
        let out = format_signature(
            SignatureKind::Intrinsic {
                kind: Intrinsic::Assert,
            },
            &TypeParamSubstitution::new(),
        );
        assert_eq!(
            out,
            "assert(condition: boolean, message: string = \"assertion failed\"): void"
        );
    }
}
