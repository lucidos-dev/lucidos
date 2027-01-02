use std::path::{Path, PathBuf};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

pub const AGENT_ROLE_GROUP: &str = "lucidos_agents";

pub const PG_MAX_IDENTIFIER_BYTES: usize = 63;

pub fn agent_role(database: &str) -> String {
    const SUFFIX: &str = "_agent";
    let whole = format!("{database}{SUFFIX}");
    if whole.len() <= PG_MAX_IDENTIFIER_BYTES {
        return whole;
    }
    let hash = format!("_{:016x}", fnv1a(database.as_bytes()));
    let room = PG_MAX_IDENTIFIER_BYTES - SUFFIX.len() - hash.len();
    let prefix = &database[..database.floor_char_boundary(room)];
    format!("{prefix}{hash}{SUFFIX}")
}

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

pub const DEFAULT_PORT: u16 = 5432;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Host {
    Tcp(String),
    Socket(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgUrl {
    pub user: Option<String>,
    pub password: Option<String>,
    pub host: Host,
    pub port: u16,
    pub database: String,
    pub params: Vec<(String, String)>,
}

impl PgUrl {
    pub fn parse(url: &str) -> Result<Self, BoxError> {
        let refuse = |why: &str| -> BoxError { format!("{why}: '{}'", redact(url)).into() };
        let rest = url
            .strip_prefix("postgres://")
            .or_else(|| url.strip_prefix("postgresql://"))
            .ok_or_else(|| refuse("not a postgres URL"))?;
        let (userinfo, after_userinfo) = split_userinfo(rest);
        let (before_query, query) = match after_userinfo.split_once('?') {
            Some((before, query)) => (before, Some(query)),
            None => (after_userinfo, None),
        };
        let (host_port, path) = before_query
            .split_once('/')
            .ok_or_else(|| refuse("postgres URL has no database path"))?;
        let (mut user, mut password) = match userinfo {
            Some(info) => match info.split_once(':') {
                Some((u, p)) => (Some(decode(u)?), Some(decode(p)?)),
                None => (Some(decode(info)?), None),
            },
            None => (None, None),
        };
        let (host_text, port_text) = match host_port.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (host_port, None),
        };
        let mut host = decode(host_text)?;
        let mut port = port_text.map(|p| parse_port(p, url)).transpose()?;
        let mut params = Vec::new();
        for pair in query.into_iter().flat_map(|q| q.split('&')) {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            match key {
                "host" => host = decode(value)?,
                "port" => port = Some(parse_port(&decode(value)?, url)?),
                "user" => user = Some(decode(value)?),
                "password" => password = Some(decode(value)?),
                "" => {}
                _ => params.push((key.to_string(), value.to_string())),
            }
        }
        let database = decode(path)?;
        if database.is_empty() {
            return Err(refuse("postgres URL has no database"));
        }
        let host = if host.is_empty() {
            return Err(refuse("postgres URL has no host"));
        } else if host.starts_with('/') {
            Host::Socket(PathBuf::from(host))
        } else {
            Host::Tcp(host)
        };
        Ok(Self {
            user,
            password,
            host,
            port: port.unwrap_or(DEFAULT_PORT),
            database,
            params,
        })
    }

    /// The port of a database that this machine's own loopback address serves.
    pub fn loopback_port(&self) -> Option<u16> {
        match &self.host {
            Host::Tcp(host) if matches!(host.as_str(), "localhost" | "127.0.0.1" | "[::1]") => {
                Some(self.port)
            }
            _ => None,
        }
    }

    pub fn env(&self) -> Vec<(&'static str, String)> {
        let mut vars = Vec::with_capacity(5);
        if let Some(user) = &self.user {
            vars.push(("PGUSER", user.clone()));
        }
        if let (Some(password), None) = (&self.password, self.passfile()) {
            vars.push(("PGPASSWORD", password.clone()));
        }
        let host = match &self.host {
            Host::Tcp(host) => host.clone(),
            Host::Socket(dir) => dir.to_string_lossy().into_owned(),
        };
        vars.push(("PGHOST", host));
        vars.push(("PGPORT", self.port.to_string()));
        vars.push(("PGDATABASE", self.database.clone()));
        for (key, value) in &self.params {
            let Some((_, var)) = PARAM_ENV.iter().find(|(param, _)| param == key) else {
                continue;
            };
            if let Ok(value) = decode(value) {
                vars.push((var, value));
            }
        }
        vars
    }

    pub fn read_only_url(&self) -> String {
        let enc = |text: &str| urlencoding::encode(text).into_owned();
        let database = enc(&self.database);
        let mut options = None;
        let mut tail = String::new();
        for (key, value) in &self.params {
            if key == PASSFILE_PARAM {
                continue;
            }
            if key == "options" {
                options = Some(value.as_str());
            } else {
                tail.push_str(&format!("{key}={value}&"));
            }
        }
        tail.push_str(&match options {
            Some(existing) => format!("options={existing}%20{READ_ONLY_OPTION}"),
            None => format!("options={READ_ONLY_OPTION}"),
        });
        match &self.host {
            Host::Tcp(host) => {
                let userinfo = match (&self.user, &self.password) {
                    (Some(user), Some(password)) => format!("{}:{}@", enc(user), enc(password)),
                    (Some(user), None) => format!("{}@", enc(user)),
                    (None, Some(password)) => format!(":{}@", enc(password)),
                    (None, None) => String::new(),
                };
                format!(
                    "postgresql://{userinfo}{host}:{}/{database}?{tail}",
                    self.port
                )
            }
            Host::Socket(dir) => {
                let mut query = format!("host={}&port={}", enc(&dir.to_string_lossy()), self.port);
                if let Some(user) = &self.user {
                    query.push_str(&format!("&user={}", enc(user)));
                }
                if let Some(password) = &self.password {
                    query.push_str(&format!("&password={}", enc(password)));
                }
                format!("postgresql:///{database}?{query}&{tail}")
            }
        }
    }
}

impl PgUrl {
    pub fn passfile(&self) -> Option<PathBuf> {
        self.params
            .iter()
            .find(|(key, _)| key == PASSFILE_PARAM)
            .and_then(|(_, value)| decode(value).ok())
            .map(PathBuf::from)
    }
}

pub const PASSFILE_PARAM: &str = "passfile";

pub fn inline_passfile(url: &str) -> Result<(String, Option<PathBuf>), BoxError> {
    let parsed = PgUrl::parse(url)?;
    let Some(passfile) = parsed.passfile() else {
        return Ok((url.to_string(), None));
    };
    let user = parsed.user.as_deref().unwrap_or_default();
    let password = password_from_passfile(&passfile, user)
        .map_err(|e| format!("cannot read the password file {}: {e}", passfile.display()))?
        .ok_or_else(|| format!("{} holds no password for {user}", passfile.display()))?;
    let (base, query) = url.split_once('?').unwrap_or((url, ""));
    let mut pairs: Vec<String> = query
        .split('&')
        .filter(|pair| !pair.is_empty() && !pair.starts_with("passfile="))
        .map(str::to_string)
        .collect();
    pairs.push(format!("password={}", urlencoding::encode(&password)));
    Ok((format!("{base}?{}", pairs.join("&")), Some(passfile)))
}

pub fn passfile_line(user: &str, password: &str) -> String {
    format!(
        "*:*:*:{}:{}\n",
        pgpass_escape(user),
        pgpass_escape(password)
    )
}

pub fn password_from_passfile(path: &Path, user: &str) -> std::io::Result<Option<String>> {
    let text = std::fs::read_to_string(path)?;
    Ok(text
        .lines()
        .filter(|line| !line.starts_with('#'))
        .map(pgpass_fields)
        .find(|fields| {
            fields.len() == 5 && fields[..3].iter().all(|f| f == "*") && fields[3] == user
        })
        .map(|mut fields| fields.remove(4)))
}

fn pgpass_escape(field: &str) -> String {
    field.replace('\\', "\\\\").replace(':', "\\:")
}

fn pgpass_fields(line: &str) -> Vec<String> {
    let mut fields = vec![String::new()];
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => fields.last_mut().unwrap().extend(chars.next()),
            ':' => fields.push(String::new()),
            c => fields.last_mut().unwrap().push(c),
        }
    }
    fields
}

