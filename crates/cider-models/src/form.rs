//! The forms an answer can be asked for in.

use serde::{Serialize, Serializer};

/// The form an answer takes. A model writes the fields in the order they stand
/// in here.
///
/// # Wire format
/// A JSON schema that allows nothing else. It keeps its order only on the
/// direct way into a text: a [`serde_json::Value`] sorts the fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnswerForm {
    Text {
        most_chars: Option<u32>,
    },
    /// One of these texts.
    OneOf(Vec<String>),
    List {
        each: Box<Self>,
        most: u32,
    },
    /// An object with all of these fields, each name once.
    Fields(Vec<(String, Self)>),
}

impl Serialize for AnswerForm {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::Text { most_chars } => Typed::String {
                max_length: *most_chars,
            }
            .serialize(serializer),
            Self::OneOf(texts) => Choice { texts }.serialize(serializer),
            Self::List { each, most } => Typed::Array {
                max_items: *most,
                items: each,
            }
            .serialize(serializer),
            Self::Fields(fields) => Typed::Object {
                properties: fields,
                required: fields.iter().map(|(name, _form)| name.as_str()).collect(),
                additional_properties: false,
            }
            .serialize(serializer),
        }
    }
}

#[derive(Serialize)]
struct Choice<'form> {
    #[serde(rename = "enum")]
    texts: &'form [String],
}

// A schema that names its type.
#[derive(Serialize)]
#[serde(
    tag = "type",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
enum Typed<'form> {
    String {
        #[serde(skip_serializing_if = "Option::is_none")]
        max_length: Option<u32>,
    },
    Array {
        max_items: u32,
        items: &'form AnswerForm,
    },
    Object {
        #[serde(serialize_with = "in_order")]
        properties: &'form [(String, AnswerForm)],
        required: Vec<&'form str>,
        additional_properties: bool,
    },
}

fn in_order<S>(fields: &[(String, AnswerForm)], serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    serializer.collect_map(fields.iter().map(|(name, form)| (name, form)))
}

#[cfg(test)]
mod test {
    use super::AnswerForm;

    const TEXT: AnswerForm = AnswerForm::Text { most_chars: None };

    #[test]
    fn a_form_is_written_as_a_schema_that_allows_nothing_else() {
        for (form, schema) in [
            (TEXT, r#"{"type":"string"}"#),
            (
                AnswerForm::Text {
                    most_chars: Some(90),
                },
                r#"{"type":"string","maxLength":90}"#,
            ),
            (
                AnswerForm::OneOf(vec!["Tom".to_owned(), "Mara".to_owned()]),
                r#"{"enum":["Tom","Mara"]}"#,
            ),
            (
                AnswerForm::List {
                    each: Box::new(TEXT),
                    most: 20,
                },
                r#"{"type":"array","maxItems":20,"items":{"type":"string"}}"#,
            ),
            (
                AnswerForm::Fields(vec![("to".to_owned(), TEXT), ("one".to_owned(), TEXT)]),
                r#"{"type":"object","properties":{"to":{"type":"string"},"one":{"type":"string"}},"required":["to","one"],"additionalProperties":false}"#,
            ),
        ] {
            assert_eq!(
                schema,
                serde_json::to_string(&form).expect("a form serializes"),
                "the schema of {form:?}",
            );
        }
    }
}
