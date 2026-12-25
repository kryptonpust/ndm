//! NDM Mesh endpoints (`docs/mesh.md`): the person's other devices, their downloads, and
//! copying finished files from them.
//!
//! Who is in the group, and what this device allows the others, is for people: a `ui` or
//! `cli` token. An agent gets as far as its limits name devices ([`crate::agent`]).

use std::convert::Infallible;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::routing::{get, post, put};
use axum::{Extension, Json, Router};
use futures::Stream;
use futures::future::join_all;
use ndm_mesh::{Device, EventFrame, MeshError, RefusalCode, RemoteJob};
use ndm_proto::{
    API_VERSION, AnswerPairing, ApiError, DeviceJobs, DeviceList, DeviceLogEntry, DeviceSettings,
    ErrorCode, FetchFile, FetchView, Hello, JobAction, JobList, JobView, JoinDevices, PairingView,
    Resync, StartPairing, SubmitRequest, SubmitResponse, UpdateDevice, parse_event_id,
};
use ndm_store::ClientToken;
use ndm_types::{ClientScope, JobId};

use super::{ApiErr, ApiResult, ApiState, envelope_event, json_event, parse_id, require};
use crate::agent;
use crate::service::ServiceError;

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/devices", get(list_devices))
        .route(
            "/devices/settings",
            get(get_device_settings).put(put_device_settings),
        )
        .route("/devices/log", get(device_log))
        .route(
            "/devices/pair",
            get(get_pairing).post(start_pairing).delete(stop_pairing),
        )
        .route("/devices/pair/answer", post(answer_pairing))
        .route("/devices/join", post(join_devices))
        .route("/devices/leave", post(leave_devices))
        .route("/devices/jobs", get(all_jobs))
        .route("/devices/fetches", get(list_fetches))
        .route(
            "/devices/fetches/{fetch}",
            get(get_fetch).delete(stop_fetch),
        )
        .route("/devices/{id}", put(update_device).delete(remove_device))
        .route("/devices/{id}/jobs", get(device_jobs).post(submit_to))
        .route("/devices/{id}/jobs/{job}", get(device_job))
        .route("/devices/{id}/jobs/{job}/fetch", post(fetch_file))
        .route("/devices/{id}/jobs/{job}/{action}", post(control_job))
        .route("/devices/{id}/events", get(device_events))
}

const PEOPLE: &[ClientScope] = &[ClientScope::Ui, ClientScope::Cli];

impl From<MeshError> for ApiErr {
    fn from(e: MeshError) -> Self {
        use ErrorCode as C;
        use StatusCode as S;
        let (status, code) = match &e {
            MeshError::Input(_) => (S::BAD_REQUEST, C::BadRequest),
            MeshError::NotFound(_) => (S::NOT_FOUND, C::NotFound),
            MeshError::Refused(_) => (S::FORBIDDEN, C::Forbidden),
            MeshError::Off | MeshError::NoGroup | MeshError::Removed | MeshError::NotPaired => {
                (S::CONFLICT, C::Conflict)
            }
            MeshError::Remote { refusal, .. } => match refusal.code {
                RefusalCode::Forbidden => (S::FORBIDDEN, C::Forbidden),
                RefusalCode::NotFound => (S::NOT_FOUND, C::NotFound),
                RefusalCode::Conflict => (S::CONFLICT, C::Conflict),
                RefusalCode::BadRequest => (S::BAD_REQUEST, C::BadRequest),
                RefusalCode::Busy => (S::TOO_MANY_REQUESTS, C::Conflict),
                RefusalCode::Replay | RefusalCode::Internal => (S::BAD_GATEWAY, C::Internal),
            },
            // Trying again later may help.
            MeshError::Offline { .. } | MeshError::Network(_) => {
                (S::SERVICE_UNAVAILABLE, C::Internal)
            }
            MeshError::Protocol(_) | MeshError::Ended | MeshError::Crypto(_) => {
                (S::BAD_GATEWAY, C::Internal)
            }
            MeshError::Io(_) | MeshError::Store(_) => (S::INTERNAL_SERVER_ERROR, C::Internal),
        };
        ApiErr(status, code, e.to_string())
    }
}

