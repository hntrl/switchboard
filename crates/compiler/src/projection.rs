//! Projections: the statements that keep one's rows as the log grows, and those that read it.
//!
//! A projection keeps the rows of its query, and of every projection inside it, as a node of
//! its own. So nothing it reads can be at another position than it is. For each event, the
//! statements go through the nodes, inputs first: a fold steps its one group, and the others
//! work out again the rows whose inputs changed. A row that's gone keeps its place with NULL
//! `data` until the nodes after it have seen that.
//!
//! In [`Plan::step`], `$1` is the build and `$2` the event's position.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

use switchboard_dialect::bound::{Expr, Fold, Join, Output, Relation, Select, Side};
use switchboard_dialect::types::Type;

use crate::expr::expr;
use crate::fold::{self, hash, seconds, states};
use crate::{Reads, condition, order, quoted, read, record, relation, sources};

/// The tables of a projection's rows and of their sources. A row's `key` finds a fold's
/// group, `link` finds the rows a join matches, and `was` is the link before it changed.
pub const TABLES: &str = "
CREATE TABLE IF NOT EXISTS projection_rows (
  build bigint NOT NULL,
  node int NOT NULL,
  ord bigint[] NOT NULL,
  key bytea,
  link bytea,
  was bytea,
  state jsonb,
  data jsonb,
  changed bigint NOT NULL,
  PRIMARY KEY (build, node, ord)
);
CREATE INDEX IF NOT EXISTS projection_rows_key
  ON projection_rows (build, node, key) WHERE key IS NOT NULL;
CREATE INDEX IF NOT EXISTS projection_rows_link
  ON projection_rows (build, node, link) WHERE link IS NOT NULL;
CREATE INDEX IF NOT EXISTS projection_rows_changed ON projection_rows (build, changed);
CREATE TABLE IF NOT EXISTS projection_sources (
  build bigint NOT NULL,
  node int NOT NULL,
  first bigint NOT NULL,
  position bigint NOT NULL,
  PRIMARY KEY (build, node, first, position)
);
CREATE OR REPLACE FUNCTION latest_by_position_step(anyelement, anyelement) RETURNS anyelement
  LANGUAGE plpgsql IMMUTABLE STRICT AS 'BEGIN RETURN $2; END';
CREATE OR REPLACE AGGREGATE latest_by_position(anyelement)
  (SFUNC = latest_by_position_step, STYPE = anyelement);
";

/// Everything the store needs to keep a projection and read it. It's kept with the rows, so a
/// build goes on as it started whatever the catalog says since.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    /// The types of the events it reads. `None` is every event.
    pub events: Option<Vec<String>>,
    /// Run once, before the first event: rows that are there with nothing in them.
    pub seed: Vec<String>,
    pub step: Vec<String>,
    /// `step`, to run again after it failed: see [`Reads::explained`]. Empty if that would say
    /// no more.
    pub explained: Vec<String>,
    /// Its output columns, and the names of their types.
    pub columns: Vec<(String, String)>,
    /// Its rows as kept, in the build `place.build`.
    stored: String,
    /// Its rows as of `place.until`, from the log.
    as_of: String,
}

/// How a `SELECT` reads one projection.
#[derive(Debug, Clone)]
pub struct Live {
    pub build: i64,
    /// Works its rows out from the log as of this position. `None` is as they're kept.
    pub as_of: Option<i64>,
    pub plan: Plan,
}

impl Live {
    pub(crate) fn rows(&self) -> String {
        let sql = match self.as_of {
            Some(_) => &self.plan.as_of,
            None => &self.plan.stored,
        };
        format!(
            "SELECT found.* FROM (SELECT {}::int8 AS build, {}::int8 AS until) AS place, \
             LATERAL ({sql}) AS found",
            self.build,
            self.as_of.unwrap_or_default()
        )
    }
}

