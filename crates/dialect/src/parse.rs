//! The grammar of our statements, on top of `sqlparser`'s tokens and expressions.

use sqlparser::dialect::PostgreSqlDialect;
use sqlparser::parser::{Parser, ParserError};
use sqlparser::tokenizer::{Token, TokenWithSpan, Word};

use crate::ast::*;
use crate::diagnostic::{Diagnostic, Location, Result};
use crate::lower;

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
            "SUBSCRIPTION" | "TARGET" | "PROJECTION" | "AGGREGATE" => {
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
            "SHOW" | "RESUME" | "SKIP" => {
                Diagnostic::new(format!("`{word}` isn't supported yet"), at)
            }
            "WITH" => Diagnostic::new("`WITH` queries aren't supported", at)
                .hint("run the inner query first, then use its values"),
            _ => self.unexpected(
                "CREATE EVENT, ALTER EVENT, DROP EVENT, ATTACH MCP SERVER, INSERT or SELECT",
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
        let arguments = if self.eat(&Token::LParen) {
            let arguments = self.comma_separated(|grammar| {
                let name = grammar.column_name()?;
                grammar.expect(&Token::Eq, "`=`")?;
                Ok((name, grammar.insert_value()?))
            })?;
            self.expect(&Token::RParen, "`,` or `)`")?;
            arguments
        } else {
            Vec::new()
        };
        Ok(Listen { event, arguments })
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
        let at = self.at();
        let parsed = self.parser.parse_data_type().map_err(from_sqlparser)?;
        let mut column = ColumnDef {
            name,
            ty: lower::data_type_at(&parsed, at)?,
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
        let order_by = if self.eat_word("ORDER") {
            self.expect_word("BY")?;
            self.comma_separated(Self::order_by)?
        } else {
            Vec::new()
        };
        let limit = if self.eat_word("LIMIT") {
            Some(self.parser.parse_literal_uint().map_err(from_sqlparser)?)
        } else {
            None
        };
        self.no_other_clause()?;
        Ok(Select {
            items,
            from,
            alias,
            filter,
            order_by,
            limit,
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
        let number = self.parser.parse_literal_uint().map_err(from_sqlparser)?;
        match i32::try_from(number) {
            Ok(version) if version > 0 => Ok(version.unsigned_abs()),
            _ => Err(Diagnostic::new("versions count up from 1", at)),
        }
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