/// Query of `GET /devices`.
#[derive(Debug, Default, serde::Deserialize, utoipa::IntoParams)]
pub(super) struct ListQuery {
    /// Ask every device how it is (default). `false` answers at once with what is known.
    probe: Option<bool>,
}

/// The person's devices, this one first. Empty until one is paired.
#[utoipa::path(get, path = "/devices", tag = "devices", security(("bearer" = [])),
    params(ListQuery),
    responses((status = 200, body = DeviceList), (status = 401, body = ApiError)))]
pub(super) async fn list_devices(
    State(st): State<ApiState>,
    Extension(me): Extension<ClientToken>,
    Query(q): Query<ListQuery>,
) -> ApiResult<DeviceList> {
    let limits = agent::limits_of(&me);
    if limits.is_some_and(|l| l.devices.is_empty()) {
        return Ok(Json(DeviceList::default()));
    }
    // Asked for while someone looks at the Devices page: a charger that was just plugged in
    // shows at once, not at the next look of the dispatcher.
    st.service.refresh_conditions().await;
    let mut l = st.mesh.list(q.probe.unwrap_or(true)).await?;
    if let Some(limits) = limits {
        l.devices.retain(|d| limits.devices.contains(&d.id));
    }
    Ok(Json(l))
}

/// What this device allows the others.
#[utoipa::path(get, path = "/devices/settings", tag = "devices", security(("bearer" = [])),
    responses((status = 200, body = DeviceSettings), (status = 403, body = ApiError)))]
pub(super) async fn get_device_settings(State(st): State<ApiState>) -> Json<DeviceSettings> {
    Json(st.mesh.settings())
}

/// Replace what this device allows the others.
#[utoipa::path(put, path = "/devices/settings", tag = "devices", security(("bearer" = [])),
    request_body = DeviceSettings,
    responses((status = 200, body = DeviceSettings), (status = 400, body = ApiError), (status = 403, body = ApiError)))]
pub(super) async fn put_device_settings(
    State(st): State<ApiState>,
    Extension(me): Extension<ClientToken>,
    Json(body): Json<DeviceSettings>,
) -> ApiResult<DeviceSettings> {
    require(&me, PEOPLE)?;
    Ok(Json(st.mesh.set_settings(body).await?))
}

/// Query of `GET /devices/log`.
#[derive(Debug, Default, serde::Deserialize, utoipa::IntoParams)]
pub(super) struct LogQuery {
    /// At most this many lines (default 100, at most 1000).
    limit: Option<u32>,
}

/// What other devices did, or tried to do, here; newest first.
#[utoipa::path(get, path = "/devices/log", tag = "devices", security(("bearer" = [])),
    params(LogQuery),
    responses((status = 200, body = Vec<DeviceLogEntry>), (status = 403, body = ApiError)))]
pub(super) async fn device_log(
    State(st): State<ApiState>,
    Query(q): Query<LogQuery>,
) -> ApiResult<Vec<DeviceLogEntry>> {
    Ok(Json(st.mesh.log(q.limit.unwrap_or(100).min(1000))?))
}

/// The pairing going on, or how the last one ended.
#[utoipa::path(get, path = "/devices/pair", tag = "devices", security(("bearer" = [])),
    responses((status = 200, body = PairingView), (status = 404, body = ApiError)))]
pub(super) async fn get_pairing(
    State(st): State<ApiState>,
    Extension(me): Extension<ClientToken>,
) -> ApiResult<PairingView> {
    // It contains the code.
    require(&me, PEOPLE)?;
    let p = st.mesh.pairing();
    Ok(Json(p.ok_or_else(|| {
        ServiceError::NotFound("no pairing is going on".into())
    })?))
}

