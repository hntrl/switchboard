//! Properties of the parser and printer over generated input. Failing seeds land in
//! `properties.proptest-regressions`; commit them.

use proptest::collection::vec;
use proptest::option;
use proptest::prelude::*;
use proptest::sample::select;
use sqlparser::keywords::ALL_KEYWORDS;
use switchboard_dialect::ast::*;
use switchboard_dialect::parse;
use switchboard_dialect::types::{Scalar, Type};

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    /// The log stores definitions as printed SQL, so nothing may change on the way back.
    #[test]
    fn printed_statements_parse_back(statement in statement()) {
        let printed = statement.to_string();
        prop_assert_eq!(parse(&printed), Ok(vec![statement]), "{}", printed);
    }

    /// Text that's almost SQL parses or gets a diagnostic. It never panics.
    #[test]
    fn near_sql_never_panics(words in vec(select(WORDS), 0..40)) {
        let text = words.join(" ");
        for statement in parse(&text).unwrap_or_default() {
            prop_assert_eq!(parse(&statement.to_string()), Ok(vec![statement]), "{}", text);
        }
    }

    #[test]
    fn any_text_never_panics(text in any::<String>()) {
        let _ = parse(&text);
    }
}

const WORDS: &[&str] = &[
    "CREATE",
    "ALTER",
    "DROP",
    "ATTACH",
    "DETACH",
    "REFRESH",
    "MCP",
    "SERVER",
    "URL",
    "LISTEN",
    "EVENT",
    "TARGET",
    "TYPE",
    "OPTIONS",
    "SUBSCRIPTION",
    "PARTITION",
    "COALESCE",
    "AFTER",
    "SECONDS",
    "MAX",
    "ATTEMPTS",
    "DELIVER",
    "CURRENT",
    "WITH",
    "POSITION",
    "KEY",
    "SKIP",
    "RESUME",
    "SHOW",
    "TARGETS",
    "VERSION",
    "ADD",
    "UPCAST",
    "FROM",
    "AS",
    "SELECT",
    "PROJECTION",
    "PROJECTIONS",
    "AGGREGATE",
    "STATE",
    "INIT",
    "STEP",
    "JOIN",
    "LEFT",
    "INNER",
    "ON",
    "OF",
    "MIN_POSITION",
    "WINDOW",
    "SESSION",
    "GROUP",
    "count",
    "jsonb_set",
    "INSERT",
    "INTO",
    "VALUES",
    "IN",
    "RESPONSE",
    "TO",
    "UNIQUE",
    "CHECK",
    "DESCRIPTION",
    "WHERE",
    "ORDER",
    "BY",
    "LIMIT",
    "OFFSET",
    "HAVING",
    "DISTINCT",
    "BETWEEN",
    "LIKE",
    "ILIKE",
    "trim",
    "substring",
    "round",
    "||",
    "NOT",
    "NULL",
    "IS",
    "AND",
    "OR",
    "CASE",
    "WHEN",
    "THEN",
    "ELSE",
    "END",
    "ANY",
    "ARRAY",
    "TEXT",
    "INT",
    "DOUBLE",
    "PRECISION",
    "coalesce",
    "log",
    "a",
    "a.b",
    "a.*",
    "a.b@1",
    "\"q r\"",
    "'text'",
    "'it''s'",
    "1",
    "2.5",
    "-",
    "(",
    ")",
    "[",
    "]",
    ",",
    ";",
    "*",
    "=",
    "<",
    "::",
    "->",
    "->>",
    "@",
    ".",
    "+",
    "%",
];

/// Names that need quotes, and names that don't.
fn name() -> impl Strategy<Value = Name> {
    prop_oneof![
        "[a-z][a-z0-9_]{0,8}",
        "[A-Za-z \"'é-]{1,8}",
        select(ALL_KEYWORDS).prop_map(str::to_lowercase),
    ]
    .prop_map(|name| Name::from(name.as_str()))
}

fn event() -> impl Strategy<Value = Name> {
    vec(name(), 2..4).prop_map(|segments| {
        let segments: Vec<String> = segments.into_iter().map(|name| name.value).collect();
        Name::from(segments.join(".").as_str())
    })
}

fn ty() -> impl Strategy<Value = Type> {
    select(vec![
        Type::Text,
        Type::Int,
        Type::BigInt,
        Type::Double,
        Type::Boolean,
        Type::Timestamptz,
        Type::Interval,
        Type::Jsonb,
        Type::Array(Scalar::Text),
        Type::Array(Scalar::Double),
    ])
}

