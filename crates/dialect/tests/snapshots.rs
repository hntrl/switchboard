//! Dialect goldens. Accept changes with `cargo insta review`.

use switchboard_dialect::ast::Statement;
use switchboard_dialect::catalog::{Catalog, Change, Offer};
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
    let mut defined = Vec::new();
    for statement in &statements {
        match statement {
            Statement::Insert(insert) => drop(bind::insert(catalog, insert)?),
            Statement::Select(select) => drop(bind::select(catalog, select)?),
            Statement::AttachMcpServer { .. } | Statement::RefreshMcpServer { .. } => {
                let server = catalog.attaching(statement)?;
                let attachment = catalog.attach(statement, &offers(&server.url))?;
                for event in &attachment.events {
                    catalog.apply(catalog.check(event)?);
                }
                catalog.apply(Change::Attached(attachment.server));
                defined.extend(attachment.events);
            }
            _ => {
                let change = catalog.change(statement)?;
                catalog.apply(change);
            }
        }
    }
    let printed = statements.iter().chain(&defined).map(ToString::to_string);
    let printed: Vec<String> = printed.collect();
    Ok(printed.join(";\n"))
}

/// What the MCP server at `url` offers: a line for each event type, with its columns, and then
/// its arguments, where `!` marks a required one.
fn offers(url: &str) -> Vec<Offer> {
    let path = format!(
        "tests/inputs/offers/{}.txt",
        url.rsplit('/').next().unwrap_or(url)
    );
    let text = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{path}: {error}"));
    let offer = |line: &str| {
        let parts: Vec<&str> = line.split('|').map(str::trim).collect();
        let [name, columns, arguments] = parts[..] else {
            panic!("{line}");
        };
        let create = format!("CREATE EVENT a.b VERSION 1 ({columns})");
        let Statement::CreateEvent { schema, .. } = parse(&create).expect("columns").remove(0)
        else {
            unreachable!("that's a CREATE EVENT");
        };
        Offer {
            name: name.to_owned(),
            description: None,
            columns: schema.columns,
            arguments: arguments
                .split_whitespace()
                .map(|argument| {
                    (
                        argument.trim_end_matches('!').to_owned(),
                        argument.ends_with('!'),
                    )
                })
                .collect(),
        }
    };
    text.lines().map(offer).collect()
}
