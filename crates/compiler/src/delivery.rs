//! Subscriptions: which events are a key's, and what a delivery holds.

use switchboard_dialect::bound::{Expr, Subscription, View};
use switchboard_dialect::types::{Const, Type};

use crate::expr::{constant, expr};
use crate::{Reads, output, outputs, quoted, record, relation};

/// The longest key kept whole, in bytes. An index can't hold a much longer one.
const MAX_KEY: usize = 512;

/// Queues the events after `$2`, up to `$3`, that match subscription `$1`, each under its key.
/// `explains` is as in [`Reads::explained`], here and below.
pub fn route(subscription: &Subscription, explains: bool) -> String {
    format!(
        "WITH matched AS ({}), queued AS (\
         INSERT INTO subscription_events (subscription, key, position) \
         SELECT $1, key, position FROM matched) \
         INSERT INTO subscription_keys AS held (subscription, key, next, last_event) \
         SELECT $1, key, min(position), max(recorded_at) FROM matched GROUP BY key \
         ON CONFLICT (subscription, key) DO UPDATE \
         SET next = coalesce(held.next, excluded.next), last_event = excluded.last_event",
        matched(subscription, explains)
    )
}

/// Queues, for subscription `$1`, the matching events that each key with some waiting has not
/// got past. They're all after `$2` and up to `$3`.
pub fn reroute(subscription: &Subscription, explains: bool) -> String {
    format!(
        "INSERT INTO subscription_events (subscription, key, position) \
         SELECT $1, matched.key, matched.position FROM ({}) AS matched \
         JOIN subscription_keys AS held ON held.subscription = $1 AND held.key = matched.key \
         WHERE matched.position >= held.next",
        matched(subscription, explains)
    )
}

/// One row if `subscription` reads the event at `$1`, whether or not it matches.
pub fn reads_event(subscription: &Subscription) -> String {
    let read = Reads::only("e._position = $1::int8");
    format!(
        "SELECT FROM ({}) AS e",
        relation(&subscription.query.relation, &read)
    )
}

fn matched(subscription: &Subscription, explains: bool) -> String {
    let query = &subscription.query;
    let filter = match &query.filter {
        Some(filter) => format!(" WHERE {}", expr(filter)),
        None => String::new(),
    };
    let read = Reads {
        explains,
        ..Reads::only("e._position > $2::int8 AND e._position <= $3::int8")
    };
    format!(
        "SELECT e._position AS position, e._recorded_at AS recorded_at, {} AS key \
         FROM ({}) AS e{filter}",
        key(&subscription.key),
        relation(&query.relation, &read)
    )
}

/// A key as text: the value itself, or a JSON array of several. NULL is the empty string.
fn key(parts: &[Expr]) -> String {
    let key = match parts {
        [] => return "''::text".to_owned(),
        [part] => format!("coalesce({} #>> '{{}}', '')", output(part)),
        parts => {
            let parts: Vec<String> = parts.iter().map(output).collect();
            format!("jsonb_build_array({})::text", parts.join(", "))
        }
    };
    format!(
        "(SELECT CASE WHEN octet_length(k) <= {MAX_KEY} THEN k \
         ELSE left(k, 100) || '…' || encode(sha256(convert_to(k, 'UTF8')), 'hex') END \
         FROM (SELECT {key} AS k) AS whole)"
    )
}

/// What the subscription selects from the events at `$1::int8[]`, in order, and then the options
/// that get their value from the event.
pub fn deliver(subscription: &Subscription, explains: bool) -> String {
    let query = &subscription.query;
    let read = Reads {
        explains,
        ..Reads::default()
    };
    format!(
        "SELECT {}, {} AS options FROM ({}) AS e WHERE e._position = ANY($1::int8[]) \
         ORDER BY e._position",
        outputs(query),
        record(
            subscription
                .options
                .iter()
                .map(|(name, value)| (name, value))
        ),
        relation(&query.relation, &read)
    )
}

/// How long after a worker was last heard from it counts as online.
const ONLINE: &str = "interval '60 seconds'";