fn text() -> impl Strategy<Value = String> {
    any::<String>().prop_map(|text| text.replace('\0', ""))
}

fn literal() -> impl Strategy<Value = Literal> {
    prop_oneof![
        Just(Literal::Null),
        any::<bool>().prop_map(Literal::Bool),
        any::<i64>().prop_map(Literal::Int),
        (-1e300..1e300f64).prop_map(Literal::Float),
        text().prop_map(Literal::String),
    ]
}

fn expr() -> impl Strategy<Value = Expr> {
    let leaf = prop_oneof![
        // The prefix keeps it from being a source's name, which a union refuses.
        (option::of(name()), name()).prop_map(|(qualifier, name)| ExprKind::Column {
            qualifier: qualifier.map(|it| Name::from(format!("q_{it}", it = it.value).as_str())),
            name,
        }),
        literal().prop_map(ExprKind::Literal),
    ]
    .prop_map(Expr::from);
    leaf.prop_recursive(4, 24, 3, |inner| {
        let op = select(vec![
            BinaryOp::Or,
            BinaryOp::And,
            BinaryOp::Eq,
            BinaryOp::NotEq,
            BinaryOp::Lt,
            BinaryOp::GtEq,
            BinaryOp::Add,
            BinaryOp::Subtract,
            BinaryOp::Multiply,
            BinaryOp::Modulo,
            BinaryOp::JsonGet,
            BinaryOp::JsonGetText,
            BinaryOp::Concat,
        ]);
        let two = (inner.clone(), inner.clone());
        prop_oneof![
            inner.clone().prop_map(ExprKind::Not),
            inner.clone().prop_map(ExprKind::Negate),
            (op, two.clone()).prop_map(|(op, (left, right))| ExprKind::Binary { op, left, right }),
            (inner.clone(), any::<bool>())
                .prop_map(|(expr, negated)| ExprKind::IsNull { expr, negated }),
            (inner.clone(), vec(inner.clone(), 1..3), any::<bool>()).prop_map(
                |(expr, list, negated)| ExprKind::In {
                    expr,
                    list,
                    negated
                }
            ),
            two.clone()
                .prop_map(|(expr, array)| ExprKind::EqAny { expr, array }),
            (
                option::of(inner.clone()),
                vec(two.clone(), 1..3),
                option::of(inner.clone())
            )
                .prop_map(|(operand, branches, otherwise)| ExprKind::Case {
                    operand,
                    branches,
                    otherwise,
                }),
            (inner.clone(), ty()).prop_map(|(expr, ty)| ExprKind::Cast { expr, ty }),
            (two.clone(), inner.clone(), any::<bool>()).prop_map(|((expr, low), high, negated)| {
                ExprKind::Between {
                    expr,
                    low,
                    high,
                    negated,
                }
            }),
            (two.clone(), any::<bool>(), any::<bool>()).prop_map(
                |((expr, pattern), ignores_case, negated)| ExprKind::Like {
                    expr,
                    pattern,
                    ignores_case,
                    negated,
                }
            ),
            (select(Function::ALL), vec(inner.clone(), 1..4)).prop_filter_map(
                "a call with its arguments",
                |(function, args)| {
                    let fits = function.takes(args.len()).1;
                    fits.then_some(ExprKind::Call { function, args })
                }
            ),
            (
                select(vec!["count", "latest_by_position", "my_fold"]),
                option::of(inner)
            )
                .prop_map(|(name, arg)| ExprKind::Aggregate {
                    name: name.into(),
                    arg,
                }),
        ]
        .prop_map(Expr::from)
    })
}

fn items() -> impl Strategy<Value = Vec<SelectItem>> {
    let item =
        (expr(), option::of(name())).prop_map(|(expr, alias)| SelectItem::Expr { expr, alias });
    vec(
        prop_oneof![1 => Just(SelectItem::Wildcard), 4 => item],
        1..4,
    )
}

fn schema() -> impl Strategy<Value = Schema> {
    let column = (name(), ty(), any::<bool>(), option::of(expr())).prop_map(
        |(name, ty, not_null, check)| ColumnDef {
            name,
            ty,
            not_null,
            check,
        },
    );
    (
        1..100u32,
        vec(column, 1..4),
        vec(vec(name(), 1..3), 0..2),
        option::of(text()),
    )
        .prop_map(|(version, columns, unique, description)| Schema {
            version,
            columns,
            unique,
            description,
        })
}

