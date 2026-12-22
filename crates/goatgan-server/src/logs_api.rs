//! `/api/admin/logs`: the server's and the update's logs for the console
//! (docs/architecture.md, 10.6).

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use crate::admin_api::ApiError;
use crate::authz;
use crate::http::AppState;
use crate::logs::{self, Whole};
use crate::ops;
use crate::permissions::Permission;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/admin/logs", get(list))
        .route("/api/admin/logs/{name}", get(show))
}

#[derive(Serialize, utoipa::ToSchema)]
pub(crate) struct Logs {
    logs: Vec<logs::Log>,
}

#[derive(Deserialize, utoipa::IntoParams)]
pub(crate) struct ShowQuery {
    /// Answer the whole log as a file instead of its end as JSON.
    #[serde(default)]
    download: bool,
}

/// Logs name users, addresses and folders, so only an administrator reads them.
async fn reader(st: &AppState, headers: &HeaderMap) -> Result<(), Response> {
    let who = authz::permitted(&st.svc, headers, Permission::SystemRead).await?;
    authz::need(who.is_admin(), "the admin role and scope")
}

/// The logs there are: the server's, newest first, then the last update's.
/// Needs the `admin` role and scope.
#[utoipa::path(
    get, path = "/api/admin/logs", tag = "server",
    responses((status = 200, body = Logs)),
)]
pub(crate) async fn list(
    State(st): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    reader(&st, &headers).await?;
    let data = st.svc.site().map(|s| s.data_dir.clone());
    let logs = tokio::task::spawn_blocking(move || logs::list(data.as_deref()))
        .await
        .map_err(anyhow::Error::from)?;
    Ok(Json(Logs { logs }).into_response())
}

/// The end of one log (512 KiB), or with `download` all of it.
/// Needs the `admin` role and scope.
#[utoipa::path(
    get, path = "/api/admin/logs/{name}", tag = "server",
    params(("name" = String, Path, description = "A name from the list"), ShowQuery),
    responses(
        (status = 200, body = logs::Text),
        (status = 404, response = crate::openapi::NotFound),
    ),
)]
pub(crate) async fn show(
    State(st): State<AppState>,
    Path(name): Path<String>,
    Query(q): Query<ShowQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    reader(&st, &headers).await?;
    let data = st.svc.site().map(|s| s.data_dir.clone());
    let missing = || ops::not_found("no such log");
    if !q.download {
        let text = tokio::task::spawn_blocking(move || {
            logs::find(data.as_deref(), &name)
                .map(|l| l.tail())
                .transpose()
        })
        .await
        .map_err(anyhow::Error::from)?
        .map_err(anyhow::Error::from)?
        .ok_or_else(missing)?;
        return Ok(Json(text).into_response());
    }
    let (name, whole) = tokio::task::spawn_blocking(move || {
        logs::find(data.as_deref(), &name)
            .map(|l| l.whole().map(|w| (l.name, w)))
            .transpose()
    })
    .await
    .map_err(anyhow::Error::from)?
    .map_err(anyhow::Error::from)?
    .ok_or_else(missing)?;
    let body = match whole {
        Whole::Bytes(b) => Body::from(b),
        Whole::File(f) => Body::from_stream(tokio_util::io::ReaderStream::with_capacity(
            tokio::fs::File::from_std(f),
            1 << 16,
        )),
    };
    // `goatgan.log.2026-01-31` and `recent` open as text once saved.
    let file = match name.as_str() {
        logs::RECENT => "goatgan-recent.log".to_string(),
        n if n.ends_with(".log") => n.to_string(),
        n => format!("{n}.log"),
    };
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{file}\""),
            ),
            (header::CACHE_CONTROL, "no-store".to_string()),
        ],
        body,
    )
        .into_response())
}
