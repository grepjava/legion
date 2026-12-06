//! OCI Distribution v2 HTTP handlers for Legion's built-in cluster registry
//! (DESIGN.md §6.10).

use std::collections::HashMap;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Extension, Path, Query, State};
use axum::http::header::{
    AUTHORIZATION, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, HOST, LINK, LOCATION, RANGE,
    WWW_AUTHENTICATE,
};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use futures::StreamExt;
use legion_api::registry::validate_repo;

use super::State as RegistryState;
use super::auth::{self, Action, CallerAuth};
use crate::api::ApiService;

const API_VERSION_HEADER: HeaderName = HeaderName::from_static("docker-distribution-api-version");
const DIGEST_HEADER: HeaderName = HeaderName::from_static("docker-content-digest");
const UPLOAD_UUID_HEADER: HeaderName = HeaderName::from_static("docker-upload-uuid");
const ACCEPT_RANGES_HEADER: HeaderName = HeaderName::from_static("accept-ranges");
const OCI_SUBJECT_HEADER: HeaderName = HeaderName::from_static("oci-subject");
const OCI_FILTERS_HEADER: HeaderName = HeaderName::from_static("oci-filters-applied");

const MAX_MANIFEST_BYTES: usize = 16 << 20;

/// Verified TLS client certificate DER attached per accepted HTTPS connection.
#[derive(Clone, Default)]
pub(crate) struct PeerCert(pub Option<Vec<u8>>);

#[derive(Clone)]
struct AppState {
    reg: Arc<RegistryState>,
    api: ApiService,
}

pub(crate) fn router(reg: Arc<RegistryState>, api: ApiService) -> Router {
    Router::new()
        .route("/v2/", get(v2_root).head(v2_root))
        .route("/v2", get(v2_root).head(v2_root))
        .route("/v2/token", get(v2_token))
        .route("/v2/_catalog", get(v2_catalog))
        .route("/v2/{*rest}", any(v2_dispatch))
        .layer(DefaultBodyLimit::disable())
        .with_state(AppState { reg, api })
}

fn with_v2_header(mut resp: Response) -> Response {
    resp.headers_mut()
        .insert(API_VERSION_HEADER, HeaderValue::from_static("registry/2.0"));
    resp
}

fn oci_error(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    let body = serde_json::json!({
        "errors": [{
            "code": code,
            "message": message.into(),
        }]
    });
    let mut resp = (status, axum::Json(body)).into_response();
    resp.headers_mut()
        .insert(API_VERSION_HEADER, HeaderValue::from_static("registry/2.0"));
    resp
}

fn unauthorized(
    headers: &HeaderMap,
    fallback_host: &str,
    scope: Option<&str>,
    message: impl Into<String>,
) -> Response {
    let host = headers
        .get(HOST)
        .and_then(|v| v.to_str().ok())
        .filter(|h| !h.is_empty())
        .unwrap_or(fallback_host);
    let challenge = match scope {
        Some(sc) => format!(
            "Bearer realm=\"https://{host}/v2/token\",service=\"legion-registry\",scope=\"{sc}\""
        ),
        None => format!("Bearer realm=\"https://{host}/v2/token\",service=\"legion-registry\""),
    };
    let mut resp = oci_error(StatusCode::UNAUTHORIZED, "UNAUTHORIZED", message);
    if let Ok(val) = HeaderValue::from_str(&challenge) {
        resp.headers_mut().insert(WWW_AUTHENTICATE, val);
    }
    resp
}

fn auth_header(headers: &HeaderMap) -> Option<&str> {
    headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok())
}

#[allow(clippy::result_large_err)]
fn authenticate_request(
    state: &RegistryState,
    peer: &PeerCert,
    headers: &HeaderMap,
    scope: Option<&str>,
) -> Result<CallerAuth, Response> {
    let hdr = auth_header(headers);
    match auth::authenticate(&state.store, peer.0.as_deref(), hdr) {
        Ok(Some(auth)) => Ok(auth),
        Ok(None) => Err(unauthorized(
            headers,
            &state.address,
            scope,
            "authentication required",
        )),
        Err(e) => Err(unauthorized(headers, &state.address, scope, e)),
    }
}

#[allow(clippy::result_large_err)]
fn authorize_repo(
    state: &RegistryState,
    auth: &CallerAuth,
    headers: &HeaderMap,
    repo: &str,
    action: Action,
) -> Result<(), Response> {
    match auth::authorize(&state.store, auth, repo, action) {
        Ok(()) => Ok(()),
        Err(msg) => {
            // If a worker node presented its pull-only mTLS cert with no
            // Authorization header on a push request, issue a 401 Bearer
            // challenge so an OCI client holding a Build token can upgrade.
            if matches!(auth, CallerAuth::Worker(_))
                && action != Action::Pull
                && auth_header(headers).is_none()
            {
                let sc = format!("repository:{repo}:pull,push");
                return Err(unauthorized(headers, &state.address, Some(&sc), msg));
            }
            Err(oci_error(StatusCode::FORBIDDEN, "DENIED", msg))
        }
    }
}

