//! Repo checks and dev commands, run as `cargo xtask <command>`.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use cargo_metadata::MetadataCommand;

const USAGE: &str = "usage: cargo xtask <command>

  gate                  fmt, clippy, boundaries, deny, then every test suite
  boundaries            check the layering rules in docs/invariants.md
  conformance [filter]  run conformance/slt files on SWITCHBOARD_DATABASE_URL
  db                    start a local Postgres in Docker
  sdks [name]           run the suites of sdks/ and workers/: ts, python, langgraph, codex, claude
  site                  build sites/www from docs/ and check its links
  repro <seed>          replay a failure of the differential suite or the lease checker";

const DATABASE_URL: &str = "SWITCHBOARD_DATABASE_URL";
const LOCAL_DATABASE_URL: &str = "postgres://postgres:switchboard@localhost:5432/postgres";

/// The suites that aren't Rust. `codex` builds on `ts`, and `claude` on both.
const SDKS: &[&str] = &["ts", "python", "langgraph", "codex", "claude"];

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["gate"] => gate(),
        ["boundaries"] => boundaries(),
        ["conformance", ref filter @ ..] => cargo(
            &[
                "test",
                "-p",
                "switchboard-conformance",
                "--test",
                "slt",
                "--",
            ],
            filter,
        ),
        ["db"] => db(),
        ["sdks"] => sdks(SDKS),
        ["sdks", name] => sdks(&[name]),
        ["site"] => site(),
        ["repro", seed] => run(Command::new(cargo_bin())
            .args([
                "test",
                "-p",
                "switchboard-conformance",
                "--test",
                "differential",
                "--test",
                "leases",
            ])
            .env("SWITCHBOARD_SEED", seed)),
        _ => bail!("{USAGE}"),
    }
}

/// The finish gate. CI runs exactly this.
fn gate() -> Result<()> {
    if std::env::var_os(DATABASE_URL).is_none() {
        bail!("{DATABASE_URL} isn't set: run `cargo xtask db` first");
    }
    cargo(&["fmt", "--all", "--check"], &[])?;
    cargo(
        &[
            "clippy",
            "--workspace",
            "--all-targets",
            "--locked",
            "--",
            "-D",
            "warnings",
        ],
        &[],
    )?;
    boundaries()?;
    cargo(&["deny", "--log-level", "error", "--locked", "check"], &[])
        .context("cargo-deny failed (install it with `cargo install --locked cargo-deny`)")?;
    // Snapshots must already be accepted: the gate never writes them.
    run(Command::new(cargo_bin())
        .args(["test", "--workspace", "--locked"])
        .env("INSTA_UPDATE", "no"))?;
    sdks(SDKS)?;
    site()?;
    println!("gate: green");
    Ok(())
}

/// Runs the suites that aren't Rust. They start a server on a fresh log for each test.
fn sdks(names: &[&str]) -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    cargo(
        &[
            "build",
            "--locked",
            "-p",
            "switchboard-conformance",
            "--bin",
            "serve",
        ],
        &[],
    )?;
    for name in names {
        match *name {
            "ts" => typescript(&root, "sdks/ts", "@switchboard/sdk")?,
            "codex" => typescript(&root, "workers/codex", "@switchboard/codex")?,
            "claude" => typescript(&root, "workers/claude", "@switchboard/claude")?,
            "python" => python(&root, "sdks/python")?,
            "langgraph" => python(&root, "workers/langgraph")?,
            _ => bail!("there's no suite `{name}`\n\n{USAGE}"),
        }
    }
    Ok(())
}

/// Checks and tests a TypeScript package, after building what it depends on in the workspace.
/// Leaves out the packages' optional dependencies, which are the harnesses' binaries: the suites
/// run on stand-ins. The root's are the binaries of oxfmt and oxlint, so it keeps those.
fn typescript(root: &Path, directory: &str, package: &str) -> Result<()> {
    let install = ["install", "--frozen-lockfile", "--filter"];
    let pnpm = |args: &[&str]| {
        run(Command::new("pnpm")
            .args(args)
            // Otherwise it installs again before a script, with everything that was left out.
            .env("pnpm_config_verify_deps_before_run", "false")
            .current_dir(root))
    };
    let packages = [
        "!switchboard",
        "--filter",
        "!@switchboard/www",
        "--no-optional",
    ];
    pnpm(&[&install[..], &packages].concat())?;
    pnpm(&[&install[..], &["switchboard"]].concat())?;
    pnpm(&["exec", "oxfmt", "--check", directory])?;
    pnpm(&["exec", "oxlint", directory])?;
    pnpm(&["--filter", &format!("{package}^..."), "run", "build"])?;
    pnpm(&["--filter", package, "run", "test"])
}

/// Builds the homepage and the docs. A page that isn't in the sidebar, or a dead link, fails it.
fn site() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let pnpm = |args: &[&str]| run(Command::new("pnpm").args(args).current_dir(&root));
    let packages = ["--filter", "switchboard", "--filter", "@switchboard/www"];
    pnpm(&[&["install", "--frozen-lockfile"], &packages[..]].concat())?;
    pnpm(&["exec", "oxfmt", "--check", "sites/www"])?;
    pnpm(&["exec", "oxlint", "sites/www"])?;
    pnpm(&["--filter", "@switchboard/www", "run", "check"])
}

