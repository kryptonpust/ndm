//! The HTTP side: routes, auth middleware, SSE, OpenAPI.

use std::convert::Infallible;
use std::io;
use std::time::Duration;

use axum::extract::{DefaultBodyLimit, MatchedPath, Path, Query, RawPathParams, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Extension, Json, Router};
use futures::Stream;
use ndm_proto::transport::{BoxIo, LocalListener};
use ndm_proto::{
    API_VERSION, ApiError, ApiErrorDetail, CreateToken, CreatedToken, DeleteMode, DeleteOutcome,
    ErrorCode, Event, EventEnvelope, Hello, InspectRequest, InspectVideoRequest, JobList, JobView,
    PlayEarly, PlayLink, PlayRequest, Resync, SelectFiles, SetLimits, Settings, SubmitRequest,
    SubmitResponse, TokenInfo, VersionInfo, parse_event_id,
};
use ndm_store::ClientToken;
use ndm_types::torrent::TorrentInfo;
use ndm_types::{AgentLimits, ClientScope, JobId};
use tokio::sync::broadcast::error::RecvError;
use tokio_util::sync::CancellationToken;
use utoipa::{Modify, OpenApi};

mod automation;
mod devices;

use crate::agent::{self, Need};
use crate::auth;
use crate::service::{JobService, ServiceError};

/// Largest request body accepted (a job request with cookies is a few KiB; a
/// `.torrent` file travels base64-encoded inside one and can reach a few MiB).
const MAX_BODY: usize = 16 << 20;

/// Shared state of the router.
#[derive(Clone)]
pub struct ApiState {
    /// The queue and store.
    pub service: JobService,
    /// The person's other devices.
    pub mesh: ndm_mesh::Mesh,
    /// Answer of `GET /version`.
    pub version: VersionInfo,
    /// Cancelled when the server stops: ends the SSE streams so shutdown is not held up.
    pub stop: CancellationToken,
    /// Cancelled by `POST /shutdown`: asks the daemon to exit.
    pub shutdown_requested: CancellationToken,
}

/// An error answer: status plus the JSON body of [`ApiError`].
struct ApiErr(StatusCode, ErrorCode, String);

impl IntoResponse for ApiErr {
    fn into_response(self) -> Response {
        let body = ApiError {
            error: ApiErrorDetail {
                code: self.1,
                message: self.2,
            },
        };
        (self.0, Json(body)).into_response()
    }
}

impl From<ServiceError> for ApiErr {
    fn from(e: ServiceError) -> Self {
        let (status, code) = match &e {
            ServiceError::NotFound(_) => (StatusCode::NOT_FOUND, ErrorCode::NotFound),
            ServiceError::Conflict(_) => (StatusCode::CONFLICT, ErrorCode::Conflict),
            ServiceError::BadRequest(_) => (StatusCode::BAD_REQUEST, ErrorCode::BadRequest),
            ServiceError::Internal(_) => (StatusCode::INTERNAL_SERVER_ERROR, ErrorCode::Internal),
        };
        ApiErr(status, code, e.to_string())
    }
}

impl From<ndm_store::StoreError> for ApiErr {
    fn from(e: ndm_store::StoreError) -> Self {
        ServiceError::from(e).into()
    }
}

type ApiResult<T> = Result<Json<T>, ApiErr>;

fn parse_id(s: &str) -> Result<JobId, ApiErr> {
    s.parse().map_err(|_| {
        ApiErr(
            StatusCode::BAD_REQUEST,
            ErrorCode::BadRequest,
            format!("{s:?} is not a job id"),
        )
    })
}

/// Build the router.
pub fn router(state: ApiState) -> Router {
    let protected = Router::new()
        .route("/jobs", get(list_jobs).post(submit_job))
        .route("/jobs/{id}", get(get_job).delete(delete_job))
        .route("/jobs/{id}/restore", post(restore_job))
        .route("/jobs/{id}/pause", post(pause_job))
        .route("/jobs/{id}/resume", post(resume_job))
        .route("/jobs/{id}/verify", post(verify_job))
        .route("/jobs/{id}/cancel", post(cancel_job))
        .route("/jobs/{id}/files", put(select_files))
        .route("/jobs/{id}/limits", put(set_limits))
        .route("/jobs/{id}/play", post(play_job))
        .route("/jobs/{id}/play-early", put(play_early))
        .route("/jobs/{id}/helpers", put(set_helpers))
        .route("/torrents/inspect", post(inspect_torrent))
        .route("/videos/inspect", post(inspect_video))
        .route("/settings", get(get_settings).put(put_settings))
        .route("/events", get(events))
        .route("/tokens", get(list_tokens).post(create_token))
        .route("/tokens/{id}", delete(revoke_token))
        .route("/tokens/{id}/limits", put(put_limits))
        .route("/me", get(me))
        .route("/shutdown", post(shutdown))
        .merge(automation::routes())
        .merge(devices::routes())
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            confine_agents,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), authenticate));
    Router::new()
        .route("/version", get(version))
        .route("/openapi.json", get(openapi_json))
        .merge(protected)
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .with_state(state)
}

