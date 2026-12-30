//! Generates statements over a handful of event types, nearly all of them valid.

use std::collections::BTreeMap;

use fastrand::Rng;

const EVENTS: [&str; 5] = ["a.x", "a.y", "a.z.w", "b.x", "b.y"];
const COLUMNS: [&str; 6] = ["c0", "c1", "c2", "c3", "c4", "data"];
const TYPES: [&str; 9] = [
    "TEXT",
    "INT",
    "BIGINT",
    "DOUBLE PRECISION",
    "BOOLEAN",
    "TIMESTAMPTZ",
    "INTERVAL",
    "JSONB",
    "TEXT[]",
];
const ORDERED: usize = 7;
const PROJECTIONS: [&str; 4] = ["p0", "p1", "p2", "p3"];
const OUTPUTS: [&str; 6] = ["o0", "o1", "o2", "o3", "o4", "o5"];
const SESSIONS: [&str; 3] = ["1 MINUTE", "12 HOURS", "60 DAYS"];

type Column = (&'static str, &'static str);

#[derive(Clone)]
struct EventType {
    name: &'static str,
    /// Each version's number and columns.
    versions: Vec<(u32, Vec<Column>)>,
    /// A name that was dropped, kept for the version it reached.
    dropped: bool,
}

/// The types that exist, as far as the statements that ran have made them.
pub struct Generator {
    rng: Rng,
    events: Vec<EventType>,
    /// What the statement just generated does to them, if it runs.
    next: Option<Vec<EventType>>,
    /// Each subscription's key.
    subscriptions: BTreeMap<&'static str, String>,
    next_subscription: Option<(&'static str, Option<String>)>,
    /// Each projection's columns.
    projections: BTreeMap<&'static str, Vec<Column>>,
    next_projection: Option<(&'static str, Option<Vec<Column>>)>,
    aggregates: Vec<&'static str>,
    next_aggregate: Option<&'static str>,
}

/// What an expression can use.
#[derive(Clone, Copy)]
struct Scope<'a> {
    columns: &'a [Column],
    /// Leaves out everything that can fail on some value.
    safe: bool,
    /// Has the columns that every event does.
    has_events: bool,
}

impl Generator {
    pub fn new(seed: u64) -> Self {
        Self {
            rng: Rng::with_seed(seed),
            events: Vec::new(),
            next: None,
            subscriptions: BTreeMap::new(),
            next_subscription: None,
            projections: BTreeMap::new(),
            next_projection: None,
            aggregates: Vec::new(),
            next_aggregate: None,
        }
    }

    pub fn caller(&mut self) -> &'static str {
        self.pick(&["ann", "bob"])
    }

    /// Whether the projector hasn't got to the last events when the next statement runs.
    pub fn is_late(&mut self) -> bool {
        self.chance(50)
    }

    /// The last statement ran.
    pub fn applied(&mut self) {
        if let Some(events) = self.next.take() {
            self.events = events;
        }
        match self.next_subscription.take() {
            Some((name, Some(key))) => drop(self.subscriptions.insert(name, key)),
            Some((name, None)) => drop(self.subscriptions.remove(name)),
            None => {}
        }
        self.aggregates.extend(self.next_aggregate.take());
        match self.next_projection.take() {
            Some((name, Some(columns))) => drop(self.projections.insert(name, columns)),
            Some((name, None)) => drop(self.projections.remove(name)),
            None => {}
        }
    }

    /// Reads of everything in every projection.
    pub fn reads(&self) -> Vec<String> {
        let names = self.projections.keys();
        names.map(|name| format!("SELECT * FROM {name}")).collect()
    }

    pub fn statement(&mut self) -> String {
        self.next = None;
        self.next_subscription = None;
        self.next_projection = None;
        self.next_aggregate = None;
        let live: Vec<EventType> = self.events.iter().filter(|e| !e.dropped).cloned().collect();
        match self.rng.u32(0..100) {
            _ if live.len() < 2 => self.create(),
            0..8 => self.create(),
            8..18 => {
                let event = self.pick(&live);
                self.alter(&event)
            }
            18..20 => {
                let event = self.pick(&live);
                self.replace(EventType {
                    dropped: true,
                    ..event.clone()
                });
                format!("DROP EVENT {}", event.name)
            }
            20..30 => self.delivery(&live),
            30..42 => self.projection(&live),
            42..56 => self.read_projection(&live),
            56..80 => {
                let event = self.pick(&live);
                self.insert(&event)
            }
            _ => self.select(&live),
        }
    }

