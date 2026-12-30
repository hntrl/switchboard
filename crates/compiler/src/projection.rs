//! Projections: the statements that keep one's rows as the log grows, and those that read it.
//!
//! A projection keeps the rows of its query as nodes, and reads those of the projections in it
//! from their own builds, which have to be at the same event. For each event, the statements go
//! through the nodes, inputs first: a fold steps its one group, and the others work out again
//! the rows whose inputs changed. A row that's gone keeps its place with NULL `data` until
//! every node after it has seen that, in this projection and in those that read it. Then
//! [`SWEEP`] takes it away.
//!
//! A group of another projection's rows can't be stepped, because its rows change and go. The
//! groups that a changed row was in and is in now are folded again from all of their rows.
//!
//! In [`Plan::step`], `$1` is the builds, this one and then those of [`Plan::inputs`], and `$2`
//! the event's position.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

use switchboard_dialect::bound::{Expr, Fold, Join, Output, Projection, Relation, Select, Side};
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
CREATE INDEX IF NOT EXISTS projection_rows_changed
  ON projection_rows (build, changed, node);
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

/// Takes away the rows of the builds `$1` that the event `$2` left with no `data`.
pub const SWEEP: &str = "DELETE FROM projection_rows \
     WHERE build = ANY($1::int8[]) AND changed = $2::int8 AND data IS NULL";

/// The build that a plan's own nodes are in, by its place among the builds.
const OWN: usize = 1;

/// Everything the store needs to keep a projection and read it. It's kept with the rows, so a
/// build goes on as it started whatever the catalog says since.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    /// The projections it reads, directly or through others.
    pub inputs: Vec<String>,
    /// The types of the events it reads, itself or through those. `None` is every event.
    pub events: Option<Vec<String>>,
    /// Run once, before the first event: rows that are there with nothing in them.
    pub seed: Vec<String>,
    pub step: Vec<String>,
    /// `step`, to run again after it failed: see [`Reads::explained`]. Empty if that would say
    /// no more.
    pub explained: Vec<String>,
    /// Whether an event can take a row away, for [`SWEEP`].
    pub drops_rows: bool,
    /// Its rows as kept, in the builds `place.builds`.
    stored: String,
}

/// The rows that a `SELECT` reads one projection from.
#[derive(Debug, Clone)]
pub struct Live {
    /// Its build, and then those of its inputs.
    pub builds: Vec<i64>,
    pub plan: Plan,
}

impl Live {
    pub(crate) fn rows(&self) -> String {
        let builds: Vec<String> = self.builds.iter().map(i64::to_string).collect();
        format!(
            "SELECT found.* FROM (SELECT ARRAY[{}]::int8[] AS builds) AS place, \
             LATERAL ({}) AS found",
            builds.join(", "),
            self.plan.stored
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
    Plan {
        inputs: planner.inputs,
        events: planner.events.map(|events| events.into_iter().collect()),
        seed: planner.seed.unwrap_or_default(),
        step: planner.step,
        explained: explained.step,
        drops_rows: planner.drops_rows,
        stored: kept(&shape, "place.builds", &types, "", true),
    }
}

fn output_types(query: &Select) -> Vec<(String, Type)> {
    let outputs = query.outputs.iter();
    outputs.map(|o| (o.name.clone(), o.expr.ty)).collect()
}

struct Planner {
    /// The build that its nodes are in.
    build: usize,
    inputs: Vec<String>,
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
            build: OWN,
            inputs: Vec::new(),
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
    build: usize,
    id: usize,
    width: usize,
    from: From,
}

enum From {
    Event,
    Fold,
    /// The node of the groups' rows, which has a group's `key` on each.
    Groups(Box<Shape>),
    Input(Box<Shape>),
    /// The same rows as another node, which has their `data`.
    Links(Box<Shape>),
    Join(Box<Shape>, Box<Shape>),
}

impl Planner {
    fn run(query: &Select, explains: bool) -> (Self, Shape) {
        let mut planner = Self {
            explains,
            ..Self::default()
        };
        let shape = planner.node(query, &[]);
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
                self.push(write(
                    id,
                    &query.outputs,
                    link,
                    "NULL::bytea",
                    "NULL::jsonb",
                    &new,
                ));
                Shape {
                    build: self.build,
                    id,
                    width: 1,
                    from: From::Event,
                }
            }
            Relation::Fold(fold) if let Relation::Projection(projection) = &fold.relation => {
                self.groups(query, fold, projection)
            }
            Relation::Fold(fold) => {
                self.reads(&fold.relation);
                let id = self.id();
                match fold.session {
                    Some(gap) => self.sessions(id, query, fold, gap, link),
                    None => self.fold(id, query, fold, link),
                }
                Shape {
                    build: self.build,
                    id,
                    width: 1,
                    from: From::Fold,
                }
            }
            Relation::Projection(projection) => {
                let input = self.input(projection);
                let id = self.follow(&input);
                let changed = " AND r.changed = $2::int8";
                let from = kept(&input, "$1::int8[]", &projection.columns, changed, false);
                let filter = query.filter.as_ref();
                let filter = filter.map_or(String::new(), |f| format!(" WHERE {}", expr(f)));
                let new = format!(
                    "SELECT e._order{} FROM ({from}) AS e{filter}",
                    columns(&query.outputs)
                );
                self.push(write(
                    id,
                    &query.outputs,
                    link,
                    "NULL::bytea",
                    "NULL::jsonb",
                    &new,
                ));
                Shape {
                    build: self.build,
                    id,
                    width: input.width,
                    from: From::Input(Box::new(input)),
                }
            }
            Relation::Join(join) => self.join(query, join, link),
        }
    }

