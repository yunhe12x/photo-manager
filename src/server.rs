use std::collections::{HashMap, HashSet};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use anyhow::{Context, Result};
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio_util::io::ReaderStream;

use crate::catalog::{self, Catalog, Decision, ExportFormat, Photo, Review, SceneGroup};
use crate::ranking::{RankAction, RankingView};
use crate::scan::Plan;
use crate::{library, scan};

struct App {
    plan: Plan,
    catalog: Catalog,
    photo_indexes: HashMap<String, usize>,
}

#[derive(Clone, Default)]
struct Session {
    directory: Option<PathBuf>,
    progress: Arc<RwLock<String>>,
    app: Arc<RwLock<Option<Arc<App>>>>,
    opening: Arc<tokio::sync::Mutex<()>>,
    stop: Arc<tokio::sync::Notify>,
    chooser: bool,
}

struct AppState(Arc<App>);

impl axum::extract::FromRequestParts<Session> for AppState {
    type Rejection = StatusCode;
    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        session: &Session,
    ) -> Result<Self, StatusCode> {
        let app = session
            .app
            .read()
            .unwrap()
            .clone()
            .ok_or(StatusCode::CONFLICT)?;
        if parts
            .headers
            .get("x-catalog")
            .is_some_and(|h| h.as_bytes() != app.catalog.scanned_at.as_bytes())
        {
            return Err(StatusCode::CONFLICT);
        }
        Ok(Self(app))
    }
}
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
    fn new(plan: Plan, catalog: Catalog) -> Result<Arc<Self>> {
        library::index(&plan.state, &catalog)?;
        let photo_indexes = catalog
            .photos
            .iter()
            .enumerate()
            .map(|(i, p)| (p.id.clone(), i))
            .collect();
        Ok(Arc::new(Self {
            plan,
            catalog,
            photo_indexes,
        }))
    }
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
        review.eligible(
            group
                .members
                .iter()
                .map(|member| &self.catalog.photos[self.photo_indexes[&member.photo_id]]),
            self.catalog.settings.rank_unique,
        )
    }

    fn ensure_current(&self, photo: &Photo) -> ApiResult<()> {
        if !self
            .plan
            .is_current(&self.catalog)
            .map_err(ApiError::internal)?
        {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "索引已更新，请重新打开图库。".into(),
            ));
        }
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

pub async fn serve(
    initial: Option<(Plan, Catalog)>,
    port: u16,
    open: bool,
    directory: Option<PathBuf>,
) -> Result<()> {
    let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))
        .await
        .with_context(|| format!("binding the local review server on port {port}"))?;
    let host = listener.local_addr()?.to_string();
    let origin = format!("http://{host}");
    let mut secret = [0; 32];
    getrandom::fill(&mut secret)
        .map_err(|error| anyhow::anyhow!("creating a local session token: {error}"))?;
    let prefix = format!("/r/{}", blake3::hash(&secret).to_hex());
    let session = Session {
        directory,
        chooser: initial.is_none(),
        ..Default::default()
    };
    let url = format!(
        "{origin}{prefix}/{}",
        if session.directory.is_some() {
            "setup?open"
        } else if session.chooser {
            "setup"
        } else {
            ""
        }
    );
    if let Some((plan, catalog)) = initial {
        *session.app.write().unwrap() = Some(App::new(plan, catalog)?);
    }
    let stop = session.stop.clone();
    let router = Router::new()
        .route(
            &format!("{prefix}/icon.svg"),
            get(|| async { asset("image/svg+xml", include_str!("../ui/icon.svg")) }),
        )
        .route(
            &format!("{prefix}/api/progress"),
            get(|State(s): State<Session>| async move { Json(s.progress.read().unwrap().clone()) }),
        )
        .route(
            &format!("{prefix}/api/duplicates"),
            get(duplicates).post(cleanup),
        )
        .route(
            &format!("{prefix}/setup"),
            get(|| async { asset("text/html; charset=utf-8", include_str!("../ui/setup.html")) }),
        )
        .route(
            &format!("{prefix}/setup.js"),
            get(|| async {
                asset(
                    "text/javascript; charset=utf-8",
                    include_str!("../ui/setup.js"),
                )
            }),
        )
        .route(
            &format!("{prefix}/api/open"),
            get(last_folder).post(open_folder),
        )
        .route(
            &format!("{prefix}/api/quit"),
            post(|State(session): State<Session>| async move {
                session.stop.notify_one();
                StatusCode::OK
            }),
        )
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
        .route(&format!("{prefix}/api/stars/{{id}}"), put(stars))
        .route(&format!("{prefix}/api/decision/{{id}}"), put(update))
        .route(
            &format!("{prefix}/api/ranking/{{id}}"),
            get(ranking).put(update_ranking),
        )
        .route(&format!("{prefix}/api/export/{{format}}"), get(export))
        .route(&format!("{prefix}/media/{{id}}/{{kind}}"), get(media))
        .with_state(session)
        .layer(DefaultBodyLimit::max(8192))
        .layer(middleware::from_fn_with_state(
            Address { host, origin },
            local_only,
        ));

    println!("Review URL: {url}");
    eprintln!("Press Ctrl+C to close the review server.");
    if open && let Err(error) = open_browser(&url) {
        eprintln!("Open the review URL in your browser ({error}).");
    }
    axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            tokio::select! {_ = shutdown()=>{}, _ = stop.notified()=>{} }
        })
        .await?;
    Ok(())
}

fn open_browser(url: &str) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("/usr/bin/open")
            .arg(url)
            .spawn()
            .map(|_| ())
    }
    #[cfg(not(target_os = "macos"))]
    {
        webbrowser::open(url)
    }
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
    ratings: HashMap<String, u8>,
    chooser: bool,
    records: &'a std::path::Path,
}