    fn delivery(&mut self, live: &[EventType]) -> String {
        let name = self.pick(&["s0", "s1"]);
        match self.rng.u32(0..12) {
            0 => format!(
                "CREATE TARGET TYPE IF NOT EXISTS worker VERSION {} \
                 TARGET OPTIONS (n INT DEFAULT 1) SUBSCRIPTION OPTIONS (prompt TEXT)",
                self.rng.u32(1..4)
            ),
            1 => "CREATE TARGET t TYPE worker OPTIONS (n = 2)".to_owned(),
            2 => format!("ALTER TARGET t OPTIONS (n = {})", self.pick(&["NULL", "3"])),
            3 if self.chance(50) => {
                self.next_subscription = Some((name, None));
                format!("DROP SUBSCRIPTION {name}")
            }
            3 | 4 => {
                let key = self.pick(&["", "a", "12", "0", "true", "[null, null]"]);
                format!("SKIP EVENT {name} '{key}' AT {}", self.rng.u32(1..40))
            }
            5..8 => {
                let view = self.pick(&["keys", "targets", "subscriptions", "target_types"]);
                format!("SELECT * FROM system.{view}")
            }
            _ => self.subscription(name, live),
        }
    }

    /// Creates the subscription `name`, or alters it if it's there.
    fn subscription(&mut self, name: &'static str, live: &[EventType]) -> String {
        let (from, columns) = if self.chance(10) {
            // It doesn't come up while this runs, and the reference has no clock.
            let columns = [
                ("schedule", "TEXT"),
                ("time_zone", "TEXT"),
                ("scheduled_at", "TIMESTAMPTZ"),
            ];
            (
                "CRON('0 0 29 2 *', 'Asia/Tokyo')".to_owned(),
                columns.into(),
            )
        } else {
            self.from(live)
        };
        let scope = Scope {
            columns: &columns,
            safe: true,
            has_events: true,
        };
        let expr = self.expr("TEXT", scope, 2);
        let filter = if self.chance(60) {
            format!(" WHERE {}", self.condition(scope, 2))
        } else {
            String::new()
        };
        let query = format!("SELECT *, {expr} AS o FROM {from}{filter}");
        let (verb, key, start) = if let Some(key) = self.subscriptions.get(name) {
            ("ALTER", key.clone(), String::new())
        } else {
            // A DOUBLE PRECISION key's text is Postgres's business.
            let mut keys: Vec<&str> = columns
                .iter()
                .filter(|(_, ty)| !matches!(*ty, "JSONB" | "TEXT[]" | "DOUBLE PRECISION"))
                .map(|(name, _)| *name)
                .collect();
            keys.extend(["o", "_event"]);
            self.rng.shuffle(&mut keys);
            keys.truncate(self.rng.usize(0..=2));
            let key = match &keys[..] {
                [] => String::new(),
                keys => format!(" PARTITION BY {}", keys.join(", ")),
            };
            let key = if self.chance(15) {
                " DELIVER TO CURRENT".to_owned()
            } else {
                let options = ["", " WITH (prompt = 'it')", " WITH (prompt = o)"];
                format!("{key} DELIVER TO t{}", self.pick(&options))
            };
            let start = if self.chance(70) {
                format!(" FROM POSITION {}", self.rng.u32(0..20))
            } else {
                String::new()
            };
            ("CREATE", key, start)
        };
        let retries = [
            "",
            " RETRY AFTER 0 SECONDS",
            " RETRY AFTER 2 SECONDS UP TO 1 HOUR",
        ];
        let retry = self.pick(&retries);
        self.next_subscription = Some((name, Some(key.clone())));
        format!("{verb} SUBSCRIPTION {name} AS {query}{retry}{key}{start}")
    }

