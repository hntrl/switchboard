//! Bound statements: every name resolved, every expression typed. This is what the compiler
//! and the reference interpreter read.

use std::sync::Arc;

use crate::ast::{BinaryOp, Builtin, Function};
use crate::catalog::EventType;
use crate::types::{Const, Type};

/// The key of the whole payload, exposed as `data` on `log` and unions. Declared columns
/// can't start with `_`, so it never collides with a column named `data`.
pub const PAYLOAD: &str = "_data";

/// The columns the layer sets on every event.
pub const SYSTEM_COLUMNS: [(&str, Type); 8] = [
    ("_position", Type::BigInt),
    ("_event", Type::Text),
    ("_version", Type::Int),
    ("_id", Type::Text),
    ("_occurred_at", Type::Timestamptz),
    ("_recorded_at", Type::Timestamptz),
    ("_appended_by", Type::Text),
    ("_in_response_to", Type::Array(crate::types::Scalar::Text)),
];

#[derive(Debug, Clone)]
pub struct Select {
    pub relation: Relation,
    pub outputs: Vec<Output>,
    pub filter: Option<Expr>,
    /// Always ends with a key of the relation, so the order is total.
    pub order_by: Vec<OrderBy>,
    pub limit: Option<u64>,
    pub offset: u64,
}

#[derive(Debug, Clone)]
pub enum Relation {
    /// Every event, exactly as stored.
    Log,
    /// The union of these event types, exposing `columns`.
    Events {
        reads: Vec<Read>,
        columns: Vec<String>,
    },
    View {
        view: View,
        /// What the catalog says: a row of the view's leading columns for each resource. The
        /// store has the others, and every column of the views it has no part in.
        rows: Vec<Vec<Const>>,
    },
    Projection(Box<Projection>),
    /// The groups of a `GROUP BY`.
    Fold(Box<Fold>),
    Join(Box<Join>),
}

/// The key of a row's place among the rows of a projection, a fold or a join: the position of
/// its first event, or one for each side of a join.
pub const ORDER: &str = "_order";

/// The positions of the events that a projection's row was folded from.
pub const SOURCES: &str = "_sources";

const POSITIONS: Type = Type::Array(crate::types::Scalar::BigInt);

impl Relation {
    /// The columns that put its rows in a total order.
    pub fn key(&self) -> Vec<(&'static str, Type)> {
        match self {
            Self::Log | Self::Events { .. } => SYSTEM_COLUMNS[..1].to_vec(),
            Self::View { view, .. } => view.key().to_vec(),
            Self::Projection(_) | Self::Fold(_) | Self::Join(_) => vec![(ORDER, POSITIONS)],
        }
    }

    pub fn is_events(&self) -> bool {
        matches!(self, Self::Log | Self::Events { .. })
    }

