use std::{collections::HashSet, sync::LazyLock};

use axum::{
    extract::Request,
    response::{IntoResponse, Response},
};
use log::{error, warn};

// Embedded frontend assets are only compiled into release builds.
#[cfg(all(debug_assertions, feature = "embed_frontend"))]
use include_dir as _;

pub mod api;
pub mod db;
pub mod file;
pub mod middleware;
pub mod moq;
pub mod player;
pub mod sse;
pub mod utils;

#[cfg(test)]
pub(crate) mod test_support;

#[cfg(all(not(debug_assertions), feature = "embed_frontend"))]
pub mod serve;

use crate::db::storage;

use api::auth;
use db::models::{Role, UserMeta};
use utils::{args_parse::Args, errors::ServiceError};

#[cfg(not(test))]
use utils::args_parse::parse_args;

#[cfg(not(test))]
pub static ARGS: LazyLock<Args> = LazyLock::new(parse_args);

// Unit tests must not interpret libtest filters and flags as application options.
#[cfg(test)]
pub static ARGS: LazyLock<Args> = LazyLock::new(Args::default);

#[macro_export]
macro_rules! vec_strings {
    ($($str:expr),* $(,)?) => {{
        vec![$($str.to_string()),*]
    }};
}

#[allow(clippy::result_large_err)]
pub async fn extract(req: &mut Request) -> Result<HashSet<Role>, Response> {
    let Some(auth) = req.headers().get("authorization") else {
        req.extensions_mut().insert(UserMeta::new(-1, vec![]));
        return Ok(HashSet::from([Role::Guest]));
    };

    let Some((scheme, token)) = auth
        .to_str()
        .ok()
        .and_then(|value| value.trim().split_once(' '))
    else {
        warn!("Malformed or invalid authorization header");
        return Err(ServiceError::Unauthorized("Unauthorized".to_string()).into_response());
    };

    if !scheme.eq_ignore_ascii_case("bearer") {
        warn!("Unsupported authorization scheme: {scheme}");
        return Err(ServiceError::Unauthorized("Unauthorized".to_string()).into_response());
    }

    let Some(pool) = req.extensions().get::<storage::Pool>() else {
        return Err(axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response());
    };

    match auth::decode_jwt(pool, token).await {
        Ok(claims) => {
            let mut authorities = HashSet::with_capacity(1);
            authorities.insert(claims.role.clone());

            req.extensions_mut()
                .insert(UserMeta::new(claims.id, claims.channels));

            Ok(authorities)
        }
        Err(e) => {
            error!("JWT decode error: {e:?}");
            Err(ServiceError::Unauthorized("Unauthorized".to_string()).into_response())
        }
    }
}