    /// Creates a projection, alters it if it's there, or drops it. Now and then it's an
    /// aggregate for one to use.
    fn projection(&mut self, live: &[EventType]) -> String {
        let name = self.pick(&PROJECTIONS);
        match self.rng.u32(0..10) {
            0 => {
                self.next_projection = Some((name, None));
                return format!("DROP PROJECTION {name}");
            }
            1 => {
                let (name, step) = self.pick(&[
                    (
                        "steps",
                        "jsonb_set(state, '{n}', to_jsonb(coalesce((state ->> 'n')::INT, 0) + 1))",
                    ),
                    (
                        "events",
                        "jsonb_set(jsonb_set(state, '{a}', '{}'), '{a,b}', to_jsonb(e._event))",
                    ),
                    (
                        "path",
                        "CASE WHEN e._version > 1 THEN jsonb_set(state, '{list,-1}', '7') \
                      ELSE jsonb_set(state, '{list,9}', to_jsonb(e._position)) END",
                    ),
                ]);
                self.next_aggregate = Some(name);
                return format!(
                    "CREATE AGGREGATE {name}(e log) (STATE = JSONB, \
                     INIT = '{{\"list\": []}}', STEP = $$ {step} $$)"
                );
            }
            _ => {}
        }
        let (query, columns) = match self.rng.u32(0..10) {
            0..5 => self.grouped(live),
            5..8 => self.joined(live),
            _ => self.derived(live),
        };
        let verb = if self.projections.contains_key(name) {
            "ALTER"
        } else {
            "CREATE"
        };
        self.next_projection = Some((name, Some(columns)));
        format!("{verb} PROJECTION {name} AS {query}")
    }

    /// Something to read: events, or a projection if there's one.
    fn source(&mut self, live: &[EventType]) -> (String, Vec<Column>) {
        let made: Vec<_> = self.projections.clone().into_iter().collect();
        if made.is_empty() || self.chance(40) {
            return self.from(live);
        }
        let (name, columns) = self.pick(&made);
        (name.to_owned(), columns)
    }

    /// A few of `columns` and an expression over them, as `o0` and on.
    fn outputs(&mut self, columns: &[Column], prefix: &str) -> (Vec<String>, Vec<Column>) {
        let mut items = Vec::new();
        let mut outputs = Vec::new();
        let mut columns = columns.to_vec();
        self.rng.shuffle(&mut columns);
        columns.truncate(3);
        for (column, ty) in columns {
            let name = OUTPUTS[outputs.len()];
            items.push(format!("{prefix}{column} AS {name}"));
            outputs.push((name, ty));
        }
        (items, outputs)
    }

    /// Rows as they are in a source, filtered.
    fn derived(&mut self, live: &[EventType]) -> (String, Vec<Column>) {
        let (from, columns) = self.source(live);
        let scope = Scope {
            columns: &columns,
            safe: true,
            has_events: false,
        };
        let (mut items, mut outputs) = self.outputs(&columns, "");
        let ty = self.pick(&TYPES);
        items.push(format!("{} AS o5", self.expr(ty, scope, 2)));
        outputs.push(("o5", ty));
        let filter = self.condition(scope, 2);
        let query = format!("SELECT {} FROM {from} WHERE {filter}", items.join(", "));
        (query, outputs)
    }

    fn joined(&mut self, live: &[EventType]) -> (String, Vec<Column>) {
        let (left, left_columns) = self.source(live);
        let (right, right_columns) = self.source(live);
        let pairs = left_columns.iter().flat_map(|l| {
            let equal = right_columns.iter().filter(move |r| l.1 == r.1);
            equal.map(move |r| (l.0, r.0))
        });
        let pairs = pairs.filter(|(l, _)| {
            let ty = left_columns.iter().find(|column| column.0 == *l);
            ty.is_some_and(|(_, ty)| !matches!(*ty, "JSONB" | "TEXT[]"))
        });
        let pairs: Vec<_> = pairs.collect();
        // A side is one event, prefix or projection.
        if pairs.is_empty() || left.contains(',') || right.contains(',') {
            return self.derived(live);
        }
        let (l, r) = self.pick(&pairs);
        let mut on = format!("l.{l} = r.{r}");
        if pairs.len() > 1 && self.chance(20) {
            let (l, r) = self.pick(&pairs);
            on += &format!(" AND r.{r} = l.{l}");
        }
        let kind = self.pick(&["JOIN", "LEFT JOIN", "LEFT JOIN"]);
        let (mut items, mut outputs) = self.outputs(&left_columns, "l.");
        for (column, ty) in right_columns.iter().take(2) {
            let name = OUTPUTS[outputs.len()];
            items.push(format!("r.{column} AS {name}"));
            outputs.push((name, *ty));
        }
        let filter = match right_columns.first() {
            Some((column, _)) if self.chance(30) => {
                format!(" WHERE r.{column} IS {}NULL", self.pick(&["", "NOT "]))
            }
            _ => String::new(),
        };
        let query = format!(
            "SELECT {} FROM {left} l {kind} {right} r ON {on}{filter}",
            items.join(", ")
        );
        (query, outputs)
    }

