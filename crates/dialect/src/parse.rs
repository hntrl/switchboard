//! The grammar of our statements. [`Switchboard`] hands each one to [`Grammar`], and
//! `sqlparser` parses what's inside it: expressions, orderings, values, names and types.
//!
//! The clauses of SELECT and INSERT are put together here. Ours come between `sqlparser`'s,
//! where it has no hook: `a.b@1`, `a.*`, `AS OF POSITION`, `WITH (MIN_POSITION = …)`,
//! `WINDOW SESSION` and `IN RESPONSE TO`. Select items and aliases are read here too:
//! `sqlparser` takes `(*)` for `*`, and refuses a column named `from`.

use sqlparser::parser::{Parser, ParserError};
use sqlparser::tokenizer::{Token, TokenWithSpan, Word};

use crate::ast::*;
use crate::bound::View;
use crate::commas;
use crate::diagnostic::{Diagnostic, Location, Result};
use crate::dialect::Switchboard;
use crate::lower;
use crate::types::Type;

/// `sqlparser`'s own limit, and one more for the statement around the expressions.
const RECURSION_LIMIT: usize = 51;

/// Parses `sql`, statements separated by `;`, or returns the first diagnostic.
pub fn parse(sql: &str) -> Result<Vec<Statement>> {
    let dialect = Switchboard::default();
    let mut parser = Parser::new(&dialect)
        .with_recursion_limit(RECURSION_LIMIT)
        .try_with_sql(sql)
        .map_err(from_sqlparser)?;
    let mut statements = Vec::new();
    loop {
        while parser.consume_token(&Token::SemiColon) {}
        if parser.peek_token_ref().token == Token::EOF {
            return Ok(statements);
        }
        parser.parse_statement().map_err(from_sqlparser)?;
        statements.push(dialect.parsed()?);
        if parser.peek_token_ref().token != Token::EOF && !parser.consume_token(&Token::SemiColon) {
            let grammar = Grammar::new(&mut parser);
            return Err(grammar.unexpected("`;` or the end of the statement"));
        }
    }
}

/// Parses `text` as one expression.
pub fn expression(text: &str) -> Result<Expr> {
    let dialect = Switchboard::default();
    let mut parser = Parser::new(&dialect)
        .try_with_sql(text)
        .map_err(from_sqlparser)?;
    let mut grammar = Grammar::new(&mut parser);
    let expr = grammar.expr()?;
    if grammar.peek().token != Token::EOF {
        return Err(grammar.unexpected("the end of the expression"));
    }
    Ok(expr)
}

/// Parses a type, as [`Type`] prints it.
pub fn data_type(text: &str) -> Result<Type> {
    let dialect = Switchboard::default();
    let mut parser = Parser::new(&dialect)
        .try_with_sql(text)
        .map_err(from_sqlparser)?;
    Grammar::new(&mut parser).data_type()
}

/// What a query is for, which decides the clauses it can have.
#[derive(Clone, Copy, PartialEq)]
enum Reader {
    Select,
    Subscription,
    Projection,
}

/// The words that can follow a source, so none is an alias without `AS`.
const NOT_ALIASES: &[&str] = &[
    "AS",
    "COALESCE",
    "CROSS",
    "DELIVER",
    "EXCEPT",
    "FETCH",
    "FROM",
    "FULL",
    "GROUP",
    "HAVING",
    "INNER",
    "INTERSECT",
    "JOIN",
    "KEY",
    "LEFT",
    "LIMIT",
    "MAX",
    "NATURAL",
    "OFFSET",
    "ON",
    "ORDER",
    "PARTITION",
    "RETRY",
    "RIGHT",
    "UNION",
    "WHERE",
    "WINDOW",
    "WITH",
];

pub struct Grammar<'a, 'b> {
    parser: &'a mut Parser<'b>,
}

impl<'a, 'b> Grammar<'a, 'b> {
    pub fn new(parser: &'a mut Parser<'b>) -> Self {
        Self { parser }
    }

