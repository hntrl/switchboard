//! The grammar of our statements, on top of `sqlparser`'s tokens and expressions.

use sqlparser::dialect::PostgreSqlDialect;
use sqlparser::parser::{Parser, ParserError};
use sqlparser::tokenizer::{Token, TokenWithSpan, Word};

use crate::ast::*;
use crate::bound::View;
use crate::diagnostic::{Diagnostic, Location, Result};
use crate::lower;
use crate::types::Type;

/// Parses `sql`, statements separated by `;`, or returns the first diagnostic.
pub fn parse(sql: &str) -> Result<Vec<Statement>> {
    let parser = Parser::new(&PostgreSqlDialect {})
        .try_with_sql(sql)
        .map_err(from_sqlparser)?;
    let mut grammar = Grammar { parser };
    let mut statements = Vec::new();
    loop {
        while grammar.eat(&Token::SemiColon) {}
        if grammar.peek().token == Token::EOF {
            return Ok(statements);
        }
        statements.push(grammar.statement()?);
        if grammar.peek().token != Token::EOF && !grammar.eat(&Token::SemiColon) {
            return Err(grammar.unexpected("`;` or the end of the statement"));
        }
    }
}

struct Grammar<'a> {
    parser: Parser<'a>,
}

impl Grammar<'_> {
    fn statement(&mut self) -> Result<Statement> {
        let first = self.parser.next_token();
        let at = Location::known(first.span.start);
        let word = unquoted(&first).unwrap_or_default();
        match word.as_str() {
            "CREATE" if self.eat_word("SUBSCRIPTION") => {
                self.subscription(true).map(Statement::CreateSubscription)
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
                self.expect_word("REFRESH")?;
                Ok(Statement::RefreshMcpServer { server })
            }
            "ALTER" if self.eat_word("SUBSCRIPTION") => {
                self.subscription(false).map(Statement::AlterSubscription)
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
                Ok(Statement::AttachMcpServer {
                    server,
                    url,
                    listen,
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
            "PROJECTION" | "AGGREGATE" => {
                Diagnostic::new(format!("`{verb} {kind}` isn't supported yet"), at)
            }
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
        self.expect(&Token::LParen, "`(`")?;
        let options = self.comma_separated(|grammar| {
            let at = grammar.at();
            let word = unquoted(&grammar.peek()).unwrap_or_default();
            let name = grammar.column_name()?;
            if matches!(word.as_str(), "COALESCE" | "MAX" | "PARTITION")
                && grammar.peek().token != Token::Eq
            {
                return Err(Diagnostic::new(
                    format!("`{word}` is a clause of its own, not an option"),
                    at,
                )
                .hint("`WITH (…)` holds only the target type's SUBSCRIPTION OPTIONS"));
            }
            grammar.expect(&Token::Eq, "`=`")?;
            Ok((name, grammar.insert_value()?))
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
        let query = self.query()?;
        let mut partition_by = None;
        let mut coalesce_after = None;
        let mut max_attempts = None;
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
                "ORDER" | "LIMIT" => {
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
                "DELIVER" => {
                    self.expect_word("TO")?;
                    deliver_to = Some(if self.eat_word("CURRENT") {
                        DeliverTo::Current(None)
                    } else {
                        DeliverTo::Target(self.event_segment()?)
                    });
                }
                "WITH" => {
                    options = Some(self.options()?);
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
            deliver_to,
            options: options.unwrap_or_default(),
            from_position,
        })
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
            return Err(self
                .unexpected("TARGETS, TARGET TYPES, SUBSCRIPTIONS, KEYS or MCP SERVERS")
                .hint("the event types are in `system.event.created`"));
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
            alias: None,
            filter: None,
            order_by: Vec::new(),
            limit: None,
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
        let mut select = self.query()?;
        if self.eat_word("ORDER") {
            self.expect_word("BY")?;
            select.order_by = self.comma_separated(Self::order_by)?;
        }
        if self.eat_word("LIMIT") {
            select.limit = Some(self.count()?);
        }
        self.no_other_clause()?;
        Ok(select)
    }

    /// A SELECT up to its WHERE.
    fn query(&mut self) -> Result<Select> {
        if self.at_word("DISTINCT") {
            return Err(Diagnostic::new("`DISTINCT` isn't supported", self.at()));
        }
        let items = self.comma_separated(Self::select_item)?;
        if !self.eat_word("FROM") {
            return Err(self.unexpected("`,`, AS or FROM"));
        }
        let from = self.comma_separated(Self::source)?;
        let as_of = self.at_word("AS")
            && unquoted(&self.parser.peek_nth_token(1)).as_deref() == Some("OF")
            && unquoted(&self.parser.peek_nth_token(2)).as_deref() == Some("POSITION");
        let alias = if !as_of && self.eat_word("AS") {
            Some(self.column_name()?)
        } else {
            None
        };
        let filter = if self.eat_word("WHERE") {
            Some(self.expr()?)
        } else {
            None
        };
        Ok(Select {
            items,
            from,
            alias,
            filter,
            order_by: Vec::new(),
            limit: None,
        })
    }

    /// Names the SELECT clauses we don't have. Anything else falls through to the
    /// end-of-statement check.
    fn no_other_clause(&mut self) -> Result<()> {
        let word = unquoted(&self.peek()).unwrap_or_default();
        let (what, hint) = match word.as_str() {
            "JOIN" | "INNER" | "LEFT" | "RIGHT" | "FULL" | "CROSS" | "NATURAL" => {
                ("joins aren't supported yet", None)
            }
            "GROUP" => ("`GROUP BY` isn't supported yet", None),
            "WINDOW" => ("`WINDOW` isn't supported yet", None),
            "AS" => ("`AS OF POSITION` isn't supported yet", None),
            "WITH" => ("`WITH (MIN_POSITION = …)` isn't supported yet", None),
            "HAVING" => ("`HAVING` isn't supported", None),
            "UNION" | "INTERSECT" | "EXCEPT" => (
                "set operations aren't supported",
                Some("list the events: `FROM a.b, c.d` reads both"),
            ),
            "OFFSET" | "FETCH" => (
                "`OFFSET` isn't supported",
                Some("page with `WHERE _position > <last seen> LIMIT n`"),
            ),
            "WHERE" | "ORDER" | "LIMIT" => (
                "clauses are out of order",
                Some("the order is FROM, WHERE, ORDER BY, LIMIT"),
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

    /// `log`, `a.b`, `a.b@1` or `a.*`
    fn source(&mut self) -> Result<Source> {
        if self.peek().token == Token::LParen {
            return Err(Diagnostic::new("a subquery isn't supported", self.at())
                .hint("FROM takes `log`, events and prefixes such as `github.*`"));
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

    fn order_by(&mut self) -> Result<OrderBy> {
        let expr = self.expr()?;
        let descending = !self.eat_word("ASC") && self.eat_word("DESC");
        let nulls_first = if self.eat_word("NULLS") {
            let first = self.eat_word("FIRST");
            if !first {
                self.expect_word("LAST")?;
            }
            Some(first)
        } else {
            None
        };
        Ok(OrderBy {
            expr,
            descending,
            nulls_first,
        })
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
