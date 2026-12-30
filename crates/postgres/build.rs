//! Downloads the pinned Postgres, checks it, and packs the part of it that the server runs.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

use anyhow::{Context, Result, ensure};
use aws_lc_rs::digest::{SHA256, digest};
use flate2::{Compression, read::GzDecoder, write::GzEncoder};

/// A release of <https://github.com/theseus-rs/postgresql-binaries>: Postgres's version, then
/// the build of it.
const VERSION: &str = "17.12.0";

/// Each platform's archive in that release, by its SHA-256.
const ARCHIVES: &[(&str, &str)] = &[
    (
        "aarch64-apple-darwin",
        "2f752033b208f9a6a12ef64a9ee23bf19149cff160841980db1e221bf7d24809",
    ),
    (
        "aarch64-unknown-linux-gnu",
        "9b3ca376cbdecb297711f9b09bfe834ae0f7c231042de58b7cb4bb2c0a526301",
    ),
    (
        "x86_64-apple-darwin",
        "34ba0eca0f15776b4ab9a07b2decc6fb0b1910a57870ad7d7dacb7399b43c9bd",
    ),
    (
        "x86_64-unknown-linux-gnu",
        "af316b6e42266ec0a153bdc9194e0b1b5f12c9ce4f0b13d9a96dfca77d9aaecc",
    ),
];

/// What `postgres`, `initdb` and `pg_ctl` load, on any of the platforms. The archive also has
/// clients, extensions, headers, Python and LLVM.
const LIBRARIES: &[&str] = &[
    "dict_snowball.",
    "libcom_err.",
    "libcrypto.",
    "libgcc_s.",
    "libgssapi_krb5.",
    "libicudata.",
    "libicui18n.",
    "libicuuc.",
    "libk5crypto.",
    "libkeyutils.",
    "libkrb5.",
    "libkrb5support.",
    "liblz4.",
    "liblzma.",
    "libpq.",
    "libssl.",
    "libstdc++.",
    "libxml2.",
    "libz.",
    "libzstd.",
    "plpgsql.",
];

fn main() -> Result<()> {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-env=POSTGRES_VERSION={VERSION}");
    let target = env::var("TARGET")?;
    let known = ARCHIVES.iter().find(|(name, _)| *name == target);
    let (_, sha256) = known.with_context(|| {
        let names: Vec<_> = ARCHIVES.iter().map(|(name, _)| *name).collect();
        format!(
            "there's no Postgres to bundle for {target}, only for {}",
            names.join(", ")
        )
    })?;
    let out = PathBuf::from(env::var("OUT_DIR")?);
    let archive = download(&target, &out.join("download.tar.gz"))?;
    let found: String = digest(&SHA256, &archive)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    ensure!(
        found == *sha256,
        "the Postgres archive's SHA-256 is {found}, not {sha256}"
    );
    pack(&archive, &out.join("postgres.tar.gz"))
}

fn download(target: &str, file: &Path) -> Result<Vec<u8>> {
    let url = format!(
        "https://github.com/theseus-rs/postgresql-binaries/releases/download/{VERSION}/postgresql-{VERSION}-{target}.tar.gz"
    );
    let status = Command::new("curl")
        .args(["--fail", "--silent", "--show-error", "--location"])
        .args(["--retry", "3", "--output"])
        .arg(file)
        .arg(&url)
        .status()
        .context("couldn't run curl, which downloads Postgres")?;
    ensure!(status.success(), "couldn't download {url}");
    let archive = fs::read(file)?;
    fs::remove_file(file)?;
    Ok(archive)
}

fn pack(archive: &[u8], file: &Path) -> Result<()> {
    let mut packed =
        tar::Builder::new(GzEncoder::new(fs::File::create(file)?, Compression::best()));
    let mut archive = tar::Archive::new(GzDecoder::new(archive));
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = without_top(&entry.path()?);
        let kind = entry.header().entry_type();
        if !is_needed(&path) || kind.is_dir() {
            continue;
        }
        let mut header = entry.header().clone();
        match entry.link_name()? {
            Some(target) if kind.is_symlink() => packed.append_link(&mut header, &path, target)?,
            Some(target) => packed.append_link(&mut header, &path, without_top(&target))?,
            None => packed.append_data(&mut header, &path, &mut entry)?,
        }
    }
    packed.into_inner()?.finish()?;
    Ok(())
}

/// Everything is under a folder named after the release.
fn without_top(path: &Path) -> PathBuf {
    path.components().skip(1).collect()
}

fn is_needed(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    match path.parent().and_then(Path::to_str) {
        Some("bin") => ["initdb", "pg_ctl", "postgres"].contains(&name),
        Some("lib") => {
            LIBRARIES.iter().any(|library| name.starts_with(library)) && !name.ends_with(".a")
        }
        // The licenses.
        Some("") => ["COPYRIGHT", "LICENSE"].contains(&name),
        Some("share/extension") => name.starts_with("plpgsql"),
        _ => path.starts_with("share") || path.starts_with("dependency-notices"),
    }
}