    /// Where the rows of `projection` are, in a build of its own.
    fn input(&mut self, projection: &Projection) -> Shape {
        let name = &projection.name;
        let known = self.inputs.iter().position(|input| input == name);
        let place = known.unwrap_or_else(|| {
            self.inputs.push(name.clone());
            self.inputs.len() - 1
        });
        // Planned as its own plan is, to find its last node.
        let mut planner = Self {
            build: OWN + 1 + place,
            inputs: std::mem::take(&mut self.inputs),
            ..Self::default()
        };
        let shape = planner.node(&projection.query, &[]);
        self.inputs = planner.inputs;
        self.events = match (self.events.take(), planner.events) {
            (Some(events), Some(more)) => Some(events.into_iter().chain(more).collect()),
            _ => None,
        };
        if planner.seed.is_some() {
            self.seed.get_or_insert_default();
        }
        shape
    }

    /// A new node with a row for each of `input`'s, which loses those that changed there. The
    /// caller writes them again.
    fn follow(&mut self, input: &Shape) -> usize {
        let id = self.id();
        self.drops_rows = true;
        self.push(format!(
            "INSERT INTO projection_rows (build, node, ord, changed) \
             SELECT {}, {id}, c.ord, $2::int8 FROM projection_rows AS c \
             WHERE {} AND c.changed = $2::int8 \
             ON CONFLICT (build, node, ord) DO UPDATE SET data = NULL, changed = excluded.changed",
            own(),
            input.is_node("c", "$1::int8[]")
        ));
        id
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
            let seed = write(
                id,
                &query.outputs,
                link,
                "e._key",
                "e._state",
                &new(&groups),
            );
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
            .push(write(id, &query.outputs, link, "e._key", "e._state", &new));
        self.step.push(format!(
            "INSERT INTO projection_sources (build, node, first, position) \
             SELECT {own}, {id}, p.ord[1], $2::int8 FROM projection_rows AS p WHERE {} AND p.changed = $2::int8",
            in_node("p", id),
            own = own()
        ));
    }

