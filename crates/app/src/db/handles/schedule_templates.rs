use uuid::Uuid;

use crate::{
    db::{
        models::schedule_templates::{TemplateSelector, TemplateSlot, WeeklyTemplate},
        storage::{self, Json, Pool},
    },
    utils::errors::ServiceError,
};

fn conflict() -> ServiceError {
    ServiceError::Conflict("This template changed. Reload it before saving.".into())
}

pub(crate) fn validate(name: &str, slots: &[TemplateSlot]) -> Result<(), ServiceError> {
    use crate::db::handles::media_catalog::valid_relative_path;

    if name.trim().is_empty() || name.chars().count() > 150 {
        return Err(ServiceError::BadRequest("Invalid template name".into()));
    }

    for slot in slots {
        let valid_selector = match &slot.selector {
            TemplateSelector::Series { id } | TemplateSelector::Category { id } => *id > 0,
            TemplateSelector::Folder { path } => path == "." || valid_relative_path(path),
            TemplateSelector::Search { query } => {
                !query.trim().is_empty() && query.chars().count() <= 256
            }
        };

        if !(1..=7).contains(&slot.weekday)
            || !(1..=1440).contains(&slot.minutes)
            || slot.title.trim().is_empty()
            || !valid_selector
        {
            return Err(ServiceError::BadRequest("Invalid template slot".into()));
        }
    }

    Ok(())
}

pub(crate) async fn list(pool: &Pool, channel: i32) -> storage::Result<Vec<WeeklyTemplate>> {
    let rows: Vec<(i64, String, String, Json<Vec<TemplateSlot>>)> = storage::query_as(
        "SELECT id, name, revision, slots FROM schedule_templates WHERE channel_id = ?1 ORDER BY name, id",
    )
    .bind(channel)
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|(id, name, revision, Json(slots))| WeeklyTemplate {
            id,
            name,
            revision,
            slots,
        })
        .collect())
}

pub(crate) async fn save(
    pool: &Pool,
    channel: i32,
    template: WeeklyTemplate,
) -> Result<WeeklyTemplate, ServiceError> {
    validate(&template.name, &template.slots)?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;

    for slot in &template.slots {
        let selected = match slot.selector {
            TemplateSelector::Series { id } => Some(("media_series", id)),
            TemplateSelector::Category { id } => Some(("media_categories", id)),
            _ => None,
        };

        if let Some((table, id)) = selected {
            let sql =
                format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE id = ?1 AND channel_id = ?2)");
            let found: bool = storage::query_scalar(&sql)
                .bind(id)
                .bind(channel)
                .fetch_one(&mut *tx)
                .await?;

            if !found {
                return Err(ServiceError::BadRequest(
                    "Unknown series or category for this channel".into(),
                ));
            }
        }
    }

    let revision = Uuid::new_v4().to_string();
    let name = template.name.trim().to_owned();
    let id = if template.id == 0 {
        storage::query_scalar(
            "INSERT INTO schedule_templates (channel_id, name, revision, slots)
             VALUES (?1, ?2, ?3, ?4) RETURNING id",
        )
        .bind(channel)
        .bind(&name)
        .bind(&revision)
        .bind(Json(&template.slots))
        .fetch_one(&mut *tx)
        .await?
    } else {
        storage::query_scalar(
            "UPDATE schedule_templates SET name = ?1, revision = ?2, slots = ?3
             WHERE channel_id = ?4 AND id = ?5 AND revision = ?6 RETURNING id",
        )
        .bind(&name)
        .bind(&revision)
        .bind(Json(&template.slots))
        .bind(channel)
        .bind(template.id)
        .bind(&template.revision)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(conflict)?
    };

    tx.commit().await?;

    Ok(WeeklyTemplate {
        id,
        name,
        revision,
        slots: template.slots,
    })
}

pub(crate) async fn delete(
    pool: &Pool,
    channel: i32,
    id: i64,
    revision: &str,
) -> Result<(), ServiceError> {
    let result = storage::query(
        "DELETE FROM schedule_templates WHERE channel_id = ?1 AND id = ?2 AND revision = ?3",
    )
    .bind(channel)
    .bind(id)
    .bind(revision)
    .execute(pool)
    .await?;

    if result.rows_affected() != 1 {
        return Err(conflict());
    }

    Ok(())
}