/// The rows of a projection's query, worked out whole.
pub(crate) fn rows(query: &Select, reads: &Reads) -> String {
    let filter = query.filter.as_ref();
    let filter = filter.map_or(String::new(), |filter| {
        format!(" WHERE {}", condition(filter, &query.relation))
    });
    format!(
        "SELECT {} AS _order, {} AS _sources{} FROM ({}) AS e{filter}",
        order(&query.relation),
        sources(&query.relation),
        columns(&query.outputs),
        relation(&query.relation, reads)
    )
}

/// The rows of a join, from those of its sides.
pub(crate) fn join(join: &Join, reads: &Reads) -> String {
    let side = |side: &Side, on: &mut dyn Iterator<Item = &Expr>| {
        let on = on.enumerate();
        let on = on.map(|(n, expr_)| format!(", {} AS _on{n}", expr(expr_)));
        format!(
            "SELECT e.*, {} AS _place, {} AS _from{} FROM ({}) AS e",
            order(&side.relation),
            sources(&side.relation),
            on.collect::<String>(),
            relation(&side.relation, reads)
        )
    };
    let on = (0..join.on.len()).map(|n| format!("l._on{n} = r._on{n}"));
    format!(
        "SELECT l._place || coalesce(r._place, {}) AS _order, \
         ARRAY(SELECT DISTINCT position FROM unnest(l._from || r._from) AS position ORDER BY 1) \
         AS _sources{} FROM ({}) AS l {} ({}) AS r ON {}",
        nowhere(join.right.relation.width()),
        both(join),
        side(&join.left, &mut join.on.iter().map(|(left, _)| left)),
        joins(join),
        side(&join.right, &mut join.on.iter().map(|(_, right)| right)),
        on.collect::<Vec<_>>().join(" AND ")
    )
}

/// The columns of both sides, `l` and `r`.
fn both(join: &Join) -> String {
    let columns = |prefix: &'static str, side: &Side| {
        let columns = side.columns.iter().map(move |(key, _)| {
            format!(
                ", {prefix}.{} AS {}",
                quoted(key),
                quoted(&format!("{prefix}.{key}"))
            )
        });
        columns.collect::<String>()
    };
    columns("l", &join.left) + &columns("r", &join.right)
}

fn joins(join: &Join) -> &'static str {
    if join.is_left { "LEFT JOIN" } else { "JOIN" }
}

/// The place of a right side that isn't there. A fold of nothing is at 0.
fn nowhere(width: usize) -> String {
    format!("ARRAY[{}]::int8[]", vec!["-1"; width].join(", "))
}

fn columns(outputs: &[Output]) -> String {
    let columns = outputs.iter();
    let columns = columns.map(|o| format!(", {} AS {}", expr(&o.expr), quoted(&o.name)));
    columns.collect()
}

pub fn plan(query: &Select) -> Plan {
    let (planner, shape) = Planner::run(query, false);
    let (mut explained, _) = Planner::run(query, true);
    if explained.step == planner.step {
        explained.step.clear();
    }
    let types: Vec<(String, Type)> = output_types(query);
    let columns = types
        .iter()
        .map(|(name, ty)| (name.clone(), ty.to_string()));
    Plan {
        events: planner.events.map(|events| events.into_iter().collect()),
        seed: planner.seed.unwrap_or_default(),
        step: planner.step,
        explained: explained.step,
        columns: columns.collect(),
        stored: kept(shape.id, "place.build", &types, "", Some(&shape)),
        as_of: rows(query, &Reads::only("e._position <= place.until")),
    }
}

fn output_types(query: &Select) -> Vec<(String, Type)> {
    let outputs = query.outputs.iter();
    outputs.map(|o| (o.name.clone(), o.expr.ty)).collect()
}

struct Planner {
    nodes: usize,
    events: Option<BTreeSet<String>>,
    step: Vec<String>,
    /// Set once a fold has a group from the start. The nodes after it take that in as they
    /// would an event's change.
    seed: Option<Vec<String>>,
    drops_rows: bool,
    explains: bool,
}

