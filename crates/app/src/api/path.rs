use axum::{
    Extension, Router,
    extract::DefaultBodyLimit,
    routing::{delete, get, patch, post, put},
};

use crate::{
    api::{auth, routes::*, state::AppState},
    file::MAX_UPLOAD_REQUEST_SIZE,
    sse,
};

fn auth_routes() -> Router<AppState> {
    Router::new()
        .route("/login", post(auth::login))
        .route("/logout", post(auth::logout))
        .route("/refresh", post(auth::refresh))
        .route("/verify", post(auth::verify))
}

pub fn routes_with_permissions(
    permissions: crate::utils::host_config::Permissions,
) -> Router<AppState> {
    server_routes()
        .layer(Extension(permissions))
        .layer(Extension(crate::utils::host_config::Uploads::default()))
}

pub fn routes() -> Router<AppState> {
    routes_with_permissions(Default::default())
}

pub fn server_routes() -> Router<AppState> {
    let routes = Router::new()
        .route(
            "/api/moq/capabilities",
            get(|| async { axum::Json(serde_json::json!({"available": true})) }),
        )
        // Liveness probe for load balancers, containers and monitoring. It is
        // unauthenticated and therefore reports nothing about the channels.
        .route(
            "/api/health",
            get(|| async { axum::Json(serde_json::json!({"status": "ok"})) }),
        )
        .nest("/auth", auth_routes())
        .nest(
            "/api",
            Router::new()
                .merge(sse::routes::api_routes())
                .route("/channel/{id}", get(get_channel).patch(patch_channel))
                .route("/channel", post(add_channel))
                .route("/channel/{id}", delete(remove_channel))
                .route("/channels", get(get_all_channels))
                .route("/global", get(get_global).put(update_global))
                .route(
                    "/graphics/{id}",
                    get(graphics_status).post(graphics_command),
                )
                .route("/control/{id}/text", post(send_text_message))
                .route("/control/{id}/playout", post(control_playout))
                .route("/control/{id}/audio", put(update_audio_effects))
                .route("/control/{id}/ingest", put(select_live_input))
                .route("/control/{id}/media/current", get(media_current))
                .route("/control/{id}/process", post(process_control))
                .route(
                    "/file/{id}/catalog-import",
                    get(latest_catalog_import).post(start_catalog_import),
                )
                .route(
                    "/file/{id}/catalog-import/active",
                    get(active_catalog_import),
                )
                .route(
                    "/file/{id}/catalog-import/{job}",
                    get(catalog_import_events).delete(cancel_catalog_import),
                )
                .route("/file/{id}/catalog", get(catalog_files))
                .route("/file/{id}/catalog/{file}/usage", get(catalog_file_usage))
                .route(
                    "/file/{id}/catalog/bulk-attribute",
                    put(update_catalog_files_attribute),
                )
                .route(
                    "/file/{id}/catalog-categories",
                    get(catalog_categories).post(create_catalog_category),
                )
                .route(
                    "/file/{id}/catalog-categories/{category}",
                    put(update_catalog_category).delete(delete_catalog_category),
                )
                .route(
                    "/schedule/{id}/templates",
                    get(weekly_templates).put(save_weekly_template),
                )
                .route(
                    "/schedule/{id}/templates/{template}",
                    delete(delete_weekly_template),
                )
                .route("/schedule/{id}/recent-media", get(schedule_recent_media))
                .route("/schedule/{id}/preview", post(preview_weekly_template))
                .route("/file/{id}/catalog-sources", get(catalog_sources))
                .route(
                    "/file/{id}/catalog-sources/{source}",
                    put(update_catalog_source),
                )
                .route("/file/{id}/catalog-series/map", post(map_catalog_series))
                .route(
                    "/file/{id}/catalog/{file}/filename-rules",
                    post(reapply_catalog_filename_rules),
                )
                .route(
                    "/file/{id}/catalog-entries/{kind}",
                    get(catalog_entries).post(create_catalog_entry),
                )
                .route(
                    "/file/{id}/catalog-entries/{kind}/{entry}",
                    put(update_catalog_entry).delete(delete_catalog_entry),
                )
                .route(
                    "/file/{id}/catalog-series",
                    get(catalog_series).post(create_catalog_series),
                )
                .route(
                    "/file/{id}/catalog-series/{series}",
                    put(update_catalog_series).delete(delete_catalog_series),
                )
                .route(
                    "/file/{id}/catalog/{file}",
                    get(catalog_file_detail)
                        .put(update_catalog_file)
                        .delete(delete_catalog_file),
                )
                .route(
                    "/file/{id}/catalog-excluded-folders",
                    get(catalog_excluded_folders).put(update_catalog_excluded_folders),
                )
                .route(
                    "/file/{id}/catalog-filename-rules",
                    get(catalog_filename_rules).put(update_catalog_filename_rules),
                )
                .route(
                    "/file/{id}/catalog-attributes/fields",
                    post(create_catalog_attribute),
                )
                .route(
                    "/file/{id}/catalog-attributes/types",
                    post(create_catalog_attribute_type),
                )
                .route("/file/{id}/catalog-attributes", get(catalog_attributes))
                .route(
                    "/file/{id}/catalog-attributes/fields/{attribute}",
                    get(catalog_attribute_detail)
                        .put(update_catalog_attribute)
                        .delete(delete_catalog_attribute),
                )
                .route(
                    "/file/{id}/catalog-attributes/types/{attribute}",
                    get(catalog_attribute_type_detail)
                        .put(update_catalog_attribute_type)
                        .delete(delete_catalog_attribute_type),
                )
                .route("/file/{id}/browse", post(file_browser))
                .route("/file/{id}/browse-selection", post(browse_selection))
                .route("/file/{id}/media-info", post(selection_media_info))
                .route("/file/{id}/create-folder", post(add_dir))
                .route("/file/{id}/rename", post(move_rename))
                .route("/file/{id}/remove", post(remove))
                .route(
                    "/file/{id}/upload",
                    get(upload_status)
                        .put(upload_file)
                        .layer(DefaultBodyLimit::max(MAX_UPLOAD_REQUEST_SIZE)),
                )
                .route("/file/{id}/import", put(import_playlist))
                .route("/file/{id}/access-token", post(create_file_access_token))
                .route("/log/{id}", get(get_log))
                .route("/playlist/{id}", get(get_playlist))
                .route("/playlist/{id}", post(save_playlist))
                .route("/playlist/{id}/generate/{date}", post(gen_playlist))
                .route("/playlist/{id}/{date}", delete(del_playlist))
                .route(
                    "/playout/config/{id}",
                    get(get_playout_config).put(update_playout_config),
                )
                .route("/playout/config/{id}/audio", patch(update_playout_audio))
                .route("/playout/outputs/{id}", get(get_playout_outputs))
                .route(
                    "/playout/outputs/{id}/{output}/retry",
                    post(retry_playout_output),
                )
                .route("/playout/codecs/{id}", get(get_playout_codecs))
                .route("/playout/inputs/{id}/{backend}", get(get_capture_inputs))
                .route("/text/fonts", get(get_font_families))
                .route("/presets/{id}", get(get_presets))
                .route(
                    "/presets/{channel}/{id}",
                    put(update_preset).delete(delete_preset),
                )
                .route("/presets/{id}", post(add_preset))
                .route("/program/{id}", get(get_program))
                .route("/setup", get(get_setup_status).post(complete_setup))
                .route("/system/{id}", get(get_system_stat))
                .route("/permissions", get(get_permissions))
                .route("/user", get(get_user))
                .route(
                    "/user/{id}",
                    get(get_by_name).put(update_user).delete(remove_user),
                )
                .route("/user", post(add_user))
                .route("/users", get(get_users)),
        )
        .nest("/data", sse::routes::data_routes())
        .route("/file/{id}/{*filename}", get(get_file))
        .merge(epg_routes())
        .route("/public/{id}/{public}/{*file_stem}", get(get_public));

    routes.merge(crate::moq::routes())
}
