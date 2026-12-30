use jiff::civil::Time;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct WeeklyTemplate {
    pub id: i64,
    pub name: String,
    pub revision: String,
    pub slots: Vec<TemplateSlot>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct TemplateSlot {
    /// Monday is 1, Sunday is 7, in the channel's broadcast week.
    pub weekday: i8,
    pub title: String,
    pub minutes: u16,
    pub fixed_start: Option<Time>,
    pub selector: TemplateSelector,
    #[serde(default)]
    pub shuffle: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum TemplateSelector {
    Series { id: i64 },
    Category { id: i64 },
    Folder { path: String },
    Search { query: String },
}
