//! The `submilli:csv` package declaration — RFC 4180 CSV parsing, file reading,
//! and serialization.

use std::collections::BTreeMap;

use crate::{
    DefaultValue, Dispatch, IndexSignature, PackageDeclaration, Param, PropertySig, Span, Type,
    TypeKind, TypeSymbol, ValueKind, ValueSymbol,
};

use super::MODULE_NAME;

pub fn package_declaration() -> PackageDeclaration {
    let mut defs = PackageDeclaration::with_package(MODULE_NAME);

    insert_parse_options_interface(&mut defs);
    insert_record_options_interface(&mut defs);
    insert_stringify_options_interface(&mut defs);

    insert_fn(
        &mut defs,
        "parseRows",
        vec![
            Param::new("text", Type::String),
            optional_param("options", parse_options_type()),
        ],
        rows_type(),
        "/**\n * Parse RFC 4180 CSV `text` into an array of string rows (`string[][]`). Strips a leading UTF-8 BOM, skips `skipRows` physical lines before CSV parsing, then skips `offset` data rows and returns up to `limit` rows. Ragged rows preserve their field count.\n * @param text CSV text to parse.\n * @param options Optional delimiter and pagination settings.\n */",
    );

    insert_fn(
        &mut defs,
        "parseRecords",
        vec![
            Param::new("text", Type::String),
            optional_param("options", record_options_type()),
        ],
        records_type(),
        "/**\n * Parse RFC 4180 CSV `text` using the first row after `skipRows` as column headers and return each following row as a `Record<string, string>`. Duplicate header names use last-column-wins; short rows pad missing columns with `\"\"` and extra trailing fields are ignored. When `columns` is supplied, only those columns are retained and a missing column throws a `TypeError`.\n * @param text CSV text to parse.\n * @param options Optional delimiter, pagination, and column-projection settings.\n */",
    );

    insert_fn(
        &mut defs,
        "readRows",
        vec![
            Param::new("path", Type::String),
            optional_param("options", parse_options_type()),
        ],
        rows_type(),
        "/**\n * Stream and parse an RFC 4180 CSV file under the VFS root into `string[][]`. Strips a leading UTF-8 BOM, skips `skipRows` physical lines before CSV parsing, skips `offset` data rows, and stops reading once `limit` rows are collected. Throws `RangeError` if retained output exceeds the read size ceiling.\n * @param path File path under the VFS root.\n * @param options Optional delimiter and pagination settings.\n * @capability fs.read { path }\n */",
    );

    insert_fn(
        &mut defs,
        "readRecords",
        vec![
            Param::new("path", Type::String),
            optional_param("options", record_options_type()),
        ],
        records_type(),
        "/**\n * Stream and parse an RFC 4180 CSV file under the VFS root using the first row after `skipRows` as headers, returning `Record<string, string>[]`. Stops reading once `limit` rows are collected and drops unselected columns during parsing. Throws `TypeError` if any column named in `options.columns` is absent from the header, and `RangeError` if retained output exceeds the read size ceiling.\n * @param path File path under the VFS root.\n * @param options Optional delimiter, pagination, and column-projection settings.\n * @capability fs.read { path }\n */",
    );

    insert_fn(
        &mut defs,
        "stringify",
        vec![
            Param::new(
                "rows",
                crate::stdlib::read_only_array(crate::stdlib::read_only_array(Type::String)),
            ),
            optional_param("options", stringify_options_type()),
        ],
        Type::String,
        "/**\n * Serialize `rows` (`string[][]`) to RFC 4180 CSV text. Quotes fields containing the delimiter, double quotes, CR, or LF, doubling embedded quotes.\n * @param rows Table rows to serialize.\n * @param options Optional delimiter and line-ending settings.\n */",
    );

    defs
}

fn csv_doc(text: &str) -> Option<crate::DocComment> {
    crate::doc(crate::FileId::CSV, text)
}

fn insert_fn(defs: &mut PackageDeclaration, name: &str, params: Vec<Param>, ret: Type, doc: &str) {
    defs.values.insert(
        name.to_string(),
        ValueSymbol {
            name: name.to_string(),
            mangled_name: crate::mangle::package_symbol(MODULE_NAME, name),
            declaration_span: Span::at(crate::FileId::CSV),
            kind: ValueKind::Function {
                overloads: Vec::new(),
                generics: Default::default(),
                params,
                ret,
                type_predicate: None,
                doc: csv_doc(doc),
            },
            type_only: false,
        },
    );
}

fn optional_param(name: &str, ty: Type) -> Param {
    Param::with_default(
        name,
        Type::union(vec![ty, Type::Undefined]),
        DefaultValue::Undefined,
    )
}

fn rows_type() -> Type {
    Type::Array(Box::new(Type::Array(Box::new(Type::String))))
}

fn string_record_type() -> Type {
    Type::Object {
        fields: BTreeMap::new(),
        index: Some(IndexSignature {
            string_keyof_includes_number: false,
            key: Box::new(Type::String),
            value: Box::new(Type::String),
            readonly: false,
        }),
        more_indexes: Vec::new(),
    }
}

fn records_type() -> Type {
    Type::Array(Box::new(string_record_type()))
}

