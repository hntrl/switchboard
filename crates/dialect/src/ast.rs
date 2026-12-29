//! Our AST: the whole language. Nothing outside it can be expressed, stored or compiled.

use std::fmt;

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
    },
    /// `ALTER MCP SERVER … REFRESH`.
    RefreshMcpServer {
        server: Name,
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
    Insert(Insert),
    Select(Select),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Subscription {
    pub name: Name,
    /// Without an `ORDER BY` or a `LIMIT`.
    pub query: Select,
    pub partition_by: Vec<Name>,
    /// In seconds.
    pub coalesce_after: Option<u32>,
    pub max_attempts: u32,
    pub deliver_to: DeliverTo,
    pub options: Vec<(Name, InsertValue)>,
    pub from_position: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DeliverTo {
    Target(Name),
    /// `CURRENT`: back to the run that issues the statement. The text can't say which that is,
    /// so whoever runs the statement fills it in.
    Current(Option<Run>),
}

/// A delivery that's in progress, by the subscription and the key it's for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub subscription: String,
    pub key: String,
}

/// How many times a key is delivered before it parks, unless `MAX ATTEMPTS` says.
pub const MAX_ATTEMPTS: u32 = 5;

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

#[derive(Debug, Clone, PartialEq)]
pub struct Select {
    pub items: Vec<SelectItem>,
    /// More than one source is their union, not a join.
    pub from: Vec<Source>,
    pub alias: Option<Name>,
    pub filter: Option<Expr>,
    pub order_by: Vec<OrderBy>,
    pub limit: Option<u64>,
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
    /// `x`, or `x@1`.
    Event { name: Name, version: Option<u32> },
    /// `github.*`; the name leaves out the `.*`.
    Prefix(Name),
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
        }
    }
}

/// The function allowlist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Function {
    Coalesce,
}

impl Function {
    pub const ALL: &[Self] = &[Self::Coalesce];

    pub fn name(self) -> &'static str {
        match self {
            Self::Coalesce => "coalesce",
        }
    }
}
