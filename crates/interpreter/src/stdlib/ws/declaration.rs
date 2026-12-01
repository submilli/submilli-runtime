//! The `submilli:ws` package declaration — single-shot durable WebSocket RPC.

use std::collections::BTreeMap;

use crate::{
    DefaultValue, Dispatch, IndexSignature, PackageDeclaration, Param, PropertySig, Span, Type,
    TypeKind, TypeSymbol, ValueKind, ValueSymbol,
};

use super::MODULE_NAME;

pub fn package_declaration() -> PackageDeclaration {
    let mut defs = PackageDeclaration::with_package(MODULE_NAME);

    defs.types.insert(
        "Headers".to_string(),
        TypeSymbol {
            name: "Headers".to_string(),
            mangled_name: crate::mangle::package_symbol(MODULE_NAME, "Headers"),
            declaration_span: Span::at(crate::FileId::WS),
            kind: TypeKind::Alias {
                generics: Default::default(),
                ty: headers_inner_type(),
                doc: ws_doc(
                    "/** Handshake header bag (`Map<string, string>`), matching `submilli:http`. */",
                ),
            },
        },
    );

    defs.types.insert(
        "Message".to_string(),
        TypeSymbol {
            name: "Message".to_string(),
            mangled_name: crate::mangle::package_symbol(MODULE_NAME, "Message"),
            declaration_span: Span::at(crate::FileId::WS),
            kind: TypeKind::Alias {
                generics: Default::default(),
                ty: message_inner_type(),
                doc: ws_doc(
                    "/** A single outbound WebSocket data frame: UTF-8 text or raw binary bytes. */",
                ),
            },
        },
    );

    defs.types.insert(
        "MatchValue".to_string(),
        TypeSymbol {
            name: "MatchValue".to_string(),
            mangled_name: crate::mangle::package_symbol(MODULE_NAME, "MatchValue"),
            declaration_span: Span::at(crate::FileId::WS),
            kind: TypeKind::Alias {
                generics: Default::default(),
                ty: match_value_inner_type(),
                doc: ws_doc(
                    "/** Scalar JSON value accepted by `matchJson` property comparisons. */",
                ),
            },
        },
    );

    insert_exchange_step_interface(&mut defs);
    insert_exchange_reply_interface(&mut defs);
    insert_exchange_options_interface(&mut defs);
    insert_exchange_result_interface(&mut defs);

    defs.values.insert(
        "exchange".to_string(),
        ValueSymbol {
            name: "exchange".to_string(),
            mangled_name: crate::mangle::package_symbol(MODULE_NAME, "exchange"),
            declaration_span: Span::at(crate::FileId::WS),
            kind: ValueKind::Function {
                overloads: Vec::new(),
                generics: Default::default(),
                params: vec![
                    Param::new("url", Type::String),
                    Param::new(
                        "messages",
                        Type::union(vec![
                            message_type(),
                            Type::Array(Box::new(message_type())),
                        ]),
                    ),
                    Param::with_default(
                        "options",
                        Type::union(vec![exchange_options_type(), Type::Undefined]),
                        DefaultValue::Undefined,
                    ),
                ],
                ret: exchange_result_type(),
                type_predicate: None,
                doc: ws_doc(
                    "/**\n * Perform one atomic WebSocket RPC exchange: connect, send `messages` in order, wait for the first (or `matchJson`-matching) reply frame, close cleanly, and return it. Recorded atomically for durable replay.\n * @param url Absolute `wss://` (or `ws://` when permitted by transport policy) URL without dot segments, fragments, port 0, or userinfo.\n * @param messages One frame or an ordered array of 0–16 frames to send after handshake.\n * @param options Optional plain object with headers, subprotocols, declarative JSON reply matcher, and bounds.\n * @capability ws.exchange { host: $url.host, path: $url.path, protocol: string, message_count: number, payload_bytes: number, timeout_ms: number }\n */",
                ),
            },
        },
    );

    defs
}

fn ws_doc(text: &str) -> Option<crate::DocComment> {
    crate::doc(crate::FileId::WS, text)
}

fn headers_inner_type() -> Type {
    Type::InterfaceRef {
        mangled: crate::mangle::prelude("Map"),
        package: crate::Package::prelude(),
        name: "Map".to_string(),
        args: vec![Type::String, Type::String],
    }
}

fn headers_type() -> Type {
    Type::Alias {
        mangled: crate::mangle::package_symbol(MODULE_NAME, "Headers"),
        package: crate::Package(MODULE_NAME.to_string()),
        name: "Headers".to_string(),
        args: Vec::new(),
        ty: Box::new(headers_inner_type()),
    }
}

fn message_inner_type() -> Type {
    Type::union(vec![Type::String, Type::Uint8Array])
}

fn message_type() -> Type {
    Type::Alias {
        mangled: crate::mangle::package_symbol(MODULE_NAME, "Message"),
        package: crate::Package(MODULE_NAME.to_string()),
        name: "Message".to_string(),
        args: Vec::new(),
        ty: Box::new(message_inner_type()),
    }
}

