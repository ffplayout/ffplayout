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
    pub validation_status: String,
    pub missing_since: Option<i64>,
    pub series_id: Option<i64>,
    pub category_id: Option<i64>,
    pub season: Option<i64>,
    pub episode: Option<i64>,
}

#[derive(Serialize)]
pub struct MediaFileDetail {
    #[serde(flatten)]
    pub summary: MediaFileSummary,
    pub sprite_vtt: Option<String>,
    pub description: String,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub size_bytes: Option<i64>,
    pub created_at: Option<i64>,
    pub modified_at: Option<i64>,
    pub updated_at: Option<i64>,
    pub file_hash: String,
    pub metadata: Value,
    pub attributes: Vec<MediaValue>,
    pub entries: Vec<MediaEntry>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct CatalogFilters {
    pub offset: i64,
    pub search: String,
    pub series_id: Option<i64>,
    pub source_id: Option<i64>,
    pub category_id: Option<i64>,
    pub folder: Option<String>,
    pub entry_id: Option<i64>,
    pub attribute_id: Option<i64>,
    pub attribute_value: Option<String>,
    pub min_duration_ms: Option<i64>,
    pub max_duration_ms: Option<i64>,
    pub available: Option<bool>,
    pub archived: bool,
    pub validation_status: Option<String>,
    pub duplicates: bool,
    pub episode_order: bool,
}

#[derive(Deserialize, Serialize)]
pub struct MediaCategoryEdit {
    pub name: String,
    pub ui_color: String,
}

#[derive(Serialize)]
pub struct MediaCategory {
    pub id: i64,
    #[serde(flatten)]
    pub details: MediaCategoryEdit,
}

#[derive(Serialize)]
pub struct MediaSource {
    pub id: i64,
    pub name: String,
    pub path: String,
    pub file_count: i64,
}

#[derive(Serialize)]
pub struct MediaSeries {
    pub id: i64,
    pub name: String,
    pub description: String,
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
