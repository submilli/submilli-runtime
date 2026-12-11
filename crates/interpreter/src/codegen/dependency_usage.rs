use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use crate::{
    MangledName, NamespaceSymbol, PackageDeclaration, Shape, Type, TypeKind, TypeSymbol, ValueKind,
    ValueSymbol,
};

/// The `ObjectConstructor` helpers that reading, writing and checking a value
/// with an index signature call.
pub(super) const RECORD_HELPERS: [&str; 6] = [
    "#getField",
    "#setField",
    "#recordValues",
    "#hasField",
    "#quotedRecordKeys",
    "#matchesKeyDomain",
];

pub struct DependencyValue<'a> {
    pub package: &'a PackageDeclaration,
    pub export_name: Cow<'a, str>,
    pub symbol: &'a ValueSymbol,
}

pub struct DependencyType<'a> {
    pub package: &'a PackageDeclaration,
    pub name: &'a str,
    pub symbol: &'a TypeSymbol,
    pub full: bool,
}

#[derive(Debug)]
pub struct DependencyUsage {
    values: BTreeSet<MangledName>,
    members: BTreeSet<MangledName>,
    types: BTreeSet<MangledName>,
    member_types: BTreeSet<MangledName>,
    shapes: BTreeSet<Shape>,
    /// Shapes whose whole subtree `collect_type` has walked, unlike `shapes`,
    /// which `note_shape` also fills.
    collected_shapes: BTreeSet<Shape>,
    /// Links from a subclass's inherited mutable static global (`Sub#static#x`)
    /// to its immediate parent's static global (`Parent#static#x`).
    inherited_static_links: BTreeMap<MangledName, MangledName>,
    uses_bigint: bool,
}

impl DependencyUsage {
    pub(crate) fn empty() -> Self {
        Self {
            values: BTreeSet::new(),
            members: BTreeSet::new(),
            types: BTreeSet::new(),
            member_types: BTreeSet::new(),
            shapes: BTreeSet::new(),
            collected_shapes: BTreeSet::new(),
            inherited_static_links: BTreeMap::new(),
            uses_bigint: false,
        }
    }

    pub(crate) fn note_inherited_static_link(
        &mut self,
        sub_global: MangledName,
        parent_global: MangledName,
    ) {
        self.inherited_static_links
            .insert(sub_global, parent_global);
    }

    pub(crate) fn finish(mut self, dependencies: &[&PackageDeclaration]) -> Self {
        self.collect_codegen_prelude_values();
        for package in dependencies {
            for symbol in package.runtime_types.values() {
                if let TypeKind::Class {
                    narrowing_checks, ..
                } = &symbol.kind
                    && !narrowing_checks.is_empty()
                {
                    self.note_type(symbol.mangled_name.clone());
                }
            }
        }
        self.resolve_dependency_shapes(dependencies);
        self
    }

    pub fn is_value_used(&self, mangled: &MangledName) -> bool {
        self.values.contains(mangled)
    }

    pub fn is_member_used(&self, mangled: &MangledName) -> bool {
        self.members.contains(mangled)
    }

    pub fn is_type_used(&self, mangled: &MangledName) -> bool {
        self.types.contains(mangled)
    }

    pub fn is_shape_used(&self, shape: &Shape) -> bool {
        self.shapes.contains(shape)
    }

    pub fn uses_bigint(&self) -> bool {
        self.uses_bigint
    }

    pub(crate) fn note_value(&mut self, mangled: MangledName) {
        self.values.insert(mangled);
    }

    pub(crate) fn note_member(&mut self, mangled: MangledName) {
        self.members.insert(mangled);
    }

    pub(crate) fn note_type(&mut self, mangled: MangledName) {
        self.types.insert(mangled);
    }

    pub(crate) fn note_shape(&mut self, shape: Shape) {
        self.shapes.insert(shape);
    }

    pub fn is_host_value_used(&self, module: &str, name: &str) -> bool {
        self.values.contains(&crate::mangle::host(module, name))
    }

