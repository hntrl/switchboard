//! Dialect goldens: each `inputs/*.sql` file is parsed, and its statements or diagnostic are
//! snapshotted. Accept changes with `cargo insta review`.

#[test]
fn inputs() {
    insta::glob!("inputs/*.sql", |path| {
        let sql = std::fs::read_to_string(path).expect("read input");
        let output = match switchboard_dialect::parse(&sql) {
            Ok(statements) => format!("{statements:#?}"),
            Err(diagnostic) => format!("error: {diagnostic}"),
        };
        insta::assert_snapshot!(output);
    });
}
