//! Compiler goldens: statements in, Postgres SQL out. Accept changes with
//! `cargo insta review`.

use switchboard_compiler as compiler;
use switchboard_dialect::ast::Statement;
use switchboard_dialect::bind;
use switchboard_dialect::catalog::{Catalog, Change};

/// `inputs/*.sql`: statements run in order against one catalog. Each is followed by the SQL
/// it compiles to.
#[test]
fn inputs() {
    insta::glob!("inputs/*.sql", |path| {
        let input = std::fs::read_to_string(path).expect("read input");
        let mut catalog = Catalog::default();
        let mut output = String::new();
        for statement in switchboard_dialect::parse(&input).expect("parses") {
            output.push_str(&format!("{statement}\n"));
            for sql in compile(&mut catalog, &statement) {
                output.push_str(&format!("=> {sql}\n"));
            }
            output.push('\n');
        }
        insta::assert_snapshot!(output);
    });
}

fn compile(catalog: &mut Catalog, statement: &Statement) -> Vec<String> {
    match statement {
        Statement::Select(select) => {
            let bound = bind::select(catalog, select).expect("binds");
            vec![compiler::select(&bound, &compiler::Reads::default(), 1000)]
        }
        Statement::Insert(insert) => {
            let bound = bind::insert(catalog, insert).expect("binds");
            let version = bound.event.latest();
            let holders = version
                .unique
                .iter()
                .map(|key| compiler::unique_holder(&bound.event, key));
            compiler::checks(version)
                .into_iter()
                .chain(holders)
                .collect()
        }
        _ => {
            let change = catalog.change(statement).expect("valid");
            catalog.apply(change.clone());
            match change {
                Change::Created(event) => event
                    .latest()
                    .unique
                    .iter()
                    .map(|key| compiler::create_unique_index("unique_1_1", &event, key))
                    .collect(),
                Change::Altered(event) => vec![compiler::plan_upcast(&event)],
                Change::Dropped(_) => vec![compiler::drop_index("unique_1_1")],
                Change::Subscribed(subscription) => {
                    let bound = subscription.bind(catalog).expect("binds");
                    vec![
                        compiler::route(&bound, false),
                        compiler::reroute(&bound, false),
                        compiler::deliver(&bound, false),
                    ]
                }
                Change::Projected(projection) => {
                    let name = projection.name.as_str().into();
                    let bound = catalog.projected(&name).expect("binds");
                    compiler::plan(&bound.query).step
                }
                Change::Aggregate(aggregate) => vec![compiler::create_aggregate(&aggregate)],
                _ => Vec::new(),
            }
        }
    }
}
