//! The bodies of the type aliases a program declares or imports, for reading
//! through a bare [`Type::AliasRef`], which carries none.

use std::collections::{BTreeMap, BTreeSet};

use crate::compiler_limits::MAX_TYPE_DEPTH;
use crate::type_size::{TypeLimits, TypeTooLarge};
use crate::typechecker::type_param_substitution::TypeParamSubstitution;
use crate::{MangledName, PackageDeclaration, Type, TypeKind, TypeSymbol, TypedAst, TypedTypeDecl};

/// Imported aliases are keyed by nominal identity. Local ones use their source
/// names, because the typed declaration nodes do not retain their mangled
/// identities.
pub(crate) struct AliasBodies {
    imported: BTreeMap<MangledName, AliasBody>,
    local: BTreeMap<String, AliasBody>,
    /// Names that modules of the package declare with different bodies, so a
    /// reference by name can't tell which one it means.
    ambiguous: BTreeSet<String>,
}

#[derive(PartialEq)]
struct AliasBody {
    generics: Vec<String>,
    ty: Type,
}

impl AliasBodies {
    /// The aliases `ta` declares and those of `dependencies`.
    pub(crate) fn of(ta: &TypedAst, dependencies: &[&PackageDeclaration]) -> Self {
        let mut bodies = Self::local(ta);
        for package in dependencies {
            bodies.import_package(package);
        }
        bodies
    }

    pub(crate) fn local(ta: &TypedAst) -> Self {
        let mut local = BTreeMap::new();
        let mut ambiguous = BTreeSet::new();
        for decl in &ta.types {
            let TypedTypeDecl::Alias(alias) = decl else {
                continue;
            };
            let name = &alias.name.name;
            let body = AliasBody {
                generics: alias.generics.to_vec(),
                ty: alias.ty.clone(),
            };
            if local.get(name).is_some_and(|other| *other != body) {
                ambiguous.insert(name.clone());
            }
            local.insert(name.clone(), body);
        }
        Self {
            imported: BTreeMap::new(),
            local,
            ambiguous,
        }
    }

    /// Records every alias `package` declares, in its namespaces too.
    pub(crate) fn import_package(&mut self, package: &PackageDeclaration) {
        for symbol in package.types.values().chain(package.runtime_types.values()) {
            self.import(symbol);
        }
        self.import_namespaces(&package.namespaces);
    }

    fn import_namespaces(&mut self, namespaces: &BTreeMap<String, crate::NamespaceSymbol>) {
        for namespace in namespaces.values() {
            for symbol in namespace.types.values() {
                self.import(symbol);
            }
            self.import_namespaces(&namespace.namespaces);
        }
    }

    /// Records `symbol` if it is an alias that isn't recorded yet.
    pub(crate) fn import(&mut self, symbol: &TypeSymbol) {
        if let TypeKind::Alias { generics, ty, .. } = &symbol.kind {
            self.imported
                .entry(symbol.mangled_name.clone())
                .or_insert_with(|| AliasBody {
                    generics: generics.to_vec(),
                    ty: ty.clone(),
                });
        }
    }

    /// The type parameters of the alias, or `None` for one with no recorded
    /// declaration.
    pub(crate) fn generics(&self, mangled: &MangledName, name: &str) -> Option<&[String]> {
        Some(&self.get(mangled, name)?.generics)
    }

    /// The body `ty` refers to, one level down and peeled, with the type
    /// arguments applied. `None` when `ty` is no alias reference, or one with
    /// no recorded declaration. For an ambiguous name this is the last
    /// declaration's body; [`resolve`](Self::resolve) gives none.
    pub(crate) fn body(
        &self,
        ty: &Type,
        limits: &TypeLimits,
    ) -> Result<Option<Type>, TypeTooLarge> {
        let Type::AliasRef {
            mangled,
            name,
            args,
            ..
        } = ty.peel()
        else {
            return Ok(None);
        };
        let Some(AliasBody { generics, ty: body }) = self.get(mangled, name) else {
            return Ok(None);
        };
        if generics.is_empty() {
            return Ok(Some(body.peel().clone()));
        }
        let body = TypeParamSubstitution::instantiation(generics, args).apply(body, limits)?;
        Ok(Some(body.peel().clone()))
    }

    /// [`body`](Self::body) through aliases of aliases. `None` for a cycle and
    /// for an ambiguous name too.
    pub(crate) fn resolve(
        &self,
        ty: &Type,
        limits: &TypeLimits,
    ) -> Result<Option<Type>, TypeTooLarge> {
        let mut entered = Vec::new();
        let mut body = ty.peel().clone();
        while matches!(body, Type::AliasRef { .. }) {
            let Some(next) = self.enter(&body, limits, &mut entered)? else {
                return Ok(None);
            };
            body = next;
        }
        Ok((!entered.is_empty()).then_some(body))
    }