    /// Keeps the groups of `projection`'s rows. A first node has each row that passes, with its
    /// group's key. When a row changes, [`Self::follow`] leaves the key it had, so the group it
    /// was in is known too.
    fn groups(&mut self, query: &Select, fold: &Fold, projection: &Projection) -> Shape {
        let input = self.input(projection);
        if fold.keys.is_empty() {
            self.seed.get_or_insert_default();
        }
        let rows = self.follow(&input);
        let id = self.id();
        let touch = format!(
            "UPDATE projection_rows AS p SET data = NULL, changed = $2::int8 \
             WHERE {} AND p.key = ANY(ARRAY(SELECT r.key FROM projection_rows AS r \
             WHERE {} AND r.changed = $2::int8))",
            in_node("p", id),
            in_node("r", rows)
        );
        // Once for the groups the rows were in, and again for those they're in now.
        self.push(touch.clone());
        let all = &projection.columns;
        let changed = " AND r.changed = $2::int8";
        let new = format!(
            "SELECT i._order, {} AS _key FROM ({}) AS i",
            key(fold),
            fold::input(fold, &kept(&input, "$1::int8[]", all, changed, true))
        );
        self.push(write(rows, &[], &[], "e._key", "NULL::jsonb", &new));
        self.push(touch);

        let rows = Shape {
            build: self.build,
            id: rows,
            width: input.width,
            from: From::Links(Box::new(input)),
        };
        // The one group without keys is there from the start.
        let first = match fold.keys.is_empty() {
            true => format!(" UNION SELECT {} WHERE $2::int8 = 0", key(fold)),
            false => String::new(),
        };
        // Those rows have passed already.
        let fold = Fold {
            filter: None,
            ..fold.clone()
        };
        let of_group = " AND r.key = touched.key OFFSET 0";
        let new = format!(
            "SELECT e.*, touched.key AS _key FROM (\
             SELECT DISTINCT r.key FROM projection_rows AS r WHERE r.build = {own} \
             AND r.node IN ({}, {id}) AND r.changed = $2::int8 AND r.key IS NOT NULL{first}) \
             AS touched CROSS JOIN LATERAL ({}) AS e",
            rows.id,
            fold::groups(&fold, &kept(&rows, "$1::int8[]", all, of_group, true)),
            own = own()
        );
        let new = format!(
            "SELECT e._order, e._key{} FROM ({new}) AS e",
            columns(&query.outputs)
        );
        self.push(write(
            id,
            &query.outputs,
            &[],
            "e._key",
            "NULL::jsonb",
            &new,
        ));
        Shape {
            build: self.build,
            id,
            width: rows.width,
            from: From::Groups(Box::new(rows)),
        }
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
             WHERE s.build = {own} AND s.node = {id} AND s.first IN ({changed}))",
            own = own()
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
        self.push(write(id, &query.outputs, link, "e._key", "e._state", &new));
        self.push(format!(
            "UPDATE projection_sources AS s SET first = now.first \
             FROM (SELECT p.ord[1] AS first FROM projection_rows AS p \
             WHERE {} AND p.changed = $2::int8 AND p.data IS NOT NULL) AS now \
             WHERE s.build = {own} AND s.node = {id} AND s.first IN ({changed})",
            in_node("p", id),
            own = own()
        ));
        self.push(format!(
            "INSERT INTO projection_sources (build, node, first, position) \
             SELECT {own}, {id}, p.ord[1], $2::int8 FROM projection_rows AS p \
             WHERE {} AND p.changed = $2::int8 AND p.data IS NOT NULL",
            in_node("p", id),
            own = own()
        ));
    }

    /// The rows of a join that `$2` changes are those of the rows on the left that changed,
    /// or that match a row on the right that did, as it is or as it was. OFFSET has Postgres
    /// look up what goes with each of those. It would rather join whole nodes while it has no
    /// statistics on them.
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
             UNION SELECT l.ord FROM projection_rows AS r CROSS JOIN LATERAL (\
             SELECT l.ord FROM projection_rows AS l \
             WHERE {l} AND l.link = ANY(ARRAY[r.link, r.was]) OFFSET 0) AS l \
             WHERE {r} AND r.changed = $2::int8",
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
             FROM ({affected}) AS touched CROSS JOIN LATERAL ({}) AS l \
             {} LATERAL ({}) AS r ON TRUE",
            both(&join),
            kept(
                &left,
                "$1::int8[]",
                &join.left.columns,
                " AND r.ord = touched.ord OFFSET 0",
                false
            ),
            joins(&join),
            kept(
                &right,
                "$1::int8[]",
                &join.right.columns,
                " AND r.link = l._link OFFSET 0",
                false
            )
        );
        let filter = query.filter.as_ref();
        let filter = filter.map_or(String::new(), |f| format!(" WHERE {}", expr(f)));
        let new = format!(
            "SELECT e._order{} FROM ({from}) AS e{filter}",
            columns(&query.outputs)
        );
        self.push(write(
            id,
            &query.outputs,
            link,
            "NULL::bytea",
            "NULL::jsonb",
            &new,
        ));
        Shape {
            build: self.build,
            id,
            width: left.width + right.width,
            from: From::Join(Box::new(left), Box::new(right)),
        }
    }

    /// Plans one side of a join, which keeps only the columns that the join uses. Of another
    /// projection's rows it keeps only the links.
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
            side.columns.retain(|(key, _)| needed.contains(key));
            let input = self.input(projection);
            let id = self.follow(&input);
            let changed = " AND r.changed = $2::int8";
            let new = kept(&input, "$1::int8[]", &side.columns, changed, false);
            self.push(write(id, &[], &on, "NULL::bytea", "NULL::jsonb", &new));
            return Shape {
                build: self.build,
                id,
                width: input.width,
                from: From::Links(Box::new(input)),
            };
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

