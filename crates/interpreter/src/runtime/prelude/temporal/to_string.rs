//! `toString(options?)` of every Temporal class but `Duration`, whose text is
//! a span and not a point in time: the options, and the text they select.

use std::collections::BTreeMap;

use jiff::{RoundMode, Timestamp, TimestampRound, Unit, Zoned, civil, tz::TimeZone};
use wasmtime::{Caller, FuncType, HeapType, Linker, RefType, Rooted, StructRef, Val, ValType};

use super::class::{TemporalClass, register_fn};
use super::shared::{
    ROUNDING_MODES, as_if_positive, as_struct_val, find, object_field, prelude_key,
    round_mode_from_str, rounding_for_fractional_second_digits, temporal_err, unknown_choice,
};
use super::{DirectTypes, like};
use crate::runtime::StoreData;
use crate::runtime::host::{
    abi_arg, abi_result, range_error, read_string_arg, write_submilli_string_struct,
};
use crate::runtime::prelude::MODULE_NAME;
use crate::runtime::prelude::collection::boxed_number_value;
use crate::runtime::prelude::declaration::{doc, temporal_ref};
use crate::runtime::prelude::undefined::is_undefined;
use crate::types::LiteralF64;
use crate::{DefaultValue, MethodSig, Param, PropertySig, Type};