    /// `ty` with an alias reference at its top level, or among the members of
    /// its union, replaced by the body. `None` when it has none to replace. A
    /// reference stays in the result where the aliases lead to one without a
    /// body: a cycle, an ambiguous name, or a missing declaration.
    pub(crate) fn resolve_members(
        &self,
        ty: &Type,
        limits: &TypeLimits,
    ) -> Result<Option<Type>, TypeTooLarge> {
        self.resolve_members_within(ty, limits, &mut Vec::new())
    }

    /// `entered` holds the references being replaced; see [`enter`](Self::enter).
    fn resolve_members_within(
        &self,
        ty: &Type,
        limits: &TypeLimits,
        entered: &mut Vec<Type>,
    ) -> Result<Option<Type>, TypeTooLarge> {
        match ty.peel() {
            reference @ Type::AliasRef { .. } => {
                let Some(body) = self.enter(reference, limits, entered)? else {
                    return Ok(None);
                };
                let resolved = self.resolve_members_within(&body, limits, entered)?;
                entered.pop();
                Ok(Some(resolved.unwrap_or(body)))
            }
            Type::Union(members) => {
                let mut replaced = false;
                let mut resolved = Vec::with_capacity(members.len());
                for member in members {
                    let body = self.resolve_members_within(member, limits, entered)?;
                    replaced |= body.is_some();
                    resolved.push(body.unwrap_or_else(|| member.clone()));
                }
                Ok(replaced.then(|| Type::union(resolved)))
            }
            _ => Ok(None),
        }
    }

    /// The body of `reference`, which joins `entered`. `None`, leaving `entered`
    /// as it is, for a reference that has no body to give or is entered already,
    /// as in `type A = A | string`. The arguments count: `Nullable<Nullable<T>>` is no
    /// cycle, and an alias that grows its own arguments ends at a type limit.
    fn enter(
        &self,
        reference: &Type,
        limits: &TypeLimits,
        entered: &mut Vec<Type>,
    ) -> Result<Option<Type>, TypeTooLarge> {
        limits.budget().charge_work(1)?;
        if entered.len() >= MAX_TYPE_DEPTH as usize {
            return Err(TypeTooLarge::Depth);
        }
        if self.is_ambiguous(reference) || entered.contains(reference) {
            return Ok(None);
        }
        let body = self.body(reference, limits)?;
        if body.is_some() {
            entered.push(reference.clone());
        }
        Ok(body)
    }

    fn is_ambiguous(&self, reference: &Type) -> bool {
        matches!(reference, Type::AliasRef { mangled, name, .. }
            if !self.imported.contains_key(mangled) && self.ambiguous.contains(name))
    }

