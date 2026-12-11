//! Fully-qualified symbol naming: `<package>#<symbol>` for public/top-level
//! package symbols. Internal module symbols use a separate `mod:` namespace so
//! they cannot collide with package-public names. Each segment joined by
//! [`SEP`] (`#`) is percent-encoded (`%` → `%25`, `#` → `%23`) so `SEP` only
//! ever appears at structural boundaries; a module path, export name, or
//! member name containing `#` cannot forge another declaration's mangled name.
//! Treat [`MangledName`] as opaque; use the constructors rather than depending
//! on the textual format.

use std::borrow::Cow;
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
    MangledName(format!(
        "{}{SEP}{}",
        escape_segment(package),
        escape_segment(symbol),
    ))
}

/// The export that checks a stored finalizer argument against the package's
/// `finalizer` parameter. The `:` keeps it out of reach of every import.
pub fn finalizer_argument(package: &str) -> MangledName {
    MangledName(format!(
        "{}{SEP}finalizer:argument",
        escape_segment(package)
    ))
}

/// Hidden export on a `@functions/<name>` module that checks argument `index`
/// against `run`'s parameter type before `run` is entered.
pub fn function_argument(package: &str, index: usize) -> MangledName {
    MangledName(format!(
        "{}{SEP}function:argument:{index}",
        escape_segment(package),
    ))
}

/// Hidden export on a `@functions/<name>` module that invokes `run` with
/// already-checked boxed arguments and encodes its return value as JSON text.
pub fn function_invoke(package: &str) -> MangledName {
    MangledName(format!("{}{SEP}function:invoke", escape_segment(package)))
}

/// Internal module symbol for a declaration in a multi-file package. `module` is
/// the canonicalized package-relative path (`util`, `internal/math`) — no
/// leading `./`, no `.subm` suffix. Root-exported (public) symbols use
/// [`package_symbol`] instead.
pub fn package_module_symbol(package: &str, module: &str, symbol: &str) -> MangledName {
    MangledName(format!(
        "{MODULE_PREFIX}{}{SEP}{}{SEP}{}",
        escape_segment(package),
        escape_segment(module),
        escape_segment(symbol),
    ))
}

pub fn prelude(symbol: &str) -> MangledName {
    package_symbol(PRELUDE_PACKAGE, symbol)
}

/// Whether a symbol is declared by the prelude (`submilli:prelude#…`).
pub fn is_prelude_symbol(name: &MangledName) -> bool {
    name.0
        .strip_prefix(PRELUDE_PACKAGE)
        .is_some_and(|rest| rest.starts_with(SEP))
}

/// Whether a symbol is declared by Submilli itself (the prelude or a
/// `submilli:` standard-library module) rather than by a program or package.
pub fn is_builtin(name: &MangledName) -> bool {
    is_builtin_name(name.as_str())
}

/// [`is_builtin`] for a mangled name held as text.
pub fn is_builtin_name(name: &str) -> bool {
    name.strip_prefix(MODULE_PREFIX)
        .unwrap_or(name)
        .starts_with("submilli:")
}

pub fn extend(parent: &MangledName, suffix: &str) -> MangledName {
    extend_name(parent.as_str(), suffix)
}

/// [`extend`] for an already-mangled parent held as text.
pub fn extend_name(parent: &str, suffix: &str) -> MangledName {
    MangledName(format!("{parent}{SEP}{}", escape_segment(suffix)))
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

/// The package that declares `name` (`@t/base` for `@t/base#C` and
/// `mod:@t/base#internal#C` alike), unescaped back to its source package name.
/// Returns `None` if `name` has no non-empty package segment before `#`.
pub fn package_of(name: &MangledName) -> Option<Cow<'_, str>> {
    let raw = name.as_str();
    let without_prefix = raw.strip_prefix(MODULE_PREFIX).unwrap_or(raw);
    let (package, _) = without_prefix.split_once(SEP)?;
    if package.is_empty() {
        return None;
    }
    Some(unescape_segment(package))
}

/// The final segment of `name`, unescaped back to its source text.
pub fn last_segment(name: &MangledName) -> Cow<'_, str> {
    let raw = name
        .as_str()
        .rsplit_once(SEP)
        .map_or(name.as_str(), |(_, last)| last);
    unescape_segment(raw)
}

/// Reverse the per-segment percent-encoding (`%23` → `#`, `%25` → `%`) for one
/// segment of a [`MangledName`].
pub fn unescape_segment(segment: &str) -> Cow<'_, str> {
    if !segment.contains(ESC) {
        return Cow::Borrowed(segment);
    }
    let mut out = String::with_capacity(segment.len());
    let mut chars = segment.chars();
    while let Some(ch) = chars.next() {
        if ch == ESC {
            let rest = chars.as_str();
            if let Some(after) = rest.strip_prefix("23") {
                out.push(SEP);
                chars = after.chars();
                continue;
            }
            if let Some(after) = rest.strip_prefix("25") {
                out.push(ESC);
                chars = after.chars();
                continue;
            }
        }
        out.push(ch);
    }
    Cow::Owned(out)
}