    /// How many positions its [`ORDER`] has.
    pub fn width(&self) -> usize {
        match self {
            Self::Log | Self::Events { .. } | Self::View { .. } | Self::Fold(_) => 1,
            Self::Projection(projection) => projection.query.relation.width(),
            Self::Join(join) => join.left.relation.width() + join.right.relation.width(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Projection {
    pub name: String,
    pub columns: Vec<(String, Type)>,
    /// Without an order: its rows are all kept.
    pub query: Select,
}

/// One row per value of `keys`, or per session of it, folded in the rows' order. Its columns
/// are `k0` and on for the keys, `a0` and on for the aggregates, and [`WINDOWSTART`].
#[derive(Debug, Clone)]
pub struct Fold {
    pub relation: Relation,
    pub filter: Option<Expr>,
    /// Empty for one group of everything, which is there even with nothing in it.
    pub keys: Vec<Expr>,
    pub aggregates: Vec<Aggregate>,
    /// The longest gap inside a session, in seconds.
    pub session: Option<u32>,
}

pub const WINDOWSTART: &str = "windowstart";

#[derive(Debug, Clone, PartialEq)]
pub struct Aggregate {
    pub function: Folder,
    /// The one argument, or for [`Folder::Defined`] each column that its step reads.
    pub args: Vec<(String, Expr)>,
    pub ty: Type,
}

/// How an aggregate takes in one more row.
#[derive(Debug, Clone, PartialEq)]
pub enum Folder {
    Builtin(Builtin),
    /// Made by `CREATE AGGREGATE`.
    Defined(Arc<crate::catalog::Aggregate>),
}

/// Pairs of rows for which every pair of `on` is equal. Its columns are those of both sides,
/// `l.` or `r.` before their keys.
#[derive(Debug, Clone)]
pub struct Join {
    pub left: Side,
    pub right: Side,
    /// Keeps a row on the left that matches nothing.
    pub is_left: bool,
    pub on: Vec<(Expr, Expr)>,
}

#[derive(Debug, Clone)]
pub struct Side {
    pub relation: Relation,
    /// The keys of its columns.
    pub columns: Vec<(String, Type)>,
}

/// A read-only `system.*` view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    /// One row per listener.
    McpServers,
    Events,
    TargetTypes,
    Targets,
    Subscriptions,
    /// One row per key of each subscription.
    Keys,
    /// One row per time a key was leased.
    Deliveries,
    Projections,
}

const TEXTS: Type = Type::Array(crate::types::Scalar::Text);
const BIGINTS: Type = Type::Array(crate::types::Scalar::BigInt);

impl View {
    pub const ALL: [Self; 8] = [
        Self::McpServers,
        Self::Events,
        Self::TargetTypes,
        Self::Targets,
        Self::Subscriptions,
        Self::Keys,
        Self::Deliveries,
        Self::Projections,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::McpServers => "system.mcp_servers",
            Self::TargetTypes => "system.target_types",
            Self::Targets => "system.targets",
            Self::Subscriptions => "system.subscriptions",
            Self::Keys => "system.keys",
            Self::Deliveries => "system.deliveries",
            Self::Events => "system.events",
            Self::Projections => "system.projections",
        }
    }

    pub fn columns(self) -> &'static [(&'static str, Type)] {
        match self {
            Self::McpServers => &[
                ("server", Type::Text),
                ("event", Type::Text),
                ("cursor", Type::Text),
                ("last_append", Type::Timestamptz),
                ("status", Type::Text),
                ("error", Type::Text),
                ("last_gap", Type::Timestamptz),
            ],
            Self::Events => &[
                ("name", Type::Text),
                ("version", Type::Int),
                ("definition", Type::Text),
            ],
            Self::Projections => &[
                ("name", Type::Text),
                ("version", Type::Int),
                ("query", Type::Text),
                ("sources", TEXTS),
                ("position", Type::BigInt),
                ("lag", Type::BigInt),
                ("status", Type::Text),
                ("error", Type::Text),
            ],
            Self::TargetTypes => &[
                ("name", Type::Text),
                ("version", Type::Int),
                ("definition", Type::Text),
            ],
            Self::Targets => &[
                ("name", Type::Text),
                ("type", Type::Text),
                ("options", Type::Jsonb),
                ("subscriptions", TEXTS),
                ("workers_online", Type::BigInt),
                ("backlog", Type::BigInt),
            ],
            Self::Subscriptions => &[
                ("name", Type::Text),
                ("query", Type::Text),
                ("sources", TEXTS),
                ("partition_by", TEXTS),
                ("coalesce_after", Type::Interval),
                ("max_attempts", Type::Int),
                ("retry_after", Type::Interval),
                ("retry_up_to", Type::Interval),
                ("deliver_to", Type::Text),
                ("options", Type::Jsonb),
                ("option_columns", Type::Jsonb),
                ("origin", Type::Text),
                ("origin_key", Type::Text),
            ],
            Self::Keys => &[
                ("subscription", Type::Text),
                ("key", Type::Text),
                ("position", Type::BigInt),
                ("lag", Type::BigInt),
                ("leased_by", Type::Text),
                ("leased_until", Type::Timestamptz),
                ("attempts", Type::Int),
                ("retry_at", Type::Timestamptz),
                ("status", Type::Text),
            ],
            Self::Deliveries => &[
                ("subscription", Type::Text),
                ("key", Type::Text),
                ("started_at", Type::Timestamptz),
                ("positions", BIGINTS),
                ("attempt", Type::Int),
                ("target", Type::Text),
                ("worker", Type::Text),
                ("acked_at", Type::Timestamptz),
                ("ended_at", Type::Timestamptz),
                ("outcome", Type::Text),
                ("error", Type::Text),
            ],
        }
    }

    /// The leading columns that name a row.
    pub fn key(self) -> &'static [(&'static str, Type)] {
        match self {
            Self::McpServers | Self::Keys => &self.columns()[..2],
            Self::Deliveries => &self.columns()[..3],
            _ => &self.columns()[..1],
        }
    }
}