/// Adapter: lets axum accept connections from our local transport.
struct AxumListener(LocalListener);

impl axum::serve::Listener for AxumListener {
    type Io = BoxIo;
    type Addr = ();

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.0.accept().await {
                Ok(io) => return (io, ()),
                Err(e) => {
                    tracing::warn!(error = %e, "accept failed");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        Ok(())
    }
}

/// Serve the API until `state.stop` is cancelled, then finish open requests.
pub async fn serve(listener: LocalListener, state: ApiState) -> io::Result<()> {
    let stop = state.stop.clone();
    axum::serve(AxumListener(listener), router(state))
        .with_graceful_shutdown(async move { stop.cancelled().await })
        .await
}

// ------------------------------------------------------------------- auth

fn unauthorized(msg: &str) -> Response {
    ApiErr(
        StatusCode::UNAUTHORIZED,
        ErrorCode::Unauthorized,
        msg.into(),
    )
    .into_response()
}

async fn authenticate(State(st): State<ApiState>, mut req: Request, next: Next) -> Response {
    let token = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            let (scheme, rest) = v.split_once(' ')?;
            scheme.eq_ignore_ascii_case("bearer").then_some(rest.trim())
        });
    let Some(token) = token else {
        return unauthorized("missing bearer token (see the bootstrap token file)");
    };
    let hash = auth::hash_token(token);
    let store = st.service.store().clone();
    let found = tokio::task::spawn_blocking(move || store.authenticate_client_token(&hash)).await;
    match found {
        Ok(Ok(Some(client))) => {
            req.extensions_mut().insert(client);
            next.run(req).await
        }
        Ok(Ok(None)) => unauthorized("unknown or revoked token"),
        Ok(Err(e)) => ApiErr(
            StatusCode::INTERNAL_SERVER_ERROR,
            ErrorCode::Internal,
            e.to_string(),
        )
        .into_response(),
        Err(e) => ApiErr(
            StatusCode::INTERNAL_SERVER_ERROR,
            ErrorCode::Internal,
            e.to_string(),
        )
        .into_response(),
    }
}

/// The door for agents: only the endpoints of [`agent::need`], and only their own jobs.
/// A job that is not theirs looks like one that does not exist.
async fn confine_agents(
    State(st): State<ApiState>,
    Extension(client): Extension<ClientToken>,
    route: MatchedPath,
    params: RawPathParams,
    req: Request,
    next: Next,
) -> Response {
    if client.scope != ClientScope::Agent {
        return next.run(req).await;
    }
    let need = agent::need(req.method(), route.as_str());
    let verdict = || -> Result<(), ApiErr> {
        let Some(need) = need else {
            return require(&client, &[]);
        };
        if need == Need::Nothing {
            return Ok(());
        }
        let param = |name: &str| {
            let p = params.iter().find(|(k, _)| *k == name);
            p.map(|(_, v)| v).unwrap_or_default()
        };
        if matches!(need, Need::Device | Need::DeviceSeen | Need::DeviceStarted) {
            return device_verdict(&st, &client, need, param("id"), param("job"));
        }
        let id = parse_id(param("id"))?;
        match (need, st.service.store().job_client(id, &client.id)?) {
            (_, None) => Err(ndm_store::StoreError::NotFound(id).into()),
            (Need::Started, Some(false)) => Err(ApiErr(
                StatusCode::FORBIDDEN,
                ErrorCode::Forbidden,
                format!("job {id} was started by someone else"),
            )),
            _ => Ok(()),
        }
    };
    match verdict() {
        Ok(()) => next.run(req).await,
        Err(e) => e.into_response(),
    }
}

/// The part of [`confine_agents`] about other devices. Jobs there are known by what this
/// daemon wrote down when the agent asked for them.
fn device_verdict(
    st: &ApiState,
    client: &ClientToken,
    need: Need,
    device: &str,
    job: &str,
) -> Result<(), ApiErr> {
    let id = st.mesh.resolve(device).map(|d| d.id().to_string());
    let id = id.unwrap_or_default();
    agent::check_device(&client.name, &client.limits, &id, device)
        .map_err(|m| ApiErr(StatusCode::FORBIDDEN, ErrorCode::Forbidden, m))?;
    if need == Need::Device {
        return Ok(());
    }
    let job = parse_id(job)?;
    match st.service.store().mesh_job(&client.id, &id, job)? {
        None => Err(ndm_store::StoreError::NotFound(job).into()),
        Some(false) if need == Need::DeviceStarted => Err(ApiErr(
            StatusCode::FORBIDDEN,
            ErrorCode::Forbidden,
            format!("job {job} was started by someone else"),
        )),
        Some(_) => Ok(()),
    }
}

/// Check a download against the limits of `client`, if it is an agent.
async fn check_limits(client: &ClientToken, req: &ndm_types::JobRequest) -> Result<(), ApiErr> {
    let Some(limits) = agent::limits_of(client).cloned() else {
        return Ok(());
    };
    let (name, req) = (client.name.clone(), req.clone());
    tokio::task::spawn_blocking(move || agent::check(&name, &limits, &req))
        .await
        .unwrap_or_else(|e| Err(e.to_string()))
        .map_err(|m| ApiErr(StatusCode::FORBIDDEN, ErrorCode::Forbidden, m))
}