/// A class's `toString` body. Each reads the options its class declares.
pub(super) type Stringer =
    fn(&mut Caller<'_, StoreData>, Rooted<StructRef>, &ToStringOptions) -> wasmtime::Result<String>;

/// The options of every class's `toString`. The default is what `toString()`,
/// `toJSON()` and `String(x)` print.
#[derive(Default)]
pub(super) struct ToStringOptions {
    calendar: CalendarName,
    offset: OffsetDisplay,
    precision: Precision,
    rounding_mode: Option<RoundMode>,
    time_zone: Option<TimeZone>,
    time_zone_name: TimeZoneName,
}

/// `calendarName`. The calendar is always ISO 8601, which `"auto"` leaves out.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum CalendarName {
    #[default]
    Auto,
    Always,
    Never,
    Critical,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum OffsetDisplay {
    #[default]
    Auto,
    Never,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum TimeZoneName {
    #[default]
    Auto,
    Never,
    Critical,
}

/// How much of the time is printed, and so the increment it is rounded to.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Precision {
    /// The seconds, with the fraction's trailing zeros dropped.
    #[default]
    Auto,
    Minute,
    /// The seconds, with exactly this many fraction digits (0 through 9).
    FractionDigits(u8),
}

const CALENDAR_NAMES: [(&str, CalendarName); 4] = [
    ("auto", CalendarName::Auto),
    ("always", CalendarName::Always),
    ("never", CalendarName::Never),
    ("critical", CalendarName::Critical),
];
const OFFSET_DISPLAYS: [(&str, OffsetDisplay); 2] = [
    ("auto", OffsetDisplay::Auto),
    ("never", OffsetDisplay::Never),
];
const TIME_ZONE_NAMES: [(&str, TimeZoneName); 3] = [
    ("auto", TimeZoneName::Auto),
    ("never", TimeZoneName::Never),
    ("critical", TimeZoneName::Critical),
];
/// Each is accepted in the plural too.
const SMALLEST_UNITS: [(&str, Precision); 5] = [
    ("minute", Precision::Minute),
    ("second", Precision::FractionDigits(0)),
    ("millisecond", Precision::FractionDigits(3)),
    ("microsecond", Precision::FractionDigits(6)),
    ("nanosecond", Precision::FractionDigits(9)),
];

/// Register `class`'s `toString(options?)` and `toJSON()`.
pub(super) fn register(
    linker: &mut Linker<StoreData>,
    types: &DirectTypes,
    class: TemporalClass,
    stringer: Stringer,
) -> wasmtime::Result<()> {
    let options = ValType::Ref(RefType::new(
        true,
        HeapType::ConcreteStruct(types.intr.object.clone()),
    ));
    let label = format!("{}.toString", class.local());
    register_fn(
        linker,
        MODULE_NAME,
        prelude_key(class.local(), "toString"),
        FuncType::new(
            &types.engine,
            [types.object.clone(), options],
            [types.string.clone()],
        ),
        move |caller, params, results| {
            let state = as_struct_val(caller, abi_arg(params, 0)?, &label)?;
            let options = ToStringOptions::read(caller, class, abi_arg(params, 1)?, &label)?;
            *abi_result(results, 0)? = text(caller, stringer, state, &options)?;
            Ok(())
        },
    )?;

    let label = format!("{}.toJSON", class.local());
    register_fn(
        linker,
        MODULE_NAME,
        prelude_key(class.local(), "toJSON"),
        FuncType::new(
            &types.engine,
            [types.object.clone()],
            [types.string.clone()],
        ),
        move |caller, params, results| {
            let state = as_struct_val(caller, abi_arg(params, 0)?, &label)?;
            *abi_result(results, 0)? = text(caller, stringer, state, &ToStringOptions::default())?;
            Ok(())
        },
    )
}

fn text(
    caller: &mut Caller<'_, StoreData>,
    stringer: Stringer,
    state: Rooted<StructRef>,
    options: &ToStringOptions,
) -> wasmtime::Result<Val> {
    let text = stringer(caller, state, options)?;
    let value = write_submilli_string_struct(caller, &text)?;
    Ok(Val::AnyRef(Some(value.to_anyref())))
}

impl ToStringOptions {
    /// Reads the options `class` declares. Another class's option is an
    /// unknown property, so it is ignored.
    fn read(
        caller: &mut Caller<'_, StoreData>,
        class: TemporalClass,
        options: &Val,
        label: &str,
    ) -> wasmtime::Result<Self> {
        let mut out = Self::default();
        if is_undefined(caller, options)? {
            return Ok(out);
        }
        like::require_options_object(caller, options, label)?;
        let has_calendar = !matches!(class, TemporalClass::Instant | TemporalClass::PlainTime);
        let has_time = matches!(
            class,
            TemporalClass::Instant
                | TemporalClass::PlainTime
                | TemporalClass::PlainDateTime
                | TemporalClass::ZonedDateTime
        );

        if has_calendar {
            out.calendar = choice(caller, options, "calendarName", label, &CALENDAR_NAMES)?;
        }
        if has_time {
            out.precision = precision(caller, options, label)?;
            out.rounding_mode = string_option(caller, options, "roundingMode", label)?
                .map(|mode| round_mode_from_str(&mode, label).map(as_if_positive))
                .transpose()?;
        }
        if class == TemporalClass::ZonedDateTime {
            out.offset = choice(caller, options, "offset", label, &OFFSET_DISPLAYS)?;
            out.time_zone_name = choice(caller, options, "timeZoneName", label, &TIME_ZONE_NAMES)?;
        }
        if class == TemporalClass::Instant {
            out.time_zone = time_zone(caller, options)?;
        }
        Ok(out)
    }
}

/// An option that is one of `choices`, whose default is `T`'s.
fn choice<T: Copy + Default>(
    caller: &mut Caller<'_, StoreData>,
    options: &Val,
    name: &str,
    label: &str,
    choices: &[(&str, T)],
) -> wasmtime::Result<T> {
    match string_option(caller, options, name, label)? {
        Some(value) => {
            find(&value, choices).ok_or_else(|| unknown_choice(&value, name, label, choices))
        }
        None => Ok(T::default()),
    }
}

/// `smallestUnit`, which wins, or `fractionalSecondDigits`. Both are checked.
fn precision(
    caller: &mut Caller<'_, StoreData>,
    options: &Val,
    label: &str,
) -> wasmtime::Result<Precision> {
    let digits = fraction_digits(caller, options, label)?;
    match string_option(caller, options, "smallestUnit", label)? {
        Some(unit) => {
            let singular = unit.strip_suffix('s').unwrap_or(&unit);
            find(singular, &SMALLEST_UNITS)
                .ok_or_else(|| unknown_choice(&unit, "smallestUnit", label, &SMALLEST_UNITS))
        }
        None => Ok(digits),
    }
}

fn time_zone(
    caller: &mut Caller<'_, StoreData>,
    options: &Val,
) -> wasmtime::Result<Option<TimeZone>> {
    let Some(zone) = object_field(caller, options, "timeZone")? else {
        return Ok(None);
    };
    let id = like::time_zone(caller, &zone, "Temporal.Instant.toString")?;
    let (zone, _) = super::zoned_date_time::resolve_time_zone(caller, &id, "Instant.toString")?;
    Ok(Some(zone))
}

/// A string option, if present. Another value, which a write through a wider
/// type can store, is a `RangeError` as in JavaScript, where its text is none
/// of the choices.
fn string_option(
    caller: &mut Caller<'_, StoreData>,
    options: &Val,
    name: &str,
    label: &str,
) -> wasmtime::Result<Option<String>> {
    let Some(value) = object_field(caller, options, name)? else {
        return Ok(None);
    };
    if !like::is_string(caller, &value)? {
        return Err(range_error(format!(
            "Temporal.{label}: {name} must be a string"
        )));
    }
    read_string_arg(caller, &value, label).map(Some)
}

fn fraction_digits(
    caller: &mut Caller<'_, StoreData>,
    options: &Val,
    label: &str,
) -> wasmtime::Result<Precision> {
    const NAME: &str = "fractionalSecondDigits";
    let invalid = || {
        range_error(format!(
            "Temporal.{label}: {NAME} must be \"auto\" or an integer from 0 through 9"
        ))
    };
    let Some(value) = object_field(caller, options, NAME)? else {
        return Ok(Precision::Auto);
    };
    if like::is_string(caller, &value)? {
        return match read_string_arg(caller, &value, label)?.as_str() {
            "auto" => Ok(Precision::Auto),
            _ => Err(invalid()),
        };
    }
    let digits = boxed_number_value(caller, &value)?
        .ok_or_else(invalid)?
        .floor();
    if !(0.0..=9.0).contains(&digits) {
        return Err(invalid());
    }
    Ok(Precision::FractionDigits(digits as u8))
}

pub(super) fn plain_date(date: civil::Date, options: &ToStringOptions) -> String {
    format!("{date}{}", options.calendar_text())
}

pub(super) fn plain_time(time: civil::Time, options: &ToStringOptions) -> wasmtime::Result<String> {
    // A time rounded up past the end of the day is midnight.
    let time = round_time(time, options, "PlainTime.toString")?;
    Ok(options.time_text(time))
}

pub(super) fn plain_date_time(
    date_time: civil::DateTime,
    options: &ToStringOptions,
) -> wasmtime::Result<String> {
    // jiff's own `DateTime::round` carries the day backward in a year before 1.
    const LABEL: &str = "PlainDateTime.toString";
    let time = round_time(date_time.time(), options, LABEL)?;
    let is_next_day = date_time.hour() == 23 && time.hour() == 0;
    let date = if is_next_day {
        date_time.date().tomorrow().map_err(temporal_err(LABEL))?
    } else {
        date_time.date()
    };
    Ok(options.date_time_text(date.to_datetime(time)) + options.calendar_text())
}

/// A year-month or a month-day, whose text is `short`. With its calendar it
/// prints as the whole `reference` date, which the calendar gives a meaning.
pub(super) fn plain_partial_date(
    short: String,
    reference: civil::Date,
    options: &ToStringOptions,
) -> String {
    if options.calendar_text().is_empty() {
        short
    } else {
        plain_date(reference, options)
    }
}

pub(super) fn instant(timestamp: Timestamp, options: &ToStringOptions) -> wasmtime::Result<String> {
    let timestamp = round_timestamp(timestamp, options, "Instant.toString")?;
    Ok(match &options.time_zone {
        None => options.date_time_text(TimeZone::UTC.to_datetime(timestamp)) + "Z",
        Some(zone) => {
            let zoned = timestamp.to_zoned(zone.clone());
            options.date_time_text(zoned.datetime())
                + &super::zoned_date_time::offset_to_minute(&zoned)
        }
    })
}

/// The exact time is rounded, and not the wall clock.
pub(super) fn zoned_date_time(
    zoned: &Zoned,
    options: &ToStringOptions,
) -> wasmtime::Result<String> {
    let timestamp = round_timestamp(zoned.timestamp(), options, "ZonedDateTime.toString")?;
    let zoned = timestamp.to_zoned(zoned.time_zone().clone());
    let mut out = options.date_time_text(zoned.datetime());
    if options.offset == OffsetDisplay::Auto {
        out.push_str(&super::zoned_date_time::offset_to_minute(&zoned));
    }
    let annotation = match options.time_zone_name {
        TimeZoneName::Auto => Some("["),
        TimeZoneName::Critical => Some("[!"),
        TimeZoneName::Never => None,
    };
    if let Some(open) = annotation {
        out.push_str(open);
        match zoned.time_zone().iana_name() {
            Some(name) => out.push_str(name),
            None => out.push_str(&super::zoned_date_time::offset_to_minute(&zoned)),
        }
        out.push(']');
    }
    out.push_str(options.calendar_text());
    Ok(out)
}

fn round_time(
    time: civil::Time,
    options: &ToStringOptions,
    label: &'static str,
) -> wasmtime::Result<civil::Time> {
    let Some((unit, increment)) = options.increment()? else {
        return Ok(time);
    };
    time.round(
        civil::TimeRound::new()
            .smallest(unit)
            .increment(increment)
            .mode(options.mode()),
    )
    .map_err(temporal_err(label))
}

fn round_timestamp(
    timestamp: Timestamp,
    options: &ToStringOptions,
    label: &'static str,
) -> wasmtime::Result<Timestamp> {
    let Some((unit, increment)) = options.increment()? else {
        return Ok(timestamp);
    };
    timestamp
        .round(
            TimestampRound::new()
                .smallest(unit)
                .increment(increment)
                .mode(options.mode()),
        )
        .map_err(temporal_err(label))
}

impl ToStringOptions {
    /// The increment the time is rounded to; `None` when it prints in full.
    fn increment(&self) -> wasmtime::Result<Option<(Unit, i64)>> {
        match self.precision {
            Precision::Auto => Ok(None),
            Precision::Minute => Ok(Some((Unit::Minute, 1))),
            Precision::FractionDigits(digits) => {
                rounding_for_fractional_second_digits(digits).map(Some)
            }
        }
    }

    /// The default is `"trunc"`, as [`as_if_positive`] has it.
    fn mode(&self) -> RoundMode {
        self.rounding_mode.unwrap_or(RoundMode::Floor)
    }

    fn time_text(&self, time: civil::Time) -> String {
        match self.precision {
            Precision::Auto => time.to_string(),
            Precision::Minute => format!("{:02}:{:02}", time.hour(), time.minute()),
            Precision::FractionDigits(digits) => format!("{time:.*}", usize::from(digits)),
        }
    }

    fn date_time_text(&self, date_time: civil::DateTime) -> String {
        format!("{}T{}", date_time.date(), self.time_text(date_time.time()))
    }

    fn calendar_text(&self) -> &'static str {
        match self.calendar {
            CalendarName::Auto | CalendarName::Never => "",
            CalendarName::Always => "[u-ca=iso8601]",
            CalendarName::Critical => "[!u-ca=iso8601]",
        }
    }
}

