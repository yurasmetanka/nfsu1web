//! Same-origin online APIs. Player credentials never enter game packets or URLs.
use crate::{
    handlers::AppState,
    store::{Player, Store, StoreError},
    throttle::{self, Client, LoginError},
};
use axum::{
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

type Error = (StatusCode, Json<Value>);
fn error(status: StatusCode, message: impl Into<String>) -> Error {
    (status, Json(json!({"error":message.into()})))
}
fn invalid(message: impl Into<String>) -> Error {
    error(StatusCode::BAD_REQUEST, message)
}
/// Refused requests keep their message; faults are logged and hidden.
fn store_error(e: StoreError) -> Error {
    match e {
        StoreError::Invalid(message) => invalid(message),
        StoreError::Internal(detail) => {
            eprintln!("[online] database: {detail}");
            error(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error")
        }
    }
}
fn bearer(headers: &HeaderMap) -> Result<&str, Error> {
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .filter(|v| v.len() <= 256)
        .ok_or_else(|| error(StatusCode::UNAUTHORIZED, "Authentication required"))
}
fn origin(headers: &HeaderMap) -> Result<(), Error> {
    crate::lan::check_lan_origin(headers).map_err(|(s, m)| error(s, m))
}
fn too_many(secs: u64) -> Error {
    error(
        StatusCode::TOO_MANY_REQUESTS,
        LoginError::Throttled(secs).message(),
    )
}
fn login(state: &AppState, client: IpAddr, token: &str) -> Result<Player, Error> {
    throttle::login_player(&state.store, client, token).map_err(|e| {
        let status = match e {
            LoginError::Throttled(_) => StatusCode::TOO_MANY_REQUESTS,
            LoginError::InvalidCredential | LoginError::Restricted => StatusCode::UNAUTHORIZED,
            LoginError::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        };
        (status, Json(json!({"error": e.message(), "code": e.code()})))
    })
}
fn player(state: &AppState, client: IpAddr, headers: &HeaderMap) -> Result<Player, Error> {
    login(state, client, bearer(headers)?)
}
fn admin(state: &AppState, client: IpAddr, headers: &HeaderMap) -> Result<(), Error> {
    origin(headers)?;
    let expected = state.admin_token.as_ref().as_ref().ok_or_else(|| {
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Admin access is not configured",
        )
    })?;
    let token = bearer(headers)?;
    throttle::ADMIN.check(client).map_err(too_many)?;
    let supplied = Sha256::digest(token.as_bytes());
    let expected = Sha256::digest(expected.as_bytes());
    if supplied
        .iter()
        .zip(expected.iter())
        .fold(0u8, |n, (a, b)| n | (a ^ b))
        != 0
    {
        throttle::ADMIN.fail(client, token);
        return Err(error(StatusCode::UNAUTHORIZED, "Invalid admin token"));
    }
    Ok(())
}
async fn db<T: Send + 'static>(
    store: Arc<Store>,
    f: impl FnOnce(&Store) -> crate::store::Result<T> + Send + 'static,
) -> Result<Json<T>, Error> {
    tokio::task::spawn_blocking(move || f(&store))
        .await
        .map_err(|_| error(StatusCode::INTERNAL_SERVER_ERROR, "Database task failed"))?
        .map(Json)
        .map_err(store_error)
}
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/admin", get(admin_page))
        .route("/api/online/identity", post(identity))
        .route("/api/online/rename", post(rename))
        .route("/api/online/news", get(news))
        .route("/api/online/leaderboard", get(leaderboard))
        .route("/api/online/stats", get(stats))
        .route("/api/online/records", get(records))
        .route("/api/online/report", post(report))
        .route("/api/admin/{kind}", get(admin_list))
        .route("/api/admin/{kind}/{id}", get(admin_detail))
        .route("/api/admin/action", post(admin_action))
        // A static route shadows `{kind}` for every method, so news needs its GET here.
        .route("/api/admin/news", get(admin_news).post(save_news))
        .layer(DefaultBodyLimit::max(32 * 1024))
        .layer(axum::middleware::map_response(
            |mut response: Response| async move {
                let h = response.headers_mut();
                h.insert("cache-control", "no-store".parse().unwrap());
                h.insert("x-content-type-options", "nosniff".parse().unwrap());
                h.insert("referrer-policy", "same-origin".parse().unwrap());
                h.insert("cross-origin-opener-policy", "same-origin".parse().unwrap());
                h.insert(
                    "cross-origin-embedder-policy",
                    "require-corp".parse().unwrap(),
                );
                response
            },
        ))
}
/// The admin token is typed into this page: forbid framing and every
/// script, style or connection source other than the page itself.
async fn admin_page() -> impl IntoResponse {
    ([("content-security-policy","default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"),
      ("x-frame-options","DENY")],
     Html(include_str!("admin.html")))
}
#[derive(Deserialize)]
struct IdentityInput {
    name: String,
    credential: Option<String>,
}
async fn identity(
    State(s): State<AppState>,
    Client(client): Client,
    headers: HeaderMap,
    Json(input): Json<IdentityInput>,
) -> Result<Json<Value>, Error> {
    origin(&headers)?;
    if let Some(credential) = &input.credential {
        let p = login(&s, client, credential)?;
        return Ok(Json(json!({"player_id": p.player_id, "name": p.name})));
    }
    {
        static LIMIT: OnceLock<Mutex<HashMap<IpAddr, (Instant, u32)>>> = OnceLock::new();
        let mut limits = LIMIT.get_or_init(Default::default).lock().unwrap();
        limits.retain(|_, (at, _)| at.elapsed() < Duration::from_secs(60));
        if limits.len() >= 4096 && !limits.contains_key(&client) {
            return Err(error(StatusCode::TOO_MANY_REQUESTS, "Try again shortly"));
        }
        let entry = limits.entry(client).or_insert((Instant::now(), 0));
        if entry.1 >= 60 {
            return Err(error(
                StatusCode::TOO_MANY_REQUESTS,
                "Too many new profiles; try again shortly",
            ));
        }
        entry.1 += 1;
    }
    let identity = db(s.store, move |store| store.identity(&input.name, None)).await?;
    Ok(Json(json!(identity.0)))
}
#[derive(Deserialize)]
struct NameInput {
    name: String,
}
async fn rename(
    State(s): State<AppState>,
    Client(client): Client,
    headers: HeaderMap,
    Json(input): Json<NameInput>,
) -> Result<impl IntoResponse, Error> {
    origin(&headers)?;
    let p = player(&s, client, &headers)?;
    db(s.store, move |store| store.rename(p.id, &input.name)).await
}
async fn news(State(s): State<AppState>) -> Result<impl IntoResponse, Error> {
    db(s.store, |store| store.news()).await
}
#[derive(Deserialize, Default)]
struct Page {
    #[serde(default)]
    mode: u8,
    #[serde(default)]
    offset: u32,
}
async fn leaderboard(
    State(s): State<AppState>,
    Query(p): Query<Page>,
) -> Result<impl IntoResponse, Error> {
    if p.mode > 4 || p.offset > 100_000 {
        return Err(invalid("Invalid leaderboard page"));
    }
    db(s.store, move |store| {
        store.leaderboard(p.mode, 50, p.offset)
    })
    .await
}
async fn stats(
    State(s): State<AppState>,
    Client(client): Client,
    headers: HeaderMap,
    Query(p): Query<Page>,
) -> Result<impl IntoResponse, Error> {
    let player = player(&s, client, &headers)?;
    if p.mode > 4 {
        return Err(invalid("Invalid mode"));
    }
    db(s.store, move |store| store.stats(player.id, p.mode)).await
}
async fn records(
    State(s): State<AppState>,
    Client(client): Client,
    headers: HeaderMap,
) -> Result<impl IntoResponse, Error> {
    let p = player(&s, client, &headers)?;
    db(s.store, move |store| store.records(p.id)).await
}
#[derive(Deserialize)]
struct ReportInput {
    target_name: String,
    reason: String,
    message_id: Option<i64>,
}
async fn report(
    State(s): State<AppState>,
    Client(client): Client,
    headers: HeaderMap,
    Json(input): Json<ReportInput>,
) -> Result<impl IntoResponse, Error> {
    origin(&headers)?;
    let p = player(&s, client, &headers)?;
    db(s.store, move |store| {
        let target = store.find_player(&input.target_name)?;
        let id = store.report(p.id, target.id, &input.reason, input.message_id)?;
        Ok(json!({"id":id}))
    })
    .await
}
#[derive(Deserialize, Default)]
struct Search {
    #[serde(default)]
    q: String,
}
async fn admin_news(
    state: State<AppState>,
    client: Client,
    headers: HeaderMap,
    query: Query<Search>,
) -> Result<Json<Value>, Error> {
    admin_list(state, client, headers, Path("news".into()), query).await
}