/// The limits on where a download comes from, for a request that saves nothing.
fn check_limits_of_source(client: &ClientToken, source: ndm_types::Source) -> Result<(), ApiErr> {
    let Some(limits) = agent::limits_of(client) else {
        return Ok(());
    };
    let req = ndm_types::JobRequest::to_dir(source, "");
    agent::check_source(&client.name, limits, &req)
        .map_err(|m| ApiErr(StatusCode::FORBIDDEN, ErrorCode::Forbidden, m))
}

/// The devices that are to help: names become ids, which stay right when a device is given
/// another name, and an agent gets no others than its limits name.
fn choose_helpers(
    st: &ApiState,
    client: &ClientToken,
    together: &mut Option<ndm_types::Together>,
) -> Result<(), ApiErr> {
    let Some(together) = together else {
        return Ok(());
    };
    let bad = |m: String| ApiErr(StatusCode::BAD_REQUEST, ErrorCode::BadRequest, m);
    if let Some(names) = &mut together.devices {
        for n in names.iter_mut() {
            let d = st.mesh.resolve(n).map_err(|e| bad(e.to_string()))?;
            if st.mesh.this_device() == Some(d.id()) {
                return Err(bad(format!("{n} is this device")));
            }
            *n = d.id().to_string();
        }
    }
    if let Some(limits) = agent::limits_of(client) {
        let chosen = agent::check_helpers(&client.name, limits, together.devices.take())
            .map_err(|m| ApiErr(StatusCode::FORBIDDEN, ErrorCode::Forbidden, m))?;
        together.devices = Some(chosen);
    }
    Ok(())
}

fn require(client: &ClientToken, allowed: &[ClientScope]) -> Result<(), ApiErr> {
    if allowed.contains(&client.scope) {
        Ok(())
    } else {
        Err(ApiErr(
            StatusCode::FORBIDDEN,
            ErrorCode::Forbidden,
            format!("a {} token may not do this", client.scope),
        ))
    }
}

// --------------------------------------------------------------- handlers

/// Version handshake. Public: a client must be able to report a version
/// mismatch even when it cannot authenticate.
#[utoipa::path(get, path = "/version", tag = "daemon",
    responses((status = 200, body = VersionInfo)))]
async fn version(State(st): State<ApiState>) -> Json<VersionInfo> {
    Json(st.version)
}

/// This document.
async fn openapi_json() -> Json<utoipa::openapi::OpenApi> {
    Json(openapi())
}

/// List all jobs, with the event cursor the snapshot corresponds to.
#[utoipa::path(get, path = "/jobs", tag = "jobs", security(("bearer" = [])),
    responses((status = 200, body = JobList), (status = 401, body = ApiError)))]
async fn list_jobs(
    State(st): State<ApiState>,
    Extension(me): Extension<ClientToken>,
) -> ApiResult<JobList> {
    let svc = st.service.clone();
    let (seq, jobs) = tokio::task::spawn_blocking(move || -> Result<_, ServiceError> {
        let (seq, mut jobs) = svc.list()?;
        if me.scope == ClientScope::Agent {
            let own = svc.store().jobs_of_client(&me.id)?;
            jobs.retain(|j| own.contains(&j.id));
        }
        Ok((seq, jobs))
    })
    .await
    .map_err(|e| ServiceError::Internal(e.to_string()))??;
    Ok(Json(JobList {
        epoch: st.service.bus().epoch().to_owned(),
        seq,
        jobs,
    }))
}

/// Submit a download. Idempotent: an identical active or finished job is returned.
#[utoipa::path(post, path = "/jobs", tag = "jobs", security(("bearer" = [])),
    request_body = SubmitRequest,
    responses(
        (status = 201, description = "a new job was created", body = SubmitResponse),
        (status = 200, description = "an existing job was returned (idempotent replay)", body = SubmitResponse),
        (status = 400, body = ApiError), (status = 401, body = ApiError)))]
async fn submit_job(
    State(st): State<ApiState>,
    Extension(me): Extension<ClientToken>,
    Json(mut body): Json<SubmitRequest>,
) -> Result<(StatusCode, Json<SubmitResponse>), ApiErr> {
    let req = &mut body.request;
    choose_helpers(&st, &me, &mut req.policy.together)?;
    if let Some(limits) = agent::limits_of(&me) {
        check_limits(&me, &body.request).await?;
        agent::apply(limits, &mut body.request);
    }
    let r = st
        .service
        .submit_for(body.request, body.force, body.automation, Some(&me))
        .await?;
    if me.scope == ClientScope::Agent && r.created {
        let store = st.service.store();
        store.log(Some(r.job.id), "agent", &me.name)?;
    }
    let status = if r.created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(r)))
}

/// One job.
#[utoipa::path(get, path = "/jobs/{id}", tag = "jobs", security(("bearer" = [])),
    params(("id" = String, Path, description = "job id")),
    responses((status = 200, body = JobView), (status = 404, body = ApiError), (status = 401, body = ApiError)))]
