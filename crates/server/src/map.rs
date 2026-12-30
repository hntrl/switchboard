//! The map: a page at `/map` that draws what's defined here and replays the log, and the reads it
//! needs beside `/live`. Only the page itself can make them, and none of them writes.

use std::sync::Arc;

use axum::extract::{Path, Query, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use switchboard_dialect::ast::{Select, Statement};
use switchboard_dialect::parse;
use switchboard_mcp_events::Listeners;
use switchboard_store::{Error, Outcome};

use crate::live::{check_origin, only_select};
use crate::sql;

const PAGE: &str = include_str!("../page/index.html");

const HTML: &str = "text/html; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";
const JS: &str = "text/javascript; charset=utf-8";

/// What the page loads, by name.
const FILES: &[(&str, &str, &str)] = &[
    ("map.css", CSS, include_str!("../page/src/map.css")),
    ("main.js", JS, include_str!("../page/src/main.js")),
    ("read.js", JS, include_str!("../page/src/read.js")),
    ("wiring.js", JS, include_str!("../page/src/wiring.js")),
    ("layout.js", JS, include_str!("../page/src/layout.js")),
    ("draw.js", JS, include_str!("../page/src/draw.js")),
    ("story.js", JS, include_str!("../page/src/story.js")),
];

/// The page shows text that anyone could have written, so nothing but its own files runs. No other
/// site can frame it.
const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; \
                      img-src data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

pub fn routes(listeners: Arc<Listeners>) -> Router {
    let reads = Router::new()
        .route("/map/read", get(read))
        .route("/map/wiring", get(wiring))
        .with_state(listeners)
        .layer(middleware::from_fn(only_the_page));
    Router::new()
        .route("/map", get(|| async { file(HTML, PAGE) }))
        .route("/map/{file}", get(asset))
        .merge(reads)
}

async fn asset(Path(name): Path<String>) -> Response {
    match FILES.iter().find(|(file, ..)| *file == name) {
        Some((_, kind, text)) => file(kind, text),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn file(kind: &'static str, text: &'static str) -> Response {
    let headers = [
        (header::CONTENT_TYPE, kind),
        (header::CONTENT_SECURITY_POLICY, POLICY),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        // A newer server has newer files.
        (header::CACHE_CONTROL, "no-cache"),
    ];
    (headers, text).into_response()
}

/// Refuses other pages, those of allowed origins too. Browsers send `Sec-Fetch-Site` even with
/// requests whose answer the page can't read, but could time.
async fn only_the_page(request: Request, next: Next) -> Response {
    let site = request.headers().get("sec-fetch-site");
    if site.is_some_and(|site| site != "same-origin" && site != "none") {
        return (StatusCode::FORBIDDEN, "only the map can read this").into_response();
    }
    check_origin(&[], request, next).await
}

#[derive(Deserialize)]
struct Read {
    sql: String,
}

/// One SELECT's rows, once. Unlike a live read it can read views.
async fn read(
    State(listeners): State<Arc<Listeners>>,
    Query(Read { sql }): Query<Read>,
) -> Response {
    let rows = async { select(&listeners, only_select(&sql)?).await };
    answer(rows.await.map(|outcome| sql::to_json(&outcome)))
}

#[derive(Deserialize)]
struct Wiring {
    /// The last position the page has.
    after: u64,
}

/// What was created, altered and dropped after a position. The events have each query as text, so
/// what it reads is added here.
async fn wiring(
    State(listeners): State<Arc<Listeners>>,
    Query(Wiring { after }): Query<Wiring>,
) -> Response {
    let sql = format!(
        "SELECT _position, _event, data FROM log WHERE _position > {after} \
         AND (_event LIKE 'system.subscription.%' OR _event LIKE 'system.projection.%' \
         OR _event LIKE 'system.target.%')"
    );
    let rows = async {
        let found = select(&listeners, only_select(&sql)?).await?;
        let mut found = sql::to_json(&found);
        for row in found["rows"].as_array_mut().into_iter().flatten() {
            row["sources"] = sources(&row["data"])?;
        }
        Ok(found)
    };
    answer(rows.await)
}

async fn select(listeners: &Listeners, select: Select) -> Result<Outcome, Error> {
    let statement = Statement::Select(select);
    listeners.store().execute("map", &statement).await
}

/// What the query of a definition reads, as `sources` in the views has it. NULL without a query.
fn sources(definition: &Value) -> Result<Value, Error> {
    let text = definition["query"].as_str();
    let Some(text) = text.or(definition["definition"].as_str()) else {
        return Ok(Value::Null);
    };
    Ok(match parse(text)?.pop() {
        Some(
            Statement::Select(query)
            | Statement::CreateProjection { query, .. }
            | Statement::AlterProjection { query, .. },
        ) => json!(query.sources().map(ToString::to_string).collect::<Vec<_>>()),
        _ => Value::Null,
    })
}

fn answer(rows: Result<Value, Error>) -> Response {
    match rows {
        Ok(rows) => Json(rows).into_response(),
        Err(error @ Error::Rejected(_)) => {
            (StatusCode::BAD_REQUEST, error.to_string()).into_response()
        }
        Err(error) => (StatusCode::SERVICE_UNAVAILABLE, error.to_string()).into_response(),
    }
}
