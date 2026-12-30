//! Repo checks and dev commands, run as `cargo xtask <command>`.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use cargo_metadata::MetadataCommand;

const USAGE: &str = "usage: cargo xtask <command>

  gate                  fmt, clippy, boundaries, deny, then every test suite
  boundaries            check the layering rules in docs/invariants.md
  conformance [filter]  run conformance/slt files
  mcp-conformance       run the MCP conformance suite's events scenarios against /mcp
  sdks [name]           run the suites that aren't Rust: ts, python, langgraph, codex, claude, pi, live-agents
  site                  build sites/www from docs/ and check its links
  repro <seed>          replay a failure of the differential suite or the lease checker";

/// The commit of the MCP conformance suite to run. Its events scenarios are in no release yet, only
/// in <https://github.com/modelcontextprotocol/conformance/pull/521>.
const MCP_SUITE: &str = "916ea9cc89f4bd384b16afae7767ea4ef612bba8";

/// The suites that aren't Rust. `codex`, `pi` and `live-agents` build on `ts`, and `claude` on `ts`
/// and `codex`.
const SDKS: &[&str] = &[
    "ts",
    "python",
    "langgraph",
    "codex",
    "claude",
    "pi",
    "live-agents",
];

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
        ["mcp-conformance"] => mcp_conformance(),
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
    mcp_conformance()?;
    sdks(SDKS)?;
    site()?;
    println!("gate: green");
    Ok(())
}

/// Runs the MCP conformance suite's events scenarios. conformance/mcp-expected-failures.yml lists
/// what it can't check.
fn mcp_conformance() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let directory = root.join(".mcp-conformance").join(MCP_SUITE);
    let suite = directory.join("dist/index.js");
    // Built last, so if it's there, so is the rest.
    if !suite.exists() {
        std::fs::create_dir_all(&directory)?;
        let git = |args: &[&str]| run(Command::new("git").args(args).current_dir(&directory));
        let url = "https://github.com/modelcontextprotocol/conformance";
        git(&["init", "--quiet"])?;
        git(&["fetch", "--quiet", "--depth", "1", url, MCP_SUITE])?;
        git(&["checkout", "--quiet", "--force", "FETCH_HEAD"])?;
        run(Command::new("npm")
            .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
            .current_dir(&directory))?;
        // The first of its code to run. It's from an unmerged pull request, so it gets no secrets.
        run(Command::new("npm")
            .args(["run", "--silent", "build"])
            .env_clear()
            .envs(std::env::var_os("PATH").map(|path| ("PATH", path)))
            .current_dir(&directory))?;
    }
    run(Command::new(cargo_bin())
        .args([
            "run",
            "--quiet",
            "--locked",
            "-p",
            "switchboard-conformance",
        ])
        .args(["--bin", "mcp_suite", "--"])
        .arg(suite))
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
            "pi" => typescript(&root, "workers/pi", "@switchboard/pi")?,
            "python" => python(&root, "sdks/python", "sdks/python/src")?,
            "langgraph" => python(&root, "workers/langgraph", "workers/langgraph/src")?,
            "live-agents" => {
                let example = "examples/live-agents";
                typescript(&root, example, "@switchboard/live-agents")?;
                python(&root, example, example)?;
            }
            _ => bail!("there's no suite `{name}`\n\n{USAGE}"),
        }
    }
    Ok(())
}

/// Checks and tests a TypeScript package, after building what it depends on in the workspace.
/// Leaves out the packages' optional dependencies, which are the harnesses' binaries: the suites
/// replay what those said. The root's are the binaries of oxfmt and oxlint, so it keeps those.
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

/// Checks and tests a Python package, in the environment uv.lock describes. `typed` is what mypy checks.
fn python(root: &Path, package: &str, typed: &str) -> Result<()> {
    let uv = |args: &[&str]| {
        run(Command::new("uv")
            .args(["run", "--locked", "--all-packages"])
            .args(args)
            .current_dir(root))
    };
    uv(&["ruff", "format", "--check", package])?;
    uv(&["ruff", "check", package])?;
    uv(&["mypy", typed])?;
    uv(&["pytest", "-q", package])
}

/// Which workspace crates each crate may depend on. Dependencies only point inward.
const LAYERS: &[(&str, Option<&[&str]>)] = &[
    ("switchboard-dialect", Some(&[])),
    ("switchboard-compiler", Some(&["switchboard-dialect"])),
    ("switchboard-postgres", Some(&[])),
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
            "switchboard-postgres",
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