async fn get_job(State(st): State<ApiState>, Path(id): Path<String>) -> ApiResult<JobView> {
    Ok(Json(st.service.get(parse_id(&id)?)?))
}

/// Pause a job; progress is checkpointed first.
#[utoipa::path(post, path = "/jobs/{id}/pause", tag = "jobs", security(("bearer" = [])),
    params(("id" = String, Path, description = "job id")),
    responses((status = 200, body = JobView), (status = 404, body = ApiError), (status = 409, body = ApiError)))]
async fn pause_job(State(st): State<ApiState>, Path(id): Path<String>) -> ApiResult<JobView> {
    Ok(Json(st.service.pause(parse_id(&id)?).await?))
}

/// Queue a paused, waiting, failed or cancelled job again.
#[utoipa::path(post, path = "/jobs/{id}/resume", tag = "jobs", security(("bearer" = [])),
    params(("id" = String, Path, description = "job id")),
    responses((status = 200, body = JobView), (status = 404, body = ApiError), (status = 409, body = ApiError)))]
async fn resume_job(
    State(st): State<ApiState>,
    Extension(me): Extension<ClientToken>,
    Path(id): Path<String>,
) -> ApiResult<JobView> {
    // The limits may be tighter now than when it was started.
    let job = st.service.store().get_job(parse_id(&id)?)?;
    check_limits(&me, &job.request).await?;
    if let Some(limits) = agent::limits_of(&me)
        && let Some(max) = limits.max_bytes
    {
        let size = job.resolved.as_ref().and_then(|r| r.size);
        // A torrent's size is that of the files chosen, which the engine adds up.
        let size = size.filter(|_| !job.request.source.is_torrent());
        agent::check_size(&me.name, limits, size)
            .map_err(|m| ApiErr(StatusCode::FORBIDDEN, ErrorCode::Forbidden, m))?;
        st.service.store().lower_max_file_bytes(job.id, max)?;
    }
    Ok(Json(st.service.resume(job.id)?))
}

/// Query of `POST /jobs/{id}/verify`.
#[derive(Debug, Default, serde::Deserialize, utoipa::IntoParams)]
struct VerifyQuery {
    /// After a `key_changed` result: the id of the new key (the result's `new_key_id`)
    /// to trust as the site's key from now on.
    trust_new_key: Option<String>,
}

/// Check a finished download against what its site publishes again: the site's signed
/// manifest and a checksum file beside the download, both. The result is on the job's
/// receipt (`publisher`); nothing is blocked or changed. With `trust_new_key` the key
/// a `key_changed` result named replaces the key NDM remembered for the site.
#[utoipa::path(post, path = "/jobs/{id}/verify", tag = "jobs", security(("bearer" = [])),
    params(("id" = String, Path, description = "job id"), VerifyQuery),
    responses((status = 200, body = JobView), (status = 404, body = ApiError), (status = 409, body = ApiError)))]
async fn verify_job(
    State(st): State<ApiState>,
    Extension(me): Extension<ClientToken>,
    Path(id): Path<String>,
    Query(q): Query<VerifyQuery>,
) -> ApiResult<JobView> {
    if q.trust_new_key.is_some() {
        // Whom to trust is for a person to say.
        require(&me, &[ClientScope::Ui, ClientScope::Cli])?;
    }
    Ok(Json(
        st.service
            .verify_file(parse_id(&id)?, q.trust_new_key.filter(|k| !k.is_empty()))
            .await?,
    ))
}

/// Cancel a job (the partial file is kept until the job is deleted).
#[utoipa::path(post, path = "/jobs/{id}/cancel", tag = "jobs", security(("bearer" = [])),
    params(("id" = String, Path, description = "job id")),
    responses((status = 200, body = JobView), (status = 404, body = ApiError), (status = 409, body = ApiError)))]
async fn cancel_job(State(st): State<ApiState>, Path(id): Path<String>) -> ApiResult<JobView> {
    Ok(Json(st.service.cancel(parse_id(&id)?).await?))
}

/// Choose which files of a torrent job are downloaded. The job keeps running
/// (a running torrent follows within a second); files that are no longer
/// selected stop downloading but keep what they have. A finished job starts again for
/// files it does not have yet; the ones it has stay. Not possible while the job is
/// verifying or once it is cancelled.
#[utoipa::path(put, path = "/jobs/{id}/files", tag = "torrents", security(("bearer" = [])),
    params(("id" = String, Path, description = "job id")),
    request_body = SelectFiles,
    responses((status = 200, body = JobView), (status = 400, body = ApiError),
              (status = 404, body = ApiError), (status = 409, body = ApiError)))]
async fn select_files(
    State(st): State<ApiState>,
    Path(id): Path<String>,
    Json(body): Json<SelectFiles>,
) -> ApiResult<JobView> {
    Ok(Json(st.service.select_files(
        parse_id(&id)?,
        &body.files,
        body.first.as_deref(),
    )?))
}

