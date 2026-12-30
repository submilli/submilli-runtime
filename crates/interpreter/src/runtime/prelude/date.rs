//! The prelude's `Date` value, which holds only `Date.UTC`: calendar
//! arithmetic that reads neither a clock nor a time zone. `Temporal` covers
//! everything else JavaScript's `Date` does.

use std::collections::BTreeMap;

use wasmtime::{FuncType, Linker, Val, ValType};

use crate::runtime::StoreData;
use crate::runtime::host::{abi_arg, abi_result, register_host_fn};
use crate::runtime::prelude::declaration::doc;
use crate::runtime::prelude::{MODULE_NAME, declare_method};
use crate::{
    DefaultValue, Dispatch, FileId, MangledName, MethodSig, PackageDeclaration, Param, Span, Type,
    TypeKind, TypeSymbol, ValueKind, ValueSymbol,
};

const MS_PER_SECOND: f64 = 1_000.0;
const MS_PER_MINUTE: f64 = 60.0 * MS_PER_SECOND;
const MS_PER_HOUR: f64 = 60.0 * MS_PER_MINUTE;
const MS_PER_DAY: f64 = 24.0 * MS_PER_HOUR;

/// The furthest instant from the epoch a time value holds, in milliseconds.
const MAX_TIME: f64 = 8.64e15;

/// The years and months `make_day` accepts, which are V8's limits. They reach
/// past `MAX_TIME`, because a large day of the month can bring the result back
/// into range.
const MAX_YEAR: f64 = 1_000_000.0;
const MAX_MONTH: f64 = 10_000_000.0;

/// The optional parameters of `Date.UTC` after `year`, each with the value an
/// omitted argument has.
const OPTIONAL_FIELDS: [(&str, f64); 6] = [
    ("monthIndex", 0.0),
    ("date", 1.0),
    ("hours", 0.0),
    ("minutes", 0.0),
    ("seconds", 0.0),
    ("ms", 0.0),
];

const FIELD_COUNT: usize = OPTIONAL_FIELDS.len() + 1;

pub(super) fn declare_types(defs: &mut PackageDeclaration) {
    defs.types.insert(
        "DateConstructor".to_string(),
        TypeSymbol {
            name: "DateConstructor".to_string(),
            mangled_name: crate::mangle::prelude("DateConstructor"),
            declaration_span: Span::at(FileId::PRELUDE),
            kind: TypeKind::Interface {
                extends: Vec::new(),
                index: None,
                more_indexes: Vec::new(),
                generics: Default::default(),
                methods: BTreeMap::from([(
                    "UTC".to_string(),
                    MethodSig {
                        overloads: Vec::new(),
                        optional: false,
                        generics: Default::default(),
                        params: utc_params(),
                        ret: Type::Number,
                        predicate: None,
                        doc: doc(
                            "/**\n * Returns the milliseconds from the Unix epoch to a UTC date and time, or `NaN` when a field is `NaN` or the result is out of range.\n * A field outside its usual range carries over: month 12 is January of the next year.\n * @param year The full year. 0 to 99 mean 1900 to 1999.\n * @param monthIndex The month, from 0 for January. Defaults to 0.\n * @param date The day of the month, from 1. Defaults to 1.\n * @param hours Defaults to 0.\n * @param minutes Defaults to 0.\n * @param seconds Defaults to 0.\n * @param ms The milliseconds. Defaults to 0.\n */",
                        ),
                        private_name: false,
                        abstract_member: false,
                        inherited_from: None,
                        reads_this: false,
                    },
                )]),
                properties: BTreeMap::new(),
                call: None,
                construct: None,
                dispatch: Dispatch::Static,
                doc: doc(
                    "/** The `Date` value. It has only `Date.UTC`; use `Temporal` for everything else. */",
                ),
            },
            type_only: false,
        },
    );
    defs.values.insert(
        "Date".to_string(),
        ValueSymbol {
            name: "Date".to_string(),
            mangled_name: crate::mangle::prelude("Date"),
            declaration_span: Span::at(FileId::PRELUDE),
            kind: ValueKind::Const {
                ty: Type::prelude_interface("DateConstructor".to_string(), Vec::new()),
                doc: doc("/** Only `Date.UTC(...)`. Use `Temporal` for everything else. */"),
            },
            type_only: false,
        },
    );
}

pub(super) fn declare(defs: &mut PackageDeclaration) {
    declare_method(defs, "UTC", utc_key(), utc_params(), Type::Number);
}

pub(super) fn install(linker: &mut Linker<StoreData>) -> wasmtime::Result<()> {
    let fields = std::iter::repeat_n(ValType::F64, FIELD_COUNT);
    let ty = FuncType::new(linker.engine(), fields, [ValType::F64]);
    register_host_fn(
        linker,
        MODULE_NAME,
        utc_key(),
        ty,
        |_caller, params, results| {
            let mut fields = [0.0; FIELD_COUNT];
            for (index, field) in fields.iter_mut().enumerate() {
                let Val::F64(bits) = abi_arg(params, index)? else {
                    return Err(crate::runtime::host::invariant_trap(
                        "Date.UTC expects f64 arguments",
                    ));
                };
                *field = f64::from_bits(*bits);
            }
            *abi_result(results, 0)? = Val::F64(utc(fields).to_bits());
            Ok(())
        },
    )
}

