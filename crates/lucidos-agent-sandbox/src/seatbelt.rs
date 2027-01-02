use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::{beneath, Policy};

pub const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// Each of these hands a program to a service that runs outside the sandbox.
const LAUNCHERS: &str = "(deny job-creation)\n(deny lsopen)\n(deny appleevent-send)\n";

pub fn profile(policy: &Policy) -> String {
    let mut out = format!("(version 1)\n(allow default)\n{LAUNCHERS}");
    let mut visibility: Vec<(&PathBuf, bool)> = policy
        .hidden
        .iter()
        .map(|p| (p, false))
        .chain(policy.open_within_hidden.iter().map(|p| (p, true)))
        .collect();
    visibility.sort_by_key(|(path, is_open)| (path.components().count(), *is_open));
    for (path, is_open) in visibility {
        rule(&mut out, if is_open { "allow" } else { "deny" }, path, true);
    }
    let mut ancestors = Vec::new();
    for open in &policy.open_within_hidden {
        for ancestor in open.ancestors().skip(1) {
            if policy.hidden.iter().any(|root| ancestor.starts_with(root))
                && !ancestors.contains(&ancestor)
            {
                ancestors.push(ancestor);
                out.push_str(&format!(
                    "(allow file-read-metadata (literal {}))\n",
                    quoted(ancestor)
                ));
            }
        }
    }
    let mut write_rules: Vec<(&PathBuf, bool)> = policy
        .read_only
        .iter()
        .map(|p| (p, false))
        .chain(
            policy
                .writable_within_read_only
                .iter()
                .filter(|p| !policy.path_is_hidden(p))
                .map(|p| (p, true)),
        )
        .collect();
    write_rules.sort_by_key(|(path, is_writable)| (path.components().count(), *is_writable));
    for group in write_rules
        .chunk_by(|a, b| (a.0.components().count(), a.1) == (b.0.components().count(), b.1))
    {
        let is_writable = group[0].1;
        let verdict = if is_writable { "allow" } else { "deny" };
        let filter = |path: &Path| {
            if is_writable {
                visible_subpath_filter(path, policy)
            } else {
                format!("(subpath {})", quoted(path))
            }
        };
        if group.len() == 1 {
            out.push_str(&format!("({verdict} file-write* {})\n", filter(group[0].0)));
        } else {
            out.push_str(&format!("({verdict} file-write* (require-any"));
            for (path, _) in group {
                out.push(' ');
                out.push_str(&filter(path));
            }
            out.push_str("))\n");
        }
    }
    for link in &policy.kept_links {
        out.push_str(&format!("(deny file-write* (literal {}))\n", quoted(link)));
    }
    rules(&mut out, "deny", &policy.private, true);
    if let Some(roots) = &policy.write_scope {
        out.push_str("(deny file-write* (require-not (require-any");
        for root in roots {
            out.push_str(&format!(" (subpath {})", quoted(root)));
        }
        out.push_str(")))\n");
    }
    for root in &policy.mandatory_read_only {
        out.push_str(&format!("(deny file-write* (subpath {}))\n", quoted(root)));
    }
    for sockets in &policy.refused_sockets {
        out.push_str(&unix_sockets("deny", sockets));
    }
    for socket in &policy.refused_entries {
        out.push_str(&format!(
            "(deny network-outbound (remote unix-socket (path-literal {})))\n",
            quoted(socket)
        ));
    }
    for port in &policy.refused_ports {
        out.push_str(&refused_port(*port));
    }
    for port in &policy.reserved_ports {
        out.push_str(&reserved_port(*port));
    }
    for socket in &policy.connectable_sockets {
        out.push_str(&format!(
            "(allow network-outbound (remote unix-socket (path-literal {})))\n",
            quoted(socket)
        ));
    }
    let ancestors = fixed_ancestors(policy);
    if ancestors.len() == 1 {
        out.push_str(&format!(
            "(deny file-write-unlink (literal {}))\n",
            quoted(&ancestors[0])
        ));
    } else if ancestors.len() > 1 {
        out.push_str("(deny file-write-unlink (require-any");
        for ancestor in &ancestors {
            out.push_str(&format!(" (literal {})", quoted(ancestor)));
        }
        out.push_str("))\n");
    }
    out
}

/// INVARIANT: `localhost` means every address of this Mac, and no other machine.
/// `tests/docker_ports.rs` holds the system to that.
fn refused_port(port: u16) -> String {
    let connect = format!("(deny network-outbound (remote tcp \"localhost:{port}\"))\n");
    connect + &reserved_port(port)
}