/// Set the speed caps of one job. A running job follows at once (a torrent
/// is briefly taken out of the swarm and added again, which is quick when its
/// files are untouched). A torrent's limits must be at least 16 KiB/s; an HTTP
/// job has a download cap only (`up_bytes_per_sec` is refused).
#[utoipa::path(put, path = "/jobs/{id}/limits", tag = "jobs", security(("bearer" = [])),
    params(("id" = String, Path, description = "job id")),
    request_body = SetLimits,
    responses((status = 200, body = JobView), (status = 400, body = ApiError),
              (status = 404, body = ApiError), (status = 409, body = ApiError)))]
async fn set_limits(
    State(st): State<ApiState>,
    Path(id): Path<String>,
    Json(body): Json<SetLimits>,
) -> ApiResult<JobView> {
    Ok(Json(st.service.set_limits(parse_id(&id)?, body).await?))
}

/// A link to give a media player, also while the file is still being downloaded: reading
/// waits where bytes are missing, and they are fetched first. The link needs no token.
#[utoipa::path(post, path = "/jobs/{id}/play", tag = "jobs", security(("bearer" = [])),
    params(("id" = String, Path, description = "job id")),
    request_body = PlayRequest,
    responses((status = 200, body = PlayLink), (status = 404, body = ApiError), (status = 409, body = ApiError)))]
async fn play_job(
    State(st): State<ApiState>,
    Path(id): Path<String>,
    Json(body): Json<PlayRequest>,
) -> ApiResult<PlayLink> {
    Ok(Json(st.service.play(parse_id(&id)?, body.file).await?))
}

/// Fetch a video or audio file from the front, so that it can be played while the rest
/// arrives, or stop doing so. Somewhat slower; a running download changes over at once.
#[utoipa::path(put, path = "/jobs/{id}/play-early", tag = "jobs", security(("bearer" = [])),
    params(("id" = String, Path, description = "job id")),
    request_body = PlayEarly,
    responses((status = 200, body = JobView), (status = 404, body = ApiError), (status = 409, body = ApiError)))]
async fn play_early(
    State(st): State<ApiState>,
    Path(id): Path<String>,
    Json(body): Json<PlayEarly>,
) -> ApiResult<JobView> {
    Ok(Json(st.service.set_play_early(parse_id(&id)?, body.on)?))
}

/// Let the person's other devices help with a download that has begun, or no longer. It
/// goes on from what is there. A paused one asks them when it is resumed.
#[utoipa::path(put, path = "/jobs/{id}/helpers", tag = "jobs", security(("bearer" = [])),
    params(("id" = String, Path, description = "job id")),
    request_body = ndm_proto::SetHelpers,
    responses((status = 200, body = JobView), (status = 400, body = ApiError),
              (status = 404, body = ApiError), (status = 409, body = ApiError)))]
async fn set_helpers(
    State(st): State<ApiState>,
    Extension(me): Extension<ClientToken>,
    Path(id): Path<String>,
    Json(mut body): Json<ndm_proto::SetHelpers>,
) -> ApiResult<JobView> {
    let id = parse_id(&id)?;
    choose_helpers(&st, &me, &mut body.together)?;
    Ok(Json(st.service.set_helpers(id, body.together)?))
}

/// Read a torrent's file list without starting a download (the add dialog and
/// `ndm get --select` use it). A magnet link needs the swarm for this and can
/// take up to two minutes.
#[utoipa::path(post, path = "/torrents/inspect", tag = "torrents", security(("bearer" = [])),
    request_body = InspectRequest,
    responses((status = 200, body = TorrentInfo), (status = 400, body = ApiError)))]
async fn inspect_torrent(
    State(st): State<ApiState>,
    Json(body): Json<InspectRequest>,
) -> ApiResult<TorrentInfo> {
    Ok(Json(st.service.inspect_torrent(&body.source).await?))
}

/// What a video in pieces offers, without downloading it: its qualities and length, or why
/// it cannot be taken. An agent limited to certain sites may not ask.
#[utoipa::path(post, path = "/videos/inspect", tag = "videos", security(("bearer" = [])),
    request_body = InspectVideoRequest,
    responses((status = 200, body = ndm_types::HlsInfo), (status = 400, body = ApiError),
              (status = 403, body = ApiError)))]
async fn inspect_video(
    State(st): State<ApiState>,
    Extension(client): Extension<ClientToken>,
    Json(body): Json<InspectVideoRequest>,
) -> ApiResult<ndm_types::HlsInfo> {
    if agent::limits_of(&client).is_some() {
        let source = ndm_types::Source::hls(&body.url, None)
            .map_err(|e| ServiceError::BadRequest(e.to_string()))?;
        check_limits_of_source(&client, source)?;
    }
    let found = st
        .service
        .inspect_hls_for(&body.url, body.headers, body.cookies, Some(&client))
        .await?;
    Ok(Json(found))
}

/// Query of `DELETE /jobs/{id}`.
#[derive(Debug, Default, serde::Deserialize, utoipa::IntoParams)]
struct DeleteQuery {
    /// What to do with the file: `list_only` (default), `trash` or `permanent`.
    mode: Option<DeleteMode>,
}

