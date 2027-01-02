//! How a start hands its policy to the helper: one argument per path.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;

use crate::{Placement, Policy};

const END: &str = "--";
const SCOPED: u8 = b'S';
const OWN_MOUNTS: u8 = b'M';
const TRIAL: u8 = b'T';
const ABSTRACT: u8 = b'a';
const POOL: u8 = b'P';
const PLACES: u8 = b'f';
const PORT: u8 = b'n';
const RESERVED: u8 = b'v';

type List = fn(&mut Policy) -> &mut Vec<PathBuf>;

const LISTS: [(u8, List); 12] = [
    (b'h', |policy| &mut policy.hidden),
    (b'p', |policy| &mut policy.private),
    (b'o', |policy| &mut policy.open_within_hidden),
    (b'c', |policy| &mut policy.connectable_sockets),
    (b'r', |policy| &mut policy.read_only),
    (b'm', |policy| &mut policy.mandatory_read_only),
    (b't', |policy| &mut policy.scratch_roots),
    (b'k', |policy| &mut policy.kept_links),
    (b'w', |policy| &mut policy.writable_within_read_only),
    (b's', |policy| {
        policy.write_scope.get_or_insert_with(Vec::new)
    }),
    (b'l', |policy| &mut policy.refused_sockets),
    (b'e', |policy| &mut policy.refused_entries),
];

#[derive(Debug, PartialEq, Eq)]
pub struct Request {
    pub policy: Policy,
    pub placement: Option<Placement>,
    /// Whether a write scope also gets its own mounts.
    pub own_mounts: bool,
    /// Whether this start only tries the sandbox out, and runs no program.
    pub trial: bool,
    /// Names the policy, so two starts under equal policies share one value.
    pub digest: String,
    pub program: OsString,
    pub args: Vec<OsString>,
}

/// The arguments of a start that only tries the sandbox out.
pub fn encode_trial() -> Vec<OsString> {
    ["T", END, ""].map(OsString::from).to_vec()
}

/// The arguments before the program.
pub fn encode(policy: &Policy, placement: Option<&Placement>, own_mounts: bool) -> Vec<OsString> {
    let tagged = |tag: u8, body: &[u8]| {
        let mut arg = vec![tag];
        arg.extend_from_slice(body);
        OsString::from_vec(arg)
    };
    let mut out = Vec::new();
    if policy.write_scope.is_some() {
        out.push(tagged(SCOPED, b""));
    }
    if own_mounts {
        out.push(tagged(OWN_MOUNTS, b""));
    }
    let mut lists = policy.clone();
    for (tag, list) in LISTS {
        if tag == b's' && policy.write_scope.is_none() {
            continue;
        }
        for path in list(&mut lists) {
            out.push(tagged(tag, path.as_os_str().as_bytes()));
        }
    }
    for name in &policy.refused_abstract_sockets {
        out.push(tagged(ABSTRACT, hex(name).as_bytes()));
    }
    for port in &policy.refused_ports {
        out.push(tagged(PORT, port.to_string().as_bytes()));
    }
    for port in &policy.reserved_ports {
        out.push(tagged(RESERVED, port.to_string().as_bytes()));
    }
    if let Some(placement) = placement {
        for pool in &placement.pools {
            out.push(tagged(POOL, pool.as_os_str().as_bytes()));
        }
        for parent in &placement.parents {
            out.push(tagged(PLACES, parent.as_os_str().as_bytes()));
        }
    }
    out.push(END.into());
    out
}

/// `None` for anything [`encode`] did not write.
pub fn decode(args: &[OsString]) -> Option<Request> {
    let end = args.iter().position(|arg| arg == OsStr::new(END))?;
    let (named, rest) = (&args[..end], &args[end + 1..]);
    let (program, rest) = rest.split_first()?;
    let mut policy = Policy::default();
    let mut placement: Option<Placement> = None;
    let mut own_mounts = false;
    let mut trial = false;
    for arg in named {
        let (tag, body) = arg.as_bytes().split_first()?;
        match *tag {
            SCOPED => policy.write_scope = Some(policy.write_scope.unwrap_or_default()),
            OWN_MOUNTS => own_mounts = true,
            TRIAL => trial = true,
            ABSTRACT => policy.refused_abstract_sockets.push(unhex(body)?),
            PORT => policy.refused_ports.push(number(body)?),
            RESERVED => policy.reserved_ports.push(number(body)?),
            POOL => {
                let pools = &mut placement.get_or_insert_default().pools;
                pools.push(OsStr::from_bytes(body).into());
            }
            PLACES => {
                let parents = &mut placement.as_mut()?.parents;
                parents.push(OsStr::from_bytes(body).into());
            }
            tag => {
                let (_, list) = LISTS.iter().find(|(known, _)| *known == tag)?;
                list(&mut policy).push(OsStr::from_bytes(body).into());
            }
        }
    }
    Some(Request {
        policy,
        placement,
        own_mounts,
        trial,
        digest: digest(named),
        program: program.clone(),
        args: rest.to_vec(),
    })
}