fn match_value_inner_type() -> Type {
    Type::union(vec![Type::String, Type::Number, Type::Boolean, Type::Null])
}

fn match_value_type() -> Type {
    Type::Alias {
        mangled: crate::mangle::package_symbol(MODULE_NAME, "MatchValue"),
        package: crate::Package(MODULE_NAME.to_string()),
        name: "MatchValue".to_string(),
        args: Vec::new(),
        ty: Box::new(match_value_inner_type()),
    }
}

fn match_json_record_type() -> Type {
    Type::Object {
        fields: BTreeMap::new(),
        index: Some(IndexSignature {
            string_keyof_includes_number: false,
            key: Box::new(Type::String),
            value: Box::new(match_value_type()),
            readonly: false,
        }),
        more_indexes: Vec::new(),
    }
}

fn inject_json_record_type() -> Type {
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

fn exchange_step_type() -> Type {
    Type::InterfaceRef {
        mangled: crate::mangle::package_symbol(MODULE_NAME, "ExchangeStep"),
        package: crate::Package(MODULE_NAME.to_string()),
        name: "ExchangeStep".to_string(),
        args: Vec::new(),
    }
}

fn exchange_reply_type() -> Type {
    Type::InterfaceRef {
        mangled: crate::mangle::package_symbol(MODULE_NAME, "ExchangeReply"),
        package: crate::Package(MODULE_NAME.to_string()),
        name: "ExchangeReply".to_string(),
        args: Vec::new(),
    }
}

fn exchange_options_type() -> Type {
    Type::InterfaceRef {
        mangled: crate::mangle::package_symbol(MODULE_NAME, "ExchangeOptions"),
        package: crate::Package(MODULE_NAME.to_string()),
        name: "ExchangeOptions".to_string(),
        args: Vec::new(),
    }
}

fn exchange_result_type() -> Type {
    Type::InterfaceRef {
        mangled: crate::mangle::package_symbol(MODULE_NAME, "ExchangeResult"),
        package: crate::Package(MODULE_NAME.to_string()),
        name: "ExchangeResult".to_string(),
        args: Vec::new(),
    }
}

fn insert_exchange_step_interface(defs: &mut PackageDeclaration) {
    let mut properties = BTreeMap::new();
    properties.insert(
        "message".to_string(),
        PropertySig {
            ty: message_type(),
            readonly: false,
            intrinsic: false,
            optional: false,
            doc: ws_doc(
                "/** Outbound WebSocket frame sent for this follow-up step. Must be a JSON object text frame when `injectJson` is set. */",
            ),
        },
    );
    insert_optional_property(
        &mut properties,
        "matchJson",
        match_json_record_type(),
        "/** Declarative matcher for skipping unsolicited frames while awaiting this step's reply. */",
    );
    insert_optional_property(
        &mut properties,
        "injectJson",
        inject_json_record_type(),
        "/** Copy scalar JSON values from a prior step's reply into this step's JSON object message before sending. Maps target dot-path (e.g. `\"sessionId\"`) to source dot-path (e.g. `\"result.sessionId\"`). */",
    );
    insert_optional_property(
        &mut properties,
        "fromStep",
        Type::Number,
        "/** Zero-based index of the prior reply that `injectJson` reads from (`0` = initial reply). Omit to read from the immediately preceding reply. */",
    );

    defs.types.insert(
        "ExchangeStep".to_string(),
        TypeSymbol {
            name: "ExchangeStep".to_string(),
            mangled_name: crate::mangle::package_symbol(MODULE_NAME, "ExchangeStep"),
            declaration_span: Span::at(crate::FileId::WS),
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
                doc: ws_doc(
                    "/** One bounded follow-up send/receive step executed on the same WebSocket connection. */",
                ),
            },
        },
    );
}

fn insert_exchange_reply_interface(defs: &mut PackageDeclaration) {
    let mut properties = BTreeMap::new();
    insert_readonly_property(
        &mut properties,
        "kind",
        Type::union(vec![
            Type::StringLiteral("text".to_string()),
            Type::StringLiteral("binary".to_string()),
        ]),
        false,
        "/** Matched reply frame kind for this step. */",
    );
    insert_readonly_property(
        &mut properties,
        "text",
        Type::String,
        true,
        "/** UTF-8 text payload when `kind === \"text\"`. */",
    );
    insert_readonly_property(
        &mut properties,
        "bytes",
        Type::Uint8Array,
        true,
        "/** Raw payload bytes when `kind === \"binary\"`. */",
    );
    insert_readonly_property(
        &mut properties,
        "skippedFrames",
        Type::Number,
        false,
        "/** Count of unsolicited inbound data frames skipped while awaiting this step's reply. */",
    );

    defs.types.insert(
        "ExchangeReply".to_string(),
        TypeSymbol {
            name: "ExchangeReply".to_string(),
            mangled_name: crate::mangle::package_symbol(MODULE_NAME, "ExchangeReply"),
            declaration_span: Span::at(crate::FileId::WS),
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
                doc: ws_doc("/** One matched reply captured during a multi-step exchange. */"),
            },
        },
    );
}