    /// Groups of events, or of a projection's rows.
    fn grouped(&mut self, live: &[EventType]) -> (String, Vec<Column>) {
        let (from, columns) = self.source(live);
        let has_events = !self.projections.keys().any(|name| *name == from);
        let scope = Scope {
            columns: &columns,
            safe: true,
            has_events,
        };
        let mut keys = Vec::new();
        let mut items = Vec::new();
        let mut outputs = Vec::new();
        for _ in 0..self.pick(&[0, 1, 1, 1, 2]) {
            let ty = self.pick(&TYPES[..ORDERED]);
            let key = self.expr(ty, scope, 1);
            if key.starts_with(|c: char| c.is_ascii_digit() || "'-TF".contains(c)) {
                continue;
            }
            let name = OUTPUTS[outputs.len()];
            items.push(format!("{key} AS {name}"));
            keys.push(if self.chance(50) {
                name.to_owned()
            } else {
                key
            });
            outputs.push((name, ty));
        }
        for _ in 0..self.rng.usize(1..=3) {
            let name = OUTPUTS[outputs.len()];
            let (item, ty) = self.aggregate(scope);
            items.push(format!("{item} AS {name}"));
            outputs.push((name, ty));
        }
        let mut query = format!("SELECT {}", items.join(", "));
        let mut filter = self.chance(40).then(|| self.condition(scope, 2));
        let mut window = String::new();
        if has_events && self.chance(25) {
            window = format!(" WINDOW SESSION ({})", self.pick(&SESSIONS));
            if self.chance(60) {
                query += ", windowstart AS o9";
                outputs.push(("o9", "TIMESTAMPTZ"));
                filter = Some("_occurred_at IS NOT NULL".to_owned());
            }
        }
        query += &format!(" FROM {from}{window}");
        if let Some(filter) = filter {
            query += &format!(" WHERE {filter}");
        }
        if !keys.is_empty() {
            query += &format!(" GROUP BY {}", keys.join(", "));
        }
        (query, outputs)
    }

    fn aggregate(&mut self, scope: Scope<'_>) -> (String, &'static str) {
        // A sum of BIGINTs from a projection can overflow and later not, as its rows change. One
        // that's kept stops at the first, and the reference only sees how it is now.
        let number = match scope.has_events {
            true => self.pick(&["INT", "BIGINT", "DOUBLE PRECISION"]),
            false => self.pick(&["INT", "DOUBLE PRECISION"]),
        };
        let ordered = self.pick(&TYPES[..ORDERED]);
        let (listed, list) = self.pick(&[("TEXT", "TEXT[]"), ("JSONB", "JSONB")]);
        match self.rng.u32(0..10) {
            0 | 1 => ("count(*)".to_owned(), "BIGINT"),
            2 => (format!("count({})", self.expr(ordered, scope, 1)), "BIGINT"),
            3 => {
                let ty = match number {
                    "DOUBLE PRECISION" => number,
                    _ => "BIGINT",
                };
                (format!("sum({})", self.expr(number, scope, 1)), ty)
            }
            4 => (format!("min({})", self.expr(ordered, scope, 1)), ordered),
            5 => (format!("max({})", self.expr(ordered, scope, 1)), ordered),
            6 => (
                format!("collect_list({})", self.expr(listed, scope, 1)),
                list,
            ),
            7 => (
                format!("collect_set({})", self.expr("TEXT", scope, 1)),
                "TEXT[]",
            ),
            8 if scope.has_events && !self.aggregates.is_empty() => {
                let name = self.pick(&self.aggregates.clone());
                (format!("{name}(*)"), "JSONB")
            }
            _ => {
                let ty = self.pick(&TYPES);
                (
                    format!("latest_by_position({})", self.expr(ty, scope, 1)),
                    ty,
                )
            }
        }
    }