/// `rows` are the columns the catalog knows; the rest are read from the store's tables.
pub fn view(view: View, rows: &[Vec<Const>]) -> String {
    let columns: Vec<String> = view.columns().iter().map(|(n, _)| quoted(n)).collect();
    let columns = columns.join(", ");
    match view {
        View::McpServers => format!("SELECT {columns} FROM mcp_listeners"),
        View::Keys => format!(
            "SELECT {columns} FROM (SELECT subscription, key, position, \
             (SELECT count(*) FROM subscription_events AS waiting \
             WHERE waiting.subscription = held.subscription AND waiting.key = held.key) AS lag, \
             CASE WHEN is_leased THEN leased_by END AS leased_by, \
             CASE WHEN is_leased THEN leased_until END AS leased_until, \
             attempts + (lease IS NOT NULL AND NOT is_leased)::int4 AS attempts, \
             CASE WHEN retry_at > statement_timestamp() THEN retry_at END AS retry_at, \
             CASE WHEN parked THEN 'parked' WHEN is_leased THEN 'leased' ELSE 'idle' END \
             AS status FROM (SELECT *, \
             lease IS NOT NULL AND leased_until > statement_timestamp() AS is_leased \
             FROM subscription_keys) AS held) AS keys"
        ),
        // One that ran out may not be recorded as ended yet.
        View::Deliveries => format!(
            "SELECT {columns} FROM (SELECT subscription, key, started_at, positions, attempt, \
             target, worker, acked_at, \
             coalesce(ended_at, CASE WHEN ran_out THEN until END) AS ended_at, \
             CASE WHEN NOT ran_out THEN outcome WHEN held.error IS NULL THEN 'expired' \
             ELSE 'failed' END AS outcome, \
             coalesce(made.error, held.error) AS error \
             FROM deliveries AS made LEFT JOIN (SELECT lease, error, leased_until AS until \
             FROM subscription_keys WHERE lease IS NOT NULL \
             UNION ALL SELECT lease, NULL, ends_at FROM runs) AS held USING (lease), \
             LATERAL (SELECT coalesce(until <= statement_timestamp(), FALSE) AS ran_out) AS now) \
             AS deliveries"
        ),
        View::Projections => format!(
            "SELECT {columns} FROM (SELECT known.*, live.position, \
             (SELECT coalesce(max(position), 0) FROM events) - live.position AS lag, \
             CASE WHEN newest.error IS NOT NULL THEN 'stopped' \
             WHEN newest.id <> live.id THEN 'rebuilding' ELSE 'running' END AS status, \
             newest.error FROM ({}) AS known \
             JOIN projection_builds AS live ON live.projection = known.name AND live.is_live \
             JOIN projection_builds AS newest ON newest.id = (SELECT max(id) \
             FROM projection_builds AS build WHERE build.projection = known.name)) \
             AS projections",
            known(view, rows)
        ),
        View::Events | View::TargetTypes | View::Subscriptions => {
            format!("SELECT {columns} FROM ({}) AS known", known(view, rows))
        }
        View::Targets => format!(
            "SELECT {columns} FROM (SELECT *, (SELECT count(*) FROM workers \
             WHERE workers.target = known.name \
             AND workers.seen_at > statement_timestamp() - {ONLINE}) AS workers_online, \
             (SELECT count(*) FROM subscription_events AS waiting \
             WHERE waiting.subscription = ANY(known.subscriptions)) AS backlog \
             FROM ({}) AS known) AS targets",
            known(view, rows)
        ),
    }
}

/// The catalog's rows. The store adds the columns after them.
fn known(view: View, rows: &[Vec<Const>]) -> String {
    let added = match view {
        View::Targets => 2,
        View::Projections => 4,
        _ => 0,
    };
    if rows.is_empty() {
        let columns = &view.columns()[..view.columns().len() - added];
        let columns = columns.iter();
        let nulls = columns.map(|(name, ty)| format!("{} AS {}", null(*ty), quoted(name)));
        let nulls: Vec<String> = nulls.collect();
        return format!("SELECT {} WHERE FALSE", nulls.join(", "));
    }
    let rows = rows.iter().map(|row| {
        let values = row.iter().zip(view.columns());
        let values =
            values.map(|(v, (name, ty))| format!("{} AS {}", constant(v, *ty), quoted(name)));
        format!("SELECT {}", values.collect::<Vec<_>>().join(", "))
    });
    rows.collect::<Vec<_>>().join(" UNION ALL ")
}

fn null(ty: Type) -> String {
    constant(&Const::Null, ty)
}