fn reserved_port(port: u16) -> String {
    format!("(deny network-bind (local tcp \"*:{port}\"))\n")
}

fn fixed_ancestors(policy: &Policy) -> Vec<PathBuf> {
    let mut seen: HashSet<&Path> = HashSet::new();
    let mut out: Vec<PathBuf> = Vec::new();
    for root in policy
        .hidden
        .iter()
        .chain(&policy.read_only)
        .chain(&policy.mandatory_read_only)
        .chain(&policy.kept_links)
        .chain(&policy.private)
    {
        for ancestor in root.ancestors().skip(1) {
            if ancestor.parent().is_some() && seen.insert(ancestor) {
                out.push(ancestor.to_path_buf());
            }
        }
    }
    out
}

fn visible_subpath_filter(path: &Path, policy: &Policy) -> String {
    let depth = path.components().count();
    let nested_hidden: Vec<&PathBuf> = policy
        .hidden
        .iter()
        .filter(|h| {
            let h_depth = h.components().count();
            h_depth > depth
                && beneath(h, path)
                && policy.path_is_hidden(h)
                && !policy.hidden.iter().any(|other| {
                    let o_depth = other.components().count();
                    o_depth > depth
                        && o_depth < h_depth
                        && beneath(h, other)
                        && beneath(other, path)
                        && policy.path_is_hidden(other)
                })
        })
        .collect();
    if nested_hidden.is_empty() {
        return format!("(subpath {})", quoted(path));
    }
    let mut out = format!(
        "(require-all (subpath {}) (require-not (require-any",
        quoted(path)
    );
    for hidden in nested_hidden {
        out.push(' ');
        out.push_str(&hidden_subpath_filter(hidden, policy));
    }
    out.push_str(")))");
    out
}

fn hidden_subpath_filter(path: &Path, policy: &Policy) -> String {
    let depth = path.components().count();
    let nested_open: Vec<&PathBuf> = policy
        .open_within_hidden
        .iter()
        .filter(|o| {
            let o_depth = o.components().count();
            o_depth > depth
                && beneath(o, path)
                && !policy.path_is_hidden(o)
                && !policy.open_within_hidden.iter().any(|other| {
                    let mid_depth = other.components().count();
                    mid_depth > depth
                        && mid_depth < o_depth
                        && beneath(o, other)
                        && beneath(other, path)
                        && !policy.path_is_hidden(other)
                })
        })
        .collect();
    if nested_open.is_empty() {
        return format!("(subpath {})", quoted(path));
    }
    let mut out = format!(
        "(require-all (subpath {}) (require-not (require-any",
        quoted(path)
    );
    for open in nested_open {
        out.push(' ');
        out.push_str(&visible_subpath_filter(open, policy));
    }
    out.push_str(")))");
    out
}

fn rule(out: &mut String, verdict: &str, path: &Path, whole: bool) {
    let subpath = format!("(subpath {})", quoted(path));
    if whole {
        out.push_str(&format!("({verdict} file-read* file-write* {subpath})\n"));
        out.push_str(&unix_sockets(verdict, path));
    } else {
        out.push_str(&format!("({verdict} file-write* {subpath})\n"));
    }
}

/// The socket at `path`, and each one below it.
fn unix_sockets(verdict: &str, path: &Path) -> String {
    format!(
        "({verdict} network-outbound (remote unix-socket (subpath {})))\n",
        quoted(path)
    )
}

fn rules(out: &mut String, verdict: &str, paths: &[PathBuf], whole: bool) {
    for path in paths {
        rule(out, verdict, path, whole);
    }
}

fn quoted(path: &Path) -> String {
    let text = path.to_string_lossy();
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

#[cfg(target_os = "macos")]
pub fn probe() -> crate::Availability {
    use crate::Availability;
    let trial = format!(
        "(version 1)\n(allow default)\n{LAUNCHERS}(deny file-read* (subpath {}))\n",
        quoted(Path::new("/var/empty/lucidos-sandbox-probe"))
    );
    match std::process::Command::new(SANDBOX_EXEC)
        .arg("-p")
        .arg(trial)
        .arg("/usr/bin/true")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .output()
    {
        Ok(out) if out.status.success() => Availability::Available,
        Ok(out) => Availability::Unavailable(format!(
            "{SANDBOX_EXEC} could not apply a profile ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )),
        Err(e) => Availability::Unavailable(format!("{SANDBOX_EXEC} could not run: {e}")),
    }
}

#[cfg(test)]
#[path = "seatbelt_tests.rs"]
mod tests;
