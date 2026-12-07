//! TypeScript's built-in utility types (`Partial`, `Pick`, `ReturnType`, …).
//!
//! Each is a prelude type alias whose body is an application of itself. The
//! typechecker evaluates an application in Rust once its arguments are
//! concrete (`typechecker::infer::utility_types`); a path that substitutes the
//! body without evaluating it still yields the application itself, never a
//! silently wrong type.

use std::collections::BTreeMap;

use crate::runtime::prelude::declaration::doc;
use crate::typechecker::infer::utility_types::Utility;
use crate::{GenericParameters, Package, Span, Type, TypeKind, TypeSymbol};

/// A utility's type parameters, the `lib.es5.d.ts` declaration shown in its
/// docs, and its doc comment.
struct UtilityDeclaration {
    utility: Utility,
    params: &'static [&'static str],
    declaration: &'static str,
    doc: &'static str,
}

const UTILITIES: &[UtilityDeclaration] = &[
    UtilityDeclaration {
        utility: Utility::FlatArray,
        params: &["Arr", "Depth"],
        declaration: "type FlatArray<Arr, Depth extends number> = { done: Arr; recur: Arr extends ReadonlyArray<infer InnerArr> ? FlatArray<InnerArr, [-1, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20][Depth]> : Arr; }[Depth extends -1 ? \"done\" : \"recur\"];",
        doc: "/** The element type after flattening an array through `Depth` levels. */",
    },
    UtilityDeclaration {
        utility: Utility::Partial,
        params: &["T"],
        declaration: "type Partial<T> = { [P in keyof T]?: T[P] };",
        doc: "/** Make all properties in `T` optional. */",
    },
    UtilityDeclaration {
        utility: Utility::Required,
        params: &["T"],
        declaration: "type Required<T> = { [P in keyof T]-?: T[P] };",
        doc: "/** Make all properties in `T` required. */",
    },
    UtilityDeclaration {
        utility: Utility::Readonly,
        params: &["T"],
        declaration: "type Readonly<T> = { readonly [P in keyof T]: T[P] };",
        doc: "/** Make all properties in `T` readonly. */",
    },
    UtilityDeclaration {
        utility: Utility::Pick,
        params: &["T", "K"],
        declaration: "type Pick<T, K extends keyof T> = { [P in K]: T[P] };",
        doc: "/** From `T`, pick a set of properties whose keys are in the union `K`. */",
    },
    UtilityDeclaration {
        utility: Utility::Omit,
        params: &["T", "K"],
        declaration: "type Omit<T, K extends string | number> = Pick<T, Exclude<keyof T, K>>;",
        doc: "/** Construct a type with the properties of `T` except for those in type `K`. */",
    },
    UtilityDeclaration {
        utility: Utility::Exclude,
        params: &["T", "U"],
        declaration: "type Exclude<T, U> = T extends U ? never : T;",
        doc: "/** Exclude from `T` those types that are assignable to `U`. */",
    },
    UtilityDeclaration {
        utility: Utility::Extract,
        params: &["T", "U"],
        declaration: "type Extract<T, U> = T extends U ? T : never;",
        doc: "/** Extract from `T` those types that are assignable to `U`. */",
    },
    UtilityDeclaration {
        utility: Utility::NonNullable,
        params: &["T"],
        declaration: "type NonNullable<T> = T & {};",
        doc: "/** Exclude `null` and `undefined` from `T`. */",
    },
    UtilityDeclaration {
        utility: Utility::Parameters,
        params: &["T"],
        declaration: "type Parameters<T extends (...args: never[]) => unknown> = T extends (...args: infer P) => unknown ? P : never;",
        doc: "/** Obtain the parameters of a function type in a tuple. */",
    },
    UtilityDeclaration {
        utility: Utility::ReturnType,
        params: &["T"],
        declaration: "type ReturnType<T extends (...args: never[]) => unknown> = T extends (...args: never[]) => infer R ? R : never;",
        doc: "/** Obtain the return type of a function type. */",
    },
    UtilityDeclaration {
        utility: Utility::NoInfer,
        params: &["T"],
        declaration: "type NoInfer<T> = intrinsic;",
        doc: "/** Marker for non-inference type position: `T` is not inferred from it. */",
    },
    UtilityDeclaration {
        utility: Utility::Uppercase,
        params: &["S"],
        declaration: "type Uppercase<S extends string> = intrinsic;",
        doc: "/** Convert string literal type to uppercase. */",
    },
    UtilityDeclaration {
        utility: Utility::Lowercase,
        params: &["S"],
        declaration: "type Lowercase<S extends string> = intrinsic;",
        doc: "/** Convert string literal type to lowercase. */",
    },
    UtilityDeclaration {
        utility: Utility::Capitalize,
        params: &["S"],
        declaration: "type Capitalize<S extends string> = intrinsic;",
        doc: "/** Convert first character of string literal type to uppercase. */",
    },
    UtilityDeclaration {
        utility: Utility::Uncapitalize,
        params: &["S"],
        declaration: "type Uncapitalize<S extends string> = intrinsic;",
        doc: "/** Convert first character of string literal type to lowercase. */",
    },
];

/// The `lib.es5.d.ts` declaration of the utility type `mangled` names, which
/// its self-referencing alias body cannot spell.
pub(crate) fn declaration_text(mangled: &crate::MangledName) -> Option<&'static str> {
    let utility = crate::typechecker::infer::utility_types::utility(mangled)?;
    UTILITIES
        .iter()
        .find(|declaration| declaration.utility == utility)
        .map(|declaration| declaration.declaration)
}

/// The bound of each constrained utility parameter.
fn constraints(utility: Utility) -> BTreeMap<String, Type> {
    let callable = || Type::Function {
        generics: Default::default(),
        params: vec![Type::Array(Box::new(Type::Never))],
        optional: 0,
        ret: Box::new(Type::Unknown),
        predicate: None,
        has_rest: true,
    };
    match utility {
        Utility::FlatArray => BTreeMap::from([("Depth".to_string(), Type::Number)]),
        Utility::Pick => BTreeMap::from([(
            "K".to_string(),
            Type::KeyOf(Box::new(Type::TypeVar("T".to_string()))),
        )]),
        Utility::Omit => BTreeMap::from([(
            "K".to_string(),
            Type::union(vec![Type::String, Type::Number]),
        )]),
        Utility::Parameters | Utility::ReturnType => {
            BTreeMap::from([("T".to_string(), callable())])
        }
        mapping if mapping.is_string_mapping() => BTreeMap::from([("S".to_string(), Type::String)]),
        _ => BTreeMap::new(),
    }
}

pub(crate) fn declare_types(defs: &mut crate::PackageDeclaration) {
    for declaration in UTILITIES {
        let name = declaration.utility.name();
        let names: Vec<String> = declaration.params.iter().map(ToString::to_string).collect();
        let mangled = crate::mangle::prelude(name);
        let ty = Type::alias_ref(
            Package::prelude(),
            name,
            mangled.clone(),
            names.iter().cloned().map(Type::TypeVar).collect(),
        );
        defs.types.insert(
            name.to_string(),
            TypeSymbol {
                name: name.to_string(),
                mangled_name: mangled,
                declaration_span: Span::at(crate::FileId::PRELUDE),
                kind: TypeKind::Alias {
                    generics: GenericParameters {
                        names,
                        constraints: Box::new(constraints(declaration.utility)),
                        defaults: Box::default(),
                    },
                    ty,
                    doc: doc(declaration.doc),
                },
                type_only: false,
            },
        );
    }
}