/// Let one new device in: the answer has the code it needs, good for two minutes and once.
/// Follow with `GET /devices/pair`; when both devices show the same digits, approve.
#[utoipa::path(post, path = "/devices/pair", tag = "devices", security(("bearer" = [])),
    request_body = StartPairing,
    responses((status = 200, body = PairingView), (status = 403, body = ApiError), (status = 409, body = ApiError)))]
pub(super) async fn start_pairing(
    State(st): State<ApiState>,
    Extension(me): Extension<ClientToken>,
    Json(body): Json<StartPairing>,
) -> ApiResult<PairingView> {
    require(&me, PEOPLE)?;
    Ok(Json(st.mesh.start_pairing(body).await?))
}

/// Give up the pairing going on. Its code stops working.
#[utoipa::path(delete, path = "/devices/pair", tag = "devices", security(("bearer" = [])),
    responses((status = 204, description = "stopped"), (status = 403, body = ApiError)))]
pub(super) async fn stop_pairing(
    State(st): State<ApiState>,
    Extension(me): Extension<ClientToken>,
) -> Result<StatusCode, ApiErr> {
    require(&me, PEOPLE)?;
    st.mesh.stop_pairing().await;
    Ok(StatusCode::NO_CONTENT)
}

/// The person's word on whether both devices show the same digits.
#[utoipa::path(post, path = "/devices/pair/answer", tag = "devices", security(("bearer" = [])),
    request_body = AnswerPairing,
    responses((status = 204, description = "noted"), (status = 400, body = ApiError), (status = 403, body = ApiError)))]
pub(super) async fn answer_pairing(
    State(st): State<ApiState>,
    Extension(me): Extension<ClientToken>,
    Json(body): Json<AnswerPairing>,
) -> Result<StatusCode, ApiErr> {
    require(&me, PEOPLE)?;
    st.mesh.answer_pairing(body.approve)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Join the group of the device that shows this code. Follow with `GET /devices/pair`.
#[utoipa::path(post, path = "/devices/join", tag = "devices", security(("bearer" = [])),
    request_body = JoinDevices,
    responses((status = 200, body = PairingView), (status = 400, body = ApiError), (status = 403, body = ApiError)))]
pub(super) async fn join_devices(
    State(st): State<ApiState>,
    Extension(me): Extension<ClientToken>,
    Json(body): Json<JoinDevices>,
) -> ApiResult<PairingView> {
    require(&me, PEOPLE)?;
    Ok(Json(st.mesh.join(body).await?))
}

/// Take this device out of the group and forget the group and this device's keys.
#[utoipa::path(post, path = "/devices/leave", tag = "devices", security(("bearer" = [])),
    responses((status = 204, description = "left"), (status = 403, body = ApiError), (status = 409, body = ApiError)))]
pub(super) async fn leave_devices(
    State(st): State<ApiState>,
    Extension(me): Extension<ClientToken>,
) -> Result<StatusCode, ApiErr> {
    require(&me, PEOPLE)?;
    st.mesh.leave().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Change a device's name or role (this device must be an admin; any may rename itself).
#[utoipa::path(put, path = "/devices/{id}", tag = "devices", security(("bearer" = [])),
    params(("id" = String, Path, description = "device id or name")),
    request_body = UpdateDevice,
    responses((status = 200, body = DeviceList), (status = 403, body = ApiError), (status = 404, body = ApiError)))]
pub(super) async fn update_device(
    State(st): State<ApiState>,
    Extension(me): Extension<ClientToken>,
    Path(id): Path<String>,
    Json(body): Json<UpdateDevice>,
) -> ApiResult<DeviceList> {
    require(&me, PEOPLE)?;
    st.mesh.update(st.mesh.resolve(&id)?.id(), &body)?;
    Ok(Json(st.mesh.list(false).await?))
}

/// Take a device out of the group, for good: all devices refuse its keys from the moment
/// they hear of it.
#[utoipa::path(delete, path = "/devices/{id}", tag = "devices", security(("bearer" = [])),
    params(("id" = String, Path, description = "device id or name")),
    responses((status = 204, description = "removed"), (status = 403, body = ApiError), (status = 404, body = ApiError)))]
