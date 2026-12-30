//! JSON Schema to columns, for the events a server offers, and back, for the ones we do.

use serde_json::{Map, Value, json};
use switchboard_dialect::ast::{ColumnDef, Name};
use switchboard_dialect::catalog::{Column, Version};
use switchboard_dialect::is_name;
use switchboard_dialect::types::{Scalar, Type};

/// A column for each property of `schema` that can be one. They're nullable even where the
/// schema requires them: the schema is a promise about new events, and the log also holds
/// old ones. A property that can't be a column is still in the stored payload.
pub fn columns(schema: &Value) -> Vec<ColumnDef> {
    let properties = schema["properties"].as_object().into_iter().flatten();
    let columns = properties.filter(|(name, _)| is_column(name));
    columns
        .map(|(name, schema)| ColumnDef {
            name: Name::from(name.as_str()),
            ty: ty(schema),
            not_null: false,
            check: None,
        })
        .collect()
}

/// Whether the dialect can name `name`, and the layer doesn't keep it for itself.
fn is_column(name: &str) -> bool {
    !name.starts_with('_') && is_name(name)
}

/// `JSONB` holds whatever has no closer type: objects, unions, references.
fn ty(schema: &Value) -> Type {
    let scalar = |schema| match ty(schema) {
        Type::Text => Some(Scalar::Text),
        Type::BigInt => Some(Scalar::BigInt),
        Type::Double => Some(Scalar::Double),
        Type::Boolean => Some(Scalar::Boolean),
        _ => None,
    };
    let schema = not_null(schema);
    match type_name(schema) {
        Some("string") => Type::Text,
        Some("integer") => Type::BigInt,
        Some("number") => Type::Double,
        Some("boolean") => Type::Boolean,
        // Arrays can't hold NULL.
        Some("array") if type_name(&schema["items"]).is_some() => {
            scalar(&schema["items"]).map_or(Type::Jsonb, Type::Array)
        }
        _ => Type::Jsonb,
    }
}

/// The one type `schema` allows, if it's a plain name.
fn type_name(schema: &Value) -> Option<&str> {
    match &schema["type"] {
        Value::String(name) => Some(name),
        Value::Array(names) => match &names[..] {
            [Value::String(name), Value::String(null)]
            | [Value::String(null), Value::String(name)]
                if null == "null" =>
            {
                Some(name)
            }
            _ => None,
        },
        _ => None,
    }
}

/// `anyOf: [x, null]` is a nullable `x`.
fn not_null(schema: &Value) -> &Value {
    let options = schema["anyOf"].as_array().map(Vec::as_slice);
    match options {
        Some([one, null] | [null, one]) if null["type"] == "null" => one,
        _ => schema,
    }
}

/// The JSON Schema of an event's columns.
pub fn payload(version: &Version) -> Value {
    let properties = version.columns.iter();
    // A time is spelled as in SQL, which isn't JSON Schema's `date-time`.
    let properties = properties.map(|column| {
        let property = match column.ty {
            Type::Timestamptz => property(Type::Text),
            ty => property(ty),
        };
        (column.name.clone(), property)
    });
    let required = version.columns.iter().filter(|column| column.not_null);
    let required: Vec<&str> = required.map(|column| column.name.as_str()).collect();
    let mut schema = json!({
        "type": "object",
        "properties": properties.collect::<Map<_, _>>(),
    });
    if !required.is_empty() {
        schema["required"] = required.into();
    }
    schema
}

/// The columns a subscription's arguments can name.
pub fn filterable(version: &Version) -> impl Iterator<Item = &Column> {
    let columns = version.columns.iter();
    columns.filter(|column| column.ty.is_ordered() && column.ty != Type::Interval)
}

/// The argument that holds a condition. No column's name starts with `_`.
pub const WHERE: &str = "_where";

/// The JSON Schema of a subscription's arguments: a column and the value it has to equal, or
/// a condition.
pub fn arguments(version: &Version) -> Value {
    let condition = json!({
        "type": "string",
        "description": "A condition over the columns, as after WHERE in the SQL dialect.",
    });
    let columns = filterable(version).map(|column| (column.name.clone(), property(column.ty)));
    let properties = columns.chain([(WHERE.to_owned(), condition)]);
    json!({
        "type": "object",
        "properties": properties.collect::<Map<_, _>>(),
        "additionalProperties": false,
    })
}

fn property(ty: Type) -> Value {
    match ty {
        Type::Text | Type::Interval => json!({ "type": "string" }),
        Type::Int | Type::BigInt => json!({ "type": "integer" }),
        Type::Double => json!({ "type": "number" }),
        Type::Boolean => json!({ "type": "boolean" }),
        Type::Timestamptz => json!({ "type": "string", "format": "date-time" }),
        Type::Jsonb => json!({}),
        Type::Array(item) => json!({ "type": "array", "items": property(item.into()) }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schemas_become_columns() {
        let schema = json!({
            "type": "object",
            "required": ["id"],
            "properties": {
                "id": { "type": "string" },
                "count": { "type": "integer" },
                "ratio": { "type": ["null", "number"] },
                "open": { "anyOf": [{ "type": "boolean" }, { "type": "null" }] },
                "labels": { "type": "array", "items": { "type": "string" } },
                "rows": { "type": "array", "items": { "type": "object" } },
                "either": { "type": ["string", "integer"] },
                "author": { "type": "object" },
                "_private": { "type": "string" },
                "": { "type": "string" },
                "createdAt": { "type": "string", "format": "date-time" },
            },
        });
        let columns: Vec<(String, String)> = columns(&schema)
            .into_iter()
            .map(|column| (column.name.value, column.ty.to_string()))
            .collect();
        let columns: Vec<(&str, &str)> = columns.iter().map(|(n, t)| (&**n, &**t)).collect();
        assert_eq!(
            columns,
            [
                ("id", "TEXT"),
                ("count", "BIGINT"),
                ("ratio", "DOUBLE PRECISION"),
                ("open", "BOOLEAN"),
                ("labels", "TEXT[]"),
                ("rows", "JSONB"),
                ("either", "JSONB"),
                ("author", "JSONB"),
                ("createdAt", "TEXT"),
            ]
        );
    }

    #[test]
    fn a_schema_can_say_nothing() {
        assert!(columns(&json!({ "type": "object" })).is_empty());
        assert!(columns(&json!(true)).is_empty());
    }
}