/// Forget a job and say what happens to its file (`mode`): `list_only` (default; a
/// finished download's file is kept, a partial file removed), `trash` (the file goes
/// to the system trash) or `permanent` (the file is deleted). A running job is
/// stopped first. A file that another job also names, or that the cache owns, is kept.
#[utoipa::path(delete, path = "/jobs/{id}", tag = "jobs", security(("bearer" = [])),
    params(("id" = String, Path, description = "job id"), DeleteQuery),
    responses((status = 200, description = "deleted", body = DeleteOutcome),
              (status = 400, body = ApiError), (status = 403, body = ApiError), (status = 404, body = ApiError),
              (status = 500, description = "the file could not be removed; the job is kept", body = ApiError)))]
async fn delete_job(
    State(st): State<ApiState>,
    Extension(me): Extension<ClientToken>,
    Path(id): Path<String>,
    Query(q): Query<DeleteQuery>,
) -> ApiResult<DeleteOutcome> {
    let (id, mode) = (parse_id(&id)?, q.mode.unwrap_or_default());
    // The browser takes files away only from downloads it added itself.
    if me.scope == ClientScope::Browser
        && mode != DeleteMode::ListOnly
        && st.service.store().job_client(id, &me.id)? != Some(true)
    {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            ErrorCode::Forbidden,
            format!("a browser token may only take job {id} off the list"),
        ));
    }
    Ok(Json(st.service.delete(id, mode).await?))
}

/// Undo a `trash` delete of a finished download (for a couple of minutes): the file
/// comes back from the trash and the job returns to the list.
#[utoipa::path(post, path = "/jobs/{id}/restore", tag = "jobs", security(("bearer" = [])),
    params(("id" = String, Path, description = "job id")),
    responses((status = 200, body = JobView), (status = 404, body = ApiError), (status = 409, body = ApiError)))]
async fn restore_job(State(st): State<ApiState>, Path(id): Path<String>) -> ApiResult<JobView> {
    Ok(Json(st.service.restore(parse_id(&id)?)?))
}

/// Current settings.
#[utoipa::path(get, path = "/settings", tag = "settings", security(("bearer" = [])),
    responses((status = 200, body = Settings)))]
async fn get_settings(State(st): State<ApiState>) -> Json<Settings> {
    Json(st.service.settings())
}

/// Replace the settings.
#[utoipa::path(put, path = "/settings", tag = "settings", security(("bearer" = [])),
    request_body = Settings,
    responses((status = 200, body = Settings), (status = 400, body = ApiError), (status = 403, body = ApiError)))]
async fn put_settings(
    State(st): State<ApiState>,
    Extension(me): Extension<ClientToken>,
    Json(new): Json<Settings>,
) -> ApiResult<Settings> {
    require(&me, &[ClientScope::Ui, ClientScope::Cli])?;
    Ok(Json(st.service.set_settings(new)?))
}

/// Server-sent events: `job_added`, `job_changed`, `job_progress` (≤ 4 Hz per
/// job), `job_removed`, `settings_changed`, `automation_changed` (no data: read `GET /automation` again), plus `hello` (first) and `resync`.
/// Each event has `id: <epoch>:<seq>`; reconnect with `Last-Event-ID` to
/// continue after the last event seen.
#[utoipa::path(get, path = "/events", tag = "events", security(("bearer" = [])),
    params(("Last-Event-ID" = Option<String>, Header, description = "`<epoch>:<seq>` of the last event received")),
    responses((status = 200, description = "text/event-stream of EventEnvelope (data), see the event names above",
        content_type = "text/event-stream", body = EventEnvelope)))]
async fn events(
    State(st): State<ApiState>,
    headers: HeaderMap,
) -> Sse<impl Stream<Item = Result<SseEvent, Infallible>>> {
    let last = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(parse_event_id);
    let bus = st.service.bus().clone();
    let sub = bus.subscribe(last);
    let stop = st.stop.clone();
    let hello = Hello {
        epoch: bus.epoch().to_owned(),
        seq: sub.seq,
        api_version: API_VERSION,
    };
    let stream = async_stream::stream! {
        yield Ok(json_event("hello", None, &hello));
        let mut live = sub.live;
        let mut sent = 0u64;
        if let Some(reason) = sub.resync {
            yield Ok(json_event("resync", None, &Resync { reason }));
        }
        for env in sub.backlog {
            sent = env.seq;
            yield Ok(envelope_event(&env));
        }
        loop {
            tokio::select! {
                () = stop.cancelled() => break,
                got = live.recv() => match got {
                    Ok(env) => {
                        // The backlog and the live feed are taken under one lock,
                        // but a client resuming from the future would see gaps.
                        if env.seq > sent {
                            sent = env.seq;
                            yield Ok(envelope_event(&env));
                        }
                    }
                    // Too slow for the live buffer: end the stream. The client
                    // reconnects from the last event it delivered and gets a gapless
                    // replay (or a `resync` if the replay ring was overrun too).
                    Err(RecvError::Lagged(_)) => break,
                    Err(RecvError::Closed) => break,
                },
            }
        }
    };
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
}