/// Checks and tests a Python package, in an environment they all share.
fn python(root: &Path, package: &str) -> Result<()> {
    let bin = root.join("target/python/bin");
    if !bin.exists() {
        run(Command::new("python3")
            .args(["-m", "venv", "target/python"])
            .current_dir(root))?;
    }
    run(Command::new(bin.join("pip"))
        .args(["install", "--quiet", "--disable-pip-version-check"])
        .args(["-r", "tools/python-requirements.txt"])
        .args(["-e", "sdks/python", "-e", "workers/langgraph"])
        .current_dir(root))?;
    let tool = |name: &str, args: &[&str]| {
        let dir = root.join(package);
        run(Command::new(bin.join(name)).args(args).current_dir(dir))
    };
    tool("ruff", &["format", "--check", "."])?;
    tool("ruff", &["check", "."])?;
    tool("mypy", &["src"])?;
    tool("pytest", &["-q"])
}

/// Which workspace crates each crate may depend on. Dependencies only point inward.
const LAYERS: &[(&str, Option<&[&str]>)] = &[
    ("switchboard-dialect", Some(&[])),
    ("switchboard-compiler", Some(&["switchboard-dialect"])),
    (
        "switchboard-store",
        Some(&["switchboard-dialect", "switchboard-compiler"]),
    ),
    (
        "switchboard-mcp-events",
        Some(&[
            "switchboard-dialect",
            "switchboard-compiler",
            "switchboard-store",
        ]),
    ),
    (
        "switchboard-server",
        Some(&[
            "switchboard-dialect",
            "switchboard-compiler",
            "switchboard-store",
            "switchboard-mcp-events",
        ]),
    ),
    ("switchboard-cli", None),
    ("switchboard-conformance", None),
    ("switchboard-evals", None),
    ("switchboard-reference", Some(&["switchboard-dialect"])),
    ("xtask", None),
];

/// What the store's `events` modules may never reference.
const EVENTS_MAY_NOT_USE: &[&str] = &[
    "crate::subscriptions",
    "crate::leases",
    "crate::targets",
    "switchboard_mcp_events",
];

fn boundaries() -> Result<()> {
    let metadata = MetadataCommand::new().no_deps().exec()?;
    let root = metadata.workspace_root.as_std_path();
    let members: Vec<&str> = metadata
        .workspace_packages()
        .iter()
        .map(|p| p.name.as_str())
        .collect();
    let mut problems = Vec::new();
    for package in metadata.workspace_packages() {
        let Some((_, allowed)) = LAYERS
            .iter()
            .find(|(name, _)| *name == package.name.as_str())
        else {
            problems.push(format!(
                "{}: no layering rule; add it to LAYERS in tools/xtask and to docs/invariants.md",
                package.name
            ));
            continue;
        };
        for dependency in &package.dependencies {
            if let Some(path) = &dependency.path {
                for edge in ["sdks", "workers"] {
                    if path.as_std_path().starts_with(root.join(edge)) {
                        problems.push(format!(
                            "{} depends on {path}: no crate depends on {edge}/",
                            package.name
                        ));
                    }
                }
            }
            let name = dependency.name.as_str();
            if let Some(allowed) = allowed
                && members.contains(&name)
                && !allowed.contains(&name)
            {
                problems.push(format!(
                    "{} may not depend on {name} (allowed: {})",
                    package.name,
                    if allowed.is_empty() {
                        "none".to_owned()
                    } else {
                        allowed.join(", ")
                    }
                ));
            }
        }
    }
    for file in rust_files(&root.join("crates/store/src/events"))? {
        let text = std::fs::read_to_string(&file)?;
        for forbidden in EVENTS_MAY_NOT_USE {
            if text.contains(forbidden) {
                problems.push(format!(
                    "{}: events know nothing of subscriptions, leases, targets or MCP, \
                     but it references `{forbidden}`",
                    file.strip_prefix(root).unwrap_or(&file).display()
                ));
            }
        }
    }
    if !problems.is_empty() {
        bail!("boundaries:\n  {}", problems.join("\n  "));
    }
    println!("boundaries: ok");
    Ok(())
}

fn rust_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
        let path = entry?.path();
        if path.is_dir() {
            files.extend(rust_files(&path)?);
        } else if path.extension().is_some_and(|e| e == "rs") {
            files.push(path);
        }
    }
    Ok(files)
}

/// Starts (or creates) the local Postgres container.
fn db() -> Result<()> {
    let exists = Command::new("docker")
        .args(["container", "inspect", "switchboard-postgres"])
        .output()
        .context("docker isn't available")?
        .status
        .success();
    let mut docker = Command::new("docker");
    if exists {
        docker.args(["start", "switchboard-postgres"]);
    } else {
        docker.args([
            "run",
            "--detach",
            "--name",
            "switchboard-postgres",
            "--env",
            "POSTGRES_PASSWORD=switchboard",
            "--publish",
            "5432:5432",
            "postgres:17",
        ]);
    }
    run(&mut docker)?;
    println!("export {DATABASE_URL}={LOCAL_DATABASE_URL}");
    Ok(())
}

fn cargo(args: &[&str], extra: &[&str]) -> Result<()> {
    run(Command::new(cargo_bin()).args(args).args(extra))
}

fn cargo_bin() -> String {
    std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned())
}

fn run(command: &mut Command) -> Result<()> {
    let status = command
        .status()
        .with_context(|| format!("couldn't run {command:?}"))?;
    if !status.success() {
        bail!("failed: {command:?}");
    }
    Ok(())
}
