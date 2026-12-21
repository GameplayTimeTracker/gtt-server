//! The server's settings, read from environment variables ([cloud.md § Configuration]).
//!
//! | Variable                                  | Default               | Meaning                                    |
//! |-------------------------------------------|-----------------------|--------------------------------------------|
//! | `GTT_BIND`                                | `0.0.0.0:8080`        | Address and port to listen on              |
//! | `GTT_DATABASE_URL` or `_FILE`             | required              | Postgres connection URL                    |
//! | `GTT_PUBLIC_URL`                          | unset                 | The public http(s) origin                  |
//! | `GTT_TRUSTED_PROXIES`                     | empty                 | Proxy IPs or CIDRs, comma-separated        |
//! | `GTT_DB_MAX_CONNECTIONS`                  | `10`                  | Size of the connection pool                |
//! | `GTT_MAX_CONNECTIONS`                     | `1024`                | HTTP connections open at once              |
//! | `GTT_HASH_CONCURRENCY`                    | available parallelism | Password hashes that may run at once       |
//! | `GTT_BOOTSTRAP_ADMIN_EMAIL`               | unset                 | Env bootstrap of the first admin           |
//! | `GTT_BOOTSTRAP_ADMIN_USERNAME`            | `admin`               | Username of the env bootstrap admin        |
//! | `GTT_BOOTSTRAP_ADMIN_PASSWORD` or `_FILE` | unset                 | Password of the env bootstrap admin        |
//! | `GTT_SGDB_API_KEY` or `_FILE`             | unset                 | Turns on the SGDB proxy (ADR 0046)         |
//! | `GTT_DATA_DIR`                            | required              | The data volume, an absolute path (0061)   |
//! | `GTT_DEFAULT_QUOTA_BYTES`                 | 10 GiB                | Storage quota of a new user (ADR 0064)     |
//! | `GTT_MAX_BLOB_BYTES`                      | 4 GiB                 | The largest single blob (ADR 0061)         |
//! | `GTT_MIN_FREE_BYTES`                      | 2 GiB                 | Free space below which uploads stop (0061) |
//! | `GTT_TRASH_RETENTION_DAYS`                | `30`                  | Days in the trash before the purge (0062)  |
//! | `GTT_SGDB_CACHE_MAX_BYTES`                | 2 GiB                 | The SGDB image cache's cap (ADR 0084)      |
//!
//! Rules:
//! - An empty value counts as unset.
//! - A secret given both plainly and as `_FILE` is an error. A `_FILE` value loses one trailing `\n` or `\r\n`.
//! - An invalid value is a [`ConfigError`] that names the variable. Errors and `Debug` output never contain a secret.
//!
//! [`Config::from_lookup`] reads from any source, so the tests do not touch the process environment. [`bind_from_env`]
//! reads `GTT_BIND` alone, for the healthcheck, and [`database_from_env`] the database URL alone, for
//! `reset-password`: neither needs `GTT_DATA_DIR`. Byte sizes are whole numbers of bytes, at most 2^53 - 1, so the web
//! UI's `number` holds them exactly ([ADR 0059]).
//!
//! [ADR 0059]: ../../../docs/decisions/0059-save-sync-wire-types-their-release-and-the-save-storage-flag.md
//!
//! [cloud.md § Configuration]: ../../../docs/architecture/cloud.md#configuration

use std::{
    env, fmt, fs, io,
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4},
    num::NonZeroUsize,
    path::{Path, PathBuf},
    str::FromStr,
};

use ipnet::IpNet;
use sqlx::postgres::PgConnectOptions;
use thiserror::Error;
use url::Url;

pub const DEFAULT_BIND: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 8080));
pub const DEFAULT_DB_MAX_CONNECTIONS: u32 = 10;
pub const DEFAULT_MAX_CONNECTIONS: usize = 1024;
pub const DEFAULT_BOOTSTRAP_USERNAME: &str = "admin";
const GIB: u64 = 1024 * 1024 * 1024;
/// The largest byte size any setting takes: 2^53 - 1, the largest integer a JavaScript `number` holds exactly.
pub const MAX_SAFE_BYTES: u64 = (1 << 53) - 1;
pub const DEFAULT_QUOTA_BYTES: u64 = 10 * GIB;
pub const DEFAULT_MAX_BLOB_BYTES: u64 = 4 * GIB;
/// The smallest `GTT_MAX_BLOB_BYTES`: 1 MiB.
pub const MIN_MAX_BLOB_BYTES: u64 = 1024 * 1024;
pub const DEFAULT_MIN_FREE_BYTES: u64 = 2 * GIB;
pub const DEFAULT_TRASH_RETENTION_DAYS: u32 = 30;
/// The largest `GTT_TRASH_RETENTION_DAYS`: about 10 years.
pub const MAX_TRASH_RETENTION_DAYS: u32 = 3650;
pub const DEFAULT_SGDB_CACHE_MAX_BYTES: u64 = 2 * GIB;
/// The smallest `GTT_SGDB_CACHE_MAX_BYTES`: 16 MiB.
pub const MIN_SGDB_CACHE_MAX_BYTES: u64 = 16 * 1024 * 1024;

