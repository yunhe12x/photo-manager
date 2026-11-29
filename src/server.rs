use std::collections::{HashMap, HashSet};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio_util::io::ReaderStream;

use crate::catalog::{self, Catalog, Decision, ExportFormat, Photo, Review, SceneGroup};
use crate::ranking::{RankAction, RankingView};
use crate::scan::Plan;

struct App {
    plan: Plan,
    catalog: Catalog,
    photo_indexes: HashMap<String, usize>,
}

type AppState = State<Arc<App>>;
type ApiResult<T> = Result<T, ApiError>;

struct ApiError(StatusCode, String);

impl ApiError {
    fn internal(error: impl std::fmt::Display) -> Self {
        eprintln!("Review request failed ({error}).");
        Self(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not read or save the review records.".to_owned(),
        )
    }

    fn not_found() -> Self {
        Self(
            StatusCode::NOT_FOUND,
            "Photo or preview is unavailable. Rescan the plan to refresh it.".to_owned(),
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(serde_json::json!({ "error": self.1 }))).into_response()
    }
}

impl App {
    fn photo(&self, id: &str) -> ApiResult<&Photo> {
        let index = self.photo_indexes.get(id).ok_or_else(ApiError::not_found)?;
        Ok(&self.catalog.photos[*index])
    }

    fn group(&self, id: &str) -> ApiResult<&SceneGroup> {
        self.catalog
            .groups
            .iter()
            .find(|group| group.id == id)
            .ok_or_else(ApiError::not_found)
    }

    fn eligible<'a>(&'a self, group: &SceneGroup, review: &Review) -> Vec<&'a Photo> {
        group
            .members
            .iter()
            .map(|member| &self.catalog.photos[self.photo_indexes[&member.photo_id]])
            .filter(|photo| review.decision(photo) != Decision::Reject)
            .collect()
    }

    fn ensure_current(&self, photo: &Photo) -> ApiResult<()> {
        catalog::open_current_photo(&self.plan.root, photo)
            .map(|_| ())
            .map_err(|_| {
                ApiError(
                    StatusCode::CONFLICT,
                    "The photo changed or is unavailable. Rescan the plan before reviewing it."
                        .to_owned(),
                )
            })
    }
}

#[derive(Clone)]
struct Address {
    host: String,
    origin: String,
}

pub async fn serve(plan: Plan, catalog: Catalog, port: u16, open: bool) -> Result<()> {
    let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))
        .await
        .with_context(|| format!("binding the local review server on port {port}"))?;
    let host = listener.local_addr()?.to_string();
    let origin = format!("http://{host}");
    let mut secret = [0; 32];
    getrandom::fill(&mut secret)
        .map_err(|error| anyhow::anyhow!("creating a local session token: {error}"))?;
    let prefix = format!("/r/{}", blake3::hash(&secret).to_hex());
    let url = format!("{origin}{prefix}/");
    let photo_indexes = catalog
        .photos
        .iter()
        .enumerate()
        .map(|(index, photo)| (photo.id.clone(), index))
        .collect();
    let app = Arc::new(App {
        plan,
        catalog,
        photo_indexes,
    });
    let router = Router::new()
        .route(
            &format!("{prefix}/"),
            get(|| async { asset("text/html; charset=utf-8", include_str!("../ui/index.html")) }),
        )
        .route(
            &format!("{prefix}/style.css"),
            get(|| async { asset("text/css; charset=utf-8", include_str!("../ui/style.css")) }),
        )
        .route(
            &format!("{prefix}/app.js"),
            get(|| async {
                asset(
                    "text/javascript; charset=utf-8",
                    include_str!("../ui/app.js"),
                )
            }),
        )
        .route(&format!("{prefix}/api/state"), get(state))
        .route(&format!("{prefix}/api/decision/{{id}}"), put(update))
        .route(
            &format!("{prefix}/api/ranking/{{id}}"),
            get(ranking).put(update_ranking),
        )
        .route(&format!("{prefix}/api/export/{{format}}"), get(export))
        .route(&format!("{prefix}/media/{{id}}/{{kind}}"), get(media))
        .with_state(app)
        .layer(DefaultBodyLimit::max(1024))
        .layer(middleware::from_fn_with_state(
            Address { host, origin },
            local_only,
        ));

    println!("Review URL: {url}");
    eprintln!("Press Ctrl+C to close the review server.");
    if open && let Err(error) = webbrowser::open(&url) {
        eprintln!("Open the review URL in your browser ({error}).");
    }
    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown())
        .await?;
    Ok(())
}

async fn shutdown() {
    if let Err(error) = tokio::signal::ctrl_c().await {
        eprintln!("Could not listen for Ctrl+C ({error}).");
    }
}

async fn local_only(State(address): State<Address>, request: Request, next: Next) -> Response {
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|value| value.to_str().ok());
    let external_origin = request
        .headers()
        .get(header::ORIGIN)
        .is_some_and(|value| value.as_bytes() != address.origin.as_bytes());
    if host != Some(address.host.as_str()) || external_origin {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(
        "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; connect-src 'self'; base-uri 'none'; frame-ancestors 'none'",
    ));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers
        .entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-store"));
    response
}

fn asset(mime: &'static str, body: &'static str) -> impl IntoResponse {
    ([(header::CONTENT_TYPE, mime)], body)
}

#[derive(Serialize)]
struct StatePayload<'a> {
    catalog: &'a Catalog,
    decisions: HashMap<&'a str, Decision>,
    originals: HashSet<&'a str>,
}