async fn v2_root(
    State(app): State<AppState>,
    Extension(peer): Extension<PeerCert>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = authenticate_request(&app.reg, &peer, &headers, None) {
        return resp;
    }
    with_v2_header((StatusCode::OK, axum::Json(serde_json::json!({}))).into_response())
}

async fn v2_token(
    State(app): State<AppState>,
    Extension(peer): Extension<PeerCert>,
    headers: HeaderMap,
) -> Response {
    let hdr = auth_header(&headers);
    // If the client passed a Legion registry token via Basic or Bearer auth,
    // verify it and echo it back as the OCI Bearer token response.
    if let Some(h) = hdr {
        let auth = match auth::authenticate(&app.reg.store, None, Some(h)) {
            Ok(Some(a)) => a,
            Ok(None) => {
                return oci_error(
                    StatusCode::UNAUTHORIZED,
                    "UNAUTHORIZED",
                    "missing credentials",
                );
            }
            Err(e) => return oci_error(StatusCode::UNAUTHORIZED, "UNAUTHORIZED", e),
        };
        let _ = auth;
        let raw = extract_raw_token(h);
        if let Some(token) = raw {
            return with_v2_header(
                (
                    StatusCode::OK,
                    axum::Json(serde_json::json!({
                        "token": token,
                        "access_token": token,
                        "expires_in": 3600,
                    })),
                )
                    .into_response(),
            );
        }
    }

    // If the client connected with a verified mTLS certificate, mint a
    // short-lived Bearer token reflecting its cluster identity.
    if let Some(der) = peer.0.as_deref() {
        let auth = match auth::authenticate(&app.reg.store, Some(der), None) {
            Ok(Some(a)) => a,
            Ok(None) => {
                return oci_error(
                    StatusCode::UNAUTHORIZED,
                    "UNAUTHORIZED",
                    "authentication required",
                );
            }
            Err(e) => return oci_error(StatusCode::UNAUTHORIZED, "UNAUTHORIZED", e),
        };
        let key = match auth::ensure_token_key(&app.api).await {
            Ok(k) => k,
            Err(e) => return oci_error(StatusCode::INTERNAL_SERVER_ERROR, "UNKNOWN", e),
        };
        let (sub, role, scopes) = match auth {
            CallerAuth::Admin(name) => (name, "admin", vec!["*".to_owned()]),
            CallerAuth::User { name, scopes } => {
                (name, "user", scopes.unwrap_or_else(|| vec!["*".to_owned()]))
            }
            CallerAuth::Worker(name) => (name, "user", vec!["*".to_owned()]),
            CallerAuth::Build { namespace, push } => {
                let sc = if push {
                    format!("{namespace}:push")
                } else {
                    format!("{namespace}:pull")
                };
                (format!("build:{namespace}"), "build", vec![sc])
            }
        };
        match auth::mint_token(&key, &sub, role, scopes, auth::DEFAULT_USER_TTL) {
            Ok((token, _exp)) => {
                return with_v2_header(
                    (
                        StatusCode::OK,
                        axum::Json(serde_json::json!({
                            "token": token,
                            "access_token": token,
                            "expires_in": auth::DEFAULT_USER_TTL.as_secs(),
                        })),
                    )
                        .into_response(),
                );
            }
            Err(e) => return oci_error(StatusCode::INTERNAL_SERVER_ERROR, "UNKNOWN", e),
        }
    }

    oci_error(
        StatusCode::UNAUTHORIZED,
        "UNAUTHORIZED",
        "authentication required",
    )
}

fn extract_raw_token(header: &str) -> Option<String> {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    let h = header.trim();
    if let Some(t) = h
        .strip_prefix("Bearer ")
        .or_else(|| h.strip_prefix("bearer "))
    {
        return Some(t.trim().to_owned());
    }
    if let Some(b) = h
        .strip_prefix("Basic ")
        .or_else(|| h.strip_prefix("basic "))
    {
        let decoded = STANDARD.decode(b.trim()).ok()?;
        let pair = String::from_utf8(decoded).ok()?;
        let (_user, pass) = pair.split_once(':')?;
        return Some(pass.to_owned());
    }
    None
}

async fn v2_catalog(
    State(app): State<AppState>,
    Extension(peer): Extension<PeerCert>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let auth = match authenticate_request(&app.reg, &peer, &headers, Some("registry:catalog:*")) {
        Ok(a) => a,
        Err(resp) => return resp,
    };
    let readable = match auth::readable_namespaces(&app.reg.store, &auth) {
        Ok(r) => r,
        Err(e) => return oci_error(StatusCode::INTERNAL_SERVER_ERROR, "UNKNOWN", e),
    };
    let mut repos = match app.reg.storage.list_repos().await {
        Ok(r) => r,
        Err(e) => return oci_error(StatusCode::INTERNAL_SERVER_ERROR, "UNKNOWN", e),
    };
    if let Some(allowed) = readable {
        repos.retain(|r| {
            r.split_once('/')
                .is_some_and(|(ns, _)| allowed.contains(ns))
        });
    }
    let (page, next_link) = paginate(&repos, &query, "/v2/_catalog");
    let mut resp = (
        StatusCode::OK,
        axum::Json(serde_json::json!({ "repositories": page })),
    )
        .into_response();
    if let Some(link) = next_link
        && let Ok(val) = HeaderValue::from_str(&link)
    {
        resp.headers_mut().insert(LINK, val);
    }
    with_v2_header(resp)
}