    pub fn dependency_values<'a>(
        &self,
        dependencies: &'a [&'a PackageDeclaration],
    ) -> Vec<DependencyValue<'a>> {
        let mut selected: BTreeMap<&'a MangledName, (bool, DependencyValue<'a>)> = BTreeMap::new();
        for package in dependencies {
            for (name, symbol) in &package.values {
                record_used_value(
                    self,
                    package,
                    Cow::Borrowed(name.as_str()),
                    symbol,
                    &mut selected,
                );
            }
            collect_used_namespace_values(self, package, "", &package.namespaces, &mut selected);
        }
        selected.into_values().map(|(_, value)| value).collect()
    }

    pub fn dependency_types<'a>(
        &self,
        dependencies: &'a [&'a PackageDeclaration],
    ) -> Vec<DependencyType<'a>> {
        let mut selected: BTreeMap<
            &'a MangledName,
            (super::TypeSymbolPriority, DependencyType<'a>),
        > = BTreeMap::new();
        for package in dependencies {
            collect_used_types(self, package, &package.types, &mut selected);
            for (name, symbol) in &package.runtime_types {
                record_used_type(self, package, name.as_str(), symbol, false, &mut selected);
            }
            collect_used_namespace_types(self, package, &package.namespaces, &mut selected);
        }
        selected.into_values().map(|(_, ty)| ty).collect()
    }

    pub fn dependency_shapes<'a>(
        &self,
        dependencies: &'a [&'a PackageDeclaration],
    ) -> Vec<&'a Shape> {
        dependencies
            .iter()
            .flat_map(|package| package.shapes.iter())
            .filter(|shape| self.is_shape_used(shape))
            .collect()
    }

    pub fn is_type_fully_used(&self, ty: &TypeSymbol) -> bool {
        self.is_type_used(&ty.mangled_name)
    }

    pub fn is_type_reachable(&self, ty: &TypeSymbol) -> bool {
        self.is_type_used(&ty.mangled_name) || self.member_types.contains(&ty.mangled_name)
    }

    /// Reachability by mangled name alone — a class used *only* through its
    /// statics (`Calc.add(…)`, never constructed) lands in `member_types`, and
    /// still needs its WasmGC types reconstructed on the consumer side.
    pub fn is_type_reachable_by_name(&self, mangled: &MangledName) -> bool {
        self.types.contains(mangled) || self.member_types.contains(mangled)
    }

    pub fn is_interface_member_used(&self, ty: &TypeSymbol, member: &str) -> bool {
        self.is_interface_key_used(ty, crate::MemberKey::Named(member))
    }

    /// Whether a method, property or signature of `ty` is used.
    pub fn is_interface_key_used(&self, ty: &TypeSymbol, member: crate::MemberKey<'_>) -> bool {
        // `BigInt.fromString` is declared for front ends only: it is a compiler
        // intrinsic with no host function under this member's name to import.
        if member.is_named("fromString")
            && ty.mangled_name == crate::mangle::prelude("BigIntConstructor")
        {
            return false;
        }
        self.is_type_used(&ty.mangled_name) || self.is_member_used(&member.symbol(&ty.mangled_name))
    }

    fn resolve_dependency_shapes(&mut self, dependencies: &[&PackageDeclaration]) {
        let values = select_dependency_values(dependencies);
        let types = super::select_dependency_type_symbols(dependencies);
        let mut members: BTreeMap<MangledName, (&crate::TypeSymbol, crate::MemberKey<'_>)> =
            BTreeMap::new();
        // Class statics keyed `Class#static#name`, plus static accessor halves
        // keyed by their declared `function` name. Their call sites lower to
        // plain `Call`/`GlobalRef`, so they surface in `self.values` — resolved
        // in the values loop below to mark the owning class reachable.
        let mut statics: BTreeMap<MangledName, &crate::TypeSymbol> = BTreeMap::new();

        for selected in types.values() {
            let ty_sym = selected.symbol;
            if let TypeKind::Interface { properties, .. } = &ty_sym.kind {
                let keys = ty_sym
                    .kind
                    .interface_members()
                    .map(|(member, _)| member)
                    .chain(properties.keys().map(|name| crate::MemberKey::Named(name)));
                for member in keys {
                    members.insert(member.symbol(&ty_sym.mangled_name), (ty_sym, member));
                }
            }
            if let TypeKind::Class {
                extends,
                statics: static_methods,
                static_fields,
                static_accessors,
                ..
            } = &ty_sym.kind
            {
                for name in static_methods.keys().chain(static_fields.keys()) {
                    statics.insert(
                        crate::mangle::static_member(&ty_sym.mangled_name, name),
                        ty_sym,
                    );
                }
                for sa in static_accessors {
                    statics.insert(sa.function.clone(), ty_sym);
                }
                // Register runtime-exported static globals (including hidden
                // ancestor static fields and subclass inherited mutable static
                // slots) from the dependency's `runtime_globals`, linking
                // inherited slots to their immediate parent only when the
                // producer emitted an `#own` flag.
                for global_key in selected.package.runtime_globals.keys() {
                    let Some(field_name) =
                        super::class_static_field_name(&ty_sym.mangled_name, global_key)
                    else {
                        continue;
                    };
                    statics.insert(global_key.clone(), ty_sym);
                    let own_flag_key = super::inherited_static_own_flag(global_key);
                    if let Some(extends) = extends
                        && selected.package.runtime_globals.contains_key(&own_flag_key)
                    {
                        let parent_key = crate::mangle::static_member(&extends.parent, &field_name);
                        self.inherited_static_links
                            .entry(global_key.clone())
                            .or_insert(parent_key);
                    }
                }
            }
        }

        let mut resolved_values = BTreeSet::new();
        let mut resolved_members = BTreeSet::new();
        let mut resolved_types = BTreeSet::new();
        loop {
            let mut changed = false;

            for mangled in self.values.clone() {
                if !resolved_values.insert(mangled.clone()) {
                    continue;
                }
                if let Some(&sym) = values.get(&mangled) {
                    changed = true;
                    self.collect_value_symbol(sym);
                }
                if let Some(ty_sym) = statics.get(&mangled) {
                    changed = true;
                    self.member_types.insert(ty_sym.mangled_name.clone());
                    self.collect_type_symbol(ty_sym);
                }
                if let Some(parent_key) = self.inherited_static_links.get(&mangled).cloned()
                    && self.values.insert(parent_key)
                {
                    changed = true;
                }
            }

            for mangled in self.members.clone() {
                if !resolved_members.insert(mangled.clone()) {
                    continue;
                }
                if let Some(&sym) = values.get(&mangled) {
                    changed = true;
                    self.values.insert(mangled.clone());
                    self.collect_value_symbol(sym);
                }
                if let Some((ty_sym, member)) = members.get(&mangled) {
                    changed = true;
                    self.member_types.insert(ty_sym.mangled_name.clone());
                    self.collect_type_symbol(ty_sym);
                    if let Some(sig) = ty_sym.kind.interface_member(*member) {
                        for p in &sig.params {
                            self.collect_type(&p.ty);
                        }
                        self.collect_type(&sig.ret);
                    }
                    if let (TypeKind::Interface { properties, .. }, crate::MemberKey::Named(name)) =
                        (&ty_sym.kind, member)
                        && let Some(sig) = properties.get(*name)
                    {
                        self.collect_type(&sig.ty);
                    }
                }
            }

            for mangled in self.types.clone() {
                if !resolved_types.insert(mangled.clone()) {
                    continue;
                }
                if let Some(selected) = types.get(&mangled) {
                    let sym = selected.symbol;
                    changed = true;
                    self.collect_type_symbol(sym);
                    // A used interface imports every member (see
                    // `is_interface_member_used`), so promote each member key too:
                    // members ported to a prelude-host value symbol must resolve to
                    // the Rust impl, not the deleted Wasm wrapper.
                    if let TypeKind::Interface { properties, .. } = &sym.kind {
                        let keys = sym
                            .kind
                            .interface_members()
                            .map(|(member, _)| member)
                            .chain(properties.keys().map(|name| crate::MemberKey::Named(name)));
                        for member in keys {
                            self.members.insert(member.symbol(&sym.mangled_name));
                        }
                    }
                }
            }

            if !changed {
                break;
            }
        }
    }

    fn collect_value_symbol(&mut self, value: &crate::ValueSymbol) {
        match &value.kind {
            ValueKind::Function { .. } => {
                if let Some(signatures) = value.kind.function_signatures() {
                    for sig in signatures {
                        for p in &sig.params {
                            self.collect_type(&p.ty);
                        }
                        self.collect_type(&sig.ret);
                    }
                }
            }
            ValueKind::Let { ty, .. } | ValueKind::Const { ty, .. } => {
                self.collect_type(ty);
            }
        }
    }

    fn collect_type_symbol(&mut self, ty_sym: &crate::TypeSymbol) {
        match &ty_sym.kind {
            TypeKind::Alias { ty, .. } => self.collect_type(ty),
            TypeKind::Interface {
                extends,
                properties,
                methods,
                call,
                construct,
                ..
            } => {
                // A match array's `Array` heritage is declared for front ends;
                // the compiler types its reads itself and needs no Array members.
                let declared_heritage = ty_sym.mangled_name
                    == crate::mangle::prelude("RegExpMatchArray")
                    || ty_sym.mangled_name == crate::mangle::prelude("RegExpExecArray");
                if !declared_heritage {
                    for base in extends {
                        self.collect_type(base);
                    }
                }
                for sig in properties.values() {
                    self.collect_type(&sig.ty);
                }
                for sig in methods.values().chain(call).chain(construct) {
                    for sig in sig.signatures() {
                        for p in &sig.params {
                            self.collect_type(&p.ty);
                        }
                        self.collect_type(&sig.ret);
                    }
                }
            }
            TypeKind::Class {
                fields,
                methods,
                statics,
                static_fields,
                static_accessors,
                constructor,
                ..
            } => {
                for sig in fields.values() {
                    self.collect_type(&sig.ty);
                }
                for sig in methods.values().chain(statics.values()) {
                    for sig in sig.signatures() {
                        for p in &sig.params {
                            self.collect_type(&p.ty);
                        }
                        self.collect_type(&sig.ret);
                    }
                }
                for sig in static_fields.values() {
                    self.collect_type(&sig.ty);
                }
                for sa in static_accessors {
                    match &sa.accessor {
                        crate::AccessorSig::Getter { ret_ty, .. } => self.collect_type(ret_ty),
                        crate::AccessorSig::Setter { param, .. } => self.collect_type(&param.ty),
                    }
                }
                for p in constructor {
                    self.collect_type(&p.ty);
                }
            }
            TypeKind::NumberEnum { .. } | TypeKind::StringEnum { .. } => {}
        }
    }

    /// The import half only. `CodegenAnalysis` calls this through its own
    /// `visit_type` funnel, which also collects the type's closure shapes.
    pub(crate) fn collect_type(&mut self, ty: &Type) {
        if let Some(function) = crate::runtime::json::from_json_function(ty) {
            self.note_value(function);
        }

        if let Some(shape) = Shape::from_type(ty) {
            // A shape carries its member types, so its subtree was collected
            // with it. Walking it again for every expression that has the type
            // is quadratic in the type's depth.
            if !self.collected_shapes.insert(shape.clone()) {
                return;
            }
            if matches!(shape, Shape::Object { .. }) {
                self.collect_typed_object_stringify_host_value();
            }
            self.shapes.insert(shape);
        }
        match ty.peel() {
            Type::TemplateLiteral { substitutions, .. } => {
                self.note_member(crate::mangle::extend(
                    &crate::mangle::prelude("ObjectConstructor"),
                    "#matchesKeyDomain",
                ));
                for inner in substitutions {
                    self.collect_type(inner);
                }
            }
            Type::Object {
                fields,
                index,
                more_indexes,
            } => {
                for index in crate::stored_index_signatures(index, more_indexes) {
                    self.collect_type(&index.value);
                    for helper in RECORD_HELPERS {
                        self.note_member(crate::mangle::extend(
                            &crate::mangle::prelude("ObjectConstructor"),
                            helper,
                        ));
                    }
                }
                for field in fields.values() {
                    self.collect_type(&field.ty);
                }
            }
            Type::Array(elem) => self.collect_type(elem),
            Type::Tuple(elements) => {
                for elem in elements.all_types() {
                    self.collect_type(elem);
                }
            }
            Type::Union(members) | Type::Intersection(members) => {
                for member in members {
                    self.collect_type(member);
                }
            }
            Type::Function { params, ret, .. } => {
                for p in params {
                    self.collect_type(p);
                }
                self.collect_type(ret);
            }
            Type::InterfaceRef { mangled, args, .. }
            | Type::ClassRef { mangled, args, .. }
            | Type::AliasRef { mangled, args, .. } => {
                self.types.insert(mangled.clone());
                for arg in args {
                    self.collect_type(arg);
                }
            }
            Type::NumberEnum { mangled, .. } | Type::StringEnum { mangled, .. } => {
                self.types.insert(mangled.clone());
            }
            Type::Alias { ty, .. } | Type::Refined { ty, .. } | Type::Readonly(ty) => {
                self.collect_type(ty);
            }
            Type::BigInt | Type::BigIntLiteral(_) => {
                self.uses_bigint = true;
            }
            Type::Number
            | Type::NumberLiteral(_)
            | Type::String
            | Type::StringLiteral(_)
            | Type::Uint8Array
            | Type::Boolean
            | Type::BooleanLiteral(_)
            | Type::Null
            | Type::Undefined
            | Type::Void
            | Type::Never
            | Type::Unknown
            | Type::NonPrimitive
            | Type::Error
            | Type::TypeVar(_)
            | Type::GenericParam { .. }
            | Type::KeyOf(_)
            | Type::IndexedAccess { .. }
            | Type::Mapped { .. }
            | Type::Conditional { .. } => {}
        }
    }

    pub(crate) fn collect_json_host_values(&mut self) {
        for name in [
            "parse",
            "parseTypedObject",
            "parseTypedValue",
            "stringify",
            "stringifyPrettyNumber",
            "stringifyPrettyString",
            "diagnosticPathField",
            "diagnosticPathIndex",
            "diagnosticMismatch",
            "diagnosticMissingFields",
            "stringifyTypedObject",
        ] {
            self.values
                .insert(crate::mangle::host(crate::runtime::JSON_MODULE_NAME, name));
        }
    }

    pub(crate) fn collect_typed_object_stringify_host_value(&mut self) {
        self.values.insert(crate::mangle::host(
            crate::runtime::JSON_MODULE_NAME,
            "stringifyTypedObject",
        ));
    }

    pub(crate) fn collect_bigint_host_value(&mut self, name: &str) {
        self.uses_bigint = true;
        self.values.insert(crate::mangle::host(
            crate::runtime::BIGINT_MODULE_NAME,
            name,
        ));
    }

    /// The bigint operator imports a `++`/`--` on a bigint target lowers to.
    /// The target's own type goes through the caller's type funnel.
    pub(crate) fn collect_postfix_bigint_ops(&mut self, ty: &Type) {
        if ty.is_bigint() {
            self.collect_bigint_host_value("fromNumber");
            self.collect_bigint_host_value("add");
            self.collect_bigint_host_value("sub");
        }
    }

    fn collect_codegen_prelude_values(&mut self) {
        for name in [
            "isFinite",
            "isNaN",
            "string_cmp",
            "string_concat",
            "string_eq",
            "vtable_walk_enter",
            "vtable_walk_leave",
        ] {
            self.values.insert(crate::mangle::prelude(name));
        }
        for (iface, member) in [
            ("Boolean", "toJson"),
            ("Boolean", "toString"),
            ("Number", "toJson"),
            ("Number", "toString"),
            ("String", "toJson"),
            ("String", "toString"),
        ] {
            self.members.insert(crate::mangle::extend(
                &crate::mangle::prelude(iface),
                member,
            ));
        }
        // A regex literal constructs its `RegExp` through the constructor.
        self.members
            .insert(crate::mangle::construct_signature(&crate::mangle::prelude(
                "RegExpConstructor",
            )));
        // The internal throw sites (bounds, casts, parameter TDZ, assertions)
        // call the reconstructed class constructors, so these classes must
        // reconstruct in every module.
        self.note_type(crate::mangle::prelude("Error"));
        self.note_type(crate::mangle::prelude("MissingValueError"));
        self.note_type(crate::mangle::prelude("RangeError"));
        self.note_type(crate::mangle::prelude("ReferenceError"));
        self.note_type(crate::mangle::prelude("TypeError"));
    }
}

