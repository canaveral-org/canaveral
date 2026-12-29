use std::{collections::BTreeMap, fmt::Write as _};

use serde_json::Value;

use crate::types::{pascal, Field, Item, Ty};

pub(crate) const IMPORTS: &str = include_str!("swift_preamble.swift");

pub(crate) fn camel(name: &str) -> String {
    let name = pascal(name);
    let mut chars = name.chars();
    chars
        .next()
        .into_iter()
        .flat_map(char::to_lowercase)
        .collect::<String>()
        + chars.as_str()
}

pub(crate) fn ident(name: &str) -> String {
    match name {
        "associatedtype" | "class" | "deinit" | "enum" | "extension" | "fileprivate" | "func"
        | "import" | "init" | "inout" | "internal" | "let" | "open" | "operator" | "private"
        | "protocol" | "public" | "rethrows" | "static" | "struct" | "subscript" | "typealias"
        | "var" | "break" | "case" | "catch" | "continue" | "default" | "defer" | "do" | "else"
        | "fallthrough" | "for" | "guard" | "if" | "in" | "repeat" | "return" | "switch"
        | "throw" | "where" | "while" | "as" | "Any" | "false" | "is" | "nil" | "self" | "Self"
        | "super" | "throws" | "true" | "try" | "Type" => {
            format!("`{name}`")
        }
        _ => name.to_owned(),
    }
}

fn swift_type(ty: &Ty) -> String {
    match ty {
        Ty::Named(name) => ident(name),
        Ty::String => "String".into(),
        Ty::Uuid => "UUID".into(),
        Ty::U64 => "UInt64".into(),
        Ty::I64 => "Int64".into(),
        Ty::F64 => "Double".into(),
        Ty::Bool => "Bool".into(),
        Ty::Unit => "CanaveralNull".into(),
        Ty::Value => "CanaveralValue".into(),
        Ty::Option(inner) => format!("{}?", swift_type(inner)),
        Ty::Vec(inner) => format!("[{}]", swift_type(inner)),
        Ty::Map(inner) => format!("[String: {}]", swift_type(inner)),
    }
}

fn property(field: &Field) -> String {
    match field.wire.as_str() {
        "description" => "descriptionText".into(),
        name => ident(&camel(name)),
    }
}

fn field_type(field: &Field) -> String {
    format!(
        "{}{}",
        swift_type(&field.ty),
        if field.optional { "?" } else { "" }
    )
}

pub(crate) fn model(
    out: &mut String,
    name: &str,
    item: &Item,
    schema: Option<&Value>,
    items: &BTreeMap<String, Item>,
) {
    let name = ident(name);
    match item {
        Item::Enum(values) => string_enum(out, &name, values),
        Item::Reexport(_) => {
            let values = schema
                .and_then(|schema| schema["enum"].as_array())
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>();
            string_enum(out, &name, &values);
        }
        Item::Alias(ty) => {
            let ty = match name.as_str() {
                "Timestamp" => "Date".into(),
                _ if matches!(ty, Ty::String)
                    && schema.is_some_and(|s| {
                        s["writeOnly"] == true
                            || s["format"] == "password"
                            || s["pattern"]
                                .as_str()
                                .is_some_and(|p| p.starts_with("^cnv_"))
                    }) =>
                {
                    "CanaveralSecret".into()
                }
                _ => swift_type(ty),
            };
            let _ = writeln!(out, "\npublic typealias {name} = {ty}");
        }
        Item::Struct { fields, extra } => structure(out, &name, fields, *extra, items),
        Item::Union(members) => union(out, &name, members),
    }
}

pub(crate) fn string_enum(out: &mut String, name: &str, values: &[String]) {
    let variant = |value: &str| ident(&camel(value));
    let _ = writeln!(
        out,
        "\npublic enum {name}: Codable, CanaveralValueType, Equatable {{"
    );
    for value in values {
        let _ = writeln!(out, "    case {}", variant(value));
    }
    out.push_str("    case unrecognized(String)\n\n    public init(rawValue: String) {\n        switch rawValue {\n");
    for value in values {
        let _ = writeln!(out, "        case {value:?}: self = .{}", variant(value));
    }
    out.push_str("        default: self = .unrecognized(rawValue)\n        }\n    }\n\n    public var rawValue: String {\n        switch self {\n");
    for value in values {
        let _ = writeln!(out, "        case .{}: {value:?}", variant(value));
    }
    out.push_str("        case let .unrecognized(value): value\n        }\n    }\n\n    public init(from decoder: any Decoder) throws {\n        self.init(rawValue: try decoder.singleValueContainer().decode(String.self))\n    }\n\n    public func encode(to encoder: any Encoder) throws {\n        var container = encoder.singleValueContainer()\n        try container.encode(rawValue)\n    }\n}\n");
}