    /// Parses the next statement, up to its `;`.
    pub fn statement(&mut self) -> Result<Statement> {
        let first = self.parser.next_token();
        let at = Location::known(first.span.start);
        let word = unquoted(&first).unwrap_or_default();
        match word.as_str() {
            "CREATE" if self.eat_word("SUBSCRIPTION") => {
                self.subscription(true).map(Statement::CreateSubscription)
            }
            "CREATE" if self.eat_word("PROJECTION") => {
                let (projection, query) = self.projection()?;
                Ok(Statement::CreateProjection { projection, query })
            }
            "CREATE" if self.eat_word("AGGREGATE") => {
                self.aggregate().map(Statement::CreateAggregate)
            }
            "CREATE" if self.at_target_type() => self.create_target_type(),
            "CREATE" if self.eat_word("TARGET") => {
                let target = self.event_segment()?;
                self.expect_word("TYPE")?;
                let ty = self.event_segment()?;
                let options = if self.eat_word("OPTIONS") {
                    self.options()?
                } else {
                    Vec::new()
                };
                Ok(Statement::CreateTarget {
                    target,
                    ty,
                    options,
                })
            }
            "CREATE" => {
                self.event_ddl(&word, at)?;
                let event = self.event_name()?;
                let schema = self.schema()?;
                Ok(Statement::CreateEvent { event, schema })
            }
            "ALTER" if self.at_word("MCP") => {
                let server = self.mcp_server()?;
                if self.eat_word("TOKEN") {
                    let token = self.token()?;
                    return Ok(Statement::SetMcpToken { server, token });
                }
                if let Some(on) = self.auto_refresh()? {
                    return Ok(Statement::SetAutoRefresh { server, on });
                }
                if !self.eat_word("REFRESH") {
                    return Err(self.unexpected("REFRESH, AUTO REFRESH or TOKEN"));
                }
                Ok(Statement::RefreshMcpServer { server })
            }
            "ALTER" if self.eat_word("SUBSCRIPTION") => {
                self.subscription(false).map(Statement::AlterSubscription)
            }
            "ALTER" if self.eat_word("PROJECTION") => {
                let (projection, query) = self.projection()?;
                Ok(Statement::AlterProjection { projection, query })
            }
            "ALTER" if self.at_target_type() => {
                Err(Diagnostic::new("`ALTER TARGET TYPE` isn't supported", at)
                    .hint("create the type again with the next VERSION"))
            }
            "ALTER" if self.eat_word("TARGET") => {
                let target = self.event_segment()?;
                self.expect_word("OPTIONS")?;
                let options = self.options()?;
                Ok(Statement::AlterTarget { target, options })
            }
            "ALTER" => {
                self.event_ddl(&word, at)?;
                let event = self.event_name()?;
                self.expect_word("ADD")?;
                let schema = self.schema()?;
                let upcast = if self.eat_word("UPCAST") {
                    Some(self.upcast()?)
                } else {
                    None
                };
                Ok(Statement::AddVersion {
                    event,
                    schema,
                    upcast,
                })
            }
            "DROP" if self.eat_word("SUBSCRIPTION") => {
                let subscription = self.event_segment()?;
                Ok(Statement::DropSubscription { subscription })
            }
            "DROP" if self.eat_word("PROJECTION") => {
                let projection = self.event_segment()?;
                Ok(Statement::DropProjection { projection })
            }
            "DROP" if self.at_target_type() => {
                self.target_type()?;
                let target_type = self.event_segment()?;
                Ok(Statement::DropTargetType { target_type })
            }
            "DROP" if self.eat_word("TARGET") => {
                let target = self.event_segment()?;
                Ok(Statement::DropTarget { target })
            }
            "RESUME" => {
                self.expect_word("KEY")?;
                let subscription = self.event_segment()?;
                let key = self.string()?;
                Ok(Statement::ResumeKey { subscription, key })
            }
            "SKIP" => {
                self.expect_word("EVENT")?;
                let subscription = self.event_segment()?;
                let key = self.string()?;
                self.expect_word("AT")?;
                let position = self.position()?;
                Ok(Statement::SkipEvent {
                    subscription,
                    key,
                    position,
                })
            }
            "SHOW" => self.show().map(Statement::Select),
            "DROP" => {
                self.event_ddl(&word, at)?;
                let event = self.event_name()?;
                Ok(Statement::DropEvent { event })
            }
            "ATTACH" => {
                let server = self.mcp_server()?;
                self.expect_word("URL")?;
                let url = self.string()?;
                let listen = if self.eat_word("LISTEN") {
                    self.comma_separated(Self::listen)?
                } else {
                    Vec::new()
                };
                let token = if self.eat_word("TOKEN") {
                    Some(self.token()?)
                } else {
                    None
                };
                Ok(Statement::AttachMcpServer {
                    server,
                    url,
                    listen,
                    token,
                    auto_refresh: self.auto_refresh()?.unwrap_or_default(),
                })
            }
            "DETACH" => {
                let server = self.mcp_server()?;
                Ok(Statement::DetachMcpServer { server })
            }
            "INSERT" => self.insert().map(Statement::Insert),
            "SELECT" => self.select().map(Statement::Select),
            _ => {
                self.parser.prev_token();
                Err(self.unknown_statement(&word, at))
            }
        }
    }

    /// The `EVENT` after `CREATE`, `ALTER` or `DROP`.
    fn event_ddl(&mut self, verb: &str, at: Option<Location>) -> Result<()> {
        if self.eat_word("EVENT") {
            return Ok(());
        }
        let kind = unquoted(&self.peek()).unwrap_or_default();
        Err(match kind.as_str() {
            "AGGREGATE" => Diagnostic::new(format!("`{verb} AGGREGATE` isn't supported"), at)
                .hint("create another one under a new name"),
            "MCP" => Diagnostic::new(format!("`{verb} MCP` isn't supported"), at)
                .hint("use `ATTACH MCP SERVER` and `DETACH MCP SERVER`"),
            "TABLE" | "STREAM" | "TOPIC" | "VIEW" | "MATERIALIZED" | "TYPE" => {
                Diagnostic::new(format!("`{verb} {kind}` isn't supported"), at)
                    .hint(format!("the log holds events: use `{verb} EVENT`"))
            }
            _ => self.unexpected("EVENT"),
        })
    }

    fn unknown_statement(&self, word: &str, at: Option<Location>) -> Diagnostic {
        match word {
            "UPDATE" | "DELETE" | "TRUNCATE" | "MERGE" => Diagnostic::new(
                format!("`{word}` isn't supported: the log is append-only"),
                at,
            )
            .hint("insert an event that records the change"),
            "WITH" => Diagnostic::new("`WITH` queries aren't supported", at)
                .hint("run the inner query first, then use its values"),
            _ => self.unexpected(
                "CREATE, ALTER, DROP, ATTACH, DETACH, RESUME KEY, SKIP EVENT, SHOW, INSERT or \
                 SELECT",
            ),
        }
    }

    /// `MCP SERVER name`
    fn mcp_server(&mut self) -> Result<Name> {
        self.expect_word("MCP")?;
        self.expect_word("SERVER")?;
        self.event_segment()
    }

    /// `[AUTO REFRESH {ON | OFF}]`
    fn auto_refresh(&mut self) -> Result<Option<bool>> {
        if !self.eat_word("AUTO") {
            return Ok(None);
        }
        self.expect_word("REFRESH")?;
        if self.eat_word("ON") {
            return Ok(Some(true));
        }
        if self.eat_word("OFF") {
            return Ok(Some(false));
        }
        Err(self.unexpected("ON or OFF"))
    }

