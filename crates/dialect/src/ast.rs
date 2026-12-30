//! Our AST: the whole language. Nothing outside it can be expressed, stored or compiled.

use std::fmt;

use serde_json::{Map, Value as Json};

use crate::diagnostic::Location;
use crate::types::Type;

/// A name and where it was written. Equality ignores the location, so a printed and
/// re-parsed statement equals the original.
///
/// An event name is its segments joined with dots; no segment contains one.
#[derive(Clone)]
pub struct Name {
    pub value: String,
    pub at: Option<Location>,
}

impl PartialEq for Name {
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value
    }
}

impl fmt::Debug for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "`{}`", self.value)
    }
}

impl From<&str> for Name {
    fn from(value: &str) -> Self {
        Self {
            value: value.to_owned(),
            at: None,
        }
    }
}

/// A credential. It prints as `<hidden>`, which doesn't parse, so no statement, error or log
/// line can show it, and none that hides it can be run again.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The credential itself, to send or store.
    pub fn reveal(&self) -> &str {
        &self.0
    }

    /// `text` without the credential, for text that someone who has it wrote.
    pub fn hide_in(&self, text: &str) -> String {
        text.replace(&self.0, &self.to_string())
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<hidden>")
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self}")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Statement {
    CreateEvent {
        event: Name,
        schema: Schema,
    },
    /// `ALTER EVENT … ADD VERSION`.
    AddVersion {
        event: Name,
        schema: Schema,
        upcast: Option<Upcast>,
    },
    DropEvent {
        event: Name,
    },
    AttachMcpServer {
        server: Name,
        url: String,
        /// Empty for every event type the server offers.
        listen: Vec<Listen>,
        /// The bearer token to send it. Never in a recorded definition.
        token: Option<Secret>,
        /// `AUTO REFRESH ON`: its event types are read again whenever they change.
        auto_refresh: bool,
    },
    /// `ALTER MCP SERVER … REFRESH`.
    RefreshMcpServer {
        server: Name,
    },
    /// `ALTER MCP SERVER … AUTO REFRESH`.
    SetAutoRefresh {
        server: Name,
        on: bool,
    },
    /// `ALTER MCP SERVER … TOKEN`.
    SetMcpToken {
        server: Name,
        token: Secret,
    },
    DetachMcpServer {
        server: Name,
    },
    CreateTargetType {
        if_not_exists: bool,
        target_type: TargetType,
    },
    DropTargetType {
        target_type: Name,
    },
    CreateTarget {
        target: Name,
        ty: Name,
        options: Vec<(Name, InsertValue)>,
    },
    AlterTarget {
        target: Name,
        options: Vec<(Name, InsertValue)>,
    },
    DropTarget {
        target: Name,
    },
    CreateSubscription(Subscription),
    /// The whole definition again, without `FROM POSITION`.
    AlterSubscription(Subscription),
    DropSubscription {
        subscription: Name,
    },
    ResumeKey {
        subscription: Name,
        key: String,
    },
    SkipEvent {
        subscription: Name,
        key: String,
        position: u64,
    },
    CreateProjection {
        projection: Name,
        query: Select,
    },
    /// `ALTER PROJECTION … AS SELECT`: the whole query again.
    AlterProjection {
        projection: Name,
        query: Select,
    },
    DropProjection {
        projection: Name,
    },
    CreateAggregate(Aggregate),
    Insert(Insert),
    Select(Select),
}