fn value() -> impl Strategy<Value = InsertValue> {
    prop_oneof![
        4 => literal().prop_map(InsertValue::Literal),
        1 => vec(literal(), 0..3).prop_map(InsertValue::Array),
    ]
}

fn listen() -> impl Strategy<Value = Listen> {
    (event(), vec((name(), value()), 0..3))
        .prop_map(|(event, arguments)| Listen { event, arguments })
}

fn insert() -> impl Strategy<Value = Insert> {
    let row = move |columns| vec(value(), columns);
    (1..4usize).prop_flat_map(move |columns| {
        (
            event(),
            vec(text(), 0..3),
            vec(name(), columns),
            vec(row(columns), 1..3),
        )
            .prop_map(|(event, in_response_to, columns, rows)| Insert {
                event,
                in_response_to,
                columns,
                rows,
            })
    })
}

fn source() -> impl Strategy<Value = Source> {
    prop_oneof![
        Just(Source::Log),
        (event(), option::of(1..9u32)).prop_map(|(name, version)| Source::Event { name, version }),
        event().prop_map(Source::Prefix),
        (
            select(&["0 9 * * 1-5", "*/5 * 1,15 JAN SUN"][..]),
            select(&["UTC", "America/Los_Angeles"][..])
        )
            .prop_map(|(schedule, time_zone)| Source::Cron(Cron {
                schedule: schedule.into(),
                time_zone: time_zone.into(),
            })),
        // `log` in quotes is still the log.
        name()
            .prop_filter("a projection's name", |name| name.value != "log")
            .prop_map(|name| Source::Event {
                name,
                version: None
            }),
    ]
}

/// A query as a subscription has one: without the clauses from JOIN to GROUP BY.
fn query() -> impl Strategy<Value = Select> {
    let order = (expr(), any::<bool>(), option::of(any::<bool>())).prop_map(
        |(expr, descending, nulls_first)| OrderBy {
            expr,
            descending,
            nulls_first,
        },
    );
    (
        items(),
        vec(source(), 1..3),
        option::of(name()),
        option::of(expr()),
        vec(order, 0..3),
        option::of(0..1000u64),
    )
        .prop_map(|(items, from, alias, filter, order_by, limit)| Select {
            items,
            // An alias names one source.
            alias: alias.filter(|_| from.len() == 1),
            from,
            filter,
            order_by,
            limit,
            ..Select::default()
        })
}

/// A query as a projection has one: without an order, or a position to read at.
fn projected() -> impl Strategy<Value = Select> {
    let join = (any::<bool>(), source(), option::of(name()), expr()).prop_map(
        |(is_left, source, alias, on)| Join {
            is_left,
            source,
            alias,
            on,
        },
    );
    (
        query(),
        option::of(join),
        option::of(1..1_000_000_000u32),
        vec(expr(), 0..3),
    )
        .prop_map(|(query, join, session, group_by)| Select {
            join,
            session,
            group_by,
            order_by: Vec::new(),
            limit: None,
            ..query
        })
}

fn read() -> impl Strategy<Value = Select> {
    let position = 0..i64::MAX.unsigned_abs();
    (
        projected(),
        query(),
        option::of(position.clone()),
        option::of(position.clone()),
        any::<bool>(),
        option::of(expr()),
        option::of(position),
    )
        .prop_map(
            |(projected, ordered, as_of, min_position, distinct, having, offset)| Select {
                distinct,
                having,
                offset,
                as_of,
                min_position,
                order_by: ordered.order_by,
                limit: ordered.limit,
                ..projected
            },
        )
}

fn projection() -> impl Strategy<Value = Statement> {
    let aggregate = (name(), name(), vec(source(), 1..3), ty(), value(), expr());
    prop_oneof![
        (name(), projected())
            .prop_map(|(projection, query)| Statement::CreateProjection { projection, query }),
        (name(), projected())
            .prop_map(|(projection, query)| Statement::AlterProjection { projection, query }),
        name().prop_map(|projection| Statement::DropProjection { projection }),
        aggregate.prop_map(|(name, row, from, state, init, step)| {
            Statement::CreateAggregate(Aggregate {
                name,
                row,
                from,
                state,
                init,
                step,
            })
        }),
    ]
}

fn settings() -> impl Strategy<Value = Vec<(Name, InsertValue)>> {
    vec((name(), value()), 1..3)
}

fn option_value() -> impl Strategy<Value = OptionValue> {
    prop_oneof![
        value().prop_map(OptionValue::Constant),
        name().prop_map(OptionValue::Column),
    ]
}

