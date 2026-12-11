//! Source declarations remain unchanged; codegen consumers use these physical
//! signatures to agree with independently compiled producers.

use crate::{MangledName, PackageDeclaration, RuntimeFunction, Type, TypedAst};
use std::collections::BTreeMap;

pub(crate) fn signatures(ast: &TypedAst) -> BTreeMap<MangledName, RuntimeFunction> {
    let mut signatures = BTreeMap::new();
    for function in &ast.functions {
        signatures.insert(
            function.mangled_name.clone(),
            RuntimeFunction {
                params: function
                    .params
                    .iter()
                    .map(|param| param.ty.clone())
                    .collect(),
                ret: function.return_type.clone(),
                has_rest: function.params.last().is_some_and(|param| param.rest),
                generic_count: function.generics.names.len(),
            },
        );
    }
    for declaration in &ast.types {
        let crate::TypedTypeDecl::Class(class) = declaration else {
            continue;
        };
        for method in &class.methods {
            signatures.insert(
                crate::codegen::classes::method_export_name(&class.mangled_name, &method.name.name),
                RuntimeFunction {
                    params: method.params.iter().map(|param| param.ty.clone()).collect(),
                    ret: method.return_type.clone(),
                    has_rest: method.params.last().is_some_and(|param| param.rest),
                    generic_count: method.generics.names.len(),
                },
            );
        }
        for accessor in &class.accessors {
            let (name, params, ret) = match accessor {
                crate::TypedClassAccessor::Getter { name, ret_ty, .. } => {
                    (format!("get {}", name.name), vec![], ret_ty.clone())
                }
                crate::TypedClassAccessor::Setter { name, param, .. } => (
                    format!("set {}", name.name),
                    vec![param.ty.clone()],
                    Type::Void,
                ),
            };
            signatures.insert(
                crate::mangle::extend(&class.mangled_name, &name),
                RuntimeFunction {
                    params,
                    ret,
                    has_rest: false,
                    generic_count: 0,
                },
            );
        }
        let ctor_params = class.effective_ctor_params();
        signatures.insert(
            crate::mangle::extend(&class.mangled_name, "constructor"),
            RuntimeFunction {
                params: ctor_params.iter().map(|param| param.ty.clone()).collect(),
                ret: Type::class_ref(
                    crate::Package(ast.package_name.clone()),
                    class.name.name.clone(),
                    class.mangled_name.clone(),
                    vec![],
                ),
                has_rest: ctor_params.last().is_some_and(|param| param.rest),
                generic_count: 0,
            },
        );
    }
    for export in &ast.exports {
        if let Some(signature) = signatures.get(&export.target).cloned() {
            signatures.insert(export.public_name.clone(), signature);
        }
    }
    signatures
}

pub(crate) fn global_types(ast: &TypedAst) -> BTreeMap<MangledName, Type> {
    let mut globals: BTreeMap<_, _> = ast
        .globals
        .iter()
        .map(|global| (global.mangled_name.clone(), global.ty.clone()))
        .collect();
    for item in crate::codegen::local_inherited_mutable_statics(ast) {
        if item.public {
            globals.insert(
                crate::codegen::inherited_static_own_flag(&item.sub_global),
                Type::Boolean,
            );
        }
    }
    for export in &ast.exports {
        if let Some(ty) = globals.get(&export.target).cloned() {
            globals.insert(export.public_name.clone(), ty);
        }
    }
    globals
}

