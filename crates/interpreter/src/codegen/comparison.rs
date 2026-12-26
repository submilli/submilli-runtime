//! How `<`, `>`, `<=` and `>=` compare their operands.
//!
//! The emitter and the import collector both classify by this. The emitter
//! resolves an alias reference first and the collector can't, so the collector
//! reads it as [`Comparison::Values`] and may import a `__value_*` function that
//! goes unused, but never misses one.

use crate::{BinOp, Type};

pub(crate) enum Comparison {
    Numbers,
    Strings,
    BigInts,
    /// Any other pair: a host function converts both at run time, as JavaScript
    /// does.
    Values,
}

impl Comparison {
    pub(crate) fn of(lhs: &Type, rhs: &Type) -> Self {
        let both = |test: fn(&Type) -> bool| test(lhs) && test(rhs);
        if both(is_number) {
            Self::Numbers
        } else if both(Type::is_string_shaped) {
            Self::Strings
        } else if both(Type::is_bigint) {
            Self::BigInts
        } else {
            Self::Values
        }
    }
}

pub(crate) fn is_number(ty: &Type) -> bool {
    matches!(
        ty.primitive_behavior(),
        Type::Number | Type::NumberLiteral(_)
    )
}

/// The `__value_{name}` host function that runs `op` on converted operands, or
/// `None` when `op` isn't one of the four comparisons.
pub(crate) fn relational_name(op: BinOp) -> Option<&'static str> {
    match op {
        BinOp::Lt => Some("lt"),
        BinOp::Gt => Some("gt"),
        BinOp::Le => Some("le"),
        BinOp::Ge => Some("ge"),
        _ => None,
    }
}
