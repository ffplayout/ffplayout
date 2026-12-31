//! Explicit export boundary. New persistent tables must be added deliberately.
pub(super) const MEDIA_CATALOG_TABLES: [&str; 10] = [
    "media_sources",
    "media_files",
    "media_attributes",
    "media_file_attributes",
    "media_attribute_types",
    "media_attribute_entries",
    "media_file_attribute_entries",
    "config_media",
    "media_series",
    "media_categories",
];

pub(super) const TABLES: &[&str] = &[
    "config_global",
    "auth_roles",
    "channels",
    "auth_user",
    "auth_user_channels",
    "config",
    "config_general",
    "config_mail",
    "config_notification",
    "config_logging",
    "config_processing",
    "config_audio",
    "config_playlist",
    "config_storage",
    "config_text_presets",
    "config_task",
    "config_source",
    "config_live_input",
    "config_output",
    "config_output_audio",
    "config_recording",
    "config_graphics_state",
    "config_graphics",
    "config_graphics_schedule",
    MEDIA_CATALOG_TABLES[0],
    MEDIA_CATALOG_TABLES[8],
    MEDIA_CATALOG_TABLES[9],
    MEDIA_CATALOG_TABLES[1],
    MEDIA_CATALOG_TABLES[2],
    MEDIA_CATALOG_TABLES[3],
    MEDIA_CATALOG_TABLES[4],
    MEDIA_CATALOG_TABLES[5],
    MEDIA_CATALOG_TABLES[6],
    MEDIA_CATALOG_TABLES[7],
    "media_archive",
    "playlists",
    "schedule_templates",
    "playout_airings",
    "playlist_blocks",
    "playlist_items",
];

pub(super) fn omitted(table: &str, column: &str) -> bool {
    matches!(
        (table, column),
        ("config_global", "secret")
            | ("channels", "last_date" | "time_shift")
            | ("auth_user", "access_version")
    )
}