fn json_event<T: serde::Serialize>(name: &str, id: Option<String>, data: &T) -> SseEvent {
    let mut ev = SseEvent::default().event(name);
    if let Some(id) = id {
        ev = ev.id(id);
    }
    ev.json_data(data).unwrap_or_else(|_| {
        SseEvent::default()
            .event("error")
            .data("serialisation failed")
    })
}

fn envelope_event(env: &EventEnvelope) -> SseEvent {
    json_event(env.event.kind(), Some(env.id()), env)
}

fn info(t: &ClientToken) -> TokenInfo {
    TokenInfo {
        id: t.id.clone(),
        name: t.name.clone(),
        scope: t.scope,
        created_at_ms: t.created_at_ms,
        last_used_ms: t.last_used_ms,
        limits: agent::limits_of(t).cloned(),
    }
}

/// List the active clients (UI scope only).
#[utoipa::path(get, path = "/tokens", tag = "tokens", security(("bearer" = [])),
    responses((status = 200, body = Vec<TokenInfo>), (status = 403, body = ApiError)))]
async fn list_tokens(
    State(st): State<ApiState>,
    Extension(me): Extension<ClientToken>,
) -> ApiResult<Vec<TokenInfo>> {
    require(&me, &[ClientScope::Ui])?;
    let all = st.service.store().list_client_tokens()?;
    Ok(Json(
        all.iter()
            .filter(|t| t.revoked_at_ms.is_none())
            .map(info)
            .collect(),
    ))
}

/// Mint a client token (UI scope only). The token is shown once.
#[utoipa::path(post, path = "/tokens", tag = "tokens", security(("bearer" = [])),
    request_body = CreateToken,
    responses((status = 201, body = CreatedToken), (status = 403, body = ApiError)))]
async fn create_token(
    State(st): State<ApiState>,
    Extension(me): Extension<ClientToken>,
    Json(body): Json<CreateToken>,
) -> Result<(StatusCode, Json<CreatedToken>), ApiErr> {
    require(&me, &[ClientScope::Ui])?;
    if body.name.trim().is_empty() {
        return Err(ApiErr(
            StatusCode::BAD_REQUEST,
            ErrorCode::BadRequest,
            "name must not be empty".into(),
        ));
    }
    let limits = match body.limits {
        Some(l) => Some(valid_limits(&st, l)?),
        None => None,
    };
    if limits.is_some() && body.scope != ClientScope::Agent {
        return Err(ServiceError::BadRequest("only an agent has limits".into()).into());
    }
    let store = st.service.store();
    let (mut rec, token) = auth::mint(store, body.name.trim(), body.scope)?;
    if let Some(l) = limits {
        store.set_agent_limits(&rec.id, &l)?;
        rec.limits = l;
    }
    Ok((
        StatusCode::CREATED,
        Json(CreatedToken {
            info: info(&rec),
            token,
        }),
    ))
}

fn valid_limits(st: &ApiState, mut l: AgentLimits) -> Result<AgentLimits, ApiErr> {
    l.validate().map_err(ServiceError::BadRequest)?;
    // Kept as ids: another device may be given the same name one day. An id stays as it is,
    // also when that device is gone.
    for d in &mut l.devices {
        if d.parse::<ndm_mesh::DeviceId>().is_err() {
            *d = st.mesh.resolve(d)?.id().to_string();
        }
    }
    l.devices.sort();
    l.devices.dedup();
    Ok(l)
}

/// Replace an agent's limits (UI scope only). They apply from the next request on, to
/// new and resumed downloads; running ones go on.
#[utoipa::path(put, path = "/tokens/{id}/limits", tag = "tokens", security(("bearer" = [])),
    params(("id" = String, Path, description = "token id")),
    request_body = AgentLimits,
    responses((status = 200, body = AgentLimits), (status = 400, body = ApiError),
              (status = 404, body = ApiError), (status = 403, body = ApiError)))]
async fn put_limits(
    State(st): State<ApiState>,
    Extension(me): Extension<ClientToken>,
    Path(id): Path<String>,
    Json(body): Json<AgentLimits>,
) -> ApiResult<AgentLimits> {
    require(&me, &[ClientScope::Ui])?;
    let limits = valid_limits(&st, body)?;
    if st.service.store().set_agent_limits(&id, &limits)? {
        Ok(Json(limits))
    } else {
        Err(ApiErr(
            StatusCode::NOT_FOUND,
            ErrorCode::NotFound,
            format!("no active agent {id}"),
        ))
    }
}

/// The client this token belongs to, with an agent's limits.
#[utoipa::path(get, path = "/me", tag = "tokens", security(("bearer" = [])),
    responses((status = 200, body = TokenInfo), (status = 401, body = ApiError)))]
async fn me(Extension(me): Extension<ClientToken>) -> Json<TokenInfo> {
    Json(info(&me))
}

/// Revoke a client token (UI scope only).
#[utoipa::path(delete, path = "/tokens/{id}", tag = "tokens", security(("bearer" = [])),
    params(("id" = String, Path, description = "token id")),
    responses((status = 204, description = "revoked"), (status = 404, body = ApiError), (status = 403, body = ApiError)))]