enum Route<'a> {
    TagsList { repo: &'a str },
    Referrers { repo: &'a str, digest: &'a str },
    UploadsStart { repo: &'a str },
    UploadSession { repo: &'a str, uuid: &'a str },
    Blob { repo: &'a str, digest: &'a str },
    Manifest { repo: &'a str, reference: &'a str },
}

fn parse_route(rest: &str) -> Option<Route<'_>> {
    let rest = rest.trim_start_matches('/');
    if let Some(repo) = rest.strip_suffix("/tags/list") {
        return Some(Route::TagsList { repo });
    }
    if let Some(repo) = rest
        .strip_suffix("/blobs/uploads/")
        .or_else(|| rest.strip_suffix("/blobs/uploads"))
    {
        return Some(Route::UploadsStart { repo });
    }
    if let Some((repo, uuid)) = rest.rsplit_once("/blobs/uploads/")
        && !uuid.is_empty()
        && !uuid.contains('/')
    {
        return Some(Route::UploadSession { repo, uuid });
    }
    if let Some((repo, digest)) = rest.rsplit_once("/blobs/")
        && !digest.is_empty()
        && !digest.contains('/')
    {
        return Some(Route::Blob { repo, digest });
    }
    if let Some((repo, reference)) = rest.rsplit_once("/manifests/")
        && !reference.is_empty()
        && !reference.contains('/')
    {
        return Some(Route::Manifest { repo, reference });
    }
    if let Some((repo, digest)) = rest.rsplit_once("/referrers/")
        && !digest.is_empty()
        && !digest.contains('/')
    {
        return Some(Route::Referrers { repo, digest });
    }
    None
}

async fn v2_dispatch(
    State(app): State<AppState>,
    Extension(peer): Extension<PeerCert>,
    method: Method,
    Path(rest): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let Some(route) = parse_route(&rest) else {
        return oci_error(
            StatusCode::NOT_FOUND,
            "NAME_UNKNOWN",
            "unknown registry route",
        );
    };

    let repo = match &route {
        Route::TagsList { repo }
        | Route::Referrers { repo, .. }
        | Route::UploadsStart { repo }
        | Route::UploadSession { repo, .. }
        | Route::Blob { repo, .. }
        | Route::Manifest { repo, .. } => *repo,
    };
    if let Err(e) = validate_repo(repo) {
        return oci_error(StatusCode::BAD_REQUEST, "NAME_INVALID", e);
    }

    match route {
        Route::TagsList { repo } => {
            if method != Method::GET {
                return oci_error(StatusCode::METHOD_NOT_ALLOWED, "UNSUPPORTED", "use GET");
            }
            handle_tags_list(&app.reg, &peer, &headers, repo, &query).await
        }
        Route::Referrers { repo, digest } => {
            if method != Method::GET {
                return oci_error(StatusCode::METHOD_NOT_ALLOWED, "UNSUPPORTED", "use GET");
            }
            handle_referrers(&app.reg, &peer, &headers, repo, digest, &query).await
        }
        Route::UploadsStart { repo } => {
            if method != Method::POST {
                return oci_error(StatusCode::METHOD_NOT_ALLOWED, "UNSUPPORTED", "use POST");
            }
            handle_upload_start(&app.reg, &peer, &headers, repo, &query, body).await
        }
        Route::UploadSession { repo, uuid } => match method {
            Method::GET => handle_upload_status(&app.reg, &peer, &headers, repo, uuid).await,
            Method::PATCH => handle_upload_patch(&app.reg, &peer, &headers, repo, uuid, body).await,
            Method::PUT => {
                handle_upload_put(&app.reg, &peer, &headers, repo, uuid, &query, body).await
            }
            Method::DELETE => handle_upload_delete(&app.reg, &peer, &headers, repo, uuid).await,
            _ => oci_error(
                StatusCode::METHOD_NOT_ALLOWED,
                "UNSUPPORTED",
                "unsupported method for blob upload",
            ),
        },
        Route::Blob { repo, digest } => match method {
            Method::HEAD => handle_blob_get(&app.reg, &peer, &headers, repo, digest, true).await,
            Method::GET => handle_blob_get(&app.reg, &peer, &headers, repo, digest, false).await,
            Method::DELETE => handle_blob_delete(&app.reg, &peer, &headers, repo, digest).await,
            _ => oci_error(
                StatusCode::METHOD_NOT_ALLOWED,
                "UNSUPPORTED",
                "unsupported method for blob",
            ),
        },
        Route::Manifest { repo, reference } => match method {
            Method::HEAD => {
                handle_manifest_get(&app.reg, &peer, &headers, repo, reference, true).await
            }
            Method::GET => {
                handle_manifest_get(&app.reg, &peer, &headers, repo, reference, false).await
            }
            Method::PUT => {
                handle_manifest_put(&app.reg, &peer, &headers, repo, reference, body).await
            }
            Method::DELETE => {
                handle_manifest_delete(&app.reg, &peer, &headers, repo, reference).await
            }
            _ => oci_error(
                StatusCode::METHOD_NOT_ALLOWED,
                "UNSUPPORTED",
                "unsupported method for manifest",
            ),
        },
    }
}