/// The declaration of `class`'s `toString`.
pub(crate) fn signature(class: TemporalClass, doc_text: &'static str) -> MethodSig {
    MethodSig {
        overloads: Vec::new(),
        optional: false,
        generics: Default::default(),
        params: vec![Param::with_default(
            "options",
            temporal_ref(options_interface(class)),
            DefaultValue::Undefined,
        )],
        ret: Type::String,
        predicate: None,
        doc: doc(doc_text),
        private_name: false,
        abstract_member: false,
        inherited_from: None,
        reads_this: false,
    }
}

/// `class`'s options interface, named as in TypeScript, where a
/// `PlainYearMonth` and a `PlainMonthDay` take a `PlainDate`'s.
fn options_interface(class: TemporalClass) -> &'static str {
    match class {
        TemporalClass::Duration => "DurationToStringOptions",
        TemporalClass::Instant => "InstantToStringOptions",
        TemporalClass::ZonedDateTime => "ZonedDateTimeToStringOptions",
        TemporalClass::PlainTime => "PlainTimeToStringOptions",
        TemporalClass::PlainDateTime => "PlainDateTimeToStringOptions",
        TemporalClass::PlainDate | TemporalClass::PlainYearMonth | TemporalClass::PlainMonthDay => {
            "PlainDateToStringOptions"
        }
    }
}