fn parse_options_type() -> Type {
    Type::InterfaceRef {
        mangled: crate::mangle::package_symbol(MODULE_NAME, "ParseOptions"),
        package: crate::Package(MODULE_NAME.to_string()),
        name: "ParseOptions".to_string(),
        args: Vec::new(),
    }
}

fn record_options_type() -> Type {
    Type::InterfaceRef {
        mangled: crate::mangle::package_symbol(MODULE_NAME, "RecordOptions"),
        package: crate::Package(MODULE_NAME.to_string()),
        name: "RecordOptions".to_string(),
        args: Vec::new(),
    }
}

fn stringify_options_type() -> Type {
    Type::InterfaceRef {
        mangled: crate::mangle::package_symbol(MODULE_NAME, "StringifyOptions"),
        package: crate::Package(MODULE_NAME.to_string()),
        name: "StringifyOptions".to_string(),
        args: Vec::new(),
    }
}

fn insert_parse_options_interface(defs: &mut PackageDeclaration) {
    let mut properties = BTreeMap::new();
    insert_optional_property(
        &mut properties,
        "delimiter",
        Type::String,
        "/** Single ASCII delimiter byte. Defaults to `\",\"`; rejects `\"\\r\"`, `\"\\n\"`, and `\"\\\"\"`. */",
    );
    insert_optional_property(
        &mut properties,
        "skipRows",
        Type::Number,
        "/** Physical lines to skip after UTF-8 BOM stripping and before CSV parsing. Defaults to `0`. */",
    );
    insert_optional_property(
        &mut properties,
        "offset",
        Type::Number,
        "/** Parsed data rows to skip before returning results. Defaults to `0`. */",
    );
    insert_optional_property(
        &mut properties,
        "limit",
        Type::Number,
        "/** Maximum number of rows to return. Unbounded when omitted; `0` returns `[]`. */",
    );

    insert_options_interface(
        defs,
        "ParseOptions",
        properties,
        "/** Options for `parseRows` and `readRows`. All fields are optional. */",
    );
}

fn insert_record_options_interface(defs: &mut PackageDeclaration) {
    let mut properties = BTreeMap::new();
    insert_optional_property(
        &mut properties,
        "delimiter",
        Type::String,
        "/** Single ASCII delimiter byte. Defaults to `\",\"`; rejects `\"\\r\"`, `\"\\n\"`, and `\"\\\"\"`. */",
    );
    insert_optional_property(
        &mut properties,
        "skipRows",
        Type::Number,
        "/** Physical lines to skip after UTF-8 BOM stripping and before reading the header row. Defaults to `0`. */",
    );
    insert_optional_property(
        &mut properties,
        "offset",
        Type::Number,
        "/** Data rows (after the header row) to skip before returning results. Defaults to `0`. */",
    );
    insert_optional_property(
        &mut properties,
        "limit",
        Type::Number,
        "/** Maximum number of records to return. Unbounded when omitted; `0` returns `[]` after validating the header. */",
    );
    insert_optional_property(
        &mut properties,
        "columns",
        crate::stdlib::read_only_array(Type::String),
        "/** Project only the named columns during parsing. Throws `TypeError` if any requested column is missing from the header. */",
    );

    insert_options_interface(
        defs,
        "RecordOptions",
        properties,
        "/** Options for `parseRecords` and `readRecords`. All fields are optional. */",
    );
}

fn insert_stringify_options_interface(defs: &mut PackageDeclaration) {
    let mut properties = BTreeMap::new();
    insert_optional_property(
        &mut properties,
        "delimiter",
        Type::String,
        "/** Single ASCII delimiter byte. Defaults to `\",\"`; rejects `\"\\r\"`, `\"\\n\"`, and `\"\\\"\"`. */",
    );
    insert_optional_property(
        &mut properties,
        "lineEnding",
        Type::union(vec![
            Type::StringLiteral("\n".to_string()),
            Type::StringLiteral("\r\n".to_string()),
        ]),
        "/** Record terminator to emit: `\"\\n\"` (default) or `\"\\r\\n\"`. */",
    );

    insert_options_interface(
        defs,
        "StringifyOptions",
        properties,
        "/** Options for `stringify`. All fields are optional. */",
    );
}

fn insert_options_interface(
    defs: &mut PackageDeclaration,
    name: &str,
    properties: BTreeMap<String, PropertySig>,
    doc: &str,
) {
    defs.types.insert(
        name.to_string(),
        TypeSymbol {
            name: name.to_string(),
            mangled_name: crate::mangle::package_symbol(MODULE_NAME, name),
            declaration_span: Span::at(crate::FileId::CSV),
            kind: TypeKind::Interface {
                extends: Vec::new(),
                index: None,
                more_indexes: Vec::new(),
                generics: Default::default(),
                methods: BTreeMap::new(),
                properties,
                call: None,
                construct: None,
                dispatch: Dispatch::VTable,
                doc: csv_doc(doc),
            },
            type_only: false,
        },
    );
}

fn insert_optional_property(
    properties: &mut BTreeMap<String, PropertySig>,
    name: &str,
    ty: Type,
    doc: &str,
) {
    properties.insert(
        name.to_string(),
        PropertySig {
            ty,
            readonly: false,
            intrinsic: false,
            optional: true,
            doc: csv_doc(doc),
        },
    );
}