async fn handle_tags_list(
    state: &RegistryState,
    peer: &PeerCert,
    headers: &HeaderMap,
    repo: &str,
    query: &HashMap<String, String>,
) -> Response {
    let scope = format!("repository:{repo}:pull");
    let auth = match authenticate_request(state, peer, headers, Some(&scope)) {
        Ok(a) => a,
        Err(resp) => return resp,
    };
    if let Err(resp) = authorize_repo(state, &auth, headers, repo, Action::Pull) {
        return resp;
    }
    let tags = match state.storage.list_tags(repo).await {
        Ok(t) => t,
        Err(e) => return oci_error(StatusCode::INTERNAL_SERVER_ERROR, "UNKNOWN", e),
    };
    let names: Vec<String> = tags.into_iter().map(|t| t.tag).collect();
    let (page, next_link) = paginate(&names, query, &format!("/v2/{repo}/tags/list"));
    let mut resp = (
        StatusCode::OK,
        axum::Json(serde_json::json!({
            "name": repo,
            "tags": page,
        })),
    )
        .into_response();
    if let Some(link) = next_link
        && let Ok(val) = HeaderValue::from_str(&link)
    {
        resp.headers_mut().insert(LINK, val);
    }
    with_v2_header(resp)
}

async fn handle_referrers(
    state: &RegistryState,
    peer: &PeerCert,
    headers: &HeaderMap,
    repo: &str,
    digest: &str,
    query: &HashMap<String, String>,
) -> Response {
    let scope = format!("repository:{repo}:pull");
    let auth = match authenticate_request(state, peer, headers, Some(&scope)) {
        Ok(a) => a,
        Err(resp) => return resp,
    };
    if let Err(resp) = authorize_repo(state, &auth, headers, repo, Action::Pull) {
        return resp;
    }
    if !digest.starts_with("sha256:") || digest.len() != 71 {
        return oci_error(
            StatusCode::BAD_REQUEST,
            "DIGEST_INVALID",
            "referrers subject must be a sha256 digest",
        );
    }
    let filter_type = query.get("artifactType").map(String::as_str);
    let referrers = match state
        .storage
        .list_referrers(repo, digest, filter_type)
        .await
    {
        Ok(r) => r,
        Err(e) => return oci_error(StatusCode::INTERNAL_SERVER_ERROR, "UNKNOWN", e),
    };
    let descriptors: Vec<serde_json::Value> = referrers
        .into_iter()
        .map(|m| {
            let mut d = serde_json::json!({
                "mediaType": m.media_type,
                "digest": m.digest,
                "size": m.size,
            });
            if let Some(at) = m.artifact_type {
                d["artifactType"] = serde_json::Value::String(at);
            }
            if !m.annotations.is_empty() {
                d["annotations"] = serde_json::to_value(m.annotations).unwrap_or_default();
            }
            d
        })
        .collect();
    let index = serde_json::json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.index.v1+json",
        "manifests": descriptors,
    });
    let bytes = serde_json::to_vec(&index).unwrap_or_default();
    let mut resp = Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "application/vnd.oci.image.index.v1+json")
        .header(CONTENT_LENGTH, bytes.len())
        .body(Body::from(bytes))
        .unwrap();
    if filter_type.is_some() {
        resp.headers_mut()
            .insert(OCI_FILTERS_HEADER, HeaderValue::from_static("artifactType"));
    }
    with_v2_header(resp)
}

async fn handle_upload_start(
    state: &RegistryState,
    peer: &PeerCert,
    headers: &HeaderMap,
    repo: &str,
    query: &HashMap<String, String>,
    body: Body,
) -> Response {
    let scope = format!("repository:{repo}:pull,push");
    let auth = match authenticate_request(state, peer, headers, Some(&scope)) {
        Ok(a) => a,
        Err(resp) => return resp,
    };
    if let Err(resp) = authorize_repo(state, &auth, headers, repo, Action::Push) {
        return resp;
    }

    // Cross-repository blob mount: ?mount=<digest>&from=<source_repo>
    if let (Some(mount), Some(from)) = (query.get("mount"), query.get("from"))
        && validate_repo(from).is_ok()
        && auth::authorize(&state.store, &auth, from, Action::Pull).is_ok()
        && let Ok(Some(_)) = state.storage.head_blob(mount).await
    {
        let location = format!("/v2/{repo}/blobs/{mount}");
        let resp = Response::builder()
            .status(StatusCode::CREATED)
            .header(LOCATION, location)
            .header(DIGEST_HEADER, mount)
            .header(CONTENT_LENGTH, 0)
            .body(Body::empty())
            .unwrap();
        return with_v2_header(resp);
    }

    // Monolithic POST upload: ?digest=<digest>
    if let Some(digest) = query.get("digest") {
        let uuid = match state.storage.create_upload(repo).await {
            Ok(u) => u,
            Err(e) => return oci_error(StatusCode::INTERNAL_SERVER_ERROR, "UNKNOWN", e),
        };
        if let Err(resp) = stream_into_upload(state, repo, &uuid, body, None).await {
            let _ = state.storage.abort_upload(repo, &uuid).await;
            return resp;
        }
        return finish_upload(state, repo, &uuid, digest).await;
    }

    let uuid = match state.storage.create_upload(repo).await {
        Ok(u) => u,
        Err(e) => return oci_error(StatusCode::INTERNAL_SERVER_ERROR, "UNKNOWN", e),
    };
    let location = format!("/v2/{repo}/blobs/uploads/{uuid}");
    let resp = Response::builder()
        .status(StatusCode::ACCEPTED)
        .header(LOCATION, location)
        .header(UPLOAD_UUID_HEADER, &uuid)
        .header(RANGE, "0-0")
        .header(CONTENT_LENGTH, 0)
        .body(Body::empty())
        .unwrap();
    with_v2_header(resp)
}

