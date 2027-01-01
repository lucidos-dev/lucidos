use super::*;
use crate::core::credentials::CredentialStore;
use crate::core::git_auth::StoredGitCredential;
use crate::core::secret_reference::{op::OpResolver, SecretField, SecretResolver};
use crate::engine::event_bus::EventEmitter;
use crate::engine::thread_events::MessageOrigin;
use lucidos_core::engine::boot_types::{OriginFinding, OriginGuide, TokenPage};
use lucidos_source_store::{AccessCheck, AccessFinding, Why};
use sqlx::PgPool;
use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock, Mutex, Weak};

struct Observation {
    workspace: Weak<sqlx::postgres::PgConnectOptions>,
    root: PathBuf,
    main: String,
    address: String,
    finding: AccessFinding,
}

static OBSERVATIONS: Mutex<Vec<Observation>> = Mutex::new(Vec::new());

pub(super) fn observe(root: &Path, main: &str, address: Option<&str>, standing: &Standing) {
    let Some(pool) = git_workspace(root) else {
        return;
    };
    let workspace = Arc::downgrade(&pool.connect_options());
    let mut observations = OBSERVATIONS.lock().unwrap();
    observations.retain(|entry| {
        entry.workspace.strong_count() > 0
            && !(entry.root == root && workspace.ptr_eq(&entry.workspace))
    });
    if let (
        Some(address),
        Standing::AwaitsOwner(Why::OriginUnchecked {
            access: Some(finding),
            ..
        }),
    ) = (address, standing)
    {
        observations.push(Observation {
            workspace,
            root: root.into(),
            main: main.into(),
            address: address.into(),
            finding: *finding,
        });
    }
}

pub(crate) fn guide(root: &Path, pool: &PgPool, main: &str, address: &str) -> Option<OriginGuide> {
    let workspace = Arc::downgrade(&pool.connect_options());
    let finding = OBSERVATIONS
        .lock()
        .unwrap()
        .iter()
        .find(|entry| {
            entry.root == root
                && entry.workspace.ptr_eq(&workspace)
                && entry.main == main
                && entry.address == address
        })?
        .finding;
    let url = reqwest::Url::parse(address).ok()?;
    let host = url.authority().to_owned();
    let path = url.path().trim_matches('/');
    let repository = path.strip_suffix(".git").unwrap_or(path).to_owned();
    Some(OriginGuide {
        address: address.into(),
        token_page: token_page(&host, &repository),
        host,
        repository,
        references: RESOLVES_REFERENCES,
        finding: match finding {
            AccessFinding::Missing => OriginFinding::Missing,
            AccessFinding::Refused => OriginFinding::Refused,
            AccessFinding::NoRepository => OriginFinding::NoRepository,
        },
    })
}

#[derive(serde::Deserialize)]
struct Host {
    name: String,
    steps: Vec<String>,
    token_page: String,
    parameters: BTreeMap<String, String>,
}

fn token_page(host: &str, repository: &str) -> Option<TokenPage> {
    static HOSTS: LazyLock<BTreeMap<String, Host>> = LazyLock::new(|| {
        serde_json::from_str(include_str!("../../../../../system-knowhow/git-hosts.json"))
            .expect("valid Git host registry")
    });
    let row = HOSTS.get(host)?;
    let (owner, repo) = repository.split_once('/')?;
    let mut url = reqwest::Url::parse(&row.token_page).ok()?;
    for (key, template) in &row.parameters {
        let mut value = template.replace("{owner}", owner).replace("{repo}", repo);
        if key == "name" {
            value = value.chars().take(40).collect();
        }
        url.query_pairs_mut().append_pair(key, &value);
    }
    Some(TokenPage {
        name: row.name.clone(),
        url: url.into(),
        steps: row
            .steps
            .iter()
            .map(|step| step.replace("{repo}", repo))
            .collect(),
    })
}

pub(crate) async fn save(
    root: &Path,
    pool: &PgPool,
    bus: &impl EventEmitter,
    shown: &str,
    value: &str,
    actor: Option<MessageOrigin>,
) -> Result<bool, String> {
    const CHANGED: &str = "The repository address changed. Open Set up access again.";
    const UNREACHABLE: &str = "Lucidos couldn’t reach the repository. Try again.";
    let store = store_or_log(root).ok_or("This checkout has no protected builds yet.")?;
    let current = || async {
        origin_address(root)
            .await
            .is_ok_and(|url| url.as_deref() == Some(shown))
            && store
                .record()
                .is_ok_and(|r| r.origin.is_some_and(|o| o.url == shown))
    };
    if !current().await {
        return Err(CHANGED.into());
    }
    let token = match SecretField::parse(value).map_err(|_| "Check the 1Password reference.")? {
        SecretField::Stored(token) => token,
        SecretField::Reference(reference) if RESOLVES_REFERENCES => OpResolver::new(pool.clone())
            .resolve(&reference)
            .await
            .map_err(|_| "Lucidos couldn’t read this token from 1Password.")?,
        SecretField::Reference(_) => return Err("Paste the token itself on macOS.".into()),
    };
    if token.trim().is_empty() {
        return Err("Enter a token.".into());
    }
    let forms = StoredGitCredential::token_forms(&token);
    match store
        .check_access(shown, &forms)
        .await
        .map_err(|_| UNREACHABLE)?
    {
        AccessCheck::Works => (),
        AccessCheck::AddressChanged => return Err(CHANGED.into()),
        AccessCheck::Unreachable => return Err(UNREACHABLE.into()),
        AccessCheck::Denied(AccessFinding::NoRepository) => {
            return Err(
                "This token can’t read this repository. Give it read access and try again.".into(),
            )
        }
        AccessCheck::Denied(_) => {
            let url = reqwest::Url::parse(shown).map_err(|_| CHANGED)?;
            let path = url.path().trim_matches('/');
            let repository = path.strip_suffix(".git").unwrap_or(path);
            let repo = repository.rsplit('/').next().unwrap_or(repository);
            let name = token_page(url.authority(), repository)
                .map_or_else(|| url.authority().to_owned(), |page| page.name);
            return Err(format!(
                "{name} refused this token. Check that it includes {repo}, then paste it again."
            ));
        }
    }
    if !current().await {
        return Err(CHANGED.into());
    }
    CredentialStore::save_for_origin(pool, bus, shown, value, actor)
        .await
        .map_err(|_| "Lucidos couldn’t save this token. Try again.")?;
    match with_git_workspace(root, pool, settle_source_main(root)).await {
        Some(Ok(standing)) => Ok(standing == Standing::Trusted),
        _ => Err("Access saved, but Lucidos couldn’t check main. Try again.".into()),
    }
}

#[test]
fn only_listed_hosts_get_a_prefilled_read_only_link() {
    assert!(token_page("github.com.example.org", "team/project").is_none());
    let page = token_page("github.com", "team/project").unwrap();
    assert!(page.steps[1].contains("project"));
    let url = reqwest::Url::parse(&page.url).unwrap();
    let params: BTreeMap<_, _> = url.query_pairs().collect();
    assert_eq!(params["target_name"], "team");
    assert_eq!(params["contents"], "read");
    assert_eq!(params["expires_in"], "366");
}