const ESC: char = '%';
const ESC_PCT: &str = "%25";
const ESC_SEP: &str = "%23";

/// Percent-encode `#` (`%23`) and `%` (`%25`) in one mangled-name segment so
/// [`SEP`] only ever appears at segment boundaries.
fn escape_segment(segment: &str) -> Cow<'_, str> {
    if !segment.contains([ESC, SEP]) {
        return Cow::Borrowed(segment);
    }
    let mut out = String::with_capacity(segment.len());
    for ch in segment.chars() {
        match ch {
            ESC => out.push_str(ESC_PCT),
            SEP => out.push_str(ESC_SEP),
            other => out.push(other),
        }
    }
    Cow::Owned(out)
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

    #[test]
    fn module_path_with_hash_does_not_collide_with_static_member() {
        let class_c = package_module_symbol("@t/lib", "a", "C");
        let static_s = static_member(&class_c, "s");
        let module_s = package_module_symbol("@t/lib", "a#C#static", "s");
        assert_ne!(static_s, module_s);
        assert_eq!(static_s.as_str(), "mod:@t/lib#a#C#static#s");
        assert_eq!(module_s.as_str(), "mod:@t/lib#a%23C%23static#s");
    }

    #[test]
    fn export_name_with_hash_does_not_collide_with_static_or_closure_cache() {
        let class_c = package_symbol("@t/lib", "C");
        assert_ne!(
            package_symbol("@t/lib", "C#static#s"),
            static_member(&class_c, "s"),
        );
        assert_ne!(package_symbol("@t/lib", "C#m"), extend(&class_c, "m"),);
        let fn_a = package_symbol("@t/lib", "a");
        assert_ne!(
            package_symbol("@t/lib", "a#<closure>"),
            closure_cache(&fn_a),
        );
    }

    #[test]
    fn member_name_with_hash_does_not_collide_with_static_or_accessor() {
        let class_c = package_symbol("@t/lib", "C");
        assert_ne!(extend(&class_c, "static#s"), static_member(&class_c, "s"),);
        assert_ne!(
            static_member(&class_c, "token#<get>"),
            extend(&static_member(&class_c, "token"), "<get>"),
        );
    }

    #[test]
    fn percent_encoding_is_injective_and_round_trips() {
        let cases = [
            "",
            "plain",
            "#",
            "%",
            "%23",
            "%25",
            "a#b",
            "a%23b",
            "a%25b",
            "a%2523b",
            "a#C#static",
            "a%23C%23static",
            "😀#%é%2",
        ];
        let mut encoded = std::collections::BTreeSet::new();
        for &case in &cases {
            let escaped = escape_segment(case);
            assert!(!escaped.contains(SEP), "escaped `{case}` kept `{SEP}`");
            assert!(
                encoded.insert(escaped.clone().into_owned()),
                "duplicate encoding for `{case}`: `{escaped}`"
            );
            assert_eq!(unescape_segment(&escaped), case);
            let mangled = package_symbol("@t/lib", case);
            assert_eq!(last_segment(&mangled), case);
        }
        assert_eq!(unescape_segment("%"), "%");
        assert_eq!(unescape_segment("%2"), "%2");
        assert_eq!(unescape_segment("%2x"), "%2x");
        assert_eq!(unescape_segment("%%23"), "%#");
        assert_eq!(unescape_segment("%%25"), "%%");
    }

    #[test]
    fn package_of_extracts_declaring_package() {
        assert_eq!(
            package_of(&package_symbol("@t/base", "C")).as_deref(),
            Some("@t/base")
        );
        assert_eq!(
            package_of(&package_module_symbol("@t/base", "internal/sub", "C")).as_deref(),
            Some("@t/base")
        );
        assert_eq!(
            package_of(&static_member(&package_symbol("@t/base", "C"), "n")).as_deref(),
            Some("@t/base")
        );
        assert_eq!(
            package_of(&static_member(
                &package_module_symbol("@t/base", "internal", "C"),
                "n"
            ))
            .as_deref(),
            Some("@t/base")
        );
        assert_eq!(
            package_of(&closure_cache(&package_symbol("@t/base", "double"))).as_deref(),
            Some("@t/base")
        );
        assert_eq!(
            package_of(&prelude("Error")).as_deref(),
            Some(PRELUDE_PACKAGE)
        );
        assert_eq!(
            package_of(&extend(&prelude("String"), "concat")).as_deref(),
            Some(PRELUDE_PACKAGE)
        );
        assert_eq!(
            package_of(&package_symbol("pkg#with%chars", "sym")).as_deref(),
            Some("pkg#with%chars")
        );
        assert_eq!(
            package_of(&package_module_symbol("pkg#with%chars", "a#b", "sym")).as_deref(),
            Some("pkg#with%chars")
        );
        assert_eq!(package_of(&MangledName("bare".to_string())), None);
        assert_eq!(package_of(&MangledName("#sym".to_string())), None);
        assert_eq!(package_of(&MangledName("mod:#sym".to_string())), None);
    }
}