    /// A SELECT that groups, joins or reads a projection, at some position.
    fn read_projection(&mut self, live: &[EventType]) -> String {
        let made: Vec<_> = self.projections.clone().into_iter().collect();
        let at = match self.rng.u32(0..10) {
            0..4 => format!(" AS OF POSITION {}", self.rng.u32(0..25)),
            4 => " WITH (MIN_POSITION = 2)".to_owned(),
            _ => String::new(),
        };
        let query = match self.rng.u32(0..12) {
            0 => return "SELECT * FROM system.projections".to_owned(),
            1 => return "SELECT * FROM system.events".to_owned(),
            2..4 => {
                let (mut query, outputs) = self.grouped(live);
                if self.chance(40) {
                    let n = self.rng.u32(0..3);
                    query += &format!(" HAVING count(*) > {n}");
                }
                if self.chance(20) && outputs.iter().all(|(_, ty)| TYPES[..ORDERED].contains(ty)) {
                    query = query.replacen("SELECT", "SELECT DISTINCT", 1);
                }
                query
            }
            4 => self.joined(live).0,
            _ if made.is_empty() => self.grouped(live).0,
            _ => {
                let (name, columns) = self.pick(&made);
                let scope = Scope {
                    columns: &columns,
                    safe: true,
                    has_events: false,
                };
                let filter = if self.chance(40) {
                    format!(" WHERE {}", self.condition(scope, 2))
                } else {
                    String::new()
                };
                let ty = self.pick(&TYPES[..ORDERED]);
                let order = if self.chance(40) {
                    format!(" ORDER BY {} LIMIT 5", self.expr(ty, scope, 1))
                } else {
                    String::new()
                };
                format!("SELECT * FROM {name}{at}{filter}{order}")
            }
        };
        if query.contains(" AS OF ") || query.contains(" WITH (") {
            return query;
        }
        // The clause goes right after the FROM, before the first of these.
        let ends = [" WINDOW ", " WHERE ", " GROUP BY ", " HAVING "];
        let from = query.find(" FROM ").expect("one");
        let end = ends
            .iter()
            .filter_map(|word| query[from..].find(word))
            .min();
        let end = end.map_or(query.len(), |end| from + end);
        format!("{}{at}{}", &query[..end], &query[end..])
    }

    fn pick<T: Clone>(&mut self, from: &[T]) -> T {
        from[self.rng.usize(..from.len())].clone()
    }

    fn chance(&mut self, percent: u32) -> bool {
        self.rng.u32(0..100) < percent
    }

    fn replace(&mut self, event: EventType) {
        let mut events = self.events.clone();
        events.retain(|e| e.name != event.name);
        events.push(event);
        self.next = Some(events);
    }

    fn create(&mut self) -> String {
        let name = self.pick(&EVENTS);
        let before = self.events.iter().find(|e| e.name == name);
        let version = before.map_or(1, |event| event.versions[event.versions.len() - 1].0 + 1);
        let mut columns = Vec::new();
        for column in COLUMNS {
            if self.chance(60) {
                columns.push((column, self.pick(&TYPES)));
            }
        }
        if columns.is_empty() {
            columns.push(("c0", "INT"));
        }
        let definition = self.definition(&columns, 20, None);
        self.replace(EventType {
            name,
            versions: vec![(version, columns)],
            dropped: false,
        });
        format!("CREATE EVENT {name} VERSION {version} ({definition})")
    }

    fn definition(&mut self, columns: &[Column], not_null: u32, known: Option<&str>) -> String {
        let mut parts = Vec::new();
        for column in columns {
            let mut part = format!("{} {}", column.0, column.1);
            if self.chance(not_null) || known == Some(column.0) {
                part += " NOT NULL";
            }
            if self.chance(20) {
                let scope = Scope {
                    columns: &[*column],
                    safe: true,
                    has_events: true,
                };
                part += &format!(" CHECK ({})", self.condition(scope, 1));
            }
            parts.push(part);
        }
        if self.chance(30) {
            let mut key: Vec<&str> = columns.iter().map(|column| column.0).collect();
            self.rng.shuffle(&mut key);
            key.truncate(self.rng.usize(1..=2));
            parts.push(format!("UNIQUE ({})", key.join(", ")));
        }
        parts.join(", ")
    }

    fn alter(&mut self, event: &EventType) -> String {
        let (last, before) = event.versions[event.versions.len() - 1].clone();
        let version = last + 1;
        let mut columns = before.clone();
        let mut upcast = String::new();
        // A column that no stored event leaves NULL.
        let mut known = None;
        if self.chance(70) {
            let scope = Scope {
                columns: &before,
                safe: true,
                has_events: true,
            };
            let mut items = vec!["*".to_owned()];
            let n = self.rng.usize(..columns.len());
            columns[n].1 = self.pick(&TYPES);
            let mut value = self.expr(columns[n].1, scope, 2);
            if columns[n].1 != "TEXT[]" && self.chance(30) {
                value = format!("coalesce({value}, {})", self.literal(columns[n].1));
                known = Some(columns[n].0);
            }
            items.push(format!("{value} AS {}", columns[n].0));
            upcast = format!(" UPCAST FROM {last} AS SELECT {}", items.join(", "));
        }
        if let Some(column) = COLUMNS.iter().find(|c| !before.iter().any(|b| b.0 == **c)) {
            columns.push((column, self.pick(&TYPES)));
        }
        let definition = self.definition(&columns, 0, known);
        let mut altered = event.clone();
        altered.versions.push((version, columns));
        self.replace(altered);
        format!(
            "ALTER EVENT {} ADD VERSION {version} ({definition}){upcast}",
            event.name
        )
    }