pub(super) async fn remove_device(
    State(st): State<ApiState>,
    Extension(me): Extension<ClientToken>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiErr> {
    require(&me, PEOPLE)?;
    st.mesh.remove(st.mesh.resolve(&id)?.id()).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The downloads of all devices, this one first. A device that cannot be asked is there
/// with the reason.
#[utoipa::path(get, path = "/devices/jobs", tag = "devices", security(("bearer" = [])),
    responses((status = 200, body = Vec<DeviceJobs>), (status = 403, body = ApiError)))]
pub(super) async fn all_jobs(State(st): State<ApiState>) -> ApiResult<Vec<DeviceJobs>> {
    let own = ndm_mesh::Host::jobs(&st.service)
        .await
        .map_err(|r| ServiceError::Internal(r.message))?;
    let known = st.mesh.list(false).await?.devices;
    let this = known.into_iter().find(|d| d.this);
    let mut all = vec![DeviceJobs {
        device: this.as_ref().map(|d| d.id.clone()).unwrap_or_default(),
        name: this.map_or_else(|| "this device".into(), |d| d.name),
        this: true,
        error: None,
        jobs: own.jobs,
    }];
    let others = st.mesh.members();
    let asked = others.iter().map(|d| async {
        let r = st.mesh.jobs(d.id()).await;
        DeviceJobs {
            device: d.id().to_string(),
            name: d.name.clone(),
            this: false,
            error: r.as_ref().err().map(ToString::to_string),
            jobs: r.map(|l| l.jobs).unwrap_or_default(),
        }
    });
    all.extend(join_all(asked).await);
    Ok(Json(all))
}

/// The downloads of another device.
#[utoipa::path(get, path = "/devices/{id}/jobs", tag = "devices", security(("bearer" = [])),
    params(("id" = String, Path, description = "device id or name")),
    responses((status = 200, body = JobList), (status = 404, body = ApiError), (status = 503, body = ApiError)))]
pub(super) async fn device_jobs(
    State(st): State<ApiState>,
    Extension(me): Extension<ClientToken>,
    Path(id): Path<String>,
) -> ApiResult<JobList> {
    let d = st.mesh.resolve(&id)?;
    let mut l = st.mesh.jobs(d.id()).await?;
    if me.scope == ClientScope::Agent {
        let (store, device) = (st.service.store(), d.id().to_string());
        let mut own = Vec::new();
        for j in l.jobs {
            if store.mesh_job(&me.id, &device, j.id)?.is_some() {
                own.push(j);
            }
        }
        l.jobs = own;
    }
    Ok(Json(l))
}

/// Start a download on another device. The destination must be a relative folder: it is a
/// subfolder of the folder that device keeps for this. Idempotent like `POST /jobs`;
/// schedules and conditions are not passed on.
#[utoipa::path(post, path = "/devices/{id}/jobs", tag = "devices", security(("bearer" = [])),
    params(("id" = String, Path, description = "device id or name")),
    request_body = SubmitRequest,
    responses((status = 201, description = "a new job was created", body = SubmitResponse),
              (status = 200, description = "an existing job was returned", body = SubmitResponse),
              (status = 400, body = ApiError), (status = 403, body = ApiError), (status = 503, body = ApiError)))]
pub(super) async fn submit_to(
    State(st): State<ApiState>,
    Extension(me): Extension<ClientToken>,
    Path(id): Path<String>,
    Json(mut body): Json<SubmitRequest>,
) -> Result<(StatusCode, Json<SubmitResponse>), ApiErr> {
    if body.automation.as_ref().is_some_and(|a| !a.is_empty()) {
        return Err(ServiceError::BadRequest(
            "schedules and conditions cannot be given for another device yet".into(),
        )
        .into());
    }
    if let Some(limits) = agent::limits_of(&me) {
        agent::check_source(&me.name, limits, &body.request)
            .map_err(|m| ApiErr(StatusCode::FORBIDDEN, ErrorCode::Forbidden, m))?;
        agent::apply(limits, &mut body.request);
    }
    let d = st.mesh.resolve(&id)?;
    not_this(&st, &d)?;
    let job = RemoteJob::from_request(&body.request, body.force)?;
    let r = st.mesh.submit(d.id(), job).await?;
    if me.scope == ClientScope::Agent {
        let store = st.service.store();
        store.link_mesh_job(&me.id, &d.id().to_string(), r.job.id, r.created)?;
        if r.created {
            store.log(None, "agent", &format!("{} on {}", me.name, d.name))?;
        }
    }
    let status = if r.created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(r)))
}

