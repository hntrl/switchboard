//! Our dialect of `sqlparser`: Postgres's, with statements of our own.

use std::any::TypeId;
use std::cell::RefCell;

use sqlparser::ast;
use sqlparser::dialect::{BindPlaceholderStyle, Dialect, PostgreSqlDialect, Precedence};
use sqlparser::keywords::Keyword;
use sqlparser::parser::{Parser, ParserError};

use crate::ast::Statement;
use crate::diagnostic::Result;
use crate::parse::Grammar;

/// `sqlparser`'s AST can't hold our statements, so the last one parsed waits here for
/// [`Self::parsed`].
#[derive(Debug, Default)]
pub struct Switchboard {
    parsed: RefCell<Option<Result<Statement>>>,
}

impl Switchboard {
    /// The statement that `Parser::parse_statement` just read.
    pub fn parsed(&self) -> Result<Statement> {
        self.parsed.take().expect("a statement was parsed")
    }
}

const POSTGRES: PostgreSqlDialect = PostgreSqlDialect {};

/// Settings that are Postgres's.
macro_rules! as_in_postgres {
    ($($setting:ident,)*) => {
        $(fn $setting(&self) -> bool {
            POSTGRES.$setting()
        })*
    };
}

/// A dialect gets the trait's defaults, not Postgres's, so this forwards every method that
/// `PostgreSqlDialect` overrides. Check the list when upgrading `sqlparser`.
impl Dialect for Switchboard {
    fn parse_statement(&self, parser: &mut Parser) -> Option<Result<ast::Statement, ParserError>> {
        self.parsed.replace(Some(Grammar::new(parser).statement()));
        // Nothing reads this one.
        Some(Ok(ast::Statement::UnlockTables))
    }

    /// `sqlparser` also asks which dialect this is.
    fn dialect(&self) -> TypeId {
        POSTGRES.dialect()
    }

    as_in_postgres! {
        supports_cte_materialization,
        supports_unicode_string_literal,
        supports_filter_during_aggregation,
        supports_group_by_expr,
        supports_drop_group,
        supports_alter_user_as_alter_role,
        supports_create_group,
        supports_create_role_if_not_exists,
        allow_extract_custom,
        allow_extract_single_quotes,
        supports_create_index_with_clause,
        supports_sql_option_without_value,
        supports_explain_with_utility_options,
        supports_listen_notify,
        supports_exclude_constraint,
        supports_factorial_operator,
        supports_bitwise_shift_operators,
        supports_tilde_like_match_operator,
        supports_comparison_in_between_low_bound,
        supports_comment_on,
        supports_load_extension,
        supports_named_fn_args_with_colon_operator,
        supports_named_fn_args_with_expr_name,
        supports_named_fn_args_with_assignment_operator,
        supports_empty_projections,
        supports_nested_comments,
        supports_copy_from_stdin_data,
        supports_string_escape_constant,
        supports_numeric_literal_underscores,
        supports_non_decimal_integer_literals,
        supports_array_typedef_with_brackets,
        supports_geometric_types,
        supports_order_by_using_operator,
        supports_set_names,
        supports_alter_column_type_using,
        supports_left_associative_joins_without_parens,
        supports_notnull_operator,
        supports_interval_options,
        supports_insert_table_alias,
        supports_create_table_like_parenthesized,
        supports_select_wildcard_with_alias,
        supports_comma_separated_trim,
        supports_xml_expressions,
        supports_aliased_function_args,
        supports_comment_optimizer_hint,
        supports_add_column_if_not_exists,
        supports_attach_partition_of,
        supports_detach_partition_of,
        supports_table_inheritance_markers,
        supports_column_generic_options,
    }

    fn identifier_quote_style(&self, identifier: &str) -> Option<char> {
        POSTGRES.identifier_quote_style(identifier)
    }

    fn ordered_bind_placeholder_style(&self) -> Option<BindPlaceholderStyle> {
        POSTGRES.ordered_bind_placeholder_style()
    }

    fn is_delimited_identifier_start(&self, ch: char) -> bool {
        POSTGRES.is_delimited_identifier_start(ch)
    }

    fn is_identifier_start(&self, ch: char) -> bool {
        POSTGRES.is_identifier_start(ch)
    }

    fn is_identifier_part(&self, ch: char) -> bool {
        POSTGRES.is_identifier_part(ch)
    }

    fn is_custom_operator_part(&self, ch: char) -> bool {
        POSTGRES.is_custom_operator_part(ch)
    }

    fn is_reserved_for_identifier(&self, word: Keyword) -> bool {
        POSTGRES.is_reserved_for_identifier(word)
    }

    fn is_table_alias(&self, word: &Keyword, parser: &mut Parser) -> bool {
        POSTGRES.is_table_alias(word, parser)
    }

    fn supports_string_literal_column_alias(&self, explicit: bool) -> bool {
        POSTGRES.supports_string_literal_column_alias(explicit)
    }

    fn supports_string_literal_table_alias(&self, explicit: bool) -> bool {
        POSTGRES.supports_string_literal_table_alias(explicit)
    }

    fn get_next_precedence(&self, parser: &Parser) -> Option<Result<u8, ParserError>> {
        POSTGRES.get_next_precedence(parser)
    }

    fn prec_value(&self, precedence: Precedence) -> u8 {
        POSTGRES.prec_value(precedence)
    }

    fn is_interval_qualifier(&self, word: Keyword) -> bool {
        POSTGRES.is_interval_qualifier(word)
    }

    fn is_custom_type_typed_string(&self, first: Keyword, qualified: bool) -> bool {
        POSTGRES.is_custom_type_typed_string(first, qualified)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each line reads differently, or not at all, with a setting left at its default.
    const POSTGRES_ONLY: &[&str] = &[
        "a::INT[] || b COLLATE \"C\"",
        "a << 2 <@ b",
        "a ~~ 'x%' AND b NOTNULL",
        "E'tab\\t' = U&'\\0061'",
        "1_000 + 0x1F",
        "a /* outer /* inner */ */ + 1",
        "count(*) FILTER (WHERE a)",
        "f(a := 1)",
        "$tag$it's$tag$ = é$1",
    ];

    #[test]
    fn expressions_parse_as_in_postgres() {
        let parse = |dialect: &dyn Dialect, sql: &str| {
            let mut parser = Parser::new(dialect).try_with_sql(sql)?;
            let expr = parser.parse_expr()?;
            Ok::<_, ParserError>((expr, parser.peek_token()))
        };
        for sql in POSTGRES_ONLY {
            let ours = parse(&Switchboard::default(), sql);
            assert!(ours.is_ok(), "{sql}: {ours:?}");
            assert_eq!(ours, parse(&POSTGRES, sql), "{sql}");
        }
    }
}