fn utc_key() -> MangledName {
    crate::mangle::extend(&crate::mangle::prelude("DateConstructor"), "UTC")
}

/// An omitted field has its default, while an explicit `undefined` converts to
/// `NaN`, as in JavaScript.
fn utc_params() -> Vec<Param> {
    let optional = OPTIONAL_FIELDS.map(|(name, omitted)| {
        Param::with_default(
            name,
            Type::Number,
            DefaultValue::OmittedNumber {
                omitted,
                undefined: f64::NAN,
            },
        )
    });
    std::iter::once(Param::new("year", Type::Number))
        .chain(optional)
        .collect()
}

/// ECMA-262 `Date.UTC`.
fn utc([year, month, date, hours, minutes, seconds, ms]: [f64; FIELD_COUNT]) -> f64 {
    let day = make_day(full_year(year), month, date);
    let time = make_time(hours, minutes, seconds, ms);
    time_clip(day * MS_PER_DAY + time)
}

/// ECMA-262 MakeFullYear.
fn full_year(year: f64) -> f64 {
    let year = year.trunc();
    if (0.0..=99.0).contains(&year) {
        1900.0 + year
    } else {
        year
    }
}

/// ECMA-262 MakeDay: the days from the epoch to a day of a month, or `NaN`.
fn make_day(year: f64, month: f64, date: f64) -> f64 {
    let month = month.trunc();
    if !(year.abs() <= MAX_YEAR && month.abs() <= MAX_MONTH && date.is_finite()) {
        return f64::NAN;
    }
    // The year and the month are integers far below 2^53, so only adding a
    // large `date` can round.
    let year = year + (month / 12.0).floor();
    let month = month.rem_euclid(12.0);
    days_to_month(year, month) + date.trunc() - 1.0
}

/// The days from the epoch to the first of a month of the proleptic Gregorian
/// calendar. The year is counted from March, so that a leap day ends it.
fn days_to_month(year: f64, month: f64) -> f64 {
    /// The days from 1 March of year 0 to the epoch.
    const EPOCH: f64 = 719_468.0;
    let (year, months_since_march) = if month < 2.0 {
        (year - 1.0, month + 10.0)
    } else {
        (year, month - 2.0)
    };
    let leap_days = (year / 4.0).floor() - (year / 100.0).floor() + (year / 400.0).floor();
    // From March on, month lengths repeat 31, 30, 31, 30, 31: 153 days in five.
    let days_since_march = ((153.0 * months_since_march + 2.0) / 5.0).floor();
    365.0 * year + leap_days + days_since_march - EPOCH
}

/// ECMA-262 MakeTime, whose order of operations decides how large fields round.
/// An infinite field gives an infinity or `NaN`, which `time_clip` makes `NaN`.
fn make_time(hours: f64, minutes: f64, seconds: f64, ms: f64) -> f64 {
    hours.trunc() * MS_PER_HOUR
        + minutes.trunc() * MS_PER_MINUTE
        + seconds.trunc() * MS_PER_SECOND
        + ms.trunc()
}

/// ECMA-262 TimeClip. Adding zero turns `-0` into `0`.
fn time_clip(time: f64) -> f64 {
    if time.abs() <= MAX_TIME {
        time + 0.0
    } else {
        f64::NAN
    }
}

#[cfg(test)]
mod tests {
    use super::utc;

    fn midnight(year: f64, month: f64, date: f64) -> f64 {
        utc([year, month, date, 0.0, 0.0, 0.0, 0.0])
    }

    /// Covers two 400-year cycles before year 0 and two after it. The years 0
    /// to 99 are left out, because they mean 1900 to 1999.
    #[test]
    fn every_day_follows_the_one_before_it() {
        let is_leap = |year: i32| year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        for years in [-801..0, 100..1000] {
            let mut expected = midnight(f64::from(years.start), 0.0, 1.0);
            for year in years {
                let february = if is_leap(year) { 29 } else { 28 };
                let lengths = [31, february, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
                for (month, length) in (0u8..).zip(lengths) {
                    for date in 1..=length {
                        let actual = midnight(f64::from(year), f64::from(month), f64::from(date));
                        assert_eq!(actual, expected, "{year}-{month}-{date}");
                        expected += 86_400_000.0;
                    }
                }
            }
        }
    }

    /// The specification rounds after each operation. Node's ARM build fuses
    /// the last multiplication and addition, and gives 34448384.
    #[test]
    fn a_large_day_rounds_before_the_time_is_added() {
        let day = 213_503_982_336.0;
        let ms = -18_446_744_073_709_552_000.0;
        assert_eq!(utc([1970.0, 0.0, day, 0.0, 0.0, 0.0, ms]), 34_447_360.0);
    }
}