fn options() -> impl Strategy<Value = Vec<OptionDef>> {
    let option = (name(), ty(), any::<bool>(), option::of(value()));
    let option = option.prop_map(|(name, ty, not_null, default)| OptionDef {
        name,
        ty,
        not_null,
        default,
    });
    vec(option, 0..3)
}

fn target_type() -> impl Strategy<Value = TargetType> {
    (name(), 1..9u32, options(), options()).prop_map(
        |(name, version, target_options, subscription_options)| TargetType {
            name,
            version,
            target_options,
            subscription_options,
        },
    )
}

/// Without the `FROM POSITION` that only a new one can have.
fn subscription() -> impl Strategy<Value = Subscription> {
    let query = query().prop_map(|query| Select {
        order_by: Vec::new(),
        limit: None,
        ..query
    });
    (
        name(),
        query,
        vec(name(), 0..3),
        option::of(0..1_000_000_000u32),
        1..9u32,
        (0..1_000_000_000u32, 0..1_000_000_000u32),
        prop_oneof![
            4 => name().prop_map(DeliverTo::Target),
            1 => Just(DeliverTo::Current(None)),
        ],
        prop_oneof![Just(Vec::new()), vec((name(), option_value()), 1..3)],
    )
        .prop_map(
            |(
                name,
                query,
                mut partition_by,
                coalesce_after,
                max_attempts,
                (after, more),
                deliver_to,
                options,
            )| {
                if deliver_to == DeliverTo::Current(None) {
                    partition_by.clear();
                }
                Subscription {
                    name,
                    query,
                    partition_by,
                    coalesce_after,
                    max_attempts,
                    retry: Retry {
                        after,
                        up_to: after + more,
                    },
                    deliver_to,
                    options,
                    from_position: None,
                }
            },
        )
}

fn delivery() -> impl Strategy<Value = Statement> {
    let position = 0..i64::MAX.unsigned_abs();
    prop_oneof![
        (any::<bool>(), target_type()).prop_map(|(if_not_exists, target_type)| {
            Statement::CreateTargetType {
                if_not_exists,
                target_type,
            }
        }),
        name().prop_map(|target_type| Statement::DropTargetType { target_type }),
        (name(), name(), prop_oneof![Just(Vec::new()), settings()]).prop_map(
            |(target, ty, options)| Statement::CreateTarget {
                target,
                ty,
                options,
            }
        ),
        (name(), settings())
            .prop_map(|(target, options)| Statement::AlterTarget { target, options }),
        name().prop_map(|target| Statement::DropTarget { target }),
        (subscription(), option::of(position.clone())).prop_map(|(subscription, from_position)| {
            Statement::CreateSubscription(Subscription {
                from_position,
                ..subscription
            })
        }),
        subscription().prop_map(Statement::AlterSubscription),
        name().prop_map(|subscription| Statement::DropSubscription { subscription }),
        (name(), text()).prop_map(|(subscription, key)| Statement::ResumeKey { subscription, key }),
        (name(), text(), position).prop_map(|(subscription, key, position)| {
            Statement::SkipEvent {
                subscription,
                key,
                position,
            }
        }),
    ]
}

fn statement() -> impl Strategy<Value = Statement> {
    let upcast = (1..99u32, items()).prop_map(|(from, items)| Upcast { from, items });
    prop_oneof![
        (event(), schema()).prop_map(|(event, schema)| Statement::CreateEvent { event, schema }),
        (event(), schema(), option::of(upcast)).prop_map(|(event, schema, upcast)| {
            Statement::AddVersion {
                event,
                schema,
                upcast,
            }
        }),
        event().prop_map(|event| Statement::DropEvent { event }),
        (name(), text(), vec(listen(), 0..3), any::<bool>()).prop_map(
            |(server, url, listen, auto_refresh)| {
                Statement::AttachMcpServer {
                    server,
                    url,
                    listen,
                    // A statement with one doesn't parse as it prints.
                    token: None,
                    auto_refresh,
                }
            }
        ),
        name().prop_map(|server| Statement::RefreshMcpServer { server }),
        (name(), any::<bool>()).prop_map(|(server, on)| Statement::SetAutoRefresh { server, on }),
        name().prop_map(|server| Statement::DetachMcpServer { server }),
        // Boxed, or building one overflows the stack.
        delivery().boxed(),
        projection().boxed(),
        insert().prop_map(Statement::Insert),
        read().prop_map(Statement::Select).boxed(),
    ]
}