/// `CREATE AGGREGATE name(row source, …) (STATE = …, INIT = …, STEP = …)`.
#[derive(Debug, Clone, PartialEq)]
pub struct Aggregate {
    pub name: Name,
    /// What `STEP` calls the event.
    pub row: Name,
    pub from: Vec<Source>,
    pub state: Type,
    pub init: InsertValue,
    /// The next state, from `state` and the event.
    pub step: Expr,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Subscription {
    pub name: Name,
    /// Without the clauses that only a read has.
    pub query: Select,
    pub partition_by: Vec<Name>,
    /// In seconds.
    pub coalesce_after: Option<u32>,
    pub max_attempts: u32,
    pub retry: Retry,
    pub deliver_to: DeliverTo,
    pub options: Vec<(Name, OptionValue)>,
    pub from_position: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DeliverTo {
    Target(Name),
    /// `CURRENT`: back to the run that issues the statement. The text can't say which that is,
    /// so whoever runs the statement fills it in.
    Current(Option<Run>),
}

/// What a subscription's `WITH` sets an option to.
#[derive(Debug, Clone, PartialEq)]
pub enum OptionValue {
    Constant(InsertValue),
    /// What a column holds in the event that's delivered.
    Column(Name),
}

/// A delivery that's in progress, by the subscription and the key it's for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub subscription: String,
    pub key: String,
    /// What the options were set to for it, without the defaults.
    pub options: Map<String, Json>,
}

/// How many times a key is delivered before it parks, unless `MAX ATTEMPTS` says.
pub const MAX_ATTEMPTS: u32 = 5;

/// How long a key waits after a failed delivery, in seconds. It's twice as long each time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retry {
    pub after: u32,
    pub up_to: u32,
}

/// What applies unless `RETRY AFTER` says.
pub const RETRY: Retry = Retry {
    after: 1,
    up_to: 60,
};

