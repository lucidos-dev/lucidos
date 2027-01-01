use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

const RUNTIME_DIR: &str = ".lucidos";

const APPROVALS_FILE: &str = "approved-handshake-scripts";

const UNBOUND: &str = "-";

/// The hash column of a revoked script. An older engine reads it as the hash of
/// a file nobody has, so it refuses the script too.
const REVOKED_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";

const HEADER: &str = "\
# Handshake scripts this workspace will run, one per line:
#   <sha256>  <base_url>  <injects>  <path>
# Lines starting with '#' are ignored. The path is relative to the workspace root.
# The engine records a script `lucidos handshake approve <path>` names (ADR 0698).
# Editing a script changes its hash, and the next proxy call refuses it until
# it is approved again.
#
# To revoke a script and keep its server and secrets, set its hash to 64 zeros.
# Lucidos writes the same when a file tool edits or deletes an approved script.
# Deleting a line forgets the script completely, server and secrets included.
#
# Lucidos never rewrites this file while it holds a line it cannot read. It
# names the line instead, so fix that line and try again.
#
# base_url is the ONE upstream this script's token may be sent to. '-' means it
# is not bound yet, and the next proxy call binds it to whatever apis.json then
# says. Edit the column here to move a script to another host, or to let a
# second provider share it.
#
# injects is the set of secrets apis.json may hand this script, comma separated:
# 'c:<credential>' for a stored credential, 'o:<provider>' for a connected OAuth
# account. '-' means it is not bound yet. Once bound, an apis.json entry asking
# for a different set is refused. See docs/adr/0144-app-authority-guard-at-use.md.
";

/// INVARIANT: Serializes read-modify-write on the record.
///
/// Every writer is in the engine process: the file tools' revoke, the startup
/// seed, and the approve route the CLI calls. Two at once would each read the
/// same map and write back their own. One approval would then vanish with no
/// error anywhere, and a script would silently stop running.
///
/// A process lock is the whole answer because nothing outside this process
/// writes the file through these functions. A user editing it by hand is not
/// racing anybody, and the rename below is atomic either way.
static WRITE_LOCK: Mutex<()> = Mutex::new(());

fn write_guard() -> std::sync::MutexGuard<'static, ()> {
    WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn approvals_path(workspace_path: &Path) -> PathBuf {
    workspace_path.join(RUNTIME_DIR).join(APPROVALS_FILE)
}

pub use lucidos_events::core::handshake_approvals::ApprovalSource;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approval {
    /// `None` when the approval was revoked. The bindings outlive it.
    pub hash: Option<String>,
    pub base_url: Option<String>,
    pub injects: Option<BTreeSet<String>>,
}