impl Default for Planner {
    fn default() -> Self {
        Self {
            nodes: 0,
            events: Some(BTreeSet::new()),
            step: Vec::new(),
            seed: None,
            drops_rows: false,
            explains: false,
        }
    }
}

/// A node, and where to find the sources of its rows.
struct Shape {
    id: usize,
    width: usize,
    from: From,
}

enum From {
    Event,
    Fold,
    Input(Box<Shape>),
    Join(Box<Shape>, Box<Shape>),
}

impl Planner {
    fn run(query: &Select, explains: bool) -> (Self, Shape) {
        let mut planner = Self {
            explains,
            ..Self::default()
        };
        let shape = planner.node(query, &[]);
        if planner.drops_rows {
            planner.step.push(
                "DELETE FROM projection_rows WHERE build = $1::int8 AND changed = $2::int8 AND data IS NULL"
                    .to_owned(),
            );
        }
        (planner, shape)
    }

    fn only(&self, condition: &str) -> Reads {
        Reads {
            explains: self.explains,
            ..Reads::only(condition)
        }
    }

    /// Plans `query`, whose rows are looked up by `link` if there's a join to look them up.
    fn node(&mut self, query: &Select, link: &[Expr]) -> Shape {
        match &query.relation {
            Relation::View { .. } => unreachable!("the binder keeps views out of projections"),
            Relation::Log | Relation::Events { .. } => {
                self.reads(&query.relation);
                let id = self.id();
                let new = rows(query, &self.only("e._position = $2::int8"));
                self.push(write(id, query, link, "NULL::bytea", "NULL::jsonb", &new));
                Shape {
                    id,
                    width: 1,
                    from: From::Event,
                }
            }
            Relation::Fold(fold) => {
                self.reads(&fold.relation);
                let id = self.id();
                match fold.session {
                    Some(gap) => self.sessions(id, query, fold, gap, link),
                    None => self.fold(id, query, fold, link),
                }
                Shape {
                    id,
                    width: 1,
                    from: From::Fold,
                }
            }
            Relation::Projection(projection) => {
                let input = self.node(&projection.query, &[]);
                let id = self.id();
                self.drops_rows = true;
                self.push(format!(
                    "UPDATE projection_rows AS p SET data = NULL, changed = $2::int8 \
                     FROM projection_rows AS c WHERE {} AND {} AND c.changed = $2::int8 \
                     AND p.ord = c.ord",
                    in_node("p", id),
                    in_node("c", input.id)
                ));
                let changed = " AND r.changed = $2::int8";
                let from = kept(input.id, "$1::int8", &projection.columns, changed, None);
                let filter = query.filter.as_ref();
                let filter = filter.map_or(String::new(), |f| format!(" WHERE {}", expr(f)));
                let new = format!(
                    "SELECT e._order{} FROM ({from}) AS e{filter}",
                    columns(&query.outputs)
                );
                self.push(write(id, query, link, "NULL::bytea", "NULL::jsonb", &new));
                Shape {
                    id,
                    width: input.width,
                    from: From::Input(Box::new(input)),
                }
            }
            Relation::Join(join) => self.join(query, join, link),
        }
    }

    fn id(&mut self) -> usize {
        self.nodes += 1;
        self.nodes
    }

    fn push(&mut self, sql: String) {
        if let Some(seed) = &mut self.seed {
            seed.push(sql.clone());
        }
        self.step.push(sql);
    }

    fn reads(&mut self, relation: &Relation) {
        match (relation, &mut self.events) {
            (Relation::Events { reads, .. }, Some(events)) => {
                events.extend(reads.iter().map(|read| read.event.name.clone()));
            }
            _ => self.events = None,
        }
    }