fn not_this(st: &ApiState, d: &Device) -> Result<(), ApiErr> {
    if st.mesh.this_device() == Some(d.id()) {
        return Err(ServiceError::BadRequest(format!("{} is this device", d.name)).into());
    }
    Ok(())
}

/// One download of another device.
#[utoipa::path(get, path = "/devices/{id}/jobs/{job}", tag = "devices", security(("bearer" = [])),
    params(("id" = String, Path, description = "device id or name"), ("job" = String, Path, description = "job id")),
    responses((status = 200, body = JobView), (status = 404, body = ApiError), (status = 503, body = ApiError)))]
pub(super) async fn device_job(
    State(st): State<ApiState>,
    Path((id, job)): Path<(String, String)>,
) -> ApiResult<JobView> {
    let d = st.mesh.resolve(&id)?;
    Ok(Json(st.mesh.job(d.id(), parse_id(&job)?).await?))
}

/// Pause, resume or cancel a download on another device (`action`: `pause`, `resume`, `cancel`).
#[utoipa::path(post, path = "/devices/{id}/jobs/{job}/{action}", tag = "devices", security(("bearer" = [])),
    params(("id" = String, Path, description = "device id or name"), ("job" = String, Path, description = "job id"),
           ("action" = String, Path, description = "`pause`, `resume` or `cancel`")),
    responses((status = 200, body = JobView), (status = 404, body = ApiError), (status = 409, body = ApiError), (status = 503, body = ApiError)))]
pub(super) async fn control_job(
    State(st): State<ApiState>,
    Extension(me): Extension<ClientToken>,
    Path((id, job, action)): Path<(String, String, String)>,
) -> ApiResult<JobView> {
    let action = [JobAction::Pause, JobAction::Resume, JobAction::Cancel]
        .into_iter()
        .find(|a| a.as_str() == action)
        .ok_or_else(|| ServiceError::NotFound(format!("{action:?} is not an action")))?;
    let (d, job): (_, JobId) = (st.mesh.resolve(&id)?, parse_id(&job)?);
    if action == JobAction::Resume
        && let Some(limits) = agent::limits_of(&me)
    {
        // The limits may be tighter now than when it was started.
        let v = st.mesh.job(d.id(), job).await?;
        agent::check_source(&me.name, limits, &v.request)
            .and_then(|()| {
                let size = match &v.torrent {
                    Some(t) => Some(t.selected_size()),
                    None => v.resolved.as_ref().and_then(|r| r.size),
                };
                let started_with = v.request.policy.max_file_bytes;
                agent::check_remote_size(&me.name, limits, started_with, size)
            })
            .map_err(|m| ApiErr(StatusCode::FORBIDDEN, ErrorCode::Forbidden, m))?;
    }
    Ok(Json(st.mesh.control(d.id(), job, action).await?))
}

/// Copy the file of a finished download from another device into a folder here. Answers at
/// once; follow with `GET /devices/fetches/{fetch}`. Asking again continues a copy that broke off.
#[utoipa::path(post, path = "/devices/{id}/jobs/{job}/fetch", tag = "devices", security(("bearer" = [])),
    params(("id" = String, Path, description = "device id or name"), ("job" = String, Path, description = "job id")),
    request_body = FetchFile,
    responses((status = 200, body = FetchView), (status = 400, body = ApiError), (status = 403, body = ApiError)))]