fn select_dependency_values<'a>(
    dependencies: &'a [&'a PackageDeclaration],
) -> BTreeMap<&'a MangledName, &'a crate::ValueSymbol> {
    let mut selected: BTreeMap<&'a MangledName, (bool, &'a crate::ValueSymbol)> = BTreeMap::new();
    for defs in dependencies {
        collect_values(defs, &defs.values, &mut selected);
        collect_namespace_values(defs, &defs.namespaces, &mut selected);
    }
    selected
        .into_iter()
        .map(|(mangled, (_, symbol))| (mangled, symbol))
        .collect()
}

fn collect_values<'a>(
    defs: &PackageDeclaration,
    values: &'a BTreeMap<String, crate::ValueSymbol>,
    out: &mut BTreeMap<&'a MangledName, (bool, &'a crate::ValueSymbol)>,
) {
    for value in values.values() {
        let is_owner = super::is_owning_declaration(defs, &value.mangled_name);
        super::insert_higher_priority(out, &value.mangled_name, is_owner, value);
    }
}

fn collect_namespace_values<'a>(
    defs: &PackageDeclaration,
    namespaces: &'a BTreeMap<String, crate::NamespaceSymbol>,
    out: &mut BTreeMap<&'a MangledName, (bool, &'a crate::ValueSymbol)>,
) {
    for namespace in namespaces.values() {
        collect_values(defs, &namespace.values, out);
        collect_namespace_values(defs, &namespace.namespaces, out);
    }
}