    fn fold(&mut self, id: usize, query: &Select, fold: &Fold, link: &[Expr]) {
        let state = states(fold);
        let new = |groups: &str| {
            format!(
                "SELECT e._order, e._key, {state} AS _state{} FROM ({groups}) AS e",
                columns(&query.outputs)
            )
        };
        if fold.keys.is_empty() {
            // One group, which is there with nothing in it.
            let from = relation(&fold.relation, &self.only("FALSE"));
            let groups = format!(
                "SELECT i.*, {} AS _key FROM ({}) AS i",
                key(fold),
                fold::groups(fold, &from)
            );
            let seed = write(id, query, link, "e._key", "e._state", &new(&groups));
            self.seed.get_or_insert_default().push(seed);
        }
        let from = relation(&fold.relation, &self.only("e._position = $2::int8"));
        let steps = fold.aggregates.iter().enumerate();
        let steps = steps.map(|(n, aggregate)| format!(", {} AS a{n}", fold::step(aggregate, n)));
        let groups = format!(
            "SELECT i.*, coalesce(p.ord, i._order) AS _place{} FROM (\
             SELECT i.*, {} AS _key FROM ({}) AS i) AS i \
             LEFT JOIN projection_rows AS p ON {} AND p.key = i._key",
            steps.collect::<String>(),
            key(fold),
            fold::input(fold, &from),
            in_node("p", id)
        );
        let new = new(&groups).replacen("e._order", "e._place AS _order", 1);
        self.step
            .push(write(id, query, link, "e._key", "e._state", &new));
        self.step.push(format!(
            "INSERT INTO projection_sources (build, node, first, position) \
             SELECT $1::int8, {id}, p.ord[1], $2::int8 FROM projection_rows AS p WHERE {} AND p.changed = $2::int8",
            in_node("p", id)
        ));
    }

    /// An event can start a session, go in one, or join two that were apart. So the sessions
    /// it touches are folded again, as one, from their events.
    fn sessions(&mut self, id: usize, query: &Select, fold: &Fold, gap: u32, link: &[Expr]) {
        self.drops_rows = true;
        let from = relation(&fold.relation, &self.only("e._position = $2::int8"));
        let gap = seconds(gap);
        self.push(format!(
            "UPDATE projection_rows AS p SET data = NULL, changed = $2::int8 FROM (\
             SELECT i._at, {} AS _key FROM ({}) AS i) AS i WHERE {} AND p.key = i._key \
             AND {} - {gap} <= i._at AND i._at <= {} + {gap}",
            key(fold),
            fold::input(fold, &from),
            in_node("p", id),
            read("p.state", "from", Type::Timestamptz),
            read("p.state", "until", Type::Timestamptz)
        ));
        let changed = format!(
            "SELECT p.ord[1] FROM projection_rows AS p WHERE {} AND p.changed = $2::int8",
            in_node("p", id)
        );
        let positions = format!(
            "ARRAY(SELECT $2::int8 UNION ALL SELECT s.position FROM projection_sources AS s \
             WHERE s.build = $1::int8 AND s.node = {id} AND s.first IN ({changed}))"
        );
        let from = relation(
            &fold.relation,
            &self.only(&format!("e._position = ANY({positions})")),
        );
        let state = record(
            [
                (
                    &"from".to_owned(),
                    &Expr::column("windowstart", Type::Timestamptz),
                ),
                (
                    &"until".to_owned(),
                    &Expr::column("_until", Type::Timestamptz),
                ),
            ]
            .into_iter(),
        );
        let new = format!(
            "SELECT e._order, {} AS _key, {state} AS _state{} FROM ({}) AS e",
            key(fold).replace("i.k", "e.k"),
            columns(&query.outputs),
            fold::groups(fold, &from)
        );
        self.push(write(id, query, link, "e._key", "e._state", &new));
        self.push(format!(
            "UPDATE projection_sources AS s SET first = now.first \
             FROM (SELECT p.ord[1] AS first FROM projection_rows AS p \
             WHERE {} AND p.changed = $2::int8 AND p.data IS NOT NULL) AS now \
             WHERE s.build = $1::int8 AND s.node = {id} AND s.first IN ({changed})",
            in_node("p", id)
        ));
        self.push(format!(
            "INSERT INTO projection_sources (build, node, first, position) \
             SELECT $1::int8, {id}, p.ord[1], $2::int8 FROM projection_rows AS p \
             WHERE {} AND p.changed = $2::int8 AND p.data IS NOT NULL",
            in_node("p", id)
        ));
    }