fn constant(field: &Field, items: &BTreeMap<String, Item>) -> Option<String> {
    let value = field.constant.as_ref()?;
    let mut ty = &field.ty;
    loop {
        match ty {
            Ty::Option(inner) => ty = inner,
            Ty::Named(name) => match items.get(name) {
                Some(Item::Enum(_) | Item::Reexport(_)) => {
                    return Some(format!("{name}(rawValue: {value})"));
                }
                Some(Item::Alias(inner)) => ty = inner,
                _ => break,
            },
            _ => break,
        }
    }
    Some(value.to_string())
}

fn structure(
    out: &mut String,
    name: &str,
    fields: &[Field],
    extra: bool,
    items: &BTreeMap<String, Item>,
) {
    let _ = writeln!(
        out,
        "\npublic struct {name}: Codable, CanaveralValueType {{"
    );
    for field in fields {
        let _ = writeln!(
            out,
            "    public var {}: {}",
            property(field),
            field_type(field)
        );
    }
    if extra {
        out.push_str("    public var extra: [String: CanaveralValue]\n");
    }
    let mut parameters = vec![];
    for field in fields {
        let fallback = if field.optional {
            " = nil".into()
        } else if let Some(constant) = constant(field, items) {
            format!(" = {constant}")
        } else {
            String::new()
        };
        parameters.push(format!(
            "{}: {}{fallback}",
            property(field),
            field_type(field)
        ));
    }
    if extra {
        parameters.push("extra: [String: CanaveralValue] = [:]".into());
    }
    let _ = writeln!(out, "\n    public init({}) {{", parameters.join(", "));
    for field in fields {
        let field = property(field);
        let _ = writeln!(out, "        self.{field} = {field}");
    }
    if extra {
        out.push_str("        self.extra = extra\n");
    }
    out.push_str("    }\n");
    if fields.is_empty() && !extra {
        out.push_str("}\n");
        return;
    }
    out.push_str("\n    public init(from decoder: any Decoder) throws {\n        let fields = try decoder.container(keyedBy: WireKey.self)\n");
    for field in fields {
        let key = format!("WireKey({:?})", field.wire);
        let property = property(field);
        let ty = swift_type(&field.ty);
        let read = if field.absent_or_null {
            format!(
                "fields.contains({key}) ? .some(try fields.decode({ty}.self, forKey: {key})) : nil"
            )
        } else {
            let decode = if field.optional {
                "decodeIfPresent"
            } else {
                "decode"
            };
            format!("try fields.{decode}({ty}.self, forKey: {key})")
        };
        let _ = writeln!(out, "        self.{property} = {read}");
        if let Some(constant) = constant(field, items) {
            let guard = if field.optional {
                format!("self.{property} == nil || self.{property} == {constant}")
            } else {
                format!("self.{property} == {constant}")
            };
            let _ = writeln!(
                out,
                "        guard {guard} else {{ throw fields.invalidConstant({key}) }}"
            );
        }
    }
    let keys = fields
        .iter()
        .map(|f| format!("{:?}", f.wire))
        .collect::<Vec<_>>()
        .join(", ");
    if extra {
        let _ = writeln!(
            out,
            "        self.extra = try fields.extras(excluding: [{keys}])"
        );
    }
    out.push_str("    }\n\n    public func encode(to encoder: any Encoder) throws {\n        var fields = encoder.container(keyedBy: WireKey.self)\n");
    if extra {
        let _ = writeln!(
            out,
            "        try fields.encodeExtras(extra, excluding: [{keys}])"
        );
    }
    for field in fields {
        let method = if field.optional {
            "encodeIfPresent"
        } else {
            "encode"
        };
        let _ = writeln!(
            out,
            "        try fields.{method}({}, forKey: WireKey({:?}))",
            property(field),
            field.wire
        );
    }
    out.push_str("    }\n}\n");
}

fn union(out: &mut String, name: &str, members: &[(String, Ty)]) {
    let _ = writeln!(
        out,
        "\npublic indirect enum {name}: Codable, CanaveralValueType {{"
    );
    for (label, ty) in members {
        let _ = writeln!(out, "    case {}({})", ident(&camel(label)), swift_type(ty));
    }
    out.push_str("    case unknown(CanaveralValue)\n\n    public init(from decoder: any Decoder) throws {\n        let raw = try CanaveralValue(from: decoder)\n        var fallback: Self?\n");
    for (label, ty) in members {
        let variant = ident(&camel(label));
        let ty = swift_type(ty);
        let _ = writeln!(out, "        if let decoded = try? {ty}(from: decoder) {{\n            let candidate = Self.{variant}(decoded)\n            if raw.matches(decoded) {{ self = candidate; return }}\n            if fallback == nil {{ fallback = candidate }}\n        }}");
    }
    out.push_str("        self = fallback ?? .unknown(raw)\n    }\n\n    public func encode(to encoder: any Encoder) throws {\n        switch self {\n");
    for (label, _) in members {
        let _ = writeln!(
            out,
            "        case let .{}(value): try value.encode(to: encoder)",
            ident(&camel(label))
        );
    }
    out.push_str(
        "        case let .unknown(value): try value.encode(to: encoder)\n        }\n    }\n}\n",
    );
}