/// Puts the rows of `new` in the node `id`. `new` has `_order` and the `outputs` to keep; its
/// other columns are for `link`, `key` and `state`.
fn write(
    id: usize,
    outputs: &[Output],
    link: &[Expr],
    key: &str,
    state: &str,
    new: &str,
) -> String {
    let outputs: Vec<(String, Expr)> = outputs
        .iter()
        .map(|o| (o.name.clone(), Expr::column(o.name.as_str(), o.expr.ty)))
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
         SELECT {}, {id}, e._order, {key}, {link}, {state}, {}, $2::int8 FROM ({new}) AS e \
         ON CONFLICT (build, node, ord) DO UPDATE SET key = excluded.key, \
         link = excluded.link, was = p.link, state = excluded.state, data = excluded.data, \
         changed = excluded.changed",
        own(),
        record(outputs.iter().map(|(name, output)| (name, output)))
    )
}

/// The rows of the node `shape`, with `columns` read out of them.
fn kept(
    shape: &Shape,
    builds: &str,
    columns: &[(String, Type)],
    only: &str,
    has_sources: bool,
) -> String {
    let sources = match has_sources {
        true => format!(", {} AS _sources", shape.sources("r.ord", builds)),
        false => String::new(),
    };
    let in_node = shape.is_node("r", builds);
    let (data, join) = match &shape.from {
        // OFFSET keeps this to one lookup for each row, whatever Postgres expects to find.
        From::Links(input) => {
            let join = format!(
                " CROSS JOIN LATERAL (SELECT d.data FROM projection_rows AS d \
                 WHERE {} AND d.ord = r.ord OFFSET 0) AS d",
                input.is_node("d", builds)
            );
            ("d.data", join)
        }
        _ => ("r.data", String::new()),
    };
    let columns = columns.iter().map(|(name, ty)| {
        let value = read(data, name, *ty);
        // As in `stored`: a condition on it can come before the WHERE, and other nodes have
        // columns of this name with other types.
        let value = match ty {
            Type::Text | Type::Jsonb => value,
            _ => format!("CASE WHEN {in_node} THEN {value} END"),
        };
        format!(", {value} AS {}", quoted(name))
    });
    format!(
        "SELECT r.ord AS _order, r.link AS _link{sources}{} FROM projection_rows AS r{join} \
         WHERE {in_node} AND r.data IS NOT NULL{only}",
        columns.collect::<String>()
    )
}

impl Shape {
    fn is_node(&self, alias: &str, builds: &str) -> String {
        format!(
            "{alias}.build = ({builds})[{}] AND {alias}.node = {}",
            self.build, self.id
        )
    }

    /// The positions that the row at `place` was folded from.
    fn sources(&self, place: &str, builds: &str) -> String {
        match &self.from {
            From::Event => format!("array_remove(({place})[1:1], -1::int8)"),
            From::Fold => format!(
                "ARRAY(SELECT s.position FROM projection_sources AS s \
                 WHERE {} AND s.first = ({place})[1] ORDER BY s.position)",
                self.is_node("s", builds)
            ),
            From::Groups(rows) => {
                // `place` can be a column of the same query for the groups that read these.
                let p = format!("p{}", self.build);
                let r = format!("r{}", self.build);
                format!(
                    "ARRAY(SELECT DISTINCT position FROM projection_rows AS {p} \
                     JOIN projection_rows AS {r} ON {} AND {r}.key = {p}.key \
                     CROSS JOIN LATERAL unnest({}) AS position \
                     WHERE {} AND {p}.ord = {place} ORDER BY 1)",
                    rows.is_node(&r, builds),
                    rows.sources(&format!("{r}.ord"), builds),
                    self.is_node(&p, builds)
                )
            }
            From::Input(input) | From::Links(input) => input.sources(place, builds),
            From::Join(left, right) => format!(
                "ARRAY(SELECT DISTINCT position FROM unnest({} || {}) AS position ORDER BY 1)",
                left.sources(&format!("({place})[1:{}]", left.width), builds),
                right.sources(
                    &format!("({place})[{}:{}]", left.width + 1, self.width),
                    builds
                )
            ),
        }
    }
}

fn in_node(alias: &str, id: usize) -> String {
    format!("{alias}.build = {} AND {alias}.node = {id}", own())
}

fn own() -> String {
    format!("($1::int8[])[{OWN}]")
}

/// The hash that finds a group among `fold`'s rows.
fn key(fold: &Fold) -> String {
    let keys = fold.keys.iter().enumerate();
    hash(keys.map(|(n, key)| (format!("i.k{n}"), key.ty)))
}

/// How to read each projection, by name.
pub type Projections = BTreeMap<String, Live>;
