//! How `+`, `-`, `*`, `/`, `%` and `**` compute their result.
//!
//! The emitter and the import collector both classify by this. The collector
//! can't resolve an alias reference, so it reads one as [`Arithmetic::Values`]
//! and may import a `__value_*` function that goes unused. For the same reason
//! it chooses the imports of the inline kinds by the result type alone.

use super::comparison::{Comparison, is_number};
use crate::{BinOp, Type};

pub(crate) enum Arithmetic {
    Numbers,
    Strings,
    BigInts,
    /// Operands whose types don't say which of those they are, such as
    /// `T extends number`: a host function decides by the values, as JavaScript
    /// does, and its result is checked against the operation's type.
    Values,
}

impl Arithmetic {
    /// `None` when `result` is not a type arithmetic gives.
    pub(crate) fn of(result: &Type, lhs: &Type, rhs: &Type) -> Option<Self> {
        if !is_number(result) && !result.is_string_shaped() && !result.is_bigint() {
            return None;
        }
        Some(match Comparison::of(lhs, rhs) {
            // An enum's value is boxed, unlike the `f64` the instruction gives.
            Comparison::Numbers if matches!(result.widen_literal(), Type::Number) => Self::Numbers,
            Comparison::Strings if result.is_string_shaped() => Self::Strings,
            Comparison::BigInts if result.is_bigint() => Self::BigInts,
            _ => Self::Values,
        })
    }
}

/// The `__value_{name}` host function that runs `op` on converted operands, or
/// `None` when `op` isn't arithmetic.
pub(crate) fn arithmetic_name(op: BinOp) -> Option<&'static str> {
    match op {
        BinOp::Add => Some("add"),
        BinOp::Sub => Some("sub"),
        BinOp::Mul => Some("mul"),
        BinOp::Div => Some("div"),
        BinOp::Rem => Some("rem"),
        BinOp::Pow => Some("pow"),
        _ => None,
    }
}