async fn state(AppState(app): AppState, State(session): State<Session>) -> ApiResult<Response> {
    let path = app.plan.state.join("review.json");
    let records = app.plan.state.clone();
    let (review, ratings) =
        blocking(move || Ok((Review::read(&path)?, library::ratings(&records)?))).await?;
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
        ratings,
        chooser: session.chooser,
        records: &app.plan.state,
    })
    .into_response())
}

#[derive(Deserialize, Serialize)]
struct Change {
    decision: Decision,
}

async fn update(
    AppState(app): AppState,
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

async fn ranking(AppState(app): AppState, Path(id): Path<String>) -> ApiResult<Json<RankingView>> {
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
    AppState(app): AppState,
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
            review.rankings.entry(id).or_default().apply(
                &eligible,
                action,
                app.catalog.settings.rank_unique,
            )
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

async fn export(
    AppState(app): AppState,
    Path(format): Path<String>,
    Query(query): Query<library::Filter>,
) -> ApiResult<Response> {
    let (format, mime, filename) = match format.as_str() {
        "paths" => (
            ExportFormat::Paths,
            "text/plain; charset=utf-8",
            "attachment; filename=photo-paths.txt",
        ),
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
        let rows = library::select(&app.plan.state, &app.catalog, &review, &query)?;
        catalog::export(&app.catalog, &rows, format, &mut bytes)?;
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
    AppState(app): AppState,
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

#[derive(Deserialize)]
struct Folder {
    directory: PathBuf,
    refresh: bool,
}

async fn last_folder(State(session): State<Session>) -> ApiResult<Json<String>> {
    if !session.chooser {
        return Err(ApiError::not_found());
    }
    if session.app.read().unwrap().is_none()
        && let Some(p) = session.directory
    {
        return Ok(Json(p.to_string_lossy().into_owned()));
    }
    let path = scan::home()
        .map_err(ApiError::internal)?
        .join("recent.json");
    Ok(Json(
        catalog::read_json(&path)
            .map_err(ApiError::internal)?
            .unwrap_or_default(),
    ))
}

async fn open_folder(
    State(session): State<Session>,
    Json(folder): Json<Folder>,
) -> ApiResult<StatusCode> {
    if !session.chooser {
        return Err(ApiError::not_found());
    }
    let _guard = session
        .opening
        .try_lock()
        .map_err(|_| ApiError(StatusCode::CONFLICT, "正在扫描另一个目录。".into()))?;
    let progress = session.progress.clone();
    progress.write().unwrap().clear();
    let app = tokio::task::spawn_blocking(move || -> Result<_> {
        anyhow::ensure!(
            folder.directory.is_absolute(),
            "请输入完整的本地路径或已挂载的共享目录。"
        );
        let records = scan::local_state(&folder.directory)?;
        let plan = Plan::open(&folder.directory, Some(&records))?;
        let existing = if folder.refresh {
            None
        } else {
            plan.catalog_for_review()?
        };
        let catalog = match existing {
            Some(c) if c.settings.recursive => c,
            _ => scan::run_with_progress(
                &plan,
                &scan::Options {
                    rank_unique: true,
                    recursive: true,
                    threshold: scan::DEFAULT_THRESHOLD,
                    window_seconds: scan::DEFAULT_WINDOW_SECONDS,
                    jobs: 4,
                    rebuild: false,
                    model: None,
                },
                |status| *progress.write().unwrap() = status,
            )?,
        };
        catalog::write_json(&scan::home()?.join("recent.json"), &folder.directory, false)?;
        App::new(plan, catalog)
    })
    .await
    .map_err(ApiError::internal)?
    .map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    *session.app.write().unwrap() = Some(app);
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Stars {
    stars: u8,
}

async fn stars(
    AppState(app): AppState,
    Path(id): Path<String>,
    Json(input): Json<Stars>,
) -> ApiResult<StatusCode> {
    if input.stars > 5 {
        return Err(ApiError(StatusCode::BAD_REQUEST, "星级应为 0 到 5".into()));
    }
    tokio::task::spawn_blocking(move || {
        let p = app.photo(&id)?;
        app.ensure_current(p)?;
        library::rate(&app.plan, p, input.stars).map_err(ApiError::internal)?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
    .map_err(ApiError::internal)?
}

async fn duplicates(AppState(app): AppState) -> ApiResult<Json<serde_json::Value>> {
    blocking(move || crate::dedupe::report(&app.plan, &app.catalog).map(Json)).await
}

#[derive(Deserialize)]
struct Cleanup {
    token: String,
    restore: bool,
}

async fn cleanup(
    State(session): State<Session>,
    AppState(app): AppState,
    Json(input): Json<Cleanup>,
) -> ApiResult<StatusCode> {
    if !session.chooser || app.catalog.settings.model.is_some() {
        return Err(ApiError::not_found());
    }
    let _guard = session
        .opening
        .try_lock()
        .map_err(|_| ApiError(StatusCode::CONFLICT, "图库正在更新。".into()))?;
    let updated = tokio::task::spawn_blocking(move || -> Result<_> {
        use crate::dedupe::{self, Action};
        anyhow::ensure!(app.plan.is_current(&app.catalog)?, "请重新打开图库。");
        let action = if input.restore {
            Action::Restore
        } else {
            Action::Quarantine
        };
        dedupe::run(&app.plan, action, false, Some(&input.token))?;
        let catalog = app.plan.catalog_for_review()?.context("请更新索引。")?;
        App::new(app.plan.clone(), catalog)
    })
    .await
    .map_err(ApiError::internal)?
    .map_err(|e| ApiError(StatusCode::CONFLICT, format!("{e:#}")))?;
    *session.app.write().unwrap() = Some(updated);
    Ok(StatusCode::NO_CONTENT)
}