    /// The rows of a join that `$2` changes are those of the rows on the left that changed,
    /// or that match a row on the right that did, as it is or as it was.
    fn join(&mut self, query: &Select, join: &Join, link: &[Expr]) -> Shape {
        self.drops_rows = true;
        let mut query = query.clone();
        let mut used: BTreeSet<String> = BTreeSet::new();
        let outputs = query.outputs.iter_mut().map(|output| &mut output.expr);
        for expr in outputs.chain(&mut query.filter) {
            expr.columns(&mut |key, _| used.extend([key.clone()]));
        }
        let mut join = join.clone();
        let left_on: Vec<Expr> = join.on.iter().map(|(left, _)| left.clone()).collect();
        let right_on: Vec<Expr> = join.on.iter().map(|(_, right)| right.clone()).collect();
        let left = self.side(&mut join.left, "l.", &used, left_on);
        let right = self.side(&mut join.right, "r.", &used, right_on);
        let id = self.id();
        let affected = format!(
            "SELECT l.ord FROM projection_rows AS l WHERE {l} AND l.changed = $2::int8 \
             UNION SELECT l.ord FROM projection_rows AS r JOIN projection_rows AS l \
             ON {l} AND l.link IN (r.link, r.was) WHERE {r} AND r.changed = $2::int8",
            l = in_node("l", left.id),
            r = in_node("r", right.id),
        );
        self.push(format!(
            "UPDATE projection_rows AS p SET data = NULL, changed = $2::int8 \
             FROM ({affected}) AS touched WHERE {} AND p.ord > touched.ord \
             AND p.ord < touched.ord || {}",
            in_node("p", id),
            i64::MAX
        ));
        let nowhere = nowhere(right.width);
        let from = format!(
            "SELECT l._order || coalesce(r._order, {nowhere}) AS _order{} \
             FROM ({}) AS l {} ({}) AS r ON l._link = r._link",
            both(&join),
            kept(
                left.id,
                "$1::int8",
                &join.left.columns,
                &format!(" AND r.ord IN ({affected})"),
                None
            ),
            joins(&join),
            kept(right.id, "$1::int8", &join.right.columns, "", None)
        );
        let filter = query.filter.as_ref();
        let filter = filter.map_or(String::new(), |f| format!(" WHERE {}", expr(f)));
        let new = format!(
            "SELECT e._order{} FROM ({from}) AS e{filter}",
            columns(&query.outputs)
        );
        self.push(write(id, &query, link, "NULL::bytea", "NULL::jsonb", &new));
        Shape {
            id,
            width: left.width + right.width,
            from: From::Join(Box::new(left), Box::new(right)),
        }
    }

    /// Plans one side of a join, which keeps only the columns that the join uses.
    fn side(
        &mut self,
        side: &mut Side,
        prefix: &str,
        used: &BTreeSet<String>,
        mut on: Vec<Expr>,
    ) -> Shape {
        let mut needed: BTreeSet<String> = used
            .iter()
            .filter_map(|key| key.strip_prefix(prefix).map(str::to_owned))
            .collect();
        for expr in &mut on {
            expr.columns(&mut |key, _| needed.extend([key.clone()]));
        }
        if let Relation::Projection(projection) = &side.relation {
            // Its sources are worked out from its events, so they aren't kept again.
            side.columns.retain(|(key, _)| needed.contains(key));
            return self.node(&projection.query, &on);
        }
        side.columns.retain(|(key, _)| needed.contains(key));
        let outputs = side.columns.iter().map(|(key, ty)| Output {
            name: key.clone(),
            expr: Expr::column(key.as_str(), *ty),
        });
        let events = Select {
            relation: side.relation.clone(),
            outputs: outputs.collect(),
            filter: None,
            order_by: Vec::new(),
            limit: None,
            offset: 0,
        };
        self.node(&events, &on)
    }
}

