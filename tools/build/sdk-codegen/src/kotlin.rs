use std::{collections::BTreeMap, fmt::Write as _};

use serde_json::Value;

use crate::swift::camel;
use crate::types::{pascal, Field, Item, Ty};

pub(crate) const HEADER: &str = include_str!("kotlin_preamble.kt");

pub(crate) fn secret_alias(schema: Option<&Value>) -> bool {
    schema.is_some_and(|s| {
        s["writeOnly"] == true
            || s["format"] == "password"
            || s["pattern"]
                .as_str()
                .is_some_and(|p| p.starts_with("^cnv_"))
    })
}

pub(crate) fn model(
    out: &mut String,
    name: &str,
    item: &Item,
    schemas: &serde_json::Map<String, Value>,
    items: &BTreeMap<String, Item>,
) {
    match item {
        Item::Enum(values) => string_enum(out, name, values),
        Item::Reexport(_) => {
            let values = schemas
                .get(name)
                .and_then(|schema| schema["enum"].as_array())
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>();
            string_enum(out, name, &values);
        }
        Item::Alias(ty) => {
            let ty = match name {
                "Timestamp" => "Instant".into(),
                _ if matches!(ty, Ty::String) && secret_alias(schemas.get(name)) => {
                    "CanaveralSecret".into()
                }
                _ => kotlin_type(ty),
            };
            let _ = writeln!(out, "\ntypealias {name} = {ty}");
        }
        Item::Struct { fields, extra } => structure(out, name, fields, *extra, schemas, items),
        Item::Union(members) => {
            let _ = writeln!(out, "\nsealed class {name} : ContractValue() {{");
            for (label, ty) in members {
                let ty = match ty {
                    Ty::Named(name) => format!("org.canaveral.sdk.{name}"),
                    ty => kotlin_type(ty),
                };
                let _ = writeln!(out, "    data class {label}(val value: {ty}) : {name}() {{ override fun toWire() = wire(value) }}");
            }
            out.push_str("    data class Unrecognized(val value: CanaveralValue) : ");
            let _ = writeln!(out, "{name}() {{ override fun toWire() = value }}");
            let _ = writeln!(out, "    internal companion object {{\n        fun fromWire(value: JsonElement): {name} {{\n            var fallback: {name}? = null");
            for (label, ty) in members {
                let decode = read(ty, "value", schemas, items);
                let _ = writeln!(out, "            runCatching {{ {label}({decode}) }}.getOrNull()?.let {{\n                if (it.toWire() == value) return it\n                if (fallback == null) fallback = it\n            }}");
            }
            out.push_str(
                "            return fallback ?: Unrecognized(value)\n        }\n    }\n}\n",
            );
        }
    }
}

pub(crate) fn string_enum(out: &mut String, name: &str, values: &[String]) {
    let _ = writeln!(
        out,
        "\nsealed class {name}(val rawValue: String) : ContractValue() {{"
    );
    for value in values {
        let _ = writeln!(out, "    data object {} : {name}({value:?})", pascal(value));
    }
    let _ = writeln!(
        out,
        "    data class Unrecognized(val value: String) : {name}(value)"
    );
    out.push_str("    override fun toWire() = JsonPrimitive(rawValue)\n\n    companion object {\n");
    let _ = writeln!(
        out,
        "        fun fromRawValue(value: String): {name} = when (value) {{"
    );
    for value in values {
        let _ = writeln!(out, "            {value:?} -> {}", pascal(value));
    }
    out.push_str("            else -> Unrecognized(value)\n        }\n");
    let _ = writeln!(out, "        internal fun fromWire(value: JsonElement): {name} = fromRawValue(value.jsonPrimitive.content)\n    }}\n}}");
}

fn kotlin_type(ty: &Ty) -> String {
    match ty {
        Ty::Named(name) => name.clone(),
        Ty::String => "String".into(),
        Ty::Uuid => "UUID".into(),
        Ty::U64 => "ULong".into(),
        Ty::I64 => "Long".into(),
        Ty::F64 => "Double".into(),
        Ty::Bool => "Boolean".into(),
        Ty::Unit => "Unit".into(),
        Ty::Value => "CanaveralValue".into(),
        Ty::Option(inner) => format!("{}?", kotlin_type(inner)),
        Ty::Vec(inner) => format!("List<{}>", kotlin_type(inner)),
        Ty::Map(inner) => format!("Map<String, {}>", kotlin_type(inner)),
    }
}

