//! The Postgres that comes with Switchboard. [`Postgres::start`] runs it as a child process on a
//! data directory that one process at a time owns:
//!
//! - `lock`: held for as long as the owner runs
//! - `pgsql/`: the bundled Postgres, unpacked
//! - `pgdata/`: Postgres's own data directory
//! - `password`: for the TCP connections of [`Address::Loopback`]
//! - `postgres.log`: what Postgres says

use std::fmt::{self, Write as _};
use std::fs::{self, DirBuilder, File, OpenOptions, TryLockError};
use std::io::{self, Read, Seek, SeekFrom, Write as _};
use std::net::{Ipv4Addr, TcpListener};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Error, Result, anyhow, bail, ensure};
use flate2::read::GzDecoder;
use rustix::process::{Pid, Signal, geteuid, kill_process};
use tokio::net::{TcpStream, UnixStream};
use tokio::process::{Child, ChildStdin, Command};

/// Packed by build.rs.
const ARCHIVE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/postgres.tar.gz"));

/// Which build of Postgres [`ARCHIVE`] is.
const VERSION: &str = env!("POSTGRES_VERSION");

/// Names the socket. Nothing listens on this port.
const SOCKET_PORT: u16 = 5432;

/// How often to look whether Postgres is ready.
const POLL: Duration = Duration::from_millis(20);

/// A running Postgres. If its owner goes away without [`Postgres::stop`], however that happens,
/// it stops by itself.
pub struct Postgres {
    data: DataDirectory,
    url: String,
    child: Child,
    /// Where its log was when it started.
    logged: u64,
    /// Closes with this process, which tells [`watch`]'s shell to stop Postgres.
    _alive: ChildStdin,
}

/// Another process owns the data directory.
#[derive(Debug)]
pub struct InUse(PathBuf);

impl fmt::Display for InUse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Switchboard is already running on {}: stop it, or use another data directory",
            self.0.display()
        )
    }
}

impl std::error::Error for InUse {}

impl Postgres {
    /// Starts Postgres on the data directory at `path`, which is created if it's missing, and
    /// waits until it takes connections. Fails with [`InUse`] if another process owns it.
    pub async fn start(path: &Path) -> Result<Self> {
        ensure!(
            !geteuid().is_root(),
            "Postgres won't run as root, so neither will Switchboard: run it as another user \
             (in a container, set one with `USER`)"
        );
        let data = DataDirectory::open(path)?;
        data.check_version()?;
        data.unpack().context("couldn't unpack Postgres")?;
        if !data.cluster().exists() {
            data.create_cluster().await?;
        }
        data.stop_orphan().await?;

        let address = data.address()?;
        let mut log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(data.log())?;
        let logged = log.seek(SeekFrom::End(0))?;
        let child = data
            .command("postgres")
            .arg("-D")
            .arg(data.cluster())
            .args(address.settings(&data)?)
            // One line for each start and stop, and one for each crash.
            .args(["-c", "log_min_messages=log", "-c", "log_checkpoints=off"])
            .stdout(log.try_clone()?)
            .stderr(log)
            // Ctrl-C is for the owner, which stops Postgres last.
            .process_group(0)
            .spawn()
            .context("couldn't run Postgres")?;
        let pid = child.id().expect("not waited for yet");
        let mut postgres = Self {
            url: address.url(&data)?,
            _alive: watch(pid)?,
            data,
            child,
            logged,
        };
        // Recovery after a crash takes as long as it takes.
        while !postgres.is_ready(pid) {
            tokio::select! {
                error = postgres.exited() => return Err(error.context("Postgres didn't start")),
                () = tokio::time::sleep(POLL) => {}
            }
        }
        Ok(postgres)
    }

    /// Where to connect, as a superuser.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Waits for Postgres to stop by itself, and says how it did.
    pub async fn exited(&mut self) -> Error {
        let status = match self.child.wait().await {
            Ok(status) => status.to_string(),
            Err(error) => error.to_string(),
        };
        let log = self.data.log();
        let said = log_since(&log, self.logged).unwrap_or_default();
        anyhow!(
            "Postgres stopped ({status}). From {}:\n{said}",
            log.display()
        )
    }

    /// Ends every connection and stops Postgres, with everything on disk.
    pub async fn stop(mut self) -> Result<()> {
        // It has no id once it's gone.
        if let Some(pid) = self.child.id() {
            signal(pid, Signal::INT)?;
            let status = self.child.wait().await?;
            ensure!(status.success(), "Postgres didn't stop cleanly ({status})");
        }
        Ok(())
    }

    fn is_ready(&self, pid: u32) -> bool {
        let file = PidFile::read(&self.data.cluster());
        file.is_some_and(|file| file.pid() == pid.to_string() && file.line(8) == "ready")
    }
}