    fn insert(&mut self, event: &EventType) -> String {
        let mut columns = event.versions[event.versions.len() - 1].1.clone();
        if self.chance(60) {
            columns.push(("_id", "TEXT"));
        }
        if self.chance(30) {
            columns.push(("_occurred_at", "TIMESTAMPTZ"));
        }
        self.rng.shuffle(&mut columns);
        let mut rows = Vec::new();
        for _ in 0..self.rng.usize(1..=3) {
            let mut row = Vec::new();
            for (name, ty) in &columns {
                row.push(match *name {
                    "_id" => format!("'i{}'", self.rng.u32(0..12)),
                    _ if self.chance(15) => "NULL".to_owned(),
                    _ => self.literal(ty),
                });
            }
            rows.push(format!("({})", row.join(", ")));
        }
        let names: Vec<&str> = columns.iter().map(|column| column.0).collect();
        let cause = if self.chance(20) {
            " IN RESPONSE TO ('i1', 'i2')"
        } else {
            ""
        };
        format!(
            "INSERT INTO {}{cause} ({}) VALUES {}",
            event.name,
            names.join(", "),
            rows.join(", ")
        )
    }

    fn select(&mut self, live: &[EventType]) -> String {
        let (from, mut columns) = self.from(live);
        columns.extend([
            ("_position", "BIGINT"),
            ("_event", "TEXT"),
            ("_version", "INT"),
            ("_occurred_at", "TIMESTAMPTZ"),
            ("_appended_by", "TEXT"),
            ("_in_response_to", "TEXT[]"),
        ]);
        let scope = Scope {
            columns: &columns,
            safe: self.chance(50),
            has_events: true,
        };
        let mut items = Vec::new();
        let distinct = self.chance(15);
        if !distinct && self.chance(30) {
            items.push("*".to_owned());
        }
        for n in 0..self.rng.usize(1..=3) {
            let ty = self.pick(if distinct { &TYPES[..ORDERED] } else { &TYPES });
            items.push(format!("{} AS o{n}", self.expr(ty, scope, 3)));
        }
        let word = if distinct { "DISTINCT " } else { "" };
        let mut select = format!("SELECT {word}{} FROM {from}", items.join(", "));
        if self.chance(60) {
            select += &format!(" WHERE {}", self.condition(scope, 3));
        }
        if self.chance(50) {
            let ty = self.pick(&TYPES[..ORDERED]);
            let direction = self.pick(&["", " DESC", " ASC NULLS FIRST", " DESC NULLS LAST"]);
            let key = match distinct {
                true => "o0".to_owned(),
                false => self.expr(ty, scope, 1),
            };
            select += &format!(" ORDER BY {key}{direction}");
        }
        if self.chance(20) {
            select += &format!(" LIMIT {}", self.rng.u32(0..6));
        }
        if self.chance(15) {
            select += &format!(" OFFSET {}", self.rng.u32(0..6));
        }
        select
    }

    /// A FROM and the declared columns it exposes.
    fn from(&mut self, live: &[EventType]) -> (String, Vec<Column>) {
        let latest = |event: &EventType| event.versions[event.versions.len() - 1].1.clone();
        match self.rng.u32(0..10) {
            0 => ("log".to_owned(), vec![("data", "JSONB")]),
            1..5 => {
                let event = self.pick(live);
                (event.name.to_owned(), latest(&event))
            }
            5..7 => {
                let event = self.pick(live);
                let (version, columns) = self.pick(&event.versions);
                (format!("{}@{version}", event.name), columns)
            }
            n => {
                let (from, events): (String, Vec<&EventType>) = if n == 7 {
                    (
                        format!("{}, {}", live[0].name, live[1].name),
                        live[..2].iter().collect(),
                    )
                } else {
                    let prefix = live[0].name.split('.').next().expect("a namespace");
                    let under = live.iter().filter(|e| e.name.starts_with(prefix));
                    (format!("{prefix}.*"), under.collect())
                };
                let mut columns = latest(events[0]);
                columns.retain(|c| c.0 != "data" && events.iter().all(|e| latest(e).contains(c)));
                columns.push(("data", "JSONB"));
                (from, columns)
            }
        }
    }