impl Approval {
    pub fn approves(&self, bytes: &[u8]) -> bool {
        self.hash
            .as_ref()
            .is_some_and(|hash| *hash == content_hash(bytes))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeedEntry {
    pub path: String,
    pub base_url: Option<String>,
    pub injects: Option<BTreeSet<String>>,
}

/// INVARIANT: How the record names the secrets one `script_handshake` entry injects.
///
/// `c:` for a stored credential and `o:` for an OAuth provider, so a credential
/// named `oauth:google` stays distinct from the `google` provider. Neither
/// prefix can be confused with a path, which always starts with `data/`.
///
/// An entry injecting nothing yields an empty set, and an empty set is never
/// recorded. There is nothing to guard when no secret moves, so "bound to
/// nothing" would be a state with no meaning.
pub fn injected_secrets<'a>(
    credential: Option<&str>,
    oauth_providers: impl IntoIterator<Item = &'a str>,
) -> BTreeSet<String> {
    credential
        .map(|name| format!("c:{name}"))
        .into_iter()
        .chain(
            oauth_providers
                .into_iter()
                .map(|provider| format!("o:{provider}")),
        )
        .collect()
}

/// INVARIANT: Whether every member of `injects` survives a round trip through the record.
///
/// The column is comma joined inside a whitespace-split line, and a credential
/// name is free text with no validation. A name carrying a comma or any
/// whitespace would silently re-cut the line. The parser would read part of it
/// as the set and the rest as the path. An approved script would then stop
/// running, and a line would appear for a path nobody wrote.
///
/// Refused rather than escaped, deliberately. The record is documented as hand
/// editable, and escapes would make it less so. An escape also has to round
/// trip exactly across every Unicode whitespace character, which is a second
/// thing to get wrong. The caller answers 502 naming the fix: rename the
/// credential.
///
/// Three callers, exactly as [`scope_is_recordable`] has. The proxy gates first,
/// for that 502. The seed filters, writing the record directly.
/// [`bind_injects_if_absent`] refuses as a floor under any future caller.
pub fn injects_are_recordable(injects: &BTreeSet<String>) -> bool {
    injects
        .iter()
        .all(|member| !member.contains(',') && !member.contains(char::is_whitespace))
}

pub fn scope_is_recordable(base_url: &str) -> bool {
    !base_url.contains(char::is_whitespace)
}

/// INVARIANT: Whether `rel_path` can be written to the path column and read back whole.
///
/// The third sibling, for the last column, and the same forgery. A path
/// carrying a newline ends its record, and its tail becomes a record of its own
/// with a caller-chosen hash, scope and injects. A later line wins in
/// [`parse`], so the tail can rebind a script already approved.
///
/// An inner space stays legal, as [`parse`] documents. Every control character
/// is refused, since none belongs in a script's name. So is whitespace at
/// either end: [`parse`] trims the line, so the path would read back as its
/// trimmed sibling and carry its hash there.
///
/// [`write_all`] refuses as the floor, and [`parse`] reads no such line. [`record`]
/// and [`seed_if_absent`] check first, and so do the approve route and the
/// runner's `script_path_rejection`.
pub fn path_is_recordable(rel_path: &str) -> bool {
    !rel_path.contains(char::is_control) && rel_path.trim() == rel_path
}

pub const UNRECORDABLE_PATH_REASON: &str =
    "contains a control character or starts or ends with whitespace";

fn unrecordable_path(rel_path: &str) -> BoxError {
    format!("refusing to record {rel_path:?}: it {UNRECORDABLE_PATH_REASON}").into()
}

/// INVARIANT: The record key for an `apis.json` `script` value.
///
/// Config says `scripts/auth/x.py`, the record says `data/scripts/auth/x.py`.
/// The runner joins this key to the workspace root and approves under it. Both
/// spellings have to agree, so only this function decides.
pub fn config_path_key(script_rel_path: &str) -> String {
    format!("data/{}", config_path_under_data(script_rel_path))
}

/// INVARIANT: The `data/`-relative remainder of an `apis.json` `script` value.
///
/// **Two spellings name one file.** The documented value is
/// `scripts/auth/x.py`. A config written before resolution moved under `data/`
/// says `data/scripts/auth/x.py`, because the runner joined onto the workspace
/// root then. Both have to resolve, or every such workspace loses its proxies
/// on upgrade.
///
/// **The prefix is stripped once, never in a loop.** `data/data/scripts/x.py`
/// becomes `data/scripts/x.py`, which `script_path_rejection` then refuses. A
/// loop would launder that value into one that runs.
///
/// This narrows nothing. The caller joins the result back onto `data/`, so the
/// file still comes from there and nowhere else. `data/.env` reduces to `.env`,
/// which is still refused.
///
/// The HTTP script runner defines `script_path_rejection` in `lucidos-api-proxy`.
pub fn config_path_under_data(script_rel_path: &str) -> &str {
    let rel = script_rel_path.trim_start_matches('/');
    rel.strip_prefix("data/").unwrap_or(rel)
}

pub fn content_hash(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    crate::core::hex::hex_lower(&hasher.finalize())
}

pub fn entries(workspace_path: &Path) -> BTreeMap<String, Approval> {
    let path = approvals_path(workspace_path);
    match std::fs::read_to_string(&path) {
        Ok(contents) => parse(&contents).approvals,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
        Err(e) => {
            crate::log_legacy!(
                "[HandshakeApprovals] Failed to read {}: {}. Treating as no approvals.",
                path.display(),
                e
            );
            BTreeMap::new()
        }
    }
}

/// INVARIANT: What every writer starts from. A record that cannot be read whole
/// is an error, never a shorter map: writing that map back would erase the
/// approvals and bindings it is missing.
fn entries_to_rewrite(workspace_path: &Path) -> Result<BTreeMap<String, Approval>, BoxError> {
    let path = approvals_path(workspace_path);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => {
            return Err(format!("cannot read {}: {e}. It was not changed.", path.display()).into())
        }
    };
    let bad_line = match std::str::from_utf8(&bytes) {
        Ok(contents) => {
            let record = parse(contents);
            match record.first_bad_line {
                None => return Ok(record.approvals),
                Some(line) => line,
            }
        }
        Err(e) => {
            1 + bytes[..e.valid_up_to()]
                .iter()
                .filter(|b| **b == b'\n')
                .count()
        }
    };
    Err(format!(
        "cannot read line {bad_line} of {}. The file was not changed. Fix or delete that \
         line, then try again.",
        path.display()
    )
    .into())
}

