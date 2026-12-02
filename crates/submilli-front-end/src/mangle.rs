//! Fully-qualified symbol naming: `<package>#<symbol>` for public/top-level
//! package symbols. Internal module symbols use a separate `mod:` namespace so
//! they cannot collide with package-public names. Treat [`MangledName`] as
//! opaque; use the constructors rather than depending on the textual format.

use std::fmt;

use serde::{Deserialize, Serialize};

pub const PRELUDE_PACKAGE: &str = "submilli:prelude";
pub const USER_PACKAGE: &str = "main";
pub const SEP: char = '#';
/// The internal host module every `@tools` call dispatches through.
pub const TOOLS_MODULE_NAME: &str = "submilli:tools";
/// The source-level name of the virtual `@tools` package.
pub const TOOLS_PACKAGE: &str = "@tools";
/// The single internal host module every MCP call dispatches through.
pub const MCP_MODULE_NAME: &str = "submilli:mcp";
const MODULE_PREFIX: &str = "mod:";

/// Opaque newtype; construct via the module builders to keep the format centralised.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct MangledName(String);

impl MangledName {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for MangledName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for MangledName {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// Canonical public package symbol.
pub fn package_symbol(package: &str, symbol: &str) -> MangledName {
    MangledName(format!("{package}{SEP}{symbol}"))
}

/// The export that checks a stored finalizer argument against the package's
/// `finalizer` parameter. The `:` keeps it out of reach of every import.
pub fn finalizer_argument(package: &str) -> MangledName {
    MangledName(format!("{package}{SEP}finalizer:argument"))
}

/// Hidden export on a `@functions/<name>` module that checks argument `index`
/// against `run`'s parameter type before `run` is entered.
pub fn function_argument(package: &str, index: usize) -> MangledName {
    MangledName(format!("{package}{SEP}function:argument:{index}"))
}

/// Hidden export on a `@functions/<name>` module that invokes `run` with
/// already-checked boxed arguments and encodes its return value as JSON text.
pub fn function_invoke(package: &str) -> MangledName {
    MangledName(format!("{package}{SEP}function:invoke"))
}

/// Internal module symbol for a declaration in a multi-file package. `module` is
/// the canonicalized package-relative path (`util`, `internal/math`) — no
/// leading `./`, no `.subm` suffix. Root-exported (public) symbols use
/// [`package_symbol`] instead.
pub fn package_module_symbol(package: &str, module: &str, symbol: &str) -> MangledName {
    MangledName(format!(
        "{MODULE_PREFIX}{package}{SEP}{module}{SEP}{symbol}"
    ))
}

pub fn prelude(symbol: &str) -> MangledName {
    package_symbol(PRELUDE_PACKAGE, symbol)
}

/// Whether a symbol is declared by the prelude (`submilli:prelude#…`).
pub fn is_prelude_symbol(name: &MangledName) -> bool {
    is_prelude_name(&name.0)
}

/// [`is_prelude_symbol`] for a mangled name held as text.
pub fn is_prelude_name(name: &str) -> bool {
    name.strip_prefix(PRELUDE_PACKAGE)
        .is_some_and(|rest| rest.starts_with(SEP))
}

/// Whether a symbol is declared by Submilli itself (the prelude or a
/// `submilli:` standard-library module) rather than by a program or package.
pub fn is_builtin(name: &MangledName) -> bool {
    let unprefixed = name
        .as_str()
        .strip_prefix(MODULE_PREFIX)
        .unwrap_or(name.as_str());
    unprefixed.starts_with("submilli:")
}

pub fn extend(parent: &MangledName, suffix: &str) -> MangledName {
    MangledName(format!("{}{}{}", parent.as_str(), SEP, suffix))
}

/// The member name of a host-implemented property's setter, `@set:<property>`.
/// Codegen lowers `receiver.property = value` on a prelude interface to a call
/// of `<iface>#@set:<property>` when the prelude declares one.
pub fn property_setter(property: &str) -> String {
    format!("@set:{property}")
}

/// Dispatch key for a static class member: `Class#static#name`. The extra
/// `static` segment keeps statics disjoint from instance-method export keys
/// (`Class#name`) — a static and an instance method may share a name.
pub fn static_member(class: &MangledName, member: &str) -> MangledName {
    extend(&extend(class, "static"), member)
}

/// Export key of the global that caches a function's closure, shared by every
/// module that reads the function as a value. The angle brackets keep it apart
/// from any source identifier.
pub fn closure_cache(function: &MangledName) -> MangledName {
    extend(function, "<closure>")
}

/// Symbol of the host function behind an interface's call signature,
/// `<iface>#<call>`. Only prelude and host packages declare these, and no
/// member of theirs is named `<call>`, so the key stays apart from the
/// `<iface>#<method>` keys of their methods.
pub fn call_signature(interface: &(impl AsRef<str> + ?Sized)) -> MangledName {
    MangledName(format!("{}{SEP}<call>", interface.as_ref()))
}

/// Symbol of the host function behind an interface's construct signature,
/// `<iface>#<new>`, on the same terms as [`call_signature`].
pub fn construct_signature(interface: &(impl AsRef<str> + ?Sized)) -> MangledName {
    MangledName(format!("{}{SEP}<new>", interface.as_ref()))
}

pub fn host(host_module: &str, symbol: &str) -> MangledName {
    package_symbol(host_module, symbol)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn package_symbol_shape() {
        assert_eq!(package_symbol("main", "foo").as_str(), "main#foo");
        assert_eq!(
            package_symbol("submilli:uuid", "v4").as_str(),
            "submilli:uuid#v4"
        );
    }

    #[test]
    fn package_module_symbol_shape() {
        assert_eq!(
            package_module_symbol("main", "util", "foo").as_str(),
            "mod:main#util#foo"
        );
        assert_eq!(
            package_module_symbol("@pied-piper/stripe", "internal/math", "helper").as_str(),
            "mod:@pied-piper/stripe#internal/math#helper",
        );
    }

    #[test]
    fn package_and_module_symbols_cannot_collide() {
        assert_ne!(
            package_symbol("main#util", "foo"),
            package_module_symbol("main", "util", "foo"),
        );
    }

    #[test]
    fn prelude_shape() {
        assert_eq!(
            prelude("string_concat").as_str(),
            "submilli:prelude#string_concat"
        );
    }

    #[test]
    fn extend_composes_three_segments() {
        let iface = prelude("String");
        assert_eq!(
            extend(&iface, "concat").as_str(),
            "submilli:prelude#String#concat",
        );
    }

    #[test]
    fn host_shape() {
        assert_eq!(
            host("submilli:console", "log").as_str(),
            "submilli:console#log"
        );
    }

    #[test]
    fn newtype_keyed_lookup() {
        let mut map: BTreeMap<MangledName, u32> = BTreeMap::new();
        map.insert(package_symbol("main", "foo"), 42);
        assert_eq!(map.get(&package_symbol("main", "foo")), Some(&42));
        assert_eq!(map.get(&package_symbol("main", "absent")), None);
    }
}