fn record_used_value<'a>(
    usage: &DependencyUsage,
    package: &'a PackageDeclaration,
    export_name: Cow<'a, str>,
    symbol: &'a ValueSymbol,
    selected: &mut BTreeMap<&'a MangledName, (bool, DependencyValue<'a>)>,
) {
    if !usage.is_value_used(&symbol.mangled_name) {
        return;
    }
    let is_owner = super::is_owning_declaration(package, &symbol.mangled_name);
    super::insert_higher_priority(
        selected,
        &symbol.mangled_name,
        is_owner,
        DependencyValue {
            package,
            export_name,
            symbol,
        },
    );
}

fn collect_used_namespace_values<'a>(
    usage: &DependencyUsage,
    package: &'a PackageDeclaration,
    parent_path: &str,
    namespaces: &'a BTreeMap<String, NamespaceSymbol>,
    selected: &mut BTreeMap<&'a MangledName, (bool, DependencyValue<'a>)>,
) {
    for (ns_name, namespace) in namespaces {
        let path = if parent_path.is_empty() {
            ns_name.clone()
        } else {
            format!("{parent_path}#{ns_name}")
        };
        for (local_name, symbol) in &namespace.values {
            record_used_value(
                usage,
                package,
                Cow::Owned(format!("{path}#{local_name}")),
                symbol,
                selected,
            );
        }
        collect_used_namespace_values(usage, package, &path, &namespace.namespaces, selected);
    }
}