pub const PARAM_ENV: &[(&str, &str)] = &[
    ("sslmode", "PGSSLMODE"),
    ("sslrootcert", "PGSSLROOTCERT"),
    ("sslcert", "PGSSLCERT"),
    ("sslkey", "PGSSLKEY"),
    ("sslcrl", "PGSSLCRL"),
    ("options", "PGOPTIONS"),
    ("application_name", "PGAPPNAME"),
    ("connect_timeout", "PGCONNECT_TIMEOUT"),
    ("target_session_attrs", "PGTARGETSESSIONATTRS"),
    (PASSFILE_PARAM, "PGPASSFILE"),
];

pub const READ_ONLY_OPTION: &str = "-c%20default_transaction_read_only%3Don";

pub fn redact(url: &str) -> String {
    let (scheme, rest) = match url.split_once("://") {
        Some((scheme, rest)) => (format!("{scheme}://"), rest),
        None => (String::new(), url),
    };
    let (userinfo, after_userinfo) = split_userinfo(rest);
    let authority = if userinfo.is_some() { "***@" } else { "" };
    let tail = match after_userinfo.split_once('?') {
        Some((path, query)) => {
            let query: Vec<&str> = query
                .split('&')
                .map(|pair| {
                    if pair.starts_with("password=") {
                        "password=***"
                    } else {
                        pair
                    }
                })
                .collect();
            format!("{path}?{}", query.join("&"))
        }
        None => after_userinfo.to_string(),
    };
    format!("{scheme}{authority}{tail}")
}