    /// A literal as INSERT takes it, from a pool small enough for values to collide.
    fn literal(&mut self, ty: &str) -> String {
        let pool: &[&str] = match ty {
            "TEXT" => &[
                "''", "'a'", "'B'", "'é'", "'it''s'", "'12'", "'true'", "'\\'", "'É ß'", "'a%_'",
            ],
            "INT" => &["0", "1", "-1", "2", "7", "2147483647", "-2147483648"],
            "BIGINT" => &["0", "1", "-3", "9007199254740993", "9223372036854775807"],
            "DOUBLE PRECISION" => &["0", "0.5", "-1.25", "3", "0.1", "10000000000"],
            "BOOLEAN" => &["TRUE", "FALSE"],
            "TIMESTAMPTZ" => &[
                "'2026-01-02'",
                "'2026-01-02T03:04:05Z'",
                "'2026-01-02T03:04:05.123456789-08:00'",
                "'1969-12-31T23:59:59.5Z'",
                "'2026-12-29 18:05:34.980349+00'",
            ],
            "INTERVAL" => &[
                "'0 seconds'",
                "'5 minutes'",
                "'1 day'",
                "'24 hours'",
                "'90 minutes'",
                "'1 day 02:00:05'",
            ],
            "JSONB" => &[
                r#"'{"a": 1, "bb": [1, 2.5, null], "c": {"a": "x"}}'"#,
                r#"'{"a": 1.0}'"#,
                r#"'[{"a": true}, "y", 3]'"#,
                r#"'"text"'"#,
                "'7'",
                "'null'",
                "'{}'",
            ],
            "TEXT[]" => &["ARRAY['a', 'B']", "ARRAY['é']", "ARRAY['12', '12']"],
            other => unreachable!("no pool for {other}"),
        };
        self.pick(pool).to_owned()
    }

    fn condition(&mut self, scope: Scope<'_>, depth: u32) -> String {
        self.expr("BOOLEAN", scope, depth)
    }

    fn expr(&mut self, ty: &'static str, scope: Scope<'_>, depth: u32) -> String {
        let columns: Vec<&str> = scope
            .columns
            .iter()
            .filter(|column| column.1 == ty)
            .map(|column| column.0)
            .collect();
        if depth == 0 || self.chance(20) {
            if !columns.is_empty() && self.chance(75) {
                return self.pick(&columns).to_owned();
            }
            if ty == "TEXT[]" {
                let array = match scope.has_events {
                    true => "_in_response_to",
                    false => "NULL::TEXT[]",
                };
                return array.to_owned();
            }
            let literal = self.literal(ty);
            return match ty {
                "TIMESTAMPTZ" | "INTERVAL" | "JSONB" => format!("{literal}::{ty}"),
                _ => literal,
            };
        }
        let depth = depth - 1;
        match self.rng.u32(0..10) {
            0 => {
                let args = [self.expr(ty, scope, depth), self.expr(ty, scope, depth)];
                return format!("coalesce({})", args.join(", "));
            }
            1 => {
                let when = self.condition(scope, depth);
                let (then, other) = (self.expr(ty, scope, depth), self.expr(ty, scope, depth));
                return format!("CASE WHEN {when} THEN {then} ELSE {other} END");
            }
            _ => {}
        }
        if ty != "JSONB" && ty != "TEXT[]" && self.chance(10) {
            let name = self.pick(&["greatest", "least", "nullif"]);
            let left = self.expr(ty, scope, depth);
            return format!("{name}({left}, {})", self.expr(ty, scope, depth));
        }
        match ty {
            "BOOLEAN" => self.predicate(scope, depth),
            "TEXT" if self.chance(50) => self.text(scope, depth),
            "INT" if self.chance(30) => format!("length({})", self.expr("TEXT", scope, depth)),
            "DOUBLE PRECISION" if self.chance(30) => {
                format!("round({})", self.expr(ty, scope, depth))
            }
            "TEXT" if self.chance(50) => {
                let from = self.pick(&["INT", "BIGINT", "BOOLEAN", "TIMESTAMPTZ", "INTERVAL"]);
                format!("({})::TEXT", self.expr(from, scope, depth))
            }
            "TEXT" => format!("({} ->> {})", self.expr("JSONB", scope, depth), self.key()),
            "JSONB" => format!("({} -> {})", self.expr("JSONB", scope, depth), self.key()),
            "INT" | "BIGINT" | "DOUBLE PRECISION" if !scope.safe => match self.rng.u32(0..5) {
                0 => format!("(- {})", self.expr(ty, scope, depth)),
                1 => {
                    let from = self.pick(&["TEXT", "DOUBLE PRECISION", "BIGINT", "INT"]);
                    format!("({})::{ty}", self.expr(from, scope, depth))
                }
                _ => {
                    let op = match ty {
                        "DOUBLE PRECISION" => self.pick(&["+", "-", "*", "/"]),
                        _ => self.pick(&["+", "-", "*", "/", "%"]),
                    };
                    let left = self.expr(ty, scope, depth);
                    format!("({left} {op} {})", self.expr(ty, scope, depth))
                }
            },
            "BIGINT" => format!("({})::BIGINT", self.expr("INT", scope, depth)),
            _ => self.expr(ty, scope, 0),
        }
    }