async fn handle_upload_status(
    state: &RegistryState,
    peer: &PeerCert,
    headers: &HeaderMap,
    repo: &str,
    uuid: &str,
) -> Response {
    let scope = format!("repository:{repo}:pull,push");
    let auth = match authenticate_request(state, peer, headers, Some(&scope)) {
        Ok(a) => a,
        Err(resp) => return resp,
    };
    if let Err(resp) = authorize_repo(state, &auth, headers, repo, Action::Push) {
        return resp;
    }
    let Some((_, len)) = (match state.storage.upload_info(repo, uuid).await {
        Ok(v) => v,
        Err(e) => return oci_error(StatusCode::INTERNAL_SERVER_ERROR, "UNKNOWN", e),
    }) else {
        return oci_error(
            StatusCode::NOT_FOUND,
            "BLOB_UPLOAD_UNKNOWN",
            "blob upload unknown",
        );
    };
    let range = if len == 0 {
        "0-0".to_owned()
    } else {
        format!("0-{}", len - 1)
    };
    let resp = Response::builder()
        .status(StatusCode::NO_CONTENT)
        .header(LOCATION, format!("/v2/{repo}/blobs/uploads/{uuid}"))
        .header(UPLOAD_UUID_HEADER, uuid)
        .header(RANGE, range)
        .body(Body::empty())
        .unwrap();
    with_v2_header(resp)
}

async fn handle_upload_patch(
    state: &RegistryState,
    peer: &PeerCert,
    headers: &HeaderMap,
    repo: &str,
    uuid: &str,
    body: Body,
) -> Response {
    let scope = format!("repository:{repo}:pull,push");
    let auth = match authenticate_request(state, peer, headers, Some(&scope)) {
        Ok(a) => a,
        Err(resp) => return resp,
    };
    if let Err(resp) = authorize_repo(state, &auth, headers, repo, Action::Push) {
        return resp;
    }
    let expected_start = match parse_content_range_start(headers) {
        Ok(v) => v,
        Err(e) => return oci_error(StatusCode::RANGE_NOT_SATISFIABLE, "BLOB_UPLOAD_INVALID", e),
    };
    let new_len = match stream_into_upload(state, repo, uuid, body, expected_start).await {
        Ok(l) => l,
        Err(resp) => return resp,
    };
    let range = if new_len == 0 {
        "0-0".to_owned()
    } else {
        format!("0-{}", new_len - 1)
    };
    let resp = Response::builder()
        .status(StatusCode::ACCEPTED)
        .header(LOCATION, format!("/v2/{repo}/blobs/uploads/{uuid}"))
        .header(UPLOAD_UUID_HEADER, uuid)
        .header(RANGE, range)
        .header(CONTENT_LENGTH, 0)
        .body(Body::empty())
        .unwrap();
    with_v2_header(resp)
}

async fn handle_upload_put(
    state: &RegistryState,
    peer: &PeerCert,
    headers: &HeaderMap,
    repo: &str,
    uuid: &str,
    query: &HashMap<String, String>,
    body: Body,
) -> Response {
    let scope = format!("repository:{repo}:pull,push");
    let auth = match authenticate_request(state, peer, headers, Some(&scope)) {
        Ok(a) => a,
        Err(resp) => return resp,
    };
    if let Err(resp) = authorize_repo(state, &auth, headers, repo, Action::Push) {
        return resp;
    }
    let Some(digest) = query.get("digest") else {
        return oci_error(
            StatusCode::BAD_REQUEST,
            "DIGEST_INVALID",
            "missing digest query parameter",
        );
    };
    let expected_start = match parse_content_range_start(headers) {
        Ok(v) => v,
        Err(e) => return oci_error(StatusCode::RANGE_NOT_SATISFIABLE, "BLOB_UPLOAD_INVALID", e),
    };
    if let Err(resp) = stream_into_upload(state, repo, uuid, body, expected_start).await {
        return resp;
    }
    finish_upload(state, repo, uuid, digest).await
}