const BIND: &str = "GTT_BIND";
const DATABASE_URL: &str = "GTT_DATABASE_URL";
const DATABASE_URL_FILE: &str = "GTT_DATABASE_URL_FILE";
const PUBLIC_URL: &str = "GTT_PUBLIC_URL";
const TRUSTED_PROXIES: &str = "GTT_TRUSTED_PROXIES";
const DB_MAX_CONNECTIONS: &str = "GTT_DB_MAX_CONNECTIONS";
const MAX_CONNECTIONS: &str = "GTT_MAX_CONNECTIONS";
const HASH_CONCURRENCY: &str = "GTT_HASH_CONCURRENCY";
const BOOTSTRAP_EMAIL: &str = "GTT_BOOTSTRAP_ADMIN_EMAIL";
const BOOTSTRAP_USERNAME: &str = "GTT_BOOTSTRAP_ADMIN_USERNAME";
const BOOTSTRAP_PASSWORD: &str = "GTT_BOOTSTRAP_ADMIN_PASSWORD";
const BOOTSTRAP_PASSWORD_FILE: &str = "GTT_BOOTSTRAP_ADMIN_PASSWORD_FILE";
const SGDB_API_KEY: &str = "GTT_SGDB_API_KEY";
const SGDB_API_KEY_FILE: &str = "GTT_SGDB_API_KEY_FILE";
const DATA_DIR: &str = "GTT_DATA_DIR";
const DEFAULT_QUOTA: &str = "GTT_DEFAULT_QUOTA_BYTES";
const MAX_BLOB: &str = "GTT_MAX_BLOB_BYTES";
const MIN_FREE: &str = "GTT_MIN_FREE_BYTES";
const TRASH_RETENTION_DAYS: &str = "GTT_TRASH_RETENTION_DAYS";
const SGDB_CACHE_MAX: &str = "GTT_SGDB_CACHE_MAX_BYTES";
/// The longest SGDB API key accepted, as on the desktop.
pub const SGDB_API_KEY_MAX_CHARS: usize = 128;

/// The validated settings.
#[derive(Debug, Clone)]
pub struct Config {
    pub bind: SocketAddr,
    /// From `GTT_DATABASE_URL`. Redacted, because the URL usually holds the password.
    pub database: Redacted<PgConnectOptions>,
    pub public_url: Option<PublicOrigin>,
    /// Used from the trusted proxy handling ([ADR 0039]).
    ///
    /// [ADR 0039]: ../../../docs/decisions/0039-http-hardening-headers-limits-proxies-rate-limits.md
    pub trusted_proxies: Vec<IpNet>,
    pub db_max_connections: u32,
    /// The most HTTP connections open at once ([`crate::server`]); a new one waits until a slot frees.
    pub max_connections: NonZeroUsize,
    pub hash_concurrency: NonZeroUsize,
    /// Set when `GTT_BOOTSTRAP_ADMIN_EMAIL` and the password are set. The bootstrap uses it only while no user exists
    /// ([ADR 0037]). The email, username and password rules are checked there, not here.
    ///
    /// [ADR 0037]: ../../../docs/decisions/0037-accounts-passwords-bootstrap-registration-invites.md
    pub bootstrap_admin: Option<BootstrapAdmin>,
    /// The admin's SteamGridDB API key: 1 to 128 ASCII letters and digits. Set, it turns on the SGDB proxy
    /// ([ADR 0046]). Redacted: it is a secret.
    ///
    /// [ADR 0046]: ../../../docs/decisions/0046-sgdb-proxy-search-and-game-lookup-in-m6.md
    pub sgdb_api_key: Option<Redacted<String>>,
    /// The data volume: `blobs/` and `tmp/uploads/` live under it ([ADR 0061]). An absolute path; whether it exists
    /// and is writable is checked when the blob store opens ([`crate::storage::LocalBlobStore::open`]).
    ///
    /// [ADR 0061]: ../../../docs/decisions/0061-uploads-the-blob-store-and-quotas.md
    pub data_dir: PathBuf,
    /// The storage quota every new user gets, in bytes ([ADR 0064]).
    ///
    /// [ADR 0064]: ../../../docs/decisions/0064-admin-storage-quotas-and-save-access.md
    pub default_quota_bytes: u64,
    /// The largest declared size of an upload, in bytes; more is `422 uploads.blob_too_large`.
    pub max_blob_bytes: u64,
    /// New uploads are refused with `503 storage.disk_full` when the data volume has less free space than this.
    pub min_free_bytes: u64,
    /// Days a snapshot stays in the trash before the purge job deletes it ([ADR 0062]).
    ///
    /// [ADR 0062]: ../../../docs/decisions/0062-snapshots-retention-trash-and-blob-gc.md
    pub trash_retention_days: u32,
    /// The SGDB image cache's cap in bytes: past it, the least recently used images are evicted down to 90 %
    /// ([ADR 0084]).
    ///
    /// [ADR 0084]: ../../../docs/decisions/0084-sgdb-asset-and-image-routes-the-image-cache-and-the-admin-status.md
    pub sgdb_cache_max_bytes: u64,
}

/// The first admin, from the environment.
#[derive(Debug, Clone)]
pub struct BootstrapAdmin {
    pub email: String,
    pub username: String,
    pub password: Redacted<String>,
}

/// The origin of `GTT_PUBLIC_URL`: `<scheme>://<host>[:<port>]`, with no path, query or user info. The host is
/// lower-cased (and in punycode), and a default port is left out, so it compares equal to a browser's `Origin`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicOrigin(String);