fn insert_exchange_options_interface(defs: &mut PackageDeclaration) {
    let mut properties = BTreeMap::new();
    insert_optional_property(
        &mut properties,
        "headers",
        headers_type(),
        "/** Extra HTTP/1.1 upgrade handshake headers. Reserved, malformed, or case-insensitively duplicated headers throw `TypeError`. */",
    );
    insert_optional_property(
        &mut properties,
        "subprotocols",
        Type::Array(Box::new(Type::String)),
        "/** WebSocket subprotocols (`Sec-WebSocket-Protocol`), in preference order. Max 16 unique RFC 9110 tokens (<= 256 bytes each). */",
    );
    insert_optional_property(
        &mut properties,
        "matchJson",
        match_json_record_type(),
        "/** Declarative matcher for skipping unsolicited frames (such as CDP or JSON-RPC events). Plain object of 1–16 scalar entries (`string | number | boolean | null`). When omitted, the first inbound data frame completes the exchange. */",
    );
    insert_optional_property(
        &mut properties,
        "followUps",
        Type::Array(Box::new(exchange_step_type())),
        "/** Optional bounded follow-up steps (max 7) executed on the same connection after the initial reply. Each step may inject scalar JSON fields from an earlier step's reply into its outbound JSON object message. */",
    );
    insert_optional_property(
        &mut properties,
        "timeoutMs",
        Type::Number,
        "/** End-to-end deadline in milliseconds (DNS + TCP + TLS + handshake + send + recv + close). Default 15_000; max 60_000 (or lower operator ceiling). */",
    );
    insert_optional_property(
        &mut properties,
        "maxBytes",
        Type::Number,
        "/** Maximum cumulative inbound payload bytes across all frames (including skipped frames). Default 1_048_576 (1 MiB); ceiling tier-configured (default 4 MiB). */",
    );
    insert_optional_property(
        &mut properties,
        "maxFrames",
        Type::Number,
        "/** Maximum inbound data frames inspected before failing when `matchJson` is set. Default 64; max 1_024. */",
    );

    defs.types.insert(
        "ExchangeOptions".to_string(),
        TypeSymbol {
            name: "ExchangeOptions".to_string(),
            mangled_name: crate::mangle::package_symbol(MODULE_NAME, "ExchangeOptions"),
            declaration_span: Span::at(crate::FileId::WS),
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
                doc: ws_doc("/** Options for one atomic WebSocket RPC exchange. All fields are optional. */"),
            },
        },
    );
}

fn insert_exchange_result_interface(defs: &mut PackageDeclaration) {
    let mut properties = BTreeMap::new();
    insert_readonly_property(
        &mut properties,
        "kind",
        Type::union(vec![
            Type::StringLiteral("text".to_string()),
            Type::StringLiteral("binary".to_string()),
        ]),
        false,
        "/** Matched reply frame kind. */",
    );
    insert_readonly_property(
        &mut properties,
        "text",
        Type::String,
        true,
        "/** UTF-8 text payload when `kind === \"text\"`. */",
    );
    insert_readonly_property(
        &mut properties,
        "bytes",
        Type::Uint8Array,
        true,
        "/** Raw payload bytes when `kind === \"binary\"`. */",
    );
    insert_readonly_property(
        &mut properties,
        "subprotocol",
        Type::String,
        true,
        "/** Negotiated `Sec-WebSocket-Protocol` value when `options.subprotocols` was supplied and accepted by the peer. */",
    );
    insert_readonly_property(
        &mut properties,
        "skippedFrames",
        Type::Number,
        false,
        "/** Count of unsolicited inbound data frames skipped before the matched reply arrived. */",
    );
    insert_readonly_property(
        &mut properties,
        "replies",
        Type::Array(Box::new(exchange_reply_type())),
        true,
        "/** Ordered replies for all steps (`[initial, ...followUps]`) when `options.followUps` was non-empty. Omitted on single-shot exchanges. */",
    );

    defs.types.insert(
        "ExchangeResult".to_string(),
        TypeSymbol {
            name: "ExchangeResult".to_string(),
            mangled_name: crate::mangle::package_symbol(MODULE_NAME, "ExchangeResult"),
            declaration_span: Span::at(crate::FileId::WS),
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
                doc: ws_doc(
                    "/** Result of one atomic WebSocket RPC exchange. Absent fields are omitted (never `null`). */",
                ),
            },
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
            doc: ws_doc(doc),
        },
    );
}

fn insert_readonly_property(
    properties: &mut BTreeMap<String, PropertySig>,
    name: &str,
    ty: Type,
    optional: bool,
    doc: &str,
) {
    properties.insert(
        name.to_string(),
        PropertySig {
            ty,
            readonly: true,
            intrinsic: false,
            optional,
            doc: ws_doc(doc),
        },
    );
}