fn record_used_type<'a>(
    usage: &DependencyUsage,
    package: &'a PackageDeclaration,
    name: &'a str,
    symbol: &'a TypeSymbol,
    public: bool,
    selected: &mut BTreeMap<&'a MangledName, (super::TypeSymbolPriority, DependencyType<'a>)>,
) {
    if !usage.is_type_reachable(symbol) {
        return;
    }
    let priority = super::TypeSymbolPriority::of(package, symbol, public);
    super::insert_higher_priority(
        selected,
        &symbol.mangled_name,
        priority,
        DependencyType {
            package,
            name,
            symbol,
            full: usage.is_type_fully_used(symbol),
        },
    );
}

fn collect_used_types<'a>(
    usage: &DependencyUsage,
    package: &'a PackageDeclaration,
    types: &'a BTreeMap<String, TypeSymbol>,
    selected: &mut BTreeMap<&'a MangledName, (super::TypeSymbolPriority, DependencyType<'a>)>,
) {
    for (name, symbol) in types {
        record_used_type(usage, package, name.as_str(), symbol, true, selected);
    }
}

fn collect_used_namespace_types<'a>(
    usage: &DependencyUsage,
    package: &'a PackageDeclaration,
    namespaces: &'a BTreeMap<String, NamespaceSymbol>,
    selected: &mut BTreeMap<&'a MangledName, (super::TypeSymbolPriority, DependencyType<'a>)>,
) {
    for namespace in namespaces.values() {
        collect_used_types(usage, package, &namespace.types, selected);
        collect_used_namespace_types(usage, package, &namespace.namespaces, selected);
    }
}