pub(crate) fn lower_declaration(
    source: &PackageDeclaration,
) -> Result<PackageDeclaration, crate::compiler_error::CompilerFailure> {
    let mut lowered = source.clone();
    lower_values(&mut lowered.values, &mut lowered.namespaces, source)?;
    for symbol in lowered
        .types
        .values_mut()
        .chain(lowered.runtime_types.values_mut())
    {
        let crate::TypeKind::Class {
            methods,
            constructor,
            accessors,
            statics,
            static_fields,
            static_accessors,
            ..
        } = &mut symbol.kind
        else {
            continue;
        };
        for (name, method) in methods {
            if let Some(signature) =
                source
                    .runtime_functions
                    .get(&crate::codegen::classes::method_export_name(
                        &symbol.mangled_name,
                        name,
                    ))
            {
                set_params(&mut method.params, &signature.params)?;
                method.ret = signature.ret.clone();
            }
        }
        for (name, method) in statics {
            if let Some(signature) = source
                .runtime_functions
                .get(&crate::mangle::static_member(&symbol.mangled_name, name))
            {
                set_params(&mut method.params, &signature.params)?;
                method.ret = signature.ret.clone();
            }
        }
        for (name, field) in static_fields {
            if let Some(runtime) = source
                .runtime_globals
                .get(&crate::mangle::static_member(&symbol.mangled_name, name))
            {
                field.ty = runtime.clone();
            }
        }
        if let Some(signature) = source
            .runtime_functions
            .get(&crate::mangle::extend(&symbol.mangled_name, "constructor"))
        {
            set_params(constructor, &signature.params)?;
        }
        for accessor in accessors {
            match accessor {
                crate::AccessorSig::Getter {
                    name,
                    ret_ty,
                    private_name: _,
                    abstract_member: _,
                } => {
                    if let Some(signature) = source.runtime_functions.get(&crate::mangle::extend(
                        &symbol.mangled_name,
                        &format!("get {name}"),
                    )) {
                        *ret_ty = signature.ret.clone();
                    }
                }
                crate::AccessorSig::Setter {
                    name,
                    param,
                    private_name: _,
                    abstract_member: _,
                } => {
                    if let Some(signature) = source.runtime_functions.get(&crate::mangle::extend(
                        &symbol.mangled_name,
                        &format!("set {name}"),
                    )) {
                        set_params(std::slice::from_mut(param), &signature.params)?;
                    }
                }
            }
        }
        for static_accessor in static_accessors {
            let Some(signature) = source.runtime_functions.get(&static_accessor.function) else {
                continue;
            };
            match &mut static_accessor.accessor {
                crate::AccessorSig::Getter { ret_ty, .. } => {
                    set_params(&mut [], &signature.params)?;
                    *ret_ty = signature.ret.clone();
                }
                crate::AccessorSig::Setter { param, .. } => {
                    set_params(std::slice::from_mut(param), &signature.params)?;
                }
            }
        }
    }
    Ok(lowered)
}

fn lower_values(
    values: &mut BTreeMap<String, crate::ValueSymbol>,
    namespaces: &mut BTreeMap<String, crate::NamespaceSymbol>,
    source: &PackageDeclaration,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    for value in values.values_mut() {
        match &mut value.kind {
            crate::ValueKind::Function {
                overloads,
                generics,
                params,
                ret,
                ..
            } => {
                if let Some(signature) = source.runtime_functions.get(&value.mangled_name) {
                    if overloads.is_empty() {
                        set_params(params, &signature.params)?;
                        if signature.generic_count > generics.names.len() {
                            *generics = crate::codegen::pad_function_generics(
                                std::mem::take(generics),
                                signature.generic_count,
                            )?;
                        }
                    } else {
                        let (abi_params, _) =
                            crate::codegen::function_value_abi(params, ret, overloads);
                        *params = lower_overloaded_params(abi_params, signature);
                        *generics = crate::codegen::pad_function_generics(
                            crate::codegen::merged_function_generics(generics, overloads),
                            signature.generic_count,
                        )?;
                        overloads.clear();
                    }
                    *ret = signature.ret.clone();
                }
            }
            crate::ValueKind::Let { ty, .. } | crate::ValueKind::Const { ty, .. } => {
                if let Some(runtime) = source.runtime_globals.get(&value.mangled_name) {
                    *ty = runtime.clone();
                }
            }
        }
    }
    for namespace in namespaces.values_mut() {
        lower_values(&mut namespace.values, &mut namespace.namespaces, source)?;
    }
    Ok(())
}

/// Reconciles an overloaded declaration's merged parameter list with the
/// compiled implementation's physical signature: preserves authored optionality
/// and defaults on shared slots, appends extra trailing optional implementation
/// parameters, and reflects the implementation's trailing rest parameter when
/// its physical arity is shorter or differs in rest packing.
fn lower_overloaded_params(
    mut abi_params: Vec<crate::Param>,
    signature: &RuntimeFunction,
) -> Vec<crate::Param> {
    let runtime_len = signature.params.len();
    abi_params.truncate(runtime_len);
    for (param, ty) in abi_params.iter_mut().zip(&signature.params) {
        param.ty = ty.clone();
        if param.rest {
            param.rest = false;
            param.optional = true;
            param.default = None;
        }
    }
    for (index, ty) in signature.params.iter().enumerate().skip(abi_params.len()) {
        abi_params.push(crate::Param {
            name: format!("$p{index}"),
            ty: ty.clone(),
            optional: true,
            default: None,
            rest: false,
        });
    }
    if signature.has_rest
        && let Some(last) = abi_params.last_mut()
    {
        last.rest = true;
        last.optional = false;
        last.default = None;
    }
    abi_params
}

fn set_params(
    params: &mut [crate::Param],
    types: &[Type],
) -> Result<(), crate::compiler_error::CompilerFailure> {
    if params.len() != types.len() {
        return Err(crate::codegen::internal_failure(
            "runtime declaration parameter count mismatch",
        ));
    }
    for (param, ty) in params.iter_mut().zip(types) {
        param.ty = ty.clone();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn runtime_parameter_count_mismatch_is_not_silently_truncated() {
        crate::codegen::invariant_tests::assert_internal(
            super::set_params(&mut [], &[crate::Type::Number]).unwrap_err(),
        );
        super::set_params(&mut [], &[]).unwrap();
    }
}
