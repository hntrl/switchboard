//! Live reads: `GET /live?sql=…` runs one SELECT, and streams its rows as server-sent events:
//! now, and again each time they change. It's the only thing another site's page can call.

use std::sync::Arc;

use axum::Router;
use axum::extract::{Query, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures_util::{StreamExt, stream};
use serde::Deserialize;
use switchboard_dialect::ast::{Select, Statement};
use switchboard_dialect::{Diagnostic, parse};
use switchboard_mcp_events::Listeners;
use switchboard_store::Error;
use tokio_util::sync::CancellationToken;

use crate::sql;

pub fn routes(
    listeners: Arc<Listeners>,
    allowed_origins: Vec<String>,
    stopping: CancellationToken,
) -> Router {
    let origins = Arc::new(allowed_origins);
    let known_origin = middleware::from_fn(move |request: Request, next: Next| {
        let origins = origins.clone();
        async move { check_origin(&origins, request, next).await }
    });
    Router::new()
        .route("/live", get(follow))
        .with_state((listeners, stopping))
        .layer(known_origin)
}

/// Checks that `text` is an origin as browsers write it, since it's compared as text.
pub fn origin(text: &str) -> Result<String, String> {
    let (scheme, host) = text.split_once("://").unwrap_or_default();
    let is_written_so = !host.is_empty()
        && ["http", "https"].contains(&scheme)
        && !host.contains(['/', '*', '?', '#', '@'])
        && !host.contains(|c: char| c.is_ascii_uppercase() || c.is_whitespace());
    if is_written_so {
        return Ok(text.to_owned());
    }
    Err(
        "an origin is a scheme, a host and maybe a port, such as `http://localhost:5173`"
            .to_owned(),
    )
}

/// Browsers say which page a request to another origin is from, or don't let the page read the
/// answer. Anything else sends no `Origin`.
pub async fn check_origin(allowed: &[String], request: Request, next: Next) -> Response {
    let Some(origin) = request.headers().get(header::ORIGIN).cloned() else {
        return next.run(request).await;
    };
    if !allowed.iter().any(|allowed| origin == allowed.as_str()) {
        return (StatusCode::FORBIDDEN, "this `Origin` isn't allowed").into_response();
    }
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
    headers.insert(header::VARY, HeaderValue::from_static("origin"));
    response
}

#[derive(Deserialize)]
struct Follow {
    sql: String,
}

async fn follow(
    State((listeners, stopping)): State<(Arc<Listeners>, CancellationToken)>,
    Query(Follow { sql }): Query<Follow>,
) -> Response {
    // Read before answering, so a query that can't run gets a status that says so.
    let first = async {
        let mut live = listeners.store().live(only_select(&sql)?)?;
        let first = sql::to_json(live.next(listeners.store()).await?);
        Ok((first, live))
    };
    let (first, live) = match first.await {
        Ok(read) => read,
        Err(error @ Error::Rejected(_)) => {
            return (StatusCode::BAD_REQUEST, error.to_string()).into_response();
        }
        Err(error) => return (StatusCode::SERVICE_UNAVAILABLE, error.to_string()).into_response(),
    };
    let rest = stream::unfold(
        (live, listeners, stopping),
        |(mut live, listeners, stopping)| async move {
            let rows = tokio::select! {
                rows = live.next(listeners.store()) => rows.map(sql::to_json),
                () = stopping.cancelled() => return None,
            };
            // An error ends the stream. The client connects again, and gets it as a status.
            Some((rows.ok()?, (live, listeners, stopping)))
        },
    );
    let results = stream::iter([first]).chain(rest);
    Sse::new(results.map(|rows| Event::default().json_data(rows)))
        .keep_alive(KeepAlive::default())
        .into_response()
}

pub fn only_select(text: &str) -> Result<Select, Diagnostic> {
    let mut statements = parse(text)?;
    match (statements.pop(), statements.is_empty()) {
        (Some(Statement::Select(select)), true) => Ok(select),
        _ => Err(Diagnostic::new("a live read takes one SELECT", None)),
    }
}
