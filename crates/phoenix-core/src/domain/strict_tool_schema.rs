use serde_json::{json, Map, Value};

/// A strict function schema has a closed object at the root. Each declared
/// property is required, with null representing an optional argument.
pub struct StrictObject(Vec<(&'static str, Field)>);

pub enum Field {
    Text(&'static str),
    NonemptyText(&'static str),
    Uuid(&'static str),
    StringEnum(&'static [&'static str]),
    Integer {
        description: &'static str,
        minimum: i64,
        maximum: Option<i64>,
    },
    Nullable(Box<Field>),
    Choice(Vec<StrictObject>),
}

impl StrictObject {
    #[must_use]
    pub fn new(fields: impl IntoIterator<Item = (&'static str, Field)>) -> Self {
        Self(fields.into_iter().collect())
    }

    #[must_use]
    pub fn into_schema(self) -> Value {
        let properties: Map<String, Value> = self
            .0
            .into_iter()
            .map(|(name, field)| (name.into(), field.into_schema()))
            .collect();
        let required: Vec<_> = properties.keys().collect();
        json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false
        })
    }
}

impl Field {
    #[must_use]
    pub fn nullable(self) -> Self {
        Self::Nullable(Box::new(self))
    }

    fn into_schema(self) -> Value {
        match self {
            Self::Text(description) => json!({"type": "string", "description": description}),
            Self::NonemptyText(description) => {
                json!({"type": "string", "minLength": 1, "description": description})
            }
            Self::Uuid(description) => {
                json!({"type": "string", "format": "uuid", "description": description})
            }
            Self::StringEnum(values) => json!({"type": "string", "enum": values}),
            Self::Integer {
                description,
                minimum,
                maximum,
            } => {
                let mut schema =
                    json!({"type": "integer", "description": description, "minimum": minimum});
                if let Some(maximum) = maximum {
                    schema["maximum"] = json!(maximum);
                }
                schema
            }
            Self::Nullable(field) => json!({"anyOf": [field.into_schema(), {"type": "null"}]}),
            Self::Choice(variants) => json!({
                "anyOf": variants.into_iter().map(StrictObject::into_schema).collect::<Vec<_>>()
            }),
        }
    }
}

/// JSON Schema keywords the `OpenAI` Responses API does not implement for
/// strict-mode function tool schemas. Using one anywhere in a tool's
/// `input_schema()` fails every turn on Codex/Responses models with
/// `invalid_json_schema: ... Unimplemented keys: [...]`. Compiled from
/// `OpenAI`'s documented strict-schema subset plus the production failure
/// this list was built to catch (`uniqueItems`).
#[cfg(any(test, feature = "test-support"))]
const UNSUPPORTED_STRICT_KEYWORDS: &[&str] = &[
    "if",
    "then",
    "else",
    "not",
    "allOf",
    "dependentRequired",
    "dependentSchemas",
    "uniqueItems",
    "patternProperties",
    "propertyNames",
    "contains",
    "minContains",
    "maxContains",
    "unevaluatedProperties",
    "unevaluatedItems",
    "minProperties",
    "maxProperties",
];

/// Schema-composition keywords that are fine nested (e.g. a `Nullable` or
/// `Choice` field's `anyOf`) but invalid as the shape of a whole function
/// tool schema, which the Responses API requires to be a top-level object.
#[cfg(any(test, feature = "test-support"))]
const UNSUPPORTED_STRICT_ROOT_KEYWORDS: &[&str] = &["anyOf", "oneOf", "enum", "const"];

/// Assert a tool's `input_schema()` is free of keywords `OpenAI` Responses
/// strict mode does not implement. Panics with the tool name and offending
/// keyword on violation, so a catalog regression test can run this over
/// every tool definition.
///
/// Behind `test-support` so every tool-catalog crate (notably `phoenix-ide`,
/// which owns the Coordinator and ordinary conversation tool registries) can
/// run this check in its own tests without duplicating the keyword list.
///
/// # Panics
///
/// Panics if `schema` uses a Responses strict-mode unimplemented keyword, or
/// isn't a top-level object schema.
#[cfg(any(test, feature = "test-support"))]
pub fn assert_strict_schema_compatible(tool_name: &str, schema: &Value) {
    assert_eq!(
        schema["type"], "object",
        "{tool_name}: a Responses strict function schema must be a top-level object"
    );
    for keyword in UNSUPPORTED_STRICT_ROOT_KEYWORDS {
        assert!(
            schema.get(*keyword).is_none(),
            "{tool_name}: root schema uses unsupported Responses composition {keyword}: {schema}"
        );
    }
    assert_no_unimplemented_strict_keywords(tool_name, schema);
}

#[cfg(any(test, feature = "test-support"))]
fn assert_no_unimplemented_strict_keywords(tool_name: &str, schema: &Value) {
    for keyword in UNSUPPORTED_STRICT_KEYWORDS {
        assert!(
            schema.get(*keyword).is_none(),
            "{tool_name}: uses Responses strict-mode unimplemented keyword {keyword}: {schema}"
        );
    }
    for map in ["properties", "$defs", "definitions"] {
        if let Some(children) = schema[map].as_object() {
            for child in children.values() {
                assert_no_unimplemented_strict_keywords(tool_name, child);
            }
        }
    }
    for union in ["anyOf", "oneOf"] {
        if let Some(children) = schema[union].as_array() {
            for child in children {
                assert_no_unimplemented_strict_keywords(tool_name, child);
            }
        }
    }
    for field in ["items", "additionalProperties"] {
        if let Some(child) = schema.get(field) {
            assert_no_unimplemented_strict_keywords(tool_name, child);
        }
    }
}