    fn get(&self, mangled: &MangledName, name: &str) -> Option<&AliasBody> {
        self.imported.get(mangled).or_else(|| self.local.get(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{GenericParameters, NamespaceSymbol, Package, Span};

    fn reference(package: &str, name: &str, args: Vec<Type>) -> Type {
        Type::AliasRef {
            package: Package(package.into()),
            mangled: crate::mangle::package_symbol(package, name),
            name: name.into(),
            args,
        }
    }

    fn array(element: Type) -> Type {
        Type::Array(Box::new(element))
    }

    fn alias(name: &str, generics: Vec<&str>, ty: Type) -> TypeSymbol {
        TypeSymbol {
            name: name.into(),
            mangled_name: crate::mangle::package_symbol("@t/dep", name),
            declaration_span: Span::at(crate::FileId(0)),
            kind: TypeKind::Alias {
                generics: GenericParameters::unconstrained(
                    generics.into_iter().map(str::to_owned).collect(),
                ),
                ty,
                doc: None,
            },
            type_only: false,
        }
    }

    /// `@t/dep`, which exports `aliases`.
    fn package(aliases: Vec<(&str, Vec<&str>, Type)>) -> PackageDeclaration {
        let mut package = PackageDeclaration::with_package("@t/dep");
        for (name, generics, ty) in aliases {
            package.types.insert(name.into(), alias(name, generics, ty));
        }
        package
    }

    fn bodies(aliases: Vec<(&str, Vec<&str>, Type)>) -> AliasBodies {
        AliasBodies::of(&TypedAst::new(), &[&package(aliases)])
    }

    fn local_alias(name: &str, ty: Type, file: u32) -> TypedTypeDecl {
        TypedTypeDecl::Alias(crate::TypedTypeAliasDecl {
            name: crate::Ident {
                name: name.into(),
                span: Span::at(crate::FileId(file)),
            },
            generics: GenericParameters::unconstrained(Vec::new()),
            ty,
            doc: None,
        })
    }

    #[test]
    fn an_imported_alias_resolves_through_other_aliases_with_its_arguments() {
        let mut package = package(vec![
            ("List", vec!["T"], array(Type::TypeVar("T".into()))),
            (
                "Names",
                vec![],
                reference("@t/dep", "List", vec![Type::String]),
            ),
        ]);
        let again = alias("Again", vec![], reference("@t/dep", "Names", vec![]));
        package.namespaces.insert(
            "Inner".into(),
            NamespaceSymbol {
                name: "Inner".into(),
                mangled_prefix: crate::mangle::package_symbol("@t/dep", "Inner"),
                declaration_span: Span::at(crate::FileId(0)),
                values: BTreeMap::new(),
                types: BTreeMap::from([("Again".into(), again)]),
                namespaces: BTreeMap::new(),
                doc: None,
            },
        );
        let bodies = AliasBodies::of(&TypedAst::new(), &[&package]);
        let limits = TypeLimits::default();
        for name in ["Names", "Again"] {
            let ty = reference("@t/dep", name, vec![]);
            assert_eq!(
                bodies.resolve(&ty, &limits).unwrap(),
                Some(array(Type::String)),
                "{name}"
            );
        }
        let optional = Type::union(vec![reference("@t/dep", "Again", vec![]), Type::Null]);
        assert_eq!(bodies.resolve(&optional, &limits).unwrap(), None);
        assert_eq!(
            bodies.resolve_members(&optional, &limits).unwrap(),
            Some(Type::union(vec![array(Type::String), Type::Null]))
        );
        assert_eq!(
            bodies.resolve_members(&Type::String, &limits).unwrap(),
            None
        );
    }

    #[test]
    fn an_alias_applied_to_itself_is_no_cycle() {
        let nullable = |ty| reference("@t/dep", "Nullable", vec![ty]);
        let bodies = bodies(vec![
            (
                "Nullable",
                vec!["T"],
                Type::union(vec![Type::TypeVar("T".into()), Type::Null]),
            ),
            ("Id", vec!["T"], Type::TypeVar("T".into())),
        ]);
        let limits = TypeLimits::default();
        assert_eq!(
            bodies
                .resolve_members(&nullable(nullable(Type::String)), &limits)
                .unwrap(),
            Some(Type::union(vec![Type::String, Type::Null]))
        );
        let id = |ty| reference("@t/dep", "Id", vec![ty]);
        assert_eq!(
            bodies
                .resolve(&id(id(array(Type::Number))), &limits)
                .unwrap(),
            Some(array(Type::Number))
        );
    }

    #[test]
    fn an_alias_that_never_ends_stops_at_a_limit() {
        // `type Grow<T> = Grow<T[]> | T`
        let grow = |ty| reference("@t/dep", "Grow", vec![ty]);
        let parameter = || Type::TypeVar("T".into());
        let bodies = bodies(vec![(
            "Grow",
            vec!["T"],
            Type::union(vec![grow(array(parameter())), parameter()]),
        )]);
        let resolved = crate::compiler_thread::on_compiler_stack(|| {
            bodies.resolve_members(&grow(Type::Number), &TypeLimits::default())
        })
        .unwrap();
        assert!(resolved.is_err());
    }

    /// `type A1 = A0 | B0; type B1 = A0 | B0`, and so on: each layer doubles
    /// the references to follow.
    #[test]
    fn aliases_that_fan_out_stop_at_the_work_limit() {
        let mut ast = TypedAst::new();
        for layer in 0..64_u32 {
            let ty = match layer.checked_sub(1) {
                None => Type::String,
                Some(below) => Type::union(vec![
                    reference("main", &format!("A{below}"), vec![]),
                    reference("main", &format!("B{below}"), vec![]),
                ]),
            };
            for name in ["A", "B"] {
                ast.types
                    .push(local_alias(&format!("{name}{layer}"), ty.clone(), 0));
            }
        }
        let limits = TypeLimits::with_work_allowance(10_000);
        assert_eq!(
            AliasBodies::local(&ast)
                .resolve_members(&reference("main", "A63", vec![]), &limits)
                .unwrap_err(),
            TypeTooLarge::Work
        );
    }

    #[test]
    fn a_name_two_modules_declare_differently_does_not_resolve() {
        let mut ast = TypedAst::new();
        ast.types.push(local_alias("Row", array(Type::Number), 0));
        ast.types.push(local_alias("Row", array(Type::String), 1));
        ast.types.push(local_alias("Same", array(Type::Number), 0));
        ast.types.push(local_alias("Same", array(Type::Number), 1));
        let bodies = AliasBodies::local(&ast);
        let limits = TypeLimits::default();
        let row = reference("main", "Row", vec![]);
        assert_eq!(bodies.resolve(&row, &limits).unwrap(), None);
        assert_eq!(bodies.resolve_members(&row, &limits).unwrap(), None);
        let same = reference("main", "Same", vec![]);
        assert_eq!(
            bodies.resolve(&same, &limits).unwrap(),
            Some(array(Type::Number))
        );
    }

    #[test]
    fn aliases_without_an_end_or_a_declaration_do_not_resolve() {
        let bodies = bodies(vec![
            ("Loop", vec![], reference("@t/dep", "Back", vec![])),
            ("Back", vec![], reference("@t/dep", "Loop", vec![])),
        ]);
        let limits = TypeLimits::default();
        assert_eq!(
            bodies
                .resolve(&reference("@t/dep", "Loop", vec![]), &limits)
                .unwrap(),
            None
        );
        let unknown = reference("@t/dep", "Missing", vec![]);
        assert_eq!(bodies.resolve(&unknown, &limits).unwrap(), None);
        assert_eq!(bodies.resolve_members(&unknown, &limits).unwrap(), None);
    }
}