fn number(text: &[u8]) -> Option<u16> {
    std::str::from_utf8(text).ok()?.parse().ok()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &[u8]) -> Option<Vec<u8>> {
    text.chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect()
}

/// FNV-1a. No agent picks a policy, so a collision is only ever an accident.
fn digest(args: &[OsString]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for arg in args {
        for byte in arg.as_bytes().iter().chain(&[0]) {
            hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    format!("{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn every_field() -> Policy {
        let paths = |name: &str| vec![PathBuf::from(format!("/{name} one")), "/--".into()];
        Policy {
            hidden: paths("hidden"),
            private: paths("private"),
            open_within_hidden: paths("open"),
            connectable_sockets: paths("connectable"),
            read_only: paths("read-only"),
            mandatory_read_only: paths("mandatory-read-only"),
            scratch_roots: paths("scratch"),
            kept_links: paths("kept"),
            writable_within_read_only: paths("writable"),
            write_scope: Some(paths("scope")),
            refused_sockets: paths("refused"),
            refused_abstract_sockets: vec![b"/tmp/bus\0x".to_vec()],
            other_workspaces: Vec::new(),
            refused_entries: paths("entry"),
            refused_ports: vec![2375, 1],
            reserved_ports: vec![5432],
        }
    }

    fn sent(policy: &Policy, own_mounts: bool) -> Request {
        let mut args = encode(policy, None, own_mounts);
        args.extend(["/bin/sh".into(), "--".into(), "-c".into()]);
        decode(&args).unwrap()
    }

    #[test]
    fn a_policy_arrives_as_it_was_sent() {
        let request = sent(&every_field(), true);
        assert_eq!(request.policy, every_field());
        assert!(request.own_mounts);
        assert_eq!(request.placement, None);
        assert_eq!(request.program, "/bin/sh");
        assert_eq!(request.args, ["--", "-c"]);
    }

    #[test]
    fn a_placement_arrives_as_it_was_sent() {
        let placement = Placement {
            pools: vec!["/pool".into(), "/other".into()],
            parents: vec!["/one".into(), "/two".into()],
        };
        let mut args = encode(&every_field(), Some(&placement), false);
        args.push("sh".into());
        let request = decode(&args).unwrap();
        assert_eq!(request.placement, Some(placement));
        assert_eq!(request.policy, every_field());
    }

    #[test]
    fn a_trial_is_told_from_a_start() {
        assert!(decode(&encode_trial()).unwrap().trial);
        assert!(!sent(&every_field(), true).trial);
    }

    #[test]
    fn an_empty_write_scope_is_not_a_missing_one() {
        for write_scope in [None, Some(Vec::new())] {
            let policy = Policy {
                write_scope,
                ..Policy::default()
            };
            assert_eq!(sent(&policy, false).policy, policy);
        }
    }

    #[test]
    fn the_digest_follows_the_policy_and_not_the_program() {
        let mut other = encode(&every_field(), None, true);
        other.push("/bin/true".into());
        let same = decode(&other).unwrap().digest;
        assert_eq!(sent(&every_field(), true).digest, same);
        assert_ne!(sent(&Policy::default(), true).digest, same);
    }

    #[test]
    fn an_unknown_or_cut_argument_is_refused() {
        for args in [
            vec!["z/x", "--", "sh"],
            vec!["h/x"],
            vec!["h/x", "--"],
            vec!["azz", "--", "sh"],
            vec!["n65536", "--", "sh"],
            vec!["f/x", "--", "sh"],
        ] {
            let args: Vec<OsString> = args.into_iter().map(OsString::from).collect();
            assert_eq!(decode(&args), None, "{args:?}");
        }
    }
}