async fn state(State(app): AppState) -> ApiResult<Response> {
    let path = app.plan.state.join("review.json");
    let review = blocking(move || Review::read(&path)).await?;
    let decisions = app
        .catalog
        .photos
        .iter()
        .filter_map(|photo| {
            let decision = review.decision(photo);
            (decision != Decision::Pending).then_some((photo.id.as_str(), decision))
        })
        .collect();
    let originals = app
        .catalog
        .photos
        .iter()
        .filter_map(|photo| photo.format.browser_mime().map(|_| photo.id.as_str()))
        .collect();
    Ok(Json(StatePayload {
        catalog: &app.catalog,
        decisions,
        originals,
    })
    .into_response())
}

#[derive(Deserialize, Serialize)]
struct Change {
    decision: Decision,
}

async fn update(
    State(app): AppState,
    Path(id): Path<String>,
    Json(change): Json<Change>,
) -> ApiResult<Json<Change>> {
    tokio::task::spawn_blocking(move || {
        let photo = app.photo(&id)?;
        app.ensure_current(photo)?;
        Review::update(&app.plan.state, photo, change.decision).map_err(ApiError::internal)?;
        Ok(Json(change))
    })
    .await
    .map_err(ApiError::internal)?
}

async fn ranking(State(app): AppState, Path(id): Path<String>) -> ApiResult<Json<RankingView>> {
    tokio::task::spawn_blocking(move || {
        let group = app.group(&id)?;
        let review =
            Review::read(&app.plan.state.join("review.json")).map_err(ApiError::internal)?;
        Ok(Json(
            review.ranking(&group.id, &app.eligible(group, &review)),
        ))
    })
    .await
    .map_err(ApiError::internal)?
}

async fn update_ranking(
    State(app): AppState,
    Path(id): Path<String>,
    Json(action): Json<RankAction>,
) -> ApiResult<Json<RankingView>> {
    tokio::task::spawn_blocking(move || {
        let group = app.group(&id)?;
        if let RankAction::Compare { left, right, .. } = &action {
            app.ensure_current(app.photo(left)?)?;
            app.ensure_current(app.photo(right)?)?;
        }
        let ranking = Review::edit(&app.plan.state, |review| {
            let eligible = app.eligible(group, review);
            review
                .rankings
                .entry(id)
                .or_default()
                .apply(&eligible, action)
        })
        .map_err(ApiError::internal)?;
        ranking.map(Json).ok_or_else(|| {
            ApiError(
                StatusCode::PRECONDITION_FAILED,
                "The comparison has changed. Load the current scene ranking.".to_owned(),
            )
        })
    })
    .await
    .map_err(ApiError::internal)?
}

#[derive(Deserialize)]
struct ExportQuery {
    decision: Option<Decision>,
}

async fn export(
    State(app): AppState,
    Path(format): Path<String>,
    Query(query): Query<ExportQuery>,
) -> ApiResult<Response> {
    let (format, mime, filename) = match format.as_str() {
        "csv" => (
            ExportFormat::Csv,
            "text/csv; charset=utf-8",
            "attachment; filename=photo-decisions.csv",
        ),
        "json" => (
            ExportFormat::Json,
            "application/json",
            "attachment; filename=photo-decisions.json",
        ),
        _ => return Err(ApiError::not_found()),
    };
    let bytes = blocking(move || {
        let review = Review::read(&app.plan.state.join("review.json"))?;
        let mut bytes = Vec::new();
        catalog::export(&app.catalog, &review, query.decision, format, &mut bytes)?;
        Ok(bytes)
    })
    .await?;
    Ok((
        [
            (header::CONTENT_TYPE, mime),
            (header::CONTENT_DISPOSITION, filename),
        ],
        bytes,
    )
        .into_response())
}

async fn media(
    State(app): AppState,
    Path((id, kind)): Path<(String, String)>,
) -> ApiResult<Response> {
    let photo = app.photo(&id)?;
    match kind.as_str() {
        "thumb" | "preview" => {
            preview(catalog::preview_path(
                &app.plan.state,
                photo,
                kind == "thumb",
            ))
            .await
        }
        "original" => {
            let mime = photo
                .format
                .browser_mime()
                .ok_or_else(ApiError::not_found)?;
            let root = app.plan.root.clone();
            let photo = photo.clone();
            let bytes = photo.stamp.bytes;
            let file =
                tokio::task::spawn_blocking(move || catalog::open_current_photo(&root, &photo))
                    .await
                    .map_err(ApiError::internal)?
                    .map_err(|_| ApiError::not_found())?;
            Ok(stream(tokio::fs::File::from_std(file), mime, bytes))
        }
        _ => Err(ApiError::not_found()),
    }
}

async fn preview(path: PathBuf) -> ApiResult<Response> {
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|_| ApiError::not_found())?;
    let bytes = file.metadata().await.map_err(ApiError::internal)?.len();
    let mut response = stream(file, "image/jpeg", bytes);
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=3600"),
    );
    Ok(response)
}

fn stream(file: tokio::fs::File, mime: &'static str, bytes: u64) -> Response {
    let mut response =
        Body::from_stream(ReaderStream::with_capacity(file, 128 * 1024)).into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(bytes));
    response
}

async fn blocking<T: Send + 'static>(
    job: impl FnOnce() -> Result<T> + Send + 'static,
) -> ApiResult<T> {
    tokio::task::spawn_blocking(job)
        .await
        .map_err(ApiError::internal)?
        .map_err(ApiError::internal)
}
