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
