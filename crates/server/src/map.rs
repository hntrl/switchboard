//! The map: a page at `/map` that draws what's defined and who writes what, and the one read it needs
//! beside `/live`. Only the page itself can make it.

use std::sync::Arc;

use axum::extract::{Path, Query, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use switchboard_dialect::ast::Statement;
use switchboard_dialect::parse;
use switchboard_mcp_events::Listeners;
use switchboard_store::Error;

use crate::live::check_origin;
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
];

/// The page shows text that anyone could have written, so nothing but its own files runs. No other
/// site can frame it.
const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; \
                      img-src data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

pub fn routes(listeners: Arc<Listeners>) -> Router {
    let wiring = Router::new()
        .route("/map/wiring", get(wiring))
        .with_state(listeners)
        .layer(middleware::from_fn(only_the_page));
    Router::new()
        .route("/map", get(|| async { file(HTML, PAGE) }))
        .route("/map/{file}", get(asset))
        .merge(wiring)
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
struct Wiring {
    /// The last position the page has.
    after: u64,
}

/// What was defined after a position, and which types each name wrote, from the first time on. Each
/// has at most as many rows as any SELECT, and says `truncated` if there are more.
async fn wiring(
    State(listeners): State<Arc<Listeners>>,
    Query(Wiring { after }): Query<Wiring>,
) -> Response {
    match read(&listeners, after).await {
        Ok(wiring) => Json(wiring).into_response(),
        Err(error) => (StatusCode::SERVICE_UNAVAILABLE, error.to_string()).into_response(),
    }
}

async fn read(listeners: &Listeners, after: u64) -> Result<Value, Error> {
    let text = format!(
        "SELECT _position, _event, data FROM log WHERE _position > {after} \
         AND (_event LIKE 'system.subscription.%' OR _event LIKE 'system.projection.%' \
         OR _event LIKE 'system.target.%') ORDER BY _position; \
         SELECT _appended_by, _event, min(_position) AS first FROM log WHERE _position > {after} \
         AND _event NOT LIKE 'system.%' GROUP BY _appended_by, _event ORDER BY first"
    );
    let found = sql::run(listeners, "map", None, &text).await;
    let found = found.map_err(|failure| failure.error)?;
    let [definitions, writes] = &found[..] else {
        unreachable!("two statements have two outcomes");
    };
    let mut definitions = sql::to_json(definitions);
    for row in definitions["rows"].as_array_mut().into_iter().flatten() {
        row["sources"] = sources(&row["data"])?;
    }
    Ok(json!({ "definitions": definitions, "writes": sql::to_json(writes) }))
}

/// What a definition's query reads. The event has the query as text. NULL without one.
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