/// Stops the Postgres at `pid` when this process ends, even if it's killed: the kernel then closes
/// its end of the pipe that the shell reads.
fn watch(pid: u32) -> Result<ChildStdin> {
    let mut shell = Command::new("/bin/sh")
        .args(["-c", "read -r _; kill -INT \"$0\"", &pid.to_string()])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .context("couldn't run /bin/sh")?;
    Ok(shell.stdin.take().expect("piped"))
}

fn signal(pid: u32, signal: Signal) -> Result<()> {
    let pid = Pid::from_raw(pid.try_into()?).context("not a process")?;
    Ok(kill_process(pid, signal)?)
}

/// The last lines of a log, but none from before `start`.
fn log_since(path: &Path, start: u64) -> io::Result<String> {
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(start))?;
    let mut text = Vec::new();
    file.read_to_end(&mut text)?;
    let text = String::from_utf8_lossy(&text);
    let lines: Vec<&str> = text.lines().collect();
    Ok(lines[lines.len().saturating_sub(10)..].join("\n"))
}

struct DataDirectory {
    path: PathBuf,
    /// The kernel lets go of it when this process ends.
    _lock: File,
}

impl DataDirectory {
    fn open(path: &Path) -> Result<Self> {
        let mut directory = DirBuilder::new();
        directory.recursive(true).mode(0o700);
        let created = directory.create(path);
        created.with_context(|| format!("couldn't create {}", path.display()))?;
        let path = path.canonicalize()?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path.join("lock"))
            .with_context(|| format!("couldn't write to {}", path.display()))?;
        match lock.try_lock() {
            Ok(()) => Ok(Self { path, _lock: lock }),
            Err(TryLockError::WouldBlock) => bail!(InUse(path)),
            Err(TryLockError::Error(error)) => Err(error).context("couldn't lock it"),
        }
    }

    fn cluster(&self) -> PathBuf {
        self.path.join("pgdata")
    }

    fn log(&self) -> PathBuf {
        self.path.join("postgres.log")
    }

    fn password(&self) -> PathBuf {
        self.path.join("password")
    }

    /// Postgres only reads the files of its own major version.
    fn check_version(&self) -> Result<()> {
        let Ok(found) = fs::read_to_string(self.cluster().join("PG_VERSION")) else {
            return Ok(());
        };
        let (found, ours) = (
            found.trim(),
            VERSION.split('.').next().expect("a major version"),
        );
        ensure!(
            found == ours,
            "the data in {} is from Postgres {found}, and this Switchboard comes with Postgres \
             {ours}: go on with the Switchboard that made it, or start a new log in another data \
             directory",
            self.path.display()
        );
        Ok(())
    }

    /// Unpacks Postgres, unless this version is there already.
    fn unpack(&self) -> Result<()> {
        let (programs, unpacked) = (self.path.join("pgsql"), self.path.join("pgsql.new"));
        let version = "VERSION";
        if fs::read_to_string(programs.join(version)).is_ok_and(|found| found == VERSION) {
            return Ok(());
        }
        remove(&unpacked)?;
        tar::Archive::new(GzDecoder::new(ARCHIVE)).unpack(&unpacked)?;
        fs::write(unpacked.join(version), VERSION)?;
        remove(&programs)?;
        Ok(fs::rename(unpacked, programs)?)
    }

    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(self.path.join("pgsql/bin").join(program));
        // Not the settings of a Postgres that's installed. Its messages are what we read.
        command.env_clear().env("LC_ALL", "C").stdin(Stdio::null());
        command
    }

    async fn create_cluster(&self) -> Result<()> {
        // It only gets its name once it's complete.
        let cluster = self.path.join("pgdata.new");
        remove(&cluster)?;
        let mut password = [0; 16];
        File::open("/dev/urandom")?.read_exact(&mut password)?;
        let password = password.iter().fold(String::new(), |mut text, byte| {
            write!(text, "{byte:02x}").expect("written");
            text
        });
        remove(&self.password())?;
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(self.password())?
            .write_all(password.as_bytes())?;
        let output = self
            .command("initdb")
            .arg("-D")
            .arg(&cluster)
            .arg("--pwfile")
            .arg(self.password())
            .args(["--username=postgres", "--encoding=UTF8"])
            // Only this user can reach the socket.
            .args(["--auth-local=trust", "--auth-host=scram-sha-256"])
            // Postgres's own rules for text, which are the same on every system.
            .args(["--locale=C", "--locale-provider=builtin"])
            .arg("--builtin-locale=C.UTF-8")
            .kill_on_drop(true)
            .output()
            .await
            .context("couldn't run initdb")?;
        ensure!(
            output.status.success(),
            "couldn't create the database: {}",
            String::from_utf8_lossy(&output.stderr).trim_end()
        );
        Ok(fs::rename(cluster, self.cluster())?)
    }

    /// Stops a Postgres that outlived its owner.
    async fn stop_orphan(&self) -> Result<()> {
        let Some(file) = PidFile::read(&self.cluster()) else {
            return Ok(());
        };
        if !file.answers().await {
            // It's gone, but another process may have its number now, and Postgres would take
            // that one for itself. It never takes the process that starts it for itself.
            let owner = std::process::id().to_string();
            return Ok(file.replace_pid(&owner)?);
        }
        let output = self
            .command("pg_ctl")
            .args(["stop", "--silent", "--mode=fast", "--timeout=300", "-D"])
            .arg(self.cluster())
            .output()
            .await
            .context("couldn't run pg_ctl")?;
        // It may have been stopping already, and be gone by now.
        ensure!(
            output.status.success() || !file.answers().await,
            "couldn't stop the Postgres that an earlier Switchboard left running: {}",
            String::from_utf8_lossy(&output.stderr).trim_end()
        );
        Ok(())
    }

    fn address(&self) -> Result<Address> {
        // As long as the socket's own name, because a path can be too long for one. Some
        // filesystems, such as folders shared with a container, have no sockets at all.
        let probe = self.path.join(".s.PGSQL.test");
        remove(&probe)?;
        if UnixListener::bind(&probe).is_ok() {
            remove(&probe)?;
            return Ok(Address::Socket);
        }
        let free = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        Ok(Address::Loopback(free.local_addr()?.port()))
    }
}