async fn handle_upload_delete(
    state: &RegistryState,
    peer: &PeerCert,
    headers: &HeaderMap,
    repo: &str,
    uuid: &str,
) -> Response {
    let scope = format!("repository:{repo}:pull,push");
    let auth = match authenticate_request(state, peer, headers, Some(&scope)) {
        Ok(a) => a,
        Err(resp) => return resp,
    };
    if let Err(resp) = authorize_repo(state, &auth, headers, repo, Action::Push) {
        return resp;
    }
    match state.storage.abort_upload(repo, uuid).await {
        Ok(true) => with_v2_header(StatusCode::NO_CONTENT.into_response()),
        Ok(false) => oci_error(
            StatusCode::NOT_FOUND,
            "BLOB_UPLOAD_UNKNOWN",
            "blob upload unknown",
        ),
        Err(e) => oci_error(StatusCode::INTERNAL_SERVER_ERROR, "UNKNOWN", e),
    }
}

#[allow(clippy::result_large_err)]
async fn stream_into_upload(
    state: &RegistryState,
    repo: &str,
    uuid: &str,
    body: Body,
    mut expected_start: Option<u64>,
) -> Result<u64, Response> {
    let Some((_, mut current_len)) = state
        .storage
        .upload_info(repo, uuid)
        .await
        .map_err(|e| oci_error(StatusCode::INTERNAL_SERVER_ERROR, "UNKNOWN", e))?
    else {
        return Err(oci_error(
            StatusCode::NOT_FOUND,
            "BLOB_UPLOAD_UNKNOWN",
            "blob upload unknown",
        ));
    };
    if let Some(start) = expected_start
        && start != current_len
    {
        return Err(oci_error(
            StatusCode::RANGE_NOT_SATISFIABLE,
            "BLOB_UPLOAD_INVALID",
            format!("expected offset {current_len}, got {start}"),
        ));
    }
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| {
            oci_error(
                StatusCode::BAD_REQUEST,
                "BLOB_UPLOAD_INVALID",
                format!("reading upload body: {e}"),
            )
        })?;
        if chunk.is_empty() {
            continue;
        }
        match state
            .storage
            .append_upload(repo, uuid, &chunk, expected_start.take())
            .await
        {
            Ok(Some(len)) => current_len = len,
            Ok(None) => {
                return Err(oci_error(
                    StatusCode::NOT_FOUND,
                    "BLOB_UPLOAD_UNKNOWN",
                    "blob upload unknown",
                ));
            }
            Err(e) if e.starts_with("RANGE_INVALID:") => {
                return Err(oci_error(
                    StatusCode::RANGE_NOT_SATISFIABLE,
                    "BLOB_UPLOAD_INVALID",
                    e,
                ));
            }
            Err(e) => return Err(oci_error(StatusCode::INTERNAL_SERVER_ERROR, "UNKNOWN", e)),
        }
    }
    Ok(current_len)
}

async fn finish_upload(state: &RegistryState, repo: &str, uuid: &str, digest: &str) -> Response {
    match state.storage.commit_upload(repo, uuid, digest).await {
        Ok(_size) => {
            let resp = Response::builder()
                .status(StatusCode::CREATED)
                .header(LOCATION, format!("/v2/{repo}/blobs/{digest}"))
                .header(DIGEST_HEADER, digest)
                .header(CONTENT_LENGTH, 0)
                .body(Body::empty())
                .unwrap();
            with_v2_header(resp)
        }
        Err(e) if e.starts_with("DIGEST_INVALID:") => {
            oci_error(StatusCode::BAD_REQUEST, "DIGEST_INVALID", e)
        }
        Err(e) if e.starts_with("BLOB_UPLOAD_UNKNOWN:") => {
            oci_error(StatusCode::NOT_FOUND, "BLOB_UPLOAD_UNKNOWN", e)
        }
        Err(e) => oci_error(StatusCode::INTERNAL_SERVER_ERROR, "UNKNOWN", e),
    }
}

async fn handle_blob_get(
    state: &RegistryState,
    peer: &PeerCert,
    headers: &HeaderMap,
    repo: &str,
    digest: &str,
    head_only: bool,
) -> Response {
    let scope = format!("repository:{repo}:pull");
    let auth = match authenticate_request(state, peer, headers, Some(&scope)) {
        Ok(a) => a,
        Err(resp) => return resp,
    };
    if let Err(resp) = authorize_repo(state, &auth, headers, repo, Action::Pull) {
        return resp;
    }
    if head_only {
        return match state.storage.head_blob(digest).await {
            Ok(Some(info)) => {
                let resp = Response::builder()
                    .status(StatusCode::OK)
                    .header(CONTENT_TYPE, "application/octet-stream")
                    .header(CONTENT_LENGTH, info.size)
                    .header(DIGEST_HEADER, &info.digest)
                    .header(ACCEPT_RANGES_HEADER, "bytes")
                    .body(Body::empty())
                    .unwrap();
                with_v2_header(resp)
            }
            Ok(None) => oci_error(StatusCode::NOT_FOUND, "BLOB_UNKNOWN", "blob unknown"),
            Err(e) => oci_error(StatusCode::INTERNAL_SERVER_ERROR, "UNKNOWN", e),
        };
    }

    let range = match parse_byte_range(headers) {
        Ok(r) => r,
        Err(e) => return oci_error(StatusCode::RANGE_NOT_SATISFIABLE, "BLOB_UNKNOWN", e),
    };
    match state.storage.get_blob(digest, range).await {
        Ok(Some((bytes, total))) => {
            let mut builder = Response::builder()
                .header(CONTENT_TYPE, "application/octet-stream")
                .header(CONTENT_LENGTH, bytes.len())
                .header(DIGEST_HEADER, digest)
                .header(ACCEPT_RANGES_HEADER, "bytes");
            if let Some((start, _)) = range {
                let end = start + bytes.len().saturating_sub(1) as u64;
                builder = builder
                    .status(StatusCode::PARTIAL_CONTENT)
                    .header(CONTENT_RANGE, format!("bytes {start}-{end}/{total}"));
            } else {
                builder = builder.status(StatusCode::OK);
            }
            with_v2_header(builder.body(Body::from(bytes)).unwrap())
        }
        Ok(None) => oci_error(StatusCode::NOT_FOUND, "BLOB_UNKNOWN", "blob unknown"),
        Err(e) if e.starts_with("RANGE_INVALID:") => {
            oci_error(StatusCode::RANGE_NOT_SATISFIABLE, "BLOB_UNKNOWN", e)
        }
        Err(e) => oci_error(StatusCode::INTERNAL_SERVER_ERROR, "UNKNOWN", e),
    }
}