    fn text(&mut self, scope: Scope<'_>, depth: u32) -> String {
        let text = self.expr("TEXT", scope, depth);
        match self.rng.u32(0..5) {
            0 | 1 => {
                let ty = self.pick(&["TEXT", "INT", "BOOLEAN", "TIMESTAMPTZ", "INTERVAL"]);
                format!("({text} || {})", self.expr(ty, scope, depth))
            }
            2 => {
                let name = self.pick(&["lower", "upper", "trim"]);
                format!("{name}({text})")
            }
            3 if !scope.safe => {
                let (start, length) = (self.expr("INT", scope, 0), self.expr("INT", scope, 0));
                format!("substring({text}, {start}, {length})")
            }
            _ => {
                let length = self.pick(&["", ", 0", ", 1", ", 3"]);
                format!("substring({text}, {}{length})", self.rng.i32(-2..4))
            }
        }
    }

    fn predicate(&mut self, scope: Scope<'_>, depth: u32) -> String {
        let not = self.pick(&["", "NOT "]);
        match self.rng.u32(0..13) {
            10 => {
                let ty = self.pick(&TYPES[..ORDERED]);
                let of = self.expr(ty, scope, depth);
                let (low, high) = (self.expr(ty, scope, 0), self.expr(ty, scope, 0));
                format!("({of}) {not}BETWEEN {low} AND {high}")
            }
            11 | 12 => {
                let like = self.pick(&["LIKE", "ILIKE"]);
                let of = self.expr("TEXT", scope, depth);
                // A pattern that ends with a backslash fails.
                let pattern = match scope.safe {
                    false if self.chance(30) => self.expr("TEXT", scope, 0),
                    _ => self
                        .pick(&[
                            "''", "'%'", "'_'", "'a%'", "'%É%'", "'%\\%%'", "'_\\__'", "'\\a%_'",
                            "'%s%s%'", "'t__e'", "'\\\\'",
                        ])
                        .to_owned(),
                };
                format!("({of}) {not}{like} {pattern}")
            }
            0 => format!("NOT ({})", self.condition(scope, depth)),
            1..4 => {
                let op = self.pick(&["AND", "OR"]);
                let left = self.condition(scope, depth);
                format!("({left}) {op} ({})", self.condition(scope, depth))
            }
            4 => {
                let ty = self.pick(&TYPES);
                let not = self.pick(&["", "NOT "]);
                format!("({}) IS {not}NULL", self.expr(ty, scope, depth))
            }
            5 => {
                let ty = self.pick(&TYPES[..=ORDERED]);
                let not = self.pick(&["", "NOT "]);
                let of = self.expr(ty, scope, depth);
                let items = [self.expr(ty, scope, depth), self.expr(ty, scope, depth)];
                format!("({of}) {not}IN ({})", items.join(", "))
            }
            6 => {
                let array = self.expr("TEXT[]", scope, 0);
                format!("{} = ANY({array})", self.expr("TEXT", scope, depth))
            }
            _ => {
                let (ty, op) = if self.chance(20) {
                    ("JSONB", self.pick(&["=", "<>"]))
                } else {
                    let ty = self.pick(&TYPES[..ORDERED]);
                    (ty, self.pick(&["=", "<>", "<", "<=", ">", ">="]))
                };
                let left = self.expr(ty, scope, depth);
                format!("({left}) {op} ({})", self.expr(ty, scope, depth))
            }
        }
    }

    fn key(&mut self) -> &'static str {
        self.pick(&["'a'", "'bb'", "'c'", "'c0'", "'name'", "0", "1", "-1"])
    }
}
