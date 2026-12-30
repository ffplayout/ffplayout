use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Serialize)]
pub struct MediaFileSummary {
    pub id: i64,
    pub name: String,
    pub filename: String,
    pub folder: String,
    pub duration_ms: Option<i64>,
    pub thumbnail: Option<String>,
    pub validation_issues: Option<Vec<String>>,
}

#[derive(Serialize)]
pub struct MediaFileDetail {
    #[serde(flatten)]
    pub summary: MediaFileSummary,
    pub description: String,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub size_bytes: Option<i64>,
    pub created_at: Option<i64>,
    pub file_hash: String,
    pub metadata: Value,
    pub attributes: Vec<MediaValue>,
    pub entries: Vec<MediaEntry>,
}

#[derive(Serialize)]
pub struct MediaAttribute {
    pub id: i64,
    pub name: String,
    pub key: String,
    pub input_type: String,
}

#[derive(Serialize)]
pub struct MediaAttributeType {
    pub id: i64,
    pub name: String,
    pub key: String,
}

#[derive(Deserialize, Serialize)]
pub struct MediaTypeField {
    pub key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub options: Option<Value>,
}

#[derive(Serialize)]
pub struct MediaValue {
    #[serde(flatten)]
    pub attribute: MediaAttribute,
    pub value: Value,
}

#[derive(Serialize)]
pub struct MediaEntry {
    pub id: i64,
    pub definition: MediaAttributeType,
    pub values: Value,
}

#[derive(Serialize)]
pub struct MediaAttributes {
    pub fields: Vec<MediaAttribute>,
    pub types: Vec<MediaAttributeType>,
}

#[derive(Serialize)]
pub struct MediaFieldDetail {
    #[serde(flatten)]
    pub definition: MediaAttribute,
    pub options: Value,
}