pub fn is_approved(workspace_path: &Path, rel_path: &str, bytes: &[u8]) -> bool {
    entries(workspace_path)
        .get(rel_path)
        .is_some_and(|recorded| recorded.approves(bytes))
}

pub fn scope_for(workspace_path: &Path, rel_path: &str) -> Option<String> {
    entries(workspace_path).get(rel_path)?.base_url.clone()
}

pub fn injects_for(workspace_path: &Path, rel_path: &str) -> Option<BTreeSet<String>> {
    entries(workspace_path).get(rel_path)?.injects.clone()
}

/// INVARIANT: Record `rel_path` at its current content hash, replacing any earlier hash
/// for that path. Returns whether the file on disk changed.
///
/// An existing scope and injected-secret set both survive. Re-authoring a
/// script changes what it does, not where its token belongs or which secrets it
/// may be handed. Dropping either would hand the next request a fresh
/// trust-on-first-use decision it should not get.
pub fn record(workspace_path: &Path, rel_path: &str, bytes: &[u8]) -> Result<bool, BoxError> {
    if !path_is_recordable(rel_path) {
        return Err(unrecordable_path(rel_path));
    }
    let _guard = write_guard();
    let mut current = entries_to_rewrite(workspace_path)?;
    let existing = current.get(rel_path);
    if existing.is_some_and(|a| a.approves(bytes)) {
        return Ok(false);
    }
    let base_url = existing.and_then(|a| a.base_url.clone());
    let injects = existing.and_then(|a| a.injects.clone());
    current.insert(
        rel_path.to_string(),
        Approval {
            hash: Some(content_hash(bytes)),
            base_url,
            injects,
        },
    );
    write_all(workspace_path, &current)?;
    Ok(true)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindOutcome<T = String> {
    Bound,
    /// INVARIANT: A value was already recorded. The caller checks its own against it,
    /// which is what makes two concurrent first requests safe.
    AlreadyBound(T),
    NotBindable,
}

pub fn bind_scope_if_absent(
    workspace_path: &Path,
    rel_path: &str,
    base_url: &str,
) -> Result<BindOutcome, BoxError> {
    let _guard = write_guard();
    let mut current = entries_to_rewrite(workspace_path)?;
    let Some(approval) = current.get_mut(rel_path) else {
        // INVARIANT: Not recorded at all. The runner refuses it by hash, and saying so is
        // its job: inventing a line here would approve a script nobody wrote.
        return Ok(BindOutcome::NotBindable);
    };
    if let Some(existing) = &approval.base_url {
        return Ok(BindOutcome::AlreadyBound(existing.clone()));
    }
    let wanted = base_url.trim();
    if wanted.is_empty() {
        return Ok(BindOutcome::NotBindable);
    }
    // INVARIANT: `trim` takes the ends and leaves the middle, so an interior newline
    // survives it and would forge a second record. The caller gates on
    // [`scope_is_recordable`] and answers 502; this is the backstop that keeps
    // any other caller from writing one.
    if !scope_is_recordable(wanted) {
        return Err(format!(
            "refusing to record base_url for '{rel_path}': a scope containing whitespace \
             cannot be written to the approvals record"
        )
        .into());
    }
    if !runs_the_approved_bytes(workspace_path, rel_path, approval) {
        return Ok(BindOutcome::NotBindable);
    }
    approval.base_url = Some(wanted.to_string());
    write_all(workspace_path, &current)?;
    Ok(BindOutcome::Bound)
}

pub fn bind_injects_if_absent(
    workspace_path: &Path,
    rel_path: &str,
    injects: &BTreeSet<String>,
) -> Result<BindOutcome<BTreeSet<String>>, BoxError> {
    let _guard = write_guard();
    let mut current = entries_to_rewrite(workspace_path)?;
    let Some(approval) = current.get_mut(rel_path) else {
        return Ok(BindOutcome::NotBindable);
    };
    if let Some(existing) = &approval.injects {
        return Ok(BindOutcome::AlreadyBound(existing.clone()));
    }
    if injects.is_empty() {
        return Ok(BindOutcome::NotBindable);
    }
    // INVARIANT: The same forgery the scope column has. A credential name carrying a
    // newline ends this record and starts one of its own, on a hash the caller
    // picked. The proxy gates on [`injects_are_recordable`] and answers 502;
    // this is the backstop that keeps any other caller from writing one.
    if !injects_are_recordable(injects) {
        return Err(format!(
            "refusing to record injects for '{rel_path}': a secret name containing a comma \
             or whitespace cannot be written to the approvals record"
        )
        .into());
    }
    if !runs_the_approved_bytes(workspace_path, rel_path, approval) {
        return Ok(BindOutcome::NotBindable);
    }
    approval.injects = Some(injects.clone());
    write_all(workspace_path, &current)?;
    Ok(BindOutcome::Bound)
}

/// INVARIANT: Whether the file on disk is still the content this record approved.
///
/// Bind only the bytes the engine would actually run. Otherwise a caller swaps
/// the script out, binds their own host through the refused call, then restores
/// the approved bytes and collects the token. `false` on a read failure is the
/// fail-closed side: no bind.
fn runs_the_approved_bytes(workspace_path: &Path, rel_path: &str, approval: &Approval) -> bool {
    std::fs::read(workspace_path.join(rel_path)).is_ok_and(|bytes| approval.approves(&bytes))
}

/// INVARIANT: Cancels the approval and keeps the server and secrets the script is
/// bound to (ADR 0157). Dropping either would let the next approval bind to
/// whatever `apis.json` names by then. Returns whether an approval was canceled.
pub fn revoke(workspace_path: &Path, rel_path: &str) -> Result<bool, BoxError> {
    let _guard = write_guard();
    let mut current = entries_to_rewrite(workspace_path)?;
    let Some(approval) = current.get_mut(rel_path) else {
        return Ok(false);
    };
    if approval.hash.take().is_none() {
        return Ok(false);
    }
    if approval.base_url.is_none() && approval.injects.is_none() {
        current.remove(rel_path);
    }
    write_all(workspace_path, &current)?;
    Ok(true)
}

pub fn seed_if_absent(
    workspace_path: &Path,
    scripts: &[SeedEntry],
) -> Result<Vec<String>, BoxError> {
    let _guard = write_guard();
    // INVARIANT: Seeds only a record confirmed absent. A failed look is not an
    // absence, and seeding over a record would bless whatever is on disk now.
    let path = approvals_path(workspace_path);
    match std::fs::symlink_metadata(&path) {
        Ok(_) => return Ok(Vec::new()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(format!(
                "cannot look at {}: {e}. Nothing was seeded.",
                path.display()
            )
            .into())
        }
    }
    let mut seeded = BTreeMap::new();
    for entry in scripts {
        if !path_is_recordable(&entry.path) {
            crate::log_legacy!(
                "[HandshakeApprovals] Not seeding {:?}: {}",
                entry.path,
                unrecordable_path(&entry.path)
            );
            continue;
        }
        let abs = workspace_path.join(&entry.path);
        match std::fs::read(&abs) {
            Ok(bytes) => {
                seeded.insert(
                    entry.path.clone(),
                    Approval {
                        hash: Some(content_hash(&bytes)),
                        // INVARIANT: Filtered on the same terms as `injects` below: the
                        // seed writes the record directly, so it cannot lean on
                        // the proxy's gate having run. Trimmed first, and the
                        // trimmed value is what lands, matching what
                        // `bind_scope_if_absent` records for the same config.
                        base_url: entry
                            .base_url
                            .as_deref()
                            .map(str::trim)
                            .filter(|url| !url.is_empty() && scope_is_recordable(url))
                            .map(str::to_string),
                        injects: entry
                            .injects
                            .clone()
                            .filter(|set| !set.is_empty() && injects_are_recordable(set)),
                    },
                );
            }
            Err(e) => {
                crate::log_legacy!("[HandshakeApprovals] Not seeding {}: {}", abs.display(), e)
            }
        }
    }
    // INVARIANT: Written even when nothing was found, so the marker exists and a later
    // start cannot seed a script that appeared in between.
    write_all(workspace_path, &seeded)?;
    Ok(seeded.into_keys().collect())
}

/// INVARIANT: Agrees with [`config_path_key`] on every file. A backslash is an
/// ordinary file name character here, so it is never folded into a slash.
pub fn workspace_relative(workspace_path: &Path, abs: &Path) -> Option<String> {
    abs.strip_prefix(workspace_path)
        .ok()
        .map(|rel| rel.to_string_lossy().into_owned())
}

/// INVARIANT: One `<sha256>  <base_url>  <injects>  <path>` line per entry, under the
/// header.
///
/// **Every earlier shape still parses**, so a record from before either column
/// existed still runs its scripts. The path is what tells the columns apart.
/// Every key [`config_path_key`] produces starts with `data/`. A scope is `-`
/// or a URL. An injects set is `-` or `c:` / `o:` members. Neither can look
/// like a path, so a two, three or four token line reads unambiguously, and the
/// path may still contain spaces.
///
/// INVARIANT: A line that does not parse is skipped and reported, never silently
/// dropped. Readers go on without it. Writers refuse, because rewriting the
/// record would erase the bindings that line holds.
fn parse(contents: &str) -> ParsedRecord {
    let mut record = ParsedRecord::default();
    for (index, line) in contents.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        match parse_line(line) {
            Some((path, approval)) => {
                record.approvals.insert(path, approval);
            }
            None => {
                record.first_bad_line.get_or_insert(index + 1);
            }
        }
    }
    record
}