async fn handle_blob_delete(
    state: &RegistryState,
    peer: &PeerCert,
    headers: &HeaderMap,
    repo: &str,
    digest: &str,
) -> Response {
    let scope = format!("repository:{repo}:pull,push");
    let auth = match authenticate_request(state, peer, headers, Some(&scope)) {
        Ok(a) => a,
        Err(resp) => return resp,
    };
    if let Err(resp) = authorize_repo(state, &auth, headers, repo, Action::Delete) {
        return resp;
    }
    match state.storage.delete_blob(digest).await {
        Ok(true) => with_v2_header(StatusCode::ACCEPTED.into_response()),
        Ok(false) => oci_error(StatusCode::NOT_FOUND, "BLOB_UNKNOWN", "blob unknown"),
        Err(e) => oci_error(StatusCode::INTERNAL_SERVER_ERROR, "UNKNOWN", e),
    }
}

async fn handle_manifest_get(
    state: &RegistryState,
    peer: &PeerCert,
    headers: &HeaderMap,
    repo: &str,
    reference: &str,
    head_only: bool,
) -> Response {
    let scope = format!("repository:{repo}:pull");
    let auth = match authenticate_request(state, peer, headers, Some(&scope)) {
        Ok(a) => a,
        Err(resp) => return resp,
    };
    if let Err(resp) = authorize_repo(state, &auth, headers, repo, Action::Pull) {
        return resp;
    }
    if head_only {
        return match state.storage.head_manifest(repo, reference).await {
            Ok(Some(meta)) => {
                let resp = Response::builder()
                    .status(StatusCode::OK)
                    .header(CONTENT_TYPE, &meta.media_type)
                    .header(CONTENT_LENGTH, meta.size)
                    .header(DIGEST_HEADER, &meta.digest)
                    .body(Body::empty())
                    .unwrap();
                with_v2_header(resp)
            }
            Ok(None) => oci_error(
                StatusCode::NOT_FOUND,
                "MANIFEST_UNKNOWN",
                "manifest unknown",
            ),
            Err(e) => oci_error(StatusCode::INTERNAL_SERVER_ERROR, "UNKNOWN", e),
        };
    }

    match state.storage.get_manifest(repo, reference).await {
        Ok(Some((meta, bytes))) => {
            let resp = Response::builder()
                .status(StatusCode::OK)
                .header(CONTENT_TYPE, &meta.media_type)
                .header(CONTENT_LENGTH, bytes.len())
                .header(DIGEST_HEADER, &meta.digest)
                .body(Body::from(bytes))
                .unwrap();
            with_v2_header(resp)
        }
        Ok(None) => oci_error(
            StatusCode::NOT_FOUND,
            "MANIFEST_UNKNOWN",
            "manifest unknown",
        ),
        Err(e) => oci_error(StatusCode::INTERNAL_SERVER_ERROR, "UNKNOWN", e),
    }
}