pub(super) async fn fetch_file(
    State(st): State<ApiState>,
    Extension(me): Extension<ClientToken>,
    Path((id, job)): Path<(String, String)>,
    Json(body): Json<FetchFile>,
) -> ApiResult<FetchView> {
    require(&me, PEOPLE)?;
    let d = st.mesh.resolve(&id)?;
    not_this(&st, &d)?;
    let dir = std::path::Path::new(&body.directory);
    Ok(Json(st.mesh.fetch(d.id(), parse_id(&job)?, dir)?))
}

fn no_fetch(id: &str) -> ApiErr {
    ServiceError::NotFound(format!("there is no copy {id}")).into()
}

/// The copies from other devices since the daemon started, newest first.
#[utoipa::path(get, path = "/devices/fetches", tag = "devices", security(("bearer" = [])),
    responses((status = 200, body = Vec<FetchView>), (status = 403, body = ApiError)))]
pub(super) async fn list_fetches(State(st): State<ApiState>) -> Json<Vec<FetchView>> {
    Json(st.mesh.fetches())
}

/// How a copy is doing.
#[utoipa::path(get, path = "/devices/fetches/{fetch}", tag = "devices", security(("bearer" = [])),
    params(("fetch" = String, Path, description = "id of the copy")),
    responses((status = 200, body = FetchView), (status = 404, body = ApiError)))]
pub(super) async fn get_fetch(
    State(st): State<ApiState>,
    Path(id): Path<String>,
) -> ApiResult<FetchView> {
    Ok(Json(st.mesh.fetch_state(&id).ok_or_else(|| no_fetch(&id))?))
}

/// Stop a copy. What is there is kept, and used when the same file is asked for again.
#[utoipa::path(delete, path = "/devices/fetches/{fetch}", tag = "devices", security(("bearer" = [])),
    params(("fetch" = String, Path, description = "id of the copy")),
    responses((status = 204, description = "stopped"), (status = 404, body = ApiError)))]
pub(super) async fn stop_fetch(
    State(st): State<ApiState>,
    Extension(me): Extension<ClientToken>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiErr> {
    require(&me, PEOPLE)?;
    if st.mesh.stop_fetch(&id) {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(no_fetch(&id))
    }
}

/// Like `GET /events`, for the downloads of another device: the same messages, with that
/// device's run and numbers in the ids. The stream ends when the device can no longer be
/// reached; connect again with `Last-Event-ID`.
#[utoipa::path(get, path = "/devices/{id}/events", tag = "devices", security(("bearer" = [])),
    params(("id" = String, Path, description = "device id or name"),
           ("Last-Event-ID" = Option<String>, Header, description = "`<epoch>:<seq>` of the last event received")),
    responses((status = 200, description = "text/event-stream of EventEnvelope (data)",
        content_type = "text/event-stream", body = ndm_proto::EventEnvelope),
        (status = 404, body = ApiError), (status = 503, body = ApiError)))]
pub(super) async fn device_events(
    State(st): State<ApiState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Sse<impl Stream<Item = Result<SseEvent, Infallible>>>, ApiErr> {
    let last = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(parse_event_id);
    let d = st.mesh.resolve(&id)?;
    let mut events = st.mesh.job_events(d.id(), last).await?;
    let stop = st.stop.clone();
    let stream = async_stream::stream! {
        loop {
            let next = tokio::select! {
                () = stop.cancelled() => break,
                n = events.next() => n,
            };
            yield Ok(match next {
                Ok(Some(EventFrame::Start { epoch, seq })) => {
                    let hello = Hello { epoch, seq, api_version: API_VERSION };
                    json_event("hello", None, &hello)
                }
                Ok(Some(EventFrame::Resync { reason })) => {
                    json_event("resync", None, &Resync { reason })
                }
                Ok(Some(EventFrame::Event { event })) => envelope_event(&event),
                Ok(Some(EventFrame::Ping)) => continue,
                Ok(None) | Err(_) => break,
            });
        }
    };
    let keep_alive = KeepAlive::new().interval(std::time::Duration::from_secs(15));
    Ok(Sse::new(stream).keep_alive(keep_alive))
}