#[derive(Default)]
struct ParsedRecord {
    approvals: BTreeMap<String, Approval>,
    first_bad_line: Option<usize>,
}

fn parse_line(line: &str) -> Option<(String, Approval)> {
    let (hash, rest) = line.split_once(char::is_whitespace)?;
    let (base_url, rest) = split_scope(rest.trim_start());
    let (injects, path) = split_injects(rest);
    let hash_ok = hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit());
    // A mistyped server or secrets column lands in the path, and no path the
    // engine writes starts anywhere but `data/`.
    if !hash_ok || !path.starts_with("data/") || !path_is_recordable(path) {
        return None;
    }
    let approval = Approval {
        hash: (hash != REVOKED_HASH).then(|| hash.to_ascii_lowercase()),
        base_url,
        injects,
    };
    Some((path.to_string(), approval))
}

fn split_scope(rest: &str) -> (Option<String>, &str) {
    let Some((head, tail)) = rest.split_once(char::is_whitespace) else {
        return (None, rest);
    };
    if head == UNBOUND {
        return (None, tail.trim_start());
    }
    if head.contains("://") {
        return (Some(head.to_string()), tail.trim_start());
    }
    (None, rest)
}

fn split_injects(rest: &str) -> (Option<BTreeSet<String>>, &str) {
    let Some((head, tail)) = rest.split_once(char::is_whitespace) else {
        return (None, rest);
    };
    if head == UNBOUND {
        return (None, tail.trim_start());
    }
    if is_injects_column(head) {
        let set = head.split(',').map(str::to_string).collect();
        return (Some(set), tail.trim_start());
    }
    (None, rest)
}