/// A subscription's query, and the parts of its key.
#[derive(Debug, Clone)]
pub struct Subscription {
    pub query: Select,
    pub key: Vec<Expr>,
    /// The options that get their value from the event.
    pub options: Vec<(String, Expr)>,
}

/// An event type read at one version: events written at it, and earlier ones upcast to it.
#[derive(Debug, Clone)]
pub struct Read {
    pub event: Arc<EventType>,
    pub version: u32,
}

#[derive(Debug, Clone)]
pub struct Output {
    pub name: String,
    pub expr: Expr,
}

#[derive(Debug, Clone)]
pub struct OrderBy {
    pub expr: Expr,
    pub descending: bool,
    pub nulls_first: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Expr {
    pub kind: Box<ExprKind>,
    pub ty: Type,
}

impl Expr {
    pub fn new(kind: ExprKind, ty: Type) -> Self {
        Self {
            kind: Box::new(kind),
            ty,
        }
    }

    pub fn null(ty: Type) -> Self {
        Self::new(ExprKind::Const(Const::Null), ty)
    }

    pub fn column(key: impl Into<String>, ty: Type) -> Self {
        Self::new(ExprKind::Column(key.into()), ty)
    }

    /// Calls `visit` on the key and type of every column it reads.
    pub fn columns(&mut self, visit: &mut impl FnMut(&mut String, Type)) {
        match &mut *self.kind {
            ExprKind::Column(key) => visit(key, self.ty),
            ExprKind::Const(_) => {}
            ExprKind::Not(inner)
            | ExprKind::Negate(inner)
            | ExprKind::Cast(inner)
            | ExprKind::ToJsonb(inner)
            | ExprKind::IsNull { expr: inner, .. } => inner.columns(visit),
            ExprKind::Binary { left, right, .. }
            | ExprKind::EqAny {
                expr: left,
                array: right,
            }
            | ExprKind::Like {
                expr: left,
                pattern: right,
                ..
            }
            | ExprKind::JsonbSet {
                target: left,
                value: right,
                ..
            } => {
                left.columns(visit);
                right.columns(visit);
            }
            ExprKind::In { expr, list, .. } => {
                expr.columns(visit);
                list.iter_mut().for_each(|item| item.columns(visit));
            }
            ExprKind::Case {
                branches,
                otherwise,
            } => {
                for (when, then) in branches {
                    when.columns(visit);
                    then.columns(visit);
                }
                otherwise.columns(visit);
            }
            ExprKind::Call { args, .. } => args.iter_mut().for_each(|arg| arg.columns(visit)),
        }
    }
}

/// Operands already have matching types: the binder adds a `Cast` wherever they don't.
#[derive(Debug, Clone, PartialEq)]
pub enum ExprKind {
    /// A declared column, a system column or [`PAYLOAD`].
    Column(String),
    Const(Const),
    Not(Expr),
    Negate(Expr),
    Binary {
        op: BinaryOp,
        left: Expr,
        right: Expr,
    },
    IsNull {
        expr: Expr,
        negated: bool,
    },
    In {
        expr: Expr,
        list: Vec<Expr>,
        negated: bool,
    },
    EqAny {
        expr: Expr,
        array: Expr,
    },
    Like {
        expr: Expr,
        pattern: Expr,
        ignores_case: bool,
        negated: bool,
    },
    /// Conditions are booleans; a `CASE x WHEN y` has become `CASE WHEN x = y`.
    Case {
        branches: Vec<(Expr, Expr)>,
        otherwise: Expr,
    },
    Cast(Expr),
    /// Any function but the two below.
    Call {
        function: Function,
        args: Vec<Expr>,
    },
    JsonbSet {
        target: Expr,
        path: Vec<String>,
        value: Expr,
    },
    ToJsonb(Expr),
}

/// A bound INSERT: each row is the event's payload plus the writer's system columns.
#[derive(Debug, Clone)]
pub struct Insert {
    pub event: Arc<EventType>,
    pub in_response_to: Vec<String>,
    pub rows: Vec<Row>,
}

#[derive(Debug, Clone, Default)]
pub struct Row {
    pub id: Option<String>,
    pub occurred_at: Option<jiff::Timestamp>,
    /// The declared columns that aren't NULL.
    pub data: serde_json::Map<String, serde_json::Value>,
}