/// Puts the rows of `new` in the node `id`. `new` has the query's outputs and `_order`; its
/// other columns are for `key` and `state`.
fn write(id: usize, query: &Select, link: &[Expr], key: &str, state: &str, new: &str) -> String {
    let outputs = output_types(query);
    let outputs: Vec<(String, Expr)> = outputs
        .into_iter()
        .map(|(name, ty)| (name.clone(), Expr::column(name, ty)))
        .collect();
    let link = if link.is_empty() {
        "NULL::bytea".to_owned()
    } else {
        // A NULL is equal to nothing.
        let nulls: Vec<String> = link
            .iter()
            .map(|on| format!("{} IS NULL", expr(on)))
            .collect();
        format!(
            "CASE WHEN {} THEN NULL ELSE {} END",
            nulls.join(" OR "),
            hash(link.iter().map(|on| (expr(on), on.ty)))
        )
    };
    format!(
        "INSERT INTO projection_rows AS p (build, node, ord, key, link, state, data, changed) \
         SELECT $1::int8, {id}, e._order, {key}, {link}, {state}, {}, $2::int8 FROM ({new}) AS e \
         ON CONFLICT (build, node, ord) DO UPDATE SET key = excluded.key, \
         link = excluded.link, was = p.link, state = excluded.state, data = excluded.data, \
         changed = excluded.changed",
        record(outputs.iter().map(|(name, output)| (name, output)))
    )
}

/// The rows a node keeps, with `columns` read out of them.
fn kept(
    id: usize,
    build: &str,
    columns: &[(String, Type)],
    only: &str,
    shape: Option<&Shape>,
) -> String {
    let sources = shape.map(|shape| shape.sources("r.ord"));
    let sources = sources.map_or(String::new(), |sources| format!(", {sources} AS _sources"));
    let in_node = format!("r.build = {build} AND r.node = {id}");
    let columns = columns.iter().map(|(name, ty)| {
        let value = read("r.data", name, *ty);
        // As in `stored`: a condition on it can come before the WHERE, and other nodes have
        // columns of this name with other types.
        let value = match ty {
            Type::Text | Type::Jsonb => value,
            _ => format!("CASE WHEN {in_node} THEN {value} END"),
        };
        format!(", {value} AS {}", quoted(name))
    });
    format!(
        "SELECT r.ord AS _order, r.link AS _link{sources}{} FROM projection_rows AS r \
         WHERE {in_node} AND r.data IS NOT NULL{only}",
        columns.collect::<String>()
    )
}

impl Shape {
    /// The positions that the row at `place` was folded from.
    fn sources(&self, place: &str) -> String {
        match &self.from {
            From::Event => format!("array_remove(({place})[1:1], -1::int8)"),
            From::Fold => format!(
                "ARRAY(SELECT s.position FROM projection_sources AS s \
                 WHERE s.build = place.build AND s.node = {} AND s.first = ({place})[1] \
                 ORDER BY s.position)",
                self.id
            ),
            From::Input(input) => input.sources(place),
            From::Join(left, right) => format!(
                "ARRAY(SELECT DISTINCT position FROM unnest({} || {}) AS position ORDER BY 1)",
                left.sources(&format!("({place})[1:{}]", left.width)),
                right.sources(&format!("({place})[{}:{}]", left.width + 1, self.width))
            ),
        }
    }
}

fn in_node(alias: &str, id: usize) -> String {
    format!("{alias}.build = $1::int8 AND {alias}.node = {id}")
}

/// The hash that finds a group among `fold`'s rows.
fn key(fold: &Fold) -> String {
    let keys = fold.keys.iter().enumerate();
    hash(keys.map(|(n, key)| (format!("i.k{n}"), key.ty)))
}

/// How to read each projection, by name.
pub type Projections = BTreeMap<String, Live>;
