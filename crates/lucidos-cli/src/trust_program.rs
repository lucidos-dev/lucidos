//! `lucidos trust-program <docker|op>`: the owner's word that an updated program,
//! or a new Docker, is theirs. An agent may have changed either one.

use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;

use lucidos_home::programs;
use lucidos_home::saved_docker::{self, SavedDocker};
use lucidos_installs::{docker_setup, InstallKind};

use crate::workspace::BoxError;

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Program {
    Docker,
    Op,
}

impl Program {
    fn name(self) -> &'static str {
        match self {
            Program::Docker => "docker",
            Program::Op => "op",
        }
    }
}

const DATA_WARNING: &str = "Your workspaces' data stays in the earlier Docker. In the new one \
     they can open empty or with older data. Make a backup first.";

pub fn run(program: Program, at: Option<PathBuf>) -> Result<u8, BoxError> {
    let stdin = std::io::stdin();
    if std::env::var_os("LUCIDOS_AGENT_SANDBOXED").is_some() || !stdin.is_terminal() {
        return Err("only you can do this. Run the command in your own terminal".into());
    }
    let mut out = std::io::stdout();
    if program == Program::Docker {
        let now = docker_setup::owner_setup(&|name| std::env::var_os(name))?;
        let has_database = saved_docker::holds_databases() || has_source_install();
        if !agree_on_docker(&now, has_database, &mut stdin.lock(), &mut out)? {
            writeln!(out, "Nothing changed.")?;
            return Ok(1);
        }
    }
    let installed = match at {
        Some(at) => Some(std::path::absolute(at)?),
        None => programs::copy_source(program.name())?,
    };
    match installed {
        Some(installed) => {
            programs::save_copy(program.name(), &installed)?;
            writeln!(out, "Lucidos now runs a copy of {}.", installed.display())?;
        }
        None => writeln!(
            out,
            "No agent can replace your installed {}, so Lucidos runs that one.",
            program.name()
        )?,
    }
    Ok(0)
}

fn has_source_install() -> bool {
    let installs = lucidos_installs::scan_this_machine(None).installs;
    (installs.iter()).any(|install| install.kind == InstallKind::SourceCheckout)
}

/// Whether the owner's current Docker is the saved one, or becomes it now.
fn agree_on_docker(
    now: &SavedDocker,
    has_database: bool,
    answers: &mut impl BufRead,
    out: &mut impl Write,
) -> Result<bool, BoxError> {
    let saved = SavedDocker::load();
    if matches!(&saved, Ok(Some(saved)) if saved == now) {
        writeln!(out, "Lucidos uses the Docker at {}.", now.host)?;
        return Ok(true);
    }
    let earlier = match &saved {
        Ok(Some(saved)) => described(saved),
        Ok(None) => "none".to_string(),
        Err(error) => format!("unknown ({error})"),
    };
    writeln!(out, "Lucidos uses this Docker now:  {earlier}")?;
    writeln!(out, "Your Docker setup names:       {}", described(now))?;
    writeln!(out, "An agent may have written the second address.")?;
    if has_database {
        writeln!(out, "{DATA_WARNING}")?;
    }
    write!(out, "Type yes to use the second one: ")?;
    out.flush()?;
    let mut answer = String::new();
    answers.read_line(&mut answer)?;
    if answer.trim() != "yes" {
        return Ok(false);
    }
    now.save()?;
    Ok(true)
}

/// INVARIANT: No control character of an address reaches the terminal, where it
/// could hide what the owner agrees to.
fn described(docker: &SavedDocker) -> String {
    let mut text = docker.host.escape_debug().to_string();
    if let Some(tls) = &docker.tls {
        let folder = tls.folder.display().to_string();
        let checked = if tls.verified { "" } else { " unchecked" };
        text.push_str(&format!(" ({} keys,{checked} TLS)", folder.escape_debug()));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    const PRIVATE: &str = lucidos_home::private::DIR_ENV;

    fn at(host: &str) -> SavedDocker {
        SavedDocker {
            host: host.into(),
            tls: None,
        }
    }

    fn ask(now: &SavedDocker, has_database: bool, answer: &str) -> (bool, String) {
        let mut out = Vec::new();
        let agreed = agree_on_docker(now, has_database, &mut answer.as_bytes(), &mut out);
        (agreed.unwrap(), String::from_utf8(out).unwrap())
    }

    #[test]
    fn a_new_docker_is_saved_only_after_a_typed_yes() {
        let name = "trust_program::tests::a_new_docker_is_saved_only_after_a_typed_yes";
        const CHILD: &str = "LUCIDOS_TRUST_PROGRAM_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let folder = tempfile::tempdir().unwrap();
            let child = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name])
                .env(PRIVATE, folder.path())
                .env(CHILD, "1")
                .status();
            assert!(child.unwrap().success());
            return;
        }
        let (first, second) = (at("unix:///first.sock"), at("unix:///second.sock"));
        first.save().unwrap();
        for no in ["", "no\n", "y\n", "YES please\n"] {
            let (agreed, said) = ask(&second, true, no);
            assert!(!agreed, "{no}");
            assert!(said.contains("first.sock") && said.contains("second.sock"));
            assert!(said.contains(DATA_WARNING), "{said}");
            assert_eq!(SavedDocker::load().unwrap().as_ref(), Some(&first));
        }
        let (agreed, said) = ask(&second, false, "yes\n");
        assert!(agreed && !said.contains(DATA_WARNING), "{said}");
        assert_eq!(SavedDocker::load().unwrap().as_ref(), Some(&second));
        let (agreed, said) = ask(&second, true, "");
        assert!(agreed && !said.contains("Type yes"), "{said}");
    }

    #[test]
    fn an_address_cannot_rewrite_the_question() {
        let text = described(&at("unix:///a\x1b[2K\rsafe"));
        assert!(!text.contains('\x1b') && !text.contains('\r'), "{text}");
    }
}