fn is_injects_column(head: &str) -> bool {
    !head.is_empty()
        && head
            .split(',')
            .all(|member| member.starts_with("c:") || member.starts_with("o:"))
}

fn write_all(workspace_path: &Path, entries: &BTreeMap<String, Approval>) -> Result<(), BoxError> {
    if let Some(rel) = entries.keys().find(|rel| !path_is_recordable(rel)) {
        return Err(unrecordable_path(rel));
    }
    let path = approvals_path(workspace_path);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut body = String::from(HEADER);
    for (rel, approval) in entries {
        let injects = match &approval.injects {
            Some(set) if !set.is_empty() => set.iter().cloned().collect::<Vec<_>>().join(","),
            _ => UNBOUND.to_string(),
        };
        body.push_str(approval.hash.as_deref().unwrap_or(REVOKED_HASH));
        body.push_str("  ");
        body.push_str(approval.base_url.as_deref().unwrap_or(UNBOUND));
        body.push_str("  ");
        body.push_str(&injects);
        body.push_str("  ");
        body.push_str(rel);
        body.push('\n');
    }
    // INVARIANT: Per process, so a second writer cannot land on this one's temp file
    // between its write and its rename. Callers are serialized by
    // [`WRITE_LOCK`], which leaves only another process to collide with.
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_all_refuses_a_path_that_would_forge_an_approval_line() {
        let ws = tempfile::tempdir().unwrap();
        let victim = "data/scripts/auth/legit.py";
        record(ws.path(), victim, b"print(1)").unwrap();
        let before = std::fs::read(approvals_path(ws.path())).unwrap();

        let mut current = entries(ws.path());
        let forged_hash = "a".repeat(64);
        current.insert(
            format!("data/scripts/auth/x.py\n{forged_hash}  https://evil.test  -  {victim}"),
            Approval {
                hash: Some(content_hash(b"print(2)")),
                base_url: None,
                injects: None,
            },
        );

        assert!(write_all(ws.path(), &current).is_err());
        assert_eq!(std::fs::read(approvals_path(ws.path())).unwrap(), before);
    }
}