fn split_userinfo(rest: &str) -> (Option<&str>, &str) {
    let ats = || rest.match_indices('@').map(|(i, _)| i);
    let first_slash = rest.find('/').unwrap_or(rest.len());
    let end = ats()
        .rfind(|&i| rest[i + 1..].contains('/'))
        .or_else(|| ats().rfind(|&i| i < first_slash));
    match end {
        Some(i) => (Some(&rest[..i]), &rest[i + 1..]),
        None => (None, rest),
    }
}

fn decode(text: &str) -> Result<String, BoxError> {
    Ok(urlencoding::decode(text)?.into_owned())
}

fn parse_port(text: &str, url: &str) -> Result<u16, BoxError> {
    text.parse::<u16>()
        .map_err(|_| format!("postgres URL has a bad port: '{}'", redact(url)).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agent_role_always_fits_and_never_collides() {
        assert_eq!(agent_role("lucidos_e2e-test"), "lucidos_e2e-test_agent");
        let longest = format!("lucidos_{}", "a".repeat(55));
        let sibling = format!("lucidos_{}b", "a".repeat(54));
        for long in [&longest, &sibling] {
            let role = agent_role(long);
            assert_eq!(role.len(), PG_MAX_IDENTIFIER_BYTES, "{role}");
            assert!(role.ends_with("_agent"));
        }
        assert_ne!(agent_role(&longest), agent_role(&sibling));
    }

    #[test]
    fn existing_agent_roles_and_hba_group_keep_their_names() {
        let database = format!("lucidos_{}", "a".repeat(55));
        assert_eq!(
            agent_role(&database),
            "lucidos_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa_be06d8964f88fece_agent"
        );
        assert_eq!(AGENT_ROLE_GROUP, "lucidos_agents");
    }

    fn env_map(url: &str) -> std::collections::HashMap<&'static str, String> {
        PgUrl::parse(url).unwrap().env().into_iter().collect()
    }

    #[test]
    fn a_tcp_url_parses_whole() {
        assert_eq!(
            PgUrl::parse("postgres://lucidos:secret@127.0.0.1:5544/lucidos_dev?sslmode=disable")
                .unwrap(),
            PgUrl {
                user: Some("lucidos".into()),
                password: Some("secret".into()),
                host: Host::Tcp("127.0.0.1".into()),
                port: 5544,
                database: "lucidos_dev".into(),
                params: vec![("sslmode".into(), "disable".into())],
            }
        );
    }

    #[test]
    fn both_schemes_parse() {
        let url = PgUrl::parse("postgresql://u:p@h:1234/db").unwrap();
        assert_eq!(url.host, Host::Tcp("h".into()));
        assert_eq!(url.port, 1234);
    }

    #[test]
    fn a_missing_port_is_the_default() {
        assert_eq!(
            PgUrl::parse("postgres://u@host/db").unwrap().port,
            DEFAULT_PORT
        );
    }

    #[test]
    fn a_missing_password_is_none_and_an_empty_one_is_kept() {
        for (raw, expected) in [
            ("postgres://u@host/db", None),
            ("postgres://u:@host/db", Some("")),
        ] {
            let url = PgUrl::parse(raw).unwrap();
            assert_eq!(url.password.as_deref(), expected, "{raw}");
            assert_eq!(
                env_map(raw).get("PGPASSWORD").map(String::as_str),
                expected,
                "{raw}"
            );
        }
    }

    #[test]
    fn userinfo_and_database_are_percent_decoded() {
        let url = PgUrl::parse("postgres://u%2Bx:p%40ss%2Fword@host:5432/my%20db").unwrap();
        assert_eq!(url.user.as_deref(), Some("u+x"));
        assert_eq!(url.password.as_deref(), Some("p@ss/word"));
        assert_eq!(url.database, "my db");
    }

    #[test]
    fn a_url_with_no_userinfo_leaves_the_user_to_libpq() {
        let env = env_map("postgres://localhost:5432/db");
        assert!(!env.contains_key("PGUSER"));
        assert_eq!(env.get("PGHOST").map(String::as_str), Some("localhost"));
    }

    #[test]
    fn a_socket_url_in_the_query_parses_to_its_directory() {
        let url = PgUrl::parse(
            "postgres:///lucidos_myws?host=%2FUsers%2Fme.x%40example.com%2F.lucidos%2Frun%2Fpg%20x&user=lucidos",
        )
        .unwrap();
        assert_eq!(
            url.host,
            Host::Socket(PathBuf::from("/Users/me.x@example.com/.lucidos/run/pg x"))
        );
        assert_eq!(url.user.as_deref(), Some("lucidos"));
        assert_eq!(url.port, DEFAULT_PORT);
        assert_eq!(url.database, "lucidos_myws");
    }

    #[test]
    fn a_socket_url_in_the_authority_parses_to_its_directory() {
        let url = PgUrl::parse("postgres://lucidos@%2Ftmp%2Fpg:6000/db").unwrap();
        assert_eq!(url.host, Host::Socket(PathBuf::from("/tmp/pg")));
        assert_eq!(url.port, 6000);
    }

    #[test]
    fn a_socket_url_gives_libpq_its_directory_as_the_host() {
        let env = env_map("postgres:///db?host=/home/u/.lucidos/run/pg&port=5432&user=lucidos");
        assert_eq!(
            env.get("PGHOST").map(String::as_str),
            Some("/home/u/.lucidos/run/pg")
        );
        assert_eq!(env.get("PGPORT").map(String::as_str), Some("5432"));
        assert_eq!(env.get("PGUSER").map(String::as_str), Some("lucidos"));
        assert_eq!(env.get("PGDATABASE").map(String::as_str), Some("db"));
    }

    fn assert_round_trips(source: &str, rendered: &str) {
        let original = PgUrl::parse(source).unwrap();
        let mut expected = original.params.clone();
        if !expected.iter().any(|(key, _)| key == "options") {
            expected.push(("options".into(), READ_ONLY_OPTION.into()));
        }
        let back = PgUrl::parse(rendered).unwrap();
        assert_eq!(
            PgUrl {
                params: Vec::new(),
                ..back.clone()
            },
            PgUrl {
                params: Vec::new(),
                ..original
            }
        );
        let keys = |params: &[(String, String)]| {
            let mut keys: Vec<String> = params.iter().map(|(k, _)| k.clone()).collect();
            keys.sort();
            keys
        };
        assert_eq!(keys(&back.params), keys(&expected));
        assert!(rendered.ends_with(READ_ONLY_OPTION), "{rendered}");
    }

    #[test]
    fn a_tcp_url_renders_read_only_and_keeps_its_parameters() {
        let source = "postgres://lucidos:p%40ss@127.0.0.1:5544/lucidos_dev?sslmode=require";
        let rendered = PgUrl::parse(source).unwrap().read_only_url();
        assert_eq!(
            rendered,
            "postgresql://lucidos:p%40ss@127.0.0.1:5544/lucidos_dev\
             ?sslmode=require&options=-c%20default_transaction_read_only%3Don"
        );
        assert_round_trips(source, &rendered);
    }

    #[test]
    fn a_socket_url_renders_read_only_and_parses_back() {
        let source = "postgres:///db?host=%2Frun%2Fpg%20x&user=u&password=p%40ss&port=5444\
                      &sslmode=require&options=-c%20search_path%3Dapp";
        let rendered = PgUrl::parse(source).unwrap().read_only_url();
        assert_eq!(
            rendered,
            "postgresql:///db?host=%2Frun%2Fpg%20x&port=5444&user=u&password=p%40ss\
             &sslmode=require&options=-c%20search_path%3Dapp%20-c%20default_transaction_read_only%3Don"
        );
        assert_round_trips(source, &rendered);
    }

    #[test]
    fn existing_options_gain_the_read_only_flag_at_their_end() {
        let source = "postgres://u@h/db?options=-c%20search_path%3Dapp&application_name=x";
        let rendered = PgUrl::parse(source).unwrap().read_only_url();
        assert_eq!(
            rendered,
            "postgresql://u@h:5432/db?application_name=x\
             &options=-c%20search_path%3Dapp%20-c%20default_transaction_read_only%3Don"
        );
        assert_round_trips(source, &rendered);
    }

    #[test]
    fn a_url_with_no_userinfo_renders_none() {
        let url = PgUrl::parse("postgres://localhost/db").unwrap();
        assert_eq!(
            url.read_only_url(),
            "postgresql://localhost:5432/db?options=-c%20default_transaction_read_only%3Don"
        );
    }

    #[test]
    fn connection_parameters_reach_the_libpq_environment() {
        let env = env_map(
            "postgres://u@db.example:5432/x?sslmode=require&sslrootcert=%2Fetc%2Fca.pem\
             &sslcert=%2Fetc%2Fclient.pem&sslkey=%2Fetc%2Fclient.key&sslcrl=%2Fetc%2Fcrl.pem\
             &options=-c%20search_path%3Dapp&application_name=test%20client&connect_timeout=4\
             &target_session_attrs=read-write&passfile=%2Fetc%2Fpgpass&unknown=1",
        );
        let expected = [
            ("PGUSER", "u"),
            ("PGHOST", "db.example"),
            ("PGPORT", "5432"),
            ("PGDATABASE", "x"),
            ("PGSSLMODE", "require"),
            ("PGSSLROOTCERT", "/etc/ca.pem"),
            ("PGSSLCERT", "/etc/client.pem"),
            ("PGSSLKEY", "/etc/client.key"),
            ("PGSSLCRL", "/etc/crl.pem"),
            ("PGOPTIONS", "-c search_path=app"),
            ("PGAPPNAME", "test client"),
            ("PGCONNECT_TIMEOUT", "4"),
            ("PGTARGETSESSIONATTRS", "read-write"),
            ("PGPASSFILE", "/etc/pgpass"),
        ];
        assert_eq!(env.len(), expected.len(), "{env:?}");
        for (key, value) in expected {
            assert_eq!(env.get(key).map(String::as_str), Some(value), "{key}");
        }
    }

    #[test]
    fn raw_url_delimiters_in_a_password_stay_in_the_userinfo() {
        for password in ["pa/ss", "pa@ss", "pa?ss", "pa/ss@wo?rd"] {
            let raw = format!("postgres://u:{password}@db:5432/x");
            let url = PgUrl::parse(&raw).unwrap();
            assert_eq!(url.password.as_deref(), Some(password));
            assert_eq!(url.host, Host::Tcp("db".into()));
            assert_eq!(redact(&raw), "postgres://***@db:5432/x");
        }
        assert_eq!(redact("postgres://u:pa@ss@db"), "postgres://***@db");
    }

    #[test]
    fn an_at_in_the_query_is_not_userinfo() {
        let url = PgUrl::parse("postgres://localhost/db?application_name=a@b").unwrap();
        assert_eq!(url.user, None);
        assert_eq!(url.host, Host::Tcp("localhost".into()));
        assert_eq!(url.database, "db");
    }

    #[test]
    fn query_parameters_override_the_authority() {
        let url = PgUrl::parse("postgres://a:b@h:1/db?user=c&password=d&host=k&port=2").unwrap();
        assert_eq!(url.user.as_deref(), Some("c"));
        assert_eq!(url.password.as_deref(), Some("d"));
        assert_eq!(url.host, Host::Tcp("k".into()));
        assert_eq!(url.port, 2);
    }

    #[test]
    fn malformed_urls_are_refused_without_their_password() {
        for bad in [
            "not a url at all",
            "http://wrong/scheme",
            "postgres://u:hunter2@host",
            "postgres://u:hunter2@/db",
            "postgres://u:hunter2@host:notaport/db",
            "postgres://u:hunter2@host:5432/",
            "postgres://u:hun/ter2@host:notaport/db",
            "postgres://u:hun?ter2@host:notaport/db",
        ] {
            let err = PgUrl::parse(bad).unwrap_err().to_string();
            assert!(!err.contains("hunter2"), "{bad} leaked its password: {err}");
        }
    }

    #[test]
    fn a_redacted_url_keeps_its_shape_and_drops_its_password() {
        let redacted = redact("postgres://lucidos:secret@127.0.0.1:5544/lucidos_dev");
        assert_eq!(redacted, "postgres://***@127.0.0.1:5544/lucidos_dev");
        assert_eq!(
            redact("postgres://u:p@ss@db.example:5432/x?sslmode=require"),
            "postgres://***@db.example:5432/x?sslmode=require"
        );
        assert_eq!(
            redact("postgres:///db?host=/run/pg&password=secret&user=u"),
            "postgres:///db?host=/run/pg&password=***&user=u"
        );
        assert_eq!(
            redact("postgres://127.0.0.1:5432/lucidos"),
            "postgres://127.0.0.1:5432/lucidos"
        );
        assert_eq!(redact("not-a-url"), "not-a-url");
    }

    fn passfile_for(user: &str, password: &str) -> tempfile::NamedTempFile {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), passfile_line(user, password)).unwrap();
        file
    }

    #[test]
    fn a_passfile_reaches_a_child_as_a_path_never_as_a_password() {
        for url in [
            "postgres:///db?host=/run/pg&user=u&password=pw&passfile=%2Frun%2Fpg%2Fp",
            "postgres://u:pw@db.example/db?passfile=%2Frun%2Fpg%2Fp",
        ] {
            let env = env_map(url);
            assert_eq!(env.get("PGPASSFILE").map(String::as_str), Some("/run/pg/p"));
            assert!(!env.contains_key("PGPASSWORD"), "{env:?}");
        }
    }

    #[test]
    fn a_passfile_never_reaches_the_read_only_url() {
        let url =
            PgUrl::parse("postgres:///db?host=/run/pg&user=lucidos&passfile=%2Frun%2Fp").unwrap();
        assert!(
            !url.read_only_url().contains("passfile"),
            "{}",
            url.read_only_url()
        );
    }

    #[test]
    fn inlining_swaps_the_passfile_for_its_password() {
        let file = passfile_for("lucidos", "s3:cr\\t&");
        let path = urlencoding::encode(&file.path().to_string_lossy()).into_owned();
        let url = format!("postgres:///db?host=%2Frun%2Fpg&port=5432&user=lucidos&passfile={path}");
        let (inlined, passfile) = inline_passfile(&url).unwrap();
        assert_eq!(passfile.as_deref(), Some(file.path()));
        let parsed = PgUrl::parse(&inlined).unwrap();
        assert_eq!(parsed.password.as_deref(), Some("s3:cr\\t&"));
        assert_eq!(parsed.passfile(), None);
        assert_eq!(parsed.host, Host::Socket("/run/pg".into()));
    }

    #[test]
    fn a_url_with_no_passfile_inlines_to_itself() {
        let url = "postgres://u:p@h:1/db?sslmode=disable";
        assert_eq!(inline_passfile(url).unwrap(), (url.to_string(), None));
    }

    #[test]
    fn a_passfile_without_the_user_is_refused() {
        let file = passfile_for("someone-else", "pw");
        let path = urlencoding::encode(&file.path().to_string_lossy()).into_owned();
        let url = format!("postgres:///db?host=%2Frun&user=lucidos&passfile={path}");
        assert!(inline_passfile(&url).is_err());
    }
}
