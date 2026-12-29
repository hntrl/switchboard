//! `switchboard-server` as its user sees it: one process that keeps its log on disk, whatever
//! happens to it or to its Postgres.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::Duration;

use switchboard_postgres::Postgres;
use tempfile::TempDir;

const DEFINE: &str = "CREATE EVENT a.noted VERSION 1 (n INT)";

fn command(data: &Path) -> Command {
    let mut command = server();
    command.arg("--data-dir").arg(data);
    command
}

fn server() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_switchboard-server"));
    command
        .env_remove("SWITCHBOARD_DATABASE_URL")
        .args(["--listen", "127.0.0.1:0"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

/// What a server that doesn't start says.
fn refusal(data: &Path) -> String {
    let output = command(data).output().expect("runs");
    assert!(!output.status.success());
    String::from_utf8(output.stderr).expect("text")
}

struct Daemon {
    process: Child,
    data: PathBuf,
    address: String,
}

impl Daemon {
    fn start(data: &Path) -> Self {
        Self::run(&mut command(data), data)
    }

    fn run(command: &mut Command, data: &Path) -> Self {
        let mut process = command.spawn().expect("runs");
        let lines = BufReader::new(process.stdout.take().expect("piped")).lines();
        let mut lines = lines.map(|line| line.expect("text"));
        let Some(listening) = lines.find(|line| line.starts_with("listening")) else {
            let mut error = String::new();
            let mut stderr = process.stderr.take().expect("piped");
            stderr.read_to_string(&mut error).expect("text");
            panic!("{error}");
        };
        let address = listening.trim_start_matches("listening on http://");
        Self {
            process,
            data: data.to_owned(),
            address: address.trim_end_matches("/mcp").to_owned(),
        }
    }

    fn sql(&self, text: &str) -> String {
        let body = format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"run_statement","arguments":{{"sql":"{text}"}}}}}}"#
        );
        let mut stream = TcpStream::connect(&self.address).expect("connects");
        write!(
            stream,
            "POST /mcp HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\
             Content-Type: application/json\r\nAccept: application/json, text/event-stream\r\n\
             Content-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .expect("sent");
        let mut answer = String::new();
        stream.read_to_string(&mut answer).expect("an answer");
        assert!(answer.contains(r#""isError":false"#), "{text}: {answer}");
        answer
    }

    /// A page of `origin` follows the notes. The answer starts with its status.
    fn live(&self, origin: &str) -> impl Iterator<Item = String> + use<> {
        let mut stream = TcpStream::connect(&self.address).expect("connects");
        let timeout = Some(Duration::from_secs(20));
        stream.set_read_timeout(timeout).expect("set");
        write!(
            stream,
            "GET /live?sql=SELECT%20n%20FROM%20a.noted HTTP/1.1\r\nHost: localhost\r\n\
             Origin: {origin}\r\n\r\n"
        )
        .expect("sent");
        let lines = BufReader::new(stream).lines();
        lines.map(|line| line.expect("text in time"))
    }

    fn note(&self, n: u32) {
        self.sql(&format!("INSERT INTO a.noted (n) VALUES ({n})"));
    }

    /// How many notes the log has.
    fn notes(&self) -> usize {
        self.sql("SELECT n FROM a.noted")
            .split("structuredContent")
            .nth(1)
            .expect("rows")
            .matches(r#""n":"#)
            .count()
    }

    fn postgres(&self) -> String {
        let file = fs::read_to_string(self.data.join("pgdata/postmaster.pid"));
        file.expect("runs")
            .lines()
            .next()
            .expect("a pid")
            .to_owned()
    }

    fn signal(&self, signal: &str) {
        kill(signal, &self.process.id().to_string());
    }

    /// Waits for it to end. Returns what it said, too.
    fn end(mut self) -> (ExitStatus, String) {
        let mut error = String::new();
        let mut stderr = self.process.stderr.take().expect("piped");
        stderr.read_to_string(&mut error).expect("text");
        (self.process.wait().expect("ends"), error)
    }

    fn stop(self) {
        self.signal("-TERM");
        let (status, error) = self.end();
        assert!(status.success(), "{status}: {error}");
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

fn kill(signal: &str, pid: &str) {
    let status = Command::new("kill").args([signal, pid]).status();
    assert!(status.expect("runs").success(), "kill {signal} {pid}");
}

fn is_alive(pid: &str) -> bool {
    let status = Command::new("kill")
        .args(["-0", pid])
        .stderr(Stdio::null())
        .status();
    status.expect("runs").success()
}

fn folder() -> TempDir {
    tempfile::tempdir().expect("a folder")
}

#[test]
fn a_restart_keeps_the_log() {
    let folder = folder();
    // Missing folders are made, and a space or a comma means nothing.
    let data = folder.path().join("my data, all of it/switchboard");
    let daemon = Daemon::start(&data);
    daemon.sql(DEFINE);
    daemon.note(1);
    let postgres = daemon.postgres();
    daemon.stop();
    assert!(!is_alive(&postgres));

    let daemon = Daemon::start(&data);
    assert_eq!(daemon.notes(), 1);
    daemon.note(2);
    daemon.signal("-INT");
    assert!(daemon.end().0.success());

    let daemon = Daemon::start(&data);
    assert_eq!(daemon.notes(), 2);
    daemon.stop();
}

#[test]
fn a_killed_server_takes_postgres_with_it_and_loses_nothing() {
    let folder = folder();
    let daemon = Daemon::start(folder.path());
    daemon.sql(DEFINE);
    daemon.note(1);
    let postgres = daemon.postgres();
    daemon.signal("-KILL");
    daemon.end();

    // Without waiting for the Postgres that's still stopping.
    let daemon = Daemon::start(folder.path());
    assert!(!is_alive(&postgres));
    assert_eq!(daemon.notes(), 1);
    daemon.stop();
}

#[test]
fn a_postgres_that_was_left_running_is_stopped() {
    let folder = folder();
    let daemon = Daemon::start(folder.path());
    daemon.sql(DEFINE);
    daemon.note(1);
    let postgres = daemon.postgres();
    // Its watcher goes with the server.
    let watcher = format!("^/bin/sh -c read -r _; kill -INT \"\\$0\" {postgres}$");
    let killed = Command::new("pkill")
        .args(["-KILL", "-f", &watcher])
        .status();
    assert!(killed.expect("runs").success());
    daemon.signal("-KILL");
    daemon.end();
    assert!(is_alive(&postgres));

    let daemon = Daemon::start(folder.path());
    assert!(!is_alive(&postgres));
    assert_eq!(daemon.notes(), 1);
    daemon.stop();
}

#[test]
fn a_pid_file_that_names_another_process_is_stale() {
    let folder = folder();
    let daemon = Daemon::start(folder.path());
    daemon.sql(DEFINE);
    daemon.note(1);
    kill("-KILL", &daemon.postgres());
    let (status, error) = daemon.end();
    assert!(!status.success());
    assert!(error.contains("start Switchboard again"), "{error}");

    // As after a reboot, when the number belongs to someone else.
    let mut other = Command::new("sleep")
        .arg("60")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("runs");
    let file = folder.path().join("pgdata/postmaster.pid");
    let text = fs::read_to_string(&file).expect("left behind");
    let (_, rest) = text.split_once('\n').expect("lines");
    fs::write(&file, format!("{}\n{rest}", other.id())).expect("written");

    let daemon = Daemon::start(folder.path());
    assert_eq!(daemon.notes(), 1);
    daemon.stop();
    assert!(other.try_wait().expect("a child").is_none());
    other.kill().expect("ends");
    other.wait().expect("ends");
}

/// On its own Postgres and on another one, a web page follows the log until the server stops.
#[tokio::test]
async fn an_allowed_page_gets_live_reads() {
    const PAGE: &str = "http://localhost:5173";
    let (own, other) = (folder(), folder());
    let postgres = Postgres::start(other.path()).await.expect("starts");
    let mut on_other = server();
    on_other.args(["--database-url", postgres.url()]);
    for (mut command, folder) in [(command(own.path()), &own), (on_other, &other)] {
        let daemon = Daemon::run(command.args(["--allow-origin", PAGE]), folder.path());
        daemon.sql(DEFINE);
        assert!(
            daemon
                .live("http://localhost:1")
                .next()
                .expect("a status")
                .contains("403")
        );

        let mut rows = daemon.live(PAGE).filter(|line| line.starts_with("data:"));
        assert_eq!(
            rows.next().as_deref(),
            Some(r#"data: {"rows":[],"truncated":false}"#)
        );
        daemon.note(7);
        assert_eq!(
            rows.next().as_deref(),
            Some(r#"data: {"rows":[{"n":7}],"truncated":false}"#)
        );
        // The page is still there, and doesn't keep the server up.
        daemon.stop();
        assert_eq!(rows.next(), None);
    }
    postgres.stop().await.expect("stops");
}

#[test]
fn one_server_has_a_data_directory() {
    let folder = folder();
    let daemon = Daemon::start(folder.path());
    let refusal = refusal(folder.path());
    assert!(refusal.contains("is already running on"), "{refusal}");
    daemon.sql(DEFINE);
    daemon.stop();
}

#[test]
fn a_path_too_long_for_a_socket_works() {
    let folder = folder();
    let data = folder.path().join("deep/".repeat(40));
    let daemon = Daemon::start(&data);
    daemon.sql(DEFINE);
    daemon.note(1);
    daemon.signal("-KILL");
    daemon.end();
    let daemon = Daemon::start(&data);
    assert_eq!(daemon.notes(), 1);
    daemon.stop();
}

#[test]
fn another_major_version_is_refused() {
    let folder = folder();
    let cluster = folder.path().join("pgdata");
    fs::create_dir(&cluster).expect("made");
    fs::write(cluster.join("PG_VERSION"), "16\n").expect("written");
    let refusal = refusal(folder.path());
    assert!(refusal.contains("is from Postgres 16"), "{refusal}");
}