impl PublicOrigin {
    /// Parses an http(s) URL with no path, query or user info, as `GTT_PUBLIC_URL` is parsed.
    pub fn parse(value: &str) -> Result<Self, ConfigError> {
        parse_public_url(value)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for PublicOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A value that `Debug` never shows. Get it with [`Redacted::expose`].
#[derive(Clone)]
pub struct Redacted<T>(T);

impl<T> Redacted<T> {
    pub fn new(value: T) -> Self {
        Self(value)
    }

    pub fn expose(&self) -> &T {
        &self.0
    }
}

impl<T> fmt::Debug for Redacted<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

/// Why the config is not valid. The messages name the variable and never contain a secret.
#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("{0} is required")]
    Missing(&'static str),
    #[error("{0} is not valid Unicode")]
    NotUnicode(&'static str),
    #[error("set {plain} or {file}, not both")]
    PlainAndFile {
        plain: &'static str,
        file: &'static str,
    },
    #[error("{name}: cannot read {path}: {source}")]
    ReadFile {
        name: &'static str,
        path: PathBuf,
        source: io::Error,
    },
    #[error("{name}: {reason}")]
    Invalid { name: &'static str, reason: String },
}

fn invalid(name: &'static str, reason: impl Into<String>) -> ConfigError {
    ConfigError::Invalid {
        name,
        reason: reason.into(),
    }
}

impl Config {
    /// Reads the process environment and the `_FILE` files it names.
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(env_var, |path| fs::read_to_string(path))
    }

    /// Reads the variables through `var` and the `_FILE` files through `read_file`.
    pub fn from_lookup(
        var: impl Fn(&'static str) -> Result<Option<String>, ConfigError>,
        read_file: impl Fn(&Path) -> io::Result<String>,
    ) -> Result<Self, ConfigError> {
        let source = Source { var, read_file };

        let bind = source.bind()?;

        let database = source
            .secret(DATABASE_URL, DATABASE_URL_FILE)?
            .ok_or(ConfigError::Missing(DATABASE_URL))
            .and_then(|url| parse_database_url(&url))?;

        let public_url = source
            .get(PUBLIC_URL)?
            .map(|value| parse_public_url(&value))
            .transpose()?;

        let trusted_proxies = source
            .get(TRUSTED_PROXIES)?
            .map(|value| parse_trusted_proxies(&value))
            .transpose()?
            .unwrap_or_default();

        let db_max_connections = match source.get(DB_MAX_CONNECTIONS)? {
            None => DEFAULT_DB_MAX_CONNECTIONS,
            Some(value) => value
                .parse::<u32>()
                .ok()
                .filter(|&n| n > 0)
                .ok_or_else(|| {
                    invalid(
                        DB_MAX_CONNECTIONS,
                        format!("`{value}` is not a whole number above 0"),
                    )
                })?,
        };

        let max_connections = match source.get(MAX_CONNECTIONS)? {
            None => NonZeroUsize::new(DEFAULT_MAX_CONNECTIONS).expect("the default is not zero"),
            Some(value) => value.parse::<NonZeroUsize>().map_err(|_| {
                invalid(
                    MAX_CONNECTIONS,
                    format!("`{value}` is not a whole number above 0"),
                )
            })?,
        };

        let hash_concurrency = match source.get(HASH_CONCURRENCY)? {
            None => std::thread::available_parallelism().unwrap_or(NonZeroUsize::MIN),
            Some(value) => value.parse::<NonZeroUsize>().map_err(|_| {
                invalid(
                    HASH_CONCURRENCY,
                    format!("`{value}` is not a whole number above 0"),
                )
            })?,
        };

        let bootstrap_admin = parse_bootstrap(&source)?;

        let sgdb_api_key = source
            .secret(SGDB_API_KEY, SGDB_API_KEY_FILE)?
            .map(|key| parse_sgdb_api_key(key).map(Redacted))
            .transpose()?;

        let data_dir = parse_data_dir(source.get(DATA_DIR)?)?;
        let default_quota_bytes =
            source.number(DEFAULT_QUOTA, DEFAULT_QUOTA_BYTES, 0..=MAX_SAFE_BYTES)?;
        let max_blob_bytes = source.number(
            MAX_BLOB,
            DEFAULT_MAX_BLOB_BYTES,
            MIN_MAX_BLOB_BYTES..=MAX_SAFE_BYTES,
        )?;
        let min_free_bytes = source.number(MIN_FREE, DEFAULT_MIN_FREE_BYTES, 0..=MAX_SAFE_BYTES)?;
        let trash_retention_days = source.number(
            TRASH_RETENTION_DAYS,
            DEFAULT_TRASH_RETENTION_DAYS,
            1..=MAX_TRASH_RETENTION_DAYS,
        )?;
        let sgdb_cache_max_bytes = source.number(
            SGDB_CACHE_MAX,
            DEFAULT_SGDB_CACHE_MAX_BYTES,
            MIN_SGDB_CACHE_MAX_BYTES..=MAX_SAFE_BYTES,
        )?;

        Ok(Self {
            bind,
            database: Redacted(database),
            public_url,
            trusted_proxies,
            db_max_connections,
            max_connections,
            hash_concurrency,
            bootstrap_admin,
            sgdb_api_key,
            data_dir,
            default_quota_bytes,
            max_blob_bytes,
            min_free_bytes,
            trash_retention_days,
            sgdb_cache_max_bytes,
        })
    }
}

/// `GTT_DATA_DIR`: required, and an absolute path, so the folder does not depend on the working directory.
fn parse_data_dir(value: Option<String>) -> Result<PathBuf, ConfigError> {
    let Some(value) = value else {
        return Err(invalid(
            DATA_DIR,
            "is required to serve: set it to the absolute path of the data volume, such as /data (the image sets \
             /data)",
        ));
    };
    let path = PathBuf::from(&value);
    if !path.is_absolute() {
        return Err(invalid(
            DATA_DIR,
            format!("`{value}` is not an absolute path; give one such as /data"),
        ));
    }
    Ok(path)
}

/// 1 to 128 ASCII letters and digits. The error names the variable, never the value.
fn parse_sgdb_api_key(key: String) -> Result<String, ConfigError> {
    let valid = (1..=SGDB_API_KEY_MAX_CHARS).contains(&key.len())
        && key.bytes().all(|b| b.is_ascii_alphanumeric());
    if valid {
        Ok(key)
    } else {
        Err(invalid(
            SGDB_API_KEY,
            "must be 1 to 128 ASCII letters and digits",
        ))
    }
}

/// Reads only `GTT_BIND` from the process environment. The healthcheck uses it: it must work with no database URL,
/// and a broken `GTT_DATABASE_URL_FILE` is not its business.
pub fn bind_from_env() -> Result<SocketAddr, ConfigError> {
    Source {
        var: env_var,
        read_file: |path: &Path| fs::read_to_string(path),
    }
    .bind()
}

/// Reads only `GTT_DATABASE_URL` or `GTT_DATABASE_URL_FILE` from the process environment, with the rules of
/// [`Config::from_env`]. The `reset-password` command uses it: no other setting matters there.
pub fn database_from_env() -> Result<PgConnectOptions, ConfigError> {
    database_from_lookup(env_var, |path| fs::read_to_string(path))
}

/// [`database_from_env`] from any source.
pub fn database_from_lookup(
    var: impl Fn(&'static str) -> Result<Option<String>, ConfigError>,
    read_file: impl Fn(&Path) -> io::Result<String>,
) -> Result<PgConnectOptions, ConfigError> {
    Source { var, read_file }
        .secret(DATABASE_URL, DATABASE_URL_FILE)?
        .ok_or(ConfigError::Missing(DATABASE_URL))
        .and_then(|url| parse_database_url(&url))
}

fn env_var(name: &'static str) -> Result<Option<String>, ConfigError> {
    match env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(env::VarError::NotUnicode(_)) => Err(ConfigError::NotUnicode(name)),
    }
}

struct Source<V, R> {
    var: V,
    read_file: R,
}

impl<V, R> Source<V, R>
where
    V: Fn(&'static str) -> Result<Option<String>, ConfigError>,
    R: Fn(&Path) -> io::Result<String>,
{
    /// The value of `name`. Empty counts as unset.
    fn get(&self, name: &'static str) -> Result<Option<String>, ConfigError> {
        Ok((self.var)(name)?.filter(|value| !value.is_empty()))
    }

    /// `GTT_BIND`, or the default.
    fn bind(&self) -> Result<SocketAddr, ConfigError> {
        match self.get(BIND)? {
            None => Ok(DEFAULT_BIND),
            Some(value) => value.parse().map_err(|_| {
                invalid(
                    BIND,
                    format!("`{value}` is not an IP address and port, such as {DEFAULT_BIND}"),
                )
            }),
        }
    }

    /// A whole number in `range`, or `default` when unset.
    fn number<T>(
        &self,
        name: &'static str,
        default: T,
        range: std::ops::RangeInclusive<T>,
    ) -> Result<T, ConfigError>
    where
        T: FromStr + PartialOrd + fmt::Display,
    {
        match self.get(name)? {
            None => Ok(default),
            Some(value) => value
                .parse::<T>()
                .ok()
                .filter(|n| range.contains(n))
                .ok_or_else(|| {
                    invalid(
                        name,
                        format!(
                            "`{value}` is not a whole number from {} to {}",
                            range.start(),
                            range.end()
                        ),
                    )
                }),
        }
    }

    /// A secret, from `plain` or from the file that `file` names. Never both.
    fn secret(
        &self,
        plain: &'static str,
        file: &'static str,
    ) -> Result<Option<String>, ConfigError> {
        match (self.get(plain)?, self.get(file)?) {
            (Some(_), Some(_)) => Err(ConfigError::PlainAndFile { plain, file }),
            (Some(value), None) => Ok(Some(value)),
            (None, Some(path)) => {
                let path = PathBuf::from(path);
                let content = (self.read_file)(&path).map_err(|source| ConfigError::ReadFile {
                    name: file,
                    path: path.clone(),
                    source,
                })?;
                let value = strip_one_newline(content);
                if value.is_empty() {
                    return Err(invalid(file, format!("{} is empty", path.display())));
                }
                Ok(Some(value))
            }
            (None, None) => Ok(None),
        }
    }
}

/// Removes one trailing `\n` or `\r\n`, which editors and `echo` add. Other whitespace stays: it may be part of a
/// password.
fn strip_one_newline(mut value: String) -> String {
    if value.ends_with("\r\n") {
        value.truncate(value.len() - 2);
    } else if value.ends_with('\n') {
        value.truncate(value.len() - 1);
    }
    value
}

/// Parses a `postgres://` or `postgresql://` URL. The error never repeats the URL or the parser's message, which can
/// quote parts of it.
fn parse_database_url(value: &str) -> Result<PgConnectOptions, ConfigError> {
    let not_valid = || {
        invalid(
            DATABASE_URL,
            "not a valid Postgres URL, such as postgres://user:password@host:5432/database",
        )
    };
    let url = Url::parse(value).map_err(|_| not_valid())?;
    if !matches!(url.scheme(), "postgres" | "postgresql") {
        return Err(not_valid());
    }
    PgConnectOptions::from_str(value).map_err(|_| not_valid())
}

fn parse_public_url(value: &str) -> Result<PublicOrigin, ConfigError> {
    let not_origin = |why: &str| {
        invalid(
            PUBLIC_URL,
            format!("`{value}` {why}; give an origin such as https://gtt.example.com"),
        )
    };
    let url = Url::parse(value).map_err(|_| not_origin("is not a URL"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(not_origin("is not an http or https URL"));
    }
    if url.host().is_none() {
        return Err(not_origin("has no host"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(not_origin("has a user name or password"));
    }
    if url.path() != "/" || url.query().is_some() || url.fragment().is_some() {
        return Err(not_origin("has a path, query or fragment"));
    }
    Ok(PublicOrigin(url.origin().ascii_serialization()))
}

/// Parses a comma-separated list of IPs and CIDRs. Empty entries are skipped. A CIDR with host bits set
/// (`10.0.0.1/8`) is refused: it is ambiguous, and a typo in it changes which peers are trusted.
fn parse_trusted_proxies(value: &str) -> Result<Vec<IpNet>, ConfigError> {
    value
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            if entry.contains('/') {
                let net: IpNet = entry.parse().map_err(|_| {
                    invalid(
                        TRUSTED_PROXIES,
                        format!("`{entry}` is not an IP address or CIDR"),
                    )
                })?;
                if net.trunc() != net {
                    return Err(invalid(
                        TRUSTED_PROXIES,
                        format!("`{entry}` has host bits set; did you mean {}?", net.trunc()),
                    ));
                }
                Ok(net)
            } else {
                entry.parse::<IpAddr>().map(IpNet::from).map_err(|_| {
                    invalid(
                        TRUSTED_PROXIES,
                        format!("`{entry}` is not an IP address or CIDR"),
                    )
                })
            }
        })
        .collect()
}

/// The env bootstrap needs the email and the password. One of them alone, or a username without them, is a mistake
/// that would otherwise go unnoticed until the setup token appears in the log.
fn parse_bootstrap<V, R>(source: &Source<V, R>) -> Result<Option<BootstrapAdmin>, ConfigError>
where
    V: Fn(&'static str) -> Result<Option<String>, ConfigError>,
    R: Fn(&Path) -> io::Result<String>,
{
    let email = source.get(BOOTSTRAP_EMAIL)?;
    let username = source.get(BOOTSTRAP_USERNAME)?;
    let password = source.secret(BOOTSTRAP_PASSWORD, BOOTSTRAP_PASSWORD_FILE)?;

    match (email, password) {
        (Some(email), Some(password)) => Ok(Some(BootstrapAdmin {
            email,
            username: username.unwrap_or_else(|| DEFAULT_BOOTSTRAP_USERNAME.to_owned()),
            password: Redacted(password),
        })),
        (Some(_), None) => Err(invalid(
            BOOTSTRAP_EMAIL,
            format!("is set, but {BOOTSTRAP_PASSWORD} (or {BOOTSTRAP_PASSWORD_FILE}) is not"),
        )),
        (None, Some(_)) => Err(invalid(
            BOOTSTRAP_PASSWORD,
            format!("is set, but {BOOTSTRAP_EMAIL} is not"),
        )),
        (None, None) if username.is_some() => Err(invalid(
            BOOTSTRAP_USERNAME,
            format!("is set, but {BOOTSTRAP_EMAIL} and {BOOTSTRAP_PASSWORD} are not"),
        )),
        (None, None) => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    const DB_URL: &str = "postgres://gtt:hunter2-db-secret@db:5432/gtt";

    /// The data folder of the tests: the system's temp dir, which is absolute. Parsing never touches it.
    fn temp_data_dir() -> String {
        env::temp_dir().to_str().unwrap().to_owned()
    }

    /// Parses `vars` as the environment and `files` as the file system. `GTT_DATA_DIR` is [`temp_data_dir`] unless
    /// `vars` sets it (`""` to leave it unset).
    fn parse_with(vars: &[(&str, &str)], files: &[(&str, &str)]) -> Result<Config, ConfigError> {
        let mut vars: HashMap<String, String> = vars
            .iter()
            .map(|&(k, v)| (k.to_owned(), v.to_owned()))
            .collect();
        vars.entry(DATA_DIR.to_owned())
            .or_insert_with(temp_data_dir);
        let files: HashMap<PathBuf, String> = files
            .iter()
            .map(|&(k, v)| (PathBuf::from(k), v.to_owned()))
            .collect();
        Config::from_lookup(
            |name| Ok(vars.get(name).cloned()),
            |path| {
                files
                    .get(path)
                    .cloned()
                    .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
            },
        )
    }

    fn parse(vars: &[(&str, &str)]) -> Result<Config, ConfigError> {
        parse_with(vars, &[])
    }

    /// Parses `vars` plus a valid database URL.
    fn parse_db(vars: &[(&str, &str)]) -> Result<Config, ConfigError> {
        let mut all = vec![(DATABASE_URL, DB_URL)];
        all.extend_from_slice(vars);
        parse(&all)
    }

    fn error_text(result: Result<Config, ConfigError>) -> String {
        result
            .expect_err("the config should be invalid")
            .to_string()
    }

    #[test]
    fn the_database_url_alone_is_read_for_the_cli() {
        // Other settings may be missing or broken: only the URL counts. GTT_DATA_DIR is not needed.
        let lookup = |vars: Vec<(&'static str, &'static str)>| {
            move |name: &'static str| {
                Ok(vars
                    .iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| (*v).to_owned()))
            }
        };
        let options = database_from_lookup(
            lookup(vec![
                (DATABASE_URL, DB_URL),
                (SGDB_API_KEY, "not a key!"),
                (BIND, "nonsense"),
                (MAX_BLOB, "0"),
            ]),
            |_| unreachable!(),
        )
        .unwrap();
        assert_eq!(options.get_host(), "db");
        let options =
            database_from_lookup(lookup(vec![(DATABASE_URL_FILE, "/run/secrets/db")]), |_| {
                Ok(format!("{DB_URL}\n"))
            })
            .unwrap();
        assert_eq!(options.get_database(), Some("gtt"));
        assert!(matches!(
            database_from_lookup(lookup(vec![]), |_| unreachable!()),
            Err(ConfigError::Missing(DATABASE_URL))
        ));
    }

    #[test]
    fn the_sgdb_api_key_is_a_checked_secret() {
        let key = "0123456789abcdefABCDEF0123456789";
        assert!(parse_db(&[]).unwrap().sgdb_api_key.is_none());
        let config = parse_db(&[(SGDB_API_KEY, key)]).unwrap();
        assert_eq!(config.sgdb_api_key.as_ref().unwrap().expose(), key);
        assert!(!format!("{config:?}").contains(key));

        let config = parse_with(
            &[
                (DATABASE_URL, DB_URL),
                (SGDB_API_KEY_FILE, "/run/secrets/sgdb"),
            ],
            &[("/run/secrets/sgdb", &format!("{key}\n"))],
        )
        .unwrap();
        assert_eq!(config.sgdb_api_key.unwrap().expose(), key);

        assert!(matches!(
            parse_with(
                &[
                    (DATABASE_URL, DB_URL),
                    (SGDB_API_KEY, key),
                    (SGDB_API_KEY_FILE, "/x")
                ],
                &[("/x", key)],
            ),
            Err(ConfigError::PlainAndFile { .. })
        ));
        for bad in [" abc", "abc def", "abc-def", "ключ", &"a".repeat(129)] {
            let text = error_text(parse_db(&[(SGDB_API_KEY, bad)]));
            assert!(text.starts_with(SGDB_API_KEY), "{text}");
            assert!(!text.contains(bad), "{text}");
        }
        assert!(parse_db(&[(SGDB_API_KEY, &"a".repeat(128))]).is_ok());
    }

    #[test]
    fn only_the_database_url_is_required() {
        let config = parse_db(&[]).unwrap();
        assert_eq!(config.bind, DEFAULT_BIND);
        assert_eq!(config.public_url, None);
        assert!(config.trusted_proxies.is_empty());
        assert_eq!(config.db_max_connections, 10);
        assert_eq!(config.max_connections.get(), 1024);
        assert!(config.hash_concurrency.get() >= 1);
        assert!(config.bootstrap_admin.is_none());
        assert_eq!(config.database.expose().get_host(), "db");
        assert_eq!(config.database.expose().get_database(), Some("gtt"));
        assert_eq!(config.default_quota_bytes, 10 * 1024 * 1024 * 1024);
        assert_eq!(config.max_blob_bytes, 4 * 1024 * 1024 * 1024);
        assert_eq!(config.min_free_bytes, 2 * 1024 * 1024 * 1024);
        assert_eq!(config.trash_retention_days, 30);
        assert_eq!(config.sgdb_cache_max_bytes, 2 * 1024 * 1024 * 1024);

        assert!(matches!(
            parse(&[]),
            Err(ConfigError::Missing(DATABASE_URL))
        ));
        // Empty counts as unset.
        assert!(matches!(
            parse(&[(DATABASE_URL, "")]),
            Err(ConfigError::Missing(DATABASE_URL))
        ));
    }

    #[test]
    fn values_are_parsed() {
        let config = parse_db(&[
            (BIND, "127.0.0.1:9000"),
            (DB_MAX_CONNECTIONS, "3"),
            (MAX_CONNECTIONS, "50"),
            (HASH_CONCURRENCY, "2"),
        ])
        .unwrap();
        assert_eq!(config.max_connections.get(), 50);
        assert_eq!(config.bind, "127.0.0.1:9000".parse().unwrap());
        assert_eq!(config.db_max_connections, 3);
        assert_eq!(config.hash_concurrency.get(), 2);

        let config = parse_db(&[(BIND, "[::]:8080")]).unwrap();
        assert_eq!(config.bind.port(), 8080);
    }

    #[test]
    fn the_bind_is_read_without_the_other_settings() {
        let bind_of = |value: Option<&'static str>| {
            Source {
                var: |name: &'static str| -> Result<Option<String>, ConfigError> {
                    Ok(value.filter(|_| name == BIND).map(str::to_owned))
                },
                read_file: |_: &Path| -> io::Result<String> { unreachable!("no file is read") },
            }
            .bind()
        };
        assert_eq!(bind_of(None).unwrap(), DEFAULT_BIND);
        assert_eq!(bind_of(Some("")).unwrap(), DEFAULT_BIND);
        assert_eq!(
            bind_of(Some("[::1]:9000")).unwrap(),
            "[::1]:9000".parse().unwrap()
        );
        let text = bind_of(Some("localhost")).unwrap_err().to_string();
        assert!(text.starts_with(BIND), "{text}");
    }

    #[test]
    fn invalid_numbers_and_addresses_are_errors() {
        for (name, value) in [
            (BIND, "localhost"),
            (BIND, "0.0.0.0"),
            (DB_MAX_CONNECTIONS, "0"),
            (DB_MAX_CONNECTIONS, "-1"),
            (DB_MAX_CONNECTIONS, "ten"),
            (MAX_CONNECTIONS, "0"),
            (MAX_CONNECTIONS, "lots"),
            (HASH_CONCURRENCY, "0"),
            (HASH_CONCURRENCY, "1.5"),
        ] {
            let text = error_text(parse_db(&[(name, value)]));
            assert!(text.starts_with(name), "{name}={value}: {text}");
        }
    }

    #[test]
    fn the_database_url_must_be_a_postgres_url() {
        for url in [
            "not a url",
            "mysql://u:p@h/db",
            "http://h/db",
            "postgres://h:99999/db",
        ] {
            let text = error_text(parse(&[(DATABASE_URL, url)]));
            assert!(text.starts_with(DATABASE_URL), "{url}: {text}");
            assert!(!text.contains(url), "{url}: the error repeats the URL");
        }
        assert!(parse(&[(DATABASE_URL, "postgresql://u:p@h/db")]).is_ok());
    }

    #[test]
    fn a_secret_from_a_file_loses_one_trailing_newline() {
        for (content, expected) in [
            ("s3cret", "s3cret"),
            ("s3cret\n", "s3cret"),
            ("s3cret\r\n", "s3cret"),
            ("s3cret\n\n", "s3cret\n"),
            (" s3cret \n", " s3cret "),
        ] {
            let config = parse_with(
                &[
                    (DATABASE_URL_FILE, "/run/secrets/db"),
                    (BOOTSTRAP_EMAIL, "admin@example.com"),
                    (BOOTSTRAP_PASSWORD_FILE, "/run/secrets/pw"),
                ],
                &[
                    ("/run/secrets/db", &format!("{DB_URL}\n")),
                    ("/run/secrets/pw", content),
                ],
            )
            .unwrap();
            let admin = config.bootstrap_admin.unwrap();
            assert_eq!(admin.password.expose(), expected, "{content:?}");
            assert_eq!(config.database.expose().get_database(), Some("gtt"));
        }
    }

    #[test]
    fn a_secret_given_plainly_and_as_a_file_is_an_error() {
        let result = parse_with(
            &[
                (DATABASE_URL, DB_URL),
                (DATABASE_URL_FILE, "/run/secrets/db"),
            ],
            &[("/run/secrets/db", DB_URL)],
        );
        assert!(matches!(
            result,
            Err(ConfigError::PlainAndFile {
                plain: DATABASE_URL,
                file: DATABASE_URL_FILE
            })
        ));

        let result = parse_with(
            &[
                (DATABASE_URL, DB_URL),
                (BOOTSTRAP_EMAIL, "admin@example.com"),
                (BOOTSTRAP_PASSWORD, "password-one"),
                (BOOTSTRAP_PASSWORD_FILE, "/run/secrets/pw"),
            ],
            &[("/run/secrets/pw", "password-two")],
        );
        let text = error_text(result);
        assert!(text.contains(BOOTSTRAP_PASSWORD_FILE), "{text}");
        assert!(
            !text.contains("password-one") && !text.contains("password-two"),
            "{text}"
        );
    }

    #[test]
    fn a_missing_or_empty_secret_file_is_an_error() {
        let text = error_text(parse(&[(DATABASE_URL_FILE, "/run/secrets/nope")]));
        assert!(text.starts_with(DATABASE_URL_FILE), "{text}");
        assert!(text.contains("/run/secrets/nope"), "{text}");

        let text = error_text(parse_with(
            &[(DATABASE_URL_FILE, "/run/secrets/db")],
            &[("/run/secrets/db", "\n")],
        ));
        assert!(text.contains("empty"), "{text}");
    }

    #[test]
    fn debug_output_never_shows_a_secret() {
        let config = parse_db(&[
            (BOOTSTRAP_EMAIL, "admin@example.com"),
            (BOOTSTRAP_PASSWORD, "hunter2-admin-secret"),
        ])
        .unwrap();
        let debug = format!("{config:?}");
        assert!(!debug.contains("hunter2"), "{debug}");
        assert!(debug.contains("[redacted]"), "{debug}");
        assert!(debug.contains("admin@example.com"), "{debug}");
    }

    #[test]
    fn errors_never_show_a_secret() {
        // A database URL that does not parse as a Postgres URL, with a password in it.
        let text = error_text(parse(&[(
            DATABASE_URL,
            "postgres://u:hunter2@h:notaport/db",
        )]));
        assert!(!text.contains("hunter2"), "{text}");
    }

    #[test]
    fn the_public_url_is_reduced_to_its_origin() {
        for (value, origin) in [
            ("https://gtt.example.com", "https://gtt.example.com"),
            ("https://GTT.Example.com/", "https://gtt.example.com"),
            ("https://gtt.example.com:443", "https://gtt.example.com"),
            ("http://192.168.1.10:8080", "http://192.168.1.10:8080"),
            ("http://[::1]:8080/", "http://[::1]:8080"),
        ] {
            let config = parse_db(&[(PUBLIC_URL, value)]).unwrap();
            assert_eq!(config.public_url.unwrap().as_str(), origin, "{value}");
        }
    }

    #[test]
    fn a_public_url_that_is_not_an_http_origin_is_an_error() {
        for value in [
            "gtt.example.com",
            "ftp://gtt.example.com",
            "https://gtt.example.com/gtt",
            "https://gtt.example.com/?a=1",
            "https://gtt.example.com/#x",
            "https://user:pass@gtt.example.com",
            "file:///etc/passwd",
        ] {
            let text = error_text(parse_db(&[(PUBLIC_URL, value)]));
            assert!(text.starts_with(PUBLIC_URL), "{value}: {text}");
        }
    }

    #[test]
    fn trusted_proxies_are_ips_and_cidrs() {
        let config =
            parse_db(&[(TRUSTED_PROXIES, " 172.30.0.10 , 10.0.0.0/8,fd00::/8,::1,")]).unwrap();
        let expected: Vec<IpNet> = ["172.30.0.10/32", "10.0.0.0/8", "fd00::/8", "::1/128"]
            .iter()
            .map(|net| net.parse().unwrap())
            .collect();
        assert_eq!(config.trusted_proxies, expected);

        for value in ["proxy", "10.0.0.0/33", "10.0.0.1/8", "1.2.3"] {
            let text = error_text(parse_db(&[(TRUSTED_PROXIES, value)]));
            assert!(text.starts_with(TRUSTED_PROXIES), "{value}: {text}");
        }
        assert!(error_text(parse_db(&[(TRUSTED_PROXIES, "10.0.0.1/8")])).contains("10.0.0.0/8"));
    }

    #[test]
    fn the_bootstrap_admin_needs_an_email_and_a_password() {
        let config = parse_db(&[
            (BOOTSTRAP_EMAIL, "admin@example.com"),
            (BOOTSTRAP_PASSWORD, "correct horse battery"),
        ])
        .unwrap();
        let admin = config.bootstrap_admin.unwrap();
        assert_eq!(admin.email, "admin@example.com");
        assert_eq!(admin.username, DEFAULT_BOOTSTRAP_USERNAME);
        assert_eq!(admin.password.expose(), "correct horse battery");

        let config = parse_db(&[
            (BOOTSTRAP_EMAIL, "admin@example.com"),
            (BOOTSTRAP_USERNAME, "root"),
            (BOOTSTRAP_PASSWORD, "correct horse battery"),
        ])
        .unwrap();
        assert_eq!(config.bootstrap_admin.unwrap().username, "root");

        for vars in [
            &[(BOOTSTRAP_EMAIL, "admin@example.com")][..],
            &[(BOOTSTRAP_PASSWORD, "correct horse battery")],
            &[(BOOTSTRAP_USERNAME, "root")],
        ] {
            let text = error_text(parse_db(vars));
            assert!(text.contains("is set, but"), "{vars:?}: {text}");
            assert!(!text.contains("correct horse"), "{text}");
        }
    }

    #[test]
    fn the_data_dir_is_required_and_absolute() {
        let config = parse_db(&[(DATA_DIR, "/data")]).unwrap();
        assert_eq!(config.data_dir, PathBuf::from("/data"));
        assert_eq!(
            parse_db(&[]).unwrap().data_dir,
            PathBuf::from(temp_data_dir())
        );

        // Unset (empty counts as unset).
        let text = error_text(parse_db(&[(DATA_DIR, "")]));
        assert!(text.starts_with(DATA_DIR), "{text}");
        assert!(
            text.contains("required") && text.contains("/data"),
            "{text}"
        );

        for relative in ["data", "./data", "../data", "~/data"] {
            let text = error_text(parse_db(&[(DATA_DIR, relative)]));
            assert!(text.starts_with(DATA_DIR), "{relative}: {text}");
            assert!(text.contains("not an absolute path"), "{relative}: {text}");
        }
    }

    #[test]
    fn the_storage_settings_are_parsed_in_their_ranges() {
        let config = parse_db(&[
            (DEFAULT_QUOTA, "0"),
            (MAX_BLOB, "1048576"),
            (MIN_FREE, "0"),
            (TRASH_RETENTION_DAYS, "1"),
            (SGDB_CACHE_MAX, "16777216"),
        ])
        .unwrap();
        assert_eq!(config.sgdb_cache_max_bytes, 16 * 1024 * 1024);
        assert_eq!(config.default_quota_bytes, 0);
        assert_eq!(config.max_blob_bytes, 1024 * 1024);
        assert_eq!(config.min_free_bytes, 0);
        assert_eq!(config.trash_retention_days, 1);

        let max = "9007199254740991";
        let config = parse_db(&[
            (DEFAULT_QUOTA, max),
            (MAX_BLOB, max),
            (MIN_FREE, max),
            (TRASH_RETENTION_DAYS, "3650"),
            (SGDB_CACHE_MAX, max),
        ])
        .unwrap();
        assert_eq!(config.sgdb_cache_max_bytes, MAX_SAFE_BYTES);
        assert_eq!(config.default_quota_bytes, MAX_SAFE_BYTES);
        assert_eq!(config.max_blob_bytes, MAX_SAFE_BYTES);
        assert_eq!(config.min_free_bytes, MAX_SAFE_BYTES);
        assert_eq!(config.trash_retention_days, 3650);

        for (name, value) in [
            (DEFAULT_QUOTA, "9007199254740992"),
            (DEFAULT_QUOTA, "-1"),
            (DEFAULT_QUOTA, "10GiB"),
            (DEFAULT_QUOTA, "1.5"),
            (MAX_BLOB, "1048575"),
            (MAX_BLOB, "0"),
            (MAX_BLOB, "9007199254740992"),
            (MIN_FREE, "9007199254740992"),
            (MIN_FREE, "lots"),
            (TRASH_RETENTION_DAYS, "0"),
            (TRASH_RETENTION_DAYS, "3651"),
            (TRASH_RETENTION_DAYS, "thirty"),
            (SGDB_CACHE_MAX, "16777215"),
            (SGDB_CACHE_MAX, "0"),
            (SGDB_CACHE_MAX, "9007199254740992"),
            (SGDB_CACHE_MAX, "2GiB"),
        ] {
            let text = error_text(parse_db(&[(name, value)]));
            assert!(text.starts_with(name), "{name}={value}: {text}");
            assert!(
                text.contains("is not a whole number from"),
                "{name}={value}: {text}"
            );
        }
    }

    #[test]
    fn a_lookup_error_is_returned() {
        let result = Config::from_lookup(
            |name| {
                if name == BIND {
                    Err(ConfigError::NotUnicode(BIND))
                } else {
                    Ok(None)
                }
            },
            |_| unreachable!(),
        );
        assert!(matches!(result, Err(ConfigError::NotUnicode(BIND))));
    }
}