    /// A bearer token. The errors here don't quote what they found, which could be part of it.
    fn token(&mut self) -> Result<Secret> {
        let at = self.at();
        let Token::SingleQuotedString(token) = self.parser.next_token().token else {
            return Err(Diagnostic::new("expected the token, in single quotes", at));
        };
        if token.is_empty() || !token.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(Diagnostic::new(
                "a token is ASCII letters, digits and punctuation, without spaces",
                at,
            ));
        }
        let at = self.at();
        let ends = matches!(self.peek().token, Token::EOF | Token::SemiColon);
        if !ends && !self.at_word("AUTO") {
            return Err(Diagnostic::new(
                "expected AUTO REFRESH, `;` or the end of the statement after the token",
                at,
            ));
        }
        Ok(Secret::new(token))
    }

    /// `event [(argument = value, …)]`
    fn listen(&mut self) -> Result<Listen> {
        let event = self.event_name()?;
        let arguments = if self.peek().token == Token::LParen {
            self.options()?
        } else {
            Vec::new()
        };
        Ok(Listen { event, arguments })
    }

    /// `(name = value, …)`
    fn options(&mut self) -> Result<Vec<(Name, InsertValue)>> {
        self.settings(Self::insert_value)
    }

    /// A constant, or a column of the event.
    fn option_value(&mut self) -> Result<OptionValue> {
        let next = self.peek();
        let word = unquoted(&next);
        let is_constant = matches!(word.as_deref(), Some("TRUE" | "FALSE" | "NULL" | "ARRAY"));
        if matches!(next.token, Token::Word(_)) && !is_constant {
            return self.column_name().map(OptionValue::Column);
        }
        self.insert_value().map(OptionValue::Constant)
    }

    /// `(name = …, …)`, where `value` reads what follows each `=`.
    fn settings<T>(&mut self, value: impl Fn(&mut Self) -> Result<T>) -> Result<Vec<(Name, T)>> {
        self.expect(&Token::LParen, "`(`")?;
        let options = self.comma_separated(|grammar| {
            let at = grammar.at();
            let word = unquoted(&grammar.peek()).unwrap_or_default();
            let name = grammar.column_name()?;
            if matches!(word.as_str(), "COALESCE" | "MAX" | "PARTITION" | "RETRY")
                && grammar.peek().token != Token::Eq
            {
                return Err(Diagnostic::new(
                    format!("`{word}` is a clause of its own, not an option"),
                    at,
                )
                .hint("`WITH (…)` holds only the target type's SUBSCRIPTION OPTIONS"));
            }
            grammar.expect(&Token::Eq, "`=`")?;
            Ok((name, value(grammar)?))
        })?;
        self.expect(&Token::RParen, "`,` or `)`")?;
        Ok(options)
    }

    fn at_target_type(&self) -> bool {
        self.at_word("TARGET")
            && unquoted(&self.parser.peek_nth_token(1)).as_deref() == Some("TYPE")
    }

    /// `TARGET TYPE`
    fn target_type(&mut self) -> Result<()> {
        self.expect_word("TARGET")?;
        self.expect_word("TYPE")
    }

    /// `TARGET TYPE [IF NOT EXISTS] name VERSION n [TARGET OPTIONS (…)]
    /// [SUBSCRIPTION OPTIONS (…)]`
    fn create_target_type(&mut self) -> Result<Statement> {
        self.target_type()?;
        let if_not_exists = self.eat_word("IF");
        if if_not_exists {
            self.expect_word("NOT")?;
            self.expect_word("EXISTS")?;
        }
        let name = self.event_segment()?;
        self.expect_word("VERSION")?;
        let version = self.version()?;
        let mut declared = |of| {
            if !self.eat_word(of) {
                return Ok(Vec::new());
            }
            self.expect_word("OPTIONS")?;
            self.option_defs()
        };
        let target_type = TargetType {
            name,
            version,
            target_options: declared("TARGET")?,
            subscription_options: declared("SUBSCRIPTION")?,
        };
        Ok(Statement::CreateTargetType {
            if_not_exists,
            target_type,
        })
    }

    /// `(name type [NOT NULL] [DEFAULT value], …)`
    fn option_defs(&mut self) -> Result<Vec<OptionDef>> {
        self.expect(&Token::LParen, "`(`")?;
        let options = self.comma_separated(|grammar| {
            let name = grammar.column_name()?;
            let ty = grammar.data_type()?;
            let not_null = grammar.eat_word("NOT");
            if not_null {
                grammar.expect_word("NULL")?;
            }
            let default = if grammar.eat_word("DEFAULT") {
                Some(grammar.insert_value()?)
            } else {
                None
            };
            Ok(OptionDef {
                name,
                ty,
                not_null,
                default,
            })
        })?;
        self.expect(&Token::RParen, "`,` or `)`")?;
        Ok(options)
    }

    /// `name AS SELECT …`, then its clauses in any order.
    fn subscription(&mut self, is_new: bool) -> Result<Subscription> {
        let name = self.event_segment()?;
        self.expect_word("AS")?;
        self.expect_word("SELECT")?;
        let (query, aliases) = self.query(Reader::Subscription)?;
        commas::refuse_join(&query, &aliases, false)?;
        let mut partition_by = None;
        let mut coalesce_after = None;
        let mut max_attempts = None;
        let mut retry = None;
        let mut deliver_to = None;
        let mut options = None;
        let mut from_position = None;
        loop {
            let at = self.at();
            let word = unquoted(&self.peek()).unwrap_or_default();
            let repeated = match word.as_str() {
                "PARTITION" => partition_by.is_some(),
                "COALESCE" => coalesce_after.is_some(),
                "MAX" => max_attempts.is_some(),
                "RETRY" => retry.is_some(),
                "DELIVER" => deliver_to.is_some(),
                "WITH" => options.is_some(),
                "FROM" => from_position.is_some(),
                "KEY" | "GROUP" => {
                    return Err(Diagnostic::new(
                        format!("`{word} BY` isn't a clause of a subscription"),
                        at,
                    )
                    .hint("the key is `PARTITION BY column, …`"));
                }
                "JOIN" | "INNER" | "LEFT" | "WINDOW" | "HAVING" => {
                    return Err(Diagnostic::new(
                        format!("a subscription's query has no `{word}`"),
                        at,
                    )
                    .hint("it delivers events as they are; a projection can join or group them"));
                }
                "ORDER" | "LIMIT" | "OFFSET" => {
                    return Err(Diagnostic::new(
                        format!("a subscription's query has no `{word}`"),
                        at,
                    )
                    .hint("each key gets its events in `_position` order"));
                }
                _ => break,
            };
            if repeated {
                return Err(Diagnostic::new(format!("`{word}` is written twice"), at));
            }
            self.parser.next_token();
            match word.as_str() {
                "PARTITION" => {
                    self.expect_word("BY")?;
                    partition_by = Some(self.comma_separated(Self::column_name)?);
                }
                "COALESCE" => {
                    self.expect_word("AFTER")?;
                    coalesce_after = Some(self.duration()?);
                }
                "MAX" => {
                    self.expect_word("ATTEMPTS")?;
                    let at = self.at();
                    let count = self.count()?;
                    let count = i32::try_from(count).ok().filter(|count| *count > 0);
                    let count =
                        count.ok_or_else(|| Diagnostic::new("`MAX ATTEMPTS` counts from 1", at))?;
                    max_attempts = Some(count.unsigned_abs());
                }
                "RETRY" => {
                    self.expect_word("AFTER")?;
                    retry = Some(self.retry()?);
                }
                "DELIVER" => {
                    self.expect_word("TO")?;
                    deliver_to = Some(if self.eat_word("CURRENT") {
                        DeliverTo::Current(None)
                    } else {
                        DeliverTo::Target(self.event_segment()?)
                    });
                }
                "WITH" => {
                    options = Some(self.settings(Self::option_value)?);
                }
                _ if is_new => {
                    self.expect_word("POSITION")?;
                    from_position = Some(self.position()?);
                }
                _ => {
                    return Err(Diagnostic::new(
                        "`ALTER SUBSCRIPTION` can't move it: each key keeps its position",
                        at,
                    )
                    .hint("to read again from a position, create another subscription"));
                }
            }
        }
        let deliver_to = deliver_to.ok_or_else(|| self.unexpected("DELIVER TO and a target"))?;
        if matches!(deliver_to, DeliverTo::Current(_))
            && let Some([first, ..]) = partition_by.as_deref()
        {
            return Err(Diagnostic::new(
                "`DELIVER TO CURRENT` takes no `PARTITION BY`: every event goes to the run's own key",
                first.at,
            )
            .hint("name a target to give the events keys of their own"));
        }
        Ok(Subscription {
            name,
            query,
            partition_by: partition_by.unwrap_or_default(),
            coalesce_after,
            max_attempts: max_attempts.unwrap_or(MAX_ATTEMPTS),
            retry: retry.unwrap_or(RETRY),
            deliver_to,
            options: options.unwrap_or_default(),
            from_position,
        })
    }

    /// `1 SECOND [UP TO 1 MINUTE]`
    fn retry(&mut self) -> Result<Retry> {
        let after = self.duration()?;
        if !self.eat_word("UP") {
            let up_to = RETRY.up_to.max(after);
            return Ok(Retry { after, up_to });
        }
        self.expect_word("TO")?;
        let at = self.at();
        let up_to = self.duration()?;
        if up_to < after {
            return Err(
                Diagnostic::new("`UP TO` is shorter than the first wait", at).hint(
                    "the wait starts at `RETRY AFTER`, and doubles after each failure up to `UP TO`",
                ),
            );
        }
        Ok(Retry { after, up_to })
    }

    /// `5 SECONDS`, in seconds.
    fn duration(&mut self) -> Result<u32> {
        let at = self.at();
        let count = self.count()?;
        let unit = match unquoted(&self.peek()).unwrap_or_default().as_str() {
            "SECOND" | "SECONDS" => 1,
            "MINUTE" | "MINUTES" => 60,
            "HOUR" | "HOURS" => 60 * 60,
            "DAY" | "DAYS" => 24 * 60 * 60,
            _ => return Err(self.unexpected("SECONDS, MINUTES, HOURS or DAYS")),
        };
        self.parser.next_token();
        let seconds = count.checked_mul(unit).and_then(|n| i32::try_from(n).ok());
        let seconds = seconds.ok_or_else(|| Diagnostic::new("that's too long to wait", at))?;
        Ok(seconds.unsigned_abs())
    }

    /// `SHOW TARGETS` is `SELECT * FROM system.targets`.
    fn show(&mut self) -> Result<Select> {
        let mut words = vec![unquoted(&self.peek()).unwrap_or_default()];
        if matches!(words[0].as_str(), "MCP" | "TARGET") {
            words.push(unquoted(&self.parser.peek_nth_token(1)).unwrap_or_default());
        }
        let name = format!("system.{}", words.join("_").to_lowercase());
        if !View::ALL.iter().any(|view| view.name() == name) {
            return Err(self.unexpected(
                "EVENTS, TARGETS, TARGET TYPES, SUBSCRIPTIONS, KEYS, PROJECTIONS or \
                     MCP SERVERS",
            ));
        }
        for _ in words {
            self.parser.next_token();
        }
        Ok(Select {
            items: vec![SelectItem::Wildcard],
            from: vec![Source::Event {
                name: Name::from(name.as_str()),
                version: None,
            }],
            ..Select::default()
        })
    }

    /// `VERSION n (columns) [DESCRIPTION '…']`
    fn schema(&mut self) -> Result<Schema> {
        self.expect_word("VERSION")?;
        let version = self.version()?;
        self.expect(&Token::LParen, "`(`")?;
        let mut columns = Vec::new();
        let mut unique = Vec::new();
        while !self.eat(&Token::RParen) {
            if self.eat_word("UNIQUE") {
                self.expect(&Token::LParen, "`(`")?;
                unique.push(self.comma_separated(Self::column_name)?);
                self.expect(&Token::RParen, "`,` or `)`")?;
            } else {
                columns.push(self.column_def()?);
            }
            if !self.eat(&Token::Comma) && self.peek().token != Token::RParen {
                return Err(self.unexpected("`,` or `)`"));
            }
        }
        let description = if self.eat_word("DESCRIPTION") {
            Some(self.string()?)
        } else {
            None
        };
        Ok(Schema {
            version,
            columns,
            unique,
            description,
        })
    }

    fn column_def(&mut self) -> Result<ColumnDef> {
        let name = self.column_name()?;
        let mut column = ColumnDef {
            name,
            ty: self.data_type()?,
            not_null: false,
            check: None,
        };
        loop {
            let at = self.at();
            if self.eat_word("NOT") {
                self.expect_word("NULL")?;
                column.not_null = true;
            } else if column.check.is_none() && self.eat_word("CHECK") {
                self.expect(&Token::LParen, "`(`")?;
                column.check = Some(self.expr()?);
                self.expect(&Token::RParen, "`)`")?;
            } else {
                return match unquoted(&self.peek()).as_deref() {
                    Some("UNIQUE" | "PRIMARY") => {
                        Err(Diagnostic::new("keys go after the columns", at)
                            .hint(format!("write `UNIQUE ({})` on its own", column.name)))
                    }
                    Some("DEFAULT") => Err(Diagnostic::new(
                        "event columns have no `DEFAULT`: a column left out is NULL",
                        at,
                    )),
                    _ => Ok(column),
                };
            }
        }
    }

    fn data_type(&mut self) -> Result<Type> {
        let at = self.at();
        let parsed = self.parser.parse_data_type().map_err(from_sqlparser)?;
        lower::data_type_at(&parsed, at)
    }

    /// `FROM n AS SELECT items`
    fn upcast(&mut self) -> Result<Upcast> {
        self.expect_word("FROM")?;
        let from = self.version()?;
        self.expect_word("AS")?;
        self.expect_word("SELECT")?;
        let items = self.comma_separated(Self::select_item)?;
        if self.eat_word("FROM") {
            self.parser.prev_token();
            return Err(Diagnostic::new(
                format!("an UPCAST's SELECT has no FROM: it reads the version {from} event"),
                self.at(),
            ));
        }
        Ok(Upcast { from, items })
    }

    fn insert(&mut self) -> Result<Insert> {
        self.expect_word("INTO")?;
        let event = self.event_name()?;
        let in_response_to = if self.eat_word("IN") {
            self.expect_word("RESPONSE")?;
            self.expect_word("TO")?;
            self.expect(&Token::LParen, "`(`")?;
            let ids = self.comma_separated(Self::string)?;
            self.expect(&Token::RParen, "`,` or `)`")?;
            ids
        } else {
            Vec::new()
        };
        if self.at_word("VALUES") {
            return Err(
                Diagnostic::new("INSERT needs its columns listed", self.at()).hint(format!(
                    "INSERT INTO {} (column, …) VALUES (…)",
                    crate::print::event_name(&event.value)
                )),
            );
        }
        self.expect(&Token::LParen, "`(` and the columns")?;
        let columns = self.comma_separated(Self::column_name)?;
        self.expect(&Token::RParen, "`,` or `)`")?;
        if self.at_word("SELECT") {
            return Err(
                Diagnostic::new("`INSERT … SELECT` isn't supported", self.at())
                    .hint("run the SELECT first, then insert its values"),
            );
        }
        self.expect_word("VALUES")?;
        let rows = self.comma_separated(|grammar| {
            let at = grammar.at();
            grammar.expect(&Token::LParen, "`(`")?;
            let row = grammar.comma_separated(Self::insert_value)?;
            grammar.expect(&Token::RParen, "`,` or `)`")?;
            if row.len() != columns.len() {
                return Err(Diagnostic::new(
                    format!("{} columns but {} values", columns.len(), row.len()),
                    at,
                ));
            }
            Ok(row)
        })?;
        if self.at_word("IN") {
            return Err(
                Diagnostic::new("`IN RESPONSE TO` goes before the columns", self.at()).hint(
                    format!(
                        "INSERT INTO {} IN RESPONSE TO (…) (column, …) VALUES (…)",
                        crate::print::event_name(&event.value)
                    ),
                ),
            );
        }
        Ok(Insert {
            event,
            in_response_to,
            columns,
            rows,
        })
    }

    fn insert_value(&mut self) -> Result<InsertValue> {
        if !self.eat_word("ARRAY") {
            return self.literal().map(InsertValue::Literal);
        }
        self.expect(&Token::LBracket, "`[`")?;
        if self.eat(&Token::RBracket) {
            return Ok(InsertValue::Array(Vec::new()));
        }
        let items = self.comma_separated(Self::literal)?;
        self.expect(&Token::RBracket, "`,` or `]`")?;
        Ok(InsertValue::Array(items))
    }

    /// `VALUES` is read here, not as an expression, so a long list of rows never meets the
    /// expression limits.
    fn literal(&mut self) -> Result<Literal> {
        let negative = self.eat(&Token::Minus);
        let next = self.peek();
        let at = Location::known(next.span.start);
        let is_literal = match &next.token {
            Token::Word(_) => matches!(unquoted(&next).as_deref(), Some("TRUE" | "FALSE" | "NULL")),
            Token::Number(..)
            | Token::SingleQuotedString(_)
            | Token::EscapedStringLiteral(_)
            | Token::DollarQuotedString(_) => true,
            _ => false,
        };
        if !is_literal {
            return Err(self
                .unexpected("a literal")
                .hint("a value is a string, a number, TRUE, FALSE, NULL or ARRAY[…]"));
        }
        let value = self.parser.parse_value().map_err(from_sqlparser)?;
        if negative {
            lower::negative(&value).ok_or_else(|| Diagnostic::new("expected a number", at))
        } else {
            lower::literal(&value)
        }
    }

    fn select(&mut self) -> Result<Select> {
        let (mut select, aliases) = self.query(Reader::Select)?;
        if self.eat_word("ORDER") {
            self.expect_word("BY")?;
            select.order_by = self.comma_separated(Self::order_by)?;
        }
        if self.eat_word("LIMIT") {
            select.limit = Some(self.count()?);
        }
        if self.eat_word("OFFSET") {
            select.offset = Some(self.count()?);
        }
        self.no_other_clause()?;
        commas::refuse_join(&select, &aliases, true)?;
        Ok(select)
    }

    /// `name AS SELECT …`
    fn projection(&mut self) -> Result<(Name, Select)> {
        let name = self.event_segment()?;
        self.expect_word("AS")?;
        self.expect_word("SELECT")?;
        let (query, aliases) = self.query(Reader::Projection)?;
        commas::refuse_join(&query, &aliases, true)?;
        let at = self.at();
        let word = unquoted(&self.peek()).unwrap_or_default();
        let (what, hint) = match word.as_str() {
            "PARTITION" => (
                "a projection has no `PARTITION BY`: only subscriptions have keys",
                "`GROUP BY` names its rows",
            ),
            "ORDER" | "LIMIT" | "OFFSET" => (
                "a projection's rows have no order, and it keeps them all",
                "write `ORDER BY`, `LIMIT` and `OFFSET` where you read it",
            ),
            "HAVING" => (
                "a projection has no `HAVING`: it keeps every group",
                "filter with WHERE where you read it, or in a projection that reads it",
            ),
            "AS" | "WITH" => (
                "a projection reads the whole log as it grows",
                "write `AS OF POSITION` and `MIN_POSITION` where you read it",
            ),
            _ => {
                self.no_other_clause()?;
                return Ok((name, query));
            }
        };
        Err(Diagnostic::new(what, at).hint(hint))
    }

    /// `name(row source, …) (STATE = type, INIT = value, STEP = 'expr')`
    fn aggregate(&mut self) -> Result<Aggregate> {
        let name = self.event_segment()?;
        self.expect(&Token::LParen, "`(`")?;
        let row = self.column_name()?;
        let from = self.comma_separated(Self::source)?;
        self.expect(&Token::RParen, "`,` or `)`")?;
        self.expect(&Token::LParen, "`(`")?;
        self.setting("STATE")?;
        let state = self.data_type()?;
        self.expect(&Token::Comma, "`,`")?;
        self.setting("INIT")?;
        let init = self.insert_value()?;
        self.expect(&Token::Comma, "`,`")?;
        self.setting("STEP")?;
        let at = self.at();
        let text = self.string()?;
        let step = expression(&text).map_err(|problem| Diagnostic {
            message: format!("in STEP, {}", problem.message),
            at,
            hint: problem.hint,
        })?;
        self.expect(&Token::RParen, "`)`")?;
        Ok(Aggregate {
            name,
            row,
            from,
            state,
            init,
            step,
        })
    }

    /// `name =`
    fn setting(&mut self, name: &str) -> Result<()> {
        self.expect_word(name)?;
        self.expect(&Token::Eq, "`=`")
    }

    /// A SELECT up to its HAVING, and the alias written after each source of its FROM.
    fn query(&mut self, reader: Reader) -> Result<(Select, Vec<Option<Name>>)> {
        let at = self.at();
        let distinct = self.eat_word("DISTINCT");
        if distinct && self.at_word("ON") {
            return Err(Diagnostic::new("`DISTINCT ON` isn't supported", at)
                .hint("use `GROUP BY`, and `latest_by_position(x)` for the other columns"));
        }
        match reader {
            Reader::Projection if distinct => {
                return Err(Diagnostic::new("a projection has no `DISTINCT`", at)
                    .hint("`GROUP BY` the columns: it keeps one row for each group"));
            }
            Reader::Subscription if distinct => {
                return Err(Diagnostic::new("a subscription has no `DISTINCT`", at)
                    .hint("it delivers every event that matches"));
            }
            _ => {}
        }
        let items = self.comma_separated(Self::select_item)?;
        if !self.eat_word("FROM") {
            return Err(self.unexpected("`,`, AS or FROM"));
        }
        let sources = self.comma_separated(|grammar| Ok((grammar.source()?, grammar.alias()?)))?;
        let (from, aliases): (Vec<Source>, Vec<Option<Name>>) = sources.into_iter().unzip();
        let mut select = Select {
            distinct,
            items,
            from,
            alias: aliases.last().cloned().flatten(),
            ..Select::default()
        };
        if reader != Reader::Subscription {
            select.join = self.join()?;
        }
        if reader == Reader::Select {
            if self.at_as_of() {
                self.parser.next_token();
                self.parser.next_token();
                self.parser.next_token();
                select.as_of = Some(self.position()?);
            }
            if self.eat_word("WITH") {
                self.expect(&Token::LParen, "`(`")?;
                self.setting("MIN_POSITION")?;
                select.min_position = Some(self.position()?);
                self.expect(&Token::RParen, "`)`")?;
            }
        }
        if reader != Reader::Subscription && self.eat_word("WINDOW") {
            if !self.eat_word("SESSION") {
                return Err(self
                    .unexpected("SESSION")
                    .hint("session windows are the only kind: `WINDOW SESSION (30 MINUTES)`"));
            }
            self.expect(&Token::LParen, "`(`")?;
            select.session = Some(self.duration()?);
            self.expect(&Token::RParen, "`)`")?;
        }
        if self.eat_word("WHERE") {
            select.filter = Some(self.expr()?);
        }
        if reader != Reader::Subscription && self.eat_word("GROUP") {
            self.expect_word("BY")?;
            select.group_by = self.comma_separated(Self::expr)?;
        }
        if reader == Reader::Select && self.eat_word("HAVING") {
            select.having = Some(self.expr()?);
        }
        Ok((select, aliases))
    }

    /// `[INNER | LEFT [OUTER]] JOIN source [alias] ON expr`
    fn join(&mut self) -> Result<Option<Join>> {
        let is_left = self.eat_word("LEFT");
        if is_left {
            self.eat_word("OUTER");
        }
        if is_left || self.eat_word("INNER") {
            self.expect_word("JOIN")?;
        } else if !self.eat_word("JOIN") {
            return Ok(None);
        }
        let source = self.source()?;
        let alias = self.alias()?;
        self.expect_word("ON")?;
        let on = self.expr()?;
        if matches!(
            unquoted(&self.peek()).as_deref(),
            Some("JOIN" | "INNER" | "LEFT")
        ) {
            return Err(Diagnostic::new("a query has one JOIN", self.at())
                .hint("make the first one a projection, and join that"));
        }
        Ok(Some(Join {
            is_left,
            source,
            alias,
            on,
        }))
    }

    fn at_as_of(&self) -> bool {
        self.at_word("AS")
            && unquoted(&self.parser.peek_nth_token(1)).as_deref() == Some("OF")
            && unquoted(&self.parser.peek_nth_token(2)).as_deref() == Some("POSITION")
    }

    /// `AS name`, or just the name if no clause starts with it.
    fn alias(&mut self) -> Result<Option<Name>> {
        let is_name = match &self.peek().token {
            Token::Word(word) => {
                word.quote_style.is_some()
                    || !NOT_ALIASES.contains(&word.value.to_uppercase().as_str())
            }
            _ => false,
        };
        if is_name || !self.at_as_of() && self.eat_word("AS") {
            return self.column_name().map(Some);
        }
        Ok(None)
    }

    /// Names the SELECT clauses we don't have. Anything else falls through to the
    /// end-of-statement check.
    fn no_other_clause(&mut self) -> Result<()> {
        let word = unquoted(&self.peek()).unwrap_or_default();
        let (what, hint) = match word.as_str() {
            "RIGHT" | "FULL" | "CROSS" | "NATURAL" => (
                "this kind of join isn't supported",
                Some("use `JOIN … ON` or `LEFT JOIN … ON`"),
            ),
            "UNION" | "INTERSECT" | "EXCEPT" => (
                "set operations aren't supported",
                Some("list the events: `FROM a.b, c.d` reads both"),
            ),
            "FETCH" => ("`FETCH` isn't supported", Some("use `LIMIT n`")),
            "JOIN" | "INNER" | "LEFT" | "AS" | "WITH" | "WINDOW" | "WHERE" | "GROUP" | "HAVING"
            | "ORDER" | "LIMIT" | "OFFSET" => (
                "clauses are out of order",
                Some(
                    "the order is FROM, JOIN, AS OF POSITION, WITH, WINDOW, WHERE, GROUP BY, \
                     HAVING, ORDER BY, LIMIT, OFFSET",
                ),
            ),
            _ => return Ok(()),
        };
        let diagnostic = Diagnostic::new(what, self.at());
        Err(match hint {
            Some(hint) => diagnostic.hint(hint),
            None => diagnostic,
        })
    }

    fn select_item(&mut self) -> Result<SelectItem> {
        if self.eat(&Token::Mul) {
            return Ok(SelectItem::Wildcard);
        }
        let expr = self.expr()?;
        let alias = if self.eat_word("AS") {
            Some(self.column_name()?)
        } else {
            None
        };
        Ok(SelectItem::Expr { expr, alias })
    }

    /// `log`, `a.b`, `a.b@1`, `a.*` or `CRON('…')`
    fn source(&mut self) -> Result<Source> {
        if self.peek().token == Token::LParen {
            return Err(Diagnostic::new("a subquery isn't supported", self.at())
                .hint("FROM takes `log`, events and prefixes such as `github.*`"));
        }
        if self.at_word("CRON") && self.parser.peek_nth_token(1).token == Token::LParen {
            return self.cron().map(Source::Cron);
        }
        let mut name = self.event_segment()?;
        while self.eat(&Token::Period) {
            if self.eat(&Token::Mul) {
                return Ok(Source::Prefix(name));
            }
            name.value.push('.');
            name.value.push_str(&self.event_segment()?.value);
        }
        if self.eat(&Token::AtSign) {
            let version = Some(self.version()?);
            return Ok(Source::Event { name, version });
        }
        if name.value == "log" {
            return Ok(Source::Log);
        }
        Ok(Source::Event {
            name,
            version: None,
        })
    }

    /// `CRON('schedule' [, 'time zone'])`
    fn cron(&mut self) -> Result<Cron> {
        self.expect_word("CRON")?;
        self.expect(&Token::LParen, "`(`")?;
        let schedule = self.text()?;
        let time_zone = match self.eat(&Token::Comma) {
            true => Some(self.text()?),
            false => None,
        };
        self.expect(&Token::RParen, "`)`")?;
        Cron::new(schedule, time_zone)
    }

    /// A string and where it starts.
    fn text(&mut self) -> Result<Name> {
        let at = self.at();
        let value = self.string()?;
        Ok(Name { value, at })
    }

    fn order_by(&mut self) -> Result<OrderBy> {
        let order_by = self.parser.parse_order_by_expr().map_err(from_sqlparser)?;
        if order_by.options.nulls_first.is_none() && self.eat_word("NULLS") {
            return Err(self.unexpected("FIRST or LAST"));
        }
        lower::order_by(&order_by)
    }

    fn expr(&mut self) -> Result<Expr> {
        lower::expr(&self.parser.parse_expr().map_err(from_sqlparser)?)
    }

    fn event_name(&mut self) -> Result<Name> {
        let mut name = self.event_segment()?;
        while self.eat(&Token::Period) {
            name.value.push('.');
            name.value.push_str(&self.event_segment()?.value);
        }
        Ok(name)
    }

    fn event_segment(&mut self) -> Result<Name> {
        let name = self.column_name()?;
        if name.value.contains('.') {
            return Err(Diagnostic::new(
                "a quoted part of an event name can't hold a dot",
                name.at,
            )
            .hint("quote each part on its own: `\"a\".\"b\"`"));
        }
        Ok(name)
    }

    fn column_name(&mut self) -> Result<Name> {
        match self.peek().token {
            Token::Word(_) => {
                let ident = self.parser.parse_identifier().map_err(from_sqlparser)?;
                lower::column_name(&ident)
            }
            _ => Err(self.unexpected("a name")),
        }
    }

    /// A version number, from 1.
    fn version(&mut self) -> Result<u32> {
        let at = self.at();
        let number = self.count()?;
        match i32::try_from(number) {
            Ok(version) if version > 0 => Ok(version.unsigned_abs()),
            _ => Err(Diagnostic::new("versions count up from 1", at)),
        }
    }

    fn count(&mut self) -> Result<u64> {
        self.parser.parse_literal_uint().map_err(from_sqlparser)
    }

    fn position(&mut self) -> Result<u64> {
        let at = self.at();
        let position = self.count()?;
        if i64::try_from(position).is_err() {
            return Err(Diagnostic::new("a position is a BIGINT", at));
        }
        Ok(position)
    }

    fn string(&mut self) -> Result<String> {
        let at = self.at();
        match self.literal()? {
            Literal::String(text) => Ok(text),
            _ => Err(Diagnostic::new("expected a string", at)),
        }
    }

    fn comma_separated<T>(&mut self, item: impl Fn(&mut Self) -> Result<T>) -> Result<Vec<T>> {
        let mut items = vec![item(self)?];
        while self.eat(&Token::Comma) {
            items.push(item(self)?);
        }
        Ok(items)
    }

    fn peek(&self) -> TokenWithSpan {
        self.parser.peek_token()
    }

    /// Where the next token is.
    fn at(&self) -> Option<Location> {
        Location::known(self.peek().span.start)
    }

    fn eat(&mut self, token: &Token) -> bool {
        self.parser.consume_token(token)
    }

    fn expect(&mut self, token: &Token, expected: &str) -> Result<()> {
        if self.eat(token) {
            Ok(())
        } else {
            Err(self.unexpected(expected))
        }
    }

    fn at_word(&self, word: &str) -> bool {
        unquoted(&self.peek()).as_deref() == Some(word)
    }

    fn eat_word(&mut self, word: &str) -> bool {
        let at = self.at_word(word);
        if at {
            self.parser.next_token();
        }
        at
    }

    fn expect_word(&mut self, word: &str) -> Result<()> {
        if self.eat_word(word) {
            Ok(())
        } else {
            Err(self.unexpected(word))
        }
    }

    fn unexpected(&self, expected: &str) -> Diagnostic {
        let found = match self.peek().token {
            Token::EOF => "the end".to_owned(),
            token => format!("`{token}`"),
        };
        Diagnostic::new(format!("expected {expected}, found {found}"), self.at())
    }
}

/// The token as an upper-case word, if it's an unquoted one.
fn unquoted(token: &TokenWithSpan) -> Option<String> {
    match &token.token {
        Token::Word(Word {
            value,
            quote_style: None,
            ..
        }) => Some(value.to_uppercase()),
        _ => None,
    }
}

/// `sqlparser` puts the location at the end of its message.
fn from_sqlparser(error: ParserError) -> Diagnostic {
    let text = match error {
        ParserError::ParserError(text) | ParserError::TokenizerError(text) => text,
        ParserError::RecursionLimitExceeded => {
            return Diagnostic::new("this statement is nested too deeply", None);
        }
    };
    let (message, at) = match text.rsplit_once(" at Line: ") {
        Some((message, place)) => (message, location(place)),
        None => (text.as_str(), None),
    };
    let message = message
        .replacen("Expected: ", "expected ", 1)
        .replacen(", found: EOF", ", found: the end", 1)
        .replacen(", found: ", ", found ", 1);
    Diagnostic::new(message, at)
}

/// `<line>, Column: <column>`
fn location(place: &str) -> Option<Location> {
    let (line, column) = place.split_once(", Column: ")?;
    Some(Location {
        line: line.parse().ok()?,
        column: column.parse().ok()?,
    })
}
