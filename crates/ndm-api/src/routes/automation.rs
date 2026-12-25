//! Automation endpoints: download windows, default conditions, watch folders,
//! a job's schedule, and "start now".
//!
//! Reading is open to every token. Changing windows, defaults and watch folders
//! (standing configuration that makes the daemon read a folder or throttle
//! itself) needs a `ui` or `cli` token; a browser or agent token may only
//! attach a schedule to the downloads it adds.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post, put};
use axum::{Extension, Json, Router};
use ndm_proto::{ApiError, AutomationView, JobView};
use ndm_store::ClientToken;
use ndm_types::ClientScope;
use ndm_types::automation::{
    ConditionDefaults, JobAutomation, NewWatchFolder, NewWindow, WatchFolder, WindowDef,
};

use super::{ApiErr, ApiResult, ApiState, parse_id, require};

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/automation", get(get_automation))
        .route("/automation/defaults", put(put_defaults))
        .route("/automation/windows", post(add_window))
        .route("/automation/windows/{id}", delete(remove_window))
        .route("/automation/watch", post(add_watch))
        .route("/automation/watch/{id}", delete(remove_watch))
        .route("/jobs/{id}/automation", put(put_job_automation))
        .route("/jobs/{id}/start-now", post(start_now))
}

const CONFIGURE: &[ClientScope] = &[ClientScope::Ui, ClientScope::Cli];

fn parse_row(id: &str) -> Result<i64, ApiErr> {
    id.parse().map_err(|_| {
        ApiErr(
            StatusCode::BAD_REQUEST,
            ndm_proto::ErrorCode::BadRequest,
            format!("{id:?} is not a number"),
        )
    })
}

/// Download windows, default conditions, watch folders and what the daemon sees right now.
#[utoipa::path(get, path = "/automation", tag = "automation", security(("bearer" = [])),
    responses((status = 200, body = AutomationView), (status = 401, body = ApiError)))]
pub(super) async fn get_automation(State(st): State<ApiState>) -> ApiResult<AutomationView> {
    Ok(Json(st.service.automation()?))
}

/// Replace the conditions new downloads get when their request names none.
#[utoipa::path(put, path = "/automation/defaults", tag = "automation", security(("bearer" = [])),
    request_body = ConditionDefaults,
    responses((status = 200, body = ConditionDefaults), (status = 403, body = ApiError)))]
pub(super) async fn put_defaults(
    State(st): State<ApiState>,
    Extension(me): Extension<ClientToken>,
    Json(body): Json<ConditionDefaults>,
) -> ApiResult<ConditionDefaults> {
    require(&me, CONFIGURE)?;
    Ok(Json(st.service.set_condition_defaults(body)?))
}

/// Add a download window: days, start and end (local time; an end at or before
/// the start runs into the next day) and an optional speed cap while it is open.
#[utoipa::path(post, path = "/automation/windows", tag = "automation", security(("bearer" = [])),
    request_body = NewWindow,
    responses((status = 201, body = WindowDef), (status = 400, body = ApiError), (status = 403, body = ApiError)))]
pub(super) async fn add_window(
    State(st): State<ApiState>,
    Extension(me): Extension<ClientToken>,
    Json(body): Json<NewWindow>,
) -> Result<(StatusCode, Json<WindowDef>), ApiErr> {
    require(&me, CONFIGURE)?;
    Ok((StatusCode::CREATED, Json(st.service.add_window(body)?)))
}

/// Remove a download window.
#[utoipa::path(delete, path = "/automation/windows/{id}", tag = "automation", security(("bearer" = [])),
    params(("id" = i64, Path, description = "window id")),
    responses((status = 204, description = "removed"), (status = 404, body = ApiError), (status = 403, body = ApiError)))]
pub(super) async fn remove_window(
    State(st): State<ApiState>,
    Extension(me): Extension<ClientToken>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiErr> {
    require(&me, CONFIGURE)?;
    st.service.remove_window(parse_row(&id)?)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Watch a folder: `.torrent` files and link files (`.ndmlink`, `.url`, `.txt`)
/// dropped there become downloads once, and are moved to a `done` subfolder.
#[utoipa::path(post, path = "/automation/watch", tag = "automation", security(("bearer" = [])),
    request_body = NewWatchFolder,
    responses((status = 201, body = WatchFolder), (status = 400, body = ApiError),
              (status = 409, body = ApiError), (status = 403, body = ApiError)))]
pub(super) async fn add_watch(
    State(st): State<ApiState>,
    Extension(me): Extension<ClientToken>,
    Json(body): Json<NewWatchFolder>,
) -> Result<(StatusCode, Json<WatchFolder>), ApiErr> {
    require(&me, CONFIGURE)?;
    Ok((
        StatusCode::CREATED,
        Json(st.service.add_watch_folder(body)?),
    ))
}

/// Stop watching a folder.
#[utoipa::path(delete, path = "/automation/watch/{id}", tag = "automation", security(("bearer" = [])),
    params(("id" = i64, Path, description = "watch folder id")),
    responses((status = 204, description = "removed"), (status = 404, body = ApiError), (status = 403, body = ApiError)))]
pub(super) async fn remove_watch(
    State(st): State<ApiState>,
    Extension(me): Extension<ClientToken>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiErr> {
    require(&me, CONFIGURE)?;
    st.service.remove_watch_folder(parse_row(&id)?)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Replace a job's schedule and conditions (an empty body removes them). The
/// job's earlier "start now" no longer applies.
#[utoipa::path(put, path = "/jobs/{id}/automation", tag = "automation", security(("bearer" = [])),
    params(("id" = String, Path, description = "job id")),
    request_body = JobAutomation,
    responses((status = 200, body = JobView), (status = 400, body = ApiError),
              (status = 404, body = ApiError), (status = 409, body = ApiError)))]
pub(super) async fn put_job_automation(
    State(st): State<ApiState>,
    Path(id): Path<String>,
    Json(body): Json<JobAutomation>,
) -> ApiResult<JobView> {
    Ok(Json(st.service.set_job_automation(parse_id(&id)?, body)?))
}

/// Run the job now, whatever its schedule, window and conditions say.
#[utoipa::path(post, path = "/jobs/{id}/start-now", tag = "automation", security(("bearer" = [])),
    params(("id" = String, Path, description = "job id")),
    responses((status = 200, body = JobView), (status = 404, body = ApiError), (status = 409, body = ApiError)))]
pub(super) async fn start_now(
    State(st): State<ApiState>,
    Path(id): Path<String>,
) -> ApiResult<JobView> {
    Ok(Json(st.service.start_now(parse_id(&id)?)?))
}