/// Where Postgres listens.
enum Address {
    /// On a socket in the data directory.
    Socket,
    /// On a port of 127.0.0.1 and with a password, where sockets don't work.
    Loopback(u16),
}

impl Address {
    /// The options that make Postgres listen there and nowhere else.
    fn settings(&self, data: &DataDirectory) -> Result<Vec<String>> {
        let (port, sockets, addresses) = match self {
            Self::Socket => {
                let path = data.path.to_str().context("the path isn't UTF-8")?;
                // A list, so a path with a comma needs the quotes.
                let quoted = format!("\"{}\"", path.replace('"', "\"\""));
                (SOCKET_PORT, quoted, "")
            }
            Self::Loopback(port) => (*port, String::new(), "127.0.0.1"),
        };
        Ok(vec![
            "-c".to_owned(),
            format!("port={port}"),
            "-c".to_owned(),
            format!("unix_socket_directories={sockets}"),
            "-c".to_owned(),
            "unix_socket_permissions=0700".to_owned(),
            "-c".to_owned(),
            format!("listen_addresses={addresses}"),
        ])
    }

    fn url(&self, data: &DataDirectory) -> Result<String> {
        Ok(match self {
            Self::Socket => {
                let mut url = "postgresql://postgres@".to_owned();
                for byte in data.path.as_os_str().as_bytes() {
                    write!(url, "%{byte:02X}")?;
                }
                url + &format!(":{SOCKET_PORT}/postgres")
            }
            Self::Loopback(port) => {
                let password = fs::read_to_string(data.password())?;
                format!("postgresql://postgres:{password}@127.0.0.1:{port}/postgres")
            }
        })
    }
}

/// `postmaster.pid`, where a running Postgres says what it is. Its lines are part of Postgres:
/// `pg_ctl` reads them too.
struct PidFile {
    path: PathBuf,
    text: String,
}

impl PidFile {
    fn read(cluster: &Path) -> Option<Self> {
        let path = cluster.join("postmaster.pid");
        let text = fs::read_to_string(&path).ok()?;
        Some(Self { path, text })
    }

    /// A line, counting from 1.
    fn line(&self, number: usize) -> &str {
        self.text.lines().nth(number - 1).unwrap_or_default().trim()
    }

    fn pid(&self) -> &str {
        self.line(1)
    }

    /// Whether the Postgres it's about is there.
    async fn answers(&self) -> bool {
        let (port, sockets) = (self.line(4), self.line(5));
        if sockets.is_empty() {
            let Ok(port) = port.parse::<u16>() else {
                return false;
            };
            return TcpStream::connect((Ipv4Addr::LOCALHOST, port))
                .await
                .is_ok();
        }
        let socket = Path::new(sockets).join(format!(".s.PGSQL.{port}"));
        UnixStream::connect(socket).await.is_ok()
    }

    fn replace_pid(&self, pid: &str) -> io::Result<()> {
        let rest = self.text.split_once('\n').map_or("", |(_, rest)| rest);
        fs::write(&self.path, format!("{pid}\n{rest}"))
    }
}

/// Removes a file, or a folder with everything in it, if it's there.
fn remove(path: &Path) -> io::Result<()> {
    let removed = if path.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    removed.or_else(|error| match error.kind() {
        io::ErrorKind::NotFound => Ok(()),
        _ => Err(error),
    })
}
