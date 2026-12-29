//! Runs every `conformance/slt/**/*.slt` file as its own test, on its own fresh database.
//! Filter like any test: `cargo test -p switchboard-conformance -- subscriptions/`.

use std::path::{Path, PathBuf};

use libtest_mimic::{Arguments, Failed, Trial};
use sqllogictest::Runner;
use switchboard_conformance::{DATABASE_URL, Postgres};

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("slt");
    let mut files = Vec::new();
    collect(&root, &mut files);
    files.sort();
    let trials = files
        .into_iter()
        .map(|path| {
            let name = path
                .strip_prefix(&root)
                .expect("under root")
                .to_string_lossy()
                .into_owned();
            Trial::test(name.clone(), move || run(&name, &path))
        })
        .collect();
    libtest_mimic::run(&Arguments::from_args(), trials).exit();
}

fn collect(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read conformance/slt") {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            collect(&path, files);
        } else if path.extension().is_some_and(|e| e == "slt") {
            files.push(path);
        }
    }
}

fn run(name: &str, path: &Path) -> Result<(), Failed> {
    let url = std::env::var(DATABASE_URL)
        .map_err(|_| format!("{DATABASE_URL} isn't set: run `cargo xtask db`"))?;
    let database = format!(
        "swb_conformance_{}",
        name.trim_end_matches(".slt")
            .replace(|c: char| !c.is_ascii_alphanumeric(), "_")
    );
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let config = Postgres::recreate(&url, &database)
                .await
                .map_err(|e| report(&e))?;
            let mut runner = Runner::new(move || {
                let config = config.clone();
                async move { Postgres::connect(&config).await }
            });
            runner.run_file_async(path).await?;
            Ok(())
        })
}

/// The error with its sources, since `tokio_postgres` keeps the server's message in a source.
fn report(error: &dyn std::error::Error) -> String {
    let mut message = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        message = format!("{message}: {cause}");
        source = cause.source();
    }
    message
}