async fn revoke_token(
    State(st): State<ApiState>,
    Extension(me): Extension<ClientToken>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiErr> {
    require(&me, &[ClientScope::Ui])?;
    if st.service.store().revoke_client_token(&id)? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiErr(
            StatusCode::NOT_FOUND,
            ErrorCode::NotFound,
            format!("no active token {id}"),
        ))
    }
}

/// Ask the daemon to exit (running jobs are checkpointed and re-queued).
#[utoipa::path(post, path = "/shutdown", tag = "daemon", security(("bearer" = [])),
    responses((status = 202, description = "shutting down"), (status = 403, body = ApiError)))]
async fn shutdown(
    State(st): State<ApiState>,
    Extension(me): Extension<ClientToken>,
) -> Result<StatusCode, ApiErr> {
    require(&me, &[ClientScope::Ui, ClientScope::Cli])?;
    st.shutdown_requested.cancel();
    Ok(StatusCode::ACCEPTED)
}

// ---------------------------------------------------------------- OpenAPI

struct BearerAuth;

impl Modify for BearerAuth {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        use utoipa::openapi::security::{HttpAuthScheme, HttpBuilder, SecurityScheme};
        if let Some(components) = openapi.components.as_mut() {
            components.add_security_scheme(
                "bearer",
                SecurityScheme::Http(HttpBuilder::new().scheme(HttpAuthScheme::Bearer).build()),
            );
        }
    }
}

#[derive(OpenApi)]
#[openapi(
    info(
        title = "NDM local API",
        description = "Served by `ndm daemon` over a Unix socket or Windows named pipe. \
                       Every endpoint except /version and /openapi.json needs `Authorization: Bearer <token>`.",
        version = "1"
    ),
    paths(version, list_jobs, submit_job, get_job, pause_job, resume_job, verify_job, cancel_job, delete_job, restore_job,
          select_files, set_limits, play_job, play_early, set_helpers, inspect_torrent, inspect_video, automation::get_automation, automation::put_defaults,
          automation::add_window, automation::remove_window, automation::add_watch, automation::remove_watch,
          automation::put_job_automation, automation::start_now, get_settings, put_settings, events, list_tokens, create_token, revoke_token, put_limits, me, shutdown,
          devices::list_devices, devices::get_device_settings, devices::put_device_settings, devices::device_log,
          devices::get_pairing, devices::start_pairing, devices::stop_pairing, devices::answer_pairing,
          devices::join_devices, devices::leave_devices, devices::update_device, devices::remove_device,
          devices::all_jobs, devices::device_jobs, devices::submit_to, devices::device_job, devices::control_job,
          devices::fetch_file, devices::list_fetches, devices::get_fetch, devices::stop_fetch, devices::device_events),
    components(schemas(
        VersionInfo, JobList, JobView, SubmitRequest, SubmitResponse, Settings, Event,
        EventEnvelope, Hello, Resync, TokenInfo, CreateToken, CreatedToken, ApiError,
        ApiErrorDetail, ErrorCode, ClientScope, AgentLimits, InspectVideoRequest,
        ndm_types::HlsInfo, ndm_types::HlsQuality, ndm_types::HlsProblem, ndm_proto::ProgressView, DeleteMode, DeleteOutcome,
        ndm_proto::FileFate, InspectRequest, SelectFiles, SetLimits, TorrentInfo, ndm_proto::TorrentSettings,
        ndm_types::torrent::TorrentFile, ndm_types::torrent::TorrentLive,
        ndm_types::torrent::SeedPolicy, ndm_types::torrent::TorrentReceipt,
        ndm_types::torrent::ReceiptFile, ndm_types::PublisherCheck, ndm_types::CheckSource, ndm_proto::ChecksSettings, ndm_proto::AutomationView, ndm_proto::AutomationStatus,
        ndm_types::automation::TimeWindow, ndm_types::automation::WindowDef, ndm_types::automation::NewWindow,
        ndm_types::automation::JobWindow, ndm_types::automation::JobAutomation,
        ndm_types::automation::ConditionDefaults, ndm_types::automation::WatchFolder,
        ndm_types::automation::NewWatchFolder,
        ndm_proto::DeviceList, ndm_proto::DeviceView, ndm_proto::Role, ndm_proto::Capabilities,
        ndm_proto::DeviceSettings, ndm_proto::StartPairing, ndm_proto::JoinDevices, ndm_proto::AnswerPairing,
        ndm_proto::PairingView, ndm_proto::PairingState, ndm_proto::UpdateDevice, ndm_proto::DeviceJobs,
        ndm_proto::JobAction, ndm_proto::FetchFile, ndm_proto::FetchView, ndm_proto::FetchState,
        ndm_proto::DeviceLogEntry
    )),
    modifiers(&BearerAuth)
)]
struct ApiDoc;

/// The generated OpenAPI document (also served at `/openapi.json`).
pub fn openapi() -> utoipa::openapi::OpenApi {
    ApiDoc::openapi()
}
