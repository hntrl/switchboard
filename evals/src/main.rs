//! `cargo run -p switchboard-evals -- <command>`: gives each task's prompt to the command on
//! stdin, such as `claude -p`, and grades the SQL it prints.

use std::io::Write;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail, ensure};
use switchboard_evals::{TASKS, answer, database_url, grade, prompt};

#[tokio::main]
async fn main() -> Result<()> {
    let command: Vec<String> = std::env::args().skip(1).collect();
    let Some((program, args)) = command.split_first() else {
        bail!("usage: cargo run -p switchboard-evals -- <command that reads a prompt on stdin>");
    };
    let url = database_url()?;
    let mut passed = 0;
    for task in TASKS {
        let reply = ask(program, args, &prompt(task))?;
        let sql = answer(&reply);
        match grade(&url, task, sql).await {
            Ok(()) => {
                passed += 1;
                println!("pass {}", task.name);
            }
            Err(problem) => println!("FAIL {}: {problem}\n{}\n", task.name, sql.trim()),
        }
    }
    println!("{passed}/{} passed", TASKS.len());
    Ok(())
}

fn ask(program: &str, args: &[String], prompt: &str) -> Result<String> {
    let mut agent = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .with_context(|| format!("couldn't run {program}"))?;
    let mut stdin = agent.stdin.take().expect("piped");
    stdin.write_all(prompt.as_bytes())?;
    drop(stdin);
    let output = agent.wait_with_output()?;
    ensure!(
        output.status.success(),
        "{program} failed: {}",
        output.status
    );
    Ok(String::from_utf8(output.stdout)?)
}
