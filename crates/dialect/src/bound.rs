//! Bound statements: every name resolved, every expression typed. This is what the compiler
//! and the reference interpreter read.

use std::sync::Arc;

use crate::ast::BinaryOp;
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
        /// store has the others, and every column of `system.mcp_servers` and `system.keys`.
        rows: Vec<Vec<Const>>,
    },
}

/// A read-only `system.*` view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    /// One row per listener.
    McpServers,
    TargetTypes,
    Targets,
    Subscriptions,
    /// One row per key of each subscription.
    Keys,
}

const TEXTS: Type = Type::Array(crate::types::Scalar::Text);

impl View {
    pub const ALL: [Self; 5] = [
        Self::McpServers,
        Self::TargetTypes,
        Self::Targets,
        Self::Subscriptions,
        Self::Keys,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::McpServers => "system.mcp_servers",
            Self::TargetTypes => "system.target_types",
            Self::Targets => "system.targets",
            Self::Subscriptions => "system.subscriptions",
            Self::Keys => "system.keys",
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
                ("partition_by", TEXTS),
                ("coalesce_after", Type::Interval),
                ("max_attempts", Type::Int),
                ("deliver_to", Type::Text),
                ("options", Type::Jsonb),
                ("origin", Type::Text),
                ("origin_key", Type::Text),
                ("error", Type::Text),
            ],
            Self::Keys => &[
                ("subscription", Type::Text),
                ("key", Type::Text),
                ("position", Type::BigInt),
                ("lag", Type::BigInt),
                ("leased_by", Type::Text),
                ("leased_until", Type::Timestamptz),
                ("attempts", Type::Int),
                ("status", Type::Text),
            ],
        }
    }

    /// The leading columns that name a row.
    pub fn key(self) -> &'static [(&'static str, Type)] {
        match self {
            Self::McpServers | Self::Keys => &self.columns()[..2],
            _ => &self.columns()[..1],
        }
    }
}

/// A subscription's query, and the parts of its key.
#[derive(Debug, Clone)]
pub struct Subscription {
    pub query: Select,
    pub key: Vec<Expr>,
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
    /// Conditions are booleans; a `CASE x WHEN y` has become `CASE WHEN x = y`.
    Case {
        branches: Vec<(Expr, Expr)>,
        otherwise: Expr,
    },
    Cast(Expr),
    Coalesce(Vec<Expr>),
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