async fn admin_list(
    State(s): State<AppState>,
    Client(client): Client,
    headers: HeaderMap,
    Path(kind): Path<String>,
    Query(query): Query<Search>,
) -> Result<Json<Value>, Error> {
    admin(&s, client, &headers)?;
    if !["dashboard", "players", "reports", "races", "news", "audit"].contains(&kind.as_str()) {
        return Err(error(StatusCode::NOT_FOUND, "Unknown view"));
    }
    let presence = if kind == "dashboard" {
        Some(s.lan.online_presence().await)
    } else {
        None
    };
    let mut result = db(s.store, move |store| {
        store.admin_snapshot(&kind, &query.q, None)
    })
    .await?;
    if let Some(presence) = presence {
        result.0["presence"] = presence;
    }
    Ok(result)
}
async fn admin_detail(
    State(s): State<AppState>,
    Client(client): Client,
    headers: HeaderMap,
    Path((kind, id)): Path<(String, i64)>,
) -> Result<impl IntoResponse, Error> {
    admin(&s, client, &headers)?;
    if !["players", "reports", "races"].contains(&kind.as_str()) {
        return Err(error(StatusCode::NOT_FOUND, "Unknown view"));
    }
    db(s.store, move |store| {
        store.admin_snapshot(&kind, "", Some(id))
    })
    .await
}
#[derive(Deserialize)]
struct Action {
    action: String,
    player_id: Option<i64>,
    id: Option<i64>,
    reason: String,
    #[serde(default)]
    hours: u32,
}
async fn admin_action(
    State(s): State<AppState>,
    Client(client): Client,
    headers: HeaderMap,
    Json(action): Json<Action>,
) -> Result<Json<Value>, Error> {
    admin(&s, client, &headers)?;
    let kick = matches!(action.action.as_str(), "kick" | "ban")
        .then_some(action.player_id)
        .flatten();
    let reranks = matches!(action.action.as_str(), "ban" | "unban" | "invalidate_race");
    let result = db(s.store, move |store| {
        store.admin_action(
            &action.action,
            action.player_id,
            action.id,
            &action.reason,
            action.hours,
        )
    })
    .await?;
    if let Some(id) = kick {
        s.lan.kick(id).await;
    }
    if reranks {
        s.lan.refresh_online_stats().await;
    }
    Ok(result)
}
#[derive(Deserialize)]
struct NewsInput {
    id: Option<i64>,
    title: String,
    body: String,
    published: bool,
}
async fn save_news(
    State(s): State<AppState>,
    Client(client): Client,
    headers: HeaderMap,
    Json(input): Json<NewsInput>,
) -> Result<impl IntoResponse, Error> {
    admin(&s, client, &headers)?;
    db(s.store, move |store| {
        store.save_news(input.id, &input.title, &input.body, input.published)
    })
    .await
}
