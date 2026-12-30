use anyhow::{Result, ensure};

use crate::db::{
    models::media_catalog::{MediaCategory, MediaCategoryEdit},
    storage::{self, Pool},
};

pub(crate) async fn list_categories(
    pool: &Pool,
    channel: i32,
) -> storage::Result<Vec<MediaCategory>> {
    let rows: Vec<(i64, String, String)> = storage::query_as(
        "SELECT id, name, ui_color FROM media_categories WHERE channel_id = ?1 ORDER BY name, id",
    )
    .bind(channel)
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|(id, name, ui_color)| MediaCategory {
            id,
            details: MediaCategoryEdit { name, ui_color },
        })
        .collect())
}

pub(crate) async fn save_category(
    pool: &Pool,
    channel: i32,
    id: Option<i64>,
    edit: MediaCategoryEdit,
) -> Result<Option<i64>> {
    let name = edit.name.trim();
    let color = edit.ui_color.as_bytes();

    ensure!(
        !name.is_empty() && name.chars().count() <= 150,
        "Invalid category name"
    );
    ensure!(
        color.len() == 7 && color[0] == b'#' && color[1..].iter().all(u8::is_ascii_hexdigit),
        "Expected a category color in #RRGGBB format"
    );

    let query = if let Some(id) = id {
        storage::query_scalar(
            "UPDATE media_categories SET name = ?1, ui_color = ?2
             WHERE channel_id = ?3 AND id = ?4 RETURNING id",
        )
        .bind(name)
        .bind(&edit.ui_color)
        .bind(channel)
        .bind(id)
    } else {
        storage::query_scalar(
            "INSERT INTO media_categories (name, ui_color, channel_id) VALUES (?1, ?2, ?3) RETURNING id",
        )
        .bind(name)
        .bind(&edit.ui_color)
        .bind(channel)
    };

    Ok(query.fetch_optional(pool).await?)
}

pub(crate) async fn delete_category(pool: &Pool, channel: i32, id: i64) -> storage::Result<bool> {
    let result = storage::query("DELETE FROM media_categories WHERE channel_id = ?1 AND id = ?2")
        .bind(channel)
        .bind(id)
        .execute(pool)
        .await?;

    Ok(result.rows_affected() != 0)
}