async fn handle_manifest_put(
    state: &RegistryState,
    peer: &PeerCert,
    headers: &HeaderMap,
    repo: &str,
    reference: &str,
    body: Body,
) -> Response {
    let scope = format!("repository:{repo}:pull,push");
    let auth = match authenticate_request(state, peer, headers, Some(&scope)) {
        Ok(a) => a,
        Err(resp) => return resp,
    };
    if let Err(resp) = authorize_repo(state, &auth, headers, repo, Action::Push) {
        return resp;
    }
    if !valid_manifest_ref(reference) {
        return oci_error(
            StatusCode::BAD_REQUEST,
            "TAG_INVALID",
            format!("invalid manifest reference {reference:?}"),
        );
    }
    let bytes = match axum::body::to_bytes(body, MAX_MANIFEST_BYTES).await {
        Ok(b) => b,
        Err(e) => {
            return oci_error(
                StatusCode::BAD_REQUEST,
                "MANIFEST_INVALID",
                format!("reading manifest body: {e}"),
            );
        }
    };
    let doc: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => {
            return oci_error(
                StatusCode::BAD_REQUEST,
                "MANIFEST_INVALID",
                format!("manifest is not valid JSON: {e}"),
            );
        }
    };
    let media_type = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.split(';').next().unwrap_or(s).trim().to_owned())
        .filter(|s| !s.is_empty() && s != "application/octet-stream")
        .or_else(|| {
            doc.get("mediaType")
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| "application/vnd.oci.image.manifest.v1+json".to_owned());

    match state
        .storage
        .put_manifest(repo, reference, &media_type, &bytes)
        .await
    {
        Ok(meta) => {
            let mut builder = Response::builder()
                .status(StatusCode::CREATED)
                .header(LOCATION, format!("/v2/{repo}/manifests/{}", meta.digest))
                .header(DIGEST_HEADER, &meta.digest)
                .header(CONTENT_LENGTH, 0);
            if let Some(subj) = &meta.subject_digest {
                builder = builder.header(OCI_SUBJECT_HEADER, subj);
            }
            with_v2_header(builder.body(Body::empty()).unwrap())
        }
        Err(e) if e.starts_with("DIGEST_INVALID:") => {
            oci_error(StatusCode::BAD_REQUEST, "DIGEST_INVALID", e)
        }
        Err(e) => oci_error(StatusCode::INTERNAL_SERVER_ERROR, "UNKNOWN", e),
    }
}

async fn handle_manifest_delete(
    state: &RegistryState,
    peer: &PeerCert,
    headers: &HeaderMap,
    repo: &str,
    reference: &str,
) -> Response {
    let scope = format!("repository:{repo}:pull,push");
    let auth = match authenticate_request(state, peer, headers, Some(&scope)) {
        Ok(a) => a,
        Err(resp) => return resp,
    };
    if let Err(resp) = authorize_repo(state, &auth, headers, repo, Action::Delete) {
        return resp;
    }
    match state.storage.delete_manifest(repo, reference).await {
        Ok(true) => with_v2_header(StatusCode::ACCEPTED.into_response()),
        Ok(false) => oci_error(
            StatusCode::NOT_FOUND,
            "MANIFEST_UNKNOWN",
            "manifest unknown",
        ),
        Err(e) => oci_error(StatusCode::INTERNAL_SERVER_ERROR, "UNKNOWN", e),
    }
}

fn valid_manifest_ref(reference: &str) -> bool {
    if let Some(hex) = reference.strip_prefix("sha256:") {
        return hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit());
    }
    !reference.is_empty()
        && reference.len() <= 128
        && !reference.starts_with('.')
        && !reference.starts_with('-')
        && reference
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

fn parse_content_range_start(headers: &HeaderMap) -> Result<Option<u64>, String> {
    let Some(val) = headers.get(CONTENT_RANGE) else {
        return Ok(None);
    };
    let s = val
        .to_str()
        .map_err(|_| "non-UTF-8 Content-Range header".to_owned())?
        .trim();
    let range = s.strip_prefix("bytes ").unwrap_or(s);
    let (start, _end) = range
        .split_once('-')
        .ok_or_else(|| format!("malformed Content-Range: {s}"))?;
    let start = start
        .parse::<u64>()
        .map_err(|_| format!("invalid Content-Range start: {s}"))?;
    Ok(Some(start))
}

fn parse_byte_range(headers: &HeaderMap) -> Result<Option<(u64, Option<u64>)>, String> {
    let Some(val) = headers.get(RANGE) else {
        return Ok(None);
    };
    let s = val
        .to_str()
        .map_err(|_| "non-UTF-8 Range header".to_owned())?
        .trim();
    let Some(spec) = s.strip_prefix("bytes=") else {
        return Err(format!("unsupported Range header: {s}"));
    };
    let (start_s, end_s) = spec
        .split_once('-')
        .ok_or_else(|| format!("malformed Range header: {s}"))?;
    let start = start_s
        .parse::<u64>()
        .map_err(|_| format!("invalid Range start: {s}"))?;
    let end = if end_s.is_empty() {
        None
    } else {
        let e = end_s
            .parse::<u64>()
            .map_err(|_| format!("invalid Range end: {s}"))?;
        if e < start {
            return Err(format!("inverted Range header: {s}"));
        }
        Some(e)
    };
    Ok(Some((start, end)))
}

fn paginate(
    items: &[String],
    query: &HashMap<String, String>,
    base_path: &str,
) -> (Vec<String>, Option<String>) {
    let start = match query.get("last") {
        Some(last) => match items.binary_search(last) {
            Ok(idx) => idx + 1,
            Err(idx) => idx,
        },
        None => 0,
    };
    let remaining = &items[start.min(items.len())..];
    let n = query.get("n").and_then(|v| v.parse::<usize>().ok());
    match n {
        Some(limit) if limit < remaining.len() => {
            let slice = remaining[..limit].to_vec();
            let link = slice
                .last()
                .map(|last| format!("<{base_path}?n={limit}&last={last}>; rel=\"next\""));
            (slice, link)
        }
        _ => (remaining.to_vec(), None),
    }
}