/// The options interfaces this module reads: name, properties and doc.
pub(super) fn option_interfaces() -> [(&'static str, BTreeMap<String, PropertySig>, &'static str); 5]
{
    let option = |name: &str, ty: Type, doc_text: &'static str| {
        let property = PropertySig {
            ty,
            readonly: true,
            intrinsic: false,
            optional: true,
            doc: doc(doc_text),
        };
        (name.to_string(), property)
    };
    let calendar = || {
        option(
            "calendarName",
            literals(names(&CALENDAR_NAMES)),
            "/** Whether to print the calendar, `[u-ca=iso8601]`: `\"always\"`, or `\"critical\"` with a `!`; `\"auto\"` (default) and `\"never\"` leave it out. */",
        )
    };
    let time = || {
        let digits = std::iter::once(Type::StringLiteral("auto".to_string()))
            .chain((0..=9).map(|digits| Type::NumberLiteral(LiteralF64(f64::from(digits)))));
        let units = names(&SMALLEST_UNITS)
            .flat_map(|unit| [unit.to_string(), format!("{unit}s")])
            .map(Type::StringLiteral);
        [
            option(
                "fractionalSecondDigits",
                Type::union(digits.collect()),
                "/** Exact fraction digits of the seconds to print, or `\"auto\"` (default) to drop trailing zeros. */",
            ),
            option(
                "roundingMode",
                literals(names(&ROUNDING_MODES)),
                "/** How to round to the last unit printed; defaults to `\"trunc\"`. */",
            ),
            option(
                "smallestUnit",
                Type::union(units.collect()),
                "/** Last unit to print, from minute through nanosecond; takes precedence over `fractionalSecondDigits`. */",
            ),
        ]
    };
    let zoned = [
        option(
            "offset",
            literals(names(&OFFSET_DISPLAYS)),
            "/** `\"never\"` leaves out the UTC offset; defaults to `\"auto\"`. */",
        ),
        option(
            "timeZoneName",
            literals(names(&TIME_ZONE_NAMES)),
            "/** `\"never\"` leaves out the time zone in brackets, and `\"critical\"` prints it with a `!`; defaults to `\"auto\"`. */",
        ),
    ];
    let time_zone = option(
        "timeZone",
        like::like_type("TimeZone"),
        "/** Time zone to print the instant in, with its UTC offset; `Z` (UTC) when omitted. */",
    );
    [
        (
            options_interface(TemporalClass::PlainDate),
            BTreeMap::from([calendar()]),
            "/** Options for `toString(...)` of `Temporal.PlainDate`, `PlainYearMonth` and `PlainMonthDay`. */",
        ),
        (
            options_interface(TemporalClass::PlainTime),
            BTreeMap::from(time()),
            "/** Options for `Temporal.PlainTime.prototype.toString(...)`. */",
        ),
        (
            options_interface(TemporalClass::PlainDateTime),
            time().into_iter().chain([calendar()]).collect(),
            "/** Options for `Temporal.PlainDateTime.prototype.toString(...)`. */",
        ),
        (
            options_interface(TemporalClass::ZonedDateTime),
            time()
                .into_iter()
                .chain([calendar()])
                .chain(zoned)
                .collect(),
            "/** Options for `Temporal.ZonedDateTime.prototype.toString(...)`. */",
        ),
        (
            options_interface(TemporalClass::Instant),
            time().into_iter().chain([time_zone]).collect(),
            "/** Options for `Temporal.Instant.prototype.toString(...)`. */",
        ),
    ]
}

fn names<T>(choices: &'static [(&'static str, T)]) -> impl Iterator<Item = &'static str> {
    choices.iter().map(|(name, _)| *name)
}

fn literals(names: impl Iterator<Item = &'static str>) -> Type {
    Type::union(
        names
            .map(|name| Type::StringLiteral(name.to_string()))
            .collect(),
    )
}