#[derive(Debug, Clone, PartialEq)]
pub struct TargetType {
    pub name: Name,
    pub version: u32,
    pub target_options: Vec<OptionDef>,
    pub subscription_options: Vec<OptionDef>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OptionDef {
    pub name: Name,
    pub ty: Type,
    pub not_null: bool,
    pub default: Option<InsertValue>,
}

/// `incident.triggered (priority = 'P1')`: an MCP server's event type, by the server's own
/// name for it, and the arguments to subscribe with.
#[derive(Debug, Clone, PartialEq)]
pub struct Listen {
    pub event: Name,
    pub arguments: Vec<(Name, InsertValue)>,
}

/// One version of an event type, as written.
#[derive(Debug, Clone, PartialEq)]
pub struct Schema {
    pub version: u32,
    pub columns: Vec<ColumnDef>,
    pub unique: Vec<Vec<Name>>,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ColumnDef {
    pub name: Name,
    pub ty: Type,
    pub not_null: bool,
    pub check: Option<Expr>,
}

/// `UPCAST FROM <from> AS SELECT <items>`.
#[derive(Debug, Clone, PartialEq)]
pub struct Upcast {
    pub from: u32,
    pub items: Vec<SelectItem>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Insert {
    pub event: Name,
    pub in_response_to: Vec<String>,
    pub columns: Vec<Name>,
    pub rows: Vec<Vec<InsertValue>>,
}

/// `VALUES`, options and `LISTEN` arguments hold literals, never expressions.
#[derive(Debug, Clone, PartialEq)]
pub enum InsertValue {
    Literal(Literal),
    Array(Vec<Literal>),
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Select {
    pub distinct: bool,
    pub items: Vec<SelectItem>,
    /// More than one source is their union, not a join.
    pub from: Vec<Source>,
    pub alias: Option<Name>,
    pub join: Option<Join>,
    pub as_of: Option<u64>,
    /// `WITH (MIN_POSITION = n)`
    pub min_position: Option<u64>,
    /// `WINDOW SESSION (…)`: the longest gap inside a session, in seconds.
    pub session: Option<u32>,
    pub filter: Option<Expr>,
    pub group_by: Vec<Expr>,
    pub having: Option<Expr>,
    pub order_by: Vec<OrderBy>,
    pub limit: Option<u64>,
    pub offset: Option<u64>,
}

impl Select {
    pub fn sources(&self) -> impl Iterator<Item = &Source> {
        self.from
            .iter()
            .chain(self.join.iter().map(|join| &join.source))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Join {
    /// `LEFT JOIN`
    pub is_left: bool,
    pub source: Source,
    pub alias: Option<Name>,
    pub on: Expr,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SelectItem {
    Wildcard,
    Expr { expr: Expr, alias: Option<Name> },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    /// `log`: every event.
    Log,
    /// `x`, or `x@1`. Without a dot in its name, it's a projection.
    Event { name: Name, version: Option<u32> },
    /// `github.*`; the name leaves out the `.*`.
    Prefix(Name),
    /// `CRON('0 9 * * 1-5', 'America/Los_Angeles')`: a subscription's own ticks.
    Cron(Cron),
}

/// A schedule that comes up. Two are equal if they're written the same, bar the spaces.
#[derive(Debug, Clone, PartialEq)]
pub struct Cron {
    /// Five fields with a space between them.
    pub schedule: Name,
    /// An IANA name.
    pub time_zone: Name,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OrderBy {
    pub expr: Expr,
    pub descending: bool,
    pub nulls_first: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Literal {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
}

/// An expression and where it starts. Equality ignores the location.
#[derive(Clone)]
pub struct Expr {
    pub kind: Box<ExprKind>,
    pub at: Option<Location>,
}

impl PartialEq for Expr {
    fn eq(&self, other: &Self) -> bool {
        self.kind == other.kind
    }
}

impl fmt::Debug for Expr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.kind.fmt(f)
    }
}

impl From<ExprKind> for Expr {
    fn from(kind: ExprKind) -> Self {
        Self {
            kind: Box::new(kind),
            at: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExprKind {
    Column {
        /// The alias before it. In `a.b.column` it's `a.b`, which nothing is called.
        qualifier: Option<Name>,
        name: Name,
    },
    Literal(Literal),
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
    /// `<expr> BETWEEN <low> AND <high>`.
    Between {
        expr: Expr,
        low: Expr,
        high: Expr,
        negated: bool,
    },
    /// `<expr> LIKE <pattern>`, or `ILIKE`.
    Like {
        expr: Expr,
        pattern: Expr,
        ignores_case: bool,
        negated: bool,
    },
    /// `<expr> = ANY(<array>)`.
    EqAny {
        expr: Expr,
        array: Expr,
    },
    Case {
        operand: Option<Expr>,
        /// `WHEN … THEN …`
        branches: Vec<(Expr, Expr)>,
        otherwise: Option<Expr>,
    },
    Cast {
        expr: Expr,
        ty: Type,
    },
    Call {
        function: Function,
        args: Vec<Expr>,
    },
    /// A call of any other name: an aggregate, if there is one.
    Aggregate {
        name: Name,
        /// `None` for `*`.
        arg: Option<Expr>,
    },
}

impl Expr {
    /// The expressions directly inside this one.
    pub fn children(&self) -> Vec<&Expr> {
        match &*self.kind {
            ExprKind::Column { .. }
            | ExprKind::Literal(_)
            | ExprKind::Aggregate { arg: None, .. } => Vec::new(),
            ExprKind::Not(inner)
            | ExprKind::Negate(inner)
            | ExprKind::IsNull { expr: inner, .. }
            | ExprKind::Cast { expr: inner, .. }
            | ExprKind::Aggregate {
                arg: Some(inner), ..
            } => vec![inner],
            ExprKind::Binary { left, right, .. } => vec![left, right],
            ExprKind::EqAny { expr, array } => vec![expr, array],
            ExprKind::Between {
                expr, low, high, ..
            } => vec![expr, low, high],
            ExprKind::Like { expr, pattern, .. } => vec![expr, pattern],
            ExprKind::In { expr, list, .. } => std::iter::once(expr).chain(list).collect(),
            ExprKind::Case {
                operand,
                branches,
                otherwise,
            } => {
                let branches = branches.iter().flat_map(|(when, then)| [when, then]);
                operand.iter().chain(branches).chain(otherwise).collect()
            }
            ExprKind::Call { args, .. } => args.iter().collect(),
        }
    }

    /// [`Self::children`], in the same order.
    pub fn children_mut(&mut self) -> Vec<&mut Expr> {
        match &mut *self.kind {
            ExprKind::Column { .. }
            | ExprKind::Literal(_)
            | ExprKind::Aggregate { arg: None, .. } => Vec::new(),
            ExprKind::Not(inner)
            | ExprKind::Negate(inner)
            | ExprKind::IsNull { expr: inner, .. }
            | ExprKind::Cast { expr: inner, .. }
            | ExprKind::Aggregate {
                arg: Some(inner), ..
            } => vec![inner],
            ExprKind::Binary { left, right, .. } => vec![left, right],
            ExprKind::EqAny { expr, array } => vec![expr, array],
            ExprKind::Between {
                expr, low, high, ..
            } => vec![expr, low, high],
            ExprKind::Like { expr, pattern, .. } => vec![expr, pattern],
            ExprKind::In { expr, list, .. } => std::iter::once(expr).chain(list).collect(),
            ExprKind::Case {
                operand,
                branches,
                otherwise,
            } => {
                let branches = branches.iter_mut().flat_map(|(when, then)| [when, then]);
                operand
                    .iter_mut()
                    .chain(branches)
                    .chain(otherwise)
                    .collect()
            }
            ExprKind::Call { args, .. } => args.iter_mut().collect(),
        }
    }

    /// The names of the aggregates it calls.
    pub fn aggregates(&self) -> Vec<&Name> {
        let own = match &*self.kind {
            ExprKind::Aggregate { name, .. } => Some(name),
            _ => None,
        };
        let children = self.children().into_iter();
        own.into_iter()
            .chain(children.flat_map(Self::aggregates))
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    Or,
    And,
    Eq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    Add,
    Subtract,
    Multiply,
    Divide,
    Modulo,
    /// `->`
    JsonGet,
    /// `->>`
    JsonGetText,
    /// `||`
    Concat,
}

impl BinaryOp {
    pub fn sql(self) -> &'static str {
        match self {
            Self::Or => "OR",
            Self::And => "AND",
            Self::Eq => "=",
            Self::NotEq => "<>",
            Self::Lt => "<",
            Self::LtEq => "<=",
            Self::Gt => ">",
            Self::GtEq => ">=",
            Self::Add => "+",
            Self::Subtract => "-",
            Self::Multiply => "*",
            Self::Divide => "/",
            Self::Modulo => "%",
            Self::JsonGet => "->",
            Self::JsonGetText => "->>",
            Self::Concat => "||",
        }
    }
}

/// The function allowlist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Function {
    Coalesce,
    JsonbSet,
    ToJsonb,
    Nullif,
    Greatest,
    Least,
    Lower,
    Upper,
    Length,
    Trim,
    Substring,
    Round,
}

impl Function {
    pub const ALL: &[Self] = &[
        Self::Coalesce,
        Self::JsonbSet,
        Self::ToJsonb,
        Self::Nullif,
        Self::Greatest,
        Self::Least,
        Self::Lower,
        Self::Upper,
        Self::Length,
        Self::Trim,
        Self::Substring,
        Self::Round,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Coalesce => "coalesce",
            Self::JsonbSet => "jsonb_set",
            Self::ToJsonb => "to_jsonb",
            Self::Nullif => "nullif",
            Self::Greatest => "greatest",
            Self::Least => "least",
            Self::Lower => "lower",
            Self::Upper => "upper",
            Self::Length => "length",
            Self::Trim => "trim",
            Self::Substring => "substring",
            Self::Round => "round",
        }
    }

    /// Its arguments, as an error shows them, and whether it can take `n`.
    pub fn takes(self, n: usize) -> (&'static str, bool) {
        match self {
            Self::Coalesce | Self::Greatest | Self::Least => ("(a, b, …)", n > 0),
            Self::JsonbSet => ("(json, '{path}', value)", n == 3),
            Self::ToJsonb => ("(value)", n == 1),
            Self::Nullif => ("(value, null_if_it_is)", n == 2),
            Self::Lower | Self::Upper | Self::Length | Self::Trim => ("(text)", n == 1),
            Self::Substring => ("(text, start, length)", n == 2 || n == 3),
            Self::Round => ("(number)", n == 1),
        }
    }
}

/// The aggregates that are built in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Builtin {
    Count,
    Sum,
    Min,
    Max,
    LatestByPosition,
    CollectList,
    CollectSet,
}

impl Builtin {
    pub const ALL: &[Self] = &[
        Self::Count,
        Self::Sum,
        Self::Min,
        Self::Max,
        Self::LatestByPosition,
        Self::CollectList,
        Self::CollectSet,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Count => "count",
            Self::Sum => "sum",
            Self::Min => "min",
            Self::Max => "max",
            Self::LatestByPosition => "latest_by_position",
            Self::CollectList => "collect_list",
            Self::CollectSet => "collect_set",
        }
    }

    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|known| known.name() == name)
    }
}