fn read(
    ty: &Ty,
    value: &str,
    schemas: &serde_json::Map<String, Value>,
    items: &BTreeMap<String, Item>,
) -> String {
    let nested = |inner| read(inner, "element", schemas, items);
    match ty {
        Ty::Named(name) => match items.get(name) {
            Some(Item::Alias(_)) if name == "Timestamp" => {
                format!("Instant.ofEpochSecond({value}.jsonPrimitive.long)")
            }
            Some(Item::Alias(Ty::String)) if secret_alias(schemas.get(name)) => {
                format!("CanaveralSecret({value}.jsonPrimitive.content)")
            }
            Some(Item::Alias(inner)) => read(inner, value, schemas, items),
            _ => format!("org.canaveral.sdk.{name}.fromWire({value})"),
        },
        Ty::String => format!("readString({value})"),
        Ty::Uuid => format!("UUID.fromString({value}.jsonPrimitive.content)"),
        Ty::U64 => format!("{value}.jsonPrimitive.content.toULong()"),
        Ty::I64 => format!("{value}.jsonPrimitive.long"),
        Ty::F64 => format!("{value}.jsonPrimitive.double"),
        Ty::Bool => format!("{value}.jsonPrimitive.boolean"),
        Ty::Unit => format!("requireNull({value})"),
        Ty::Value => value.to_owned(),
        Ty::Option(inner) => format!("{value}.unlessNull {{ element -> {} }}", nested(inner)),
        Ty::Vec(inner) => format!("{value}.jsonArray.map {{ element -> {} }}", nested(inner)),
        Ty::Map(inner) => format!(
            "{value}.jsonObject.mapValues {{ (_, element) -> {} }}",
            nested(inner)
        ),
    }
}

pub(crate) fn named_reader(
    name: &str,
    value: &str,
    schemas: &serde_json::Map<String, Value>,
    items: &BTreeMap<String, Item>,
) -> String {
    read(&Ty::Named(name.to_owned()), value, schemas, items)
}

fn field_type(field: &Field) -> String {
    if field.absent_or_null {
        // Kotlin has one level of nullability; carry presence separately.
        return format!(
            "FieldPresence<{}>",
            kotlin_type(&field.ty).trim_end_matches('?')
        );
    }
    let ty = kotlin_type(&field.ty);
    if field.optional {
        format!("{ty}?")
    } else {
        ty
    }
}

fn structure(
    out: &mut String,
    name: &str,
    fields: &[Field],
    extra: bool,
    schemas: &serde_json::Map<String, Value>,
    items: &BTreeMap<String, Item>,
) {
    let data = if fields.is_empty() && !extra {
        ""
    } else {
        "data "
    };
    let _ = writeln!(out, "\n{data}class {name}(");
    for field in fields {
        let ty = field_type(field);
        let default = if field.absent_or_null {
            " = FieldPresence.Absent"
        } else if field.optional {
            " = null"
        } else {
            ""
        };
        let _ = writeln!(out, "    val `{}`: {ty}{default},", camel(&field.wire));
    }
    if extra {
        out.push_str("    val extra: Map<String, CanaveralValue> = emptyMap(),\n");
    }
    let _ = writeln!(
        out,
        ") : ContractValue() {{\n    override fun toWire() = buildJsonObject {{"
    );
    if extra {
        out.push_str("        extra.forEach { (key, value) -> put(key, value) }\n");
    }
    for field in fields {
        let wire = &field.wire;
        let name = camel(wire);
        let _ = writeln!(
            out,
            "        putField({wire:?}, `{name}`, {})",
            field.optional
        );
    }
    let raw = if fields.is_empty() && !extra {
        "val _ = value.jsonObject"
    } else {
        "val fields = value.jsonObject"
    };
    let _ = writeln!(out, "    }}\n    internal companion object {{\n        fun fromWire(value: JsonElement): {name} {{");
    let _ = writeln!(
        out,
        "            {}",
        if raw.starts_with("val _") {
            "value.jsonObject"
        } else {
            raw
        }
    );
    for field in fields {
        if let Some(constant) = &field.constant {
            let wire = &field.wire;
            let json = constant.to_string();
            let guard = if field.optional {
                format!("fields[{wire:?}] == null || ")
            } else {
                String::new()
            };
            let _ = writeln!(
                out,
                "            require({guard}fields[{wire:?}] == constant({json:?}))"
            );
        }
    }
    let _ = writeln!(out, "            return {name}(");
    for field in fields {
        let wire = &field.wire;
        let name = camel(wire);
        let decode = read(&field.ty, "element", schemas, items);
        let expression = if field.absent_or_null {
            format!("fields[{wire:?}]?.let {{ element -> FieldPresence.Present({decode}) }} ?: FieldPresence.Absent")
        } else if field.optional {
            format!("fields[{wire:?}]?.let {{ element -> {decode} }}")
        } else {
            let access = format!("fields.getValue({wire:?})");
            read(&field.ty, &access, schemas, items)
        };
        let _ = writeln!(out, "                `{name}` = {expression},");
    }
    if extra {
        let keys = fields
            .iter()
            .map(|f| format!("{:?}", f.wire))
            .collect::<Vec<_>>()
            .join(", ");
        let _ = writeln!(
            out,
            "                extra = fields.filterKeys {{ it !in setOf({keys}) }},"
        );
    }
    out.push_str("            )\n        }\n    }\n}\n");
}
