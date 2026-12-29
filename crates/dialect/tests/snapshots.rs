//! Dialect goldens. Accept changes with `cargo insta review`.

use switchboard_dialect::ast::Statement;
use switchboard_dialect::catalog::Catalog;
use switchboard_dialect::{Diagnostic, bind, parse};

/// `inputs/ast/*.sql`: the AST of each statement.
#[test]
fn ast() {
    insta::glob!("inputs/ast/*.sql", |path| {
        let sql = std::fs::read_to_string(path).expect("read input");
        let statements = parse(&sql).expect("parses");
        insta::assert_snapshot!(format!("{statements:#?}"));
    });
}

/// `inputs/session/*.sql`: blocks separated by blank lines, run in order against one catalog.
/// Each is followed by its canonical form or its diagnostic.
#[test]
fn session() {
    insta::glob!("inputs/session/*.sql", |path| {
        let input = std::fs::read_to_string(path).expect("read input");
        let mut catalog = Catalog::default();
        let mut output = String::new();
        for block in input.split("\n\n") {
            let result = match run(&mut catalog, block) {
                Ok(printed) => printed,
                Err(diagnostic) => format!("error: {diagnostic}"),
            };
            output.push_str(&format!("{}\n=> {result}\n\n", block.trim()));
        }
        insta::assert_snapshot!(output);
    });
}

fn run(catalog: &mut Catalog, sql: &str) -> Result<String, Diagnostic> {
    let statements = parse(sql)?;
    for statement in &statements {
        match statement {
            Statement::Insert(insert) => drop(bind::insert(catalog, insert)?),
            Statement::Select(select) => drop(bind::select(catalog, select)?),
            _ => {
                let change = catalog.change(statement)?;
                catalog.apply(change);
            }
        }
    }
    let printed: Vec<String> = statements.iter().map(ToString::to_string).collect();
    Ok(printed.join(";\n"))
}
